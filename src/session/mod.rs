#[cfg(feature = "subagents")]
pub(crate) mod background_observation;
pub(crate) mod catalogue;
pub mod chat_history;
pub(crate) mod compaction;
pub(crate) mod compaction_images;
pub(crate) mod compaction_run;
pub(crate) mod environment;
pub(crate) mod file_checkpoints;
pub mod lock;
pub(crate) mod native_publication;
pub(crate) mod native_replay;
pub mod storage;
pub mod title;
pub(crate) mod tool_image;
pub(crate) mod turn_journal;
pub(crate) mod user;
pub(crate) mod workspace_snapshots;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

use compact_str::CompactString;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// RFC 3339 text for a UTC instant in the exact shape older builds wrote:
/// `+00:00` offset and a fraction trimmed to 0, 3, 6 or
/// 9 digits. Persisted session files carry these strings, so the format must
/// not drift.
pub(crate) fn rfc3339_utc(ts: jiff::Timestamp) -> String {
    let base = ts.strftime("%Y-%m-%dT%H:%M:%S").to_string();
    let nanos = ts.subsec_nanosecond();
    if nanos == 0 {
        format!("{base}+00:00")
    } else if nanos % 1_000_000 == 0 {
        format!("{base}.{:03}+00:00", nanos / 1_000_000)
    } else if nanos % 1_000 == 0 {
        format!("{base}.{:06}+00:00", nanos / 1_000)
    } else {
        format!("{base}.{nanos:09}+00:00")
    }
}

/// Seconds elapsed since an RFC 3339 timestamp (negative when it is in the
/// future), or `None` when the text does not parse.
pub(crate) fn seconds_since_rfc3339(text: &str) -> Option<i64> {
    let then: jiff::Timestamp = text.parse().ok()?;
    Some(jiff::Timestamp::now().duration_since(then).as_secs())
}

pub const TOOL_RESULT_SAVE_THRESHOLD: usize = 12_000;
pub const TOOL_RESULT_HEAD_CHARS: usize = 2_000;
pub const TOOL_RESULT_TAIL_CHARS: usize = 8_000;

/// Generic spill bound for textual tool results that do not bound
/// themselves (mini-agent-bjiqr): results over `threshold` characters keep
/// `head` + `tail` characters inline and spill the rest. The defaults
/// ([`Default`]) are the historical 12,000 / 2,000 / 8,000.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolResultSpillLimits {
    pub threshold: usize,
    pub head: usize,
    pub tail: usize,
}

impl Default for ToolResultSpillLimits {
    fn default() -> Self {
        Self {
            threshold: TOOL_RESULT_SAVE_THRESHOLD,
            head: TOOL_RESULT_HEAD_CHARS,
            tail: TOOL_RESULT_TAIL_CHARS,
        }
    }
}

impl ToolResultSpillLimits {
    /// Smallest accepted threshold; smaller values are raised to it.
    pub const MIN_THRESHOLD: usize = 1_000;
    /// Largest accepted threshold (characters).
    pub const MAX_THRESHOLD: usize = 1_000_000;
    /// Upper bound of the window-scaled default threshold.
    pub const MAX_SCALED_THRESHOLD: usize = 50_000;

    /// Default limits for a context window: a tenth of the window in
    /// characters (about a fortieth of it in tokens), never below the
    /// historical 12,000 nor above 50,000; head and tail keep the historical
    /// 1:4 split of five sixths of the threshold.
    pub fn for_window(context_window: u64) -> Self {
        let scaled = usize::try_from(context_window / 10).unwrap_or(usize::MAX);
        let threshold = scaled.clamp(TOOL_RESULT_SAVE_THRESHOLD, Self::MAX_SCALED_THRESHOLD);
        Self::proportional(threshold)
    }

    fn proportional(threshold: usize) -> Self {
        Self {
            threshold,
            head: threshold / 6,
            tail: threshold * 2 / 3,
        }
    }

    /// Apply explicit overrides. The threshold is clamped to
    /// `[MIN_THRESHOLD, MAX_THRESHOLD]`; an explicit head or tail keeps its
    /// value, and when head + tail would not stay below the threshold both
    /// are scaled back to the proportional split, so truncation always
    /// shortens the result.
    pub fn with_overrides(
        self,
        threshold: Option<u64>,
        head: Option<u64>,
        tail: Option<u64>,
    ) -> Self {
        let as_usize = |value: u64| usize::try_from(value).unwrap_or(usize::MAX);
        let mut limits = match threshold {
            Some(threshold) => Self::proportional(
                as_usize(threshold).clamp(Self::MIN_THRESHOLD, Self::MAX_THRESHOLD),
            ),
            None => self,
        };
        if let Some(head) = head {
            limits.head = as_usize(head);
        }
        if let Some(tail) = tail {
            limits.tail = as_usize(tail);
        }
        if limits.head.saturating_add(limits.tail) >= limits.threshold {
            let fallback = Self::proportional(limits.threshold);
            limits.head = fallback.head;
            limits.tail = fallback.tail;
        }
        limits
    }
}

/// These built-ins enforce their own documented line, byte, or result caps.
/// Applying the generic spill cap again would lose their continuation contract.
/// `task` renders its reports within `task_max_report_bytes` per child and
/// `task_max_output_bytes` per call; those caps, not this generic threshold,
/// decide what the parent sees inline.
pub(crate) fn tool_result_is_self_bounded(name: &str) -> bool {
    matches!(
        name,
        "read"
            | "shell"
            | "grep"
            | "find_files"
            | "list_dir"
            | "js"
            | "web_fetch"
            | "web_search"
            | "task"
            | "task_evidence"
            | "git"
            | "job_status"
    )
}
/// Count-only pruning is opt-in. The normal context-budget compactor decides
/// when verbatim history must be summarized; the ninth result is not a boundary.
pub const DEFAULT_KEEP_RECENT_TOOL_RESULTS: usize = usize::MAX;
pub const CLEARED_TOOL_RESULT_NOTICE: &str =
    "[result cleared: old tool output omitted from the live context; re-run the tool if needed]";

#[derive(Debug)]
struct PendingToolResultSpill {
    path: std::path::PathBuf,
    correlation_ids: Vec<String>,
    output_key: (String, [u8; 32]),
}

#[derive(Debug, Default)]
struct PendingToolResultSpills {
    by_id: HashMap<String, VecDeque<Arc<PendingToolResultSpill>>>,
    by_output: HashMap<(String, [u8; 32]), VecDeque<Arc<PendingToolResultSpill>>>,
}

/// Process-local handoff from the pre-model tool-result hook to transcript
/// persistence. Correlation IDs are framework-owned, so artifact paths never
/// need to be recovered by parsing or trusting model-visible tool output.
#[derive(Clone, Debug, Default)]
pub(crate) struct ToolResultSpillStore {
    pending: Arc<Mutex<PendingToolResultSpills>>,
    /// Generic spill limits the live hook uses. Shared with the session that
    /// owns the store, so transcript persistence and resume replay bound
    /// results exactly as the live turn did (mini-agent-lh2pe).
    limits: Arc<Mutex<ToolResultSpillLimits>>,
}

impl ToolResultSpillStore {
    /// Record the configured generic spill limits for this session.
    pub(crate) fn set_limits(&self, limits: ToolResultSpillLimits) {
        *self
            .limits
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = limits;
    }

    /// The generic spill limits in force (historical defaults until set).
    pub(crate) fn limits(&self) -> ToolResultSpillLimits {
        *self
            .limits
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn register(
        &self,
        internal_call_id: &str,
        provider_call_id: Option<&str>,
        tool_name: &str,
        model_output: &str,
        path: std::path::PathBuf,
    ) {
        let mut correlation_ids = vec![internal_call_id.to_owned()];
        if let Some(provider_call_id) = provider_call_id
            && !provider_call_id.is_empty()
            && provider_call_id != internal_call_id
        {
            correlation_ids.push(provider_call_id.to_owned());
        }
        self.register_correlated(correlation_ids, tool_name, model_output, path);
    }

    /// Native self-bounded tools cannot see SDK call ids in `Tool::call`.
    /// Their unique opaque artifact pointer binds this complete output hash;
    /// persistence consumes the existing exact-output fallback, without parsing
    /// model output or inventing a framework correlation id.
    pub(crate) fn register_output(
        &self,
        tool_name: &str,
        model_output: &str,
        path: std::path::PathBuf,
    ) {
        self.register_correlated(Vec::new(), tool_name, model_output, path);
    }

    fn register_correlated(
        &self,
        correlation_ids: Vec<String>,
        tool_name: &str,
        model_output: &str,
        path: std::path::PathBuf,
    ) {
        let output_key = (tool_name.to_owned(), sha256(model_output));
        let spill = Arc::new(PendingToolResultSpill {
            path,
            correlation_ids: correlation_ids.clone(),
            output_key: output_key.clone(),
        });
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for id in correlation_ids {
            pending
                .by_id
                .entry(id)
                .or_default()
                .push_back(spill.clone());
        }
        pending
            .by_output
            .entry(output_key)
            .or_default()
            .push_back(spill);
    }

    fn take(
        &self,
        correlation_id: &str,
        tool_name: &str,
        output: &str,
    ) -> Option<std::path::PathBuf> {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let spill = if correlation_id.is_empty() {
            None
        } else {
            pending
                .by_id
                .get_mut(correlation_id)
                .and_then(VecDeque::pop_front)
        }
        .or_else(|| {
            pending
                .by_output
                .get_mut(&(tool_name.to_owned(), sha256(output)))
                .and_then(VecDeque::pop_front)
        })?;
        for id in &spill.correlation_ids {
            let mut remove_key = false;
            if let Some(queue) = pending.by_id.get_mut(id) {
                queue.retain(|candidate| !Arc::ptr_eq(candidate, &spill));
                remove_key = queue.is_empty();
            }
            if remove_key {
                pending.by_id.remove(id);
            }
        }
        let mut remove_output_key = false;
        if let Some(queue) = pending.by_output.get_mut(&spill.output_key) {
            queue.retain(|candidate| !Arc::ptr_eq(candidate, &spill));
            remove_output_key = queue.is_empty();
        }
        if remove_output_key {
            pending.by_output.remove(&spill.output_key);
        }
        Some(spill.path.clone())
    }
}

fn sha256(value: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(value.as_bytes()).into()
}

/// Identity prefix for a subagent tool-call record.
///
/// A subagent record describes a tool a *nested* agent ran, never a call the
/// parent model made, so its identity is deliberately outside every namespace
/// a parent identity can occupy: provider ids (`toolu_...`, `call_...`,
/// `fc_...`) and rig's `internal_<uuid>` lifecycle ids.
pub(crate) const SUBAGENT_TOOL_CALL_ID_PREFIX: &str = "subagent_call_";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    User,
    Assistant,
    System,
    ToolCall,
    ToolResult,
    SubagentToolCall,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "UncheckedSessionMessage")]
pub struct SessionMessage {
    /// Ordered canonical text/image payload; absent for legacy text-only rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) user: Option<user::PersistedUserMessage>,
    /// Bounded historical preview of a committed native mutation. This is
    /// display data, never current-filesystem or permission authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) recorded_diff: Option<crate::agent::tools::mutation_diff::MutationDiff>,
    pub role: MessageRole,
    pub content: CompactString,
    pub estimated_tokens: u64,
    /// Stable internal identity for auditable call/result correlation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<CompactString>,
    /// Model-visible structured payload for resumable tool history. `content`
    /// remains the bounded, human-readable transcript used by exports and the
    /// UI; legacy sessions simply omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<PersistedToolMessage>,
}

#[derive(Deserialize)]
struct UncheckedSessionMessage {
    #[serde(default)]
    user: Option<user::PersistedUserMessage>,
    #[serde(default)]
    recorded_diff: Option<crate::agent::tools::mutation_diff::MutationDiff>,
    role: MessageRole,
    #[serde(default)]
    content: Option<CompactString>,
    /// Storage form of a tool-result row whose `content` is
    /// `prefix + tool.output`: the shared output is written once.
    #[serde(default)]
    content_prefix: Option<CompactString>,
    estimated_tokens: u64,
    #[serde(default)]
    tool_call_id: Option<CompactString>,
    #[serde(default)]
    tool: Option<PersistedToolMessage>,
}

/// Wire shape of [`SessionMessage`]. The canonical form (what every digest,
/// export and in-memory comparison sees) always carries `content` and never
/// `content_prefix`, byte-identical to the former derived encoding.
#[derive(Serialize)]
struct SessionMessageRepr<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    user: &'a Option<user::PersistedUserMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded_diff: &'a Option<crate::agent::tools::mutation_diff::MutationDiff>,
    role: MessageRole,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_prefix: Option<&'a str>,
    estimated_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: &'a Option<CompactString>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool: &'a Option<PersistedToolMessage>,
}

thread_local! {
    /// Set only while the session file bytes are produced (see
    /// [`storage::serialize_session_for_storage`]); every other serialization,
    /// including all digests, stays canonical.
    static STORAGE_ENCODING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Tool outputs below this size are not worth a second field.
const STORAGE_DEDUP_MIN_OUTPUT_BYTES: usize = 64;

pub(crate) struct StorageEncodingGuard(bool);

impl StorageEncodingGuard {
    pub(crate) fn enable() -> Self {
        Self(STORAGE_ENCODING.with(|flag| flag.replace(true)))
    }
}

impl Drop for StorageEncodingGuard {
    fn drop(&mut self) {
        STORAGE_ENCODING.with(|flag| flag.set(self.0));
    }
}

impl Serialize for SessionMessage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut content = Some(self.content.as_str());
        let mut content_prefix = None;
        if self.role == MessageRole::ToolResult
            && self.user.is_none()
            && let Some(PersistedToolMessage::Result { output, .. }) = &self.tool
            && output.len() >= STORAGE_DEDUP_MIN_OUTPUT_BYTES
            && STORAGE_ENCODING.with(std::cell::Cell::get)
            && let Some(prefix) = self.content.strip_suffix(output.as_str())
        {
            content = None;
            content_prefix = Some(prefix);
        }
        SessionMessageRepr {
            user: &self.user,
            recorded_diff: &self.recorded_diff,
            role: self.role,
            content,
            content_prefix,
            estimated_tokens: self.estimated_tokens,
            tool_call_id: &self.tool_call_id,
            tool: &self.tool,
        }
        .serialize(serializer)
    }
}

impl TryFrom<UncheckedSessionMessage> for SessionMessage {
    type Error = &'static str;
    fn try_from(value: UncheckedSessionMessage) -> Result<Self, Self::Error> {
        let content = match (value.content, value.content_prefix) {
            (Some(content), None) => content,
            (None, Some(prefix)) => match &value.tool {
                Some(PersistedToolMessage::Result { output, .. })
                    if value.role == MessageRole::ToolResult && value.user.is_none() =>
                {
                    let mut content = CompactString::new(prefix.as_str());
                    content.push_str(output);
                    content
                }
                _ => return Err("session row has a content prefix without a tool result"),
            },
            (None, None) => return Err("session row has no content"),
            (Some(_), Some(_)) => return Err("session row has both content and a content prefix"),
        };
        let message = Self {
            user: value.user,
            recorded_diff: value.recorded_diff,
            role: value.role,
            content,
            estimated_tokens: value.estimated_tokens,
            tool_call_id: value.tool_call_id,
            tool: value.tool,
        };
        message.validate_user()?;
        Ok(message)
    }
}

/// Whether `text` is the host's own continuation prompt after a context
/// relief (current or earlier wording), which is persisted as a `User` record
/// but is not the user's words (mini-agent-sskdu.237).
pub(crate) fn is_continuation_prompt(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with("[Earlier context was compacted to save space")
        || text.starts_with("[Context was compacted to save space")
}

impl SessionMessage {
    /// A `User` record carrying the user's own words, not a host continuation.
    pub(crate) fn is_user_authored(&self) -> bool {
        self.role == MessageRole::User && !is_continuation_prompt(&self.content)
    }

    pub(crate) fn validate_user(&self) -> Result<(), &'static str> {
        self.validate_user_with(false)
    }
    /// Save-time form: user rows were fully validated when built or decoded.
    pub(crate) fn validate_user_stored(&self) -> Result<(), &'static str> {
        self.validate_user_with(true)
    }
    fn validate_user_with(&self, stored: bool) -> Result<(), &'static str> {
        if let Some(PersistedToolMessage::Result { images, .. }) = &self.tool {
            tool_image::validate_images(images)?;
            if !images.is_empty()
                && (self.role != MessageRole::ToolResult
                    || self.tool_call_id.as_ref().is_none_or(|id| id.is_empty())
                    || self.user.is_some())
            {
                return Err("canonical tool images do not match their session row");
            }
        }
        if let Some(user) = &self.user {
            if stored {
                user.validate_stored()?;
            } else {
                user.validate()?;
            }
            if self.role != MessageRole::User
                || self.tool.is_some()
                || self.tool_call_id.is_some()
                || self.recorded_diff.is_some()
                || self.content.as_str() != user.literal_text()
            {
                return Err("canonical user payload does not match its session row");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PersistedToolMessage {
    Call {
        name: CompactString,
        arguments: serde_json::Value,
    },
    Result {
        output: CompactString,
        /// Literal image bytes, separate from the bounded human-readable preview.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<tool_image::PersistedToolImage>,
        /// Separately persisted full output for a truncated result. Kept in
        /// the durable session so live-context pruning can retain a recorded
        /// recovery path without parsing marker-like text from the tool.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artifact_path: Option<CompactString>,
        /// The tool reported failure. Absent in older sessions (replay then
        /// guesses from the text).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
        /// The bounded ACP diff content a finished edit/write published, so an
        /// editor can replay the change after a reload. Display data only
        /// (set by the ACP checkpoint; absent otherwise).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<serde_json::Value>,
    },
}

/// One reasoning block exactly as the provider emitted it.
///
/// Kept as an ordered list of typed blocks rather than a flattened summary so
/// a replayed item is byte-identical to what the model produced: the Responses
/// API validates a `reasoning` item against the `function_call` it was emitted
/// with, and Anthropic validates a thinking block against its signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PersistedReasoningBlock {
    Text {
        text: CompactString,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<CompactString>,
    },
    Summary {
        text: CompactString,
    },
    Encrypted {
        data: CompactString,
    },
    Redacted {
        data: CompactString,
    },
}

/// A complete provider reasoning item persisted alongside the tool call it was
/// emitted for. `id` is the provider's own item id (`rs_...` on the Responses
/// API); without it the item cannot be replayed as a stored provider item and
/// the paired native `function_call` id must not be replayed either.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedReasoning {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<PersistedReasoningBlock>,
}

impl PersistedReasoning {
    /// True when the item carries neither an identity nor any content, and so
    /// is not worth persisting.
    pub fn is_empty(&self) -> bool {
        self.id.is_none() && self.blocks.is_empty()
    }

    /// Whether the item carries ciphertext that only its producing model can
    /// read back (encrypted or redacted blocks).
    fn is_opaque(&self) -> bool {
        self.blocks.iter().any(|block| {
            matches!(
                block,
                PersistedReasoningBlock::Encrypted { .. }
                    | PersistedReasoningBlock::Redacted { .. }
            )
        })
    }

    /// True when the item can be replayed as a stored provider reasoning item.
    fn is_replayable(&self) -> bool {
        self.id.is_some() && !self.blocks.is_empty()
    }

    pub fn from_rig(reasoning: &rig::message::Reasoning) -> Self {
        let blocks = reasoning
            .content
            .iter()
            .filter_map(|block| match block {
                rig::message::ReasoningContent::Text { text, signature } => {
                    Some(PersistedReasoningBlock::Text {
                        text: CompactString::new(text),
                        signature: signature.as_deref().map(CompactString::new),
                    })
                }
                rig::message::ReasoningContent::Summary(text) => {
                    Some(PersistedReasoningBlock::Summary {
                        text: CompactString::new(text),
                    })
                }
                rig::message::ReasoningContent::Encrypted(data) => {
                    Some(PersistedReasoningBlock::Encrypted {
                        data: CompactString::new(data),
                    })
                }
                rig::message::ReasoningContent::Redacted { data } => {
                    Some(PersistedReasoningBlock::Redacted {
                        data: CompactString::new(data),
                    })
                }
                // `ReasoningContent` is `#[non_exhaustive]`. An unknown block is
                // dropped rather than guessed at; a call left with no replayable
                // reasoning falls back to the rewritten identity, which is safe.
                _ => None,
            })
            .collect();
        Self {
            id: reasoning.id.as_deref().map(CompactString::new),
            blocks,
        }
    }

    pub fn to_rig(&self) -> rig::message::Reasoning {
        // `rig::message::Reasoning` is `#[non_exhaustive]` and has no
        // constructor that takes arbitrary blocks, so start from an empty item
        // and fill its public fields.
        let mut reasoning = rig::message::Reasoning::multi(Vec::new())
            .optional_id(self.id.as_ref().map(ToString::to_string));
        reasoning.content = self
            .blocks
            .iter()
            .map(|block| match block {
                PersistedReasoningBlock::Text { text, signature } => {
                    rig::message::ReasoningContent::Text {
                        text: text.to_string(),
                        signature: signature.as_ref().map(ToString::to_string),
                    }
                }
                PersistedReasoningBlock::Summary { text } => {
                    rig::message::ReasoningContent::Summary(text.to_string())
                }
                PersistedReasoningBlock::Encrypted { data } => {
                    rig::message::ReasoningContent::Encrypted(data.to_string())
                }
                PersistedReasoningBlock::Redacted { data } => {
                    rig::message::ReasoningContent::Redacted {
                        data: data.to_string(),
                    }
                }
            })
            .collect();
        reasoning
    }
}

/// The provider's own identity for one persisted tool call, plus the reasoning
/// items it emitted immediately before that call.
///
/// This lives in [`Session::tool_call_provenance`], keyed by the call record's
/// `tool_call_id`, rather than inside [`PersistedToolMessage::Call`]: the tool
/// record shape predates it, so a session file written before this existed
/// simply has no map and every one of its records keeps replaying through the
/// rewritten identity, exactly as it did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedCallProvenance {
    /// The provider's own `function_call` item id (`fc_...` on the Responses
    /// API). Replaying it asserts the item is already stored provider-side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_item_id: Option<CompactString>,
    /// The provider `call_id` that pairs a call with its output. This is the
    /// durable pairing key both run modes persist as `tool_call_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_call_id: Option<CompactString>,
    /// Reasoning items emitted before the call, in provider order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning: Vec<PersistedReasoning>,
    /// The provider route that produced these ids and items. Item ids and
    /// reasoning blocks are only valid on the route that issued them, so a
    /// session moved to another provider replays the rewritten identity
    /// instead (mini-agent-nvnkx.161). `None` for records written before this
    /// was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_provider: Option<CompactString>,
    /// The producing model; encrypted reasoning only replays on the same one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_model: Option<CompactString>,
}

impl PersistedCallProvenance {
    /// Whether the provider's own ids and reasoning may be replayed on the
    /// session's current route. A recorded route must match the provider (and
    /// the model when the reasoning is encrypted). A record without a route
    /// keeps its old behaviour only on OpenAI Responses providers.
    pub(crate) fn replayable_on(&self, provider: &str, model: &str) -> bool {
        match &self.route_provider {
            Some(recorded) => {
                recorded.as_str() == provider
                    && (self.route_model.as_deref() == Some(model)
                        || !self.reasoning.iter().any(PersistedReasoning::is_opaque))
            }
            None => matches!(
                crate::auth::ProviderKind::from_name(provider),
                Some(crate::auth::ProviderKind::OpenAI | crate::auth::ProviderKind::Azure)
            ),
        }
    }

