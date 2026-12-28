use std::collections::HashMap;

use compact_str::CompactString;
use serde::{Deserialize, Serialize};

/// Explicit opt-in for personas that can mutate the parent's workspace.
#[cfg(feature = "subagents")]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SubagentPolicy {
    pub allow_write: bool,
    /// Image evidence records one child may attach inline to its `task`
    /// result (`[attach: E5]`) for a vision-capable parent. Default 0 (off);
    /// clamped to 3 per child, and a call inlines at most 5 images in total.
    /// Omitted when 0, so saving a config never adds the key.
    #[serde(skip_serializing_if = "is_zero_u8")]
    pub task_inline_images: u8,
    /// Opt-in: the first child failure cancels its in-flight siblings and
    /// stops queued launches. Default false: a failed child is only that
    /// child's outcome and its siblings run to completion.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub task_fail_fast: bool,
    /// Whole-call deadline of `run_in_background` task calls, in seconds
    /// (default 3600, at most 86400). Foreground calls keep `task_timeout_secs`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_background_timeout_secs: Option<u64>,
    /// Experimental, off by default (mini-agent-wevbz): lets a `task` call
    /// pass `inherit_context: true`, which appends a bounded, quoted, text-only
    /// transcript of the parent conversation to one read-only child's brief.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub experimental_inherit_context: bool,
    /// Trial (mini-agent-i8emv): milliseconds the second and later children of
    /// one call wait after the first starts, so they can read the first
    /// child's prompt cache (default 0 = off, at most 5000). A start-time
    /// offset, not a per-child delay: later waves are unaffected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_stagger_ms: Option<u64>,
    /// Highest per-call or persona `max_turns` accepted (default 100).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_max_turns_ceiling: Option<usize>,
    /// Highest per-call or persona `timeout_secs` accepted (default 3600,
    /// at most 86400).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_timeout_ceiling_secs: Option<u64>,
    /// Opt-in: a read-mode persona that names `shell` gets a read-only shell
    /// (sandboxed, writes only to a private scratch directory). Default false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub allow_read_only_shell: bool,
    /// Opt-in: a persona with `memory: user|project|local` gets a private
    /// notes directory (injected at child start, writable only through the
    /// `agent_memory` tool). Default false; a project config needs trust.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub agent_memory: bool,
    /// Opt-in: a persona's `hooks:` frontmatter runs around that persona's
    /// child tool calls (PreToolUse, PostToolUseFailure). Hook commands run
    /// like user hooks. Default false; a project config needs trust.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub agent_hooks: bool,
    /// Opt-in: a persona that names `web_fetch`/`web_search` gets the
    /// parent's eligible web tools under its permissions. Default false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub allow_web: bool,
    /// Bytes of a replaced report's raw text kept for `/tasks result`
    /// (default 6144, at most 16384).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_unverified_bytes: Option<usize>,
    /// Evidence records kept per child (default 64, at most 1024).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_max_records: Option<usize>,
    /// Text bytes kept per evidence record (default 262144, at most 4 MiB).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_max_record_bytes: Option<usize>,
    /// Evidence content bytes kept per child (default 16 MiB, at most 256 MiB).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_max_child_bytes: Option<usize>,
    /// Child evidence stores kept per session (default 64, at most 1024).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_max_children: Option<usize>,
    /// Child conversations kept for `task {"resume": id}` (default 16, at
    /// most 256). The oldest is dropped first and the drop is reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_resume_max_children: Option<usize>,
    /// Serialized size above which a child is not resumable (default 8 MiB,
    /// at most 256 MiB). A larger child gets a host note instead of an id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_resume_max_bytes: Option<usize>,
    /// Seconds a headless run (`-p`, stream-json) waits at exit for background
    /// `task` jobs that are still running before cancelling them (default
    /// 300, at most 3600; `0` cancels immediately, the previous behaviour).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headless_exit_wait_secs: Option<u64>,
}

#[cfg(feature = "subagents")]
fn is_zero_u8(value: &u8) -> bool {
    *value == 0
}

/// Proxy-unit strategy for task budgets; independent of monetary accounting.
#[cfg(feature = "subagents")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskCostWeighting {
    #[default]
    Auto,
    Fixed,
}

/// How an `@agent:<name>` mention turn steers the model toward the `task` tool.
/// `Hint` (default) only attaches the non-persisted routing directive; `Force`
/// additionally sets `tool_choice` to the `task` tool on the first model
/// request of that turn, where the provider and request support it.
#[cfg(feature = "subagents")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMentionToolChoice {
    #[default]
    Hint,
    Force,
}

/// Explicit token weights used by fixed mode and as automatic-mode fallbacks.
#[cfg(feature = "subagents")]
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct TaskCostWeights {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
}

