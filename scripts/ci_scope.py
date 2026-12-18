#!/usr/bin/env python3
"""Classify a CI diff as `docs`, `tests`, `vscode-dev-deps` or `code` (mini-agent-m7wn5).

The `changes` job and pass fingerprints share the non-build input rules here.
The workflow first uses --filter for the docs-only decision, then refines the
answer: a diff whose every non-documentation path is test-only *by path* gets
the `tests` scope, which runs fmt/policy, Linux clippy and the Linux test rows
and skips the macOS/Windows rows, platform smokes, packaging, install, VS Code
and the heavy gates. A verified VS Code devDependency patch keeps the extension,
Windows default compilation, and Corresponding Source gates. A test path that is platform specific also keeps its
platform's rows.

Production files with inline `#[cfg(test)]` modules are code: only the path
decides. The script fails open everywhere: an unresolvable base, a missing
history, a tag/schedule/dispatch event or any error reports `code` with every
platform enabled, which is the full matrix.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from typing import Callable, Iterable, NamedTuple

# Only known, non-build data is exempt. Unknown JSON and other data still run
# the matrix; extensions alone cannot distinguish evidence from fixtures.
DOCS_ONLY = re.compile(r"^(docs/|\.beads/|reports/|research_notes/|[^/]*\.md$|editors/vscode/.*\.md$)")
CONSUMED_DOCS = re.compile(
    r"^(docs/agent/|docs/specs/|docs/benchmarks/|docs/vscode-acp-setup\.md$|SOURCE\.md$|LICENSE)"
)
RECORDS = re.compile(r"^docs/(reviews|plans|decisions)/")
REPOSITORY_METADATA = re.compile(
    r"^(\.github/(ISSUE_TEMPLATE/|PULL_REQUEST_TEMPLATE/|PULL_REQUEST_TEMPLATE\.md$|"
    r"CODEOWNERS$|dependabot\.yml$))"
)
TEST_PATH = re.compile(r"^(src/tests/|src/.+/tests/|tests/)|_tests\.rs$")
PLATFORM_NAMES = {
    "windows": "windows",
    "appcontainer": "windows",
    "lpac": "windows",
    "macos": "macos",
    "seatbelt": "macos",
}
# Both whole-file and per-item attributes can introduce platform-only tests.
# This conservatively collects markers, rather than evaluating Rust cfg logic.
PLATFORM_CFG = re.compile(
    r"(?ms)^\s*#!?\s*\[\s*cfg(?:_attr)?\s*\((?P<body>.*?)\)\s*\]"
)

VSCODE_SCOPE = "vscode-dev-deps"
VSCODE_MANIFEST = "editors/vscode/package.json"
VSCODE_LOCK = "editors/vscode/package-lock.json"
VSCODE_INPUTS = {VSCODE_MANIFEST, VSCODE_LOCK}
VSCODE_RECORDS = {".beads/issues.jsonl"}
SHA = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
NPM_PIN = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
NPM_MAX_VERSION_COMPONENT = (1 << 53) - 1
NPM_NAME = re.compile(r"(?:@[a-z0-9][a-z0-9._-]*/)?[a-z0-9][a-z0-9._-]*")

ALL_OS = ("ubuntu-latest", "macos-latest")


class Scope(NamedTuple):
    scope: str  # docs | tests | vscode-dev-deps | code
    macos: bool
    windows: bool


FULL = Scope("code", True, True)


def is_docs(path: str) -> bool:
    """Inputs that need only the unconditional formatting/repository policy job."""

    if CONSUMED_DOCS.match(path):
        return False
    if RECORDS.match(path) or REPOSITORY_METADATA.match(path):
        return True
    if not DOCS_ONLY.match(path):
        return False
    return not (path.startswith("docs/") and not path.endswith(".md"))


def is_test_path(path: str) -> bool:
    return TEST_PATH.search(path) is not None


def platforms(path: str, source: str | None = None) -> set[str]:
    """Platforms (`windows`, `macos`) a test path is specific to."""

    found = {p for token, p in PLATFORM_NAMES.items() if token in path.lower()}
    if source:
        for match in PLATFORM_CFG.finditer(source):
            body = match.group("body")
            if "windows" in body:
                found.add("windows")
            if "macos" in body or re.search(r"\bunix\b", body):
                found.add("macos")
            # Complemented platform predicates can select either native OS
            # without naming it, e.g. not(unix) selects Windows. Keep both
            # rather than pretending to evaluate arbitrary nested Rust cfg.
            if re.search(r"\bnot\s*\(", body) and re.search(r"\b(windows|macos|unix|linux)\b", body):
                found.update(("macos", "windows"))
    return found


def classify(paths: Iterable[str], read: Callable[[str], str | None] | None = None) -> Scope:
    """Classify changed paths. `read` returns a path's text, or None."""

    macos = windows = False
    saw_test = False
    for path in paths:
        if not path:
            continue
        if is_docs(path):
            continue
        if not is_test_path(path):
            return FULL
        saw_test = True
        source = read(path) if read else None
        found = platforms(path, source)
        macos = macos or "macos" in found
        windows = windows or "windows" in found
    if not saw_test:
        return Scope("docs", False, False)
    return Scope("tests", macos, windows)


