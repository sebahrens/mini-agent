# Phase 6 — Brokered Cross-Platform JavaScript Runtime

- **Document role**: normative phase specification
- **Specification version**: 1.4.0
- **Delivery status**: delivered
- **Owner**: mini-agent maintainers
- **Last reconciled**: 2026-12-05
- **Entry dependency**: the indexed Phase 1–5 contracts whose behavior Phase 6 preserves
- **Exit dependency**: every gate and acceptance requirement in this document

The corpus authority and conflict rules are defined in
[`00-index.md`](00-index.md). This document is the authority for JavaScript worker containment,
worker protocol, runtime ownership, brokered effects, effect audit, and production/verification
realm parity. The implementation and dedicated cross-platform containment gates satisfy this
contract. CI run 31319107422 and commit `9c6f164` retain historical v1.7 platform-resource
evidence; the checked-in v1.8 resource manifest is deliberately `pending_external_runs` until a
new aggregate is published. Resource measurements remain observational rather than a security
boundary.

Phase 1 remains the authority for the JavaScript language surface, resource limits, stable error
categories, and permission semantics that this phase preserves. Its exception text/stack
disclosure and in-parent, per-`JsTool` thread ownership are historical and superseded by this phase.
Phase 2 remains the authority for URL/path narrowing and
the general subprocess sandbox used by parent-brokered commands. Its workspace-visible process
profiles must never contain the JavaScript worker. Phase 3 remains authoritative for immutable
storage, manual admission, and retrieval, while Phase 6 supersedes its identity-v1 capability
shape, same-context runtime binding, and verifier runtime ownership. Phase 4's proposal and human
approval gates remain authoritative, while Phase 6 moves proposal transport and persistence behind
the broker. Phase 5's completed evidence policy and transactional lifecycle remain authoritative,
while Phase 6 adds the identity-v1 quarantine migration and forbids rollback to identity v1. The
index contains the exhaustive concern-level supersession map.

## Phase 6 security invariants (canonical)

This is the single canonical checklist for Phase 6 containment. Agent instructions and audit prompts point here instead of maintaining copies.

1. One parent-created, contained worker process is the native-code containment unit. The parent lazily keeps at most one worker live and reuses its process-wide supervisor across `JsTool` and agent rebuilds. No supported production or verification path executes QuickJS in the parent or launches an uncontained worker.
2. `JsTool` and every parent-owned field are `Send + Sync`; no QuickJS `Runtime`, `Context`, value, or derived handle exists in the production parent process.
3. One `RunStep` or whole `VerifyArtifact` request is the complete QuickJS `Runtime` lifetime. The worker drops and recreates the runtime for every request, including after success, failure, timeout, cancellation, or OOM.
4. Every runtime receives the 64 MiB heap limit, 512 KiB JavaScript stack limit, and interrupt deadline before evaluation. Pending-job draining is bounded. The parent owns the clock: time spent awaiting a user approval that a parent-brokered effect itself initiated is excluded from the step budget, in total at most one permission-prompt timeout (`js-step-timeout-secs`); the hard overall bound is therefore step budget plus that allowance and is always enforced by the parent. A worker cannot extend its own deadline: it only applies credit the parent reports on an effect response for approval wait the parent measured.
5. All JavaScript effects are typed requests executed by the parent capability broker under parent-created, invocation-bound grants and target narrowing. A brokered `spawn()` creates its general command through `Sandbox::wrap_command`; the worker itself uses only the separate broker-only, fail-closed launcher and never the workspace-readable general-process profile.
6. Worker stdout is protocol-only. Production results, logs, and diagnostics expose only closed error classes/codes and validated source-free stage/script-role metadata—never arbitrary exception messages, stacks, thrown values, source snippets, effect results, prompts, contents, or secrets.
7. Stored-skill source initialization has no effects and no writer API. Parent policy remains authoritative even when every worker-supplied identity or attribution field is malicious.

Model-script error guidance uses a closed `JsDiagnosticHint` enum (collection property,
top-level return, unavailable global). The worker may classify its inspected exception locally,
but no exception text crosses the protocol or appears in parent rendering. Unknown diagnostic
fields, including a forged `message`, are rejected.

## Threat model

Generated, retrieved, proposed, inherited, mutation-test, and held-out JavaScript is untrusted.
The JavaScript worker itself is also untrusted native code: the parent must remain safe if the
worker exploits QuickJS, forges artifact/export identity, replays a grant identifier, violates the
wire state machine, or sends malformed output. A QuickJS `Context` is a source-level authority
boundary inside that untrusted process; it is not a native security boundary.

The trusted computing base is the mini-agent parent, its permission and narrowing policy, the
effect broker and audit writer, the platform launcher, and the operating-system containment
backend. The parent owns credentials, configuration, paths, databases, durable state, external
I/O, process creation, permission prompts, and audit. None of those resources or services is
initialized in the worker.

For an ordinary JavaScript invocation, per-artifact grants constrain the capabilities exposed by
the JavaScript realm. They are not a defense against a native-compromised worker. Such a worker
may try to borrow any parent-created grant handle provisioned for the current request, so the
maximum brokered authority is the union of all live current-step handles rather than the scope of
one source-level realm. It cannot create authority: every
request is still intersected with parent session permissions and target-narrowing policy, and the
grant is bound to the parent-created invocation. Platform containment separately removes ambient
filesystem, network, credential, database, and parent-memory authority. An available Linux worker
and an attested Windows worker also deny process creation. On validated macOS 26 and 27 hosts, macOS
implements the explicitly weaker scoped boundary below and reports `DeprecatedBestEffort`; every
production status check still requires the complete production-binary live preflight. Other macOS
majors remain unavailable.

Out of scope are compromise of the parent, containment backend, operating system, or kernel, and
availability after a host-wide resource failure. Phase 6 does not claim that JavaScript realms
contain native compromise or that a permission-approved external effect is reversible.

## Test failure diagnostics

The libtest supervisor emits fixed `JS_TEST_WORKER_EXIT` and `JS_TEST_WORKER_IO`
class labels when a native worker exits or its protocol pipe fails. These labels
separate common native signals, ordinary exit, EOF, and framing failures without
retaining worker stderr or formatting exit numbers, frame sizes, or arbitrary
error text. They are compiled only for tests. Production error categories and
containment decisions remain unchanged. Libtest worker launches bypass the
production sealed-image and guardian path; their transport failures do not by
themselves implicate production image publication.

Re-executed libtest workers use `--test-threads=1`. The parallel libtest harness
can print a slow-test notice to stdout after 60 seconds, corrupting a reused
worker's binary protocol stream. Single-threaded harness execution avoids that
notice; production framing and worker reuse limits stay strict. The ignored
`worker_supervisor_reused_test_worker_stdout_stays_protocol_only` regression
holds one generation past that deadline and verifies a second successful request.
The nightly `js-worker-stdout-regression` job in `.github/workflows/harness-eval.yml` runs it
with `--exact --ignored --test-threads=1` and requires exactly one pass (mini-agent-ym5ht); run it
locally with `cargo test --features skills
worker_supervisor_reused_test_worker_stdout_stays_protocol_only -- --ignored --test-threads=1`.

The dispatched-fetch host fixture advances Tokio's virtual clock only after the
actual outer wait has returned `Pending` and its timer is registered, as well as
after the controlled sender has started. Sender dispatch runs on another blocking
thread and alone does not prove that the host thread has armed its timeout. The
fixture keeps the sender held through timeout classification and subsequent
QuickJS evaluation, then releases and observes its settlement on every exit.

## Worker lifecycle

`src/sandbox/worker/startup_probe.rs` owns startup's unchanged full containment
preflight as scoped blocking work. Fresh foreground agent construction reads
only a completed platform status; an unfinished check cannot advertise JavaScript
or initialize learned-skill services. The startup owner joins the physical job on
retirement, including after a dropped waiter. Cancellation before the job starts
leaves the platform cache uninitialized; cancellation after it starts does not
interrupt or replace the native proof. A settled generic turn may rebuild its
immutable tool bundle after the result arrives. Before any native history has
been accepted, a stale idle bundle can likewise adopt a completed proof. If the
probe loses the first native-request race, the accepted native host record retains
a restrictive JavaScript omission across later rebuilds and save/reload. The
operator is told JavaScript is unavailable for that context; a new session can
use it after successful verification. This omission also excludes learned-JS and
proposal services and their model-visible instructions. It never attests
containment or grants a capability: the exact tools/system/opaque-history guard
still checks every actual prepared request, including imported data.

A restored native context whose earlier inventory may already include JavaScript
retains the prior attestation gate. Its builder uses the same owned full-probe
wrapper to await this process's proof; dropping that waiter still joins its
physical blocking work. Fresh no-session requests and contexts pinned without
JavaScript do not acquire this wait. Existing native signed history keeps its
exact tools and prefix; late readiness never authorizes rewriting it. The probe's
full matrix, image hashes, authenticated Ready and cleanup contracts are unchanged.

The retained first-proven immutable image optimization is delivered independently
in the macOS containment section below. It avoids repeated source hashing within
one parent, not cross-process proof. Existing debug measurements are recorded in
`docs/benchmarks/2026-09-09-macos-worker-startup-overlap.md`; they are not a release
comparison. The original startup issue's release-profile measurement remains
unperformed because the repository forbids development `--release` builds.

`src/extras/js/memory.rs` owns each worker runtime's bounded allocator. The 64 MiB
budget includes allocation headers and alignment padding and applies from runtime
construction. QuickJS's separate native memory-limit precheck remains unset: it can
reject a request before invoking the allocator. The custom allocator enforces the
bound and records every rejected or failed allocation in a sticky Rust-owned flag.
Freeing memory, catching an exception, and switching contexts cannot clear it.

The flag interrupts further JavaScript execution and is checked before model
effects, skill authorization, and skill effects. A successful evaluation or case
cannot erase an allocation failure; the worker reports a closed resource terminal
and the supervisor retires that process. Allocator evidence replaces sampling heap
usage after exception unwinding and never depends on exception text. Verifier
errors display `ResourceLimit` for the shared heap/stack/deadline diagnostic; the
admission reason remains `verification_resource_limit`. Verifier version 5 invalidates
earlier reports that could have accepted a candidate continuing after caught OOM.
The artifact owner also releases pending Rust-held promise callbacks during teardown;
uncatchable interrupts may skip the wrapper's JavaScript cleanup, and those callbacks
must not keep an opaque reference cycle alive when QuickJS frees the runtime.
This cleanup owner is established before wrapper construction and publication, so
allocation failure after publishing only some exports also releases every Rust-held
handle before the failed request's runtime is dropped.

The parent lazily keeps at most one interactive worker process live at a time. It launches the
current executable in an internal mode before Clap, Tokio, configuration, path discovery, logging,
hooks, MCP, providers, credentials, or the TUI initialize. The parent creates the containment unit
and owns all pipe and process handles. The worker never daemonizes and is not a pool, helper
package, VM service, or privileged system service.

The process may remain warm between requests, but QuickJS state never does. `RunStep` creates one
fresh bounded `Runtime` for the agent step. `VerifyArtifact` creates one fresh bounded `Runtime`
for the entire verification request; each verification case creates a fresh `Context` and reloads
source, so no source state, fake state, transcript, or pending job crosses a case boundary. The
runtime and every `Context`, function, promise, and value derived from it are dropped before the
terminal result is sent. Runtime reuse after success, timeout, cancellation, OOM, or any other
outcome is forbidden.

Verification fake transcripts have one aggregate call/serialized-byte reservation budget for the
whole request even though their contents remain isolated per case. Each fake effect reserves its
worst-case JSON wire size before cloning record values. A limit breach produces a bounded typed
verification result and terminates remaining cases, so a complete terminal frame always remains
below the protocol frame limit.

Every runtime preserves the Phase 1 resource limits: a 30-second total request deadline, 64 MiB
QuickJS heap, and 512 KiB QuickJS stack. The one total deadline supersedes Phase 1's independent
per-host-call deadline wording; operation-specific timeouts may be shorter but never extend the
request budget. The runtime installs its memory limit, stack limit, and interrupt deadline before
source evaluation. Pending jobs, console output, sanitized typed diagnostics, file/fetch bodies,
and spawn output are bounded. Arbitrary exception text and stacks are never serialized. The parent
deadline includes worker IPC and brokered host calls rather than pausing while an effect is
serviced, including time spent waiting for an interactive permission decision. If that shared
deadline expires while a permission `Ask` is pending, the parent attributes the terminal failure
to the unanswered prompt and tells the model not to retry without a new user decision. It does not
expose the permission target or user-interface payload. Platform process limits are defense in
depth and do not replace these runtime limits.

A worker interrupt during verification source initialization retains the closed
`ResourceLimit/Initialization/SkillSource` diagnostic even when the realm loader returns a
generic initialization error. The supervisor retires that resource-terminal worker generation.
Tests use a shorter worker interrupt budget than the parent watchdog and require the worker's
diagnostic; a parent timeout or transport failure does not prove source interruption.

The worker handles exactly one invocation at a time. Parent cancellation, timeout, transport
failure, or shutdown kills and reaps the entire containment/process group; no unsolicited cancel
frame is sent. A later call may start a new worker, but the failed request is never replayed
automatically. Worker stdout is protocol-only. Console output is returned as bounded structured
data, while a bounded stderr pipe carries only sanitized diagnostics and never source, prompts,
arguments, file or response contents, environment values, or secrets.

`src/extras/js/supervisor.rs` owns the parent-side serialized transport lease shared by run and
verification requests. The shared state retains only process, protocol, generation, and
stderr-drain ownership; per-invocation effect authority remains method-local. The drain
discards stderr continuously through a fixed 4096-byte buffer, without accumulating or reporting
its contents or recording per-read counters. Interrupted reads are retried; EOF and other read
errors end the drain. An injected-reader regression covers interrupted reads before and between
successful reads, plus EOF and terminal-error behavior. A real-worker regression writes 256 KiB
before its protocol handshake and verifies successful execution and shutdown.

Dropping or cancelling an in-flight lease invalidates that worker connection, so the next independent request launches a
new generation. Worker-local lifecycle teardown revokes active, queued, and bound invocation
authority together; its regression exercises the production drop boundary and verifies that
stale tokens and binding guards cannot affect a fresh lifecycle. One 30-second watchdog starts before lease acquisition and covers startup, IPC,
execution, and pending parent effects. The synchronous platform launch runs outside the async
lease task; cancellation or the watchdog can therefore win during launch, and any process returned
afterward is killed and reaped without becoming a generation. One supervisor-owned launch lease
spans the platform call and any late-result teardown, so subsequent callers wait within their own
deadlines without creating more launcher threads or workers. A worker exit is observed while reads and effects are
pending, and any startup fault, malformed frame, crash, cancellation, deadline, or caller-future
drop destroys the connection instead of attempting resynchronization. Cleanup closes/kills the
backend-owned containment tree and reaps its root within a fixed bound; the platform
`WorkerProcess` abstraction supplies direct native Unix process-group signalling or Windows Job
teardown. Launcher lifecycle tests exercise this same bounded `terminate_and_reap` path,
including cached-root exit and tree-termination failure; no separate unbounded worker wait API
is retained for fixtures. Natural-exit probes poll `try_wait` and bound timeout cleanup as well.
Tree-termination failure remains an error even when the root has already reaped. A graceful
shutdown sends the closed `Shutdown` frame, waits within the same bound, and still performs tree
cleanup. The next independent request always receives a new generation, so delayed output from
an old process cannot enter its protocol stream.

