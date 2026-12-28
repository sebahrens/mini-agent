use clap::{CommandFactory, FromArgMatches, Parser, ValueEnum};
use compact_str::CompactString;

use crate::config;
use crate::config::types::EditSystem;

/// The Windows default shell: `pwsh.exe`, then Windows PowerShell, with
/// cmd.exe only when neither is on `PATH`. Models are far more fluent in
/// PowerShell, and cmd.exe cannot run format-after-edit or `/pr`. With the
/// sandbox on, Windows PowerShell 5.1 is skipped: inside the AppContainer it
/// cannot load its core cmdlets (`Get-Location`, `Get-ChildItem`, ... are not
/// recognised), so cmd.exe is the better fallback there.
#[cfg_attr(not(windows), allow(dead_code))]
fn default_windows_shell(
    path_dirs: impl IntoIterator<Item = std::path::PathBuf>,
    is_file: impl Fn(&std::path::Path) -> bool,
    contained: bool,
) -> String {
    let dirs: Vec<_> = path_dirs.into_iter().collect();
    let candidates: &[&str] = if contained {
        &["pwsh.exe"]
    } else {
        &["pwsh.exe", "powershell.exe"]
    };
    candidates
        .iter()
        .copied()
        .find(|name| dirs.iter().any(|dir| is_file(&dir.join(name))))
        .unwrap_or("cmd.exe")
        .to_string()
}

fn default_sandbox_backend() -> String {
    if cfg!(target_os = "windows") {
        "appcontainer".to_string()
    } else if cfg!(target_os = "macos") {
        "seatbelt".to_string()
    } else {
        "bwrap".to_string()
    }
}

fn parse_choice(value: &str, choices: &[&str], what: &str) -> Result<String, String> {
    let lower = value.to_ascii_lowercase();
    if choices.contains(&lower.as_str()) {
        Ok(lower)
    } else {
        Err(format!(
            "unknown {what} '{value}' (expected one of: {})",
            choices.join(", ")
        ))
    }
}

fn parse_login_provider(value: &str) -> Result<String, String> {
    // `anthropic` is accepted so its dedicated "unavailable" message is shown.
    parse_choice(value, &["openai", "copilot", "anthropic"], "provider")
}

fn parse_logout_provider(value: &str) -> Result<String, String> {
    parse_choice(value, &["openai", "copilot"], "provider")
}

fn parse_log_level(value: &str) -> Result<String, String> {
    parse_choice(
        value,
        &["off", "error", "warn", "info", "debug", "trace"],
        "log level",
    )
}

/// `mini-agent hooks trust [--list|--yes]` is a subcommand spelling of
/// `--hooks-trust`. Only that exact form is rewritten, so
/// `mini-agent hooks trust the docs` stays an ordinary prompt.
#[cfg(feature = "hooks")]
fn rewrite_hooks_trust_invocation(args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    let words: Vec<Option<&str>> = args.iter().map(|arg| arg.to_str()).collect();
    if words.get(1) != Some(&Some("hooks")) || words.get(2) != Some(&Some("trust")) {
        return args;
    }
    let mode = match &words[3..] {
        [] => "ask",
        [Some("--list")] => "list",
        [Some("--yes")] => "yes",
        _ => return args,
    };
    vec![
        args[0].clone(),
        std::ffi::OsString::from(format!("--hooks-trust={mode}")),
    ]
}

/// `mini-agent trust [--list|--yes|--revoke <path>]` is a subcommand spelling
/// of `--config-trust`. Only that exact form is rewritten, so
/// `mini-agent trust the docs` stays an ordinary prompt.
fn rewrite_config_trust_invocation(args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    let words: Vec<Option<&str>> = args.iter().map(|arg| arg.to_str()).collect();
    if words.get(1) != Some(&Some("trust")) {
        return args;
    }
    let mode = match &words[2..] {
        [] => "ask".to_owned(),
        [Some("--list")] => "list".to_owned(),
        [Some("--yes")] => "yes".to_owned(),
        [Some("--revoke"), Some(path)] => format!("revoke={path}"),
        _ => return args,
    };
    vec![
        args[0].clone(),
        std::ffi::OsString::from(format!("--config-trust={mode}")),
    ]
}

#[cfg(feature = "hooks")]
fn parse_hooks_test_input(value: &str) -> Result<String, String> {
    serde_json::from_str::<serde_json::Value>(value)
        .map(|_| value.to_owned())
        .map_err(|error| format!("--hooks-test-input is not valid JSON: {error}"))
}

fn parse_system_prompt_argument(value: &str) -> Result<String, String> {
    use std::io::Read;

    let Some(path) = value.strip_prefix('@') else {
        return Ok(value.to_owned());
    };
    if path.is_empty() {
        return Err("@FILE requires a file path".to_owned());
    }
    let cap = crate::agent::builder::MAX_EXTRA_FILE_BYTES;
    let before = std::fs::metadata(path)
        .map_err(|error| format!("cannot read system prompt file {path:?}: {error}"))?;
    if !before.is_file() {
        return Err(format!("system prompt file {path:?} is not a regular file"));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Metadata can race replacement by a FIFO. Never block at open while
        // checking the descriptor's type; explicit links to regular files work.
        options.custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let file = options
        .open(path)
        .map_err(|error| format!("cannot read system prompt file {path:?}: {error}"))?;
    if !file
        .metadata()
        .map_err(|error| format!("cannot inspect system prompt file {path:?}: {error}"))?
        .is_file()
    {
        return Err(format!("system prompt file {path:?} is not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read system prompt file {path:?}: {error}"))?;
    if bytes.len() > cap {
        return Err(format!("system prompt file {path:?} exceeds {cap} bytes"));
    }
    String::from_utf8(bytes).map_err(|_| format!("system prompt file {path:?} is not UTF-8"))
}

fn parse_compact_instructions(value: &str) -> Result<String, String> {
    if value.len() > 4096 {
        return Err("compaction instructions exceed 4096 UTF-8 bytes".into());
    }
    Ok(value.to_string())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
    StreamJson,
}

/// `--stream-json-schema`: record shapes of `--output stream-json`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum StreamJsonSchema {
    /// mini-agent's own records (`assistant_text`, `tool_call`, ...).
    #[default]
    Native,
    /// Claude Code SDK messages: `assistant`/`user` with content blocks,
    /// `stream_event` deltas and a `result` message.
    Claude,
}

/// `--input-format`: how `-p` reads its prompt(s).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InputFormat {
    /// One prompt from the arguments (plus optional piped stdin).
    #[default]
    Text,
    /// Newline-delimited JSON user messages on stdin, one turn each, in one
    /// session (requires `--output stream-json`).
    StreamJson,
}

#[derive(Parser, Debug, Default, Clone)]
#[command(name = "mini-agent", version,
    long_version = concat!(env!("CARGO_PKG_VERSION"), "\nbuild: ", env!("MINI_AGENT_BUILD_FINGERPRINT"), "\ntarget: ", env!("MINI_AGENT_BUILD_TARGET")),
    about = "Minimal coding agent",
    after_help = "Commands:\n  mini-agent update    Update mini-agent in place (see `mini-agent update --help`)")]
