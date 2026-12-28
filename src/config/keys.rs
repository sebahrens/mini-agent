//! The top-level config key catalogue: every key any build of mini-agent
//! owns, the Cargo feature that owns it, and its accepted alternative
//! spellings.
//!
//! `Config` is `#[serde(default)]` and keeps keys it does not own in its
//! flattened `preserved` map, so a misspelled key used to vanish without a
//! word — including restricting keys such as `permission-deny`. This table
//! lets loading tell three cases apart:
//!
//! * a key owned by the running build, which never reaches `preserved`;
//! * a key owned only by a build with other Cargo features (for example
//!   `mcp_servers` in a `--no-default-features` build), which is preserved
//!   silently so builds do not warn about each other's keys;
//! * a key no build knows, which is reported with the nearest known key.
//!
//! The aliases listed here must match the `#[serde(alias)]` attributes on
//! `Config`; `config_key_catalogue_*` tests pin that correspondence. Adding a
//! top-level `Config` field means adding it here too.

/// Structural editor contract. Dynamic object contents retain their runtime
/// validators; this schema never grants permission or certifies a command.
#[derive(Clone, Copy)]
pub(crate) enum ConfigShape {
    Any,
    Bool,
    Integer,
    Number,
    String,
    Strings,
    /// The string `all`, the string `none`, or an array of strings.
    AllNoneOrStrings,
    Object,
    StringMap,
    StringArrayMap,
    Enum(&'static [&'static str]),
    BoolOrInteger,
}

/// One top-level config key.
pub(crate) struct ConfigKey {
    /// The spelling `Config` serializes.
    pub(crate) name: &'static str,
    /// The Cargo feature that must be enabled for the running build to own
    /// this key, or `None` when every build owns it.
    pub(crate) feature: Option<&'static str>,
    /// Alternative spellings accepted on input and rewritten to `name`.
    pub(crate) aliases: &'static [&'static str],
    pub(crate) shape: ConfigShape,
    pub(crate) description: &'static str,
    pub(crate) restart_required: bool,
}

const fn key(name: &'static str) -> ConfigKey {
    ConfigKey {
        name,
        feature: None,
        aliases: &[],
        shape: ConfigShape::Any,
        description: "Saved configuration for this setting; applies after restart",
        restart_required: true,
    }
}

const fn aliased(name: &'static str, aliases: &'static [&'static str]) -> ConfigKey {
    ConfigKey {
        name,
        feature: None,
        aliases,
        shape: ConfigShape::Any,
        description: "Saved configuration for this setting; applies after restart",
        restart_required: true,
    }
}

const fn gated(feature: &'static str, name: &'static str) -> ConfigKey {
    ConfigKey {
        name,
        feature: Some(feature),
        aliases: &[],
        shape: ConfigShape::Any,
        description: "Saved configuration for this setting; applies after restart",
        restart_required: true,
    }
}

const fn gated_aliased(
    feature: &'static str,
    name: &'static str,
    aliases: &'static [&'static str],
) -> ConfigKey {
    ConfigKey {
        name,
        feature: Some(feature),
        aliases,
        shape: ConfigShape::Any,
        description: "Saved configuration for this setting; applies after restart",
        restart_required: true,
    }
}

impl ConfigKey {
    const fn described(mut self, description: &'static str) -> Self {
        self.description = description;
        self
    }
    const fn live(mut self) -> Self {
        self.restart_required = false;
        self
    }
    const fn shaped(mut self, shape: ConfigShape) -> Self {
        self.shape = shape;
        self
    }
}

