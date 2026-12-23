#!/usr/bin/env python3
"""Decide the `ci-success` aggregate result from the CI workflow's `needs` context.

`ci-success` is the single status check that branch protection and the release
workflow require. It must never turn green because a gating job silently did
not run, so a `skipped` result is accepted only where the workflow skips that
job by design:

* a documentation-only change (`changes` reported `code=false`) skips every
  build, lint and test job and the Corresponding Source assembly, and only
  `changes` and `fmt` must still succeed.

* a test-only change (`changes` reported `scope=tests`, see scripts/ci_scope.py)
  on a pull request or branch push additionally skips TESTS_SCOPE_SKIPPABLE:
  macOS/Windows rows, platform smokes, packaging, install and VS Code. A job
  tied to a platform stays required when `changes` reported that platform
  (`macos`/`windows` output `true`) because a changed test path is specific to
  it. Tags, the schedule and dispatch never accept these skips.

The heavy native Phase 6 gates (HEAVY_GATES) run only for tag pushes, manual
dispatch and the weekly schedule, so on pull requests and branch pushes their
`skipped` result is accepted by design. A tag push or full dispatch requires
the native gates to have passed for the exact commit within 24 hours: in this
run, or beforehand through the exact-commit evidence below.

Pre-tag evidence (mini-agent-j39yd). On a release tag, `changes` may report
`code=false` together with a `pretag_evidence` output: a successful main push
run and a successful `release-gates` (or full) dispatch run for the same
commit, resolved by scripts/tag_ci_evidence.py. Only then is `skipped` accepted
for every job except `changes`, `fmt` and `dependency-policy`, which must still
succeed so fresh advisories are checked on the tag. The evidence is validated
here against the tag's own SHA with a strict schema. `code=false` on a tag
without valid evidence stays an error, and pull requests, branch pushes, the
schedule and full dispatch never use this path.

Pull requests also drop the non-default macOS `test` rows and the macOS
`parallel-test-smoke` run from the job matrices (workflow `exclude` entries
keyed on the event), so those jobs report a plain `success` for the rows that
exist. Full main pushes and dispatches run these matrices with every row.
Tag CI runs every row of an ordinary matrix when exact-commit evidence is
unavailable.

For a full code scope, every applicable gating job must succeed, including
`harness-regression` on branch pushes. The explicit test-scope and heavy-gate
exceptions above apply alongside the explicit VS Code devDependency scope.
That scope retains the Linux VSIX and SBOM, native Windows fixtures, and
Corresponding Source assembly on branch pushes and pull requests.
A release tag can reuse the resolved result of the ordinary test or Clippy
matrix for the same commit. A failed lookup job is accepted only when both
ordinary matrices succeed on the tag. Fresh tag-only checks and unrelated jobs
follow their usual policy. `cancelled` is never accepted.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from typing import Any

if __package__:
    from .ci_scope import VSCODE_SCOPE
    from .tag_ci_evidence import valid_evidence, valid_pretag_evidence
else:
    from ci_scope import VSCODE_SCOPE
    from tag_ci_evidence import valid_evidence, valid_pretag_evidence

# Jobs that must succeed on every event ci-success runs for.
ALWAYS_REQUIRED = ("changes", "fmt")

# Also required to succeed on a release tag that skips everything else on the
# strength of pre-tag evidence: fresh advisories are checked on the tag.
PRETAG_REQUIRED = ("dependency-policy",)


# Slow Windows/macOS containment gates (and the aggregate that needs them),
# skipped by design outside tag pushes, workflow_dispatch and the schedule.
HEAVY_GATES = (
    "macos-worker-containment-gate",
    "windows-worker-containment-gate",
    "windows-general-sandbox-policy",
    "phase6-cross-platform-gate",
)


# Jobs a `scope=tests` run may skip. The value is the `changes` output that
# keeps the job required (a platform-specific test path), or None.
TESTS_SCOPE_SKIPPABLE: dict[str, str | None] = {
    "corresponding-source": None,
    "harness-regression": None,
    "package-compliance-smoke": None,
    "vscode": None,
    "platform-paths": None,
    "platform-path-negative-controls": None,
    "platform-path-install-smoke": None,
    "mcp-stdio": None,
    "lsp-lifecycle": None,
    "install": None,
    "windows-msi": None,
    "package": None,
    "dependency-policy": None,
    "windows-default-compile": "windows",
    "windows-hooks-compile": "windows",
    "windows-arm64-compile": "windows",
    "windows-worker-launcher-unit": "windows",
    "macos-gym-ownership": "macos",
}


# VS Code dev patch runs retain the native candidate, Windows fixture and
# full Windows default row, source assembly, and package metadata policy.
VSCODE_REQUIRED = ("vscode", "windows-default-compile", "corresponding-source")
VSCODE_SCOPE_SKIPPABLE = {
    "all-features",
    "clippy",
    "dependency-policy",
    "harness-regression",
    "install",
    "linux-sandbox-policy",
    "lsp-lifecycle",
    "macos-gym-ownership",
    "mcp-stdio",
    "package",
    "package-compliance-smoke",
    "parallel-test-smoke",
    "platform-path-install-smoke",
    "platform-path-negative-controls",
    "platform-paths",
    "test",
    "windows-arm64-compile",
    "windows-hooks-compile",
    "windows-msi",
    "windows-worker-launcher-unit",
}


def heavy_gates_skipped_by_design(event: str, ref: str) -> bool:
    """True for the fast events: pull requests and pushes to branches."""

    if event == "pull_request":
        return True
    return event == "push" and not ref.startswith("refs/tags/")


def evaluate(needs: dict[str, Any], event: str, ref: str = "", sha: str = "") -> list[str]:
    """Return one error per job whose result does not satisfy the gate."""

    errors: list[str] = []
    if not isinstance(needs, dict) or not needs:
        return ["ci-success received no job results"]

    for job in ALWAYS_REQUIRED:
        if job not in needs:
            errors.append(f"ci-success must depend on {job}")

    changes = needs.get("changes") or {}
    outputs = changes.get("outputs") or {}
    code = outputs.get("code")
    if changes.get("result") == "success" and code not in ("true", "false"):
        errors.append(f"changes reported an invalid code output {code!r}")
    full_matrix = code != "false"
    fast_event = heavy_gates_skipped_by_design(event, ref)
    scope = outputs.get("scope", "code")
    if changes.get("result") == "success" and scope not in ("code", "tests", VSCODE_SCOPE):
        errors.append(f"changes reported an invalid scope output {scope!r}")
    # Fail closed: only a well-formed tests scope on a fast event relaxes anything.
    tests_scope = full_matrix and scope == "tests" and fast_event

    vscode_event = (event == "push" and ref.startswith("refs/heads/")) or (
        event == "pull_request" and re.fullmatch(r"refs/pull/[1-9][0-9]*/merge", ref) is not None
    )
    vscode_scope = code == "true" and scope == VSCODE_SCOPE and vscode_event
    if scope == VSCODE_SCOPE:
        if not vscode_scope:
            errors.append("VS Code devDependency scope is only valid for a code-affecting branch push or PR")
        for job in VSCODE_REQUIRED:
            if job not in needs:
                errors.append(f"ci-success must depend on {job} for VS Code devDependency scope")

    release_tag = event == "push" and ref.startswith("refs/tags/v")
    evidence = needs.get("tag-ci-evidence") or {}
    evidence_outputs = evidence.get("outputs") or {}
    matrix_families = ("test", "clippy")
    fresh_matrices = all(needs.get(job, {}).get("result") == "success" for job in matrix_families)
    allow_evidence = (
        release_tag
        and changes.get("result") == "success"
        and code == "true"
        and outputs.get("full") == "true"
        and scope == "code"
        and evidence.get("result") == "success"
    )

    pretag = (
        release_tag
        and changes.get("result") == "success"
        and code == "false"
        and valid_pretag_evidence(outputs.get("pretag_evidence", ""), sha)
        and all(
            isinstance(needs.get(job), dict) and needs[job].get("result") == "success"
            for job in (*ALWAYS_REQUIRED, *PRETAG_REQUIRED)
        )
    )

    for job in sorted(needs):
        entry = needs[job]
        result = entry.get("result") if isinstance(entry, dict) else None
        if result == "success":
            continue
        if job == "tag-ci-evidence":
            if (not release_tag and result == "skipped") or (
                release_tag and fresh_matrices and result in ("failure", "skipped")
            ):
                continue
        if result == "skipped" and job in matrix_families and allow_evidence:
            if valid_evidence(evidence_outputs.get(f"{job}_evidence", ""), sha, job):
                continue
        if result == "skipped" and job not in ALWAYS_REQUIRED and not full_matrix and not release_tag:
            continue
        if result == "skipped" and pretag and job not in (*ALWAYS_REQUIRED, *PRETAG_REQUIRED):
            continue
        if result == "skipped" and job in HEAVY_GATES and fast_event:
            continue
        if result == "skipped" and vscode_scope and job in VSCODE_SCOPE_SKIPPABLE:
            continue
        if result == "skipped" and tests_scope and job in TESTS_SCOPE_SKIPPABLE:
            platform = TESTS_SCOPE_SKIPPABLE[job]
            if platform is None or outputs.get(platform) == "false":
                continue
        errors.append(f"{job} finished with {result!r}")
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--event",
        default=os.environ.get("GITHUB_EVENT_NAME", ""),
        help="the triggering GitHub event name",
    )
    parser.add_argument(
        "--ref",
        default=os.environ.get("GITHUB_REF", ""),
        help="the triggering git ref (refs/tags/... for a tag push)",
    )
    args = parser.parse_args(argv)
    raw = os.environ.get("CI_NEEDS_JSON")
    if not raw:
        print("CI_NEEDS_JSON is not set", file=sys.stderr)
        return 2
    try:
        needs = json.loads(raw)
    except json.JSONDecodeError as error:
        print(f"CI_NEEDS_JSON is not valid JSON: {error}", file=sys.stderr)
        return 2

    errors = evaluate(needs, args.event, args.ref, os.environ.get("GITHUB_SHA", ""))
    for job in sorted(needs):
        entry = needs[job] if isinstance(needs[job], dict) else {}
        print(f"{job}: {entry.get('result')}")
    if errors:
        for error in errors:
            print(f"ERROR: {error}", file=sys.stderr)
        return 1
    print("ci-success: every gating job succeeded or was skipped by design")
    return 0


if __name__ == "__main__":
    sys.exit(main())