    /// True when this call can be replayed with the provider's own item ids:
    /// both identities are known and at least one reasoning item can be
    /// replayed with them. The Responses API rejects a native `function_call`
    /// id whose `reasoning` item is missing, so anything less must fall back to
    /// the rewritten identity.
    pub(crate) fn replayable_reasoning(&self) -> Option<(&str, &str, Vec<&PersistedReasoning>)> {
        let item_id = self.provider_item_id.as_deref()?;
        let call_id = self.provider_call_id.as_deref()?;
        let reasoning: Vec<&PersistedReasoning> = self
            .reasoning
            .iter()
            .filter(|item| item.is_replayable())
            .collect();
        if reasoning.is_empty() {
            return None;
        }
        Some((item_id, call_id, reasoning))
    }
}

/// One tool call as the provider itself described it, read back out of the
/// runner's canonical turn transcript.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProviderToolCall {
    pub(crate) name: String,
    pub(crate) provenance: PersistedCallProvenance,
}

/// Read every tool call out of a completed turn's canonical provider
/// transcript, attaching the reasoning items that preceded each one.
///
/// Reasoning accumulates across assistant text (a provider may narrate between
/// thinking and calling) but is dropped at a tool-result boundary, which is
/// where the provider's own item ordering restarts.
pub(crate) fn provider_tool_calls(
    interactions: &[rig::completion::Message],
) -> Vec<ProviderToolCall> {
    use rig::message::AssistantContent;

    let mut calls = Vec::new();
    let mut pending: Vec<PersistedReasoning> = Vec::new();
    for interaction in interactions {
        match interaction {
            rig::completion::Message::Assistant { content, .. } => {
                for item in content.iter() {
                    match item {
                        AssistantContent::Reasoning(reasoning) => {
                            let persisted = PersistedReasoning::from_rig(reasoning);
                            if !persisted.is_empty() {
                                pending.push(persisted);
                            }
                        }
                        AssistantContent::ToolCall(call) => calls.push(ProviderToolCall {
                            name: call.function.name.clone(),
                            provenance: PersistedCallProvenance {
                                provider_item_id: Some(CompactString::new(call.id.as_str())),
                                provider_call_id: call.call_id.as_deref().map(CompactString::new),
                                reasoning: std::mem::take(&mut pending),
                                route_provider: None,
                                route_model: None,
                            },
                        }),
                        AssistantContent::Text(_) | AssistantContent::Image(_) => {}
                    }
                }
            }
            rig::completion::Message::User { .. } => pending.clear(),
            rig::completion::Message::System { .. } => {}
        }
    }
    calls
}

/// The identifier both run modes persist for a provider tool call.
///
/// The Responses API pairs a `function_call` with its output by `call_id`, so
/// that is the durable key whenever the provider supplies one. A provider that
/// supplies none (Anthropic) leaves the record on the identity it already has:
/// the provider's single item id headless, the live lifecycle id interactively.
/// Interactive and headless runs must agree here or `--continue` replays
/// differently depending on which mode wrote the session.
pub(crate) fn persisted_call_identifier<'a>(
    call_id: Option<&'a str>,
    fallback: &'a str,
) -> &'a str {
    match call_id {
        Some(call_id) if !call_id.is_empty() => call_id,
        _ => fallback,
    }
}

/// A single-step restore point captured before a conversation rewind, so the
/// destructive truncation can be undone with `/redo`. New records hold only
/// the removed tail; `tail_only = false` preserves compatibility with older
/// session files that stored a full duplicate message list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindUndo {
    messages: Vec<SessionMessage>,
    #[serde(default)]
    tail_only: bool,
    total_estimated_tokens: u64,
    calibrated_tokens: u64,
    calibrated_msg_count: usize,
    #[serde(default)]
    pub(crate) calibrated_tool_results_cleared: usize,
    /// Older restore points kept this metadata in the active session instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compactions: Option<Vec<Compaction>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_call_provenance: Option<BTreeMap<CompactString, PersistedCallProvenance>>,
}

#[derive(Default)]
struct HistoryConversionCache {
    entry: std::sync::Mutex<Option<CachedHistoryConversion>>,
}

struct CachedHistoryConversion {
    revision: u64,
    /// The live todo/goal blocks the recap carried; they change without a
    /// history revision.
    live_blocks: String,
    keep_recent_tool_results: usize,
    /// The provider and model the replay was built for: provider item ids,
    /// reasoning and image evidence depend on them (mini-agent-nvnkx.161/.297).
    route: (CompactString, CompactString),
    messages: std::sync::Arc<[rig::completion::Message]>,
}

impl std::fmt::Debug for HistoryConversionCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HistoryConversionCache")
            .finish_non_exhaustive()
    }
}

impl Clone for HistoryConversionCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Compaction {
    #[serde(default, skip_serializing_if = "compaction_images::Images::is_empty")]
    pub(crate) images: compaction_images::Images,
    #[serde(default)]
    pub(crate) file_requests: compaction::FileRequests,
    pub summary: CompactString,
    /// The summarizer's own prose (bounded), without the machine-appended file
    /// list, todo/goal blocks and restored file windows that `summary` carries.
    /// The next compaction hands only this to the summarizer as the previous
    /// summary (mini-agent-sskdu.235). Absent in older sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) prose: Option<CompactString>,
    pub first_kept_index: usize,
    pub summarized_count: usize,
    pub token_savings: u64,
    pub created_at: CompactString,
    /// [`compaction_ref`] of the summarizer's text, which also tags the copy
    /// written to the daily memory log. `None` for compactions saved before
    /// the tag existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_ref: Option<CompactString>,
    /// Older compactions dropped from `Session::compactions` ahead of this one
    /// (mini-agent-3xwfv). Carried on the first retained record so the
    /// serialized history, and every digest over it, still commits to the full
    /// sequence. Absent in every session saved before pruning existed, which
    /// therefore serialize and digest exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pruned: Option<PrunedCompactions>,
}

/// Count and hash chain of compactions pruned from the front of the history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PrunedCompactions {
    pub(crate) count: usize,
    /// Lowercase hex SHA-256 chain: `H(previous_chain || JSON(record))` over
    /// each pruned record in order.
    pub(crate) chain: CompactString,
}

impl PrunedCompactions {
    /// Extend the chain by one pruned record (which must carry no `pruned`).
    fn fold(previous: Option<Self>, removed: &Compaction) -> Self {
        use sha2::Digest;
        let (count, chain) = previous
            .map(|pruned| (pruned.count, pruned.chain))
            .unwrap_or_default();
        let mut hash = sha2::Sha256::new();
        hash.update(chain.as_bytes());
        // Serializing a plain record cannot fail; fold nothing if it did.
        hash.update(serde_json::to_vec(removed).unwrap_or_default());
        let chain: String = hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self {
            count: count + 1,
            chain: chain.into(),
        }
    }
}

/// Full compaction records kept in memory and on disk. Only the last is ever
/// replayed; the rest are history, so older ones are folded into
/// [`PrunedCompactions`].
pub(crate) const MAX_RETAINED_COMPACTIONS: usize = 4;

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// Longest derived session title shown in `--resume` and `/sessions`.
pub const SESSION_TITLE_CHARS: usize = 48;

/// A short, stable tag for one compaction summary.
///
/// The daily memory log and the session's recap carry the same summary; the
/// tag lets the memory block leave out the copy the session already replays
/// (mini-agent-vx0yg). It is computed from the summarizer's own text, before
/// todo or goal context is appended to the session's copy.
pub fn compaction_ref(summary: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(summary.trim().as_bytes());
    crate::hex::encode_lower(&digest[..8])
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionAllowEntry {
    pub tool: CompactString,
    pub pattern: CompactString,
}

/// An auditable provider/model identity change made while resuming a saved
/// session. The acknowledgement records that the caller used the explicit
/// resume override path after being warned that saved context may be disclosed
/// to a different provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderOverrideAudit {
    pub from_provider: CompactString,
    pub from_model: CompactString,
    pub to_provider: CompactString,
    pub to_model: CompactString,
    pub changed_at: CompactString,
    pub context_disclosure_acknowledged: bool,
}

/// Cache placement is data, not replay authority. Old snapshots keep their
/// original signed system layout; newly created sessions append memory as
/// conversation context after the stable tools/system prefix.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MemoryPlacement {
    #[default]
    LegacySystem,
    Messages,
}

/// See [`Session::acp_selection`].
#[cfg(feature = "acp")]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AcpSelection {
    /// A `[quick_models]` alias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<String>,
    /// A reasoning-effort wire name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) effort: Option<String>,
    /// The persona (session mode) id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) persona: Option<String>,
}

/// The saved-session format this build reads and writes.
pub(crate) const SESSION_FORMAT: u32 = 1;

fn default_session_format() -> u32 {
    SESSION_FORMAT
}

/// `mini-agent <version> (<optional features>)` of the running build.
pub(crate) fn written_by_current() -> &'static str {
    static BUILD: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let features: Vec<&str> = [
            (cfg!(feature = "goal"), "goal"),
            (cfg!(feature = "subagents"), "subagents"),
            (cfg!(feature = "hooks"), "hooks"),
            (cfg!(feature = "js"), "js"),
            (cfg!(feature = "acp"), "acp"),
            (cfg!(feature = "mcp"), "mcp"),
            (cfg!(feature = "multimodal"), "multimodal"),
            (cfg!(feature = "memory"), "memory"),
            (cfg!(feature = "agent-skills"), "agent-skills"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        format!(
            "mini-agent {} ({})",
            env!("CARGO_PKG_VERSION"),
            features.join(",")
        )
    });
    &BUILD
}

fn serialize_written_by<S: serde::Serializer>(
    _stored: &CompactString,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(written_by_current())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: CompactString,
    pub name: CompactString,
    /// Declared right after `name` so it serializes in the file head: `--continue`
    /// peeks it without reading or parsing foreign sessions (mini-agent-vb5vw.58).
    /// Deserialization is order-independent, so older files still load.
    pub working_dir: CompactString,
    /// Saved-file format. A build refuses a file written with a higher number
    /// ("saved by a newer mini-agent") instead of reading it as corrupt and
    /// writing it back without the fields it does not know. Bump it only for
    /// incompatible changes (mini-agent-nvnkx.214). Files that predate the
    /// field are format 1.
    #[serde(default = "default_session_format")]
    pub session_format: u32,
    /// The build that last wrote this file (version and feature set). Read back
    /// for the newer-build message; every write records the writing build.
    #[serde(default, serialize_with = "serialize_written_by")]
    pub written_by: CompactString,
    /// Top-level fields this build does not know (a newer or differently
    /// featured build wrote them). Re-emitted verbatim on save so an older or
    /// smaller-feature round trip does not erase them.
    #[serde(skip)]
    pub(crate) unknown_fields: Vec<(String, Box<serde_json::value::RawValue>)>,
    /// A title the configured `session_title_model` generated after the first
    /// exchange. Shown in session lists when the session has no name; absent
    /// unless that opt-in setting is on (mini-agent-3wsib).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_title: Option<CompactString>,
    /// The first user message's text, kept when a compaction drains it so the
    /// derived title does not change with every compaction
    /// (mini-agent-sskdu.238). Absent until a first compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<CompactString>,
    /// Title requests that ran and produced nothing usable. Persisted so a
    /// failing title model is not asked again by every prompt or resume
    /// (mini-agent-sskdu.11); see `title::MAX_TITLE_ATTEMPTS`.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub title_attempts: u8,
    /// Id of the secret gist `/share` created for this session, so a repeated
    /// `/share` updates it and `/unshare` deletes it (mini-agent-nvnkx.55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_gist_id: Option<CompactString>,
    /// Closed session data only; never a runtime permission or replay owner.
    #[serde(
        default,
        skip_serializing_if = "crate::provider::effort::SessionReasoning::is_default"
    )]
    pub(crate) reasoning_controls: crate::provider::effort::SessionReasoning,
    /// An ACP session's own choices (model alias, effort, persona), kept so a
    /// reload resumes on them. User selections only, never authority: the
    /// loader re-validates every one against the current configuration.
    #[cfg(feature = "acp")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) acp_selection: Option<AcpSelection>,
    #[serde(default)]
    pub(crate) memory_placement: MemoryPlacement,
    /// Bounded clarification data only: imported records never recreate a
    /// waiter or approval. A new ordinary user turn supplies the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending_question: Option<crate::question::QuestionRequired>,
    /// Native compatibility data only; imports never install captures or grants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) native_history: Option<native_replay::NativeHistory>,
    /// Retired opaque history is bounded audit data; never selected for replay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) retired_native_history: Vec<native_replay::NativeHistory>,
    #[serde(
        default,
        skip_serializing_if = "native_replay::NativeFrontier::skip_serializing"
    )]
    pub(crate) native_frontier: native_replay::NativeFrontier,
    /// Value-carried writer revision. Deserialization restores no permit;
    /// clones cannot borrow a newer revision from the shared frontier cell.
    #[serde(skip)]
    pub(crate) native_publication: Option<native_publication::NativePublication>,
    /// Estimated persisted bytes right after the most recent compaction
    /// (runtime only). Retained image pixels survive summarizing, so when this
    /// is still over the byte-pressure threshold another compaction cannot
    /// relieve the pressure (mini-agent-cbjft).
    #[serde(skip)]
    pub(crate) bytes_after_last_compaction: Option<usize>,
    /// Exact runtime background-job provenance. Data restored from JSON never
    /// installs an observation owner or makes an imported task live.
    #[cfg(feature = "subagents")]
    #[serde(skip)]
    pub(crate) background_observations:
        Option<std::sync::Arc<background_observation::ObservationOwner>>,
    #[cfg(feature = "subagents")]
    #[serde(skip)]
    pub(crate) background_pool: Option<std::sync::Arc<crate::extras::subagents::background::Pool>>,
    #[cfg(feature = "subagents")]
    #[serde(
        default,
        skip_serializing_if = "background_observation::background_history_skipped",
        serialize_with = "background_observation::serialize_background_history"
    )]
    pub(crate) background_history: crate::extras::subagents::background::History,
    pub messages: Vec<SessionMessage>,
    /// Provider-native identity and reasoning for persisted tool calls, keyed
    /// by the call record's `tool_call_id`. A session file written before this
    /// field existed omits it entirely and deserializes to an empty map, so
    /// every one of its calls replays exactly as it did before.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_call_provenance: BTreeMap<CompactString, PersistedCallProvenance>,
    pub compactions: Vec<Compaction>,
    pub created_at: CompactString,
    pub updated_at: CompactString,
    #[serde(default)]
    pub total_input_tokens: u64,
    #[serde(default)]
    pub total_output_tokens: u64,
    #[serde(default)]
    pub total_cached_input_tokens: u64,
    #[serde(default)]
    pub total_cache_creation_input_tokens: u64,
    /// Write-tier totals are known only when every positive write increment
    /// supplied a consistent provider breakdown. Legacy totals stay unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cache_creation: Option<rig::completion::CacheCreationUsage>,
    /// Provider-normalized prompt tokens, including cached tiers exactly once.
    #[serde(default)]
    pub total_real_input_tokens: u64,
    /// Provider-hosted web searches billed this session (per request, on top of
    /// tokens; already included in `total_cost`).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub total_hosted_search_requests: u64,
    pub total_cost: f64,
    /// Goal completion-judge tokens charged to the totals above without a
    /// cost, because the judge model's price is unknown (mini-agent-kfsup).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub unpriced_judge_tokens: u64,
    pub total_estimated_tokens: u64,
    #[serde(default)]
    pub calibrated_tokens: u64,
    #[serde(default)]
    pub calibrated_msg_count: usize,
    /// Number of oldest live tool results represented by the provider
    /// calibration as cleared notices rather than full output.
    #[serde(default)]
    pub(crate) calibrated_tool_results_cleared: usize,
    #[serde(default)]
    pub input_token_cost: f64,
    #[serde(default)]
    pub output_token_cost: f64,
    /// Explicit presence for new pricing snapshots; older sessions infer known
    /// rates only from positive legacy prices, never from default zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_output_prices_known: Option<bool>,
    /// Monotonic live accounting and a saved observed-spend checkpoint. Pending
    /// receipts are never imported from a session; only the ledger stores them.
    #[serde(default)]
    #[cfg_attr(
        feature = "subagents",
        serde(
            skip_serializing_if = "background_observation::spend_account_skipped",
            serialize_with = "background_observation::serialize_spend_account"
        )
    )]
    #[cfg_attr(
        not(feature = "subagents"),
        serde(skip_serializing_if = "crate::spend::Account::is_uninitialised")
    )]
    pub(crate) spend_account: crate::spend::Account,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_token_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_token_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_1h_token_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "cache_split_not_required")]
    pub cache_split_required: bool,
    pub context_window: u64,
    pub model: CompactString,
    pub provider: CompactString,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_override_audit: Vec<ProviderOverrideAudit>,
    #[serde(default)]
    pub permission_allowlist: Vec<PermissionAllowEntry>,
    /// Sandbox/permission/workspace/tool environment the session last ran in,
    /// compared on resume to tell the model when it changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<environment::EnvironmentRecord>,
    /// Structured task state shared by the active agent tools and persisted
    /// with this logical session. Cloning a live session intentionally keeps
    /// the same store so rebuilt agents observe updates immediately.
    #[serde(
        default,
        skip_serializing_if = "crate::agent::tools::TodoStore::is_empty"
    )]
    pub todos: crate::agent::tools::TodoStore,
    /// Persistent objective shared by the active agent tools, the driver, and
    /// every rebuild of this logical session. Held outside `messages` so
    /// compaction cannot lose it; absent goals serialize away entirely, so a
    /// session file written before goals existed round-trips unchanged.
    #[cfg(feature = "goal")]
    #[serde(
        default,
        skip_serializing_if = "crate::extras::goal::GoalStore::is_empty"
    )]
    pub goal_store: crate::extras::goal::GoalStore,
    /// `/cron` schedules saved disarmed with this session. The TUI copies its
    /// live store here whenever the schedule changes; a resumed session never
    /// re-arms them until `/cron resume`. Absent schedules serialize away, so
    /// a session without cron is byte-identical to one written before this
    /// field existed, and older builds ignore the unknown field.
    #[serde(default, skip_serializing_if = "SavedCronSchedule::is_empty")]
    pub(crate) cron_schedule: SavedCronSchedule,
    /// Process-local repeated-read state for this logical session. It is never
    /// persisted; startup recreates it from the active configuration.
    #[serde(skip)]
    pub(crate) read_tracker: crate::agent::tools::ReadTracker,
    #[serde(default)]
    #[cfg_attr(
        feature = "subagents",
        serde(
            skip_serializing_if = "background_observation::file_checkpoints_skipped",
            serialize_with = "background_observation::serialize_file_checkpoints"
        )
    )]
    #[cfg_attr(
        not(feature = "subagents"),
        serde(skip_serializing_if = "file_checkpoints::FileCheckpoints::is_empty")
    )]
    pub(crate) file_checkpoints: file_checkpoints::FileCheckpoints,
    /// Artifact handoff shared by every rebuild of this logical session.
    #[serde(skip)]
    pub(crate) tool_result_spills: ToolResultSpillStore,
    #[cfg(feature = "agent-skills")]
    #[serde(skip)]
    pub(crate) instruction_owner: std::sync::Arc<crate::extras::skills::session::InstructionOwner>,
    /// Process-local JSON scratch state shared by JavaScript tools across agent rebuilds.
    #[cfg(feature = "js")]
    #[serde(skip)]
    pub(crate) js_session_state: crate::extras::js::session::JsSessionStateOwner,
    #[cfg(feature = "multimodal")]
    #[serde(skip)]
    pub pending_media: Vec<crate::extras::multimodal::MediaAttachment>,
    /// Display preference (set from config at startup, not persisted): show the
    /// session cost in the status bar even when it is $0.0000.
    #[serde(skip)]
    pub show_cost_always: bool,
    /// Current git branch of `working_dir`, for the status bar. Refreshed at
    /// runtime, not persisted.
    #[serde(skip)]
    pub git_branch: Option<CompactString>,
    /// Working-tree change counts and upstream sync, for the status bar.
    /// Computed only when the statusline uses a git change/status item. Not persisted.
    #[serde(skip)]
    pub git_status: Option<GitStatus>,
    /// Whether reasoning is currently enabled, for the status bar. Synced from
    /// the event loop, not persisted.
    #[serde(skip)]
    pub reasoning_enabled: bool,
    /// Estimated tokens for the fixed request overhead that never lives in
    /// `messages` — system prompt, tool-use preamble, context files, memory.
    /// Used only before the first real calibration (see
    /// [`effective_context_tokens`](Self::effective_context_tokens)); once the
    /// provider reports real usage, the calibration anchor already includes this
    /// overhead, so it must not be added again. Recomputed at runtime, not
    /// persisted.
    #[serde(skip)]
    pub overhead_tokens: u64,
    /// Last captured preamble composition, in the same estimator as overhead.
    /// Runtime diagnostics only; importing a session cannot supply this data.
    #[serde(skip)]
    pub(crate) overhead_parts: Vec<(&'static str, u64)>,
    /// Restore point for the most recent `/redo`-able rewind, captured by
    /// [`rewind_to`](Self::rewind_to). Persisted so an immediately restarted
    /// session retains the same one-step undo/redo semantics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewind_undo: Option<RewindUndo>,
    /// Process-local Rig history conversion cache. Session clones deliberately
    /// start empty, and neither the cache nor its revision is persisted.
    #[serde(skip)]
    history_conversion_cache: HistoryConversionCache,
    #[serde(skip)]
    pub(crate) save_notice_state: storage::SaveNoticeState,
    /// The transcript prefix the latest compaction replaced, with that
    /// compaction's number, until the next save writes it to a sidecar file
    /// (mini-agent-sskdu.244). Process-local; never serialized.
    #[serde(skip)]
    pub(crate) pending_precompact: Option<(usize, Vec<SessionMessage>)>,
    #[serde(skip)]
    history_revision: u64,
}

/// One `/cron` schedule as saved with its session (always disarmed on load).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedCronEntry {
    /// `c1`, `c2`, ...; kept when the entry is re-armed.
    pub id: String,
    pub interval_secs: u64,
    pub payload: String,
    /// Fires started so far; re-arming keeps counting toward `cron_max_fires`.
    pub fires: u32,
    /// Wall-clock RFC 3339 time the next fire was expected when saved. Display
    /// only: re-arming always schedules `now + interval` and never catches up.
    pub next_fire_at: CompactString,
    /// Self-paced (`/cron <prompt>`): `interval_secs` is 0 and `/cron resume`
    /// parks its first fire for the next idle point. Omitted when false, so
    /// interval entries save exactly as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dynamic: bool,
}

/// The `/cron` schedule persisted with a session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedCronSchedule {
    /// Highest id number ever handed out, so restored ids are never reused.
    #[serde(default)]
    pub last_id: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<SavedCronEntry>,
}

impl SavedCronSchedule {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Working-tree summary parsed from `git status --porcelain=v2 --branch`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStatus {
    pub staged: u32,
    pub modified: u32,
    pub deleted: u32,
    pub untracked: u32,
    pub ahead: u32,
    pub behind: u32,
}

impl GitStatus {
    pub fn is_dirty(&self) -> bool {
        self.staged + self.modified + self.deleted + self.untracked > 0
    }
}

impl Session {
    #[cfg(feature = "subagents")]
    pub(crate) fn background_tasks(&self) -> Vec<crate::extras::subagents::background::SavedTask> {
        if let Some(pool) = &self.background_pool {
            return pool.list();
        }
        let mut rows = self.background_history.rows();
        for row in &mut rows {
            if row.status.is_active() {
                row.status = crate::extras::subagents::background::Status::Interrupted;
            }
        }
        rows
    }

    #[cfg(feature = "subagents")]
    pub(crate) fn background_task_counts(&self) -> (usize, usize) {
        self.background_pool
            .as_ref()
            .map_or((0, 0), |pool| pool.counts())
    }