/// Every top-level key of `Config` across all Cargo feature combinations.
pub(crate) const CONFIG_KEYS: &[ConfigKey] = &[
    key("model")
        .described("Default model identifier")
        .shaped(ConfigShape::String),
    key("provider")
        .described("Default provider or custom gateway")
        .shaped(ConfigShape::String),
    key("max_tokens")
        .described("Maximum response tokens")
        .shaped(ConfigShape::Integer),
    key("turn_token_budget").described("Cumulative fail-closed token budget for one agentic turn: the sum of input+output tokens across every completion call the turn makes.").shaped(ConfigShape::Integer),
    key("max_budget_usd")
        .described("Global spend ceiling in US dollars")
        .shaped(ConfigShape::Number),
    key("max_session_input_tokens")
        .described("Global session ceiling on observed input tokens (needs no prices)")
        .shaped(ConfigShape::Integer),
    key("max_session_total_tokens")
        .described("Global session ceiling on observed input plus output tokens (needs no prices)")
        .shaped(ConfigShape::Integer),
    key("cache_ttl").described("Owner-selected native Anthropic cache TTL. Project layers cannot alter this billing policy. Omission preserves manual five-minute caching.").shaped(ConfigShape::Enum(&["5m", "1h"])),
    key("temperature")
        .described("Sampling temperature")
        .shaped(ConfigShape::Number),
    key("extra_body").described("Provider-specific JSON shallow-merged into every completion request body as a global default.").shaped(ConfigShape::Any),
    key("reasoning").described("First-class reasoning controls for the OpenAI family: `effort` and `summary` map to the Responses API's `reasoning` object (and `effort` alone to Chat Completions' `reasoning_effort`),…").shaped(ConfigShape::Object),
    key("retry").shaped(ConfigShape::Object),
    key("models_catalog_refresh_days").described("Network refresh: at startup, when the model catalog cache is older than this many days, fetch models.dev in the background into the cache (used from the next start). Unset defaults to 7 days; 0 never fetches; /models catalog-refresh refreshes on demand.").shaped(ConfigShape::Integer),
    key("openrouter_pin_provider").described("OpenRouter only: after the first response of a model, send `provider.order = [that upstream host]` (fallbacks still allowed) on later requests so the host's implicit prompt cache is reused. Default true; set false to let OpenRouter route freely. A `provider` object in extra_body is never overridden.").shaped(ConfigShape::Bool),
    key("fallback_model").described("Same-provider model id or quick-model alias that a headless (-p) turn switches to when the primary fails with retries exhausted before any progress (overload, rate limit, 5xx). Never used for context, auth or budget errors. --fallback-model wins.").shaped(ConfigShape::String),
    key("fallback_interactive").described("Opt-in (default false): interactive and ACP turns also switch to fallback_model, for that turn only, when the primary model fails with retries exhausted before any progress. A one-line notice names both models. The fallback may be a quick-model alias on another provider in the TUI.").shaped(ConfigShape::Bool),
    key("provider_timeouts").described("Provider HTTP deadlines in seconds for built-in and custom providers: connect_timeout_secs (default 30) and stream_idle_timeout_secs (default 300, the wait for headers and between streamed events). A custom provider's own values win. Read at startup.").shaped(ConfigShape::Object),
    key("no_tools").shaped(ConfigShape::Bool),
    aliased("web-fetch-origins", &["web_fetch_origins"]).described("Exact permitted origins for native web retrieval; independent of JS fetch grants").shaped(ConfigShape::Strings),
    aliased("web-fetch-allow-http", &["web_fetch_allow_http"]).described("Permit native HTTP to safe public destinations").shaped(ConfigShape::Bool),
    aliased("web-fetch-local-origins", &["web_fetch_local_origins"]).described("User-config only: exact loopback/private origins web_fetch may reach after approval (e.g. http://localhost:3000, http://127.0.0.1:*); cloud metadata ranges stay denied").shaped(ConfigShape::Strings),
    aliased("web-search-provider", &["web_search_provider"]).described("Native search provider, exa or off").shaped(ConfigShape::Enum(&["exa", "off"])),
    aliased("hosted-web-search", &["hosted_web_search"]).described("Opt-in: use the Anthropic or OpenAI Responses provider-hosted web search instead of native Exa; bypasses per-call web_search permission").shaped(ConfigShape::Bool),
    aliased("hosted-web-search-allowed-domains", &["hosted_web_search_allowed_domains"]).described("Bare domains hosted web search may use (Anthropic and OpenAI Responses); at most 20; not with the block-list").shaped(ConfigShape::Strings),
    aliased("hosted-web-search-blocked-domains", &["hosted_web_search_blocked_domains"]).described("Bare domains hosted web search must not use (Anthropic only; OpenAI Responses withholds hosted search); at most 20").shaped(ConfigShape::Strings),
    aliased("hosted-web-search-max-uses", &["hosted_web_search_max_uses"]).described("Anthropic hosted web search max_uses per request, 1..=50 (default 5)").shaped(ConfigShape::Integer),
    aliased("hosted-web-search-cost-per-1k", &["hosted_web_search_cost_per_1k"]).described("USD per 1,000 provider-hosted web searches counted into cost and --max-budget-usd (default 10)").shaped(ConfigShape::Number),
    aliased("web-fetch-timeout-secs", &["web_fetch_timeout_secs"]).described("Total web_fetch deadline in seconds (DNS, approval, redirects, body). Default 30; clamped to 1..=300").shaped(ConfigShape::Integer),
    key("headless_questions").shaped(ConfigShape::Enum(&["error", "fail"])),
    key("headless_agent_mentions").described("Opt-in: resolve @agent:<name> mentions in -p and ACP prompts; an unknown name fails the request (needs the subagents feature)").shaped(ConfigShape::Bool),
    key("no_context_files")
        .described("Disable automatic instruction-file discovery")
        .shaped(ConfigShape::Bool),
    key("context_window")
        .described("Context token capacity")
        .shaped(ConfigShape::Integer),
    key("reserve_tokens").shaped(ConfigShape::Integer),
    key("keep_recent_tokens").shaped(ConfigShape::Integer),
    key("keep_recent_tool_results").described("Optional count-only pruning limit; omit to retain tool evidence until context-budget compaction.").shaped(ConfigShape::Integer),
    key("max_agent_turns").shaped(ConfigShape::Integer),
    key("cron_max_fires")
        .described("Fires each /cron entry may start before it is removed (default 24)")
        .shaped(ConfigShape::Integer),
    key("verify_command").described("Trusted operator command run before a tool-using turn may complete. Project-local values require the existing sensitive-config approval.").shaped(ConfigShape::String),
    key("format")
        .described("Formatter command templates by extension")
        .shaped(ConfigShape::StringMap),
    key("keys")
        .described("Keyboard actions and chord lists")
        .shaped(ConfigShape::StringArrayMap),
    key("running_input").described("Enter while running: queue (default) or steer at the next tool boundary").shaped(ConfigShape::String),
    key("vim_mode")
        .described("Enable modal input editing")
        .shaped(ConfigShape::Bool),
    gated("goal", "goal").described("Goal defaults. Benign: these only bound how long the harness keeps working, never what it is allowed to run.").shaped(ConfigShape::Object),
    gated("goal", "goal_checks").described("Commands that must exit zero before a goal may be reported complete.").shaped(ConfigShape::Strings),
    gated("goal", "goal_judge_model").described("A `quick_models` entry name to judge goal completion claims.").shaped(ConfigShape::String),
    key("session_title_model").described("A `quick_models` entry name that titles sessions for `--resume` and `/sessions` after their first exchange.").shaped(ConfigShape::String),
    key("compaction_model").described("A `quick_models` entry (same provider as the session) that runs compaction summaries instead of the session model. Unset uses the session model.").shaped(ConfigShape::String),
    key("compaction_timeout_secs").described("Seconds one compaction summarizer request may run (1-7200). Default: 300 scaled up with the summarizer input size, max 1800.").shaped(ConfigShape::Integer),
    key("verify_timeout_secs").described("Wall-clock bound for one verification attempt. Default: 300 seconds.").shaped(ConfigShape::Integer),
    key("verify_max_attempts").described("Total verification attempts within one agent turn. Default: 3; capped at 8 so a persistently failing command cannot loop indefinitely.").shaped(ConfigShape::Integer),
    key("max_text_file_size").shaped(ConfigShape::Integer),
    key("format_timeout_secs").described("Seconds one post-edit [format] command may run (default 10, clamped to 1-600).").shaped(ConfigShape::Integer),
    key("max_edit_file_size").described("Largest file edit/write/notebook_edit will change (default 16 MiB, or max_text_file_size if larger); independent of how much one read returns.").shaped(ConfigShape::Integer),
    key("file_checkpoints").described("/rewind file checkpoint limits: max_file_bytes (default: the edit/write size limit), max_total_bytes (64 MiB), max_records (2048), workspace_snapshots (\"auto\" | true | false: whole-workspace snapshot before a turn's first shell command so /rewind can undo shell changes).").shaped(ConfigShape::Object),
    key("max_read_lines").shaped(ConfigShape::Integer),
    key("max_bash_output_lines").shaped(ConfigShape::Integer),
    key("shell_timeout_secs").described("Foreground shell tool deadline. Other sandbox command classes retain their own limits; this does not alter brokered JavaScript spawn limits.").shaped(ConfigShape::Integer),
    key("shell_auto_background").described("Keep a foreground shell command that reaches its deadline running as a background job instead of killing it. Default: false.").shaped(ConfigShape::Bool),
    key("command_timeout_secs").described("Deadline of `!` commands in seconds, 1..=600. Default: 120.").shaped(ConfigShape::Integer),
    key("update_check").described("Opt-in anonymous release check, only during interactive startup.").shaped(ConfigShape::Bool),
    key("max_grep_results").shaped(ConfigShape::Integer),
    key("max_find_results").shaped(ConfigShape::Integer),
    key("max_list_dir_entries").shaped(ConfigShape::Integer),
    gated("subagents", "subagent_max_read_lines").shaped(ConfigShape::Integer),
    gated("subagents", "subagent_max_grep_results").shaped(ConfigShape::Integer),
    gated("subagents", "subagent_max_find_results").shaped(ConfigShape::Integer),
    gated("subagents", "subagent_max_list_dir_entries").shaped(ConfigShape::Integer),
    key("compact_enabled").shaped(ConfigShape::Bool),
    key("tool_result_spill_chars").described("Generic spill threshold (characters) for tool results without their own bound, e.g. MCP. Default: context window/10, clamped to 12000..50000.").shaped(ConfigShape::Integer),
    key("tool_result_spill_head_chars").described("Characters kept from the start of a spilled tool result. Default: threshold/6.").shaped(ConfigShape::Integer),
    key("api_key_commands").described("Per-provider trusted command (argv, no shell, 10 s default timeout, output never logged) that prints an API key or bearer token, cached for ttl_secs (default 300; 0 = only after a 401) and re-run once on a 401 before the request is resent. Applies to built-in and custom providers by name. Default: none; a project config can only set it after project trust.").shaped(ConfigShape::Object),
    key("user_instruction_files").described("Also read ~/.claude/CLAUDE.md and ~/.codex/AGENTS.md as user-level instructions after mini-agent's own global AGENTS.md, under the same context-file budget. Default: false; a project config can only set it after project trust.").shaped(ConfigShape::Bool),
    key("rule_external_symlinks").described("Follow .claude/rules and ~/.claude/rules symlinks (files, directories, and the rules directory itself) whose target is anywhere inside your home directory, for example a dotfiles repository; never into .git. Symlinks to targets inside the workspace always load. Default: false; a project config can only set it after project trust.").shaped(ConfigShape::Bool),
    key("skills_shell_placeholders").described("Rewrite !`command` spans in a skill run with /<name> into an instruction for the model to run the command with its shell tool (normal shell permission checks and sandbox apply; the harness never runs them). Default: true; false leaves the spans literal.").shaped(ConfigShape::Bool),
    key("context_files_max_bytes").described("Combined byte budget for root context files (AGENTS.md, CLAUDE.md, ARCHITECTURE.md). Default: the model's context window in tokens, clamped to 16384..524288.").shaped(ConfigShape::Integer),
    key("compact_restore_read_tokens").described("Token budget for re-attaching the newest file windows (up to 5) read before a compaction. Default: window/20 capped at 25000; 0 disables.").shaped(ConfigShape::Integer),
    key("tool_result_spill_tail_chars").described("Characters kept from the end of a spilled tool result. Default: threshold*2/3.").shaped(ConfigShape::Integer),
    key("repo_root_instruction_files").described("Also read AGENTS.md and CLAUDE.md from the enclosing git repository root and the directories down to the launch directory (outermost first, as inert text under the context-file budget). Executable project assets (.mcp.json, hooks, config, agents, skills) are never read from ancestors. Default: true; false reads only the launch directory.").shaped(ConfigShape::Bool),
    key("claude_project_agents").shaped(ConfigShape::Bool),
    key("claude_user_agents").shaped(ConfigShape::Bool),
    key("claude_user_commands").described("Read the user's ~/.claude/commands/*.md as custom slash commands, below mini-agent's own commands directory in priority. Default: true; false opts out. Restart required.").shaped(ConfigShape::Bool),
    key("mid_turn_compact_threshold").described("Mid-turn compaction threshold, as a fraction of the context window (0.0–1.0) of real provider prompt pressure. Default 0.9; 0 disables.").shaped(ConfigShape::Number),
    key("compact_size_fraction").described("Fraction (0.0–1.0) of the 32 MiB persisted-session ceiling at which automatic compaction starts, so image-heavy sessions compact before saving stops. Default 0.75; 0 disables.").shaped(ConfigShape::Number),
    key("always_show_welcome").shaped(ConfigShape::Bool),
    aliased("auto-update-prompts", &["auto_update_prompts"]).shaped(ConfigShape::Bool),
    aliased("auto-update-themes", &["auto_update_themes"]).shaped(ConfigShape::Bool),
    key("architecture_prompt").shaped(ConfigShape::Bool),
    key("custom_providers").shaped(ConfigShape::Object),
    key("embedding").described("Embedding backend for the skill library. Absent means the built-in offline deterministic backend.").shaped(ConfigShape::Object),
    key("enable_skill_proposals").described("Allow model-authored JavaScript steps to submit bounded learned-skill proposals.").shaped(ConfigShape::Bool),
    key("permission")
        .described("Default tool permission policy")
        .shaped(ConfigShape::Any),
    aliased("permission-regex", &["permission_regex"]).shaped(ConfigShape::Any),
    aliased("permission-allow", &["permission_allow"]).shaped(ConfigShape::StringArrayMap),
    aliased("permission-allow-prefix", &["permission_allow_prefix"])
        .shaped(ConfigShape::StringArrayMap),
    aliased("permission-ask", &["permission_ask"]).shaped(ConfigShape::StringArrayMap),
    aliased("permission-deny", &["permission_deny"]).shaped(ConfigShape::StringArrayMap),
    key("restrictive").shaped(ConfigShape::Bool),
    key("accept_all").shaped(ConfigShape::Bool),
    key("yolo").shaped(ConfigShape::Bool),
    key("sandbox")
        .described("Enable process containment")
        .shaped(ConfigShape::Bool),
    aliased("sandbox-backend", &["sandbox_backend"]).shaped(ConfigShape::String),
    aliased("sandbox-required", &["sandbox_required"])
        .described("Global-only: refuse to start with --no-sandbox, sandbox = false, or an unavailable backend.")
        .shaped(ConfigShape::Bool),
    aliased("permission-checks-required", &["permission_checks_required"])
        .described("Global-only: refuse to start with --dangerously-skip-permissions.")
        .shaped(ConfigShape::Bool),
    aliased("sandbox-profile", &["sandbox_profile"])
        .shaped(ConfigShape::Enum(crate::sandbox::SandboxProfile::NAMES)),
    aliased("sandbox-read-roots", &["sandbox_read_roots"]).shaped(ConfigShape::Strings),
    aliased("sandbox-write-roots", &["sandbox_write_roots"]).shaped(ConfigShape::Strings),
    aliased("sandbox-toolchain-roots", &["sandbox_toolchain_roots"]).described("Read-only toolchain roots for the Linux bwrap and macOS Seatbelt sandboxes (absolute or ~/). Absent selects the built-in default; a list, even empty, replaces it.").shaped(ConfigShape::Strings),
    aliased("sandbox-home-mounts", &["sandbox_home_mounts"])
        .described("HOME-relative dot paths exposed to contained commands; `:rw` suffix for writable directories")
        .shaped(ConfigShape::Strings),
    aliased("sandbox-home-masks", &["sandbox_home_masks"])
        .described("HOME-relative dot paths hidden in every sandbox profile, added to the built-in masks")
        .shaped(ConfigShape::Strings),
    aliased("sandbox-network", &["sandbox_network"])
        .described("Network access for contained shell commands: deny (default), allow, or allowlist (filtering proxy, hosts from sandbox-network-hosts). Project layers need trust.")
        .shaped(ConfigShape::Enum(crate::sandbox::SandboxNetwork::NAMES)),
    aliased("shell-inherit-env", &["shell_inherit_env"])
        .described("Parent-process variable names (or * globs) passed to contained shell commands in addition to the fixed allowlist. Credential-looking names are refused. Project layers need trust.")
        .shaped(ConfigShape::Strings),
    aliased("shell-env", &["shell_env"])
        .described("Literal environment variables set for contained shell commands. Project layers need trust.")
        .shaped(ConfigShape::StringMap),
    aliased("shell-max-background-jobs", &["shell_max_background_jobs"])
        .described("Running background shell jobs allowed at once (1..=64, default 8). A full table makes auto_background calls run in the foreground.")
        .shaped(ConfigShape::Integer),
    aliased("shell-max-processes", &["shell_max_processes"])
        .described("Per-user process/thread limit (RLIMIT_NPROC) for model shell commands on Unix, default 32768; 0 disables. Project layers need trust.")
        .shaped(ConfigShape::Integer),
    aliased("shell-max-file-size-mb", &["shell_max_file_size_mb"])
        .described("Largest file (RLIMIT_FSIZE, MiB) a model shell command may write on Unix, default 16384; 0 disables. Project layers need trust.")
        .shaped(ConfigShape::Integer),
    aliased("shell-job-notifications", &["shell_job_notifications"])
        .described("Notify the model when a background shell job ends on its own (bounded notice with status, exit code, output tail and log path, delivered once) and wake an idle TUI session. Default true; false disables.")
        .shaped(ConfigShape::Bool),
    aliased("shell-allow-escalation", &["shell_allow_escalation"])
        .described("Offer the shell escalate parameter: retry one sandbox-blocked command without the sandbox after interactive approval. Default false; ignored under sandbox-required. Project layers need trust.")
        .shaped(ConfigShape::Bool),
    aliased("shell-auto-allow-sandboxed", &["shell_auto_allow_sandboxed"])
        .described("Global-only: in standard and guarded modes run an unmatched shell command without a prompt while an enforced sandbox (workspace or host-read profile, sandbox-network deny or allowlist) contains it. Deny and ask rules, destructive-command asks and escalation requests still prompt. Default false.")
        .shaped(ConfigShape::Bool),
    aliased("shell-env-allow-secrets", &["shell_env_allow_secrets"])
        .described("Global-only: permit credential-looking names (GH_TOKEN, *_API_KEY) in shell-inherit-env and shell-env.")
        .shaped(ConfigShape::Bool),
    aliased("sandbox-network-hosts", &["sandbox_network_hosts"])
        .described("Hosts shell commands may reach when sandbox-network = allowlist (example.com, *.example.com, optional :port, or presets @cargo @npm @pypi @github @go). Other hosts prompt. Project layers need trust.")
        .shaped(ConfigShape::Strings),
    aliased("sandbox-network-private-hosts", &["sandbox_network_private_hosts"])
        .described("Global-only: exact hosts (also listed in sandbox-network-hosts) the allowlist proxy may reach at private RFC 1918 addresses, such as an intranet package mirror. Loopback, link-local and metadata addresses stay refused.")
        .shaped(ConfigShape::Strings),
    aliased("sandbox-network-upstream-proxy", &["sandbox_network_upstream_proxy"])
        .described("Global-only: http://[user:password@]host:port corporate proxy the allowlist proxy tunnels through after its own allowlist decision.")
        .shaped(ConfigShape::String),
    aliased(
        "windows-appcontainer-read-roots",
        &["windows_appcontainer_read_roots"],
    )
    .shaped(ConfigShape::Strings),
    aliased(
        "windows-appcontainer-toolchain-discovery",
        &["windows_appcontainer_toolchain_discovery"],
    )
    .described("Global-only: let the Windows AppContainer shell read and execute the install directories of the toolchains the host PATH resolves (python, node, npm, cargo, go, java, ...); never write. Default false (opt in); true grants only the toolchains a command names, and an administrator-owned install needs an elevated launcher.")
    .shaped(ConfigShape::Bool),
    aliased(
        "windows-appcontainer-ancestor-listing",
        &["windows_appcontainer_ancestor_listing"],
    )
    .described("Global-only: let the Windows AppContainer shell list the names, sizes and timestamps in each parent directory of the workspace (cmd dir and tools that resolve the working directory by name need it; PowerShell 7 starts in the workspace without it); system-owned parents such as C:\\Users and the drive root need an elevated launcher. Default false.")
    .shaped(ConfigShape::Bool),
    aliased(
        "windows-appcontainer-null-device",
        &["windows_appcontainer_null_device"],
    )
    .described("Global-only: when mini-agent runs elevated, add the AppContainer to the NUL device access list for the life of each shell command (Git, redirections to nul, Python and Node DEVNULL need it). Default false; ignored without elevation.")
    .shaped(ConfigShape::Bool),
    aliased(
        "windows-appcontainer-write-roots",
        &["windows_appcontainer_write_roots"],
    )
    .shaped(ConfigShape::Strings),
    gated_aliased("js", "js-file-base-dir", &["js_file_base_dir"]).shaped(ConfigShape::String),
    gated_aliased("js", "js-read-roots", &["js_read_roots"]).shaped(ConfigShape::Strings),
    gated_aliased("js", "js-write-roots", &["js_write_roots"]).shaped(ConfigShape::Strings),
    gated_aliased("js", "js-read-unrestricted", &["js_read_unrestricted"])
        .shaped(ConfigShape::Bool),
    gated_aliased("js", "js-write-unrestricted", &["js_write_unrestricted"])
        .shaped(ConfigShape::Bool),
    gated_aliased("js", "js-fetch-origins", &["js_fetch_origins"])
        .described("JS fetch() origin narrowing: \"all\" (no narrowing), \"none\" (deny every fetch), or an array of exact origins. Absent is unrestricted; the js/fetch permission check always applies.")
        .shaped(ConfigShape::AllNoneOrStrings),
    gated_aliased("js", "js-fetch-allow-http", &["js_fetch_allow_http"]).shaped(ConfigShape::Bool),
    gated_aliased("js", "js-step-timeout-secs", &["js_step_timeout_secs"])
        .described("Whole-call deadline of one js tool call in seconds, including brokered spawn/fetch waits; clamped to 1..=300. Default: 30.")
        .shaped(ConfigShape::Integer),
    aliased("allow_all_mcp_calls", &["allow-all-mcp-calls"]).shaped(ConfigShape::Bool),
    gated("mcp", "mcp_tool_timeout_secs").described("Bound on one MCP `tools/call` round trip, in seconds. Default: 120.").shaped(ConfigShape::Integer),
    gated("mcp", "mcp_headers_helper").described("Allow MCP URL servers to run a `headers_helper` command (JSON header output, 10 s, no shell, cleared environment) to supply request headers. Default: false; a project config can only set it after project trust.").shaped(ConfigShape::Bool),
    gated_aliased("mcp", "enable-exa-mcp", &["enable_exa_mcp"]).shaped(ConfigShape::Bool),
    gated_aliased("mcp", "enable-context7-mcp", &["enable_context7_mcp"]).shaped(ConfigShape::Bool),
    gated_aliased("mcp", "enable-grepapp-mcp", &["enable_grepapp_mcp"]).shaped(ConfigShape::Bool),
    aliased("default_permission_mode", &["default-permission-mode"]).shaped(ConfigShape::String),
    aliased("permission-modes", &["permission_modes"]).shaped(ConfigShape::Strings),
    key("permission_mode_cycle").described("Explicit-user Shift+Tab cycle, independent of the rule-application modes.").shaped(ConfigShape::Strings),
    key("show_tool_details").shaped(ConfigShape::BoolOrInteger),
    key("tool_output").described("Tool-result display in the TUI transcript: collapsed (default), preview, or full.").shaped(ConfigShape::Enum(&["collapsed", "preview", "full"])),
    key("diff_context_lines").described("Context rows in successful edit/write previews (hard maximum 20).").shaped(ConfigShape::Integer),
    key("max_diff_lines").described("Preview row cap (hard maximum 1000); zero disables mutation previews.").shaped(ConfigShape::Integer),
    key("show_reasoning").shaped(ConfigShape::Bool),
    key("reasoning_display")
        .live()
        .described("Presentation of reasoning; does not enable model thinking")
        .shaped(ConfigShape::Enum(&["off", "collapsed", "full"])),
    key("statusline").described("Configurable status-bar (up to 3 lines). When absent, a built-in default layout is used.").shaped(ConfigShape::Object),
    key("chat_left_margin").described("Left padding (columns) for the chat area. Default: 0.").shaped(ConfigShape::Integer),
    key("mouse_capture").described("Capture mouse events in the TUI (wheel scrolling, click-to-place-cursor, link opening, drag-to-copy). `false` leaves the mouse to the terminal so its native selection works. Default: true.").shaped(ConfigShape::Bool),
    key("mouse_scroll_lines").described("Transcript lines scrolled per plain mouse-wheel notch (1..=20); Shift/Ctrl + wheel scrolls a page per notch. Only used while `mouse_capture` is on. Default: 3.").shaped(ConfigShape::Integer),
    key("screen_reader").described("Screen-reader friendly TUI: no mouse capture, no terminal-title updates, no spinner animation and monochrome output (also `--screen-reader`)").shaped(ConfigShape::Bool),
    key("reduce_motion").described("Turn the spinner animation off; implied by `screen_reader`").shaped(ConfigShape::Bool),
    key("terminal_title").described("Report agent activity in the terminal/window title (`mini-agent: working`, `waiting for approval`, `idle`) so terminal multiplexers and tab bars can show it; the previous title is…").shaped(ConfigShape::Bool),
    key("terminal_notify").described("Notification emitted when a turn finishes or a permission prompt waits: `osc9`, `osc777`, `bell` (BEL), or `auto` (picks from the terminal, tmux-aware). Skipped while the terminal reports it is focused. Default: off.").shaped(ConfigShape::Enum(&["off", "osc9", "osc777", "bell", "auto"])),
    key("terminal_notify_min_secs").described("Seconds a turn must run before `terminal_notify` announces \"turn finished\"; approval and question waits always notify. Default: 10.").shaped(ConfigShape::Integer),
    key("terminal_prompt_marks").described("Emit OSC 133 semantic prompt marks: a prompt while the TUI waits for input, command start while a run is active, command end when it finishes. Default: false.").shaped(ConfigShape::Bool),
    key("default_prompt").shaped(ConfigShape::String),
    gated_aliased("git-worktree", "wt-auto-merge", &["wt_auto_merge"]).shaped(ConfigShape::Bool),
    gated_aliased("git-worktree", "wt-base-dir", &["wt_base_dir"]).shaped(ConfigShape::String),
    key("shell").shaped(ConfigShape::String),
    key("editor").shaped(ConfigShape::String),
    key("api_keys")
        .described("Provider credentials (values hidden)")
        .shaped(ConfigShape::StringMap),
    key("quick_models").shaped(ConfigShape::Object),
    key("prompt_to_model").described("Map prompt names to quick-model names. When switching to a prompt, mini-agent looks up the quick model and switches provider+model. Empty-string values are treated as \"no change\".").shaped(ConfigShape::StringMap),
    gated("mcp", "mcp_servers").shaped(ConfigShape::Object),
    gated("acp", "acp_servers").shaped(ConfigShape::Object),
    gated("acp", "acp_host").shaped(ConfigShape::String),
    gated("acp", "acp_port").shaped(ConfigShape::Integer),
    gated("acp", "acp_accept_timeout_secs").described("Seconds to wait for the first authenticated ACP TCP peer before exiting (default 300; 0 waits indefinitely).").shaped(ConfigShape::Integer),
    key("edit_system").shaped(ConfigShape::Enum(&["similarity", "hashedit"])),
    gated("subagents", "subagent_context_window").described("Independent child context estimate cap, including reserved response. Default: known child capacity up to 1048576; unknown models 131072; main context_window stays independent. Applies to the next delegation.").live().shaped(ConfigShape::Integer),
    gated("subagents", "subagent_max_tokens").described("Per-response child output tokens (default 32000), subject to explicit parent response ceilings and provider limits. Applies to the next delegation.").live().shaped(ConfigShape::Integer),
    gated("subagents", "task_max_report_bytes").described("Per-child returned report byte cap (default 32768), additionally capped by task_max_output_bytes. Applies to the next delegation.").live().shaped(ConfigShape::Integer),
    gated("subagents", "task_report_repair_max_tokens").described("Text-only report-restatement response tokens (default 8192); no tools or extra work. Applies to the next delegation.").live().shaped(ConfigShape::Integer),
    gated("subagents", "task_report_repair_max_cost_units").described("Separate report-repair weighted token budget (default 65536); still charged to task total and the same USD account. Applies to the next delegation.").live().shaped(ConfigShape::Integer),
    gated("subagents", "task_max_turns").described("Model turns per child (default 20). Applies to the next delegation.").live().shaped(ConfigShape::Integer),
    gated("subagents", "task_max_prompts").described("Children per task call (default 8). Applies to the next delegation.").live().shaped(ConfigShape::Integer),
    gated("subagents", "task_max_concurrency").described("Concurrent children (default 4); write children remain serialized. Restart to rebuild the retained session pool.").shaped(ConfigShape::Integer),
    gated("subagents", "task_max_output_bytes").described("Aggregate returned report bytes (default 131072). Applies to the next delegation.").live().shaped(ConfigShape::Integer),
    gated("subagents", "task_max_cost_units").described("Task weighted token budget (default 4000000), not US dollars. Applies to the next delegation.").live().shaped(ConfigShape::Integer),
    gated("subagents", "task_cost_weighting").described("Task token weighting: auto (default) uses captured model prices with configured fallback weights; fixed uses configured weights. Proxy units are not dollars. Applies to the next delegation.").live().shaped(ConfigShape::Enum(&["auto", "fixed"])),
    gated("subagents", "task_cost_weights").described("Task token weights: input 1, output 5, cache_read 1, cache_write_5m 2, cache_write_1h 2. Input/output must be finite and positive; cache weights finite and nonnegative. Applies to the next delegation.").live().shaped(ConfigShape::Object),
    gated("subagents", "task_cost_overrides").described("Per quick-model alias task weighting/weights overrides; used only for the exact selected alias matching the actual provider and model. Applies to the next delegation.").live().shaped(ConfigShape::Object),
    gated("subagents", "task_timeout_secs").described("Per-child window (default 300 seconds, maximum 86400), counted from the child start; a child past it gets a tool-free write-up turn. The whole call is capped at one window plus a 60 second grace per wave of children. Applies to the next delegation.").live().shaped(ConfigShape::Integer),
    key("deny_repeated_reads").shaped(ConfigShape::Bool),
    key("show_cost_always").described("Show the session cost in the status bar even when it is $0.0000 (e.g. when the model has no per-token pricing configured). Default: false.").shaped(ConfigShape::Bool),
    gated("subagents", "task_enabled").shaped(ConfigShape::Bool),
    gated("subagents", "task_evidence").described("Host-minted subagent evidence handles (default true): record child tool results, validate [evidence: En] citations, append the metadata-only Evidence section and register task_evidence. false restores the text-only report. Applies to the next delegation; task_evidence registration needs a restart.").live().shaped(ConfigShape::Bool),
    gated("subagents", "subagents").shaped(ConfigShape::Object),
    gated("subagents", "subagent_model").shaped(ConfigShape::String),
    gated("subagents", "subagent_provider").shaped(ConfigShape::String),
    gated("subagents", "agent_mention_tool_choice").described("@agent:<name> mention turns: hint (default) attaches only the routing note; force also sets tool_choice to the task tool on the turn's first request where the provider supports it.").shaped(ConfigShape::Enum(&["hint", "force"])),
    key("colors").shaped(ConfigShape::Object),
    key("chain").shaped(ConfigShape::Object),
    key("acp_history_max_turns").described("ACP: summarize live history after this many user turns (default 0: no turn cap; compaction follows token pressure under compact_enabled)").shaped(ConfigShape::Integer),
    key("acp_history_max_bytes").described("ACP: serialized live-history memory guard (default max(2 MiB, 4 bytes per context-window token))").shaped(ConfigShape::Integer),
    key("acp_max_sessions").described("ACP: concurrently loaded sessions (default 64)").shaped(ConfigShape::Integer),
    key("acp_max_client_mcp_servers").described("ACP: client-supplied MCP servers per session (default 8)").shaped(ConfigShape::Integer),
    key("acp_client_file_access").described("ACP: let the read, edit and write tools use the client's fs/read_text_file and fs/write_text_file (live editor buffers) when the client advertises them. Default false. A project-local value needs project trust.").shaped(ConfigShape::Bool),
    key("hooks_http_enabled").described("Allow type \"http\" hook handlers to POST event JSON to their configured URL (default false: http hooks stay inert)").shaped(ConfigShape::Bool),
    key("hooks_mcp_tool_enabled").described("Allow type \"mcp_tool\" hook handlers to call a tool on a connected MCP server (default false: they stay inert)").shaped(ConfigShape::Bool),
    key("hooks_model_enabled").described("Allow type \"prompt\" and \"agent\" hook handlers to send the hook event to a model (default false: they stay inert)").shaped(ConfigShape::Bool),
    key("hooks_mcp_tool_unprompted").described("Let type \"mcp_tool\" hook handlers call any tool of their server without a per-call prompt (default false: only tools annotated readOnlyHint=true are callable)").shaped(ConfigShape::Bool),
    key("hooks_agent_read_files").described("Let type \"agent\" hook handlers read workspace files (read-only, bounded) and send their text to the model (default false: tool-free verdict)").shaped(ConfigShape::Bool),
    key("skills_extra_dirs").described("Added skill directories like --add-dir; each is searched for .claude/skills and .agents/skills (default none)").shaped(ConfigShape::Strings),
    key("project_root_discovery").described("Start at the nearest .git ancestor when launched in a repository subdirectory, so project config, MCP servers, agents, skills, instructions and memory come from the repository root (default false: a startup notice names the skipped root assets). Honoured only in the user config file or --config; a project file cannot enable it.").shaped(ConfigShape::Bool),
    key("add_dir_tool_access").described("Let --add-dir directories be read and edited by the file tools under the normal permission rules, like Claude Code (default false: --add-dir only adds skill roots). A project-local value needs project trust.").shaped(ConfigShape::Bool),
    key("skills_plugin_dirs").described("Plugin directories; each is searched for skills/ (default none)").shaped(ConfigShape::Strings),
    key("hooks_permission_decisions").described("Let PermissionRequest hooks answer a pending approval with allow (once) or deny, also in headless runs (default false: observe only)").shaped(ConfigShape::Bool),
    key("skills_max_selected").described("Agent Skills injected per turn by relevance (default 3, at most 16)").shaped(ConfigShape::Integer),
    key("skills_score_floor").described("Minimum relevance score for automatic Agent Skill selection (default 0.20)").shaped(ConfigShape::Number),
    key("skills_catalog_bytes").described("Bytes of an always-visible Agent Skill name/description catalog in the skill context (default 0: off; at most 65536)").shaped(ConfigShape::Integer),
    key("skills_max_packages").described("Agent Skill packages discovered across all roots (default 64, at most 1024)").shaped(ConfigShape::Integer),
    key("skills_max_resource_bytes").described("Largest resource file in a discovered Agent Skill package (default 1048576, at most 8388608)").shaped(ConfigShape::Integer),
    key("persist_project_approvals").described("Offer (p) always allow in this project on TUI approval prompts; rules are stored privately per workspace in the state directory and loaded at interactive startup (default false)").shaped(ConfigShape::Bool),
    key("session_retention_days").described("Delete saved sessions not modified for this many days at interactive startup (default 0: keep forever). Sessions open in a live process are never removed.").shaped(ConfigShape::Integer),
    gated("lsp", "lsp").shaped(ConfigShape::Object),
    gated("advisor", "advisor").shaped(ConfigShape::Object),
    key("tool_concurrency").described("Tool calls of one model turn that run at once (default 4, clamped to 1..=16); reads and searches share, writes stay exclusive.").shaped(ConfigShape::Integer),
    key("tool_limits").described("Output and traversal bounds for built-in tools: result character backstop, read line width, search budgets.").shaped(ConfigShape::Object),
];