#[cfg(feature = "subagents")]
impl<'de> Deserialize<'de> for TaskCostWeights {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Fields {
            #[serde(deserialize_with = "positive_task_cost_weight")]
            input: f64,
            #[serde(deserialize_with = "positive_task_cost_weight")]
            output: f64,
            #[serde(deserialize_with = "nonnegative_task_cost_weight")]
            cache_read: f64,
            #[serde(deserialize_with = "nonnegative_task_cost_weight")]
            cache_write_5m: f64,
            #[serde(deserialize_with = "nonnegative_task_cost_weight")]
            cache_write_1h: f64,
        }
        impl Default for Fields {
            fn default() -> Self {
                let value = TaskCostWeights::default();
                Self {
                    input: value.input,
                    output: value.output,
                    cache_read: value.cache_read,
                    cache_write_5m: value.cache_write_5m,
                    cache_write_1h: value.cache_write_1h,
                }
            }
        }
        let fields: Fields = task_cost_object(deserializer)?;
        Ok(Self {
            input: fields.input,
            output: fields.output,
            cache_read: fields.cache_read,
            cache_write_5m: fields.cache_write_5m,
            cache_write_1h: fields.cache_write_1h,
        })
    }
}

#[cfg(feature = "subagents")]
impl Default for TaskCostWeights {
    fn default() -> Self {
        Self {
            input: 1.0,
            output: 5.0,
            cache_read: 1.0,
            cache_write_5m: 2.0,
            cache_write_1h: 2.0,
        }
    }
}

#[cfg(feature = "subagents")]
impl TaskCostWeights {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        for (name, value, positive) in [
            ("input", self.input, true),
            ("output", self.output, true),
            ("cache_read", self.cache_read, false),
            ("cache_write_5m", self.cache_write_5m, false),
            ("cache_write_1h", self.cache_write_1h, false),
        ] {
            if !value.is_finite() || value < 0.0 || (positive && value == 0.0) {
                return Err(name);
            }
        }
        Ok(())
    }
}

#[cfg(feature = "subagents")]
fn positive_task_cost_weight<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<f64, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if value.is_finite() && value > 0.0 {
        Ok(value)
    } else {
        Err(serde::de::Error::custom(
            "task input/output weight must be finite and greater than zero",
        ))
    }
}

#[cfg(feature = "subagents")]
fn nonnegative_task_cost_weight<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<f64, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if value.is_finite() && value >= 0.0 {
        Ok(value)
    } else {
        Err(serde::de::Error::custom(
            "task cache weight must be finite and nonnegative",
        ))
    }
}

/// Alias-specific policy; only a matching selected quick-model route may use it.
#[cfg(feature = "subagents")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct TaskCostOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weighting: Option<TaskCostWeighting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weights: Option<TaskCostWeights>,
}

#[cfg(feature = "subagents")]
impl<'de> Deserialize<'de> for TaskCostOverride {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Fields {
            weighting: Option<TaskCostWeighting>,
            weights: Option<TaskCostWeights>,
        }
        let fields: Fields = task_cost_object(deserializer)?;
        Ok(Self {
            weighting: fields.weighting,
            weights: fields.weights,
        })
    }
}

/// Serde's ordinary struct visitor also accepts sequences. Policy objects must
/// enter through a map; the delegated field visitor retains defaults and rejects
/// unknown keys, duplicates and invalid numeric values.
#[cfg(feature = "subagents")]
fn task_cost_object<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = T;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a task cost policy object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    deserializer.deserialize_map(Object(std::marker::PhantomData))
}

/// Host-owned TTL for native Anthropic prompt caching.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PromptCacheTtl {
    #[default]
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "1h")]
    OneHour,
}

impl PromptCacheTtl {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::FiveMinutes => "5m",
            Self::OneHour => "1h",
        }
    }
}

/// Behavior when an ordinary headless turn asks for clarification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeadlessQuestions {
    #[default]
    Error,
    Fail,
}

/// Presentation of retained reasoning; this does not change model requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningDisplay {
    Off,
    #[default]
    Collapsed,
    Full,
}

impl ReasoningDisplay {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Collapsed,
            Self::Collapsed => Self::Full,
            Self::Full => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Collapsed => "collapsed",
            Self::Full => "full",
        }
    }
}

/// Which backend the skill library uses to produce embedding vectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EmbeddingBackendKind {
    /// Offline deterministic projection. Builds and runs everywhere with no
    /// model download and no network access. Vectors are stable and
    /// well-formed but carry no semantic meaning, so retrieval quality is not
    /// comparable to a real model. This is the default because it is the only
    /// backend guaranteed to be available.
    #[default]
    Deterministic,
    /// An OpenAI-compatible embeddings HTTP API. Requires `base_url`, `model`,
    /// `api_key_env`, and `dimensions`.
    External,
    /// Local ONNX/BGE inference via `fastembed`. Requires the `skills-embed`
    /// build feature, which does not compile on every host.
    Local,
}

impl std::fmt::Display for EmbeddingBackendKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Deterministic => write!(f, "deterministic"),
            Self::External => write!(f, "external"),
            Self::Local => write!(f, "local"),
        }
    }
}

