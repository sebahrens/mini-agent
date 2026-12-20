use std::collections::HashMap;
use std::path::{Path, PathBuf};

use include_dir::{Dir, include_dir};

static EMBEDDED: Dir = include_dir!("$CARGO_MANIFEST_DIR/data/agents");
const MAX_AGENT_PROMPT_BYTES: usize = 256 * 1024;
/// Longest frontmatter `description` kept (Claude Code descriptions carry
/// when-to-use text and examples, so this is far above a display length).
const MAX_AGENT_DESCRIPTION_CHARS: usize = 4096;
/// Longest description derived from the prompt when there is no frontmatter one.
#[cfg_attr(not(feature = "subagents"), allow(dead_code))]
const MAX_DERIVED_DESCRIPTION_CHARS: usize = 160;
/// Per-agent share of the model-facing `agent_type` listing.
#[cfg_attr(not(feature = "subagents"), allow(dead_code))]
const MAX_LISTED_DESCRIPTION_CHARS: usize = 1000;
/// Combined size of all listed descriptions before they are shortened.
#[cfg_attr(not(feature = "subagents"), allow(dead_code))]
const MAX_LISTED_DESCRIPTIONS_TOTAL_CHARS: usize = 12_000;
/// Shortest per-agent share the combined budget may squeeze a description to.
#[cfg_attr(not(feature = "subagents"), allow(dead_code))]
const MIN_LISTED_DESCRIPTION_CHARS: usize = 160;
const MAX_AGENT_MODEL_CHARS: usize = 256;
const MAX_PROJECT_NOTES_BYTES: usize = 64 * 1024;
const MAX_PROJECT_AGENT_ENTRIES: usize = 1_024;
const MAX_PROJECT_AGENT_FILES: usize = 128;
// Low to high priority: compatibility layers first, then the product's own
// project directory (which alone carries `.notes` and trusted-override rules).
const PROJECT_AGENT_LAYERS: [&str; 2] = [".claude/agents", ".mini-agent/agents"];
const CLAUDE_PROJECT_AGENT_LAYER: &str = ".claude/agents";

/// Whether project `.claude/agents` definitions are read (`claude_project_agents`).
/// Set once at startup from the resolved config; defaults to on for Claude Code
/// compatibility.
static CLAUDE_PROJECT_AGENTS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// Whether the user's `~/.claude/agents` definitions are read
/// (`claude_user_agents`). Opt-in: default closed.
static CLAUDE_USER_AGENTS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn set_claude_user_agents(enabled: bool) {
    CLAUDE_USER_AGENTS.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

fn claude_user_agents_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(enabled) = CLAUDE_USER_AGENTS_OVERRIDE.with(std::cell::Cell::get) {
        return enabled
            .then(crate::paths::process_home_dir)
            .flatten()
            .map(|home| home.join(".claude/agents"));
    }
    CLAUDE_USER_AGENTS
        .load(std::sync::atomic::Ordering::Relaxed)
        .then(crate::paths::process_home_dir)
        .flatten()
        .map(|home| home.join(".claude/agents"))
}

#[cfg(test)]
thread_local! {
    static CLAUDE_USER_AGENTS_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    static CLAUDE_PROJECT_AGENTS_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

pub fn set_claude_project_agents(enabled: bool) {
    CLAUDE_PROJECT_AGENTS.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

fn claude_project_agents_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = CLAUDE_PROJECT_AGENTS_OVERRIDE.with(std::cell::Cell::get) {
        return enabled;
    }
    CLAUDE_PROJECT_AGENTS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Project definition layers in ascending priority, without `.claude/agents`
/// when `claude_project_agents = false`.
fn project_agent_layers() -> impl DoubleEndedIterator<Item = &'static str> {
    let include_claude = claude_project_agents_enabled();
    PROJECT_AGENT_LAYERS
        .into_iter()
        .filter(move |layer| include_claude || *layer != CLAUDE_PROJECT_AGENT_LAYER)
}
const MAX_DECLARED_TOOLS: usize = 128;
const MAX_TOOL_NAME_CHARS: usize = 64;
const MAX_NOTICE_NAMES: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentTool {
    Read,
    Grep,
    FindFiles,
    ListDir,
    Write,
    Edit,
    Shell,
    WebFetch,
    WebSearch,
    /// Read-only structured Git (status, diff, log, show, blame, branches,
    /// stash_list) under the parent's permission checker.
    #[cfg(feature = "git-worktree")]
    Git,
    #[cfg(feature = "lsp")]
    LspNavigate,
    #[cfg(feature = "lsp")]
    LspDiagnostics,
    #[cfg(feature = "js")]
    Js,
    #[cfg(feature = "skills")]
    SkillsSearch,
    #[cfg(feature = "memory")]
    MemoryRead,
    #[cfg(feature = "memory")]
    MemorySearch,
}

impl AgentTool {
    fn parse(value: &str) -> Option<Self> {
        match value
            .trim()
            .to_ascii_lowercase()
            .replace(['-', ' '], "_")
            .as_str()
        {
            "read" => Some(Self::Read),
            "grep" => Some(Self::Grep),
            "glob" | "find" | "find_files" | "findfiles" => Some(Self::FindFiles),
            "list" | "list_dir" | "listdir" => Some(Self::ListDir),
            "write" => Some(Self::Write),
            "edit" => Some(Self::Edit),
            "bash" | "shell" => Some(Self::Shell),
            "web_fetch" | "webfetch" => Some(Self::WebFetch),
            "web_search" | "websearch" => Some(Self::WebSearch),
            #[cfg(feature = "git-worktree")]
            "git" => Some(Self::Git),
            #[cfg(feature = "lsp")]
            "lsp_navigate" | "lspnavigate" => Some(Self::LspNavigate),
            #[cfg(feature = "lsp")]
            "lsp_diagnostics" | "lspdiagnostics" => Some(Self::LspDiagnostics),
            #[cfg(feature = "js")]
            "js" | "javascript" => Some(Self::Js),
            #[cfg(feature = "skills")]
            "skills_search" | "skillssearch" => Some(Self::SkillsSearch),
            #[cfg(feature = "memory")]
            "memory_read" | "memoryread" => Some(Self::MemoryRead),
            #[cfg(feature = "memory")]
            "memory_search" | "memorysearch" => Some(Self::MemorySearch),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Grep => "grep",
            Self::FindFiles => "find_files",
            Self::ListDir => "list_dir",
            Self::Write => "write",
            Self::Edit => "edit",
            Self::Shell => "shell",
            Self::WebFetch => "web_fetch",
            Self::WebSearch => "web_search",
            #[cfg(feature = "git-worktree")]
            Self::Git => "git",
            #[cfg(feature = "lsp")]
            Self::LspNavigate => "lsp_navigate",
            #[cfg(feature = "lsp")]
            Self::LspDiagnostics => "lsp_diagnostics",
            #[cfg(feature = "js")]
            Self::Js => "js",
            #[cfg(feature = "skills")]
            Self::SkillsSearch => "skills_search",
            #[cfg(feature = "memory")]
            Self::MemoryRead => "memory_read",
            #[cfg(feature = "memory")]
            Self::MemorySearch => "memory_search",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentTurnBudget {
    Low,
    Medium,
    High,
}

/// Per-persona child run settings from frontmatter (`max_turns`,
/// `timeout_secs`). Each is checked against `[subagents]` ceilings when a
/// task uses the persona; a value above its ceiling rejects the call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AgentRunSettings {
    /// Child model turns; replaces the `turn_budget` fraction of `task_max_turns`.
    pub(crate) max_turns: Option<usize>,
    /// Whole-call deadline in seconds for calls using this persona.
    pub(crate) timeout_secs: Option<u64>,
    /// A read-mode persona named `shell`/`Bash` in `tools`: it receives the
    /// sandboxed read-only shell when `[subagents] allow_read_only_shell`.
    pub(crate) read_only_shell: bool,
    /// `contract: none`: the child's final text is returned verbatim
    /// (quoted, within the report cap) without the Findings/Unverified/
    /// Coverage contract, its validation or its repair turn.
    pub(crate) free_form: bool,
}

/// Largest `max_turns` frontmatter value accepted while parsing.
const MAX_FRONTMATTER_TURNS: u64 = 10_000;
/// Largest `timeout_secs` frontmatter value accepted while parsing.
const MAX_FRONTMATTER_TIMEOUT_SECS: u64 = 24 * 60 * 60;

/// Where a persona's persistent notes live (Claude Code `memory:`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AgentMemoryScope {
    /// Shared by every workspace: `<data dir>/agent-memory/<agent>/`.
    User,
    /// This workspace, meant to be committed:
    /// `<workspace>/.mini-agent/agent-memory/<agent>/`.
    Project,
    /// This workspace, meant to stay out of version control:
    /// `<workspace>/.mini-agent/agent-memory-local/<agent>/`.
    Local,
}

impl AgentMemoryScope {
    #[cfg_attr(not(feature = "subagents"), allow(dead_code))]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
        }
    }
}

/// Claude Code persona frontmatter that changes how a delegation runs:
/// `background`, `memory` and `hooks`. The last two widen what a child can do
/// and are applied only under `[subagents] agent_memory` / `agent_hooks`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AgentExtras {
    /// `background: true`: delegations to this persona detach as background
    /// tasks (when the session has a background pool).
    pub(crate) background: bool,
    /// `memory: user|project|local`.
    pub(crate) memory: Option<AgentMemoryScope>,
    /// `hooks:` as validated hook-configuration JSON text.
    pub(crate) hooks: Option<String>,
    /// `instructions: false`: the child gets neither the root instruction
    /// overlay nor the discovered nested instruction files (scout personas).
    pub(crate) omit_instructions: bool,
    /// `architecture: false`: the child gets no architecture text.
    pub(crate) omit_architecture: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct AgentMetadata {
    extras: AgentExtras,
    mode: Option<String>,
    description: Option<String>,
    tools: Option<Vec<AgentTool>>,
    required_tools: Vec<String>,
    tool_narrowing_notice: Option<String>,
    model: Option<String>,
    turn_budget: Option<AgentTurnBudget>,
    /// `isolation: worktree` was requested.
    isolation_worktree: bool,
    /// `inline_images: N` (0-3) narrows `[subagents] task_inline_images`.
    inline_images: Option<u8>,
    run: AgentRunSettings,
    /// The turn budget came from the deprecated `effort` alias.
    deprecated_effort_alias: bool,
    #[cfg(feature = "mcp")]
    mcp_servers: Option<std::collections::BTreeMap<String, Vec<String>>>,
    unknown_keys: Vec<String>,
    /// `skills:` names whose SKILL.md is injected into the child at start.
    skills: Vec<String>,
    /// Claude Code compatibility adjustments (name mismatch, shortened
    /// description) surfaced as `[specialist metadata: ...]` notices.
    compat_notices: Vec<String>,
}

type NormalizedAgentDefinition = (String, String, AgentMetadata);

pub(crate) fn valid_agent_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn normalize_agent_definition(
    name: String,
    prompt: String,
) -> Result<NormalizedAgentDefinition, &'static str> {
    if !valid_agent_name(&name) {
        return Err("filename stem is not a valid agent type");
    }
    if prompt.len() > MAX_AGENT_PROMPT_BYTES {
        return Err("definition exceeds the 256 KiB limit");
    }
    let prompt = prompt.strip_prefix('\u{feff}').unwrap_or(&prompt);
    let Some(first_line_end) = prompt.find('\n') else {
        return (!prompt.trim().is_empty() && prompt.trim_end_matches('\r') != "---")
            .then(|| (name, prompt.to_string(), AgentMetadata::default()))
            .ok_or_else(|| {
                if prompt.trim_end_matches('\r') == "---" {
                    "frontmatter is unterminated"
                } else {
                    "prompt body is empty"
                }
            });
    };
    if prompt[..first_line_end].trim_end_matches('\r') != "---" {
        return (!prompt.trim().is_empty())
            .then(|| (name, prompt.to_string(), AgentMetadata::default()))
            .ok_or("prompt body is empty");
    }

    let yaml_start = first_line_end + 1;
    let mut offset = yaml_start;
    let mut yaml_end = None;
    let mut body_start = None;
    for line in prompt[yaml_start..].split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            yaml_end = Some(offset);
            body_start = Some(offset + line.len());
            break;
        }
        offset += line.len();
    }
    let (Some(yaml_end), Some(body_start)) = (yaml_end, body_start) else {
        return Err("frontmatter is unterminated");
    };
    let metadata: serde_yaml_ng::Value = serde_yaml_ng::from_str(&prompt[yaml_start..yaml_end])
        .map_err(|_| "frontmatter is not valid YAML")?;
    let mapping = metadata
        .as_mapping()
        .ok_or("frontmatter must be a YAML mapping")?;
    let mut compat_notices = Vec::new();
    // Claude Code files carry an arbitrary file name; the filename stem stays
    // the agent type here, so a differing frontmatter name is reported, not fatal.
    if let Some(declared_name) = mapping.get(serde_yaml_ng::Value::String("name".into()))
        && declared_name.as_str() != Some(&name)
    {
        compat_notices.push(format!(
            "[specialist metadata: frontmatter name differs from the file name; using \"{name}\"]"
        ));
    }
    let mode = mapping
        .get(serde_yaml_ng::Value::String("mode".into()))
        .map(|value| {
            let mode = value.as_str().ok_or("frontmatter mode must be a string")?;
            valid_agent_name(mode)
                .then(|| mode.to_string())
                .ok_or("frontmatter mode is not a valid prompt name")
        })
        .transpose()?;
    let description = mapping
        .get(serde_yaml_ng::Value::String("description".into()))
        .map(|value| {
            let description = value
                .as_str()
                .ok_or("frontmatter description must be a string")?
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if description.is_empty() {
                return Err("frontmatter description must not be empty");
            }
            if description.chars().count() > MAX_AGENT_DESCRIPTION_CHARS {
                let shortened = description
                    .chars()
                    .take(MAX_AGENT_DESCRIPTION_CHARS)
                    .collect::<String>();
                compat_notices.push(format!(
                    "[specialist metadata: description longer than {MAX_AGENT_DESCRIPTION_CHARS} characters was cut]"
                ));
                return Ok(format!("{}…", shortened.trim_end()));
            }
            Ok(description)
        })
        .transpose()?;
    let parsed_tools = mapping
        .get(serde_yaml_ng::Value::String("tools".into()))
        .map(|value| parse_agent_tools(value, mode.as_deref() == Some("write")))
        .transpose()?;
    let (mut tools, tool_narrowing_notice, mut read_only_shell) = match parsed_tools {
        Some((tools, notice, shell)) => (Some(tools), notice, shell),
        None => (None, None, false),
    };
    // Claude Code `disallowedTools`: subtracted from the child tool set.
    if let Some(value) = mapping.get(serde_yaml_ng::Value::String("disallowedTools".into())) {
        let (denied, unsupported) = parse_disallowed_tools(value)?;
        if !unsupported.is_empty() {
            compat_notices.push(format!(
                "[specialist metadata: disallowedTools {} not applied: only the child tools read, grep, find_files, list_dir, write, edit, shell, web_fetch, web_search, js, skills_search, memory_read and memory_search can be removed; the child never receives other tools unless granted explicitly]",
                unsupported.join(", ")
            ));
        }
        if denied.contains(&AgentTool::Shell) {
            read_only_shell = false;
        }
        let write_mode = mode.as_deref() == Some("write");
        match tools.as_mut() {
            Some(list) => list.retain(|tool| !denied.contains(tool)),
            None => {
                let mut default = default_child_tools(write_mode);
                if default.iter().any(|tool| denied.contains(tool)) {
                    default.retain(|tool| !denied.contains(tool));
                    tools = Some(default);
                }
            }
        }
    }
    let required_tools = mapping
        .get(serde_yaml_ng::Value::String("required_tools".into()))
        .map(parse_required_agent_tools)
        .transpose()?
        .unwrap_or_default();
    let model = mapping
        .get(serde_yaml_ng::Value::String("model".into()))
        .map(|value| {
            let model = value
                .as_str()
                .ok_or("frontmatter model must be a string")?
                .trim();
            if model.is_empty() {
                return Err("frontmatter model must not be empty");
            }
            if model.chars().count() > MAX_AGENT_MODEL_CHARS || model.chars().any(char::is_control)
            {
                return Err("frontmatter model is invalid or exceeds the 256 character limit");
            }
            Ok(model.to_string())
        })
        .transpose()?;
    let parse_turn_budget = |key: &str| {
        mapping
            .get(serde_yaml_ng::Value::String(key.into()))
            .map(|value| match value.as_str() {
                Some("low") => Ok(AgentTurnBudget::Low),
                Some("medium") => Ok(AgentTurnBudget::Medium),
                Some("high") => Ok(AgentTurnBudget::High),
                Some(_) if key == "effort" => {
                    Err("frontmatter effort (deprecated alias of turn_budget) must be low, medium, or high")
                }
                Some(_) => Err("frontmatter turn_budget must be low, medium, or high"),
                None if key == "effort" => {
                    Err("frontmatter effort (deprecated alias of turn_budget) must be a string")
                }
                None => Err("frontmatter turn_budget must be a string"),
            })
            .transpose()
    };
    let turn_budget = parse_turn_budget("turn_budget")?;
    let deprecated_effort = parse_turn_budget("effort")?;
    if turn_budget.is_some() && deprecated_effort.is_some() {
        return Err(
            "frontmatter sets both turn_budget and its deprecated alias effort; keep only turn_budget",
        );
    }
    let deprecated_effort_alias = deprecated_effort.is_some();
    let turn_budget = turn_budget.or(deprecated_effort);
    let isolation_worktree = match mapping.get(serde_yaml_ng::Value::String("isolation".into())) {
        None => false,
        Some(value) => match value.as_str() {
            Some("worktree") => true,
            Some("none") => false,
            Some(_) => return Err("frontmatter isolation must be worktree or none"),
            None => return Err("frontmatter isolation must be a string"),
        },
    };
    let inline_images = match mapping.get(serde_yaml_ng::Value::String("inline_images".into())) {
        None => None,
        Some(value) => match value.as_u64() {
            Some(count @ 0..=3) => Some(count as u8),
            _ => return Err("frontmatter inline_images must be an integer from 0 to 3"),
        },
    };
    let bounded_integer = |key: &str, max: u64, error: &'static str| match mapping
        .get(serde_yaml_ng::Value::String(key.into()))
    {
        None => Ok(None),
        Some(value) => match value.as_u64() {
            Some(count @ 1..) if count <= max => Ok(Some(count)),
            _ => Err(error),
        },
    };
    let max_turns_key = match (
        mapping.contains_key(serde_yaml_ng::Value::String("max_turns".into())),
        mapping.contains_key(serde_yaml_ng::Value::String("maxTurns".into())),
    ) {
        (true, true) => {
            return Err("frontmatter sets both max_turns and maxTurns; keep only one");
        }
        (false, true) => "maxTurns",
        _ => "max_turns",
    };
    let run = AgentRunSettings {
        max_turns: bounded_integer(
            max_turns_key,
            MAX_FRONTMATTER_TURNS,
            "frontmatter max_turns must be an integer from 1 to 10000",
        )?
        .map(|turns| turns as usize),
        timeout_secs: bounded_integer(
            "timeout_secs",
            MAX_FRONTMATTER_TIMEOUT_SECS,
            "frontmatter timeout_secs must be an integer from 1 to 86400",
        )?,
        read_only_shell,
        free_form: match mapping.get(serde_yaml_ng::Value::String("contract".into())) {
            None => false,
            Some(value) => match value.as_str() {
                Some("none") => true,
                Some("sections") => false,
                _ => return Err("frontmatter contract must be none or sections"),
            },
        },
    };
    #[cfg(feature = "mcp")]
    let mcp_servers = {
        let snake = mapping.get(serde_yaml_ng::Value::String("mcp_servers".into()));
        let camel = mapping.get(serde_yaml_ng::Value::String("mcpServers".into()));
        match (snake, camel) {
            (Some(_), Some(_)) => {
                return Err("frontmatter sets both mcp_servers and mcpServers; keep only one");
            }
            (Some(value), None) => Some(parse_agent_mcp_servers(value)?),
            (None, Some(value)) => {
                let (servers, notices) = parse_claude_mcp_servers(value)?;
                compat_notices.extend(notices);
                Some(servers)
            }
            (None, None) => None,
        }
    };
    #[cfg(not(feature = "mcp"))]
    if mapping.contains_key(serde_yaml_ng::Value::String("mcpServers".into())) {
        compat_notices.push(
            "[specialist metadata: mcpServers not applied: MCP support is not compiled into this build]"
                .into(),
        );
    }
    let skills = match mapping.get(serde_yaml_ng::Value::String("skills".into())) {
        Some(value) => parse_agent_skills(value, &mut compat_notices),
        None => Vec::new(),
    };
    #[cfg(not(feature = "agent-skills"))]
    if !skills.is_empty() {
        compat_notices.push(
            "[specialist metadata: skills not applied: Agent Skills support is not compiled into this build]"
                .into(),
        );
    }
    let extras = parse_agent_extras(mapping, &mut compat_notices);
    // Claude Code keys with no mini-agent equivalent: say what is not applied
    // rather than only listing them as unknown.
    for (key, behaviour) in UNSUPPORTED_CLAUDE_KEYS {
        if mapping.contains_key(serde_yaml_ng::Value::String((*key).into())) {
            compat_notices.push(format!(
                "[specialist metadata: {key} not applied: {behaviour}]"
            ));
        }
    }
    #[cfg(feature = "mcp")]
    let known_keys = [
        "name",
        "mode",
        "isolation",
        "description",
        "tools",
        "required_tools",
        "model",
        "turn_budget",
        "effort",
        "inline_images",
        "max_turns",
        "timeout_secs",
        "contract",
        "mcp_servers",
        "mcpServers",
        "maxTurns",
        "disallowedTools",
        "skills",
        "permissionMode",
        "background",
        "memory",
        "hooks",
        "instructions",
        "architecture",
    ];
    #[cfg(not(feature = "mcp"))]
    let known_keys = [
        "name",
        "mode",
        "isolation",
        "description",
        "tools",
        "required_tools",
        "model",
        "turn_budget",
        "effort",
        "inline_images",
        "max_turns",
        "timeout_secs",
        "contract",
        "maxTurns",
        "disallowedTools",
        "mcpServers",
        "skills",
        "permissionMode",
        "background",
        "memory",
        "hooks",
        "instructions",
        "architecture",
    ];
    let mut unknown_keys = mapping
        .keys()
        .filter_map(serde_yaml_ng::Value::as_str)
        .filter(|key| !known_keys.contains(key))
        .map(str::to_string)
        .collect::<Vec<_>>();
    if mapping.keys().any(|key| key.as_str().is_none()) {
        return Err("frontmatter keys must be strings");
    }
    unknown_keys.sort_unstable();
    let body = prompt[body_start..].trim_start_matches(['\r', '\n']);
    (!body.trim().is_empty())
        .then(|| {
            (
                name,
                body.to_string(),
                AgentMetadata {
                    extras,
                    mode,
                    description,
                    tools,
                    required_tools,
                    tool_narrowing_notice,
                    model,
                    turn_budget,
                    isolation_worktree,
                    inline_images,
                    run,
                    deprecated_effort_alias,
                    #[cfg(feature = "mcp")]
                    mcp_servers,
                    unknown_keys,
                    skills,
                    compat_notices,
                },
            )
        })
        .ok_or("prompt body is empty")
}

