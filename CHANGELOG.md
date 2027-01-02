# Changelog

Notable changes to mini-agent are documented in this file. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.13.1] - 2027-01-02

### Security

- Replaced the provider event-stream decoder affected by RUSTSEC-2026-0733. Streams starting with a UTF-8 byte order mark now retain the first event even when the mark spans network chunks.
- Updated the VS Code extension’s build dependencies to clear npm audit findings.

### Fixed

- JavaScript `call_tool` no longer waits on its own script until the step times out. Nested calls keep the script's exclusive access through hooks and permission prompts. Scripts can poll, wait for and list background jobs. They cannot stop jobs or send terminal input.
- Saving YAML or JSON settings preserves unrelated nested keys. A deferred session save no longer discards the following turn's recovery journal. Rule path patterns preserve commas inside glob character classes.
- Typing during a share or unshare request no longer cancels it. A delayed reply cannot overwrite another session's share ID. New forks start unshared. Wrapping and clipping keep joined emoji intact.
- Grep recognizes first-line matches in files with a UTF-8 byte order mark. File searches report incomplete results when directories cannot be read. Files written with a UTF-8 byte order mark can be overwritten without an extra read.
- Short shell output limits preserve exit status and sandbox warnings.
- A stalled error response body no longer indefinitely delays provider retries. The client retains the HTTP status and retry hint. `/cost` stops warning about a low balance when its provider reset time passes.
- Python and TypeScript clients treat leading dashes in prompts as text, reject blank queries and report premature exit before a result. VS Code checks attachment support before sending the first prompt and shares ACP session creation between chat and command discovery.

## [1.13.0] - 2026-12-28

### Added

- Full builds include advisor support. Consultations remain off until enabled. Lite builds omit the feature.
- Configure automatic escalation with `[advisor].failure_threshold`, `--advisor-failure-threshold` or `/advisor failure-threshold`. Set the threshold to zero to keep only model-initiated consultations.

### Changed

- With the advisor enabled, the agent handles routine edits itself and can ask for help with difficult decisions. By default, three consecutive failed tool rounds trigger one automatic consultation per streak. Explicit and automatic calls share the same allowance.

## [1.12.6] - 2026-12-28

### Fixed

- Chat history stays bounded across repeated reads and appends. Recovery preserves valid entries and backs up the original bytes when an interrupted write splits a UTF-8 character.
- Prompt wrapping, clicks, word navigation and Vim motions keep joined emoji and composed letters together. Ctrl+R searches now match leading slashes literally.
- Character-window reads check for binary content before returning text. Converting a notebook cell to code removes incompatible attachments.
- Completed subagent batches flush resumable histories before returning. Learned-skill retrieval can select a smaller variant when the highest-ranked match exceeds the budget.
- Retries prefer the reset time of a confirmed exhausted rate limit. Cost reports omit malformed reset times. Startup rejects incomplete key-command output after a read error.
- The Python and TypeScript clients skip malformed stream records and continue delivering valid messages. VS Code now shows slash commands advertised before the session opens.
- Streaming grep counts each byte once, preserves carriage returns at EOF and reports lines above its 1 MiB matching limit as unsearched.
- Shell output reads join the log and retained tail when they cover the requested range. Transcript search and folding account for the notice above retained rows.
- Custom output prices are preserved for long-context requests. Oversized model cache files fall back to the embedded catalog.
- MCP tool discovery uses the replacement connection after reconnecting. Lookups wait for active catalogue refreshes. Cancelled refreshes can retry without losing the previous listing.
- Headless JSON totals include advisor usage at the advisor model’s own rates when the optional advisor feature is enabled.
- Client control requests release resources after timeouts and broken pipes. Invalid UTF-8 records no longer stop Python message delivery.

### Performance

- Streamed assistant text and shell output avoid repeated copying of large buffers. The TypeScript client drains queued messages in linear time and VS Code batches transcript redraws.
- History search sorts only the displayed matches. Session preflight, journaling, feed layout and ACP replay avoid redundant work on long histories.
- Model lookups use a sorted index. MCP discovery stops encoding metadata once its budget is exhausted.

### Changed

- Refreshed OpenRouter model IDs and output limits.
- Release archives and installers can now be built and tested on main, then verified and published from the same commit after tagging.

### Release and test fixes

- Release-tag CI can accept exact-commit evidence made before the tag: a complete successful main push run plus a successful `release-gates` dispatch run of the native Phase 6 gates, both within 24 hours. The tag run then skips the work they cover and still runs formatting and fresh dependency advisories; without complete evidence it runs everything as before (mini-agent-j39yd).

## [1.12.5] - 2026-12-22

### Security

- The JavaScript tool and learned skills now run on QuickJS-ng 0.18.0 through rquickjs 0.15. This fixes use-after-free bugs in the previously bundled engine (RUSTSEC-2026-0709).

### Changed

- JavaScript code can no longer catch an out-of-memory or interrupt error and continue. The run stops and reports the failure.
- In JavaScript code, a regular expression such as `/\w+/` that matches a single run of more than about a million characters can now reach the 64 MiB memory limit. Use a bounded repeat such as `{1,16384}` for very long input. `scan_secrets` already does.
- Column numbers in JavaScript error locations can differ slightly from earlier versions.
- The bundled model list and prices are current as of 2026-12-22.

## [1.12.4] - 2026-12-20

### Added

- Use `/agent herdr` to coordinate subagents from the main TUI. The persona assigns scoped work, follows up with interactive Herdr workers, and checks their results.
- Herdr now shows when mini-agent is working, idle, or waiting for input. Herdr Core distinguishes permission requests from questions. No configuration is needed, and exiting the TUI clears the status.

## [1.12.3] - 2026-12-18

### Post-release source update (2026-12-20)

- The mini-agent TUI now reports idle, working, and blocked states to Herdr automatically. Herdr Core can distinguish approval requests from questions. This change is available in source builds after the v1.12.3 tag. The original v1.12.3 downloads do not include it.

### Fixed

- Slash command suggestions stay visible while an agent is working. Pausing on a partial command such as `/mod` no longer causes the transcript to flash through the list. The spinner continues to update while the agent waits for a response.

## [1.12.2] - 2026-12-18