/// Embedding configuration for the skill library (`[embedding]` in config).
///
/// Example:
///
/// ```toml
/// [embedding]
/// backend = "external"
/// base_url = "https://api.openai.com/v1"
/// model = "text-embedding-3-small"
/// api_key_env = "OPENAI_API_KEY"
/// dimensions = 1536
/// timeout_secs = 30
///
/// [embedding.headers]
/// X-Organization = "acme"
/// ```
///
/// The API key itself is never stored in config — only the name of the
/// environment variable holding it, matching [`CustomProviderConfig`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EmbeddingConfig {
    /// Which backend to use. Defaults to `deterministic`.
    pub backend: EmbeddingBackendKind,
    /// API root for `backend = "external"`. The embeddings path is appended,
    /// so give the root (e.g. `https://api.openai.com/v1`), not the full
    /// endpoint. A trailing slash is tolerated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Model name sent to the external API, or the local model identifier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<CompactString>,
    /// Name of the environment variable holding the API key. The key is read
    /// at startup and never written back to config or logs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<CompactString>,
    /// Vector dimensions the external model returns. Required for `external`
    /// because vectors of a different width must be rejected rather than
    /// silently mixed into an existing index generation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<usize>,
    /// Opaque revision tag recorded alongside stored vectors. Change it when
    /// the upstream model changes so old vectors become ineligible instead of
    /// being compared against incompatible new ones.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_revision: Option<CompactString>,
    /// Request timeout in seconds. Defaults to 30.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Extra headers sent with every embedding request.
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickModelConfig {
    pub provider: CompactString,
    pub model: CompactString,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_token_price"
    )]
    pub input_token_cost: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_token_price"
    )]
    pub output_token_cost: Option<f64>,
    /// Optional cache prices in USD per million tokens. Absent tiers inherit
    /// the model's catalog ratio at this alias's selected input price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_token_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_token_cost: Option<f64>,
    /// Independent native one-hour cache-write rate. Omission inherits 2x the
    /// selected input price, not a configured five-minute write rate.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_token_price"
    )]
    pub cache_write_1h_token_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_tokens: Option<u64>,
    /// Per-model temperature override (0.0–2.0). Takes precedence over the
    /// global `temperature` setting but is overridden by `--temperature`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Provider-specific JSON shallow-merged into the completion request body
    /// (e.g. OpenRouter `plugins` routing presets). Overrides the global
    /// `extra_body` for this model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<serde_json::Value>,
    /// Per-model context window override. Takes precedence over the static
    /// model catalog but is overridden by the global `context_window` setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
}

impl QuickModelConfig {
    /// Cache ratios require only a known input rate. A missing output tier
    /// must not discard this independently declared or catalogued price.
    pub fn resolved_input_price(&self) -> Option<f64> {
        self.input_token_cost
            .or_else(|| {
                super::Config::catalog_input_output_cost(&self.provider, &self.model)
                    .map(|price| price.0)
            })
            .filter(|price| price.is_finite() && *price >= 0.0)
    }

    /// Declared tiers override catalogue rates independently. Explicit zero is
    /// a known free tier; omission never creates a free rate.
    pub fn resolved_prices(&self) -> Option<(f64, f64)> {
        let catalog = super::Config::catalog_input_output_cost(&self.provider, &self.model);
        let input = self.resolved_input_price()?;
        let output = self.output_token_cost.or(catalog.map(|price| price.1))?;
        (input.is_finite() && input >= 0.0 && output.is_finite() && output >= 0.0)
            .then_some((input, output))
    }
}

/// Per-model token prices on a `custom_providers` entry
/// (`custom_providers.<name>.model_prices.<model id>`), mirroring
/// [`QuickModelConfig`]'s price fields so an operator-run gateway can report
/// `/cost` without needing a separate `quick_models` alias for every model it
/// serves (mini-agent-9osxv). All fields are USD per million tokens and
/// default to absent; `resolved_prices` falls back to the embedded catalog by
/// `provider_type` when a tier is not set here.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CustomProviderModelPrices {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_token_price"
    )]
    pub input_token_cost: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_token_price"
    )]
    pub output_token_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_token_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_token_cost: Option<f64>,
    /// Independent native one-hour cache-write rate. Omission inherits 2x the
    /// selected input price, not a configured five-minute write rate.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_token_price"
    )]
    pub cache_write_1h_token_cost: Option<f64>,
}

impl CustomProviderModelPrices {
    /// Cache ratios require only a known input rate. A missing output tier
    /// must not discard this independently declared or catalogued price.
    /// `provider_type` and `model` select the catalog fallback (the
    /// `custom_providers` entry's own vendor type, not its alias name).
    pub fn resolved_input_price(&self, provider_type: &str, model: &str) -> Option<f64> {
        self.input_token_cost
            .or_else(|| {
                super::Config::catalog_input_output_cost(provider_type, model).map(|price| price.0)
            })
            .filter(|price| price.is_finite() && *price >= 0.0)
    }

    /// Declared tiers override catalogue rates independently. Explicit zero
    /// is a known free tier; omission never creates a free rate.
    pub fn resolved_prices(&self, provider_type: &str, model: &str) -> Option<(f64, f64)> {
        let catalog = super::Config::catalog_input_output_cost(provider_type, model);
        let input = self.resolved_input_price(provider_type, model)?;
        let output = self.output_token_cost.or(catalog.map(|price| price.1))?;
        (input.is_finite() && input >= 0.0 && output.is_finite() && output >= 0.0)
            .then_some((input, output))
    }
}

