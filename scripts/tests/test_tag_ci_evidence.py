"""Exercise tag CI proof resolution without making live Actions requests."""

import copy
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs, urlparse

from scripts import tag_ci_evidence as evidence

NOW = datetime(2026, 12, 18, 10, tzinfo=timezone.utc)
RECENT = (NOW - timedelta(hours=1)).isoformat()
SHA = "a" * 40
REPO = "sebahrens/mini-agent"
OWNER = {"full_name": REPO, "id": 101}
RUN = {
    "id": 300,
    "workflow_id": 200,
    "path": evidence.WORKFLOW_PATH,
    "head_sha": SHA,
    "head_branch": "main",
    "event": "push",
    "status": "completed",
    "conclusion": "success",
    "run_attempt": 1,
    "run_started_at": RECENT,
    "repository": OWNER,
    "head_repository": OWNER,
}


def make_jobs() -> list[dict]:
    rows = {**evidence.EXPECTED_ROWS["test"], **evidence.EXPECTED_ROWS["clippy"]}
    jobs = []
    for job_id, (name, label) in enumerate(rows.items(), start=400):
        names = (*evidence.EXPECTED_STEPS[name], evidence.PROOF_STEP)
        jobs.append({
            "id": job_id,
            "run_id": RUN["id"],
            "head_sha": SHA,
            "name": name,
            "status": "completed",
            "conclusion": "success",
            "completed_at": RECENT,
            "labels": [label],
            "steps": [
                {"name": step, "number": number, "status": "completed", "conclusion": "success"}
                for number, step in enumerate(names, start=1)
            ],
        })
    return jobs


class FixtureApi:
    def __init__(self):
        self.runs = [copy.deepcopy(RUN)]
        self.jobs = make_jobs()
        self.workflow = {"id": RUN["workflow_id"], "path": evidence.WORKFLOW_PATH}
        self.requests = []

    def __call__(self, url):
        self.requests.append(url)
        parsed = urlparse(url)
        if parsed.path.endswith("workflows/ci.yml"):
            return self.workflow
        query = parse_qs(parsed.query)
        self.assert_repo(parsed.path)
        start = (int(query["page"][0]) - 1) * evidence.PAGE_SIZE
        if parsed.path.endswith("workflows/200/runs"):
            if any(query[key] != [value] for key, value in (
                ("branch", "main"), ("event", "push"), ("head_sha", SHA)
            )):
                raise AssertionError(f"unexpected run query {query}")
            return {"total_count": len(self.runs), "workflow_runs": self.runs[start:start + evidence.PAGE_SIZE]}
        if parsed.path.endswith("runs/300/attempts/1/jobs"):
            return {"total_count": len(self.jobs), "jobs": self.jobs[start:start + evidence.PAGE_SIZE]}
        raise AssertionError(f"unexpected API path {url}")

    @staticmethod
    def assert_repo(path):
        if not path.startswith(f"repos/{REPO}/actions/"):
            raise AssertionError(f"unexpected repository in {path}")