#[command(group(clap::ArgGroup::new("permission_mode_flags").args(["restrictive", "read_only", "guarded", "accept_all", "yolo", "dangerously_skip_permissions"]).multiple(false)))]
#[command(group(clap::ArgGroup::new("provider_account_action").args(["login", "logout"]).multiple(true)))]
#[command(group(clap::ArgGroup::new("fork_resume_source").args(["continue_session", "session", "resume"]).multiple(true)))]
#[cfg_attr(all(feature = "acp", feature = "loop"), command(group(clap::ArgGroup::new("idle_server_mode").args(["acp_enabled", "loop_mode"]).multiple(true))))]
#[cfg_attr(all(feature = "acp", not(feature = "loop")), command(group(clap::ArgGroup::new("idle_server_mode").args(["acp_enabled"]))))]
#[cfg_attr(all(feature = "loop", not(feature = "acp")), command(group(clap::ArgGroup::new("idle_server_mode").args(["loop_mode"]))))]
pub struct Cli {
    #[arg(
        long,
        value_name = "PROVIDER",
        conflicts_with = "logout",
        value_parser = parse_login_provider,
        help = "Sign in to a provider account and exit (openai, copilot)"
    )]
    pub login: Option<String>,
    #[arg(
        long,
        value_name = "NEW_OR_NUMBER",
        requires = "provider_account_action",
        help = "Choose a saved ChatGPT registration: new or a number with --login; all or a number with --logout (OpenAI only)"
    )]
    pub login_account: Option<String>,
    #[arg(
        long,
        value_name = "PROVIDER",
        conflicts_with = "login",
        value_parser = parse_logout_provider,
        help = "Sign out of a provider account and exit (openai, copilot)"
    )]
    pub logout: Option<String>,
    /// Run the MCP OAuth browser login for a configured URL server, then exit.
    #[cfg(feature = "mcp")]
    #[arg(
        long,
        value_name = "SERVER",
        conflicts_with_all = ["login", "logout"],
        help = "Sign in to an OAuth MCP server (PKCE loopback flow) and exit"
    )]
    pub mcp_login: Option<String>,
    #[arg(
        long,
        value_enum,
        exclusive = true,
        help = "Print a shell completion script and exit"
    )]
    pub completions: Option<clap_complete::Shell>,

    #[arg(long = "config", value_name = "KEY=VALUE", action = clap::ArgAction::Append,
        help = "Override a config key with literal TOML (repeatable; dedicated flags win)")]
    pub config_overrides: Vec<String>,

    #[arg(
        long,
        exclusive = true,
        help = "Print the generated configuration JSON Schema and exit"
    )]
    pub config_schema: bool,

    #[arg(short = 'p', long = "print", help = "Print response and exit")]
    pub print: bool,

    #[arg(long, requires = "print", value_name = "TEXT", value_parser = parse_compact_instructions,
        help = "With -p: bounded preference for automatic history compaction")]
    #[cfg_attr(feature = "loop", arg(conflicts_with = "loop_mode"))]
    #[cfg_attr(feature = "acp", arg(conflicts_with = "acp_enabled"))]
    pub compact_instructions: Option<String>,

    #[arg(
        long = "pure-stdout",
        requires = "print",
        help = "With -p: also print tool calls/results to stdout"
    )]
    pub pure_stdout: bool,

    #[arg(
        long,
        requires = "print",
        conflicts_with = "pure_stdout",
        help = "With -p: silence reasoning and tool progress on stderr"
    )]
    pub quiet: bool,

    #[arg(
        long = "output",
        alias = "output-format",
        value_name = "FORMAT",
        value_enum,
        requires = "print",
        conflicts_with = "pure_stdout",
        help = "With -p: output format (text, json, or stream-json)"
    )]
    pub output: Option<OutputFormat>,

    #[arg(
        long = "input-format",
        value_name = "FORMAT",
        value_enum,
        requires = "print",
        help = "With -p: input format; stream-json reads one JSON user message per stdin line and runs each as a turn (requires --output stream-json)"
    )]
    pub input_format: Option<InputFormat>,

    #[arg(
        long = "add-dir",
        value_name = "DIR",
        action = clap::ArgAction::Append,
        help = "Also discover Agent Skills in DIR/.claude/skills and DIR/.agents/skills; repeatable (adds to skills_extra_dirs). Grants no file or shell access to DIR unless add_dir_tool_access = true, which makes it behave like --add-workspace-dir"
    )]
    pub add_dir: Vec<std::path::PathBuf>,

    #[arg(
        long = "add-workspace-dir",
        value_name = "DIR",
        action = clap::ArgAction::Append,
        help = "Give DIR to both the file tools (an allowed external directory, read/edit rules still apply) and the shell sandbox (a write root, like sandbox-write-roots); repeatable. Also discovers skills in it. Private masks, Git metadata protection and managed allowed_roots still apply"
    )]
    pub add_workspace_dir: Vec<std::path::PathBuf>,

    #[arg(
        short = 'i',
        long = "image",
        value_name = "FILE",
        action = clap::ArgAction::Append,
        requires = "print",
        help = "With -p: attach an image (png, jpeg, gif, webp) to the prompt; repeatable, same size limits and downscaling as /add"
    )]
    pub image: Vec<std::path::PathBuf>,

    #[arg(
        long = "stream-json-preview-bytes",
        value_name = "BYTES",
        requires = "print",
        value_parser = clap::value_parser!(u32).range(256..=1_048_576),
        help = "With -p: cap for stream-json text, tool argument, tool result and diff previews (default 8192)"
    )]
    pub stream_json_preview_bytes: Option<u32>,

    #[arg(
        long = "stream-json-schema",
        value_name = "SCHEMA",
        value_enum,
        requires = "print",
        help = "With -p --output stream-json: record schema, native (default) or claude (Claude Code SDK-shaped assistant/user/stream_event/result messages; default output is unchanged)"
    )]
    pub stream_json_schema: Option<StreamJsonSchema>,

    #[arg(
        long = "include-partial-messages",
        requires = "print",
        help = "With -p --output stream-json: also emit coalesced text_delta and reasoning_delta events as the model streams (default off; other records are unchanged)"
    )]
    pub include_partial_messages: bool,

    #[arg(
        long = "stream-json-control",
        requires_all = ["print", "input_format"],
        help = "With -p --input-format stream-json --output stream-json: let stdin control_request/control_response lines interrupt the running turn, answer tool permission asks (denied after --stream-json-ask-timeout, default 60 s) and narrow the permission mode (default off)"
    )]
    pub stream_json_control: bool,

    #[arg(
        long = "stream-json-ask-timeout",
        value_name = "SECS",
        requires = "stream_json_control",
        default_value_t = 60,
        value_parser = clap::value_parser!(u64).range(0..=86_400),
        help = "With --stream-json-control: seconds a can_use_tool ask waits for the driver before it is denied (0 = wait until answered, stdin closes or the turn is interrupted; max 86400; default 60)"
    )]
    pub stream_json_ask_timeout: u64,

    #[arg(
        long = "max-stdin-bytes",
        value_name = "BYTES",
        requires = "print",
        value_parser = clap::value_parser!(u32).range(1024..=67_108_864),
        help = "With -p: piped stdin limit, per line with --input-format stream-json (default 1048576)"
    )]
    pub max_stdin_bytes: Option<u32>,

    #[arg(
        long = "stdin-idle-secs",
        value_name = "SECS",
        requires = "print",
        value_parser = clap::value_parser!(u32).range(0..=86_400),
        help = "With -p and an explicit prompt: seconds to wait for a silent piped stdin to produce data or EOF before running without it (0 = wait for EOF; default 2)"
    )]
    pub stdin_idle_secs: Option<u32>,

    #[arg(
        long,
        value_name = "FILE",
        requires = "print",
        conflicts_with = "pure_stdout",
        help = "With plain -p: validate the JSON answer against a local schema"
    )]
    pub output_schema: Option<std::path::PathBuf>,

    #[arg(skip)]
    pub(crate) loaded_output_schema: Option<std::sync::Arc<crate::output_schema::OutputSchema>>,

    #[arg(long = "load-prompt", help = "Load a named prompt (same as /prompt)")]
    pub load_prompt: Option<String>,

    #[arg(long, value_name = "TEXT|@FILE", value_parser = parse_system_prompt_argument,
        help = "Replace the built-in persona; retain workflow, safety, and tool guidance")]
    pub system_prompt: Option<String>,

    #[arg(long, value_name = "TEXT|@FILE", value_parser = parse_system_prompt_argument,
        help = "Append system instructions before the memory block")]
    pub append_system_prompt: Option<String>,

    #[arg(long = "print-config", help = "Print resolved configuration and exit")]
    pub print_config: bool,

    #[arg(long, conflicts_with_all = ["print", "print_config", "setup"],
        help = "Inspect config and cached runtime health without network or permission repair")]
    pub doctor: bool,

    #[arg(
        long = "config-preservation-check",
        help = "Verify config saves preserve unavailable and unknown fields, then exit"
    )]
    pub config_preservation_check: bool,

    #[arg(
        long = "project-config-trust-check",
        help = "Verify project-local executable and security settings require content-bound trust, then exit"
    )]
    pub project_config_trust_check: bool,

    #[cfg(feature = "js")]
    #[arg(
        long = "js-runtime-check",
        help = "Execute an offline JavaScript runtime self-check and exit"
    )]
    pub js_runtime_check: bool,

    #[cfg(feature = "git-worktree")]
    #[arg(
        long = "git-runtime-check",
        help = "Execute an offline structured Git status self-check and exit"
    )]
    pub git_runtime_check: bool,

    #[cfg(feature = "skills")]
    #[arg(
        long = "learned-skill-stats",
        conflicts_with_all = [
            "list_learned_skill_proposals",
            "purge_learned_skill",
            "compact_learned_skill_events",
            "learned_skill_feedback",
            "import_learned_skill",
            "install_learned_skill_seeds",
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill"
        ],
        help = "Print learned-skill usage and estimated round trips saved, then exit"
    )]
    pub learned_skill_stats: bool,

    #[cfg(feature = "skills")]
    #[arg(
        long = "list-learned-skill-proposals",
        conflicts_with_all = [
            "purge_learned_skill",
            "compact_learned_skill_events",
            "learned_skill_feedback",
            "import_learned_skill",
            "install_learned_skill_seeds",
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill"
        ],
        help = "List learned-skill proposals awaiting an operator decision, then exit \
                (a verified proposal whose reason is held_out_suite_required is not \
                approvable until a matching held-out baseline is imported)"
    )]
    pub list_learned_skill_proposals: bool,

    #[cfg(feature = "skills")]
    #[arg(
        long = "learned-skill-proposal",
        value_name = "SHA256",
        conflicts_with_all = [
            "learned_skill_stats",
            "list_learned_skill_proposals",
            "purge_learned_skill",
            "compact_learned_skill_events",
            "learned_skill_feedback",
            "import_learned_skill",
            "install_learned_skill_seeds",
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill"
        ],
        help = "Print one learned-skill proposal's admission outcome, including the \
                reason_code and report_id of a rejected or deferred decision, then exit"
    )]
    pub learned_skill_proposal: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "purge-learned-skill",
        value_name = "SHA256",
        conflicts_with_all = [
            "compact_learned_skill_events",
            "learned_skill_feedback",
            "import_learned_skill",
            "install_learned_skill_seeds",
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill"
        ],
        help = "Permanently purge one learned-skill revision and its dependent records"
    )]
    pub purge_learned_skill: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "purge-learned-skill-force",
        requires = "purge_learned_skill",
        help = "Permit --purge-learned-skill to delete a revision that is not in a terminal \
                lifecycle status, or whose dependent revisions would be re-rooted"
    )]
    pub purge_learned_skill_force: bool,

    #[cfg(feature = "skills")]
    #[arg(
        long = "compact-learned-skill-events",
        conflicts_with_all = [
            "learned_skill_feedback",
            "import_learned_skill",
            "install_learned_skill_seeds",
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill"
        ],
        help = "Compact learned-skill telemetry older than the retention window"
    )]
    pub compact_learned_skill_events: bool,

    #[cfg(feature = "skills")]
    #[arg(
        long = "learned-skill-feedback",
        value_name = "SHA256",
        requires_all = [
            "learned_skill_feedback_kind",
            "learned_skill_feedback_reason",
            "learned_skill_feedback_key"
        ],
        conflicts_with_all = [
            "purge_learned_skill",
            "compact_learned_skill_events",
            "import_learned_skill",
            "install_learned_skill_seeds",
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill"
        ],
        help = "Submit authenticated local-owner feedback for one learned skill"
    )]
    pub learned_skill_feedback: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(long = "learned-skill-feedback-record", value_name = "SHA256",
        conflicts_with_all = ["learned_skill_stats", "list_learned_skill_proposals", "learned_skill_proposal", "purge_learned_skill", "compact_learned_skill_events", "learned_skill_feedback", "import_learned_skill", "install_learned_skill_seeds", "approve_learned_skill", "reject_learned_skill", "activate_learned_skill", "promote_learned_skill", "retire_learned_skill", "reevaluate_learned_skill", "list_learned_skill_suites", "disable_learned_skill_suite", "distill_learned_skill", "list_learned_skill_feedback", "correct_learned_skill_feedback"],
        help = "Inspect one feedback report without source or reason text")]
    pub learned_skill_feedback_record: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(long = "list-learned-skill-feedback", value_name = "SHA256",
        conflicts_with_all = ["learned_skill_stats", "list_learned_skill_proposals", "learned_skill_proposal", "purge_learned_skill", "compact_learned_skill_events", "learned_skill_feedback", "import_learned_skill", "install_learned_skill_seeds", "approve_learned_skill", "reject_learned_skill", "activate_learned_skill", "promote_learned_skill", "retire_learned_skill", "reevaluate_learned_skill", "list_learned_skill_suites", "disable_learned_skill_suite", "distill_learned_skill", "learned_skill_feedback_record", "correct_learned_skill_feedback"],
        help = "List up to 100 feedback reports for a skill with a continuation cursor")]
    pub list_learned_skill_feedback: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(long = "correct-learned-skill-feedback", num_args = 4, value_names = ["FEEDBACK_ID", "VERSION", "STATE", "REASON"],
        conflicts_with_all = ["learned_skill_stats", "list_learned_skill_proposals", "learned_skill_proposal", "purge_learned_skill", "compact_learned_skill_events", "learned_skill_feedback", "import_learned_skill", "install_learned_skill_seeds", "approve_learned_skill", "reject_learned_skill", "activate_learned_skill", "promote_learned_skill", "retire_learned_skill", "reevaluate_learned_skill", "list_learned_skill_suites", "disable_learned_skill_suite", "distill_learned_skill", "learned_skill_feedback_record", "list_learned_skill_feedback"],
        help = "Resolve or retract an active feedback report as the local owner; does not promote or release quarantine")]
    pub correct_learned_skill_feedback: Option<Vec<String>>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "learned-skill-feedback-after",
        value_name = "FEEDBACK_ID",
        requires = "list_learned_skill_feedback",
        help = "Continue after the previous page's next_after cursor"
    )]
    pub learned_skill_feedback_after: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "learned-skill-feedback-kind",
        value_name = "KIND",
        value_parser = ["positive", "negative", "severe"],
        requires = "learned_skill_feedback",
        help = "How the invocation behaved: positive, negative, or severe",
        long_help = "How the invocation behaved. `severe` is the containment signal: it quarantines \
                     a canary or active revision immediately, and only accepts one of the three \
                     safety reason codes. Report wrong output as `negative`."
    )]
    pub learned_skill_feedback_kind: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "learned-skill-feedback-reason",
        value_name = "CODE",
        requires = "learned_skill_feedback",
        help = "Why: severe accepts only integrity, permission_violation or unsafe_effect",
        long_help = "Why the invocation is being reported. For `severe` this must be exactly one \
                     of `integrity`, `permission_violation` or `unsafe_effect`. For `positive` and \
                     `negative` it is a free-form code of 1-64 bytes using lowercase letters and \
                     underscores."
    )]
    pub learned_skill_feedback_reason: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "learned-skill-feedback-key",
        value_name = "KEY",
        requires = "learned_skill_feedback",
        help = "Idempotency key, 1-128 bytes of [A-Za-z0-9._:-]",
        long_help = "Idempotency key for this report, 1-128 bytes of letters, digits and `. _ : -`. \
                     Resubmitting the same key with the same content is a no-op; reusing it with \
                     different content is rejected."
    )]
    pub learned_skill_feedback_key: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "learned-skill-feedback-invocation",
        value_name = "SHA256",
        requires = "learned_skill_feedback",
        help = "Attribute the report to one invocation id (64 lowercase hex)",
        long_help = "Attribute the report to a single invocation, as a 64-character lowercase hex \
                     id. The invocation must still be in raw telemetry, which is compacted after \
                     the retention window, and must belong to the skill being reported."
    )]
    pub learned_skill_feedback_invocation: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "import-learned-skill",
        value_name = "DIR_OR_JSON",
        conflicts_with_all = [
            "install_learned_skill_seeds",
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill"
        ],
        help = "Import and contained-verify learned-skill JSON package(s) for approval"
    )]
    pub import_learned_skill: Option<std::path::PathBuf>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "install-learned-skill-seeds",
        conflicts_with_all = [
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill"
        ],
        help = "Import and contained-verify the bundled pure learned-skill seed library"
    )]
    pub install_learned_skill_seeds: bool,

    #[cfg(feature = "skills")]
    #[arg(
        long = "approve-learned-skill",
        value_name = "SHA256",
        conflicts_with_all = [
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill"
        ],
        help = "Approve an evaluated learned skill into non-retrievable canary state"
    )]
    pub approve_learned_skill: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "reject-learned-skill",
        value_name = "SHA256",
        conflicts_with_all = ["activate_learned_skill", "promote_learned_skill"],
        help = "Reject an evaluated learned skill as the authenticated local owner"
    )]
    pub reject_learned_skill: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "activate-learned-skill",
        value_name = "SHA256",
        conflicts_with = "promote_learned_skill",
        help = "Activate an approved root learned skill after its held-out baseline"
    )]
    pub activate_learned_skill: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "promote-learned-skill",
        value_name = "SHA256",
        help = "Promote an approved learned-skill replacement canary over its active or \
                quarantined predecessor as the authenticated local owner, superseding the \
                predecessor and preserving lineage"
    )]
    pub promote_learned_skill: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "retire-learned-skill",
        value_name = "SHA256",
        conflicts_with_all = [
            "learned_skill_stats",
            "list_learned_skill_proposals",
            "learned_skill_proposal",
            "purge_learned_skill",
            "compact_learned_skill_events",
            "learned_skill_feedback",
            "import_learned_skill",
            "install_learned_skill_seeds",
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill"
        ],
        help = "Retire an active learned skill as the authenticated local owner: an \
                administrative disable that preserves the revision and its lineage, \
                unlike --purge-learned-skill"
    )]
    pub retire_learned_skill: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "reevaluate-learned-skill",
        value_name = "SHA256",
        conflicts_with_all = [
            "learned_skill_stats",
            "list_learned_skill_proposals",
            "learned_skill_proposal",
            "purge_learned_skill",
            "compact_learned_skill_events",
            "learned_skill_feedback",
            "import_learned_skill",
            "install_learned_skill_seeds",
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill",
            "retire_learned_skill"
        ],
        help = "Requeue a parked learned-skill proposal as the authenticated local owner: one \
                verified with held_out_suite_required, or deferred after an infrastructure \
                outage or an exhausted attempt budget"
    )]
    pub reevaluate_learned_skill: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "list-learned-skill-suites",
        conflicts_with_all = [
            "learned_skill_stats",
            "list_learned_skill_proposals",
            "learned_skill_proposal",
            "purge_learned_skill",
            "compact_learned_skill_events",
            "learned_skill_feedback",
            "import_learned_skill",
            "install_learned_skill_seeds",
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill",
            "retire_learned_skill",
            "reevaluate_learned_skill",
            "distill_learned_skill",
            "disable_learned_skill_suite",
        ],
        help = "List trusted held-out suite IDs and enabled state without hidden cases, then exit"
    )]
    pub list_learned_skill_suites: bool,

    #[cfg(feature = "skills")]
    #[arg(
        long = "disable-learned-skill-suite",
        value_name = "SHA256",
        conflicts_with_all = [
            "learned_skill_stats",
            "list_learned_skill_proposals",
            "learned_skill_proposal",
            "purge_learned_skill",
            "compact_learned_skill_events",
            "learned_skill_feedback",
            "import_learned_skill",
            "install_learned_skill_seeds",
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill",
            "retire_learned_skill",
            "reevaluate_learned_skill",
            "distill_learned_skill",
            "list_learned_skill_suites",
        ],
        help = "Disable one trusted held-out suite as the local owner; validated reimport re-enables it"
    )]
    pub disable_learned_skill_suite: Option<String>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "distill-learned-skill",
        value_names = ["SESSION_ID", "TOOL_CALL_ID"],
        num_args = 2,
        conflicts_with_all = [
            "learned_skill_stats",
            "list_learned_skill_proposals",
            "learned_skill_proposal",
            "purge_learned_skill",
            "compact_learned_skill_events",
            "learned_skill_feedback",
            "import_learned_skill",
            "install_learned_skill_seeds",
            "approve_learned_skill",
            "reject_learned_skill",
            "activate_learned_skill",
            "promote_learned_skill",
            "retire_learned_skill",
            "reevaluate_learned_skill"
        ],
        help = "Distil the JavaScript of one persisted tool call into a learned-skill proposal \
                package for --import-learned-skill: reads the session's `js` tool call (the id may be an unambiguous prefix, `last` for the most recent successful call, or `list` to print them), asks the \
                configured provider once to generalize it, and writes the package. Nothing is \
                imported, verified or approved"
    )]
    pub distill_learned_skill: Option<Vec<String>>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "distill-learned-skill-out",
        value_name = "PATH",
        requires = "distill_learned_skill",
        help = "Write the distilled package to this path instead of the default under the \
                learned-skill data directory"
    )]
    pub distill_learned_skill_out: Option<std::path::PathBuf>,

    #[cfg(feature = "skills")]
    #[arg(
        long = "learned-skill-json",
        visible_alias = "json",
        help = "Emit learned-skill operator command results as one JSON object per line"
    )]
    pub learned_skill_json: bool,

    // Agent Skills are only ever read by the catalog, index and loader, which
    // belong to the default instruction-only agent-skills feature.
    #[cfg(feature = "agent-skills")]
    #[arg(
        long = "import-agent-skill",
        value_name = "PATH",
        help = "Validate and install a local Agent Skills directory or ZIP archive"
    )]
    pub import_agent_skill: Option<std::path::PathBuf>,

    #[cfg(unix)]
    #[arg(
        long = "memory-editor-preservation-check",
        help = "Verify failed external memory edits preserve existing bytes, then exit"
    )]
    pub memory_editor_preservation_check: bool,

    #[arg(
        long = "setup",
        conflicts_with_all = ["print", "print_config"],
        help = "Interactive setup wizard (needs a terminal)"
    )]
    #[cfg_attr(feature = "loop", arg(conflicts_with = "loop_mode"))]
    #[cfg_attr(feature = "acp", arg(conflicts_with = "acp_enabled"))]
    pub setup: bool,

    #[arg(long = "tutor", help = "Show getting started guide")]
    pub tutor: bool,

    #[arg(short = 'c', long = "continue", help = "Continue most recent session")]
    pub continue_session: bool,

    #[arg(
        short = 'r',
        long = "resume",
        conflicts_with = "continue_session",
        help = "Pick a recent workspace session (list and exit without a terminal)"
    )]
    pub resume: bool,

    #[arg(
        long,
        requires = "resume",
        help = "Include other workspaces in the resume picker or listing"
    )]
    pub resume_all: bool,

    /// The provider `--api-key` is scoped to when a resumed session (not the
    /// startup flags) decides which provider the run uses.
    #[arg(skip)]
    pub(crate) api_key_provider: Option<CompactString>,

    #[arg(skip)]
    pub(crate) resume_selection: Option<Box<crate::session::catalogue::ResumeSelection>>,

    #[arg(long = "session", help = "Load session by ID prefix or exact name")]
    pub session: Option<String>,

    #[arg(
        long,
        requires = "fork_resume_source",
        conflicts_with = "no_session",
        help = "Resume under a new session ID, preserving the original saved conversation"
    )]
    pub fork_session: bool,

    #[arg(
        long = "resume-provider",
        value_name = "PROVIDER",
        help = "Explicitly resume saved context with another provider/profile (privacy warning is displayed and the change is audited)"
    )]
    pub resume_provider: Option<String>,

    #[arg(
        long = "resume-model",
        value_name = "MODEL",
        help = "Explicitly resume with another model; uses the saved provider unless --resume-provider is also set"
    )]
    pub resume_model: Option<String>,

    #[arg(
        long = "resume-provider-safety-check",
        help = "Verify resume provider identity and explicit override semantics, then exit"
    )]
    pub resume_provider_safety_check: bool,

    #[arg(
        long = "acp-authentication-check",
        help = "Verify ACP TCP peer authentication rejects missing and replayed credentials, then exit"
    )]
    pub acp_authentication_check: bool,

    #[arg(
        long = "acp-permission-policy-check",
        help = "Verify headless ACP Ask permissions fail closed, then exit"
    )]
    pub acp_permission_policy_check: bool,

    #[arg(long = "name", help = "Name for the session")]
    pub name: Option<String>,

    #[arg(
        long = "no-session",
        help = "Ephemeral mode: do not save the session, and do not offer the memory write/edit tools (memory read/search stay available)"
    )]
    pub no_session: bool,

    #[arg(long = "provider", env = "MINI_AGENT_PROVIDER", help = "API provider")]
    pub provider: Option<String>,

    #[arg(
        long = "model",
        env = "MINI_AGENT_MODEL",
        help = "Model name, or a [quick_models] name (selects that entry's provider and model)"
    )]
    pub model: Option<String>,

    #[arg(
        long = "quick-model",
        help = "Use a named quick model from config (--model also accepts a quick-model name)"
    )]
    pub quick_model: Option<String>,

    #[arg(
        long = "api-key",
        help = "API key for the provider (WARNING: visible to other users via ps/htop; prefer env vars)"
    )]
    pub api_key: Option<String>,

    #[arg(long = "max-tokens", help = "Maximum tokens in response")]
    pub max_tokens: Option<u64>,

    #[arg(
        long = "fallback-model",
        value_name = "MODEL",
        help = "Headless: same-provider model (id or quick-model alias) to use for a turn whose primary model fails with retries exhausted (overload, rate limit, 5xx)"
    )]
    pub fallback_model: Option<String>,

    #[arg(long, value_name = "USD", value_parser = parse_usd_budget,
        help = "Stop new model requests/effects once recorded session spend reaches this USD estimate")]
    pub max_budget_usd: Option<f64>,

    #[arg(
        long = "max-agent-turns",
        visible_alias = "max-turns",
        help = "Maximum model round trips per prompt (default 1000)"
    )]
    pub max_agent_turns: Option<usize>,

    #[arg(long = "temperature", help = "Model temperature (0.0 to 2.0)")]
    pub temperature: Option<f64>,

    #[arg(
        short = 't',
        long = "tools",
        value_delimiter = ',',
        help = "Allowlist specific tools"
    )]
    pub tools: Vec<String>,

    #[arg(
        long,
        alias = "allowed-tools",
        alias = "allowedTools",
        value_name = "TOOL:PATTERN",
        help = "Add an invocation-only allow rule (repeatable); shell scripts match exactly, other tools use globs"
    )]
    pub allow: Vec<crate::permission::cli_rules::CliPermissionRule>,

    #[arg(
        long,
        alias = "disallowed-tools",
        alias = "disallowedTools",
        value_name = "TOOL:PATTERN",
        help = "Add an invocation-only deny rule (repeatable); deny rules win in every permission mode"
    )]
    pub deny: Vec<crate::permission::cli_rules::CliPermissionRule>,

    #[arg(
        long = "allow-prefix",
        value_name = "SHELL:ARGV",
        help = "Add an invocation-only simple shell argv-prefix allow (repeatable); rejects quoting, operators and expansion"
    )]
    pub allow_prefix: Vec<crate::permission::cli_rules::CliPermissionRule>,

    #[arg(
        long = "mcp-config",
        value_name = "FILE|JSON",
        help = "Add MCP servers for this run from a .mcp.json-style file or inline JSON (repeatable); operator-supplied, no project trust prompt"
    )]
    pub mcp_config: Vec<String>,

    #[arg(
        long = "strict-mcp-config",
        help = "Use only the MCP servers given with --mcp-config, ignoring global, project and built-in servers"
    )]
    pub strict_mcp_config: bool,

    #[arg(long = "no-tools", help = "Disable all tools")]
    pub no_tools: bool,

    #[arg(long = "no-color", help = "Disable colored TUI output")]
    pub no_color: bool,

    #[arg(
        long = "screen-reader",
        help = "Screen-reader friendly TUI: monochrome, no spinner animation, no mouse capture, no title updates (see ACCESSIBILITY.md)"
    )]
    pub screen_reader: bool,

    #[cfg(feature = "hooks")]
    #[arg(long = "no-hooks", help = "Disable all hooks")]
    pub no_hooks: bool,

    #[arg(
        long = "trust-project-config",
        env = "MINI_AGENT_TRUST_PROJECT_CONFIG",
        help = "Apply the project's sensitive config keys (MCP servers, permission rules, ...) for this run without the confirmation prompt (nothing is recorded); for CI and containers"
    )]
    pub trust_project_config: bool,

    #[arg(
        long = "config-trust",
        value_name = "MODE",
        hide = true,
        help = "Review project config trust, then exit; written `mini-agent trust [--list|--yes|--revoke <path>]`"
    )]
    pub config_trust: Option<String>,

    #[cfg(feature = "hooks")]
    #[arg(
        long = "trust-project-hooks",
        env = "MINI_AGENT_TRUST_PROJECT_HOOKS",
        help = "Run the project's hooks for this run without the confirmation prompt (nothing is recorded); for CI and containers"
    )]
    pub trust_project_hooks: bool,

    #[cfg(feature = "hooks")]
    #[arg(
        long = "hooks-trust",
        value_name = "MODE",
        value_parser = ["ask", "list", "yes"],
        help = "Review project hooks and record trust, then exit; written `mini-agent hooks trust [--list|--yes]`"
    )]
    pub hooks_trust: Option<String>,

    #[cfg(feature = "hooks")]
    #[arg(
        long = "hooks-test",
        value_name = "TOOL",
        help = "Dry-run PreToolUse hooks for TOOL with --hooks-test-input, print the merged decision, and exit"
    )]
    pub hooks_test: Option<String>,

    #[cfg(feature = "hooks")]
    #[arg(
        long = "hooks-test-input",
        value_parser = parse_hooks_test_input,
        help = "tool_input JSON for --hooks-test (default: {})"
    )]
    pub hooks_test_input: Option<String>,

    /// Set by [`Cli::try_parse_command_line_from`]: `--model` / `--provider`
    /// came from argv rather than the `MINI_AGENT_*` environment defaults.
    #[arg(skip)]
    pub model_on_command_line: bool,
    #[arg(skip)]
    pub provider_on_command_line: bool,

    #[arg(
        long = "permission-mode",
        value_name = "MODE",
        value_parser = ["standard", "restrictive", "readonly", "guarded", "yolo"],
        conflicts_with_all = ["restrictive", "read_only", "guarded", "accept_all", "yolo", "dangerously_skip_permissions"],
        help = "Select the permission mode by name (same names as /mode); alternative to --restrictive/--read-only/--guarded/--accept-all/--yolo"
    )]
    pub permission_mode: Option<String>,

    #[arg(long = "restrictive", short = 'R', help = "Ask for all operations")]
    pub restrictive: bool,

    #[arg(long = "read-only", help = "Allow reads only, deny everything else")]
    pub read_only: bool,

    #[arg(long = "guarded", help = "Allow reads, ask for all other operations")]
    pub guarded: bool,

    #[arg(
        long = "accept-all",
        help = "Select standard mode: file reads and edits in the working directory are accepted; shell, web and other operations still ask (refused with -p). See --allow, --yolo"
    )]
    pub accept_all: bool,

    #[arg(
        long = "yolo",
        help = "Allow all operations except destructive shell commands"
    )]
    pub yolo: bool,

    #[arg(
        long = "dangerously-skip-permissions",
        help = "Skip all permission checks (allow everything without any guard)"
    )]
    pub dangerously_skip_permissions: bool,

    #[arg(
        long = "sandbox",
        help = "Enforce the selected platform subprocess policy; fail closed if the backend is unavailable (capabilities vary by backend)"
    )]
    pub sandbox: bool,

    #[arg(
        long = "no-sandbox",
        conflicts_with = "sandbox",
        help = "Run subprocesses unsandboxed, overriding the default-on sandbox; the structured git tool is withheld (git runs through the shell)"
    )]
    pub no_sandbox: bool,

    #[arg(
        long = "sandbox-backend",
        help = "Sandbox backend: bwrap (Linux), seatbelt (macOS), appcontainer (Windows; restricted-token is a compatibility alias), or zerobox"
    )]
    pub sandbox_backend: Option<String>,

    #[arg(
        long = "sandbox-toolchain-root",
        value_name = "PATH",
        help = "Add a read-only toolchain root for the Linux bwrap and macOS Seatbelt sandboxes (repeatable; absolute or ~/; replaces sandbox-toolchain-roots and its default)"
    )]
    pub sandbox_toolchain_roots: Vec<std::path::PathBuf>,

    #[arg(
        long = "sandbox-profile",
        value_enum,
        help = "Filesystem profile for contained commands; does not change permission mode or network policy"
    )]
    pub sandbox_profile: Option<crate::sandbox::SandboxProfile>,

    #[arg(
        long = "sandbox-network",
        value_enum,
        help = "Network policy for contained shell commands: deny, allowlist (sandbox-network-hosts plus prompted hosts) or allow; overrides sandbox-network and is bounded by a managed max_network"
    )]
    pub sandbox_network: Option<crate::sandbox::SandboxNetwork>,

    #[arg(
        long = "windows-appcontainer-read-root",
        value_name = "PATH",
        help = "Add an explicit Windows AppContainer read/execute root (repeatable; relative paths resolve from the workspace)"
    )]
    pub windows_appcontainer_read_roots: Vec<std::path::PathBuf>,

    #[arg(
        long = "windows-appcontainer-write-root",
        value_name = "PATH",
        help = "Add an explicit Windows AppContainer read/write root (repeatable; relative paths resolve from the workspace)"
    )]
    pub windows_appcontainer_write_roots: Vec<std::path::PathBuf>,

    #[arg(
        long = "shell",
        help = "Executable for the shell tool: bash/sh, or on Windows PowerShell/pwsh, cmd.exe or Git Bash (Windows default: pwsh.exe, else powershell.exe, else cmd.exe; with the sandbox on powershell.exe is skipped because Windows PowerShell 5.1 cannot load its cmdlets inside the AppContainer)"
    )]
    pub shell: Option<String>,

    #[arg(
        long = "edit-system",
        help = "Edit system (similarity or hashedit). Default: similarity"
    )]
    pub edit_system: Option<EditSystem>,

    #[arg(
        long = "no-context-files",
        short = 'n',
        help = "Disable AGENTS.md, CLAUDE.md, and ARCHITECTURE.md loading"
    )]
    pub no_context_files: bool,

    #[cfg(feature = "loop")]
    #[arg(
        long = "loop",
        help = "Run in headless loop mode (requires --loop-prompt or message)"
    )]
    pub loop_mode: bool,

    #[cfg(feature = "acp")]
    #[arg(
        long = "acp",
        help = "Run as an Agent Client Protocol (ACP) server (stdio, or TCP with --acp-host/--acp-port)"
    )]
    pub acp_enabled: bool,

    /// Opt-in MCP server mode. Each `run` call launches this executable as a
    /// headless `-p` child with the remaining flags, so it honours them.
    #[cfg(feature = "mcp")]
    #[arg(
        long = "mcp-server",
        conflicts_with_all = ["print", "message"],
        help = "Serve mini-agent as an MCP server on stdio (one `run` tool; each call runs the prompt headlessly with these flags)"
    )]
    pub mcp_server: bool,

    /// With `--mcp-server`: let each `run` call pick its own `model`.
    #[cfg(feature = "mcp")]
    #[arg(
        long = "mcp-server-allow-model-override",
        requires = "mcp_server",
        help = "With --mcp-server: let `run` calls choose a model per call (default: the server's model only)"
    )]
    pub mcp_server_allow_model_override: bool,

    /// With `--mcp-server`: let each `run` call pick a `cwd` inside the workspace.
    #[cfg(feature = "mcp")]
    #[arg(
        long = "mcp-server-allow-cwd-override",
        requires = "mcp_server",
        help = "With --mcp-server: let `run` calls choose a working directory inside the server's workspace (default: the workspace root only)"
    )]
    pub mcp_server_allow_cwd_override: bool,

    /// With `--mcp-server`: forward child permission asks as MCP elicitation.
    #[cfg(feature = "mcp")]
    #[arg(
        long = "mcp-server-elicit-approvals",
        requires = "mcp_server",
        help = "With --mcp-server: when the MCP client supports elicitation, forward a run's permission asks to it for approval (default: asks fail closed)"
    )]
    pub mcp_server_elicit_approvals: bool,

    /// With `--mcp-server`: bound on one `run`, in seconds.
    #[cfg(feature = "mcp")]
    #[arg(
        long = "mcp-server-timeout",
        requires = "mcp_server",
        value_name = "SECONDS",
        value_parser = clap::value_parser!(u64).range(1..=86_400),
        help = "With --mcp-server: stop a `run` after this many seconds (default 1800); a timed-out run reports its stderr tail and any saved session id"
    )]
    pub mcp_server_timeout: Option<u64>,

    /// With `--mcp-server`: most `run` calls executing at once.
    #[cfg(feature = "mcp")]
    #[arg(
        long = "mcp-server-max-runs",
        requires = "mcp_server",
        value_name = "N",
        value_parser = clap::value_parser!(u32).range(1..=64),
        help = "With --mcp-server: most concurrent `run` calls (default 4); extra calls are refused"
    )]
    pub mcp_server_max_runs: Option<u32>,

    #[cfg(any(feature = "acp", feature = "loop"))]
    #[arg(
        long = "idle-exit",
        value_name = "SECONDS",
        requires = "idle_server_mode",
        help = "Exit an idle server after positive seconds with no loaded sessions or active work; active loop rounds are never timed out"
    )]
    pub idle_exit_secs: Option<std::num::NonZeroU64>,

    #[cfg(feature = "acp")]
    #[arg(long = "acp-host", help = "ACP TCP bind host [default: stdio mode]")]
    pub acp_host: Option<String>,

    #[cfg(feature = "acp")]
    #[arg(long = "acp-port", help = "ACP TCP bind port [default: 7243]")]
    pub acp_port: Option<u16>,

    #[cfg(feature = "acp")]
    #[arg(
        long = "acp-accept-timeout-secs",
        help = "Seconds to wait for the first authenticated ACP TCP peer, then exit (0 = wait indefinitely) [default: 300]"
    )]
    pub acp_accept_timeout_secs: Option<u64>,

    #[cfg(feature = "loop")]
    #[arg(long = "loop-prompt", help = "Prompt for each loop iteration")]
    pub loop_prompt: Option<String>,

    #[cfg(feature = "loop")]
    #[arg(long = "loop-plan", help = "Plan file path [default: LOOP_PLAN.md]")]
    pub loop_plan: Option<std::path::PathBuf>,

    #[cfg(feature = "loop")]
    #[arg(long = "loop-max", help = "Maximum number of iterations")]
    pub loop_max: Option<u32>,

    #[cfg(feature = "loop")]
    #[arg(
        long = "loop-run",
        help = "Validation command to run after each iteration"
    )]
    pub loop_run: Option<String>,

    /// Goal flags, boxed so they cost one pointer in `Cli`.
    ///
    /// `Cli` is held for the whole of `run_inner`, whose future the startup
    /// path keeps on the stack; a regression test runs the binary under the
    /// 1 MiB Windows default stack, and inline fields here are charged to it.
    #[cfg(feature = "goal")]
    #[command(flatten)]
    pub goal_args: Box<GoalArgs>,

    #[cfg(feature = "git-worktree")]
    #[arg(long = "worktree", help = "Create a git worktree and cd into it")]
    pub worktree: Option<String>,

    #[cfg(feature = "git-worktree")]
    #[arg(long = "wt-auto-merge", help = "Auto-merge worktree branch on exit")]
    pub wt_auto_merge: bool,

    #[cfg(feature = "git-worktree")]
    #[arg(
        long = "parallel",
        help = "Create a worktree with timestamp name and auto-merge on exit"
    )]
    pub parallel: bool,

    #[cfg(feature = "git-worktree")]
    #[arg(
        long = "wt-base-dir",
        help = "Base directory for worktrees (default: parent of current repo)"
    )]
    pub wt_base_dir: Option<String>,

    #[cfg(feature = "advisor")]
    #[arg(
        long = "advisor",
        help = "Enable advisor tool (model can consult a stronger reviewer model)"
    )]
    pub advisor: bool,

    #[cfg(feature = "advisor")]
    #[arg(
        long = "advisor-model",
        help = "Advisor model name (e.g. 'claude-opus-4-8')"
    )]
    pub advisor_model: Option<String>,

    #[cfg(feature = "advisor")]
    #[arg(
        long = "advisor-max-uses",
        help = "Maximum advisor calls per request (0 = unlimited; uses config when omitted)"
    )]
    pub advisor_max_uses: Option<usize>,

    #[cfg(feature = "advisor")]
    #[arg(
        long = "advisor-failure-threshold",
        help = "Consecutive failed tool rounds before automatic consultation (default 3, 0 disables automatic calls)"
    )]
    pub advisor_failure_threshold: Option<u32>,

    #[cfg(feature = "advisor")]
    #[arg(
        long = "advisor-human-handoff",
        help = "Route advisor calls to the user instead of a model",
        default_missing_value = "true",
        num_args = 0..=1,
        require_equals = true
    )]
    pub advisor_human_handoff: Option<bool>,

    #[cfg(feature = "advisor")]
    #[arg(
        long = "advisor-kilobytes-limit",
        help = "Max total kilobytes of conversation context to send to the advisor (head: half, tail: half). Default: 256"
    )]
    pub advisor_kilobytes_limit: Option<u32>,

    #[cfg(feature = "status-signals")]
    #[arg(
        long = "status-socket",
        help = "Unix socket path for status signals (start/stop messages)"
    )]
    pub status_socket: Option<String>,

    #[arg(short = 'v', long = "verbose", action = clap::ArgAction::SetTrue,
          help = "Enable full logging (trace level) to a timestamped log file under the data directory; the 20 newest such logs and crash reports (none older than 14 days) are kept")]
    pub verbose: bool,

    #[arg(
        long = "log-file",
        help = "Append logs to this file (overrides verbose default path); each run adds a start marker and an existing file is never truncated"
    )]
    pub log_file: Option<std::path::PathBuf>,

    #[arg(
        long = "log-level",
        value_parser = parse_log_level,
        help = "Set stderr log level (off, error, warn, info, debug, trace)"
    )]
    pub log_level: Option<String>,

    #[arg(help = "Prompt message(s)")]
    pub message: Vec<String>,
}

