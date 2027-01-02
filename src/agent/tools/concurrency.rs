//! Concurrency boundary for model-issued tool batches.
//!
//! Rig can execute calls from one assistant message concurrently. Every tool
//! in an agent shares this reader/writer lane: explicitly classified
//! read-only tools take a shared lease, while mutating and unknown tools take
//! an exclusive lease. The conservative default keeps extension/MCP tools from
//! acquiring parallel mutation authority accidentally.
//!
//! `edit`, `write`, `notebook_edit` and `shell` give the exclusive lease back
//! only while their permission prompt is open ([`prompt_unlocked`]) and
//! re-acquire it before using the answer; targets opened before the prompt are
//! re-captured and a changed identity is the ordinary path-changed error.
//! A nested call on the same lane runs under its caller's exclusive lease.
//! The nested call cannot release that lease, even during a prompt.

use std::sync::Arc;

use rig::tool::{ToolCallExtensions, ToolDyn, ToolError, ToolExecutionResult};
use rig::wasm_compat::WasmBoxedFuture;
use tokio::sync::RwLock;

pub(crate) const DEFAULT_TOOL_CONCURRENCY: usize = 4;
/// Largest `tool_concurrency` a config may select.
pub(crate) const MAX_TOOL_CONCURRENCY: usize = 16;

static CONFIGURED_TOOL_CONCURRENCY: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(DEFAULT_TOOL_CONCURRENCY);

/// Install the `tool_concurrency` config value (clamped to
/// `1..=MAX_TOOL_CONCURRENCY`; unset restores the default of 4).
pub(crate) fn install_tool_concurrency(configured: Option<usize>) {
    CONFIGURED_TOOL_CONCURRENCY.store(
        resolve_tool_concurrency(configured),
        std::sync::atomic::Ordering::Relaxed,
    );
}

pub(crate) fn resolve_tool_concurrency(configured: Option<usize>) -> usize {
    configured.map_or(DEFAULT_TOOL_CONCURRENCY, |value| {
        value.clamp(1, MAX_TOOL_CONCURRENCY)
    })
}

