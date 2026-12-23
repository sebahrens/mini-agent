#!/usr/bin/env python3
"""Describe a release candidate built on main and promote it at the tag.

`manifest` runs in the candidate workflow: it lists every file of the assembled
release set with its SHA-256 and size next to the commit, version, tag and run
that produced it. `promote` runs in release.yml on a tag: it looks for a
candidate run of `release-candidate.yml` that was dispatched from main for the
tagged commit, verifies the attested manifest and every file against it, and
only then stages the release set for upload. It never fails open: any missing
evidence or unexpected error is reported as "not promoted", and no file that
was not verified is ever placed in the output directory.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tomllib
import zipfile
import zlib
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath
from typing import Any, Protocol

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release_artifacts as artifacts  # noqa: E402


SCHEMA_VERSION = 1
WORKFLOW_FILE = "release-candidate.yml"
WORKFLOW_PATH = f".github/workflows/{WORKFLOW_FILE}"
CANDIDATE_BRANCH = "main"
CANDIDATE_EVENT = "workflow_dispatch"
SOURCE_REF = f"refs/heads/{CANDIDATE_BRANCH}"
MANIFEST_NAME = "candidate-manifest.json"
MANIFEST_ARTIFACT = "candidate-manifest"
RELEASE_SET_ARTIFACT = "release-set"
MAX_AGE = dt.timedelta(days=7)
CLOCK_SKEW = dt.timedelta(minutes=10)
GIB = 1024 * 1024 * 1024
MAX_MANIFEST_BYTES = 1024 * 1024
MAX_ZIP_BYTES = 4 * GIB
MAX_FILE_BYTES = GIB
MAX_TREE_BYTES = 4 * GIB
MAX_ENTRIES = 256
ATTESTATION_TIMEOUT_SECONDS = 300
SHA256 = re.compile(r"^[0-9a-f]{64}$")
REPOSITORY = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
COMMIT = re.compile(r"^[0-9a-f]{40}$")
MANIFEST_KEYS = {
    "schema_version",
    "repository",
    "commit",
    "version",
    "tag",
    "run_id",
    "run_attempt",
    "files",
}


class PromotionError(Exception):
    """The candidate cannot be trusted; the tag builds its own release set."""


def is_int(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def sha256_file(path: Path) -> str:
    return artifacts.sha256(path)


# ---------------------------------------------------------------------------
# Candidate side: the manifest.


def safe_relative(path: str) -> PurePosixPath:
    if (
        not path
        or "\\" in path
        or "\x00" in path
        or path.startswith("/")
        or re.match(r"^[A-Za-z]:", path)
    ):
        raise PromotionError(f"unsafe path: {path!r}")
    relative = PurePosixPath(path)
    if any(part in ("", ".", "..") for part in relative.parts):
        raise PromotionError(f"unsafe path: {path!r}")
    return relative


def tree_inventory(root: Path) -> list[dict[str, Any]]:
    """Every regular file below root, with digest and size, sorted by path."""
    if root.is_symlink() or not root.is_dir():
        raise PromotionError(f"not a directory: {root}")
    entries: list[dict[str, Any]] = []
    for path in sorted(root.rglob("*")):
        if path.is_symlink():
            raise PromotionError(f"symbolic link in release set: {path}")
        if path.is_dir():
            continue
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode):
            raise PromotionError(f"not a regular file: {path}")
        relative = path.relative_to(root).as_posix()
        safe_relative(relative)
        entries.append(
            {"path": relative, "sha256": sha256_file(path), "size": info.st_size}
        )
    return entries


def build_manifest(
    root: Path,
    *,
    repository: str,
    commit: str,
    version: str,
    tag: str,
    run_id: int,
    run_attempt: int,
) -> dict[str, Any]:
    """Describe a complete, verified release set. An incomplete one is refused."""
    artifacts.verify_release_set(root, tag, version)
    return {
        "schema_version": SCHEMA_VERSION,
        "repository": repository,
        "commit": commit,
        "version": version,
        "tag": tag,
        "run_id": run_id,
        "run_attempt": run_attempt,
        "files": tree_inventory(root),
    }


def render_manifest(document: Mapping[str, Any]) -> str:
    return json.dumps(document, indent=2, sort_keys=True) + "\n"


# ---------------------------------------------------------------------------
# Tag side: finding, downloading and verifying a candidate.


@dataclass(frozen=True)
class Context:
    repository: str
    sha: str
    ref_name: str
    ref_type: str
    version: str
    now: dt.datetime

    @property
    def tag(self) -> str:
        return f"v{self.version}"


class Api(Protocol):
    def get_json(self, path: str, params: Mapping[str, str] | None = None) -> Any: ...

    def download(self, path: str, destination: Path) -> None: ...


class GhApi:
    """GitHub REST calls through the authenticated `gh` CLI."""

    def get_json(self, path: str, params: Mapping[str, str] | None = None) -> Any:
        command = ["gh", "api", "--method", "GET", path]
        for key, value in (params or {}).items():
            command += ["-f", f"{key}={value}"]
        completed = subprocess.run(
            command, capture_output=True, text=True, timeout=120, check=False
        )
        if completed.returncode != 0:
            raise PromotionError(f"GitHub API request failed: {path}: {completed.stderr.strip()}")
        try:
            return json.loads(completed.stdout)
        except json.JSONDecodeError as error:
            raise PromotionError(f"GitHub API returned invalid JSON: {path}") from error

    def download(self, path: str, destination: Path) -> None:
        with destination.open("xb") as sink:
            completed = subprocess.run(
                ["gh", "api", "--method", "GET", path],
                stdout=sink,
                stderr=subprocess.PIPE,
                timeout=1800,
                check=False,
            )
        if completed.returncode != 0:
            raise PromotionError(f"artifact download failed: {path}")


def read_cargo_version(path: Path) -> str:
    try:
        data = tomllib.loads(path.read_text(encoding="utf-8"))
        version = data["package"]["version"]
    except (OSError, KeyError, tomllib.TOMLDecodeError) as error:
        raise PromotionError(f"cannot read the Cargo package version: {error}") from error
    if not isinstance(version, str) or artifacts.RELEASE_VERSION.fullmatch(version) is None:
        raise PromotionError(f"invalid Cargo package version: {version!r}")
    return version


def check_identity(context: Context) -> None:
    if REPOSITORY.fullmatch(context.repository) is None:
        raise PromotionError("GITHUB_REPOSITORY is malformed")
    if COMMIT.fullmatch(context.sha) is None:
        raise PromotionError("GITHUB_SHA is not a full commit id")
    if context.ref_type != "tag":
        raise PromotionError(f"only a tag can promote a candidate, not a {context.ref_type!r}")
    if context.ref_name != context.tag:
        raise PromotionError(
            f"tag {context.ref_name!r} does not match Cargo version {context.version!r}"
        )
    artifacts.check_release_identity(context.tag, context.version)


def parse_time(value: object) -> dt.datetime | None:
    if not isinstance(value, str):
        return None
    try:
        parsed = dt.datetime.fromisoformat(value)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        return None
    return parsed.astimezone(dt.timezone.utc)


def repository_name(entry: object) -> str | None:
    if isinstance(entry, dict) and isinstance(entry.get("full_name"), str):
        return entry["full_name"].casefold()
    return None


def run_rejection(run: Mapping[str, Any], context: Context, workflow_id: int) -> str | None:
    """Why this run cannot supply the release set, or None if it qualifies."""
    if not is_int(run.get("id")):
        return "run has no numeric id"
    if run.get("path") != WORKFLOW_PATH:
        return f"workflow path is {run.get('path')!r}"
    if run.get("workflow_id") != workflow_id:
        return "workflow id differs"
    if run.get("event") != CANDIDATE_EVENT:
        return f"event is {run.get('event')!r}"
    if run.get("head_branch") != CANDIDATE_BRANCH:
        return f"branch is {run.get('head_branch')!r}"
    if run.get("head_sha") != context.sha:
        return "commit differs from the tag"
    wanted = context.repository.casefold()
    if repository_name(run.get("repository")) != wanted:
        return "run belongs to another repository"
    if repository_name(run.get("head_repository")) != wanted:
        return "run was built from another repository (fork)"
    if run.get("status") != "completed":
        return f"status is {run.get('status')!r}"
    if run.get("conclusion") != "success":
        return f"conclusion is {run.get('conclusion')!r}"
    started = parse_time(run.get("run_started_at"))
    if started is None:
        return "run has no valid start time"
    if started > context.now + CLOCK_SKEW:
        return "run starts in the future"
    if context.now - started > MAX_AGE:
        return "run is older than 7 days"
    if not is_int(run.get("run_attempt")) or run["run_attempt"] < 1:
        return "run has no valid attempt number"
    return None


def select_run(api: Api, context: Context) -> dict[str, Any]:
    repo = context.repository
    workflow = api.get_json(f"repos/{repo}/actions/workflows/{WORKFLOW_FILE}")
    if (
        not isinstance(workflow, dict)
        or workflow.get("path") != WORKFLOW_PATH
        or not is_int(workflow.get("id"))
    ):
        raise PromotionError("the candidate workflow is not registered at its expected path")
    workflow_id = workflow["id"]
    listing = api.get_json(
        f"repos/{repo}/actions/workflows/{workflow_id}/runs",
        {
            "event": CANDIDATE_EVENT,
            "branch": CANDIDATE_BRANCH,
            "head_sha": context.sha,
            "status": "completed",
            "per_page": "100",
        },
    )
    runs = listing.get("workflow_runs") if isinstance(listing, dict) else None
    if not isinstance(runs, list):
        raise PromotionError("the workflow run listing is malformed")
    qualifying: list[dict[str, Any]] = []
    reasons: dict[str, int] = {}
    for run in runs:
        if not isinstance(run, dict):
            continue
        reason = run_rejection(run, context, workflow_id)
        if reason is None:
            qualifying.append(run)
        else:
            reasons[reason] = reasons.get(reason, 0) + 1
    if not qualifying:
        detail = "; ".join(f"{count}x {reason}" for reason, count in sorted(reasons.items()))
        raise PromotionError(
            f"no qualifying candidate run for commit {context.sha} "
            f"({len(runs)} considered{': ' + detail if detail else ''})"
        )
    return max(
        qualifying,
        key=lambda run: (parse_time(run["run_started_at"]), run["id"]),
    )


def find_artifact(api: Api, context: Context, run: Mapping[str, Any], name: str) -> dict[str, Any]:
    listing = api.get_json(
        f"repos/{context.repository}/actions/runs/{run['id']}/artifacts",
        {"name": name, "per_page": "100"},
    )
    entries = listing.get("artifacts") if isinstance(listing, dict) else None
    if not isinstance(entries, list):
        raise PromotionError("the artifact listing is malformed")
    matches = [entry for entry in entries if isinstance(entry, dict) and entry.get("name") == name]
    if len(matches) != 1:
        raise PromotionError(f"expected exactly one {name!r} artifact, found {len(matches)}")
    artifact = matches[0]
    if artifact.get("expired") is not False:
        raise PromotionError(f"artifact {name!r} has expired")
    if not is_int(artifact.get("id")):
        raise PromotionError(f"artifact {name!r} has no numeric id")
    size = artifact.get("size_in_bytes")
    if not is_int(size) or not 0 < size <= MAX_ZIP_BYTES:
        raise PromotionError(f"artifact {name!r} has an implausible size")
    digest = artifact.get("digest")
    if not isinstance(digest, str) or not digest.startswith("sha256:") or SHA256.fullmatch(digest[7:]) is None:
        raise PromotionError(f"artifact {name!r} reports no SHA-256 digest")
    owner = artifact.get("workflow_run")
    if (
        not isinstance(owner, dict)
        or owner.get("id") != run["id"]
        or owner.get("head_sha") != context.sha
    ):
        raise PromotionError(f"artifact {name!r} does not belong to the selected run and commit")
    return artifact


def fetch_artifact(
    api: Api, context: Context, artifact: Mapping[str, Any], destination: Path
) -> Path:
    api.download(
        f"repos/{context.repository}/actions/artifacts/{artifact['id']}/zip", destination
    )
    if destination.is_symlink() or not destination.is_file():
        raise PromotionError(f"download of {artifact['name']!r} produced no file")
    if destination.stat().st_size != artifact["size_in_bytes"]:
        raise PromotionError(f"downloaded {artifact['name']!r} has the wrong size")
    if sha256_file(destination) != artifact["digest"][7:]:
        raise PromotionError(f"downloaded {artifact['name']!r} does not match the API digest")
    return destination


def entry_path(name: str) -> PurePosixPath:
    return safe_relative(name.removesuffix("/"))


def safe_extract(
    archive: Path,
    destination: Path,
    *,
    max_entries: int = MAX_ENTRIES,
    max_file: int = MAX_FILE_BYTES,
    max_total: int = MAX_TREE_BYTES,
) -> list[str]:
    """Extract regular files only; refuse anything that could escape or balloon."""
    destination.mkdir(parents=True)
    try:
        bundle = zipfile.ZipFile(archive)
    except (OSError, zipfile.BadZipFile) as error:
        raise PromotionError(f"unreadable zip archive: {error}") from error
    extracted: list[str] = []
    with bundle:
        infos = bundle.infolist()
        if len(infos) > max_entries:
            raise PromotionError("zip archive has too many entries")
        seen: set[str] = set()
        total = 0
        planned: list[tuple[zipfile.ZipInfo, PurePosixPath, bool]] = []
        for info in infos:
            relative = entry_path(info.filename)
            key = str(relative).casefold()
            if key in seen:
                raise PromotionError(f"duplicate zip entry: {info.filename!r}")
            seen.add(key)
            mode = info.external_attr >> 16
            is_directory = info.is_dir()
            if info.flag_bits & 0x1:
                raise PromotionError(f"encrypted zip entry: {info.filename!r}")
            kind = stat.S_IFMT(mode)
            if kind == stat.S_IFLNK:
                raise PromotionError(f"link in zip archive: {info.filename!r}")
            # Writers that record no file type leave the type bits zero.
            if kind not in (0, stat.S_IFREG, stat.S_IFDIR):
                raise PromotionError(f"special file in zip archive: {info.filename!r}")
            if not is_directory:
                if info.file_size > max_file:
                    raise PromotionError(f"oversized zip entry: {info.filename!r}")
                total += info.file_size
                if total > max_total:
                    raise PromotionError("zip archive expands beyond its limit")
            planned.append((info, relative, is_directory))
        names = [str(relative) for _, relative, _ in planned]
        for _, relative, is_directory in planned:
            # A file may not also be a directory prefix of another entry.
            prefix = str(relative) + "/"
            if not is_directory and any(other.startswith(prefix) for other in names):
                raise PromotionError(f"zip entry is both file and directory: {relative}")
        for info, relative, is_directory in planned:
            target = destination.joinpath(*relative.parts)
            if is_directory:
                target.mkdir(parents=True, exist_ok=True)
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            written = 0
            try:
                with bundle.open(info) as source, target.open("xb") as sink:
                    for block in iter(lambda: source.read(1024 * 1024), b""):
                        written += len(block)
                        if written > info.file_size or written > max_file:
                            raise PromotionError(
                                f"zip entry exceeds its declared size: {info.filename!r}"
                            )
                        sink.write(block)
            except (zipfile.BadZipFile, zlib.error, EOFError, NotImplementedError) as error:
                raise PromotionError(f"corrupt zip entry {info.filename!r}: {error}") from error
            if written != info.file_size:
                raise PromotionError(f"zip entry is shorter than declared: {info.filename!r}")
            extracted.append(str(relative))
    return extracted


AttestationVerifier = Callable[[Path, Context], None]


def verify_attestation(
    manifest: Path,
    context: Context,
    run: Callable[..., subprocess.CompletedProcess[str]] = subprocess.run,
) -> None:
    """The manifest was attested by the candidate workflow on main for this commit."""
    command = [
        "gh",
        "attestation",
        "verify",
        str(manifest),
        "--repo",
        context.repository,
        "--signer-workflow",
        f"{context.repository}/{WORKFLOW_PATH}",
        "--source-ref",
        SOURCE_REF,
        "--source-digest",
        context.sha,
        "--deny-self-hosted-runners",
    ]
    try:
        completed = run(
            command,
            capture_output=True,
            text=True,
            timeout=ATTESTATION_TIMEOUT_SECONDS,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise PromotionError(f"attestation verification could not run: {error}") from error
    if completed.returncode != 0:
        detail = (completed.stderr or completed.stdout or "").strip().splitlines()
        raise PromotionError(
            "attestation verification failed" + (f": {detail[-1]}" if detail else "")
        )


def validate_manifest(document: object, context: Context, run: Mapping[str, Any]) -> list[dict[str, Any]]:
    if not isinstance(document, dict) or set(document) != MANIFEST_KEYS:
        raise PromotionError("candidate manifest has unexpected fields")
    if not is_int(document["schema_version"]) or document["schema_version"] != SCHEMA_VERSION:
        raise PromotionError("candidate manifest has an unsupported schema version")
    expected = {
        "repository": context.repository,
        "commit": context.sha,
        "version": context.version,
        "tag": context.tag,
    }
    for key, wanted in expected.items():
        if document[key] != wanted:
            raise PromotionError(
                f"candidate manifest {key} is {document[key]!r}, expected {wanted!r}"
            )
    if document["tag"] != context.ref_name:
        raise PromotionError("candidate manifest tag differs from the pushed tag")
    if not is_int(document["run_id"]) or document["run_id"] != run["id"]:
        raise PromotionError("candidate manifest belongs to a different run")
    attempt = document["run_attempt"]
    if not is_int(attempt) or not 1 <= attempt <= run["run_attempt"]:
        raise PromotionError("candidate manifest has an impossible run attempt")
    files = document["files"]
    if not isinstance(files, list) or not files or len(files) > MAX_ENTRIES:
        raise PromotionError("candidate manifest lists no usable files")
    seen: set[str] = set()
    for entry in files:
        if not isinstance(entry, dict) or set(entry) != {"path", "sha256", "size"}:
            raise PromotionError("candidate manifest has a malformed file entry")
        path, digest, size = entry["path"], entry["sha256"], entry["size"]
        if not isinstance(path, str) or not isinstance(digest, str) or not is_int(size):
            raise PromotionError("candidate manifest has a malformed file entry")
        safe_relative(path)
        if SHA256.fullmatch(digest) is None or not 0 <= size <= MAX_FILE_BYTES:
            raise PromotionError(f"candidate manifest has a malformed digest or size: {path}")
        if path.casefold() in seen:
            raise PromotionError(f"candidate manifest lists {path} twice")
        seen.add(path.casefold())
    return files


def verify_tree(root: Path, files: list[dict[str, Any]], context: Context) -> None:
    """The extracted files are exactly the manifest's, byte for byte."""
    observed = {entry["path"]: entry for entry in tree_inventory(root)}
    listed = {entry["path"]: entry for entry in files}
    if set(observed) != set(listed):
        missing = sorted(set(listed) - set(observed))
        extra = sorted(set(observed) - set(listed))
        raise PromotionError(f"release set differs from the manifest: missing={missing}, unexpected={extra}")
    for path, entry in listed.items():
        actual = observed[path]
        if actual["size"] != entry["size"]:
            raise PromotionError(f"size mismatch for {path}")
        if actual["sha256"] != entry["sha256"]:
            raise PromotionError(f"digest mismatch for {path}")
    try:
        artifacts.verify_release_set(root, context.tag, context.version)
    except artifacts.ReleaseArtifactError as error:
        raise PromotionError(f"release set is incomplete or inconsistent: {error}") from error