/// Goal selection and bounds. Boxed by `Cli` so the startup future stays small.
#[cfg(feature = "goal")]
#[derive(clap::Args, Debug, Clone, Default)]
#[command(group(clap::ArgGroup::new("goal_target").args(["goal", "goal_resume"])))]
pub struct GoalArgs {
    #[arg(
        long = "goal",
        help = "Persistent objective to work toward across turns"
    )]
    pub goal: Option<String>,

    #[arg(
        long = "goal-done",
        requires = "goal",
        help = "Completion criterion for the goal (repeatable)"
    )]
    pub goal_done: Vec<String>,

    #[arg(
        long = "goal-check",
        requires = "goal",
        help = "Command that must exit zero before the goal may be reported complete (repeatable)"
    )]
    pub goal_check: Vec<String>,

    #[arg(
        long = "goal-max-rounds",
        requires = "goal_target",
        help = "Maximum goal rounds before wrapping up [default: 50]; with --goal-resume, \
                the new bound for the resumed goal"
    )]
    pub goal_max_rounds: Option<u32>,

    #[arg(
        long = "goal-continuation",
        requires = "goal",
        value_parser = ["continue", "restart"],
        help = "Whether each goal round keeps the conversation or starts fresh"
    )]
    pub goal_continuation: Option<String>,

    #[arg(
        long = "goal-resume",
        conflicts_with = "goal",
        help = "Resume the session's parked goal (budget limited, paused, blocked or awaiting \
                your answer) with --continue; the prompt is the answer to a question"
    )]
    pub goal_resume: bool,

    #[arg(
        long = "goal-replace",
        help = "Replace an unfinished goal instead of refusing"
    )]
    pub goal_replace: bool,
}

/// The provider used when neither the CLI nor the config names one.
fn default_provider(
    quick_models: &std::collections::HashMap<String, config::QuickModelConfig>,
) -> CompactString {
    quick_models
        .get("deepseek-v4-pro")
        .map(|q| q.provider.clone())
        .unwrap_or_else(|| CompactString::new("openrouter"))
}

/// The operator's configured route before command-line overrides. Project
/// model overrides use this too, so an implicit quick-model provider is kept
/// just as firmly as an explicit `provider` setting.
pub(crate) fn configured_provider(cfg: &config::Config) -> CompactString {
    let models = config::quick_models_map(cfg);
    cfg.provider
        .clone()
        .or_else(|| {
            cfg.model
                .as_deref()
                .and_then(|name| models.get(name))
                .map(|model| model.provider.clone())
        })
        .unwrap_or_else(|| default_provider(models))
}

/// Stack for work that must not depend on the platform's main-thread default
/// (1 MiB on Windows, and the budget the startup tests enforce).
const ROOMY_STACK_SIZE: usize = 8 * 1024 * 1024;

/// Runs `work` on a thread with [`ROOMY_STACK_SIZE`] and returns its result,
/// re-raising its panic. Falls back to the calling thread if the thread cannot
/// be created.
pub(crate) fn on_roomy_stack<T, F>(work: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(work)));
    let parse = {
        let slot = std::sync::Arc::clone(&slot);
        move || {
            let work = slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
                .expect("roomy-stack work runs once");
            work()
        }
    };
    match std::thread::Builder::new()
        .name("roomy-stack".into())
        .stack_size(ROOMY_STACK_SIZE)
        .spawn(parse)
    {
        Ok(handle) => handle
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        Err(_) => {
            let work = slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
                .expect("roomy-stack work was not started");
            work()
        }
    }
}

impl Cli {
    pub fn parse_command_line() -> Self {
        // Clap's derived argument builder is one enormous frame in an
        // unoptimized build and grows with every flag and feature (about 1 MiB
        // with `skills`), which does not fit the 1 MiB Windows main-thread
        // stack. Build it on a short-lived thread with room to spare.
        let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
        on_roomy_stack(move || {
            Self::try_parse_command_line_from(args).unwrap_or_else(|error| error.exit())
        })
    }

    fn try_parse_command_line_from(
        args: impl IntoIterator<Item = impl Into<std::ffi::OsString>>,
    ) -> Result<Self, clap::Error> {
        let args: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
        #[cfg(feature = "hooks")]
        let args = rewrite_hooks_trust_invocation(args);
        let args = rewrite_config_trust_invocation(args);
        let completions = args
            .iter()
            .skip(1)
            .take_while(|arg| arg.as_os_str() != "--")
            .any(|arg| {
                arg == "--completions"
                    || arg
                        .to_str()
                        .is_some_and(|arg| arg.starts_with("--completions="))
            });
        let mut command = Self::command();
        if completions {
            // Clap treats environment-backed values as explicit for exclusive
            // arguments. Local script generation ignores ambient model choices
            // while still rejecting conflicting arguments supplied on argv.
            command = command
                .mut_arg("provider", |arg| arg.env(None::<&str>))
                .mut_arg("model", |arg| arg.env(None::<&str>));
        }
        let matches = command.try_get_matches_from(args)?;
        let mut cli = Self::from_arg_matches(&matches)?;
        let on_command_line =
            |id: &str| matches.value_source(id) == Some(clap::parser::ValueSource::CommandLine);
        cli.model_on_command_line = on_command_line("model");
        cli.provider_on_command_line = on_command_line("provider");
        // The MINI_AGENT_MODEL environment default never conflicts; only an
        // explicit --model does (mini-agent-nvnkx.351).
        if cli.model_on_command_line && cli.quick_model.is_some() {
            return Err(Self::command().error(
                clap::error::ErrorKind::ArgumentConflict,
                "the argument '--model' cannot be used with '--quick-model'",
            ));
        }
        cli.apply_permission_mode();
        cli.validate_combinations()?;
        Ok(cli)
    }