On Unix, a worker exit caused by `SIGXCPU` (or its shell-compatible `128 + SIGXCPU` status) is a
closed native-resource fault rather than a generic transport fault. The supervisor recycles the
process, and skill verification maps it to source evaluation failure. On Linux the worker's
`RLIMIT_CPU` is armed with soft equal to hard (deliberate hardening: the worker can never raise its
own soft limit past the ceiling), so the kernel's hard-limit action fires instead of its soft-limit
one and the process receives a plain `SIGKILL` at the cumulative 35-second native CPU ceiling, not
`SIGXCPU`. Before handing a reused idle worker another invocation, the supervisor reads its
cumulative CPU time (`utime`+`stime` from `/proc/<pid>/stat`) and retires it — through the same
path as an invocation-count or age retirement — once that time is within one step's worst-case CPU
budget of the ceiling, so that a step which is admitted can never cross the ceiling mid-flight; the
read is fail-closed, so a worker whose CPU time cannot be read is never reused. That same
pre-invocation CPU sample is the evidence the supervisor uses to classify a plain `SIGKILL`: a kill
is mapped to the closed `NativeCpuLimit` fault only when the dying worker's last sample was already
within that margin of the ceiling, which keeps an infinite source deterministic when the reused
process reaches the ceiling before the request-local QuickJS interrupt can serialize its normal
timeout diagnostic. A `SIGKILL` with no such evidence (including every first-ever invocation on a
freshly launched worker, which cannot reach the ceiling within one step) keeps its prior generic
transport classification.

Background skill verification enters one bounded FIFO queue owned by that same supervisor; it
never starts a verifier process or worker pool. Interactive `RunStep` callers have priority while
waiting or active. A whole `VerifyArtifact` already dispatched to the worker remains atomic, but
the dispatcher admits waiting interactive calls before dequeuing the next verification. A request
cancelled before dequeue never reaches the worker. Queue overflow or closure fails closed as a
retryable admission-infrastructure failure and cannot produce an admission success.
The parent scheduler, its blocking cancellation wakeups, and its submission APIs compile with
`skills` or in transport tests. Plain-JS production builds omit that unused scheduling surface;
the worker wire protocol and verification-result validation remain intact in every JS build.
Skill-only parent grant principals, proposal audit targets, and scoped-manifest construction
errors follow their feature consumers. Generic broker tests retain manufactured skill principals
and proposal targets to exercise attribution and writer denials without requiring the skills
feature. Wire enums, serialized audit kinds, and closed error codes remain available in every JS build.

All full-agent rebuilds in the parent obtain this same lazy, authority-free supervisor. A rebuild
snapshots its own permission bridge, file/fetch policy, selected skill artifacts, invocation IDs,
grants, cancellation, and broker for each `JsTool::call`. The supervisor retains no permission,
grant, cancellation, broker, or callable skill value. It tracks only the current worker/turn's
advertised artifact identities so later calls can send references. The worker retains the matching
immutable, identity-checked artifacts and same-process compiled bytecode only for that turn; a new
turn replaces the cache. Every request still creates a fresh constrained runtime and private
context and mints fresh one-shot call grants. Model switches and network retries therefore reuse
the existing tool and worker generation, while dropping an agent closes only that build's
permission receiver.
Checked-in console, clone, and realm-wrapper factories are likewise compiled once into
process-local QuickJS module bytecode and loaded into each fresh context. Those trusted bytes never
cross disk or IPC, and caching their compilation does not reuse runtime or realm state.
When learned skills are enabled, `skills/session.rs` separately owns one workspace-bound service
bundle per logical UI, headless, or ACP session. Rebuilds share that bundle's discovery runtime,
turn gate/context, proposal budget, and proposal/admission/telemetry workers. Initialization is
lazy and failure-cached, and a canonical workspace rebind replaces the slot without exposing its
state to another concurrent ACP session. These parent services never inherit an individual turn's
cancellation scope; their worker guards are joined when the final session/service owner drops.
`/btw` keeps its exact restricted tool set and does not receive JS. Exploration subagents may
receive only the separately specified read-only JS profile below.
Lifecycle regression tests assert stable process ID and generation across rebuilds plus denial
under a rebuilt policy, proving that the old policy did not leak into the reused worker.

## Wire protocol

IPC uses inherited anonymous pipes and a strictly alternating, half-duplex protocol. Each frame is
an 8 MiB-or-smaller JSON payload preceded by a big-endian `u32` byte length. A receiver rejects an
over-limit prefix before allocating its payload buffer. Message enums are closed. Every frame
carries the protocol version, build identity, and monotonic sequence; every invocation frame also
carries a parent-created invocation ID.

The build identity combines the package version with a deterministic SHA-256 fingerprint of the
production compile inputs, dependency lockfile, enabled features, target/profile settings, and
Rust compiler version. Ordinary local and packaged builds therefore reject a same-version peer
built from different inputs without relying on Git metadata, network access, timestamps, or random
values.

[`build_inputs.rs`](../../build_inputs.rs) enumerates and hashes these source inputs
with stable repository-relative names and length-prefixed bytes. The production
local path dependencies (`patched-deps/rig-core`, `patched-deps/google-cloud-auth`,
and `patched-deps/crossterm`) each contribute their manifest, Rust source tree,
and build script when present; the lockfile alone has no checksum for their local
contents. A root-manifest guard keeps the collector and rebuild watch list aligned
with production path dependencies, including target-specific and build dependencies.
Generated dependency build caches are excluded. Controlled tests prove that a
same-length, mtime-preserving edit in each dependency changes identity, while identical
source copies at different paths have the same input digest.
Embedded user guides (`docs/agent` and `docs/vscode-acp-setup.md`), persona/prompt/theme
directories, and seed skill packages (`assets/learned-skills`) also contribute their
bytes. Embedded directories retain every regular file, even cache-named files that
`include_dir!` would include; uncompiled source caches and maintainer documentation
remain excluded. Controlled changes to each embedded guide/package input alter the
identity without broadening the worker's authority.
Directory traversal rejects symbolic-link inputs instead of silently omitting bytes
that the Rust compiler or an embedding macro could otherwise read.

Protocol version 11 adds a closed `full`/`read_only` model-effect profile to every `RunStep`.
The read-only profile installs exactly `read_file`, `list_dir`, and `grep`; the parent separately
issues only `read_file` capability and marks spawn unavailable. Protocol version 8 retains the
version 7 launch, cache, diagnostic, discovery, and closed-error
contract and adds the typed `read_files` request/result pair. One request carries 1–256 non-empty
paths (at most 1 MiB of path text) and returns ordered contents capped at 6 MiB after JSON encoding.
The parent prepares and authorizes every path before reading any content, then emits one durable
intent/completion pair for the batch. Version 7 added the typed `list_dir`, `glob`, and `grep`
operations and their bounded result schemas. Version 6
added the closed effect codes `not_found`, `is_directory`, `denied`, and `too_large`. The worker exposes a parent
effect failure to model code as a plain `Error` whose bounded message is `<effect>: <code>` and
whose own `.code` property carries that same closed code; target text and backend details never
cross the boundary. Version 5 added ordered, turn-scoped cached-artifact identities to `RunStep`.
A full artifact bundle is sent once per worker generation/turn; the worker compiles global Script
bytecode without executing source and accepts later identity-only requests only from that exact
cache. Full artifacts and references are mutually exclusive, and stale, duplicate, or missing
identities close the worker protocol. Version 4 added
the closed step-level `effect_limit` error used when generated code attempts a 257th parent-brokered
effect and reintroduced diagnostic line/column positions only for the model script. Version 3
removed response fields that never had
production data: fetch response headers/truncation and the then-unused diagnostic positions. The
parent generates a fresh non-nil UUID
challenge when it constructs that launch's protocol state, sends it in `ParentHello`, and accepts
`WorkerReady` only when the worker echoes the exact challenge. The worker records only the
challenge received in its one accepted `ParentHello` and may send `WorkerReady` only with that
exact value. A nil, missing, replayed, or different challenge is a closed protocol failure and
does not advance either state machine.

After the parent state machine validates the exact `WorkerReady`, and before sequence 2 or any
containment probe, `RunStep`, or `VerifyArtifact`, the supervisor calls the worker process's
`finalize_authenticated_ready` platform hook. Hook failure aborts startup and tears down the
containment tree. The macOS hook removes the exact descriptor-pinned executable pathname after
challenge-bound Ready and before sequence 2. Linux and Windows remain no-ops at this hook.

After a versioned hello/ready exchange, the only invocation flow is:

```text
RunStep | VerifyArtifact
    -> (EffectRequest -> EffectResponse)*
    -> StepResult | VerificationResult
```

Exactly one frame is outstanding, and one invocation may issue at most 256 effect requests. The
worker cannot pipeline requests, send an effect before an
invocation, change invocation IDs, reuse or skip a sequence, substitute a terminal-result type, or
continue after a protocol fault. Artifact hash, artifact ID, export name, and other worker-supplied
attribution are advisory; the parent resolves authoritative identity from its own invocation and
grant tables.

Effect operations and their success/error responses are closed typed enums. Source, arguments,
capability declarations, and deterministic verifier fixtures enter only in the relevant request;
they are never smuggled through diagnostics. Oversized, truncated, malformed, unknown-version,
wrong-build, wrong-sequence, or state-invalid frames are fatal transport faults. The parent kills
and reaps the worker without attempting protocol resynchronization.

## Capability broker

All real effects execute in the parent. For each invocation the parent constructs an immutable
grant table from the authoritative artifact record, current turn selection, session permission
policy, and Phase 2 target-narrowing policy. Every worker effect request must name a live,
single-invocation grant whose closed operation and declared scope cover the requested target. The
parent re-parses and normalizes the target and arguments, obtains any required permission, applies
deadlines and output limits, writes the effect audit, and performs the effect. Spawn first checks
the bounded raw program and arguments against grant, session, backend, and permission policy; it
does not open, hash, or snapshot an executable until those checks allow the request. A worker assertion
of artifact identity, capability tier, scope, permission, or prior approval never authorizes it.

`src/extras/js/broker.rs` implements the parent-only invocation grant table and the narrow
supervisor callback. It issues opaque grant IDs, derives the effective principal only from its
table, intersects grant and session capabilities, validates invocation, expiry, attribution,
target, permission, and backend readiness, and erases all grant state on terminal, cancellation,
or worker recycle transitions. The authorized-effect seam is backed by parent-side file, fetch,
spawn, and proposal services whose callable contracts contain no QuickJS types. Worker closures
only decode JavaScript values, call those services, and encode their closed results or errors.
File services preserve stable path identity across authorization and I/O; fetch preserves exact
origin and public-address checks plus an outer deadline; spawn passes structured argv to the
general command sandbox. Capped spawn streams drop an incomplete trailing UTF-8 scalar before
lossy decoding, so a byte-cap split does not manufacture replacement characters. Each decoded
stream is then cut at a character boundary so its JSON string encoding stays within 3 MiB and the
matching `*_truncated` flag is set: the raw 1 MiB/1 MiB/1.5 MiB caps alone do not bound the frame,
because control bytes escape to six-byte `\u00XX` sequences. Two streams at that bound plus the
response envelope always fit the 8 MiB frame limit. Spawn permission
identity is versioned canonical JSON containing the
program and argument array, so argument boundaries are never collapsed into a shell-like string.
The broker `SkillProposalDraft` carries the complete bounded identity-v2 proposal shape: source,
description, export names and signatures, tests, structured capability tier/scopes, tags, and an
optional predecessor identity. The parent converts that closed wire value into the existing
proposal validator, canonicalizes the complete artifact, writes the durable proposal audit intent,
and only then enqueues it. It never infers omitted scopes, signatures, tags, or identity fields.

Model-authored step code retains bounded file, fetch, and spawn effect globals. When the parent
provides a proposal service, it also issues a separate exact `ModelAuthored` proposal grant and the
worker installs the bounded `propose_skill` global. Without that service the global is absent and
unadvertised. The call sends only the full typed identity-v2 draft to the parent; validation,
durable intent/completion audit, queueing, admission, and attempt-budget ownership remain outside
the worker authority boundary. A proposal is never added to the current turn bundle, so its source
cannot execute in the proposing step. Telemetry treats every structured worker field as an untrusted
execution claim. The parent requires an exact match to the selected artifact/export and the
parent-derived turn, tool-call, deterministic invocation, and step outcome before rebuilding a
canonical event with its own retrieval metadata, index generation, production flag, timestamp,
and evidence status. Worker feedback, selection, observability, and capability-policy kinds are
rejected. The parent broker separately records capability-policy denials against its authoritative
learned-skill grant principal and promotes the matching worker-observed terminal call to a
canonical `CapabilityDenied` event. A manifest denial caused only by a caller-derived target
outside a declared capability scope is recorded separately as a scope miss and becomes a canonical
`Threw` terminal with outcome `scope_miss` instead (Phase 5 section 12a.1); the denial, wire error,
and audit record are identical for both classes. Positive evidence exists only after a complete canonical batch
is accepted by the bounded dispatcher. Invalid, incomplete, saturated, disconnected, or failed dispatch records a
parent-owned `ObservabilityLost` signal and cannot trigger feedback or quarantine. Stored
learned-skill realms receive no effect or writer
globals. Learned-skill ABI v2 instead passes one hidden, immutable invocation capability object as
the first export argument. It contains only the methods declared by the stored artifact. Each
method closure embeds a parent-created grant ID and becomes unusable when the export promise
settles, the invocation is cancelled, or its runtime ends. A skill cannot inspect or manufacture a
grant ID, and retaining an object or method cannot transfer useful authority to a later invocation.
Only a parent-issued `ModelAuthored` grant may authorize `ProposeSkill`; the broker rejects every
stored-skill principal before target validation, audit, or enqueue. Direct, indirect, constructor,
prototype, initialization, export-body, and promise-continuation lookups in a stored realm therefore
have no writer binding and cannot create proposal traffic.

`src/extras/js/skills/capability.rs` owns the worker-local binding from an explicit invocation ID
and exact manifest to one opaque grant per declared method. `src/extras/js/realm.rs` constructs a
null-prototype frozen object immediately before calling the stored export, inserts it at hidden
argument zero, and keeps its token live only until synchronous return/throw or exact promise
fulfillment/rejection. Dispatch checks the captured token before constructing an `EffectRequest`;
a stale method therefore produces a closed denial and no protocol traffic. Cancellation removes
only the named invocation, while the worker runtime lifecycle clears every prepared and active
token on timeout, unwind, or recycle. Event attribution follows the request's explicit invocation
and captured grant; there is no ambient active-invocation map or map-order fallback.

Parent preparation retains only a reusable artifact/export binding inside the parent broker; it
does not yield reusable bearer authority. On each wrapper entry, the Rust-owned worker dispatcher
requests the next exact artifact/export call ordinal. The parent validates that ordinal against its
selected-export table, derives the invocation ID, and mints new scoped grants. The worker prepares
one opaque handle from that response and binds it immediately around the intended wrapper
`Function::call`; wrapper statement one consumes it before argument encoding or other
model-controlled work. Replaying that handle or requesting a stale, expired, revoked, unknown, or
out-of-order call denies before stored source executes. There is no FIFO, pool, metadata lookup, or
ambient fallback from which one export can borrow another export's authority. Pure and effectful
exports use the same dispatcher seam; only methods present in the authoritative manifest are
installed on the hidden capability object. Async results never expose a private-realm
promise to the model realm. A Rust-owned settlement registry
carries only the bounded encoded result string (or a closed rejection) into a promise created from
the model realm's captured intrinsic, so its prototype and continuation ownership remain
model-local even when private promise bindings are shadowed. Effect ordinals and the 256-effect
limit belong to the whole fresh worker runtime request, not to individual nested or overlapping
capability tokens, and reset only when that disposable runtime is recycled.

File, fetch, proposal, and command operations retain their owning Phase 1–4 validation and limits.
The parent file service decides whether a file or discovery target is workspace-bound or ambient
from the home-expanded path, with the same rule as the built-in file tools
(`crate::agent::tools::resolve_tool_target`, mini-agent-c1o7m): a `~/` or `$HOME/` target that
expands to an absolute path is resolved, permission-checked, audited, and reported as that absolute
path under the ambient path policy; only a path that is still relative after expansion goes through
the captured workspace capability, and an unexpanded `$FOO/` or `~user/` first component stays a
literal workspace-relative name. A bound workspace therefore never resolves or creates a literal
`$HOME` directory. The discovery effects (`list_dir`, `glob`, `grep`) additionally install the
parent checker's non-prompting deny snapshot (`PermissionChecker::path_deny_probe`) on their
descriptor-bound walk: an entry matched by the effect's own (`js/list_dir`, `js/glob`, `js/grep`)
path deny rules or by the `read`/`js/read_file` deny rules (plus `external_directory` denies outside
the workspace) is omitted, and a denied directory is pruned, for workspace-bound and absolute roots
alike. The probe evaluates only deny rules; it never prompts, never consults allow rules or the
session allowlist, and never feeds doom-loop tracking, so it only narrows what the already
authorized root reveals.
On Windows, model-authored JS `spawn` uses the separately attested regular-AppContainer general
command sandbox, which owns and verifies the complete descendant lifetime. LPAC worker containment
never serves as containment for a brokered command. Learned-skill spawn remains disabled on
Windows because its stronger executable-manifest contract requires an immutable-executable
snapshot backend that Windows does not provide.