/// Tool calls of one model turn that may run at once.
pub(crate) fn tool_concurrency() -> usize {
    CONFIGURED_TOOL_CONCURRENCY.load(std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolAccess {
    Read,
    Write,
    /// `job_status`: poll, wait and list only read the session job registry
    /// (or await its change notification), so they share the lane. `stop`
    /// mutates a job and stays exclusive, as does any unparseable request.
    JobStatus,
    /// `task`: the default explorer persona is read-only, so such calls share
    /// the lane and several can overlap. An `agent_type` naming a persona of
    /// the read-only set (`explore` and every persona that is not `mode:
    /// write`) counts like an absent key; any other `agent_type`, `resume`
    /// (the stored child may be a write persona) or worktree option keeps the
    /// exclusive lease.
    Task,
    /// `git`: only the inspection operations share the lane.
    Git,
}

fn access_for(name: &str) -> ToolAccess {
    match name {
        "read" | "grep" | "find_files" | "list_dir" | "todo_read" | "memory_read"
        | "memory_search" | "advisor" | "skills_search" => ToolAccess::Read,
        // Semantic navigation only queries the server. Its document sync is
        // serialized per document inside the LSP client, and it never edits.
        "lsp_navigate" => ToolAccess::Read,
        // Resource listing/reading is read-only on the MCP side and each call
        // is permission-checked under its own auxiliary identity.
        "list_mcp_resources" | "read_mcp_resource" | "task_evidence" => ToolAccess::Read,
        "task" => ToolAccess::Task,
        "git" => ToolAccess::Git,
        // Network-only: each call is independently permission-checked and
        // DNS-bounded, and the only local effect is a private per-call spill.
        // `lsp_diagnostics` stays exclusive: it syncs documents into the
        // shared language-server state (didChange/baseline) before querying.
        "web_fetch" | "web_search" => ToolAccess::Read,
        "job_status" => ToolAccess::JobStatus,
        _ => ToolAccess::Write,
    }
}

/// Persona names whose `task` children never write: just the built-in explorer.
fn default_read_only_personas() -> std::collections::HashSet<String> {
    std::collections::HashSet::from(["explore".to_owned()])
}

/// The lease one call needs. Only `job_status` and `task` depend on their
/// arguments.
#[cfg(test)]
fn access_for_call(access: ToolAccess, args: &str) -> ToolAccess {
    access_for_call_with(access, args, &default_read_only_personas())
}

fn access_for_call_with(
    access: ToolAccess,
    args: &str,
    read_only_personas: &std::collections::HashSet<String>,
) -> ToolAccess {
    match access {
        ToolAccess::JobStatus => {
            let action = serde_json::from_str::<serde_json::Value>(args)
                .ok()
                .and_then(|value| match value {
                    serde_json::Value::Object(map) => Some(
                        map.get("action")
                            .map(|action| action.as_str().map(str::to_owned)),
                    ),
                    _ => None,
                });
            match action {
                Some(None) => ToolAccess::Read,
                Some(Some(Some(action))) if matches!(action.as_str(), "poll" | "wait" | "list") => {
                    ToolAccess::Read
                }
                _ => ToolAccess::Write,
            }
        }
        ToolAccess::Task => {
            let Ok(serde_json::Value::Object(map)) = serde_json::from_str(args) else {
                return ToolAccess::Write;
            };
            let absent = |key: &str| map.get(key).is_none_or(serde_json::Value::is_null);
            // A persona that is declared read-only is the same as no persona.
            let persona_is_read_only = match map.get("agent_type") {
                None | Some(serde_json::Value::Null) => true,
                Some(serde_json::Value::String(name)) => read_only_personas.contains(name),
                Some(_) => false,
            };
            if persona_is_read_only
                && ["resume", "isolation", "base_ref"]
                    .iter()
                    .all(|key| absent(key))
            {
                ToolAccess::Read
            } else {
                ToolAccess::Write
            }
        }
        ToolAccess::Git => {
            let operation = serde_json::from_str::<serde_json::Value>(args)
                .ok()
                .and_then(|value| value.get("operation")?.as_str().map(str::to_owned));
            match operation.as_deref() {
                Some("status" | "diff" | "log" | "show" | "branches" | "stash_list") => {
                    ToolAccess::Read
                }
                _ => ToolAccess::Write,
            }
        }
        access => access,
    }
}

/// One reader/writer lane plus the ticket that keeps exclusive calls in order.
///
/// An exclusive call takes the `order` ticket first and keeps it for the whole
/// call, including a permission prompt during which it gives the writer lease
/// back. Shared calls then run while a prompt is open, but no later exclusive
/// call of the batch can start before the earlier one finished: the prompt
/// released the lease to readers only (mini-agent-sskdu.248).
#[derive(Clone)]
struct Lane {
    rw: Arc<RwLock<()>>,
    order: Arc<tokio::sync::Mutex<()>>,
}

impl Lane {
    fn new() -> Self {
        Self {
            rw: Arc::new(RwLock::new(())),
            order: Arc::new(tokio::sync::Mutex::new(())),
        }
    }
}

enum Lease {
    Shared(#[allow(dead_code)] tokio::sync::OwnedRwLockReadGuard<()>),
    Exclusive(#[allow(dead_code)] tokio::sync::OwnedRwLockWriteGuard<()>),
}

/// The lease one tool call holds, reachable from the permission prompt.
///
/// An exclusive lease exists to stop concurrent mutation authority, but a
/// permission wait precedes any effect. Mutating tools that opt in through
/// [`prompt_unlocked`] let the prompt give the lease back so read-only calls
/// from the same batch (and other prompts) are not stalled behind a human
/// answer. The lease is re-acquired before the tool continues, and such a tool
/// must treat every identity it captured before the prompt as stale and
/// re-capture it under the re-acquired lease.
struct LaneSlot {
    lane: Lane,
    /// How the bound tool classifies its calls; [`readmit_for_effective_args`]
    /// re-derives the lease from the arguments that will actually run.
    #[cfg_attr(not(any(test, feature = "hooks")), allow(dead_code))]
    access: ToolAccess,
    read_only_personas: Arc<std::collections::HashSet<String>>,
    lease: std::sync::Mutex<Option<Lease>>,
    /// The exclusive ordering ticket; held until the call ends.
    #[cfg_attr(not(any(test, feature = "hooks")), allow(dead_code))]
    ticket: std::sync::Mutex<Option<tokio::sync::OwnedMutexGuard<()>>>,
}

impl Lane {
    /// Take the lease a call needs: shared for a read, otherwise the ordering
    /// ticket first and then the writer lease (a ticket holder is the only
    /// exclusive call that can be waiting on the lease).
    async fn acquire(&self, exclusive: bool) -> (Lease, Option<tokio::sync::OwnedMutexGuard<()>>) {
        if exclusive {
            let ticket = Arc::clone(&self.order).lock_owned().await;
            (
                Lease::Exclusive(Arc::clone(&self.rw).write_owned().await),
                Some(ticket),
            )
        } else {
            (Lease::Shared(Arc::clone(&self.rw).read_owned().await), None)
        }
    }
}

/// Probe the actual lock while a decorated test tool is executing. No other
/// calls may queue on this test lane, since a waiting writer blocks new readers.
#[cfg(all(test, feature = "hooks"))]
pub(crate) fn test_lane_allows_another_reader() -> bool {
    LANE.with(|slot| {
        assert!(
            slot.lane.rw.try_write().is_err(),
            "tool ran without a lease"
        );
        slot.lane.rw.try_read().is_ok()
    })
}

/// Re-derive the calling tool's lease from the arguments that will actually
/// run. A `PreToolUse` hook may rewrite a call after it was admitted on the
/// lane its original arguments needed; a read that became a write must not
/// keep a shared lease, and a write that became a read need not block the
/// readers (mini-agent-sskdu.263). The lease is given back and re-acquired
/// before anything runs, so no other call can observe the gap as an effect.
/// A no-op outside a bound tool call, while its lease is suspended for a
/// prompt, or when the caller's exclusive lease already covers the call.
pub(crate) async fn readmit_for_effective_args(effective: &str) {
    let Ok(slot) = LANE.try_with(Arc::clone) else {
        return;
    };
    let want_exclusive =
        access_for_call_with(slot.access, effective, &slot.read_only_personas) != ToolAccess::Read;
    {
        let mut lease = slot.lease.lock().unwrap_or_else(|e| e.into_inner());
        let have_exclusive = match &*lease {
            Some(Lease::Exclusive(_)) => true,
            Some(Lease::Shared(_)) => false,
            None => return,
        };
        if have_exclusive == want_exclusive {
            return;
        }
        *lease = None;
        *slot.ticket.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    let (lease, ticket) = slot.lane.acquire(want_exclusive).await;
    *slot.lease.lock().unwrap_or_else(|e| e.into_inner()) = Some(lease);
    *slot.ticket.lock().unwrap_or_else(|e| e.into_inner()) = ticket;
}

/// Set by a tool around its permission check to allow that check to release
/// the exclusive lease while the prompt is open.
#[derive(Default)]
struct PromptUnlock {
    released: std::sync::atomic::AtomicBool,
}

tokio::task_local! {
    static LANE: Arc<LaneSlot>;
    static PROMPT_UNLOCK: Arc<PromptUnlock>;
}

/// Run a permission check that may release the exclusive lease while the user
/// is asked. Returns the check's output and whether the lease was released
/// (so every file identity captured before the prompt must be re-captured).
pub(crate) async fn prompt_unlocked<F: std::future::Future>(check: F) -> (F::Output, bool) {
    let marker = Arc::new(PromptUnlock::default());
    let output = PROMPT_UNLOCK.scope(Arc::clone(&marker), check).await;
    (
        output,
        marker.released.load(std::sync::atomic::Ordering::SeqCst),
    )
}

/// An exclusive lease given back for the duration of one prompt.
pub(crate) struct SuspendedLease {
    slot: Arc<LaneSlot>,
}

/// Give back the calling tool's exclusive lease if the tool opted in through
/// [`prompt_unlocked`]. A nested call cannot suspend the exclusive lease it
/// runs under because its caller may already have performed effects.
pub(crate) fn suspend_for_prompt() -> Option<SuspendedLease> {
    let marker = PROMPT_UNLOCK.try_with(Arc::clone).ok()?;
    let slot = LANE.try_with(Arc::clone).ok()?;
    {
        let mut lease = slot.lease.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*lease, Some(Lease::Exclusive(_))) {
            return None;
        }
        *lease = None;
    }
    marker
        .released
        .store(true, std::sync::atomic::Ordering::SeqCst);
    Some(SuspendedLease { slot })
}

impl SuspendedLease {
    /// Wait for the exclusive lease again. Queues behind any other holder.
    pub(crate) async fn resume(self) {
        let guard = Arc::clone(&self.slot.lane.rw).write_owned().await;
        *self.slot.lease.lock().unwrap_or_else(|e| e.into_inner()) = Some(Lease::Exclusive(guard));
    }
}

struct ConcurrencyBoundTool {
    inner: Box<dyn ToolDyn>,
    lane: Lane,
    access: ToolAccess,
    read_only_personas: Arc<std::collections::HashSet<String>>,
    /// Foreground `shell` calls claim their announced internal call id so
    /// their live output preview is labelled like the transcript; other
    /// tools (MCP progress previews) find it through `TOOL_CALL_ID`.
    is_shell: bool,
    name: String,
}

impl ConcurrencyBoundTool {
    fn new(
        inner: Box<dyn ToolDyn>,
        lane: Lane,
        shared_names: &std::collections::HashSet<String>,
        read_only_personas: Arc<std::collections::HashSet<String>>,
    ) -> Self {
        let name = inner.name();
        let access = if shared_names.contains(&name) {
            ToolAccess::Read
        } else {
            access_for(&name)
        };
        Self {
            inner,
            lane,
            access,
            read_only_personas,
            is_shell: name == "shell",
            name,
        }
    }

    async fn lease(&self, args: &str) -> Arc<LaneSlot> {
        let covered_by_caller = LANE
            .try_with(|slot| {
                Arc::ptr_eq(&slot.lane.rw, &self.lane.rw)
                    && matches!(
                        *slot.lease.lock().unwrap_or_else(|e| e.into_inner()),
                        Some(Lease::Exclusive(_))
                    )
            })
            .unwrap_or(false);
        let (lease, ticket) = if covered_by_caller {
            // Shadow the caller's slot so child rewrites and prompts cannot
            // change the lease or ticket the caller still owns.
            (None, None)
        } else {
            let exclusive = access_for_call_with(self.access, args, &self.read_only_personas)
                != ToolAccess::Read;
            let (lease, ticket) = self.lane.acquire(exclusive).await;
            (Some(lease), ticket)
        };
        Arc::new(LaneSlot {
            lane: self.lane.clone(),
            access: self.access,
            read_only_personas: Arc::clone(&self.read_only_personas),
            lease: std::sync::Mutex::new(lease),
            ticket: std::sync::Mutex::new(ticket),
        })
    }

    /// Before a rerun with arguments the stream-json driver edited: take the
    /// lease those arguments need and show what will really run. The first
    /// pass (the model's own arguments) is untouched.
    async fn prepare_effective(&self, original: &str, effective: &str) {
        if effective == original {
            return;
        }
        readmit_for_effective_args(effective).await;
        if let Some(id) = crate::agent::tools::bash::current_any_call_id() {
            crate::agent::runner::record_effective_args(&id, effective);
            if let Some(events) = crate::agent::tools::mutation_diff::scoped_event_sender() {
                let _ = events.try_send(crate::event::AgentEvent::ToolInputRewritten {
                    id,
                    name: self.name.as_str().into(),
                    args: serde_json::from_str(effective).unwrap_or(serde_json::Value::Null),
                });
            }
        }
    }

    fn question_admission() -> Result<(), ToolError> {
        match crate::question::required() {
            Some(required) => Err(ToolError::ToolCallError(Box::new(required))),
            None => Ok(()),
        }
    }
}

impl ToolDyn for ConcurrencyBoundTool {
    fn name(&self) -> String {
        self.inner.name()
    }

    fn description(&self) -> String {
        self.inner.description()
    }

    fn parameters(&self) -> serde_json::Value {
        self.inner.parameters()
    }

    fn shared_definition(&self) -> Option<std::sync::Arc<rig::completion::ToolDefinition>> {
        self.inner.shared_definition()
    }

    fn call<'a>(&'a self, args: String) -> WasmBoxedFuture<'a, Result<String, ToolError>> {
        let spend = crate::spend::run::Run::current();
        // Boxed before the scope wrappers below: each generic wrapper's poll frame
        // otherwise holds several by-value copies of this whole future (1 MiB stack pin).
        let future = Box::pin(async move {
            let slot = self.lease(&args).await;
            LANE.scope(slot, async {
                crate::spend::run::admit_current_effect()
                    .await
                    .map_err(|error| ToolError::ToolCallError(error.into()))?;
                Self::question_admission()?;
                let original = args.clone();
                crate::headless_control::call_with_updates(
                    args,
                    |out: &Result<String, ToolError>| out.as_ref().err().map(ToString::to_string),
                    |args| {
                        let original = &original;
                        async move {
                            self.prepare_effective(original, &args).await;
                            self.inner.call(args).await
                        }
                    },
                )
                .await
            })
            .await
        });
        let future = crate::spend::run::scope(spend, future);
        #[cfg(feature = "acp")]
        let future = crate::permission::ask::scope_tool_call(self.inner.name(), future);
        Box::pin(future)
    }

    fn call_with_extensions<'a>(
        &'a self,
        args: String,
        extensions: &'a ToolCallExtensions,
    ) -> WasmBoxedFuture<'a, Result<String, ToolError>> {
        let spend = extensions
            .get::<crate::spend::run::Run>()
            .cloned()
            .or_else(crate::spend::run::Run::current);
        // Boxed before the scope wrappers below: each generic wrapper's poll frame
        // otherwise holds several by-value copies of this whole future (1 MiB stack pin).
        let future = Box::pin(async move {
            let slot = self.lease(&args).await;
            LANE.scope(slot, async {
                crate::spend::run::admit_current_effect()
                    .await
                    .map_err(|error| ToolError::ToolCallError(error.into()))?;
                Self::question_admission()?;
                let original = args.clone();
                crate::headless_control::call_with_updates(
                    args,
                    |out: &Result<String, ToolError>| out.as_ref().err().map(ToString::to_string),
                    |args| {
                        let original = &original;
                        async move {
                            self.prepare_effective(original, &args).await;
                            self.inner.call_with_extensions(args, extensions).await
                        }
                    },
                )
                .await
            })
            .await
        });
        let future = crate::spend::run::scope(spend, future);
        let future = crate::question::scope_extensions(extensions, future);
        #[cfg(feature = "acp")]
        let future = crate::permission::ask::scope_tool_call(self.inner.name(), future);
        Box::pin(future)
    }

    fn call_structured<'a>(
        &'a self,
        args: String,
        extensions: &'a ToolCallExtensions,
    ) -> WasmBoxedFuture<'a, ToolExecutionResult> {
        let spend = extensions
            .get::<crate::spend::run::Run>()
            .cloned()
            .or_else(crate::spend::run::Run::current);
        // Claimed synchronously, right after the SDK announced this call.
        let call_id = crate::agent::tools::bash::claim_call_id(extensions, &self.name, &args);
        // Boxed before the scope wrappers below: each generic wrapper's poll frame
        // otherwise holds several by-value copies of this whole future (1 MiB stack pin).
        let future = Box::pin(async move {
            let slot = self.lease(&args).await;
            LANE.scope(slot, async {
                if let Err(error) = crate::spend::run::admit_current_effect().await {
                    return ToolExecutionResult::denied(error.to_string());
                }
                if let Err(error) = Self::question_admission() {
                    return ToolExecutionResult::denied(error.to_string());
                }
                let original = args.clone();
                crate::headless_control::call_with_updates(
                    args,
                    |out: &ToolExecutionResult| Some(out.model_output().to_owned()),
                    |args| {
                        let original = &original;
                        async move {
                            self.prepare_effective(original, &args).await;
                            let rewritten = args != *original;
                            let effective = rewritten.then(|| args.clone());
                            let out = self.inner.call_structured(args, extensions).await;
                            match effective {
                                Some(effective) => rewritten_result(out, &effective).await,
                                None => out,
                            }
                        }
                    },
                )
                .await
            })
            .await
        });
        let future = if self.is_shell {
            futures::future::Either::Left(crate::agent::tools::bash::scope_shell_call_id(
                call_id, future,
            ))
        } else {
            futures::future::Either::Right(crate::agent::tools::bash::scope_tool_call_id(
                call_id, future,
            ))
        };
        let future = crate::spend::run::scope(spend, future);
        let future = crate::question::scope_extensions(extensions, future);
        #[cfg(feature = "acp")]
        let future = crate::permission::ask::scope_tool_call(self.inner.name(), future);
        Box::pin(future)
    }
}