/// Whether the running build compiled in `feature`.
pub(crate) fn feature_enabled(feature: &str) -> bool {
    // A table rather than a `match`: with every feature on (`--all-features`)
    // each arm is `true` and Clippy's `match_like_matches_macro` fires, while
    // any other build needs the per-feature values.
    const COMPILED: [(&str, bool); 8] = [
        ("goal", cfg!(feature = "goal")),
        ("subagents", cfg!(feature = "subagents")),
        ("js", cfg!(feature = "js")),
        ("mcp", cfg!(feature = "mcp")),
        ("acp", cfg!(feature = "acp")),
        ("git-worktree", cfg!(feature = "git-worktree")),
        ("lsp", cfg!(feature = "lsp")),
        ("advisor", cfg!(feature = "advisor")),
    ];
    COMPILED
        .iter()
        .any(|(name, enabled)| *enabled && *name == feature)
}

/// The catalogue entry whose name or alias is exactly `spelling`.
pub(crate) fn lookup(spelling: &str) -> Option<&'static ConfigKey> {
    CONFIG_KEYS
        .iter()
        .find(|key| key.name == spelling || key.aliases.contains(&spelling))
}

/// Rewrite every aliased top-level key of `table` to its canonical spelling.
///
/// Configs are merged and re-serialized as `toml::Value`s, where an alias and
/// its canonical key would otherwise be two distinct entries (and a duplicate
/// field once deserialized). A table that sets both spellings of one key is
/// rejected: neither value may silently win.
pub(crate) fn canonicalize_top_level_keys(
    table: &mut toml::map::Map<String, toml::Value>,
) -> Result<(), String> {
    for key in CONFIG_KEYS {
        for alias in key.aliases {
            let Some(value) = table.remove(*alias) else {
                continue;
            };
            if table.contains_key(key.name) {
                return Err(format!(
                    "config sets both `{}` and `{alias}`; keep only one",
                    key.name
                ));
            }
            table.insert(key.name.to_string(), value);
        }
    }
    Ok(())
}