### Read-only subagent realm

An exploration subagent may receive `js` only when the main JS tool is eligible and the same
production worker-containment preflight is available. It reuses the process-wide supervisor but
still sends a distinct `RunStep`; the worker creates and destroys a fresh bounded runtime and
context exactly as it does for the full profile. No QuickJS state or handle enters the parent.

The authenticated request selects the closed `read_only` effect profile. The worker installs
`read_file`, `read_lines`, `list_dir`, and `grep` (plus the pure `splitLines` and `json_exact`
helpers) and omits `read_files`, `glob`, `write_file`, `fetch`, `spawn`,
`result`, scratch state, and proposal globals. Independently, the parent issues a model grant and
session capability set containing only `read_file`; the normal workspace-bound `AllowConfig`,
permission bridge, deadline, cancellation, and durable audit paths still authorize each read.
Thus a forged write, fetch, spawn, or session-state request from a compromised worker is denied by
the broker even though the intended source-level realm has no such callable.

The child shares only immutable discovery indexes and receives its own turn context and locks.
Retrieval filters active learned-JS rows to `pure` before candidate limits and budgets, disables
canary substitution, and rejects a non-pure bundle again at `JsTool::call`. Proposal and telemetry
workers are not delegated. Stored pure source retains its private no-effect initialization realm;
all protocol-only output, closed diagnostics, limits, and failure semantics remain unchanged.

## Persistence boundary

The parent is the sole persistence authority. The worker receives no database handle, skill-store
path, workspace or cache mount, credential, configuration store, or general file API. It cannot
load an artifact by a claimed hash or commit a proposal, lifecycle transition, approval,
telemetry event, or audit record.

Existing `SkillArtifact` and SQLite storage remain authoritative; Phase 6 creates no parallel
manifest directory, writable skill folder, or source-only identity. Artifact identity version 2
includes structured capability scopes in the canonical manifest identity. Any identity-v1
artifact is quarantined until explicitly reproposed and reverified; scope must never be inferred
automatically.

Explicit identity migration reproposal is a parent-owned operation. It may preserve a quarantined
identity-v1 predecessor link for audit, but the old artifact contributes no grant, scope,
verification result, non-inferiority evidence, execution fallback, or rollback eligibility to the
identity-v2 revision. Model-authored proposals cannot invoke this migration exception.

Stored-skill source initialization is pure. The worker installs neither effect hosts nor
`propose_skill` while evaluating stored source, and initialization must leave no pending jobs.
Declared exports are validated only after initialization completes. Proposal drafts and execution
evidence cross the wire as bounded data; the parent canonicalizes, validates, and persists them
under the existing lifecycle transaction rules.

Production `RunStep` compilation is also pure: a disposable constrained compiler runtime parses
the unchanged global Script with `COMPILE_ONLY`, then the worker retains the resulting bytecode in
its bounded one-turn cache. Bytecode never crosses IPC or disk. Loading it does not relax identity,
grammar, hardening, private-context, pending-job, export, capability, or fresh-runtime checks.
The worker accepts at most 64 KiB of source and retains at most 4 MiB of compiled bytes per turn.

## Verification parity

Production execution, embedded tests, inherited regression tests, mutation tests, and held-out
tests use one worker-owned artifact loader and the same private-realm, pure-initialization,
declared-export, hidden-capability-object, JSON-clone, and pending-job contract. No verifier may
construct a QuickJS runtime in the parent or use a source wrapper that production does not use.
One complete `VerifyArtifact` request owns one fresh runtime. Within it, every embedded, mutation,
inherited, and held-out case reloads the artifact through that production loader in a fresh context
with fresh grants, fake state, transcript, and job drain. Mutation substitutes only the selected
post-validation export bridge; it does not introduce a second source wrapper or loader.

Verification supplies deterministic fake capability objects through the same capability
registration path used by production. Fakes are limited to the artifact's declared structured
scopes and produce a bounded transcript. This is parity of loader, realm, ABI, attribution, and
registration—not a claim that fake and real I/O, permissions, audit durability, or timing are
identical. Verification grant IDs resolve only to the deterministic fake responder and are rejected
by the production effect broker; verification cannot reach real effects or persistence services.

The realm delivery gate is mandatory: cross-`Context` function identity, promise continuation,
exception classification/location behavior, ambient-global absence, and declared JSON cloning
must pass the QuickJS proof before private realms or the verifier are implemented. The feasibility
test may inspect bounded QuickJS message/stack behavior entirely inside its test process, but no
production wire/result/log surface may preserve that arbitrary text. Failure stops Phase 6; a
shared-global wrapper is not an accepted fallback. Passing proves a source-level realm contract,
not native containment.

### Realm isolation

The locked realm gate passes with `rquickjs`, `rquickjs-core`, and `rquickjs-sys` 0.15.0, whose
vendored QuickJS reports version 0.18.0. Within one `Runtime`, a `Persistent<Function>` created in
one full `Context` restores and can be invoked while an agent `Context` is active, but resolves
`globalThis` from its defining skill context. A promise returned by that function remains pending
until the runtime executes its queued continuation, then settles with the defining context's
global. An exception thrown by the restored function remains available through the function's
context with its message, function name, and source filename intact so the test can apply bounded,
UTF-8-safe message and stack extraction.

The same gate installs mock `read_file`, `write_file`, `fetch`, `spawn`, and `propose_skill`
globals in the agent context and observes each as exactly `undefined` in the skill context. Plain
JSON-compatible objects and arrays cross only after strict validation, bounded JSON serialization,
and parsing in the receiving context; functions, symbols, BigInts, accessors, host objects, cycles,
sparse arrays, unsupported nested values, and oversized encodings are rejected. These results
establish the source-level operations required by the future loader. They do not make QuickJS
contexts a native security boundary, and they do not authorize arbitrary exception text on any
production result, wire, diagnostic, or log surface.

Engine upgrade to `rquickjs` 0.15.0 (quickjs-ng 0.18.0, RUSTSEC-2026-0709; mini-agent-92r74)
changed four engine behaviors that the worker adapts to without weakening any invariant. All
resource limits (64 MiB heap, 512 KiB stack, interrupt deadline, bounded job draining) and the
absent-global/realm allow-lists are unchanged, and no new global is exposed. (1) `InternalError`
(out of memory, interrupted, and rquickjs `Error::Unknown` from host callbacks) is now uncatchable by
script `try/catch`, so a script can no longer swallow an OOM or a refused host call and continue;
the failure surfaces to the host, and `LoadedArtifact::drop` releases the settlement state that
the skipped wrapper cleanup would have abandoned. (2) A thrown host `Error` gets an own `message`
(`worker::new_error_exception`) because `Error.prototype` is frozen in the skill realm and quickjs-ng
no longer creates an own `message`. (3) `stack` is an `Error.prototype` accessor; the exception
inspector reads it only through the accessor captured before model code runs. (4) Reported error
columns can differ from earlier engine versions (for example `new X()` is located at `X`).
`Ctx::drain_jobs` is unbounded, so the job budget is enforced by the single-step
`memory::Runtime::execute_pending_job`.

`src/extras/js/realm.rs` is the worker-owned implementation point for this contract. Before stored
source is evaluated it validates the full identity-v2 artifact and ABI, rejects invalid or
colliding export names, creates a new private `Context`, captures the pristine clone/bridge
intrinsics, and applies realm hardening. The exact stored source is evaluated as a Script, without
a generated function wrapper that could change its grammar. Effect, proposal, and module-system
globals are absent from the private context. The loader resolves declared bindings into its own
null-prototype namespace with own data properties; source-created getters or Proxies never become
the namespace boundary. Any initialization exception or queued job—including a job queued while
extracting exports or constructing wrappers—rejects the artifact without publishing an export.
Duplicate exports and every deterministic publication failure are rejected before the first model
global is mutated; an engine resource failure rejects the disposable request/runtime. Exact
declared functions are exposed to the model only through frozen, non-writable, non-configurable
wrappers whose arguments and results travel as strict-cloned, 64-KiB-bounded JSON strings. No
QuickJS object,
closure, symbol, accessor, cycle, promise, or host value is a boundary value. Capability-object
injection and promise-lifetime revocation remain a separate invocation-binding layer and may not
weaken this pure loader contract.

## Effect audit

Before every real brokered call—including `read_file`—the parent appends and durably syncs an
authorization/intent record. A request rejected before an authorized target exists instead gets
one source-free terminal denial record; no intent record is written because no dispatch can have
started. Audit failure denies the effect. Each record is parent-attributed and
contains the invocation ID, authoritative artifact/export identity when applicable, grant ID,
normalized operation and redacted target metadata, policy decision, sequence, timestamp, and
previous-record hash. It contains no source, prompt, argument or file content, response body,
environment value, credential, secret, raw filesystem path, URL user information, URL path/query,
or command argument.

Writer-slot claiming tolerates concurrent first use: when several sessions create the same new
slot's `writer.lock` at once, the create loser accepts the winner's file only after the unchanged
no-follow, owner and mode validation, so a planted link or foreign-owned file is still rejected.
`PathUnavailable` is treated as transient: the open tries the next few slots, and the process-wide
cell retries it with the same spacing and bound as `WriterLocked` instead of caching it. Durability
and corruption failures stay final. Logs carry the `ErrorKind` but never a path.

The broker owns one closed ordering for every typed operation:

1. validate the worker request and parent invocation/grant identity;
2. intersect the live grant with manifest and session policy and verify backend readiness;
3. obtain any authorization that does not require prepared target state; for spawn this permission
   check precedes executable resolution, opening, hashing, or immutable snapshot creation;
4. normalize and authorize the exact target, and retain the prepared parent target;
5. derive redacted metadata from that prepared target, append the intent, and successfully sync it;
6. execute the prepared effect exactly once;
7. append a bounded completion or explicit `outcome_unknown` record. The completion is
   group-committed under delivered amendment 5 (batched effects): it need not be synced
   individually, because the next intent, denial or rotation sync of the same writer, or the
   invocation's terminal flush, makes it durable; and
8. return the effect response to the worker. The step result is released to the model only after
   the terminal flush (`EffectAudit::sync_pending`, run by `JsTool::call` before rendering) has
   made every completion of the step durable; a failed flush replaces the step result with the
   closed audit error and retires the invocation. `reconcile_interrupted_effect` syncs its
   `outcome_unknown` record before reporting it.

Wire effect ordinals are zero-based. Audit sequences are the checked, one-based representation of
those ordinals, while replay identity is derived from the parent invocation identity plus the
original ordinal. A repeated invocation/ordinal pair is denied before execution. Validation,
grant/session/target authorization, audit append, or audit sync failure executes no effect. Each
pre-dispatch rejection must durably append its terminal denial record; failure to do so becomes a
terminal audit failure and erases invocation authority. A
completion append/sync failure returns the closed audit operational error, retires the invocation,
and leaves the already-durable intent available for conservative `outcome_unknown` recovery; it
never retries the effect. All brokers in one parent share one mutex-protected writer. A private
lock file also enforces one active production parent writer for this audit store across the
machine: a second parent fails audit initialization and cannot advertise JS while the first holds
the lock. The first initialization result, including lock contention or recovery failure, is held
in a process-wide `OnceLock`; that process does not retry. A process restart creates a new
initialization attempt and can recover after the other writer exits or the storage fault is fixed.

Grant expiry remains a lease boundary while waiting for that shared writer. The broker rechecks
expiry after acquiring the audit lock and before appending intent, so a grant that expires under
writer contention receives only a terminal denial record and cannot reach the effect backend.

Target correlation uses HMAC-SHA-256 with a dedicated parent-only audit key and an explicit
metadata allow-list; plain unkeyed hashes are forbidden because paths and URLs are often guessable.
Each tag covers a length-prefixed, domain-separated tuple of operation, metadata kind, and canonical
target bytes, and the record stores the full 32-byte tag. A file record stores only its storage
class, operation, and target tag for the canonical UTF-8 path—never a basename or path component. A
fetch record stores only method, normalized scheme/effective port, one target tag for the
normalized host, and a separate target tag for the canonical path and query; host labels, query
names, and query values are never stored in plaintext.
A command record stores its operation and a keyed digest of the resolved executable, with no
arguments or environment. Redirect targets require independent records. Brokered fetch never follows a
redirect inside one effect: a 3xx comes back to the script as `{status, text: '', location}` and the
script's next `fetch(location)` is its own effect with its own intent record, URL and destination
screening and permission decision (see "Delivered corrections (2026-11-21 effect behaviours)"); an
executor asked to follow one itself still fails closed. The direct legacy fetch mode may still follow
its separately authorized redirect policy. The target-correlation
digest is separate from the audit chain hash, is domain-separated by operation and metadata type,
and supports equality correlation only; it cannot be used as authorization or reversed to recover
the target.

The audit target-correlation key is one fixed version-1 key created in private parent-owned
storage. It never enters the worker or diagnostics. Each segment open record binds that same key
version and key digest; size-driven segment rotation writes hash-chained close/open anchors and
does not rotate the key. Key rotation, multiple retained keys, and recovery across a key change are
not implemented and remain explicitly out of Phase 6 scope. A missing, unreadable, corrupt, or
unexpected required version-1 key makes audit recovery fail and JS remain unavailable rather than
falling back to plaintext metadata or an unkeyed digest.

The same metadata allow-list and target-tag rules apply to completion records, recovery messages,
and audit errors; none may reintroduce a raw target while describing a result.

After an attempted effect, the parent appends a bounded completion record describing success,
denial, timeout, cancellation, truncation, or an ambiguous outcome. The audit is append-only,
hash-chained, privately created, bounded by an explicit retention policy, and recovered before JS
becomes available at startup. Completion-record failure is surfaced as a terminal audit failure,
stops further invocation work, and does not cause an effect to be repeated. Because the effect may
already have happened, this fail-closed rule means no continuation or replay, not guaranteed
non-occurrence. Deterministic verification fakes write their verification transcript, not
production effect-audit records.

Retention is checkpointed, not a hard stop (mini-agent-nvnkx.118). The chain is divided into
epochs of at most 16 segments (`DEFAULT_MAX_SEGMENTS`). When the epoch that is ending has reached
that length, the next rotation opens its new segment with a `checkpoint` flag on the `Open`
record, whose `previous_segment_hash` and first `previous_hash` become the accepted chain origin,
and the segments older than the epoch that just ended are deleted (best effort; a failed
deletion only leaves old files for the next checkpoint). At most about two epochs are on disk and
the chain never refuses a new effect because of age. Opening reads the first record of each
segment newest first to find the newest checkpoint and validates only from there, so first-call
latency and memory are bounded by the epoch, not by lifetime usage; a corrupt or missing segment
older than that checkpoint cannot block the audit. Unterminated intents are recovered as before
(always within the validated range, since every open resolves them). A chain written before
checkpoints existed (no flag, any length) is validated once in full, then checkpointed and pruned
on that first open. A history that neither starts at segment 0 nor at a checkpoint, a gap after
the origin, a changed retained record or a lost target-correlation key still fail closed. The
distinct retention-limit error remains only for pruning that cannot keep up (more than four
epochs of stale segments left behind by failing deletes). When a process cannot open a slot because its stored data is
corrupt, incomplete or over the retention limit, the slot directory is renamed to
`<slot>.quarantine-<unix-ms>` beside it (kept for inspection), one warning names that path, and
the process continues with the next free slot. An operator may still archive and remove every
segment file while no writer holds the lock; the next process start then creates a fresh
zero-anchored chain even though the state-root initialization marker remains. The archived
chain is operational evidence and remains subject to the operator's retention policy; it is not
consulted as authorization for the fresh generation.

A spawn target also carries an optional keyed digest of the requested working directory and
environment (`options_tag`, absent when neither was set), so two spawns of one executable that
differ only in cwd or env are distinguishable in the audit without storing either.