@dataclass
class Outcome:
    promoted: bool
    reason: str
    run_id: int | None = None
    version: str | None = None
    details: dict[str, Any] = field(default_factory=dict)


def promote(
    api: Api,
    context: Context,
    workdir: Path,
    output: Path,
    *,
    verifier: AttestationVerifier = verify_attestation,
) -> Outcome:
    """Verify everything, then and only then fill `output`. Raises on any doubt."""
    check_identity(context)
    if output.exists() or output.is_symlink():
        raise PromotionError("the staging directory already exists")
    workdir.mkdir(parents=True, exist_ok=True)

    run = select_run(api, context)
    release_artifact = find_artifact(api, context, run, RELEASE_SET_ARTIFACT)
    manifest_artifact = find_artifact(api, context, run, MANIFEST_ARTIFACT)
    manifest_zip = fetch_artifact(api, context, manifest_artifact, workdir / "manifest.zip")
    release_zip = fetch_artifact(api, context, release_artifact, workdir / "release-set.zip")

    manifest_dir = workdir / "manifest"
    names = safe_extract(
        manifest_zip, manifest_dir, max_entries=1, max_file=MAX_MANIFEST_BYTES, max_total=MAX_MANIFEST_BYTES
    )
    if names != [MANIFEST_NAME]:
        raise PromotionError("the manifest artifact must contain exactly candidate-manifest.json")
    manifest_path = manifest_dir / MANIFEST_NAME
    verifier(manifest_path, context)
    try:
        document = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise PromotionError(f"candidate manifest is not valid JSON: {error}") from error
    files = validate_manifest(document, context, run)

    tree = workdir / "release-set"
    safe_extract(release_zip, tree)
    verify_tree(tree, files, context)

    try:
        shutil.copytree(tree, output, symlinks=False)
        verify_tree(output, files, context)
    except BaseException:
        shutil.rmtree(output, ignore_errors=True)
        raise
    return Outcome(
        True,
        f"promoted candidate run {run['id']} (attempt {document['run_attempt']})",
        run_id=run["id"],
        version=context.version,
    )