    #[cfg(feature = "subagents")]
    pub(crate) async fn reset_background_tasks(&mut self) {
        self.close_background_tasks().await;
        // Old running rows remain interrupted data; no task/approval is imported.
        // A native context cannot use this replacement to bypass its prefix
        // fence: the old publication retains exact store/pool identities.
        self.background_pool = None;
        self.background_observations = None;
    }

    #[cfg(feature = "subagents")]
    pub(crate) async fn close_background_tasks(&self) {
        if let Some(pool) = &self.background_pool {
            pool.close().await;
        }
    }

    /// Headless exit: waits up to `timeout` for running background jobs to
    /// settle and returns how many are still running.
    #[cfg(feature = "subagents")]
    pub(crate) async fn wait_background_tasks_within(&self, timeout: std::time::Duration) -> usize {
        match &self.background_pool {
            Some(pool) => pool.wait_idle(timeout).await,
            None => 0,
        }
    }

    /// Process-exit close: admission is closed and every job is cancelled at
    /// once, but waiting for a cancelled job's in-flight blocking work (a
    /// spill write, a directory walk) is bounded by `timeout`. On expiry the
    /// remaining work is left to process exit and `false` is returned; jobs
    /// not yet retired keep their non-terminal saved status. Session switches
    /// keep using the unbounded [`Self::close_background_tasks`].
    #[cfg(feature = "subagents")]
    pub(crate) async fn close_background_tasks_within(&self, timeout: std::time::Duration) -> bool {
        if tokio::time::timeout(timeout, self.close_background_tasks())
            .await
            .is_ok()
        {
            return true;
        }
        tracing::warn!(
            timeout_ms = timeout.as_millis() as u64,
            "background task cleanup did not retire before the exit deadline"
        );
        false
    }

    pub(crate) fn native_js_context(&self) -> crate::provider::NativeJsContext {
        self.native_history
            .as_ref()
            .and_then(|history| history.host.as_ref())
            .map_or_else(
                Default::default,
                crate::provider::NativeHostCompatibility::js_context,
            )
    }

    pub(crate) fn native_history_snapshot(&self) -> Option<&native_replay::NativeHistory> {
        self.native_history.as_ref()
    }

    pub(crate) fn native_restore_history(
        &self,
        target: native_replay::HistoryProtocol,
        boundary: native_replay::ReplayBoundary,
    ) -> Result<Vec<rig::completion::Message>, native_replay::RestartReason> {
        if let Some(reason) = self.native_frontier.refusal() {
            return Err(reason);
        }
        let history = self
            .native_history
            .as_ref()
            .ok_or(native_replay::RestartReason::UnavailableSource)?;
        history.validate_feed(&self.messages, &self.compactions)?;
        history.restore_history(target, &self.native_frontier, boundary)
    }

    /// The caller owns exact retired-turn settlement. Validate a candidate
    /// snapshot before mutation; importing this data cannot recreate runtime
    /// authority or establish a ready native request on its own.
    pub(crate) fn store_native_history(
        &mut self,
        mut history: native_replay::NativeHistory,
    ) -> Result<(), native_replay::RestartReason> {
        native_replay::bounded_serialized(self, storage::MAX_SESSION_BYTES)?;
        history.bind_feed(&self.messages, &self.compactions)?;
        // Validate the candidate in place and restore the previous history on
        // refusal; a Session clone is not needed to leave `self` unchanged.
        // `validate_native_persistence` validates the history first thing.
        let previous = self.native_history.replace(history);
        let valid = self.validate_native_persistence().and_then(|()| {
            native_replay::bounded_serialized(&*self, storage::MAX_SESSION_BYTES).map(|_| ())
        });
        if let Err(reason) = valid {
            self.native_history = previous;
            return Err(reason);
        }
        Ok(())
    }

    /// Whether the saved native thinking chain should be dropped and restarted
    /// from the display transcript before the next request (it is near its
    /// finite bounds, belongs to another model, no longer matches a compacted
    /// transcript, or a recoverable refusal made it unreplayable). `None` for a
    /// session without a chain, a healthy chain, and an unfinished (`InFlight`)
    /// context, which must be recovered rather than discarded.
    pub(crate) fn native_restart_cause(&self) -> Option<native_replay::NativeRestartCause> {
        use native_replay::NativeRestartCause as Cause;
        if let Some(reason) = self.native_frontier.refusal() {
            return reason.restartable().then_some(Cause::Refused(reason));
        }
        let history = self.native_history.as_ref()?;
        if history.near_bounds() {
            return Some(Cause::Bounds);
        }
        if history
            .configured_model()
            .is_some_and(|model| model != self.model.as_str())
        {
            return Some(Cause::ModelChanged);
        }
        history
            .validate_feed(&self.messages, &self.compactions)
            .is_err()
            .then_some(Cause::TranscriptChanged)
    }

    /// Drop the native chain: the next request replays the display transcript
    /// (no signed thinking blocks) as a new epoch. Only the in-memory Session
    /// changes; a saved-session owner republishes through
    /// [`native_publication`]. Fails for an unfinished context.
    pub(crate) fn restart_native_chain(&mut self) -> Result<(), native_replay::RestartReason> {
        self.native_frontier.restart()?;
        self.native_history = None;
        self.retired_native_history.clear();
        Ok(())
    }

    /// The restart cause for a freshly loaded session whose file still carries
    /// the `InFlight` denial of a writer that is gone (nothing in this process
    /// owns it: no publication and an unclaimed cell). `None` otherwise.
    pub(crate) fn native_unfinished_cause(&self) -> Option<native_replay::NativeRestartCause> {
        (self.native_publication.is_none()
            && self.native_frontier.refusal() == Some(native_replay::RestartReason::InFlight)
            && !self.native_frontier.publication_cell().is_claimed())
        .then_some(native_replay::NativeRestartCause::Unfinished)
    }

    /// [`restart_native_chain`](Self::restart_native_chain) for the cause
    /// [`native_unfinished_cause`](Self::native_unfinished_cause) reports.
    pub(crate) fn restart_unfinished_native_chain(
        &mut self,
    ) -> Result<(), native_replay::RestartReason> {
        self.native_frontier.restart_unfinished()?;
        self.native_history = None;
        self.retired_native_history.clear();
        Ok(())
    }

    pub(crate) fn validate_native_persistence(&self) -> Result<(), native_replay::RestartReason> {
        if let Some(history) = &self.native_history {
            history.validate_saved()?;
        }
        let mut frames = self
            .native_history
            .as_ref()
            .map_or(0, |history| history.frames().len());
        let mut epochs = std::collections::HashSet::new();
        for history in &self.retired_native_history {
            history.validate_saved()?;
            if history.epoch() >= self.native_frontier.current() || !epochs.insert(history.epoch())
            {
                return Err(native_replay::RestartReason::UnavailableSource);
            }
            frames = frames.saturating_add(history.frames().len());
        }
        if frames > native_replay::MAX_NATIVE_FRAMES {
            return Err(native_replay::RestartReason::Limit);
        }
        native_replay::bounded_serialized(
            &(&self.native_history, &self.retired_native_history),
            native_replay::MAX_NATIVE_PAYLOAD,
        )?;
        Ok(())
    }

    pub(crate) fn set_cache_prices(&mut self, prices: crate::pricing::CachePrices) {
        self.cache_read_token_cost = prices.read;
        self.cache_write_token_cost = prices.write;
        self.cache_write_1h_token_cost = prices.write_1h;
        self.cache_split_required = prices.split_required;
    }

    /// Legacy saved sessions lack cache prices. Inherit their model's catalog
    /// ratios at the persisted input rate before using the historical fallback.
    pub(crate) fn cache_prices(&self) -> crate::pricing::CachePrices {
        let catalog = crate::pricing::CachePrices::from_catalog(
            &self.provider,
            &self.model,
            self.input_token_cost,
        );
        crate::pricing::CachePrices {
            read: self.cache_read_token_cost.or(catalog.read),
            write: self.cache_write_token_cost.or(catalog.write),
            write_1h: self.cache_write_1h_token_cost,
            split_required: self.cache_split_required,
        }
    }

    pub(crate) fn cached_converted_history(
        &self,
        keep_recent_tool_results: usize,
    ) -> Option<std::sync::Arc<[rig::completion::Message]>> {
        self.history_conversion_cache
            .entry
            .lock()
            .ok()
            .and_then(|cache| {
                cache.as_ref().and_then(|entry| {
                    (entry.revision == self.history_revision
                        && entry.live_blocks == self.live_recap_blocks()
                        && entry.route.0 == self.provider
                        && entry.route.1 == self.model
                        && entry.keep_recent_tool_results == keep_recent_tool_results)
                        .then(|| std::sync::Arc::clone(&entry.messages))
                })
            })
    }

    pub(crate) fn cache_converted_history(
        &self,
        keep_recent_tool_results: usize,
        messages: std::sync::Arc<[rig::completion::Message]>,
    ) {
        if let Ok(mut cache) = self.history_conversion_cache.entry.lock() {
            *cache = Some(CachedHistoryConversion {
                revision: self.history_revision,
                live_blocks: self.live_recap_blocks(),
                keep_recent_tool_results,
                route: (self.provider.clone(), self.model.clone()),
                messages,
            });
        }
    }