This release includes the changes since v1.10.4, the previous public release. The
v1.12.1 tag was never published as a GitHub release. Its
[full changelog](https://github.com/sebahrens/mini-agent/blob/v1.12.1/CHANGELOG.md#1121---2026-12-18)
records the intervening changes.

### Highlights

- ChatGPT sign-in and provider routes for Bedrock, Vertex, Azure, and Copilot expand model access. OpenAI and Azure Responses preserve optional function arguments. Copilot Codex accepts null for unused `read` and `grep` arguments while retaining strict schemas. An empty `grep` include leaves the search unfiltered.
- Parent agents receive a host notice when a delegated read fails. Successful delegated evidence remains available through `task_evidence`.
- macOS 27 supports the contained JavaScript tool and learned skills. Windows on ARM has a native MSI and a bundled ARM64 VS Code extension candidate.
- `mini-agent update --prerelease` follows preview builds on demand. Stable is the default, and both channels verify checksums and build provenance.
- The dependency lock includes patched `serde_json` and replaces yanked Serde versions.

### Release and test fixes

- Windows MSI tests now verify that a fresh shell can resolve the installed executable from the persisted PATH and that uninstall removes the PATH entry. CI and the release workflow use the same checks.
- Release-tag CI can reuse a recent, complete test or Clippy matrix from a successful main push for the exact tagged commit. It reruns a matrix when evidence is unavailable and still runs fresh native containment and dependency checks.
- PTY regression fixtures wait for the terminal to be ready before sending input, avoiding startup races in the shell tests.

## [1.12.1] - 2026-12-18

This release includes the changes since v1.10.4. The full entry is in the tagged [changelog](https://github.com/sebahrens/mini-agent/blob/v1.12.1/CHANGELOG.md#1121---2026-12-18).

- OpenAI and Azure Responses preserve optional function arguments. Copilot Codex keeps strict tool schemas and permits null for unused `read` and `grep` arguments. An empty `grep` include now leaves the file search unfiltered.
- Parent agents see a host-generated notice when delegated reads fail. Successful evidence remains available through `task_evidence`.
- ChatGPT login and the Bedrock, Vertex, Azure, and Copilot provider routes are available. See the configuration guide for supported authentication and endpoint settings.
- macOS 27 has validated JS worker and learned-skill containment. Windows on ARM has native MSI and VSIX candidates.
- `mini-agent update --prerelease` opts into release candidates. Stable remains the default, and the updater verifies the same checksums and provenance on both channels.
- The release dependency lock uses patched `serde_json` and replaces the yanked Serde versions.

<!-- end of GitHub release notes -->

### Added

- macOS 27: the contained `js` tool and learned skills are available. macOS 27 joins the validated Seatbelt majors after the production-binary containment matrix, the native containment test and the named-FIFO regression passed on 27.2.1; assurance stays `DeprecatedBestEffort` and other majors stay unavailable (mini-agent-srs86).
- Windows on ARM now has a native `mini-agent-windows-arm64.msi` (WiX, with the bundled `win32-arm64` VSIX), a `win32-arm64` VSIX candidate and a winget `arm64` installer entry; `MSI_SHA256SUMS` lists both MSIs (w4-arm64).

### Fixed

- A debug build no longer exits with `attempt to subtract with overflow` when it compacts a long session that holds a whole-workspace snapshot from a summarized turn (mini-agent-mcdkc). Release builds computed and discarded the value.
- Windows: a slow child started through the guarded output helper (for example PowerShell on a loaded ARM64 host) no longer holds the process-creation lock for its whole lifetime, which had made the git tool's `stage` and `commit` fail with "guarded Git startup repository/cache roots cannot be retained"; the lock is held only across the spawn. The two repository-root queries now run one after another, and a missing managed hooks file no longer costs a PowerShell ACL probe at startup (w4-arm64).

- On Windows, `/rewind` Restore workspace now works: whole-workspace snapshots use the handle-bound checked primitives, never follow junctions or symbolic links, and refuse the whole restore (nothing changed) when a file is held open by another program or a case-only rename makes the plan ambiguous (mini-agent-rb4w2).
- An interrupt (TUI and headless) says explicitly that the goal stays active and names `/goal pause` / `--goal-resume`; a state test pins that an interrupt after a completed tool call keeps the turn and adds the host "cut off" notice (mini-agent-27kzu).
- Headless `!cmd` no longer enters the TUI input history; argument pickers say "enter to fill, enter again to run" and the two-step Enter is documented as the contract (mini-agent-x4a6f).
- The budget preflight refusal is no longer skipped in the unit-test binary: a per-run switch replaces the `cfg!(test)` bypass, and `MINI_AGENT_BUDGET_PREFLIGHT=0` still turns it off (mini-agent-bnynh).
- `--stream-json-schema claude` text messages carry the provider's `stop_reason` (null only when the provider gave none); an interrupted OpenRouter stream's estimated ledger row is replaced by the generation endpoint's counts when it answers within 3 seconds (mini-agent-qqknv).
- Project instruction files from a workspace whose project config is not trusted are framed as reference-only data again; trusted workspaces keep the standing-instructions framing, and the global `AGENTS.md` is authoritative either way (mini-agent-dqk7m).
- Windows sandbox: the git tool's `stash_push` and `cherry_pick` no longer fail with "could not open '/dev/null'" (its sub-commands now resolve the bundled Git instead of a host Git), local-path `git fetch`, `push`, `ls-remote` and `clone` work inside the workspace or a granted root (patched Git runs `upload-pack` directly and copies local clones), the cmd.exe shell resolves `git` to the bundled Git, and PowerShell `Remove-Item`, `Move-Item`, `Copy-Item` and `Rename-Item` accept relative paths (mini-agent-0u8xx, mini-agent-sx03f, mini-agent-yw0hu, mini-agent-95p8e).
- Windows sandbox: the failure note (also for an interpreter started by the `py` launcher) and `--doctor` give the exact `windows-appcontainer-read-roots` recipe for a host interpreter that cannot run; the automatic toolchain grant stays opt-in (mini-agent-lt1pu).
- `--mcp-server` runs with a progress token send `notifications/progress` at each tool call start and finish and each model turn, not only a heartbeat (mini-agent-1ptzh).
- A permission denial from a stream-json, MCP elicitation or ACP client now reads "denied by the client"; an unanswered MCP elicitation is refused early enough for the run to save its session before `--mcp-server-timeout`; a second ACP TCP peer reads a "busy" line instead of waiting silently (mini-agent-mt2f2).
- An interrupted stream's ledger row is flagged `estimated`, and the exit summary names the estimated tokens so its totals match the charged cost; a capped run refuses a request whose prompt alone exceeds the remaining budget before sending it, with exit code 4 (mini-agent-4zov7, mini-agent-qpci0).
- A stream-json control `updatedInput` that fails the tool's schema now denies the call and emits an `input_error`; a valid rewrite prefixes the tool result with a note giving the effective arguments (mini-agent-6wtc2; adds `ToolExecutionResult::with_model_output_prefix` to the vendored rig-core).
- `--stream-json-schema claude` assistant messages carry the response's reported `usage` (mini-agent-s940q).
- Failed shell commands whose output shows a refused or cut connection (curl `Failed to connect`, LibreSSL `SSL_ERROR_SYSCALL`) are attributed to the sandbox's denied network, and the note names `--sandbox-network allow` (mini-agent-h8uk3).
- A failed hashedit lets the re-read it asks for through the repeated-read guard, and restarted goal/loop rounds clear the guard because their earlier tool results are gone (mini-agent-5zdmu, mini-agent-hs2tc).
- A compaction summary cut off at the output cap (reasoning tokens count toward it) is retried once with a four times larger cap before it is accepted, and an empty reasoning-only response now reports why (mini-agent-h3ay0).
- Compaction on the OpenRouter route forks the conversation's own request so the provider prompt cache can serve the prefix, as Anthropic and OpenAI already did (mini-agent-csng7).
- A custom command directory with more than 128 files loads the first 128 in name order and one notice names the directory and the skipped count, instead of dropping the whole layer (mini-agent-jd6h1).

### Added

- `task` takes a per-call `contract` (`report` | `plain`) and an optional `label` (call and brief) shown first in approvals, `/tasks` and the TUI line (mini-agent-dzg3n, mini-agent-ap45a).
- `[subagents] task_timeout_secs` is now each child's own window from its start, with a larger whole-call ceiling; a child past its window gets a tool-free write-up turn marked `[partial: child deadline ...]` (mini-agent-ss239).
- A child that failed after doing work is resumable and its failure line carries the resume id (mini-agent-uw0xl).
- Stream-json output carries `subagent_started` and `subagent_tool_call` records tagged with `parent_tool_use_id` for foreground children (mini-agent-zdcj5).
- Headless results add `subagent_delegation` telemetry (contract pass, repair, host replacement, stop reason, turns, tokens, cost units, cache-prefix check) and `scripts/delegation_eval.py` runs a delegated-versus-direct lane (mini-agent-964ao, mini-agent-i8emv).
- Trials, off by default: `[subagents] task_stagger_ms` (mini-agent-i8emv) and `experimental_inherit_context` with `inherit_context: true` (mini-agent-wevbz).
- A write child's environment block carries its branch and a short `git status` (mini-agent-irrra).
- Esc interrupts a running turn when no picker, prompt, selection or Vim editor owns it, and the status line shows `esc to interrupt` (`ctrl+c to interrupt` in Vim mode) (mini-agent-z8nnm).
- Task briefs take optional `context`, `known` and `done_when`; file hints are annotated with `exists, N lines` or `not found`; parallel children are told what their siblings are doing; worktree children are told their base commit and whether the parent checkout was dirty; every child gets an environment block (mini-agent-2u1w0, 2jysx, qp3od, kzzul, irrra).
- Persona frontmatter `instructions: false` / `architecture: false` omits the instruction overlay or architecture text from that persona's children (mini-agent-l4lqw).
- The task tool text and system-prompt bullet now tell the parent what the child cannot see and what a brief must contain (mini-agent-37gvy).
- On Windows, editing by absolute path, `retire_relative_expecting` and `/rewind` file restore use the same handle-bound checked replacement as relative edits (writers excluded, identity and content verified on the moved handle); whole-workspace snapshots stay Unix-only (mini-agent-o0inu, mini-agent-jrmvp).
- Windows ARM64: `ci.yml` compiles the default-feature suite natively on `windows-11-arm`, the Scoop manifest gains an `arm64` entry, the ARM64 build ships as an archive only (no MSI or VSIX yet), and the update asset table names the ARM64 archive (mini-agent-nvnkx.143).
- Windows ARM64: the guarded Git runtime now builds natively for `aarch64-pc-windows-msvc` from the MSYS2 CLANGARM64 repository (clang), and the release workflow builds and smoke-tests the ARM64 zip archives; the MSYS2 package sync retries with backoff, syncs only the needed repositories, and a prepared Windows runtime is reused from the Actions cache for unchanged pinned inputs (mini-agent-ms27x, mini-agent-nvnkx.143).
- `compact_size_fraction` (default 0.75; `0` disables) starts automatic compaction, between turns and at tool-batch boundaries, when the encoded session nears the 32 MiB save ceiling, so image-heavy sessions compact before saving stops (mini-agent-fmmhs).
- TUI compaction on the session model over Anthropic or OpenAI forks the conversation's own request (same system prompt, tools and prefix, tools disabled) so the summary reads the prompt cache; other routes, a `compaction_model`, sessions with images or native replay history keep the text summarizer (mini-agent-o2nut).
- `--stream-json-schema claude` partial streams now frame `message_start`/`content_block_start`/`content_block_stop`/`message_delta`/`message_stop` with per-block indexes; turn-budget exhaustion reports `error_max_turns`; results carry `uuid`, `duration_api_ms` and `permission_denials`, and records a `uuid` (mini-agent-5ux7e).
- Headless JSON and stream-json `result` records carry `duration_ms`, `num_turns`, `is_error` and `total_cost_usd` (alongside `cost`) (mini-agent-494ld).
- `--stream-json-schema claude` (opt-in; default output unchanged) emits Claude Code SDK-shaped `assistant`, `user`, `stream_event` and `result` messages for `-p --output stream-json`, with a mapping table in GET_STARTED.md (mini-agent-wfso7).
- Persona frontmatter `background: true` (delegations detach as background tasks), `memory: user|project|local` (private notes directory injected at start and writable through an `agent_memory` tool) and `hooks:` (scoped to the child's tool calls) are now implemented; memory and hooks are opt-in via `[subagents] agent_memory` / `agent_hooks` (mini-agent-scu2y).
- Skills run with `/<name> args` now substitute `$ARGUMENTS`, `$ARGUMENTS[N]`, `$N` and `${CLAUDE_SKILL_DIR}`, rewrite ``!`cmd` `` spans into shell-tool instructions (`skills_shell_placeholders`), and honour `context: fork` with `agent:` by delegating the body to one `task` child (mini-agent-h7wxv).
- Skill frontmatter `model` (forked skills; the `task` tool takes a per-call `model` limited to configured `[quick_models]` aliases and never overrides a persona-pinned model) and `paths` (automatic selection only when the request names a matching file); `effort` and `hooks` now report a reason (mini-agent-h7wxv).
- `install.sh --uninstall` removes the binary and its `share/doc/mini-agent` directory (mini-agent-nvnkx.356).
- `$CLAUDE_PROJECT_DIR`/`$MINI_AGENT_PROJECT_DIR` prefixes in hook `command`/args are expanded at launch and `CLAUDE_PROJECT_DIR` is exported to hooks; a Claude-style command string with shell operators skips only that handler instead of the whole file (mini-agent-nvnkx.181).
- `--trust-project-hooks` (env `MINI_AGENT_TRUST_PROJECT_HOOKS`) and `mini-agent hooks trust [--list|--yes]` let headless and CI runs approve project hooks; skipped bindings now raise a startup notice (mini-agent-nvnkx.179).
- Brokered JS `writeFile`, `fetch` and `spawn` effects run PreToolUse hooks as `write`, `web_fetch` and `bash` (spawn also still as `js_spawn`), and PostToolUse/PostToolUseFailure after they settle (mini-agent-nvnkx.335).
- Custom commands load `~/.claude/commands` (below `<config_dir>/commands`; `claude_user_commands = false` opts out) and nested namespaces up to four levels (`team/frontend/review.md` is `/team:frontend:review`); other frontmatter keys are ignored with a `/help` notice instead of rejecting the file (mini-agent-nvnkx.78, .82, .77).
- Inline ``!`command` `` in custom commands runs in the interactive session only after the ordinary shell permission rules allow every span (deny refuses; an approval-needing span refuses and is named), through the sandboxed user-shell path, output spliced in as fenced untrusted data capped at 32 KiB; headless and ACP fail closed (mini-agent-nvnkx.144).
- `AGENTS.md`/`CLAUDE.md` from the enclosing git repository root and the directories down to the launch directory load by default (outermost first, inert text under the context budget; `repo_root_instruction_files = false` turns it off), `/reload` re-reads instruction files, and a submit after an edit prints one notice naming the changed file (mini-agent-nvnkx.231, .219).
- `/resume`, `/status`, `/usage`, `/agents`, `/todos` and `/plan` dispatch to their mini-agent equivalents, `/add-dir` and friends print a pointer, and an unknown command suggests the closest name; custom commands of the same name win (mini-agent-nvnkx.131).
- `/context` reports each row as a share of the window with `Free space` and `Until auto-compaction`, falls back to the last tool-definition estimate (labelled) when the live lookup is slow, and moves calibration notes behind `/context verbose` (mini-agent-nvnkx.296).
- Added: a file the agent just created or overwrote with `write` can be overwritten again without a read; an external change, a formatter rewrite or an editor-held write still requires one (mini-agent-nvnkx.24).
- Added: `todo_write` items may omit `priority` (default `medium`) (mini-agent-nvnkx.31).
- Added: `ask_user_question` allows three question batches per user turn, one at a time, and reports the remaining budget; a batch that never reached the user is not charged (mini-agent-nvnkx.30).
- Added: edit/write diff previews carry a line-number gutter (old line for deletions, new line otherwise); stored previews without numbers render as before (mini-agent-nvnkx.257, intra-line highlighting not yet).
- Added: replacing a file keeps its group and extended attributes (ACLs on Linux) and tells the model when other hard links keep the previous content (mini-agent-nvnkx.193).
- Added: a failed format-after-edit command reports its exit status or signal to the model, logs and notifies the user with a stderr tail once per extension, and is skipped after three consecutive failures (mini-agent-nvnkx.246).
- ChatGPT sign-in accepts a pasted `http://127.0.0.1:PORT/auth/callback?...` address on stdin (`--login openai`), a fixed `MINI_AGENT_LOGIN_PORT` for SSH forwarding, and waits 10 minutes instead of 3 (mini-agent-nvnkx.201).
- `/logout openai all` and `--logout openai --login-account all|N` revoke and clear every (or one numbered) ChatGPT registration under one lock; plain logout reports how many others stay signed in (mini-agent-nvnkx.206).
- A custom provider on a loopback `base_url` (LM Studio, llama.cpp, vLLM) needs no API key and sends no `Authorization` header; `api_keys.<name> = "none"` declares any other route keyless; CONFIG.md gains a local-server recipe (mini-agent-nvnkx.41).
- Bedrock resolves its region from the selected AWS profile in `~/.aws/config` when `AWS_REGION`/`AWS_DEFAULT_REGION` are unset (mini-agent-nvnkx.313).
- `read` with `visual:true` attaches the selected PDF pages as page images or a native document block even when they have a text layer, and text pages that also paint images now say so with the exact `visual:true` call to see them (mini-agent-nvnkx.236).
- `read` returns PNG and JPEG outputs of notebook cells in the selected window as image blocks (at most 4, mapped by `image N = cell C output O`) when the model accepts images; other outputs and text-only models keep the mime label (mini-agent-nvnkx.240).
- `/cost` prints a `Rate limits` section from the latest successful responses (`anthropic-ratelimit-*`, `x-ratelimit-*`, `x-codex-*` plan windows) and warns when a bucket drops below 10% (mini-agent-nvnkx.45).
- Headless results report delegated `task` children: their usage is included in `usage` and `total_cost_usd`, and a `subagent_usage` array lists one row per child (children are priced at the session model's rates) (mini-agent-nvnkx.151).
- OpenRouter: the cost OpenRouter bills per response (`usage.cost`, requested with `usage.include`) is used for spend, `/cost` and headless `total_cost_usd` ahead of the price table, with no catalog needed (mini-agent-nvnkx.203).
- OpenRouter non-Claude models are pinned to the upstream host that served their first response (`provider.order`, fallbacks allowed) so implicit prompt caches survive; `openrouter_pin_provider = false` turns it off (mini-agent-nvnkx.202).
- `/effort` and `/reasoning` map to OpenRouter's unified `reasoning` object for every non-Claude model, to Ollama's `think`, and to `reasoning_effort` for Claude and Gemini ids on Copilot (mini-agent-nvnkx.34).
- Unlisted official-looking Claude ids newer than a listed sibling (for example `claude-fable-5-2`) inherit that sibling's context window, output limit and prices, with a startup notice (mini-agent-nvnkx.36).
- `scripts/check_catalog_age.py` fails a release when `data/models.generated` is older than 45 days (mini-agent-nvnkx.36).
- `web-fetch-local-origins` (user config only; project layers are ignored) lists exact loopback or private origins (`http://localhost:3000`, `http://127.0.0.1:*`) that `web_fetch` may reach after the usual per-origin approval, keeping `http://` for them; a redirect from another origin into one is refused, and link-local/cloud-metadata ranges (169.254.0.0/16, Azure WireServer 168.63.129.16) stay denied. The denial text now names the setting (mini-agent-nvnkx.245).
- `socks5://` and `socks5h://` proxies in `ALL_PROXY`/`HTTPS_PROXY`/`HTTP_PROXY` now work for `web_fetch`, `web_search` and JS `fetch()` (`socks5h` resolves on the proxy and is screened by name; `socks5` resolves locally and is validated and pinned like a direct connection); socks4 and unparsable values still fail closed, and `NO_PROXY` accepts IPv6 CIDR entries (mini-agent-nvnkx.244).
- `web_fetch` prefers the page's `<main>`/`role=main` (else `<article>`, else the page minus nav/aside/header/footer/form) with a one-line note, falling back to the whole page when the result is nearly empty, and sends `Accept: text/markdown, text/html;q=0.9, ...` (mini-agent-nvnkx.27).
- `web_fetch`'s `prompt` now ranks the sections of a page longer than 50,000 characters by term overlap (no model call) and returns the best matches first, with a table of headings and spill line numbers; the result says so (mini-agent-nvnkx.26).
- `/sandbox network <deny|allowlist|allow>` and `--sandbox-network` change the shell network policy for the session (never saved, bounded by a managed `max_network`/`allowed_hosts` ceiling) (mini-agent-nvnkx.70).
- With `sandbox-network = "allowlist"` the proxy keeps a bounded log of refused hosts: the shell tool ends a command's result (foreground, background job or deadline) with `[sandbox network: blocked host:port (reason)]`, each refusal is logged at info level and `/sandbox` lists recent ones (mini-agent-nvnkx.186).
- `--mcp-config <FILE|JSON>` (repeatable) and `--strict-mcp-config` give one run its own MCP servers: definitions use the `.mcp.json` shape, are operator-supplied (no project trust prompt, `CLI --config` origin, managed policy still applies), and strict mode drops every other server (mini-agent-nvnkx.142).
- `--permission-mode <standard|restrictive|readonly|guarded|yolo>` and the Claude Code spellings `--max-turns`, `--allowed-tools`/`--allowedTools` and `--disallowed-tools`/`--disallowedTools` (mini-agent-nvnkx.103).
- Headless results (native and `--stream-json-schema claude`) list refused tool calls in `permission_denials` (tool, input, reason; bounded, with `permission_denials_truncated`), replacing the always-empty list (mini-agent-nvnkx.100).
- An exhausted `--max-agent-turns` reports stop reason `max_turns` and exits 3, and an exhausted budget exits 4, classified from typed errors rather than message text (mini-agent-nvnkx.101).
- stream-json input accepts an image-only user message (mini-agent-nvnkx.248).
- `mini-agent trust [--list|--yes|--revoke <path>]` and `--trust-project-config` (env `MINI_AGENT_TRUST_PROJECT_CONFIG`) approve a project config for CI and containers; approvals bind to the sensitive keys only, so comment and benign edits keep them, and the ignored-key note and the stream-json init record name the keys (mini-agent-nvnkx.345).
- `terminal_notify` accepts `bell` and `auto` (terminal-aware, tmux passthrough), stays quiet while the terminal reports focus, and `terminal_notify_min_secs` (default 10) suppresses short "turn finished" notices (mini-agent-nvnkx.93).
- `--print-config` shows a `Managed policy` section and labels policy-decided keys `managed policy`; policy clamps are printed at startup (mini-agent-nvnkx.348, .349).
- The TUI falls back to 256 or 16 colours unless `COLORTERM`/`TERM`/`TERM_PROGRAM` show truecolor; `/doctor` shows the detected depth (mini-agent-nvnkx.252).
- Setup wizard: `D` cycles the default provider/model among providers with a key or login, `T` checks a typed key with a model listing, and first run selects the one provider that has a credential (mini-agent-nvnkx.223, .224).
- Unknown-key warnings now cover `[goal]`, `[lsp]`, `[colors]`, `[chain]`, `[statusline]` and `[embedding]`, with field lists taken from the structs (mini-agent-nvnkx.99).
- JS `list_dir`, `glob` and `grep` accept `{include_ignored}` and return an `ignored` count; `list_dir` lists symlinks as `kind: 'symlink'` (mini-agent-nvnkx.324).
- JS `spawn(program, args, {cwd, env, stdin, timeout_ms})` runs in a workspace subdirectory, with validated extra environment variables and bounded stdin, and reports `signal` (mini-agent-nvnkx.328).
- JS `csv_parse` takes `{delimiter}` and rejects unknown options; `console.info`/`console.debug` are logged as `[console.log]` records (mini-agent-nvnkx.330, mini-agent-nvnkx.325).
- Saved sessions carry `session_format` and `written_by`; a build refuses a file written by a newer format with a "saved by a newer mini-agent" message (not as corruption), and top-level fields it does not know are written back unchanged (mini-agent-nvnkx.214).
- Native refusal messages name a way out: `/fork` (or `--continue --fork-session`) continues from the visible transcript, and a fork of any recoverable refused or in-flight native session starts a fresh chain over its rows (mini-agent-nvnkx.271).
- Large pastes (more than 10 lines or 1,000 characters) become an atomic `[Pasted text #N +M lines]` chip in the prompt that the cursor steps over and Backspace removes whole; submit, history and the external editor use the full text (mini-agent-nvnkx.88).
- `/vim` Normal mode: operators `d`/`c`/`y` with counts, motions (`w e b 0 ^ $ gg G f F t T`, `iw`/`aw`), `x X D C p P o O r ~` and `.` repeat of the last change (mini-agent-nvnkx.89).
- Pasting or dragging an image file path into the prompt attaches the image as `/add <path>` would, when the permission policy allows reading it (mini-agent-nvnkx.256).
- `/mcp add` accepts `--env KEY` (inherit, no secret stored), `--env KEY=VALUE`, `--header 'Name: value'`, `--oauth` and `--sse`; `/mcp login` on a URL server without an `oauth` block attempts OAuth discovery and saves the block on success; `/mcp enable|disable <name>` flips a server's `enabled` flag (mini-agent-nvnkx.286).
- MCP servers that only speak the legacy HTTP+SSE transport work through `"type": "sse"` (`legacy_sse = true`, `/mcp add --sse`), on the same egress pinning, event size cap and OAuth path as streamable HTTP (mini-agent-nvnkx.79).
- MCP server `notifications/message` log lines are kept in a bounded per-server ring, shown by `/mcp <server>` and appended (fenced as untrusted) to a failed tool call's error; subscribed resources the server reports updated are re-read with a note (mini-agent-nvnkx.80; argument completion not implemented).
- ACP advertises `mcpCapabilities.http` and accepts client-supplied HTTP MCP servers (https, or loopback http) for the session when the same gate as client stdio servers is open; headers are used as given and never persisted (mini-agent-nvnkx.108).
- `mcp_search` replies list further matches by name (`more`) without schemas (mini-agent-nvnkx.183).
- Added: steering keeps a bounded queue (64 KiB in total) instead of one pending message; every queued message is delivered at the next settled tool batch as its own user message, in order (mini-agent-nvnkx.18).
- Added: a headless turn announces a provider retry as a stderr line (text mode) or a `retry` stream-json event with the attempt, limit, delay and reason (mini-agent-nvnkx.17).
- Added: an interrupted headless run (SIGINT, SIGTERM or a control-channel interrupt) reports `stop_reason: "interrupted"` with `is_error: true`, the text produced so far plus a cut-short marker in `result`, and exits 130 (SIGINT) or 143 (SIGTERM) (mini-agent-nvnkx.158).
- Added: a job id from an earlier process of the session answers that the job started in an earlier process and is no longer running, and names its output log when it still exists (mini-agent-nvnkx.315).
- Added: ACP answers `max_turn_requests` for a spent turn cap and `max_tokens` for a spent token budget or a final answer cut off at the output limit, instead of a JSON-RPC internal error or `end_turn`; the explanation arrives as a thought chunk (mini-agent-nvnkx.273).
- `shell-auto-allow-sandboxed` (global-only, default off; a managed policy can force it off with `forbid_shell_auto_allow`) lets standard mode run unmatched shell commands without a prompt while an enforced `workspace`/`host-read` sandbox with network `deny`/`allowlist` contains them; deny and ask rules, destructive commands and escalation still prompt, and `/sandbox` and the status line show the state (mini-agent-nvnkx.62).
- `--add-workspace-dir DIR` (and `--add-dir` under `add_dir_tool_access = true`) gives DIR to the file tools and the shell sandbox write roots together, and `/add-dir DIR` grants file-tool access for the running session (mini-agent-nvnkx.71).
- stream-json control accepts the Agent SDK `initialize` handshake and `set_model` (a `[quick_models]` alias, applied at the next turn), and an allow reply may carry `updatedInput` (the ask now includes `tool_input`); the call reruns with the edited arguments after its permission check runs again; record shapes are versioned in `docs/specs/stream-json-control.md` (mini-agent-nvnkx.102).
- ACP `/rewind [n]` lists turns or restores files and conversation to before one, and `/redo` puts the conversation back (mini-agent-nvnkx.107).
- ACP `initialize` advertises `authMethods` (provider credentials, and terminal logins for a client with `auth.terminal`), `authenticate` re-checks the credential, and `session/new` answers `auth_required` for such a client when the default provider has no credential (mini-agent-nvnkx.109).
- ACP shell tool results carry `rawOutput` (`kind`, `status`, `workdir`, `output`); commands still run in mini-agent's sandbox rather than a client terminal (mini-agent-nvnkx.110).
- ACP `additionalDirectories` map onto `--add-dir` when `add_dir_tool_access = true` (otherwise the -32602 error names the key) (mini-agent-nvnkx.111).
- `git` tool local history operations `merge`, `cherry_pick`, `revert` (each with an `*_abort`), `reset` (`soft`/`mixed`, refused for a pushed HEAD), `branch_delete`, `branch_rename`, `stash_apply`, `stash_drop` and `stash_push` `include_untracked`, through the hardened runner with their own `git/merge`, `git/cherry_pick`, `git/revert`, `git/reset` and `git/branch_delete` permission keys; a conflict leaves the operation in progress and the result lists `conflicted_paths` (mini-agent-nvnkx.50).
- `git` `status` reports `in_progress` (merge, rebase, cherry-pick, revert or bisect) with a note, and `commit` refuses inside a rebase or cherry-pick unless `allow_in_progress` is set (mini-agent-nvnkx.316).
- In Git LFS repositories the `git` tool no longer refuses every operation: status, diff, blame, unstage and commit succeed with `lfs_pointers_not_resolved`/`lfs_paths`, while staging or committing LFS-tracked paths and rewriting the working tree are refused with a message that points to the shell (mini-agent-nvnkx.317).
- `git restore` records the discarded working-tree content as file checkpoints, so `/rewind` brings it back; `switch`, stashes and the merge family register an uncaptured mutation, and the rewind picker notes ranges where shell or git commands ran (mini-agent-nvnkx.49).
- `/rewind` offers "Restore unchanged files" (per-file restore that leaves files changed since the edit untouched and names them) instead of refusing everything when one file drifted or one edit was uncaptured (mini-agent-nvnkx.48).
- Whole-workspace snapshots before a turn's first shell command (`[file_checkpoints] workspace_snapshots = "auto" | true | false`, default auto): `/rewind` "Restore workspace" undoes edits, creations and deletions made by shell commands, honours `.gitignore`, and refuses a workspace over 20000 files or 256 MiB (mini-agent-nvnkx.140).
- `/memory projects` lists project memory directories and `/memory adopt <project>` moves a moved checkout's notes into the current project; each project directory records a `project.json` (mini-agent-nvnkx.53).
- `/worktree` with no name (or `/worktree list`) lists the worktrees it created with branch, base, dirty state and age; `/worktree <name>` re-enters an existing one; `/wt-discard [name] [--force]` removes a worktree and its branch without merging and refuses uncommitted or unmerged work unless forced; `/wt-exit` names the commands for the kept worktree (mini-agent-nvnkx.52)
- `/worktree` names submodules that `git worktree add` left unpopulated and the command that fills them (mini-agent-nvnkx.220)
- Background task completion notices carry the task's report when it is small (up to 12 KiB each, 32 KiB per request), so the model needs no `task_result` round trip; larger reports keep the pointer plus a short head (mini-agent-nvnkx.177)
- `/wt-merge --pull` syncs the target with its remote before squashing, and `-m <message>` sets the squash commit message (mini-agent-nvnkx.216, .318)
- `sandbox-network-hosts` accepts presets `@cargo`, `@npm`, `@pypi`, `@github` and `@go` that expand to fixed host sets (shown by `/sandbox`, bounded by a managed `allowed_hosts` pin); the `sandbox_network` prompt's `(p)` stores the approved `host:port` in the per-project approvals so a later session allows it without asking (mini-agent-nvnkx.189).
- The allowlist proxy's command environment adds `NODE_USE_ENV_PROXY=1`, `npm_config_proxy` and `npm_config_https_proxy`; the shell tool description and CONFIG.md state which client families work and give a JVM recipe (mini-agent-nvnkx.188).
- Global-only `sandbox-network-private-hosts` lets exact listed intranet hosts resolve to RFC 1918 addresses (loopback, link-local and metadata stay refused) and global-only `sandbox-network-upstream-proxy` chains the allowlist proxy through a corporate HTTP proxy with `CONNECT` after its own decision (mini-agent-nvnkx.187).
- `/permissions session` lists the running session's grants in plain words and `/permissions revoke <n|all>` removes them (checker rebuilt, session saved); `/permissions rules` also shows configured rules and built-ins, and `forget` now applies to the running session (mini-agent-nvnkx.67).
- The approval prompt offers `(r)` (prefix) and `(d)` (folder) project-scoped variants of `(x)` and `(f)` under `persist_project_approvals`; project approvals live in their own checker list that `/resume` no longer clears (mini-agent-nvnkx.68).
- `docs/agent/MIGRATING.md`: coming from Claude Code, Codex or opencode, listing which files are read as-is, which need an opt-in key or flag, and what has no equivalent (mini-agent-nvnkx.128).
- The published docs site has a sidebar from `docs/agent/manifest.txt`, client-side search over a build-time JSON index, a config-key reference generated from `src/config/keys.rs`, `docs/vscode-acp-setup.md`, repository links rewritten to GitHub, and a build that fails on a missing manifest file, an unlisted page, an uncovered key or a dead link; `docs/agent/TROUBLESHOOTING.md` lists each error message with its fix (mini-agent-nvnkx.135).
- `docs/agent/EDITORS.md`: ACP configuration for Zed, JetBrains and Neovim with a capability table and limits, `scripts/ci/acp_smoke.py` drives `mini-agent --acp` with each documented argv against an offline stub provider, and PUBLISHING_RELEASES.md documents the manual ACP registry submission (mini-agent-nvnkx.136).
- Root `action.yml` (composite GitHub Action: attested release install, `mini-agent -p --output json`, outputs `result`, `session-id`, `cost`, `exit-code`), example PR-review and @mention workflows in `examples/ci/`, `docs/agent/CI.md` with a GitLab recipe and untrusted-content defaults, and an offline self-test workflow (mini-agent-nvnkx.104).
- `docs/agent/PARITY.md`: the feature parity matrix, refreshed against the current code (mini-agent-nvnkx.146).
- winget, scoop and npm manifest templates under `packaging/` with `scripts/render_package_manifests.py`, which fills them from a release's checksum manifests and fails closed on a missing, duplicate or malformed digest; publishing steps are documented, nothing is published (mini-agent-nvnkx.127).
- Built-in provider presets for OpenAI-compatible vendors (`xai`, `groq`, `mistral`, `deepseek`, `together`, `fireworks`, `cerebras`, keyless loopback `lmstudio`): `--provider groq`, `/provider` and `--setup` work without a hand-written `custom_providers` table; presets are credential-isolated, a same-named user entry wins, and `--print-config` shows the expanded entry (mini-agent-nvnkx.130).
- Opt-in `fallback_interactive = true`: TUI and ACP turns whose first request fails after retries (overload, rate limit, 5xx, transport) switch to `fallback_model` for that turn only, with a one-line notice and spend recorded against the fallback; in the TUI the fallback alias may belong to another provider (mini-agent-nvnkx.43).
- `vertex-gemini` provider: Gemini models on Vertex AI (`generateContent` under the `google` publisher, ADC or access token, pinned project/location path); catalog lookups resolve Gemini and other non-Claude ids on Vertex and Bedrock to their own entries. Bedrock Converse/ConverseStream wire layer (request encoding, SigV4 signing, event-stream decoding) is in place (mini-agent-nvnkx.44).
- `clients/typescript` and `clients/python`: thin clients over the stream-json control protocol (`query()`, `Session` with interrupt/set_model/set_permission_mode and a `can_use_tool` callback), with node and unittest suites and an Agent SDK option mapping in `clients/README.md`; schema dump flag and a CI job against the real binary are not done (mini-agent-nvnkx.132).
- LSP: every server claiming an extension runs and reports (secondary servers store diagnostics under a composite key), plus built-ins for Vue, Svelte, Astro, Elixir, Dart, YAML, Terraform and Scala and an install hint in the failed-start notice (mini-agent-nvnkx.81).
- Optional `otel` feature (no new dependencies): with `OTEL_EXPORTER_OTLP_ENDPOINT` set, session, token, cost and tool-call counters and a span per turn with child tool-call spans are exported as OTLP/HTTP JSON; prompts, output and tool arguments are never exported and nothing is opened when unconfigured (mini-agent-nvnkx.133).
- Optional `remote` feature: `extras::remote`, a loopback-only, token-authenticated HTTP/SSE server with a static page for watching, steering and cancelling a session and answering permission asks; the TUI/`serve` wiring is not done yet (mini-agent-nvnkx.139).
- `--screen-reader` / `screen_reader = true` (monochrome, no mouse capture, no title updates, no spinner animation) and `reduce_motion = true` (static running marker); a linear append-only transcript is not done yet; see ACCESSIBILITY.md (mini-agent-nvnkx.141).
- `--distill-learned-skill <session> list|last|<id prefix>` lists successful `js` calls, distils the latest, or accepts an unambiguous tool-call id prefix; `--approve/--reject/--activate/--promote/--retire/--reevaluate-learned-skill` accept an unambiguous id prefix of at least 6 hex characters; the TUI `/skills` view is not done (mini-agent-nvnkx.121).
- VS Code: a Mini Agent activity-bar chat view (works without Copilot Chat) showing messages, collapsible tool calls with diffs, a persistent plan and a context meter; edit permission requests open the native diff editor; the active file or selection (`mini-agent.attachActiveEditor`) and opt-in diagnostics (`mini-agent.attachDiagnostics`) ride on every prompt (mini-agent-nvnkx.105, .106).
- `.github/workflows/windows-arm64-smoke.yml` builds and self-checks `aarch64-pc-windows-msvc` natively; the release matrix does not ship it yet (docs/development/windows-arm64.md) (mini-agent-nvnkx.143).
- Added: transcript search: `alt+s` (`transcript_search`) or `/find <text>` opens a one-line query, jumps to matches (smart case), steps with `n`/`N`/Enter, unfolds a collapsed tool result that holds the match and highlights it; Esc restores the scroll position (mini-agent-nvnkx.91).
- Added: leaving the TUI prints the session, its token/cost totals and the exact `mini-agent --session <id>` resume command on the normal screen (mini-agent-nvnkx.92).
- Added: `ask_user_question` takes `multi_select` (several options, answered as a list of labels); the overlay has a highlighted option moved with Up/Down, Space to tick, Enter to confirm, Left/Backspace-on-empty to return to the previous question, and a line editor for free text (mini-agent-nvnkx.94).
- Added: fenced code highlighting covers Go, Java, C#, Kotlin, Swift, Ruby, PHP, Lua, YAML, SQL, HTML/XML, CSS, Dockerfile, HCL, Markdown and `console` blocks, with aliases such as `yml`, `golang`, `kt` and `cs` (mini-agent-nvnkx.95).
- Added: an interactive turn in progress is journaled to `<session id>.turn.jsonl` (messages and file-checkpoint records, fsync batched) so a crash or kill mid-turn no longer loses its tool calls; the next load replays them and adds the "cut off" instruction (mini-agent-nvnkx.46).
- Added: formatter failures reach the TUI notice area through `FormatAfterEdit::set_notice_sink` (mini-agent-nvnkx.246).
- `mini-agent import-settings <claude|codex|opencode> [--dry-run] [--yes]` previews and, after confirmation, converts another agent's user settings (MCP servers, permission rules, model, commands, agents) into `config.toml`; credentials become `${NAME}` references, hooks are never imported, `--setup` points to it (mini-agent-nvnkx.129).
- `mini-agent plugin install|list|remove|update|trust` and `plugin marketplace add|list|remove` install plugin bundles (commands, agents, skills, hooks, MCP servers) with a content hash; hooks and MCP servers stay inactive until `plugin trust` approves their exact content; `/plugins` lists them (mini-agent-nvnkx.126).
- A `[[statusline.lines.segments]]` item `command` shows the first line of a program's output (interval, timeout, JSON on stdin, global config only) (mini-agent-nvnkx.134).
- `/review --base|--commit|--uncommitted|--pr [--post] [--security]` reviews an explicit change set with a bounded diff in the message; `--post` only drafts and asks before `gh pr review` (mini-agent-nvnkx.137).
- `/feedback [--open] [text]` drafts a redacted issue and opens the prefilled new-issue page; `/release-notes` prints the running version's changelog section, mentioned after `mini-agent update` (mini-agent-nvnkx.145).
- `/unshare` deletes the session's shared gist, a second `/share confirm` updates it, and `gh auth token` is the credential fallback when no token variable is set (mini-agent-nvnkx.55).
- `mini-agent schedule add|list|remove|run` installs launchd, systemd user-timer or Task Scheduler entries that run a headless turn and record its result (mini-agent-nvnkx.138).
- Added: brokered JS `call_tool(name, args?)` calls one read-only tool (`read`, `grep`, `find_files`, `list_dir`, `lsp_*`, `web_search`, `web_fetch`, `memory_*`, MCP resource tools, `job_status`, `task_evidence`, `todo_read` and eager MCP tools declaring `readOnlyHint`) through the agent's tool server under that tool's own permission rules and hooks, so a script can loop over tool calls and return only the aggregate; stored skills never get it (mini-agent-nvnkx.116).
- Added: brokered JS `fetch_all(requests)` and `spawn_all(commands)` authorize up to 8 independent items one by one (own audit intent and completion each) and run them four at a time; a denied item is an `{error, message}` entry, not a failed batch (mini-agent-nvnkx.119).
- Added: JS `scratch_delete(key)` and `scratch_keys()`; a full scratch store names the entry or byte limit it hit, and the first `scratch_get` miss on a never-written store appends a note that scratch does not survive resume (mini-agent-nvnkx.120).
- Added: the `js` tool description names every catalogued pure helper and states the file policy (allowed roots, or the config key that disables reads/writes) instead of advertising globals that can only fail (mini-agent-nvnkx.115, .123).
- Added: JS effect audit retention checkpoints and prunes old segments (a new epoch every 16 segments) instead of refusing every effect at a cap, a reopen validates only the newest checkpoint window, and a corrupt slot is renamed `*.quarantine-<ms>` so the next free slot is used; spawn audit targets carry a keyed cwd/env digest (mini-agent-nvnkx.118, .328).
- Added: Bedrock Converse/ConverseStream route: with `provider = "bedrock"`, non-`anthropic.` model ids (Amazon Nova, Llama, Mistral, DeepSeek, gpt-oss) are served through a rig `CompletionModel` over the event-stream wire layer (text, tool calls, usage and cache tokens; SigV4 or Bedrock API key under the same destination pinning), selected per model id while Claude ids keep the native Messages route; the catalog maps Converse ids to their priced entries when listed (mini-agent-nvnkx.44)
- Added: `/remote on|off|status` (feature `remote`, off by default) starts a loopback-only browser view of the running TUI session: the URL with its one-time token is printed once, session events stream to the page, and browser steer messages, permission answers (allow once or deny; the first answer, terminal or browser, wins) and cancel go through the existing steering queue, permission prompt and interrupt path; a non-loopback bind needs `--host <ip> --allow-non-loopback` and prints a warning (mini-agent-nvnkx.139)

### Changed

- A child answer that fails the response contract twice is delivered as quoted, flagged data under `[partial: unstructured response; not contract-checked]` instead of being withheld, reversing the 2026-11-06 withholding invariant (mini-agent-zc1gc).
- One delegation rule is embedded in every mode prompt (delegate for unknown and large search spaces or several independent questions; never to double-check your own work) (mini-agent-0a0xz).
- Behaviour change: a headless `--loop` that spends its iteration cap with the goal unmet (for example `--loop-run` still failing) now exits 24 instead of 0, and its stderr remedy names `--loop-max` and `--goal-resume` instead of TUI slash commands (mini-agent-u0t2v).
- Built-in wildcard `rm` and `dd` hard denies loosened: only `rm` targeting `/*`, `~/*` or `$HOME/*` and `dd` writing to `/dev/**` stay denied; other wildcard `rm` and `dd` now ask in every mode including yolo, and the old `^rm\s+.*\*` regex no longer over-matches other commands in the script (mini-agent-nvnkx.65)

### Fixed

- The TUI repaints the idle prompt, spinner and terminal title as soon as a turn ends instead of waiting for a key press (mini-agent-xm2tu).
- `/undo` + Enter runs the plain conversation undo; `/undo stash` needs an explicit argument (Tab) (mini-agent-zgfwi).
- The permission prompt's option line wraps at option boundaries, not mid-word (mini-agent-wu1q9).
- Headless `-p` prompts no longer enter the TUI input history (mini-agent-ukk9a).
- Built-in prompts no longer tell the model to stop on pre-existing failures: unrelated failures are reported, failures the user asked to fix are the task (mini-agent-t2uqq).
- Project instruction files (AGENTS.md) are framed as the repository's standing instructions, below system and user messages, instead of untrusted reference data (mini-agent-wwsmh).
- The "Web Search Rules" prompt section is sent only when a search tool is registered (mini-agent-dlhut).
- The preamble date is the local date with its UTC offset (mini-agent-0rwwz); the language rule follows the user's messages, not file or tool text (mini-agent-xkv23).
- An interrupted headless turn is closed in history with a host marker so the next turn does not carry out the cancelled request (mini-agent-l8lb2).
- The built-in Exa web-search server is registered as `exa` instead of `Exa Web Search`, which the server-name check rejected (web search was missing on a default install); old `mcp_tool:Exa Web Search:` rules and a user server under the old name still apply (mini-agent-n02qh).
- ACP tool-result text (live and replayed on `session/load`) has terminal control sequences removed, like the TUI (mini-agent-i51kw).
- ACP `session/load` of a session the connection still holds keeps the permission mode set with `session/set_mode` (mini-agent-w7thh).
- `job_status` poll/wait without an id uses the only running job; otherwise the error lists the job ids (mini-agent-36576).
- A child without a persona is no longer told that a specialization above its prompt supplies heuristics (mini-agent-8pvri).
- macOS default sandbox runs Homebrew tools: `sandbox-toolchain-roots` now also drives read-only Seatbelt grants, defaulting to the immutable Homebrew directories (`/opt/homebrew`, `/usr/local`), `~/.cargo/bin`, `~/.local/bin` and `~/.rustup`; credentials stay unreadable and nothing becomes writable (mini-agent-eb562).
- macOS sandbox reads `/private/etc/ssl` (curl and LibreSSL no longer abort) and git stops warning about `~/.config/git/ignore` (mini-agent-h8uk3, mini-agent-r0c68).
- Linux bwrap workspace profile binds a synthetic single-user `/etc/passwd` and `/etc/group` and the host `/etc/os-release`, so `id -un` and distribution detection work (mini-agent-7iqhg).
- The git tool disables auto-maintenance so commits no longer print `unknown option detach` on older host git, and the missing-identity message no longer claims global config is ignored (mini-agent-l4seb).
- `build.rs` keeps the Git runtime bootstrap cache under `CARGO_TARGET_DIR`, so a build from a read-only source tree works (mini-agent-q21x4).
- Headless stream-json emits one `assistant_text` record per text block instead of one per stream flush, shares one `msg_<n>` id across a model response's thinking, text and tool-call records, and `--stream-json-schema claude` fills `message.model`, marks tool-use messages with `stop_reason`, and keeps `usage` records outside content-block frames; text mode separates consecutive assistant messages and stderr reasoning blocks with a newline (mini-agent-55yev, s940q, kttw7).
- The `Reading piped stdin` notice is printed only when stdin delivers data (mini-agent-7b0m8).
- Headless permission refusals name the flags that allow the call (`--yolo`, `--allow`, `--allow-prefix`, `--stream-json-control`) instead of slash commands, `--accept-all` is documented as standard mode, and `--read-only` runs no longer offer `write`, `edit` or `notebook_edit` (mini-agent-5495j, j0ea2).
- `--no-sandbox` tells the model the structured git tool is unavailable and to use git through the shell, and `--help` says so (mini-agent-hrlqc).
- An interrupted provider stream is charged for the bytes it streamed (at most the request's `max_tokens` bound) instead of the whole bound (mini-agent-4zov7).
- A run stopped by `--max-agent-turns` or `--max-budget-usd` reports the limit in a `stop_detail` field and in `result` when the model had written no text (mini-agent-qpci0).
- A stream-json control `updatedInput` that is not a JSON object denies the call and emits an `input_error` instead of running the original call (mini-agent-6wtc2).
- Windows sandbox: PowerShell 7 now starts in the workspace by default (through a PowerShell drive rooted at it) instead of `C:\`, so relative paths, `Set-Location`, `Remove-Item`, `Move-Item` and `workdir` work without `windows-appcontainer-ancestor-listing`; `git` in the contained PowerShell runs the bundled Git (no NUL device ACE needed); the shell tool description states the dialect's syntax; the default shell skips Windows PowerShell 5.1 (its core cmdlets do not load in the AppContainer) while the sandbox is on (mini-agent-88kzn, mini-agent-8ewk1).
- Windows sandbox: `--sandbox-profile host-read`/`host-full` now fail with a message naming the supported keys, and `--shell bash` or Windows PowerShell 5.1 disable the shell tool with a warning that names the alternative (mini-agent-kmw58).
- Windows sandbox: the stale-journal sweep also repairs ACEs left below an inheritable root whose own ACE a killed helper had already removed; `--doctor` reports whether the launcher is elevated and which `git` the contained shell uses (mini-agent-lyve0).
- Windows AppContainer shell: three opt-in, default-off, global-only keys fix the default-start symptoms for people who accept what they expose: `windows-appcontainer-ancestor-listing` (PowerShell starts in the workspace and `cmd dir`/Git resolve it: the container may list the names, sizes and timestamps in each parent of the workspace and the drive root; system-owned parents need an elevated launcher), `windows-appcontainer-null-device` (an elevated launcher lets Git, `>nul` and `DEVNULL` open NUL) and `windows-appcontainer-toolchain-discovery` (read/execute on the install directories of the python, node, ... a command names). Managed policy can force each off; a failure matching the symptom names the key; `--doctor` and `--print-config` show their state (mini-agent-p5g08, mini-agent-bybjh).
- Windows AppContainer shell: cmd.exe no longer prints "Access is denied." before every command (its UTF-8 prelude redirected to `nul`), PowerShell output is plain text (no ANSI colour sequences in ACP), `--doctor` probes `python` then `py` through the configured shell and reports the failing line, and a failed command naming a program the host resolves says it is outside the read roots without showing host directories (mini-agent-p5g08, mini-agent-bybjh).
- Windows: sessions started at the same time no longer fail the production preflight with "no successful production preflight" (preflights are serialised across processes and a live session's preflight root is skipped, not recovered), and the startup refusal includes the preflight reason (mini-agent-pc1dr).
- Windows: crash recovery keeps a journal it cannot finish as an unelevated launcher (instead of failing every later launch), repairs a half-finished inheritable revoke, never rewrites an ancestor or drive-root DACL with child propagation, and journals the NUL device grant.
- Read-only shell auto-allow no longer lets `git log -p`, `git show`, `git diff` or `git blame` (including `REV:path` arguments) read denied files from history: with any read deny rule they ask (mini-agent-qc4cf).
- Azure WireServer `168.63.129.16` (and its IPv4-mapped form) is blocked by web fetch, JS fetch, MCP URL screening and the sandbox proxy (mini-agent-u903e).
- MCP first-connect retries are bounded in total by `startup_timeout_sec`, a timed-out handshake is not retried, and 408/429 (with numeric `Retry-After`) are retried (mini-agent-0yrql).
- Model shell, background and pty commands on Unix run with `RLIMIT_CORE=0` and bounded `RLIMIT_NPROC`/`RLIMIT_FSIZE`; new `shell-max-processes` and `shell-max-file-size-mb` keys (0 disables, project layers need trust) (mini-agent-cmje9).
- Gemini per-minute `429 RESOURCE_EXHAUSTED` ("You exceeded your current quota") is retried instead of reported as exhausted billing; daily limits and bodies with no retry hint stay terminal. A `RetryInfo.retryDelay` or "Please retry/try again in Ns" body hint now sets the retry wait (clamped by the hint ceiling), and every 5xx except 501 (Cloudflare 520-524/530 included) plus truncated-body transport errors are retried (mini-agent-vmolg, mini-agent-97op2, mini-agent-jhkei).
- The image request cap is tracked per provider/model instead of process-wide (OpenAI and Gemini start at 100 images), omitted older images are announced as a notice, and a prompt carrying more images than the provider accepts is refused with a clear message (mini-agent-2ogpw).
- Session titles on reasoning models no longer come back empty: the request drops Anthropic thinking, lowers high reasoning effort to `low`, allows 1024 output tokens and retries once with 4096 on an empty reply (mini-agent-mc9cb).
- Remote MCP servers: a mid-session transport drop is now repaired automatically before the next tool call (5 attempts, 1 s doubling backoff, shown as pending then failed in `/mcp`; in-flight calls are never replayed; stdio stays manual), and the first HTTP connection is retried up to 3 times on timeouts, refused connections and 5xx (auth and 4xx are final) (mini-agent-tj7na, mini-agent-kxtgo).
- Persona `memory:`/`hooks:` declared while `[subagents] agent_memory`/`agent_hooks` are off now say so in the `task` result, and persona hooks name every dropped event (e.g. `PostToolUse`, `Stop`) or non-command handler at load; SUBAGENTS.md states handlers are forced into the hook sandbox (mini-agent-uree1, mini-agent-j4qhn).
- Skills: positional `$N` is substituted only when arguments were given and never inside fenced code (`$$1` is a literal `$1`); `context: fork` renders inline with a notice when the `task` tool is not advertised (mini-agent-jvods, mini-agent-ey4o7).
- ACP approval dialogs append a visible text block when an edit/write preview is truncated, omitted or unparseable, instead of flagging it only in ignored `_meta` (mini-agent-xa52k).
- Model requests now carry at most 20 images and 16 MiB of encoded image data: older images are replaced by a text placeholder for that request (the saved transcript is unchanged), and a provider "many-image requests" rejection halves the cap and rebuilds the request once. The vendored Rig no longer fails a turn that combines injected input with a history replacement (mini-agent-xql2b).
- JS `spawn` `too_large` now carries a hint (program binary over 64 MiB or more than 4096 arguments; use the shell tool) and the spawn description states the executable limit (mini-agent-sebpw).
- `git` `log` commits now include a bounded `body` (2 KiB, `body_truncated`) with trailers, records use a per-call unforgeable terminator, and an output-capped page offers `next_skip` (mini-agent-umewt).
- Background `task` jobs: `task_result` takes `wait_secs` (1-600) to block until the job settles, and headless runs wait up to `[subagents] headless_exit_wait_secs` (default 300; `0` restores immediate cancel) for running background tasks before exit, reporting any cancelled on stderr (mini-agent-5ezmf).
- `skills_search` no longer fails when the selected skills' JSON exceeds 8192 bytes: lowest-ranked entries are omitted with an `omitted` count and a note to narrow the query (mini-agent-zwa2o).
- The `task` tool's `resume` schema text and unknown-id error now say a session's resumable ids are restored on `--continue`/`--resume` within the count/byte limits instead of claiming they do not survive a restart (mini-agent-sw1ug).
- `.claude/rules`: a rule skipped because the context budget is spent is named in the `Rule discovery notices` block, user rules now load after the workspace `AGENTS.md`/`CLAUDE.md`/`.claude/CLAUDE.md` so they cannot starve them, the 1024-entry cap is applied after sorting so survivors never depend on `read_dir` order, a symlinked `.claude/rules` or `~/.claude/rules` directory is followed or reported, and symlinks whose target is inside the workspace load without `user_instruction_files`. New opt-in `rule_external_symlinks` (default off, trust-gated) follows rule links into the home directory (mini-agent-8g87g, mini-agent-vbb4t, mini-agent-uyghh, mini-agent-fddr2).
- A `pty = true` terminal honours `LINES` and `COLUMNS` from the mini-agent environment (sane ranges, default 120x40), and the Windows `shell` description now says there is no pseudo-terminal and what to do instead; a ConPTY path is documented as not implemented (mini-agent-msr4t).
- VS Code `/commands` pages the server command list (100 per page, `/commands 2` for the next) and states how many commands are not shown on the page; commands beyond the 256 the session stores are counted, reported by `/commands` and warned about once in the Output log instead of vanishing (mini-agent-vr2qc).
- `job_status` `keys` also accepts `page_up`, `page_down`, `home`, `end`, `delete`, `shift_tab`, `ctrl_l`, `ctrl_z` and `f1`..`f12` (fixed escape sequences rendered by the tool; line-rewriting keys mark the next Enter as an opaque edited line like the arrows; the 64-key limit is unchanged), so pagers, TUIs and REPL history/search can be driven and a fresh frame requested with `ctrl_l` (mini-agent-ydmv1).
- The `js` tool's `read_lines(path, -N)` tail read seeks backwards from the end of the file instead of scanning from byte 0, so the last lines of logs over 64 MiB (or any size) are returned with `eof: true`; only a tail longer than the 64 MiB scan limit measured from the end is refused (mini-agent-s17nk).
- `lsp_diagnostics` `directory` accepts `.`, `./src`, `src/` and `src//sub`: `.` components are dropped and an empty result means no filter, instead of silently listing nothing and answering "No diagnostics." (mini-agent-6ti22).
- The ACP edit permission preview marks the last emitted diff `mini-agent-truncated` with `mini-agent-omitted-blocks` when blocks beyond 16 or beyond the 64 KiB budget were skipped, and the VS Code approval view states "N more edit blocks not shown" (mini-agent-937li).
- The `js` tool's `write_file` now follows the native `write` overwrite rules: replacing an existing file requires a complete current `read` (otherwise refused with a message naming the rule), the exact preimage is checkpointed for `/rewind`, and the mutation diff is published (mini-agent-ad4rl).
- `--no-session` keeps resumable subagent conversations in memory only: no `subagent-resume-store-*.json` is created under the tool-output directory (mini-agent-6myt0).
- `.claude/rules` discovery is deterministic (sorted traversal) and reports every skipped or truncated rule, directory, link and glob with the limit hit in a `Rule discovery notices` block and a warning; a rule whose `paths:` scope is oversized or unparseable is skipped instead of becoming an always-on rule (mini-agent-z8719).
- With `user_instruction_files = true`, `~/.claude/rules/**/*.md` is loaded (path-scoped delivery included) and rule symlinks whose canonical target is inside the workspace or `~/.claude/rules` are followed; other links are skipped with a notice (mini-agent-zyifs).
- `lsp_navigate` rename and code-action previews no longer cut each replacement at 200 bytes with no way to recover it: edits are numbered, a long replacement is marked with its full size, `edit`=N returns that edit's complete text (byte-paged with `text_offset`) and `full_text`=true lists every replacement in full with a continuation offset; up to 1 MiB per edit and 16 MiB per preview are retained and the remainder is stated (mini-agent-5pb74).
- `lsp_diagnostics` with a path no longer reports a false clean: it now distinguishes clean (the server published), no server for the extension, document not synchronized (too large, not UTF-8, unreadable), server unavailable or cooling down, and a wait that elapsed with the status unknown; `wait_ms` (up to 60000) extends the wait, and the project-wide listing states it covers only files a server has published for and lists the running servers (mini-agent-lk8yo).
- `api_key_commands` now refreshes Gemini keys, which travel in the URL `key=` parameter, on TTL expiry and after a `401` (mini-agent-dxbuy); the credential command runs in its own process group that is killed on timeout and after exit, and its output is never joined past the deadline, so `sh -c` wrappers cannot stall client construction or leak grandchildren (mini-agent-8g37o).
- `[lsp] trust_builtins = [...]` in user config opts named build-evaluating built-in servers in for every workspace (default closed), and the withheld message prints the exact snippet (mini-agent-n529g); ignored LSP `settings` and clamped timeouts are now reported as startup warnings and in `/doctor` (mini-agent-rqy76).
- The shell tool description now states that under the Linux bubblewrap sandbox `/tmp` is a private in-memory tmpfs discarded after every command and that cross-call files belong in the workspace (mini-agent-60iax).
- `mini-agent update` now also replaces LICENSE, NOTICE, SOURCE.md and THIRD_PARTY_LICENSES under `share/doc/mini-agent` from the verified archive when that directory exists and is writable, and otherwise prints a one-line warning naming install.sh (mini-agent-uwug1).
- TUI: Ctrl+J and a trailing backslash before Enter now insert a newline in terminals that cannot report Shift+Enter; docs name which terminals deliver Shift+Enter (mini-agent-z2sll).
- Managed policy: `/sandbox <profile>` (the only run-time profile switch) now refuses a profile above `max_profile`
  naming the managed file (mini-agent-el299); `max_profile` also clears explicit sandbox read/write/toolchain/Windows
  roots outside a new `sandbox.allowed_roots` allowance, and `allowed_hosts` caps `sandbox-network` at `allowlist`
  (mini-agent-dusi2); any sandbox pin now implies `sandbox.required`, so `--no-sandbox` / `sandbox = false` cannot void
  it (mini-agent-otcrm); pinned MCP stdio entries now reject unpinned `env`, `cwd`, `inherit_env`, can pin `sandbox`,
  and URL pins refuse `headers_helper` (mini-agent-cxfmb).
- MCP `notifications/prompts/list_changed` and `notifications/resources/list_changed` mark the connection's prompt/resource catalogue stale; the next picker refresh, prompt or resource lookup, or resource listing re-runs the bounded discovery and replaces it without reconnecting (mini-agent-1sjlf).
- Resumable subagent conversations (`task {"resume": id}`) are persisted with the session in a private file bounded by `task_resume_max_children` / `task_resume_max_bytes` and restored on `--continue` / `--resume`; the stale-child notice now names only ids that could not be restored (mini-agent-jixxz).
- Persona frontmatter `skills:` now preloads the named skills (resolved against the authorized catalogue, within the instruction budget, with a visible notice for unknown, unauthorized or over-budget names) into the child's system prompt instead of being ignored (mini-agent-ofr7l).
- Agent Skills frontmatter keys `context`, `agent`, `model`, `effort`, `paths` and `hooks` (recognised from Claude Code but not applied) now produce one note per skill in `/skills` and the `--import-agent-skill` report (for example `context: fork not applied; skill runs inline`), and `argument-hint` is shown in the `/skills` listing; unknown non-Claude keys stay quiet (mini-agent-4dqan).
- Headless `-p` that abandons a silent piped stdin now says so on machine output even under `--quiet`: the stream-json `system` init record and the `json`/`stream-json` result carry `stdin_abandoned` and `stdin_idle_secs`, and the stderr warning is no longer suppressed by `--quiet` for `--output json`/`stream-json` (mini-agent-54j41).
- ACP prompts on a provider-native Anthropic session now relieve context mid-turn: at a tool-batch boundary under pressure the native epoch is closed, the saved transcript is compacted, the thinking chain restarts as a new epoch and the same prompt continues, instead of ending in a provider context error; relief stops with a named reason when a segment ran no tools or nothing could be compacted (mini-agent-wkzav).
- Headless context relief carries the turns and `turn_token_budget` tokens spent by earlier segments into later ones, so `max_agent_turns` / `--max-agent-turns` bounds the whole prompt instead of resetting per relief segment (mini-agent-djjua).
- The sandbox HTTP proxy replaces the client's `Host` header with the allowlisted request-URI authority before
  forwarding, so a contained command cannot reach another virtual host behind an allowed address (mini-agent-9svy4).
- The built-in `jdtls`, `csharp-ls`, `ruby-lsp`, `kotlin-language-server`, `sourcekit-lsp` and `zls` servers evaluate
  repository build files, so they now start only in a workspace whose project config is trusted; a same-named
  `[lsp.servers.<name>]` entry in user config still opts in explicitly (mini-agent-xb0h3).
- A managed policy that sets `permissions.deny`, `allowed_modes` or `disable_yolo` now also refuses
  `--dangerously-skip-permissions`, since skipping checks would void those rules (mini-agent-khizh).
- `job_status` `wait` with `until=` scans unread output once more after the job ends or the deadline hits, and walks backlogs larger than 256 KiB in chunks (reporting bytes that were neither retained nor logged) instead of skipping the middle (mini-agent-d1v5g, mini-agent-kjdud). `--import-agent-skill`, `--import-learned-skill`, `--distill-learned-skill-out` and `--sandbox-toolchain-root` resolve against the launch directory (mini-agent-zn9i2). The bwrap network forwarder answers connections beyond its relay cap with an HTTP 503 and a one-line stderr notice, and the cap is configurable with `MINI_AGENT_NET_MAX_RELAYS` (mini-agent-tgmxc).
- VS Code `Mini Agent: Resume` reads the `session/list` `catalogue_truncated` / `skipped_entries` flags, says when older
  or unreadable sessions are not listed, and offers "Enter session id" to load one directly (mini-agent-bftfm).
- A session entered with `/resume`, `/fork` or `/import` gets the same "child ids are no longer
  resumable" and environment-change notices as a `--resume` launch, once (mini-agent-ji9iy).
- `memory_search` also searches the project `SCRATCHPAD.md` (closed `- [x]` items included, labelled as the
  scratchpad), so completed checklist items are findable (mini-agent-o7r8j).
- ACP sessions on the Anthropic provider are auto-compacted between turns under token pressure like
  the TUI (the thinking chain restarts over the compacted transcript) instead of dying at the
  context window or byte guard (mini-agent-ewkrr). A native Anthropic turn that fills the context
  mid-turn compacts and continues in a new native epoch in headless runs, and the TUI compacts at
  the stop so Enter continues (mini-agent-tmysj). Headless context relief has no fixed three-per-turn
  cap; it stops, naming the reason, when nothing is left to compact, a compaction frees no space, or
  two reliefs happen with no tool progress between them (mini-agent-sfbv9).
- Relative `--add-dir`, `--image`, `--output-schema`, `--loop-plan` and `--log-file` paths keep
  resolving against the launch directory under `project_root_discovery` (mini-agent-k8w51). The
  `--stream-json-control` sandbox network ask is per `host:port` (concurrent connections share one
  ask), accepts `"scope":"run"` to keep an allow for the run (default still once) and remembers a
  deny for 30 seconds (mini-agent-01l6q). The sandbox proxy refuses NAT64, 6to4, Teredo and
  IPv4-compatible addresses embedding forbidden IPv4, plus `198.18.0.0/15` and `192.0.0.0/24`
  (mini-agent-pges4). Proxy and bwrap-forwarder accept loops back off on errors and the forwarder
  caps concurrent relays at 256 (mini-agent-y42nd). `update` and `install.sh` treat a `gh` whose
  `attestation verify --help` lacks the pin flags as unavailable (upgrade gh), not a failed
  verification (mini-agent-0cshc).
- Windows test build compiles again: `windows_runtime_tests` compared a `GitRunError` with `.contains` (mini-agent-nvnkx.1). The all-features build no longer fails on a dead `feature_missing` helper (mini-agent-nvnkx.2).
- The two Linux workspace-preamble tests follow the cwd, date/platform, sandbox-notice order and a platform-neutral test pins the part order (mini-agent-nvnkx.3). `/prompt default` no longer says "back to default" when the provider revert failed, and its test no longer needs `OPENROUTER_API_KEY` (mini-agent-nvnkx.4).
- `test_sync_version` reads the expected ACP protocol version from the registry fixture instead of a literal (mini-agent-nvnkx.5).
- `install.sh` runs everything from a `main` function invoked on the last line, so a truncated `curl | bash` runs nothing (mini-agent-nvnkx.112). It checks for curl (wget fallback), tar and a SHA-256 tool, and for a writable install directory before any download, and points MSYS/Cygwin shells to the Windows install (mini-agent-nvnkx.356).
- README no longer claims replacing an existing workspace file fails closed on Windows (mini-agent-nvnkx.304). The structured-Git ADR lists the full operation set and permission keys (mini-agent-nvnkx.51).
- The repository's own loop-verification self-check (`--loop-verification-policy-check`) is no longer part of the shipped binary; CI runs the policy through `scripts.tests.test_loop_lifecycle` (mini-agent-nvnkx.185).
- The `js` tool is offered in headless `-p`/`--loop` runs, in a TUI turn started from the command-line prompt and in the first ACP turn: each waits for the startup worker probe before building its agent, and a lost startup race no longer pins an Anthropic session without JavaScript (mini-agent-nvnkx.147, .167, .168, .169).
- macOS: launching through a symlink (`~/.local/bin`, Homebrew) no longer disables `js`; refusals of the worker source name the failed property, and an unwritable working directory no longer fails the preflight (mini-agent-nvnkx.148, .171, .172).
- Brokered JS reads default to the bound workspace (read-only) when `js-read-roots` is unset; `js-read-roots = []` opts out (mini-agent-nvnkx.113).
- A failed idle JS worker shutdown no longer turns a completed run into a failing exit code (mini-agent-nvnkx.173).
- README, CONFIG and GET_STARTED no longer describe the removed manual `js-read-roots` and routing-prompt steps (mini-agent-nvnkx.124).
- One-shot `--doctor` runs bounded live checks (sandbox, git and python3 in the sandbox, JS worker preflight, symlinked launch, credential, price), prints a summary and exits non-zero when a required check fails (mini-agent-nvnkx.225).
- The read-only shell auto-allow is dialect-aware: with a cmd.exe or PowerShell session shell it never auto-allows (POSIX parsing proves nothing there), so `grep 'x & del y & rem ' f` and `cat -Path:.env` ask (mini-agent-nvnkx.358).
- `*` in every `mcp_tool` glob rule now crosses `/`, so `mcp_tool:srv:*` covers `resources/read` and slash-named tools; MCP server names are limited to letters, digits, `.`, `_`, `-` (max 64) and `:`/`%` in tool names are percent-encoded in the permission key (mini-agent-nvnkx.190, .191).
- `*` in user-level shell `deny` and `ask` globs crosses `/` like the managed layer, so `curl *` denies `curl https://example.com/x`; the managed special case was removed (mini-agent-nvnkx.61).
- A shell `deny` rule no longer removes the built-in `cargo test`/`pwd` allows; only a configured allow or ask rule does (mini-agent-nvnkx.63).
- Replacing the session (`/resume`) clears session shell-prefix grants, and loading one twice leaves one prefix (mini-agent-nvnkx.59).
- The `(x)` prefix offer is withheld for an option second word or a destructive script, and a prefix grant no longer skips the yolo destructive-command ask (mini-agent-nvnkx.72).
- Exact-URL `web_fetch`/`web_search`/`fetch` allow and ask rules match the bare URL of a live fetch (mini-agent-nvnkx.66).
- The destructive-command recognizer (yolo ask) knows cmd.exe and PowerShell forms such as `del /s /q`, `rd /s /q`, `Remove-Item -Recurse -Force`, and strips `cmd /c`, `call`, `start` and `powershell -Command` wrappers (mini-agent-nvnkx.362).
- `guarded` auto-allows scripts proven read-only and withholds the built-in `cargo fmt/build/test/check/clippy` allows; `readonly` and `planwrite` allow proven read-only scripts when the sandbox is enforced (mini-agent-nvnkx.64).
- PreToolUse hooks now read Claude Code's nested `hookSpecificOutput.permissionDecision`/`permissionDecisionReason`/`updatedInput` (plus flat `permissionDecisionReason`, legacy `decision: block|approve` and `continue: false`), so a guard hook written for Claude Code no longer fails open (mini-agent-nvnkx.178).
- A hook that could not be launched (changed pinned file, failed sandbox wrapper) no longer forces `Stop`/`SubagentStop` continuations: those events fail open and report it once; `PreToolUse` words it as a hook failure (mini-agent-nvnkx.334).
- A hook finishes when its process exits instead of waiting for stdout/stderr held open by descendants (250 ms drain, then the group is terminated) (mini-agent-nvnkx.337).
- Failing, timed-out or unlaunchable `PostToolUse`/`PostToolUseFailure` hooks are reported once instead of skipped silently (mini-agent-nvnkx.336).
- Hook content pinning binds only files a hook executes (program, interpreter script operand, executable `-c`/`if` tokens), so editing a config or lock file named in a hook's arguments no longer disables the hook or blocks the agent's write tools (mini-agent-nvnkx.338).
- Hook `if` rules written as Claude Code permission rules (`Bash(git push *)`) are matched in process; a shell condition that cannot be evaluated (exit 2, 126, 127) runs the handler with a notice instead of disabling it (mini-agent-nvnkx.180).
- `docs/agent/CONFIG.md` no longer says `.claude/settings.json` is not read; the project file is listed with its trust rule (mini-agent-nvnkx.355).
- macOS `workspace` sandbox: `/usr/bin/python3`, `git` and `make` now run (metadata reads of `/`, `/Library`, `/Library/Developer`, `/etc`; `/private/etc/gitconfig` readable with network denied; `GIT_CONFIG_GLOBAL=/dev/null` in shell commands because the home config is unreadable); a negative-control test keeps outside reads and writes denied. (mini-agent-nvnkx.149)
- macOS: an EPERM from `killpg` on a group of unreaped zombies is no longer logged as a failed SIGTERM/SIGKILL. (mini-agent-nvnkx.157)
- Windows: the cmd.exe `/C` script is passed verbatim inside one pair of outer quotes (AppContainer helper and sandbox-disabled path) instead of CRT-escaped, so commands containing double quotes reach their program intact. (mini-agent-nvnkx.299)
- Windows: the shell tool's `workdir` no longer emits a `\\?\` verbatim path into `cd` for cmd, PowerShell or Git Bash. (mini-agent-nvnkx.300)
- Windows AppContainer shell commands receive `shell-env`/`shell-inherit-env` entries and the standard machine variables (`ProgramFiles*`, `ProgramData`, `PROCESSOR_ARCHITECTURE`, `NUMBER_OF_PROCESSORS`, `OS`, `USERNAME`, private `APPDATA`); each name occurs once and the private profile and temp values win. (mini-agent-nvnkx.360)
- Windows: stale AppContainer cleanup journals whose roots no longer exist are recovered instead of failing every later launch; journal errors name the journal file and root. (mini-agent-nvnkx.359)
- Windows sandboxed commands may run up to 1024 processes in the Job (was 64), and a `Not enough quota is available` failure now carries a sandbox note naming the process cap. (mini-agent-nvnkx.361)
- Windows: cmd.exe and PowerShell shell commands ask for UTF-8 output (`chcp 65001`, `[Console]::OutputEncoding`). (mini-agent-nvnkx.303)
- Windows: git for Windows is found behind a scoop shim (`<scoop>\\shims\\git.exe` to `apps\\git\\current`), and an unrecognised layout is refused with the resolved path and accepted layouts. (mini-agent-nvnkx.305)
- Windows: a private directory that cannot be owned or given its closed ACL (exFAT, foreign owner) now reports the path and the likely cause. (mini-agent-nvnkx.363)
- Anthropic in-stream `error` events (for example `overloaded_error`) now surface as retryable stream errors, and a stream that ends without a `message_delta` stop reason is a retryable "stream ended" error instead of a finished turn with zero usage (mini-agent-nvnkx.306).
- OpenRouter mid-stream error chunks (a top-level `error` plus `finish_reason: "error"`) end the stream with an error instead of a silently truncated successful answer (mini-agent-nvnkx.307).
- OpenRouter usage reads `completion_tokens_details.reasoning_tokens`, for blocking and streamed responses (mini-agent-nvnkx.308).
- Two streamed tool calls to the same tool that share an index but carry distinct ids stay separate calls instead of merging into one with invalid arguments (mini-agent-nvnkx.309).
- Gemini: an unknown `finishReason` or `blockReason` no longer fails the whole stream (mini-agent-nvnkx.310); a blocked prompt (`promptFeedback.blockReason`) is reported as an error naming the reason, and SAFETY/RECITATION/BLOCKLIST/PROHIBITED_CONTENT/SPII stops produce the stop-reason notice (mini-agent-nvnkx.311); a `functionCall` without `args` is accepted as `{}` (mini-agent-nvnkx.312).
- Gemini tool schemas: unsupported `format` values fold into the description, untyped properties become `string`, non-string enums are dropped, and `required` is pruned to surviving properties (mini-agent-nvnkx.195); self-referential or mutually recursive `$ref` schemas, and missing or unsupported references, become permissive object nodes instead of overflowing the stack or failing every request (mini-agent-nvnkx.194).
- OpenAI Responses and Copilot Responses streams that end without `response.completed` are retryable "stream ended" errors instead of finished turns with no usage (mini-agent-nvnkx.197); Copilot `response.incomplete` keeps its raw event, so `max_output_tokens` truncation continues automatically (mini-agent-nvnkx.196).
- Provider stop reasons are normalised (`StopReason`) and reported per completion call: a refusal or content filter (Anthropic `refusal`, OpenAI `content_filter`, Gemini safety stops) prints one visible notice, `pause_turn` continues the turn, and `model_context_window_exceeded` prints a notice (mini-agent-nvnkx.35).
- Chat Completions requests send the generated `prompt_cache_key` and the global `reasoning_effort` default only to the built-in OpenAI endpoint and Azure, not to custom gateways; an explicit `null` in `extra_body` removes a generated default (mini-agent-nvnkx.33).
- Responses requests send `store: false` by default while encrypted reasoning content is requested; `[reasoning] store = true` opts back in (mini-agent-nvnkx.204).
- The configured `[reasoning] effort` now reaches non-Claude OpenRouter models as `reasoning.effort` (mini-agent-nvnkx.156).
- Custom command placeholders follow the skill rules: `$ARGUMENTS[N]` works, positional `$N` is skipped in fenced code and stays literal without arguments, `$$` escapes, and arguments are appended as `ARGUMENTS: ...` when the template has no placeholder; an `@word` that names no workspace file stays literal text instead of failing the command (mini-agent-nvnkx.75, .76, .74).
- Bundled prompts and themes copied into the user directory are refreshed silently on upgrade when never edited (install manifest with its own version marker, every launch mode), `auto_update_prompts`/`auto_update_themes = true` apply in headless and ACP runs, and the question is asked only when files really differ (mini-agent-nvnkx.343).
- `--load-prompt` no longer inherits the default prompt's `[prompt_to_model]` route (mini-agent-nvnkx.352).
- `/model` refuses an id missing from a known provider listing and suggests near matches (`/model --force <id>` overrides); `/provider` refuses a switch to a provider with no default model that cannot take the current id; `/prompt` restores the model and provider a routed prompt replaced when another prompt is selected or the prompt is cleared, and a failing route leaves the previous prompt active (mini-agent-nvnkx.294, .298, .292).
- A repeated bare `/export` writes the next numbered file instead of refusing (mini-agent-nvnkx.295).
- SEARCH/REPLACE input with a missing REPLACE marker or a malformed later marker is rejected whole instead of writing marker lines or dropping a block (mini-agent-nvnkx.20).
- An empty REPLACE section deletes whole lines instead of leaving a blank line (mini-agent-nvnkx.21).
- A space-indented SEARCH matching tab-indented source keeps the file's tab indentation in the replacement, or fails when the mapping is not uniform (mini-agent-nvnkx.22).
- A UTF-8 byte-order mark is preserved across read, hashedit/similarity edits of line 1 and write overwrite (mini-agent-nvnkx.23).
- `read` treats NUL bytes in the first 8 KiB of an otherwise valid UTF-8 file as binary, like `grep` (mini-agent-nvnkx.25).
- Diff previews use a linear-space Myers diff and split distant changes into hunks, so large rewrites no longer fall back to a coarse delete/re-add preview; the input cap is 16 MiB (mini-agent-nvnkx.247).
- Headless `--stream-json-control`: an `interrupt` that arrives right behind its user message (before the turn starts listening) now still cancels that turn instead of being acknowledged and lost, and an `interrupt` with no turn running or queued is answered with an `error` response (mini-agent-nvnkx.353).
- ACP `ask_user` clarifications no longer offer the answers as `allow_once` permission options, so a client that auto-approves permission requests cannot answer the model's question unseen: the first allow option parks the turn (answer in a new message) and the choices are reject-kind options; a cancelled or declined synthetic Clarification call is now closed as failed (mini-agent-nvnkx.283, mini-agent-nvnkx.282).
- ACP closes tool calls it announced but never got a result for (provider stream failure, turn error, cancellation) as failed with an "interrupted" note, and relays results that beat a cancellation (mini-agent-nvnkx.281).
- ACP `session/load` of an id the process still holds replaces the idle in-memory session with the saved copy, and at the session cap the least recently used idle session (no turn, schedule, pending question or background task) is evicted instead of refusing every new session (mini-agent-nvnkx.279).
- ACP `session/load` restores the session's model, effort and persona (saved with the session, re-validated on load; an unavailable one is named in an agent message and the session stays on its route), replays the stored edit/write diffs with the results, and sends the restored plan, context meter and title before the response (mini-agent-nvnkx.278, mini-agent-nvnkx.277, mini-agent-nvnkx.280).
- The ACP TCP/TLS listener keeps accepting after the authenticated peer disconnects (its sessions stay dormant until reloaded with `session/load`; `--idle-exit-secs` bounds the wait), accepted connections enable TCP keepalive, and a write that makes no progress for 120 s (a client that stopped reading, over stdio, TCP or TLS) closes the connection so its turns are cancelled instead of queueing output without bound (mini-agent-nvnkx.275, mini-agent-nvnkx.276).
- A panic inside one ACP turn answers that prompt with a `-32603` error and leaves the connection and every other session running (mini-agent-nvnkx.274).
- ACP permission modes the managed policy forbids are no longer listed in the mode picker, `session/set_mode` refuses them with the managed message instead of confirming, and the initial mode is clamped (mini-agent-nvnkx.228).
- ACP pending-call previews are bounded per session (one busy session cannot evict another's edit preview) and tool-result failure status is joined to stored rows in arrival order, so identical outputs with one failure replay with the right status (mini-agent-nvnkx.284).
- ACP `/tasks` rows and completion notices show each task's label, persona and child count, and `/tasks result|cancel` accept an unambiguous id prefix (mini-agent-nvnkx.229).
- The ACP `model` picker also lists baked catalogue models of providers with a usable credential (after the quick models, at most 128 entries; providers denied by the managed policy are left out) as `catalog:<provider>/<model>` (mini-agent-nvnkx.230).
- A provider `401` on a ChatGPT or Copilot login drops the cached token, acquires a fresh one and resends once instead of replaying the rejected token until its local expiry (mini-agent-nvnkx.198).
- A network error or 5xx while renewing a ChatGPT/Copilot token is typed transient, retried like a model-request error, and no longer says to sign in again; only a refused grant keeps the re-login hint (mini-agent-nvnkx.199).
- Building a ChatGPT/Copilot client, `/login` status and provider switches read the credential record without the lock instead of failing "busy" while another instance refreshes (mini-agent-nvnkx.200).
- Copilot and ChatGPT errors for a model the plan or organization does not enable (`model_not_supported`, `model_not_found`, `unsupported_api_for_model`) or a content filter get authored sentences instead of the generic account text (mini-agent-nvnkx.205).
- A refused Copilot token exchange (HTTP 401/403/404) explains that the endpoint is limited to approved integrations and names the token fallbacks; live verification against github.com is still pending (mini-agent-nvnkx.207).
- Bedrock credential-chain failures say which class failed (no credentials, timeout, provider error) and an expired SSO session names `aws sso login --profile` (mini-agent-nvnkx.314).
- A 404 or 400 that says the model or its endpoints cannot call tools, an OpenRouter data-policy 404 and a wrong-path 404 no longer tell you to run /models, HTTP 402 is treated as exhausted credit, and OpenRouter models whose `supported_parameters` lack `tools` are hidden from the agent model list (mini-agent-nvnkx.42).
- PDF text extraction now reads text drawn inside Form XObjects (nested, with their own resources and `/Matrix`, bounded in depth and count, cycle-safe), counts images painted inside forms, and notes forms it cannot read (mini-agent-nvnkx.233).
- PDF simple fonts honour `/Encoding /Differences` through a compact Adobe Glyph List subset (ligatures expand to `fi`/`fl`, `uniXXXX` names) and `StandardEncoding` for non-symbolic Type 1 fonts without an encoding; codes with no Unicode mapping (composite fonts without ToUnicode, unknown glyph names) are counted per font and reported as a page note instead of vanishing silently (mini-agent-nvnkx.234).
- PDF object streams are expanded newest-first by file offset and a compressed object replaces a direct one only when its container is later in the file, so incrementally saved PDFs give the same, newest revision on every run (mini-agent-nvnkx.235).
- `notebook_edit` by `cell_index` now requires a current cell view from `read` (size and modification time unchanged since) and otherwise refuses with a re-read hint, so an autosave or out-of-band cell insert cannot redirect the edit; `cell_id` edits are unaffected (mini-agent-nvnkx.237).
- `notebook_edit` keeps the file's own key order for the root and every cell (Colab, hand-written and converter-generated notebooks no longer get every cell reordered by a one-cell edit); inserted cells follow the nbformat key order (mini-agent-nvnkx.238).
- Notebooks with missing, duplicate or invalid cell ids open instead of being refused: the cell view marks the cells (`id missing`, `(duplicate)`) with one notice, edits by `cell_index` work, an ambiguous `cell_id` is refused naming the cells, and untouched ids are never rewritten (mini-agent-nvnkx.239).
- `notebook_edit` results name the affected index, the new cell's id and the cell count when the preimage may be disclosed, and `replace` accepts `cell_type` to convert a cell (outputs and `execution_count` are dropped when leaving code and added when entering it) (mini-agent-nvnkx.241).
- `read` downscales images that are within the 5 MiB / 8000 px limits but exceed 2000 px on the long edge or 1 MiB (GIFs only for pixels), keeping the `resized from` note; small images stay byte-identical and `full_resolution:true` keeps the original pixels (mini-agent-nvnkx.242).
- `task` calls that name a read-only persona (`explore` or any persona that is not `mode: write` and has no memory, hooks or MCP servers) share the tool lane like an argument-free call, so a model that writes `"agent_type":"explore"` still overlaps with other readers (mini-agent-nvnkx.243).
- Cached input is priced at the cache-read rate on OpenAI, Gemini, OpenRouter and Copilot routes (and cache writes at the write rate when known), so budgets and `/cost` match provider invoices; OpenRouter live listings now supply `input_cache_read`/`input_cache_write` (mini-agent-nvnkx.32).
- The model catalog refreshes from models.dev every 7 days by default (`models_catalog_refresh_days = 0` opts out; announced once), the weekly refresh workflow is live in-repo, and the OpenAI and Gemini default models follow the catalog (`gpt-6.1-sol`, `gemini-3.8-flash`) (mini-agent-nvnkx.36).
- Context windows come from OpenAI-compatible and Copilot model listings (`context_length`, `context_window`, `max_context_length`, `max_model_len`, `meta.n_ctx_train`, `capabilities.limits.max_context_window_tokens`), and a session on the 128k fallback adopts the listed window instead of printing the fallback notice (mini-agent-nvnkx.38).
- Retry hints keep `anthropic-ratelimit-*-remaining` and `x-ratelimit-remaining-*`, so a 429 waits only for the exhausted bucket (mini-agent-nvnkx.39).
- Gemini thinking controls follow the model's major version (3 and later, `gemini-4-*`, and the `-latest` aliases use `thinkingLevel`) instead of the `gemini-3`/`gemini-2.5` name prefixes (mini-agent-nvnkx.40).
- A capped session survives an interrupted or dropped stream: the unfinished request is settled as an upper-bound receipt (prompt bytes/3 plus the output cap) and a later successful ledger flush clears a failed-write latch (mini-agent-nvnkx.159).
- `/cost` totals report `uncached input / cached / cache write / output` per each row's provider rule, and an uncapped unpriced session is told which tokens are unpriced instead of that requests are blocked (mini-agent-nvnkx.289, .290).
- The OpenRouter price list is awaited for a bounded time (5 s headless, 1.5 s interactive) instead of being discarded, and a capped OpenRouter run with no price warns that the cap cannot be enforced (mini-agent-nvnkx.150).
- Rolling-compaction summarizer usage is charged at the `compaction_model`'s prices in the session total (mini-agent-nvnkx.165).
- Headless and ACP sessions calibrate the context estimate from the turn's provider usage and take the built preamble's size as prompt overhead, so the compaction gate fires where the TUI's does (mini-agent-nvnkx.163).
- The `web_fetch`/`web_search` network deadline no longer runs while an approval prompt is open, so a slow answer is not turned into `fetch timed out`; the prompt has its own 10-minute bound and says the approval expired, and the destination is re-resolved (and re-asked only if it changed) after a wait over 3 s (mini-agent-nvnkx.232).
- `web_fetch` Markdown no longer splits headings, links, list items or table rows at source line breaks (mini-agent-nvnkx.28), and decodes the HTML 4 named entities (`&mdash;`, `&rsquo;`, `&hellip;`, `&copy;`, `&eacute;`, ...) once (mini-agent-nvnkx.29).
- Sandbox failure notes now also cover failed background jobs polled with `job_status` and commands that hit their deadline, recognise resolver/npm/cargo/proxy spellings (`Temporary failure in name resolution`, `ENOTFOUND`, `EAI_AGAIN`, `failed to lookup address information`, `CONNECT tunnel failed`), and state that the network is denied instead of "may be"; the shell tool description mentions the denied network (mini-agent-nvnkx.69).
- `--model` and `MINI_AGENT_MODEL` resolve a `[quick_models]` name like config `model` does; `--model` with `--quick-model` on the command line is a usage error (mini-agent-nvnkx.351).
- Headless `-p` runs write the session (with the prompt) before the first model request, so a run killed by a timeout leaves something `--continue` can load, and SIGHUP (and Windows ctrl-break/close) cancels the turn and saves it like SIGTERM (mini-agent-nvnkx.269, .58, .226).
- A command-line `--model` applies to a resumed session (`--continue`/`--session`) as `--resume-model`, and a differing command-line `--provider` is refused with a pointer to `--resume-provider`, instead of both being ignored (mini-agent-nvnkx.212).
- `--no-session` runs no longer offer `memory_write`/`memory_edit`, so an ephemeral run leaves no durable memory (mini-agent-nvnkx.153).
- Headless `files_changed` no longer lists the sandbox's containment sentinel files (mini-agent-nvnkx.152).
- Default headless stderr no longer carries the withheld-built-in-LSP warning or the ignored-`%%grant=` warning (now debug logs) (mini-agent-nvnkx.154).
- `--accept-all` help states that it selects standard mode (shell and web still ask) (mini-agent-nvnkx.73).
- The `task` tool description and the system prompt share one delegation rule (read known files directly; delegate unknown search spaces), and the background start message says the result is announced and to wait once with a long `wait_secs` (mini-agent-nvnkx.175).
- A project layer adds to, rather than replaces, `permission-deny` and `permission-ask` rules (mini-agent-nvnkx.344).
- Global-only keys in a project config are dropped before the trust prompt with a warning naming the key (mini-agent-nvnkx.350).
- Saving settings keeps `config.json` as JSON and keeps `config.toml` comments and key order; MCP add/remove and saved quick models edit the file in place (mini-agent-nvnkx.346, .347).
- The project-config trust store is updated under a lock, so concurrent sessions keep each other's approvals (mini-agent-nvnkx.357).
- The "root assets were not loaded" notice no longer lists `.mini-agent/config.toml`, which is loaded (mini-agent-nvnkx.354).
- A symlinked or read-only global config loads (owner and mode checked, never chmod-ed) instead of exiting (mini-agent-nvnkx.192).
- `managed-settings.json` and, on Windows, `managed-config.toml` must be administrator-owned; a planted file loads no hooks and fails closed (mini-agent-nvnkx.221).
- Setup wizard: saving an existing custom provider keeps its headers, timeouts, model and prices; an empty key clears the stored key; keys are trimmed; unknown provider types are rejected (mini-agent-nvnkx.222).
- JS `write_file` creates missing parent directories inside the write roots (symlinked components are refused) (mini-agent-nvnkx.320).
- A complete JS `read_file`/`read_files` now counts as the read that authorizes `write_file` on the same unchanged file (mini-agent-nvnkx.321).
- A failing JS `read_files` item throws an error with `e.index` instead of an anonymous code (mini-agent-nvnkx.322).
- JS `read_file` decodes BOM-marked UTF-16 and drops a UTF-8 BOM; other non-text files throw `not_text` with a hint; `json_exact` and `toml_parse` ignore a leading BOM (mini-agent-nvnkx.323).
- A JS script that ends without a value now returns a fixed note instead of an empty result (mini-agent-nvnkx.326).
- JS `fetch` returns a redirect as its status plus `location` instead of failing as `denied`, truncates bodies over 1 MiB (`truncated`), decodes other charsets (`lossy`) and reports DNS failure as `dns_failed` (mini-agent-nvnkx.319, mini-agent-nvnkx.327).
- `yaml_stringify` keeps the document order of integer-like keys from `yaml_parse`, and `xml_build` keeps text and child order of mixed content from `xml_parse` (mini-agent-nvnkx.332, mini-agent-nvnkx.331).
- An Anthropic TUI session no longer stops saving after its first turn: the idle title, `/rename`, permission and schedule changes, usage charges and `/undo`, `/redo`, `/clear` and `/new` are republished as new revisions under the same retired owner (kept across them), so the next save and prompt succeed instead of failing with "native context snapshot changed before publication" or exiting with "unattributed or replaced shared observation state" (mini-agent-nvnkx.262, .263).
- A native session left in flight by a dead writer (SIGKILL, crash, or a quit before the first prompt) resumes: the new process that claims its lock restarts the thinking chain from the transcript with a one-line notice instead of refusing startup, `--fork-session` and `/sessions`. The TUI now retires its idle startup ticket to a healthy checkpoint, and a brand-new interactive session writes no file before its first prompt; `--continue` skips sessions that never received a prompt (mini-agent-nvnkx.209, .210).
- A failed native checkpoint write no longer ends the conversation for the process: the same writer restarts a new epoch from the transcript on the next save or prompt (mini-agent-nvnkx.266). A native session continued on a non-Anthropic model (`/model`, `--resume-provider`) keeps saving (mini-agent-nvnkx.264). ACP restarts a refused chain (cancelled or failed turn, bounds) before the next prompt as the TUI does (mini-agent-nvnkx.265).
- TUI `/fork` of an Anthropic session publishes the copy through its own owner, and switching sessions rebinds the idle owner, startup ticket and blocked state to the entered session, so prompts, restarts and exit work after `/fork` and `/sessions` (mini-agent-nvnkx.267, .268).
- Session saves keep working on filesystems without advisory locks (legacy sessions are replaced atomically, the degraded state is reported once, a native-bearing file is never replaced) (mini-agent-nvnkx.211). Deleting a session from `/sessions` also removes its lock file (mini-agent-nvnkx.54).
- The prompt editor moves and deletes by grapheme cluster: Backspace, Delete, Ctrl+D, the arrows and Vim `h`/`l`/`x` treat a ZWJ emoji family, a flag, a skin-tone emoji or a base letter with combining marks as one unit (mini-agent-nvnkx.85).
- Ctrl+U and Ctrl+K kill to the start or end of the current line, and join lines at the edge, instead of clearing the whole draft (mini-agent-nvnkx.86).
- Pasted tabs stay in the prompt text and reach the model byte for byte; the input box draws them as four columns (mini-agent-nvnkx.87).
- Prompt undo is bound by default to Ctrl+_ (also Ctrl+/ and Ctrl+7) and snapshots are always recorded, one step per typed word (mini-agent-nvnkx.90).
- The `@` file picker ranks matches (file-name matches first, fuzzy subsequences allowed, shorter paths first) instead of taking the first 50 substring hits, and lists root dot-files such as `.gitignore`, `.env.example` and `.gitlab-ci.yml` unless the ignore rules or the credential-file policy exclude them (mini-agent-nvnkx.251, .258).
- Ctrl+R history search matches the whole entry rather than its first 200 characters, and long entries with equal previews stay distinct (mini-agent-nvnkx.259).
- Permission, question and plan/git prompts arm only after a quiet period: every discarded key restarts the 350 ms window, so a user still typing a queued draft cannot answer them by accident (mini-agent-nvnkx.250).
- A late OSC 11 background reply can no longer arrive as typed input: startup waits for the terminal's Primary Device Attributes answer instead of a fixed 150 ms (mini-agent-nvnkx.288).
- An open picker is no longer drawn over a permission, question or chain prompt (mini-agent-nvnkx.260).
- Input that starts with a file path (`/etc/hosts what is this?`, a dragged `/Users/me/x.png`) is a prompt, also while a turn runs, not an unknown slash command (mini-agent-nvnkx.254).
- Ctrl+V with no clipboard image pastes the clipboard text (`pbpaste`, `wl-paste`, `xclip`) or says there is nothing to paste, instead of reporting an unavailable platform; a missing Linux image target is "no image" (mini-agent-nvnkx.255).
- macOS and Windows clipboard image helpers accept PNGs up to the 24 MiB raw bound so large Retina screenshots reach the downscaler (mini-agent-nvnkx.249).
- Copying selected text over SSH or inside tmux uses OSC 52 or `tmux load-buffer -w` instead of the remote machine's clipboard helpers, names the route in the notice, refuses payloads too large for OSC 52, and `MINI_AGENT_CLIPBOARD=auto|osc52|helper|tmux` overrides the choice (mini-agent-nvnkx.285).
- Fixed: a cancelled ACP turn that already ran tools keeps the prompt, the completed calls and results (calls without a result closed as unknown) and an interruption marker in history; the runner reports them before it stops (mini-agent-nvnkx.272).
- Fixed: stored OpenAI provider item ids and reasoning replay only on the provider (and, for encrypted blocks, the model) that issued them, so `/model` to another provider no longer sends `rs_`/`fc_` items to it; the history cache is keyed by provider and model (mini-agent-nvnkx.161).
- Fixed: context-length errors from llama.cpp (`exceed_context_size_error`), LM Studio and xAI (`maximum prompt length`) are recognised, so they get the `/compress` hint, are not retried and trigger compaction (mini-agent-nvnkx.37).
- Fixed: a resumed subagent keeps its whole conversation (the returned history starts with the history it was given), so a second resume and a `SubagentStop` continuation see the earlier tool results (mini-agent-nvnkx.10).
- Fixed: a subagent that fails on a stream error, or finishes with no final text after tool work, keeps its history, tool log and turns; the empty-final case gets the tool-free write-up used for an exhausted turn budget (mini-agent-nvnkx.15, .14).
- Fixed: images kept across a compaction are sent as identity lines to a model the catalog marks as having no image input, and `/model` says so once (mini-agent-nvnkx.297).
- Fixed: headless mid-turn pressure counts the completion's output and the estimated results just appended, and falls back to the session estimate when the provider reports no usage; the TUI and ACP count the completion's output (mini-agent-nvnkx.164).
- Fixed: a turn whose tool work is done but whose final text is empty gets one nudge and then ends normally with `(no closing message)` instead of failing; the empty-response counter resets on text or a tool call (mini-agent-nvnkx.13).
- Fixed: a verification retry or blocking `Stop` hook starts the response over, so the turn's result is the last answer, not two answers glued together; headless text mode separates them with a newline (mini-agent-nvnkx.12).
- Fixed: output-truncation continuation instructions are host rows; the TUI stores a host instruction when it happens (after the answer it followed, before the work it caused) and headless runs persist verification, hook and truncation instructions between the two answers (mini-agent-nvnkx.11).
- Fixed: the steering checkpoint failure reports the messages of every stream of the turn, not just the current one (mini-agent-nvnkx.16).
- Fixed: a call that completed and was reported is no longer recorded as "outcome unknown" when the user interrupts before the UI read its result event (mini-agent-nvnkx.166).
- Fixed: the loop guard lets an identical failing call run again after a `job_status` poll or eight other tool results, so polling for a port, CI run or lock is not blocked for the rest of the turn (mini-agent-nvnkx.19).
- Shell calls with `workdir` are checked on the plain command with the directory as a separate field: built-in and configured allows, session prefix grants and the read-only classifier (confined to the directory) now match, so `cargo test` or `ls` with a `workdir` no longer prompt every time; an "always" approval stays per directory and a deny rule still wins (mini-agent-nvnkx.60).
- Retired file-checkpoint records and their preimage blobs are reclaimed on compaction, conversation rewind and file restore, so a long-lived session no longer hits `max_records`/`max_total_bytes` from history that can never be restored (mini-agent-nvnkx.47).
- File rewind says up front that Windows cannot restore files and stops capturing preimages there, instead of failing at restore time (mini-agent-nvnkx.57).
- Project memory is keyed on the Git repository's main worktree, so linked worktrees and subdirectories of one repository share their notes (mini-agent-nvnkx.53).
- A changed memory block is sent to the model as removed and added lines under their section heading instead of a byte-offset patch; older recorded patches still replay (mini-agent-nvnkx.217).
- A forked session (`--fork-session`, lock-contention fork, cross-workspace resume) gets its own copies of the source's spill files and rewritten references, so they stay readable and survive deleting the source (mini-agent-nvnkx.218).
- The goal gate no longer counts `goal_report`, `todo_write`, memory writes or the `task` call itself as workspace changes, so a blocked goal stops after `blocked_rounds` rounds and a refused `task` parks the goal on the setting that needs the user (mini-agent-nvnkx.333)
- Context compaction (`/compact` and automatic) no longer cancels running background tasks: they keep running and their file-checkpoint launch rows move with the compacted history (mini-agent-nvnkx.176)
- The resumable-child store serializes each history once on the blocking pool and coalesces a fan-out of children into one debounced file write instead of a full rewrite per child on the async executor (mini-agent-nvnkx.340)
- A goal whose judge stays unavailable on an `impossible` claim parks as judge-unavailable after three rounds, like a `met` claim (mini-agent-nvnkx.339)
- `/wt-merge` is local by default: it no longer fetches every remote or pulls into the target, reports how far the target is behind its fetched upstream, ignores ignored files in the main checkout, refuses untracked files only when they collide with a merged path, restores the stashed changes after the squash lands, and writes `Merge worktree <branch>` with the source commit subjects instead of Git's squash text (mini-agent-nvnkx.216, .215, .318)
- A `SubagentStop` hook's continuation sends only the hook's reason when the child's history already ends with its answer, instead of the answer a second time as a user turn (mini-agent-nvnkx.342)
- The goal judge's last unquoted `VERDICT:` line decides: quoted transcript text and tentative earlier lines no longer complete or fail a goal (mini-agent-nvnkx.341)
- A resumed session is told once that background shell jobs and tasks started by the previous process are gone (mini-agent-nvnkx.270)
- Fixed: a headless run no longer panics with "JoinHandle polled after completion" when the OpenRouter pricing refresh finishes inside its wait (`finish_within` awaited the finished handle a second time).
- Fixed: the Windows MSI adds its install directory to `PATH` (user `PATH` per-user, system `PATH` for `ALLUSERS=1`, removed on uninstall), so the install guide's `mini-agent --version` step works in a new shell; the release smoke resolves `mini-agent.exe` by bare name and checks the entry is removed (mini-agent-nvnkx.301).
- Fixed: agent markdown separates paragraphs with a blank row, shows inline code as a colour span without backticks, keeps the quote bar for text after a nested blockquote, lays out the first reply row after the `< ` marker instead of re-wrapping it, and styles the line still being streamed (inline markdown, code fences) (mini-agent-nvnkx.83, .84, .96, .97, .98).
- Fixed: `/export` Markdown writes user and assistant messages as Markdown with raw HTML and unsafe links neutralised and notes each compaction and its sidecar (mini-agent-nvnkx.56).
- Fixed: a panic on a background thread no longer tears the terminal down under the running TUI; the crash report path is shown in the feed instead (mini-agent-nvnkx.253).
- Fixed: `--log-file` logs and the `-v` file contain no ANSI escapes, an explicit `--log-file` is appended to (with a run marker) instead of truncated, and old auto-named `-v` logs and crash reports are pruned to the newest 20 and 14 days (mini-agent-nvnkx.155, .227).
- Fixed: whitespace-only assistant text before a tool call is no longer stored or replayed, and existing rows of that kind replay cleanly (mini-agent-nvnkx.162).
- Fixed: Ctrl-C closes an interrupted foreground shell call with what it printed instead of "outcome unknown" (the run is aborted and retired before unresolved calls are closed) (mini-agent-nvnkx.160).
- Fixed: inputs queued while a run ends in an interrupt or error are returned to the editor (or the history and kill ring) instead of being dropped (mini-agent-nvnkx.291).
- Fixed: a refused file rewind no longer cancels background tasks and saves the session (mini-agent-nvnkx.293).
- Fixed: `/share` records its abort handle before the upload task can clear it (mini-agent-nvnkx.261).
- Headless `-p` runs no longer start the default models.dev catalog refresh (or print its notice) unless `models_catalog_refresh_days` is set, and wait at most 250 ms for a provider model-listing context-window probe instead of 5 s.

### Added

- Opt-in `api_key_commands` (per provider, built-in or custom): a trusted argv command prints the API key or bearer token, cached for a configurable TTL and re-run once on a `401` before the request is resent, so short-lived gateway tokens no longer end a session. No shell, bounded timeout and output, run outside the model sandbox, trust-gated for project config, and failures never echo command output (mini-agent-toywy).
- `user_instruction_files = true` (default off, trust-gated for project config) also reads `~/.claude/CLAUDE.md` and `~/.codex/AGENTS.md` as user-level instructions after mini-agent's own global `AGENTS.md`, under the shared context-file budget and the global file's captured read; `/context` shows their full paths (mini-agent-4l9rf).
- `.claude/CLAUDE.md` and `.claude/rules/**/*.md` are now read like Claude Code's modular project instructions: unconditional rules load with the root context, and rules whose `paths:` frontmatter lists globs are delivered the first time a tool touches a matching file, through the same trust gate, budget and data framing as a nested `CLAUDE.md` (mini-agent-dzrup).
- `-p --output stream-json` `system` records now describe the effective run: `init` gains `subtype`, `cwd`, `permission_mode` and `sandbox`, and a new `capabilities` record lists the model's tool names and each configured MCP server's connection status (with a credential-free error for a failed one) (mini-agent-f71r6).
- Managed `mcp.allowed_servers` / `denied_servers` entries can be tables pinning `command` and `args` or `url`
  next to the name, so a same-named user or project server with another launch spec is refused; bare
  names keep matching by name only (mini-agent-pqeki).
- Managed policy `[sandbox]` gains `max_profile`, `max_network`, `allowed_hosts` and `forbid_home_mounts`: user, project
  and CLI settings can no longer widen the sandbox beyond them; `--sandbox-profile` above the ceiling is refused
  and `/doctor` lists the pins (mini-agent-hjg3d).
- `shell` `background=true` accepts `monitor=<regex>`: matching lines of the running job queue rate-limited notices (first line, match count, log path; at most 1 per 5 s and 20 per job) delivered like completion notices, including the idle wake (mini-agent-1cg19).
- Built-in language servers for Java (`jdtls`), C# (`csharp-ls`), Ruby (`ruby-lsp`), PHP (`intelephense`), Kotlin
  (`kotlin-language-server`), Swift (`sourcekit-lsp`) and Zig (`zls`), used only when on PATH (mini-agent-f8tdh).
- `job_status action=wait` takes `until=<regex>` and returns as soon as new output matches, reporting the
  matched line (mini-agent-8o0kx).
- Model-authored shell commands start with `PAGER`/`GIT_PAGER`/`GH_PAGER=cat`, `GIT_TERMINAL_PROMPT=0` and a
  no-op `GIT_EDITOR`/`GIT_SEQUENCE_EDITOR` so pty and editor-launching commands fail fast instead of hanging;
  `shell-env` overrides them (mini-agent-aseut).
- Administrator-managed policy layer: a root-owned `managed-config.toml` (permission deny rules, selectable
  security modes / yolo ban, forced sandbox, MCP and provider allow/deny lists) is applied after every other
  source; flags, project config and prompt directives that widen it are refused naming the file, and
  `/doctor` shows the managed source (mini-agent-33500).
- The permission prompt has a `t` (deny and tell the model why) path; the note, or an opted-in
  `PermissionRequest` hook's deny reason, reaches the model as the tool-denial text via the new
  `UserDecision::DenyWithReason` (mini-agent-rirdm).
- When the shell line cap omits lines and the byte cap did not, the full output is saved to a private
  log named in the footer (mini-agent-iypjy).
- Agent hook file reads (`hooks_agent_read_files`) now obey `read` permission rules (deny and ask
  both refuse), `.gitignore`/`.ignore` and a wider credential list (mini-agent-m9txi). `update`
  and `install.sh` pin build-provenance verification to the release workflow and tag
  (mini-agent-tn2d8). `skills_extra_dirs`/`--add-dir` expand `~`, resolve relative entries against
  their config file and report every dropped entry (mini-agent-yxhsr); `add_dir_tool_access` (off by
  default) lets the file tools reach `--add-dir` directories under the normal permission rules
  (mini-agent-5y1p9). MEMORY.md keeps half the injection budget against long daily logs, with a
  startup notice when a section is cut (mini-agent-fl1s9); invalid UTF-8 in memory files is
  decoded lossily with a warning instead of hiding the file (mini-agent-y05zj). `.claude/skills`
  packages load without full frontmatter (mini-agent-7wwkr). `project_root_discovery` (off by
  default) starts at the nearest `.git` ancestor; otherwise a notice names the skipped root assets
  (mini-agent-ucpw0).
- `read` hands scanned and figure-only PDF pages to Anthropic, OpenAI Responses and Gemini models as
  one provider-native PDF document block holding only those pages (catalogued vision models only;
  encrypted, oversized or unextractable files fall back to page images). rig's `ToolResultContent`
  gained a `Document` variant for it (mini-agent-totd8).
- MCP `oauth.client_id` now works: login uses the pre-registered client without dynamic registration
  (public client by default; a confidential client reads its secret from
  `MINI_AGENT_MCP_OAUTH_CLIENT_SECRET_<SERVER>`, where `<SERVER>` is an injective encoding of the server name so no two names share a secret; mini-agent-ipcr6), and a server without registration and without a
  client id fails with guidance (mini-agent-sgg3v).
- The `instructions` from each MCP server's `initialize` result are added to the system prompt as
  bounded (2 KiB per server, 8 KiB total), fenced untrusted text with a truncation notice
  (mini-agent-l6u7o).
- `read_mcp_resource` continuation pages reuse the first read for two minutes (one server request,
  one permission decision) and show a `content_hash`; a changed resource is reported
  (mini-agent-0kbkd). `list_mcp_resources` continuation hints name `server=` so paging an unscoped
  listing no longer skips other servers' entries (mini-agent-b9g1r).
- `--mcp-server-timeout <secs>` and `--mcp-server-max-runs <n>` (defaults 1800 and 4, shown in the
  `run` tool description); a timed-out `run` is stopped with SIGTERM first and reports the child's
  stderr tail and its saved session id (mini-agent-tu8q0).
- `memory_read` accepts `offset`, `limit` and `tail`, and its truncation marker states the total
  size, remaining bytes and the offset to continue from, so entries appended past 32 KiB stay
  readable (mini-agent-zcipw).
- `claude_user_agents = true` (default off, project-trust gated) also reads `~/.claude/agents`
  below mini-agent's own user agents (mini-agent-xt7qy).
- Claude Code subagent files load when the description is over 160 characters (shortened with a
  notice) or the frontmatter name differs from the file name, and a layer with more than 128
  files loads the first 128 and names the skipped ones (mini-agent-bw4qi).
- Skills with `disable-model-invocation: true` are no longer auto-selected, catalogued or returned
  by `skills_search` (still pinnable with `/name`); `user-invocable: false` hides a skill from
  the `/` picker (mini-agent-glikt).

- Shell: opt-in `shell-inherit-env` / `shell-env` (credential-looking and loader-injection names
  refused, global-only `shell-env-allow-secrets`), `shell-max-background-jobs` (an
  `auto_background` call now runs in the foreground when the job table is full),
  `shell-allow-escalation` (per-command `escalate` with forced approval and audit) and
  `sandbox-network = "allowlist"` with `sandbox-network-hosts` (filtering proxy; macOS Seatbelt and Linux bwrap via a Unix-socket forwarder)
  (mini-agent-wr6xh, mini-agent-tb3zw, mini-agent-a1ive, mini-agent-yz1hr).
- JS `grep` returns `skipped: {large, binary, non_utf8, unreadable}` and decodes lossily like the
  native tool (mini-agent-azgi7).
- ACP: sessions advertise `model` (quick models) and `effort` selectors and `/model`, `/effort`,
  `/cost` commands, and send `usage_update`/`session_info_update`; VS Code adds Select Model and
  Select Reasoning Effort, pages through every saved session when resuming, shows permission
  details in a wrapping modal, and reports or forwards skipped chat references
  (mini-agent-i7zf8, mini-agent-kqsvd, mini-agent-wzr6v, mini-agent-y5cbc, mini-agent-qs0x6).
- ACP: with the new default-off `acp_client_file_access` (project-trust gated) and a client that
  advertises `fs.readTextFile`/`fs.writeTextFile`, `read`, `edit` and overwrite `write` use the
  editor's live text and publish through it, still behind the workspace and permission checks
  (mini-agent-oapz6).
- Context/compaction: a provider context-length rejection compacts once per turn and resumes in the
  TUI and ACP as in headless (mini-agent-cj9oh); TUI mid-turn compaction covers goal/loop rounds and
  `--no-session` (mini-agent-wr9nw); `compaction_model` budgets follow its own window
  (mini-agent-tf54j); `session_retention_days` also prunes at headless and ACP startup
  (mini-agent-5gfko); a `service_tier` with a USD ceiling warns at startup and in `/cost`
  (mini-agent-grngd).
- Hosted web search: new `hosted-web-search-allowed-domains`, `-blocked-domains` and `-max-uses`
  (mini-agent-8fcmp); granular, regex and mode-level `web_search` denies now withhold the hosted
  tool (mini-agent-5zh97).
- Headless/CLI: opt-in `--include-partial-messages` (`text_delta`/`reasoning_delta` stream-json
  events) and `--stream-json-control` (interrupt, tool permission answers and mode narrowing over
  stdin); Ctrl+Z suspends the TUI on Unix; `mini-agent update` verifies build provenance with
  `gh attestation verify`, honours `HTTPS_PROXY`, needs `--allow-downgrade` for older releases, and
  the update notice follows the install channel (mini-agent-skgg9, -zml6o, -x6nc9, -w7046, -17mth,
  -nfj5h, -t5ybs, -gwx1b, -e3bor).
### Skills and subagents (round 9, group A)

- Skill discovery counts only folders that hold a `SKILL.md` toward `skills_max_packages`, shares
  the budget fairly across roots so a large project root cannot hide user roots, and reports the
  limit, config key, skipped count and roots once at startup (mini-agent-hi8rm).

- Subagents with a shell now also get `job_status`, restricted to their own jobs (which are stopped
  when the child ends), plus the parent's `shell_auto_background` and a command-log directory so
  oversized output stays recoverable (mini-agent-eqlme, mini-agent-ysugx).

- The task tool's `agent_type` listing keeps up to 1,000 characters of each agent description
  (was 160) under a 12,000-character combined budget, with an explicit shortened/omitted count
  instead of a silent per-agent cut (mini-agent-767y1).

- Claude Code agent files: `maxTurns`, `mcpServers` (a configured server name grants all its tools,
  inline definitions are never started) and `disallowedTools` (subtracted from the child tool set)
  are honoured; `skills`, `permissionMode`, `background`, `memory` and `hooks` now produce a notice
  naming the behaviour that is not applied (mini-agent-syofy).

- Resuming a saved session now tells the model once that the `[child id: ...]` subagent ids in its
  history are no longer resumable (child conversations are memory-only), instead of leaving dead
  resume ids on offer (mini-agent-csk01).

- Subagent personas can name `git` (read-only: status, diff, log, show, blame, branches,
  stash_list), `lsp_navigate` and `lsp_diagnostics` in `tools`; default closed, parent-eligible
  only, under the parent's permission rules, not for worktree-isolated children (mini-agent-f4ds9).

### Shell and pty jobs (round 7, group P)

- `job_status` input no longer accepts TAB or shell history expansion (`!` followed by text, a
  leading `^`), which an interactive bash rewrote after the permission check (mini-agent-jmtww).
- `job_status action=input` takes a structured `keys` list (`ctrl_c`, `ctrl_d`, `esc`, `up`, `down`,
  `left`, `right`, `tab`, `enter`, `backspace`) rendered by the tool. Ctrl-C/Ctrl-D need no
  permission; Enter judges the typed line; cursor/history keys make the next Enter an opaque edited
  line for policy; Tab on a partly typed line is refused (mini-agent-0i1wh).
- `shell` takes an optional `workdir` (workspace-relative or absolute inside the workspace, symlink
  and `..` escapes refused) for foreground, background and pty commands; `cd` still does not persist
  and the permission key includes the directory (mini-agent-nyp3y).
- On platforms without a pseudo-terminal (Windows has no ConPTY path) the `shell` schema omits `pty`
  and `job_status` omits `action=input` and `keys`, so the model is never offered them; a stray
  `pty=true` fails with a clear message (mini-agent-jguj1).
- On platforms without a pseudo-terminal (Windows has no ConPTY path) the `shell` schema omits `pty`
  and `job_status` omits `action=input` and `keys`, so the model is never offered them; a stray
  `pty=true` fails with a clear message (mini-agent-jguj1).
- Background shell jobs that end on their own queue one bounded completion notice (id, command,
  status, exit code, output tail, log path), delivered once with the next `shell`/`job_status`
  result and the next model request; an idle TUI session is woken (at most 8 in a row). Opt out with
  `shell-job-notifications = false` (mini-agent-cw4f3).

### Security

- `--mcp-server`: a `run` prompt starting with `!` is refused (it ran a raw shell command in the
  child, bypassing permission rules), and `session_id` accepts only exact ids this server returned,
  so other workspaces' saved sessions cannot be resumed by prefix or name (mini-agent-uibxw,
  mini-agent-ksl5z).

- `job_status action=input` refuses C0 control bytes (Ctrl-U, backspace, ESC, DEL, ...) and judges
  the cumulative unterminated line, so a permission rule cannot be evaded by line editing or by
  splitting a command over calls (mini-agent-u4nat).
- `read` of a PDF parses in linear time and within node, font and ToUnicode-entry budgets, with a
  20 s deadline, so crafted unterminated objects or compressed array bombs fail fast instead of
  hanging a blocking thread (mini-agent-ys23r, mini-agent-itjui).
- `job_status action=input` is permission-checked like a shell command (deny rules and manual
  approval apply), its write times out after 5 s and reports bytes accepted, and `pty` output is
  shown without terminal escapes or redraw noise (mini-agent-jj068, mini-agent-y53qh,
  mini-agent-ktcqn).
### Tool layer

- Tool argument structs reject unknown field names (`workdir`, `run_in_background`, `glob`,
  `head_limit`, ...) with an error listing the valid names instead of silently dropping them
  (mini-agent-hj7hy).
- `read` on a PDF now decodes ASCII85, LZW, RunLength and PNG/TIFF-predicted content streams, names
  any stream it still cannot decode (`[page 3: content stream uses JBIG2Decode, not supported]`),
  and calls a PDF scanned only when its pages paint images and run no text operators
  (mini-agent-7qbtw).
- New `tool_concurrency` setting (default 4, clamped to 1..=16) sets how many tool calls of one
  model turn run at once; read/write lanes still serialize conflicting calls (mini-agent-poi3o).
- `grep`, `find_files` and `list_dir` accept `no_ignore` (default false) to include gitignored and
  generated files, and otherwise count and name the ignored entries they skipped
  (mini-agent-hacmm).
- `read` on a scanned PDF (pages that paint images and have no text layer) returns the page images
  (up to 4 per call, JPEG passthrough or PNG) to models that accept images, naming the page of each
  image and how to continue (mini-agent-totd8).
- `read` and `web_fetch` open PDFs encrypted with the standard security handler and an empty user
  password (RC4-40/128, AESV2, AES-256); files needing a real password report `password required`
  (mini-agent-6xx6x). Adds the `aes` and `md-5` crates (RustCrypto, already-shared digest stack).
- `lsp_navigate` waits (bounded) for an indexing server and says "still indexing" instead of
  "No results", retries `ContentModified`/`ServerCancelled` once, and the LSP client advertises
  work-done progress (mini-agent-jayd0). It also gains `incoming_calls`/`outgoing_calls`, a
  preview-only `rename` (needs `edit` permission, changes no file) and `code_actions` (mini-agent-dl2ie).
- `lsp_diagnostics` no longer silently loses files once the diagnostic cache is full: clean entries
  are evicted first, then least recently published, and the project-wide listing appends
  `[N files' diagnostics dropped: cache full]` (mini-agent-643mg).
- `git` diff/log accept revision ranges (`a..b`, `a...b`), `diff` a second revision and `staged`,
  `log` `skip`/`next_skip`/`author`/`grep`, and a new `blame` operation; history-rewriting and
  network operations stay intentionally excluded (mini-agent-kg67c).
- `git commit` gains `signoff`, `allow_empty` and a guarded `amend` (new `git/amend` permission;
  refused when HEAD is already in a remote-tracking ref); commit and tag results state that hooks
  and signing were not run (mini-agent-v7fnv).
- `git status` collapses untracked directories, accepts `paths`, and reports `truncated`/`counts`
  instead of failing past 256 KiB (so stage/commit/restore snapshots work in repos with huge
  untracked trees); `stage` handles directories of many thousands of files (mini-agent-ql57u).
- `list_dir` pages through every entry of a flat directory (the 10,000-entry cap now applies only to
  depth 2-3 trees); `find_files` accepts `offset`/`limit` and names `continue with offset=N`.
- `git` diff/show pages and `job_status` polls are self-bounded (git pages scale under
  `max_result_chars`), so the generic spill no longer cuts them; `job_status` line bounds name the
  omitted byte range.
- Notebook cell views no longer spend one notebook-wide output budget, so later cells' outputs are
  visible by choosing `offset`/`limit`.
- `write` `overwrite=true` on a file too large for one read result now explains the ceiling and
  recommends `edit`/`shell`.
- `read` decodes text with stray invalid UTF-8 bytes lossily (U+FFFD plus a visible warning that
  `edit`/`write` are unavailable) instead of failing the whole file; binary data is still refused.
- `web_fetch` retries transient failures once, caches converted pages for 15 minutes, extracts PDF
  text, and hints when a page converts to almost no text.
### Sessions

- Headless image attachments (`-i`, stream-json image blocks) and `--input-format stream-json` now
  work on a persisted provider-native Anthropic session instead of being refused: the images and
  prompt are one typed user message recorded in the native history, every stream-json turn opens
  and retires its own native context, and `--continue` resumes the same chain. A `SessionEnd`
  hook of such a session runs after each turn (mini-agent-siyos).

- The session catalogue (`/sessions`, `--resume`) writes a small `<id>.index` metadata sidecar for
  every session it reads in full; a session with a current sidecar is listed without reading its
  transcript and is no longer charged against the 256 MiB scan budget, so repeated listings reach
  older sessions. When the listing is limited it now says that older sessions exist and that
  `--session <id-or-name>` loads any of them. Sidecars are hints only (selecting a session still
  reloads and re-validates the real file) and are removed with the session.

- `/btw` tool results now truncate at the configured `tool_result_spill_*` limits, like the main agent.

- Deleting a session (`/sessions delete`, `session_retention_days`) now also removes its private
  tool-output directory (spills, full command logs, `/rewind` preimages), and startup sweeps
  tool-output directories that match no saved session and have been idle for 14 days.

### Context compaction

- A headless turn on a provider-native Anthropic replay session whose prompt pressure crosses
  `mid_turn_compact_threshold` now stops at the tool-batch boundary with an explicit "context is N%
  full" error and its completed tool results saved, instead of running into a provider context error.

- Anthropic five-minute prompt caching now spends its spare cache breakpoints on earlier
  message blocks, spaced 18 blocks behind the tail, so a turn that adds 20+ content blocks (for
  example ten parallel tool calls) still finds the previous request's cache write inside the
  20-block lookback window.

- The default retry policy is now 6 attempts with 500 ms doubling backoff capped at 30 s (was 3
  attempts, 10 s), so a short 529/5xx overload burst no longer ends a turn after about 1.5 s.
  The hard cap of 10 attempts and project-config tightening are unchanged.

- Compaction summary requests are retried when the provider stream fails after the first chunk
  (only the failed rolling request restarts, keeping the earlier work). The 300 s whole-compaction
  cap is now a per-request timeout (default scaled with the summarizer input, `compaction_timeout_secs`
  overrides it), and `compaction_model` names a same-provider `quick_models` entry for a
  faster or cheaper summarizer.

- A provider-native Anthropic session no longer dies at its replay bounds or after a compaction or
  `/model` switch: when the signed thinking chain is near its bounds (64 of 128 frames or 2 of 4 MiB),
  belongs to another model, no longer matches a compacted transcript, or a recoverable refusal
  was saved, the host drops it and continues from the transcript as a new epoch with a one-line
  notice. Between-turn auto-compaction, `/compact` and headless pre-turn compaction now work on such
  sessions instead of being skipped silently or leaving every later prompt failing (mini-agent-9xucp,
  mini-agent-ydugt, mini-agent-9szqw). The manual cache policy's moving spare markers no longer count
  as part of the chain's commitment, which refused the session after about 18 blocks.
- Context-length rejections worded by Gemini ("input token count ... exceeds the maximum number of
  tokens allowed"), Amazon Bedrock ("Input is too long for requested model") and GitHub Copilot
  (`model_max_prompt_tokens_exceeded`, "prompt token count ... exceeds the limit") now get the
  `/compress` hint, reactive compaction and the single retry (mini-agent-n1dwl).
- The default `reserve_tokens` is at least the response cap the model is asked for plus 8000 tokens
  of summarizer headroom (was `window/10` floored at 16,384), so a request sent just under the
  compaction threshold still fits its own `max_tokens` in a 200k-class window (mini-agent-tzdjw).

### Cost tracking

- Provider-hosted web search fees are counted: Anthropic `usage.server_tool_use.web_search_requests`
  and OpenAI Responses `web_search_call` items become `hosted_search_requests` on usage reports and
  ledger receipts, priced at `hosted-web-search-cost-per-1k` (default $10 per 1,000, needs project
  trust) into the session cost, `/cost`, the ledger and `--max-budget-usd` (mini-agent-zoea5).
- Invalid `hosted-web-search-allowed-domains` / `-blocked-domains` / `-max-uses` values are now a
  config-load error (and the OpenAI Responses block-list limitation a visible startup warning)
  instead of silently removing hosted search (mini-agent-cq3om).

- The global usage ledger no longer has a permanent 65,536-record / 64 MiB wall: a full
  `usage.jsonl` is archived as `usage.<seq>.archive.jsonl` and folded into `usage.rollup`, so
  `/cost` and session budgets keep exact all-time totals. A capped run that stops because spend
  cannot be recorded now says "cost tracking failed (<ledger error>)" instead of only claiming the
  USD budget ran out.
### Skills, hooks and ACP (round 3, group C)

- `SKILL.md` frontmatter keys this build does not know (`disable-model-invocation`, `argument-hint`,
  `model`, `hooks`, `paths`, ...) are ignored instead of rejecting the skill; `allowed-tools` may be
  a list and `metadata` any scalars. Rejected skills are reported by name with the reason.
- Skill discovery budgets are per package (1,024 entries, 8 MiB) and per root rather than shared;
  one oversized skill no longer drops the rest. `skills_max_resource_bytes` raises the 1 MiB
  per-resource limit (at most 8 MiB).
- Skill discovery also reads `.agents/skills`, `~/.agents/skills` and `.claude`/`.agents` skills in
  directories between the launch directory and the workspace root.
- Hook handlers `mcp_tool`, `prompt` and `agent` run when `hooks_mcp_tool_enabled` /
  `hooks_model_enabled` are set (default off).
- ACP advertises and expands custom prompt commands (`.mini-agent/commands`, `.claude/commands`).
### MCP

- `.mcp.json` accepts `${VAR:-default}` (literal default when the variable is unset or empty, same
  bounds), `bearerTokenEnvVar` and `envHttpHeaders` for environment-sourced auth headers, and
  reports legacy `"type": "sse"` with a message naming the `http` alternative. `headersHelper` is
  supported only behind the default-off `mcp_headers_helper = true` opt-in (no shell, cleared
  environment, 10 s, bounded JSON output, protected headers refused; project config and `.mcp.json`
  stay trust-gated).
- `mcp_tool_timeout_secs` / `tool_timeout_sec` are now idle timeouts for MCP tool calls: every
  `notifications/progress` from the server restarts the clock, so long-running tools that report
  progress are no longer killed at 120 s. An absolute 30 minute ceiling still applies, and the
  timeout error says whether the idle or the absolute limit fired. In the interactive UI the
  server's progress (`progress[/total]: message`) is shown as a live, throttled, display-only
  preview under the running tool call; the message is reduced to one printable line and never
  reaches the session or the model.
- MCP tools whose input schema exceeds 16 KiB are no longer dropped: examples and then prose are
  stripped, and a schema that is still too large becomes a permissive object schema (the server
  validates), with a startup notice. Servers using `defer = true`/`auto` may list up to 1024 tools
  (eager servers keep 128), and the tool-cap notice now counts and names the omitted tools.
- `list_mcp_resources` skips malformed or duplicate entries individually instead of dropping a
  server's whole resource catalogue, reports how many were skipped or fell past the 128-entry /
  256 KiB bound, and accepts `query`, `offset` and `limit`. `read_mcp_resource` pages long text
  (`offset`/`length`, with a continue marker) instead of refusing above 256 KiB, accepts the same
  textual MIME types as `web_fetch` (YAML, TOML, JavaScript, `+json`, ...), and names the specific
  reason (binary part, non-text MIME type, size limit) when it cannot return a resource.
- `--mcp-server` handles requests while a `run` executes: `ping` is answered, `notifications/cancelled`
  kills the run's child process group and sends no reply, a client `progressToken` receives
  `notifications/progress` heartbeats every 15 s, and up to 4 runs may overlap (a fifth is refused,
  not queued). `run` now returns the child's session id (also as `structuredContent.session_id`) and
  accepts `session_id` to continue that conversation; `--mcp-server-allow-model-override` (default
  off) lets a call pick `model`, and `--mcp-server-allow-cwd-override` (default off) lets a call
  pick a `cwd` inside the server's workspace (canonicalised; traversal and escaping symlinks are
  refused).
### ACP, IDE and headless

- VS Code: opt-in `mini-agent.clientFileAccess` (machine scope, default off) advertises ACP
  `fs/read_text_file` and `fs/write_text_file` and serves them from the live editor buffers,
  confined to the trusted workspace. The Mini Agent server does not yet route its own read, edit
  and write tools through them.
- `mini-agent update [--check] [--release X.Y.Z]` downloads the matching release archive, checks it
  against `SHA256SUMS` with `install.sh`'s fail-closed rules, runs the new binary's `--version`,
  and replaces the installed executable atomically (Unix). It refuses Homebrew, npm, cargo, Nix,
  system-package, VS Code extension, local-build and Windows installs and prints the right command.
  With `update_check = true`, `-p` now prints a one-line stderr update notice from the cached check.
- Headless `-p` accepts images: `-i/--image FILE` (repeatable) and `image` content blocks
  (base64 or path source) on `--input-format stream-json`. They use `/add`'s size limits and
  downscaling, persist as a typed user message, and are refused with a clear error for a model the
  catalog lists as text-only, with a `!` command, or with provider-native session history.
- `--output-format` is accepted as a hidden alias of `--output` (scripts written for Claude Code's
  `claude -p --output-format stream-json`); the docs now use `--output` throughout.
- `!` shell commands now time out after 120 s by default (was 30 s) and accept a per-command
  deadline, `!timeout=300 cargo test` (clamped to 1-600 s). A timed-out command reports
  `timed out after N s` with how to raise it. The 1 MiB output cap is unchanged and is still
  reported as an output-limit stop.
- ACP tool calls now carry a descriptive title (tool plus path, command or pattern), a tool kind,
  file locations for path tools, an `in_progress` update when the tool starts, and diff content:
  edit/write approval dialogs show the proposed change, and results carry the recorded mutation
  as an ACP diff (bounded hunks, marked `_meta."mini-agent-partial"`/`"mini-agent-truncated"`)
  instead of an `agent_thought_chunk`.
- VS Code: chat prompts now carry the references the user attached (files, ranges, #-variables)
  and, with `/selection`, the active selection, as ACP `resource_link`/`resource` blocks. At most
  20 references and 256 KiB are sent, only existing files inside the trusted workspace (symlinks
  resolved), and every dropped or clipped reference is reported in the chat. The ACP server now
  advertises `promptCapabilities.embeddedContext` (text resources only).
- VS Code: tool calls show their title (not the call id) and a fenced result or diff; `Mini Agent:
  Select Permission Mode` calls `session/set_mode`; `/commands` lists and `/run <name>` runs the
  server slash commands; `mini-agent.showThoughts` keeps reasoning text in the transcript.

### Subagents

- A failed `task` child no longer cancels its siblings: the other children run to completion and
  the failure is reported only in its own section (`[subagents] task_fail_fast = true` restores
  fail-fast). Children cancelled by the deadline or an output/cost limit return their streamed
  narration as a quoted `[partial: cancelled ...]` section instead of only `[cancelled: ...]`.
- Background `task` calls get their own deadline, `[subagents] task_background_timeout_secs`
  (default 3600 s), instead of sharing the 300 s foreground `task_timeout_secs`.
- A full 32-entry background task history now evicts its oldest finished, delivered entry on the
  next admission instead of refusing every later background task; `/tasks clear` forgets all
  finished, delivered entries. Running tasks and undelivered results are never evicted.
- Background reports longer than the 16 KiB saved-entry ceiling are kept in full in the session's
  private tool-output directory; after a restart `task_result` and `/tasks result` return the full
  report, and the saved copy ends with an explicit truncation notice naming its size and path.
- `task` accepts per-call `max_turns` and `timeout_secs`, and personas accept `max_turns` and
  `timeout_secs` frontmatter; values above `[subagents] task_max_turns_ceiling` (default 100) or
  `task_timeout_ceiling_secs` (default 3600) are rejected instead of clamped.
- `task {"resume": "<child id>", "prompts": ["…"]}` continues an earlier child's conversation
  (tool results included) with a follow-up turn, re-authorized and charged like any task call. Each
  report prints its child id; the 16 most recent conversations are kept in memory.
- Opt-in `[subagents] allow_read_only_shell` gives read personas that name `shell` a sandboxed
  shell that can read the workspace but write only a private scratch directory, and
  `[subagents] allow_web` gives personas that name `web_fetch`/`web_search` the parent's web tools.
  Both default off; default children never receive them.
- Persona frontmatter `contract: none` returns a child's text verbatim (quoted, within the report
  cap) without the Findings/Unverified/Coverage contract or its repair turn; the raw text kept
  for `/tasks result` is configurable as `[subagents] task_unverified_bytes` (default 6 KiB).
- Subagent evidence limits are configurable (`[subagents] evidence_max_records`,
  `evidence_max_record_bytes`, `evidence_max_child_bytes`, `evidence_max_children`) and documented;
  `task_evidence` for an evicted or pre-restart handle now reports it as expired.
- `task` accepts `"isolation": "worktree"` for a write persona without editing its frontmatter,
  and `"base_ref"` to branch isolated children from a chosen commit instead of the parent `HEAD`.
- New parent tool `task_send {id, message, task?}` delivers a follow-up message to the running
  children of a background task as user input at their next model-call boundary; terminal tasks
  are refused and the message grants no permission.
- When a child's 4 MiB history image ceiling omits images, its report now carries an explicit host
  note; the fixed subagent image limits and their source constants are documented.
- `task` rejects a prompt over 64 KiB up front with an actionable error (matching the brief
  limit), shortened `## Task N:` labels end with `…`, and the display-only `/tasks` bounds are
  documented.

### Providers

- Provider retry hints are honoured beyond `retry.max_backoff_ms`: `retry-after-ms` and
  `Retry-After` may extend a retry up to the new `retry.max_retry_after_ms` ceiling (default
  5 minutes, at most 10), `x-should-retry` overrides the status classification, and the retry
  notice shows the actual wait.
- Quota and billing errors (`insufficient_quota`, exhausted credit balance, hard billing limits)
  are no longer retried as transient 429s and now tell the user to check billing; rate-limit
  reset headers (`anthropic-ratelimit-*-reset`, `x-ratelimit-reset-*`) set the wait when
  `Retry-After` is missing.
- The default `max_tokens` now follows each model's catalog output ceiling (capped at 32000;
  16384 for unlisted models), and explicit values are clamped to it. The catalog records
  `max_output` per model. Output-limit stops (`max_tokens`, `length`, `max_output_tokens`,
  `MAX_TOKENS`) are no longer silent: a notice is shown, the turn continues with a resume
  instruction (up to 3 times), and a cut-off tool call is reported instead of executed.
- New `[provider_timeouts]` (`connect_timeout_secs`, `stream_idle_timeout_secs`) applies to
  built-in providers too, not only `custom_providers`; the default stream-idle deadline rises
  from 120 s to 300 s, and a deadline failure names the keys to raise.
- Reasoning effort no longer hard-fails on newer or re-spelled Claude ids: official-looking
  5.x/4.6+ ids (e.g. `claude-opus-5-9`) and Bedrock/Vertex spellings get the native effort and
  adaptive thinking, other unknown aliases drop a configured effort with a warning. Gemini 2.5/3
  now map effort to `thinkingConfig` instead of silently ignoring it.
- `fallback_model` / `--fallback-model`: a headless turn whose primary model fails with retries
  exhausted (overload, rate limit, 5xx) before any progress is re-sent once to a same-provider
  fallback model; a notice names both models and spend is attributed to the fallback.
- Cost tracking prices requests above a model's long-context threshold (catalog
  `long_context` tier, e.g. Gemini 2.5 Pro over 200k prompt tokens) at the premium rate, so
  `/cost` and `max_budget_usd` no longer undercount large prompts; `/cost` names the premium and
  COST_TRACKING.md lists the tiers still unsupported.
- The model catalog can be refreshed from models.dev into the user cache (`/models catalog-refresh`,
  or opt-in `models_catalog_refresh_days` at startup); a newer cache overlays the embedded
  snapshot, a corrupt one is ignored, and `/models` shows the catalog's source and age. Every
  embedded entry now records `max_output`, and Bedrock/Vertex Claude ids use their native
  Anthropic metadata (context window, output ceiling, prices).

### Added

- Opt-in `hosted-web-search` (default off): Anthropic and OpenAI Responses models can use the provider-hosted `web_search` tool without `EXA_API_KEY`. It replaces the native Exa tool for the main agent, bypasses per-call web_search permission, and requires project trust (mini-agent-5hgoo).
- `sandbox-network = "allow"` opts contained shell commands into the network (bwrap omits
  `--unshare-net`; Seatbelt allows network and name resolution) without widening filesystem reach.
  The default stays `deny`, a project layer needs project trust, and `/sandbox` plus the
  `sandbox:net` status segment show it. Hooks, services and JS `spawn` stay denied
  (mini-agent-p0ski).

- `shell` accepts `pty = true` (Unix) to run a command under its own pseudo-terminal, and
  `job_status` gains `action = "input"` (at most 16 KiB per call) to type into a running pty
  background job, so REPLs and prompting tools can be driven inside the sandbox
  (mini-agent-gklvo).

- The structured `git` tool adds `branches`, `branch_create`, `switch`, `stash_push`,
  `stash_pop`, `stash_list`, `tag` and `restore`, each behind its own `git/<operation>` permission
  key and inside the existing `.git` protection model; `diff`/`show` gain `format`
  (`stat`, `name_status`) and `offset` paging so changes larger than 192 KiB can be read in full
  (mini-agent-k4fem).

- `js-step-timeout-secs` (1..=300, default 30, project-trust-gated) sets the whole-call deadline of
  the `js` tool, so a brokered `spawn` can run past 30 s; the worker receives the deadline through
  the step protocol (version 12) and refuses out-of-range values. Every JavaScript limit is now
  listed in `docs/agent/TOOL_RUNTIME.md`; the 64 MiB heap stays fixed (mini-agent-blbmw).

- `shell` calls accept `auto_background` (default from the new `shell_auto_background` setting): a
  foreground command that reaches its deadline is promoted to a background job with its output
  preserved instead of being killed. `command_timeout_secs` (default 30 s, 1..=600) sets the
  deadline of `!` commands, and `TOOL_RUNTIME.md` lists which command class uses which deadline
  (mini-agent-tl5kw).

### Changed

- Foreground `shell` commands that print more than 1 MiB are no longer killed: the capture keeps
  a 768 KiB head and 256 KiB tail, the command runs to completion with its real exit status, and
  the complete output is spooled to a private log in the session tool-output directory that the
  result names for `read`/`grep`. Only a 64 MiB total stops the command (mini-agent-ghs4t).
- On Unix, `shell` commands and background jobs capture stdout and stderr through one shared pipe,
  so results keep exact write order and are no longer split into `[stdout]` then `[stderr]` blocks;
  `separate_streams = true` restores labelled separate capture (mini-agent-c1d8q).
- Background jobs survive turn interruption (Esc, Ctrl+C, ACP cancel), so dev servers and watchers
  keep running; the TUI reports the jobs still running, and `/quit` or session end stops them
  (mini-agent-0l32y).
- Background jobs tee their complete output to a private `shell-<job id>.log` in the session
  tool-output directory, and `job_status` poll/wait/stop return only output not returned before
  (64 KiB per call) with a `since` offset for re-reading any range. Pruned job records keep their
  log path (mini-agent-qlef1).
- A `js` step whose final value exceeds 64 KiB now returns the value truncated with a marker that
  states its full size and the cap instead of failing with `invalid_result` (verification roles keep
  the strict contract), and reaching the console cap (256 records / 256 KiB) adds a visible notice.
  The output limits are tabulated in `docs/agent/TOOL_RUNTIME.md` (mini-agent-6tcp3).

**Fork release 1.14.2 (2026-10-28)**

### Changed (context management)

- Automatic compaction is now on by default (`compact_enabled` defaults to `true`, and
  `mid_turn_compact_threshold` defaults to `0.9`; `0` disables the mid-turn trigger). An explicit
  `compact_enabled: false` is still honored. A headless request the provider rejects for exceeding
  its context window now records the turn's progress, compacts once and retries once before the
  error is surfaced (mini-agent-3mswy).
- Headless `-p`, `--loop`, goal rounds and `--no-session` runs now compact mid-turn: when real
  prompt pressure crosses `mid_turn_compact_threshold`, the runner stops after the complete tool
  batch, the session (in memory for `--no-session`) is compacted and the task continues
  (mini-agent-sgzh0). ACP turns now do the same: the prompt stops at the complete tool batch, the
  progress is persisted, the session history is compacted and the turn continues with a
  continuation prompt (at most three reliefs per prompt, a short notice is sent as an agent
  thought; `mid_turn_compact_threshold: 0` or `compact_enabled: false` disables it). Sessions
  whose history is provider-native (Anthropic replay) still do not compact mid-turn
  (mini-agent-sgzh0).
- A `task` child whose next request would exceed `subagent_context_window` now compacts its own
  conversation (oldest tool results trimmed, tool-free summary, continue) instead of failing, at
  most twice per child and charged to the task's weighted units; with `compact_enabled = false`
  the refusal, which names `subagent_context_window`, is unchanged (mini-agent-d0rfu).
- Ollama requests now send the session's context window as `options.num_ctx` (an explicit
  `extra_body` `num_ctx` wins), and startup caps the window to the model's context length from
  `/api/show`, so the server no longer silently truncates at its small default (mini-agent-djwve).
- The generic tool-result spill bound (MCP and other tools without their own limit) is now
  configurable with `tool_result_spill_chars`, `tool_result_spill_head_chars` and
  `tool_result_spill_tail_chars`, and by default scales with the context window
  (`window / 10` characters, 12,000–50,000) instead of a fixed 12,000 (mini-agent-bjiqr).
- Compaction summaries scale with the context window: up to `window / 32` response tokens
  (4,096–20,000) and a matching stored rolling summary (at least 16 KiB), so large-window sessions
  no longer squeeze all state into 4,096 tokens (mini-agent-wu3uc).
- After a compaction the summary re-attaches the newest file windows read in the compacted history
  (up to 5, quoted as untrusted, possibly stale content) within `compact_restore_read_tokens`
  (default `window / 20`, at most 25,000; `0` disables), so the model need not re-read them
  (mini-agent-xzt6g).
- Root context files now share a window-relative budget (window tokens as bytes, 16 KiB–512 KiB,
  `context_files_max_bytes` overrides) instead of a fixed 512 KiB, and an oversized nested or
  included instruction source loads truncated with a notice instead of failing (mini-agent-59sgr).
- The TUI attachment preflight estimates images from their dimensions and PDFs per page instead of
  a flat 2,048 tokens per attachment, so large images or long PDFs trigger compaction or a local
  rejection before the provider call (mini-agent-d6x7s).

### Security

- `pulldown-cmark` is updated to 0.13.5 for RUSTSEC-2026-0414 (exponential event growth with
  `ENABLE_WIKILINKS`).

### Added

- Hooks: new observation events `PostCompact`, `StopFailure`, `InstructionsLoaded`,
  `FileChanged` and `CwdChanged`; an opt-in `type: "http"` handler (`hooks_http_enabled`, default
  off); unsupported handler types are skipped per hook with a warning instead of rejecting the
  whole settings file; `/hooks` lists supported and undispatched events and handler types.
- `PostToolUse` hooks can feed back to the model (`decision: "block"` + `reason`, exit 2 stderr,
  `additionalContext`; 32 KiB, framed as a non-authoritative notice prepended to the result), and
  with the new opt-in `hooks_permission_decisions` a `PermissionRequest` hook can answer an
  approval with allow-once or deny, including in headless runs.
- Custom slash commands: file stems are normalised (`Fix_Issue.md` → `/fix-issue`), one level of
  subdirectories becomes a namespace (`/deploy:ship`), Claude Code `argument-hint`/`allowed-tools`
  frontmatter is accepted (granting nothing), and `/help` lists every skipped command file with its
  reason.
- Headless `--input-format stream-json` (with `--output stream-json`) runs one turn per JSON user
  line on stdin in one session; `--stream-json-preview-bytes` and `--max-stdin-bytes` make the
  8 KiB preview and 1 MiB stdin limits configurable.
- Opt-in `persist_project_approvals`: TUI approval prompts offer `(p) always allow in this
  project`, stored privately per workspace in the state directory (never in the repository) and
  loaded at interactive startup; `/permissions rules` and `/permissions forget <n|all>` manage
  them. Headless runs are unaffected and deny rules still win.
- `Ctrl+R` opens an incremental reverse search over the prompt history (rebindable as
  `history_search`); reasoning-display cycling moves to `Alt+R` (`cycle_reasoning`).
  `/history [n|text]` shows the last `n` entries or matching ones instead of only the last 10.
- Agent Skills: optional always-visible name/description catalog (`skills_catalog_bytes`, default
  off) and configurable `skills_max_selected` (3), `skills_score_floor` (0.20) and
  `skills_max_packages` (64).

### Fixed

- Session transcript recording and resume replay now use the configured `tool_result_spill_*` limits for
  generic tool results instead of a fixed 12,000-character cut, so a resumed session matches the live
  turn (mini-agent-lh2pe).
- Self-bounded tools (`read`, `shell`, `js`, `web_fetch`, ...) now meet a final per-result
  character backstop, `[tool_limits] max_result_chars` (default 100,000). Larger results keep a
  head and tail around a notice with the private spill path, live and on replay; `read` stops line
  mode at the budget and names the exact next `offset`.
- `read` clips each displayed line to `[tool_limits] max_read_line_chars` (default 2,000) with a
  marker naming the exact `character_offset` that continues it; hashedit tags still cover the full
  line.
- `grep` no longer reports skipped files as match-free: a directory search appends a
  `[skipped N files not searched: ...]` line for files over the 10 MiB per-file limit, binary or
  unreadable files, and naming such a file as `path` returns an error naming the limit.
- `grep` accepts `offset` to page past its result cap; the truncation notice names the exact
  `offset` that continues, in line, `files_only` and `count` modes.
- The notebook `read` view now shows `execute_result`/`display_data` `text/plain` data and
  `error` outputs (`ename: evalue` plus the ANSI-stripped traceback) and labels image and other
  rich outputs by mime type instead of `[opaque output payload omitted]`.
- Notebooks have their own size limit, `[tool_limits] notebook_max_bytes` (default 32 MiB, hard
  ceiling 64 MiB), so executed notebooks with image outputs read and edit under the 1 MiB text
  cap; a view window over the 64 KiB cap is truncated with the next `offset` instead of failing.
- `read` extracts the text layer of PDF files in every build, with `--- page N ---` markers and a
  `pages` selection (at most 20 per call, required above 20 pages), instead of the UTF-8 error;
  scanned PDFs report that they have no text layer and suggest exporting pages as images.
- `list_dir` accepts `offset`, `limit` and `depth` (up to 3): entries past the cap are reachable
  through the `continue with offset=N` notice, and depth renders a bounded indented tree.
- `grep`, `find_files` and `list_dir` no longer hide every directory named `target`: only one beside
  a build manifest (`Cargo.toml`, `pom.xml`, ...) is skipped, skipped dependency/build directories
  are named in a notice, and `[tool_limits] skip_dirs` makes the set configurable.
- Oversized images are downscaled instead of refused: `read` resizes images over 5 MiB or 8000 px
  (up to 64 MiB input) to a 2000 px long edge and reports the new size, and `/add` and clipboard
  images over 2 MiB are shrunk to fit the per-image limit (multimodal; `image` is the version
  fastembed already resolves).
- `grep` and `find_files` search budgets are configurable (`[tool_limits] search_max_entries`,
  `search_max_depth`, `search_max_bytes`), stated in the tool descriptions, and a partial result
  names the first unsearched path.
- Hook handlers without a `timeout` now default to 600 s except on the gating events
  `UserPromptSubmit`, `PreToolUse` and `PermissionRequest`, which keep 60 s (was 60 s everywhere).
- The project-notes memory index lists the newest notes first (by mtime) with an "N more" count and
  keeps working with hundreds of notes, instead of 16 alphabetical rows that disappeared above 64
  `.md` files or 256 entries.
- `max_agent_turns` now defaults to 1000 model round trips per prompt (was 200), with spend caps as
  the safety net, and the exhaustion error says that completed work is kept and how to continue.
- `/import` accepts the persisted-session bounds (100,000 messages; 48 MiB JSONL for the 32 MiB
  snapshot cap plus framing) instead of 10,000 messages / 16 MiB, so every saved session that
  `/export` writes as JSONL can be re-imported.
- ACP (IDE) sessions no longer force a paid summarization after 128 user turns or 2 MiB regardless
  of the model: compaction follows token pressure against the routed model's context window under
  `compact_enabled` (as in the TUI), the byte guard scales with the window, and the turn cap,
  byte guard, session cap and client MCP server cap are configurable (`acp_history_max_turns`,
  `acp_history_max_bytes`, `acp_max_sessions`, `acp_max_client_mcp_servers`).
- `/sessions` and the `--resume` picker sort the whole sessions directory by mtime before applying
  the 2,048-entry cap, and a workspace listing skips other workspaces' sessions via a 4 KiB head
  peek instead of charging them to the 256 MiB budget, so the newest current-workspace sessions are
  always listed. New `session_retention_days` (default 0: keep forever) prunes stale, unlocked
  session snapshots at interactive startup.
- Nested `AGENTS.md`/`CLAUDE.md` loading no longer makes `read`/`edit`/`write` fail after 64
  distinct directories, 64 sources or 128 KiB: directories without instruction files no longer
  count, budget overflow skips the directory with a visible "sources not shown" notice, a source
  over 16 KiB is truncated with a marker, an oversized notice defers sources instead of failing, and
  more than 128 delivery receipts evict the oldest instead of terminating the run (CONFIG.md
  "Nested instruction limits").
- HTTP MCP servers behind same-origin redirects (e.g. `/mcp` -> `/mcp/` 307/308) now connect;
  other redirects stay refused and the connection notice names the target origin and path
  (mini-agent-iqjva).
- MCP tool results now render `resource_link` blocks (name, title, URI, MIME, size,
  description) and audio blocks (`[audio: mime, N bytes]`) instead of counting them as
  unrenderable (mini-agent-7wieg).
- `web_fetch` decodes gzip/deflate responses (output capped at the body limit, so bombs are
  truncated), honours the `Content-Type` charset or an HTML `<meta charset>` (Latin-1, Shift-JIS,
  windows-1252 ...), quotes non-HTML text types literally, and refuses binary types such as PDF by
  name instead of reporting a UTF-8 error (mini-agent-bl9kt).
- `web_fetch` no longer fails on a response body over its byte cap: it reads the first 10 MiB
  (raised from 1 MiB), converts that prefix and states `Response body truncated at N bytes`; the
  cap is named in the tool description (mini-agent-8qfag).
- The macOS production-binary containment matrix now reports a fixed, source-free phase label,
  I/O class and worker-exit class (`MACOS_CONTAINMENT_MATRIX_FAILED=<phase>`,
  `MACOS_CONTAINMENT_MATRIX_IO_CLASS=<class>`, `MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=<class>`) for
  Hello, Ready, attestation and graceful-shutdown failures instead of only `bootstrap`; the pass
  record and availability decision are unchanged.
- MCP tool results now deliver supported image blocks and image blob resources to the model,
  preserving image envelopes while bounding and spilling only their text. Excess images retain
  placeholders with an omission note (8 images / 7 MiB encoded per result).
- Skill Gym episodes now set `js-read-roots` and `js-write-roots` to the episode workspace, so the
  `js` tool's file effects work in gym runs instead of being denied.
- `propose_skill` guidance now documents the hidden `_cap` first parameter of stored exports, and a
  rejected proposal reports a bounded, path-free `detail` (the failing embedded test or rule) with
  its settled outcome instead of only `embedded verification failed`.
- `--learned-skill-stats` adds a `gym_invocations` column that breaks non-production
  (`MINI_AGENT_GYM`) invocations out of `invocations`.
- `docs/agent/SKILLS.md` shows `workspace_prefixes` without a trailing slash, the only spelling the
  importer accepts.
- An explicit `--model`, `--provider` or `--quick-model` (or `MINI_AGENT_MODEL`) now wins over the
  startup persona's `[prompt_to_model]` mapping; previously the mapped model silently replaced it.
- Headless JSON output adds `"cost_unpriced": true` when the model has no known token price (for
  example a custom OpenAI-compatible provider without `model_prices`), so a `cost` of 0 is no longer
  ambiguous. The field is absent for priced models. `docs/agent/CONFIG.md` notes that cached tokens
  stay 0 when the gateway does not report `prompt_tokens_details.cached_tokens`.
- A `fetch` deny rule written with a single `*` (for example `--deny 'fetch:*'` or
  `fetch:https://example.com/*`) now matches URLs with a path. `*` previously stopped at the first
  `/`, so the rule denied nothing; for `fetch` deny rules `*` now behaves like `**`.
- `mini-agent -p "prompt"` no longer hangs when stdin is an open pipe that never closes (a supervisor
  or subagent): with a prompt argument, a stdin that stays silent for 2 seconds is treated as
  empty. Piped input (`cat file | mini-agent -p 'summarize'`) is still read in full.
- Several mini-agent processes can now use the `js` tool at the same time. The JS effect audit has
  one exclusive writer per directory, so a second process (another pane, a headless run) used to
  fail every `js` call with `JS effect audit unavailable`, and the failed open stayed cached for the
  process lifetime. Each process now claims the first free audit slot (`js-effects`,
  `js-effects-1`, …, up to 64), reuses freed slots, and logs why an open failed instead of hiding
  it (mini-agent-6plxx, mini-agent-xsfo9).
- The structured `git` tool no longer reports an empty result when the sandboxed launch fails: a
  non-zero exit that wrote only to stderr is an error, not "no commits" (mini-agent-8rmk2).
- On Linux with the `bwrap` backend, the structured `git` tool no longer fails every call with
  `bwrap: execvp .../git-runtime/<hash>/git: No such file or directory`. The bundled Git runtime
  lives in the application data directory, which the workspace profile never mounted and which
  explicit-roots profiles mask. The git service launch now binds only the guarded runtime
  directory read-only, after the masks (mini-agent-j053j).
- LSP post-edit diagnostics now send `textDocument/didSave` after each synchronized edit to
  servers that register for it (`textDocumentSync.save`, with text only for `includeText`), so
  save-triggered checkers such as rust-analyzer's `cargo check` can report compiler errors in the
  edit result. Servers that do not register never receive it (mini-agent-ehqci).
- The post-edit LSP diagnostics wait is configurable per server (`[lsp.servers.<name>] wait_ms`,
  default 1000, max 60000). A wait that elapses without a publish now appends
  `LSP (<server>): no diagnostics received within N ms` instead of looking like a clean file, and
  the shortened 50 ms wait used after a miss re-probes the full window after 30 s
  (mini-agent-zoq2d).
- The edit tool's fuzzy fallback (closest-match preview and `fuzzy: true`) now works on ordinary
  source files: windows are pruned with a character-histogram bound and scored with a bounded
  bit-parallel Levenshtein distance, and overlapping windows count as one region. The old
  8M-cell budget made it inert for multi-line SEARCH blocks beyond ~45-line files; the new
  64M-word budget is documented in `docs/agent/TOOL_RUNTIME.md` (mini-agent-73js3).
- `notebook_edit` changes are now captured by file checkpoints, so `/rewind` "restore files" lists
  and restores the exact pre-edit `.ipynb` bytes instead of silently skipping them
  (mini-agent-qs5dg).
- File checkpoints no longer stop silently: the first mutation a session cannot capture (record,
  per-file or session byte limit, read policy, outside workspace) appends a one-time notice with
  the reason to the tool result, `/rewind` reports `N edits not restorable (<reason>)`, and the
  limits are configurable under `[file_checkpoints]` (`max_file_bytes` defaulting to the edit/write
  size limit, `max_total_bytes` 64 MiB, `max_records` 2048; previously fixed at 1 MiB / 16 MiB /
  512) (mini-agent-m4au3).
- `notebook_edit` replace now clears a changed code cell's stale `outputs` and `execution_count`,
  and notebooks are rewritten in their original layout (detected indent, nbformat's sorted keys,
  final newline) with untouched fields copied verbatim, so editing a Jupyter-written notebook
  changes only the edited cell in `git diff` instead of re-indenting the whole file
  (mini-agent-mnhpz).
- The post-edit formatter timeout is configurable with `format_timeout_secs` (default 10, clamped
  to 1-600), and one invalid `[format]` entry no longer disables every formatter: it is named in a
  startup warning, only that extension's formatting is skipped, and the valid formatters still run
  (mini-agent-ksg12).

### Added

- Opt-in `mini-agent --mcp-server` serves mini-agent over MCP on stdio with one `run` tool; each
  call runs the prompt as a headless `-p` child with the server's own sandbox, permission,
  provider and tool flags (asks fail closed) (mini-agent-ybwl5).
- Model-facing `list_mcp_resources` and `read_mcp_resource` tools reuse the bounded resource
  catalogue and text-only read path under auxiliary (non-tool) permission identities, so
  headless and autonomous runs can use resource-oriented MCP servers (mini-agent-ir8af).
- MCP: stdio servers get the `roots` capability (`roots/list` returns the workspace root;
  remote servers get none); URL-mode elicitation shows the link for the user to open and
  answer Done/Decline; sampling stays explicitly refused and documented (mini-agent-a67h7).
- MCP `notifications/tools/list_changed` is honoured: the connection relists at the next tool
  collection and the TUI rebuilds the agent before the next turn; a failed relist keeps the
  previous tools with a notice (mini-agent-7mqfb).
- MCP server entries accept `enabled = false`, `enabled_tools` and `disabled_tools`; the
  selection applies before the 128-tool cap and `/mcp <server>` reports excluded counts
  (mini-agent-nkmpj).
- MCP server entries accept `startup_timeout_sec` (initialize, default 10 s; also raises the
  30 s `tools/list` budget) and `tool_timeout_sec` (per-server `tools/call`, default
  `mcp_tool_timeout_secs` = 120 s), clamped to 1..=3600 (mini-agent-02r1x).
- `web_search` accepts optional `num_results` (<= 10), `allowed_domains` / `blocked_domains`
  (enforced locally as well) and `recency`; snippets grow to 3,000 characters. Without
  `EXA_API_KEY` the native tool is no longer registered, leaving the keyless Exa MCP server
  (mini-agent-5hgoo).
- `web-fetch-timeout-secs` sets the total `web_fetch` deadline (default raised from 10 s to 30 s,
  clamped 1..=300); the idle read bound derives from it (half, at least 3 s) and the tool
  description states the deadline (mini-agent-6s7vs).
- `js-fetch-origins` accepts the strings `"all"` (no narrowing) and `"none"` (deny every JS `fetch()`) as
  well as an array of exact origins; other strings are rejected with an error naming the three forms.
  A project config cannot widen inherited origins to `"all"`. When the key is unset, a one-time
  startup notice (log, not model context) says fetch is unrestricted and how to set it.
- The `js` tool gains a lazily evaluated pack of pure helpers (both profiles) and a `help(name?)`
  global that lists them, so the always-sent description grows by one sentence (43 bytes) instead
  of one line per helper. First pack helpers: `date_parse`/`date_fmt` (ISO 8601, RFC 2822, nginx,
  `MM/DD/YYYY`, epoch; UTC only, never local time; impossible dates give `null`) and
  `glob_match`/`glob_filter` (`**`, `*`, `?`, `[..]`, `{a,b}`; matched by a bounded state search, so
  pathological patterns cannot backtrack catastrophically).
- `js` pack helpers `xml_parse(text)` / `xml_build(node)`: a strict, non-validating XML reader and
  writer with a plain `{name, attrs, children, text}` tree (namespaces kept as `prefix:name`, CDATA
  merged into text, comments and processing instructions checked and dropped). Any `<!DOCTYPE>`/DTD,
  external or custom entity is rejected (only the five predefined entities and numeric references are
  known), input is capped at 4 MiB, depth 256, 500k nodes and 1000 attributes per element, and
  malformed input fails with `... (line L, column C)`. Listed by `help()` only.
- `js` pack helpers `bpmn_validate(xml)` and `bpmn_summary(xml)`, built on `xml_parse`: validate
  returns `[{level, id, rule, msg}]` (unique ids; every sourceRef/targetRef/attachedToRef/processRef/
  bpmnElement/flowNodeRef/incoming/outgoing resolves; sequence flows stay inside one process;
  message flows cross participants; start/end event rules; exclusive/inclusive gateway conditions;
  every flow node and flow has a diagram shape or edge) and summary returns processes, participants,
  lanes, counts by element type, flows, message flows, orphans and diagram errors in about 1 KB.
  They read any prefix of the BPMN namespace and complement, not replace, the mcp-bpmn server and the
  bpmn-modeler skill.
- Opt-in `js` pack helper `bpmn_from_outline(steps)`: builds BPMN 2.0 XML with diagram interchange
  from a flat outline (`start`, `end`, `task`, `userTask`, `serviceTask`, `xor`, `and`, `or`,
  `boundary`, `subprocess`, `call`; lanes, pools with message flows, conditions with a default flow)
  using a deterministic left-to-right layered layout, and refuses to return a diagram that fails its
  own `bpmn_validate`. It is a headless first draft: prefer the mcp-bpmn server and the bpmn-modeler
  skill (which forbids generated XML) when they are available.
- Helper pack: `diff_lines(a, b, {context})` returns a `diff -u` style unified diff (Myers, minimal
  edit script, `\ No newline at end of file` markers); inputs are capped at 20000 lines and 8 MiB
  per side and at 2000 differing lines, beyond which it throws a `RangeError` instead of guessing.
- Helper pack: `dockerfile_parse(text)` returns `[{line, op, args}]` per instruction (line
  continuations, comments inside them, parser directives, `RUN`/`COPY`/`ADD` heredoc bodies,
  JSON-form arguments as arrays, `FROM ... AS` stage info, `ENV`/`ARG`/`LABEL` key/value pairs);
  unknown instructions and unterminated heredocs or quotes throw a `SyntaxError` with the line.
- Helper pack: `hcl_blocks(text)` lists Terraform/HCL blocks (`type`, `labels`, nested `blocks`,
  `attrs` as raw expression text plus decoded string/number/bool/null/heredoc literals, `line`,
  `end`) without evaluating anything; unterminated strings, heredocs or comments, unbalanced
  brackets and similar throw a `SyntaxError` with the line number.
- Helper pack: `cidr(spec, other?)` and `ip_in(cidr, ip)` do exact IPv4 and IPv6 subnet arithmetic
  on `BigInt` (network, broadcast, size, netmask, overlap, containment); input is parsed strictly
  (no leading-zero octets, no whitespace or zone ids) and anything else throws a `SyntaxError`.
- Helper pack: `scan_secrets(text)` reports likely secrets (AWS key ids, GitHub/GitLab/Slack/npm/
  PyPI/Stripe/Google/OpenAI/Anthropic tokens, JWTs, PEM private-key headers, `user:pass@` URLs,
  `password=`-style assignments) as `[{rule, line, preview}]`. It is report-only: the preview is
  the first few characters plus the length, never the value, so results are safe to log.
- Pack helpers `path` (`basename`, `dirname`, `extname`, `join`, `normalize`, `relative`; POSIX and
  dotfile-correct), `tally(items, key?)` (count descending, ties by key ascending) and `stats(nums)`
  (n, sum, mean, p50/p90/p95/p99, min, max; linear-interpolation percentiles, NaN rejected) form a
  second lazily loaded segment listed by `help()`; they add nothing to the always-sent description.
- Pack helpers `semver_cmp(a, b)` and `semver_sat(version, range, style?)`: SemVer 2.0 precedence
  (prerelease identifiers, big numbers, build metadata ignored) and npm `^ ~ >= <= > < =` x-range,
  hyphen and `||` ranges with a cargo-style default (a bare `1.2.3` means `^1.2.3`; `'npm'` makes it
  exact). Scanned by hand, with length and set caps, so hostile ranges cannot backtrack. Not PEP 440.
- Pack helpers `yaml_parse(text, {all?})` and `yaml_stringify(value)`: a YAML 1.2 core subset for
  Kubernetes, compose, GitHub Actions and Helm files (block and flow collections, plain and quoted
  scalars, `|` and `>` blocks, comments, anchors, aliases, `<<` merge keys, multi-document text with
  `{all: true}`; `yes`/`no` stay strings and integers beyond 2^53 become BigInt). Tags, complex keys,
  tab indentation, directives and duplicate keys throw with a line number instead of being guessed
  at; input size, nesting depth and alias expansion are capped, so an alias bomb is rejected quickly.
- `claude_project_agents = false` stops mini-agent from reading a repository's `.claude/agents`
  definitions, so Claude Code agents (for example with descriptions over the 160-character limit)
  no longer load or warn on every start. `.mini-agent/agents`, user-global and built-in
  definitions are unaffected. Default: `true`.
- `tools/ghagent-mcp/` bundles the `ghagent-mcp` companion server (stdlib-only Python MCP server that
  gives a sandboxed agent guarded `push_branch` and `wait_for_checks`, plus opt-in
  `create_release`). `make install` now also runs `make install-ghagent`, which installs it under
  `$(PREFIX)` (default `~/.local`); it never touches `~/.config/ghagent` or the mini-agent config.
- `lsp_navigate` tool: read-only semantic navigation through the configured language servers
  (`definition`, `type_definition`, `implementation`, `references`, `hover`, `symbols`,
  `workspace_symbols`). It follows `read` permission rules, only queries workspace files, maps
  result URIs back to workspace paths (outside locations are counted, not named) and caps results
  at 100 entries and hover text at 8 KiB (mini-agent-8v84r).
- `read` and `edit` handle BOM-marked UTF-16 files (UTF-16LE/BE, common in Windows, .NET and
  PowerShell repositories): `read` decodes them strictly and labels the encoding, and `edit` writes
  the result back in the same byte order with its BOM, checkpointing the original raw bytes for
  `/rewind`. Other non-UTF-8 files are still rejected (mini-agent-w6euw).

### Changed

- `edit`, `write` and `notebook_edit` use a separate `max_edit_file_size` limit (default 16 MiB, or
  `max_text_file_size` when larger) instead of the 1 MiB read limit, so large generated files and
  lockfiles can be edited natively without enlarging read windows; the `/rewind` per-file
  checkpoint limit follows it, and the size errors name `max_edit_file_size` instead of suggesting
  `sed`/`awk` (mini-agent-p8c8z).

**Fork release 1.14.1 (2026-10-26)**

### Fixed

- The `task` tool accepts `briefs` sent as a JSON-encoded string of the brief list, as some
  OpenAI-compatible gateways do, instead of failing with `invalid type: string`. A string that
  does not decode to a list of briefs is rejected with a message naming the expected form.
- A `/goal` round whose run fails in the TUI (an exhausted `max_agent_turns` budget, a provider
  error) is now settled through the goal gate, so it is retried and, after repeated failures,
  paused with a reason, as in headless mode. Previously the goal silently stopped, and the next
  ordinary turn inherited the failed round and was judged as failed itself.

**Fork release 1.14.0 (2026-10-24)**

Merges upstream `v1.10.4`. Version numbering stays on the fork line; the entries below are the
upstream changes that are new relative to this fork.

### Changed

- `web_fetch` converts HTML to Markdown: links keep absolute targets resolved against the final
  URL, and headings (h1-h6), nested lists, fenced code, inline code, simple tables and image alt
  text are preserved, so the model can follow links from a docs index (mini-agent-bksyr).
- Add `gemini-pro-latest` to the embedded model catalog.
- Web fetches reuse up to two idle keep-alive connections per host for 30 s, and `grep` reuses
  one read buffer across files instead of allocating per file.
- Picker query editing (list and models pickers) shares one key handler. Backspace now places the
  caret where the removed character started, so editing a multi-byte query before trailing text
  no longer misplaces later keystrokes.

### Fixed

- Skip canonical storage paths that also appear as legacy migration candidates,
  avoiding unnecessary reads of active session lock files during Windows restart.
- Keep VS Code integration data separate from current session state, bind test
  prompts and commands to the same activated extension, and compare Windows editor
  paths through the VS Code URI representation.
- The Windows VS Code release fixture initializes explicit private ownership and ACLs
  before startup. A native Windows regression checks that its configuration remains
  readable after private-directory hardening, before release artifacts are built.
- GNU Linux release builds provision the native tools required to embed guarded Git.
  macOS builds explicitly select system libraries, keeping packaged Git independent
  of Homebrew, Fink, and MacPorts while preserving dependency validation.
- ARM64 musl release builds use a configurable, bounded Git compilation budget
  that accounts for emulation and retains process and container cleanup.
- Raise the shared persisted-session ceiling to 32 MiB for long-context and tool-heavy
  conversations, keeping save, catalogue and reload limits aligned. The catalogue scans
  session JSON with bounded memory, including files written with older field orders.
  Older binaries still refuse files larger than their previous 8 MiB ceiling without
  changing those files; use a current binary to reopen them (mini-agent-nqxsh,
  mini-agent-z3brj).
- The VS Code extension accepts up to 48 MiB of ACP session replay, including notification
  envelopes, alongside the server's 32 MiB session limit. The independent 100,000-update
  limit remains unchanged. Update the extension as well as the server to reopen larger
  conversations; an older extension continues to refuse oversized replay safely
  (mini-agent-y09gf).
- Oversized saves discard an optional rewind undo snapshot once before retrying, without
  truncating conversation history or starting model-driven compaction. Saves still over the
  limit retain the last good file and show a deduplicated `/compact` remedy; successful saves
  crossing 75% of the limit warn once. Native sessions apply undo recovery only through their
  authorized publication owner before sealing its digest (mini-agent-ldiyp).
- The scheduled harness-evaluation and JS worker stdout jobs provision the guarded Git runtime
  before Cargo again; since 2026-10-16 every nightly run had failed in the build script.

### Security

- Pin the VS Code packaging tool's Azure Identity dependency to patched MSAL Node
  7.1.0 for [GHSA-xcx6-jx8p-x3h5](https://github.com/advisories/GHSA-xcx6-jx8p-x3h5),
  with offline compatibility and authorization-code security controls.
- Update the VS Code Zod schema dependency to 4.6.7 to address collection-validation
  memory exhaustion ([GHSA-mrhx-c7xc-m3w5](https://github.com/advisories/GHSA-mrhx-c7xc-m3w5)).
- Refresh the audited Rust lockfile to ctutils 0.4.4, Tokio 1.53.3,
  rustls-webpki 0.103.16, and webpki-root-certs/webpki-roots 1.0.10. The VS Code
  tooling uses Vite 6.4.5 and Vitest 4.1.12, including its mocker package.
  These patch updates resolve the newly reported dependency audit findings
  without adding exceptions or weakening audit policy.

**Fork release 1.13.2 (2026-10-22)**

### Fixed

- Release builds: the musl Git runtime's native-source collection now falls back to an Alpine
  recipe's own literal upstream `source=` URL, still bound to the recipe's exact SHA512, when a
  freshly updated package's tarball is missing from the Alpine distfiles mirror (brotli 1.2.1-r0
  on v3.24 blocked both musl release targets).
- Linux JS workers could be SIGKILLed immediately after launch: bubblewrap's `--die-with-parent`
  installs `PR_SET_PDEATHSIG`, which the kernel ties to the parent OS *thread* rather than the
  parent process, so the transient thread that performed the production launch's
  `Command::spawn()` and then exited right away could race bwrap's own startup and get the freshly
  launched worker (and, inside its PID namespace, the contained worker with it) SIGKILLed — the
  root cause of the intermittent `linux-sandbox-policy:js_worker_resource_benchmark`
  `JS_TEST_WORKER_EXIT class=signal_kill` flake. The spawn syscall now runs on a single, lazily
  started, process-lifetime thread (`src/sandbox/spawner.rs`) that never exits, so every
  `--die-with-parent` launch keeps the same kernel-tracked parent thread regardless of which
  transient caller thread requested it (mini-agent-hdl3i).
- Linux JS worker: `RLIMIT_CPU` is armed with soft == hard (intentional hardening so the worker
  cannot raise its own soft limit), so the kernel sends a plain `SIGKILL` at the 35-second native
  CPU ceiling instead of `SIGXCPU`, leaving a reused worker that crossed the ceiling classified as
  an unclassified `Transport` failure instead of the documented closed `NativeCpuLimit` fault. The
  supervisor now reads a reused worker's cumulative CPU time before handing it another invocation
  (`utime`+`stime` from `/proc/<pid>/stat`, fail-closed on any read failure) and retires it once
  that time is within one step's worst-case CPU budget of the ceiling, so a step that starts can
  never cross the ceiling mid-flight; a kill is classified as `NativeCpuLimit` only when the
  worker's last CPU sample was already within that margin, leaving every other kill's
  classification unchanged (mini-agent-spjdd).

**Fork release 1.13.1 (2026-10-21)**

### Added

- `custom_providers.<name>.prompt_caching` (default `false`) opts an OpenAI-compatible Chat
  Completions custom provider into Anthropic-style `cache_control` breakpoints — system prompt,
  last tool definition, and conversation tail — for requests whose model id is in the Claude
  family (`bedrock.anthropic.*`, `vertex.anthropic.*`, `claude-*`), so a gateway that fronts a
  native Anthropic/Bedrock/Vertex backend over an OpenAI-shaped wire format can report prefix-cache
  hits instead of re-billing the same system prompt, tools, and settled history every turn. Honors
  the existing `cache_ttl = "1h"` setting on the markers it emits. Off by default and a no-op for
  non-Claude model ids and the Responses API style (mini-agent-u9jj3).
- Chat Completions requests now carry the same opaque, stable per-session `prompt_cache_key` the
  Responses path already sent, for OpenAI-family model ids (skipped for Claude-family model ids,
  which use the `cache_control` markers above instead), improving prefix-cache routing and hit rate
  on gateways that honor the key; an explicit `prompt_cache_key` in `extra_body` still wins
  (mini-agent-fb20s).
- `custom_providers.<name>.model_prices` prices a custom provider's models per id (USD per million
  tokens, mirroring `quick_models`' `input_token_cost`/`output_token_cost`/cache-tier fields), so a
  gateway configured only as a `custom_providers` entry reports `/cost` instead of `cost:?` and
  `max_budget_usd` can bound it, for both the main session and subagent/advisor/judge calls. Falls
  back to the embedded catalog by `provider_type` for a tier not set in the table; a `quick_models`
  alias pointed at the same provider/model still takes precedence for that alias
  (mini-agent-9osxv).

### Changed

- CI: a pull request that proves a fingerprinted job (`clippy`, `test`, `all-features`,
  `parallel-test-smoke`, `mcp-stdio`, `lsp-lifecycle`) now publishes that proof as a build artifact,
  and the push to `main` that lands its merge trusts a matching proof from that pull request's own
  successful run at its exact head SHA (failing open on any lookup error) instead of unconditionally
  re-running every job the pull request already passed (`scripts/ci_pr_trust.py`).

### Fixed

- `linux-sandbox-policy` CI: the JS worker resource benchmark now distinguishes a host-level
  out-of-memory kill of the native worker (corroborated by this process's own cgroup v2
  `memory.events` `oom_kill` counter) from a genuine containment regression, resamples the
  affected iteration up to twice on corroborated host exhaustion, and always writes its JSON
  output (a measurement, a recorded host-resource skip, or a failure record) so the archive
  step no longer depends on a lucky run to find a file; any other kill or transport error still
  fails the test.
**Fork release 1.13.0 (2026-10-20)**

### Added

- Persona trust: an interactive y/N prompt binds persona definitions in an otherwise-untrusted
  ("agents-only") project by content digest, so a reviewed project can use its own personas without
  trusting the whole project; headless and ACP sessions never prompt or trust, and an untrusted
  project instead gets a one-line notice naming the personas it is ignoring.
- `max_session_input_tokens` / `max_session_total_tokens` (global-only settings) cap cumulative
  session token usage through the shared spend account, the same way `max_budget_usd` already
  caps cost; subagents, repairs, and cron fires count toward the ceiling without needing per-model
  pricing, and a resumed session adds its ledger history.
- Subagents: a child that exhausts its turn budget now produces a tool-free write-up over its own
  retained history instead of stopping bare, and a report that fails the output contract gets one
  tool-free repair turn over that history before the host fallback; `/tasks <id>` shows a bounded
  tool log, and `/tasks result <id>` shows host-replaced raw text marked unverified.
- Subagents: opt-in `isolation: worktree` on a `mode: write` persona runs each child in its own Git
  worktree and branch, with tools, sandbox, and permissions bound to that worktree only (mutating
  the parent tree or `.git` is a hard denial); isolated children skip the shared write lane, and the
  host commits the child's work back and reports its branch and commits.
- UI: a cell-diffed scrollbar gutter and a "new output - End" hint on the chat feed; the plain mouse
  wheel now steps 3 lines by default (`mouse_scroll_lines`); Alt+Up/Down pages and Alt+Shift+Up/Down
  / Alt+</> jump (all rebindable); Shift/Ctrl+wheel pages; `/top` and `/bottom`; and `@agent`/`/agent`
  rows now label read-only versus write-capable sub-agents and main-agent personas.
- A one-line notice at startup and on `/model`/`/provider` switches names when a model falls back to
  its 128k context window, and a turn now warns once it ends past 100% of its context window.
- JS file-effect denials now carry a closed reason (`no_configured_roots`, `outside_roots`, or
  `permission_denied`) instead of an undifferentiated denial.
- Goal rounds: a blocked round with no edits now parks immediately as a named user gate (for example
  an untrusted-project-persona refusal) instead of retrying with nudges; the round collector and
  headless summaries carry the gated setting through to the goal report.

### Fixed

- On Linux, setting any `sandbox-home-mounts` entry (and the explicit `host-read`/`host-full`
  profiles) no longer makes every shell command fail with `private mask overlaps a retained Git
  executable`. The bundled Git runtime lives in mini-agent's masked data directory. Its readonly
  mask already hides it from contained commands, so it needs no separate readonly bind.
- The project-trust memo keys on `.mini-agent` again. The upstream merge had left its
  stat-fingerprint check pointed at `.zerostack`, so it never applied to mini-agent projects.
- The hook-event allowlist accepts the dispatched `PreCompact`, `Notification`, and
  `PermissionRequest` events, which it had been missing; any other unknown event now warns and is
  kept instead of being dropped, while near-miss typos still fail.
- The file-picker's cached-walk test and the export module's JSONL byte-pinning test are
  deterministic under the parallel test runner and across feature rows: the picker test no longer
  races the background cache walk, and the JSONL test builds its expected bytes from the real
  `ExportLine` struct instead of `serde_json::json!()`'s alphabetically-keyed map, so it passes
  under every feature row regardless of whether `serde_json/preserve_order` is unified into the
  build.

### Changed

- Numerous internal performance improvements landed with the upstream merge across the TUI
  renderer, file/grep walking, the JS worker and its effects, sandbox launch on Linux/macOS/Windows,
  MCP/LSP lifecycle, subagents, and session persistence (sharing validated state behind `Arc`,
  caching stat-fingerprinted digests and canonicalized paths, and cutting per-call clones and
  re-hashing). The 2026-10-19 JS/Phase 6 performance review additionally confirmed that none of its
  three findings change the Phase 6 canonical containment checklist
  (`docs/specs/phase-6-brokered-js-runtime.md`).
- Merged upstream's 186-commit `main`, reconciling both sides' independent work to skip the slow
  gates on ordinary pushes by keeping the fork's `gates`-output/`PLATFORM_GATES` mechanism (which
  includes `windows-worker-launcher-unit`) over upstream's ref-based `HEAVY_GATES` duplicate; Rust
  conflicts were resolved as unions of both sides' behaviour. A further 8-commit upstream merge
  then adopted upstream's CI test-impact scope and per-job pass fingerprints (`scripts/ci_scope.py`,
  `scripts/ci_fingerprint.py`, `.github/actions/ci-fingerprint`), replacing the fork's own
  `ci_test_impact.py`/`ci_proofs.py` mechanism. The fork's `cfg(test)` reachability checks were
  ported into `scripts/ci_scope.py` as two additional fail-safe scans: a balanced-paren scan of
  every `cfg(...)`/`cfg!(...)`/`cfg_attr(...)` call anywhere in a test file (not only a leading
  `#![cfg(...)]`), with `unix`/`target_family`/`target_vendor`/`target_env`/`target_arch` or an
  unresolved `target_os` conservatively keeping both platforms; and, for a `src/`-rooted test path,
  a requirement that its `mod`/`#[path]` declaration chain be reachable only through
  `cfg(test)`-gated declarations, or the diff falls back to the full `code` scan.
- CI needs less compute to pass its gates:
  - A newer push to the same branch now cancels the run it supersedes. Tags, schedules and manual
    runs always finish.
  - The slow Windows and macOS Phase 6 containment gates now run only for release tags, the weekly
    schedule and manual runs. `ci-success` accepts them as skipped on ordinary branch pushes and
    pull requests. The release workflow still requires `ci-success` on the tagged commit, so every
    release runs them, and `linux-sandbox-policy` still runs on every code change.
  - macOS repeats only the feature rows whose code differs by platform: the default build, the
    minimal build, and every row with js, sandbox or skills.
  - Non-containment jobs restore a shared compiled-dependency cache keyed by runner image, rustc
    and `Cargo.lock`. One default-feature job per OS refreshes it from green pushes to `main`. The
    containment gates still build from a clean tree.

### Security

- `--api-key` is now scoped to the provider mini-agent started with: persona children, subagent
  configuration, the advisor, `/model`/`/provider` switches, prompt-to-model remaps, imported
  sessions, distillation, and ACP clients each resolve their own provider's credential (and fail
  closed) instead of receiving the CLI key that was supplied for a different provider.
- The pre-rename legacy migration that runs on every startup no longer reads the host's real
  default config/data directories when `MINI_AGENT_CONFIG_DIR`/`MINI_AGENT_DATA_DIR` (or their
  legacy `ZEROSTACK_*_DIR` aliases) explicitly redirect storage elsewhere. Previously it always
  scanned the OS-default `zerostack` siblings regardless of any override, so a container, test, or
  multi-profile install that redirects its data root could still have unrelated content (including
  another real install's sessions) migrated in from the host's actual default directories.
- The VS Code extension's dev-only `vite` 6.4.4 replaces 6.4.3, picking up the patched
  `launch-editor` (GHSA-587h-7wmj-h5pm, GHSA-698v-4r3x-3vcv, GHSA-r825-w8mm-5pxw). `vite` is
  a test-tooling dependency and is not bundled into the published VSIX.
- `rustls-webpki` 0.103.16 replaces 0.103.15, and `webpki-root-certs`/`webpki-roots` 1.0.10 replace
  1.0.9, rejecting certificate paths through the now-compromised `emSign` intermediates
  (RUSTSEC-2026-0382, RUSTSEC-2026-0383, RUSTSEC-2026-0381; rustls/webpki#546,
  rustls/webpki-roots#133) across `reqwest`, `hyper-rustls`, `tokio-rustls`, `google-cloud-auth`,
  `ureq`, and `rustls-platform-verifier`. A time-bounded exception
  (`dependency-exceptions.toml`, expires 2026-12-19) covers the one remaining `webpki-roots`
  0.26.11 pin: it is a compatibility shim that already re-exports the patched 1.0.10
  implementation, kept in `Cargo.lock` only for an optional `tokio-tungstenite` feature path of
  the vendored `rig-core` dependency that mini-agent never activates.

### Known Limitations

- The Phase 6 worker baseline remains explicitly `pending_external_runs`, with no platform
  evidence collected. This release changes only when the Windows and macOS containment gates run
  (release tags, the weekly schedule, and manual dispatch), not what they prove; maintainers must
  still collect and aggregate the Linux, macOS, and Windows CI artifacts before publishing measured
  results.

**Fork release 1.12.0 (2026-10-18)**

### Fixed

- `mcp_search` matches each query word independently, so one query can list several exact tool
  names; named tools rank first and partial matches follow by matched-word count. An empty result
  now carries a `hint`, so a query that matched nothing is no longer mistaken for a missing MCP
  server.
- Subagent report normalization accepts `**Covered**:` / `**Skipped**:` and a confidence label
  placed after a bold finding title, so such reports keep their findings instead of being replaced
  by the host repair notice.

### Changed

- Embedded coding personas (Rust, Python, Node/TypeScript, VS Code) prefer the code-indexer `ci_*`
  tools for symbol search, callers, tests, and impact when those tools are installed.
- CI provisions the Windows Git runtime's MSYS2 UCRT64 toolchain with the runner image's own
  pacman instead of the third-party `msys2/setup-msys2` action, which the organization's Actions
  policy does not allow.

### Security

- `zip` 9.0.5 replaces 8.6.0 (RUSTSEC-2026-0367, RUSTSEC-2026-0368, RUSTSEC-2026-0369).

**Fork release 1.11.0 (2026-10-16)**

### Added

- First-class Azure OpenAI v1, signed AWS Bedrock Claude Messages, Vertex AI Claude (client-owned
  ADC), and GitHub Copilot (app-owned device authorization) providers, plus documented ChatGPT
  sign-in (`--login openai`, `/login openai`) with protected provider credentials.
- Full/default builds include LSP, lifecycle hooks, and multimodal messages. LSP
  automatically selects available installed servers without starting or installing
  them; explicit off and the lite archive feature recipe remain supported. `/toggle`
  lists their captured runtime availability.
- Explicit sandbox filesystem profiles (`sandbox-profile`, `--sandbox-profile
  workspace|host-read|host-full`, `/sandbox`) and bounded `sandbox-read-roots` /
  `sandbox-write-roots` grants.
- Trusted project config layers (`.mini-agent/config.toml` plus `config.local.toml`), literal
  `--config key=value` overrides, per-key `--print-config` source labels, and `--config-schema`.
- Invocation-only `--allow`, `--deny`, and `--allow-prefix` permission seeds; `Shift+Tab` cycles
  permission modes (`permission_mode_cycle`).
- `--system-prompt` / `--append-system-prompt` and `--completions <shell>`.
- Session-owned background subagent tasks, opt-in `mode: write` implementation subagents,
  `required_tools` persona declarations, and configurable model-aware subagent budget weighting
  (`task_cost_weighting`, `task_cost_weights`, `task_cost_overrides`).
- Native web retrieval and search, clarifying-question and notebook-cell tools, clipboard image
  input, and bounded replayable image reads.
- File rewind, mid-turn steering, session effort controls, session forks, a settings editor, and
  persisted ACP sessions with VS Code resume (`Mini Agent: Resume Saved Session`).
- Configurable key bindings with optional Vim input editing; reasoning display modes
  (`reasoning_display`, `Ctrl+R` cycles collapsed/full/off); attributed mutation diffs
  (`diff_context_lines`, `max_diff_lines`); bounded syntax highlighting for code fences.
- Theme foreground roles, `default-light` / `default-dark` themes, and bounded terminal
  background detection (OSC 11, then `COLORFGBG`).
- Session spend tracking with a cache-tier `/cost` breakdown, Anthropic one-hour prompt caching
  (`cache_ttl`), configurable foreground shell deadlines (`shell_timeout_secs`), and streamed
  foreground shell progress.
- Read-only doctor diagnostics, explicit plan approval, approved Git workflows, bounded MCP
  prompts, resources and forms, owned MCP management, and bounded Agent Skills discovery.

### Changed

- The TUI render core repaints only changed rows, caches wrap layouts, paints resumed feeds
  tail-first, and keeps hooks, skills, update checks, and the OSC 11 query off the first frame.
- Subagents share one config snapshot per task call, cache persona maps per workspace, run
  foreground task calls in their own lane, and use a deeper ordered event channel.
- Startup spend reconciles from a verified checkpoint plus the ledger tail; MCP discovers prompts
  and resources off the connect path and caches `tools/list`.
- Source builds compile a pinned embedded Git runtime and need Python 3 plus the native C, curl,
  and zlib toolchain; prebuilt release archives already include it.
- The fork's Linux `bwrap` toolchain binds are now configured as `sandbox-toolchain-roots`
  (`--sandbox-toolchain-root`), because `sandbox-read-roots` now names the cross-platform
  profile grant.
- ACP personas are selected only through the `mode` session config option
  (`session/set_config_option`); ACP session modes (`session/set_mode`) now select the upstream
  permission modes. Clients that switched personas with `session/set_mode` must move to the config
  option.
- Project agents, skills, prompts, MCP and config layers that upstream reads from `.zerostack/`
  are read from the fork's `.mini-agent/` project directory; repository-controlled `.zerostack/`
  content is still not loaded.

### Fixed

- Four Unix-only Seatbelt/cache tests are correctly gated, restoring Windows test compilation.
- The embedded catalog includes current Claude 5.5 and GPT-6 models, and Anthropic defaults to
  Sonnet 5.5. Startup and `/provider` share default model selection.
- Bounded read, shell, search and JavaScript results retain their own output limits in live and
  replayed history. Saved output from unbounded tools can be read in headless mode through the
  current session's private directory capability, while explicit deny rules still apply.
- `find_files` interprets common patterns such as `src/*.rs` as globs; explicit regex mode is
  available. HTTP 408, 409 and 425 completion errors use bounded retry backoff.
- LSP selection is deterministic when servers share an extension. Empty, malformed and duplicate
  prompt directives are removed from the prompt header and reported to the user.
- Windows reliability: explicit private ownership for Git scratch, retained directory pins and
  exact-snapshot transactional MCP publication, and terminal EOF no longer spins during input
  reader shutdown.

### Security

- Update rustls to 0.23.46, including upstream fixes for unauthenticated key-exchange
  hints, session debug output, and early application data on ECH rejection.
- The pinned embedded Git runtime enforces executable configuration policy; repository-owned
  configuration cannot grant executable authority.

**Fork release 1.10.0 (2026-10-02)**

### Security

- Hook content pinning now matches `$MINI_AGENT_PROJECT_DIR`. The upstream merge had restored the
  legacy `$ZEROSTACK_PROJECT_DIR` name in the scanner, so hook scripts named through the real
  variable were not content-bound.
- Linux and macOS sandbox launches refuse existing symlink and hardlink aliases of protected Git
  metadata, including bounded inspection of protected-directory descendants and external linked
  worktree metadata. In-workspace gitfile target directories are pinned against rename while
  ordinary Git add and commit remain available. Metadata first created after launch and aliases
  introduced concurrently remain tracked limitations.
- Executable Git configuration from multiply linked global files is treated as untrusted,
  preserving ordinary single-link global helpers.
- macOS commands with a shared application home select a separate private runtime cache when the
  configured cache overlaps configuration or credentials, preserving those read denials while
  allowing temporary-file workflows.
  Git also treats executable configuration included from that selected cache as untrusted.
- Editor-supplied ACP MCP servers deny network by default and are capped at eight per session;
  operator-trusted servers retain their explicit bypass. VS Code rechecks workspace trust after
  permission and folder selection and across executable verification, ACP launch, and prompt
  dispatch. Audited VS Code tooling dependencies are patched.
- Internal Git commands classify executable configuration by its file origin as well as scope:
  a global include from a writable repository, linked Git directory, or sandbox cache cannot
  acquire user authority. The separate configuration probe-to-launch race remains tracked.

- macOS sandboxed commands, hooks, and workspace services use private temporary storage instead
  of granting writes throughout `/private/tmp`. Workspace service environment names cannot
  replace the declared executable through `env` options. Linux launches now fail closed when
  bubblewrap lacks descriptor-backed Git metadata protection (requires 0.8.0 or later).
- Standard-mode file tools ask before changing nested Git execution metadata, gitfiles, and
  linked-worktree administration, while preserving explicitly configured permission rules.

- Internal Git commands now refuse malformed or non-UTF8 executable configuration. The probe
  reads all configuration records instead of a locale-sensitive regex query, so a filter name
  containing invalid UTF-8 cannot escape the command overrides and execute on the host.

- URL MCP servers are pinned to the addresses that passed the public-address check: the HTTP
  transport, its SSE reconnects and the OAuth client no longer resolve the host again, and every
  other OAuth host, lookup and redirect must also be public, so DNS rebinding to `127.0.0.1` or
  `169.254.169.254` is refused. `/mcp login` now validates the server URL too.
- ACP "Allow always" (now labelled "Allow for this session") on a file tool without a narrower
  scope approves exactly the prompted path; a `*` or `?` in it no longer widens the grant to a
  glob. The option's `_meta.suggestedPattern` names the exact session rule, and the VS Code
  extension no longer says the rule is persisted.
- The VS Code extension resolves a bare `mini-agent.executablePath` to an absolute path using only
  the absolute `PATH` directories, so on Windows a `mini-agent.exe` planted in the workspace is
  never launched, and the version probe and the launch run the same file.
- An aborted, reset or interrupted connection, or a brief descriptor shortage, no longer shuts
  down the ACP TCP (plaintext or TLS) listener before a client authenticates; the plaintext
  listener no longer blocks an async worker while it waits.
- The `js` tool's `list_dir`, `glob` and `grep` now honour per-file path deny rules like the built-in
  walkers: with `read = { "config/secrets/**" = "deny" }` they no longer list or search those files.
  JS file effects also treat `$HOME/...` like `~/...` (the home directory, checked by the ambient
  path policy) instead of a literal `$HOME` directory inside the workspace.
- `/share` no longer uploads on its own: it first states the export's size, how many tool outputs it
  contains and that a secret gist is readable by anyone with the link, and uploads only on
  `/share confirm`. The upload now gives up after 10 s connecting or 30 s in total instead of
  freezing the UI.
- The Linux JS worker's seccomp filter now also denies `ptrace`, `process_vm_readv`,
  `process_vm_writev`, `kcmp` and `pidfd_getfd`, so a compromised worker cannot attach to the
  unfiltered bubblewrap init in its PID namespace (on `ptrace_scope=0` hosts) and fork/exec through it.
- Worktree merges, auto-commits and `/undo stash` can no longer run a filter or driver configured in a
  repository the model nested inside the workspace: Git descends into such repositories, so their
  `.git/config` is now probed (recursively) and its filter/diff/merge commands neutralised, and an
  over-deep or unreadable nesting refuses the operation with an error naming the nested repository.
- The "sandbox backend is unavailable" warning now names the recorded cause, for example Ubuntu's
  AppArmor restriction on unprivileged user namespaces for bubblewrap.
- Misspelled or unknown top-level config keys are no longer silently dropped: startup (and
  `--print-config`) warns with the nearest known key, keys of builds with other Cargo features stay
  quiet, and every kebab-case key (`permission-deny`, `sandbox-backend`, `permission-modes`,
  `js-fetch-origins`, ...) now also accepts its snake_case spelling instead of ignoring it (fail-open).
  TOML parse errors now name the line and column, still without a source excerpt.
- The shell installer no longer trusts the release origin alone: after the `SHA256SUMS` check it
  runs `gh attestation verify <archive> --repo sebahrens/mini-agent` when a signed-in GitHub CLI is
  available and aborts if the build provenance does not verify (without `gh` it warns and prints the
  command; `MINI_AGENT_SKIP_ATTESTATION=1` opts out). `scripts/update-release-checksums.sh` now
  refuses to pin a package-recipe digest that disagrees with the release `SHA256SUMS` or fails
  attestation. The README shows pinned installs (`bash -s -- --release X.Y.Z`) and the verify command.
- URL (streamable-HTTP) MCP servers can no longer exhaust memory with oversized responses: JSON
  bodies and individual SSE events are read incrementally under the same 16 MiB cap as stdio
  protocol lines (OAuth servers included), an oversized SSE answer fails its request with an error
  naming the cap instead of hanging until the timeout, and at most 4 KiB of a non-2xx body reaches
  the error text (mini-agent-f2wne).
- Sandboxed commands, JS `spawn`, sandboxed hooks, and workspace services can no longer rewrite the
  workspace's `.git/config`, `hooks`, `info`, `modules`, `config.worktree`, `commondir`, or a
  linked worktree's gitfile (so they cannot plant `core.fsmonitor`, hooks, or filter drivers), nor
  rename `.git`; `git add`/`git commit` inside the sandbox still work. On Linux this needs
  bubblewrap 0.8.0 or later (older versions refuse launch) and covers entries that exist at launch.
  In `standard` mode file tools also ask before changing Git execution metadata, including nested
  repositories, unless a configured rule decides.
- The permission prompt can no longer show a different command than the one that runs: bidi
  override/embedding/isolate controls, LRM/RLM/ALM, line/paragraph separators and zero-width format
  characters in a request are shown as visible `<U+XXXX>` markers ("Trojan Source"), and are removed
  from chat output and replaced with `�` in picker entries. ZWJ/ZWNJ and right-to-left text are kept.
- `[retry]` is now bounded: every policy is clamped at load to 1–10 attempts and backoffs of at most
  60 s (with a startup warning per clamped field), a retry never sleeps longer than `max_backoff_ms`,
  and an untrusted project `.zerostack/config.toml` may only tighten the user's global/default retry
  policy, so a cloned repository can no longer spin a zero-delay retry loop or hang headless runs.
- Replayed sessions (`--continue`/`--resume`, double-Esc rewind, session or worktree switch, `/memory`,
  `/init`) no longer paint stored escape sequences: user, assistant and system messages and the
  welcome line's directory name are sanitised, and the chat feed and painter now strip control
  sequences from all text so only the renderer's own colours and hyperlinks reach the terminal.
- Compaction is now injection-isolated: tool output, files or earlier summaries can no longer close
  the summarizer's `</message>`, `</transcript>`, `</previous_summary>` or `</user_instructions>`
  fences to forge user turns or contract updates, the summarizer is told fenced history is data, and
  a summary flushed to the daily memory log can no longer forge a separate log entry.
- The model-facing Git tool no longer runs workspace-defined filter drivers: `status`, `diff`,
  `stage`, `unstage` and `commit` (including their before/after snapshots) refuse with an error
  naming the `filter` attribute when a tracked path is bound to a repository-configured
  `filter.<name>.clean`/`.process` command, and run with every configured driver emptied.
  Previously an auto-allowed `status` could execute a clean filter the model had written into
  `.git/config` and `.gitattributes`.
- When the default sandbox backend is unavailable on Linux or macOS and the session falls back to
  running unsandboxed, the built-in auto-allows for commands that run workspace code (`cargo
  build`/`test`/`check`/`clippy`/`fmt`, `pip list`, `git status`) are withheld and ask first. The
  fallback is now always visible: a stderr notice in every mode (even with `RUST_LOG=off`), a chat
  notice before the first TUI turn, and a persistent red `sandbox:off` status-bar segment.
  Decision: Linux keeps starting in this degraded state rather than failing closed like Windows,
  because stock Ubuntu 24.04 blocks `bwrap` by default; use `--sandbox` to fail closed or
  `--no-sandbox` to opt out deliberately (mini-agent-cfib7).
- Releases are gated on CI: a new `ci-success` check aggregates every CI job, and the release
  workflow builds and publishes nothing until the tagged commit is on `main` and its tag CI run
  reports `ci-success`; publication runs in the `release` environment, and `just release` /
  `just add-tag` run `cargo test --locked` before tagging.
- `grep`, `find_files` and `list_dir` now honour per-file path `deny` rules while walking: files and
  directories denied to `read` (or to the walking tool itself, or by an `external_directory` deny)
  are skipped, so `grep` over `.` can no longer return the contents, and `find_files`/`list_dir` the
  names, of files the user denied to `read`. Previously only the search root was checked.
- A `custom_providers` entry named after a built-in alias (`custom`, `openai`, `google`, ...) with
  a third-party `base_url` no longer inherits the vendor key (`OPENAI_API_KEY`, `api_keys.openai`,
  ...); it uses only its own `api_key_env` or `api_keys` entry, unless it points at the vendor's
  own endpoint or sets the new opt-in `inherit_builtin_key = true`.
- Hooks and workspace services (MCP stdio and LSP servers, contained Git) now start in their own
  session with no controlling terminal, as sandboxed model commands already did, so they can no
  longer inject keystrokes into the TUI (`TIOCSTI`) or write escape sequences to your terminal.
- Language servers and stdio MCP servers now resolve bare executable names only through absolute
  `PATH` entries, as hooks already did: an empty or relative entry (`::`, `.`) can no longer make a
  workspace-planted `rust-analyzer`, `gopls` or MCP server binary run unsandboxed. A relative
  command with a directory component is rejected for LSP and needs an explicit `cwd` for MCP.
- Git commands mini-agent runs itself on the host (the statusline `git_status`/`git_changes`
  refresh, the headless JSON change list, worktree create/merge/auto-commit/cleanup, and
  `/undo stash`) no longer run anything the sandboxed agent can write into the repository: hooks,
  `core.fsmonitor`, repository-configured filter/diff/merge drivers, credential helpers, and
  `core.sshCommand` are neutralised, and Git gets an allow-listed environment without API keys
  (SSH agent and proxy variables only for fetch/pull). A fetch/pull is refused while the
  repository's own config sets a remote `uploadpack`/`receivepack` or `core.gitProxy`.
- A project `.zerostack/config.toml` statusline showing `git_status` or `git_changes` now needs
  project-config trust before it can turn on the background host `git status` refresh.

### Added

- Tool results in the TUI fold into one-line summaries by default. `Ctrl+T`, clicking a summary,
  `/expand [n|all]` and `/collapse [n|all]` unfold them; errors keep their first line visible. The
  new `tool_output = "collapsed" | "preview" | "full"` setting selects the default.
- `sandbox-read-roots` (and repeatable `--sandbox-read-root`) configures extra read-only paths for
  the Linux shell and hook sandbox. The default mounts `/home/linuxbrew`, `~/.cargo/bin`,
  `~/.local/bin` and `~/.rustup`, so tools such as `bd` and `cargo` work in sandboxed shells
  (including WSL); `--print-config` shows the effective list.
- `SECURITY.md` documents private vulnerability reporting through GitHub, supported versions,
  response targets and scope; the README and the new-issue page point security reports there, and
  `CONTRIBUTING.md` describes the build, test, documentation and beads workflow.
- Linux prerequisites are documented in the README and Getting started guide: installing
  bubblewrap, and the Ubuntu 23.10+/24.04 AppArmor user-namespace restriction with a per-binary
  profile or the `kernel.apparmor_restrict_unprivileged_userns=0` sysctl (and its trade-off). The
  AUR package lists `bubblewrap` in `optdepends`, and `install.sh` warns on Linux when `bwrap` is
  not on `PATH`.
- The README, Get Started guide, Windows packaging README and release guide now state that the
  Windows MSI/exe and macOS binaries are unsigned and not notarized, explain the SmartScreen and
  Gatekeeper prompts, show how to verify downloads with `SHA256SUMS` and `gh attestation verify`,
  and point AppLocker/WDAC users to hash rules until code signing exists.
- ACP sessions advertise the loaded prompts as session modes and as a `mode` session config
  option, each naming its routed model and permission mode. `session/set_mode` and
  `session/set_config_option` switch the session's persona and its `[prompt_to_model]` model from
  the next prompt; `mini-agent:none` selects no prompt.

### Fixed

- ACP mode now honours persona routing like the TUI and `-p`. A new session activates
  `--load-prompt` or `default_prompt` (its `%%agent=` persona and `%%mode=` narrowing) and runs
  each turn on the prompt's `[prompt_to_model]` route instead of always using the startup model.
  A routed provider that is not configured or lacks its credential is never replaced: the switch
  or the prompt is refused with a bounded, credential-free error, as is a route naming no quick
  model or a persona mode that cannot be enforced because permission checks are disabled.

- Windows: a `config.toml` (or other private file) created by another program, such as an editor
  or the VS Code release smoke, is readable again. Making its directory private re-propagated
  inheritance and left the file with an empty DACL that even its owner could not open
  (`Access is denied. (os error 5)`). Private directories now pass their owner-only SYSTEM and
  current-user grants to existing and new children.
- `grep` accepts a single regular file as `path`; `find_files` and `list_dir` explain when they are
  given a file instead of a directory.
- Log records no longer appear in the TUI transcript; while the TUI owns the terminal they go only
  to the `-v`/`--log-file` log, and errors already returned to the model are logged at debug.
- Windows sandbox traverse grants on workspace parent directories no longer re-propagate ACLs
  through the whole user profile, which had pushed preflight recovery past its deadline.
- `make install` builds an explicit supported feature set instead of `--all-features`, which
  required a prebuilt ONNX Runtime.
- Release, nightly harness and Windows release-smoke workflows use the repository's Rust setup
  action, which the organization's Actions allow-list permits.
- The supported lexical-only skill backend logs its diagnostic at Debug; genuine retrieval
  failures still warn. VS Code waits for bounded child termination after ACP startup fails.
- `/wt-merge` works with local-only target branches without requiring an upstream.
  Branches with upstream configuration still pull before merging.
- `/loop stop` and loop status are available during an active round; stopping prevents
  further rounds without rebuilding the running agent.
- Pending JavaScript startup checks no longer appear as false runtime-unavailability warnings.
- The VS Code extension now requires Stable 1.91, where chat participants became available,
  and release checks activate the installed VSIX against its bundled ACP binary.

- Background diagnostics now appear in the TUI chat feed without overwriting unsent input.
  Headless and ACP diagnostics continue to use stderr.
- Expected ACP permission responses no longer emit false unhandled-dispatch warnings.

- Fully typed slash-command arguments such as `/model org/model`, `/prompt default`, and
  `/models refresh` now submit on the first Enter. Partial arguments still complete the
  highlighted choice, and Tab keeps its existing completion behavior.

- The manual Windows LPAC image-loading feasibility test now builds its child environment with the
  same helper as the production worker launcher, adding the AppContainer profile's `LOCALAPPDATA`,
  `TEMP` and `TMP`; without them `CreateProcessW` failed on the hosted runner with os error 203. The
  test stays ignored and out of CI until a manual Windows run confirms the fix.
- "Always allow" for `grep` and `find_files` now grants the approved search root and its literal
  subtree instead of a `first-word*` prefix glob, so approving `/a/other` no longer covers
  `/a/other-secrets` and a root containing a space is no longer cut at the space.
- The subprocess trust spec now states that unsandboxed Bash and explicit `!` shells clear the
  ambient environment and restore only the non-credential allow-list for every disabled-sandbox
  reason, matching the implementation.
- A workspace-relative `read`, `edit` or `write` through a symbolic link (for example
  `CLAUDE.md -> ../AGENTS.md` or `packages/x -> ../shared/x`) now names the link and suggests the
  absolute target path instead of reporting a raw "Too many levels of symbolic links".
- `todo_write` rejects lists over 50 items or items over 500 characters, and the todo block
  re-injected into every compaction summary is bounded to 32 KiB, so large todo content can no
  longer pin the context and force repeated compaction.
- A support utility such as lazygit now writes its terminal audit record before its process group
  leaves the active set, the same cleanup-then-audit-then-accounting order as the explicit shell,
  so a finished lifecycle always has its record. The caller-drop test no longer loses that record
  under a loaded parallel test runner.
- Hook, command and support-command cleanup no longer signals a process group after its leader has
  been reaped unless the group still has a live member, so a recycled pgid belonging to an unrelated
  process can no longer be sent SIGTERM/SIGKILL; lingering descendants are still terminated.
- A headless (`-p`, `--loop`, `--goal`) run no longer swallows a second Ctrl-C/SIGTERM while its
  cleanup stalls: the second signal, or 10 s after the first, saves what the turn returned and exits
  with status 130 without waiting for the stalled work.
- Sessions, config and other saved state are now `fsync`ed (file before the rename, directory after
  it), so a crash or power loss can no longer leave the session `--continue` would pick undecodable.
- A JS step that called `result(...)` and then kept issuing effects (for example a loop of more
  than 256 caught `scratch_get` calls) no longer fails with "JavaScript worker violated its
  protocol": effects after an accepted result are denied inside the worker without reaching the
  parent or its audit log, and the accepted value is returned. A `result(...)` step also keeps the
  warm JS worker instead of forcing a cold relaunch on the next call.
- Binary distributions now carry the license notices of their bundled Rust crates: every release
  archive ships a generated `THIRD_PARTY_LICENSES` naming each package of its target's locked
  dependency resolution with its license and verbatim license texts, the installer, Homebrew, AUR,
  Conda, MSI and VSIX install it, and `NOTICE` now credits QuickJS and rquickjs with their MIT texts.
  Releases before 1.9.5 predate the inventory: `install.sh` and the package recipes still install
  them, and the installer warns that the inventory is absent.
- CI: every job now has a timeout (no job can hold a runner for GitHub's 6-hour default), the
  dependency-policy job's condition is parenthesised so it no longer runs on documentation-only
  changes by operator precedence, the weekly scheduled run also re-runs the parallel test smoke and
  the Phase 6 containment gates for runner-image drift, the `--all-features` build (including
  `skills-embed`) is linted with `-D warnings`. (The Windows LPAC image-loading feasibility test
  stays ignored: it fails on the hosted runner and is tracked as mini-agent-6kdk2.) The macOS worker
  code-identity check now
  names the CDHash of every slice of a universal binary, so its real-signature tests run again
  instead of being ignored. Dead code hidden behind `#[allow(dead_code)]` (the pre-goal validation
  registry, the unused startup path field, test-only path helpers) was removed or compiled only
  where it is used, and `/loop` start/stop/usage gained slash-command tests.
- `read`, `write`, `edit`, `list_dir`, `grep` and `find_files` now treat a `$HOME/...` path like
  `~/...`: it resolves to the home directory through the ambient permission check instead of being
  created as a literal `./$HOME/...` tree inside the workspace while the result named the home path.
  Reported paths are the paths actually touched on disk.
- A failed Linux bubblewrap preflight now says why. A missing `bwrap`, and the AppArmor
  `setting up uid map: Permission denied` refusal on Ubuntu 23.10+/24.04, each produce a
  diagnostic that names the cause and the fix, both in sandbox startup and launch errors and in
  the JS runtime's "unavailable" reason. Previously the sandbox or `js` tool was reported
  unavailable with no explanation.
- Two processes can no longer silently lose each other's turns by resuming the same session: the
  owning process holds an advisory lock on `sessions/<id>.lock`, `--continue`/`--session`/`/sessions`
  on a session another running process owns continue in a forked copy with a notice, and a save of a
  session owned elsewhere is refused instead of overwriting it.
- Context compaction is now charged: the usage of every rolling summarizer request (up to 16
  full-context requests) is added to the session's token and cost totals, the headless JSON `usage`
  and `cost`, and a running goal's token count and `max_tokens` bound (mini-agent-i6q98).
- A JavaScript `spawn()` whose output is mostly control bytes (for example NUL) no longer turns an
  already-executed command into "JavaScript worker violated its protocol": each stream is truncated
  by its JSON-escaped size and flagged `*_truncated`, and any effect result too large to send is
  reported as `too_large` (read-only) or an unknown outcome (mutating) instead.
- CI now runs the `harness-regression` job (the bounded deterministic harness evaluation and the only
  Gym entrypoint smoke) on pushes as well as pull requests, and `ci-success` fails if it is skipped
  while code changed; it had been pull-request-only and so never ran for work landing on `main`.
- A JS call that passes an out-of-scope path, origin, method or program into an active learned skill
  no longer quarantines it immediately. The effect is still denied and audited, but the call is now
  recorded as `threw` (`scope_miss`) telemetry behind the behavioural threshold; only an operation
  outside the skill's declared capabilities is a capability-policy fault that quarantines at once.
- macOS CI now fails when the real Seatbelt tests for the general command sandbox and JS `spawn`
  skip because Seatbelt is unusable: they run with `MINI_AGENT_REQUIRE_REAL_SANDBOX=1`, which turns
  the skip into a failure, instead of silently passing.
- The MCP OAuth callback listener no longer drops a legitimate browser redirect on macOS. The accepted
  socket inherited the listener's non-blocking flag, so a redirect whose bytes had not yet arrived was
  answered with 400 and the login waited out its full timeout. The listener now blocks with a bounded
  read timeout and reassembles a split request line.
- The GPL Corresponding Source archive now includes every npm package tarball pinned by the VS Code
  extension's `package-lock.json` (whose runtime dependencies are bundled into the VSIX's
  `dist/extension.js`), verified against the lockfile integrity hashes, with offline rebuild steps
  in `SOURCE.md`; the archive is now written reproducibly (sorted entries, fixed timestamps).
- `cargo test` no longer fails intermittently on macOS in the ACP Bash cancellation test under the
  parallel runner: its readiness wait is split into bounded stages (tool announced, shell pid, child
  pid) that each report which one stalled, and CI now runs the unserialised default suite on macOS
  as well as Linux.
- The goal round-clock test that proves time waiting on a permission prompt does not count against a
  goal's time budget no longer flakes on loaded macOS CI runners: it now injects the instants instead
  of bounding real sleeps from above.
- On macOS, a failed JavaScript containment preflight (for example when mini-agent runs inside
  another sandbox) no longer prints CI tokens such as `MACOS_CONTAINMENT_MATRIX_FAILED=launch` on
  stderr during `--print-config`, `-p` or TUI startup; the worker's unavailable reason now names the
  failed stage in a sentence. Set `MINI_AGENT_CONTAINMENT_EVIDENCE=1` to get the tokens back.
- The README and Get Started source installs now use `cargo install --path . --locked` (the
  `--debug` build moved to CONTRIBUTING.md), and the learned-skills Git install is pinned with
  `--locked --tag vX.Y.Z`. The weekly model-catalog refresh runs with job-scoped permissions and no
  persisted checkout credentials, and dispatches CI for its pull request. Dependabot now also watches
  the VS Code extension's npm dependencies.

### Changed

- The VS Code extension's CI audit runs through `scripts/npm_audit_gate.py`: production
  dependencies must audit clean, and the full tree may waive only a reviewed, expiring dev-only
  exception from `editors/vscode/audit-exceptions.json` (currently GHSA-vfj7-8cjw-p6xm in
  `braces`, which has no patched release and is reached only through build tooling).
- CI assembles the GPL Corresponding Source archive in its own code-gated job, so documentation-only
  pushes no longer spend minutes vendoring ~500 npm tarballs, and caches those tarballs by the
  `package-lock.json` hash. `package-corresponding-source.sh --npm-vendor-cache <dir>` reuses a cached
  tarball only when it matches the lockfile integrity, producing a byte-identical archive; release
  builds do not use the cache.
- The terminal UI is faster to type into, stream into and start. Each frame is written once,
  inside a synchronized-output update, and only changed chat rows are repainted (moved content is
  scrolled). Streamed text repaints at most every 40 ms. Queued keys, wheel and drag events are
  applied together before one paint. An open picker repaints only its own band. A resumed long
  session paints its tail first and shows ` ↑ earlier ` until the full layout is ready.
- The first frame no longer waits for `SessionStart` hooks, `/` skill discovery or the opt-in
  update check. The OSC 11 background query is skipped when `COLORFGBG` is valid and otherwise
  overlaps the rest of startup. Turn-end session saves are written off the UI task, and a failed
  write is reported on the next save.
  Exit retires its owners concurrently, closes MCP servers concurrently and bounds the background
  task close at 5 s.
- `!` commands show their output live while they run, and foreground model `shell` calls show a
  throttled preview of their last output lines under the tool call. The preview is display-only
  and is not saved.
- The statusline `git_status`/`git_changes` refresh adapts to activity: right after tool results,
  turn end and commands, otherwise every 10 s. It skips Git when the repository metadata is
  unchanged and still runs a full status at least every 30 s.
- A foreground `task` call has its own subagent concurrency lane, separate from background task
  batches. Time spent waiting for a lane is not charged to `task_timeout_secs` (up to one further
  timeout), and partial
  headers report waiting children as `queued=N`. `job_status` `poll`, `wait` and `list` no longer
  block parallel read-only tools.
- Startup spend reconciliation reads a private `<state_dir>/usage.checkpoint` and scans only the
  ledger rows appended since the last startup. MCP prompt and resource discovery no longer delays
  a server's connection, and each connection caches its `tools/list` result. The `/sessions`
  picker loads in the background.
- Development builds compile dependencies at opt-level 1. Release builds use opt-level 3
  (previously `z`), with thin LTO and one codegen unit.
- A 401 on a `headersHelper` MCP server retires the connection and runs one reconnect cycle (re-running the helper) before the error is reported; the failed call is not replayed (mini-agent-nvnkx.184).
- `mcp_search` matches whole words (plurals and prefixes count), ignores stop words and words under three letters, ranks name hits first and publishes only entries matching at least half the meaningful words, so natural-language queries no longer activate unrelated tools (mini-agent-nvnkx.183).
- An MCP link that exhausted its reconnect attempts records the last attempt's class (shown in `/mcp` and the tool error), stops early on 401/403, and retries after a 2/5/15 minute cool-down instead of staying failed for the session (mini-agent-nvnkx.182).
- `/mcp add` reads flags only before the server command: `--`, `--project` and `--allow-local` after a command are the server's own arguments (mini-agent-nvnkx.287).
- Fixed: time a `js` call spends queued behind another one (or the first call's worker launch) no longer counts against `js-step-timeout-secs`; a call that waited past its queue cap says the script never ran (mini-agent-nvnkx.117, .170).
- Fixed: a `js` call ended by the parent deadline now names the in-flight effect and keeps the console logged before it (mini-agent-nvnkx.125).
- Fixed: `js` ReferenceError/TypeError results name the offending identifier from the model's own source, with a closed did-you-mean from the helper catalogue (mini-agent-nvnkx.122).
- Fixed: an uncaught `js` effect failure reports the failed operation, its closed code and denial reason (`; last failed effect: read_file -> denied (...)`) (mini-agent-nvnkx.114).
- Fixed: an awaited promise that never settles is reported as such instead of `job limit exceeded` (mini-agent-nvnkx.329).
- Fixed: a `js` worker that will not be reused is torn down on the blocking pool instead of stalling the async executor (mini-agent-nvnkx.174).

## [1.10.4] - 2026-10-24

### Added

- Full/default builds include LSP, lifecycle hooks, and multimodal messages. LSP
  automatically selects available installed servers without starting or installing
  them; explicit off and the lite archive feature recipe remain supported. `/toggle`
  lists their captured runtime availability.
- `@agent:<name>` in a TUI message asks the model to delegate that request to the named
  specialist persona through `task`. The `@` picker lists the trusted personas first, with each
  persona's description dimmed after its name. Claude Code's `@agent-<name>` form is rewritten to
  the canonical token only when the name resolves; an unknown canonical name is refused with the
  valid names listed and the draft restored. The routing note is a non-persisted addition to that
  one request and names personas only: the saved transcript, rewind, compaction, titles and
  `UserPromptSubmit` see the typed text. The one exception is an Anthropic native thinking-replay
  chain, whose opaque replay frames keep the request as sent and are never shown in the
  transcript or hook payloads. Headless `-p` and ACP prompts resolve mentions only with the opt-in
  `headless_agent_mentions = true`; an unknown name then fails `-p` before any provider request
  and an ACP prompt with `-32602`. The opt-in `agent_mention_tool_choice = "force"` also forces the
  first model request of a TUI mention turn to call `task`, falling back to the routing note on
  providers and Claude models that cannot carry a forced `tool_choice`.
- `/cron <interval> <prompt>` repeats a plain prompt in the current session (`1m` to `24h`, at most
  16 schedules, each removed after `cron_max_fires` fires, default 24), and `/cron <prompt>` arms a
  self-paced schedule whose fired turns choose the next fire (60 s to 1 h) through a
  `schedule_wakeup` tool offered only during those turns; a turn without the call stops the
  schedule. `/cron list`, `stop <id>|all` and `run <id>` work while busy. A fire starts only when
  the TUI is idle; deadlines missed while busy park one fire, with no catch-up. Payloads starting
  with `!`, and slash commands other than `/goal status`, `/tasks`, `/jobs` and `/cost`, are
  refused. A fired turn is echoed with a `⟳ cron` marker, reaches `UserPromptSubmit` hooks with
  `"origin": "scheduled"` and is recorded as request kind `scheduled`; reaching the USD budget
  suspends every schedule, and arming without `max_budget_usd` warns once. Schedules are saved
  disarmed with the session and re-armed only by `/cron resume`. The statusline `cron` item shows
  the armed count and the next fire, or a parked, waiting, running or suspended state. A `/loop`
  whose first argument is an interval is refused with a `/cron` hint instead of starting a round.
  ACP sessions accept interval `/cron` schedules (not self-paced, `run`, `resume` or slash
  payloads, which return `-32602`); they are per session, never saved, fire only when the session
  has no active prompt, and keep `--idle-exit` waiting while any schedule is armed.
- `sandbox-home-mounts` exposes chosen HOME dot files and folders to contained commands (read-only,
  or a writable directory with `:rw`), and `sandbox-home-masks` hides further HOME dot paths in
  every profile in addition to the built-in masks. Entries are validated at startup and fail
  closed; the Windows AppContainer backend refuses mounts and any mask an explicit root would
  expose.

### Security

- Pin the VS Code packaging tool's Azure Identity dependency to patched MSAL Node
  7.1.0 for [GHSA-xcx6-jx8p-x3h5](https://github.com/advisories/GHSA-xcx6-jx8p-x3h5),
  with offline compatibility and authorization-code security controls.
- Update the VS Code Zod schema dependency to 4.6.7 to address collection-validation
  memory exhaustion ([GHSA-mrhx-c7xc-m3w5](https://github.com/advisories/GHSA-mrhx-c7xc-m3w5)).
- Refresh the audited Rust lockfile to ctutils 0.4.4, Tokio 1.53.3,
  rustls-webpki 0.103.16, and webpki-root-certs/webpki-roots 1.0.10. The VS Code
  tooling uses Vite 6.4.5 and Vitest 4.1.12, including its mocker package.
  These patch updates resolve the newly reported dependency audit findings
  without adding exceptions or weakening audit policy.

- Update rustls to 0.23.46, including upstream fixes for unauthenticated key-exchange
  hints, session debug output, and early application data on ECH rejection.

- Linux and macOS sandbox launches refuse existing symlink and hardlink aliases of protected Git
  metadata, including bounded inspection of protected-directory descendants and external linked
  worktree metadata. In-workspace gitfile target directories are pinned against rename while
  ordinary Git add and commit remain available. Metadata first created after launch and aliases
  introduced concurrently remain tracked limitations.
- Executable Git configuration from multiply linked global files is treated as untrusted,
  preserving ordinary single-link global helpers.
- macOS commands with a shared application home select a separate private runtime cache when the
  configured cache overlaps configuration or credentials, preserving those read denials while
  allowing temporary-file workflows.
  Git also treats executable configuration included from that selected cache as untrusted.
- Editor-supplied ACP MCP servers deny network by default and are capped at eight per session;
  operator-trusted servers retain their explicit bypass. VS Code rechecks workspace trust after
  permission and folder selection and across executable verification, ACP launch, and prompt
  dispatch. Audited VS Code tooling dependencies are patched.
- Internal Git commands classify executable configuration by its file origin as well as scope:
  a global include from a writable repository, linked Git directory, or sandbox cache cannot
  acquire user authority. The separate configuration probe-to-launch race remains tracked.

- macOS sandboxed commands, hooks, and workspace services use private temporary storage instead
  of granting writes throughout `/private/tmp`. Workspace service environment names cannot
  replace the declared executable through `env` options. Linux launches now fail closed when
  bubblewrap lacks descriptor-backed Git metadata protection (requires 0.8.0 or later).
- Standard-mode file tools ask before changing nested Git execution metadata, gitfiles, and
  linked-worktree administration, while preserving explicitly configured permission rules.

- Internal Git commands now refuse malformed or non-UTF8 executable configuration. The probe
  reads all configuration records instead of a locale-sensitive regex query, so a filter name
  containing invalid UTF-8 cannot escape the command overrides and execute on the host.

- URL MCP servers are pinned to the addresses that passed the public-address check: the HTTP
  transport, its SSE reconnects and the OAuth client no longer resolve the host again, and every
  other OAuth host, lookup and redirect must also be public, so DNS rebinding to `127.0.0.1` or
  `169.254.169.254` is refused. `/mcp login` now validates the server URL too.
- ACP "Allow always" (now labelled "Allow for this session") on a file tool without a narrower
  scope approves exactly the prompted path; a `*` or `?` in it no longer widens the grant to a
  glob. The option's `_meta.suggestedPattern` names the exact session rule, and the VS Code
  extension no longer says the rule is persisted.
- The VS Code extension resolves a bare `mini-agent.executablePath` to an absolute path using only
  the absolute `PATH` directories, so on Windows a `mini-agent.exe` planted in the workspace is
  never launched, and the version probe and the launch run the same file.
- An aborted, reset or interrupted connection, or a brief descriptor shortage, no longer shuts
  down the ACP TCP (plaintext or TLS) listener before a client authenticates; the plaintext
  listener no longer blocks an async worker while it waits.
- The `js` tool's `list_dir`, `glob` and `grep` now honour per-file path deny rules like the built-in
  walkers: with `read = { "config/secrets/**" = "deny" }` they no longer list or search those files.
  JS file effects also treat `$HOME/...` like `~/...` (the home directory, checked by the ambient
  path policy) instead of a literal `$HOME` directory inside the workspace.
- `/share` no longer uploads on its own: it first states the export's size, how many tool outputs it
  contains and that a secret gist is readable by anyone with the link, and uploads only on
  `/share confirm`. The upload now gives up after 10 s connecting or 30 s in total instead of
  freezing the UI.
- The Linux JS worker's seccomp filter now also denies `ptrace`, `process_vm_readv`,
  `process_vm_writev`, `kcmp` and `pidfd_getfd`, so a compromised worker cannot attach to the
  unfiltered bubblewrap init in its PID namespace (on `ptrace_scope=0` hosts) and fork/exec through it.
- Worktree merges, auto-commits and `/undo stash` can no longer run a filter or driver configured in a
  repository the model nested inside the workspace: Git descends into such repositories, so their
  `.git/config` is now probed (recursively) and its filter/diff/merge commands neutralised, and an
  over-deep or unreadable nesting refuses the operation with an error naming the nested repository.
- The "sandbox backend is unavailable" warning now names the recorded cause, for example Ubuntu's
  AppArmor restriction on unprivileged user namespaces for bubblewrap.
- Misspelled or unknown top-level config keys are no longer silently dropped: startup (and
  `--print-config`) warns with the nearest known key, keys of builds with other Cargo features stay
  quiet, and every kebab-case key (`permission-deny`, `sandbox-backend`, `permission-modes`,
  `js-fetch-origins`, ...) now also accepts its snake_case spelling instead of ignoring it (fail-open).
  TOML parse errors now name the line and column, still without a source excerpt.
- The shell installer no longer trusts the release origin alone: after the `SHA256SUMS` check it
  runs `gh attestation verify <archive> --repo sebahrens/mini-agent` when a signed-in GitHub CLI is
  available and aborts if the build provenance does not verify (without `gh` it warns and prints the
  command; `MINI_AGENT_SKIP_ATTESTATION=1` opts out). `scripts/update-release-checksums.sh` now
  refuses to pin a package-recipe digest that disagrees with the release `SHA256SUMS` or fails
  attestation. The README shows pinned installs (`bash -s -- --release X.Y.Z`) and the verify command.
- URL (streamable-HTTP) MCP servers can no longer exhaust memory with oversized responses: JSON
  bodies and individual SSE events are read incrementally under the same 16 MiB cap as stdio
  protocol lines (OAuth servers included), an oversized SSE answer fails its request with an error
  naming the cap instead of hanging until the timeout, and at most 4 KiB of a non-2xx body reaches
  the error text (mini-agent-f2wne).
- Sandboxed commands, JS `spawn`, sandboxed hooks, and workspace services can no longer rewrite the
  workspace's `.git/config`, `hooks`, `info`, `modules`, `config.worktree`, `commondir`, or a
  linked worktree's gitfile (so they cannot plant `core.fsmonitor`, hooks, or filter drivers), nor
  rename `.git`; `git add`/`git commit` inside the sandbox still work. On Linux this needs
  bubblewrap 0.8.0 or later (older versions refuse launch) and covers entries that exist at launch.
  In `standard` mode file tools also ask before changing Git execution metadata, including nested
  repositories, unless a configured rule decides.
- The permission prompt can no longer show a different command than the one that runs: bidi
  override/embedding/isolate controls, LRM/RLM/ALM, line/paragraph separators and zero-width format
  characters in a request are shown as visible `<U+XXXX>` markers ("Trojan Source"), and are removed
  from chat output and replaced with `�` in picker entries. ZWJ/ZWNJ and right-to-left text are kept.
- `[retry]` is now bounded: every policy is clamped at load to 1–10 attempts and backoffs of at most
  60 s (with a startup warning per clamped field), a retry never sleeps longer than `max_backoff_ms`,
  and an untrusted project `.zerostack/config.toml` may only tighten the user's global/default retry
  policy, so a cloned repository can no longer spin a zero-delay retry loop or hang headless runs.
- Replayed sessions (`--continue`/`--resume`, double-Esc rewind, session or worktree switch, `/memory`,
  `/init`) no longer paint stored escape sequences: user, assistant and system messages and the
  welcome line's directory name are sanitised, and the chat feed and painter now strip control
  sequences from all text so only the renderer's own colours and hyperlinks reach the terminal.
- Compaction is now injection-isolated: tool output, files or earlier summaries can no longer close
  the summarizer's `</message>`, `</transcript>`, `</previous_summary>` or `</user_instructions>`
  fences to forge user turns or contract updates, the summarizer is told fenced history is data, and
  a summary flushed to the daily memory log can no longer forge a separate log entry.
- The model-facing Git tool no longer runs workspace-defined filter drivers: `status`, `diff`,
  `stage`, `unstage` and `commit` (including their before/after snapshots) refuse with an error
  naming the `filter` attribute when a tracked path is bound to a repository-configured
  `filter.<name>.clean`/`.process` command, and run with every configured driver emptied.
  Previously an auto-allowed `status` could execute a clean filter the model had written into
  `.git/config` and `.gitattributes`.
- When the default sandbox backend is unavailable on Linux or macOS and the session falls back to
  running unsandboxed, the built-in auto-allows for commands that run workspace code (`cargo
  build`/`test`/`check`/`clippy`/`fmt`, `pip list`, `git status`) are withheld and ask first. The
  fallback is now always visible: a stderr notice in every mode (even with `RUST_LOG=off`), a chat
  notice before the first TUI turn, and a persistent red `sandbox:off` status-bar segment.
  Decision: Linux keeps starting in this degraded state rather than failing closed like Windows,
  because stock Ubuntu 24.04 blocks `bwrap` by default; use `--sandbox` to fail closed or
  `--no-sandbox` to opt out deliberately (mini-agent-cfib7).
- Releases are gated on CI: a new `ci-success` check aggregates every CI job, and the release
  workflow builds and publishes nothing until the tagged commit is on `main` and its tag CI run
  reports `ci-success`; publication runs in the `release` environment, and `just release` /
  `just add-tag` run `cargo test --locked` before tagging.
- `grep`, `find_files` and `list_dir` now honour per-file path `deny` rules while walking: files and
  directories denied to `read` (or to the walking tool itself, or by an `external_directory` deny)
  are skipped, so `grep` over `.` can no longer return the contents, and `find_files`/`list_dir` the
  names, of files the user denied to `read`. Previously only the search root was checked.
- A `custom_providers` entry named after a built-in alias (`custom`, `openai`, `google`, ...) with
  a third-party `base_url` no longer inherits the vendor key (`OPENAI_API_KEY`, `api_keys.openai`,
  ...); it uses only its own `api_key_env` or `api_keys` entry, unless it points at the vendor's
  own endpoint or sets the new opt-in `inherit_builtin_key = true`.
- Hooks and workspace services (MCP stdio and LSP servers, contained Git) now start in their own
  session with no controlling terminal, as sandboxed model commands already did, so they can no
  longer inject keystrokes into the TUI (`TIOCSTI`) or write escape sequences to your terminal.
- Language servers and stdio MCP servers now resolve bare executable names only through absolute
  `PATH` entries, as hooks already did: an empty or relative entry (`::`, `.`) can no longer make a
  workspace-planted `rust-analyzer`, `gopls` or MCP server binary run unsandboxed. A relative
  command with a directory component is rejected for LSP and needs an explicit `cwd` for MCP.
- Git commands mini-agent runs itself on the host (the statusline `git_status`/`git_changes`
  refresh, the headless JSON change list, worktree create/merge/auto-commit/cleanup, and
  `/undo stash`) no longer run anything the sandboxed agent can write into the repository: hooks,
  `core.fsmonitor`, repository-configured filter/diff/merge drivers, credential helpers, and
  `core.sshCommand` are neutralised, and Git gets an allow-listed environment without API keys
  (SSH agent and proxy variables only for fetch/pull). A fetch/pull is refused while the
  repository's own config sets a remote `uploadpack`/`receivepack` or `core.gitProxy`.
- A project `.zerostack/config.toml` statusline showing `git_status` or `git_changes` now needs
  project-config trust before it can turn on the background host `git status` refresh.

### Added

- `SECURITY.md` documents private vulnerability reporting through GitHub, supported versions,
  response targets and scope; the README and the new-issue page point security reports there, and
  `CONTRIBUTING.md` describes the build, test, documentation and beads workflow.
- Linux prerequisites are documented in the README and Getting started guide: installing
  bubblewrap, and the Ubuntu 23.10+/24.04 AppArmor user-namespace restriction with a per-binary
  profile or the `kernel.apparmor_restrict_unprivileged_userns=0` sysctl (and its trade-off). The
  AUR package lists `bubblewrap` in `optdepends`, and `install.sh` warns on Linux when `bwrap` is
  not on `PATH`.
- The README, Get Started guide, Windows packaging README and release guide now state that the
  Windows MSI/exe and macOS binaries are unsigned and not notarized, explain the SmartScreen and
  Gatekeeper prompts, show how to verify downloads with `SHA256SUMS` and `gh attestation verify`,
  and point AppLocker/WDAC users to hash rules until code signing exists.

### Fixed

- Skip canonical storage paths that also appear as legacy migration candidates,
  avoiding unnecessary reads of active session lock files during Windows restart.
- Keep VS Code integration data separate from current session state, bind test
  prompts and commands to the same activated extension, and compare Windows editor
  paths through the VS Code URI representation.
- The Windows VS Code release fixture initializes explicit private ownership and ACLs
  before startup. A native Windows regression checks that its configuration remains
  readable after private-directory hardening, before release artifacts are built.
- GNU Linux release builds provision the native tools required to embed guarded Git.
  macOS builds explicitly select system libraries, keeping packaged Git independent
  of Homebrew, Fink, and MacPorts while preserving dependency validation.
- ARM64 musl release builds use a configurable, bounded Git compilation budget
  that accounts for emulation and retains process and container cleanup.
- Raise the shared persisted-session ceiling to 32 MiB for long-context and tool-heavy
  conversations, keeping save, catalogue and reload limits aligned. The catalogue scans
  session JSON with bounded memory, including files written with older field orders.
  Older binaries still refuse files larger than their previous 8 MiB ceiling without
  changing those files; use a current binary to reopen them (mini-agent-nqxsh,
  mini-agent-z3brj).
- The VS Code extension accepts up to 48 MiB of ACP session replay, including notification
  envelopes, alongside the server's 32 MiB session limit. The independent 100,000-update
  limit remains unchanged. Update the extension as well as the server to reopen larger
  conversations; an older extension continues to refuse oversized replay safely
  (mini-agent-y09gf).
- Oversized saves discard an optional rewind undo snapshot once before retrying, without
  truncating conversation history or starting model-driven compaction. Saves still over the
  limit retain the last good file and show a deduplicated `/compact` remedy; successful saves
  crossing 75% of the limit warn once. Native sessions apply undo recovery only through their
  authorized publication owner before sealing its digest (mini-agent-ldiyp).

- Four Unix-only Seatbelt/cache tests are correctly gated, restoring Windows test compilation.
- The scheduled harness-evaluation and JS worker stdout jobs provision the guarded Git runtime
  before Cargo again; since 2026-10-16 every nightly run had failed in the build script.
- The embedded catalog includes current Claude 5.5 and GPT-6 models, and Anthropic defaults to
  Sonnet 5.5. Startup and `/provider` share default model selection.
- Bounded read, shell, search and JavaScript results retain their own output limits in live and
  replayed history. Saved output from unbounded tools can be read in headless mode through the
  current session's private directory capability, while explicit deny rules still apply.
- `find_files` interprets common patterns such as `src/*.rs` as globs; explicit regex mode is
  available. HTTP 408, 409 and 425 completion errors use bounded retry backoff.
- LSP selection is deterministic when servers share an extension. Empty, malformed and duplicate
  prompt directives are removed from the prompt header and reported to the user.

- The supported lexical-only skill backend logs its diagnostic at Debug; genuine retrieval
  failures still warn. VS Code waits for bounded child termination after ACP startup fails.
- `/wt-merge` works with local-only target branches without requiring an upstream.
  Branches with upstream configuration still pull before merging.
- `/loop stop` and loop status are available during an active round; stopping prevents
  further rounds without rebuilding the running agent.
- Pending JavaScript startup checks no longer appear as false runtime-unavailability warnings.
- The VS Code extension now requires Stable 1.91, where chat participants became available,
  and release checks activate the installed VSIX against its bundled ACP binary.

- Background diagnostics now appear in the TUI chat feed without overwriting unsent input.
  Headless and ACP diagnostics continue to use stderr.
- Expected ACP permission responses no longer emit false unhandled-dispatch warnings.

- Fully typed slash-command arguments such as `/model org/model`, `/prompt default`, and
  `/models refresh` now submit on the first Enter. Partial arguments still complete the
  highlighted choice, and Tab keeps its existing completion behavior.

- The manual Windows LPAC image-loading feasibility test now builds its child environment with the
  same helper as the production worker launcher, adding the AppContainer profile's `LOCALAPPDATA`,
  `TEMP` and `TMP`; without them `CreateProcessW` failed on the hosted runner with os error 203. The
  test stays ignored and out of CI until a manual Windows run confirms the fix.
- "Always allow" for `grep` and `find_files` now grants the approved search root and its literal
  subtree instead of a `first-word*` prefix glob, so approving `/a/other` no longer covers
  `/a/other-secrets` and a root containing a space is no longer cut at the space.
- The subprocess trust spec now states that unsandboxed Bash and explicit `!` shells clear the
  ambient environment and restore only the non-credential allow-list for every disabled-sandbox
  reason, matching the implementation.
- A workspace-relative `read`, `edit` or `write` through a symbolic link (for example
  `CLAUDE.md -> ../AGENTS.md` or `packages/x -> ../shared/x`) now names the link and suggests the
  absolute target path instead of reporting a raw "Too many levels of symbolic links".
- `todo_write` rejects lists over 50 items or items over 500 characters, and the todo block
  re-injected into every compaction summary is bounded to 32 KiB, so large todo content can no
  longer pin the context and force repeated compaction.
- A support utility such as lazygit now writes its terminal audit record before its process group
  leaves the active set, the same cleanup-then-audit-then-accounting order as the explicit shell,
  so a finished lifecycle always has its record. The caller-drop test no longer loses that record
  under a loaded parallel test runner.
- Hook, command and support-command cleanup no longer signals a process group after its leader has
  been reaped unless the group still has a live member, so a recycled pgid belonging to an unrelated
  process can no longer be sent SIGTERM/SIGKILL; lingering descendants are still terminated.
- A headless (`-p`, `--loop`, `--goal`) run no longer swallows a second Ctrl-C/SIGTERM while its
  cleanup stalls: the second signal, or 10 s after the first, saves what the turn returned and exits
  with status 130 without waiting for the stalled work.
- Sessions, config and other saved state are now `fsync`ed (file before the rename, directory after
  it), so a crash or power loss can no longer leave the session `--continue` would pick undecodable.
- A JS step that called `result(...)` and then kept issuing effects (for example a loop of more
  than 256 caught `scratch_get` calls) no longer fails with "JavaScript worker violated its
  protocol": effects after an accepted result are denied inside the worker without reaching the
  parent or its audit log, and the accepted value is returned. A `result(...)` step also keeps the
  warm JS worker instead of forcing a cold relaunch on the next call.
- Binary distributions now carry the license notices of their bundled Rust crates: every release
  archive ships a generated `THIRD_PARTY_LICENSES` naming each package of its target's locked
  dependency resolution with its license and verbatim license texts, the installer, Homebrew, AUR,
  Conda, MSI and VSIX install it, and `NOTICE` now credits QuickJS and rquickjs with their MIT texts.
  Releases before 1.9.5 predate the inventory: `install.sh` and the package recipes still install
  them, and the installer warns that the inventory is absent.
- CI: every job now has a timeout (no job can hold a runner for GitHub's 6-hour default), the
  dependency-policy job's condition is parenthesised so it no longer runs on documentation-only
  changes by operator precedence, the weekly scheduled run also re-runs the parallel test smoke and
  the Phase 6 containment gates for runner-image drift, the `--all-features` build (including
  `skills-embed`) is linted with `-D warnings`. (The Windows LPAC image-loading feasibility test
  stays ignored: it fails on the hosted runner and is tracked as mini-agent-6kdk2.) The macOS worker
  code-identity check now
  names the CDHash of every slice of a universal binary, so its real-signature tests run again
  instead of being ignored. Dead code hidden behind `#[allow(dead_code)]` (the pre-goal validation
  registry, the unused startup path field, test-only path helpers) was removed or compiled only
  where it is used, and `/loop` start/stop/usage gained slash-command tests.
- `read`, `write`, `edit`, `list_dir`, `grep` and `find_files` now treat a `$HOME/...` path like
  `~/...`: it resolves to the home directory through the ambient permission check instead of being
  created as a literal `./$HOME/...` tree inside the workspace while the result named the home path.
  Reported paths are the paths actually touched on disk.
- A failed Linux bubblewrap preflight now says why. A missing `bwrap`, and the AppArmor
  `setting up uid map: Permission denied` refusal on Ubuntu 23.10+/24.04, each produce a
  diagnostic that names the cause and the fix, both in sandbox startup and launch errors and in
  the JS runtime's "unavailable" reason. Previously the sandbox or `js` tool was reported
  unavailable with no explanation.
- Two processes can no longer silently lose each other's turns by resuming the same session: the
  owning process holds an advisory lock on `sessions/<id>.lock`, `--continue`/`--session`/`/sessions`
  on a session another running process owns continue in a forked copy with a notice, and a save of a
  session owned elsewhere is refused instead of overwriting it.
- Context compaction is now charged: the usage of every rolling summarizer request (up to 16
  full-context requests) is added to the session's token and cost totals, the headless JSON `usage`
  and `cost`, and a running goal's token count and `max_tokens` bound (mini-agent-i6q98).
- A JavaScript `spawn()` whose output is mostly control bytes (for example NUL) no longer turns an
  already-executed command into "JavaScript worker violated its protocol": each stream is truncated
  by its JSON-escaped size and flagged `*_truncated`, and any effect result too large to send is
  reported as `too_large` (read-only) or an unknown outcome (mutating) instead.
- CI now runs the `harness-regression` job (the bounded deterministic harness evaluation and the only
  Gym entrypoint smoke) on pushes as well as pull requests, and `ci-success` fails if it is skipped
  while code changed; it had been pull-request-only and so never ran for work landing on `main`.
- A JS call that passes an out-of-scope path, origin, method or program into an active learned skill
  no longer quarantines it immediately. The effect is still denied and audited, but the call is now
  recorded as `threw` (`scope_miss`) telemetry behind the behavioural threshold; only an operation
  outside the skill's declared capabilities is a capability-policy fault that quarantines at once.
- macOS CI now fails when the real Seatbelt tests for the general command sandbox and JS `spawn`
  skip because Seatbelt is unusable: they run with `MINI_AGENT_REQUIRE_REAL_SANDBOX=1`, which turns
  the skip into a failure, instead of silently passing.
- The MCP OAuth callback listener no longer drops a legitimate browser redirect on macOS. The accepted
  socket inherited the listener's non-blocking flag, so a redirect whose bytes had not yet arrived was
  answered with 400 and the login waited out its full timeout. The listener now blocks with a bounded
  read timeout and reassembles a split request line.
- The GPL Corresponding Source archive now includes every npm package tarball pinned by the VS Code
  extension's `package-lock.json` (whose runtime dependencies are bundled into the VSIX's
  `dist/extension.js`), verified against the lockfile integrity hashes, with offline rebuild steps
  in `SOURCE.md`; the archive is now written reproducibly (sorted entries, fixed timestamps).
- `cargo test` no longer fails intermittently on macOS in the ACP Bash cancellation test under the
  parallel runner: its readiness wait is split into bounded stages (tool announced, shell pid, child
  pid) that each report which one stalled, and CI now runs the unserialised default suite on macOS
  as well as Linux.
- The goal round-clock test that proves time waiting on a permission prompt does not count against a
  goal's time budget no longer flakes on loaded macOS CI runners: it now injects the instants instead
  of bounding real sleeps from above.
- On macOS, a failed JavaScript containment preflight (for example when mini-agent runs inside
  another sandbox) no longer prints CI tokens such as `MACOS_CONTAINMENT_MATRIX_FAILED=launch` on
  stderr during `--print-config`, `-p` or TUI startup; the worker's unavailable reason now names the
  failed stage in a sentence. Set `MINI_AGENT_CONTAINMENT_EVIDENCE=1` to get the tokens back.
- The README and Get Started source installs now use `cargo install --path . --locked` (the
  `--debug` build moved to CONTRIBUTING.md), and the learned-skills Git install is pinned with
  `--locked --tag vX.Y.Z`. The weekly model-catalog refresh runs with job-scoped permissions and no
  persisted checkout credentials, and dispatches CI for its pull request. Dependabot now also watches
  the VS Code extension's npm dependencies.

### Changed

- Refresh the embedded model catalog with current provider models and context limits;
  remove retired chat aliases and unavailable OpenRouter models.
- CI assembles the GPL Corresponding Source archive in its own code-gated job, so documentation-only
  pushes no longer spend minutes vendoring ~500 npm tarballs, and caches those tarballs by the
  `package-lock.json` hash. `package-corresponding-source.sh --npm-vendor-cache <dir>` reuses a cached
  tarball only when it matches the lockfile integrity, producing a byte-identical archive; release
  builds do not use the cache.
- The terminal UI is faster to type into, stream into and start. Each frame is written once,
  inside a synchronized-output update, and only changed chat rows are repainted (moved content is
  scrolled). Streamed text repaints at most every 40 ms. Queued keys, wheel and drag events are
  applied together before one paint. An open picker repaints only its own band. A resumed long
  session paints its tail first and shows ` ↑ earlier ` until the full layout is ready.
- The first frame no longer waits for `SessionStart` hooks, `/` skill discovery or the opt-in
  update check. The OSC 11 background query is skipped when `COLORFGBG` is valid and otherwise
  overlaps the rest of startup. Turn-end session saves are written off the UI task, and a failed
  write is reported on the next save.
  Exit retires its owners concurrently, closes MCP servers concurrently and bounds the background
  task close at 5 s.
- `!` commands show their output live while they run, and foreground model `shell` calls show a
  throttled preview of their last output lines under the tool call. The preview is display-only
  and is not saved.
- The statusline `git_status`/`git_changes` refresh adapts to activity: right after tool results,
  turn end and commands, otherwise every 10 s. It skips Git when the repository metadata is
  unchanged and still runs a full status at least every 30 s.
- A foreground `task` call has its own subagent concurrency lane, separate from background task
  batches. Time spent waiting for a lane is not charged to `task_timeout_secs` (up to one further
  timeout), and partial
  headers report waiting children as `queued=N`. `job_status` `poll`, `wait` and `list` no longer
  block parallel read-only tools.
- Startup spend reconciliation reads a private `<state_dir>/usage.checkpoint` and scans only the
  ledger rows appended since the last startup. MCP prompt and resource discovery no longer delays
  a server's connection, and each connection caches its `tools/list` result. The `/sessions`
  picker loads in the background.
- Development builds compile dependencies at opt-level 1. Release builds use opt-level 3
  (previously `z`), with thin LTO and one codegen unit.

## [1.9.4] - 2026-09-29

Versions 1.9.0 to 1.9.2 were not published from this repository. The `v1.9.3` tag was created but
its release build was cancelled after CI found a Linux/Windows build break, so nothing was published
as 1.9.3; all of its changes ship in 1.9.4.

### Security

- Workspace hook scripts and executables are now bound to their content: a hook file the agent
  rewrites is blocked (not run) until it is re-approved on the next start, and file tools refuse to
  edit pinned hook files. Bare hook commands resolve only through absolute `PATH` entries.
- Permission rules are stricter and deterministic: `external_directory` rules no longer depend on
  hash-map order, relative allow rules such as `**/*.rs` no longer grant writes outside the
  workspace, deny rules also match case variants on macOS and Windows, and "always allow" grants
  match exactly. `"*": ask` now applies to unmatched in-workspace edits in standard mode, and
  `--yolo` asks before recognisably destructive shell commands (denied in headless runs).
- Sandboxed commands on macOS can no longer read stored API keys or OAuth tokens when the mini-agent
  home or config directory is reached through a symlink or `/tmp`/`/var`. The `zerobox` backend no
  longer passes provider API keys to model commands. The JS worker's macOS profile no longer allows
  opening arbitrary named FIFOs.
- Model and tool output can no longer inject terminal escape sequences: output, status-line values
  and picker entries are sanitised, and pasted text is normalised.
- ACP refuses non-loopback TCP binds unless `MINI_AGENT_ACP_ALLOW_INSECURE_REMOTE=1` is set. The
  advisor keeps `store=false`, zero-retention routing and other provider settings. MCP stdio output
  lines are capped at 16 MiB and an oversized line stops the server.
- Oversized `AGENTS.md`/`CLAUDE.md` files are truncated to the context budget instead of being loaded
  whole, and the completion judge only accepts an exact `met`, `not_yet` or `impossible` verdict.

### Fixed

- Global and managed hooks keep workspace-file digests across sessions (a changed file asks, or
  fails closed when headless), and `$ZEROSTACK_PROJECT_DIR` paths are content-bound. Each ACP turn
  runs hooks against its own workspace, so concurrent sessions in different repositories work with
  hooks. An `external_directory` allow is no longer overridden by `"*": ask` for external reads.
- ACP goal rounds count Gemini thinking tokens, and ACP no longer repeats its active recap in the
  memory block. Completion-judge calls are charged at the judge model's own prices (unpriced judge
  tokens are flagged), `/goal pause` stops a running check and judge, and a running `/loop` follows
  `/worktree` to the new workspace's `LOOP_PLAN.md`.
- The permission prompt keeps the status line, replayed sessions show each tool result under its
  call, a space after a full command such as `/model` opens its picker, and argument pickers follow
  monochrome mode.
- Terminal: exiting (including repeated Ctrl+C, `kill`, SIGHUP or closing the terminal) restores the
  terminal cleanly, shows the cursor and saves the session; no stray escape sequences are printed.
  Long streamed paragraphs repaint live.
- Permission prompts wrap long paths, summarise multi-line scripts, and the transcript can be
  scrolled while a prompt is waiting. Long scripts appear as one summarised line in the transcript.
- Input: long lines soft-wrap; Alt/Ctrl+arrows move by word and Alt+Backspace deletes a word;
  Ctrl+H is always backspace (lazygit moved to Ctrl+O); idle Ctrl+C clears a draft before quitting;
  whitespace-only input is never sent. Pickers no longer crash or desync when the caret moves, `@`
  completion edits the right mention, and backing out of an argument picker restores command
  completion.
- Slash commands: `/add` accepts several and quoted paths, `/reasoning on|off` is explicit, `/toggle`
  validates its argument, `/rename` respects `--no-session`, failed provider or prompt-model switches
  leave the session consistent, and an unreachable gateway no longer freezes every command.
- Goals and loops: a `goal_report` followed by no closing text completes the round; Ctrl-C stops a
  pending completion judge; `/goal pause` during verification is no longer overwritten; the judge
  sees which checks passed; judge tokens count toward the goal budget; `--no-session` writes no goal
  records; headless runs never stop on the ARCHITECTURE.md offer and `--loop-max 0` exits at once;
  `/loop` reads `LOOP_PLAN.md` from the workspace (capped at 32 KiB); JSONL export/import keeps the
  goal and session totals.
- Headless: `--output json` prints one clean JSON line whose `result` is the final answer; piping into
  `head` no longer panics or loses the session; SessionEnd hooks run on every exit.
- Providers and sessions: `--provider X` uses X's default model, `OPENROUTER_MODEL` only applies to
  OpenRouter, Gemini thinking tokens are billed, resumed sessions respect pinned or quick-model
  context windows, `--session NAME` prefers an exact name, compaction and memory no longer send the
  same summary twice, and custom MCP servers named like a built-in survive config saves.
- ACP: the `task` tool works; `--quick-model`, `--api-key` and `[retry]` are honoured; internal
  failures return JSON-RPC errors and failed tools are reported as failed; editor-supplied stdio MCP
  servers are connected; `_meta.goal` is not applied to a rejected prompt; with hooks configured,
  concurrent prompts in different workspaces are refused rather than sharing one hook root.
- MCP and LSP: denying OAuth ends the wait immediately; binary results appear as placeholders; LSP
  evicts old documents with `didClose` instead of silently stopping, and answers string-id requests
  and `workspace/configuration` correctly. The advisor keeps the newest message when it is oversized.
- Subagents: a report that breaks the output contract gets one repair turn before the host fallback;
  task output accounting no longer cuts the closing fence or misreports partial results; `/agent`
  and the `task` schema state that personas do not change tools or permissions.
- The structured `git` tool's `log` returns correct fields, including root commits. `--worktree`
  creates worktrees next to the repository from subdirectories and refuses to nest them.
- Memory keeps the newest daily-log entries, truncates (rather than drops) a large `MEMORY.md`, and
  locks concurrent writes. Skill imports are crash-safe and clean up leftovers. Ctrl-C quits the
  setup wizard.
- Installer: upgrades replace the binary atomically, private-repo or authentication failures are
  reported as such, PATH entries are matched exactly with a warning for shadowing binaries, and `~`
  is expanded in the install directory.
- Windows: sandboxed hooks are reported unavailable with an accurate message instead of a misleading
  bwrap error, and cancelling or timing out a command no longer stalls the app.
- CI runs the full test matrix when documentation embedded in the binary or tests changes, compiles
  and runs the hooks rows on Windows, runs strict Clippy on every test row, and records named-FIFO
  denial on both macOS worker-gate runners.
- Windows trusted hooks run in a kill-on-close Job, so timeouts and cancellation end their whole
  process tree without the helper's cooperative wait. Starting an agent turn with the `acp` and
  `hooks` features no longer overflows the stack, and several load-sensitive process tests are
  fixed.

### Added

- ACP TCP can be served over TLS (`MINI_AGENT_ACP_TLS_CERT`/`MINI_AGENT_ACP_TLS_KEY`) with a
  certificate-bound handshake; editor-supplied stdio MCP servers run in the sandbox by default
  (`MINI_AGENT_ACP_TRUST_CLIENT_MCP=1` opts out).
- Opt-in `terminal_notify` (OSC 9/777) and `terminal_prompt_marks` (OSC 133), double-click word
  selection, `e` to expand a shortened permission request, and opt-in `session_title_model` for
  generated session titles.
- The installer retries private releases with `GITHUB_TOKEN` or an authenticated `gh`, still
  verifying checksums. Superseded Agent Skill versions are pruned once unused (newest two and
  anything from the last seven days are kept).
- Terminal title shows `mini-agent: working`, `waiting for approval` or `idle` for multiplexers such
  as herdr (`terminal_title = false` disables it).
- Tool results appear directly under their tool call; mouse selection copies exactly the dragged text
  with a transient notice; a `↑ N` marker shows history above the viewport; the status line can
  show the reasoning effort.
- `/model` is the single model selector (quick aliases, then provider models); compatibility aliases
  are hidden from completion. `--resume` and `/sessions` show a title for each session. `/goal status`
  lists the last ten rounds and attempts.

### Changed

- Delivered the 2026-09-05 harness review amendments across brokered JavaScript containment,
  learned-skill identity, admission, retrieval, telemetry, lifecycle operations, and
  publication. The owning specifications now record these as delivered amendments.
- Added background learned-skill work — index rebuild and publication, raw-telemetry retention
  compaction, automatic fault-based quarantine, and the opt-in proposal/admission workers — and
  explicit learned-skill operator commands, top-level `await` support, a completion-verification
  gate, structured history persistence, `skills_search`, and WAL-backed skill storage. There is no
  background decision scheduler: that module is compiled only into the test build.
- Hardened model-command containment, hook and permission scoping, replacement lineage,
  promotion evidence, and task-outcome attribution following the 2026-09-06 review.
- Added the deterministic paired `task.json` learned-library regression harness and operator Skill
  Gym scripts for isolated task mining, seed-library preparation, paired runs, and non-production
  outcome reporting. Added task utility columns to learned-skill statistics.
- Fixed LSP workspace rebinding and bounded diagnostics, ACP cancellation ownership, VS Code
  request cancellation, session/history persistence, and parallel-test shared-state races.
- Made the learned-skill operator surface usable end to end following the 2026-09-07 review: added
  `--promote-learned-skill` (promote an approved replacement canary over an active or quarantined
  predecessor, preserving lineage) and `--retire-learned-skill` (administrative disable that keeps
  the revision and its lineage), added proposal listing and per-proposal admission outcomes, guarded
  `--purge-learned-skill` against non-terminal targets and silent re-rooting, and counted attributed
  negative or severe feedback on an invocation that returned as a behavioural fault. Rollback and
  repair remain library-level contracts with no operator command; the unused decision-scheduler and
  visibility-snapshot modules were moved behind `#[cfg(test)]`.

## [1.8.0] - 2026-09-06

### Added

- Added a native Agent Client Protocol (ACP) extension for VS Code, including workspace-trust
  enforcement, chat participants, configuration commands, and five platform-specific VSIX release
  candidates.
- Added a structured Git tool with bounded, permission-checked `status`, `diff`, `log`, `show`,
  `stage`, `unstage`, and `commit` operations. Mutations never expose raw shell text, remotes, or
  network access.
- Added a dual-purpose Windows x86-64 MSI for per-user and managed installation, including the CLI,
  licensing materials, and the bundled VS Code extension.
- Added brokered QuickJS execution and the opt-in learned-skill library. Fresh contained workers,
  typed parent-owned effects, verification, retrieval, canary promotion, quarantine, repair, and
  rollback keep reusable agent-authored code within explicit capability boundaries.
- Added native JavaScript worker containment for Linux, macOS, and Windows. Production fails closed
  when a platform cannot prove the required boundary.
- Added Rust, Python, and Node/TypeScript lifecycle maintainer subagent personas with a
  caveats-first structure, a ten-step lifecycle investigation method, and contract tests.
- Added canonical provider interaction persistence: completed turns record structured tool calls
  and results with their call IDs so resumed sessions carry auditable, correlated tool transcripts.
- Added bounded `/add` context preloading (at most 20 files, 512 KiB per file, 8 MiB aggregate)
  that reads file content once at add time.
- Added an optional `turn_token_budget` setting that caps cumulative per-turn token usage
  independently of `max_tokens`.
- Added build, rebuild, and resident-memory phase gates to the skill retrieval benchmark.
- Added a CI lint and test row for the opt-in `hooks`, `advisor`, `lsp`, `multimodal`, and `pdf`
  features, which no default or focused row compiled before.

### Changed

- Improved agent, JavaScript, skill-retrieval, session, Git, and terminal hot paths through cached
  immutable metadata, JSON Lines session persistence, incremental Markdown rendering, and reduced
  worker bootstrap overhead.
- Hardened release packaging with full and lite archives, vendored Corresponding Source, software
  bills of materials, checksum manifests, native VSIX candidates, and the Windows installer.
- Expanded continuous integration (CI) to lint every Rust target, test the VS Code extension, audit
  npm dependencies, and exercise isolated Cargo feature combinations.
- MCP servers now connect and discover tools concurrently (at most eight at a time) and report
  handles, tools, and notices in stable server-name order.
- Request preflight now counts the pending user prompt and attached media toward the compaction
  decision, so headless `-p` dispatch and the interactive path compact, or reject an irreducible
  request, before sending it to the provider.
- Compaction defaults now scale with the model's context window (`reserve_tokens` defaults to a
  tenth of the window with a 16384 floor; `keep_recent_tokens` to a twentieth, clamped to
  10k-50k) instead of fixed 128k-era constants.
- Automatic compaction now also runs at safe boundaries between loop iterations and before
  headless provider dispatch of resumed print sessions.
- Specialist subagent guidance now uses verifiable source-discovery procedures and one canonical
  Phase 6 security contract instead of duplicated inventories.
- Release builds pass `--locked`, the release workflow derives every VSIX and SBOM file name from
  the Cargo package version read once in its first job, and `just sync-version` now also covers the
  VS Code manifest and lockfile, `editors/vscode/SOURCE.md`, `packaging/windows/README.md`, and
  `docs/acp-registry.json`.
- `just sync-version` resets package recipe digests to an obvious placeholder when the version
  changes, and `check-package-metadata.py` rejects digests copied from the previous release tag;
  `just post-release` is the only step that records real digests.

### Fixed

- Fixed AArch64 Unix file opens to use target-specific `libc` flags instead of x86 constants, and
  prepared Bubblewrap/user namespaces before Linux release-archive runtime smokes.
- Fixed concurrent VS Code chat and command startup so they share one session creation, and made
  stop, workspace changes, and trust changes invalidate in-flight creation safely.
- Fixed status-bar ownership so each extension session disposes its item exactly once.
- Fixed permission precedence so explicit deny rules override built-in `todo_write` and plan-file
  conveniences.
- Fixed Git mutation advertising by implementing the previously declared `stage`, `unstage`, and
  `commit` operations with literal paths, symlink rejection, serialized index changes, and commit
  messages delivered through standard input.
- Fixed multiple Windows lifecycle, containment, Unicode clipboard, installer, and workspace
  authority edge cases.
- Fixed compaction so only messages actually included in the bounded summarizer input are deleted;
  a truncated summarizer input no longer discards older, unsummarized history.
- Fixed the compaction `first_kept_index` formula, bounded-serialization fallback for tiny budgets,
  prompt-pressure accounting, and bounded context recovery requests.
- Fixed the cumulative turn budget reusing `max_tokens` as its limit, which aborted multi-tool-call
  turns with a spurious exhaustion error.
- Fixed the JavaScript tool to enforce one 30-second absolute deadline across skill preparation,
  effect services, and supervisor execution instead of independent per-phase timeouts.
- Fixed the `btw` side-question path to bound in-flight concurrency and cancel tasks on teardown.
- Fixed specialist subagent contracts to fail closed, isolated project specialist overrides by
  workspace binding, and hardened specialist prompt contracts.
- Fixed tool result `call_id` extraction so persisted tool calls and results stay paired.
- Fixed the VS Code extension to report `clientInfo.version` from its manifest, and added a
  regression test proving a pathologically deep AJV schema fails closed with a sanitized keyword
  while the realm keeps validating.
- Fixed the skills benchmark's optional RSS assertion, which broke compilation of every
  `--features skills` CI job.
- Fixed the ACP `initialize` response to report the Cargo package version instead of a stale
  literal.
- Fixed the GitHub Pages workflow, which still built the pre-flattening `docs/` layout, so it
  publishes `docs/agent` again.
- Fixed `docs/vscode-acp-setup.md` and `docs/acp-registry.json`: the TCP config key is `type`,
  the native extension exposes six commands and two settings over stdio only, TCP authentication
  is `[acp_servers.<name>].api_key`, and tool names are `read`, `write`, `edit`, and `list_dir`.

#### 2026-09-03 final review

- Fixed macOS Seatbelt profiles denying workspace writes when a workspace binding is active.
- Fixed compaction deleting unsummarized messages and re-firing after a completed pass.
- Fixed the edit tool corrupting files when a whitespace-normalized match was applied.
- Fixed duplicate tool-call persistence in the TUI.
- Fixed untrusted project prompts escalating the permission mode.
- Fixed permission precedence to be deterministic across rule sources.
- Fixed relative deny patterns not matching absolute paths.
- Fixed a multi-line bash command bypassing deny rules.
- Fixed planwrite mode.
- Fixed the `--setup` wizard discarding edits.
- Fixed custom-provider API key fallback.
- Fixed the verbose log filter.
- Fixed headless persistence order.
- Fixed session-id panics.
- Fixed hashedit range validation.
- Fixed edits of non-UTF-8 files to fail closed.
- Fixed the sandboxed git identity.
- Fixed bash output caps.
- Fixed MCP timeouts and tool-name collisions.
- Fixed JavaScript console output not being surfaced.
- Fixed TUI stdin contention in `/undo`, `/init`, `/tutor`, and the memory editor.
- Fixed non-ASCII line editing.
- Fixed mid-stream output handling.
- Fixed `/memory` write reachability.
- Fixed a scroll underflow.
- Fixed VS Code permission detail and stderr surfacing.

### Security

- Updated the VS Code extension's Vitest, Vite, and esbuild development toolchain to patched
  versions; the CI high-severity npm audit now completes with zero known vulnerabilities.
- Vendored AJV 8.12.0 now has a byte-for-byte SHA-256 integrity test tied to its reviewed upstream
  artifact, and its MIT notice now ships in `NOTICE` (binary archives, MSI) and the VSIX
  third-party inventory.
- Compaction now isolates untrusted transcript data from summarizer instructions with XML-element
  encapsulation and a system-prompt contract, so injected role labels, delimiters, or prompt
  placeholders cannot escape the data section.
- Bumped `h2` to 0.4.18 to resolve RUSTSEC-2026-0258 (unbounded empty DATA frames denial of
  service).
- Replaced the yanked `chacha20` 0.10.1 with 0.10.2 in `Cargo.lock`, restoring the cargo-audit
  yanked-crate gate.
- The temporary `RUSTSEC-2026-0187` exception for `lopdf` 0.41.0 is renewed through November 23,
  2026. `rig-core` 0.42 splits and removes runtime APIs used throughout mini-agent, so the migration
  remains tracked separately; untrusted PDF ingestion must remain disabled until it lands.

### Known Limitations

- The Phase 6 worker baseline remains explicitly `pending_external_runs` with no platform evidence.
  Version 1.8.0 therefore makes no cross-platform worker-performance claim. Maintainers must collect
  and aggregate the Linux, macOS, and Windows CI artifacts before publishing measured results.
- Marketplace and Open VSX publication of the native extension remains a separate manual step.

Thanks to sebahrens and platon2001 for the release work.

[Unreleased]: https://github.com/sebahrens/mini-agent/compare/v1.13.1...HEAD
[1.13.1]: https://github.com/sebahrens/mini-agent/compare/v1.13.0...v1.13.1
[1.13.0]: https://github.com/sebahrens/mini-agent/compare/v1.12.6...v1.13.0
[1.12.6]: https://github.com/sebahrens/mini-agent/compare/v1.12.5...v1.12.6
[1.12.5]: https://github.com/sebahrens/mini-agent/compare/v1.12.4...v1.12.5
[1.12.4]: https://github.com/sebahrens/mini-agent/compare/v1.12.3...v1.12.4
[1.12.3]: https://github.com/sebahrens/mini-agent/compare/v1.12.2...v1.12.3
[1.12.2]: https://github.com/sebahrens/mini-agent/compare/v1.10.4...v1.12.2
[1.12.1]: https://github.com/sebahrens/mini-agent/compare/v1.10.4...v1.12.1
[1.10.4]: https://github.com/sebahrens/mini-agent/compare/v1.9.4...v1.10.4
[1.9.4]: https://github.com/sebahrens/mini-agent/compare/v1.8.0...v1.9.4
[1.8.0]: https://github.com/sebahrens/mini-agent/compare/v1.7.2...v1.8.0
