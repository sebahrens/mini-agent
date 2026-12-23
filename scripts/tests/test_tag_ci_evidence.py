"""Exercise tag CI proof resolution without making live Actions requests."""

import copy
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import re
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


MAIN_RUN = {**RUN, "id": 500, "run_attempt": 1}
GATES_RUN = {**RUN, "id": 600, "event": "workflow_dispatch", "run_attempt": 1}


def pretag_job(job_id: int, run_id: int, name: str, label: str, conclusion: str = "success") -> dict:
    return {
        "id": job_id,
        "run_id": run_id,
        "head_sha": SHA,
        "name": name,
        "status": "completed",
        "conclusion": conclusion,
        "completed_at": RECENT,
        "labels": [label] if conclusion != "skipped" else [],
    }


def pretag_main_jobs() -> list[dict]:
    jobs = [
        pretag_job(1000 + number, MAIN_RUN["id"], name, label)
        for number, (name, label) in enumerate(evidence.ORDINARY_ROWS.items())
    ]
    jobs += [
        pretag_job(2000 + number, MAIN_RUN["id"], name, "ubuntu-latest", "skipped")
        for number, name in enumerate(sorted(evidence.BY_DESIGN_SKIPPED))
    ]
    return jobs


def pretag_gate_jobs() -> list[dict]:
    return [
        pretag_job(3000 + number, GATES_RUN["id"], name, label)
        for number, (name, label) in enumerate(evidence.NATIVE_ROWS.items())
    ]


class PretagApi:
    """Serves one main push run and one gates dispatch run."""

    def __init__(self):
        self.runs = {"push": [copy.deepcopy(MAIN_RUN)], "workflow_dispatch": [copy.deepcopy(GATES_RUN)]}
        self.jobs = {
            (MAIN_RUN["id"], 1): pretag_main_jobs(),
            (GATES_RUN["id"], 1): pretag_gate_jobs(),
        }
        self.workflow = {"id": RUN["workflow_id"], "path": evidence.WORKFLOW_PATH}
        self.requests = []

    def __call__(self, url):
        self.requests.append(url)
        parsed = urlparse(url)
        if parsed.path.endswith("workflows/ci.yml"):
            return self.workflow
        query = parse_qs(parsed.query)
        start = (int(query["page"][0]) - 1) * evidence.PAGE_SIZE
        if parsed.path.endswith("workflows/200/runs"):
            self.assertion(query["branch"] == ["main"] and query["head_sha"] == [SHA], url)
            runs = self.runs[query["event"][0]]
            return {"total_count": len(runs), "workflow_runs": runs[start:start + evidence.PAGE_SIZE]}
        match = re.search(r"runs/(\d+)/attempts/(\d+)/jobs$", parsed.path)
        if match:
            jobs = self.jobs[(int(match[1]), int(match[2]))]
            return {"total_count": len(jobs), "jobs": jobs[start:start + evidence.PAGE_SIZE]}
        raise AssertionError(f"unexpected API path {url}")

    @staticmethod
    def assertion(condition, url):
        if not condition:
            raise AssertionError(f"unexpected query {url}")