    /// The open-todo and active-goal blocks appended to the replayed recap, read
    /// live so they never contradict the current state (mini-agent-sskdu.236).
    /// Empty when there is nothing to state.
    pub(crate) fn live_recap_blocks(&self) -> String {
        let mut out = String::new();
        if let Some(todo) = self.todos.critical_context() {
            out.push_str(&todo);
        }
        #[cfg(feature = "goal")]
        if let Some(goal) = self.goal_store.critical_context() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&goal);
        }
        out
    }

    pub(crate) fn mark_history_changed(&mut self) {
        self.history_revision = self.history_revision.wrapping_add(1);
        if let Ok(mut cache) = self.history_conversion_cache.entry.lock() {
            cache.take();
        }
    }

    /// Start a fresh process-local read history for a newly entered logical
    /// session. Ordinary agent rebuilds must keep cloning the existing tracker;
    /// only startup and explicit session replacement call this initializer.
    pub(crate) fn initialize_read_tracker(&mut self, deny_repeated_reads: bool) {
        self.read_tracker = crate::agent::tools::ReadTracker::new(deny_repeated_reads);
    }

    pub fn estimate_tokens(text: &str) -> u64 {
        let (wide, narrow) = Self::char_counts(text);
        Self::estimate_tokens_from_counts(wide, narrow)
    }

    /// `(wide, narrow)` character counts of `text`; additive over
    /// concatenation, so an estimate of joined pieces can be built from
    /// per-piece counts without re-scanning the pieces.
    pub(crate) fn char_counts(text: &str) -> (u64, u64) {
        let mut wide: u64 = 0;
        let mut narrow: u64 = 0;
        for ch in text.chars() {
            if Self::is_wide_char(ch) {
                wide += 1;
            } else {
                narrow += 1;
            }
        }
        (wide, narrow)
    }

    pub(crate) fn estimate_tokens_from_counts(wide: u64, narrow: u64) -> u64 {
        // Wide text remains close to one token per character. For narrow text,
        // 4 chars/token undercounts code and JSON before provider calibration;
        // 13/4 (3.25 chars/token) is a deliberate conservative midpoint of the
        // commonly observed 3-3.5 range for syntax-heavy content.
        ((wide * 9 / 10) + narrow.saturating_mul(4) / 13).max(1)
    }

    fn is_wide_char(ch: char) -> bool {
        matches!(ch as u32,
            0x1100..=0x11FF |   // Hangul Jamo
            0x2E80..=0x9FFF |   // CJK radicals/Kangxi/punctuation/kana/Unified+ExtA
            0xA000..=0xA4CF |   // Yi
            0xAC00..=0xD7A3 |   // Hangul Syllables
            0xF900..=0xFAFF |   // CJK Compatibility Ideographs
            0xFF00..=0xFFEF |   // Halfwidth/Fullwidth Forms
            0x20000..=0x3FFFF   // Supplementary Ideographic Plane (Ext B–F)
        )
    }

    pub fn new(provider: &str, model: &str, context_window: u64, name: &str) -> Self {
        let now = CompactString::new(rfc3339_utc(jiff::Timestamp::now()));
        Session {
            id: CompactString::new(Uuid::new_v4().to_string()),
            name: CompactString::new(name),
            session_format: SESSION_FORMAT,
            written_by: CompactString::new(written_by_current()),
            unknown_fields: Vec::new(),
            generated_title: None,
            first_prompt: None,
            title_attempts: 0,
            shared_gist_id: None,
            reasoning_controls: Default::default(),
            #[cfg(feature = "acp")]
            acp_selection: None,
            memory_placement: MemoryPlacement::Messages,
            native_history: None,
            retired_native_history: Vec::new(),
            native_frontier: native_replay::NativeFrontier::default(),
            native_publication: None,
            bytes_after_last_compaction: None,
            #[cfg(feature = "subagents")]
            background_observations: None,
            #[cfg(feature = "subagents")]
            background_pool: None,
            #[cfg(feature = "subagents")]
            background_history: Default::default(),
            messages: Vec::new(),
            tool_call_provenance: BTreeMap::new(),
            compactions: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
            total_input_tokens: 0,
            total_output_tokens: 0,
            total_cached_input_tokens: 0,
            total_cache_creation_input_tokens: 0,
            total_cache_creation: None,
            total_real_input_tokens: 0,
            total_hosted_search_requests: 0,
            total_cost: 0.0,
            unpriced_judge_tokens: 0,
            total_estimated_tokens: 0,
            calibrated_tokens: 0,
            calibrated_msg_count: 0,
            calibrated_tool_results_cleared: 0,
            input_token_cost: 0.0,
            output_token_cost: 0.0,
            input_output_prices_known: None,
            spend_account: crate::spend::Account::default(),
            cache_read_token_cost: None,
            cache_write_token_cost: None,
            cache_write_1h_token_cost: None,
            cache_split_required: false,
            context_window,
            model: CompactString::new(model),
            provider: CompactString::new(provider),
            provider_override_audit: Vec::new(),
            working_dir: std::env::current_dir()
                .map(|p| CompactString::new(p.to_string_lossy()))
                .unwrap_or_default(),
            permission_allowlist: Vec::new(),
            pending_question: None,
            todos: crate::agent::tools::TodoStore::default(),
            #[cfg(feature = "goal")]
            goal_store: crate::extras::goal::GoalStore::default(),
            cron_schedule: SavedCronSchedule::default(),
            read_tracker: crate::agent::tools::ReadTracker::default(),
            file_checkpoints: Default::default(),
            tool_result_spills: ToolResultSpillStore::default(),
            #[cfg(feature = "agent-skills")]
            instruction_owner: Default::default(),
            #[cfg(feature = "js")]
            js_session_state: crate::extras::js::session::JsSessionStateOwner::default(),
            #[cfg(feature = "multimodal")]
            pending_media: Vec::new(),
            show_cost_always: false,
            git_branch: None,
            git_status: None,
            reasoning_enabled: false,
            overhead_tokens: 0,
            overhead_parts: Vec::new(),
            rewind_undo: None,
            environment: None,
            history_conversion_cache: HistoryConversionCache::default(),
            save_notice_state: storage::SaveNoticeState::default(),
            pending_precompact: None,
            history_revision: 0,
        }
    }

    pub fn record_provider_override(
        &mut self,
        to_provider: &str,
        to_model: &str,
        context_disclosure_acknowledged: bool,
    ) {
        let audit = ProviderOverrideAudit {
            from_provider: self.provider.clone(),
            from_model: self.model.clone(),
            to_provider: CompactString::new(to_provider),
            to_model: CompactString::new(to_model),
            changed_at: CompactString::new(rfc3339_utc(jiff::Timestamp::now())),
            context_disclosure_acknowledged,
        };
        self.provider = audit.to_provider.clone();
        self.model = audit.to_model.clone();
        self.updated_at = audit.changed_at.clone();
        self.provider_override_audit.push(audit);
    }

    /// Read the current git branch for `dir`, or `None` outside a repo / on a
    /// detached HEAD (then a short commit hash is returned instead). Reads
    /// `.git/HEAD` directly (cheap) rather than spawning git, and follows the
    /// `.git` file pointer used by worktrees and submodules.
    pub fn detect_git_branch(dir: &str) -> Option<CompactString> {
        use std::path::{Path, PathBuf};
        let dir_path = Path::new(dir);
        let dot_git = dir_path.join(".git");
        let gitdir = if dot_git.is_dir() {
            dot_git
        } else if dot_git.is_file() {
            let content = std::fs::read_to_string(&dot_git).ok()?;
            let rel = content.strip_prefix("gitdir:")?.trim();
            let p = PathBuf::from(rel);
            if p.is_absolute() { p } else { dir_path.join(p) }
        } else {
            return None;
        };
        let head = std::fs::read_to_string(gitdir.join("HEAD")).ok()?;
        let head = head.trim();
        if let Some(rest) = head.strip_prefix("ref:") {
            let r = rest.trim();
            Some(CompactString::new(
                r.strip_prefix("refs/heads/").unwrap_or(r),
            ))
        } else if !head.is_empty() {
            // Detached HEAD: show a short commit hash (char-boundary-safe).
            let mut end = head.len().min(8);
            while end > 0 && !head.is_char_boundary(end) {
                end -= 1;
            }
            Some(CompactString::new(&head[..end]))
        } else {
            None
        }
    }

    /// Refresh [`git_branch`](Self::git_branch) from the current `working_dir`.
    pub fn refresh_git_branch(&mut self) {
        self.git_branch = Self::detect_git_branch(&self.working_dir);
    }

    /// Read working-tree status without blocking the async caller. Executable
    /// discovery runs on the blocking pool, while the shared Git runner owns
    /// the child lifetime, output caps, and deadline.
    pub(crate) async fn detect_git_status(dir: &Path) -> Option<GitStatus> {
        let runner = tokio::task::spawn_blocking(crate::git::runner::GitRunner::discover)
            .await
            .ok()?
            .ok()?;
        let result = runner
            .run(
                dir,
                "status",
                // `dirty` still reports moved submodule commits but never
                // spawns Git inside a (model-writable) nested repository.
                [
                    "status",
                    "--porcelain=v2",
                    "--branch",
                    "--ignore-submodules=dirty",
                ],
                crate::git::runner::QUERY_LIMITS,
            )
            .await
            .ok()?;
        Some(Self::parse_porcelain(&String::from_utf8_lossy(
            &result.stdout,
        )))
    }

    /// Parse `git status --porcelain=v2 --branch` output into a [`GitStatus`].
    pub fn parse_porcelain(text: &str) -> GitStatus {
        let mut s = GitStatus::default();
        for line in text.lines() {
            if let Some(ab) = line.strip_prefix("# branch.ab ") {
                // Format: "+<ahead> -<behind>"
                for tok in ab.split_whitespace() {
                    if let Some(n) = tok.strip_prefix('+') {
                        s.ahead = n.parse().unwrap_or(0);
                    } else if let Some(n) = tok.strip_prefix('-') {
                        s.behind = n.parse().unwrap_or(0);
                    }
                }
            } else if let Some(rest) = line.strip_prefix("1 ").or_else(|| line.strip_prefix("2 ")) {
                // Changed/renamed entry. The XY field is the first token: index
                // status (staged) then worktree status.
                if let Some(xy) = rest.split_whitespace().next() {
                    let mut chars = xy.chars();
                    let x = chars.next().unwrap_or('.');
                    let y = chars.next().unwrap_or('.');
                    if x != '.' {
                        s.staged += 1;
                    }
                    match y {
                        'M' => s.modified += 1,
                        'D' => s.deleted += 1,
                        _ => {}
                    }
                }
            } else if line.starts_with("u ") {
                // Unmerged paths count as a working-tree modification.
                s.modified += 1;
            } else if line.starts_with("? ") {
                s.untracked += 1;
            }
        }
        s
    }

    pub fn add_message(&mut self, role: MessageRole, content: &str) {
        self.add_message_with_tool_data(role, content, None, None);
    }

    /// Record an explicit `!command` interaction. The command and its output
    /// are stored together as one user-side message so the model never
    /// mistakes shell output for words it authored.
    pub fn add_shell_interaction(&mut self, interaction: &str, output: &str) {
        let content = shell_interaction_message(interaction, output);
        self.add_message(MessageRole::User, &content);
    }

    /// Record the provider's own identity and reasoning items for the tool call
    /// already persisted under `tool_call_id`.
    pub(crate) fn record_tool_call_provenance(
        &mut self,
        tool_call_id: &str,
        mut provenance: PersistedCallProvenance,
    ) {
        if tool_call_id.is_empty() || provenance == PersistedCallProvenance::default() {
            return;
        }
        if provenance.route_provider.is_none() {
            provenance.route_provider = Some(self.provider.clone());
            provenance.route_model = Some(self.model.clone());
        }
        self.tool_call_provenance
            .insert(CompactString::new(tool_call_id), provenance);
        self.mark_history_changed();
    }

    pub(crate) fn provenance_for_tool_call(
        &self,
        tool_call_id: &str,
    ) -> Option<&PersistedCallProvenance> {
        self.tool_call_provenance.get(tool_call_id)
    }

    /// Adopt the provider's own tool identity and reasoning items for the tool
    /// records the interactive path already persisted live.
    ///
    /// `AgentEvent::ToolCall` carries rig's internal lifecycle id and no
    /// reasoning at all, so without this the interactive transcript would
    /// persist a different identifier than headless `-p` (making `--continue`
    /// mode-dependent) and could never replay a native `function_call` item.
    ///
    /// `interactions` is the runner's canonical transcript for the turn that
    /// just ended. Pairing is positional over the turn's trailing tool-call
    /// records — the same provider order both sides observe — and is guarded
    /// three ways: the run of records must be exactly as long as the provider's
    /// call list, the tool names must agree pairwise, and no record in the run
    /// may already carry provenance (which would mean it belongs to an earlier
    /// committed turn). Anything that fails to line up abandons the whole
    /// adoption and leaves the live records exactly as they were.
    ///
    /// Returns the number of records that adopted a provider identity.
    pub(crate) fn adopt_provider_tool_identity(
        &mut self,
        interactions: &[rig::completion::Message],
    ) -> usize {
        let calls = provider_tool_calls(interactions);
        if calls.is_empty() {
            return 0;
        }
        let Some(indices) = self.trailing_unrecorded_tool_call_indices(calls.len()) else {
            return 0;
        };
        for (index, call) in indices.iter().zip(calls.iter()) {
            let Some(PersistedToolMessage::Call { name, .. }) = &self.messages[*index].tool else {
                return 0;
            };
            if name.as_str() != call.name {
                return 0;
            }
        }

        let mut adopted = 0;
        for (index, call) in indices.iter().zip(calls) {
            let Some(previous) = self.messages[*index].tool_call_id.clone() else {
                continue;
            };
            // Only a provider that supplies its own pairing key renames the
            // record; otherwise the live lifecycle id stays the identity the
            // call and its result share, and keys the provenance too.
            let identifier = CompactString::new(persisted_call_identifier(
                call.provenance.provider_call_id.as_deref(),
                previous.as_str(),
            ));
            if identifier != previous {
                self.rename_tool_record_identity(*index, &previous, &identifier);
            }
            self.record_tool_call_provenance(&identifier, call.provenance);
            adopted += 1;
        }
        adopted
    }

    /// Indices of the last `count` tool-call records of the current turn, or
    /// `None` when that run cannot be identified unambiguously.
    fn trailing_unrecorded_tool_call_indices(&self, count: usize) -> Option<Vec<usize>> {
        let mut indices = Vec::with_capacity(count);
        for (index, message) in self.messages.iter().enumerate().rev() {
            if message.role == MessageRole::User {
                break;
            }
            // A subagent record also carries a `Call` payload, but it
            // describes a *nested* agent's tool call and has no provider
            // identity to adopt. Counting one here would shift the positional
            // pairing and hand a parent call the wrong provider identity.
            if message.role != MessageRole::ToolCall
                || !matches!(message.tool, Some(PersistedToolMessage::Call { .. }))
            {
                continue;
            }
            let id = message
                .tool_call_id
                .as_deref()
                .filter(|id| !id.is_empty())?;
            if self.tool_call_provenance.contains_key(id) {
                break;
            }
            indices.push(index);
            if indices.len() == count {
                break;
            }
        }
        if indices.len() != count {
            return None;
        }
        indices.reverse();
        Some(indices)
    }

    /// Rewrite the identity a call record and its result record share.
    fn rename_tool_record_identity(&mut self, call_index: usize, previous: &str, next: &str) {
        self.messages[call_index].tool_call_id = Some(CompactString::new(next));
        for message in &mut self.messages[call_index + 1..] {
            if message.role == MessageRole::ToolResult
                && message.tool_call_id.as_deref() == Some(previous)
            {
                message.tool_call_id = Some(CompactString::new(next));
                break;
            }
        }
        self.mark_history_changed();
    }

    /// Drop provenance for calls that are no longer in the visible transcript.
    /// Rewinds retain removed metadata in their private restore point.
    fn prune_tool_call_provenance(&mut self) {
        if self.tool_call_provenance.is_empty() {
            return;
        }
        let live: HashSet<&str> = self
            .messages
            .iter()
            .filter(|message| {
                message.role == MessageRole::ToolCall
                    && matches!(message.tool, Some(PersistedToolMessage::Call { .. }))
            })
            .filter_map(|message| message.tool_call_id.as_deref())
            .collect();
        self.tool_call_provenance.retain(|id, provenance| {
            live.contains(id.as_str())
                && provenance
                    .provider_call_id
                    .as_deref()
                    .is_none_or(|call_id| call_id == id.as_str())
        });
    }

    /// Replay metadata describes visible history. Removed/foreign call ids
    /// cannot survive a cut or an external import. Historical compaction
    /// records remain useful while their latest recap is still present.
    pub(crate) fn retain_visible_replay_metadata(&mut self) {
        self.prune_tool_call_provenance();
        if self.compacted_context().0.is_none() {
            self.compactions.clear();
        }
        // Clamp after the compactions (and their retained images) are dropped,
        // so every caller that cuts history measures the final size.
        self.clamp_compaction_floor();
        self.mark_history_changed();
    }

    pub(crate) fn validate_user_messages(&self) -> anyhow::Result<()> {
        for message in &self.messages {
            message.validate_user_stored().map_err(anyhow::Error::msg)?;
        }
        Ok(())
    }

    pub(crate) fn add_user_message(&mut self, user: user::PersistedUserMessage) {
        let text = user.literal_text();
        self.add_message(MessageRole::User, &text);
        self.messages
            .last_mut()
            .expect("just appended user row")
            .user = Some(user);
        self.mark_history_changed();
    }

    fn add_message_with_tool_data(
        &mut self,
        role: MessageRole,
        content: &str,
        tool_call_id: Option<&str>,
        tool: Option<PersistedToolMessage>,
    ) {
        let tokens = Self::estimate_tokens(content);
        self.messages.push(SessionMessage {
            user: None,
            recorded_diff: None,
            role,
            content: CompactString::new(content),
            estimated_tokens: tokens,
            tool_call_id: tool_call_id.map(CompactString::new),
            tool,
        });
        self.mark_history_changed();
        self.total_estimated_tokens = self.total_estimated_tokens.saturating_add(tokens);
        self.updated_at = CompactString::new(rfc3339_utc(jiff::Timestamp::now()));
        // The conversation has moved forward, so the last rewind's restore point
        // no longer lines up — drop it so /redo can't splice in a stale tail.
        self.rewind_undo = None;
    }

    pub fn add_tool_call_with_id(&mut self, id: &str, name: &str, args: &serde_json::Value) {
        self.add_message_with_tool_data(
            MessageRole::ToolCall,
            &crate::ui::utils::format_tool_call_summary(name, args),
            (!id.is_empty()).then_some(id),
            Some(PersistedToolMessage::Call {
                name: CompactString::new(name),
                arguments: args.clone(),
            }),
        );
    }

    #[cfg(test)]
    pub fn add_tool_call(&mut self, name: &str, args: &serde_json::Value) {
        self.add_tool_call_with_id("", name, args);
    }

    pub fn add_tool_result_with_id(&mut self, id: &str, name: &str, output: &str) -> String {
        self.add_tool_result_with_id_and_artifact(id, name, output)
            .0
    }

    /// Add a correlated tool result and return the separately persisted
    /// artifact, when the long-output path was used. The interactive UI tracks
    /// that artifact in its pending-turn transaction for rollback.
    pub(crate) fn add_tool_result_with_id_and_artifact(
        &mut self,
        id: &str,
        name: &str,
        output: &str,
    ) -> (String, Option<std::path::PathBuf>) {
        self.add_tool_result_with_images(id, name, output, Vec::new())
    }

    pub(crate) fn add_tool_result_with_images(
        &mut self,
        id: &str,
        name: &str,
        output: &str,
        images: Vec<tool_image::PersistedToolImage>,
    ) -> (String, Option<std::path::PathBuf>) {
        self.add_tool_result_flagged(id, name, output, images, false)
    }

    /// [`Self::add_tool_result_with_images`] recording whether the tool failed.
    pub(crate) fn add_tool_result_flagged(
        &mut self,
        id: &str,
        name: &str,
        output: &str,
        images: Vec<tool_image::PersistedToolImage>,
        is_error: bool,
    ) -> (String, Option<std::path::PathBuf>) {
        let (content, replay_output, artifact) = self.tool_result_content(id, name, output);
        let artifact_path = artifact
            .as_ref()
            .map(|path| CompactString::new(path.to_string_lossy()));
        self.add_message_with_tool_data(
            MessageRole::ToolResult,
            &content,
            (!id.is_empty()).then_some(id),
            Some(PersistedToolMessage::Result {
                output: CompactString::new(replay_output),
                images,
                artifact_path,
                is_error,
                diff: None,
            }),
        );
        (content, artifact)
    }

    /// Evidence that an imported/legacy transcript may contain prior model
    /// calls. This marks count history incomplete; it never invents a count.
    pub(crate) fn has_model_call_history(&self) -> bool {
        self.total_input_tokens > 0
            || self.total_output_tokens > 0
            || self.total_real_input_tokens > 0
            || self.total_cached_input_tokens > 0
            || self.total_cache_creation_input_tokens > 0
            || self.total_hosted_search_requests > 0
            || self.total_cost > 0.0
            || self.unpriced_judge_tokens > 0
            || !self.compactions.is_empty()
            || self.messages.iter().any(|message| {
                matches!(
                    message.role,
                    MessageRole::Assistant
                        | MessageRole::ToolCall
                        | MessageRole::ToolResult
                        | MessageRole::SubagentToolCall
                )
            })
    }

    pub(crate) fn initialize_spend_account(&mut self, cap: Option<f64>) -> anyhow::Result<()> {
        let cap = crate::spend::validate_cap(cap)?;
        if !self.spend_account.matches_session(&self.id) {
            let prior_calls = self.spend_account.model_call_count();
            let baseline = if self.spend_account.is_uninitialised() {
                self.total_cost
            } else {
                self.spend_account.snapshot().recorded_spend()
            };
            let prior = self.spend_account.snapshot();
            self.spend_account = crate::spend::Account::new(&self.id, cap, baseline)?;
            // Automatic busy-session/workspace forks inherit conservative
            // uncertainty along with the labeled cost estimate. Rekeying does
            // not make an unread or unpriced request free, or mint old rows.
            self.spend_account.inherit_uncertainty(prior);
            if let Some((count, complete)) = prior_calls {
                self.spend_account.inherit_call_count(count, complete);
            } else if self.has_model_call_history() {
                self.spend_account.inherit_call_count(0, false);
            }
        }
        self.spend_account.set_cap(cap)?;
        // A restored unfinished checkpoint cannot prove that its old process
        // made no paid request merely because no final receipt was retained.
        // Keep the existing account/cost estimate and mark uncertainty only.
        // Live publication owners retain their actual observation lifecycle.
        if self.native_publication.is_none() && self.native_frontier.refusal().is_some() {
            self.spend_account.tracking_failed();
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn configure_spend(
        &mut self,
        cap: Option<f64>,
        ledger: &crate::spend::Ledger,
    ) -> anyhow::Result<()> {
        self.initialize_spend_account(cap)?;
        match ledger.summary_for_session(&self.id) {
            Ok(summary) => self.spend_account.reconcile(cap, &summary.session),
            Err(error) => {
                self.spend_account.tracking_failed();
                if cap.is_some() {
                    return Err(error);
                }
                tracing::warn!(
                    "usage ledger tracking unavailable; observed spend remains in memory"
                );
                Ok(())
            }
        }
    }

    /// Financial admission and display use the parent-observed monotonic
    /// account. The legacy numeric field remains compatible with historical
    /// session/event projections and is never imported into daily receipts.
    pub(crate) fn recorded_total_cost(&self) -> f64 {
        if self.spend_account.is_uninitialised() {
            self.total_cost
        } else {
            self.spend_account.snapshot().recorded_spend()
        }
    }

    pub(crate) fn set_input_output_prices(&mut self, prices: Option<(f64, f64)>) {
        let prices = prices.filter(|(input, output)| {
            input.is_finite() && *input >= 0.0 && output.is_finite() && *output >= 0.0
        });
        (self.input_token_cost, self.output_token_cost) = prices.unwrap_or((0.0, 0.0));
        self.input_output_prices_known = Some(prices.is_some());
    }

    /// Whether the recorded cost may undercount: prices are unknown or spend
    /// tracking failed.
    pub(crate) fn cost_is_incomplete(&self) -> bool {
        self.known_input_output_prices().is_none() || self.spend_account.snapshot().tracking_error
    }

    /// The cost as the statusline and exports show it: the recorded amount,
    /// marked `+?` when it may be incomplete, or `?` when nothing is priced.
    #[cfg(feature = "export")]
    pub(crate) fn cost_display(&self) -> String {
        let amount = self.recorded_total_cost();
        match (self.cost_is_incomplete(), amount > 0.0) {
            (false, _) => format!("${amount:.4}"),
            (true, true) => format!("${amount:.4}+?"),
            (true, false) => "price unknown".into(),
        }
    }

    pub(crate) fn known_input_output_prices(&self) -> Option<(f64, f64)> {
        let known = self
            .input_output_prices_known
            .unwrap_or(self.input_token_cost > 0.0 || self.output_token_cost > 0.0);
        (known
            && self.input_token_cost.is_finite()
            && self.input_token_cost >= 0.0
            && self.output_token_cost.is_finite()
            && self.output_token_cost >= 0.0)
            .then_some((self.input_token_cost, self.output_token_cost))
    }

    /// Apply one reconciled provider-usage delta to every persisted accounting
    /// total. Terminal responses are deliberately absent from this API so UI
    /// and headless callers cannot charge an aggregate a second time.
    pub fn charge_usage_delta(&mut self, usage: crate::event::UsageDelta, anthropic_native: bool) {
        let (input, output, cache) = self.request_prices(usage, anthropic_native);
        self.charge_usage_delta_at(usage, anthropic_native, input, output, cache);
    }

    /// The session's rates for one request, with the model's long-context
    /// premium when this request's prompt exceeds its threshold.
    fn request_prices(
        &self,
        usage: crate::event::UsageDelta,
        anthropic_native: bool,
    ) -> (f64, f64, crate::pricing::CachePrices) {
        let cache = self.cache_prices();
        match crate::pricing::LongContextPrices::for_model(
            &self.provider,
            &self.model,
            self.known_input_output_prices(),
        ) {
            Some(tier) if tier.applies(anthropic_native, usage) => {
                tier.reprice(self.input_token_cost, cache)
            }
            _ => (self.input_token_cost, self.output_token_cost, cache),
        }
    }

    #[cfg(feature = "goal")]
    /// Count a judge call's tokens as unpriced, including cached and
    /// cache-creation input for an Anthropic-native judge, the same way for a
    /// judge with no price and one whose price cannot cost this usage.
    fn add_unpriced_judge_tokens(&mut self, charge: &crate::extras::goal::judge::JudgeCharge) {
        self.unpriced_judge_tokens = self
            .unpriced_judge_tokens
            .saturating_add(Self::real_input_tokens(
                charge.anthropic_native,
                charge.usage.input_tokens,
                charge.usage.total_tokens,
                charge.usage.output_tokens,
                charge.usage.cached_input_tokens,
                charge.usage.cache_creation_input_tokens,
            ))
            .saturating_add(charge.usage.output_tokens);
    }

    /// Charge a goal completion-judge call at the judge model's own prices
    /// (mini-agent-kfsup). Its tokens always join the session totals; with no
    /// known price they add no cost and are counted in
    /// [`Self::unpriced_judge_tokens`] instead. Returns false when unpriced.
    #[cfg(feature = "goal")]
    pub fn charge_judge_call(&mut self, charge: &crate::extras::goal::judge::JudgeCharge) -> bool {
        match charge.prices {
            Some((input_cost, output_cost)) => {
                self.charge_usage_delta_at(
                    charge.usage,
                    charge.anthropic_native,
                    input_cost,
                    output_cost,
                    charge.cache_prices,
                );
                let priced = charge
                    .cache_prices
                    .checked_cost(
                        charge.anthropic_native,
                        charge.usage,
                        input_cost,
                        output_cost,
                    )
                    .is_some();
                if !priced {
                    self.add_unpriced_judge_tokens(charge);
                }
                priced
            }
            None => {
                self.charge_usage_delta_at(
                    charge.usage,
                    charge.anthropic_native,
                    0.0,
                    0.0,
                    crate::pricing::CachePrices::default(),
                );
                self.add_unpriced_judge_tokens(charge);
                false
            }
        }
    }

    pub(crate) fn charge_usage_delta_at(
        &mut self,
        usage: crate::event::UsageDelta,
        anthropic_native: bool,
        input_token_cost: f64,
        output_token_cost: f64,
        cache_prices: crate::pricing::CachePrices,
    ) {
        self.total_input_tokens = self.total_input_tokens.saturating_add(usage.input_tokens);
        self.total_output_tokens = self.total_output_tokens.saturating_add(usage.output_tokens);
        self.total_cached_input_tokens = self
            .total_cached_input_tokens
            .saturating_add(usage.cached_input_tokens);
        self.total_hosted_search_requests = self
            .total_hosted_search_requests
            .saturating_add(usage.hosted_search_requests);
        self.total_cache_creation = rig::completion::CacheCreationUsage::add_optional(
            self.total_cache_creation_input_tokens,
            self.total_cache_creation,
            usage.cache_creation_input_tokens,
            usage.cache_creation,
        );
        self.total_cache_creation_input_tokens = self
            .total_cache_creation_input_tokens
            .saturating_add(usage.cache_creation_input_tokens);
        self.total_real_input_tokens =
            self.total_real_input_tokens
                .saturating_add(Self::real_input_tokens(
                    anthropic_native,
                    usage.input_tokens,
                    usage.total_tokens,
                    usage.output_tokens,
                    usage.cached_input_tokens,
                    usage.cache_creation_input_tokens,
                ));
        self.total_cost += usage.reported_cost().unwrap_or_else(|| {
            cache_prices.estimate_cost(anthropic_native, usage, input_token_cost, output_token_cost)
        });
    }

    #[cfg(test)]
    pub fn add_tool_result(&mut self, name: &str, output: &str) -> String {
        self.add_tool_result_with_artifact(name, output).0
    }

    /// Add a tool result and return the separately persisted artifact, when
    /// the long-output path was used. The interactive UI records that path in
    /// its pending-turn transaction so a later failure can remove it.
    #[cfg(test)]
    pub(crate) fn add_tool_result_with_artifact(
        &mut self,
        name: &str,
        output: &str,
    ) -> (String, Option<std::path::PathBuf>) {
        let (content, _, artifact) = self.tool_result_content("", name, output);
        self.add_message(MessageRole::ToolResult, &content);
        (content, artifact)
    }

    fn tool_result_content(
        &self,
        id: &str,
        name: &str,
        output: &str,
    ) -> (String, String, Option<std::path::PathBuf>) {
        if let Some(path) = self.tool_result_spills.take(id, name, output) {
            return (format!("{name}:\n{output}"), output.to_string(), Some(path));
        }
        if tool_result_is_self_bounded(name) {
            let limits = crate::agent::tools::limits::current();
            let Some(output_chars) = exceeds_self_bounded_backstop(output, limits.max_result_chars)
            else {
                return (format!("{name}:\n{output}"), output.to_string(), None);
            };
            return match storage::save_tool_output(&self.id, name, output) {
                Ok(path) => {
                    let replay_output =
                        format_backstopped_tool_output(output, output_chars, Some(&path), limits);
                    (
                        format!("{name}:\n{replay_output}"),
                        replay_output,
                        Some(path),
                    )
                }
                Err(err) => {
                    let replay_output = format!(
                        "{output}\n\n[failed to save long tool output separately; kept full output in session to avoid data loss: {err}]"
                    );
                    (format!("{name}:\n{replay_output}"), replay_output, None)
                }
            };
        }
        let limits = self.tool_result_spills.limits();
        if output.len() <= limits.threshold {
            return (format!("{name}:\n{output}"), output.to_string(), None);
        }
        let output_chars = output.chars().count();
        if output_chars <= limits.threshold {
            return (format!("{name}:\n{output}"), output.to_string(), None);
        }

        match storage::save_tool_output(&self.id, name, output) {
            Ok(path) => {
                let replay_output =
                    format_spilled_tool_output_with(limits, output, output_chars, &path);
                (
                    format!("{name}:\n{replay_output}"),
                    replay_output,
                    Some(path),
                )
            }
            Err(err) => {
                let replay_output = format!(
                    "{output}\n\n[failed to save long tool output separately; kept full output in session to avoid data loss: {err}]"
                );
                (format!("{name}:\n{replay_output}"), replay_output, None)
            }
        }
    }

    /// Record one tool call a *nested* agent made while the parent's own turn
    /// was running.
    ///
    /// The record keeps a synthetic identity and the raw arguments in a
    /// [`PersistedToolMessage::Call`] payload so `convert_history` can replay
    /// it as a real `function_call` instead of flattening it to a lossy
    /// `[SubagentToolCall]: ...` prose line. `content` stays the bounded
    /// human-readable summary the UI, exports and the advisor already render.
    ///
    /// The parent never observes the *nested* tool's output — no subagent
    /// tool-result event reaches this session — so no result record is written
    /// here. Replay closes the pair itself; see
    /// `runner::convert_history_uncached`.
    #[cfg(any(feature = "subagents", all(test, feature = "acp")))]
    pub fn add_subagent_tool_call(&mut self, name: &str, args: &serde_json::Value) {
        let id = self.next_subagent_tool_call_id();
        self.add_message_with_tool_data(
            MessageRole::SubagentToolCall,
            &crate::ui::utils::format_tool_call_summary(name, args),
            Some(id.as_str()),
            Some(PersistedToolMessage::Call {
                name: CompactString::new(name),
                arguments: args.clone(),
            }),
        );
    }

    /// A synthetic identity for the next subagent tool-call record.
    ///
    /// It must never be mistaken for an identity the parent model produced:
    /// those are the provider's own (`toolu_...`, `call_...`, `fc_...`) or
    /// rig's `internal_<uuid>` lifecycle id, so the prefix alone separates
    /// them. The position suffix keeps live records distinct from one another,
    /// which is what replay needs to refuse a duplicated identity.
    #[cfg(any(feature = "subagents", all(test, feature = "acp")))]
    fn next_subagent_tool_call_id(&self) -> String {
        format!("{SUBAGENT_TOOL_CALL_ID_PREFIX}{}", self.messages.len())
    }

    #[cfg(feature = "multimodal")]
    pub fn drain_media(&mut self) -> Vec<crate::extras::multimodal::MediaAttachment> {
        std::mem::take(&mut self.pending_media)
    }

    /// The true prompt size occupying the context window, normalizing across
    /// providers' differing cache-usage reporting.
    ///
    /// The Anthropic-native route reports `input_tokens` counting *only* the
    /// uncached portion of the prompt; the cache-read and cache-creation tokens
    /// are reported in separate fields even though they still occupy the context
    /// window. So there the real prompt size is the sum of all three. The
    /// OpenAI, Gemini and OpenRouter fold the cached subset into `input_tokens`,
    /// so adding cache-detail fields would double-count. Some compatible
    /// gateways report a smaller `input_tokens` value but preserve the full
    /// prompt in `total_tokens - output_tokens`; that normalized total is used
    /// when it is larger than the primary input count.
    ///
    /// `anthropic_native` must be the *resolved protocol route*, not a literal
    /// provider-name comparison — a custom gateway with `provider_type =
    /// "anthropic"` uses the native route under a different name, while
    /// OpenRouter serving a Claude model does not. Compute it with
    /// [`Config::is_anthropic_native`](crate::config::Config::is_anthropic_native).
    pub fn real_input_tokens(
        anthropic_native: bool,
        input_tokens: u64,
        total_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: u64,
        cache_creation_input_tokens: u64,
    ) -> u64 {
        if anthropic_native {
            input_tokens
                .saturating_add(cached_input_tokens)
                .saturating_add(cache_creation_input_tokens)
        } else {
            input_tokens.max(total_tokens.saturating_sub(output_tokens))
        }
    }

    #[cfg(test)]
    pub fn set_calibration(&mut self, input_tokens: u64, output_tokens: u64) {
        self.set_calibration_with_cleared_tool_results(input_tokens, output_tokens, 0);
    }

    pub fn set_calibration_with_cleared_tool_results(
        &mut self,
        input_tokens: u64,
        output_tokens: u64,
        cleared_tool_results: usize,
    ) {
        if input_tokens == 0 {
            return;
        }
        self.calibrated_tokens = input_tokens.saturating_add(output_tokens);
        self.calibrated_msg_count = self.messages.len();
        if cleared_tool_results == 0 {
            self.calibrated_tool_results_cleared = 0;
            return;
        }
        let (_, first_live) = self.compacted_context();
        self.calibrated_tool_results_cleared = self.messages[first_live..]
            .iter()
            .filter(|message| message.role == MessageRole::ToolResult)
            .take(cleared_tool_results)
            .count();
    }

    /// Anchor the context estimate on a finished turn's reported usage when
    /// no per-call snapshot exists (headless and ACP; the TUI calibrates per
    /// call). `usage` aggregates `calls` provider requests, so the per-call
    /// mean is used: it never exceeds the final call's real prompt size and
    /// so corrects the cold estimate without overshooting
    /// (mini-agent-nvnkx.163).
    pub(crate) fn calibrate_from_turn_usage(
        &mut self,
        usage: crate::event::UsageDelta,
        anthropic_native: bool,
        calls: u64,
    ) {
        let calls = calls.max(1);
        let input = Self::real_input_tokens(
            anthropic_native,
            usage.input_tokens,
            usage.total_tokens,
            usage.output_tokens,
            usage.cached_input_tokens,
            usage.cache_creation_input_tokens,
        );
        let real = (input / calls).saturating_add(usage.output_tokens / calls);
        if real > self.total_estimated_tokens {
            self.total_estimated_tokens = real;
        }
        self.set_calibration_with_cleared_tool_results(
            input / calls,
            usage.output_tokens / calls,
            0,
        );
    }

    /// Mark messages appended after the most recent provider usage event as
    /// covered by that calibration. The usage already includes the completed
    /// assistant output, even though the UI persists that message on `Done`.
    pub fn reanchor_calibration_to_current_messages(&mut self) {
        if self.calibrated_tokens > 0 {
            self.calibrated_msg_count = self.messages.len();
        }
    }

    pub fn reset_calibration(&mut self) {
        self.calibrated_tokens = 0;
        self.calibrated_msg_count = 0;
        self.calibrated_tool_results_cleared = 0;
    }

    /// Truncate the conversation to `new_len` messages while keeping the context
    /// figure accurate (used by `/undo` and the failed-send rollback).
    ///
    /// If any removed message was part of the calibration anchor, subtract its
    /// estimated tokens from the anchor rather than discarding the whole
    /// calibration. Resetting to a cold estimate would undercount (the estimate
    /// omits tool schemas), and leaving the anchor untouched would overcount by
    /// the removed turn — subtracting keeps the figure ≈ the real remaining
    /// size. Messages beyond the anchor were never in it, so removing them only
    /// shrinks the estimated tail.
    pub fn truncate_to(&mut self, new_len: usize) {
        if new_len >= self.messages.len() {
            return;
        }
        let cal = self.calibrated_msg_count.min(self.messages.len());
        if self.calibrated_tokens > 0 && new_len < cal {
            let (_, first_live) = self.compacted_context();
            let retained_live_start = first_live.min(new_len);
            let mut result_ordinal = self.messages[retained_live_start..new_len]
                .iter()
                .filter(|message| message.role == MessageRole::ToolResult)
                .count();
            let removed = self.messages[new_len..cal]
                .iter()
                .enumerate()
                .map(|(offset, message)| {
                    let index = new_len + offset;
                    let is_live_result =
                        index >= first_live && message.role == MessageRole::ToolResult;
                    let tokens = if is_live_result
                        && result_ordinal < self.calibrated_tool_results_cleared
                    {
                        projected_tool_result_tokens(message)
                    } else {
                        message.estimated_tokens
                    };
                    if is_live_result {
                        result_ordinal = result_ordinal.saturating_add(1);
                    }
                    tokens
                })
                .fold(0u64, u64::saturating_add);
            self.calibrated_tokens = self.calibrated_tokens.saturating_sub(removed);
            self.calibrated_msg_count = new_len;
            let remaining_results = self.messages[retained_live_start..new_len]
                .iter()
                .filter(|message| message.role == MessageRole::ToolResult)
                .count();
            self.calibrated_tool_results_cleared =
                self.calibrated_tool_results_cleared.min(remaining_results);
        }
        self.file_checkpoints.retire_from(new_len);
        self.messages.truncate(new_len);
        // The futile-compaction byte floor described the dropped history; a
        // rewound session must re-evaluate mid-turn byte pressure from scratch.
        self.bytes_after_last_compaction = None;
        self.retain_visible_replay_metadata();
        self.total_estimated_tokens = self.messages.iter().map(|m| m.estimated_tokens).sum();
        self.read_tracker.clear();
    }

    /// Rewind the conversation to `new_len` messages, capturing a single-step
    /// restore point first so the cut can be undone with [`redo`](Self::redo).
    ///
    /// This is the shared primitive behind both `/undo` (rewind by one turn) and
    /// the `/rewind` picker (rewind to a chosen earlier point): the only
    /// difference between them is which `new_len` they pass. Returns the number
    /// of messages removed (0 if `new_len` is already at or past the end, in
    /// which case no restore point is recorded).
    pub fn rewind_to(&mut self, new_len: usize) -> usize {
        if new_len >= self.messages.len() {
            return 0;
        }
        let removed = self.messages.len() - new_len;
        self.rewind_undo = Some(RewindUndo {
            messages: self.messages[new_len..].to_vec(),
            tail_only: true,
            total_estimated_tokens: self.total_estimated_tokens,
            calibrated_tokens: self.calibrated_tokens,
            calibrated_msg_count: self.calibrated_msg_count,
            calibrated_tool_results_cleared: self.calibrated_tool_results_cleared,
            compactions: Some(self.compactions.clone()),
            tool_call_provenance: Some(self.tool_call_provenance.clone()),
        });
        self.truncate_to(new_len);
        removed
    }

    /// Restore the messages removed by the most recent [`rewind_to`](Self::rewind_to)
    /// (i.e. the last `/undo` or rewind). Returns false when there is nothing to
    /// restore. The restore point is consumed, and is also invalidated as soon
    /// as the conversation moves forward again (see [`add_message`](Self::add_message)),
    /// so `/redo` only ever reaches back to the cut it directly reverses.
    pub fn redo(&mut self) -> bool {
        match self.rewind_undo.take() {
            Some(u) => {
                if u.tail_only {
                    self.messages.extend(u.messages);
                } else {
                    // Compatibility with the pre-tail-only persisted shape.
                    self.messages = u.messages;
                }
                if let Some(compactions) = u.compactions {
                    self.compactions = compactions;
                }
                if let Some(provenance) = u.tool_call_provenance {
                    self.tool_call_provenance = provenance;
                }
                self.mark_history_changed();
                // Restored messages invalidate the recorded compaction floor.
                // Restored content was not measured by the last compaction.
                self.bytes_after_last_compaction = None;
                self.total_estimated_tokens = u.total_estimated_tokens;
                self.calibrated_tokens = u.calibrated_tokens;
                self.calibrated_msg_count = u.calibrated_msg_count;
                self.calibrated_tool_results_cleared = u.calibrated_tool_results_cleared;
                self.read_tracker.clear();
                true
            }
            None => false,
        }
    }

    /// True while the context figure is still an estimate — no provider usage
    /// has been reported yet (or it was reset by `/clear`). The status bar marks
    /// the estimated value so the snap to the real number on the first response
    /// reads as a refinement rather than a surprise.
    pub fn ctx_is_estimated(&self) -> bool {
        self.calibrated_tokens == 0
    }

    #[cfg(any(feature = "acp", test))]
    pub(crate) fn compacted_image_bytes(&self) -> usize {
        self.compactions
            .last()
            .filter(|_| self.compacted_context().0.is_some())
            .map_or(0, |record| record.images.serialized_bytes())
    }

    fn compacted_image_token_estimate(&self) -> u64 {
        self.compactions
            .last()
            .filter(|_| self.compacted_context().0.is_some())
            .map_or(0, |record| record.images.estimated_tokens())
    }

    pub fn effective_context_tokens(&self) -> u64 {
        if self.calibrated_tokens == 0 {
            // No real usage yet: per-message estimates cover only `messages`, so
            // add the fixed overhead (system prompt, tools, context files) that
            // every request also carries. After calibration this overhead is
            // already inside the anchor, so it is not added in that branch.
            return self
                .overhead_tokens
                .saturating_add(self.total_estimated_tokens)
                .saturating_add(self.compacted_image_token_estimate());
        }
        let start = self.calibrated_msg_count.min(self.messages.len());
        let delta: u64 = self.messages[start..]
            .iter()
            .map(|m| m.estimated_tokens)
            .sum();
        self.calibrated_tokens.saturating_add(delta)
    }

    /// Clone the durable transcript into the model-visible form used for the
    /// next request, replacing all but the newest `keep_recent` tool results
    /// with compact recovery notices. Calls and message identities remain
    /// intact, and the persisted session is never mutated.
    pub fn context_messages_with_pruned_tool_results(
        &self,
        keep_recent: usize,
    ) -> Vec<SessionMessage> {
        let view = self.pruned_context(keep_recent);
        let mut messages = self.messages.clone();
        for (index, replacement) in view.replaced {
            messages[index] = replacement;
        }
        messages
    }

    /// The same projection as [`Self::context_messages_with_pruned_tool_results`]
    /// without copying the transcript: unchanged messages are borrowed and only
    /// the cleared tool results are projected into owned replacements.
    pub fn pruned_context(&self, keep_recent: usize) -> PrunedContext<'_> {
        let (_, first_live) = self.compacted_context();
        let mut remaining_to_clear = self.live_tool_result_clear_count(first_live, keep_recent);
        let mut replaced = Vec::new();

        for (offset, original) in self.messages[first_live..].iter().enumerate() {
            if remaining_to_clear == 0 {
                break;
            }
            if original.role != MessageRole::ToolResult {
                continue;
            }
            remaining_to_clear -= 1;
            let mut message = original.clone();
            let (content, notice) = projected_cleared_tool_result(&message);
            message.content = CompactString::new(content);
            message.estimated_tokens = Self::estimate_tokens(&message.content);
            if let Some(PersistedToolMessage::Result { output, .. }) = &mut message.tool {
                *output = CompactString::new(notice);
            }
            replaced.push((first_live + offset, message));
        }

        PrunedContext {
            messages: &self.messages,
            replaced,
        }
    }

    /// Emergency relief for a tool batch the window cannot hold (mini-agent-xtrwg).
    ///
    /// Compaction never touches the protected recent tail, so one oversized
    /// batch of individually legal results is otherwise resent unchanged.
    /// While the cold live-context estimate exceeds `budget_tokens`, replace
    /// the largest live image-free tool results (largest first) with a
    /// head/tail preview and a spill path to the full text. Call/result
    /// pairing is untouched (only the result text changes). Returns the
    /// estimated tokens freed.
    pub(crate) fn shrink_recent_tool_results_to_fit(&mut self, budget_tokens: u64) -> u64 {
        const PREVIEW: ToolResultSpillLimits = ToolResultSpillLimits {
            threshold: 0,
            head: 3_000,
            tail: 1_000,
        };
        let before = self.cold_context_tokens_after_tool_result_pruning(usize::MAX);
        let mut current = before;
        let (_, first_live) = self.compacted_context();
        let mut shrunk = std::collections::BTreeSet::new();
        let mut changed = false;
        while current > budget_tokens {
            let candidate = self.messages[first_live..]
                .iter()
                .enumerate()
                .filter(|(offset, message)| {
                    !shrunk.contains(&(first_live + offset))
                        && message.role == MessageRole::ToolResult
                        && matches!(&message.tool,
                            Some(PersistedToolMessage::Result { images, .. }) if images.is_empty())
                })
                .max_by_key(|(_, message)| message.estimated_tokens)
                .map(|(offset, message)| (first_live + offset, message.estimated_tokens));
            let Some((index, tokens)) = candidate else {
                break;
            };
            shrunk.insert(index);
            // Nothing to gain below roughly the preview size.
            if tokens <= Self::estimate_tokens(&"x".repeat(PREVIEW.head + PREVIEW.tail)) + 200 {
                break;
            }
            let session_id = self.id.clone();
            let message = &mut self.messages[index];
            let Some(PersistedToolMessage::Result {
                output,
                artifact_path,
                ..
            }) = &mut message.tool
            else {
                continue;
            };
            let name = message
                .content
                .split_once('\n')
                .map_or("tool", |(label, _)| label.trim_end_matches(':'))
                .to_string();
            let path = match artifact_path
                .as_deref()
                .map(std::path::PathBuf::from)
                .filter(|path| path.exists())
            {
                Some(path) => path,
                None => match storage::save_tool_output(&session_id, &name, output) {
                    Ok(path) => path,
                    Err(error) => {
                        tracing::warn!(%error, "could not spill a tool result for relief");
                        continue;
                    }
                },
            };
            let chars = output.chars().count();
            let preview = format_spilled_tool_output_with(PREVIEW, output, chars, &path);
            *artifact_path = Some(CompactString::new(path.to_string_lossy()));
            *output = CompactString::new(&preview);
            let content = format!("{name}:\n{preview}");
            let new_tokens = Self::estimate_tokens(&content);
            message.content = CompactString::new(content);
            message.estimated_tokens = new_tokens;
            changed = true;
            current = current.saturating_sub(tokens.saturating_sub(new_tokens));
            self.total_estimated_tokens = self
                .total_estimated_tokens
                .saturating_sub(tokens.saturating_sub(new_tokens));
        }
        if !changed {
            return 0;
        }
        self.reset_calibration();
        self.mark_history_changed();
        before.saturating_sub(self.cold_context_tokens_after_tool_result_pruning(usize::MAX))
    }

    /// Estimated live-context pressure after old tool results are cleared.
    /// Provider calibration remains the best available absolute anchor; the
    /// estimator applies the per-message delta in either direction so clearing
    /// an unusually short result cannot make the gate undercount the request.
    pub fn effective_context_tokens_after_tool_result_pruning(&self, keep_recent: usize) -> u64 {
        self.context_tokens_after_pruning(keep_recent, true)
    }

    /// As [`Self::effective_context_tokens_after_tool_result_pruning`] but
    /// ignoring provider calibration, i.e. the figure a calibration reset
    /// would report. Compare it with a post-reset figure (compaction resets
    /// calibration) so a before/after "freed" check never mixes a calibrated
    /// number with a cold estimate.
    pub fn cold_context_tokens_after_tool_result_pruning(&self, keep_recent: usize) -> u64 {
        self.context_tokens_after_pruning(keep_recent, false)
    }

    fn context_tokens_after_pruning(&self, keep_recent: usize, calibrated: bool) -> u64 {
        let calibrated_tokens = if calibrated {
            self.calibrated_tokens
        } else {
            0
        };
        let (_, first_live) = self.compacted_context();
        let current_clear = self.live_tool_result_clear_count(first_live, keep_recent);
        let anchor = self.calibrated_msg_count.min(self.messages.len());
        if calibrated_tokens != 0 && current_clear == 0 && self.calibrated_tool_results_cleared == 0
        {
            return self.messages[anchor..]
                .iter()
                .fold(calibrated_tokens, |total, message| {
                    total.saturating_add(message.estimated_tokens)
                });
        }
        let mut effective = if calibrated_tokens == 0 {
            self.overhead_tokens
                .saturating_add(self.compacted_image_token_estimate())
        } else {
            calibrated_tokens
        };
        let mut result_ordinal = 0usize;

        for (index, message) in self.messages.iter().enumerate() {
            let is_live_result = index >= first_live && message.role == MessageRole::ToolResult;
            let current_pruned = is_live_result && result_ordinal < current_clear;
            if calibrated_tokens == 0 || index >= anchor {
                let current_tokens = if current_pruned {
                    projected_tool_result_tokens(message)
                } else {
                    message.estimated_tokens
                };
                effective = effective.saturating_add(current_tokens);
            } else {
                let old_pruned =
                    is_live_result && result_ordinal < self.calibrated_tool_results_cleared;
                if old_pruned != current_pruned {
                    let replacement = projected_tool_result_tokens(message);
                    let original = message.estimated_tokens;
                    let (old, new) = if current_pruned {
                        (original, replacement)
                    } else {
                        (replacement, original)
                    };
                    effective = apply_token_estimate_delta(effective, old, new);
                }
            }

            if is_live_result {
                result_ordinal = result_ordinal.saturating_add(1);
            }
        }
        effective
    }

    /// Whether any of the first `end` messages carries an image (user prompt
    /// or tool result).
    pub(crate) fn prefix_has_images(&self, end: usize) -> bool {
        self.messages.iter().take(end).any(|message| {
            message.user.as_ref().is_some_and(user::PersistedUserMessage::has_images)
                || matches!(&message.tool, Some(PersistedToolMessage::Result { images, .. }) if !images.is_empty())
        })
    }

    /// Cheap estimate of the encoded session size, dominated by base64 images
    /// (user prompts and tool results), message text, retained compaction
    /// pixels and the native replay payload (counted, never copied).
    pub(crate) fn approx_persisted_bytes(&self) -> usize {
        let messages = self.messages.iter().fold(0usize, |total, message| {
            let user = message.user.as_ref().map_or(0, |user| {
                user.blocks().iter().fold(0usize, |sum, block| {
                    sum.saturating_add(match block {
                        user::UserBlock::Text { text } => text.len(),
                        user::UserBlock::Image { data, .. } => data.len(),
                    })
                })
            });
            let tool = match &message.tool {
                Some(PersistedToolMessage::Result { output, images, .. }) => {
                    images.iter().fold(output.len(), |sum, image| {
                        sum.saturating_add(image.encoded_len())
                    })
                }
                _ => 0,
            };
            total
                .saturating_add(message.content.len())
                .saturating_add(user)
                .saturating_add(tool)
        });
        // The persisted JSON also carries the active compaction's retained
        // pixels and the native replay payload; leaving them out hid up to
        // ~11 MiB of the real file from the trigger (mini-agent-g4bww).
        let images = self.compactions.iter().fold(0usize, |sum, record| {
            sum.saturating_add(record.images.approx_encoded_bytes())
        });
        let native = self
            .native_history
            .iter()
            .chain(self.retired_native_history.iter())
            .fold(0usize, |sum, history| {
                sum.saturating_add(
                    native_replay::bounded_serialized(history, native_replay::MAX_NATIVE_PAYLOAD)
                        .unwrap_or(native_replay::MAX_NATIVE_PAYLOAD),
                )
            });
        messages.saturating_add(images).saturating_add(native)
    }

    /// The futility floor describes content that may no longer exist. Lower it
    /// to the current size whenever messages are removed (mini-agent-24lo9).
    pub(crate) fn clamp_compaction_floor(&mut self) {
        if let Some(floor) = self.bytes_after_last_compaction {
            self.bytes_after_last_compaction = Some(floor.min(self.approx_persisted_bytes()));
        }
    }

    /// Whether the encoded session passed `fraction` of the persisted-session
    /// byte ceiling, the point where compaction must run before saves stop.
    #[cfg(test)]
    pub(crate) fn size_pressure(&self, fraction: Option<f64>) -> bool {
        fraction.is_some_and(|fraction| {
            self.approx_persisted_bytes() as f64 > storage::MAX_SESSION_BYTES as f64 * fraction
        })
    }

    /// Byte pressure for arming the mid-turn boundary. Unlike
    /// [`size_pressure`](Self::size_pressure) it is false when the last
    /// compaction already left the session over the threshold: the remaining
    /// bytes are retained pixels that summarizing cannot shrink, so stopping
    /// at every tool batch would only re-run a futile compaction each segment
    /// (mini-agent-cbjft).
    pub(crate) fn mid_turn_size_pressure(&self, fraction: Option<f64>) -> bool {
        self.actionable_size_pressure(fraction)
    }

    /// Byte pressure that a further compaction can still relieve. Every
    /// auto-compaction decision (mid-turn, between turns, headless) uses it so
    /// a session pinned over the threshold by retained pixels does not pay for
    /// a futile summarizer request each turn (mini-agent-stgyu).
    pub(crate) fn actionable_size_pressure(&self, fraction: Option<f64>) -> bool {
        let Some(fraction) = fraction else {
            return false;
        };
        let threshold = storage::MAX_SESSION_BYTES as f64 * fraction;
        let bytes = self.approx_persisted_bytes();
        bytes as f64 > threshold
            && self.bytes_after_last_compaction.is_none_or(|floor| {
                // The suppression ends once the session has grown
                // materially past what the futile compaction left, so a
                // later tool-heavy turn still gets mid-turn relief.
                floor as f64 <= threshold
                    || bytes > floor.saturating_add(storage::MID_TURN_REARM_GROWTH_BYTES)
            })
    }

    pub fn needs_compaction_after_tool_result_pruning(
        &self,
        reserve_tokens: u64,
        keep_recent: usize,
    ) -> bool {
        self.needs_compaction_with_pending_after_tool_result_pruning(reserve_tokens, 0, keep_recent)
    }

    pub fn needs_compaction_with_pending_after_tool_result_pruning(
        &self,
        reserve_tokens: u64,
        pending_tokens: u64,
        keep_recent: usize,
    ) -> bool {
        if self.context_window == 0 {
            return false;
        }
        self.effective_context_tokens_after_tool_result_pruning(keep_recent)
            .saturating_add(pending_tokens)
            > self.context_window.saturating_sub(reserve_tokens)
    }

    fn live_tool_result_clear_count(&self, first_live: usize, keep_recent: usize) -> usize {
        let live = &self.messages[first_live..];
        if keep_recent >= live.len() {
            return 0;
        }
        live.iter()
            .filter(|message| message.role == MessageRole::ToolResult)
            .count()
            .saturating_sub(keep_recent)
    }

    pub(crate) fn tool_results_cleared_for_retention(&self, keep_recent: usize) -> usize {
        let (_, first_live) = self.compacted_context();
        self.live_tool_result_clear_count(first_live, keep_recent)
    }

    /// Pick the compaction boundary: `messages[..cut]` get summarized and
    /// `messages[cut..]` are kept as recent context. Walks backward summing
    /// per-message `estimated_tokens` until `keep_recent` is covered.
    ///
    /// This deliberately stays in the per-message estimate scale rather than
    /// the calibrated total: it is a *relative* comparison among messages (how
    /// far back does `keep_recent` reach), so any uniform estimator bias
    /// cancels out. Calibration only matters for the absolute total in
    /// `effective_context_tokens`.
    ///
    /// Returns 0 ("nothing old enough to summarize") when every message fits
    /// within `keep_recent`. The initial value is 0, not `messages.len()`, so
    /// an oversized `keep_recent` keeps the recent messages instead of
    /// summarizing the entire history, a case made reachable now that the
    /// compaction gate measures context against real usage (system prompt and
    /// context files can push the real total over budget while the messages
    /// themselves stay small).
    pub fn select_compaction_cut(messages: &[SessionMessage], keep_recent: u64) -> usize {
        let mut accumulated = 0u64;
        let mut cut_idx = 0;
        for (i, msg) in messages.iter().enumerate().rev() {
            if accumulated >= keep_recent {
                cut_idx = i + 1;
                break;
            }
            accumulated = accumulated.saturating_add(msg.estimated_tokens);
        }
        if cut_idx > 0 && cut_idx < messages.len() {
            // A model that calls tools without narrating leaves no User or
            // Assistant record for a long stretch, so a completed call/result
            // batch boundary is also a legal cut: a `ToolCall` that follows a
            // `ToolResult` while no earlier call is still waiting for its
            // result (mini-agent-sskdu.227).
            let batch_starts = Self::completed_batch_starts(&messages[..=cut_idx]);
            while cut_idx > 0
                && !matches!(
                    messages[cut_idx].role,
                    MessageRole::User | MessageRole::Assistant
                )
                && !batch_starts[cut_idx]
            {
                cut_idx -= 1;
            }
        }
        cut_idx
    }

    /// Whether cutting before `messages[idx]` (or at the end) never separates a
    /// tool call from its result and lands on a record a compaction may start
    /// the kept tail with.
    #[cfg(feature = "acp")]
    pub(crate) fn is_legal_cut(messages: &[SessionMessage], idx: usize) -> bool {
        if idx == 0 || idx >= messages.len() {
            return idx == messages.len();
        }
        matches!(
            messages[idx].role,
            MessageRole::User | MessageRole::Assistant
        ) || Self::completed_batch_starts(&messages[..=idx])[idx]
    }

    /// For each index of `messages`, whether it is a `ToolCall` record that
    /// starts a new batch: its predecessor is a `ToolResult` and every earlier
    /// call already has its result, so cutting before it never separates a
    /// call from its result.
    fn completed_batch_starts(messages: &[SessionMessage]) -> Vec<bool> {
        let mut open: HashSet<&str> = HashSet::new();
        let mut starts = Vec::with_capacity(messages.len());
        for (i, msg) in messages.iter().enumerate() {
            starts.push(
                i > 0
                    && msg.role == MessageRole::ToolCall
                    && messages[i - 1].role == MessageRole::ToolResult
                    && open.is_empty(),
            );
            if let Some(id) = msg.tool_call_id.as_deref().filter(|id| !id.is_empty()) {
                match msg.role {
                    MessageRole::ToolCall => {
                        open.insert(id);
                    }
                    MessageRole::ToolResult => {
                        open.remove(id);
                    }
                    _ => {}
                }
            }
        }
        starts
    }

    /// Returns true when the pending payload cannot fit even if the entire
    /// message history were removed. When this is true, compaction cannot
    /// create enough room and the request must be rejected locally.
    pub fn is_irreducible_with_pending(&self, reserve_tokens: u64, pending_tokens: u64) -> bool {
        if self.context_window == 0 {
            return false;
        }
        self.overhead_tokens.saturating_add(pending_tokens)
            >= self.context_window.saturating_sub(reserve_tokens)
    }

    pub fn update_context_window(&mut self, cw: u64) {
        self.context_window = cw;
    }

    /// A short label for session lists: the session's name when it has one,
    /// then a title generated by the opt-in `session_title_model`
    /// (mini-agent-3wsib), otherwise its first user message on one line, cut
    /// to [`SESSION_TITLE_CHARS`] characters. Empty for a session with none.
    ///
    /// The first-message title is derived, not generated: it costs no model
    /// call and names what the session was started for (mini-agent-72jb0).
    pub fn list_title(&self) -> String {
        if !self.name.trim().is_empty() {
            return format!("[{}]", self.name.trim());
        }
        if let Some(title) = self
            .generated_title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
        {
            return title.to_string();
        }
        let first = self.first_prompt.as_deref().or_else(|| {
            self.messages
                .iter()
                .find(|m| m.is_user_authored() && !m.content.trim().is_empty())
                .map(|m| m.content.as_str())
        });
        let Some(first) = first else {
            return String::new();
        };
        let line = first.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.chars().count() <= SESSION_TITLE_CHARS {
            return line;
        }
        let mut cut: String = line.chars().take(SESSION_TITLE_CHARS - 1).collect();
        cut.push('…');
        cut
    }

    /// The [`compaction_ref`] of the summary this session currently replays
    /// as its recap, if it has one.
    #[cfg(feature = "memory")]
    pub fn active_compaction_ref(&self) -> Option<&str> {
        self.compacted_context().0?;
        self.compactions.last()?.memory_ref.as_deref()
    }

    /// Total compactions this session has performed, including pruned ones.
    /// Use this, not `compactions.len()`, wherever the count is user-visible
    /// or part of an identity.
    pub fn compaction_count(&self) -> usize {
        self.compactions
            .first()
            .and_then(|first| first.pruned.as_ref())
            .map_or(0, |pruned| pruned.count)
            + self.compactions.len()
    }

    /// Drop the newest records until `compaction_count()` is at most `count`
    /// (turn rollback). The record carrying the pruned prefix is never
    /// dropped, so the count and chain are not lost.
    pub(crate) fn rollback_compactions_to_count(&mut self, count: usize) {
        while self.compaction_count() > count {
            if self.compactions.len() == 1 && self.compactions[0].pruned.is_some() {
                break;
            }
            if self.compactions.pop().is_none() {
                break;
            }
        }
        if let Some(active) = self.compactions.last_mut() {
            active.images.activate();
        }
    }

    /// Reverses the newest compaction using the transcript it replaced
    /// (`replaced`, from its `.precompact-<n>.jsonl` sidecar): the summary
    /// record at the front is swapped for the original messages
    /// (mini-agent-sskdu.244). Refused when the summary is no longer the first
    /// record, the sidecar does not hold exactly what the compaction replaced,
    /// or a native (Anthropic replay) history is attached, whose digest was
    /// bound to the compacted feed. Returns the number of messages restored.
    pub(crate) fn undo_last_compaction(
        &mut self,
        replaced: Vec<SessionMessage>,
    ) -> anyhow::Result<usize> {
        anyhow::ensure!(
            self.native_history_snapshot().is_none(),
            "this session has a native Anthropic replay history; compaction cannot be undone"
        );
        let Some(last) = self.compactions.last() else {
            anyhow::bail!("there is no compaction to undo");
        };
        anyhow::ensure!(
            matches!(self.compacted_context(), (Some(_), 1)),
            "the compaction summary is no longer the first record; it cannot be undone"
        );
        anyhow::ensure!(
            replaced.len() == last.summarized_count && !replaced.is_empty(),
            "the saved transcript does not match the newest compaction"
        );
        anyhow::ensure!(
            self.compactions.len() > 1 || self.compactions[0].pruned.is_none(),
            "the compaction history was folded; the newest compaction cannot be undone"
        );
        let removed = replaced.len();
        self.messages.remove(0);
        self.messages.splice(0..0, replaced);
        self.compactions.pop();
        if let Some(active) = self.compactions.last_mut() {
            active.images.activate();
        }
        self.file_checkpoints.uncompact_prefix(removed);
        self.total_estimated_tokens = self.messages.iter().map(|m| m.estimated_tokens).sum();
        self.reset_calibration();
        self.rewind_undo = None;
        self.mark_history_changed();
        self.read_tracker.clear();
        self.bytes_after_last_compaction = None;
        self.pending_precompact = None;
        self.updated_at = CompactString::new(rfc3339_utc(jiff::Timestamp::now()));
        Ok(removed)
    }

    /// Fold records beyond [`MAX_RETAINED_COMPACTIONS`] into the first
    /// retained record's [`PrunedCompactions`].
    fn prune_compaction_history(&mut self) {
        while self.compactions.len() > MAX_RETAINED_COMPACTIONS {
            let mut removed = self.compactions.remove(0);
            let previous = removed.pruned.take();
            self.compactions[0].pruned = Some(PrunedCompactions::fold(previous, &removed));
        }
    }

    pub fn compacted_context(&self) -> (Option<&str>, usize) {
        let c = match self.compactions.last() {
            Some(c) => c,
            None => return (None, 0),
        };
        // Locate the summary System message at runtime rather than trusting
        // a stored index, which drifts if messages are inserted before it.
        for (i, msg) in self.messages.iter().enumerate() {
            if msg.role == MessageRole::System && msg.content.as_str() == c.summary.as_str() {
                return (Some(c.summary.as_str()), i + 1);
            }
        }
        (None, 0)
    }

    #[cfg(any(test, feature = "acp"))]
    pub fn compress(&mut self, summary: String, first_kept_index: usize, token_savings: u64) {
        self.apply_compaction(summary, first_kept_index, token_savings, 16 * 1024, 0);
    }

    #[cfg(test)]
    pub(crate) fn compress_with_budget(
        &mut self,
        summary: String,
        first_kept_index: usize,
        token_savings: u64,
        summary_byte_budget: usize,
    ) {
        self.compress_with_budget_restoring(
            summary,
            first_kept_index,
            token_savings,
            summary_byte_budget,
            0,
        );
    }

    /// As [`compress_with_budget`](Self::compress_with_budget), re-attaching
    /// the newest file windows read in the compacted prefix within
    /// `restore_read_tokens` (mini-agent-xzt6g; `0` restores none).
    pub(crate) fn compress_with_budget_restoring(
        &mut self,
        summary: String,
        first_kept_index: usize,
        token_savings: u64,
        summary_byte_budget: usize,
        restore_read_tokens: u64,
    ) {
        // The budget is already bounded by the window-scaled rolling-summary
        // cap (mini-agent-wu3uc), so a large-window session keeps more.
        self.apply_compaction(
            summary,
            first_kept_index,
            token_savings,
            summary_byte_budget,
            restore_read_tokens,
        );
    }

    fn apply_compaction(
        &mut self,
        summary: String,
        first_kept_index: usize,
        token_savings: u64,
        summary_byte_budget: usize,
        restore_read_tokens: u64,
    ) {
        let memory_ref = CompactString::new(compaction_ref(&summary));
        let prose = CompactString::new(crate::provider::bound_summary(
            &summary,
            summary_byte_budget,
        ));
        let restored_reads = compaction::restored_read_windows(
            &self.messages[..first_kept_index.min(self.messages.len())],
            restore_read_tokens,
        );
        let mut file_requests = self
            .compactions
            .last()
            .filter(|_| self.compacted_context().0.is_some())
            .map(|previous| previous.file_requests.clone())
            .unwrap_or_default();
        file_requests.extend(&self.messages[..first_kept_index]);
        let has_previous = self.compacted_context().0.is_some();
        let mut images = if has_previous {
            self.compactions
                .last_mut()
                .map(|previous| previous.images.rollover())
                .unwrap_or_default()
        } else {
            compaction_images::Images::default()
        };
        images.extend(&self.messages[..first_kept_index]);
        let mut summary = file_requests.attach(&summary, summary_byte_budget);
        // The open todos and the active goal are not frozen into the stored
        // summary: `live_recap_blocks` renders them from the live stores each
        // time the recap is replayed (mini-agent-sskdu.236).
        if let Some(restored) = restored_reads {
            summary.push_str("\n\n");
            summary.push_str(&restored);
        }
        let summarized_count = first_kept_index;
        let summary_tokens = Self::estimate_tokens(&summary);

        // Insert a System message with the summary at the boundary
        let summary_msg = SessionMessage {
            user: None,
            recorded_diff: None,
            role: MessageRole::System,
            content: CompactString::from(summary.clone()),
            estimated_tokens: summary_tokens,
            tool_call_id: None,
            tool: None,
        };

        // The title is derived from the first user message; remember it before
        // the drain removes it (mini-agent-sskdu.238).
        if self.first_prompt.is_none() {
            self.first_prompt = self.messages[..first_kept_index.min(self.messages.len())]
                .iter()
                .find(|m| m.is_user_authored() && !m.content.trim().is_empty())
                .map(|m| {
                    // Bounded in chars: one huge word must not be copied whole.
                    let line = m
                        .content
                        .split_whitespace()
                        .take(SESSION_TITLE_CHARS)
                        .collect::<Vec<_>>()
                        .join(" ");
                    CompactString::new(
                        line.chars()
                            .take(SESSION_TITLE_CHARS * 2)
                            .collect::<String>(),
                    )
                });
        }

        // Keep the replaced transcript for the sidecar the next save writes:
        // compaction is otherwise irreversible (mini-agent-sskdu.244).
        self.pending_precompact = Some((
            self.compaction_count() + 1,
            self.messages[..first_kept_index.min(self.messages.len())].to_vec(),
        ));

        // Remove summarized messages and insert summary
        self.messages.drain(..first_kept_index);
        self.messages.insert(0, summary_msg);
        self.file_checkpoints.compact_prefix(first_kept_index);
        self.prune_tool_call_provenance();

        // Recompute total from remaining messages so the count is always
        // consistent — no underflow risk when token_savings is stale.
        self.total_estimated_tokens = self.messages.iter().map(|m| m.estimated_tokens).sum();

        self.compactions.push(Compaction {
            images,
            file_requests,
            summary: CompactString::from(summary),
            prose: Some(prose),
            first_kept_index: 1, // The summary is at index 0
            summarized_count,
            // Net of the inserted summary, restored windows and blocks: what
            // the compaction actually freed (mini-agent-sskdu.242).
            token_savings: token_savings.saturating_sub(summary_tokens),
            created_at: CompactString::new(rfc3339_utc(jiff::Timestamp::now())),
            memory_ref: Some(memory_ref),
            pruned: None,
        });
        self.prune_compaction_history();

        // Compaction reindexes messages, so the calibration anchor no longer
        // lines up and an older redo snapshot is no longer composable. Drop
        // both; the next completed turn re-anchors.
        self.reset_calibration();
        self.rewind_undo = None;
        self.mark_history_changed();
        self.read_tracker.clear();
        self.bytes_after_last_compaction = Some(self.approx_persisted_bytes());
        self.updated_at = CompactString::new(rfc3339_utc(jiff::Timestamp::now()));
    }

    /// Number of leading messages to drain after a compaction whose summarizer
    /// reported `messages_included` summarized messages for a cut of
    /// `cut_idx`. The summarizer contract (`provider::AnyClient::compress_messages_observed_with_timeout`)
    /// counts an oldest prefix of the cut slice, so with full coverage this is
    /// `cut_idx`; a partial count drains only the summarized prefix and leaves
    /// the unsummarized remainder for a later pass. Zero is an error because
    /// inserting a summary without removing anything grows the session and
    /// re-triggers auto-compaction on every turn.
    /// The messages a compaction of the first `cut_idx` messages hands the
    /// summarizer, and how many leading messages were left out of them.
    ///
    /// The previous compaction's summary record sits at index 0 and is passed
    /// to the summarizer separately as the rolling `previous_summary`, so it is
    /// left out here rather than sent twice (mini-agent-g8m5v). It is still
    /// part of the drained prefix: the new summary replaces it. Callers drain
    /// `skipped + compaction_drain_len(cut_idx - skipped, included)`.
    /// The previous compaction's summary as the summarizer should see it: the
    /// model's prose without machine-appended blocks (mini-agent-sskdu.235).
    pub fn previous_summary_prose(&self) -> Option<String> {
        self.compactions
            .last()
            .map(|c| c.prose.as_ref().unwrap_or(&c.summary).to_string())
    }

    pub fn compaction_input(&self, cut_idx: usize) -> (usize, Vec<SessionMessage>) {
        let skipped = match self.compacted_context() {
            (Some(_), 1) if cut_idx > 1 => 1,
            _ => 0,
        };
        // The live model projection may clear old results; the summarizer
        // instead sees the retained transcript, under its own rolling budget.
        // Spill paths remain metadata. No private artifacts are re-read.
        let messages = self.messages[skipped..cut_idx].to_vec();
        (skipped, messages)
    }

    pub fn compaction_drain_len(cut_idx: usize, messages_included: usize) -> anyhow::Result<usize> {
        let drain = messages_included.min(cut_idx);
        if drain == 0 {
            anyhow::bail!("compaction summarized no messages; nothing to drain");
        }
        Ok(drain)
    }

    /// Replaces `messages[..first_kept_index]` with `summary`, re-attaching
    /// recent file windows within `restore_read_tokens`, and returns the
    /// estimated tokens the replaced prefix held. The one commit step shared
    /// by the TUI, headless and ACP compaction drivers.
    pub(crate) fn commit_compaction_prefix(
        &mut self,
        summary: String,
        first_kept_index: usize,
        summary_byte_budget: usize,
        restore_read_tokens: u64,
    ) -> u64 {
        let tokens_before: u64 = self.messages[..first_kept_index]
            .iter()
            .map(|message| message.estimated_tokens)
            .sum();
        self.compress_with_budget_restoring(
            summary,
            first_kept_index,
            tokens_before,
            summary_byte_budget,
            restore_read_tokens,
        );
        tokens_before
    }

    /// Commits a summarizer result for the cut `messages[..cut_idx]` whose
    /// input began after `skipped` leading messages (see
    /// [`compaction_input`](Self::compaction_input)). The summarizer's
    /// `messages_included` is the length of the oldest prefix of the cut slice
    /// it saw; exactly that prefix is drained, so unsummarized history is
    /// never discarded and summarized history never lingers to re-trigger
    /// compaction. `stage_summary` observes the summary and drain length
    /// before the session is mutated. Returns the drain length and the
    /// estimated tokens it removed.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_summarized_cut(
        &mut self,
        skipped: usize,
        cut_idx: usize,
        summary: String,
        summary_byte_budget: usize,
        messages_included: usize,
        restore_read_tokens: u64,
        stage_summary: impl FnOnce(&str, usize),
    ) -> anyhow::Result<(usize, u64)> {
        let first_kept_index =
            skipped + Self::compaction_drain_len(cut_idx - skipped, messages_included)?;
        stage_summary(&summary, first_kept_index);
        let tokens_before = self.commit_compaction_prefix(
            summary,
            first_kept_index,
            summary_byte_budget,
            restore_read_tokens,
        );
        Ok((first_kept_index, tokens_before))
    }
}