Authorization, intent, and completion records are evidence, not permission tokens. Recovery never
turns an old record into a live grant, silently fills a missing completion, or replays an effect.

## Platform containment

The worker launcher has a platform-neutral fail-closed contract and platform-specific trusted
backends. No backend may bind the workspace, application cache, skill store, credentials, sockets,
or parent configuration into the worker. Only the executable/runtime files required to start,
anonymous protocol and bounded-diagnostic handles, and narrowly required system resources are
visible. Inherited descriptors/handles are closed except for an exact allow-list. Parent teardown
kills the entire containment/process group.

The platform-neutral launcher owns its target-selected child control object and three anonymous
protocol/diagnostic pipes as ordinary files. Its common control surface is limited to process ID,
tree termination, nonblocking status, and reaping; it does not require a Windows process created
through Win32 APIs to masquerade as `std::process::Child`. The unconfined launcher is compiled only
for tests. Until a target's real containment launcher is implemented and its required local
attestation succeeds, its production status and every production launch attempt remain
unavailable.

| Platform | Required worker containment |
|----------|-----------------------------|
| Linux | Available only after a broker-only empty-root bubblewrap preflight proves isolated namespaces/environment, exact mounts, resource limits, and in-worker seccomp denial of process creation and execution. |
| macOS | Available on validated macOS 26 and 27 hosts with typed `DeprecatedBestEffort` assurance. The launcher descriptor-publishes a one-time image, unlinks it after authenticated Ready, gracefully shuts down and reaps the exact process, explicitly retires its lease/directory, and repeats the worker denial/readback plus guardian parent-death preflight. Other majors remain unavailable. |
| Windows | Available only after a cached minimal production attestation observes the LPAC/token shape, protocol handles, selected Job/mitigation state, closed protocol probe, fresh runtime, and clean shutdown for the same launcher used for real work. It does not establish filesystem, credential, network, actual-child, omitted-handle, or install-root denial. The hosted full canary/install-location gate is separate reference-runner evidence. |

The Linux launcher is a dedicated broker-only bubblewrap profile, not the general command
sandbox. It starts from an empty root, mounts only the exact worker executable and the exact
root-owned, non-group/other-writable regular system files already mapped into the parent runtime
(shared objects need not carry an executable mode bit), plus only the root-owned loader-visible
SONAME aliases that resolve to those same mapped files. Alias discovery scans a bounded set of
trusted runtime directories and fails closed on untrusted paths, enumeration errors, or file and
directory-entry ceilings; it never mounts a broad host library directory. The launcher creates private
proc/dev/tmp views, clears the environment, closes non-protocol descriptors, and requests user, PID,
network, IPC, UTS, and (where supported) cgroup namespaces while dropping every capability. After
the authenticated `Hello` and before `Ready`, the already-exec'd worker applies
validated address-space, CPU, descriptor, core, and file-size ceilings, disables process
dumpability, sets `no_new_privs`, and
installs a seccomp filter denying fork, vfork, clone, clone3, execve, execveat, socket, and
socketpair, along with namespace and mount mutation, plus cross-process inspection: ptrace,
process_vm_readv, process_vm_writev, kcmp, and pidfd_getfd (mini-agent-ym5ht). With
`--unshare-pid`, bubblewrap's init is PID 1 in the worker's namespace and is not under the worker's
filter, so on hosts with yama `ptrace_scope=0` an attach would otherwise let a compromised worker
fork/exec through it; the runtime probe requires `EPERM` from every denied number, including
`ptrace(PTRACE_ATTACH, getppid())`. On x86_64 a preceding BPF range guard denies
every syscall number carrying the x32 ABI bit, so alternate-ABI numbers cannot bypass the exact
deny set. The post-handshake evaluator therefore cannot create private or external network
listeners even inside its isolated network namespace. Any trusted-path, namespace, mount, limit,
`no_new_privs`, or seccomp failure emits no `Ready`; there is no unconfined retry. Availability is
cached only after an actual namespace/limit/seccomp preflight succeeds.

The ignored `linux_js_worker_containment` probe is the runtime evidence gate, and the ignored
`loaded_runtime_closure_keeps_loader_visible_soname_aliases` test separately proves that the
host closure retains a loader-visible shared-object alias. Both must run on a real
Linux host with trusted bubblewrap and must be listed explicitly before execution so a cfg error
cannot produce a zero-test success. macOS development can verify source ordering, owned teardown,
and fail-closed construction, but cannot claim this Linux runtime evidence. The real gate requires
an exact SIGXCPU outcome after an armed soft limit, a non-dumpable sacrificial SIGABRT child that
reports no core dump and leaves no artifact under `RLIMIT_CORE=0` (including on hosts whose
`core_pattern` pipes dumps to a handler), a malformed frame and explicit termination only after a
completed Hello/Ready handshake and valid contained `RunStep`,
and disappearance of the exact controlled sleeper PID/start-time after process-group teardown.

Containment availability and the real backend are probed before JS is advertised. An available
Linux or Windows worker denies process creation/exec. Validated macOS 26 and 27 report the weaker scoped
`DeprecatedBestEffort` assurance only after the complete live matrix below passes. A backend that
is absent, untrusted, misconfigured, unverifiable, or unable to apply every required restriction
makes JS unavailable.

### macOS standalone-CLI containment gate

The standalone macOS CLI reports available `Seatbelt` with typed `DeprecatedBestEffort` assurance
only on validated macOS 26 and 27 hosts after the complete live preflight passes. This boundary trusts the
parent-selected current executable and authenticated bootstrap, excludes hostile same-UID peer
processes, and treats request evaluation after authenticated Ready as untrusted. The earlier real
local probes on macOS 26 preserve the constraints that motivated the one-time-image transition:

- a deny-default profile without `process-exec` prevents `/usr/bin/sandbox-exec` from executing
  the initial worker image;
- allowing the exact initial image is not a one-time grant and remains usable for later exec; and
- macOS rejects applying a second, tighter Seatbelt profile after the first profile is active.

The ignored `macos_js_worker_containment` test pins those three facts; the
`macos-worker-containment-gate` CI job runs it with `--exact --ignored` on every macOS row and
requires exactly one pass (mini-agent-ym5ht), so a macOS change that invalidates them fails the gate.

macOS 15 remains an explicit CI probe target rather than a validated runtime major. The production
allowlist must not classify it as validated until that runner has produced the same real-backend
evidence. Both CI rows first prove that the target-gated test exists, so an unsupported target or
an accidentally compiled-out test cannot pass as a zero-test success.
macOS 26 is allowlisted after the exact installed production binary emitted
`MACOS_CONTAINMENT_MATRIX_V1=passed` on macOS 26.5.2 for the complete worker denial/readback,
one-time-image lifecycle, and guardian parent-death matrix. Availability is still recomputed by
that same preflight, so a rejected profile or failed control returns typed unavailable.

**macOS 27 allowlisted (`mini-agent-srs86`; amendment 2026-12-05).** The installed 1.12.0
production binary emitted `MACOS_CONTAINMENT_MATRIX_V1=passed` on macOS 27.2.1 (build 26B131,
Apple silicon) with isolated application roots, and the ignored `macos_js_worker_containment` test
and the named-FIFO regression passed on the same host without skipping. This is local developer-host
evidence: CI has no macOS 27 row, so a later 27.x change is caught by the per-host live preflight and
not by a hosted gate. The containment checklist, profile and assurance level are unchanged.
The parent-side stage tokens (`MACOS_CONTAINMENT_MATRIX_FAILED=<stage>`,
`MACOS_PARENT_DEATH_FAILED=<stage>` and the relayed worker `MACOS_CONTAINMENT_PROBE_FAILED=<code>`)
reach stderr only in the hosted production-binary matrix (`MINI_AGENT_INTERNAL_MACOS_HOSTED_LIFECYCLE`)
or when `MINI_AGENT_CONTAINMENT_EVIDENCE=1` is set; ordinary startup (`--print-config`, `-p`, the
TUI) records them as `tracing` debug events and folds one human sentence per stage (for example
"could not launch the worker (nested sandbox?)") into the typed unavailable reason. This is a
reporting change only: the availability decision is unchanged.

**Closed hosted-probe phase diagnostics (`mini-agent-06mn8`; amendment 2026-11-06).** A
first-generation attestation failure without a recognized worker `MACOS_CONTAINMENT_PROBE_FAILED`
code previously reported only the `bootstrap` fallback, because the parent's Hello/Ready/attestation/
shutdown exchange labelled only `ready_read`, `image_unlink` and `attestation_read`. Every owning
step of that exchange now reports one fixed parent label `MACOS_CONTAINMENT_MATRIX_FAILED=<phase>`
with `<phase>` in the closed set `hello_protocol`, `hello_write`, `hello_flush`, `ready_read`,
`ready_protocol`, `ready_frame`, `image_unlink`, `probe_protocol`, `probe_write`, `probe_flush`,
`attestation_read`, `attestation_protocol`, `attestation_result`, `shutdown_protocol`,
`shutdown_write`, `shutdown_flush`, `shutdown_wait`, `shutdown_exit` and `shutdown_timeout`. I/O
phases add `MACOS_CONTAINMENT_MATRIX_IO_CLASS=<class>`, derived only from `io::ErrorKind`
(`broken_pipe`, `unexpected_eof`, `timed_out`, `would_block`, `interrupted`, `permission_denied`,
`not_found`, `invalid_data`, `invalid_input`, `connection_reset`, `encode` for a frame that failed
before I/O, otherwise `other`). The parent then classifies the guardian root before its own
teardown as `MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=<class>`: `exited_success`, `exited_failure`
(code 1), `exited_sysexits` (64–78), `exited_other`, `signal_kill`, `signal_term`, `signal_abort`,
`signal_segv`, `signal_bus`, `signal_cpu_limit`, `signal_other`, `running` (not yet reaped when
observed; the parent then terminates it) or `unavailable`. The existing `bootstrap` fallback and
`worker_attestation` stage token follow unchanged. A hosted-matrix error that reaches
`maybe_run_hosted_lifecycle` without any stage token reports
`MACOS_CONTAINMENT_MATRIX_FAILED=unclassified` plus its I/O class. All labels are static strings:
no worker byte, path, token, configuration or error `Display` text is printed; parent labels are
not in the worker-relayable code list, so worker stderr cannot forge them; the public static
error messages, the exact `MACOS_CONTAINMENT_MATRIX_V1=passed` stdout record, timeouts and the
fail-closed availability decision are unchanged, and no retry is added. This is observability for
the unexplained macOS 15 bootstrap failure (`mini-agent-1fvhp`), not a repair of it.

The production launcher closes that scoped transition with a fresh one-time pathname. The public
`sandbox_init` API remains deprecated and the assurance therefore remains explicitly
`DeprecatedBestEffort`.

The production publisher creates an unguessable
`0700` directory under a caller-supplied private root using descriptor-relative operations, then
atomically creates a distinct single-link image from the pinned trusted source with Darwin
`fclonefileat(..., CLONE_NOOWNERCOPY)`. The APFS copy-on-write path avoids rewriting and durably
flushing the complete executable for every worker generation. If the pinned executable is on a
different or non-cloning volume, only `EXDEV` or `ENOTSUP` selects the descriptor-relative,
exclusive private-copy path; every other clone error fails closed. Mutable-source publication
independently reads the pinned source digest on a cache miss. A bounded persistent record may
supply only an **expected digest**, selected by the exact path hash and live descriptor's device,
inode, size, mtime and ctime (including nanoseconds). Those metadata are lookup/rejection checks,
not content proof. On every hit the newly sealed private image is still independently hashed and
must equal that expectation **before any guardian executes**. A forged/stale expectation mismatch
cleans up and fails closed; it cannot reach trusted launch or turn into admitted bytes. The
source-evidence type distinguishes an independent source read, persistent expectation, and
previously admitted anonymous source. The last follows the retained selection contract below.
The publisher verifies source and destination metadata and distinct inodes,
changes the image to `0500`, and retains close-on-exec descriptors so cleanup and unlink remain
bound to the proven directory and inode. The destination must not exist, and a clone, reopen, ACL,
metadata, permission, synchronization, or hash failure cleans up or fails closed. Under the
approved scoped 2A boundary, the
parent-selected current executable and authenticated bootstrap are trusted; production therefore
uses that exact descriptor/metadata/SHA-256 proof and does not claim Security.framework identity as
an additional control. The stricter static-code test slice asks
Security.framework for the candidate CDHash set, constructs an exact CDHash requirement, and only
returns that identity after strict all-architecture validation succeeds. It checks the retained
descriptor, pathname metadata, and retained-descriptor SHA-256 both before and after the path-based
framework calls. The untrusted framework dictionary value is dynamically verified as an array of
one to eight distinct, exact 20-byte data values before any typed access; the generated requirement
is capped at 512 bytes before parsing. Candidate signing information is never accepted after a
validation failure.

After source proof and metadata validation, the publisher seals the destination to `0500`,
closes its writable descriptor, reopens it read-only, and validates ownership, ACLs, single-link
identity and distinct inode. The full destination hash and final pre-exec identity checks finish
before that image starts as the trusted guardian. This supersedes the 2026-09-09 hash/startup overlap:
source proof alone cannot authorize executing a new clone as the unconfined guardian. A pending guardian
guard owns the child and heartbeat inside the publication operation: any subsequent proof failure
kills the process group and reaps the guardian before publication cleanup. Only a successful full proof hands
the child and protocol pipes to the supervisor, so no bootstrap challenge, authenticated Ready,
request, or brokered effect can precede proof completion. Ready-time descriptor revalidation,
rehashing and unlink remain unchanged.

**Concurrent preflights (`mini-agent-c4afh`; amendment 2026-12-05).** Parallel sessions share one
per-user publication root. The one-time image prepare waits for the root publication lock with a
bounded timeout (10 s, 5 ms polling, no other lock held) and then fails closed with a
`TimedOut` "publication root remained busy" error instead of failing on the first busy attempt.
The stale sweep treats a candidate that disappears between the root listing and its open or
unlink (`NotFound`, removed by a guardian or another sweep) as already cleaned and counts it
as vanished; every identity, ACL, mode, close-on-exec and unrecognized-entry check stays
fail-closed.

**Persistent source-digest expectation (`mini-agent-i7ro6.5`; amendment 2026-10-15).**
The single versioned digest record is at most 4 KiB in the existing private application-data
publication root. All reads and writes use that retained directory descriptor and its existing
publication lock. The record must be current-user owned, private 0600, regular, singly linked,
close-on-exec and free of extended ACLs; no-follow/nonblocking opens reject aliases and special
files. Malformed, oversized, unknown-version or insecure records are skipped unchanged. Only a
fresh independent source read that matches the newly hashed image may update a valid record or
create an absent one. The bounded descriptor update is synced under the same lock; interruption
can leave an ignored hint, never availability or a worker handle. No record deserializes a
`RetainedWorkerSource`, invocation grant or `Available` status. Every new parent still performs the
complete live containment matrix, and authenticated Ready still independently rehashes/unlinks
that generation. The source cache saves one source read across process starts; it never caches
containment attestation or replaces either generation image proof.
Opted-in containment evidence reports only the closed source-evidence token
`MACOS_SOURCE_DIGEST_EXPECTATION_V1=source_read` or `matched_image`; it exposes no path,
lookup key, digest or executable bytes. Normal operation keeps this in debug tracing.

**macOS preflight launch count (`mini-agent-rnleg`; decision 2026-10-19).** The preflight keeps both
full one-time-image launches (worker matrix and guardian parent-death canary) and the parent-side and
child-side image hashes. The platform table requires the macOS launcher to repeat "the worker
denial/readback plus guardian parent-death preflight", and every generation used by that matrix must
prove the same full content digest, with authenticated Ready independently rehashing. No redundant
launch or hash is removed on performance grounds. The parent-death canary is started as soon as
the first generation's publication (and its root lock) is complete, so it overlaps that generation's
authenticated-Ready proof instead of following it; it reuses the persisted source-digest expectation
the first launch just wrote, owns a separate set of probe sentinels, and must still report the same
full image digest as the first generation. Each generation is a distinct clone, so image digests are
never shared between launches. If the first generation fails, the canary is still joined and its own
cleanup runs before the preflight reports the first generation's error.