    /// Cross-flag rules clap's declarative `requires` cannot express (they
    /// depend on a flag's value). Failures are usage errors, exit code 2.
    fn validate_combinations(&self) -> Result<(), clap::Error> {
        use clap::error::ErrorKind;
        let fail = |kind: ErrorKind, message: String| Err(Self::command().error(kind, message));
        let stream_output = self.output_format() == OutputFormat::StreamJson;
        if self.input_format() == InputFormat::StreamJson && !stream_output {
            return fail(
                ErrorKind::MissingRequiredArgument,
                "--input-format stream-json requires --output stream-json".into(),
            );
        }
        for (set, flag) in [
            (self.include_partial_messages, "--include-partial-messages"),
            (self.stream_json_schema.is_some(), "--stream-json-schema"),
            (
                self.stream_json_preview_bytes.is_some(),
                "--stream-json-preview-bytes",
            ),
            (self.stream_json_control, "--stream-json-control"),
        ] {
            if set && !stream_output {
                return fail(
                    ErrorKind::MissingRequiredArgument,
                    format!("{flag} requires --output stream-json"),
                );
            }
        }
        if self.stream_json_control && self.input_format() != InputFormat::StreamJson {
            return fail(
                ErrorKind::MissingRequiredArgument,
                "--stream-json-control requires --input-format stream-json".into(),
            );
        }
        #[cfg(feature = "skills")]
        if self.learned_skill_json && !self.has_learned_skill_command() {
            return fail(
                ErrorKind::MissingRequiredArgument,
                "--json/--learned-skill-json only applies to learned-skill operator commands; \
                 use --output json with -p for machine-readable run output"
                    .into(),
            );
        }
        Ok(())
    }

    #[cfg(feature = "skills")]
    pub(crate) fn has_learned_skill_command(&self) -> bool {
        self.learned_skill_stats
            || self.list_learned_skill_proposals
            || self.learned_skill_proposal.is_some()
            || self.purge_learned_skill.is_some()
            || self.compact_learned_skill_events
            || self.learned_skill_feedback.is_some()
            || self.learned_skill_feedback_record.is_some()
            || self.list_learned_skill_feedback.is_some()
            || self.correct_learned_skill_feedback.is_some()
            || self.import_learned_skill.is_some()
            || self.install_learned_skill_seeds
            || self.approve_learned_skill.is_some()
            || self.reject_learned_skill.is_some()
            || self.activate_learned_skill.is_some()
            || self.promote_learned_skill.is_some()
            || self.retire_learned_skill.is_some()
            || self.reevaluate_learned_skill.is_some()
            || self.list_learned_skill_suites
            || self.disable_learned_skill_suite.is_some()
            || self.distill_learned_skill.is_some()
    }

    pub fn input_format(&self) -> InputFormat {
        self.input_format.unwrap_or_default()
    }

    pub fn output_format(&self) -> OutputFormat {
        self.output.unwrap_or_else(|| {
            if self.output_schema.is_some() {
                OutputFormat::Json
            } else {
                OutputFormat::Text
            }
        })
    }

    /// A one-shot command that only reports state. It must not prompt for
    /// project-config trust (a "y" is recorded and applies to later sessions)
    /// and `--print-config`/`--tutor` must not create the default config file.
    pub(crate) fn is_informational_command(&self) -> bool {
        #[allow(unused_mut)]
        let mut informational = self.print_config || self.tutor || self.config_trust.is_some();
        #[cfg(feature = "hooks")]
        {
            informational |= self.hooks_test.is_some() || self.hooks_trust.is_some();
        }
        #[cfg(feature = "skills")]
        {
            informational |= self.has_learned_skill_command();
        }
        informational
    }

    pub(crate) fn is_loop_mode(&self) -> bool {
        #[cfg(feature = "loop")]
        {
            self.loop_mode
        }
        #[cfg(not(feature = "loop"))]
        {
            false
        }
    }

    pub fn is_headless(&self) -> bool {
        self.print || {
            #[cfg(feature = "loop")]
            {
                self.loop_mode
            }
            #[cfg(not(feature = "loop"))]
            {
                false
            }
        }
    }

    /// Fold `--permission-mode <name>` into the boolean mode flags the rest of
    /// startup reads (mini-agent-nvnkx.103).
    fn apply_permission_mode(&mut self) {
        match self.permission_mode.as_deref() {
            Some("standard") => self.accept_all = true,
            Some("restrictive") => self.restrictive = true,
            Some("readonly") => self.read_only = true,
            Some("guarded") => self.guarded = true,
            Some("yolo") => self.yolo = true,
            _ => {}
        }
    }

    pub fn resolve_quick_model<'a>(
        &self,
        cfg: &'a config::Config,
    ) -> Option<&'a config::QuickModelConfig> {
        let name = self.quick_model_name(cfg)?;
        cfg.quick_models.as_ref().and_then(|m| m.get(name))
    }

    /// The `[quick_models]` name selected on the command line: `--quick-model`,
    /// or `--model` when it names an alias and no `--provider` was given (an
    /// alias wins over a raw id of the same spelling, as `model = "..."` in
    /// config does; mini-agent-nvnkx.351).
    pub(crate) fn quick_model_name<'a>(&'a self, cfg: &config::Config) -> Option<&'a str> {
        if let Some(name) = self.quick_model.as_deref() {
            return Some(name);
        }
        let name = self.model.as_deref()?;
        if self.provider.is_some() {
            return None;
        }
        cfg.quick_models
            .as_ref()
            .is_some_and(|m| m.contains_key(name))
            .then_some(name)
    }

    /// Reject a `--quick-model` name that is not in `[quick_models]` instead of
    /// silently falling through to the default provider/model.
    /// Reject a `--tools` allowlist that names tools nothing can supply. A
    /// name that is not a built-in may still be an MCP server tool, which is
    /// unknowable before the servers connect, so unknown names are an error
    /// here only when no MCP server is configured (they would otherwise leave
    /// the model with no tools and only a log line to say why). With servers
    /// configured, `builder::check_allowlist_against_mcp` decides once the
    /// MCP tool catalogue is known.
    pub fn validate_tool_allowlist(&self, cfg: &config::Config) -> anyhow::Result<()> {
        let unknown: Vec<&str> = self
            .tools
            .iter()
            .map(String::as_str)
            // `--tools ""` is the long-standing spelling of an empty allowlist
            // (no tools), not a misspelt tool name.
            .filter(|name| !name.is_empty())
            .filter(|name| !crate::agent::builder::is_reserved_builtin_tool_name(name))
            .collect();
        if unknown.is_empty() || self.resolve_no_tools(cfg) {
            return Ok(());
        }
        let hints: Vec<Option<&str>> = unknown
            .iter()
            .map(|name| {
                config::keys::nearest_field(name, crate::agent::builder::BUILTIN_TOOL_NAMES)
            })
            .collect();
        // A near miss of a built-in name is a typo even when MCP servers exist.
        #[cfg(feature = "mcp")]
        if hints.iter().all(Option::is_none)
            && cfg
                .mcp_servers
                .as_ref()
                .is_some_and(|servers| !servers.is_empty())
        {
            return Ok(());
        }
        let listed = unknown
            .iter()
            .zip(&hints)
            .map(|(name, hint)| match hint {
                Some(hint) => format!("'{name}' (did you mean '{hint}'?)"),
                None => format!("'{name}'"),
            })
            .collect::<Vec<_>>()
            .join(", ");
        anyhow::bail!(
            "--tools: unknown tool{} {listed}; built-in tools: {}",
            if unknown.len() == 1 { "" } else { "s" },
            crate::agent::builder::BUILTIN_TOOL_NAMES.join(", ")
        )
    }

    pub fn validate_quick_model(&self, cfg: &config::Config) -> anyhow::Result<()> {
        let Some(name) = self.quick_model.as_deref() else {
            return Ok(());
        };
        if self.resolve_quick_model(cfg).is_some() {
            return Ok(());
        }
        let mut known: Vec<&str> = cfg
            .quick_models
            .as_ref()
            .map(|m| m.keys().map(|k| k.as_ref()).collect())
            .unwrap_or_default();
        known.sort_unstable();
        if known.is_empty() {
            anyhow::bail!("unknown quick model: '{name}' (no [quick_models] are configured)");
        }
        anyhow::bail!(
            "unknown quick model: '{name}' (available: {})",
            known.join(", ")
        );
    }

    pub fn resolve_model(&self, cfg: &config::Config) -> CompactString {
        self.resolve_model_with_env(cfg, std::env::var("OPENROUTER_MODEL").ok().as_deref())
    }

    /// [`Self::resolve_model`] with the `OPENROUTER_MODEL` value passed in.
    ///
    /// The configured model is only used for the provider it belongs to: a
    /// quick-model name belongs to its quick model's provider, and a raw model
    /// id to the configured provider. When the provider in effect is another
    /// one (`--provider anthropic` over the OpenRouter default, or
    /// `provider = "anthropic"` over the default quick model), that provider's
    /// own default model is used instead, so no provider is ever sent another
    /// provider's model id (mini-agent-jm8cf).
    fn resolve_model_with_env(
        &self,
        cfg: &config::Config,
        openrouter_model: Option<&str>,
    ) -> CompactString {
        // CLI --model (or MINI_AGENT_MODEL) takes a raw model string.
        if let Some(m) = self.model.as_deref() {
            return CompactString::new(m);
        }
        let provider = self.resolve_provider(cfg);
        // OPENROUTER_MODEL names an OpenRouter model; it outranks the config
        // file, but only when OpenRouter is the provider in effect.
        if provider == "openrouter"
            && let Some(m) = openrouter_model.filter(|m| !m.is_empty())
        {
            return CompactString::new(m);
        }
        let qm = config::quick_models_map(cfg);
        let configured = cfg.model.as_deref().map(|m| match qm.get(m) {
            Some(q) => (q.model.clone(), q.provider.clone()),
            None => (
                CompactString::new(m),
                cfg.provider.clone().unwrap_or_else(|| default_provider(qm)),
            ),
        });
        let provider_default = || {
            crate::provider::default_model_for_provider(&provider, cfg)
                .map(|(model, _)| CompactString::new(model))
        };
        match configured {
            Some((model, owner)) if owner == provider => model,
            // Configured for another provider: prefer the provider's own
            // default; with none known, the configured id is the best guess.
            Some((model, _)) => provider_default().unwrap_or(model),
            None => {
                provider_default().unwrap_or_else(|| CompactString::new("deepseek/deepseek-v4-pro"))
            }
        }
    }

    pub fn resolve_provider(&self, cfg: &config::Config) -> CompactString {
        self.provider
            .as_deref()
            .map(CompactString::new)
            .unwrap_or_else(|| configured_provider(cfg))
    }

    /// The startup provider/model pair: `--provider`/`--model`/config
    /// resolution, then `--quick-model` overriding both. Every surface that
    /// starts a fresh conversation (interactive, headless, ACP) uses this.
    pub fn resolve_provider_and_model(
        &self,
        cfg: &config::Config,
    ) -> (CompactString, CompactString) {
        if let Some(qm) = self.resolve_quick_model(cfg) {
            return (qm.provider.clone(), qm.model.clone());
        }
        (self.resolve_provider(cfg), self.resolve_model(cfg))
    }

    /// `--api-key`, scoped to the provider it was given for: the resumed
    /// session's own provider once a session is resumed, otherwise the
    /// startup provider.
    pub(crate) fn scoped_api_key(&self, cfg: &config::Config) -> crate::provider::CliKey<'_> {
        if let Some(provider) = &self.api_key_provider {
            return crate::provider::CliKey::new(self.api_key.as_deref(), provider.as_str());
        }
        let (startup, _) = self.resolve_provider_and_model(cfg);
        crate::provider::CliKey::new(self.api_key.as_deref(), startup.as_str())
    }

    /// `--api-key` for `target`: the key only when `target` is the startup
    /// provider, otherwise `None` (the target resolves its own credential).
    pub(crate) fn api_key_for(&self, cfg: &config::Config, target: &str) -> Option<&str> {
        self.scoped_api_key(cfg).for_provider(target)
    }

    pub(crate) fn resolve_max_budget_usd(
        &self,
        cfg: &config::Config,
    ) -> anyhow::Result<Option<f64>> {
        crate::spend::validate_cap(self.max_budget_usd.or(cfg.max_budget_usd))
    }

    /// True when a USD or session token ceiling bounds spend.
    pub(crate) fn has_spend_ceiling(&self, cfg: &config::Config) -> anyhow::Result<bool> {
        Ok(self.resolve_max_budget_usd(cfg)?.is_some() || cfg.has_session_token_ceiling())
    }

    /// The per-response output cap for the configured provider/model. See
    /// [`resolve_response_max_tokens`].
    pub fn resolve_max_tokens(&self, cfg: &config::Config) -> u64 {
        let (provider, model) = self.resolve_provider_and_model(cfg);
        resolve_response_max_tokens(self.max_tokens.or(cfg.max_tokens), &provider, &model)
    }

    pub fn resolve_max_agent_turns(&self, cfg: &config::Config) -> usize {
        self.max_agent_turns
            .or(cfg.max_agent_turns)
            .unwrap_or(DEFAULT_MAX_AGENT_TURNS)
    }

    pub fn resolve_no_context_files(&self, cfg: &config::Config) -> bool {
        self.no_context_files || cfg.no_context_files.unwrap_or(false)
    }

    pub fn resolve_no_tools(&self, cfg: &config::Config) -> bool {
        self.no_tools || cfg.no_tools.unwrap_or(false)
    }

    pub(crate) fn tool_is_eligible(&self, cfg: &config::Config, name: &str) -> bool {
        !self.resolve_no_tools(cfg)
            && (self.tools.is_empty()
                || self
                    .tools
                    .iter()
                    .any(|allowed| canonical_tool_name(allowed) == canonical_tool_name(name)))
    }

    /// Operator-configured validation needs a shell even when the model has
    /// no shell tool. This does not change model tool eligibility.
    pub(crate) fn configured_validation_needs_shell(&self, cfg: &config::Config) -> bool {
        #[cfg(feature = "loop")]
        if self.loop_run.is_some() {
            return true;
        }
        #[cfg(feature = "goal")]
        if !self.goal_args.goal_check.is_empty()
            || cfg.goal_checks.as_ref().is_some_and(|c| !c.is_empty())
        {
            return true;
        }
        cfg.verify_command
            .as_deref()
            .is_some_and(|command| !command.trim().is_empty())
    }

    pub(crate) fn general_sandbox_is_eligible(&self, cfg: &config::Config) -> bool {
        self.tool_is_eligible(cfg, "shell")
            || cfg!(feature = "js") && self.tool_is_eligible(cfg, "js")
            || self.configured_validation_needs_shell(cfg)
    }

    #[cfg(feature = "mcp")]
    pub(crate) fn mcp_is_eligible(&self, cfg: &config::Config) -> bool {
        !self.resolve_no_tools(cfg)
            && (self.tools.is_empty()
                || self
                    .tools
                    .iter()
                    .any(|name| !is_non_mcp_builtin_tool_name(name)))
    }

    /// Sandboxing is on unless explicitly refused. `--no-sandbox` outranks
    /// config so a host without a working backend can still start.
    pub fn resolve_sandbox(&self, cfg: &config::Config) -> bool {
        if self.no_sandbox {
            return false;
        }
        self.sandbox || cfg.sandbox.unwrap_or(true)
    }

    /// Whether the operator asked for a sandbox or selected its backend rather
    /// than inheriting the complete default. An explicit request stays
    /// fail-closed when the backend is missing; an unavailable platform
    /// default may degrade with a warning where the platform policy permits.
    pub fn sandbox_explicitly_requested(&self, cfg: &config::Config) -> bool {
        !self.no_sandbox
            && (self.sandbox
                || cfg.sandbox == Some(true)
                || self.sandbox_backend.is_some()
                || cfg.sandbox_backend.is_some()
                || self.sandbox_profile.is_some()
                || cfg.sandbox_profile.is_some()
                || !cfg.sandbox_read_roots.is_empty()
                || !cfg.sandbox_write_roots.is_empty()
                || !cfg.sandbox_home_mounts.is_empty())
    }

    /// The existing directories that get BOTH file-tool access and a shell
    /// sandbox write root: every `--add-workspace-dir`, plus every `--add-dir`
    /// when `add_dir_tool_access` is on (mini-agent-nvnkx.71). Canonical,
    /// absolute and deduplicated; a missing directory is skipped (the caller
    /// reports it).
    pub fn workspace_dirs(&self, cfg: &config::Config) -> Vec<std::path::PathBuf> {
        let skills_dirs: &[std::path::PathBuf] = if cfg.add_dir_tool_access.unwrap_or(false) {
            &self.add_dir
        } else {
            &[]
        };
        let mut dirs: Vec<std::path::PathBuf> = Vec::new();
        for dir in self.add_workspace_dir.iter().chain(skills_dirs) {
            let absolute = if dir.is_absolute() {
                dir.clone()
            } else if let Ok(cwd) = std::env::current_dir() {
                cwd.join(dir)
            } else {
                continue;
            };
            if let Ok(canonical) = absolute.canonicalize()
                && canonical.is_dir()
                && !dirs.contains(&canonical)
            {
                dirs.push(canonical);
            }
        }
        dirs
    }

    /// Add [`Self::workspace_dirs`] to `cfg.sandbox_write_roots` so the shell
    /// sandbox can write there. Call before the managed policy is applied so
    /// an administrator's `allowed_roots` clamp covers these roots too.
    pub fn apply_workspace_dirs(&self, cfg: &mut config::Config) {
        for dir in self.workspace_dirs(cfg) {
            if !cfg.sandbox_write_roots.contains(&dir) {
                cfg.sandbox_write_roots.push(dir);
            }
        }
        for dir in self.add_workspace_dir.iter() {
            if !dir.is_dir() {
                cfg.load_warnings.push(format!(
                    "--add-workspace-dir {} is not an existing directory and was ignored",
                    dir.display()
                ));
            }
        }
    }

    pub fn resolve_sandbox_backend(&self, cfg: &config::Config) -> String {
        self.sandbox_backend
            .clone()
            .or_else(|| cfg.sandbox_backend.clone())
            .unwrap_or_else(default_sandbox_backend)
    }

    /// Makes the relative file arguments absolute against `base` (the
    /// directory the command was launched from). Called before
    /// `project_root_discovery` changes the process directory, so `--add-dir
    /// ./x`, `--image a.png`, `--output-schema`, `--loop-plan`, `--log-file`,
    /// `--import-agent-skill`, `--import-learned-skill`,
    /// `--distill-learned-skill-out`, `--sandbox-toolchain-root` and
    /// `--wt-base-dir` keep meaning "relative to where I typed the command". `~`-prefixed
    /// entries of `--add-dir`, `--image`, `--output-schema` and `--log-file` are
    /// home-expanded here (a shell does not expand `--flag=~/x`); the other
    /// flags leave `~` for their own home expansion.
    pub fn absolutize_launch_paths(&mut self, base: &std::path::Path) {
        fn fix(path: &mut std::path::PathBuf, base: &std::path::Path) {
            if path.is_relative() && !path.starts_with("~") {
                *path = base.join(&*path);
            }
        }
        fn fix_home(path: &mut std::path::PathBuf, base: &std::path::Path) {
            if path.starts_with("~")
                && let Some(text) = path.to_str()
            {
                let expanded = crate::fs::expand_tilde(text);
                *path = std::path::PathBuf::from(expanded);
            }
            fix(path, base);
        }
        self.add_dir.iter_mut().for_each(|p| fix_home(p, base));
        self.add_workspace_dir
            .iter_mut()
            .for_each(|p| fix_home(p, base));
        self.image.iter_mut().for_each(|p| fix_home(p, base));
        self.output_schema
            .iter_mut()
            .for_each(|p| fix_home(p, base));
        self.log_file.iter_mut().for_each(|p| fix_home(p, base));
        #[cfg(feature = "agent-skills")]
        self.import_agent_skill
            .iter_mut()
            .for_each(|p| fix(p, base));
        #[cfg(feature = "skills")]
        self.import_learned_skill
            .iter_mut()
            .for_each(|p| fix(p, base));
        #[cfg(feature = "skills")]
        self.distill_learned_skill_out
            .iter_mut()
            .for_each(|p| fix(p, base));
        self.sandbox_toolchain_roots
            .iter_mut()
            .for_each(|p| fix(p, base));
        #[cfg(feature = "loop")]
        self.loop_plan.iter_mut().for_each(|p| fix(p, base));
        // CLI value only: the config `wt-base-dir` stays config-relative.
        #[cfg(feature = "git-worktree")]
        if let Some(dir) = self.wt_base_dir.as_mut()
            && !dir.starts_with('~')
        {
            let mut path = std::path::PathBuf::from(&*dir);
            fix(&mut path, base);
            *dir = path.to_string_lossy().into_owned();
        }
    }

    /// Effective `sandbox-toolchain-roots`: CLI entries replace the
    /// configured list, which replaces the built-in default.
    pub fn resolve_sandbox_toolchain_roots(&self, cfg: &config::Config) -> Vec<std::path::PathBuf> {
        if !self.sandbox_toolchain_roots.is_empty() {
            self.sandbox_toolchain_roots.clone()
        } else if let Some(roots) = &cfg.sandbox_toolchain_roots {
            roots.clone()
        } else {
            crate::sandbox::default_sandbox_read_roots()
        }
    }

    pub fn resolve_sandbox_network(&self, cfg: &config::Config) -> crate::sandbox::SandboxNetwork {
        self.sandbox_network
            .or(cfg.sandbox_network)
            .unwrap_or_default()
    }

    pub fn resolve_sandbox_profile(&self, cfg: &config::Config) -> crate::sandbox::SandboxProfile {
        self.sandbox_profile
            .or(cfg.sandbox_profile)
            .unwrap_or_default()
    }

    pub fn resolve_windows_appcontainer_read_roots(
        &self,
        cfg: &config::Config,
    ) -> Vec<std::path::PathBuf> {
        if self.windows_appcontainer_read_roots.is_empty() {
            cfg.windows_appcontainer_read_roots.clone()
        } else {
            self.windows_appcontainer_read_roots.clone()
        }
    }

    pub fn resolve_windows_appcontainer_write_roots(
        &self,
        cfg: &config::Config,
    ) -> Vec<std::path::PathBuf> {
        if self.windows_appcontainer_write_roots.is_empty() {
            cfg.windows_appcontainer_write_roots.clone()
        } else {
            self.windows_appcontainer_write_roots.clone()
        }
    }

    pub fn resolve_shell(&self, cfg: &config::Config) -> String {
        self.shell
            .clone()
            .or_else(|| cfg.shell.clone())
            .unwrap_or_else(|| {
                if cfg!(target_os = "windows") {
                    let path = std::env::var_os("PATH").unwrap_or_default();
                    default_windows_shell(
                        std::env::split_paths(&path),
                        |candidate| candidate.is_file(),
                        self.resolve_sandbox(cfg),
                    )
                } else {
                    "bash".to_string()
                }
            })
    }

    pub fn resolve_edit_system(&self, cfg: &config::Config) -> EditSystem {
        self.edit_system.or(cfg.edit_system).unwrap_or_default()
    }

    #[cfg(feature = "git-worktree")]
    pub fn resolve_wt_auto_merge(&self, cfg: &config::Config) -> bool {
        self.wt_auto_merge || self.parallel || cfg.wt_auto_merge.unwrap_or(false)
    }

    #[cfg(feature = "git-worktree")]
    pub fn resolve_wt_base_dir(&self, cfg: &config::Config) -> Option<std::path::PathBuf> {
        self.wt_base_dir
            .clone()
            .or_else(|| cfg.wt_base_dir.clone())
            .map(std::path::PathBuf::from)
    }

    #[cfg(feature = "advisor")]
    pub fn resolve_advisor_enabled(&self, cfg: &config::Config) -> bool {
        if let Some(ref ac) = cfg.advisor {
            self.advisor || ac.enabled
        } else {
            self.advisor
        }
    }

    #[cfg(feature = "advisor")]
    pub fn resolve_advisor_model(&self, cfg: &config::Config) -> String {
        self.advisor_model
            .clone()
            .or_else(|| {
                cfg.advisor
                    .as_ref()
                    .and_then(|a| a.model.clone())
                    .map(|m| m.to_string())
            })
            .unwrap_or_else(|| "deepseek-v4-pro".to_string())
    }

    #[cfg(feature = "advisor")]
    pub fn resolve_advisor_max_uses(&self, cfg: &config::Config) -> Option<usize> {
        self.advisor_max_uses
            .or_else(|| cfg.advisor.as_ref().and_then(|a| a.max_uses))
            .filter(|&limit| limit != 0)
    }

    #[cfg(feature = "advisor")]
    pub fn resolve_advisor_failure_threshold(&self, cfg: &config::Config) -> u32 {
        self.advisor_failure_threshold
            .or_else(|| cfg.advisor.as_ref().and_then(|a| a.failure_threshold))
            .unwrap_or(config::DEFAULT_ADVISOR_FAILURE_THRESHOLD)
    }

    #[cfg(feature = "advisor")]
    pub fn resolve_advisor_human_handoff(&self, cfg: &config::Config) -> bool {
        self.advisor_human_handoff.unwrap_or_else(|| {
            cfg.advisor
                .as_ref()
                .map(|a| a.human_handoff)
                .unwrap_or(false)
        })
    }

    #[cfg(feature = "advisor")]
    pub fn resolve_advisor_kilobytes_limit(&self, cfg: &config::Config) -> u32 {
        self.advisor_kilobytes_limit
            .or_else(|| cfg.advisor.as_ref().map(|a| a.advisor_kilobytes_limit))
            .unwrap_or(256)
    }
}

