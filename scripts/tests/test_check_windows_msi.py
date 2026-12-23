import shutil
import tempfile
import unittest
from pathlib import Path

from scripts import check_windows_msi


REPOSITORY = Path(__file__).resolve().parents[2]


class WindowsMsiPolicyTests(unittest.TestCase):
    def test_checked_in_installer_satisfies_policy(self) -> None:
        self.assertEqual([], check_windows_msi.validate(REPOSITORY))

    def test_scope_and_commit_action_drift_fail_closed(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copytree(REPOSITORY / "packaging/windows", root / "packaging/windows")
            workflow = root / ".github/workflows/release-candidate.yml"
            workflow.parent.mkdir(parents=True)
            shutil.copy(REPOSITORY / ".github/workflows/release-candidate.yml", workflow)
            shutil.copy(REPOSITORY / ".github/workflows/ci.yml", workflow.parent / "ci.yml")
            source = root / "packaging/windows/mini-agent.wxs"
            source.write_text(
                source.read_text(encoding="utf-8")
                .replace('Scope="perUserOrMachine"', 'Scope="perMachine"', 1)
                .replace('Execute="commit"', 'Execute="immediate"', 1),
                encoding="utf-8",
            )

            errors = check_windows_msi.validate(root)

            self.assertTrue(any("dual-purpose" in error for error in errors))
            self.assertTrue(any("Execute=commit" in error for error in errors))

    def test_release_smoke_is_mandatory(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copytree(REPOSITORY / "packaging/windows", root / "packaging/windows")
            workflow = root / ".github/workflows/release-candidate.yml"
            workflow.parent.mkdir(parents=True)
            text = (REPOSITORY / ".github/workflows/release-candidate.yml").read_text(encoding="utf-8")
            workflow.write_text(text.replace("msiexec.exe", "disabled-installer", 1), encoding="utf-8")
            shutil.copy(REPOSITORY / ".github/workflows/ci.yml", workflow.parent / "ci.yml")

            errors = check_windows_msi.validate(root)

            self.assertTrue(any("msiexec.exe" in error for error in errors))

    def test_ci_and_release_must_check_the_same_persisted_user_path(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copytree(REPOSITORY / "packaging/windows", root / "packaging/windows")
            workflows = root / ".github/workflows"
            workflows.mkdir(parents=True)
            for workflow in ("ci.yml", "release-candidate.yml"):
                shutil.copy(REPOSITORY / ".github/workflows" / workflow, workflows)

            for name, command, expected in (
                ("ci.yml", "Assert-MsiUserPath -Installed $installed -Uninstalled", "CI"),
                ("release-candidate.yml", "Assert-MsiUserPath -Installed $installed\n", "release"),
            ):
                with self.subTest(workflow=name):
                    workflow = workflows / name
                    original = workflow.read_text(encoding="utf-8")
                    workflow.write_text(original.replace(command, "# PATH check removed\n", 1), encoding="utf-8")
                    errors = check_windows_msi.validate(root)
                    self.assertTrue(
                        any(f"{expected} workflow is missing MSI PATH check" in error for error in errors),
                        errors,
                    )
                    workflow.write_text(original, encoding="utf-8")

    def test_payload_files_require_separate_auto_guid_components(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copytree(REPOSITORY / "packaging/windows", root / "packaging/windows")
            workflow = root / ".github/workflows/release-candidate.yml"
            workflow.parent.mkdir(parents=True)
            shutil.copy(REPOSITORY / ".github/workflows/release-candidate.yml", workflow)
            shutil.copy(REPOSITORY / ".github/workflows/ci.yml", workflow.parent / "ci.yml")
            source = root / "packaging/windows/mini-agent.wxs"
            source.write_text(
                source.read_text(encoding="utf-8").replace(
                    """        </Component>
        <Component Id="MiniAgentVsixComponent" Guid="*" Bitness="always64">
""",
                    "",
                    1,
                ),
                encoding="utf-8",
            )

            errors = check_windows_msi.validate(root)

            self.assertTrue(any("exactly one file" in error for error in errors))
            self.assertTrue(any("MiniAgentVsixComponent" in error for error in errors))

    def test_arm64_package_is_part_of_the_release_surface(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copytree(REPOSITORY / "packaging/windows", root / "packaging/windows")
            workflow = root / ".github/workflows/release-candidate.yml"
            workflow.parent.mkdir(parents=True)
            text = (REPOSITORY / ".github/workflows/release-candidate.yml").read_text(encoding="utf-8")
            self.assertIn("vscode-target: win32-arm64", text)
            self.assertIn("-eq 6", text)
            workflow.write_text(text.replace("msi-arch: arm64", "msi-arch: removed", 1), encoding="utf-8")
            shutil.copy(REPOSITORY / ".github/workflows/ci.yml", workflow.parent / "ci.yml")

            errors = check_windows_msi.validate(root)

            self.assertTrue(any("msi-arch: arm64" in error for error in errors))

    def test_release_must_wait_for_msiexec(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copytree(REPOSITORY / "packaging/windows", root / "packaging/windows")
            workflow = root / ".github/workflows/release-candidate.yml"
            workflow.parent.mkdir(parents=True)
            text = (REPOSITORY / ".github/workflows/release-candidate.yml").read_text(encoding="utf-8")
            workflow.write_text(text.replace("-Wait -PassThru", "-PassThru", 1), encoding="utf-8")
            shutil.copy(REPOSITORY / ".github/workflows/ci.yml", workflow.parent / "ci.yml")

            errors = check_windows_msi.validate(root)

            self.assertTrue(any("wait for both msiexec.exe" in error for error in errors))

    def test_release_must_run_installed_binary_startup_smoke(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copytree(REPOSITORY / "packaging/windows", root / "packaging/windows")
            workflow = root / ".github/workflows/release-candidate.yml"
            workflow.parent.mkdir(parents=True)
            text = (REPOSITORY / ".github/workflows/release-candidate.yml").read_text(encoding="utf-8")
            workflow.write_text(
                text.replace("& $installed --print-config", "# startup smoke removed", 1),
                encoding="utf-8",
            )
            shutil.copy(REPOSITORY / ".github/workflows/ci.yml", workflow.parent / "ci.yml")

            errors = check_windows_msi.validate(root)

            self.assertTrue(any("--print-config" in error for error in errors))

    def test_msi_must_install_the_third_party_license_inventory(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copytree(REPOSITORY / "packaging/windows", root / "packaging/windows")
            workflow = root / ".github/workflows/release-candidate.yml"
            workflow.parent.mkdir(parents=True)
            text = (REPOSITORY / ".github/workflows/release-candidate.yml").read_text(encoding="utf-8")
            workflow.write_text(
                text.replace(" `\n            -p:ThirdPartyLicensesPath=$thirdPartyLicenses", "", 1),
                encoding="utf-8",
            )
            shutil.copy(REPOSITORY / ".github/workflows/ci.yml", workflow.parent / "ci.yml")
            source = root / "packaging/windows/mini-agent.wxs"
            source.write_text(
                source.read_text(encoding="utf-8").replace(
                    '      <ComponentRef Id="ThirdPartyLicensesComponent" />\n', ""
                ),
                encoding="utf-8",
            )
            project = root / "packaging/windows/installer.wixproj"
            project.write_text(
                project.read_text(encoding="utf-8").replace(
                    "'$(ThirdPartyLicensesPath)' == ''", "'$(ThirdPartyLicensesPath)' == 'x'"
                ),
                encoding="utf-8",
            )

            errors = check_windows_msi.validate(root)

            self.assertTrue(
                any("ThirdPartyLicensesComponent" in error for error in errors), errors
            )
            self.assertTrue(
                any("missing ThirdPartyLicensesPath" in error for error in errors), errors
            )
            self.assertTrue(
                any("-p:ThirdPartyLicensesPath" in error for error in errors), errors
            )

    def test_per_machine_extension_install_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copytree(REPOSITORY / "packaging/windows", root / "packaging/windows")
            workflow = root / ".github/workflows/release-candidate.yml"
            workflow.parent.mkdir(parents=True)
            shutil.copy(REPOSITORY / ".github/workflows/release-candidate.yml", workflow)
            shutil.copy(REPOSITORY / ".github/workflows/ci.yml", workflow.parent / "ci.yml")
            source = root / "packaging/windows/mini-agent.wxs"
            source.write_text(
                source.read_text(encoding="utf-8").replace(
                    "NOT Installed AND ALLUSERS &lt;&gt; 1", "NOT Installed"
                ),
                encoding="utf-8",
            )

            errors = check_windows_msi.validate(root)

            self.assertEqual(
                2,
                sum("restricted to a first per-user install" in error for error in errors),
            )


if __name__ == "__main__":
    unittest.main()
