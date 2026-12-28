import importlib.util
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest import mock
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[1] / "check-package-metadata.py"
SPEC = importlib.util.spec_from_file_location("check_package_metadata", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
CHECK_PACKAGE_METADATA = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECK_PACKAGE_METADATA)


class LicenseIdentityValidationTests(unittest.TestCase):
    def test_canonical_gpl_text_is_accepted_and_modified_text_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copyfile(SCRIPT.parents[1] / "LICENSE", root / "LICENSE")
            self.assertEqual([], CHECK_PACKAGE_METADATA.validate_license_identity(root))

            (root / "LICENSE").write_text("not the GPL\n", encoding="utf-8")
            errors = CHECK_PACKAGE_METADATA.validate_license_identity(root)
            self.assertEqual(1, len(errors))
            self.assertIn("canonical GPL-3.0-only", errors[0])


class MarkdownLinkValidationTests(unittest.TestCase):
    def test_existing_local_links_and_external_links_are_accepted(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "docs").mkdir()
            (root / "docs" / "target.md").write_text("# Target\n", encoding="utf-8")
            (root / "README.md").write_text(
                "[local](docs/target.md#target) [web](https://example.com)\n",
                encoding="utf-8",
            )

            self.assertEqual(
                [], CHECK_PACKAGE_METADATA.validate_local_markdown_links(root)
            )

    def test_missing_local_link_reports_source_line_and_target(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "docs").mkdir()
            (root / "docs" / "guide.md").write_text(
                "# Guide\n\n[missing](nested/nope.md)\n", encoding="utf-8"
            )

            errors = CHECK_PACKAGE_METADATA.validate_local_markdown_links(root)

            self.assertEqual(1, len(errors))
            self.assertIn("docs/guide.md:3", errors[0])
            self.assertIn("nested/nope.md", errors[0])