class PretagEvidenceTests(unittest.TestCase):
    def resolve(self, api=None):
        return evidence.resolve_pretag(api or PretagApi(), REPO, SHA, NOW)

    def test_complete_main_and_gate_runs_prove_the_exact_commit(self):
        proof = self.resolve()
        self.assertEqual(proof["sha"], SHA)
        self.assertEqual((proof["main_run_id"], proof["gates_run_id"]), (500, 600))
        self.assertEqual(len(proof["main_job_ids"]), len(evidence.ORDINARY_ROWS))
        self.assertEqual(len(proof["gates_job_ids"]), len(evidence.NATIVE_ROWS))
        self.assertTrue(evidence.valid_pretag_evidence(json.dumps(proof), SHA))

    def test_expected_rows_are_the_known_row_counts(self):
        self.assertEqual(len(evidence.ORDINARY_ROWS), 74)
        self.assertEqual(len(evidence.NATIVE_ROWS), 6)
        self.assertEqual(
            {"macos-15", "macos-26"},
            {label for name, label in evidence.NATIVE_ROWS.items() if name.startswith("macos")},
        )

    def test_full_dispatch_run_with_other_rows_still_proves_the_gates(self):
        api = PretagApi()
        api.jobs[(600, 1)] += [pretag_job(4000, 600, "fmt", "ubuntu-latest", "failure")]
        self.assertIsNotNone(self.resolve(api))

    def test_rejects_wrong_main_run_properties(self):
        later = (NOW - timedelta(hours=25)).isoformat()
        for field, value in (
            ("workflow_id", 201), ("path", ".github/workflows/other.yml"),
            ("head_sha", "b" * 40), ("head_branch", "topic"), ("event", "pull_request"),
            ("event", "workflow_dispatch"),
            ("status", "in_progress"), ("conclusion", "failure"), ("conclusion", "cancelled"),
            ("run_attempt", 0), ("run_attempt", True), ("run_started_at", later),
            ("run_started_at", (NOW + timedelta(minutes=1)).isoformat()),
            ("repository", {"full_name": "fork/mini-agent", "id": 102}),
            ("head_repository", {"full_name": "fork/mini-agent", "id": 101}),
            ("head_repository", {"full_name": REPO, "id": 102}),
        ):
            with self.subTest(field=field, value=value):
                api = PretagApi()
                api.runs["push"][0][field] = value
                self.assertIsNone(self.resolve(api))

    def test_rejects_wrong_gates_run_properties(self):
        for field, value in (
            ("workflow_id", 201), ("path", ".github/workflows/other.yml"),
            ("head_sha", "b" * 40), ("head_branch", "topic"), ("event", "push"),
            ("status", "queued"), ("conclusion", "failure"), ("conclusion", "cancelled"),
            ("run_started_at", (NOW - timedelta(hours=25)).isoformat()),
            ("run_started_at", (NOW + timedelta(minutes=1)).isoformat()),
            ("head_repository", {"full_name": "fork/mini-agent", "id": 101}),
        ):
            with self.subTest(field=field, value=value):
                api = PretagApi()
                api.runs["workflow_dispatch"][0][field] = value
                self.assertIsNone(self.resolve(api))

    def test_missing_gates_run_means_no_evidence(self):
        api = PretagApi()
        api.runs["workflow_dispatch"] = []
        self.assertIsNone(self.resolve(api))

    def test_main_run_must_have_every_ordinary_row_green(self):
        stale = (NOW - timedelta(hours=25)).isoformat()
        mutations = {
            "missing row": lambda jobs: jobs.pop(0),
            "failed row": lambda jobs: jobs[3].update(conclusion="failure"),
            "cancelled row": lambda jobs: jobs[3].update(conclusion="cancelled"),
            "skipped ordinary row": lambda jobs: jobs[3].update(conclusion="skipped"),
            "in progress row": lambda jobs: jobs[3].update(status="in_progress", conclusion=None),
            "wrong runner label": lambda jobs: jobs[3].update(labels=["macos-latest"]),
            "extra label": lambda jobs: jobs[3].update(labels=[jobs[3]["labels"][0], "self-hosted"]),
            "wrong sha": lambda jobs: jobs[3].update(head_sha="b" * 40),
            "wrong run": lambda jobs: jobs[3].update(run_id=501),
            "stale row": lambda jobs: jobs[3].update(completed_at=stale),
            "duplicate row": lambda jobs: jobs.append({**jobs[3], "id": 9999}),
            "duplicate id": lambda jobs: jobs[4].update(id=jobs[3]["id"]),
            "extra unexpected skipped job": lambda jobs: jobs.append(
                pretag_job(9000, 500, "brand-new-job", "ubuntu-latest", "skipped")
            ),
            "extra unexpected green job": lambda jobs: jobs.append(
                pretag_job(9001, 500, "brand-new-job", "ubuntu-latest")
            ),
            "heavy gate not skipped": lambda jobs: next(
                job for job in jobs if job["name"] == "phase6-cross-platform-gate"
            ).update(conclusion="failure"),
            "unnamed row": lambda jobs: jobs[3].pop("name"),
        }
        for label, mutate in mutations.items():
            with self.subTest(label=label):
                api = PretagApi()
                mutate(api.jobs[(500, 1)])
                if label == "duplicate id":
                    # An ambiguous listing raises; main() maps it to no evidence.
                    with self.assertRaises(ValueError):
                        self.resolve(api)
                else:
                    self.assertIsNone(self.resolve(api))

    def test_docs_only_tests_and_vscode_scope_main_runs_do_not_qualify(self):
        skipped_by_scope = {
            "docs": lambda name: name not in ("changes", "fmt", "ci-success"),
            "tests": lambda name: name.startswith(("test (macos", "windows-", "macos-", "package", "vscode")),
            "vscode-dev-deps": lambda name: name.startswith(("test", "clippy", "all-features", "dependency")),
        }
        for scope, skipped in skipped_by_scope.items():
            with self.subTest(scope=scope):
                api = PretagApi()
                for job in api.jobs[(500, 1)]:
                    if job["name"] in evidence.ORDINARY_ROWS and skipped(job["name"]):
                        job.update(conclusion="skipped", labels=[])
                self.assertIsNone(self.resolve(api))

    def test_gates_run_must_have_every_native_gate_green_on_its_runner(self):
        stale = (NOW - timedelta(hours=25)).isoformat()
        mutations = {
            "missing gate": lambda jobs: jobs.pop(0),
            "missing macos 26 row": lambda jobs: jobs.remove(
                next(j for j in jobs if j["name"].endswith("(macos-26)"))
            ),
            "failed gate": lambda jobs: jobs[1].update(conclusion="failure"),
            "cancelled gate": lambda jobs: jobs[1].update(conclusion="cancelled"),
            "skipped gate": lambda jobs: jobs[1].update(conclusion="skipped"),
            "wrong runner label": lambda jobs: jobs[1].update(labels=["macos-14"]),
            "unexpanded macos row": lambda jobs: jobs[1].update(name="macos-worker-containment-gate"),
            "wrong sha": lambda jobs: jobs[1].update(head_sha="b" * 40),
            "wrong run": lambda jobs: jobs[1].update(run_id=601),
            "stale gate": lambda jobs: jobs[1].update(completed_at=stale),
            "duplicate gate": lambda jobs: jobs.append({**jobs[1], "id": 9999}),
        }
        for label, mutate in mutations.items():
            with self.subTest(label=label):
                api = PretagApi()
                mutate(api.jobs[(600, 1)])
                self.assertIsNone(self.resolve(api))

    def test_rerun_attempt_uses_the_latest_attempt_job_list(self):
        api = PretagApi()
        for event, run_id in (("push", 500), ("workflow_dispatch", 600)):
            api.runs[event][0]["run_attempt"] = 2
            api.jobs[(run_id, 2)] = api.jobs.pop((run_id, 1))
        # The first attempt is not consulted: poison it to prove that.
        api.jobs[(500, 1)] = []
        proof = self.resolve(api)
        self.assertEqual((proof["main_run_attempt"], proof["gates_run_attempt"]), (2, 2))
        self.assertTrue(evidence.valid_pretag_evidence(json.dumps(proof), SHA))
        self.assertTrue(any("runs/500/attempts/2/jobs" in path for path in api.requests))
        api.jobs[(600, 2)][0]["conclusion"] = "failure"
        self.assertIsNone(self.resolve(api))

    def test_newest_qualifying_run_wins_and_older_failures_are_ignored(self):
        api = PretagApi()
        api.runs["workflow_dispatch"].insert(0, {**GATES_RUN, "id": 599, "conclusion": "failure"})
        api.runs["workflow_dispatch"].insert(0, {**GATES_RUN, "id": 700, "head_branch": "topic"})
        self.assertEqual(self.resolve(api)["gates_run_id"], 600)

    def test_api_errors_and_malformed_listings_raise_or_yield_nothing(self):
        def failing(url):
            raise subprocess.CalledProcessError(1, "gh")

        with self.assertRaises(subprocess.CalledProcessError):
            self.resolve(failing)
        api = PretagApi()
        api.workflow["path"] = ".github/workflows/other.yml"
        self.assertIsNone(self.resolve(api))
        api = PretagApi()
        api.jobs[(500, 1)].append({"id": 5, "name": "x"})
        api.jobs[(500, 1)].append({"id": 5, "name": "y"})
        with self.assertRaises(ValueError):
            self.resolve(api)
        self.assertIsNone(evidence.resolve_pretag(PretagApi(), "not a repo", SHA, NOW))
        self.assertIsNone(evidence.resolve_pretag(PretagApi(), REPO, "main", NOW))

    def test_pagination_covers_more_than_one_page_of_jobs(self):
        api = PretagApi()
        api.jobs[(600, 1)] += [pretag_job(4000 + n, 600, f"other-{n}", "ubuntu-latest") for n in range(100)]
        self.assertIsNotNone(self.resolve(api))
        self.assertTrue(any("page=2" in path for path in api.requests))

    def test_schema_rejects_malformed_or_mismatched_evidence(self):
        proof = self.resolve()
        good = json.dumps(proof)
        self.assertTrue(evidence.valid_pretag_evidence(good, SHA))
        for field, value in (
            ("sha", "b" * 40), ("main_run_id", True), ("main_run_id", 0), ("gates_run_id", "600"),
            ("gates_run_id", proof["main_run_id"]), ("main_run_attempt", True),
            ("gates_run_attempt", 0), ("gates_run_attempt", 1.0),
            ("main_job_ids", proof["main_job_ids"][:-1]),
            ("main_job_ids", list(reversed(proof["main_job_ids"]))),
            ("main_job_ids", proof["main_job_ids"][:-1] + [proof["main_job_ids"][0]]),
            ("main_job_ids", [True] + proof["main_job_ids"][1:]),
            ("gates_job_ids", proof["gates_job_ids"] + [99999]),
            ("gates_job_ids", "3000"),
        ):
            with self.subTest(field=field, value=value):
                self.assertFalse(evidence.valid_pretag_evidence(json.dumps(proof | {field: value}), SHA))
        self.assertFalse(evidence.valid_pretag_evidence(good, "b" * 40))
        self.assertFalse(evidence.valid_pretag_evidence(good, "main"))
        self.assertFalse(evidence.valid_pretag_evidence(json.dumps(proof | {"extra": 1}), SHA))
        extra_missing = {key: value for key, value in proof.items() if key != "gates_run_id"}
        self.assertFalse(evidence.valid_pretag_evidence(json.dumps(extra_missing), SHA))
        for bad in ("", "null", "[]", "{", None, 7, "NaN"):
            with self.subTest(bad=bad):
                self.assertFalse(evidence.valid_pretag_evidence(bad, SHA))

    def run_main(self, env_overrides=None, api=None, resolver_error=None):
        env = {
            "GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/tags/v1.12.6",
            "GITHUB_REPOSITORY": REPO, "GITHUB_SHA": SHA, "GH_TOKEN": "fake-token",
        } | (env_overrides or {})
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "output"
            env["GITHUB_OUTPUT"] = str(output)
            kwargs = {"side_effect": resolver_error} if resolver_error else {"new": api or PretagApi()}
            with patch.dict(os.environ, env, clear=True), patch.object(evidence, "gh_api", **kwargs), \
                    patch.object(evidence, "datetime", wraps=datetime) as clock, \
                    patch.object(evidence.sys, "argv", ["tag_ci_evidence.py", "--pretag"]), \
                    patch("builtins.print") as printed:
                clock.now.return_value = NOW
                self.assertEqual(evidence.main(), 0)
                self.assertNotIn("fake-token", str(printed.call_args_list))
            return output.read_text()

    def test_main_writes_evidence_and_code_false_only_for_a_valid_tag_proof(self):
        text = self.run_main()
        lines = text.splitlines()
        self.assertTrue(lines[0].startswith("pretag_evidence={"))
        self.assertEqual(lines[1:], ["code=false"])
        self.assertTrue(evidence.valid_pretag_evidence(lines[0].split("=", 1)[1], SHA))

    def test_main_leaves_everything_enabled_on_error_gap_or_other_events(self):
        empty = "pretag_evidence=\n"
        for error in (
            subprocess.TimeoutExpired("gh", 8), OSError("boom"), ValueError("bad"),
            KeyError("unexpected"), json.JSONDecodeError("bad", "", 0), RuntimeError("anything"),
        ):
            with self.subTest(error=type(error).__name__):
                self.assertEqual(self.run_main(resolver_error=error), empty)
        api = PretagApi()
        api.runs["workflow_dispatch"] = []
        self.assertEqual(self.run_main(api=api), empty)
        for override in (
            {"GITHUB_REF": "refs/heads/main"}, {"GITHUB_EVENT_NAME": "workflow_dispatch"},
            {"GITHUB_REF": "refs/tags/release-1"}, {"GH_TOKEN": ""},
        ):
            with self.subTest(override=override):
                self.assertEqual(self.run_main(override), empty)
        self.assertEqual(self.run_main({"GITHUB_SHA": "b" * 40}), empty)
        with patch.object(evidence, "valid_pretag_evidence", return_value=False):
            self.assertEqual(self.run_main(), empty)

    def test_default_mode_is_unchanged_without_the_flag(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "output"
            env = {
                "GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/main",
                "GITHUB_OUTPUT": str(output), "GITHUB_SHA": SHA,
            }
            with patch.dict(os.environ, env, clear=True), patch.object(
                evidence.sys, "argv", ["tag_ci_evidence.py"]
            ), patch("builtins.print"):
                self.assertEqual(evidence.main(), 0)
            self.assertEqual(output.read_text(), "test_evidence=\nclippy_evidence=\n")
