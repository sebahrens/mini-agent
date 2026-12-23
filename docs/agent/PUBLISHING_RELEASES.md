---
description: "How mini-agent releases are published: GitHub, Homebrew, AUR, Conda, and the release workflow."
---

# Publishing Releases

The [reference Authenticode custody, verification, and rotation procedure](WINDOWS_SIGNING.md)
describes the policy for a future signing integration. The retained release workflow does not
implement those signing steps; verify the exact published artifact's signature status.

This guide covers the full release workflow: bumping the version, tagging, publishing GPL-compliant
GitHub assets, and updating downstream package managers.

## Canonical executable and archive layout

Cargo and every package channel install the public executable as `mini-agent`. Full archives are
named `mini-agent-<target>.tar.gz`; lite archives are named
`mini-agent-lite-<target>.tar.gz`. Every binary archive contains exactly five top-level files:
`mini-agent` (or `mini-agent.exe`), `LICENSE`, `NOTICE`, `SOURCE.md`, and `THIRD_PARTY_LICENSES`.
The release workflow checks that exact payload, extracts it into a clean directory, and runs the executable with `--version`
before upload. A second clean-runner gate downloads each exact private archive on its native
platform. Full archives must pass the offline `--js-runtime-check` (`1 + 1` evaluates to `2`) on a
validated containment host. The Intel archive runs on GitHub's macOS 15 runner, where the normative
contract deliberately keeps containment unavailable, so that row instead proves the JS diagnostic
exists and fails closed with the expected unavailable diagnostic; the artifact can execute JS on a
validated macOS 26 Intel host. Lite archives must reject the feature-specific diagnostic entirely.
Full archives use the supported default Cargo feature set; lite archives use
`--no-default-features`. Opt-in native features such as `skills-embed` are not silently bundled into
cross-platform archives and keep their platform-specific installation requirements. Linux
archive-smoke runners install Bubblewrap and enable the hosted runner's
unprivileged-user-namespace boundary before executing the production runtime check; omitting either
prerequisite must fail the release metadata policy check.

### Third-party license inventory

`THIRD_PARTY_LICENSES` is generated per archive by `scripts/third_party_licenses.py` (standard-library
Python, no external tool) from `cargo metadata --locked --offline --format-version 1
--filter-platform <target>`, with `--no-default-features` for lite archives. It names every package
of that locked resolution other than mini-agent itself, including build-time tools and test-only
packages, with its version, declared license expression, and the verbatim license, copyright, and
NOTICE files it ships; identical texts are printed once and referenced. `*-sys` and `*-src` crates
also contribute the license files of the native trees they vendor (for example QuickJS in
`rquickjs-sys` and OpenSSL in `openssl-src`). A package that ships no license file receives the
canonical text of its declared license from `packaging/license-texts/`; generation fails when no
such text exists, so a new dependency cannot ship without its notice. A pinned third-party tool was
not used because `cargo-bundle-licenses` (already used by the Conda source recipe for
`THIRDPARTY.yml`) cannot select a target or disable default features, omits build-script crates that
compile vendored C into the binary, and reports "NOT FOUND" for crates without a license file.

Each build job generates the full and lite inventories for its target before packaging, and
`scripts/package-release-binary.py` requires the generated format. An independent Ubuntu job runs
`cargo metadata --locked --offline` for each target and feature set while the archives build.
Each native smoke runner compares the complete package and version set against the matching
digest from that job and checks the pinned Git component before executing the binary.
This keeps Rust installation and dependency fetching off the eight smoke runners.
A standalone smoke resolves the inventory locally by default.

```bash
python3 scripts/third_party_licenses.py generate --target x86_64-unknown-linux-gnu \
  --output THIRD_PARTY_LICENSES
python3 scripts/third_party_licenses.py verify --target x86_64-unknown-linux-gnu \
  --inventory THIRD_PARTY_LICENSES
python3 scripts/release_artifacts.py smoke --archive mini-agent-x86_64-unknown-linux-gnu.tar.gz \
  --executable-name mini-agent --expected-version <version> --expect-js yes \
  --inventory-target x86_64-unknown-linux-gnu --inventory-features default
```

`NOTICE` additionally names QuickJS and the rquickjs bindings explicitly with their MIT texts. The
shell installer installs the inventory to `share/doc/mini-agent/`, Homebrew to `pkgshare`, AUR and
the Conda binary recipe to `share/licenses/<package>/` (Conda also lists it as a `license_file`),
the Conda source recipe generates it for its host target, the MSI installs it as
`THIRD_PARTY_LICENSES.txt`, and each VSIX carries it next to its native binary as
`bin/<target>/THIRD_PARTY_LICENSES`.

The first release that ships the inventory is 1.10.4. The compatibility cutoff remains 1.9.5
(`FIRST_INVENTORY_RELEASE` in `install.sh`). Until 1.10.4 is published, the latest release still
points at archives without it, so the rollout is guarded: `install.sh` requires the inventory only
for archives of 1.9.5 or later (the requested `--release`, or for `latest` the version the verified
executable reports; an unreadable version keeps it required) and otherwise installs with the
warning "this release predates the bundled third-party licence inventory";
`scripts/smoke-canonical-installer.sh` applies the same rule; and the recipes install the file only
when the archive contains it (the Conda source recipe generates it only when the source archive
contains `scripts/third_party_licenses.py`), so neither Conda recipe lists it as a `license_file` or
tests for it yet. `scripts/smoke-package-compliance.py` stages every recipe with and without the
inventory. Once 1.10.4 has shipped and every recipe has verified digests for it or later, drop
these guards: make the recipe installs unconditional, restore the Conda `license_file` and
`test -f` entries, and remove
the version tolerance from the installer and the canonical installer smoke.

