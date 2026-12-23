#!/usr/bin/env python3
"""Find recent exact-commit CI evidence for release-tag jobs.

Two resolvers share the same defensive API handling.

* Matrix families (default mode): one successful first-attempt main push run
  supplies a complete `test` or `clippy` matrix with per-step proof. This is
  the partial fallback and stays the strictest evidence.
* Pre-tag evidence (`--pretag`, mini-agent-j39yd): the whole tagged commit may
  be accepted from two runs made before the tag, within MAX_AGE. (a) A
  successful `push` run of ci.yml on main in which every ordinary job row of a
  full code run succeeded. (b) A successful `workflow_dispatch` run of ci.yml
  on main (scope `release-gates` or `full`) in which every native Phase 6 gate
  row succeeded on its expected runner. Reruns of failed jobs are accepted for
  both because the latest attempt's job list must be entirely green. Any gap,
  API error or malformed record yields no evidence and the tag runs the full CI.
"""

from __future__ import annotations

from datetime import datetime, timedelta, timezone
import json
import os
import re
import subprocess
import sys
from typing import Any, Callable
from urllib.parse import urlencode

WORKFLOW_PATH = ".github/workflows/ci.yml"
PROOF_STEP = "Record exact main CI evidence"
MAX_AGE = timedelta(hours=24)
PAGE_SIZE = 100
MAX_PAGES = 5
SHA_PATTERN = re.compile(r"[0-9a-f]{40}")
REPOSITORY_PATTERN = re.compile(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+")
Api = Callable[[str], dict[str, Any]]

FEATURES = (
    "",
    "--no-default-features",
    "--no-default-features --features memory",
    "--no-default-features --features js",
    "--no-default-features --features sandbox",
    "--no-default-features --features js,sandbox",
    "--no-default-features --features mcp",
    "--no-default-features --features acp",
    "--no-default-features --features goal",
    "--no-default-features --features hooks,advisor,lsp,multimodal,pdf",
    "--no-default-features --features hooks,js,subagents,skills,sandbox",
    "--no-default-features --features js,skills",
    "--no-default-features --features mcp,js,sandbox,skills,memory",
)
MACOS_FEATURES = (
    "",
    "--no-default-features --features js",
    "--no-default-features --features sandbox",
    "--no-default-features --features js,sandbox",
    "--no-default-features --features hooks,advisor,lsp,multimodal,pdf",
    "--no-default-features --features hooks,js,subagents,skills,sandbox",
)


def test_step_names(runner: str, features: str) -> tuple[str, ...]:
    platform = "on Linux" if runner == "ubuntu-latest" else "on macOS with process-global worker isolation"
    steps = [f"Test ({features}) {platform}"]
    if "skills" in features:
        steps.append("Test skill runtime binding in a fresh process")
    if runner == "macos-latest" and (not features or "js" in features or "skills" in features):
        steps.append("Test macOS agent-rebuild worker reuse in a fresh process")
    if all(feature in features for feature in ("skills", "sandbox", "subagents")):
        steps.append("Test task-level skill eval in a fresh process")
    if runner == "ubuntu-latest" and features == "--no-default-features --features js,skills":
        steps.extend((
            "Validate deterministic skill retrieval benchmark metrics",
            "Compile the full Phase 5 operations audit",
        ))
    return tuple(steps)


TEST_MATRIX = [
    (f"test ({runner}{', ' + features if features else ''})", runner, features)
    for runner, rows in (("ubuntu-latest", FEATURES), ("macos-latest", MACOS_FEATURES))
    for features in rows
]
CLIPPY_MATRIX = [
    (f"clippy ({features})" if features else "clippy", "ubuntu-latest", features)
    for features in FEATURES
]
EXPECTED_ROWS = {
    "test": {name: runner for name, runner, _features in TEST_MATRIX},
    "clippy": {name: runner for name, runner, _features in CLIPPY_MATRIX},
}
EXPECTED_STEPS = {
    **{name: test_step_names(runner, features) for name, runner, features in TEST_MATRIX},
    **{name: (f"Run Clippy ({features})",) for name, _runner, features in CLIPPY_MATRIX},
}


# Every ordinary job row a full code run of ci.yml produces on a push to main,
# keyed by GitHub's job name, valued by the single runner label. The list is
# literal on purpose: a new or renamed job fails closed (no evidence) and
# scripts/tests/test_phase6_ci_workflow.py derives the same rows from ci.yml.
OS_ROWS = ("ubuntu-latest", "macos-latest", "windows-latest")
PLATFORM_PATH_FEATURES = {
    "default": ("", "true"),
    "mcp": ("--no-default-features --features mcp", "true"),
    "js": ("--no-default-features --features js", "false"),
    "mcp-js": ("--no-default-features --features mcp,js", "true"),
}
ORDINARY_ROWS: dict[str, str] = {
    "changes": "ubuntu-latest",
    "fmt": "ubuntu-latest",
    "harness-regression": "ubuntu-latest",
    "vscode": "ubuntu-latest",
    "package-compliance-smoke (macos-latest, --channel homebrew)": "macos-latest",
    "package-compliance-smoke (ubuntu-latest, --channel aur --channel conda-bin --channel conda-source)": "ubuntu-latest",
    "corresponding-source": "ubuntu-latest",
    "all-features": "ubuntu-latest",
    "parallel-test-smoke (ubuntu-latest)": "ubuntu-latest",
    "parallel-test-smoke (macos-latest)": "macos-latest",
    "windows-default-compile": "windows-latest",
    "windows-hooks-compile (--no-default-features --features hooks,advisor,lsp,multimodal,pdf)": "windows-latest",
    "windows-hooks-compile (--no-default-features --features hooks,js,subagents,skills,sandbox)": "windows-latest",
    "windows-arm64-compile": "windows-11-arm",
    "linux-sandbox-policy": "ubuntu-22.04",
    "windows-worker-launcher-unit": "windows-latest",
    "macos-gym-ownership": "macos-latest",
    **{
        f"platform-paths ({os}, {name}, {mcp})" if not args else f"platform-paths ({os}, {name}, {args}, {mcp})": os
        for os in OS_ROWS
        for name, (args, mcp) in PLATFORM_PATH_FEATURES.items()
        if os != "macos-latest" or name == "default"
    },
    "platform-path-negative-controls": "ubuntu-latest",
    **{f"platform-path-install-smoke ({os})": os for os in OS_ROWS},
    **{f"mcp-stdio ({os})": os for os in OS_ROWS},
    **{f"lsp-lifecycle ({os})": os for os in OS_ROWS},
    "install (ubuntu-latest)": "ubuntu-latest",
    "install (macos-latest)": "macos-latest",
    "windows-msi": "windows-latest",
    "package": "ubuntu-latest",
    "dependency-policy": "ubuntu-latest",
    "ci-success": "ubuntu-latest",
}
# The `test` and `clippy` families are generated above from TEST_MATRIX and
# CLIPPY_MATRIX (the same literal tables the family resolver uses).
ORDINARY_ROWS.update(EXPECTED_ROWS["test"])
ORDINARY_ROWS.update(EXPECTED_ROWS["clippy"])
# Native Phase 6 gate rows (the `needs` of phase6-cross-platform-gate and the
# aggregate itself). `linux-sandbox-policy` is also an ordinary row.
NATIVE_ROWS: dict[str, str] = {
    "linux-sandbox-policy": "ubuntu-22.04",
    "macos-worker-containment-gate (macos-15)": "macos-15",
    "macos-worker-containment-gate (macos-26)": "macos-26",
    "windows-general-sandbox-policy": "windows-latest",
    "windows-worker-containment-gate": "windows-latest",
    "phase6-cross-platform-gate": "ubuntu-latest",
}
# Jobs that a main push run skips by design: the tag-only lookup and the heavy
# gates (a skipped matrix job is reported once under its unexpanded name).
BY_DESIGN_SKIPPED = frozenset({
    "tag-ci-evidence",
    "macos-worker-containment-gate",
    "windows-worker-containment-gate",
    "windows-general-sandbox-policy",
    "phase6-cross-platform-gate",
})
PRETAG_KEYS = {
    "sha", "main_run_id", "main_run_attempt", "main_job_ids",
    "gates_run_id", "gates_run_attempt", "gates_job_ids",
}
MAX_CANDIDATE_RUNS = 5


def positive_id(value: Any) -> bool:
    return type(value) is int and value > 0


def valid_evidence(value: str, sha: str, family: str) -> bool:
    """Validate the resolver's exact-SHA proof in the aggregate job."""

    try:
        evidence = json.loads(value)
    except (ValueError, TypeError):
        return False
    if (
        family not in EXPECTED_ROWS
        or not isinstance(sha, str)
        or not SHA_PATTERN.fullmatch(sha)
        or not isinstance(evidence, dict)
        or evidence.keys() != {"sha", "run_id", "run_attempt", "job_ids"}
        or evidence["sha"] != sha
        or not positive_id(evidence["run_id"])
        or type(evidence["run_attempt"]) is not int
        or evidence["run_attempt"] != 1
    ):
        return False
    ids = evidence["job_ids"]
    return (
        isinstance(ids, list)
        and len(ids) == len(EXPECTED_ROWS[family])
        and all(positive_id(job_id) for job_id in ids)
        and ids == sorted(set(ids))
    )


def valid_pretag_evidence(value: Any, sha: str) -> bool:
    """Validate the pre-tag resolver's exact-SHA proof (strict closed schema)."""

    if not isinstance(value, str) or not isinstance(sha, str) or not SHA_PATTERN.fullmatch(sha):
        return False
    try:
        evidence = json.loads(value)
    except ValueError:
        return False
    if (
        not isinstance(evidence, dict)
        or evidence.keys() != PRETAG_KEYS
        or evidence["sha"] != sha
        or not positive_id(evidence["main_run_id"])
        or not positive_id(evidence["gates_run_id"])
        or evidence["main_run_id"] == evidence["gates_run_id"]
        or not positive_id(evidence["main_run_attempt"])
        or not positive_id(evidence["gates_run_attempt"])
    ):
        return False
    for key, expected in (("main_job_ids", ORDINARY_ROWS), ("gates_job_ids", NATIVE_ROWS)):
        ids = evidence[key]
        if not (
            isinstance(ids, list)
            and len(ids) == len(expected)
            and all(positive_id(job_id) for job_id in ids)
            and ids == sorted(set(ids))
        ):
            return False
    return True


def gh_api(path: str) -> dict[str, Any]:
    result = subprocess.run(
        ["gh", "api", "--hostname", "github.com", "-H", "Accept: application/vnd.github+json", path],
        check=True,
        capture_output=True,
        timeout=8,
    )
    payload = json.loads(result.stdout)
    if not isinstance(payload, dict):
        raise ValueError("expected API object")
    return payload


def list_records(api: Api, path: str, key: str, **filters: str) -> list[dict[str, Any]]:
    """Fetch bounded complete listing and reject duplicate IDs or unstable totals."""

    total = None
    records: dict[int, dict[str, Any]] = {}
    for page in range(1, MAX_PAGES + 1):
        query = urlencode(dict(filters, per_page=PAGE_SIZE, page=page))
        payload = api(f"{path}?{query}")
        count = payload.get("total_count")
        rows = payload.get(key)
        if (
            type(count) is not int
            or not 0 <= count <= MAX_PAGES * PAGE_SIZE
            or (total is not None and count != total)
            or not isinstance(rows, list)
            or len(rows) != min(PAGE_SIZE, count - len(records))
        ):
            raise ValueError("incomplete API listing")
        total = count
        for row in rows:
            if not isinstance(row, dict) or not positive_id(row.get("id")) or row["id"] in records:
                raise ValueError("ambiguous API listing")
            records[row["id"]] = row
        if len(records) == total:
            return list(records.values())
    raise ValueError("API listing exceeded page limit")


def recent(timestamp: Any, now: datetime) -> bool:
    if not isinstance(timestamp, str):
        return False
    try:
        time = datetime.fromisoformat(timestamp.replace("Z", "+00:00"))
    except ValueError:
        return False
    return time.tzinfo is not None and timedelta(0) <= now - time <= MAX_AGE


def source_run(run: dict[str, Any], workflow_id: int, repository: str, sha: str, now: datetime) -> bool:
    base_repo = run.get("repository")
    head_repo = run.get("head_repository")
    return (
        positive_id(run.get("workflow_id"))
        and run["workflow_id"] == workflow_id
        and run.get("path") == WORKFLOW_PATH
        and run.get("head_sha") == sha
        and run.get("head_branch") == "main"
        and run.get("event") == "push"
        and run.get("status") == "completed"
        and run.get("conclusion") == "success"
        and type(run.get("run_attempt")) is int
        and run["run_attempt"] == 1
        and recent(run.get("run_started_at"), now)
        and isinstance(base_repo, dict)
        and isinstance(head_repo, dict)
        and base_repo.get("full_name") == repository
        and head_repo.get("full_name") == repository
        and positive_id(base_repo.get("id"))
        and positive_id(head_repo.get("id"))
        and head_repo["id"] == base_repo["id"]
    )


def row_passed(job: dict[str, Any], label: str, run_id: int, sha: str, now: datetime) -> bool:
    if (
        not positive_id(job.get("run_id"))
        or job["run_id"] != run_id
        or job.get("head_sha") != sha
        or job.get("labels") != [label]
        or job.get("status") != "completed"
        or job.get("conclusion") != "success"
        or not recent(job.get("completed_at"), now)
        or not isinstance(job.get("steps"), list)
    ):
        return False
    required = (*EXPECTED_STEPS[job["name"]], PROOF_STEP)
    actual = {}
    for step in job["steps"]:
        if not isinstance(step, dict) or not isinstance(step.get("name"), str):
            return False
        name = step["name"]
        if name not in required:
            continue
        if (
            name in actual
            or step.get("status") != "completed"
            or step.get("conclusion") != "success"
            or not positive_id(step.get("number"))
        ):
            return False
        actual[name] = step["number"]
    return actual.keys() == set(required) and all(
        actual[name] < actual[PROOF_STEP] for name in EXPECTED_STEPS[job["name"]]
    )


def resolve(api: Api, repository: str, sha: str, now: datetime) -> dict[str, dict[str, Any]]:
    """Resolve each full family from one successful first attempt."""

    if not REPOSITORY_PATTERN.fullmatch(repository) or not SHA_PATTERN.fullmatch(sha):
        return {}
    actions = f"repos/{repository}/actions"
    workflow = api(f"{actions}/workflows/ci.yml")
    workflow_id = workflow.get("id")
    if not positive_id(workflow_id) or workflow.get("path") != WORKFLOW_PATH:
        return {}
    runs = list_records(
        api, f"{actions}/workflows/{workflow_id}/runs", "workflow_runs",
        branch="main", event="push", head_sha=sha,
    )
    sources = [run for run in runs if source_run(run, workflow_id, repository, sha, now)]
    if len(sources) != 1:
        return {}
    run_id = sources[0]["id"]
    jobs = list_records(api, f"{actions}/runs/{run_id}/attempts/1/jobs", "jobs")
    proofs = {}
    for family, expected in EXPECTED_ROWS.items():
        rows = [
            job for job in jobs
            if isinstance(job.get("name"), str)
            and (job["name"] == family or job["name"].startswith(f"{family} ("))
        ]
        if len(rows) == len(expected) and {job["name"] for job in rows} == expected.keys() and all(
            row_passed(job, expected[job["name"]], run_id, sha, now) for job in rows
        ):
            proofs[family] = {
                "sha": sha,
                "run_id": run_id,
                "run_attempt": 1,
                "job_ids": sorted(job["id"] for job in rows),
            }
    return proofs


def pretag_run(
    run: dict[str, Any], workflow_id: int, repository: str, sha: str, event: str, now: datetime
) -> bool:
    """A completed successful same-repository main run of ci.yml for this SHA.

    Unlike `source_run`, a rerun (attempt > 1) is acceptable: the caller checks
    the latest attempt's complete job list instead.
    """

    base_repo = run.get("repository")
    head_repo = run.get("head_repository")
    return (
        positive_id(run.get("id"))
        and positive_id(run.get("workflow_id"))
        and run["workflow_id"] == workflow_id
        and run.get("path") == WORKFLOW_PATH
        and run.get("head_sha") == sha
        and run.get("head_branch") == "main"
        and run.get("event") == event
        and run.get("status") == "completed"
        and run.get("conclusion") == "success"
        and positive_id(run.get("run_attempt"))
        and recent(run.get("run_started_at"), now)
        and isinstance(base_repo, dict)
        and isinstance(head_repo, dict)
        and base_repo.get("full_name") == repository
        and head_repo.get("full_name") == repository
        and positive_id(base_repo.get("id"))
        and positive_id(head_repo.get("id"))
        and head_repo["id"] == base_repo["id"]
    )


def green_rows(
    jobs: list[dict[str, Any]], expected: dict[str, str], run_id: int, sha: str, now: datetime,
    *, closed: bool,
) -> list[int] | None:
    """Job IDs of `expected` rows when every one is exactly one green row.

    With `closed`, every other row must also be a by-design skipped job, so an
    unknown job (workflow drift) or a skipped ordinary row rejects the run.
    """

    found: dict[str, dict[str, Any]] = {}
    for job in jobs:
        name = job.get("name")
        if not isinstance(name, str) or name in found:
            return None
        found[name] = job
    for name, job in found.items():
        if name in expected:
            continue
        if closed and not (name in BY_DESIGN_SKIPPED and job.get("conclusion") == "skipped"):
            return None
    ids = []
    for name, label in expected.items():
        job = found.get(name)
        if (
            job is None
            or not positive_id(job.get("id"))
            or not positive_id(job.get("run_id"))
            or job["run_id"] != run_id
            or job.get("head_sha") != sha
            or job.get("labels") != [label]
            or job.get("status") != "completed"
            or job.get("conclusion") != "success"
            or not recent(job.get("completed_at"), now)
        ):
            return None
        ids.append(job["id"])
    return sorted(ids) if len(set(ids)) == len(ids) else None


def candidate_proof(
    api: Api, actions: str, runs: list[dict[str, Any]], workflow_id: int, repository: str,
    sha: str, event: str, expected: dict[str, str], now: datetime, *, closed: bool,
) -> tuple[int, int, list[int]] | None:
    """The newest qualifying run whose latest-attempt job list is entirely green."""

    candidates = sorted(
        (run for run in runs if pretag_run(run, workflow_id, repository, sha, event, now)),
        key=lambda run: run["id"], reverse=True,
    )
    for run in candidates[:MAX_CANDIDATE_RUNS]:
        jobs = list_records(api, f"{actions}/runs/{run['id']}/attempts/{run['run_attempt']}/jobs", "jobs")
        ids = green_rows(jobs, expected, run["id"], sha, now, closed=closed)
        if ids is not None:
            return run["id"], run["run_attempt"], ids
    return None


def resolve_pretag(api: Api, repository: str, sha: str, now: datetime) -> dict[str, Any] | None:
    """Both pre-tag proofs for exactly this commit, or None."""

    if not REPOSITORY_PATTERN.fullmatch(repository) or not SHA_PATTERN.fullmatch(sha):
        return None
    actions = f"repos/{repository}/actions"
    workflow = api(f"{actions}/workflows/ci.yml")
    workflow_id = workflow.get("id")
    if not positive_id(workflow_id) or workflow.get("path") != WORKFLOW_PATH:
        return None
    proofs = {}
    for event, expected, closed in (
        ("push", ORDINARY_ROWS, True), ("workflow_dispatch", NATIVE_ROWS, False)
    ):
        runs = list_records(
            api, f"{actions}/workflows/{workflow_id}/runs", "workflow_runs",
            branch="main", event=event, head_sha=sha,
        )
        proofs[event] = candidate_proof(
            api, actions, runs, workflow_id, repository, sha, event, expected, now, closed=closed
        )
        if proofs[event] is None:
            return None
    (main_id, main_attempt, main_ids), (gates_id, gates_attempt, gates_ids) = (
        proofs["push"], proofs["workflow_dispatch"]
    )
    return {
        "sha": sha,
        "main_run_id": main_id,
        "main_run_attempt": main_attempt,
        "main_job_ids": main_ids,
        "gates_run_id": gates_id,
        "gates_run_attempt": gates_attempt,
        "gates_job_ids": gates_ids,
    }


def pretag_main() -> int:
    """Write `pretag_evidence`; any failure leaves it empty (full tag CI)."""

    sha = os.getenv("GITHUB_SHA", "")
    value = ""
    try:
        if (
            os.getenv("GITHUB_EVENT_NAME") == "push"
            and os.getenv("GITHUB_REF", "").startswith("refs/tags/v")
            and os.getenv("GH_TOKEN")
        ):
            proof = resolve_pretag(
                gh_api, os.getenv("GITHUB_REPOSITORY", ""), sha, datetime.now(timezone.utc)
            )
            candidate = json.dumps(proof, separators=(",", ":")) if proof else ""
            if candidate and valid_pretag_evidence(candidate, sha):
                value = candidate
    except Exception:  # noqa: BLE001 - a resolver failure must never skip a job
        value = ""
    if value:
        print(f"Accepted pre-tag evidence for {sha}: {value}")
    else:
        print("Pre-tag CI evidence unavailable. Running the full tag CI.")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        # A later GITHUB_OUTPUT line wins, so this overrides the diff-based
        # code=true of the same step: evidence skips the jobs it covers.
        output.write(f"pretag_evidence={value}\n")
        if value:
            output.write("code=false\n")
    return 0


def main() -> int:
    if "--pretag" in sys.argv[1:]:
        return pretag_main()
    proofs: dict[str, dict[str, Any]] = {}
    sha = os.getenv("GITHUB_SHA", "")
    if (
        os.getenv("GITHUB_EVENT_NAME") == "push"
        and os.getenv("GITHUB_REF", "").startswith("refs/tags/v")
        and os.getenv("GH_TOKEN")
    ):
        try:
            proofs = resolve(
                gh_api, os.getenv("GITHUB_REPOSITORY", ""), sha,
                datetime.now(timezone.utc),
            )
        except (OSError, ValueError, subprocess.SubprocessError):
            # API and malformed input errors must leave the ordinary jobs enabled.
            print("Exact main CI evidence unavailable. Running the ordinary tag jobs.")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        for family in EXPECTED_ROWS:
            proof = proofs.get(family)
            value = json.dumps(proof, separators=(",", ":")) if proof else ""
            if value and not valid_evidence(value, sha, family):
                print(f"Invalid {family} evidence. Running the fresh tag matrix.")
                value = ""
            output.write(f"{family}_evidence={value}\n")
            if value:
                print(f"Accepted {family} evidence from {os.environ['GITHUB_REPOSITORY']} {WORKFLOW_PATH} {value}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