def strict_json_object(source: str) -> dict:
    def unique_object(pairs):
        fields = {}
        for key, value in pairs:
            if key in fields:
                raise ValueError(f"duplicate JSON key {key!r}")
            fields[key] = value
        return fields

    def invalid_constant(value):
        raise ValueError(f"invalid JSON constant {value}")

    # The pinned manifests and lockfile use integers. Fail full on fractional
    # numbers instead of losing precision when checking whether fields changed.
    value = json.loads(source, object_pairs_hook=unique_object,
                       parse_float=invalid_constant, parse_constant=invalid_constant)
    if not isinstance(value, dict):
        raise ValueError("expected a JSON object")
    return value


def patch_increase(before: object, after: object) -> bool:
    if not isinstance(before, str) or not isinstance(after, str):
        return False
    old, new = NPM_PIN.fullmatch(before), NPM_PIN.fullmatch(after)
    if not old or not new or old.groups()[:2] != new.groups()[:2]:
        return False
    components = tuple(map(int, new.groups()))
    return max(components) <= NPM_MAX_VERSION_COMPONENT and int(old[3]) < components[2]


def without(fields: dict, *keys: str) -> dict:
    return {key: value for key, value in fields.items() if key not in keys}


def same_json(left: object, right: object) -> bool:
    # Python considers True equal to 1, unlike the JSON values npm consumes.
    return json.dumps(left, sort_keys=True) == json.dumps(right, sort_keys=True)


def vscode_dev_patch(before: dict[str, str], after: dict[str, str]) -> bool:
    old_manifest, new_manifest = (strict_json_object(tree[VSCODE_MANIFEST]) for tree in (before, after))
    if not same_json(without(old_manifest, "devDependencies"), without(new_manifest, "devDependencies")):
        return False
    old_pins, new_pins = (manifest["devDependencies"] for manifest in (old_manifest, new_manifest))
    if not isinstance(old_pins, dict) or not isinstance(new_pins, dict) or old_pins.keys() != new_pins.keys():
        return False
    changed = {name for name in old_pins if not same_json(old_pins[name], new_pins[name])}
    if not changed or not all(NPM_NAME.fullmatch(name) and patch_increase(old_pins[name], new_pins[name])
                              for name in changed):
        return False

    old_lock, new_lock = (strict_json_object(tree[VSCODE_LOCK]) for tree in (before, after))
    if (any(type(lock.get("lockfileVersion")) is not int or lock["lockfileVersion"] != 3
            for lock in (old_lock, new_lock))
            or not same_json(without(old_lock, "packages"), without(new_lock, "packages"))):
        return False
    old_packages, new_packages = (lock["packages"] for lock in (old_lock, new_lock))
    if (not isinstance(old_packages, dict) or not isinstance(new_packages, dict)
            or old_packages.keys() != new_packages.keys()):
        return False
    old_root, new_root = old_packages[""], new_packages[""]
    if (not isinstance(old_root, dict) or not isinstance(new_root, dict)
            or not same_json(old_root.get("devDependencies"), old_pins)
            or not same_json(new_root.get("devDependencies"), new_pins)
            or not same_json(without(old_root, "devDependencies"), without(new_root, "devDependencies"))):
        return False
    direct_entries = {f"node_modules/{name}": name for name in changed}
    if not direct_entries.keys() <= old_packages.keys():
        return False
    for path in old_packages.keys() - {""}:
        old, new = old_packages[path], new_packages[path]
        name = direct_entries.get(path)
        if name is None:
            if not same_json(old, new):
                return False
            continue
        for entry, pins in ((old, old_pins), (new, new_pins)):
            version = pins[name]
            tarball = name.split("/")[-1]
            if (not isinstance(entry, dict) or entry.get("dev") is not True
                    or "link" in entry or "inBundle" in entry
                    or entry.get("version") != version
                    or entry.get("resolved") != f"https://registry.npmjs.org/{name}/-/{tarball}-{version}.tgz"
                    or not isinstance(entry.get("integrity"), str)
                    or not re.fullmatch(r"sha512-[A-Za-z0-9+/]{86}==", entry["integrity"])):
                return False
        tarball_fields = ("version", "resolved", "integrity")
        if (old["integrity"] == new["integrity"]
                or not same_json(without(old, *tarball_fields), without(new, *tarball_fields))):
            return False
    return True