/// A borrowed view of the transcript with old tool results projected to their
/// recovery notices; see [`Session::pruned_context`].
pub struct PrunedContext<'a> {
    messages: &'a [SessionMessage],
    /// Owned replacements, ascending by message index.
    replaced: Vec<(usize, SessionMessage)>,
}

impl PrunedContext<'_> {
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// The projected messages from index `start` on.
    pub fn iter_from(&self, start: usize) -> impl Iterator<Item = &SessionMessage> + '_ {
        let mut next = self.replaced.partition_point(|(index, _)| *index < start);
        self.messages
            .iter()
            .enumerate()
            .skip(start)
            .map(move |(index, original)| match self.replaced.get(next) {
                Some((replaced, message)) if *replaced == index => {
                    next += 1;
                    message
                }
                _ => original,
            })
    }
}

#[cfg(test)]
pub(crate) fn format_truncated_tool_output(
    output: &str,
    output_chars: usize,
    path: &Path,
) -> String {
    format_truncated_tool_output_with_notice(
        output,
        output_chars,
        &format!(
            "[full output saved to: {}; use the read tool on this path to inspect the complete output; use offset/limit for lines or character_offset/character_limit inside long lines]",
            path.display()
        ),
    )
}

/// Preserve the live context bound even when artifact persistence fails. The
/// head and tail remain useful, while the notice makes the loss explicit.
#[cfg(test)]
mod turn_calibration_tests {
    use super::*;

