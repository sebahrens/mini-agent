use compact_str::CompactString;

/// A chargeable, provider-reported usage increment.
///
/// Runners reconcile a terminal aggregate against usage already observed for
/// the stream before constructing this value. Consumers can therefore add each
/// delta exactly once; terminal events never carry a second copy of usage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageDelta {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    /// Reported write tiers, never inferred from a requested TTL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation: Option<rig::completion::CacheCreationUsage>,
    pub tool_use_prompt_tokens: u64,
    /// Provider-hosted web searches billed on top of tokens (Anthropic
    /// `server_tool_use.web_search_requests`, OpenAI Responses `web_search_call`
    /// items). Priced per request, never per token.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub hosted_search_requests: u64,
    pub reasoning_tokens: u64,
    /// The cost the provider billed for this response in nano-USD (OpenRouter
    /// `usage.cost`); preferred over the price table when positive.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub reported_cost_nano_usd: u64,
}

impl UsageDelta {
    /// The provider-reported cost in USD when one was reported and positive.
    pub(crate) fn reported_cost(&self) -> Option<f64> {
        (self.reported_cost_nano_usd > 0).then(|| self.reported_cost_nano_usd as f64 / 1e9)
    }
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

impl UsageDelta {
    pub(crate) fn nonnegative_difference(self, previous: Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_sub(previous.input_tokens),
            output_tokens: self.output_tokens.saturating_sub(previous.output_tokens),
            total_tokens: self.total_tokens.saturating_sub(previous.total_tokens),
            cached_input_tokens: self
                .cached_input_tokens
                .saturating_sub(previous.cached_input_tokens),
            cache_creation_input_tokens: self
                .cache_creation_input_tokens
                .saturating_sub(previous.cache_creation_input_tokens),
            cache_creation: rig::completion::CacheCreationUsage::difference_optional(
                self.cache_creation_input_tokens,
                self.cache_creation,
                previous.cache_creation_input_tokens,
                previous.cache_creation,
            ),
            tool_use_prompt_tokens: self
                .tool_use_prompt_tokens
                .saturating_sub(previous.tool_use_prompt_tokens),
            hosted_search_requests: self
                .hosted_search_requests
                .saturating_sub(previous.hosted_search_requests),
            reasoning_tokens: self
                .reasoning_tokens
                .saturating_sub(previous.reasoning_tokens),
            reported_cost_nano_usd: self
                .reported_cost_nano_usd
                .saturating_sub(previous.reported_cost_nano_usd),
        }
    }

    pub fn has_values(self) -> bool {
        [
            self.input_tokens,
            self.output_tokens,
            self.total_tokens,
            self.cached_input_tokens,
            self.cache_creation_input_tokens,
            self.tool_use_prompt_tokens,
            self.hosted_search_requests,
            self.reasoning_tokens,
            self.reported_cost_nano_usd,
        ]
        .into_iter()
        .any(|count| count != 0)
    }

    /// Field-wise saturating sum, for totalling several reports of separate
    /// requests (never a stream's increments against its own aggregate).
    pub fn saturating_add(self, other: Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_add(other.input_tokens),
            output_tokens: self.output_tokens.saturating_add(other.output_tokens),
            total_tokens: self.total_tokens.saturating_add(other.total_tokens),
            cached_input_tokens: self
                .cached_input_tokens
                .saturating_add(other.cached_input_tokens),
            cache_creation_input_tokens: self
                .cache_creation_input_tokens
                .saturating_add(other.cache_creation_input_tokens),
            cache_creation: rig::completion::CacheCreationUsage::add_optional(
                self.cache_creation_input_tokens,
                self.cache_creation,
                other.cache_creation_input_tokens,
                other.cache_creation,
            ),
            tool_use_prompt_tokens: self
                .tool_use_prompt_tokens
                .saturating_add(other.tool_use_prompt_tokens),
            hosted_search_requests: self
                .hosted_search_requests
                .saturating_add(other.hosted_search_requests),
            reasoning_tokens: self.reasoning_tokens.saturating_add(other.reasoning_tokens),
            reported_cost_nano_usd: self
                .reported_cost_nano_usd
                .saturating_add(other.reported_cost_nano_usd),
        }
    }
}

