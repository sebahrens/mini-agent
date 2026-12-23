from __future__ import annotations

import contextlib
import copy
import datetime as dt
import hashlib
import importlib.util
import io
import json
import os
import re
import shutil
import stat
import sys
import tempfile
import unittest
import warnings
import zipfile
from pathlib import Path
from unittest import mock


SCRIPTS = Path(__file__).parents[1]
ROOT = SCRIPTS.parent
sys.path.insert(0, str(SCRIPTS))


def load(name: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


ARTIFACTS = load("release_artifacts")
CANDIDATE = load("release_candidate")

REPOSITORY = "sebahrens/mini-agent"
SHA = "0123456789abcdef0123456789abcdef01234567"
VERSION = "1.2.3"
TAG = "v1.2.3"
NOW = dt.datetime(2026, 12, 23, 12, 0, tzinfo=dt.timezone.utc)
WORKFLOW_ID = 4242
RUN_ID = 9001


def write(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


def sums(root: Path, names: list[str], found: dict[str, Path]) -> bytes:
    lines = [
        f"{hashlib.sha256(found[name].read_bytes()).hexdigest()}  {name}\n"
        for name in sorted(names)
    ]
    return "".join(lines).encode("ascii")


def make_release_tree(root: Path) -> None:
    """A complete publication tree in the layout the candidate workflow assembles."""
    found: dict[str, Path] = {}
    for name in ARTIFACTS.expected_archive_names(TAG):
        if name.endswith("-source.tar.gz"):
            path = root / "archive-set/source" / name
        else:
            path = root / "archive-set/archives" / f"archives-{name}" / name
        write(path, f"payload of {name}\n".encode())
        found[name] = path
    write(
        root / "checksums/SHA256SUMS",
        sums(root, ARTIFACTS.expected_archive_names(TAG), found),
    )
    vscode = ARTIFACTS.expected_vscode_names(VERSION)
    for name in vscode:
        write(root / "vscode" / name, f"payload of {name}\n".encode())
        found[name] = root / "vscode" / name
    write(root / "vscode/VSIX_SHA256SUMS", sums(root, vscode, found))
    msi = ARTIFACTS.expected_msi_names()
    for name in msi:
        write(root / "windows" / name, f"payload of {name}\n".encode())
        found[name] = root / "windows" / name
    write(root / "windows/MSI_SHA256SUMS", sums(root, msi, found))


def zip_tree(root: Path, destination: Path, *, extra: list[zipfile.ZipInfo | tuple[str, bytes]] | None = None) -> None:
    with zipfile.ZipFile(destination, "w", zipfile.ZIP_STORED) as bundle:
        for path in sorted(root.rglob("*")):
            if path.is_file():
                bundle.write(path, path.relative_to(root).as_posix())
        for item in extra or []:
            with warnings.catch_warnings():
                warnings.simplefilter("ignore")  # duplicate names are the point
                if isinstance(item, tuple):
                    bundle.writestr(item[0], item[1])
                else:
                    bundle.writestr(item, b"")


def sha_of(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Scenario:
    """A fake GitHub holding one qualifying candidate run, ready to be broken."""

    def __init__(self, temporary: Path) -> None:
        self.temporary = temporary
        self.tree = temporary / "built"
        make_release_tree(self.tree)
        self.context = CANDIDATE.Context(
            repository=REPOSITORY,
            sha=SHA,
            ref_name=TAG,
            ref_type="tag",
            version=VERSION,
            now=NOW,
        )
        self.run = {
            "id": RUN_ID,
            "path": CANDIDATE.WORKFLOW_PATH,
            "workflow_id": WORKFLOW_ID,
            "event": "workflow_dispatch",
            "head_branch": "main",
            "head_sha": SHA,
            "repository": {"full_name": REPOSITORY},
            "head_repository": {"full_name": REPOSITORY},
            "status": "completed",
            "conclusion": "success",
            "run_started_at": (NOW - dt.timedelta(days=1)).isoformat(),
            "run_attempt": 1,
        }
        self.workflow = {"id": WORKFLOW_ID, "path": CANDIDATE.WORKFLOW_PATH}
        self.manifest: dict = {}
        self.release_zip = temporary / "release-set.zip"
        self.manifest_zip = temporary / "manifest.zip"
        self.release_entry: dict = {}
        self.manifest_entry: dict = {}
        self.extra_runs: list[dict] = []
        self.blobs: dict[int, Path] = {}
        self.calls: list[str] = []
        self.attestations: list[tuple[Path, object]] = []
        self.attestation_error: str | None = None
        self.rebuild()

    def rebuild(self, *, extra_zip_entries=None, manifest_zip_entries=None) -> None:
        self.manifest = CANDIDATE.build_manifest(
            self.tree,
            repository=REPOSITORY,
            commit=SHA,
            version=VERSION,
            tag=TAG,
            run_id=RUN_ID,
            run_attempt=1,
        )
        self.write_zips(extra_zip_entries, manifest_zip_entries)

    def write_zips(self, extra_zip_entries=None, manifest_zip_entries=None) -> None:
        for path in (self.release_zip, self.manifest_zip):
            path.unlink(missing_ok=True)
        zip_tree(self.tree, self.release_zip, extra=extra_zip_entries)
        manifest_file = self.temporary / CANDIDATE.MANIFEST_NAME
        manifest_file.write_text(CANDIDATE.render_manifest(self.manifest), encoding="utf-8")
        with zipfile.ZipFile(self.manifest_zip, "w") as bundle:
            bundle.write(manifest_file, CANDIDATE.MANIFEST_NAME)
            for item in manifest_zip_entries or []:
                bundle.writestr(item[0], item[1])
        self.release_entry = self.entry(1, "release-set", self.release_zip)
        self.manifest_entry = self.entry(2, "candidate-manifest", self.manifest_zip)
        self.blobs = {1: self.release_zip, 2: self.manifest_zip}

    def entry(self, identifier: int, name: str, archive: Path) -> dict:
        return {
            "id": identifier,
            "name": name,
            "expired": False,
            "size_in_bytes": archive.stat().st_size,
            "digest": "sha256:" + sha_of(archive),
            "workflow_run": {"id": RUN_ID, "head_sha": SHA},
        }

    # -- the Api protocol -------------------------------------------------
    def get_json(self, path: str, params=None):
        self.calls.append(path)
        if path == f"repos/{REPOSITORY}/actions/workflows/{CANDIDATE.WORKFLOW_FILE}":
            return self.workflow
        if path == f"repos/{REPOSITORY}/actions/workflows/{WORKFLOW_ID}/runs":
            return {"workflow_runs": [self.run, *self.extra_runs]}
        match = re.fullmatch(rf"repos/{REPOSITORY}/actions/runs/(\d+)/artifacts", path)
        if match and int(match.group(1)) == self.selected_run_id():
            wanted = (params or {}).get("name")
            entries = [self.release_entry, self.manifest_entry]
            return {"artifacts": [e for e in entries if wanted in (None, e["name"])]}
        raise AssertionError(f"unexpected API request {path}")

    def selected_run_id(self) -> int:
        return getattr(self, "artifact_run_id", RUN_ID)

    def download(self, path: str, destination: Path) -> None:
        self.calls.append(path)
        match = re.fullmatch(rf"repos/{REPOSITORY}/actions/artifacts/(\d+)/zip", path)
        assert match, path
        destination.write_bytes(self.blobs[int(match.group(1))].read_bytes())

    def verifier(self, manifest: Path, context) -> None:
        self.attestations.append((manifest, context))
        if self.attestation_error:
            raise CANDIDATE.PromotionError(self.attestation_error)

    # -- helpers ----------------------------------------------------------
    def output(self) -> Path:
        return self.temporary / "staged" / "release-set"

    def promote(self):
        return CANDIDATE.promote_safely(
            self,
            self.context,
            self.temporary / "work",
            self.output(),
            verifier=self.verifier,
        )


class ScenarioTestCase(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.scenario = Scenario(Path(directory.name))

    def assertRefused(self, reason: str | None = None):
        outcome = self.scenario.promote()
        self.assertFalse(outcome.promoted, outcome.reason)
        if reason is not None:
            self.assertRegex(outcome.reason, reason)
        self.assertFalse(self.scenario.output().exists(), "nothing may be staged")
        return outcome


class PromotionSuccessTests(ScenarioTestCase):
    def test_a_valid_candidate_is_promoted_and_staged_byte_for_byte(self) -> None:
        outcome = self.scenario.promote()

        self.assertTrue(outcome.promoted, outcome.reason)
        self.assertEqual(RUN_ID, outcome.run_id)
        self.assertEqual(VERSION, outcome.version)
        staged = self.scenario.output()
        ARTIFACTS.verify_release_set(staged, TAG, VERSION)
        self.assertEqual(
            CANDIDATE.tree_inventory(self.scenario.tree), CANDIDATE.tree_inventory(staged)
        )
        self.assertEqual(34, len(CANDIDATE.tree_inventory(staged)))
        (manifest, context), = self.scenario.attestations
        self.assertEqual(CANDIDATE.MANIFEST_NAME, manifest.name)
        self.assertEqual(SHA, context.sha)

    def test_rerun_attempts_are_accepted(self) -> None:
        self.scenario.run["run_attempt"] = 3
        self.scenario.manifest["run_attempt"] = 2
        self.scenario.write_zips()

        self.assertTrue(self.scenario.promote().promoted)

    def test_the_newest_of_several_qualifying_runs_is_used(self) -> None:
        older = dict(self.scenario.run, id=RUN_ID - 5, run_started_at=(NOW - dt.timedelta(days=3)).isoformat())
        self.scenario.extra_runs = [older]
        self.scenario.artifact_run_id = RUN_ID

        self.assertEqual(RUN_ID, self.scenario.promote().run_id)
        shutil.rmtree(self.scenario.output())

        newer = dict(
            self.scenario.run,
            id=RUN_ID + 7,
            run_started_at=(NOW - dt.timedelta(hours=1)).isoformat(),
        )
        self.scenario.extra_runs = [older, newer]
        self.scenario.artifact_run_id = RUN_ID + 7
        # Its artifacts were produced by that run: the fixture's manifest names RUN_ID.
        outcome = self.scenario.promote()
        self.assertFalse(outcome.promoted)
        self.assertIn("does not belong to the selected run", outcome.reason)

    def test_an_unqualified_newer_run_never_displaces_a_qualifying_one(self) -> None:
        failed = dict(
            self.scenario.run,
            id=RUN_ID + 1,
            conclusion="failure",
            run_started_at=(NOW - dt.timedelta(minutes=5)).isoformat(),
        )
        self.scenario.extra_runs = [failed]

        self.assertEqual(RUN_ID, self.scenario.promote().run_id)


class RunSelectionTests(ScenarioTestCase):
    def mutate_run(self, **changes) -> None:
        self.scenario.run.update(changes)

    def test_run_properties_that_disqualify_a_candidate(self) -> None:
        cases = {
            "wrong commit": {"head_sha": "f" * 40},
            "branch": {"head_branch": "feature"},
            "event": {"event": "push"},
            "schedule event": {"event": "schedule"},
            "workflow path": {"path": ".github/workflows/ci.yml"},
            "workflow path with ref": {"path": CANDIDATE.WORKFLOW_PATH + "@refs/heads/x"},
            "workflow id": {"workflow_id": WORKFLOW_ID + 1},
            "other repository": {"repository": {"full_name": "someone/else"}},
            "fork head repository": {"head_repository": {"full_name": "fork/mini-agent"}},
            "missing head repository": {"head_repository": None},
            "failed": {"conclusion": "failure"},
            "cancelled": {"conclusion": "cancelled"},
            "no conclusion": {"conclusion": None},
            "in progress": {"status": "in_progress", "conclusion": None},
            "queued": {"status": "queued", "conclusion": None},
            "too old": {"run_started_at": (NOW - dt.timedelta(days=7, seconds=1)).isoformat()},
            "in the future": {"run_started_at": (NOW + dt.timedelta(hours=2)).isoformat()},
            "no start": {"run_started_at": None},
            "naive start": {"run_started_at": "2026-12-22T12:00:00"},
            "no attempt": {"run_attempt": None},
        }
        for name, changes in cases.items():
            with self.subTest(name):
                scenario = Scenario(Path(tempfile.mkdtemp(dir=self.scenario.temporary)))
                scenario.run.update(changes)
                outcome = scenario.promote()
                self.assertFalse(outcome.promoted, outcome.reason)
                self.assertIn("no qualifying candidate run", outcome.reason)
                self.assertFalse(scenario.output().exists())

    def test_just_inside_the_age_limit_is_accepted(self) -> None:
        self.mutate_run(run_started_at=(NOW - dt.timedelta(days=6, hours=23)).isoformat())

        self.assertTrue(self.scenario.promote().promoted)

    def test_a_workflow_registered_at_another_path_is_refused(self) -> None:
        self.scenario.workflow = {"id": WORKFLOW_ID, "path": ".github/workflows/other.yml"}

        self.assertRefused("expected path")

    def test_no_runs_at_all_is_refused(self) -> None:
        self.scenario.run = {}
        self.scenario.extra_runs = []
        scenario = self.scenario
        scenario.get_json = lambda path, params=None: (  # type: ignore[method-assign]
            scenario.workflow
            if path.endswith(CANDIDATE.WORKFLOW_FILE)
            else {"workflow_runs": []}
        )

        self.assertRefused("no qualifying candidate run")

    def test_malformed_listings_are_refused(self) -> None:
        scenario = self.scenario
        scenario.get_json = lambda path, params=None: (  # type: ignore[method-assign]
            scenario.workflow if path.endswith(CANDIDATE.WORKFLOW_FILE) else {"workflow_runs": "nope"}
        )

        self.assertRefused("malformed")


class ArtifactTests(ScenarioTestCase):
    def test_missing_artifacts_are_refused(self) -> None:
        for name, attribute in (("release-set", "release_entry"), ("candidate-manifest", "manifest_entry")):
            with self.subTest(name):
                scenario = Scenario(Path(tempfile.mkdtemp(dir=self.scenario.temporary)))
                setattr(scenario, attribute, {"id": 99, "name": "something-else"})
                outcome = scenario.promote()
                self.assertFalse(outcome.promoted)
                self.assertIn("expected exactly one", outcome.reason)

    def test_duplicate_artifacts_are_refused(self) -> None:
        scenario = self.scenario
        original = scenario.get_json

        def twice(path, params=None):
            result = original(path, params)
            if isinstance(result, dict) and "artifacts" in result:
                return {"artifacts": result["artifacts"] * 2}
            return result

        scenario.get_json = twice  # type: ignore[method-assign]
        self.assertRefused("exactly one")

    def test_expired_or_inconsistent_artifacts_are_refused(self) -> None:
        cases = {
            "expired": {"expired": True},
            "no digest": {"digest": None},
            "weak digest": {"digest": "sha1:" + "0" * 40},
            "malformed digest": {"digest": "sha256:xyz"},
            "no size": {"size_in_bytes": 0},
            "huge": {"size_in_bytes": CANDIDATE.MAX_ZIP_BYTES + 1},
            "other run": {"workflow_run": {"id": RUN_ID + 1, "head_sha": SHA}},
            "other commit": {"workflow_run": {"id": RUN_ID, "head_sha": "e" * 40}},
            "no owner": {"workflow_run": None},
            "no id": {"id": "1"},
        }
        for name, changes in cases.items():
            with self.subTest(name):
                scenario = Scenario(Path(tempfile.mkdtemp(dir=self.scenario.temporary)))
                scenario.release_entry.update(changes)
                self.assertFalse(scenario.promote().promoted)
                self.assertFalse(scenario.output().exists())

    def test_a_download_that_differs_from_the_api_digest_is_refused(self) -> None:
        self.scenario.release_entry["digest"] = "sha256:" + "0" * 64

        self.assertRefused("API digest")

    def test_a_manifest_download_that_differs_from_the_api_digest_is_refused(self) -> None:
        self.scenario.manifest_entry["digest"] = "sha256:" + "1" * 64

        self.assertRefused("API digest")

    def test_a_download_of_the_wrong_size_is_refused(self) -> None:
        self.scenario.release_entry["size_in_bytes"] += 1

        self.assertRefused("wrong size")

    def test_the_manifest_artifact_must_hold_only_the_manifest(self) -> None:
        self.scenario.write_zips(manifest_zip_entries=[("notes.txt", b"x")])

        self.assertRefused("too many entries")


class TreeVerificationTests(ScenarioTestCase):
    def test_an_altered_file_is_refused(self) -> None:
        victim = next(self.scenario.tree.rglob("mini-agent-x86_64-apple-darwin.tar.gz"))
        victim.write_bytes(victim.read_bytes() + b"!")
        self.scenario.write_zips()  # zip carries the altered bytes; manifest keeps the old hash

        self.assertRefused("size mismatch|digest mismatch")

    def test_an_altered_file_of_equal_size_is_refused(self) -> None:
        victim = next(self.scenario.tree.rglob("mini-agent-x86_64-apple-darwin.tar.gz"))
        data = bytearray(victim.read_bytes())
        data[0] ^= 1
        victim.write_bytes(bytes(data))
        self.scenario.write_zips()

        self.assertRefused("digest mismatch")

    def test_an_extra_file_is_refused(self) -> None:
        write(self.scenario.tree / "windows/extra.bin", b"x")
        self.scenario.write_zips()

        self.assertRefused("unexpected")

    def test_a_missing_file_is_refused(self) -> None:
        next(self.scenario.tree.rglob("mini-agent-lite-x86_64-apple-darwin.tar.gz")).unlink()
        self.scenario.write_zips()

        self.assertRefused("missing")

    def test_a_file_the_manifest_does_not_list_is_refused(self) -> None:
        self.scenario.manifest["files"].pop()
        self.scenario.write_zips()

        self.assertRefused("unexpected")

    def test_an_internally_inconsistent_checksum_manifest_is_refused(self) -> None:
        sums_file = self.scenario.tree / "checksums/SHA256SUMS"
        lines = sums_file.read_text().splitlines()
        lines[0] = "0" * 64 + lines[0][64:]
        sums_file.write_text("\n".join(lines) + "\n")
        # Rebuild the manifest too, so only the SHA256SUMS content is inconsistent.
        self.scenario.manifest = CANDIDATE.tree_inventory(self.scenario.tree) and {
            **self.scenario.manifest,
            "files": CANDIDATE.tree_inventory(self.scenario.tree),
        }
        self.scenario.write_zips()

        self.assertRefused("incomplete or inconsistent")

    def test_the_34_names_are_the_complete_publication_set(self) -> None:
        names = ARTIFACTS.expected_release_names(TAG, VERSION)

        self.assertEqual(34, len(names))
        self.assertEqual(34, len(set(names)))
        self.assertIn("mini-agent-v1.2.3-source.tar.gz", names)
        self.assertNotIn(CANDIDATE.MANIFEST_NAME, names)


class ManifestFieldTests(ScenarioTestCase):
    def test_manifest_fields_must_match_the_tag_commit_version_and_run(self) -> None:
        cases = {
            "repository": "someone/else",
            "commit": "f" * 40,
            "version": "1.2.4",
            "tag": "v1.2.4",
            "run_id": RUN_ID + 1,
            "run_attempt": 2,
            "schema_version": 2,
        }
        for key, value in cases.items():
            with self.subTest(key):
                scenario = Scenario(Path(tempfile.mkdtemp(dir=self.scenario.temporary)))
                scenario.manifest[key] = value
                scenario.write_zips()
                outcome = scenario.promote()
                self.assertFalse(outcome.promoted, key)
                self.assertFalse(scenario.output().exists())

    def test_malformed_manifests_are_refused(self) -> None:
        def drop(document):
            del document["commit"]

        def extra(document):
            document["note"] = "hi"

        def bad_digest(document):
            document["files"][0]["sha256"] = "XYZ"

        def duplicate(document):
            document["files"].append(dict(document["files"][0]))

        def traversal(document):
            document["files"][0]["path"] = "../escape"

        def absolute(document):
            document["files"][0]["path"] = "/etc/passwd"

        def boolean_size(document):
            document["files"][0]["size"] = True

        def empty(document):
            document["files"] = []

        def bool_attempt(document):
            document["run_attempt"] = True

        for mutate in (drop, extra, bad_digest, duplicate, traversal, absolute, boolean_size, empty, bool_attempt):
            with self.subTest(mutate.__name__):
                scenario = Scenario(Path(tempfile.mkdtemp(dir=self.scenario.temporary)))
                mutate(scenario.manifest)
                scenario.write_zips()
                self.assertFalse(scenario.promote().promoted)
                self.assertFalse(scenario.output().exists())

    def test_a_non_json_manifest_is_refused(self) -> None:
        scenario = self.scenario
        scenario.write_zips()
        with zipfile.ZipFile(scenario.manifest_zip, "w") as bundle:
            bundle.writestr(CANDIDATE.MANIFEST_NAME, "not json")
        scenario.manifest_entry = scenario.entry(2, "candidate-manifest", scenario.manifest_zip)
        scenario.blobs[2] = scenario.manifest_zip

        self.assertRefused("not valid JSON")

    def test_a_release_tag_that_differs_from_cargo_is_refused(self) -> None:
        self.scenario.context = CANDIDATE.Context(
            REPOSITORY, SHA, "v1.2.4", "tag", VERSION, NOW
        )

        self.assertRefused("does not match Cargo version")
        self.assertEqual([], self.scenario.calls, "no request before the identity check")

    def test_only_a_tag_may_promote(self) -> None:
        self.scenario.context = CANDIDATE.Context(
            REPOSITORY, SHA, "main", "branch", VERSION, NOW
        )

        self.assertRefused("only a tag")


class AttestationTests(ScenarioTestCase):
    def test_a_failed_attestation_blocks_promotion(self) -> None:
        self.scenario.attestation_error = "attestation verification failed: no match"

        self.assertRefused("attestation verification failed")

    def test_attestation_is_checked_before_the_release_set_is_extracted(self) -> None:
        self.scenario.attestation_error = "nope"
        self.scenario.promote()

        self.assertFalse((self.scenario.temporary / "work/release-set").exists())

    def test_the_gh_command_pins_workflow_ref_commit_and_hosted_runners(self) -> None:
        completed = mock.Mock(returncode=0, stdout="", stderr="")
        runner = mock.Mock(return_value=completed)
        context = self.scenario.context

        CANDIDATE.verify_attestation(Path("candidate-manifest.json"), context, run=runner)

        command = runner.call_args.args[0]
        self.assertEqual(["gh", "attestation", "verify"], command[:3])
        for flag, value in (
            ("--repo", REPOSITORY),
            ("--signer-workflow", f"{REPOSITORY}/.github/workflows/release-candidate.yml"),
            ("--source-ref", "refs/heads/main"),
            ("--source-digest", SHA),
        ):
            self.assertEqual(value, command[command.index(flag) + 1], flag)
        self.assertIn("--deny-self-hosted-runners", command)

    def test_gh_failure_and_missing_gh_are_both_refusals(self) -> None:
        context = self.scenario.context
        failed = mock.Mock(returncode=1, stdout="", stderr="verification failed\nno attestations")
        with self.assertRaisesRegex(CANDIDATE.PromotionError, "no attestations"):
            CANDIDATE.verify_attestation(Path("m"), context, run=mock.Mock(return_value=failed))
        with self.assertRaisesRegex(CANDIDATE.PromotionError, "could not run"):
            CANDIDATE.verify_attestation(Path("m"), context, run=mock.Mock(side_effect=FileNotFoundError("gh")))


class UnsafeZipTests(ScenarioTestCase):
    def entry(self, name: str, mode: int | None = None) -> zipfile.ZipInfo:
        info = zipfile.ZipInfo(name)
        if mode is not None:
            info.external_attr = mode << 16
        return info

    def refused_with(self, extra) -> None:
        scenario = Scenario(Path(tempfile.mkdtemp(dir=self.scenario.temporary)))
        scenario.write_zips(extra_zip_entries=[extra])
        outcome = scenario.promote()
        self.assertFalse(outcome.promoted, outcome.reason)
        self.assertFalse(scenario.output().exists())

    def test_unsafe_entries_are_refused(self) -> None:
        cases = {
            "absolute": ("/etc/cron.d/x", b"x"),
            "traversal": ("../outside", b"x"),
            "nested traversal": ("a/../../outside", b"x"),
            "backslash": ("a\\b", b"x"),
            "drive": ("C:/x", b"x"),
            "dot": ("./x", b"x"),
            "empty component": ("a//b", b"x"),
            "symlink": self.entry("link", stat.S_IFLNK | 0o777),
            "device": self.entry("node", stat.S_IFCHR | 0o644),
            "duplicate": ("checksums/SHA256SUMS", b"again"),
            "case duplicate": ("CHECKSUMS/sha256sums", b"again"),
            "file below file": ("checksums/SHA256SUMS/child", b"x"),
        }
        for name, extra in cases.items():
            with self.subTest(name):
                self.refused_with(extra)

    def test_extraction_never_writes_outside_the_destination(self) -> None:
        escape = self.scenario.temporary / "outside"
        self.refused_with(("../outside", b"x"))

        self.assertFalse(escape.exists())

    def test_oversized_and_overlong_zips_are_refused(self) -> None:
        archive = self.scenario.temporary / "big.zip"
        with zipfile.ZipFile(archive, "w") as bundle:
            bundle.writestr("a", b"x" * 100)
        with self.assertRaisesRegex(CANDIDATE.PromotionError, "oversized"):
            CANDIDATE.safe_extract(archive, self.scenario.temporary / "d1", max_file=10)
        with self.assertRaisesRegex(CANDIDATE.PromotionError, "beyond its limit"):
            CANDIDATE.safe_extract(archive, self.scenario.temporary / "d2", max_total=10)
        with zipfile.ZipFile(archive, "w") as bundle:
            for index in range(5):
                bundle.writestr(f"f{index}", b"x")
        with self.assertRaisesRegex(CANDIDATE.PromotionError, "too many entries"):
            CANDIDATE.safe_extract(archive, self.scenario.temporary / "d3", max_entries=4)

    def test_an_understated_size_is_caught_while_streaming(self) -> None:
        archive = self.scenario.temporary / "lie.zip"
        with zipfile.ZipFile(archive, "w") as bundle:
            bundle.writestr("a", b"x" * 100)
        data = bytearray(archive.read_bytes())
        # Understate the uncompressed size in both the local and central headers.
        for marker in (b"PK\x03\x04", b"PK\x01\x02"):
            offset = bytes(data).index(marker)
            field = offset + (22 if marker == b"PK\x03\x04" else 24)
            data[field : field + 4] = (10).to_bytes(4, "little")
        archive.write_bytes(bytes(data))

        with self.assertRaises(CANDIDATE.PromotionError):
            CANDIDATE.safe_extract(archive, self.scenario.temporary / "lie")

    def test_a_corrupt_zip_is_refused(self) -> None:
        archive = self.scenario.temporary / "bad.zip"
        archive.write_bytes(b"not a zip")

        with self.assertRaisesRegex(CANDIDATE.PromotionError, "unreadable"):
            CANDIDATE.safe_extract(archive, self.scenario.temporary / "bad")


class NeverFailOpenTests(ScenarioTestCase):
    def test_an_unexpected_exception_is_not_promoted_and_stages_nothing(self) -> None:
        scenario = self.scenario
        scenario.get_json = mock.Mock(side_effect=RuntimeError("boom"))  # type: ignore[method-assign]

        outcome = self.assertRefused("unexpected RuntimeError: boom")
        self.assertFalse(outcome.promoted)

    def test_an_exception_after_staging_removes_the_staged_tree(self) -> None:
        real = CANDIDATE.verify_tree
        calls = {"count": 0}

        def flaky(root, files, context):
            calls["count"] += 1
            if calls["count"] == 2:
                raise ValueError("late failure")
            return real(root, files, context)

        with mock.patch.object(CANDIDATE, "verify_tree", flaky):
            self.assertRefused("late failure")

    def test_a_staging_directory_that_already_exists_is_never_reused(self) -> None:
        self.scenario.output().mkdir(parents=True)
        (self.scenario.output() / "stale").write_text("unverified")

        outcome = self.scenario.promote()

        self.assertFalse(outcome.promoted)
        self.assertFalse(self.scenario.output().exists())

    def test_the_command_line_exits_zero_and_reports_not_promoted(self) -> None:
        directory = self.scenario.temporary
        github_output = directory / "github-output"
        cargo = directory / "Cargo.toml"
        cargo.write_text(f'[package]\nname = "mini-agent"\nversion = "{VERSION}"\n')
        environment = {
            "GITHUB_REPOSITORY": REPOSITORY,
            "GITHUB_SHA": SHA,
            "GITHUB_REF_NAME": TAG,
            "GITHUB_REF_TYPE": "tag",
            "GITHUB_OUTPUT": str(github_output),
        }
        arguments = [
            "release_candidate.py",
            "promote",
            "--cargo-toml",
            str(cargo),
            "--workdir",
            str(directory / "w"),
            "--output",
            str(directory / "o/release-set"),
        ]
        captured = io.StringIO()
        with (
            mock.patch.dict(os.environ, environment),
            mock.patch.object(sys, "argv", arguments),
            mock.patch.object(CANDIDATE, "GhApi", side_effect=RuntimeError("no network")),
            contextlib.redirect_stdout(captured),
        ):
            status = CANDIDATE.main()

        self.assertEqual(0, status)
        self.assertIn("::warning", captured.getvalue())
        self.assertIn("not promoted", captured.getvalue())
        values = dict(line.split("=", 1) for line in github_output.read_text().splitlines())
        self.assertEqual("false", values["verified"])
        self.assertIn("no network", values["reason"])
        self.assertFalse((directory / "o/release-set").exists())

    def test_a_missing_cargo_version_is_not_promoted(self) -> None:
        directory = self.scenario.temporary
        github_output = directory / "out"
        arguments = [
            "release_candidate.py",
            "promote",
            "--cargo-toml",
            str(directory / "missing.toml"),
            "--workdir",
            str(directory / "w"),
            "--output",
            str(directory / "o"),
        ]
        with (
            mock.patch.dict(os.environ, {"GITHUB_OUTPUT": str(github_output)}),
            mock.patch.object(sys, "argv", arguments),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            self.assertEqual(0, CANDIDATE.main())

        self.assertIn("verified=false", github_output.read_text())

    def test_workflow_command_data_is_escaped(self) -> None:
        self.assertEqual("a%25b%0Ac%0Dd", CANDIDATE.escape_command_data("a%b\nc\rd"))


class ManifestBuildTests(unittest.TestCase):
    def test_manifest_lists_every_file_with_digest_and_size_and_identity(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            tree = Path(directory) / "tree"
            make_release_tree(tree)

            document = CANDIDATE.build_manifest(
                tree,
                repository=REPOSITORY,
                commit=SHA,
                version=VERSION,
                tag=TAG,
                run_id=7,
                run_attempt=2,
            )

        self.assertEqual(CANDIDATE.MANIFEST_KEYS, set(document))
        self.assertEqual(
            (1, REPOSITORY, SHA, VERSION, TAG, 7, 2),
            tuple(
                document[key]
                for key in ("schema_version", "repository", "commit", "version", "tag", "run_id", "run_attempt")
            ),
        )
        paths = [entry["path"] for entry in document["files"]]
        self.assertEqual(sorted(paths), paths)
        self.assertEqual(34, len(paths))
        for entry in document["files"]:
            self.assertEqual({"path", "sha256", "size"}, set(entry))
            self.assertRegex(entry["sha256"], r"^[0-9a-f]{64}$")

    def test_an_incomplete_release_set_is_never_described(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            tree = Path(directory) / "tree"
            make_release_tree(tree)
            next(tree.rglob("MSI_SHA256SUMS")).unlink()

            with self.assertRaises(ARTIFACTS.ReleaseArtifactError):
                CANDIDATE.build_manifest(
                    tree,
                    repository=REPOSITORY,
                    commit=SHA,
                    version=VERSION,
                    tag=TAG,
                    run_id=7,
                    run_attempt=1,
                )

    def test_a_symlink_in_the_tree_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            tree = Path(directory) / "tree"
            make_release_tree(tree)
            (tree / "link").symlink_to(tree / "checksums/SHA256SUMS")

            with self.assertRaises(CANDIDATE.PromotionError):
                CANDIDATE.tree_inventory(tree)

    def test_manifest_command_uses_the_workflow_environment(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            make_release_tree(base / "tree")
            environment = {
                "GITHUB_REPOSITORY": REPOSITORY,
                "GITHUB_SHA": SHA,
                "GITHUB_RUN_ID": "55",
                "GITHUB_RUN_ATTEMPT": "2",
            }
            arguments = [
                "release_candidate.py",
                "manifest",
                "--root",
                str(base / "tree"),
                "--tag",
                TAG,
                "--version",
                VERSION,
                "--output",
                str(base / "candidate-manifest.json"),
            ]
            with (
                mock.patch.dict(os.environ, environment),
                mock.patch.object(sys, "argv", arguments),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                self.assertEqual(0, CANDIDATE.main())
            document = json.loads((base / "candidate-manifest.json").read_text())

        self.assertEqual((55, 2), (document["run_id"], document["run_attempt"]))
        self.assertEqual(copy.deepcopy(document), document)

    def test_cargo_version_reader(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "Cargo.toml"
            path.write_text('[package]\nname = "x"\nversion = "2.0.0-rc.1"\n')
            self.assertEqual("2.0.0-rc.1", CANDIDATE.read_cargo_version(path))
            path.write_text('[package]\nname = "x"\nversion = "main"\n')
            with self.assertRaises(CANDIDATE.PromotionError):
                CANDIDATE.read_cargo_version(path)


class ReleaseArtifactsHelpersTests(unittest.TestCase):
    def test_expected_names_have_one_source_of_truth(self) -> None:
        names = ARTIFACTS.expected_release_names(TAG, VERSION)

        self.assertEqual(16 + 1 + 3 + 2 + 12, len(names))
        self.assertEqual(ARTIFACTS.expected_archive_names(TAG), names[:17])

    def test_identity_must_pair_tag_and_version(self) -> None:
        for tag, version in (("v1.2.3", "1.2.4"), ("1.2.3", "1.2.3"), ("v1.2", "1.2"), ("v1.2.3-", "1.2.3-")):
            with self.subTest(tag=tag), self.assertRaises(ARTIFACTS.ReleaseArtifactError):
                ARTIFACTS.check_release_identity(tag, version)
        ARTIFACTS.check_release_identity("v2.0.0-rc.1", "2.0.0-rc.1")

    def test_verify_release_set_rejects_a_tampered_archive(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            tree = Path(directory)
            make_release_tree(tree)
            ARTIFACTS.verify_release_set(tree, TAG, VERSION)
            victim = next(tree.rglob("mini-agent-aarch64-pc-windows-msvc.tar.gz"))
            victim.write_bytes(b"tampered")

            with self.assertRaisesRegex(ARTIFACTS.ReleaseArtifactError, "checksum mismatch"):
                ARTIFACTS.verify_release_set(tree, TAG, VERSION)

    def test_expected_names_cli_prints_one_name_per_line(self) -> None:
        captured = io.StringIO()
        arguments = ["release_artifacts.py", "expected-names", "--set", "msi", "--tag", TAG, "--version", VERSION]
        with mock.patch.object(sys, "argv", arguments), contextlib.redirect_stdout(captured):
            self.assertEqual(0, ARTIFACTS.main())

        self.assertEqual(
            ["mini-agent-windows-x64.msi", "mini-agent-windows-arm64.msi"],
            captured.getvalue().splitlines(),
        )


class MachoCheckTests(unittest.TestCase):
    @staticmethod
    def macho(cpu: int, commands: list[bytes]) -> bytes:
        import struct

        body = b"".join(commands)
        header = struct.pack("<IIIIIIII", 0xFEEDFACF, cpu, 3, 2, len(commands), len(body), 0, 0)
        return header + body

    @staticmethod
    def build_version(platform: int, minos: tuple[int, int, int]) -> bytes:
        import struct

        return struct.pack("<IIIIII", 0x32, 24, platform, (minos[0] << 16) | (minos[1] << 8) | minos[2], 0, 0)

    @staticmethod
    def version_min(version: tuple[int, int, int]) -> bytes:
        import struct

        return struct.pack("<IIII", 0x24, 16, (version[0] << 16) | (version[1] << 8) | version[2], 0)

    def check(self, data: bytes, arch: str, limit: str) -> str:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "mini-agent"
            path.write_bytes(data)
            return ARTIFACTS.check_macho(path, arch, limit)

    def test_architecture_and_minimum_os_are_checked(self) -> None:
        x86 = 0x01000007
        arm = 0x0100000C
        old_style = self.macho(x86, [self.version_min((10, 12, 0))])
        new_style = self.macho(arm, [self.build_version(1, (11, 0, 0))])

        self.assertIn("x86_64, minimum macOS 10.12.0", self.check(old_style, "x86_64", "10.12"))
        self.assertIn("aarch64, minimum macOS 11.0.0", self.check(new_style, "aarch64", "11.0"))
        self.assertIn("minimum macOS 11.0.0", self.check(new_style, "aarch64", "15.0"))
        with self.assertRaisesRegex(ARTIFACTS.ReleaseArtifactError, "expected aarch64"):
            self.check(old_style, "aarch64", "10.12")
        with self.assertRaisesRegex(ARTIFACTS.ReleaseArtifactError, "exceeds the recorded minimum"):
            self.check(self.macho(x86, [self.version_min((10, 13, 0))]), "x86_64", "10.12")
        with self.assertRaisesRegex(ARTIFACTS.ReleaseArtifactError, "exceeds the recorded minimum"):
            self.check(self.macho(arm, [self.build_version(1, (26, 0, 0))]), "aarch64", "11.0")

    def test_malformed_or_foreign_binaries_are_rejected(self) -> None:
        x86 = 0x01000007
        for data in (
            b"\x7fELF" + b"\0" * 60,
            b"",
            self.macho(x86, []),
            self.macho(x86, [self.build_version(2, (13, 0, 0))]),
            self.macho(0x01000018, [self.version_min((10, 12, 0))]),
            self.macho(x86, [self.version_min((10, 12, 0)), self.build_version(1, (11, 0, 0))]),
        ):
            with self.subTest(prefix=data[:8]), self.assertRaises(ARTIFACTS.ReleaseArtifactError):
                self.check(data, "x86_64", "99.0")

    def test_invalid_limits_are_rejected(self) -> None:
        with self.assertRaises(ARTIFACTS.ReleaseArtifactError):
            ARTIFACTS.parse_os_version("fifteen")


if __name__ == "__main__":
    unittest.main()
