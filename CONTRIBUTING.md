# Contributing to mini-agent

Thanks for helping. This file covers the rules every change must follow. By participating you
agree to the [Code of Conduct](CODE_OF_CONDUCT.md).

**Security problems are not reported as issues or pull requests.** Follow [SECURITY.md](SECURITY.md).

## Repository layout

The production Rust crate is the repository root (`Cargo.toml`, `src/`, `docs/`). The separate
`spike/` crate is a QuickJS research artifact and is never a production target.
[ARCHITECTURE.md](ARCHITECTURE.md) and [AGENTS.md](AGENTS.md) describe the design and its invariants;
the phase documents indexed in [docs/specs/00-index.md](docs/specs/00-index.md) are normative.

## Build and test rules

Run everything from the repository root:

```bash
cargo fmt                      # required before every commit
cargo test                     # type checking and tests in one pass
cargo install --path . --debug # the development build/install command
```

- `make check` runs `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and
  `cargo test --locked`, each through `scripts/check_once.py`. It fingerprints the working tree (the CI
  fingerprint rules: uncommitted edits count, docs and version-only bumps do not) plus `rustc --version`
  and the command line, and skips a check that already passed for the identical tree (markers in
  `target/.check-once/`). Use `--force` to rerun; failures are never recorded.
- The `--debug` install is the contributor build: faster to compile and keeps `debug_assert!`
  checks on. The README's `cargo install --path . --locked` is the end-user source install.
  In the dev profile mini-agent itself stays at opt-level 0 while dependencies build at
  opt-level 1 (a few hashing and retrieval crates at 3), so the TUI's text and terminal work runs
  optimized. The release profile uses opt-level 3 with thin LTO and one codegen unit, favouring
  speed over binary size.
- **Never** run `cargo build` or `cargo check`; `cargo test` catches type errors and runs the tests.
- **Never** use `--release` during development.
- CI also runs `cargo clippy --locked --all-targets -- -D warnings` across a matrix of feature rows
  (see `.github/workflows/ci.yml`). Code must compile warning-free with default features and with
  `--no-default-features`; gate optional code behind its owning feature.
- CI cost policy (enforced by `scripts/tests/test_phase6_ci_workflow.py`): the `test` job runs the
  full feature matrix on Linux but only the platform rows on macOS (default, `sandbox`, `js`,
  `js,sandbox` and the two `hooks` rows), because a macOS minute costs ten Linux minutes. The plain
  compile jobs (`clippy`, `test`, `all-features`, `parallel-test-smoke`, `mcp-stdio`,
  `lsp-lifecycle`, `windows-default-compile`, `windows-hooks-compile`) restore a compiled-dependency
  cache keyed by OS, runner image (`ImageOS`), feature row, toolchain and `Cargo.lock`. The Phase 6
  containment gates run with `cache: false` so their evidence is clean-room, and the native Linux
  gate keeps its own `ubuntu-22.04`-partitioned cache.
  A newer push to the same pull request or branch cancels the older CI run; tag pushes, the weekly
  schedule and manual dispatches are never cancelled (they also use their own concurrency group).
  The heavy Windows and macOS Phase 6 containment gates (`macos-worker-containment-gate`,
  `windows-worker-containment-gate`, `windows-general-sandbox-policy`, `phase6-cross-platform-gate`)
  run only on `v*` tag pushes, the weekly schedule and manual dispatch; `ci-success` treats them as
  skipped-by-design on pull requests and branch pushes. A release needs them to have passed for the
  exact tagged commit within 24 hours, either in the tag run or beforehand: run
  `gh workflow run ci.yml -f scope=release-gates --ref main` once the commit is on `main` and its
  push run is green. When both runs exist, the tag run skips everything they cover and runs only
  `changes`, `fmt` and `dependency-policy` (fresh advisories); any gap runs the full tag CI.
  The native Linux gate (`linux-sandbox-policy`) still runs on every push and pull request because
  Linux-only code cannot be compiled on a Mac, while the macOS gates can be reproduced locally on
  one. Run the full matrix by hand with `gh workflow run ci.yml` (scope `full`).
- CI wall-clock shape (mini-agent-nvnkx.8). Every job hangs directly off `changes`, so a run takes as long
  as its slowest job plus any wait for hosted-runner slots; most of the long tail is queueing for the
  small macOS pool, not compute. The `--features skills` row of `test` and `clippy` was removed because
  `skills` implies `js`, so it resolved to exactly the same feature set (and suite) as `js,skills`, which
  keeps the extra skill benchmark steps. That is 2 fewer Linux jobs per run and, by shrinking the
  concurrent job count, shortens queueing on busy days; nothing is lost in coverage. Expected saving
  is roughly 5-6 Linux runner-minutes (one 250-360 s suite plus its compile) per run, with only a small
  wall-clock effect: the estimate is reasoning, not a measured hosted run. The 25-minute median target
  needs further work that cannot be validated locally: sharing one compiled test binary per row between
  jobs (nextest archives), partitioning the default suite, and running the non-platform Linux rows only
  on schedule and tags. Containment gates, fingerprints and `ci-success` aggregation are unchanged.
- CI test-impact selection (`scripts/ci_scope.py`, `scripts/ci_fingerprint.py`; tests in
  `scripts/tests/test_ci_scope.py` and `test_ci_fingerprint.py`). The `changes` job classifies a push
  or pull request as `docs`, `tests` or `code`. `tests` means every non-docs path is test-only by
  path (`src/tests/**`, `*_tests.rs`, `src/**/tests/**`, `tests/**`); a production file with an
  inline `#[cfg(test)]` module is `code`, as is any mixed diff. A `tests` run keeps `fmt`/policy,
  Linux `clippy`, the Linux `test` rows, `all-features`, the Linux `parallel-test-smoke` and
  `linux-sandbox-policy`, and skips macOS/Windows rows, platform smokes, packaging, install, VS Code
  and the heavy gates. A test path whose name contains `windows`/`appcontainer`/`lpac` or
  `macos`/`seatbelt`, or whose file is gated as a whole by `#![cfg(...)]`, also runs that
  platform's rows. `scripts/ci_success.py` accepts the skips only for `tests` scope on push and
  pull request. Tags, the schedule, dispatch, an unresolvable base or any doubt run the full matrix.
  Two additional fail-safe checks narrow `tests` further: a balanced-paren scan of every
  `cfg(...)`/`cfg!(...)`/`cfg_attr(...)` call anywhere in the file (not only a leading
  `#![cfg(...)]`) — naming `windows`/`target_os = "windows"` or `macos`/`target_os = "macos"` keeps
  just that platform's rows, while `unix`, `target_family`, `target_vendor`, `target_env`,
  `target_arch`, or a `target_os` naming neither tracked platform cannot be attributed to one
  platform and keeps both; and, for a `src/`-rooted test path (a top-level `tests/*.rs` integration
  test is its own Cargo-compiled crate root with no `mod` declaration to check), the path must be
  reachable only through a `mod`/`#[path]` declaration chain that is itself `cfg(test)`-gated,
  directly or via a declaring file that is itself a test path — a missing declaration, one carrying
  a platform cfg, or one that is not `cfg(test)`-gated reports `code`, the full matrix.
- CI pass fingerprints: `clippy`, `test`, `all-features`, `parallel-test-smoke`, `mcp-stdio` and
  `lsp-lifecycle` start with `.github/actions/ci-fingerprint`. The fingerprint is the SHA-256 of the
  job id, feature row, runner OS/`ImageOS`/arch, `Cargo.lock`, `rust-toolchain.toml`, the workflow
  file and the tracked files of the job's input class (`production` excludes docs nothing reads and
  test-only paths; `production+tests` keeps tests). A successful push to `main` saves the marker
  `ci-pass-<job>-<fingerprint>` through `actions/cache`; later runs restore it lookup-only and skip
  the remaining steps with a notice naming the fingerprint. A pull request's own branch is deleted
  post-merge, so it cannot write that cache entry for main to see; instead it publishes its
  fingerprint as a build artifact named for the key. A push to main whose cache lookup misses asks
  `scripts/ci_pr_trust.py` whether the pull request that merged into this commit already proved the
  key through its own successful `pull_request` run at that PR's exact head SHA and, if so, treats
  it as a hit and saves the marker itself, so a merge that moved no code never re-runs what the PR
  already proved (mini-agent-di2xu). Every lookup fails open on any API error. Version-only release
  bumps hit the markers: `scripts/ci_fingerprint.py` excludes the exact `RELEASE_METADATA` paths
  (`docs/acp-registry.json`, `editors/vscode/package.json`, `editors/vscode/package-lock.json`,
  `packaging/aur/.SRCINFO`, `packaging/aur/PKGBUILD`, `packaging/conda/mini-agent/meta.yaml`,
  `packaging/conda/mini-agent-bin/meta.yaml`, `packaging/homebrew/mini-agent.rb`,
  `packaging/windows/README.md`, `.github/workflows/release.yml`,
  `scripts/tests/test_release_artifacts.py`) and hashes `Cargo.toml`/`Cargo.lock` with only the root
  package's own version replaced by a placeholder; a test fails if Rust sources ever read one of
  those paths. Tags may read markers but never write them (a marker is only written by a push to
  main for identical inputs, so it is the same evidence on a tag); the schedule and dispatch neither
  read nor write. The Phase 6 containment gates and `linux-sandbox-policy` never use markers (they
  keep running on tags). Editing the workflow or the action invalidates every marker.
- Dependency changes go only in the root `Cargo.toml` and `Cargo.lock`. Reuse existing dependencies
  instead of adding a second version, and keep optional or platform-specific dependencies behind
  their feature or target.
- Changes under `scripts/`, `.github/workflows/`, `packaging/` or the release documents are covered by
  `python3 -m unittest` suites in `scripts/tests/` and by `python3 scripts/check-package-metadata.py`.

### Toolchain

`rust-toolchain.toml` pins the compiler (currently `1.96.0`, with `rustfmt` and `clippy`) and CI
honours it through rustup. **Homebrew's `cargo`/`rustc` ignore that file**, so a Homebrew install
silently builds with whatever version Homebrew ships and Clippy/rustc differences then appear only
in CI. Check what you are using with `cargo --version` and `rustc --version` (the CI `test` job
prints both at the start of each row). To get the pinned toolchain, install
[rustup](https://rustup.rs) and put `~/.cargo/bin` ahead of `/opt/homebrew/bin` in `PATH`; inside
the repository `cargo --version` then reports the pinned channel (rustup installs it on first use).
The pin stays for CI reproducibility. Compile-time measurements made on a different compiler are
only indicative.

### Compile time and disk use

- A full harness build (`cargo test --no-run`) is dominated by the serial rustc frontend and by
  monomorphising async/generic dependency code, not by any one test module; the measurements and
  the parallel-frontend and crate-split evaluation are recorded in
  [docs/decisions/2026-10-19-crate-split-and-parallel-frontend.md](docs/decisions/2026-10-19-crate-split-and-parallel-frontend.md).
- `target/` is never pruned by Cargo: every feature row, profile and `RUSTFLAGS` variant keeps its
  own hashed artefacts, and it can reach hundreds of GB. Sweep it periodically. Either use
  `cargo sweep --time 14` (the `cargo-sweep` tool; it also prunes registry dependencies), or run
  `python3 scripts/sweep-target.py`, which lists stale incremental-compilation directories and
  mini-agent's own hashed outputs older than 14 days. It is a dry run by default; add `--apply` to
  delete and `--days N` to change the cutoff. Deleted artefacts are simply rebuilt on demand.
  Do not sweep while a build or test run is in progress, and use a separate `CARGO_TARGET_DIR` for
  a local feature-row matrix so rows do not share (and constantly rebuild) one directory.

Scope local test runs to changed modules and their affected callers. Several libtest filters can
run together, for example `cargo test --bin mini-agent -- find_files retry --test-threads=1`.
Choose feature rows that exercise changed cfg boundaries, and retain integration and native
containment coverage for affected contracts. Broaden coverage for shared startup, protocols,
features or dependencies when needed, with the reason recorded. Reuse passing results until
new edits, failures or review findings justify another run; do not repeat the full suite per bead.
Parallel Cargo runs need separate target directories or serialization so one feature build cannot
replace the binary another integration test is using. Hosted CI supplies the required platform
matrix; a local focused test result does not establish that the whole matrix passed.

## Tests and documentation

- Write tests for new non-TUI production code. A bug fix needs a regression test that fails without
  the fix.
- Changes to the JS runtime, broker, protocol or sandbox must preserve the
  [Phase 6 security invariants](docs/specs/phase-6-brokered-js-runtime.md) and be tested both at the
  Rust unit level and through a contained-worker integration test (`src/extras/js/tests/`).
- Update `docs/` when behaviour or contracts change: `docs/agent/` for user documentation,
  `docs/specs/` for normative contracts, and add new modules to the relevant document.
- Add a line to `CHANGELOG.md` under `## [Unreleased]` for user-visible changes.

## Issue tracking with beads

Work is tracked with [beads](https://github.com/steveyegge/beads) (`bd`) in an embedded Dolt
database under `.beads/`. Do not create markdown TODO lists.

```bash
bd ready                  # find available work
bd show <id>              # read the issue (its description is the spec)
bd update <id> --claim    # claim it
bd close <id>             # close it once the change and its tests land
```

Run `bd prime` for the full workflow. Do not switch this repository to a shared or server Dolt mode.
GitHub issues are welcome for bugs and feature requests from people without tracker access.

## Commits and pull requests

- Run `cargo fmt` and `cargo test` before committing.
- Use a conventional prefix (`fix(scope):`, `feat(scope):`, `docs:`, `test:`, `ci:`) and reference
  the beads id or GitHub issue in the subject.
- Explain the root cause and the fix in the commit body.

mini-agent is licensed under [GPL-3.0-only](LICENSE); contributions are accepted under the same
license.