/// Warnings for top-level keys that no build of mini-agent owns.
///
/// `keys` are the keys the running build did not own (a parsed config's
/// preserved keys). Keys owned by a build with other Cargo features are
/// skipped. Each warning names the key, `source`, and the nearest known key
/// when one is close enough to be a plausible typo.
pub(crate) fn unknown_key_warnings<'a>(
    source: &str,
    keys: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    keys.into_iter()
        .filter(|spelling| match lookup(spelling) {
            None => true,
            Some(known) => {
                if let Some(feature) = known.feature.filter(|f| !feature_enabled(f)) {
                    tracing::debug!(
                        "{source}: config key `{spelling}` needs the `{feature}` feature, \
                         which this build lacks; keeping it unused"
                    );
                }
                false
            }
        })
        .map(|spelling| match nearest_known_key(spelling) {
            Some(suggestion) => format!(
                "{source}: unknown config key `{spelling}` is ignored (did you mean `{suggestion}`?)"
            ),
            None => format!("{source}: unknown config key `{spelling}` is ignored"),
        })
        .collect()
}

/// The canonical key nearest to `spelling`, compared case-insensitively with
/// `-` and `_` treated alike, or `None` when nothing is plausibly close.
pub(crate) fn nearest_known_key(spelling: &str) -> Option<&'static str> {
    let wanted = normalize(spelling);
    let wanted = wanted.as_str();
    let limit = (wanted.chars().count() / 4).max(2);
    CONFIG_KEYS
        .iter()
        .flat_map(|key| {
            std::iter::once(key.name)
                .chain(key.aliases.iter().copied())
                .map(move |candidate| (key.name, edit_distance(wanted, &normalize(candidate))))
        })
        .filter(|(_, distance)| *distance <= limit)
        .min_by_key(|(_, distance)| *distance)
        .map(|(name, _)| name)
}