def promote_safely(
    api: Api,
    context: Context,
    workdir: Path,
    output: Path,
    *,
    verifier: AttestationVerifier = verify_attestation,
) -> Outcome:
    """`promote`, but every failure, expected or not, is just "not promoted"."""
    try:
        return promote(api, context, workdir, output, verifier=verifier)
    except PromotionError as error:
        reason = str(error)
    except Exception as error:  # noqa: BLE001 - unexpected failures must also fall back
        reason = f"unexpected {type(error).__name__}: {error}"
    shutil.rmtree(output, ignore_errors=True)
    return Outcome(False, reason, version=context.version)


# ---------------------------------------------------------------------------
# Command line.


def escape_command_data(text: str) -> str:
    return text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def write_outputs(path: Path | None, values: Mapping[str, str]) -> None:
    if path is None:
        return
    with path.open("a", encoding="utf-8") as sink:
        for key, value in values.items():
            single_line = " ".join(value.split())
            sink.write(f"{key}={single_line}\n")


def environment(name: str) -> str:
    value = os.environ.get(name, "")
    if not value:
        raise PromotionError(f"{name} is not set")
    return value


def run_promote(arguments: argparse.Namespace) -> int:
    output_file = Path(os.environ["GITHUB_OUTPUT"]) if os.environ.get("GITHUB_OUTPUT") else None
    version = ""
    try:
        version = read_cargo_version(arguments.cargo_toml)
        context = Context(
            repository=environment("GITHUB_REPOSITORY"),
            sha=environment("GITHUB_SHA"),
            ref_name=environment("GITHUB_REF_NAME"),
            ref_type=environment("GITHUB_REF_TYPE"),
            version=version,
            now=dt.datetime.now(dt.timezone.utc),
        )
        outcome = promote_safely(GhApi(), context, arguments.workdir, arguments.output)
    except Exception as error:  # noqa: BLE001 - never fail open
        shutil.rmtree(arguments.output, ignore_errors=True)
        outcome = Outcome(False, f"{type(error).__name__}: {error}")
    if outcome.promoted:
        print(f"::notice title=Release candidate promoted::{escape_command_data(outcome.reason)}")
    else:
        shutil.rmtree(arguments.output, ignore_errors=True)
        print(
            "::warning title=Release candidate not promoted; building from the tag::"
            + escape_command_data(outcome.reason)
        )
    write_outputs(
        output_file,
        {
            "verified": "true" if outcome.promoted else "false",
            "version": version if outcome.promoted else "",
            "run_id": str(outcome.run_id or ""),
            "reason": outcome.reason,
        },
    )
    return 0