fn optional_token_price<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<f64>::deserialize(deserializer)?;
    if value.is_some_and(|price| !price.is_finite() || price < 0.0) {
        return Err(serde::de::Error::custom(
            "token price must be finite and nonnegative",
        ));
    }
    Ok(value)
}

/// Defaults for goal bounds and the judge.
///
/// Every field here only limits how long a goal keeps working or who reviews a
/// completion claim. Nothing in this table can widen what the agent may run,
/// which is why it is a benign project-config key.
#[cfg(feature = "goal")]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GoalConfig {
    /// `auto` (default), `off`, `session`, or a `quick_models` entry name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_active_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_progress_rounds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_rounds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap_up_max_agent_turns: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reinject_every: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_every: Option<u32>,
    /// Run goal checks after every round as feedback, not only on a completion
    /// claim. Completion remains gated either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_every_round: Option<bool>,
}

/// Statusline items that make the UI refresh `git status` on the host in the
/// background. A project-local statusline that names one of them is a
/// sensitive (trust-gated) project setting.
pub const STATUSLINE_GIT_STATUS_ITEMS: &[&str] = &["git_changes", "git_status"];

/// Status-bar statusline layout. Up to 3 lines, each an ordered list of segments.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusLineConfig {
    #[serde(default)]
    pub lines: Vec<StatusLineLine>,
}