def vscode_tree(revision: str, git: Callable[..., str], paths: set[str]) -> dict[str, str]:
    for path in sorted(paths):
        entry = git("--literal-pathspecs", "ls-tree", "-z", revision, "--", path)
        if not entry.startswith("100644 blob "):
            raise ValueError("VS Code scope requires existing regular tracked files")
    return {path: git("show", f"{revision}:{path}") for path in sorted(VSCODE_INPUTS)}


def test_os_json(scope: Scope) -> str:
    rows = ALL_OS if scope.scope != "tests" or scope.macos else ALL_OS[:1]
    return "[" + ",".join(f'"{row}"' for row in rows) + "]"


def resolve(env: dict[str, str], run=subprocess.run, report: Callable[[str], None] | None = None,
            *, allow_vscode: bool = True) -> Scope:
    """Scope for a workflow event; anything doubtful is the full matrix."""

    def decided(scope: Scope, reason: str) -> Scope:
        if report:
            report(f"CI impact: {reason}")
        return scope

    event = env.get("EVENT", "")
    if event == "workflow_dispatch" and env.get("SCOPE") in (
        "windows-command-family", "windows-session-storage"
    ):
        return decided(Scope("docs", False, False), f"selected manual proof {env['SCOPE']}")
    if event not in ("push", "pull_request"):
        return decided(FULL, "full event policy (not a branch push or pull request)")
    if env.get("GITHUB_REF", "").startswith("refs/tags/"):
        return decided(FULL, "tag builds require the full matrix")
    base = env.get("BASE_SHA", "")
    head = env.get("HEAD_SHA", "")
    if not base or set(base) == {"0"} or not head:
        return decided(FULL, "missing base/head revision; running the full matrix")
    target = base
    source_revisions = (base, head)
    try:
        run(
            ["git", "cat-file", "-e", f"{base}^{{commit}}"],
            capture_output=True,
            text=True,
            check=True,
        )
        if event == "pull_request":
            common = run(
                ["git", "merge-base", "--all", base, head],
                capture_output=True, text=True, check=True,
            ).stdout.split()
            if len(common) != 1 or not SHA.fullmatch(common[0]):
                return decided(FULL, "PR merge base unavailable or ambiguous; running the full matrix")
            # Only PR-owned changes select jobs. For a changed Rust test, also
            # retain markers added on the target branch that the merge inherits.
            source_revisions = tuple(dict.fromkeys((common[0], base, head)))
            base = common[0]
        diff = run(
            ["git", "diff", "--no-renames", "--name-only", "-z", base, head, "--"],
            capture_output=True,
            text=True,
            check=True,
        )
    except (OSError, subprocess.CalledProcessError):
        return decided(FULL, "revision history or diff unavailable; running the full matrix")
    # Include both sides of moves: moving code into reviews still removes code.
    # NUL delimiters preserve filenames with newlines or Git quoting characters.
    paths = [path for path in diff.stdout.split("\0") if path]
    if report:
        omitted = f"; {len(paths) - 20} more omitted" if len(paths) > 20 else ""
        report(f"Changed paths ({len(paths)}): {json.dumps(paths[:20])}{omitted}")

    if allow_vscode and VSCODE_INPUTS <= set(paths) <= VSCODE_INPUTS | VSCODE_RECORDS:
        def git(*args: str) -> str:
            return run(["git", *args], capture_output=True, text=True, encoding="utf-8", check=True).stdout

        try:
            if not all(SHA.fullmatch(revision) for revision in (base, target, head)):
                raise ValueError("VS Code scope requires complete commit IDs")
            ref = env.get("GITHUB_REF", "")
            if event == "push" and not ref.startswith("refs/heads/"):
                raise ValueError("VS Code push scope requires a branch ref")
            if event == "pull_request" and not re.fullmatch(r"refs/pull/[1-9][0-9]*/merge", ref):
                raise ValueError("VS Code PR scope requires a merge ref")
            scoped_paths = set(paths)
            proposed = vscode_tree(head, git, scoped_paths)
            if not vscode_dev_patch(vscode_tree(base, git, scoped_paths), proposed):
                raise ValueError("VS Code inputs exceed a pinned devDependency patch")
            tested = env.get("GITHUB_SHA", "")
            if not SHA.fullmatch(tested) or git("rev-parse", "HEAD").strip() != tested:
                raise ValueError("tested checkout does not match the workflow commit")
            if event == "pull_request":
                if git("rev-list", "--parents", "-n", "1", tested).split() != [tested, target, head]:
                    raise ValueError("tested checkout is not the expected PR merge")
                merged_diff = set(filter(None, git("diff", "--no-renames", "--name-only", "-z",
                                                   target, tested, "--").split("\0")))
                if not VSCODE_INPUTS <= merged_diff <= VSCODE_INPUTS | VSCODE_RECORDS:
                    raise ValueError("tested merge has additional changes")
                merged = vscode_tree(tested, git, merged_diff)
                if merged != proposed or not vscode_dev_patch(vscode_tree(target, git, merged_diff), merged):
                    raise ValueError("tested merge does not isolate the proposed devDependency patch")
            elif tested != head:
                raise ValueError("tested checkout is not the push head")
        except (ValueError, KeyError, OSError, subprocess.CalledProcessError):
            return decided(FULL, "VS Code devDependency patch could not be verified; running the full matrix")
        return decided(Scope(VSCODE_SCOPE, False, True), "verified VS Code devDependency patch")

    def read(path: str) -> str | None:
        if not path.endswith(".rs"):
            return None
        versions = []
        for revision in source_revisions:
            entry = run(
                ["git", "--literal-pathspecs", "ls-tree", "-z", revision, "--", path],
                capture_output=True, text=True, encoding="utf-8", errors="replace", check=True,
            ).stdout
            if not entry:
                # An added or deleted file exists on only one side of the diff.
                continue
            mode = entry.split(" ", 1)[0]
            if mode not in ("100644", "100755"):
                raise OSError("changed Rust test is not a regular tracked file")
            versions.append(run(
                ["git", "show", f"{revision}:{path}"],
                capture_output=True, text=True, encoding="utf-8", errors="replace", check=True,
            ).stdout)
        if not versions:
            raise OSError("changed Rust test could not be read from either revision")
        return "\n".join(versions)

    try:
        scope = classify(paths, read)
    except (OSError, subprocess.CalledProcessError):
        return decided(FULL, "test source unavailable; running the full matrix")
    if scope.scope == "docs":
        reason = "only non-build records/documentation; skipping the expensive matrix"
    elif scope.scope == "tests":
        reason = f"test-only inputs; retain macOS={scope.macos}, Windows={scope.windows}"
    else:
        reason = "build or unknown inputs changed; running the full matrix"
    return decided(scope, reason)


def render(scope: Scope) -> str:
    full = scope.scope not in ("tests", VSCODE_SCOPE)
    values = {
        "scope": scope.scope,
        "full": str(full).lower(),
        "macos": str(full or scope.macos).lower(),
        "windows": str(full or scope.windows).lower(),
        "test_os": test_os_json(scope),
    }
    return "".join(f"{key}={value}\n" for key, value in values.items())


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--filter", action="store_true", help="Emit the workflow code filter")
    args = parser.parse_args()
    try:
        scope = resolve(dict(os.environ), report=print, allow_vscode=not args.filter)
    except Exception as error:  # fail open on any doubt
        print(f"scope classification failed ({error}); running the full matrix")
        scope = FULL
    # The second workflow step runs only after code=true. Fail open if it gets
    # a contradictory docs result; docs-only runs leave its defaults untouched.
    text = (
        f"code={str(scope.scope != 'docs').lower()}\n"
        if args.filter else render(FULL if scope.scope == "docs" else scope)
    )
    print(text, end="")
    output = os.environ.get("GITHUB_OUTPUT")
    if output:
        with open(output, "a", encoding="utf-8") as handle:
            handle.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