class SecurityPolicyValidationTests(unittest.TestCase):
    REPORT_URL = "https://github.com/sebahrens/mini-agent/security/advisories/new"

    def write_policy_tree(self, root: Path) -> None:
        (root / "SECURITY.md").write_text(
            f"# Security Policy\n\nReport privately: <{self.REPORT_URL}>\n",
            encoding="utf-8",
        )
        (root / "README.md").write_text(
            "# mini-agent\n\n## Security\n\nSee [SECURITY.md](SECURITY.md#scope).\n",
            encoding="utf-8",
        )
        template_dir = root / ".github" / "ISSUE_TEMPLATE"
        template_dir.mkdir(parents=True)
        (template_dir / "config.yml").write_text(
            "contact_links:\n"
            "  - name: Report a security vulnerability\n"
            f"    url: {self.REPORT_URL}\n"
            "    about: Report privately.\n",
            encoding="utf-8",
        )

    def test_linked_policy_with_private_reporting_route_is_accepted(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_policy_tree(root)

            self.assertEqual(
                [], CHECK_PACKAGE_METADATA.validate_security_policy(root)
            )

    def test_missing_security_policy_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_policy_tree(root)
            (root / "SECURITY.md").unlink()

            errors = CHECK_PACKAGE_METADATA.validate_security_policy(root)

            self.assertEqual(1, len(errors))
            self.assertIn("SECURITY.md is missing", errors[0])

    def test_security_policy_without_private_reporting_channel_is_rejected(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_policy_tree(root)
            (root / "SECURITY.md").write_text(
                "# Security Policy\n\nOpen a public issue.\n", encoding="utf-8"
            )

            errors = CHECK_PACKAGE_METADATA.validate_security_policy(root)

            self.assertEqual(1, len(errors))
            self.assertIn("private vulnerability reporting", errors[0])

    def test_readme_without_security_link_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_policy_tree(root)
            (root / "README.md").write_text(
                "# mini-agent\n\nMentions SECURITY.md only as text.\n",
                encoding="utf-8",
            )

            errors = CHECK_PACKAGE_METADATA.validate_security_policy(root)

            self.assertEqual(["README.md must link to SECURITY.md"], errors)

    def test_issue_routing_must_point_security_reports_to_private_channel(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_policy_tree(root)
            config = root / ".github" / "ISSUE_TEMPLATE" / "config.yml"
            config.write_text("blank_issues_enabled: true\n", encoding="utf-8")

            errors = CHECK_PACKAGE_METADATA.validate_security_policy(root)
            self.assertEqual(1, len(errors))
            self.assertIn("contact link", errors[0])

            config.unlink()
            errors = CHECK_PACKAGE_METADATA.validate_security_policy(root)
            self.assertEqual(1, len(errors))
            self.assertIn("config.yml is missing", errors[0])

    def test_checked_in_security_policy_is_linked_and_routed(self) -> None:
        self.assertEqual(
            [], CHECK_PACKAGE_METADATA.validate_security_policy(SCRIPT.parents[1])
        )


class ReleaseWorkflowValidationTests(unittest.TestCase):
    def test_only_reviewed_same_source_git_composite_is_allowlisted(self) -> None:
        self.assertEqual(
            CHECK_PACKAGE_METADATA.RELEASE_ACTION_PIN_ALLOWLIST,
            frozenset({
                "./.github/actions/prepare-git-runtime",
                "./.github/workflows/release-candidate.yml",
            }),
        )
        self.assertEqual([], CHECK_PACKAGE_METADATA.validate_release_action_pins(
            "steps:\n  - uses: ./.github/actions/prepare-git-runtime\n"
        ))
        for reference in (
            "./.github/actions/prepare-git-runtime-other",
            "./.github/actions/prepare-git-runtime/other",
            "./.github/actions/unreviewed",
        ):
            with self.subTest(reference=reference):
                self.assertTrue(CHECK_PACKAGE_METADATA.validate_release_action_pins(
                    "steps:\n  - uses: " + reference + "\n"
                ))

    def test_reviewed_current_release_action_pins_are_accepted(self) -> None:
        workflow = (
            "steps:\n"
            "  - uses: actions/upload-artifact@"
            "043fb46d1a93c77aae656e7c1c64a875d1fc6a0a # v7.0.1\n"
            "  - uses: taiki-e/install-action@"
            "91ddec75689c4c78665b598d188dc821c5a43e5c # v2.85.9\n"
            "  - uses: actions/attest@"
            "1e69f48acb82d1966a394da916b4c1698aa569d6 # v4.2.2\n"
        )

        self.assertEqual(
            [], CHECK_PACKAGE_METADATA.validate_release_action_pins(workflow)
        )

    def test_mutable_release_action_is_rejected(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            "steps:\n  - uses: actions/upload-artifact@v4\n"
        )

        self.assertTrue(any("full 40-character" in error for error in errors))
        self.assertTrue(any("version comment" in error for error in errors))

    def test_release_action_without_version_comment_is_rejected(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            "steps:\n"
            "  - uses: actions/download-artifact@"
            "d3f86a106a0bac45b974a628896c90dbdf5c8093\n"
        )

        self.assertEqual(1, len(errors))
        self.assertIn("version comment", errors[0])

    def test_malformed_release_uses_entry_fails_closed(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            "steps:\n  - uses: actions/download-artifact@v4 # v4 plus words\n"
        )

        self.assertTrue(any("malformed uses entry" in error for error in errors))

    def test_quoted_release_action_is_still_validated(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            'steps:\n  - uses: "actions/upload-artifact@v4" # v4.6.2\n'
        )

        self.assertEqual(1, len(errors))
        self.assertIn("full 40-character", errors[0])

    def test_inline_release_uses_mapping_fails_closed(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            "steps:\n  - { uses: actions/upload-artifact@v4 }\n"
        )

        self.assertEqual(1, len(errors))
        self.assertIn("canonical block-style", errors[0])

    def test_job_level_flow_reusable_workflow_fails_closed(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            "jobs: { delegated: { uses: org/repo/.github/workflows/reuse.yml@v1 } }\n"
        )

        self.assertEqual(1, len(errors))
        self.assertIn("canonical block-style", errors[0])

    def test_flow_action_cannot_borrow_comment_from_block_scalar(self) -> None:
        reference = (
            "actions/upload-artifact@"
            "ea165f8d65b6e75b540449e92b4886f43607fa02"
        )
        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            "steps:\n"
            "  - run: |\n"
            f"      uses: {reference} # v4.6.2\n"
            f"  - {{ uses: {reference} }}\n"
        )

        self.assertTrue(
            any("line 4" in error and "without a canonical" in error for error in errors)
        )
        self.assertTrue(
            any("line 3" in error and "not an executable" in error for error in errors)
        )

    def test_quoted_release_uses_key_is_still_validated(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            "steps:\n  - 'uses': actions/upload-artifact@v4 # v4.6.2\n"
        )

        self.assertEqual(1, len(errors))
        self.assertIn("full 40-character", errors[0])

    def test_explicitly_allowlisted_release_action_is_accepted(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            "steps:\n  - uses: example/action@floating\n",
            allowlist=frozenset({"example/action"}),
        )

        self.assertEqual([], errors)

    def test_local_release_action_requires_explicit_allowlist(self) -> None:
        workflow = "steps:\n  - uses: ./.github/actions/package\n"

        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(workflow)
        allowlisted = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            workflow,
            allowlist=frozenset({"./.github/actions/package"}),
        )

        self.assertTrue(any("malformed action reference" in error for error in errors))
        self.assertEqual([], allowlisted)

    def test_fabricated_full_sha_is_rejected(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            "steps:\n"
            "  - uses: actions/upload-artifact@"
            f"{'0' * 40} # v7.0.1\n"
        )

        self.assertEqual(1, len(errors))
        self.assertIn("does not match the reviewed approval map", errors[0])

    def test_cross_action_sha_is_rejected(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            "steps:\n"
            "  - uses: actions/upload-artifact@"
            "d3f86a106a0bac45b974a628896c90dbdf5c8093 # v7.0.1\n"
        )

        self.assertEqual(1, len(errors))
        self.assertIn("does not match the reviewed approval map", errors[0])

    def test_fabricated_version_comment_is_rejected(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_action_pins(
            "steps:\n"
            "  - uses: actions/upload-artifact@"
            "ea165f8d65b6e75b540449e92b4886f43607fa02 # v4.6.1\n"
        )

        self.assertEqual(1, len(errors))
        self.assertIn("unapproved action/version pair", errors[0])

    def test_dependabot_must_update_root_github_actions(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_github_actions_updates(
            "version: 2\n"
            "updates:\n"
            "  - package-ecosystem: cargo\n"
            "    directory: /\n"
        )

        self.assertEqual(1, len(errors))
        self.assertIn("github-actions", errors[0])

    def test_dependabot_github_actions_updater_must_be_scheduled(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_github_actions_updates(
            "version: 2\n"
            "updates:\n"
            "  - package-ecosystem: github-actions\n"
            "    directory: /\n"
        )

        self.assertEqual(1, len(errors))
        self.assertIn("schedule", errors[0])

    def test_dependabot_zero_pull_request_limit_is_rejected(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_github_actions_updates(
            "version: 2\n"
            "updates:\n"
            "  - package-ecosystem: github-actions\n"
            "    directory: /\n"
            "    schedule:\n"
            "      interval: weekly\n"
            "    open-pull-requests-limit: 0\n"
        )

        self.assertEqual(1, len(errors))
        self.assertIn("nonzero", errors[0])

    def test_dependabot_ignore_all_actions_is_rejected(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_github_actions_updates(
            "version: 2\n"
            "updates:\n"
            "  - package-ecosystem: github-actions\n"
            "    directory: /\n"
            "    schedule:\n"
            "      interval: weekly\n"
            "    ignore:\n"
            "      - dependency-name: '*'\n"
        )

        self.assertEqual(1, len(errors))
        self.assertIn("non-ignored", errors[0])

    def test_dependabot_collective_ignore_patterns_are_rejected(self) -> None:
        publishers = sorted({
            action.split("/", 1)[0]
            for action, _version in CHECK_PACKAGE_METADATA.APPROVED_RELEASE_ACTIONS
        })
        self.assertGreater(len(publishers), 1)
        errors = CHECK_PACKAGE_METADATA.validate_github_actions_updates(
            "version: 2\n"
            "updates:\n"
            "  - package-ecosystem: github-actions\n"
            "    directory: /\n"
            "    schedule:\n"
            "      interval: weekly\n"
            "    ignore:\n"
            + "".join(f"      - dependency-name: '{publisher}/*'\n" for publisher in publishers)
        )

        self.assertEqual(1, len(errors))
        self.assertIn("non-ignored", errors[0])

    def test_checked_in_dependabot_updates_root_github_actions(self) -> None:
        dependabot = (SCRIPT.parents[1] / ".github/dependabot.yml").read_text(
            encoding="utf-8"
        )

        self.assertEqual(
            [], CHECK_PACKAGE_METADATA.validate_github_actions_updates(dependabot)
        )

    def test_checked_in_dependabot_updates_vscode_npm_dependencies(self) -> None:
        dependabot = (SCRIPT.parents[1] / ".github/dependabot.yml").read_text(
            encoding="utf-8"
        )

        self.assertEqual([], CHECK_PACKAGE_METADATA.validate_npm_updates(dependabot))

    def test_dependabot_must_update_vscode_npm_dependencies(self) -> None:
        cases = {
            "missing": (
                "version: 2\n"
                "updates:\n"
                "  - package-ecosystem: github-actions\n"
                "    directory: /\n"
                "    schedule:\n"
                "      interval: weekly\n"
            ),
            "wrong directory": (
                "version: 2\n"
                "updates:\n"
                "  - package-ecosystem: npm\n"
                "    directory: /\n"
                "    schedule:\n"
                "      interval: weekly\n"
            ),
            "unscheduled": (
                "version: 2\n"
                "updates:\n"
                "  - package-ecosystem: npm\n"
                "    directory: /editors/vscode\n"
            ),
            "zero limit": (
                "version: 2\n"
                "updates:\n"
                "  - package-ecosystem: npm\n"
                "    directory: /editors/vscode\n"
                "    schedule:\n"
                "      interval: weekly\n"
                "    open-pull-requests-limit: 0\n"
            ),
            "ignore all": (
                "version: 2\n"
                "updates:\n"
                "  - package-ecosystem: npm\n"
                "    directory: /editors/vscode\n"
                "    schedule:\n"
                "      interval: weekly\n"
                "    ignore:\n"
                "      - dependency-name: '*'\n"
            ),
        }
        for label, text in cases.items():
            with self.subTest(label):
                errors = CHECK_PACKAGE_METADATA.validate_npm_updates(text)
                self.assertEqual(1, len(errors), errors)
                self.assertIn("/editors/vscode", errors[0])

        self.assertEqual(
            [],
            CHECK_PACKAGE_METADATA.validate_npm_updates(
                "version: 2\n"
                "updates:\n"
                "  - package-ecosystem: npm\n"
                "    directory: /editors/vscode\n"
                "    schedule:\n"
                "      interval: weekly\n"
            ),
        )

    def test_checked_in_update_models_workflow_is_least_privileged(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/update-models.yml"
        ).read_text(encoding="utf-8")

        self.assertEqual(
            [], CHECK_PACKAGE_METADATA.validate_update_models_workflow(workflow)
        )

    def test_update_models_workflow_regressions_are_rejected(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/update-models.yml"
        ).read_text(encoding="utf-8")
        cases = {
            "workflow-wide write": (
                "permissions: {}\n",
                "permissions:\n  contents: write\n",
                "scope permissions to jobs",
            ),
            "persisted credentials": (
                "persist-credentials: false",
                "persist-credentials: true",
                "persist-credentials: false",
            ),
            "generator with write token": (
                "    permissions:\n      contents: read\n",
                "    permissions:\n      contents: write\n",
                "must not hold write permissions",
            ),
            "no CI dispatch": (
                "gh workflow run ci.yml",
                "echo skipped",
                "must dispatch CI",
            ),
        }
        for label, (old, new, expected) in cases.items():
            with self.subTest(label):
                self.assertIn(old, workflow)
                errors = CHECK_PACKAGE_METADATA.validate_update_models_workflow(
                    workflow.replace(old, new, 1)
                )
                self.assertTrue(
                    any(expected in error for error in errors), errors
                )

    def test_unpinned_git_source_install_is_rejected(self) -> None:
        url = "https://github.com/sebahrens/mini-agent"
        rejected = (
            f"cargo install --git {url} --features skills",
            f"cargo install --locked --git {url} --features skills",
            f"cargo install --git {url} --tag v1.2.3 --features skills",
            f"cargo install --locked --git {url} --branch main",
            f"cargo install --locked --git {url} --tag latest",
        )
        for line in rejected:
            with self.subTest(line=line):
                errors = CHECK_PACKAGE_METADATA.source_install_errors(
                    "docs/agent/SKILLS.md", f"intro\n{line}\n"
                )
                self.assertEqual(1, len(errors), errors)
                self.assertIn("docs/agent/SKILLS.md:2", errors[0])
                self.assertIn("--locked --tag", errors[0])

        for line in (
            f"cargo install --locked --git {url} --tag v1.2.3 --features skills",
            f"cargo install --git {url} --tag=v1.2.3 --locked",
            "cargo install --path . --locked",
        ):
            with self.subTest(line=line):
                self.assertEqual(
                    [],
                    CHECK_PACKAGE_METADATA.source_install_errors("README.md", line),
                )

    def test_debug_install_is_rejected_only_in_end_user_documents(self) -> None:
        line = "cargo install --path . --debug\n"
        for relative in ("README.md", "docs/agent/GET_STARTED.md"):
            with self.subTest(relative=relative):
                errors = CHECK_PACKAGE_METADATA.source_install_errors(relative, line)
                self.assertEqual(1, len(errors), errors)
                self.assertIn("--debug", errors[0])
        for relative in ("CONTRIBUTING.md", "AGENTS.md", "docs/agent/GYM.md"):
            with self.subTest(relative=relative):
                self.assertEqual(
                    [], CHECK_PACKAGE_METADATA.source_install_errors(relative, line)
                )

    def test_checked_in_documents_pin_source_installs(self) -> None:
        self.assertEqual(
            [],
            CHECK_PACKAGE_METADATA.validate_source_install_commands(SCRIPT.parents[1]),
        )

    def test_wrong_binary_source_path_is_rejected(self) -> None:
        workflow = """
env:
  CANONICAL_BINARY: mini-agent
steps:
  - run: cp target/${{ matrix.target }}/release/zerostack mini-agent
"""

        errors = CHECK_PACKAGE_METADATA.validate_workflow(workflow, "mini-agent")

        self.assertTrue(
            any(
                "target/${{ matrix.target }}/release/zerostack" in error
                for error in errors
            )
        )

    def test_checked_in_workflow_matches_canonical_binary(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")

        self.assertEqual(
            [], CHECK_PACKAGE_METADATA.validate_workflow(workflow, "mini-agent")
        )
        release = (
            SCRIPT.parents[1] / ".github/workflows/release.yml"
        ).read_text(encoding="utf-8")
        self.assertEqual([], CHECK_PACKAGE_METADATA.validate_release_workflow(release))

    def test_release_workflow_neutralizes_setup_rust_warning_denial(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        workflow = workflow.replace('  RUSTFLAGS: ""\n', "", 1)

        errors = CHECK_PACKAGE_METADATA.validate_workflow(workflow, "mini-agent")

        self.assertTrue(any("RUSTFLAGS" in error for error in errors))

    def test_release_full_archives_reject_unsupported_all_features(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        workflow = workflow.replace(
            "build --locked --release --target",
            "build --locked --release --all-features --target",
            1,
        )

        errors = CHECK_PACKAGE_METADATA.validate_workflow(workflow, "mini-agent")

        self.assertTrue(any("all-features" in error for error in errors))

    def test_release_builds_must_pass_locked(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        for command in (
            'run: cargo build --locked --release ${FEATURE_FLAGS:+"$FEATURE_FLAGS"} --target',
            "run: cross build --locked --release --target",
            "run: cross build --locked --release --no-default-features --target",
        ):
            with self.subTest(command=command):
                self.assertIn(command, workflow)
                mutated = workflow.replace(
                    command, command.replace("--locked ", ""), 1
                )
                errors = CHECK_PACKAGE_METADATA.validate_workflow(
                    mutated, "mini-agent"
                )
                self.assertTrue(
                    any("--locked" in error for error in errors), errors
                )

    def test_release_version_is_read_once_from_cargo_manifest(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")

        self.assertEqual(
            [], CHECK_PACKAGE_METADATA.validate_release_version_source(workflow)
        )
        self.assertIsNone(
            CHECK_PACKAGE_METADATA.HARDCODED_RELEASE_VERSION.search(workflow)
        )

        mutations = {
            "hard-coded VSIX version": workflow.replace(
                'test -f "mini-agent-$RELEASE_VERSION-$target.vsix"',
                'test -f "mini-agent-1.8.0-$target.vsix"',
                1,
            ),
            "missing version output": workflow.replace(
                CHECK_PACKAGE_METADATA.RELEASE_VERSION_EXPORT, "true", 1
            ),
            "consumer without env": workflow.replace(
                "      RELEASE_VERSION: ${{ needs.package-metadata.outputs.version }}\n",
                "",
                1,
            ),
            "consumer without needs edge": workflow.replace(
                "needs: [package-metadata, vscode-vsix]", "needs: [vscode-vsix]", 1
            ),
        }
        for name, mutated in mutations.items():
            with self.subTest(name=name):
                self.assertNotEqual(workflow, mutated)
                errors = CHECK_PACKAGE_METADATA.validate_workflow(
                    mutated, "mini-agent"
                )
                self.assertTrue(
                    any(
                        "RELEASE_VERSION" in error
                        or "package-metadata" in error
                        for error in errors
                    ),
                    errors,
                )

    def test_release_requires_versioned_changelog_notes(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release.yml"
        ).read_text(encoding="utf-8")
        workflow = workflow.replace(
            "--notes-file release-notes.md", "--generate-notes", 1
        )

        errors = CHECK_PACKAGE_METADATA.validate_release_workflow(workflow)

        self.assertTrue(any("CHANGELOG section" in error for error in errors))

    def test_release_notes_job_requires_checkout(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release.yml"
        ).read_text(encoding="utf-8")
        publish_start = workflow.index("\n  publish-release:")
        prefix, publish_job = workflow[:publish_start], workflow[publish_start:]
        publish_job = publish_job.replace(
            "      - uses: actions/checkout@", "      - uses: removed/checkout@", 1
        )

        errors = CHECK_PACKAGE_METADATA.validate_release_workflow(
            prefix + publish_job
        )

        self.assertTrue(any("CHANGELOG section" in error for error in errors))

    def test_release_requires_vendored_corresponding_source(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        workflow = workflow.replace(
            'bash scripts/package-corresponding-source.sh "$RELEASE_TAG" . HEAD --allow-pretag-release',
            "true",
            1,
        )

        errors = CHECK_PACKAGE_METADATA.validate_workflow(workflow, "mini-agent")

        self.assertTrue(any("Corresponding Source" in error for error in errors))

    def test_corresponding_source_script_avoids_pipefail_archive_listing(self) -> None:
        script = (
            SCRIPT.parents[1] / "scripts/package-corresponding-source.sh"
        ).read_text(encoding="utf-8")

        self.assertIn(
            'tar tzf "$STAGING_DIR/$ARCHIVE_NAME" > "$ARCHIVE_LISTING"', script
        )
        self.assertNotIn("tar tzf \"$STAGING_DIR/$ARCHIVE_NAME\" | grep", script)

    def test_corresponding_source_script_vendors_and_checks_offline_metadata(
        self,
    ) -> None:
        script = (
            SCRIPT.parents[1] / "scripts/package-corresponding-source.sh"
        ).read_text(encoding="utf-8")

        self.assertIn(
            "cargo vendor --locked --versioned-dirs vendor > .cargo/config.toml",
            script,
        )
        self.assertIn(
            "cargo metadata --locked --offline --format-version 1 > /dev/null",
            script,
        )
        self.assertIn(
            'if [[ "$SOURCE_COMMIT" != "$TAG_COMMIT" ]]; then', script
        )
        self.assertIn(
            'elif [[ "$ALLOW_UNTAGGED_LABEL" != true ]]; then', script
        )

    def test_release_requires_gpl_binary_packager_for_every_archive(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        workflow = workflow.replace(
            "python3 scripts/package-release-binary.py \\",
            "python3 ignored-packager.py \\",
            1,
        )

        errors = CHECK_PACKAGE_METADATA.validate_workflow(workflow, "mini-agent")

        self.assertTrue(
            any("package-release-binary.py" in error for error in errors)
        )

    def test_release_requires_native_archive_smoke_before_checksums(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        mutations = (
            ("release_artifacts.py inventory-digests", "release_artifacts.py skip"),
            ('--expected-inventory-digest "$FULL_DIGEST"', ""),
            ('--expected-inventory-digest "$LITE_DIGEST"', ""),
            ("fromJSON(needs.inventory-resolution.outputs.digests)", "fromJSON(steps.builder.outputs.digests)"),
            ('--expect-js "$JS_EXPECTATION"', "--expect-js no"),
            ('js_expectation: "unavailable"', 'js_expectation: "yes"'),
            ("bash scripts/install-ci-bubblewrap.sh", "true # skipped bubblewrap"),
            (
                "kernel.apparmor_restrict_unprivileged_userns=0",
                "true # skipped user namespace enablement",
            ),
            (
                "needs: [package-metadata, archive-smoke, corresponding-source]",
                "needs: [package-metadata, build, build-static, build-windows, corresponding-source]",
            ),
            (
                "          - os: macos-15-intel\n            target: x86_64-apple-darwin",
                "          - os: macos-latest\n            target: x86_64-apple-darwin",
            ),
        )
        for old, new in mutations:
            with self.subTest(fragment=old):
                modified = workflow.replace(old, new, 1)
                errors = CHECK_PACKAGE_METADATA.validate_workflow(modified, "mini-agent")
                self.assertTrue(any("native-smoke" in error or "private artifact" in error for error in errors))

    def test_release_requires_vsix_packaging_through_npm(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        workflow = workflow.replace(
            'npm run "package:$VSCODE_TARGET"',
            'node scripts/package-target.mjs "$VSCODE_TARGET"',
            1,
        )

        errors = CHECK_PACKAGE_METADATA.validate_workflow(workflow, "mini-agent")

        self.assertTrue(any("npm-owned target scripts" in error for error in errors))

    def test_release_requires_vsix_to_extract_only_the_executable(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        workflow = workflow.replace(
            '-C "editors/vscode/bin/$VSCODE_TARGET" "$BINARY_NAME"',
            '-C "editors/vscode/bin/$VSCODE_TARGET"',
            1,
        )

        errors = CHECK_PACKAGE_METADATA.validate_workflow(workflow, "mini-agent")

        self.assertTrue(any("matching executable" in error for error in errors))

    def test_release_requires_strict_manifest_and_atomic_publication_gates(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release.yml"
        ).read_text(encoding="utf-8")
        mutations = (
            ("python3 scripts/release_artifacts.py verify-release-set \\", "true # skipped verify"),
            ('gh release create "$tag"', 'gh release upload "$tag"'),
            ("release_flags=(--draft --verify-tag)", "release_flags=()"),
            (
                "actions/attest@1e69f48acb82d1966a394da916b4c1698aa569d6",
                "true # skipped provenance",
            ),
            ("subject-path: private-publish/**/*", "subject-path: one-file"),
            ("artifact-metadata: write", "artifact-metadata: read"),
            ("attestations: write", "attestations: read"),
            ("id-token: write", "id-token: none"),
            ("--jq '.assets[].name' | sort", "--jq '.assets[0].name' | sort"),
            (
                'gh release edit "$tag" --repo "$GITHUB_REPOSITORY" --draft=false',
                "true # left as draft",
            ),
            ("name: release-set", "name: other-set"),
        )
        # Permissions also appear on earlier jobs; mutate only the publishing job.
        cut = workflow.index("\n  publish-release:")
        prefix, publish = workflow[:cut], workflow[cut:]
        for old, new in mutations:
            with self.subTest(fragment=old):
                self.assertIn(old, publish)
                modified = prefix + publish.replace(old, new, 1)
                errors = CHECK_PACKAGE_METADATA.validate_release_workflow(modified)
                self.assertTrue(
                    any("complete release set" in error or "atomic publication" in error for error in errors),
                    errors,
                )

    def test_release_publication_never_ships_the_candidate_manifest(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release.yml"
        ).read_text(encoding="utf-8")
        modified = workflow.replace(
            "private-publish/**/*", "private-publish/**/* candidate-manifest.json", 1
        )
        self.assertTrue(any(
            "candidate manifest" in error
            for error in CHECK_PACKAGE_METADATA.validate_release_workflow(modified)
        ))

    def test_candidate_checksums_require_strict_manifest_and_expected_names(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        for old, new in (
            ("python3 scripts/release_artifacts.py manifest \\", "sha256sum *.tar.gz"),
            ("python3 scripts/release_artifacts.py expected-names \\", "true # own list"),
            ("python3 scripts/release_artifacts.py validate-set \\", "true # skipped"),
        ):
            with self.subTest(fragment=old):
                modified = workflow.replace(old, new, 1)
                errors = CHECK_PACKAGE_METADATA.validate_workflow(modified, "mini-agent")
                self.assertTrue(any("private artifact" in error or "expected-names" in error
                                    or "release set" in error for error in errors), errors)

    def test_release_rejects_publication_before_draft_verification(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release.yml"
        ).read_text(encoding="utf-8")
        create = 'gh release create "$tag"'
        publish = 'gh release edit "$tag" --repo "$GITHUB_REPOSITORY" --draft=false'
        modified = workflow.replace(create, "PUBLICATION_ORDER_PLACEHOLDER", 1)
        modified = modified.replace(publish, create, 1)
        modified = modified.replace("PUBLICATION_ORDER_PLACEHOLDER", publish, 1)

        errors = CHECK_PACKAGE_METADATA.validate_release_workflow(modified)

        self.assertTrue(any("atomic publication steps" in error for error in errors))

    def test_static_release_matrix_rejects_arm_cross_host(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        workflow = workflow.replace(
            "          - os: ubuntu-latest\n"
            "            target: aarch64-unknown-linux-musl",
            "          - os: ubuntu-24.04-arm\n"
            "            target: aarch64-unknown-linux-musl",
            1,
        )

        errors = CHECK_PACKAGE_METADATA.validate_workflow(workflow, "mini-agent")

        self.assertTrue(any("x86_64 hosts" in error for error in errors))

    def test_static_arm_release_archives_require_elf_validation(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        commands = (
            'file "$smoke_dir/$CANONICAL_BINARY" | grep -Fq -- "ARM aarch64"',
            'readelf -l "$smoke_dir/$CANONICAL_BINARY" > '
            '"$smoke_dir/program-headers"',
            'if grep -Fq -- "INTERP" "$smoke_dir/program-headers"; then',
        )

        for command in commands:
            with self.subTest(command=command):
                modified = workflow.replace(command, "true", 1)
                errors = CHECK_PACKAGE_METADATA.validate_workflow(
                    modified, "mini-agent"
                )
                self.assertTrue(any(command in error for error in errors))

    def test_checked_in_cross_images_are_reviewed_and_immutable(self) -> None:
        cross_config = (SCRIPT.parents[1] / "Cross.toml").read_text(
            encoding="utf-8"
        )

        self.assertEqual(
            [], CHECK_PACKAGE_METADATA.validate_cross_images(cross_config)
        )

    def test_mutable_cross_image_tag_is_rejected(self) -> None:
        target, expected = next(
            iter(CHECK_PACKAGE_METADATA.EXPECTED_CROSS_IMAGES.items())
        )
        cross_config = f'[target.{target}]\nimage = "{expected}"\n'
        cross_config = cross_config.replace(
            "@sha256:" + expected.rsplit("@sha256:", 1)[1], ":main"
        )

        errors = CHECK_PACKAGE_METADATA.validate_cross_images(cross_config)

        self.assertTrue(
            any(target in error and "reviewed image" in error for error in errors)
        )

    def test_manual_release_dispatch_is_rejected(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release.yml"
        ).read_text(encoding="utf-8")
        workflow = workflow.replace(
            'on:\n  push:\n    tags:\n      - "v*"',
            'on:\n  workflow_dispatch: {}',
        )

        errors = CHECK_PACKAGE_METADATA.validate_release_workflow(workflow)

        self.assertTrue(any("tag pushes" in error for error in errors))
        self.assertTrue(any("manual dispatch" in error for error in errors))

    def test_missing_release_identity_gate_is_rejected(self) -> None:
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        workflow = workflow.replace(
            '--release-tag "$RELEASE_TAG"',
            '--release-tag "v0.0.0"',
        )

        errors = CHECK_PACKAGE_METADATA.validate_workflow(workflow, "mini-agent")

        self.assertTrue(any("release identity" in error for error in errors))

    def test_release_set_names_live_in_one_helper_not_in_workflows(self) -> None:
        sys.path.insert(0, str(SCRIPT.parent))
        import release_artifacts  # noqa: PLC0415

        names = release_artifacts.expected_release_names("v1.2.3", "1.2.3")
        self.assertEqual(34, len(names))
        self.assertEqual(len(names), len(set(names)))
        workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")
        inline = workflow.replace(
            "          python3 scripts/release_artifacts.py expected-names \\",
            "          expected=(\n            mini-agent-x86_64-unknown-linux-gnu.tar.gz\n          )\n"
            "          python3 scripts/release_artifacts.py expected-names \\",
            1,
        )
        self.assertNotEqual(workflow, inline)
        self.assertTrue(any(
            "own expected archive list" in error
            for error in CHECK_PACKAGE_METADATA.validate_workflow(inline, "mini-agent")
        ))

    def test_tag_recipes_require_committed_metadata_before_tagging(self) -> None:
        justfile = (SCRIPT.parents[1] / "justfile").read_text(encoding="utf-8")
        add_tag = justfile[justfile.index("add-tag:") : justfile.index("remove-tag")]
        release = justfile[
            justfile.index("release BUMP:") : justfile.index("pre-release:")
        ]

        self.assertLess(add_tag.index("--require-clean"), add_tag.index("git tag -a"))
        committed_guard = release.rindex("--require-clean")
        self.assertLess(release.index('git commit -am "bump'), committed_guard)
        self.assertLess(committed_guard, release.index("git tag -a"))

    def test_tag_recipes_run_the_test_suite_before_tagging(self) -> None:
        justfile = (SCRIPT.parents[1] / "justfile").read_text(encoding="utf-8")
        add_tag = justfile[justfile.index("add-tag:") : justfile.index("remove-tag")]
        release = justfile[
            justfile.index("release BUMP:") : justfile.index("pre-release:")
        ]

        # add-tag re-checks the clean tree after the tests ran.
        self.assertLess(add_tag.index("cargo test --locked"), add_tag.index("--require-clean"))
        self.assertLess(add_tag.index("cargo test --locked"), add_tag.index("git push"))
        self.assertLess(add_tag.index("cargo test --locked"), add_tag.index("git tag -a"))
        # release tests the bumped tree before committing, pushing, and tagging it.
        self.assertLess(release.index("cargo test --locked"), release.index("git commit -am"))
        self.assertLess(release.index("cargo test --locked"), release.index("git push"))
        self.assertLess(release.index("cargo test --locked"), release.index("git tag -a"))


def _evaluate_condition(condition: str, results: dict[str, str], promoted: str) -> bool:
    """Evaluate the small GitHub expression subset used by release.yml job conditions."""
    expression = condition.strip().removeprefix("${{").removesuffix("}}").strip()
    expression = expression.replace("!cancelled()", "True")
    expression = re.sub(
        r"needs\.(verify-tag|verify-ci|promote|candidate)\.result == '(\w+)'",
        lambda m: repr(results[m.group(1)] == m.group(2)),
        expression,
    )
    expression = re.sub(
        r"needs\.promote\.outputs\.promoted (==|!=) 'true'",
        lambda m: repr((promoted == "true") == (m.group(1) == "==")),
        expression,
    )
    expression = expression.replace("&&", " and ").replace("||", " or ")
    assert re.fullmatch(r"[\sA-Za-z()]*", expression), expression
    return bool(eval(expression, {"__builtins__": {}}, {"True": True, "False": False}))  # noqa: S307


class ReleaseCiGateValidationTests(unittest.TestCase):
    """Private candidate work may overlap CI, which gates public release."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.workflow = (
            SCRIPT.parents[1] / ".github/workflows/release.yml"
        ).read_text(encoding="utf-8")
        cls.jobs = CHECK_PACKAGE_METADATA.parse_yaml_document(cls.workflow)["jobs"]

    def errors(self, workflow: str) -> list[str]:
        return CHECK_PACKAGE_METADATA.validate_release_ci_gate(workflow)

    def test_checked_in_release_workflow_is_gated_on_ci(self) -> None:
        self.assertEqual([], self.errors(self.workflow))

    def test_candidates_and_ci_depend_on_verify_tag(self) -> None:
        def closure(name: str) -> set[str]:
            needs = self.jobs[name].get("needs", [])
            needs = [needs] if isinstance(needs, str) else needs
            found = set(needs)
            for need in needs:
                found |= closure(need)
            return found

        self.assertEqual("verify-tag", next(iter(self.jobs)))
        self.assertNotIn("needs", self.jobs["verify-tag"])
        for name in self.jobs:
            if name == "verify-tag":
                continue
            with self.subTest(job=name):
                self.assertIn("verify-tag", closure(name))
                if name != "publish-release":
                    self.assertNotIn("verify-ci", closure(name))
        self.assertIn("verify-ci", self.jobs["publish-release"]["needs"])

    def test_publish_release_declares_the_release_environment(self) -> None:
        self.assertEqual("release", self.jobs["publish-release"]["environment"])

    def test_verify_ci_checks_ci_success_and_main_ancestry_with_read_only_token(self) -> None:
        gate = self.jobs["verify-ci"]
        self.assertEqual(
            {"actions": "read", "checks": "read", "contents": "read"},
            gate["permissions"],
        )
        self.assertIsInstance(gate["timeout-minutes"], int)
        steps = "\n".join(str(step.get("run", "")) for step in gate["steps"])
        tag_steps = "\n".join(
            str(step.get("run", "")) for step in self.jobs["verify-tag"]["steps"]
        )
        self.assertIn('git merge-base --is-ancestor "$GITHUB_SHA" origin/main', tag_steps)
        self.assertIn("python3 scripts/verify_release_ci.py", steps)

    def test_verify_ci_requires_only_ancestry_and_the_candidate_path(self) -> None:
        required = ["verify-tag", "promote", "candidate"]
        self.assertCountEqual(required, self.jobs["verify-ci"]["needs"])
        current = "needs: [" + ", ".join(required) + "]\n    if:"
        invalid_needs = (
            [need for need in required if need != removed] for removed in required
        )
        for needs in (*invalid_needs, [*required, "package-metadata"], [*required, "promote"]):
            with self.subTest(needs=needs):
                workflow = self.workflow.replace(
                    current, "needs: [" + ", ".join(needs) + "]\n    if:", 1
                )
                self.assertNotEqual(self.workflow, workflow)
                self.assertTrue(
                    any("verify-ci must depend exactly" in error for error in self.errors(workflow))
                )

    def test_missing_verify_ci_job_is_rejected(self) -> None:
        workflow = self.workflow.replace("  verify-ci:\n", "  unrelated-gate:\n", 1)

        errors = self.errors(workflow)

        self.assertTrue(any("verify-ci job" in error for error in errors))

    def test_promote_without_the_gate_is_rejected(self) -> None:
        workflow = self.workflow.replace(
            "    name: Promote a verified release candidate\n    needs: verify-tag\n",
            "    name: Promote a verified release candidate\n",
            1,
        )
        self.assertNotEqual(self.workflow, workflow)

        errors = self.errors(workflow)

        self.assertTrue(
            any("job promote must depend on verify-tag" in error for error in errors)
        )

    def test_publish_release_without_direct_gate_or_environment_is_rejected(self) -> None:
        workflow = self.workflow.replace(
            "needs: [verify-tag, promote, candidate, verify-ci]",
            "needs: [verify-tag, promote, candidate]",
            1,
        ).replace("    environment: release\n", "", 1)
        self.assertNotEqual(self.workflow, workflow)

        errors = self.errors(workflow)

        self.assertTrue(any("directly need verify-ci" in error for error in errors))
        self.assertTrue(any("'release' environment" in error for error in errors))
        self.assertTrue(
            any("missing=" in error and "verify-ci" in error
                for error in CHECK_PACKAGE_METADATA.validate_release_workflow(workflow))
        )

    def test_jobs_that_run_after_a_failed_gate_are_rejected(self) -> None:
        for job, expected in (
            ("promote", "promote must need only verify-tag"),
            ("verify-ci", "verify-ci must depend exactly"),
            ("publish-release", "publish-release must run only after CI"),
            ("candidate", "candidate must need verify-tag and promote"),
        ):
            with self.subTest(job=job):
                cut = self.workflow.index(f"\n  {job}:")
                head, tail = self.workflow[:cut], self.workflow[cut:]
                # Drop any existing condition and replace it by `always()`.
                tail = re.sub(r"\n    if: .*", "", tail, count=1)
                tail = tail.replace(f"  {job}:\n", f"  {job}:\n    if: always()\n", 1)
                self.assertTrue(any(expected in error for error in self.errors(head + tail)))

    def test_conditions_never_publish_a_failed_or_cancelled_candidate(self) -> None:
        candidate = self.jobs["candidate"]["if"]
        verify = self.jobs["verify-ci"]["if"]
        publish = self.jobs["publish-release"]["if"]
        states = ("success", "failure", "cancelled", "skipped")
        for tag in states:
            for promote in states:
                for promoted in ("true", "", "false"):
                    for built in states:
                        for ci in states:
                            results = {
                                "verify-tag": tag, "promote": promote,
                                "candidate": built, "verify-ci": ci,
                            }
                            # `promoted` is only ever set by a successful promote job.
                            if promote != "success" and promoted == "true":
                                continue
                            allowed = _evaluate_condition(publish, results, promoted)
                            usable = promote == "success" and promoted == "true" or built == "success"
                            self.assertEqual(
                                allowed, tag == "success" and ci == "success" and usable,
                                (results, promoted),
                            )
                            self.assertEqual(
                                _evaluate_condition(verify, results, promoted),
                                tag == "success" and usable,
                                (results, promoted),
                            )
                            self.assertEqual(
                                _evaluate_condition(candidate, results, promoted),
                                tag == "success" and promoted != "true",
                                (results, promoted),
                            )

    def test_publish_condition_regressions_are_rejected(self) -> None:
        for old, new in (
            ("needs.verify-ci.result == 'success' && ", ""),
            ("|| needs.candidate.result == 'success'", "|| needs.candidate.result != 'skipped'"),
            ("!cancelled() && needs.verify-tag", "needs.verify-tag"),
            ("needs.promote.outputs.promoted == 'true') ||", "needs.promote.outputs.promoted != 'false') ||"),
        ):
            with self.subTest(old=old):
                cut = self.workflow.index("\n  publish-release:")
                head, tail = self.workflow[:cut], self.workflow[cut:]
                self.assertIn(old, tail)
                self.assertTrue(any(
                    "publish-release must run only after CI" in error
                    for error in self.errors(head + tail.replace(old, new, 1))
                ))

    def test_promote_must_mark_only_after_the_verified_upload(self) -> None:
        for old, new in (
            ("        if: steps.promote.outputs.verified == 'true'\n        run:", "        run:"),
            ("promoted: ${{ steps.mark.outputs.promoted }}", "promoted: ${{ steps.promote.outputs.verified }}"),
            ("        if: steps.promote.outputs.verified == 'true'\n        uses: actions/upload-artifact@",
             "        uses: actions/upload-artifact@"),
        ):
            with self.subTest(old=old[:50]):
                self.assertIn(old, self.workflow)
                self.assertTrue(
                    any("promote must" in error for error in self.errors(self.workflow.replace(old, new, 1)))
                )

    def test_verify_ci_without_ancestry_check_or_extra_permission_is_rejected(self) -> None:
        workflow = self.workflow.replace(
            'merge-base --is-ancestor "$GITHUB_SHA" origin/main', "true", 1
        ).replace("      checks: read\n", "      checks: write\n", 1)

        errors = self.errors(workflow)

        self.assertTrue(any("ancestry" in error for error in errors))
        self.assertTrue(any("permissions must be exactly" in error for error in errors))

    def test_only_the_candidate_call_may_grant_attestation_permissions(self) -> None:
        workflow = self.workflow.replace(
            "      attestations: write\n      contents: read\n      id-token: write\n    uses:",
            "      attestations: write\n      contents: write\n      id-token: write\n    uses:",
            1,
        )
        self.assertNotEqual(self.workflow, workflow)
        self.assertTrue(any("candidate permissions must be exactly" in error for error in self.errors(workflow)))
        workflow = self.workflow.replace("  verify-tag:\n", "  verify-tag:\n    environment: release\n", 1)
        self.assertTrue(any("verify-tag must stay read-only" in error for error in self.errors(workflow)))

    def test_release_downloads_cannot_read_another_run(self) -> None:
        workflow = self.workflow.replace(
            "          name: release-set\n          path: private-publish\n",
            "          name: release-set\n          path: private-publish\n          run-id: 123\n",
            1,
        )
        self.assertNotEqual(self.workflow, workflow)
        self.assertTrue(any("same-run artifacts" in error for error in self.errors(workflow)))

    def test_release_uploads_support_same_run_retries(self) -> None:
        candidate = CHECK_PACKAGE_METADATA.parse_yaml_document(
            (SCRIPT.parents[1] / ".github/workflows/release-candidate.yml").read_text(encoding="utf-8")
        )["jobs"]
        for jobs in (self.jobs, candidate):
            for job in jobs.values():
                for step in job.get("steps", []):
                    if step.get("uses", "").startswith("actions/upload-artifact@"):
                        with self.subTest(artifact=step["with"]["name"]):
                            self.assertEqual(30, step["with"]["retention-days"])
                            self.assertIs(True, step["with"]["overwrite"])


class CandidateWorkflowValidationTests(unittest.TestCase):
    """The reusable candidate workflow builds, smokes and attests but never publishes."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.workflow = (
            SCRIPT.parents[1] / ".github/workflows/release-candidate.yml"
        ).read_text(encoding="utf-8")

    def errors(self, workflow: str) -> list[str]:
        return CHECK_PACKAGE_METADATA.validate_workflow(workflow, "mini-agent")

    def assertRejected(self, old: str, new: str, expected: str, *, count: int = 1) -> None:
        self.assertIn(old, self.workflow)
        errors = self.errors(self.workflow.replace(old, new, count))
        self.assertTrue(any(expected in error for error in errors), errors)

    def test_checked_in_candidate_workflow_is_accepted(self) -> None:
        self.assertEqual([], self.errors(self.workflow))

    def test_triggers_are_dispatch_without_inputs_and_workflow_call_only(self) -> None:
        self.assertRejected(
            "on:\n  workflow_dispatch:\n", "on:\n  push:\n  workflow_dispatch:\n", "workflow_call"
        )
        self.assertRejected(
            "  workflow_dispatch:\n", "  workflow_dispatch:\n    inputs:\n      x:\n        type: string\n",
            "workflow_call",
        )

    def test_intel_archive_smoke_and_vsix_stay_on_the_native_intel_runner(self) -> None:
        self.assertRejected(
            "          - os: macos-15-intel\n            target: x86_64-apple-darwin",
            "          - os: macos-latest\n            target: x86_64-apple-darwin",
            "native-smoke",
        )
        self.assertRejected(
            "          - os: macos-15-intel\n            rust-target: x86_64-apple-darwin",
            "          - os: macos-latest\n            rust-target: x86_64-apple-darwin",
            "matching executable",
        )

    def test_intel_binary_is_cross_compiled_and_never_executed_on_the_arm_builder(self) -> None:
        cut = self.workflow.index("\n  build-macos-intel:")
        end = self.workflow.index("\n  musl-git:")
        job = self.workflow[cut:end]
        for old, new in (
            ("runs-on: macos-latest", f"runs-on: macos-15-intel"),
            ("--arch x86_64 --max-min-os 10.12", "--arch x86_64 --max-min-os 99.0"),
            ("MINI_AGENT_GIT_RUNTIME_BUNDLE=$relative", "MINI_AGENT_GIT_RUNTIME_BUNDLE=none"),
            ("needs: [package-metadata, macos-git]", "needs: [package-metadata]"),
        ):
            with self.subTest(old=old):
                self.assertIn(old, job)
                mutated = self.workflow[:cut] + job.replace(old, new, 1) + self.workflow[end:]
                self.assertTrue(any("build-macos-intel" in error for error in self.errors(mutated)))
        executing = job.replace(
            "      - name: Package", '      - name: Run\n        run: target/release/mini-agent --version\n      - name: Package', 1
        )
        self.assertNotEqual(job, executing)
        mutated = self.workflow[:cut] + executing + self.workflow[end:]
        self.assertTrue(any("without executing the binary" in error for error in self.errors(mutated)))

    def test_native_git_job_is_the_only_job_on_the_slow_runner_besides_smoke_and_vsix(self) -> None:
        for job in ("build", "build-static", "build-windows"):
            cut = self.workflow.index(f"\n  {job}:")
            end = re.compile(r"\n  [a-z-]+:\n").search(self.workflow, cut + 5).start()
            mutated = self.workflow[:cut] + self.workflow[cut:end].replace(
                "runs-on: ", "runs-on: macos-15-intel # ", 1
            ) + self.workflow[end:]
            with self.subTest(job=job):
                self.assertTrue(any("slow macos-15-intel runner" in error for error in self.errors(mutated)))
        self.assertRejected('MACOSX_DEPLOYMENT_TARGET: "15.0"', 'MACOSX_DEPLOYMENT_TARGET: "26.0"', "macos-git")

    def test_attestation_is_dispatch_from_main_only_and_covers_only_the_manifest(self) -> None:
        self.assertRejected(
            "if: ${{ github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main' }}",
            "if: ${{ github.event_name == 'workflow_dispatch' }}",
            "attest-manifest must run only after assemble",
        )
        self.assertRejected(
            "subject-path: attest-input/candidate-manifest.json",
            "subject-path: attest-input/*",
            "only candidate-manifest.json",
        )
        # A second job gaining the signing permissions is rejected.
        cut = self.workflow.index("\n  assemble:")
        mutated = self.workflow[:cut] + self.workflow[cut:].replace(
            "  assemble:\n", "  assemble:\n    permissions:\n      id-token: write\n", 1
        )
        self.assertTrue(any("must not set its own permissions" in error for error in self.errors(mutated)))

    def test_assemble_needs_every_smoke_vsix_and_msi_job(self) -> None:
        cut = self.workflow.index("\n  assemble:")
        head, tail = self.workflow[:cut], self.workflow[cut:]
        needs = re.search(r"\n    needs: \[([^\]]*)\]", tail)
        self.assertIsNotNone(needs)
        for removed in ("archive-smoke", "vscode-vsix", "vscode-candidates", "windows-msi", "windows-installer"):
            with self.subTest(removed=removed):
                kept = ", ".join(n for n in needs.group(1).split(", ") if n != removed)
                mutated = head + tail.replace(needs.group(0), f"\n    needs: [{kept}]", 1)
                self.assertTrue(any("assemble must need every smoke" in error for error in self.errors(mutated)))
        self.assertRejected("  assemble:\n", "  assemble:\n    if: always()\n", "must run unconditionally")

    def test_candidates_serialise_per_commit_without_cancelling(self) -> None:
        self.assertRejected("cancel-in-progress: false", "cancel-in-progress: true", "without cancelling")

    def test_candidate_never_reads_another_run_or_ref(self) -> None:
        self.assertRejected(
            "          pattern: archives-${{ matrix.target }}*\n",
            "          pattern: archives-${{ matrix.target }}*\n          run-id: 1\n",
            "same-run artifacts",
        )

    def test_candidate_jobs_have_no_publication_surface(self) -> None:
        self.assertRejected("  package-metadata:\n", "  package-metadata:\n    environment: release\n", "read-only and private")
        for forbidden in ("gh release", "contents: write"):
            self.assertNotIn(forbidden, self.workflow)

    def test_pretag_candidate_labels_the_source_with_the_cargo_derived_tag(self) -> None:
        self.assertNotIn("${{ github.ref_name }}", self.workflow)
        self.assertRejected(
            '"$RELEASE_TAG" . HEAD --allow-pretag-release', '"$GITHUB_REF_NAME" . HEAD --allow-pretag-release',
            "Corresponding Source",
        )


class ReleaseIdentityValidationTests(unittest.TestCase):
    def test_matching_stable_tag_is_accepted(self) -> None:
        self.assertEqual(
            [],
            CHECK_PACKAGE_METADATA.validate_release_identity(
                version="1.7.2", ref_type="tag", release_tag="v1.7.2"
            ),
        )

    def test_matching_prerelease_tag_is_accepted(self) -> None:
        self.assertEqual(
            [],
            CHECK_PACKAGE_METADATA.validate_release_identity(
                version="2.0.0-rc.1", ref_type="tag", release_tag="v2.0.0-rc.1"
            ),
        )

    def test_version_mismatch_is_rejected(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_identity(
            version="1.7.2", ref_type="tag", release_tag="v1.7.3"
        )

        self.assertTrue(
            any("does not match Cargo package version" in error for error in errors)
        )

    def test_branch_ref_is_rejected(self) -> None:
        errors = CHECK_PACKAGE_METADATA.validate_release_identity(
            version="1.7.2", ref_type="branch", release_tag="main"
        )

        self.assertTrue(any("tag ref" in error for error in errors))

    def test_malformed_tag_is_rejected(self) -> None:
        for release_tag in ("1.7.2", "v1.7", "v01.7.2", "v1.7.2-"):
            with self.subTest(release_tag=release_tag):
                errors = CHECK_PACKAGE_METADATA.validate_release_identity(
                    version="1.7.2", ref_type="tag", release_tag=release_tag
                )
                self.assertTrue(any("valid release tag" in error for error in errors))


class CleanTrackedWorktreeValidationTests(unittest.TestCase):
    def test_modified_or_staged_release_metadata_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--quiet"], cwd=root, check=True)
            subprocess.run(
                ["git", "config", "user.email", "release-test@example.invalid"],
                cwd=root,
                check=True,
            )
            subprocess.run(
                ["git", "config", "user.name", "Release Test"],
                cwd=root,
                check=True,
            )
            metadata = root / "Cargo.toml"
            metadata.write_text('version = "1.7.2"\n', encoding="utf-8")
            subprocess.run(["git", "add", "Cargo.toml"], cwd=root, check=True)
            subprocess.run(
                ["git", "commit", "--quiet", "-m", "baseline"],
                cwd=root,
                check=True,
            )

            self.assertEqual(
                [], CHECK_PACKAGE_METADATA.validate_clean_tracked_worktree(root)
            )

            metadata.write_text('version = "1.7.3"\n', encoding="utf-8")
            unstaged_errors = (
                CHECK_PACKAGE_METADATA.validate_clean_tracked_worktree(root)
            )
            self.assertTrue(
                any("working tree is dirty" in error for error in unstaged_errors)
            )

            subprocess.run(["git", "add", "Cargo.toml"], cwd=root, check=True)
            staged_errors = (
                CHECK_PACKAGE_METADATA.validate_clean_tracked_worktree(root)
            )
            self.assertTrue(any("index is dirty" in error for error in staged_errors))


class RepositoryCoordinateValidationTests(unittest.TestCase):
    def test_default_scan_ignores_untracked_local_files(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--quiet"], cwd=root, check=True)
            tracked = root / "install.sh"
            tracked.write_text(
                "https://github.com/sebahrens/mini-agent/releases/latest",
                encoding="utf-8",
            )
            subprocess.run(["git", "add", "install.sh"], cwd=root, check=True)
            local_plan = root / "docs/plans/historical.md"
            local_plan.parent.mkdir(parents=True)
            local_plan.write_text(
                "https://github.com/" + "gi-" + "dellav/zerostack",
                encoding="utf-8",
            )

            self.assertEqual(
                [], CHECK_PACKAGE_METADATA.validate_stale_coordinates(root)
            )

    def test_stale_active_coordinate_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / "install.sh"
            path.write_text(
                "https://github.com/" + "gi-" + "dellav/zerostack/releases/latest",
                encoding="utf-8",
            )

            errors = CHECK_PACKAGE_METADATA.validate_stale_coordinates(
                root, ["install.sh"]
            )

            self.assertEqual(1, len(errors))
            self.assertIn("stale active coordinate", errors[0])

    def test_checked_in_release_fragments_are_assigned_to_their_owners(self) -> None:
        repository = SCRIPT.parents[1]

        self.assertEqual(
            [],
            CHECK_PACKAGE_METADATA.validate_file_fragments(
                repository, "mini-agent"
            ),
        )

    def test_default_agent_skills_feature_cannot_disappear_from_release_readme(self) -> None:
        repository = SCRIPT.parents[1]
        read_text = Path.read_text

        for feature in ["agent-skills", "lsp", "hooks", "multimodal", "advisor"]:
            with self.subTest(feature=feature):
                def missing_default_feature(path: Path, *args, **kwargs) -> str:
                    text = read_text(path, *args, **kwargs)
                    if path == repository / "README.md":
                        start = text.index("The default build enables")
                        end = text.index("Learned-skill storage", start)
                        paragraph = text[start:end]
                        self.assertIn(f"`{feature}`", paragraph)
                        return text[:start] + paragraph.replace(f"`{feature}`", "", 1) + text[end:]
                    return text

                with mock.patch.object(Path, "read_text", missing_default_feature):
                    errors = CHECK_PACKAGE_METADATA.validate_file_fragments(repository, "mini-agent")

                self.assertEqual(1, len(errors))
                self.assertIn("README.md is missing required text", errors[0])
                self.assertIn(f"`{feature}`", errors[0])

    def test_exact_build_guard_rejects_missing_path_dependencies_or_traversal(self) -> None:
        repository = SCRIPT.parents[1]
        read_text = Path.read_text
        for fragment in (
            '"patched-deps/rig-core"',
            '"patched-deps/google-cloud-auth"',
            '"patched-deps/crossterm"',
            'for dependency in PATH_DEPENDENCIES',
            'files.push(dependency.join("Cargo.toml"))',
            'dependency.join("build.rs")',
            'collect_directory(&dependency.join("src"), &mut files, true)',
        ):
            with self.subTest(fragment=fragment):
                def missing_build_input(path: Path, *args, **kwargs) -> str:
                    text = read_text(path, *args, **kwargs)
                    if path == repository / "build_inputs.rs":
                        self.assertIn(fragment, text)
                        return text.replace(fragment, "", 1)
                    return text

                with mock.patch.object(Path, "read_text", missing_build_input):
                    errors = CHECK_PACKAGE_METADATA.validate_file_fragments(
                        repository, "mini-agent"
                    )

                self.assertEqual(1, len(errors))
                self.assertIn("build_inputs.rs is missing required text", errors[0])
                self.assertIn(fragment, errors[0])

    def test_checked_in_package_recipes_install_compliance_documents(self) -> None:
        self.assertEqual(
            [],
            CHECK_PACKAGE_METADATA.validate_distribution_notice_installs(
                SCRIPT.parents[1]
            ),
        )

    def test_every_package_recipe_must_install_the_third_party_inventory(self) -> None:
        for relative, fragments in (
            CHECK_PACKAGE_METADATA.DISTRIBUTION_NOTICE_FRAGMENTS.items()
        ):
            with self.subTest(relative=relative):
                self.assertTrue(
                    any("THIRD_PARTY_LICENSES" in fragment for fragment in fragments)
                )

    def test_notice_without_quickjs_attribution_is_rejected(self) -> None:
        repository = SCRIPT.parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copytree(
                repository,
                root / "repository",
                ignore=shutil.ignore_patterns(
                    ".git", "target", "node_modules", "spike", ".beads", ".claude"
                ),
            )
            copy = root / "repository"
            notice = copy / "NOTICE"
            notice.write_text(
                notice.read_text(encoding="utf-8").replace(
                    "Copyright (c) 2017-2026 Fabrice Bellard", "", 1
                ),
                encoding="utf-8",
            )

            errors = CHECK_PACKAGE_METADATA.validate_file_fragments(copy, "mini-agent")

        self.assertEqual(
            ["NOTICE is missing required text 'Copyright (c) 2017-2026 Fabrice Bellard'"],
            errors,
        )

    def test_each_package_recipe_compliance_install_is_fail_closed(self) -> None:
        repository = SCRIPT.parents[1]
        for relative, fragments in (
            CHECK_PACKAGE_METADATA.DISTRIBUTION_NOTICE_FRAGMENTS.items()
        ):
            for fragment in fragments:
                with self.subTest(relative=relative, fragment=fragment):
                    with tempfile.TemporaryDirectory() as directory:
                        root = Path(directory)
                        for source_relative in (
                            CHECK_PACKAGE_METADATA.DISTRIBUTION_NOTICE_FRAGMENTS
                        ):
                            source = repository / source_relative
                            destination = root / source_relative
                            destination.parent.mkdir(parents=True, exist_ok=True)
                            shutil.copy(source, destination)
                        path = root / relative
                        path.write_text(
                            path.read_text(encoding="utf-8").replace(fragment, "", 1),
                            encoding="utf-8",
                        )

                        errors = (
                            CHECK_PACKAGE_METADATA.validate_distribution_notice_installs(
                                root
                            )
                        )

                        self.assertTrue(
                            any(relative in error and fragment in error for error in errors)
                        )

    def test_checked_in_aur_srcinfo_matches_pkgbuild(self) -> None:
        self.assertEqual(
            [],
            CHECK_PACKAGE_METADATA.validate_aur_srcinfo_checksums(SCRIPT.parents[1]),
        )

    def test_stale_aur_srcinfo_checksum_is_rejected(self) -> None:
        repository = SCRIPT.parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            destination = root / "packaging/aur"
            destination.mkdir(parents=True)
            shutil.copy(repository / "packaging/aur/PKGBUILD", destination)
            shutil.copy(repository / "packaging/aur/.SRCINFO", destination)
            srcinfo = destination / ".SRCINFO"
            text = srcinfo.read_text(encoding="utf-8")
            first_digest = CHECK_PACKAGE_METADATA.SHA256_DIGEST.search(text)
            assert first_digest is not None
            srcinfo.write_text(
                text.replace(first_digest.group(0), "f" * 64, 1),
                encoding="utf-8",
            )

            errors = CHECK_PACKAGE_METADATA.validate_aur_srcinfo_checksums(root)

            self.assertTrue(any("checksums must match" in error for error in errors))


class LinuxSandboxPrerequisiteValidationTests(unittest.TestCase):
    def _copy_aur(self, root: Path) -> Path:
        repository = SCRIPT.parents[1]
        destination = root / "packaging/aur"
        destination.mkdir(parents=True)
        shutil.copy(repository / "packaging/aur/PKGBUILD", destination)
        shutil.copy(repository / "packaging/aur/.SRCINFO", destination)
        return destination

    def test_checked_in_pkgbuild_declares_bubblewrap_optdepend(self) -> None:
        self.assertEqual(
            [],
            CHECK_PACKAGE_METADATA.validate_linux_sandbox_prerequisites(
                SCRIPT.parents[1]
            ),
        )
        pkgbuild = (SCRIPT.parents[1] / "packaging/aur/PKGBUILD").read_text(
            encoding="utf-8"
        )
        self.assertIn(
            "optdepends=('bubblewrap: default sandbox and JS runtime')", pkgbuild
        )

    def test_missing_pkgbuild_optdepend_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            destination = self._copy_aur(Path(directory))
            pkgbuild = destination / "PKGBUILD"
            text = pkgbuild.read_text(encoding="utf-8")
            pkgbuild.write_text(
                "\n".join(
                    line
                    for line in text.splitlines()
                    if not line.startswith("optdepends=")
                )
                + "\n",
                encoding="utf-8",
            )

            errors = CHECK_PACKAGE_METADATA.validate_linux_sandbox_prerequisites(
                Path(directory)
            )

            self.assertTrue(
                any("must declare optdepends" in error for error in errors), errors
            )

    def test_srcinfo_optdepends_must_match_pkgbuild(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            destination = self._copy_aur(Path(directory))
            srcinfo = destination / ".SRCINFO"
            text = srcinfo.read_text(encoding="utf-8")
            srcinfo.write_text(
                "".join(
                    line
                    for line in text.splitlines(keepends=True)
                    if "optdepends = " not in line
                ),
                encoding="utf-8",
            )

            errors = CHECK_PACKAGE_METADATA.validate_linux_sandbox_prerequisites(
                Path(directory)
            )

            self.assertIn(
                "packaging/aur/.SRCINFO optdepends must match PKGBUILD", errors
            )

    def test_bubblewrap_as_hard_dependency_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            destination = self._copy_aur(Path(directory))
            pkgbuild = destination / "PKGBUILD"
            text = pkgbuild.read_text(encoding="utf-8")
            pkgbuild.write_text(
                text.replace("\ndepends=()\n", "\ndepends=('bubblewrap')\n", 1),
                encoding="utf-8",
            )

            errors = CHECK_PACKAGE_METADATA.validate_linux_sandbox_prerequisites(
                Path(directory)
            )

            self.assertTrue(
                any("keep bubblewrap optional" in error for error in errors), errors
            )


class ReleaseDigestValidationTests(unittest.TestCase):
    PREVIOUS_TAG = "v1.7.2"
    PREVIOUS_DIGEST = (
        "d0bae6b5b7813f4a4fe1aebf1ee5aeaac97e64698781a16cd00728c3d14f3f97"
    )
    LICENSE = CHECK_PACKAGE_METADATA.CANONICAL_GPL3_LICENSE_SHA256

    def write_recipes(self, root: Path, digest: str) -> None:
        recipes = {
            "packaging/homebrew/zerostack.rb": (
                '  url "https://github.com/sebahrens/mini-agent/releases/download/v1.8.0/x.tar.gz"\n'
                f'  sha256 "{digest}"\n'
            ),
            "packaging/aur/PKGBUILD": (
                f"sha256sums_x86_64=('{digest}' '{self.LICENSE}')\n"
            ),
            "packaging/aur/.SRCINFO": (
                f"\tsha256sums_x86_64 = {digest}\n"
                f"\tsha256sums_x86_64 = {self.LICENSE}\n"
            ),
            "packaging/conda/zerostack-bin/meta.yaml": (
                f"    sha256: {digest}\n    sha256: {self.LICENSE}\n"
            ),
            "packaging/conda/zerostack/meta.yaml": f"  sha256: {digest}\n",
        }
        for relative, text in recipes.items():
            path = root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")

    def test_license_digest_is_not_a_release_digest(self) -> None:
        self.assertEqual(
            ["a" * 64],
            CHECK_PACKAGE_METADATA.recipe_release_digests(
                f"sha256 {'a' * 64}\nsha256 {self.LICENSE}\n"
            ),
        )

    def test_digest_copied_from_previous_release_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_recipes(root, self.PREVIOUS_DIGEST)

            errors = CHECK_PACKAGE_METADATA.validate_release_digests(
                root,
                "1.8.0",
                previous=(self.PREVIOUS_TAG, {self.PREVIOUS_DIGEST, self.LICENSE}),
            )

            self.assertEqual(5, len(errors), errors)
            self.assertTrue(
                all("recorded for v1.7.2" in error for error in errors), errors
            )

    def test_placeholder_is_allowed_before_post_release_only(self) -> None:
        placeholder = CHECK_PACKAGE_METADATA.RELEASE_DIGEST_PLACEHOLDER
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_recipes(root, placeholder)
            previous = (self.PREVIOUS_TAG, {self.PREVIOUS_DIGEST, placeholder})

            self.assertEqual(
                [],
                CHECK_PACKAGE_METADATA.validate_release_digests(
                    root, "1.8.0", previous=previous
                ),
            )
            errors = CHECK_PACKAGE_METADATA.validate_release_digests(
                root, "1.8.0", previous=previous, require_release_digests=True
            )
            self.assertEqual(5, len(errors), errors)
            self.assertTrue(
                all("just post-release" in error for error in errors), errors
            )

    def test_fresh_release_digests_are_accepted(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_recipes(root, "b" * 64)

            self.assertEqual(
                [],
                CHECK_PACKAGE_METADATA.validate_release_digests(
                    root,
                    "1.8.0",
                    previous=(self.PREVIOUS_TAG, {self.PREVIOUS_DIGEST}),
                    require_release_digests=True,
                ),
            )

    def test_previous_tag_lookup_ignores_current_and_newer_tags(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--quiet"], cwd=root, check=True)
            for key, value in (
                ("user.email", "release-test@example.invalid"),
                ("user.name", "Release Test"),
            ):
                subprocess.run(["git", "config", key, value], cwd=root, check=True)
            recipe = root / "packaging/conda/zerostack/meta.yaml"
            recipe.parent.mkdir(parents=True)
            for tag, digest in (("v1.7.2", "c" * 64), ("v1.7.3-rc.1", "e" * 64), ("v1.8.0", "d" * 64)):
                recipe.write_text(f"  sha256: {digest}\n", encoding="utf-8")
                subprocess.run(["git", "add", "-A"], cwd=root, check=True)
                subprocess.run(
                    ["git", "commit", "--quiet", "-m", tag], cwd=root, check=True
                )
                subprocess.run(["git", "tag", tag], cwd=root, check=True)

            previous_tag, digests = CHECK_PACKAGE_METADATA.previous_release_digests(
                root, "1.8.0"
            )

            self.assertEqual("v1.7.2", previous_tag)
            self.assertEqual({"c" * 64}, digests)

    def test_checked_in_recipes_carry_no_previous_release_digest(self) -> None:
        repository = SCRIPT.parents[1]
        version = tomllib.loads(
            (repository / "Cargo.toml").read_text(encoding="utf-8")
        )["package"]["version"]

        self.assertEqual(
            [],
            CHECK_PACKAGE_METADATA.validate_release_digests(repository, version),
        )


class VersionLiteralValidationTests(unittest.TestCase):
    VERSION_FILES = (
        "packaging/aur/PKGBUILD",
        "packaging/aur/.SRCINFO",
        "packaging/conda/zerostack/meta.yaml",
        "packaging/conda/zerostack-bin/meta.yaml",
        "packaging/homebrew/zerostack.rb",
        "editors/vscode/package.json",
        "editors/vscode/package-lock.json",
        "editors/vscode/SOURCE.md",
        "packaging/windows/README.md",
        "docs/acp-registry.json",
        "README.md",
    )

    def copy_version_files(self, root: Path) -> None:
        repository = SCRIPT.parents[1]
        for relative in self.VERSION_FILES:
            destination = root / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(repository / relative, destination)

    def test_checked_in_version_literals_match_cargo(self) -> None:
        repository = SCRIPT.parents[1]
        version = tomllib.loads(
            (repository / "Cargo.toml").read_text(encoding="utf-8")
        )["package"]["version"]

        self.assertEqual(
            [], CHECK_PACKAGE_METADATA.validate_versions(repository, version)
        )

    def test_prerelease_version_sync_keeps_stable_recipes_and_numeric_msi_version(self) -> None:
        version = "2.0.0-rc.1"
        repository = SCRIPT.parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.copy_version_files(root)
            (root / "Cargo.toml").write_text(
                f'[package]\nversion = "{version}"\n', encoding="utf-8"
            )
            scripts = root / "scripts"
            scripts.mkdir()
            script = scripts / "sync-version.sh"
            shutil.copy(repository / "scripts" / script.name, script)
            subprocess.run(["bash", str(script)], check=True, capture_output=True)
            self.assertEqual([], CHECK_PACKAGE_METADATA.validate_versions(root, version))
            self.assertIn(
                "pkgver=2.0.0\n", (root / "packaging/aur/PKGBUILD").read_text()
            )
            self.assertIn(
                "-p:ProductVersion=2.0.0 ", (root / "packaging/windows/README.md").read_text()
            )
            self.assertEqual(
                version, json.loads((root / "editors/vscode/package.json").read_text())["version"]
            )

    def test_every_version_bearing_file_is_checked(self) -> None:
        repository = SCRIPT.parents[1]
        version = tomllib.loads(
            (repository / "Cargo.toml").read_text(encoding="utf-8")
        )["package"]["version"]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.copy_version_files(root)
            for relative in self.VERSION_FILES:
                with self.subTest(relative=relative):
                    path = root / relative
                    original = path.read_text(encoding="utf-8")
                    path.write_text(
                        original.replace(version, "0.0.1"), encoding="utf-8"
                    )
                    errors = CHECK_PACKAGE_METADATA.validate_versions(root, version)
                    self.assertTrue(
                        any(relative in error for error in errors), errors
                    )
                    path.write_text(original, encoding="utf-8")

    def test_protocol_version_in_registry_is_not_the_agent_version(self) -> None:
        registry = json.loads(
            (SCRIPT.parents[1] / "docs/acp-registry.json").read_text(
                encoding="utf-8"
            )
        )

        self.assertNotEqual(
            registry["agent"]["version"], registry["agent"]["protocol"]["version"]
        )


class ReleaseChecksumUpdateTests(unittest.TestCase):
    def test_http_failure_does_not_mutate_package_metadata(self) -> None:
        repository = SCRIPT.parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            (root / "packaging/aur").mkdir(parents=True)
            shutil.copy(repository / "Cargo.toml", root / "Cargo.toml")
            shutil.copy(
                repository / "scripts/update-release-checksums.sh",
                root / "scripts/update-release-checksums.sh",
            )
            package = root / "packaging/aur/PKGBUILD"
            package.write_text("unchanged\n", encoding="utf-8")

            stub_bin = root / "stub-bin"
            stub_bin.mkdir()
            curl = stub_bin / "curl"
            curl.write_text(
                "#!/bin/sh\nprintf 'not found\\n' >&2\nexit 22\n",
                encoding="utf-8",
            )
            curl.chmod(0o755)
            env = os.environ.copy()
            env["PATH"] = f"{stub_bin}:{env['PATH']}"

            result = subprocess.run(
                ["bash", str(root / "scripts/update-release-checksums.sh"), "aur"],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
            )

            self.assertNotEqual(0, result.returncode)
            self.assertEqual("unchanged\n", package.read_text(encoding="utf-8"))

    def test_all_downloads_succeed_before_portable_recipe_updates(self) -> None:
        repository = SCRIPT.parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            shutil.copy(repository / "Cargo.toml", root / "Cargo.toml")
            shutil.copy(
                repository / "scripts/update-release-checksums.sh",
                root / "scripts/update-release-checksums.sh",
            )
            for relative in (
                "packaging/aur/PKGBUILD",
                "packaging/conda/zerostack/meta.yaml",
                "packaging/conda/zerostack-bin/meta.yaml",
                "packaging/homebrew/zerostack.rb",
            ):
                destination = root / relative
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy(repository / relative, destination)

            stub_bin = root / "stub-bin"
            stub_bin.mkdir()
            curl = stub_bin / "curl"
            curl.write_text(
                """#!/bin/bash
set -euo pipefail
out=""
for ((i = 1; i <= $#; i++)); do
    if [[ "${!i}" == "-o" ]]; then
        next=$((i + 1))
        out="${!next}"
    fi
done
case "${!#}" in
    */SHA256SUMS) cp "$UPDATE_TEST_MANIFEST" "$out" ;;
    *) printf '%s' "${!#}" > "$out" ;;
esac
""",
                encoding="utf-8",
            )
            curl.chmod(0o755)
            # Each stub asset's bytes are its URL; the manifest lists their digests.
            version = tomllib.loads((root / "Cargo.toml").read_text())["package"][
                "version"
            ]
            base = f"https://github.com/sebahrens/mini-agent/releases/download/v{version}"
            manifest = root / "SHA256SUMS"
            manifest.write_text(
                "".join(
                    f"{hashlib.sha256(f'{base}/{name}'.encode()).hexdigest()}  {name}\n"
                    for name in (
                        "mini-agent-aarch64-apple-darwin.tar.gz",
                        "mini-agent-aarch64-unknown-linux-musl.tar.gz",
                        f"mini-agent-v{version}-source.tar.gz",
                        "mini-agent-x86_64-apple-darwin.tar.gz",
                        "mini-agent-x86_64-unknown-linux-musl.tar.gz",
                    )
                ),
                encoding="utf-8",
            )
            env = os.environ.copy()
            env["PATH"] = f"{stub_bin}:{env['PATH']}"
            env["UPDATE_TEST_MANIFEST"] = str(manifest)
            # Stub assets carry no attestation; provenance has its own tests.
            env["MINI_AGENT_SKIP_ATTESTATION"] = "1"

            result = subprocess.run(
                ["bash", str(root / "scripts/update-release-checksums.sh"), "all"],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
            )

            self.assertEqual(0, result.returncode, result.stderr)
            version = tomllib.loads((root / "Cargo.toml").read_text())["package"][
                "version"
            ]
            release = (
                "https://github.com/sebahrens/mini-agent/releases/download/"
                f"v{version}"
            )
            expected_by_recipe = {
                "packaging/aur/PKGBUILD": (
                    f"{release}/mini-agent-x86_64-unknown-linux-musl.tar.gz",
                    f"{release}/mini-agent-aarch64-unknown-linux-musl.tar.gz",
                    f"https://raw.githubusercontent.com/sebahrens/mini-agent/v{version}/LICENSE",
                ),
                "packaging/conda/zerostack/meta.yaml": (
                    f"https://github.com/sebahrens/mini-agent/releases/download/v{version}/mini-agent-v{version}-source.tar.gz",
                ),
                "packaging/conda/zerostack-bin/meta.yaml": (
                    f"{release}/mini-agent-x86_64-unknown-linux-musl.tar.gz",
                    f"{release}/mini-agent-aarch64-unknown-linux-musl.tar.gz",
                    f"https://raw.githubusercontent.com/sebahrens/mini-agent/v{version}/LICENSE",
                ),
                "packaging/homebrew/zerostack.rb": (
                    f"{release}/mini-agent-x86_64-apple-darwin.tar.gz",
                    f"{release}/mini-agent-aarch64-apple-darwin.tar.gz",
                    f"{release}/mini-agent-x86_64-unknown-linux-musl.tar.gz",
                    f"{release}/mini-agent-aarch64-unknown-linux-musl.tar.gz",
                ),
            }
            for relative, urls in expected_by_recipe.items():
                text = (root / relative).read_text(encoding="utf-8")
                for url in urls:
                    self.assertIn(hashlib.sha256(url.encode()).hexdigest(), text)
            self.assertFalse(any(root.rglob("*.bak")))

    def test_historical_specs_are_narrowly_allowed(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            relative = "docs/specs/superseded/historical.md"
            path = root / relative
            path.parent.mkdir(parents=True)
            path.write_text(
                "https://github.com/" + "gi-" + "dellav/zerostack",
                encoding="utf-8",
            )

            self.assertEqual(
                [],
                CHECK_PACKAGE_METADATA.validate_stale_coordinates(root, [relative]),
            )

    def test_beads_issue_archive_may_quote_the_replaced_repository(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            relative = ".beads/issues.jsonl"
            path = root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(
                "https://github.com/" + "gi-" + "dellav/zerostack",
                encoding="utf-8",
            )

            self.assertEqual(
                [],
                CHECK_PACKAGE_METADATA.validate_stale_coordinates(root, [relative]),
            )

    def test_upstream_provenance_files_may_name_zerostack_repository(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for relative in CHECK_PACKAGE_METADATA.UPSTREAM_PROVENANCE_FILES:
                (root / relative).write_text(
                    "https://github.com/" + "gi-" + "dellav/zerostack",
                    encoding="utf-8",
                )

            self.assertEqual(
                [],
                CHECK_PACKAGE_METADATA.validate_stale_coordinates(
                    root, list(CHECK_PACKAGE_METADATA.UPSTREAM_PROVENANCE_FILES)
                ),
            )

    def test_mixed_case_stale_coordinate_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / "active.md"
            path.write_text(
                "https://github.com/" + "GI-" + "DELLAV/ZEROSTACK/releases/latest",
                encoding="utf-8",
            )

            errors = CHECK_PACKAGE_METADATA.validate_stale_coordinates(
                root, ["active.md"]
            )

            self.assertEqual(1, len(errors))
            self.assertIn("stale active coordinate", errors[0])


class SupportedPackageSurfaceTests(unittest.TestCase):
    def test_supported_channels_are_explicit_and_exclude_nix(self) -> None:
        self.assertEqual(
            ("cargo", "aur", "conda", "homebrew"),
            CHECK_PACKAGE_METADATA.SUPPORTED_PACKAGE_CHANNELS,
        )
        self.assertNotIn("nix", CHECK_PACKAGE_METADATA.SUPPORTED_PACKAGE_CHANNELS)

    def test_checked_in_nix_entry_points_are_removed(self) -> None:
        self.assertEqual(
            [], CHECK_PACKAGE_METADATA.validate_removed_nix_surface(SCRIPT.parents[1])
        )

    def test_reintroduced_nix_entry_point_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            entrypoint = root / CHECK_PACKAGE_METADATA.REMOVED_NIX_ENTRYPOINTS[0]
            entrypoint.write_text("{}", encoding="utf-8")

            errors = CHECK_PACKAGE_METADATA.validate_removed_nix_surface(
                root, [entrypoint.name]
            )

            self.assertEqual(1, len(errors))
            self.assertIn("must remain removed", errors[0])

    def test_new_nix_surface_names_cannot_bypass_removal_policy(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            reintroduced = (
                "flake.nix",
                "flake.lock",
                "nix/package/mini-agent.nix",
                "packaging/nix/sources.json",
            )
            for relative in reintroduced:
                path = root / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("{}", encoding="utf-8")

            errors = CHECK_PACKAGE_METADATA.validate_removed_nix_surface(
                root, list(reintroduced)
            )

            self.assertEqual(4, len(errors))
            for relative in reintroduced:
                self.assertTrue(any(relative in error for error in errors))

    def test_nix_restoration_policy_pins_every_required_gate(self) -> None:
        publishing = (
            SCRIPT.parents[1] / "docs/agent/PUBLISHING_RELEASES.md"
        ).read_text(encoding="utf-8")

        for requirement in (
            "pinned inputs",
            "Linux and macOS CI",
            "default-feature parity",
            "exact store output",
        ):
            self.assertIn(requirement, publishing)

    def test_untracked_local_nix_file_is_not_a_release_surface(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            local_shell = root / "shell.nix"
            local_shell.write_text("{}", encoding="utf-8")

            self.assertEqual(
                [], CHECK_PACKAGE_METADATA.validate_removed_nix_surface(root)
            )

            subprocess.run(["git", "add", "shell.nix"], cwd=root, check=True)
            errors = CHECK_PACKAGE_METADATA.validate_removed_nix_surface(root)
            self.assertEqual(1, len(errors))
            self.assertIn("shell.nix", errors[0])


class EnvironmentReferenceTests(unittest.TestCase):
    @staticmethod
    def read_names(sources: list[str]) -> set[str]:
        names: set[str] = set()
        constants: dict[str, set[str]] = {}
        for source in sources:
            for identifier, value in re.findall(
                r"\bconst\s+(\w+)\s*:\s*&\s*(?:'static\s+)?str\s*=\s*\"([^\"\n]+)\"", source
            ):
                constants.setdefault(identifier, set()).add(value)
                # Environment-name constants can also be consumed indirectly
                # through probe arrays or configured fixture key names.
                if value.startswith(("MINI_AGENT_", "ZS_", "LSP_FIXTURE_", "MCP_FIXTURE_")) and re.fullmatch(r"[A-Z][A-Z0-9_]*", value):
                    names.add(value)
        for source in sources:
            for literal, clap in re.findall(
                r'(?:(?:std::)?env::var(?:_os)?|get_env)\(\s*"([^"\n]+)"|\benv\s*=\s*"([^"\n]+)"', source
            ):
                names.add(literal or clap)
            for identifier in re.findall(r'(?:std::)?env::var(?:_os)?\(\s*([\w:]+)\s*\)', source):
                # Associated tool NAME constants are not environment names.
                names.update(value for value in constants.get(identifier.split("::")[-1], set())
                             if re.fullmatch(r"[A-Z][A-Z0-9_]*", value))
        return names

    def test_environment_table_covers_explicit_source_reads_and_indirect_public_controls(self) -> None:
        root = SCRIPT.parents[1]
        names = self.read_names([path.read_text() for path in (root / "src").rglob("*.rs")])
        names.update({"OPENROUTER_API_KEY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GEMINI_API_KEY", "OLLAMA_API_KEY",
                      "OPENAI_BASE_URL", "ANTHROPIC_BASE_URL", "RUST_LOG", "ORT_DYLIB_PATH"})
        doc = (root / "docs/agent/CONFIG.md").read_text()
        reference = doc.split("## Environment variables\n", 1)[1].split("\n## ", 1)[0]
        missing = sorted(name for name in names if f"`{name}`" not in reference)
        self.assertEqual([], missing, "Document new env reads in the canonical environment table")
        for classification in ("| Public control |", "| Input |", "| Internal family |"):
            self.assertIn(classification, reference)
        self.assertIn("no analytics or network telemetry", reference)

    def test_environment_scan_covers_multiline_clap_and_named_constant_reads(self) -> None:
        names = self.read_names(['const CONTROL: &str = "PRIVATE_CONTROL";\nstd::env::var_os(CONTROL);\nenv::var(\n"PUBLIC_CONTROL");\nget_env("TOKEN_CONTROL");\n#[arg(env = "CLI_CONTROL")]'])
        self.assertEqual({"PRIVATE_CONTROL", "PUBLIC_CONTROL", "TOKEN_CONTROL", "CLI_CONTROL"}, names)


if __name__ == "__main__":
    unittest.main()