impl StatusLineConfig {
    /// Whether any line shows a segment backed by a host `git status` refresh.
    pub fn needs_git_status(&self) -> bool {
        self.lines.iter().any(|line| {
            line.segments
                .iter()
                .any(|segment| STATUSLINE_GIT_STATUS_ITEMS.contains(&segment.item.as_str()))
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatusLineLine {
    #[serde(default)]
    pub segments: Vec<StatusLineSegment>,
}

/// Icon for a statusline item: `true` uses the item's built-in glyph, or a
/// string sets a custom one (a named icon like `branch`, or a literal glyph).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IconSpec {
    Auto(bool),
    Custom(CompactString),
}

/// One statusline piece. `item` names the element (see `docs/agent/CONFIG.md`).
/// `color`/`bg` are named colors or `#rrggbb`. `text` is the literal for the
/// `separator` item. `left`/`right` are powerline cap glyphs drawn before/after
/// the item. `icon` shows a glyph before the value.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatusLineSegment {
    pub item: CompactString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconSpec>,
    /// Force a numeric item (`tokens_input`, `tokens_output`, `cost`) to show
    /// even when its value is zero (normally hidden).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always: Option<bool>,
    /// Higher values retain the item longer when the row is narrow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    /// Literal compact form; never evaluated as a directive or template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<CompactString>,
    /// `item = "command"`: the program whose first output line is shown.
    /// Run directly (no shell) with `args`; only honoured from the global
    /// config, a project layer's command segments are dropped at load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// Seconds between runs of a `command` segment (minimum 1, default 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    /// Seconds before a `command` segment's process is killed (1-10, default 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApiStyle {
    Responses,
    Completions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomProviderConfig {
    pub provider_type: CompactString,
    pub base_url: String,
    pub api_key_env: Option<CompactString>,
    /// Explicit opt-in to reuse the `provider_type` vendor credentials
    /// (`OPENAI_API_KEY`, `api_keys.openai`, ...) for this entry's
    /// `base_url`. Without it, an entry is credential-isolated: only its own
    /// `api_key_env` and `api_keys[<name>]` apply, even when its name shadows
    /// a built-in alias such as `openai`, `google` or `custom`, unless it
    /// points at that vendor's own endpoint.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inherit_builtin_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub danger_accept_invalid_certs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_style: Option<ApiStyle>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Deadline for establishing the connection, in seconds. Defaults to
    /// `DEFAULT_PROVIDER_CONNECT_TIMEOUT_SECS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout_secs: Option<u64>,
    /// Deadline between successive reads of a response, in seconds. It resets
    /// on every read, so a long healthy stream is never interrupted, but a peer
    /// that stalls before headers or between events cannot keep a turn alive
    /// forever. Defaults to `DEFAULT_PROVIDER_STREAM_IDLE_TIMEOUT_SECS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_idle_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<CompactString>,
    /// Opt-in Anthropic-style `cache_control` prompt-caching markers on Chat
    /// Completions requests (`api_style = "completions"`, the default once
    /// `base_url` is set) whose model id is in the Claude family
    /// (`bedrock.anthropic.*`, `vertex.anthropic.*`, `claude-*`). Off by
    /// default. A gateway that forwards `cache_control` to a native
    /// Anthropic/Bedrock/Vertex backend reports prefix-cache hits on repeat
    /// turns instead of re-billing the same system prompt, tools, and
    /// settled history every time; a gateway that ignores or rejects the
    /// field is unaffected while this stays off, and one that silently
    /// accepts but does not honor it is also unaffected. Has no effect for
    /// non-Claude model ids or the Responses API style. See
    /// `docs/agent/CONFIG.md`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt_caching: bool,
    /// Per-model token prices, keyed by the exact model id (e.g.
    /// `bedrock.anthropic.claude-sonnet-5-5`). Mirrors [`QuickModelConfig`]'s
    /// price fields so this provider alone (no `quick_models` entry needed)
    /// can report `/cost` instead of `cost:?`, for both the main session and
    /// subagent calls. See `docs/agent/CONFIG.md`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub model_prices: HashMap<String, CustomProviderModelPrices>,
}

impl CustomProviderConfig {
    /// Resolved (input, output) USD-per-million-token prices for `model` from
    /// this provider's `model_prices` table (falling back to the embedded
    /// catalog keyed by this entry's `provider_type`). `None` when `model`
    /// has no `model_prices` entry, or neither the entry nor the catalog
    /// prices it.
    pub fn resolved_prices_for(&self, model: &str) -> Option<(f64, f64)> {
        self.model_prices
            .get(model)?
            .resolved_prices(&self.provider_type, model)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditSystem {
    #[default]
    Similarity,
    Hashedit,
}

impl std::fmt::Display for EditSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EditSystem::Similarity => write!(f, "similarity"),
            EditSystem::Hashedit => write!(f, "hashedit"),
        }
    }
}

impl std::str::FromStr for EditSystem {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "similarity" => Ok(EditSystem::Similarity),
            "hashedit" => Ok(EditSystem::Hashedit),
            _ => Err(format!(
                "unknown edit system '{}' (valid: similarity, hashedit)",
                s
            )),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SchemeType {
    #[default]
    Full,
    Ansi,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorsConfig {
    pub chat_background: Option<CompactString>,
    pub input_background: Option<CompactString>,
    pub status_background: Option<CompactString>,
    /// Semantic highlight used for user messages, success states, and picker selection.
    pub accent: Option<CompactString>,
    pub user: Option<CompactString>,
    pub agent: Option<CompactString>,
    pub tool: Option<CompactString>,
    pub result: Option<CompactString>,
    pub code: Option<CompactString>,
    pub reasoning: Option<CompactString>,
    pub error: Option<CompactString>,
    pub warning: Option<CompactString>,
    pub diff_add: Option<CompactString>,
    pub diff_del: Option<CompactString>,
    pub status: Option<CompactString>,
    pub system: Option<CompactString>,
    pub permission: Option<CompactString>,
    pub link: Option<CompactString>,
    pub text: Option<CompactString>,
    #[serde(default)]
    pub scheme_type: SchemeType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ChainConfig {
    #[serde(rename = "brainstorm-to-plan")]
    pub brainstorm_to_plan: bool,
    #[serde(rename = "plan-to-code")]
    pub plan_to_code: bool,
    #[serde(rename = "code-to-review")]
    pub code_to_review: bool,
}

impl Default for ChainConfig {
    fn default() -> Self {
        Self {
            brainstorm_to_plan: true,
            plan_to_code: true,
            code_to_review: false,
        }
    }
}

/// Backward-compatible explicit activation or automatic executable discovery.
#[cfg(feature = "lsp")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LspActivation {
    #[default]
    Auto,
    On,
    Off,
}

#[cfg(feature = "lsp")]
impl From<bool> for LspActivation {
    fn from(enabled: bool) -> Self {
        if enabled { Self::On } else { Self::Off }
    }
}

#[cfg(feature = "lsp")]
impl Serialize for LspActivation {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Auto => serializer.serialize_str("auto"),
            Self::On => serializer.serialize_bool(true),
            Self::Off => serializer.serialize_bool(false),
        }
    }
}

#[cfg(feature = "lsp")]
impl<'de> Deserialize<'de> for LspActivation {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum Automatic {
            Auto,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Activation {
            Explicit(bool),
            Automatic(Automatic),
        }
        Ok(match Activation::deserialize(deserializer)? {
            Activation::Explicit(enabled) => enabled.into(),
            Activation::Automatic(Automatic::Auto) => Self::Auto,
        })
    }
}

/// Configuration for LSP (Language Server Protocol) integration. When
/// enabled, language servers are spawned lazily for edited files and
/// diagnostics are fed back to the agent after edits.
#[cfg(feature = "lsp")]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LspConfig {
    pub enabled: LspActivation,
    /// Per-server overrides or custom servers, keyed by name. An entry with
    /// the same name as a built-in default replaces it.
    pub servers: HashMap<String, LspServerConfig>,
    /// Seconds a started language server may sit unused before it is stopped
    /// to reclaim its memory; the next edit restarts it. Absent selects
    /// [`LspConfig::DEFAULT_IDLE_TIMEOUT_SECS`]; `0` never retires servers.
    pub idle_timeout_secs: Option<u64>,
    /// Build-evaluating built-in servers (see
    /// `extras::lsp::registry::BUILD_EVALUATING_BUILTINS`, for example
    /// `"rust"`) started in every workspace, including those without a trusted
    /// project config. Closed by default; part of the `lsp` table, so a
    /// project config can set it only after the project is trusted. Unknown
    /// names are reported by config validation.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trust_builtins: Vec<String>,
}

#[cfg(feature = "lsp")]
impl LspConfig {
    pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 900;