**Retained executable selection (`mini-agent-i7ro6.86`; amendment 2026-10-15).**
A process retains the first generation's already-proven image only after its authenticated Ready
rehash, identity-bound unlink, and complete successful native containment preflight, including
parent-death cleanup and final sentinel checks. Every generation used by that matrix proves the
same full content digest; the trusted parent-death helper's bounded, exactly parsed record carries
its own post-Ready image digest. A source change between matrix cases refuses cache commitment
even if its size or timestamps match or it is later restored. Failed or incomplete preflight drops
the pending candidate. Mutable pathname sources and executables above the retention cap continue
through the fresh path publisher and its expected-digest rule above.

Such selection fixes the executable bytes for the parent lifetime; executable updates require a
parent restart. It is not transparent pathname refresh. The retained object must be an opaque,
nonserializable, parent-owned read-only close-on-exec descriptor with no pathname, writable alias,
extended ACL or remaining link. At most one object, capped at 512 MiB, may be retained; larger
executables continue through the non-retained publisher. Descriptor identity and flags can reject a
changed object, but metadata never authorizes replacement bytes. The approved scoped threat model
still trusts the parent and OS and excludes hostile same-UID peers; this ownership guarantee is
not a Darwin kernel write seal or a Security.framework identity claim.

Each subsequent generation must still receive a fresh private directory, lease and distinct image
inode. Its full image hash and identity checks must finish before that generation's image executes
as the unconfined trusted guardian; reduced hashing/startup overlap is an explicit cost of this
choice. The existing post-spawn failure guard, authenticated Ready image rehash/unlink, cancellation,
group reaping and publication retirement remain required. Copy fallback must use positional reads
or serialize shared descriptor offsets. No retained descriptor or cached availability may reach a
worker, and no capability is advertised before this process's complete containment attestation.
This optimization can save repeated source hashing within one parent, not cross-process cold
startup. The reviewed design and source/native acceptance are recorded in
`docs/reviews/2026-10-15-retained-worker-image-proposal.json` and
`docs/reviews/2026-10-15-retained-worker-image-integration.json`.

Unit tests cover source/root rejection, exclusive copy-on-write cloning, secure cross-volume copy,
source/image mutation independence, publication permissions and identity, descriptor flags,
pre-proof startup ordering, child reaping on digest mismatch and missing pipes,
replacement detection, unlink refusal when an unexpected directory entry exists, and rejection of
tampered or malformed executables. Positive source/copy and distinct-system-image identity probes
exist but are ignored unless explicitly selected because macOS 26.5.2 on the development host
returns `CSSMERR_TP_NOT_TRUSTED` for pristine Apple system binaries, including `/bin/ls`, even with
an exact CDHash requirement. This is fail-closed evidence for that stricter test slice, not a
production signature claim and not permission to weaken a future boundary that does claim
Security.framework identity. The ordinary construction tests do not claim real-backend evidence. A separate explicitly
selected installed-binary test exercises the complete native matrix, fresh retained-source
generations, retirement/recovery, and a source-byte change between matrix cases; it requires a
same-source production binary and isolated private fixture roots.

A separate macOS-only module performs bounded crash-stale cleanup before publication. It validates
a private root, serializes sweeps by applying
an advisory `flock` directly to the validated, retained root directory descriptor without creating
a lock artifact, recognizes only canonical UUID publication directories, and uses a nonblocking
per-directory lease `flock` to skip live owners. Enumeration, candidate count, per-candidate
entries, and minimum age are bounded before any deletion. Only empty, lease-only, and
lease-plus-image (`0600` partial or `0500` sealed) states are recoverable; malformed names,
unexpected entries, metadata or ACL violations, hard links, and identity replacements fail closed.
The tests retain descriptors through identity revalidation, fsync removals, inject image and
directory replacements before the final revalidation, and exercise crash-state reclassification
and idempotence. They do not close the same-UID window between that validation and the final name
resolution by `unlinkat`; hostile same-UID peers are outside the approved scoped threat model.

Protocol v2 authenticates `WorkerReady` with a per-launch challenge. `WorkerChild` owns the exact
publication and lease, then unlinks and fsyncs the descriptor-proven image after that acknowledgement
and before sequence 2. Teardown removes the lease and directory. A trusted-current-binary guardian
owns the dedicated process group; parent-heartbeat EOF kills the group. After reaping its contained
worker, the guardian sends a private one-byte reap notification; the parent's nonblocking process poll
acknowledges normal monitor release. The guardian joins that monitor before exiting, so worker
EOF cannot race past parent-death sentinel cleanup and whole-group termination. Exact guardian
reap still precedes publication retirement. The worker never inherits this duplex heartbeat.
The pre-exec boundary clears the environment and installs the guardian heartbeat. Immediately after
the trusted guardian exec,
before it starts a thread or launches the untrusted worker, the guardian closes every inherited
descriptor except protocol streams and the heartbeat and installs a 40 GiB virtual-address-space
ceiling, 35-second CPU, 64-descriptor, zero-core, and 1 MiB file-size limits. Darwin maps roughly
40 GiB of dyld shared-cache address space without making it resident, so smaller `RLIMIT_AS` values
are rejected on macOS 26; QuickJS retains its independent 64 MiB allocator cap. The deny-default
profile permits process execution only for the exact one-time image and denies network by omission.

The production-path lifecycle probe uses authenticated Ready, exact-image unlink, graceful
`Shutdown`, exact process reap, and fallible lease/directory retirement. Retirement propagates
unlink, `rmdir`, and directory/root `fsync` failures through ordinary supervisor teardown; `Drop`
is only last-resort cleanup and cannot turn a failed explicit retirement into availability.
Authenticated Ready alone is not containment evidence. The delivered non-libtest production-binary
matrix sends a typed post-unlink probe and emits one fixed source-free pass record only after the
contained worker attests workspace, skill-store, and credential sentinel read/write denial;
IPv4/IPv6 TCP and UDP denial; fork, alternate-exec, original-image, one-time-image, and `/dev/fd`
re-exec denial with exact error classes; the complete bounded pre-limit descriptor range;
resource-limit readback; and dedicated guardian process-group ownership. The parent additionally
requires graceful shutdown/reap/retirement, sentinel integrity, guardian parent-death whole-group
disappearance, and controlled one-day-policy stale recovery with the exact canary-owned publication
identity removed. Concurrent mini-agent publications are not misclassified as canary orphans.
The cached status path and hosted marker call the same full preflight. Only macOS 26 and 27 are currently
allowlisted; no other major is enabled until that matrix passes there. Enclosing sandboxes that
reject nested `sandbox-exec` remain a fail-closed environment-blocked observation. Every failure
remains typed unavailable; there is no uncontained fallback.

The Windows delivery gate is mandatory: an LPAC worker must load from every supported install
location and start with only the protocol handles. Failure for a location leaves Windows JS
disabled there. A restricted-token worker, unsafe broad ACL change, or unconfined fallback is
forbidden.

### Windows image-loading feasibility gate

The A03 research spike provides a Windows-only ignored real-backend test named
`windows_lpac_can_load_current_exe_with_only_protocol_handles`. Its containment matrix copies the
full-probe-capable Cargo-built libtest harness into each of the three supported destination
classes: Cargo build, Cargo install, and a user archive under `%LOCALAPPDATA%`. Every one of those
three rows runs the same token, capability, console, Job, handle, and workspace-denial readiness
probe. The source location and destination location are validated independently, so the archive
row correctly treats its harness source as Cargo build while requiring its copy to classify as a
user archive.

A real binary produced by `cargo install --locked --no-default-features --features js --path .
--debug` supplies two additional, explicitly narrower image-loading rows: a disposable copy
under the active Cargo home and another under the user-archive root. Those rows execute
`--version` and prove only that `CreateProcessW` accepts the production image with the requested
attribute list and that the image reaches its version path. They do not prove the resulting token,
capability, console, handle, sentinel, or other child-side containment assertions and are never
reported as doing so. `MINI_AGENT_LPAC_CARGO_INSTALL_EXE` must name that installed binary. A
missing variable, a source outside the active Cargo home, or any omitted or failed row fails the
whole gate.

For every row the gate makes a private disposable copy within that row's real location class and
changes only the copy. It rejects NULL DACLs; inherited-deny ambiguity; broad executable access
for Everyone, Authenticated Users, Builtin Users, `ALL APPLICATION PACKAGES`, or `ALL RESTRICTED
APPLICATION PACKAGES`; and write, modify, ACL, ownership, or delete authority held by any
untrusted principal. It maps generic file rights before evaluation, rejects generic or specific
read/execute grants to every unexpected principal, counts every package-SID allow ACE, and
requires exactly one package allow ACE whose mapped mask is exactly non-inheriting read/execute.
It then checks effective access and holds the executable open without share-write or share-delete
until `CreateProcessW` returns. It never restores a stale whole DACL. Every ancestor through the
classified trust root must be local, fixed-drive,
non-reparse, non-NULL-DACL, and protected from other-principal mutation or deletion. UNC, remote,
protected machine-wide, and unknown roots fail closed.

The launch creates or derives one stable zero-capability AppContainer profile, opts out of `ALL
APPLICATION PACKAGES` for LPAC, uses `DETACHED_PROCESS`, supplies an exact three-handle anonymous
protocol/diagnostic list, and assigns an unnamed kill-on-close, single-process Job through the
creation-time attribute list. The parent verifies membership in that exact Job. The harness child
must verify `TokenIsAppContainer`, effective LPAC semantics that disregard
`ALL APPLICATION PACKAGES`, zero token capabilities,
no console window or `CONIN$`/`CONOUT$`, the three distinct standard protocol handles, rejection of
an inheritable canary omitted from `HANDLE_LIST`, and access denial for a parent-created workspace
sentinel before emitting its fixed readiness frame. Profile and disposable-artifact cleanup errors
are part of the gate result rather than silently treated as success.

The test-only `src/sandbox/worker/artifact_cleanup.rs` retries Windows sharing and lock violations
for private disposable-artifact deletion after the probe's worker has exited. One two-second
deadline covers file and directory cleanup and the final `Drop` attempt. Other errors fail
immediately, and persistent contention still fails the gate; cleanup never changes permissions
or recursively removes unexpected contents. Already-removed paths are accepted so a partial
cleanup can resume. Portable tests cover retry classification, the expired deadline, and partial
progress; a native Windows fixture holds a handle that denies delete sharing until it is released.

Windows handle inheritance is process-global state. The LPAC launcher and every production
standard-library, Tokio, or reviewed third-party process terminal in mini-agent use one crate-wide
creation lock. LPAC acquires it before the first handle is made inheritable and releases it only
after every intended child endpoint and excluded canary has had its inherit bit cleared or its
handle closed. Spawn/status command helpers acquire the same outer lock before entering Rust's
private Windows creation lock and release it immediately after synchronous spawn. The
standard-library output helper is the one synchronous exception: because
`Command` does not expose its stdio configuration for a faithful spawn-only reimplementation, it
holds the lock while `Command::output` completes, preserving explicit stdio and builder reuse. No
guard crosses an async suspension, and async/await/closure-deferred terminals cannot claim lexical
guard dominance; macro-contained raw terminals are likewise non-dominant because expansion can
defer execution. Inheritable-handle owners also clear their bit during drop on
every error path before the earlier-acquired lock guard is released. The checked subprocess
inventory recursively resolves parsed imports, type aliases, and local-module re-exports alongside
full-source tokens, treats glob imports and out-of-line modules as opaque, and inventories associated
terminal function-item references after normalizing raw identifiers. Terminal method identifiers in
macro inputs and locally defined `macro_rules!` bodies fail closed unless an exact inventory
identity proves the site non-process. The identity binds source path and occurrence to SHA-256 of the
unambiguously framed full macro-context chain. Each invocation structurally encodes exact path tokens
(including root qualification and raw identifier spelling), punctuation character and spacing,
token-tree kind, nested delimiter, and literal spelling without reconstructing a path or stringifying
the token stream. A matching terminal line, inner invocation, or macro name alone grants nothing;
macro-controlled terminals cannot inherit lexical guard dominance. It rejects
multiline, qualified-angle or renamed UFCS, and
ambiguous Windows-capable production terminals that bypass this boundary. A dedicated exact
multiset inventory for the creation helper itself requires
every raw standard-library, Tokio, and RMCP terminal to remain dominated by a retained crate guard.
Any future raw or third-party Windows launcher is inside the same boundary and must reuse it.

On a standard-user Windows checkout, prepare and run the complete gate with:

```powershell
cargo install --locked --no-default-features --features js --path . --debug
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$env:MINI_AGENT_LPAC_CARGO_INSTALL_EXE = Join-Path $cargoHome 'bin\mini-agent.exe'
cargo test --locked --no-default-features --features js windows_lpac_can_load_current_exe_with_only_protocol_handles -- --ignored --nocapture --exact
```

This feasibility test is a manual research gate and is not run by any CI job. The runtime
evidence CI relies on is the production containment probe `windows_js_worker_containment`
described below, which runs on the `windows-worker-containment-gate` job. When the feasibility
test was briefly wired into that job (mini-agent-6ap52) its first row failed on the hosted runner
with `ERROR_ENVVAR_NOT_FOUND` (os error 203) from `CreateProcessW`: the matrix built its own child
environment containing only `SystemRoot`, while the production launcher that passes on the same
runner also supplies the AppContainer profile's `LOCALAPPDATA`, `TEMP` and `TMP`, which a custom
environment block otherwise suppresses. Both launchers now build those loader and profile entries
through one shared helper (mini-agent-6kdk2; a portable source-contract test pins the reuse). The
fix has not yet been observed on a hosted runner, so the test stays ignored until a manual Windows
run of the command above passes; only then may a CI job run it again.

Construction of the production LPAC policy and attribute list is not runtime evidence: it cannot
prove that Windows accepts the combined token, Job, mitigation, handle, console, and executable
controls or that the resulting child observes them. Before advertising availability, the trusted
parent therefore performs one minimal sacrificial production attestation through the same raw
launcher, executable image, authenticated protocol, LPAC token, exact handle list, mitigation
attributes, and creation-time Job policy used by a real request. One process-wide `OnceLock` owns
the first status query and caches its result permanently. The parent verifies exact Job membership,
active-process limit one, 256 MiB per-process memory, CPU/UI/kill-on-close limits, selected
mitigations, and the queryable child-process restriction. After authenticated `Hello`/`Ready`, it
sends the closed connection-scoped `ContainmentProbe`; the child reports only `Passed` after
self-checking AppContainer plus less-privileged token state, zero capability groups, three distinct
valid pipe standard handles, and no console, window, or device authority. The parent then requires
`6 * 7` to evaluate to `42`, performs the closed shutdown, and requires successful exit. Any
failure or timeout becomes the fixed source-free unavailable reason `Windows LPAC production
runtime preflight failed`, optionally followed by `: ` and the trusted parent's own gate detail
(for example the helper exit code and Job process count). That detail is control-character
sanitized and bounded to 512 characters; it is never derived from worker output, JavaScript
source, or diagnostics. Later public launch never retries under a weaker token or an uncontained
launcher.

The caller's five-second wait starts before profile/ACL preparation and the global creation-lock
wait. The launcher propagates that absolute deadline and checks it immediately after acquiring the
creation lock and again immediately before `CreateProcessW`, so a lock released after caller
timeout cannot authorize a new launch. The preflight calls the raw launcher directly rather than
public launch/status or supervisor paths, and production never uses the executable overrides or
protocol children available to tests.

This bounded local attestation is the production availability decision, not evidence for
filesystem, credential, network, actual child-spawn, omitted-handle, or install-root denial. Those
ambient canaries belong only to the full hosted gate below and are intentionally absent from an
ordinary worker environment. LPAC is a token boundary, not a filesystem namespace: host objects
whose ACLs grant effective access to the stable AppContainer package identity can remain visible.
The broader hosted canaries record denial observations on the configured reference runner; they
do not prove that every Windows host has identical ACL visibility. While the
attestation is unavailable, normal launch returns a typed unavailable error and starts no
production worker. LPAC worker containment also does not satisfy the separate general-command
sandbox required by parent-brokered JS `spawn`.