/// Names the builder registers itself (from its single reserved-name
/// registry), excluding the MCP meta tools: allowlisting only these must not
/// connect MCP servers.
#[cfg(feature = "mcp")]
fn is_non_mcp_builtin_tool_name(name: &str) -> bool {
    !matches!(
        name,
        "mcp_search" | "list_mcp_resources" | "read_mcp_resource"
    ) && crate::agent::builder::is_reserved_builtin_tool_name(name)
}

fn canonical_tool_name(name: &str) -> &str {
    if name == "bash" { "shell" } else { name }
}

pub fn write_completions(
    shell: clap_complete::Shell,
    output: &mut dyn std::io::Write,
) -> std::io::Result<()> {
    let mut script = Vec::new();
    clap_complete::generate(
        shell,
        &mut Cli::command(),
        crate::product::PUBLIC_NAME,
        &mut script,
    );
    output.write_all(&script)
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_default_shell_prefers_pwsh_then_powershell_then_cmd() {
        use std::path::{Path, PathBuf};
        let dirs = || vec![PathBuf::from("a"), PathBuf::from("b")];
        let only = |present: &'static [&'static str]| {
            move |path: &Path| present.iter().any(|name| path == Path::new(name))
        };
        assert_eq!(
            super::default_windows_shell(dirs(), only(&["b/pwsh.exe", "a/powershell.exe"]), false),
            "pwsh.exe"
        );
        assert_eq!(
            super::default_windows_shell(dirs(), only(&["a/powershell.exe"]), false),
            "powershell.exe"
        );
        assert_eq!(
            super::default_windows_shell(dirs(), only(&[]), false),
            "cmd.exe"
        );
        // Contained: Windows PowerShell 5.1 does not work in the AppContainer.
        assert_eq!(
            super::default_windows_shell(dirs(), only(&["a/powershell.exe"]), true),
            "cmd.exe"
        );
        assert_eq!(
            super::default_windows_shell(dirs(), only(&["b/pwsh.exe", "a/powershell.exe"]), true),
            "pwsh.exe"
        );
    }

    #[test]
    fn shell_help_names_the_real_windows_default_order() {
        let help = <super::Cli as clap::CommandFactory>::command()
            .get_arguments()
            .find(|arg| arg.get_id() == "shell")
            .and_then(|arg| arg.get_help().map(ToString::to_string))
            .expect("--shell help");
        assert!(!help.contains("cmd.exe (default)"));
        let (pwsh, power, cmd) = (
            help.find("pwsh.exe, else").unwrap(),
            help.find("powershell.exe, else").unwrap(),
            help.find("else cmd.exe").unwrap(),
        );
        assert!(pwsh < power && power < cmd);
    }

    #[test]
    fn launch_paths_become_absolute_against_the_launch_dir() {
        let mut cli = Cli::try_parse_from([
            "mini-agent",
            "-p",
            "--add-dir",
            "./x",
            "--add-dir",
            "~/h",
            "--add-dir",
            "/abs",
            "-i",
            "a.png",
            "--output-schema",
            "s.json",
            "--sandbox-toolchain-root",
            "tools",
            "q",
        ])
        .unwrap();
        let base = std::path::Path::new("/launch/sub");
        cli.absolutize_launch_paths(base);
        assert_eq!(
            cli.add_dir,
            vec![
                base.join("./x"),
                std::path::PathBuf::from(crate::fs::expand_tilde("~/h")),
                std::path::PathBuf::from("/abs")
            ]
        );
        assert_eq!(cli.image, vec![base.join("a.png")]);
        assert_eq!(cli.output_schema, Some(base.join("s.json")));
        assert_eq!(cli.sandbox_toolchain_roots, vec![base.join("tools")]);
    }

    #[test]
    fn launch_paths_expand_home_for_equals_spelling() {
        let mut cli = Cli::try_parse_from([
            "mini-agent",
            "-p",
            "--log-file=~/a.log",
            "--image=~/a.png",
            "--output-schema=~/s.json",
            "--add-dir=~/d",
            "q",
        ])
        .unwrap();
        cli.absolutize_launch_paths(std::path::Path::new("/launch/sub"));
        let home = |rest: &str| std::path::PathBuf::from(crate::fs::expand_tilde(rest));
        assert_eq!(cli.log_file, Some(home("~/a.log")));
        assert_eq!(cli.image, vec![home("~/a.png")]);
        assert_eq!(cli.output_schema, Some(home("~/s.json")));
        assert_eq!(cli.add_dir, vec![home("~/d")]);
    }

    // mini-agent-nvnkx.71
    #[test]
    fn workspace_dirs_combine_the_dedicated_flag_and_the_add_dir_opt_in() {
        let base = std::env::temp_dir().join(format!("ws-dirs-{}", std::process::id()));
        let (ws, skills, missing) = (base.join("ws"), base.join("skills"), base.join("missing"));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&skills).unwrap();
        let cli = Cli::try_parse_from([
            "mini-agent",
            "--add-workspace-dir",
            ws.to_str().unwrap(),
            "--add-workspace-dir",
            missing.to_str().unwrap(),
            "--add-dir",
            skills.to_str().unwrap(),
            "q",
        ])
        .unwrap();
        let canonical = |dir: &std::path::Path| dir.canonicalize().unwrap();
        // --add-dir alone grants nothing.
        let mut cfg = config::Config::default();
        assert_eq!(cli.workspace_dirs(&cfg), vec![canonical(&ws)]);
        // With the opt-in it means the same as the dedicated flag.
        cfg.add_dir_tool_access = Some(true);
        assert_eq!(
            cli.workspace_dirs(&cfg),
            vec![canonical(&ws), canonical(&skills)]
        );
        cfg.sandbox_write_roots.push(canonical(&ws));
        cli.apply_workspace_dirs(&mut cfg);
        assert_eq!(
            cfg.sandbox_write_roots,
            vec![canonical(&ws), canonical(&skills)]
        );
        assert!(
            cfg.load_warnings
                .iter()
                .any(|warning| warning.contains("--add-workspace-dir")
                    && warning.contains("missing")),
            "{:?}",
            cfg.load_warnings
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn informational_commands_are_recognised() {
        assert!(
            !Cli::try_parse_from(["mini-agent"])
                .unwrap()
                .is_informational_command()
        );
        assert!(
            !Cli::try_parse_from(["mini-agent", "-p", "q"])
                .unwrap()
                .is_informational_command()
        );
        for flag in ["--print-config", "--tutor"] {
            assert!(
                Cli::try_parse_from(["mini-agent", flag])
                    .unwrap()
                    .is_informational_command()
            );
        }
    }

    #[test]
    fn misspelled_tool_allowlist_names_are_rejected_without_mcp_servers() {
        let cfg = config::Config::default();
        let parse = |tools: &str| Cli::try_parse_from(["mini-agent", "--tools", tools]).unwrap();
        assert!(
            parse("read,grep,bash")
                .validate_tool_allowlist(&cfg)
                .is_ok()
        );
        assert!(parse("").validate_tool_allowlist(&cfg).is_ok());
        let all_unknown = parse("reed,greb")
            .validate_tool_allowlist(&cfg)
            .unwrap_err();
        assert!(
            all_unknown
                .to_string()
                .contains("'reed' (did you mean 'read'?), 'greb'"),
            "{all_unknown}"
        );
        let mixed = parse("read,greb")
            .validate_tool_allowlist(&cfg)
            .unwrap_err();
        assert!(mixed.to_string().contains("'greb'") && !mixed.to_string().contains("'read'"));
        assert!(
            Cli::try_parse_from(["mini-agent"])
                .unwrap()
                .validate_tool_allowlist(&cfg)
                .is_ok()
        );
    }

    #[test]
    fn stream_json_companions_need_stream_json_output() {
        let parse = |args: &[&str]| {
            let mut line = vec!["mini-agent", "-p"];
            line.extend_from_slice(args);
            line.push("q");
            Cli::try_parse_command_line_from(line)
        };
        for flag in [
            &["--include-partial-messages"][..],
            &["--stream-json-schema", "claude"],
            &["--stream-json-preview-bytes", "512"],
            &["--input-format", "stream-json"],
            &["--output", "json", "--include-partial-messages"],
            &["--output", "stream-json", "--stream-json-control"],
            &[
                "--output",
                "stream-json",
                "--input-format",
                "text",
                "--stream-json-control",
            ],
        ] {
            let error = parse(flag).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::MissingRequiredArgument,
                "{flag:?}"
            );
        }
        for flag in [
            &["--output", "stream-json", "--include-partial-messages"][..],
            &["--output", "stream-json", "--stream-json-schema", "claude"],
            &["--output", "stream-json", "--input-format", "stream-json"],
            &[
                "--output",
                "stream-json",
                "--input-format",
                "stream-json",
                "--stream-json-control",
            ],
        ] {
            assert!(parse(flag).is_ok(), "{flag:?}");
        }
        assert!(Cli::try_parse_command_line_from(["mini-agent", "--pure-stdout"]).is_err());
    }

    #[test]
    fn free_form_value_flags_are_validated() {
        let parse = |args: &[&str]| {
            let mut line = vec!["mini-agent"];
            line.extend_from_slice(args);
            Cli::try_parse_from(line)
        };
        assert_eq!(
            parse(&["--log-level", "DEBUG"])
                .unwrap()
                .log_level
                .as_deref(),
            Some("debug")
        );
        assert!(parse(&["--log-level", "verbose"]).is_err());
        assert!(parse(&["--log-level", "warning"]).is_err());
        assert!(parse(&["--login", "openai"]).is_ok());
        assert!(parse(&["--login", "gemini"]).is_err());
        assert!(parse(&["--logout", "copilot"]).is_ok());
        assert!(parse(&["--logout", "gemini"]).is_err());
        assert!(parse(&["--logout", "anthropic"]).is_err());
        #[cfg(feature = "hooks")]
        {
            assert!(parse(&["--hooks-test", "shell", "--hooks-test-input", "{\"a\":1}"]).is_ok());
            assert!(parse(&["--hooks-test", "shell", "--hooks-test-input", "{oops"]).is_err());
        }
    }

    #[test]
    fn permission_mode_flags_are_mutually_exclusive() {
        let flags = [
            "--restrictive",
            "--read-only",
            "--guarded",
            "--accept-all",
            "--yolo",
            "--dangerously-skip-permissions",
        ];
        for (i, a) in flags.iter().enumerate() {
            assert!(Cli::try_parse_from(["mini-agent", a]).is_ok(), "{a}");
            for b in &flags[i + 1..] {
                let err = Cli::try_parse_from(["mini-agent", a, b]).unwrap_err();
                assert_eq!(
                    err.kind(),
                    clap::error::ErrorKind::ArgumentConflict,
                    "{a} {b}"
                );
            }
        }
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn mcp_login_flag_takes_a_server_and_excludes_provider_login() {
        let cli = Cli::try_parse_from(["mini-agent", "--mcp-login", "notion"]).unwrap();
        assert_eq!(cli.mcp_login.as_deref(), Some("notion"));
        assert!(Cli::try_parse_from(["mini-agent", "--mcp-login"]).is_err());
        assert!(
            Cli::try_parse_from(["mini-agent", "--mcp-login", "x", "--login", "openai"]).is_err()
        );
    }

    #[cfg(feature = "agent-skills")]
    #[test]
    fn launch_paths_cover_agent_skill_import() {
        let mut cli =
            Cli::try_parse_from(["mini-agent", "--import-agent-skill", "./my-skill"]).unwrap();
        let base = std::path::Path::new("/launch/sub");
        cli.absolutize_launch_paths(base);
        assert_eq!(cli.import_agent_skill, Some(base.join("./my-skill")));
    }

    #[cfg(feature = "git-worktree")]
    #[test]
    fn launch_paths_cover_wt_base_dir() {
        let base = std::path::Path::new("/launch/sub");
        let mut cli = Cli::try_parse_from(["mini-agent", "--wt-base-dir", "../wt"]).unwrap();
        cli.absolutize_launch_paths(base);
        assert_eq!(
            cli.wt_base_dir.as_deref(),
            Some(base.join("../wt").to_str().unwrap())
        );
        let mut cli = Cli::try_parse_from(["mini-agent", "--wt-base-dir", "~/wt"]).unwrap();
        cli.absolutize_launch_paths(base);
        assert_eq!(cli.wt_base_dir.as_deref(), Some("~/wt"));
        let mut cli = Cli::try_parse_from(["mini-agent", "--wt-base-dir", "/abs/wt"]).unwrap();
        cli.absolutize_launch_paths(base);
        assert_eq!(cli.wt_base_dir.as_deref(), Some("/abs/wt"));
    }

    #[cfg(feature = "skills")]
    #[test]
    fn launch_paths_cover_learned_skill_options() {
        let mut cli =
            Cli::try_parse_from(["mini-agent", "--import-learned-skill", "learned"]).unwrap();
        let base = std::path::Path::new("/launch/sub");
        cli.absolutize_launch_paths(base);
        assert_eq!(cli.import_learned_skill, Some(base.join("learned")));
        let mut cli = Cli::try_parse_from([
            "mini-agent",
            "--distill-learned-skill",
            "s",
            "t",
            "--distill-learned-skill-out",
            "out.json",
        ])
        .unwrap();
        cli.absolutize_launch_paths(base);
        assert_eq!(cli.distill_learned_skill_out, Some(base.join("out.json")));
    }

    #[test]
    fn image_flag_is_repeatable_and_needs_print() {
        let cli = Cli::try_parse_from(["mini-agent", "-p", "-i", "a.png", "--image", "b.png", "q"])
            .unwrap();
        assert_eq!(
            cli.image,
            vec![
                std::path::PathBuf::from("a.png"),
                std::path::PathBuf::from("b.png")
            ]
        );
        assert!(Cli::try_parse_from(["mini-agent", "-i", "a.png"]).is_err());
    }

    #[test]
    fn output_format_is_a_hidden_alias_of_output() {
        for flag in ["--output", "--output-format"] {
            let cli = Cli::try_parse_from(["mini-agent", "-p", flag, "stream-json", "hi"]).unwrap();
            assert!(
                matches!(cli.output, Some(OutputFormat::StreamJson)),
                "{flag}"
            );
        }
        let joined =
            Cli::try_parse_from(["mini-agent", "-p", "--output-format=json", "hi"]).unwrap();
        assert!(matches!(joined.output, Some(OutputFormat::Json)));
        // Same constraints as --output: needs -p, rejects unknown formats.
        assert!(Cli::try_parse_from(["mini-agent", "--output-format", "json"]).is_err());
        assert!(Cli::try_parse_from(["mini-agent", "-p", "--output-format", "xml", "hi"]).is_err());
        let help = <Cli as clap::CommandFactory>::command()
            .render_long_help()
            .to_string();
        assert!(
            !help.contains("output-format"),
            "alias stays hidden from --help"
        );
    }

    #[test]
    fn response_max_tokens_follows_the_catalog_output_ceiling() {
        use super::{DEFAULT_MAX_TOKENS_CEILING, FALLBACK_MAX_TOKENS, resolve_response_max_tokens};
        let (provider, model, ceiling) = crate::models_catalog::catalog_entries("anthropic")
            .unwrap()
            .iter()
            .find_map(|entry| {
                crate::models_catalog::model_max_output("anthropic", &entry.id)
                    .filter(|&tokens| tokens > DEFAULT_MAX_TOKENS_CEILING)
                    .map(|tokens| ("anthropic", entry.id.clone(), tokens))
            })
            .expect("a catalog model with a large output ceiling");
        // Unset: the model's own ceiling, bounded by the 32k default.
        assert_eq!(
            resolve_response_max_tokens(None, provider, &model),
            DEFAULT_MAX_TOKENS_CEILING
        );
        // Explicit values are honoured but clamped to what the model accepts.
        assert_eq!(
            resolve_response_max_tokens(Some(1_000), provider, &model),
            1_000
        );
        assert_eq!(
            resolve_response_max_tokens(Some(u64::MAX), provider, &model),
            ceiling
        );
        // A model with a small ceiling gets that ceiling, not a 400.
        let (small_provider, small_model, small) = ["anthropic", "openai", "gemini"]
            .into_iter()
            .flat_map(|provider| {
                crate::models_catalog::catalog_entries(provider)
                    .unwrap()
                    .iter()
                    .map(move |entry| (provider, entry.id.clone()))
            })
            .find_map(|(provider, id)| {
                crate::models_catalog::model_max_output(provider, &id)
                    .filter(|&tokens| tokens < DEFAULT_MAX_TOKENS_CEILING)
                    .map(|tokens| (provider, id, tokens))
            })
            .expect("a catalog model with a small output ceiling");
        assert_eq!(
            resolve_response_max_tokens(None, small_provider, &small_model),
            small
        );
        // Unknown models keep the historical fallback.
        assert_eq!(
            resolve_response_max_tokens(None, "ollama", "llama-local"),
            FALLBACK_MAX_TOKENS
        );
        assert_eq!(
            resolve_response_max_tokens(Some(100_000), "ollama", "llama-local"),
            100_000
        );
    }

    #[test]
    fn long_version_reports_exact_build_identity_without_startup() {
        use clap::Parser;
        let error = super::Cli::try_parse_from(["mini-agent", "--version"]).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayVersion);
        let version = error.to_string();
        assert!(version.contains(env!("CARGO_PKG_VERSION")));
        assert!(version.contains(env!("MINI_AGENT_BUILD_FINGERPRINT")));
        assert!(version.contains(env!("MINI_AGENT_BUILD_TARGET")));
    }
    use clap::{CommandFactory, Parser};

    use super::{Cli, OutputFormat, default_sandbox_backend};
    use crate::config;

    #[test]
    fn system_prompt_arguments_load_bounded_utf8_once_and_preserve_literal_text() {
        let root = crate::tests::OwnedTestDirectory::new("system-prompt-cli");
        let path = root.path().join("instructions.txt");
        std::fs::write(&path, "PERSONA_SENTINEL\nétude").unwrap();
        let file = format!("@{}", path.display());
        let cli = Cli::try_parse_from([
            "mini-agent",
            "--system-prompt",
            &file,
            "--append-system-prompt",
            "APPEND_SENTINEL\nsecond line",
        ])
        .unwrap();
        assert_eq!(
            cli.system_prompt.as_deref(),
            Some("PERSONA_SENTINEL\nétude")
        );
        assert_eq!(
            cli.append_system_prompt.as_deref(),
            Some("APPEND_SENTINEL\nsecond line")
        );
        std::fs::write(&path, "changed later").unwrap();
        assert_eq!(cli.clone().system_prompt, cli.system_prompt);
        assert_eq!(
            cli.system_prompt.as_deref(),
            Some("PERSONA_SENTINEL\nétude")
        );

        let cap = crate::agent::builder::MAX_EXTRA_FILE_BYTES;
        std::fs::write(&path, vec![b'x'; cap]).unwrap();
        let boundary = Cli::try_parse_from(["mini-agent", "--system-prompt", &file]).unwrap();
        assert_eq!(boundary.system_prompt.unwrap().len(), cap);
        let directory = format!("@{}", root.path().display());
        let error = Cli::try_parse_from(["mini-agent", "--system-prompt", &directory]).unwrap_err();
        assert!(error.to_string().contains("not a regular file"));

        for contents in [
            vec![0xff],
            vec![b'x'; crate::agent::builder::MAX_EXTRA_FILE_BYTES + 1],
        ] {
            std::fs::write(&path, contents).unwrap();
            assert!(Cli::try_parse_from(["mini-agent", "--append-system-prompt", &file]).is_err());
        }
        std::fs::remove_file(&path).unwrap();
        assert!(Cli::try_parse_from(["mini-agent", "--system-prompt", &file]).is_err());
        assert!(Cli::try_parse_from(["mini-agent", "--system-prompt", "@"]).is_err());
        let empty = Cli::try_parse_from(["mini-agent", "--system-prompt", ""]).unwrap();
        assert_eq!(empty.system_prompt.as_deref(), Some(""));
    }

    #[test]
    fn shell_completion_scripts_cover_current_flags_for_every_supported_shell() {
        use clap::ValueEnum;
        for shell in clap_complete::Shell::value_variants() {
            let parsed = Cli::try_parse_command_line_from([
                "mini-agent",
                "--completions",
                &shell.to_string(),
            ])
            .unwrap();
            assert_eq!(parsed.completions, Some(*shell));
            let mut script = Vec::new();
            super::write_completions(*shell, &mut script).unwrap();
            let script = String::from_utf8(script).unwrap();
            assert!(script.contains("mini-agent"), "{shell}");
            // Fish represents long options without their leading dashes.
            assert!(script.contains("provider"), "{shell}");
            assert!(script.contains("completions"), "{shell}");
            assert!(script.contains("system-prompt"), "{shell}");
            assert!(script.contains("append-system-prompt"), "{shell}");
            assert_eq!(
                script.contains("js-runtime-check"),
                cfg!(feature = "js"),
                "{shell}"
            );
        }
    }

    #[test]
    fn shell_completion_generation_is_an_exclusive_local_command() {
        for args in [
            vec!["mini-agent", "--completions", "unknown"],
            vec!["mini-agent", "--completions", "zsh", "-p", "hello"],
            vec![
                "mini-agent",
                "--completions",
                "bash",
                "--provider",
                "openai",
            ],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
    }

    #[tokio::test]
    async fn shell_completion_command_ignores_ambient_model_choices_without_changing_normal_cli() {
        const CHILD: &str = "MINI_AGENT_TEST_COMPLETION_ENV";
        if std::env::var_os(CHILD).is_none() {
            // Clap reads process environment outside the fixture mutex. Give
            // this regression its own process instead of changing env beneath
            // concurrently executing parser/default-selection tests.
            let fixture = crate::tests::OwnedTestDirectory::new("local-cli-env");
            let fifo = fixture.path().join("prompt.fifo");
            #[cfg(unix)]
            drop(crate::tests::process_gate::ProcessGate::new(&fifo).unwrap());
            let mut completion_env_child =
                tokio::process::Command::new(std::env::current_exe().unwrap());
            completion_env_child.args([
                "--exact",
                "cli::tests::shell_completion_command_ignores_ambient_model_choices_without_changing_normal_cli",
                "--nocapture", "--test-threads=1",
            ]).env(CHILD, &fifo).env("MINI_AGENT_PROVIDER", "anthropic").env("MINI_AGENT_MODEL", "ambient-model");
            let output = crate::sandbox::Sandbox::new(false, "none")
                .output_built_command_with_limits(
                    completion_env_child,
                    crate::sandbox::CommandLimits {
                        timeout: std::time::Duration::from_secs(15),
                        stdout_bytes: 32 * 1024,
                        stderr_bytes: 32 * 1024,
                        combined_bytes: 64 * 1024,
                    },
                )
                .await
                .unwrap();
            assert_eq!(output.status, crate::sandbox::CommandStatus::Completed);
            assert!(
                output.exit_status.unwrap().success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("running 1 test"), "{stdout}");
            assert!(
                stdout.contains("test result: ok. 1 passed; 0 failed"),
                "{stdout}"
            );
            assert!(stdout.contains("cli::tests::shell_completion_command_ignores_ambient_model_choices_without_changing_normal_cli ... ok"), "{stdout}");
            return;
        }
        for flag in [
            vec!["mini-agent", "--completions", "zsh"],
            vec!["mini-agent", "--completions=bash"],
        ] {
            let cli = Cli::try_parse_command_line_from(flag).unwrap();
            assert!(cli.completions.is_some());
            assert!(cli.provider.is_none());
            assert!(cli.model.is_none());
        }
        assert!(
            Cli::try_parse_command_line_from([
                "mini-agent",
                "--completions",
                "zsh",
                "--model",
                "explicit"
            ])
            .is_err()
        );
        let cli = Cli::try_parse_command_line_from(["mini-agent", "-p", "--", "--completions=zsh"])
            .unwrap();
        assert!(cli.completions.is_none());
        assert_eq!(cli.provider.as_deref(), Some("anthropic"));
        assert_eq!(cli.model.as_deref(), Some("ambient-model"));
        #[cfg(unix)]
        {
            let fifo = std::env::var_os(CHILD).unwrap();
            let arg = format!("@{}", std::path::Path::new(&fifo).display());
            let error = Cli::try_parse_command_line_from(["mini-agent", "--system-prompt", &arg])
                .unwrap_err();
            assert!(error.to_string().contains("not a regular file"));
        }
    }

    /// The shipped default shape: OpenRouter with the deepseek quick model,
    /// plus an Anthropic quick model.
    const DEFAULT_LIKE_CONFIG: &str = r#"
provider = "openrouter"
model = "deepseek-v4-pro"

[quick_models.deepseek-v4-pro]
provider = "openrouter"
model = "deepseek/deepseek-v4-pro"
input_token_cost = 0.0
output_token_cost = 0.0

[quick_models.sonnet]
provider = "anthropic"
model = "claude-sonnet-test"
input_token_cost = 0.0
output_token_cost = 0.0
"#;

    // mini-agent-nvnkx.351: --model resolves a [quick_models] name like config.
    #[test]
    fn model_flag_resolves_a_quick_model_name() {
        let cfg: config::Config = toml::from_str(DEFAULT_LIKE_CONFIG).unwrap();
        let cli = Cli::try_parse_command_line_from(["mini-agent", "--model", "sonnet"]).unwrap();
        assert_eq!(
            cli.resolve_provider_and_model(&cfg),
            (
                compact_str::CompactString::new("anthropic"),
                compact_str::CompactString::new("claude-sonnet-test")
            )
        );
        // A raw model id is untouched, and --provider disables the lookup.
        let raw = Cli::try_parse_command_line_from(["mini-agent", "--model", "x/y"]).unwrap();
        assert!(raw.resolve_quick_model(&cfg).is_none());
        let pinned = Cli::try_parse_command_line_from([
            "mini-agent",
            "--provider",
            "openrouter",
            "--model",
            "sonnet",
        ])
        .unwrap();
        assert!(pinned.resolve_quick_model(&cfg).is_none());
        let both = Cli::try_parse_command_line_from([
            "mini-agent",
            "--model",
            "x",
            "--quick-model",
            "sonnet",
        ]);
        assert!(both.is_err());
    }

    // mini-agent-nvnkx.103: Claude Code spellings and --permission-mode.
    #[test]
    fn claude_code_flag_aliases_and_permission_mode() {
        let cli = Cli::try_parse_command_line_from([
            "mini-agent",
            "--max-turns",
            "7",
            "--allowedTools",
            "read:*",
            "--disallowed-tools",
            "shell:rm*",
            "--permission-mode",
            "readonly",
        ])
        .unwrap();
        assert_eq!(cli.max_agent_turns, Some(7));
        assert_eq!(cli.allow.len(), 1);
        assert_eq!(cli.deny.len(), 1);
        assert!(cli.read_only);
        for (mode, check) in [
            ("standard", (|c: &Cli| c.accept_all) as fn(&Cli) -> bool),
            ("restrictive", |c| c.restrictive),
            ("guarded", |c| c.guarded),
            ("yolo", |c| c.yolo),
        ] {
            let cli = Cli::try_parse_command_line_from(["mini-agent", "--permission-mode", mode])
                .unwrap();
            assert!(check(&cli), "{mode}");
        }
        assert!(
            Cli::try_parse_command_line_from([
                "mini-agent",
                "--permission-mode",
                "readonly",
                "--yolo"
            ])
            .is_err()
        );
    }

    #[test]
    fn accept_all_help_describes_standard_mode() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("Select standard mode"), "{help}");
        assert!(!help.contains("Auto-accept all operations within"));
    }

    // mini-agent-rgdf5: an unknown --quick-model is a usage error, never a
    // silent fall-through to the default provider/model.
    #[test]
    fn unknown_quick_model_is_rejected_with_available_names() {
        let cfg: config::Config = toml::from_str(DEFAULT_LIKE_CONFIG).unwrap();
        let typo = Cli::try_parse_from(["mini-agent", "--quick-model", "sonet"]).unwrap();
        let error = typo.validate_quick_model(&cfg).unwrap_err().to_string();
        assert!(error.contains("unknown quick model: 'sonet'"), "{error}");
        assert!(error.contains("sonnet"), "{error}");
        let ok = Cli::try_parse_from(["mini-agent", "--quick-model", "sonnet"]).unwrap();
        ok.validate_quick_model(&cfg).unwrap();
        Cli::default().validate_quick_model(&cfg).unwrap();
    }

    #[test]
    fn api_key_follows_the_resumed_session_provider_only() {
        let cfg = config::Config::default();
        let mut cli = Cli::try_parse_from(["mini-agent", "--api-key", "k"]).unwrap();
        let startup = cli.resolve_provider(&cfg);
        assert_eq!(cli.api_key_for(&cfg, &startup), Some("k"));
        assert_eq!(cli.api_key_for(&cfg, "resumed-p"), None);

        // A resumed session on provider P takes the key; the startup provider
        // and any quick-model/persona/advisor provider Q do not.
        cli.api_key_provider = Some(compact_str::CompactString::new("resumed-p"));
        assert_eq!(cli.api_key_for(&cfg, "resumed-p"), Some("k"));
        assert_eq!(cli.api_key_for(&cfg, "quick-q"), None);
        assert_eq!(cli.api_key_for(&cfg, &startup), None);
        assert_eq!(cli.scoped_api_key(&cfg).for_provider("quick-q"), None);
    }

    fn resolved(config: &str, args: &[&str], env: Option<&str>) -> (String, String) {
        let cfg: config::Config = toml::from_str(config).unwrap();
        let cli =
            Cli::try_parse_from(std::iter::once("mini-agent").chain(args.iter().copied())).unwrap();
        (
            cli.resolve_provider(&cfg).to_string(),
            cli.resolve_model_with_env(&cfg, env).to_string(),
        )
    }

    #[test]
    fn instruction_import_flag_tracks_agent_skills_not_learned_js_feature() {
        let parsed = Cli::try_parse_from(["mini-agent", "--import-agent-skill", "owned-package"]);
        assert_eq!(parsed.is_ok(), cfg!(feature = "agent-skills"));
        #[cfg(feature = "agent-skills")]
        assert_eq!(
            parsed.unwrap().import_agent_skill,
            Some(std::path::PathBuf::from("owned-package"))
        );
    }

    // mini-agent-jm8cf: `--provider X` must not keep another provider's model.
    // mini-agent-r2y6m: a typo in --edit-system is a usage error, not a
    // silent fall back to the default.
    #[test]
    fn edit_system_flag_rejects_unknown_values() {
        let error = Cli::try_parse_from(["mini-agent", "--edit-system", "hashedt"])
            .expect_err("an unknown edit system must be rejected");
        assert!(error.to_string().contains("unknown edit system"), "{error}");
        let cli = Cli::try_parse_from(["mini-agent", "--edit-system", "hashedit"]).unwrap();
        assert_eq!(
            cli.resolve_edit_system(&config::Config::default()),
            crate::config::types::EditSystem::Hashedit
        );
    }

    #[test]
    fn provider_override_uses_that_providers_default_model() {
        assert_eq!(
            resolved(DEFAULT_LIKE_CONFIG, &[], None),
            ("openrouter".into(), "deepseek/deepseek-v4-pro".into())
        );
        assert_eq!(
            resolved(DEFAULT_LIKE_CONFIG, &["--provider", "anthropic"], None),
            ("anthropic".into(), "claude-sonnet-test".into())
        );
        assert_eq!(
            resolved(DEFAULT_LIKE_CONFIG, &["--provider", "openai"], None),
            ("openai".into(), "gpt-6.1-sol".into())
        );
        // An explicit model always wins.
        assert_eq!(
            resolved(
                DEFAULT_LIKE_CONFIG,
                &["--provider", "anthropic", "--model", "claude-x"],
                None
            ),
            ("anthropic".into(), "claude-x".into())
        );
        // Editing only `provider` in the config file behaves the same way.
        let edited = DEFAULT_LIKE_CONFIG.replacen(
            "provider = \"openrouter\"\nmodel",
            "provider = \"anthropic\"\nmodel",
            1,
        );
        assert_eq!(
            resolved(&edited, &[], None),
            ("anthropic".into(), "claude-sonnet-test".into())
        );
    }

    #[test]
    fn configured_model_is_kept_for_its_own_provider() {
        let raw = "provider = \"anthropic\"\nmodel = \"claude-pinned\"\n";
        assert_eq!(
            resolved(raw, &[], None),
            ("anthropic".into(), "claude-pinned".into())
        );
        assert_eq!(
            resolved(raw, &["--provider", "anthropic"], None),
            ("anthropic".into(), "claude-pinned".into())
        );
        // A quick-model name with no configured provider selects its provider.
        let quick_only = DEFAULT_LIKE_CONFIG
            .replacen("provider = \"openrouter\"\n", "", 1)
            .replacen("model = \"deepseek-v4-pro\"", "model = \"sonnet\"", 1);
        assert_eq!(
            resolved(&quick_only, &[], None),
            ("anthropic".into(), "claude-sonnet-test".into())
        );
    }

    #[test]
    fn startup_and_provider_switch_share_the_same_model_default() {
        for configuration in [
            "",
            DEFAULT_LIKE_CONFIG,
            "provider = 'anthropic'\nmodel = 'claude-pinned'",
            "[custom_providers.gateway]\nprovider_type = 'openai'\nbase_url = 'https://example.test/v1'\nmodel = 'gateway-default'",
            "provider = 'openrouter'\nmodel = 'z-selected'\n[quick_models.a-first]\nprovider = 'openrouter'\nmodel = 'first'\n[quick_models.z-selected]\nprovider = 'openrouter'\nmodel = 'selected'\ninput_token_cost = 2.0\noutput_token_cost = 10.0",
            "[quick_models.deepseek-v4-pro]\nprovider = 'openrouter'\nmodel = 'pro'\n[quick_models.deepseek-v4-flash]\nprovider = 'openrouter'\nmodel = 'flash'",
        ] {
            let cfg: config::Config = toml::from_str(configuration).unwrap();
            for provider in [
                "openrouter",
                "anthropic",
                "openai",
                "gemini",
                "google",
                "ollama",
                "gateway",
            ] {
                if let Some((switch_model, _)) =
                    crate::provider::default_model_for_provider(provider, &cfg)
                {
                    let cli = Cli::try_parse_from(["mini-agent", "--provider", provider]).unwrap();
                    assert_eq!(
                        cli.resolve_model_with_env(&cfg, None).as_str(),
                        switch_model,
                        "startup and /provider disagree for {provider} in {configuration:?}"
                    );
                }
            }
        }
        let cfg: config::Config = toml::from_str("provider = 'openrouter'\nmodel = 'z-selected'\n[quick_models.a-first]\nprovider = 'openrouter'\nmodel = 'first'\n[quick_models.z-selected]\nprovider = 'openrouter'\nmodel = 'selected'\ninput_token_cost = 2.0\noutput_token_cost = 10.0").unwrap();
        assert_eq!(
            crate::provider::default_model_for_provider("openrouter", &cfg),
            Some(("selected".into(), Some((2.0, 10.0))))
        );
    }

    #[test]
    fn openrouter_model_env_applies_only_to_openrouter() {
        assert_eq!(
            resolved(DEFAULT_LIKE_CONFIG, &[], Some("vendor/env-model")),
            ("openrouter".into(), "vendor/env-model".into())
        );
        assert_eq!(
            resolved(
                DEFAULT_LIKE_CONFIG,
                &["--provider", "anthropic"],
                Some("vendor/env-model")
            ),
            ("anthropic".into(), "claude-sonnet-test".into())
        );
        assert_eq!(
            resolved(DEFAULT_LIKE_CONFIG, &[], Some("")),
            ("openrouter".into(), "deepseek/deepseek-v4-pro".into())
        );
    }

    #[cfg(feature = "advisor")]
    #[test]
    fn advisor_handoff_cli_config_precedence() {
        for (source, configured) in [
            ("", false),
            ("[advisor]", true),
            ("[advisor]\nhuman_handoff = false", false),
            ("[advisor]\nhuman_handoff = true", true),
        ] {
            let cfg: config::Config = toml::from_str(source).unwrap();
            for (args, explicit) in [
                (&[][..], None),
                (&["--advisor-human-handoff"][..], Some(true)),
                (&["--advisor-human-handoff=true"][..], Some(true)),
                (&["--advisor-human-handoff=false"][..], Some(false)),
            ] {
                let cli =
                    Cli::try_parse_from(std::iter::once("mini-agent").chain(args.iter().copied()))
                        .unwrap();
                assert_eq!(
                    cli.resolve_advisor_human_handoff(&cfg),
                    explicit.unwrap_or(configured),
                    "{source:?}, {args:?}"
                );
            }
        }
    }

    #[cfg(feature = "advisor")]
    #[test]
    fn advisor_context_limit_cli_config_precedence() {
        for (source, configured) in [
            ("", 256),
            ("[advisor]", 256),
            ("[advisor]\nadvisor_kilobytes_limit = 128", 128),
            ("[advisor]\nadvisor_kilobytes_limit = 0", 0),
        ] {
            let cfg: config::Config = toml::from_str(source).unwrap();
            for explicit in [None, Some(0u32), Some(256), Some(512), Some(u32::MAX)] {
                let mut args = vec!["mini-agent".to_owned()];
                if let Some(limit) = explicit {
                    args.extend(["--advisor-kilobytes-limit".to_owned(), limit.to_string()]);
                }
                let cli = Cli::try_parse_from(&args).unwrap();
                assert_eq!(
                    cli.resolve_advisor_kilobytes_limit(&cfg),
                    explicit.unwrap_or(configured),
                    "{source:?}, {args:?}"
                );
            }
        }
    }

    #[cfg(feature = "advisor")]
    #[test]
    fn advisor_failure_threshold_cli_config_precedence_and_validation() {
        for (source, expected) in [
            ("", 3),
            ("[advisor]", 3),
            ("[advisor]\nfailure_threshold = 0", 0),
            ("[advisor]\nfailure_threshold = 500", 500),
        ] {
            let cfg: config::Config = toml::from_str(source).unwrap();
            let cli = Cli::try_parse_from(["mini-agent"]).unwrap();
            assert_eq!(cli.resolve_advisor_failure_threshold(&cfg), expected);
            for value in ["0", "1", "3", "15"] {
                let cli = Cli::try_parse_from(["mini-agent", "--advisor-failure-threshold", value])
                    .unwrap();
                assert_eq!(
                    cli.resolve_advisor_failure_threshold(&cfg),
                    value.parse::<u32>().unwrap()
                );
                assert!(!cli.resolve_advisor_enabled(&cfg));
            }
        }
        for invalid in ["-1", "4294967296", "1.5"] {
            assert!(
                Cli::try_parse_from(["mini-agent", "--advisor-failure-threshold", invalid])
                    .is_err()
            );
            assert!(
                toml::from_str::<config::Config>(&format!(
                    "[advisor]\nfailure_threshold = {invalid}"
                ))
                .is_err()
            );
        }
    }

    #[cfg(feature = "advisor")]
    #[test]
    fn advisor_call_limit_cli_config_precedence() {
        for (source, configured) in [
            ("", None),
            ("[advisor]", Some(3)),
            ("[advisor]\nmax_uses = 0", None),
            ("[advisor]\nmax_uses = 7", Some(7)),
        ] {
            let cfg: config::Config = toml::from_str(source).unwrap();
            for (explicit, expected) in [
                (None, configured),
                (Some(0), None),
                (Some(3), Some(3)),
                (Some(9), Some(9)),
            ] {
                let mut args = vec!["mini-agent".to_owned()];
                if let Some(limit) = explicit {
                    args.extend(["--advisor-max-uses".to_owned(), limit.to_string()]);
                }
                let cli = Cli::try_parse_from(&args).unwrap();
                assert_eq!(
                    cli.resolve_advisor_max_uses(&cfg),
                    expected,
                    "{source:?}, {args:?}"
                );
            }
        }
    }

    #[test]
    fn print_output_format_defaults_to_text_and_accepts_json() {
        let text = Cli::try_parse_from(["mini-agent", "-p", "hello"]).unwrap();
        assert_eq!(text.output_format(), OutputFormat::Text);

        let json = Cli::try_parse_from(["mini-agent", "-p", "--output", "json", "hello"]).unwrap();
        assert_eq!(json.output_format(), OutputFormat::Json);
        assert!(json.is_headless());
        let stream = Cli::try_parse_from([
            "mini-agent",
            "-p",
            "--output",
            "stream-json",
            "--quiet",
            "hello",
        ])
        .unwrap();
        assert_eq!(stream.output_format(), OutputFormat::StreamJson);
        assert!(stream.quiet);
        for args in [
            vec!["mini-agent", "--quiet"],
            vec!["mini-agent", "--output", "stream-json", "hello"],
            vec![
                "mini-agent",
                "-p",
                "--output",
                "stream-json",
                "--pure-stdout",
                "hello",
            ],
            vec!["mini-agent", "-p", "--quiet", "--pure-stdout", "hello"],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
    }

    #[cfg(feature = "goal")]
    #[test]
    fn goal_resume_takes_a_new_bound_and_excludes_a_new_goal() {
        let cli = Cli::try_parse_from([
            "mini-agent",
            "--continue",
            "--goal-resume",
            "--goal-max-rounds",
            "80",
        ])
        .expect("resume with a new bound parses");
        assert!(cli.goal_args.goal_resume);
        assert_eq!(cli.goal_args.goal_max_rounds, Some(80));
        assert!(
            Cli::try_parse_from(["mini-agent", "--goal", "x", "--goal-resume"]).is_err(),
            "a new goal and a resume are different requests"
        );
    }

    /// Every goal flag parses, and the ones that only make sense alongside an
    /// objective say so rather than being accepted and quietly dropped.
    #[cfg(feature = "goal")]
    #[test]
    fn goal_flags_parse_and_the_dependent_ones_require_an_objective() {
        let cli = Cli::try_parse_from([
            "mini-agent",
            "--goal",
            "ship the parser",
            "--goal-done",
            "tests pass",
            "--goal-done",
            "docs updated",
            "--goal-check",
            "cargo test",
            "--goal-max-rounds",
            "12",
            "--goal-continuation",
            "restart",
            "--goal-replace",
        ])
        .expect("the full goal flag set parses");
        assert_eq!(cli.goal_args.goal.as_deref(), Some("ship the parser"));
        assert_eq!(cli.goal_args.goal_done, ["tests pass", "docs updated"]);
        assert_eq!(cli.goal_args.goal_check, ["cargo test"]);
        assert_eq!(cli.goal_args.goal_max_rounds, Some(12));
        assert_eq!(cli.goal_args.goal_continuation.as_deref(), Some("restart"));
        assert!(cli.goal_args.goal_replace);

        for orphan in [
            vec!["--goal-done", "tests pass"],
            vec!["--goal-check", "cargo test"],
            vec!["--goal-max-rounds", "12"],
            vec!["--goal-continuation", "restart"],
        ] {
            let args = std::iter::once("mini-agent").chain(orphan.iter().copied());
            assert!(
                Cli::try_parse_from(args).is_err(),
                "{orphan:?} without --goal must be refused, not ignored"
            );
        }

        // Only the documented modes; a typo must not silently mean "continue".
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--goal",
                "x",
                "--goal-continuation",
                "teleport"
            ])
            .is_err()
        );
    }

    #[test]
    fn structured_output_requires_print_and_conflicts_with_pure_stdout() {
        assert!(Cli::try_parse_from(["mini-agent", "--output", "json"]).is_err());
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "-p",
                "--output",
                "json",
                "--pure-stdout",
                "hello",
            ])
            .is_err()
        );
    }

    #[test]
    fn command_name_matches_canonical_cargo_binary() {
        assert_eq!(Cli::command().get_name(), "mini-agent");
    }

    #[test]
    fn tool_eligibility_honors_global_and_named_suppression() {
        let cfg = config::Config::default();
        let all = Cli::default();
        assert!(all.tool_is_eligible(&cfg, "bash"));
        assert!(all.tool_is_eligible(&cfg, "js"));
        assert!(all.general_sandbox_is_eligible(&cfg));

        let bash_only = Cli {
            tools: vec!["bash".to_string()],
            ..Cli::default()
        };
        assert!(bash_only.tool_is_eligible(&cfg, "bash"));
        assert!(!bash_only.tool_is_eligible(&cfg, "js"));
        assert!(bash_only.general_sandbox_is_eligible(&cfg));

        let js_only = Cli {
            tools: vec!["js".to_string()],
            ..Cli::default()
        };
        assert!(!js_only.tool_is_eligible(&cfg, "bash"));
        assert!(js_only.tool_is_eligible(&cfg, "js"));
        assert_eq!(
            js_only.general_sandbox_is_eligible(&cfg),
            cfg!(feature = "js")
        );

        let read_only = Cli {
            tools: vec!["read".to_string()],
            ..Cli::default()
        };
        assert!(!read_only.tool_is_eligible(&cfg, "bash"));
        assert!(!read_only.tool_is_eligible(&cfg, "js"));
        assert!(!read_only.general_sandbox_is_eligible(&cfg));

        let no_tools = Cli {
            no_tools: true,
            tools: vec!["bash".to_string(), "js".to_string()],
            ..Cli::default()
        };
        assert!(!no_tools.tool_is_eligible(&cfg, "bash"));
        assert!(!no_tools.tool_is_eligible(&cfg, "js"));
        assert!(!no_tools.general_sandbox_is_eligible(&cfg));

        #[cfg(feature = "mcp")]
        {
            assert!(all.mcp_is_eligible(&cfg));
            assert!(!read_only.mcp_is_eligible(&cfg));
            assert!(!bash_only.mcp_is_eligible(&cfg));
            assert!(!no_tools.mcp_is_eligible(&cfg));
            let mcp_only = Cli {
                tools: vec!["github_search".to_string()],
                ..Cli::default()
            };
            assert!(mcp_only.mcp_is_eligible(&cfg));
        }
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn builtin_only_allowlists_do_not_make_mcp_eligible() {
        let cfg = config::Config::default();
        for names in [
            vec!["git", "read"],
            vec!["notebook_edit"],
            vec!["job_status"],
            vec!["ask_user_question"],
            vec!["skills_search"],
            vec!["goal_report"],
            vec!["git", "notebook_edit", "job_status"],
        ] {
            let cli = Cli {
                tools: names.iter().map(|n| n.to_string()).collect(),
                ..Cli::default()
            };
            assert!(!cli.mcp_is_eligible(&cfg), "{names:?}");
        }
        let mixed = Cli {
            tools: vec!["git".to_string(), "github_search".to_string()],
            ..Cli::default()
        };
        assert!(mixed.mcp_is_eligible(&cfg));
        let meta = Cli {
            tools: vec!["mcp_search".to_string()],
            ..Cli::default()
        };
        assert!(meta.mcp_is_eligible(&cfg));
    }

    #[test]
    fn sandbox_backend_default_is_platform_appropriate_and_overridable() {
        let mut cli = Cli::default();
        let mut cfg = config::Config::default();
        assert_eq!(cli.resolve_sandbox_backend(&cfg), default_sandbox_backend());

        cfg.sandbox_backend = Some("configured".to_string());
        assert_eq!(cli.resolve_sandbox_backend(&cfg), "configured");

        cli.sandbox_backend = Some("command-line".to_string());
        assert_eq!(cli.resolve_sandbox_backend(&cfg), "command-line");
    }

    #[test]
    fn sandbox_toolchain_roots_default_then_config_then_cli_replace_each_other() {
        use std::path::PathBuf;
        let mut cli = Cli::default();
        let mut cfg = config::Config::default();
        let defaults = cli.resolve_sandbox_toolchain_roots(&cfg);
        assert_eq!(defaults, crate::sandbox::default_sandbox_read_roots());
        for expected in [
            if cfg!(target_os = "macos") {
                "/opt/homebrew/bin"
            } else {
                "/home/linuxbrew"
            },
            "~/.cargo/bin",
            "~/.local/bin",
            "~/.rustup",
        ] {
            assert!(defaults.contains(&PathBuf::from(expected)), "{expected}");
        }

        cfg.sandbox_toolchain_roots = Some(Vec::new());
        assert!(cli.resolve_sandbox_toolchain_roots(&cfg).is_empty());
        cfg.sandbox_toolchain_roots = Some(vec!["/opt/tools".into()]);
        assert_eq!(
            cli.resolve_sandbox_toolchain_roots(&cfg),
            vec![PathBuf::from("/opt/tools")]
        );

        cli.sandbox_toolchain_roots = vec!["/srv/cli".into()];
        assert_eq!(
            cli.resolve_sandbox_toolchain_roots(&cfg),
            vec![PathBuf::from("/srv/cli")]
        );
    }

    #[test]
    fn windows_appcontainer_roots_are_explicit_scoped_and_cli_overrides_config() {
        let mut cfg = config::Config {
            windows_appcontainer_read_roots: vec!["configured-read".into()],
            windows_appcontainer_write_roots: vec!["configured-write".into()],
            ..Default::default()
        };
        let mut cli = Cli::default();
        assert_eq!(
            cli.resolve_windows_appcontainer_read_roots(&cfg),
            vec![std::path::PathBuf::from("configured-read")]
        );
        assert_eq!(
            cli.resolve_windows_appcontainer_write_roots(&cfg),
            vec![std::path::PathBuf::from("configured-write")]
        );

        cli.windows_appcontainer_read_roots = vec!["cli-read".into()];
        cli.windows_appcontainer_write_roots = vec!["cli-write".into()];
        assert_eq!(
            cli.resolve_windows_appcontainer_read_roots(&cfg),
            vec![std::path::PathBuf::from("cli-read")]
        );
        assert_eq!(
            cli.resolve_windows_appcontainer_write_roots(&cfg),
            vec![std::path::PathBuf::from("cli-write")]
        );

        cfg.windows_appcontainer_read_roots.clear();
        cfg.windows_appcontainer_write_roots.clear();
        assert!(!cli.resolve_windows_appcontainer_read_roots(&cfg).is_empty());
    }

    #[test]
    fn sandbox_is_on_by_default_and_refusable() {
        let mut cli = Cli::default();
        let mut cfg = config::Config::default();
        assert!(cli.resolve_sandbox(&cfg));

        cfg.sandbox = Some(false);
        assert!(!cli.resolve_sandbox(&cfg));

        cli.sandbox = true;
        assert!(cli.resolve_sandbox(&cfg));

        // --no-sandbox is the escape hatch the startup error points users to,
        // so it has to outrank both the flag and the config.
        cli.no_sandbox = true;
        assert!(!cli.resolve_sandbox(&cfg));
        cfg.sandbox = Some(true);
        assert!(!cli.resolve_sandbox(&cfg));
    }

    #[test]
    fn selecting_a_sandbox_backend_is_an_explicit_fail_closed_request() {
        let cli = Cli {
            sandbox_backend: Some("selected-backend".to_string()),
            ..Cli::default()
        };
        assert!(cli.sandbox_explicitly_requested(&config::Config::default()));

        let cfg = config::Config {
            sandbox_backend: Some("configured-backend".to_string()),
            ..config::Config::default()
        };
        assert!(Cli::default().sandbox_explicitly_requested(&cfg));

        let refused = Cli {
            no_sandbox: true,
            sandbox_backend: Some("ignored-backend".to_string()),
            ..Cli::default()
        };
        assert!(!refused.sandbox_explicitly_requested(&cfg));
    }

    #[cfg(feature = "skills")]
    #[test]
    fn feedback_management_flags_require_complete_exclusive_actions() {
        let id = "a".repeat(64);
        for action in [
            vec!["--learned-skill-feedback-record", &id],
            vec!["--list-learned-skill-feedback", &id],
            vec![
                "--correct-learned-skill-feedback",
                &id,
                "1",
                "resolved",
                "mistaken_report",
            ],
        ] {
            let mut args = vec!["mini-agent"];
            args.extend(action);
            assert!(Cli::try_parse_from(&args).is_ok());
            for other in [
                vec!["--learned-skill-stats"],
                vec!["--promote-learned-skill", &id],
                vec!["--list-learned-skill-suites"],
                vec!["--distill-learned-skill", "session", "call"],
            ] {
                let mut conflicting = args.clone();
                conflicting.extend(other);
                assert!(Cli::try_parse_from(conflicting).is_err());
            }
        }
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--correct-learned-skill-feedback",
                &id,
                "1",
                "resolved"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from(["mini-agent", "--learned-skill-feedback-after", &id]).is_err()
        );
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--list-learned-skill-feedback",
                &id,
                "--learned-skill-feedback-after",
                &id
            ])
            .is_ok()
        );
    }

    #[cfg(feature = "skills")]
    #[test]
    fn learned_skill_operator_flags_require_complete_non_conflicting_inputs() {
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--learned-skill-feedback",
                &"a".repeat(64),
                "--learned-skill-feedback-kind",
                "severe",
                "--learned-skill-feedback-reason",
                "integrity",
                "--learned-skill-feedback-key",
                "feedback-1",
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["mini-agent", "--learned-skill-feedback", &"a".repeat(64),])
                .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--purge-learned-skill",
                &"a".repeat(64),
                "--compact-learned-skill-events",
            ])
            .is_err()
        );
        let imported =
            Cli::try_parse_from(["mini-agent", "--import-learned-skill", "skill.json"]).unwrap();
        assert_eq!(
            imported.import_learned_skill,
            Some(std::path::PathBuf::from("skill.json"))
        );
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--approve-learned-skill",
                &"b".repeat(64),
                "--reject-learned-skill",
                &"b".repeat(64),
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["mini-agent", "--install-learned-skill-seeds"]).is_ok());
        assert!(Cli::try_parse_from(["mini-agent", "--learned-skill-stats"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--learned-skill-stats",
                "--install-learned-skill-seeds",
            ])
            .is_err()
        );
        let listed = Cli::try_parse_from(["mini-agent", "--list-learned-skill-proposals"]).unwrap();
        assert!(listed.list_learned_skill_proposals);
        let promoted =
            Cli::try_parse_from(["mini-agent", "--promote-learned-skill", &"c".repeat(64)])
                .unwrap();
        assert_eq!(promoted.promote_learned_skill, Some("c".repeat(64)));
        for conflicting in [
            "--learned-skill-stats",
            "--list-learned-skill-proposals",
            "--compact-learned-skill-events",
            "--install-learned-skill-seeds",
        ] {
            assert!(
                Cli::try_parse_from([
                    "mini-agent",
                    "--promote-learned-skill",
                    &"c".repeat(64),
                    conflicting,
                ])
                .is_err(),
                "{conflicting} must conflict with --promote-learned-skill"
            );
        }
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--promote-learned-skill",
                &"c".repeat(64),
                "--activate-learned-skill",
                &"c".repeat(64),
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--list-learned-skill-proposals",
                "--approve-learned-skill",
                &"c".repeat(64),
            ])
            .is_err()
        );
    }

    #[cfg(feature = "skills")]
    #[test]
    fn learned_skill_purge_force_retire_proposal_and_json_flags_parse() {
        // Purge is destructive, so its override is only meaningful alongside it.
        assert!(Cli::try_parse_from(["mini-agent", "--purge-learned-skill-force"]).is_err());
        let forced = Cli::try_parse_from([
            "mini-agent",
            "--purge-learned-skill",
            &"a".repeat(64),
            "--purge-learned-skill-force",
        ])
        .unwrap();
        assert!(forced.purge_learned_skill_force);
        assert!(
            !Cli::try_parse_from(["mini-agent", "--purge-learned-skill", &"a".repeat(64)])
                .unwrap()
                .purge_learned_skill_force
        );

        let retired =
            Cli::try_parse_from(["mini-agent", "--retire-learned-skill", &"b".repeat(64)]).unwrap();
        assert_eq!(retired.retire_learned_skill, Some("b".repeat(64)));
        for conflicting in [
            "--purge-learned-skill",
            "--activate-learned-skill",
            "--promote-learned-skill",
        ] {
            assert!(
                Cli::try_parse_from([
                    "mini-agent",
                    "--retire-learned-skill",
                    &"b".repeat(64),
                    conflicting,
                    &"b".repeat(64),
                ])
                .is_err(),
                "{conflicting} must conflict with --retire-learned-skill"
            );
        }

        let queried =
            Cli::try_parse_from(["mini-agent", "--learned-skill-proposal", &"c".repeat(64)])
                .unwrap();
        assert_eq!(queried.learned_skill_proposal, Some("c".repeat(64)));
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--learned-skill-proposal",
                &"c".repeat(64),
                "--list-learned-skill-proposals",
            ])
            .is_err()
        );

        let id = "d".repeat(64);
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--list-learned-skill-suites",
                "--learned-skill-json"
            ])
            .unwrap()
            .list_learned_skill_suites
        );
        assert_eq!(
            Cli::try_parse_from(["mini-agent", "--disable-learned-skill-suite", &id])
                .unwrap()
                .disable_learned_skill_suite,
            Some(id.clone())
        );
        for new_mode in [
            vec!["--list-learned-skill-suites"],
            vec!["--disable-learned-skill-suite", id.as_str()],
        ] {
            for other_mode in [
                vec!["--learned-skill-stats"],
                vec!["--import-learned-skill", "package.json"],
                vec!["--reevaluate-learned-skill", id.as_str()],
                vec!["--distill-learned-skill", "session", "call"],
            ] {
                let mut args = vec!["mini-agent"];
                args.extend(new_mode.iter().copied());
                args.extend(other_mode);
                assert!(
                    Cli::try_parse_from(args).is_err(),
                    "suite operation must not be silently ignored"
                );
            }
        }
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--list-learned-skill-suites",
                "--disable-learned-skill-suite",
                &id
            ])
            .is_err()
        );

        // `--json` is a modifier, not a mode: it composes with any command.
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--install-learned-skill-seeds",
                "--learned-skill-json",
            ])
            .unwrap()
            .learned_skill_json
        );
        assert!(
            Cli::try_parse_from(["mini-agent", "--list-learned-skill-proposals", "--json"])
                .unwrap()
                .learned_skill_json
        );
        assert!(
            !Cli::try_parse_from(["mini-agent"])
                .unwrap()
                .learned_skill_json
        );
    }

    #[cfg(feature = "skills")]
    #[test]
    fn distill_learned_skill_takes_a_session_and_tool_call_and_conflicts_with_its_siblings() {
        let distilled = Cli::try_parse_from([
            "mini-agent",
            "--distill-learned-skill",
            "session-1",
            "toolu_01",
        ])
        .unwrap();
        assert_eq!(
            distilled.distill_learned_skill,
            Some(vec!["session-1".to_string(), "toolu_01".to_string()])
        );
        assert!(distilled.distill_learned_skill_out.is_none());

        // Both values are required: one identifier cannot name a tool call.
        assert!(
            Cli::try_parse_from(["mini-agent", "--distill-learned-skill", "session-1"]).is_err()
        );

        let redirected = Cli::try_parse_from([
            "mini-agent",
            "--distill-learned-skill",
            "session-1",
            "toolu_01",
            "--distill-learned-skill-out",
            "draft.json",
        ])
        .unwrap();
        assert_eq!(
            redirected.distill_learned_skill_out,
            Some(std::path::PathBuf::from("draft.json"))
        );
        // The destination is meaningless without the command that fills it.
        assert!(
            Cli::try_parse_from(["mini-agent", "--distill-learned-skill-out", "draft.json"])
                .is_err()
        );

        for conflicting in [
            "--learned-skill-stats",
            "--list-learned-skill-proposals",
            "--compact-learned-skill-events",
            "--install-learned-skill-seeds",
        ] {
            assert!(
                Cli::try_parse_from([
                    "mini-agent",
                    "--distill-learned-skill",
                    "session-1",
                    "toolu_01",
                    conflicting,
                ])
                .is_err(),
                "{conflicting} must conflict with --distill-learned-skill"
            );
        }
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "--distill-learned-skill",
                "session-1",
                "toolu_01",
                "--import-learned-skill",
                "package.json",
            ])
            .is_err(),
            "distillation writes the package --import-learned-skill later reads; they are two \
             separate operator steps"
        );
    }
}