/// The field names serde knows for `T`, read from the derive's own list so a
/// checker can never drift from the struct. `None` for a non-struct type.
fn fields_of<'de, T: serde::Deserialize<'de>>() -> Option<&'static [&'static str]> {
    use serde::de::{self, Visitor};
    struct Probe<'a>(&'a mut Option<&'static [&'static str]>);
    #[derive(Debug)]
    struct Stop;
    impl std::fmt::Display for Stop {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("field probe")
        }
    }
    impl std::error::Error for Stop {}
    impl de::Error for Stop {
        fn custom<M: std::fmt::Display>(_: M) -> Self {
            Stop
        }
    }
    impl<'de> de::Deserializer<'de> for Probe<'_> {
        type Error = Stop;
        fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Stop> {
            Err(Stop)
        }
        fn deserialize_struct<V: Visitor<'de>>(
            self,
            _name: &'static str,
            fields: &'static [&'static str],
            _visitor: V,
        ) -> Result<V::Value, Stop> {
            *self.0 = Some(fields);
            Err(Stop)
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple
            tuple_struct map enum identifier ignored_any
        }
    }
    let mut found = None;
    let _ = T::deserialize(Probe(&mut found));
    found
}

/// How one typed config table is checked.
enum NestedShape {
    /// The table's own fields.
    Table(Option<&'static [&'static str]>),
    /// Every entry of the table is itself a struct (`[quick_models.<name>]`).
    Entries(Option<&'static [&'static str]>),
}