The potentially blocking Windows creation call runs in a fixed-function helper process placed in a
kill-on-close supervisor Job at creation time. The parent enforces a five-second run deadline and a
one-second whole-tree cleanup ceiling before publishing the process-local cached result. The same
cross-process ACL transaction used by the general AppContainer sandbox is held by the parent while
the killable helper performs executable preparation and worker creation. On failure, the parent
restores the exact prior DACL before releasing that transaction. Timeout terminates and reaps the
helper and every worker descendant; no detached thread or late success can outlive the cached
fail-closed decision.

### Windows production containment and install-location gate

The production launcher constructs a zero-capability LPAC process with the exact protocol handle
list, child-process restriction, compatible mitigations, and creation-time Job limits. The cached
minimal attestation above is necessary for runtime availability. The ignored real-backend test
`windows_js_worker_containment` is the broader release gate and uses the same production launcher
to record denial-canary, supported-install-location, and lifecycle observations on the hosted
reference runner.

Evaluating Windows containment status during ordinary agent startup performs
production preflight only when the `js` tool is eligible. Global tool suppression and allowlists
that omit `js` must not call the probe or initialize skill discovery. `--print-config` displays
static eligibility as `not probed`/`not attested` without starting a worker or advertising worker
capabilities. `--js-runtime-check` explicitly runs the installed worker through containment and
evaluates a pure expression, requiring its closed `JS runtime check: PASS (2)` witness. An eligible preflight creates
or reuses a stable AppContainer profile and, for a
supported current executable owned by the user, may add the package SID's exact read/execute ACE
to the installed executable. The production profile and committed ACE persist after process exit.
There is no automatic profile deletion, ACL rollback, explicit consent prompt, or cleanup command;
protected, other-user-owned, remote, reparse-point, and unsupported executable locations are
rejected instead of mutated. Explicitly probing status can therefore mutate supported Windows host
state even when no user JavaScript request is run.

The A27 test must observe all of the following on its hosted reference runner before emitting its
fixed, source-free pass frame:

- the child cannot read or write a workspace sentinel or a separately rooted skill-database
  sentinel and receives none of the parent's credential environment;
- zero-capability LPAC denies loopback TCP/UDP access and the creation-time child-process policy
  denies a second process;
- the three standard protocol handles are distinct anonymous pipes, while inheritable file and
  socket canaries omitted from `HANDLE_LIST` are invalid in the child;
- the process belongs to the exact creation-time Job, that Job reports active-process limit one,
  256 MiB per-process memory, the reviewed CPU-time ceiling, kill-on-close, and all UI
  restrictions, and closing it terminates and reaps the worker;
- the effective mitigation policy contains every queryable reviewed A26 mitigation and no
  unproved Win32k or dynamic-code prohibition. Heap-corruption termination remains a mandatory
  creation-time policy bit, but Windows exposes no post-creation query for that legacy bit, so the
  gate does not represent it as separately observed runtime state;
- a complete authenticated worker protocol exchange reaches `Ready` and evaluates a trivial
  request through a fresh runtime; and
- creation succeeds when the test parent is already in a compatible Job; when it is not, the probe
  first enters a private compatible outer Job. If Windows cannot apply the required nested
  creation-time Job list, the gate fails closed and worker status remains unavailable.

The install matrix uses the exact debug artifact produced by
`cargo install --locked --path . --debug --no-default-features --features js`. Cargo installation
and extracted-archive cases must include spaces and non-ASCII path components. Cargo-home and
user-owned local archive locations are only supported after the full matrix passes. A copy under a
protected machine-wide root is a mandatory negative control: the launcher must report the
location unsupported and must not add or widen an ACL. UNC, remote, reparse, other-user-owned, and
unknown roots remain unsupported.

After an administrator has staged an unchanged negative-control copy beneath `%ProgramFiles%`, a
standard user runs the complete A27 gate. When the test host is not already in a Job, the probe
first assigns itself to a private compatible outer Job so the production child exercises nested
creation-time Job assignment:

```powershell
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$env:CARGO_HOME = $cargoHome
$env:MINI_AGENT_LPAC_CARGO_INSTALL_EXE = Join-Path $cargoHome 'bin\mini-agent.exe'
$env:MINI_AGENT_LPAC_PROTECTED_EXE = 'C:\Program Files\mini-agent-a27-gate\mini-agent.exe'
cargo test --locked --no-default-features --features js windows_js_worker_containment -- --ignored --nocapture --test-threads=1
```

The user running the test must not own or be able to modify the protected copy or delete it through
its parent. The gate verifies owner and effective current-user rights, confirms that a write handle
is access-denied, snapshots the file owner and DACL before and after the rejected preparation, and
then exercises only private disposable copies for the supported user-owned rows.

The `windows-worker-containment-gate` CI job first lists tests and requires exactly one target-gated
`windows_js_worker_containment` test plus at least one `worker_runtime` test, so a cfg mistake or
filter drift cannot pass by running zero tests. It installs beneath a path containing spaces and
Unicode, prepares the protected-location negative control, runs the ignored real probe, exercises
the worker runtime, and invokes the installed binary's `--print-config`. Its separate standard-user
lane also installs the binary, validates its static `--print-config` report, and requires that
identity's explicit `--js-runtime-check` to exit successfully with the exact closed pass witness
before retaining both native resource measurements and the full containment marker checks.
The hosted-administrator negative control likewise validates static configuration, then requires
the explicit self-check to fail with the closed containment-unavailable diagnostic. Raw standard-user output is
deleted rather than archived.
CI run 31319107422 records the cached production attestation, full canary, supported user-owned
install locations, protected-location negative control, and the then-probing standard-user
`--print-config` result. Current gates separate configuration display from explicit runtime proof.
Hosted reference-runner evidence does not prove every current host has identical ACL visibility.
No restricted-token or unconfined fallback is allowed, and this gate does not satisfy the separate
general-command sandbox, whose own native gate passed independently in the same run.

## Failure semantics

The synchronous permission-bridge timeout control retains an unanswered request
and advances a per-bridge, test-only clock past that request's actual deadline.
It requires `TimedOut`, request cancellation, and closure of the response receiver.
A scoped thread is cancelled and joined even when readiness or outcome assertions
fail. A separate generous hang guard detects a lost timeout path; elapsed host
time is not an acceptance criterion. Production waits still use `Instant::now()`
and the existing cancellation polling interval.

Protocol-read timeout, pending-permission timeout, explicit cancellation, caller-drop, and crash regressions
share one owned interruption fixture. The read case observes the actual parent
reader after the invocation frame is written, then advances its timer and
requires `TimedOut`. The permission case waits for a held effect, observes
cancellation after advancing the timer, releases the effect to finish its drain,
and requires `PermissionPromptTimedOut`. The caller-drop case drops the actual
invocation future and checks effect destruction and cancellation. The explicit
cancellation case keeps its effect uncooperative, verifies cancellation before
destruction, then advances past the two-second service drain while the invocation
deadline remains unexpired. It requires `EffectOutcomeUnknown` from reconciliation
without releasing the effect. Each case reaps the old worker before fresh-clock
recovery launches one replacement with a greater generation identifier.
The crash case sends a libtest-only trigger through an owned input clone only
after the held effect starts. The scripted worker exits with code 75; a test-only
observer captures the native status during classification, so a protocol error
or cleanup-induced exit cannot satisfy the crash assertion. The parent requires
`Transport`, effect destruction, and cancellation without releasing the effect.
Unconditional cleanup settles the supervisor and shared native launch owner;
failure controls cover common pending-effect, uncooperative cancellation-drain, and recovered
states once, plus distinct blocked-read, explicit-drop, and pre/post-crash-trigger
exits. Cleanup closes any retained trigger input before acceptance; the launch
owner also closes it on unwinding. The read and exit observers and crash trigger
exist only in tests and do not alter the production worker protocol.

Every production failure uses a closed sanitized diagnostic contract. `class` is one of `syntax`,
`javascript_exception`, `promise_rejection`, `host`, `permission`, `validation`, `timeout`,
`cancelled`, `out_of_memory`, `pending_job_limit`, `protocol`, `containment`, `audit`, or
`internal`. `code` comes from a versioned parent/worker allow-list; a worker-provided unknown code
is a protocol fault. Optional corrective metadata is limited to closed, source-free `stage` and
`script_role` enums, the closed exception class `SyntaxError`, `TypeError`, `ReferenceError`,
`RangeError`, `InternalError`, or `other`, and a paired positive integer line/column validated
against the exact model script. Stored-skill and verifier diagnostics never carry positions. The
metadata contains no filename, function name, property/key name, target, ordinal, effect result,
or other source-derived string.

Verification infrastructure failures retain the parent-defined closed worker
reason, distinguishing containment, launch, transport, protocol, build identity,
prompt deadline, unknown effect outcome, stale generation, identity exhaustion,
and invalid blocking-runtime use. They remain infrastructure failures for
admission; the reason contains no worker exception text or operating-system error
payload. Parent watchdog expiry and cumulative native CPU exhaustion also remain
infrastructure failures rather than evidence against a skill's source.

Worker reuse is a parent-owned, deterministic decision. A successful value or void result and the
explicitly allowlisted `syntax`, `exception`, `effect_limit`, and `invalid_result` JavaScript
errors, and an accepted `result()` structured outcome (mini-agent-ym5ht), may leave the
contained process warm, but the worker still creates a fresh QuickJS `Runtime` for the next
request. Stack/job resource errors, internal errors, JavaScript timeout/OOM terminals, and
verification results containing a `resource_limit` or `internal` diagnostic poison the process
even though their terminal frames are well formed. A watchdog timeout, cancellation, malformed or
invalid-state frame, build/version mismatch, stale generation, unexpected verification effect,
transport failure, process exit/signal/panic, or shutdown fault also kills and reaps the complete
containment tree and erases all invocation grants before another request can launch. Warm
processes are retired after 256 completed requests or 15 minutes, whichever comes first. The age
deadline is enforced by an independent idle-retirement timer, so the parent reaps an expired idle
worker even when no later request arrives. Normal CLI completion and error exits invoke shared
supervisor shutdown; clean shutdown retires the idle process and a later request starts a fresh
generation.

A worker may flush a terminal response and exit before the parent consumes it. The parent
preserves complete step/verification results after a successful exit, then applies the usual
build, invocation, sequence, state, and closed-diagnostic validation. It never treats a dead
worker's effect request or Ready as actionable, and abnormal/resource exits still override result
frames. Authenticated protocol faults retain their closed classification even on abnormal exit.
When the exit poll wins over the pending pipe read, the parent drains that same read through
`src/extras/js/pipe.rs`. Native pipe readiness permits consuming buffered bytes without waiting
for a foreign writer to close an empty pipe. The frame-size cap bounds decoding, and cancellation
and the original invocation deadline bound scheduling; there is no additional scheduling grace
window that can discard a complete buffered terminal. Dropping the read signals its blocking
task to stop at the next readiness check. Unix uses polling; Windows peeks its exclusively owned
anonymous pipe with bounded idle backoff. An incomplete header or body remains a transport
failure. Observably exited workers cannot return to the idle pool.
`src/extras/js/tests/worker_exit.rs` forces both exit/read orderings and checks protocol validation,
abnormal/native CPU exits, delayed reader scheduling, cancellation, the invocation deadline,
and empty or incomplete frames with a foreign writer still open (mini-agent-02cp);
the skill identity/ABI boundary tests run without transport retries.

Verification terminals must also use the current loader version, return exactly the ordered case
identities sent by the parent, and agree with the conjunction of their per-case verdicts. Without
the skills feature, the expected list includes the implicit embedded cases before the explicit
request cases; skills requests enumerate all cases explicitly. The supervisor rejects mismatches
as protocol failures and retires the worker before any result reaches admission or another request
can reuse that generation. All report paths use this gate. Admission treats failures as
infrastructure outages, preserving the candidate identity for a later retry. The real-process verification contract matrix covers
missing, extra, duplicate, reordered, and unrelated cases, version skew, contradictory verdicts,
and recovery on a fresh generation.

An effect result is sized against the wire frame limit before its `EffectResponse` is sent. Effect
services bound their own results (file and discovery encoded budgets, spawn's escape-aware stream
cut above), so this is a backstop: an already-executed, already-audited effect whose response
would exceed 8 MiB is never reported as a worker protocol fault, which would read as a pre-effect
failure and invite replay. A possibly mutating effect (`write_file`, `fetch`, `spawn`,
`propose_skill`) is instead answered with `outcome_unknown` and follows the rules below; a
read-only effect is answered with the catchable closed `too_large` code and the invocation
continues. The durable audit completion already written for the effect is unchanged.

An unavailable audit prevents broker construction and therefore sends no request to a worker. An
effect whose durable completion is `outcome_unknown` immediately erases invocation authority,
closes that invocation in both protocol state machines, and forces process recycle without retry.
JavaScript cannot catch that error and dispatch another effect: a caught second call fails locally
inside the closing worker and never reaches the parent broker. Caller cancellation and the shared
absolute deadline signal the active parent effect and give it a separate bounded drain window
before authority is erased. That drain lets the service kill and reap an owned subprocess tree,
stop fetch work, hand off a bounded proposal waiter, and append the truthful durable completion. Protocol
continuation is never attempted after an interrupted effect; the worker is recycled and the next
invocation starts with fresh grants and process state.

Cancellation while waiting for the serialized worker lease, target normalization, or permission
`Ask` aborts before mutation and returns `cancelled` (or `timed_out`). Read cancellation is likewise
exact because it is non-mutating. A write cancelled before its mutation future is polled is exact;
after open/write dispatch, cancellation or deadline is `outcome_unknown` because atomic replacement
does not imply transactional rollback. The blocking atomic writer is drained; cancellation and the
final rename serialize through one publication gate, so cancellation returning proves a later
publication cannot begin. If the writer wins that atomic start decision, cancellation remains
bounded while the already-approved syscall may finish and the result stays `outcome_unknown`. JS
receives `spawn` authority only when the configured process sandbox
owns the complete descendant lifetime independently of process-group membership (currently the
Linux bwrap PID namespace and the attested Windows AppContainer backend; never macOS Seatbelt).
Elsewhere the authenticated run request marks spawn unavailable and the worker omits the `spawn`
global. Within the supported boundary, spawn
cancellation signals the command-specific token, kills the process group and containing namespace,
reaps the direct child, and then records `outcome_unknown` because the program may already have
changed external state. Fetch preserves its one outer wall-clock
deadline across permission, DNS, connect, response headers, and body; cancellation after HTTP
dispatch is ambiguous. These rules do not extend cancellation to MCP, LSP, or the general agent
loop and do not promise exactly-once execution.

If QuickJS cannot be classified without invoking exception-controlled accessors, the worker returns
the closed `other` exception class. A trusted bootstrap inspector captures engine intrinsics before
model or skill code runs, compares native error prototype identities, and parses only a bounded own
data `stack` value for the fixed model-script marker. The parent rejects unpaired, zero, non-model,
or out-of-bounds positions before rendering. Arbitrary exception `name`, message, stack, thrown
value, source line/snippet, cause, aggregate members, effect result, console-derived text, prompt,
argument, file/fetch content, and secret never cross the production worker protocol as a diagnostic
and never enter model output, stderr, logs, audit, telemetry, evaluation reports, or repair records.
The worker discards those values after deriving the closed class and validated source-free location.
Parent-generated fixed templates may render the stable code and safe metadata for correction, but
must not interpolate worker-controlled text.

The system fails closed at every trust boundary:

- unavailable or failed containment makes JS unavailable; production never retries in-process or
  uncontained;
- failed realm or Windows delivery gates block the affected implementation/status claims and do
  not select weaker designs;
- launch, handshake, version/build mismatch, malformed frame, state violation, worker crash, OOM,
  timeout, cancellation, or transport failure kills and reaps the worker group and returns one
  bounded typed failure;
- an unknown, expired, wrong-invocation, wrong-operation, or out-of-scope grant is denied without
  performing the requested effect;
- permission, target-narrowing, validation, deadline, output-limit, or pre-effect audit failure
  denies the effect;
- parent shutdown or a closed protocol pipe causes worker exit, while parent process control
  remains responsible for forced cleanup; and