The manually dispatched `Windows release archive smoke` workflow is the non-publishing audit path
for the Windows default-feature archive. It builds the documented target, transfers the exact
private archive to a clean Windows runner, verifies its version and offline JS evaluation, produces
and verifies `SHA256SUMS`, and retains the smoke-verified candidate for inspection. It has read-only
repository permission and contains no release-publication job. Before extraction, the smoke gate
removes inherited access from its per-user install directory and grants inheritable control only to
the runner identity, SYSTEM, and Administrators. The candidate process uses that private directory
as its `LOCALAPPDATA` root, giving the downloaded executable the same trusted-ancestor shape
required by the production AppContainer launcher without changing the shared hosted-runner profile
or weakening the launcher for CI.

Every release also includes six platform VSIX candidates (linux, darwin and win32 for x64, plus
arm64 for each), the dual-purpose `mini-agent-windows-x64.msi` and `mini-agent-windows-arm64.msi`, their checksum manifests, and
`mini-agent-vX.Y.Z-source.tar.gz`. This Corresponding Source archive is
made from the exact tagged commit and adds the complete locked Cargo dependency graph under
`vendor/` plus a generated `.cargo/config.toml`, and every npm tarball pinned by
`editors/vscode/package-lock.json` under `vendor-npm/` with a `npm-sources.json` manifest of their
lockfile integrity hashes (the VSIX's `dist/extension.js` bundles npm dependencies). The packager
needs the pinned Node and npm (`editors/vscode/.nvmrc`, `packageManager`) and fails if npm is
missing. CI validates that Cargo can resolve the bundle with `--locked --offline`, verifies every
npm tarball against the lockfile and rebuilds `dist/extension.js` with `npm ci --offline`, writes
the archive reproducibly (sorted entries, the tagged commit's timestamp), includes the source
archive in `SHA256SUMS`, and publishes it in the same GitHub release as the binaries. The CI
`corresponding-source` job assembles the same archive for production/build-input changes
(non-build records and test-only pushes skip it) with `--npm-vendor-cache <dir>`, which reuses a previously fetched npm tarball only
when its bytes match the lockfile integrity, so the result is byte-identical to an uncached run; the
release workflow does not use that cache. Never delete a source asset while any matching binary asset remains
available.

The VSIX requires VS Code 1.91 or later: the Chat Participant API first became available in
Stable there. The release matrix installs each candidate into clean VS Code 1.91.1, then starts
the extension in a real extension host and exercises ACP process startup, restart and stop,
and Open Config. The host smoke uses a private config root and a loopback scripted provider: an
installed VSIX sends a prompt through its production ACP session and bundled compiled binary,
checks streamed reply updates, then exercises the real VS Code permission picker with allow,
deny, and cancellation decisions. Its dummy key cannot reach a paid API. The clean offline VS Code
profile cannot fetch the signed-in Chat participant registry, so this test invokes the installed
extension's session export directly; it does not prove Chat view registration or message rendering
in that view. Linux runs the host smoke under Xvfb. The separate `smoke-acp.mjs` check sends a
prompt only to cancel it before provider work. Neither check substitutes for platform-specific
sandbox tests.

## Product identity matrix

| Category | Canonical value | Compatibility policy |
|---|---|---|
| Cargo package, CLI/UI, provider identity, ACP agent, MCP OAuth, LSP client | `mini-agent` | Public identity for every new integration. |
| Source repository and release origin | `sebahrens/mini-agent` | All active download, homepage, source, and checksum URLs use this repository. |
| Release assets | binary archives plus `mini-agent-vX.Y.Z-source.tar.gz` | Binary archives carry the executable, GPL text, modification notice, and source directions; the same release carries vendored Corresponding Source. |
| AUR, Conda, and Homebrew recipe names | `zerostack-bin`, `zerostack`, and `zerostack.rb` | Retained package-channel compatibility names; each installs `mini-agent`. |
| Persisted data, project policy, and hook environment | `mini-agent`, `.mini-agent`, and `MINI_AGENT_*` | New writes use canonical names. Startup imports unambiguous pre-rename user-global artifacts through the versioned legacy migration and retains their source for recovery. Legacy `.zerostack` project policy is not implicitly adopted; legacy `ZS_*` and `ZEROSTACK_*` path overrides remain fallback inputs. |
| CLI environment, logs, and audit targets | `MINI_AGENT_*`, `mini-agent-*.log`, `mini_agent::audit::*` | Canonical identifiers; prose and executable examples use `mini-agent`. |
| New HTML export and share file names | `mini-agent-session-<id>.html` | Public product name. HTML is a viewing format; session import uses JSONL or native JSON and does not restrict file names. |
| JSONL session schema | `mini-agent-session-jsonl` | The legacy `zerostack-session-jsonl` format name remains accepted on import. Existing exports require no rename or data migration. |

## Supported distribution surfaces

Supported package channels are source/Cargo, AUR, Conda, and Homebrew. winget, scoop and npm have
in-repo manifests and templates but no published package. Their status is deliberately explicit:

| Surface | Support status |
|---|---|
| Source/Cargo | Install only from this repository checkout. The crates.io `mini-agent` package is unrelated and must never be advertised or published by this project. |
| GitHub release archives and shell installer | Supported only after the exact-version archive and `SHA256SUMS` smoke passes against the public canonical repository. |
| Windows MSI | Supported x86-64 dual-purpose installer. Defaults to a no-admin per-user install, supports `ALLUSERS=1` enterprise deployment, and side-loads the bundled VSIX when VS Code exists in the installing account. |
| Native VS Code VSIX | Supported local-install candidates for six release targets; Marketplace/Open VSX publication remains a separate deferred step. |
| AUR and Conda | Repository-maintained recipes; publication remains the manual downstream step described below. |
| Homebrew | Compatibility formula retained, but no end-user install command is supported until a canonical tap exists and its archive smoke passes. |
| winget, scoop, npm | Templates under `packaging/winget`, `packaging/scoop` and `packaging/npm`, rendered by `scripts/render_package_manifests.py`. Nothing is published; see "Publishing to winget, scoop and npm" below. |

### Node `url.parse` deprecation warning

The `DEP0169` warning sometimes printed by VSIX packaging or side-load tooling is
not emitted by mini-agent extension code. The project-owned TypeScript and
JavaScript trees contain no legacy `url.parse` call, and CI enforces that
boundary. The locked packaging toolchain currently reaches those calls through
`@vscode/vsce` 4.0.0 → `typed-rest-client` 1.8.11; the latter calls Node's legacy
API in `HttpClient.js` and `Util.js`. The extension bundle does not include that
development-only packaging dependency.

Do not suppress Node deprecation warnings or weaken installation checks. The
supported remediation is to update the pinned `@vscode/vsce` toolchain when its
upstream dependency removes the legacy calls, then regenerate and review
`package-lock.json`. A warning originating from the downloaded VS Code CLI must
likewise be resolved by updating the tested VS Code version, not by changing the
extension runtime.

The CI `package` gate extracts `git archive HEAD` and tests, installs and probes that exact
repository source candidate in isolation, including the real streaming Retry-After regression.
A normalized Cargo `.crate` omits the maintained path dependency and is unsupported; this
project neither publishes nor distributes such an artifact. The separate Corresponding Source
gate also vendors the locked registry dependencies and verifies offline resolution.

Nix packaging is intentionally unsupported. The former impure, unpinned package, overlay, and
development-shell entry points were removed rather than presented as a working install channel.
Restoring Nix support requires pinned inputs, Linux and macOS CI, default-feature parity, and a
smoke test of the exact store output before any install claim returns.

## Prerequisites

- [just](https://github.com/casey/just) command runner
- `gh` CLI (only needed for `post-release` checksum downloads)
- `makepkg` (only needed for AUR `.SRCINFO` regeneration)
- Ruby with its standard Psych YAML parser (used by the release workflow policy check)

## Release workflow dependency pins

Every remote action in `.github/workflows/release.yml` and `.github/workflows/release-candidate.yml` is pinned to an immutable, reviewed
40-character commit SHA and carries its human-readable version in a trailing comment. Dependabot's
root `github-actions` updater advances the SHA and version comment together. The offline
`APPROVED_RELEASE_ACTIONS` map in `scripts/check-package-metadata.py` then requires a maintainer to
record the reviewed action, version, and SHA triple before the update can pass CI. Before changing
an action manually, verify that the proposed version tag resolves to the pinned commit and review
the upstream commit; never copy an unverified SHA from an issue or pull request.

Static musl builds also pin the `cross` CLI version and both cross-rs container images by digest in
`Cross.toml`. Update those digests only after reviewing the upstream image definition and resolving
the intended published tag to its platform-specific immutable digest.

Linux sandbox CI, packaged-runtime CI, and native release smoke tests install bubblewrap through
`scripts/install-ci-bubblewrap.sh`. It scopes both APT refresh and installation to the hosted
Ubuntu image's `/etc/apt/sources.list.d/ubuntu.sources`, excluding unrelated vendor repositories
without changing package authentication. A missing source file, refresh/install failure, or failed
`bwrap --version` stops the job. Custom CI images can pass an absolute Ubuntu source-file path to
the helper. The hosted image's source-file layout is documented in its
[APT configuration script](https://github.com/actions/runner-images/blob/main/images/ubuntu/scripts/build/configure-apt.sh).

The package metadata policy enforces both the release pins and the Dependabot configuration:

```bash
python3 -m unittest scripts.tests.test_check_package_metadata
python3 scripts/check-package-metadata.py
python3 scripts/smoke-package-compliance.py \
  --channel aur --channel conda-bin --channel conda-source --channel homebrew
```

The package-compliance smoke is offline. It first verifies the exact canonical GPL-3.0-only
`LICENSE` digest, then executes the checked-in AUR and Conda install scripts
with controlled command shims, executes the Homebrew formula's `install` method through a minimal
Ruby DSL harness, and compares the staged `LICENSE`, `NOTICE`, `SOURCE.md`, and
`THIRD_PARTY_LICENSES` bytes with the payload originals (the inventory is a generated-format
fixture, since the real one is produced per release build). The Conda source smoke also executes the recipe's declared binary checks and
proves the generated third-party license inventories reach `${PREFIX}/THIRDPARTY.yml` and
`${PREFIX}/share/doc/zerostack/THIRD_PARTY_LICENSES`. CI runs
Linux-only recipes on Ubuntu and the Homebrew formula on macOS.

## Quick start

Refresh the embedded model catalog before preparing a release:

```bash
scripts/gen-models-catalog.sh
cargo test --bin mini-agent -- models_catalog --test-threads=1
```

Review additions, prices and context windows; confirm removed model IDs against the provider's
live inventory before committing `data/models.json`. The weekly `Update model catalog` workflow
is scheduled in `.github/workflows/update-models.yml`; if repository settings still have it
disabled, the owner must enable it under Actions. This manual step keeps releases current until it runs.

```bash
just release patch   # 1.7.1 -> 1.7.2
just release minor   # 1.7.1 -> 1.8.0
just release major   # 1.7.1 -> 2.0.0
```

This single command creates and pushes the release tag. After CI finishes building the release
binaries and Corresponding Source, run `just post-release` to update packaging checksums.

## What `just release` does

Before running the release command, update the matching version section in `CHANGELOG.md`. Confirm
that it calls out breaking changes, security exceptions, manual follow-up, and any benchmark state
that still lacks evidence. The release workflow extracts that section and uses it as the GitHub
release body, so the heading must match the Cargo version. For a large entry, place
`<!-- end of GitHub release notes -->` after the summary and keep the full details below it.

1. Verifies the working tree is clean
2. Bumps the version in `Cargo.toml`
3. Syncs the new version to `Cargo.lock`, the packaging recipes (AUR, conda, Homebrew), the VS Code
   extension manifest and lockfile, `editors/vscode/SOURCE.md`, `packaging/windows/README.md`, and
   `docs/acp-registry.json`. Because a version change invalidates every previously recorded release
   digest, the sync also replaces each recipe's artifact `sha256` with the placeholder
   `0000…0000` (64 zeros); only the version-independent GPL `LICENSE` digest is preserved.
4. Validates the package metadata and runs `cargo test --locked` on the bumped tree
5. Commits as `bump to vX.Y.Z` and pushes the current branch
6. Validates that the tag is exactly `vX.Y.Z` (or `vX.Y.Z-prerelease`) and matches the Cargo package version
7. Creates and pushes an annotated tag — this triggers the [GitHub Actions release workflow](../../.github/workflows/release.yml), which builds binaries for all targets once CI has passed for the tagged commit
8. Leaves crates.io untouched because its `mini-agent` package belongs to an unrelated project

Both local tag commands require all tracked working-tree and staged changes to be committed, so
the metadata they validate is the metadata in the commit they tag. Both also run
`cargo test --locked` before anything is pushed or tagged; `just add-tag` re-checks that the tree
is still clean after the tests.

## Release sequence: build the candidate on `main`, then tag

`just release` pushes the bump commit and the tag back to back. That starts three workflows at
once: the `main` CI run, the tag CI run and the Release run. They compete for the same hosted
runners, macOS above all, and the tag CI run cannot reuse `main` results that do not exist yet.
For v1.12.4 that took the Release run 2 h 46 min. For v1.12.5 the tag-to-publish-check time was
116 min, of which the x86_64 macOS build on the slow `macos-15-intel` runner was the critical path
(109 min: 66 min full, 27 min lite, 12 min Rust install). No duration is promised for later runs.

The slow, release-only work therefore happens on `main` before the tag, and the tag run verifies
and reuses it. For a normal release:

1. Bump `Cargo.toml`, update `CHANGELOG.md`, run `just pre-release`, then commit as
   `bump to vX.Y.Z` and push the branch (the steps `just release` performs, minus the tag).
2. Run `just release-candidate`. It dispatches, for that exact `main` commit,
   `gh workflow run release-candidate.yml --ref main` (every archive, smoke test, VSIX, MSI and the
   assembled release set) and `gh workflow run ci.yml --ref main -f scope=release-gates` (the
   release-only CI gates). `just release-candidate-status` lists the runs for `HEAD`.
3. Wait until the `main` CI run, the release-gates run and the release candidate run are all green
   **for the same commit**.
4. Run `just add-tag`. It re-runs `cargo test --locked`, validates the metadata, and creates and
   pushes only the tag.

The Release run then finds the candidate, verifies it (below) and publishes the same set without
rebuilding anything. When the `main` CI run and the release-gates run from step 3 both
started within the last 24 hours, the tag CI run reuses them and runs only `changes`, `fmt` and a
fresh `dependency-policy`; any gap runs the full tag CI (see
[CI impact](../development/ci-impact.md)). Use `just release`
only when the competition does not matter, for example for a prerelease. Tagging early or without a
candidate is still correct, only slower: the Release run falls back to building the set itself.

### How the Release run uses the candidate

`release-candidate.yml` is a reusable workflow (`workflow_call`) that is also dispatchable
(`workflow_dispatch`, no inputs). It holds every job from `package-metadata` through
`windows-installer` and a final `assemble` job that runs only after every smoke, VSIX and MSI job
succeeded. `assemble` re-validates the complete release set, uploads it as one `release-set`
artifact, and uploads a separate `candidate-manifest.json` (schema version, repository, commit,
version, tag, run id and attempt, and the sha256 and size of every file). Without a tag, the
version-derived tag name `v<version>` stands in for `GITHUB_REF_NAME`, and
`package-corresponding-source.sh --allow-pretag-release` accepts the label only when it equals
`v<Cargo version>` (an existing tag is still checked against `HEAD` exactly). A dispatch from
`main` additionally attests only `candidate-manifest.json`; that job alone holds the `id-token`
and `attestations` write permissions and never runs when the workflow is called by `release.yml`.

On a tag, `release.yml` runs `verify-tag` and then a `promote` job (`scripts/release_candidate.py
promote`). It accepts a candidate run only if all of these hold:

- workflow path exactly `.github/workflows/release-candidate.yml` with the matching workflow id,
  event `workflow_dispatch`, branch `main`, and `head_sha` equal to the tagged commit;
- repository and head repository are this repository, the run completed with conclusion
  `success`, and it started within the last 7 days (the newest such run wins; a rerun attempt is
  acceptable);
- the `release-set` and `candidate-manifest` artifacts exist exactly once, are not expired, belong
  to that run and commit, and match the digest GitHub reports for them.

It then extracts the zips defensively (no absolute paths, `..`, links, duplicates or oversize
entries), runs `gh attestation verify` on the manifest pinned to the signer workflow
`release-candidate.yml`, source ref `refs/heads/main`, source digest equal to the tag commit, and
denies self-hosted runners, checks the manifest fields against the tag, commit, version and run
id, and requires the file set and every hash to match the manifest exactly. Only after all of that
does it upload `release-set` to the current run and set `promoted=true`.

Promotion never fails open. A missing candidate, any mismatch, and any unexpected error produce
`promoted=false` plus a `::warning::` that names the reason, and no unverified file is uploaded.
The `candidate` job in `release.yml` then calls `release-candidate.yml` on the tag and builds the
set from scratch. `verify-ci` and `publish-release` need either a promoted set or a successful
candidate call; a failed, skipped or cancelled candidate never reaches publication.

What is trusted, and why: the tag only publishes bytes that a main-branch run of the reviewed
candidate workflow produced for exactly the tagged commit, whose manifest carries a signed
provenance attestation tied to that workflow and ref, and whose every file is hashed. The release
job still re-verifies the complete 34-file set, attests every file as `release.yml` at the tag
(the signer `install.sh` pins), and is still gated by `verify-ci` and the protected `release`
environment. The manifest is never a release asset.

## CI gate before release

A release is built and published only from a commit CI has passed:

- `.github/workflows/ci.yml` ends with the `ci-success` aggregate job. It needs every other CI job,
  runs even when one of them failed, and passes only when each dependency succeeded or was skipped
  by design: non-build documentation, review artifacts, and repository metadata run the classifier,
  formatting/repository policy checks, and the aggregate. Test-only changes retain Linux tests and
  linting plus the native coverage selected by their platform paths and attributes; unrelated
  packaging and integration jobs may be skipped. Verified VS Code development dependency patch
  updates run the editor, metadata, Windows default and Corresponding Source gates. Other
  production changes require the full applicable matrix.
  See [CI change impact](https://github.com/sebahrens/mini-agent/blob/main/docs/development/ci-impact.md)
  for the maintained input rules.
  A failed or cancelled gating check fails the aggregate. The optional evidence lookup can fail
  if both fresh matrices pass. `scripts/ci_success.py` owns that decision.
  Adding a CI job without adding it to `ci-success` fails the workflow policy tests.
  The heavy native Phase 6 gates (`macos-worker-containment-gate`, `windows-worker-containment-gate`,
  `windows-general-sandbox-policy` and the `phase6-cross-platform-gate` aggregate) run only for tag
  pushes, the weekly schedule and manual `workflow_dispatch`; on pull requests and branch pushes
  they are skipped and `ci-success` accepts that. On a tag push they are required, so the tag run's
  `ci-success` still proves them. The native Linux gate (`linux-sandbox-policy`) runs for the full
  and test scopes and for drift/tag coverage. It provides per-change coverage of Linux-only code.
  The macOS gates are reproducible locally on a Mac. To run the full matrix without a tag, start
  the CI workflow manually (Actions > CI > Run workflow, scope `full`, or `gh workflow run ci.yml`).
- A tag CI run can reuse ordinary test or Clippy results from an exact-commit `main` push in
  the same repository. The read-only resolver checks that the original attempt completed within
  24 hours and that every expected row ran its checks successfully on the required runner label.
  If evidence is incomplete or unavailable, CI runs the full affected matrix. The tag still runs
  native containment, dependency and release-specific checks, and publication still requires the
  tag run's `ci-success`.
- The release workflow's first job, `verify-tag`, checks that the tagged commit is an ancestor of
  `origin/main` and that the embedded model catalog is current. The `promote` job then reuses a
  verified `main` candidate; otherwise the read-only candidate jobs run alongside the separate tag
  CI workflow. Either way the candidate's build jobs provide the exact platform archives that native
  smoke, VSIX packaging and MSI packaging reuse within the same workflow run.
- `verify-ci` starts once a candidate was promoted, or after a rebuilt candidate set passed, so on
  the promoted path it polls from the start of the run. A failed rebuild skips the waiter. Once
  started, the waiter checks for a successful `ci-success` from the same tag push for up to 150
  minutes. Only the tag CI run qualifies.
- `publish-release` requires that CI result and the complete release set (promoted or rebuilt). It
  re-verifies all 34 expected names and their checksum manifests before attestation and runs in the
  protected `release` deployment environment.

If CI flakes, rerun the failing jobs on the tag's CI run, wait for `ci-success`, and rerun
`verify-ci` on the release run. Successful candidate jobs (and a promoted set) can be reused.

### Repository settings (live)

Two protections live in repository settings rather than in the workflow files. They were applied
and checked through the GitHub API on 2026-09-30. Change them only with repository-admin authority
and explicit authorization; keep the owner release bypass and the existing all-branch ruleset.

1. **Require `ci-success` on `main`.** The active `Require CI` ruleset (id `24233900`) targets the
   default branch and requires the `ci-success` check from the GitHub Actions app. To recreate it
   only if missing, use Settings → Rules → Rulesets → New branch ruleset with those settings, or:

   ```bash
   gh api -X POST repos/sebahrens/mini-agent/rulesets --input - <<'EOF'
   {
     "name": "Require CI",
     "target": "branch",
     "enforcement": "active",
     "conditions": {"ref_name": {"include": ["~DEFAULT_BRANCH"], "exclude": []}},
     "bypass_actors": [{"actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "always"}],
     "rules": [{
       "type": "required_status_checks",
       "parameters": {
         "strict_required_status_checks_policy": false,
         "do_not_enforce_on_create": false,
         "required_status_checks": [{"context": "ci-success", "integration_id": 15368}]
       }
     }]
   }
   EOF
   ```

   `integration_id` 15368 is the GitHub Actions app. The repository-admin bypass keeps the
   existing direct-push release flow (`just release` pushes the version bump to `main`) working;
   the check then binds pull requests from everyone else, and the release workflow's `verify-ci`
   job still refuses to publish an admin-pushed commit that CI has not passed. Remove the bypass
   actor only when every change, including the release bump, lands through a pull request.
   `gh api repos/sebahrens/mini-agent/rules/branches/main` lists the effective
   `required_status_checks` rule naming `ci-success` and GitHub Actions integration id `15368`.
   The existing `Blocking` ruleset (id `20623676`) still applies to every branch with its original
   deletion, non-fast-forward, update, and creation rules, so do not add the check there. The
   administrator bypass remains active on both rulesets. A disposable non-owner pull-request
   negative control has not yet been run.
2. **Protect the `release` environment.** The live `release` environment has
   `protected_branches=false`, `custom_branch_policies=true`, and exactly one selected tag rule,
   `v*`. It has no required reviewers. To recreate it only if missing, choose *Selected branches
   and tags* under Settings → Environments → `release` and add the tag rule `v*`, or:

   ```bash
   gh api -X PUT repos/sebahrens/mini-agent/environments/release \
     -F 'deployment_branch_policy[protected_branches]=false' \
     -F 'deployment_branch_policy[custom_branch_policies]=true'
   gh api -X POST repos/sebahrens/mini-agent/environments/release/deployment-branch-policies \
     -f name='v*' -f type=tag
   ```

   The environment API confirms the policy shape. No real branch deployment was attempted to
   demonstrate rejection, and no tag deployment was created solely for this check. A required
   reviewer can be added later if each publication needs a separate human approval.

The release workflow accepts only pushed `v*` tags. After `verify-tag`, its `package-metadata` job rejects a non-tag ref,
a malformed tag, or a tag whose version differs from the root Cargo package version before any
release binary is built. The same job reads the version once from `Cargo.toml` (and requires
`editors/vscode/package.json` to agree) and exports it as a job output; every VSIX and SBOM file
name downstream is derived from that output, never from a literal in the workflow. All release
builds run with `--locked` so the committed `Cargo.lock` is authoritative. Before either full or
lite Cargo compilation, the native build job runs the reviewed `prepare-git-runtime` composite.
On both Ubuntu GNU runners (x86-64 and ARM64), it explicitly installs the native C toolchain,
`libcurl4-openssl-dev` (including `curl-config`), and the other pinned-Git build prerequisites.
The action leaves macOS on its system toolchain; musl and Windows retain their separate payload
provisioning paths. Cargo's guarded Git bootstrap never installs missing packages itself.

Full and lite archives build as separate parallel jobs (matrix rows) for every native, macOS and
Windows target; artifacts are named `archives-<target>-full` and `archives-<target>-lite` and the
static musl jobs keep `archives-<target>`. The x86_64 macOS Rust binary is cross-compiled with
`--target x86_64-apple-darwin` on Apple Silicon (`macos-latest`). `scripts/build-git-runtime.py`
still refuses to cross-compile Git, so the small `macos-git` job builds only the guarded Git payload
natively on `macos-15-intel`, uploads the bundle, and the cross job consumes it through
`MINI_AGENT_GIT_RUNTIME_BUNDLE` after re-checking the manifest digest. The x86_64 binary is never run
on the Apple Silicon builder. The architecture and minimum macOS version of every built Mach-O file are
checked (`scripts/release_artifacts.py check-macho`): the x86_64 Rust binary must stay at or below
10.12 and the Intel Git payload at or below 15.0, the values of v1.12.5. The clean-host archive smoke
test and the VSIX check for Intel stay on `macos-15-intel`.

The musl Git payloads compile on matching native Ubuntu runners. Both Rust Cross jobs
use x86-64 runners and consume the corresponding Git bundle and native record from
the same workflow run. Corresponding Source assembly can begin once the musl and
Windows records are ready, independently of the static Rust builds. The default
Git compile budget is 3,600 seconds for ARM64 musl and 900 seconds for x86-64 musl. To tune the ARM64 release lane,
set the repository variable `MINI_AGENT_GIT_ARM64_MUSL_COMPILE_TIMEOUT_SECONDS` under
Settings → Secrets and variables → Actions → Variables. It accepts an integer from 1 to
86,400; blank or unset uses the target default. The static payload step forwards it through
`MINI_AGENT_GIT_COMPILE_TIMEOUT_SECONDS` only for ARM64, and the driver validates it before
passing an explicit `--compile-timeout-seconds` value into the offline container. Its outer
Docker run allows at least 1,800 seconds or the compilation budget plus 300 seconds, whichever
is greater; Docker image construction and source collection retain their separate 1,800-second
bounds. Timeout and interruption still retire the owned make process group and named container.

Manual branch dispatch of `release.yml` is intentionally disabled, so a branch name can
never become a public release identity. (`release-candidate.yml` may be dispatched, but it never
publishes and its tag name is derived from the Cargo version.) Tags containing a prerelease suffix (for example,
`v2.0.0-rc.1`) publish as GitHub prereleases. Use the complete version in Cargo, the VS Code
manifest and the changelog heading, for example `## [2.0.0-rc.1]`. Set the Cargo version, run
`just pre-release`, commit the version changes and add the tag with `just add-tag`. Tag a new
`-rc.N` in weeks with changes ready for preview. To promote a candidate, remove the suffix in
Cargo and repeat the same process with a matching stable changelog entry. Run `just post-release`
after the stable tag publishes, since distribution recipes use stable versions. Users can follow
preview builds with `mini-agent update --prerelease`.

For a failed platform job, select that job in the tag's existing Actions run and choose **Re-run
job**, or run `gh run rerun RELEASE_RUN_ID --job JOB_ID`. GitHub reruns dependent jobs and preserves
successful jobs outside that dependency chain. Candidate uploads retain artifacts for up to 30
days and replace a same-named artifact when the producing job reruns. Publication still happens only after every expected full
and lite archive, the tag-matched Corresponding Source archive, six platform VSIX candidates, the
Windows MSI, and all three checksum manifests have been assembled and checked. The MSI job uses
pinned WiX 6.0.2, performs a quiet per-user install, runs the installed binary, and uninstalls it
before upload.

Private archive artifacts remain in separate download directories until checksum assembly so two
jobs cannot silently overwrite the same basename. `scripts/release_artifacts.py` rejects missing,
extra, duplicate, unsafe, symlinked, or non-regular candidates and writes the LF-terminated
`SHA256SUMS` in deterministic filename order. The final publication job reconstructs the complete
candidate set and verifies every archive byte against that manifest before creating the public
release. The final job generates repository-linked SLSA build-provenance attestations for every
candidate, uploads the complete set to a draft, compares the remote asset names with the validated
local set, and only then publishes the draft. A rerun removes its stale draft but refuses to replace
an already-published release for the tag. Consumers can verify a downloaded asset with
`gh attestation verify <asset> --repo sebahrens/mini-agent`.

`SHA256SUMS` is published by the same release as the archives, so a matching checksum only shows
that a download is intact; the attestation is what ties an asset to this repository's release
workflow. Both consumers of the release therefore check provenance as well as the manifest:

- `install.sh` compares the archive with `SHA256SUMS` and then, when `gh` is installed and signed in,
  runs `gh attestation verify <archive> --repo sebahrens/mini-agent` before extracting anything. A
  failed verification aborts the install. A missing, signed-out, or pre-attestation `gh`, or
  `MINI_AGENT_INSTALL_NO_GH=1`, only prints a warning with that command;
  `MINI_AGENT_SKIP_ATTESTATION=1` skips the provenance check.
- `scripts/update-release-checksums.sh` (run by `just post-release`) downloads the release
  `SHA256SUMS` first and fails if any downloaded asset's digest disagrees with its manifest entry, or
  if the entry is missing, duplicated, or malformed. With a signed-in `gh` it also requires
  `gh attestation verify --repo sebahrens/mini-agent` to accept every asset; without `gh` it warns.
  `LICENSE` is fetched from the tagged tree and is not a release asset.

## GPL release checklist

Before treating a release as complete, verify that:

- every binary archive has only the executable, `LICENSE`, `NOTICE`, `SOURCE.md`, and a
  `THIRD_PARTY_LICENSES` that names every package of its target's locked resolution;
- `NOTICE` names QuickJS and rquickjs with their MIT texts;
- `NOTICE` identifies the imported ZeroStack commit and the date mini-agent modifications began;
- the same release contains the source asset named by `SOURCE.md`;
- the source asset contains the tagged tree, locked vendored dependencies, and offline Cargo config;
- `SHA256SUMS` covers all binary and source archives;
- `VSIX_SHA256SUMS` and `MSI_SHA256SUMS` cover the editor and Windows installer artifacts;
- every published asset has repository-linked SLSA build provenance that `gh attestation verify`
  accepts;
- the MSI installs `LICENSE.txt`, `NOTICE.txt`, `SOURCE.md`, and `THIRD_PARTY_LICENSES.txt` beside
  its binary and VSIX;
- each VSIX carries `bin/<target>/THIRD_PARTY_LICENSES` next to its native binary; and
- the shell installer and downstream recipes install `NOTICE`, `SOURCE.md`, and
  `THIRD_PARTY_LICENSES` alongside the GPL text.

For an older noncompliant release, attach its exact vendored source bundle, standalone compliance
documents, and a prominent release-note correction before leaving its binary assets available.

## Code signing status

Release binaries are currently **unsigned**. The repository holds no Authenticode or Apple
Developer ID certificate, so the release workflow runs no `signtool`, `codesign`, or `notarytool`
step:

- `mini-agent-windows-x64.msi` and the `mini-agent.exe` it installs have no Authenticode
  signature. SmartScreen warns on first open (users choose **More info**, then **Run anyway**), and
  AppLocker/WDAC publisher rules cannot pin a mini-agent signer; managed fleets must use file-hash
  rules and refresh them each release.
- The macOS archives' binaries are not Developer ID signed or notarized. Gatekeeper blocks a
  browser-downloaded binary until the user runs `xattr -d com.apple.quarantine ./mini-agent` or
  Control-clicks it and chooses **Open**; the `curl`-based shell installer is not quarantined.

User-facing integrity verification is the release's `SHA256SUMS`/`MSI_SHA256SUMS` plus
`gh attestation verify <asset> --repo sebahrens/mini-agent`. The README, Get Started guide, and
`packaging/windows/README.md` document these steps; keep them in sync with this section.

TODO (once a signing certificate exists; tracked as a separate deferred bead): sign the MSI and
`mini-agent.exe` in the `windows-msi` job, then add a release step after the quiet-install smoke that
runs `Get-AuthenticodeSignature` on both files and fails unless `Status` is `Valid` and the signer
subject matches the pinned publisher. Add the equivalent `codesign --verify --strict` and
`spctl --assess` gate for notarized macOS binaries. Do not add these steps before signing exists:
they would fail every release.

## Post-release (after CI completes)

Once the GitHub Actions release workflow has finished and all binary assets are attached to the release:

```bash
just post-release
```

Before publishing coordinate or installer changes, exercise the exact checked-in installer against
the canonical repository release pinned by the current Cargo version:

```bash
bash scripts/smoke-canonical-installer.sh
```

This gate is expected to fail closed when `sebahrens/mini-agent` has no complete release containing
the platform archive and `SHA256SUMS`; do not publish or close the coordinate change in that state.

The smoke and checksum updater fail on HTTP errors before changing package metadata. The updater
downloads all required artifacts for the exact Cargo version, checks each release asset against the
release `SHA256SUMS` and (with a signed-in `gh`) its build-provenance attestation, and only then
writes any checksum. Run it with a signed-in `gh` so recipe digests are provenance-checked. It
then updates SHA256 checksums in:

- `packaging/aur/PKGBUILD`
- `packaging/conda/zerostack/meta.yaml` (source tarball)
- `packaging/conda/zerostack-bin/meta.yaml` (prebuilt binaries)
- `packaging/homebrew/zerostack.rb`

It also regenerates `packaging/aur/.SRCINFO`.

### Recipe digest lifecycle

Package recipes are refreshed only by `just post-release`; never copy a digest from an older
release or compute one by hand.

| State | Recipe `sha256` values | `check-package-metadata.py` result |
|---|---|---|
| After `just sync-version` / `just release`, before the GitHub release exists | placeholder `0000…0000` under the new `vX.Y.Z` URLs | Passes in default and `--ref-type tag` modes (the pre-tag gate). |
| After `just post-release` | digests of the published `vX.Y.Z` artifacts | Passes; `just post-release` ends by running the checker with `--require-release-digests`, which rejects any remaining placeholder. |
| Any state | a digest identical to one recorded at the previous release tag under the new version's URLs | Fails: the recipe is stale and must be refreshed by `just post-release`. |

The stale-digest comparison reads the previous `v*` tag's recipes from Git history, so it needs a
checkout that has tags (`git fetch --tags`); a shallow, tag-less clone skips that comparison but
still enforces the placeholder rule.

### Publishing to package registries

After `post-release`, commit the checksum updates and publish manually:

| Registry | Command |
|----------|---------|
| AUR | `cd packaging/aur && pkgctl aur publish zerostack-bin` |
| conda-forge | Submit a PR to `conda-forge/staged-recipes` |
| Homebrew | Push `packaging/homebrew/zerostack.rb` to the homebrew-tap repo |

Do not publish Homebrew install instructions until a canonical `sebahrens` tap exists and the
formula has passed its archive smoke there.

### Publishing to winget, scoop and npm

Every manifest is rendered from the published release's own checksum manifests, so a digest can
never be copied from an older release by hand. `scripts/render_package_manifests.py` refuses a missing,
duplicated or malformed digest, a version that is not a release version, and any placeholder left
unfilled; `scripts/tests/test_render_package_manifests.py` pins that. Run these after `just post-release`
(or against any published release) with the release's `SHA256SUMS` and `MSI_SHA256SUMS` downloaded:

```bash
python3 scripts/render_package_manifests.py winget --version X.Y.Z --msi-sums MSI_SHA256SUMS --out out/winget
python3 scripts/render_package_manifests.py scoop  --version X.Y.Z --sums SHA256SUMS --out out/scoop
python3 scripts/render_package_manifests.py npm    --version X.Y.Z --sums SHA256SUMS --archives archives --out out/npm
```

`--archives` is a directory holding the release's `mini-agent-<target>.tar.gz` files; the npm renderer
checks each against `SHA256SUMS` before it extracts the binary into the platform package.

| Channel | Publish by hand (none of this is done by CI) |
| --- | --- |
| winget | Fork `microsoft/winget-pkgs`, copy the three rendered `sebahrens.MiniAgent*.yaml` files to `manifests/s/sebahrens/MiniAgent/X.Y.Z/`, validate with `winget validate`, and open a pull request. The installer is the verified MSI; it is unsigned, so expect SmartScreen reputation findings in the review. |
| scoop | Put the rendered `mini-agent.json` in a bucket repository's `bucket/` folder (your own bucket, or a pull request to an existing one). `checkver` and `autoupdate` are already in the template. |
| npm | Own the `@sebahrens` scope, then publish the five platform packages first and the wrapper last, each from its rendered directory with `npm publish --access public --provenance` (provenance needs a GitHub Actions publisher). The wrapper pins every platform package to the exact release version and has no `postinstall` script, so no byte is downloaded at install time and the archives' `SHA256SUMS` and attestation still cover what runs. |

After publishing, run a smoke on each channel on a clean machine (`brew install`, `npm i -g
@sebahrens/mini-agent`, `scoop install mini-agent`, `winget install sebahrens.MiniAgent`) and check
`mini-agent --version`, then update the install section of GET_STARTED.md. The self-update notice
classifies npm installs (any path under `node_modules`) and Windows installs as package-managed and
prints their own upgrade instruction; add an explicit scoop and winget case in `src/self_update.rs`
when the packages exist.

### ACP agent registry submission (manual)

`docs/acp-registry.json` is the repository's capability summary. Listing mini-agent in a public ACP
agent registry publishes to a third party, so it is a manual release step and is not automated:

1. After the release is public, confirm `docs/acp-registry.json` has the release version and that
   `scripts/ci/acp_smoke.py --binary <release binary>` passes for every client in `docs/agent/EDITORS.md`.
2. Read the registry's current submission rules (its repository README or contribution guide); each
   registry defines its own entry format, so translate the summary rather than copying the file.
3. The entry needs a stable launch contract: executable `mini-agent`, arguments `--acp`, and a download
   source for the verified release archive per platform (the archive names and `SHA256SUMS` above).
4. Open the pull request, then record the listing and the editor versions you confirmed in
   EDITORS.md ("Confirmed with" lines).

## Standalone commands

These are useful for partial workflows or recovery:

| Command | Purpose |
|---------|---------|
| `just sync-version` | Sync `Cargo.toml` version to packaging, VS Code, Windows, and ACP registry files; resets recipe digests to the placeholder when the version changes (no commit) |
| `just pre-release` | Same as `sync-version` (alias used by `release`) |
| `just release-candidate` | Dispatch the release candidate and the `release-gates` CI scope for the pushed tip of `main` (no tag, no release) |
| `just release-candidate-status` | List the CI and release-candidate runs for `HEAD` on `main` |
| `just add-tag` | Run `cargo test --locked`, validate, tag, and push the current Cargo version (no version bump) |
| `just remove-tag [VERSION]` | Delete a local + remote tag (interactive picker if omitted) |
| `just aur-checksums` | Update AUR checksums only |
| `just conda-source-sha256` | Update conda source tarball checksum only |
| `just conda-bin-checksums` | Update conda binary checksums only |
| `just homebrew-checksums` | Update Homebrew checksums only |
| `just release-checksums` | Download all exact-version inputs, then update every package checksum |
| `just aur-regen-srcinfo` | Regenerate `.SRCINFO` from `PKGBUILD` |
