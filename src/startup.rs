use compact_str::CompactString;

use crate::agent::tools;
use crate::cli::{Cli, OutputFormat};
use crate::config::{self, Config};
use crate::context::{self, ContextFiles};
use crate::extras::status_signals::StatusSignals;
use crate::paths::AppPaths;
use crate::permission::ask::{AskReceiver, AskSender};
use crate::permission::checker::PermCheck;
use crate::provider::{self, AnyClient};
use crate::sandbox::{Sandbox, SandboxPolicy};
use crate::session::{self, Session};

// ── Helper functions ─────────────────────────────────────────────────────

/// Invalid headless input is a local usage error, before provider/session setup.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct HeadlessUsageError(pub(crate) String);

/// First-round prompt for `-p --goal <objective>` / `-p --goal-resume` when no
/// positional prompt is given. Only an all-blank prompt is replaced, so a typed
/// prompt keeps its meaning and blank `-p` without a goal still fails.
#[cfg(feature = "goal")]
fn goal_objective_prompt(cli: &mut Cli) {
    if !cli.print || cli.message.iter().any(|part| !part.trim().is_empty()) {
        return;
    }
    let objective = cli.goal_args.goal.as_deref().map(str::trim).unwrap_or("");
    if !objective.is_empty() {
        cli.message = vec![objective.to_owned()];
    } else if cli.goal_args.goal_resume {
        cli.message = vec!["Continue working toward the goal.".to_owned()];
    }
}

async fn validate_headless_prompt(cli: &Cli, workspace: &std::path::Path) -> anyhow::Result<()> {
    if !cli.print
        || cli.message.iter().any(|part| !part.trim().is_empty())
        || cli.input_format() == crate::cli::InputFormat::StreamJson
    {
        return Ok(());
    }
    crate::print::emit_headless_preflight_failure(cli, workspace, "no prompt given").await?;
    Err(HeadlessUsageError("no prompt given".to_owned()).into())
}

/// Resolve `@agent:<name>` mentions in an `-p` prompt when the operator
/// opted in with `headless_agent_mentions`.
///
/// Only the typed prompt is parsed: this runs before piped stdin is appended,
/// so untrusted reference material can neither route nor fail the run. A
/// resolved prompt is rewritten to its alias-normalised text (what is
/// persisted and echoed) and the returned routing note rides on the first
/// model request only. An unknown canonical name fails the run before any
/// provider request. `!` commands and `--loop` runs are never parsed.
#[cfg(feature = "subagents")]
async fn route_headless_agent_mentions(
    cli: &mut Cli,
    cfg: &Config,
    workspace: &crate::paths::WorkspaceBinding,
) -> anyhow::Result<Option<String>> {
    if !cli.print || cli.is_loop_mode() || !cfg.resolve_headless_agent_mentions() {
        return Ok(None);
    }
    #[cfg(feature = "acp")]
    if cli.acp_enabled {
        return Ok(None);
    }
    let prompt = cli.message.join(" ");
    if prompt.trim_start().starts_with('!') {
        return Ok(None);
    }
    match crate::context::mentions::parse_agent_mentions(&prompt, Some(workspace)) {
        Ok(None) => Ok(None),
        Ok(Some(mentions)) => {
            let directive = crate::context::mentions::routing_directive(&mentions.names);
            cli.message = vec![mentions.text];
            Ok(Some(directive))
        }
        Err(error) => {
            let message = error.to_string();
            crate::print::emit_headless_preflight_failure(cli, workspace.root(), &message).await?;
            Err(anyhow::Error::new(error))
        }
    }
}

fn resolve_startup_model_pricing(
    cli: &Cli,
    cfg: &Config,
    provider: &str,
    model: &str,
    openrouter_model: Option<&str>,
) -> Option<(f64, f64)> {
    if let Some(quick) = selected_startup_quick_model(cli, cfg, provider, model, openrouter_model) {
        return crate::ui::slash::quick_model_prices(cfg, &quick, None);
    }
    crate::ui::slash::resolve_model_pricing(provider, model, cfg, None)
}

fn selected_startup_quick_model(
    cli: &Cli,
    cfg: &Config,
    provider: &str,
    model: &str,
    openrouter_model: Option<&str>,
) -> Option<config::QuickModelConfig> {
    if let Some(quick) = cli.resolve_quick_model(cfg) {
        return Some(quick.clone());
    }
    // A selected config alias carries operator pricing, just like /models or
    // /provider. A CLI/raw environment override selects raw-id pricing even
    // when that id happens to equal the alias's underlying model.
    let raw_env_override =
        provider == "openrouter" && openrouter_model.is_some_and(|model| !model.is_empty());
    if cli.model.is_none() && !raw_env_override {
        let quick_models = config::quick_models_map(cfg);
        if let Some(quick) = cfg.model.as_deref().and_then(|name| quick_models.get(name))
            && quick.provider == provider
            && quick.model == model
        {
            return Some(quick.clone());
        }
    }
    None
}

pub(crate) fn diagnostic_startup_pricing(
    cli: &Cli,
    cfg: &Config,
    provider: &str,
    model: &str,
) -> (Option<(f64, f64)>, &'static str) {
    if let Some(quick) = selected_startup_quick_model(
        cli,
        cfg,
        provider,
        model,
        std::env::var("OPENROUTER_MODEL").ok().as_deref(),
    ) {
        return (
            crate::ui::slash::quick_model_prices(cfg, &quick, None),
            if cli.quick_model_name(cfg).is_some() {
                "selected quick-model configuration"
            } else {
                "selected config alias"
            },
        );
    }
    crate::ui::slash::providers::diagnostic_model_pricing(provider, model, cfg, None)
}

fn resolve_startup_cache_prices(
    cli: &Cli,
    cfg: &Config,
    provider: &str,
    model: &str,
    openrouter_model: Option<&str>,
    input_price: f64,
) -> crate::pricing::CachePrices {
    let raw_env_override =
        provider == "openrouter" && openrouter_model.is_some_and(|model| !model.is_empty());
    let selected = cli.quick_model_name(cfg).or_else(|| {
        (cli.model.is_none() && !raw_env_override)
            .then_some(cfg.model.as_deref())
            .flatten()
    });
    crate::pricing::cache_prices_for_model(provider, model, cfg, selected, input_price)
}

#[cfg(test)]
mod startup_cache_pricing_tests {
    use super::*;

    #[test]
    fn startup_cache_pricing_preserves_selected_alias_and_raw_override_precedence() {
        use clap::Parser;
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "provider":"anthropic", "model":"operator", "quick_models": {
                "operator":{"provider":"anthropic", "model":"claude-opus-5-5", "input_token_cost":8.0, "output_token_cost":40.0, "cache_read_token_cost":0.6}
            }
        })).unwrap();
        let plain = Cli::parse_from(["mini-agent"]);
        let selected =
            resolve_startup_cache_prices(&plain, &cfg, "anthropic", "claude-opus-5-5", None, 8.0);
        assert_eq!(selected.read, Some(0.6));
        assert_eq!(selected.write, Some(10.0));
        let raw = Cli::parse_from(["mini-agent", "--model", "claude-opus-5-5"]);
        assert_eq!(
            resolve_startup_cache_prices(&raw, &cfg, "anthropic", "claude-opus-5-5", None, 4.0)
                .read,
            Some(0.2)
        );
        let explicit = Cli::parse_from(["mini-agent", "--quick-model", "operator"]);
        assert_eq!(
            resolve_startup_cache_prices(
                &explicit,
                &cfg,
                "anthropic",
                "claude-opus-5-5",
                None,
                8.0
            )
            .read,
            Some(0.6)
        );
        // An environment/raw selection on OpenRouter cannot borrow an alias's
        // explicit cache rate, even if the raw id equals its underlying model.
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "provider":"openrouter", "model":"operator", "quick_models": {
                "operator":{"provider":"openrouter", "model":"vendor/model", "input_token_cost":8.0, "cache_read_token_cost":2.0}
            }
        })).unwrap();
        assert_eq!(
            resolve_startup_cache_prices(
                &plain,
                &cfg,
                "openrouter",
                "vendor/model",
                Some("other/model"),
                4.0
            )
            .read,
            Some(1.0)
        );
    }
}

/// Regenerate embedded prompts/themes, printing the actual outcome instead
/// of claiming success on failure. Returns true when regeneration succeeded.
/// " (N edited file(s) saved as <name>.bak: a, b)" or an empty string.
pub(crate) fn backup_note(report: &context::RegenReport) -> String {
    if report.backed_up.is_empty() {
        String::new()
    } else {
        format!(
            "; {} edited file(s) saved as <name>.bak first: {}",
            report.backed_up.len(),
            report.backed_up.join(", ")
        )
    }
}

fn regen_prompt_text(
    what: &str,
    dir: &std::path::Path,
    config_key: &str,
    preview: (usize, Vec<String>),
) -> String {
    let (total, edited) = preview;
    let mut text = format!(
        "mini-agent was updated. Regenerate {what}? This rewrites {total} bundled file(s) in {}",
        dir.display()
    );
    if edited.is_empty() {
        text.push_str(" (no local edits detected).");
    } else {
        text.push_str(&format!(
            ". {} differ from the bundled copy and will be saved as <name>.bak before replacement: {}.",
            edited.len(),
            edited.join(", ")
        ));
    }
    text.push_str(&format!(
        " Set {config_key} = true/false to skip this question.\nRegenerate {what}? [y/N] "
    ));
    text
}

fn regen_resource(
    regen: fn() -> anyhow::Result<context::RegenReport>,
    what: &str,
    suffix: &str,
) -> bool {
    match regen() {
        Ok(report) => {
            eprintln!("{} regenerated{}{}.", what, suffix, backup_note(&report));
            true
        }
        Err(e) => {
            eprintln!(
                "warning: failed to regenerate {}: {}",
                what.to_lowercase(),
                e
            );
            false
        }
    }
}

/// Validate the complete configured policy before any provider, model, tool,
/// transport, or UI construction. All execution modes share `Startup::init`,
/// including ACP, headless print, loop, and interactive startup.
/// Marker recording that the one-time recommended-MCP questions were asked.
#[cfg(feature = "mcp")]
fn onboarding_marker() -> Option<std::path::PathBuf> {
    crate::paths::process_paths_ref()
        .ok()
        .map(|paths| paths.data_dir.join("onboarding_done"))
}

/// The one-time "Enable Context7 / Grep.app MCP?" questions are due in an
/// interactive session while a choice is still unset and they were never
/// asked. Decided from config content and a marker, not from whether the
/// config file already existed: a first `--setup`, `--print-config` or `-p`
/// run creates that file without ever reaching the questions.
#[cfg(feature = "mcp")]
fn recommended_mcp_prompt_due(
    is_interactive: bool,
    context7: Option<bool>,
    grepapp: Option<bool>,
    marker_exists: bool,
) -> bool {
    is_interactive && !marker_exists && (context7.is_none() || grepapp.is_none())
}

fn validate_startup_permission_policy(cli: &Cli, cfg: &Config) -> anyhow::Result<()> {
    let authority = crate::permission::resolve_execution_authority(
        cli,
        cfg,
        crate::sandbox::SandboxPolicy::Disabled,
        "disabled",
    )?;
    crate::permission::build_noninteractive_permission_with_cli(cli, cfg, authority)?;
    Ok(())
}

fn require_recent_session(
    result: anyhow::Result<Vec<Session>>,
    workspace: &std::path::Path,
) -> anyhow::Result<Session> {
    let sessions =
        result.map_err(|error| anyhow::anyhow!("failed to continue session: {error}"))?;
    sessions
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("cannot continue: no saved sessions for this workspace ({}); use --session or /sessions", workspace.display()))
}
/// One line per unreadable session file ("skipped unreadable session <id>:
/// <reason>"), plus a count of any beyond those listed.
fn skipped_sessions_lines(skips: &[session::storage::SkippedSession], total: usize) -> Vec<String> {
    let mut lines: Vec<String> = skips
        .iter()
        .map(|skip| format!("skipped unreadable session {}: {}", skip.id, skip.reason))
        .collect();
    if total > skips.len() {
        lines.push(format!(
            "{} more session file(s) could not be read",
            total - skips.len()
        ));
    }
    lines
}

/// `--continue`: say so when a newer session file was skipped (the resumed one
/// is then an older conversation), and when nothing could be read, name the
/// unreadable files instead of claiming there are no saved sessions.
fn require_recent_session_reporting(
    result: anyhow::Result<(Vec<Session>, session::storage::DiscoverySkips)>,
    workspace: &std::path::Path,
) -> anyhow::Result<Session> {
    let (sessions, skips) = match result {
        Ok(found) => found,
        Err(error) => return require_recent_session(Err(error), workspace),
    };
    let lines = skipped_sessions_lines(&skips.first, skips.total);
    if sessions.is_empty() && skips.total > 0 {
        anyhow::bail!(
            "cannot continue: {} session file(s) for this workspace could not be read (first: {}); use --session or /sessions",
            skips.total,
            lines.first().map(String::as_str).unwrap_or("unknown")
        );
    }
    for line in &lines {
        eprintln!("{line}");
    }
    require_recent_session(Ok(sessions), workspace)
}

/// Print mode generates a title only for an explicitly configured
/// `session_title_model`; the default session-model title never delays or
/// bills a scripted run (mini-agent-sskdu.12).
fn headless_title_wanted(cfg: &Config) -> bool {
    cfg.session_title_model.is_some()
}

fn unavailable_sandbox_must_fail(cli: &Cli, cfg: &Config, is_windows: bool) -> bool {
    cli.resolve_sandbox(cfg) && (is_windows || cli.sandbox_explicitly_requested(cfg))
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProviderIdentity {
    provider: CompactString,
    model: CompactString,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ResumeProviderDecision {
    Restore(ProviderIdentity),
    Override {
        saved: ProviderIdentity,
        target: ProviderIdentity,
    },
}

impl ResumeProviderDecision {
    fn target(&self) -> &ProviderIdentity {
        match self {
            Self::Restore(identity) => identity,
            Self::Override { target, .. } => target,
        }
    }

    fn override_identities(&self) -> Option<(&ProviderIdentity, &ProviderIdentity)> {
        match self {
            Self::Restore(_) => None,
            Self::Override { saved, target } => Some((saved, target)),
        }
    }
}

fn target_provider_is_saved(cli: &Cli, saved: &ProviderIdentity) -> bool {
    cli.resume_provider
        .as_deref()
        .is_none_or(|p| p == saved.provider.as_str())
}

fn resolve_resume_provider_decision(
    cli: &Cli,
    cfg: &Config,
    session: &Session,
) -> anyhow::Result<ResumeProviderDecision> {
    let saved = ProviderIdentity {
        provider: session.provider.clone(),
        model: session.model.clone(),
    };
    let target_provider = cli
        .resume_provider
        .as_deref()
        .map(CompactString::new)
        .unwrap_or_else(|| saved.provider.clone());
    // An explicit command-line --provider/--model (not the MINI_AGENT_*
    // environment defaults) is honoured on resume instead of being silently
    // ignored (mini-agent-nvnkx.212).
    if cli.provider_on_command_line
        && cli.resume_provider.is_none()
        && cli
            .provider
            .as_deref()
            .is_some_and(|p| p != saved.provider.as_str())
    {
        anyhow::bail!(
            "--provider {} differs from the resumed session's provider '{}'; resuming with another provider sends saved context to it, so pass --resume-provider {} to confirm",
            cli.provider.as_deref().unwrap_or_default(),
            saved.provider,
            cli.provider.as_deref().unwrap_or_default()
        );
    }
    let cli_model = if cli.model_on_command_line {
        cli.model.as_deref()
    } else {
        None
    };
    let target_model = if let Some(model) = cli.resume_model.as_deref().or_else(|| {
        cli_model.filter(|_| cli.resume_provider.is_none() || target_provider_is_saved(cli, &saved))
    }) {
        CompactString::new(model)
    } else if target_provider != saved.provider {
        let (model, _) = provider::default_model_for_provider(&target_provider, cfg)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "resume provider/profile '{}' has no configured default model; pass --resume-model explicitly",
                    target_provider
                )
            })?;
        CompactString::new(model)
    } else {
        saved.model.clone()
    };
    let target = ProviderIdentity {
        provider: target_provider,
        model: target_model,
    };

    if target == saved {
        Ok(ResumeProviderDecision::Restore(saved))
    } else {
        Ok(ResumeProviderDecision::Override { saved, target })
    }
}

fn apply_resume_provider_decision(
    session: &mut Session,
    decision: &ResumeProviderDecision,
    cfg: &Config,
) {
    let Some((saved, target)) = decision.override_identities() else {
        return;
    };

    session.record_provider_override(
        &target.provider,
        &target.model,
        saved.provider != target.provider,
    );
    let qm = config::quick_models_map(cfg);
    let prices =
        crate::ui::slash::resolve_model_pricing(&target.provider, &target.model, cfg, None);
    session.set_input_output_prices(prices);
    let input = session.input_token_cost;
    session.set_cache_prices(crate::pricing::cache_prices_for_model(
        &target.provider,
        &target.model,
        cfg,
        None,
        input,
    ));
    session.update_context_window(cfg.resolve_context_window(&target.provider, &target.model, qm));
}

/// Capture only immutable startup policy. Runtime publication/cleanup owners
/// remain on the calling thread and need not implement Sync.
fn configured_sandbox_validation_probe<'a>(
    cli: &'a Cli,
    cfg: &'a Config,
) -> impl FnOnce() -> anyhow::Result<Option<crate::permission::ValidatedSandbox>> + Send + 'a {
    move || {
        if !cli.general_sandbox_is_eligible(cfg) {
            return Ok(None);
        }
        let key = crate::permission::ConfiguredSandboxKey::resolve(cli, cfg);
        let backend = key.backend().to_string();
        let sandbox = key.build();
        if sandbox.policy() == SandboxPolicy::RequiredButUnavailable
            && unavailable_sandbox_must_fail(cli, cfg, cfg!(target_os = "windows"))
        {
            let reason = sandbox
                .unavailable_diagnostic()
                .map(str::to_string)
                .or_else(|| sandbox.unavailable_reason())
                .map(|diagnostic| format!("\n{diagnostic}"))
                .unwrap_or_default();
            if sandbox.profile_is_unsupported() {
                anyhow::bail!(
                    "sandbox profile '{}' is not supported by the '{backend}' backend — refusing to start with unsandboxed execution (use --no-sandbox to disable sandboxing explicitly){reason}",
                    sandbox.profile().name()
                );
            }
            anyhow::bail!(
                "sandbox backend '{backend}' is unavailable or has no successful production preflight — refusing to start with unsandboxed execution (use --no-sandbox to disable sandboxing explicitly){reason}"
            );
        }
        Ok(Some((key, sandbox)))
    }
}

#[cfg(test)]
fn run_startup_probes_concurrently<General, GeneralOutput, Worker, WorkerStatus>(
    general: General,
    worker: Worker,
) -> anyhow::Result<(anyhow::Result<GeneralOutput>, WorkerStatus)>
where
    General: FnOnce() -> anyhow::Result<GeneralOutput> + Send,
    GeneralOutput: Send,
    Worker: FnOnce() -> WorkerStatus + Send,
    WorkerStatus: Send,
{
    std::thread::scope(|scope| -> anyhow::Result<_> {
        let general = std::thread::Builder::new()
            .name("windows-general-preflight".into())
            .spawn_scoped(scope, general)
            .map_err(|_| anyhow::anyhow!("failed to start general containment preflight"))?;
        let worker = match std::thread::Builder::new()
            .name("windows-js-worker-preflight".into())
            .spawn_scoped(scope, worker)
        {
            Ok(worker) => worker,
            Err(_) => {
                let _ = general.join();
                anyhow::bail!("failed to start JavaScript-worker containment preflight");
            }
        };
        let general = general.join();
        let worker = worker.join();
        let general =
            general.map_err(|_| anyhow::anyhow!("general containment preflight worker failed"))?;
        let worker = worker
            .map_err(|_| anyhow::anyhow!("JavaScript-worker containment preflight failed"))?;
        Ok((general, worker))
    })
}

pub(crate) fn verify_resume_provider_safety() -> anyhow::Result<()> {
    let saved = Session::new("anthropic", "claude-saved", 200_000, "");
    let changed_defaults = Cli {
        provider: Some("openai".to_string()),
        model: Some("gpt-current-default".to_string()),
        ..Cli::default()
    };
    let cfg = Config::default();
    let restored = resolve_resume_provider_decision(&changed_defaults, &cfg, &saved)?;
    anyhow::ensure!(
        restored.target().provider == "anthropic" && restored.target().model == "claude-saved",
        "changed defaults did not restore the saved provider identity"
    );

    let explicit_override = Cli {
        resume_provider: Some("openai".to_string()),
        resume_model: Some("gpt-explicit".to_string()),
        ..Cli::default()
    };
    let overridden = resolve_resume_provider_decision(&explicit_override, &cfg, &saved)?;
    let mut audited = saved;
    apply_resume_provider_decision(&mut audited, &overridden, &cfg);
    anyhow::ensure!(
        audited.provider == "openai"
            && audited.model == "gpt-explicit"
            && audited.provider_override_audit.len() == 1
            && audited.provider_override_audit[0].context_disclosure_acknowledged,
        "explicit cross-provider resume was not applied and audited consistently"
    );
    Ok(())
}

/// The argument checks that only need the CLI and the loaded configuration
/// (`--quick-model`, `--tools`). A headless run reports a failure as a usage
/// error (exit 2) with a machine-readable record, before any provider or
/// session setup; an interactive one returns the error as is.
pub(crate) async fn validate_cli_against_config(
    cli: &Cli,
    cfg: &Config,
    workspace_root: &std::path::Path,
) -> anyhow::Result<()> {
    let checked = cli
        .validate_quick_model(cfg)
        .and_then(|()| cli.validate_tool_allowlist(cfg));
    let Err(error) = checked else {
        return Ok(());
    };
    if !cli.print {
        return Err(error);
    }
    let message = error.to_string();
    crate::print::emit_headless_preflight_failure(cli, workspace_root, &message).await?;
    Err(HeadlessUsageError(message).into())
}

/// Error for a `--load-prompt NAME` that matches no prompt, listing the
/// available names once (the message is the only output; callers must not
/// print the list separately).
fn unknown_prompt_check<'a>(
    name: &str,
    available: impl Iterator<Item = &'a String>,
) -> anyhow::Result<()> {
    let mut names: Vec<&String> = available.collect();
    if names.iter().any(|candidate| candidate.as_str() == name) {
        return Ok(());
    }
    names.sort();
    let list = names
        .iter()
        .map(|candidate| format!("  {candidate}"))
        .collect::<Vec<_>>()
        .join("\n");
    anyhow::bail!("unknown prompt '{name}'\navailable prompts:\n{list}")
}

/// Whether an explicit `--model`/`--provider`/`--quick-model` (or its
/// environment form) pins the startup model. A pinned model is never replaced
/// by the `[prompt_to_model]` mapping of the startup persona.
fn cli_pins_startup_model(cli: &Cli) -> bool {
    cli.model.is_some() || cli.provider.is_some() || cli.quick_model.is_some()
}

/// The prompt a fresh session starts with: `--load-prompt` when given, else
/// the configured default prompt.
pub(crate) fn effective_startup_prompt(cli: &Cli, cfg: &Config) -> String {
    cli.load_prompt
        .clone()
        .unwrap_or_else(|| cfg.resolve_default_prompt().to_string())
}

/// The provider a `[prompt_to_model]` route sends the startup prompt to, when
/// that route will be applied (fresh session, no explicit model flag, prompt
/// exists).
fn startup_prompt_provider(
    cli: &Cli,
    cfg: &Config,
    session_resumed: bool,
    prompts: &std::collections::HashMap<String, String>,
) -> Option<CompactString> {
    if session_resumed || cli_pins_startup_model(cli) {
        return None;
    }
    let name = effective_startup_prompt(cli, cfg);
    if !prompts.contains_key(&name) {
        return None;
    }
    match cfg.resolve_prompt_route(&name) {
        config::PromptRoute::Mapped { quick_model, .. } => Some(quick_model.provider.clone()),
        _ => None,
    }
}

/// Apply the `[prompt_to_model]` mapping at startup before the TUI is
/// available. Updates `provider`, `model`, and `session` fields so the
/// initial agent is built with the correct model.
fn apply_startup_prompt_model(
    prompt_name: &str,
    cfg: &Config,
    provider: &mut CompactString,
    model: &mut CompactString,
    session: &mut Session,
) {
    let config::PromptRoute::Mapped {
        alias: qm_name,
        quick_model: qmc,
    } = cfg.resolve_prompt_route(prompt_name)
    else {
        return;
    };
    let qm = config::quick_models_map(cfg);
    *provider = qmc.provider.clone();
    *model = qmc.model.clone();
    session.model = qmc.model.clone();
    session.provider = qmc.provider.clone();
    let prices = crate::ui::slash::quick_model_prices(cfg, qmc, None);
    let input_price = prices.map(|prices| prices.0).unwrap_or(0.0);
    session.set_input_output_prices(prices);
    session.set_cache_prices(crate::pricing::cache_prices_for_model(
        &qmc.provider,
        &qmc.model,
        cfg,
        Some(qm_name),
        input_price,
    ));
    session.update_context_window(cfg.resolve_context_window(
        &session.provider,
        &session.model,
        qm,
    ));
}

/// Connect configured MCP servers for a headless (`-p`/`--loop`) run. Unlike
/// the TUI (`ui::ensure_mcp_manager`), headless has no alt-screen to protect,
/// so connection failures are printed to stderr instead of staying silent
/// until surfaced by the renderer.
#[cfg(feature = "mcp")]
pub(crate) async fn connect_headless_mcp(
    cfg: &Config,
    workspace: &std::sync::Arc<crate::paths::WorkspaceBinding>,
) -> Option<crate::extras::mcp::McpClientManager> {
    let servers = cfg.mcp_servers.as_ref()?;
    if servers.is_empty() {
        return None;
    }
    let mut manager =
        crate::extras::mcp::McpClientManager::connect_config_in_binding(cfg, workspace).await;
    if !crate::agent::runner::current_work_scope_is_cancelled() {
        report_headless_mcp_notices(Some(&mut manager), |notice| eprintln!("{notice}"));
    }
    Some(manager)
}

/// Check `--tools` against the MCP tools that actually connected. A name that
/// no built-in or listed MCP tool matches is a usage error (exit 2 with a
/// preflight record); a name that may belong to a server that failed to
/// connect only warns on stderr (mini-agent-sskdu.75).
#[cfg(feature = "mcp")]
pub(crate) async fn validate_tool_allowlist_after_mcp(
    cli: &Cli,
    cfg: &Config,
    workspace_root: &std::path::Path,
    manager: &crate::extras::mcp::McpClientManager,
) -> anyhow::Result<()> {
    use crate::agent::builder::AllowlistMcpCheck;
    match crate::agent::builder::check_allowlist_against_manager(cli, cfg, manager).await {
        AllowlistMcpCheck::Ok => Ok(()),
        AllowlistMcpCheck::Warn(message) => {
            eprintln!("{}", crate::ui::events::sanitize_output(&message));
            Ok(())
        }
        AllowlistMcpCheck::Error(message) => {
            crate::print::emit_headless_preflight_failure(cli, workspace_root, &message).await?;
            Err(HeadlessUsageError(message).into())
        }
    }
}

/// Drain both connection and later catalog notices to the headless diagnostic sink.
#[cfg(feature = "mcp")]
pub(crate) fn report_headless_mcp_notices(
    manager: Option<&mut crate::extras::mcp::McpClientManager>,
    mut report: impl FnMut(&str),
) {
    if let Some(manager) = manager {
        for notice in manager.take_notices() {
            report(&crate::ui::events::sanitize_output(notice.message()));
        }
    }
}

// ── Startup state ────────────────────────────────────────────────────────

/// Build a future and move it to the heap inside this short, non-async frame.
///
/// `Box::pin(child()).await` in an async fn still evaluates `child()` inside
/// the caller's poll function, and an unoptimized build reserves that value's
/// full size there, once per temporary, for as long as the caller is polled.
/// Startup stacks several such frames on the main thread, which on Windows has
/// a 1 MiB default stack; `startup_commands_run_with_the_windows_default_stack_budget`
/// runs the binary under that budget. Building the child here charges the
/// caller's frame one pointer instead.
#[inline(never)]
pub(crate) fn heap_future<F: std::future::Future>(
    make: impl FnOnce() -> F,
) -> std::pin::Pin<Box<F>> {
    Box::pin(make())
}

pub(crate) struct Startup {
    pub cli: Cli,
    pub cfg: Config,
    // Startup-owned source of truth shared by persistent artifact owners.
    pub paths: AppPaths,
    pub workspace: std::sync::Arc<crate::paths::WorkspaceBinding>,
    pub is_first_startup: bool,
    pub context: ContextFiles,
    pub provider: CompactString,
    pub model: CompactString,
    pub session: Session,
    pub client: AnyClient,
    native_startup: Option<crate::session::native_publication::NativeStartupPublication>,
    native_ticket: Option<crate::session::native_publication::NativePublicationTicket>,
    native_headless: Option<provider::NativeRunOwner>,
    // The hook registry holds weak peers. Keep the actual connection owner
    // alive through the session's final hooks, including stream-json EOF.
    #[cfg(feature = "mcp")]
    headless_mcp: Option<std::sync::Arc<crate::extras::mcp::McpClientManager>>,
    /// Routing note for an `-p` prompt's `@agent:<name>` mentions, resolved
    /// at startup when `headless_agent_mentions` is on; sent with the first
    /// model request only and never persisted.
    #[cfg(feature = "subagents")]
    headless_agent_directive: Option<String>,
    #[cfg(feature = "hooks")]
    pending_session_start_context: Option<crate::extras::hooks::OwnedSessionStartContext>,
    #[cfg(feature = "hooks")]
    native_session_end_done: bool,
    pub is_interactive: bool,
    pub version_changed: bool,
    // Set by init_features:
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
    pub ask_rx: Option<AskReceiver>,
    pub sandbox: Sandbox,
    /// Configured sandbox built by the validation probe, adopted once by
    /// `init_features` when built from identical inputs.
    validated_sandbox: std::sync::Mutex<Option<crate::permission::ValidatedSandbox>>,
    shell_search_path: Option<std::ffi::OsString>,
    pub status_signals: Option<StatusSignals>,
    openrouter_pricing_refresh: Option<OpenRouterPricingRefresh>,
    #[cfg(feature = "js")]
    worker_probe: Option<crate::sandbox::worker::StartupWorkerProbe>,
    #[cfg(feature = "advisor")]
    pub handoff_rx: Option<crate::extras::advisor::HandoffReceiver>,
    // Set by resolve_prompts:
    pub session_resumed: bool,
    pub resume_override_pending: bool,
    #[cfg(feature = "hooks")]
    session_start_task:
        Option<tokio::task::JoinHandle<crate::extras::hooks::OwnedSessionStartContext>>,
}

type OpenRouterPricingMap = std::collections::HashMap<String, provider::OpenRouterModelInfo>;
/// How long startup waits for the live price list before moving on.
const OPENROUTER_PRICING_INTERACTIVE_WAIT: std::time::Duration =
    std::time::Duration::from_millis(1500);
const OPENROUTER_PRICING_HEADLESS_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// A headless run probing only a context window (no price needed for a USD
/// cap) must not stall its first request on a slow or hung gateway listing.
const CONTEXT_PROBE_HEADLESS_WAIT: std::time::Duration = std::time::Duration::from_millis(250);
const OPENROUTER_PRICING_ABORT_JOIN_GRACE: std::time::Duration =
    std::time::Duration::from_millis(100);
#[cfg(test)]
static ACTIVE_OPENROUTER_PRICING_REAPERS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeadlessCompactionPlan {
    cut_idx: usize,
    tokens_before: u64,
    input_token_budget: u64,
    response_token_budget: u64,
}

// `pending_tokens`: estimated tokens in the pending request payload (user
// prompt + media) to include in the compaction decision.
#[cfg(test)]
fn headless_compaction_plan(
    session: &Session,
    cfg: &Config,
    pending_tokens: u64,
    #[cfg(feature = "memory")] memory: Option<&str>,
) -> Option<HeadlessCompactionPlan> {
    headless_compaction_plan_with(
        session,
        cfg,
        pending_tokens,
        #[cfg(feature = "memory")]
        memory,
        false,
    )
}

/// As [`headless_compaction_plan`]; `force` skips the estimate-based pressure
/// test. Context relief (a provider context-length rejection or real mid-turn
/// prompt pressure) is evidence the local estimate under-counts, so it
/// compacts whatever older history the keep-recent cut leaves.
fn headless_compaction_plan_with(
    session: &Session,
    cfg: &Config,
    pending_tokens: u64,
    #[cfg(feature = "memory")] memory: Option<&str>,
    force: bool,
) -> Option<HeadlessCompactionPlan> {
    if !cfg.resolve_compact_enabled() {
        return None;
    }
    let quick_models = config::quick_models_map(cfg);
    let configured_reserve =
        cfg.resolve_reserve_tokens(&session.model, quick_models, session.context_window);
    #[cfg(feature = "memory")]
    let reserve =
        crate::extras::memory::effective_session_reserve(configured_reserve, memory, session);
    #[cfg(not(feature = "memory"))]
    let reserve = configured_reserve;
    if !force
        && !session.needs_compaction_with_pending_after_tool_result_pruning(
            reserve,
            pending_tokens,
            cfg.resolve_keep_recent_tool_results(),
        )
        && !session.actionable_size_pressure(cfg.resolve_compact_size_fraction())
    {
        return None;
    }

    let keep_recent = cfg.resolve_keep_recent_tokens(session.context_window);
    let projected =
        session.context_messages_with_pruned_tool_results(cfg.resolve_keep_recent_tool_results());
    let cut_idx = Session::select_compaction_cut(&projected, keep_recent);
    // At or before the live start there is nothing but the previous summary
    // to cut (mini-agent-sskdu.227).
    if cut_idx <= session.compacted_context().1 {
        return None;
    }
    let tokens_before = session.messages[..cut_idx]
        .iter()
        .map(|message| message.estimated_tokens)
        .sum();
    Some(HeadlessCompactionPlan {
        cut_idx,
        tokens_before,
        input_token_budget: crate::ui::slash::summarizer_input_budget(
            session.context_window,
            reserve,
        ),
        response_token_budget: reserve,
    })
}

#[derive(Debug)]
struct HeadlessCompactionUsage(crate::event::UsageDelta);
impl std::fmt::Display for HeadlessCompactionUsage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("headless auto-compaction failed")
    }
}

/// Resolve a spawned workspace-change baseline; a failed or cancelled capture
/// is the same non-fatal `None` as a capture that found no Git.
async fn join_change_baseline(
    task: Option<tokio::task::JoinHandle<Option<crate::print::WorkspaceChangeBaseline>>>,
) -> Option<crate::print::WorkspaceChangeBaseline> {
    task?.await.ok().flatten()
}

/// Preparation may have completed paid compaction requests before refusing
/// another request. Settle that observed accounting without creating a model
/// prompt turn or connecting its tools/MCP servers.
async fn settle_headless_preparation_failure(
    session: &mut Session,
    cfg: &Config,
    cli: &Cli,
    workspace: &crate::paths::WorkspaceBinding,
    failure: anyhow::Error,
) -> anyhow::Error {
    let persistence = if cli.no_session {
        Ok(())
    } else {
        session::storage::save_session_recovering(session, |notice| eprintln!("warning: {notice}"))
    };
    if cli.output_format() != OutputFormat::Text {
        let usage = failure
            .downcast_ref::<HeadlessCompactionUsage>()
            .map_or(Default::default(), |observed| observed.0);
        let reason = if failure
            .downcast_ref::<crate::spend::run::BudgetStopped>()
            .is_some()
        {
            crate::print::HeadlessStopReason::Budget
        } else {
            crate::print::HeadlessStopReason::Failed
        };
        let rendered = crate::print::render_headless_json(
            workspace.root(),
            &failure.to_string(),
            &[],
            usage.into(),
            Vec::new(),
            crate::print::HeadlessPricing::from_session(session, cfg),
            reason,
            #[cfg(feature = "goal")]
            None,
        );
        let emitted = match rendered {
            Ok(rendered) => {
                crate::print::emit_headless_result(
                    &rendered,
                    cli.output_format(),
                    Some((&session.id, &session.name)),
                    !cli.no_session && persistence.is_ok(),
                )
                .await
            }
            Err(error) => Err(error.into()),
        };
        if let Err(error) = emitted {
            return failure.context(format!("preparation accounting output failed: {error}"));
        }
    }
    match persistence {
        Ok(()) => failure,
        Err(error) => failure.context(format!(
            "preparation accounting could not be saved: {error}"
        )),
    }
}

#[cfg(feature = "memory")]
tokio::task_local! {
    /// The memory block the running headless turn was prepared with, so its
    /// mid-turn context relief reserves for it exactly as the pre-turn
    /// compaction did (mini-agent-sskdu.240).
    static HEADLESS_RELIEF_MEMORY: Option<String>;
}

/// The memory block of the current headless turn, if one was scoped.
#[cfg(feature = "memory")]
fn headless_relief_memory() -> Option<String> {
    HEADLESS_RELIEF_MEMORY.try_with(Clone::clone).ok().flatten()
}

async fn compact_headless_session_if_needed(
    session: &mut Session,
    client: &AnyClient,
    cfg: &Config,
    context: &ContextFiles,
    pending_tokens: u64,
    instructions: Option<&str>,
) -> anyhow::Result<crate::event::UsageDelta> {
    #[cfg(feature = "memory")]
    let memory = context.memory.as_deref();
    #[cfg(not(feature = "memory"))]
    let _ = context;
    compact_headless_session(
        session,
        client,
        cfg,
        #[cfg(feature = "memory")]
        memory,
        pending_tokens,
        instructions,
        false,
        // The turn's agent is built only after this pre-turn compaction (it
        // needs the MCP connection and the post-compaction context), so no
        // agent exists whose request prefix a fork could reuse
        // (mini-agent-o2nut).
        None,
    )
    .await
    .map(|(usage, _)| usage)
}

/// Background, once-per-process housekeeping for persisted sessions: retention
/// pruning (`session_retention_days`) and, when `sweep_orphans` is set, the
/// idle orphan tool-output sweep. Interactive startup always sweeps; headless
/// (`-p`, `--loop`) and ACP runs call it only when retention is configured, so
/// an unconfigured run never deletes anything (mini-agent-5gfko).
pub(crate) fn spawn_session_housekeeping(
    retention_days: Option<u32>,
    sweep_orphans: bool,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        if let Some(days) = retention_days
            && let Err(error) = crate::session::storage::prune_sessions_older_than(
                days,
                std::time::SystemTime::now(),
            )
        {
            tracing::warn!("session retention skipped: {error:#}");
        }
        // Directories of deleted/never-saved sessions are not covered by
        // retention; sweep those that have been idle for a long time.
        if sweep_orphans
            && let Err(error) = crate::session::storage::sweep_orphan_tool_outputs(
                std::time::SystemTime::now(),
                crate::session::storage::ORPHAN_TOOL_OUTPUT_GRACE,
            )
        {
            tracing::warn!("orphan tool-output sweep skipped: {error:#}");
        }
    })
}

/// Housekeeping for non-interactive runs: only when `session_retention_days`
/// is set and the run persists sessions.
pub(crate) fn spawn_noninteractive_housekeeping(
    cfg: &Config,
    no_session: bool,
) -> Option<std::thread::JoinHandle<()>> {
    let days = cfg.session_retention_days.filter(|days| *days > 0)?;
    (!no_session).then(|| spawn_session_housekeeping(Some(days), true))
}

/// Give a short-lived headless process a moment to finish housekeeping before
/// it exits; never blocks longer than two seconds.
/// Default `[subagents] headless_exit_wait_secs`.
#[cfg(feature = "subagents")]
const DEFAULT_HEADLESS_EXIT_WAIT_SECS: u64 = 300;

async fn settle_housekeeping(handle: Option<std::thread::JoinHandle<()>>) {
    let Some(handle) = handle else { return };
    for _ in 0..100 {
        if handle.is_finished() {
            let _ = handle.join();
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Compact the headless session; `force` is context relief (see
/// [`headless_compaction_plan_with`]). Returns the summarizer usage (already
/// charged to the session) and whether any history was compacted.
#[allow(
    clippy::too_many_arguments,
    reason = "headless compaction context plus the optional fork agent"
)]
pub(crate) async fn compact_headless_session(
    session: &mut Session,
    client: &AnyClient,
    cfg: &Config,
    #[cfg(feature = "memory")] memory: Option<&str>,
    pending_tokens: u64,
    instructions: Option<&str>,
    force: bool,
    agent: Option<&provider::AnyAgent>,
) -> anyhow::Result<(crate::event::UsageDelta, bool)> {
    let spend =
        crate::spend::run::Run::for_session(session, cfg, crate::spend::RequestKind::Compaction);
    // `compaction_model` swaps the summarizer model and its price profile.
    let compaction_model = cfg.resolve_compaction_model(&session.provider);
    let spend = match &compaction_model {
        Some((alias, model)) => spend.for_model(
            &session.provider,
            model,
            cfg,
            Some(alias),
            None,
            crate::spend::RequestKind::Compaction,
        ),
        None => spend,
    };
    let compaction_model = compaction_model.map(|(_, model)| model);
    let budget_cap = cfg.compaction_budget_cap(
        &session.provider,
        compaction_model.as_deref(),
        session.context_window,
    );
    let observed = crate::spend::run::UsageObserver::with_run(spend.clone());
    let request_observer = observed.clone();
    // Same model on a native prompt-cache route: fork the conversation's own
    // request instead of re-serializing it (mini-agent-o2nut).
    // `PreCompact` fires once per compaction, from the shared driver, before
    // the first summarizer request of either path (mini-agent-sskdu.239).
    if let Some(reason) = crate::agent::runner::cache_fork_route_skip(
        agent.is_some(),
        compaction_model.is_some(),
        agent.is_some_and(provider::AnyAgent::supports_cache_fork),
    ) {
        tracing::debug!("compaction cache fork skipped: {reason}");
    }
    let fork: Option<HeadlessFork<'_>> = agent
        .filter(|agent| compaction_model.is_none() && agent.supports_cache_fork())
        .map(|agent| {
            let observed = observed.clone();
            Box::new(
                move |history, messages_included, input_token_budget, response_token_budget| {
                    let (input_token_budget, response_token_budget) =
                        crate::config::CompactionBudgetCap::apply(
                            budget_cap,
                            input_token_budget,
                            response_token_budget,
                        );
                    Box::pin(async move {
                        agent
                            .compress_forked(
                                history,
                                messages_included,
                                instructions,
                                input_token_budget,
                                response_token_budget,
                                &cfg.retry,
                                observed,
                                cfg.resolve_compaction_timeout(),
                            )
                            .await
                    }) as futures::future::BoxFuture<'_, _>
                },
            ) as HeadlessFork<'_>
        });
    let compacted = compact_headless_session_with_force(
        session,
        cfg,
        pending_tokens,
        #[cfg(feature = "memory")]
        memory,
        force,
        fork,
        instructions,
        |model, messages, previous_summary, input_token_budget, response_token_budget| async move {
            let model = compaction_model.unwrap_or(model);
            let (input_token_budget, response_token_budget) =
                crate::config::CompactionBudgetCap::apply(
                    budget_cap,
                    input_token_budget,
                    response_token_budget,
                );
            client
                .compress_messages_observed_with_timeout(
                    &model,
                    &messages,
                    previous_summary.as_deref(),
                    instructions,
                    input_token_budget,
                    response_token_budget,
                    &cfg.retry,
                    request_observer,
                    cfg.resolve_compaction_timeout(),
                )
                .await
        },
    )
    .await;
    let compacted = match compacted {
        Ok(compacted) => compacted,
        Err(error) => {
            let usage = cfg.normalize_usage(&session.provider, observed.take());
            session.charge_usage_delta(usage, cfg.is_anthropic_native(&session.provider));
            let failure = if spend.was_refused() {
                crate::spend::run::BudgetStopped.into()
            } else {
                error
            };
            return Err(failure.context(HeadlessCompactionUsage(usage)));
        }
    };

    // Compaction never touches the protected recent tail: when one tool batch
    // alone exceeds the window, shrink its largest results to previews so the
    // next request fits (mini-agent-xtrwg).
    let shrunk = shrink_oversized_recent_tool_results(
        session,
        cfg,
        pending_tokens,
        #[cfg(feature = "memory")]
        memory,
    );
    let happened = compacted.is_some() || shrunk > 0;
    if let Some(compacted) = &compacted {
        // The auto-compacting line announced the work; say what it did so a
        // script log shows the run was compacted (mini-agent-sskdu.243).
        let freed = session
            .compactions
            .last()
            .map_or(0, |compaction| compaction.token_savings);
        eprintln!(
            "compacted {} messages into a summary (freed ~{freed} tokens net)",
            compacted.first_kept_index,
        );
        crate::print::record_headless_compaction(
            compacted.first_kept_index,
            freed,
            compacted.usage,
        );
    }
    Ok((
        compacted
            .map(|compacted| compacted.usage)
            .unwrap_or_default(),
        happened,
    ))
}

/// Token budget the live context must fit in before a request:
/// window minus reserve minus the pending prompt.
fn headless_fit_budget(
    session: &Session,
    cfg: &Config,
    pending_tokens: u64,
    #[cfg(feature = "memory")] memory: Option<&str>,
) -> u64 {
    let quick_models = config::quick_models_map(cfg);
    let configured_reserve =
        cfg.resolve_reserve_tokens(&session.model, quick_models, session.context_window);
    #[cfg(feature = "memory")]
    let reserve =
        crate::extras::memory::effective_session_reserve(configured_reserve, memory, session);
    #[cfg(not(feature = "memory"))]
    let reserve = configured_reserve;
    session
        .context_window
        .saturating_sub(reserve)
        .saturating_sub(pending_tokens)
}

/// Whether the live context (tool results never pruned) cannot fit the window.
fn headless_tail_exceeds_window(
    session: &Session,
    cfg: &Config,
    pending_tokens: u64,
    #[cfg(feature = "memory")] memory: Option<&str>,
) -> bool {
    cfg.resolve_compact_enabled()
        && session.cold_context_tokens_after_tool_result_pruning(usize::MAX)
            > headless_fit_budget(
                session,
                cfg,
                pending_tokens,
                #[cfg(feature = "memory")]
                memory,
            )
}

/// Shrink the largest recent tool results until the context fits; returns the
/// estimated tokens freed.
fn shrink_oversized_recent_tool_results(
    session: &mut Session,
    cfg: &Config,
    pending_tokens: u64,
    #[cfg(feature = "memory")] memory: Option<&str>,
) -> u64 {
    if !cfg.resolve_compact_enabled() {
        return 0;
    }
    let budget = headless_fit_budget(
        session,
        cfg,
        pending_tokens,
        #[cfg(feature = "memory")]
        memory,
    );
    let freed = session.shrink_recent_tool_results_to_fit(budget);
    if freed > 0 {
        eprintln!(
            "shrank oversized recent tool results to previews (freed ~{freed} tokens); full output is saved on disk"
        );
    }
    freed
}

/// A cache-reusing summarizer for headless compaction: takes the converted
/// conversation prefix, the number of session messages it covers and the
/// (input, response) token budgets.
type HeadlessFork<'a> = Box<
    dyn FnOnce(
            Vec<rig::completion::Message>,
            usize,
            u64,
            u64,
        )
            -> futures::future::BoxFuture<'a, anyhow::Result<provider::CompactionOutput>>
        + 'a,
>;

/// A completed headless compaction: the summary, where the kept history now
/// starts, and the summarizer usage already charged to the session
/// (normalized for the session's provider).
#[derive(Debug)]
struct HeadlessCompaction {
    // Read by tests.
    #[cfg_attr(not(test), allow(dead_code))]
    summary: String,
    #[cfg_attr(not(test), allow(dead_code))]
    first_kept_index: usize,
    usage: crate::event::UsageDelta,
}

#[cfg(test)]
async fn compact_headless_session_with<S, F>(
    session: &mut Session,
    cfg: &Config,
    pending_tokens: u64,
    #[cfg(feature = "memory")] memory: Option<&str>,
    summarize: S,
) -> anyhow::Result<Option<HeadlessCompaction>>
where
    S: FnOnce(String, Vec<crate::session::SessionMessage>, Option<String>, u64, u64) -> F,
    F: std::future::Future<Output = anyhow::Result<provider::CompactionOutput>>,
{
    compact_headless_session_with_force(
        session,
        cfg,
        pending_tokens,
        #[cfg(feature = "memory")]
        memory,
        false,
        None,
        None,
        summarize,
    )
    .await
}

/// Charges the summarizer at the session's prices and, in a real run, copies
/// the summary to daily memory as the TUI does.
struct HeadlessObserver<'a> {
    cfg: &'a Config,
    summary: Option<String>,
}

impl crate::session::compaction_run::Observer for HeadlessObserver<'_> {
    fn charge(
        &mut self,
        session: &mut Session,
        usage: crate::event::UsageDelta,
    ) -> crate::event::UsageDelta {
        // Rolling summarizer requests are charged at the `compaction_model`'s
        // prices when one is configured, else the session's
        // (mini-agent-i6q98, nvnkx.165).
        let usage = self.cfg.normalize_usage(&session.provider, usage);
        crate::pricing::charge_compaction_usage(session, self.cfg, usage);
        usage
    }

    fn memory_summary(&mut self, summary: &str, first_kept_index: usize) {
        // Tests never write to the operator's real daily log.
        #[cfg(all(feature = "memory", not(test)))]
        crate::extras::memory::flush_compaction_summary(
            &crate::extras::memory::Mem::open(),
            summary,
            Some(first_kept_index),
        );
        #[cfg(not(all(feature = "memory", not(test))))]
        let _ = first_kept_index;
        self.summary = Some(summary.to_owned());
    }
}

#[allow(clippy::too_many_arguments)]
async fn compact_headless_session_with_force<S, F>(
    session: &mut Session,
    cfg: &Config,
    pending_tokens: u64,
    #[cfg(feature = "memory")] memory: Option<&str>,
    force: bool,
    fork: Option<HeadlessFork<'_>>,
    instructions: Option<&str>,
    summarize: S,
) -> anyhow::Result<Option<HeadlessCompaction>>
where
    S: FnOnce(String, Vec<crate::session::SessionMessage>, Option<String>, u64, u64) -> F,
    F: std::future::Future<Output = anyhow::Result<provider::CompactionOutput>>,
{
    let Some(plan) = headless_compaction_plan_with(
        session,
        cfg,
        pending_tokens,
        #[cfg(feature = "memory")]
        memory,
        force,
    ) else {
        return Ok(None);
    };

    eprintln!("auto-compacting headless session...");
    let pre_compact_sent = std::sync::atomic::AtomicBool::new(false);
    let mut observer = HeadlessObserver { cfg, summary: None };
    let restore_read_tokens = cfg.resolve_compact_restore_read_tokens(session.context_window);
    let compacted = crate::session::compaction_run::run(
        session,
        crate::session::compaction_run::Plan {
            cut_idx: plan.cut_idx,
            input_token_budget: plan.input_token_budget,
            response_token_budget: plan.response_token_budget,
            restore_read_tokens,
            auto: true,
            instructions,
            fork_keep_recent_tool_results: fork
                .is_some()
                .then(|| cfg.resolve_keep_recent_tool_results()),
            pre_compact_sent: &pre_compact_sent,
            snap: None,
        },
        &mut observer,
        |request| async move {
            if let Some(fork) = fork
                && let Some(history) = request.fork_history
            {
                match fork(
                    history,
                    request.messages.len(),
                    request.input_token_budget,
                    request.response_token_budget,
                )
                .await
                {
                    Ok(forked) => {
                        tracing::debug!("compaction cache fork taken");
                        return Ok(forked);
                    }
                    Err(error) => tracing::warn!(
                        "cache-reusing compaction failed, using the text summarizer: {error}"
                    ),
                }
            }
            summarize(
                request.model,
                request.messages,
                request.previous_summary,
                request.input_token_budget,
                request.response_token_budget,
            )
            .await
        },
    )
    .await?;
    Ok(Some(HeadlessCompaction {
        summary: observer.summary.unwrap_or_default(),
        first_kept_index: compacted.first_kept_index,
        usage: compacted.usage,
    }))
}

fn reap_aborted_openrouter_pricing_refresh(
    handle: tokio::task::JoinHandle<anyhow::Result<OpenRouterPricingMap>>,
) {
    #[cfg(test)]
    struct ReaperPermit;
    #[cfg(test)]
    impl Drop for ReaperPermit {
        fn drop(&mut self) {
            ACTIVE_OPENROUTER_PRICING_REAPERS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
    #[cfg(test)]
    let permit = {
        ACTIVE_OPENROUTER_PRICING_REAPERS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        ReaperPermit
    };
    tokio::spawn(async move {
        #[cfg(test)]
        let _permit = permit;
        let _ = handle.await;
    });
}

struct OpenRouterPricingRefresh {
    handle: Option<tokio::task::JoinHandle<anyhow::Result<OpenRouterPricingMap>>>,
    model: CompactString,
    need_pricing: bool,
    need_context: bool,
    initial_context_window: u64,
}

impl OpenRouterPricingRefresh {
    fn start<Refresh>(
        model: CompactString,
        need_pricing: bool,
        need_context: bool,
        initial_context_window: u64,
        refresh: Refresh,
    ) -> Self
    where
        Refresh:
            std::future::Future<Output = anyhow::Result<OpenRouterPricingMap>> + Send + 'static,
    {
        Self {
            handle: Some(tokio::spawn(refresh)),
            model,
            need_pricing,
            need_context,
            initial_context_window,
        }
    }

    /// Waits up to `wait` for the fetch, then abandons it like
    /// [`Self::finish_without_wait`].
    async fn finish_within(
        &mut self,
        wait: std::time::Duration,
    ) -> Option<anyhow::Result<OpenRouterPricingMap>> {
        if let Some(handle) = self.handle.as_mut()
            && !handle.is_finished()
            // A handle that completed inside the wait has been consumed;
            // polling it again panics ("JoinHandle polled after completion").
            && let Ok(joined) = tokio::time::timeout(wait, &mut *handle).await
        {
            self.handle = None;
            return joined.ok();
        }
        self.finish_without_wait().await
    }

    async fn finish_without_wait(&mut self) -> Option<anyhow::Result<OpenRouterPricingMap>> {
        let mut handle = self.handle.take()?;
        if !handle.is_finished() {
            handle.abort();
            if tokio::time::timeout(OPENROUTER_PRICING_ABORT_JOIN_GRACE, &mut handle)
                .await
                .is_err()
            {
                reap_aborted_openrouter_pricing_refresh(handle);
            }
            return None;
        }
        handle.await.ok()
    }

    #[cfg(test)]
    fn is_finished(&self) -> bool {
        self.handle
            .as_ref()
            .is_none_or(tokio::task::JoinHandle::is_finished)
    }
}

impl Drop for OpenRouterPricingRefresh {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

fn apply_openrouter_pricing_refresh_result(
    session: &mut Session,
    refresh: &OpenRouterPricingRefresh,
    result: Option<anyhow::Result<OpenRouterPricingMap>>,
) {
    let Some(Ok(infos)) = result else {
        return;
    };
    if session.model != refresh.model {
        return;
    }
    let Some(info) = infos.get(session.model.as_str()) else {
        return;
    };
    if refresh.need_pricing
        && session.provider == "openrouter"
        && session.known_input_output_prices().is_none()
    {
        session.set_input_output_prices(info.known_prices());
        // Live cache-tier rates (mini-agent-nvnkx.32); an explicit tier on
        // the session wins.
        if info.known_prices().is_some()
            && session.cache_read_token_cost.is_none()
            && session.cache_write_token_cost.is_none()
            && (info.cache_read.is_some() || info.cache_write.is_some())
        {
            session.set_cache_prices(crate::pricing::CachePrices {
                read: info.cache_read,
                write: info.cache_write,
                write_1h: None,
                split_required: false,
            });
        }
    }
    if refresh.need_context
        && session.context_window == refresh.initial_context_window
        && let Some(context_window) = info.context_length
    {
        session.update_context_window(context_window);
    }
}

fn needs_context_refresh(cfg: &Config, provider: &str, model: &str) -> bool {
    cfg.context_window.is_none()
        && cfg.quick_models.as_ref().is_none_or(|quick_models| {
            quick_models
                .values()
                .all(|quick| quick.model.as_str() != model || quick.context_window.is_none())
        })
        && Config::catalog_context_window(provider, model).is_none()
}

/// Headless detached work belongs to the session, including the final loop
/// iteration. A forced stop skips grace but still joins cancellation below.
#[cfg(all(test, unix, feature = "loop", feature = "subagents"))]
pub(crate) struct HeadlessExitWaitTestGate {
    pub entered: std::sync::atomic::AtomicBool,
    pub release: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}
#[cfg(all(test, unix, feature = "loop", feature = "subagents"))]
tokio::task_local! { static HEADLESS_EXIT_WAIT_TEST_GATE: std::sync::Arc<HeadlessExitWaitTestGate>; }
#[cfg(all(test, unix, feature = "loop", feature = "subagents"))]
pub(crate) async fn with_headless_exit_wait_gate<F: std::future::Future>(
    gate: std::sync::Arc<HeadlessExitWaitTestGate>,
    future: F,
) -> F::Output {
    HEADLESS_EXIT_WAIT_TEST_GATE.scope(gate, future).await
}

#[cfg(feature = "subagents")]
pub(crate) async fn wait_headless_background_tasks(session: &Session, cfg: &Config) {
    #[cfg(all(test, unix, feature = "loop"))]
    let _ = HEADLESS_EXIT_WAIT_TEST_GATE.try_with(|gate| {
        gate.entered
            .store(true, std::sync::atomic::Ordering::SeqCst)
    });
    let secs = cfg
        .subagents
        .as_ref()
        .and_then(|policy| policy.headless_exit_wait_secs)
        .unwrap_or(DEFAULT_HEADLESS_EXIT_WAIT_SECS)
        .min(3600);
    let (active, _) = session.background_task_counts();
    if active == 0 || secs == 0 || crate::print::headless_force_stopped() {
        return;
    }
    #[cfg(all(test, unix, feature = "loop"))]
    let _ = HEADLESS_EXIT_WAIT_TEST_GATE.try_with(|gate| {
        if let Some(release) = gate.release.lock().unwrap().take() {
            let _ = release.send(());
        }
    });
    eprintln!(
        "waiting up to {secs} s for {active} background task(s) to finish ([subagents] headless_exit_wait_secs)"
    );
    let left = tokio::select! {
        left = session.wait_background_tasks_within(std::time::Duration::from_secs(secs)) => left,
        _ = crate::print::headless_interrupt() => session.background_task_counts().0,
    };
    if left > 0 {
        eprintln!(
            "warning: {left} background task(s) still running at session exit will be cancelled"
        );
    }
}

/// A piped-stdin read running beside `Startup::init`.
struct PendingStdin {
    task: tokio::task::JoinHandle<anyhow::Result<String>>,
    cli: Cli,
    root: std::path::PathBuf,
}

static PENDING_STDIN: std::sync::Mutex<Option<PendingStdin>> = std::sync::Mutex::new(None);

fn take_pending_stdin() -> Option<PendingStdin> {
    PENDING_STDIN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

impl Startup {
    /// Phase 1: context load, provider/model resolution, session
    /// creation/resolution, client creation.
    ///
    /// A piped stdin read overlaps the work below. When the work fails first,
    /// the read is still settled so an unreadable stdin or an interrupt keeps
    /// precedence over later failures, as it did when the read ran first.
    pub(crate) async fn init(
        cli: Cli,
        cfg: Config,
        paths: AppPaths,
        workspace: std::sync::Arc<crate::paths::WorkspaceBinding>,
        is_first_startup: bool,
        version_changed: bool,
        is_interactive: bool,
    ) -> anyhow::Result<Self> {
        match Self::init_overlapped(
            cli,
            cfg,
            paths,
            workspace,
            is_first_startup,
            version_changed,
            is_interactive,
        )
        .await
        {
            Ok(startup) => Ok(startup),
            Err(error) => {
                let Some(pending) = take_pending_stdin() else {
                    return Err(error);
                };
                match pending
                    .task
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|read| read)
                {
                    Ok(_) => Err(error),
                    Err(stdin_error) => {
                        crate::print::emit_headless_preflight_failure(
                            &pending.cli,
                            &pending.root,
                            &stdin_error.to_string(),
                        )
                        .await?;
                        Err(stdin_error)
                    }
                }
            }
        }
    }

    async fn init_overlapped(
        mut cli: Cli,
        mut cfg: Config,
        paths: AppPaths,
        workspace: std::sync::Arc<crate::paths::WorkspaceBinding>,
        is_first_startup: bool,
        version_changed: bool,
        is_interactive: bool,
    ) -> anyhow::Result<Self> {
        crate::output_schema::prepare(&mut cli)?;
        #[cfg(feature = "goal")]
        goal_objective_prompt(&mut cli);
        validate_headless_prompt(&cli, workspace.root()).await?;
        #[cfg(feature = "subagents")]
        let headless_agent_directive =
            heap_future(|| route_headless_agent_mentions(&mut cli, &cfg, &workspace)).await?;
        crate::print::configure_headless_limits(&cli);
        if cli.input_format() == crate::cli::InputFormat::StreamJson
            && cli.output_format() != OutputFormat::StreamJson
        {
            return Err(HeadlessUsageError(
                "--input-format stream-json requires --output stream-json".to_owned(),
            )
            .into());
        }
        #[allow(unused_mut)]
        let mut expand_custom =
            cli.print && cli.input_format() == crate::cli::InputFormat::Text && !cli.is_loop_mode();
        #[cfg(feature = "acp")]
        {
            expand_custom = expand_custom && !cli.acp_enabled;
        }
        if expand_custom {
            let prompt = cli.message.join(" ");
            match crate::context::commands::expand_headless(&cli, &cfg, &workspace, &prompt) {
                Ok(crate::context::commands::HeadlessCommand::Expanded(text)) => {
                    cli.message = vec![text];
                }
                Ok(crate::context::commands::HeadlessCommand::BuiltIn(name)) => {
                    crate::print::headless_stderr(format_args!(
                        "Warning: /{name} is an interactive built-in command and does not run with -p; the text is sent to the model literally.\n"
                    ));
                }
                Ok(crate::context::commands::HeadlessCommand::Literal) => {}
                Err(error) => {
                    let message = format!("custom command: {error}");
                    crate::print::emit_headless_preflight_failure(&cli, workspace.root(), &message)
                        .await?;
                    anyhow::bail!(message);
                }
            }
        }
        use std::io::IsTerminal as _;
        let read_stdin = cli.print
            && cli.input_format() == crate::cli::InputFormat::Text
            && !cli.is_loop_mode()
            && !cli.message.join(" ").trim_start().starts_with('!')
            && !std::io::stdin().is_terminal();
        #[cfg(feature = "acp")]
        let read_stdin = read_stdin && !cli.acp_enabled;
        if read_stdin {
            // `--quiet` silences the warning for text output only: machine
            // output must not hide that the piped input was dropped
            // (mini-agent-54j41).
            // The gated read waits up to `--stdin-idle-secs` on a silent open
            // pipe. It owns its interrupt scope, so run it as a task and keep
            // initialising; nothing below reads `cli.message` until the task
            // is joined just before `Startup` is built.
            let quiet = cli.quiet && cli.output_format() == crate::cli::OutputFormat::Text;
            let explicit_prompt = !cli.message.join(" ").trim().is_empty();
            let task = tokio::spawn(async move {
                crate::print::read_headless_stdin(quiet, explicit_prompt).await
            });
            // Registered so `init` can settle the read if setup fails first.
            *PENDING_STDIN
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(PendingStdin {
                task,
                cli: cli.clone(),
                root: workspace.root().to_path_buf(),
            });
        }

        validate_cli_against_config(&cli, &cfg, workspace.root()).await?;
        let max_budget_usd = cli.resolve_max_budget_usd(&cfg)?;
        cfg.max_budget_usd = max_budget_usd;
        if let Some(warning) =
            crate::spend::service_tier_ceiling_warning(&cfg, &cli.resolve_model(&cfg))
        {
            eprintln!("warning: {warning}");
        }
        validate_startup_permission_policy(&cli, &cfg)?;

        // Load context first so prompts/themes are available early. Root
        // context files share a budget relative to the startup model's window
        // (mini-agent-59sgr).
        context::set_context_file_budget(context::context_file_budget_for(
            cfg.resolve_context_window(
                &cli.resolve_provider(&cfg),
                &cli.resolve_model(&cfg),
                config::quick_models_map(&cfg),
            ),
            cfg.context_files_max_bytes,
        ));
        context::set_user_instruction_files(cfg.user_instruction_files == Some(true));
        context::set_repo_root_instruction_files(cfg.repo_root_instruction_files != Some(false));
        context::set_rule_external_symlinks(cfg.rule_external_symlinks == Some(true));
        #[cfg(feature = "agent-skills")]
        crate::extras::skills::placeholders::set_shell_placeholders(
            cfg.skills_shell_placeholders != Some(false),
        );
        if let Err(error) = crate::key_command::configure(cfg.api_key_commands.as_ref()) {
            anyhow::bail!(error);
        }
        let no_context_files = cli.resolve_no_context_files(&cfg);
        // Persistent memory is read once below, after the session is known,
        // so a resumed session's compaction exclusion is applied in one pass.
        #[cfg(feature = "memory")]
        let mut context = context::load_for_binding(no_context_files, &workspace, false);
        #[cfg(not(feature = "memory"))]
        let context = context::load_for_binding(no_context_files, &workspace, true);
        // Guarded Git global capture overlapped the read-only loading above;
        // it must be complete before any hook, MCP or project effect below.
        crate::git::global_snapshot::wait_initialized().await;

        // --quick-model overrides provider + model
        let (mut provider, mut model) = cli.resolve_provider_and_model(&cfg);

        let name = cli.name.as_deref().unwrap_or("");
        let qm_map = config::quick_models_map(&cfg);
        let mut session = Session::new(
            &provider,
            &model,
            cfg.resolve_context_window(&provider, &model, qm_map),
            name,
        );

        // Selected aliases retain their configured prices; raw ids share
        // the same live/catalog/quick fallback as `/model`.
        let costs = resolve_startup_model_pricing(
            &cli,
            &cfg,
            &provider,
            &model,
            std::env::var("OPENROUTER_MODEL").ok().as_deref(),
        );
        session.set_input_output_prices(costs);
        session.set_cache_prices(resolve_startup_cache_prices(
            &cli,
            &cfg,
            &provider,
            &model,
            std::env::var("OPENROUTER_MODEL").ok().as_deref(),
            session.input_token_cost,
        ));

        let mut session_resumed = false;

        if let Some(selection) = cli.resume_selection.take() {
            anyhow::ensure!(
                std::sync::Arc::ptr_eq(&selection.workspace, &workspace),
                "resume workspace binding changed"
            );
            session = session::catalogue::selected(&selection.row, &workspace, selection.all)?;
            session_resumed = true;
        }

        if cli.continue_session && cli.session.is_none() {
            session = require_recent_session_reporting(
                session::storage::find_recent_sessions_for_workspace_reporting(1, workspace.root()),
                workspace.root(),
            )?;
            session_resumed = true;
        }

        if let Some(session_id) = &cli.session {
            let (candidates, skips) =
                session::storage::find_sessions_by_prefix_reporting(session_id)?;
            let relevant: Vec<_> = skips
                .first
                .iter()
                .filter(|skip| skip.id.starts_with(session_id.as_str()))
                .cloned()
                .collect();
            for line in skipped_sessions_lines(&relevant, relevant.len()) {
                eprintln!("{line}");
            }
            match session::storage::select_session(session_id, candidates) {
                session::storage::SessionSelection::One(selected) => {
                    session = *selected;
                    session_resumed = true;
                }
                session::storage::SessionSelection::NoMatch => {
                    if let Some(skip) = relevant.first() {
                        anyhow::bail!(
                            "session '{}' exists but could not be read ({}: {})",
                            session_id,
                            skip.id,
                            skip.reason
                        );
                    }
                    return Err(
                        HeadlessUsageError(format!("no session matching '{session_id}'")).into(),
                    );
                }
                session::storage::SessionSelection::Ambiguous(sessions) => {
                    eprintln!("multiple sessions match '{}':", session_id);
                    for s in &sessions {
                        eprintln!("{}", crate::print::session_list_line(s));
                    }
                    anyhow::bail!("be more specific with the session ID prefix");
                }
            }
        }

        #[cfg(feature = "goal")]
        if cli.loaded_output_schema.is_some() && session.goal_store.is_live() {
            let error = anyhow::anyhow!("--output-schema cannot resume an active goal");
            crate::print::emit_headless_preflight_failure(
                &cli,
                workspace.root(),
                &error.to_string(),
            )
            .await?;
            return Err(error);
        }

        let fork_source = cli.fork_session.then(|| session.id.clone());
        let loaded_id = session.id.clone();
        if session_resumed {
            session = session::catalogue::for_workspace(session, &workspace)?;
        }

        if let Some(original) = fork_source {
            if !session_resumed {
                return Err(HeadlessUsageError(
                    "--fork-session requires a saved session".to_owned(),
                )
                .into());
            }
            // A cross-workspace selection has already created its fresh fork.
            if session.id == original {
                session = session::lock::fork_at_turn(&session, None)?;
            }
            eprintln!("notice: forked session {original} into {}", session.id);
        }

        // Another live process that already owns this session keeps writing
        // it; continuing in a fork keeps both histories (mini-agent-e42za).
        // An ephemeral run never saves, so it needs no ownership.
        if session_resumed && !cli.no_session {
            let resumed = session::lock::claim_or_fork(session)?;
            session = resumed.session;
            if let Some(notice) = resumed.notice {
                eprintln!("notice: {notice}");
            } else if session.id == loaded_id {
                // The snapshot above was read before this claim, so the
                // previous owner may have saved a final turn (and released
                // the lock) in between. Re-read under the lock we now hold so
                // our next save cannot replace that turn.
                match session::storage::load_session_exact(&loaded_id) {
                    Ok(Some(fresh)) => {
                        session = session::catalogue::for_workspace(fresh, &workspace)?;
                    }
                    Ok(None) => {}
                    Err(error) => tracing::warn!(
                        "could not refresh session {loaded_id} after claiming it: {error:#}"
                    ),
                }
            }
        }

        if session_resumed {
            let prices = crate::pricing::cache_prices_for_model(
                &session.provider,
                &session.model,
                &cfg,
                None,
                session.input_token_cost,
            );
            session.cache_read_token_cost = session.cache_read_token_cost.or(prices.read);
            session.cache_write_token_cost = session.cache_write_token_cost.or(prices.write);
        }
        let resume_decision = if session_resumed {
            Some(resolve_resume_provider_decision(&cli, &cfg, &session)?)
        } else {
            if cli.resume_provider.is_some() || cli.resume_model.is_some() {
                return Err(HeadlessUsageError(
                    "--resume-provider/--resume-model require --continue or --session with an existing saved session"
                        .to_owned(),
                )
                .into());
            }
            None
        };

        if let Some(decision) = &resume_decision {
            let target = decision.target();
            provider = target.provider.clone();
            model = target.model.clone();
            // `--api-key` belongs to the provider the resumed session runs on.
            cli.api_key_provider = Some(provider.clone());
            if let Some((saved, target)) = decision.override_identities() {
                if cli.no_session {
                    anyhow::bail!(
                        "an explicit resume provider/model override cannot be combined with --no-session because its audit record must be persisted"
                    );
                }
                if saved.provider != target.provider {
                    eprintln!(
                        "PRIVACY WARNING: resuming with provider/profile '{}' will send saved conversation and source context previously associated with '{}' to that provider; this explicit override will be recorded in session metadata.",
                        target.provider, saved.provider
                    );
                }
                apply_resume_provider_decision(&mut session, decision, &cfg);
            }
        }

        session.initialize_spend_account(max_budget_usd)?;
        session
            .spend_account
            .set_token_caps(cfg.max_session_input_tokens, cfg.max_session_total_tokens);
        let reconciliation_scope = crate::agent::runner::AgentWorkScope::new();
        let reconciliation_cleanup = crate::agent::runner::AgentRunCleanupGuard::auxiliary(
            std::sync::Arc::clone(&reconciliation_scope),
        );
        let account = session.spend_account.clone();
        let session_id = session.id.to_string();
        let ledger = account.runtime_ledger(std::sync::Arc::new(crate::spend::Ledger::new(
            &paths.state_dir,
        )));
        // A fresh session id has no ledger rows to reconcile; without a cost
        // cap nothing at startup depends on the ledger, so the scan (which
        // grows with usage history) is skipped. Appends still scan it fully.
        let reconcile = session_resumed || max_budget_usd.is_some();
        if !reconcile {
            // Exactly what reconciling against the (necessarily empty)
            // session totals of a full scan would record.
            session
                .spend_account
                .reconcile(max_budget_usd, &Default::default())?;
        } else if let Err(error) = reconciliation_scope
            .run(async move {
                crate::agent::runner::spawn_blocking_scoped(move || {
                    let result = ledger
                        .session_summary(&session_id)
                        .and_then(|summary| account.reconcile(max_budget_usd, &summary.session));
                    if result.is_err() {
                        account.tracking_failed();
                    }
                    if max_budget_usd.is_none() {
                        Ok(())
                    } else {
                        result
                    }
                })
                .await
            })
            .await
            .unwrap_or_else(|error| Err(error.into()))
        {
            if max_budget_usd.is_none() {
                return Err(error);
            }
            let error = anyhow::Error::from(crate::spend::run::BudgetStopped)
                .context("cost cap cannot safely initialize private usage tracking");
            if cli.print {
                crate::print::emit_headless_budget_failure(
                    &cli,
                    workspace.root(),
                    &error.to_string(),
                )
                .await?;
            }
            return Err(error);
        }

        reconciliation_cleanup.settle().await;

        // A resumed session persisted its context_window when first saved, which can
        // be stale if the model's catalog entry has changed since (e.g. a model that
        // grew from 128k to 1M) or the user has since pinned one. Re-derive it for
        // the session's own model in the same order a new session uses — pinned
        // `context_window`, then the quick model's, then the catalog's — and keep
        // the saved value only when none of them knows the model (mini-agent-ycu8b).
        if let Some(cw) =
            cfg.known_context_window(session.provider.as_str(), session.model.as_str(), qm_map)
        {
            session.update_context_window(cw);
            if is_interactive
                && let Some(notice) = crate::models_catalog::inheritance_notice(
                    session.provider.as_str(),
                    session.model.as_str(),
                )
            {
                eprintln!("{notice}");
            }
        }
        // A session still on the 128k fallback gets one more chance after
        // startup: the provider listing may report its window, and the
        // fallback notice is printed there if it does not
        // (finish_openrouter_pricing_refresh, mini-agent-nvnkx.38).

        // A resumed session replays its compaction summary as a recap; the
        // memory block must not carry the daily log's copy of it as well
        // (mini-agent-vx0yg).
        #[cfg(feature = "memory")]
        {
            let (memory, notices) = crate::extras::memory::Mem::open()
                .context_block_and_notices_excluding_cached(session.active_compaction_ref());
            context.memory = memory;
            // A budget cut or a lossily decoded file is shown to the user, not
            // only marked inside the system block.
            for notice in notices {
                eprintln!("notice: {notice}");
            }
        }

        // The invocation's captured workspace is authoritative until an
        // explicit, validated rebind replaces it. Saved pathname strings must
        // not split tools across a different root during startup.
        session.working_dir = CompactString::new(workspace.root().to_string_lossy());

        // A `[prompt_to_model]` route for the startup prompt decides the provider
        // the session will really use; build that client first so a user whose
        // only credential belongs to the mapped provider is not refused for
        // the pre-mapping one.
        let client_provider =
            startup_prompt_provider(&cli, &cfg, session_resumed, &context.prompts)
                .unwrap_or_else(|| provider.clone());
        let client = provider::create_client(
            &client_provider,
            cli.api_key_for(&cfg, &client_provider),
            cfg.custom_providers_map(),
            cfg.api_keys.as_ref(),
        )?;

        // Ollama truncates silently beyond the model's context length, so a
        // window larger than it is capped (mini-agent-djwve). Best effort: an
        // unreachable server keeps the configured window.
        if let Some(length) = provider::probe_ollama_context_length(
            &client,
            session.model.as_str(),
            std::time::Duration::from_secs(2),
        )
        .await
            && length < session.context_window
        {
            if cfg
                .known_context_window(session.provider.as_str(), session.model.as_str(), qm_map)
                .is_some()
            {
                eprintln!(
                    "warning: context_window {} exceeds the Ollama model's context length {length}; using {length}",
                    session.context_window
                );
            }
            session.update_context_window(length);
        }

        let resume_override_pending = resume_decision
            .as_ref()
            .is_some_and(|decision| decision.override_identities().is_some());

        // Rebuilds of this logical session share one process-local read
        // history, while a new/resumed process session starts from the active
        // configuration rather than any serialized state.
        session.initialize_read_tracker(cfg.deny_repeated_reads.unwrap_or(true));

        // Capture strict native startup ownership before capability probes,
        // SessionStart hooks or agent/MCP prebuild can execute. ACP selects its
        // own canonical editor Session later and establishes its barrier there.
        #[cfg(feature = "acp")]
        let editor_session = cli.acp_enabled;
        #[cfg(not(feature = "acp"))]
        let editor_session = false;
        let adopted_native_frontend = (cli.print || is_interactive) && !cli.is_loop_mode();
        anyhow::ensure!(
            editor_session
                || adopted_native_frontend
                || !crate::session::native_publication::is_native_bearing(&session),
            "this saved native context requires the headless print frontend or interactive frontend; automatic-round replay is not available yet: drop --loop (use -p or the interactive UI) to continue it"
        );
        // A brand-new interactive session has no chain, transcript or file to
        // protect before its first prompt. Its first publication happens when
        // that prompt is admitted, so a launch closed without typing leaves no
        // zero-message file for `--continue` to pick (mini-agent-nvnkx.210).
        let fresh_idle_interactive = !cli.print
            && session.messages.is_empty()
            && !crate::session::native_publication::is_native_bearing(&session);
        let mut native_startup = if !editor_session
            && adopted_native_frontend
            && crate::session::native_publication::startup_requires_publication(
                &session,
                matches!(&client, AnyClient::Anthropic(_)),
                cli.no_session,
            )?
            && !fresh_idle_interactive
        {
            Some(
                crate::session::native_publication::NativeStartupPublication::begin(&mut session)
                    .await?,
            )
        } else {
            None
        };

        #[cfg(feature = "goal")]
        apply_goal_flags(&cli, &cfg, &session)?;

        // Rename only the selected (possibly forked) session after setup has
        // succeeded. Ephemeral invocations keep the rename in memory only.
        if session_resumed {
            if let Some(name) = cli.name.as_deref() {
                session.name = CompactString::new(name);
            }
            if !cli.no_session
                && native_startup.is_none()
                && (cli.name.is_some() || cli.fork_session)
            {
                session::storage::save_session_recovering(&mut session, |notice| {
                    eprintln!("warning: {notice}")
                })?;
            }
        }
        // Goal/name changes belong to this exact startup actor value. They
        // remain InFlight; a metadata mutation supplies no completed model.
        if let Some(owner) = &mut native_startup {
            owner.save_progress(&mut session).await?;
        }

        #[cfg(all(feature = "js", feature = "loop"))]
        let no_model_rounds = cli.is_loop_mode() && cli.loop_max == Some(0);
        #[cfg(all(feature = "js", not(feature = "loop")))]
        let no_model_rounds = false;
        #[cfg(feature = "js")]
        let worker_probe = if cli.tool_is_eligible(&cfg, "js") && !no_model_rounds {
            // Open the process-wide effect audit (segment validation, marker) on the blocking
            // pool so the later agent prebuild does not do that disk work on an executor thread.
            // `JsTool::new` still falls back to the same `get_or_init`.
            drop(tokio::task::spawn_blocking(
                crate::extras::js::tool::warm_shared_effect_audit,
            ));
            Some(heap_future(crate::sandbox::worker::StartupWorkerProbe::start).await)
        } else {
            None
        };

        if let Some(pending) = take_pending_stdin() {
            let stdin = match pending
                .task
                .await
                .map_err(anyhow::Error::from)
                .and_then(|read| read)
            {
                Ok(stdin) => stdin,
                Err(error) => {
                    crate::print::emit_headless_preflight_failure(
                        &cli,
                        workspace.root(),
                        &error.to_string(),
                    )
                    .await?;
                    return Err(error);
                }
            };
            cli.message = vec![crate::print::append_stdin_reference(
                &cli.message.join(" "),
                &stdin,
            )];
        }

        Ok(Self {
            cli,
            cfg,
            paths,
            workspace,
            is_first_startup,
            context,
            provider,
            model,
            session,
            client,
            native_startup,
            native_ticket: None,
            native_headless: None,
            #[cfg(feature = "mcp")]
            headless_mcp: None,
            #[cfg(feature = "subagents")]
            headless_agent_directive,
            #[cfg(feature = "hooks")]
            pending_session_start_context: None,
            #[cfg(feature = "hooks")]
            native_session_end_done: false,
            is_interactive,
            version_changed,
            permission: None,
            ask_tx: None,
            ask_rx: None,
            sandbox: Sandbox::new(false, "bwrap"),
            validated_sandbox: std::sync::Mutex::new(None),
            shell_search_path: std::env::var_os("PATH"),
            status_signals: None,
            openrouter_pricing_refresh: None,
            #[cfg(feature = "js")]
            worker_probe,
            #[cfg(feature = "advisor")]
            handoff_rx: None,
            session_resumed,
            resume_override_pending,
            #[cfg(feature = "hooks")]
            session_start_task: None,
        })
    }

    /// Validate the common process sandbox contract before entering any
    /// execution surface, including ACP which intentionally skips feature
    /// initialization. Windows is always fail-closed while sandboxing is on;
    /// other platforms retain the legacy warning only for an entirely
    /// inherited default.
    pub(crate) fn validate_sandbox_availability(&self) -> anyhow::Result<()> {
        let validated = configured_sandbox_validation_probe(&self.cli, &self.cfg)()?;
        // Keep the sandbox the probe built so init_features does not rebuild it.
        *self
            .validated_sandbox
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = validated;
        Ok(())
    }

    /// Validate the general sandbox after capturing the workspace. The independent
    /// worker preflight is already owned by startup's blocking job; foreground
    /// model construction observes only a completed worker result and never joins it.
    pub(crate) fn preflight_startup_capabilities(&self) -> anyhow::Result<()> {
        self.validate_sandbox_availability()
    }

    /// Publish the process-wide provider/model configuration required by the
    /// task tool. ACP calls this before accepting connections; each task tool
    /// still owns its session workspace, permission checker, and event route.
    #[cfg(all(feature = "subagents", feature = "acp"))]
    pub(crate) fn init_subagents(&self) {
        crate::extras::subagents::install(crate::extras::subagents::resolve_config(
            &self.cfg,
            self.cli.api_key.as_deref(),
            &self.provider,
            &self.model,
            &self.client,
        ));
    }

    #[cfg(test)]
    pub(crate) fn fail_native_final_before_replace(&mut self) {
        self.native_startup
            .as_mut()
            .unwrap()
            .fail_final_before_replace();
    }

    /// Phase 2: subagents, sandbox, tools config,
    /// permission checker, advisor.
    pub(crate) async fn init_features(&mut self) -> anyhow::Result<()> {
        #[cfg(feature = "subagents")]
        crate::extras::subagents::install(crate::extras::subagents::resolve_config(
            &self.cfg,
            self.cli.api_key.as_deref(),
            &self.provider,
            &self.model,
            &self.client,
        ));

        // Sandbox, tools config, status signals, permission checker
        let validated = self
            .validated_sandbox
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        let (authority, sandbox) =
            crate::permission::resolve_configured_execution_authority_reusing(
                &self.cli, &self.cfg, validated,
            )?;
        self.sandbox = crate::permission::bind_configured_shell(
            &self.cli,
            &self.cfg,
            authority,
            &self.workspace,
            self.shell_search_path.as_deref(),
            sandbox,
        )
        .with_workspace_binding(self.workspace.clone());
        let edit_system = self.cli.resolve_edit_system(&self.cfg);
        tools::set_edit_system(edit_system);

        #[cfg(feature = "status-signals")]
        {
            self.status_signals = self.cli.status_socket.clone().map(StatusSignals::new);
        }

        let (permission, ask_tx, ask_rx) =
            crate::permission::build_interactive_permission_with_cli_at(
                &self.cli,
                &self.cfg,
                authority,
                Some(self.workspace.root().to_path_buf()),
            )?;
        self.permission = permission;
        self.ask_tx = ask_tx;
        self.ask_rx = ask_rx;

        // Advisor setup
        #[cfg(feature = "hooks")]
        crate::extras::hooks::backend::install_model_runner(
            crate::extras::hooks::backend::ModelRunner {
                client: self.client.clone(),
                provider: self.provider.to_string(),
                model: self.model.to_string(),
                cfg: std::sync::Arc::new(self.cfg.clone()),
                permission: self.permission.clone(),
            },
        );
        #[cfg(feature = "advisor")]
        {
            let enabled = self.cli.resolve_advisor_enabled(&self.cfg);
            let human_handoff = self.cli.resolve_advisor_human_handoff(&self.cfg);
            let advisor_model_name = self.cli.resolve_advisor_model(&self.cfg);
            let max_uses = self.cli.resolve_advisor_max_uses(&self.cfg);
            let kilobytes_limit = self.cli.resolve_advisor_kilobytes_limit(&self.cfg);

            let (advisor_provider, advisor_model) = crate::extras::advisor::resolve_model(
                &advisor_model_name,
                &self.provider,
                &self.cfg,
            );
            let advisor_client = match crate::extras::advisor::model_client(
                &advisor_provider,
                &self.provider,
                &self.client,
                &self.cfg,
                &self.cli.scoped_api_key(&self.cfg),
            ) {
                Ok(client) => Some(client),
                Err(error) => {
                    tracing::warn!(
                        "Could not create advisor client for provider '{}' ({}); advisor model unavailable. Set `advisor.model` and API key in config.",
                        advisor_provider,
                        error
                    );
                    None
                }
            };

            let mut config = crate::extras::advisor::AdvisorToolConfig {
                client: advisor_client,
                advisor_provider,
                advisor_model,
                human_handoff,
                max_uses,
                failure_threshold: self.cli.resolve_advisor_failure_threshold(&self.cfg),
                handoff_tx: None,
                enabled,
                kilobytes_limit,
                request_config: std::sync::Arc::new(self.cfg.clone()),
            };
            self.handoff_rx = config.prepare_handoff_channel(self.is_interactive);
            crate::extras::advisor::init_config(config);
        }

        Ok(())
    }

    pub(crate) fn start_openrouter_pricing_refresh(&mut self) {
        // OpenRouter prices from its live listing; any other provider only
        // reads a context window from its listing when nothing else knows it
        // (custom gateways, Copilot; mini-agent-nvnkx.38).
        let is_openrouter = self.provider == "openrouter";
        let need_pricing = is_openrouter && self.session.known_input_output_prices().is_none();
        let need_context =
            needs_context_refresh(&self.cfg, self.provider.as_str(), self.model.as_str())
                && (is_openrouter || self.session.context_window == 128_000);
        if !need_pricing && !need_context {
            return;
        }

        let client = self.client.clone();
        let provider = self.provider.to_string();
        let is_custom = self.cfg.custom_providers_map().contains_key(&provider);
        self.openrouter_pricing_refresh = Some(OpenRouterPricingRefresh::start(
            self.model.clone(),
            need_pricing,
            need_context,
            self.session.context_window,
            async move {
                let models = crate::ui::slash::providers::fetch_models_cached(
                    &provider, is_custom, &client, true,
                )
                .await?;
                Ok(models
                    .iter()
                    .map(|m| {
                        (
                            m.id.clone(),
                            provider::OpenRouterModelInfo {
                                input_cost: m.input_price.unwrap_or(0.0),
                                output_cost: m.output_price.unwrap_or(0.0),
                                context_length: m.context_length.map(u64::from),
                                prices_known: Some(m.input_price.zip(m.output_price).is_some()),
                                cache_read: m.cache_read_price,
                                cache_write: m.cache_write_price,
                            },
                        )
                    })
                    .collect())
            },
        ));
    }

    pub(crate) async fn finish_openrouter_pricing_refresh(&mut self) {
        let Some(mut refresh) = self.openrouter_pricing_refresh.take() else {
            return;
        };
        // Give the fetch a bounded wait instead of discarding a slow answer:
        // an unpriced session cannot report cost or enforce a USD cap
        // (mini-agent-nvnkx.150).
        let wait = if self.is_interactive {
            OPENROUTER_PRICING_INTERACTIVE_WAIT
        } else if refresh.need_pricing {
            OPENROUTER_PRICING_HEADLESS_WAIT
        } else {
            CONTEXT_PROBE_HEADLESS_WAIT
        };
        let result = refresh.finish_within(wait).await;
        apply_openrouter_pricing_refresh_result(&mut self.session, &refresh, result);
        if self.provider.as_str() != "openrouter"
            && self.is_interactive
            && refresh.need_context
            && self.session.context_window == 128_000
        {
            eprintln!(
                "{}",
                Config::context_window_fallback_notice(self.provider.as_str(), self.model.as_str())
            );
        }
        if self.provider.as_str() == "openrouter"
            && self.cfg.max_budget_usd.is_some()
            && self.session.known_input_output_prices().is_none()
        {
            eprintln!(
                "warning: --max-budget-usd cannot be enforced: no price is known for {}/{} \
                 (the OpenRouter price list did not arrive); capped requests will be refused. \
                 Set prices under [quick_models] to proceed.",
                self.provider, self.model
            );
        }
    }

    /// Phase 3: version-change prompts, MCP recommendations, ARCHITECTURE.md,
    /// default prompt resolution, --load-prompt override, permission mode from
    /// prompt directive.
    pub(crate) async fn resolve_prompts(&mut self) -> anyhow::Result<()> {
        // Version-change prompts
        // `auto_update_*` applies in every mode; only the question needs a
        // terminal, and unedited bundled copies were already refreshed
        // silently by the prompts/themes manifest sync.
        if self.version_changed && !self.is_first_startup {
            let prompts_dir = context::prompts::global_dir();
            let themes_dir = context::themes::global_dir();
            let mut regenerated = false;

            match self.cfg.resolve_auto_update_prompts() {
                Some(true) => {
                    regenerated |= regen_resource(context::prompts::regen, "Prompts", "");
                }
                Some(false) => { /* skip: user explicitly denied */ }
                // Unattended runs never ask; nothing differs means nothing to ask.
                None if !self.is_interactive || context::prompts::regen_preview().1.is_empty() => {}
                None => {
                    if !prompts_dir.exists() {
                        regenerated |=
                            regen_resource(context::prompts::regen, "Prompts", " (first launch)");
                    } else {
                        let mut input = String::new();
                        eprint!(
                            "{}",
                            regen_prompt_text(
                                "prompts",
                                &prompts_dir,
                                "auto_update_prompts",
                                context::prompts::regen_preview(),
                            )
                        );
                        let _ = std::io::Write::flush(&mut std::io::stderr());
                        std::io::stdin().read_line(&mut input)?;
                        if matches!(input.trim().to_lowercase().as_str(), "y" | "yes") {
                            regenerated |= regen_resource(context::prompts::regen, "Prompts", "");
                        }
                    }
                }
            }

            match self.cfg.resolve_auto_update_themes() {
                Some(true) => {
                    regenerated |= regen_resource(context::themes::regen, "Themes", "");
                }
                Some(false) => { /* skip: user explicitly denied */ }
                // Unattended runs never ask; nothing differs means nothing to ask.
                None if !self.is_interactive || context::themes::regen_preview().1.is_empty() => {}
                None => {
                    if !themes_dir.exists() {
                        regenerated |=
                            regen_resource(context::themes::regen, "Themes", " (first launch)");
                    } else {
                        let mut input = String::new();
                        eprint!(
                            "{}",
                            regen_prompt_text(
                                "themes",
                                &themes_dir,
                                "auto_update_themes",
                                context::themes::regen_preview(),
                            )
                        );
                        let _ = std::io::Write::flush(&mut std::io::stderr());
                        std::io::stdin().read_line(&mut input)?;
                        if matches!(input.trim().to_lowercase().as_str(), "y" | "yes") {
                            regenerated |= regen_resource(context::themes::regen, "Themes", "");
                        }
                    }
                }
            }

            if regenerated {
                self.context = context::load_for_binding(
                    self.cli.resolve_no_context_files(&self.cfg),
                    &self.workspace,
                    true,
                );
            }
        }

        // Reject an unknown `--load-prompt` before the SessionStart hook, the
        // MCP prompts or any other effect of this phase.
        if let Some(name) = &self.cli.load_prompt {
            unknown_prompt_check(name, self.context.prompts.keys())?;
        }

        // Recommended MCP prompts on first startup
        #[cfg(feature = "mcp")]
        if recommended_mcp_prompt_due(
            self.is_interactive,
            self.cfg.enable_context7_mcp,
            self.cfg.enable_grepapp_mcp,
            onboarding_marker().is_some_and(|marker| marker.exists()),
        ) {
            let prompted =
                self.cfg.enable_context7_mcp.is_none() || self.cfg.enable_grepapp_mcp.is_none();
            if prompted {
                let config_before_prompts = self.cfg.clone();
                if self.cfg.enable_context7_mcp.is_none() {
                    let mut input = String::new();
                    eprint!("Enable Context7 MCP (documentation and code context lookup)? [y/N] ");
                    let _ = std::io::Write::flush(&mut std::io::stderr());
                    std::io::stdin().read_line(&mut input)?;
                    let enable = matches!(input.trim().to_lowercase().as_str(), "y" | "yes");
                    self.cfg.enable_context7_mcp = Some(enable);
                    if enable {
                        eprintln!("Context7 MCP enabled.");
                    }
                }
                if self.cfg.enable_grepapp_mcp.is_none() {
                    let mut input = String::new();
                    eprint!(
                        "Enable Grep.app MCP (semantic code search across repositories)? [y/N] "
                    );
                    let _ = std::io::Write::flush(&mut std::io::stderr());
                    std::io::stdin().read_line(&mut input)?;
                    let enable = matches!(input.trim().to_lowercase().as_str(), "y" | "yes");
                    self.cfg.enable_grepapp_mcp = Some(enable);
                    if enable {
                        eprintln!("Grep.app MCP enabled.");
                    }
                }
                config::inject_mcp_defaults(&mut self.cfg);
                if let Err(e) = config::save_config_changes(&config_before_prompts, &self.cfg) {
                    tracing::warn!("Failed to save config with MCP choices: {e}");
                }
                if let Some(marker) = onboarding_marker() {
                    let _ = std::fs::create_dir_all(marker.parent().unwrap_or(&marker));
                    let _ = std::fs::write(&marker, b"recommended MCP servers offered\n");
                }
            }
        }

        // `SessionStart` begins once `session_resumed` is known. Interactive
        // startup joins it only after the independent agent/MCP prebuild has
        // started, so slow hooks do not serialize those cold-start paths.
        #[cfg(feature = "hooks")]
        {
            // Select once before the hook can acquire its execution-root lease.
            // Rebinding during dispatch would invalidate an in-flight startup
            // hook even when the selected pathname is identical.
            self.workspace.validate().map_err(anyhow::Error::msg)?;
            crate::extras::hooks::set_active_workspace(self.workspace.root());
            self.workspace.validate().map_err(anyhow::Error::msg)?;
            crate::extras::hooks::set_active_session(&self.session.id);
            let source = if self.session_resumed {
                "resume"
            } else {
                "startup"
            }
            .to_string();
            let mode = self
                .permission
                .as_ref()
                .map(|permission| {
                    permission
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .mode()
                        .to_string()
                })
                .unwrap_or_else(|| "standard".into());
            let context = crate::extras::hooks::context_for_session(
                &self.session.id,
                self.workspace.root(),
                &mode,
            );
            let hook = heap_future(|| async move {
                match crate::extras::hooks::get_dispatcher() {
                    Some(dispatcher) => {
                        crate::extras::hooks::dispatch_session_start_with(
                            &dispatcher,
                            &context,
                            &source,
                        )
                        .await
                    }
                    None => crate::extras::hooks::dispatch_session_start(&source).await,
                }
            });
            self.session_start_task = Some(match &self.native_startup {
                Some(owner) => owner.spawn_hook(hook).await,
                None => tokio::spawn(hook),
            });
        }

        // Startup prompt resolution (after prompts may have been regenerated):
        // `--load-prompt` replaces the default prompt (validated earlier, before
        // any hook or session effect, by `unknown_prompt_check`), and only the
        // prompt that is actually used contributes its `[prompt_to_model]`
        // route, so an unmapped loaded prompt never inherits the default's.
        {
            let mut startup_prompt = effective_startup_prompt(&self.cli, &self.cfg);
            if self.context.activate_main_prompt(&startup_prompt).is_none() {
                startup_prompt = self.cfg.resolve_default_prompt().to_string();
                self.context.activate_main_prompt(&startup_prompt);
            }
            if self.context.current_prompt_name.as_deref() == Some(startup_prompt.as_str())
                && !self.session_resumed
                && !cli_pins_startup_model(&self.cli)
            {
                apply_startup_prompt_model(
                    &startup_prompt,
                    &self.cfg,
                    &mut self.provider,
                    &mut self.model,
                    &mut self.session,
                );
            }
        }

        // Rebuild client if the provider changed due to prompt-to-model mapping
        if self.client.provider_name() != self.provider.as_str() {
            match provider::create_client(
                &self.provider,
                self.cli.api_key_for(&self.cfg, &self.provider),
                self.cfg.custom_providers_map(),
                self.cfg.api_keys.as_ref(),
            ) {
                Ok(new_client) => {
                    self.client = new_client;
                }
                Err(e) => {
                    // Continuing would send the mapped provider's model id to
                    // the original provider while the session records the
                    // mapped one.
                    anyhow::bail!(
                        "`prompt_to_model` maps the active prompt to provider '{}', but its client cannot be built: {e:#}",
                        self.provider
                    );
                }
            }
        }

        // Apply mode from prompt %%mode= directive (if any).
        if let Some(perm) = &self.permission {
            let allowlist: Vec<(String, String)> = self
                .session
                .permission_allowlist
                .iter()
                .map(|e| (e.tool.to_string(), e.pattern.to_string()))
                .collect();
            let mut guard = perm.lock().unwrap_or_else(|e| e.into_inner());
            guard.load_session_allowlist(&allowlist);
            // Opt-in persisted project approvals: interactive TUI only, never
            // headless; deny rules keep precedence over these allow entries.
            if self.is_interactive
                && !self.cli.print
                && self.cfg.persist_project_approvals.unwrap_or(false)
            {
                match crate::permission::project_approvals::load(
                    &self.paths.state_dir,
                    self.workspace.root(),
                ) {
                    Ok(rules) => {
                        // Approved network hosts feed the allowlist proxy.
                        let (rules, hosts) =
                            crate::permission::project_approvals::split_network_hosts(rules);
                        guard.load_project_allowlist(&rules);
                        self.sandbox.set_project_network_hosts(hosts);
                    }
                    Err(error) => tracing::warn!("project approvals not loaded: {error:#}"),
                }
            }
            // Project-sourced prompts only carry a directive when the project
            // config is trusted (context::prompts), and the checker refuses
            // any directive that would raise the mode above the user's
            // CLI/config selection, so this can only narrow authority.
            if let Some(name) = &self.context.current_prompt_name {
                guard.set_prompt_grant_offer(crate::context::prompts::prompt_grant_offer(
                    &self.context.prompts,
                    name,
                    &self.paths,
                ));
            }
            if let Some(name) = &self.context.current_prompt_name
                && let Some(mode) =
                    crate::permission::resolve_startup_prompt_mode(&self.context.prompts, name)
                && !guard.set_prompt_mode(mode)
            {
                tracing::info!(
                    "startup prompt '{name}' requested mode {mode}; keeping user-selected {}",
                    guard.mode()
                );
            }
        }

        Ok(())
    }

    pub(crate) async fn join_native_startup(&mut self) -> anyhow::Result<()> {
        if let Some(mut owner) = self.native_startup.take() {
            owner.save_progress(&mut self.session).await?;
            self.native_ticket = Some(owner.into_model_ticket(&self.session).await?);
        }
        Ok(())
    }

    /// Phase 4: mode dispatch — print, loop, or interactive.
    /// Each mode future is built on the heap by [`heap_future`], so neither its
    /// state nor its construction is reserved in this frame, which stays on the
    /// stack for the whole run.
    pub(crate) async fn dispatch(self: Box<Self>) -> anyhow::Result<()> {
        #[cfg(feature = "js")]
        let (startup, probe) = {
            let mut startup = self;
            let probe = startup.worker_probe.take();
            (startup, probe)
        };
        #[cfg(not(feature = "js"))]
        let startup = self;
        #[cfg(feature = "hooks")]
        let hook_scope = {
            let scope = crate::agent::runner::AgentWorkScope::new();
            let mode = startup
                .permission
                .as_ref()
                .map(|permission| {
                    permission
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .mode()
                        .to_string()
                })
                .unwrap_or_else(|| "standard".into());
            scope.set_hook_session_context(crate::extras::hooks::context_for_session(
                &startup.session.id,
                startup.workspace.root(),
                &mode,
            ));
            scope.set_hook_permission(startup.permission.clone());
            #[cfg(feature = "mcp")]
            scope.set_hook_mcp_peers(Default::default());
            scope
        };
        #[cfg(feature = "hooks")]
        let hook_cleanup =
            crate::agent::runner::AgentRunCleanupGuard::auxiliary(hook_scope.clone());
        let work = heap_future(|| startup.dispatch_inner());
        #[cfg(feature = "hooks")]
        let result = hook_scope.run(work).await;
        #[cfg(not(feature = "hooks"))]
        let result = work.await;
        #[cfg(feature = "hooks")]
        if crate::print::headless_force_stopped() {
            // A nested output driver already exhausted its interrupt grace.
            // Its retained join must not turn the root hook cleanup into an
            // unbounded wait before main performs the recorded forced exit.
            drop(hook_cleanup);
        } else {
            hook_cleanup.settle().await;
        }
        #[cfg(feature = "js")]
        if let Some(probe) = probe {
            probe.retire_after_owner_exit().await?;
        }
        result
    }

    #[cfg(all(feature = "js", feature = "acp"))]
    pub(crate) fn take_worker_probe(
        &mut self,
    ) -> Option<crate::sandbox::worker::StartupWorkerProbe> {
        self.worker_probe.take()
    }

    /// Record the effective environment on the session and, on resume, tell
    /// the model once when it differs from the recorded one (mini-agent-1pi7h).
    fn sync_session_environment(&mut self) {
        let now = current_environment_record(
            &self.sandbox,
            self.permission.as_ref(),
            self.workspace.root(),
            &self.cli,
            &self.cfg,
        );
        self.session.sync_environment(now, self.session_resumed);
        // Resumable child conversations restore only within the count/byte limits.
        self.session.note_stale_child_ids(self.session_resumed);
        if self.session_resumed {
            note_gone_background_work(&mut self.session, &self.sandbox);
        }
    }

    /// Give detached work its configured grace period at the actual session
    /// boundary, never between stream-json input turns.
    #[cfg(feature = "subagents")]
    async fn wait_background_tasks_before_exit(&self) {
        wait_headless_background_tasks(&self.session, &self.cfg).await;
    }

    /// EOF/error cleanup for a headless session. Native model actors still
    /// settle after every input turn; their retained SessionEnd permit seals
    /// the final background observations and hooks at the real session end.
    async fn finish_headless_session(&mut self) -> anyhow::Result<()> {
        #[cfg(feature = "subagents")]
        {
            self.wait_background_tasks_before_exit().await;
            self.session.close_background_tasks().await;
        }
        #[allow(unused_mut)]
        let mut failure = None;
        #[cfg(any(feature = "hooks", feature = "subagents"))]
        if self.cli.input_format() == crate::cli::InputFormat::StreamJson
            && let Some(end) = self
                .native_headless
                .as_mut()
                .and_then(|owner| owner.take_retired_session_end())
        {
            #[cfg(feature = "hooks")]
            {
                self.native_session_end_done = true;
            }
            let finalization = end.run(&mut self.session);
            #[cfg(feature = "hooks")]
            let finalization = crate::agent::runner::HookBindings::capture().run(finalization);
            failure = finalization.await.err();
        }
        #[cfg(feature = "subagents")]
        if self.native_headless.is_none()
            && !self.cli.no_session
            && !self.session.background_history.is_empty()
        {
            let saved = session::storage::save_session_recovering(&mut self.session, |notice| {
                eprintln!("warning: {notice}")
            });
            if failure.is_none() {
                failure = saved.err();
            }
        }
        // A failed save must not skip the session's lifecycle notification.
        #[cfg(feature = "hooks")]
        if !self.native_session_end_done {
            heap_future(|| crate::extras::hooks::dispatch_session_end("exit")).await;
            self.native_session_end_done = true;
        }
        #[cfg(feature = "mcp")]
        if let Some(manager) = self.headless_mcp.take()
            && let Ok(manager) = std::sync::Arc::try_unwrap(manager)
        {
            manager.shutdown().await;
        }
        failure.map_or(Ok(()), Err)
    }

    /// Join the `SessionStart` hook task (a no-op without hooks or when none
    /// was spawned) and hand its context to the session, or to the native
    /// startup owner when one is in charge of the first model call.
    async fn join_session_start_hook(&mut self) -> anyhow::Result<()> {
        #[cfg(feature = "hooks")]
        if let Some(task) = self.session_start_task.take() {
            match task.await {
                Ok(context) => {
                    if self.native_startup.is_some() {
                        self.pending_session_start_context = Some(context);
                    } else {
                        crate::extras::hooks::append_context_session(
                            &mut self.session,
                            &context.into_notices(),
                        );
                    }
                }
                Err(error) => {
                    if let Some(owner) = &self.native_startup {
                        owner.hook_retired(Err(error))?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn dispatch_inner(mut self: Box<Self>) -> anyhow::Result<()> {
        session::storage::report_pending_save_notices(&mut self.session, |notice| {
            eprintln!("warning: {notice}")
        });
        self.sync_session_environment();
        if self.resume_override_pending {
            // All fallible startup validation has completed. Persist the
            // identity/audit update atomically before any agent can receive
            // saved history.
            if let Some(owner) = &mut self.native_startup {
                owner.save_progress(&mut self.session).await?;
            } else {
                session::storage::save_session_recovering(&mut self.session, |notice| {
                    eprintln!("warning: {notice}")
                })?;
            }
            self.resume_override_pending = false;
        }
        #[cfg(feature = "loop")]
        let headless_run = self.cli.print || self.cli.loop_mode;
        #[cfg(not(feature = "loop"))]
        let headless_run = self.cli.print;
        let housekeeping = if headless_run {
            spawn_noninteractive_housekeeping(&self.cfg, self.cli.no_session)
        } else {
            None
        };
        if self.cli.print {
            self.join_session_start_hook().await?;
            self.join_native_startup().await?;
            let result = if self.cli.input_format() == crate::cli::InputFormat::StreamJson {
                heap_future(|| self.dispatch_print_stream_input()).await
            } else {
                heap_future(|| self.dispatch_print()).await
            };
            settle_housekeeping(housekeeping).await;
            // Errors and EOF share exact session retirement. The original
            // turn error wins, while a cleanup failure remains visible.
            let cleanup = heap_future(|| self.finish_headless_session()).await;
            match (result, cleanup) {
                (Err(error), Err(cleanup)) => {
                    Err(error.context(format!("headless session cleanup failed: {cleanup:#}")))
                }
                (Err(error), _) => Err(error),
                (Ok(()), result) => result,
            }
        } else {
            #[cfg(feature = "loop")]
            if self.cli.loop_mode {
                self.join_session_start_hook().await?;
                self.join_native_startup().await?;
                return heap_future(|| self.dispatch_loop()).await;
            }

            heap_future(|| self.dispatch_interactive()).await
        }
    }

    /// `--input-format stream-json`: the argument prompt (if any), then one
    /// turn per JSON user line on stdin, in one session, until EOF. Each turn
    /// emits its usual stream-json records and its own `result`; malformed
    /// lines emit an `input_error` record and are skipped. Returns the last
    /// turn failure so the exit status stays nonzero when one failed.
    async fn dispatch_print_stream_input(&mut self) -> anyhow::Result<()> {
        let output = crate::print::HeadlessOutputPolicy::from_cli(&self.cli);
        let mut pending =
            Some(self.cli.message.join(" ").trim().to_string()).filter(|prompt| !prompt.is_empty());
        let mut last_failure = None;
        let mut turn_index = 0usize;
        // Opt-in control channel: stdin is read by a task that answers
        // control lines at once (even mid-turn) and queues the rest.
        let mut queued = self.cli.stream_json_control.then(|| {
            crate::print::spawn_control_reader(
                output,
                self.permission.clone(),
                std::time::Duration::from_secs(self.cli.stream_json_ask_timeout),
            )
        });
        if let Some(control) = crate::headless_control::state() {
            control.set_info(
                self.session.id.as_str(),
                config::quick_models_map(&self.cfg)
                    .keys()
                    .cloned()
                    .collect(),
            );
        }
        loop {
            // Held for the whole line: an interrupt control request is only
            // accepted (and kept for the turn) while a line is outstanding.
            let mut _line_guard = None;
            let prompt = match pending.take() {
                Some(prompt) => {
                    _line_guard = crate::headless_control::begin_line();
                    prompt
                }
                None => match match &mut queued {
                    Some(queue) => {
                        let line = queue.recv().await;
                        if line.is_some() {
                            _line_guard = crate::headless_control::claim_line();
                        }
                        Ok(line)
                    }
                    None => crate::print::read_stream_input_line().await,
                }? {
                    None => break,
                    Some(Ok(line)) if line.trim().is_empty() => continue,
                    Some(Ok(line)) => match crate::headless_media::parse_stream_user_input(
                        line.trim(),
                    )
                    .and_then(|input| {
                        let media = crate::headless_media::resolve_images(
                            self.workspace.root(),
                            input.images,
                        )?;
                        Ok((input.text, media))
                    }) {
                        Ok((text, media)) => {
                            #[cfg(feature = "multimodal")]
                            self.session.pending_media.extend(media);
                            #[cfg(not(feature = "multimodal"))]
                            drop(media);
                            text
                        }
                        Err(error) => {
                            output
                                .emit_event(
                                    serde_json::json!({"type":"input_error","message":error}),
                                )
                                .await?;
                            continue;
                        }
                    },
                    Some(Err(error)) => {
                        output
                            .emit_event(serde_json::json!({"type":"input_error","message":error}))
                            .await?;
                        continue;
                    }
                },
            };
            if crate::print::headless_force_stopped() {
                break;
            }
            if let Some(alias) = crate::headless_control::state()
                .and_then(crate::headless_control::ControlState::take_model)
                && let Err(error) = self.apply_headless_model(&alias)
            {
                output
                    .emit_event(serde_json::json!({
                        "type":"input_error",
                        "message":format!("set_model {alias:?} was not applied: {error:#}"),
                    }))
                    .await?;
            }
            self.cli.message = vec![prompt];
            crate::print::reset_headless_result_emitted();
            // duration_ms covers this turn only, not the wait for its line.
            crate::print::restart_headless_run_span();
            if turn_index > 0
                && let Err(error) = self.reopen_native_turn().await
            {
                // The previous native turn did not retire cleanly, so its
                // context cannot take another turn; later lines stay unread.
                last_failure = Some(error);
                break;
            }
            turn_index += 1;
            if let Err(error) = heap_future(|| self.dispatch_print()).await {
                if crate::print::headless_force_stopped() {
                    return Err(error);
                }
                last_failure = Some(error);
            }
        }
        match last_failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Prepare the next turn of a multi-turn headless run on a provider-native
    /// (Anthropic) session. The previous turn retired its owner and published
    /// its boundary; a persisted session opens a fresh ticket for the next
    /// turn (restarting an unreplayable chain first), and `--no-session` keeps
    /// the in-memory chain. A non-native session has nothing to reopen.
    pub(crate) async fn reopen_native_turn(&mut self) -> anyhow::Result<()> {
        let retired = self.native_headless.take();
        if retired.is_none() && self.native_ticket.is_none() {
            return Ok(());
        }
        if self.native_ticket.is_none() && !self.cli.no_session {
            let owner = crate::session::native_publication::NativeStartupPublication::begin(
                &mut self.session,
            )
            .await?;
            self.native_ticket = Some(owner.into_model_ticket(&self.session).await?);
        }
        Ok(())
    }

    pub(crate) async fn dispatch_print(&mut self) -> anyhow::Result<()> {
        let output_format = self.cli.output_format();
        let root = self.workspace.root().to_path_buf();
        let identity = (self.session.id.to_string(), self.session.name.to_string());
        let dispatch = async {
            let result = heap_future(|| self.dispatch_print_inner()).await;
            if let Err(error) = &result
                && output_format != OutputFormat::Text
                && !crate::print::headless_result_emitted()
            {
                crate::print::emit_headless_failure(
                    &self.cli,
                    &root,
                    &error.to_string(),
                    Some((&identity.0, &identity.1)),
                )
                .await?;
            }
            result
        };
        #[cfg(feature = "advisor")]
        if output_format != OutputFormat::Text {
            return crate::spend::run::with_headless_advisor_usage(&identity.0, dispatch).await;
        }
        dispatch.await
    }

    /// A `set_model` control request, applied between turns: switches the
    /// session to a configured `[quick_models]` alias with the same checks
    /// `/model` makes (a session holding provider-native state refuses, and a
    /// failed client build leaves the old route in place).
    fn apply_headless_model(&mut self, alias: &str) -> anyhow::Result<()> {
        let entry = config::quick_models_map(&self.cfg)
            .get(alias)
            .ok_or_else(|| anyhow::anyhow!("no [quick_models] entry named {alias:?}"))?;
        anyhow::ensure!(
            self.native_headless.is_none()
                && !crate::session::native_publication::is_native_bearing(&self.session),
            "the session holds provider-managed (native) conversation state tied to its model"
        );
        let provider = entry.provider.clone();
        let model = entry.model.clone();
        let prices = crate::ui::slash::quick_model_prices(&self.cfg, entry, None);
        let client = provider::create_client(
            &provider,
            self.cli.api_key_for(&self.cfg, &provider),
            self.cfg.custom_providers_map(),
            self.cfg.api_keys.as_ref(),
        )?;
        let window =
            self.cfg
                .resolve_context_window(&provider, &model, config::quick_models_map(&self.cfg));
        self.client = client;
        self.session.provider = CompactString::new(&provider);
        self.session.model = CompactString::new(&model);
        self.session.update_context_window(window);
        self.session.set_input_output_prices(prices);
        self.session
            .set_cache_prices(crate::pricing::cache_prices_for_model(
                &provider,
                &model,
                &self.cfg,
                Some(alias),
                self.session.input_token_cost,
            ));
        self.provider = CompactString::new(&provider);
        self.model = CompactString::new(&model);
        Ok(())
    }

    /// Images for this headless turn: `-i/--image` files (first turn only)
    /// followed by stream-json image blocks already queued on the session.
    /// Refused up front when the turn cannot carry them.
    fn take_headless_media(
        &mut self,
        is_bang: bool,
    ) -> anyhow::Result<Vec<crate::headless_media::Attachment>> {
        let files = std::mem::take(&mut self.cli.image)
            .into_iter()
            .map(crate::headless_media::ImageSource::Path)
            .collect();
        #[cfg_attr(not(feature = "multimodal"), allow(unused_mut))]
        let mut media = crate::headless_media::resolve_images(self.workspace.root(), files)
            .map_err(anyhow::Error::msg)?;
        #[cfg(feature = "multimodal")]
        media.extend(self.session.drain_media());
        if media.is_empty() {
            return Ok(media);
        }
        anyhow::ensure!(!is_bang, "images cannot be attached to a `!` shell command");
        #[cfg(feature = "multimodal")]
        crate::extras::multimodal::ensure_vision(&self.session.provider, &self.session.model)
            .map_err(anyhow::Error::msg)?;
        Ok(media)
    }

    async fn dispatch_print_inner(&mut self) -> anyhow::Result<()> {
        let msg = self.cli.message.join(" ").trim().to_string();
        #[cfg_attr(not(feature = "multimodal"), allow(unused_variables))]
        let media = self.take_headless_media(msg.starts_with('!'))?;
        let schema = self.cli.loaded_output_schema.clone();
        // The schema contract is host text for this request only: a directive
        // keeps it out of the saved prompt, hooks, title and chat history.
        let schema_directive = schema.as_ref().map(|schema| schema.instructions());
        let output = crate::print::HeadlessOutputPolicy::from_cli(&self.cli);
        let json_output = output.format != OutputFormat::Text;
        let identity = (self.session.id.to_string(), self.session.name.to_string());
        // The effective mode and containment: project config or a policy can
        // differ from what the caller asked for (mini-agent-f71r6).
        let permission_mode = self
            .permission
            .as_ref()
            .map(|permission| {
                permission
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .mode()
                    .to_string()
            })
            .unwrap_or_else(|| "standard".to_owned());
        let mut system = serde_json::json!({
            "type":"system", "subtype":"init", "session_id":identity.0,
            "session_name":identity.1, "ephemeral":self.cli.no_session,
            "provider":self.session.provider, "model":self.session.model,
            "cwd":self.workspace.root().to_string_lossy(),
            "permission_mode":permission_mode,
            "sandbox":self.sandbox.effective_summary(),
        });
        crate::print::annotate_stdin_abandoned(&mut system);
        if !self.cfg.provenance.ignored_sensitive.is_empty() {
            // Operators in CI need to see which project settings stayed off.
            system["ignored_project_config_keys"] = serde_json::Value::Array(
                self.cfg
                    .provenance
                    .ignored_sensitive
                    .iter()
                    .flat_map(|(_, keys)| keys.iter().map(|key| serde_json::json!(key)))
                    .collect(),
            );
        }
        output.emit_event(system).await?;
        // The `git status` baseline runs concurrently with the work that
        // cannot change the workspace (compaction, MCP connect, agent build)
        // and is joined before anything that can: the `!` command below, or
        // the model run (mini-agent-vb5vw.59).
        let baseline_task = json_output.then(|| {
            let root = self.workspace.root().to_path_buf();
            tokio::spawn(
                async move { crate::print::capture_workspace_change_baseline(&root).await },
            )
        });
        if msg.starts_with('!') {
            if msg
                .strip_prefix('!')
                .is_some_and(|command| !command.trim().is_empty())
            {
                let change_baseline = join_change_baseline(baseline_task).await;
                let run =
                    crate::print::run_headless_command(self.sandbox.clone().run_explicit_shell(
                        &msg,
                        crate::sandbox::configured_command_limits(),
                        None,
                    ))
                    .await?;
                let result = run.rendered_output();
                let json_context = if json_output {
                    let files_changed = crate::print::files_changed_since(
                        self.workspace.root(),
                        change_baseline.as_ref(),
                        &[],
                    )
                    .await;
                    Some((
                        files_changed,
                        crate::print::HeadlessPricing::from_session(&self.session, &self.cfg),
                    ))
                } else {
                    None
                };
                let mut persistence_failure = None;
                self.session.add_shell_interaction(&msg, &result);
                if !self.cli.no_session {
                    let session = &mut self.session;
                    if let Err(error) =
                        session::storage::save_session_recovering(session, |notice| {
                            eprintln!("warning: {notice}")
                        })
                    {
                        persistence_failure = Some(error);
                    }
                    // Scripted and CI commands stay out of the TUI's Up-arrow
                    // and Ctrl+R input history, like headless prompts
                    // (mini-agent-ukk9a, mini-agent-x4a6f).
                }
                if let Some((files_changed, pricing)) = json_context {
                    let stop_reason = if run.succeeded() && persistence_failure.is_none() {
                        crate::print::HeadlessStopReason::Completed
                    } else {
                        crate::print::HeadlessStopReason::Failed
                    };
                    crate::print::emit_headless_result(
                        &crate::print::render_headless_json(
                            self.workspace.root(),
                            &result,
                            &[],
                            rig::completion::Usage::default(),
                            files_changed,
                            pricing,
                            stop_reason,
                            #[cfg(feature = "goal")]
                            None,
                        )?,
                        output.format,
                        Some((&identity.0, &identity.1)),
                        !self.cli.no_session && persistence_failure.is_none(),
                    )
                    .await?;
                }
                if !json_output {
                    crate::print::headless_stdout_async(format!("{result}\n")).await?;
                }
                if !run.succeeded() {
                    let failure = anyhow::anyhow!("explicit shell command failed");
                    return Err(match persistence_failure {
                        Some(error) => failure.context(format!(
                            "the command result could not be persisted either: {error}"
                        )),
                        None => failure,
                    });
                }
                if let Some(error) = persistence_failure {
                    return Err(error);
                }
            } else {
                anyhow::bail!("empty command after '!'");
            }
        } else {
            let pending_tokens = Session::estimate_tokens(&msg);
            // Preflight: reject locally when the payload cannot fit even after
            // a full compaction. This avoids a provider call that would fail or
            // silently truncate context.
            let quick_models = config::quick_models_map(&self.cfg);
            let reserve = self.cfg.resolve_reserve_tokens(
                &self.session.model,
                quick_models,
                self.session.context_window,
            );
            if self
                .session
                .is_irreducible_with_pending(reserve, pending_tokens)
            {
                anyhow::bail!(
                    "message is too large to fit in the context window \
                     (estimated {pending_tokens} tokens; overhead {oh} tokens; \
                     window {cw} tokens; reserve {reserve} tokens): \
                     reduce the message size, or start fresh by omitting \
                     --continue/--session (or pass --no-session)",
                    oh = self.session.overhead_tokens,
                    cw = self.session.context_window,
                );
            }
            // Already charged to the session; kept to report in the JSON
            // usage and cost and to count toward a goal's first round.
            let admission = crate::spend::run::Run::for_session(
                &mut self.session,
                &self.cfg,
                crate::spend::RequestKind::Turn,
            )
            .admit();
            let prepared = match admission {
                Ok(()) => {
                    compact_headless_session_if_needed(
                        &mut self.session,
                        &self.client,
                        &self.cfg,
                        &self.context,
                        pending_tokens,
                        self.cli.compact_instructions.as_deref(),
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            let compaction_usage = match prepared {
                Ok(usage) => usage,
                Err(error) => {
                    return Err(heap_future(|| {
                        settle_headless_preparation_failure(
                            &mut self.session,
                            &self.cfg,
                            &self.cli,
                            &self.workspace,
                            error,
                        )
                    })
                    .await);
                }
            };
            // A pre-turn compaction (or any earlier change) can leave a native
            // thinking chain that no longer matches the transcript: restart it.
            self.reconcile_headless_native_chain().await?;
            let temperature = config::resolve_temperature(&self.cli, &self.cfg, &self.model);
            let extra_body = provider::merge_extra_body(
                config::resolve_extra_body(&self.cfg, &self.model),
                schema.as_ref().and_then(|schema| {
                    schema.native_params(&self.session.provider, &self.model, &self.cfg)
                }),
            );
            let completion_model = self.client.completion_model_with_cache_ttl(
                self.model.to_string(),
                self.cfg.cache_ttl.unwrap_or_default(),
            );
            let read_tracker = self.session.read_tracker.clone();
            let todo_store = self.session.todos.clone();
            #[cfg(feature = "goal")]
            let goal_store = self.session.goal_store.clone();
            #[cfg(feature = "skills")]
            let skill_service_owner_for_goal =
                std::sync::Arc::new(crate::extras::js::skills::session::SkillServiceOwner::new());
            #[cfg(feature = "mcp")]
            let mut mcp_manager = if let Some(manager) = self.headless_mcp.take() {
                Some(manager)
            } else if !self.cli.mcp_is_eligible(&self.cfg) {
                None
            } else {
                connect_headless_mcp(&self.cfg, &self.workspace)
                    .await
                    .map(std::sync::Arc::new)
            };
            #[cfg(feature = "mcp")]
            if let Some(manager) = mcp_manager.as_deref() {
                validate_tool_allowlist_after_mcp(
                    &self.cli,
                    &self.cfg,
                    self.workspace.root(),
                    manager,
                )
                .await?;
            }
            // The single headless build must see the finished worker probe
            // (mini-agent-nvnkx.147/.167); nothing interactive is waiting.
            heap_future(|| {
                provider::settle_js_probe(
                    &self.cli,
                    &self.cfg,
                    self.session.native_js_context().omitted(),
                )
            })
            .await;
            // Boxed: building an agent pulls in every provider's setup, and this
            // future is inlined into the startup frame otherwise.
            let agent = heap_future(|| {
                provider::build_agent_in_workspace(
                    completion_model,
                    &self.cli,
                    &self.cfg,
                    &self.context,
                    self.workspace.clone(),
                    self.permission.clone(),
                    // Non-interactive dispatch never keeps the ask channel: with
                    // no one draining it, an `Ask` verdict must fail closed as a
                    // denial rather than block forever. See `handle_ask_inner`.
                    None,
                    self.sandbox.clone(),
                    read_tracker,
                    todo_store,
                    #[cfg(feature = "goal")]
                    goal_store,
                    &self.session.id,
                    Some(self.session.tool_result_spills.clone()),
                    self.session.native_js_context(),
                    true,
                    temperature,
                    extra_body,
                    #[cfg(feature = "js")]
                    self.session.js_session_state.clone(),
                    #[cfg(feature = "skills")]
                    skill_service_owner_for_goal.clone(),
                    #[cfg(feature = "mcp")]
                    mcp_manager.as_deref(),
                )
            })
            .await;
            if let Some(snapshot) = agent.context_snapshot() {
                self.session.overhead_tokens = snapshot.tokens;
                self.session.overhead_parts = snapshot.parts.clone();
            }
            #[cfg(feature = "mcp")]
            {
                report_headless_mcp_notices(
                    mcp_manager.as_mut().and_then(std::sync::Arc::get_mut),
                    |notice| eprintln!("{notice}"),
                );
                self.headless_mcp = mcp_manager.clone();
            }
            // No tool can have run yet, so the baseline observes exactly the
            // state it did when it was taken before MCP connect.
            let change_baseline = join_change_baseline(baseline_task).await;
            #[cfg(feature = "subagents")]
            let agent_directive = self.headless_agent_directive.take();
            #[cfg(not(feature = "subagents"))]
            let agent_directive: Option<String> = None;
            let agent = agent.with_headless_turn_directive(
                match (agent_directive, schema_directive.clone()) {
                    (Some(first), Some(second)) => Some(format!("{first}\n\n{second}")),
                    (first, second) => first.or(second),
                },
            );
            #[cfg(all(feature = "hooks", feature = "mcp"))]
            if let Some(scope) = crate::agent::runner::current_hook_work_scope() {
                scope.set_hook_mcp_peers(
                    mcp_manager
                        .as_ref()
                        .map(|manager| manager.hook_peers())
                        .unwrap_or_default(),
                );
            }
            // What the model can actually use, and which configured MCP
            // servers did not connect, before the first request
            // (mini-agent-f71r6).
            if json_output {
                let mut tools: Vec<String> = agent
                    .context_tool_definitions()
                    .await
                    .map(|definitions| {
                        definitions
                            .into_iter()
                            .map(|definition| definition.name)
                            .collect()
                    })
                    .unwrap_or_default();
                tools.sort();
                #[cfg(feature = "mcp")]
                let mcp_servers = match (&mcp_manager, self.cfg.mcp_servers.as_ref()) {
                    (Some(manager), Some(configured)) => manager.server_statuses(configured),
                    // MCP did not start for this run (`--no-tools` or a
                    // `--tools` list naming no MCP tool): say so rather than
                    // implying the configured servers are absent.
                    (None, Some(configured)) => {
                        crate::extras::mcp::McpClientManager::not_started_statuses(configured)
                    }
                    _ => Vec::new(),
                };
                #[cfg(not(feature = "mcp"))]
                let mcp_servers: Vec<serde_json::Value> = Vec::new();
                output
                    .emit_event(serde_json::json!({
                        "type":"system", "subtype":"capabilities",
                        "session_id":identity.0, "tools":tools, "mcp_servers":mcp_servers,
                    }))
                    .await?;
            }
            if let Some(ss) = self.status_signals.as_ref() {
                ss.send_start();
            }
            let history = crate::agent::runner::convert_history_shared_with_tool_result_retention(
                &self.session,
                self.cfg.resolve_keep_recent_tool_results(),
            );
            // Attached images persist as one typed user message and are sent
            // ahead of the prompt, the order a replay produces.
            // A provider-native turn sends one typed user message (images, then
            // the prompt) and records exactly that message; the generic path
            // below adds a separate image message to the history instead.
            #[cfg(feature = "multimodal")]
            let native_turn = agent.history_protocol()
                == crate::session::native_replay::HistoryProtocol::AnthropicMessages
                || self.session.native_history_snapshot().is_some();
            #[cfg(feature = "multimodal")]
            let history = if media.is_empty() {
                history
            } else if native_turn {
                self.session.pending_media.extend(media);
                history
            } else {
                let user = crate::headless_media::images_user_message(&media)?;
                let mut with_images = history.to_vec();
                with_images.push(user.to_message());
                self.session.add_user_message(user);
                with_images.into()
            };
            // Goal verdicts are skill evidence. The recorder lives behind the
            // provider, so the driver installs it rather than building one.
            #[cfg(all(feature = "goal", feature = "skills"))]
            crate::extras::goal::driver::set_outcome_recorder(
                provider::goal_outcome_recorder(
                    &self.cli,
                    &self.cfg,
                    &skill_service_owner_for_goal,
                    &self.workspace,
                    self.session.native_js_context(),
                )
                .await,
            );
            // A run killed by a timeout or SIGKILL must leave a session that
            // `--continue` can load: write the prompt to disk before the first
            // request. The in-memory session is restored, because the finished
            // turn adds its own rows and rewrites the file (mini-agent-nvnkx.269).
            if !self.cli.no_session && self.native_headless.is_none() {
                self.checkpoint_headless_prompt(&msg);
            }
            // Construct the child in heap_future's short frame; Box::pin alone
            // still reserves its temporary in this parent poll frame. The
            // regression consumer uses the unchanged 1 MiB default stack.
            #[cfg(feature = "memory")]
            let relief_memory = self.context.memory.clone();
            let rounds = heap_future(|| {
                run_headless_goal_rounds(
                    &agent,
                    &mut self.session,
                    &self.cli,
                    &self.cfg,
                    &self.sandbox,
                    &self.client,
                    &msg,
                    history,
                    json_output,
                    compaction_usage,
                    &mut self.native_ticket,
                    &mut self.native_headless,
                    #[cfg(feature = "hooks")]
                    &mut self.pending_session_start_context,
                    #[cfg(feature = "hooks")]
                    false,
                )
            });
            #[cfg(feature = "memory")]
            let response_result = HEADLESS_RELIEF_MEMORY.scope(relief_memory, rounds).await;
            #[cfg(not(feature = "memory"))]
            let response_result = rounds.await;
            let mut response_result = response_result;
            // Schema HTTP runs before the measured large final persistence
            // frame is polled; effects, accounting and repair order are unchanged.
            let schema_outcome = heap_future(|| {
                self.prepare_print_schema(&schema, &mut response_result, output, compaction_usage)
            })
            .await;
            heap_future(|| {
                self.finish_print_model(
                    msg,
                    schema,
                    output,
                    identity,
                    change_baseline,
                    compaction_usage,
                    response_result,
                    schema_outcome,
                )
            })
            .await?;
        }

        Ok(())
    }

    /// Drop an unreplayable Anthropic-native thinking chain (compacted
    /// transcript, other model, finite bounds, recoverable refusal) and
    /// continue from the transcript as a new epoch, with a one-line notice on
    /// stderr. The startup ticket republishes the new epoch.
    async fn reconcile_headless_native_chain(&mut self) -> anyhow::Result<()> {
        let Some(cause) = self.session.native_restart_cause() else {
            return Ok(());
        };
        if self.cli.no_session {
            self.session.restart_native_chain()?;
        } else if let Some(ticket) = self.native_ticket.as_mut() {
            let scope = crate::agent::runner::AgentWorkScope::new();
            let cleanup = crate::agent::runner::AgentRunCleanupGuard::auxiliary(scope.clone());
            let result = crate::session::native_publication::restart_with_ticket(
                &mut self.session,
                ticket,
                &scope,
            )
            .await;
            cleanup.settle().await;
            result?;
        } else {
            anyhow::bail!(
                "unfinished native context requires recovery before it can restart; run `/fork` (or restart with `--continue --fork-session`) to continue from the visible transcript"
            );
        }
        eprintln!("{}", cause.notice());
        Ok(())
    }

    /// Save the session with `prompt` appended as its open user turn, then
    /// drop the row again from memory. Best effort: a failed checkpoint must
    /// not stop the run.
    fn checkpoint_headless_prompt(&mut self, prompt: &str) {
        let start = self.session.messages.len();
        self.session.add_message(session::MessageRole::User, prompt);
        let saved = session::storage::save_session_recovering(&mut self.session, |notice| {
            eprintln!("warning: {notice}")
        });
        self.session.truncate_to(start);
        if let Err(error) = saved {
            tracing::warn!(%error, "headless prompt checkpoint was not saved");
        }
    }

    async fn prepare_print_schema(
        &mut self,
        schema: &Option<std::sync::Arc<crate::output_schema::OutputSchema>>,
        response_result: &mut HeadlessRounds,
        output: crate::print::HeadlessOutputPolicy,
        compaction_usage: crate::event::UsageDelta,
    ) -> crate::output_schema::SchemaOutcome {
        if let Some(schema) = schema
            && self.native_headless.is_some()
        {
            // The primary native actor is already canonically committed.
            // A tool-free schema repair changes its signed prefix and needs
            // a separate explicitly owned context, not a generic replay.
            match schema.validate(&response_result.turn.response) {
                Ok(value) => crate::output_schema::SchemaOutcome {
                    result_json: Some(value),
                    exhausted: false,
                },
                Err(_) => {
                    if response_result.turn.failure.is_none() {
                        response_result.turn.failure = Some(anyhow::anyhow!(
                            "the answer did not satisfy the output schema; automatic repair requires a fresh native context"
                        ));
                    }
                    crate::output_schema::SchemaOutcome::default()
                }
            }
        } else if let Some(schema) = schema {
            heap_future(|| {
                crate::output_schema::repair_rounds(
                    response_result,
                    schema,
                    &self.client,
                    &self.cli,
                    &self.cfg,
                    &mut self.session,
                    output,
                    compaction_usage,
                )
            })
            .await
        } else {
            crate::output_schema::SchemaOutcome::default()
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish_print_model(
        &mut self,
        _msg: String,
        schema: Option<std::sync::Arc<crate::output_schema::OutputSchema>>,
        output: crate::print::HeadlessOutputPolicy,
        identity: (String, String),
        change_baseline: Option<crate::print::WorkspaceChangeBaseline>,
        compaction_usage: crate::event::UsageDelta,
        response_result: HeadlessRounds,
        schema_outcome: crate::output_schema::SchemaOutcome,
    ) -> anyhow::Result<()> {
        let json_output = output.format != OutputFormat::Text;
        if let Some(ss) = self.status_signals.as_ref() {
            ss.send_stop();
        }
        // A write, edit or command may already have run before a terminal
        // provider or budget failure. Persist that progress and the
        // incurred usage before propagating the failure, so a resumed
        // session has a durable record of what happened instead of
        // repeating the effects.
        let HeadlessRounds {
            turn:
                crate::agent::runner::HeadlessTurn {
                    response,
                    usage,
                    interactions,
                    mut failure,
                },
            prompt: recorded_prompt,
            persisted: already_persisted,
            relief_usage,
            relief_interactions,
        } = response_result;
        // Priced and charged in one shape whatever the provider.
        let usage: rig::completion::Usage = self
            .cfg
            .normalize_usage(&self.session.provider, usage.into())
            .into();
        // The JSON reports the turn's usage together with the
        // auto-compaction that ran before it (mini-agent-i6q98). The
        // session was charged for that already, so it is added to the
        // reported figure only, never to `usage`, which is charged below.
        let json_usage = crate::event::UsageDelta::from(usage)
            .saturating_add(compaction_usage)
            .saturating_add(relief_usage);
        // Delegated `task` children ran their own model calls; the result
        // reports them too, with a per-child breakdown (mini-agent-nvnkx.151).
        #[cfg(feature = "subagents")]
        let (child_total, child_rows) =
            crate::extras::subagents::child_usage_report(&self.session.id);
        #[cfg(not(feature = "subagents"))]
        let (child_total, child_rows): (
            crate::event::UsageDelta,
            Vec<(String, crate::event::UsageDelta)>,
        ) = Default::default();
        let json_usage: rig::completion::Usage = json_usage.saturating_add(child_total).into();
        // The JSON reports tool traffic over the earlier context-relief
        // segments plus the final one, as `json_usage` does for tokens
        // (mini-agent-bz8k0). Only `interactions` is persisted below: the
        // earlier segments are already in the session.
        let json_context = if json_output {
            Some(
                headless_json_context(
                    self.workspace.root(),
                    change_baseline.as_ref(),
                    &relief_interactions,
                    &interactions,
                    &self.session,
                    &self.cfg,
                )
                .await,
            )
        } else {
            None
        };
        // Snapshot before the session moves into the persistence block.
        #[cfg(feature = "goal")]
        let finished_goal = self.session.goal_store.snapshot();
        let pending_question = failure
            .as_ref()
            .and_then(|error| error.downcast_ref::<crate::question::QuestionRequired>())
            .cloned();
        if let Some(question) = &pending_question {
            self.session.pending_question = Some(question.clone());
        }
        let mut persistence_failure = None;
        let mut title_accounting = None;
        // An ephemeral stream still owns one live conversation. Disk policy
        // must not discard the turn needed by its next input line.
        if !already_persisted {
            crate::print::persist_headless_turn(
                &mut self.session,
                &recorded_prompt,
                &response,
                &interactions,
            );
            let anthropic_native = self.cfg.is_anthropic_native(&self.session.provider);
            self.session
                .charge_usage_delta(usage.into(), anthropic_native);
            // Anchor the context estimate on the turn's real usage so the
            // next pre-turn compaction gate matches the TUI's
            // (mini-agent-nvnkx.163).
            let calls = interactions
                .iter()
                .filter(|message| matches!(message, rig::completion::Message::Assistant { .. }))
                .count() as u64;
            self.session
                .calibrate_from_turn_usage(usage.into(), anthropic_native, calls);
        }
        if !self.cli.no_session {
            let session = &mut self.session;
            let saved = if let Some(owner) = &mut self.native_headless {
                let result = owner.progress(session).await;
                session::storage::report_pending_save_notices(session, |notice| {
                    eprintln!("warning: {notice}")
                });
                result
            } else {
                session::storage::save_session_recovering(session, |notice| {
                    eprintln!("warning: {notice}")
                })
            };
            if let Err(error) = saved {
                persistence_failure = Some(error);
            } else {
                // Persist the actual turn first; title failure cannot lose
                // history. This awaited no-tools request owns its work and
                // adds observed usage at its captured model prices.
                // Print mode never shows the title and a scripted run is
                // latency-sensitive, so the default (session model) title is
                // left to the next interactive resume; only an explicit
                // `session_title_model` is generated here (mini-agent-sskdu.12).
                if failure.is_none() && headless_title_wanted(&self.cfg) {
                    let cost_before = session.total_cost;
                    // This measured large title child must not add its
                    // construction copies to the primary request's poll.
                    let (title_usage, interrupted) = heap_future(|| {
                        session::title::generate_for_session(session, &self.cfg, &self.client)
                    })
                    .await;
                    if title_usage.has_values() {
                        title_accounting = Some(
                            serde_json::json!({"input_tokens":title_usage.input_tokens,"output_tokens":title_usage.output_tokens,"cached_input_tokens":title_usage.cached_input_tokens,"cache_creation_input_tokens":title_usage.cache_creation_input_tokens,"cost":session.total_cost-cost_before}),
                        );
                    }
                    if interrupted {
                        failure = Some(crate::agent::runner::HeadlessInterrupted.into());
                    }
                    let saved = if let Some(owner) = &mut self.native_headless {
                        let result = owner.progress(session).await;
                        session::storage::report_pending_save_notices(session, |notice| {
                            eprintln!("warning: {notice}")
                        });
                        result
                    } else {
                        session::storage::save_session_recovering(session, |notice| {
                            eprintln!("warning: {notice}")
                        })
                    };
                    if let Err(error) = saved {
                        persistence_failure = Some(error);
                    }
                }
                // Scripted and CI prompts stay out of the TUI's Up-arrow and
                // Ctrl+R input history (mini-agent-ukk9a).
            }
        }
        #[cfg_attr(
            not(any(feature = "hooks", feature = "subagents")),
            allow(unused_variables)
        )]
        let session_exit = self.cli.input_format() != crate::cli::InputFormat::StreamJson;
        #[cfg(feature = "subagents")]
        if session_exit {
            self.wait_background_tasks_before_exit().await;
            self.session.close_background_tasks().await;
        }
        if let Some(owner) = &mut self.native_headless {
            #[cfg(feature = "hooks")]
            if session_exit {
                crate::agent::runner::HookBindings::capture()
                    .run(
                        owner
                            .scope
                            .run(crate::extras::hooks::dispatch_session_end("exit")),
                    )
                    .await;
                self.native_session_end_done = true;
            }
            if let Err(error) = owner.finish(&mut self.session).await {
                persistence_failure = Some(error);
            }
        }
        #[cfg(feature = "subagents")]
        if self.native_headless.is_none()
            && !self.cli.no_session
            && !self.session.background_history.is_empty()
            && let Err(error) =
                session::storage::save_session_recovering(&mut self.session, |notice| {
                    eprintln!("warning: {notice}")
                })
        {
            persistence_failure = Some(error);
        }
        session::storage::report_pending_save_notices(&mut self.session, |notice| {
            eprintln!("warning: {notice}")
        });
        if let Some((files_changed, pricing, reported_interactions)) = json_context {
            let stop_reason = if pending_question.is_some() {
                crate::print::HeadlessStopReason::AwaitingUser
            } else if failure.as_ref().is_some_and(|error| {
                error
                    .downcast_ref::<crate::spend::run::BudgetStopped>()
                    .is_some()
            }) {
                crate::print::HeadlessStopReason::Budget
            } else if failure
                .as_ref()
                .is_some_and(|error| error.is::<crate::cli::MaxTurnsStopped>())
            {
                crate::print::HeadlessStopReason::MaxTurns
            } else if failure
                .as_ref()
                .is_some_and(crate::agent::runner::is_headless_interrupt)
            {
                crate::print::HeadlessStopReason::Interrupted
            } else if failure.is_some() || persistence_failure.is_some() {
                crate::print::HeadlessStopReason::Failed
            } else if schema_outcome.exhausted {
                crate::print::HeadlessStopReason::SchemaFailed
            } else {
                // A goal that stopped for a reason of its own reports that
                // reason, so a script can branch on the outcome.
                #[cfg(feature = "goal")]
                {
                    finished_goal
                        .as_ref()
                        .map_or(crate::print::HeadlessStopReason::Completed, |goal| {
                            crate::print::HeadlessStopReason::for_goal(goal.status)
                        })
                }
                #[cfg(not(feature = "goal"))]
                {
                    crate::print::HeadlessStopReason::Completed
                }
            };
            // A run stopped by a turn or budget limit names the limit in
            // `stop_detail`, and `result` falls back to that explanation when
            // the model had written no closing text (mini-agent-qpci0).
            let stop_detail = if matches!(
                stop_reason,
                crate::print::HeadlessStopReason::MaxTurns
                    | crate::print::HeadlessStopReason::Budget
            ) {
                failure.as_ref().map(|error| format!("{error:#}"))
            } else {
                None
            };
            // A failed run names its cause in `error` (the text stderr gets),
            // so a script reading only stdout can tell why (mini-agent-joh4i).
            let error_text = if matches!(stop_reason, crate::print::HeadlessStopReason::Failed) {
                failure
                    .as_ref()
                    .map(|error| format!("{error:#}"))
                    .or_else(|| persistence_failure.as_ref().map(|e| format!("{e:#}")))
            } else {
                None
            };
            let result_text =
                if matches!(stop_reason, crate::print::HeadlessStopReason::Interrupted) {
                    crate::print::interrupted_result(&response)
                } else if response.trim().is_empty()
                    && let Some(detail) = &stop_detail
                {
                    detail.clone()
                } else {
                    response.to_string()
                };
            let rendered = crate::print::render_headless_json(
                self.workspace.root(),
                &result_text,
                &reported_interactions,
                json_usage,
                files_changed,
                pricing,
                stop_reason,
                #[cfg(feature = "goal")]
                finished_goal.as_ref(),
            )?;
            let mut rendered: serde_json::Value = serde_json::from_str(&rendered)?;
            if let Some(question) = &pending_question {
                rendered["pending_question"] = serde_json::to_value(question)?;
            }
            if let Some(detail) = &stop_detail {
                rendered["stop_detail"] = detail.clone().into();
            }
            if let Some(error) = error_text {
                rendered["error"] = error.into();
            }
            if schema.is_some() {
                rendered["result_json"] = schema_outcome
                    .result_json
                    .unwrap_or(serde_json::Value::Null);
            }
            if let Some(accounting) = title_accounting {
                rendered["session_title_usage"] = accounting;
            }
            if !child_rows.is_empty() {
                rendered["subagent_usage"] = crate::print::subagent_usage_json(&child_rows);
            }
            // Delegation telemetry: contract pass, repair, host replacement,
            // turns, tokens, cost units and stop reason per child
            // (mini-agent-964ao).
            #[cfg(feature = "subagents")]
            {
                let (rows, finished) =
                    crate::extras::subagents::telemetry::report(&self.session.id);
                if let Some(json) =
                    crate::extras::subagents::telemetry::delegation_json(&rows, finished)
                {
                    rendered["subagent_delegation"] = json;
                }
            }
            crate::print::emit_headless_result(
                &rendered.to_string(),
                output.format,
                Some((&identity.0, &identity.1)),
                !self.cli.no_session && persistence_failure.is_none(),
            )
            .await?;
        }
        if output.format == OutputFormat::Text && !output.streams_text() {
            crate::print::headless_stdout_async(format!("{response}\n")).await?;
        }
        // A goal that stopped for a reason of its own exits with that
        // reason's code, whatever the output format. The distinction
        // between "resume me" and "stop retrying" is what an unattended
        // caller acts on, and it does not depend on whether a human asked
        // for JSON.
        #[cfg(feature = "goal")]
        if failure.is_none() && persistence_failure.is_none() {
            let goal_stop = finished_goal
                .as_ref()
                .map(|goal| crate::print::HeadlessStopReason::for_goal(goal.status));
            if let Some(reason) = goal_stop
                && reason.exit_code() != 0
            {
                return Err(crate::print::HeadlessGoalExit(reason).into());
            }
        }
        #[cfg(feature = "goal")]
        if failure
            .as_ref()
            .is_some_and(crate::agent::runner::is_headless_interrupt)
            && finished_goal
                .as_ref()
                .is_some_and(|goal| goal.status == crate::extras::goal::GoalStatus::Active)
        {
            crate::print::headless_stderr(format_args!(
                "{}\n",
                crate::extras::goal::interrupt_notice(true)
            ));
        }
        // The turn's own failure wins: a partial persistence failure is
        // reported too, but neither is ever presented as success.
        if let Some(failure) = failure {
            if let Some(error) = persistence_failure {
                return Err(failure.context(format!(
                    "the partial turn could not be persisted either: {error}"
                )));
            }
            return Err(failure);
        }
        if let Some(error) = persistence_failure {
            return Err(error);
        }
        if schema_outcome.exhausted {
            anyhow::bail!("final answer did not satisfy output schema after bounded JSON repairs");
        }
        Ok(())
    }

    #[cfg(feature = "loop")]
    async fn dispatch_loop(mut self) -> anyhow::Result<()> {
        // The goal is installed before the agent is built: the preamble's goal
        // block is captured at build time, and an agent built without it never
        // learns it is working toward anything.
        if !crate::extras::r#loop::headless::install_loop_goal(&self.cli, &self.cfg, &self.session)
            .await?
        {
            return Ok(());
        }
        let model_completion = self.client.completion_model_with_cache_ttl(
            self.model.to_string(),
            self.cfg.cache_ttl.unwrap_or_default(),
        );
        let temperature = config::resolve_temperature(&self.cli, &self.cfg, &self.model);
        let extra_body = config::resolve_extra_body(&self.cfg, &self.model);
        let read_tracker = self.session.read_tracker.clone();
        let todo_store = self.session.todos.clone();
        #[cfg(feature = "goal")]
        let goal_store = self.session.goal_store.clone();
        #[cfg(feature = "mcp")]
        let mut mcp_manager = if !self.cli.mcp_is_eligible(&self.cfg) {
            None
        } else {
            connect_headless_mcp(&self.cfg, &self.workspace).await
        };
        #[cfg(feature = "mcp")]
        if let Some(manager) = mcp_manager.as_ref() {
            validate_tool_allowlist_after_mcp(&self.cli, &self.cfg, self.workspace.root(), manager)
                .await?;
        }
        heap_future(|| {
            provider::settle_js_probe(
                &self.cli,
                &self.cfg,
                self.session.native_js_context().omitted(),
            )
        })
        .await;
        let agent = provider::build_agent_in_workspace(
            model_completion,
            &self.cli,
            &self.cfg,
            &self.context,
            self.workspace.clone(),
            self.permission,
            // Non-interactive dispatch never keeps the ask channel; see the
            // matching note in `dispatch_print`.
            None,
            self.sandbox.clone(),
            read_tracker,
            todo_store,
            #[cfg(feature = "goal")]
            goal_store,
            &self.session.id,
            Some(self.session.tool_result_spills.clone()),
            self.session.native_js_context(),
            true,
            temperature,
            extra_body,
            #[cfg(feature = "js")]
            self.session.js_session_state.clone(),
            #[cfg(feature = "skills")]
            std::sync::Arc::new(crate::extras::js::skills::session::SkillServiceOwner::new()),
            #[cfg(feature = "mcp")]
            mcp_manager.as_ref(),
        )
        .await;
        if let Some(snapshot) = agent.context_snapshot() {
            self.session.overhead_tokens = snapshot.tokens;
            self.session.overhead_parts = snapshot.parts.clone();
        }
        #[cfg(all(feature = "hooks", feature = "mcp"))]
        if let Some(scope) = crate::agent::runner::current_hook_work_scope() {
            scope.set_hook_mcp_peers(
                mcp_manager
                    .as_ref()
                    .map(|manager| manager.hook_peers())
                    .unwrap_or_default(),
            );
        }
        #[cfg(feature = "mcp")]
        report_headless_mcp_notices(mcp_manager.as_mut(), |notice| eprintln!("{notice}"));
        // Boxed: dispatch_loop's future is built on the stack before it is
        // pinned, so anything inlined into it is charged to the startup frame.
        let result = Box::pin(crate::extras::r#loop::headless::run_headless_loop(
            agent,
            &self.cli,
            &self.cfg,
            &self.context,
            &self.session,
            self.status_signals,
            &self.sandbox,
            &self.client,
        ))
        .await;
        #[cfg(feature = "hooks")]
        crate::extras::hooks::dispatch_session_end("exit").await;
        result
    }

    async fn dispatch_interactive(self) -> anyhow::Result<()> {
        let Startup {
            cli,
            cfg,
            mut session,
            mut context,
            workspace,
            client,
            permission,
            ask_tx,
            ask_rx,
            sandbox,
            status_signals,
            paths,
            is_interactive,
            #[cfg(feature = "advisor")]
            handoff_rx,
            #[cfg(feature = "hooks")]
            session_start_task,
            native_startup,
            native_ticket,
            ..
        } = self;

        crate::update::spawn_startup_notice(&cli, &cfg, is_interactive, &paths.state_dir);
        if let Some(notice) = crate::update::headless_notice(&cli, &cfg, &paths.state_dir) {
            eprintln!("{notice}");
        }
        // The current session is already claimed, so it is never pruned.
        drop(spawn_session_housekeeping(
            cfg.session_retention_days.filter(|days| *days > 0),
            true,
        ));
        // Creating a context-file template is a filesystem setup action, not
        // permission to start an agent turn. Only an explicit CLI message may
        // auto-trigger interactive execution.
        let auto_trigger_msg = interactive_initial_message(&cli);

        crate::ui::run_interactive(
            crate::ui::state::UiContext::new(
                &cli,
                &cfg,
                &mut session,
                &mut context,
                workspace,
                client,
                permission,
                ask_tx,
                sandbox,
                status_signals,
            )
            .with_native_publication(native_startup, native_ticket),
            None,
            ask_rx,
            auto_trigger_msg,
            #[cfg(feature = "advisor")]
            handoff_rx,
            #[cfg(feature = "hooks")]
            session_start_task,
        )
        .await?;

        Ok(())
    }
}

fn interactive_initial_message(cli: &Cli) -> Option<String> {
    if cli.print {
        return None;
    }
    let message = cli.message.join(" ");
    (!message.trim().is_empty()).then_some(message)
}

/// Startup-banner lines for a JavaScript runtime or learned-skill subsystem the
/// worker-containment preflight refused, carrying that preflight's reason
/// verbatim.
///
/// The gate can remove the `js` tool and the entire learned-skill subsystem
/// with no other visible sign — the tool is simply absent — so the banner is
/// the only surface an operator who never runs `/toggle` or `--print-config`
/// sees. A pending initial report adds no line because no preflight decision
/// has been made yet. A real refusal remains visible even if the other
/// subsystem is pending, available, or not compiled.
///
/// Kept pure and out of the renderer so the reason-propagation contract is
/// unit-testable without a terminal.
pub(crate) fn js_runtime_banner_lines(report: &provider::JsRuntimeReport) -> Vec<String> {
    use provider::RuntimeAvailability::Unavailable;
    fn actual_refusal(availability: &provider::RuntimeAvailability) -> Option<&str> {
        match availability {
            Unavailable { reason } if reason != provider::JS_RUNTIME_PROBE_PENDING_REASON => {
                Some(reason.as_str())
            }
            _ => None,
        }
    }
    match (
        actual_refusal(&report.javascript),
        actual_refusal(&report.learned_skills),
    ) {
        // The learned-skill refusal is derived from the JavaScript one
        // (`requires the contained JavaScript worker: <reason>`), so one line
        // names both subsystems and repeats the single underlying reason.
        (Some(reason), Some(_)) => vec![format!(
            "[!] JavaScript runtime and learned skills unavailable: {reason}"
        )],
        (Some(reason), _) => {
            vec![format!("[!] JavaScript runtime unavailable: {reason}")]
        }
        (_, Some(reason)) => vec![format!("[!] learned skills unavailable: {reason}")],
        _ => Vec::new(),
    }
}

/// Install the goal named by `--goal`, if any.
///
/// Refuses rather than silently discarding an unfinished goal from a resumed
/// session: its rounds, verdicts and reports are the record of work done so
/// far. `--goal-replace` is the explicit override.
#[cfg(feature = "goal")]
fn apply_goal_flags(cli: &Cli, cfg: &config::Config, session: &Session) -> anyhow::Result<()> {
    use crate::extras::goal::{ContinuationMode, DEFAULT_RESTART_SUMMARY_CHARS, Goal};

    // Without tools the agent can never file a report, so every round would
    // look like a stall. Say so at startup rather than after three wasted
    // rounds. This holds for a goal resumed from the session too: `--continue`
    // can carry a live goal into a run that has no way to advance it.
    let has_live_goal = session.goal_store.is_live();
    let Some(objective) = cli
        .goal_args
        .goal
        .as_deref()
        .map(str::trim)
        .filter(|o| !o.is_empty())
    else {
        if cli.goal_args.goal_resume {
            if cli.resolve_no_tools(cfg) {
                anyhow::bail!("a goal needs the goal_report tool; remove --no-tools");
            }
            let max_rounds = cli.goal_args.goal_max_rounds;
            let resumed = session.goal_store.with_mut(|goal| {
                if let Some(max_rounds) = max_rounds {
                    goal.bounds.max_rounds = max_rounds.max(1);
                }
                goal.resume()
            });
            return match resumed {
                Some(true) => Ok(()),
                Some(false) => anyhow::bail!(
                    "the session's goal is finished and cannot resume; start a new one with --goal"
                ),
                None => anyhow::bail!("--goal-resume needs a session with a goal (use --continue)"),
            };
        }
        // The answer to a goal's question is what it was waiting for, as in
        // the terminal: with a prompt given, the goal resumes.
        if !cli.message.is_empty() {
            session.goal_store.with_mut(|goal| {
                if goal.status == crate::extras::goal::GoalStatus::AwaitingUser {
                    goal.resume();
                }
            });
        }
        if has_live_goal && cli.resolve_no_tools(cfg) {
            anyhow::bail!(
                "this session has an unfinished goal, which needs the goal_report tool; \
                 remove --no-tools, or clear the goal"
            );
        }
        return Ok(());
    };
    if cli.resolve_no_tools(cfg) {
        anyhow::bail!("a goal needs the goal_report tool; remove --no-tools to use --goal");
    }

    // Configuration first, then the flags: a flag typed on the command line
    // overrides the file it names, and a check typed there is additive to
    // whatever the project already required.
    let mut goal = Goal::configured(
        objective,
        cli.goal_args.goal_done.clone(),
        crate::extras::goal::GoalDefaults {
            cfg,
            provider: &session.provider,
            model: &session.model,
        },
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    if let Some(max_rounds) = cli.goal_args.goal_max_rounds {
        goal.bounds.max_rounds = max_rounds.max(1);
    }
    if let Some(mode) = cli.goal_args.goal_continuation.as_deref() {
        goal.continuation = match mode {
            "restart" => ContinuationMode::Restart {
                summary_chars: DEFAULT_RESTART_SUMMARY_CHARS,
            },
            _ => ContinuationMode::Continue,
        };
    }
    for command in &cli.goal_args.goal_check {
        goal.checks
            .push(crate::extras::goal::GoalCheck::new(command.clone()));
    }

    session
        .goal_store
        .set(goal, cli.goal_args.goal_replace)
        .map_err(|error| anyhow::anyhow!("{error} (or pass --goal-replace)"))
}

/// The goal handoff tracks live recording independently of the save result.
/// `persist_round` always records before attempting disk IO, so a finalizer
/// must retry only that IO after an error (mini-agent-gkqd4.3).
#[cfg(feature = "goal")]
fn record_headless_goal_round(
    session: &mut Session,
    prompt: &str,
    turn: crate::agent::runner::HeadlessTurn,
    cfg: &Config,
    no_session: bool,
    recorded: &mut bool,
) -> anyhow::Result<()> {
    if *recorded {
        return Ok(());
    }
    let result = crate::extras::goal::driver::persist_round(session, prompt, turn, cfg, no_session);
    *recorded = true;
    result.map(|_| ())
}

/// Drive `--loop` rounds through the goal engine.
///
/// The loop's own reporting is preserved: each round prints its banner and the
/// gate's decision on stderr, so a loop log still reads as a loop log.
#[cfg(all(feature = "goal", feature = "loop"))]
pub(crate) async fn run_goal_rounds_for_loop(
    agent: &provider::AnyAgent,
    session: &mut Session,
    cli: &Cli,
    cfg: &config::Config,
    sandbox: &crate::sandbox::Sandbox,
    client: &provider::AnyClient,
    prompt: &str,
) -> anyhow::Result<()> {
    // The first iteration gets the same framing every later one does: the
    // objective, the round header, and the plan file re-read fresh. Passing the
    // bare prompt meant a `--loop-max 1` run never saw its own plan.
    let first_prompt = session
        .goal_store
        .snapshot()
        .map(|goal| crate::extras::goal::driver::first_round_prompt(&goal))
        .unwrap_or_else(|| prompt.to_string());

    // A resumed session's history reaches the first iteration. Later ones are
    // restart rounds and deliberately start clean, carrying the objective and
    // a harness-built summary instead.
    let history = crate::agent::runner::convert_history_shared_with_tool_result_retention(
        session,
        cfg.resolve_keep_recent_tool_results(),
    );

    let mut native_ticket = None;
    let mut native_owner = None;
    #[cfg(feature = "hooks")]
    let mut startup_context = None;
    let rounds = heap_future(|| {
        run_headless_goal_rounds(
            agent,
            session,
            cli,
            cfg,
            sandbox,
            client,
            &first_prompt,
            history,
            false,
            crate::event::UsageDelta::default(),
            &mut native_ticket,
            &mut native_owner,
            #[cfg(feature = "hooks")]
            &mut startup_context,
            #[cfg(feature = "hooks")]
            true,
        )
    })
    .await;
    if let Some(failure) = rounds.turn.failure.as_ref()
        && let Some(question) = failure.downcast_ref::<crate::question::QuestionRequired>()
    {
        session.pending_question = Some(question.clone());
        if !rounds.persisted {
            crate::extras::goal::driver::persist_round(
                session,
                &rounds.prompt,
                crate::agent::runner::HeadlessTurn {
                    response: rounds.turn.response.clone(),
                    usage: rounds.turn.usage,
                    interactions: rounds.turn.interactions.clone(),
                    failure: None,
                },
                cfg,
                cli.no_session,
            )?;
        }
    }
    if let Some(failure) = rounds.turn.failure {
        return Err(failure);
    }

    // A loop that stopped because the agent is blocked, or waiting on the
    // user, or stalled, has not done what was asked. Reporting that as success
    // is how an unattended caller retries forever, or stops retrying something
    // that only needed an answer.
    let stop_reason = session
        .goal_store
        .snapshot()
        .map(|goal| crate::print::HeadlessStopReason::for_goal(goal.status));
    match stop_reason {
        // A loop that spent its iteration cap with the validation still
        // failing is not done: it exits 24 like a budget-limited goal, so CI
        // can tell an exhausted loop from a passing one (mini-agent-u0t2v).
        None => Ok(()),
        Some(reason) if reason.exit_code() == 0 => Ok(()),
        Some(reason) => Err(crate::print::HeadlessGoalExit(reason).into()),
    }
}

/// Run one headless turn, then keep running goal rounds while the gate asks
/// for them.
///
/// Without an active goal this is exactly the single turn `-p` has always run,
/// so nothing changes for callers that do not use goals. With one, each round
/// is a fresh agent run with its own turn and token budget, and the decision
/// that produced it is written to stderr so a CI log shows why the agent kept
/// going.
///
/// The agent is reused between rounds: the goal preamble block is static for
/// the goal's life, so a rebuild would produce an identical system prompt.
#[allow(clippy::too_many_arguments)]
async fn run_bound_headless_segment(
    agent: &provider::AnyAgent,
    session: &mut Session,
    cli: &Cli,
    cfg: &config::Config,
    message: &str,
    history: std::sync::Arc<[rig::completion::Message]>,
    output: crate::print::HeadlessOutputPolicy,
    question_turn: crate::question::QuestionTurn,
    native_ticket: &mut Option<crate::session::native_publication::NativePublicationTicket>,
    native_owner: &mut Option<provider::NativeRunOwner>,
    mid_turn_armed: bool,
    #[cfg(feature = "hooks")] startup_context: &mut Option<
        crate::extras::hooks::OwnedSessionStartContext,
    >,
    #[cfg(feature = "agent-skills")] instruction_turn: Option<
        std::sync::Arc<crate::extras::skills::session::InstructionTurn>,
    >,
    #[cfg(feature = "hooks")] loop_info: Option<crate::extras::hooks::LoopInfo>,
) -> (crate::agent::runner::HeadlessTurn, bool) {
    use crate::session::native_replay::{HistoryProtocol, ReplayBoundary, RetiredNativeOutcome};
    let native = agent.history_protocol() == HistoryProtocol::AnthropicMessages
        || session.native_history_snapshot().is_some();
    if !native {
        // A non-native model (for example --resume-provider) continues a
        // native-bearing session on the plain transcript path. The idle startup
        // ticket has no model work to guard, so it is retired back to a healthy
        // checkpoint first; the turn-end save then republishes under the same
        // owner instead of leaving the file in flight (mini-agent-nvnkx.264).
        if !cli.no_session
            && let Some(ticket) = native_ticket.take()
            && let Err(error) =
                crate::session::native_publication::retire_idle_startup(session, ticket).await
        {
            return (
                crate::agent::runner::HeadlessTurn::failed_before_start(error),
                false,
            );
        }
        let turn = heap_future(|| {
            let agent = agent.clone();
            #[cfg(feature = "agent-skills")]
            let agent = agent.with_instruction_turn(instruction_turn);
            let agent = agent
                .with_main_session(cfg, session)
                .with_spend_for_session(session, cfg, crate::spend::RequestKind::Turn)
                .with_file_checkpoints(session.file_checkpoints.recorder(
                    &session.id,
                    session.messages.len(),
                    cli.no_session,
                ))
                .with_question_turn(Some(question_turn));
            async move {
                agent
                    .run_print_with_output(
                        message,
                        output,
                        &cfg.retry,
                        history,
                        #[cfg(feature = "hooks")]
                        loop_info,
                    )
                    .await
            }
        })
        .await;
        return (turn, false);
    }
    let failed = |error: anyhow::Error| {
        (
            crate::agent::runner::HeadlessTurn::failed_before_start(error),
            false,
        )
    };
    if native_owner.is_some() {
        return failed(anyhow::anyhow!(
            "native automatic round requires its prior retired context owner"
        ));
    }
    if !cli.no_session && native_ticket.is_none() {
        return failed(anyhow::anyhow!("native context requires its startup owner"));
    }
    *native_owner = Some(provider::NativeRunOwner::new(native_ticket.take()));
    let owner = native_owner.as_mut().unwrap();
    let spend = crate::spend::run::Run::for_session(session, cfg, crate::spend::RequestKind::Turn);
    if let Err(error) = owner.scope.run(async { spend.prepare().await }).await {
        return failed(error);
    }
    session.pending_question = None;
    // Images attached to this turn travel with its prompt as one typed user
    // message that the native feed records verbatim.
    #[cfg(feature = "multimodal")]
    let typed_user = {
        let media = session.drain_media();
        if media.is_empty() {
            None
        } else {
            match crate::headless_media::user_message_with_text(&media, message) {
                Ok(user) => Some(user),
                Err(error) => return failed(error),
            }
        }
    };
    if let Err(error) = {
        let result = owner.progress(session).await;
        session::storage::report_pending_save_notices(session, |notice| {
            eprintln!("warning: {notice}")
        });
        result
    } {
        return failed(error);
    }
    #[cfg(feature = "goal")]
    if session.goal_store.is_live() {
        return failed(anyhow::anyhow!(
            "native automatic goal work requires its round publication owner; ordinary print is available"
        ));
    }
    let pricing = crate::print::HeadlessPricing::from_session(session, cfg);
    let boundary = match session.native_history_snapshot() {
        Some(saved) => match saved.saved_boundary() {
            Ok(value) => value,
            Err(error) => return failed(error.into()),
        },
        None => ReplayBoundary::CompletedTurn,
    };
    let file_checkpoints =
        session
            .file_checkpoints
            .recorder(&session.id, session.messages.len(), cli.no_session);
    let bound = heap_future(|| {
        let agent = agent.clone();
        #[cfg(feature = "agent-skills")]
        let agent = agent.with_instruction_turn(instruction_turn);
        let agent = agent
            .with_main_session(cfg, session)
            .with_spend(Some(spend))
            .with_file_checkpoints(file_checkpoints.clone())
            .with_question_turn(Some(question_turn));
        std::future::ready(agent.bind_native_turn(
            session,
            history,
            boundary,
            provider::RecordedToolIds::Canonical,
        ))
    })
    .await;
    #[cfg_attr(not(feature = "hooks"), allow(unused_mut))]
    let (agent, mut binding) = match bound {
        Ok(value) => value,
        Err(error) => return failed(error.into()),
    };
    #[cfg(feature = "hooks")]
    if let Some(context) = startup_context.take() {
        if let Err(error) = binding.append_owned_startup_context(session, context) {
            return failed(error.into());
        }
        file_checkpoints.rebase_turn(session.messages.len());
        if let Err(error) = {
            let result = owner.progress(session).await;
            session::storage::report_pending_save_notices(session, |notice| {
                eprintln!("warning: {notice}")
            });
            result
        } {
            return failed(error);
        }
    }
    if let Some(ticket) = &mut owner.ticket
        && let Err(error) = binding.pair_publication(session, ticket)
    {
        return failed(error);
    }
    #[cfg(feature = "multimodal")]
    let agent = agent.with_headless_user(typed_user.clone());
    let history = binding.history();
    owner.binding = Some(binding);
    // Provider-native replay history cannot be summarized in place (its signed
    // thinking blocks and tool_use/tool_result pairing must replay verbatim),
    // so pressure at a tool-batch boundary ends this segment cleanly instead
    // of running into a provider context error (mini-agent-q3ki6).
    // `run_bound_headless_round` then closes the native epoch, compacts the
    // saved transcript and resumes in a new epoch (mini-agent-tmysj).
    let mid_turn = (mid_turn_armed && cfg.resolve_compact_enabled() && session.context_window > 0)
        .then(|| {
            // Byte pressure (images) ends the segment at the next boundary,
            // even when the token threshold is disabled.
            cfg.resolve_mid_turn_trigger_threshold(
                session.mid_turn_size_pressure(cfg.resolve_compact_size_fraction()),
            )
        })
        .flatten()
        .map(|threshold| crate::agent::runner::HeadlessMidTurnPolicy {
            window: session.context_window,
            threshold,
            anthropic_native: cfg.is_anthropic_native(&session.provider),
            baseline_estimate: session
                .effective_context_tokens()
                .saturating_add(Session::estimate_tokens(message)),
        });
    let mut turn = heap_future(|| {
        crate::agent::runner::with_headless_mid_turn(
            mid_turn,
            agent.run_print_with_output(
                message,
                output,
                &cfg.retry,
                history,
                #[cfg(feature = "hooks")]
                loop_info,
            ),
        )
    })
    .await;
    if let Some(boundary) = turn.failure.as_ref().and_then(|error| {
        error
            .downcast_ref::<crate::agent::runner::MidTurnCompactionBoundary>()
            .copied()
    }) {
        turn.failure = Some(
            crate::agent::runner::NativeContextFull {
                pressure: boundary.pressure,
                session_id: session.id.to_string(),
            }
            .into(),
        );
    }
    // The producer returned only after its exact model and scoped effects joined.
    owner.outcome = if turn.failure.is_none() {
        RetiredNativeOutcome::Completed
    } else if turn.failure.as_ref().is_some_and(|error| {
        error
            .downcast_ref::<crate::question::QuestionRequired>()
            .is_some()
            || error
                .downcast_ref::<crate::agent::runner::NativeContextFull>()
                .is_some()
    }) {
        // A question or a context-full stop both end exactly at a complete
        // tool reply, which the native history keeps verbatim.
        RetiredNativeOutcome::LiveToolReply
    } else {
        RetiredNativeOutcome::Incomplete
    };
    session.pending_question = turn
        .failure
        .as_ref()
        .and_then(|error| error.downcast_ref::<crate::question::QuestionRequired>())
        .cloned();
    let usage = cfg.normalize_usage(&session.provider, turn.usage.into());
    let binding = owner.binding.as_ref().unwrap();
    #[cfg(feature = "multimodal")]
    let prompt_input = match typed_user {
        Some(user) => crate::agent::input::PromptInput::user(user),
        None => crate::agent::input::PromptInput::text(message.to_owned()),
    };
    #[cfg(not(feature = "multimodal"))]
    let prompt_input = crate::agent::input::PromptInput::text(message.to_owned());
    let committed = binding.commit_canonical_input_into_with_outcome(
        session,
        &prompt_input,
        &turn.response,
        &turn.interactions,
        usage,
        pricing,
        owner.outcome,
    );
    if let Err(reason) = committed {
        turn.failure = Some(match turn.failure.take() {
            Some(error) => error.context(reason),
            None => reason.into(),
        });
    }
    if session.native_frontier.refusal().is_some() {
        if let Some(ticket) = owner.ticket.take()
            && let Err(error) = binding
                .publish_refused_owned(session, ticket, &owner.scope)
                .await
        {
            turn.failure = Some(error);
        }
    } else if let Err(error) = {
        let result = owner.progress(session).await;
        session::storage::report_pending_save_notices(session, |notice| {
            eprintln!("warning: {notice}")
        });
        result
    } {
        turn.failure = Some(error);
    }
    (turn, true)
}

/// The outcome of one native context relief between headless segments.
enum NativeRelief {
    /// The saved transcript was compacted and the chain restarted as a new
    /// epoch; the next segment continues on it. `freed` is whether the
    /// compaction reduced the context estimate.
    Compacted { freed: bool },
    /// Nothing older than the recent history exists to compact.
    NothingToCompact,
}

/// Close the native epoch at a tool-batch boundary, compact the saved
/// transcript and restart the thinking chain from it as a new epoch, exactly
/// as `reopen_native_turn` does between multi-turn prompts (mini-agent-tmysj).
///
/// The segment's records are already committed in the session with a
/// `LiveToolReply` boundary. Whatever fails after the owner retired leaves
/// that finished owner in place, so the caller's ordinary end-of-run
/// publication stays valid.
async fn relieve_native_headless_segment(
    session: &mut Session,
    cfg: &config::Config,
    cli: &Cli,
    client: &provider::AnyClient,
    native_owner: &mut Option<provider::NativeRunOwner>,
    native_ticket: &mut Option<crate::session::native_publication::NativePublicationTicket>,
    relief_usage: &mut crate::event::UsageDelta,
) -> anyhow::Result<NativeRelief> {
    let pending_tokens =
        Session::estimate_tokens(crate::agent::runner::HEADLESS_CONTEXT_RELIEF_PROMPT);
    #[cfg(feature = "memory")]
    let memory = headless_relief_memory();
    if headless_compaction_plan_with(
        session,
        cfg,
        pending_tokens,
        #[cfg(feature = "memory")]
        memory.as_deref(),
        true,
    )
    .is_none()
        && !headless_tail_exceeds_window(
            session,
            cfg,
            pending_tokens,
            #[cfg(feature = "memory")]
            memory.as_deref(),
        )
    {
        return Ok(NativeRelief::NothingToCompact);
    }
    let owner = native_owner
        .as_mut()
        .ok_or_else(|| anyhow::anyhow!("native context owner is missing"))?;
    // Publish the retired LiveToolReply boundary before the transcript changes.
    owner.finish(session).await?;
    let tokens_before = session
        .cold_context_tokens_after_tool_result_pruning(cfg.resolve_keep_recent_tool_results());
    match compact_headless_session(
        session,
        client,
        cfg,
        #[cfg(feature = "memory")]
        memory.as_deref(),
        pending_tokens,
        cli.compact_instructions.as_deref(),
        true,
        // Native sessions carry a thinking chain, which a cache fork cannot
        // replay: they always take the text summarizer.
        None,
    )
    .await
    {
        Ok((usage, true)) => *relief_usage = relief_usage.saturating_add(usage),
        Ok((usage, false)) => {
            *relief_usage = relief_usage.saturating_add(usage);
            return Ok(NativeRelief::NothingToCompact);
        }
        Err(error) => {
            if let Some(observed) = error.downcast_ref::<HeadlessCompactionUsage>() {
                *relief_usage = relief_usage.saturating_add(observed.0);
            }
            return Err(error);
        }
    }
    let freed = session
        .cold_context_tokens_after_tool_result_pruning(cfg.resolve_keep_recent_tool_results())
        < tokens_before;
    if cli.no_session {
        session.restart_native_chain()?;
    } else {
        // Opens a fresh ticket on the compacted transcript; an unreplayable
        // chain is restarted (with its one-line notice) before it publishes.
        let publication =
            crate::session::native_publication::NativeStartupPublication::begin(session).await?;
        *native_ticket = Some(publication.into_model_ticket(session).await?);
    }
    *native_owner = None;
    Ok(NativeRelief::Compacted { freed })
}

/// One headless round on a provider-native session, with context relief.
///
/// A segment that stops at a complete tool batch because real prompt pressure
/// crossed `mid_turn_compact_threshold` is not a dead end: the native epoch is
/// closed, the saved transcript is compacted, the chain restarts as a new
/// epoch and the task resumes with the relief prompt. Relief continues for as
/// long as each compaction frees space and tools ran since the previous relief;
/// it stops, with the reason named in the error, when nothing is left to
/// compact, a compaction frees no space or fails, or two consecutive reliefs
/// happen with no tool progress in between (mini-agent-tmysj, mini-agent-sfbv9).
/// Non-native sessions run exactly one segment.
#[allow(clippy::too_many_arguments)]
async fn run_bound_headless_round(
    agent: &provider::AnyAgent,
    session: &mut Session,
    cli: &Cli,
    cfg: &config::Config,
    client: &provider::AnyClient,
    message: &str,
    history: std::sync::Arc<[rig::completion::Message]>,
    output: crate::print::HeadlessOutputPolicy,
    question_turn: crate::question::QuestionTurn,
    native_ticket: &mut Option<crate::session::native_publication::NativePublicationTicket>,
    native_owner: &mut Option<provider::NativeRunOwner>,
    relief_usage: &mut crate::event::UsageDelta,
    // Tool traffic of the earlier segments of this round (mini-agent-yt0mb).
    relief_interactions: &mut Vec<rig::completion::Message>,
    #[cfg(feature = "hooks")] startup_context: &mut Option<
        crate::extras::hooks::OwnedSessionStartContext,
    >,
    #[cfg(feature = "agent-skills")] instruction_turn: Option<
        std::sync::Arc<crate::extras::skills::session::InstructionTurn>,
    >,
    #[cfg(feature = "hooks")] loop_info: Option<crate::extras::hooks::LoopInfo>,
) -> (crate::agent::runner::HeadlessTurn, bool) {
    let mut prompt = message.to_owned();
    let mut history = history;
    let mut reliefs = 0usize;
    let mut last_freed_nothing = false;
    // Turns and tokens spent by earlier segments of this prompt count against
    // the later ones (mini-agent-djjua).
    let budget_carry = std::sync::Arc::new(crate::agent::runner::HeadlessBudgetCarry::default());
    loop {
        let (mut turn, persisted) = crate::agent::runner::with_headless_budget_carry(
            budget_carry.clone(),
            run_bound_headless_segment(
                agent,
                session,
                cli,
                cfg,
                &prompt,
                history.clone(),
                output,
                question_turn.clone(),
                native_ticket,
                native_owner,
                true,
                #[cfg(feature = "hooks")]
                startup_context,
                #[cfg(feature = "agent-skills")]
                instruction_turn.clone(),
                #[cfg(feature = "hooks")]
                loop_info,
            ),
        )
        .await;
        let Some(full) = turn
            .failure
            .as_ref()
            .and_then(|error| error.downcast_ref::<crate::agent::runner::NativeContextFull>())
            .cloned()
        else {
            return (turn, persisted);
        };
        if !persisted
            || !cfg.resolve_compact_enabled()
            || crate::print::headless_force_stopped()
            || native_owner.is_none()
        {
            return (turn, persisted);
        }
        let stop = |turn: &mut crate::agent::runner::HeadlessTurn, why: String| {
            turn.failure =
                Some(anyhow::Error::new(full.clone()).context(format!("{full} ({why})")));
        };
        if reliefs > 0 && turn.interactions.is_empty() {
            stop(
                &mut turn,
                format!(
                    "context relief stopped after {reliefs} compaction(s): the segment since the last one ran no tools, so another compaction cannot help"
                ),
            );
            return (turn, persisted);
        }
        if last_freed_nothing {
            stop(
                &mut turn,
                format!(
                    "context relief stopped after {reliefs} compaction(s): the last compaction freed no space"
                ),
            );
            return (turn, persisted);
        }
        let usage = cfg.normalize_usage(&session.provider, turn.usage.into());
        if let Err(error) = crate::print::headless_stderr_async(
            "mid-turn context relief: compacting the headless session and continuing...\n"
                .to_owned(),
        )
        .await
        {
            stop(
                &mut turn,
                format!("context relief could not report: {error:#}"),
            );
            return (turn, persisted);
        }
        match relieve_native_headless_segment(
            session,
            cfg,
            cli,
            client,
            native_owner,
            native_ticket,
            relief_usage,
        )
        .await
        {
            Ok(NativeRelief::Compacted { freed }) => {
                reliefs += 1;
                last_freed_nothing = !freed;
                *relief_usage = relief_usage.saturating_add(usage);
                relief_interactions.append(&mut turn.interactions);
                prompt = crate::agent::runner::HEADLESS_CONTEXT_RELIEF_PROMPT.to_owned();
                history = crate::agent::runner::convert_history_shared_with_tool_result_retention(
                    session,
                    cfg.resolve_keep_recent_tool_results(),
                );
            }
            Ok(NativeRelief::NothingToCompact) => return (turn, persisted),
            Err(error) => {
                stop(
                    &mut turn,
                    format!("context relief after {reliefs} compaction(s) failed: {error:#}"),
                );
                return (turn, persisted);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_headless_goal_rounds(
    agent: &provider::AnyAgent,
    #[cfg_attr(not(feature = "goal"), allow(unused_variables))] session: &mut Session,
    cli: &Cli,
    cfg: &config::Config,
    #[cfg_attr(not(feature = "goal"), allow(unused_variables))] sandbox: &crate::sandbox::Sandbox,
    #[cfg_attr(not(feature = "goal"), allow(unused_variables))] client: &provider::AnyClient,
    message: &str,
    history: std::sync::Arc<[rig::completion::Message]>,
    json_output: bool,
    // Normalized usage of the auto-compaction that ran before the first
    // round. The session has already been charged for it; its tokens count
    // toward the goal's first round (mini-agent-i6q98).
    #[cfg_attr(not(feature = "goal"), allow(unused_variables))]
    compaction_usage: crate::event::UsageDelta,
    // Whether these rounds are a `--loop`. A loop's iterations have always been
    // reported to `Stop` hooks as `loop_iteration`/`loop_active`, and folding
    // the loop onto the goal driver must not silently empty those fields for
    // everyone who reads them.
    native_ticket: &mut Option<crate::session::native_publication::NativePublicationTicket>,
    native_owner: &mut Option<provider::NativeRunOwner>,
    #[cfg(feature = "hooks")] startup_context: &mut Option<
        crate::extras::hooks::OwnedSessionStartContext,
    >,
    #[cfg(feature = "hooks")] loop_mode: bool,
) -> HeadlessRounds {
    // Plain print has no goal engine to poll. Keep the independently
    // measured automatic-round future behind its own constructor boundary.
    #[cfg(feature = "goal")]
    let plain = !session.goal_store.is_active();
    #[cfg(not(feature = "goal"))]
    let plain = true;
    if plain {
        session.pending_question = None;
        #[cfg(feature = "agent-skills")]
        let instruction_turn = agent.instruction_services().map(|services| {
            crate::extras::skills::session::InstructionTurn::new(services.clone(), None)
        });
        #[cfg(feature = "agent-skills")]
        if let Some(services) = agent.instruction_services() {
            services.report_rejections_once().await;
        }
        let output = if cli.is_loop_mode() && !cli.print {
            crate::print::HeadlessOutputPolicy::legacy(cli.pure_stdout, !json_output)
        } else {
            crate::print::HeadlessOutputPolicy::from_cli(cli)
        };
        let mut native_relief_usage = crate::event::UsageDelta::default();
        let mut native_relief_interactions = Vec::new();
        let (turn, persisted) = if agent.history_protocol()
            == crate::session::native_replay::HistoryProtocol::AnthropicMessages
            || session.native_history_snapshot().is_some()
        {
            heap_future(|| {
                run_bound_headless_round(
                    agent,
                    session,
                    cli,
                    cfg,
                    client,
                    message,
                    history,
                    output,
                    crate::question::QuestionTurn::default(),
                    native_ticket,
                    native_owner,
                    &mut native_relief_usage,
                    &mut native_relief_interactions,
                    #[cfg(feature = "hooks")]
                    startup_context,
                    #[cfg(feature = "agent-skills")]
                    instruction_turn,
                    #[cfg(feature = "hooks")]
                    None,
                )
            })
            .await
        } else {
            // An inactive goal has no automatic rounds. Keep its measured
            // 141 KiB polling frame off the ordinary one-turn HTTP path.
            let relieved = heap_future(|| {
                run_relieved_headless_turn(
                    agent,
                    session,
                    cli,
                    cfg,
                    client,
                    message,
                    history,
                    output,
                    crate::question::QuestionTurn::default(),
                    #[cfg(feature = "agent-skills")]
                    instruction_turn,
                    #[cfg(feature = "hooks")]
                    loop_mode,
                )
            })
            .await;
            return relieved.into();
        };
        return HeadlessRounds {
            turn,
            prompt: message.to_owned(),
            persisted,
            relief_usage: native_relief_usage,
            relief_interactions: native_relief_interactions,
        };
    }
    heap_future(|| {
        run_headless_goal_rounds_inner(
            agent,
            session,
            cli,
            cfg,
            sandbox,
            client,
            message,
            history,
            json_output,
            compaction_usage,
            native_ticket,
            native_owner,
            #[cfg(feature = "hooks")]
            startup_context,
            #[cfg(feature = "hooks")]
            loop_mode,
        )
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_headless_goal_rounds_inner(
    agent: &provider::AnyAgent,
    #[cfg_attr(not(feature = "goal"), allow(unused_variables))] session: &mut Session,
    cli: &Cli,
    cfg: &config::Config,
    #[cfg_attr(not(feature = "goal"), allow(unused_variables))] sandbox: &crate::sandbox::Sandbox,
    #[cfg_attr(not(feature = "goal"), allow(unused_variables))] client: &provider::AnyClient,
    message: &str,
    history: std::sync::Arc<[rig::completion::Message]>,
    json_output: bool,
    // Normalized usage of the auto-compaction that ran before the first
    // round. The session has already been charged for it; its tokens count
    // toward the goal's first round (mini-agent-i6q98).
    #[cfg_attr(not(feature = "goal"), allow(unused_variables))]
    compaction_usage: crate::event::UsageDelta,
    // Whether these rounds are a `--loop`. A loop's iterations have always been
    // reported to `Stop` hooks as `loop_iteration`/`loop_active`, and folding
    // the loop onto the goal driver must not silently empty those fields for
    // everyone who reads them.
    native_ticket: &mut Option<crate::session::native_publication::NativePublicationTicket>,
    native_owner: &mut Option<provider::NativeRunOwner>,
    #[cfg(feature = "hooks")] startup_context: &mut Option<
        crate::extras::hooks::OwnedSessionStartContext,
    >,
    #[cfg(feature = "hooks")] loop_mode: bool,
) -> HeadlessRounds {
    let question_turn = crate::question::QuestionTurn::default();
    #[cfg(feature = "agent-skills")]
    let instruction_turn = agent.instruction_services().map(|services| {
        crate::extras::skills::session::InstructionTurn::new(services.clone(), None)
    });
    #[cfg(feature = "agent-skills")]
    if let Some(services) = agent.instruction_services() {
        services.report_rejections_once().await;
    }
    session.pending_question = None;
    let output = if cli.is_loop_mode() && !cli.print {
        crate::print::HeadlessOutputPolicy::legacy(cli.pure_stdout, !json_output)
    } else {
        crate::print::HeadlessOutputPolicy::from_cli(cli)
    };
    // Rounds after the first run the gate's instruction rather than the
    // message the operator typed, and each is persisted as it completes. The
    // caller has to know both, or it writes the final turn a second time and
    // files it under a prompt that was never sent.
    #[cfg_attr(not(feature = "goal"), allow(unused_mut))]
    let mut round_prompt = message.to_string();
    // Earlier segments of a relieved round, already charged to the session.
    let mut relief_usage = crate::event::UsageDelta::default();
    // This round's earlier segments: their usage (also in `relief_usage`) and
    // tool traffic, which the final segment's own turn does not carry.
    let mut relief_interactions: Vec<rig::completion::Message> = Vec::new();

    // A goal's time bound measures how long the agent worked. Headless runs
    // never wait on a permission prompt, so the round's wall clock is its
    // active time; without this the bound is configurable and inert.
    #[cfg(feature = "goal")]
    let mut round_started = std::time::Instant::now();
    #[cfg(feature = "hooks")]
    let first_loop_info = loop_round_info(session, loop_mode);
    #[cfg_attr(not(feature = "goal"), allow(unused_mut))]
    let (mut turn, mut persisted) = if agent.history_protocol()
        == crate::session::native_replay::HistoryProtocol::AnthropicMessages
        || session.native_history_snapshot().is_some()
    {
        heap_future(|| {
            run_bound_headless_round(
                agent,
                session,
                cli,
                cfg,
                client,
                message,
                history,
                output,
                question_turn.clone(),
                native_ticket,
                native_owner,
                &mut relief_usage,
                &mut relief_interactions,
                #[cfg(feature = "hooks")]
                startup_context,
                #[cfg(feature = "agent-skills")]
                instruction_turn.clone(),
                #[cfg(feature = "hooks")]
                first_loop_info,
            )
        })
        .await
    } else {
        let relieved = heap_future(|| {
            run_relieved_headless_turn(
                agent,
                session,
                cli,
                cfg,
                client,
                message,
                history,
                output,
                question_turn.clone(),
                #[cfg(feature = "agent-skills")]
                instruction_turn.clone(),
                #[cfg(feature = "hooks")]
                loop_mode,
            )
        })
        .await;
        round_prompt = relieved.prompt;
        relief_usage = relieved.relief_usage;
        relief_interactions = relieved.relief_interactions;
        (relieved.turn, relieved.persisted)
    };
    #[cfg(feature = "goal")]
    let mut round_elapsed = round_started.elapsed();

    #[cfg(feature = "goal")]
    {
        use crate::extras::goal::driver::{self, RoundOutcome};

        let verify_configured = cfg
            .verify_command
            .as_deref()
            .is_some_and(|command| !command.trim().is_empty());
        let mut pending_compaction_tokens = compaction_usage
            .input_tokens
            .saturating_add(compaction_usage.output_tokens);
        // Usage of this round's earlier context-relief segments and their
        // compactions; the final segment's own usage is `turn.usage`.
        let mut round_relief_usage = relief_usage;

        loop {
            let Some(goal) = session.goal_store.snapshot() else {
                break;
            };
            if goal.status.is_terminal() {
                break;
            }
            // A force-stopped turn (second interrupt or grace deadline) ends
            // the run: no verification, no relaunch; the caller persists it.
            if crate::print::headless_force_stopped() {
                break;
            }

            if native_owner.is_some() && turn.failure.is_some() {
                break;
            }
            let open_todos = session
                .todos
                .snapshot()
                .iter()
                .filter(|item| !matches!(item.status.as_str(), "completed" | "cancelled"))
                .count();
            // Earlier relief segments ran tools and spent tokens in this same
            // round: the made-progress / blocked-streak logic and the goal's
            // `max_tokens` bound must see all of it (mini-agent-yt0mb).
            let round_interactions: std::borrow::Cow<'_, [rig::completion::Message]> =
                if relief_interactions.is_empty() {
                    std::borrow::Cow::Borrowed(&turn.interactions[..])
                } else {
                    std::borrow::Cow::Owned(
                        relief_interactions
                            .iter()
                            .chain(turn.interactions.iter())
                            .cloned()
                            .collect(),
                    )
                };
            let mut summary = driver::summary_from_headless_turn(
                &goal,
                &round_interactions,
                &driver::RoundCost {
                    usage: crate::extras::goal::driver::with_child_usage(&session.id, turn.usage),
                    active: round_elapsed,
                },
                turn.failure.as_ref(),
                open_todos,
                verify_configured,
            );
            // The compaction before the first round was spent on this goal's
            // work, so its tokens join that round's count, exactly once.
            summary.tokens_used = summary
                .tokens_used
                .saturating_add(std::mem::take(&mut pending_compaction_tokens))
                .saturating_add(
                    round_relief_usage
                        .input_tokens
                        .saturating_add(round_relief_usage.output_tokens),
                );

            if let Some(question) = turn
                .failure
                .as_ref()
                .and_then(|error| error.downcast_ref::<crate::question::QuestionRequired>())
            {
                session.pending_question = Some(question.clone());
                let outcome = driver::park_for_question(&session.goal_store, summary);
                if let driver::RoundOutcome::Stopped { line, .. } = outcome {
                    let _ = crate::print::headless_stderr_async(format!("{line}\n")).await;
                }
                // The ordinary persistence path below commits this partial
                // round once. No verification/judge or automatic relaunch.
                break;
            }

            let sandbox_for_checks = sandbox.clone();
            let cfg_for_checks = cfg.clone();
            let goal_for_checks = goal.clone();
            let judge = crate::extras::goal::judge::resolve(
                &goal.judge,
                cfg,
                &session.provider,
                &session.model,
            );
            session.goal_store.record_judge(judge.as_ref());
            // The round that just ran is persisted after the gate settles, so
            // the session does not contain it yet and the judge would be shown
            // every round except the one it was asked about. The turn's own
            // record fills that gap, here and under --no-session alike.
            let transcript =
                crate::extras::goal::judge::transcript_for_round(session, &turn.interactions);
            let client_for_judge = client.clone();
            // An interrupt during verification ends the goal rather than
            // feeding a cancelled command back to the agent as a failure it
            // should fix. The flag survives the closure so the loop can stop.
            let verification_interrupted =
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let interrupt_flag = verification_interrupted.clone();
            // The judge call's usage, priced at the judge model's own rates,
            // comes back out of the closure so the session is charged for it
            // before the round is persisted (mini-agent-kfsup).
            let judge_charge_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
            let judge_charge_out = judge_charge_slot.clone();
            // Defer notices until usage and the round transcript are durable.
            // A blocked diagnostic must not hold up their settlement.
            let notices = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let check_notices = notices.clone();
            let spend =
                crate::spend::run::Run::for_session(session, cfg, crate::spend::RequestKind::Judge);
            let session_prices = (session.input_token_cost, session.output_token_cost);
            let session_cache_prices = session.cache_prices();
            let outcome =
                driver::settle_round(&session.goal_store, summary, move |request| async move {
                    // An operator who interrupts must not wait for a check;
                    // one interrupt covers every tier.
                    let tiers = driver::run_tiers(
                        driver::TierContext {
                            goal: &goal_for_checks,
                            request: &request,
                            sandbox: &sandbox_for_checks,
                            cfg: &cfg_for_checks,
                            judge,
                            transcript: &transcript,
                            spend: Some(spend),
                            prices: Some((session_prices, session_cache_prices)),
                        },
                        |_| Ok(client_for_judge.clone()),
                        crate::print::headless_interrupt(),
                    )
                    .await;
                    *judge_charge_out
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = tiers.judge_charge;
                    if tiers.verification.interrupted {
                        interrupt_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                        // Say what was stopped. The cancelled check is not fed
                        // back to the agent as a failure (nothing was proved
                        // either way), so the reason is reported here instead.
                        if let Some(tail) = tiers.interrupted_check_tail {
                            check_notices
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .push(format!("{tail}\n"));
                        }
                    }
                    tiers.verification
                })
                .await;

            let judge_charge = judge_charge_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(charge) = judge_charge {
                let first_unpriced = session.unpriced_judge_tokens == 0;
                if !session.charge_judge_call(&charge) && first_unpriced {
                    notices.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!(
                        "goal: no known price for judge model {}; its tokens are counted without cost\n",
                        charge.model
                    ));
                }
            }
            // The round that just ran is history for whatever comes next, and its
            // work has to survive an interrupt, so it is persisted before the
            // gate's decision is acted on rather than only on a relaunch.
            if let Err(error) = record_headless_goal_round(
                session,
                &round_prompt,
                crate::agent::runner::HeadlessTurn {
                    response: turn.response.clone(),
                    usage: turn.usage,
                    interactions: turn.interactions.clone(),
                    failure: None,
                },
                cfg,
                cli.no_session,
                &mut persisted,
            ) {
                notices
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(format!(
                        "warning: failed to save session between goal rounds: {error}\n"
                    ));
            }
            let notices = std::mem::take(
                &mut *notices
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            let mut notice_failed = false;
            for notice in notices {
                if let Err(error) = crate::print::headless_stderr_async(notice).await {
                    turn.failure = Some(error);
                    notice_failed = true;
                    break;
                }
            }
            if notice_failed {
                break;
            }
            if let Some(goal) = session.goal_store.snapshot()
                && let Err(error) = output.emit_event(serde_json::json!({"type":"goal", "goal":crate::print::HeadlessGoal::from_goal(&goal)})).await
            {
                turn.failure = Some(error);
                break;
            }
            // An interrupt that landed while the tiers were running is
            // reported in its own words: the round settled as interrupted, so
            // the gate's line would say only that, and an operator needs to
            // know the check they stopped is why.
            if verification_interrupted.load(std::sync::atomic::Ordering::Relaxed) {
                if let Err(error) = crate::print::headless_stderr_async(
                    "goal: interrupted during verification\n".to_owned(),
                )
                .await
                {
                    turn.failure = Some(error);
                }
                break;
            }

            let RoundOutcome::Relaunch { relaunch, line } = outcome else {
                if let RoundOutcome::Stopped { line, .. } = outcome
                    && let Err(error) = crate::print::headless_stderr_async(format!(
                        "{}\n",
                        driver::headless_line(&line)
                    ))
                    .await
                {
                    turn.failure = Some(error);
                }
                break;
            };
            if let Err(error) = crate::print::headless_stderr_async(format!("{line}\n")).await {
                turn.failure = Some(error);
                break;
            }

            let next_history: std::sync::Arc<[rig::completion::Message]> = match relaunch.history {
                driver::HistoryMode::Retained => {
                    crate::agent::runner::convert_history_shared_with_tool_result_retention(
                        session,
                        cfg.resolve_keep_recent_tool_results(),
                    )
                }
                driver::HistoryMode::Empty => {
                    // The earlier tool results are gone from this round's
                    // context, so reads of the same files must be allowed
                    // again (mini-agent-hs2tc).
                    session.read_tracker.clear();
                    std::sync::Arc::from(Vec::new())
                }
            };

            // The wrap-up round is asked to summarize and stop, so it runs on
            // an agent capped to that budget. Announcing a bound and then
            // handing the round the full per-run budget is not a bound.
            let capped;
            let round_agent = match relaunch.max_agent_turns {
                Some(max_turns) => {
                    capped = agent.with_max_agent_turns(max_turns);
                    &capped
                }
                None => agent,
            };
            round_prompt = relaunch.prompt.clone();
            persisted = false;
            round_started = std::time::Instant::now();
            if native_owner.is_some() {
                turn.failure = Some(anyhow::anyhow!(
                    "native goal continuation requires its retired round owner"
                ));
                break;
            }
            // Automatic rounds retain the same clarification identity; only
            // this round's owned financial/request profile is fresh.
            let next = heap_future(|| {
                run_relieved_headless_turn(
                    round_agent,
                    session,
                    cli,
                    cfg,
                    client,
                    &relaunch.prompt,
                    next_history,
                    output,
                    question_turn.clone(),
                    #[cfg(feature = "agent-skills")]
                    instruction_turn.clone(),
                    #[cfg(feature = "hooks")]
                    loop_mode,
                )
            })
            .await;
            round_elapsed = round_started.elapsed();
            // Only the final round's transcript is returned; earlier rounds are
            // already persisted above.
            round_prompt = next.prompt;
            persisted = next.persisted;
            relief_usage = relief_usage.saturating_add(next.relief_usage);
            round_relief_usage = next.relief_usage;
            relief_interactions = next.relief_interactions;
            turn = next.turn;
        }
    }

    HeadlessRounds {
        turn,
        prompt: round_prompt,
        persisted,
        relief_usage,
        relief_interactions,
    }
}

/// A non-native headless turn after any context relief it needed.
pub(crate) struct RelievedHeadlessTurn {
    /// The last segment. When `persisted`, its records and usage are already
    /// in the session; they remain here for reporting only.
    pub turn: crate::agent::runner::HeadlessTurn,
    /// The prompt the last segment ran with (the continuation prompt after a
    /// relief that recorded progress).
    pub prompt: String,
    pub persisted: bool,
    /// Tool traffic of earlier segments, already persisted; kept so a goal
    /// round counts all of its tool calls (mini-agent-yt0mb) and the
    /// headless JSON reports them (mini-agent-bz8k0).
    pub relief_interactions: Vec<rig::completion::Message>,
    /// Usage of earlier segments and relief compactions, already charged to
    /// the session; reported with the turn but never charged again.
    pub relief_usage: crate::event::UsageDelta,
}

/// Why a headless segment stopped for context relief.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeadlessReliefCause {
    /// The provider rejected a request for exceeding its context window.
    ContextLength,
    /// Real prompt pressure crossed `mid_turn_compact_threshold` and the
    /// runner stopped at a complete tool-batch boundary (mini-agent-sgzh0).
    MidTurn,
}

fn headless_relief_cause(
    turn: &crate::agent::runner::HeadlessTurn,
    reactive_used: bool,
) -> Option<HeadlessReliefCause> {
    let failure = turn.failure.as_ref()?;
    if failure
        .downcast_ref::<crate::agent::runner::MidTurnCompactionBoundary>()
        .is_some()
    {
        return Some(HeadlessReliefCause::MidTurn);
    }
    if !reactive_used && crate::retry::is_context_length_error_message(&format!("{failure:#}")) {
        return Some(HeadlessReliefCause::ContextLength);
    }
    None
}

/// Run one ordinary (non-native) headless turn with context relief: when real
/// prompt pressure crosses `mid_turn_compact_threshold` at a tool-batch
/// boundary (mini-agent-sgzh0), or the provider rejects a request for
/// exceeding its context window (mini-agent-3mswy, once per turn), record the
/// progress made so far, compact and continue. `--no-session` compacts the
/// in-memory session the same way; nothing is written to disk.
#[allow(clippy::too_many_arguments)]
async fn run_relieved_headless_turn(
    agent: &provider::AnyAgent,
    session: &mut Session,
    cli: &Cli,
    cfg: &config::Config,
    client: &provider::AnyClient,
    message: &str,
    history: std::sync::Arc<[rig::completion::Message]>,
    output: crate::print::HeadlessOutputPolicy,
    question_turn: crate::question::QuestionTurn,
    #[cfg(feature = "agent-skills")] instruction_turn: Option<
        std::sync::Arc<crate::extras::skills::session::InstructionTurn>,
    >,
    #[cfg(feature = "hooks")] loop_mode: bool,
) -> RelievedHeadlessTurn {
    relieve_headless_turn(
        session,
        cfg,
        cli.no_session,
        message,
        history,
        async |session: &mut Session, prompt: &str, history, mid_turn| {
            let agent = agent.clone();
            #[cfg(feature = "agent-skills")]
            let agent = agent.with_instruction_turn(instruction_turn.clone());
            let agent = agent
                .with_main_session(cfg, session)
                .with_spend_for_session(session, cfg, crate::spend::RequestKind::Turn)
                .with_file_checkpoints(session.file_checkpoints.recorder(
                    &session.id,
                    session.messages.len(),
                    cli.no_session,
                ))
                .with_question_turn(Some(question_turn.clone()));
            #[cfg(feature = "hooks")]
            let loop_info = loop_round_info(session, loop_mode);
            heap_future(|| {
                crate::agent::runner::with_headless_mid_turn(
                    mid_turn,
                    agent.run_print_with_output(
                        prompt,
                        output,
                        &cfg.retry,
                        history,
                        #[cfg(feature = "hooks")]
                        loop_info,
                    ),
                )
            })
            .await
        },
        async |session: &mut Session, pending_tokens| {
            let keep = cfg.resolve_keep_recent_tool_results();
            let before = session.cold_context_tokens_after_tool_result_pruning(keep);
            #[cfg(feature = "memory")]
            let memory = headless_relief_memory();
            let (usage, happened) = heap_future(|| {
                compact_headless_session(
                    session,
                    client,
                    cfg,
                    #[cfg(feature = "memory")]
                    memory.as_deref(),
                    pending_tokens,
                    cli.compact_instructions.as_deref(),
                    true,
                    Some(agent),
                )
            })
            .await?;
            // A compaction that frees no space cannot relieve anything: report
            // it as "nothing to compact" so the caller stops relieving.
            let freed = session.cold_context_tokens_after_tool_result_pruning(keep) < before;
            Ok((usage, happened && freed))
        },
    )
    .await
}

/// The context-relief control loop behind [`run_relieved_headless_turn`],
/// generic over the segment runner and the compactor so it is testable
/// without a provider.
async fn relieve_headless_turn(
    session: &mut Session,
    cfg: &config::Config,
    no_session: bool,
    message: &str,
    history: std::sync::Arc<[rig::completion::Message]>,
    mut run_segment: impl AsyncFnMut(
        &mut Session,
        &str,
        std::sync::Arc<[rig::completion::Message]>,
        Option<crate::agent::runner::HeadlessMidTurnPolicy>,
    ) -> crate::agent::runner::HeadlessTurn,
    mut compact: impl AsyncFnMut(&mut Session, u64) -> anyhow::Result<(crate::event::UsageDelta, bool)>,
) -> RelievedHeadlessTurn {
    let mut prompt = message.to_owned();
    let mut history = history;
    let mut relief_usage = crate::event::UsageDelta::default();
    let mut relief_interactions: Vec<rig::completion::Message> = Vec::new();
    // There is no fixed number of reliefs per turn (mini-agent-sfbv9): a long
    // autonomous run may legitimately fill the window many times. Relief
    // continues while each compaction frees space and tools run between
    // reliefs, and stops, saying why, when nothing is left to compact or two
    // consecutive reliefs occur with no tool progress in between.
    let mut reliefs = 0usize;
    let mut reactive_used = false;
    let mut mid_turn_available = true;
    // Turns and tokens spent by earlier segments of this prompt count against
    // the later ones (mini-agent-djjua).
    let budget_carry = std::sync::Arc::new(crate::agent::runner::HeadlessBudgetCarry::default());
    loop {
        let mid_turn =
            (mid_turn_available && cfg.resolve_compact_enabled() && session.context_window > 0)
                .then(|| {
                    cfg.resolve_mid_turn_trigger_threshold(
                        session.mid_turn_size_pressure(cfg.resolve_compact_size_fraction()),
                    )
                })
                .flatten()
                .map(|threshold| crate::agent::runner::HeadlessMidTurnPolicy {
                    window: session.context_window,
                    threshold,
                    anthropic_native: cfg.is_anthropic_native(&session.provider),
                    baseline_estimate: session
                        .effective_context_tokens()
                        .saturating_add(Session::estimate_tokens(&prompt)),
                });
        let turn = crate::agent::runner::with_headless_budget_carry(
            budget_carry.clone(),
            run_segment(session, &prompt, history.clone(), mid_turn),
        )
        .await;
        let cause = if cfg.resolve_compact_enabled() {
            headless_relief_cause(&turn, reactive_used)
        } else {
            None
        };
        let Some(cause) = cause else {
            return RelievedHeadlessTurn {
                turn,
                prompt,
                persisted: false,
                relief_interactions,
                relief_usage,
            };
        };
        if reliefs > 0 && turn.interactions.is_empty() {
            // A second relief with no tool progress since the previous one
            // would only repeat it. Name the cause instead of looping.
            let mut turn = turn;
            let reason = format!(
                "context relief stopped after {reliefs} compaction(s): the segment since the last one made no tool progress"
            );
            turn.failure = Some(match turn.failure.take() {
                Some(failure) => failure.context(reason),
                None => anyhow::anyhow!(reason),
            });
            return RelievedHeadlessTurn {
                turn,
                prompt,
                persisted: false,
                relief_interactions,
                relief_usage,
            };
        }
        reliefs += 1;
        if cause == HeadlessReliefCause::ContextLength {
            reactive_used = true;
        }
        let crate::agent::runner::HeadlessTurn {
            response,
            usage,
            interactions,
            failure,
        } = turn;
        // A boundary is not a failure: the turn continues after relief.
        let failure = failure.filter(|_| cause == HeadlessReliefCause::ContextLength);
        let made_progress = cause == HeadlessReliefCause::MidTurn
            || !interactions.is_empty()
            || !response.trim().is_empty();
        // Record what already ran (and its usage) so the summarizer sees it and
        // a resumed session never repeats completed effects.
        let usage = cfg.normalize_usage(&session.provider, usage.into());
        session.charge_usage_delta(usage, cfg.is_anthropic_native(&session.provider));
        relief_usage = relief_usage.saturating_add(usage);
        if made_progress {
            crate::print::persist_headless_turn(session, &prompt, &response, &interactions);
        }
        let pending_tokens = if made_progress {
            Session::estimate_tokens(crate::agent::runner::HEADLESS_CONTEXT_RELIEF_PROMPT)
        } else {
            Session::estimate_tokens(&prompt)
        };
        let surfaced = |failure: Option<anyhow::Error>,
                        prompt: String,
                        relief_usage,
                        relief_interactions| RelievedHeadlessTurn {
            turn: crate::agent::runner::HeadlessTurn {
                response: response.clone(),
                usage: Default::default(),
                interactions: interactions.clone(),
                failure,
            },
            prompt,
            persisted: made_progress,
            relief_interactions,
            relief_usage,
        };
        if crate::print::headless_force_stopped() {
            let failure =
                failure.or_else(|| Some(crate::agent::runner::HeadlessInterrupted.into()));
            return surfaced(
                failure,
                prompt,
                relief_usage,
                std::mem::take(&mut relief_interactions),
            );
        }
        let notice = match cause {
            HeadlessReliefCause::ContextLength => {
                "context limit reached; compacting the headless session and retrying once...\n"
            }
            HeadlessReliefCause::MidTurn => {
                "mid-turn context relief: compacting the headless session and continuing...\n"
            }
        };
        if let Err(error) = crate::print::headless_stderr_async(notice.to_string()).await {
            return surfaced(
                Some(error),
                prompt,
                relief_usage,
                std::mem::take(&mut relief_interactions),
            );
        }
        match compact(session, pending_tokens).await {
            Ok((usage, true)) => relief_usage = relief_usage.saturating_add(usage),
            Ok((usage, false)) => {
                relief_usage = relief_usage.saturating_add(usage);
                if cause == HeadlessReliefCause::ContextLength {
                    // Nothing older than the kept recent history: retrying
                    // would send the same request again.
                    return surfaced(
                        failure,
                        prompt,
                        relief_usage,
                        std::mem::take(&mut relief_interactions),
                    );
                }
                // Nothing to compact yet: continue without the mid-turn
                // trigger rather than stopping at every batch.
                mid_turn_available = false;
            }
            Err(error) => {
                if let Some(observed) = error.downcast_ref::<HeadlessCompactionUsage>() {
                    relief_usage = relief_usage.saturating_add(observed.0);
                }
                let error = match failure {
                    Some(failure) => failure.context(format!("context relief failed: {error:#}")),
                    None => error,
                };
                return surfaced(
                    Some(error),
                    prompt,
                    relief_usage,
                    std::mem::take(&mut relief_interactions),
                );
            }
        }
        if !no_session
            && let Err(error) = session::storage::save_session_recovering(session, |notice| {
                eprintln!("warning: {notice}")
            })
        {
            return surfaced(
                Some(error),
                prompt,
                relief_usage,
                std::mem::take(&mut relief_interactions),
            );
        }
        relief_interactions.extend(interactions);
        if made_progress {
            prompt = crate::agent::runner::HEADLESS_CONTEXT_RELIEF_PROMPT.to_owned();
        }
        history = crate::agent::runner::convert_history_shared_with_tool_result_retention(
            session,
            cfg.resolve_keep_recent_tool_results(),
        );
    }
}

/// The `--loop` fields a `Stop` hook expects, derived from the goal.
///
/// A loop iteration is a goal round, so the round about to run is the
/// iteration about to run, and the loop is active while the goal is.
#[cfg(feature = "hooks")]
pub(crate) fn loop_round_info(
    session: &Session,
    loop_mode: bool,
) -> Option<crate::extras::hooks::LoopInfo> {
    if !loop_mode {
        return None;
    }
    // `loop` implies `goal`, so a build without goals has no loop to report.
    #[cfg(feature = "goal")]
    {
        let goal = session.goal_store.snapshot()?;
        Some(crate::extras::hooks::LoopInfo {
            iteration: goal.progress.current_round(),
            active: goal.status.is_running(),
        })
    }
    #[cfg(not(feature = "goal"))]
    {
        let _ = session;
        None
    }
}

/// Edited files and pricing for the headless JSON, computed over the tool
/// traffic of the earlier relief segments and the final one
/// (mini-agent-bz8k0).
async fn headless_json_context(
    workspace: &std::path::Path,
    baseline: Option<&crate::print::WorkspaceChangeBaseline>,
    relief: &[rig::completion::Message],
    last: &[rig::completion::Message],
    session: &Session,
    cfg: &crate::config::Config,
) -> (
    Vec<String>,
    crate::print::HeadlessPricing,
    Vec<rig::completion::Message>,
) {
    let reported = reported_headless_interactions(relief, last);
    let files_changed = crate::print::files_changed_since(workspace, baseline, &reported).await;
    (
        files_changed,
        crate::print::HeadlessPricing::from_session(session, cfg),
        reported,
    )
}

impl From<RelievedHeadlessTurn> for HeadlessRounds {
    fn from(relieved: RelievedHeadlessTurn) -> Self {
        Self {
            turn: relieved.turn,
            prompt: relieved.prompt,
            persisted: relieved.persisted,
            relief_usage: relieved.relief_usage,
            relief_interactions: relieved.relief_interactions,
        }
    }
}

/// Tool traffic the headless JSON reports: the earlier context-relief
/// segments followed by the final one (mini-agent-bz8k0).
fn reported_headless_interactions(
    relief: &[rig::completion::Message],
    last: &[rig::completion::Message],
) -> Vec<rig::completion::Message> {
    relief.iter().chain(last).cloned().collect()
}

/// What a headless run leaves for its caller to finish.
///
/// A goal run persists each round as it completes, so the caller must not
/// write the last one again, and must not attribute it to the message the
/// operator typed: every round after the first ran the gate's instruction.
pub(crate) struct HeadlessRounds {
    pub turn: crate::agent::runner::HeadlessTurn,
    pub prompt: String,
    /// The final segment's messages and usage are already recorded in the
    /// live Session. A disk save may still need to be retried.
    pub persisted: bool,
    /// Usage of context-relief segments and compactions inside these rounds,
    /// already charged to the session; reported, never charged again.
    pub relief_usage: crate::event::UsageDelta,
    /// Tool traffic of the earlier context-relief segments of the final
    /// round, already persisted; reported in the JSON, never persisted again.
    pub relief_interactions: Vec<rig::completion::Message>,
}

/// Comparable label for the tool set recorded in the session environment:
/// `none`, `all`, or the sorted allowlist (so flag order never reads as a change).
/// The effective environment of this process, as recorded on a session.
pub(crate) fn current_environment_record(
    sandbox: &Sandbox,
    permission: Option<&PermCheck>,
    workspace: &std::path::Path,
    cli: &Cli,
    cfg: &Config,
) -> session::environment::EnvironmentRecord {
    let permission_mode = permission
        .map(|p| format!("{:?}", p.lock().unwrap_or_else(|e| e.into_inner()).mode()).to_lowercase())
        .unwrap_or_else(|| "unspecified".into());
    session::environment::EnvironmentRecord {
        sandbox: sandbox.environment_label(),
        permission_mode,
        workspace: workspace.display().to_string(),
        tools: tool_set_label(cli.resolve_no_tools(cfg), &cli.tools),
    }
}

/// Notices a session entered after startup (the `/sessions` picker, `/fork`,
/// `/import`) owes the model, as a `--resume` launch already gives it: the
/// environment-change notice and the "child ids are no longer resumable"
/// notice. Subagent conversations live in memory only, so a saved
/// `[child id: ...]` hint can never be resumed in this process. Idempotent:
/// each notice is added once per distinct state (mini-agent-ji9iy).
pub(crate) fn note_entered_session(
    session: &mut Session,
    sandbox: &Sandbox,
    permission: Option<&PermCheck>,
    workspace: &std::path::Path,
    cli: &Cli,
    cfg: &Config,
) {
    session.sync_environment(
        current_environment_record(sandbox, permission, workspace, cli, cfg),
        true,
    );
    session.note_stale_child_ids(true);
    note_gone_background_work(session, sandbox);
}

/// Tell a resumed model that background shell jobs and tasks of the previous
/// process are gone (mini-agent-nvnkx.270).
fn note_gone_background_work(session: &mut Session, sandbox: &Sandbox) {
    #[cfg(feature = "subagents")]
    let live_tasks: Vec<String> = session
        .background_tasks()
        .into_iter()
        .filter(|row| row.status.is_active())
        .map(|row| row.id)
        .collect();
    session.note_gone_background_work(true, |id| {
        sandbox.background_job_snapshot(id).is_ok() || {
            #[cfg(feature = "subagents")]
            {
                live_tasks.iter().any(|task| task == id)
            }
            #[cfg(not(feature = "subagents"))]
            false
        }
    });
}

fn tool_set_label(no_tools: bool, allowlist: &[String]) -> String {
    if no_tools {
        "none".to_string()
    } else if allowlist.is_empty() {
        "all".to_string()
    } else {
        let mut names: Vec<_> = allowlist.iter().map(|t| t.to_string()).collect();
        names.sort();
        names.join(",")
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "goal")]
    #[test]
    fn headless_goal_without_prompt_uses_objective() {
        use super::goal_objective_prompt;
        use clap::Parser;
        let parse = |args: &[&str]| {
            let mut cli =
                Cli::parse_from(std::iter::once("mini-agent").chain(args.iter().copied()));
            goal_objective_prompt(&mut cli);
            cli.message
        };
        assert_eq!(parse(&["-p", "--goal", " x "]), ["x"]);
        assert_eq!(parse(&["-p", "--goal", "x", "typed"]), ["typed"]);
        assert!(parse(&["-p"]).is_empty());
        assert!(parse(&["-p", "--goal", "  "]).is_empty());
        assert_eq!(
            parse(&["-p", "--goal-resume"]),
            ["Continue working toward the goal."]
        );
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn recommended_mcp_questions_survive_a_non_interactive_first_run() {
        use super::recommended_mcp_prompt_due;
        // A headless first run creates the config file but asks nothing; the
        // next interactive start must still ask (choices unset, no marker).
        assert!(!recommended_mcp_prompt_due(false, None, None, false));
        assert!(recommended_mcp_prompt_due(true, None, None, false));
        assert!(recommended_mcp_prompt_due(true, Some(true), None, false));
        assert!(!recommended_mcp_prompt_due(
            true,
            Some(false),
            Some(true),
            false
        ));
        assert!(!recommended_mcp_prompt_due(true, None, None, true));
    }

    #[test]
    fn startup_client_follows_the_prompt_mapped_provider() {
        use super::*;
        let cfg: Config = toml::from_str(
            "[quick_models.fast]\nprovider = \"acme\"\nmodel = \"m\"\n[prompt_to_model]\nplan = \"fast\"\n",
        )
        .unwrap();
        let prompts: std::collections::HashMap<String, String> =
            [("plan".to_owned(), String::new())].into();
        let plan = Cli {
            load_prompt: Some("plan".into()),
            ..Cli::default()
        };
        assert_eq!(
            startup_prompt_provider(&plan, &cfg, false, &prompts).as_deref(),
            Some("acme")
        );
        assert_eq!(startup_prompt_provider(&plan, &cfg, true, &prompts), None);
        assert_eq!(
            startup_prompt_provider(&Cli::default(), &cfg, false, &prompts),
            None
        );
        let missing = Cli {
            load_prompt: Some("nope".into()),
            ..Cli::default()
        };
        assert_eq!(
            startup_prompt_provider(&missing, &cfg, false, &prompts),
            None
        );
    }

    #[test]
    fn nvnkx352_only_the_loaded_prompts_route_applies() {
        use super::*;
        let mut cfg: Config = toml::from_str(
            "default_prompt = \"code\"\n[quick_models.a]\nprovider = \"acme\"\nmodel = \"model-a\"\n[quick_models.b]\nprovider = \"acme\"\nmodel = \"model-b\"\n[prompt_to_model]\ncode = \"b\"\n",
        )
        .unwrap();
        let cli = Cli {
            load_prompt: Some("review".into()),
            ..Cli::default()
        };
        assert_eq!(effective_startup_prompt(&cli, &cfg), "review");
        assert_eq!(effective_startup_prompt(&Cli::default(), &cfg), "code");
        let start = |name: &str, cfg: &Config| {
            let mut provider = CompactString::new("acme");
            let mut model = CompactString::new("model-a");
            let mut session = Session::new("acme", "model-a", 128_000, "");
            apply_startup_prompt_model(name, cfg, &mut provider, &mut model, &mut session);
            model.to_string()
        };
        // The unmapped loaded prompt keeps the configured model ...
        assert_eq!(
            start(&effective_startup_prompt(&cli, &cfg), &cfg),
            "model-a"
        );
        // ... and a mapped one switches to its route.
        cfg = toml::from_str(
            "default_prompt = \"code\"\n[quick_models.a]\nprovider = \"acme\"\nmodel = \"model-a\"\n[quick_models.b]\nprovider = \"acme\"\nmodel = \"model-b\"\n[prompt_to_model]\ncode = \"b\"\nreview = \"b\"\n",
        )
        .unwrap();
        assert_eq!(
            start(&effective_startup_prompt(&cli, &cfg), &cfg),
            "model-b"
        );
    }

    #[test]
    fn unknown_load_prompt_error_lists_prompts_once() {
        let known = ["plan".to_owned(), "build".to_owned()];
        assert!(super::unknown_prompt_check("plan", known.iter()).is_ok());
        let error = super::unknown_prompt_check("nope", known.iter())
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "unknown prompt 'nope'\navailable prompts:\n  build\n  plan"
        );
    }

    #[test]
    fn explicit_model_flags_pin_startup_model_against_prompt_to_model() {
        use super::*;
        assert!(!cli_pins_startup_model(&Cli::default()));
        for cli in [
            Cli {
                model: Some("m".into()),
                ..Cli::default()
            },
            Cli {
                provider: Some("openai".into()),
                ..Cli::default()
            },
            Cli {
                quick_model: Some("q".into()),
                ..Cli::default()
            },
        ] {
            assert!(cli_pins_startup_model(&cli));
        }
    }

    use super::ACTIVE_OPENROUTER_PRICING_REAPERS;
    use super::{
        OpenRouterPricingRefresh, ResumeProviderDecision, apply_openrouter_pricing_refresh_result,
        apply_resume_provider_decision, compact_headless_session_with, headless_compaction_plan,
        interactive_initial_message, js_runtime_banner_lines, needs_context_refresh,
        relieve_headless_turn, require_recent_session, require_recent_session_reporting,
        resolve_resume_provider_decision, run_startup_probes_concurrently,
        unavailable_sandbox_must_fail, validate_startup_permission_policy,
    };
    use crate::cli::Cli;

    /// The startup wiring feeds `tool_set_label` into the recorded environment
    /// that `Session::sync_environment` compares on resume: an unchanged tool
    /// set must not look like a change, and a changed one must produce the
    /// resume notice (mini-agent-jn5e7).
    // mini-agent-ji9iy: a session entered after startup (/sessions picker, /fork,
    // /import) gets the stale-child-id and environment-change notices exactly
    // once, as a `--resume` launch does.
    #[test]
    fn entering_a_saved_session_adds_each_resume_notice_exactly_once() {
        use crate::session::{MessageRole, Session};
        let mut session = Session::new("p", "m", 1000, "s");
        session.add_message(MessageRole::User, "delegate it");
        session.add_message(
            MessageRole::ToolResult,
            "done [child id: abc123; task {resume: \"abc123\"}]",
        );
        // Recorded under a different environment than the one entering it.
        session.sync_environment(
            crate::session::environment::EnvironmentRecord {
                sandbox: "other".into(),
                permission_mode: "other".into(),
                workspace: "/elsewhere".into(),
                tools: "none".into(),
            },
            false,
        );
        let before = session.messages.len();
        let sandbox = Sandbox::new(false, "bwrap");
        let cli = Cli::default();
        let cfg = Config::default();
        let workspace = std::path::Path::new("/w");
        for _ in 0..3 {
            super::note_entered_session(&mut session, &sandbox, None, workspace, &cli, &cfg);
        }
        let notices: Vec<&str> = session.messages[before..]
            .iter()
            .filter(|message| message.role == MessageRole::System)
            .map(|message| message.content.as_str())
            .collect();
        assert_eq!(
            notices
                .iter()
                .filter(|text| text.starts_with("Subagent child ids printed earlier"))
                .count(),
            1,
            "{notices:?}"
        );
        assert_eq!(
            notices
                .iter()
                .filter(|text| text.starts_with("The execution environment changed"))
                .count(),
            1,
            "{notices:?}"
        );
        assert_eq!(notices.len(), 2, "{notices:?}");
    }

    #[test]
    fn tool_set_label_is_order_insensitive_and_drives_the_resume_notice() {
        use crate::session::environment::EnvironmentRecord;
        use crate::session::{MessageRole, Session};

        assert_eq!(super::tool_set_label(true, &["read".into()]), "none");
        assert_eq!(super::tool_set_label(false, &[]), "all");
        assert_eq!(
            super::tool_set_label(false, &["write".into(), "read".into()]),
            super::tool_set_label(false, &["read".into(), "write".into()]),
        );

        let record = |tools: String| EnvironmentRecord {
            sandbox: "off".into(),
            permission_mode: "standard".into(),
            workspace: "/w".into(),
            tools,
        };
        let mut session = Session::new("p", "m", 1000, "s");
        session.sync_environment(record(super::tool_set_label(false, &[])), false);
        assert!(!session.sync_environment(record(super::tool_set_label(false, &[])), true));
        assert!(
            session.sync_environment(record(super::tool_set_label(false, &["read".into()])), true)
        );
        let notice = session.messages.last().unwrap();
        assert_eq!(notice.role, MessageRole::System);
        assert!(notice.content.to_string().contains("- tools: all -> read"));
    }

    /// A refused containment preflight must reach the startup banner with its
    /// reason intact, and a healthy (or not-compiled) runtime must add nothing.
    #[test]
    fn quick_model_price_presence_startup_selected_alias_charges_paid_catalogue() {
        let cfg: Config = toml::from_str("provider='anthropic'\nmodel='paid'\n[quick_models.paid]\nprovider='anthropic'\nmodel='claude-sonnet-5-5'").unwrap();
        let expected = Config::catalog_input_output_cost("anthropic", "claude-sonnet-5-5").unwrap();
        for cli in [
            Cli::default(),
            Cli {
                quick_model: Some("paid".into()),
                ..Default::default()
            },
        ] {
            let prices = super::resolve_startup_model_pricing(
                &cli,
                &cfg,
                "anthropic",
                "claude-sonnet-5-5",
                None,
            );
            assert_eq!(prices, Some(expected));
            let mut session = Session::new("anthropic", "claude-sonnet-5-5", 1_000_000, "");
            session.set_input_output_prices(prices);
            session.charge_usage_delta(
                crate::event::UsageDelta {
                    input_tokens: 1_000_000,
                    output_tokens: 1_000_000,
                    ..Default::default()
                },
                true,
            );
            assert_eq!(session.total_cost, expected.0 + expected.1);
        }
    }

    #[test]
    fn js_runtime_banner_names_the_verbatim_containment_reason() {
        use crate::provider::{
            JS_RUNTIME_PROBE_PENDING_REASON, JsRuntimeReport, RuntimeAvailability,
        };
        const REASON: &str =
            "MACOS_CONTAINMENT_UNSUPPORTED_VERSION: macOS 15 is not a validated major";

        assert!(
            js_runtime_banner_lines(&JsRuntimeReport::unreported()).is_empty(),
            "the pending startup probe must not be called unavailable"
        );

        for report in [
            JsRuntimeReport {
                javascript: RuntimeAvailability::Pending,
                learned_skills: RuntimeAvailability::Pending,
            },
            JsRuntimeReport {
                javascript: RuntimeAvailability::Available,
                learned_skills: RuntimeAvailability::Available,
            },
            JsRuntimeReport {
                javascript: RuntimeAvailability::NotCompiled,
                learned_skills: RuntimeAvailability::NotCompiled,
            },
        ] {
            assert!(
                js_runtime_banner_lines(&report).is_empty(),
                "the banner must stay silent for {report:?}"
            );
        }

        let both = js_runtime_banner_lines(&JsRuntimeReport {
            javascript: RuntimeAvailability::Unavailable {
                reason: REASON.to_string(),
            },
            learned_skills: RuntimeAvailability::Unavailable {
                reason: format!("requires the contained JavaScript worker: {REASON}"),
            },
        });
        assert_eq!(both.len(), 1, "{both:?}");
        assert!(
            both[0].contains("JavaScript runtime and learned skills unavailable"),
            "the banner must name both subsystems: {both:?}"
        );
        assert!(
            both[0].contains(REASON),
            "the banner must repeat the preflight reason verbatim: {both:?}"
        );

        assert_eq!(
            js_runtime_banner_lines(&JsRuntimeReport {
                javascript: RuntimeAvailability::Unavailable {
                    reason: REASON.to_string(),
                },
                learned_skills: RuntimeAvailability::NotCompiled,
            }),
            vec![format!("[!] JavaScript runtime unavailable: {REASON}")]
        );
        assert_eq!(
            js_runtime_banner_lines(&JsRuntimeReport {
                javascript: RuntimeAvailability::Available,
                learned_skills: RuntimeAvailability::Unavailable {
                    reason: "learned-skill services did not initialize".to_string(),
                },
            }),
            vec![
                "[!] learned skills unavailable: learned-skill services did not initialize"
                    .to_string()
            ]
        );

        assert_eq!(
            js_runtime_banner_lines(&JsRuntimeReport {
                javascript: RuntimeAvailability::Unavailable {
                    reason: JS_RUNTIME_PROBE_PENDING_REASON.to_string(),
                },
                learned_skills: RuntimeAvailability::Unavailable {
                    reason: REASON.to_string(),
                },
            }),
            vec![format!("[!] learned skills unavailable: {REASON}")],
            "a pending JS probe cannot mask a real skills failure"
        );
        assert_eq!(
            js_runtime_banner_lines(&JsRuntimeReport {
                javascript: RuntimeAvailability::Unavailable {
                    reason: REASON.to_string(),
                },
                learned_skills: RuntimeAvailability::Unavailable {
                    reason: JS_RUNTIME_PROBE_PENDING_REASON.to_string(),
                },
            }),
            vec![format!("[!] JavaScript runtime unavailable: {REASON}")],
            "a pending skills probe cannot be labeled as a refusal"
        );
    }

    #[test]
    fn continue_requires_a_readable_existing_session() {
        let workspace = std::path::Path::new("/workspace/project");
        let default_cfg = Config::default();
        assert!(
            !super::headless_title_wanted(&default_cfg),
            "default title is skipped in print mode"
        );
        let explicit = Config {
            session_title_model: Some("fast".into()),
            ..Default::default()
        };
        assert!(super::headless_title_wanted(&explicit));
        let skipped = require_recent_session_reporting(
            Ok((
                Vec::new(),
                crate::session::storage::DiscoverySkips {
                    total: 1,
                    first: vec![crate::session::storage::SkippedSession {
                        id: "abc".into(),
                        reason: "invalid persisted session JSON (line 1, column 9)".into(),
                    }],
                },
            )),
            workspace,
        )
        .unwrap_err()
        .to_string();
        assert!(
            skipped.contains("could not be read") && skipped.contains("abc"),
            "{skipped}"
        );
        assert!(!skipped.contains("no saved sessions"), "{skipped}");
        let missing = require_recent_session(Ok(Vec::new()), workspace).unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("no saved sessions for this workspace")
        );
        assert!(
            missing
                .to_string()
                .contains(&workspace.display().to_string())
        );
        assert!(missing.to_string().contains("use --session or /sessions"));

        let unreadable =
            require_recent_session(Err(anyhow::anyhow!("corrupt store")), workspace).unwrap_err();
        assert!(
            unreadable
                .to_string()
                .contains("failed to continue session")
        );
        assert!(unreadable.to_string().contains("corrupt store"));
    }

    #[test]
    fn headless_print_plans_compaction_for_an_over_budget_resumed_session() {
        let mut session = crate::session::Session::new("openai", "model", 100, "");
        session.overhead_tokens = 90;
        session.add_message(crate::session::MessageRole::User, &"a".repeat(40));
        session.add_message(crate::session::MessageRole::Assistant, &"b".repeat(40));
        let cfg = crate::config::Config {
            compact_enabled: Some(true),
            reserve_tokens: Some(20),
            keep_recent_tokens: Some(5),
            ..crate::config::Config::default()
        };

        let plan = headless_compaction_plan(
            &session,
            &cfg,
            0,
            #[cfg(feature = "memory")]
            None,
        )
        .expect("enabled over-budget headless history must compact before dispatch");

        assert_eq!(plan.cut_idx, 1);
        assert_eq!(
            plan.tokens_before,
            crate::session::Session::estimate_tokens(&"a".repeat(40))
        );
        assert_eq!(plan.input_token_budget, 80);
        assert_eq!(plan.response_token_budget, 20);
    }

    #[cfg(feature = "memory")]
    #[test]
    fn headless_compaction_plan_keeps_zero_headroom_for_maximum_reserve_and_memory() {
        let mut session = Session::new("openai", "model", 100, "");
        session.overhead_tokens = 90;
        session.add_message(crate::session::MessageRole::User, &"a".repeat(40));
        session.add_message(crate::session::MessageRole::Assistant, &"b".repeat(40));
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "compact_enabled": true,
            "reserve_tokens": u64::MAX,
            "keep_recent_tokens": 5
        }))
        .unwrap();
        let before = serde_json::to_vec(&session).unwrap();
        for memory in [None, Some(""), Some("captured memory 🙂界")] {
            let plan = headless_compaction_plan(&session, &cfg, 1, memory)
                .expect("exhausted headroom must keep the over-budget compaction gate active");
            assert_eq!(plan.cut_idx, 1);
            assert_eq!(plan.input_token_budget, 0);
            assert_eq!(plan.response_token_budget, u64::MAX);
        }
        let normal = Config {
            reserve_tokens: Some(20),
            ..cfg
        };
        let without = headless_compaction_plan(&session, &normal, 1, None).unwrap();
        let with = headless_compaction_plan(&session, &normal, 1, Some("abcd")).unwrap();
        assert_eq!(
            (without.input_token_budget, without.response_token_budget),
            (80, 20)
        );
        let pending_notice = crate::extras::memory::context_notice("abcd", &[]).unwrap();
        let pending_tokens = Session::estimate_tokens(&pending_notice);
        assert_eq!(with.input_token_budget, 80 - pending_tokens);
        assert_eq!(with.response_token_budget, 20 + pending_tokens);
        let mut legacy = session.clone();
        legacy.memory_placement = crate::session::MemoryPlacement::LegacySystem;
        let legacy_plan = headless_compaction_plan(&legacy, &normal, 1, Some("abcd")).unwrap();
        assert_eq!(
            legacy_plan.input_token_budget,
            80 - Session::estimate_tokens("abcd")
        );
        assert_eq!(
            legacy_plan.response_token_budget,
            20 + Session::estimate_tokens("abcd")
        );
        assert_eq!(
            serde_json::to_vec(&session).unwrap(),
            before,
            "planning cannot compact or charge the session"
        );
    }

    #[test]
    fn headless_compaction_plan_includes_pending_prompt_tokens() {
        // Session well within budget on its own, but pending prompt pushes it over.
        // Two messages are needed so select_compaction_cut can return a non-zero cut.
        let mut session = crate::session::Session::new("openai", "model", 100, "");
        session.overhead_tokens = 10;
        // Older message (to be cut) + recent message (to be kept).
        session.add_message(crate::session::MessageRole::User, &"a".repeat(40));
        session.add_message(crate::session::MessageRole::Assistant, &"b".repeat(10));
        let cfg = crate::config::Config {
            compact_enabled: Some(true),
            reserve_tokens: Some(20),
            // keep_recent_tokens must be <= the assistant message's estimated tokens
            // so that select_compaction_cut finds a non-zero cut index (the older
            // user message gets summarized, the recent assistant message is kept).
            keep_recent_tokens: Some(3),
            ..crate::config::Config::default()
        };
        // Without pending tokens: overhead(10)+msgs ~25 tokens, well under budget=80.
        assert!(
            headless_compaction_plan(
                &session,
                &cfg,
                0,
                #[cfg(feature = "memory")]
                None,
            )
            .is_none(),
            "session alone must not trigger compaction"
        );
        // With pending=60 the total ~25+60=85 > 80; plan must be produced.
        assert!(
            headless_compaction_plan(
                &session,
                &cfg,
                60,
                #[cfg(feature = "memory")]
                None,
            )
            .is_some(),
            "pending prompt must trigger compaction"
        );
    }

    // mini-agent-3mswy: a config that never mentions compaction compacts an
    // over-budget session; an explicit `false` is still honored.
    #[test]
    fn default_config_auto_compacts_over_budget_session_and_explicit_false_is_honored() {
        let mut session = crate::session::Session::new("openai", "model", 2_000, "");
        session.overhead_tokens = 200;
        for index in 0..12 {
            session.add_message(crate::session::MessageRole::User, &"u".repeat(400));
            session.add_message(
                crate::session::MessageRole::Assistant,
                &format!("{index}{}", "a".repeat(400)),
            );
        }
        let fresh = crate::config::Config {
            keep_recent_tokens: Some(100),
            ..crate::config::Config::default()
        };
        assert!(fresh.resolve_compact_enabled());
        assert!(
            headless_compaction_plan(
                &session,
                &fresh,
                0,
                #[cfg(feature = "memory")]
                None,
            )
            .is_some(),
            "an unconfigured over-budget session must compact automatically"
        );
        let disabled = crate::config::Config {
            compact_enabled: Some(false),
            ..fresh
        };
        assert!(
            headless_compaction_plan(
                &session,
                &disabled,
                0,
                #[cfg(feature = "memory")]
                None,
            )
            .is_none()
        );
    }

    fn relief_session() -> crate::session::Session {
        let mut session = crate::session::Session::new("openai", "model", 200_000, "");
        session.add_message(crate::session::MessageRole::User, "old question");
        session.add_message(crate::session::MessageRole::Assistant, "old answer");
        session
    }

    fn context_length_turn() -> crate::agent::runner::HeadlessTurn {
        crate::agent::runner::HeadlessTurn::failed_before_start(anyhow::anyhow!(
            crate::retry::with_context_length_hint(
                "400 Bad Request: This model's maximum context length is 8192 tokens"
            )
        ))
    }

    fn gemini_context_length_turn() -> crate::agent::runner::HeadlessTurn {
        crate::agent::runner::HeadlessTurn::failed_before_start(anyhow::anyhow!(
            crate::retry::with_context_length_hint(
                "400 Bad Request INVALID_ARGUMENT: The input token count (1200000) exceeds the maximum number of tokens allowed (1048576)."
            )
        ))
    }

    fn ok_turn(text: &str) -> crate::agent::runner::HeadlessTurn {
        crate::agent::runner::HeadlessTurn {
            response: text.to_owned(),
            usage: rig::completion::Usage {
                input_tokens: 7,
                output_tokens: 3,
                ..Default::default()
            },
            interactions: Vec::new(),
            failure: None,
        }
    }

    // mini-agent-3mswy: a provider context-length rejection triggers exactly
    // one compaction and one retry of the same prompt.
    #[tokio::test]
    async fn headless_context_length_rejection_compacts_once_and_retries_once() {
        let mut session = relief_session();
        let cfg = crate::config::Config::default();
        let mut prompts = Vec::new();
        let mut compactions = 0;
        let relieved = relieve_headless_turn(
            &mut session,
            &cfg,
            true,
            "do the thing",
            std::sync::Arc::from(Vec::new()),
            async |_session: &mut crate::session::Session, prompt: &str, _history, _mid_turn| {
                prompts.push(prompt.to_owned());
                if prompts.len() == 1 {
                    context_length_turn()
                } else {
                    ok_turn("done")
                }
            },
            async |_session: &mut crate::session::Session, _pending| {
                compactions += 1;
                Ok((crate::event::UsageDelta::default(), true))
            },
        )
        .await;
        assert!(
            relieved.turn.failure.is_none(),
            "{:?}",
            relieved.turn.failure
        );
        assert_eq!(relieved.turn.response, "done");
        assert_eq!(compactions, 1);
        assert_eq!(prompts, ["do the thing", "do the thing"]);
        assert_eq!(relieved.prompt, "do the thing");
        assert!(!relieved.persisted);
    }

    // mini-agent-n1dwl: a Gemini-worded 400 gets the same single compact+retry.
    #[tokio::test]
    async fn headless_gemini_context_length_rejection_compacts_once_and_retries_once() {
        let mut session = relief_session();
        let cfg = crate::config::Config::default();
        let mut runs = 0;
        let mut compactions = 0;
        let relieved = relieve_headless_turn(
            &mut session,
            &cfg,
            true,
            "do the thing",
            std::sync::Arc::from(Vec::new()),
            async |_session: &mut crate::session::Session, _prompt: &str, _history, _mid_turn| {
                runs += 1;
                if runs == 1 {
                    gemini_context_length_turn()
                } else {
                    ok_turn("done")
                }
            },
            async |_session: &mut crate::session::Session, _pending| {
                compactions += 1;
                Ok((crate::event::UsageDelta::default(), true))
            },
        )
        .await;
        assert!(
            relieved.turn.failure.is_none(),
            "{:?}",
            relieved.turn.failure
        );
        assert_eq!((runs, compactions), (2, 1));
    }

    #[tokio::test]
    async fn headless_second_context_length_rejection_is_surfaced_without_another_compaction() {
        let mut session = relief_session();
        let cfg = crate::config::Config::default();
        let mut runs = 0;
        let mut compactions = 0;
        let relieved = relieve_headless_turn(
            &mut session,
            &cfg,
            true,
            "do the thing",
            std::sync::Arc::from(Vec::new()),
            async |_session: &mut crate::session::Session, _prompt: &str, _history, _mid_turn| {
                runs += 1;
                context_length_turn()
            },
            async |_session: &mut crate::session::Session, _pending| {
                compactions += 1;
                Ok((crate::event::UsageDelta::default(), true))
            },
        )
        .await;
        assert_eq!((runs, compactions), (2, 1));
        let failure = relieved.turn.failure.expect("second rejection is surfaced");
        assert!(crate::retry::is_context_length_error_message(
            &failure.to_string()
        ));
    }

    #[tokio::test]
    async fn headless_context_length_rejection_is_not_relieved_when_compaction_is_disabled() {
        let mut session = relief_session();
        let cfg = crate::config::Config {
            compact_enabled: Some(false),
            ..crate::config::Config::default()
        };
        let mut runs = 0;
        let mut compactions = 0;
        let relieved = relieve_headless_turn(
            &mut session,
            &cfg,
            true,
            "do the thing",
            std::sync::Arc::from(Vec::new()),
            async |_session: &mut crate::session::Session, _prompt: &str, _history, _mid_turn| {
                runs += 1;
                context_length_turn()
            },
            async |_session: &mut crate::session::Session, _pending| {
                compactions += 1;
                Ok((crate::event::UsageDelta::default(), true))
            },
        )
        .await;
        assert_eq!((runs, compactions), (1, 0));
        assert!(relieved.turn.failure.is_some());
    }

    // A rejection after tool progress records that progress before compacting
    // and continues with the relief prompt instead of repeating the task.
    #[tokio::test]
    async fn headless_context_length_rejection_after_progress_persists_it_and_continues() {
        let mut session = relief_session();
        let cfg = crate::config::Config::default();
        let before = session.messages.len();
        let mut prompts = Vec::new();
        let relieved = relieve_headless_turn(
            &mut session,
            &cfg,
            true,
            "do the thing",
            std::sync::Arc::from(Vec::new()),
            async |_session: &mut crate::session::Session, prompt: &str, _history, _mid_turn| {
                prompts.push(prompt.to_owned());
                if prompts.len() == 1 {
                    let mut turn = context_length_turn();
                    turn.response = "partial progress".into();
                    turn
                } else {
                    ok_turn("done")
                }
            },
            async |session: &mut crate::session::Session, _pending| {
                assert!(
                    session
                        .messages
                        .iter()
                        .any(|message| message.content == "partial progress"),
                    "progress must be recorded before compaction"
                );
                Ok((crate::event::UsageDelta::default(), true))
            },
        )
        .await;
        assert!(relieved.turn.failure.is_none());
        assert_eq!(
            prompts[1],
            crate::agent::runner::HEADLESS_CONTEXT_RELIEF_PROMPT
        );
        assert_eq!(
            relieved.prompt,
            crate::agent::runner::HEADLESS_CONTEXT_RELIEF_PROMPT
        );
        assert!(session.messages.len() > before);
    }

    // mini-agent-sgzh0: the driver arms mid-turn compaction by default, and a
    // boundary compacts the (possibly in-memory) session and continues the
    // task with the relief prompt instead of surfacing an error.
    #[tokio::test]
    async fn headless_mid_turn_boundary_compacts_and_continues() {
        {
            let mut session = relief_session();
            let cfg = crate::config::Config::default();
            let mut calls = Vec::new();
            let mut compactions = 0;
            let relieved = relieve_headless_turn(
                &mut session,
                &cfg,
                // `--no-session`: the in-memory session is compacted in place.
                true,
                "do the thing",
                std::sync::Arc::from(Vec::new()),
                async |_session: &mut crate::session::Session, prompt: &str, _history, mid_turn| {
                    calls.push((prompt.to_owned(), mid_turn));
                    if calls.len() == 1 {
                        crate::agent::runner::HeadlessTurn {
                            response: String::new(),
                            usage: Default::default(),
                            interactions: vec![rig::completion::Message::user("tool work")],
                            failure: Some(anyhow::anyhow!(
                                crate::agent::runner::MidTurnCompactionBoundary { pressure: 0.95 }
                            )),
                        }
                    } else {
                        ok_turn("done")
                    }
                },
                async |_session: &mut crate::session::Session, _pending| {
                    compactions += 1;
                    Ok((crate::event::UsageDelta::default(), true))
                },
            )
            .await;
            assert!(
                relieved.turn.failure.is_none(),
                "{:?}",
                relieved.turn.failure
            );
            assert_eq!(compactions, 1);
            assert_eq!(calls.len(), 2);
            let armed = calls[0].1.expect("mid-turn compaction is armed by default");
            assert_eq!(armed.window, 200_000);
            assert_eq!(
                armed.threshold,
                crate::config::DEFAULT_MID_TURN_COMPACT_THRESHOLD
            );
            assert_eq!(
                calls[1].0,
                crate::agent::runner::HEADLESS_CONTEXT_RELIEF_PROMPT
            );
            assert_eq!(
                relieved.prompt,
                crate::agent::runner::HEADLESS_CONTEXT_RELIEF_PROMPT
            );
        }
    }

    fn boundary_turn(tools: bool) -> crate::agent::runner::HeadlessTurn {
        crate::agent::runner::HeadlessTurn {
            response: String::new(),
            usage: Default::default(),
            interactions: if tools {
                vec![rig::completion::Message::user("tool work")]
            } else {
                Vec::new()
            },
            failure: Some(anyhow::anyhow!(
                crate::agent::runner::MidTurnCompactionBoundary { pressure: 0.95 }
            )),
        }
    }

    // mini-agent-sfbv9: there is no fixed per-turn relief cap; ten window-fills
    // with tool progress between them all compact and the turn finishes.
    #[tokio::test]
    async fn headless_relief_is_not_capped_while_each_compaction_makes_progress() {
        let mut session = relief_session();
        let cfg = crate::config::Config::default();
        let mut segments = 0;
        let mut compactions = 0;
        let relieved = relieve_headless_turn(
            &mut session,
            &cfg,
            true,
            "do the thing",
            std::sync::Arc::from(Vec::new()),
            async |_session: &mut crate::session::Session, _prompt: &str, _history, _mid_turn| {
                segments += 1;
                if segments <= 10 {
                    boundary_turn(true)
                } else {
                    ok_turn("done")
                }
            },
            async |_session: &mut crate::session::Session, _pending| {
                compactions += 1;
                Ok((crate::event::UsageDelta::default(), true))
            },
        )
        .await;
        assert!(
            relieved.turn.failure.is_none(),
            "{:?}",
            relieved.turn.failure
        );
        assert_eq!((segments, compactions), (11, 10));
        // mini-agent-yt0mb: earlier segments' tool traffic is carried so a
        // goal round counts all of it.
        assert_eq!(
            relieved.relief_interactions.len(),
            10 * boundary_turn(true).interactions.len()
        );
        assert!(!relieved.relief_interactions.is_empty());
    }

    // mini-agent-bz8k0: the JSON counts turns and edited files over the
    // relief segments too, not only the final one.
    #[tokio::test]
    async fn headless_json_reports_relief_segment_tool_traffic() {
        use rig::completion::message::{AssistantContent, ToolCall, ToolFunction};
        let call = rig::completion::Message::Assistant {
            id: None,
            content: rig::OneOrMany::one(AssistantContent::ToolCall(ToolCall {
                id: "c1".into(),
                call_id: None,
                function: ToolFunction {
                    name: "write".into(),
                    arguments: serde_json::json!({"path": "before_relief.txt", "content": "x"}),
                },
                signature: None,
                additional_params: None,
            })),
        };
        let mut session = relief_session();
        let cfg = crate::config::Config::default();
        let mut segments = 0;
        let relieved = relieve_headless_turn(
            &mut session,
            &cfg,
            true,
            "do the thing",
            std::sync::Arc::from(Vec::new()),
            async |_session: &mut crate::session::Session, _prompt: &str, _history, _mid_turn| {
                segments += 1;
                if segments == 1 {
                    let mut turn = boundary_turn(true);
                    turn.interactions = vec![call.clone()];
                    turn
                } else {
                    ok_turn("done")
                }
            },
            async |_session: &mut crate::session::Session, _pending| {
                Ok((crate::event::UsageDelta::default(), true))
            },
        )
        .await;
        // The same conversion and JSON computation `finish_print_model`
        // runs, so reverting either leg fails here.
        let rounds: super::HeadlessRounds = relieved.into();
        let dir = crate::tests::OwnedTestDirectory::new("relief-json-traffic");
        let (files_changed, pricing, reported) = super::headless_json_context(
            dir.path(),
            None,
            &rounds.relief_interactions,
            &rounds.turn.interactions,
            &session,
            &cfg,
        )
        .await;
        let json: serde_json::Value = serde_json::from_str(
            &crate::print::render_headless_json(
                dir.path(),
                "done",
                &reported,
                Default::default(),
                files_changed,
                pricing,
                crate::print::HeadlessStopReason::Completed,
                #[cfg(feature = "goal")]
                None,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(json["num_turns"], 1, "{json}");
        assert_eq!(json["tool_calls"]["total"], 1, "{json}");
        assert_eq!(json["files_changed"][0], "before_relief.txt", "{json}");
    }

    // Two consecutive reliefs with no tool progress in between stop the turn
    // with a failure that names the cause.
    #[tokio::test]
    async fn headless_relief_stops_when_no_tool_progress_separates_two_reliefs() {
        let mut session = relief_session();
        let cfg = crate::config::Config::default();
        let mut segments = 0;
        let mut compactions = 0;
        let relieved = relieve_headless_turn(
            &mut session,
            &cfg,
            true,
            "do the thing",
            std::sync::Arc::from(Vec::new()),
            async |_session: &mut crate::session::Session, _prompt: &str, _history, _mid_turn| {
                segments += 1;
                // The first segment ran a tool; every later one stops at once.
                boundary_turn(segments == 1)
            },
            async |_session: &mut crate::session::Session, _pending| {
                compactions += 1;
                Ok((crate::event::UsageDelta::default(), true))
            },
        )
        .await;
        assert_eq!((segments, compactions), (2, 1));
        let failure = format!("{:#}", relieved.turn.failure.expect("named stop"));
        assert!(
            failure.contains("context relief stopped after 1 compaction(s)")
                && failure.contains("no tool progress"),
            "{failure}"
        );
    }

    // A compaction that frees nothing disables the mid-turn trigger instead of
    // compacting at every batch.
    #[tokio::test]
    async fn headless_relief_stops_relieving_when_compaction_frees_nothing() {
        let mut session = relief_session();
        let cfg = crate::config::Config::default();
        let mut armed = Vec::new();
        let mut compactions = 0;
        relieve_headless_turn(
            &mut session,
            &cfg,
            true,
            "do the thing",
            std::sync::Arc::from(Vec::new()),
            async |_session: &mut crate::session::Session, _prompt: &str, _history, mid_turn| {
                armed.push(mid_turn.is_some());
                if armed.len() == 1 {
                    boundary_turn(true)
                } else {
                    ok_turn("done")
                }
            },
            async |_session: &mut crate::session::Session, _pending| {
                compactions += 1;
                Ok((crate::event::UsageDelta::default(), false))
            },
        )
        .await;
        assert_eq!((armed, compactions), (vec![true, false], 1));
    }

    #[tokio::test]
    async fn headless_mid_turn_is_not_armed_when_disabled() {
        for cfg in [
            crate::config::Config {
                compact_enabled: Some(false),
                ..crate::config::Config::default()
            },
            crate::config::Config {
                mid_turn_compact_threshold: Some(0.0),
                ..crate::config::Config::default()
            },
        ] {
            let mut session = relief_session();
            let mut armed = Vec::new();
            relieve_headless_turn(
                &mut session,
                &cfg,
                true,
                "do the thing",
                std::sync::Arc::from(Vec::new()),
                async |_session: &mut crate::session::Session,
                       _prompt: &str,
                       _history,
                       mid_turn| {
                    armed.push(mid_turn.is_some());
                    ok_turn("done")
                },
                async |_session: &mut crate::session::Session, _pending| {
                    Ok((crate::event::UsageDelta::default(), true))
                },
            )
            .await;
            assert_eq!(armed, [false]);
        }
    }

    #[test]
    fn headless_print_does_not_plan_compaction_when_disabled() {
        let mut session = crate::session::Session::new("openai", "model", 100, "");
        session.overhead_tokens = 100;
        session.add_message(crate::session::MessageRole::User, &"a".repeat(80));
        assert!(
            headless_compaction_plan(
                &session,
                &crate::config::Config::default(),
                0,
                #[cfg(feature = "memory")]
                None,
            )
            .is_none()
        );
    }

    #[tokio::test]
    async fn headless_print_compacts_resumed_history_before_provider_dispatch() {
        let mut session = crate::session::Session::new("openai", "model", 100, "");
        session.overhead_tokens = 90;
        session.add_message(crate::session::MessageRole::User, &"a".repeat(40));
        session.add_message(crate::session::MessageRole::Assistant, &"b".repeat(40));
        let cfg = crate::config::Config {
            compact_enabled: Some(true),
            reserve_tokens: Some(20),
            keep_recent_tokens: Some(5),
            ..crate::config::Config::default()
        };

        let result = compact_headless_session_with(
            &mut session,
            &cfg,
            0,
            #[cfg(feature = "memory")]
            None,
            |model, messages, previous_summary, input_budget, response_budget| async move {
                assert_eq!(model, "model");
                assert_eq!(messages.len(), 1);
                assert!(previous_summary.is_none());
                assert_eq!(input_budget, 80);
                assert_eq!(response_budget, 20);
                Ok(crate::provider::CompactionOutput {
                    summary_byte_budget: 16 * 1024,
                    summary: "HEADLESS_SUMMARY".to_string(),
                    messages_included: 1,
                    usage: crate::event::UsageDelta::default(),
                })
            },
        )
        .await
        .unwrap()
        .unwrap();

        assert_eq!(result.summary, "HEADLESS_SUMMARY");
        assert_eq!(result.first_kept_index, 1);
        assert_eq!(session.compactions.len(), 1);
        assert_eq!(session.messages[0].content, "HEADLESS_SUMMARY");
        assert_eq!(session.messages.len(), 2);
    }

    fn fork_test_session() -> (crate::session::Session, crate::config::Config) {
        let mut session = crate::session::Session::new("anthropic", "model", 10_000, "");
        session.overhead_tokens = 8_900;
        session.add_message(crate::session::MessageRole::User, "first question");
        session.add_message(crate::session::MessageRole::Assistant, "first answer");
        session.add_message(crate::session::MessageRole::User, &"b".repeat(400));
        session.add_message(crate::session::MessageRole::Assistant, &"c".repeat(400));
        let cfg = crate::config::Config {
            compact_enabled: Some(true),
            reserve_tokens: Some(1_000),
            keep_recent_tokens: Some(5),
            ..crate::config::Config::default()
        };
        (session, cfg)
    }

    // mini-agent-stgyu: a compaction that left the session over the byte
    // threshold must not re-arm a paid summarizer for every later prompt.
    #[test]
    fn headless_byte_pressure_honours_the_futility_floor() {
        let (mut session, mut cfg) = fork_test_session();
        cfg.reserve_tokens = Some(0);
        cfg.compact_size_fraction = Some(0.00001);
        let plan = |session: &Session| {
            super::headless_compaction_plan_with(
                session,
                &cfg,
                0,
                #[cfg(feature = "memory")]
                None,
                false,
            )
        };
        session.bytes_after_last_compaction = None;
        let bytes = session.approx_persisted_bytes();
        assert!(session.size_pressure(Some(0.00001)), "{bytes}");
        assert!(plan(&session).is_some(), "first pressure compacts");
        session.bytes_after_last_compaction = Some(bytes);
        assert!(plan(&session).is_none());
    }

    // mini-agent-agmr4: a zero context window (auto-compaction off) still
    // lets forced relief compact, with the same 128k input fallback as the TUI.
    #[test]
    fn forced_headless_relief_plan_uses_the_128k_fallback_for_a_zero_window() {
        let (mut session, cfg) = fork_test_session();
        session.context_window = 0;
        let plan = super::headless_compaction_plan_with(
            &session,
            &cfg,
            0,
            #[cfg(feature = "memory")]
            None,
            true,
        )
        .expect("forced relief compacts older history");
        assert!(
            plan.input_token_budget >= 100_000,
            "{}",
            plan.input_token_budget
        );
    }

    // mini-agent-o2nut: headless compaction forks the conversation's own
    // request: same system prompt and tools, the prefix the conversation sent,
    // the summarize instruction as the final user turn, tools disabled.
    #[tokio::test]
    async fn headless_compaction_fork_request_shares_the_conversation_prefix() {
        use rig::agent::AgentBuilder;
        use rig::completion::Message;
        use rig::test_utils::{MockCompletionModel, MockStreamEvent};
        let (mut session, cfg) = fork_test_session();
        let plan = super::headless_compaction_plan_with(
            &session,
            &cfg,
            0,
            #[cfg(feature = "memory")]
            None,
            false,
        )
        .expect("the session is over budget");
        let keep = cfg.resolve_keep_recent_tool_results();
        // What the conversation itself sends for the compacted prefix.
        let mut conversation = session.clone();
        conversation.messages.truncate(plan.cut_idx);
        let conversation_history =
            crate::agent::runner::convert_history_with_tool_result_retention(&conversation, keep);
        let model = MockCompletionModel::from_stream_turns(vec![vec![
            MockStreamEvent::text("FORKED_SUMMARY"),
            MockStreamEvent::final_response(rig::completion::Usage {
                input_tokens: 40,
                cached_input_tokens: 30,
                output_tokens: 5,
                total_tokens: 45,
                ..Default::default()
            }),
        ]]);
        let agent = AgentBuilder::new(model.clone())
            .preamble("MAIN SYSTEM PROMPT")
            .max_tokens(8000)
            .build();
        let agent = &agent;
        let fork: super::HeadlessFork<'_> =
            Box::new(move |history, included, _input, _response| {
                Box::pin(async move {
                    let (summary, usage) = crate::provider::run_forked_summarizer(
                        agent,
                        history,
                        crate::provider::fork_instruction(None),
                        512,
                        &crate::retry::RetryConfig::default(),
                        Default::default(),
                    )
                    .await?;
                    Ok(crate::provider::CompactionOutput {
                        summary,
                        summary_byte_budget: 16 * 1024,
                        messages_included: included,
                        usage: usage.into(),
                    })
                })
            });
        let result = super::compact_headless_session_with_force(
            &mut session,
            &cfg,
            0,
            #[cfg(feature = "memory")]
            None,
            false,
            Some(fork),
            None,
            |_, _, _, _, _| async { panic!("the text summarizer must not run") },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result.summary, "FORKED_SUMMARY");
        assert_eq!(result.usage.cached_input_tokens, 30);
        assert_eq!(session.compactions.len(), 1);
        let requests = model.requests();
        assert_eq!(requests.len(), 1);
        let sent: Vec<Message> = requests[0].chat_history.clone().into_iter().collect();
        assert!(matches!(&sent[0], Message::System { content } if content == "MAIN SYSTEM PROMPT"));
        let last = sent.len() - 1;
        assert_eq!(
            &sent[1..last],
            &conversation_history[..],
            "the request prefix is the conversation's own"
        );
        assert!(
            serde_json::to_string(&sent[last])
                .unwrap()
                .contains("summarization request")
        );
        assert_eq!(
            requests[0].tool_choice,
            Some(rig::message::ToolChoice::None)
        );
    }

    #[tokio::test]
    async fn headless_compaction_fork_failure_falls_back_to_the_text_summarizer() {
        let (mut session, cfg) = fork_test_session();
        let fork: super::HeadlessFork<'_> =
            Box::new(|_, _, _, _| Box::pin(async { Err(anyhow::anyhow!("fork refused")) }));
        let result = super::compact_headless_session_with_force(
            &mut session,
            &cfg,
            0,
            #[cfg(feature = "memory")]
            None,
            false,
            Some(fork),
            None,
            |_, messages, _, _, _| async move {
                Ok(crate::provider::CompactionOutput {
                    summary_byte_budget: 16 * 1024,
                    summary: "TEXT_SUMMARY".to_string(),
                    messages_included: messages.len(),
                    usage: crate::event::UsageDelta::default(),
                })
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result.summary, "TEXT_SUMMARY");
    }

    /// Mid-turn relief reserves for the same memory block the pre-turn
    /// compaction used (mini-agent-sskdu.240).
    #[cfg(feature = "memory")]
    #[tokio::test]
    async fn headless_relief_sees_the_turns_memory_block() {
        assert_eq!(super::headless_relief_memory(), None);
        let scoped = super::HEADLESS_RELIEF_MEMORY
            .scope(Some("remembered".to_string()), async {
                super::headless_relief_memory()
            })
            .await;
        assert_eq!(scoped.as_deref(), Some("remembered"));
        let (mut session, cfg) = fork_test_session();
        session.memory_placement = crate::session::MemoryPlacement::LegacySystem;
        let plan = |memory: Option<&str>| {
            super::headless_compaction_plan_with(&session, &cfg, 0, memory, true)
                .unwrap()
                .response_token_budget
        };
        assert!(plan(Some(&"m".repeat(400))) > plan(None));
    }

    #[test]
    fn headless_cache_fork_requires_a_prefix_that_fits_the_summarizer_budget() {
        let (session, _) = fork_test_session();
        assert!(crate::agent::runner::cache_fork_history(&session, 2, 0, 9_000).is_some());
        assert!(crate::agent::runner::cache_fork_history(&session, 2, 0, 1_000).is_none());
    }

    // The route-level fork decision names its reason; an OpenRouter agent is a
    // native-cache route (mini-agent-csng7), so only the missing agent, a
    // separate compaction model or an uncached route skip it.
    #[test]
    fn cache_fork_route_decision_names_why_it_is_skipped() {
        use crate::agent::runner::cache_fork_route_skip as skip;
        assert_eq!(skip(true, false, true), None);
        assert!(skip(false, false, true).unwrap().contains("pre-turn"));
        assert!(skip(true, true, true).unwrap().contains("compaction_model"));
        assert!(
            skip(true, false, false)
                .unwrap()
                .contains("native prompt cache")
        );
        let (session, _) = fork_test_session();
        let reason = crate::agent::runner::cache_fork_history_checked(&session, 2, 0, 1_000)
            .err()
            .unwrap();
        assert!(reason.contains("summarizer input budget"), "{reason}");
    }

    // mini-agent-i6q98: the summarizer's requests are charged to the session
    // at the session model's prices, normalized for its provider.
    #[tokio::test]
    async fn headless_auto_compaction_charges_summarizer_usage_to_the_session() {
        let mut session = crate::session::Session::new("gemini", "model", 100, "");
        session.overhead_tokens = 90;
        session.input_token_cost = 2.0;
        session.output_token_cost = 10.0;
        session.add_message(crate::session::MessageRole::User, &"a".repeat(40));
        session.add_message(crate::session::MessageRole::Assistant, &"b".repeat(40));
        let cfg = crate::config::Config {
            compact_enabled: Some(true),
            reserve_tokens: Some(20),
            keep_recent_tokens: Some(5),
            ..crate::config::Config::default()
        };
        let cost_before = session.total_cost;
        let usage = crate::event::UsageDelta {
            input_tokens: 300_000,
            output_tokens: 20_000,
            total_tokens: 330_000,
            reasoning_tokens: 10_000,
            ..crate::event::UsageDelta::default()
        };

        let result = compact_headless_session_with(
            &mut session,
            &cfg,
            0,
            #[cfg(feature = "memory")]
            None,
            |_, messages, _, _, _| async move {
                Ok(crate::provider::CompactionOutput {
                    summary_byte_budget: 16 * 1024,
                    summary: "SUMMARY".to_string(),
                    messages_included: messages.len(),
                    usage,
                })
            },
        )
        .await
        .unwrap()
        .expect("the session is over budget and compacts");

        // Gemini reports thinking beside output; it is billed as output.
        assert_eq!(result.usage.output_tokens, 30_000);
        assert_eq!(session.total_input_tokens, 300_000);
        assert_eq!(session.total_output_tokens, 30_000);
        let expected = crate::pricing::estimate_cost(300_000, 30_000, 2.0, 10.0);
        assert!(expected > 0.0);
        assert!(
            (session.total_cost - cost_before - expected).abs() < 1e-9,
            "compaction must add its cost: {} -> {}",
            cost_before,
            session.total_cost
        );
    }

    // mini-agent-g8m5v: a second compaction passes the previous summary once,
    // as `previous_summary`, not also as the first message of the cut.
    #[tokio::test]
    async fn recompaction_sends_the_previous_summary_once() {
        let mut session = crate::session::Session::new("openai", "model", 100, "");
        session.overhead_tokens = 60;
        session.add_message(crate::session::MessageRole::User, &"z".repeat(40));
        session.compress("OLD_SUMMARY".to_string(), 1, 10);
        session.add_message(crate::session::MessageRole::User, &"a".repeat(40));
        session.add_message(crate::session::MessageRole::Assistant, &"b".repeat(40));
        session.add_message(crate::session::MessageRole::User, &"c".repeat(40));
        let cfg = crate::config::Config {
            compact_enabled: Some(true),
            reserve_tokens: Some(20),
            keep_recent_tokens: Some(5),
            ..crate::config::Config::default()
        };

        let result = compact_headless_session_with(
            &mut session,
            &cfg,
            0,
            #[cfg(feature = "memory")]
            None,
            |_, messages, previous_summary, _, _| async move {
                assert_eq!(previous_summary.as_deref(), Some("OLD_SUMMARY"));
                assert!(
                    messages
                        .iter()
                        .all(|message| message.content != "OLD_SUMMARY"),
                    "the previous summary must not also be a summarized message"
                );
                assert_eq!(messages.len(), 2, "{messages:?}");
                Ok(crate::provider::CompactionOutput {
                    summary_byte_budget: 16 * 1024,
                    summary: "NEW_SUMMARY".to_string(),
                    messages_included: messages.len(),
                    usage: crate::event::UsageDelta::default(),
                })
            },
        )
        .await
        .unwrap()
        .unwrap();

        // The old summary record plus both summarized messages are drained.
        assert_eq!(result.summary, "NEW_SUMMARY");
        assert_eq!(result.first_kept_index, 3);
        assert_eq!(session.messages[0].content, "NEW_SUMMARY");
        assert_eq!(session.messages.len(), 2);
        assert_eq!(session.messages[1].content, "c".repeat(40));
    }
    use crate::config::Config;
    use crate::sandbox::{Sandbox, SandboxPolicy};
    use crate::session::Session;

    struct LocalPricingServer {
        url: String,
        accepted: std::sync::mpsc::Receiver<()>,
        started: std::sync::mpsc::Receiver<Vec<u8>>,
        closed: std::sync::mpsc::Receiver<bool>,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        thread: Option<std::thread::JoinHandle<std::io::Result<()>>>,
    }

    impl LocalPricingServer {
        fn finish(mut self) -> std::io::Result<()> {
            self.thread
                .take()
                .unwrap()
                .join()
                .expect("pricing fixture panicked")
        }
    }

    impl Drop for LocalPricingServer {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            if let Some(thread) = self.thread.take() {
                let result = thread.join();
                if !std::thread::panicking() {
                    result
                        .expect("pricing fixture panicked")
                        .expect("pricing fixture failed");
                }
            }
        }
    }

    fn pricing_fixture_io<T>(
        stop: &std::sync::atomic::AtomicBool,
        deadline: std::time::Instant,
        mut operation: impl FnMut() -> std::io::Result<T>,
    ) -> std::io::Result<Option<T>> {
        loop {
            if stop.load(std::sync::atomic::Ordering::Acquire) {
                return Ok(None);
            }
            if std::time::Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "pricing fixture phase deadline",
                ));
            }
            match operation() {
                Ok(value) => return Ok(Some(value)),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn spawn_local_pricing_server(response: Option<(u16, &'static str)>) -> LocalPricingServer {
        use std::io::{Read, Write};
        const PHASE_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);
        const MAX_HEADERS: usize = 16 * 1024;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (accepted_tx, accepted) = std::sync::mpsc::channel();
        let (started_tx, started) = std::sync::mpsc::channel();
        let (closed_tx, closed) = std::sync::mpsc::channel();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_stop = stop.clone();
        let thread = std::thread::spawn(move || {
            let stop = &worker_stop;
            let Some((mut stream, _)) =
                pricing_fixture_io(stop, std::time::Instant::now() + PHASE_BUDGET, || {
                    listener.accept()
                })?
            else {
                return Ok(());
            };
            stream.set_nonblocking(true)?;
            let _ = accepted_tx.send(());
            let mut request = Vec::new();
            let mut buffer = [0_u8; 4096];
            let deadline = std::time::Instant::now() + PHASE_BUDGET;
            loop {
                let remaining = MAX_HEADERS - request.len();
                if remaining == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "pricing fixture headers exceed limit",
                    ));
                }
                let capacity = remaining.min(buffer.len());
                let Some(count) =
                    pricing_fixture_io(stop, deadline, || stream.read(&mut buffer[..capacity]))?
                else {
                    return Ok(());
                };
                if count == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "pricing client closed before sending headers",
                    ));
                }
                request.extend_from_slice(&buffer[..count]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = started_tx.send(request);
            if let Some((status, body)) = response {
                let reason = if status == 200 { "OK" } else { "Failure" };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let mut pending = response.as_bytes();
                let deadline = std::time::Instant::now() + PHASE_BUDGET;
                while !pending.is_empty() {
                    let Some(count) = pricing_fixture_io(stop, deadline, || stream.write(pending))?
                    else {
                        return Ok(());
                    };
                    if count == 0 {
                        return Err(std::io::ErrorKind::WriteZero.into());
                    }
                    pending = &pending[count..];
                }
                return Ok(());
            }

            let deadline = std::time::Instant::now() + PHASE_BUDGET;
            let closed_cleanly = loop {
                match pricing_fixture_io(stop, deadline, || stream.read(&mut buffer)) {
                    Ok(Some(0)) => break true,
                    Ok(Some(_)) => {}
                    Ok(None) => return Ok(()),
                    Err(error) if error.kind() == std::io::ErrorKind::TimedOut => break false,
                    Err(_) => break true,
                }
            };
            let _ = closed_tx.send(closed_cleanly);
            Ok(())
        });
        LocalPricingServer {
            url: format!("http://{address}/models"),
            accepted,
            started,
            closed,
            stop,
            thread: Some(thread),
        }
    }

    #[test]
    fn pricing_server_drop_closes_idle_partial_and_active_connections() {
        use std::io::{Read, Write};
        for request in [
            None,
            Some("GET /models HTTP/1.1\r\n"),
            Some("GET /models HTTP/1.1\r\nHost: localhost\r\n\r\n"),
        ] {
            for unwind in [false, true] {
                let mut client = None;
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let server = spawn_local_pricing_server(None);
                    let endpoint: std::net::SocketAddr = server
                        .url
                        .strip_prefix("http://")
                        .unwrap()
                        .strip_suffix("/models")
                        .unwrap()
                        .parse()
                        .unwrap();
                    if let Some(request) = request {
                        let mut stream = std::net::TcpStream::connect(endpoint).unwrap();
                        stream
                            .set_write_timeout(Some(std::time::Duration::from_secs(2)))
                            .unwrap();
                        // Configure the read bound before teardown: macOS may
                        // reject socket options once the peer has closed.
                        stream
                            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                            .unwrap();
                        stream.write_all(request.as_bytes()).unwrap();
                        client = Some(stream);
                        server
                            .accepted
                            .recv_timeout(std::time::Duration::from_secs(2))
                            .unwrap();
                        if request.ends_with("\r\n\r\n") {
                            server
                                .started
                                .recv_timeout(std::time::Duration::from_secs(2))
                                .unwrap();
                        }
                    }
                    if unwind {
                        panic!("injected pricing fixture failure");
                    }
                    drop(server);
                }));
                if unwind {
                    let panic = result.expect_err("fixture did not unwind");
                    assert_eq!(
                        panic.downcast_ref::<&str>(),
                        Some(&"injected pricing fixture failure")
                    );
                } else {
                    result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                }
                // What the fixture's teardown guarantees is asserted by the
                // teardown itself: the listener is moved into the worker
                // thread, and `Drop` joins that thread, so once the drop
                // returns the socket is closed and the worker's own result has
                // been checked.
                //
                // Deliberately not probed by connecting to the address again.
                // A released port is a machine-wide resource that is recycled
                // immediately, so "someone answers there" says nothing about
                // this fixture: under a parallel suite it is another test's
                // listener, and the probe fails about one run in three. What
                // the drop does to a connection that already exists is a
                // property this test owns, and is checked below.
                if let Some(mut stream) = client {
                    match stream.read(&mut [0; 1]) {
                        Ok(0) => {}
                        Err(error)
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::ConnectionReset
                                    | std::io::ErrorKind::ConnectionAborted
                            ) => {}
                        result => panic!("pricing stream survived fixture drop: {result:?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn pricing_server_bounds_headers_and_rejects_incomplete_requests() {
        use std::io::Write;
        for size in [16 * 1024 - 1, 16 * 1024, 16 * 1024 + 1] {
            let server = spawn_local_pricing_server(Some((200, "{}")));
            let endpoint = server
                .url
                .strip_prefix("http://")
                .unwrap()
                .strip_suffix("/models")
                .unwrap();
            let mut client = std::net::TcpStream::connect(endpoint).unwrap();
            client
                .set_write_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut request = b"GET /models HTTP/1.1\r\nX-Padding: ".to_vec();
            request.resize(size - 4, b'x');
            request.extend_from_slice(b"\r\n\r\n");
            let _ = client.write_all(&request);
            let result = server.finish();
            if size <= 16 * 1024 {
                result.unwrap();
            } else {
                assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
            }
        }
        for disconnect in [true, false] {
            let server = spawn_local_pricing_server(None);
            let endpoint = server
                .url
                .strip_prefix("http://")
                .unwrap()
                .strip_suffix("/models")
                .unwrap();
            let mut client = std::net::TcpStream::connect(endpoint).unwrap();
            client
                .set_write_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            client.write_all(b"GET /models HTTP/1.1\r\n").unwrap();
            server
                .accepted
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap();
            if disconnect {
                client.shutdown(std::net::Shutdown::Write).unwrap();
            }
            let error = server.finish().unwrap_err();
            assert_eq!(
                error.kind(),
                if disconnect {
                    std::io::ErrorKind::UnexpectedEof
                } else {
                    std::io::ErrorKind::TimedOut
                }
            );
        }
    }

    async fn recv_channel<T>(receiver: &std::sync::mpsc::Receiver<T>, label: &str) -> T {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match receiver.try_recv() {
                Ok(value) => return value,
                Err(std::sync::mpsc::TryRecvError::Empty)
                    if std::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                Err(error) => panic!("{label}: {error}"),
            }
        }
    }

    async fn wait_for_pricing_refresh(refresh: &OpenRouterPricingRefresh) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !refresh.is_finished() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(refresh.is_finished(), "pricing refresh did not finish");
    }

    fn local_pricing_provider(url: &str) -> crate::config::CustomProviderConfig {
        crate::config::CustomProviderConfig {
            provider_type: "openrouter".into(),
            inherit_builtin_key: false,
            base_url: url.strip_suffix("/models").unwrap().into(),
            api_key_env: None,
            danger_accept_invalid_certs: None,
            api_style: None,
            headers: std::collections::HashMap::new(),
            timeout_secs: None,
            connect_timeout_secs: None,
            stream_idle_timeout_secs: None,
            model: None,
            prompt_caching: false,
            model_prices: std::collections::HashMap::new(),
        }
    }

    fn local_pricing_refresh(url: String) -> OpenRouterPricingRefresh {
        let custom =
            std::collections::HashMap::from([("openrouter".into(), local_pricing_provider(&url))]);
        OpenRouterPricingRefresh::start("test/model".into(), true, true, 128_000, async move {
            crate::provider::fetch_openrouter_pricing(None, &custom, None).await
        })
    }

    #[tokio::test]
    async fn pending_pricing_refresh_never_blocks_readiness_and_allows_relaunch() {
        for abandon in [false, true] {
            let server = spawn_local_pricing_server(None);
            let mut refresh = local_pricing_refresh(server.url.clone());
            recv_channel(
                &server.started,
                "pricing request did not reach delayed server",
            )
            .await;

            if abandon {
                drop(refresh);
            } else {
                let result = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    refresh.finish_without_wait(),
                )
                .await
                .expect("readiness waited for the delayed pricing response");
                assert!(result.is_none(), "pending refresh returned a result");
            }
            assert!(
                recv_channel(&server.closed, "cancelled pricing connection stayed open").await,
                "cancelled pricing connection was not closed"
            );
            server.finish().unwrap();
        }

        const BODY: &str = r#"{"data":[{"id":"test/model","pricing":{"prompt":"0.000001","completion":"0.000002"}}]}"#;
        let replacement_server = spawn_local_pricing_server(Some((200, BODY)));
        let mut replacement = local_pricing_refresh(replacement_server.url.clone());
        recv_channel(
            &replacement_server.started,
            "replacement pricing request did not start",
        )
        .await;
        wait_for_pricing_refresh(&replacement).await;
        assert!(matches!(
            replacement.finish_without_wait().await,
            Some(Ok(_))
        ));
        replacement_server.finish().unwrap();
    }

    #[test]
    fn unpolled_pricing_reaper_releases_its_accounting() {
        let before = ACTIVE_OPENROUTER_PRICING_REAPERS.load(std::sync::atomic::Ordering::Acquire);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let handle = tokio::spawn(std::future::pending::<
                anyhow::Result<super::OpenRouterPricingMap>,
            >());
            handle.abort();
            super::reap_aborted_openrouter_pricing_refresh(handle);
            assert_eq!(
                ACTIVE_OPENROUTER_PRICING_REAPERS.load(std::sync::atomic::Ordering::Acquire),
                before + 1
            );
            // Do not yield: neither spawned future may be polled before shutdown.
        });
        drop(runtime);
        assert_eq!(
            ACTIVE_OPENROUTER_PRICING_REAPERS.load(std::sync::atomic::Ordering::Acquire),
            before
        );
    }

    #[tokio::test]
    async fn pricing_refresh_finishing_inside_the_wait_returns_its_result_once() {
        let mut refresh =
            OpenRouterPricingRefresh::start("test/model".into(), true, true, 128_000, async {
                Ok(std::collections::HashMap::new())
            });
        // The handle completes while `finish_within` polls it; awaiting it a second
        // time used to panic with "JoinHandle polled after completion".
        let result = refresh
            .finish_within(std::time::Duration::from_secs(5))
            .await;
        assert!(matches!(result, Some(Ok(_))));
        assert!(refresh.finish_without_wait().await.is_none());
    }

    #[cfg(feature = "multithread")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn aborted_non_cooperative_pricing_refresh_has_a_bounded_join() {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finished_tx, mut finished_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let mut refresh =
            OpenRouterPricingRefresh::start("test/model".into(), true, true, 128_000, async move {
                let _ = started_tx.send(());
                // Dropping the sender also releases this poll if an assertion
                // fails, so runtime shutdown cannot strand a blocked worker.
                let _ = release_rx.recv();
                let _ = finished_tx.send(());
                Ok(std::collections::HashMap::new())
            });
        tokio::time::timeout(std::time::Duration::from_secs(2), started_rx)
            .await
            .expect("pricing task did not start")
            .unwrap();

        assert!(
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                refresh.finish_without_wait()
            )
            .await
            .expect("readiness joined the unreleased pricing task")
            .is_none()
        );
        assert!(matches!(
            finished_rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            ACTIVE_OPENROUTER_PRICING_REAPERS.load(std::sync::atomic::Ordering::Acquire),
            1,
            "unreleased pricing task lost its reaper"
        );
        release_tx.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), finished_rx)
            .await
            .expect("aborted pricing work did not finish under its reaper")
            .expect("aborted pricing work dropped its completion signal");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while ACTIVE_OPENROUTER_PRICING_REAPERS.load(std::sync::atomic::Ordering::Acquire) != 0
            && std::time::Instant::now() < deadline
        {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            ACTIVE_OPENROUTER_PRICING_REAPERS.load(std::sync::atomic::Ordering::Acquire),
            0,
            "aborted pricing reaper remained active"
        );
    }

    #[tokio::test]
    async fn completed_pricing_refresh_updates_missing_session_metadata() {
        const BODY: &str = r#"{"data":[
            {"id":"test/model","pricing":{"prompt":"0.000001","completion":"0.000002"},"context_length":64000},
            {"id":"nan","pricing":{"prompt":"NaN","completion":"0.000002"}},
            {"id":"negative","pricing":{"prompt":"0.000001","completion":"-0.000002"}},
            {"id":"infinity","pricing":{"prompt":"inf","completion":"-inf"},"context_length":32000},
            {"id":"overflow","pricing":{"prompt":"1e308","completion":"0.000002"}},
            {"id":"malformed","pricing":{"prompt":"invalid","completion":"0.000002"}},
            {"id":"free","pricing":{"prompt":"0","completion":"0"},"context_length":16000},
            {"id":"free-no-context","pricing":{"prompt":"0","completion":"0"}},
            {"id":"missing-output","pricing":{"prompt":"0.000001"},"context_length":24000},
            {"id":"numeric-rates","pricing":{"prompt":0,"completion":0},"context_length":12000},
            {"id":"context-only","context_length":8000},
            {"id":"zero-context","pricing":{"prompt":"0.000001","completion":"0.000002"},"context_length":0},
            {"id":"no-metadata"},
            {"id":"no-price-zero-context","context_length":0},
            {"id":"invalid-only","pricing":{"prompt":"NaN","completion":"inf"}}
        ]}"#;
        let server = spawn_local_pricing_server(Some((200, BODY)));
        let mut refresh = local_pricing_refresh(server.url.clone());
        recv_channel(
            &server.started,
            "pricing request did not reach success server",
        )
        .await;
        wait_for_pricing_refresh(&refresh).await;
        let infos = refresh.finish_without_wait().await.unwrap().unwrap();
        server.finish().unwrap();

        for (model, input, output, context) in [
            ("test/model", 1.0, 2.0, Some(64_000)),
            ("nan", 0.0, 2.0, None),
            ("negative", 1.0, 0.0, None),
            ("infinity", 0.0, 0.0, Some(32_000)),
            ("overflow", 0.0, 2.0, None),
            ("malformed", 0.0, 2.0, None),
            ("free", 0.0, 0.0, Some(16_000)),
            ("free-no-context", 0.0, 0.0, None),
            ("missing-output", 1.0, 0.0, Some(24_000)),
            ("numeric-rates", 0.0, 0.0, Some(12_000)),
            ("context-only", 0.0, 0.0, Some(8_000)),
            ("zero-context", 1.0, 2.0, None),
        ] {
            let info = infos.get(model).unwrap();
            assert_eq!(info.input_cost, input, "{model} input");
            assert_eq!(info.output_cost, output, "{model} output");
            assert_eq!(info.context_length, context, "{model} context");
            let prices = matches!(
                model,
                "test/model" | "zero-context" | "free" | "free-no-context"
            )
            .then_some((input, output));
            assert_eq!(info.known_prices(), prices, "{model} price presence");
            refresh.model = model.into();
            let mut session = Session::new("openrouter", model, 128_000, "");
            apply_openrouter_pricing_refresh_result(
                &mut session,
                &refresh,
                Some(Ok(infos.clone())),
            );
            assert_eq!(session.known_input_output_prices(), prices, "{model}");
            let (expected_input, expected_output) = prices.unwrap_or((0.0, 0.0));
            assert_eq!(session.input_token_cost, expected_input, "{model}");
            assert_eq!(session.output_token_cost, expected_output, "{model}");
            let account = crate::spend::Account::new(&session.id, Some(1.0), 0.0).unwrap();
            let snapshot = crate::spend::PriceSnapshot::from_session(&session, &Config::default());
            assert_eq!(
                account.admit(snapshot).is_ok(),
                prices.is_some(),
                "{model} capped admission"
            );
            assert_eq!(
                session.context_window,
                context.unwrap_or(128_000),
                "{model}"
            );
            let persisted = serde_json::to_string(&session).unwrap();
            let restored: Session = serde_json::from_str(&persisted).unwrap();
            assert_eq!(
                restored.known_input_output_prices(),
                prices,
                "{model} persisted presence"
            );
            assert_eq!(restored.input_token_cost, expected_input, "{model}");
            assert_eq!(restored.output_token_cost, expected_output, "{model}");
            assert_eq!(restored.context_window, session.context_window, "{model}");
        }
        assert_eq!(
            infos.len(),
            12,
            "entries without usable metadata must be omitted"
        );
    }

    #[test]
    fn failed_pricing_refresh_preserves_existing_session_metadata() {
        let refresh = OpenRouterPricingRefresh {
            handle: None,
            model: "test/model".into(),
            need_pricing: true,
            need_context: true,
            initial_context_window: 128_000,
        };
        let mut session = Session::new("openrouter", "test/model", 128_000, "");
        session.input_token_cost = 7.0;
        session.output_token_cost = 9.0;

        apply_openrouter_pricing_refresh_result(
            &mut session,
            &refresh,
            Some(Err(anyhow::anyhow!("closed pricing failure"))),
        );

        assert_eq!(session.input_token_cost, 7.0);
        assert_eq!(session.output_token_cost, 9.0);
        assert_eq!(session.context_window, 128_000);
    }

    #[test]
    fn quick_model_context_prevents_live_context_refresh() {
        let cfg = Config {
            quick_models: Some(std::collections::HashMap::from([(
                "test".to_string(),
                crate::config::QuickModelConfig {
                    provider: "openrouter".into(),
                    model: "uncatalogued/model".into(),
                    input_token_cost: Some(0.0),
                    output_token_cost: Some(0.0),
                    cache_read_token_cost: None,
                    cache_write_token_cost: None,
                    cache_write_1h_token_cost: None,
                    reserve_tokens: None,
                    temperature: None,
                    extra_body: None,
                    context_window: Some(64_000),
                },
            )])),
            ..Config::default()
        };

        assert!(!needs_context_refresh(
            &cfg,
            "openrouter",
            "uncatalogued/model"
        ));
        assert!(needs_context_refresh(&cfg, "openrouter", "other/model"));
    }

    #[tokio::test]
    async fn custom_provider_timeout_still_controls_live_pricing_request() {
        let mut server = spawn_local_pricing_server(None);
        server.url = server.url.replace("/models", "/gateway/v1/models");
        let mut config = local_pricing_provider(&server.url);
        config.timeout_secs = Some(1);
        config.headers.insert(
            "x-gateway-key".into(),
            "pricing-header-test-sentinel".into(),
        );
        let custom = std::collections::HashMap::from([("openrouter".into(), config)]);
        let mut refresh =
            OpenRouterPricingRefresh::start("test/model".into(), true, true, 128_000, async move {
                crate::provider::fetch_openrouter_pricing(
                    Some("pricing-bearer-test-sentinel"),
                    &custom,
                    None,
                )
                .await
            });
        let request = recv_channel(
            &server.started,
            "custom-timeout pricing request did not start",
        )
        .await;
        let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get /gateway/v1/models http/1.1\r\n"));
        assert!(request.contains("\r\nauthorization: bearer pricing-bearer-test-sentinel\r\n"));
        assert!(request.contains("\r\nx-gateway-key: pricing-header-test-sentinel\r\n"));

        wait_for_pricing_refresh(&refresh).await;
        assert!(matches!(refresh.finish_without_wait().await, Some(Err(_))));
        assert!(
            recv_channel(&server.closed, "timed-out pricing connection stayed open").await,
            "timed-out pricing connection was not closed"
        );
        server.finish().unwrap();
    }

    #[test]
    fn startup_pricing_refresh_settles_before_prompt_error_propagation() {
        let main = include_str!("main.rs");
        let start = main
            .find("startup.start_openrouter_pricing_refresh();")
            .expect("pricing refresh start missing");
        let features = main
            .find("startup::heap_future(|| startup.init_features()).await?;")
            .expect("feature initialization missing");
        let prompts = main
            .find("let prompts = startup::heap_future(|| startup.resolve_prompts()).await;")
            .expect("prompt result was not retained for pricing cleanup");
        let cleanup = main
            .find("startup.finish_openrouter_pricing_refresh().await;")
            .expect("pricing refresh cleanup missing");
        let propagate = main
            .find("prompts?;")
            .expect("prompt error propagation missing");
        let dispatch = main
            .find("startup::heap_future(|| startup.dispatch()).await")
            .expect("startup dispatch missing");
        assert!(
            start < features
                && features < prompts
                && prompts < cleanup
                && cleanup < propagate
                && propagate < dispatch
        );
    }

    #[cfg(all(feature = "acp", feature = "subagents"))]
    #[test]
    fn acp_initializes_subagents_before_serving_connections() {
        let main = include_str!("main.rs");
        let acp_branch = main
            .find("if startup.cli.acp_enabled {")
            .expect("ACP startup branch missing");
        let initialize = main[acp_branch..]
            .find("startup.init_subagents();")
            .map(|offset| acp_branch + offset)
            .expect("ACP subagent initialization missing");
        let serve = main[acp_branch..]
            .find("extras::acp::serve")
            .map(|offset| acp_branch + offset)
            .expect("ACP server startup missing");

        assert!(acp_branch < initialize && initialize < serve);
    }

    #[test]
    fn startup_probe_captures_policy_without_sharing_runtime_owners() {
        // Like Startup's publication/cleanup owner, this carrier is !Sync.
        struct Inputs {
            cli: Cli,
            cfg: crate::config::Config,
            owner: std::cell::RefCell<u8>,
        }
        let inputs = Inputs {
            cli: Cli {
                no_sandbox: true,
                ..Default::default()
            },
            cfg: Default::default(),
            owner: std::cell::RefCell::new(7),
        };
        let (general, worker) = run_startup_probes_concurrently(
            super::configured_sandbox_validation_probe(&inputs.cli, &inputs.cfg),
            || "captured worker status",
        )
        .unwrap();
        general.unwrap();
        assert_eq!(worker, "captured worker status");
        assert_eq!(*inputs.owner.borrow(), 7);
    }

    #[test]
    fn startup_builds_the_configured_sandbox_once_and_the_final_sandbox_matches_the_old_path() {
        let configs = [
            (
                "disabled",
                Cli {
                    no_sandbox: true,
                    ..Default::default()
                },
            ),
            ("enabled-default", Cli::default()),
            (
                "missing-backend",
                Cli {
                    sandbox: true,
                    sandbox_backend: Some("__missing_backend__".to_string()),
                    ..Default::default()
                },
            ),
            (
                "profile",
                Cli {
                    sandbox: true,
                    sandbox_profile: Some(crate::sandbox::SandboxProfile::Workspace),
                    ..Default::default()
                },
            ),
        ];
        for (label, cli) in configs {
            let cfg = Config::default();
            let builds = || crate::permission::configured_sandbox_builds_on_this_thread();
            let before = builds();
            // New path: validation probe, then authority adopting its sandbox.
            let reused = super::configured_sandbox_validation_probe(&cli, &cfg)()
                .map_err(|e| e.to_string())
                .and_then(|validated| {
                    let probe_builds = builds() - before;
                    let out = crate::permission::resolve_configured_execution_authority_reusing(
                        &cli, &cfg, validated,
                    )
                    .map_err(|e| e.to_string())?;
                    Ok((probe_builds, builds() - before, out))
                });
            // Old path: a single fresh resolution.
            let fresh = crate::permission::resolve_configured_execution_authority(&cli, &cfg)
                .map_err(|e| e.to_string());
            match (reused, fresh) {
                (
                    Ok((probe_builds, total_builds, (reused_authority, reused))),
                    Ok((fresh_authority, fresh)),
                ) => {
                    if cli.general_sandbox_is_eligible(&cfg) {
                        assert_eq!(probe_builds, 1, "{label}: probe builds once");
                        assert_eq!(total_builds, 1, "{label}: authority adopts, no rebuild");
                    } else {
                        assert_eq!(total_builds, 1, "{label}: only the final build");
                    }
                    assert_eq!(reused_authority, fresh_authority, "{label}");
                    assert_eq!(reused.policy(), fresh.policy(), "{label}");
                    assert_eq!(reused.profile(), fresh.profile(), "{label}");
                    assert_eq!(
                        reused.unavailable_diagnostic(),
                        fresh.unavailable_diagnostic(),
                        "{label}"
                    );
                }
                (Err(reused), Err(fresh)) => {
                    // Both paths refuse. The probe's wording is generic while the
                    // authority's names the cause, so compare the contract: the
                    // refusal and the offending backend.
                    for message in [&reused, &fresh] {
                        assert!(
                            message.contains("refusing to start with unsandboxed execution"),
                            "{label}: {message}"
                        );
                        if let Some(backend) = &cli.sandbox_backend {
                            assert!(message.contains(backend.as_str()), "{label}: {message}");
                        }
                    }
                }
                (reused, fresh) => panic!(
                    "{label}: outcomes diverge: new ok={} old ok={}",
                    reused.is_ok(),
                    fresh.is_ok()
                ),
            }
        }
    }

    #[test]
    fn a_validated_sandbox_built_from_different_inputs_is_not_adopted() {
        let cli = Cli::default();
        let cfg = Config::default();
        let other = Cli {
            no_sandbox: true,
            ..Default::default()
        };
        let stale = (
            crate::permission::ConfiguredSandboxKey::resolve(&other, &cfg),
            crate::permission::ConfiguredSandboxKey::resolve(&other, &cfg).build(),
        );
        let before = crate::permission::configured_sandbox_builds_on_this_thread();
        let (_, adopted) = crate::permission::resolve_configured_execution_authority_reusing(
            &cli,
            &cfg,
            Some(stale),
        )
        .unwrap();
        assert_eq!(
            crate::permission::configured_sandbox_builds_on_this_thread() - before,
            1
        );
        let (_, fresh) =
            crate::permission::resolve_configured_execution_authority(&cli, &cfg).unwrap();
        assert_eq!(adopted.policy(), fresh.policy());
    }

    #[test]
    fn startup_probe_join_starts_both_before_waiting_for_the_slower_probe() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_general_tx, release_general_rx) = std::sync::mpsc::channel();
        let (release_worker_tx, release_worker_rx) = std::sync::mpsc::channel();
        let (finished_tx, finished_rx) = std::sync::mpsc::channel();

        let join = std::thread::spawn(move || {
            let general_started_tx = started_tx.clone();
            let probes = run_startup_probes_concurrently(
                move || -> anyhow::Result<()> {
                    general_started_tx.send("general").unwrap();
                    release_general_rx.recv().unwrap();
                    anyhow::bail!("closed general failure")
                },
                move || {
                    started_tx.send("worker").unwrap();
                    release_worker_rx.recv().unwrap();
                    "closed worker status"
                },
            );
            finished_tx.send(probes).unwrap();
        });

        let deadline = std::time::Duration::from_secs(1);
        let first = started_rx
            .recv_timeout(deadline)
            .expect("first startup probe did not start");
        let second = started_rx
            .recv_timeout(deadline)
            .expect("second startup probe was serialized behind the first");
        assert_ne!(first, second);

        release_general_tx.send(()).unwrap();
        assert!(
            finished_rx
                .recv_timeout(std::time::Duration::from_millis(50))
                .is_err(),
            "join returned before the slower worker probe completed"
        );
        release_worker_tx.send(()).unwrap();
        let (general, worker) = finished_rx
            .recv_timeout(deadline)
            .expect("startup probes did not join after the slower probe completed")
            .expect("startup probe orchestration failed");
        assert_eq!(general.unwrap_err().to_string(), "closed general failure");
        assert_eq!(worker, "closed worker status");
        join.join().unwrap();
    }

    #[test]
    fn positional_interactive_input_becomes_one_auto_trigger_message() {
        let cli = Cli {
            message: vec!["review".into(), "this change".into()],
            ..Cli::default()
        };

        assert_eq!(
            interactive_initial_message(&cli),
            Some("review this change".to_string())
        );
    }

    #[test]
    fn empty_interactive_startup_remains_idle() {
        assert_eq!(interactive_initial_message(&Cli::default()), None);
        let whitespace = Cli {
            message: vec!["   ".into()],
            ..Cli::default()
        };
        assert_eq!(interactive_initial_message(&whitespace), None);
    }

    #[test]
    fn startup_pricing_preserves_selected_aliases_but_raw_overrides_use_the_catalog() {
        let cfg: crate::config::Config = serde_json::from_value(serde_json::json!({
            "provider": "anthropic", "model": "sonnet",
            "quick_models": { "sonnet": { "provider": "anthropic", "model": "claude-sonnet-5-5",
                "input_token_cost": 42.0, "output_token_cost": 84.0 } }
        }))
        .unwrap();
        let cli = Cli::default();
        let (provider, model) = cli.resolve_provider_and_model(&cfg);
        assert_eq!(
            (provider.as_str(), model.as_str()),
            ("anthropic", "claude-sonnet-5-5")
        );
        assert_eq!(
            super::resolve_startup_model_pricing(&cli, &cfg, &provider, &model, None),
            Some((42.0, 84.0))
        );
        let raw = Cli {
            model: Some(model.to_string()),
            ..Cli::default()
        };
        let catalog = crate::config::Config::catalog_input_output_cost(&provider, &model).unwrap();
        assert_ne!(catalog, (42.0, 84.0));
        assert_eq!(
            super::resolve_startup_model_pricing(&raw, &cfg, &provider, &model, None),
            Some(catalog)
        );
        let explicit = Cli {
            quick_model: Some("sonnet".into()),
            ..raw
        };
        assert_eq!(
            super::resolve_startup_model_pricing(&explicit, &cfg, &provider, &model, None),
            Some((42.0, 84.0))
        );

        let cfg: crate::config::Config = serde_json::from_value(serde_json::json!({
            "provider": "openrouter", "model": "selected",
            "quick_models": { "selected": { "provider": "openrouter", "model": "test/raw-env-model", "input_token_cost": 42.0, "output_token_cost": 84.0 },
                "a-other": { "provider": "openrouter", "model": "test/raw-env-model", "input_token_cost": 1.0, "output_token_cost": 2.0 } }
        })).unwrap();
        assert_eq!(
            super::resolve_startup_model_pricing(
                &cli,
                &cfg,
                "openrouter",
                "test/raw-env-model",
                None
            ),
            Some((42.0, 84.0))
        );
        assert_eq!(
            super::resolve_startup_model_pricing(
                &cli,
                &cfg,
                "openrouter",
                "test/raw-env-model",
                Some("test/raw-env-model")
            ),
            Some((1.0, 2.0))
        );
    }

    #[test]
    fn print_mode_keeps_positional_input_out_of_the_tui_auto_trigger() {
        let cli = Cli {
            print: true,
            message: vec!["headless prompt".into()],
            ..Cli::default()
        };

        assert_eq!(interactive_initial_message(&cli), None);
        assert_eq!(cli.message.join(" "), "headless prompt");
    }

    #[test]
    fn every_execution_mode_rejects_invalid_permissions_before_startup() {
        let invalid = Config {
            permission_regex: Some(serde_json::json!({
                "read": {"[unterminated": "allow"}
            })),
            ..Config::default()
        };
        let modes = [
            Cli::default(),
            Cli {
                print: true,
                ..Cli::default()
            },
            Cli {
                #[cfg(feature = "loop")]
                loop_mode: true,
                ..Cli::default()
            },
            Cli {
                #[cfg(feature = "acp")]
                acp_enabled: true,
                ..Cli::default()
            },
        ];

        for cli in modes {
            let error = validate_startup_permission_policy(&cli, &invalid)
                .unwrap_err()
                .to_string();
            assert!(error.contains("permission-regex"), "{error}");
            assert!(error.contains("read"), "{error}");
            assert!(error.contains("[unterminated"), "{error}");
        }

        for cli in [
            Cli {
                no_tools: true,
                ..Cli::default()
            },
            Cli {
                dangerously_skip_permissions: true,
                ..Cli::default()
            },
        ] {
            let error = validate_startup_permission_policy(&cli, &invalid)
                .unwrap_err()
                .to_string();
            assert!(error.contains("permission-regex"), "{error}");
            assert!(error.contains("read"), "{error}");
            assert!(error.contains("[unterminated"), "{error}");
        }
    }

    /// Pins the two inputs that decide whether a missing backend bails or
    /// degrades. An unknown backend is never "available" on any platform, so
    /// this reproduces Windows (no backend at all) and bwrap-less Linux
    /// without depending on the host.
    #[test]
    fn missing_backend_bails_only_when_the_sandbox_was_explicitly_requested() {
        let unavailable = Sandbox::new(true, "definitely-not-a-real-backend");
        assert_eq!(unavailable.policy(), SandboxPolicy::RequiredButUnavailable);

        // Inheriting the default: attempt to sandbox, but degrade rather than
        // refuse to start, since some platforms have no backend to offer.
        let cli = Cli::default();
        let cfg = Config::default();
        assert!(cli.resolve_sandbox(&cfg));
        assert!(!cli.sandbox_explicitly_requested(&cfg));

        // Asking for it explicitly keeps the fail-closed guarantee.
        let explicit = Cli {
            sandbox: true,
            ..Cli::default()
        };
        assert!(explicit.sandbox_explicitly_requested(&cfg));

        let configured = Config {
            sandbox: Some(true),
            ..Config::default()
        };
        assert!(Cli::default().sandbox_explicitly_requested(&configured));

        // Refusing it outranks everything and never bails.
        let refused = Cli {
            no_sandbox: true,
            ..Cli::default()
        };
        assert!(!refused.resolve_sandbox(&configured));
        assert!(!refused.sandbox_explicitly_requested(&configured));

        // Windows never silently drops an enabled sandbox, including when an
        // unknown or stale backend name was selected.
        assert!(unavailable_sandbox_must_fail(&cli, &cfg, true));
        assert!(!unavailable_sandbox_must_fail(&refused, &configured, true));

        let selected = Cli {
            sandbox_backend: Some("definitely-not-a-real-backend".into()),
            ..Cli::default()
        };
        assert!(unavailable_sandbox_must_fail(&selected, &cfg, false));
    }

    #[tokio::test]
    async fn fork75_actual_startup_resume_creates_second_file_without_changing_source() {
        let root = crate::tests::OwnedTestDirectory::new("fork75-startup");
        let _environment = crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().join("config").into_os_string()),
            ),
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().join("data").into_os_string()),
            ),
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().join("state").into_os_string()),
            ),
            (
                "MINI_AGENT_CACHE_DIR",
                Some(root.path().join("cache").into_os_string()),
            ),
        ]);
        let workspace =
            std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let paths = crate::paths::process_paths_ref().unwrap();
        for continue_session in [false, true] {
            let mut saved = Session::new("openrouter", "saved-model", 128_000, "original");
            saved.working_dir = workspace.root().to_string_lossy().into();
            saved.add_message(crate::session::MessageRole::User, "retained turn");
            crate::session::storage::save_session(&saved).unwrap();
            let source_path = paths.sessions_dir().join(format!("{}.json", saved.id));
            let before = std::fs::read(&source_path).unwrap();
            let cli = Cli {
                api_key: Some("unused-test-key".into()),
                no_context_files: true,
                no_tools: true,
                no_sandbox: true,
                continue_session,
                session: (!continue_session).then(|| saved.id.to_string()),
                fork_session: true,
                ..Default::default()
            };
            let startup = super::Startup::init(
                cli,
                Config::default(),
                paths.clone(),
                workspace.clone(),
                false,
                false,
                false,
            )
            .await
            .unwrap();
            assert_ne!(startup.session.id, saved.id);
            assert_eq!(startup.session.name, "original (fork)");
            assert_eq!(startup.session.messages[0].content, "retained turn");
            let restored = crate::session::storage::load_session_exact(&startup.session.id)
                .unwrap()
                .unwrap();
            assert_eq!(restored.messages[0].content, "retained turn");
            assert_eq!(std::fs::read(&source_path).unwrap(), before);
            crate::session::lock::release_session(&startup.session.id);
            crate::session::lock::release_session(&saved.id);
        }
    }

    #[cfg(feature = "memory")]
    #[tokio::test]
    async fn startup_memory_block_is_cached_for_the_first_refresh() {
        use crate::extras::memory::CONTEXT_BLOCK_READS;
        let root = crate::tests::OwnedTestDirectory::new("startup-memory-cache");
        let _environment = crate::tests::ScopedProcessEnv::set(&[
            (
                "ZS_CONFIG_DIR",
                Some(root.path().join("config").into_os_string()),
            ),
            (
                "ZS_DATA_DIR",
                Some(root.path().join("data").into_os_string()),
            ),
            (
                "ZS_STATE_DIR",
                Some(root.path().join("state").into_os_string()),
            ),
            (
                "ZS_CACHE_DIR",
                Some(root.path().join("cache").into_os_string()),
            ),
        ]);
        let workspace =
            std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let paths = crate::paths::process_paths().unwrap();
        // Age the memory file so its stamp is stable enough to cache.
        let memory_md = crate::extras::memory::Mem::open().memory_md();
        std::fs::create_dir_all(memory_md.parent().unwrap()).unwrap();
        std::fs::write(&memory_md, "- remember alpha\n").unwrap();
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::open(&memory_md)
            .unwrap()
            .set_modified(past)
            .unwrap();
        let cli = Cli {
            api_key: Some("unused-test-key".into()),
            no_context_files: true,
            no_tools: true,
            no_sandbox: true,
            no_session: true,
            ..Default::default()
        };
        let startup = super::Startup::init(
            cli,
            Config::default(),
            paths,
            workspace,
            false,
            false,
            false,
        )
        .await
        .unwrap();
        assert!(startup.context.memory.is_some());
        let reads = || CONTEXT_BLOCK_READS.with(std::cell::Cell::get);
        let before = reads();
        let first_refresh = crate::extras::memory::Mem::open()
            .context_block_excluding_cached(startup.session.active_compaction_ref());
        assert_eq!(first_refresh, startup.context.memory);
        assert_eq!(
            reads(),
            before,
            "the first refresh reuses the block rendered at startup"
        );
        crate::session::lock::release_session(&startup.session.id);
    }

    #[tokio::test]
    async fn session_resume_name_is_applied_and_persisted_unless_ephemeral() {
        let root = crate::tests::OwnedTestDirectory::new("startup-session-name");
        let _environment = crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().join("config").into_os_string()),
            ),
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().join("data").into_os_string()),
            ),
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().join("state").into_os_string()),
            ),
            (
                "MINI_AGENT_CACHE_DIR",
                Some(root.path().join("cache").into_os_string()),
            ),
        ]);
        let workspace =
            std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let paths = crate::paths::process_paths_ref().unwrap();
        for continue_session in [false, true] {
            for ephemeral in [false, true] {
                let mut saved = Session::new("openrouter", "saved-model", 128_000, "old-name");
                saved.working_dir = workspace.root().to_string_lossy().into();
                saved.add_message(crate::session::MessageRole::User, "retained turn");
                crate::session::storage::save_session(&saved).unwrap();
                let cli = Cli {
                    api_key: Some("unused-test-key".into()),
                    no_context_files: true,
                    no_tools: true,
                    no_sandbox: true,
                    no_session: ephemeral,
                    continue_session,
                    session: (!continue_session).then(|| saved.id.to_string()),
                    name: Some("new-name".into()),
                    ..Default::default()
                };
                let startup = super::Startup::init(
                    cli,
                    Config::default(),
                    paths.clone(),
                    workspace.clone(),
                    false,
                    false,
                    false,
                )
                .await
                .unwrap();
                assert_eq!(startup.session.id, saved.id);
                assert_eq!(startup.session.name, "new-name");
                assert_eq!(startup.session.messages[0].content, "retained turn");
                let restored = crate::session::storage::load_session_exact(&saved.id)
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    restored.name,
                    if ephemeral { "old-name" } else { "new-name" }
                );
                crate::session::lock::release_session(&saved.id);
                crate::session::storage::delete_session(&saved.id).unwrap();
            }
        }
    }

    #[test]
    fn session_resume_provider_identity_restores_saved_identity_under_changed_defaults() {
        let session = Session::new("anthropic", "claude-saved", 200_000, "");
        let cli = Cli {
            provider: Some("openai".to_string()),
            model: Some("gpt-current-default".to_string()),
            ..Cli::default()
        };

        let decision =
            resolve_resume_provider_decision(&cli, &Config::default(), &session).unwrap();

        assert_eq!(
            decision,
            ResumeProviderDecision::Restore(super::ProviderIdentity {
                provider: "anthropic".into(),
                model: "claude-saved".into(),
            })
        );
    }

    // mini-agent-nvnkx.212: a command-line --model/--provider is honoured on
    // resume; the MINI_AGENT_* environment defaults are not.
    #[test]
    fn session_resume_honours_command_line_model_and_provider() {
        let session = Session::new("anthropic", "claude-saved", 200_000, "");
        let cfg = Config::default();
        let explicit = Cli {
            model: Some("claude-new".to_string()),
            model_on_command_line: true,
            ..Cli::default()
        };
        let decision = resolve_resume_provider_decision(&explicit, &cfg, &session).unwrap();
        assert_eq!(decision.target().model, "claude-new");
        assert!(decision.override_identities().is_some());
        let from_env = Cli {
            model: Some("claude-new".to_string()),
            ..Cli::default()
        };
        let decision = resolve_resume_provider_decision(&from_env, &cfg, &session).unwrap();
        assert_eq!(decision.target().model, "claude-saved");
        let other_provider = Cli {
            provider: Some("openai".to_string()),
            provider_on_command_line: true,
            ..Cli::default()
        };
        let error = resolve_resume_provider_decision(&other_provider, &cfg, &session)
            .unwrap_err()
            .to_string();
        assert!(error.contains("--resume-provider openai"), "{error}");
    }

    #[test]
    fn session_resume_provider_override_is_explicit_and_auditable() {
        let mut session = Session::new("anthropic", "claude-saved", 200_000, "");
        let cli = Cli {
            resume_provider: Some("openai".to_string()),
            resume_model: Some("gpt-explicit".to_string()),
            ..Cli::default()
        };
        let cfg = Config::default();

        let decision = resolve_resume_provider_decision(&cli, &cfg, &session).unwrap();
        apply_resume_provider_decision(&mut session, &decision, &cfg);

        assert_eq!(session.provider, "openai");
        assert_eq!(session.model, "gpt-explicit");
        assert_eq!(session.provider_override_audit.len(), 1);
        let audit = &session.provider_override_audit[0];
        assert_eq!(audit.from_provider, "anthropic");
        assert_eq!(audit.from_model, "claude-saved");
        assert_eq!(audit.to_provider, "openai");
        assert_eq!(audit.to_model, "gpt-explicit");
        assert!(audit.context_disclosure_acknowledged);
    }

    #[test]
    fn session_resume_same_provider_model_override_is_explicit_without_cross_provider_ack() {
        let mut session = Session::new("anthropic", "claude-old", 200_000, "");
        let cli = Cli {
            resume_model: Some("claude-new".to_string()),
            ..Cli::default()
        };
        let cfg = Config::default();

        let decision = resolve_resume_provider_decision(&cli, &cfg, &session).unwrap();
        apply_resume_provider_decision(&mut session, &decision, &cfg);

        assert_eq!(session.provider, "anthropic");
        assert_eq!(session.model, "claude-new");
        assert_eq!(session.provider_override_audit.len(), 1);
        assert!(
            !session.provider_override_audit[0].context_disclosure_acknowledged,
            "same-provider model changes must not be recorded as cross-provider disclosure"
        );
    }

    #[test]
    fn session_resume_provider_override_resolution_does_not_mutate_on_restore_or_error() {
        let session = Session::new("anthropic", "claude-saved", 200_000, "");
        let original_provider = session.provider.clone();
        let original_model = session.model.clone();
        let cli = Cli {
            resume_provider: Some("missing-profile".to_string()),
            ..Cli::default()
        };

        assert!(resolve_resume_provider_decision(&cli, &Config::default(), &session).is_err());
        assert_eq!(session.provider, original_provider);
        assert_eq!(session.model, original_model);
        assert!(session.provider_override_audit.is_empty());
    }

    #[test]
    fn session_resume_provider_identity_legacy_metadata_deserializes_without_audit() {
        let session = Session::new("anthropic", "claude-saved", 200_000, "");
        let mut legacy_json = serde_json::to_value(&session).unwrap();
        legacy_json
            .as_object_mut()
            .unwrap()
            .remove("provider_override_audit");

        let restored: Session = serde_json::from_value(legacy_json).unwrap();

        assert_eq!(restored.provider, "anthropic");
        assert_eq!(restored.model, "claude-saved");
        assert!(restored.provider_override_audit.is_empty());
    }
}

#[cfg(test)]
mod heap_future_tests {
    use super::heap_future;

    #[test]
    fn heap_future_runs_the_future_it_builds_with_borrowed_and_owned_inputs() {
        let borrowed = String::from("stack");
        let owned = String::from("heap");
        let borrowed_ref = &borrowed;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let result = runtime.block_on(heap_future(move || async move {
            format!("{borrowed_ref}-{owned}")
        }));
        assert_eq!(result, "stack-heap");
        assert_eq!(borrowed, "stack");
    }
}

#[cfg(test)]
mod native_publication_startup_tests {
    use super::*;

    #[test]
    fn native_publication_actual_startup_idle_zero_cap_preserves_denial_on_one_mib() {
        std::thread::Builder::new()
            .name("native-startup-one-mib".into())
            .stack_size(1_048_576)
            .spawn(|| {
                let root = crate::tests::OwnedTestDirectory::new("native-startup-actual");
                let _environment = crate::tests::ScopedProcessEnv::set(&[
                    (
                        "MINI_AGENT_CONFIG_DIR",
                        Some(root.path().join("config").into_os_string()),
                    ),
                    (
                        "MINI_AGENT_DATA_DIR",
                        Some(root.path().join("data").into_os_string()),
                    ),
                    (
                        "MINI_AGENT_STATE_DIR",
                        Some(root.path().join("state").into_os_string()),
                    ),
                    (
                        "MINI_AGENT_CACHE_DIR",
                        Some(root.path().join("cache").into_os_string()),
                    ),
                ]);
                let workspace = std::sync::Arc::new(
                    crate::paths::WorkspaceBinding::capture(root.path()).unwrap(),
                );
                let paths = crate::paths::process_paths_ref().unwrap();
                let mut saved = Session::new("anthropic", "claude-fixture", 32_000, "old");
                saved.working_dir = workspace.root().to_string_lossy().into();
                saved.add_message(crate::session::MessageRole::User, "unchanged prior turn");
                crate::session::storage::save_session(&saved).unwrap();
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    let cli = Cli {
                        api_key: Some("unused-native-key".into()),
                        print: true,
                        message: vec!["retained idle literal".into()],
                        session: Some(saved.id.to_string()),
                        no_context_files: true,
                        no_tools: true,
                        no_sandbox: true,
                        name: Some("idle renamed".into()),
                        ..Default::default()
                    };
                    let cfg = Config {
                        max_budget_usd: Some(0.0),
                        ..Default::default()
                    };
                    let startup = Startup::init(
                        cli.clone(),
                        cfg.clone(),
                        paths.clone(),
                        workspace.clone(),
                        false,
                        false,
                        false,
                    )
                    .await
                    .unwrap();
                    assert!(matches!(&startup.client, AnyClient::Anthropic(_)));
                    assert!(startup.native_startup.is_some());
                    assert!(startup.native_ticket.is_none());
                    assert_eq!(startup.session.spend_account.snapshot().cap, Some(0.0));
                    assert_eq!(startup.session.total_input_tokens, 0);
                    let loaded = crate::session::storage::load_session_exact(&saved.id)
                        .unwrap()
                        .unwrap();
                    assert_eq!(loaded.name, "idle renamed");
                    assert_eq!(loaded.messages[0].content, "unchanged prior turn");
                    assert_eq!(
                        loaded.native_frontier.refusal(),
                        Some(crate::session::native_replay::RestartReason::InFlight)
                    );
                    let checkpoint = crate::session::storage::session_path(&saved.id).unwrap();
                    let before = std::fs::read(&checkpoint).unwrap();
                    drop(startup); // No model completion or healthy checkpoint is fabricated.
                    tokio::task::yield_now().await;
                    let ephemeral = Cli {
                        no_session: true,
                        name: None,
                        ..cli
                    };
                    let error = Startup::init(
                        ephemeral,
                        cfg,
                        paths.clone(),
                        workspace.clone(),
                        false,
                        false,
                        false,
                    )
                    .await
                    .err()
                    .unwrap();
                    assert!(
                        error
                            .to_string()
                            .contains("saved native context requires persistence")
                    );
                    let after = crate::session::storage::load_session_exact(&saved.id)
                        .unwrap()
                        .unwrap();
                    assert_eq!(after.name, "idle renamed");
                    assert_eq!(std::fs::read(&checkpoint).unwrap(), before);
                });
                crate::session::lock::release_session(&saved.id);
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

#[cfg(test)]
mod native_resume_startup_tests {
    use super::*;

    fn roots(
        name: &str,
    ) -> (
        crate::tests::OwnedTestDirectory,
        crate::tests::ScopedProcessEnv,
    ) {
        let root = crate::tests::OwnedTestDirectory::new(name);
        let environment = crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().join("config").into_os_string()),
            ),
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().join("data").into_os_string()),
            ),
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().join("state").into_os_string()),
            ),
            (
                "MINI_AGENT_CACHE_DIR",
                Some(root.path().join("cache").into_os_string()),
            ),
        ]);
        (root, environment)
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// mini-agent-nvnkx.209: a session left in flight by a writer that is gone
    /// (killed mid-turn, or quit before its first prompt) resumes as a new
    /// epoch from its transcript instead of aborting startup.
    #[test]
    fn in_flight_native_session_resumes_from_its_transcript() {
        let (root, _environment) = roots("native-resume-in-flight");
        let workspace =
            std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let paths = crate::paths::process_paths_ref().unwrap();
        let mut saved = Session::new("anthropic", "claude-fixture", 32_000, "stranded");
        saved.working_dir = workspace.root().to_string_lossy().into();
        saved.add_message(crate::session::MessageRole::User, "kept transcript row");
        saved.add_message(crate::session::MessageRole::Assistant, "kept answer");
        crate::session::storage::save_session(&saved).unwrap();
        let cli = Cli {
            api_key: Some("unused-native-key".into()),
            print: true,
            message: vec!["continue".into()],
            session: Some(saved.id.to_string()),
            no_context_files: true,
            no_tools: true,
            no_sandbox: true,
            ..Default::default()
        };
        runtime().block_on(async {
            // The first process opens startup ownership and dies before any
            // model work: its file stays in flight.
            let first = Startup::init(
                cli.clone(),
                Config::default(),
                paths.clone(),
                workspace.clone(),
                false,
                false,
                false,
            )
            .await
            .unwrap();
            drop(first);
            tokio::task::yield_now().await;
            let stranded = crate::session::storage::load_session_exact(&saved.id)
                .unwrap()
                .unwrap();
            assert_eq!(
                stranded.native_frontier.refusal(),
                Some(crate::session::native_replay::RestartReason::InFlight)
            );
            crate::session::lock::release_session(&saved.id);
            // The next process resumes it.
            let second = Startup::init(
                cli.clone(),
                Config::default(),
                paths.clone(),
                workspace.clone(),
                false,
                false,
                false,
            )
            .await
            .expect("an in-flight file of a dead writer must resume");
            assert!(second.native_startup.is_some());
            assert!(second.session.native_frontier.ready());
            assert_eq!(second.session.messages.len(), 2);
            assert_eq!(second.session.messages[0].content, "kept transcript row");
            drop(second);
            tokio::task::yield_now().await;
            crate::session::lock::release_session(&saved.id);
        });
    }

    /// mini-agent-nvnkx.210: a brand-new interactive Anthropic session writes
    /// nothing before its first prompt, and `--continue` keeps finding the
    /// last real conversation.
    #[test]
    fn fresh_interactive_native_session_writes_nothing_before_a_prompt() {
        let (root, _environment) = roots("native-fresh-interactive");
        let workspace =
            std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let paths = crate::paths::process_paths_ref().unwrap();
        let mut previous = Session::new("anthropic", "claude-fixture", 32_000, "previous");
        previous.working_dir = workspace.root().to_string_lossy().into();
        previous.add_message(crate::session::MessageRole::User, "an earlier conversation");
        crate::session::storage::save_session(&previous).unwrap();
        crate::session::lock::release_session(&previous.id);
        let sessions = crate::session::storage::session_path(&previous.id)
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let count = |sessions: &std::path::Path| std::fs::read_dir(sessions).unwrap().count();
        let before = count(&sessions);
        runtime().block_on(async {
            let cli = Cli {
                api_key: Some("unused-native-key".into()),
                provider: Some("anthropic".into()),
                no_context_files: true,
                no_tools: true,
                no_sandbox: true,
                ..Default::default()
            };
            let startup = Startup::init(
                cli,
                Config::default(),
                paths.clone(),
                workspace.clone(),
                false,
                false,
                true,
            )
            .await
            .unwrap();
            assert!(matches!(&startup.client, AnyClient::Anthropic(_)));
            assert!(startup.native_startup.is_none());
            assert!(startup.native_ticket.is_none());
            drop(startup);
            tokio::task::yield_now().await;
        });
        assert_eq!(count(&sessions), before, "launch wrote a session file");
        let found =
            crate::session::storage::find_recent_sessions_for_workspace(1, workspace.root())
                .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, previous.id);
    }
}

#[cfg(test)]
mod headless_session_lifetime_tests {
    use super::*;

    fn round() -> HeadlessRounds {
        HeadlessRounds {
            turn: crate::agent::runner::HeadlessTurn {
                response: "FIRST_REPLY_AUDIT_MARKER".into(),
                usage: rig::completion::Usage {
                    input_tokens: 3,
                    output_tokens: 2,
                    total_tokens: 5,
                    ..Default::default()
                },
                interactions: Vec::new(),
                failure: None,
            },
            prompt: "FIRST_PROMPT_AUDIT_MARKER".into(),
            persisted: false,
            relief_usage: Default::default(),
            relief_interactions: Vec::new(),
        }
    }

    #[tokio::test]
    async fn ephemeral_finalizer_keeps_in_memory_history() {
        #[cfg(feature = "hooks")]
        let _hooks = crate::tests::fake_model::dispatcher_guard::acquire();
        let root = crate::tests::OwnedTestDirectory::new("audit-ephemeral-history");
        let _environment = crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().join("config").into_os_string()),
            ),
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().join("data").into_os_string()),
            ),
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().join("state").into_os_string()),
            ),
            (
                "MINI_AGENT_CACHE_DIR",
                Some(root.path().join("cache").into_os_string()),
            ),
        ]);
        let workspace =
            std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let cli = Cli {
            provider: Some("openrouter".into()),
            model: Some("openai/gpt-4o-mini".into()),
            api_key: Some("unused-audit-key".into()),
            no_context_files: true,
            message: vec!["FIRST_PROMPT_AUDIT_MARKER".into()],
            no_tools: true,
            no_sandbox: true,
            no_session: true,
            print: true,
            input_format: Some(crate::cli::InputFormat::StreamJson),
            output: Some(crate::cli::OutputFormat::StreamJson),
            ..Default::default()
        };
        let cfg = Config {
            session_title_model: Some("off".into()),
            ..Default::default()
        };
        let mut startup = Startup::init(
            cli,
            cfg,
            crate::paths::process_paths_ref().unwrap().clone(),
            workspace,
            false,
            false,
            false,
        )
        .await
        .unwrap();
        let identity = (
            startup.session.id.to_string(),
            startup.session.name.to_string(),
        );
        let output = crate::print::HeadlessOutputPolicy::from_cli(&startup.cli);
        startup
            .finish_print_model(
                "FIRST_PROMPT_AUDIT_MARKER".into(),
                None,
                output,
                identity,
                None,
                Default::default(),
                round(),
                crate::output_schema::SchemaOutcome::default(),
            )
            .await
            .unwrap();
        let next_history = crate::agent::runner::convert_history(&startup.session);
        assert!(
            format!("{next_history:?}").contains("FIRST_REPLY_AUDIT_MARKER"),
            "stream-json's next input receives no preceding ephemeral turn: {next_history:?}"
        );
        assert_eq!(startup.session.total_input_tokens, 3);
    }

    #[cfg(feature = "goal")]
    #[test]
    fn ephemeral_goal_round_keeps_retained_history() {
        let mut session = Session::new("openrouter", "test", 128_000, "");
        let rounds = round();
        crate::extras::goal::driver::persist_round(
            &mut session,
            &rounds.prompt,
            rounds.turn,
            &Config::default(),
            true,
        )
        .unwrap();
        assert!(
            !session.messages.is_empty(),
            "next_round(Continue) converts this same session, but no completed round was recorded"
        );
        assert_eq!(session.total_input_tokens, 3);
    }
    #[cfg(feature = "goal")]
    #[tokio::test]
    async fn failed_goal_save_does_not_duplicate_final_round() {
        #[cfg(feature = "hooks")]
        let _hooks = crate::tests::fake_model::dispatcher_guard::acquire();
        let root = crate::tests::OwnedTestDirectory::new("audit-goal-save-retry");
        let _environment = crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().join("config").into_os_string()),
            ),
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().join("data").into_os_string()),
            ),
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().join("state").into_os_string()),
            ),
            (
                "MINI_AGENT_CACHE_DIR",
                Some(root.path().join("cache").into_os_string()),
            ),
        ]);
        let workspace =
            std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let cli = Cli {
            provider: Some("openrouter".into()),
            model: Some("openai/gpt-4o-mini".into()),
            api_key: Some("unused-audit-key".into()),
            no_context_files: true,
            message: vec!["FIRST_PROMPT_AUDIT_MARKER".into()],
            no_tools: true,
            no_sandbox: true,
            print: true,
            ..Default::default()
        };
        let cfg = Config {
            session_title_model: Some("off".into()),
            ..Default::default()
        };
        let paths = crate::paths::process_paths_ref().unwrap();
        let mut startup = Startup::init(cli, cfg, paths.clone(), workspace, false, false, false)
            .await
            .unwrap();
        let sessions = paths.sessions_dir();
        // Only the isolated owned test tree is changed. Simulate one failed
        // round write, then repair it before the actual print finalizer retries.
        if sessions.exists() {
            std::fs::remove_dir_all(&sessions).unwrap();
        }
        std::fs::create_dir_all(sessions.parent().unwrap()).unwrap();
        std::fs::create_dir_all(sessions.parent().unwrap()).unwrap();
        std::fs::write(&sessions, "blocks the first save").unwrap();
        let rounds = round();
        let mut recorded = false;
        assert!(
            record_headless_goal_round(
                &mut startup.session,
                &rounds.prompt,
                rounds.turn,
                &startup.cfg,
                false,
                &mut recorded,
            )
            .is_err()
        );
        assert!(recorded, "live commit survives a failed disk save");
        assert_eq!(
            startup.session.messages.len(),
            2,
            "the failed save already committed live history"
        );
        std::fs::remove_file(&sessions).unwrap();
        // Retry persistence through the real finalizer using the production
        // handoff's live-recording state.
        let identity = (
            startup.session.id.to_string(),
            startup.session.name.to_string(),
        );
        let output = crate::print::HeadlessOutputPolicy::from_cli(&startup.cli);
        let mut final_round = round();
        final_round.persisted = recorded;
        startup
            .finish_print_model(
                "FIRST_PROMPT_AUDIT_MARKER".into(),
                None,
                output,
                identity,
                None,
                Default::default(),
                final_round,
                crate::output_schema::SchemaOutcome::default(),
            )
            .await
            .unwrap();
        let prompts = startup
            .session
            .messages
            .iter()
            .filter(|m| m.content == "FIRST_PROMPT_AUDIT_MARKER")
            .count();
        assert_eq!(
            prompts, 1,
            "retrying persistence must not append the final round again"
        );
        assert_eq!(
            startup.session.total_input_tokens, 3,
            "one observed round must be charged once"
        );
        crate::session::lock::release_session(&startup.session.id);
    }

    #[cfg(feature = "subagents")]
    #[tokio::test]
    async fn stream_turn_does_not_permanently_close_task_pool() {
        #[cfg(feature = "hooks")]
        let _hooks = crate::tests::fake_model::dispatcher_guard::acquire();
        let root = crate::tests::OwnedTestDirectory::new("audit-ephemeral-history");
        let _environment = crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().join("config").into_os_string()),
            ),
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().join("data").into_os_string()),
            ),
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().join("state").into_os_string()),
            ),
            (
                "MINI_AGENT_CACHE_DIR",
                Some(root.path().join("cache").into_os_string()),
            ),
        ]);
        let workspace =
            std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let cli = Cli {
            provider: Some("openrouter".into()),
            model: Some("openai/gpt-4o-mini".into()),
            api_key: Some("unused-audit-key".into()),
            no_context_files: true,
            message: vec!["FIRST_PROMPT_AUDIT_MARKER".into()],
            no_tools: true,
            no_sandbox: true,
            no_session: true,
            print: true,
            input_format: Some(crate::cli::InputFormat::StreamJson),
            output: Some(crate::cli::OutputFormat::StreamJson),
            ..Default::default()
        };
        let cfg = Config {
            session_title_model: Some("off".into()),
            ..Default::default()
        };
        let mut startup = Startup::init(
            cli,
            cfg,
            crate::paths::process_paths_ref().unwrap().clone(),
            workspace,
            false,
            false,
            false,
        )
        .await
        .unwrap();
        let pool = crate::extras::subagents::background::Pool::for_session(&mut startup.session, 1)
            .unwrap();
        assert!(pool.ensure_open().is_ok());
        let identity = (
            startup.session.id.to_string(),
            startup.session.name.to_string(),
        );
        let output = crate::print::HeadlessOutputPolicy::from_cli(&startup.cli);
        startup
            .finish_print_model(
                "FIRST_PROMPT_AUDIT_MARKER".into(),
                None,
                output,
                identity,
                None,
                Default::default(),
                round(),
                crate::output_schema::SchemaOutcome::default(),
            )
            .await
            .unwrap();
        let next_pool =
            crate::extras::subagents::background::Pool::for_session(&mut startup.session, 1)
                .unwrap();
        assert!(
            next_pool.ensure_open().is_ok(),
            "a stream-json turn is not session exit; the next prompt must retain task admission"
        );
        startup.finish_headless_session().await.unwrap();
        assert!(
            next_pool.ensure_open().is_err(),
            "EOF closes admission for the same retained pool"
        );
    }
}