- worker errors and diagnostics disclose no arbitrary message/stack, thrown value, source snippet,
  effect result, target, prompt, argument, content, environment, credential, or secret.

An external effect can complete immediately before the worker or transport fails. Such an outcome
is recorded as completed or ambiguous and returned without automatic retry. Phase 6 promises
neither exactly-once external effects nor rollback of an approved effect; it promises durable
pre-effect intent, bounded completion evidence, no automatic replay, and fresh state on the next
independent call.

Proposal cancellation is exact before queue dispatch and returns `cancelled`. After a proposal has
entered the bounded queue, cancellation returns `outcome_unknown` while a detached blocking waiter
drains the response; the broker durably reconciles that ambiguous outcome before recycling the
invocation. Callers must not replay that proposal automatically.

## Delivered amendments (2026-09-05)

Accepted by the [2026-09-05 harness design review](../plans/2026-09-05-001-harness-design-review.md).
Each item is additive under the canonical checklist above; none relaxes an invariant. Every named
bead is closed with its required regression tests, so all items are part of the delivered contract.

1. **Async evaluation of model script** (mini-agent-ml1u, delivered). The worker evaluates
   `mini-agent-model.js` as a strict async global script, so top-level `await` is accepted while
   verifier scripts retain their existing synchronous semantics. It unwraps QuickJS's one
   internal async-completion envelope through a trusted, pre-captured own-data descriptor lookup
   that never dispatches a model getter. This happens before the existing recursive promise
   settlement, preserving the last-expression result for both synchronous code and code that
   returns a promise. All jobs remain charged to the bounded pending-job drain and the pre-installed
   interrupt deadline. The effect globals stay synchronous; awaiting them is a no-op. The tool
   description and agent prompt state strict-mode semantics, fresh runtime state, top-level `await`,
   and synchronous host globals. The related limit-description coverage was delivered by
   mini-agent-7w1l and mini-agent-b7xb.
2. **Closed exception class and location** (mini-agent-m2kw, delivered). `Failure semantics` already allows
   a closed class and validated source-free location. The worker derives, from the caught
   exception, only the constructor name mapped onto a closed allow-list
   (`SyntaxError`, `TypeError`, `ReferenceError`, `RangeError`, `InternalError`, `other`) and the
   integer line/column of the model's own script, then discards the exception. Protocol v4
   reintroduces the position fields removed in v3. Stored-skill and verifier scripts never
   report positions. Messages, names outside the allow-list, stacks, and thrown values remain
   forbidden.
3. **Effect-count exhaustion** (mini-agent-12cr, delivered). Reaching `MAX_EFFECTS_PER_STEP` is a bounded
   step failure with closed code `effect_limit` that returns the console records collected so
   far; it is not a protocol fault and does not exit the worker. A worker that continues to
   dispatch effects after that failure is still a protocol fault.
4. **Read-only discovery effects** (mini-agent-w2lv, delivered). `list_dir(path)`, `glob(pattern)`, and
   `grep(pattern, options)` are typed read-only effects executed by the parent file service
   under the same invocation grant, workspace binding, Phase 2 prefix narrowing, session
   permission, and durable audit as `read_file`. They return bounded JSON (entries, paths,
   `{path, line, text}` matches) and never file contents beyond the matched line. They are
   available on every platform and do not depend on `spawn` authority.
   `list_dir` returns at most 1,000 direct entries; `glob` and `grep` visit at most 100,000 files
   and return at most 1,000 paths or matches. Each result is also capped at 256 KiB, patterns are
   capped at 8 KiB, grep decodes invalid UTF-8 lossily and does not search binary files (or UTF-16 files over 10 MiB, which need the whole file in memory) but counts them (and unreadable and lossily decoded files) in `skipped: {large, binary, non_utf8, unreadable}` instead of reporting a clean miss (mini-agent-azgi7); text files over 10 MiB are streamed line by line within the shared `search_max_bytes` budget, with `truncated` set when it ends the search (mini-agent-76a8r), and each matched line is truncated to
   500 characters around the match. A `truncated` boolean reports any result, byte, or traversal
   cap. Traversal is descriptor-bound, ignores symlinks and unsafe file kinds, honors ignore files,
   and checks the shared invocation cancellation/deadline between entries and file reads.
   Entries hidden by `read`/`js/read_file` or the effect's own path deny rules are omitted and
   denied directories pruned (mini-agent-c1o7m; see Capability broker).
4a. **Ranged line reads and pure helpers** (mini-agent-u9xgn, q4uvl, h0hgk). `read_lines(path, from,
   count?)` is the typed `read_lines` effect: a `read` capability effect narrowed, permission-checked
   (`js/read_file`, `js-read-roots`) and audited exactly like `read_file`, one effect per call. The
   parent streams the file instead of loading it: at most 64 MiB scanned, `count` <= 10,000, about
   1 MiB of text returned (then `eof=false`), lines cut at 64 KiB, `\r\n` stripped, no phantom line
   after a final newline; negative `from` returns the last N lines. `splitLines(text)` and
   `json_exact(text)` are effect-free worker-side helpers (`pure_helpers.js`); `json_exact` returns
   integers beyond +/-2^53 as BigInt because `JSON.parse` silently rounds them.
5. **Batched effects** (mini-agent-ae65, delivered). `read_files([paths])` is one effect request carrying one
   intent and one completion record, while every path is narrowed, permission-checked, and bounded
   before any content is read. It accepts 1–256 paths with at most 1 MiB aggregate path text and
   returns ordered contents capped at 6 MiB after JSON encoding. A single denied path fails the
   batch closed before any read. Audit records within one step may be group-committed as long as
   intent still precedes the first byte of the effect. Implemented (mini-agent-vb5vw.66): completion
   appends no longer sync; N effects cost N intent syncs plus one terminal flush. A completion lost to
   a crash before its sync leaves the intent active, which recovery records as `outcome_unknown`.
6. **Closed denial codes** (mini-agent-dr93, delivered). `EffectErrorCode` gains `not_found`,
   `is_directory`, `denied`, and `too_large`. Codes are chosen by the parent from its own
   observations and remain free of target text. A host global throws a plain `Error` with the
   bounded message `<effect>: <code>` and an own `.code` property, so model code can branch on the
   code without parsing QuickJS conversion diagnostics.
7. **Permission-wait rendering** (mini-agent-osaj, delivered). When the shared deadline expires while a
   permission `Ask` is pending, the parent renders the closed message `permission prompt not
   answered within the 30s budget; do not retry without a new user decision` instead of the
   compute-timeout template. The deadline itself is unchanged, and the message contains neither
   the permission target nor user-interface data.
8. **Typed result and scratch store** (mini-agent-yl18, delivered). Model-authored steps receive three
   synchronous globals; stored skills receive none of them. `result(value)` strict-clones `value`
   through the captured descriptor-only JSON gate and sends the encoded JSON in a typed terminal
   effect. The parent rejects invalid JSON, values over 256 KiB, more than 100,000 JSON nodes, or
   nesting deeper than 64 before acknowledging it. The first acknowledged result is terminal:
   later effects are rejected by the worker itself with the closed `denied` code, without a wire
   frame, parent audit record, or effect ordinal (mini-agent-ym5ht), so a post-result loop can
   never reach the 256-effect quota and the effect-limit error never replaces an acknowledged
   result whose parent receipt must match the step outcome; script evaluation is interrupted at the next QuickJS interrupt
   checkpoint, caught exceptions cannot undo it, and the step returns a distinct structured-result
   outcome without another provider round trip. `undefined`, functions, symbols, accessors,
   sparse arrays, cycles, non-finite numbers, and unsupported prototypes fail the existing strict
   clone gate instead of being coerced or dropped. The parent reserializes the parsed value before
   acknowledgement so the terminal payload never trusts worker-provided JSON spelling.

   `scratch_put(key, value)` and `scratch_get(key)` use typed effects under a model-only
   `session_state` grant. Keys are 1--128 UTF-8 bytes and contain only ASCII letters, digits,
   `.`, `_`, `-`, or `:`. Values use the same descriptor-only JSON gate and parent validation,
   with limits of 1 MiB per value, 4 MiB total encoded values, and 128 entries per logical
   session/workspace. Replacement is atomic: a rejected write leaves the old entry intact.
   `scratch_get` returns a fresh decoded JS value, or `null` when absent; it never shares object
   identity or heap state between runtimes. The store is process-local and deliberately absent
   from session persistence, exports, compaction, and learned-skill storage. Agent rebuilds borrow
   the same session owner, workspace rebinding creates an empty store, and independently opened
   sessions never share values. `scratch_delete(key)` and `scratch_keys()` (mini-agent-nvnkx.120)
   are the same kind of typed `session_state` effect (audited by a keyed tag of the key, or no
   key for the listing); a write that hits a cap reports `too_large` with the closed refinement
   `scratch_entry_limit` or `scratch_byte_limit`. Because the store never survives `--resume`,
   the first `scratch_get` miss on a store that was never written in the process queues a one-line
   note, appended by the parent to that `js` result.

   Every result, scratch read, and scratch write consumes one normal effect ordinal and receives
   the usual durable intent/completion pair. Audit targets contain only a keyed tag of the scratch
   key plus the operation and encoded byte count; result targets contain only the operation and
   encoded byte count. Raw keys and JSON values have no audit representation. Validation,
   capability, cancellation, effect-count, audit-failure, replay, and protocol failures therefore
   remain fail-closed under the existing broker state machine. These effects perform no external
   I/O and need no user permission prompt, but they still require the parent-issued model grant.
   Protocol v10 introduced the closed request/result/outcome variants, their bounds, and the
   parent-attested availability of the model-facing `spawn` global; malformed or
   oversized payloads are rejected before parsing or mutation. Protocol v11 retains that contract.
   Pure path, diff, and table helpers
   remain separate future work because they need no authority and do not justify expanding this
   effect contract.

## Delivered general-process and hook hardening (2026-09-06)

These changes harden processes that the parent launches around the brokered worker; they do not
change the worker's canonical containment checklist.

1. Linux `bwrap` receives workspace-authority descriptor 197 only while constructing its bind.
   The first in-sandbox launcher closes that descriptor before executing model code. The wrapper
   also requests `--new-session`; captured commands receive null stdin unless an internal caller
   explicitly supplies input, and Unix model children create a fresh session before exec. Thus a
   model command cannot read or modify the controlling terminal.
2. Linux and macOS backend availability is the cached result of a bounded real launch probe, not
   executable presence. A sandboxed hook's bare executable (including the fixed `sh` used for an
   `if` condition) is resolved to an absolute path before readiness validation, so valid hooks do
   not fail merely because their configuration used `PATH` lookup.
3. The macOS general-command Seatbelt profile explicitly denies mini-agent's resolved config and
   credential roots before its broad host-readable rule. Linux and macOS bind only the dedicated
   `cache_dir/sandbox-runtime` subtree, never the complete application cache.
4. Model-authored commands receive the minimal non-credential environment even when OS
   containment is explicitly disabled. Direct-child completion remains authoritative if inherited
   pipes reveal a descendant outside the owned group; that condition is surfaced and audited
   rather than rewritten as a false direct-child failure.

## Delivered corrections (2026-10-19 performance follow-up)

The 2026-10-19 runtime performance review (epic `mini-agent-1acnc`) corrected three findings that
touch this corpus. None changes the canonical Phase 6 checklist above; invariant 5 keeps its
wording.

1. **Skill spawn-program hashing (`mini-agent-k7e1q`).** Grant preparation still resolves, opens and
   identity-checks each declared executable on every call, so the pinning point stays at grant
   time. Only the content SHA-256 is memoized, in a bounded process-local table keyed by the
   *opened* file's `(dev, ino, len, mtime_ns, ctime_ns)`; the fingerprint is re-read after hashing
   and a file modified in the last two seconds is never stored. A changed fingerprint rehashes in
   full. The per-effect `PreparedSpawnEffect` capture does not use the memo and still hashes (or
   seals) the executable immediately before spawn, and `enforce_manifest_scope` still denies a
   mismatch as a policy fault. Windows has no ctime in `Metadata` and always rehashes.
2. **File effect resolution (`mini-agent-q3uvr`).** An ambient read or write target is
   canonicalized once, in preparation. Authorization then re-proves identity rather than
   canonicalizing again: reads reopen the canonical path with a no-follow open and compare the
   captured file identity; writes compare the captured parent-directory identity and reject a final
   symlink; discovery roots are already traversed through the descriptor opened at preparation.
   The root/Git-authority policy then runs on that canonical path (`authorize_*_canonical`, same
   checks, no re-resolution), and execution repeats its existing identity check, so a swap to a
   symlink or another inode between authorization and effect is still rejected as `TargetChanged`
   or `FinalSymlink`. The retained workspace binding is validated once per effect (not once per
   `read_files` item) on the blocking pool. The shared permission checker's own path resolution is
   unchanged and still runs per effect.
3. **macOS preflight (`mini-agent-rnleg`).** See "macOS preflight launch count" above: both launches
   and every image hash remain; the parent-death canary now overlaps the first generation's Ready
   proof.

## Acceptance matrix

The executable-preparation regression holds a real blocking `Read` behind an
owned release gate. Cancellation and a controlled async deadline must return
while that read remains held; fixture drop releases the read and waits for
snapshot cleanup, including during assertion unwinding. Readiness and cleanup
have emergency hang guards, with no elapsed-latency acceptance threshold.
The blocked-launch matrix likewise owns its release gate and late-process
cleanup. It checks cancellation, controlled deadlines for an initial and eight
subsequent callers, retained launch-lease ownership, successful recovery, and
cleanup during an exact injected panic. Each virtual-time phase uses a fresh
runtime so clock offsets cannot pre-expire later callers.
Scheduler priority, cancellation before dequeue, cancellation during interactive
priority, and queue overflow retain separate behavioral checks through a shared
fixture. The fixture reuses the owned launch gate and settles its interactive
task and all verification caller threads before propagating a failed assertion.
Injected failures with the launch, full queue, and interactive effect held must
leave no active launch callbacks or live workers and require no gate rescue.

The matrix defines required evidence. Phase 6 is delivered under the index exit rule using the
dedicated containment gates. CI run 31319107422 and commit `9c6f164` retain historical v1.7
resource records; the checked-in v1.8 manifest currently records `pending_external_runs` and no
platform evidence. Reference-runner observations are always versioned and qualified; they are
never generalized into unmeasured host guarantees.

| Contract area | Required acceptance evidence |
|---------------|------------------------------|
| Threat model | Hostile worker tests prove forged identity, artifact hash, sequence, and grant data cannot expand parent-owned authority. |
| Worker lifecycle | Tests prove one contained process, one fresh runtime per `RunStep`/whole `VerifyArtifact`, limits installed before eval, bounded jobs/output, and kill-and-reap cancellation. |
| Wire protocol | Codec/state-machine tests reject oversized, malformed, unknown, replayed, out-of-order, cross-invocation, and wrong-terminal frames. |
| Capability broker | Permission/policy/grant intersection tests cover every typed effect, expiry, scope, Windows spawn denial, and malicious attribution. |
| Persistence boundary | Tests prove no worker database/path authority, pure initialization, no writer in stored realms, identity-v1 quarantine, and parent-only canonical persistence. |
| Verification parity | The QuickJS realm gate passes; production and all verifier modes use one loader/ABI path with only declared deterministic fake capabilities and the same sanitized typed diagnostic contract. |
| Effect audit | Recovery and failure-injection tests prove durable intent before every real effect, bounded completion, hash-chain integrity, fixed version-1 HMAC target correlation/redaction, version-1 key failure, segment rotation/anchors, bounded retention, machine-wide single-writer exclusion, process-restart retry semantics, and no replay. Key rotation remains out of scope. |
| Platform containment | CI run 31319107422 passes the dedicated real empty-root Linux probe, the macOS 15 fail-closed probe, the validated macOS 26 production-binary denial/guardian live matrix, the Windows cached-attestation/full-canary/supported-install-location matrix, and the separate Windows general-AppContainer gate. The macOS 26 and Windows hosted results apply to their reference runners only. |
| Resource baseline | The three historical v1.7 platform records from CI run 31319107422 were independently aggregated and schema-validated at commit `9c6f164`. The current v1.8 [`js-worker-baseline.json`](../benchmarks/results/js-worker-baseline.json) is a pending target/schema manifest with no platform records; it must not be cited as current measured evidence. Timing and memory target booleans remain informational unless a matched-host repeat is explicitly promoted; enforced native ceilings are verified separately. |
| Failure semantics | Crash, OOM, timeout, cancellation, audit failure, backend absence, parent death, ambiguous-effect, and secret-in-thrown-value tests all fail closed with only stable class/code and source-free location metadata. |
| Corpus consistency | The exact Phase 1–6 documentation scan shows all surviving in-process/thread claims as historical or superseded, removes stale platform and path claims from current documentation, and records delivered status consistently. Superseded dated blueprints and implementation plans remain explicitly historical. |