#[derive(Debug, Clone)]
pub enum AgentEvent {
    SteerConsumed {
        messages: Vec<rig::completion::Message>,
        checkpoint: Option<crate::session::file_checkpoints::SteeringHandoff>,
    },
    #[cfg_attr(not(feature = "hooks"), allow(dead_code))]
    SteerRejected {
        reason: String,
    },
    Token(CompactString),
    Reasoning(CompactString),
    ToolCall {
        id: CompactString,
        name: CompactString,
        args: serde_json::Value,
    },
    /// The model is still writing the arguments of a tool call. `id` is the
    /// call's internal id (the one its `ToolCall` later carries); `bytes` is the
    /// argument text received so far. Emitted when the name arrives and then at
    /// most once per 4 KiB. Display only: never persisted. Clients without a
    /// live view ignore it.
    ToolCallArgsStreaming {
        id: CompactString,
        name: CompactString,
        bytes: usize,
    },
    /// A `PreToolUse` hook rewrote the call's input before it ran. `args` is
    /// what actually executes; the `ToolCall` (and the transcript) keep what the
    /// model proposed. Display only, so a client can show the effective call
    /// in the call's row (mini-agent-sskdu.263).
    #[cfg_attr(not(feature = "hooks"), allow(dead_code))]
    ToolInputRewritten {
        id: CompactString,
        name: CompactString,
        args: serde_json::Value,
    },
    ToolResult {
        id: CompactString,
        name: CompactString,
        output: CompactString,
        /// Validated literal image content, bound to this exact correlated result.
        images: Vec<crate::session::tool_image::PersistedToolImage>,
        /// The tool failed, was denied, or its outcome is unknown. Clients that
        /// report tool status (ACP) mark such calls failed.
        #[cfg_attr(not(feature = "acp"), allow(dead_code))]
        is_error: bool,
    },
    /// Display-only, throttled preview of a running foreground tool call's
    /// output (currently `shell`), bound to the call's internal id. It is
    /// never persisted or shown to the model: the call's `ToolResult` stays
    /// the only record. Clients without a live view ignore it.
    ToolProgress {
        id: CompactString,
        text: CompactString,
    },
    /// Native successful mutation metadata, bound by the SDK hook to the
    /// exact internal call. Never reconstructed from model-visible text.
    FileMutation {
        id: CompactString,
        name: CompactString,
        diff: crate::agent::tools::mutation_diff::MutationDiff,
    },
    /// The runner has honored a UI compaction request only after every
    /// in-flight tool result is correlated into this structured transcript.
    CompactionBoundary {
        interactions: Vec<rig::message::Message>,
    },
    /// A run-scoped guard replaced or skipped a repetitive tool call. The
    /// ordinary `ToolResult` is still emitted and persisted; this event gives
    /// interactive clients an explicit diagnostic without parsing it.
    ToolLoop {
        name: CompactString,
        message: CompactString,
    },
    #[cfg(feature = "subagents")]
    SubagentToolCall {
        name: CompactString,
        args: serde_json::Value,
        /// Internal id of the outer `task` call this child call belongs to,
        /// when the emitting task could tell (display attribution only).
        #[cfg_attr(not(feature = "acp"), allow(dead_code))]
        outer: Option<CompactString>,
    },
    #[cfg(feature = "subagents")]
    SubagentStarted {
        agent_type: CompactString,
        source: CompactString,
        /// Internal id of the outer `task` call, when known.
        #[cfg_attr(not(feature = "acp"), allow(dead_code))]
        outer: Option<CompactString>,
    },
    /// A terminal failure, with the canonical messages for work that already
    /// completed in this turn. A tool effect can happen and a later provider
    /// failure end the turn; a client that commits history only on `Done`
    /// would otherwise have no record of the effect.
    Error {
        message: CompactString,
        #[cfg_attr(not(feature = "acp"), allow(dead_code))]
        interactions: Vec<rig::completion::Message>,
    },
    /// Why the terminal event that follows ends the turn short, as a typed
    /// reason a client maps to a protocol stop reason without matching message
    /// text (mini-agent-nvnkx.273). Sent right before `Done` or `Error`.
    #[cfg_attr(not(feature = "acp"), allow(dead_code))]
    StopCause(StopCause),
    /// The run was cancelled (session/cancel, connection teardown). Carries the
    /// transcript of the work that already happened, calls without a result
    /// closed as unknown and a host marker, so a client can keep the prompt and
    /// the effects in history instead of rolling the turn back
    /// (mini-agent-nvnkx.272). Sent best-effort: a full channel drops it.
    Interrupted {
        #[cfg_attr(not(feature = "acp"), allow(dead_code))]
        interactions: Vec<rig::completion::Message>,
    },
    /// Completed progress retained while the exact main turn waits for a new
    /// ordinary user message. This is data, never an approval or live reply.
    AwaitingUser {
        question: Box<crate::question::QuestionRequired>,
        interactions: Vec<rig::completion::Message>,
    },
    Retrying {
        attempt: usize,
        max: usize,
        /// The sleep before this retry, including any provider wait hint.
        delay_ms: u64,
        /// Short cause ("rate limited", "network error", ...); empty if unknown.
        reason: String,
    },
    /// The provider stopped a response at its output-token limit. Display-only
    /// notice; the runner continues the turn or ends it as the message says.
    OutputTruncated {
        message: CompactString,
    },
    /// The runner starts a continuation with a host-authored instruction that
    /// carries information (a failed verification, a blocking `Stop` hook, an
    /// output-truncation notice). Clients that persist history as it streams
    /// store it here, at the point it happened, instead of at commit
    /// (mini-agent-nvnkx.11). `flush_response` means the answer streamed so
    /// far was complete and is replaced, not continued, by the next stream.
    HostInstruction {
        text: CompactString,
        flush_response: bool,
    },
    Verification {
        attempt: u32,
        max: u32,
        passed: bool,
        output: CompactString,
    },
    /// The sole chargeable usage stream. A delta usually represents one
    /// provider completion call; it can also be a terminal reconciliation when
    /// an adapter reports only an aggregate.
    UsageDelta {
        usage: UsageDelta,
        /// True when this delta is also a complete single-call usage snapshot
        /// suitable for context pressure/calibration. A partial terminal
        /// reconciliation remains chargeable but must not replace the last
        /// complete context observation.
        context_complete: bool,
        /// True only when the interactive runner is parked before continuing
        /// this provider/tool loop and requires a UI boundary decision.
        awaits_compaction_decision: bool,
    },
    Done {
        response: CompactString,
        /// Canonical Rig messages produced during this completed turn. Tool
        /// call/result IDs come from the provider, so downstream history users
        /// never need to reconstruct model interactions from display events.
        interactions: Vec<rig::completion::Message>,
    },
}