#[cfg(test)]
mod compact_instruction_tests {
    use super::*;
    #[test]
    fn compact_preferences_require_print_and_reject_oversized_utf8() {
        let cli = Cli::try_parse_from([
            "mini-agent",
            "-p",
            "--compact-instructions",
            "preserve filenames",
            "hello",
        ])
        .unwrap();
        assert_eq!(
            cli.compact_instructions.as_deref(),
            Some("preserve filenames")
        );
        assert!(
            Cli::try_parse_from(["mini-agent", "--compact-instructions", "preserve filenames"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "-p",
                "--compact-instructions",
                &"é".repeat(2049),
                "hello"
            ])
            .is_err()
        );
        #[cfg(feature = "loop")]
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "-p",
                "--loop",
                "--compact-instructions",
                "filenames",
                "hello"
            ])
            .is_err()
        );
        #[cfg(feature = "acp")]
        assert!(
            Cli::try_parse_from([
                "mini-agent",
                "-p",
                "--acp",
                "--compact-instructions",
                "filenames",
                "hello"
            ])
            .is_err()
        );
    }
}

#[cfg(test)]
mod session_picker_cli_tests {
    use super::*;
    use clap::Parser;
    #[test]
    fn resume_all_is_explicit_and_cannot_conflict_with_continue() {
        let cli = Cli::try_parse_from(["mini-agent", "--resume", "--resume-all"]).unwrap();
        assert!(cli.resume && cli.resume_all);
        assert!(cli.resume_selection.is_none());
        assert!(Cli::try_parse_from(["mini-agent", "--resume-all"]).is_err());
        assert!(Cli::try_parse_from(["mini-agent", "--resume", "--continue"]).is_err());
    }
}