fn nested_shape(canonical: &str) -> Option<NestedShape> {
    use NestedShape::{Entries, Table};
    Some(match canonical {
        "retry" => Table(fields_of::<super::RetryConfig>()),
        "quick_models" => Entries(fields_of::<super::QuickModelConfig>()),
        "custom_providers" => Entries(fields_of::<super::CustomProviderConfig>()),
        #[cfg(feature = "advisor")]
        "advisor" => Table(fields_of::<super::AdvisorConfig>()),
        // The table is accepted (and kept) by builds without the feature, so
        // typos in it are still reported there.
        #[cfg(not(feature = "advisor"))]
        "advisor" => Table(Some(&[
            "enabled",
            "model",
            "max_uses",
            "human_handoff",
            "failure_threshold",
            "advisor_kilobytes_limit",
        ])),
        #[cfg(feature = "goal")]
        "goal" => Table(fields_of::<super::GoalConfig>()),
        #[cfg(feature = "lsp")]
        "lsp" => Table(fields_of::<super::LspConfig>()),
        "colors" => Table(fields_of::<super::ColorsConfig>()),
        "chain" => Table(fields_of::<super::ChainConfig>()),
        "statusline" => Table(fields_of::<super::StatusLineConfig>()),
        "embedding" => Table(fields_of::<super::EmbeddingConfig>()),
        _ => return None,
    })
}