    /// Settings that are ignored or clamped instead of rejected: per-server
    /// `settings`/timeout problems and unknown `trust_builtins` names.
    pub fn validation_warnings(&self) -> Vec<String> {
        let mut names: Vec<_> = self.servers.keys().collect();
        names.sort();
        let mut warnings: Vec<String> = names
            .into_iter()
            .flat_map(|name| self.servers[name].validation_warnings(name))
            .collect();
        for entry in &self.trust_builtins {
            if !crate::extras::lsp::registry::BUILD_EVALUATING_BUILTINS.contains(&entry.as_str()) {
                warnings.push(format!(
                    "lsp.trust_builtins names '{}', which is not a build-evaluating built-in ({}); it has no effect",
                    entry.chars().take(40).collect::<String>(),
                    crate::extras::lsp::registry::BUILD_EVALUATING_BUILTINS.join(", ")
                ));
            }
        }
        warnings
    }

    /// The effective idle timeout, `None` when servers are never retired.
    pub fn idle_timeout(&self) -> Option<std::time::Duration> {
        match self
            .idle_timeout_secs
            .unwrap_or(Self::DEFAULT_IDLE_TIMEOUT_SECS)
        {
            0 => None,
            secs => Some(std::time::Duration::from_secs(secs)),
        }
    }
}

#[cfg(feature = "lsp")]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LspServerConfig {
    /// Server binary, resolved via PATH. Empty when the entry only disables
    /// a built-in server.
    pub command: CompactString,
    pub args: Vec<CompactString>,
    /// File extensions this server handles, e.g. [".rs"].
    pub extensions: Vec<CompactString>,
    pub env: HashMap<String, String>,
    /// Parent environment names deliberately delegated after clearing the
    /// ambient process environment. Explicit `env` values always win.
    pub inherit_env: Vec<String>,
    /// Optional workspace-service sandbox backend. Omission is an explicit
    /// trusted-service bypass, not a claim that containment is active.
    pub sandbox: Option<CompactString>,
    /// Network authority requested for the server process.
    pub network: LspNetwork,
    /// Server-specific `initializationOptions` sent during `initialize`.
    pub initialization: Option<serde_json::Value>,
    pub disabled: bool,
    /// Milliseconds an edit/write waits for this server's post-edit
    /// `publishDiagnostics`. Absent selects
    /// [`LspServerConfig::DEFAULT_WAIT_MS`]; values are clamped to
    /// [`LspServerConfig::MAX_WAIT_MS`].
    pub wait_ms: Option<u64>,
    /// Settings the server reads through `workspace/configuration` (looked up
    /// by dotted section, e.g. `python.analysis`) and receives in
    /// `workspace/didChangeConfiguration` after `initialized`. An object of
    /// at most [`LspServerConfig::MAX_SETTINGS_BYTES`] serialized bytes;
    /// anything else is ignored.
    pub settings: Option<serde_json::Value>,
    /// Milliseconds the `initialize` handshake may take. Absent selects
    /// [`LspServerConfig::DEFAULT_STARTUP_TIMEOUT_MS`]; clamped to
    /// 1000..=[`LspServerConfig::MAX_TIMEOUT_MS`].
    pub startup_timeout_ms: Option<u64>,
    /// Milliseconds one navigation request (`lsp` tool) may take. Absent
    /// selects [`LspServerConfig::DEFAULT_REQUEST_TIMEOUT_MS`]; clamped to
    /// 1000..=[`LspServerConfig::MAX_TIMEOUT_MS`].
    pub request_timeout_ms: Option<u64>,
    /// `languageId` sent in `textDocument/didOpen` for every file this server
    /// handles. Absent uses the built-in extension mapping, and for an
    /// unmapped extension the extension text itself.
    pub language_id: Option<CompactString>,
}

#[cfg(feature = "lsp")]
impl LspServerConfig {
    pub const DEFAULT_WAIT_MS: u64 = 1_000;
    pub const MAX_WAIT_MS: u64 = 60_000;
    pub const DEFAULT_STARTUP_TIMEOUT_MS: u64 = 15_000;
    pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 10_000;
    pub const MIN_TIMEOUT_MS: u64 = 1_000;
    pub const MAX_TIMEOUT_MS: u64 = 300_000;
    pub const MAX_SETTINGS_BYTES: usize = 64 * 1024;