def run_manifest(arguments: argparse.Namespace) -> int:
    try:
        document = build_manifest(
            arguments.root,
            repository=environment("GITHUB_REPOSITORY"),
            commit=environment("GITHUB_SHA"),
            version=arguments.version,
            tag=arguments.tag,
            run_id=int(environment("GITHUB_RUN_ID")),
            run_attempt=int(environment("GITHUB_RUN_ATTEMPT")),
        )
        arguments.output.write_text(render_manifest(document), encoding="utf-8", newline="\n")
    except (PromotionError, artifacts.ReleaseArtifactError, ValueError, OSError) as error:
        print(f"candidate manifest failed: {error}", file=sys.stderr)
        return 1
    print(f"described {len(document['files'])} files in {arguments.output}")
    return 0


def parser() -> argparse.ArgumentParser:
    root = argparse.ArgumentParser(description=__doc__)
    commands = root.add_subparsers(dest="command", required=True)
    manifest = commands.add_parser("manifest", help="describe an assembled release set")
    manifest.add_argument("--root", type=Path, required=True)
    manifest.add_argument("--tag", required=True)
    manifest.add_argument("--version", required=True)
    manifest.add_argument("--output", type=Path, required=True)
    promotion = commands.add_parser("promote", help="verify and stage a candidate at a tag")
    promotion.add_argument("--cargo-toml", type=Path, default=Path("Cargo.toml"))
    promotion.add_argument("--workdir", type=Path, required=True)
    promotion.add_argument("--output", type=Path, required=True)
    return root


def main() -> int:
    arguments = parser().parse_args()
    if arguments.command == "manifest":
        return run_manifest(arguments)
    return run_promote(arguments)


if __name__ == "__main__":
    raise SystemExit(main())
