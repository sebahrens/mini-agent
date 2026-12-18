#!/usr/bin/env python3
"""Find recent exact-commit main CI evidence for ordinary release-tag jobs."""

from __future__ import annotations

from datetime import datetime, timedelta, timezone
import json
import os
import re
import subprocess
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


def main() -> int:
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
