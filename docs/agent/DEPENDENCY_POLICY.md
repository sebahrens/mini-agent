# Dependency security and license policy

The root `Cargo.lock` defines the application dependency graph. CI rejects a
manifest that cannot resolve with `--locked`, audits that exact file, applies
license and source rules from `deny.toml`, and fails if any policy command
changes the lockfile.

## Enforced gates

- `cargo audit` fails for all RustSec vulnerabilities, including low and
  unscored findings, unsound advisories, and yanked releases. It fetches a
  fresh advisory database for the root scan and reuses that snapshot for
  every tracked nested `Cargo.lock`. These independent lockfiles cover the
  QuickJS research harness and standalone tests and optional features of
  the patched dependencies. Cargo ignores them when building the application.
- `cargo deny --locked check bans licenses sources` rejects wildcard version
  requirements, unapproved licenses, unknown registries, and unknown git
  sources. Git exceptions must pin a full revision.
- `cargo deny check advisories` refreshes advisory and yank data after the
  locked metadata preflight. A final `git diff -- Cargo.lock` prevents this
  networked scan from silently changing the reviewed dependency snapshot.
- Direct unmaintained dependencies fail. Transitive unmaintained notices are
  visible warnings and must be assessed when their parent dependency is
  updated.
- `python3 scripts/check_feature_graph.py` enforces the supported feature
  relationships, verifies every optional dependency through its owning
  feature's semantic closure, and runs focused `cargo tree
  --no-default-features` checks. It also normalizes the required test and
  Clippy matrices in `.github/workflows/ci.yml` and verifies their Cargo steps
  consume `matrix.features`, so optional JS, skill, embedding, MCP, ACP, and LSP
  dependencies cannot leak into disabled rows and required CI rows cannot
  silently disappear or become disconnected from their commands.
- Every Clippy feature row, and the complete `--all-features` union in the
  `all-features` job, runs `--all-targets -- -D warnings`, including dead-code
  checks in production and tests. Three retained feedback
  actor variants have individual production-only `expect(dead_code)` attributes
  tied to `mini-agent-kv9me`; a new production consumer makes its expectation
  unfulfilled and requires removing it. No feature row disables dead-code checks.

The Monday scheduled CI run executes the dependency gate even when no source
or lockfile changed, together with the other drift-detection jobs (the harness
regression, the parallel test smoke and the Phase 6 containment gates). Pull
requests and pushes run it as part of normal CI whenever code changed.

`cargo audit` does not provide a `--locked` option: it reads a lockfile directly.
CI therefore uses `cargo audit --file Cargo.lock`, preceded by
`cargo metadata --locked --all-features`. The `--locked` flag on the
`cargo install` commands locks the policy tools themselves, not the project.

## Exceptions

Fix or replace the dependency first. If a temporary exception is unavoidable:

1. Add one entry to `dependency-exceptions.toml` with an exact advisory or
   SPDX ID, exact `crate@version` (or exact HTTPS source URL), accountable
   `@github-handle`, rationale and removal plan, creation date, and expiry.
2. Project the same exception into both advisory ignore lists, the exact
   `licenses.exceptions` entry, or the exact source allow-list entry as
   appropriate.
3. Keep the duration at 90 days or less. Renewals require a new review and
   updated rationale; expired entries fail CI.
4. Assign the owner to remove the exception and dependency projection before
   expiry.

`python3 scripts/check_dependency_policy.py` rejects orphaned projections,
missing projections, malformed ownership, overlong durations, and expired
entries. `python3 scripts/tests/test_check_dependency_policy.py` proves that a
synthetic denied license, advisory at any severity, unknown git source, and
expired exception are rejected.

## Updates

Dependabot opens weekly Cargo and GitHub Actions updates. Minor and patch
updates may be grouped; major updates remain separate pull requests so their
security and compatibility impact is reviewed independently. No dependency
updates are auto-merged.

Cryptographic digest consumers use the shared `src/hex.rs` encoder instead of
crate-specific formatting traits. This keeps stored IDs, trust records, and
wire-visible hashes as stable lowercase hexadecimal when digest crates change
their output types.

The bounded headless output-schema validator reuses the exact `jsonschema =
"=0.49.9"` version already reviewed for Windows worker policy validation. Its
direct dependency is now available on every platform, including minimal builds,
with default retrieval features disabled. An application-owned denying retriever
also rejects resource access explicitly. This promotion adds no lockfile package
or version change; the ordinary all-target license/source and feature-graph gates
remain authoritative.

Tool versions are pinned under `[workspace.metadata.dependency-policy]` in
`Cargo.toml`. Update the pin and CI install command together, review the
tooling changelog, then run:

```bash
python3 scripts/tests/test_check_dependency_policy.py
python3 scripts/check_dependency_policy.py
cargo metadata --locked --all-features --format-version 1 > /dev/null
cargo audit --file Cargo.lock
git ls-files -z -- '*/Cargo.lock' | while IFS= read -r -d '' lockfile; do
  cargo audit --no-fetch --file "$lockfile"
done
cargo deny --locked check bans licenses sources
cargo deny check advisories
git diff --exit-code -- Cargo.lock '*/Cargo.lock'
```
