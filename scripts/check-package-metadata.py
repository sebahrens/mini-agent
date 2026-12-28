#!/usr/bin/env python3
"""Validate that release and package metadata use Cargo's canonical binary."""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
import tomllib
from fnmatch import fnmatchcase
from pathlib import Path
from typing import Any
from urllib.parse import unquote


ROOT = Path(__file__).resolve().parents[1]
RELEASE_TAG_PATTERN = re.compile(
    r"^v(?:0|[1-9][0-9]*)\."
    r"(?:0|[1-9][0-9]*)\."
    r"(?:0|[1-9][0-9]*)"
    r"(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$"
)
FULL_COMMIT_SHA = re.compile(r"^[0-9a-f]{40}$")
VERSION_COMMENT = re.compile(r"^v\d+(?:\.\d+){0,2}(?:[-+][0-9A-Za-z.-]+)?$")
# Remote actions may only bypass immutable pins after an explicit, reviewed entry here.
RELEASE_ACTION_PIN_ALLOWLIST: frozenset[str] = frozenset({
    # Same tagged source; nested remote action pin is checked by
    # scripts.tests.test_git_runtime_ci. No other local action is exempt.
    "./.github/actions/prepare-git-runtime",
    # release.yml calls the reusable candidate workflow from the same commit.
    "./.github/workflows/release-candidate.yml",
})
CANONICAL_GPL3_LICENSE_SHA256 = (
    "3972dc9744f6499f0f9b2dbf76696f2ae7ad8af9b23dde66d6af86c9dfb36986"
)
APPROVED_RELEASE_ACTIONS = {
    ("actions/checkout", "v7.0.1"): "3d3c42e5aac5ba805825da76410c181273ba90b1",
    (
        "actions-rust-lang/setup-rust-toolchain",
        "v1.17.0",
    ): "166cdcfd11aee3cb47222f9ddb555ce30ddb9659",
    (
        "taiki-e/install-action",
        "v2.85.9",
    ): "91ddec75689c4c78665b598d188dc821c5a43e5c",
    (
        "actions/upload-artifact",
        "v7.0.1",
    ): "043fb46d1a93c77aae656e7c1c64a875d1fc6a0a",
    (
        "actions/download-artifact",
        "v4.3.0",
    ): "d3f86a106a0bac45b974a628896c90dbdf5c8093",
    (
        "actions/setup-node",
        "v4.4.0",
    ): "49933ea5288caeca8642d1e84afbd3f7d6820020",
    (
        "actions/attest",
        "v4.2.2",
    ): "1e69f48acb82d1966a394da916b4c1698aa569d6",
}
DISTRIBUTION_NOTICE_FRAGMENTS: dict[str, tuple[str, ...]] = {
    "packaging/homebrew/zerostack.rb": (
        'pkgshare.install "LICENSE", "NOTICE", "SOURCE.md"',
        'pkgshare.install "THIRD_PARTY_LICENSES" if File.exist?("THIRD_PARTY_LICENSES")',
    ),
    "packaging/aur/PKGBUILD": (
        'install -Dm644 NOTICE "${pkgdir}/usr/share/doc/${pkgname}/NOTICE"',
        'install -Dm644 SOURCE.md "${pkgdir}/usr/share/doc/${pkgname}/SOURCE.md"',
        "if [ -f THIRD_PARTY_LICENSES ]; then",
        'install -Dm644 THIRD_PARTY_LICENSES "${pkgdir}/usr/share/licenses/${pkgname}/THIRD_PARTY_LICENSES"',
    ),
    "packaging/conda/zerostack-bin/build.sh": (
        'install -Dm644 "${SRC_DIR}/NOTICE" "${PREFIX}/share/doc/${PKG_NAME}/NOTICE"',
        'install -Dm644 "${SRC_DIR}/SOURCE.md" "${PREFIX}/share/doc/${PKG_NAME}/SOURCE.md"',
        'if [[ -f "${SRC_DIR}/THIRD_PARTY_LICENSES" ]]; then',
        'install -Dm644 "${SRC_DIR}/THIRD_PARTY_LICENSES" "${PREFIX}/share/licenses/${PKG_NAME}/THIRD_PARTY_LICENSES"',
    ),
    "packaging/conda/zerostack/build.sh": (
        'install -Dm644 NOTICE "${PREFIX}/share/doc/${PKG_NAME}/NOTICE"',
        'install -Dm644 SOURCE.md "${PREFIX}/share/doc/${PKG_NAME}/SOURCE.md"',
        "if [[ -f scripts/third_party_licenses.py ]]; then",
        "python3 scripts/third_party_licenses.py generate",
        'install -Dm644 THIRD_PARTY_LICENSES "${PREFIX}/share/doc/${PKG_NAME}/THIRD_PARTY_LICENSES"',
    ),
}
USES_ENTRY = re.compile(
    r"(?P<quote>['\"]?)(?P<reference>[^\s#'\"]+)(?P=quote)"
    r"(?:\s+#\s*(?P<version>\S+))?"
)
RUBY_YAML_TO_JSON = """
require "json"
require "yaml"
document = YAML.safe_load(STDIN.read, aliases: false)
STDOUT.write(JSON.generate(document))
"""
RUBY_YAML_USES_TO_JSON = """
require "json"
require "psych"
entries = []
errors = []
walk = lambda do |node|
  if node.is_a?(Psych::Nodes::Mapping)
    node.children.each_slice(2) do |key, value|
      if key.is_a?(Psych::Nodes::Scalar) && key.value == "uses"
        if value.is_a?(Psych::Nodes::Scalar)
          entries << {"reference" => value.value, "line" => key.start_line + 1}
        else
          errors << "release workflow has a non-string uses value"
        end
      end
      walk.call(key)
      walk.call(value)
    end
  elsif node.respond_to?(:children) && node.children
    node.children.each { |child| walk.call(child) }
  end
end
walk.call(Psych.parse_stream(STDIN.read))
STDOUT.write(JSON.generate({"entries" => entries, "errors" => errors}))
"""