The transport exclusion regression holds the first invocation at an effect gate,
then polls the second invocation through the actual transport-lock admission
point. A test-only task-local observer records whether that first lock poll was
pending; elapsed time and an unfinished task are not exclusion evidence. Releasing
the gate must produce ordered effects and both results using one worker. The
fixture owns both invocation futures directly and reuses the launch fixture's
process tracking, so injected failures at the effect, admission, and release
boundaries settle native work before propagating. Verification scheduler tests
separately cover priority and queue policy.

## Delivered corrections (2026-10-19 denial reasons)

`mini-agent-62kag`: an `EffectError` on the worker wire now carries an optional, closed
`reason` (`no_configured_roots`, `outside_roots`, `permission_denied`) beside its unchanged
`code`; it is omitted from the encoding when absent. The parent broker derives it only from its own
typed service errors (a file effect with no configured root, a target outside the configured roots,
or a permission denial), so no path, root list, rule text or policy internals cross the boundary.
`code` stays `denied`. The worker turns it into a fixed message such as
`js/read_file: denied (no js-read-roots configured)`; effects without a reason keep
`<tool>: <code>`. Invariant 6 is unchanged: the reason set is closed, and tool output still never
echoes exception messages unless the script catches and returns them. Coverage:
`file_root_denials_carry_a_closed_reason_without_changing_the_code` (broker),
`denial_reasons_extend_the_message_without_changing_the_code` (worker realm) and
`contained_worker_read_file_denial_message_names_closed_reason` (contained worker).

## Delivered corrections (2026-10-22 launch-thread fix)

`mini-agent-hdl3i`: the Linux production launch's `Command::spawn()` of bwrap now runs on a
dedicated, process-lifetime thread (`src/sandbox/spawner.rs`) instead of the transient
`mini-agent-js-worker-launch` thread that delivers the `WorkerProcess` and exits. This is purely an
implementation detail of invariant 1's "one parent-created, contained worker process"; no invariant,
wire behavior, or launch-lease/cancellation semantics in "Worker lifecycle" above changes.

Root cause: Linux's `PR_SET_PDEATHSIG`, which bubblewrap's `--die-with-parent` installs during its
own startup, is delivered when the OS *thread* that forked the child exits, not when the owning
process exits (`man 2 prctl`). The transient launch thread used to call `Command::spawn()` and then
exit almost immediately after handing off the `WorkerProcess`. If bwrap finished installing its
parent-death signal before that thread's ordinary exit, the kernel's `do_exit()` path for the
now-dead launch thread walked its children, found bwrap, and delivered `SIGKILL` right there — which
also tears down the worker inside bwrap's PID namespace. If bwrap's `prctl()` call instead lost that
race (the launch thread had already exited and been reparented first), the worker was unaffected.
The outcome is inherently timing-dependent, so it surfaced as the intermittent
`linux-sandbox-policy:js_worker_resource_benchmark` `JS_TEST_WORKER_EXIT class=signal_kill` flake
rather than a deterministic failure.

Evidence: a standalone minimal reproduction (`bwrap --ro-bind / / --unshare-pid --die-with-parent --
sleep N`, spawned from a short-lived `std::thread` that exits immediately after `Command::spawn()`
returns) was independently killed in roughly 1 of 6 runs on the development host, confirming the
race is real there. The same command spawned instead from a dedicated thread that never exits
(the pattern `src/sandbox/spawner.rs` implements) survived every run. Against the full production
`broker_only_command` (many more namespaces and binds than the minimal repro), the added real-worker
regression test below did not itself reproduce a kill in roughly 80 pre-fix attempts on this host;
the additional bwrap setup work apparently delays its `--die-with-parent` `prctl()` call enough,
relative to this host's scheduling of the minimal-work Rust launch thread, that the race is rarely
hit here even pre-fix. This matches the bead's own characterization of the bug as intermittent and
worse under contention (observed on hosted CI runners), not a claim that the fix is unverifiable:
the minimal repro isolates the exact kernel mechanism and shows the fix removes it deterministically,
independent of how much setup work the spawned `--die-with-parent` child performs first.

The fix is Linux-only (`#[cfg(all(feature = "js", target_os = "linux"))]`): `src/sandbox/spawner.rs`
lazily starts one named (`mini-agent-js-worker-spawner`) thread on first use, backed by a channel the
rest of the process holds for its lifetime, and routes only the `Command::spawn()` syscall for the
bwrap launch through it; the surrounding `launch_executable` logic (containment-status check,
trusted-bwrap/executable resolution, pipe wiring) stays on its existing caller. If the spawner
thread fails to start, has disconnected, or does not reply, the launch fails closed with an I/O
error; there is no fallback to spawning on the caller's thread, which would silently reintroduce the
exact race. `supervisor.rs`'s launch-thread/launch-lease/cancellation machinery, the audited other
`--die-with-parent` sites in `sandbox.rs` (general sandboxed tool/hook commands, all of which spawn
synchronously inside an `async fn` running on a persistent Tokio executor thread rather than a
transient one), and `linux.rs`'s preflight/probe spawns (which block their spawning thread until the
probe child has already exited) are unaffected; none of them exits its spawning thread while a
`--die-with-parent` child is still meant to be running.

Coverage: `sandbox::spawner::tests::every_spawn_runs_on_the_same_dedicated_thread` is a deterministic
unit test that every spawn — including ones requested from distinct, transient caller threads that
exit immediately — runs on one stable, named, long-lived thread.
`extras::js::tests::worker_containment::linux_js_worker_survives_transient_launch_thread_exit` is an
ignored, real-backend regression, gated like `linux_js_worker_containment`, that launches through
the real production path from a transient thread which then exits, waits past the race window, and
asserts the worker is still alive, repeated 20 times.

## Delivered corrections (2026-11-21 js runtime review)

- Queueing and launch are not charged to the step (mini-agent-nvnkx.117, .170). The tool first
  takes the single worker's transport lease under its own cancellable queue cap (three times the
  step timeout; expiry reports `JS error: waited Ns for another js call to finish; the script did
  not run, retry`), then starts the step deadline, the grant expiry and the effect-service
  deadlines. The supervisor starts the step clock only once the worker is Ready (a launch gets
  its own allowance, the supervisor watchdog), so a cold first call is not charged either. The
  hard bound is unchanged in kind: step plus the approval allowance, enforced by the parent.
- Diagnostics are parent-derived only (invariant 6). An uncaught effect failure appends
  `; last failed effect: <operation> -> <code> (<reason>)` from the broker's own record of the
  last failed effect (operation, closed code, closed reason). A parent-side deadline appends
  `; deadline reached during <operation>` and keeps the console the worker streamed with its
  effect requests (a bounded `console` delta on each `EffectRequest`, validated against the
  terminal-result caps). ReferenceError and TypeError results name the identifier from the
  parent's own copy of the model script (a trailing `near <name>` note), with a closed "did you mean" from
  the static helper catalogue; no worker text is used. An awaited promise that never settles is
  its own closed code (`unsettled`) instead of `job_limit`.
- Teardown of a worker that will not be reused (a failed reuse policy or any non-reusable
  terminal) runs on the blocking pool and is awaited before the lease is released
  (mini-agent-nvnkx.174); one live worker and ordering are unchanged.
- `call_tool`, `fetch_all` and `spawn_all` (mini-agent-nvnkx.116, .119) are closed typed
  operations (`CallTool`, `FetchAll`, `SpawnAll`) validated by the parent and bound to invocation
  grants: `call_tool` needs the model-only `call_tool` capability and is denied to any skill
  principal (the tool's own permission rule and hooks run inside the tool server, not in
  the broker); the batch effects need the `fetch` / `spawn` capability of their items. The broker
  expands a batch into its items, runs each item through the single-effect policy pipeline and
  writes one intent per item before anything runs, executes the authorized items together
  (four at a time, one effect ordinal for the whole call), then writes one completion per item.
  A denied or failed item is a per-item error result; cancellation, expiry and audit failures
  fail the whole call, and an interrupted batch marks every unfinished item `outcome_unknown`.

## Delivered corrections (2026-11-21 approval wait and the step deadline)

`mini-agent-sskdu.267`: a `js` step whose effect needed a user approval used to be charged the
approval time against the step deadline (`js-step-timeout-secs`, default 30 s; the permission
prompt timeout equals the step timeout), so a user who looked away lost the call. Invariant 4's
timing rule is now: approval wait is excluded from the step budget, capped cumulatively at one
permission-prompt timeout, and the parent enforces the hard overall bound (step budget plus that
allowance, at most 2x the step timeout).

Mechanism (smallest change, parent-owned):

- `PermCancellation` keeps a parent-side pause clock that runs while at least one
  `PermissionPromptGuard` is live (a guard exists only while `resolve_permission` waits on the
  user). `JsTool::call` sets an approval allowance equal to the step timeout; every other caller
  (verification, tests) leaves it at zero, which excludes nothing.
- `run_invocation` derives its effective deadline as `base_deadline + approval_pause()`, re-read on
  every protocol read/write and inside the effect wait, so the supervisor, effect cancellation and
  worker kill all follow it. Grant expiry and the effect-service timeouts use the hard bound
  (`call_deadline + allowance`); they are defense in depth behind the supervisor.
- `EffectResponse` gained `approval_wait_ms` (parent to worker only, omitted when zero). The parent
  fills it with the newly accrued pause since the previous response; the worker adds it to its
  interrupt clock (`deadline_passed`), clamps the total to the configurable maximum and resets it
  at every step. No worker-to-parent frame carries it, so a worker cannot request or raise it, and
  a worker that ignores or inflates it is still killed by the parent at the effective deadline.
- Behavior note: a brokered effect that is not waiting on an approval (for example a long
  `spawn`) now ends at the supervisor's step deadline instead of at the slightly earlier
  effect-service timeout; it surfaces as the step timeout rather than a `timed_out` spawn result.

No invariant is weakened: the worker stays bounded and interruptible, native CPU ceilings are
unchanged (approval wait is not CPU time), and the parent remains the only clock authority.
Coverage: `approval_pause_is_parent_clocked_scoped_and_capped` (types),
`worker_approval_pause` (contained worker: slow approval within the bound succeeds, the overall
bound still ends an unanswered approval, effect wait without an approval earns no credit, no
allowance excludes nothing) and the worst-case frame-size tests in `host.rs`.

## Delivered corrections (2026-11-21 JS availability)

`mini-agent-nvnkx.147/.167/.168/.169`: one root cause, the agent build took a single non-blocking
snapshot of the process-wide worker probe and substituted the pending placeholder. Every caller that
is about to run a turn (headless `-p`/`--loop`, `ensure_agent` for a TUI turn including the
auto-triggered initial prompt, each ACP prompt turn inside `run_owned_pre_run`) now first calls
`provider::settle_js_probe`, which joins the already running probe (bounded by its own preflight
timeout). The idle TUI prebuild and `build_agent_in_workspace` never wait. Fail-closed is unchanged:
only a completed `Available` result registers `js`. Because no turn is built with a pending probe,
no native record is pinned `omitted` by a startup timing accident. Residual: sessions already pinned
by the old race keep their pin (prefix stability); they need a new session.

`mini-agent-nvnkx.148/.172`: on macOS the worker source is `current_exe()` canonicalised once, so a
launcher symlink validates the real file. A source that is itself a symlink, hard-linked
(link count != 1), group/other writable, foreign-owned or not executable is still refused, and the
reason names the failed property. Decision: hard-linked sources stay refused.

`mini-agent-nvnkx.171`: when the working directory cannot hold the workspace sentinel the macOS
preflight places it in its private matrix directory instead of failing.

`mini-agent-nvnkx.113`: with `js-read-roots` and `js-read-unrestricted` both absent the read policy
defaults to the bound workspace (`["."]` relative to the workspace root) once the workspace binding is
attached. Reads remain typed brokered effects under an invocation grant and the `js/read_file`
permission key; writes stay default-deny; `js-read-roots = []` is the explicit opt-out.

`mini-agent-nvnkx.173`: idle worker shutdown is cleanup. It uses a 1 s deadline, forces the tree
teardown on any fault, logs a warning, and a completed run keeps its own exit code.

## Delivered corrections (2026-11-21 effect behaviours)

All of these are parent-side effect handler changes; no worker authority changed, every new option is
validated by the parent and bound to the invocation grant, and stored-skill principals receive none
of them (a skill grant whose operation carries a non-default `spawn` option is refused at
`validate_target`).

`mini-agent-nvnkx.320`: `write_file` creates missing parent directories. Bound path: the existing
`create_relative_atomic` capability mkdir (one no-follow component at a time) now runs because
normalization no longer rejects a missing parent; a symlinked existing component is refused. Ambient
path: `resolve_write_target` records the missing chain, the permission decision is taken on the final
file path before anything is created, and `ResolvedWriteTarget::materialize_parents` creates the
directories at execution under the identity-checked canonical ancestor. Directories created are not
separately checkpointed (the native `write` tool does not either); `/rewind` removes the file.

`mini-agent-nvnkx.321`: a complete `read_file`/`read_files` of UTF-8 text records the native `read`
tool's fingerprint (metadata, content CRC, line count) in the session `ReadTracker` held by the
write guard, under a window that never collides with a native repeated-read check. The overwrite
guard is otherwise unchanged: a changed file, a partial `read_lines` or no read at all is refused,
and each write untracks the path again.

`mini-agent-nvnkx.322`: a failing `read_files` item carries `e.index`, the position in the script's
own array (`EffectError.index`, wire field `index`, skipped when absent). The aggregate cap reports
the index of the first item that did not fit (the number of leading items that did).

`mini-agent-nvnkx.323`: `read_file` decodes UTF-8 (a leading BOM dropped) and BOM-marked UTF-16;
anything else throws the new closed code `not_text` (wire `NotText`) with a static hint. The write
guard reports `not_text` for an existing non-UTF-8 preimage. `json_exact` and `toml_parse` ignore a
leading U+FEFF.

`mini-agent-nvnkx.324`: `list_dir`, `glob` and `grep` take `{include_ignored}` (wire field on each
operation, `GrepOptions.include_ignored`); results carry `ignored`, the count of entries hidden by
ignore rules or the dependency/build skip list. Permission and read-deny filters stay in force and
hidden entries are never counted. `list_dir` lists symlinks as `kind: 'symlink'` without following
them; glob and grep still skip them.

`mini-agent-nvnkx.319`/`.327`: the production fetch transport returns a followable 3xx as an
ordinary result with `location` instead of failing as `denied`. A response body over 1 MiB is cut and
flagged `truncated`; a body is decoded by its declared (or sniffed) charset, else UTF-8, and
undecodable bytes set `lossy`. DNS failure is the closed code `dns_failed` (wire `DnsFailed`); static
hints were added for the fetch codes.

`mini-agent-nvnkx.328`: `spawn(program, args, {cwd, env, stdin, timeout_ms})`. `cwd` must resolve
inside the workspace (the shell tool's `workdir` rule); `env` names pass `ShellEnvPolicy::validate`
(no loader-injection or credential-looking names, bounded); `stdin` is at most 256 KiB;
`timeout_ms` only shortens the step deadline. The options are part of the permission subject (subject
version 2 when any is set; the default subject is unchanged) and of the policy input and hook
payloads, so a script cannot feed a shell through `stdin` past a command rule. `Sandbox::wrap_command`
remains the only launcher: `cwd`/`env` select the compatibility shell launch (never the sealed
snapshot), and Windows refuses the options. The result reports `signal` for a signal death. The
audit record still stores only the resolved executable digest.