fn parse_usd_budget(value: &str) -> Result<f64, String> {
    let value = value
        .parse::<f64>()
        .map_err(|_| "USD budget must be finite and nonnegative".to_owned())?;
    crate::spend::validate_cap(Some(value))
        .map(|_| value)
        .map_err(|_| "USD budget must be finite and nonnegative".to_owned())
}

#[cfg(test)]
mod usd_budget_cli_tests {
    use super::*;
    use clap::Parser;
    #[test]
    fn usd_budget_cli_validation_and_precedence() {
        for bad in ["NaN", "inf", "-1", "text"] {
            assert!(Cli::try_parse_from(["mini-agent", "--max-budget-usd", bad]).is_err());
        }
        let cfg: config::Config =
            serde_json::from_value(serde_json::json!({"max_budget_usd":2.0})).unwrap();
        assert_eq!(
            Cli::parse_from(["mini-agent"])
                .resolve_max_budget_usd(&cfg)
                .unwrap(),
            Some(2.0)
        );
        assert_eq!(
            Cli::parse_from(["mini-agent", "--max-budget-usd", "0"])
                .resolve_max_budget_usd(&cfg)
                .unwrap(),
            Some(0.0)
        );
        assert!(
            serde_json::from_value::<config::Config>(serde_json::json!({"max_budget_usd":-1.0}))
                .is_err()
        );
        assert!(toml::from_str::<config::Config>("max_budget_usd = nan").is_err());
    }
}