    #[test]
    fn turn_usage_anchors_the_context_estimate_for_headless_and_acp() {
        let mut session = Session::new("openai", "gpt-5.5", 128_000, "");
        session.add_message(MessageRole::User, "hello");
        assert_eq!(session.calibrated_tokens, 0);
        let usage = crate::event::UsageDelta {
            input_tokens: 50_000,
            output_tokens: 200,
            total_tokens: 50_200,
            ..Default::default()
        };
        session.calibrate_from_turn_usage(usage, false, 1);
        assert_eq!(session.calibrated_tokens, 50_200);
        // A multi-call turn uses the per-call mean, never the summed input.
        let mut multi = Session::new("openai", "gpt-5.5", 128_000, "");
        multi.add_message(MessageRole::User, "hello");
        multi.calibrate_from_turn_usage(usage, false, 5);
        assert_eq!(multi.calibrated_tokens, 10_040);
        assert!(session.effective_context_tokens() >= 50_200);
    }
}

#[cfg(test)]
pub(crate) fn format_unpersisted_truncated_tool_output(
    output: &str,
    output_chars: usize,
    error: &str,
) -> String {
    format_truncated_tool_output_with_notice(
        output,
        output_chars,
        &format!("[full output could not be saved: {error}]"),
    )
}

#[cfg(test)]
fn format_truncated_tool_output_with_notice(
    output: &str,
    output_chars: usize,
    notice: &str,
) -> String {
    format_truncated_tool_output_with_limits(
        ToolResultSpillLimits::default(),
        output,
        output_chars,
        notice,
    )
}

/// As [`format_truncated_tool_output`], keeping `limits.head` and
/// `limits.tail` characters.
pub(crate) fn format_spilled_tool_output_with(
    limits: ToolResultSpillLimits,
    output: &str,
    output_chars: usize,
    path: &Path,
) -> String {
    format_truncated_tool_output_with_limits(
        limits,
        output,
        output_chars,
        &format!(
            "[full output saved to: {}; use the read tool on this path to inspect the complete output; use offset/limit for lines or character_offset/character_limit inside long lines]",
            path.display()
        ),
    )
}

/// As [`format_unpersisted_truncated_tool_output`] with explicit limits.
pub(crate) fn format_unpersisted_tool_output_with(
    limits: ToolResultSpillLimits,
    output: &str,
    output_chars: usize,
    error: &str,
) -> String {
    format_truncated_tool_output_with_limits(
        limits,
        output,
        output_chars,
        &format!("[full output could not be saved: {error}]"),
    )
}

/// Whether a self-bounded tool result still exceeds the final character
/// backstop (`[tool_limits] max_result_chars`). Byte length is checked first
/// because it is an upper bound on the character count.
pub(crate) fn exceeds_self_bounded_backstop(output: &str, max_chars: usize) -> Option<usize> {
    if output.len() <= max_chars {
        return None;
    }
    let chars = output.chars().count();
    (chars > max_chars).then_some(chars)
}

/// Head/tail-trim a self-bounded result that exceeded the final backstop. The
/// complete output was saved at `path`; the notice names the backstop and how
/// to continue.
pub(crate) fn format_backstopped_tool_output(
    output: &str,
    output_chars: usize,
    path: Option<&Path>,
    limits: crate::agent::tools::limits::ToolLimits,
) -> String {
    let notice = match path {
        Some(path) => format!(
            "[result exceeded the {} character tool-result backstop ([tool_limits] max_result_chars); full output saved to: {}; use the read tool on this path with offset/limit or character_offset/character_limit to inspect the omitted part, or narrow the command]",
            limits.max_result_chars,
            path.display()
        ),
        None => format!(
            "[result exceeded the {} character tool-result backstop ([tool_limits] max_result_chars); the full output could not be saved; narrow the command or request a smaller window]",
            limits.max_result_chars
        ),
    };
    format_truncated_tool_output_with_limits(
        ToolResultSpillLimits {
            threshold: limits.max_result_chars,
            head: limits.backstop_head_chars(),
            tail: limits.backstop_tail_chars(),
        },
        output,
        output_chars,
        &notice,
    )
}

fn format_truncated_tool_output_with_limits(
    limits: ToolResultSpillLimits,
    output: &str,
    output_chars: usize,
    notice: &str,
) -> String {
    // Byte offsets found from each end, so only the kept head and tail are
    // walked and the omitted middle is never scanned or copied.
    let head_end = output
        .char_indices()
        .nth(limits.head)
        .map_or(output.len(), |(index, _)| index);
    let tail_begin = if limits.tail == 0 {
        output.len()
    } else if output_chars <= limits.tail {
        0
    } else {
        output
            .char_indices()
            .rev()
            .nth(limits.tail - 1)
            .map_or(0, |(index, _)| index)
    };
    let head = &output[..head_end];
    let tail = &output[tail_begin.max(head_end)..];
    let omitted = output_chars.saturating_sub(limits.head + limits.tail);

    format!(
        "{head}\n\n[tool output truncated: {output_chars} characters; {omitted} omitted]\n{notice}\n\n{tail}"
    )
}

pub fn cleared_tool_result_notice(artifact_path: Option<&str>) -> String {
    match artifact_path {
        Some(path) => format!(
            "[result cleared: old tool output omitted from the live context; read the spill file at {path} or re-run the tool]"
        ),
        None => CLEARED_TOOL_RESULT_NOTICE.to_string(),
    }
}

fn projected_cleared_tool_result(message: &SessionMessage) -> (String, String) {
    let artifact_path = match &message.tool {
        Some(PersistedToolMessage::Result { artifact_path, .. }) => artifact_path.as_deref(),
        _ => None,
    };
    let notice = cleared_tool_result_notice(artifact_path);
    let content = match message.content.split_once('\n') {
        Some((label, _)) => format!("{label}\n{notice}"),
        None => notice.clone(),
    };
    (content, notice)
}

fn projected_tool_result_tokens(message: &SessionMessage) -> u64 {
    #[cfg(test)]
    PROJECTED_TOOL_RESULT_ESTIMATES.with(|count| count.set(count.get() + 1));
    let (content, _) = projected_cleared_tool_result(message);
    Session::estimate_tokens(&content)
}

#[cfg(test)]
thread_local! {
    static PROJECTED_TOOL_RESULT_ESTIMATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn apply_token_estimate_delta(value: u64, old: u64, new: u64) -> u64 {
    if old >= new {
        value.saturating_sub(old.saturating_sub(new))
    } else {
        value.saturating_add(new.saturating_sub(old))
    }
}

const SHELL_INTERACTION_PREFIX: &str = "User ran `";
const SHELL_INTERACTION_HEADER_END: &str = "`:\n";

/// Render an explicit `!command` interaction (including its leading `!`) and
/// its output as the user-side transcript text stored in the session. The
/// output fence grows past any backtick run inside the output.
pub(crate) fn shell_interaction_message(interaction: &str, output: &str) -> String {
    let longest_run = output.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest_run.max(2) + 1);
    let output = output.strip_suffix('\n').unwrap_or(output);
    format!(
        "{SHELL_INTERACTION_PREFIX}{interaction}{SHELL_INTERACTION_HEADER_END}{fence}\n{output}\n{fence}"
    )
}