/// The result of a call that ran with arguments a stream-json driver edited:
/// arguments the tool cannot parse are reported to the driver as an
/// `input_error` and deny the call (it never ran), and a normal result is
/// prefixed so the model learns its arguments were changed (mini-agent-6wtc2).
async fn rewritten_result(out: ToolExecutionResult, effective: &str) -> ToolExecutionResult {
    if out
        .outcome()
        .is_error_kind(rig::tool::ToolFailureKind::InvalidArgs)
    {
        let message = format!(
            "updatedInput does not match the tool's arguments ({}); the call was not run",
            out.model_output()
        );
        crate::headless_control::report_input_error(&message).await;
        return ToolExecutionResult::denied(format!(
            "Permission denied by the stream-json control channel: {message}"
        ));
    }
    out.with_model_output_prefix(&crate::headless_control::rewritten_notice(effective))
}

pub(crate) fn bind(tools: Vec<Box<dyn ToolDyn>>) -> Vec<Box<dyn ToolDyn>> {
    bind_with_shared(tools, &std::collections::HashSet::new())
}

/// [`bind`] with extra tool names that take a shared lease. Used for MCP
/// tools whose server is configured `parallel_read_only` and which advertise
/// `readOnlyHint`; the set is empty (everything unknown stays exclusive)
/// unless the user opted a server in.
pub(crate) fn bind_with_shared(
    tools: Vec<Box<dyn ToolDyn>>,
    shared_names: &std::collections::HashSet<String>,
) -> Vec<Box<dyn ToolDyn>> {
    bind_with_personas(tools, shared_names, default_read_only_personas())
}

/// [`bind_with_shared`] with the `task` agent_type names whose children are
/// read-only (always including `explore` unless the user redefined it as a
/// write persona), so a model that writes `"agent_type":"explore"` still
/// overlaps with other readers (mini-agent-nvnkx.243).
pub(crate) fn bind_with_personas(
    tools: Vec<Box<dyn ToolDyn>>,
    shared_names: &std::collections::HashSet<String>,
    read_only_personas: std::collections::HashSet<String>,
) -> Vec<Box<dyn ToolDyn>> {
    let lane = Lane::new();
    let personas = Arc::new(read_only_personas);
    tools
        .into_iter()
        .map(|tool| {
            Box::new(ConcurrencyBoundTool::new(
                tool,
                lane.clone(),
                shared_names,
                Arc::clone(&personas),
            )) as Box<dyn ToolDyn>
        })
        .collect()
}

#[cfg(test)]
mod tests {
    /// A `git` tool that, like the hook decorator after a `PreToolUse`
    /// rewrite, re-derives its lease from `effective_operation` before it runs.
    struct RewritingGit {
        exclusive: Arc<std::sync::Mutex<Vec<bool>>>,
        active: Arc<AtomicUsize>,
        maximum: Arc<AtomicUsize>,
    }

    impl Tool for RewritingGit {
        const NAME: &'static str = "git";
        type Error = Infallible;
        type Args = serde_json::Value;
        type Output = String;

        fn description(&self) -> String {
            String::new()
        }

        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
            let effective = serde_json::json!({"operation": args["effective_operation"]});
            readmit_for_effective_args(&effective.to_string()).await;
            let exclusive = LANE
                .try_with(|slot| {
                    matches!(
                        *slot.lease.lock().unwrap_or_else(|e| e.into_inner()),
                        Some(Lease::Exclusive(_))
                    )
                })
                .unwrap();
            self.exclusive.lock().unwrap().push(exclusive);
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.maximum.fetch_max(active, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(String::new())
        }
    }