/// Most skills one persona may preload.
pub(crate) const MAX_PERSONA_SKILLS: usize = 16;

/// `skills:` as a YAML list or a comma/space separated string. Invalid or
/// surplus names are dropped with a notice; duplicates collapse.
fn parse_agent_skills(value: &serde_yaml_ng::Value, notices: &mut Vec<String>) -> Vec<String> {
    let raw: Vec<String> = match value {
        serde_yaml_ng::Value::Sequence(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        serde_yaml_ng::Value::String(text) => text
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    let mut names: Vec<String> = Vec::new();
    let mut dropped = Vec::new();
    for name in raw {
        if !valid_agent_name(&name) {
            dropped.push(name.chars().take(64).collect::<String>());
        } else if names.len() >= MAX_PERSONA_SKILLS {
            dropped.push(name);
        } else if !names.contains(&name) {
            names.push(name);
        }
    }
    if !dropped.is_empty() {
        notices.push(format!(
            "[specialist metadata: skills not preloaded (invalid name or more than {MAX_PERSONA_SKILLS}): {}]",
            dropped.join(", ")
        ));
    }
    names
}

/// Claude Code frontmatter keys that are recognised but have no effect here,
/// with the behaviour that is not applied.
const UNSUPPORTED_CLAUDE_KEYS: &[(&str, &str)] = &[(
    "permissionMode",
    "the child always uses the parent's permission rules and prompts",
)];

/// `background`, `memory` and `hooks`. A malformed value is dropped with a
/// notice; it never rejects the persona.
fn parse_agent_extras(mapping: &serde_yaml_ng::Mapping, notices: &mut Vec<String>) -> AgentExtras {
    let get = |key: &str| mapping.get(serde_yaml_ng::Value::String(key.into()));
    let mut extras = AgentExtras::default();
    match get("background") {
        None => {}
        Some(serde_yaml_ng::Value::Bool(flag)) => extras.background = *flag,
        Some(_) => notices
            .push("[specialist metadata: background not applied: it must be true or false]".into()),
    }
    for (key, flag) in [
        ("instructions", &mut extras.omit_instructions),
        ("architecture", &mut extras.omit_architecture),
    ] {
        match get(key) {
            None => {}
            Some(serde_yaml_ng::Value::Bool(include)) => *flag = !*include,
            Some(_) => notices.push(format!(
                "[specialist metadata: {key} not applied: it must be true or false]"
            )),
        }
    }
    match get("memory").map(|value| value.as_str()) {
        None => {}
        Some(Some("user")) => extras.memory = Some(AgentMemoryScope::User),
        Some(Some("project")) => extras.memory = Some(AgentMemoryScope::Project),
        Some(Some("local")) => extras.memory = Some(AgentMemoryScope::Local),
        Some(_) => notices.push(
            "[specialist metadata: memory not applied: it must be user, project or local]".into(),
        ),
    }
    if let Some(value) = get("hooks") {
        match serde_yaml_ng::from_value::<serde_json::Value>(value.clone()) {
            Ok(json) if json.is_object() => {
                #[cfg(feature = "hooks")]
                match crate::extras::hooks::settings::parse_hooks_config(&json) {
                    Ok(config) => {
                        #[cfg(feature = "subagents")]
                        notices.extend(crate::extras::hooks::persona_dropped_hook_notices(&config));
                        #[cfg(not(feature = "subagents"))]
                        let _ = config;
                        extras.hooks = Some(json.to_string());
                    }
                    Err(error) => notices.push(format!(
                        "[specialist metadata: hooks not applied: {}]",
                        error.chars().take(200).collect::<String>()
                    )),
                }
                #[cfg(not(feature = "hooks"))]
                notices.push(
                    "[specialist metadata: hooks not applied: hook support is not compiled into this build]"
                        .into(),
                );
            }
            _ => notices.push(
                "[specialist metadata: hooks not applied: it must be a mapping of event names]"
                    .into(),
            ),
        }
    }
    extras
}

/// Tools a persona child gets with no `tools` narrowing: the read set (plus
/// the optional capabilities compiled in) and, for write personas, the
/// parent-eligible mutating tools. Web and read-only shell tools need an
/// explicit `tools` entry and are never in the default.
fn default_child_tools(write_mode: bool) -> Vec<AgentTool> {
    let mut tools = vec![
        AgentTool::Read,
        AgentTool::Grep,
        AgentTool::FindFiles,
        AgentTool::ListDir,
    ];
    #[cfg(feature = "js")]
    tools.push(AgentTool::Js);
    #[cfg(feature = "skills")]
    tools.push(AgentTool::SkillsSearch);
    #[cfg(feature = "memory")]
    tools.extend([AgentTool::MemoryRead, AgentTool::MemorySearch]);
    if write_mode {
        tools.extend([AgentTool::Write, AgentTool::Edit, AgentTool::Shell]);
    }
    tools
}

/// `disallowedTools`: recognised child tools to remove, and the names that
/// are not child tools (reported, never silently dropped).
fn parse_disallowed_tools(
    value: &serde_yaml_ng::Value,
) -> Result<(Vec<AgentTool>, Vec<String>), &'static str> {
    let names = if let Some(list) = value.as_sequence() {
        list.iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::trim)
                    .ok_or("frontmatter disallowedTools entries must be strings")
            })
            .collect::<Result<Vec<_>, _>>()?
    } else if let Some(list) = value.as_str() {
        list.split(',').map(str::trim).collect()
    } else {
        return Err("frontmatter disallowedTools must be a comma-separated string or string list");
    };
    if names.len() > MAX_DECLARED_TOOLS {
        return Err("frontmatter disallowedTools exceeds the 128 entry limit");
    }
    let mut denied = Vec::new();
    let mut unsupported: Vec<String> = Vec::new();
    for name in names {
        if name.is_empty()
            || name.chars().count() > MAX_TOOL_NAME_CHARS
            || !name.is_ascii()
            || name.chars().any(char::is_control)
        {
            return Err(
                "frontmatter disallowedTools names must be non-empty printable ASCII of at most 64 characters",
            );
        }
        match AgentTool::parse(name) {
            Some(tool) if !denied.contains(&tool) => denied.push(tool),
            Some(_) => {}
            None if unsupported.len() < MAX_NOTICE_NAMES
                && !unsupported.iter().any(|existing| existing == name) =>
            {
                unsupported.push(name.to_string());
            }
            None => {}
        }
    }
    Ok((denied, unsupported))
}

#[cfg(feature = "mcp")]
type McpServerRefs = std::collections::BTreeMap<String, Vec<String>>;

/// Claude Code `mcpServers`: a list of configured server names (each grants
/// all tools of that server, stored as an empty tool list) or a mapping. A
/// mapping value that is a tool-name list is read like `mcp_servers`; an
/// inline server definition is not applied (only servers the user configured
/// are ever started) and is reported.
#[cfg(feature = "mcp")]
fn parse_claude_mcp_servers(
    value: &serde_yaml_ng::Value,
) -> Result<(McpServerRefs, Vec<String>), &'static str> {
    const MAX_SERVERS: usize = 8;
    const MAX_NAME_CHARS: usize = 256;
    let valid_name = |name: &str| {
        let name = name.trim();
        !name.is_empty()
            && name.chars().count() <= MAX_NAME_CHARS
            && !name.chars().any(char::is_control)
    };
    let mut servers = std::collections::BTreeMap::new();
    let mut inline = Vec::new();
    if let Some(list) = value.as_sequence() {
        for entry in list {
            match entry {
                serde_yaml_ng::Value::String(name) if valid_name(name) => {
                    servers.insert(name.trim().to_string(), Vec::new());
                }
                serde_yaml_ng::Value::Mapping(map) => {
                    inline.extend(
                        map.keys()
                            .filter_map(|key| key.as_str().map(str::to_string)),
                    );
                }
                _ => return Err("frontmatter mcpServers entries must be server names"),
            }
        }
    } else if let Some(map) = value.as_mapping() {
        for (name, entry) in map {
            let name = name
                .as_str()
                .filter(|name| valid_name(name))
                .ok_or("frontmatter mcpServers contains an invalid server name")?;
            if entry.as_sequence().is_some() {
                let mut single = serde_yaml_ng::Mapping::new();
                single.insert(name.into(), entry.clone());
                servers.extend(parse_agent_mcp_servers(&serde_yaml_ng::Value::Mapping(
                    single,
                ))?);
            } else {
                inline.push(name.to_string());
            }
        }
    } else {
        return Err("frontmatter mcpServers must be a list of server names or a mapping");
    }
    if servers.len() > MAX_SERVERS {
        return Err("frontmatter mcpServers exceeds the 8-server limit");
    }
    inline.sort_unstable();
    inline.dedup();
    let notices = if inline.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "[specialist metadata: mcpServers inline definition(s) {} not applied: only MCP servers already configured in mini-agent can be referenced by name]",
            inline
                .iter()
                .take(MAX_NOTICE_NAMES)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )]
    };
    Ok((servers, notices))
}

#[cfg(feature = "mcp")]
fn parse_agent_mcp_servers(
    value: &serde_yaml_ng::Value,
) -> Result<std::collections::BTreeMap<String, Vec<String>>, &'static str> {
    const MAX_SERVERS: usize = 8;
    const MAX_TOOLS: usize = 32;
    const MAX_NAME_CHARS: usize = 256;

    let mapping = value
        .as_mapping()
        .ok_or("frontmatter mcp_servers must map server names to tool-name lists")?;
    if mapping.len() > MAX_SERVERS {
        return Err("frontmatter mcp_servers exceeds the 8-server limit");
    }

    let mut result = std::collections::BTreeMap::new();
    let mut total_tools = 0usize;
    for (server, tools) in mapping {
        let server = server
            .as_str()
            .map(str::trim)
            .filter(|name| {
                !name.is_empty()
                    && name.chars().count() <= MAX_NAME_CHARS
                    && !name.chars().any(char::is_control)
            })
            .ok_or("frontmatter mcp_servers contains an invalid server name")?;
        let tools = tools
            .as_sequence()
            .ok_or("frontmatter mcp_servers entries must be non-empty tool-name lists")?;
        if tools.is_empty() {
            return Err("frontmatter mcp_servers entries must be non-empty tool-name lists");
        }
        let mut selected = Vec::with_capacity(tools.len());
        for tool in tools {
            let tool = tool
                .as_str()
                .map(str::trim)
                .filter(|name| {
                    !name.is_empty()
                        && name.chars().count() <= MAX_NAME_CHARS
                        && !name.chars().any(char::is_control)
                })
                .ok_or("frontmatter mcp_servers contains an invalid tool name")?;
            if selected.iter().any(|existing| existing == tool) {
                return Err("frontmatter mcp_servers contains a duplicate tool name");
            }
            selected.push(tool.to_string());
            total_tools += 1;
            if total_tools > MAX_TOOLS {
                return Err("frontmatter mcp_servers exceeds the 32-tool limit");
            }
        }
        result.insert(server.to_string(), selected);
    }
    Ok(result)
}

fn parse_required_agent_tools(value: &serde_yaml_ng::Value) -> Result<Vec<String>, &'static str> {
    let names = if let Some(list) = value.as_sequence() {
        list.iter()
            .map(|name| {
                name.as_str()
                    .ok_or("required_tools entries must be strings")
            })
            .collect::<Result<Vec<_>, _>>()?
    } else if let Some(list) = value.as_str() {
        list.split(',').collect()
    } else {
        return Err("required_tools must be a comma-separated string or string list");
    };
    if names.len() > MAX_DECLARED_TOOLS {
        return Err("required_tools exceeds the 128 entry limit");
    }
    let mut required = Vec::new();
    for name in names {
        let name = name.trim();
        if name.is_empty()
            || name.len() > MAX_TOOL_NAME_CHARS
            || !name.is_ascii()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err("required_tools names must be ASCII tool identifiers of at most 64 bytes");
        }
        let name =
            AgentTool::parse(name).map_or_else(|| name.to_string(), |tool| tool.name().to_string());
        if !required.contains(&name) {
            required.push(name);
        }
    }
    Ok(required)
}