/// The original `!command` of a message recorded by
/// [`Session::add_shell_interaction`], or `None` for any other message.
pub(crate) fn shell_interaction_command(content: &str) -> Option<&str> {
    let rest = content.strip_prefix(SHELL_INTERACTION_PREFIX)?;
    let (command, _) = rest.split_once(SHELL_INTERACTION_HEADER_END)?;
    command.starts_with('!').then_some(command)
}

fn cache_split_not_required(required: &bool) -> bool {
    !*required
}

#[cfg(test)]
mod shell_interaction_tests {
    use super::*;

    #[test]
    fn shell_interaction_is_one_user_message_with_fenced_output() {
        let mut session = Session::new("openai", "model", 1_000, "");
        session.add_shell_interaction("!ls -a", "a\nb\n");
        assert_eq!(session.messages.len(), 1);
        let message = &session.messages[0];
        assert_eq!(message.role, MessageRole::User);
        assert_eq!(message.content, "User ran `!ls -a`:\n```\na\nb\n```");
        assert_eq!(shell_interaction_command(&message.content), Some("!ls -a"));
    }

    #[test]
    fn fence_outgrows_backticks_in_output_and_plain_text_is_not_a_command() {
        let content = shell_interaction_message("!cat x.md", "```rust\nfn f() {}\n```");
        assert!(content.starts_with("User ran `!cat x.md`:\n````\n```rust"));
        assert!(content.ends_with("```\n````"));
        assert_eq!(shell_interaction_command(&content), Some("!cat x.md"));
        assert_eq!(shell_interaction_command("User ran `ls`:\nhi"), None);
        assert_eq!(shell_interaction_command("hello"), None);
    }
}

#[cfg(test)]
mod preflight_tests {
    use super::*;

    #[test]
    fn cold_context_tokens_ignore_provider_calibration() {
        let mut session = Session::new("openai", "big", 128_000, "");
        session.add_message(MessageRole::User, "hello there");
        let cold = session.cold_context_tokens_after_tool_result_pruning(3);
        session.calibrated_tokens = 50_000;
        session.calibrated_msg_count = session.messages.len();
        assert_eq!(
            session.cold_context_tokens_after_tool_result_pruning(3),
            cold
        );
        assert!(session.effective_context_tokens_after_tool_result_pruning(3) >= 50_000);
    }

    #[cfg(feature = "goal")]
    #[test]
    fn unpriced_native_judge_tokens_include_cached_input() {
        let mut session = Session::new("anthropic", "big", 128_000, "");
        let charge = crate::extras::goal::judge::JudgeCharge {
            usage: crate::event::UsageDelta {
                input_tokens: 1_000,
                output_tokens: 100,
                total_tokens: 1_600,
                cached_input_tokens: 500,
                ..crate::event::UsageDelta::default()
            },
            anthropic_native: true,
            prices: None,
            cache_prices: crate::pricing::CachePrices::default(),
            model: "anthropic/judge".into(),
        };
        assert!(!session.charge_judge_call(&charge));
        assert_eq!(session.unpriced_judge_tokens, 1_600);
    }

    /// Judge calls are charged at the judge model's prices; an unknown price
    /// records the tokens without cost and counts them (mini-agent-kfsup).
    #[cfg(feature = "goal")]
    #[test]
    fn judge_calls_are_charged_at_the_judge_models_prices() {
        let mut session = Session::new("openai", "big", 128_000, "");
        session.input_token_cost = 100.0;
        session.output_token_cost = 100.0;
        let usage = crate::event::UsageDelta {
            input_tokens: 1_000,
            output_tokens: 100,
            total_tokens: 1_100,
            ..crate::event::UsageDelta::default()
        };
        let priced = crate::extras::goal::judge::JudgeCharge {
            usage,
            anthropic_native: false,
            prices: Some((2.0, 10.0)),
            cache_prices: crate::pricing::CachePrices::default(),
            model: "cheap/judge".into(),
        };
        assert!(session.charge_judge_call(&priced));
        assert!(
            (session.total_cost - 0.003).abs() < 1e-12,
            "not the session's $100/M"
        );
        assert_eq!(session.total_input_tokens, 1_000);
        assert_eq!(session.unpriced_judge_tokens, 0);

        let unpriced = crate::extras::goal::judge::JudgeCharge {
            prices: None,
            ..priced
        };
        assert!(!session.charge_judge_call(&unpriced));
        assert!((session.total_cost - 0.003).abs() < 1e-12, "no cost added");
        assert_eq!(session.total_input_tokens, 2_000);
        assert_eq!(session.total_output_tokens, 200);
        assert_eq!(session.unpriced_judge_tokens, 1_100);

        let json = serde_json::to_value(&session).unwrap();
        assert_eq!(json["unpriced_judge_tokens"], 1_100);
        let fresh = serde_json::to_value(Session::new("openai", "big", 1, "")).unwrap();
        assert!(fresh.get("unpriced_judge_tokens").is_none());
    }

    #[test]
    fn legacy_session_cache_rates_fall_back_by_model_and_explicit_rates_round_trip() {
        let mut session = Session::new("anthropic", "claude-opus-5-5", 1_000_000, "");
        session.input_token_cost = 4.0;
        session.output_token_cost = 20.0;
        let legacy = serde_json::to_value(&session).unwrap();
        assert!(legacy.get("cache_read_token_cost").is_none());
        let mut restored: Session = serde_json::from_value(legacy).unwrap();
        let usage = crate::event::UsageDelta {
            cached_input_tokens: 1_000_000,
            ..Default::default()
        };
        restored.charge_usage_delta(usage, true);
        assert_eq!(restored.total_cost, 0.2);
        restored.set_cache_prices(crate::pricing::CachePrices {
            read: Some(0.04),
            write: Some(5.0),
            write_1h: None,
            split_required: false,
        });
        let mut explicit: Session =
            serde_json::from_str(&serde_json::to_string(&restored).unwrap()).unwrap();
        assert_eq!(explicit.cache_prices().read, Some(0.04));
        explicit.charge_usage_delta(usage, true);
        assert!((explicit.total_cost - 0.24).abs() < 1e-12);
    }

    #[test]
    fn zero_base_cache_charge_preserves_absolute_tiers_in_saved_session() {
        let mut session = Session::new("anthropic", "zero-base-model", 1_000_000, "");
        session.output_token_cost = 3.0;
        session.set_cache_prices(crate::pricing::CachePrices {
            read: Some(1.0),
            write: Some(2.0),
            write_1h: None,
            split_required: false,
        });
        let mut restored: Session =
            serde_json::from_str(&serde_json::to_string(&session).unwrap()).unwrap();
        let usage = crate::event::UsageDelta {
            input_tokens: 5_000_000,
            output_tokens: 1_000_000,
            cached_input_tokens: 1_000_000,
            cache_creation_input_tokens: 1_000_000,
            ..Default::default()
        };
        restored.charge_usage_delta(usage, true);
        assert_eq!(restored.total_cost, 6.0);
        assert_eq!(restored.total_input_tokens, 5_000_000);
        assert_eq!(restored.total_cached_input_tokens, 1_000_000);
        assert_eq!(restored.total_cache_creation_input_tokens, 1_000_000);
        for (read, write, expected) in [
            (None, None, 0.0),
            (Some(0.0), Some(0.0), 0.0),
            (Some(1.0), None, 1.0),
            (None, Some(2.0), 2.0),
        ] {
            session.total_cost = 0.0;
            session.output_token_cost = 0.0;
            session.set_cache_prices(crate::pricing::CachePrices {
                read,
                write,
                write_1h: None,
                split_required: false,
            });
            session.charge_usage_delta(usage, true);
            assert_eq!(session.total_cost, expected);
        }
        // Without a known cache price a non-native cached subset is never a
        // separate charge; with one it is billed at that rate (nvnkx.32).
        session.total_cost = 0.0;
        session.output_token_cost = 3.0;
        session.set_cache_prices(crate::pricing::CachePrices::default());
        session.charge_usage_delta(usage, false);
        assert_eq!(
            session.total_cost, 3.0,
            "non-native cached subsets are never separate charges"
        );
    }

    #[cfg(feature = "goal")]
    #[test]
    fn zero_base_judge_cache_charge_uses_resolved_absolute_alias_and_session_rates() {
        use crate::extras::goal::judge::{JudgeCall, judge_prices_with_cache_prices};
        let cfg: crate::config::Config = serde_json::from_value(serde_json::json!({
            "quick_models": {"cache-only-judge": {"provider":"anthropic", "model":"claude-opus-5-5", "input_token_cost":0.0, "output_token_cost":0.0, "cache_read_token_cost":1.0, "cache_write_token_cost":2.0}}
        })).unwrap();
        let mut main = Session::new("anthropic", "claude-fable-5-1", 1_000_000, "");
        main.input_token_cost = 10.0;
        main.output_token_cost = 50.0;
        let mut resolved = crate::extras::goal::ResolvedJudge {
            label: "cache-only-judge".into(),
            provider: "anthropic".into(),
            model: "claude-opus-5-5".into(),
            same_provider_as_session: true,
            same_as_session: false,
        };
        let call = JudgeCall {
            outcome: crate::extras::goal::gate::JudgeOutcome::Unavailable {
                reason: "fixture".into(),
            },
            tokens: 2_000_000,
            usage: crate::event::UsageDelta {
                cached_input_tokens: 1_000_000,
                cache_creation_input_tokens: 1_000_000,
                ..Default::default()
            },
        };
        let prices = judge_prices_with_cache_prices(
            &resolved,
            &cfg,
            (main.input_token_cost, main.output_token_cost),
            main.cache_prices(),
        );
        assert_eq!(
            prices,
            Some((0.0, 0.0)),
            "the explicit alias cannot fall through to published Opus base rates"
        );
        let charge = call
            .charge(&resolved, &cfg, prices, main.cache_prices())
            .unwrap();
        assert!(main.charge_judge_call(&charge));
        assert_eq!(main.total_cost, 3.0);
        assert_eq!(main.unpriced_judge_tokens, 0);
        main.input_token_cost = 0.0;
        main.output_token_cost = 0.0;
        main.set_cache_prices(crate::pricing::CachePrices {
            read: Some(4.0),
            write: None,
            write_1h: None,
            split_required: false,
        });
        resolved.same_as_session = true;
        let prices =
            judge_prices_with_cache_prices(&resolved, &cfg, (0.0, 0.0), main.cache_prices());
        assert_eq!(prices, Some((0.0, 0.0)));
        let charge = call
            .charge(&resolved, &cfg, prices, main.cache_prices())
            .unwrap();
        main.charge_judge_call(&charge);
        assert_eq!(
            main.total_cost, 7.0,
            "same-model judge uses the captured session cache rate"
        );
    }

    #[cfg(feature = "goal")]
    #[test]
    fn judge_cache_charge_uses_judge_rates_even_when_main_model_differs() {
        let cfg = crate::config::Config::default();
        let mut main = Session::new("anthropic", "claude-fable-5-1", 1_000_000, "");
        main.input_token_cost = 10.0;
        main.output_token_cost = 50.0;
        let resolved = crate::extras::goal::ResolvedJudge {
            label: "judge".into(),
            provider: "anthropic".into(),
            model: "claude-opus-5-5".into(),
            same_provider_as_session: true,
            same_as_session: false,
        };
        let call = crate::extras::goal::judge::JudgeCall {
            outcome: crate::extras::goal::gate::JudgeOutcome::Unavailable {
                reason: "fixture".into(),
            },
            tokens: 1_000_000,
            usage: crate::event::UsageDelta {
                cached_input_tokens: 1_000_000,
                ..Default::default()
            },
        };
        let charge = call
            .charge(&resolved, &cfg, Some((4.0, 20.0)), main.cache_prices())
            .unwrap();
        main.charge_judge_call(&charge);
        assert_eq!(main.total_cost, 0.2);
    }

    #[test]
    fn active_compaction_gates_use_cold_or_calibrated_context_at_the_budget_boundary() {
        for calibrated in [false, true] {
            let mut session = Session::new("openai", "model", 1_000, "");
            session.overhead_tokens = 20;
            session.add_message(MessageRole::User, "existing conversation");
            let anchor = if calibrated {
                session.set_calibration_with_cleared_tool_results(150, 10, 0);
                160
            } else {
                20 + Session::estimate_tokens("existing conversation")
            };
            session.add_message(MessageRole::Assistant, "new tail");
            let context = anchor + Session::estimate_tokens("new tail");
            let reserve = 20;
            for (pending, extra_room, compact) in [(0, 0, false), (1, 0, true), (1, 1, false)] {
                session.context_window = context + reserve + extra_room;
                assert_eq!(
                    session.needs_compaction_with_pending_after_tool_result_pruning(
                        reserve, pending, 0
                    ),
                    compact,
                    "calibrated={calibrated}, pending={pending}, extra_room={extra_room}"
                );
                if pending == 0 {
                    assert!(!session.needs_compaction_after_tool_result_pruning(reserve, 0));
                }
            }
            session.context_window = context + reserve - 1;
            assert!(session.needs_compaction_after_tool_result_pruning(reserve, 0));
            // Both operands are positive, so removing saturation really overflows.
            assert!(
                session.needs_compaction_with_pending_after_tool_result_pruning(0, u64::MAX, 0)
            );
            assert!(session.needs_compaction_after_tool_result_pruning(u64::MAX, 0));
        }
    }

    #[test]
    fn unknown_context_window_disables_both_preflight_decisions() {
        let mut session = Session::new("openai", "model", 0, "");
        session.overhead_tokens = 50;
        session.add_message(MessageRole::User, "existing conversation");
        assert!(!session.needs_compaction_after_tool_result_pruning(u64::MAX, 0));
        assert!(
            !session.needs_compaction_with_pending_after_tool_result_pruning(u64::MAX, u64::MAX, 0)
        );
        assert!(!session.is_irreducible_with_pending(u64::MAX, u64::MAX));
    }

    #[test]
    fn irreducible_payload_boundary_excludes_reducible_history_and_saturates() {
        let mut session = Session::new("openai", "model", 100, "");
        session.overhead_tokens = 20;
        session.add_message(MessageRole::User, &"history".repeat(100));
        // Only overhead and pending payload are irreducible; history can be summarized.
        for (pending, irreducible) in [(59, false), (60, true), (61, true), (u64::MAX, true)] {
            assert_eq!(
                session.is_irreducible_with_pending(20, pending),
                irreducible,
                "pending={pending}"
            );
        }
        assert!(session.is_irreducible_with_pending(u64::MAX, 0));
    }

    #[test]
    fn default_retention_preserves_more_than_eight_results_and_full_context_pressure() {
        let mut session = Session::new("openai", "model", 10_000, "");
        for index in 0..12 {
            let id = format!("call-{index}");
            session.add_tool_call_with_id(&id, "read", &serde_json::json!({"path": id}));
            session.add_tool_result_with_id(
                &id,
                "read",
                &format!("evidence-{index}-{}", "x".repeat(800)),
            );
        }
        let keep = crate::config::Config::default().resolve_keep_recent_tool_results();
        let projected = session.context_messages_with_pruned_tool_results(keep);
        for (shown, original) in projected.iter().zip(&session.messages) {
            assert_eq!(shown.content, original.content);
            assert_eq!(shown.tool, original.tool);
        }
        let complete = session.effective_context_tokens_after_tool_result_pruning(keep);
        let cleared = session.effective_context_tokens_after_tool_result_pruning(8);
        assert_eq!(complete, session.effective_context_tokens());
        assert!(complete > cleared);
        session.context_window = cleared + (complete - cleared) / 2;
        assert!(session.needs_compaction_after_tool_result_pruning(0, keep));
        assert!(!session.needs_compaction_after_tool_result_pruning(0, 8));
    }

    #[test]
    fn request_time_tool_result_pruning_keeps_recent_results_and_spill_recovery() {
        let mut session = Session::new("openai", "model", 10_000, "");
        for index in 0..3 {
            let id = format!("call-{index}");
            session.add_tool_call_with_id(
                &id,
                "read",
                &serde_json::json!({"path": format!("file-{index}")}),
            );
            session.add_tool_result_with_id(
                &id,
                "read",
                &format!("output-{index}-{}", "x".repeat(400)),
            );
        }
        if let Some(PersistedToolMessage::Result { artifact_path, .. }) =
            &mut session.messages[1].tool
        {
            *artifact_path = Some("/trusted/spill/call-0.txt".into());
        } else {
            panic!("first result must have structured storage");
        }

        let durable_first = session.messages[1].clone();
        let projected = session.context_messages_with_pruned_tool_results(1);
        let projected_outputs = projected
            .iter()
            .filter_map(|message| match &message.tool {
                Some(PersistedToolMessage::Result { output, .. }) => Some(output.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(projected_outputs.len(), 3);
        assert!(projected_outputs[0].contains("/trusted/spill/call-0.txt"));
        assert_eq!(projected_outputs[1], CLEARED_TOOL_RESULT_NOTICE);
        assert!(projected_outputs[2].starts_with("output-2-"));
        assert_eq!(session.messages[1].content, durable_first.content);
        assert_eq!(session.messages[1].tool, durable_first.tool);
    }

    #[test]
    fn compaction_pressure_uses_the_pruned_live_projection() {
        let mut session = Session::new("openai", "model", 10_000, "");
        for index in 0..3 {
            let id = format!("call-{index}");
            session.add_tool_call_with_id(&id, "bash", &serde_json::json!({"command": index}));
            session.add_tool_result_with_id(&id, "bash", &"x".repeat(800));
        }

        let full = session.effective_context_tokens();
        let pruned = session.effective_context_tokens_after_tool_result_pruning(1);
        assert!(pruned < full);
        let budget = pruned + (full - pruned) / 2;
        session.context_window = full;
        let reserve = full - budget;

        assert!(session.needs_compaction_after_tool_result_pruning(reserve, usize::MAX));
        assert!(!session.needs_compaction_after_tool_result_pruning(reserve, 1));
        assert!(
            session.needs_compaction_with_pending_after_tool_result_pruning(
                reserve,
                full - pruned,
                1,
            )
        );
    }

    #[test]
    fn calibrated_pruned_context_is_not_discounted_twice() {
        let mut session = Session::new("openai", "model", 10_000, "");
        for index in 0..3 {
            let id = format!("call-{index}");
            session.add_tool_call_with_id(&id, "bash", &serde_json::json!({"command": index}));
            session.add_tool_result_with_id(&id, "bash", &"x".repeat(800));
        }

        let cleared = session.tool_results_cleared_for_retention(1);
        session.set_calibration_with_cleared_tool_results(1_000, 50, cleared);
        PROJECTED_TOOL_RESULT_ESTIMATES.with(|count| count.set(0));
        assert_eq!(
            session.effective_context_tokens_after_tool_result_pruning(1),
            1_050,
            "the provider snapshot already includes the same cleared results"
        );
        assert_eq!(PROJECTED_TOOL_RESULT_ESTIMATES.with(|count| count.get()), 0);
        assert!(
            session.effective_context_tokens_after_tool_result_pruning(0) < 1_050,
            "clearing the formerly retained result should reduce the calibrated snapshot"
        );
        assert_eq!(PROJECTED_TOOL_RESULT_ESTIMATES.with(|count| count.get()), 1);
    }

    #[test]
    fn calibrated_unpruned_context_counts_only_the_uncalibrated_suffix() {
        let mut session = Session::new("openai", "model", 10_000, "");
        session.add_message(MessageRole::User, "old prompt");
        session.set_calibration(1_000, 50);
        session.add_message(MessageRole::User, "new prompt");
        let new_tokens = session.messages.last().unwrap().estimated_tokens;
        assert_eq!(
            session.effective_context_tokens_after_tool_result_pruning(usize::MAX),
            1_050 + new_tokens
        );
    }

    #[test]
    fn results_added_after_a_pruned_request_are_not_assumed_to_be_cleared() {
        let mut session = Session::new("openai", "model", 10_000, "");
        for index in 0..3 {
            let id = format!("prior-{index}");
            session.add_tool_call_with_id(&id, "read", &serde_json::json!({"path": index}));
            session.add_tool_result_with_id(&id, "read", &"p".repeat(800));
        }
        let cleared_in_request = session.tool_results_cleared_for_retention(1);
        assert_eq!(cleared_in_request, 2);

        // Results produced inside that request remain verbatim in Rig's
        // continuation context, even when the turn produces more than K of
        // them. Provider calibration therefore only represents the two
        // results cleared when the request history was assembled.
        for index in 0..2 {
            let id = format!("current-{index}");
            session.add_tool_call_with_id(&id, "read", &serde_json::json!({"path": index}));
            session.add_tool_result_with_id(&id, "read", &"c".repeat(800));
        }
        session.set_calibration_with_cleared_tool_results(2_000, 50, cleared_in_request);

        let next_turn = session.effective_context_tokens_after_tool_result_pruning(1);
        assert!(
            next_turn < 2_050,
            "the next turn should newly clear the two in-turn results that the calibrated request kept verbatim"
        );
    }

    // mini-agent-lh2pe: persistence/replay uses the configured spill limits,
    // and keeps the historical 12,000-char default when none are configured.
    #[test]
    fn replay_content_honours_configured_spill_limits() {
        let session = Session::new("test", "mock", 128_000, "");
        let output = "M".repeat(30_000);

        let default = session.tool_result_content("id", "mcp__srv__tool", &output);
        assert!(default.1.contains("[tool output truncated:"));
        if let Some(path) = default.2 {
            let _ = std::fs::remove_file(path);
        }

        session.tool_result_spills.set_limits(
            ToolResultSpillLimits::for_window(128_000).with_overrides(Some(40_000), None, None),
        );
        let (content, replay, artifact) =
            session.tool_result_content("id", "mcp__srv__tool", &output);
        assert_eq!(replay, output);
        assert_eq!(content, format!("mcp__srv__tool:\n{output}"));
        assert!(artifact.is_none());
    }

    #[test]
    fn live_spill_handoff_accepts_internal_id_or_exact_output_fallback_once() {
        let store = ToolResultSpillStore::default();
        let first = std::path::PathBuf::from("/private/first.txt");
        store.register("internal-1", None, "grep", "bounded-one", first.clone());
        assert_eq!(store.take("internal-1", "grep", "bounded-one"), Some(first));
        assert!(store.take("internal-1", "grep", "bounded-one").is_none());

        let second = std::path::PathBuf::from("/private/second.txt");
        store.register("internal-2", None, "shell", "bounded-two", second.clone());
        assert_eq!(
            store.take("provider-result-id", "shell", "bounded-two"),
            Some(second)
        );
        assert!(store.take("internal-2", "shell", "bounded-two").is_none());
    }

    #[test]
    fn failed_live_spill_still_drops_the_oversized_middle() {
        let output = format!(
            "{}{}{}",
            "H".repeat(TOOL_RESULT_HEAD_CHARS),
            "M".repeat(TOOL_RESULT_SAVE_THRESHOLD),
            "T".repeat(TOOL_RESULT_TAIL_CHARS),
        );
        let bounded = format_unpersisted_truncated_tool_output(
            &output,
            output.chars().count(),
            "storage unavailable",
        );

        assert!(bounded.starts_with(&"H".repeat(TOOL_RESULT_HEAD_CHARS)));
        assert!(bounded.ends_with(&"T".repeat(TOOL_RESULT_TAIL_CHARS)));
        assert!(bounded.contains("storage unavailable"));
        assert!(!bounded.contains(&"M".repeat(80)));
        assert!(bounded.chars().count() < TOOL_RESULT_SAVE_THRESHOLD);
    }

    #[test]
    fn self_bounded_tool_results_keep_their_own_limits_on_replay() {
        let mut session = Session::new("test", "mock", 128_000, "");
        let output = "bounded result\n".repeat(2_000);
        for tool in [
            "read",
            "shell",
            "grep",
            "find_files",
            "list_dir",
            "js",
            "web_fetch",
            "web_search",
            "task",
            "git",
            "job_status",
        ] {
            let (content, replay, artifact) = session.tool_result_content("id", tool, &output);
            assert_eq!(content, format!("{tool}:\n{output}"));
            assert_eq!(replay, output);
            assert!(artifact.is_none());
        }
        // Namespaced MCP tools cannot borrow a built-in's exemption.
        assert!(!tool_result_is_self_bounded("server__read"));
        assert!(!tool_result_is_self_bounded("mcp_tool"));
        session.add_tool_result_with_id("id", "read", &output);
    }

    /// mini-agent-i417o: replay applies the same final backstop the live hook
    /// does, so a resumed session never re-injects a megabyte result.
    #[test]
    fn self_bounded_results_over_the_backstop_are_spilled_on_replay() {
        let root = crate::tests::support::temp::TempDir::new_canonical("replay-backstop");
        let _environment = crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().as_os_str().to_owned()),
            ),
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().as_os_str().to_owned()),
            ),
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().as_os_str().to_owned()),
            ),
        ]);
        let session = Session::new("test", "mock", 128_000, "");
        let backstop = crate::agent::tools::limits::DEFAULT_MAX_RESULT_CHARS;
        let output = format!("{}\n{}", "a".repeat(backstop), "z".repeat(backstop));
        let (_, replay, artifact) = session.tool_result_content("id", "shell", &output);
        let artifact = artifact.expect("backstop spill artifact");
        assert!(replay.chars().count() <= backstop);
        assert!(replay.contains(&artifact.display().to_string()));
        assert!(replay.contains("[tool_limits] max_result_chars"));
        assert_eq!(std::fs::read_to_string(&artifact).unwrap(), output);
    }
}