    /// The effective `initialize` deadline.
    pub fn startup_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.startup_timeout_ms
                .unwrap_or(Self::DEFAULT_STARTUP_TIMEOUT_MS)
                .clamp(Self::MIN_TIMEOUT_MS, Self::MAX_TIMEOUT_MS),
        )
    }

    /// The effective per-request deadline of navigation queries.
    pub fn request_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.request_timeout_ms
                .unwrap_or(Self::DEFAULT_REQUEST_TIMEOUT_MS)
                .clamp(Self::MIN_TIMEOUT_MS, Self::MAX_TIMEOUT_MS),
        )
    }

    /// `settings` when it is a JSON object within the size bound.
    pub fn workspace_settings(&self) -> Option<&serde_json::Value> {
        self.settings.as_ref().filter(|value| {
            value.is_object()
                && serde_json::to_vec(value)
                    .is_ok_and(|bytes| bytes.len() <= Self::MAX_SETTINGS_BYTES)
        })
    }

    /// Human-readable problems with this server's settings and timeouts that
    /// are otherwise silently ignored or clamped. Names the server and the
    /// limit; never echoes `settings` content.
    pub fn validation_warnings(&self, name: &str) -> Vec<String> {
        let mut warnings = Vec::new();
        if let Some(settings) = &self.settings {
            if !settings.is_object() {
                warnings.push(format!(
                    "lsp.servers.{name}.settings must be a table/object; it is ignored (no workspace/configuration or didChangeConfiguration)"
                ));
            } else if serde_json::to_vec(settings)
                .map_or(true, |bytes| bytes.len() > Self::MAX_SETTINGS_BYTES)
            {
                warnings.push(format!(
                    "lsp.servers.{name}.settings exceeds {} bytes serialized; it is ignored",
                    Self::MAX_SETTINGS_BYTES
                ));
            }
        }
        for (field, value) in [
            ("startup_timeout_ms", self.startup_timeout_ms),
            ("request_timeout_ms", self.request_timeout_ms),
        ] {
            if let Some(value) = value
                && !(Self::MIN_TIMEOUT_MS..=Self::MAX_TIMEOUT_MS).contains(&value)
            {
                let used = value.clamp(Self::MIN_TIMEOUT_MS, Self::MAX_TIMEOUT_MS);
                warnings.push(format!(
                    "lsp.servers.{name}.{field} = {value} is outside {}..={} ms; {used} ms is used",
                    Self::MIN_TIMEOUT_MS,
                    Self::MAX_TIMEOUT_MS
                ));
            }
        }
        if let Some(wait) = self.wait_ms
            && wait > Self::MAX_WAIT_MS
        {
            warnings.push(format!(
                "lsp.servers.{name}.wait_ms = {wait} exceeds {} ms; {} ms is used",
                Self::MAX_WAIT_MS,
                Self::MAX_WAIT_MS
            ));
        }
        warnings
    }

    /// The effective post-edit diagnostics wait.
    pub fn edit_wait(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.wait_ms
                .unwrap_or(Self::DEFAULT_WAIT_MS)
                .min(Self::MAX_WAIT_MS),
        )
    }
}

#[cfg(feature = "lsp")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LspNetwork {
    #[default]
    Inherit,
    Deny,
}

#[cfg(feature = "advisor")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AdvisorConfig {
    pub enabled: bool,
    pub model: Option<CompactString>,
    pub max_uses: Option<usize>,
    pub human_handoff: bool,
    /// Consecutive failed tool rounds before automatic consultation. Zero disables it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_threshold: Option<u32>,
    pub advisor_kilobytes_limit: u32,
}

#[cfg(feature = "advisor")]
pub(crate) const DEFAULT_ADVISOR_FAILURE_THRESHOLD: u32 = 3;

#[cfg(feature = "advisor")]
impl Default for AdvisorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model: Some(CompactString::new("deepseek-v4-pro")),
            max_uses: Some(3),
            human_handoff: true,
            failure_threshold: None,
            advisor_kilobytes_limit: 256,
        }
    }
}

/// How much internal reasoning a reasoning-capable model should spend.
///
/// The actual provider adapter maps these values to its request format:
/// OpenAI reasoning fields, native Claude `output_config.effort`, or
/// OpenRouter `reasoning.effort`. Support is validated against the selected
/// provider and model; parsing a known level does not imply model support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ReasoningEffort {
    /// The provider wire value for this effort level.
    pub fn as_wire_str(self) -> &'static str {
        match self {
            ReasoningEffort::None => "none",
            ReasoningEffort::Minimal => "minimal",
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::Xhigh => "xhigh",
            ReasoningEffort::Max => "max",
        }
    }
}

/// How verbose the provider-rendered reasoning summary should be.
///
/// Maps to the OpenAI Responses API's `reasoning.summary`. There is no Chat
/// Completions equivalent, so this key is ignored on the Completions path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningSummary {
    Auto,
    Concise,
    Detailed,
}

impl ReasoningSummary {
    /// The provider wire value for this summary level.
    pub fn as_wire_str(self) -> &'static str {
        match self {
            ReasoningSummary::Auto => "auto",
            ReasoningSummary::Concise => "concise",
            ReasoningSummary::Detailed => "detailed",
        }
    }
}