/// Compatibility for the installed code-indexer persona, which predates
/// required_tools metadata. Recognize its explicit Tools-section CLI contract,
/// never a prose mention or an example elsewhere in a persona.
#[cfg(any(test, feature = "subagents"))]
fn requires_indexer_cli(prompt: &str) -> bool {
    let normalized = prompt.replace("\r\n", "\n");
    let Some(section) = normalized.strip_prefix("## Tools\n").or_else(|| {
        normalized
            .split_once("\n## Tools\n")
            .map(|(_, section)| section)
    }) else {
        return false;
    };
    let section = section.split("\n## ").next().unwrap_or(section);
    let Some(code) = section
        .trim_start()
        .strip_prefix("All queries use a single CLI script:\n\n```bash\n")
    else {
        return false;
    };
    let Some((code, _)) = code.split_once("\n```") else {
        return false;
    };
    code.lines()
        .any(|line| line.trim() == "CLI=\".claude/code-indexer_state/code_indexer_cli.py\"")
        && code
            .lines()
            .any(|line| line.trim_start().starts_with("python3 $CLI batch "))
}

fn parse_agent_tools(
    value: &serde_yaml_ng::Value,
    write_mode: bool,
) -> Result<(Vec<AgentTool>, Option<String>, bool), &'static str> {
    let names = if let Some(list) = value.as_sequence() {
        list.iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::trim)
                    .ok_or("frontmatter tools entries must be strings")
            })
            .collect::<Result<Vec<_>, _>>()?
    } else if let Some(list) = value.as_str() {
        list.split(',').map(str::trim).collect()
    } else {
        return Err("frontmatter tools must be a comma-separated string or string list");
    };

    if names.len() > MAX_DECLARED_TOOLS {
        return Err("frontmatter tools exceeds the 128 entry limit");
    }
    let mut tools = Vec::new();
    let mut ignored = Vec::new();
    // A read-mode persona that names `shell`/`Bash` asks for the opt-in
    // read-only shell; its tool list itself never gains a mutating tool.
    let shell_requested = !write_mode
        && names
            .iter()
            .any(|name| AgentTool::parse(name) == Some(AgentTool::Shell));
    for name in names {
        if name.is_empty() {
            return Err("frontmatter tools contains an empty tool name");
        }
        if name.chars().count() > MAX_TOOL_NAME_CHARS
            || !name.is_ascii()
            || name.chars().any(char::is_control)
        {
            return Err("frontmatter tool names must be printable ASCII and at most 64 characters");
        }
        if let Some(tool) = AgentTool::parse(name).filter(|tool| {
            write_mode || !matches!(tool, AgentTool::Write | AgentTool::Edit | AgentTool::Shell)
        }) {
            if !tools.contains(&tool) {
                tools.push(tool);
            }
        } else if !ignored.contains(&name) {
            ignored.push(name);
        }
    }
    let notice = (!ignored.is_empty()).then(|| {
        let names = ignored.iter().take(MAX_NOTICE_NAMES).copied().collect::<Vec<_>>().join(", ");
        let more = if ignored.len() > MAX_NOTICE_NAMES {
            format!(" (and {} more)", ignored.len() - MAX_NOTICE_NAMES)
        } else { String::new() };
        if write_mode {
            format!("tools {names}{more} ignored: write personas support only installed tools")
        } else if shell_requested {
            format!("tools {names}{more} ignored: subagents are read-only and support only installed read tools; a named shell becomes the sandboxed read-only shell only under [subagents] allow_read_only_shell = true")
        } else {
            format!("tools {names}{more} ignored: subagents are read-only and support only installed read tools")
        }
    });
    Ok((tools, notice, shell_requested))
}

#[cfg(test)]
pub(crate) fn parse_for_test(name: &str, content: &str) -> AgentDefinition {
    let mut definitions = HashMap::new();
    merge_definitions(
        &mut definitions,
        [normalize_agent_definition(name.to_string(), content.to_string()).unwrap()],
        AgentDefinitionSource::Embedded,
    );
    definitions.remove(name).unwrap()
}

/// Tool narrowings declared by the compiled-in personas.
#[cfg(all(test, feature = "subagents"))]
pub(crate) fn embedded_tool_narrowings_for_test() -> Vec<Option<Vec<AgentTool>>> {
    normalize_agent_definitions(crate::context::load_embedded_files(&EMBEDDED, "md"))
        .into_iter()
        .map(|(_, _, metadata)| metadata.tools)
        .collect()
}

