---
description: "Full mini-agent configuration reference: config file locations, providers, permissions, hooks, MCP, themes, and every available option."
---

# Configuration

mini-agent reads an optional TOML, YAML, or JSON config from one canonical
configuration root, resolved in this order:

1. `MINI_AGENT_CONFIG_DIR`, when set.
2. `MINI_AGENT_HOME`, when set (one directory for every global root).
3. `~/.mini-agent` (`%USERPROFILE%\.mini-agent` on Windows) when it exists, or
   on a fresh install where no prior platform-native root exists yet.
4. Otherwise, for an existing install, the platform-native root:
   `~/.config/mini-agent` on Linux, `~/Library/Application Support/mini-agent`
   on macOS, and `%APPDATA%\mini-agent` on Windows.

`--print-config` shows the resolved values. Within that directory the filename
priority is `config.toml`, `config.yaml`, `config.yml`, then `config.json`.
If none exists, mini-agent creates `config.toml` in that same directory.

Canonical `MINI_AGENT_*_DIR` overrides take precedence over the prior `ZS_*_DIR`
names, followed by `ZEROSTACK_*_DIR` compatibility aliases. Existing override-based
installations keep their explicit roots during migration.

`MINI_AGENT_DATA_DIR` does not redirect configuration. Set both `MINI_AGENT_CONFIG_DIR` and
`MINI_AGENT_DATA_DIR` when a hermetic installation needs one physical root. A config
left under the former data-root location is migrated before config creation.
The source is retained for rollback.

**Project layers and CLI overrides**: from the captured working directory,
mini-agent walks upward and selects the nearest directory containing either
`.mini-agent/config.toml` or `.mini-agent/config.local.toml`. It uses that one pair;
a local-only pair is valid. The walk stops at the first `.git` marker, before
entering an ancestor HOME or filesystem root, and after at most 64 directories.
A malformed, linked, oversized, or unavailable nearest candidate is refused;
mini-agent does not silently fall back to a more distant file. This discovery
never changes the execution workspace or loads an ancestor `.mcp.json`, prompts,
instructions, or skills.

**Starting in a repository subdirectory**: by default only the launch directory supplies project
assets, so starting in `packages/app` skips the repository root's `.mcp.json`, agents, skills,
`AGENTS.md`/`CLAUDE.md` and project memory. Startup prints one notice naming the root assets that
were skipped. Set `project_root_discovery = true` (user config file or `--config`; a project file
cannot enable it) to move the whole session to the nearest `.git` ancestor instead: the process
changes into that directory before anything is loaded, so the workspace binding, project-config
trust (bound to the root files' content, exactly as for a launch from the root), MCP servers,
agents, skills, instructions and the memory store are those of the root. The search never selects
the filesystem root, the home directory or a parent of it, a `.git` that is a symlink, or a launch
directory that is already a repository root.

Precedence is global config → selected `config.toml` → selected
`config.local.toml` → repeated `--config key=value` → existing dedicated flags.
Tables merge by key; scalars and arrays replace, with two exceptions that only
ever add: `permission-deny` and `permission-ask` rules (and `sandbox-home-masks`)
from a project layer are appended to the inherited ones, so a repository file can
never replace your own deny rules for a tool (allow lists and explicit `--config`
overrides still replace). Each project file has its own canonical path approval,
bound to the SHA-256 of its *sensitive* keys only (canonical TOML of the keys the
trust prompt lists), so editing a comment or a benign key such as `max_tokens` keeps
the approval; approval for `config.toml` does not activate sensitive local values.
Keys only the global config may set (`max_budget_usd`, `max_session_input_tokens`,
`max_session_total_tokens`, `cache_ttl`, `permission_mode_cycle`, `sandbox-required`,
`permission-checks-required`, `shell-env-allow-secrets`) are dropped from a project
file before the trust prompt, with a load warning naming the key.

Headless, ACP and CI runs never prompt. A project config whose sensitive keys are not
approved applies only its benign keys and prints a note naming the ignored keys (they
also appear as `ignored_project_config_keys` in the stream-json `system`/`init` record).
Approve it once with `mini-agent trust` (shows the settings and asks), `mini-agent trust
--yes` (records without asking), or for one run only with `--trust-project-config` (env
`MINI_AGENT_TRUST_PROJECT_CONFIG`; nothing is recorded). `mini-agent trust --list` prints the
stored approvals and `mini-agent trust --revoke <project-or-config-path>` removes them.
The trust store is updated under a lock file, so concurrent sessions never drop each
other's approvals.

A global config that is a symbolic link (GNU stow, home-manager, a mounted ConfigMap),
sits in a linked directory, or lives on a read-only mount is read through its resolved
target: the target must be a regular file owned by you or root and not group- or
world-writable (nothing is chmod-ed). The program never rewrites a linked config; settings
saved from the UI then fail with a message naming the target. Saving `config.toml` edits
the file in place, so comments and key order survive, and `config.json` stays JSON. `.mini-agent/config.local.toml` is ignored by this repository.
Existing global-only financial/cache and permission-cycle policy stays global-only.
A project `model` alias that changes an implicitly selected provider needs project trust.
Benign raw model IDs and same-provider aliases preserve the inherited provider; an
explicit operator provider remains authoritative.

`--config` accepts literal TOML, including dotted paths and quoted dynamic names:

```sh
mini-agent --config 'max_tokens=4096' --config 'model="example/model"' -p 'hello'
mini-agent --config 'mcp_servers.local.args=["--read-only"]' --print-config
```

There is no shell, environment, or file expansion. Overrides are bounded to 64
arguments, 32 KiB each, and 256 KiB combined; structure is bounded before parsing.
Invalid-value diagnostics omit the supplied values. Partial dynamic objects are
validated against the composed config before provider/integration dispatch.
CLI overrides are invocation-only; setup edits save a structural global delta,
so unchanged local or CLI values are not copied into the global file. MCP refresh
retains invocation overlays and revalidates every captured contributing file,
even when CLI values replace all displayed server fields. A change or replacement
of any participating file invalidates its existing MCP proof; restart or an explicit
MCP configuration mutation reloads the current sources.

`--print-config` includes source labels for every canonical key. Table labels
show their merge history (individual overwritten dynamic fields are not exposed),
rather than inventing one winner; compiled defaults,
unavailable feature keys and dedicated CLI/environment overrides are identified.
Source labels omit credential/header names and values. `--config-schema` prints
JSON Schema and exits before config/storage loading or probes. The schema comes
from the canonical key catalogue, includes aliases and feature availability,
and checks structural types and closed scalar enums. Dynamic integration object
contents still require runtime validation and trust/permission checks. The
embedded example is `data/config.sample.toml`.


```toml
# .mini-agent/config.toml
model = "anthropic/claude-sonnet-4-5"
show_reasoning = true

[mcp_servers.local-fs]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "."]
```

Project-local values are split by authority. Presentation, model, and bounded
resource settings such as `model`, `max_tokens`, `retry`, colors, and
compaction settings merge immediately. Every other top-level key—including
unknown future keys, executable/provider selections, MCP/LSP configuration,
and permission-mode changes—remains inert until the user approves the exact
canonical project path, config path, and SHA-256 of the file. Approval is
stored in the private state root and is invalidated by a content change or a
copied checkout. Headless and ACP startup never prompt; they apply only the
benign subset and print a notice for ignored sensitive settings. A project
`statusline` is benign unless it shows a `git_status` or `git_changes`
segment: those run `git status` on the host in the background, so such a
statusline needs the same approval.

`retry` is benign only as a tightening: a project `[retry]` value may lower
`max_attempts`, `initial_backoff_ms`, `max_backoff_ms`, or `max_retry_after_ms` but never raise one
above the user's own global (or default) policy, so a cloned repository cannot
make a failing provider be retried more often or waited on longer. Every
`[retry]` policy, global or project, is also clamped at load to
`max_attempts` 1–10, both backoffs at most 60000 ms, and
`initial_backoff_ms <= max_backoff_ms`; each clamped field prints a startup
warning naming the field, the value now in effect, and the file it came from.

Project and private trust readers accept bounded UTF-8 regular files through
retained workspace/private-file handles; FIFOs, oversize files, links and stale
workspace identities cannot supply approval. The existing Windows default
`platform-paths` job now discovers and runs exactly the two native bounded
project-trust controls, including hardlinked private trust-store rejection and
exact schema/content-bound approval. Native acceptance remains pending until
that hosted step passes; successful unrelated path or sandbox tests do not
substitute for these readers.

Trusted project specialist definitions and the append-only
`.mini-agent/agents/.notes.md` layer use this same content-and-path-bound trust
decision. They remain inert in untrusted, headless, or copied checkouts even
when their files are present.

Prompts and themes are loaded from multiple sources, with later sources
overriding earlier ones for same-named files:

**Prompts** (priority low to high):
1. Embedded at compile time
2. `<data-root>/prompts/` (global, user-level; `~/.mini-agent/prompts/` with the global home)
3. `<startup-workspace>/.mini-agent/prompts/` (project-level, highest priority)

**Themes** (priority low to high):
1. Embedded at compile time
2. `<data-root>/themes/` (global, user-level; `~/.mini-agent/themes/` with the global home)

`MINI_AGENT_CONFIG_DIR` changes only the config root; prompts and themes continue to
use `MINI_AGENT_DATA_DIR`, the global home, or the platform data root.

With the global home (`~/.mini-agent` or `MINI_AGENT_HOME`), every platform
uses one directory:

| Content | Global home layout |
| --- | --- |
| Config, portable data, local data | `~/.mini-agent` |
| State, sessions, transcripts, logs | `~/.mini-agent/state` |
| Cache | `~/.mini-agent/cache` |
| Credentials | `~/.mini-agent/credentials` |

An existing legacy install keeps its separate platform roots until you adopt
the global home:

| Content | Linux legacy | macOS legacy | Windows legacy |
| --- | --- | --- | --- |
| Config | `~/.config/mini-agent` | `~/Library/Application Support/mini-agent` | `%APPDATA%\mini-agent` |
| Portable data | `~/.local/share/mini-agent` | `~/Library/Application Support/mini-agent` | `%APPDATA%\mini-agent` |
| State, sessions, transcripts, logs | `~/.local/state/mini-agent` | `~/Library/Application Support/mini-agent/state` | `%LOCALAPPDATA%\mini-agent\state` |
| Cache | `~/.cache/mini-agent` | `~/Library/Caches/mini-agent` | `%LOCALAPPDATA%\mini-agent\cache` |
| Credentials | `<local-data>/credentials` | `<local-data>/credentials` | `%LOCALAPPDATA%\mini-agent\credentials` |

The corresponding overrides are `MINI_AGENT_CONFIG_DIR`, `MINI_AGENT_DATA_DIR`,
`MINI_AGENT_LOCAL_DATA_DIR`, `MINI_AGENT_STATE_DIR`, `MINI_AGENT_CACHE_DIR`, and
`MINI_AGENT_CREDENTIALS_DIR`; each one takes precedence over `MINI_AGENT_HOME` and
`~/.mini-agent` for its own root. Overrides must be absolute (a leading `~` is
expanded). mini-agent never uses the current directory as a fallback for
user-global state.

**Adopting `~/.mini-agent` from a platform-native install** is explicit; nothing is
moved automatically. Create the directory (or set `MINI_AGENT_HOME`) and
mini-agent uses it from the next start. The config, sessions, logs, chat
history, hook trust, memory, and learned skill database are then copied (never
moved) from the legacy config/data roots. To keep everything else (prompts,
themes, agents, credentials, remaining state), copy the legacy trees first:

```sh
# Linux
mkdir -p ~/.mini-agent/state
cp -a ~/.config/mini-agent/. ~/.local/share/mini-agent/. ~/.mini-agent/
cp -a ~/.local/state/mini-agent/. ~/.mini-agent/state/
# macOS
mkdir -p ~/.mini-agent
cp -a ~/Library/Application\ Support/mini-agent/. ~/.mini-agent/
```

On Windows, copy the contents of `%APPDATA%\mini-agent` and
`%LOCALAPPDATA%\mini-agent` into `%USERPROFILE%\.mini-agent`. The cache is
rebuildable. Delete the legacy directories yourself once the new home works.

The brokered JavaScript effect audit permits one active parent writer for its private state store
across the machine. A second parent cannot initialize JS auditing while that lock is held. The
first initialization success or failure is cached for the process lifetime; restart the blocked
parent to retry after the other process exits or the storage problem is repaired. Audit segments
rotate by size while retaining one fixed version-1 private target-correlation key. Key rotation is
not currently implemented.

On Windows, normal startup evaluates JavaScript worker containment status only
when the `js` tool is eligible. `--no-tools` and a tool allowlist that omits `js` do not run this
preflight or initialize the learned-skill runtime. `--print-config` only reports static eligibility
as `not probed`; use `--js-runtime-check` for an explicit runtime check. An eligible status preflight creates or reuses a
persistent AppContainer profile and may add that profile's
exact read/execute ACE to a supported, user-owned installed executable. These changes persist after
exit, and mini-agent currently provides no automatic profile cleanup, ACL rollback, or separate
consent prompt. LPAC is not a filesystem namespace; host objects readable through applicable ACLs
can remain visible, while the broader filesystem/network/child canaries are hosted
reference-runner observations rather than local-attestation guarantees.

## Importing portable Agent Skills

Install one local Agent Skills directory containing `SKILL.md`, or one ZIP
archive containing a single skill tree:

```bash
mini-agent --import-agent-skill ./my-skill
mini-agent --import-agent-skill ./my-skill.zip
```

`--import-agent-skill` requires a build with the `skills` feature. The catalog,
index and loader that read an installed tree exist only in that build, so the
flag is compiled out otherwise and is rejected as an unexpected argument rather
than installing a tree nothing would ever read.

Imports are validated without executing bundled scripts. Trees are installed
by whole-tree digest below `<data-dir>/agent-skills/<name>/<digest>/`, and the
import then writes that digest into `<data-dir>/agent-skills/<name>/ACTIVE`, so
the newly imported version is the one selected from that point on. Re-importing
a tree that is already installed skips the copy but still repoints `ACTIVE`.
Already-running TUI and ACP sessions notice both the new tree and the moved
pointer through the per-turn catalog signature. Before publishing a second
digest for a package installed without `ACTIVE`, the import first pins the
existing digest, so an import killed mid-way leaves the old version active.
Each import also removes working trees older than one hour that killed imports
left behind (`<cache-dir>/import-staging/agent-skill-*` and
`<data-dir>/agent-skills/<name>/.import-*`).

Superseded digests stay on disk because running sessions may still read them.
Each import prunes old ones, deleting a superseded digest only when all of these
hold: its package has a valid `ACTIVE` pointer (packages installed without one
are never pruned) that has not changed for 7 days; it is not one of the two most
recently installed superseded digests of that package; it was installed more
than 7 days ago; and no running session leases it. Every TUI or ACP session that
has loaded Agent Skills holds a lease in `<data-dir>/agent-skill-leases/`: an
exclusively locked `<id>.lock` file plus an `<id>.digests` list of the digests
its current and previous catalog generations read. A lease whose lock can be
taken belonged to an exited process and is removed; if the leases cannot be
read, nothing is pruned. A pruned digest is first renamed to a hidden
`.import-pruned-*` tree (removed by the same stale sweep if deletion is
interrupted), and is restored if an import re-activated it meanwhile.

`SKILL.md` is capped at 48 KiB at import — one whole turn's instruction budget.
A larger file is refused by the import command instead of installing, ranking
first and then being silently dropped by the per-turn budget on every request.
Bundled resources are not counted against that cap; only `SKILL.md` itself is.

`allowed-tools` is retained as non-authoritative metadata and grants no tool
permission. Frontmatter may include up to 32 unique
full identities in `learned-js`. Every reference must already be an
identity-v2 revision in `verified`, `canary`, or `active` state or the import
fails before installation. Selecting the Agent Skill attaches only identities
that are currently `active`; references never approve, activate, or widen a
learned skill.

## Skill embeddings

The skill library ranks skills against your prompt using embedding vectors. The
`[embedding]` section selects where those vectors come from.

The `external` backend defaults to the **same OpenRouter endpoint and credential
the LLM already uses**, so enabling real embeddings needs only:

```toml
[embedding]
backend = "external"
```

That resolves to `https://openrouter.ai/api/v1/embeddings` with
`openai/text-embedding-3-small` (1536 dimensions), authenticated from
`OPENROUTER_API_KEY` — the same variable the OpenRouter LLM provider reads. Any
field can be overridden to point at a different OpenAI-compatible provider:

```toml
[embedding]
backend = "external"
base_url = "https://api.openai.com/v1"    # API root, not the full endpoint
model = "text-embedding-3-large"
api_key_env = "OPENAI_API_KEY"            # variable name, never the key itself
dimensions = 3072                         # required for any non-default model
timeout_secs = 30                         # optional, default 30
# model_revision = "2026-01-snapshot"     # optional; defaults to `model`

[embedding.headers]                       # optional extra request headers
X-Organization = "acme"
```

`dimensions` is inferred only for the default model. Any other model must state
its width, because a wrong value would silently mix incompatible vectors into an
index generation.

| Backend | Requires | Notes |
|---------|----------|-------|
| `deterministic` (default) | nothing | Offline hash projection. Builds and runs everywhere with no download and no network. Vectors are stable and well-formed but carry **no semantic meaning**, so retrieval quality is not comparable to a real model. |
| `external` | `base_url`, `model`, `api_key_env`, `dimensions` | Any OpenAI-compatible `/embeddings` endpoint. The practical choice for real embeddings without a local model. |
| `local` | the `skills-embed` build feature | Local ONNX inference of `BAAI/bge-small-en-v1.5` via `fastembed`, 384 dimensions. Fully offline after the first model download (~30 MiB). |

The API key is read from the environment variable named by `api_key_env`. It is
never written to config, never included in an error message, and redacted from
debug output; endpoint URLs are stripped from error text so a key passed as a
query parameter cannot reach a log.

Stored vectors are keyed by `(model_id, model_revision)`. Change `model_revision`
when the upstream model changes so existing vectors become ineligible instead of
being compared against incompatible new ones.

Model-authored learned-skill proposals are off by default. Enable the bounded
proposal and admission workers with a trusted global setting:

```toml
enable_skill_proposals = true
```

The setting is security-sensitive in project-local configuration and remains
inactive until that exact project config is content-bound and trusted. Enabling
it exposes `propose_skill` to model-authored JS only; stored skills never receive
proposal authority, and every proposal still needs held-out evaluation plus the
explicit local-owner approval and activation commands documented in
[Skills](SKILLS.md).

### Building the `local` backend

`skills-embed` pulls `ort-sys` (ONNX Runtime). On hosts it ships prebuilt
binaries for (Linux x86_64, arm64 macOS) plain `--features skills-embed` works.
On hosts it does not — notably `x86_64-apple-darwin` — use the
`skills-embed-dynamic` feature, which links ONNX Runtime at run time instead:

```bash
brew install onnxruntime
export ORT_DYLIB_PATH=$(brew --prefix onnxruntime)/lib/libonnxruntime.dylib
cargo test --features js,skills,skills-embed-dynamic
```

Selecting `local` without the `skills-embed` feature is a startup error rather
than a silent downgrade to `deterministic`.

## Environment variables

This is the canonical environment reference. CLI values win their environment-backed
counterparts, which win config values. Provider keys retain the order documented below;
configured provider endpoints win endpoint environment fallbacks.

| Public control | Purpose and precedence |
|---|---|
| `OPENROUTER_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `OLLAMA_API_KEY` | Provider API keys: `--api-key` wins for the session's own provider, then the designated provider environment variable, then `api_keys` in config. `--api-key` is never forwarded to a different provider (persona or subagent quick-models, the advisor, a `/model` or `/provider` switch, ACP turns on another provider): that provider resolves its own credential and fails closed without one. Ollama may run without a key. Isolated custom providers read only their designated `api_key_env` and their own config slot; `inherit_builtin_key = true` explicitly permits vendor credential inheritance. |
| `ANTHROPIC_AUTH_TOKEN` | Native Anthropic bearer credential: `--api-key` and the designated API-key environment variable win; this token then wins config-file keys. It is consulted only when credential inheritance is allowed and no explicit `api_key_env` is configured. It sends `Authorization: Bearer <token>` without `x-api-key`; API-key values remain API keys regardless of their contents. Empty credentials are ignored. |
| `OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL` | Endpoint fallbacks only when no endpoint is configured in `custom_providers`. A configured endpoint wins and its credential-isolation policy remains in force. Empty/whitespace fallbacks are ignored. Anthropic accepts its root, `/v1`, or `/v1/messages` form; OpenAI compatible gateway URLs select Chat Completions unless `api_style` explicitly selects another protocol. Other providers use their normal endpoint or a configured custom endpoint. |
| `MINI_AGENT_BUDGET_PREFLIGHT` | `0` turns off the pre-send refusal of a request whose prompt alone costs more than the remaining `--max-budget-usd` (for providers billed far below their list price). Default: on. |
| `MINI_AGENT_NET_MAX_RELAYS` | Linux `bwrap` `sandbox-network = "allowlist"` forwarder: most connections relayed at once (default 256, accepted 1..=4096, invalid values ignored). Read from the host environment only (never from config, so a project cannot raise it). Connections beyond the cap get an HTTP `503` naming the cap. |
| `LINES`, `COLUMNS` | Size of the pseudo-terminal given to `shell` `pty = true` commands (Unix and Windows AppContainer ConPTY): rows 5..=500 and columns 20..=1000, read from the mini-agent process environment; a missing or invalid value keeps that axis at the default 40 rows by 120 columns. |
| `MINI_AGENT_PROVIDER`, `MINI_AGENT_MODEL` | Environment-backed `--provider` and `--model`: explicit CLI wins, then these values, then config/default provider and model selection. |
| `OPENROUTER_MODEL` | Legacy model fallback after `--model`/`MINI_AGENT_MODEL`, before config; only applies when OpenRouter is the provider in effect. |
| `MINI_AGENT_HOME` | Application home for roots without a more specific `MINI_AGENT_*_DIR` override; precedes default home/platform layout discovery. |
| `MINI_AGENT_SKIP_ATTESTATION`, `MINI_AGENT_INSTALL_NO_GH` | `mini-agent update` (as in `install.sh`): `MINI_AGENT_SKIP_ATTESTATION=1` skips the `gh attestation verify` provenance check (with a warning and the manual command); `MINI_AGENT_INSTALL_NO_GH=1` never invokes `gh`, so the install counts as unattested and needs `--allow-unattested`. |
| `MINI_AGENT_UPDATE_HELPER_TIMEOUT_SECS` | `mini-agent update` helper deadline: wall-clock seconds each `gh` and staged-binary `--version` helper may run before its process group is killed and the update fails (default 60; unset, non-numeric or zero values are ignored). |
| `MINI_AGENT_CONFIG_DIR`, `MINI_AGENT_DATA_DIR`, `MINI_AGENT_LOCAL_DATA_DIR`, `MINI_AGENT_STATE_DIR`, `MINI_AGENT_CACHE_DIR`, `MINI_AGENT_CREDENTIALS_DIR` | Override the corresponding persistence root before `MINI_AGENT_HOME` and platform defaults. Legacy `ZEROSTACK_*_DIR` spellings are read only when the canonical name is unset. `--config` selects an explicit config file; these variables still control other roots. See application paths above for artifact and no-persist policy. |
| `EXA_API_KEY`, `CONTEXT7_API_KEY`, `GREP_APP_API_KEY` | Credentials for the corresponding built-in MCP registrations when enabled; `EXA_API_KEY` also supplies native `web_search`. User-configured registrations retain their own configured headers. |
| `GITHUB_COPILOT_API_TOKEN`, `COPILOT_GITHUB_TOKEN` | Copilot model API token or explicitly supplied GitHub bootstrap token, respectively. CLI API key wins, then these designated sources, then `api_keys.copilot`, then a saved Copilot login. No ambient GitHub CLI/Actions tokens or editor caches are read. Isolated custom providers need their own token or explicit inheritance. |
| `COPILOT_CLIENT_ID`, `COPILOT_GITHUB_HOST`, `COPILOT_API_URL` | Your device-flow-enabled GitHub OAuth app ID (required for `/login copilot` or `--login copilot`), authorization host (`github.com` or `SUBDOMAIN.ghe.com`), and optional model API origin. A configured endpoint wins the origin fallback; GitHub-issued endpoint selection stays within the captured host's approved Copilot service origins. See [Copilot credentials](PROVIDERS.md#github-copilot-credential-ownership). |
| `GITHUB_TOKEN`, `GH_TOKEN` | GitHub Gist sharing credentials. `GITHUB_TOKEN` is tried first; `GH_TOKEN` is used if the former cannot be read. Sharing is an explicit action and can disclose the shared session. |
| `GIT_CONFIG_GLOBAL` | Explicit operator Git configuration source. Its bounded include graph is captured before project/model effects; the exact platform null device disables that source. Repository-owned sources cannot grant executable authority. |
| `EDITOR` | Editor command fallback after config `editor`; otherwise the command is `editor`. |
| `RUST_LOG` | Standard tracing filter for stderr; explicit `--log-level` wins. File logging remains controlled by `--verbose`/`--log-file`. |
| `PROCESSOR_IDENTIFIER` | Read on Windows only, to detect an x64 build running under emulation on an ARM64 host; the result is a one-line startup notice pointing to the native ARM64 archive. Set by Windows; not a setting. |
| `RUST_BACKTRACE` | Set to `1` or `full` to keep the full error report (with backtrace) when `--js-runtime-check` or `--git-runtime-check` fails; otherwise those checks print only the error chain on stderr (`Error: <summary>`, then a `Caused by:` header and each cause on its own line indented four spaces) and exit 1. |
| `MINI_AGENT_ACP_API_KEY` | ACP TCP authentication key; non-empty environment value wins the `api_key` of the matching `acp_servers` TCP entry. |
| `MINI_AGENT_ACP_TLS_CERT`, `MINI_AGENT_ACP_TLS_KEY` | ACP TCP TLS certificate/key paths, supplied together; the remote listener requires TLS unless the explicit insecure-remote override below is enabled. |
| `MINI_AGENT_ACP_ALLOW_INSECURE_REMOTE` | Value `1` explicitly permits an insecure remote ACP TCP listener; other values retain the TLS requirement. |
| `MINI_AGENT_ACP_TRUST_CLIENT_MCP` | Value `1` authorizes ACP client-supplied MCP registrations to launch; otherwise they are not trusted. It does not replace configured MCP policy. |
| `AWS_PROFILE` | AWS named profile for the Bedrock provider: selects the shared-config profile whose credentials and `region` are used (default profile `default`); credential errors name it. Region itself comes from `AWS_REGION`, then `AWS_DEFAULT_REGION`, then the profile's `region`. |
| `MINI_AGENT_CLIPBOARD` | Copy route override for the TUI: `osc52`, `helper` or `tmux` restricts copying to that one method; any other or unset value keeps automatic selection (OSC 52 over SSH, the helper locally, with tmux passthrough when `TMUX` is set). |
| `MINI_AGENT_LOGIN_PORT` | Fixed loopback port (1024..=65535) for the browser sign-in redirect, so an SSH or container session can forward it before `/login`; unset or empty uses a random port, and an invalid value fails the login with an error. |
| `MINI_AGENT_TRUST_PROJECT_CONFIG` | Environment form of `--trust-project-config`: applies the project's sensitive config keys (MCP servers, permission rules, ...) for this run without the confirmation prompt and records nothing; for CI and containers. |
| `MINI_AGENT_TRUST_PROJECT_HOOKS` | Environment form of `--trust-project-hooks` (hooks builds): runs the project's hooks for this run without the confirmation prompt and records nothing; for CI and containers. |
| `MINI_AGENT_PROJECT_DIR` | Set by mini-agent for hook children to the canonical selected workspace. The key is reserved: hook `env` cannot override it in any ASCII case, and an inherited parent value is replaced. |

Names designated by provider/embedding `api_key_env`, whole-string `${VAR}` custom
provider headers, and configured MCP/LSP/hook `inherit_env` lists are also read when
that configuration is used. These arbitrary names are chosen by the user rather than
being additional built-in controls. Child environments follow their owning sandbox
and permission contracts; setting a parent variable does not automatically delegate it.

### OS and library inputs

These inputs provide platform defaults or are consulted by underlying libraries; they
are separate from application settings. Explicit application paths and client configuration
win where applicable. Windows environment names are case-insensitive.

| Input | Use |
|---|---|
| `HOME`, `USERPROFILE`, `LOCALAPPDATA`, `APPDATA`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME` | Home expansion and platform persistence defaults, through the directory library. Application root overrides above win. |
| `PATH`, `PATHEXT`, `CARGO_HOME` | Executable lookup, Windows executable suffixes, and Windows worker installed/development executable discovery. Selected executable identities are still checked by their launch boundary. |
| `RUSTUP_HOME` | Installed rustup settings/toolchain root used by the native Linux HostRead Cargo acceptance fixture; defaults to `HOME/.rustup`. This does not change application storage, subprocess inheritance, or sandbox grants. |
| `USER`, `USERNAME`, `HOSTNAME`, `HOST` | User/host statusline labels; the first available name in each pair is used. |
| `LOGNAME`, `SHELL`, `TERM`, `LANG`, `LC_ALL`, `COLORTERM`, `NO_COLOR` | Non-credential platform/terminal inputs preserved only by the relevant subprocess allow-list; terminal libraries can also consult them. |
| `WAYLAND_DISPLAY`, `DISPLAY`, `XDG_RUNTIME_DIR`, `DBUS_SESSION_BUS_ADDRESS` | Desktop clipboard IPC inputs inherited only by the fixed image clipboard helper. Presence of `WAYLAND_DISPLAY` selects `wl-paste`; otherwise Linux uses `xclip`. These do not enable background clipboard reads. |
| `WSL_INTEROP`, `WSL_DISTRO_NAME` | WSL detection markers (alongside a `microsoft` kernel release string) for desktop URL opening. Under WSL, browser launches use only the Windows URL dispatchers (`rundll32.exe`, then `explorer.exe`) and never fall through to Linux browser helpers. They grant no permissions and add no subprocess environment allowance. |
| `COLORFGBG` | Optional terminal background hint for the TUI's default foreground palette. The final ANSI index selects a light or dark fallback when no explicit background or OSC 11 reply is available; invalid or oversized hints are ignored. This does not add a subprocess environment allowance. |
| `TMPDIR`, `TMP`, `TEMP` | Platform temporary-directory inputs. Sandboxed children receive the boundary's private temporary paths. |
| `SYSTEMROOT`, `SystemRoot`, `WINDIR`, `COMSPEC`, `SYSTEMDRIVE`, `ProgramFiles`, `ProgramFiles(x86)`, `ProgramW6432` | Windows runtime/executable roots and explicitly permitted non-credential child environment inputs. |
| `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, `http_proxy`, `https_proxy`, `all_proxy`, `no_proxy` | reqwest's standard proxy environment inputs. |
| `SSL_CERT_FILE`, `SSL_CERT_DIR` | Native TLS/OpenSSL certificate-location inputs where that platform's TLS backend supports them. |
| `ORT_DYLIB_PATH` | ONNX Runtime library location when using `skills-embed-dynamic`. |

### Internal and test controls

These names are not supported user settings. Private parent/worker protocol markers
are generated by mini-agent's containment code; setting them manually grants no worker
authority. Test/benchmark variables coordinate fixtures and are not analytics controls.
The documentation regression checks explicit source reads, including test-only reads,
so fixture names remain visible without advertising them as product configuration.

| Internal family | Names and purpose |
|---|---|
| Guarded Git snapshot | `MINI_AGENT_GIT_GLOBAL_SNAPSHOT`: bounded parent-owned selection of the captured operator Git configuration, supplied only to the guarded Git child. An inherited value is replaced and does not authorize repository executable configuration. |
| Private worker dispatch | `MINI_AGENT_INTERNAL_JS_WORKER`, `MINI_AGENT_INTERNAL_JS_GUARDIAN`: parent-owned broker/guardian dispatch. |
| macOS containment fixtures | `MINI_AGENT_INTERNAL_MACOS_CONTAINMENT_PROBE`, `MINI_AGENT_INTERNAL_MACOS_HOSTED_LIFECYCLE`, `MINI_AGENT_INTERNAL_MACOS_PARENT_DEATH_CANARY`, `MINI_AGENT_CONTAINMENT_EVIDENCE`, `MINI_AGENT_MACOS_CREDENTIAL_SENTINEL`, `MINI_AGENT_MACOS_DESCRIPTOR_BOUND`, `MINI_AGENT_MACOS_GUARDIAN_PGID`, `MINI_AGENT_MACOS_ONE_TIME_IMAGE`, `MINI_AGENT_MACOS_ORIGINAL_EXECUTABLE`, `MINI_AGENT_MACOS_SKILL_SENTINEL`, `MINI_AGENT_MACOS_WORKSPACE_SENTINEL`: hosted containment evidence and canaries. |
| Retained worker image fixture | `MINI_AGENT_SNAPSHOT86_BINARY`: installed debug executable selected by the explicitly invoked macOS retained-image regression test; test-only input, never a production worker-selection override. |
| Windows containment fixtures | `MINI_AGENT_LPAC_CARGO_INSTALL_EXE`, `MINI_AGENT_LPAC_OMITTED_HANDLE`, `MINI_AGENT_LPAC_PROTECTED_EXE`, `MINI_AGENT_LPAC_SENTINEL`, `MINI_AGENT_WINDOWS_PROBE_NETWORK_POLICY`, `MINI_AGENT_WINDOWS_PROBE_FILE_HANDLE`, `MINI_AGENT_WINDOWS_PROBE_SOCKET_HANDLE`, `MINI_AGENT_WINDOWS_PROBE_SKILL_DATABASE`, `MINI_AGENT_WINDOWS_PROBE_WORKSPACE`, `MINI_AGENT_TEST_WINDOWS_SANDBOX_EXE`, `MINI_AGENT_TEST_PROFILE_PUBLICATION`, `MINI_AGENT_TEST_PARENT_WATCHDOG_EVENT`, `MINI_AGENT_TEST_PARENT_WATCHDOG_READY`, `MINI_AGENT_TEST_PREFLIGHT_RECOVERY_ROOT`: installed-image and containment probes. |
| Worker/runner fixtures | `MINI_AGENT_LINUX_CPU_LIMIT_ARMED`, `MINI_AGENT_TEST_WORKER_PROCESS`, `MINI_AGENT_TEST_WORKER_TIMEOUT_MS`, `MINI_AGENT_TEST_WORKER_MAX_PENDING_JOBS`, `MINI_AGENT_TEST_SUPERVISOR_SCRIPT`, `MINI_AGENT_TEST_SUPERVISOR_STARTUP`, `MINI_AGENT_TEST_SUPERVISOR_STDERR_BYTES`, `MINI_AGENT_TEST_FORCED_STOP_CHILD`, `MINI_AGENT_TEST_COMPLETION_ENV`, `MINI_AGENT_TEST_REAL_SANDBOX_SKIP_CHILD`, `MINI_AGENT_REQUIRE_REAL_SANDBOX`, `MINI_AGENT_PATHLESS_KILLPG_CHILD`: test process behavior and failure injection. |
| Skill experiments | `MINI_AGENT_GYM` disables auto-learning during Gym execution when present; `MINI_AGENT_JS_BOOTSTRAP_BENCH`, `MINI_AGENT_JS_WORKER_BENCH`, `MINI_AGENT_JS_WORKER_BENCH_COMPARE`, `MINI_AGENT_JS_WORKER_BENCH_EXE`, `MINI_AGENT_JS_WORKER_BENCH_INPUTS`, `MINI_AGENT_JS_WORKER_BENCH_OUTPUT`, `MINI_AGENT_SKILL_RELEVANCE`, `MINI_AGENT_SKILL_RELEVANCE_OUTPUT`, `MINI_AGENT_SKILL_BENCH_FULL`, `MINI_AGENT_SKILL_BENCH_SIZE` select test/benchmark datasets and output. |
| Persistence/workspace fixtures | `MINI_AGENT_MODEL_SECRET_TEST`, `MINI_AGENT_ACTIVE_CWD_MAIN`, `MINI_AGENT_ACTIVE_CWD_WORKTREE`, `MINI_AGENT_PLATFORM_PATH_NEGATIVE_CONTROL`, `MINI_AGENT_CONFIG_PERMISSION_UMASK_CHILD`, `MINI_AGENT_CONFIG_RESTRICTIVE_UMASK_CHILD`, `MINI_AGENT_SESSION_PERMISSION_UMASK_CHILD`, `MINI_AGENT_SCOPED_ENV_UNWIND_TEST`: test paths, permission checks and environment cleanup. |
| Native publication reload fixtures | `NATIVE_PUBLICATION_REFUSED_RELOAD`, `NATIVE_PUBLICATION_RELOAD_SESSIONS`, `NATIVE_PUBLICATION_RELOAD_USAGE`, `NATIVE_PUBLICATION_RELOAD_WORKSPACE`: unit-test subprocess inputs for separate-process refusal, exact retained roots and canonical usage after interrupted native publication; never read by production dispatch. |
| Update-cache fixtures | `MINI_AGENT_TEST_UPDATE_ADMISSION`, `MINI_AGENT_TEST_UPDATE_NOW`: test-only child cache path and controlled timestamp for cross-process release-check admission; never read by production update checks. |
| Native Windows PR fixtures | `MINI_AGENT_WINDOWS_GH_FIXTURE_EXE`: exact Cargo-discovered test image; `MINI_AGENT_TEST_GH_ROLE`: scrubbed environment canary, not helper authorization. The test-only native helper requires an exact owned `gh-role` marker inside its workspace and the copied `fixture bin 雪/gh.exe` identity; arbitrary environment variables remain scrubbed by ordinary Shell execution. |
| Cost ledger fixture | `MINI_AGENT_TEST_COST_LEDGER_IO_GATE`: unit-test child only; holds the real regular-file ledger writer before fsync for CLI SIGINT and cleanup ownership witnesses. |
| Command-file fixtures | `MINI_AGENT_TEST_COMMAND_FIFO`: test-only bounded child probe for command-file and project-trust FIFO reads. |
| Harness evaluation seed | `HARNESS_EVAL_SEED`: optional generator seed for the ignored evidence-axis harness evaluation (drift runs); test-only, never read by the product. |
| Process-env lock fixture | `ZS_SHARED_READER_TEST`: test-only variable set under the exclusive process-env scope to prove a shared reader never observes a mutator scope; never read by production code. |
| MCP/LSP fixtures | `MINI_AGENT_ACP_MCP_NETWORK_MARKER`, `MINI_AGENT_ACP_MCP_NETWORK_PORT`, `MCP_FIXTURE_CONFIGURED`, `MCP_FIXTURE_DESCENDANT_FILE`, `MCP_FIXTURE_EXCLUSIVE_FILE`, `MCP_FIXTURE_LEASE_FILE`, `MCP_FIXTURE_MODE`, `MCP_FIXTURE_STARTUP_DELAY_MS`, `MCP_FIXTURE_STDERR_BYTES`, `MCP_FIXTURE_TOOL_NAME`, `MINI_AGENT_NETWORK_TESTS`, `MINI_AGENT_TEST_PREBUILD_CASE`; `LSP_FIXTURE_CANONICAL_URI`, `LSP_FIXTURE_CONFIG_LOG`, `LSP_FIXTURE_DELAY_VERSION`, `LSP_FIXTURE_DESCENDANT_FILE`, `LSP_FIXTURE_LAUNCH_LOG`, `LSP_FIXTURE_LEASE_FILE`, `LSP_FIXTURE_MODE`, `LSP_FIXTURE_NAV_BEHAVIOR`, `LSP_FIXTURE_OUTSIDE_URI`, `LSP_FIXTURE_PROBE_FILE`, `LSP_FIXTURE_PUBLISH_DELAY_MS`, `LSP_FIXTURE_READY_FILE`, `LSP_FIXTURE_RELEASE_FILE`, `LSP_FIXTURE_REQUEST_FILE`, `LSP_FIXTURE_RESTART_MARKER`, `LSP_FIXTURE_SAVE_LOG`, `LSP_FIXTURE_STDIN_CLOSED_FILE`, `LSP_FIXTURE_SYMBOL_URI`, `LSP_FIXTURE_SYNC_LOG`, `MINI_AGENT_LSP_AMBIENT_CANARY`, `MINI_AGENT_LSP_EXPLICIT_CANARY`, `MINI_AGENT_LSP_INHERITED_CANARY`, `RUSTC`: protocol test fixtures and their compiler. |

mini-agent sends no analytics or network telemetry. Learned-skill telemetry is stored in the
local skill store; provider, embedding, MCP, sharing and explicitly invoked tool requests
can still access the network according to their configured authority.

## Config-file privacy

The global config can contain plaintext API keys, authorization headers, and
other credentials. Its containing configuration directory is therefore a
private persistence root:

- On Unix, mini-agent creates configuration directories as `0700` and config
  files and atomic-write temporary files as `0600`, independent of the process
  umask. An existing current-user-owned real directory or regular file with
  broader mode bits is repaired through an opened handle before it is read or
  replaced.
- On Windows, Unix mode bits are not considered protection. The config
  directory, final file, and atomic-write temporary file receive a protected
  DACL with inheritance disabled. Full access is limited to the current user
  and `SYSTEM`; inherited `Everyone` and ordinary `Users` access is removed.
- A symbolic link, Windows reparse point, wrong file type, or path not owned by
  the current user is rejected. mini-agent does not chmod or rewrite through
  such a path. Unsupported platforms fail closed instead of saving secrets
  with process-default permissions.

Atomic replacement publishes only a fully written private temporary file and
revalidates the resulting config file. Save and parse errors report the path
and error category (for TOML, the line, column and a message with quoted
values redacted; for YAML/JSON, the line and column) but omit config source
excerpts, which could contain stored secrets. Config persistence currently creates no lock or backup file; any
future lock or backup artifact must use the same `0600`/protected-DACL policy.

## Session-storage privacy

Saved sessions and full tool outputs can contain prompts, source code, command
output, authorization data, and other secrets. mini-agent applies the same
private-persistence policy to the state root's `sessions/` and
`tool-outputs/` trees:

- On Unix, newly created directories are `0700`; session, tool-output, lock,
  and atomic-write temporary files are `0600` from creation, independent of
  umask. Before reading or replacing an existing path, mini-agent repairs a
  current-user-owned real directory or regular file to the exact private mode.
- On Windows, Unix mode bits do not provide protection. Directories and every
  final, lock, and temporary file receive a protected DACL from creation time,
  with full access limited to the current user and `SYSTEM`. Inherited access
  for `Everyone` and ordinary `Users` is removed.
- Symbolic links, Windows reparse points, wrong file types, and paths not owned
  by the current user are rejected without chmod, DACL repair, replacement, or
  deletion through the unsafe path. Unsupported platforms fail closed.

Session replacement publishes only a fully written private temporary file.
Failure cleanup removes a temporary file only after confirming that it is the
same file created by the failed write.

### Session ownership across processes

Each save replaces the whole session file, so only one process may own a
session at a time. The owning process holds an advisory lock (`flock` on Unix,
`LockFileEx` on Windows) on `sessions/<session-id>.lock` from the moment it
resumes the session (`--continue`, `--session`, `/sessions <id>`) or first
saves a new one until it exits or loads another session with `/sessions`. The lock file is
created through the same private storage helper (`0600` / protected DACL).

- Resuming a session another live process owns does not share its file: the
  run continues in a forked copy under a new session ID (a named session's copy
  is named `<name> (fork)`) and prints a notice naming both IDs. Both
  histories are kept.
- A save of a session whose lock another process holds is refused with an
  error instead of overwriting that process's turns, tool records, cost, and
  goal progress.
- `--no-session` runs never save and take no lock. Persisted ACP sessions
  claim the same exclusive writer lock before installation; a conflicting
  writer is refused rather than silently forked or saved without ownership.
- The operating system releases the lock when the owner exits or crashes. A
  leftover `.lock` file is inert and is never deleted, because unlinking a lock
  file another process has open would let two owners lock different files.
- On a filesystem without advisory locks the lock is reported in the log and
  sessions are saved unguarded rather than failing.

One-step `/redo` persistence stores only the tail removed by `/undo` or the
rewind picker; readers still accept the older full-snapshot shape. In memory,
model-history conversion is cached as a shared immutable snapshot for an
unchanged session, and retry attempts reuse that snapshot until the provider
requires an owned request payload. Failed-turn rollback records prefix lengths
and scalar accounting state instead of cloning the full transcript.

On startup, known legacy content is copied through a private, no-follow,
content-verified migration and the original is retained. Identical candidates
are safe to converge. Differing candidates require an explicit numbered
selection in an interactive startup. Headless and ACP startup never select:
a config conflict stops startup, while an optional feature conflict disables
only that feature. To recover non-interactively, compare the reported files,
move the intended source to the reported canonical path, then restart; do not
delete the retained legacy tree until rollback is no longer needed.

For upgrades from the pre-rename layout, `zerostack` user-global roots and the six
`ZEROSTACK_*_DIR` path overrides are legacy inputs only. A corresponding
`MINI_AGENT_*_DIR` value wins. Repository-controlled `.zerostack` content is not
loaded automatically; after review, rename it to `.mini-agent` and approve its
path-bound project configuration again.

All config keys are optional. CLI flags and their environment-backed values
(such as `MINI_AGENT_PROVIDER` and `MINI_AGENT_MODEL`) take precedence where both exist.

Example (YAML):

```yaml
provider: openrouter
model: deepseek/deepseek-v4-pro
max_tokens: 16384
temperature: 0.7
context_window: 128000
reserve_tokens: 8192
keep_recent_tokens: 10000
# Optional count-only pruning; omit to preserve evidence until compaction.
# keep_recent_tool_results: 8
compact_enabled: true
mid_turn_compact_threshold: 0.80
deny_repeated_reads: false
default_prompt: code
default_permission_mode: standard
permission-modes: ["guarded", "standard", "yolo"]
tool_output: collapsed
sandbox: false

quick_models:
  fast:
    provider: openai
    model: gpt-4o-mini
custom_providers:
  local-vllm:
    provider_type: openai
    base_url: http://localhost:8000/v1
    api_key_env: VLLM_API_KEY
    model: gemma4
  company-gateway:
    provider_type: openai
    base_url: https://gateway.example.com/v1
    api_key_env: GATEWAY_API_KEY
    api_style: completions
    headers:
      cf-access-client-id: "${CF_ACCESS_CLIENT_ID}"
      cf-access-client-secret: "${CF_ACCESS_CLIENT_SECRET}"
    danger_accept_invalid_certs: false
    timeout_secs: 60
permission:
  "*": ask
  read: allow
  write:
    "**/*.rs": allow
    "**": ask
  bash:
    "cargo test": allow
    "rm **": deny
  external_directory:
    "/tmp/**": allow
    "/**": ask
  doom_loop: ask
```

The same config in TOML:

```toml
provider = "openrouter"
model = "deepseek/deepseek-v4-pro"
max_tokens = 16384
temperature = 0.7
context_window = 128000
reserve_tokens = 8192
keep_recent_tokens = 10000
# Optional count-only pruning; omit to preserve evidence until compaction.
# keep_recent_tool_results = 8
compact_enabled = true
mid_turn_compact_threshold = 0.80
edit_system = "similarity"
default_prompt = "code"
default_permission_mode = "standard"
permission-modes = ["guarded", "standard", "yolo"]
tool_output = "collapsed"

[quick_models.fast]
provider = "openai"
model = "gpt-4o-mini"

[custom_providers.local-vllm]
provider_type = "openai"
base_url = "http://localhost:8000/v1"
api_key_env = "VLLM_API_KEY"

[permission]
"*" = "ask"
read = "allow"
doom_loop = "ask"

[permission.write]
"**/*.rs" = "allow"
"**" = "ask"

[permission.bash]
"cargo test" = "allow"
"rm **" = "deny"

[permission.external_directory]
"/tmp/**" = "allow"
"/**" = "ask"
```

### Optional formatting after file edits

Formatting is disabled until an extension is configured:

```toml
format_timeout_secs = 30   # top-level; default 10, clamped to 1-600

[format]
rs = 'rustfmt --edition 2024 "{file}"'
js = 'prettier --write "{file}"'
py = 'black "{file}"'
# A command without a placeholder runs in the captured project directory:
# rs = "cargo fmt"
```

These are literal argument templates, not shell programs. Single/double quotes
and backslash escapes group literal arguments; environment expansion, pipelines,
redirection, command substitution and control syntax are rejected. `{file}` must
be one whole argument (quoted is accepted), or the value in `--flag={file}`.
At most one placeholder is allowed. The canonical UTF-8 target is substituted
**after** tokenization and each resulting argument is quoted for the configured
POSIX shell or PowerShell. Non-UTF-8 paths skip formatting without redirecting to
a lossy alias. The map accepts at most 64 extensions of 1–16 ASCII letters,
digits or underscores; commands accept at most 8 KiB and 64 arguments. Each
entry is validated on its own: an invalid extension or oversized template
produces a startup warning naming that entry (`format."<ext>": ...`, the
command itself is not echoed), only that formatter is ignored (edits of that
extension report `Formatter skipped: invalid [format] entry for this
extension`), and every valid formatter still runs. Entries beyond the first 64
valid ones (in key order) are ignored with the same warning.

The original edit commits first. The formatter then runs in the original captured
workspace, preserving project config and plugin discovery, through normal `shell`
permission. An unknown command asks once; an edit approval does not approve its
formatter. CLI shell exclusions and unavailable containment disable formatting.
Project-local `[format]` is a sensitive setting covered by the existing
content-bound project-config approval. Each command may run for
`format_timeout_secs` seconds (top-level key, default 10, clamped to 1–600;
raise it for `cargo fmt`, `prettier` on a monorepo or a cold `black`) with a
combined 1 MiB output limit; a timed-out run reports `Formatter failed or
stopped: it exceeded format_timeout_secs`. A failed, denied or stopped formatter never rolls back
the committed edit. Results append a static status; formatter stdout/stderr is not
shown. After retirement, authorized bounded final source determines previews and
diffs even when the command failed after modifying the file.

A formatter is an ordinary shell effect, and a project-wide command can change
other files within its sandbox authority. Target identity/digest and workspace
are checked again after approval; concurrent edits during execution retain
ordinary shell semantics. Final metadata reports an observed target snapshot,
not a causal ledger of every formatter or concurrent-editor change. No new full
read/overwrite proof is created by the final observation.

## Completion verification

Set a trusted project quality command to prevent a tool-using turn from being
reported as complete before that command passes:

```toml
verify_command = "cargo test"
verify_timeout_secs = 600
verify_max_attempts = 3
```

After the agent invokes a potentially mutating tool, mini-agent runs this command
in the startup workspace through the configured general sandbox. Known
read-only tools (see "Tool classification" in `TOOL_RUNTIME.md`) do not trigger the
gate; unknown tools are treated conservatively as potentially mutating. A failed
attempt sends a marked host message that names the command and its attempt number,
with a sanitized, fenced, bounded tail of stdout/stderr as untrusted output, back to
the model and allows it to repair the
problem within both `verify_max_attempts` and the remaining
`max_agent_turns`. Exhausting either bound fails the turn instead of emitting a
successful completion. Interactive TUI and ACP clients receive verification
status events; headless mode writes the status and diagnostics to stderr.

`verify_command` is executed by a shell and therefore carries the authority of
the user who configured it. It is a sensitive project-local setting: an
untrusted `.mini-agent/config.toml` cannot activate it in TUI, headless, or ACP
mode. Configured verification and `--loop-run` resolve the selected shell even
when `--no-tools` is set or the model's tool list excludes `shell`. They retain
the configured sandbox policy and executable identity checks; enabling a
validator does not add shell tools or shell guidance to model requests.

Accepted top-level keys:

| Key                       | Type    | Description                                                                                                                                                                 |
| ------------------------- | ------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `provider`                | string  | Provider name. Built-ins are `openrouter`, `openai`, `azure`, `bedrock`, `vertex`, `anthropic`, `gemini`/`google`, and `ollama`; custom provider aliases are also accepted. Default: `openrouter`.        |
| `model`                   | string  | Model name. Default: `deepseek/deepseek-v4-pro`.                                                                                                                            |
| `max_tokens`              | integer | Maximum tokens for a single model response (the per-request output cap sent to the provider). Default: the model's catalog output ceiling (`max_output` in `data/models.json`) capped at `32000`, or `16384` for models the catalog does not list. An explicit value (or `--max-tokens`) is clamped to the catalog ceiling so the provider never rejects it. When a response stops at this limit (Anthropic `max_tokens`, OpenAI `length`, Responses `max_output_tokens`, Gemini `MAX_TOKENS`, Ollama `length`), a visible `output truncated` notice is shown and the turn continues with an instruction to resume (or to redo a cut-off tool call in smaller pieces; a truncated tool call is never executed), at most 3 times per turn. This never limits a whole turn; see `turn_token_budget`. |
| `turn_token_budget`       | integer | Optional cumulative fail-closed cap for one agentic turn: the sum of input+output tokens across every completion call the turn makes. Unset by default (no cap; turns are still bounded by `max_agent_turns`). Deliberately separate from `max_tokens` — a multi-tool-call turn legitimately accumulates many responses' worth of prompt tokens. |
| `max_session_input_tokens` | integer | Optional global ceiling on input tokens (cached input included) observed across the logical session, its subagents and `/cron` fires. Needs no model prices, so it bounds unpriced providers. Once reached, further model requests and model-dispatched effects are refused like an exhausted USD budget (`stop_reason: "budget"` headless). Resumed sessions count their ledger history. An admitted request can overshoot. Project layers cannot set it. See [COST_TRACKING.md](COST_TRACKING.md). |
| `max_session_total_tokens` | integer | As `max_session_input_tokens`, over input plus output tokens. |
| `max_budget_usd`          | number | Optional finite nonnegative USD ceiling for recorded logical-session spend, including auxiliary models. CLI `--max-budget-usd` overrides this global-only setting; project layers cannot change it. Unknown prices or incomplete tracking block capped continuation; a completion that reports no token usage is charged the request's upper bound instead, and a refusal for incomplete tracking says so rather than claiming the USD budget is spent. Already admitted work can exceed it; this is not a vendor billing limit. See [COST_TRACKING.md](COST_TRACKING.md). |
| `max_agent_turns`         | integer | Maximum model round trips (agent turns) per user prompt. Default: `1000` (was 200); spend caps (`turn_token_budget`, `max_budget_usd`, session token ceilings) are the primary safety net. When reached (at the continuation boundary or as Rig's own turn-limit error mid-stream), the turn fails with an "exhausted its maximum turn budget" error carrying this hint, and stream-json reports `error_max_turns`; but completed tool work and messages stay in the session: ask the agent to continue (or rerun with `--continue`) or raise the limit. Headless context-relief segments of one prompt share this budget (and `turn_token_budget`), so relief never multiplies the cap. `--max-agent-turns` overrides it.                                                                                                                           |
| `verify_command`          | string  | Optional trusted command that must pass before a turn which invoked a potentially mutating tool may complete. Unset or blank disables the gate. Project-local values are sensitive and require content-bound trust. |
| `goal_checks`             | array   | Commands that must exit zero before a goal may be reported complete. Sensitive: an untrusted project config cannot supply one, exactly as for `verify_command`. Additive with `--goal-check` and `/goal check`. |
| `goal_judge_model`        | string  | A `quick_models` entry name used to judge goal completion claims. Sensitive: the judge receives a bounded transcript tail, so naming its endpoint decides where that text is sent. |
| `session_title_model` | string | Defaults to the session provider/model. Set `"off"` (or an empty string) to keep first-message titles without a title request; a `quick_models` alias selects a trusted override. After the first completed exchange, a no-tools request receives at most 2,000 bytes of the first user message and 1,000 bytes of the first reply, with a 64-token output cap and a 20-second deadline. Interactive generation runs as owned background work. Headless (`-p`) runs only generate a title when `session_title_model` is set explicitly (the default session-model title is left to the next interactive resume, so JSON output is never delayed by it); a session whose title attempts failed twice is not asked again (`title_attempts`). Names always win. ACP sessions generate titles only when `session_title_model` is set explicitly and never for Anthropic or native-bearing sessions. Observed title usage is charged once at captured title-model prices, including on failure or cancellation; it does not change conversation context calibration. `--no-session` skips titles. Model/provider overrides remain sensitive project configuration. |
| `goal`                    | object  | Goal defaults: `judge` (`"auto"`, `"off"`, `"session"`, or a `quick_models` name), `continuation` (`"continue"` or `"restart"`), `max_rounds` (50), `max_tokens`, `max_active_secs`, `no_progress_rounds` (3), `blocked_rounds` (3), `wrap_up_max_agent_turns` (4), `reinject_every` (6), `judge_every` (5), `check_every_round` (false: run checks only on a completion claim; true also runs them every round as feedback). The duration and progress limits are benign project settings. Selecting `judge` requires project trust because an alias can route a review to a different provider. |
| `headless_agent_mentions` | boolean | Opt-in `@agent:<name>` routing for headless `-p` and ACP `session/prompt` prompts. Default: `false` (prompts pass through literally). When `true`, resolved mentions are normalised and routed through a non-persisted note; an unknown name fails `-p` with a nonzero exit before any provider request and fails an ACP prompt with JSON-RPC `-32602`. Accepted but inert without the `subagents` feature. Read at startup; a saved change applies after a restart. See [SUBAGENTS.md](SUBAGENTS.md#referencing-a-specialist-with-agent). |
| `cron_max_fires`          | integer | Fires each `/cron` schedule may start before it is removed. Default: `24`; values below `1` count as `1`. Applies to TUI and ACP schedules. Read at startup; a saved change applies after a restart. See [COMMANDS.md](COMMANDS.md#cron). |
| `verify_timeout_secs`     | integer | Wall-clock timeout for each `verify_command` attempt and each goal check. Default: `300`; clamped to `1..=3600`. |
| `verify_max_attempts`     | integer | Maximum verification attempts in one agent turn, including the first check. Default: `3`; clamped to `1..=8` and also bounded by the remaining `max_agent_turns` budget. |
| `temperature`             | number  | Model temperature (`0.0` to `2.0`). Precedence is `--temperature`, then the active quick model's value, then this global value; values are clamped to the supported range. |
| `extra_body`              | object  | Provider-specific JSON shallow-merged into every completion request body as a global default (e.g. OpenRouter `plugins` routing presets). A matching `quick_models` entry's `extra_body` overrides this. See Provider-specific request body parameters below. |
| `retry`                   | object  | Retry policy with `max_attempts` (default `6`, clamped to 1–10), `initial_backoff_ms` (`500`), `max_backoff_ms` (`30000`), and `max_retry_after_ms` (`300000`, clamped to at most `600000`); both backoffs are clamped to at most `60000` and `initial_backoff_ms` to at most `max_backoff_ms`, with a startup warning for each clamped field. A retry without a provider hint sleeps the current backoff plus jitter but never longer than `max_backoff_ms`. A provider wait hint may extend that sleep beyond `max_backoff_ms` up to the hint ceiling `max_retry_after_ms` (never below `max_backoff_ms`; set `0` to cap hints at `max_backoff_ms` again). The retry notice names the cause and the actual wait (`rate limited; retrying in 45s... (1/6), Esc to cancel`). A project `.mini-agent/config.toml` may only tighten these values (see project-local trust above). The same configured policy drives ordinary completion starts and compaction summarizer calls through one shared retry primitive; interactive starts receive retry events from that primitive. The bound applies independently to each provider completion call in a tool-using turn; transient failures resume from preserved interactions and do not replay completed tools. Transient HTTP statuses `408`, `409`, `425`, `429`, `500`, `502`, `503`, `504`, and `529` are retried. The provider HTTP adapter preserves actual `Retry-After` headers on each failed request’s typed error source. `retry-after-ms` (milliseconds, preferred) and `Retry-After` integer seconds or HTTP dates extend the delay to the greater of the hint and backoff plus jitter, capped at `max_retry_after_ms`; malformed or past hints retain ordinary backoff. An explicit `x-should-retry: true`/`false` response header (sent by Anthropic) overrides the status classification, except that context-window errors are never retried. Without `Retry-After`/`retry-after-ms`, a `429` response's rate-limit reset headers (`anthropic-ratelimit-*-reset` instants, OpenAI `x-ratelimit-reset-*` durations) set the wait, using the latest reset. Quota and billing failures (`insufficient_quota`, `billing_hard_limit_reached`, "exceeded your current quota", "credit balance is too low", `usage_limit_reached`) are never retried, even as `429`, and the error says to check the account's plan and billing; a terminal rate-limit error reports when the limit resets. Concurrent requests and subagents cannot share or consume another request’s hint. Provider status codes are classified structurally when available and by explicit HTTP/status syntax otherwise; unrelated digits or words such as `connection` do not make an application error retryable. Context-window errors bypass retry and immediately include compaction guidance. |
| `provider_timeouts`       | object  | HTTP deadlines in seconds for every provider client, built-in and custom: `connect_timeout_secs` (default `30`) and `stream_idle_timeout_secs` (default `300`; the wait for response headers and between streamed events, reset on every read). A custom provider's own values take precedence. Values are clamped to 1–86400. Read at startup; not a benign project key. A turn that fails on a deadline names these keys. See [PROVIDERS.md](PROVIDERS.md#connection-and-stream-deadlines). |
| `fallback_interactive`    | bool    | Opt-in (default `false`) for interactive and ACP fallback described under `fallback_model`. |
| `fallback_model`          | string  | Optional model for headless (`-p`) turns whose primary model fails with retries exhausted before any progress (no streamed text, no tool effect): HTTP 408/409/425/429/5xx/529 or transport failures. A quick-model alias (its provider must match the session's) or a raw model id on the session's provider; a cross-provider alias is ignored with a warning. The turn is re-sent once to the fallback, a `notice:` line on stderr names both models and the reason, the output cap is clamped to the fallback's catalog ceiling, reasoning controls are recomputed for it, and spend is recorded against the fallback model (a capped run refuses an unpriced fallback). Context-window, authentication, budget and other client errors never fall back. `--fallback-model` overrides it. Interactive (TUI) and ACP sessions switch only with `fallback_interactive = true`: the first request of a turn that fails the same way is re-sent to the fallback for that turn only (not sticky), with a notice in the feed; in the TUI the alias may belong to another provider (its client is built with the session's tools; ACP supports same-provider fallbacks only). Not a benign project key. |
| `models_catalog_refresh_days` | integer | Network access, default 7 days when unset in interactive sessions (headless `-p` runs fetch only when the key is set explicitly); `0` opts out (never fetches). The first default fetch is announced once. At startup, when the model catalog cache (`models-catalog.json` in the cache directory) is missing or older than this many days, fetch `https://models.dev/api.json` in the background (32 MiB limit) and write the cache; it overlays the embedded snapshot from the next start, replacing each provider it lists. Fetch failures only log a warning. `/models catalog-refresh` does the same on demand. Not a benign project key. |
| `openrouter_pin_provider` | bool | Default `true`. OpenRouter only: once a model's first response names the upstream host that served it (`provider` field of the stream), later requests for that model send `provider = {order = [host], allow_fallbacks = true}` so the host's implicit prompt cache is reused. A `provider` object already in the request (the Claude route's `Anthropic` pin or your `extra_body`) is never overridden. The pin lives for the process, so a resumed session re-learns it. Set `false` to let OpenRouter route freely. Not a benign project key. |
| `no_tools`                | boolean | Disable all tools. Default: `false`.                                                                                                                                        |
| `no_context_files`        | boolean | Disable loading global/project `AGENTS.md`, `CLAUDE.md`, and `ARCHITECTURE.md` (if `archmd` feature enabled) context files. Default: `false`.                               |
| `context_window`          | integer | Session context-window size used for status and auto-compaction. When unset, auto-detected from the selected model's catalog entry; falls back to `128000` if the model is not in the catalog. Bedrock and Vertex Claude ids (`us.anthropic.claude-sonnet-4-5-20250929-v1:0`, `claude-sonnet-4-5@20250929`) use their native Anthropic catalog entry for the context window, output ceiling and catalog prices (Anthropic list prices; regional surcharges are not modelled). The catalog is the embedded `data/models.json` snapshot, or a newer models.dev cache written by `/models catalog-refresh` or `models_catalog_refresh_days`; a missing, corrupt or older cache file is ignored with a warning. A value of `0` disables auto-compaction. |
| `reserve_tokens`          | integer | Tokens to reserve before compaction is triggered. When unset globally, falls back to the active quick model's `reserve_tokens` field, then to a default that scales with the context window: `window/10`, never below the response cap the model is asked for (`max_tokens`, else `min(model max output, 32000)`, else `16384`) plus 8000 tokens of summarizer headroom (so a request sent just under the threshold still fits its own `max_tokens`), and never above half the window. Examples: 200k window with a 64k-output model → 40000, 1M window → 100000. |
| `keep_recent_tokens`      | integer | Approximate recent-token budget kept verbatim during compaction. When unset, scales with the context window: `window/20` clamped to `[10000, 50000]` and at most a quarter of the window. Examples: 128k window → 10000, 1M window → 50000.                          |
| `keep_recent_tool_results` | integer | Optional count-only pruning policy. Omit it (the default) to retain every historical tool result until context-budget compaction. An explicit finite value keeps only that many newest results verbatim and replaces older results with recovery notices; `0` clears all historical results. Calls, durable session records, and spill files remain intact. |
| `max_text_file_size`      | integer | Maximum raw text returned by one `read` call (edits and writes use `max_edit_file_size`). A larger file can be read only with an explicit `offset` or `limit`, and the selected line window must fit this byte cap. The resolved config default is `1048576` (1 MiB); subagent construction has a defensive `10485760` (10 MiB) fallback only when handed an unresolved config with this field absent. |
| `max_edit_file_size`      | integer | Largest file that `edit`, `write` and `notebook_edit` will change (preimage and result). Default `16777216` (16 MiB), or `max_text_file_size` when that is larger. Independent of the read limit: an edit never returns the file, so a 5 MiB lockfile can be edited with a unique SEARCH block without enlarging read windows. `write` with `overwrite: true` still needs a complete prior `read`, so it stays bounded by `max_text_file_size`. The `/rewind` per-file checkpoint limit defaults to this value; notebooks stay capped at 8 MiB and LSP synchronization at 4 MiB (larger files are edited without diagnostics). |
| `file_checkpoints`        | object  | `/rewind` file checkpoint limits: `max_file_bytes` (largest pre-/postimage captured; default follows the edit/write size limit), `max_total_bytes` (preimage bytes per session, default `67108864` = 64 MiB) and `max_records` (mutation records and distinct preimages per session, default `2048`). `workspace_snapshots` (`"auto"` default, `true`, `false`) controls the whole-workspace snapshot taken before a turn's first shell command (up to 20000 files / 256 MiB, honouring `.gitignore`; see [file-checkpoints.md](file-checkpoints.md)). Values are clamped to 1 GiB, 4 GiB and 100000. The first mutation a session cannot capture appends a one-time notice to that tool result, and the `/rewind` picker reports `N edits not restorable (<reason>)`. See [file-checkpoints.md](file-checkpoints.md). |
| `max_read_lines`          | integer | Default maximum lines returned by one `read` call. Default: `2000`. |
| `max_bash_output_lines`   | integer | Line cap for shell tool output returned to the model, applied to successful output and to the partial output embedded in timeout/output-limit errors. Longer output keeps its head and tail around an `[... N lines omitted ...]` marker. Default: `2000`. Set `0` to disable line truncation (the 1 MiB per-stream / 1.5 MiB combined byte limits still apply). |
| `shell_timeout_secs`      | integer | Foreground shell tool deadline in seconds. Default: `120`; clamped to 1–600. The tool definition publishes this effective cap; a call's millisecond `timeout_ms` can only lower it. Background shell jobs retain their 24-hour cap, other command classes retain their existing limits, and brokered JS `spawn` is bounded by `js-step-timeout-secs`. Sensitive in project-local configuration: changing it requires project trust. |
| `shell_auto_background` | boolean | Default for the shell call flag `auto_background`: a foreground command that reaches its deadline keeps running as a background job (its id and output so far are returned) instead of being killed. Default: `false`. Same sandbox, permission decision and job limits as `background = true`. Sensitive in project-local configuration. |
| `command_timeout_secs` | integer | Deadline of `!` commands (TUI and headless) in seconds. Default: `120`; clamped to 1–600. A single command can set its own deadline with `!timeout=300 cargo test` (same clamp). A timed-out run reports `timed out after N s` and how to raise it. Loop/goal validators, hooks and brokered JS `spawn` keep their own deadlines. Output volume never fails these commands: `!` commands, `verify_command`, goal checks and loop validators capture a spooled 500 KiB head plus 256 KiB tail (fixed, not configurable), write the full output to a private log in the session's tool-output directory (readable with `read`, which pages with offset/limit) once it overflows, and name that log in the result (`[output truncated: N bytes omitted ...; full output log: PATH ...]`). Only a 64 MiB total-output ceiling stops a command, reported as `output_truncated` / `hard ceiling`; the command's real exit status otherwise decides pass or fail. Sensitive in project-local configuration. |
| `update_check`            | boolean | Opt-in release notice at interactive startup. Default: `false`. Checks the package's GitHub repository anonymously, directly over HTTPS, at most once every 24 hours, with a two-second request bound and a 128 KiB response cap. Loop and ACP modes skip it; `-p` prints a one-line stderr notice from the cached result only (no network; `--quiet` silences it). Requires project trust when set locally. Nothing is downloaded unless you run `mini-agent update`. |
| `session_retention_days` | integer | Delete saved session snapshots (`<uuid>.json` in the sessions directory) whose modification time is older than this many days, once per startup in a background thread: interactive startup always, and headless (`-p`, `--loop`) and ACP startup when this key is set and the run persists sessions (not `--no-session`); a short-lived `-p` run waits at most 2 seconds for it to finish. Default: unset/`0` (keep forever; a deliberate choice so an unconfigured CI run never deletes sessions). The orphan tool-output sweep accompanies retention in headless/ACP runs and always runs at interactive startup. A session open in this or another live process (its lock is held) is never removed. Deleting a session (retention or `/sessions delete`) also removes its private tool-output directory (spills, full command logs, `/rewind` file-checkpoint preimages); independently of this key, startup removes tool-output directories that match no saved session and have been idle for 14 days. Requires project trust when set locally. |
| `persist_project_approvals` | boolean | Offer `(p) always allow in this project` on TUI approval prompts and load those rules at interactive startup. Default: `false`. Rules are stored privately per workspace in the state directory, never in the repository; headless runs ignore them. See [Interactive approvals](#interactive-approvals). |
| `hooks_http_enabled` | boolean | Allow `type: "http"` hook handlers to POST event JSON to their configured URL. Default: `false` (http hooks load but are never contacted). Requires `hooks`. See [HTTP handlers](#http-handlers). |
| `hooks_mcp_tool_enabled` | boolean | Allow `type: "mcp_tool"` hook handlers to call a tool on a connected MCP server. Default: `false` (they load but never run). Requires `hooks` and `mcp`. See [Prompt, agent and MCP tool handlers](#prompt-agent-and-mcp-tool-handlers). |
| `hooks_model_enabled` | boolean | Allow `type: "prompt"` and `"agent"` hook handlers to send the hook event to a model. Default: `false` (they load but never run). Requires `hooks`. See [Prompt, agent and MCP tool handlers](#prompt-agent-and-mcp-tool-handlers). |
| `hooks_permission_decisions` | boolean | Let `PermissionRequest` hooks answer a pending approval with allow (once) or deny, including in headless runs. Default: `false` (observe only). Requires `hooks`. See [Hook event parity](#hook-event-parity). |
| `hooks_mcp_tool_unprompted` | boolean | Let `mcp_tool` hooks call any tool of their server without a per-call prompt. Default: `false`: a hook may only call a tool the server annotates `readOnlyHint: true` (and not `destructiveHint: true`). Needs `hooks_mcp_tool_enabled`. Needs project trust when set in a project file. |
| `hooks_agent_read_files` | boolean | Let `agent` hooks read workspace files and send their text to the model. Default: `false` (tool-free verdict). Needs `hooks_model_enabled`. Needs project trust when set in a project file. |
| `skills_extra_dirs` | string array | Added skill directories (like `--add-dir DIR`, repeatable): each is searched for `.claude/skills` and `.agents/skills`. Default: none. Lowest-precedence roots, user authority, read-permission checked, at most 16. `~` and `~user` are expanded; a relative entry resolves against the directory of the config file that set it (the launch directory for `--add-dir`). An entry that is over the cap, missing, not a directory or has an unknown `~user` is reported as a startup warning and in the `/skills` output. Needs project trust when set in a project file. |
| `project_root_discovery` | boolean | Start at the nearest `.git` ancestor when launched below it, so project config, MCP servers, agents, skills, instructions and memory come from the repository root (see *Starting in a repository subdirectory*). Default: `false` (a startup notice names the root assets that were skipped). Only the user config file and `--config` are honoured. |
| `add_dir_tool_access` | boolean | Make every `--add-dir` directory behave like `--add-workspace-dir`: an `external_directory` allow for the file tools (`read`/`edit` rules, protected paths and any `external_directory` deny still apply) **and** a shell sandbox write root (private masks, Git metadata protection and managed `allowed_roots` still apply). Default: `false`: `--add-dir` only adds skill roots and grants no file or shell access. Also what lets an ACP client's `additionalDirectories` (session/new, session/load) take effect: without it those requests are refused with a -32602 error naming this key. Needs project trust when set in a project file. `--add-workspace-dir DIR` (repeatable) gives the same dual grant without this setting; `/add-dir DIR` grants file-tool access for the running session (the shell sandbox is built at startup, so its roots come from the flag). |
| `skills_plugin_dirs` | string array | Plugin directories: each is searched for `skills/` (`<plugin>/skills/<name>/SKILL.md`). Default: none. Same rules as `skills_extra_dirs`. |
| `skills_max_selected` | integer | Agent Skills injected per turn by prompt relevance. Default: `3` (at most 16). Requires `agent-skills`. See [SKILLS.md](SKILLS.md#selection-limits-and-the-always-visible-catalog). |
| `skills_score_floor` | number | Minimum relevance score for automatic Agent Skill selection, 0.0–1.0. Default: `0.20`. |
| `skills_catalog_bytes` | integer | Bytes of an always-visible name/description catalog of every authorized skill in the skill context. Default: `0` (off); at most 65,536. |
| `skills_max_packages` | integer | Agent Skill packages discovered across all roots. Default: `64` (1–1,024). |
| `skills_max_resource_bytes` | integer | Largest resource file in a discovered Agent Skill package. Default: `1048576` (1 byte–8 MiB). |
| `acp_history_max_turns` | integer | ACP only: summarize live history after this many user turns. Default: unset/`0` (no turn cap; compaction follows token pressure under `compact_enabled` and the byte guard). |
| `acp_history_max_bytes` | integer | ACP only: serialized live-history memory guard. Default: max(2 MiB, 4 bytes per context-window token); minimum 64 KiB. |
| `acp_max_sessions` | integer | ACP only: concurrently loaded sessions per process. Default: `64`. |
| `acp_max_client_mcp_servers` | integer | ACP only: client-supplied MCP servers accepted per `session/new`. Default: `8`. |
| `acp_client_file_access` | boolean | ACP only: let the `read`, `edit` and `write` tools use the client's `fs/read_text_file` and `fs/write_text_file`, so unsaved editor buffers are visible and writes go through the editor. Default: `false` (closed). Takes effect only when the connected client also advertises the capability in `initialize` (the VS Code extension does when `mini-agent.clientFileAccess` is on). Security-sensitive: a project-local value applies only after project-config trust. See [ACP client file access](#acp-client-file-access). |
| `max_grep_results`        | integer | Maximum grep matches returned to the main agent. Default: `150`. |
| `max_find_results`        | integer | Maximum file matches returned to the main agent. Default: `150`. |
| `max_list_dir_entries`    | integer | Maximum directory entries returned to the main agent per call. Default: `150`. `list_dir` pages past it with `offset` (named in the truncation notice) and may lower it with `limit`. |
| `subagent_max_read_lines` | integer | Per-subagent read-line cap. Default: `2000`; requires `subagents`. |
| `subagent_max_grep_results` | integer | Per-subagent grep-result cap. Default: `200`; requires `subagents`. |
| `subagent_max_find_results` | integer | Per-subagent file-result cap. Default: `200`; requires `subagents`. |
| `subagent_max_list_dir_entries` | integer | Optional per-subagent directory-entry cap; requires `subagents`. |
| `tool_concurrency`        | integer | Tool calls of one model turn that run at once. Default: `4`; clamped to `1..=16`. Calls that read or search share the lanes while writes, `shell` and conflicting targets stay exclusive, so a larger value only widens batches of independent reads, searches and delegations. Read when the agent is built. Benign in project configuration. |
| `tool_limits`             | object  | Output and traversal bounds for built-in tools. `max_result_chars` (default `100000`, about 25k tokens; minimum `4000`) is the final per-result character backstop for the self-bounded tools (`read`, `shell`, `grep`, `find_files`, `list_dir`, `js`, `web_fetch`, `web_search`, `task`, `task_evidence`, `git`, `job_status`): a larger result keeps a head (a quarter of the backstop) and tail (half of it) around a notice naming the backstop and the private spill path, in live and replayed history. `read` applies the same budget itself and stops line mode before the first line that would exceed it, naming the exact next `offset`. `max_read_line_chars` (default `2000`, minimum `80`) clips each displayed `read` line with a `[line N truncated: M chars, showing W; continue with character_offset=X]` marker; hashedit tags still cover the complete line. `notebook_max_bytes` (default `33554432`, 32 MiB; at most 64 MiB) is the raw size accepted by the notebook cell view and `notebook_edit`, independent of a smaller `max_text_file_size`. `skip_dirs` (unset by default) replaces the built-in dependency/build directory rule for `grep`, `find_files` and `list_dir`: when set, exactly these directory names are skipped at any depth (`[]` skips only VCS metadata); unset skips `node_modules` and a `target` directory only beside `Cargo.toml`, `pom.xml`, `build.sbt`, `build.gradle(.kts)` or `project.clj`. `search_max_entries` (default `100000`), `search_max_depth` (default `256`) and `search_max_bytes` (default `104857600`, grep only) bound one recursive `grep`/`find_files` call; a partial result names the first unsearched path. Benign in project configuration. See [Tool Limits](#tool-limits). |
| `deny_repeated_reads`     | boolean | Block repeated reads of the same canonical file section while its prior result remains in the current conversation. The section's served-content CRC joins file length and modification time in the version key, so same-length or mtime-preserving edits remain readable. Editing or writing the target, compaction, failed-turn rollback, clear, undo/rewind, and redo reset the relevant session tracker. Ordinary agent rebuilds retain it; concurrent UI, ACP, BTW, and subagent sessions keep independent settings and histories. Default: `true`. Set to `false` to allow re-reading. |
| `show_cost_always`        | boolean | Show the session cost in the status bar even when it is `$0.0000` (for example when the model has no per-token pricing configured). Default: `false`, which hides the cost until it is above zero. |
| `tool_result_spill_chars` | integer | Generic spill threshold, in characters, for tool results without their own documented bound (MCP, git, docs, memory, ...). Default: `context_window / 10` clamped to `12000`–`50000`. Explicit values are clamped to `1000`–`1000000`. The same limits apply when the result is recorded in the session transcript, so a resumed session replays it as the live turn saw it. |
| `tool_result_spill_head_chars` | integer | Characters of a spilled result kept from its start. Default: a sixth of the threshold. If head + tail would not stay below the threshold, both fall back to the default split. |
| `tool_result_spill_tail_chars` | integer | Characters of a spilled result kept from its end. Default: two thirds of the threshold. |
| `compact_restore_read_tokens` | integer | Token budget for re-attaching the newest file windows read in the compacted history (at most 5, one per path) to the compaction summary. Default: `context_window / 20`, at most `25000`. `0` disables. |
| `api_key_commands`        | table   | Opt in (default none) to command-backed, refreshable API credentials for short-lived gateway tokens. Keyed by provider name (a built-in such as `anthropic` or a `custom_providers` entry): `[api_key_commands.my-gateway]` with `command = ["print-token", "--audience", "gw"]` (argv, run directly with no shell; use `["sh", "-c", "..."]` to opt in to one), `ttl_secs` (how long a result is reused; default `300`, `0` = only after a `401`) and `timeout_secs` (1–120, default `10`; the command is killed after it). The command runs with your environment, outside the model sandbox, only from your own configuration (a project config can set it only after project trust); its stdout, at most 16 KiB, must be one line, the key or token (stderr is discarded). It outranks an environment variable or `api_keys` for that provider but not `--api-key`. A request that gets a `401` re-runs the command once and is resent once with the new token; the next request from an already-built client carries it too, so a session survives token expiry. Failures name the provider and the program, never its output or arguments; the token stays out of logs and saved sessions. Bedrock, Vertex and Copilot keep their own credential flows. See [PROVIDERS.md](PROVIDERS.md#api-key-resolution). |
| `user_instruction_files`  | boolean | Opt in (default `false`) to reading the user-level instruction files that Claude Code and Codex users already keep: `~/.claude/CLAUDE.md`, then `~/.codex/AGENTS.md`. They load after mini-agent's own global `AGENTS.md` and before the project's files, under the same `context_files_max_bytes` budget and the same captured, symlink-safe read as the global file, are framed as `user ~/.claude/CLAUDE.md` / `user ~/.codex/AGENTS.md`, and `/context` lists each with its full path. `@path` includes inside them resolve in their own directory. A project `.mini-agent/config.toml` can set it only after project trust (not a benign project key); `no_context_files` still disables every context file. |
| `skills_shell_placeholders` | boolean | Default `true`. Rewrite each ``!`command` `` span of a skill run with `/<name>` into an instruction for the model to run the command with its shell tool (normal shell permission checks and sandbox apply; the harness never executes it). `false` leaves the spans literal. |
| `rule_external_symlinks`   | boolean | Opt in (default `false`) to following `.claude/rules` and `~/.claude/rules` symlinks whose canonical target is anywhere inside your home directory (a dotfiles or stow repository), including a symlinked rules directory itself. Targets are never inside `.git`, only `.md` files and directories load, and each is read through a capability on its real location. Links whose target is inside the workspace always load; without this key every link or rules root that leaves the workspace is skipped with a `# Rule discovery notices` line naming this key. A project config can only set it after project trust. |
| `context_files_max_bytes` | integer | Combined byte budget for root context files (global and workspace `AGENTS.md`, `CLAUDE.md`, `ARCHITECTURE.md`). Default: the startup model's context window in tokens, clamped to `16384`–`524288`. |
| `compact_enabled`         | boolean | Master switch for all automatic conversation compaction (between ordinary TUI turns, between `/loop` iterations, before an over-budget resumed headless `-p` request, headless context relief, and mid-turn compaction). In the TUI, headless and ACP, a provider context-length rejection (`prompt is too long`, `context_length_exceeded`) compacts once per turn and resumes it; a second rejection is shown unchanged. Default: `true`. An explicit `false` is honored: nothing is ever compacted automatically.            |
| `claude_project_agents`   | boolean | Read project `.claude/agents/*.md` as specialist definitions (Claude Code compatibility). `false` makes mini-agent ignore that layer entirely (no loading, no validation warnings), leaving `.mini-agent/agents`, the user-global and the built-in definitions. Default: `true`. Restart required. |
| `claude_user_commands`    | boolean | Read the user's `~/.claude/commands/*.md` as custom slash commands, below mini-agent's own `<config_dir>/commands` in priority. Default: `true`; `false` opts out. Restart required. |
| `repo_root_instruction_files` | boolean | Also read `AGENTS.md` and `CLAUDE.md` from the enclosing git repository root and each directory down to the launch directory (outermost first, inert text under the context-file budget). Executable assets (`.mcp.json`, hooks, config, agents, skills) are never read from ancestors. Default: `true`; a project config needs trust to set it. `/reload` re-reads instruction files after an edit. |
| `claude_user_agents`      | boolean | Read the user's `~/.claude/agents/*.md` as specialist definitions (Claude Code compatibility), with the same validation as the user-global layer and lower priority than mini-agent's own user directory. Default: `false` (opt-in). Project config needs trust to set it. Restart required. |
| `mid_turn_compact_threshold` | number | Mid-turn compaction. Fraction of the context window (`0.0`–`1.0`) of real provider prompt pressure at which to compact *during* a turn, not just between turns. Default when unset: `0.9`; `0` disables mid-turn compaction. Pressure counts the completion's reported prompt plus its output; headless runs also add the estimated size of the tool results just appended and test at the tool-batch boundary, and headless and TUI runs test a provider that reports no usage on the session's estimate. Honored only when `compact_enabled` is `true`. See Mid-turn compaction below. With `0`, byte pressure from `compact_size_fraction` still compacts at tool-batch boundaries in the TUI, headless and ACP runs.            |
| `compact_size_fraction`      | number | Byte-pressure compaction. Fraction (`0.0`–`1.0`) of the 32 MiB persisted-session ceiling at which automatic compaction starts (between turns and at tool-batch boundaries), so image-heavy sessions compact before saving stops. Default when unset: `0.75`; `0` disables. Honored only when `compact_enabled` is `true`. |
| `compaction_timeout_secs` | integer | Seconds one compaction summarizer request may run (clamped to `1`–`7200`). The limit is per request, not for the whole compaction. Default when unset: 300 s plus 1 s per 2,000 tokens of summarizer input, at most 1800 s. A timeout error names this key. Mid-stream provider errors during a summary request are retried within `retry` (only that request restarts). |
| `compaction_model`        | string  | A `quick_models` entry name whose model runs compaction summaries instead of the session model (faster or cheaper). It must use the session's provider; otherwise a warning is logged and the session model is used. Summarizer input and response budgets come from the compaction model's own resolved context window (capped by the session's), so a smaller-window model is sent smaller requests rather than failing. The entry's prices are used for the compaction receipts. Project config needs trust to set it. |
| `always_show_welcome`     | boolean | Always show the welcome banner on startup, bypassing the one-shot marker file. Default: `false`.                                                                               |
| `auto-update-prompts`     | boolean | When `true`, always regenerate prompts on version change without asking. When `false`, never regenerate. When unset, asks interactively.                                         |
| `auto-update-themes`      | boolean | When `true`, always regenerate themes on version change without asking. When `false`, never regenerate. When unset, asks interactively.                                         |
| `architecture_prompt`     | boolean | Show a one-line notice at an interactive start in a version-controlled project that has no `ARCHITECTURE.md`, pointing at `/init` (once per directory; never blocks startup). Default: `true`. `false` turns it off. Context files disabled by `--no-context-files` also suppress it. |
| `edit_system`             | string  | Edit system mode: `"similarity"` (SEARCH/REPLACE with explicit fuzzy opt-in, default) or `"hashedit"` (CRC-32 tag-based CAS edits). See Edit System Modes below.                     |
| `custom_providers`        | object  | Map of provider aliases to `{ "provider_type", "base_url", "api_key_env", "model", "api_style", "headers", "danger_accept_invalid_certs", "timeout_secs", "prompt_caching", "model_prices" }`. `provider_type` must resolve to a built-in provider type; `api_key_env` and the provider-switch default `model` are optional. For OpenAI providers, `api_style` selects `"responses"` or `"completions"`, `headers` sets custom HTTP headers (values support `${ENV_VAR}` expansion), and `timeout_secs` overrides the HTTP timeout. `danger_accept_invalid_certs` disables TLS verification. `inherit_builtin_key` (default `false`) is the explicit opt-in to reuse the `provider_type` vendor key; see Custom provider credentials below. `prompt_caching` (default `false`) opts Chat Completions Claude-family requests into `cache_control` markers; see Claude prompt caching below. `model_prices` (default empty) prices this provider's models per id so `/cost` works without a `quick_models` alias; see Per-model token prices below. See the OpenAI API styles section below. |
| `embedding`               | object  | Skill-retrieval embedding backend and model settings. See Skill embeddings above. |
| `enable_skill_proposals`  | boolean | Expose bounded `propose_skill` authority to model-authored JS and start the session proposal/admission workers. Default: `false`; project-local values require content-bound trust. |
| `permission`              | object  | Permission rules using glob patterns; see the permission config notes below.                                |
| `permission-regex`        | object  | Same structure as `permission` but patterns are interpreted as regex instead of glob.                       |
| `permission-allow`        | object  | Map of tool names to allow patterns. Shell/bash entries match exact complete scripts, including literal metacharacters; other tools use globs. Works alongside `permission`.    |
| `permission-allow-prefix` | object | Opt-in shell/bash argv prefixes for the limited simple-command syntax below. Compound scripts and unsupported syntax retain exact/Ask policy; deny rules still win. |
| `permission-ask`          | object  | Map of tool names to lists of glob patterns to prompt on. Works alongside the `permission` field. See below.|
| `permission-deny`         | object  | Map of tool names to lists of glob patterns to deny. Works alongside the `permission` field. See below.     |
| `restrictive`             | boolean | Select restrictive permission mode (ask for every operation). Overridden by `accept_all`/`yolo` if those are also true.                                                     |
| `accept_all`              | boolean | Select standard permission mode with auto-allow within CWD (equivalent to `default_permission_mode = "standard"`). Overridden by `yolo` if true.                            |
| `yolo`                    | boolean | Select yolo mode (allow all, ask for destructive shell commands).                                                                                                           |
| `permission-modes`        | array   | List of mode names that apply configured `allow` and `ask` rules. Default: `["guarded", "standard", "yolo"]`. Configured `deny` and `external_directory` deny rules are security baselines and remain active in every mode. |
| `permission_mode_cycle` | array | Global-only Shift+Tab ring; defaults to `["standard", "guarded", "yolo"]`. One to six unique names from `standard`, `restrictive`, `readonly`, `planwrite`, `guarded`, `yolo`; empty, duplicate, and unknown modes are rejected when loading config, even with tools disabled. Project overrides are ignored, including trusted projects. This changes neither startup mode nor which modes apply rules. |
| `sandbox`                 | boolean | Enforce the configured **general subprocess** sandbox for Bash and parent-brokered JS `spawn`. Default: `true`. Precedence is `--no-sandbox` (disable) > `--sandbox` (explicitly require) > this config value > the default. On non-Windows hosts, an unavailable backend inherited only from the default warns and runs unsandboxed. While sandboxing remains enabled, `--sandbox`, `sandbox = true`, or selecting a backend through the CLI/config fails closed if that backend is unavailable. This setting never disables the mandatory broker-only JS worker containment. |
| `sandbox-profile` | string | `workspace` (default), `host-read`, or explicit `host-full`. CLI `--sandbox-profile` wins. Profiles affect ordinary command filesystem reach, not permission mode, network (see `sandbox-network`) or the JS worker. `/sandbox` lists; `/sandbox NAME` switches this idle session and rebuilds its agent without saving config. Unix host-full displays a red indicator and startup warning. Windows rejects host levels at startup (the message names `windows-appcontainer-read-roots` and `windows-appcontainer-write-roots` and `--no-sandbox`); use workspace with explicit AppContainer roots. |
| `sandbox-read-roots` | array | At most 32 existing directories readable by contained commands, relative to the captured workspace or absolute. Trusted project approval is required. Windows includes these in its explicit AppContainer read roots. |
| `sandbox-write-roots` | array | At most 32 existing directories writable by contained commands, subject to private/Git protections. Filesystem-root grants require explicit host-full instead. Trusted project approval is required. Windows includes these in its explicit AppContainer write roots. |
| `sandbox-home-mounts` | array | HOME-relative dot files/folders exposed to contained commands, for example `[".gitconfig", ".npmrc", ".config/git", ".cargo:rw"]`. Read-only by default; a trailing `:rw` makes a **directory** writable (writable files are refused because guarded Git tracks model-writable roots as directories). Each entry must be relative, start with `.`, have no empty, `.` or `..` components, and resolve (after symlinks) to a path still under HOME; an entry that names, contains or lies inside a built-in or configured mask (for example `.ssh`, `.config` or `.config/gh`) is a config error. Missing paths are skipped and never created. Entries count toward the 32-root cap of `sandbox-read-roots`/`sandbox-write-roots`. `workspace` gains the reads and writes; `host-read` already reads HOME, so only `:rw` entries add writes; `host-full` validates entries but gains nothing. A symlinked entry is mounted at its resolved path. Adding mounts from a project layer requires trusted project approval. Unsupported by the Windows AppContainer backend: a non-empty list makes the sandbox unavailable (startup fails closed); use `windows-appcontainer-read-roots`. Restart required. |
| `sandbox-network` | string | `deny` (default), `allow` or `allowlist` (see `sandbox-network-hosts`). CLI `--sandbox-network` wins; `/sandbox network deny\|allowlist\|allow` switches an idle session (never saved, refused above a managed `max_network` ceiling or `allowed_hosts` pin). A command that fails because the network is denied ends with a `[sandbox: ...]` note that says so, including failed background jobs read with `job_status` and commands that hit their deadline; under `allowlist` each host the proxy refused during a command is named in a `[sandbox network: blocked host:port (reason)]` line (also logged at info level and listed by `/sandbox`). Network reach of contained **shell** commands only (`shell`, background jobs, `!`, validation commands and post-edit formatters). `allow` drops `--unshare-net` for bwrap (the workspace profile additionally binds resolver, hosts and CA files read-only from `/etc`) and emits `(allow network*)` plus the DNS/trust Mach services for Seatbelt; filesystem reach is unchanged. Hooks, workspace services and brokered JS `spawn` stay network-denied. AppContainer and zerobox do not honour it (`/sandbox` reports so). Sensitive: a project layer needs project trust. `/sandbox` shows the setting and the status line shows `sandbox:net`. `allowlist` is the per-host form: no direct network, only a loopback filtering proxy (see `sandbox-network-hosts`). |
| `shell-max-processes` | integer | Unix only. `RLIMIT_NPROC` for model shell, background and pty commands, default `32768`; `0` disables. The kernel counts every process and thread of your user, so keep it above normal load. A command that forks past it gets `EAGAIN`. Core dumps are always disabled (`RLIMIT_CORE=0`). Sensitive in project layers (needs project trust). |
| `shell-max-file-size-mb` | integer | Unix only. `RLIMIT_FSIZE` in MiB for model shell, background and pty commands, default `16384`; `0` disables. A write past it fails with `EFBIG` (`SIGXFSZ` is ignored). Sensitive in project layers (needs project trust). |
| `shell-max-background-jobs` | integer | Running background shell jobs (`background = true`, `pty` jobs and promoted `auto_background` calls) allowed at once, 1 to 64. Default: `8`. When the table is full an explicit `background = true` call fails naming this key, while an `auto_background` foreground call runs as an ordinary foreground command (without promotion at its deadline) instead of failing. Values outside the range are a config error. Sensitive in project layers (needs project trust). |
| `shell-job-notifications` | boolean | Notify the model when a background shell job ends on its own: a bounded notice (job id, command, status, exit code, output tail as fenced untrusted text, log path) is appended once to the next `shell`/`job_status` result and injected into the next model request, and an idle TUI session is woken with a short prompt (at most 8 wakes in a row without a user turn). Jobs the model or user stopped, or already read to their end with `job_status`, send nothing. Default: `true`; `false` disables notices and wakes. |
| `shell-allow-escalation` | boolean | Offer the `shell` parameters `escalate` and `justification`, so a command the sandbox blocks (network, a write outside the roots, docker) can be retried **once, without the sandbox**, after the user approves it. Default: `false`: the parameters are not in the tool schema and a call that sends them is refused. When on, every escalation shows a dedicated prompt (reason and command) in every permission mode, including `yolo` and under allow-all rules; configured `deny` rules still win and no prompt is shown for them; an always-allow answer is treated as allow-once and is never stored; a non-interactive run (no one to ask) refuses, unless `-p --input-format stream-json --output stream-json --stream-json-control` is on, where the driver is asked (`sandbox_escalation`, once-only); the approved use is written to the `mini_agent::audit::sandbox_escalation` log target. The command runs with the same cleared environment (`shell-inherit-env` applies) in the workspace, and only that command is uncontained; later commands stay sandboxed. Ignored when `sandbox-required = true` or the sandbox is already off. Security-sensitive: a project-local value needs project-config trust. |
| `shell-auto-allow-sandboxed` | boolean | Opt-in: in `standard` mode an unmatched shell script runs without a prompt while an **enforced** sandbox contains it (backend available, profile `workspace` or `host-read`, `sandbox-network` `deny` or `allowlist`). Default: `false`. Deny rules, configured ask rules, the destructive-command ask, `guarded`/`readonly`/`planwrite` modes and an `escalate=true` request keep their behaviour; with the sandbox off, degraded, `host-full` or `sandbox-network = allow` (also after a `/sandbox` switch) commands ask as before. `/sandbox` and the status line (`sandbox:auto`) show the state. Global-only (a project file cannot set it); a managed policy can force it off with `[permissions] forbid_shell_auto_allow = true`. |
| `shell-inherit-env` | array | Names (or `*` globs such as `NVM_*`) of variables copied from the parent process into contained shell commands (`shell`, background jobs, pty, `!`, validation commands and post-edit formatters), layered after the fixed allowlist (`PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TERM`, `LANG`, `LC_ALL`, `COLORTERM`, `NO_COLOR`, `TMPDIR` and Windows basics). Default: empty, so the shell sees only the allowlist. Example: `["HTTPS_PROXY", "SSL_CERT_FILE", "JAVA_HOME", "NVM_DIR", "VIRTUAL_ENV"]`. Credential-looking names (`*_API_KEY`, `*_TOKEN`, `*_SECRET`, `*PASSWORD*`, `*_KEY`, `*_PAT`, ...) are a config error as exact names and are silently skipped when matched by a glob, unless the global-only `shell-env-allow-secrets` is `true`. Loader and shell-startup variables (`LD_*`, `DYLD_*`, `BASH_ENV`, `ENV`, `PROMPT_COMMAND`, `SHELLOPTS`, `BASHOPTS`, `PS4`, `IFS`, `BASH_FUNC_*`) are always refused. At most 64 entries. Hooks, workspace services and MCP/LSP launch (which have their own `inherit_env`) are unaffected; the Windows AppContainer helper applies it too (the private `USERPROFILE`, `LOCALAPPDATA`, `APPDATA`, `TEMP` and `TMP` always win). Security-sensitive: a project-local value applies only after content-bound project-config trust. `/sandbox` and `--print-config` show the names (never values). |
| `shell-env` | object | Literal `NAME = "value"` variables set for contained shell commands after `shell-inherit-env` (a literal wins). Same name rules and limits as `shell-inherit-env` (values at most 8 KiB, no NUL). Default: empty. Model-authored commands always start with non-interactive defaults so they never wait on a pager or editor: `PAGER=cat`, `GIT_PAGER=cat`, `GH_PAGER=cat`, `GIT_TERMINAL_PROMPT=0`, `GIT_EDITOR=:`, `GIT_SEQUENCE_EDITOR=:`, and `TERM=dumb` only when the parent has no `TERM`; set the same name here (or inherit it) to override one. Security-sensitive: a project-local value needs project-config trust. |
| `shell-env-allow-secrets` | boolean | Global-only (ignored in project config). Permit credential-looking names such as `GH_TOKEN` or `OPENAI_API_KEY` in `shell-inherit-env` and `shell-env`, and let globs match them. Loader-injection names stay refused. Default: `false`. |
| `sandbox-network-private-hosts` | array | Global-only (never read from a project layer; filtered by a managed `allowed_hosts` pin). Exact host names (no wildcard or preset) that, once also allowed by `sandbox-network-hosts`, may resolve to RFC 1918, carrier-grade NAT or IPv6 unique-local addresses, for an intranet Artifactory/Nexus. Loopback, link-local (including the cloud metadata addresses), unspecified, multicast and other special ranges stay refused for every host. Default: empty. |
| `sandbox-network-upstream-proxy` | string | Global-only. `http://[user:password@]host:port` of a corporate HTTP proxy. After its own allowlist decision the filtering proxy opens `CONNECT host:port` through it instead of connecting directly (the corporate proxy resolves the name, so only literal IPs and `localhost` names are vetted locally; plain `http://` requests are tunnelled the same way). Credentials are used verbatim and kept out of logs and `/sandbox`. Default: unset. |
| `sandbox-network-hosts` | array | Hosts contained shell commands may reach when `sandbox-network = "allowlist"`: `registry.npmjs.org` (exact), presets `@cargo` (index.crates.io, static.crates.io, crates.io), `@npm` (registry.npmjs.org, registry.yarnpkg.com), `@pypi` (pypi.org, files.pythonhosted.org), `@github` (github.com, codeload.github.com, objects.githubusercontent.com) and `@go` (proxy.golang.org, sum.golang.org) that expand to those exact hosts (`/sandbox` prints each expansion; a managed `allowed_hosts` pin must cover every host of a preset), `*.github.com` (subdomains only, not `github.com` itself), each optionally with `:port` (default ports are 80 and 443). At most 128 entries; schemes, paths, IPv6 and other wildcards are config errors. Default: empty. In `allowlist` mode the Seatbelt profile denies all network except outbound connections to a per-process loopback proxy, and the command environment sets `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` (and lowercase forms) to it with a random per-process credential. The proxy forwards HTTPS `CONNECT` tunnels and plain `http://` requests only to listed hosts, hosts approved earlier in the session, or hosts you approve at a prompt (`sandbox_network`, `host:port`; an always-allow answer lasts for the session only and is not written to config; headless runs and the absence of a prompt channel refuse, except under `--stream-json-control`, where the driver answers the `sandbox_network` ask: one ask per `host:port` at a time, shared by the connections waiting on it; a plain allow covers only those, a reply with `"scope":"run"` is remembered for the rest of the run, and a deny is remembered for 30 seconds). It resolves names itself and never connects to loopback, private, link-local, carrier-grade NAT, benchmarking (`198.18.0.0/15`), multicast or reserved addresses, nor to IPv6 NAT64 (`64:ff9b::/96`, `64:ff9b:1::/48`), 6to4, Teredo or IPv4-compatible addresses that embed one, so a listed name cannot reach the machine, the LAN or a metadata service. Traffic is not inspected: a tool that ignores the proxy variables or uses raw sockets, SSH or UDP simply fails, because the sandbox denies it. Client families: curl, wget, git over https, cargo, pip and npm follow `HTTP(S)_PROXY`/`ALL_PROXY`; Node's built-in `fetch` follows them because the environment also sets `NODE_USE_ENV_PROXY=1` (Node 22.21 or newer; older Node ignores it) and npm gets `npm_config_proxy`/`npm_config_https_proxy`. JVM tools (Gradle, Maven, sbt) ignore the variables: pass `JAVA_TOOL_OPTIONS="-Dhttps.proxyHost=127.0.0.1 -Dhttps.proxyPort=<port from HTTPS_PROXY> -Djdk.http.auth.tunneling.disabledSchemes="` (the empty last property lets the JVM send the Basic credential on CONNECT; the proxy token is in `HTTPS_PROXY`). SSH remotes cannot use an HTTP proxy, so use an https remote. Enforced on macOS (Seatbelt) and Linux (`bwrap`). On Linux the command keeps its empty network namespace (`--unshare-net`); the proxy also listens on a private 0700 Unix socket that is bind-mounted into the namespace, and mini-agent re-runs itself inside the namespace as a small forwarder (`mini-agent __mini-agent-net-forwarder SOCKET PORT -- COMMAND`) that relays `127.0.0.1:3128` to that socket and then `exec`s the command, so the proxy variables point at `127.0.0.1:3128`. The forwarder only moves bytes; host filtering, prompting and the credential check stay in the host proxy, and the namespace has no other route out. The forwarder relays at most 256 connections at once (each costs two threads); the host environment variable `MINI_AGENT_NET_MAX_RELAYS` (1..=4096, invalid values ignored; deliberately not a config key, so a project cannot raise it) overrides the cap. A connection beyond the cap is answered with an HTTP `503` whose body names the cap and the variable, and the first refusal of each streak also writes one line to the command's stderr; `/sandbox` states the cap. zerobox and Windows AppContainer keep the network denied, and `/sandbox` says so. Windows blocker: the AppContainer has zero capabilities, so Winsock denies every `connect`/`bind`/`listen` on AF_INET/AF_INET6, including loopback to its own process; an inherited pipe or brokered named pipe could carry bytes to the host proxy, but ordinary tools (npm, pip, git, cargo) only speak TCP to `HTTP_PROXY`, so a relay they can reach needs a TCP socket inside the container, i.e. an `internetClient`/`privateNetworkClientServer` capability or a loopback exemption, which are exactly what the zero-capability and no-loopback-exemption attestations (`current_token_has_zero_capabilities`, `appcontainer_has_no_loopback_exemption`) forbid. AF_UNIX relays work without a capability but are only usable by tools with unix-socket proxy support (essentially curl), so they are not offered as a partial feature. Hooks, workspace services and JS `spawn` are unaffected. Security-sensitive: a project-local value (and `sandbox-network = "allowlist"`) needs project-config trust. |
| `sandbox-home-masks` | array | Extra HOME-relative dot paths hidden in every profile, added to the built-in masks (which cannot be removed). Same syntax rules as `sandbox-home-mounts`, without `:rw`. Project layers may set this without approval because they can only add masks: a project list is merged with, never replaces, inherited masks. On Windows AppContainer, which exposes nothing from HOME except explicit roots, a mask is honoured when no AppContainer root equals, contains or lies inside it; otherwise the sandbox is unavailable rather than silently wider. Restart required. |
| `sandbox-backend`         | string  | General-process backend. Defaults to `bwrap` on Linux, the system-provided `seatbelt` at `/usr/bin/sandbox-exec` on supported macOS hosts, and `appcontainer` on Windows (`restricted-token` is a compatibility alias). Setting this key or passing `--sandbox-backend` makes an enabled sandbox request explicit and fail-closed. Windows availability requires the cached native AppContainer production preflight. Before a new probe, a separate five-second bounded sweep recovers exact private roots preserved by interrupted earlier preflights. The new run phase is limited to five seconds, whole-tree reaping receives up to five seconds, and profile/ACL recovery then receives a fresh five-second ceiling. Failure remains closed unless `--no-sandbox` explicitly opts out. The backend adds package-SID workspace read/write plus read/execute grants for the application cache, exact selected executable, and explicitly configured AppContainer roots; ambient `PATH`, home, Cargo, and Rustup roots are never inferred. As a regular AppContainer it retains standard Windows system resources and any pre-existing object accessible to `ALL APPLICATION PACKAGES`; such an existing ACL can include write authority, so universal filesystem isolation is not claimed. It uses private profile storage, grants no network capability, and retains the private desktop plus bounded creation-time Job. Hosted observations describe the reference runner, not every host's ACL visibility; broader registry/device/session isolation is not claimed. `zerobox` is explicit and backend-defined. None of these profiles launches or describes the broker-only JS worker. |
| `sandbox-required`        | boolean | Global-only (ignored in project config). When `true`, startup fails with a clear message if `--no-sandbox`, `sandbox = false`, or an unavailable backend would leave shell commands unsandboxed. Default: unset. |
| `permission-checks-required` | boolean | Global-only (ignored in project config). When `true`, startup fails if `--dangerously-skip-permissions` is passed. Default: unset. |
| `sandbox-toolchain-roots` | array of paths | Extra **read-only** binds for the Linux `bwrap` general-process and sandboxed-hook profiles, and read-only Seatbelt grants for the macOS workspace profile, so CLIs installed outside `/usr`, `/bin`, `/sbin`, `/lib*`, and `/nix` (Linux) or outside the system directories (macOS) stay runnable from the shell tool. Default when unset: `["/home/linuxbrew", "~/.cargo/bin", "~/.local/bin", "~/.rustup"]` (Homebrew on Linux, Cargo-installed binaries, user-local binaries, and the rustup toolchains behind Cargo's proxies; `~/.cargo` itself is excluded because it holds `credentials.toml`). On macOS the default is the immutable subdirectories of both Homebrew prefixes (`bin`, `sbin`, `Cellar`, `opt`, `lib`, `include`, `share` and `Frameworks` under `/opt/homebrew` and `/usr/local`; never `etc` or `var`, which hold service configuration and databases) plus `~/.cargo/bin`, `~/.local/bin` and `~/.rustup`, so Homebrew `node`, `python3`, `cargo` and `rg` run in the default sandbox. Per-user version managers (`~/.nvm`, `~/.pyenv`, `/opt/anaconda3`) are not defaults; list them here when you want them readable. Setting the key replaces the default; `[]` binds nothing extra. Entries must be absolute or start with `~/` (expanded against the real home directory) and may not contain `..`. Missing entries are skipped (`--ro-bind-try`, debug log). An entry that is `/`, the home directory or one of its ancestors, contains the workspace or application cache, or overlaps mini-agent's private configuration, credential, or state directory fails the launch closed; an entry already inside the writable workspace is skipped so it cannot shadow writable files or the read-only Git metadata binds. Symlinked entries are bound at their canonical target and at the configured spelling. Mounted `bin`/`sbin` entries are appended to the sandbox `PATH` when the host `PATH` lacks them. Writes to these trees remain impossible (for example Cargo cannot update `~/.cargo/registry`). On macOS the grants are read and execute only, are written before the private-path denials (so `~/.ssh`, `~/.aws`, `~/.config/gh` and mini-agent's own directories stay unreadable), and the same validation applies. AppContainer uses `windows-appcontainer-read-roots`, so the Windows and `zerobox` backends ignore this key. Distinct from the profile-level `sandbox-read-roots`/`sandbox-write-roots` grants. `--print-config` shows the configured and effective lists under **Sandbox capabilities**. Security-sensitive: a project-local value applies only after content-bound project-config trust. CLI: repeat `--sandbox-toolchain-root PATH` to replace the list for one run. |
| `windows-appcontainer-read-roots` | array of paths | Additional Windows AppContainer read/execute roots. Relative paths resolve from the workspace. Zero explicit roots is the safe default; `windows-appcontainer-toolchain-discovery` (default off) can add the host `PATH` toolchains a command names. These values are ignored by non-AppContainer backends and rejected if they are remote, reparse-based, multiply linked, overlap a writable root, or contain the private AppContainer control sibling. Conflict diagnostics expose only fixed root roles and containment direction, never paths. CLI: repeat `--windows-appcontainer-read-root PATH`. |
| `windows-appcontainer-ancestor-listing` | bool | Global-only (a project config cannot set it; a managed policy can force it off with `sandbox.forbid_windows_ancestor_listing`). **Default `false`.** On the Windows AppContainer backend, PowerShell `Set-Location`, `cmd.exe dir`/`del`, `GetLongPathName` and Git resolve the working directory by listing every parent of the workspace, which the container may not do, so by default `cmd.exe` `dir`/`del` and other tools that resolve the path by name are refused (PowerShell 7 starts in the workspace anyway, through a PowerShell drive rooted at it). `true` grants the launch's unique profile SID `FILE_TRAVERSE \| FILE_LIST_DIRECTORY \| FILE_READ_ATTRIBUTES \| SYNCHRONIZE` on each parent directory of the workspace and on the drive root, on the directory itself with no inheritance (never write, never file content, children keep their own ACLs). **What it exposes:** the container can list the names, sizes, timestamps and attributes of the entries inside those parents, for example `.ssh`, `.aws` and sibling project names under the user profile and, with an elevated launcher, the account names under `C:\Users` and the top-level folders of the drive. The change is written only when it cannot propagate to children, grants are best effort (a parent whose DACL the launcher cannot change, such as `C:\Users` or the drive root without elevation, is skipped), and they are revoked when the command ends or by the next launch's recovery sweep. With the key off the behaviour is unchanged: traverse-only on the parents that need it. A failure that matches the symptom names this key. Restart required. |
| `windows-appcontainer-null-device` | bool | Global-only (managed policy: `sandbox.forbid_windows_null_device`). **Default `false`.** The container cannot open the NUL device (`\\.\NUL`), which breaks Git for Windows (it opens `/dev/null` first), `cmd.exe >nul`, Python `subprocess.DEVNULL` and Node ignored stdio. `true` makes an **elevated** mini-agent add a read/write ACE for the launch's unique profile SID to the machine-global NUL device for the life of the command (explicit elevation check, written with `SetKernelObjectSecurity`, recorded in the cleanup journal before it is made, revoked at the end and by the next sweep; the device object does not survive a reboot). Without elevation the key does nothing and the failure note says so; the `git` tool and `git` in PowerShell use the bundled Git, which does not need the device, so only `cmd.exe >nul` and Python/Node `DEVNULL` depend on this key. **What it exposes:** read/write on a device that discards input and returns end-of-file, to that container only. Restart required. |
| `windows-appcontainer-toolchain-discovery` | bool | Global-only (managed policy: `sandbox.forbid_windows_toolchain_discovery`, or any `sandbox.max_profile`). **Default `false`.** On the Windows AppContainer backend the contained **shell** (not the Git tool, hooks or JS `spawn`) can only read the workspace, the cache, the shell and objects `ALL APPLICATION PACKAGES` already reads, so interpreters installed elsewhere (a runner tool cache, `C:\Python312`, `%LOCALAPPDATA%\Programs\Python`, an administrator-owned `nodejs`) are on `PATH` but not runnable. `true` resolves a fixed list of well-known commands (`python`, `python3`, `pip`, `node`, `npm`, `npx`, `pnpm`, `yarn`, `deno`, `bun`, `uv`, `cargo`, `rustc`, `go`, `java`, `javac`, `mvn`, `gradle`, `dotnet`, `ruby`, `gem`, `perl`, `php`, `cmake`, `ninja`, `make`) on the host `PATH` once in the background and grants **read and execute** (never write) on the directory holding each resolved executable. A `bin` or `Scripts` directory is replaced by its install prefix only when the prefix looks like an install (it has `lib`, `Lib`, `include` or `libexec` and no `.git` or `.env` within two levels), otherwise only that directory is granted. Candidates are skipped, never an error, when they are a drive root, the user profile or one of its ancestors, a broad profile directory, a directory that directly holds a credential folder, mini-agent's own configuration, credential, data, state or cache directory, a tree containing a symbolic link or junction, a tree of more than 10,000 entries (12,000 across all roots, earlier commands in the list winning), remote, or overlapping the workspace, cache, private control root or a writable root; at most 8 roots. Only the toolchains a command names (its command words, or any other executable in the same `PATH` directory, such as `pip` or `pytest`) are granted for that launch, because each grant writes and later revokes one ACE per object below the root; a command that reaches a tool indirectly (`make test` running Python) names none. A root whose DACL the launcher cannot change (an administrator-owned install without elevation) or whose grant fails is skipped and the launch continues. **What it exposes:** read access to those install trees for the container. `--doctor` lists the effective state and the number of resolved roots. A failed command naming a host-resolvable program says so and names this key or `windows-appcontainer-read-roots`. A rustup-managed `cargo` proxy also needs its toolchain home (`RUSTUP_HOME`), which is not part of the grant. Restart required. |
| `windows-appcontainer-write-roots` | array of paths | Additional Windows AppContainer read/write roots. Relative paths resolve from the workspace. Zero roots is the safe default. These values are ignored by non-AppContainer backends and rejected if they overlap the read-only cache/configured roots, another writable root, or the private AppContainer control sibling. Deterministic conflicts are rejected before profile/journal creation. CLI: repeat `--windows-appcontainer-write-root PATH`. |
| `js-fetch-origins`        | `"all"`, `"none"` or array | Origin narrowing for the sandbox-gated JS `fetch()` global. `"all"` applies no narrowing; `"none"` denies every fetch; an array lists exact origins, for example `["https://docs.rs", "https://api.example.com:8443"]` (an empty or malformed array denies all fetches). Any other string is a startup error. Absent behaves like `"all"` and logs a one-time notice; the `js/fetch` permission check applies in every form (unmatched is `Ask` in standard/guarded modes, allowed in yolo). Sensitive in a project config, and a project layer cannot widen inherited origins to `"all"`. In `yolo` mode an absent key lets `fetch()` reach any public HTTPS origin (loopback and private targets are always refused) even though shells have no network unless `sandbox-network = "allow"`, so prefer `"none"` or a list. |
| `js-fetch-allow-http`     | boolean | Permit public-address HTTP origins for JS `fetch()` in addition to HTTPS. Default: `false`. Private, loopback, link-local, metadata, multicast, and reserved destinations remain denied. |
| `js-step-timeout-secs` | integer | Whole-call deadline of one `js` tool call in seconds, clamped to 1..=300. Default: `30`. It bounds worker IPC, JavaScript execution and brokered effects together (the clock starts once the call holds the single worker: time queued behind another `js` call, bounded separately at three times this value, and worker launch are not charged), except that time spent waiting for a user approval of a brokered effect is excluded (at most one further `js-step-timeout-secs` in total, so a call is hard-bounded at twice this value), so raising it lets one brokered `spawn` (and `fetch`) wait longer; the tool description publishes the effective value. CPU-bound JavaScript also stays under the worker's native CPU ceiling (35 s per worker process on Linux and Windows), which this key does not raise. The 64 MiB heap and 512 KiB stack remain fixed (Phase 6 containment invariant 4). Sensitive in project layers (needs project trust). See the limits table in `TOOL_RUNTIME.md`. |
| `js-file-base-dir`        | path    | Base used to resolve relative JS file roots. Relative values resolve from the captured startup workspace; absent uses that workspace directly. |
| `js-read-roots`           | array   | Explicit read roots for brokered JS file effects, resolved from `js-file-base-dir`. When the key (and `js-read-unrestricted`) is absent, reads default to the bound workspace, read-only. `[]` is the explicit opt-out: every JS `read_file`/`read_files`/`list_dir`/`grep` then fails with `no js-read-roots configured`. List other roots to widen the scope. |
| `js-write-roots`          | array   | Explicit write roots for brokered JS file effects, resolved from `js-file-base-dir`. |
| `js-read-unrestricted`    | boolean | Explicitly allow brokered JS reads outside configured roots; cannot be combined with `js-read-roots`. Default: `false`. |
| `js-write-unrestricted`   | boolean | Explicitly allow brokered JS writes outside configured roots; cannot be combined with `js-write-roots`. Default: `false`. |
| `default_permission_mode` | string  | Permission mode when no mode boolean/CLI flag is set. Accepts: `standard` (default), `restrictive`, `readonly`, `planwrite`, `guarded`, `yolo` (`accept` is an alias for `standard`). Any other value is rejected at startup with the list of accepted values. |
| `tool_output`             | string  | How tool results appear in the TUI transcript: `collapsed` (one summary row per call: size, or the error's first line), `preview` (the summary plus the first `show_tool_details` lines, default 3), or `full` (the whole output, unfolded). Any result can be folded or unfolded in place with `Ctrl+T`, `/expand [n\|all]`, `/collapse [n\|all]`, or a click on its summary row. Default: `collapsed`. |
| `show_tool_details`       | boolean or integer | Legacy tool-result setting. With `tool_output = "preview"` an integer sets the preview length. Without `tool_output` it keeps its old meaning as an opt-in: an integer previews that many lines, `true` shows everything, `false` (or `0`) collapses. Unset means collapsed. Task-list updates remain visible independently of this setting. |
| `diff_context_lines`      | integer | Unchanged context rows around a successful native edit/write preview. Default: `3`; clamped to `20`. |
| `max_diff_lines`          | integer | Maximum retained mutation-preview rows, including headers and notices. Default: `200`; clamped to `1000`. `0` disables preview capture/display. `show_tool_details=false` hides previews during live rendering and replay; integer tool-detail limits apply to ordinary result text separately. |
| `reasoning_display`       | `"off"`, `"collapsed"`, `"full"` | TUI presentation of reasoning. Default: `"collapsed"` with one live character-count and elapsed-time header. `Alt+R` (`cycle_reasoning`, formerly `Ctrl+R`) cycles the modes and saves the preference to global config; clicking a header expands or collapses that block. This setting does not change model requests. Resume shows available recorded human-readable reasoning; elapsed time is live-only, and signatures/encrypted/redacted payloads stay opaque. |
| `show_reasoning`          | boolean | Legacy presentation preference: `false` means off and `true` means full when `reasoning_display` is absent. Explicit legacy values keep their meaning. `/reasoning` controls model reasoning separately. |
| `statusline`              | table   | Configurable status bar (up to 3 lines of colored segments). When absent, a built-in default layout is used. See Status bar below. |
| `chat_left_margin`        | integer | Left padding (columns) for the chat area only; input and status rows are unaffected. Default: `0`. |
| `mouse_scroll_lines`      | integer | Transcript lines one plain mouse-wheel notch scrolls (1 to 20). `Shift+wheel`/`Ctrl+wheel` always scroll a page per notch. Unused when `mouse_capture = false`. Default: `3`. |
| `mouse_capture`           | boolean | Capture mouse events in the TUI: wheel scrolling, click to place the input cursor, click to open links, drag to select and copy transcript text, and double-click to copy a word. Set `false` to leave the mouse to the terminal so its native text selection works (the in-app mouse features are then unavailable; use `PageUp`/`PageDown` to scroll). Inside a terminal multiplexer that offers its own selection and copy mode (tmux, zellij, herdr), `false` lets that selection work. Default: `true`. |
| `terminal_title`          | boolean | Report agent activity in the terminal/window title (OSC 0): `mini-agent: working` while a run is active, `mini-agent: waiting for approval` while a permission prompt waits, and `mini-agent: idle` otherwise. Terminal multiplexers and tab bars that show pane or window titles (tmux `#{pane_title}`, zellij, herdr, terminal tabs) can surface it. The title is saved on start and restored on exit (XTWINOPS title stack; terminals without it fall back to their default title). The text is fixed, never model or tool output. Set `false` to leave the title alone. Default: `true`. |
| `terminal_notify`         | string  | Notification emitted when a turn finishes (`<name>: turn finished`) and when a permission prompt starts waiting (`<name>: waiting for approval`): `"osc9"` sends `OSC 9 ; <text> BEL` (iTerm2, WezTerm, Ghostty, kitty, foot), `"osc777"` sends `OSC 777 ; notify ; <name> ; <text> BEL` (rxvt-unicode, foot, Ghostty, WezTerm, patched VTE terminals), `"bell"` sends a plain BEL that every terminal and multiplexer maps to a bell, badge or urgency hint, `"auto"` picks osc9 (iTerm2, WezTerm, Ghostty, kitty), osc777 (foot, VTE) or a bell from `TERM`/`TERM_PROGRAM`/`VTE_VERSION` and wraps the OSC forms in tmux's DCS passthrough when `TMUX` is set, `"off"` sends nothing. When notifications are on the TUI asks the terminal for focus reports and stays quiet while the terminal says it has focus; a terminal without focus reporting keeps notifying. Terminals interpret the OSC forms differently (some treat unknown `OSC 9` payloads as progress or ignore them), so the default is `"off"`. The text is fixed, never model or tool output, and control characters and `;` are stripped from every payload. With an explicit `osc9`/`osc777` inside tmux the sequences reach the outer terminal only with passthrough enabled (`set -g allow-passthrough on`). |
| `terminal_notify_min_secs` | integer | Seconds a turn must run before `terminal_notify` announces "turn finished" (default `10`); approval and question waits always notify (unless the terminal is focused). |
| `terminal_prompt_marks`   | boolean | Emit OSC 133 semantic prompt marks: `A`/`B` (prompt, input) while the TUI waits for input or a permission answer, `C` when a run starts, and `D` when it finishes. Multiplexers and terminals that track shell prompts (WezTerm, kitty, Ghostty, iTerm2) can use them to tell a busy agent from one waiting for input. Default: `false`. |
| `default_prompt`          | string  | Prompt name to activate on startup and in every new ACP session. Default: `code`. If the prompt file has a `%%mode=<mode>` first-line directive, the security mode is set automatically (see Prompt directives below). |
| `wt-auto-merge`           | boolean | Automatically merge a CLI-created worktree on exit; requires `git-worktree`. Default: `false`. |
| `wt-base-dir`             | path    | Base directory for CLI-created worktrees (default: parent of the repository toplevel; targets inside a checkout are rejected); requires `git-worktree`. |
| `shell`                   | string  | Shell executable for the model-visible `shell` compatibility tool and explicit shell commands. Unix accepts Bash/sh; Windows also accepts PowerShell/pwsh. |
| `running_input`           | string  | What Enter does while an interactive turn runs: `"queue"` (default) queues the input; `"steer"` delivers it at the next settled tool boundary. `/steer <message>` steers regardless. See [Mid-turn steering](TOOL_RUNTIME.md#mid-turn-steering). |
| `editor`                  | string  | Editor command for `Ctrl+G` (default: `$EDITOR` environment variable, then `editor`; there is no implicit `nano` fallback).                                                  |
| `api_keys`                | object  | Map of provider names to API keys (e.g. `"openai": "sk-..."`). Used as fallback when the corresponding env var is not set. Custom providers are isolated: an entry named `local-vllm` only consults `api_key_env` and `api_keys["local-vllm"]`, never `OPENAI_API_KEY` or `api_keys["openai"]`, so a vendor key is never sent to a third-party `base_url`. This also holds for an entry that shadows a built-in name (`custom`, `openai`, `google`, ...); see Custom provider credentials below. |
| `cache_ttl` | string | Owner global setting: `"5m"` (default) or `"1h"` for Anthropic-native routes. Project layers cannot change it. Other protocols retain their existing caching behavior. One-hour writes require a reported TTL usage breakdown for known cost. |
| `quick_models`            | object  | Map of quick-model names to `{ "provider", "model", "reserve_tokens"?, "context_window"?, "input_token_cost"?, "output_token_cost"?, "cache_read_token_cost"?, "cache_write_token_cost"?, "cache_write_1h_token_cost"?, "temperature"?, "extra_body"? }`. Per-entry `context_window` overrides the catalog unless the global `context_window` is set. Can be switched with `/models <name>` or `--quick-model=<name>`. An entry that omits its prices is priced like a raw model id (live listing, then the `custom_providers` price table, then the embedded catalogue); generated default configs carry no prices for the built-in aliases, and shipped default prices left on an alias whose `model` was changed are ignored with a load warning. See Provider-specific request body parameters below for `extra_body`. |
| `prompt_to_model`         | object  | Map of prompt names to quick-model names (e.g. `plan = "glm-52"`). When switching to a prompt, mini-agent automatically switches to the corresponding quick model. Empty-string values are treated as "no change". See Prompt-to-model switching below. |
| `mcp_servers`             | object  | MCP server map when compiled with the `mcp` feature. When omitted, recommended MCPs are auto-configured (see below).                                                   |
| `enable-exa-mcp`          | boolean | Auto-configure the Exa Web Search MCP server. Default: `true`.                                                                                                         |
| `enable-context7-mcp`     | boolean | Auto-configure the Context7 MCP server. Default: `false`.                                                                                                              |
| `enable-grepapp-mcp`      | boolean | Auto-configure the Grep.app MCP server. Default: `false`.                                                                                                              |
| `allow_all_mcp_calls`     | boolean | When `true`, approval prompts are skipped for all MCP tool calls except where a deny rule matches or the mode is `readonly`/`planwrite` (those modes still allow only the exempt read-only tools). Default: `false`. |
| `mcp_tool_timeout_secs`   | integer | Idle bound on one MCP `tools/call`, in seconds: a call with no response or `notifications/progress` for this long is cancelled (each progress notification restarts the clock, up to an absolute 30 minute ceiling) and reported to the model as a tool error. Default: `120` (minimum `1`). A server entry's `tool_timeout_sec` overrides it; `startup_timeout_sec` overrides the 10 s initialize / 30 s `tools/list` bounds (see MCP_CONFIGURATION.md). |
| `mcp_headers_helper`      | boolean | Opt in to MCP URL servers' `headers_helper` commands (default `false`). Without it a server that sets `headers_helper` does not connect and the command never runs. A project config can set it only after content-bound project trust, and a project `.mcp.json` additionally needs its own trust (see MCP_CONFIGURATION.md). |
| `acp_servers`             | object  | ACP server config map when compiled with the `acp` feature. See the ACP section below.                                                                                       |
| `acp_host`                | string  | TCP bind host for ACP server mode (equivalent to `--acp-host`).                                                                                                              |
| `acp_port`                | integer | TCP bind port for ACP server mode (equivalent to `--acp-port`, default: 7243).                                                                                               |
| `acp_accept_timeout_secs` | integer | Maximum seconds to wait for the first authenticated ACP TCP peer, then exit with an error (equivalent to `--acp-accept-timeout-secs`, default: 300; `0` waits indefinitely). |
| `task_max_turns`          | integer | Maximum model turns per subagent. Default: `20`; requires `subagents`. |
| `task_max_prompts`        | integer | Maximum prompts in one `task` call. Default: `8`; requires `subagents`. |
| `task_max_concurrency`    | integer | Maximum concurrently polled child futures. Default: `4`; requires `subagents`. |
| `task_max_output_bytes`   | integer | Aggregate rendered output cap for a `task` call. Default: `131072`; requires `subagents`. |
| `task_max_cost_units`     | integer | Hard cap on aggregate normalized work units for a `task` call, independent of USD. The budget is reserved across prompts before concurrent children launch; a child stops further provider calls when its share is exhausted. Default: `4000000`; requires `subagents`. |
| `task_cost_weighting`     | string | `"auto"` (default) derives model-aware normalized ratios; `"fixed"` uses configured weights. Applies to the next delegation; requires `subagents`. |
| `task_cost_weights`       | object | Finite token weights: `input=1.0`, `output=5.0`, `cache_read=1.0`, `cache_write_5m=2.0`, `cache_write_1h=2.0`. Input/output must be positive; cache weights nonnegative. Partial objects use built-in defaults. Applies to the next delegation. |
| `task_cost_overrides`     | object | Map of exact quick-model aliases to `{ weighting?, weights? }`. Only the actual selected alias matching the child provider/model can override the globals. Default: `{}`; applies to the next delegation. |
| `task_timeout_secs`       | integer | Per-child subagent window, counted from the moment each child starts (a child past it gets a tool-free write-up turn marked partial); the whole call is capped at one window plus a 60 s grace per wave of `task_max_concurrency` children. Default: `300`, maximum `86400`; requires `subagents`. |
| `task_enabled`            | boolean | Register the `task` tool when subagents are compiled in. Default: `true`. |
| `subagent_model`          | string  | Raw model id or quick-model alias used by subagents; absent inherits the main model. |
| `subagent_provider`       | string  | Provider used by subagents when not supplied by a quick-model alias; absent inherits the main provider. |
| `agent_mention_tool_choice` | string | `"hint"` (default): an `@agent:<name>` mention turn only attaches the routing note. `"force"`: the turn's first model request also sets `tool_choice` to the `task` tool; later requests in that turn stay `auto`. Applies to TUI mention turns only; headless `-p` and ACP mention turns (`headless_agent_mentions`) always use the hint. Falls back to `hint` silently where the request path cannot carry it (Copilot, Ollama, Claude with thinking on or of unknown state, or on models that reject forced tools, such as Claude Opus 5.5) or `task` is not advertised. Read at startup; requires `subagents`. See [SUBAGENTS.md](SUBAGENTS.md#referencing-a-specialist-with-agent). |
| `chain`                   | object  | Chain-of-prompts configuration. See Chain-of-Prompts below. |
| `lsp`                     | object  | Language-server configuration; requires `lsp`. See LSP below. |
| `advisor`                 | object  | Advisor configuration; requires `advisor`. See Advisor below. |
| `colors`                  | object  | Background color overrides for the TUI. See the colors section below.                                                                                                       |

Quick-model `cache_read_token_cost`, `cache_write_token_cost` (5m), and
`cache_write_1h_token_cost` are independent
USD/M prices. On Anthropic-native routes, an explicit cache price still applies
when `input_token_cost` is zero; missing or zero cache tiers add no charge.
Positive base input rates preserve equivalent-token rounding. Session, headless,
judge and side-question accounting retain these absolute tier prices. The
one-hour tier defaults to twice the selected native input price; changing an
explicit five-minute price does not change that fallback. Missing required write
tiers remain unpriced, rather than being relabeled five-minute writes.

Ordinary filesystem profiles use the module `src/sandbox/general_profile.rs` on
Linux and the shared Seatbelt renderer on macOS. `workspace` retains the Linux
empty-root layout and limits macOS reads to the workspace, command cache,
explicit roots and system runtime files. `host-read` permits host reads and
workspace/cache/explicit-root writes. Explicit `host-full` permits host reads
and writes. Private application config, credentials, state and data, plus
`~/.ssh`, `.aws`, `.gnupg`, `.kube`, `.azure`, `.config/gcloud` and `.config/gh`,
plus every `sandbox-home-masks` entry, remain hidden. `sandbox-home-mounts`
chooses which other HOME dot files and folders `workspace` exposes (Linux binds
retained directory/file descriptors into the empty root, macOS adds Seatbelt
read/write subpaths); host profiles already read HOME and take only its `:rw`
writes. One syntax was chosen for writability (a `:rw` suffix, rather than a
second key) so each path is configured once and a path cannot appear in two
lists with conflicting modes. Protected Git metadata, retained executables and publisher-cache
storage remain unwritable; only dedicated command scratch is writable there.
These are path-based sandbox boundaries, not a claim to hide arbitrary
pre-existing secret copies elsewhere on the host.

Linux host profiles retain fresh proc/dev/tmp namespaces. Missing secret mask
mountpoints outside all write grants are skipped by host-read, because the
command cannot create them. When a command could create them (including
host-full), explicit profile preparation creates only missing empty private
0700 directories through retained, no-follow parents. Those empty directories
persist after command exit. Existing entries and permissions are never repaired.
Changed parents, symlinked mask spellings, namespace/control overlap and
private/runtime overlap refuse the profile with a diagnostic; use canonical,
disjoint application paths/cache overrides. Bubblewrap must not create host
mountpoints implicitly. Ancestors of protected paths in writable domains are
pinned as directory mounts. Seatbelt denies unlink/rename of the corresponding
ancestors. Ordinary entries beneath those directories retain their selected
read/write reach.

Custom write roots participate in retained Git executable disjointness. Active
host-full owners also prevent later trusted Git helpers outside their captured
readonly exceptions from being approved. Retired owners release that restriction;
imported paths/metadata never grant executable authority. Network policy remains
owned by the caller (ordinary shell and hooks deny it); permission modes remain
independent, and the mandatory broker-only JS worker profile is unchanged.

Skill Gym has no `gym.toml` key or production configuration namespace. Its scripts use command-line
arguments and task JSON, set `MINI_AGENT_GYM=1`, and override `MINI_AGENT_DATA_DIR`, `MINI_AGENT_LOCAL_DATA_DIR`,
`MINI_AGENT_STATE_DIR`, and `MINI_AGENT_CACHE_DIR`. See [GYM.md](GYM.md). Task-outcome production status is not a
user-widenable setting.

JavaScript worker containment is a runtime prerequisite, not a user-selected sandbox mode.
`--print-config` displays the configured worker backend and reports an eligible JavaScript tool
as `not probed`, without attesting containment, starting a worker, or advertising worker capabilities.
Actual agent startup evaluates worker availability separately from the general subprocess backend.
Linux becomes available only after the real empty-root `bwrap` preflight;
validated macOS 26 and 27 hosts require the one-time-image Seatbelt denial and guardian lifecycle
preflight and report typed `DeprecatedBestEffort` assurance; Windows requires a cached minimal
LPAC/Job production attestation. Other macOS majors remain unavailable. No unavailable worker
backend falls back to in-parent or uncontained JavaScript.

## Build identity and optional update notices

`mini-agent --version` prints the package version, exact build fingerprint, and
Cargo target triple without loading configuration or starting services. `-V`
retains the short package version.
Release archive and installer smokes accept the older single-line version or
the current three-line identity. They reject unknown trailers and malformed
fingerprints; archive smokes also compare the reported target with the
requested license-inventory target.

Set `update_check = true` in global configuration to enable an interactive
startup notice for a newer stable release. [`src/update.rs`](../../src/update.rs)
owns the check. It uses the package repository's GitHub latest-release endpoint
without credentials, provider settings, redirects, or ambient proxies. Drafts,
prereleases, malformed tags, oversized bodies, and network failures produce no
new notice. The check never downloads or runs an installer. A notice follows the install channel: a self-managed
install is told to run `mini-agent update`; Homebrew, cargo, Nix, system
package, VS Code extension and Windows installs get their own instruction (never
the `install.sh` pipeline, which would create a second binary). The release metadata itself is not an attestation.

The private `<state>/update/latest.json` cache retains the last valid version
and attempt timestamp. A nonblocking cross-process lock admits one check at a
time; the timestamp is saved before network work so offline failures and
cancellation also consume the 24-hour attempt interval. A cached newer version
can be shown on later startups. The check runs in the background and never
delays the first frame; its notice is printed when it arrives. Invalid or linked cache state disables the
optional check for that startup. HTTP headers and body share a two-second
deadline and a 128 KiB body cap. Headless, loop, and ACP modes neither check nor
create update-cache state; a `-p` run only reads the cache, never the network.
Unset or `update_check = false` disables the feature; project-local opt-in
requires the ordinary content-bound project trust approval.

### `mini-agent update`

`mini-agent update --check` reports whether a newer stable release exists, and
`mini-agent update [--release X.Y.Z]` installs it. It downloads the release's
`SHA256SUMS` and the host's `mini-agent-<arch>-<os>.tar.gz` over HTTPS (at most
five redirects, https only), accepts the archive only when `SHA256SUMS` has exactly
one canonical `<64 lowercase hex>  <file>` line for it that matches the downloaded
bytes (the rules of `install.sh`), takes only the `mini-agent` executable out of
the archive by exact name, runs its `--version` to confirm the release, stages it
beside the installed binary and renames it into place atomically (a running
session keeps the old inode). It refuses, printing the right command, when the
binary was installed by Homebrew, npm, cargo, Nix or a system package, by the VS Code
extension, or is a local build; on Windows it points to the MSI, because a running
`.exe` cannot be replaced in place. Before the rename it runs
`gh attestation verify <archive> --repo <slug>` when `gh` is installed and signed
in, and a rejection aborts with nothing installed. Without a usable `gh` it prints
the manual command first and requires `--allow-unattested` or an interactive "yes"
for a checksum-only install; `MINI_AGENT_SKIP_ATTESTATION=1` skips verification as
in `install.sh` and `MINI_AGENT_INSTALL_NO_GH=1` never calls `gh`. A `--release`
older than the running version needs `--allow-downgrade` or an interactive "yes".
The explicit command (version lookup and download alike) honours `HTTPS_PROXY` and
reports the HTTP status or transport error on failure; the passive startup check
stays direct (no proxy, no redirects). `install.sh` also refreshes the bundled
notice documents. The bare word `update` followed by anything else stays an ordinary prompt.

## Prompt-cache prefix and memory snapshots

New sessions keep the tools and static system preamble before mutable memory.
Before an ordinary main request, the captured memory block is appended as
conversation context, followed by the unchanged literal or ordered-media User
message. Changing memory adds a new snapshot; it never edits earlier messages
or signed thinking. Identical snapshots are not appended again, and clearing
memory records an empty replacement snapshot. The original memory read and
32 KiB injection bound are retained.

For Anthropic the [cache hierarchy](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)
is tools → system → messages. The existing
system breakpoint therefore ends before mutable memory; the last-user marker
can also cache earlier, now immutable memory/conversation snapshots. A memory
change preserves the static cached prefix and all prior signed input.
`cache_ttl = "1h"` selects one-hour native markers; the default remains `"5m"`.
`/cost` reports the last recorded request's uncached/cached input and cache-write
TTL tiers. Reported 5-minute and 1-hour writes use their independently captured
rates (default native multipliers 1.25× and 2×); unreported required TTL splits
remain unpriced rather than guessed.

Older saved sessions without a placement version retain their original system
memory layout, including existing native signatures. Their memory changes keep
the previous compatibility rules; a new session uses the new cache-friendly
layout. Placement is serialized data and cannot restore replay or permission
owners. `PreambleSnapshot::detach_memory` extracts only the fresh builder-owned
Memory range before dispatch; host context uses the existing canonical System
row / Assistant-prose representation, outside the provider's top-level system.

## Ad hoc system instructions

`--system-prompt <text|@file>` replaces the opening built-in persona paragraph
for the main agent. The reasoning setting, built-in workflow, verification,
safety/authority rules, and headless stopping guidance remain. Registered tool
guidance, repository context, active named prompts, goals and permissions also
remain in effect.

`--append-system-prompt <text|@file>` adds instructions after the main context
and `/add` files. New sessions carry memory later as conversation context;
legacy sessions keep it in its original system position. Both flags work in the TUI and
headless runs and can be combined. They affect the main agent; specialized
subagent, advisor, summarizer, judge and `/btw` prompts keep their own contracts.

An argument starting with `@` reads a UTF-8 file relative to the launch working
directory (or an absolute path). The file is loaded once during argument parsing;
later rebuilds retain those bytes. Only regular files are accepted (an explicit symlink to a regular file is allowed).
Files over 524,288 bytes, missing files, special files and invalid UTF-8 are argument errors. Other arguments are literal text, including
an explicitly empty persona. `--print-config` shows resolved text with escaped
newlines and terminal controls. These options are not persisted in config.

```bash
mini-agent -p --append-system-prompt "Explain the validation evidence" "review this diff"
mini-agent --system-prompt @persona.txt --append-system-prompt @team-rules.txt
```

## System Prompt Suffix (`SUFFIX.md`)

You can append custom text to **every** system prompt by creating a
`SUFFIX.md` file in the config directory (same location as `config.toml`):

- Global home: `~/.mini-agent/SUFFIX.md` (or `$MINI_AGENT_HOME/SUFFIX.md`)
- Linux platform root: `~/.config/mini-agent/SUFFIX.md` (or `$MINI_AGENT_CONFIG_DIR/SUFFIX.md`)
- macOS platform root: `~/Library/Application Support/mini-agent/SUFFIX.md`

If the file exists and contains non-whitespace content, its contents are
appended at the very end of the system prompt preamble — **after** AGENTS.md,
ARCHITECTURE.md, the active prompt, working directory, `/add`ed files,
memory, and everything else. A `---` separator is inserted automatically.

The suffix applies to **all** agent contexts:

- The main interactive agent
- Subagents (parallel task delegation)
- The advisor tool (second-model consultation, if the `advisor` feature is enabled)
- The conversation summarizer (compaction)
- `/btw` side questions

If the file is missing, empty, or whitespace-only, nothing is appended.

Use cases: inject persistent rules, style preferences, team-wide policies,
or provider-specific output formatting that should always be present
regardless of which prompt or mode is active.

## Managed policy (administrator-enforced settings)

An administrator can pin permissions, sandbox, MCP and providers with a root-owned
`managed-config.toml`, read once at startup and applied **after** user config, project config,
`--config` overrides, CLI flags and prompt directives. Nothing those sources set can widen it.

| OS | Path |
| -- | ---- |
| Linux | `/etc/mini-agent/managed-config.toml` |
| macOS | `/Library/Application Support/mini-agent/managed-config.toml` |
| Windows (experimental) | `C:\ProgramData\mini-agent\managed-config.toml` (owner and every write ACE must be Administrators, SYSTEM or TrustedInstaller; a user-writable directory is refused) |

On Unix the file and its directory must be owned by root and not group- or world-writable, and the
file must be a regular file (not a symlink) of at most 256 KiB. A present file that is unreadable,
invalid, has an unknown key, or fails these checks is a **startup error** (fail closed), not a skipped
layer. A missing file means no managed policy.

```toml
[permissions]
deny = { shell = ["rm -rf *"], write = ["/etc/**"] }  # appended to permission-deny; wins over allow rules
# a deny on write, edit or notebook_edit applies to all three (and js/write_file)
# in a shell deny or ask rule (managed or not), `*` crosses `/` (it is widened to `**`), so "rm -rf *" denies `rm -rf build/out`
allowed_modes = ["standard", "guarded", "readonly"]   # security modes users may select (default: all)
disable_yolo = true                                   # shorthand: remove `yolo` from the modes
forbid_shell_auto_allow = true                        # force shell-auto-allow-sandboxed off
require_permission_checks = true                      # refuse --dangerously-skip-permissions (implied by deny, allowed_modes, disable_yolo)

[sandbox]
required = true                                       # force sandbox on; refuses --no-sandbox, sandbox = false
max_profile = "workspace"                             # ceiling: workspace | host-read | host-full
max_network = "allowlist"                             # ceiling: deny | allowlist | allow
allowed_hosts = ["registry.npmjs.org", "*.github.com"] # pin sandbox-network-hosts; absent = no pin
forbid_home_mounts = true                             # ignore sandbox-home-mounts
allowed_roots = ["/opt/toolchains"]                   # with max_profile: extra explicit roots permitted; absent = none

[mcp]
disabled = false                                      # true refuses every MCP server
allowed_servers = ["github"]                          # absent = no allowlist; a bare name vets the NAME only
denied_servers = ["scratch"]
# Entries may be tables that also pin what runs; every present field must match:
#   { name = "gh", command = "npx", args = ["-y", "gh-mcp"] }   # stdio: exact command and args
#   { name = "docs", url = "https://docs.example/mcp" }          # URL: exact url (trailing / ignored)
# A stdio pin also compares what shapes the launch: `env`, `cwd` and `inherit_env` must be absent
# unless the entry lists the exact value (`env = { A = "1" }`, `cwd = "/srv"`, `inherit_env = ["PATH"]`);
# `sandbox = "bwrap"` requires that backend (omitted allows any, including none). A URL pin refuses a
# `headers_helper` and compares `headers` only when the entry lists them.

[providers]
allowed = ["anthropic", "openai"]                     # absent = no allowlist
denied = ["openrouter"]
```

Enforcement: a disallowed mode from `--yolo`, `yolo = true`, `default_permission_mode`, a project
layer or startup flags, `--dangerously-skip-permissions`, `--no-sandbox` and a disallowed provider
are refused at startup with a message naming the managed file. `/mode`, `/permissions` and the
stream-json control channel refuse a disallowed mode with the same message; a `%%mode=` prompt
directive is ignored; Shift+Tab skips disallowed modes; the permission checker also lowers any mode
change to the nearest permitted one. MCP servers outside the policy are dropped from the merged
configuration (with a warning) and refused at connect time, including servers from `.mcp.json`. A
provider outside the policy is refused wherever it is resolved. `/doctor` (`--doctor`) shows the
`managed policy` path and a values-free summary of what it enforces. A bare-name MCP entry is name-only: any user or project server with that name runs, whatever its
command or URL, so pin `command`/`args` or `url` where the administrator must vet what executes. An
allow entry that pins `command` without `args` permits only an argument-free launch; a deny entry
without `args` matches any arguments, and a deny entry may omit `name` to block a command or URL
under any name. Deny entries still match on identity alone (command/args/url) plus any field they list.

Any sandbox pin (`max_profile`, `max_network`, `allowed_hosts`, `forbid_home_mounts`, `allowed_roots`)
implies `required = true`: the sandbox is forced on and `--no-sandbox` / `sandbox = false` are refused, since a
pin on a disabled sandbox would constrain nothing (`/doctor` reports `true (implied by sandbox pins)`).
`max_profile` refuses `--sandbox-profile` above the
ceiling, lowers a configured `sandbox-profile`, and refuses the run-time `/sandbox <profile>` switch above it
(the message names the managed file); while it is set, explicit `sandbox-read-roots`, `sandbox-write-roots`,
`sandbox-toolchain-roots` and the Windows AppContainer read/write roots are cleared with a load warning unless
they fall inside an absolute `allowed_roots` entry (symlinks are resolved first, `..` is refused), and the CLI
`--sandbox-toolchain-root` / `--windows-appcontainer-*-root` flags are refused likewise; the built-in default
toolchain roots stay. `allowed_roots` needs `max_profile`. `allowed_hosts` also caps `sandbox-network` at
`allowlist` when no `max_network` is set; `max_network` lowers `sandbox-network`;
`allowed_hosts` drops `sandbox-network-hosts` entries that are not covered by a pinned entry (a
pinned `*.github.com` covers `api.github.com`, an entry's port must fit the pinned one) and turns
off run-time approval of unlisted hosts, so pinned hosts are the only ones a user can list;
`forbid_home_mounts` clears `sandbox-home-mounts`. Each lowering adds a load warning naming the file.
Managed hooks keep their own `managed-settings.json` (see Hooks); that file passes the same
owner/permission gate as the policy (root-owned and not group/world-writable, in a root-owned
directory on Unix; administrator-only ACL on Windows). A file that fails it loads no hook and
fails closed: PreToolUse calls are denied until it is fixed.

Every clamp or removal the policy makes (lowered `sandbox-profile`/`sandbox-network`, cleared home
mounts, removed MCP servers) is printed as a `warning:` line at startup and listed once in
`--print-config`, which also shows a `Managed policy` section (file and a values-free summary) and
labels every key the policy decided as `managed policy` in `Config sources`.

## Hooks

The default/full binary includes the `hooks` Cargo feature; lite/no-default builds require
`--features hooks` for any of this to apply. When the feature isn't compiled
in, none of the flags, files, or `/hooks`/`--hooks-test` commands below exist.

Hooks let external commands observe or gate agent behavior at defined points
(a tool call, a user prompt, the agent finishing a turn, a session
starting/ending, a subagent starting/stopping), using the same
`settings.json` shape, stdin envelope, and exit-code/stdout-JSON contract as
Claude Code, so an existing CC hooks setup is largely compatible (see the
compatibility note below for command strings and `$CLAUDE_PROJECT_DIR`).

### Config file locations and precedence

Hook config lives in a `settings.json` (JSON, not `config.toml`/`.yaml`) at up
to four locations, loaded and merged in this order:

| Location | Trust |
| -------- | ----- |
| `<config-root>/settings.json`, e.g. `~/.mini-agent/settings.json` (global; existing Linux install `~/.config/mini-agent/settings.json`, on macOS `~/Library/Application Support/mini-agent/settings.json`; on Windows `%APPDATA%\mini-agent\settings.json`, experimental) | Trusted by default |
| `<project>/.claude/settings.json` (Claude Code's project file; only its `hooks` and `disableAllHooks` keys are read, `~/.claude/settings.json` is never read) | **Not** trusted by default — each binding needs the same exact approval as a native project hook (see Trust model below) |
| `.mini-agent/settings.json` (project, relative to CWD) | **Not** trusted by default — see Trust model below |
| `/etc/mini-agent/managed-settings.json` (Linux) / `/Library/Application Support/mini-agent/managed-settings.json` (macOS) / `C:\ProgramData\mini-agent\managed-settings.json` (Windows, experimental) — admin-controlled | Always trusted; unaffected by `disableAllHooks` |

Each file may have a top-level `hooks` object (keyed by event name) and a
top-level `disableAllHooks: true` boolean. `disableAllHooks` (from the global
or project file) or the `--no-hooks` CLI flag suppresses every non-managed
hook; managed hooks still run regardless. A missing or invalid file is not an
error — it just contributes nothing.

**Largely compatible with Claude Code's `.claude/settings.json`**: the
project's `.claude/settings.json` is read (its hook groups load beside the
native project file and need the same trust approval); Claude Code's global
`~/.claude/settings.json` is not imported. mini-agent's own `settings.json`
uses the same basic `hooks` schema. mini-agent never passes `command` to a
shell. A command string is tokenised into an executable and arguments (quotes
are honoured), so `"$CLAUDE_PROJECT_DIR"/.claude/hooks/check.sh --fast` works:
a leading `$CLAUDE_PROJECT_DIR` or `$MINI_AGENT_PROJECT_DIR` (also in braces) in
`command` or in an argument is replaced by the selected workspace at launch and
the file is content-bound; both variables are exported to the child. A command
string that uses shell operators (`;`, `|`, `&`, `<`, `>`) skips only that
handler with a startup notice; write it as `"command": "/bin/sh", "args":
["-c", "..."]` instead. Handlers written with an explicit `args` array need no
change.

### Handler schema

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash|Write",
        "hooks": [
          {
            "type": "command",
            "command": "./guard.sh",
            "args": [],
            "timeout": 30,
            "trust": "sandboxed",
            "env": { "GUARD_MODE": "strict" }
          }
        ]
      }
    ]
  }
}
```

| Field | Type | Description |
| ----- | ---- | ----------- |
| `type` | string | `"command"` or `"http"` (see HTTP handlers). Other Claude Code types (`prompt`, `agent`, `mcp_tool`) are skipped per handler with a warning; the rest of the file stays loaded. |
| `command` | string | Executable to run directly. Relative paths such as `./guard.sh` resolve from the canonical selected workspace; bare names resolve through absolute `PATH` entries only. Workspace-resident files are content-bound (see Trust model). Receives the stdin envelope as JSON; `$MINI_AGENT_PROJECT_DIR` is set to that same directory. To use a shell intentionally, set this to the shell executable and pass the script in `args`. |
| `args` | array of strings | Required, but may be empty. Passed directly as the executable's argv with no shell metacharacter expansion. |
| `timeout` | integer (seconds) | Per-hook timeout (also bounds its `if` condition); the whole process group is killed on expiry. Default: 60 for the gating events `UserPromptSubmit`, `PreToolUse` and `PermissionRequest` (a stuck gate fails fast; a timed-out `PreToolUse` denies the tool with `Hook failure: PreToolUse hook '<command>' timed out`; a `PreToolUse` hook that cannot start or exits other than 0 or 2 is named the same way, distinct from a hook's own `Blocked by guard rail` decision). Other events fail open: a handler that exits other than 0 or 2, times out or cannot start is ignored but reported once per session as a one-line notice (`hook '<command>' (Stop) exited 1; ignored (exit 2 blocks)`), 600 for every other event (as in Claude Code, so long test/lint hooks on `Stop` or `PostToolUse` are not killed). |
| `async` | boolean | When `true`, the hook's `if` condition and handler run in the background and its decision is ignored. Agent-turn work owns the background task, so turn cancellation still terminates and reaps it before the turn settles. Default: `false`. |
| `if` | string | Either a Claude Code permission rule, `Tool` or `Tool(pattern)` (for example `Bash(git push *)`, `Edit`, `Read(./.env)`; `*` is a wildcard, the legacy `Bash(npm:*)` prefix form works), matched in process against the event's tool name and primary input (command, path or URL) with no subprocess; or a shell command evaluated (with the same stdin envelope) before the handler runs, which must exit `0`. Shell text fails closed: a timed-out condition, one that cannot run, or one that exits 2, 126 or 127 (syntax error, not executable, not found) still runs the handler and is reported once as a notice; any other non-zero exit skips the handler. |
| `once` | boolean | Runs the handler at most once per event per session. A false `if` condition or a policy/preflight/spawn denial does not consume the binding; a successfully started child does. |
| `trust` | `"sandboxed"` or `"trusted"` | Subprocess authority. Default: `"sandboxed"`, which requires the configured general workspace sandbox and denies the hook and guarded action before child creation if the backend is unavailable. `"trusted"` is an explicit, audited containment bypass for reviewed automation; it does not restore the parent environment. |
| `env` | object of string values | Explicit environment additions. Values are literal (no shell expansion). The reserved `MINI_AGENT_PROJECT_DIR` key cannot be overridden in any ASCII case. Invalid names, NUL values, or case-insensitively colliding keys deny launch for portable Windows semantics. |

A handler that cannot be launched at all (a pinned workspace file changed after
load, the sandbox wrapper failed, launch preparation failed) is an infrastructure
failure, not a verdict: `PreToolUse` denies the call with `Hook failure: ...
could not launch ...` and `UserPromptSubmit` rejects the prompt, while `Stop`,
`SubagentStop`, `SessionStart`, `PostToolUse`, `PostToolUseFailure` and the
notification events fail open and report it once as `hook 'x' (Stop) could not
launch: ...; restart to review it`. `PostToolUse` and `PostToolUseFailure`
handlers that exit non-zero, time out, exceed the output limit or cannot launch
are reported the same way instead of being skipped silently. A hook is finished
when its own process exits: descendants that keep stdout/stderr open (a daemon
or `cmd &`) get a 250 ms drain period and are then terminated with the hook's
process group; they never hold the hook until its timeout.

Project-hook approval remains bound to the immutable canonical startup project
root where the configuration was loaded. Worktree selection does not reload or
reapprove hook configuration; it separately rebinds execution to the canonical
selected workspace. That execution root is identity-pinned, revalidated for the
stdin envelope and immediately before every condition and handler child, and a
failed rebind or directory replacement denies subsequent launches. Conditions
and handlers use that same selected root, environment, trust, and sandbox
policy. Changing the parent process cwd cannot retarget them. Before every
launch mini-agent clears the ambient environment, then
restores only `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TERM`, `LANG`,
`LC_ALL`, `COLORTERM`, `NO_COLOR`, `TMPDIR`, and the Windows runtime names
`SYSTEMROOT`, `WINDIR`, `COMSPEC`, `PATHEXT`, `TEMP`, `TMP`, `USERNAME`, and
`USERPROFILE`, `SYSTEMDRIVE`, `ProgramFiles`, `ProgramFiles(x86)`, and
`ProgramW6432` when present, plus the handler's `env` values and
`MINI_AGENT_PROJECT_DIR`. API keys and other ambient credentials are therefore
absent unless the hook owner explicitly provides them in `env`.
Sandbox backends override `TMPDIR` with their confined temporary directory.

`"sandboxed"` selects the same backend named by `sandbox-backend`, independent
of the model-action `sandbox` on/off switch. On Linux, `bwrap` exposes the
workspace and application cache as writable, a minimal runtime filesystem,
and no IP network. On macOS, Seatbelt allows host-readable files, limits writes
to the workspace, application cache, temporary directory, and `/dev/null`, and
denies network. Other backends have only their reported backend-defined
guarantees. The Windows AppContainer backend has no direct-exec hook path, so
on Windows `"sandboxed"` hooks report `requested-but-unavailable` and are
denied at launch; use `"trusted"` to opt out explicitly. `"trusted"` has ambient filesystem and network access by explicit
configuration consent, while retaining direct argv, canonical cwd, minimal
environment, timeout/output bounds, cancellation, and tree cleanup. Audit logs
name the event, executable, trust choice, containment request/availability,
filesystem status, and network status; they never log argv, environment
values, stdin, or hook output.
Inside containment, a fixed trusted launcher verifies the executable is
visible and emits a private readiness record immediately before direct `exec`.
If the wrapper starts but never reaches readiness (setup or pre-exec failure),
mini-agent classifies the outcome as policy denial rather than as a non-blocking
hook error; a `once` binding remains retryable.

Hook subprocess output has non-configurable hard limits: 1 MiB for stdout,
1 MiB for stderr, and 1.5 MiB combined. Stdout and stderr are drained
concurrently. Exceeding any limit is a hard hook failure: mini-agent kills and
reaps the process group, retains at most the bounded prefixes for diagnostics,
and never interprets truncated stdout as a complete hook decision. The same
cleanup occurs on timeout or output-consumer failure.

`matcher` (on the handler group, not the handler) follows Claude Code
semantics: omitted, `""`, or `"*"` matches every tool; a bare name or a
`|`/`,`-separated list is an exact case-insensitive match after tool-name
normalization (e.g. `Bash` ↔ `bash`, `Glob` ↔ `find_files`, `Edit|Write`
matches mini-agent's `write` tool); anything else is treated as a regex.
Invalid regexes are reported at load time.

MCP tool hooks match `mcp__<server>__<tool>` using the raw configured server
name and raw protocol tool name, regardless of the alias registered with the
model. MCP components retain their case; escape regex punctuation when needed.
For example, `mcp__alpha__search` and `mcp__.*` match an MCP `search` tool on
`alpha`, including when the model sees `alpha__search` or another allocated alias.
The pre/post/failure stdin envelopes keep that model-visible alias in `tool_name`
and include raw `mcp_server` and `mcp_tool` fields. Builtin normalization and
envelope names retain their existing behavior. The compatibility matcher label
is not a reversible identity when components contain `__`; use the structured
fields to distinguish those tuples. Identity is captured by the parent at tool
registration, never inferred from an alias or rewritten input.

### HTTP handlers

```json
{ "type": "http", "url": "https://hooks.example.com/pre", "headers": { "Authorization": "Bearer literal-token" }, "timeout": 30 }
```

An `http` handler POSTs the same JSON stdin envelope to `url` (absolute
`http`/`https` only) with `Content-Type: application/json` and the literal
`headers` (at most 32, no environment interpolation). A 2xx response body is
interpreted exactly like a command hook's stdout after exit 0 (decision JSON);
any other status behaves like a non-zero exit (the event's failure policy, so a
failing `PreToolUse` http hook denies). Redirects are not followed, the
response body is capped at 1 MiB, and `timeout` covers the whole exchange.
`command`, `args`, `env` and `if` are rejected for http handlers; `async` and
`once` work as for commands. The URL and headers are part of the hook's trust
identity and are shown in the project-hook approval prompt.

**HTTP hooks are off by default.** Set `hooks_http_enabled = true` in
`config.toml` (a sensitive key; project-local values need trust) to let them
send requests; otherwise they load but are never contacted, and `/hooks`
reports them as disabled.

### Prompt, agent and MCP tool handlers

```json
{ "type": "mcp_tool", "server": "memory", "tool": "save_observation", "input": { "file": "${tool_input.file_path}" } }
{ "type": "prompt", "prompt": "Does this command delete data? $ARGUMENTS", "model": "cheap", "timeout": 30 }
{ "type": "agent", "prompt": "Verify the change is safe: $ARGUMENTS" }
```

All three are **off by default** and are part of the hook's trust identity (server, tool, input,
prompt and model are shown in the project-hook approval prompt; `command`, `args`, `env`, `if`,
`url` and `headers` are rejected). `async` and `once` work as for commands.

- `mcp_tool` needs `hooks_mcp_tool_enabled = true`. It calls `tool` on the already connected MCP
  server named `server` (default timeout 600 s, at most 600 s); the text content of the result is
  read like a command hook's stdout after exit 0, an error result like a non-zero exit, a missing or
  closed server as a failure. `${a.b.c}` inside `input` string values is replaced by that path of the
  event JSON (nothing else is evaluated). The call is made by operator-authored, trust-approved
  configuration and does not prompt per call, so by default (`hooks_mcp_tool_unprompted` unset) the
  tool must be listed by the server with `readOnlyHint: true`; any other tool, an unlisted tool or a
  failed lookup is refused. Set `hooks_mcp_tool_unprompted = true` to allow any tool. The server is resolved within the current agent or session's captured MCP manager.
  Concurrent ACP sessions and subagents may reuse server names without changing another
  manager's hook target. Retiring that manager or changing its trusted project source revokes
  the captured hook capability; a stale capability cannot reconnect a retired server.
- `prompt` and `agent` need `hooks_model_enabled = true`, which sends the event JSON to a model
  provider. The handler's text is the instruction; `$ARGUMENTS` is replaced by the event (bounded
  to 64 KiB, fenced as untrusted data), otherwise the event is appended. The model must answer
  `{"ok": true|false, "reason": "..."}`: `false` blocks through the event's normal block path, an
  unparseable reply is a failure. The model is the startup model (or `model`, a quick-model name or a
  model of that provider); usage is attributed to the current run. Default timeouts: 30 s (`prompt`),
  60 s (`agent`). Expanded model prompts have a cumulative 1 MiB UTF-8 budget. MCP inputs have
  a 1 MiB serialized JSON budget, including escaping. Both count every placeholder occurrence. Expansion
  over the budget fails before contacting the backend; authored instructions and operands are
  never silently shortened to fit. By default the `agent` type is a tool-free verdict. With
  `hooks_agent_read_files = true` it becomes a read-only investigator: it may answer
  `{"read": "relative/path"}` up to 5 times (32 KiB per file, UTF-8 text) before giving its verdict.
  Reads go through the workspace capability (no `..`, absolute paths or symlinks, regular files only)
  and refuse `.git`, `.env*`, `.ssh`, `.aws`, key/pem files, names containing `secret` or
  `credential`, common infrastructure secrets (`*.tfvars`, `*.tfstate`, kubeconfig, `.docker`,
  `.kube`, `.pgpass`, `.htpasswd`, `*.p12`/`*.pfx`/`*.keystore`, `service-account*`), anything hidden
  by `.gitignore`/`.ignore`/`.git/info/exclude`, and every path your `read` permission rules deny (a rule that would
  ask also refuses, since a hook cannot prompt). File text is sent to the model as untrusted data. It has no write, shell or network
  tools. The model is still the startup model, not live `/model` switches.

Hook envelopes use the current logical session ID and transcript path, including after
`/new` or `/sessions`. ACP uses its own session ID and an empty transcript path. Child work
inherits its owning session identity and its explicitly selected workspace. Ignore matching
checks each parent before descending: an ignore file inside an excluded directory cannot
re-include a child; `.ignore` overrides `.gitignore`, which overrides `.git/info/exclude`.

Native discovery and agent-hook reads resolve a linked worktree's `.git` gitfile and optional `commondir` to the repository's common `info/exclude`. This grants read-only access to that exact Git metadata source outside the worktree, consistent with the existing common Git metadata contract; it grants no file-content capability outside the workspace. A nested discovery root also applies common excludes inherited from its repository ancestor. Per-directory `.gitignore` and `.ignore` retain their existing higher precedence.

Gitfile and `commondir` pointers are limited to 4 KiB, and repository `info/exclude` sources to 1 MiB. Hook-local ignore files also use the 1 MiB budget. Missing optional ignore files are allowed. Malformed or oversized pointers, unreadable or oversized Git metadata sources, and non-regular metadata files fail the ignore check. The final path component of each Git metadata file is opened without following symlinks or reparse points. Native ancestor `.gitignore`/`.ignore` retain their established optional-file and symlink behavior, and known-path ancestor metadata reads do not require permission to list those ancestors. Native `no_ignore=true` skips ignore metadata entirely while retaining permission-deny filters; hook reads always enforce ignore rules.

### Events

`PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `UserPromptSubmit`,
`Stop`, `StopFailure`, `SessionStart`, `SessionEnd`, `SubagentStart`,
`SubagentStop`, `PreCompact`, `PostCompact`, `Notification`,
`PermissionRequest`, `InstructionsLoaded`, `FileChanged`, `CwdChanged`.

The last five are observation-only (their output cannot block or grant):

| Event | When | Envelope fields | Matcher |
|-------|------|-----------------|---------|
| `PostCompact` | after a compaction committed (TUI, headless, ACP) | `trigger`, `compact_summary` (≤ 32 KiB) | `auto` / `manual` |
| `StopFailure` | a turn ended in an error instead of a response (TUI, headless) | `error` (≤ 8 KiB, sanitized) | — |
| `InstructionsLoaded` | instruction sources captured at startup, and nested `AGENTS.md`/`CLAUDE.md` delivered by a file tool | `file_path`, `load_reason` | `session_start` / `nested_traversal` |
| `FileChanged` | after a successful native `edit`, `write` or `notebook_edit` | `file_path`, `event: "change"`, `tool_name` | file base name |
| `CwdChanged` | the hook workspace was rebound (e.g. worktree switch) | `old_cwd`, `new_cwd` | — |

Other Claude Code event names (for example `PermissionDenied`, `ConfigChange`,
`TaskCreated`, `WorktreeCreate`, `Elicitation`, `PostToolBatch`) are accepted
with a load warning and stay inert; `/hooks` lists supported events, the
undispatched ones, and the handler types.

Interactive startup begins `SessionStart` as soon as resume state is known,
starts the independent agent/MCP prebuild, and joins the hook before accepting
the first user or automatic turn. The first frame does not wait for it: plain
typing, paste, scrolling and resizing work meanwhile, and a submission, slash
command, keybound action or quit first waits for the hook (and the native
startup join) to finish. Print and loop modes still join the hook
before constructing their first request.
`SessionEnd` (`"exit"`) runs whenever a print-mode run ends, including a
failed turn, a persistence failure, and a goal that exits with its own code.

Only `PreToolUse` is permission-blockable by default. A handler's stdout JSON
may set `"permissionDecision"` to `"deny"`, `"ask"`, `"allow"`, or omit it
(defer to the normal permission system). Claude Code's nested form is the
primary shape: `{"hookSpecificOutput": {"hookEventName": "PreToolUse",
"permissionDecision": "deny", "permissionDecisionReason": "...",
"updatedInput": {...}}}`. The flat `permissionDecision`/`permissionDecisionReason`
(or `reason`)/`updatedInput` fields, the deprecated top-level `decision`
(`"block"` is deny, `"approve"` is allow), and `"continue": false` (deny, with
`stopReason` as the reason) are accepted too; nested fields win. An unknown
`permissionDecision` value defers and logs a warning once. `deny` always blocks, holding even
under `--yolo`. `ask` forces an interactive confirmation regardless of
permission mode, and escalates to deny in non-interactive contexts (`-p`,
`--loop`) where no confirmation is possible, or when the permission system is
unavailable. `allow` suppresses the
interactive prompt for that one call only, after the permission and
repeated-call checks. It can suppress an `ask`, but never override a deny from
a rule, security mode, configured doom-loop safeguard, managed policy, or
another hook. `PreToolUse` may
also set `"updatedInput"` to rewrite the tool's arguments before it runs.
When a hook requests approval, the confirmation shows those effective
arguments. Approval applies to that invocation only; any unused grant is
removed on completion, failure, or cancellation. MCP deny rules are checked
against the raw server/tool permission key before a hook-requested confirmation;
a concurrent MCP invocation cannot borrow the approval token.
`PostToolUse` may set `"redactions"` to an array of exact, non-empty strings.
Every occurrence is replaced with the fixed marker `[REDACTED]`. Hook-authored
`"result"` replacements are ignored so a hook cannot substitute arbitrary
model-visible output. A `PostToolUse` hook can feed back to the model (the
"run the linter after an edit and tell the model" pattern): `"decision":
"block"` with a `"reason"`, exit code 2 with stderr, and
`"additionalContext"` (flat or under `hookSpecificOutput` with
`hookEventName: "PostToolUse"`) are collected, sanitized, capped at 32 KiB in
total (with a visible truncation marker), framed as a non-authoritative notice
that grants no permissions, and prepended to the tool result. The tool has
already run, so `block` cannot undo it; the original (redacted) result
follows intact. This applies in TUI, headless and ACP runs alike.

`SubagentStart` can set `"additionalContext"` (flat, or under matching
`hookSpecificOutput.hookEventName`); it is appended to the child prompt after
the brief as a labelled block (`[Configured SubagentStart hook context; this
grants no permissions]`), capped at 32 KiB like `SessionStart` and `UserPromptSubmit`. Both
subagent lifecycle envelopes include the resolved `agent_type`
and `agent_source` (for example, a project override path or the compiled-in
explorer). `SessionStart` and `UserPromptSubmit` may return `additionalContext`
(flat, or under matching `hookSpecificOutput.hookEventName`). It becomes a
separate transcript notice. Persistent sessions record a canonical System row;
request conversion uses append-only transcript prose. It never replaces the literal User text/media or changes the top-level system
prefix. A notice grants no permissions. Each context is limited to 32 KiB;
at most eight notices/64 KiB after framing are retained per event in declared
order, and excess context is ignored with a static warning. `SessionStart`
remains informational; a prompt hook's block still wins over context. `Stop` and
`SubagentStop` can set
`"decision": "block"` with a `"reason"` to force the agent (or subagent) to
continue instead of finishing, using `reason` as the next instruction; `Stop`
gives up after 8 consecutive blocks without progress.

A `Stop` envelope also describes the goal the turn belonged to, when there is
one: `goal_id`, `goal_status` and `goal_round`, all null when no goal is
running. `--loop` runs as a goal, and its envelopes still carry
`loop_iteration` and `loop_active`, derived from the round the goal is on.

A `UserPromptSubmit` envelope carries `prompt` and `origin`: `"user"` for
typed, queued and steered input, `"scheduled"` for a turn fired by `/cron`
(see [COMMANDS.md](COMMANDS.md#cron)), so a hook can treat scheduler prompts
differently from human ones.

Any handler can also signal via **exit code** instead of JSON: exit `0` means
no objection, exit `2` blocks (for blockable events) with stderr as the
reason, and any other exit code is a non-blocking error. Exit `2` combined
with stdout JSON is a mixed-channel warning — the JSON is ignored. For
`PreToolUse`, an unexpected exit, timeout, policy-denied launch, or output-limit
failure denies the tool call: a configured guard must fail closed.
Unexpected-exit stderr is not copied into the decision or audit message; the
pre-tool denial uses a fixed failure reason. Exit `2` retains its bounded,
control-sanitized block reason.

### Trust model

Project-level hook handlers (`.mini-agent/settings.json` — global and managed
hooks are trusted automatically) require interactive confirmation the first
time they'd run, keyed by a hash of the handler's definition (event +
matcher + command/args/timeout/etc.) and of the content of every workspace
file it executes; changing either changes the hash and requires
re-confirmation. Confirmations persist to
the state root at `hooks/trusted-hooks.json` (a user-level file, so child
processes/orchestrated subagents sharing it inherit trust automatically). In
headless contexts (`-p`, `--loop`) an unconfirmed project hook is skipped with
a warning rather than prompting, and one startup notice on stderr (also in the
dispatcher's startup notices) says how many project hooks did not run. An
operator approves them out of band with `mini-agent hooks trust --yes` (see
Global switches) or accepts them for one run with `--trust-project-hooks`.

**Brokered JS effects and hook matchers.** A `js` tool call is one tool call to
hooks (`js`, input = the script). The effects a script performs are also gated
under the ordinary tool names, so a guard written for the tool covers the same
action taken from a script: `writeFile` runs `PreToolUse` as `write` (input
`{"path", "content"}`), `fetch` as `web_fetch` (`{"url"}`), and `spawn` as both
`js_spawn` (`{"program", "arguments"}`) and `bash` (`{"command"}`, program and
arguments joined by spaces). A deny, an `ask` (no approval prompt is possible
here) or an exit-2 hook fails the effect with a permission error; a hook cannot
rewrite the input, because the grant is bound to the original target.
`PostToolUse` and `PostToolUseFailure` run after the effect settles with a
short summary (`file written`, `HTTP 200, N body bytes`, `exit 0, timed out:
false`) and are observation only. Read effects (`readFile`, `listDir`, ...) are
not hook-gated; permission rules still apply to every effect.

Project confirmation and subprocess authority are separate decisions. The
confirmation hash includes `trust` and `env`, so either change requires new
consent. Global and managed provenance does not silently select the trusted
bypass: omitted `trust` still means `"sandboxed"` for every source.

**Workspace hook files are content-bound.** A hook executable or script that
lives inside the workspace (`./guard.sh`, `sh hooks/guard.sh`, or a script
named in an `if` condition such as `./check.sh`) is ordinary workspace content
the model could otherwise rewrite to approve its own tool calls or escape the
sandbox. When hooks load, mini-agent records a SHA-256 digest of every file the
hook executes: the resolved executable; the script operand of a known
interpreter (`sh`, `bash`, `zsh`, `dash`, `ksh`, `python*`, `node`, `ruby`,
`perl`, `pwsh`; its first non-option argument); and the tokens of inline `-c`
text and of an `if` condition that are themselves executable-bit or shebang
files inside the workspace (lexically or through a symlink). Data and
configuration operands (`ruff --config pyproject.toml`, `git add Cargo.lock`)
are not executed and are not bound, so editing them neither disables the hook
nor makes the agent's write tools refuse them. Before every
launch the same operands are re-resolved against the selected workspace; a
changed file, a file that did not exist at load time, or a symlink retargeted
elsewhere denies the launch (which blocks a `PreToolUse` call, fail-closed)
until the session restarts. To avoid re-reading every bound file on every
launch, a file whose device, inode, size and nanosecond mtime/ctime all equal a
stamp taken from the handle that was just hashed, and whose last change was
more than a few seconds old when stamped, is not hashed again; any mismatch,
missing field (non-Unix platforms) or recently changed file takes the full
hash. The `write`, `edit`, and JS `write_file` tools also
refuse to modify a bound file in every security mode. For project hooks the
digests are part of the confirmation hash and are shown in the prompt, so a
rewritten script requires fresh confirmation on the next start; bindings that
execute no workspace file keep their existing approval. Global and managed
hooks need no confirmation, but their workspace-file digests are persisted
per project (as `hook-content-v1:` entries in the same trust store) the first
time they are seen. When a later start finds different content, an
interactive session asks whether to trust the change; a declined change or a
headless start keeps the hook installed but denies every launch (fail-closed
for `PreToolUse`) until the change is approved interactively, so a guard
rewritten in one session never silently takes effect in the next. First use
is trusted as configured, so prefer pointing global hooks at files outside
the workspace.

A token that starts with `$MINI_AGENT_PROJECT_DIR/` or
`${MINI_AGENT_PROJECT_DIR}/` is bound as the same path inside the workspace,
because the hook child receives exactly that value. The binding is otherwise
best-effort, and these gaps remain:

- **Sourced and read files.** Only files named by the executable, arguments,
  and condition are bound. A file a bound script sources (`. ./lib.sh`),
  imports, or reads on its own is not. Keep such helpers outside the
  workspace, or inline them into the bound script.
- **Other variables.** Paths built from any other variable (`$HOME/x`,
  `$DIR/check.sh`, command substitution) are not expanded and not bound.
- **Verify-to-exec window.** Digests are re-checked immediately before each
  child is created. A process that is already running (for example a
  background job started by the model's `bash` tool) could still swap the file
  between that check and `exec`. The `write`/`edit`/`write_file` refusal and the
  next start's re-check narrow this, but do not close it; a hook whose
  integrity matters against a concurrently running workspace process should
  live outside the workspace.

Bare command names (`sh`, `python3`) resolve only through absolute `PATH`
entries; empty, `.`, or other relative entries are ignored so a planted file in
the workspace can never shadow a system executable. `if` conditions always run
through `/bin/sh` on Unix. A handler's `if` condition and the handler share one
launch policy: the project directory and explicit environment are resolved once
for both, while program resolution, content-pin verification, sandbox wrapping
and execution-root validation still run for each launch.

### Global switches

| Flag | Effect |
| ---- | ------ |
| `--no-hooks` | Disables all non-managed hooks for this run. |
| `disableAllHooks: true` (in global or project `settings.json`) | Same effect, via config. |
| `--trust-project-hooks` (env `MINI_AGENT_TRUST_PROJECT_HOOKS`) | Runs this repository's project hooks for this run only, without the confirmation prompt and without recording anything. For CI and containers where the trust store is empty and no TTY exists. The content binding is captured at startup, so a hook script rewritten during the run is still refused. Consent comes from the operator's flag or environment, never from the repository. |
| `mini-agent hooks trust [--list\|--yes]` | Operator-side approval for unattended runs. Prints each pending project hook binding exactly as the interactive prompt does (event, matcher, argv, trust, environment keys, workspace file digests) and asks y/N; `--list` only prints, `--yes` records every pending binding in the user trust store. Global and managed hook changes are never approved here. |
| `--hooks-test <tool> [--hooks-test-input <json>]` | Dry-runs `PreToolUse` for `tool` against the loaded/trust-filtered dispatcher and prints the merged verdict/reason/`updatedInput`, then exits — no session, agent, or API key required. |

See [COMMANDS.md](COMMANDS.md#hooks) for the `/hooks` slash command.

## Mid-turn compaction

Historical tool results remain verbatim in the live model context by default, including
results older than the newest eight. The actual context-window budget determines when
compaction is needed; adding another tool result is not itself permission to erase earlier
evidence. `keep_recent_tool_results` is an optional finite count-only pruning policy for
operators who explicitly want that tradeoff. Existing files that explicitly set `8`
retain that policy; remove the key to use the evidence-preserving default. With it set, older results become recovery
notices while calls, session exports, undo/redo state and spill files stay intact.

Context pressure accounts for the selected policy. If the complete default context is over
budget, compaction summarizes the retained session prefix under its separate bounded rolling
input budget. It does not open recorded spill files; only output retained in the session is sent.

Automatic compaction is on by default (`compact_enabled = true`; set it to `false`
to turn it off). mini-agent compacts the conversation *between* turns after a response
finishes, when the accumulated session history exceeds `context_window - reserve_tokens`,
and *within* a turn when real prompt pressure crosses `mid_turn_compact_threshold`
(default `0.9`) in the TUI, headless `-p`, `/loop`, goal rounds, `--no-session` and ACP
prompts. A headless or ACP turn stops at the next complete tool batch, records its progress,
compacts the session history (in memory under `--no-session`) and continues with a
continuation prompt; ACP also sends a short agent-thought notice and compacts at most
three times per prompt. Headless relief has no fixed per-turn cap: it continues while each
compaction frees space and tools ran since the previous relief, and stops with a named reason
(nothing left to compact, a compaction freed no space or failed, or two reliefs with no tool
progress between them). Between turns a provider-native (Anthropic replay) session compacts like any other (TUI
auto-compaction and `/compact`, headless pre-turn compaction, and ACP prompts under token pressure): its signed thinking chain cannot be
summarized in place, so the compaction restarts the chain from the compacted transcript as a new
replay epoch, with a one-line notice (earlier thinking blocks are dropped). Mid-turn, headless
and TUI turns on one compact too (see below), and ACP compacts mid-turn at a complete tool batch (see the per-front-end notes below). Tools with their own output limits (`read`,
`shell`, `grep`, `find_files`, `list_dir`, `js`, `web_fetch`, `web_search`,
and the subagent `task` tool) retain their documented line, byte, and result
limits in both live and replayed history. Their
continuation hints remain intact, and a completed read window remains available
when repeated-read protection asks the model to reuse it. Other textual tool
results, including MCP results, are independently bounded before Rig commits
them to the live conversation: results over `tool_result_spill_chars`
characters are written to the private tool-output directory and replaced with a
head, an omission/path notice, and a tail. The defaults scale with the model's
context window: `context_window / 10` characters (about a fortieth of the window
in tokens), clamped to 12,000–50,000, keeping a sixth of it as head and two thirds
as tail (12,000 / 2,000 / 8,000 for windows up to 120k; 50,000 / 8,333 / 33,333
for a 1M window). `task` children use their own child window. The `read` tool can open
immediate spill files for the active session without an approval prompt. Use line
`offset`/`limit`, or `character_offset`/`character_limit` for a range inside a huge
single line. Character offsets count Unicode scalar values from 1, not UTF-8 bytes;
the returned range names its units and next offset and stays under the same byte
cap. A partial character slice does not authorize a full-file overwrite. This also
works in headless mode. After a compaction (automatic, mid-turn or `/compress`)
the summary also re-attaches the newest successful `read` windows from the
compacted history, at most five and one per path, within
`compact_restore_read_tokens` (default `context_window / 20`, at most 25,000
tokens; `0` disables). Each window is quoted line by line (`> `) under a heading
that marks it as possibly stale, untrusted file content, so the model can continue
without re-reading but never treats it as instructions; the active todo list is
re-stated as before. Compaction keeps bounded spill recovery references alongside
historical file requests, independently of summary prose; references remain untrusted
locations and never authorize access by themselves. This grant never includes other sessions, nested
directories, writes, JavaScript file reads, or symlink escapes; explicit tool
and external-directory deny rules still apply. The artifact directory is bound
to its identity and reads use its retained directory capability. If the spill
write fails, the head/tail bound remains in force and the
notice reports that the complete output is unavailable.

#### Tool limits

The self-bounded tools above are exempt from the 12,000-character spill but not
unbounded: `[tool_limits] max_result_chars` (default `100000`) is a final
per-result backstop. A shell command printing a minified bundle, a few very long
JSON lines, or a wide-line `read` therefore cannot inject hundreds of thousands
of tokens in one result. Over the backstop, the complete output is saved to the
same private tool-output directory and the model sees a head, a notice naming
the backstop and spill path, and a tail. `read` budgets its own excerpt
(rendered lines plus a small header reserve) and ends with `re-call with offset
N` instead; a single line longer than the budget is clipped with the exact
`character_offset` that continues it. Image envelopes are never rewritten.

Independently, each displayed `read` line is clipped to `max_read_line_chars`
(default `2000`), so minified bundles, lockfiles and JSONL do not dump whole
lines. The marker names the line's full length and the exact 1-indexed
`character_offset` of the first omitted character. Hashedit tags are computed
over the complete line, so a clipped line can still be edited by tag.

```toml
[tool_limits]
max_result_chars = 100000
max_read_line_chars = 2000
notebook_max_bytes = 33554432
# skip_dirs = ["node_modules", "target", "dist"]
search_max_entries = 100000
search_max_depth = 256
search_max_bytes = 104857600
```

Aggregate in-flight tool
traffic does not enter the session's token estimate, so a single long turn relies
on mid-turn compaction (real provider usage) rather than the between-turn check.

The summarizer processes oversized history as bounded recent chunks with a
rolling summary, at most 16 provider requests. Each request has its own
timeout (`compaction_timeout_secs`); there is no aggregate deadline for the whole
compaction, so a 16-request compaction can run for many times the per-request
limit. Request byte budgets use the same conservative 3.25-character token
estimate as session accounting. The summary response and the stored rolling
summary scale with the context window: the response may use up to
`context_window / 32` tokens (at least 4,096, at most 20,000, and never more than
the configured reserve unless the reserve is below 256), and the stored summary
keeps up to four bytes per such token (at least 16 KiB; 80,000 bytes for a 1M
window). A 128k window keeps the historical 4,096-token / 16 KiB bounds. When a
rolling summary exceeds its storage bound, each structured summary section
retains its heading and prefix instead of dropping the middle sections. Compaction boundaries snap backward to a
user or assistant message, or to the start of a completed tool-call batch (a call
record that follows a result with every earlier call already answered), so a
retained tool result is never separated from its call and a turn made only of
unnarrated tool calls still has a cut point. A cut at or before the previous
summary is treated as nothing to summarize (TUI and headless), so relief never
re-summarizes only the previous summary. If a provider still rejects an ordinary headless request (`-p`, `--loop`
or goal rounds) for exceeding its context limit, mini-agent records the progress the
turn already made, compacts the session once and retries once (continuing the task
when tools already ran). A second rejection, or a session with nothing older than the
kept recent history, surfaces the error, which points to `/compress` and
`compact_enabled` recovery. Native Anthropic replay history cannot be compacted in
place, so those turns surface the error directly.

#### Compaction by front end

| | TUI | Headless (`-p`, `--loop`, goals) | ACP |
|---|---|---|---|
| Triggers | between turns over `context_window - reserve_tokens`; mid-turn at `mid_turn_compact_threshold`; reactive after a provider length error; `/compress` | pre-turn; mid-turn relief; one reactive retry | between prompts under token pressure, the turn cap or the byte bound; mid-turn relief; one reactive retry; `/compact` |
| Kept verbatim | the most recent `keep_recent_tokens`, cut at a user/assistant record or a completed tool batch | same | mid-turn relief keeps `keep_recent_tokens` at the same legal cuts (falling back to the whole history when the tail alone is too large); turn-count/byte pressure and `/compact` cut at a turn boundary or summarize everything |
| Stored summary bound | window-scaled (see above) | window-scaled | the summarizer's window-scaled budget |
| File windows restored | yes (`compact_restore_read_tokens`) | yes | yes |
| Cache fork | yes, on a native prompt-cache route. A native Anthropic session forks from its native wire history (signed thinking blocks intact), cut before the user prompt at the compaction cut after the prompt sequence is proven identical to the session replay; otherwise, and for mid-turn relief, the text summarizer runs | same between turns | no |
| Relief cap per prompt | none | none (stops on no progress) | 3 for non-native sessions |
| Native (Anthropic replay) session | chain restarted as a new epoch | same | between prompts and mid-turn at a tool-batch boundary; chain restarted |
| Summarizer failure | history kept, error shown | history kept, run continues | history kept under token pressure, evicted only for the byte bound or turn cap; the client is told why |
| Cancel | Esc or Ctrl-C while compacting; history is unchanged. A progress line (elapsed time, `request k of ~n`) prints every ten seconds | interrupt | prompt cancellation |
| Report | line with messages, tokens freed net of the summary and the sidecar path | stderr line and a `compactions` object (`count`, `messages`, `tokens_freed`, `usage`) on the final JSON / stream-json result, plus a `compaction` record in stream-json as each one finishes | agent-thought notice, or the `/compact` reply; `/compact show` prints the active summary |
| User instructions | `/compact <instructions>` (manual only) | `--compact-instructions` | none |

The summarizer is asked for a handoff summary with fixed sections in this order:
`## Task` (the user's requests and standing constraints verbatim, latest request
marked), `## Progress`, `## Decisions` (with reasons and rejected approaches),
`## Findings` (errors with root cause and fix, exact identifiers), `## Open Items`,
`## Next Step` and `## Files` (last; the host re-attaches the full file list). It must
merge the previous summary without re-paraphrasing quotes or identifiers and drop an
item only when the new material shows it resolved. Storage bounding keeps each
`## ` section's heading, so the section names are part of the contract but are not parsed.

After a relief the continuation prompt tells the model that its earlier work is
condensed in the "[Recap of my prior work in this conversation]" message above (summary,
restored file windows that may be stale, then the live todo list and goal), to resume from
the recap's Next Step, and that details missing from the recap must be re-read; it is host text, so `/undo`,
session titles and later summaries do not treat it as the user's words. A session's
derived title is remembered at its first compaction and survives later ones. The
summarizer's output replaces the previous summary, and only its own prose (not the
appended file list or restored windows) is handed back as the previous summary. The
open todo list and the active goal are not stored in the summary: they are rendered
from their live stores into the replayed recap, so they never contradict the current
state. A summary the provider cut off at its output limit ends with
`[summary truncated by the output limit]`. `PostCompact` and `SessionStart(compact)`
fire only when a compaction record was committed; `PreCompact` fires once per
compaction, before the first summarizer request of either path.

While an interactive turn is in progress the session file stays at its pre-turn state, so
the turn's messages and the file-checkpoint records it created are appended to
`<session id>.turn.jsonl` beside it (private permissions, `fsync` batched to about once
per second; not used for native Anthropic sessions, which have their own checkpoint). A
crash, kill or power loss mid-turn is recovered at the next load: the journal is replayed
when it was started against exactly the snapshot that loaded, calls without a result are
closed as outcome-unknown, and the "previous turn was cut off" instruction is added. The
journal is deleted when the next snapshot is written or the session is deleted. Leaving the
interactive TUI prints the session id, token/cost totals and the `mini-agent --session <id>`
resume command to the normal screen (skipped without a terminal or with `--no-session`).

Compaction is otherwise irreversible, so each committed compaction also writes the
transcript it replaced to `<session id>.precompact-<n>.jsonl` beside the session file
(private permissions, one persisted message per line; the newest five are kept and all
go when the session is deleted or pruned by `session_retention_days`). `/compact undo`
(TUI) swaps the newest compaction's summary back for its sidecar's records and removes
that compaction record, while the summary is still the first record and the sidecar
exists. It is refused on native Anthropic sessions, whose replay history is bound to the
compacted transcript, and while a turn is running. Rewind checkpoints of the summarized
turns stay retired (their files cannot be restored), and a restored session that is still
over budget compacts again on the next turn. Headless and ACP sessions can copy the
sidecar's records back into the session JSON by hand.

Compaction is paid for like any other completion. The summarizer runs on the
session's model (or on `compaction_model` when set, at that model's prices), so the usage of every rolling request is summed and charged to
the session's token and cost counters, whether
the compaction was automatic (between turns, mid-turn, or before a headless
`-p` request) or a manual `/compress`. A headless `--output json` object
includes the compaction that ran before its turn in `usage` and `cost`. When a
goal is running, compaction during a round counts toward that round's tokens
and the goal's `max_tokens` bound (TUI, headless, and ACP); a manual
`/compress` between rounds is charged to the session only. ACP's process-local
logical session uses the same financial account and private daily usage ledger.
Requests completed before failed or cancelled compaction retain their observed
usage and captured-price receipts. Session-title requests
also charge their observed usage at the title model's
captured prices, including failed or cancelled requests. Headless JSON reports
this auxiliary work in `session_title_usage`, separately from the main turn's
`usage` and `cost` so an override model is never priced as the main model.
Titles are auxiliary session work outside the main goal-round usage summary;
their actual charges remain in total Session spend.

`mid_turn_compact_threshold` opts in to a second, *within-turn* check. On every
provider call mini-agent compares the real provider-reported prompt size against
`context_window`. When a tool-bearing call crosses the threshold, the runner
finishes every tool in that call's batch, emits their correlated results in
order, and pauses before another provider request can start. The TUI then
compacts and resumes the same task. Headless `-p`, `--loop` and goal rounds do the
same: the runner returns at that boundary, the turn's records are written to the
session (in memory only under `--no-session`), the session is compacted and the
task continues with a short continuation prompt, for as long as each compaction frees space
(there is no fixed number of compactions per turn; a relief stops, naming the reason, when
nothing older than the kept recent history is left to compact, a compaction freed no space or
failed, or two consecutive reliefs occur with no tool progress between them). A
boundary at which nothing older than the kept recent history exists continues
without the mid-turn trigger. ACP prompts relieve the same way and continue the same prompt (non-native sessions stop at most three times per prompt; native sessions follow the headless stop rules below). A native Anthropic replay session
cannot be summarized in place (its signed thinking blocks and tool pairing replay
verbatim), so on one the relief closes the native epoch at the tool-batch boundary (every
completed tool result is saved), compacts the saved transcript, restarts the thinking chain from
it as a new epoch (earlier thinking blocks are dropped, with a one-line notice) and resumes the
task with the continuation prompt in ordinary headless `-p` and ACP prompts
(an ACP relief stops, with an error naming the reason, when the segment since the
last one ran no tools or its compaction found nothing to compact). Automatic
headless goal rounds and `--loop` currently require a compatible non-native
history route: native Anthropic replay refuses those paths until their
round-publication ownership is implemented. See [Goals](GOALS.md). The interactive UI
closes the epoch and compacts there too, then restores your prompt so Enter continues on the
compacted context. When nothing can be compacted, headless stops with an explicit "context is N%
full ... follow-up prompt ... or start a fresh context" error and the completed tool results
saved, instead of failing with a provider context error; a follow-up prompt compacts first. It never aborts an in-flight tool merely to
create a compaction boundary.

Tool calls and results are persisted as structured session messages before the
boundary event, so the summarizer consumes the exact transcript rather than a
capped presentation trace. Any assistant prose already streamed before the
batch is retained as assistant history. A text-only terminal response has no
tool-result boundary and therefore settles normally; ordinary between-turn
compaction remains available afterward.

Provider usage is normalized without double-counting cache detail. Anthropic's
native Messages API reports uncached `input_tokens`, cache reads, and cache
writes separately, so all three count toward prompt pressure. OpenAI input
counts [include cached tokens](https://platform.openai.com/docs/api-reference/usage/audio_transcriptions_object),
OpenRouter returns cached tokens as a breakdown of
[`prompt_tokens`](https://openrouter.ai/docs/guides/best-practices/prompt-caching),
and Gemini says
[`promptTokenCount` includes cached content](https://ai.google.dev/api/generate-content).
Those routes therefore use the primary input count. For a non-native compatible
gateway that reports cache components separately, mini-agent uses the larger
normalized `total_tokens - output_tokens` prompt count rather than adding cache
details blindly.

Verbose logging reports uncached input, cached input, and cache-creation input
for each completion. Within one unchanged agent session, the system preamble
and serialized tool definitions remain byte-identical across turns; explicit
context/tool invalidation rebuilds the agent and intentionally changes that
cache prefix.

Before the first provider usage calibration, narrow text is estimated at a
conservative 3.25 characters per token instead of 4. This safety margin targets
code and JSON, which tokenize more densely; real usage replaces the estimate as
soon as a complete provider snapshot arrives.

- **On by default.** With no value set the threshold is `0.9`. Set `0` to turn
  mid-turn compaction off while keeping between-turn compaction.
- **Gated by `compact_enabled`.** `compact_enabled` is the master switch. If it
  is `false`, `mid_turn_compact_threshold` is ignored and nothing compacts.
- **Range.** A fraction in `(0.0, 1.0]`. An out-of-range value disables
  mid-turn compaction and mini-agent prints a warning at startup
  explaining the correct form, rather than failing silently. `0.80` is a
  reasonable starting value; it leaves headroom below the
  context window while still keeping the live prompt small enough to avoid the
  attention degradation ("context rot") that large, full context windows suffer.

```toml
compact_enabled = true            # master switch (default true)
context_window = 24576
mid_turn_compact_threshold = 0.80 # compact mid-turn at 80% real prompt pressure
```

## Custom provider credentials

Every `custom_providers` entry is credential-isolated: its API key comes only
from `--api-key` (when the entry is the session's startup provider), the
variable named by its own `api_key_env`, or `api_keys["<entry name>"]`. A
`--api-key` given for another provider is never sent to it. The vendor key of its `provider_type`
(`OPENAI_API_KEY`, `GEMINI_API_KEY`, `api_keys.openai`, ...) is never used, so a
real vendor key is not sent to a third-party `base_url` that merely speaks the
same protocol.

This applies even when the entry's name is a built-in alias (`custom`,
`openai`, `anthropic`, `gemini`, `google`, `ollama`, `openrouter`). Two rules
cover that case:

- An entry named after a built-in (with a matching `provider_type`, or named
  `custom`) whose `base_url` has the vendor's own origin
  (same scheme, host and port as `https://api.openai.com`,
  `https://api.anthropic.com`, `https://generativelanguage.googleapis.com`,
  `https://openrouter.ai` or `http://localhost:11434`) keeps that vendor's
  normal key resolution, because the key still goes to the vendor. This is how
  a custom entry can add headers or timeouts to a built-in.
- For any other `base_url`, the entry is isolated, and an entry named after a
  vendor (anything but `custom`) also cannot read `api_keys["<name>"]`, because
  that slot holds the vendor key. Configure it with `api_key_env`. An entry
  named `custom` may use `api_keys.custom` as well.

When no key is found, the error names the custom provider and says which
variable or `api_keys` entry to set:

```toml
[custom_providers.custom]
provider_type = "openai"
base_url = "https://gw.example/v1"
api_key_env = "GATEWAY_API_KEY"   # or: api_keys.custom = "..."
```

A custom provider can also back a quick-model alias used by a subagent persona,
for example a `glm` provider serving write-mode implementer children; see
[Designer → implementer → reviewer pipeline](SUBAGENTS.md#designer--implementer--reviewer-pipeline).

If you deliberately run a proxy that should receive your vendor key (for
example a local logging proxy in front of OpenAI), opt in on that entry:

```toml
[custom_providers.openai]
provider_type = "openai"
base_url = "http://127.0.0.1:8080/v1"
inherit_builtin_key = true   # sends OPENAI_API_KEY / api_keys.openai to base_url
```

`inherit_builtin_key` defaults to `false`. When it is `true`, the entry
resolves keys like its `provider_type` built-in, whatever its name: its
`api_key_env` if set, otherwise the vendor variable, then `api_keys` under the
vendor slot (`openai`, `gemini`, ...) or under the entry's own name.

### Local OpenAI-compatible servers (LM Studio, llama.cpp, vLLM)

A custom provider whose `base_url` is a loopback address needs no API key and
sends no `Authorization` header; no placeholder is required:

```toml
[custom_providers.lmstudio]
provider_type = "openai"
base_url = "http://127.0.0.1:1234/v1"   # llama.cpp: http://127.0.0.1:8080/v1, vLLM: http://127.0.0.1:8000/v1
api_style = "completions"
model = "qwen2.5-coder-7b-instruct"
```

Run `mini-agent --provider lmstudio`. A non-loopback server that needs no key
declares it with `api_keys.<name> = "none"`; otherwise a custom provider without
a key still fails closed. Configured keys, `api_key_env` and credential commands
take precedence over the loopback default.

## OpenAI API styles and custom headers

The `openai` provider (and any custom provider with `"provider_type": "openai"`)
can talk to either of rig's two OpenAI transports:

- **`responses`** — the Responses API (`/responses`). Default for
  `api.openai.com` (no `base_url`). Required for GPT-5-series models, which
  reject `max_tokens` on Chat Completions and expect `max_completion_tokens`.
- **`completions`** — the Chat Completions API (`/chat/completions`). Default
  when a custom `base_url` is set, because most OpenAI-compatible gateways
  (vLLM, LiteLLM, self-hosted) implement only this endpoint.

`api_style` is a **custom-provider field only**. It is read from a
`custom_providers` entry whose name matches the selected provider, and a custom
provider entry requires a `base_url`; there is no top-level `api_style` key and
no way to set one on the built-in `openai` provider as such. Because a
`base_url` is present by construction, the auto-detected default for every
custom provider is `completions` — so a Responses-only endpoint (Azure's `v1`
surface, a LiteLLM `/responses` route) needs `api_style` set explicitly or it
will be addressed as Chat Completions.

The way to force a transport is therefore to define the endpoint as a custom
provider and select it by that name. A custom provider may reuse the name
`openai`, which shadows the built-in for the whole resolution path (with a
non-OpenAI `base_url` it then needs its own `api_key_env`; see Custom provider
credentials above):

```toml
[custom_providers.azure-responses]
provider_type = "openai"
base_url = "https://example.openai.azure.com/openai/v1"
api_key_env = "AZURE_OPENAI_API_KEY"
api_style = "responses"
```

Selecting the built-in `openai` provider with no custom entry uses no
`base_url` at all, and therefore always resolves to `responses`.

Responses requests include an opaque SHA-256 `prompt_cache_key` derived from the
stable session ID, keeping consecutive turns on the same provider cache route.
An explicit `prompt_cache_key` in `extra_body` overrides this generated default,
and an explicit `"prompt_cache_key": null` removes it.
On Chat Completions the generated `prompt_cache_key` (and the global
`[reasoning] effort` as `reasoning_effort`) is sent only to the built-in OpenAI
endpoint and Azure OpenAI; a custom OpenAI-compatible gateway that validates the
body strictly never receives them unless `extra_body` sets them explicitly.
Chat Completions requests on those routes get the identical generated key for an OpenAI-family
model id (same session, same key, whichever `api_style` is selected), unless
the model id is in the Claude family, which instead uses the `cache_control`
markers described next (mini-agent-fb20s).

#### Claude prompt caching on OpenAI-compatible gateways (`prompt_caching`)

`custom_providers.<name>.prompt_caching` (boolean, default `false`) opts a
Chat Completions custom provider into Anthropic-style `cache_control`
breakpoints — on the system prompt, the last tool definition, and the
conversation tail — for requests whose model id is in the Claude family
(`bedrock.anthropic.*`, `vertex.anthropic.*`, `claude-*`, or any
`/`-delimited path ending in a `claude-*` segment). This targets gateways
that front a native Anthropic/Bedrock/Vertex backend over an OpenAI-shaped
wire format (e.g. a LiteLLM proxy): with the markers, the gateway's prefix
cache reports hits on repeat turns instead of re-billing the same system
prompt, tools, and settled history every call. It has no effect on the
Responses API style, and no effect for a non-Claude model id, so it is safe
to enable even when one `custom_providers` entry serves several model
families — only the Claude-family requests are marked. A gateway that
ignores or rejects the `cache_control` field is unaffected while this stays
off (the default); enabling it against a gateway that silently drops the
field is also harmless, just ineffective. When `cache_ttl = "1h"` (see
below) is set, the marker carries `"ttl": "1h"` instead of the implicit
five-minute default. Quick models that route through a `custom_providers`
entry inherit that entry's `prompt_caching` setting; there is no separate
per-quick-model override.

```toml
[custom_providers.litellm-gw]
provider_type = "openai"
base_url = "https://litellm.example.com/v1"
api_key_env = "LITELLM_API_KEY"
prompt_caching = true
```

#### Per-model token prices on custom providers (`model_prices`)

`custom_providers.<name>.model_prices` (table, default empty) carries
per-model USD-per-million-token prices keyed by the exact model id, so a
gateway configured only as a `custom_providers` entry — no `quick_models`
alias needed — can report `/cost` instead of `cost:?`, and `max_budget_usd`
can bound spend on it. Each entry mirrors `quick_models`' price fields:
`input_token_cost`, `output_token_cost`, `cache_read_token_cost`,
`cache_write_token_cost`, and `cache_write_1h_token_cost`, all non-negative
and finite (an invalid value fails config load, and an unrecognized key in
the table is rejected rather than silently ignored). A missing tier falls
back to the embedded catalog by this entry's `provider_type` (e.g. a
Claude-via-Bedrock route falls back to Anthropic's published rates); a model
absent from the table entirely has no price from this source. Resolution
order for a request's prices is: a cached live model listing, then this
table, then the embedded catalog, then a `quick_models` alias that happens to
point at the same `provider`/`model` pair — so a `quick_models` entry stays
the way to override a specific alias's price without touching the provider's
table. This feeds the status line, the spend account, and `max_budget_usd`
for both the main session and subagent/advisor/judge calls.

A custom provider with no `model_prices` entry (and no catalog or listing
price) is unpriced: headless `--output json` reports `"cost": 0` and
adds `"cost_unpriced": true`, so 0 means "not priced", not "free". An explicit
zero in `model_prices` (or a quick model) is a known free price: it is not
`cost_unpriced`, and `/model` shows "free (explicit zero price)". Cached
tokens are read from the response's `prompt_tokens_details.cached_tokens`
(Chat Completions) and stay 0 when the gateway omits that field.

```toml
[custom_providers.litellm-gw]
provider_type = "openai"
base_url = "https://litellm.example.com/v1"
api_key_env = "LITELLM_API_KEY"

[custom_providers.litellm-gw.model_prices."bedrock.anthropic.claude-sonnet-5-5"]
input_token_cost = 3.0
output_token_cost = 15.0
cache_read_token_cost = 0.3
cache_write_token_cost = 3.75
```

For local HTTP(S) endpoints, connection pooling is disabled to avoid stale
keep-alive sockets used by some local servers. Local detection covers loopback
and unspecified IP addresses, `localhost` (including `.localhost` subdomains),
and `host.docker.internal`; lookalike remote domains are not treated as local.

Custom providers may also send arbitrary HTTP headers, which is useful for
gateways behind an auth proxy such as Cloudflare Access. Header values support
`${ENV_VAR}` expansion, so secrets stay in the environment rather than in the
config file:

```json
{
  "custom_providers": {
    "company-gateway": {
      "provider_type": "openai",
      "base_url": "https://gateway.example.com/v1",
      "api_key_env": "GATEWAY_API_KEY",
      "headers": {
        "cf-access-client-id": "${CF_ACCESS_CLIENT_ID}",
        "cf-access-client-secret": "${CF_ACCESS_CLIENT_SECRET}"
      }
    }
  }
}
```

The optional `timeout_secs` field overrides the default HTTP timeout for the
provider. Provider HTTP redirects stay within the initial request's origin
(scheme, host, and effective port), with at most ten redirects. A redirect to
another origin fails before forwarding credentials or custom headers; configure
the destination directly as `base_url` if it is the intended provider endpoint.
TLS certificate verification can be disabled with
`"danger_accept_invalid_certs": true` (for self-signed or internal-CA
gateways) — use with care, as it makes the connection vulnerable to MITM.

When OpenRouter pricing or context metadata is missing, startup refreshes it
opportunistically while the remaining local initialization runs. Readiness
never waits for that network request: a refresh still pending at the dispatch
boundary is cancelled, and the existing session/catalog values are kept. The
foreground abort join has a 100 ms ceiling; a runtime reaper retains ownership
of any task still cancelling until it completes. A refresh that finishes in
time updates only fields that are still missing.
Catalog prices must be present, finite and nonnegative after conversion to the
per-million-token unit. Missing, malformed, negative or non-finite tiers remain
unpriced; they cannot invent a free pair. An explicit zero pair is known free,
even without context metadata. Useful context metadata remains available when
pricing is incomplete. A zero catalog context limit is treated as missing,
preserving the session's existing limit. Capped requests require complete known
pricing; uncapped cost reports identify incomplete tracking.
`custom_providers.openrouter.timeout_secs` continues to govern the request
while it is live. If a custom provider shadows `openrouter`, its pricing catalog
is fetched from `{base_url}/models`, using that provider's credentials and
headers. The built-in provider uses `https://openrouter.ai/api/v1/models`.

## Reasoning controls (`[reasoning]`)

`[reasoning]` holds first-class controls for the OpenAI family. They are typed
rather than hand-written `extra_body` JSON because the Responses request body is
validated against a closed schema: a misspelled key there is dropped in silence,
and an out-of-range `include` value fails every request.

```toml
[reasoning]
effort = "medium"            # low | medium | high | xhigh | max (provider/model dependent; OpenAI also none/minimal)
summary = "auto"             # auto | concise | detailed
encrypted_content = true     # default: true
store = true                 # omit to leave the provider default alone
```

The table rejects unknown keys, and each value must be one of the spellings
above — an unknown one is rejected at config parse time instead of turning every
request into a provider error.

| Key | Responses API | Chat Completions |
| --- | ------------- | ---------------- |
| `effort` | `reasoning.effort` | top-level `reasoning_effort` |
| `summary` | `reasoning.summary` | ignored — Completions has no equivalent |
| `encrypted_content` | adds `include: ["reasoning.encrypted_content"]` | ignored |
| `store` | top-level `store` | ignored |

Only the keys you set are sent: with no `effort` and no `summary` no `reasoning`
object is built at all, and with no `store` the provider's own default is left
untouched.

### Native Claude and session overrides

The main native Anthropic adapter maps effort to `output_config.effort` and
selects adaptive thinking on models that support it. OpenRouter's Anthropic
routes instead receive `reasoning.effort`; native fields are not substituted for
the gateway protocol. Unset controls retain the provider defaults. Raw controls
keep their existing precedence over global typed config; an explicit session
`/effort` override owns its effort and compatible thinking mode. Schema output
format and effort share the same native `output_config`.

`/effort` reports the effective level/source. `/effort low|medium|high|xhigh|max`
persists the main-session override, and `/effort default` clears it. Supported
levels depend on the actual adapter and model: Opus/Sonnet4.6 omit `xhigh`, and
Opus4.5 supports only low/medium/high. Unsupported levels are refused. Native
OpenAI does not accept the new `max` value here.

Model ids outside the exact table are handled conservatively:

| Model id | Configured `[reasoning] effort` | Session `/effort` |
| --- | --- | --- |
| Official-looking newer Claude id (`claude-<opus\|sonnet\|haiku\|fable\|mythos>-<major>[-<minor>][-YYYYMMDD]`, 5.x or 4.6+), e.g. `claude-opus-5-9` | Sent as `output_config.effort` with adaptive thinking, like current models | Same |
| Bedrock/Vertex spellings (`us.anthropic.claude-sonnet-5`, `anthropic.claude-opus-4-8-v1:0`, `claude-sonnet-4-5@20250929`) | Normalized to the native id, then as direct Anthropic | Same |
| Other unknown Claude/gateway aliases | Dropped with a warning (the turn still runs) | Refused |
| Gemini 3 (`gemini-3*`) | `generationConfig.thinkingConfig.thinkingLevel` (`minimal`/`low`/`medium`/`high`; `xhigh`/`max` map to `high`) | Same |
| Gemini 2.5 (`gemini-2.5*`) | `generationConfig.thinkingConfig.thinkingBudget` (none 0 (128 on Pro), minimal 512, low 2048, medium 8192, high 16384, xhigh/max the model ceiling) | Same |
| Other Gemini models | Dropped with a warning | Refused |
| Ollama | Not mapped; configured effort is ignored | Refused |

An explicit `thinkingConfig` in `extra_body.generationConfig` always wins over the mapped
value, and Gemini thinking is set with `/effort`, not `/reasoning on|off`.

Native `/reasoning on|off|default` controls request thinking without changing the
signed system prefix or the feed's display preference. Models such as Opus5.5
cannot disable thinking; lower effort is available instead. No manual thinking
budget or summarized display is invented. Separately built auxiliary models keep
their own policy; session overrides belong to main-session work.

An idle native control change retains the exact acknowledged model boundary and
current host/workspace owner. It publishes InFlight before changing the closed
setting, then republishes the same proven completed boundary after the owned
write. It cannot heal an unfinished context or change a parked tool reply.
Model-visible history, permissions, accounting and receipts remain unchanged.

See the primary [effort](https://platform.claude.com/docs/en/build-with-claude/effort),
[thinking](https://platform.claude.com/docs/en/build-with-claude/thinking) and
[OpenRouter reasoning](https://openrouter.ai/docs/guides/best-practices/reasoning-tokens)
contracts. `src/provider_effort.rs` owns the closed protocol/model compatibility
and precedence rules; its model table requires deliberate updates for new IDs.

**Encrypted reasoning content is requested by default**, including when no
`[reasoning]` table is configured. A persisted reasoning item can only be
replayed on a later turn if its content came back in the first place, and the
Responses API returns that content only when the request asked for it. Without
it a persisted item carries nothing but an id, and that id resolves only against
server-side state the upstream happened to keep. Set
`encrypted_content = false` only for an endpoint that rejects the `include`
value.

The Responses request sends `store: false` by default whenever encrypted
reasoning content is requested (the default): this agent always replays the full
input and encrypted reasoning, so server-side retention buys nothing and only
keeps file contents and command output retrievable by response id. Set
`store = true` to opt back in. With `encrypted_content = false` the ids need
server state, so `store` is left to the provider default (true at OpenAI).

`previous_response_id` is deliberately not exposed. This agent always sends the
full input for a turn, so a globally pinned id would resend the whole
conversation *and* ask the provider to prepend a stored one. It is stripped from
`extra_body` at config load for the same reason (see below).

Responses requests also carry the generated `prompt_cache_key` described above.
An explicit value in `extra_body` still wins over any generated default.

## Provider-specific request body parameters

`headers` only touches HTTP headers. Some providers also accept parameters in
the JSON request *body* — for example OpenRouter's `plugins` presets that select
a routing strategy:

```json
{
  "model": "openrouter/fusion",
  "plugins": { "preset": "general-budget" }
}
```

`extra_body` injects arbitrary JSON into the completion request body. It is
shallow-merged (top-level keys win on collision) and works for **every**
provider — OpenAI, Anthropic, Gemini, Ollama, OpenRouter, and any custom
provider — not just OpenRouter. The same value is applied to the main agent and
the isolated `/btw` agent so they behave identically.

It can be set at two levels, resolved most-specific first:

1. **Per `quick_models` entry** — applies only when that model is active.
2. **Global top-level `extra_body`** — applies to every model, including the
   base `model`, unless a matching `quick_models` entry overrides it.

```toml
# Global default — applies to the base model and any model without its own value.
model = "openrouter/fusion"
provider = "openrouter"
extra_body = { plugins = { preset = "general-budget" } }

# A quick-model entry overrides the global value for that model.
[quick_models.quality]
provider = "openrouter"
model = "openrouter/fusion"
extra_body = { plugins = { preset = "quality" } }
```

In YAML:

```yaml
extra_body:
  plugins:
    preset: general-budget
quick_models:
  quality:
    provider: openrouter
    model: openrouter/fusion
    extra_body:
      plugins:
        preset: quality
```

Note that body parameters are **provider-specific**: a key one provider
understands may be ignored or rejected by another. Unlike `temperature`, a
global `extra_body` does not follow model switches, so prefer setting it per
`quick_models` entry — bundled with the matching `provider`/`model` — when the
parameter is tied to a specific provider.

### `extra_body` validation on the Responses path

When a provider resolves to the OpenAI family **and** to the Responses API, its
`extra_body` is interpreted against a closed request schema, so it is checked at
config load. The check runs on the global `extra_body` and on each
`quick_models` entry whose provider resolves the same way; every other provider
and the Chat Completions path are left untouched.

- **Unknown keys warn.** The Responses request body honors `background`,
  `include`, `metadata`, `parallel_tool_calls`, `previous_response_id`,
  `prompt_cache_key`, `prompt_cache_retention`, `reasoning`, `service_tier`,
  `store`, `stream`, `text`, `top_p`, `truncation` and `user`. Anything else is
  dropped without a word by the client, so load-time emits a warning naming the
  keys instead. Chat-Completions habits such as `reasoning_effort` or
  `max_completion_tokens` are exactly the case this catches: use `[reasoning]`
  instead.
- **`previous_response_id` is stripped**, with a warning, for the reason given
  in the `[reasoning]` section above.
- **An unsupported `include` value is a hard error.** `include` must be an array
  of strings drawn from `code_interpreter_call.outputs`,
  `computer_call.output.image_url`, `file_search_call.results`,
  `message.input_image.image_url` and `reasoning.encrypted_content`. Anything
  else would fail *every* completion request with an opaque client error, so
  startup refuses it and names the accepted list.

## Status bar

The status bar at the bottom is configurable through `[statusline]`: up to 3
lines, each an ordered list of segments. When `[statusline]` is absent, a
built-in single-line layout is used.

The default line distinguishes `ctx 10k/1.0M 1%` (the current request context)
from `in:134k out:1k` (cumulative session tokens across model requests). Each
request can resend the context, so cumulative input can exceed the current
context many times. `calls:13` counts accepted, deduplicated reported model
requests, including auxiliary requests; `calls:≥13` means a tracked minimum and
`calls:?` means older/imported history, an unreported request, or tracking uncertainty prevents
an exact count. Counts survive session saves without reading the ledger during rendering.
`cache:85%` reports cumulative cache reads against normalized prompt tokens and
appears when cache usage has been reported. Unknown pricing displays dim
`cost:?`; a previously recorded amount with incomplete pricing displays `$0.1234+?`.
Known zero prices remain distinct from unknown prices. `/context` and `/cost`
provide the full breakdown.

A segment with `item = "command"` shows the first line of a program's output, for example the
current Kubernetes context:

```toml
[[statusline.lines]]
[[statusline.lines.segments]]
item = "command"
command = "kubectl"                       # run directly, never through a shell
args = ["config", "current-context"]
interval_secs = 15                        # at least 1, default 10
timeout_secs = 2                          # 1-10, default 2; the process group is killed after it
```

The command runs off the UI task through the same launcher as `api_key_commands` (own process
group, 16 KiB output cap, stderr discarded, your environment, outside the model sandbox) and gets
a small JSON document on stdin (`model`, `provider`, `cwd`, `session_id`, `context_percentage`,
`cost`). Its first stdout line, stripped of terminal control sequences and limited to 120
characters, is cached and shown; a failure, empty output or a timeout shows nothing. Only the
**global** config can define command segments: they are dropped from project configs at load (with
a log warning), trusted or not.

When the terminal narrows, whole items fold instead of silently losing their
last letters. Icons, caps, and decorative separators go first; the combined
`context` item can shorten to `ctx 1%`, and paths can shorten to a basename or
`…`. Lower-priority token/call/cache totals, then cost, then Git/path items drop
before model and context. Prompt, mode, sandbox, and goal/loop/cron state remain last.
A remaining item too wide for the row gets a visible trailing `…`. The renderer
reserves the last terminal cell on every platform to avoid eager console
wrapping; resizing relayouts the retained spans at the new cell width.

```toml
# Line 1
[[statusline.lines]]
segments = [
  { item = "cwd", color = "blue" },
  { item = "separator", text = " " },
  { item = "git_branch", color = "magenta" },
  { item = "git_changes", color = "yellow" },
  { item = "flex_separator" },          # fills the row, pushing the rest right
  { item = "context_used", color = "green" },
  { item = "separator", text = "/" },
  { item = "context_max", color = "green" },
  { item = "separator", text = " " },
  { item = "context_percentage", color = "green" },
]

# Line 2 (optional)
[[statusline.lines]]
segments = [
  { item = "session_name" },
  { item = "separator", text = "  " },
  { item = "session_id", color = "dark_grey" },
  { item = "flex_separator" },
  { item = "tokens_input", color = "cyan" },
  { item = "separator", text = " " },
  { item = "tokens_output", color = "cyan" },
  { item = "separator", text = " " },
  { item = "cost", color = "green" },
]

# Line 3 (optional)
[[statusline.lines]]
segments = [{ item = "prompt", color = "white", bg = "#202020" }]
```

Each segment has:

| Field   | Description |
| ------- | ----------- |
| `item`  | The element to show (required). See the list below. |
| `color` | Foreground color: a name (`red`, `dark_cyan`, `light_blue`, ...) or `#rrggbb`. Optional. |
| `bg`    | Background color, same format. Optional. |
| `text`  | Literal text for the `separator` item. Optional (defaults to a space). |
| `left`  | Powerline cap glyph drawn before the item. A name (see below) or any literal string. Optional. |
| `right` | Powerline cap glyph drawn after the item. Optional. |
| `icon`  | Glyph shown before the value. `true` uses the item's built-in icon; a string sets a custom one (a named icon or a literal glyph). Optional. Needs a Nerd Font. |
| `priority` | Optional retention priority (0–239): larger values drop later. Safety state and prompt have protected higher priorities. |
| `min` | Optional literal compact form used before dropping an item; sanitized, never evaluated; mode/sandbox/goal/loop/cron retain their actual value. |
| `always` | Force a numeric item (`tokens_input`, `tokens_output`, `cost`, `todos`, `queue`, `background_jobs`) to show even when its value is `0` (normally hidden until non-zero). Optional. |

Items with a built-in icon (used by `icon = true`): `git_branch`, `git_changes`,
`git_status`, `cwd`, `model`, `cost`, `context_used`/`context_max`/
`context_percentage`, `session_name`/`session_id`, `prompt`, `mode`, `loop`,
`goal`, `cron`, `btw`, `compaction`. Named custom icons for `icon = "<name>"`: `branch`,
`folder`, `chip`, `dollar`, `database`, `hash`, `terminal`, `lock`, `pencil`,
`sync`. Any other value is used literally, so a raw codepoint works too.

```toml
[[statusline.lines]]
segments = [
  { item = "git_branch", color = "magenta", icon = true },
  { item = "cwd", color = "light_blue", icon = "folder" },
]
```

`left`/`right` caps are drawn in the segment's `bg` color (falling back to its
`color`) over the status-bar background, so they read as the segment's edge.
They render only when the item is shown, and need a Nerd Font / Powerline font.
Named caps: `pl_right` (), `pl_left` (), `pl_right_thin` (),
`pl_left_thin` (), `pl_round_right` (), `pl_round_left` (),
`pl_flame_right`, `pl_flame_left`. Any other value is used as-is, so a raw
codepoint like `""` also works. Example:

```toml
[[statusline.lines]]
segments = [
  { item = "model", color = "white", bg = "#3b4252", left = "pl_round_left", right = "pl_round_right" },
]
```

Available items:

| Item                  | Shows |
| --------------------- | ----- |
| `session_name`        | The session name (hidden when empty). |
| `session_id`          | The first 8 characters of the session id. |
| `cwd`                 | The working directory name (folder only). |
| `cwd_full`            | The full working directory path, with `$HOME` shortened to `~`. |
| `worktree`            | Linked git worktree name (hidden when not in a linked worktree). |
| `git_branch`          | Current git branch (or short commit on detached HEAD). |
| `git_changes`         | Working-tree changes: `+staged ~modified -deleted ?untracked` (non-zero parts only; hidden when clean). |
| `git_status`          | Upstream sync and dirty marker: `↑ahead ↓behind *`, or `✓` when clean and in sync. |
| `model`               | The active model id. |
| `model_short`         | The model id without its provider prefix (e.g. `deepseek-v4-pro`). |
| `provider`            | The active provider name. |
| `tokens_input`        | Cumulative session input tokens (`in:<n>`). |
| `tokens_output`       | Cumulative session output tokens (`out:<n>`). |
| `cache_hit_ratio`     | Cached input as a percentage of provider-normalized prompt tokens (`cache:<n>%`). |
| `calls`               | Deduplicated reported model requests (`calls:<n>`, `calls:≥<n>`, or `calls:?`). |
| `context`             | Combined current context/window/percentage (`ctx <used>/<max> <n>%`); folds to `ctx <n>%`. |
| `context_used`        | Current context size in tokens. |
| `context_max`         | The model's context window. |
| `context_percentage`  | Context used as a percentage of the max. |
| `cost`                | Recorded session cost; `cost:?` when pricing is unknown, or a recorded amount suffixed `+?` when incomplete. Known zero is hidden unless `show_cost_always` is set. |
| `prompt`              | Active prompt (`prompt:<name>`). |
| `mode`                | Current security mode (`mode:<name>`), including `standard`. |
| `sandbox`             | Red `sandbox:off` while shell commands run unsandboxed because the default sandbox backend was unavailable (hidden otherwise, including under an explicit `--no-sandbox`). In the default layout; a custom layout that omits it still gets it appended to the first line while degraded. |
| `loop`                | Active loop label. |
| `goal`                | Active goal: its round and status, in brackets. Hidden when there is no goal or it has finished. |
| `cron`                | Session `/cron` schedules: the armed count and one state, e.g. `⟳ 2 in 4m` (next fire, relative and rounded up to the minute; `in <1m` below a minute), `⟳ 2 parked` (a fire waits for idle), `⟳ 2 waiting` (a scheduled turn holds a permission or question prompt), or `⟳ 2 suspended` (the USD budget was reached). Hidden when nothing is armed. Times are relative only, because the deadlines are monotonic and shift across a host suspend; an idle TUI repaints the item exactly when the shown minute rolls over, with no per-frame timer. `⟳ 2 running` shows while a self-paced fire's turn has not chosen its next wakeup. In the default layout; keeps its value when the row narrows. See [COMMANDS.md](COMMANDS.md#cron). |
| `chain`               | Chain-of-prompts label. |
| `todos`               | Shared todo progress (`todo:<done>/<total>`), counting completed and cancelled items as done. Hidden when empty; a temporarily locked store shows `todo:?`. |
| `queue`               | Actual inputs waiting behind the active main run (`queue:<n>`; hidden at zero). |
| `background_jobs`     | Running background shell jobs (`jobs:<n>`; hidden at zero). |
| `compaction`          | Number of compactions (`cmp:<n>`). |
| `btw`                 | `/btw` side-question token/cost usage. |
| `reasoning`           | Shows `reasoning` when reasoning is enabled (hidden when off). |
| `reasoning_effort`    | Effective main-session effort (`effort:<level>`; hidden when unset). The built-in default layout shows it after the model. |
| `message_count`       | Number of messages in the session. |
| `session_age`         | Time since the session was created (e.g. `5m`, `2h10m`). |
| `session_updated`     | Time since the last message (same format). |
| `clock`               | Current local time (`HH:MM`). |
| `host`                | Machine hostname. |
| `user`                | Current username. |
| `separator`           | Literal text from `text` (default a space). Trimmed around hidden items. |
| `flex_separator`      | Expands to fill the remaining width; several split the space evenly. |

The `git_changes` and `git_status` items run a bounded background `git status`
(only when one of them is used) on an adaptive schedule
(`src/ui/git_poll.rs`): right after events that can change the repository
(tool results, file mutations, turn end, a submitted command, returning from
an editor or lazygit; at most once per second), otherwise every 10 s. Before
spawning Git the refresh compares the mtimes and lengths of `HEAD`, the index,
the current branch ref, the ref directories, `packed-refs` and `FETCH_HEAD`,
and skips the spawn when none changed; a full status still runs at least every
30 s so edits made outside the agent appear. The branch name is read on the
same background task, never on the UI task. The TUI keeps rendering the last
completed result while Git runs, and discards a late result after a workspace
switch. `worktree` and `host` are read once per workspace/process. All other
items are read from the session.

## Status signals

For a signal that needs no socket, the TUI also reports its activity in the
terminal title; see `terminal_title` above. `terminal_notify` (OSC 9 / OSC 777
notifications) and `terminal_prompt_marks` (OSC 133) are opt-in terminal
signals for the same transitions.

Inside Herdr (`HERDR_PANE_ID` or `HC_TERMINAL_ID`), the TUI automatically
reports idle, working, and blocked states over OSC 7501. Blocked reports
distinguish permission requests from questions. Detaching clears the report.
This works even with titles, notifications, and prompt marks disabled.

Requires the `status-signals` feature (included in the default build). Pass
`--status-socket <path>` to have mini-agent emit `start`, `stop`, and
`git-conflict` events over a Unix domain socket at `<path>`, for external
status bars or tooling to watch. This is separate from the in-TUI status bar
above. Each connection carries one newline-terminated event. Delivery is
best-effort: connections and writes are nonblocking, and an unavailable or busy
listener may miss a notification. Status delivery never waits for the listener
to accept or read, including during turn interruption and shutdown.

## Colors

The `colors` object accepts `scheme_type`, background colors, foreground
roles, and an optional semantic `accent`. Each color is an optional named color
or hex string (e.g. `"#1e1e2e"`). Named colors are case-insensitive. Built-in themes include full
foreground palettes and explicit `default-light` / `default-dark` variants in
`/theme`; choosing a theme retains its saved precedence over config colors.

Without a saved theme, foreground defaults follow an explicit `chat_background`,
then a detected terminal background, then the final ANSI background index in
`COLORFGBG` (including 256-color indices), then the dark preset. Configured
foreground roles override those defaults.

On Unix interactive terminals, startup sends one OSC 11 background query before
the input thread starts, unless `COLORFGBG` holds a valid hint: then no query
is written and its final index selects the fallback directly. The query is
written early and its reply collected after the renderer and input editor are
built. The query is followed by a Primary Device Attributes request (`CSI c`,
sent through crossterm's keyboard-enhancement probe), which every terminal
answers after it has answered or ignored OSC 11, so collection waits for that
answer instead of a fixed time: a slow link delays both, a terminal that
ignores OSC 11 answers at once, and a late colour reply cannot arrive as typed
input. Crossterm bounds the wait at about 2 s for a terminal that answers
neither. The reply is decoded with crossterm's existing event decoder and a
128-event limit. Complete bounded RGB replies select
the default palette; unrelated input, bracketed paste, malformed replies and
incomplete replies replay unchanged through the input thread.
Unsupported terminals, noninteractive streams and Windows use the fallback
above. The retained background also applies to later theme resets without
starting a second reader. This cosmetic hint grants no permissions. Terminals
that answer neither query can use `COLORFGBG` or an explicit theme. Changing a theme invalidates feed and
Markdown color caches so existing messages repaint. Monochrome output still
emits no RGB colors.

### `scheme_type`

Controls the terminal color escape sequences emitted. Two values:

- `"full"` (default) — 24-bit true color via RGB escape sequences. Best for
  modern terminals.
- `"ansi"` — 256-color palette via ANSI escape sequences. Maps RGB colors to
  the nearest 256-color match (16 standard + 216 color cube + 24 grayscale).
  Use this for older terminals or multiplexers that don't support true color.

### Background fields

- `chat_background` — background color for the main conversation buffer.
- `input_background` — background color for the text input area.
- `status_background` — background color for the status bar (lowest line).

### Foreground roles

`user`, `agent`, `tool`, `result`, `code`, `reasoning`, `error`, `warning`,
`diff_add`, `diff_del`, `status`, `system`, `permission`, `link`, and `text`
set their respective foreground colors. `text` also colors ordinary input.
Default status items inherit `status`; explicit custom segment colors remain
explicit. Live context/sandbox alerts use `warning`/`error`, including their
compact forms, rather than a bright yellow that disappears on white.

### Accent field

- `accent` — the branded highlight for user-message markers and success
  states; it also supplies the welcome/banner and picker-selection foreground.
  Themes can use it to provide a branded highlight
  without changing error, warning, Markdown-link, or Markdown-heading colors.

Supported named colors: `reset`, `black`, `red`, `green`, `yellow`, `blue`,
`magenta`, `cyan`, `white`, `grey`, `dark_grey`, `dark_red`, `dark_green`,
`dark_yellow`, `dark_blue`, `dark_magenta`, `dark_cyan`.

Example:
```json
{
  "colors": {
    "scheme_type": "full",
    "chat_background": "#1e1e2e",
    "input_background": "#181825",
    "status_background": "#11111b",
    "accent": "#FD5108"
  }
}
```

Permission actions are lowercase strings: `allow`, `ask`, or `deny`. Each tool
rule can be a single action or an object mapping patterns to actions. Supported
permission tool keys are `shell` (`bash` is a compatibility alias), `js/fetch` (`fetch` alias), `read`, `write`, `edit`, `grep`,
`find_files`, `list_dir`, `todo_write` (`write_todo_list` alias), `git/status`, `git/diff`, `git/log`,
`git/show`, `git/stage`, `git/unstage`, `git/commit`, `git/amend`, `git/branch`, `git/switch`, `git/stash`,
`git/tag`, `git/restore`, `git/merge`, `git/cherry_pick`, `git/revert`, `git/reset`, `git/branch_delete`, and `mcp_tool`.
MCP-backed calls use `mcp_tool` as the tool key and
`mcp_tool:{server_name}:{tool_name}` as the matched input. In every `mcp_tool` glob
rule (allow, ask, deny; user and managed) `*` also crosses `/`, because MCP operations
(`resources/read`, `prompts/get`) and server-chosen tool names may contain `/`: a deny of
`mcp_tool:github:*` covers `mcp_tool:github:resources/read` and `mcp_tool:github:ns/tool`.
Server names are limited to 1-64 letters, digits, `.`, `_` and `-` (a server with any
other name, such as `a:b` or `*`, is not connected and a notice names it), and `:` and `%`
in a tool name are percent-encoded in the key (`%3A`, `%25`) so the server and tool
components are never ambiguous. Use `"*"` for the
default action applied when no rule for a tool matches. In `standard` mode an
unmatched `write`, `edit`, or JS `write_file` inside the workspace follows that
default (so `"*": ask` asks before workspace modifications), except that an
unmatched write or edit of Git execution metadata always asks, including nested
repositories: `.git` gitfiles, `config`, `config.worktree`, `commondir`, and entries
under `.git/hooks`, `.git/info`, `.git/modules`, or `.git/worktrees`. These paths
can select code or redirect later Git operations outside the sandbox. A matching
rule still decides; ordinary `.git/index`, object and ref writes keep their prior
policy. Meanwhile unmatched
workspace reads (`read`, `grep`, `find_files`, `list_dir`) stay allowed and
external paths follow `external_directory`. A matching `external_directory`
rule is combined with what the same call would get inside the workspace, and
the stricter one wins: with `"*": ask` an external read under an
`external_directory` allow is allowed (the `"*"` default does not turn it back
into a prompt), while an external write there still asks like a workspace
write. With no matching `external_directory` rule an external path asks (or
follows a stricter `"*": deny`). Use
`external_directory` for absolute-path rules outside the working directory, and
`doom_loop` for repeated identical tool calls (default: `ask`). If `bash` is
omitted, mini-agent installs built-in exact-script allows (for commands such as
`pwd`, `git status`, and `cargo test`) plus pattern-based deny rules. When the
default sandbox backend is unavailable and the session fell back to running
unsandboxed (shown as `sandbox:off` in the status bar), the built-in allows for
commands that run workspace code (`git status`, `cargo check`/`build`/`test`/
`fmt`/`clippy`, `pip list`) are withheld and those commands ask first; only
`pwd` and the deny rules remain. Add an explicit `bash` rule if you want to
allow them anyway.

In `standard` mode a script whose every command is a read-only allowlisted
command (`ls`, `cat`, `head`, `tail` without `-f`, `wc`, `grep`, `rg` without
`--pre`/`-z`, `find` without `-exec`/`-delete`/`-fprint*`, `sed -n 'ADDRp'`, and
`git log|show|diff|status|blame|rev-parse|ls-files`, plus the pure filters `pwd`,
`true`, `sort` (without `-o`/`-T`/`--compress-program`/`--files0-from`), `uniq` (one
operand at most), `cut`, `tr`, `nl`, `basename`, `dirname`, `stat`, `du` and `file`
(without `-C`/`-m`/`-f`)) runs without a prompt when paths stay inside the working
directory. The first operand of `grep`/`rg` is the search pattern and is not treated
as a path unless an option such as `-e`/`-f` could supply it, and `\` in double quotes
is literal unless it precedes `$`, a backtick, `"`, `\` or a newline. The fixed
redirections `2>/dev/null`, `2>&1`, `>/dev/null` and `&>/dev/null` (as whole tokens)
are accepted; `#` and `@` are only special at the start of a word. Any other
redirection, `$`/backtick expansion,
subshells, `tee`, `xargs`, env assignments, `&`, unquoted glob characters
(`*`, `?`, `[`: the shell would expand them to paths the checker never saw; quote
them to keep a literal) and any other command still ask. Recursive `grep -r`,
`rg` and `find` also ask whenever any `read`/`grep` deny rule (or `external_directory`
deny) exists, because the traversal could surface denied files below the named directory.
Git is withheld in the unsandboxed fallback. See `src/permission/readonly_shell.rs`.
The approval prompt names what `(a)` (and `(p)`, when project approvals are on) will
grant, for example `edit on anything under /repo/src/ui/` or `this exact command`.
For a literal two-word shell command such as `cargo test foo`, `(x)` offers
`commands starting with "cargo test"` for this session (restored on resume; deny
rules and mode checks still apply, and scripts with operators or expansions never
match). Escalation prompts offer no reusable grant, and network host prompts offer
only a session grant held by the proxy. Denials tell the model which mode or deny
rule (`<tool> = "<pattern>"`) fired.
On Linux, procfs process secrets are denied by a built-in baseline in every
mode that no rule or session grant can lift (only
`--dangerously-skip-permissions` bypasses permission checks): `/proc/<pid>|self|thread-self/{environ,cmdline,mem}` (and the
`task/<tid>/` spellings) are refused for every file tool, and `grep`/`find_files`
cannot be rooted at `/proc` or a process directory. This keeps env-held tokens
out of the model's reach through the in-process read tools.
An `external_directory` deny is a security baseline: it takes precedence over
matching tool-specific allows and prior session AllowAlways scopes, including
inherited `read` access used by `lsp_diagnostics` and `lsp_navigate`. When several
`external_directory` rules match one path they follow the same
order-independent precedence as tool rules (see Rule precedence): any `deny`
wins, otherwise the most specific pattern, with `ask` beating `allow` on a tie.
So `/tmp/**` allow plus `/**` ask allows `/tmp/x` and asks elsewhere, and a
nested `~/.ssh/**` deny always beats a broader `~/**` allow. On Windows, where
a path is also matched in its verbatim spelling, matching rules combine
fail-closed instead (deny, then ask, then allow). A matching `external_directory`
`ask` prompts in every mode, including `guarded` reads and
`yolo`; yolo only skips the prompt for external paths that match no rule.
A relative path with `..` is resolved lexically first: if it stays inside the
workspace (`a/../b`) it is an ordinary workspace path, and if it leaves the
workspace (`../x`) it is treated exactly like the equivalent absolute path, so
`../x` and `/abs/x` follow the same `external_directory` rules and yolo
semantics for read, write, edit, grep, find_files, list_dir and notebook tools.

Tool argument validation happens before permissions or execution. `read.limit` must
be positive (including an effective configured default); invalid windows return a
JSON example instead of an inverted line range. Shell `timeout_ms` (the older name
`timeout` is still accepted; milliseconds) must be at least 1000 and at most the effective foreground deadline (120000 ms by default, configured
by `shell_timeout_secs`), or 86400000 ms in background mode; larger values are rejected
with a background-job example rather than silently clamped. `todo_write` accepts
only case-sensitive statuses `pending`, `in_progress`, `completed`, `cancelled` and
priorities `high`, `medium`, `low`, both in its schema and runtime validation. A
rejected write leaves the existing todo list unchanged. On the third identical
failed tool call, the real visible error is retained and the loop notice is appended;
a later identical call is still skipped. Directory name padding uses character counts
rather than UTF-8 byte counts (terminal display width for wide/combining glyphs is separate).

`todo_write` replaces the structured task list stored with the current session;
`todo_read` reads that same session-local list and performs no filesystem access.
Open items are retained in compaction context so an agent rebuild or compressed
conversation does not lose the active plan.

The structured Git tool accepts sixteen fixed local operations: `status`, `diff`, `log`, `show`,
`blame`, `stage`, `unstage`, `commit`, `branches`, `branch_create`, `switch`, `stash_push`,
`stash_pop`, `stash_list`, `tag`, and `restore`. Read operations use a
canonical structured revision, path, and count identity for permission matching. `stage` and
`unstage` authorize each literal repository-relative path with their exact verb, while `commit`
uses the bounded commit message as its permission identity. The tool exposes no raw arguments,
shell commands, remotes, or network operations. Git receives literal-pathspec mode so filename
metacharacters cannot expand to other repository paths. Successful commit results include the new
commit ID, and binary diffs report that files differ without embedding binary patch payloads.

Git filter drivers (`filter.<name>.clean`/`.process` in repository config) never run through the
Git tool. `status`, `diff`, `stage`, `unstage`, and `commit` read working-tree content, so when the
repository configures a filter driver they first check every tracked path and refuse with an error
naming the `filter` attribute and driver if any path is bound to it; they also run with every
configured driver emptied. Repositories that use such a filter (for example Git LFS installed with
`--local`) need a plain `git` command, which goes through the Bash permission model, for these
operations. `stage` additionally refuses paths with any `filter` or `working-tree-encoding`
attribute.

Bash uses a fail-closed, opaque full-script permission model. The exact string
passed to `bash -c` is also the permission key. An `allow` entry authorizes Bash
only when the entry is byte-for-byte equal to the complete script; glob and
regex expansion never widens a Bash allow. For example, an allow entry
`echo *` authorizes the literal script `echo *`, but not `echo hello`, pipelines,
redirects, substitutions, command lists, subshells, or background jobs that
start with `echo`. Bash `ask` and `deny` entries remain pattern-based as
best-effort workflow guardrails; shell syntax can reshape equivalent commands,
so these patterns are not a containment boundary. An unmatched Bash script asks in `guarded` and
`standard`; `yolo` remains the explicit allow-all mode subject to deny rules,
except that an unmatched script containing a recognizably destructive command
still asks: `rm` with a recursive or force flag or a glob operand, `dd`, `mkfs`, `shred`,
`wipefs`, `mkswap`, `fdisk`, `find … -delete`, recursive `chmod`/`chown`, and
`git push --force`/`--delete`, `git reset --hard`, `git clean -f`, and
`git branch -D`. Each command separated by a newline, `;`, `&`, or `|` is
checked after leading `sudo`/`env`/`command`/`exec` wrappers. This check
applies whether or not `bash` rules are configured, and a configured rule that
matches the script (for example an exact `"rm -rf target": allow`) decides
instead. Like other Bash patterns it is a best-effort guard rail, not a
containment boundary, and in non-interactive runs the ask is refused. Note
that configuring any `bash` rule replaces only the built-in convenience
allows; the built-in destructive denies (`rm -rf /**`, `dd **of=/dev/**`, and
one `rm` command targeting `/*`, `~/*` or `$HOME/*`) always remain in force and
cannot be replaced by user rules. Other wildcard `rm` (`rm *.tmp`, `rm -r
build/*`) and `dd` that does not write to a device are not denied: they ask in
every mode, including `yolo`.

`planwrite` is read-only except for the narrow built-in plan-file exception:
`write`, `edit`, and `js/write_file` may modify `PLAN*.md` only when the
canonical target is component-contained beneath the startup workspace. A
matching basename outside that workspace, a sibling-prefix path, `..` escape,
or a final/parent symlink escape receives no exception and follows the ordinary
configured permission policy. New plan files require an existing stable parent
directory; publication uses the same no-follow atomic-write checks as ordinary
file tools so a path replacement after authorization fails closed.

Existing-file workspace-relative `edit` and `js/write_file` operations bound to
the captured startup workspace additionally require an atomic compare-and-
replace primitive: the published replacement must displace the same file
identity that was approved. Linux and macOS provide an atomic name exchange for
this check. Windows does not expose an equivalent expected-identity condition
on its rename or replacement APIs, and opportunistic locks can be broken by a
competing rename. These checked workspace replacements therefore fail closed
on Windows without changing the target; create-only `write` and `js/write_file`
operations remain available.

Ordinary Windows atomic replacements retain existing readers of the old file,
including LSP's identity-tracking handles; newly opened readers see the complete
replacement. Handles that deny delete sharing still prevent publication and
follow the bounded sharing-lock retry policy.

Windows shell capability binding crosses the selected AppContainer with a no-op
before the shell tool is published. It uses the same thirty-second enterprise
startup ceiling as the general preflight; failure disables the shell instead of
retrying outside containment.

Foreground shell commands have a mandatory deadline of 120 seconds by default.
`shell_timeout_secs` sets that deadline between 1 and 600 seconds. A tool call's optional
`timeout_ms` value is milliseconds and can only lower that deadline. Brokered JS
`spawn` and other sandbox command classes retain their separate limits. Captured raw
output is limited to 1 MiB of stdout, 1 MiB of stderr, and 1.5 MiB combined;
both pipes are drained concurrently. Timeout, cancellation, or any output cap
kills and reaps the command's process group and returns an explicit non-success
status, with any retained prefix labelled as partial.

Set the shell tool's `background` argument to `true` for builds, test suites,
or servers that must outlive one tool call. The call returns a session-scoped
job id; `job_status` polls its state and rolling output, stops it with
`action = "stop"`, or waits with `action = "wait"` and optional `timeout_ms`
(1–60000, default 10000). Wait returns on completion or expiration; expiration
and dropping a wait do not stop the job. `action = "list"` takes no id and
lists this session's retained job ids, statuses, exit codes, and command summaries
without their output. This registry survives transcript compaction and agent
rebuilds, so lost ids remain discoverable within the same session.
Background commands have a 24-hour maximum, accept a lower
`timeout`, keep 64 KiB of head/tail output per stream, allow eight concurrent
jobs, and retain the newest 32 job records. Cancellation and session shutdown
kill and reap every owned background process tree.

For a completed command, stdout and stderr preserve byte order within their own
streams. They are decoded independently using UTF-8 replacement, then rendered
as all stdout followed by all stderr with a newline separator. Interleaving
between the two OS pipes is intentionally not reconstructed.

There are two config fields for controlling permissions by pattern:

Glob semantics are anchored to the complete input: `*` matches zero or more
characters within one `/`-separated component, `?` matches one character except `/`,
and `**` crosses separators. `**/` also matches zero intervening directories.
Brackets are literal; character classes are not supported. Path tools normalize
Windows separators first. Shell allows remain exact strings; these glob rules apply
to shell asks/denies and other glob-based tools.

- **`permission`** — patterns are treated as globs (e.g. `**/*.rs`, `src/**`).
- **`permission-regex`** — same structure as `permission`, but patterns are
  treated as regular expressions (e.g. `.*\.rs$`, `^src/`). Regex patterns are
  unanchored — use `^` and `$` to match the full input.

Glob rules match the complete input. `*` matches zero or more characters other
than `/`; `**` also crosses `/`; `**/` matches zero or more directory levels;
and `?` matches exactly one character. All other characters—including brackets,
braces, and backslashes—are literal. A leading `~` is expanded. Filesystem glob
rules accept `/` on every platform and normalize Windows input separators;
raw `permission-regex` expressions retain their authored separator semantics.

Permission policy configuration is validated before any provider, model,
tool, UI, loop runner, or ACP server is constructed. Malformed permission
objects and invalid `permission-regex` expressions stop startup with the
configuration field, tool, and pattern path in the error. Invalid expressions
never degrade to a match-all rule.

Both fields can be used together; rules from both are merged. If both define a
default action (`"*"`), the glob default takes precedence.

### Interactive approvals

When a rule resolves to `ask`, the TUI shows the request and these keys:

- `y` allows this one call.
- `a` allows the suggested scope (a path tree for file tools; otherwise the
  exact shell script, commit message, URL, or MCP operation, compared
  literally so `*` or `?` inside it never widens the grant) for
  the rest of this session. It is recorded with the session for `--resume`
  but never written to the config.
- `p` (only with `persist_project_approvals = true`; default off, the key is
  inert otherwise) allows the same scope as `a` and also remembers it for this
  project: the rule is stored in a private per-user file keyed by the canonical
  workspace root (`<state_dir>/project-approvals/<sha256>.json`), never in the
  repository or the trusted project config, so a checkout cannot ship
  pre-approved rules. Saved rules load as session allow entries at the next
  interactive start (at most 256 per project); headless (`-p`, `--loop`) and
  ACP runs never load them, and `deny` rules always win. `/permissions rules`
  lists them and `/permissions forget <n|all>` removes them (from the store
  and from the running session). Project approvals sit in their own checker
  list, so `/resume` into another session keeps them. On a `sandbox_network`
  prompt `p` stores the approved `host:port`; the allowlist proxy allows it
  without asking in later sessions (a managed `allowed_hosts` pin still bounds
  it).
- `r` (shell requests offering a prefix, same opt-in) is `x` plus the
  project-scoped store above; `d` (read/edit/list requests) is `f` plus the
  same store.
- `f` (only for `read`, `edit`, and `list_dir` requests) allows `read`,
  `edit`, and `list_dir` on the request's folder and everything beneath it
  for this session in one approval: the directory itself for `list_dir`,
  otherwise the file's parent. It does not cover `write`, so creating files
  still asks.
- `n` denies this call; `t` denies it and opens a one-line note (at most 500 characters, control characters
  stripped) that is returned to the model as the denial text (`Permission denied by user: <note>`);
  an opted-in `PermissionRequest` hook's deny reason is passed through the same way; `Esc`, `Ctrl+C`, or `Ctrl+D` deny and stop the run.
  `s` stops the run and offers an optional instruction as the next editable
  user draft; it is sent only after a separate Enter.

Session grants never override a `deny` rule (see below). ACP clients keep
their own approval choices.

### Shell rules and read-only scripts

- In shell `deny` and `ask` globs (config, `--deny`, managed) `*` crosses `/`, so
  `curl *` matches `curl https://example.com/x` and `git push *` matches
  `git push origin feature/login`. Shell `allow` rules stay exact-script.
- The built-in convenience allows (`cargo test`, `pwd`, ...) are replaced only by a
  configured allow or ask rule for `shell`; a deny rule alone keeps them. `guarded`
  withholds the ones that write or run workspace code (`cargo fmt/build/test/check/clippy`).
- A script the read-only classifier proves read-only (`ls`, `git log`, `rg foo src`) is
  allowed without a prompt in `standard` and `guarded`, and in `readonly`/`planwrite`
  when the sandbox is enforced (otherwise those modes still deny shell). The classifier
  lexes POSIX syntax only: when the session shell is `cmd.exe` or PowerShell it never
  auto-allows and every unmatched script asks.
- `(x)` prefix grants are cleared when the session is replaced (`/resume`), are not
  offered when the second word is an option (`rm -rf`, `git -C`) or the script is
  destructive, and in `yolo` a script allowed only by a prefix grant still asks when it is
  destructive (`git push --force`). The destructive recognizer also knows the cmd.exe and
  PowerShell forms (`del /s`, `rd /s`, `Remove-Item -Recurse -Force`, `format`, ...).
- Exact-URL `web_fetch`/`web_search`/`fetch` allow and ask rules also match the bare URL
  of a live fetch (the part before ` destinations=[...]`).

### Rule precedence

When several rules for one tool match the same input, the outcome is
deterministic and independent of the order in which the rules are written:

1. Any matching `deny` wins. Deny rules are also evaluated before session
   `AllowAlways` grants and hook one-shot verdicts.
2. Otherwise the most specific matching pattern wins. Specificity is the
   number of literal characters in the pattern: everything except `*`, `**`,
   and `?` for globs, and everything except regex metacharacters for
   `permission-regex` rules. A single action (`read = "allow"`) counts as `**`
   with specificity `0`, so any pattern beats it.
3. On equal specificity `ask` beats `allow`.

In the example above, `src/main.rs` is allowed because `**/*.rs` (four literal
characters) is more specific than `**` (none), while `README.md` falls through
to the `**` ask rule. Path rules are matched against the absolute path, the
path as the tool received it, and the workspace-relative spelling, so a
relative rule such as `secrets/**` also applies when a tool passes the
canonical absolute path. On macOS and Windows, whose default volumes are
case-insensitive, path `deny` rules (tool and `external_directory`) also match
every case variant, so `read .ENV` or `read Secrets/key` cannot bypass a
`.env` or `secrets/**` deny. Bash scripts are checked as a whole and line by line
against deny rules: a deny that matches any line denies the entire script.

Path `deny` rules also cover the walking tools. `grep`, `find_files`, and
`list_dir` check explicit directory roots and their ancestors against the same deny
filters used by a walk, and then check every file and
directory they encounter against the `deny` rules for that tool and for
`read` (plus `external_directory` denies outside the workspace): a denied
file is skipped, so its contents and name never appear in results, and a
denied directory is not descended into. Entries are checked by the same
spellings as `read` would check them (workspace-relative and absolute inside
the workspace, canonical absolute outside it), with the same case folding on
macOS and Windows. With `read = { "config/secrets/**" = "deny" }`, `grep`
over `.` never returns lines from `config/secrets/`, and `find_files` and
`list_dir` never list its files. This per-entry filter evaluates only `deny`
rules; it never asks, and `ask` or `allow` rules on entries beneath an
authorised root do not affect the walk. When `grep`'s `path` names a single
regular file, only that file is searched (through the same workspace binding,
path permission check, 10 MiB size cap, binary detection and output format);
the per-entry filter is applied to the file and its ancestor directories, so a
file that a walk would skip is refused with `Permission denied`. An explicitly
named file is searched even if `.gitignore` would omit it from a walk, and an
`include` glob is matched against its file name. `find_files` and `list_dir`
require a directory and answer a file path with a "is a file, not a directory"
error. The `js` tool's discovery globals
`list_dir`, `glob`, and `grep` apply the same filter, using the `deny` rules
for `js/list_dir`, `js/glob`, or `js/grep` together with those for `read` and
`js/read_file`.

`list_dir` reports incomplete coverage when filesystem errors omit entries or subtrees.
An unreadable child count is shown as `dir(?)`, rather than an exact zero. These notices
do not name omitted entries or reveal paths hidden by permission rules. Workspace-bound
file tools reject special nodes such as named pipes before attempting blocking I/O.

Outside the working directory, a tool `allow` rule only counts when it names
an absolute location (`/opt/data/**`, `~/notes/**`, or a regex starting with
`^/`). Relative or match-anything allows such as `**/*.rs`, `src/**`, or
`read = "allow"` never grant an external path by themselves: the
`external_directory` rules decide instead (asking when none match in
`standard`). In the example above, writing `src/main.rs` is allowed, but writing
another repository's `build.rs` or a file under `~/.cargo/registry` asks via
the `/**` external rule. Tool `ask` and `deny` rules still apply to every
spelling.

In the TUI, a waiting permission prompt keeps draining background output.
`n` denies one request and lets the agent continue. `Esc`, `Ctrl-C`, and
`Ctrl-D` deny and stop the run; pending requests are denied and queued inputs
are discarded before another run can start. `s` stops the same way, then
collects an optional one-line instruction into the next editable user draft.
The instruction is sent only when you review it and press Enter again; it is
not an automatic queued request or a permission grant. Session and folder
approval keys retain their displayed scopes.

As a TOML-friendly alternative to the nested `permission` object, you can use
`permission-allow`, `permission-ask`, and `permission-deny` at the top level.
Each is a map from tool name to a list of glob patterns. All three maps use
the same tool-key aliases as nested `permission`: `bash` → `shell`, `fetch` →
`js/fetch`, and `write_todo_list` → `todo_write`. Alias and canonical entries
combine; a matching deny wins even if an allow uses the other spelling. This
canonicalizes only authored tool keys, leaving patterns and raw MCP identities
unchanged. Saved configuration keeps the authored spelling. These work side by
side with the `permission` field and are especially convenient in TOML configs:

```toml
permission-allow = { read = ["src/**", "tests/**"] }
permission-ask = { bash = ["rm **"] }
permission-deny = { write = ["/etc/**", "/usr/**"] }
```

In YAML:
```yaml
permission-allow:
  read: ["src/**", "tests/**"]
permission-ask:
  bash: ["rm **"]
permission-deny:
  write: ["/etc/**", "/usr/**"]
```

A `permission-regex` example in YAML:

```yaml
permission-regex:
  "*": ask
  read:
    "\\.md$": allow
    "\\.rs$": ask
  bash:
    "^cargo (test|check|build)$": ask
    "^rm ": deny
```

Shell/bash allow entries containing `*`, `?`, or `[` emit one load warning per
authored entry, because these characters are literal in an exact-script allow.
Warnings identify the config field and entry without echoing the script.

The CLI accepts the same tool keys through repeatable invocation-only seeds:

```bash
mini-agent --guarded --allow 'write:tmp/**' --deny 'write:**/*.env' -p 'update the fixture'
mini-agent --allow 'bash:cargo test' --allow-prefix 'shell:git status' -p 'check the change'
```

`--allow TOOL:PATTERN` and `--deny TOOL:PATTERN` split at the first colon; all
remaining characters belong to the pattern. For MCP, the complete raw input
remains `mcp_tool:SERVER:TOOL`, so a seed is
`--allow 'mcp_tool:mcp_tool:MyServer:raw-tool'`; model aliases and hook matcher
labels are not permission identities. `shell`/`bash`, `fetch`/`js/fetch`, and
`todo_write`/`write_todo_list` retain their configured aliases.

Seeds merge into the ordinary checker after the configured policy and its built-in
defaults compile. Denies win over configured allows, CLI allows, and restored
AllowAlways grants in every mode while permission checks are enabled. Allows keep
normal specificity and `permission-modes` behavior: flags do not select a different
mode, and a default `--read-only` run still denies writes. Relative or wildcard
file allows do not replace external-directory approval where the selected mode
requires it; an `external_directory`
deny still wins over an explicit absolute-path allow. Configure that baseline in
`permission.external_directory`, rather than using it as a CLI tool key.
`--dangerously-skip-permissions` retains its existing complete bypass semantics.

CLI seeds apply to headless, interactive, and ACP checker construction for this
process. They never enter saved configuration or session `permission_allowlist`,
and must be supplied again on resume. Unmatched headless Ask decisions still fail
closed. `--tools`/`--no-tools` still control registration independently of grants.
`--print-config` inventories effective allow/ask/deny/prefix entries by tool, count,
byte length, and SHA-256 fingerprint; legacy nested glob/regex policies have
whole-JSON fingerprints. Pattern contents are omitted because scripts
may contain credentials. At most 32 fingerprints per tool are shown. Diagnostics
and Debug also omit rule contents. There are at most 256 CLI seeds per invocation,
with at most 8192 UTF-8 bytes per `TOOL:PATTERN`; empty patterns, unknown tool keys,
and invalid prefixes fail before provider or session initialization.

An explicit argv-prefix scope is available separately:

```toml
permission-allow-prefix = { bash = ["git status", "cargo test"] }
```

`git status` allows `git status --short` and `git status --porcelain=v1`, but
never `git status; rm -rf /`, pipelines, substitutions, or another command.
The entire script must fit the portable subset: ASCII words containing letters,
digits and `_-./:+=` (spaces/tabs separate words); the executable starts with
a letter, underscore, dot or slash. Quotes, backslashes, newlines/control characters,
`$`, backticks, `@`, `%`, commas, globs, comments, redirection, command separators,
assignments before the executable and reserved shell control words are unsupported.
This is deliberately narrower than Bash/sh or PowerShell parsing. Unsupported syntax
falls back to ordinary exact-script/Ask policy. Prefix rules apply only in modes
where configured rules apply, participate in specificity precedence, and cannot
bypass deny rules. Session AllowAlways grants remain exact complete scripts.
Only `bash`/`shell` are accepted in this map; invalid prefixes fail configuration.
Project-local prefix grants require the same explicit trust as other permission
settings; an untrusted project cannot enable them.

Because Bash allows are exact-script only, use the non-regex permission field
for explicit allowed scripts:

```yaml
permission:
  bash:
    "cargo test": allow
    "git status": allow
```

When compiled with MCP support, `/mcp add` and `/mcp remove` update the captured
global configuration or, with `--project`, the captured workspace's `.mcp.json`.
Project JSON requires explicit whole-file, content-bound trust review before
launch; existing trusted project TOML remains supported and takes precedence
over JSON. See [MCP configuration and live operations](MCP_CONFIGURATION.md)
for literal arguments, environment placeholders, trust and connection ownership.

`mcp_servers` accepts local stdio and remote URL-based servers. A local stdio entry launches `command` directly and passes
`args` without shell parsing. `command` may be a bare executable name or an
absolute executable path; mini-agent resolves platform shims such as Windows
`.cmd`/`.exe` launchers to an absolute identity before spawn. Bare names are
searched only through the absolute entries of `PATH`: empty and relative
entries (such as `.` or `::`) are ignored, so an executable planted in the
workspace is never picked up by a bare name. A relative `command` with a
directory component (`./server`, `bin/server`) resolves from the configured
`cwd` and must stay inside it; without an explicit `cwd` it is rejected.

MCP connections are capability-driven. `--no-tools` never connects configured
servers. An exact `--tools` allowlist containing only built-in tool names also
skips MCP; an unrecognized name keeps MCP eligible because it may be a server
tool. This avoids launching workspace services for runs that cannot expose any
of their tools.

The child environment is empty by default. `env` supplies explicit values and
`inherit_env` names individual parent variables that the server is allowed to
receive; an `env` value wins if the same name appears in both. `cwd` selects an
explicit working directory. When omitted, mini-agent captures the connection
workspace and still applies it explicitly rather than inheriting mutable
process-global state.

Configured command servers are human-trusted workspace services. Omitting
`sandbox` is an explicit trusted-code bypass with inherited host filesystem and
network access; it is not reported as sandboxed. Set `sandbox` to a supported
backend name to require the dedicated workspace-service profile. A missing or
unsupported requested backend denies launch. `network` is `inherit` by default;
`network = "deny"` requires a selected backend that can enforce denial and
otherwise also denies launch. Server launch trust, service sandbox/network
authority, and permission to call each exposed MCP tool are independent.

Model-visible tool names use at most 64 ASCII letters, digits, underscores, or
hyphens. Valid unique names stay unchanged; duplicate or incompatible names get
a normalized server prefix and, when needed, a numeric suffix. Operator notices
list the aliases. MCP requests and permission keys retain the original tool name.
Tools whose registered names collide with built-in tools are omitted with a
notice naming the tool and server. Connection and catalog notices appear in the
TUI after agent construction or rebuilding, and on stderr in headless runs.

The server must reserve stdout for MCP protocol messages and write diagnostics
to stderr. Every server must complete the MCP initialization handshake within
10 seconds; for URL servers that budget also covers the TCP/TLS connect and,
with OAuth, restoring (and refreshing) the stored token. Each server's
`tools/list` enumeration is bounded to 30 seconds, 64 pages, and 128 tools per
server (1024 when the server's `defer` is `true` or `auto`, because deferred
schemas load on demand). Each model-facing tool description is limited to 4 KiB
and each input schema to 16 KiB; descriptions are safely truncated, and an
oversized schema is reduced (examples, then descriptions/titles/defaults,
removed) or, if still too large, replaced by a permissive object schema rather
than dropping the tool. Startup notices report each applied bound and name the
tools a tool-count cap omitted.
A server that exceeds the time or page budget is skipped without delaying the
others. Every `tools/call` is bounded by `mcp_tool_timeout_secs`
(default 120) as an idle timeout that matching `notifications/progress` restart, under an absolute ceiling of 30 minutes; on expiry mini-agent cancels the request and returns a tool error
the model can act on instead of stalling the turn. A stdio server's protocol
messages are newline-delimited; one line may be at most 16 MiB, and a server
that writes more without a newline is disconnected and its process tree
killed rather than buffered without bound. URL (streamable-HTTP) servers get
the same 16 MiB bound per protocol message, with or without OAuth: a JSON
response body larger than 16 MiB fails that request, and a single SSE event
larger than 16 MiB ends its stream (a request answered over SSE fails with an
error naming the cap instead of waiting for its timeout). Bodies are read
incrementally, so an oversized response is never buffered whole. The body of a
non-2xx response is read under the same cap and at most 4 KiB of it is
included in the error. Malformed JSON arguments are
rejected rather than silently converted to an argument-less call. Content
blocks are joined with newlines; images and binary resources are shown as
`[image: <mime>, <N> bytes]` / `[resource: <uri>, <mime>, <N> bytes]`
placeholders rather than inlined base64, and host permission notes appear
outside the `[mcp output begins]` fence that marks server text. Text and
embedded resource text from one result share the same model-facing bound as
ordinary tool output: results over `tool_result_spill_chars` characters (default:
`context_window / 10`, clamped to 12,000–50,000, using `context_window` or 128k for
MCP connections) are stored in the private tool-output directory and replaced with
a head (`tool_result_spill_head_chars`, default a sixth of the threshold), an
omission notice with the spill-file path, and a tail
(`tool_result_spill_tail_chars`, default two thirds of the threshold). If private
storage is unavailable, the bounded head/tail view remains available and tells
the model to retry with a narrower request.

When two servers expose a tool with the same name, both are registered under
`<server>__<tool>` (for example `alpha__search` and `beta__search`) and a
startup notice lists the renames. The permission key stays
`mcp_tool:{server_name}:{tool_name}` with the bare tool name.

Resolution, spawn, handshake, malformed-output, and early-exit
failures identify the configured server and include at most 8 KiB of captured
stderr (including invalid UTF-8 replacement) so startup diagnostics stay useful
and bounded. The transport owns a Unix process group or Windows Job Object;
initialization failure, cancellation, reconnect replacement, shutdown, and
handle drop terminate and reap the service tree, including descendants that
close inherited protocol pipes.

Servers can also be added per project via `.mini-agent/config.toml` (see
*Project-local override* above); project servers merge with — and can override
— global ones by name.

```json
{
  "mcp_servers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "."],
      "cwd": ".",
      "env": {},
      "inherit_env": ["PATH", "HOME"],
      "sandbox": "bwrap",
      "network": "deny"
    },
    "remote-search": {
      "url": "https://example.com/mcp",
      "headers": {
        "authorization": "Bearer token"
      }
    }
  }
}
```

URL servers must use HTTP(S), must not embed user information, and must resolve
exclusively to public IP addresses by default. Explicit `allow_local=true` also
permits loopback-only literal addresses or DNS results; mixed public/loopback
sets remain forbidden. Private LAN, link-local, metadata, multicast,
documentation, reserved, wildcard and other non-public destinations remain
rejected before the connection is created. The addresses that passed this
check are pinned for the life of the connection: the HTTP transport (including
every SSE reconnect) and the OAuth client connect only to them and never
resolve the server's host again, so a DNS answer that changes to an internal
address after validation (DNS rebinding) is not followed. Any other host the
OAuth client reaches (an authorization server on another domain, a redirect
target) is held to the same public-address rule on every lookup and hop, and
`/mcp login` validates the server URL the same way. A configured HTTP(S)
proxy resolves names itself, so this pinning does not apply to proxied
public requests. Explicit loopback clients bypass proxies and still refuse MCP
redirects; OAuth may use only the captured local server origin, with other
authorization hosts retaining the public-address rule. The OAuth redirect
listener remains a separate product-owned loopback flow.

### OAuth for URL servers

URL-based servers can authenticate with OAuth 2.0 (authorization code + PKCE).
Add an `oauth` field. Use `true` for defaults (dynamic client registration, no
extra scopes), or an object for explicit settings:

```json
{
  "mcp_servers": {
    "my-oauth-server": {
      "url": "https://example.com/mcp",
      "oauth": true
    },
    "scoped-server": {
      "url": "https://api.example.com/mcp",
      "oauth": {
        "scopes": ["read", "write"],
        "client_id": "pre-registered-client-id",
        "redirect_host": "localhost",
        "redirect_port": 8970
      }
    }
  }
}
```

OAuth fields (all optional):

| Field           | Default                        | Description                                                              |
| --------------- | ------------------------------ | ------------------------------------------------------------------------ |
| `scopes`        | none                           | Scopes to request during authorization.                                  |
| `client_id`     | dynamic registration           | Pre-registered client id. When set, login configures that client directly and sends no registration request, so servers without dynamic registration work; with no secret it is a public client (PKCE). When omitted, the client registers on the fly, and a server that offers no registration fails with a message naming this key. |
| `redirect_host` | `"127.0.0.1"`                  | Exact host spelling registered for the callback; only `"127.0.0.1"` or `"localhost"`. The listener always binds IPv4 loopback. |
| `redirect_port` | `8970`                         | Loopback port for the redirect URI `http://<redirect_host>:<port>/callback`. |

A confidential pre-registered client takes its secret only from the environment
variable `MINI_AGENT_MCP_OAUTH_CLIENT_SECRET_<SERVER>`. The server name is
encoded injectively, so differently spelled names never share a secret: each
lowercase ASCII letter becomes its uppercase form, each digit is kept, and every
other byte of the UTF-8 name (an uppercase letter, `_`, `-`, `.`, any non-ASCII
byte) becomes `_` plus two uppercase hex digits. For example `my-server` reads
`MINI_AGENT_MCP_OAUTH_CLIENT_SECRET_MY_2DSERVER`, `my.server` reads
`..._MY_2ESERVER` and `My_Server` reads `..._4DY_5F_53ERVER`. It is read at
login and when a stored token is restored, sent to the token endpoint
(`client_secret_basic`), and never written to configuration or the credential
file. There is deliberately no config key for it, so a project config cannot
point at another variable. It is ignored without `client_id`.

The first time you connect, run `/mcp login <server>` inside the TUI, or, for
`-p`, CI, ACP-only and SSH use, run `mini-agent --mcp-login <server>` once: it
runs the same PKCE loopback flow without a TUI (prints the authorization URL,
opens a browser only when stdout is a terminal, waits 180 s for the redirect on
the loopback port, so a remote shell must forward `redirect_port`, and exits
non-zero on failure or Ctrl-C). It uses the effective configuration of the
current directory (a project server needs project trust like any other launch)
and stores the token exactly where `/mcp login` does. In the TUI, mini-agent
prints an authorization URL, attempts to open it in the desktop browser, and
also attempts to copy it to your clipboard. Under WSL, Windows' URL protocol
handler is invoked through `rundll32.exe`, opening the configured default Windows
browser, with Windows Explorer as a Windows-only fallback. Linux browser openers
are never tried under WSL, so the
authorization flow cannot fall through to a Linux browser that lacks corporate
certificates. The URL remains one direct argument and is never passed through
`cmd.exe`. Native Unix uses
`xdg-open` and then `open`, while native Windows uses `ShellExecuteW`. If no
opener succeeds, use the printed or copied URL manually. The TUI distinguishes
a confirmed clipboard write from an unacknowledged OSC 52 terminal request.
Approve access and the redirect is caught on the configured loopback port. The
browser wait runs in the background, so the TUI stays responsive. WSL requires
Windows-to-WSL localhost forwarding for the browser callback. If you deny
access, the redirect carrying `error=` for the active
login ends the wait immediately with that error instead of waiting for the
timeout; error redirects for another login are ignored. The token is saved to
`<credentials_dir>/mcp-oauth/<opaque-server-identity>.json`; server display
names never become filenames. `credentials_dir` defaults to
`<local_data_dir>/credentials` (including `%LOCALAPPDATA%\mini-agent\credentials`
on Windows) and can be set explicitly with the absolute `MINI_AGENT_CREDENTIALS_DIR`
override.

The credential directory and every final, temporary, and lock file are private
from creation: `0700`/`0600` on Unix and a protected current-user/SYSTEM DACL
on Windows. Existing owned regular paths are repaired to that policy; symlinks,
reparse points, wrong-type paths, oversized records, and ambiguous legacy names
fail closed. mini-agent imports an unambiguous legacy
`<data_dir>/mcp-oauth/<server>.json` only when the canonical record is absent,
leaves the legacy source in place for recovery, and can safely retry after an
interruption. A private, non-secret migration marker prevents an explicit logout
from re-importing that retained source. Resolve a migration conflict by moving
aside the unrelated legacy candidate, then reconnect or log in again.

Later sessions reuse the stored refresh token and reconnect without a browser.
Use `/mcp logout <server>` to remove only that canonical identity's stored
token. A server with OAuth enabled but no stored token fails to connect until
you log in.

### Recommended MCP servers

When `mcp_servers` is not explicitly set, three recommended MCP servers are
available. Each can be toggled with a boolean config key (all default to the
listed API key environment variable when that variable is set):

| Key                    | Default | Description                                     | Env var              |
| ---------------------- | ------- | ----------------------------------------------- | -------------------- |
| `enable-exa-mcp`       | `true`  | Exa web search (mcp.exa.ai)                     | `EXA_API_KEY`        |
| `enable-context7-mcp`  | `false` | Context7 documentation lookup (mcp.context7.com) | `CONTEXT7_API_KEY`   |
| `enable-grepapp-mcp`   | `false` | Grep.app semantic code search (mcp.grep.app)     | `GREP_APP_API_KEY`   |

Set `enable-exa-mcp = false` to disable the Exa default without touching
`mcp_servers`. Set `"mcp_servers": {}` to disable all MCP auto-configuration.

The built-in Exa server is registered under the id `exa` (it was `Exa Web
Search` until 2026-11-21, a name the server-name check rejects). Permission
rules written for `mcp_tool:Exa Web Search:...` keep matching it, and a
server you defined under that old name is moved to `exa` when loaded.

A server you define yourself under a built-in's name (`exa`,
`Context7`, `Grep.app`) is kept whatever the toggle says: the toggles only add
or omit the built-in registration, and saving the config (including `--setup`)
never removes a user-defined entry.

In `readonly` and `planwrite` modes, approval-free MCP access is limited to
immutable built-in registrations and these exact read-only tool names:
Context7 `get_context` and `search_docs`; and Grep.app `search_code` and
`search_repos`. They are exempt because they only retrieve public
documentation or source-search results. Exa `websearch` and `webfetch` are
deliberately not exempt: they send arbitrary query text to, and fetch arbitrary
URLs through, a third party, so they follow the normal MCP permission rules
like any other network tool. The exemption is
bound to mini-agent's built-in registration identity, not the configured server
name or URL. Custom servers—including servers using the same name or
endpoint—follow normal MCP permission rules, and any unlisted tool on a
built-in server does too.

## ACP (Agent Client Protocol) configuration

When compiled with the `acp` feature, mini-agent can act as an ACP agent server.
The following config keys are available:

| Key           | Type    | Description                                            |
| ------------- | ------- | ------------------------------------------------------ |
| `acp_servers` | object  | Named ACP server configurations (see below)            |
| `acp_host`    | string  | TCP bind host for ACP server (default: loopback when TCP is selected) |
| `acp_port`    | integer | TCP bind port for ACP server (default: 7243)           |

ACP server configs (in `acp_servers`) support two transport types:

```json
{
  "acp_servers": {
    "tcp-server": {
      "type": "tcp",
      "host": "127.0.0.1",
      "port": 7243,
      "api_key": "replace-with-a-long-random-secret"
    }
  }
}
```

When `--acp` is passed without `--acp-host`, mini-agent runs in stdio mode
(the editor spawns it as a subprocess). Supplying `--acp-host`, `--acp-port`,
`acp_host`, or `acp_port` selects TCP. If only a port is supplied, the bind
host defaults to `127.0.0.1`.

**TLS.** Setting both `MINI_AGENT_ACP_TLS_CERT` (PEM certificate chain, leaf
first) and `MINI_AGENT_ACP_TLS_KEY` (PEM PKCS#8 private key) in the agent's
environment serves the TCP listener over TLS 1.2 or newer, using the platform
TLS stack. Setting only one of them, or setting them without a TCP endpoint,
is a startup error. Inside TLS the handshake is channel-bound: the server
sends `MINI-AGENT-ACP-AUTH/2 CHALLENGE <nonce>` and the client answers
`MINI-AGENT-ACP-AUTH/2 RESPONSE <hex>` where `<hex>` is
`HMAC-SHA256(api_key, "MINI-AGENT-ACP-AUTH/2" 0x00 nonce 0x00 hex(SHA-256(server leaf certificate DER)))`
in lowercase hex, computed over the certificate the client actually received.
A man in the middle that terminates TLS with any other certificate therefore
cannot relay a valid response, even to a client that does not verify the
certificate chain; clients should still verify or pin the certificate. The
session that follows is encrypted and integrity-protected. A TLS listener may
bind a non-loopback `acp_host` without any opt-in.

Plaintext and TLS listeners accept connections until one client
authenticates. A failed accept of one incoming connection (the peer reset or
aborted it, the call was interrupted, or the process briefly ran out of file
descriptors or buffers, in which case accepting pauses for 100 ms) is logged
and does not close the listener; only a failure of the listening socket itself
ends it.

Without TLS, a non-loopback `acp_host` is refused at startup unless the
environment sets `MINI_AGENT_ACP_ALLOW_INSECURE_REMOTE=1`, in which case a
prominent warning is printed. The plaintext handshake
(`MINI-AGENT-ACP-AUTH/1`) authenticates the client, but the session that
follows is plaintext and the server is never authenticated to the client, so
an on-path attacker could read or inject into a tool-executing session. Prefer
TLS, or a loopback bind behind an SSH tunnel or another encrypted, mutually
authenticated channel.

Every `session/new` request must provide an existing directory as `cwd`.
mini-agent canonicalizes that directory before creating the session and binds
the session to that directory's filesystem identity. The binding retains an
open directory capability and opens relative context, prompt, read, write,
edit, search, list, and JavaScript paths through it. Each operation first
checks that the canonical pathname still names the captured directory. A
rename, removal, or replacement visible before that check fails closed; a
replacement racing after the check cannot redirect the operation because its
filesystem access is already relative to the retained handle. Relative file
operations walk held directory descriptors and reject symlink or reparse-point
components and targets.

ACP advertises protocol V1, connects MCP services for each tool-enabled prompt,
and runs the same process-wide lifecycle and tool hooks as other frontends.
Permission prompts reuse the corresponding ACP tool-call ID, so clients can
attach the decision to the call they already rendered.

ACP turns select their provider and model exactly like interactive startup:
`--provider`/`--model`/config resolution, then `--quick-model` overriding both.
A custom provider's `model` is only the default when nothing else names a
model. Provider clients honour `--api-key` first for the startup provider only (another provider resolves its own credential), and turns use the configured
`[retry]` policy. The server also initialises the `task` tool's subagent
configuration (`subagent_model`, `subagent_provider`, `task_max_turns`) at
startup, so delegated read-only agents work over ACP.

**Personas and prompt routing.** Each ACP session resolves its main-loop
prompt exactly like interactive startup: `--load-prompt` (an unknown name
refuses `session/new`), else `default_prompt`, else `code`. The prompt's
`%%agent=` directive selects the main-agent persona from `agents/*.md`, its
`%%mode=` directive narrows each turn's permission checker (it can never raise
the operator-configured mode; see Prompt directives), and its
`[prompt_to_model]` entry selects the turn's provider and model in place of the
startup selection. An unmapped prompt runs on the startup selection. The
`task` tool keeps the startup provider/model, as in the TUI.

`session/new` advertises the loaded prompts both as session modes
(`modes.availableModes`, `currentModeId`) and as one equivalent select config
option with id `mode` and category `mode`. Each entry's description names its
routed `provider/model` and permission mode. The extra id `mini-agent:none`
selects no prompt: the session then runs on the startup selection with the
operator-configured mode, as before persona routing. A client switches persona
with `session/set_mode {modeId}` or `session/set_config_option {configId:
"mode", value}`; the server answers the other selector with a
`current_mode_update` or `config_option_update` notification. A switch applies
from the next prompt; a turn already running keeps its persona.

Persona routing never substitutes a provider. A switch whose route names a
quick model that does not exist, a provider that is not configured, or a
provider whose credential cannot be resolved is refused with a JSON-RPC error
and the session keeps its current persona. When the active prompt's route
becomes unusable (for example the default prompt routes to a provider without
its key), every `session/prompt` fails with a bounded JSON-RPC error that names
the prompt, quick model and provider but never a credential value, and no
model is called. A persona that requests a permission mode while permission
checks are disabled (`--dangerously-skip-permissions` with tools enabled) is
refused the same way, because the mode could not be enforced.

`session/new` accepts up to eight entries from the client's `mcpServers` list.
Each stdio entry is connected for every tool-enabled prompt in that session
alongside the configured `mcp_servers`. It uses an absolute `command`, the
session root as its working directory, and the client's `env` plus this
process's `PATH` and `HOME`. The list can come from repository-controlled
editor settings rather than the human-trusted `mcp_servers` configuration.
Client servers run in the
dedicated workspace-service sandbox of the resolved sandbox backend
(`--sandbox-backend`/`sandbox-backend`, else the platform default), exactly as
a configured server with `sandbox` set, but with network access denied. When
that backend is unavailable or cannot enforce network denial, the
`session/new` request is refused rather than launching them unsandboxed. An
operator who trusts the editor's servers and needs network access can
set `MINI_AGENT_ACP_TRUST_CLIENT_MCP=1` in the agent's environment to launch
them like a configured command server without a sandbox and with inherited
network access (a warning is logged). A configured server keeps its name if a
client server uses the same one. The request is refused with an explicit error
when it lists an HTTP or SSE server (not advertised), a relative
command or duplicate name, when MCP is disabled or not compiled in, or when it
arrives over ACP TCP: a network peer must not launch local processes, so TCP
deployments configure MCP on the agent host.

A turn that exhausts `max_agent_turns` answers `session/prompt` with the
`max_turn_requests` stop reason (the explanation arrives as a thought chunk), a turn that
spends `turn_token_budget` or whose final answer the provider cut off at its output limit
(after the automatic continuations) answers `max_tokens`, and a cancelled turn that already
ran tools keeps its prompt, the completed tool calls and results (calls without a result
closed as unknown) and an interruption marker in the session history. A turn that fails
internally (provider or runner error, unusable workspace,
missing credentials) answers `session/prompt` with a JSON-RPC error (`-32603`)
carrying the failure message, rather than a `refusal` stop reason; any tool
work the turn completed is still committed to the session history. With the
opt-in `headless_agent_mentions` key, an unknown `@agent:<name>` in a prompt's
text blocks is refused with `-32602` before the turn starts and resolved
mentions are routed for that request only (see
[SUBAGENTS.md](SUBAGENTS.md#referencing-a-specialist-with-agent)). Tool calls
that fail, are denied, or whose outcome is unknown are reported with tool-call
status `failed` instead of `completed`.

### ACP client file access

By default the `read`, `edit` and `write` tools use the local disk, so unsaved
editor buffers are invisible to the agent and its writes bypass the editor's
undo stack. Setting `acp_client_file_access = true` (default `false`) lets them
use the connected client's `fs/read_text_file` and `fs/write_text_file`
instead. Both conditions must hold, per connection:

1. the operator set `acp_client_file_access = true`. The key is
   security-sensitive: in `.mini-agent/config.toml` it applies only after
   project-config trust, and an untrusted or headless checkout leaves it off;
2. the client advertised `fs.readTextFile` and/or `fs.writeTextFile` in
   `initialize` (the VS Code extension does so when `mini-agent.clientFileAccess`
   is on). Without the opt-in the advertisement is ignored.

When open, the seam only changes where the text of an already-authorised file
comes from and goes to. Every workspace, symlink and permission check still
runs first on the on-disk path, and only workspace-relative targets are routed:
absolute paths, paths outside the workspace, notebooks, images, PDFs, UTF-16
and non-UTF-8 files stay on disk. `read` serves the editor text; `edit` and
`write` (overwrite) compute against that text and publish it as a *conditional*
write: the `fs/write_text_file` request carries `_meta.miniAgent.expectedSha256`
(SHA-256 of the text the change was computed from) and the editor compares it
with the live buffer in the same step that applies the replacement, refusing
with no change on a mismatch. The write side is therefore open only for clients
that advertise `_meta.miniAgent.conditionalWriteTextFile` next to
`fs.writeTextFile` (the VS Code extension does); for any other client the tools
use the on-disk path and an unconditional editor write is never sent. Residual
gap: the VS Code binding checks the buffer immediately before handing the edit
to the editor and does not save if the document advanced by more than the edit,
but the replacement itself is applied by the editor afterwards. Creating a new
file still goes through the normal on-disk path. Each transfer is capped at
2 MiB. A read the client refuses, fails or answers late (30 s) falls back to the
disk file; a refused or unconfirmed write is reported as not applied. Shell
commands and terminals are not delegated.

Each ACP session owns one canonical `Session` history. Accepted user content,
correlated structured tool call/results, observed usage and terminal assistant
content are retained together, including accepted progress before cancellation.
The next prompt receives that committed history before its current user message.
Live history is compacted on the same triggers as the TUI: with
`compact_enabled = true`, when the estimated context exceeds the routed model's
`context_window` minus `reserve_tokens` (keeping `keep_recent_tokens` of recent
turns); independently, a memory guard of `acp_history_max_bytes` serialized
bytes (default max(2 MiB, 4 bytes per context-window token), minimum 64 KiB)
always applies. There is no turn-count trigger unless `acp_history_max_turns`
is set (previously a fixed 128). Native (provider-owned) history is never
auto-compacted on token pressure, as in the TUI.
Before an over-bound history is reused, the ordinary provider-backed rolling
summarizer replaces the oldest complete intervals with a bounded recap and
records actual compaction metadata. Failure or zero progress uses an explicitly
labelled emergency recap; original durable rows remain archived. The process
retains at most `acp_max_sessions` (default 64) ACP sessions, counting pending
loads and retiring owners, and each session accepts at most
`acp_max_client_mcp_servers` (default 8) client-supplied MCP servers. A prompt
is limited to 2 MiB of rendered text (it must fit the 12 MiB frame, which also holds 6 MiB of encoded images).
Creating a session beyond the cap is rejected rather than silently invalidating a live session. Each
session accepts one active prompt; a concurrent prompt for the same session is
rejected instead of queued. Protocol dispatch and work in other sessions remain
independent. Unless `--no-session` is set, checkpoints save through the shared
private storage after model, effect, accounting and MCP retirement. Writer or
save failure is visible; accepted progress remains in memory. No claim is made
that an unwritable older disk checkpoint was updated by a failed save.

`session/list` exposes bounded private metadata; `session/load` imports an exact
saved ID in its matching captured workspace and replays literal history as ACP
updates. Stored paths do not select a filesystem root. Import never restores
permission choices, read proofs, hidden redo, instruction receipts or a question
waiter. The VS Code command **Mini Agent: Resume Saved Session** selects from this
workspace catalogue, closes the old conversation, and uses public ACP load/prompt
requests with exact session-ID update routing. An active prompt blocks switching.
**Mini Agent: Select Persona** lists the `mode` session config option that new and loaded
sessions advertise and sends `session/set_config_option`; the persona and its
`[prompt_to_model]` route apply from the next prompt, and an active prompt blocks the switch.
Sessions also advertise a `model` option (category `model`: `default` plus every `[quick_models]`
alias, which carries its provider) and an `effort` option (category `thought_level`: `default`,
`low`, `medium`, `high`, `xhigh`, `max`); **Mini Agent: Select Model** and **Select Reasoning
Effort** set them, as do `/model` and `/effort`. A selection lasts for the ACP session only (it
is never written to config), overrides the persona's route, applies from the next prompt, and is
refused while a prompt is active, for an unknown alias, for a provider whose credential does not
resolve, for an effort the routed model rejects, and for provider-native history. After each
prompt the agent sends `usage_update` (tokens in context, the routed model's window, cumulative
USD cost) and `session_info_update` when the session title changes; with `session_title_model`
set, a model-written title is generated once after the first completed turn (never for native
history).

Available commands are `/compact`, `/undo`, `/rename`, `/cost`, `/model [alias|default]`,
`/effort [low|medium|high|xhigh|max|default]` and, with the goal feature, `/goal`. Only one original Text block can select a local command; resources,
images and model output remain data. Undo removes conversation context, not files
or billed usage. Native signed-history compatibility changes remain visibly
refused until an explicit supported recovery boundary is available.

With `multimodal`, ordered inline PNG/JPEG/GIF/WebP images reach the provider and
persist in the canonical User row. URI metadata is never fetched. Limits are
128 blocks, 8 images, 2 MiB per decoded image, 4 MiB of decoded images, 1 MiB of
text, and 6 MiB of actual encoded payload; each cap applies independently. Shared
session storage is limited to 32 MiB and 100,000 messages. Feature-off builds
refuse image input and saved image history before dispatch, retaining stored
data. The SDK's transport and provider error handling remain authoritative for
unknown model capabilities; no model-name capability inference is used.

The fixed session-storage ceiling is not a configuration setting. A size-only
save failure may discard optional rewind undo and retry once; conversation
history is never truncated. Saves still over the limit retain the last good
file and suggest `/compact`, without repeating the warning every turn. A
successful save crossing 75% of the limit also suggests compaction. See the
[session storage recovery policy](../specs/session-storage-recovery.md).

ACP clients receive per-session permission modes when ordinary tools and
permission checks are enabled. `session/set_mode` changes that session only
while it is idle; an active generation, an unknown mode, or disabled checks
refuses the change. It retains the existing sandbox and tool eligibility.
`AllowAlways` and `RejectAlways` choices last for this running session, with
bounded scopes and exact literal denials; they are not saved or imported.

The session's actual todo store produces ACP `Plan` updates after tool results
and final runner settlement, including cancellation. Rejected writes retain
the prior plan; clearing it publishes an empty plan. Cancelled tasks retain
`mini-agent-status: cancelled` metadata because ACP v1 has no cancelled status.
See [the runtime policy contract](../specs/acp-session-runtime-policy.md).

ACP `session/cancel` stops the active turn for that session and
returns `cancelled` from its original `session/prompt` request. Cancellation is
generation-tagged: duplicate notifications are idempotent, a notification after
completion cannot abort a later prompt, and a runner attached after an early
cancellation is aborted immediately. Cancellation retains already accepted
canonical progress and usage after owned retirement; an unstarted turn adds no
invented history. Dropping the original prompt request has the same effect.
Concurrent prompts for one session are rejected while its turn is active, so an
untagged duplicate cancellation cannot be redirected to queued work. Other
sessions remain independent and continue normally.

Context files (global and workspace `AGENTS.md`, `CLAUDE.md`, and `ARCHITECTURE.md`)
share a budget relative to the startup model's context window: as many bytes as the
window has tokens (about a quarter of the window at four bytes per token), within
16 KiB–512 KiB, so a 128k window admits 128,000 bytes. `context_files_max_bytes`
sets it explicitly (same bounds). A file that does not fit in what remains is
truncated with a visible notice (`[context file truncated: ...]`) rather than loaded
whole, and files after the budget is spent are skipped.

Framing by trust: project instruction files (workspace and repository-ancestor
`AGENTS.md`, `CLAUDE.md`, `.claude/` rules) are presented as the repository's standing
instructions only when the user has trusted the workspace's project config (`mini-agent trust`,
or `--trust-project-config` for one run). There is no separate trusted-workspace-root list: trust
is the project config binding, so a repository with no `.mini-agent/config.toml` is untrusted. For
an untrusted workspace the same text is still loaded but framed as quoted, reference-only data that
cannot override system or user instructions. The user's own global `AGENTS.md` stays authoritative
either way. To make a repository's instruction files authoritative, run `mini-agent trust` in it
(add a minimal `.mini-agent/config.toml` first if it has none).

Claude Code's modular project layout is read too. The root also loads `.claude/CLAUDE.md`
(after `CLAUDE.md`) and every `.md` file under `.claude/rules/` (recursively, at most 64
files, 4 levels and 1024 scanned directory entries, visited in sorted name order so the
survivors never depend on directory order) through the same budget, trust and data framing as
`CLAUDE.md`, framed with their relative path. A rule without a `paths:` key is unconditional and
loads at session start. Nothing is dropped silently: every skipped file, directory, link or
ignored glob (and the limit it hit) is logged as a warning and listed in a
`# Rule discovery notices` block of the loaded instruction context (visible in `/context`). A rule
whose `paths:` scope cannot be honoured (frontmatter over 4096 bytes, YAML that does not parse,
`paths:` of the wrong type, or no usable glob) is skipped with a notice instead of becoming an
always-on rule; at most 32 globs of 512 bytes are honoured per rule, extras are reported. With
`user_instruction_files = true` the same walk, caps and delivery apply to `~/.claude/rules/**/*.md`
(framed `user ~/.claude/rules/...`, not project config). Context-file order is: mini-agent global
`AGENTS.md`, the opt-in user files, the workspace `AGENTS.md`, `CLAUDE.md`, `.claude/CLAUDE.md`, then
user rules, then the project's rules, so a large personal rule set can never use up the budget the
project's own instruction files need. A rule that is skipped because the budget is spent is listed
in the notices (`rule X skipped: context files exceed N bytes`). The entry cap is applied after the
names of a directory are sorted (up to sixteen times the cap are read per directory), so the
survivors are always the first names in sorted order. Symlinked rule files and directories, and a
symlinked rules directory itself (`.claude/rules` or `~/.claude/rules`), are followed when their
canonical target is inside the workspace (not `.git`) or inside `~/.claude/rules`, opened through the
real location. With `rule_external_symlinks = true` (default off, trust-gated for project config) a
target anywhere inside the home directory (never `.git`, `.md` files and directories only) is
followed too, framed `external ...`. Any other target is skipped with a notice. A rule whose YAML
frontmatter has a `paths:` list (or a comma-separated string) of globs, for example
`paths: ["src/api/**/*.ts"]`, is instead delivered the first time `read`, `edit`, `write` or
`notebook_edit` touches a workspace-relative path matching one of the globs (`*` does not cross
`/`, `**` does, `{a,b}` alternatives work), once per run, like a nested `CLAUDE.md`: it requires a
trusted project config and existing read authority, and `/context` lists it after delivery. The
frontmatter is stripped, and keys other than `paths` are ignored. Load order of instruction
sources: mini-agent global `AGENTS.md`, then with `user_instruction_files = true`
`~/.claude/CLAUDE.md` and `~/.codex/AGENTS.md`, then the workspace `AGENTS.md`, `CLAUDE.md`,
`ARCHITECTURE.md`, `.claude/CLAUDE.md`, the unconditional `.claude/rules` files and
`CLAUDE.local.md`; path-scoped rules and nested directory files arrive on first touch.

Root `CLAUDE.local.md` and authored `@path` or `@{path with spaces}` includes are
captured at agent construction. Native `read`, `edit`, `write` and `notebook_edit`
also load `AGENTS.md`, `CLAUDE.md` and `CLAUDE.local.md` from directories under
the captured workspace on first touch. `/context` lists captured source metadata;
it never displays instruction bodies or rereads their files. Native readonly
BTW and Task agents follow the same policy. `--no-context-files` disables this
loading in all those agents.

Project local, nested and included sources require the existing project-config
trust and current read Allow authority. Approval uses the existing exact config
path/content fingerprint and covers subsequently captured instruction bytes;
unchecked Ask/Deny fails with a bounded error instead of requesting an implicit
grant. Author includes remain inside their original global or workspace root,
reject symlinks and multiple hard links, and use at most four include levels,
32 files per traversal and 16 KiB per UTF-8 source. A source over its per-source
or remaining bound is loaded truncated with an `[instruction source truncated: ...]`
notice (sized so its JSON-escaped receipt still fits the delivery cap) instead of
being rejected; invalid UTF-8 is still rejected. New sources share at most
128 KiB and the remainder of the old 512 KiB context budget after JSON escaping;
earlier root content retains priority. Physical file aliases and include cycles
are deduplicated while preserving the first authored scope/order.

#### Nested instruction limits

These bounds never fail the triggering `read`, `edit`, `write` or `notebook_edit`
call and never end the run; exceeding one degrades visibly:

| Limit | Value | Behaviour when exceeded |
|-------|-------|-------------------------|
| Bytes per source | 16 KiB | Source truncated at a UTF-8 boundary with an `[mini-agent: instruction source truncated …]` marker; read the file directly for the rest. |
| Directories with instruction files | 64 | Further directories' sources are skipped; the read result names them in a "sources not shown" notice. |
| Retained sources / bytes | 64 / 128 KiB (and the remainder of the 512 KiB context budget) | Same as above: skipped directory named in a notice. |
| Directories without instruction files | 4,096 cached | Past the cap they are re-probed on each touch (no failure). |
| Path depth considered | 64 components | Deeper targets fail the instruction lookup with a bounded error. |
| One notice result | 32 KiB | Sources that do not fit are deferred and named; they are offered again once the delivered ones are reviewed. A deferred or skipped source never blocks a mutation. |
| Delivery receipts per run | 128 | The oldest receipt is evicted; its sources become eligible for re-delivery. |

Invalid UTF-8, linked (symlink/hard-link) sources, include escapes and the
four-level / 32-node include limits still fail closed with a bounded error.

A first mutation can return "Mutation not executed" with a private instruction
notice. It changes no file and grants no permission: only a subsequent accepted
request containing that exact native notice enables instruction-reviewed retry.
Cancellation, pruned history and another runner's copied result do not count as
review. Each source's captured bytes stay stable until agent rebuild, while
current root identity, project trust and read authority are checked again before
disclosure or mutation. Transcript-overriding parameters are refused when they
would invalidate this delivery; unrelated parameters retain their normal policy.

ACP context includes managed global files and context files in the captured
workspace root. It intentionally does not load `AGENTS.md`, `CLAUDE.md`, or
`ARCHITECTURE.md` from ambient parent directories, because those parents are
outside the session capability and can be reparented independently.

On Unix, Bash/JavaScript children enter the retained directory with `fchdir`,
and contained wrappers receive a fixed inherited descriptor instead of
re-resolving the host pathname. LSP services likewise use a descriptor-backed
root URI and stable, no-follow file reads. On Windows, the session holds a
directory handle that deliberately excludes delete sharing, pinning the root
name for the binding lifetime. A requested `zerobox` sandbox for an ACP
workspace fails closed on Unix because that backend cannot consume the
directory-handle authority.

Permission containment, LSP services, and delegated read-only agents use the
same binding. Concurrent ACP sessions may therefore use different roots
without changing or inheriting the server process working directory.
Hooks follow the same rule: each ACP turn binds hook dispatch (prompt submit,
tool hooks, `Stop`, and subagent hooks, including nested agent work) to its
own session workspace, so `$MINI_AGENT_PROJECT_DIR`, the hook's working
directory, and content-binding checks name that session's root even while
sessions in other workspaces run concurrently. The process-wide hook root is
only a fallback for dispatch outside a workspace-bound turn: it names the
single active workspace, and while turns in several workspaces are active it
is disabled, so such a dispatch is refused (fail-closed; a blocked
`PreToolUse`) instead of running against another session's repository.
Missing
paths and non-directories are rejected before an agent is built. LSP file
requests are strictly contained; other absolute, `..`, symlink, and reparse-point
escapes are rejected.

### ACP `/cron`

ACP sessions accept the interval form of `/cron` (`/cron <interval> <prompt>`,
`/cron list`, `/cron stop <id>|all`); self-paced schedules, `/cron run`,
`/cron resume` and slash or `!` payloads are refused. Schedules are per
session, never saved, and fire only while that session is idle, as a turn
with request kind `scheduled`. An armed schedule holds an idle lease, so
`--idle-exit` waits until the last schedule is stopped or its session is
closed. See [COMMANDS.md](COMMANDS.md#cron).

### ACP TCP peer authentication

TCP mode always fails closed unless an authentication key is available. The
key is resolved in this order:

1. The `MINI_AGENT_ACP_API_KEY` environment variable.
2. The `api_key` from a TCP entry in `acp_servers` whose `host` and
   `port` exactly match the resolved listener endpoint.

The resolved key must contain at least 32 bytes; shorter values fail startup.

Environment configuration is recommended so the secret is not stored in the
configuration file. Restart the server after rotating the key. Stdio mode does
not use this authentication handshake.

Authentication happens before ACP framing, initialization, or session
allocation. For each connection the server sends:

```text
MINI-AGENT-ACP-AUTH/1 CHALLENGE <32-lowercase-hex-nonce>\n
```

The client responds with:

```text
MINI-AGENT-ACP-AUTH/1 RESPONSE <hmac-sha256-hex>\n
```

`hmac-sha256-hex` is lowercase HMAC-SHA-256 using `api_key` as the key and
the following byte sequence as the message:

```text
"MINI-AGENT-ACP-AUTH/1" || 0x00 || nonce
```

Each connection receives a fresh nonce, so a captured response cannot be
replayed. The comparison is timing-safe; authentication has a five-second
total deadline, responses are limited to 128 bytes, and at most 16 peers may
authenticate concurrently. Missing, malformed, oversized, timed-out, invalid,
and replayed responses are disconnected without entering the ACP parser.
Authentication errors and configuration debug output never include the key.

The TCP transport does not encrypt ACP traffic or authenticate the server.
Keep the loopback default where possible. For remote access, use a high-entropy
key and place the connection inside a trusted TLS, VPN, or SSH tunnel.

`mini-agent --acp-authentication-check` runs a headless loopback check that
mechanically verifies valid, missing, and replayed credential behavior.

## TOML configuration

Within each search directory, mini-agent picks the first existing file in
this priority order: `config.toml`, `config.yaml`, `config.yml`, then
`config.json`. `config.json` is kept for backwards compatibility — since YAML
is a superset of JSON, legacy JSON configs parse transparently through the
YAML reader. If none exists, a default `config.toml` is created automatically.

TOML is especially well suited for mini-agent's permission rules and structured
settings. Hyphenated keys such as `permission-regex`, `permission-allow`,
`permission-ask`, and `permission-deny` are idiomatic in TOML and avoid deeply
nested tables:

```toml
permission-allow = { read = ["src/**", "tests/**"] }
permission-ask = { bash = ["rm **"] }
permission-deny = { write = ["/etc/**", "/usr/**"] }
```

For more complex configurations, explicit TOML tables provide clear structure:

```toml
[permission]
"*" = "ask"

[permission.bash]
"cargo test" = "allow"
"rm **" = "deny"

[permission.write]
"**/*.rs" = "allow"
"**" = "ask"
```

### Key naming and unknown keys

Each top-level key has one canonical spelling, shown in the tables above; the
same spelling applies in TOML, YAML and JSON. Most keys are snake_case
(`default_permission_mode`, `accept_all`, `max_tokens`); the permission,
sandbox, JS, built-in MCP toggle, worktree and auto-update keys are kebab-case
(`permission-allow`, `permission-ask`, `permission-deny`, `permission-regex`,
`permission-modes`, `sandbox-backend`, `sandbox-profile`, `sandbox-toolchain-roots`, `sandbox-read-roots`, `sandbox-write-roots`, `windows-appcontainer-read-roots`,
`windows-appcontainer-write-roots`, `js-fetch-origins` and the other `js-*`
keys, `enable-exa-mcp`, `enable-context7-mcp`, `enable-grepapp-mcp`,
`wt-auto-merge`, `wt-base-dir`, `auto-update-prompts`, `auto-update-themes`).

Every kebab-case key also accepts its snake_case spelling
(`permission_deny`, `sandbox_backend`, `permission_modes`,
`js_fetch_origins`, ...), and `default_permission_mode` and
`allow_all_mcp_calls` also accept `default-permission-mode` and
`allow-all-mcp-calls`. An alternative spelling configures exactly what the
canonical one does, including its project-config trust classification; saving
the config rewrites it to the canonical spelling. Setting both spellings of one
key in the same file is an error rather than letting either silently win.

A top-level key that no build of mini-agent knows is ignored with a startup
warning that names the file, the key and the nearest known key, for example
``unknown config key `sandbx` is ignored (did you mean `sandbox`?)``.
`--print-config` repeats these warnings (and the other load warnings, such as
clamped `[retry]` values) in a `Warnings:` section. A key that belongs to a
Cargo feature this build was compiled without (for example `mcp_servers` in a
build without `mcp`) is kept in the file unused and does not warn. Keys nested
inside tables are checked only for the typed tables `retry`, `goal`, `lsp` (and its
`servers.*`), `colors`, `chain`, `statusline` (lines and segments), `embedding`,
`advisor`, `quick_models.*` and `custom_providers.*`; the field lists come from the
structs themselves.

A config that fails to parse reports the line and column of the error. The
message never includes a source excerpt, and quoted values the parser echoes
are replaced by `…`, since the file can hold credentials.

Quoted keys (`"*"`, `"**"`) are required when the key contains special
characters like `*` or `/`.

## Edit System Modes

mini-agent supports two edit systems, selectable via `edit_system` config key,
`--edit-system` CLI flag, or `/editsys` slash command:

### `similarity` (default)

The classic aider-style SEARCH/REPLACE format. The LLM copies exact text from
read output into `<<<<<<< SEARCH` blocks and provides replacements in
`>>>>>>> REPLACE` blocks. Exact matches and whitespace-only normalized matches
apply automatically. When neither matches, the tool reports a closest-match
preview and asks for an exact SEARCH block without changing the file. A call can
explicitly pass `fuzzy: true` to apply one unique approximate match at 85% or
higher similarity; ambiguous or lower-confidence matches still fail.

`replace_all: true` replaces every exact non-overlapping occurrence plus disjoint
whitespace-normalized variants, including tabs, trailing whitespace and collapsed
blank lines. Exact occurrences take priority where source ranges overlap;
overlapping normalized ranges fail atomically. `replace_all` and `fuzzy: true`
cannot be combined. Both options apply only to SEARCH/REPLACE blocks. A SEARCH
section containing only whitespace is rejected rather than being interpreted as
an insertion point.

```
edit_system = "similarity"
```

### `hashedit`

Tag-based edits using CRC-32 line hashes and file-level CAS (check-and-set)
tokens. The read tool annotates each line with an 8-char hex CRC-32 tag (e.g.
`"  10|f1e2d3c4 int count = 10;"`) and a file-level CRC header. The edit tool
receives tagged lines from the read output and provides only the replacement
text — no old-text reproduction needed.

Key advantages:
- **Token-efficient**: No old-text reproduction (significant savings for
  deletions and large edits)
- **CAS-guarded**: File-level CRC prevents applying edits to stale content
- **Reliable**: Per-line tag validation catches content mismatches

```
edit_system = "hashedit"
```

Switching between modes is immediate and does not require agent restart.
The `/editsys` `similarity` and `/editsys` `hashedit` slash commands
provide the same functionality at runtime.

## Prompt directives

Custom prompt `.md` files may start with a contiguous directive header. The
recognized lines are `%%mode=<mode>`, `%%agent=<name>`, and `%%next=code` (built-in prompts
may also use `%%grant=`, see Built-in scoped grants); they may appear in
any order and are stripped before the prompt reaches the model. The first
selects the security mode and the second composes the prompt with a main-agent
persona when the prompt is activated (via `/prompt <name>`, `.name`, or as the
`default_prompt`). `%%agent=default` clears an active persona.

Every leading `%%` directive line is stripped, including empty values,
unknown keys, and malformed lines. These produce warnings in the load log and
when activated with `/prompt`. For duplicate keys, the first nonempty value
wins and later values produce a warning. An empty value does not reserve the
key. The directive header ends at the first ordinary line; `%%` lines later
in the prompt body are kept as prompt content.

Valid modes: `standard`, `restrictive`, `readonly`, `planwrite`, `guarded`, `yolo`.

A directive can only narrow the mode. The user's own selection (a CLI flag,
`default_permission_mode`, `/mode`, or Shift+Tab) is the ceiling: a prompt asking for a
more permissive mode (for example `%%mode=yolo` while running `--guarded`) is
ignored and the current mode is kept. Ranking from least to most permissive:
`readonly`, `planwrite`, `restrictive`, `guarded`, `standard`, `yolo`.

Prompts are loaded from three sources and the source decides whether directives
are honored at all. Embedded prompts and the user's own prompts
directory are trusted like the global config. Prompts from the project's
`.mini-agent/prompts/` are repository content: their `%%mode=`, `%%agent=`, and `%%next=`
directives are dropped (with a warning) unless the project's
`.mini-agent/config.toml` has
been explicitly trusted through the project-config trust store described
under Trust model; `%%mode=last_user_mode` is always kept because it can
only restore the user's selection.

Use `%%mode=last_user_mode` to keep (or restore) the mode the user last
set explicitly via `/mode`, Shift+Tab, or startup config — useful when a prompt wants
to avoid overriding the user's chosen mode. The built-in `autoconfig`
prompt uses it, so a `yolo` or `guarded` session keeps its mode while
configuring and a `readonly` session stays read-only.

`%%next=code` opts a `%%mode=planwrite` prompt into interactive plan approval.
Only `code` is accepted. A successful, nonempty planning turn offers Y/N/E;
editing previews again and still requires Y. Approval restores the operator's
permission ceiling, activates the code prompt through its usual model mapping,
and submits the literal approved plan as an ordinary user turn. It grants no
tool permissions. Read-only and explicit denies remain effective. Failed,
interrupted, oversized, or stale plans cannot start execution. Plans are capped
at 64 KiB and their relevant history revision at 1 MiB; they are never silently
truncated for approval. The approved plan is the final assistant message of the
planning turn, so the built-in plan prompt tells the model to send the full plan there
even when it also saves a `PLAN-<topic>.md` file, to ask clarifying questions once via
`ask_user_question`, and not to attempt the (denied) shell. The built-in plan prompt includes this header. If an
older copy exists in your prompts directory, add the header or regenerate the
built-in prompts to enable this flow. `[chain].plan-to-code = false` disables it.

### Prompt path variables

Embedded prompts and prompts in the user prompts directory may reference
paths that mini-agent resolved for the current process. The placeholders
are replaced when prompts are loaded:

| Placeholder | Value |
| --- | --- |
| `{{config_file}}` | The global config file in use (first existing of `config.toml`, `config.yaml`, `config.yml`, `config.json` in the config root, else `config.toml`) |
| `{{config_dir}}` | The global config root |
| `{{project_config_file}}` | `<workspace>/.mini-agent/config.toml` for the bound workspace |
| `{{docs_dir}}` | The installed documentation root (`<data-dir>/docs`) |
| `{{agent_docs_dir}}` | The installed copy of these guides (`<data-dir>/docs/agent`) |
| `{{prompts_dir}}` | The user prompts directory |

Unknown `{{...}}` text is left as written. Project prompts
(`.mini-agent/prompts/`) are never rendered.

### Built-in scoped grants

Prompts shipped in the binary may also carry
`%%grant=config_dir:<tools>`, where `<tools>` is a comma-separated subset of
`read`, `edit`, and `list_dir`. The built-in `autoconfig` prompt uses
`%%grant=config_dir:read,edit,list_dir`. The directive grants nothing by
itself: on the workflow's first request that needs one of those tools inside
the resolved global config directory, the TUI asks once whether to allow them
there for this session. Declining falls back to ordinary per-call approval
for the rest of the workflow; switching prompts withdraws an unanswered
offer. Deny rules still apply, and headless or ACP sessions never see the
offer.

`%%grant=` is honoured only for embedded prompts, including an unmodified
copy of one in the user prompts directory. It is removed with a warning from
edited user prompts and from project prompts, trusted or not. Any other scope
or tool (for example `write` or `shell`) rejects the whole directive.

Example `ask.md`:

```markdown
%%mode=readonly

## Read-Only Mode

You are in read-only mode. Only read files and explore.
```

Example `code.md` that defers to the user's mode:

```markdown
%%mode=last_user_mode

## Coding Mode

Write well-tested code. Follow project conventions.
```

Example mode paired with a main persona:

```markdown
%%agent=rust-security-review
%%mode=readonly

Review the requested Rust change for exploitable security defects.
```

The mode change is applied when the prompt is activated and persists
until changed again by `/mode`, Shift+Tab, another prompt directive, or a restart.
The `mode` status-bar item shows `mode:<name>`, including `standard`.
Shift+Tab also flashes the selected mode in the status bar, even when a custom
layout omits the `mode` item. It never answers an already displayed approval.

Use `/agent` to list the personas resolved for the current workspace,
`/agent <name>` to apply one to the main loop, and `/agent default` to clear it.
An agent definition may declare `mode: <prompt-name>` in YAML frontmatter; an
explicit `/agent` selection activates that prompt and remains authoritative if
the prompt itself contains a different `%%agent=` directive.

For `task` subagents, the same frontmatter may declare a bounded `description`,
a `tools` subset of the read-only child tools, a raw model ID or `quick_models`
alias in `model`, and `turn_budget: low|medium|high` (YAML frontmatter, not
TOML). The turn budget narrows the global `task_max_turns` cap to one-third,
two-thirds, or all of it; it does not change `[reasoning] effort`. The older
`effort:` key is a deprecated alias that logs a warning, and setting both keys
rejects the definition. See
[SUBAGENTS.md](SUBAGENTS.md#specialist-agent-types) for syntax and validation.

## Prompt-to-model switching

The `[prompt_to_model]` table maps prompt names to quick-model names. When
you switch to a prompt (via `/prompt`, `.name`, `/review`, chain transitions,
or `default_prompt` at startup), mini-agent looks up the mapping and
automatically switches the active model to the corresponding quick model.

Values are quick-model names — the same names defined in `[quick_models]`.
An empty string (`""`) means "no change", so the current model stays active.

```toml
[prompt_to_model]
plan = "glm-52"
code = "deepseek-v4-pro"
review = "qwen37-plus"
brainstorm = ""
```

With this config:
- `/prompt plan` or `.plan` switches to the `glm-52` quick model.
- `/prompt code` or `.code` switches to `deepseek-v4-pro`.
- `/review` switches to `qwen37-plus`.
- `/prompt brainstorm` or `.brainstorm` does **not** change the current model.

When you run `/prompt default` (clearing the active prompt), the model
reverts to the session's default model (from `model` / `provider` config
or `--quick-model`).

ACP sessions apply the same mapping to `default_prompt` (or `--load-prompt`)
and to every `session/set_mode` or `session/set_config_option` switch (see the
ACP section). Unlike the TUI, which keeps the current provider when a mapped
provider's client cannot be created, ACP refuses the switch or the prompt
instead of falling back, and an alias that names no quick model is refused
rather than ignored.

The model switch writes a line to chat:
`switched to model: glm-52 (from prompt 'plan')`

## Chain-of-Prompts

When enabled, after the agent finishes responding with a `brainstorm`
or `code` prompt, the status bar shows `Continue to <next>? [Yes/But/No]`.
The user's next input is interpreted as a chain decision:

- **Yes** (`y`/`yes`) — switch to the next prompt and auto-submit a transition message.
- **But** (`but <msg>` / `b <msg>` / `yes but <msg>`) — same as yes, but prepend
  `<msg>` as an additional instruction to the transition message.
- **No** (`n`/`no`) — decline the chain, continue normally.

Typing anything that doesn't match these patterns clears the chain and
processes the input as a normal message.

Planning uses the separate explicit approval flow described under Prompt
directives: Y executes, N keeps planning, and E edits the literal plan before
another confirmation. It is offered only for a successfully settled planning
turn in this session/workspace, including `.plan <task>`, and remains pending
while unrelated title/accounting updates complete. It is not reconstructed
from imported or resumed history. Shift+Tab does not answer it; changing the
operator ceiling makes the old approval stale.

### Phases

| Transition | Default | Description |
|-----------|---------|-------------|
| `brainstorm-to-plan` | `true` | After brainstorming, prompt to move to planning |
| `plan-to-code` | `true` | After planning, prompt to start coding |
| `code-to-review` | `false` | After coding, prompt to run a review |

### TOML

```toml
[chain]
brainstorm-to-plan = true
plan-to-code = true
code-to-review = false
```

### YAML

```yaml
chain:
  brainstorm-to-plan: true
  plan-to-code: true
  code-to-review: false
```

## Advisor

The advisor tool lets the agent consult a stronger reviewer model (or the
user, in human-handoff mode) for strategic guidance before making important
decisions. This follows the [advisor strategy](https://claude.com/blog/the-advisor-strategy):
a cheaper "executor" model drives the task and escalates to a more capable
model only when needed.

### When the agent consults the advisor

Full builds include advisor support. Lite omits it. To enable consultations,
use `--advisor`, `/advisor on` or `enabled = true` under `[advisor]`.
When the tool is available, the executor can ask
for help when you request it, a consequential decision is unclear, or a
reasonable attempt leaves it stuck. It handles routine edits and obvious
fixes itself.

By default, **three consecutive failed tool rounds** in the same run trigger
an automatic consultation before the next model request. Set
`failure_threshold` to a positive integer to change that count. Setting it to
`0` disables automatic escalation and leaves model-initiated consultations
available. You can override the setting for the session with
`/advisor failure-threshold <n>`. This threshold is separate from the limit
on repeated identical tool calls.

One model response can start several tools in parallel. That counts as one
failed round only if all of them fail. A foreground shell command that exits
unsuccessfully counts even when the shell tool itself ran correctly.
Successful calls, skipped calls, permission refusals, cancellations and
explicit advisor attempts break the streak. A new run starts with a fresh
counter.

Automatic and explicit consultations share `max_uses`, tool hooks, the
configured model or interactive handoff, and normal spending limits. Automatic
consultation runs once per failure streak, even if it cannot get advice.
The agent announces the consultation in the UI or on headless stderr unless
quiet mode is active. Guidance is attached as context to the next model
request only, up to 8 KiB.
It does not replace tool output or grant permissions. The usage ledger records
the advisor model request. Headless `tool_calls` counts only calls made by the
executor model. Leaving `advisor` out of a tool allowlist disables both paths.

### TOML

```toml
[advisor]
enabled = true
model = "deepseek-v4-pro"
# max_uses = 3                    # max advisor calls per request (0 = unlimited)
failure_threshold = 3            # failed rounds before an automatic call (0 = off)
human_handoff = false            # use the advisor model; an advisor section defaults this to true
# advisor_kilobytes_limit = 256   # max KB of conversation context (split half head / half tail)
```

### YAML

```yaml
advisor:
  enabled: true
  model: deepseek-v4-pro
  max_uses: 3
  failure_threshold: 3
  human_handoff: true
  advisor_kilobytes_limit: 256
```

### CLI flags

| Flag | Description |
|------|-------------|
| `--advisor` | Enable the advisor tool |
| `--advisor-model <name>` | Advisor model name |
| `--advisor-failure-threshold <n>` | Consecutive failed tool rounds before automatic consultation. Default 3. Use 0 to disable automatic calls. |
| `--advisor-max-uses <n>` | Max advisor calls per request; `0` means unlimited |
| `--advisor-human-handoff[=<bool>]` | Override the configured mode. Bare flag or `=true` enables human handoff; `=false` uses the advisor model |
| `--advisor-kilobytes-limit <n>` | Max KB of conversation context sent to advisor (default: 256) |

Explicit CLI values override the advisor configuration, including `false`, `0`,
and a context limit of `256`. Omitted flags use the config values. With no
advisor section, the defaults are model mode, unlimited calls, and 256 KB of
context. An advisor section defaults to human handoff, three calls, and 256 KB;
set `human_handoff = false` to use its configured model.

The call allowance belongs to each agent request. Parallel advisor calls and
retries within that request share it; a new request gets a fresh allowance even
when the app reuses its cached agent.

The advisor receives the active request's text history, including assistant
messages and completed tool results from the current request. It sees the same
bounded tool output as the main model. Concurrent requests keep separate
transcripts; each model call refreshes its snapshot from the current history.
Images, audio, video, and documents appear as placeholders, and provider
reasoning blocks are excluded from this text transcript. The context limit is
split between the oldest and newest messages; if the oldest or the newest
message alone exceeds its half, it is kept with its start and end and a marker
for the omitted middle rather than dropped.

Advisor model names use the same quick-model aliases at startup and in
`/advisor model <name>`. An alias selects its configured provider and model;
a bare model ID selects the current main provider. That selection remains bound
to its provider when the main agent changes models, providers, or prompts.
An invalid provider selection leaves the current advisor model unchanged.

Advisor requests carry the same provider parameters as the main agent for the
advisor's model: the resolved `extra_body` (quick-model or global),
`[reasoning]` settings including `store = false`, the Responses
`prompt_cache_key`, and OpenRouter provider routing. They use the configured
`[retry]` policy.

### Human handoff mode

When enabled, the agent's advisor calls are redirected to the
user instead of a second model. The agent pauses, shows its question, and the
user types or pastes a response, then presses Enter to send it. Escape, Ctrl-C,
or Ctrl-D cancels the response. The prompt also closes if input ends or the
requesting task is cancelled. Background events are queued for the main UI loop.
In an interactive session, `/advisor handoff on` can enable this mode even when
the app started with the advisor disabled or using a model. `/advisor handoff off`
returns to model mode. Headless runs cannot accept human handoff responses.
This is useful for:

- Reviewing the agent's approach before it writes code
- Stepping in when the agent is stuck or uncertain
- Teaching the agent your preferences interactively

### Runtime control

The `/advisor` slash command provides runtime control:

```
/advisor                    Show current advisor status
/advisor on|off             Enable or disable the advisor
/advisor handoff [on|off]   Toggle human handoff mode
/advisor model <name>       Change the advisor model
/advisor max-uses <n>       Set max advisor calls per request (0 = unlimited)
/advisor context-limit <n>  Set max kilobytes of conversation context
```

## LSP

mini-agent can run language servers for the files the agent edits and feed
diagnostics (errors/warnings) back into `edit`/`write` tool results — the
agent sees type errors immediately instead of discovering them on the next
build. An `lsp_diagnostics` tool also lets the agent query one file or the
whole project on demand: the post-edit appendix keeps 20 lines, while an
explicit query returns up to 200 (`limit`, at most 1000), errors first, with
`offset`, `severity` (`error`/`warning`) and, project-wide, `directory`
filters; the truncation line states the exact number of hidden diagnostics and
files and the `offset` that continues the listing.

For a file extension claimed by multiple servers, user-configured servers
take precedence in alphabetical server-name order, followed by built-ins in
their declaration order. A same-named user entry replaces its built-in;
`disabled = true` or an empty command removes that entry from selection.

An `lsp_navigate` tool offers read-only semantic navigation through the same
servers: `op` = `definition`, `type_definition`, `implementation`,
`references` (these take the 1-based `line`/`column` of the symbol; columns
are UTF-16 code units as in LSP, equal to characters for BMP text), `hover`,
`symbols` (outline of `path`) and `workspace_symbols` (`query`; `path`
selects the server). It returns workspace-relative `path:line:column`
locations (1-based). Only files inside the session workspace can be queried;
the file is checked against the `read` policy (rules written for `read`
apply, as for `lsp_diagnostics`) and synchronized from disk before the
request. Result locations are mapped back through the same URI translation
as diagnostics. A location outside the workspace (dependency or standard
library source) is listed by its canonical absolute path and marked
`(outside workspace)` when it is an existing regular file the `read` rules do
not deny, so it can be opened with `read` under the normal permission flow;
denied ones are counted as hidden, and non-file URIs, missing files and paths
with control characters are counted but never named. Symlink aliases of
workspace files are counted but never named. Results are sorted by path and
position (document `symbols` keep outline order) and returned 100 per page;
pass `offset` (the `next_offset` the truncation line names) and optionally
`limit` (at most 1000) to reach the rest, up to 5000 retained results per
request (the excess past that ceiling is counted). Hover text is capped at 8 KiB (marked when truncated), and
each request at 10 seconds. An op the server does not advertise in its
`initialize` capabilities (for example no `implementationProvider`) fails
with a message naming the missing capability. Restrict the tool with
`--tools` like any other; it is registered whenever an LSP manager is.

Further ops: `incoming_calls` and `outgoing_calls` (call hierarchy of the
symbol at `line`/`column`; the tool sends `prepareCallHierarchy` and then the
call request, listing callers or callees as locations), `rename` (`new_name`,
a single identifier of at most 256 bytes) and `code_actions` (optional
`end_line`/`end_column`; `action`=N previews the edit of that action). The
client now advertises `window.workDoneProgress`, call-hierarchy, rename,
code-action and workspace-edit capabilities. `rename` and a previewed code
action return the server's workspace edit as a bounded review of up to 500
files, 5000 edits per file and 10000 edits in total, paged by `offset`/`limit`
over the edits (200 per page, files in path order; the truncation line names the
`next_offset`). Every edit is numbered (`#N`); the listing shows the first 200 bytes of a
replacement and marks a longer one with its full size, and `edit`=N returns that edit's complete
replacement text (paged 32 KiB at a time with `text_offset`, byte-faithful, control characters
escaped) while `full_text`=true lists every replacement in full (a page ends early at a 48 KiB
budget and names the `next_offset`). Up to 1 MiB of replacement text is retained per edit and 16 MiB per
preview; anything past that is stated as not retained. Files outside
the workspace counted but never named, `read`-denied files hidden); **no file is
modified**. `rename` additionally requires `edit` permission for `path`
(deny/ask rules for `edit` apply) so a project that forbids edits cannot even
request proposals, and server commands attached to code actions are described
but never executed. Readiness: the client tracks `$/progress` work-done tokens;
an empty answer while a token is active waits up to 8 seconds for it to end and
asks once more, and a still-empty answer is annotated "the language server is
still indexing" instead of reading as a true negative. A `ContentModified`
(-32801) or `ServerCancelled` (-32802) reply is retried once, then reported
as such.

A per-file `lsp_diagnostics` result never reads as clean unless the server published:
`No diagnostics for <file>. LSP (<server>) published ...` means clean; `Not checked: ...` says
no server handles the extension (with the withheld-built-in remedy when that is the cause), the
file was not synchronized (over 4 MiB, not UTF-8, unreadable), or the server is unavailable or
cooling down; `Status unknown: ...` names the server and the wait that elapsed without a publish.
The wait defaults to 3 s (or the server's `wait_ms`) and the `wait_ms` argument raises it up to
60000. The project-wide form appends a note that it covers only files a server has published
diagnostics for, and lists the running and configured servers.

`lsp_diagnostics` uses the existing `read` permission policy. A file query
checks the canonical file path before synchronizing it or starting a language
server. Canonical paths must be UTF-8 and regular files; other filesystem node
types fail closed before permission evaluation or server access. A whole-project
query checks the canonical project root before reading
the diagnostic cache, then applies the same path policy to every cached file;
denied files are omitted from the aggregate result. External files therefore
also follow `permission.external_directory`. Aggregate checks keep each cached
file's exact regular-file handle open across permission prompts and bind result
formatting to that identity, so pathname swaps cannot change which diagnostic
is authorized. Choosing AllowAlways for the project prompt grants only that
project tree; path patterns use normalized separators on Windows.

The root AllowAlways decision persists both the exact project root and its
descendant scope, preventing repeat aggregate prompts without granting sibling
trees. Generated scopes escape literal glob metacharacters in project directory
names through a separate literal-path encoding, leaving user-authored glob and
regex syntax unchanged. Windows external-directory policy evaluates both
verbatim drive/UNC and prefix-stripped spellings, combining matches fail-closed,
so anchored raw regexes written for either canonical form remain effective.
Aggregate authorization binds and snapshots one relevant cached file at a time, formats
only the remaining capped lines while the binding is live, and releases its
descriptor before opening the next candidate. Large or high-volume workspaces
therefore cannot cause unbounded diagnostic cloning or file-handle use.

Document synchronization reads at most 4 MiB plus one sentinel byte from the
already-authorized file handle. Oversized or invalid UTF-8 documents are omitted
without advancing the document version, and workspace-relative reads use the
asynchronous file reader too.
Each server tracks at most 128 synchronized documents, retaining the identity
of the authorized read handle for each. At the limit, a new document evicts
the least recently synchronized one: the server receives `textDocument/didClose`
for it before the new `didOpen`, and its cached diagnostics are dropped. A later
change to an evicted file reopens it. Requests a server sends to the client are
answered with their exact id (number or string): `workspace/configuration`
receives one `null` per requested item, every other request `null`. A reply
is rejected if the source has been replaced since synchronization, including
when its protocol version matches. Accepted cache entries share the synchronized
identity, so a replacement racing cache insertion also invalidates the result.

Each synchronized document also records a SHA-256 digest of the exact text read.
Synchronization, incoming replies, and cached diagnostic reads validate that
content through the retained readable handle. This rejects in-place rewrites,
even when length and modification time are unchanged. Validation runs on blocking
workers without holding the document or cache mutex, using a 64 KiB buffer and
reading at most the synchronized length plus one byte (at most 4 MiB + 1).
Project-wide queries validate each file after its permission check. This adds
bounded file reads per validation; the content is not retained a second time.

On Unix, the language server uses its inherited workspace descriptor in
`rootUri` and document URIs. The parent translates those child-local URIs to
canonical workspace paths before cache lookup and version checks; servers that
return canonical workspace URIs are supported too. Translation validates the
retained workspace identity and rejects traversal, outside paths, and symlink
aliases. The parent never resolves the child's descriptor as its own.

Cache entries are accepted only for canonical file URIs that still resolve to
regular files; symlink aliases and alternate URI spellings are discarded. The
client also accepts a publish only when its document version matches the most
recent full-document sync, preventing delayed pre-edit results from satisfying
a post-edit diagnostics wait. The wait uses a publish counter captured while
advancing the synchronized document version, before sending `didOpen` or
`didChange`, so a fast reply is recognized even if it arrives before the waiter
starts. The writer lock covers content revalidation, version advancement and
frame publication, so concurrent callers cannot send `didChange` ahead of
`didOpen` or consume a version for bytes that changed while queued. One transport
deadline covers the queue and publication; timeout or cancellation stops the
server rather than retaining partially synchronized state. Failure is latched
before the writer lock is released, so queued syncs, requests and server replies
are rejected even while the process is still being reaped. The manager treats a
closing client as unavailable and waits for cleanup before its restart policy
runs. Versioned diagnostic support is advertised.
Versionless initial publishes and clears (including an explicit JSON
`version: null`) remain accepted while the sync epoch is unchanged; after an
edit they fail closed until an exact versioned publish anchors the new epoch.
The diagnostic cache retains at most 128 distinct file entries, at most 50
diagnostics per entry, and at most 2 MiB of accounted retained diagnostic data
in aggregate. Messages are truncated to 1,024 UTF-8 bytes and unused extension
payloads such as arbitrary JSON `data` are discarded before cache commit.
Updating an entry replaces its contribution to the aggregate byte budget.
If a valid newer update cannot fit, its older cached diagnostics are replaced
by an empty version tombstone so waits complete without exposing stale data.
When a new file arrives at the file or byte ceiling, clean (empty) entries are
evicted first, then the least recently published entry; an incoming clean
publication only displaces clean entries. Evicted entries that still held
diagnostics are counted, the project-wide `lsp_diagnostics` listing appends
`[N files' diagnostics dropped: cache full]`, and a re-created entry's version
stays above the evicted one so edit waits still complete.
These limits also bound aggregate candidate allocation and sorting. Retained
diagnostic message bodies are supplied by the configured language server and
can mention other files, so language-server commands and configuration must
still be treated as trusted project code.

The default/full build includes `lsp`. Omitting `[lsp]` or its `enabled` field
selects automatic discovery, as does `enabled = "auto"`. An agent build checks
installed executable metadata on an owned blocking worker; absent servers are
omitted, and no server is started during discovery. If none are available, the
agent has no `lsp_diagnostics` tool. Explicit `enabled = false` disables LSP;
`enabled = true` retains configured definitions and lazily reports missing or
failing servers when used. Built-in overrides and `disabled = true` keep their
existing precedence. No server is installed or downloaded.

`/toggle` reports the existing agent's registered server count without another
PATH lookup. A cold agent is labeled unchecked. CLI `/doctor` metadata may check
PATH for at most 32 candidates, once each; an oversized catalogue reports a
partial checked count. Busy TUI diagnostics list candidates without checking
availability or starting processes. Lite/no-default builds require `--features lsp`.
Lifecycle hooks and multimodal messages also ship in the default/full build;
hooks remain inert without configuration, and media still requires a supporting
provider transport/model. These features remain excluded by the unchanged lite
archive recipe.

### TOML

```toml
[lsp]
enabled = "auto"          # omitted also means auto; false disables, true is explicit lazy mode
# idle_timeout_secs = 900  # stop a server unused this long (default 900); 0 never retires
# trust_builtins = ["rust", "python"]  # start these build-evaluating built-ins in every workspace (default: none)

[lsp.servers.rust]          # override a built-in default
command = "rust-analyzer"
extensions = [".rs"]
inherit_env = ["PATH", "HOME", "CARGO_HOME", "RUSTUP_HOME"]  # named parent values only; replaces the built-in list (PATH, HOME, XDG_*, GOPATH, GOCACHE, CARGO_HOME, VIRTUAL_ENV, ...)

[lsp.servers.myserver]      # fully custom server
command = "my-ls"
args = ["--stdio"]
extensions = [".my"]
# env = { TOOLCHAIN_HOME = "/opt/toolchain" } # explicit values win
# sandbox = "bwrap"          # or "seatbelt" / "zerobox"
# network = "deny"           # requires a sandbox that enforces denial
# initialization = { ... }   # server-specific initializationOptions
# disabled = false           # true removes a same-named built-in
# wait_ms = 1000             # post-edit diagnostics wait (default 1000, max 60000)
# startup_timeout_ms = 15000 # initialize handshake deadline (default 15000, clamped 1000-300000)
# request_timeout_ms = 10000 # per navigation request deadline for the lsp tool (default 10000, clamped 1000-300000)
# language_id = "haskell"    # languageId sent in didOpen (default: built-in extension map, else the extension text)
# [lsp.servers.myserver.settings.python.analysis]  # answered for workspace/configuration and pushed
# typeCheckingMode = "strict"                      # via workspace/didChangeConfiguration
```

### YAML

```yaml
lsp:
  enabled: auto
  idle_timeout_secs: 900
  servers:
    rust:
      command: rust-analyzer
      extensions: [".rs"]
      inherit_env: [PATH]
```

Built-in server defaults (used only when the binary is on PATH):
rust-analyzer, gopls, typescript-language-server, pyright-langserver,
clangd, bash-language-server, lua-language-server, jdtls (`.java`),
csharp-ls (`.cs`), ruby-lsp (`.rb`, `.rake`, `.gemspec`), intelephense
(`.php`), kotlin-language-server (`.kt`, `.kts`), sourcekit-lsp (`.swift`) and
zls (`.zig`), vue-language-server (`.vue`), svelteserver (`.svelte`), astro-ls (`.astro`),
elixir-ls (`.ex`, `.exs`, `.heex`, `.eex`), `dart language-server` (`.dart`),
yaml-language-server (`.yaml`, `.yml`), terraform-ls (`.tf`, `.tfvars`, `.tofu`) and metals
(`.scala`, `.sc`). Each is skipped silently when its binary is not on PATH (a server that
fails to start names its install source in the startup notice; nothing is installed
automatically); the built-in names `java`, `csharp`, `ruby`, `php`, `kotlin`, `swift`, `zig`,
`vue`, `svelte`, `astro`, `elixir`, `dart`, `yaml`, `terraform` and `scala` can be overridden or
set `disabled = true` like the others.

**Several servers per extension.** Every configured server that claims a file's extension is
started and synchronized with it. The first (user-defined servers precede built-ins, ordered by
name) answers navigation queries; every server's diagnostics appear after an edit, each block
labelled with its server. A linter such as `[lsp.servers.eslint]` with `extensions = [".ts"]`
therefore runs next to `typescript-language-server` instead of replacing it; use the built-in's
name (`typescript`) to replace it.

**Trade-off for the build-evaluating built-ins.** `jdtls`, `csharp-ls`, `ruby-lsp`,
`kotlin-language-server`, `sourcekit-lsp` and `zls` load the repository's build definitions
(Gradle scripts, MSBuild projects and analyzers, the Gemfile, `Package.swift`, `build.zig`);
`rust-analyzer` runs `build.rs` and proc macros when it loads a crate; `pyright-langserver`
executes the interpreter a repository's `pyrightconfig.json`/virtualenv selects;
`typescript-language-server` loads `tsconfig.json` plugins and a workspace TypeScript; `gopls`
runs the Go toolchain a repository's `go.mod` selects. All of this is repository code running in
the server process outside the shell sandbox. `vue-language-server`, `svelteserver`, `astro-ls`, `elixir-ls`,
`dart` and `metals` load the project's TypeScript, Mix, pub or sbt build the same way. The built-in
entries for these sixteen (the names `java`, `csharp`, `ruby`, `kotlin`, `swift`, `zig`, `rust`, `python`,
`typescript`, `go`, `vue`, `svelte`, `astro`, `elixir`, `dart`, `scala`) therefore start
**only when the workspace's `.mini-agent/config.toml` is trusted** (the same content-bound
project-config trust as other project settings, read without prompting). In an untrusted
workspace, one without a project config, or when the trust store is unavailable they are not
registered. The withheld state is visible: `/doctor` lists each as `withheld server`, and the `lsp`
tool's no-server message names the withheld built-in and how to enable it. This default is closed:
a repository cannot make them run just by being opened and edited. To use one anyway without
trusting the project, define it yourself in your user config (for example `[lsp.servers.rust]` with
`command = "rust-analyzer"` and `extensions = [".rs"]`): a same-named user entry is your explicit
choice and is never withheld. `clangd`, `bash`, `lua` and `php` keep their existing behaviour.

**Opting in without a project config.** `[lsp] trust_builtins = ["rust", "python"]` in your user
config starts exactly the named built-ins (from `java`, `csharp`, `ruby`, `kotlin`, `swift`,
`zig`, `rust`, `python`, `typescript`, `go`) in every workspace, trusted or not, without
redefining them. It is default closed (empty), part of the `lsp` table (a project
`.mini-agent/config.toml` can set it only once that project is trusted, so a repository cannot
opt itself in), and unknown names are reported as a startup warning and by `--doctor`/`/doctor`.
The withheld message in `/doctor` and the `lsp` tool prints this exact snippet. Opting in means
that server runs the repository's build code (`build.rs`, the selected interpreter, plugins)
outside the shell sandbox for every repository you open, so name only the languages you accept
that for.

**Ignored and clamped settings are reported.** A non-object `settings`, `settings` over 64 KiB
serialized, `startup_timeout_ms`/`request_timeout_ms` outside 1000..=300000 and `wait_ms` over
60000 are applied as the limit (or ignored) but now raise a startup warning (also in `load_warnings`
and `--doctor`/`/doctor` as `lsp config`) naming the server and the limit.

Behavior notes:

- Executables are resolved once through the absolute entries of the
  launcher's PATH (or an absolute configured path); empty and relative PATH
  entries are ignored, so a workspace-planted server binary is never selected.
  A relative `command` with a directory component (`./my-ls`) is rejected; use
  an absolute path. mini-agent never auto-installs a language server. A missing
  binary is skipped with a debug log.
- `settings` (a table, at most 64 KiB serialized; anything else is ignored) is what the
  server reads through `workspace/configuration`: an item with a `section` such as
  `python.analysis` gets the value at that dotted path (or a literal top-level key of the same
  name), an item without a section gets the whole table, and anything unset gets `null`. When
  `settings` is set the client also declares `workspace.configuration` and sends
  `workspace/didChangeConfiguration` with the table after `initialized`. Without `settings`
  behaviour is unchanged (every item answered `null`). It is neutral to capability: it is
  delivered only to the server you already configured, and like the rest of `[lsp.servers]` a
  project config's `lsp` table is ignored until the project config is trusted.
- `startup_timeout_ms` bounds the `initialize` handshake and `request_timeout_ms` each navigation
  request of the `lsp` tool; raise `startup_timeout_ms` for slow cold starts (`jdtls`,
  `kotlin-language-server`, `omnisharp`, large `rust-analyzer` workspaces) that otherwise fail
  initialization and enter the failure cooldown.
- Servers start lazily on the first edit touching one of their extensions
  using the canonical session cwd for both process cwd and `rootUri`.
- A started server that sees no edit or request for `idle_timeout_secs`
  (default 900; `0` keeps servers for the whole session) is stopped and its
  cached diagnostics dropped, reclaiming memory (a language server can hold
  hundreds of MB to several GB). The next edit restarts it, re-indexing the
  project; an idle retirement is not a failure and never triggers the failure
  cooldown. The watcher sleeps until the deadline and does not poll.
- The child environment is cleared. `inherit_env` delegates named parent
  values and `env` supplies explicit values; explicit values win. Built-ins
  delegate `PATH`, `HOME`, `XDG_*`, temp dirs and non-secret toolchain
  variables (`GOPATH`, `GOCACHE`, `GOMODCACHE`, `GOFLAGS`, `CARGO_HOME`,
  `RUSTUP_HOME`, `VIRTUAL_ENV`, `JAVA_HOME`) so they find project toolchains
  and caches; setting `inherit_env` on a server replaces that list.
- Omitting `sandbox` explicitly trusts the configured workspace service. A
  requested backend fails closed when unavailable. `network = "deny"` starts
  only when that backend can enforce network denial; it never falls back to an
  uncontained launch.
- Initialization is bounded to 15 seconds. Malformed/oversized protocol input,
  server exit, and shutdown terminate and reap the complete Unix process group
  or Windows Job Object. Stderr is drained in fixed-size chunks, never logged,
  and terminates the server after 64 KiB of cumulative output.
  A stopped server is replaced on the next matching edit.
- Document synchronization skips files larger than 4 MiB without advancing
  protocol state. Published diagnostics are accepted only for workspace URIs,
  capped at 50 entries for each of at most 128 files per server, and stripped
  of unneeded related/data payloads before retention; exceeding a storage cap
  terminates that server.
- Everything is fail-open: a hung or crashed server only means "no
  diagnostics", never a failed edit.
- Post-edit diagnostics are capped (errors first, ~20 lines); nothing is
  appended when the file is clean.
- After an edit or write, the tool waits up to the server's `wait_ms`
  (default 1000 ms, clamped to 60000 ms) for the `publishDiagnostics` that
  answers the synchronized version. Slow checkers (rust-analyzer flycheck,
  tsserver on large projects, a cold pyright) usually need a larger value,
  e.g. `wait_ms = 10000` for `[lsp.servers.rust]`; the wait ends as soon as
  the publish arrives. When the window elapses without a publish the result
  says so explicitly (`LSP (<server>): no diagnostics received within N ms;
  ...`), so a timeout is never mistaken for a clean file. After such a miss
  later edits on that server wait only 50 ms until the server is seen
  publishing again (including late, after a wait gave up); the full window is
  re-probed at most 30 s after the last full-window miss.
- The client advertises `textDocument/didSave` support. A server that
  registers for it in its `initialize` result (`textDocumentSync.save`)
  receives `didSave` right after each synchronized `didOpen`/`didChange`
  (with the full text only when it asks for `includeText`), because the file
  is already published on disk. This lets save-triggered checkers such as
  rust-analyzer's `cargo check` flycheck report type and borrow errors after an
  edit. Servers that do not register (or use the legacy numeric sync kind)
  never receive `didSave`.

## Mutation previews

Successful native `edit` and `write` calls can display a colored unified preview
under their actual tool call: green additions, red deletions, and cyan hunk
headers. The tool computes it from the bytes checked and atomically published by
that invocation. The renderer never reopens the path or treats model text as a
file snapshot. New files start from an empty image; existing-file previews require
read policy to allow the captured preimage. Write/edit permission, a hook approval,
or an old read-tracker snapshot does not grant that additional read authority.

The defaults are three context rows and 200 retained rows. Independent hard
bounds limit previews to 64 KiB, 500 Unicode characters per row, 1000 rows, 128
applied ranges, and 16 MiB/100000 lines per input image. Omitted rows and clipped
long rows are labeled. Lines are matched with a Myers O(ND) diff (edit distance
up to 1500, bounded work), so a large rewrite that changes a few distant lines
shows one small hunk per change; beyond that bound a labeled coarse replacement
is shown. Larger images keep the normal tool result without a preview. Added,
deleted and context rows carry a right-aligned line-number gutter (new line
for added and context rows, old line for deleted rows); previews stored by older
versions have no numbers and render without a gutter. No-op writes report “No content change”; CRLF/LF-only changes are labeled.

Session replay and HTML export retain the bounded historical preview. Imports
label it as an imported record, never current file state or permission/verification
authority. `show_tool_details=false` hides it in the TUI, while an integer such as
`3` limits ordinary tool-result text separately. These display records do not
change model-visible tool output or continuation history.

## Logging

mini-agent uses the `tracing` framework for structured logging. By default, only
warnings and errors are printed to stderr at the `warn` level (with the `rig`
crate silenced). Full debug and trace output is available via CLI flags.
In the interactive TUI, tracing output never reaches the terminal while the TUI
owns it (including while it is suspended for an external editor or pager):
a log line would otherwise be painted between rendered rows. Those records go
only to the `-v` / `--log-file` file layer; without one they are discarded, so
use `-v` (or `--log-file`) to inspect warnings from an interactive session.
Records emitted before the TUI attaches or after it exits still use stderr.
Headless print mode (`-p`), loop mode and ACP have no TUI and keep writing
records that pass `--log-level` / `RUST_LOG` to stderr, which stays separate
from the printed response on stdout. User-facing notices that must be seen
(for example the sandbox fallback notice) are rendered by the TUI itself, not
through tracing.

Errors a tool returns to the model for an invalid or out-of-policy request
(for example an unbounded `read` of a file over the size cap, a `write` that
is too large or targets an existing file, or a shell command that exits
non-zero or hits a resource limit) are logged at `debug`, not `warn`: the model
already receives the error, so they are not operator warnings.

### Verbose mode (`-v` / `--verbose`)

```bash
mini-agent -v
```

Enables full trace-level logging to a timestamped log file below the state
root's `logs/` directory (`MINI_AGENT_STATE_DIR` overrides the state root). The log
file is named `mini-agent-YYYY-MM-DD_HH-MM-SS_<pid>.log`. A new file is created
per instance — previous runs are never overwritten. At startup the 20 newest
auto-named logs (and crash reports in the crash directory) are kept and older
ones, or any older than 14 days, are removed; other file names and symlinks are
never touched. Log files contain no ANSI colour escapes.

With `-v`, visible diagnostic output stays at the default `warn` level. The
log file captures everything at `trace` level for all mini-agent
modules.

### Custom log file (`--log-file`)

```bash
mini-agent --log-file /tmp/debug.log
```

Writes full trace-level logs to the specified path instead of the default
location. The file is appended to, never truncated, and each run writes a
`--- mini-agent run started ... ---` marker first. Implies `-v` for the file output. Can be combined with `-v` (no
effect on the path, since `--log-file` takes precedence).

### Custom stderr log level (`--log-level`)

```bash
mini-agent --log-level debug
```

Sets the minimum level for visible diagnostic output. Accepted values: `trace`, `debug`,
`info`, `warn`, `error`. This overrides the `RUST_LOG` environment variable.

### Environment variable (`RUST_LOG`)

The standard `RUST_LOG` environment variable is still supported for backward
compatibility:

```bash
RUST_LOG=mini_agent=debug mini-agent          # debug level for this crate
RUST_LOG=debug,rig=off mini-agent             # debug for everything except rig
RUST_LOG=mini_agent::agent::tools=trace mini-agent  # trace only tool execution
```

The crate's tracing target is the crate name, `mini_agent` (the `mini-agent`
package name with `-` mapped to `_`), not `mini-agent`; only the explicit audit
events use `mini_agent::audit::*` targets.

Priority (highest wins): `--log-level` > `RUST_LOG` env > default `warn,rig=off`.

The `-v` / `--log-file` file layer is not affected by `RUST_LOG`: it always
uses `mini_agent=trace,rig=off`, so every event from this crate, including the
`mini_agent::audit::*` targets, reaches the file.

### Logged subsystems

With `-v`, the following subsystems produce debug/trace output:

- **Agent lifecycle**: prompt sizes, retry events, token usage, tool call dispatch
- **LLM-exposed tools**: every tool invocation with start/end, arguments, and results (bash, read, write, edit, grep, find_files, list_dir, todo_write, todo_read)
- **Config loading**: first startup detection, config file path, quick model and provider counts
- **Session management**: save, delete, and find operations with message counts
- **Permission checker**: every permission check result, doom-loop detection, mode changes
- **MCP**: connection attempts, transport details, per-server tool counts, reconnects
- **ACP**: server start, session creation, prompt execution with provider/model info
- **Memory**: store open, write operations (target/bytes), searches, tool entry points
- **Advisor**: initialization (model, enabled, max uses), tool call prompts
- **Filesystem**: atomic write paths and byte counts

Quick-model `input_token_cost` and `output_token_cost` are optional USD-per-million
rates. An omitted tier inherits the existing model catalogue price when known;
an explicitly configured `0` means a free tier. Saving and reloading config keeps
omitted tiers absent. An unlisted model with an omitted tier remains unpriced.
Negative and non-finite declared rates are rejected. Cache rates remain separate,
so a free base rate can still have a paid native Anthropic cache tier.
Cache-ratio scaling uses the input rate independently: an explicit input/cache
price remains usable when the output rate is unknown, while complete model
pricing still requires both base tiers.


Project config and trust-file reads reject special files and symlinks instead
of waiting for a writer. Project config text is limited to 256 KiB; private
global config and trust state are limited to 1 MiB each and must contain UTF-8.
The private trust store must already have private file permissions; an owned
global config still receives the existing private-permission repair. Hardlinked
private files are rejected. Existing canonical project/config paths and the
SHA-256 of the complete accepted config bytes still define an approval;
editing those bytes invalidates it. Project prompt and specialist discovery
use their session's captured workspace rather than accepting a replacement
root at the old pathname. Project prompt directories accept at most 128
Markdown definitions and 1024 entries per layer, with a 256 KiB limit per
prompt; oversized, invalid UTF-8, link, and special-file definitions are
omitted with a diagnostic. Global prompt/specialist aliases retain their
existing compatibility policy.

### Clarifying questions

`headless_questions` accepts `"error"` (default) or `"fail"`. The default returns
an ordinary `ask_user_question` tool error so the main agent can state a low-risk
assumption within its existing permissions. `"fail"` parks for a user answer,
preserves observed usage and earlier effects, emits `awaiting_user`, and exits
22 in headless mode. A goal parks before verification or another automatic round.
This setting grants no capability. Tools-disabled invocations do not expose the
question tool. See [Clarifying questions](ASK_USER_QUESTION.md) for the bounded
arguments, TUI and ACP answer transport and persisted-data contract.

### Notebook permissions and reads

`notebook_edit` is a configurable path permission for `.ipynb` cell mutations.
Notebook-specific matching rules take precedence; otherwise configured `edit`
rules apply. A matching deny for either name always wins, including against
previous approvals. Runtime `edit` grants do not implicitly grant
`notebook_edit`. Unmatched Standard asks before notebook edits unless the configured default denies, while unmatched
ReadOnly/PlanWrite edits are denied. Approving a notebook mutation does not grant
read access to its stored source, outputs or metadata.

`read` renders `.ipynb` files as virtual cell/source/output lines by default;
`offset` and `limit` then refer to that view. Set `raw_notebook: true` to request
raw JSON, raw edit hashes or whole-file overwrite authorization. The cell view
is not a full raw-file read. See [Notebook cells](TOOL_RUNTIME.md#notebook-cells)
for the bounded format and output limits.

Instruction-only Agent Skills are available with the default `agent-skills` Cargo feature. Their
captured project sources share the existing `.mini-agent/config.toml` trust approval; no new trust
file or `allowed-tools` permission authority exists. Imported selections and all compatibility skill roots share a `skills_max_packages` ceiling (default 64; only folders with a `SKILL.md` count, shared fairly across roots, and a launch warning names the skipped count and roots). Each directory root has its own scan
budget of 1,024 entries, and each package its own budget of 1,024 entries, depth 8, 48 KiB for
`SKILL.md`, 1 MiB per resource (`skills_max_resource_bytes`, at most 8 MiB) and 8 MiB of content.
A package over a limit is skipped with a diagnostic naming it and the limit; later packages and
roots still load. Unknown `SKILL.md` frontmatter keys (for example `disable-model-invocation`,
`argument-hint`, `model`, `hooks`, `paths`) are ignored; `allowed-tools` may be a string or a list
and `metadata` may hold any scalar values. Selected instruction bodies share a 48 KiB budget, referenced resources 32 KiB, and the
post-escape instruction/learned manifest block 64 KiB. Discovered packages are copied into isolated
content-addressed cache namespaces and never repoint explicitly imported packages' `ACTIVE` files.

Imported catalogue metadata is bounded separately to 1,024 names and 4,096 aggregate signature entries,
with 8 MiB of lexical-load content. List descriptions are sanitized to one line and 384 UTF-8 bytes;
model search metadata has a separate final encoded 8 KiB limit.

Configuration merges preserve JSON nulls and unsigned 64-bit values from global JSON/YAML files. Literal CLI and project layers retain TOML date/time representation. Internal merge normalization is capped at 8 MiB encoded JSON, 128 levels, and 65,536 structural items before allocating its decoded value; input-layer limits remain unchanged.

Non-finite floating-point values are refused before merge normalization, including values nested in opaque settings. They are never rewritten into null or an unset budget. The preflight visits at most 65,536 values/fields and 128 nested serialization containers/wrappers.

## Keyboard bindings and Vim editing

Set `vim_mode = true` to start the input in Vim Insert mode. Set trusted `[keys]`
action arrays to replace shortcuts, for example:

```toml
vim_mode = true

[keys]
line_start = ["f2"]
open_editor = ["f4"]
undo = ["ctrl+z"]
```

`Ctrl+Z` suspends the TUI to the shell on Unix unless you bind it (as `undo` above does);
see COMMANDS.md.

An app action may also be bound to a two-key sequence written as two chords
separated by a space, for example `send_queue = ["ctrl+j ctrl+s"]` (at most two
chords; editor actions cannot use sequences). `send_queue` (default
`ctrl+x ctrl+s`) sends the queued prompts to the model now (COMMANDS.md). The
first key of a sequence is consumed and waits 1.5 s for the second; any other
second key is handled as usual. A sequence's first chord must not be bound to a
single-chord action: an explicit sequence that collides is rejected with "key
chord prefix collides with a binding", while binding the default prefix alone
(for example `open_editor = ["ctrl+x"]`) wins and leaves the default
`send_queue` sequence unavailable.

`/keys` lists the effective action/chord map. Empty arrays disable an action;
explicit chords must be unique. At most eight chords per action are accepted,
with a 40-byte limit per chord. Ctrl, Alt, Shift, Super, named navigation keys,
F1–F24 and single Unicode characters are supported. Project keyboard settings
require trust. Approval and picker choices keep their raw operator keys. See
[Input keyboard settings](input-keybindings.md) for editing and undo limits.

## Interactive settings editor

`/config` opens a searchable known-key picker with the startup-effective value,
structural type, source files/layers, description, and restart marker. Credential
maps and other dynamic values are hidden. Choose a boolean or enum value from
its picker; other settings leave an inline TOML draft. Selecting a value fills
the draft; press Enter again to validate and save it.

Use `/config key TOML-value` directly, for example `/config max_tokens 4096` or
`/config model "provider/model"`. `/config --project` and `/config --local`
select the nearest captured project pair; their direct set forms use the same
scope. `--global` is the default. With no project pair, the project file is
created under the captured workspace. Global writes use the raw global document
and structural deltas, preserving unknown settings and avoiding copies of
unchanged CLI or local overrides. Project/local writes preserve unrelated TOML
values and use the retained file identity and digest; replacement during approval
refuses the write. Comments in a rewritten project TOML document may be normalized.

A sensitive project candidate requires explicit approval of its canonical source
root, exact file and SHA-256. Approval is independent for the main and local
file. Declining changes neither the file nor trust. Permission, sandbox, hooks,
provider and tool settings apply after restart, without granting current tools
new authority. Global-only financial/cache/permission-cycle fields cannot be
written to project layers. Platforms without the existing atomic replacement
primitive visibly refuse updates to an existing project file.

Browsing is available during a run; saving waits for an idle turn and resolved
approval/clarification. Settings commands do not warm models, save conversation
history or start a pending goal. Values are not echoed into the feed or input
history. Restart applies saved changes subject to higher local/CLI precedence.
`reasoning_display` alone can update presentation immediately when no higher
captured layer overrides it. The immutable startup-effective list remains labelled
as such until restart. `--config-preservation-check` retains its existing bounded
round-trip check of the global writer.

### Writable subagents

`[subagents] allow_write = true` enables trusted `mode: write` personas for the
`task` tool. It defaults to false. Each child inherits the parent's eligible
tools, permissions, workspace and sandbox; write children are serialized within
each call. See [Subagents](SUBAGENTS.md#opt-in-implementation-personas).

`[subagents] task_inline_images = N` (default 0, at most 3) lets a child attach
up to `N` of its recorded image results (`[attach: E5]`) inline to the `task`
result when the parent model accepts images; at most 5 images and 1.5 MiB of
base64 per call, each image no larger than 1,568 px on its longer side and
charged to `task_max_cost_units`. It needs `task_evidence = true`. A persona's
`inline_images` frontmatter can only narrow it. The other image limits are
fixed constants (`inline_images.rs` `MAX_PER_CHILD` 3, `MAX_PER_CALL` 5,
`MAX_LONG_EDGE_PX` 1568, `MAX_ENCODED_BYTES_PER_CALL` 1.5 MiB; `image_cost.rs`
`MAX_CHILD_IMAGE_ENCODED_BYTES` 4 MiB per child history). See
[Inline image lane](SUBAGENTS.md#inline-image-lane).

`[subagents] task_fail_fast = true` (default false) makes the first failed
child of a `task` call cancel its in-flight siblings and stop queued launches.
By default a failed child is only that child's outcome. See
[Bounded execution](SUBAGENTS.md#bounded-execution-and-partial-results).

`[subagents] task_background_timeout_secs = N` (default 3600, 1 to 86400) is
the per-child window of `run_in_background` task calls; foreground calls
keep `task_timeout_secs` (default 300). See
[Background tasks](SUBAGENTS.md#background-tasks).

`[subagents] task_max_turns_ceiling` (default 100) and
`task_timeout_ceiling_secs` (default 3600, at most 86400) bound the per-call
`max_turns`/`timeout_secs` task arguments and the persona `max_turns`/
`timeout_secs` frontmatter. A larger requested value rejects the call. See
[The task tool](SUBAGENTS.md#the-task-tool).

`[subagents] allow_read_only_shell = true` (default false) gives a read-mode
persona that names `shell`/`Bash` a sandboxed shell whose only writable
location is a private scratch directory; the workspace stays read-only.
`[subagents] allow_web = true` (default false) gives a persona that names
`web_fetch`/`web_search` the parent's eligible web tools. See
[Opt-in read-only shell and web tools](SUBAGENTS.md#opt-in-read-only-shell-and-web-tools).

`[subagents] experimental_inherit_context` (default false) is an off-by-default spike: it lets a
`task` call pass `inherit_context: true` to give one read-only child a bounded, quoted transcript
of the parent conversation. See [Subagents](SUBAGENTS.md#experimental-inheriting-the-parent-conversation).

`[subagents] task_stagger_ms` (default 0, at most 5000) is a trial: the second and later
children of a call start that many milliseconds after the first so they can read its prompt
cache. See [Subagents](SUBAGENTS.md).

`[subagents] task_unverified_bytes` (default 6144, at most 16384) bounds the
raw text of a host-replaced child report that `/tasks result <id>` shows the
user (never the model). Persona frontmatter `contract: none` skips the report
contract entirely and returns the child's text verbatim.

`[subagents] evidence_max_records` (64), `evidence_max_record_bytes` (262144),
`evidence_max_child_bytes` (16777216) and `evidence_max_children` (64) bound
the host-recorded child evidence store; see
[Evidence handles](SUBAGENTS.md#evidence-handles) for ceilings and effects.

`[subagents] agent_memory = true` and `agent_hooks = true` (both default false; a project config
needs trust) enable a persona's `memory:` notes directory and `hooks:` frontmatter; see
[SUBAGENTS.md](SUBAGENTS.md#specialist-agent-types).

`[subagents] headless_exit_wait_secs` (default 300, at most 3600; `0` cancels at once) is how
long a headless run waits at exit for still-running background `task` jobs; see
[SUBAGENTS.md](SUBAGENTS.md).

`[subagents] task_resume_max_children` (default 16, at most 256) and
`task_resume_max_bytes` (default 8388608, at most 256 MiB) bound the in-memory
child conversations that `task {"resume": id}` can continue. A child over the
byte limit is reported with a `child not resumable` host note instead of an id,
and dropping the oldest child to stay within the count is reported too.

### Hook event parity

`PreCompact` observes an actual compaction before summarization. Its envelope has
`trigger` (`manual` or `auto`) and `custom_instructions` (nullable). A successful
compaction emits `SessionStart` with `source: "compact"`; a budget no-op does not.
`PermissionRequest` observes the exact tool name and input before its approval is
sent to the frontend, followed by a `Notification` with
`notification_type: "permission_prompt"`. These events run in the caller's
existing cancellable work scope. By default their output cannot approve a
request, change permission policy, or replace a tool result; the frontend
still owns the reply.

With `hooks_permission_decisions = true` (default `false`; a sensitive key that
needs trust when set locally) a `PermissionRequest` hook may answer the pending
approval: `{"hookSpecificOutput": {"hookEventName": "PermissionRequest",
"decision": {"behavior": "allow" | "deny", "message": "..."}}}` (or flat
`permissionDecision`), or exit 2 to deny. Deny wins over allow; `allow` answers
*once* and never records an allow-always grant; hook failures, timeouts and
silence fall through to the normal prompt. Deny rules are applied before an
approval is ever requested, so a hook cannot override them. Headless runs
(`-p`, `--loop`), which otherwise deny every approval request, also consult the
hook when this is enabled. A hook answer skips the `permission_prompt`
notification.

Project `.claude/settings.json` hook groups load alongside native project hook
settings. Each project binding still requires the existing exact trust approval;
headless runs skip unapproved or changed bindings unless the operator ran
`mini-agent hooks trust` or passes `--trust-project-hooks`. Project `disableAllHooks`
cannot turn off global or managed guards. No global Claude configuration is
implicitly imported.

A handler may omit `args` and put a quoted command line in `command` (for example
`"command": "echo 'two words'"`). This only tokenizes argv; it performs no shell
expansion. Name a shell explicitly when needed, or use separate `command` and
`args` fields for literal executable paths and arguments. Existing single-program
bindings retain their trust identity. Command strings are limited to 32 KiB and
128 words; malformed quoting and shell composition are rejected with redacted
errors.

JS broker permission notifications retain the parent invocation's existing work
scope when crossing the parent-local permission receiver. Hook subprocesses
remain part of that turn's cancellation and cleanup; no scope or hook context is
serialized into the worker protocol.

`running_input = "queue"` (default) queues ordinary Enter submissions while an
interactive turn runs. Use `"steer"` to deliver them at the next settled tool
boundary instead. `/steer <message>` explicitly steers regardless of this setting.
Several steers may wait (up to 64 KiB in total); the next settled tool batch delivers them in order, each as its own message.

The `background_tasks` status-line item (with `subagents`) shows the current
session’s active Task jobs and completed reports awaiting next-turn notice.
`/tasks` lists, reads, or cancels these jobs; `/jobs` remains the Shell-job view.

### Native web tools

Native `web_fetch` and `web_search` tools do not require JS or MCP. They can be
selected with `--tools web_fetch,web_search`, and `--no-tools` removes both.
`EXA_API_KEY` also supplies native Exa search. Without the key the native
`web_search` tool is not registered at all (the model never sees a tool that can
only fail); the keyless built-in Exa MCP server (`enable-exa-mcp`, default on)
remains available for search. Exa service charges are separate from model-usage
totals.

`web_search` accepts `query` plus optional `num_results` (1..=10, default 5),
`allowed_domains` or `blocked_domains` (bare domains, subdomains included, at
most 20; not both) and `recency` (`day`, `week`, `month`, `year`). The filters
are sent to Exa and also enforced on the returned URLs. Each result carries a
title (256 characters) and a snippet of at most 3,000 characters.
Provider-native hosted search (Anthropic `web_search_20250305` server tool,
OpenAI Responses `web_search`) is available only through the explicit opt-in
`hosted-web-search = true` (default `false`). It needs no `EXA_API_KEY`. When it
is on and the active model is Anthropic or OpenAI Responses, the main agent's
requests carry the hosted tool and the native Exa `web_search` function tool is
not registered (the names would collide). Other providers (Chat Completions,
OpenRouter, Gemini, Ollama, Copilot) are unchanged. Hosted tools run on the
provider side, so they bypass the per-call `web_search` network permission and
the native domain/recency parameters; the opt-in is the only approval. Optional
`hosted-web-search-allowed-domains` or `hosted-web-search-blocked-domains` (bare
domains, at most 20, not both) are sent as Anthropic `allowed_domains` /
`blocked_domains`; the OpenAI Responses tool takes `filters.allowed_domains`
only, so a block-list there withholds hosted search (fail closed) instead of
searching unfiltered; when the configured provider is OpenAI Responses and
`hosted-web-search` is on, startup prints a visible config warning for it.
`hosted-web-search-max-uses` (1..=50, default 5) sets the Anthropic per-request
search cap. Invalid filters, both lists, or an out-of-range cap are rejected at
config load (a fatal error in the user config and `--config` overrides, a startup
warning for an untrusted-values project config, which then withholds the hosted
tool) rather than only logged. The filters never enable
hosted search by themselves. The
setting is ignored when `web-search-provider = "off"`, when any `web_search`
deny rule exists (a `permission-deny` entry with or without patterns, `web_search
= "deny"`, a granular map such as `{ "*" = "deny" }` or one with any deny entry,
or the same in `permission-regex`; provider-hosted search cannot evaluate URL
patterns, so a partial deny withholds it entirely), when the startup permission
mode is `readonly`/`planwrite` (`--read-only`, `default_permission_mode`) and no
explicit `web_search` rule is set, or when `--no-tools`/`--tools` excludes `web_search`. Subagents and
auxiliary calls never receive the hosted tool. It is authority-sensitive, so an
untrusted project config cannot enable it.

| Key | Default | Meaning |
| --- | --- | --- |
| `web-fetch-origins` (`web_fetch_origins`) | omitted | Exact permitted HTTP(S) origins; omitted accepts any otherwise-safe public origin, an empty/invalid list denies all. This restriction does not grant permission. |
| `web-fetch-allow-http` (`web_fetch_allow_http`) | `false` | Permit plaintext HTTP to otherwise-safe public destinations. Private addresses remain denied. While `false`, an `http://` URL given to `web_fetch` is upgraded to `https://` and the output says so. |
| `web-fetch-local-origins` (`web_fetch_local_origins`) | omitted | **User config only**: a project layer cannot set it, even when trusted. Exact loopback or private origins `web_fetch` may reach, for example `["http://localhost:3000", "http://127.0.0.1:*"]` (`:*` is any port; no paths or credentials). Default is no local access: loopback, RFC1918, shared (100.64/10), link-local and metadata addresses are refused. A listed origin is still approved per origin in standard mode (the grant is the origin pattern), keeps `http://`, connects directly (never through an environment proxy), and admits only public, loopback and private addresses: 169.254.0.0/16 and Azure WireServer 168.63.129.16 stay denied. A redirect from another origin into a listed one is refused; only a same-origin redirect inside it is followed. `web-fetch-origins`, if set, still has to list the origin. The denial text names this setting and suggests `curl` through the shell tool when the sandbox allows it. |
| `web-search-provider` (`web_search_provider`) | `"exa"` | Fixed-endpoint Exa search, or `"off"` to omit the tool. Other provider names fail visibly before I/O. |
| `hosted-web-search` (`hosted_web_search`) | `false` | Opt in to the Anthropic or OpenAI Responses provider-hosted web search instead of native Exa. Bypasses per-call `web_search` permission; see above. |
| `hosted-web-search-allowed-domains` / `-blocked-domains` / `-max-uses` | omitted / omitted / `5` | Domain filters and the Anthropic `max_uses` cap for hosted search (see above). Authority-sensitive: need project trust. |
| `hosted-web-search-cost-per-1k` (`hosted_web_search_cost_per_1k`) | `10` | USD per 1,000 provider-hosted searches, counted into the session cost, `/cost`, the spend ledger and `--max-budget-usd` (0..=100000). Anthropic's published price is $10 per 1,000; OpenAI bills `web_search` per call. Authority-sensitive: needs project trust, so a project cannot zero the fee. |
| `web-fetch-timeout-secs` (`web_fetch_timeout_secs`) | `30` | Total `web_fetch` network deadline in seconds, spanning DNS, redirects and body; it is paused while an approval prompt is open (the prompt has its own 10-minute bound and then reports that the approval expired). After a prompt that stayed open over 3 s the destination is resolved again and the user is asked again only if the address set changed. Clamped to 1..=300. The idle gap allowed between body reads is half of it (at least 3 s). `web_search` keeps its fixed 10 s network deadline. |

These are authority-sensitive project config keys and require existing project
trust. They are independent of `js-fetch-origins`/`js-fetch-allow-http`; changing
native web settings does not widen the JS broker's grant or worker authority.

Proxies: native `web_fetch`, `web_search` and the JS `fetch()` broker honour
`HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` (and lowercase forms; `http`, `https`, `socks5` and `socks5h` proxy
URLs; a set but unusable value such as `socks4://...` or an unparsable one makes the web call fail closed with a message naming the variable, never a silent direct connection, unless `NO_PROXY` or loopback exempts the destination) with `NO_PROXY` exclusions (`*`, host or `.domain` suffix, `host:port`,
IPv4 and IPv6 CIDR). `socks5h://` resolves names on the proxy, like an HTTP proxy (name screening below applies); `socks5://` receives an address that mini-agent resolved, validated and pinned itself, exactly as for a direct connection. Loopback and `localhost` destinations never use a proxy. Trade-off:
the proxy resolves DNS names itself, so for a proxied name there is no local
resolution, no address pinning and no private-address check on the answer; the
approval key then reads `destinations=[via-proxy]`. mini-agent instead refuses
`localhost`, single-label names and `.local`/`.localhost`/`.localdomain`/
`.internal`/`.lan`/`.home.arpa`/`.intranet` names (a trailing root dot such as `localhost.` is ignored) before any request, still
validates IP literals, and re-applies origin policy, approval, redirect checks and
body/time bounds on every hop; what a proxied public name may reach is then the
proxy's policy. The native connect timeout is a third of `web-fetch-timeout-secs`
(at least 3 s, at most the total), so raising the deadline raises it too; JS
`fetch()` keeps 3 s.

`web_fetch` sends `Accept: text/markdown, text/html;q=0.9, text/plain;q=0.8, */*;q=0.5`, converts HTML to Markdown (line breaks inside elements are whitespace; the HTML 4 named entities are decoded once), and prefers the page's `<main>`/`role="main"` subtree, then `<article>`, then the page without nav/aside/header/footer/form blocks; a one-line note says chrome was skipped, and a nearly empty reduced result falls back to the whole page. The optional `prompt` calls no model: on a converted page longer than 50,000 characters its terms score the page's heading-delimited sections (by occurrences, with a heading bonus) and the best-matching sections are returned first within the budget, after a table of headings with line numbers of the full text saved to the session spill; the result states that a local prompt match was used. Without a prompt, or when the page fits or nothing matches, the first 50,000 characters are returned unchanged.

A `#fragment` on a native `web_fetch` URL (or a redirect target) is dropped, since
fragments are never sent to servers; the tool output notes it. The JS `fetch()`
broker still refuses fragments.

A deny on any of `write`, `edit` or `notebook_edit` (config, `--deny`, project
layers, managed policy) applies to all three; an `ask` on one also prompts for
its siblings. An `allow` on one never widens the others. Deny globs for the
URL-shaped tools (`js/fetch`, `web_fetch`, `web_search`) widen every `*` to `**`,
so `https://host/*` denies deeper paths.

Native network permission keys are `web_fetch` and `web_search`. They accept
simple allow/ask/deny values or granular glob/regex rules, and the existing
`permission-allow`, `permission-ask` and `permission-deny` maps also accept them.
The input is a normalized URL followed by ` destinations=[IP:port,...]`. For
example, this permits native retrieval from one origin while keeping other
network destinations interactive:

```toml
web-fetch-origins = ["https://docs.rs"]
[permission.web_fetch]
"https://docs.rs/**" = "allow"
```

`--dangerously-skip-permissions` disables ordinary native web permission checks
through the same explicit operator contract as other native tools. Mandatory
financial admission, concurrency and all network-safety bounds remain active.

No configuration or interactive approval bypasses private-address validation,
DNS pinning, redirect checks, body bounds or the overall deadline. Search secrets
are scoped only to the fixed Exa endpoint; no key or endpoint tool argument is
accepted. Page/snippet text is literal untrusted context, not an execution or
permission source. Optional fetch `prompt` does not invoke a summarizing model.

### Next-delegation subagent limits

`subagent_context_window` defaults to the known child model capacity, up to
1048576 estimated input+reserved output tokens, or 131072 for unknown models.
Leave it unset for automatic sizing; an explicit cap is still constrained by
known model capacity. `subagent_max_tokens` (32000 response tokens),
`task_max_report_bytes` (32768 bytes),
`task_report_repair_max_tokens` (8192 response tokens), and
`task_report_repair_max_cost_units` (65536 weighted usage units) are separate
from the main session's context pin and dollar budget. `/config` persists these
and the existing task turn/prompt/aggregate/cost/deadline settings
and applies effective changes to the next delegation, preserving current child
snapshots and higher layer/CLI precedence. `--config key=value` provides the same
startup overrides. See [Editable child sizing](SUBAGENTS.md#editable-child-sizing)
for provider/parent ceilings, estimated context admission and repair behavior.

`task_cost_weighting`, `task_cost_weights`, and `task_cost_overrides` are also
live next-delegation settings. `/config task_cost_weighting "fixed"` selects
fixed weights, while `/config task_cost_weights { input = 1.0, output = 5.0 }`
sets a typed inline table. JSON configuration files use the corresponding
object form; `/config` and `--config` values remain literal TOML. Values are parsed and validated as a complete candidate: invalid modes, unknown fields,
non-finite/negative weights and blank aliases are rejected without partially
updating installed settings. Higher configuration layers retain precedence;
active children keep their captured metadata and policy. The settings view
shows resolved global mode/weight defaults and configured alias overrides,
without provider credentials. Automatic mode may derive different effective
weights from the selected model's metadata at admission.

Work accounting is separate from actual USD accounting. Direct OpenAI,
Anthropic, Gemini and OpenRouter routes use known selected-model metadata;
opaque LiteLLM/vLLM/corporate aliases require explicit matching quick-model
pricing or fixed weights. A zero/free dollar price still consumes work using
the fallback policy. Missing usage reserves weighted full prepared input and
output; cache/reasoning categories are counted once. See
[Model-aware task work accounting](SUBAGENTS.md#model-aware-task-work-accounting)
for default ratios, exact alias overrides, usage fallbacks and official sources.

`task_max_concurrency` remains editable but restart-required because the session's
foreground/background child pool retains a fixed semaphore. Changing its saved
value does not resize live concurrency or interrupt admitted children.
