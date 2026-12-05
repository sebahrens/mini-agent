# Subprocess Trust Classes and Launch Contracts

- **Document role**: normative cross-cutting specification
- **Specification version**: 1.2.3
- **Delivery status**: contract delivered; hardening gaps remain tracked separately
- **Owner**: mini-agent maintainers
- **Last reconciled**: 2026-09-30

The corpus authority and conflict rules are defined in [`00-index.md`](00-index.md). This document
controls how mini-agent selects a subprocess boundary and records the authority crossing that
boundary. [`phase-2-sandbox.md`](phase-2-sandbox.md) continues to control the concrete `bwrap` and
Seatbelt capability matrices for model-generated actions.

## Guarded Git runtime inventory

The startup-only original Git `--exec-path` constructor is `TC-INTERNAL-GIT`:
it runs one fixed read-only query with a cleared allowlisted environment,
revalidates executable identity before and after the bounded owned child, and
cannot dispatch model-selected arguments. Model operations still use the
publisher-approved runtime. The environment-size validator only borrows a
Command and inspects captured environment data (`NON-PROCESS`); its parser
roundtrip fixture's unexecuted Command constructor is `TEST-ONLY`.

Frozen-global, native sandbox and Windows service regression assertions inspect
already-returned stdout, stderr and status data. Their exact source expressions,
full structural macro digests and occurrence counts are `NON-PROCESS` in the
checked catalogues. No scanner, launch assertion or negative control changes.

## Instruction-skill regression inventory

ACP command announcements construct protocol `AvailableCommand` descriptions;
saved-session replay uses typed `ToolCallStatus` builders. Bedrock credential
HTTP uses an HTTP response builder and response-status getter. Their exact status
sites are `NON-PROCESS` in both checked catalogues. The ACP cancellation fixture's
TodoItem status field is also data, with its complete `tokio::select!` token tree
pinned by digest and occurrence. These classifications add no process authority;
the scanner and process-creation negative controls are unchanged.

The actual instruction list/pin App regression creates one owned1MiB Rust thread
and joins it before fixture cleanup. Its exact `std::thread::Builder` spawn is
non-process data in the checked inventory. The shared instruction compositor moves
inert `String` formatting macros from learned `turn.rs` to `extras/skills/selection.rs`;
these exact output identifiers are non-process sites. No process dispatcher or
scanner exemption is added, and existing process negative controls stay unchanged.
Both lexical and Windows creation-boundary inventories retain the exact four
formatting macro digests/counts under their new `selection.rs` owner.

## Windows journal-publication regression inventory

The source-gated publication matrix launches the current libtest image through
`spawn_guarded`, then kills and exactly reaps its owned child at six publication phases.
Its exact `Command::new` constructor and eighth normalized `.spawn()` occurrence in
`src/sandbox/windows.rs` are `TEST-ONLY`; they introduce no production dispatch route.
The test-only phase selector cannot authorize a profile, ACL grant, or worker in a
production binary. Existing native installed-probe launches retain their original trust classes.

## Cost-accounting regression inventory

The concurrent private-ledger receipt regression in `src/spend/ledger.rs` uses
`std::thread::scope` and its exact `scope.spawn(move || ...)` site. Those owned
Rust threads join before fixture teardown and are classified as non-process
operations in both checked catalogues. Cost admission and ledger validation add
no production subprocess launch. Live-price assertions now inspect optional
pricing pairs; their removed scalar `output_token_cost` assertion sites are
removed from the non-process macro inventory.

The actual App compaction budget matrix also runs on an owned 1 MiB Rust
thread and joins it before fixture teardown. Its exact `.spawn(|| ...)` site
is classified as a non-process operation in both checked catalogues.

## Clarification transport inventory

The clarification App regression creates and joins one additional owned 1 MiB
Rust thread; its exact `.spawn(|| ...)` site is a non-process operation. ACP's
clarification completion notification sets `ToolCallStatus::Completed` on an
RPC data builder. The permission and pressure regression macros inspect
`ToolResult.output` event data. The checked inventories bind these exact sites
and full macro tokens; clarification adds no subprocess launch or worker
capability. Existing process negative controls remain unchanged.

## App thread regression inventory

The fixed 1 MiB App picker and ordinary-event regressions create owned Rust
threads and join them before fixture teardown. Their exact `.spawn(|| ...)` and
`.spawn(move || ...)` sites are classified as non-process operations in the
checked inventory and Windows creation-boundary catalogue; all process
negative controls remain unchanged.

## Native MCP discovery fixture inventory

The native Anthropic extension to the owned MCP HTTP fixture retains the same
joined Tokio actor and HTTP-status data tuple. Its exact non-process status
expression and structural macro digest are refreshed in the checked inventory.
No process launch, broad exemption or scanner change is introduced; all existing
negative controls remain required.

## App integration inventory

The fixed 1 MiB App picker, ordinary-event and combined context/Git confirmation
regressions create owned Rust threads and join them before fixture teardown. Their
exact `.spawn` sites are classified as non-process operations; process inventory
and Windows creation-boundary negative controls remain unchanged. `/context`
uses registered metadata without launching a process. Native Git/PR actors keep
the existing Git runner and ShellTool trust classes rather than adding a new
process boundary.

## 2026-09-06 inventory reconciliation

The `TC-MODEL-ACTION` row includes the delivered general-profile hardening: captured commands use
null stdin, Unix creates a fresh session, Linux `bwrap` closes the workspace-authority descriptor
inside the namespace before model exec, and only `cache_dir/sandbox-runtime` is mounted as cache.
The macOS profile denies the resolved mini-agent configuration and credential directories and
limits temporary writes to the private dedicated sandbox cache instead of shared `/private/tmp`.
Every general bubblewrap launch requires descriptor-bind support; unsupported backends refuse
launch rather than omit the Git metadata protections. Backend
readiness is a bounded real probe. Sandboxed hook executables, including an `if` condition's fixed
shell, are resolved before the same readiness check. These rules apply whether the launch began in
the shell tool, a brokered JS `spawn`, or a hook; none grants worker-containment authority.

## 2026-09-29 controlling-terminal reconciliation

Sandboxed hooks (`TC-PROJECT-AUTOMATION`) and every workspace service launched through
`Sandbox::wrap_workspace_service` (MCP stdio, LSP, and the contained structured Git runner) now
start in a fresh Unix session, as `TC-MODEL-ACTION` commands already did: the shared
`configure_new_session_child_lifetime` pre-exec step calls `setsid`, and their bubblewrap argv
requests `--new-session`. Previously they only formed a new process group inside mini-agent's
session, so a child could open `/dev/tty` (which bubblewrap `--dev` creates) and inject keystrokes
with `TIOCSTI` (bubblewrap CVE-2017-5226 class) or write escape sequences to the user's terminal.
`setsid` keeps `pid == pgid`, so process-group cleanup is unchanged. Trusted hooks and trusted
MCP/LSP servers also start detached. Only children that intentionally share the terminal keep
`configure_child_lifetime` (new process group, same session): interactive and probe support
utilities (`TC-SUPPORT-UTILITY`), the Unix clipboard helpers, the trusted internal Git constructor
(`TC-INTERNAL-GIT`), and the Windows AppContainer helper, where Unix sessions do not exist.
The ignored `bwrap_hook_has_no_controlling_terminal` test runs under `script(1)` in the
`linux-sandbox-policy` CI job and requires the hook's `/dev/tty` open to fail with `ENXIO`;
`seatbelt_hook_has_no_controlling_terminal` is the macOS equivalent.

## 2026-09-29 workspace Git metadata reconciliation