/// Why a turn ended short of a normal completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopCause {
    /// The agent used its whole per-prompt model-call budget.
    TurnLimit,
    /// The cumulative token budget of the turn was spent.
    TokenBudget,
    /// The provider cut the output off at its token limit and the automatic
    /// continuations were spent.
    OutputTruncated,
}

/// User-visible text for a provider retry, naming the actual wait so a
/// long provider `Retry-After` does not look like a hang.
/// Waits at least this long (ms) get a live statusline countdown.
pub const RETRY_COUNTDOWN_MIN_MS: u64 = 10_000;

pub fn retry_notice_text(attempt: usize, max: usize, delay_ms: u64, reason: &str) -> String {
    let secs = delay_ms as f64 / 1000.0;
    let prefix = if reason.is_empty() {
        String::new()
    } else {
        format!("{reason}; ")
    };
    if delay_ms >= 10_000 {
        format!("{prefix}retrying in {secs:.0}s... ({attempt}/{max}), Esc to cancel")
    } else {
        format!("{prefix}retrying in {secs:.1}s... ({attempt}/{max})")
    }
}

impl AgentEvent {
    /// A terminal failure that happened after `interactions` already completed.
    pub fn error_with(
        message: impl Into<CompactString>,
        interactions: Vec<rig::completion::Message>,
    ) -> Self {
        Self::Error {
            message: message.into(),
            interactions,
        }
    }
}

/// Events emitted by an isolated `/btw` side-question run. Kept as a separate
/// type from [`AgentEvent`] so that a side-question result can never be routed
/// through `handle_agent_event` (which mutates the session): the type system
/// enforces that `/btw` leaves no trace in conversation history.
#[derive(Debug, Clone)]
pub enum BtwEvent {
    Done {
        id: u32,
        response: CompactString,
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: u64,
        cache_creation_input_tokens: u64,
    },
    Error {
        id: u32,
        message: CompactString,
    },
}