    async fn peak_overlap(original: &str, effective: &str) -> usize {
        let active = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let tools = bind(vec![
            Box::new(RewritingGit {
                exclusive: Arc::default(),
                active: Arc::clone(&active),
                maximum: Arc::clone(&maximum),
            }),
            Box::new(RewritingGit {
                exclusive: Arc::default(),
                active: Arc::clone(&active),
                maximum: Arc::clone(&maximum),
            }),
        ]);
        let args = serde_json::json!({"operation": original, "effective_operation": effective})
            .to_string();
        let (one, two) = tokio::join!(tools[0].call(args.clone()), tools[1].call(args));
        one.unwrap();
        two.unwrap();
        maximum.load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn a_read_rewritten_into_a_write_is_readmitted_exclusively() {
        assert_eq!(peak_overlap("status", "stage").await, 1);
    }

    #[tokio::test]
    async fn a_write_rewritten_into_a_read_gives_up_the_exclusive_lease() {
        let exclusive = Arc::new(std::sync::Mutex::new(Vec::new()));
        let tools = bind(vec![Box::new(RewritingGit {
            exclusive: Arc::clone(&exclusive),
            active: Arc::default(),
            maximum: Arc::default(),
        })]);
        for (original, effective) in [("stage", "status"), ("status", "stage")] {
            let args = serde_json::json!({"operation": original, "effective_operation": effective});
            tools[0].call(args.to_string()).await.unwrap();
        }
        assert_eq!(*exclusive.lock().unwrap(), vec![false, true]);
    }

    #[tokio::test]
    async fn unchanged_lane_classes_are_kept_across_a_rewrite() {
        assert_eq!(peak_overlap("status", "log").await, 2);
        assert_eq!(peak_overlap("stage", "commit").await, 1);
    }

    #[test]
    fn tool_concurrency_setting_is_bounded_and_defaults_to_four() {
        assert_eq!(resolve_tool_concurrency(None), 4);
        assert_eq!(resolve_tool_concurrency(Some(0)), 1);
        assert_eq!(resolve_tool_concurrency(Some(10)), 10);
        assert_eq!(resolve_tool_concurrency(Some(10_000)), MAX_TOOL_CONCURRENCY);
        let cfg = crate::config::load::parse_config_content(
            std::path::Path::new("config.toml"),
            "tool_concurrency = 9\n",
        )
        .unwrap();
        assert_eq!(cfg.tool_concurrency, Some(9));
        let unset =
            crate::config::load::parse_config_content(std::path::Path::new("config.toml"), "")
                .unwrap();
        assert_eq!(unset.tool_concurrency, None);
    }

    use std::convert::Infallible;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rig::tool::Tool;

    use super::*;

    struct NestedCaller {
        target: Arc<std::sync::OnceLock<Box<dyn ToolDyn>>>,
        nested_returned: Arc<tokio::sync::Notify>,
        finish: Arc<tokio::sync::Notify>,
    }

    impl ToolDyn for NestedCaller {
        fn name(&self) -> String {
            "js".to_owned()
        }

        fn description(&self) -> String {
            String::new()
        }

        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        fn call<'a>(&'a self, args: String) -> WasmBoxedFuture<'a, Result<String, ToolError>> {
            Box::pin(async move {
                let result = self
                    .target
                    .get()
                    .expect("the target is bound before the call")
                    .call_with_extensions(args, &ToolCallExtensions::new())
                    .await?;
                self.nested_returned.notify_one();
                self.finish.notified().await;
                Ok(result)
            })
        }
    }

    pub(super) fn bind_nested_call(
        target: Box<dyn ToolDyn>,
        others: Vec<Box<dyn ToolDyn>>,
    ) -> (
        Vec<Box<dyn ToolDyn>>,
        Arc<tokio::sync::Notify>,
        Arc<tokio::sync::Notify>,
    ) {
        let caller = NestedCaller {
            target: Arc::default(),
            nested_returned: Arc::default(),
            finish: Arc::default(),
        };
        let link = Arc::clone(&caller.target);
        let nested_returned = Arc::clone(&caller.nested_returned);
        let finish = Arc::clone(&caller.finish);
        let mut tools: Vec<Box<dyn ToolDyn>> = vec![Box::new(caller), target];
        tools.extend(others);
        let mut tools = bind(tools);
        assert!(link.set(tools.remove(1)).is_ok());
        (tools, nested_returned, finish)
    }

    #[cfg(all(unix, feature = "hooks"))]
    #[tokio::test]
    async fn a_nested_hook_rewrite_keeps_the_callers_exclusive_lease() {
        use crate::extras::hooks::decorator::wrap_all;
        use crate::extras::hooks::dispatcher::HookDispatcher;
        use crate::extras::hooks::settings::HooksConfig;

        struct GitProbe;

        impl ToolDyn for GitProbe {
            fn name(&self) -> String {
                "git".to_owned()
            }

            fn description(&self) -> String {
                String::new()
            }

            fn parameters(&self) -> serde_json::Value {
                serde_json::json!({"type": "object"})
            }

            fn call<'a>(&'a self, args: String) -> WasmBoxedFuture<'a, Result<String, ToolError>> {
                Box::pin(async move {
                    assert!(!test_lane_allows_another_reader());
                    Ok(args)
                })
            }
        }

        let root = crate::tests::OwnedTestDirectory::new("nested-lane-hook-rewrite");
        for (original, effective) in [("stage", "status"), ("status", "stage")] {
            let rewritten = serde_json::json!({"operation": effective});
            let output = serde_json::json!({"updatedInput": &rewritten});
            let hooks: HooksConfig = serde_json::from_value(serde_json::json!({
                "PreToolUse": [{"hooks": [{
                    "type": "command",
                    "command": "/bin/sh",
                    "args": ["-c", "printf '%s' \"$1\"", "hook", output.to_string()],
                    "trust": "trusted"
                }]}]
            }))
            .unwrap();
            let dispatcher = Arc::new(
                HookDispatcher::from_config_with_backend_and_root(&hooks, "none", root.path())
                    .unwrap(),
            );
            let mut target = wrap_all(vec![Box::new(GitProbe)], dispatcher, None, None);
            let (tools, _, finish) = bind_nested_call(target.remove(0), Vec::new());
            finish.notify_one();
            let args = serde_json::json!({"operation": original}).to_string();
            let result =
                tokio::time::timeout(std::time::Duration::from_secs(5), tools[0].call(args))
                    .await
                    .expect("nested hook must complete")
                    .unwrap();
            assert_eq!(result.lines().next().unwrap(), rewritten.to_string());
            assert!(result.contains("a PreToolUse hook rewrote this call's input"));
        }
    }

    #[tokio::test]
    async fn nested_exclusive_access_requires_a_same_lane_exclusive_lease() {
        for (outer_name, same_lane) in [("read", true), ("js", false)] {
            let outer = ConcurrencyBoundTool::new(
                Box::new(probe(outer_name).0),
                Lane::new(),
                &Default::default(),
                Arc::default(),
            );
            let nested_lane = if same_lane {
                outer.lane.clone()
            } else {
                Lane::new()
            };
            let target = ConcurrencyBoundTool::new(
                Box::new(probe("write").0),
                nested_lane.clone(),
                &Default::default(),
                Arc::default(),
            );
            // A second lane is occupied by an independent call. Holding the
            // first lane exclusively does not allow the target to run there.
            let _independent_writer = if same_lane {
                None
            } else {
                Some(nested_lane.acquire(true).await)
            };
            LANE.scope(outer.lease("{}").await, async {
                let lease = target.lease("{}");
                tokio::pin!(lease);
                assert!(futures::poll!(lease).is_pending());
            })
            .await;
        }
    }

    #[derive(Clone)]
    pub(super) struct ProbeTool {
        pub(super) name: &'static str,
        active: Arc<AtomicUsize>,
        maximum: Arc<AtomicUsize>,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }

    impl Tool for ProbeTool {
        const NAME: &'static str = "probe";
        type Error = Infallible;
        type Args = serde_json::Value;
        type Output = String;

        fn name(&self) -> String {
            self.name.to_owned()
        }

        fn description(&self) -> String {
            String::new()
        }

        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        async fn call(&self, _args: Self::Args) -> Result<Self::Output, Self::Error> {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.maximum.fetch_max(active, Ordering::SeqCst);
            self.entered.notify_one();
            self.release.notified().await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(self.name.to_owned())
        }
    }

    pub(super) fn probe(
        name: &'static str,
    ) -> (
        ProbeTool,
        Arc<tokio::sync::Notify>,
        Arc<tokio::sync::Notify>,
        Arc<AtomicUsize>,
    ) {
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let maximum = Arc::new(AtomicUsize::new(0));
        (
            ProbeTool {
                name,
                active: Arc::new(AtomicUsize::new(0)),
                maximum: Arc::clone(&maximum),
                entered: Arc::clone(&entered),
                release: Arc::clone(&release),
            },
            entered,
            release,
            maximum,
        )
    }

    #[tokio::test]
    async fn read_tools_share_the_lane() {
        let (first, first_entered, first_release, maximum) = probe("read");
        let mut second = first.clone();
        second.entered = Arc::clone(&first_entered);
        second.release = Arc::clone(&first_release);
        let tools = bind(vec![Box::new(first), Box::new(second)]);
        let joined = tokio::spawn(async move {
            let one = tools[0].call("{}".to_owned());
            let two = tools[1].call("{}".to_owned());
            tokio::join!(one, two)
        });

        first_entered.notified().await;
        first_entered.notified().await;
        first_release.notify_waiters();
        let _ = joined.await.unwrap();
        assert_eq!(maximum.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn web_tools_share_the_lane() {
        let (first, first_entered, first_release, maximum) = probe("web_fetch");
        let mut second = first.clone();
        second.name = "web_search";
        second.entered = Arc::clone(&first_entered);
        second.release = Arc::clone(&first_release);
        let tools = bind(vec![Box::new(first), Box::new(second)]);
        let joined = tokio::spawn(async move {
            let one = tools[0].call("{}".to_owned());
            let two = tools[1].call("{}".to_owned());
            tokio::join!(one, two)
        });
        first_entered.notified().await;
        first_entered.notified().await;
        first_release.notify_waiters();
        let _ = joined.await.unwrap();
        assert_eq!(maximum.load(Ordering::SeqCst), 2);
        assert_eq!(access_for("lsp_diagnostics"), ToolAccess::Write);
    }

    #[test]
    fn access_table_for_parallel_safe_tools() {
        for (name, args, expected) in [
            ("task", r#"{"prompts":["a"]}"#, ToolAccess::Read),
            (
                "task",
                r#"{"prompts":["a"],"agent_type":null}"#,
                ToolAccess::Read,
            ),
            (
                "task",
                r#"{"briefs":[{"objective":"x"}]}"#,
                ToolAccess::Read,
            ),
            // The built-in explorer named explicitly is the same as omitting it.
            (
                "task",
                r#"{"prompts":["a"],"agent_type":"explore"}"#,
                ToolAccess::Read,
            ),
            (
                "task",
                r#"{"prompts":["a"],"agent_type":7}"#,
                ToolAccess::Write,
            ),
            (
                "task",
                r#"{"prompts":["a"],"agent_type":"impl"}"#,
                ToolAccess::Write,
            ),
            (
                "task",
                r#"{"prompts":["a"],"resume":"c1"}"#,
                ToolAccess::Write,
            ),
            (
                "task",
                r#"{"prompts":["a"],"isolation":"worktree"}"#,
                ToolAccess::Write,
            ),
            (
                "task",
                r#"{"prompts":["a"],"base_ref":"main"}"#,
                ToolAccess::Write,
            ),
            ("task", "not json", ToolAccess::Write),
            ("task", "[]", ToolAccess::Write),
            ("git", r#"{"operation":"status"}"#, ToolAccess::Read),
            (
                "git",
                r#"{"operation":"diff","paths":["a"]}"#,
                ToolAccess::Read,
            ),
            ("git", r#"{"operation":"log"}"#, ToolAccess::Read),
            ("git", r#"{"operation":"show"}"#, ToolAccess::Read),
            (
                "git",
                r#"{"operation":"commit","message":"m"}"#,
                ToolAccess::Write,
            ),
            (
                "git",
                r#"{"operation":"restore","paths":["a"]}"#,
                ToolAccess::Write,
            ),
            ("git", r#"{"operation":"stage"}"#, ToolAccess::Write),
            ("git", r#"{"operation":7}"#, ToolAccess::Write),
            ("git", "{}", ToolAccess::Write),
            ("git", "not json", ToolAccess::Write),
            ("lsp_navigate", "{}", ToolAccess::Read),
            ("list_mcp_resources", "{}", ToolAccess::Read),
            ("read_mcp_resource", "{}", ToolAccess::Read),
            ("task_evidence", "{}", ToolAccess::Read),
            // Default closed: unknown and MCP-looking names stay exclusive.
            ("some_mcp_tool", "{}", ToolAccess::Write),
            ("lsp_diagnostics", "{}", ToolAccess::Write),
            ("shell", "{}", ToolAccess::Write),
        ] {
            assert_eq!(
                access_for_call(access_for(name), args),
                expected,
                "{name} {args}"
            );
        }
    }

    #[test]
    fn declared_read_only_personas_share_the_task_lane() {
        let personas = std::collections::HashSet::from(["explore".to_owned(), "review".to_owned()]);
        for (args, expected) in [
            (
                r#"{"prompts":["a"],"agent_type":"review"}"#,
                ToolAccess::Read,
            ),
            (
                r#"{"prompts":["a"],"agent_type":"impl"}"#,
                ToolAccess::Write,
            ),
            (
                r#"{"prompts":["a"],"agent_type":"review","resume":"c1"}"#,
                ToolAccess::Write,
            ),
        ] {
            assert_eq!(
                access_for_call_with(ToolAccess::Task, args, &personas),
                expected,
                "{args}"
            );
        }
    }

    #[tokio::test]
    async fn explicit_explore_task_calls_overlap_but_write_personas_serialize() {
        for (agent_type, expected_max) in [("explore", 2), ("impl", 1)] {
            let (first, entered, release, maximum) = probe("task");
            let mut second = first.clone();
            second.entered = Arc::clone(&entered);
            second.release = Arc::clone(&release);
            let tools = bind_with_personas(
                vec![Box::new(first), Box::new(second)],
                &std::collections::HashSet::new(),
                std::collections::HashSet::from(["explore".to_owned()]),
            );
            let args = format!(r#"{{"prompts":["a"],"agent_type":"{agent_type}"}}"#);
            let joined = tokio::spawn(async move {
                let one = tools[0].call(args.clone());
                let two = tools[1].call(args);
                tokio::join!(one, two)
            });
            entered.notified().await;
            let second_started =
                tokio::time::timeout(std::time::Duration::from_millis(100), entered.notified())
                    .await
                    .is_ok();
            assert_eq!(second_started, expected_max == 2, "{agent_type}");
            release.notify_waiters();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            release.notify_waiters();
            let _ = joined.await.unwrap();
            assert_eq!(maximum.load(Ordering::SeqCst), expected_max, "{agent_type}");
        }
    }

    #[tokio::test]
    async fn mcp_tool_shares_only_when_named_in_the_opt_in_set() {
        // Default closed: without the opt-in set the tool serializes.
        for (opted_in, expected_max) in [(false, 1), (true, 2)] {
            let (first, entered, release, maximum) = probe("srv_tool");
            let mut second = first.clone();
            second.entered = Arc::clone(&entered);
            second.release = Arc::clone(&release);
            let shared = if opted_in {
                std::collections::HashSet::from(["srv_tool".to_owned()])
            } else {
                std::collections::HashSet::new()
            };
            let tools = bind_with_shared(vec![Box::new(first), Box::new(second)], &shared);
            let joined = tokio::spawn(async move {
                let one = tools[0].call("{}".to_owned());
                let two = tools[1].call("{}".to_owned());
                tokio::join!(one, two)
            });
            entered.notified().await;
            let second_started =
                tokio::time::timeout(std::time::Duration::from_millis(100), entered.notified())
                    .await
                    .is_ok();
            assert_eq!(second_started, opted_in);
            release.notify_waiters();
            // Let a serialized second call start and finish.
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            release.notify_waiters();
            let _ = joined.await.unwrap();
            assert_eq!(maximum.load(Ordering::SeqCst), expected_max);
        }
    }

    #[tokio::test]
    async fn two_default_task_calls_overlap_but_persona_tasks_do_not() {
        let (first, entered, release, maximum) = probe("task");
        let mut second = first.clone();
        second.entered = Arc::clone(&entered);
        second.release = Arc::clone(&release);
        let tools = bind(vec![Box::new(first), Box::new(second)]);
        let joined = tokio::spawn(async move {
            let one = tools[0].call(r#"{"prompts":["a"]}"#.to_owned());
            let two = tools[1].call(r#"{"prompts":["b"]}"#.to_owned());
            tokio::join!(one, two)
        });
        entered.notified().await;
        tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
            .await
            .expect("second read-only task must start while the first runs");
        release.notify_waiters();
        let _ = joined.await.unwrap();
        assert_eq!(maximum.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn job_status_reads_share_and_stop_stays_exclusive() {
        for (args, expected) in [
            (r#"{"action":"wait","id":"job-1"}"#, ToolAccess::Read),
            (r#"{"action":"poll","id":"job-1"}"#, ToolAccess::Read),
            (r#"{"id":"job-1"}"#, ToolAccess::Read),
            (r#"{"action":"list"}"#, ToolAccess::Read),
            (r#"{"action":"stop","id":"job-1"}"#, ToolAccess::Write),
            (r#"{"action":"bogus"}"#, ToolAccess::Write),
            (r#"{"action":7}"#, ToolAccess::Write),
            ("not json", ToolAccess::Write),
            ("[]", ToolAccess::Write),
        ] {
            assert_eq!(
                access_for_call(access_for("job_status"), args),
                expected,
                "{args}"
            );
        }
        assert_eq!(
            access_for_call(access_for("shell"), r#"{"action":"wait"}"#),
            ToolAccess::Write
        );
    }

    #[tokio::test]
    async fn job_status_wait_does_not_block_a_concurrent_read() {
        let (wait, entered, release, maximum) = probe("job_status");
        let mut read = wait.clone();
        read.name = "read";
        let tools = bind(vec![Box::new(wait), Box::new(read)]);
        let joined = tokio::spawn(async move {
            let one = tools[0].call(r#"{"action":"wait","id":"job-1"}"#.to_owned());
            let two = tools[1].call("{}".to_owned());
            tokio::join!(one, two)
        });
        entered.notified().await;
        tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
            .await
            .expect("read must run while job_status wait holds a shared lease");
        release.notify_waiters();
        let _ = joined.await.unwrap();
        assert_eq!(maximum.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn job_status_stop_takes_the_exclusive_lane() {
        let (stop, entered, release, maximum) = probe("job_status");
        let mut read = stop.clone();
        read.name = "read";
        let tools = bind(vec![Box::new(stop), Box::new(read)]);
        let joined = tokio::spawn(async move {
            let one = tools[0].call(r#"{"action":"stop","id":"job-1"}"#.to_owned());
            let two = tools[1].call("{}".to_owned());
            tokio::join!(one, two)
        });
        entered.notified().await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), entered.notified())
                .await
                .is_err()
        );
        release.notify_one();
        entered.notified().await;
        release.notify_one();
        let _ = joined.await.unwrap();
        assert_eq!(maximum.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn unknown_and_mutating_tools_take_the_exclusive_lane() {
        let (first, entered, release, maximum) = probe("write");
        let mut second = first.clone();
        second.name = "mcp_unknown";
        let tools = bind(vec![Box::new(first), Box::new(second)]);
        let joined = tokio::spawn(async move {
            let one = tools[0].call("{}".to_owned());
            let two = tools[1].call("{}".to_owned());
            tokio::join!(one, two)
        });

        entered.notified().await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), entered.notified())
                .await
                .is_err()
        );
        release.notify_one();
        entered.notified().await;
        release.notify_one();
        let _ = joined.await.unwrap();
        assert_eq!(maximum.load(Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
mod usd_budget_boundary_tests {
    use super::*;
    use crate::spend::{Account, Ledger, PriceSnapshot, Receipt, RequestKind};
    use rig::tool::{Tool, ToolOutcome};
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct GatedEffect {
        calls: Arc<AtomicUsize>,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }
    impl Tool for GatedEffect {
        const NAME: &'static str = "write";
        type Args = serde_json::Value;
        type Error = Infallible;
        type Output = String;
        fn description(&self) -> String {
            "effect fixture".into()
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type":"object"})
        }
        async fn call(&self, _: Self::Args) -> Result<String, Infallible> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_one();
            self.release.notified().await;
            Ok("committed".into())
        }
    }
    #[tokio::test]
    async fn usd_budget_queued_dynamic_tool_rechecks_after_lane_with_exact_extensions() {
        let root = crate::tests::OwnedTestDirectory::new("cost-tool-lane");
        let account = Account::new("session", Some(1.0), 0.0).unwrap();
        let prices = PriceSnapshot::capture(Some((2.0, 4.0)), Default::default(), false);
        let ledger = Arc::new(Ledger::new(root.path()));
        let run = crate::spend::run::Run::fixture(account.clone(), ledger, "session", prices);
        run.prepare().await.unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let tools = bind(vec![Box::new(GatedEffect {
            calls: calls.clone(),
            entered: entered.clone(),
            release: release.clone(),
        })]);
        let task = tokio::spawn(async move {
            let extensions = run.extensions();
            let first = tools[0].call_structured("{}".into(), &extensions);
            let second = tools[0].call_structured("{}".into(), &extensions);
            tokio::join!(first, second)
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
            .await
            .unwrap();
        let receipt = Receipt::new(
            "session",
            "openai",
            "fixture",
            RequestKind::Turn,
            crate::event::UsageDelta {
                input_tokens: 1_000_000,
                ..Default::default()
            },
            prices,
        );
        account.observe(&receipt).unwrap();
        release.notify_one();
        let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(first.outcome(), ToolOutcome::Success));
        assert!(matches!(second.outcome(), ToolOutcome::Denied));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            second
                .model_output()
                .contains(crate::spend::run::BUDGET_STOP)
        );
        assert!(
            second.extensions().is_empty(),
            "denied effects have no mutation metadata"
        );
        assert_eq!(account.snapshot().recorded_spend(), 2.0);
    }
    #[tokio::test]
    async fn usd_budget_native_write_late_approval_cannot_mutate_or_leave_session_grant() {
        use crate::permission::ask::UserDecision;
        use crate::permission::checker::{CheckResult, PermissionChecker};
        use crate::permission::{PermissionConfigs, SecurityMode};
        let root = crate::tests::OwnedTestDirectory::new("cost-write-approval");
        let permission = Arc::new(std::sync::Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::from(crate::permission::PermissionConfig {
                    write: Some(crate::permission::ToolPerm::Simple(
                        crate::permission::Action::Ask,
                    )),
                    ..Default::default()
                }),
                SecurityMode::Standard,
                Some(root.path().to_path_buf()),
                Some(vec!["guarded".into(), "standard".into()]),
            )
            .unwrap(),
        ));
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let tools = bind(vec![Box::new(
            crate::agent::tools::write::WriteTool::new(Some(permission.clone()), Some(tx), None)
                .with_workspace_root(root.path().to_path_buf()),
        )]);
        let account = Account::new("session", Some(1.0), 0.0).unwrap();
        let prices = PriceSnapshot::capture(Some((2.0, 4.0)), Default::default(), false);
        let run = crate::spend::run::Run::fixture(
            account.clone(),
            Arc::new(Ledger::new(root.path())),
            "session",
            prices,
        );
        run.prepare().await.unwrap();
        let task = tokio::spawn(async move {
            tools[0]
                .call_structured(
                    serde_json::json!({"path":"late.txt","content":"effect","overwrite":false})
                        .to_string(),
                    &run.extensions(),
                )
                .await
        });
        let ask = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap()
            .into_permission();
        assert_eq!(ask.tool.as_str(), "write");
        account
            .observe(&Receipt::new(
                "session",
                "openai",
                "fixture",
                RequestKind::Turn,
                crate::event::UsageDelta {
                    input_tokens: 1_000_000,
                    ..Default::default()
                },
                prices,
            ))
            .unwrap();
        ask.reply
            .send(UserDecision::AllowAlways("late.txt".into()))
            .unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert!(!matches!(result.outcome(), ToolOutcome::Success));
        assert!(
            result
                .model_output()
                .contains(crate::spend::run::BUDGET_STOP)
        );
        assert!(!root.path().join("late.txt").exists());
        assert!(result.extensions().is_empty());
        assert!(matches!(
            permission
                .lock()
                .unwrap()
                .check_path("write", &root.path().join("late.txt").to_string_lossy()),
            CheckResult::Ask
        ));
    }
}

#[cfg(test)]
mod question_boundary_tests {
    use super::*;
    use crate::permission::ask::UserDecision;
    use crate::permission::checker::{CheckResult, PermissionChecker};
    use crate::permission::{Action, PermissionConfig, PermissionConfigs, SecurityMode, ToolPerm};
    #[tokio::test]
    async fn ask_user_parked_question_rejects_late_real_write_approval_before_grant_or_effect() {
        for parked in [false, true] {
            let root = crate::tests::OwnedTestDirectory::new("question-late-write");
            let permission = Arc::new(std::sync::Mutex::new(
                PermissionChecker::new(
                    &PermissionConfigs::from(PermissionConfig {
                        write: Some(ToolPerm::Simple(Action::Ask)),
                        ..Default::default()
                    }),
                    SecurityMode::Standard,
                    Some(root.path().to_path_buf()),
                    None,
                )
                .unwrap(),
            ));
            let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
            let tools = bind(vec![Box::new(
                crate::agent::tools::write::WriteTool::new(
                    Some(permission.clone()),
                    Some(sender),
                    None,
                )
                .with_workspace_root(root.path().to_path_buf()),
            )]);
            let turn = crate::question::QuestionTurn::default();
            let mut extensions = ToolCallExtensions::new();
            extensions.insert(turn.clone());
            let task = tokio::spawn(async move {
                tools[0]
                    .call_structured(
                        serde_json::json!({"path":"late.txt","content":"actual effect"})
                            .to_string(),
                        &extensions,
                    )
                    .await
            });
            let request = tokio::time::timeout(std::time::Duration::from_secs(3), receiver.recv())
                .await
                .unwrap()
                .unwrap()
                .into_permission();
            if parked {
                turn.require(crate::question::QuestionBatch(vec![
                    crate::question::Question {
                        question: "Clarify first".into(),
                        options: vec![],
                        allow_free_text: true,
                        multi_select: false,
                    },
                ]));
            }
            request
                .reply
                .send(UserDecision::AllowAlways("late.txt".into()))
                .unwrap();
            let outcome = tokio::time::timeout(std::time::Duration::from_secs(3), task)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(root.path().join("late.txt").exists(), !parked);
            assert_eq!(
                matches!(outcome.outcome(), rig::tool::ToolOutcome::Success),
                !parked
            );
            let policy = permission
                .lock()
                .unwrap()
                .check_path("write", &root.path().join("late.txt").to_string_lossy());
            assert_eq!(matches!(policy, CheckResult::Ask), parked);
            if parked {
                assert!(outcome.extensions().is_empty());
                assert!(outcome.model_output().contains("user answer"));
            }
        }
    }
}

#[cfg(test)]
mod prompt_release_tests {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use rig::tool::{Tool, ToolOutcome};

    use super::tests::{ProbeTool, bind_nested_call, probe};
    use super::*;
    use crate::permission::ask::{AskRequest, UserDecision, UserRequest};
    use crate::permission::checker::PermissionChecker;
    use crate::permission::{Action, PermissionConfig, PermissionConfigs, SecurityMode, ToolPerm};

    const WAIT: Duration = Duration::from_secs(3);

    fn asking_permission(root: &std::path::Path) -> crate::permission::checker::PermCheck {
        Arc::new(std::sync::Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::from(PermissionConfig {
                    write: Some(ToolPerm::Simple(Action::Ask)),
                    edit: Some(ToolPerm::Simple(Action::Ask)),
                    notebook_edit: Some(ToolPerm::Simple(Action::Ask)),
                    bash: Some(ToolPerm::Simple(Action::Ask)),
                    read: Some(ToolPerm::Simple(Action::Allow)),
                    ..Default::default()
                }),
                SecurityMode::Standard,
                Some(root.to_path_buf()),
                None,
            )
            .unwrap(),
        ))
    }

    async fn next_request(receiver: &mut tokio::sync::mpsc::Receiver<UserRequest>) -> AskRequest {
        tokio::time::timeout(WAIT, receiver.recv())
            .await
            .expect("permission request")
            .expect("ask channel open")
            .into_permission()
    }

    /// A mutating probe that asks through the real permission path (opted in)
    /// and then holds the lane until released.
    #[derive(Clone)]
    struct AskingProbe {
        permission: crate::permission::checker::PermCheck,
        ask_tx: crate::permission::ask::AskSender,
        probe: ProbeTool,
        name: &'static str,
        expect_lease_release: bool,
    }

    impl Tool for AskingProbe {
        const NAME: &'static str = "write";
        type Error = ToolError;
        type Args = serde_json::Value;
        type Output = String;

        fn name(&self) -> String {
            self.name.to_owned()
        }

        fn description(&self) -> String {
            String::new()
        }

        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
            let (checked, released) = prompt_unlocked(crate::agent::tools::check_perm(
                &Some(self.permission.clone()),
                &Some(self.ask_tx.clone()),
                "shell",
                "touch effect",
            ))
            .await;
            checked.map_err(|error| ToolError::ToolCallError(error.to_string().into()))?;
            assert_eq!(released, self.expect_lease_release);
            Tool::call(&self.probe, args)
                .await
                .map_err(|never| match never {})
        }
    }

    #[tokio::test]
    async fn a_nested_prompt_keeps_other_calls_waiting_until_js_finishes() {
        use futures::FutureExt;

        let root = crate::tests::OwnedTestDirectory::new("nested-lane-prompt");
        let (target, _, target_release, _) = probe("write");
        let (reader, reader_entered, reader_release, _) = probe("read");
        let (writer, writer_entered, writer_release, _) = probe("write");
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        let asking = AskingProbe {
            permission: asking_permission(root.path()),
            ask_tx: sender,
            probe: target,
            name: "write",
            expect_lease_release: false,
        };
        let (tools, nested_returned, finish) =
            bind_nested_call(Box::new(asking), vec![Box::new(reader), Box::new(writer)]);
        let tools = Arc::new(tools);
        let js_tools = Arc::clone(&tools);
        let js = tokio::spawn(async move { js_tools[0].call("{}".to_owned()).await });
        let request = next_request(&mut receiver).await;

        let mut read = tools[1].call("{}".to_owned());
        let mut write = tools[2].call("{}".to_owned());
        assert!(futures::poll!(&mut read).is_pending());
        assert!(futures::poll!(&mut write).is_pending());
        assert!(reader_entered.notified().now_or_never().is_none());
        assert!(writer_entered.notified().now_or_never().is_none());

        request.reply.send(UserDecision::AllowOnce).unwrap();
        target_release.notify_one();
        tokio::time::timeout(WAIT, nested_returned.notified())
            .await
            .expect("the approved nested call must return");
        assert!(futures::poll!(&mut read).is_pending());
        assert!(futures::poll!(&mut write).is_pending());
        assert!(reader_entered.notified().now_or_never().is_none());
        assert!(writer_entered.notified().now_or_never().is_none());

        finish.notify_one();
        tokio::time::timeout(WAIT, js)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        reader_release.notify_one();
        writer_release.notify_one();
        tokio::time::timeout(WAIT, async { tokio::try_join!(read, write) })
            .await
            .expect("both waiting calls must run after js returns")
            .unwrap();
    }

    #[tokio::test]
    async fn read_enters_while_a_mutating_call_awaits_approval_then_exclusivity_returns() {
        let root = crate::tests::OwnedTestDirectory::new("prompt-release-probe");
        let (probe, entered, release, maximum) = probe("write");
        let mut read = probe.clone();
        read.name = "read";
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let asking = AskingProbe {
            permission: asking_permission(root.path()),
            ask_tx: sender,
            probe: probe.clone(),
            name: "write",
            expect_lease_release: true,
        };
        let tools = Arc::new(bind(vec![Box::new(asking), Box::new(read.clone())]));
        let write_tools = Arc::clone(&tools);
        let write = tokio::spawn(async move { write_tools[0].call("{}".to_owned()).await });
        let request = next_request(&mut receiver).await;

        // The prompt is unanswered, yet a read from the same batch runs.
        let read_tools = Arc::clone(&tools);
        let first_read = tokio::spawn(async move { read_tools[1].call("{}".to_owned()).await });
        tokio::time::timeout(WAIT, entered.notified())
            .await
            .expect("read must enter while the write waits for approval");
        release.notify_one();
        first_read.await.unwrap().unwrap();
        assert_eq!(maximum.load(Ordering::SeqCst), 1);

        // After approval the write is exclusive again: a new read cannot enter.
        request.reply.send(UserDecision::AllowOnce).unwrap();
        tokio::time::timeout(WAIT, entered.notified())
            .await
            .expect("approved write proceeds");
        let read_tools = Arc::clone(&tools);
        let second_read = tokio::spawn(async move { read_tools[1].call("{}".to_owned()).await });
        assert!(
            tokio::time::timeout(Duration::from_millis(60), entered.notified())
                .await
                .is_err(),
            "the re-acquired lane must exclude reads while the write runs"
        );
        assert_eq!(maximum.load(Ordering::SeqCst), 1);
        release.notify_one();
        write.await.unwrap().unwrap();
        tokio::time::timeout(WAIT, entered.notified())
            .await
            .expect("read runs after the write finished");
        release.notify_one();
        second_read.await.unwrap().unwrap();
        assert_eq!(maximum.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn denied_prompt_returns_the_lane_and_reports_denial() {
        let root = crate::tests::OwnedTestDirectory::new("prompt-release-denied");
        let permission = asking_permission(root.path());
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let tools = Arc::new(bind(vec![
            Box::new(
                crate::agent::tools::write::WriteTool::new(Some(permission), Some(sender), None)
                    .with_workspace_root(root.path().to_path_buf()),
            ),
            Box::new(crate::agent::tools::read::ReadTool::new(
                None, None, None, 100,
            )),
        ]));
        let write_tools = Arc::clone(&tools);
        let write = tokio::spawn(async move {
            write_tools[0]
                .call(serde_json::json!({"path":"new.txt","content":"x"}).to_string())
                .await
        });
        let request = next_request(&mut receiver).await;
        request.reply.send(UserDecision::Deny).unwrap();
        assert!(write.await.unwrap().is_err());
        assert!(!root.path().join("new.txt").exists());
        // The exclusive lane is free again: a following write is not stuck.
        let again_tools = Arc::clone(&tools);
        let again = tokio::spawn(async move {
            again_tools[0]
                .call(serde_json::json!({"path":"again.txt","content":"x"}).to_string())
                .await
        });
        next_request(&mut receiver)
            .await
            .reply
            .send(UserDecision::AllowOnce)
            .unwrap();
        tokio::time::timeout(WAIT, again)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(root.path().join("again.txt").exists());
    }

    #[tokio::test]
    async fn real_read_runs_while_a_real_write_awaits_approval() {
        let root = crate::tests::OwnedTestDirectory::new("prompt-release-real-write");
        std::fs::write(root.path().join("existing.txt"), "hello\n").unwrap();
        let permission = asking_permission(root.path());
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let tools = Arc::new(bind(vec![
            Box::new(
                crate::agent::tools::write::WriteTool::new(
                    Some(permission.clone()),
                    Some(sender),
                    None,
                )
                .with_workspace_root(root.path().to_path_buf()),
            ),
            Box::new(
                crate::agent::tools::read::ReadTool::new(Some(permission), None, None, 100)
                    .with_workspace_root(root.path().to_path_buf()),
            ),
        ]));
        let write_tools = Arc::clone(&tools);
        let write = tokio::spawn(async move {
            write_tools[0]
                .call(serde_json::json!({"path":"fresh.txt","content":"new"}).to_string())
                .await
        });
        let request = next_request(&mut receiver).await;
        let read = tokio::time::timeout(
            WAIT,
            tools[1].call(serde_json::json!({"path":"existing.txt"}).to_string()),
        )
        .await
        .expect("read must not wait for the write prompt")
        .unwrap();
        assert!(read.contains("hello"));
        assert!(!root.path().join("fresh.txt").exists());
        request.reply.send(UserDecision::AllowOnce).unwrap();
        tokio::time::timeout(WAIT, write)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.path().join("fresh.txt")).unwrap(),
            "new"
        );
    }

    fn edit_args(search: &str, replace: &str) -> String {
        serde_json::json!({
            "path": "shared.txt",
            "block": format!("<<<<<<< SEARCH\n{search}\n=======\n{replace}\n>>>>>>> REPLACE"),
        })
        .to_string()
    }

    fn edit_tool(
        root: &std::path::Path,
        permission: &crate::permission::checker::PermCheck,
        sender: &crate::permission::ask::AskSender,
    ) -> Box<dyn ToolDyn> {
        Box::new(
            crate::agent::tools::edit::EditTool::new(
                Some(permission.clone()),
                Some(sender.clone()),
            )
            .with_workspace(root),
        )
    }

    #[tokio::test]
    async fn two_same_file_edits_needing_approval_run_in_call_order() {
        let root = crate::tests::OwnedTestDirectory::new("prompt-release-two-edits");
        let file = root.path().join("shared.txt");
        std::fs::write(&file, "one\ntwo\n").unwrap();
        let permission = asking_permission(root.path());
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let tools = Arc::new(bind(vec![
            edit_tool(root.path(), &permission, &sender),
            edit_tool(root.path(), &permission, &sender),
        ]));
        let extensions = Arc::new(ToolCallExtensions::new());
        let mut calls = Vec::new();
        for (index, (search, replace)) in [("one", "ONE"), ("two", "TWO")].into_iter().enumerate() {
            let tools = Arc::clone(&tools);
            let extensions = Arc::clone(&extensions);
            let args = edit_args(search, replace);
            calls.push(tokio::spawn(async move {
                tools[index].call_structured(args, &extensions).await
            }));
        }
        // Only the first prompt opens: the second edit waits for its turn.
        let first = next_request(&mut receiver).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(60), receiver.recv())
                .await
                .is_err(),
            "the second exclusive call must not prompt before the first finished"
        );
        first.reply.send(UserDecision::AllowOnce).unwrap();
        let first_result = tokio::time::timeout(WAIT, calls.remove(0))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(first_result.outcome(), ToolOutcome::Success));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "ONE\ntwo\n");

        next_request(&mut receiver)
            .await
            .reply
            .send(UserDecision::AllowOnce)
            .unwrap();
        let second_result = tokio::time::timeout(WAIT, calls.remove(0))
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(second_result.outcome(), ToolOutcome::Success),
            "{}",
            second_result.model_output()
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "ONE\nTWO\n");
    }

    #[tokio::test]
    async fn a_prompt_releases_the_lease_to_readers_only() {
        let root = crate::tests::OwnedTestDirectory::new("prompt-release-order");
        let (first_probe, first_entered, first_release, _) = probe("write");
        let (second_probe, second_entered, second_release, _) = probe("write");
        let (read_probe, read_entered, read_release, _) = probe("read");
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let asking = AskingProbe {
            permission: asking_permission(root.path()),
            ask_tx: sender,
            probe: first_probe,
            name: "write",
            expect_lease_release: true,
        };
        let tools = Arc::new(bind(vec![
            Box::new(asking),
            Box::new(second_probe),
            Box::new(read_probe),
        ]));
        let first_tools = Arc::clone(&tools);
        let first = tokio::spawn(async move { first_tools[0].call("{}".to_owned()).await });
        let request = next_request(&mut receiver).await;
        let second_tools = Arc::clone(&tools);
        let second = tokio::spawn(async move { second_tools[1].call("{}".to_owned()).await });
        let read_tools = Arc::clone(&tools);
        let reader = tokio::spawn(async move { read_tools[2].call("{}".to_owned()).await });

        // A read proceeds while the first write awaits approval ...
        tokio::time::timeout(WAIT, read_entered.notified())
            .await
            .expect("a read must run during the prompt");
        read_release.notify_one();
        reader.await.unwrap().unwrap();
        // ... but the second write stays out until the first has finished.
        assert!(
            tokio::time::timeout(Duration::from_millis(60), second_entered.notified())
                .await
                .is_err(),
            "a later exclusive call must not run during an earlier call's prompt"
        );
        request.reply.send(UserDecision::AllowOnce).unwrap();
        tokio::time::timeout(WAIT, first_entered.notified())
            .await
            .expect("approved write proceeds");
        first_release.notify_one();
        first.await.unwrap().unwrap();
        tokio::time::timeout(WAIT, second_entered.notified())
            .await
            .expect("the second write runs after the first");
        second_release.notify_one();
        second.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn external_replacement_between_prompt_and_approval_is_a_stale_identity_error() {
        let root = crate::tests::OwnedTestDirectory::new("prompt-release-external-edit");
        let file = root.path().join("shared.txt");
        std::fs::write(&file, "one\ntwo\n").unwrap();
        let permission = asking_permission(root.path());
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let tools = Arc::new(bind(vec![edit_tool(root.path(), &permission, &sender)]));
        let extensions = Arc::new(ToolCallExtensions::new());
        let call_tools = Arc::clone(&tools);
        let call_extensions = Arc::clone(&extensions);
        let call = tokio::spawn(async move {
            call_tools[0]
                .call_structured(edit_args("one", "ONE"), &call_extensions)
                .await
        });
        let request = next_request(&mut receiver).await;
        // Replace the file by rename, as an editor or another process would.
        let replacement = root.path().join("replacement.tmp");
        std::fs::write(&replacement, "external\ntwo\n").unwrap();
        std::fs::rename(&replacement, &file).unwrap();
        request.reply.send(UserDecision::AllowOnce).unwrap();
        let result = tokio::time::timeout(WAIT, call).await.unwrap().unwrap();
        assert!(!matches!(result.outcome(), ToolOutcome::Success));
        assert!(
            result
                .model_output()
                .contains("Path changed after permission check"),
            "{}",
            result.model_output()
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "external\ntwo\n");
    }

    #[tokio::test]
    async fn notebook_replaced_between_prompt_and_approval_is_a_stale_identity_error() {
        const NOTEBOOK: &str = r#"{"cells":[{"cell_type":"code","id":"a","metadata":{},"source":"x","outputs":[],"execution_count":null}],"metadata":{},"nbformat":4,"nbformat_minor":5}"#;
        let root = crate::tests::OwnedTestDirectory::new("prompt-release-notebook");
        let file = root.path().join("nb.ipynb");
        std::fs::write(&file, NOTEBOOK).unwrap();
        let permission = asking_permission(root.path());
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let workspace = crate::agent::tools::capture_workspace_binding(root.path().to_path_buf());
        let tools = Arc::new(bind(vec![Box::new(
            crate::agent::tools::notebook::NotebookTool::new(
                Some(permission),
                Some(sender),
                workspace,
                crate::agent::tools::ReadTracker::new(true),
                None,
                Default::default(),
            ),
        )]));
        let extensions = Arc::new(ToolCallExtensions::new());
        let call_tools = Arc::clone(&tools);
        let call_extensions = Arc::clone(&extensions);
        let call = tokio::spawn(async move {
            call_tools[0]
                .call_structured(
                    serde_json::json!({"path":"nb.ipynb","mode":"replace","cell_index":0,"source":"y"})
                        .to_string(),
                    &call_extensions,
                )
                .await
        });
        let request = next_request(&mut receiver).await;
        let external = NOTEBOOK.replace("\"x\"", "\"external\"");
        let replacement = root.path().join("replacement.tmp");
        std::fs::write(&replacement, &external).unwrap();
        std::fs::rename(&replacement, &file).unwrap();
        request.reply.send(UserDecision::AllowOnce).unwrap();
        let result = tokio::time::timeout(WAIT, call).await.unwrap().unwrap();
        assert!(!matches!(result.outcome(), ToolOutcome::Success));
        assert!(
            result
                .model_output()
                .contains("Path changed after permission check"),
            "{}",
            result.model_output()
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), external);
    }
}

#[cfg(test)]
mod rewritten_result_tests {
    use super::*;
    use rig::tool::ToolFailure;

    #[tokio::test]
    async fn rewritten_calls_tell_the_model_and_invalid_arguments_deny() {
        let ok = rewritten_result(
            ToolExecutionResult::success("file contents"),
            r#"{"path":"b.txt"}"#,
        )
        .await;
        assert!(ok.model_output().starts_with("[the approver changed"));
        assert!(ok.model_output().contains(r#"{"path":"b.txt"}"#));
        assert!(ok.model_output().ends_with("file contents"));

        let bad = rewritten_result(
            ToolExecutionResult::failed(
                "failed to parse tool arguments: unknown field cmd",
                ToolFailure::invalid_args("unknown field cmd"),
            ),
            r#"{"cmd":"ls"}"#,
        )
        .await;
        assert!(bad.model_output().contains("the call was not run"));
    }
}