/// Names of the typed top-level tables the nested checker covers.
#[cfg(test)]
pub(crate) fn checked_nested_tables() -> Vec<&'static str> {
    let mut names = vec![
        "retry",
        "quick_models",
        "custom_providers",
        "colors",
        "chain",
        "statusline",
        "embedding",
    ];
    names.push("advisor");
    #[cfg(feature = "goal")]
    names.push("goal");
    #[cfg(feature = "lsp")]
    names.push("lsp");
    names
}

/// Warnings for misspelled keys inside the typed config tables (`[retry]`,
/// `[goal]`, `[lsp]`, `[colors]`, `[chain]`, `[statusline]`, `[embedding]`,
/// `[advisor]`, `[quick_models.*]`, `[custom_providers.*]`), which serde
/// otherwise drops silently. Key names are shown (never values), each with the
/// nearest field as a hint. Field lists come from the structs themselves.
pub(crate) fn unknown_nested_key_warnings(source: &str, root: &toml::Table) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut check = |prefix: String, table: &toml::Table, fields: &[&'static str]| {
        for spelling in table.keys() {
            if fields.contains(&spelling.as_str()) {
                continue;
            }
            let hint = nearest_field(spelling, fields)
                .map(|field| format!(" (did you mean `{field}`?)"))
                .unwrap_or_default();
            warnings.push(format!(
                "{source}: unknown key `{prefix}{spelling}` is ignored{hint}"
            ));
        }
    };
    for (top, value) in root {
        let Some(table) = value.as_table() else {
            continue;
        };
        let canonical = lookup(top).map_or(top.as_str(), |key| key.name);
        match nested_shape(canonical) {
            Some(NestedShape::Table(Some(fields))) => {
                check(format!("{canonical}."), table, fields);
                match canonical {
                    #[cfg(feature = "lsp")]
                    "lsp" => {
                        let server_fields = fields_of::<super::LspServerConfig>();
                        if let (Some(server_fields), Some(servers)) = (
                            server_fields,
                            table.get("servers").and_then(toml::Value::as_table),
                        ) {
                            for (name, entry) in servers {
                                if let Some(entry) = entry.as_table() {
                                    check(format!("lsp.servers.{name}."), entry, server_fields);
                                }
                            }
                        }
                    }
                    "statusline" => {
                        let line_fields = fields_of::<super::StatusLineLine>();
                        let segment_fields = fields_of::<super::StatusLineSegment>();
                        for (index, line) in table
                            .get("lines")
                            .and_then(toml::Value::as_array)
                            .into_iter()
                            .flatten()
                            .enumerate()
                        {
                            let Some(line) = line.as_table() else {
                                continue;
                            };
                            if let Some(line_fields) = line_fields {
                                check(format!("statusline.lines[{index}]."), line, line_fields);
                            }
                            let Some(segment_fields) = segment_fields else {
                                continue;
                            };
                            for (segment_index, segment) in line
                                .get("segments")
                                .and_then(toml::Value::as_array)
                                .into_iter()
                                .flatten()
                                .enumerate()
                            {
                                if let Some(segment) = segment.as_table() {
                                    check(
                                        format!(
                                            "statusline.lines[{index}].segments[{segment_index}]."
                                        ),
                                        segment,
                                        segment_fields,
                                    );
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some(NestedShape::Entries(Some(fields))) => {
                for (name, entry) in table {
                    if let Some(entry) = entry.as_table() {
                        check(format!("{canonical}.{name}."), entry, fields);
                    }
                }
            }
            _ => {}
        }
    }
    warnings
}

pub(crate) fn nearest_field(spelling: &str, fields: &[&'static str]) -> Option<&'static str> {
    nearest_name(spelling, fields.iter().copied())
}

/// [`nearest_field`] over any set of candidate names (for example the tools an
/// MCP server listed at run time).
pub(crate) fn nearest_name<'a>(
    spelling: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let wanted = normalize(spelling);
    let limit = (wanted.chars().count() / 4).max(2);
    candidates
        .into_iter()
        .map(|field| (field, edit_distance(&wanted, field)))
        .filter(|(_, distance)| *distance <= limit)
        .min_by_key(|(_, distance)| *distance)
        .map(|(field, _)| field)
}

fn normalize(spelling: &str) -> String {
    spelling.to_ascii_lowercase().replace('-', "_")
}

/// Levenshtein distance over chars.
pub(crate) fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0; b.len() + 1];
    for (i, ca) in a.chars().enumerate() {
        current[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitution = previous[j] + usize::from(ca != *cb);
            current[j + 1] = substitution.min(previous[j + 1] + 1).min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

/// A TOML parse error reduced to its position and a message with quoted
/// values redacted: config files hold credentials, so no source excerpt or
/// echoed value may reach the terminal or logs.
pub(crate) fn describe_toml_error(content: &str, error: &toml::de::Error) -> String {
    let message = redact_quoted(error.message());
    match error.span() {
        Some(span) => {
            let (line, column) = line_column(content, span.start);
            format!("line {line}, column {column}: {message}")
        }
        None => message,
    }
}

/// One-based line and column (in chars) of byte `offset` within `content`.
pub(super) fn line_column(content: &str, offset: usize) -> (usize, usize) {
    let mut offset = offset.min(content.len());
    while !content.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &content[..offset];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let column = before[line_start..].chars().count() + 1;
    (line, column)
}

/// Replace the contents of every `"..."`, `'...'` and backtick run in a parser
/// message, which is where serde and toml echo the offending value (serde
/// quotes unknown enum variants and fields in backticks).
fn redact_quoted(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut open: Option<char> = None;
    for ch in message.chars() {
        match open {
            Some(quote) if ch == quote => {
                out.push('…');
                out.push(ch);
                open = None;
            }
            Some(_) => {}
            None if ch == '"' || ch == '\'' || ch == '`' => {
                out.push(ch);
                open = Some(ch);
            }
            None => out.push(ch),
        }
    }
    if open.is_some() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_enabled_reports_exactly_this_builds_features() {
        assert_eq!(feature_enabled("goal"), cfg!(feature = "goal"));
        assert_eq!(feature_enabled("js"), cfg!(feature = "js"));
        assert_eq!(feature_enabled("lsp"), cfg!(feature = "lsp"));
        assert_eq!(
            feature_enabled("git-worktree"),
            cfg!(feature = "git-worktree")
        );
        assert!(!feature_enabled("no-such-feature"));
        assert!(!feature_enabled(""));
    }

    #[test]
    fn edit_distance_counts_single_edits() {
        assert_eq!(edit_distance("sandbx", "sandbox"), 1);
        assert_eq!(edit_distance("", "abc"), 3);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
    }

    #[test]
    fn nearest_known_key_suggests_typos_and_separator_swaps() {
        assert_eq!(nearest_known_key("sandbx"), Some("sandbox"));
        assert_eq!(
            nearest_known_key("defualt_permission_mode"),
            Some("default_permission_mode")
        );
        assert_eq!(nearest_known_key("permision_deny"), Some("permission-deny"));
        assert_eq!(nearest_known_key("accept-all"), Some("accept_all"));
        assert_eq!(nearest_known_key("completely_unrelated_thing"), None);
    }

    #[test]
    fn nested_unknown_keys_get_a_warning_with_a_hint() {
        let root: toml::Table = toml::from_str(
            "[retry]\nmax_attemps = 2\nmax_attempts = 3\n\
             [quick_models.fast]\nprovider = 'p'\nmodel = 'm'\ncontxt_window = 5\n\
             [custom_providers.gw]\napi_key_evn = 'SECRET'\n\
             [advisor]\nmodle = 'x'\nfailure_threshold = 2\n",
        )
        .unwrap();
        let warnings = unknown_nested_key_warnings("global config c.toml", &root);
        let text = warnings.join("\n");
        for expected in [
            "unknown key `retry.max_attemps` is ignored (did you mean `max_attempts`?)",
            "`quick_models.fast.contxt_window` is ignored (did you mean `context_window`?)",
            "`custom_providers.gw.api_key_evn` is ignored (did you mean `api_key_env`?)",
            "`advisor.modle` is ignored (did you mean `model`?)",
        ] {
            assert!(text.contains(expected), "{expected}\n{text}");
        }
        assert_eq!(warnings.len(), 4, "{text}");
        assert!(!text.contains("SECRET"));
    }

    #[test]
    fn redact_quoted_hides_echoed_values() {
        assert_eq!(
            redact_quoted("invalid type: string \"sk-secret\", expected u64"),
            "invalid type: string \"…\", expected u64"
        );
        assert_eq!(redact_quoted("unterminated 'abc"), "unterminated '…");
    }

    // mini-agent-khsly: serde quotes unknown enum variants in backticks.
    #[test]
    fn backtick_quoted_values_are_redacted() {
        assert_eq!(
            redact_quoted("unknown variant `sk-secret`, expected one of `a`, `b`"),
            "unknown variant `…`, expected one of `…`, `…`"
        );
        assert_eq!(redact_quoted("bad `abc"), "bad `…");
        let content = "sandbox_profile = \"sk-secret-value\"\n";
        let error = toml::from_str::<super::super::Config>(content).unwrap_err();
        let text = describe_toml_error(content, &error);
        assert!(!text.contains("sk-secret-value"), "{text}");
    }

    #[test]
    fn line_column_is_one_based_and_char_aware() {
        let content = "a = 1\nbé = x\n";
        assert_eq!(line_column(content, 0), (1, 1));
        let offset = content.find('x').unwrap();
        assert_eq!(line_column(content, offset), (2, 6));
    }

    #[test]
    fn canonicalize_rewrites_aliases_and_rejects_both_spellings() {
        let mut table: toml::map::Map<String, toml::Value> =
            toml::from_str("permission_deny = { bash = [\"rm **\"] }\nsandbox_backend = \"bwrap\"")
                .unwrap();
        canonicalize_top_level_keys(&mut table).unwrap();
        assert!(table.contains_key("permission-deny"));
        assert!(table.contains_key("sandbox-backend"));
        assert!(!table.contains_key("permission_deny"));

        let mut both: toml::map::Map<String, toml::Value> =
            toml::from_str("permission-modes = []\npermission_modes = [\"yolo\"]").unwrap();
        let error = canonicalize_top_level_keys(&mut both).unwrap_err();
        assert!(error.contains("permission-modes") && error.contains("permission_modes"));
    }

    #[test]
    fn config_key_catalogue_has_no_duplicate_spellings() {
        let mut seen = std::collections::BTreeSet::new();
        for key in CONFIG_KEYS {
            for spelling in std::iter::once(key.name).chain(key.aliases.iter().copied()) {
                assert!(seen.insert(spelling), "`{spelling}` is listed twice");
            }
        }
    }

    #[test]
    fn config_key_catalogue_gives_every_kebab_key_its_snake_spelling() {
        for key in CONFIG_KEYS.iter().filter(|key| key.name.contains('-')) {
            let snake = key.name.replace('-', "_");
            assert!(
                key.aliases.contains(&snake.as_str()),
                "`{}` must accept `{snake}`",
                key.name
            );
        }
    }

    /// Every catalogue spelling whose feature is compiled in is owned by
    /// `Config` (it never lands in `preserved`), and every spelling whose
    /// feature is compiled out is preserved. This pins the catalogue and the
    /// `#[serde(alias)]` attributes to each other in every feature row.
    #[test]
    fn config_key_catalogue_matches_config_ownership() {
        for key in CONFIG_KEYS {
            let owned = key.feature.is_none_or(feature_enabled);
            for spelling in std::iter::once(key.name).chain(key.aliases.iter().copied()) {
                // A value no field accepts: an owned key either rejects it or
                // consumes it, but never preserves it.
                let source = format!("{spelling:?} = {{ probe = [1, \"x\"] }}");
                let preserved = match toml::from_str::<crate::config::Config>(&source) {
                    Ok(cfg) => cfg.preserved.keys().any(|k| k == spelling),
                    Err(_) => false,
                };
                assert_eq!(
                    preserved, !owned,
                    "`{spelling}` ownership disagrees with the catalogue"
                );
            }
        }
    }
}

#[cfg(test)]
mod nested_key_tests {
    use super::*;

    fn warnings(text: &str) -> Vec<String> {
        unknown_nested_key_warnings("test", &toml::from_str::<toml::Table>(text).unwrap())
    }

    #[test]
    fn misspelled_keys_in_typed_tables_warn_with_a_hint() {
        let goal = warnings("[goal]\nmax_round = 1\n");
        if cfg!(feature = "goal") {
            assert_eq!(goal.len(), 1, "{goal:?}");
            assert!(goal[0].contains("goal.max_round") && goal[0].contains("max_rounds"));
        }
        let colors = warnings("[colors]\naccnt = 'red'\n");
        assert!(colors[0].contains("accent"), "{colors:?}");
        let chain = warnings("[chain]\nplan-to-cod = true\n");
        assert_eq!(chain.len(), 1, "{chain:?}");
        let status = warnings("[[statusline.lines]]\nsegmnts = []\n");
        assert_eq!(status.len(), 1, "{status:?}");
        if cfg!(feature = "lsp") {
            let lsp = warnings("[lsp]\nenabeld = true\n[lsp.servers.rust]\ncomand = 'x'\n");
            assert_eq!(lsp.len(), 2, "{lsp:?}");
        }
        assert!(warnings("[colors]\naccent = 'red'\n[retry]\nmax_attempts = 2\n").is_empty());
    }

    #[test]
    fn every_typed_table_is_covered_and_has_fields() {
        for table in checked_nested_tables() {
            match nested_shape(table) {
                Some(NestedShape::Table(Some(fields)) | NestedShape::Entries(Some(fields))) => {
                    assert!(!fields.is_empty(), "{table}");
                }
                _ => panic!("typed table `{table}` has no field list"),
            }
        }
    }
}