Every workspace profile (`TC-MODEL-ACTION` commands and brokered JS `spawn`, sandboxed
`TC-PROJECT-AUTOMATION` hooks, and workspace services) keeps the workspace's Git `config`, `hooks`,
`info`, `modules`, `config.worktree`, `commondir`, and a linked worktree's gitfile read-only, and
pins `.git` against renaming, and Linux/macOS refuse existing symlink/hardlink metadata aliases
that path rules cannot safely protect, including descendants of protected directories under a
bounded descriptor walk, so a prompt-injected command cannot plant `core.fsmonitor`, hooks, or filter
drivers that later run outside the sandbox. `git add` and `git commit` still work inside the
sandbox. Under bubblewrap an entry absent at launch can still be created (a named remaining
gap). The concrete bubblewrap (`--ro-bind-fd`, bubblewrap 0.8.0+) and Seatbelt
(`deny file-write*`) rules are normative in
[`phase-2-sandbox.md`](phase-2-sandbox.md#workspace-git-metadata-stays-read-only). The ignored
`bwrap_workspace_git_metadata_is_read_only` test runs in the `linux-sandbox-policy` CI job;
`seatbelt_workspace_git_metadata_is_read_only` is the macOS equivalent.

## Core invariant

A subprocess profile is selected from **who authored the executable/arguments** and **what
authority the child needs**. The mere fact that code uses `Command`, `.spawn()`, `.output()`, or
`.status()` never determines the profile.

Every production launch must name exactly one trust class below before it can merge. Unknown or
ambiguous authorship, an unclassified launch site, invalid argv for the selected grammar, and an
unavailable requested containment backend all deny launch. A caller must not silently retry under
a more privileged profile.

## Explicit shell prefix permission scope

`src/permission/shell_prefix.rs` implements the opt-in `permission-allow-prefix`
scope, also available through invocation-only `--allow-prefix` seeds from
`src/permission/cli_rules.rs`. CLI overlays compile after base policy, preserve
built-in defaults, never become persisted session grants, and do not change mode
or external-directory deny baselines. Exact `--allow shell:SCRIPT` seeds remain
complete-script grants. The prefix matcher validates the entire script as a restricted ASCII argv form before
matching a complete word prefix. Quoting, expansion, globbing, shell operators,
redirection, comments, control characters, leading assignments and reserved control words
cannot enter this scope. The original complete script remains the permission/audit
identity and is passed unchanged to the configured shell. Denies run first; prefix
allows participate only in configured-rule modes and normal specificity resolution.
Exact configured allows and session AllowAlways grants retain their original scope.
See [the configuration syntax](../agent/CONFIG.md#rule-precedence) for restrictions;
this permission scope does not replace the model-action process boundary.

## Required launch contract

The owner of a launch site must make all of these fields reviewable, even when the value is
"ambient", "not required", or "unsupported":

1. stable trust-class identifier and launch-site owner;
2. authoring principal for executable, arguments, and any interpreted script;
3. argv grammar, including which fields are opaque shell text and which are direct arguments;
4. working directory and how it is resolved;
5. environment construction and credential inheritance;
6. required filesystem and network authority;
7. sandbox/containment state and requested-backend behavior;
8. permission decision and a collision-free, durable audit identity;
9. wall-clock, stdout, stderr, and combined-output limits;
10. caller cancellation, direct-child reaping, and descendant/tree cleanup; and
11. supported platform behavior, including explicit gaps.

User-controlled values must remain data in a direct argv grammar. A profile that permits an opaque
shell program must say so explicitly; quoting a value does not convert that grammar to direct
exec. Configuration trust and command execution permission are separate decisions. The model-action
shell is resolved once from the canonical workspace and the invocation's captured `PATH`. Only
Bash/sh (`-c`) and, on Windows, PowerShell/pwsh (`-Command`) are supported. The canonical executable
identity is held and revalidated at launch; missing, replaced, or unsupported shells are not
registered or described to the model and never fall back to an unchecked name.

Seatbelt workspace services pass delegated environment assignments through
`/usr/bin/env -i --` before the resolved executable and argv. The option separator is mandatory:
an environment name beginning with `-S` remains data and cannot substitute another executable.

## Trust classes and normative contracts

"Current gap" text is an audit result, not permission to preserve the gap. Follow-up hardening may
narrow a class without changing its identity, but broadening authority requires this specification
to change first.

| ID and current launch sites | Owner / principal and argv grammar | CWD | Environment / credentials | Filesystem / network | Containment and requested backend | Permission / audit | Resources, cancellation, and cleanup | Platform status |
|---|---|---|---|---|---|---|---|---|
| `TC-MODEL-ACTION` — `BashTool::call`; brokered JS `SpawnEffectService`; shared constructors in `Sandbox::wrap_command`; terminal launch in `Sandbox::run_built_output_command` | Model authors the Bash script or JS `cmd`/`args`. Bash uses the configured shell with opaque command text. Unix JS uses fixed `exec "$0" "$@"`; Windows JS sends structural program/argv through the inherited helper-request handle. | Canonical current process workspace at launch; every supported wrapper sets it explicitly. | Requested `bwrap`, Seatbelt, and AppContainer launch clear ambient credentials and restore only their documented narrow allow-lists. `zerobox` launch likewise clears the ambient environment and restores only the non-credential allow-list; its filesystem/network policy remains backend-defined. Every `Disabled` reason (an explicit unsandboxed `--no-sandbox` choice or an implicitly unavailable default) clears the ambient environment, then restores only the non-credential allow-list; no unsandboxed launch inherits ambient credentials. | Linux/macOS deny IP network and enforce their Phase 2 filesystem policies, including read-only workspace Git metadata: `.git/config`, `hooks`, `info`, `modules`, `config.worktree`, `commondir`, and a linked worktree's gitfile cannot be rewritten and `.git` cannot be renamed, while index/object/ref/log writes (`git add`, `git commit`) still work (bubblewrap `--ro-bind-fd` after the writable workspace bind for entries present at launch, needing bubblewrap 0.8.0+; Seatbelt `deny file-write*` after the workspace grant, also for absent entries). The same rule applies to sandboxed hooks and workspace services. Windows adds package-SID grants for the canonical workspace, application cache, exact selected executable, and bounded configured roots, while regular-AppContainer resources already readable to `ALL APPLICATION PACKAGES` remain visible; AppContainer network capabilities are empty. `zerobox` is backend-defined. | Shared `Sandbox`; never a raw JS launch. Windows uses a fixed-function same-executable helper, unique AppContainer, handle-bound ACLs, locked executable proof, private desktop, and creation-time UI-restricted Job; it remains separate from LPAC. Requested-unavailable never retries unsandboxed. | Mandatory `bash` permission for the complete Bash script or structural JS program/argv identity; denial/cancellation has no effect. JS approval and policy identities preserve argv boundaries. Sandbox capability state is user-visible. | Foreground shell tools default to 120 s, with the trusted `shell_timeout_secs` setting clamped to 1–600 s; a call may only lower that deadline. Brokered JS `spawn` and other callers of `DEFAULT_COMMAND_LIMITS` retain their 30 s maximum. Background shell jobs retain a lowerable 24-hour maximum, eight concurrent jobs, 32 retained records, and 64 KiB head/tail capture per stream. `job_status` wait is independently bounded to 1–60000 ms (default 10000); expiration or dropping the wait does not cancel the job. List copies only bounded command/status metadata from this session, including after transcript compaction. Existing cancellation and shutdown still stop the jobs. Unix kills and drains the owned process group, and after the leader is reaped (including from a dropped lifecycle guard) signals it only while the group is still live; Windows waits for the exact Job to report zero active processes before ACE/profile cleanup and retains recovery state when safe cleanup cannot be proven. Before a cached Windows startup preflight begins, a five-second bounded sweep recovers only exact, private roots preserved by prior interrupted preflights. The new probe then has a thirty-second run deadline, up to five seconds for whole-tree reaping, and a fresh five-second profile/ACL recovery ceiling; it synchronously owns its helper and publishes a durable profile intent before profile creation. Windows `CreateProcessW` itself is not cancellable; if that OS call returns after the run deadline, the still-owned child is rejected and reaped before the probe returns. | Linux and macOS guarantees are exactly those in Phase 2. Windows becomes available only after its native explicit-root/network/Job attestation and cached production preflight succeed. |
| `TC-MODEL-ACTION` — structured `GitTool` operations through `GitRunner` and `Sandbox::wrap_workspace_service` | The model selects one fixed `status`, `diff`, `log`, `show`, `stage`, `unstage`, or `commit` operation. Paths are bounded literal repository-relative operands after `--`; revisions are verified object names; commit text is bounded and supplied through stdin. Raw argv, shells, remotes, and network operations are absent. | The identity-pinned Git executable always receives `-C` with the captured canonical `WorkspaceBinding`; repository-redirection environment variables cannot retarget it. | Ambient credentials and Git redirection/config variables are removed. Only the fixed non-credential Git environment and platform runtime variables needed by the contained launcher are present. Hooks, signing, credential helpers, editors, pagers, external diff/textconv, recursive submodules, file/ext protocols, and `core.attributesFile` are disabled. Workspace-defined filter drivers never execute: `status`, worktree `diff`, `stage`, `unstage`, `commit`, and their before/after snapshots (all of which refresh the index or read working-tree content) first enumerate the configured `filter.<driver>.*` keys; when any exist, a `check-attr filter` probe over every index path refuses the operation with a closed error naming the `filter` attribute and driver if a path is bound to a configured driver, and every Git command of the operation then runs with `-c filter.<driver>.clean= -c filter.<driver>.process= -c filter.<driver>.required=false` for each enumerated driver, so an attribute written after the probe still executes nothing. A driver name that cannot be expressed as such an override fails closed. **Remaining limits:** a driver *defined* in config after the enumeration and bound before the operation's Git command starts (a concurrent writer racing a single tool call) is not neutralised; the system attributes file is host-owned and still read (the runner does not set `GIT_ATTR_NOSYSTEM`); in-tree `.gitattributes` and `$GIT_DIR/info/attributes` stay in effect because `GIT_ATTR_SOURCE`/`attr.tree` (Git ≥ 2.40/2.46) would change EOL and binary semantics yet still not cover `info/attributes`; internal conversions (`text`/`eol`/`ident`/`working-tree-encoding`) do not execute commands and are not refused by read operations. | The selected workspace is readable and writable only under the configured general-process sandbox; network is denied. Stage rejects symlink operands and paths with filter or working-tree-encoding transforms. | Production capture verifies the pinned Git executable is launchable through the selected workspace-service sandbox. Requested-unavailable fails before tool registration and there is no uncontained production fallback. The contained launch starts in a fresh Unix session with no controlling terminal (pre-exec `setsid`; bubblewrap also requests `--new-session`). | Read operations require their exact `git/*` permission. Mutations require exact `git/stage`, `git/unstage`, or `git/commit` permission before taking the process-wide admission lock. Results expose bounded output plus truthful before/after porcelain-v2 snapshots and a closed terminal status; they never claim rollback. | Queries have 10 s bounds; local mutations have 60 s bounds and 512 KiB per-stream/768 KiB combined output limits. Timeout, cancellation, and output overflow kill and reap the child before the post-operation snapshot is captured. Git's index lock remains authoritative, while one process-wide lock serializes mini-agent mutations around their snapshots. | Direct Git argv and stdin are portable. Unix uses process-group ownership; Windows uses the general AppContainer helper and Job cleanup after its runtime preflight. |
| `TC-BROKER-JS-WORKER` — Linux `sandbox::worker::linux` preflight and production launch | mini-agent selects one trusted `bwrap`, the canonical current executable, a fixed internal marker, and no model/user-authored argv. The contained worker accepts only the framed parent protocol; model-requested effects remain data returned to the parent broker. | Private `/tmp` inside an empty bubblewrap root. | `env_clear` plus bubblewrap `--clearenv`; only the fixed internal worker marker is restored. No ambient credential, configuration, workspace, home, or `PATH` variable crosses the boundary. | Exact worker image and exact root-owned, non-group/other-writable regular files already mapped into the system runtime only; shared objects do not require `+x`. Private proc/dev/tmp; no workspace, cache, or config mount; a new network namespace has no host socket reachability. | Dedicated broker-only bubblewrap profile, never `Sandbox::wrap_command`. User/PID/network/IPC/UTS namespaces, all capabilities dropped, close-fds, die-with-parent, and new-session are required. After authenticated `Hello` and before `Ready`, rlimits, non-dumpability, `no_new_privs`, and seccomp are validated. Exact process/network/namespace denials are supplemented on x86_64 by rejecting the complete x32 syscall-number range. Any failure emits no `Ready`, reports unavailable, and never retries uncontained. | Internal worker creation is authorized only by the registered JS runtime. Typed containment availability and protocol outcomes are the audit surface; arbitrary worker exception/source data remains redacted. Parent-brokered effects retain their own permissions. | Five-second preflight; supervisor-owned request deadlines; 256 MiB address space, 35 s CPU, 64 descriptors, zero core, non-dumpability, and 1 MiB file-size ceilings. Runtime evidence requires exact SIGXCPU enforcement and a sacrificial SIGABRT child with `core_dumped() == false` and no artifact, including under a piped host `core_pattern`. The parent owns all three pipes and a process group; a post-Ready protocol fault and the exact controlled sleeper PID/start-time prove kill/reap cleanup. | Linux only. Production is available only after a real runtime preflight succeeds. The ignored `linux_js_worker_containment` test is the Linux+bubblewrap evidence gate; macOS source tests cannot upgrade Linux runtime evidence. |
| `TC-BROKER-JS-WORKER` — `sandbox::worker::macos` | mini-agent selects its current executable, descriptor-publishes one exact byte-proven one-time image, and supplies only fixed guardian/worker markers and protocol argv; no model/user argv is accepted. | The inherited cwd grants no authority under the deny-default worker profile; live sentinels prove workspace and private-store denial. | `env_clear` at both transitions; only fixed internal markers and bounded preflight canary paths cross the guardian boundary. The parent-death canary also receives the six immutable application roots already resolved by its parent, solely to reinstall path state before republishing a worker; it never re-reads inherited path configuration. Ambient credentials, home, and `PATH` are absent. | The worker can read/execute only its exact one-time image plus required system runtime files, use only its inherited anonymous protocol pipes (the profile grants no rule for opening named FIFOs), and query narrow self/system metadata. Workspace, skill-store, credential sentinels and IPv4/IPv6 TCP/UDP connections are denied. | A trusted current-binary guardian owns a dedicated process group and launches the one-time image under a dedicated deny-default Seatbelt profile. Authenticated Ready causes descriptor/inode-verified unlink before request sequence 2. The worker attests fork/exec, network, descriptor, limit, and group controls; any failure reports unavailable and never retries uncontained. Assurance remains `DeprecatedBestEffort`; hostile same-UID peers are outside the scoped boundary. | Internal worker creation only. Status exposes typed backend/assurance/reason and a closed source-free preflight result; parent-brokered effects retain their independent grants, permissions, and audit. | Five-second protocol/lifecycle phase deadlines plus a 30-second finite stale-sweep lock-contention bound; 40 GiB virtual address space (required by the nonresident dyld shared-cache mapping), independent 64 MiB QuickJS allocation cap, 35 s CPU, 64 descriptors, zero core, and 1 MiB file size. Parent heartbeat EOF kills the complete group; shutdown reaps the exact worker and retires its lease/directory; bounded stale recovery proves parent-death cleanup. | macOS 26 and 27 only. Production is available only after the complete live preflight succeeds and reports weaker deprecated assurance. Other or unvalidated majors remain unavailable. |
| `TC-BROKER-JS-WORKER` — `sandbox::worker::windows` production launch and attestation | mini-agent selects the supported current executable, a fixed preflight-helper argument or internal worker marker, and exact anonymous protocol handles. No model/user argv is accepted. | LPAC process with no workspace cwd authority. | The preflight helper receives only `SystemRoot` and non-credential install/temp path variables; the contained worker's Unicode environment block contains only the fixed worker marker and no credentials. | Zero-capability LPAC is a token boundary, not a filesystem namespace: host objects whose ACLs grant the stable package identity access can remain visible. The minimal local attestation does not test ambient workspace/skill-store, credential, loopback-network, actual-child, omitted-handle, or install-root denial. Hosted canaries record those observations only on their reference runner. | Exact `HANDLE_LIST`, compatible mitigations, creation-time Job assignment, active-process limit one, memory/CPU/UI limits, and kill-on-close. A process-wide `OnceLock` reports available only after the same-launcher attestation verifies parent Job/mitigation state, child LPAC/token/handle/console/device state, a closed protocol probe, `6 * 7 == 42`, shutdown, and successful exit. Startup and `--print-config` status preflight create/reuse a persistent AppContainer profile and may add a persistent exact RX ACE to a supported user-owned installed executable; a failed preflight restores the exact prior DACL while holding the shared AppContainer ACL transaction. | Internal worker creation only; parent-brokered effects retain independent grants, permission, and durable audit. CI run 31319107422 records the full canary and supported install matrix for its reference runner; those observations do not grant runtime authority on another host. | The preflight helper enters its own kill-on-close Job at creation. A five-second run deadline plus one-second cleanup ceiling owns and reaps the complete helper/worker tree before caching failure; no thread or late result is detached. Normal worker Job close retains whole-tree termination and reaping. | Windows: available only after local attestation. CI run 31319107422 records the hosted and standard-user observations on its reference runner. LPAC worker containment never authorizes general JS `spawn`; model-authored spawn uses the separately attested regular AppContainer, while learned-skill spawn remains disabled without an immutable-executable snapshot backend. |
| `TC-EXPLICIT-USER-SHELL` — `Startup::dispatch_print`, `App::run_bang_command`, and `Sandbox::run_explicit_shell` | Human authors the opaque text after `!`; the complete suffix, including whitespace, is passed unchanged to the configured shell. This is not model-generated authority and never enters BashTool permission grammar. | Current process workspace is captured immediately before construction and applied explicitly to the child/wrapper. | A selected `bwrap`, Seatbelt, or AppContainer boundary clears ambient credentials according to the general sandbox capability matrix. Every `Disabled` reason (explicit trusted bypass or unavailable-default fallback) clears the ambient environment, then restores only the non-credential allow-list, through the same `Sandbox::wrap_command` constructor as `TC-MODEL-ACTION`. | Authority is exactly the selected general sandbox policy; both unsandboxed states inherit ambient host filesystem and network access. | Uses the configured general `Sandbox`, never the broker-only worker profile. Requested-unavailable starts no child and never retries unsandboxed. | Typing `!` is the authorization event. The shared audit records command identity, class, cwd, boundary, and outcome without environment values or output. | 30 s with bounded capture. Unix owns the process group; Windows AppContainer owns the complete Job and drains it before cleanup. | Uses the configured shell contract. Unix process-group and Windows AppContainer Job teardown follow the same fail-closed lifecycle policy. |
| `TC-LOOP-VALIDATION` — shared `extras::loop::validation` calls from headless and interactive loops | Human authors `--loop-run` opaque shell text. The selected `Sandbox` supplies its configured shell grammar; model output never becomes this command. | Canonical current process workspace selected by the general sandbox wrapper. | Requested bwrap/Seatbelt/AppContainer uses the general minimal environment; explicitly unsandboxed validation inherits the ambient toolchain environment. | Linux/macOS deny network; Windows adds only the explicit AppContainer roots, retains pre-existing `ALL APPLICATION PACKAGES` visibility, and supplies no network capability. | Not the broker-only worker profile. The selected general backend is fail-closed when requested; there is no ambient retry. | CLI configuration authorizes the command and identifies iteration, cwd, containment, and outcome. | Shared finite timeout/output limits and operation-scoped cancellation own the Unix process group or Windows Job without cancelling unrelated commands. | Shell grammar follows the configured platform shell; Windows runs through the AppContainer helper after native preflight succeeds. |
| `TC-GOAL-CHECK` — goal completion checks run through the shared `extras::loop::validation` runner from `extras::goal::checks` | A human authors every check: `--goal-check`, `/goal check <command>`, or a `goal_checks` value in a project configuration that the user has explicitly trusted by content. Model output never becomes a check command, and the `goal_report` tool cannot add, edit, or remove one. | Canonical current process workspace selected by the general sandbox wrapper, identical to `TC-LOOP-VALIDATION`. | Requested bwrap/Seatbelt/AppContainer uses the general minimal environment; explicitly unsandboxed validation inherits the ambient toolchain environment. | Identical to `TC-LOOP-VALIDATION`: Linux/macOS deny network; Windows adds only the explicit AppContainer roots and supplies no network capability. | Not the broker-only worker profile. The selected general backend is fail-closed when requested; a goal whose checks cannot run fails closed and can never reach `Met` through the checks tier. | The configuring human authorizes the command; the audit record identifies the goal, the round, the command, and the outcome. | The shared bounded runner's `verify_*` timeout and output limits with operation-scoped cancellation, reusing `CompletionVerification`'s configured limits. | Shell grammar follows the configured platform shell; Windows runs through the AppContainer helper after native preflight succeeds. |
| `TC-PROJECT-AUTOMATION` — `run_hook_with_policy`, its bounded helper, and `run_shell_condition` | Managed/global hook owner or human-confirmed project binding authors it. Handler `command` + required `args` is direct exec. Relative executable paths resolve from the canonical selected workspace; bare names resolve only through absolute `PATH` entries. Every workspace-resident executable, argument file, and condition-token file is SHA-256 content-bound when hooks load and re-verified before each child creation; a changed, newly appeared, or relinked file denies launch, and file tools refuse writes to bound files. An `if` condition explicitly uses opaque `/bin/sh -c`/PowerShell text. Sandboxed direct execution uses only a fixed, quoted readiness launcher before `exec`; hook argv is never parsed as shell text. | Trust filtering and project-hook approval remain bound to the immutable canonical startup project root. Worktree selection separately supplies an identity-pinned canonical execution root for both conditions and handlers; an ACP turn instead binds its own session root to its agent work scope (inherited by nested scopes) and dispatches with a private lease, while the shared root is disabled whenever turns in several workspaces are active; `$MINI_AGENT_PROJECT_DIR` and the stdin envelope name that same selected workspace. The selection generation and filesystem identity are revalidated before envelope construction and immediately before every child creation, including again after a condition completes. A failed rebind, concurrent completed rebind, missing/replaced directory, filesystem root, or identity mismatch denies launch. The parent process cwd cannot retarget either binding. | Ambient environment is cleared. A non-credential runtime allow-list, immutable `MINI_AGENT_PROJECT_DIR`, and literal handler `env` values are constructed explicitly. Invalid/reserved/case-colliding keys deny launch; diagnostics never contain values. | Default `trust: sandboxed` uses the general workspace profile: Linux bwrap provides minimal runtime reads, workspace/cache writes, and denied IP network; macOS Seatbelt truthfully retains host reads while limiting writes and denying network. `trust: trusted` explicitly consents to ambient filesystem/network without restoring ambient credentials. | Separate trusted automation runner, not `TC-MODEL-ACTION` and not `TC-BROKER-JS-WORKER`. `sandboxed` uses the selected general backend and requested-unavailable/invalid containment denies before child creation; it never retries ambiently. A trusted inner launcher verifies target visibility and signals readiness immediately before `exec`; missing readiness makes wrapper setup/pre-exec failure a policy denial, not an ordinary hook exit. `trusted` is the only named containment bypass. Every arm, including `trusted`, starts the hook in a fresh Unix session (pre-exec `setsid`; bubblewrap also requests `--new-session`), so the hook has no controlling terminal: it cannot read the user's terminal, write escape sequences to it, or inject `TIOCSTI` keystrokes into the TUI, even though bubblewrap `--dev` exposes a `/dev/tty` node. | Managed/global source policy plus hash-bound interactive trust for project executable argv, condition, trust, explicit env, and the content digests of workspace-resident hook files; global/managed hooks persist those digests per project on first use and a later changed digest asks interactively or, declined/headless, denies every launch of that handler; the prompt exposes a value-free digest of the environment binding, and headless unconfirmed project hooks are skipped. Every launch logs event, executable, trust, containment, filesystem, and network status without argv/data/secrets. Policy denial blocks synchronous blockable dispatches; async and observation-only events retain their declared no-decision semantics. | Configured timeout; 1 MiB stdout, 1 MiB stderr, 1.5 MiB combined; output failure, timeout, future cancellation, and normal completion kill the Unix process group and wait for it to drain, on the same terms as `TC-MODEL-ACTION`: signalling a group is not the same as the group being gone, and a hook that returns in between reports settlement while a descendant is still runnable. Once the hook's leader has been reaped (normal completion, a wait that finished before an output failure, or a guard dropped after reaping), the group is signalled only while it still has a live member, so a pgid the kernel recycled after its last member left is never signalled. Async work remains structurally scoped to dispatch cancellation. `once` is consumed only after confirmed in-containment readiness; false conditions, dispatch cancellation, and pre-launch/wrapper failures leave it retryable. On Windows a trusted hook is assigned to its own kill-on-close Job immediately after creation; the same terminal events terminate that Job and wait, bounded by the same drain budget, for it to report no active process, without the AppContainer helper's cooperative-cancellation wait. **Remaining gap:** a descendant created before the post-creation Job assignment is not covered (the child is not created suspended). | Direct exec is portable; condition shell differs by platform. Linux bwrap and macOS Seatbelt claims are runtime-reported. Windows has no verified containment backend, so default sandboxed hooks deny; explicit trusted hooks retain minimal-env/direct-exec behavior and get Job-owned tree termination (falling back to single-process termination if the Job cannot be created or assigned). |
| `TC-MCP-STDIO` — `McpClientHandle::connect` command arm, `stdio_command`, `Sandbox::wrap_workspace_service`, the guarded `CommandWrap` spawn in `spawn_stdio_server`, and the opt-in `headersHelper` launch in `extras::mcp::headers_helper` (same `stdio_command` constructor and guarded `CommandWrap` spawn; closed unless `mcp_headers_helper = true`, cleared environment, 10 s and 64 KiB bounds, owned Unix process group or Windows Job Object with explicit drop termination) | Human-trusted MCP configuration authors program and direct args. Resolution occurs once before spawn and the resolved absolute executable identity is passed without a shell: an absolute `command` is used as written; a bare name is searched only through the absolute entries of the parent's `PATH` (empty and relative entries, which would resolve against the workspace, are ignored and the process cwd is never a search root); a relative `command` with a directory component resolves only from an explicitly configured `cwd` and must stay inside it, and is rejected when `cwd` is omitted. The remote model only chooses exposed MCP tools; it does not author the server launch. ACP `session/new` stdio servers are client-authored (possibly repository-controlled editor settings), so they are accepted only over stdio ACP and always carry the resolved workspace-service sandbox backend, refusing the request when it is unavailable, unless the operator sets `MINI_AGENT_ACP_TRUST_CLIENT_MCP=1`. Sandboxed client servers require enforceable network denial at session creation; trusted opt-in inherits network. At most eight client-supplied servers are admitted per session before prompt connection; configured host servers are unaffected. | Configured `cwd`, resolved relative to the connection workspace; omission captures and explicitly applies that workspace. | Ambient environment is cleared. `env` delegates explicit values; `inherit_env` names individual approved parent values, with explicit values winning. Neither values nor stderr beyond the diagnostic cap are logged. | Workspace-capable. Top-level `network = "inherit" | "deny"` records service authority separately from tool permission. Uncontained `inherit` uses the host network; `deny` requires an enforcing backend and otherwise starts no child. | Omitting `sandbox` is a truthful human-trusted bypass, not an active-boundary claim. A requested backend uses the dedicated direct-exec workspace-service profile and fails closed when missing, unsupported, or unable to enforce requested network denial. It never reuses broker-worker containment. On Unix every stdio server, sandboxed or trusted, starts in a fresh session with no controlling terminal (pre-exec `setsid`; bubblewrap also requests `--new-session`); the session leader is its process-group leader, so tree ownership is unchanged. | Configuration trust authorizes server start; MCP tool calls retain their own permission/audit identity. Built-in remote identities do not turn deserialized command servers into built-ins. Sandbox and network state never grant tool-call permission. Model-facing discovery is capped at 128 tools per server, 4 KiB per description, and 16 KiB per input schema. | 10 s initialize deadline, at most 8 KiB rendered diagnostic stderr, and a 16 MiB cap on one stdout protocol line (an overlong newline-free line fails the read and the server tree is killed). The stdio adapter owns `KillOnDrop` plus a Unix process group or Windows Job Object and explicitly terminates the group after graceful direct-child cleanup because a descendant may close protocol pipes first. Init error/timeout, cancelled connect, reconnect replacement, explicit shutdown, and handle drop cancel, kill, and reap the tree. | Unix process groups and Windows Job Objects are selected at compile time through `process-wrap`. Tests exercise Unix descendants; Windows Job Object parity is provided by the transport wrapper and remains a required platform CI row. |
| `TC-LSP-SERVICE` — `LspClient::spawn`, `lsp_command`, and `sandbox::owned_workspace_service_tree` | Built-in registry or trusted user LSP configuration authors program and direct args. Resolution occurs once before spawn and the resolved absolute executable identity is passed without a shell: an absolute `command` is used as written; a bare name is searched only through the absolute entries of the launcher's `PATH` (empty and relative entries are ignored, so a workspace-planted `rust-analyzer`/`gopls` is never selected, and the process cwd is never a search root); a relative `command` with a directory component has no configuration anchor and is rejected. Model edits trigger lazy startup but do not author argv. | Canonical session workspace root, applied identically as child cwd, sandbox exposure, and initialize `rootUri`. | Ambient environment is cleared. `env` delegates explicit values; `inherit_env` names approved parent values, with explicit values winning. Built-ins delegate PATH, HOME (and Windows profile/app-data), temp dirs, XDG_* dirs, and the non-secret toolchain variables GOPATH, GOROOT, GOCACHE, GOMODCACHE, GOFLAGS, CARGO_HOME, RUSTUP_HOME, RUSTUP_TOOLCHAIN, VIRTUAL_ENV and JAVA_HOME so toolchains find their caches; a configured `inherit_env` replaces that list. Values and raw stderr are never logged. | Full project/workspace reads and common build-cache writes. `network = "inherit" | "deny"` records service authority; denial requires an enforcing backend and otherwise starts no child. | Omitting `sandbox` is a truthful trusted-service bypass. A requested backend uses the direct-exec workspace-service profile, fails closed when unavailable or insufficient, and never reuses broker-worker containment. On Unix every server, sandboxed or trusted, starts in a fresh session with no controlling terminal (pre-exec `setsid`; bubblewrap also requests `--new-session`); the session leader is its process-group leader, so tree ownership is unchanged. | Enabling trusted LSP config authorizes launch; audit identifies server name, executable identity, root, and lifecycle outcome. **Current gap:** trace logging is not a durable audit record. | 15 s initialize deadline; persistent buffered framing with 8 KiB headers and 8 MiB inbound/outbound bodies; fixed-buffer stderr terminated after 64 KiB; document sync limited to 4 MiB without speculative version changes. Diagnostics are workspace-scoped and retained for at most 128 files per server with 50 sanitized entries per file. A publish with more entries keeps the 50 most severe (errors first) and reports "N more diagnostics not shown"; only a frame beyond the 10,000-entry abuse ceiling, an oversized URI, or a malformed envelope terminates the server. A supervisor owns `KillOnDrop` plus a Unix process group or Windows Job Object. Init failure/timeout, malformed transport, cancellation, exit, manager replacement, shutdown, and drop signal whole-tree kill and reap. Failed/dead clients are not cached, enabling clean restart. | Unix process groups and Windows Job Objects are selected at compile time through `process-wrap`; the lifecycle fixture is required in Linux, macOS, and Windows CI. |
| `TC-INTERNAL-GIT` — `GitRunner::run`/`run_network` in `extras::git_worktree` (used by detect, create, merge/cleanup/conflict helpers, status, and auto-commit); `Session::detect_git_status`; headless JSON change baseline (`print::capture_workspace_change_baseline`); `/undo stash` (`ui::git_stash_in_workspace`, through `GitRunner`) | mini-agent authors a closed git subcommand grammar. **Threat model:** these commands run on the host, outside the model sandbox, but the sandboxed model can write anywhere in the workspace, including `.git/config`, `.git/hooks`, `.git/info/attributes`, nested repositories, and `.gitattributes`, so repository configuration and hooks are model-authored input and are never executed (mini-agent-93gx4). User/worktree paths and branch names remain individual argv values, never shell text; branch operands are validated with `check-ref-format --branch` and option-safe separators. `/wt-merge` and auto-merge both dispatch this typed grammar; neither reconstructs a shell command or delegates Git mutation to a conversational agent. | Worktree operations always use `git -C <canonical-path>`; no worktree flow mutates process-global CWD. Worktree switches atomically rebind the session path, context-discovery root, permission root, agent preamble, sandbox child CWD, and relative file-tool roots. The cleanup layer refuses to delete the process's active workspace while holding the canonical repository lock. Legacy session and `/undo` sites still use their selected current repository. | The environment is cleared and rebuilt from an allow-list: `PATH`, `HOME`, user/locale/`TMPDIR`, `XDG_CONFIG_HOME`, `GIT_AUTHOR_*`/`GIT_COMMITTER_*`/`EMAIL` identity overrides, and Windows process/home variables, plus fixed policy (`GIT_TERMINAL_PROMPT=0`, `GIT_CONFIG_NOSYSTEM=1`, `GIT_ATTR_NOSYSTEM=1`, `GIT_OPTIONAL_LOCKS=0`, `GIT_PAGER=cat`, `GIT_EXTERNAL_DIFF=`, `GIT_EDITOR=:`/`GIT_SEQUENCE_EDITOR=:`, `GIT_NO_LAZY_FETCH=1`, `GIT_LITERAL_PATHSPECS=1`). Provider API keys, `GIT_DIR`/`GIT_WORK_TREE`/`GIT_CONFIG_*`/`GIT_CONFIG_PARAMETERS` redirection, and loader variables never reach Git. Only explicit fetch/pull (`run_network`) also receive `SSH_AUTH_SOCK`/`SSH_AGENT_PID`, askpass, `GIT_SSH*`, proxy, and CA-bundle variables. Every command runs with forced configuration (`GIT_CONFIG_COUNT`, command-line precedence): `core.fsmonitor=false`, `core.untrackedCache=false`, `core.hooksPath=/dev/null`, commit/tag signing and signature verification off, `diff.external=`, submodule recursion off, `status.submoduleSummary=false`, `protocol.ext.allow=never`; local (non-network) commands additionally clear `credential.helper`, `core.sshCommand`, and `core.askPass`. Before each command a read-only `git config --show-scope --show-origin --null --list` probe lists command-executing keys (`filter.*.clean/smudge/process/required`, `diff.*.command/textconv`, `merge.*.driver`, `credential.*helper`, `core.sshCommand`/`askPass`/`alternateRefsCommand`/`gitProxy`, `gpg.*program`, `remote.*.uploadpack/receivepack`); any set by a non-global scope or sourced from the selected repository, its Git directories, or the writable sandbox cache (including through a global include) is overridden with the user's global value or a non-executing value (empty command, `required=false`; credential lists are reset and re-seeded with global helpers only for fetch/pull). First-value-wins keys (`remote.*.uploadpack`/`receivepack`, `core.gitProxy`) cannot be overridden, so a repository value refuses fetch/pull unless a global value is read first. Status refreshes pass `--ignore-submodules=dirty` so Git never runs inside a nested repository. Workspace mutations (every `extras::git_worktree` flow and `/undo stash`) cannot pass that flag to `add`, `commit`, or `stash`, which descend into populated gitlinks, inherit the forced configuration there, but also read the nested repository's own `.git/config`; their runner (`GitRunner::probing_nested_repositories`) therefore lists the index with a read-only, hardened `ls-files --stage` and runs the same configuration probe inside every populated gitlink, recursively, overriding the repository-scoped `filter.*`, `diff.*`, and `merge.*` commands it finds (transport and credential keys stay with the outer probe); more than 64 nested repositories, nesting deeper than 8 levels, or a nested repository whose configuration cannot be read refuses the operation with an error naming it (mini-agent-jj4qw). The configuration probe lists all scoped, NUL-delimited records and selects executable keys by their raw ASCII section/variable bytes; it never relies on locale-sensitive regular expressions, which can omit non-UTF8 driver subsections. Malformed records or non-UTF8 executable keys/values refuse the operation before launch rather than constructing a lossy override. Other config values may contain non-UTF8 bytes. The probe and the command are separate processes; a concurrent writer or a newly reached nested repository can still introduce executable configuration before host Git reads it (mini-agent-ew67q.4). Read-only metadata in model-action sandboxes restricts those processes but does not freeze configuration for this host-side runner. | Selected repositories/worktrees; network is needed only by explicit fetch/pull operations. | Worktree Git uses the shared owned-child lifecycle worker without selecting a model-action sandbox; the configuration and environment hardening above is its containment against model-authored repository content. Optional containment must preserve selected repositories and the user's global credential-helper behavior and fail closed when requested. Test builds alone can exempt a registered fixture directory from hook/probe neutralisation for fault injection; no production path can. | UI/CLI operation is authorization. Worktree execution centralizes normalized operation names and fails closed unless the canonical common Git directory can be established or when the configuration probe fails; a durable shared audit sink remains a current gap. The background status refresh runs only when a trusted statusline (user-global, or an approved project config) shows `git_status`/`git_changes`; an untrusted project `statusline` naming those segments is a sensitive key. | Worktree queries: 10 s and 256 KiB per stream/384 KiB combined. Local mutations: 60 s and 512 KiB per stream/768 KiB combined. Fetch/pull: 120 s with the same mutation output caps. Timeout and output overflow kill and reap the owned child lifecycle. Create and merge supervisors treat response-receiver drop as transaction cancellation. Failed creation removes a registered worktree only after its exact branch, HEAD, ref, and clean status are proven; dirty or unverifiable hook output is retained. Branch reservation creates a unique ownership ref in the same no-dereference ref transaction: definite failure never deletes a same-OID concurrent branch, while timeout/cancellation rollback requires the durable ownership ref. Source and target branch refs must be direct refs; symbolic refs are rejected. Failed/cancelled merge recovery only compare-and-sets the exact transaction-owned target ref; it never runs an unqualified hard reset after a separately checked symbolic HEAD, and retains index/worktree state whenever atomic recovery is impossible. Hook-driven branch switches therefore cannot reset an unrelated branch. Hook-capable checkout, pull, squash, and commit steps reverify symbolic HEAD, the direct target ref, and their exact OID binding. Stash creation first creates an unpublished object and then publishes that exact OID with a no-dereference compare-and-set against the captured `refs/stash`; a concurrent external push wins safely and is never captured as transaction-owned. Recovery applies the exact owned stash commit, then compare-and-sets or deletes `refs/stash` only if the stack stayed unchanged; a concurrent push after apply retains both stashes for recovery. A successful squash is accepted only when its index/final tree equals the merge tree of the captured target/source and its new commit has exactly the captured target parent; an already-integrated no-op is identified from the same trees, never command prose. Auto-commit stages tracked and untracked files and status failures deny merge. Cleanup never force-removes a dirty source. After removal, one no-dereference `update-ref --stdin` transaction verifies the exact target ref and compare-deletes the exact source ref atomically. Operations sharing one canonical Git common directory serialize, while independent repositories remain concurrent. Repository hooks are disabled in production, so the hook-driven interference cases above are exercised only by registered test fixtures; the recovery checks stay because a concurrent external process can still interfere. The session status refresh and headless change baseline use the query bounds, and `/undo stash` uses the local-mutation bounds of the same runner. | Shell-free argv and non-UTF8 path arguments are portable where the platform filesystem supports them. Unix whole-tree cleanup uses process groups; Windows direct-child cleanup is bounded, but descendant-tree parity remains an explicit gap. |
| `TC-SUPPORT-UTILITY` (direct argv) — `show_get_started` (`less`), Unix/WSL/macOS branches of `open_url` (`rundll32.exe`/`explorer.exe`/`xdg-open`/`open`), Unix clipboard helpers (`wl-copy`/`xclip`/`pbcopy`), `App::run_lazygit`, the fixed `/usr/bin/sw_vers -productVersion` macOS containment gate, and the `mini-agent update` helpers in `src/self_update.rs` (`gh auth status`, `gh attestation verify` and the staged-binary `--version` probe, all through the bounded `run_bounded` runner: own process group, 60 s deadline configurable with `MINI_AGENT_UPDATE_HELPER_TIMEOUT_SECS`, 1 MiB per-stream cap, group kill and reap on timeout or overflow; a timeout is an error, never a downgrade of a verification rejection) | mini-agent selects the executable and fixed options. Human-selected document/URL/action remains one direct argv value; clipboard content is written to stdin. WSL calls the Windows URL protocol handler through `rundll32.exe`, with `explorer.exe` as a Windows-only fallback, and never routes an OAuth URL through `cmd.exe`. The macOS version probe has no user-authored values. No shell interprets these arguments. | Current process workspace is captured and explicitly applied by the hardened lazygit runner; `less` receives the resolved global documentation path. The version probe does not consume cwd. | Desktop utilities inherit the ambient session environment and credentials they require. The version probe clears its environment and receives no credentials. | Selected document/workspace plus desktop IPC; a browser opener may cause network access in the launched application. The version probe needs only system-version metadata and no network. | No broker containment. Lazygit is explicitly classified as `user-trusted-bypass`; requested restriction never silently falls back. The version probe runs in the trusted parent before a worker launch decision and failure leaves JS unavailable. | The initiating UI action authorizes launch. Lazygit emits utility kind, captured cwd, bypass boundary, and every probe/launch outcome without output. The inherited-stdio worker owns its audit metadata and emits the terminal outcome only after cleanup and before its process group leaves active accounting (cleanup, then audit, then accounting, as for the explicit shell), including caller-drop cancellation; the remaining direct utilities still lack shared audit. Never record clipboard contents. The version probe has fixed identity and returns only a validated numeric major. | Lazygit's captured version probe and the macOS version probe have 5 s / 64 KiB bounds. Its inherited-stdio launch has a finite 24 h bound, caller-drop cancellation, process-group kill/reap; tests cover timeout, caller drop, TERM-ignoring descendants, terminal cancellation audit, and a subsequent launch. Unix/WSL browser openers receive null stdin and at most 2 s of exit observation per candidate. WSL tries only Windows URL dispatchers and never falls through to native Unix browser helpers; native Unix retains `xdg-open` and `open`. Missing or promptly failing helpers fall through within the platform-specific list; a still-running helper is treated as a dispatched browser, retained and asynchronously reaped without launching a duplicate fallback. Browser processes belong to the desktop session and are not killed when observation ends. Unix clipboard helpers have a 2 s bound covering stdin delivery and direct-child exit; failure, timeout, and caller cancellation terminate the helper process group and reap the direct child, while successful clipboard-owner daemons remain owned by the desktop session. **Current gap:** the pager launch site still lacks a common lifecycle policy. | Executable lists differ by platform and missing tools fall through where documented. `rundll32.exe` and `explorer.exe` are available only with WSL interop; `less`, `xdg-open`, `open`, the Unix clipboard helpers, and root-owned `/usr/bin/sw_vers` are Unix/macOS paths. Windows text clipboard access uses in-process CF_UNICODETEXT APIs and creates no helper process; explicit image paste uses the fixed bounded clipboard utility described below. Unix lazygit tree teardown is tested; Windows parity remains unsupported. Unknown or failed macOS version probes disable JS. |
| `TC-SUPPORT-UTILITY` (opaque editor shell) — `InputEditor::open_in_editor` and `edit_memory_file_with_shell` | Human/configuration authors opaque editor shell text. mini-agent invokes `sh -c '<editor> "$1"' sh <temp-path>`; the temp path remains positional parameter `$1`, but the editor string is intentionally shell grammar. | Current process workspace; the selected temporary file is passed as `$1`. | Ambient shell/editor environment and credentials. | The selected temporary or memory file plus whatever desktop/project access the configured editor needs; network is editor-defined. | No broker containment. Any requested restriction is a support-utility policy and fails closed. | The editor action authorizes the configured shell program. Input-editor launch and nonzero-exit failures are reported after restoring the terminal, with edited text retained. Audit records editor identity, cwd, temporary-target class, and outcome, never file contents. **Current gap:** no shared audit. | Human-controlled interactive lifetime; requires cancellation and direct-child/tree reaping. **Current gap:** raw `.status()` has no common lifecycle policy. | Currently hard-coded to `sh`; this grammar is supported only where that shell contract exists. Windows editor launch is unsupported rather than portable direct argv. |
| `NON-PROCESS` Windows URL opener — `open_url` through `ShellExecuteW` | mini-agent validates one HTTP(S) URL and passes it as the Win32 `lpFile` data value with the fixed `open` verb and null parameters and directory pointers. No command interpreter or model-authored argv exists. | No child cwd is selected by mini-agent. | Windows Shell owns browser/session environment behavior; mini-agent supplies no environment block or credentials. | Opening the URL may cause browser network access. | This is an in-process Win32 shell API call, not a broker-contained subprocess. | The initiating UI action authorizes one validated HTTP(S) URL. Host whitespace, control characters, and non-HTTP(S) schemes are rejected before the call; spaces in the path or query remain literal URL data. | `ShellExecuteW` returns a dispatch status code; mini-agent owns no browser child or process tree. | Windows only. Metacharacters remain URL data and cannot become `cmd.exe` syntax. |
| `TC-INTERNAL-VERIFICATION` — `verify_workflow_only_headless_relevance`; hidden Windows AppContainer runtime probe | mini-agent authors fixed Bash/PowerShell/native probe behavior from checked-in policy; no user/model text enters argv. | Repository workspace for workflow verification; fresh private fixtures for the Windows probe. | Workflow verification inherits ambient credentials; the Windows probe uses the helper's narrow environment and private profile storage. | The Windows probe covers explicit-root reads/writes, path and executable stability, zero capabilities, absent loopback exemption, failed IPv4/IPv6 TCP connections, omitted handles, descendant Job retention, and crash-stale cleanup. Zero capabilities plus the exemption check are the protocol-independent network proof; connectionless UDP send completion is not evidence of delivery. | Internal verifiers, not model or broker authority. Windows traverses the production helper, AppContainer attributes, handle ACLs, private desktop, creation-time Job, and parent-death path. | A fixed hidden verification flag is the audit identity; record policy version and outcome. | The Windows probe is CI-bounded and cleanup-attested; the workflow verifier's raw `.status()` remains a gap. | Workflow verification is Unix-only; the AppContainer runtime probe is Windows-only. |
| `TC-LIFECYCLE-HELPER` — `Sandbox::run_built_output_command`, `Sandbox::run_built_status_command`, `sandbox::kill_process_group`, and the in-namespace `exec` of the contained command by `sandbox::net_forwarder` | The owning caller supplies an already-constructed command; the helper adds no argv grammar or authority. | The owning constructor sets cwd. | The owning constructor defines environment policy. | The owning constructor defines filesystem/network authority. | Host lifecycle supervision does not change caller trust. | Audit belongs to the owning caller and survives caller drop. | Finite deadlines and output caps; Unix process-group signalling and Windows helper Job termination both drain descendants before completion. The Windows cooperative helper cancellation (up to ~5 s) never runs inline on the async executor: async callers await `sandbox::terminate_process_group` on the blocking pool, and synchronous callers use `block_in_place` on the multi-threaded runtime. | Unix uses process groups; Windows delegates exact-tree termination to the AppContainer helper. Trusted Windows hooks do not use this helper for tree termination: `sandbox::TrustedProcessTree` owns each in a kill-on-close Job. Other non-helper Windows children are terminated as a single process after the cooperative wait. |
| `TC-CREDENTIAL-HELPER` — `key_command::run_blocking` and `key_command::run_async` (`api_key_commands`) | The human's own user configuration authors one argv vector (at most 32 arguments of 4 KiB, no NUL), run directly with no shell unless the user writes `["sh", "-c", ...]` themselves. Never read from an untrusted project configuration and never authored by the model. | Inherited process cwd; the command is not workspace-scoped. | Ambient user environment, deliberately: the command exists to mint credentials with the user's own tooling. Stdin is null, stderr is discarded, and stdout (at most 16 KiB, one line) is the credential. | Whatever the user's command needs; mini-agent grants nothing and applies no filesystem or network restriction. | Explicit `user-trusted-bypass`: it runs outside the model sandbox and no requested restriction is silently downgraded, because no restriction is requested for it. | The user's configuration authorizes the launch. The credential is held in memory only, kept out of logs, sessions and failure text (which name the provider and program, never output), and re-run after the TTL or one `401`. | `timeout_secs` (default 10 s, at most 120 s) kills the whole process group; output is capped; dropping the future or cancelling kills the group and the child (`kill_on_drop`). The blocking variant reads on a detached thread so an escaped descendant cannot stall the caller. | Unix uses a process group; elsewhere the direct child is killed. Spawns pass through the crate creation boundary (`spawn_guarded`). |

The internal Git config probe uses `--show-scope --show-origin --null --list` and
classifies executable keys by raw bytes. A nominally global value is trusted
only when its source file resolves outside the selected repository work tree,
its Git administration directories, and the dedicated writable
configured `cache_dir/sandbox-runtime` root and, on macOS, the actual writable
Seatbelt cache selected when the configured cache overlaps private application
directories. Git uses the same side-effect-free selection as the sandbox and
keeps the configured root untrusted even when Seatbelt selects a fallback.
An outside source must also be a regular file with exactly one link, checked
through an opened file handle: a multiply linked global file may have an alias
inside a model-writable repository or cache. Executable values from such a file
are neutralized, while ordinary single-link global credential helpers remain
available for explicit network operations. An undecodable executable origin
refuses the operation. For `git init` in a fresh directory, the selected
directory is the untrusted root until Git has administration paths; an existing
malformed `.git` entry still refuses initialization. This origin check does not
make the source immutable:
the separate probe-to-launch race in mini-agent-ew67q.4 remains. Additional
user-configured writable roots, including Windows AppContainer extra roots, may
extend model authority beyond this origin classifier and require their own
boundary before any broader trust claim.

ACP MCP startup runs under the prompt's work scope. Cancellation interrupts
stdio initialization, HTTP/OAuth setup, and queued connection attempts. The
stdio adapter retains the owned child through a single cleanup task and exposes
cleanup completion to the initializer; dropping a handshake must not report
completion while RMCP is still reaping its child in the background. Already
connected siblings are explicitly closed before ACP returns `Cancelled`.
Successful shutdown retains the three-second graceful-exit allowance, followed
by forced cleanup when needed. Blocking DNS validation and OAuth credential
reads, saves, and clears are tracked by the same work scope and drained before
cancellation completes. After startup, the outer ACP prompt owner retains the
manager through agent preparation and event relay. It awaits shutdown before
settling the generation, committing terminal progress, responding, or releasing
the session history lock. Early preparation cancellation follows this same
boundary; cancellation during cleanup can still select `Cancelled` without
discarding completed progress.

ACP process-tree cancellation evidence distinguishes direct-child reaping from
descendant exit. The Linux/macOS test helper in `src/tests/process_state.rs`
captures process identity before cancellation and observes native state afterward.
Linux uses `/proc` state and start ticks. macOS uses libproc start time and state,
with a system `ps` fallback for zombies that libproc omits. A zombie has exited
but is not reaped; failed observations never count as termination. The acceptance
snapshot is taken immediately after the ACP response and is not retried. An owned
FIFO permits fixture cleanup after a failed assertion, and cleanup drains the
prompt work scope before propagating the failure. Native controls cover live,
unreaped-zombie, reaped, and mismatched-identity observations. The Linux control
also holds an open proc stat file through task reaping to reproduce the real `ESRCH`
read failure. Missing paths and this vanished-task read become `Gone`. A malformed
stat is classified as `Gone` only when the subsequent metadata probe reports
`ENOENT` or `ESRCH`; an existing entry preserves the parse error, and permission,
I/O, or interrupted metadata probes remain observation failures. The native
control also supplies an empty stat while its owned child is live and after it is
reaped, exercising both sides of the real metadata boundary. The same read-result
classifier handles real proc reads and the retained parser/error matrix. That
matrix supplies explicit metadata outcomes instead of depending on unrelated host
PIDs, and verifies that valid stats and read failures never invoke the probe.

Async-hook scope cancellation reuses the same Linux/macOS process-identity
observer. The dispatcher fixture captures a complete newline-terminated PID
record for the direct hook and its descendant, verifies their live parent/group
relationships, and snapshots both states once after scope settlement. The direct
child must be reaped; the descendant may be exited but unreaped. Other Unix targets
retain disappearance checks using signal zero, accepting only `ESRCH` and propagating
other probe errors. Those targets do not claim native identity or zombie classification.
An owned FIFO replaces the descendant's unbounded sleep loop. Failure controls cover
pre-readiness, partial readiness, and complete readiness; every path releases the gate
and drains scoped work before propagating its original failure. Cleanup success is
checked independently of that failure. `src/tests/process_gate.rs` owns the shared
Unix FIFO implementation used by hook, ACP, Git and CLI prompt-file fixtures.
It is available in Unix test builds, including minimal features, without enabling
unrelated integrations.

Git timeout and caller-drop tests reuse this process-state helper and an owned
FIFO alias/descendant fixture. They capture the group-leading Git child and both
shell identities while live. The timeout case advances its test clock only after
native readiness; the caller-drop case drops the actual response future and
awaits its owning work scope. Both require the direct child reaped and descendants
exited before releasing the fixture. A failed assertion releases the FIFO and
drains scoped work before propagating; cleanup polling cannot satisfy the earlier
acceptance snapshot. These tests cover GitRunner's integration with the general
subprocess lifecycle, alongside the sandbox's backend-specific tree tests.

Worktree-create caller-drop and timeout coverage share the Git concurrency
fixture's owned command gates. Checkout readiness proves the worktree, registration,
branch, and private ownership ref exist at the expected commit. Reservation readiness
holds the committed reference-transaction hook and proves both refs exist before any
worktree is registered. Timeout cases then advance only the already-armed command
deadline; native startup and rollback use real progress, with no competing hook sleeps.
The reservation hook holds only its first transaction so early-failure cleanup can
complete subsequent ref transactions.

A second hook holds rollback's ref transaction while another caller attempts repository
admission. That caller must wait until rollback releases the repository lock. Before
releasing the original fixture, each test verifies removal of the worktree, registration,
branch, and private ownership ref; timeout cases also require the error to identify the
specific command that expired. One failure matrix tests shared setup/readiness failures
once, then covers all three distinct stop paths during held rollback and with real Git
rejection of the rollback ref transaction. Every path joins the caller, releases both hooks, awaits the
supervisor's repository-lock release, and removes the sibling worktree base. Original
panics and successful cleanup are checked independently, so secondary cleanup failures
cannot pass the failure controls.

Merge-fetch and merge-commit cancellation tests share the owned command-gate
fixture. Both first prove the captured stash OID and contents; the commit case
also proves the squash index tree before cancellation. During fetch rollback,
a reference-transaction hook holds deletion of that exact `refs/stash` value
after its contents have been restored. During commit rollback, a post-checkout
hook holds branch restoration. A second caller must remain blocked on repository
admission until these operations settle. Acceptance precedes release of the
interrupted command: fetch restores the original dirty file and removes its
stash, while commit deliberately retains the squash tree and exact owned stash
for recovery, with the original branch HEAD unchanged. Failure controls cover
shared startup, each readiness/rollback stage, rejected stash deletion, and an
unowned target-ref change. Caller joins, hook release, lock settlement, and all
fixture-path cleanup complete before an original failure is propagated.

The test directory owner is established before fallible Git initialization.
Each temporary repository lives in a child of its owned root, so sibling paths
for linked worktrees, bare remotes, peers, and create bases share that owner even
when Git creates the directory. A malformed Git-file control verifies cleanup
after initialization failure; a failure after native bare-remote and linked-worktree
setup verifies that every sibling disappears before rescue. Both preserve the
original error. The create rollback fixture uses the same exclusive directory
owner and keeps its existing supervisor rendezvous before directory removal.
The standalone workspace-rebind, non-repository, and non-UTF8 path fixtures also
acquire this owner before fallible setup. Workspace handles drop before their
directory owner on both normal return and unwinding. Non-UTF8 creation retains
the unsupported-filesystem skip; other creation errors still fail the test.
The existing initialization-failure control also rejects adopting an already
owned directory and checks that the failed acquisition leaves its contents intact.

Create and merge transaction supervisors inherit the caller's `AgentWorkScope`
through the shared scoped async spawn boundary. A supplied scope remains busy
until its supervisor and native output workers finish, including caller-drop
rollback. Tracking does not suppress recovery commands when the scope has been
cancelled. Native create tests observe a pending scope at the held command and
rollback boundaries; the publication fixture observes it while merge is held.

Exact-stash interference, rollback branch-switch, and stash-publication tests
share `HeldGitMutation`, which owns the operation future under an `AgentWorkScope`. The post-apply gate
holds restoration while each stash case changes
the stash stack, tracked contents, or untracked contents. Assertions compare the
exact retained stash OIDs and preserved bytes. Every exit releases the gate,
settles or drops the retained future, drains native output workers, and verifies
repository admission before removing the fixture root. Failure controls cover
readiness, interference, completed results, and a panic inside the restore future;
the original panic and successful cleanup are checked independently.
The rollback case additionally proves that `HEAD` actually switched to the unrelated
branch while rollback was held, then checks all captured branch OIDs and the exact
retained conflict index and file bytes. Its failure control interrupts that concrete
interference point and reuses the shared settlement path; common lifecycle failures
remain covered once by the stash fixture matrix.
Publication gate registrations are owned per repository and consumed once;
dropping an unused registration removes it, and dropping a consumed registration
releases its waiter. Duplicate registrations cannot replace a live owner.
The publication fixture retains the unrelated repository's operation future,
checks that it leaves the targeted gate pending, and verifies exact external stash
identity and contents after publication is rejected. Its distinct failure controls
cover unused registration, held supervision, and external stash interference.

The structured Git row's literal operands are enforced with Git's global
`--literal-pathspecs` mode. Its diff operation omits binary patch bodies, and a
successful commit result reports the newly resolved `HEAD` object ID.

The CLI completion environment regression re-executes only its exact libtest case
with fixed provider/model values and a private fixture marker. Its constructor is
`TEST-ONLY`; the ordinary bounded sandbox output executor owns cleanup, with a
15-second deadline and 64 KiB combined output limit. The parent test never mutates
ambient model variables while parallel parser tests execute. On Unix the same
bounded child also verifies rejection of a parent-owned FIFO prompt file with
no writer; the parent retains fixture ownership even if the child must be killed.

Tool hook registration retains parent-owned MCP server/tool provenance before
Rig type erasure. `mcp__<server>__<tool>` is only the matcher compatibility label;
pre/post/failure envelopes preserve the model alias and raw structured components.
Hook-requested approval fails closed without a permission checker or live channel,
checks explicit MCP deny policy before prompting, and retains invocation-token
isolation. Hook wrappers forward Rig call/result extensions and typed outcomes;
post-result redaction changes only the successful model projection, preserving
parent-authored metadata for the exact SDK invocation. Handled failures and
refusals remain failures/refusals and observation hooks cannot convert them into
successful mutations.

`TEST-ONLY` identifies a launch expression inside a `#[cfg(test)]` block in a production source file;
it is checked for inventory drift but is not a production trust class. `NON-PROCESS` identifies a
lexical match that is a thread/task spawn, HTTP/tool status accessor, type reference, comment, or
the no-effect skill verifier's in-memory fake `spawn`; it never authorizes an OS process.

### LSP disk-work ownership

Synchronization uses the canonical path already approved by the caller, converted to a relative
path under the captured workspace. It never canonicalizes that name again after a permission wait.
Both absolute and relative notifications use the same no-follow workspace open, rejecting leaf
and parent-directory symlink replacements before reading text or starting a language server.

Content validation requested by edit feedback and diagnostic queries registers with the active
agent work scope. Cancelling the calling tool leaves its retained-handle disk work owned until
the turn settles. Background diagnostic publication instead belongs to the persistent LSP
client: its blocking worker holds a client-owned barrier across publication and handle release.
Shutdown joins aborted protocol tasks and drains that barrier before marking the client stopped.
Manager replacement consequently clears the old cache only after its last publisher finishes.

### Selected-workspace rebinding

The process-global current directory is only an initialization fallback. Startup captures one
canonical, identity-checked workspace binding and shares that authority across agent rebuilds;
changing worktrees never mutates process-global CWD. A worktree replacement is captured and
validated before state is committed, so a failed rebind retains the previous authority. The
serialized `Session.working_dir` is only a persisted reflection of that authority: startup resume,
slash load, and native/JSONL import overwrite it from the active binding, and runtime consumers do
not treat imported pathname text as authority. The selected workspace is propagated explicitly to context discovery, the
permission root, model preambles, relative filesystem tools (including child `TaskTool` agents),
the model-action sandbox, JavaScript broker configuration, `!` shell commands, lazygit, `/undo`,
`/add`, worktree commands, welcome/status display,
hook child CWD plus `MINI_AGENT_PROJECT_DIR`, and command-backed MCP transports. A worktree switch
re-resolves a workspace-relative configured shell before publishing any new authority, while
absolute and `PATH`-resolved shell images retain their startup-pinned identity. It also restarts
command-backed MCP servers in that workspace before rebuilding the agent.

The internal-Git dirty-worktree transaction refuses automatic merge recovery when any untracked
or ignored path is present, before a hard reset can remove an obstruction. For tracked changes it
publishes only the exact object returned by `stash create`. Recovery applies that exact object and
retains `refs/stash` unless both the current index and worktree still exactly match the stash's
index and worktree trees immediately before the compare-and-set deletion. Every source-worktree
removal also runs the bounded `ls-files --others -z` scan without exclusion rules; ignored or
untracked data, or a failed scan, retains both the worktree and its source branch.

## Broker-only JS worker is a separate boundary

`TC-BROKER-JS-WORKER` is reserved for the Phase 6 brokered JavaScript evaluator. It applies only to
the exact reviewed platform launcher and its required runtime attestation. Linux uses the enforced
empty-root bubblewrap path. Validated macOS 26 and 27 hosts use the one-time-image Seatbelt boundary with
typed `DeprecatedBestEffort` assurance; other macOS majors remain unavailable.
Windows may report available only after its cached minimal production attestation succeeds; the
hosted full canary remains separate release evidence. A design intent, general shared sandbox call,
or uncontained test launcher is not a current-class implementation.

The broker profile is narrower than `TC-MODEL-ACTION`: it hosts untrusted evaluation and asks the
parent broker to perform separately authorized effects. It is categorically incompatible with
`TC-MCP-STDIO`, `TC-LSP-SERVICE`, `TC-EXPLICIT-USER-SHELL`, `TC-LOOP-VALIDATION`, `TC-GOAL-CHECK`, and
`TC-SUPPORT-UTILITY`, all of which legitimately need workspace, desktop, toolchain, credential, or
long-lived service authority. Shared lifecycle utilities may be reused, but a trust profile may
not be selected merely to reuse implementation code.

## Requested-backend state machine

Every class that offers optional containment represents state explicitly:

| State | Required behavior |
|---|---|
| Not requested | Launch only if the class permits ambient execution; report/audit that no backend is active. |
| Requested and available | Validate the backend identity and policy, construct the class-specific boundary, then launch once. |
| Requested but unavailable/invalid | Deny before child creation. Do not retry ambiently, choose another profile, or report configured capabilities as active. |

An explicit opt-out may select "not requested" only before launch and only for a class whose
contract permits it. A failed requested launch can never be reinterpreted as an opt-out.

## Exact launch-site audit

The checked inventory in `src/tests/subprocess_inventory_tests.rs` records the multiset of every
production-source line found by the required lexical audit:

```text
Command::new | tokio::process | .spawn( | .output( | .status(
```

Guarded process terminals normalize to their original lexical fingerprint so moving a site behind
the crate-wide creation boundary does not change its trust class. A separate inventory assertion
requires every Windows-capable `TC-*` terminal to use the guarded standard-library, Tokio, or RMCP
helper. That assertion parses imports and local type/module provenance while tokenizing complete Rust
sources, so whitespace-separated methods, qualified-angle UFCS, and renamed standard-library/Tokio
`Command` calls cannot evade it. Type aliases and local-module re-exports are resolved recursively;
glob imports and out-of-line modules remain opaque, including after a named import, and ambiguous or
cyclic provenance fails closed rather than inheriting a local-type exemption. Associated terminal
function-item references and raw terminal identifiers are inventoried even when a later indirect
call has another name. Terminal method identifiers in macro inputs and locally defined
`macro_rules!` expansion bodies are treated as process terminals unless an exact inventory
identity classifies the site as non-process. The one structural exemption is a *bare* terminal
spelling (a variable, pattern or field such as `matches!(status.as_u16(), ..)` or
`assert_eq!(output, ..)`) inside the closed set of std/tokio/tracing argument-evaluating macros
(`SPLICE_FREE_MACROS` in `src/tests/subprocess_inventory_tests.rs`), because those macros cannot
splice an identifier into a method position. Qualified calls (`.spawn(`, `Command::status(`) inside
them stay flagged; a macro nested inside one is judged by its own name; `macro_rules!` bodies are
never exempt; and a guard test fails if the crate defines or aliases a macro with a listed name. That identity binds the source path, occurrence, and
SHA-256 of the unambiguously framed full macro-context chain. Each invocation structurally encodes
the exact path tokens (including root qualification and raw identifier spelling), punctuation
character and spacing, token-tree kind, nested delimiter, and literal spelling; it never relies on a
reconstructed path or stringified token stream. Matching only the terminal line, inner invocation,
or macro name cannot confer an exemption. Only
syntactically proven task/thread or local associated `spawn` calls are excluded; ambiguous and
unrecognized terminals fail closed. The learned-skill reevaluation branch
`matches!(status.as_str(), "verified" | "awaiting_approval")` compares a database status string;
its exact source expression and full macro-context digest are classified `NON-PROCESS`.
The pricing metadata assertions in `startup.rs` and `session/title.rs` compare
numeric `output` values. The setup renderer's price-pair closure also binds
`output` as a numeric rate inside its formatting macro. Their exact expressions
and full macro-context digests are classified `NON-PROCESS`.
The owned MCP live-operation HTTP fixture uses a Tokio `JoinSet::spawn` for
accepted sockets and a string `status` tuple for its HTTP response. Neither
creates a native process. Its exact source expressions, occurrence counts and
full enclosing `tokio::select!` token-context digest are `NON-PROCESS`; the
fixture owns and joins its socket tasks, including cancellation. The deferred
MCP wire fixture extends that same response tuple with scripted local OpenAI SSE
responses and a bounded tool catalogue; its exact status-expression and whole
select-context digest are refreshed, with no native process added. No scanner
rules or production subprocess classifications are relaxed.
The task scheduler's `FakeStep` vectors contain response data fields named
`output`. Their exact expressions and macro-context digests are also classified
`NON-PROCESS`. The ACP cancellation test uses the state-aware process helper;
its system `ps` fallback and owned control process are `TEST-ONLY`. Configured-hook
tests now use that same identity observer; their obsolete external `kill -0`
terminals and inventory entries have been removed.
The SQLite contention tests in `skills/session.rs` and `skills/coordinator.rs`
construct `HeldTestLock` fixtures that own standard-library threads. Their two
exact `HeldTestLock::spawn` expressions are classified `NON-PROCESS`.
The `CommandWrap` creation adapter compiles with its LSP caller; MCP uses the separate RMCP
creation adapter. Spawn/status helpers hold the Windows creation mutex only through
synchronous spawn. The output helper delegates to `std::process::Command::output` under the mutex so
explicit stdio and reusable-builder semantics remain exact; that synchronous helper can therefore
hold the mutex through output completion. Raw terminals in async functions, after `.await`, or in
deferred async/closure bodies cannot claim lexical guard dominance. A raw terminal nested in macro
arguments or a local macro expansion body also cannot claim dominance because expansion may defer
execution beyond the guard scope.
Target-specific Linux/macOS worker terminals and explicit `TEST-ONLY` sites are outside this Windows
race boundary.
`src/process_creation.rs` cannot assign a principal because it preserves the caller's class, so it
has a dedicated exact multiset inventory. That audit enumerates every raw standard-library, Tokio,
and RMCP terminal and requires the first statement in its owning helper to retain the crate guard
without moving or dropping it. New, duplicate, removed, or unguarded raw terminals fail.

The OAuth module `src/auth/oauth.rs` uses existing owned blocking workers and the
existing browser opener; its response status reads are HTTP metadata, classified
`NON-PROCESS` with exact source/count entries. No new process launcher is added.

The provider HTTP adapter in `src/provider_http.rs` introduces no process launches. Its exact
response-status reads and HTTP response-builder status methods are `NON-PROCESS`; local HTTP
fixtures run futures in one bounded scope without detached task or subprocess creation. The
maintained dependency snapshot in `patched-deps/rig-core` remains third-party SDK source, outside
the application launch inventory; its patch only inspects typed error sources.

The owned held-ledger cancellation fixture re-executes the current unit-test
binary under an exact test selector and private fixture root. Its constructor
and terminal launch are `TEST-ONLY`; captured SDK output-string and child
ExitStatus assertions are exact `NON-PROCESS` token contexts. These classifications
add no production self-exec authority.

The inventory excludes dedicated test directories, retains inline test and false-positive matches
as `TEST-ONLY`/`NON-PROCESS`, and assigns every remaining match to one current class above. Native Git metadata alias-refusal assertions inspect captured
`CommandOutput` status and stderr; their exact macro contexts and occurrence counts are
`NON-PROCESS`, without exempting any launch or terminal. The owned real-Git fallback-cache
fixture uses exact `TEST-ONLY` fingerprints for initialization, config probing, and Git add in
both the checked inventory and class-validation rules; production Git retains `TC-INTERNAL-GIT`. An
explicit current-class allow-list permits `TC-BROKER-JS-WORKER` only at the reviewed Linux worker
fingerprints. Every disposition and every site
in a file with multiple production classes has an exact fingerprint-and-occurrence ownership rule;
only files whose remaining launches share one production principal use a file-family rule. Thus a
launch cannot satisfy the check by borrowing another site or comment's class token. The inventory
counts identical fingerprints per file, so adding a second identical `Command::new("git")` still
fails. A new or changed match fails the default test until its owner audits the full launch contract,
updates this normative table when needed, and adds the required site or single-class-family ownership
reference. Removing a site also fails until the stale inventory, ownership rule, and any unused
macro-context exemption are removed. The creation-boundary audit checks exemption occurrences
against the macro terminals it actually inspects, so obsolete digest entries cannot accumulate.
The ACP protocol fixture’s tool-result `output` fields are data, with their
exact macro context audited including the optional subagent event guard.
The bounded-read/live-history and session-replay regressions compare returned
text strings named `output`; file-search regressions inspect listing strings.
The attributed-image placeholder and shell deadline/background-job regressions also inspect
captured output strings; their exact source counts and full assertion-token digests are
`NON-PROCESS`. The update notice's `reqwest::Response::status()` comparison reads HTTP metadata,
with one exact expression/occurrence recorded in both inventory and ownership tables.
Each new assertion has an exact source/occurrence and full macro-context digest
classified `NON-PROCESS`; the replaced no-match assertion is removed. These
classifications grant no process-launch exemption outside those exact contexts.

The MCP server relaunch remains `TC-SUPPORT-UTILITY`: `owned_command.spawn_guarded()`
creates this executable with literal prompt argv, through the same guarded process-creation
boundary. The run and credential-header helper retain `owned_workspace_service_tree`
(Unix session/process group or Windows Job Object with explicit drop termination). Direct-leader exit
initiates tree termination before bounded capture-pipe draining, so a descendant retaining
stdout/stderr cannot turn successful exit into a timeout. Explicit stop waits are bounded.
The MCP server's dedicated runtime bounds final standard-I/O pool shutdown after owned runs
retire; it grants no early shutdown to ordinary agent work.

The unsandboxed MCP stdio launcher resolves its working directory canonically
before executable lookup or environment delegation. On Windows, only the final
external program/cwd spelling is projected through `child_process_path`, matching
the native sandbox launcher. The projection is used only when it canonicalizes
back to the same identity; names with distinct trailing-dot/space semantics retain
their verbatim spelling. This compatibility projection grants no additional path
authority and does not change the cleared, explicitly delegated environment.

The locked process-wrap 9.1.0 removes its wrapper registry while spawning, so
its `JobObject` cannot see the `KillOnDrop` marker. The Windows workspace-service
owner therefore explicitly invokes the retained Job's termination operation before
dropping or unwrapping it. Assignment-before-resume still comes from `JobObject`;
leader/pipe access stays separate from Job kill/wait dispatch. Native cancellation
and drop tests retain actual descendant handles and require their exit signals.

The exact MCP capture `tokio::select!` contexts inspect status values and captured output;
the server dispatch context spawns only `JoinSet` async tasks. The Git status `json!` context
reads the already captured `CommandOutput.stdout` to create lossless path fields. Their
full-token macro digests and exact source-line/occurrence fingerprints are
`NON-PROCESS`; both checks must match, and actual child creation remains separately
classified and must use the guarded boundary. Removed synchronous reply-write fingerprints
and the old raw Tokio-child type fingerprint are deleted rather than exempted.

The audit currently resolves as follows:

| Classification | Exact source families covered |
|---|---|
| `TC-MODEL-ACTION` | `src/sandbox.rs` opaque-shell/zerobox/Seatbelt/bwrap constructors and terminal `cmd.spawn()`; Bash and JS callers are named in the normative table. Shared direct-exec wrapper constructors are occurrence-owned separately. |
| `TC-BROKER-JS-WORKER` | Production bubblewrap constructor and terminal launches in `src/sandbox/worker/linux.rs`; inline adversarial child launches remain exact `TEST-ONLY` fingerprints. The constructor's actual `Command::spawn()` terminal runs on the dedicated, process-lifetime thread in `src/sandbox/spawner.rs` (mini-agent-hdl3i), which both files are excluded from the Windows-capable creation-boundary check for, since that thread exists only in the Linux-only (`target_os = "linux"`) build. |
| `TC-EXPLICIT-USER-SHELL` | Delegating calls in `src/startup.rs` and `src/ui/app.rs::run_bang_command`; shared construction, capture, audit, and rendering live in `src/sandbox.rs`. |
| `TC-LOOP-VALIDATION` | Shared bounded runner in `src/extras/validation.rs`; headless and interactive call sites contain no raw process constructor. |
| `TC-GOAL-CHECK` | Same shared bounded runner, reached from `src/extras/goal/checks.rs`; the goal module constructs no process directly and never calls `Sandbox::wrap_command` itself. |
| `TC-PROJECT-AUTOMATION` | Direct program plus the project-automation occurrences of zerobox/Seatbelt/bwrap constructors in `src/sandbox.rs`; terminal spawn in `src/extras/hooks/subprocess.rs`. |
| `TC-MCP-STDIO` | Tokio process import/types and the guarded `CommandWrap` spawn in `src/extras/mcp/client.rs`, and the guarded `CommandWrap` spawn of the `headersHelper` command in `src/extras/mcp/headers_helper.rs`. |
| `TC-LSP-SERVICE` | Tokio child/stdin types (including the transport guard's owned stdin lock and writer accessor), constructor, and terminal spawn in `src/extras/lsp/client.rs`. |
| `TC-INTERNAL-GIT` | The Tokio constructor/import in `src/extras/git_worktree/mod.rs` and the shared hardened runner in `src/git/runner.rs`, used by the background session-status refresh, the headless change baseline, and the explicit-workspace `/undo stash` helper in `src/ui/mod.rs`. |
| `TC-SUPPORT-UTILITY` | Direct-argv sites: pager in `src/docs.rs`, lazygit in `src/ui/app.rs`, opener constructors in `src/ui/renderer.rs`, clipboard-route constructors (`wl-copy`, `xclip`, `pbcopy`, `tmux load-buffer -w -`, and the `pbpaste`/`wl-paste`/`xclip` readers) in `src/ui/clipboard_route.rs` (all launched through the guarded clipboard owner, text on stdin, no shell), the Windows-only managed-file ACL probe in `src/config/managed.rs` (fixed `powershell.exe` under `%SystemRoot%\System32`, `-NoProfile -NonInteractive -Command` with constant text `(Get-Acl -LiteralPath $env:MINI_AGENT_ACL_PATH).Sddl`, the path passed only in the environment, launched with `output_guarded`), fixed image-clipboard constructors in `src/ui/clipboard_image.rs`, the fixed macOS version probe in `src/sandbox/worker/macos.rs`, the `gh attestation verify` check and staged-binary `--version` probe in `src/self_update.rs`, the fixed-grammar `mini-agent schedule` launcher in `src/extras/schedule/mod.rs` (`launchctl`, `systemctl --user`, `schtasks` with generated argv, `git clone` for `mini-agent plugin install`, and the scheduled `mini-agent -p ... -- <prompt>` self-relaunch run by `schedule run`; one direct-argv site with null stdin, stdout/stderr to a log file or null, its own process group, a deadline that kills the group, no shell), and the opt-in `--mcp-server` relaunch in `src/extras/mcp/server.rs` (this executable, the operator's own flags, then `-p -- <prompt>` with the MCP client's prompt as one literal argv element; the child applies its ordinary headless sandbox and permission policy). Opaque editor-shell sites: `src/ui/input/mod.rs` and `src/ui/slash/memory.rs`. The Windows `ShellExecuteW` URL opener in `src/ui/renderer.rs` is `NON-PROCESS` and has no command-interpreter fallback. |
| `TC-INTERNAL-VERIFICATION` | Fixed Windows AppContainer runtime probe constructors/terminals in `src/sandbox/windows.rs`. |
| `TC-LIFECYCLE-HELPER` | Shared bounded captured-process terminal and in-process Unix process-group signalling in `src/sandbox.rs`, and the forwarder's final `exec` of the already-selected contained command in `src/sandbox/net_forwarder.rs`. Caller trust remains the caller's class; this helper grants no authority itself. |
| `TC-CREDENTIAL-HELPER` | The user-configured credential command constructors and guarded spawns in `src/key_command.rs`. |
| `TEST-ONLY` | Inline Bash-tool and loop-validation process-existence helpers, plus the unconfined protocol-pipe worker fixture in `src/sandbox/worker.rs`. |
| `NON-PROCESS` | Lexical exclusions in ACP (including permission-result status builders), export/HTTP (including the bounded MCP streamable-HTTP client's response-status read), JS runtime/skill/supervisor stderr-drain, verification-dispatch, idle-retirement, the session-owned sandbox background-task dispatch, fake verification, source comments, and assertions that legacy loop callers contain no raw Tokio process constructor. |

The fixed-1-MiB App session-picker event-loop regression owns and joins one
`std::thread::Builder` thread. Its exact `.spawn(|| {` expression is
`NON-PROCESS`; no process constructor or process-terminal exemption is added.
The planning-approval fixture adds one more owned and joined fixed-stack Rust
thread and one `task.spawn(async move {` actor on a test-only Tokio `JoinSet`
for its bounded loopback HTTP server. Both exact occurrences are classified
`NON-PROCESS` in both owning tables; the actor owns no subprocess and is
joined on normal completion or aborted by its retained JoinSet on unwind.

## Feature-ux launch additions (mini-agent-nvnkx.126, .134, .138, .55)

* `src/extras/schedule/mod.rs::launch_process_with_env` is the only new production launch site. It is
  `TC-SUPPORT-UTILITY` (direct argv, no shell, null stdin, output to a private log file or null, own
  Unix process group killed at the deadline, creation guarded by `spawn_guarded`). Callers: OS
  scheduler tools with a fixed grammar, `git clone --depth 1` with `protocol.ext.allow=never`,
  `protocol.file.allow=never` and `GIT_TERMINAL_PROMPT=0` for plugin installs (https/ssh locations
  only), and the scheduled headless turn, which relaunches this executable with the stored prompt as
  one literal argv element after `--`. A schedule entry and its prompt are written by the user's own
  `schedule add`; installing a plugin never launches anything it contains.
* The command-backed status-bar segment (`.134`) and `gh auth token` (`.55`) reuse the existing
  `TC-CREDENTIAL-HELPER` launcher in `src/key_command.rs` (`run_with`/`run_once`) and add no site.
  Segment commands come only from the global configuration.
* Plugin hooks and MCP servers add no launch path: they are written into the user's global
  `settings.json`/`config.toml` only after `plugin trust` shows them and the user confirms, and then
  run under the existing hook and MCP classes.
* `/review --pr` and `--post` run `gh` only through the model's ordinary shell tool, behind the
  shell permission prompt; `/feedback --open` uses the existing URL opener.

## Review and change rules

- A new launch site must update the checked inventory in the same change.
- Every current launch classification must be in the current-class allow-list. `TEST-ONLY`,
  `NON-PROCESS`, and sites in mixed-production-class files require exact fingerprint-and-occurrence
  ownership; file-family ownership is valid only when every remaining launch has one production
  principal. `TC-BROKER-JS-WORKER` is valid only for the exact reviewed Linux worker fingerprints;
  no file-family rule or cross-family relabel may borrow it.
- A new trust class or broader authority must update this file before implementation.
- Moving an existing launch to a shared runner must preserve its class; sharing code never merges
  principals.
- Logs and errors must report requested/active containment distinctly and must not expose inherited
  environment values, clipboard data, editor contents, hook stdin, or credentials.
- Platform support is a verified runtime property. Compilation alone cannot upgrade an
  "unsupported" or "unverified" contract field.

## Acceptance criteria

- [x] Every current production lexical launch match maps to a stable trust class or an explicit
      non-process/test-only exclusion.
- [x] Every class records principal, argv, cwd, environment/credentials, filesystem/network,
      containment, permission/audit, resource/cancellation/tree, and platform semantics.
- [x] Requested containment failure is fail-closed and cannot silently downgrade authority.
- [x] The broker-only JavaScript worker is distinct from workspace services, explicit user
      commands, and the current shared model-action sandbox; no current launch may claim it.
- [x] The default test suite contains a drift check for newly added, changed, duplicated, or
      removed launch expressions.

The custom slash-template special-file regression in `context/commands.rs` uses
one exact `TEST-ONLY` current-test-executable constructor. Its child receives
only an owned fixture root, runs exactly one FIFO/root-replacement test, and is
bounded and reaped by `Sandbox::output_built_command_with_limits`. Three
assertion data contexts inspect the returned `CommandOutput` fields, with exact
source fingerprints and full macro-token identities classified `NON-PROCESS`.
They do not waive constructors or terminal launch syntax, and the inventory's
existing unknown-context and cross-family negative controls remain enforced.

Doctor App regressions inspect captured renderer strings for pricing, report
sections and redacted content. Those additional terminal-looking string
methods have exact `NON-PROCESS` line entries and complete macro digests/counts
in the checked inventory. The `--doctor` live tool probe (`src/diagnostics/live.rs`) launches its one
sandbox-wrapped `<tool> --version` through
`Sandbox::output_built_command_with_limits`, which owns the process-creation
boundary and output/time bounds; it has no raw terminal. The two ACP
`.status(ToolCallStatus::Failed)` builder calls in `src/extras/acp/mod.rs` are
protocol data classified `NON-PROCESS`. Apart from that probe, the doctor
launches no process; its CLI LSP
fixture checks executable metadata against an owned marker script and never
executes it. All constructor, macro-identity and cross-family negatives remain
enforced. The existing combined 1 MiB App consumer also submits `/doctor`
before its declined Git confirmation without creating an agent or repository.


## Native capture test-thread inventory

The native completed-content control in `src/provider_effort_replay_probe.rs`
creates exactly one named `std::thread::Builder` thread with a 1 MiB stack and
joins it before fixture teardown. Its exact `.spawn(|| {` occurrence is
`NON-PROCESS` in both checked classification tables. It runs the existing
owned loopback fixture and ordinary runner, adds no subprocess launch or
creation-boundary exemption, and does not change the scanner or its negative
controls.

Context63 native wire regressions create and join one exact fixed-stack Rust
thread shared by two 1 MiB consumer controls. Its `.spawn(move || ...)` site is
`NON-PROCESS` in both checked catalogues. Assertions on captured model output,
usage fields and renderer text are classified by exact source line and complete
macro digest/count; they do not create a process. No inventory scanner or
unknown-context negative control is weakened. All HTTP fixture threads retain
their existing bounded timeout, stop flag and unconditional join ownership.

#### General Windows command ownership (.108)

The new `src/sandbox/windows/general_owner.rs` module implements the ordinary
`TC-MODEL-ACTION` execution family owner; shared captured/status/background and
trusted internal Git callers retain their existing authorization classes. The
crate creation boundary has two additional exact Tokio terminals: the deadline
variant and `launch_tokio_with_creation_guard_until`. The latter retains its
creation guard through the suspended child ownership callback, assignment,
registration and checked resume. It is not a raw-launch exemption.

The exact inventory removes two old inline sandbox spawn expressions now routed
through that shared boundary, classifies inert carrier/PowerShell fixtures as
`TEST-ONLY`, and updates the full select-macro fingerprints for status data.
No scanner or negative-control exemption is broadened. Failed family retirement
retains its owner and fails closed; it never becomes a direct-child-only success.
The separate broker-only worker, AppContainer helper and trusted hook service
ownership contracts remain distinct. See `docs/agent/TOOL_RUNTIME.md` for the
bounded native membership-fence evidence and pending production acceptance.

### Native instruction section formatting (mini-agent-i4yzr)

The shared `render_agent_section_view` in `src/extras/skills/selection.rs`
formats an owned `String` through `std::fmt::Write`. Its five `writeln!`
invocations (generic heading, native heading, resource start/end, section end)
are `NON-PROCESS`, with one occurrence of each exact structural macro digest.
The lexical inventory retains the existing four expressions and adds the exact
native `BEGIN_{delimiter}` expression. The Windows-capable inventory separately
binds all five complete macro token trees; neither scanner, alias resolution,
creation-boundary validator nor stale-entry check is relaxed. The four existing section-format digests are relocated from the old learned
renderer path to this shared selection module, each retaining its count of one;
the native heading adds one new digest. Other learned-compositor classifications
and occurrence counts remain.

### Live model-listing metadata (mini-agent-i7ro6.48)

The two `response.status()` expressions in the bounded listing GET check are
`NON-PROCESS` HTTP status metadata. Both lexical tables and the complete
`ensure!` macro token digest record the exact sites and occurrence counts.
The `model48-app-one-mib` fixture's explicitly named standard-library thread
is also `NON-PROCESS`; it runs an owned App channel test and creates no child
process. No scanner, creation-boundary rule or negative control changes.


## Formatter assertion data

The two `output` identifiers inside formatter approval test assertions are
returned tool-result strings, not process terminal calls. The exact source
line counts and complete macro-token digests in the inventory classify only
these two inert `String::contains` contexts, each with a count of one.
No scanner, process
creation classification, or negative validator is changed. Formatter execution
uses the existing sandbox command owner and creation boundary.

The shared native binding control in `src/provider_effort_replay_probe.rs` adds
one named `std::thread::Builder` thread with an explicit 1 MiB stack. Like the
existing capture control, it joins before its owned fake HTTP fixture teardown.
The three exact `.spawn(|| {` sites, including the actual two-dispatch headless
frontend consumer, are `NON-PROCESS`; they create no command, worker, security
grant, or independent accounting owner. Each thread is joined before teardown.


## Installed preflight helper observation inventory

The explicit Windows self-check's `windows/preflight_witness.rs` retains the
same current-executable AppContainer helper constructor under `TC-MODEL-ACTION`
and the existing guarded creation boundary. The `tokio::process::Command` field
is inert type data. Its one `std::thread::Builder` request writer is non-process
and is retained until exact native thread signal and join, within the original
cleanup deadline. This observer does not select a new target, backend, grant, or
worker boundary. Existing source scanner rules and negative controls are unchanged.

The `/config` App consumer owns and joins one fixed 1 MiB Rust test thread
(`config68-app`). Its exact inventory entry is NON-PROCESS; it creates no OS
process and does not alter production stack settings. The actual settings
preparation/publication workers use existing scoped blocking ownership, with
construction inside the auxiliary scope and retirement before success is reported.

Clipboard image paste (`TC-SUPPORT-UTILITY`) is an explicit operator action. Its fixed macOS AppKit/JXA or Windows STA PowerShell script receives no clipboard content as source code or argv; Linux requests the literal PNG MIME type from `wl-paste` or `xclip`. Every adapter uses the existing captured support-command owner, original captured workspace, strict three-second command deadline and bounded complete stdout. A cleared environment restores only desktop/session IPC and system utility values, never provider credentials or shell startup variables. Clipboard bytes and errors are never audited as payload. Oversize, incomplete, nonzero, timeout or escaped-descendant results cannot become attachments. No helper daemon is intentionally retained. These adapters add no model tool, permission grant, shell fallback, URI opening or network request. Windows image runtime acceptance is distinct from the existing text clipboard controls.

## Native checkpoint publication fixture inventory

The three exact current-libtest-image constructors and their spawn terminals in
`session/native_publication.rs` are `TEST-ONLY`. They run only cfg(test) owned
publication helpers, close the inherited release pipe, reap the exact helper,
and observe inherited lock retirement before removing the fixture root.
The shared root-writer helper also has a read-only reload mode: it opens the
actual bounded private Session in a new process and requires the persisted
InFlight refusal plus unchanged canonical usage. It cannot write or mint a
writer permit. Both modes retain the same owned child/reaping guard.
Their exit-code and captured-output assertion macros are `NON-PROCESS` data
checks, identified by exact lexical sites and full-token macro digests. No
production dispatcher, scanner exemption, or negative validator changes.

The native startup publication consumer in `src/startup.rs` adds exactly one
`std::thread::Builder` terminal (`.spawn(|| {`), classified `NON-PROCESS`. It
runs `Startup::init` on an explicitly selected 1 MiB stack and joins before
private-root cleanup. It creates no process, permission grant or new financial
owner. Both lexical and Windows-capable terminal checks bind that exact site;
scanner and macro-context validation remain unchanged.

The image reader's `image.output(&result.output)` is a data serializer for an
already admitted image, not a process terminal. Its exact expression is registered
as NON-PROCESS in both inventories. The ACP lifecycle fixture's image-bearing
ToolResult event vector is registered by its complete macro token digest; adding
image fields does not exempt any process constructor or terminal.


Copilot authorization response statuses and `/provider` credential status text
are application data, classified `NON-PROCESS` by exact expression in both
inventories. The Copilot protocol fixtures' eight `JoinSet` actors are likewise
`NON-PROCESS`: each runs only local async credential HTTP, owns no subprocess,
and is joined on completion or explicitly aborted and drained for cancellation
controls. The retained `JoinSet` aborts remaining actors on unwinding. No process
constructor, macro exemption, shell, or credential executable is introduced.

Background Task status notices and the saved-status fixture in
`src/extras/subagents/background.rs` are application data, bound to two exact
macro-token digests. The second `Ok("first")` Task fixture output is likewise
NON-PROCESS. These entries do not change the subprocess scanner or its negative
controls. Background jobs use existing scoped async actors, not new subprocess
constructors.

The cancellation/lane fixture's two `old retired` / `next retired` output fields
are exact NON-PROCESS data entries. Its registered blocking operations mutate
only the owned fixture file and join before root cleanup. No scanner changes.

Native web tools share the parent HTTP policy in `src/agent/tools/web_http.rs`.
The two `response.status()` redirect checks and two status-to-u16 result fields
are reqwest response metadata, not process terminals; their exact expressions
are classified `NON-PROCESS`. The redirect-status `matches!` context moved from
the JS host to this shared module with its full token fingerprint unchanged.
The native persisted-result test's `output.as_str()` assertion is CompactString
payload data and has a separate exact macro-context classification. No process
constructor, arbitrary macro or directory receives an exemption.

### ACP and App /cron, wakeup tool and home-path fixtures (mini-agent-5eoy7)

The ACP `/cron` driver started with `cx.spawn(drive(...))` in
`src/extras/acp/cron.rs` is a task on the ACP connection executor, like the
existing `cx.spawn({` site in `src/extras/acp/mod.rs`; the additional
multi-line `AvailableCommand::new(` in `src/extras/acp/commands.rs` builds a
protocol command description. Both are `NON-PROCESS` in both checked
catalogues. The `output` identifiers in the `schedule_wakeup` tool tests and
the App `/cron` tests (`src/ui/cron_app_tests.rs`) are a returned tool-result
`String` and captured renderer output; the native home-path (`HOME24W5S`)
sandbox fixture in `src/sandbox/general_profile.rs` inspects `CommandOutput`
fields after the existing sandboxed `output_built_command_with_limits` call.
Their exact source lines, occurrence counts and complete macro-token digests
are `NON-PROCESS`. No scanner, creation-boundary rule or negative control
changes, and no process launcher is added.