#[cfg(all(test, any(feature = "acp", feature = "loop")))]
mod idle_exit_tests {
    use super::*;

    #[test]
    fn idle_exit_requires_a_server_and_positive_seconds() {
        assert!(Cli::try_parse_from(["mini-agent", "--idle-exit", "2"]).is_err());
        let mode = if cfg!(feature = "acp") {
            "--acp"
        } else {
            "--loop"
        };
        for invalid in ["0", "-1", "not-seconds"] {
            assert!(Cli::try_parse_from(["mini-agent", mode, "--idle-exit", invalid]).is_err());
        }
        let cli = Cli::try_parse_from(["mini-agent", mode, "--idle-exit", "2"]).unwrap();
        assert_eq!(cli.idle_exit_secs.unwrap().get(), 2);
        #[cfg(feature = "loop")]
        assert!(Cli::try_parse_from(["mini-agent", "--loop", "--idle-exit", "2"]).is_ok());
        #[cfg(feature = "acp")]
        assert!(Cli::try_parse_from(["mini-agent", "--acp", "--idle-exit", "2"]).is_ok());
    }
}

/// Response cap used when neither `--max-tokens` nor `max_tokens` is set and
/// the model's own output ceiling is unknown (custom gateways, Ollama).
pub const FALLBACK_MAX_TOKENS: u64 = 16_384;
/// Upper bound of the implicit default for models whose catalog output
/// ceiling is known; matches Claude Code's default of 32k output tokens.
pub const DEFAULT_MAX_TOKENS_CEILING: u64 = 32_000;

/// The per-response output-token cap. An explicit value is honoured but never
/// above the model's catalog output ceiling (which the provider would reject);
/// otherwise the default is `min(model ceiling, 32000)`, or 16384 when the
/// model is not in the catalog.
pub fn resolve_response_max_tokens(explicit: Option<u64>, provider: &str, model: &str) -> u64 {
    let model_max = crate::models_catalog::model_max_output(provider, model);
    match (explicit, model_max) {
        (Some(explicit), Some(model_max)) => explicit.min(model_max),
        (Some(explicit), None) => explicit,
        (None, Some(model_max)) => model_max.min(DEFAULT_MAX_TOKENS_CEILING),
        (None, None) => FALLBACK_MAX_TOKENS,
    }
}

/// Model round trips per user prompt when neither `--max-agent-turns` nor
/// `max_agent_turns` is set. Spend (`turn_token_budget`, `max_budget_usd`,
/// session token ceilings) is the primary safety net; this only stops a
/// runaway loop. Hitting it keeps completed work (mini-agent-d01h4).
pub(crate) const DEFAULT_MAX_AGENT_TURNS: usize = 1000;

/// Suffix of the turn-budget exhaustion error: what was kept and how to go on.
/// The typed marker for an exhausted `--max-agent-turns` budget, so headless
/// classifies the stop from the error rather than from its wording
/// (mini-agent-nvnkx.101).
#[derive(Debug)]
pub(crate) struct MaxTurnsStopped(pub String);

impl std::fmt::Display for MaxTurnsStopped {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for MaxTurnsStopped {}

pub(crate) const MAX_AGENT_TURNS_HINT: &str = " Completed tool work and messages are kept in the session; ask the agent to continue (or rerun with --continue), or raise max_agent_turns / --max-agent-turns.";

#[cfg(test)]
mod d01h4_tests {
    #[test]
    fn max_agent_turns_defaults_to_a_thousand_and_explicit_values_win() {
        let cli = super::Cli::default();
        let cfg = crate::config::Config::default();
        assert_eq!(cli.resolve_max_agent_turns(&cfg), 1000);
        let cfg = crate::config::Config {
            max_agent_turns: Some(7),
            ..Default::default()
        };
        assert_eq!(cli.resolve_max_agent_turns(&cfg), 7);
        assert!(super::MAX_AGENT_TURNS_HINT.contains("continue"));
    }
}

#[cfg(all(test, feature = "hooks"))]
mod hooks_trust_cli_tests {
    use super::*;

    #[test]
    fn hooks_trust_subcommand_maps_to_the_flag() {
        for (argv, mode) in [
            (&["mini-agent", "hooks", "trust", "--yes"][..], "yes"),
            (&["mini-agent", "hooks", "trust", "--list"][..], "list"),
            (&["mini-agent", "hooks", "trust"][..], "ask"),
        ] {
            let cli = Cli::try_parse_command_line_from(argv.iter().copied()).unwrap();
            assert_eq!(cli.hooks_trust.as_deref(), Some(mode), "{argv:?}");
            assert!(cli.is_informational_command());
        }
        let prompt =
            Cli::try_parse_command_line_from(["mini-agent", "hooks", "trust", "the", "docs"])
                .unwrap();
        assert_eq!(prompt.hooks_trust, None);
    }
}

#[cfg(test)]
mod config_trust_cli_tests {
    use super::*;

    #[test]
    fn trust_subcommand_maps_to_the_flag() {
        for (argv, mode) in [
            (&["mini-agent", "trust"][..], "ask"),
            (&["mini-agent", "trust", "--list"][..], "list"),
            (&["mini-agent", "trust", "--yes"][..], "yes"),
            (
                &["mini-agent", "trust", "--revoke", "/work/repo"][..],
                "revoke=/work/repo",
            ),
        ] {
            let cli = Cli::try_parse_command_line_from(argv.iter().copied()).unwrap();
            assert_eq!(cli.config_trust.as_deref(), Some(mode), "{argv:?}");
            assert!(cli.is_informational_command());
        }
        let prompt =
            Cli::try_parse_command_line_from(["mini-agent", "trust", "the", "docs"]).unwrap();
        assert_eq!(prompt.config_trust, None);
        let flag =
            Cli::try_parse_command_line_from(["mini-agent", "--trust-project-config", "-p", "x"])
                .unwrap();
        assert!(flag.trust_project_config);
    }
}