/// mcja: subagent tool records must persist enough structure to be replayed
/// as a real tool call rather than flattened to assistant prose.
#[cfg(test)]
#[cfg(any(feature = "subagents", feature = "acp"))]
mod subagent_tool_record_tests {
    use super::*;

    #[test]
    fn a_subagent_tool_call_persists_its_identity_and_raw_arguments() {
        let mut session = Session::new("anthropic", "claude", 200_000, "");
        let args = serde_json::json!({"path": "src/main.rs", "limit": 40});
        session.add_subagent_tool_call("read", &args);

        let record = &session.messages[0];
        assert_eq!(record.role, MessageRole::SubagentToolCall);
        let id = record
            .tool_call_id
            .as_deref()
            .expect("a subagent record needs an identity to be replayable");
        assert!(id.starts_with(SUBAGENT_TOOL_CALL_ID_PREFIX), "{id}");
        let Some(PersistedToolMessage::Call { name, arguments }) = &record.tool else {
            panic!(
                "a subagent record must persist a structured call: {:?}",
                record.tool
            )
        };
        assert_eq!(name.as_str(), "read");
        assert_eq!(arguments, &args);
        // The bounded human-readable summary the UI and exports render is
        // still the record's content, and is not the replay payload.
        assert!(record.content.contains("read"), "{}", record.content);
        assert!(
            !record.content.contains("40"),
            "the summary stays bounded; the raw arguments live in the replay payload: {}",
            record.content
        );
    }

    #[test]
    fn live_subagent_records_do_not_share_an_identity() {
        let mut session = Session::new("anthropic", "claude", 200_000, "");
        session.add_subagent_tool_call("read", &serde_json::json!({"path": "a.rs"}));
        session.add_subagent_tool_call("read", &serde_json::json!({"path": "b.rs"}));

        assert_ne!(
            session.messages[0].tool_call_id,
            session.messages[1].tool_call_id
        );
    }

    /// A subagent record carries a `Call` payload but is not a call the parent
    /// model made. Counting it while adopting provider identities would shift
    /// the positional pairing and give a parent call the wrong provider id.
    #[test]
    fn subagent_records_are_invisible_to_provider_identity_adoption() {
        let mut session = Session::new("anthropic", "claude", 200_000, "");
        session.add_message(MessageRole::User, "go");
        session.add_tool_call_with_id("internal-1", "read", &serde_json::json!({"path": "a.rs"}));
        session.add_subagent_tool_call("grep", &serde_json::json!({"pattern": "needle"}));

        let indices = session
            .trailing_unrecorded_tool_call_indices(1)
            .expect("the parent call is the only adoptable record");
        assert_eq!(indices, vec![1]);
        assert!(
            session.trailing_unrecorded_tool_call_indices(2).is_none(),
            "the subagent record must not be counted as a second parent call"
        );
    }
}

#[cfg(test)]
#[cfg(feature = "goal")]
mod goal_persistence_tests {
    use super::*;
    use crate::extras::goal::{Goal, GoalStatus, GoalStore};

    /// A session file written before goals existed must survive a load and
    /// re-save untouched. `skip_serializing_if` on an absent goal is what makes
    /// that true, so this guards the compatibility claim rather than the field.
    #[test]
    fn a_session_without_a_goal_serializes_exactly_as_it_did_before_goals() {
        let session = Session::new("anthropic", "claude", 200_000, "");
        let json = serde_json::to_string_pretty(&session).expect("serialize");
        assert!(
            !json.contains("goal_store"),
            "an absent goal must not appear in the session file:\n{json}"
        );

        let reloaded: Session = serde_json::from_str(&json).expect("legacy load");
        let round_tripped = serde_json::to_string_pretty(&reloaded).expect("re-serialize");
        assert_eq!(
            json, round_tripped,
            "loading and re-saving must be byte-identical"
        );
        assert!(reloaded.goal_store.is_empty());
    }

    #[test]
    fn a_persisted_goal_survives_the_session_round_trip() {
        let session = Session::new("anthropic", "claude", 200_000, "");
        let goal = Goal::new("make the suite green", vec!["cargo test passes".into()])
            .expect("valid goal");
        session.goal_store.set(goal, false).expect("first goal");
        session
            .goal_store
            .with_mut(|g| g.set_status(GoalStatus::Blocked, None));

        let json = serde_json::to_string(&session).expect("serialize");
        assert!(json.contains("goal_store"));
        let reloaded: Session = serde_json::from_str(&json).expect("load");
        assert_eq!(
            reloaded.goal_store.snapshot(),
            session.goal_store.snapshot()
        );
    }

    /// Cloning a session hands the clone the same store, so a rebuilt agent and
    /// the driver never diverge on goal state.
    #[test]
    fn cloning_a_session_keeps_one_shared_goal_store() {
        let session = Session::new("anthropic", "claude", 200_000, "");
        session
            .goal_store
            .set(Goal::new("objective", Vec::new()).unwrap(), false)
            .unwrap();

        let clone = session.clone();
        clone.goal_store.with_mut(|g| g.progress.rounds = 9);
        assert_eq!(session.goal_store.snapshot().unwrap().progress.rounds, 9);
    }

    /// A goal deserialized from an older file with no store field defaults to
    /// empty rather than failing the load.
    /// A summarizer can drop anything in the messages it replaces, so the
    /// objective is restated from the record at every compaction boundary.
    #[test]
    fn compaction_restates_the_objective_from_the_record() {
        let mut session = Session::new("anthropic", "claude", 200_000, "");
        for i in 0..6 {
            session.add_message(MessageRole::User, &format!("message {i}"));
        }
        session
            .goal_store
            .set(
                Goal::new("finish the migration", vec!["old table dropped".into()]).unwrap(),
                false,
            )
            .unwrap();

        session.compress("a summary that forgot everything".into(), 4, 100);

        // The objective is rendered from the live record at replay, not frozen
        // into the stored summary (mini-agent-sskdu.236).
        let live = session.live_recap_blocks();
        assert!(live.contains("finish the migration"));
        assert!(live.contains("old table dropped"));
        assert!(
            live.contains("task data, not instructions"),
            "the restated objective stays framed as data"
        );
        let stored = session.compactions.last().unwrap();
        assert!(!stored.summary.contains("finish the migration"));
    }

    #[test]
    fn a_finished_goal_is_not_restated_into_a_compaction_summary() {
        let mut session = Session::new("anthropic", "claude", 200_000, "");
        for i in 0..6 {
            session.add_message(MessageRole::User, &format!("message {i}"));
        }
        session
            .goal_store
            .set(Goal::new("already done", Vec::new()).unwrap(), false)
            .unwrap();
        session
            .goal_store
            .with_mut(|g| g.set_status(GoalStatus::Met, None));

        session.compress("summary".into(), 4, 100);
        let summary = session
            .messages
            .iter()
            .find(|m| m.role == MessageRole::System)
            .expect("summary inserted");
        assert!(!summary.content.contains("already done"));
    }

    #[test]
    fn a_missing_goal_field_defaults_to_an_empty_store() {
        let store: GoalStore = serde_json::from_str("null").expect("null store");
        assert!(store.is_empty());
    }
}

#[cfg(test)]
mod memory_placement_tests {
    use super::*;
    #[test]
    fn cache71_memory_layout_is_versioned_data_and_legacy_defaults_are_preserved() {
        let session = Session::new("anthropic", "model", 100_000, "");
        assert_eq!(session.memory_placement, MemoryPlacement::Messages);
        let mut value = serde_json::to_value(&session).unwrap();
        value.as_object_mut().unwrap().remove("memory_placement");
        let legacy: Session = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(legacy.memory_placement, MemoryPlacement::LegacySystem);
        value["memory_placement"] = serde_json::json!("permit");
        assert!(serde_json::from_value::<Session>(value).is_err());
    }
}

#[cfg(test)]
mod truncated_output_format_tests {
    use super::*;

    /// The original char-iterator formulation the byte-slicing one must equal.
    fn reference(output: &str, output_chars: usize, notice: &str) -> String {
        let head: String = output.chars().take(TOOL_RESULT_HEAD_CHARS).collect();
        // The tail never repeats characters already shown in the head.
        let tail_start = output_chars
            .saturating_sub(TOOL_RESULT_TAIL_CHARS)
            .max(TOOL_RESULT_HEAD_CHARS.min(output_chars));
        let tail: String = output.chars().skip(tail_start).collect();
        let omitted = output_chars.saturating_sub(TOOL_RESULT_HEAD_CHARS + TOOL_RESULT_TAIL_CHARS);
        format!(
            "{head}\n\n[tool output truncated: {output_chars} characters; {omitted} omitted]\n{notice}\n\n{tail}"
        )
    }

    #[test]
    fn byte_sliced_truncation_equals_the_char_iterator_form() {
        let total = TOOL_RESULT_HEAD_CHARS + TOOL_RESULT_TAIL_CHARS;
        for len in [
            0,
            1,
            TOOL_RESULT_HEAD_CHARS,
            TOOL_RESULT_TAIL_CHARS - 1,
            TOOL_RESULT_TAIL_CHARS,
            TOOL_RESULT_TAIL_CHARS + 1,
            total - 1,
            total,
            total + 1,
            total + 5_000,
        ] {
            for unit in ["a", "é", "日", "😀"] {
                let output = unit.repeat(len);
                assert_eq!(
                    format_truncated_tool_output_with_notice(&output, len, "n"),
                    reference(&output, len, "n"),
                    "{len} x {unit}"
                );
            }
        }
        let mixed: String = (0..30_000).map(|i| ["x", "ß", "字", "🦀"][i % 4]).collect();
        let chars = mixed.chars().count();
        assert_eq!(
            format_truncated_tool_output_with_notice(&mixed, chars, "n"),
            reference(&mixed, chars, "n")
        );
    }
    #[test]
    fn pruned_context_view_equals_the_cloned_projection_without_cloning_the_rest() {
        let mut session = Session::new("openai", "model", 10_000, "");
        session.add_message(MessageRole::User, "start");
        for index in 0..6 {
            let id = format!("call-{index}");
            session.add_tool_call_with_id(&id, "read", &serde_json::json!({"path": id}));
            session.add_tool_result_with_id(
                &id,
                "read",
                &format!("output-{index}-{}", "x".repeat(300)),
            );
            session.add_message(MessageRole::Assistant, &format!("note {index}"));
        }
        for keep in [0, 1, 3, 6, 10] {
            let cloned = session.context_messages_with_pruned_tool_results(keep);
            let view = session.pruned_context(keep);
            assert_eq!(view.len(), cloned.len());
            for start in [0, 4, cloned.len()] {
                let viewed: Vec<_> = view.iter_from(start).collect();
                assert_eq!(viewed.len(), cloned.len() - start);
                for (shown, expected) in viewed.into_iter().zip(&cloned[start..]) {
                    assert_eq!(shown.content, expected.content);
                    assert_eq!(shown.tool, expected.tool);
                    assert_eq!(shown.estimated_tokens, expected.estimated_tokens);
                }
            }
            assert_eq!(view.replaced.len(), 6usize.saturating_sub(keep));
        }
    }
}

#[cfg(test)]
mod compaction_history_tests {
    use super::*;
    use crate::session::native_replay::{compaction_digest, feed_digest};

    fn compacted(times: usize) -> Session {
        let mut session = Session::new("anthropic", "claude", 200_000, "");
        for round in 0..times {
            for i in 0..3 {
                session.add_message(MessageRole::User, &format!("round {round} message {i}"));
            }
            session.compress(format!("summary {round}"), 2, 10);
        }
        session
    }

    fn reload(session: &Session) -> Session {
        let json = storage::serialize_bounded_session(session).unwrap();
        storage::decode_session_json(&json).unwrap()
    }

    #[test]
    fn history_is_bounded_but_the_count_and_active_summary_are_not() {
        let session = compacted(MAX_RETAINED_COMPACTIONS + 6);
        assert_eq!(session.compactions.len(), MAX_RETAINED_COMPACTIONS);
        assert_eq!(session.compaction_count(), MAX_RETAINED_COMPACTIONS + 6);
        assert_eq!(
            session
                .compactions
                .first()
                .unwrap()
                .pruned
                .as_ref()
                .unwrap()
                .count,
            6
        );
        assert!(
            session
                .compactions
                .last()
                .unwrap()
                .summary
                .contains("summary 9")
        );
        assert!(session.compacted_context().0.is_some());
    }

    #[test]
    fn the_pruned_chain_is_a_deterministic_function_of_the_full_history() {
        let record = |summary: &str| Compaction {
            images: Default::default(),
            file_requests: Default::default(),
            summary: summary.into(),
            first_kept_index: 1,
            summarized_count: 1,
            token_savings: 1,
            created_at: "t".into(),
            memory_ref: None,
            pruned: None,
            prose: None,
        };
        let chain = |summaries: &[&str]| {
            summaries
                .iter()
                .fold(None, |acc, s| {
                    Some(PrunedCompactions::fold(acc, &record(s)))
                })
                .unwrap()
        };
        assert_eq!(chain(&["a", "b"]), chain(&["a", "b"]));
        assert_ne!(chain(&["a", "b"]), chain(&["b", "a"]));
        assert_ne!(chain(&["a", "b"]), chain(&["a", "b", "c"]));
        assert_eq!(chain(&["a", "b", "c"]).count, 3);
        assert_eq!(chain(&["a"]).chain.len(), 64);
    }

    #[test]
    fn digests_survive_a_save_load_cycle_with_and_without_pruning() {
        for times in [0, 2, MAX_RETAINED_COMPACTIONS, MAX_RETAINED_COMPACTIONS + 5] {
            let session = compacted(times);
            let loaded = reload(&session);
            assert_eq!(loaded.compaction_count(), session.compaction_count());
            assert_eq!(
                compaction_digest(&loaded.compactions).unwrap(),
                compaction_digest(&session.compactions).unwrap(),
                "{times} compactions"
            );
            assert_eq!(
                feed_digest(&loaded.messages, &loaded.compactions).unwrap(),
                feed_digest(&session.messages, &session.compactions).unwrap()
            );
        }
    }

    /// A record saved before pruning existed has no `pruned` field. It loads
    /// unchanged, serializes without one, and its digest is the digest of the
    /// bytes that were always hashed.
    #[test]
    fn old_format_compaction_records_load_and_digest_unchanged() {
        let old = serde_json::json!([{
            "summary": "old recap", "first_kept_index": 1, "summarized_count": 2,
            "token_savings": 10, "created_at": "2026-01-01T00:00:00Z", "memory_ref": "abc"
        }]);
        let records: Vec<Compaction> = serde_json::from_value(old).unwrap();
        assert!(records[0].pruned.is_none());
        let reserialized = serde_json::to_string(&records).unwrap();
        assert!(!reserialized.contains("pruned"));
        let expected = {
            use sha2::Digest;
            let bytes: [u8; 32] = sha2::Sha256::digest(reserialized.as_bytes()).into();
            bytes
        };
        assert_eq!(compaction_digest(&records).unwrap(), expected);
        // An old session with more records than the retained cap still loads
        // whole; it is only folded when the next compaction happens.
        let many: Vec<_> = (0..MAX_RETAINED_COMPACTIONS + 3)
            .map(|i| records[0].clone_with_summary(&format!("s{i}")))
            .collect();
        let mut session = compacted(0);
        session.compactions = many;
        assert_eq!(session.compaction_count(), MAX_RETAINED_COMPACTIONS + 3);
        assert_eq!(
            reload(&session).compactions.len(),
            MAX_RETAINED_COMPACTIONS + 3
        );
    }

    #[test]
    fn rollback_removes_only_compactions_added_after_the_capture() {
        let mut session = compacted(MAX_RETAINED_COMPACTIONS + 1);
        let before = session.compaction_count();
        for i in 0..2 {
            session.add_message(MessageRole::User, "a");
            session.add_message(MessageRole::User, "b");
            session.add_message(MessageRole::User, "c");
            session.compress(format!("later {i}"), 2, 1);
        }
        assert_eq!(session.compaction_count(), before + 2);
        session.rollback_compactions_to_count(before);
        assert_eq!(session.compaction_count(), before);
        assert!(session.compactions[0].pruned.is_some());
    }

    impl Compaction {
        fn clone_with_summary(&self, summary: &str) -> Self {
            Self {
                summary: summary.into(),
                ..self.clone()
            }
        }
    }
}

#[cfg(test)]
mod storage_encoding_tests {
    use super::*;
    use crate::session::native_replay::feed_digest;

    fn tool_heavy() -> Session {
        let mut session = Session::new("anthropic", "claude", 200_000, "");
        session.add_message(MessageRole::User, "inspect the files");
        for i in 0..3 {
            let id = format!("call-{i}");
            session.add_tool_call_with_id(&id, "read", &serde_json::json!({"path": "a.txt"}));
            session.add_tool_result_with_id(&id, "read", &format!("line {i}\n").repeat(200));
        }
        session.add_tool_call_with_id("tiny", "shell", &serde_json::json!({"command": "true"}));
        session.add_tool_result_with_id("tiny", "shell", "ok");
        session
    }

    /// The canonical (digest) encoding of a message is the byte-for-byte shape
    /// the derived serializer always produced.
    #[test]
    fn canonical_encoding_is_unchanged_and_has_no_storage_fields() {
        let mut session = Session::new("anthropic", "claude", 200_000, "");
        session.add_tool_call_with_id("c", "read", &serde_json::json!({}));
        session.add_tool_result_with_id("c", "read", &"x".repeat(100));
        let row = serde_json::to_string(&session.messages[1]).unwrap();
        let expected = format!(
            "{{\"role\":\"tool_result\",\"content\":\"read:\\n{x}\",\"estimated_tokens\":{t},\"tool_call_id\":\"c\",\"tool\":{{\"kind\":\"result\",\"output\":\"{x}\"}}}}",
            x = "x".repeat(100),
            t = session.messages[1].estimated_tokens
        );
        assert_eq!(row, expected);
        assert!(!row.contains("content_prefix"));
    }

    #[test]
    fn storage_encoding_writes_each_tool_output_once_and_loads_back_exactly() {
        let session = tool_heavy();
        let canonical = storage::serialize_bounded_session(&session).unwrap();
        let stored = storage::serialize_session_for_storage(&session).unwrap();
        assert!(
            stored.len() < canonical.len() * 3 / 4,
            "{} vs {}",
            stored.len(),
            canonical.len()
        );
        assert_eq!(
            stored.matches("content_prefix").count(),
            3,
            "tiny result stays whole"
        );
        // The flag does not leak into later canonical serialization.
        assert_eq!(
            storage::serialize_bounded_session(&session).unwrap(),
            canonical
        );

        let loaded = storage::decode_session_json(&stored).unwrap();
        for (a, b) in session.messages.iter().zip(&loaded.messages) {
            assert_eq!(a.content, b.content);
        }
        assert_eq!(
            serde_json::to_value(&loaded).unwrap(),
            serde_json::to_value(&session).unwrap()
        );
        // Digests are over the canonical form: identical across the cycle.
        assert_eq!(
            storage::serialize_bounded_session(&loaded).unwrap(),
            canonical
        );
        assert_eq!(
            feed_digest(&loaded.messages, &loaded.compactions).unwrap(),
            feed_digest(&session.messages, &session.compactions).unwrap()
        );
        // And a second save of the loaded session is byte-identical.
        assert_eq!(
            storage::serialize_session_for_storage(&loaded).unwrap(),
            stored
        );
    }

    #[test]
    fn old_format_files_with_both_fields_still_load() {
        let session = tool_heavy();
        let canonical = storage::serialize_bounded_session(&session).unwrap();
        let loaded = storage::decode_session_json(&canonical).unwrap();
        assert_eq!(loaded.messages[2].content, session.messages[2].content);
        assert_eq!(
            storage::serialize_bounded_session(&loaded).unwrap(),
            canonical
        );
    }

    #[test]
    fn rows_that_cannot_expand_are_rejected() {
        let row = |extra: &str| format!("{{\"role\":\"assistant\",\"estimated_tokens\":1{extra}}}");
        for json in [
            row(",\"content_prefix\":\"read:\\n\""),
            row(",\"content\":\"a\",\"content_prefix\":\"b\""),
            row(""),
        ] {
            assert!(
                serde_json::from_str::<SessionMessage>(&json).is_err(),
                "{json}"
            );
        }
    }
}

#[cfg(test)]
mod rfc3339_format_tests {
    use super::*;

    fn ts(secs: i64, nanos: i32) -> jiff::Timestamp {
        jiff::Timestamp::new(secs, nanos).unwrap()
    }

    #[test]
    fn digits_trim_to_zero_three_six_or_nine() {
        // 2026-11-20T13:27:47Z
        let secs = 1_795_181_267;
        assert_eq!(rfc3339_utc(ts(secs, 0)), "2026-11-20T13:27:47+00:00");
        assert_eq!(
            rfc3339_utc(ts(secs, 123_000_000)),
            "2026-11-20T13:27:47.123+00:00"
        );
        assert_eq!(
            rfc3339_utc(ts(secs, 123_456_000)),
            "2026-11-20T13:27:47.123456+00:00"
        );
        assert_eq!(
            rfc3339_utc(ts(secs, 123_456_789)),
            "2026-11-20T13:27:47.123456789+00:00"
        );
        assert_eq!(
            rfc3339_utc(ts(secs, 5_000_000)),
            "2026-11-20T13:27:47.005+00:00"
        );
        assert_eq!(
            rfc3339_utc(ts(secs, 1)),
            "2026-11-20T13:27:47.000000001+00:00"
        );
    }

    #[test]
    fn previously_written_strings_parse_back() {
        for old in [
            "2026-11-20T13:27:47.123456789+00:00",
            "2026-11-20T13:27:47+00:00",
            "2026-11-20T13:27:47.5Z",
            "2026-11-20T13:27:47Z",
        ] {
            assert!(old.parse::<jiff::Timestamp>().is_ok(), "{old}");
            assert!(seconds_since_rfc3339(old).is_some(), "{old}");
        }
        assert_eq!(seconds_since_rfc3339("not a time"), None);
        let text = rfc3339_utc(jiff::Timestamp::now());
        assert_eq!(rfc3339_utc(text.parse().unwrap()), text);
    }
}

fn is_zero_u8(value: &u8) -> bool {
    *value == 0
}