fn normalize_agent_definitions(
    definitions: impl IntoIterator<Item = (String, String)>,
) -> Vec<NormalizedAgentDefinition> {
    definitions
        .into_iter()
        .filter_map(|(name, prompt)| normalize_agent_definition(name, prompt).ok())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentDefinitionSource {
    Embedded,
    UserGlobal,
    ProjectOverride { directory: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentDefinition {
    pub prompt: String,
    /// Optional prompt mode selected when this persona becomes the main agent.
    pub mode: Option<String>,
    /// Optional bounded description used by the task tool's `agent_type` schema.
    pub(crate) description: Option<String>,
    /// Optional narrowing of the read-only tools installed in specialist children.
    pub(crate) tools: Option<Vec<AgentTool>>,
    pub(crate) required_tools: Vec<String>,
    /// Optional raw model id or configured quick-model alias for specialist children.
    pub(crate) model: Option<String>,
    /// Optional `turn_budget` tier (formerly `effort`) that narrows the global
    /// child turn cap. Unrelated to the model's `[reasoning] effort`.
    pub(crate) turn_budget: Option<AgentTurnBudget>,
    /// Exact MCP server/tool capabilities for specialist children. Absence means
    /// no MCP authority and never inherits the outer agent's MCP connections.
    #[cfg(feature = "mcp")]
    pub(crate) mcp_servers: Option<std::collections::BTreeMap<String, Vec<String>>>,
    /// `isolation: worktree`: a write-mode persona runs each child in its own
    /// git worktree and branch instead of the parent workspace. Meaningless
    /// (and ignored) without `mode: write`.
    pub(crate) isolation_worktree: bool,
    /// `inline_images: N`: narrows the configured inline image lane cap.
    pub(crate) inline_images: Option<u8>,
    /// `max_turns` / `timeout_secs` child run settings.
    pub(crate) run: AgentRunSettings,
    /// `skills:` names preloaded into the child's system prompt.
    #[cfg_attr(not(feature = "subagents"), allow(dead_code))]
    pub(crate) skills: Vec<String>,
    /// `background`, `memory` and `hooks` frontmatter.
    pub(crate) extras: AgentExtras,
    pub source: AgentDefinitionSource,
    project_notes_path: Option<PathBuf>,
    ignored_definition_notices: Vec<String>,
}

fn merge_definitions(
    agents: &mut HashMap<String, AgentDefinition>,
    definitions: impl IntoIterator<Item = NormalizedAgentDefinition>,
    source: AgentDefinitionSource,
) {
    for (name, prompt, metadata) in definitions {
        warn_metadata(&name, &source, &metadata);
        let notices = metadata_notices(&metadata);
        agents.insert(
            name,
            AgentDefinition {
                prompt,
                mode: metadata.mode,
                description: metadata.description,
                tools: metadata.tools,
                required_tools: metadata.required_tools,
                model: metadata.model,
                turn_budget: metadata.turn_budget,
                #[cfg(feature = "mcp")]
                mcp_servers: metadata.mcp_servers,
                isolation_worktree: metadata.isolation_worktree,
                inline_images: metadata.inline_images,
                run: metadata.run,
                skills: metadata.skills,
                extras: metadata.extras,
                source: source.clone(),
                project_notes_path: None,
                ignored_definition_notices: notices,
            },
        );
    }
}

impl AgentDefinition {
    #[cfg(any(test, feature = "subagents"))]
    pub(crate) fn required_tool_names(&self) -> Vec<String> {
        let mut tools = self.required_tools.clone();
        if requires_indexer_cli(&self.prompt) && !tools.iter().any(|tool| tool == "shell") {
            tools.push("shell".to_string());
        }
        tools
    }

    pub(crate) fn list_entry(&self, name: &str) -> String {
        let notice = self
            .ignored_definition_notices
            .iter()
            .find(|notice| notice.starts_with("[specialist metadata: tools "));
        match notice {
            Some(notice) => format!("  {name} — {notice}"),
            None => format!("  {name}"),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(prompt: &str, mode: Option<&str>) -> Self {
        Self {
            prompt: prompt.to_string(),
            mode: mode.map(str::to_string),
            description: None,
            tools: None,
            required_tools: Vec::new(),
            model: None,
            turn_budget: None,
            #[cfg(feature = "mcp")]
            mcp_servers: None,
            isolation_worktree: false,
            inline_images: None,
            run: AgentRunSettings::default(),
            skills: Vec::new(),
            extras: AgentExtras::default(),
            source: AgentDefinitionSource::Embedded,
            project_notes_path: None,
            ignored_definition_notices: Vec::new(),
        }
    }

    #[cfg(any(test, feature = "subagents"))]
    pub fn project_override_path(&self, name: &str) -> Option<PathBuf> {
        match &self.source {
            AgentDefinitionSource::ProjectOverride { directory } => {
                Some(directory.join(format!("{name}.md")))
            }
            AgentDefinitionSource::Embedded | AgentDefinitionSource::UserGlobal => None,
        }
    }

    pub(crate) fn source_description(&self, name: &str) -> String {
        let source = match &self.source {
            AgentDefinitionSource::Embedded => "compiled-in default".to_string(),
            AgentDefinitionSource::UserGlobal => "user-global configuration".to_string(),
            AgentDefinitionSource::ProjectOverride { directory } => format!(
                "trusted project override {}",
                directory.join(format!("{name}.md")).display()
            ),
        };
        match &self.project_notes_path {
            Some(path) => format!("{source} with trusted project notes {}", path.display()),
            None => source,
        }
    }

    #[cfg(any(test, feature = "subagents"))]
    pub(crate) fn result_notice(&self, name: &str) -> Option<String> {
        let mut notices = self.ignored_definition_notices.clone();
        if let Some(path) = self.project_override_path(name) {
            notices.push(format!(
                "[specialist source: project override {}]",
                path.display()
            ));
        }
        if let Some(path) = &self.project_notes_path {
            notices.push(format!(
                "[specialist notes: trusted project file {}]",
                path.display()
            ));
        }
        (!notices.is_empty()).then(|| notices.join("\n"))
    }

    /// Pinned child settings worth showing the model: write mode and the
    /// frontmatter `model:` string (raw id or quick-model alias), bounded.
    #[cfg(any(test, feature = "subagents"))]
    fn schema_annotation(&self) -> String {
        let mut parts = Vec::new();
        if self.mode.as_deref() == Some("write") {
            parts.push("mode: write".to_string());
        }
        if let Some(model) = self
            .model
            .as_deref()
            .map(|model| model.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|model| !model.is_empty())
        {
            parts.push(format!(
                "model: {}",
                model.chars().take(64).collect::<String>()
            ));
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" [{}]", parts.join(", "))
        }
    }

    #[cfg(any(test, feature = "subagents"))]
    fn one_line_description(&self) -> String {
        if let Some(description) = &self.description {
            return description.clone();
        }
        let first_paragraph = self
            .prompt
            .split("\n\n")
            .find(|paragraph| !paragraph.trim().is_empty())
            .unwrap_or("Specialized read-only investigation")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let sentence_end = first_paragraph
            .find(". ")
            .map(|index| index + 1)
            .unwrap_or(first_paragraph.len());
        let sentence = &first_paragraph[..sentence_end];
        let mut chars = sentence.chars();
        let description = chars
            .by_ref()
            .take(MAX_DERIVED_DESCRIPTION_CHARS)
            .collect::<String>();
        if chars.next().is_some() {
            format!("{}…", description.trim_end())
        } else {
            description
        }
    }
}

fn metadata_notices(metadata: &AgentMetadata) -> Vec<String> {
    let mut notices = unknown_key_notices(&metadata.unknown_keys);
    notices.extend(metadata.compat_notices.iter().cloned());
    if let Some(notice) = &metadata.tool_narrowing_notice {
        notices.push(format!("[specialist metadata: {notice}]"));
    }
    notices
}

fn unknown_key_notices(keys: &[String]) -> Vec<String> {
    if keys.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "[specialist metadata: unknown frontmatter keys ignored: {}]",
            keys.join(", ")
        )]
    }
}

fn warn_metadata(name: &str, source: &AgentDefinitionSource, metadata: &AgentMetadata) {
    if let Some(notice) = &metadata.tool_narrowing_notice {
        tracing::warn!(
            agent_type = name,
            notice,
            "narrowing specialist tools to supported read-only set"
        );
    }
    if metadata.unknown_keys.is_empty() && !metadata.deprecated_effort_alias {
        return;
    }
    let source = match source {
        AgentDefinitionSource::Embedded => "compiled-in default".to_string(),
        AgentDefinitionSource::UserGlobal => "user-global configuration".to_string(),
        AgentDefinitionSource::ProjectOverride { directory } => directory.display().to_string(),
    };
    if !metadata.unknown_keys.is_empty() {
        tracing::warn!(
            agent_type = name,
            source = %source,
            unknown_keys = %metadata.unknown_keys.join(", "),
            "ignoring unknown specialist frontmatter keys"
        );
    }
    if metadata.deprecated_effort_alias {
        tracing::warn!(
            agent_type = name,
            source = %source,
            "specialist frontmatter `effort` is deprecated; rename it to `turn_budget` \
             (it scales the child turn cap, not model reasoning effort)"
        );
    }
}

fn project_definitions_trusted(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
) -> bool {
    crate::config::load::project_config_is_trusted_in_workspace(paths, workspace)
        || persona_set_trusted(paths, workspace)
}

/// Project persona files and their content digest.
pub(crate) struct PersonaSet {
    pub(crate) digest: String,
    /// Workspace-relative file names, sorted.
    pub(crate) files: Vec<String>,
}

/// Digest over the sorted (relative path, content SHA-256) of every project
/// persona file in the loader layers. Adding, editing, removing or renaming a
/// file changes it; an unreadable layer or file yields `None` (never trusted).
pub(crate) fn project_persona_set(
    workspace: &crate::paths::WorkspaceBinding,
) -> Option<PersonaSet> {
    use sha2::{Digest, Sha256};
    let mut entries = Vec::new();
    for layer in project_agent_layers() {
        match workspace.read_relative_definition_layer_degrading(
            Path::new(layer),
            "md",
            MAX_AGENT_PROMPT_BYTES,
            MAX_PROJECT_AGENT_ENTRIES,
            MAX_PROJECT_AGENT_FILES,
        ) {
            // Files past the limit are never loaded, so they are not trusted
            // either; the digest covers exactly the loaded set.
            Ok((definitions, _skipped)) => {
                for (name, content) in definitions {
                    let content = content.ok()?;
                    entries.push((
                        format!("{layer}/{name}.md"),
                        crate::hex::encode_lower(Sha256::digest(content.as_bytes())),
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    if entries.is_empty() {
        return None;
    }
    entries.sort_unstable();
    let mut hasher = Sha256::new();
    hasher.update(b"mini-agent-persona-trust-v1\0");
    for (path, sha) in &entries {
        hasher.update(path.as_bytes());
        hasher.update([0]);
        hasher.update(sha.as_bytes());
        hasher.update([b'\n']);
    }
    Some(PersonaSet {
        digest: crate::hex::encode_lower(hasher.finalize()),
        files: entries.into_iter().map(|(path, _)| path).collect(),
    })
}

fn persona_set_trusted(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
) -> bool {
    crate::config::load::persona_trust_matches(paths, workspace, || {
        project_persona_set(workspace).map(|set| set.digest)
    })
}

/// Whether project personas are currently trusted (config or content-bound).
pub(crate) fn project_personas_trusted(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
) -> bool {
    project_definitions_trusted(paths, workspace)
}

/// TUI/stderr notice when project personas exist but are not trusted.
pub(crate) fn untrusted_personas_notice(
    workspace: &crate::paths::WorkspaceBinding,
) -> Option<String> {
    let paths = crate::paths::process_paths_ref().ok()?;
    let paths = paths.with_workspace_root(workspace.root()).ok()?;
    if project_definitions_trusted(&paths, workspace) {
        return None;
    }
    ignored_project_personas_notice(workspace)
}

fn merge_project_definitions(
    agents: &mut HashMap<String, AgentDefinition>,
    definitions: impl IntoIterator<Item = (String, Result<String, String>)>,
    directory: PathBuf,
    trusted: bool,
) {
    if !trusted {
        return;
    }
    let mut agent_definitions = Vec::new();
    let mut project_notes = None;
    for (name, content) in definitions {
        if name == ".notes" {
            project_notes = Some(content);
        } else {
            agent_definitions.push((name, content));
        }
    }
    merge_external_definitions(
        agents,
        agent_definitions,
        &directory,
        AgentDefinitionSource::ProjectOverride {
            directory: directory.clone(),
        },
        "project",
    );
    if let Some(notes) = project_notes {
        append_project_notes(agents, notes, &directory.join(".notes.md"));
    }
}

fn append_project_notes(
    agents: &mut HashMap<String, AgentDefinition>,
    content: Result<String, String>,
    path: &Path,
) {
    let notes = match content {
        Ok(notes) if notes.len() <= MAX_PROJECT_NOTES_BYTES => notes,
        Ok(_) => {
            let reason = format!("exceeds the {MAX_PROJECT_NOTES_BYTES}-byte limit");
            warn_and_record_ignored_notes(agents, path, &reason);
            return;
        }
        Err(reason) => {
            warn_and_record_ignored_notes(agents, path, &reason);
            return;
        }
    };
    let notes = notes.strip_prefix('\u{feff}').unwrap_or(&notes).trim();
    if notes.is_empty() {
        warn_and_record_ignored_notes(agents, path, "file is empty");
        return;
    }

    let addition = format!("\n\n---\n\n## Project notes\n\n{notes}");
    for (name, definition) in agents.iter_mut() {
        if definition.prompt.len().saturating_add(addition.len()) > MAX_AGENT_PROMPT_BYTES {
            let reason = "combined persona and project notes exceed the 256 KiB prompt limit";
            tracing::warn!(
                agent_type = name,
                definition = %path.display(),
                reason,
                "ignoring project notes for specialist"
            );
            definition.ignored_definition_notices.push(format!(
                "[specialist notes ignored: {} ({reason})]",
                path.display()
            ));
            continue;
        }
        definition.prompt.push_str(&addition);
        definition.project_notes_path = Some(path.to_path_buf());
    }
}

fn warn_and_record_ignored_notes(
    agents: &mut HashMap<String, AgentDefinition>,
    path: &Path,
    reason: &str,
) {
    tracing::warn!(
        definition = %path.display(),
        reason,
        "ignoring invalid project specialist notes"
    );
    for definition in agents.values_mut() {
        definition.ignored_definition_notices.push(format!(
            "[specialist notes ignored: {} ({reason})]",
            path.display()
        ));
    }
}

fn merge_external_definitions(
    agents: &mut HashMap<String, AgentDefinition>,
    definitions: impl IntoIterator<Item = (String, Result<String, String>)>,
    directory: &Path,
    source: AgentDefinitionSource,
    source_label: &str,
) {
    for (name, content) in definitions {
        let path = directory.join(format!("{name}.md"));
        let normalized = content.and_then(|prompt| {
            normalize_agent_definition(name.clone(), prompt).map_err(str::to_string)
        });
        match normalized {
            Ok((name, prompt, metadata)) => {
                warn_metadata(&name, &source, &metadata);
                let notices = metadata_notices(&metadata);
                agents.insert(
                    name,
                    AgentDefinition {
                        prompt,
                        mode: metadata.mode,
                        description: metadata.description,
                        tools: metadata.tools,
                        required_tools: metadata.required_tools,
                        model: metadata.model,
                        turn_budget: metadata.turn_budget,
                        #[cfg(feature = "mcp")]
                        mcp_servers: metadata.mcp_servers,
                        isolation_worktree: metadata.isolation_worktree,
                        inline_images: metadata.inline_images,
                        run: metadata.run,
                        skills: metadata.skills,
                        extras: metadata.extras,
                        source: source.clone(),
                        project_notes_path: None,
                        ignored_definition_notices: notices,
                    },
                );
            }
            Err(reason) => {
                tracing::warn!(
                    agent_type = name,
                    definition = %path.display(),
                    source = source_label,
                    reason,
                    "ignoring invalid specialist definition"
                );
                if let Some(fallback) = agents.get_mut(&name) {
                    let fallback_source = fallback.source_description(&name);
                    fallback.ignored_definition_notices.push(format!(
                        "[specialist source: {source_label} definition ignored: {} ({reason}); using {fallback_source}]",
                        path.display()
                    ));
                }
            }
        }
    }
}

fn load_base(paths: &crate::paths::AppPaths) -> HashMap<String, AgentDefinition> {
    let mut agents = HashMap::new();
    merge_definitions(
        &mut agents,
        normalize_agent_definitions(crate::context::load_embedded_files(&EMBEDDED, "md")),
        AgentDefinitionSource::Embedded,
    );
    // Lower priority than mini-agent's own user directory, which follows.
    if let Some(directory) = claude_user_agents_dir() {
        merge_external_definitions(
            &mut agents,
            crate::context::load_dir_files_bounded_status(&directory, "md", MAX_AGENT_PROMPT_BYTES),
            &directory,
            AgentDefinitionSource::UserGlobal,
            "claude-user",
        );
    }
    merge_external_definitions(
        &mut agents,
        crate::context::load_dir_files_bounded_status(
            &paths.agents_dir(),
            "md",
            MAX_AGENT_PROMPT_BYTES,
        ),
        &paths.agents_dir(),
        AgentDefinitionSource::UserGlobal,
        "user",
    );
    agents
}

/// Load all agent type definitions. Priority (highest wins):
///   project override (.mini-agent/agents → .claude/agents)
///   → user global (data_dir/agents/<name>.md)
///   → compiled-in default (data/agents/<name>.md)
#[cfg(any(test, feature = "subagents"))]
pub fn load() -> HashMap<String, AgentDefinition> {
    let paths =
        crate::paths::process_paths_ref().expect("startup must initialize application paths");
    if let Some(root) = paths.project_dir.as_deref().and_then(Path::parent)
        && let Ok(workspace) = crate::paths::WorkspaceBinding::capture(root)
    {
        return (*load_for_paths_and_workspace(paths, &workspace)).clone();
    }
    load_base(paths)
}

#[cfg(feature = "subagents")]
pub(crate) fn main_picker_names(entries: &[(String, String)]) -> Vec<String> {
    let mut names: Vec<_> = entries.iter().map(|(name, _)| name.clone()).collect();
    names.extend(
        EMBEDDED
            .get_dir("main")
            .expect("embedded main personas")
            .files()
            .filter_map(|file| file.path().file_stem()?.to_str().map(str::to_owned)),
    );
    names.sort_unstable();
    names.dedup();
    names
}

// Main-only personas are separate from the cached child registry used by
// task, @agent mentions and specialist lookups. Trusted overrides still win.
fn with_main_personas(
    mut agents: HashMap<String, AgentDefinition>,
) -> HashMap<String, AgentDefinition> {
    let main = EMBEDDED.get_dir("main").expect("embedded main personas");
    let missing = crate::context::load_embedded_files(main, "md")
        .into_iter()
        .filter(|(name, _)| !agents.contains_key(name));
    let defaults = normalize_agent_definitions(missing);
    merge_definitions(&mut agents, defaults, AgentDefinitionSource::Embedded);
    agents
}

/// Load agent definitions while resolving project overrides through the same
/// captured workspace capability used by the session's filesystem tools.
/// Global definitions remain process-scoped; only project-owned definitions
/// are rebound per session.
pub(crate) fn load_for_workspace_binding(
    workspace: &crate::paths::WorkspaceBinding,
) -> HashMap<String, AgentDefinition> {
    with_main_personas((*shared_for_workspace_binding(workspace)).clone())
}

/// The cached persona map for `workspace`, shared without cloning prompts.
fn shared_for_workspace_binding(
    workspace: &crate::paths::WorkspaceBinding,
) -> std::sync::Arc<HashMap<String, AgentDefinition>> {
    let paths =
        crate::paths::process_paths_ref().expect("startup must initialize application paths");
    load_for_paths_and_workspace(paths, workspace)
}

/// Bounded number of (agents directory, workspace root) pairs kept.
const MAX_PERSONA_CACHE_ENTRIES: usize = 16;

type PersonaCacheKey = (PathBuf, PathBuf);
type PersonaCacheEntry = (
    PersonaFingerprint,
    std::sync::Arc<HashMap<String, AgentDefinition>>,
);

static PERSONA_CACHE: std::sync::LazyLock<
    std::sync::Mutex<HashMap<PersonaCacheKey, PersonaCacheEntry>>,
> = std::sync::LazyLock::new(Default::default);

/// Stat identity of one directory or entry. Unix records device, inode, link
/// count, mode, size and nanosecond mtime/ctime, so an in-place edit that
/// keeps the size still changes ctime; Windows records attributes, size,
/// creation and last-write times.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StatStamp {
    kind: u8,
    words: [i64; 9],
}

macro_rules! stat_stamp {
    ($metadata:expr, $ext:path) => {{
        #[allow(unused_imports)]
        use $ext;
        let metadata = $metadata;
        let file_type = metadata.file_type();
        let kind = if file_type.is_symlink() {
            3
        } else if file_type.is_dir() {
            2
        } else if file_type.is_file() {
            1
        } else {
            0
        };
        #[cfg(unix)]
        let words = [
            metadata.dev() as i64,
            metadata.ino() as i64,
            metadata.nlink() as i64,
            i64::from(metadata.mode()),
            metadata.size() as i64,
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        ];
        #[cfg(windows)]
        let words = [
            i64::from(metadata.file_attributes()),
            metadata.file_size() as i64,
            metadata.creation_time() as i64,
            metadata.last_write_time() as i64,
            0,
            0,
            0,
            0,
            0,
        ];
        #[cfg(not(any(unix, windows)))]
        let words = [metadata.len() as i64, 0, 0, 0, 0, 0, 0, 0, 0];
        StatStamp { kind, words }
    }};
}

fn std_stamp(metadata: &std::fs::Metadata) -> StatStamp {
    #[cfg(unix)]
    {
        stat_stamp!(metadata, std::os::unix::fs::MetadataExt)
    }
    #[cfg(windows)]
    {
        stat_stamp!(metadata, std::os::windows::fs::MetadataExt)
    }
    #[cfg(not(any(unix, windows)))]
    {
        stat_stamp!(metadata, std::fs::Metadata)
    }
}

fn cap_stamp(metadata: &cap_std::fs::Metadata) -> StatStamp {
    #[cfg(any(unix, windows))]
    {
        stat_stamp!(metadata, cap_std::fs::MetadataExt)
    }
    #[cfg(not(any(unix, windows)))]
    {
        stat_stamp!(metadata, cap_std::fs::Metadata)
    }
}

/// One persona layer's identity as seen through the same path discipline as
/// its loader. A layer that cannot be stamped reliably makes the whole
/// fingerprint uncacheable (`None`), which always reloads.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LayerStamp {
    /// The loader ignores this layer (missing or not openable through the
    /// checked no-follow path); the error kind distinguishes the cases.
    Unavailable(std::io::ErrorKind),
    /// Over the entry limit: the loader fails the whole layer closed.
    Overflow(StatStamp),
    Listed {
        directory: StatStamp,
        entries: Vec<(std::ffi::OsString, StatStamp)>,
    },
}

/// Everything `load_uncached` reads: project trust (re-evaluated on every
/// call) and, for every persona layer, the directory identity plus each
/// definition entry's name and stat identity. Embedded personas are static.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PersonaFingerprint {
    trusted: bool,
    user: LayerStamp,
    claude_user: Option<LayerStamp>,
    project: Vec<LayerStamp>,
}

fn user_layer_stamp(dir: &Path) -> Option<LayerStamp> {
    // Mirrors `load_dir_files_bounded_status`, which follows links.
    let directory = match std::fs::metadata(dir) {
        Ok(metadata) => std_stamp(&metadata),
        Err(error) => return Some(LayerStamp::Unavailable(error.kind())),
    };
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        if path.extension().is_none_or(|ext| ext != "md") {
            continue;
        }
        let name = path.file_name()?.to_os_string();
        // The loader opens through links, so stamp the link and its target.
        let link = std_stamp(&std::fs::symlink_metadata(&path).ok()?);
        let target = std_stamp(&std::fs::metadata(&path).ok()?);
        entries.push((name.clone(), link));
        entries.push((name, target));
    }
    entries.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    Some(LayerStamp::Listed { directory, entries })
}

fn project_layer_stamp(
    workspace: &crate::paths::WorkspaceBinding,
    layer: &str,
) -> Option<LayerStamp> {
    // Opened through the same checked, no-follow capability path as
    // `read_relative_definition_layer`; a swapped-in link fails here too.
    let directory = match workspace.open_dir_relative(Path::new(layer)) {
        Ok(directory) => directory,
        Err(error) => return Some(LayerStamp::Unavailable(error.kind())),
    };
    let stamp = cap_stamp(&directory.dir_metadata().ok()?);
    let mut entries = Vec::new();
    for (index, entry) in directory.read_dir(".").ok()?.enumerate() {
        if index >= MAX_PROJECT_AGENT_ENTRIES {
            return Some(LayerStamp::Overflow(stamp));
        }
        let name = entry.ok()?.file_name();
        if Path::new(&name).extension().is_none_or(|ext| ext != "md") {
            continue;
        }
        let metadata = directory.symlink_metadata(&name).ok()?;
        entries.push((name, cap_stamp(&metadata)));
    }
    entries.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    Some(LayerStamp::Listed {
        directory: stamp,
        entries,
    })
}

fn persona_fingerprint(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
    trusted: bool,
) -> Option<PersonaFingerprint> {
    let user = user_layer_stamp(&paths.agents_dir())?;
    let claude_user = match claude_user_agents_dir() {
        Some(directory) => Some(user_layer_stamp(&directory)?),
        None => None,
    };
    let project = if trusted {
        project_agent_layers()
            .map(|layer| project_layer_stamp(workspace, layer))
            .collect::<Option<Vec<_>>>()?
    } else {
        Vec::new()
    };
    Some(PersonaFingerprint {
        trusted,
        user,
        claude_user,
        project,
    })
}

#[cfg(test)]
thread_local! {
    static UNCACHED_LOADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Load (or reuse) the persona map for `workspace`. Trust is re-evaluated on
/// every call; the cached map is reused only when the trust state and the
/// stat identity of every layer directory and definition entry equal those
/// captured before the cached load. Any mismatch, or a layer that cannot be
/// stamped, reloads through the checked loader.
fn load_for_paths_and_workspace(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
) -> std::sync::Arc<HashMap<String, AgentDefinition>> {
    let trusted = paths
        .with_workspace_root(workspace.root())
        .map(|paths| project_definitions_trusted(&paths, workspace))
        .unwrap_or(false);
    // Stamp before loading: an edit racing the load changes the stamp the
    // next call sees, so it can never be masked by the stored fingerprint.
    let fingerprint = persona_fingerprint(paths, workspace, trusted);
    let key = (paths.agents_dir(), workspace.root().to_path_buf());
    if let Some(fingerprint) = &fingerprint
        && let Some((cached, agents)) = PERSONA_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
        && cached == fingerprint
    {
        return std::sync::Arc::clone(agents);
    }
    let agents = std::sync::Arc::new(load_uncached(paths, workspace, trusted));
    let mut cache = PERSONA_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match fingerprint {
        Some(fingerprint) => {
            if cache.len() >= MAX_PERSONA_CACHE_ENTRIES && !cache.contains_key(&key) {
                cache.clear();
            }
            cache.insert(key, (fingerprint, std::sync::Arc::clone(&agents)));
        }
        None => {
            cache.remove(&key);
        }
    }
    agents
}

fn load_uncached(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
    trusted: bool,
) -> HashMap<String, AgentDefinition> {
    #[cfg(test)]
    UNCACHED_LOADS.with(|loads| loads.set(loads.get() + 1));
    let mut agents = load_base(paths);
    if trusted {
        for layer in project_agent_layers() {
            let definitions = workspace.read_relative_definition_layer_degrading(
                Path::new(layer),
                "md",
                MAX_AGENT_PROMPT_BYTES,
                MAX_PROJECT_AGENT_ENTRIES,
                MAX_PROJECT_AGENT_FILES,
            );
            match definitions {
                Ok((definitions, skipped)) => {
                    record_skipped_layer_files(&mut agents, layer, &skipped);
                    if layer == ".mini-agent/agents" {
                        merge_project_definitions(
                            &mut agents,
                            definitions,
                            workspace.root().join(layer),
                            true,
                        );
                    } else {
                        merge_external_definitions(
                            &mut agents,
                            definitions.into_iter().filter(|(name, _)| name != ".notes"),
                            &workspace.root().join(layer),
                            AgentDefinitionSource::ProjectOverride {
                                directory: workspace.root().join(layer),
                            },
                            "project",
                        );
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::warn!(layer, %error, "ignoring unavailable project specialist layer")
                }
            }
        }
    }
    agents
}

const MAX_SKIPPED_NOTICE_NAMES: usize = 8;

/// A layer over the file limit loads its first files and names the rest.
fn record_skipped_layer_files(
    agents: &mut HashMap<String, AgentDefinition>,
    layer: &str,
    skipped: &[String],
) {
    if skipped.is_empty() {
        return;
    }
    let shown = skipped
        .iter()
        .take(MAX_SKIPPED_NOTICE_NAMES)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let more = skipped.len().saturating_sub(MAX_SKIPPED_NOTICE_NAMES);
    let more = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    tracing::warn!(
        layer,
        skipped = skipped.len(),
        "project specialist layer exceeds the {MAX_PROJECT_AGENT_FILES}-file limit"
    );
    let notice = format!(
        "[specialist source: {layer} has more than {MAX_PROJECT_AGENT_FILES} files; skipped {shown}{more}]"
    );
    for definition in agents.values_mut() {
        definition.ignored_definition_notices.push(notice.clone());
    }
}

/// One-line notice naming project persona files ignored because the project is
/// not trusted (agents-only projects have no approved project config). Lists
/// file names only: no persona content is read, links are not followed, and
/// enumeration is bounded. Interactive and headless/ACP behave identically:
/// the personas stay inert either way.
pub(crate) fn ignored_project_personas_notice(
    workspace: &crate::paths::WorkspaceBinding,
) -> Option<String> {
    let mut names = Vec::new();
    for layer in project_agent_layers() {
        let Ok(directory) = workspace.open_dir_relative(Path::new(layer)) else {
            continue;
        };
        let Ok(entries) = directory.read_dir(".") else {
            continue;
        };
        for entry in entries.take(MAX_PROJECT_AGENT_ENTRIES).flatten() {
            let name = entry.file_name();
            let path = Path::new(&name);
            if path.extension().is_some_and(|ext| ext == "md")
                && let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
                && valid_agent_name(stem)
                && !names.iter().any(|existing| existing == stem)
            {
                names.push(stem.to_string());
            }
        }
    }
    if names.is_empty() {
        return None;
    }
    names.sort_unstable();
    let shown = names
        .iter()
        .take(MAX_NOTICE_NAMES)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let more = names
        .len()
        .checked_sub(MAX_NOTICE_NAMES)
        .filter(|more| *more > 0)
        .map(|more| format!(" (and {more} more)"))
        .unwrap_or_default();
    Some(format!(
        "project personas ignored ({shown}{more}): this project is not trusted; start mini-agent \
         interactively in this directory and answer y at the persona trust prompt (headless and ACP runs never trust)"
    ))
}

/// Look up the system prompt and its provenance for a named agent type.
#[cfg(any(test, feature = "subagents"))]
pub fn lookup(name: &str) -> Option<AgentDefinition> {
    load().remove(name)
}

#[cfg(any(test, feature = "subagents"))]
pub(crate) fn available_names_for_workspace(
    workspace: Option<&crate::paths::WorkspaceBinding>,
) -> Vec<String> {
    let mut names: Vec<_> = match workspace {
        Some(workspace) => shared_for_workspace_binding(workspace)
            .keys()
            .cloned()
            .collect(),
        None => load().into_keys().collect(),
    };
    names.sort_unstable();
    names
}

/// [`available_names_for_workspace`] against explicit application paths, so
/// tests can change project trust without touching the process paths.
#[cfg(all(test, feature = "subagents"))]
pub(crate) fn available_names_for_paths_and_workspace(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
) -> Vec<String> {
    let mut names: Vec<_> = load_for_paths_and_workspace(paths, workspace)
        .keys()
        .cloned()
        .collect();
    names.sort_unstable();
    names
}

/// The `(name, description)` rows and the write-capable persona names for the
/// TUI pickers, from one load: the trust check and directory fingerprint run
/// once instead of once per list.
#[cfg(feature = "subagents")]
pub(crate) fn persona_picker_lists(
    workspace: Option<&crate::paths::WorkspaceBinding>,
) -> (Vec<(String, String)>, Vec<String>) {
    let agents = match workspace {
        Some(workspace) => shared_for_workspace_binding(workspace),
        None => std::sync::Arc::new(load()),
    };
    (described_names(&agents), write_names(&agents))
}

/// [`persona_picker_lists`] rows against explicit application
/// paths, so tests can change project trust without touching process paths.
#[cfg(all(test, feature = "subagents"))]
pub(crate) fn available_described_names_for_paths_and_workspace(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
) -> Vec<(String, String)> {
    described_names(&load_for_paths_and_workspace(paths, workspace))
}

/// Persona names whose `task` children never write the workspace or other
/// shared state: not `mode: write`, with no persona memory, hooks or MCP
/// servers. `explore` is always included unless a user file redefines it as
/// anything else. Used to let such `task` calls share the tool lane.
#[cfg(feature = "subagents")]
pub(crate) fn read_only_persona_names_for_workspace(
    workspace: Option<&crate::paths::WorkspaceBinding>,
) -> std::collections::HashSet<String> {
    let agents = match workspace {
        Some(workspace) => shared_for_workspace_binding(workspace),
        None => std::sync::Arc::new(load()),
    };
    let mut names: std::collections::HashSet<String> = agents
        .iter()
        .filter(|(_, definition)| {
            let mcp = {
                #[cfg(feature = "mcp")]
                {
                    definition.mcp_servers.is_some()
                }
                #[cfg(not(feature = "mcp"))]
                {
                    false
                }
            };
            definition.mode.as_deref() != Some("write")
                && definition.extras.memory.is_none()
                && definition.extras.hooks.is_none()
                && !mcp
        })
        .map(|(name, _)| name.clone())
        .collect();
    if !agents.contains_key("explore") {
        names.insert("explore".to_owned());
    }
    names
}

#[cfg(feature = "subagents")]
fn write_names(agents: &HashMap<String, AgentDefinition>) -> Vec<String> {
    let mut names: Vec<String> = agents
        .iter()
        .filter(|(_, definition)| definition.mode.as_deref() == Some("write"))
        .map(|(name, _)| name.clone())
        .collect();
    names.sort_unstable();
    names
}

#[cfg(feature = "subagents")]
fn described_names(agents: &HashMap<String, AgentDefinition>) -> Vec<(String, String)> {
    let mut entries: Vec<_> = agents
        .iter()
        .map(|(name, definition)| (name.clone(), definition.one_line_description()))
        .collect();
    entries.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    entries
}

#[cfg(feature = "subagents")]
/// `(name, annotation, description)` per specialist plus an optional note when
/// descriptions had to be shortened to fit the listing budget. The annotation
/// is empty for a plain persona, else `[mode: write, model: <frontmatter
/// value>]` (mini-agent-7q04e): the frontmatter strings only, never a resolved
/// secret.
pub(crate) fn available_schema_entries_for_workspace(
    workspace: Option<&crate::paths::WorkspaceBinding>,
) -> (Vec<(String, String, String)>, Option<String>) {
    let agents = match workspace {
        Some(workspace) => shared_for_workspace_binding(workspace),
        None => std::sync::Arc::new(load()),
    };
    let mut entries = agents
        .iter()
        .map(|(name, definition)| {
            let required = definition.required_tool_names();
            let suffix = if required.is_empty() {
                String::new()
            } else {
                format!(
                    " [requires installed child tools: {}]",
                    required
                        .iter()
                        .take(MAX_NOTICE_NAMES)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            (
                name.clone(),
                definition.schema_annotation(),
                definition.one_line_description(),
                suffix,
            )
        })
        .collect::<Vec<_>>();
    entries.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    let (limits, note) = fit_listing_descriptions(
        &entries
            .iter()
            .map(|entry| entry.2.chars().count())
            .collect::<Vec<_>>(),
    );
    if let Some(note) = &note {
        tracing::warn!("{note}");
    }
    let entries = entries
        .into_iter()
        .zip(limits)
        .map(|((name, annotation, description, suffix), limit)| {
            let description = match limit {
                Some(limit) if description.chars().count() > limit => {
                    let kept = description.chars().take(limit).collect::<String>();
                    format!("{}…", kept.trim_end())
                }
                Some(_) => description,
                None => "(description omitted to fit the listing budget)".to_string(),
            };
            (name, annotation, format!("{description}{suffix}"))
        })
        .collect();
    (entries, note)
}

/// Per-entry character limit for the model-facing listing (`None` = the
/// description is omitted) and, when anything was shortened or omitted, the
/// note that says how many. Each description keeps up to
/// [`MAX_LISTED_DESCRIPTION_CHARS`]; when the combined size exceeds
/// [`MAX_LISTED_DESCRIPTIONS_TOTAL_CHARS`] the shared limit shrinks (never
/// below [`MIN_LISTED_DESCRIPTION_CHARS`]) and, as a last resort, the tail of
/// the alphabetical list is omitted.
#[cfg_attr(not(feature = "subagents"), allow(dead_code))]
fn fit_listing_descriptions(lengths: &[usize]) -> (Vec<Option<usize>>, Option<String>) {
    let total_at =
        |limit: usize| -> usize { lengths.iter().map(|length| (*length).min(limit)).sum() };
    let mut limit = MAX_LISTED_DESCRIPTION_CHARS;
    while limit > MIN_LISTED_DESCRIPTION_CHARS
        && total_at(limit) > MAX_LISTED_DESCRIPTIONS_TOTAL_CHARS
    {
        limit = (limit - 20).max(MIN_LISTED_DESCRIPTION_CHARS);
    }
    let mut remaining = MAX_LISTED_DESCRIPTIONS_TOTAL_CHARS;
    let mut limits = Vec::with_capacity(lengths.len());
    for length in lengths {
        let used = (*length).min(limit);
        if used > remaining {
            limits.push(None);
        } else {
            remaining -= used;
            limits.push(Some(limit));
        }
    }
    let shortened = lengths
        .iter()
        .zip(&limits)
        .filter(|(length, limit)| limit.is_some_and(|limit| **length > limit))
        .count();
    let omitted = limits.iter().filter(|limit| limit.is_none()).count();
    let note = (shortened > 0 || omitted > 0).then(|| {
        format!(
            "{shortened} of {} specialist descriptions shortened to {limit} characters and {omitted} omitted to fit the listing budget ({MAX_LISTED_DESCRIPTIONS_TOTAL_CHARS} characters combined); the full text stays in each agent file, which `read` can open",
            lengths.len()
        )
    });
    (limits, note)
}

#[cfg(any(test, feature = "subagents"))]
pub(crate) fn lookup_for_workspace(
    name: &str,
    workspace: Option<&crate::paths::WorkspaceBinding>,
) -> Option<AgentDefinition> {
    match workspace {
        Some(workspace) => shared_for_workspace_binding(workspace).get(name).cloned(),
        None => lookup(name),
    }
}

/// Whether `name` is defined only by a project persona file that is ignored
/// because the project config is not trusted. Reads no persona contents.
#[cfg(feature = "subagents")]
pub(crate) fn untrusted_project_persona_exists(
    name: &str,
    workspace: Option<&crate::paths::WorkspaceBinding>,
) -> bool {
    let (Some(workspace), true) = (workspace, valid_agent_name(name)) else {
        return false;
    };
    let Ok(paths) = crate::paths::process_paths_ref() else {
        return false;
    };
    let trusted = paths
        .with_workspace_root(workspace.root())
        .map(|paths| project_definitions_trusted(&paths, workspace))
        .unwrap_or(false);
    !trusted
        && project_agent_layers().any(|layer| {
            workspace.has_relative_regular_file(&Path::new(layer).join(format!("{name}.md")))
        })
}

/// Describe the highest-precedence file that may define `name` without
/// reading or parsing any persona contents. Permission prompts use this before
/// a task delegation is authorized; full definition loading happens only
/// after approval.
#[cfg(feature = "subagents")]
pub(crate) fn source_hint_for_workspace(
    name: &str,
    workspace: Option<&crate::paths::WorkspaceBinding>,
) -> String {
    let paths =
        crate::paths::process_paths_ref().expect("startup must initialize application paths");
    if !valid_agent_name(name) {
        return "unresolved agent type".to_string();
    }
    if let Some(workspace) = workspace {
        let trusted = paths
            .with_workspace_root(workspace.root())
            .map(|paths| project_definitions_trusted(&paths, workspace))
            .unwrap_or(false);
        if trusted {
            for layer in project_agent_layers().rev() {
                let relative = Path::new(layer).join(format!("{name}.md"));
                if workspace.has_relative_regular_file(&relative) {
                    return format!(
                        "trusted project override {}",
                        workspace.root().join(relative).display()
                    );
                }
            }
        }
    }
    let user_path = paths.agents_dir().join(format!("{name}.md"));
    if user_path.is_file() {
        return format!("user-global configuration {}", user_path.display());
    }
    if EMBEDDED.get_file(format!("{name}.md")).is_some() {
        return "compiled-in default".to_string();
    }
    "unresolved agent type".to_string()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn schema_annotation_shows_pinned_model_and_write_mode_only() {
        let plain = parse_for_test("plain", "---\ndescription: Reads code.\n---\nBody.");
        assert_eq!(plain.schema_annotation(), "");
        let pinned = parse_for_test("pinned", "---\nmodel: fast\nmode: write\n---\nBody.");
        assert_eq!(pinned.schema_annotation(), " [mode: write, model: fast]");
        let model_only = parse_for_test("m", "---\nmodel: vendor/raw-id\n---\nBody.");
        assert_eq!(model_only.schema_annotation(), " [model: vendor/raw-id]");
        let design = parse_for_test("d", "---\nmode: design\n---\nBody.");
        assert_eq!(design.schema_annotation(), "");
    }

    fn isolated_paths(root: &Path) -> crate::paths::AppPaths {
        crate::paths::AppPaths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            local_data_dir: root.join("local"),
            state_dir: root.join("state"),
            cache_dir: root.join("cache"),
            credentials_dir: root.join("credentials"),
            project_dir: Some(root.join(".mini-agent")),
        }
    }

    // Exact Tools-section excerpt from code-indexer 0.1.6's
    // agents/code-indexer-subcall.md; this is an executable requirement,
    // not an incidental use of the words Bash, Agent, or code-indexer.
    pub(crate) const INDEXER_CLI_PERSONA: &str = "# Code Indexer Exploration Agent\n\n\
        ## Tools\n\nAll queries use a single CLI script:\n\n```bash\n\
        CLI=\".claude/code-indexer_state/code_indexer_cli.py\"\n\
        python3 $CLI batch --commands \"search symbol_name\"\n```\n\n\
        ## Workflow\nReturn actual code extracts with file:line evidence.";

    #[test]
    fn persona_required_tools_are_explicit_bounded_and_separate_from_narrowing() {
        let explicit = parse_for_test(
            "review",
            "---\ntools: [Read]\nrequired_tools: [Read, Bash, Agent, mcp__indexer__search]\n---\nReview source.",
        );
        assert_eq!(explicit.tools, Some(vec![AgentTool::Read]));
        assert_eq!(
            explicit.required_tool_names(),
            ["read", "shell", "Agent", "mcp__indexer__search"]
        );
        assert_eq!(
            parse_for_test("indexer", INDEXER_CLI_PERSONA).required_tool_names(),
            ["shell"]
        );
        assert_eq!(
            parse_for_test("indexer", &INDEXER_CLI_PERSONA.replace('\n', "\r\n"))
                .required_tool_names(),
            ["shell"]
        );
        for body in [
            "Review Bash, Agent, and code-indexer usage. Do not run shell commands.",
            "## Examples\nAll queries use a single CLI script:\n\n```bash\nCLI=\".claude/code-indexer_state/code_indexer_cli.py\"\npython3 $CLI batch --commands x\n```",
            "## Tools\nUse Read and Grep. A CLI example is available in code-indexer docs.",
        ] {
            assert!(
                parse_for_test("review", body)
                    .required_tool_names()
                    .is_empty()
            );
        }
        for invalid in [
            "[Read, 5]",
            "true",
            "['']",
            "['bad name']",
            "['Read\nBash']",
        ] {
            assert!(
                normalize_agent_definition(
                    "review".into(),
                    format!("---\nrequired_tools: {invalid}\n---\nBODY")
                )
                .is_err(),
                "{invalid}"
            );
        }
    }

    fn uncached_loads() -> usize {
        UNCACHED_LOADS.with(std::cell::Cell::get)
    }

    /// Overwrite `path` in place (same inode, no truncation) with `content`.
    fn rewrite_in_place(path: &Path, content: &str) {
        use std::io::{Seek, Write};
        let before = std::fs::metadata(path).unwrap().len();
        assert_eq!(before, content.len() as u64, "edit must keep the size");
        let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.seek(std::io::SeekFrom::Start(0)).unwrap();
        file.write_all(content.as_bytes()).unwrap();
        file.sync_all().unwrap();
    }

    #[test]
    fn persona_cache_reuses_unchanged_layers_and_reloads_on_edit_or_trust_change() {
        let fixture = crate::tests::OwnedTestDirectory::new("persona-cache");
        let root = fixture.path();
        let paths = isolated_paths(root);
        crate::paths::prepare_storage_roots(&paths).unwrap();
        std::fs::create_dir_all(paths.agents_dir()).unwrap();
        let user = paths.agents_dir().join("helper.md");
        std::fs::write(&user, "user helper alpha").unwrap();
        let project = root.join(".mini-agent/agents/editor.md");
        std::fs::create_dir_all(project.parent().unwrap()).unwrap();
        std::fs::write(&project, "---\nmode: write\n---\nproject editor").unwrap();
        let config = paths.project_config_file().unwrap();
        std::fs::write(&config, "default_prompt = \"code\"\n").unwrap();
        crate::config::load::trust_project_config(&config, &paths.project_config_trust_file())
            .unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(root).unwrap();

        // Two delegations with unchanged files parse once.
        let start = uncached_loads();
        let first = load_for_paths_and_workspace(&paths, &workspace);
        let second = load_for_paths_and_workspace(&paths, &workspace);
        assert_eq!(
            uncached_loads(),
            start + 1,
            "unchanged layers must not reparse"
        );
        assert!(std::sync::Arc::ptr_eq(&first, &second));
        assert_eq!(first["editor"].mode.as_deref(), Some("write"));

        // A same-size in-place edit of a project persona invalidates.
        rewrite_in_place(&project, "---\nmode: reads\n---\nproject editor");
        let edited = load_for_paths_and_workspace(&paths, &workspace);
        assert_eq!(uncached_loads(), start + 2);
        assert_eq!(edited["editor"].mode.as_deref(), Some("reads"));
        load_for_paths_and_workspace(&paths, &workspace);
        assert_eq!(uncached_loads(), start + 2);

        // So does a same-size in-place edit of a user-global persona.
        rewrite_in_place(&user, "user helper omega");
        let user_edited = load_for_paths_and_workspace(&paths, &workspace);
        assert_eq!(uncached_loads(), start + 3);
        assert_eq!(user_edited["helper"].prompt, "user helper omega");

        // Adding a persona file invalidates.
        std::fs::write(root.join(".mini-agent/agents/added.md"), "added").unwrap();
        assert!(load_for_paths_and_workspace(&paths, &workspace).contains_key("added"));
        assert_eq!(uncached_loads(), start + 4);

        // Trust revocation (the trusted config bytes change) invalidates and
        // drops every project persona; nothing project-owned stays cached.
        std::fs::write(&config, "default_prompt = \"review\"\n").unwrap();
        let revoked = load_for_paths_and_workspace(&paths, &workspace);
        assert_eq!(uncached_loads(), start + 5);
        assert!(!revoked.contains_key("editor"));
        assert!(!revoked.contains_key("added"));
        assert_eq!(revoked["helper"].prompt, "user helper omega");
    }

    #[cfg(unix)]
    #[test]
    fn persona_cache_reloads_when_a_layer_component_becomes_a_link() {
        let fixture = crate::tests::OwnedTestDirectory::new("persona-cache-link");
        let root = fixture.path();
        let paths = isolated_paths(root);
        crate::paths::prepare_storage_roots(&paths).unwrap();
        std::fs::create_dir_all(root.join(".claude/agents")).unwrap();
        std::fs::write(root.join(".claude/agents/linked.md"), "linked persona").unwrap();
        std::fs::create_dir_all(root.join(".mini-agent")).unwrap();
        let config = paths.project_config_file().unwrap();
        std::fs::write(&config, "default_prompt = \"code\"\n").unwrap();
        crate::config::load::trust_project_config(&config, &paths.project_config_trust_file())
            .unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(root).unwrap();
        assert!(load_for_paths_and_workspace(&paths, &workspace).contains_key("linked"));
        // Same directory inode and entries, now reached through a link: the
        // checked loader refuses it, so the cache must not serve it.
        std::fs::rename(root.join(".claude"), root.join("moved")).unwrap();
        std::os::unix::fs::symlink(root.join("moved"), root.join(".claude")).unwrap();
        assert!(!load_for_paths_and_workspace(&paths, &workspace).contains_key("linked"));
    }

    #[cfg(unix)]
    #[test]
    fn claude_user_agents_layer_is_opt_in_and_below_the_mini_agent_user_dir() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                CLAUDE_USER_AGENTS_OVERRIDE.with(|cell| cell.set(None));
            }
        }
        let _reset = Reset;
        let fixture = crate::tests::OwnedTestDirectory::new("claude-user-agents");
        let root = fixture.path();
        let paths = isolated_paths(root);
        crate::paths::prepare_storage_roots(&paths).unwrap();
        let home = root.join("home");
        let _home = crate::paths::ScopedTestHome::set(&home);
        std::fs::create_dir_all(home.join(".claude/agents")).unwrap();
        std::fs::create_dir_all(paths.agents_dir()).unwrap();
        std::fs::write(home.join(".claude/agents/personal.md"), "personal persona").unwrap();
        std::fs::write(home.join(".claude/agents/shared.md"), "claude home shared").unwrap();
        std::fs::write(paths.agents_dir().join("shared.md"), "mini-agent shared").unwrap();
        // Invalid file: reported, never loaded.
        std::fs::write(
            home.join(".claude/agents/broken.md"),
            "---\nmode: BAD\n---\nbody",
        )
        .unwrap();
        // Over-long description and a different name still load.
        std::fs::write(
            home.join(".claude/agents/verbose.md"),
            format!(
                "---\nname: Verbose\ndescription: {}\n---\nbody",
                "y".repeat(500)
            ),
        )
        .unwrap();

        // Default closed.
        let closed = load_base(&paths);
        assert!(!closed.contains_key("personal"));

        CLAUDE_USER_AGENTS_OVERRIDE.with(|cell| cell.set(Some(true)));
        let open = load_base(&paths);
        assert_eq!(open["personal"].prompt, "personal persona");
        assert_eq!(open["personal"].source, AgentDefinitionSource::UserGlobal);
        assert_eq!(open["shared"].prompt, "mini-agent shared");
        assert!(!open.contains_key("broken"));
        assert!(open.contains_key("verbose"));

        // Edits are seen through the cached loader (the stamp covers the layer).
        let workspace = crate::paths::WorkspaceBinding::capture(root).unwrap();
        let first = load_for_paths_and_workspace(&paths, &workspace);
        assert!(first.contains_key("personal"));
        std::fs::remove_file(home.join(".claude/agents/personal.md")).unwrap();
        let second = load_for_paths_and_workspace(&paths, &workspace);
        assert!(!second.contains_key("personal"));
        CLAUDE_USER_AGENTS_OVERRIDE.with(|cell| cell.set(Some(false)));
        assert!(!load_for_paths_and_workspace(&paths, &workspace).contains_key("verbose"));
    }

    #[test]
    fn claude_project_agents_false_skips_only_the_claude_layer() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                CLAUDE_PROJECT_AGENTS_OVERRIDE.with(|cell| cell.set(None));
            }
        }
        let _reset = Reset;
        let fixture = crate::tests::OwnedTestDirectory::new("claude-agents-off");
        let root = fixture.path();
        let paths = isolated_paths(root);
        crate::paths::prepare_storage_roots(&paths).unwrap();
        std::fs::create_dir_all(paths.agents_dir()).unwrap();
        std::fs::write(paths.agents_dir().join("review.md"), "user-global fallback").unwrap();
        for layer in PROJECT_AGENT_LAYERS {
            std::fs::create_dir_all(root.join(layer)).unwrap();
            std::fs::write(
                root.join(layer).join("review.md"),
                format!("persona {layer}"),
            )
            .unwrap();
        }
        std::fs::write(root.join(".claude/agents/claude-only.md"), "Claude persona").unwrap();
        std::fs::write(root.join(".mini-agent/agents/mini-only.md"), "mini persona").unwrap();
        // A Claude Code definition with a long description and a different name.
        std::fs::write(
            root.join(".claude/agents/long.md"),
            format!(
                "---\nname: Long Reviewer\ndescription: {}\n---\nbody",
                "x".repeat(400)
            ),
        )
        .unwrap();
        let config = paths.project_config_file().unwrap();
        std::fs::write(&config, "default_prompt = \"code\"\n").unwrap();
        crate::config::load::trust_project_config(&config, &paths.project_config_trust_file())
            .unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(root).unwrap();

        CLAUDE_PROJECT_AGENTS_OVERRIDE.with(|cell| cell.set(Some(true)));
        let with_claude = load_for_paths_and_workspace(&paths, &workspace);
        assert!(with_claude.contains_key("claude-only"));
        let long = &with_claude["long"];
        // A long Claude Code description is kept whole, not cut at 160.
        assert_eq!(long.one_line_description().chars().count(), 400);
        let notice = long.result_notice("long").unwrap();
        assert!(!notice.contains("description shortened"), "{notice}");
        assert!(notice.contains("differs from the file name"), "{notice}");

        CLAUDE_PROJECT_AGENTS_OVERRIDE.with(|cell| cell.set(Some(false)));
        let without = load_for_paths_and_workspace(&paths, &workspace);
        assert!(!without.contains_key("claude-only"));
        assert!(without.contains_key("mini-only"));
        assert!(
            without["review"]
                .prompt
                .starts_with("persona .mini-agent/agents")
        );
        assert_eq!(
            project_agent_layers().collect::<Vec<_>>(),
            [".mini-agent/agents"]
        );
        std::fs::remove_file(root.join(".mini-agent/agents/review.md")).unwrap();
        let fallback = load_for_paths_and_workspace(&paths, &workspace);
        assert_eq!(
            fallback["review"].prompt, "user-global fallback",
            "the Claude layer must not be the fallback when it is disabled"
        );
    }

    #[test]
    fn project_agent_layers_require_current_trust_and_preserve_legacy_precedence() {
        let fixture = crate::tests::OwnedTestDirectory::new("project-agent-layers");
        let root = fixture.path();
        let paths = isolated_paths(root);
        crate::paths::prepare_storage_roots(&paths).unwrap();
        std::fs::create_dir_all(paths.agents_dir()).unwrap();
        std::fs::write(paths.agents_dir().join("review.md"), "user-global fallback").unwrap();
        for layer in PROJECT_AGENT_LAYERS {
            std::fs::create_dir_all(root.join(layer)).unwrap();
            std::fs::write(
                root.join(layer).join("review.md"),
                format!("persona {layer}"),
            )
            .unwrap();
        }
        std::fs::write(root.join(".claude/agents/claude-only.md"), "Claude persona").unwrap();
        std::fs::write(root.join(".mini-agent/agents/mini-only.md"), "mini persona").unwrap();
        std::fs::write(
            root.join(".mini-agent/agents/.notes.md"),
            "legacy shared notes",
        )
        .unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(root).unwrap();
        let untrusted = load_for_paths_and_workspace(&paths, &workspace);
        assert_eq!(untrusted["review"].prompt, "user-global fallback");
        assert!(!untrusted.contains_key("claude-only"));
        assert!(!untrusted.contains_key("mini-only"));
        std::fs::create_dir_all(root.join(".mini-agent")).unwrap();
        let config = paths.project_config_file().unwrap();
        std::fs::write(&config, "default_prompt = \"code\"\n").unwrap();
        crate::config::load::trust_project_config(&config, &paths.project_config_trust_file())
            .unwrap();
        let trusted = load_for_paths_and_workspace(&paths, &workspace);
        assert!(
            trusted["review"]
                .prompt
                .starts_with("persona .mini-agent/agents")
        );
        assert_eq!(
            trusted["review"].project_override_path("review"),
            Some(root.join(".mini-agent/agents/review.md"))
        );
        for name in ["claude-only", "mini-only", "review"] {
            assert!(trusted[name].prompt.ends_with("legacy shared notes"));
        }
        std::fs::remove_file(root.join(".mini-agent/agents/review.md")).unwrap();
        let next = load_for_paths_and_workspace(&paths, &workspace);
        assert!(next["review"].prompt.starts_with("persona .claude/agents"));
        std::fs::write(
            root.join(".mini-agent/agents/review.md"),
            "---\nmode: BAD\n---\ninvalid",
        )
        .unwrap();
        let fallback = load_for_paths_and_workspace(&paths, &workspace);
        assert!(
            fallback["review"]
                .prompt
                .starts_with("persona .claude/agents")
        );
        assert!(
            fallback["review"]
                .result_notice("review")
                .unwrap()
                .contains("definition ignored")
        );
        // Trust remains bound to exactly the original config bytes.
        std::fs::write(&config, "default_prompt = \"review\"\n").unwrap();
        assert_eq!(
            load_for_paths_and_workspace(&paths, &workspace)["review"].prompt,
            "user-global fallback"
        );
    }

    #[test]
    fn imported_agent_tools_keep_persona_with_a_bounded_visible_notice() {
        let definition = parse_for_test(
            "review",
            "---\nname: review\ntools: [Read, Edit, Bash, Read, Glob, Write]\n---\nPERSONA",
        );
        assert_eq!(definition.prompt, "PERSONA");
        assert_eq!(
            definition.tools,
            Some(vec![AgentTool::Read, AgentTool::FindFiles])
        );
        let entry = definition.list_entry("review");
        assert!(entry.contains("Edit, Bash, Write ignored"), "{entry}");
        assert!(
            definition
                .result_notice("review")
                .unwrap()
                .contains("subagents are read-only")
        );
        let all_ignored = parse_for_test(
            "review",
            "---\ntools: [Bash, Edit, Write, Task, Fetch, mcp_tool]\n---\nPERSONA",
        );
        assert_eq!(all_ignored.tools, Some(Vec::new()));
        let many = (0..MAX_DECLARED_TOOLS)
            .map(|n| format!("{n:03}{}", "x".repeat(61)))
            .collect::<Vec<_>>()
            .join(", ");
        let many = parse_for_test("review", &format!("---\ntools: {many}\n---\nPERSONA"));
        let notice = many.list_entry("review");
        assert!(notice.contains("and 120 more"));
        assert!(!notice.contains("008xxxxxxxx"));
        assert!(notice.len() < 700);
        assert_eq!(notice.lines().count(), 1);
        for invalid in [
            "[Read, 123]".to_string(),
            "Read,,Write".to_string(),
            format!("[{}]", "X".repeat(65)),
            format!("[{}]", vec!["Read"; 129].join(",")),
            "[\"Bash\\nWrite\"]".to_string(),
            "[工具]".to_string(),
        ] {
            assert!(
                normalize_agent_definition(
                    "review".into(),
                    format!("---\ntools: {invalid}\n---\nBODY")
                )
                .is_err(),
                "{invalid}"
            );
        }
        #[cfg(not(feature = "js"))]
        assert_eq!(
            parse_for_test("review", "---\ntools: [JavaScript]\n---\nBODY").tools,
            Some(vec![])
        );
    }

    #[test]
    fn project_agent_layer_over_file_limit_degrades_with_notice() {
        let fixture = crate::tests::OwnedTestDirectory::new("project-agent-layer-limits");
        let root = fixture.path();
        let paths = isolated_paths(root);
        crate::paths::prepare_storage_roots(&paths).unwrap();
        std::fs::create_dir_all(root.join(".claude/agents")).unwrap();
        std::fs::write(root.join(".claude/agents/review.md"), "valid lower layer").unwrap();
        std::fs::create_dir_all(root.join(".mini-agent/agents")).unwrap();
        for n in 0..=MAX_PROJECT_AGENT_FILES {
            std::fs::write(
                root.join(".mini-agent/agents")
                    .join(format!("agent-{n}.md")),
                "BODY",
            )
            .unwrap();
        }
        std::fs::create_dir_all(root.join(".mini-agent")).unwrap();
        let config = paths.project_config_file().unwrap();
        std::fs::write(&config, "default_prompt = \"code\"\n").unwrap();
        crate::config::load::trust_project_config(&config, &paths.project_config_trust_file())
            .unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(root).unwrap();
        let resolved = load_for_paths_and_workspace(&paths, &workspace);
        assert_eq!(resolved["review"].prompt, "valid lower layer");
        // The first 128 files (sorted) load; the rest are named in a notice.
        let loaded = resolved
            .keys()
            .filter(|name| name.starts_with("agent-"))
            .count();
        assert_eq!(loaded, MAX_PROJECT_AGENT_FILES);
        let notice = resolved["review"].result_notice("review").unwrap();
        assert!(notice.contains("has more than 128 files"), "{notice}");
        assert!(notice.contains("skipped agent-"), "{notice}");
        assert!(
            workspace
                .read_relative_definition_layer(Path::new(".claude/agents"), "md", 8, 0, 1)
                .is_err()
        );
        let bounded = workspace
            .read_relative_definition_layer(Path::new(".claude/agents"), "md", 8, 1, 1)
            .unwrap();
        assert!(bounded[0].1.as_ref().unwrap_err().contains("8-byte limit"));
    }

    #[cfg(unix)]
    #[test]
    fn project_agent_layers_never_follow_private_file_or_directory_links() {
        use std::os::unix::fs::symlink;
        let fixture = crate::tests::OwnedTestDirectory::new("project-agent-layer-links");
        let root = fixture.path();
        let paths = isolated_paths(root);
        crate::paths::prepare_storage_roots(&paths).unwrap();
        std::fs::create_dir_all(root.join(".claude/agents")).unwrap();
        std::fs::create_dir_all(root.join("private-personas")).unwrap();
        std::fs::write(root.join("private-personas/review.md"), "PRIVATE PERSONA").unwrap();
        symlink(
            root.join("private-personas/review.md"),
            root.join(".claude/agents/review.md"),
        )
        .unwrap();
        // The fork keeps project config and agents under one `.mini-agent`
        // directory, so link only the agents layer to a private directory.
        std::fs::create_dir_all(root.join(".mini-agent")).unwrap();
        symlink(
            root.join("private-personas"),
            root.join(".mini-agent/agents"),
        )
        .unwrap();
        let config = paths.project_config_file().unwrap();
        std::fs::write(&config, "default_prompt = \"code\"\n").unwrap();
        crate::config::load::trust_project_config(&config, &paths.project_config_trust_file())
            .unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(root).unwrap();
        let agents = load_for_paths_and_workspace(&paths, &workspace);
        assert!(!agents.contains_key("review"));
        assert!(!workspace.has_relative_regular_file(Path::new(".claude/agents/review.md")));
        assert!(
            workspace
                .read_relative_definition_layer(Path::new(".mini-agent/agents"), "md", 100, 10, 10)
                .is_err()
        );
        let fifo = root.join(".claude/agents/fifo.md");
        // Drop both release-channel handles: a blocking read-open would now hang.
        drop(crate::tests::process_gate::ProcessGate::new(&fifo).unwrap());
        assert!(!workspace.has_relative_regular_file(Path::new(".claude/agents/fifo.md")));
        let entries = workspace
            .read_relative_definition_layer(Path::new(".claude/agents"), "md", 100, 10, 10)
            .unwrap();
        assert!(entries.iter().all(|(_, result)| result.is_err()));
    }

    #[test]
    fn real_project_trust_binding_controls_persona_override_round_trip() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("mini-agent-persona-trust-{}", uuid::Uuid::new_v4()));
        let paths = crate::paths::AppPaths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            local_data_dir: root.join("local"),
            state_dir: root.join("state"),
            cache_dir: root.join("cache"),
            credentials_dir: root.join("credentials"),
            project_dir: Some(root.join(crate::product::PROJECT_DIRECTORY)),
        };
        crate::paths::prepare_storage_roots(&paths).unwrap();
        let agent_dir = root.join(".mini-agent/agents");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(
            agent_dir.join("rust-security-review.md"),
            "trusted project persona",
        )
        .unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(&root).unwrap();

        let untrusted = load_for_paths_and_workspace(&paths, &workspace);
        assert_ne!(
            untrusted["rust-security-review"].prompt,
            "trusted project persona"
        );

        std::fs::create_dir_all(root.join(".mini-agent")).unwrap();
        let config = paths.project_config_file().unwrap();
        std::fs::write(&config, "default_prompt = \"code\"\n").unwrap();
        crate::config::load::trust_project_config(&config, &paths.project_config_trust_file())
            .unwrap();
        let trusted = load_for_paths_and_workspace(&paths, &workspace);
        assert_eq!(
            trusted["rust-security-review"].prompt,
            "trusted project persona"
        );
        assert!(matches!(
            trusted["rust-security-review"].source,
            AgentDefinitionSource::ProjectOverride { .. }
        ));

        drop(workspace);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn herdr_is_main_only_and_respects_user_overrides() {
        let mut main = with_main_personas(HashMap::new());
        assert!(main["herdr"].prompt.contains("herdr agent start"));
        assert!(main["herdr"].prompt.contains("task_result"));
        assert!(main["herdr"].mode.is_none());
        assert!(EMBEDDED.get_file("herdr.md").is_none());
        main.insert(
            "herdr".into(),
            parse_for_test("herdr", "custom instructions"),
        );
        assert_eq!(
            with_main_personas(main)["herdr"].prompt,
            "custom instructions"
        );
    }

    #[test]
    fn embedded_personas_are_bounded_task_scoped_and_caveats_first() {
        const SHIPPED_PERSONA_TOKEN_BUDGET: u64 = 2_000;

        for (name, prompt) in crate::context::load_embedded_files(&EMBEDDED, "md") {
            let estimated = crate::session::Session::estimate_tokens(&prompt);
            assert!(
                estimated <= SHIPPED_PERSONA_TOKEN_BUDGET,
                "embedded persona {name} costs about {estimated} tokens"
            );
            let caveats = prompt
                .find("## Caveats first")
                .unwrap_or_else(|| panic!("embedded persona {name} must lead with caveats"));
            assert!(
                caveats < 1_000,
                "embedded persona {name} buries caveats after {caveats} bytes"
            );
            assert!(
                prompt.contains("delegated objective"),
                "embedded persona {name} must keep its checklist task-scoped"
            );
        }
    }

    #[test]
    fn custom_agent_frontmatter_is_validated_and_not_injected() {
        let normalized = normalize_agent_definition(
            "review".into(),
            "---\nname: review\ndescription: metadata only\n---\n\nTrusted body\n".into(),
        )
        .unwrap();
        assert_eq!(normalized.0, "review");
        assert_eq!(normalized.1, "Trusted body\n");
        assert_eq!(normalized.2.description.as_deref(), Some("metadata only"));
        assert!(normalize_agent_definition("README".into(), "body".into()).is_err());
        // A differing frontmatter name no longer drops the persona.
        let mismatched =
            normalize_agent_definition("review".into(), "---\nname: different\n---\nbody".into())
                .unwrap();
        assert_eq!(mismatched.0, "review");
        assert_eq!(mismatched.2.compat_notices.len(), 1);
        assert!(
            normalize_agent_definition("review".into(), "---\nmode: BAD\n---\nbody".into())
                .is_err()
        );
        assert!(
            normalize_agent_definition("review".into(), "---\ninvalid: [\n---\nbody".into())
                .is_err()
        );
        assert!(normalize_agent_definition("review".into(), "---".into()).is_err());
        assert!(normalize_agent_definition("review".into(), " \r\n".into()).is_err());
        assert_eq!(
            normalize_agent_definition(
                "review".into(),
                "\u{feff}---\nname: review\n---\nbody".into()
            )
            .unwrap()
            .1,
            "body"
        );
        let with_mode = normalize_agent_definition(
            "review".into(),
            "---\nname: review\nmode: review-security\n---\nbody".into(),
        )
        .unwrap();
        assert_eq!(with_mode.2.mode.as_deref(), Some("review-security"));
        assert!(
            normalize_agent_definition(
                "review".into(),
                "---\nname: review\nmode: ../../escape\n---\nbody".into(),
            )
            .is_err()
        );

        let configured = normalize_agent_definition(
            "review".into(),
            "---\nname: review\ndescription: Focused review\ntools: Read, Grep, Glob\nmodel: fast\nturn_budget: medium\nfuture-key: ignored\n---\nbody".into(),
        )
        .unwrap();
        assert_eq!(configured.2.description.as_deref(), Some("Focused review"));
        assert_eq!(
            configured.2.tools,
            Some(vec![AgentTool::Read, AgentTool::Grep, AgentTool::FindFiles])
        );
        assert_eq!(configured.2.model.as_deref(), Some("fast"));
        assert_eq!(configured.2.turn_budget, Some(AgentTurnBudget::Medium));
        assert_eq!(configured.2.unknown_keys, vec!["future-key"]);
        #[cfg(feature = "skills")]
        assert_eq!(
            normalize_agent_definition(
                "review".into(),
                "---\nname: review\ntools: SkillsSearch\n---\nbody".into(),
            )
            .unwrap()
            .2
            .tools,
            Some(vec![AgentTool::SkillsSearch])
        );
        #[cfg(feature = "js")]
        assert_eq!(
            normalize_agent_definition(
                "review".into(),
                "---\nname: review\ntools: JavaScript\n---\nbody".into(),
            )
            .unwrap()
            .2
            .tools,
            Some(vec![AgentTool::Js])
        );
        let imported = normalize_agent_definition(
            "review".into(),
            "---\nname: review\ntools: Read, Bash\n---\nbody".into(),
        )
        .unwrap();
        assert_eq!(imported.2.tools, Some(vec![AgentTool::Read]));
        assert!(
            imported
                .2
                .tool_narrowing_notice
                .unwrap()
                .contains("Bash ignored")
        );
        assert!(
            normalize_agent_definition(
                "review".into(),
                "---\nname: review\nmode: [review]\n---\nbody".into(),
            )
            .is_err()
        );
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn persona_mcp_frontmatter_is_exact_and_bounded() {
        let configured = normalize_agent_definition(
            "review".into(),
            "---\nname: review\nmcp_servers:\n  docs: [search, fetch]\n  source:\n    - grep\n---\nbody".into(),
        )
        .unwrap();
        assert_eq!(
            configured.2.mcp_servers,
            Some(std::collections::BTreeMap::from([
                (
                    "docs".to_string(),
                    vec!["search".to_string(), "fetch".to_string()]
                ),
                ("source".to_string(), vec!["grep".to_string()]),
            ]))
        );
        assert!(configured.2.unknown_keys.is_empty());
        for invalid in [
            "mcp_servers: [docs]",
            "mcp_servers:\n  docs: []",
            "mcp_servers:\n  docs: [search, search]",
        ] {
            assert!(
                normalize_agent_definition(
                    "review".into(),
                    format!("---\nname: review\n{invalid}\n---\nbody"),
                )
                .is_err(),
                "accepted invalid MCP metadata: {invalid}"
            );
        }
    }

    #[test]
    fn claude_code_camel_case_keys_map_to_limits_and_unsupported_ones_are_reported() {
        let parse = |frontmatter: &str| {
            normalize_agent_definition(
                "cc".into(),
                format!("---\nname: cc\n{frontmatter}\n---\nbody"),
            )
        };
        let parsed = parse("maxTurns: 7").unwrap().2;
        assert_eq!(parsed.run.max_turns, Some(7));
        assert!(parsed.unknown_keys.is_empty());
        assert!(parse("maxTurns: 0").is_err());
        assert!(parse("maxTurns: 3\nmax_turns: 4").is_err());

        // disallowedTools subtracts from an explicit tools list ...
        let parsed = parse("tools: Read, Grep, Glob\ndisallowedTools: Grep")
            .unwrap()
            .2;
        assert_eq!(
            parsed.tools,
            Some(vec![AgentTool::Read, AgentTool::FindFiles])
        );
        // ... and from the default set when `tools` is absent.
        let parsed = parse("disallowedTools: [Read, Glob]").unwrap().2;
        let tools = parsed.tools.expect("default set made explicit");
        assert!(tools.contains(&AgentTool::Grep) && tools.contains(&AgentTool::ListDir));
        assert!(!tools.contains(&AgentTool::Read) && !tools.contains(&AgentTool::FindFiles));
        // A write persona loses the shell it was denied, nothing else.
        let parsed = parse("mode: write\ndisallowedTools: Bash").unwrap().2;
        let tools = parsed.tools.unwrap();
        assert!(tools.contains(&AgentTool::Write) && !tools.contains(&AgentTool::Shell));
        // Denying a tool the child never had changes nothing; web stays opt-in.
        assert_eq!(parse("disallowedTools: WebFetch").unwrap().2.tools, None);
        // Names that are not child tools are reported, not silently dropped.
        let parsed = parse("tools: Read\ndisallowedTools: mcp__x__y").unwrap().2;
        assert!(
            parsed
                .compat_notices
                .iter()
                .any(|notice| notice.contains("disallowedTools mcp__x__y not applied")),
            "{:?}",
            parsed.compat_notices
        );
        // Denying the shell also drops the read-only-shell opt-in.
        let parsed = parse("tools: Read, Bash\ndisallowedTools: Bash").unwrap().2;
        assert!(!parsed.run.read_only_shell);
        assert_eq!(parsed.tools, Some(vec![AgentTool::Read]));

        let parsed =
            parse("skills: [a]\npermissionMode: acceptEdits\nbackground: true\nmemory: user")
                .unwrap()
                .2;
        assert!(parsed.unknown_keys.is_empty());
        assert_eq!(parsed.skills, vec!["a".to_string()]);
        // permissionMode is still reported; background and memory are parsed.
        assert!(
            parsed
                .compat_notices
                .iter()
                .any(|notice| notice.contains("permissionMode not applied")),
            "{:?}",
            parsed.compat_notices
        );
        assert!(parsed.extras.background);
        assert_eq!(parsed.extras.memory, Some(AgentMemoryScope::User));
        assert!(
            !parsed
                .compat_notices
                .iter()
                .any(|notice| notice.contains("background") || notice.contains("memory")),
            "{:?}",
            parsed.compat_notices
        );
    }

    #[test]
    fn persona_frontmatter_can_omit_instructions_and_architecture() {
        let parse = |frontmatter: &str| {
            normalize_agent_definition("scout".into(), format!("---\n{frontmatter}\n---\nbody"))
                .unwrap()
                .2
        };
        let default = parse("name: scout");
        assert!(!default.extras.omit_instructions && !default.extras.omit_architecture);
        let omitted = parse("instructions: false\narchitecture: false");
        assert!(omitted.extras.omit_instructions && omitted.extras.omit_architecture);
        assert!(
            omitted.unknown_keys.is_empty(),
            "{:?}",
            omitted.unknown_keys
        );
        let kept = parse("instructions: true");
        assert!(!kept.extras.omit_instructions);
        let bad = parse("instructions: never");
        assert!(!bad.extras.omit_instructions);
        assert!(
            bad.compat_notices
                .iter()
                .any(|notice| notice.contains("instructions not applied")),
            "{:?}",
            bad.compat_notices
        );
    }

    #[test]
    fn persona_extras_frontmatter_validates_background_memory_and_hooks() {
        let parse = |frontmatter: &str| {
            normalize_agent_definition("cc".into(), format!("---\n{frontmatter}\n---\nbody"))
                .unwrap()
                .2
        };
        let bad = parse("background: sometimes\nmemory: everywhere");
        assert!(!bad.extras.background && bad.extras.memory.is_none());
        assert_eq!(bad.compat_notices.len(), 2, "{:?}", bad.compat_notices);
        for scope in ["user", "project", "local"] {
            assert_eq!(
                parse(&format!("memory: {scope}"))
                    .extras
                    .memory
                    .map(AgentMemoryScope::as_str),
                Some(scope)
            );
        }
        let not_a_map = parse("hooks: nope");
        assert!(not_a_map.extras.hooks.is_none());
        assert!(
            not_a_map
                .compat_notices
                .iter()
                .any(|n| n.contains("hooks not applied")),
            "{:?}",
            not_a_map.compat_notices
        );
        #[cfg(feature = "hooks")]
        {
            let hooked = parse(
                "hooks:\n  PreToolUse:\n    - matcher: Bash\n      hooks:\n        - type: command\n          command: echo hi",
            );
            assert!(hooked.extras.hooks.is_some(), "{:?}", hooked.compat_notices);
            #[cfg(feature = "subagents")]
            {
                assert!(
                    !hooked.compat_notices.iter().any(|n| n.contains("hooks")),
                    "{:?}",
                    hooked.compat_notices
                );
                let dropped = parse(
                    "hooks:\n  PostToolUse:\n    - matcher: Edit\n      hooks:\n        - type: command\n          command: lint\n  Stop:\n    - hooks:\n        - type: command\n          command: done\n  PreToolUse:\n    - matcher: Bash\n      hooks:\n        - type: prompt\n          prompt: is this safe?\n        - type: command\n          command: guard",
                );
                let notices = dropped.compat_notices.join("\n");
                assert!(
                    notices.contains("PostToolUse is not supported"),
                    "{notices}"
                );
                assert!(notices.contains("Stop is not supported"), "{notices}");
                assert!(notices.contains("PreToolUse prompt handler"), "{notices}");
                assert!(
                    !notices.contains("PreToolUse is not supported"),
                    "{notices}"
                );
            }
        }
    }

    #[test]
    fn persona_skills_frontmatter_accepts_lists_and_strings_and_reports_invalid_names() {
        let parse = |frontmatter: &str| {
            normalize_agent_definition("cc".into(), format!("---\n{frontmatter}\n---\nbody"))
                .unwrap()
                .2
        };
        assert_eq!(parse("skills: [a, b, a]").skills, vec!["a", "b"]);
        assert_eq!(parse("skills: a, b c").skills, vec!["a", "b", "c"]);
        let bad = parse("skills: [ok, '../etc', 'Bad Name']");
        assert_eq!(bad.skills, vec!["ok"]);
        assert!(
            bad.compat_notices
                .iter()
                .any(|n| n.contains("skills not preloaded") && n.contains("../etc"))
        );
        let many = (0..20)
            .map(|i| format!("s{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let capped = parse(&format!("skills: [{many}]"));
        assert_eq!(capped.skills.len(), MAX_PERSONA_SKILLS);
        assert!(capped.compat_notices.iter().any(|n| n.contains("s19")));
        assert!(parse("name: cc").skills.is_empty());
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn claude_code_mcp_servers_reference_configured_servers_by_name() {
        let parse = |frontmatter: &str| {
            normalize_agent_definition(
                "cc".into(),
                format!("---\nname: cc\n{frontmatter}\n---\nbody"),
            )
        };
        let parsed = parse("mcpServers: [docs, source]").unwrap().2;
        assert_eq!(
            parsed.mcp_servers,
            Some(std::collections::BTreeMap::from([
                ("docs".to_string(), Vec::new()),
                ("source".to_string(), Vec::new()),
            ]))
        );
        // An inline definition is never started; it is reported.
        let parsed = parse("mcpServers:\n  - docs\n  - evil:\n      command: sh")
            .unwrap()
            .2;
        assert_eq!(
            parsed.mcp_servers.unwrap().keys().collect::<Vec<_>>(),
            vec!["docs"]
        );
        assert!(
            parsed
                .compat_notices
                .iter()
                .any(|notice| notice.contains("evil") && notice.contains("not applied"))
        );
        let parsed = parse("mcpServers:\n  docs: [search]").unwrap().2;
        assert_eq!(parsed.mcp_servers.unwrap()["docs"], vec!["search"]);
        // Same bounds as mcp_servers, and the two spellings cannot be mixed.
        assert!(parse("mcpServers: [a,b,c,d,e,f,g,h,i]").is_err());
        assert!(parse("mcpServers: [docs]\nmcp_servers:\n  docs: [x]").is_err());
        assert!(parse("mcpServers: 3").is_err());
    }

    #[test]
    fn persona_inline_images_is_a_bounded_integer_narrowing() {
        let parse = |frontmatter: &str| {
            normalize_agent_definition(
                "shots".into(),
                format!("---\nname: shots\n{frontmatter}\n---\nbody"),
            )
        };
        assert_eq!(parse("tools: Read").unwrap().2.inline_images, None);
        assert_eq!(parse("inline_images: 0").unwrap().2.inline_images, Some(0));
        assert_eq!(parse("inline_images: 3").unwrap().2.inline_images, Some(3));
        assert!(parse("inline_images: 4").unwrap_err().contains("0 to 3"));
        assert!(parse("inline_images: many").unwrap_err().contains("0 to 3"));
        assert!(parse("inline_images: 2").unwrap().2.unknown_keys.is_empty());
    }

    #[test]
    fn persona_max_turns_and_timeout_are_bounded_positive_integers() {
        let parse = |frontmatter: &str| {
            normalize_agent_definition(
                "long".into(),
                format!("---\nname: long\n{frontmatter}\n---\nbody"),
            )
        };
        assert_eq!(
            parse("tools: Read").unwrap().2.run,
            AgentRunSettings::default()
        );
        let parsed = parse("max_turns: 60\ntimeout_secs: 1800").unwrap().2;
        assert_eq!(parsed.run.max_turns, Some(60));
        assert_eq!(parsed.run.timeout_secs, Some(1800));
        assert!(parsed.unknown_keys.is_empty());
        assert!(parse("max_turns: 0").unwrap_err().contains("max_turns"));
        assert!(parse("max_turns: lots").unwrap_err().contains("max_turns"));
        assert!(
            parse("timeout_secs: 86401")
                .unwrap_err()
                .contains("timeout_secs")
        );
        // A read persona naming Bash asks for the opt-in read-only shell
        // without gaining a shell entry in its tool narrowing.
        let shell = parse("tools: Read, Bash").unwrap().2;
        assert!(shell.run.read_only_shell);
        assert_eq!(shell.tools, Some(vec![AgentTool::Read]));
        assert!(
            shell
                .tool_narrowing_notice
                .unwrap()
                .contains("allow_read_only_shell")
        );
        assert!(
            !parse("mode: write\ntools: Read, Bash")
                .unwrap()
                .2
                .run
                .read_only_shell
        );
        assert!(!parse("tools: Read").unwrap().2.run.read_only_shell);
        assert!(parse("contract: none").unwrap().2.run.free_form);
        assert!(!parse("contract: sections").unwrap().2.run.free_form);
        assert!(!parse("tools: Read").unwrap().2.run.free_form);
        assert!(parse("contract: loose").unwrap_err().contains("contract"));
    }

    #[test]
    fn persona_isolation_is_an_explicit_worktree_opt_in() {
        let parse = |frontmatter: &str| {
            normalize_agent_definition(
                "impl".into(),
                format!("---\nname: impl\nmode: write\n{frontmatter}\n---\nbody"),
            )
        };

        assert!(!parse("tools: Read").unwrap().2.isolation_worktree);
        assert!(parse("isolation: worktree").unwrap().2.isolation_worktree);
        assert!(!parse("isolation: none").unwrap().2.isolation_worktree);
        // Unknown spellings fail the definition rather than silently running
        // a write child in the shared parent workspace.
        for invalid in [
            "isolation: container",
            "isolation: [worktree]",
            "isolation: true",
        ] {
            let error = parse(invalid).unwrap_err();
            assert!(error.contains("isolation must be"), "{invalid}: {error}");
        }
        let definition = parse_for_test("impl", "---\nmode: write\nisolation: worktree\n---\nbody");
        assert!(definition.isolation_worktree);
        assert!(!parse_for_test("impl", "---\nmode: write\n---\nbody").isolation_worktree);
    }

    #[test]
    fn persona_turn_budget_accepts_deprecated_effort_alias_but_not_both() {
        let parse = |frontmatter: &str| {
            normalize_agent_definition(
                "review".into(),
                format!("---\nname: review\n{frontmatter}\n---\nbody"),
            )
        };

        let current = parse("turn_budget: low").unwrap().2;
        assert_eq!(current.turn_budget, Some(AgentTurnBudget::Low));
        assert!(!current.deprecated_effort_alias);
        assert!(current.unknown_keys.is_empty());

        let legacy = parse("effort: high").unwrap().2;
        assert_eq!(legacy.turn_budget, Some(AgentTurnBudget::High));
        assert!(legacy.deprecated_effort_alias);
        assert!(legacy.unknown_keys.is_empty());

        let both = parse("turn_budget: low\neffort: low").unwrap_err();
        assert!(both.contains("both turn_budget"), "{both}");
        assert!(
            parse("turn_budget: maximal")
                .unwrap_err()
                .contains("turn_budget must be low, medium, or high")
        );
        assert!(
            parse("effort: 3")
                .unwrap_err()
                .contains("deprecated alias of turn_budget")
        );
    }

    #[test]
    fn only_trusted_project_definition_wins_and_retains_override_provenance() {
        let mut agents = HashMap::new();
        merge_definitions(
            &mut agents,
            [(
                "review".to_string(),
                "embedded".to_string(),
                AgentMetadata::default(),
            )],
            AgentDefinitionSource::Embedded,
        );
        merge_project_definitions(
            &mut agents,
            [("review".to_string(), Ok("project".to_string()))],
            PathBuf::from("/workspace/.mini-agent/agents"),
            false,
        );

        let ignored = agents.get("review").unwrap();
        assert_eq!(ignored.prompt, "embedded");
        assert_eq!(ignored.source, AgentDefinitionSource::Embedded);

        merge_project_definitions(
            &mut agents,
            [("review".to_string(), Ok("project".to_string()))],
            PathBuf::from("/workspace/.mini-agent/agents"),
            true,
        );

        let resolved = agents.remove("review").unwrap();
        assert_eq!(resolved.prompt, "project");
        assert_eq!(
            resolved.source,
            AgentDefinitionSource::ProjectOverride {
                directory: PathBuf::from("/workspace/.mini-agent/agents")
            }
        );
        assert_eq!(
            resolved.project_override_path("review"),
            Some(PathBuf::from("/workspace/.mini-agent/agents/review.md"))
        );
        assert_eq!(
            resolved.source_description("review"),
            "trusted project override /workspace/.mini-agent/agents/review.md"
        );
    }

    #[test]
    fn trusted_project_notes_append_without_replacing_personas() {
        let mut agents = HashMap::new();
        merge_definitions(
            &mut agents,
            [(
                "review".to_string(),
                "generic persona".to_string(),
                AgentMetadata::default(),
            )],
            AgentDefinitionSource::Embedded,
        );
        let directory = PathBuf::from("/workspace/.mini-agent/agents");

        merge_project_definitions(
            &mut agents,
            [(
                ".notes".to_string(),
                Ok("Repository-specific review guidance".to_string()),
            )],
            directory.clone(),
            true,
        );

        let definition = agents.get("review").unwrap();
        assert!(definition.prompt.starts_with("generic persona"));
        assert!(definition.prompt.contains("## Project notes"));
        assert!(
            definition
                .prompt
                .ends_with("Repository-specific review guidance")
        );
        assert_eq!(definition.source, AgentDefinitionSource::Embedded);
        assert_eq!(
            definition.source_description("review"),
            "compiled-in default with trusted project notes /workspace/.mini-agent/agents/.notes.md"
        );
        assert!(
            definition
                .result_notice("review")
                .unwrap()
                .contains("[specialist notes: trusted project file")
        );

        let original = definition.prompt.clone();
        merge_project_definitions(
            &mut agents,
            [(
                ".notes".to_string(),
                Ok("untrusted replacement".to_string()),
            )],
            directory,
            false,
        );
        assert_eq!(agents["review"].prompt, original);
    }

    #[test]
    fn oversized_project_notes_are_ignored_with_a_visible_notice() {
        let mut agents = HashMap::new();
        merge_definitions(
            &mut agents,
            [(
                "review".to_string(),
                "generic persona".to_string(),
                AgentMetadata::default(),
            )],
            AgentDefinitionSource::Embedded,
        );
        merge_project_definitions(
            &mut agents,
            [(
                ".notes".to_string(),
                Ok("x".repeat(MAX_PROJECT_NOTES_BYTES + 1)),
            )],
            PathBuf::from("/workspace/.mini-agent/agents"),
            true,
        );

        let definition = &agents["review"];
        assert_eq!(definition.prompt, "generic persona");
        assert!(definition.project_notes_path.is_none());
        assert!(
            definition
                .result_notice("review")
                .unwrap()
                .contains("specialist notes ignored")
        );
    }

    #[test]
    fn permission_source_descriptions_cover_non_project_layers() {
        let embedded = AgentDefinition {
            skills: Vec::new(),
            extras: AgentExtras::default(),
            prompt: "embedded".into(),
            mode: None,
            description: None,
            tools: None,
            required_tools: Vec::new(),
            model: None,
            turn_budget: None,
            #[cfg(feature = "mcp")]
            mcp_servers: None,
            isolation_worktree: false,
            inline_images: None,
            run: AgentRunSettings::default(),
            source: AgentDefinitionSource::Embedded,
            project_notes_path: None,
            ignored_definition_notices: Vec::new(),
        };
        let user = AgentDefinition {
            skills: Vec::new(),
            extras: AgentExtras::default(),
            prompt: "user".into(),
            mode: None,
            description: None,
            tools: None,
            required_tools: Vec::new(),
            model: None,
            turn_budget: None,
            #[cfg(feature = "mcp")]
            mcp_servers: None,
            isolation_worktree: false,
            inline_images: None,
            run: AgentRunSettings::default(),
            source: AgentDefinitionSource::UserGlobal,
            project_notes_path: None,
            ignored_definition_notices: Vec::new(),
        };

        assert_eq!(embedded.source_description("review"), "compiled-in default");
        assert_eq!(
            user.source_description("review"),
            "user-global configuration"
        );
        let long = AgentDefinition {
            skills: Vec::new(),
            extras: AgentExtras::default(),
            prompt: format!("You are a specialist with {}", "detail ".repeat(80)),
            mode: None,
            description: None,
            tools: None,
            required_tools: Vec::new(),
            model: None,
            turn_budget: None,
            #[cfg(feature = "mcp")]
            mcp_servers: None,
            isolation_worktree: false,
            inline_images: None,
            run: AgentRunSettings::default(),
            source: AgentDefinitionSource::Embedded,
            project_notes_path: None,
            ignored_definition_notices: Vec::new(),
        };
        let description = long.one_line_description();
        assert!(description.ends_with('…'));
        assert!(description.chars().count() <= MAX_DERIVED_DESCRIPTION_CHARS + 1);
    }

    #[cfg(feature = "subagents")]
    #[test]
    fn listing_keeps_a_large_description_per_agent_and_counts_what_it_shortens() {
        // Few agents: nothing is shortened below 1000 characters, no note.
        let (limits, note) = fit_listing_descriptions(&[400, 900, 1000]);
        assert_eq!(limits, vec![Some(1000); 3]);
        assert!(note.is_none());
        // One over-long description is cut at the per-agent limit and counted.
        let (limits, note) = fit_listing_descriptions(&[4000, 50]);
        assert_eq!(limits, vec![Some(1000); 2]);
        assert!(
            note.unwrap()
                .starts_with("1 of 2 specialist descriptions shortened")
        );
        // Many agents share the combined budget: the limit shrinks, never
        // below the minimum, and what cannot fit is counted as omitted.
        let (limits, note) = fit_listing_descriptions(&[1000; 30]);
        let shared = limits[0].unwrap();
        assert!(
            (MIN_LISTED_DESCRIPTION_CHARS..1000).contains(&shared),
            "{shared}"
        );
        assert!(note.unwrap().contains("shortened"));
        let (limits, note) = fit_listing_descriptions(&[1000; 200]);
        assert_eq!(limits[0], Some(MIN_LISTED_DESCRIPTION_CHARS));
        assert!(limits.iter().any(Option::is_none));
        let note = note.unwrap();
        assert!(
            note.contains("omitted") && !note.contains(" 0 omitted"),
            "{note}"
        );
        let used = limits
            .iter()
            .flatten()
            .map(|limit| limit.min(&1000))
            .sum::<usize>();
        assert!(used <= MAX_LISTED_DESCRIPTIONS_TOTAL_CHARS);
    }

    #[test]
    fn invalid_user_definition_keeps_fallback_and_records_a_result_notice() {
        let mut agents = HashMap::new();
        merge_definitions(
            &mut agents,
            [(
                "review".to_string(),
                "embedded".to_string(),
                AgentMetadata::default(),
            )],
            AgentDefinitionSource::Embedded,
        );

        merge_external_definitions(
            &mut agents,
            [("review".to_string(), Ok("---\nmode: BAD\n---\nbody".into()))],
            Path::new("/config/agents"),
            AgentDefinitionSource::UserGlobal,
            "user",
        );

        let resolved = agents.get("review").unwrap();
        assert_eq!(resolved.prompt, "embedded");
        assert_eq!(resolved.source, AgentDefinitionSource::Embedded);
        let notice = resolved.result_notice("review").unwrap();
        assert!(notice.starts_with("[specialist source: user definition ignored:"));
        assert!(notice.contains("/config/agents/review.md"));
        assert!(notice.contains("not a valid prompt name"));
        assert!(notice.contains("using compiled-in default"));

        merge_project_definitions(
            &mut agents,
            [("review".to_string(), Ok("valid project".into()))],
            PathBuf::from("/workspace/.mini-agent/agents"),
            true,
        );
        let project = agents.get("review").unwrap();
        assert_eq!(project.prompt, "valid project");
        let project_notice = project.result_notice("review").unwrap();
        assert!(project_notice.starts_with("[specialist source: project override"));
        assert!(!project_notice.contains("definition ignored"));
    }

    #[test]
    fn unknown_frontmatter_keys_are_visible_but_do_not_drop_the_definition() {
        let mut agents = HashMap::new();
        merge_external_definitions(
            &mut agents,
            [(
                "review".to_string(),
                Ok("---\nname: review\ndescription: Explicit schema text\nfuture-option: true\n---\nbody".into()),
            )],
            Path::new("/config/agents"),
            AgentDefinitionSource::UserGlobal,
            "user",
        );

        let definition = agents.get("review").unwrap();
        assert_eq!(definition.prompt, "body");
        assert_eq!(definition.one_line_description(), "Explicit schema text");
        assert_eq!(
            definition.result_notice("review").as_deref(),
            Some("[specialist metadata: unknown frontmatter keys ignored: future-option]")
        );
    }

    #[test]
    fn unreadable_project_definition_keeps_fallback_and_records_a_result_notice() {
        let mut agents = HashMap::new();
        merge_definitions(
            &mut agents,
            [(
                "review".to_string(),
                "embedded".to_string(),
                AgentMetadata::default(),
            )],
            AgentDefinitionSource::Embedded,
        );

        merge_project_definitions(
            &mut agents,
            [("review".to_string(), Err("exceeds the 8-byte limit".into()))],
            PathBuf::from("/workspace/.mini-agent/agents"),
            true,
        );

        let resolved = agents.get("review").unwrap();
        assert_eq!(resolved.prompt, "embedded");
        let notice = resolved.result_notice("review").unwrap();
        assert!(notice.starts_with("[specialist source: project definition ignored:"));
        assert!(notice.contains("/workspace/.mini-agent/agents/review.md"));
        assert!(notice.contains("exceeds the 8-byte limit"));
        assert!(notice.contains("using compiled-in default"));
    }

    #[test]
    fn persona_digest_changes_on_edit_add_and_remove() {
        let root = std::env::temp_dir().join(format!(
            "mini-agent-persona-digest-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(root.join(".mini-agent/agents")).unwrap();
        let file = root.join(".mini-agent/agents/x.md");
        std::fs::write(&file, "one").unwrap();
        let digest = || {
            let binding = crate::paths::WorkspaceBinding::capture(&root).unwrap();
            project_persona_set(&binding).map(|set| set.digest)
        };
        let first = digest().unwrap();
        assert_eq!(digest().unwrap(), first);
        std::fs::write(&file, "two").unwrap();
        let edited = digest().unwrap();
        assert_ne!(edited, first);
        std::fs::write(root.join(".mini-agent/agents/y.md"), "y").unwrap();
        let added = digest().unwrap();
        assert_ne!(added, edited);
        std::fs::remove_file(root.join(".mini-agent/agents/y.md")).unwrap();
        assert_eq!(digest().unwrap(), edited);
        std::fs::remove_file(&file).unwrap();
        assert!(digest().is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(feature = "subagents")]
    #[test]
    fn agents_only_project_trust_is_interactive_content_bound_and_per_workspace() {
        let container = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("mini-agent-persona-trust-{}", uuid::Uuid::new_v4()));
        let root = container.join("project");
        std::fs::create_dir_all(root.join(".mini-agent/agents")).unwrap();
        let file = root.join(".mini-agent/agents/x.md");
        std::fs::write(&file, "---\nmode: write\n---\nPERSONA").unwrap();
        let paths = isolated_paths(&container);
        crate::paths::prepare_storage_roots(&paths).unwrap();
        let binding = crate::paths::WorkspaceBinding::capture(&root).unwrap();
        let names = || available_names_for_paths_and_workspace(&paths, &binding);
        let review = |interactive: bool, answer: bool| {
            crate::config::load::review_project_personas(&paths, &binding, interactive, &|_| answer)
        };

        // Untrusted: inert, and headless/ACP (interactive == false) never trust.
        assert!(!names().contains(&"x".to_string()));
        assert!(!review(false, true), "headless must never record trust");
        assert!(!names().contains(&"x".to_string()));
        // A declined prompt leaves them inert with the notice available.
        assert!(!review(true, false));
        assert!(!names().contains(&"x".to_string()));
        assert!(
            ignored_project_personas_notice(&binding)
                .unwrap()
                .contains("(x)")
        );

        // Approved interactively: the personas load.
        assert!(review(true, true));
        assert!(names().contains(&"x".to_string()));
        assert!(!review(true, true), "already trusted: no second prompt");

        // Editing voids trust.
        std::fs::write(&file, "---\nmode: write\n---\nCHANGED").unwrap();
        assert!(!names().contains(&"x".to_string()));
        // So does adding a file next to the approved one.
        assert!(review(true, true));
        assert!(names().contains(&"x".to_string()));
        std::fs::write(root.join(".mini-agent/agents/z.md"), "z").unwrap();
        assert!(!names().contains(&"x".to_string()));

        // Another workspace with identical files does not inherit trust.
        let other = container.join("other");
        std::fs::create_dir_all(other.join(".mini-agent/agents")).unwrap();
        std::fs::copy(&file, other.join(".mini-agent/agents/x.md")).unwrap();
        std::fs::copy(
            root.join(".mini-agent/agents/z.md"),
            other.join(".mini-agent/agents/z.md"),
        )
        .unwrap();
        let other_binding = crate::paths::WorkspaceBinding::capture(&other).unwrap();
        assert!(
            !available_names_for_paths_and_workspace(&paths, &other_binding)
                .contains(&"x".to_string())
        );

        drop(binding);
        drop(other_binding);
        std::fs::remove_dir_all(container).unwrap();
    }

    #[test]
    fn agents_only_project_is_inert_and_names_ignored_personas() {
        let root =
            std::env::temp_dir().join(format!("mini-agent-agents-only-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".mini-agent/agents")).unwrap();
        std::fs::write(root.join(".mini-agent/agents/x.md"), "PERSONA_BODY").unwrap();
        std::fs::write(root.join(".mini-agent/agents/not-a-persona.txt"), "n").unwrap();
        let binding = crate::paths::WorkspaceBinding::capture(&root).unwrap();

        // No config.toml: personas stay ignored (the same decision serves headless and ACP).
        assert!(lookup_for_workspace("x", Some(&binding)).is_none());
        let notice = ignored_project_personas_notice(&binding).expect("notice");
        assert!(notice.contains("(x)"), "{notice}");
        assert!(notice.contains("persona trust prompt"), "{notice}");
        assert!(!notice.contains("PERSONA_BODY"));

        let empty =
            std::env::temp_dir().join(format!("mini-agent-agents-none-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&empty).unwrap();
        let empty_binding = crate::paths::WorkspaceBinding::capture(&empty).unwrap();
        assert!(ignored_project_personas_notice(&empty_binding).is_none());

        drop(binding);
        drop(empty_binding);
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(empty).unwrap();
    }

    #[test]
    fn untrusted_workspace_definitions_are_never_resolved() {
        let container = std::env::temp_dir().join(format!(
            "mini-agent-agent-definitions-{}",
            uuid::Uuid::new_v4()
        ));
        let first = container.join("first");
        let second = container.join("second");
        for (workspace, prompt) in [(&first, "FIRST_WORKSPACE"), (&second, "SECOND_WORKSPACE")] {
            std::fs::create_dir_all(workspace.join(".mini-agent/agents")).unwrap();
            std::fs::write(workspace.join(".mini-agent/agents/review.md"), prompt).unwrap();
        }

        let first_binding = crate::paths::WorkspaceBinding::capture(&first).unwrap();
        let second_binding = crate::paths::WorkspaceBinding::capture(&second).unwrap();
        assert!(lookup_for_workspace("review", Some(&first_binding)).is_none());
        assert!(lookup_for_workspace("review", Some(&second_binding)).is_none());
        assert!(
            !available_names_for_workspace(Some(&first_binding))
                .iter()
                .any(|name| name == "review")
        );

        drop(first_binding);
        drop(second_binding);
        std::fs::remove_dir_all(container).unwrap();
    }

    #[test]
    fn embedded_specialists_respect_read_only_execution_contracts() {
        for (name, prompt) in crate::context::load_embedded_files(&EMBEDDED, "md") {
            assert!(prompt.contains("read-only"), "{name} must stay read-only");
            for repository_marker in [
                "mini-agent",
                "mini-agent",
                "Phase 6",
                "src/extras/",
                "editors/vscode",
                "ACP stdio",
                "JsTool",
            ] {
                assert!(
                    !prompt.contains(repository_marker),
                    "embedded persona {name} contains repository-specific marker {repository_marker}"
                );
            }
            assert!(
                prompt.find("## Caveats first").unwrap()
                    < prompt.find("## Return contract").unwrap(),
                "{name} must put caveats before its deliverable"
            );
        }
    }
}