class TagCiEvidenceTests(unittest.TestCase):
    def test_complete_run_proves_exact_sha_and_distinct_families(self):
        api = FixtureApi()
        proofs = evidence.resolve(api, REPO, SHA, NOW)
        self.assertEqual(set(proofs), {"test", "clippy"})
        for family, proof in proofs.items():
            self.assertTrue(evidence.valid_evidence(json.dumps(proof), SHA, family))
        self.assertEqual(len(proofs["test"]["job_ids"]), 19)
        self.assertEqual(len(proofs["clippy"]["job_ids"]), 13)
        self.assertFalse(set(proofs["test"]["job_ids"]) & set(proofs["clippy"]["job_ids"]))

    def test_rejects_wrong_workflow_and_ambiguous_runs(self):
        for field, value in (("id", True), ("path", ".github/workflows/other.yml")):
            with self.subTest(field=field):
                api = FixtureApi()
                api.workflow[field] = value
                self.assertEqual(evidence.resolve(api, REPO, SHA, NOW), {})
        api = FixtureApi()
        api.runs.append({**RUN, "id": 301})
        self.assertEqual(evidence.resolve(api, REPO, SHA, NOW), {})

    def test_rejects_wrong_run_origin_version_attempt_and_freshness(self):
        for field, value in (
            ("workflow_id", 201), ("path", ".github/workflows/other.yml"),
            ("head_sha", "b" * 40), ("head_branch", "topic"), ("event", "workflow_dispatch"),
            ("status", "in_progress"), ("conclusion", "failure"), ("run_attempt", 2),
            ("run_attempt", True), ("run_started_at", (NOW - timedelta(hours=25)).isoformat()),
            ("run_started_at", (NOW + timedelta(minutes=1)).isoformat()),
            ("repository", {"full_name": "fork/mini-agent", "id": 102}),
            ("head_repository", {"full_name": REPO, "id": 102}),
        ):
            with self.subTest(field=field, value=value):
                api = FixtureApi()
                api.runs[0][field] = value
                self.assertEqual(evidence.resolve(api, REPO, SHA, NOW), {})

    def test_partial_family_does_not_stop_other_family_from_reusing(self):
        mutations = {
            "missing": lambda jobs: jobs.pop(0),
            "duplicate": lambda jobs: jobs.append({**jobs[0], "id": 999}),
            "unknown row": lambda jobs: jobs[0].update(name="test (unknown-linux)"),
            "cached main row": lambda jobs: jobs[0]["steps"][-1].update(conclusion="skipped"),
            "wrong label": lambda jobs: jobs[0].update(labels=["macos-latest"]),
            "wrong sha": lambda jobs: jobs[0].update(head_sha="b" * 40),
            "wrong run": lambda jobs: jobs[0].update(run_id=301),
            "stale job": lambda jobs: jobs[0].update(completed_at=(NOW - timedelta(hours=25)).isoformat()),
            "repeated proof step": lambda jobs: jobs[0]["steps"].append(jobs[0]["steps"][-1]),
            "early proof": lambda jobs: jobs[0]["steps"][-1].update(number=1),
        }
        for label, mutate in mutations.items():
            with self.subTest(label=label):
                api = FixtureApi()
                mutate(api.jobs)
                self.assertEqual(evidence.resolve(api, REPO, SHA, NOW).keys(), {"clippy"})

    def test_required_lint_and_specialized_test_steps_must_succeed(self):
        for fragment, family in (
            ("Run Clippy", "clippy"),
            ("on Linux", "test"),
            ("on macOS with process-global worker isolation", "test"),
            ("Test skill runtime binding", "test"),
            ("Test macOS agent-rebuild worker reuse", "test"),
            ("Test task-level skill eval", "test"),
            ("Validate deterministic skill retrieval", "test"),
            ("Compile the full Phase 5 operations audit", "test"),
        ):
            with self.subTest(fragment=fragment):
                api = FixtureApi()
                step = next(s for job in api.jobs for s in job["steps"] if fragment in s["name"])
                step["conclusion"] = "skipped"
                self.assertNotIn(family, evidence.resolve(api, REPO, SHA, NOW))

    def test_pagination_and_incomplete_duplicate_pages(self):
        api = FixtureApi()
        api.jobs.extend({"id": job_id, "name": "unrelated"} for job_id in range(800, 900))
        self.assertEqual(evidence.resolve(api, REPO, SHA, NOW).keys(), {"test", "clippy"})
        self.assertTrue(any("attempts/1/jobs?" in path and "page=2" in path for path in api.requests))
        api.jobs[-1]["id"] = api.jobs[0]["id"]
        with self.assertRaises(ValueError):
            evidence.resolve(api, REPO, SHA, NOW)

        def truncated(url):
            result = api(url)
            if "attempts/1/jobs?" in url and "page=2" in url:
                result["jobs"].pop()
            return result

        with self.assertRaises(ValueError):
            evidence.resolve(truncated, REPO, SHA, NOW)

    def test_output_falls_back_cleanly_on_api_error_or_non_tag_event(self):
        env = {
            "GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/tags/v1.12.2",
            "GITHUB_REPOSITORY": REPO, "GITHUB_SHA": SHA, "GH_TOKEN": "fake-token",
        }
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "output"
            env["GITHUB_OUTPUT"] = str(output)
            with patch.dict(os.environ, env, clear=True), patch.object(
                evidence, "gh_api", side_effect=subprocess.TimeoutExpired("gh", 8)
            ), patch("builtins.print") as printed:
                self.assertEqual(evidence.main(), 0)
                self.assertNotIn("fake-token", str(printed.call_args_list))
            self.assertEqual(output.read_text(), "test_evidence=\nclippy_evidence=\n")
            with patch.dict(os.environ, env | {"GITHUB_REF": "refs/heads/main"}, clear=True), patch.object(
                evidence, "gh_api"
            ) as api:
                self.assertEqual(evidence.main(), 0)
                api.assert_not_called()
            output.unlink()
            with patch.dict(os.environ, env, clear=True), patch.object(
                evidence, "resolve", return_value={"test": {"sha": SHA}}
            ), patch("builtins.print"):
                self.assertEqual(evidence.main(), 0)
            self.assertEqual(output.read_text(), "test_evidence=\nclippy_evidence=\n")

    def test_aggregate_rejects_bad_or_mismatched_proofs(self):
        proof = evidence.resolve(FixtureApi(), REPO, SHA, NOW)["test"]
        for field, value in (
            ("sha", "b" * 40), ("run_id", True), ("run_attempt", 2), ("run_attempt", True),
            ("job_ids", list(reversed(proof["job_ids"]))),
            ("job_ids", proof["job_ids"][:-1]),
            ("job_ids", proof["job_ids"][:-1] + [proof["job_ids"][0]]),
        ):
            with self.subTest(field=field, value=value):
                self.assertFalse(evidence.valid_evidence(json.dumps(proof | {field: value}), SHA, "test"))
        self.assertFalse(evidence.valid_evidence("", SHA, "test"))
        self.assertFalse(evidence.valid_evidence(json.dumps(proof), SHA, "clippy"))