#[cfg(any(feature = "loop", feature = "goal"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ValidationOperationId(pub(crate) u64);

/// A goal round's verification finished off the event loop.
///
/// Checks and a judge call can each take many seconds. Running them inside the
/// turn handler would hold the event loop and make the interface unresponsive,
/// including to an interrupt, so they run on their own task and come back as
/// an event.
#[cfg(feature = "goal")]
#[derive(Debug, Clone)]
pub(crate) struct GoalVerificationEvent {
    pub operation_id: ValidationOperationId,
    pub checks: Option<crate::extras::goal::gate::CheckOutcome>,
    pub judge: Option<crate::extras::goal::gate::JudgeOutcome>,
    /// Tokens the judge call spent, for the goal's token total and budget.
    pub judge_tokens: u64,
    /// The judge call's usage priced at the judge model's own rates, charged
    /// to the session whether or not the result still applies.
    pub judge_charge: Option<crate::extras::goal::judge::JudgeCharge>,
    /// The operator stopped the check while it was running. Nothing was proved
    /// either way, so the round settles as interrupted rather than judged on a
    /// command that was cancelled.
    pub interrupted: bool,
}

#[derive(Debug, Clone)]
pub enum UserEvent {
    #[cfg(feature = "mcp")]
    McpAdminDone {
        id: u64,
    },
    Key(crossterm::event::KeyEvent),
    ScrollUp,
    ScrollDown,
    /// Shift/Ctrl + wheel: one transcript page per notch.
    ScrollPageUp,
    ScrollPageDown,
    Resize,
    Paste(String),
    // Sent only from the non-test opener; tests construct it directly.
    #[cfg_attr(test, allow(dead_code))]
    LinkOpenFailed(String),
    /// A line for the user from a background component (a panicked task, a
    /// failed formatter): shown in the feed without touching the run state.
    Notice(String),
    /// A background `/share confirm` upload finished: the gist or the error.
    #[cfg(feature = "export")]
    ShareDone {
        id: u64,
        result: Result<crate::extras::export::GistShare, String>,
    },
    /// Boxed: this variant carries a whole verification result, and
    /// `UserEvent` is held in the interactive future the startup path builds on
    /// the stack. A regression test runs the binary under the 1 MiB Windows
    /// default stack.
    #[cfg(feature = "goal")]
    GoalVerificationDone(Box<GoalVerificationEvent>),
    MouseDown {
        row: u16,
        col: u16,
    },
    MouseDrag {
        row: u16,
        col: u16,
    },
    MouseUp {
        row: u16,
        col: u16,
    },
    /// Leave the TUI in an orderly way (termination signal, lost terminal):
    /// stop any run, save the session and restore the terminal.
    Quit,
}

#[cfg(test)]
mod hosted_search_tests {
    use super::UsageDelta;

    #[test]
    fn hosted_search_requests_are_counted_diffed_summed_and_serialized_only_when_set() {
        let usage = UsageDelta {
            hosted_search_requests: 3,
            reported_cost_nano_usd: 0,
            ..Default::default()
        };
        assert!(usage.has_values(), "a search alone is reported usage");
        assert_eq!(
            usage
                .nonnegative_difference(UsageDelta {
                    hosted_search_requests: 1,
                    reported_cost_nano_usd: 0,
                    ..Default::default()
                })
                .hosted_search_requests,
            2
        );
        assert_eq!(
            usage.saturating_add(usage).hosted_search_requests,
            6,
            "separate requests add"
        );
        let json = serde_json::to_string(&usage).unwrap();
        assert!(json.contains("\"hosted_search_requests\":3"), "{json}");
        assert_eq!(serde_json::from_str::<UsageDelta>(&json).unwrap(), usage);
        // Rows written before the field existed still decode; zero is omitted.
        let plain = serde_json::to_string(&UsageDelta::default()).unwrap();
        assert!(!plain.contains("hosted_search"), "{plain}");
        assert_eq!(
            serde_json::from_str::<UsageDelta>(&plain).unwrap(),
            UsageDelta::default()
        );
    }
}