def parse_yaml_document(text: str) -> Any:
    """Parse YAML with Ruby's standard Psych parser and return JSON-compatible data."""

    result = subprocess.run(
        ["ruby", "--disable-gems", "-e", RUBY_YAML_TO_JSON],
        input=text,
        check=False,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        detail = result.stderr.strip().splitlines()
        message = detail[-1] if detail else "unknown parser failure"
        raise ValueError(f"YAML parsing failed: {message}")
    return json.loads(result.stdout)


def parse_yaml_uses_entries(text: str) -> tuple[list[dict[str, Any]], list[str]]:
    """Collect every uses node with its exact one-based YAML source line."""

    result = subprocess.run(
        ["ruby", "--disable-gems", "-e", RUBY_YAML_USES_TO_JSON],
        input=text,
        check=False,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        detail = result.stderr.strip().splitlines()
        message = detail[-1] if detail else "unknown parser failure"
        raise ValueError(f"YAML source parsing failed: {message}")
    parsed = json.loads(result.stdout)
    if not isinstance(parsed, dict):
        raise ValueError("YAML source parser returned an invalid document")
    entries = parsed.get("entries")
    errors = parsed.get("errors")
    if not isinstance(entries, list) or not isinstance(errors, list):
        raise ValueError("YAML source parser returned invalid uses metadata")
    return entries, errors


CANONICAL_REPOSITORY = "sebahrens/mini-agent"
CANONICAL_REPOSITORY_URL = f"https://github.com/{CANONICAL_REPOSITORY}"
LEGACY_COORDINATES = (
    ("gi-" + "dellav/zerostack").casefold(),
    ("gi-" + "dellav.github.io/zerostack").casefold(),
)
HISTORICAL_COORDINATE_ALLOWLIST = (
    "docs/specs/superseded/",
    # The beads issue archive is a historical record, not a shipped artifact:
    # the issue that renamed the repository necessarily quotes the coordinate
    # it replaced. Nothing is built, downloaded, or published from here, so an
    # old coordinate in the archive cannot point a user at the wrong release.
    ".beads/",
)
UPSTREAM_PROVENANCE_FILES = frozenset({"README.md", "NOTICE"})
SUPPORTED_PACKAGE_CHANNELS = ("cargo", "aur", "conda", "homebrew")
REMOVED_NIX_ENTRYPOINTS = (
    "default.nix",
    "release.nix",
    "shell.nix",
    "nix/overlay/default.nix",
    "nix/overlay/development.nix",
    "nix/package/dev-shell.nix",
    "nix/package/zerostack.nix",
)
# The release workflow reads the version once from Cargo.toml in the
# package-metadata job and every later job consumes that output; artifact
# names must never carry a hard-coded version literal.
RELEASE_VERSION_OUTPUT = "version: ${{ steps.identity.outputs.version }}"
RELEASE_VERSION_EXPORT = 'echo "version=$version" >> "$GITHUB_OUTPUT"'
RELEASE_VERSION_CONSUMER = (
    "RELEASE_VERSION: ${{ needs.package-metadata.outputs.version }}"
)
RELEASE_VERSION_CONSUMER_JOBS = (
    "archive-smoke",
    "checksums",
    "vscode-vsix",
    "vscode-candidates",
    "windows-msi",
    "assemble",
)
HARDCODED_RELEASE_VERSION = re.compile(r"mini-agent-v?\d+\.\d+\.\d+")
# `just sync-version` writes this digest into every recipe when the version
# changes; `just post-release` replaces it with the published artifact digests.
RELEASE_DIGEST_PLACEHOLDER = "0" * 64
RECIPE_DIGEST_FILES = (
    "packaging/homebrew/zerostack.rb",
    "packaging/aur/PKGBUILD",
    "packaging/aur/.SRCINFO",
    "packaging/conda/zerostack-bin/meta.yaml",
    "packaging/conda/zerostack/meta.yaml",
)
SHA256_DIGEST = re.compile(r"\b[0-9a-f]{64}\b")
RELEASE_BUILD_COMMAND = re.compile(r"^\s*run:\s*(?:cargo|cross) build\b.*$", re.MULTILINE)
EXPECTED_CROSS_IMAGES = {
    "aarch64-unknown-linux-musl": (
        "ghcr.io/cross-rs/aarch64-unknown-linux-musl@"
        "sha256:35b37736695ca86f2725c008f097195d4b954e3604c549e3bbd03dadc70ea790"
    ),
    "x86_64-unknown-linux-musl": (
        "ghcr.io/cross-rs/x86_64-unknown-linux-musl@"
        "sha256:a3942dd42a4de523dc77977b15f7bfc9007c242fe84bfbc555007bdb16703b61"
    ),
}
EXPECTED_ARCHIVE_ARRAY = re.compile(
    r"^\s*expected=\(\n(?P<body>(?:\s+[^\n]+\n)+?)\s*\)$", re.MULTILINE
)
MARKDOWN_LINK = re.compile(
    r"!?\[[^\]]*\]\((?P<target><[^>]+>|[^)\s]+)(?:\s+['\"][^)]*['\"])?\)"
)


def cargo_metadata(root: Path) -> dict[str, Any]:
    result = subprocess.run(
        [
            "cargo",
            "metadata",
            "--locked",
            "--no-deps",
            "--format-version",
            "1",
        ],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
    )
    return json.loads(result.stdout)


def validate_clean_tracked_worktree(root: Path) -> list[str]:
    """Require tracked index and worktree content to match the tagged commit."""
    errors: list[str] = []
    for command, label in (
        (["git", "diff", "--quiet", "--"], "working tree"),
        (["git", "diff", "--cached", "--quiet", "--"], "index"),
    ):
        try:
            result = subprocess.run(command, cwd=root, check=False)
        except OSError as error:
            errors.append(f"could not inspect tracked release {label}: {error}")
            continue
        if result.returncode == 1:
            errors.append(
                f"tracked release {label} is dirty; commit or restore changes "
                "before creating a tag"
            )
        elif result.returncode != 0:
            errors.append(
                f"could not inspect tracked release {label}: git exited "
                f"with status {result.returncode}"
            )
    return errors


def validate_license_identity(root: Path) -> list[str]:
    license_path = root / "LICENSE"
    if not license_path.is_file():
        return ["LICENSE is missing"]
    if hashlib.sha256(license_path.read_bytes()).hexdigest() != CANONICAL_GPL3_LICENSE_SHA256:
        return ["LICENSE is not the canonical GPL-3.0-only text"]
    return []


def canonical_binary(metadata: dict[str, Any], root: Path) -> tuple[str | None, list[str]]:
    manifest = (root / "Cargo.toml").resolve()
    package = next(
        (
            candidate
            for candidate in metadata.get("packages", [])
            if Path(candidate["manifest_path"]).resolve() == manifest
        ),
        None,
    )
    if package is None:
        return None, [f"Cargo metadata does not contain root package {manifest}"]

    binary = (
        package.get("metadata", {})
        .get("release", {})
        .get("canonical-binary")
    )
    if not isinstance(binary, str) or not binary:
        return None, [
            "Cargo.toml must define package.metadata.release.canonical-binary"
        ]

    binary_targets = {
        target["name"]
        for target in package.get("targets", [])
        if "bin" in target.get("kind", [])
    }
    if binary not in binary_targets:
        return binary, [
            f"canonical binary {binary!r} is not a Cargo binary target: "
            f"{sorted(binary_targets)}"
        ]
    return binary, []


CANDIDATE_WORKFLOW = ".github/workflows/release-candidate.yml"
RELEASE_WORKFLOW = ".github/workflows/release.yml"
CANDIDATE_LOCAL_REFERENCE = "./.github/workflows/release-candidate.yml"
FORBIDDEN_BINARY_PATHS = (
    "target/${{ matrix.target }}/release/zerostack",
    "zerostack-${{ matrix.target }}.tar.gz",
    "zerostack-lite-${{ matrix.target }}.tar.gz",
)
RELEASE_SET_HELPER = "python3 scripts/release_artifacts.py"
INTEL_RUNNER = "macos-15-intel"
# release.yml's gates, as exact expressions. The truth table is tested.
PROMOTED = "(needs.promote.result == 'success' && needs.promote.outputs.promoted == 'true')"
CANDIDATE_BUILT = "needs.candidate.result == 'success'"
RELEASE_CANDIDATE_CONDITION = (
    "${{ !cancelled() && needs.verify-tag.result == 'success' "
    "&& needs.promote.outputs.promoted != 'true' }}"
)
RELEASE_VERIFY_CI_CONDITION = (
    "${{ !cancelled() && needs.verify-tag.result == 'success' "
    f"&& ({PROMOTED} || {CANDIDATE_BUILT}) }}}}"
)
RELEASE_PUBLISH_CONDITION = (
    "${{ !cancelled() && needs.verify-tag.result == 'success' "
    "&& needs.verify-ci.result == 'success' "
    f"&& ({PROMOTED} || {CANDIDATE_BUILT}) }}}}"
)


def _triggers(document: Any) -> Any:
    # Psych reads the bare key `on` as the boolean true.
    if not isinstance(document, dict):
        return None
    return document.get("true", document.get("on"))


def validate_workflow(text: str, binary: str) -> list[str]:
    """Validate release-candidate.yml: every build, smoke, VSIX, MSI and the assembled set."""
    errors: list[str] = []
    name = CANDIDATE_WORKFLOW
    try:
        document = parse_yaml_document(text)
    except (FileNotFoundError, json.JSONDecodeError, ValueError):
        document = None
    triggers = _triggers(document)
    if (
        not isinstance(triggers, dict)
        or set(triggers) != {"workflow_dispatch", "workflow_call"}
        or triggers.get("workflow_dispatch") is not None
    ):
        errors.append(
            f"{name} must trigger only on workflow_dispatch (without inputs) and workflow_call"
        )
    package_metadata_job = _workflow_job(text, "package-metadata")
    release_identity_fragments = (
        "RELEASE_TAG: ${{ steps.identity.outputs.tag }}",
        '--ref-type tag',
        '--release-tag "$RELEASE_TAG"',
        '[ "$GITHUB_REF_TYPE" = tag ] && [ "$GITHUB_REF_NAME" != "$tag" ]',
        'tag="v$version"',
    )
    if not all(
        fragment in package_metadata_job
        for fragment in release_identity_fragments
    ):
        errors.append(
            f"{name} package-metadata job must validate "
            "release identity before builds"
        )
    required_counts = {
        f"CANONICAL_BINARY: {binary}": 1,
        'RUSTFLAGS: ""': 1,
        "tool: cross@0.2.5": 1,
        # Full and lite are separate jobs; the Intel macOS cross-build, the
        # native builds and the Windows builds each carry one command.
        'run: cargo build --locked --release ${FEATURE_FLAGS:+"$FEATURE_FLAGS"} --target "$BUILD_TARGET"': 3,
        "run: cross build --locked --release --target ${{ matrix.target }}": 1,
        "run: cross build --locked --release --no-default-features --target ${{ matrix.target }}": 1,
        # 4 jobs produce archives: build, build-macos-intel, build-windows, build-static.
        'archive="${CANONICAL_BINARY}${ARCHIVE_INFIX}-${BUILD_TARGET}.tar.gz"': 3,
        'archive="${CANONICAL_BINARY}-${{ matrix.target }}.tar.gz"': 1,
        'archive="${CANONICAL_BINARY}-lite-${{ matrix.target }}.tar.gz"': 1,
        # All binary archives use the fail-closed GPL payload packager.
        "python3 scripts/package-release-binary.py \\": 5,
        '--executable-name "$CANONICAL_BINARY"': 4,
        '--executable-name "${CANONICAL_BINARY}.exe"': 1,
        '"$smoke_dir/$CANONICAL_BINARY" --version | grep -Fq -- '
        '"$CANONICAL_BINARY "': 3,
        'file "$smoke_dir/$CANONICAL_BINARY" | grep -Fq -- "ARM aarch64"': 2,
        'readelf -l "$smoke_dir/$CANONICAL_BINARY" > '
        '"$smoke_dir/program-headers"': 2,
        'if grep -Fq -- "INTERP" "$smoke_dir/program-headers"; then': 2,
    }
    for fragment, expected_count in required_counts.items():
        observed_count = text.count(fragment)
        if observed_count != expected_count:
            errors.append(
                f"{name} must contain "
                f"{fragment!r} exactly {expected_count} time(s), found "
                f"{observed_count}"
            )

    corresponding_source_fragments = (
        "corresponding-source:",
        'bash scripts/package-corresponding-source.sh "$RELEASE_TAG" . HEAD --allow-pretag-release',
        "name: corresponding-source",
    )
    missing_source_fragments = [
        fragment for fragment in corresponding_source_fragments if fragment not in text
    ]
    if missing_source_fragments:
        errors.append(
            f"{name} must build and validate vendored "
            f"Corresponding Source; missing={missing_source_fragments}"
        )

    static_job = _workflow_job(text, "build-static")
    if (
        static_job.count("          - os: ubuntu-latest") != 2
        or "ubuntu-24.04-arm" in static_job
    ):
        errors.append(
            f"{name} musl builds must run cross from "
            "ubuntu-latest x86_64 hosts"
        )

    build_commands = RELEASE_BUILD_COMMAND.findall(text)
    if any("--all-features" in command for command in build_commands):
        errors.append(
            f"{name} full archives must use the "
            "supported default feature set, not --all-features"
        )
    for command in build_commands:
        if "--locked" not in command.split():
            errors.append(
                f"{name} release builds must pass "
                f"--locked so Cargo.lock is authoritative: {command.strip()!r}"
            )
    errors.extend(validate_release_version_source(text))
    resolver = _workflow_job(text, "inventory-resolution")
    for required in (
        "needs: package-metadata",
        "cargo fetch --locked",
        "python3 scripts/release_artifacts.py inventory-digests",
        "digests: ${{ steps.resolve.outputs.digests }}",
    ):
        if required not in resolver:
            errors.append(f"native-smoke requires independent inventory resolution: {required}")
    archive_smoke_job = _workflow_job(text, "archive-smoke")
    archive_smoke_fragments = (
        "needs: [package-metadata, inventory-resolution, build, build-macos-intel, build-static, build-windows]",
        "FULL_DIGEST: ${{ fromJSON(needs.inventory-resolution.outputs.digests)[matrix.target]['default'] }}",
        "LITE_DIGEST: ${{ fromJSON(needs.inventory-resolution.outputs.digests)[matrix.target]['no-default'] }}",
        '--expected-inventory-digest "$FULL_DIGEST"',
        '--expected-inventory-digest "$LITE_DIGEST"',
        "pattern: archives-${{ matrix.target }}*",
        "bash scripts/install-ci-bubblewrap.sh",
        "kernel.apparmor_restrict_unprivileged_userns=0",
        "python3 scripts/release_artifacts.py smoke \\",
        'js_expectation: "unavailable"',
        "JS_EXPECTATION: ${{ matrix.js_expectation }}",
        '--expect-js "$JS_EXPECTATION"',
        "--expect-js no",
        f"          - os: {INTEL_RUNNER}\n            target: x86_64-apple-darwin",
    )
    missing_archive_smoke = [
        fragment for fragment in archive_smoke_fragments if fragment not in archive_smoke_job
    ]
    if missing_archive_smoke:
        errors.append(
            f"{name} must native-smoke every exact full/lite "
            f"archive before checksums; missing={missing_archive_smoke}"
        )

    vscode_job = _workflow_job(text, "vscode-vsix")
    vscode_fragments = (
        'npm run "package:$VSCODE_TARGET"',
        "npm run typecheck",
        "npm run lint",
        "npm test",
        "npm run sbom",
        'BINARY_NAME="$CANONICAL_BINARY"',
        'BINARY_NAME="${CANONICAL_BINARY}.exe"',
        '-C "editors/vscode/bin/$VSCODE_TARGET" "$BINARY_NAME"',
        f"          - os: {INTEL_RUNNER}\n            rust-target: x86_64-apple-darwin\n            vscode-target: darwin-x64",
        "name: archives-${{ matrix.rust-target }}-full",
    )
    missing_vscode = [
        fragment for fragment in vscode_fragments if fragment not in vscode_job
    ]
    if missing_vscode or "node scripts/package-target.mjs" in vscode_job:
        errors.append(
            f"{name} must extract only the matching executable "
            "and package VSIX candidates through the npm-owned target scripts; "
            f"missing={missing_vscode}"
        )

    checksum_job = _workflow_job(text, "checksums")
    checksum_fragments = (
        "needs: [package-metadata, archive-smoke, corresponding-source]",
        "python3 scripts/release_artifacts.py expected-names \\",
        "python3 scripts/release_artifacts.py validate-set \\",
        "python3 scripts/release_artifacts.py manifest \\",
        "--root private-artifacts",
        "--manifest SHA256SUMS",
    )
    missing_checksum_gate = [
        fragment for fragment in checksum_fragments if fragment not in checksum_job
    ]
    if missing_checksum_gate or "merge-multiple: true" in checksum_job:
        errors.append(
            f"{name} must checksum a complete, duplicate-visible "
            f"private artifact set; missing={missing_checksum_gate}"
        )

    for fragment in FORBIDDEN_BINARY_PATHS:
        if fragment in text:
            errors.append(f"{name} must not reference noncanonical binary path {fragment!r}")
    errors.extend(validate_intel_cross_build(text))
    errors.extend(validate_candidate_structure(text, document))
    errors.extend(validate_release_archive_gates(text))
    errors.extend(validate_release_action_pins(text))
    return errors


def validate_intel_cross_build(text: str) -> list[str]:
    """The Intel binary is cross-compiled; only Git is built, and Intel is smoked, natively."""
    name = CANDIDATE_WORKFLOW
    errors: list[str] = []
    git_job = _workflow_job(text, "macos-git")
    cross_job = _workflow_job(text, "build-macos-intel")
    git_fragments = (
        f"runs-on: {INTEL_RUNNER}",
        "python3 scripts/build-git-runtime.py \\",
        "--target x86_64-apple-darwin",
        'MACOSX_DEPLOYMENT_TARGET: "15.0"',
        "check-macho",
        "--arch x86_64",
        "name: macos-git-x86_64-apple-darwin",
    )
    missing = [fragment for fragment in git_fragments if fragment not in git_job]
    if missing or "cargo " in git_job:
        errors.append(
            f"{name} macos-git must compile only the guarded Git payload natively; missing={missing}"
        )
    cross_fragments = (
        "runs-on: macos-latest",
        "needs: [package-metadata, macos-git]",
        "target: x86_64-apple-darwin",
        "name: macos-git-x86_64-apple-darwin",
        "MINI_AGENT_GIT_RUNTIME_BUNDLE=$relative",
        '"$relative/bundle.manifest" | cut -d\' \' -f1)" = "$GIT_PAYLOAD_MANIFEST_SHA256"',
        "--arch x86_64 --max-min-os 10.12",
        "run: cargo build --locked --release",
    )
    missing = [fragment for fragment in cross_fragments if fragment not in cross_job]
    if (
        missing
        or re.search(rf"^[^#\n]*{INTEL_RUNNER}", cross_job, re.MULTILINE)
        or "--version" in cross_job
        or "smoke_dir" in cross_job
    ):
        errors.append(
            f"{name} build-macos-intel must cross-compile on Apple Silicon against the native "
            "Git payload without executing the binary; "
            f"missing={missing}"
        )
    for job_name in ("build", "build-static", "build-windows"):
        if re.search(rf"^[^#\n]*{INTEL_RUNNER}", _workflow_job(text, job_name), re.MULTILINE):
            errors.append(f"{name} {job_name} must not use the slow {INTEL_RUNNER} runner")
    return errors


def validate_candidate_structure(text: str, document: Any) -> list[str]:
    """Permissions, attestation and assembly of the candidate workflow."""
    name = CANDIDATE_WORKFLOW
    errors: list[str] = []
    jobs = document.get("jobs") if isinstance(document, dict) else None
    if not isinstance(jobs, dict):
        return [f"{name} must define jobs"]
    if document.get("permissions") != {"contents": "read"}:
        errors.append(f"{name} must grant only contents: read by default")
    concurrency = document.get("concurrency")
    if (
        not isinstance(concurrency, dict)
        or "github.sha" not in str(concurrency.get("group"))
        or concurrency.get("cancel-in-progress") is not False
    ):
        errors.append(f"{name} must serialise candidates per commit without cancelling a running one")
    attest = jobs.get("attest-manifest")
    attesting = [
        job_name
        for job_name, job in jobs.items()
        if any(str(step.get("uses", "")).startswith("actions/attest@") for step in job.get("steps", []))
    ]
    if attesting != ["attest-manifest"] or text.count("actions/attest@") != 1:
        errors.append(f"{name} must attest only in the attest-manifest job")
    if not isinstance(attest, dict):
        return errors + [f"{name} must define attest-manifest"]
    condition = str(attest.get("if", ""))
    if (
        "github.event_name == 'workflow_dispatch'" not in condition
        or "github.ref == 'refs/heads/main'" not in condition
        or _job_needs(attest) != ["assemble"]
    ):
        errors.append(
            f"{name} attest-manifest must run only after assemble, for a dispatch from main"
        )
    if attest.get("permissions") != {"contents": "read", "id-token": "write", "attestations": "write"}:
        errors.append(f"{name} attest-manifest permissions must be exactly contents read, id-token and attestations write")
    subjects = [
        step.get("with", {}).get("subject-path")
        for step in attest.get("steps", [])
        if str(step.get("uses", "")).startswith("actions/attest@")
    ]
    if subjects != ["attest-input/candidate-manifest.json"]:
        errors.append(f"{name} must attest only candidate-manifest.json")
    for job_name, job in jobs.items():
        if not isinstance(job, dict):
            errors.append(f"{name} job {job_name} is malformed")
            continue
        if {"environment", "secrets", "uses"}.intersection(job):
            errors.append(f"{name} job {job_name} must stay read-only and private")
        if "permissions" in job and job_name != "attest-manifest":
            errors.append(f"{name} job {job_name} must not set its own permissions")
        for step in job.get("steps", []):
            action = str(step.get("uses", ""))
            inputs = step.get("with", {})
            if action.startswith("actions/download-artifact@") and {
                "run-id", "repository", "github-token"
            }.intersection(inputs):
                errors.append(f"{name} job {job_name} must download same-run artifacts")
            if action.startswith("actions/checkout@") and {"ref", "repository"}.intersection(inputs):
                errors.append(f"{name} job {job_name} must check out the triggering commit")
            if action.startswith("actions/upload-artifact@") and (
                inputs.get("retention-days") != 30 or inputs.get("overwrite") is not True
            ):
                errors.append(
                    f"{name} job {job_name} uploads must overwrite same-run retries and keep 30 days"
                )
        condition = job.get("if")
        if job_name != "attest-manifest" and condition is not None:
            errors.append(f"{name} job {job_name} must run unconditionally after its needs")
    assemble = jobs.get("assemble")
    required_needs = {
        "package-metadata",
        "archive-smoke",
        "corresponding-source",
        "checksums",
        "vscode-vsix",
        "vscode-candidates",
        "windows-msi",
        "windows-installer",
    }
    if not isinstance(assemble, dict) or required_needs - set(_job_needs(assemble)):
        errors.append(f"{name} assemble must need every smoke, VSIX and MSI job")
    else:
        body = _workflow_job(text, "assemble")
        for fragment in (
            "python3 scripts/release_artifacts.py verify-release-set \\",
            "python3 scripts/release_candidate.py manifest \\",
            "name: release-set",
            "name: candidate-manifest",
        ):
            if fragment not in body:
                errors.append(f"{name} assemble must contain {fragment!r}")
        if body.find("verify-release-set") > body.find("release_candidate.py manifest"):
            errors.append(f"{name} assemble must verify the set before describing it")
    return errors


RELEASE_TAG_GATE_JOB = "verify-tag"
RELEASE_TAG_GATE_FRAGMENTS = (
    "fetch-depth: 0",
    "+refs/heads/main:refs/remotes/origin/main",
    'merge-base --is-ancestor "$GITHUB_SHA" origin/main',
    "python3 scripts/check_catalog_age.py --max-days 45",
)
RELEASE_CI_GATE_JOB = "verify-ci"
RELEASE_CI_GATE_NEEDS = ("verify-tag", "promote", "candidate")
RELEASE_CI_GATE_FRAGMENTS = (
    "python3 scripts/verify_release_ci.py",
    "GH_TOKEN: ${{ github.token }}",
)
RELEASE_CI_GATE_PERMISSIONS = {"actions": "read", "checks": "read", "contents": "read"}
RELEASE_PROMOTE_PERMISSIONS = {"actions": "read", "attestations": "read", "contents": "read"}
RELEASE_CANDIDATE_PERMISSIONS = {"attestations": "write", "contents": "read", "id-token": "write"}
RELEASE_PUBLISH_ENVIRONMENT = "release"
RELEASE_PUBLISH_NEEDS = ("verify-tag", "promote", "candidate", "verify-ci")


def _job_needs(job: Any) -> list[str]:
    needs = job.get("needs", []) if isinstance(job, dict) else []
    if isinstance(needs, str):
        return [needs]
    if isinstance(needs, list):
        return [need for need in needs if isinstance(need, str)]
    return []


def validate_release_workflow(text: str) -> list[str]:
    """Validate release.yml: tag trigger, promotion, fallback and publication."""
    errors: list[str] = []
    name = RELEASE_WORKFLOW
    if not re.search(
        r'^on:\n  push:\n    tags:\n      - ["\']v\*["\']$',
        text,
        re.MULTILINE,
    ):
        errors.append(f"{name} must trigger on v* tag pushes")
    if re.search(r"^\s*workflow_dispatch\s*:", text, re.MULTILINE):
        errors.append(f"{name} must not allow manual dispatch")
    for stale in ("cargo build", "cross build", "RUSTFLAGS", "CANONICAL_BINARY"):
        if stale in text:
            errors.append(f"{name} must not build; {stale!r} belongs in release-candidate.yml")

    publish_job = _workflow_job(text, "publish-release")
    release_notes_fragments = (
        "actions/checkout@",
        "scripts/extract-changelog.py",
        '--version "$RELEASE_VERSION"',
        "--output release-notes.md",
        "--notes-file release-notes.md",
    )
    missing_release_notes = [
        fragment for fragment in release_notes_fragments if fragment not in publish_job
    ]
    if missing_release_notes:
        errors.append(
            f"{name} must publish the versioned "
            f"CHANGELOG section; missing={missing_release_notes}"
        )
    publication_fragments = (
        "needs: [verify-tag, promote, candidate, verify-ci]",
        "python3 scripts/release_artifacts.py verify-release-set \\",
        '--tag "$GITHUB_REF_NAME"',
        '--version "$RELEASE_VERSION"',
        "name: release-set",
        "path: private-publish",
        'mapfile -t assets < <(find private-publish -type f | sort)',
        'gh release create "$tag"',
        "release_flags=(--draft --verify-tag)",
        "release_flags+=(--prerelease --latest=false)",
        "--json assets",
        "--jq '.assets[].name' | sort",
        'gh release edit "$tag" --repo "$GITHUB_REPOSITORY" --draft=false',
        'published release $tag already exists; refusing to replace it',
        '"${release_flags[@]}"',
        "artifact-metadata: write",
        "attestations: write",
        "id-token: write",
        "actions/attest@1e69f48acb82d1966a394da916b4c1698aa569d6",
        "subject-path: private-publish/**/*",
        'RELEASE_VERSION: ${{ needs.promote.outputs.promoted == \'true\' && needs.promote.outputs.version || needs.candidate.outputs.version }}',
        '"$GITHUB_REF_NAME" != "v$RELEASE_VERSION"',
    )
    missing_publication_gate = [
        fragment for fragment in publication_fragments if fragment not in publish_job
    ]
    if missing_publication_gate:
        errors.append(
            f"{name} must validate the complete release set "
            f"before atomic publication; missing={missing_publication_gate}"
        )
    publication_order = (
        "python3 scripts/release_artifacts.py verify-release-set \\",
        "actions/attest@1e69f48acb82d1966a394da916b4c1698aa569d6",
        'gh release create "$tag"',
        "--json assets",
        'gh release edit "$tag" --repo "$GITHUB_REPOSITORY" --draft=false',
    )
    publication_positions = [publish_job.find(fragment) for fragment in publication_order]
    if any(position < 0 for position in publication_positions) or publication_positions != sorted(
        publication_positions
    ):
        errors.append(
            f"{name} atomic publication steps must remain ordered: "
            "verify the set, attest, create draft, verify remote assets, publish"
        )
    if 'gh release upload "$tag"' in publish_job:
        errors.append(f"{name} must not append assets to an existing release")
    if "candidate-manifest" in publish_job:
        errors.append(f"{name} must not publish the candidate manifest")
    for fragment in FORBIDDEN_BINARY_PATHS:
        if fragment in text:
            errors.append(f"{name} must not reference noncanonical binary path {fragment!r}")
    errors.extend(validate_release_ci_gate(text))
    errors.extend(validate_release_action_pins(text))
    return errors


def validate_release_ci_gate(text: str) -> list[str]:
    """Limit candidates to main commits and require CI before publication."""

    try:
        document = parse_yaml_document(text)
    except (FileNotFoundError, json.JSONDecodeError, ValueError) as error:
        return [f"release workflow cannot be validated: {error}"]
    jobs = document.get("jobs") if isinstance(document, dict) else None
    if not isinstance(jobs, dict):
        return [f"{RELEASE_WORKFLOW} must define jobs"]

    errors: list[str] = []
    if document.get("permissions") != {"contents": "read"}:
        errors.append("release workflow must grant only contents: read by default")
    tag_gate = jobs.get(RELEASE_TAG_GATE_JOB)
    if not isinstance(tag_gate, dict):
        return errors + ["release workflow must define a verify-tag ancestry job"]
    if next(iter(jobs)) != RELEASE_TAG_GATE_JOB or _job_needs(tag_gate) or "if" in tag_gate:
        errors.append("release workflow verify-tag must be the first, unconditional job")
    missing = [
        fragment
        for fragment in RELEASE_TAG_GATE_FRAGMENTS
        if fragment not in _workflow_job(text, RELEASE_TAG_GATE_JOB)
    ]
    if missing:
        errors.append(f"release workflow verify-tag must check ancestry and catalog; missing={missing}")
    if set(jobs) != {"verify-tag", "promote", "candidate", "verify-ci", "publish-release"}:
        errors.append(
            "release workflow must define exactly verify-tag, promote, candidate, verify-ci and publish-release"
        )

    promote = jobs.get("promote")
    if not isinstance(promote, dict):
        errors.append("release workflow must define a promote job")
    else:
        body = _workflow_job(text, "promote")
        if _job_needs(promote) != ["verify-tag"] or "if" in promote:
            errors.append("release workflow promote must need only verify-tag and run unconditionally")
        if promote.get("permissions") != RELEASE_PROMOTE_PERMISSIONS:
            errors.append(
                f"release workflow promote permissions must be exactly {RELEASE_PROMOTE_PERMISSIONS}"
            )
        for fragment in (
            "python3 scripts/release_candidate.py promote",
            "GH_TOKEN: ${{ github.token }}",
            "if: steps.promote.outputs.verified == 'true'",
            "name: release-set",
            "promoted: ${{ steps.mark.outputs.promoted }}",
            'run: echo "promoted=true" >> "$GITHUB_OUTPUT"',
        ):
            if fragment not in body:
                errors.append(f"release workflow promote must contain {fragment!r}")
        steps = promote.get("steps", [])
        if not steps or steps[-1].get("id") != "mark" or steps[-1].get("if") != "steps.promote.outputs.verified == 'true'":
            errors.append("release workflow promote must mark `promoted` last, only after verification")
        uploads = [i for i, s in enumerate(steps) if str(s.get("uses", "")).startswith("actions/upload-artifact@")]
        promoting = [i for i, s in enumerate(steps) if s.get("id") == "promote"]
        if len(uploads) != 1 or len(promoting) != 1 or uploads[0] < promoting[0]:
            errors.append("release workflow promote must upload the release set only after verification")
        elif steps[uploads[0]].get("if") != "steps.promote.outputs.verified == 'true'":
            errors.append("release workflow promote must upload only a verified release set")

    candidate = jobs.get("candidate")
    if not isinstance(candidate, dict) or candidate.get("uses") != CANDIDATE_LOCAL_REFERENCE:
        errors.append(f"release workflow candidate must call {CANDIDATE_LOCAL_REFERENCE}")
    else:
        if _job_needs(candidate) != ["verify-tag", "promote"] or candidate.get("if") != RELEASE_CANDIDATE_CONDITION:
            errors.append(
                "release workflow candidate must need verify-tag and promote and run only when "
                "nothing was promoted"
            )
        if candidate.get("permissions") != RELEASE_CANDIDATE_PERMISSIONS:
            errors.append(
                f"release workflow candidate permissions must be exactly {RELEASE_CANDIDATE_PERMISSIONS}"
            )
        if {"secrets", "with", "environment"}.intersection(candidate):
            errors.append("release workflow candidate must pass no inputs or secrets")

    gate = jobs.get(RELEASE_CI_GATE_JOB)
    if not isinstance(gate, dict):
        return errors + ["release workflow must define a verify-ci job for the tag's CI run"]
    gate_needs = gate.get("needs")
    if (
        not isinstance(gate_needs, list)
        or len(gate_needs) != len(RELEASE_CI_GATE_NEEDS)
        or any(need not in gate_needs for need in RELEASE_CI_GATE_NEEDS)
        or gate.get("if") != RELEASE_VERIFY_CI_CONDITION
    ):
        errors.append(
            f"release workflow verify-ci must depend exactly on {RELEASE_CI_GATE_NEEDS} "
            "and run only after a promoted candidate or a successful candidate build"
        )
    if gate.get("permissions") != RELEASE_CI_GATE_PERMISSIONS:
        errors.append(
            "release workflow verify-ci permissions must be exactly "
            f"{RELEASE_CI_GATE_PERMISSIONS}"
        )
    if type(gate.get("timeout-minutes")) is not int:
        errors.append("release workflow verify-ci must bound its wait")
    missing = [
        fragment
        for fragment in RELEASE_CI_GATE_FRAGMENTS
        if fragment not in _workflow_job(text, RELEASE_CI_GATE_JOB)
    ]
    if missing:
        errors.append(f"release workflow verify-ci must check the tag's CI; missing={missing}")

    def reaches_gate(job_name: str, seen: frozenset[str]) -> bool:
        if job_name in seen:
            return False
        needs = _job_needs(jobs.get(job_name))
        return RELEASE_TAG_GATE_JOB in needs or any(
            reaches_gate(need, seen | {job_name}) for need in needs
        )

    for job_name, job in jobs.items():
        if job_name not in ("publish-release", "candidate") and (
            not isinstance(job, dict)
            or {"environment", "secrets", "uses"}.intersection(job)
            or (
                "permissions" in job
                and job_name not in (RELEASE_CI_GATE_JOB, "promote")
            )
        ):
            errors.append(f"release workflow job {job_name} must stay read-only and private")
        steps = job.get("steps", []) if isinstance(job, dict) else []
        for step in steps:
            action = str(step.get("uses", ""))
            inputs = step.get("with", {})
            if action.startswith("actions/download-artifact@") and {
                "run-id", "repository", "github-token"
            }.intersection(inputs):
                errors.append(f"release workflow job {job_name} must download same-run artifacts")
            if action.startswith("actions/checkout@") and {"ref", "repository"}.intersection(inputs):
                errors.append(f"release workflow job {job_name} must check out the tagged commit")
            if action.startswith("actions/upload-artifact@") and (
                inputs.get("retention-days") != 30 or inputs.get("overwrite") is not True
            ):
                errors.append(
                    f"release workflow job {job_name} uploads must overwrite same-run retries and keep 30 days"
                )
        if job_name == RELEASE_TAG_GATE_JOB:
            continue
        if not reaches_gate(job_name, frozenset()):
            errors.append(
                f"{RELEASE_WORKFLOW} job {job_name} must depend on verify-tag"
            )

    publish = jobs.get("publish-release")
    if not isinstance(publish, dict):
        errors.append(f"{RELEASE_WORKFLOW} must define publish-release")
        return errors
    if RELEASE_CI_GATE_JOB not in _job_needs(publish):
        errors.append(f"{RELEASE_WORKFLOW} publish-release must directly need verify-ci")
    if set(_job_needs(publish)) != set(RELEASE_PUBLISH_NEEDS):
        errors.append(
            f"{RELEASE_WORKFLOW} publish-release must need exactly {RELEASE_PUBLISH_NEEDS}"
        )
    if publish.get("if") != RELEASE_PUBLISH_CONDITION:
        errors.append(
            f"{RELEASE_WORKFLOW} publish-release must run only after CI and a promoted or "
            "successfully built candidate"
        )
    environment = publish.get("environment")
    if isinstance(environment, dict):
        environment = environment.get("name")
    if environment != RELEASE_PUBLISH_ENVIRONMENT:
        errors.append(
            f"{RELEASE_WORKFLOW} publish-release must run in the "
            f"{RELEASE_PUBLISH_ENVIRONMENT!r} environment"
        )
    return errors


def _workflow_job(text: str, job: str) -> str:
    start = text.find(f"\n  {job}:")
    if start < 0:
        return ""
    end = re.compile(r"\n  [A-Za-z0-9_-]+:").search(text, start + 1)
    return text[start : end.start()] if end else text[start:]


def validate_release_version_source(text: str) -> list[str]:
    """Require one Cargo.toml-derived version shared by every VSIX/SBOM job."""
    errors: list[str] = []
    package_metadata_job = _workflow_job(text, "package-metadata")
    for fragment in (RELEASE_VERSION_OUTPUT, RELEASE_VERSION_EXPORT):
        if fragment not in package_metadata_job:
            errors.append(
                f"{CANDIDATE_WORKFLOW} package-metadata job must export "
                f"the Cargo.toml version; missing {fragment!r}"
            )
    for job in RELEASE_VERSION_CONSUMER_JOBS:
        job_text = _workflow_job(text, job)
        if RELEASE_VERSION_CONSUMER not in job_text:
            errors.append(
                f"{CANDIDATE_WORKFLOW} {job} job must consume "
                f"{RELEASE_VERSION_CONSUMER!r}"
            )
        elif not re.search(
            rf"needs:\s*\[?[^\n]*\bpackage-metadata\b", job_text
        ):
            errors.append(
                f"{CANDIDATE_WORKFLOW} {job} job must list "
                "package-metadata in needs to read its version output"
            )
    for line_number, line in enumerate(text.splitlines(), start=1):
        if HARDCODED_RELEASE_VERSION.search(line):
            errors.append(
                f"{CANDIDATE_WORKFLOW} line {line_number} hard-codes a "
                "release version; use RELEASE_VERSION instead"
            )
    return errors


def validate_release_archive_gates(text: str) -> list[str]:
    """The 34-name set lives in release_artifacts.py; workflows must use it, not copies."""
    errors: list[str] = []
    if EXPECTED_ARCHIVE_ARRAY.search(text):
        errors.append(
            f"{CANDIDATE_WORKFLOW} must not keep its own expected archive list; "
            "use scripts/release_artifacts.py"
        )
    for job, fragment in (
        ("checksums", f"{RELEASE_SET_HELPER} expected-names"),
        ("assemble", f"{RELEASE_SET_HELPER} verify-release-set"),
    ):
        if fragment not in _workflow_job(text, job):
            errors.append(f"{CANDIDATE_WORKFLOW} {job} must derive the release set with {fragment!r}")
    return errors


def validate_cross_images(text: str) -> list[str]:
    """Require reviewed, immutable cross images for static release targets."""
    try:
        document = tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        return [f"Cross.toml is invalid TOML: {error}"]
    targets = document.get("target", {})
    errors: list[str] = []
    for target, image in EXPECTED_CROSS_IMAGES.items():
        target_config = targets.get(target, {})
        observed = target_config.get("image")
        if observed != image:
            errors.append(
                f"Cross.toml must pin {target} to reviewed image {image!r} "
                f"but found {observed!r}"
            )
    return errors


def validate_release_identity(
    *, version: str, ref_type: str, release_tag: str
) -> list[str]:
    """Require a canonical release tag for the Cargo package version."""
    errors: list[str] = []
    if ref_type != "tag":
        errors.append(
            f"release identity requires a tag ref, got {ref_type!r}"
        )
    if not RELEASE_TAG_PATTERN.fullmatch(release_tag):
        errors.append(
            f"release identity requires a valid release tag, got {release_tag!r}"
        )
    expected_tag = f"v{version}"
    if release_tag != expected_tag:
        errors.append(
            f"release tag {release_tag!r} does not match Cargo package version "
            f"{version!r} (expected {expected_tag!r})"
        )
    return errors


def validate_release_action_pins(
    text: str,
    *,
    allowlist: frozenset[str] = RELEASE_ACTION_PIN_ALLOWLIST,
) -> list[str]:
    """Require immutable SHAs and visible versions for release dependencies."""

    try:
        # Reject aliases and unsafe YAML types, then use the AST for exact source locations.
        parse_yaml_document(text)
        parsed_entries, errors = parse_yaml_uses_entries(text)
    except (FileNotFoundError, json.JSONDecodeError, ValueError) as error:
        return [f"release workflow cannot be validated: {error}"]

    canonical_entries: dict[int, str] = {}
    for line_number, line in enumerate(text.splitlines(), start=1):
        key_match = re.match(
            r"^\s*(?:-\s+)?(?:uses|['\"]uses['\"])\s*:\s*(.*?)\s*$", line
        )
        if key_match is None:
            continue

        entry_match = USES_ENTRY.fullmatch(key_match.group(1))
        if entry_match is None:
            errors.append(
                f"release workflow line {line_number} has malformed uses entry"
            )
            continue

        reference = entry_match.group("reference")
        version = entry_match.group("version")
        canonical_entries[line_number] = reference
        if reference in allowlist:
            continue

        action, separator, revision = reference.rpartition("@")
        if not separator:
            errors.append(
                f"release workflow line {line_number} has malformed action reference "
                f"{reference!r}"
            )
            continue
        if action in allowlist:
            continue
        revision_is_sha = FULL_COMMIT_SHA.fullmatch(revision) is not None
        if not revision_is_sha:
            errors.append(
                f"release workflow line {line_number} must pin {action!r} to a full "
                "40-character lowercase commit SHA"
            )
        version_is_valid = (
            version is not None and VERSION_COMMENT.fullmatch(version) is not None
        )
        if not version_is_valid:
            errors.append(
                f"release workflow line {line_number} must give {action!r} a version "
                "comment such as '# v4.6.2'"
            )
        if revision_is_sha and version_is_valid:
            approved = APPROVED_RELEASE_ACTIONS.get((action, version))
            if approved is None:
                errors.append(
                    f"release workflow line {line_number} uses unapproved action/version "
                    f"pair {action}@{version}"
                )
            elif revision != approved:
                errors.append(
                    f"release workflow line {line_number} SHA for {action}@{version} "
                    "does not match the reviewed approval map"
                )

    parsed_lines: set[int] = set()
    for entry in parsed_entries:
        if (
            not isinstance(entry, dict)
            or not isinstance(entry.get("reference"), str)
            or type(entry.get("line")) is not int
        ):
            errors.append("release workflow parser returned invalid uses source metadata")
            continue
        reference = entry["reference"]
        line_number = entry["line"]
        parsed_lines.add(line_number)
        if canonical_entries.get(line_number) != reference:
            errors.append(
                f"release workflow line {line_number} uses {reference!r} without a "
                "canonical block-style source line and version comment"
            )
    for line_number, reference in canonical_entries.items():
        if line_number not in parsed_lines:
            errors.append(
                f"release workflow line {line_number} text for {reference!r} is not an "
                "executable YAML uses node"
            )
    return errors


def validate_github_actions_updates(text: str) -> list[str]:
    """Keep Dependabot able to move action SHAs and version comments together."""

    try:
        document = parse_yaml_document(text)
    except (FileNotFoundError, json.JSONDecodeError, ValueError) as error:
        return [f".github/dependabot.yml cannot be validated: {error}"]
    if not isinstance(document, dict) or not isinstance(document.get("updates"), list):
        return [".github/dependabot.yml must contain an updates list"]

    for entry in document["updates"]:
        if not isinstance(entry, dict) or entry.get("package-ecosystem") != "github-actions":
            continue
        schedule = entry.get("schedule")
        limit = entry.get("open-pull-requests-limit", 5)
        ignores = entry.get("ignore", [])
        approved_actions = {action for action, _version in APPROVED_RELEASE_ACTIONS}
        ignored_actions: set[str] = set()
        if isinstance(ignores, list):
            for rule in ignores:
                if not isinstance(rule, dict):
                    continue
                pattern = rule.get("dependency-name")
                if isinstance(pattern, str):
                    ignored_actions.update(
                        action
                        for action in approved_actions
                        if fnmatchcase(action, pattern)
                    )
        ignores_all = approved_actions <= ignored_actions
        if (
            entry.get("directory") == "/"
            and isinstance(schedule, dict)
            and schedule.get("interval") in {"daily", "weekly", "monthly"}
            and type(limit) is int
            and limit > 0
            and not ignores_all
        ):
            return []
    return [
        ".github/dependabot.yml must schedule nonzero, non-ignored github-actions "
        "updates at repository directory /"
    ]


MODEL_CATALOG_GENERATOR = "scripts/gen-models-catalog.sh"
CI_DISPATCH_COMMAND = "gh workflow run ci.yml"


def validate_update_models_workflow(text: str) -> list[str]:
    """Keep the model-catalog refresh least-privileged and covered by CI.

    The generator processes remote JSON, so it must run without write
    permissions or persisted checkout credentials, and the PR opened with the
    default GITHUB_TOKEN must get a dispatched CI run because `pull_request`
    workflows do not trigger for it.
    """

    label = ".github/workflows/update-models.yml"
    try:
        document = parse_yaml_document(text)
    except (FileNotFoundError, json.JSONDecodeError, ValueError) as error:
        return [f"{label} cannot be validated: {error}"]
    if not isinstance(document, dict) or not isinstance(document.get("jobs"), dict):
        return [f"{label} must define jobs"]

    errors: list[str] = []
    if document.get("permissions") not in ({}, None):
        errors.append(f"{label} must scope permissions to jobs, not the workflow")
    dispatches_ci = False
    for name, job in document["jobs"].items():
        if not isinstance(job, dict):
            errors.append(f"{label} job {name!r} is malformed")
            continue
        permissions = job.get("permissions")
        if not isinstance(permissions, dict):
            errors.append(f"{label} job {name!r} must declare its own permissions")
            permissions = {}
        steps = job.get("steps") if isinstance(job.get("steps"), list) else []
        runs_generator = False
        for step in steps:
            if not isinstance(step, dict):
                continue
            uses = step.get("uses")
            if isinstance(uses, str) and uses.startswith("actions/checkout@"):
                options = step.get("with") if isinstance(step.get("with"), dict) else {}
                if options.get("persist-credentials") is not False:
                    errors.append(
                        f"{label} job {name!r} checkout must set persist-credentials: false"
                    )
            run = step.get("run")
            if isinstance(run, str):
                runs_generator = runs_generator or MODEL_CATALOG_GENERATOR in run
                dispatches_ci = dispatches_ci or CI_DISPATCH_COMMAND in run
        if runs_generator and any(value == "write" for value in permissions.values()):
            errors.append(
                f"{label} job {name!r} runs {MODEL_CATALOG_GENERATOR} and must not "
                "hold write permissions"
            )
    if not dispatches_ci:
        errors.append(
            f"{label} must dispatch CI for its pull request ({CI_DISPATCH_COMMAND})"
        )
    return errors


VSCODE_EXTENSION_DIRECTORY = "/editors/vscode"


def validate_npm_updates(text: str) -> list[str]:
    """Keep Dependabot watching the VS Code extension's npm dependencies."""

    try:
        document = parse_yaml_document(text)
    except (FileNotFoundError, json.JSONDecodeError, ValueError) as error:
        return [f".github/dependabot.yml cannot be validated: {error}"]
    if not isinstance(document, dict) or not isinstance(document.get("updates"), list):
        return [".github/dependabot.yml must contain an updates list"]

    for entry in document["updates"]:
        if not isinstance(entry, dict) or entry.get("package-ecosystem") != "npm":
            continue
        schedule = entry.get("schedule")
        limit = entry.get("open-pull-requests-limit", 5)
        ignores = entry.get("ignore", [])
        ignores_all = isinstance(ignores, list) and any(
            isinstance(rule, dict)
            and rule.get("dependency-name") == "*"
            and "versions" not in rule
            and "update-types" not in rule
            for rule in ignores
        )
        if (
            entry.get("directory") == VSCODE_EXTENSION_DIRECTORY
            and isinstance(schedule, dict)
            and schedule.get("interval") in {"daily", "weekly", "monthly"}
            and type(limit) is int
            and limit > 0
            and not ignores_all
        ):
            return []
    return [
        ".github/dependabot.yml must schedule nonzero, non-ignored npm updates "
        f"for {VSCODE_EXTENSION_DIRECTORY}"
    ]


def validate_file_fragments(root: Path, binary: str) -> list[str]:
    required: dict[str, tuple[str, ...]] = {
        "Cargo.toml": (
            f'name = "{binary}"',
            f'repository = "{CANONICAL_REPOSITORY_URL}"',
            f'homepage = "{CANONICAL_REPOSITORY_URL}"',
            "[target.'cfg(target_env = \"musl\")'.dependencies]",
            'openssl = { version = "0.10", features = ["vendored"] }',
        ),
        "src/cli.rs": (f'#[command(name = "{binary}"',),
        "install.sh": (
            f'BINARY_NAME="{binary}"',
            f'REPO="{CANONICAL_REPOSITORY}"',
            'if [[ ! -f "${TMPDIR}/${BINARY_NAME}" ]]',
            'TARGET="${INSTALL_DIR}/${BINARY_NAME}"',
            'cp "${TMPDIR}/${BINARY_NAME}" "$STAGED"',
            'mv -f "$STAGED" "$TARGET"',
            'REQUIRED_DOCUMENTS=("LICENSE" "NOTICE" "SOURCE.md" "THIRD_PARTY_LICENSES")',
            'FIRST_INVENTORY_RELEASE="1.9.5"',
            "this release predates the bundled third-party licence inventory",
            "required third-party licence inventory",
            'cp "${TMPDIR}/${document}" "${DOC_DIR}/${document}"',
            'cp "${TMPDIR}/${document}" "${DOC_DIR}/${document}"',
            'if gh attestation verify "$ARCHIVE_PATH" --repo "$REPO" "${ATTESTATION_PIN[@]}" >"$log" 2>&1; then',
            'MINI_AGENT_SKIP_ATTESTATION',
        ),
        "NOTICE": (
            "997b825a69d67022b169f36825632bdbcee296a0",
            "2026-07-27",
            "modified version of ZeroStack",
            "AJV 8.12.0",
            "The MIT License (MIT)",
            "THIRD_PARTY_LICENSES",
            "QuickJS (https://github.com/quickjs-ng/quickjs)",
            "Copyright (c) 2017-2026 Fabrice Bellard",
            "Copyright (c) 2017-2024 Charlie Gordon",
            "rquickjs 0.15.0 (https://github.com/DelSkayn/rquickjs)",
            "Copyright (c) 2020 Mees Delzenne",
        ),
        "editors/vscode/THIRD_PARTY_LICENSES.md": (
            "ajv` 8.12.0, MIT",
            "## MIT License (AJV)",
            "It is not the complete notice for that\nexecutable",
            "`bin/<target>/THIRD_PARTY_LICENSES`",
            "QuickJS (the quickjs-ng engine vendored by the `rquickjs-sys` 0.15.0 crate)",
        ),
        "editors/vscode/scripts/verify-vsix.mjs": (
            "`extension/bin/${target}/THIRD_PARTY_LICENSES`",
        ),
        "scripts/third_party_licenses.py": (
            '"cargo", "metadata", "--locked", "--offline", "--format-version", "1"',
            'command += ["--filter-platform", target]',
            "has no canonical text for",
            "omits {len(missing)} resolved package(s)",
        ),
        "scripts/release_artifacts.py": (
            'REQUIRED_DOCUMENTS = ("LICENSE", "NOTICE", "SOURCE.md", "THIRD_PARTY_LICENSES")',
            "verify_third_party_inventory(",
        ),
        ".github/workflows/release-candidate.yml": (
            "python3 scripts/third_party_licenses.py generate",
            "--output target/third-party/THIRD_PARTY_LICENSES",
            '--third-party-licenses "target/third-party/THIRD_PARTY_LICENSES"',
            "--inventory-features default",
            "--inventory-features no-default",
            '"$BINARY_NAME" THIRD_PARTY_LICENSES',
            "-p:ThirdPartyLicensesPath=$thirdPartyLicenses",
        ),
        "SOURCE.md": (
            "mini-agent-v<VERSION>-source.tar.gz",
            "vendored",
            "for as long as it distributes",
        ),
        "scripts/package-release-binary.py": (
            'REQUIRED_DOCUMENTS = ("LICENSE", "NOTICE", "SOURCE.md", "THIRD_PARTY_LICENSES")',
            "--third-party-licenses",
            "THIRD_PARTY_LICENSES is not a generated inventory",
            "3972dc9744f6499f0f9b2dbf76696f2ae7ad8af9b23dde66d6af86c9dfb36986",
            "LICENSE is not the canonical GPL-3.0-only text",
            "release archive payload mismatch",
        ),
        "scripts/package-corresponding-source.sh": (
            'SOURCE_ROOT="${BINARY_NAME}-${RELEASE_TAG}-source"',
            'TAG_COMMIT=$(git rev-parse --verify "refs/tags/${RELEASE_TAG}^{commit}"',
            'if [[ "$SOURCE_COMMIT" != "$TAG_COMMIT" ]]; then',
            'elif [[ "$ALLOW_UNTAGGED_LABEL" != true ]]; then',
            '--allow-untagged-label is restricted to labels ending in -ci',
            '--compliance-docs requires a directory',
            'CANONICAL_GPL3_LICENSE_SHA256="3972dc9744f6499f0f9b2dbf76696f2ae7ad8af9b23dde66d6af86c9dfb36986"',
            "LICENSE is not the canonical GPL-3.0-only text",
            "cargo vendor --locked --versioned-dirs vendor > .cargo/config.toml",
            "cargo metadata --locked --offline --format-version 1 > /dev/null",
            'for required in LICENSE NOTICE SOURCE.md Cargo.toml Cargo.lock rust-toolchain.toml Cross.toml .cargo/config.toml; do',
            'tar tzf "$STAGING_DIR/$ARCHIVE_NAME" > "$ARCHIVE_LISTING"',
            'grep -Eq -- "^$ESCAPED_SOURCE_ROOT/vendor/',
            'python3 "$SCRIPT_DIR/corresponding_source.py" vendor-npm',
            '"$NPM_BIN" ci --offline --ignore-scripts --no-audit --no-fund',
            "npm is required to vendor the VS Code extension's locked npm sources",
            'python3 "$SCRIPT_DIR/corresponding_source.py" tar',
        ),
        "scripts/smoke-package-compliance.py": (
            'CHANNELS = ("aur", "conda-bin", "conda-source", "homebrew")',
            "3972dc9744f6499f0f9b2dbf76696f2ae7ad8af9b23dde66d6af86c9dfb36986",
            "LICENSE is not the canonical GPL-3.0-only text",
            'run(["ruby", "--disable-gems", "-e", HOMEBREW_HARNESS]',
            'source "$RECIPE"; package',
            '"info/licenses/LICENSE": payload / "LICENSE"',
            'INVENTORY = "THIRD_PARTY_LICENSES"',
            '"usr/share/licenses/zerostack-bin/THIRD_PARTY_LICENSES", payload / INVENTORY',
            'assert_inventory(stage, f"share/zerostack/{INVENTORY}", payload / INVENTORY)',
            'for variant, with_inventory in (("with-inventory", True), ("without-inventory", False)):',
        ),
        "packaging/homebrew/zerostack.rb": (
            f'homepage "{CANONICAL_REPOSITORY_URL}"',
            f"{binary}-x86_64-apple-darwin.tar.gz",
            f"{binary}-aarch64-apple-darwin.tar.gz",
            f"{binary}-x86_64-unknown-linux-musl.tar.gz",
            f"{binary}-aarch64-unknown-linux-musl.tar.gz",
            f'bin.install "{binary}"',
            f'shell_output("#{{bin}}/{binary} --version")',
        ),
        "packaging/aur/PKGBUILD": (
            f'url="{CANONICAL_REPOSITORY_URL}"',
            f"{binary}-x86_64-unknown-linux-musl.tar.gz",
            f"{binary}-aarch64-unknown-linux-musl.tar.gz",
            f"provides=('{binary}')",
            f'"${{pkgdir}}/usr/bin/{binary}"',
        ),
        "packaging/aur/.SRCINFO": (
            f"url = {CANONICAL_REPOSITORY_URL}",
            f"provides = {binary}",
            f"/{binary}-x86_64-unknown-linux-musl.tar.gz",
            f"/{binary}-aarch64-unknown-linux-musl.tar.gz",
        ),
        "packaging/conda/zerostack-bin/build.sh": (
            f'"${{SRC_DIR}}/{binary}"',
            f'"${{PREFIX}}/bin/{binary}"',
        ),
        "packaging/conda/zerostack-bin/meta.yaml": (
            f"home: {CANONICAL_REPOSITORY_URL}",
            f"{binary}-x86_64-unknown-linux-musl.tar.gz",
            f"{binary}-aarch64-unknown-linux-musl.tar.gz",
            f"- {binary} --help",
            f"- {binary} --version",
        ),
        "packaging/conda/zerostack/meta.yaml": (
            f"repository: {CANONICAL_REPOSITORY_URL}",
            f"- {binary} --help",
            f"- {binary} --version",
            "- test -f ${PREFIX}/THIRDPARTY.yml",
        ),
        "packaging/conda/zerostack/build.sh": (
            'install -Dm644 THIRDPARTY.yml "${PREFIX}/THIRDPARTY.yml"',
            'cargo auditable install --locked --no-track --bins --root "${PREFIX}" --path .',
        ),
        "justfile": (
            "bash scripts/update-release-checksums.sh all",
            "bash scripts/smoke-canonical-installer.sh",
            "python3 scripts/check-package-metadata.py --require-release-digests",
            '--release-tag "v${VERSION}"',
            '--release-tag "v${NEW_VERSION}"',
            "--require-clean",
            "cargo test --locked",
            "cargo metadata --format-version 1 --no-deps >/dev/null",
            "cargo install --path . --debug",
        ),
        "build.rs": (
            "build_inputs::collect(&root)",
            "build_inputs::hash(&mut digest, &root, &inputs)",
        ),
        "build_inputs.rs": (
            'name == "__pycache__"',
            'extension == "pyc" || extension == "pyo"',
            'PATH_DEPENDENCIES: &[&str] = &[',
            '"patched-deps/rig-core"',
            '"patched-deps/google-cloud-auth"',
            '"patched-deps/crossterm"',
            'for dependency in PATH_DEPENDENCIES',
            'files.push(dependency.join("Cargo.toml"))',
            'dependency.join("build.rs")',
            'collect_directory(&dependency.join("src"), &mut files, true)',
            '"docs/agent"',
            '"docs/vscode-acp-setup.md"',
            '"assets/learned-skills"',
        ),
        "scripts/update-release-checksums.sh": (
            CANONICAL_REPOSITORY_URL,
            "curl -fsSL",
            f"{binary}-x86_64-apple-darwin.tar.gz",
            f"{binary}-aarch64-apple-darwin.tar.gz",
            f"{binary}-x86_64-unknown-linux-musl.tar.gz",
            f"{binary}-aarch64-unknown-linux-musl.tar.gz",
            'download SHA256SUMS "${RELEASE_BASE}/SHA256SUMS"',
            'expected="$(manifest_digest "$name")" || exit 1',
            '&& ! gh attestation verify "$path" --repo "$REPO" >&2; then',
        ),
        "README.md": (
            f"The Cargo package, installed CLI, and every binary release archive use the executable name\n`{binary}`.",
            "The default build enables `loop`, `goal`, `git-worktree`, `mcp`, `acp`, `subagents`, `archmd`,\n`status-signals`, `multithread`, `export`, `js`, `sandbox`, `memory`, `agent-skills`, `lsp`, `hooks`, `multimodal`, `bedrock`, `vertex`, and `advisor`.",
            f"https://raw.githubusercontent.com/{CANONICAL_REPOSITORY}/main/install.sh | bash -s -- --release X.Y.Z",
            f"gh attestation verify mini-agent-<arch>-<os>.tar.gz --repo {CANONICAL_REPOSITORY}",
        ),
        "docs/agent/PUBLISHING_RELEASES.md": (
            f"Cargo and every package channel install the public executable as `{binary}`.",
            "The release workflow accepts only pushed `v*` tags.",
            f"`{CANONICAL_REPOSITORY}`",
            "`.zerostack`",
            "`ZEROSTACK_*`",
            "Supported package channels are source/Cargo, AUR, Conda, and Homebrew",
            "Nix packaging is intentionally unsupported",
            "pinned inputs, Linux and macOS CI",
            "default-feature parity",
            "exact store output",
        ),
        "docs/agent/GET_STARTED.md": (
            f"https://raw.githubusercontent.com/{CANONICAL_REPOSITORY}/main/install.sh",
            f"https://github.com/{CANONICAL_REPOSITORY}",
            "`-c`, `--continue`",
        ),
        "docs/agent/SKILLS.md": (
            "--compact-learned-skill-events",
            "--learned-skill-feedback-kind",
            "--learned-skill-feedback-invocation",
            "--purge-learned-skill",
        ),
        "docs/specs/00-index.md": (
            "## Delivered amendments (2026-09-05)",
            "`evidence_state: pending_external_runs`",
        ),
        "docs/specs/platform-paths.md": (
            "**Delivery status**: delivered",
            "The implemented feature rows are default, `mcp`, `js`, `skills`, and `mcp,js,skills`",
        ),
        "SPEC.md": (
            "strict async global script with top-level `await`",
            "`propose_skill` and starts the proposal/admission workers",
        ),
        "scripts/smoke-canonical-installer.sh": (
            'bash "${ROOT_DIR}/install.sh" --release "$VERSION" --dir "${INSTALL_ROOT}/bin"',
            '"${INSTALL_ROOT}/bin/mini-agent" --version',
            'EXPECTED_OUTPUT="mini-agent ${VERSION}"',
            'for document in LICENSE NOTICE SOURCE.md; do',
            '"${INSTALL_ROOT}/share/doc/mini-agent/${document}"',
            '"${INSTALL_ROOT}/share/doc/mini-agent/THIRD_PARTY_LICENSES"',
            'eval "$(sed -n \'/^version_predates()/,/^}/p\' "${ROOT_DIR}/install.sh")"',
            'git -C "$ROOT_DIR" show "${RELEASE_TAG}:${document}"',
        ),
        ".github/workflows/pages.yml": ("https://sebahrens.github.io/mini-agent",),
        ".github/workflows/ci.yml": (
            "package-compliance-smoke:",
            "python3 scripts/smoke-package-compliance.py ${{ matrix.channels }}",
            "--channel aur --channel conda-bin --channel conda-source",
            "--channel homebrew",
            "bash scripts/test-install-checksums.sh",
            "npm run package:linux-x64",
            "npm run sbom",
            "Install packaged-runtime containment dependency",
            "bash scripts/install-ci-bubblewrap.sh",
            "kernel.apparmor_restrict_unprivileged_userns=0",
        ),
        "src/product.rs": (
            f'pub const PUBLIC_NAME: &str = "{binary}";',
            f'pub const REPOSITORY_SLUG: &str = "{CANONICAL_REPOSITORY}";',
            f'pub const REPOSITORY_URL: &str = "{CANONICAL_REPOSITORY_URL}";',
            'pub const LEGACY_APP_COMPONENT: &str = "zerostack";',
            'pub const PROJECT_DIRECTORY: &str = ".mini-agent";',
            'pub const LEGACY_ENV_PREFIX: &str = "ZEROSTACK_";',
        ),
        "src/provider.rs": (
            ".with_app_identity(crate::product::PUBLIC_NAME, crate::product::REPOSITORY_URL)",
        ),
        "src/extras/acp/mod.rs": (
            ".agent_info(Implementation::new(",
            "crate::product::PUBLIC_NAME",
        ),
        "src/extras/lsp/client.rs": ('"name": crate::product::PUBLIC_NAME',),
        "src/extras/mcp/oauth.rs": (
            "const CLIENT_NAME: &str = crate::product::PUBLIC_NAME;",
            '"<html><body><h3>{}: authorization complete.',
        ),
        "src/extras/export.rs": (
            ".header(reqwest::header::USER_AGENT, crate::product::PUBLIC_NAME)",
        ),
        "src/ui/events.rs": (
            'format!("  Website: {}", crate::product::WEBSITE_URL)',
            "crate::product::PUBLIC_NAME",
        ),
        "src/setup/mod.rs": ("crate::product::PUBLIC_NAME.to_uppercase()",),
        "src/docs.rs": ("crate::product::PUBLIC_NAME",),
    }
    errors: list[str] = []
    for relative_path, fragments in required.items():
        path = root / relative_path
        if not path.is_file():
            errors.append(f"required package metadata file is missing: {relative_path}")
            continue
        text = path.read_text(encoding="utf-8")
        for fragment in fragments:
            if fragment not in text:
                errors.append(f"{relative_path} is missing required text {fragment!r}")

    forbidden_asset = "zerostack-"
    for relative_path in (
        "packaging/homebrew/zerostack.rb",
        "packaging/aur/PKGBUILD",
        "packaging/conda/zerostack-bin/meta.yaml",
        "justfile",
    ):
        text = (root / relative_path).read_text(encoding="utf-8")
        for architecture in ("x86_64", "aarch64"):
            fragment = f"{forbidden_asset}{architecture}"
            if fragment in text:
                errors.append(
                    f"{relative_path} references noncanonical asset {fragment!r}"
                )
    conda_source = (root / "packaging/conda/zerostack/build.sh").read_text(
        encoding="utf-8"
    )
    if "--all-features" in conda_source:
        errors.append(
            "packaging/conda/zerostack/build.sh must use the supported default "
            "feature set, not --all-features"
        )
    justfile = (root / "justfile").read_text(encoding="utf-8")
    if "cargo build" in justfile:
        errors.append("justfile must use the repository's cargo install build command")
    return errors


def validate_local_markdown_links(root: Path) -> list[str]:
    """Require repository-local Markdown link targets to exist."""

    paths = sorted(
        {
            *root.glob("*.md"),
            *root.glob("docs/**/*.md"),
            *root.glob("packaging/**/*.md"),
            *root.glob("editors/**/*.md"),
            *root.glob("data/**/*.md"),
        }
    )
    errors: list[str] = []
    for path in paths:
        if "node_modules" in path.parts or not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        for match in MARKDOWN_LINK.finditer(text):
            target = match.group("target").strip("<>")
            if (
                target.startswith("#")
                or target.startswith("/")
                or re.match(r"^[A-Za-z][A-Za-z0-9+.-]*:", target)
            ):
                continue
            relative = unquote(target.split("#", 1)[0])
            if not relative:
                continue
            resolved = path.parent.joinpath(relative)
            if not resolved.exists():
                line = text.count("\n", 0, match.start()) + 1
                errors.append(
                    f"{path.relative_to(root)}:{line} links to missing local target {relative!r}"
                )
    return errors


PRIVATE_VULNERABILITY_REPORT_URL = (
    f"{CANONICAL_REPOSITORY_URL}/security/advisories/new"
)


def _markdown_link_targets(text: str) -> set[str]:
    return {
        unquote(match.group("target").strip("<>").split("#", 1)[0])
        for match in MARKDOWN_LINK.finditer(text)
    }


def validate_security_policy(root: Path) -> list[str]:
    """Require a private disclosure policy that README and issue routing point to."""

    errors: list[str] = []
    security = root / "SECURITY.md"
    if not security.is_file():
        errors.append(
            "SECURITY.md is missing; publish a private vulnerability disclosure policy"
        )
    elif PRIVATE_VULNERABILITY_REPORT_URL not in security.read_text(encoding="utf-8"):
        errors.append(
            "SECURITY.md must name GitHub private vulnerability reporting "
            f"({PRIVATE_VULNERABILITY_REPORT_URL}) as the reporting channel"
        )

    readme = root / "README.md"
    if not readme.is_file():
        errors.append("README.md is missing")
    elif not {"SECURITY.md", "./SECURITY.md"} & _markdown_link_targets(
        readme.read_text(encoding="utf-8")
    ):
        errors.append("README.md must link to SECURITY.md")

    issue_config = root / ".github/ISSUE_TEMPLATE/config.yml"
    if not issue_config.is_file():
        errors.append(
            ".github/ISSUE_TEMPLATE/config.yml is missing; "
            "route security reports away from public issues"
        )
    else:
        try:
            config = parse_yaml_document(issue_config.read_text(encoding="utf-8"))
        except ValueError as error:
            return [*errors, f".github/ISSUE_TEMPLATE/config.yml: {error}"]
        links = config.get("contact_links") if isinstance(config, dict) else None
        urls = {
            link.get("url")
            for link in (links if isinstance(links, list) else [])
            if isinstance(link, dict)
        }
        if PRIVATE_VULNERABILITY_REPORT_URL not in urls:
            errors.append(
                ".github/ISSUE_TEMPLATE/config.yml must have a contact link to "
                f"{PRIVATE_VULNERABILITY_REPORT_URL}"
            )
    return errors


def validate_distribution_notice_installs(root: Path) -> list[str]:
    """Require every maintained package recipe to install compliance documents."""

    errors: list[str] = []
    for relative, fragments in DISTRIBUTION_NOTICE_FRAGMENTS.items():
        path = root / relative
        if not path.is_file():
            errors.append(f"{relative} is missing")
            continue
        text = path.read_text(encoding="utf-8")
        for fragment in fragments:
            if fragment not in text:
                errors.append(
                    f"{relative} must install the release compliance payload; "
                    f"missing {fragment!r}"
                )
    return errors


def validate_aur_srcinfo_checksums(root: Path) -> list[str]:
    """Keep generated AUR metadata aligned with the checked-in PKGBUILD."""

    pkgbuild_path = root / "packaging/aur/PKGBUILD"
    srcinfo_path = root / "packaging/aur/.SRCINFO"
    if not pkgbuild_path.is_file() or not srcinfo_path.is_file():
        return ["AUR PKGBUILD and .SRCINFO are both required"]

    pkgbuild = pkgbuild_path.read_text(encoding="utf-8")
    srcinfo = srcinfo_path.read_text(encoding="utf-8")
    errors: list[str] = []
    for architecture in ("x86_64", "aarch64"):
        array = re.search(
            rf"^sha256sums_{architecture}=\(([^)]*)\)$", pkgbuild, re.MULTILINE
        )
        pkgbuild_hashes = re.findall(r"'([0-9a-f]{64})'", array.group(1)) if array else []
        srcinfo_hashes = re.findall(
            rf"^\s*sha256sums_{architecture} = ([0-9a-f]{{64}})$",
            srcinfo,
            re.MULTILINE,
        )
        if pkgbuild_hashes != srcinfo_hashes:
            errors.append(
                f"packaging/aur/.SRCINFO {architecture} checksums must match PKGBUILD"
            )

    pkgrel = re.search(r"^pkgrel=([0-9]+)$", pkgbuild, re.MULTILINE)
    srcinfo_pkgrel = re.search(r"^\s*pkgrel = ([0-9]+)$", srcinfo, re.MULTILINE)
    if not pkgrel or not srcinfo_pkgrel or pkgrel.group(1) != srcinfo_pkgrel.group(1):
        errors.append("packaging/aur/.SRCINFO pkgrel must match PKGBUILD")
    return errors


AUR_BUBBLEWRAP_OPTDEPEND = "bubblewrap: default sandbox and JS runtime"


def validate_linux_sandbox_prerequisites(root: Path) -> list[str]:
    """Advertise bubblewrap, the default Linux sandbox and JS worker backend.

    The binary still installs and runs without it (degraded or fail-closed), so
    it is an optional dependency rather than a hard one.
    """

    pkgbuild_path = root / "packaging/aur/PKGBUILD"
    srcinfo_path = root / "packaging/aur/.SRCINFO"
    if not pkgbuild_path.is_file() or not srcinfo_path.is_file():
        return ["AUR PKGBUILD and .SRCINFO are both required"]

    pkgbuild = pkgbuild_path.read_text(encoding="utf-8")
    srcinfo = srcinfo_path.read_text(encoding="utf-8")
    errors: list[str] = []
    optdepends = re.search(r"^optdepends=\(([^)]*)\)$", pkgbuild, re.MULTILINE)
    entries = re.findall(r"'([^']*)'", optdepends.group(1)) if optdepends else []
    if AUR_BUBBLEWRAP_OPTDEPEND not in entries:
        errors.append(
            "packaging/aur/PKGBUILD must declare "
            f"optdepends=('{AUR_BUBBLEWRAP_OPTDEPEND}')"
        )
    srcinfo_entries = re.findall(r"^\s*optdepends = (.+)$", srcinfo, re.MULTILINE)
    if entries != srcinfo_entries:
        errors.append("packaging/aur/.SRCINFO optdepends must match PKGBUILD")
    if re.search(r"^depends=\([^)]*bubblewrap", pkgbuild, re.MULTILINE):
        errors.append(
            "packaging/aur/PKGBUILD must keep bubblewrap optional (optdepends), "
            "not a hard depends"
        )
    return errors


END_USER_INSTALL_DOCUMENTS = ("README.md", "docs/agent/GET_STARTED.md")
GIT_INSTALL_TAG = re.compile(r"--tag[ =]v[0-9]")


def source_install_errors(relative_path: str, text: str) -> list[str]:
    """Reject unpinned Git installs anywhere and debug installs in end-user docs.

    A `cargo install --git` without `--locked` resolves fresh dependency
    versions, and without `--tag vX.Y.Z` it builds whatever the default branch
    holds. The `--debug` build is the contributor convention (CONTRIBUTING.md),
    not what users should install.
    """
    errors: list[str] = []
    for number, line in enumerate(text.splitlines(), start=1):
        if "cargo install" not in line:
            continue
        if "--git" in line and (
            "--locked" not in line or not GIT_INSTALL_TAG.search(line)
        ):
            errors.append(
                f"{relative_path}:{number}: `cargo install --git` must pin "
                "`--locked --tag vX.Y.Z`"
            )
        if relative_path in END_USER_INSTALL_DOCUMENTS and "--debug" in line:
            errors.append(
                f"{relative_path}:{number}: end-user install commands must not use "
                "`--debug`; keep the contributor build in CONTRIBUTING.md"
            )
    return errors


def validate_source_install_commands(
    root: Path, relative_paths: list[str] | None = None
) -> list[str]:
    paths = indexed_files(root) if relative_paths is None else relative_paths
    errors: list[str] = []
    for relative_path in paths:
        if not relative_path.endswith(".md"):
            continue
        path = root / relative_path
        if not path.is_file():
            continue
        errors.extend(
            source_install_errors(relative_path, path.read_text(encoding="utf-8"))
        )
    return errors


def indexed_files(root: Path) -> list[str]:
    """Return only files in Git's release index, excluding developer-local files."""
    result = subprocess.run(
        ["git", "ls-files", "-z", "--cached"],
        cwd=root,
        check=True,
        capture_output=True,
    )
    return [entry.decode("utf-8") for entry in result.stdout.split(b"\0") if entry]


def validate_stale_coordinates(
    root: Path, relative_paths: list[str] | None = None
) -> list[str]:
    """Reject old active repository coordinates outside historical specs."""
    paths = indexed_files(root) if relative_paths is None else relative_paths
    errors: list[str] = []
    for relative_path in paths:
        if relative_path.startswith(HISTORICAL_COORDINATE_ALLOWLIST):
            continue
        if relative_path in UPSTREAM_PROVENANCE_FILES:
            continue
        path = root / relative_path
        if not path.is_file():
            continue
        try:
            text = path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        folded_text = text.casefold()
        for coordinate in LEGACY_COORDINATES:
            if coordinate in folded_text:
                errors.append(
                    f"{relative_path} contains stale active coordinate {coordinate!r}"
                )
    return errors


def validate_removed_nix_surface(
    root: Path, relative_paths: list[str] | None = None
) -> list[str]:
    """Keep the unsupported, unverified Nix entry points out of the release surface."""
    paths = indexed_files(root) if relative_paths is None else relative_paths
    errors: list[str] = []
    for relative_path in paths:
        path = root / relative_path
        if not path.exists():
            continue
        parts = Path(relative_path).parts
        is_nix_surface = (
            path.suffix == ".nix"
            or path.name == "flake.lock"
            or "nix" in parts[:-1]
        )
        if is_nix_surface:
            errors.append(
                "unsupported Nix packaging surface must remain removed: "
                f"{relative_path}"
            )
    return errors


def cargo_version(metadata: dict[str, Any], root: Path) -> str | None:
    manifest = (root / "Cargo.toml").resolve()
    package = next(
        (
            p
            for p in metadata.get("packages", [])
            if Path(p["manifest_path"]).resolve() == manifest
        ),
        None,
    )
    return package.get("version") if package else None


def recipe_release_digests(text: str) -> list[str]:
    """Return the release-artifact digests in a recipe, in source order.

    The GPL LICENSE digest is version-independent and therefore excluded.
    """
    return [
        digest
        for digest in SHA256_DIGEST.findall(text)
        if digest != CANONICAL_GPL3_LICENSE_SHA256
    ]


def _parse_release_version(tag: str) -> tuple[int, ...] | None:
    if not RELEASE_TAG_PATTERN.fullmatch(tag):
        return None
    core = tag[1:].split("-", 1)[0]
    return tuple(int(part) for part in core.split("."))


def previous_release_digests(root: Path, version: str) -> tuple[str | None, set[str]]:
    """Collect recipe digests recorded at the newest release tag before `version`."""
    current = _parse_release_version(f"v{version}")
    try:
        result = subprocess.run(
            ["git", "tag", "--list", "v*"],
            cwd=root,
            check=False,
            capture_output=True,
            text=True,
        )
    except OSError:
        return None, set()
    if result.returncode != 0:
        return None, set()
    candidates = [
        (parsed, tag)
        for tag in result.stdout.split()
        if "-" not in tag and (parsed := _parse_release_version(tag)) is not None
        and (current is None or parsed < current)
    ]
    if not candidates:
        return None, set()
    _, previous_tag = max(candidates)
    digests: set[str] = set()
    for relative_path in RECIPE_DIGEST_FILES:
        shown = subprocess.run(
            ["git", "show", f"{previous_tag}:{relative_path}"],
            cwd=root,
            check=False,
            capture_output=True,
            text=True,
        )
        if shown.returncode == 0:
            digests.update(recipe_release_digests(shown.stdout))
    return previous_tag, digests


def validate_release_digests(
    root: Path,
    version: str,
    *,
    previous: tuple[str | None, set[str]] | None = None,
    require_release_digests: bool = False,
) -> list[str]:
    """Reject recipe digests copied from an older release or left as placeholders.

    Before `just post-release` the recipes legitimately carry the placeholder
    written by `just sync-version`; a digest that still equals one recorded at
    the previous release tag is stale in every state.
    """
    previous_tag, previous_digests = (
        previous_release_digests(root, version) if previous is None else previous
    )
    previous_digests = previous_digests - {RELEASE_DIGEST_PLACEHOLDER}
    errors: list[str] = []
    for relative_path in RECIPE_DIGEST_FILES:
        path = root / relative_path
        if not path.is_file():
            continue
        digests = recipe_release_digests(path.read_text(encoding="utf-8"))
        if require_release_digests and RELEASE_DIGEST_PLACEHOLDER in digests:
            errors.append(
                f"{relative_path} still carries the pending-release placeholder "
                f"digest for v{version}; run `just post-release` after the "
                "GitHub release is published"
            )
        for digest in digests:
            if digest in previous_digests:
                errors.append(
                    f"{relative_path} reuses release digest {digest[:12]}... "
                    f"recorded for {previous_tag} under v{version} URLs; run "
                    "`just post-release` to refresh the recipe"
                )
    return errors


def validate_versions(root: Path, version: str) -> list[str]:
    """Check that every version literal outside Cargo.toml matches the Cargo version."""
    errors: list[str] = []

    recipe_version = version.split("-", 1)[0]
    checks: list[tuple[str, str]] = [
        ("packaging/aur/PKGBUILD", rf"^pkgver={re.escape(recipe_version)}$"),
        ("packaging/aur/.SRCINFO", rf"^\s*pkgver = {re.escape(recipe_version)}$"),
        ("packaging/conda/zerostack/meta.yaml", rf"^\s+version: {re.escape(recipe_version)}$"),
        ("packaging/conda/zerostack-bin/meta.yaml", rf"^\s+version: {re.escape(recipe_version)}$"),
        ("packaging/homebrew/zerostack.rb", rf'^\s+version "{re.escape(recipe_version)}"$'),
        (
            "editors/vscode/SOURCE.md",
            rf"^The complete corresponding source for version {re.escape(version)} is the `v{re.escape(version)}` tree at$",
        ),
        (
            "editors/vscode/SOURCE.md",
            rf"{re.escape(CANONICAL_REPOSITORY_URL)}/tree/v{re.escape(version)}>",
        ),
        (
            "editors/vscode/SOURCE.md",
            rf"`mini-agent-v{re.escape(version)}-source\.tar\.gz`",
        ),
        (
            "packaging/windows/README.md",
            rf"^  -p:ProductVersion={re.escape(recipe_version)} `$",
        ),
        (
            "packaging/windows/README.md",
            rf"mini-agent-{re.escape(version)}-win32-x64\.vsix",
        ),
        (
            "README.md",
            rf"^cargo install --locked --git {re.escape(CANONICAL_REPOSITORY_URL)} "
            rf"--tag v{re.escape(version)} --features skills$",
        ),
    ]

    for relative_path, pattern in checks:
        path = root / relative_path
        if not path.is_file():
            errors.append(f"packaging file missing: {relative_path}")
            continue
        text = path.read_text(encoding="utf-8")
        if not re.search(pattern, text, re.MULTILINE):
            errors.append(
                f"{relative_path} does not contain expected version {version!r}"
                f" (pattern {pattern!r})"
            )

    json_checks: list[tuple[str, tuple[str, ...]]] = [
        ("editors/vscode/package.json", ("version",)),
        ("editors/vscode/package-lock.json", ("version",)),
        ("editors/vscode/package-lock.json", ("packages", "", "version")),
        ("docs/acp-registry.json", ("agent", "version")),
    ]
    for relative_path, keys in json_checks:
        path = root / relative_path
        if not path.is_file():
            errors.append(f"packaging file missing: {relative_path}")
            continue
        try:
            document: Any = json.loads(path.read_text(encoding="utf-8"))
        except json.JSONDecodeError as error:
            errors.append(f"{relative_path} is not valid JSON: {error}")
            continue
        for key in keys:
            document = document.get(key) if isinstance(document, dict) else None
        if document != version:
            label = ".".join(key or '""' for key in keys)
            errors.append(
                f"{relative_path} {label} is {document!r}, expected {version!r}"
            )

    return errors


def validate(
    root: Path,
    metadata: dict[str, Any],
    *,
    require_release_digests: bool = False,
) -> list[str]:
    binary, errors = canonical_binary(metadata, root)
    if binary is None:
        return errors

    workflow_path = root / CANDIDATE_WORKFLOW
    if not workflow_path.is_file():
        errors.append("release candidate workflow is missing")
    else:
        errors.extend(
            validate_workflow(workflow_path.read_text(encoding="utf-8"), binary)
        )
    release_path = root / RELEASE_WORKFLOW
    if not release_path.is_file():
        errors.append("release workflow is missing")
    else:
        errors.extend(validate_release_workflow(release_path.read_text(encoding="utf-8")))
    cross_config_path = root / "Cross.toml"
    if not cross_config_path.is_file():
        errors.append("Cross.toml is required for immutable musl build images")
    else:
        errors.extend(
            validate_cross_images(cross_config_path.read_text(encoding="utf-8"))
        )
    dependabot_path = root / ".github/dependabot.yml"
    if not dependabot_path.is_file():
        errors.append(".github/dependabot.yml is missing")
    else:
        dependabot = dependabot_path.read_text(encoding="utf-8")
        errors.extend(validate_github_actions_updates(dependabot))
        errors.extend(validate_npm_updates(dependabot))
    update_models_path = root / ".github/workflows/update-models.yml"
    if update_models_path.is_file():
        errors.extend(
            validate_update_models_workflow(
                update_models_path.read_text(encoding="utf-8")
            )
        )
    errors.extend(validate_file_fragments(root, binary))
    errors.extend(validate_license_identity(root))
    errors.extend(validate_distribution_notice_installs(root))
    errors.extend(validate_aur_srcinfo_checksums(root))
    errors.extend(validate_linux_sandbox_prerequisites(root))
    errors.extend(validate_stale_coordinates(root))
    errors.extend(validate_removed_nix_surface(root))
    errors.extend(validate_source_install_commands(root))
    errors.extend(validate_local_markdown_links(root))
    errors.extend(validate_security_policy(root))

    version = cargo_version(metadata, root)
    if version:
        errors.extend(validate_versions(root, version))
        errors.extend(
            validate_release_digests(
                root, version.split("-", 1)[0], require_release_digests=require_release_digests
            )
        )

    return errors


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Validate release and package metadata"
    )
    parser.add_argument(
        "--release-tag",
        help="release tag to validate against the root Cargo package version",
    )
    parser.add_argument(
        "--ref-type",
        help="GitHub ref type; must be 'tag' when --release-tag is supplied",
    )
    parser.add_argument(
        "--require-clean",
        action="store_true",
        help="require tracked worktree and index content to match HEAD",
    )
    parser.add_argument(
        "--require-release-digests",
        action="store_true",
        help=(
            "reject the pending-release placeholder digest in package recipes; "
            "used by `just post-release` once real checksums are recorded"
        ),
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    if bool(args.release_tag) != bool(args.ref_type):
        print(
            "package metadata check failed: --release-tag and --ref-type "
            "must be supplied together",
            file=sys.stderr,
        )
        return 2

    try:
        metadata = cargo_metadata(ROOT)
    except (OSError, subprocess.CalledProcessError, json.JSONDecodeError) as error:
        print(f"package metadata check failed: {error}", file=sys.stderr)
        return 1

    errors = validate(
        ROOT, metadata, require_release_digests=args.require_release_digests
    )
    if args.require_clean:
        errors.extend(validate_clean_tracked_worktree(ROOT))
    version = cargo_version(metadata, ROOT)
    if args.release_tag and args.ref_type and version:
        errors.extend(
            validate_release_identity(
                version=version,
                ref_type=args.ref_type,
                release_tag=args.release_tag,
            )
        )
    if errors:
        for error in errors:
            print(f"error: {error}", file=sys.stderr)
        return 1

    binary, _ = canonical_binary(metadata, ROOT)
    print(f"package metadata consistent: canonical binary {binary!r}, version {version!r}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