/// First-class reasoning controls for the OpenAI family.
///
/// These are typed rather than hand-written `extra_body` JSON because the
/// Responses request body is validated by rig against a closed schema: a
/// misspelled key there is silently dropped and an out-of-range `include`
/// value fails every request.
///
/// # Replay across gateways
///
/// A persisted reasoning item can only be replayed on a later turn if its
/// content travelled back to us in the first place. The Responses API returns
/// that content only when the request asked for it via
/// `include: ["reasoning.encrypted_content"]`, which is why
/// [`ReasoningConfig::encrypted_content`] defaults to on. Without it a
/// persisted item carries nothing but an id, and the id resolves only against
/// server-side state the upstream stored.
///
/// # `store` and `previous_response_id` caveats
///
/// * `store` defaults to **true** at OpenAI, meaning responses are retained
///   server side and reasoning ids resolve on the next turn. A gateway that
///   does not persist state, or that rewrites ids, breaks that continuation —
///   set `store = false` there and rely on encrypted reasoning content
///   instead. `store = false` is also the right setting for zero-retention
///   deployments.
/// * `previous_response_id` is deliberately **not** exposed here. This agent
///   always sends the full input for a turn, so a globally pinned
///   `previous_response_id` would resend the whole conversation *and* ask the
///   provider to prepend a stored one. It is stripped from `extra_body` at
///   config load for the same reason.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReasoningConfig {
    /// `reasoning.effort` on Responses, `reasoning_effort` on Completions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    /// `reasoning.summary` on Responses. Ignored on Completions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<ReasoningSummary>,
    /// Whether the Responses request asks for `reasoning.encrypted_content`.
    /// Defaults to **on**: it is what makes a persisted reasoning item
    /// replayable on a gateway that does not retain server-side state. Set to
    /// `false` only for an endpoint that rejects the `include` value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted_content: Option<bool>,
    /// Responses `store`. `None` sends `store: false` while encrypted reasoning
    /// content is requested (the default), since the agent never reads server
    /// state; `Some(true)` opts back in. With `encrypted_content = false` the
    /// provider default (true at OpenAI) applies. See the type-level caveats
    /// before changing it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
}

impl ReasoningConfig {
    /// Whether a request should ask for encrypted reasoning content. On by
    /// default, including when no `[reasoning]` table is configured at all.
    pub fn wants_encrypted_content(this: Option<&Self>) -> bool {
        this.and_then(|config| config.encrypted_content)
            .unwrap_or(true)
    }
}

/// Desktop-notification escape the TUI emits when a turn finishes or a
/// permission prompt starts waiting (config `terminal_notify`). Terminals
/// disagree on these sequences, so it is opt-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalNotify {
    /// Emit nothing (the default).
    #[default]
    Off,
    /// `OSC 9 ; <text> BEL` (iTerm2, WezTerm, Ghostty, kitty, foot, ...).
    Osc9,
    /// `OSC 777 ; notify ; <title> ; <body> BEL` (rxvt-unicode, foot,
    /// Ghostty, WezTerm, VTE-based terminals with the patch).
    Osc777,
    /// A plain BEL (`\x07`): every terminal and multiplexer maps it to a bell,
    /// badge or urgency hint.
    Bell,
    /// Pick from the environment: `osc9` in iTerm2, WezTerm, Ghostty and
    /// kitty, `osc777` in foot and VTE terminals, a bell elsewhere; wrapped
    /// in tmux's passthrough when `TMUX` is set.
    Auto,
}

/// Where ordinary Enter sends text while an interactive turn is running.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunningInput {
    #[default]
    Queue,
    Steer,
}

#[cfg(test)]
mod running_input_tests {
    #[test]
    fn running_input_defaults_to_queue_and_rejects_unknown_modes() {
        assert_eq!(super::RunningInput::default(), super::RunningInput::Queue);
        let cfg: crate::config::Config = toml::from_str("running_input = 'steer'").unwrap();
        assert_eq!(cfg.running_input, Some(super::RunningInput::Steer));
        assert!(toml::from_str::<crate::config::Config>("running_input = 'replace'").is_err());
    }
}

/// `[file_checkpoints]`: limits for the exact preimages `/rewind` restores.
/// Absent fields use the documented defaults; values are clamped to hard
/// ceilings (1 GiB per file, 4 GiB per session, 100000 records).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FileCheckpointsConfig {
    /// Largest file (pre- or postimage) that is checkpointed.
    pub max_file_bytes: Option<u64>,
    /// Total preimage bytes retained per session.
    pub max_total_bytes: Option<u64>,
    /// Mutation records (and distinct preimages) retained per session.
    pub max_records: Option<u64>,
    /// Whole-workspace snapshots before a turn's first shell command, so
    /// `/rewind` can also undo shell changes: `"auto"` (default; refused when
    /// the workspace exceeds the file/byte caps), `true` (also announce a
    /// refusal) or `false`.
    pub workspace_snapshots: Option<WorkspaceSnapshotsSetting>,
}

/// `[file_checkpoints] workspace_snapshots`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WorkspaceSnapshotsSetting {
    Flag(bool),
    Named(WorkspaceSnapshotsName),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceSnapshotsName {
    Auto,
}

/// `[tool_limits]`: output and traversal bounds for the built-in tools. Every
/// field is optional; an omitted field keeps the documented default (see
/// `crate::agent::tools::limits::ToolLimits`). Benign in project config: the
/// values bound how much tool output reaches the model, never what may run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolLimitsConfig {
    /// Final per-result character backstop for self-bounded tools.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_result_chars: Option<u64>,
    /// Characters of one `read` line shown before it is clipped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_read_line_chars: Option<u64>,
    /// Raw notebook size accepted by the cell view and `notebook_edit`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notebook_max_bytes: Option<u64>,
    /// Directory names recursive searches and listings skip at any depth.
    /// Unset keeps the built-in rule; `[]` skips only VCS metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_dirs: Option<Vec<String>>,
    /// Directory entries one recursive `grep`/`find_files` call visits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_max_entries: Option<u64>,
    /// Directory depth one recursive search descends.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_max_depth: Option<u64>,
    /// File bytes one `grep` call reads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_max_bytes: Option<u64>,
}
