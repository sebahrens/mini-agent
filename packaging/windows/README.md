# Windows MSI

The Windows installer is a WiX 6.0.2 dual-purpose MSI. It installs per-user by default to
`%LOCALAPPDATA%\Programs\mini-agent` without elevation. Administrators can request a per-machine
install under `%ProgramFiles%\mini-agent` with standard Windows Installer properties.

Per-machine launches rely on the normal inherited Windows `ALL APPLICATION PACKAGES`
read/execute grant. mini-agent verifies that effective access and never attempts to rewrite the
protected executable's ACL; a hardened enterprise ACL that removes this access causes the JS and
shell containment preflights to fail closed with an explicit startup error.

The package contains `mini-agent.exe`, the native win32 VSIX for the package architecture (win32-x64 or win32-arm64), the release's GPL notice and
Corresponding Source directions, and `THIRD_PARTY_LICENSES.txt`, the Rust dependency license
inventory taken from the same release archive as the executable. After a successful first install, a commit custom action looks
for `code.cmd` on `PATH` and in the standard user and machine VS Code locations. If VS Code is
present it installs the bundled VSIX with `--force`; absence or extension-install failure does not
roll back the binary installation. A service-account GPO deployment therefore installs the MSI
payload but does not mutate another user's VS Code profile.

Build from a Windows checkout with the .NET 6 or newer SDK. The package architecture comes from
`MsiArch` (`x64`, the default, or `arm64`; the output is `mini-agent-windows-<MsiArch>.msi` and the
VSIX must be the matching `win32-<MsiArch>` build; add `-p:MsiArch=arm64` for the ARM64 package):

```powershell
dotnet build packaging/windows/installer.wixproj `
  --configuration Release `
  --output msi-output `
  -p:ProductVersion=1.12.5 `
  -p:BinaryPath=C:\artifacts\mini-agent.exe `
  -p:VsixPath=C:\artifacts\mini-agent-1.12.5-win32-x64.vsix `
  -p:ThirdPartyLicensesPath=C:\artifacts\THIRD_PARTY_LICENSES
```

Silent per-user install (the default):

```powershell
msiexec /i mini-agent-windows-x64.msi /quiet /norestart
```

Silent per-machine install for GPO, Intune, or SCCM:

```powershell
msiexec /i mini-agent-windows-x64.msi ALLUSERS=1 /quiet /norestart
```

## Code signing status

The MSI and the `mini-agent.exe` it installs are **not Authenticode-signed**: the project has no
code-signing certificate yet, and the release workflow runs no `signtool` step. Consequences:

- Opening a downloaded MSI shows the SmartScreen "Windows protected your PC" dialog. Choose
  **More info**, then **Run anyway**, only after verifying the file as described below.
- AppLocker and WDAC (App Control for Business) publisher rules cannot pin a mini-agent signer
  identity. Allow the package with file-hash rules for the verified MSI and `mini-agent.exe`
  instead, and update those rules on every release. A default-deny publisher-only policy blocks the
  installer and the binary.
- `Get-AuthenticodeSignature` reports `NotSigned` for both files; that is expected until signing
  exists.

Verify the download before installing, silently or interactively:

```powershell
# SHA-256 must match the line in MSI_SHA256SUMS from the same release
Get-FileHash mini-agent-windows-x64.msi -Algorithm SHA256
Get-Content MSI_SHA256SUMS

# SLSA build provenance produced by the release workflow
gh attestation verify mini-agent-windows-x64.msi --repo sebahrens/mini-agent
```

## Release smoke

The release workflow performs a real quiet per-user install, binary smoke, uninstall, and MSI
checksum generation on `windows-latest` before the artifact can be published.

## PATH

The package adds its install directory to `PATH` so a new shell resolves `mini-agent` by name. A
per-user install appends `%LOCALAPPDATA%\Programs\mini-agent` to the user `PATH`; an `ALLUSERS=1`
install appends `%ProgramFiles%\mini-agent` to the system `PATH`. The entry is removed on
uninstall (`Permanent="no"`). Two components own the entries (`PathUserComponent`,
`PathMachineComponent`), selected by the `ALLUSERS` property. Both the CI fixture and release
smokes resolve `mini-agent.exe` by bare name using the persisted `PATH` after install and check
that the user entry is gone after uninstall. A shell that was already open keeps its old `PATH`.
