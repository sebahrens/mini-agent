#!/usr/bin/env python3
"""Validate, smoke, and checksum private release artifacts."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import struct
import subprocess
import sys
import tarfile
import tempfile
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import third_party_licenses as inventory_format  # noqa: E402


SAFE_NAME = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._+-]*$")
SHA256_LINE = re.compile(r"^([0-9a-f]{64})  ([A-Za-z0-9][A-Za-z0-9._+-]*)$")
REQUIRED_DOCUMENTS = ("LICENSE", "NOTICE", "SOURCE.md", "THIRD_PARTY_LICENSES")
INVENTORY_FEATURES = {"default": False, "no-default": True}
RELEASE_TAG = re.compile(
    r"^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$"
)
RELEASE_VERSION = re.compile(
    r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$"
)
# The one list of binary archive targets. Every consumer derives its file names
# from the functions below rather than keeping a private copy.
ARCHIVE_TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
)
VSCODE_TARGETS = (
    "linux-x64",
    "linux-arm64",
    "darwin-x64",
    "darwin-arm64",
    "win32-x64",
    "win32-arm64",
)
MSI_ARCHITECTURES = ("x64", "arm64")
# Directories of the private publication tree, relative to its root.
LAYOUT_ARCHIVES = "archive-set"
LAYOUT_CHECKSUMS = "checksums/SHA256SUMS"
LAYOUT_VSCODE = "vscode"
LAYOUT_WINDOWS = "windows"
WINDOWS_PRIVATE_DIRECTORY_SCRIPT = r"""
$ErrorActionPreference = 'Stop'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$acl = New-Object Security.AccessControl.DirectorySecurity
$acl.SetOwner($identity.User)
$acl.SetAccessRuleProtection($true, $false)
$inheritance = [Security.AccessControl.InheritanceFlags]::ContainerInherit -bor `
    [Security.AccessControl.InheritanceFlags]::ObjectInherit
foreach ($sidValue in @($identity.User.Value, 'S-1-5-18', 'S-1-5-32-544')) {
    $sid = New-Object Security.Principal.SecurityIdentifier($sidValue)
    $rule = New-Object Security.AccessControl.FileSystemAccessRule(
        $sid,
        [Security.AccessControl.FileSystemRights]::FullControl,
        $inheritance,
        [Security.AccessControl.PropagationFlags]::None,
        [Security.AccessControl.AccessControlType]::Allow
    )
    [void]$acl.AddAccessRule($rule)
}
[IO.Directory]::SetAccessControl(
    $env:MINI_AGENT_RELEASE_SMOKE_DIRECTORY,
    $acl
)
"""


# Windows PowerShell starts slowly on a loaded hosted ARM64 runner; ten seconds
# was not enough there (mini-agent-nvnkx.143). A longer bound weakens nothing:
# the script only sets one directory ACL and still fails closed on any error.
WINDOWS_ACL_TIMEOUT_SECONDS = 120


class ReleaseArtifactError(ValueError):
    """A release candidate failed a closed validation gate."""


def valid_version_output(output: str, expected_version: str, target: str | None) -> bool:
    """Accept legacy short output or the exact current three-line identity."""
    lines = output.strip().splitlines()
    if not lines or lines[0] != f"mini-agent {expected_version}":
        return False
    if len(lines) == 1:
        return True
    if len(lines) != 3 or not re.fullmatch(r"build: [0-9a-f]{64}", lines[1]):
        return False
    if not re.fullmatch(r"target: [A-Za-z0-9_][A-Za-z0-9_-]{0,127}", lines[2]):
        return False
    return target is None or lines[2] == f"target: {target}"


def read_expected(path: Path) -> list[str]:
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        raise ReleaseArtifactError(f"cannot read expected artifact set: {error}") from error
    if not lines:
        raise ReleaseArtifactError("expected artifact set is empty")
    if any(not SAFE_NAME.fullmatch(name) for name in lines):
        raise ReleaseArtifactError("expected artifact set contains an unsafe filename")
    if len(lines) != len(set(lines)):
        raise ReleaseArtifactError("expected artifact set contains a duplicate filename")
    return sorted(lines)


def collect_candidates(root: Path) -> dict[str, Path]:
    if not root.is_dir():
        raise ReleaseArtifactError(f"artifact root is not a directory: {root}")
    candidates: dict[str, Path] = {}
    for candidate in sorted(root.rglob("*")):
        if candidate.is_symlink():
            raise ReleaseArtifactError(f"artifact candidate is a symlink: {candidate}")
        if candidate.is_dir():
            continue
        if not candidate.is_file():
            raise ReleaseArtifactError(f"artifact candidate is not a regular file: {candidate}")
        name = candidate.name
        if not SAFE_NAME.fullmatch(name):
            raise ReleaseArtifactError(f"unsafe artifact filename: {name!r}")
        if name in candidates:
            raise ReleaseArtifactError(f"duplicate artifact filename: {name}")
        candidates[name] = candidate
    return candidates


def validate_candidate_set(root: Path, expected: list[str]) -> dict[str, Path]:
    candidates = collect_candidates(root)
    observed = set(candidates)
    required = set(expected)
    missing = sorted(required - observed)
    extra = sorted(observed - required)
    if missing or extra:
        raise ReleaseArtifactError(
            f"artifact set mismatch: missing={missing}, unexpected={extra}"
        )
    return candidates


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def build_manifest(root: Path, expected_file: Path, output: Path) -> None:
    expected = read_expected(expected_file)
    candidates = validate_candidate_set(root, expected)
    manifest = "".join(f"{sha256(candidates[name])}  {name}\n" for name in expected)
    output.write_text(manifest, encoding="ascii", newline="\n")


def parse_manifest(path: Path) -> dict[str, str]:
    try:
        raw = path.read_bytes()
        text = raw.decode("ascii")
    except (OSError, UnicodeDecodeError) as error:
        raise ReleaseArtifactError(f"cannot read ASCII checksum manifest: {error}") from error
    if not text or not text.endswith("\n") or "\r" in text:
        raise ReleaseArtifactError("checksum manifest must be non-empty LF-terminated ASCII")
    parsed: dict[str, str] = {}
    for line in text.splitlines():
        match = SHA256_LINE.fullmatch(line)
        if match is None:
            raise ReleaseArtifactError(f"malformed checksum line: {line!r}")
        digest, name = match.groups()
        if name in parsed:
            raise ReleaseArtifactError(f"duplicate checksum filename: {name}")
        parsed[name] = digest
    if list(parsed) != sorted(parsed):
        raise ReleaseArtifactError("checksum manifest is not deterministically sorted")
    return parsed


def verify_manifest(root: Path, expected_file: Path, manifest_path: Path) -> None:
    verify_manifest_names(root, read_expected(expected_file), manifest_path)


def verify_manifest_names(root: Path, expected: list[str], manifest_path: Path) -> None:
    expected = sorted(expected)
    candidates = collect_candidates(root)
    try:
        manifest_inside_root = manifest_path.resolve().is_relative_to(root.resolve())
    except OSError:
        manifest_inside_root = False
    if manifest_inside_root and candidates.get(manifest_path.name) == manifest_path:
        candidates.pop(manifest_path.name)
    observed = set(candidates)
    required = set(expected)
    missing = sorted(required - observed)
    extra = sorted(observed - required)
    if missing or extra:
        raise ReleaseArtifactError(
            f"artifact set mismatch: missing={missing}, unexpected={extra}"
        )
    manifest = parse_manifest(manifest_path)
    if list(manifest) != expected:
        raise ReleaseArtifactError(
            f"checksum filename set mismatch: expected={expected}, observed={list(manifest)}"
        )
    for name in expected:
        actual = sha256(candidates[name])
        if actual != manifest[name]:
            raise ReleaseArtifactError(f"checksum mismatch: {name}")


def check_release_identity(tag: str, version: str) -> None:
    if RELEASE_TAG.fullmatch(tag) is None:
        raise ReleaseArtifactError(f"invalid release tag: {tag!r}")
    if RELEASE_VERSION.fullmatch(version) is None or tag != f"v{version}":
        raise ReleaseArtifactError(
            f"release tag {tag!r} does not match version {version!r}"
        )


def expected_archive_names(tag: str) -> list[str]:
    """Sixteen binary archives plus the tag-named Corresponding Source archive."""
    check_release_identity(tag, tag[1:])
    return [
        *(f"mini-agent-{target}.tar.gz" for target in ARCHIVE_TARGETS),
        *(f"mini-agent-lite-{target}.tar.gz" for target in ARCHIVE_TARGETS),
        f"mini-agent-{tag}-source.tar.gz",
    ]


def expected_vscode_names(version: str) -> list[str]:
    return [f"mini-agent-{version}-{target}.vsix" for target in VSCODE_TARGETS] + [
        f"mini-agent-{version}-{target}.cdx.json" for target in VSCODE_TARGETS
    ]


def expected_msi_names() -> list[str]:
    return [f"mini-agent-windows-{arch}.msi" for arch in MSI_ARCHITECTURES]


def expected_release_names(tag: str, version: str) -> list[str]:
    """The exact 34 publication assets, in one place."""
    check_release_identity(tag, version)
    return [
        *expected_archive_names(tag),
        "SHA256SUMS",
        "VSIX_SHA256SUMS",
        "MSI_SHA256SUMS",
        *expected_msi_names(),
        *expected_vscode_names(version),
    ]


def verify_release_set(root: Path, tag: str, version: str) -> None:
    """Closed validation of the complete private publication tree."""
    check_release_identity(tag, version)
    validate_candidate_set(root, sorted(expected_release_names(tag, version)))
    verify_manifest_names(
        root / LAYOUT_ARCHIVES, expected_archive_names(tag), root / LAYOUT_CHECKSUMS
    )
    verify_manifest_names(
        root / LAYOUT_VSCODE,
        expected_vscode_names(version),
        root / LAYOUT_VSCODE / "VSIX_SHA256SUMS",
    )
    verify_manifest_names(
        root / LAYOUT_WINDOWS,
        expected_msi_names(),
        root / LAYOUT_WINDOWS / "MSI_SHA256SUMS",
    )


MACHO_CPU = {"x86_64": 0x01000007, "aarch64": 0x0100000C}
LC_VERSION_MIN_MACOSX = 0x24
LC_BUILD_VERSION = 0x32
PLATFORM_MACOS = 1


def parse_os_version(text: str) -> tuple[int, int, int]:
    match = re.fullmatch(r"([0-9]{1,3})\.([0-9]{1,3})(?:\.([0-9]{1,3}))?", text)
    if match is None:
        raise ReleaseArtifactError(f"invalid OS version: {text!r}")
    major, minor, patch = match.groups()
    return int(major), int(minor), int(patch or 0)


def macho_identity(path: Path) -> tuple[str, tuple[int, int, int]]:
    """Return (architecture, minimum macOS) of a thin 64-bit little-endian Mach-O."""
    try:
        with path.open("rb") as source:
            header = source.read(32)
            if len(header) < 32 or header[:4] != b"\xcf\xfa\xed\xfe":
                raise ReleaseArtifactError(f"not a thin 64-bit Mach-O executable: {path}")
            cpu, _sub, _type, count, size = struct.unpack_from("<IIIII", header, 4)
            if not 0 < count <= 4096 or not 0 < size <= 1024 * 1024:
                raise ReleaseArtifactError(f"implausible Mach-O load commands: {path}")
            commands = source.read(size)
    except OSError as error:
        raise ReleaseArtifactError(f"cannot read Mach-O file: {error}") from error
    if len(commands) != size:
        raise ReleaseArtifactError(f"truncated Mach-O load commands: {path}")
    architecture = next((name for name, value in MACHO_CPU.items() if value == cpu), None)
    if architecture is None:
        raise ReleaseArtifactError(f"unsupported Mach-O CPU type {cpu:#x}: {path}")
    minimum: tuple[int, int, int] | None = None
    offset = 0
    for _ in range(count):
        if offset + 8 > len(commands):
            raise ReleaseArtifactError(f"truncated Mach-O load command: {path}")
        command, length = struct.unpack_from("<II", commands, offset)
        if length < 8 or offset + length > len(commands):
            raise ReleaseArtifactError(f"malformed Mach-O load command: {path}")
        encoded: int | None = None
        if command == LC_BUILD_VERSION and length >= 16:
            platform, encoded = struct.unpack_from("<II", commands, offset + 8)
            if platform != PLATFORM_MACOS:
                encoded = None
        elif command == LC_VERSION_MIN_MACOSX and length >= 16:
            encoded = struct.unpack_from("<I", commands, offset + 8)[0]
        if encoded is not None:
            found = (encoded >> 16, (encoded >> 8) & 0xFF, encoded & 0xFF)
            if minimum is not None and minimum != found:
                raise ReleaseArtifactError(f"conflicting Mach-O minimum OS versions: {path}")
            minimum = found
        offset += length
    if minimum is None:
        raise ReleaseArtifactError(f"Mach-O file declares no minimum macOS version: {path}")
    return architecture, minimum


def check_macho(path: Path, architecture: str, maximum_minimum_os: str) -> str:
    """Require this architecture and a minimum OS no higher than the recorded one."""
    if architecture not in MACHO_CPU:
        raise ReleaseArtifactError(f"unsupported architecture: {architecture!r}")
    limit = parse_os_version(maximum_minimum_os)
    observed_architecture, minimum = macho_identity(path)
    if observed_architecture != architecture:
        raise ReleaseArtifactError(
            f"{path.name} is {observed_architecture}, expected {architecture}"
        )
    if minimum > limit:
        raise ReleaseArtifactError(
            f"{path.name} requires macOS {'.'.join(map(str, minimum))}, "
            f"which exceeds the recorded minimum {maximum_minimum_os}"
        )
    return f"{path.name}: {observed_architecture}, minimum macOS {'.'.join(map(str, minimum))}"


def _validate_archive_members(archive: Path, executable_name: str) -> None:
    expected = [executable_name, *REQUIRED_DOCUMENTS]
    with tarfile.open(archive, "r:gz") as bundle:
        members = bundle.getmembers()
    names = [member.name for member in members]
    if names != expected:
        raise ReleaseArtifactError(
            f"release archive payload mismatch: expected={expected}, observed={names}"
        )
    if any(not member.isfile() for member in members):
        raise ReleaseArtifactError("release archive contains a non-regular member")
    if os.name != "nt" and members[0].mode & 0o111 == 0:
        raise ReleaseArtifactError("release executable has no executable mode bit")


def _extract_regular_members(archive: Path, destination: Path) -> None:
    with tarfile.open(archive, "r:gz") as bundle:
        for member in bundle.getmembers():
            source = bundle.extractfile(member)
            if source is None:
                raise ReleaseArtifactError(f"cannot read archive member: {member.name}")
            target = destination / member.name
            target.write_bytes(source.read())
            target.chmod(member.mode & 0o777)


def _run(
    binary: Path,
    *arguments: str,
    environment: Mapping[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(
            [str(binary), *arguments],
            capture_output=True,
            text=True,
            timeout=45,
            check=False,
            env=environment,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ReleaseArtifactError(f"packaged executable failed to run: {error}") from error


def _closed_windows_preflight_status(
    binary: Path,
    platform_name: str = os.name,
    environment: Mapping[str, str] | None = None,
) -> str:
    if platform_name != "nt":
        return "not-run"
    helper = _run(
        binary,
        "--mini-agent-windows-worker-preflight-v1",
        environment=environment,
    )
    return str(helper.returncode)


def _harden_windows_install_directory(
    directory: Path,
    platform_name: str = os.name,
    environment: Mapping[str, str] = os.environ,
) -> None:
    if platform_name != "nt":
        return
    system_root = environment.get("SystemRoot")
    if not system_root:
        raise ReleaseArtifactError(
            "cannot create a private Windows smoke-install directory"
        )
    powershell = (
        Path(system_root)
        / "System32"
        / "WindowsPowerShell"
        / "v1.0"
        / "powershell.exe"
    )
    acl_environment = dict(environment)
    acl_environment["MINI_AGENT_RELEASE_SMOKE_DIRECTORY"] = str(directory)
    try:
        hardened = subprocess.run(
            [
                str(powershell),
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                WINDOWS_PRIVATE_DIRECTORY_SCRIPT,
            ],
            capture_output=True,
            text=True,
            timeout=WINDOWS_ACL_TIMEOUT_SECONDS,
            check=False,
            env=acl_environment,
        )
    except subprocess.TimeoutExpired as error:
        raise ReleaseArtifactError(
            "cannot create a private Windows smoke-install directory "
            f"(timed out after {WINDOWS_ACL_TIMEOUT_SECONDS} s)"
        ) from error
    except OSError as error:
        raise ReleaseArtifactError(
            "cannot create a private Windows smoke-install directory "
            f"({type(error).__name__})"
        ) from error
    if hardened.returncode != 0:
        raise ReleaseArtifactError(
            "cannot create a private Windows smoke-install directory "
            f"(exit code {hardened.returncode})"
        )


def _smoke_install_parent(
    environment: Mapping[str, str] = os.environ,
    platform_name: str = os.name,
) -> Path | None:
    if platform_name != "nt":
        return None
    value = environment.get("LOCALAPPDATA")
    if not value:
        raise ReleaseArtifactError(
            "Windows archive smoke requires a local per-user installation root"
        )
    root = Path(value)
    if not root.is_dir() or root.is_symlink():
        raise ReleaseArtifactError(
            "Windows archive smoke installation root is unavailable or unsafe"
        )
    return root


def _smoke_environment(
    destination: Path,
    environment: Mapping[str, str] = os.environ,
    platform_name: str = os.name,
) -> dict[str, str] | None:
    if platform_name != "nt":
        return None
    smoke_environment = dict(environment)
    smoke_environment["LOCALAPPDATA"] = str(destination)
    return smoke_environment


def _cargo_metadata(target: str, no_default_features: bool) -> dict[str, Any]:
    return inventory_format.cargo_metadata(
        root=inventory_format.ROOT,
        target=target,
        no_default_features=no_default_features,
    )


def package_digest(target: str, features: str, packages: set[tuple[str, str]]) -> str:
    """Bind the complete package set to one target and Cargo feature selection."""
    if not packages:
        raise ReleaseArtifactError("empty release dependency resolution")
    payload = json.dumps([target, features, sorted(packages)], separators=(",", ":"))
    return hashlib.sha256(payload.encode("utf-8")).hexdigest()


def locked_digests(targets: list[str]) -> dict[str, dict[str, str]]:
    """Run on a clean runner independently of the archive builders."""
    return {
        target: {
            features: package_digest(
                target, features,
                inventory_format.expected_package_names(_cargo_metadata(target, lite)),
            )
            for features, lite in INVENTORY_FEATURES.items()
        }
        for target in targets
    }


def verify_third_party_inventory(
    archive: Path,
    *,
    target: str,
    features: str,
    metadata_loader: Callable[[str, bool], Mapping[str, Any]] = _cargo_metadata,
    expected_digest: str | None = None,
) -> int:
    """Require the archive's inventory to name every package of its build.

    The expected set is every non-workspace package of
    `cargo metadata --locked --offline --format-version 1` filtered to the
    archive's target and feature set.
    """

    if features not in INVENTORY_FEATURES:
        raise ReleaseArtifactError(f"unknown inventory feature set: {features!r}")
    no_default_features = INVENTORY_FEATURES[features]
    with tarfile.open(archive, "r:gz") as bundle:
        member = bundle.extractfile("THIRD_PARTY_LICENSES")
        if member is None:
            raise ReleaseArtifactError("release archive has no THIRD_PARTY_LICENSES")
        try:
            text = member.read().decode("utf-8")
        except UnicodeDecodeError as error:
            raise ReleaseArtifactError("THIRD_PARTY_LICENSES is not UTF-8") from error
    try:
        if expected_digest is not None:
            # The reference comes from the independent same-run Cargo job,
            # never from the archive or a manifest produced by its builder.
            inventory = inventory_format.parse_inventory(text)
            packages = inventory["packages"]
            if (inventory["target"] != target
                    or inventory["features"] != ("--no-default-features" if no_default_features else "default")
                    or package_digest(target, features, packages) != expected_digest):
                raise ReleaseArtifactError("archive inventory differs from locked release resolution")
            git = inventory_format.git_component(inventory_format.ROOT)
            if not git or (git["name"], git["version"]) not in inventory["native_components"]:
                raise ReleaseArtifactError("archive inventory omits the pinned native Git component")
            return len(packages)
        metadata = metadata_loader(target, no_default_features)
        return inventory_format.verify_inventory(
            text,
            metadata,
            target=target,
            no_default_features=no_default_features,
        )
    except inventory_format.InventoryError as error:
        raise ReleaseArtifactError(str(error)) from error


def smoke_archive(
    archive: Path,
    executable_name: str,
    expected_version: str,
    js_expectation: str,
    *,
    inventory_target: str,
    inventory_features: str,
    metadata_loader: Callable[[str, bool], Mapping[str, Any]] = _cargo_metadata,
    expected_digest: str | None = None,
) -> None:
    if not archive.is_file() or archive.is_symlink():
        raise ReleaseArtifactError(f"release archive is not a regular file: {archive}")
    if not SAFE_NAME.fullmatch(executable_name):
        raise ReleaseArtifactError("unsafe executable name")
    _validate_archive_members(archive, executable_name)
    verify_third_party_inventory(
        archive,
        target=inventory_target,
        features=inventory_features,
        metadata_loader=metadata_loader,
        expected_digest=expected_digest,
    )
    install_parent = _smoke_install_parent()
    with tempfile.TemporaryDirectory(
        prefix="mini-agent-release-smoke-", dir=install_parent
    ) as directory:
        destination = Path(directory)
        _harden_windows_install_directory(destination)
        _extract_regular_members(archive, destination)
        binary = destination / executable_name
        smoke_environment = _smoke_environment(destination)
        version = _run(binary, "--version", environment=smoke_environment)
        expected = f"mini-agent {expected_version}"
        if version.returncode != 0 or not valid_version_output(
            version.stdout, expected_version, inventory_target
        ):
            raise ReleaseArtifactError(
                f"packaged version smoke failed: expected={expected!r}, "
                f"status={version.returncode}, stdout={version.stdout.strip()!r}"
            )
        js = _run(binary, "--js-runtime-check", environment=smoke_environment)
        if js_expectation == "yes":
            if js.returncode != 0 or js.stdout.strip() != "JS runtime check: PASS (2)":
                helper_status = _closed_windows_preflight_status(
                    binary, environment=smoke_environment
                )
                raise ReleaseArtifactError(
                    "packaged JS runtime smoke failed: "
                    f"status={js.returncode}, stdout={js.stdout.strip()!r}, "
                    f"stderr={js.stderr.strip()!r}, "
                    f"closed_preflight_stage_status={helper_status}"
                )
        elif js_expectation == "unavailable":
            expected_errors = (
                "JavaScript runtime self-check could not execute",
                "JavaScript worker containment is unavailable",
            )
            if (
                js.returncode == 0
                or js.stdout.strip()
                or any(message not in js.stderr for message in expected_errors)
            ):
                raise ReleaseArtifactError(
                    "packaged JS runtime did not fail closed as unavailable: "
                    f"status={js.returncode}, stdout={js.stdout.strip()!r}, "
                    f"stderr={js.stderr.strip()!r}"
                )
        elif js_expectation == "no":
            if js.returncode == 0 or "unexpected argument" not in js.stderr:
                raise ReleaseArtifactError(
                    "lite archive unexpectedly exposes the JS runtime check"
                )
        else:
            raise ReleaseArtifactError(
                f"unknown JS smoke expectation: {js_expectation!r}"
            )


def parser() -> argparse.ArgumentParser:
    root = argparse.ArgumentParser(description=__doc__)
    subcommands = root.add_subparsers(dest="command", required=True)
    for name in ("manifest", "verify"):
        command = subcommands.add_parser(name)
        command.add_argument("--root", type=Path, required=True)
        command.add_argument("--expected-file", type=Path, required=True)
        command.add_argument("--manifest", type=Path, required=True)
    candidate_set = subcommands.add_parser("validate-set")
    candidate_set.add_argument("--root", type=Path, required=True)
    candidate_set.add_argument("--expected-file", type=Path, required=True)
    names = subcommands.add_parser("expected-names")
    names.add_argument(
        "--set", dest="name_set", choices=("archives", "vscode", "msi", "release"), required=True
    )
    names.add_argument("--tag", required=True)
    names.add_argument("--version", required=True)
    release_set = subcommands.add_parser("verify-release-set")
    release_set.add_argument("--root", type=Path, required=True)
    release_set.add_argument("--tag", required=True)
    release_set.add_argument("--version", required=True)
    macho = subcommands.add_parser("check-macho")
    macho.add_argument("--binary", type=Path, required=True)
    macho.add_argument("--arch", choices=tuple(MACHO_CPU), required=True)
    macho.add_argument(
        "--max-min-os",
        required=True,
        help="highest acceptable minimum macOS version, e.g. 10.12",
    )
    resolutions = subcommands.add_parser("inventory-digests")
    resolutions.add_argument("targets", nargs="+")
    smoke = subcommands.add_parser("smoke")
    smoke.add_argument("--expected-inventory-digest", help="Independent locked resolution from this release run")
    smoke.add_argument("--archive", type=Path, required=True)
    smoke.add_argument("--executable-name", required=True)
    smoke.add_argument("--expected-version", required=True)
    smoke.add_argument(
        "--expect-js", choices=("yes", "no", "unavailable"), required=True
    )
    smoke.add_argument(
        "--inventory-target",
        required=True,
        help="Rust target triple whose locked resolution THIRD_PARTY_LICENSES must cover",
    )
    smoke.add_argument(
        "--inventory-features",
        choices=tuple(INVENTORY_FEATURES),
        required=True,
        help="feature set the archive was built with (default or no-default)",
    )
    return root


def main() -> int:
    args = parser().parse_args()
    try:
        if args.command == "inventory-digests":
            print(json.dumps(locked_digests(args.targets), separators=(",", ":")))
        elif args.command == "manifest":
            build_manifest(args.root, args.expected_file, args.manifest)
        elif args.command == "verify":
            verify_manifest(args.root, args.expected_file, args.manifest)
        elif args.command == "validate-set":
            validate_candidate_set(args.root, read_expected(args.expected_file))
        elif args.command == "expected-names":
            check_release_identity(args.tag, args.version)
            selected = {
                "archives": lambda: expected_archive_names(args.tag),
                "vscode": lambda: expected_vscode_names(args.version),
                "msi": expected_msi_names,
                "release": lambda: expected_release_names(args.tag, args.version),
            }[args.name_set]()
            print("\n".join(selected))
        elif args.command == "verify-release-set":
            verify_release_set(args.root, args.tag, args.version)
        elif args.command == "check-macho":
            print(check_macho(args.binary, args.arch, args.max_min_os))
        else:
            smoke_archive(
                args.archive,
                args.executable_name,
                args.expected_version,
                args.expect_js,
                inventory_target=args.inventory_target,
                inventory_features=args.inventory_features,
                expected_digest=args.expected_inventory_digest,
            )
    except (ReleaseArtifactError, inventory_format.InventoryError) as error:
        print(f"release artifact validation failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
