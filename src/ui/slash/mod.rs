pub(crate) mod add;
mod aliases;
pub(crate) mod config;
mod content;
pub(crate) mod context;
pub(crate) mod cron;
mod doctor;
mod features;
mod feedback;
#[cfg(feature = "git-worktree")]
pub(crate) mod git;
mod help;
#[cfg(feature = "hooks")]
mod hooks;
pub(crate) mod init;
mod jobs;
mod memory;
mod plugins;
#[cfg(feature = "subagents")]
mod tasks;
#[cfg(feature = "memory")]
pub(crate) use memory::edit_memory_file;
#[cfg(unix)]
pub(crate) use memory::verify_memory_editor_preservation;
pub(crate) mod providers;
pub(crate) mod review;
mod session;
#[cfg(feature = "export")]
pub(crate) fn default_export_filename(session_id: &str) -> String {
    session::default_export_filename(session_id)
}
pub(crate) use session::{is_persistence_restart_required, rewind_selected_turn};
pub(crate) mod settings;

#[cfg(feature = "goal")]
pub(crate) mod goal;
#[cfg(all(test, feature = "loop"))]
mod loop_command_tests;
#[cfg(test)]
mod session_restore_tests;

pub(crate) use providers::{
    cached_model_ids, model_cache_generation, quick_model_prices, resolve_model_pricing,
    warm_model_cache,
};
#[cfg(all(test, feature = "export"))]
pub(crate) use session::parse_imported_session;

use smallvec::SmallVec;

use crate::cli::Cli;
use crate::config::Config;
use crate::context::ContextFiles;
use crate::permission::ask::AskSender;
use crate::permission::checker::PermCheck;
use crate::provider::{AnyAgent, AnyClient};
use crate::sandbox::Sandbox;
#[cfg(test)]
use crate::session::MessageRole;
use crate::session::Session;
use crate::ui::events::render_session;
use crate::ui::input::InputEditor;
use crate::ui::renderer::Renderer;
use crate::ui::state::{AgentBuildCtx, AgentRunState, ChainState, SlashState, UiContext};
use crate::ui::terminal::TerminalGuard;

pub(crate) const C_AGENT: crossterm::style::Color = crossterm::style::Color::White;
pub(crate) const C_RESULT: crossterm::style::Color = crossterm::style::Color::DarkGrey;
pub(crate) const C_ERROR: crossterm::style::Color = crossterm::style::Color::Red;

pub struct SlashCtx<'a> {
    pub prebuild_invalidated: &'a std::sync::atomic::AtomicBool,
    pub agent: &'a mut Option<AnyAgent>,
    pub client: &'a mut AnyClient,
    pub renderer: &'a mut Renderer,
    pub session: &'a mut Session,
    pub cli: &'a Cli,
    pub cfg: &'a Config,
    pub context: &'a mut ContextFiles,
    pub workspace: &'a std::sync::Arc<crate::paths::WorkspaceBinding>,
    pub custom_commands: &'a mut crate::context::commands::CommandCache,
    pub show_reasoning: &'a mut bool,
    pub reasoning_enabled: &'a mut bool,
    pub is_running: &'a mut bool,
    pub input: &'a mut InputEditor,
    pub permission: &'a Option<PermCheck>,
    pub ask_tx: &'a Option<AskSender>,
    pub todo_tools_enabled: &'a mut bool,
    pub sandbox: &'a mut Sandbox,
    #[cfg(feature = "skills")]
    pub skill_services: &'a std::sync::Arc<crate::extras::js::skills::session::SkillServiceOwner>,
    pub terminal_guard: &'a mut TerminalGuard,
    #[cfg(feature = "mcp")]
    pub mcp_manager: Option<&'a crate::extras::mcp::McpClientManager>,
}

impl SlashCtx<'_> {
    /// Borrow the pieces [`AgentBuildCtx::rebuild_agent`] needs.
    fn agent_build_ctx(&self) -> AgentBuildCtx<'_> {
        AgentBuildCtx {
            provider: &self.session.provider,
            native_js_context: self.session.native_js_context(),
            prebuild_invalidated: Some(self.prebuild_invalidated),
            cli: self.cli,
            cfg: self.cfg,
            context: self.context,
            workspace: self.workspace,
            client: self.client,
            permission: self.permission,
            ask_tx: self.ask_tx,
            sandbox: self.sandbox,
            read_tracker: &self.session.read_tracker,
            todo_store: &self.session.todos,
            #[cfg(feature = "goal")]
            goal_store: &self.session.goal_store,
            tool_output_session_id: &self.session.id,
            tool_result_spills: &self.session.tool_result_spills,
            #[cfg(feature = "js")]
            js_session_state: &self.session.js_session_state,
            #[cfg(feature = "skills")]
            skill_services: self.skill_services,
            #[cfg(feature = "mcp")]
            mcp_manager: self.mcp_manager,
        }
    }

    async fn build_agent_for_client(&self, client: &AnyClient, session: &Session) -> AnyAgent {
        AgentBuildCtx {
            provider: &session.provider,
            native_js_context: session.native_js_context(),
            prebuild_invalidated: Some(self.prebuild_invalidated),
            cli: self.cli,
            cfg: self.cfg,
            context: self.context,
            workspace: self.workspace,
            client,
            permission: self.permission,
            ask_tx: self.ask_tx,
            sandbox: self.sandbox,
            read_tracker: &session.read_tracker,
            todo_store: &session.todos,
            #[cfg(feature = "goal")]
            goal_store: &session.goal_store,
            tool_output_session_id: &session.id,
            tool_result_spills: &session.tool_result_spills,
            #[cfg(feature = "js")]
            js_session_state: &session.js_session_state,
            #[cfg(feature = "skills")]
            skill_services: self.skill_services,
            #[cfg(feature = "mcp")]
            mcp_manager: self.mcp_manager,
        }
        .rebuild_agent(&session.model, *self.reasoning_enabled)
        .await
    }

    pub async fn rebuild_agent(&mut self) {
        #[cfg(feature = "advisor")]
        {
            crate::extras::advisor::update_client(&self.session.provider, self.client.clone());
        }
        let new_agent = self
            .agent_build_ctx()
            .rebuild_agent(&self.session.model, *self.reasoning_enabled)
            .await;
        *self.agent = Some(new_agent);
    }

    /// Enter a different logical session and rebuild every agent-owned tool
    /// against that session's fresh, configuration-scoped runtime state.
    pub async fn replace_session(&mut self, mut session: Session) -> anyhow::Result<()> {
        session = crate::session::catalogue::for_workspace(session, self.workspace)?;
        let provider_changed = session.provider != self.session.provider;
        session.working_dir =
            compact_str::CompactString::new(self.workspace.root().to_string_lossy());
        session.initialize_read_tracker(self.cfg.deny_repeated_reads.unwrap_or(true));

        let next_client = if provider_changed {
            crate::provider::create_client(
                &session.provider,
                self.cli.api_key_for(self.cfg, &session.provider),
                self.cfg.custom_providers_map(),
                self.cfg.api_keys.as_ref(),
            )?
        } else {
            self.client.clone()
        };
        let next_agent = self.build_agent_for_client(&next_client, &session).await;

        self.workspace.validate().map_err(anyhow::Error::msg)?;
        if let Some(permission) = self.permission {
            let entries: Vec<_> = session
                .permission_allowlist
                .iter()
                .map(|entry| (entry.tool.to_string(), entry.pattern.to_string()))
                .collect();
            permission
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .replace_session_allowlist(&entries);
        }

        #[cfg(feature = "subagents")]
        self.session.close_background_tasks().await;
        *self.client = next_client;
        *self.agent = Some(next_agent);
        *self.session = session;
        #[cfg(feature = "hooks")]
        {
            crate::extras::hooks::set_active_session(&self.session.id);
            if let Some(scope) = crate::agent::runner::current_hook_work_scope() {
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
                scope.set_hook_session_context(crate::extras::hooks::context_for_session(
                    &self.session.id,
                    self.workspace.root(),
                    &mode,
                ));
            }
        }
        // Hooks are told about the goal of the session that is now current.
        // The published record is process-wide, so without this a `Stop` hook
        // would keep describing the goal of the session just left behind.
        #[cfg(all(feature = "goal", feature = "hooks"))]
        crate::extras::goal::publish_hook_info(self.session.goal_store.snapshot().as_ref());
        #[cfg(feature = "advisor")]
        {
            crate::extras::advisor::update_client(&self.session.provider, self.client.clone());
        }
        Ok(())
    }

    /// Switch the provider client and `session.provider` together. The client
    /// is created first, so on failure nothing changes; on success the caller
    /// sets the model and rebuilds the agent (no await point can fail between).
    pub fn switch_client(&mut self, provider: &str) -> anyhow::Result<()> {
        let client = crate::provider::create_client(
            provider,
            self.cli.api_key_for(self.cfg, provider),
            self.cfg.custom_providers_map(),
            self.cfg.api_keys.as_ref(),
        )?;
        *self.client = client;
        self.session.provider = compact_str::CompactString::new(provider);
        #[cfg(feature = "advisor")]
        {
            crate::extras::advisor::update_client(provider, self.client.clone());
        }
        Ok(())
    }

    /// Switch to the quick-model configured in `[prompt_to_model]` for the
    /// given prompt name. Returns `true` if a model switch occurred (and the
    /// agent was rebuilt). When `false`, the caller should call
    /// `rebuild_agent()` to pick up other prompt changes (mode directive, etc.).
    ///
    /// A prompt without a route puts back the model and provider a previous
    /// routed prompt replaced (see [`route_origin`]), so a route never outlives
    /// the prompt that asked for it.
    pub async fn switch_to_prompt_model(&mut self, prompt_name: &str) -> bool {
        match self.prepare_prompt_route(prompt_name) {
            Ok(prepared) => self.apply_prompt_route(prompt_name, prepared).await,
            Err(error) => {
                let _ = self.renderer.write_line(
                    &format!(
                        "failed to switch provider for prompt '{}': {}",
                        prompt_name, error
                    ),
                    C_ERROR,
                );
                false
            }
        }
    }

    /// Resolve `prompt_name`'s route and create its provider client without
    /// touching the session, so a failure leaves everything as it was.
    pub(crate) fn prepare_prompt_route(&self, prompt_name: &str) -> anyhow::Result<PreparedRoute> {
        let Some((qm_name, qmc)) = mapped_prompt_route(self.cfg, prompt_name) else {
            return Ok(PreparedRoute::Unrouted);
        };
        let client = if qmc.provider != self.session.provider {
            Some(crate::provider::create_client(
                &qmc.provider,
                self.cli.api_key_for(self.cfg, &qmc.provider),
                self.cfg.custom_providers_map(),
                self.cfg.api_keys.as_ref(),
            )?)
        } else {
            None
        };
        Ok(PreparedRoute::Routed {
            qm_name,
            qmc,
            client,
        })
    }

    pub(crate) async fn apply_prompt_route(
        &mut self,
        prompt_name: &str,
        prepared: PreparedRoute,
    ) -> bool {
        let PreparedRoute::Routed {
            qm_name,
            qmc,
            client,
        } = prepared
        else {
            return self.restore_routed_model().await;
        };
        route_origin_remember(
            &self.session.id,
            &self.session.provider,
            &self.session.model,
        );
        let new_model = compact_str::CompactString::from(&*qmc.model);
        if let Some(client) = client {
            *self.client = client;
            self.session.provider = compact_str::CompactString::new(&qmc.provider);
        }
        #[cfg(feature = "advisor")]
        {
            crate::extras::advisor::update_client(&self.session.provider, self.client.clone());
        }
        self.session.model = new_model.clone();
        let new_agent = self
            .agent_build_ctx()
            .rebuild_agent(&new_model, *self.reasoning_enabled)
            .await;
        *self.agent = Some(new_agent);

        let prices = quick_model_prices(self.cfg, &qmc, None);
        let input_price = prices.map(|prices| prices.0).unwrap_or(0.0);
        self.session.set_input_output_prices(prices);
        self.session
            .set_cache_prices(crate::pricing::cache_prices_for_model(
                &qmc.provider,
                &qmc.model,
                self.cfg,
                Some(qm_name.as_str()),
                input_price,
            ));
        self.session
            .update_context_window(self.cfg.resolve_context_window(
                &self.session.provider,
                &self.session.model,
                crate::config::quick_models_map(self.cfg),
            ));

        let _ = self.renderer.write_line(
            &format!(
                "switched to model: {} (from prompt '{}')",
                qm_name, prompt_name
            ),
            C_AGENT,
        );
        true
    }

    /// Put back the provider and model a routed prompt replaced. `false`
    /// when no route is in effect (nothing to restore) or the provider
    /// client cannot be rebuilt (the session then keeps the routed model).
    pub(crate) async fn restore_routed_model(&mut self) -> bool {
        let Some((provider, model)) = route_origin_take(&self.session.id) else {
            return false;
        };
        if provider != self.session.provider.as_str()
            && let Err(error) = self.switch_client(&provider)
        {
            write_error(
                self.renderer,
                format!("failed to restore provider {provider}: {error}"),
            );
            return false;
        }
        providers::apply_model(self, &model, None).await;
        true
    }
}

/// A `[prompt_to_model]` route resolved ahead of any session change.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PreparedRoute {
    Unrouted,
    Routed {
        qm_name: String,
        qmc: crate::config::QuickModelConfig,
        /// The new provider's client, when the route changes provider.
        client: Option<crate::provider::AnyClient>,
    },
}

/// Provider and model that were active before a prompt route replaced them,
/// per session id. Set when a route is applied (the first one wins when
/// routes chain), consumed when an unrouted prompt is selected or the prompt
/// is cleared, and dropped by an explicit `/model` or `/provider`.
static ROUTE_ORIGINS: std::sync::Mutex<
    Option<std::collections::HashMap<String, (String, String)>>,
> = std::sync::Mutex::new(None);

pub(crate) fn route_origin_remember(session_id: &str, provider: &str, model: &str) {
    ROUTE_ORIGINS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .entry(session_id.to_owned())
        .or_insert_with(|| (provider.to_owned(), model.to_owned()));
}

pub(crate) fn route_origin_take(session_id: &str) -> Option<(String, String)> {
    ROUTE_ORIGINS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|map| map.remove(session_id))
}

pub(crate) fn route_origin_clear(session_id: &str) {
    route_origin_take(session_id);
}

/// The quick model `[prompt_to_model]` maps `prompt_name` to, if it exists.
/// An unmapped prompt and an alias naming no quick model both leave the
/// TUI's current model in place.
fn mapped_prompt_route(
    cfg: &crate::config::Config,
    prompt_name: &str,
) -> Option<(String, crate::config::QuickModelConfig)> {
    match cfg.resolve_prompt_route(prompt_name) {
        crate::config::PromptRoute::Mapped { alias, quick_model } => {
            Some((alias.to_string(), quick_model.clone()))
        }
        _ => None,
    }
}

/// Free-function variant of [`SlashCtx::switch_to_prompt_model`] for call
/// sites that don't have a `SlashCtx` (dot commands, chain transitions,
/// startup). Returns `true` if a model switch occurred.
pub(crate) async fn apply_prompt_model(
    prompt_name: &str,
    ui: &mut UiContext<'_>,
    agent: &mut Option<AnyAgent>,
    reasoning_enabled: bool,
    renderer: &mut Renderer,
) -> bool {
    let Some((qm_name, qmc)) = mapped_prompt_route(ui.cfg, prompt_name) else {
        return false;
    };
    let qm = crate::config::quick_models_map(ui.cfg);

    let new_model = compact_str::CompactString::from(&*qmc.model);
    let provider_changed = qmc.provider != ui.session.provider;

    // The model is assigned only after the provider client exists, so a
    // failed switch leaves the session's provider and model matching.
    if provider_changed {
        match crate::provider::create_client(
            &qmc.provider,
            ui.cli.api_key_for(ui.cfg, &qmc.provider),
            ui.cfg.custom_providers_map(),
            ui.cfg.api_keys.as_ref(),
        ) {
            Ok(new_client) => {
                ui.client = new_client;
                ui.session.provider = compact_str::CompactString::from(&*qmc.provider);
                // Fall through to rebuild agent below
            }
            Err(e) => {
                let _ = renderer.write_line(
                    &format!(
                        "failed to switch provider for prompt '{}': {}",
                        prompt_name, e
                    ),
                    C_ERROR,
                );
                return false;
            }
        }
    }

    ui.session.model = new_model.clone();
    #[cfg(feature = "advisor")]
    {
        crate::extras::advisor::update_client(&ui.session.provider, ui.client.clone());
    }
    *agent = Some(
        ui.agent_build_ctx()
            .rebuild_agent(&new_model, reasoning_enabled)
            .await,
    );

    let prices = quick_model_prices(ui.cfg, &qmc, None);
    let input_price = prices.map(|prices| prices.0).unwrap_or(0.0);
    ui.session.set_input_output_prices(prices);
    ui.session
        .set_cache_prices(crate::pricing::cache_prices_for_model(
            &qmc.provider,
            &qmc.model,
            ui.cfg,
            Some(qm_name.as_str()),
            input_price,
        ));
    ui.session
        .update_context_window(ui.cfg.resolve_context_window(
            &ui.session.provider,
            &ui.session.model,
            qm,
        ));

    let _ = renderer.write_line(
        &format!(
            "switched to model: {} (from prompt '{}')",
            qm_name, prompt_name
        ),
        C_AGENT,
    );
    true
}

pub(crate) fn write_ok(renderer: &mut Renderer, msg: impl std::fmt::Display) {
    let _ = renderer.write_line(&msg.to_string(), C_AGENT);
}

pub(crate) fn write_result(renderer: &mut Renderer, msg: impl std::fmt::Display) {
    let _ = renderer.write_line(&msg.to_string(), C_RESULT);
}

/// A usage line: one severity for every command, always `usage:`-prefixed.
pub(crate) fn write_usage(renderer: &mut Renderer, msg: impl std::fmt::Display) {
    let text = msg.to_string();
    let text = if text.starts_with("usage:") {
        text
    } else {
        format!("usage: {text}")
    };
    let _ = renderer.write_line(&text, C_ERROR);
}

pub(crate) fn write_error(renderer: &mut Renderer, msg: impl std::fmt::Display) {
    let _ = renderer.write_line(&msg.to_string(), C_ERROR);
}

pub fn undo_last(session: &mut Session) -> usize {
    let Some(start) = session
        .messages
        .iter()
        .rposition(|message| message.is_user_authored())
    else {
        return 0;
    };
    // Rewind via the session helper so the context figure tracks the shortened
    // history (subtracts the removed turn from the calibration anchor rather than
    // going stale or resetting to a cold estimate) and the cut is reversible with
    // /redo.
    session.rewind_to(start)
}

/// How often a running compaction reports progress; short under test.
#[cfg(not(test))]
const COMPACTION_PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
#[cfg(test)]
const COMPACTION_PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// One progress line for a compaction in flight: elapsed time and the
/// summarizer request being waited on, of an estimated lower bound
/// (mini-agent-sskdu.232).
pub(crate) fn compaction_progress_line(
    elapsed: std::time::Duration,
    requests_started: u64,
    estimated_requests: usize,
) -> String {
    let current = usize::try_from(requests_started)
        .unwrap_or(usize::MAX)
        .max(1);
    let total = estimated_requests.max(current);
    let seconds = elapsed.as_secs();
    format!(
        "  summarising: request {current} of ~{total}, {}m{:02}s elapsed (Esc cancels)",
        seconds / 60,
        seconds % 60
    )
}

/// `/compact undo`: restore the transcript the newest compaction replaced from
/// its sidecar (mini-agent-sskdu.244). Not available on native Anthropic
/// sessions, whose replay history is bound to the compacted feed.
pub(super) fn undo_compaction(ctx: &mut SlashCtx<'_>) {
    if *ctx.is_running {
        write_error(
            ctx.renderer,
            "wait for the current turn to finish before /compact undo",
        );
        return;
    }
    if ctx.cfg.is_anthropic_native(&ctx.session.provider) {
        write_error(
            ctx.renderer,
            "/compact undo is not available on native Anthropic sessions: their replay history is bound to the compacted transcript",
        );
        return;
    }
    let number = ctx.session.compaction_count();
    if ctx.session.compactions.is_empty() {
        write_ok(ctx.renderer, "no compaction to undo");
        return;
    }
    let replaced = match ctx.session.pending_precompact.take() {
        Some((pending, messages)) if pending == number => Ok(messages),
        other => {
            ctx.session.pending_precompact = other;
            crate::session::storage::read_precompact(&ctx.session.id, number)
        }
    };
    let previous = ctx.session.clone();
    let restored = replaced.and_then(|messages| ctx.session.undo_last_compaction(messages));
    let count = match restored {
        Ok(count) => count,
        Err(error) => {
            *ctx.session = previous;
            write_error(
                ctx.renderer,
                format!("cannot undo the compaction: {error:#}"),
            );
            return;
        }
    };
    if !ctx.cli.no_session
        && let Err(error) =
            crate::session::storage::save_session_recovering(ctx.session, |notice| {
                write_error(ctx.renderer, format!("warning: {notice}"))
            })
    {
        *ctx.session = previous;
        write_error(
            ctx.renderer,
            format!("failed to save the restored session: {error:#}"),
        );
        return;
    }
    if let Err(error) =
        crate::ui::events::render_session(ctx.renderer, ctx.session, ctx.cli, ctx.cfg, ctx.context)
    {
        write_error(
            ctx.renderer,
            format!("could not redraw the session: {error:#}"),
        );
    }
    write_ok(
        ctx.renderer,
        format!(
            "restored {count} messages from the saved transcript; file checkpoints of the summarized turns stay retired"
        ),
    );
}

pub(super) fn show_compaction_summary(renderer: &mut Renderer, session: &Session) {
    let Some(summary) = session.compacted_context().0 else {
        write_result(renderer, "no active compaction summary");
        return;
    };
    let mut end = summary.len().min(64 * 1024);
    while !summary.is_char_boundary(end) {
        end -= 1;
    }
    let text = crate::ui::events::sanitize_output(&summary[..end]);
    write_result(
        renderer,
        format!(
            "previous summary ({} lines):\n{}",
            summary.lines().count(),
            text
        ),
    );
    if session
        .compactions
        .last()
        .is_some_and(|record| record.file_requests.is_imported())
    {
        write_result(
            renderer,
            "file requests are imported, untrusted historical data; effects are not verified",
        );
    }
    if end < summary.len() {
        write_result(
            renderer,
            "[summary display truncated; saved recap unchanged]",
        );
    }
}

pub(crate) fn summarizer_input_budget(context_window: u64, reserve: u64) -> u64 {
    if context_window == 0 {
        128_000
    } else {
        context_window.saturating_sub(reserve)
    }
}

pub async fn handle_compress(
    instructions: Option<&str>,
    auto: bool,
    run: &mut AgentRunState,
    renderer: &mut Renderer,
    ui: &mut UiContext<'_>,
    reasoning_enabled: bool,
) -> anyhow::Result<()> {
    handle_compress_with_force(
        instructions,
        auto,
        false,
        run,
        renderer,
        ui,
        reasoning_enabled,
    )
    .await
}

/// [`handle_compress`] with an optional `force` that skips the local budget
/// estimate while keeping the automatic announcement and hook semantics. Used
/// when the provider itself rejected the prompt as too long.
pub async fn handle_compress_with_force(
    instructions: Option<&str>,
    auto: bool,
    force: bool,
    run: &mut AgentRunState,
    renderer: &mut Renderer,
    ui: &mut UiContext<'_>,
    reasoning_enabled: bool,
) -> anyhow::Result<()> {
    let byte_pressure = auto
        && ui
            .session
            .actionable_size_pressure(ui.cfg.resolve_compact_size_fraction());
    let result = crate::startup::heap_future(|| {
        handle_compress_unfloored(
            instructions,
            auto,
            force,
            run,
            renderer,
            ui,
            reasoning_enabled,
        )
    })
    .await;
    if result.is_err() && byte_pressure {
        // A failed byte-pressure compaction must not re-arm at the next tool
        // batch and pay for another summarizer request on unchanged history
        // (mini-agent-xorxl.6); material growth re-arms it.
        ui.session.bytes_after_last_compaction = Some(ui.session.approx_persisted_bytes());
    }
    result
}

async fn handle_compress_unfloored(
    instructions: Option<&str>,
    auto: bool,
    force: bool,
    run: &mut AgentRunState,
    renderer: &mut Renderer,
    ui: &mut UiContext<'_>,
    reasoning_enabled: bool,
) -> anyhow::Result<()> {
    // Mirror the auto-compaction trigger's reserve exactly (including memory's
    // effective_reserve) so the budget gate here can never disagree with the
    // gate that decided to call us.
    let qm = crate::config::quick_models_map(ui.cfg);
    #[cfg(feature = "memory")]
    let reserve = crate::extras::memory::effective_session_reserve(
        ui.cfg
            .resolve_reserve_tokens(&ui.session.model, qm, ui.session.context_window),
        ui.context.memory.as_deref(),
        ui.session,
    );
    #[cfg(not(feature = "memory"))]
    let reserve = ui
        .cfg
        .resolve_reserve_tokens(&ui.session.model, qm, ui.session.context_window);
    let keep_recent = ui.cfg.resolve_keep_recent_tokens(ui.session.context_window);
    let keep_recent_tool_results = ui.cfg.resolve_keep_recent_tool_results();
    let max_tokens = ui.session.context_window.saturating_sub(reserve);
    let summarizer_input_budget = summarizer_input_budget(ui.session.context_window, reserve);

    // Byte pressure that a compaction can still relieve is as good a reason to
    // compact as token pressure (mini-agent-xorxl.6); without it the advertised
    // image-heavy relief never passed this gate.
    let byte_pressure = auto
        && ui
            .session
            .actionable_size_pressure(ui.cfg.resolve_compact_size_fraction());
    let cut_idx = match plan_tui_compaction(
        ui.session,
        auto && !force,
        byte_pressure,
        max_tokens,
        keep_recent,
        keep_recent_tool_results,
    ) {
        TuiCompactionGate::WithinBudget => return Ok(()),
        // Nothing old enough to summarize (everything is within keep_recent). This
        // is a real physical limit even when forced, so report it for manual runs;
        // stay silent under auto so an over-budget-but-unsummarizable turn does not
        // announce a no-op on every completion.
        TuiCompactionGate::NothingToSummarize => {
            if !auto {
                renderer.write_line("not enough conversation history to compact yet", C_AGENT)?;
            } else if byte_pressure {
                // Nothing can be summarized, so the bytes are pinned. Record
                // that, or every tool batch would retire and respawn the
                // runner on unchanged history; material growth re-arms relief.
                ui.session.bytes_after_last_compaction = Some(ui.session.approx_persisted_bytes());
            }
            return Ok(());
        }
        TuiCompactionGate::Cut(cut_idx) => cut_idx,
    };

    // Announce only once we know compression will actually run.
    if auto {
        renderer.write_line(
            "auto-compacting... (Esc cancels)",
            crossterm::style::Color::DarkGrey,
        )?;
    } else {
        renderer.write_line("compressing... (Esc cancels)", C_AGENT)?;
    }
    renderer.write_line("", crossterm::style::Color::White)?;

    let compaction_run = crate::spend::run::Run::for_session(
        ui.session,
        ui.cfg,
        crate::spend::RequestKind::Compaction,
    );
    // `compaction_model` swaps the summarizer model and its price profile.
    let compaction_model = ui.cfg.resolve_compaction_model(&ui.session.provider);
    let compaction_run = match &compaction_model {
        Some((alias, model)) => compaction_run.for_model(
            &ui.session.provider,
            model,
            ui.cfg,
            Some(alias),
            None,
            crate::spend::RequestKind::Compaction,
        ),
        None => compaction_run,
    };
    let compaction_model = compaction_model.map(|(_, model)| model);
    let budget_cap = ui.cfg.compaction_budget_cap(
        &ui.session.provider,
        compaction_model.as_deref(),
        ui.session.context_window,
    );
    let compaction_timeout = ui.cfg.resolve_compaction_timeout();
    // Same model on a native prompt-cache route: fork the conversation's own
    // request instead of re-serializing it, so the summary reads the cache.
    let cache_fork = if compaction_model.is_none() {
        crate::startup::heap_future(|| {
            cache_fork_input(
                ui,
                cut_idx,
                keep_recent_tool_results,
                summarizer_input_budget,
                reasoning_enabled,
            )
        })
        .await
    } else {
        None
    };
    let observed = crate::spend::run::UsageObserver::with_run(compaction_run);
    let request_observer = observed.clone();
    let client = &ui.client;
    let retry_config = &ui.cfg.retry;
    let restore_read_tokens = ui
        .cfg
        .resolve_compact_restore_read_tokens(ui.session.context_window);
    // The input thread consumes Esc/Ctrl-C while this is registered, so a slow
    // or stalled summarizer can be abandoned; history is only touched after the
    // summary arrives, so a cancelled compaction leaves it intact.
    let cancel = crate::ui::CompactionCancel::begin();
    let estimated_requests = crate::provider::estimated_compaction_requests(
        &ui.session.messages[..cut_idx.min(ui.session.messages.len())],
        summarizer_input_budget,
        reserve,
    );
    let pre_compact_sent = std::sync::atomic::AtomicBool::new(false);
    let mut observer =
        crate::session::compaction_run::StageObserver::new(|summary, first_kept_index| {
            #[cfg(feature = "memory")]
            if let Some(pending) = run.pending_turn.as_mut() {
                pending.stage_memory_summary(summary.to_string(), Some(first_kept_index));
            } else {
                crate::extras::memory::flush_compaction_summary(
                    &crate::extras::memory::Mem::open(),
                    summary,
                    Some(first_kept_index),
                );
            }
            #[cfg(not(feature = "memory"))]
            let _ = (summary, first_kept_index);
        });
    let mut compaction = crate::startup::heap_future(|| {
        crate::session::compaction_run::run(
            ui.session,
            crate::session::compaction_run::Plan {
                cut_idx,
                input_token_budget: summarizer_input_budget,
                response_token_budget: reserve,
                restore_read_tokens,
                auto,
                instructions,
                fork_keep_recent_tool_results: None,
                pre_compact_sent: &pre_compact_sent,
                snap: None,
            },
            &mut observer,
            |request| async move {
                let model = compaction_model.unwrap_or(request.model);
                let messages = request.messages;
                let previous_summary = request.previous_summary;
                let (input_budget, response_budget) = crate::config::CompactionBudgetCap::apply(
                    budget_cap,
                    request.input_token_budget,
                    request.response_token_budget,
                );
                if let Some((agent, history)) = cache_fork {
                    match crate::startup::heap_future(|| {
                        agent.compress_forked(
                            history,
                            messages.len(),
                            instructions,
                            input_budget,
                            response_budget,
                            retry_config,
                            request_observer.clone(),
                            compaction_timeout,
                        )
                    })
                    .await
                    {
                        Ok(output) => return Ok(output),
                        Err(error) => tracing::warn!(
                            "cache-reusing compaction failed, using the text summarizer: {error}"
                        ),
                    }
                }
                crate::startup::heap_future(|| {
                    client.compress_messages_observed_with_timeout(
                        &model,
                        &messages,
                        previous_summary.as_deref(),
                        instructions,
                        input_budget,
                        response_budget,
                        retry_config,
                        request_observer,
                        compaction_timeout,
                    )
                })
                .await
            },
        )
    });
    // The event loop is parked on this await, so show liveness here: elapsed
    // time and the summarizer request in flight, on each progress tick.
    let started_at = std::time::Instant::now();
    let mut progress = tokio::time::interval_at(
        tokio::time::Instant::now() + COMPACTION_PROGRESS_INTERVAL,
        COMPACTION_PROGRESS_INTERVAL,
    );
    let compacted = {
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break Err(anyhow::anyhow!(
                    "compaction cancelled; the history is unchanged"
                )),
                result = &mut compaction => break result.map_err(anyhow::Error::from).map(|compacted| (
                    compacted.first_kept_index,
                    compacted.tokens_before,
                    compacted.usage,
                )),
                _ = progress.tick() => {
                    let _ = renderer.write_line(
                        &compaction_progress_line(
                            started_at.elapsed(),
                            observed.requests_started(),
                            estimated_requests,
                        ),
                        crossterm::style::Color::DarkGrey,
                    );
                }
            }
        }
    };
    drop(compaction);
    drop(cancel);
    let (first_kept_index, tokens_before, usage) = match compacted {
        Ok(compacted) => compacted,
        Err(error) => {
            let usage = ui
                .cfg
                .normalize_usage(&ui.session.provider, observed.take());
            crate::pricing::charge_compaction_usage(ui.session, ui.cfg, usage);
            return Err(error);
        }
    };

    // Charge the summarizer at the `compaction_model`'s prices when one is
    // configured, else the session's, and count it toward the goal round in progress
    // (auto-compaction runs before a finished round is settled). A manual
    // `/compress` between rounds has no round to join and is only charged
    // (mini-agent-i6q98).
    let usage = ui.cfg.normalize_usage(&ui.session.provider, usage);
    crate::pricing::charge_compaction_usage(ui.session, ui.cfg, usage);
    #[cfg(feature = "goal")]
    if let Some(collector) = run.goal_round.as_mut() {
        collector.add_usage(usage);
    }

    // A native thinking chain was built over the pre-compaction transcript:
    // restart it from the compacted one so the next prompt replays cleanly.
    let native_notice =
        crate::startup::heap_future(|| crate::ui::reconcile_native_chain(run, ui)).await;

    let build_ctx = ui.agent_build_ctx();
    run.agent = Some(
        crate::startup::heap_future(|| {
            build_ctx.rebuild_agent(&ui.session.model, reasoning_enabled)
        })
        .await,
    );

    render_session(renderer, ui.session, ui.cli, ui.cfg, ui.context)?;
    match native_notice {
        Ok(Some(notice)) => renderer.write_line(notice, C_AGENT)?,
        Ok(None) => {}
        Err(error) => renderer.write_line(
            &format!("Could not restart the native thinking context: {error:#}"),
            crate::ui::C_ERROR,
        )?,
    }
    // Report what was freed, not the size of what was removed: the summary,
    // restored file windows and todo/goal blocks were added back
    // (mini-agent-sskdu.242).
    let summary_tokens = ui
        .session
        .messages
        .first()
        .map_or(0, |m| m.estimated_tokens);
    let kept = if ui.cli.no_session {
        String::new()
    } else {
        crate::session::storage::precompact_path(&ui.session.id, ui.session.compaction_count())
            .map_or_else(
                |_| String::new(),
                |path| format!("; the replaced transcript is kept at {}", path.display()),
            )
    };
    renderer.write_line(
        &format!(
            "compressed {} messages (freed ~{} tokens net; removed ~{}, new summary ~{}){}",
            first_kept_index,
            tokens_before.saturating_sub(summary_tokens),
            tokens_before,
            summary_tokens,
            kept,
        ),
        C_AGENT,
    )?;
    // render_session above already displayed the full active recap. Add an
    // explicit manual-completion hint without printing the same body twice.
    if !auto && let Some(summary) = ui.session.compacted_context().0 {
        write_result(
            renderer,
            format!(
                "previous summary ({} lines, /compact show)",
                summary.lines().count()
            ),
        );
    }

    Ok(())
}

/// Outcome of the TUI compaction gate: whether the session is already within
/// budget (auto runs only), has nothing old enough to summarize, or should
/// summarize `messages[..cut_idx]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TuiCompactionGate {
    WithinBudget,
    NothingToSummarize,
    Cut(usize),
}

/// Auto-compaction only makes sense when actually over the token budget or
/// under actionable byte pressure (`byte_pressure`); manual
/// /compress is the user's explicit intent, so it skips the budget gate and
/// proceeds regardless of how full the context is.
pub(crate) fn plan_tui_compaction(
    session: &Session,
    auto: bool,
    byte_pressure: bool,
    max_tokens: u64,
    keep_recent: u64,
    keep_recent_tool_results: usize,
) -> TuiCompactionGate {
    if auto
        && !byte_pressure
        && session.effective_context_tokens_after_tool_result_pruning(keep_recent_tool_results)
            <= max_tokens
    {
        return TuiCompactionGate::WithinBudget;
    }
    let projected = session.context_messages_with_pruned_tool_results(keep_recent_tool_results);
    // A cut at or before the live start would only re-summarize the previous
    // summary (mini-agent-sskdu.227).
    let first_live = session.compacted_context().1;
    match Session::select_compaction_cut(&projected, keep_recent) {
        cut_idx if cut_idx <= first_live => TuiCompactionGate::NothingToSummarize,
        cut_idx => TuiCompactionGate::Cut(cut_idx),
    }
}

/// Summarizes `session.messages[..cut_idx]` through `summarize` and replaces
/// the summarized prefix with the returned summary. The summarizer's count is
/// the length of the oldest prefix of the cut slice whose content it saw
/// (`cut_idx` with full coverage); exactly that prefix is drained, so
/// unsummarized messages are never deleted and summarized ones never linger
/// to re-trigger compaction. `stage_summary` observes the summary and drain
/// length before the session is mutated. Returns the drain length and the
/// estimated tokens it removed.
#[cfg(test)]
pub(crate) async fn compact_session_with<S, F>(
    session: &mut Session,
    cut_idx: usize,
    input_token_budget: u64,
    response_token_budget: u64,
    summarize: S,
    stage_summary: impl FnOnce(&str, usize),
) -> anyhow::Result<(usize, u64, crate::event::UsageDelta)>
where
    S: FnOnce(String, Vec<crate::session::SessionMessage>, Option<String>, u64, u64) -> F,
    F: std::future::Future<Output = anyhow::Result<crate::provider::CompactionOutput>>,
{
    compact_session_with_restoring(
        session,
        cut_idx,
        input_token_budget,
        response_token_budget,
        0,
        summarize,
        stage_summary,
    )
    .await
}

/// The agent and conversation prefix for a cache-reusing compaction fork, when
/// the fork is safe: a native prompt-cache route, a prefix `cache_fork_history`
/// can build (a native Anthropic session forks from its native wire history), no images (the request-time image budget would diverge from the
/// prefix), and a prefix that fits the summarizer budget in one request.
async fn cache_fork_input(
    ui: &mut UiContext<'_>,
    cut_idx: usize,
    keep_recent_tool_results: usize,
    input_token_budget: u64,
    reasoning_enabled: bool,
) -> Option<(crate::provider::AnyAgent, Vec<rig::completion::Message>)> {
    let history = match crate::agent::runner::cache_fork_history_checked(
        ui.session,
        cut_idx,
        keep_recent_tool_results,
        input_token_budget,
    ) {
        Ok(history) => history,
        Err(reason) => {
            tracing::debug!("compaction cache fork skipped: {reason}");
            return None;
        }
    };
    let agent = ui
        .agent_build_ctx()
        .rebuild_agent(&ui.session.model, reasoning_enabled)
        .await;
    if let Some(reason) =
        crate::agent::runner::cache_fork_route_skip(true, false, agent.supports_cache_fork())
    {
        tracing::debug!("compaction cache fork skipped: {reason}");
        return None;
    }
    tracing::debug!("compaction cache fork taken");
    Some((agent, history))
}

/// As [`compact_session_with`], re-attaching the newest file windows read in
/// the compacted prefix within `restore_read_tokens` (mini-agent-xzt6g). A thin
/// test shim over the shared driver; usage is returned, not charged.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn compact_session_with_restoring<S, F>(
    session: &mut Session,
    cut_idx: usize,
    input_token_budget: u64,
    response_token_budget: u64,
    restore_read_tokens: u64,
    summarize: S,
    stage_summary: impl FnOnce(&str, usize),
) -> anyhow::Result<(usize, u64, crate::event::UsageDelta)>
where
    S: FnOnce(String, Vec<crate::session::SessionMessage>, Option<String>, u64, u64) -> F,
    F: std::future::Future<Output = anyhow::Result<crate::provider::CompactionOutput>>,
{
    let pre_compact_sent = std::sync::atomic::AtomicBool::new(false);
    let mut observer = crate::session::compaction_run::StageObserver::new(stage_summary);
    let compacted = crate::session::compaction_run::run(
        session,
        crate::session::compaction_run::Plan {
            cut_idx,
            input_token_budget,
            response_token_budget,
            restore_read_tokens,
            auto: false,
            instructions: None,
            fork_keep_recent_tool_results: None,
            pre_compact_sent: &pre_compact_sent,
            snap: None,
        },
        &mut observer,
        |request| {
            summarize(
                request.model,
                request.messages,
                request.previous_summary,
                request.input_token_budget,
                request.response_token_budget,
            )
        },
    )
    .await?;
    Ok((
        compacted.first_kept_index,
        compacted.tokens_before,
        compacted.usage,
    ))
}

pub(crate) fn is_readonly_diagnostic(text: &str) -> bool {
    matches!(
        split_command(text).first().copied(),
        Some("/context" | "/cost" | "/doctor" | "/skills")
    )
}

/// Exact read-only operator syntax; arguments that mutate route/session never
/// enter this path just because their command has a query form.
pub(crate) fn is_readonly_view(text: &str) -> bool {
    if config::is_browse(text) {
        return true;
    }
    matches!(
        split_command(text).as_slice(),
        ["/help"]
            | ["/help", "keys"]
            | ["/keys"]
            | ["/top"]
            | ["/bottom"]
            | ["/sandbox"]
            | ["/model"]
            | ["/sessions"]
            | ["/sessions", "--all"]
    )
}

pub(crate) fn is_tasks_control(text: &str) -> bool {
    cfg!(feature = "subagents") && split_command(text).first().copied() == Some("/tasks")
}

/// Every `/cron` verb only edits the schedule store (a fire waits for idle),
/// so all of them are safe while a run is active.
pub(crate) fn is_cron_control(text: &str) -> bool {
    split_command(text).first().copied() == Some("/cron")
}

pub(crate) fn is_jobs_control(text: &str) -> bool {
    matches!(split_command(text).as_slice(), ["/jobs"])
        || matches!(split_command(text).as_slice(), ["/jobs", "stop", id] if !id.contains(char::is_whitespace))
}

/// Input preferences never settle history, rebuild an agent or warm a model
/// list, including their invalid syntax/usage responses.
pub(crate) fn is_input_control(text: &str) -> bool {
    matches!(split_command(text).first().copied(), Some("/keys" | "/vim"))
}

/// Split a slash command into at most three fields: the command, its first
/// argument and the rest of the line. Runs of whitespace separate fields, so
/// `/cmd  arg` never yields an empty argument; the rest keeps its inner
/// spacing for commands that take free text.
pub(crate) fn split_command(text: &str) -> SmallVec<[&str; 3]> {
    let mut parts = SmallVec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        if parts.len() == 2 {
            parts.push(rest);
            break;
        }
        match rest.split_once(char::is_whitespace) {
            Some((field, tail)) => {
                parts.push(field);
                rest = tail.trim_start();
            }
            None => {
                parts.push(rest);
                break;
            }
        }
    }
    if parts.is_empty() {
        parts.push("");
    }
    parts
}

/// Split command arguments like a shell: whitespace separates them, and
/// single or double quotes keep spaces inside one argument. Outside Windows a
/// backslash escapes a following space, quote or backslash; on Windows it is
/// literal so paths keep their separators.
pub(crate) fn split_args(text: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_arg = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => {
                quote = Some(c);
                in_arg = true;
            }
            (Some('"') | None, '\\')
                if !cfg!(windows)
                    && chars.peek().is_some_and(|next| {
                        next.is_whitespace() || matches!(next, '"' | '\'' | '\\')
                    }) =>
            {
                current.extend(chars.next());
                in_arg = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_arg {
                    args.push(std::mem::take(&mut current));
                    in_arg = false;
                }
            }
            (_, c) => {
                current.push(c);
                in_arg = true;
            }
        }
    }
    if let Some(q) = quote {
        return Err(format!("unclosed {q} quote"));
    }
    if in_arg {
        args.push(current);
    }
    Ok(args)
}

/// Commands whose arguments are paths, split with [`split_args`] so several
/// paths and quoted paths with spaces work.
fn takes_path_args(command: &str) -> bool {
    matches!(command, "/add" | "/drop" | "/export" | "/import")
}

/// Commands `providers::handle` owns (apart from `/models-add`, which needs
/// its own split). Subagent model commands are routed in every build so a
/// build without the feature can say so instead of doing nothing.
pub(crate) fn routes_to_providers(command: &str) -> bool {
    matches!(
        command,
        "/provider" | "/model" | "/models" | "/login" | "/logout"
    ) || providers::subagent_model_command(command).is_some()
}

#[allow(clippy::too_many_arguments)]
/// Run a synchronous listing command that prints many lines, painting the
/// chat once for all of them instead of once per line. Only for handlers
/// that never await and never write to the terminal themselves.
fn in_one_frame<'a, T>(
    ctx: &mut SlashCtx<'a>,
    run: impl FnOnce(&mut SlashCtx<'a>) -> T,
) -> anyhow::Result<T> {
    ctx.renderer.begin_frame();
    let value = run(ctx);
    ctx.renderer.end_frame()?;
    Ok(value)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_slash(
    text: &str,
    selected_session: Option<Box<Session>>,
    renderer: &mut Renderer,
    input: &mut InputEditor,
    run: &mut AgentRunState,
    ui: &mut UiContext<'_>,
    slash: &mut SlashState,
    _chain: &mut ChainState,
    terminal_guard: &mut TerminalGuard,
    cron_store: &mut crate::ui::cron::CronStore,
) -> anyhow::Result<()> {
    // A command name learned in another tool (/resume, /status, ...) runs its
    // mini-agent equivalent unless a custom command already owns the name.
    let alias_text = aliases::rewrite(text).filter(|_| {
        let name = split_command(text)[0].trim_start_matches('/');
        !crate::context::commands::load_cached(&mut slash.custom_commands, &ui.workspace)
            .is_some_and(|commands| commands.contains_key(name))
    });
    let text = alias_text.as_deref().unwrap_or(text);
    let parts = split_command(text);
    let path_args: Vec<String> = if takes_path_args(parts[0]) {
        let rest = text.trim().strip_prefix(parts[0]).unwrap_or("");
        match split_args(rest) {
            Ok(args) => std::iter::once(parts[0].to_string()).chain(args).collect(),
            Err(error) => {
                write_error(renderer, format!("{}: {error}", parts[0]));
                return Ok(());
            }
        }
    } else {
        Vec::new()
    };
    let path_parts: Vec<&str> = path_args.iter().map(String::as_str).collect();
    let mut ctx = SlashCtx {
        prebuild_invalidated: &ui.prebuild_invalidated,
        agent: &mut run.agent,
        client: &mut ui.client,
        renderer,
        session: ui.session,
        cli: ui.cli,
        cfg: ui.cfg,
        context: ui.context,
        workspace: &ui.workspace,
        custom_commands: &mut slash.custom_commands,
        show_reasoning: &mut slash.show_reasoning,
        reasoning_enabled: &mut slash.reasoning_enabled,
        is_running: &mut run.is_running,
        input,
        permission: &ui.permission,
        ask_tx: &ui.ask_tx,
        todo_tools_enabled: &mut slash.todo_tools_enabled,
        sandbox: &mut ui.sandbox,
        #[cfg(feature = "skills")]
        skill_services: &ui.skill_services,
        terminal_guard,
        #[cfg(feature = "mcp")]
        mcp_manager: ui.mcp_manager.as_ref(),
    };

    if let Some(session) = selected_session {
        return crate::startup::heap_future(|| {
            session::resume_selected_session(*session, &mut ctx)
        })
        .await;
    }

    match parts[0] {
        "/config" => crate::startup::heap_future(|| config::handle(text, &mut ctx)).await,
        "/diff" | "/commit" | "/pr" => {
            #[cfg(feature = "git-worktree")]
            {
                Err(git::DeferredCommand(text.to_owned()).into())
            }
            #[cfg(not(feature = "git-worktree"))]
            {
                write_error(ctx.renderer, feature_missing("git command", "git-worktree"));
                Ok(())
            }
        }
        "/models-add" => {
            let model_parts: SmallVec<[&str; 6]> = text.split_whitespace().collect();
            providers::handle(&model_parts, &mut ctx).await
        }
        command if routes_to_providers(command) => providers::handle(&parts, &mut ctx).await,
        "/prompt" | "/agent" | "/theme" | "/regen-prompts" | "/regen-themes" | "/reload" => {
            content::handle(&parts, &mut ctx).await
        }
        "/cost" | "/reasoning" | "/thinking" | "/mode" | "/permissions" | "/sandbox"
        | "/add-dir" | "/toggle" | "/mcp" | "/editsys" | "/advisor" | "/keys" | "/vim" | "/top"
        | "/bottom" => settings::handle(&parts, &mut ctx).await,
        "/sessions" | "/fork" | "/rename" | "/clear" | "/new" | "/undo" | "/redo" | "/rewind"
        | "/retry" | "/copy" | "/quit" | "/exit" | "/history" => {
            crate::startup::heap_future(|| session::handle(&parts, &mut ctx)).await
        }
        #[cfg(feature = "export")]
        "/export" | "/import" if path_parts.len() > 2 => {
            write_error(
                ctx.renderer,
                format!(
                    "{} takes one path; quote a path that contains spaces",
                    parts[0]
                ),
            );
            Ok(())
        }
        #[cfg(feature = "export")]
        "/export" | "/import" => {
            crate::startup::heap_future(|| session::handle(&path_parts, &mut ctx)).await
        }
        #[cfg(feature = "export")]
        "/share" | "/unshare" => {
            crate::startup::heap_future(|| session::handle(&parts, &mut ctx)).await
        }
        "/context" => crate::startup::heap_future(|| context::handle(&parts, &mut ctx)).await,
        "/doctor" => in_one_frame(&mut ctx, |ctx| doctor::handle(&parts, ctx))?,
        "/plugins" => {
            in_one_frame(&mut ctx, |ctx| plugins::handle(&parts, ctx))?;
            Ok(())
        }
        "/feedback" => feedback::handle_feedback(&parts, &mut ctx).await,
        "/release-notes" => in_one_frame(&mut ctx, |ctx| {
            feedback::handle_release_notes(&parts, ctx);
            Ok(())
        })?,
        "/jobs" => in_one_frame(&mut ctx, |ctx| jobs::handle(&parts, ctx))?,
        "/notices" => in_one_frame(&mut ctx, |ctx| {
            let notices = ctx.renderer.recent_notices();
            if notices.is_empty() {
                write_ok(ctx.renderer, "no recent notices");
            }
            for notice in notices {
                write_ok(ctx.renderer, notice);
            }
        }),
        #[cfg(feature = "subagents")]
        "/tasks" => in_one_frame(&mut ctx, |ctx| tasks::handle(&parts, ctx))?,
        "/help" => in_one_frame(&mut ctx, |ctx| help::handle(&parts, ctx)),
        "/welcome" | "/tutorial" => {
            in_one_frame(&mut ctx, |ctx| help::handle_welcome(ctx.renderer))
        }
        "/tutor" => help::handle_tutor(ctx.renderer, ctx.terminal_guard),
        "/add" | "/drop" => add::handle(&path_parts, &mut ctx).await,
        "/drop-all" => add::handle(&parts, &mut ctx).await,
        "/init" => init::handle(&parts, &mut ctx).await,
        "/review" => review::handle(&parts, &mut ctx).await,
        // `/memory write <target> <content>` and `/memory read daily <date>`
        // need more than the three fields the generic split above yields.
        "/memory" => memory::handle(&memory::split_command(text), &mut ctx).await,
        "/cron" => {
            let budget_capped = ctx.cli.has_spend_ceiling(ctx.cfg)?;
            cron::handle(
                &parts,
                cron_store,
                ctx.renderer,
                ctx.cfg.resolve_cron_max_fires(),
                budget_capped,
                tokio::time::Instant::now(),
            );
            // The generic settlement (or the running turn's end) saves it.
            ctx.session.cron_schedule =
                cron_store.export(tokio::time::Instant::now(), jiff::Timestamp::now());
            Ok(())
        }
        "/loop" => {
            features::handle(&parts, &mut ctx).await?;
            #[cfg(feature = "loop")]
            if parts.get(1) == Some(&"stop")
                && crate::ui::event_handler::retire_goal_verification_after_control(run, ui.session)
            {
                write_result(renderer, "loop: verification stopped");
            }
            Ok(())
        }
        "/compress" | "/compact" | "/worktree" | "/wt-merge" | "/wt-exit" | "/wt-discard" => {
            features::handle(&parts, &mut ctx).await
        }
        #[cfg(feature = "hooks")]
        "/hooks" => hooks::handle(&parts, &mut ctx).await,
        #[cfg(feature = "goal")]
        "/goal" => {
            // The body keeps its line breaks so a `done when:` block survives
            // the three-way split above.
            let body = text.trim().strip_prefix("/goal").unwrap_or("").trim();
            goal::handle_goal(&parts, body, &mut ctx).await;
            // A pause (or clear) while the round's claim is being verified
            // stops the check and the judge rather than letting them finish
            // for a result that would only be set aside.
            if crate::ui::event_handler::retire_goal_verification_after_control(run, ui.session) {
                write_result(renderer, "goal: verification stopped");
            }
            Ok(())
        }
        #[cfg(not(feature = "goal"))]
        "/goal" => {
            write_error(ctx.renderer, feature_missing("/goal", "goal"));
            Ok(())
        }
        _ => {
            if let Some(name) = parts[0].strip_prefix('/')
                && let Some(template) =
                    crate::context::commands::load_cached(ctx.custom_commands, ctx.workspace)
                        .and_then(|commands| commands.get(name).cloned())
            {
                let arguments = text
                    .trim_start()
                    .strip_prefix(parts[0])
                    .unwrap_or("")
                    .trim_start()
                    .to_string();
                return Err(crate::context::commands::DeferredCustomCommand {
                    template,
                    arguments,
                }
                .into());
            }
            if let Some(hint) = aliases::hint(parts[0]) {
                write_result(ctx.renderer, hint);
                return Ok(());
            }
            let custom_names: Vec<String> =
                crate::context::commands::load_cached(ctx.custom_commands, ctx.workspace)
                    .map(|commands| commands.keys().cloned().collect())
                    .unwrap_or_default();
            let suggestions = aliases::suggest(
                parts[0],
                crate::ui::pickers::list::suggestion_candidates(),
                custom_names.iter().map(String::as_str),
            );
            let did_you_mean = if suggestions.is_empty() {
                String::new()
            } else {
                format!("; did you mean {}?", suggestions.join(", "))
            };
            write_error(
                ctx.renderer,
                format!("unknown command: {} (try /help{did_you_mean})", parts[0]),
            );
            Ok(())
        }
    }
}

/// The one message for a command whose Cargo feature is not compiled in.
#[cfg(any(
    test,
    not(feature = "advisor"),
    not(feature = "mcp"),
    not(feature = "loop"),
    not(feature = "git-worktree"),
    not(feature = "memory"),
    not(feature = "goal")
))]
pub(crate) fn feature_missing(command: &str, feature: &str) -> String {
    format!(
        "{command} requires the '{feature}' feature: cargo install --path . --features {feature}"
    )
}

#[cfg(test)]
mod feature_missing_tests {
    #[test]
    fn names_the_install_command_never_cargo_build() {
        let message = super::feature_missing("/loop", "loop");
        assert_eq!(
            message,
            "/loop requires the 'loop' feature: cargo install --path . --features loop"
        );
        assert!(!message.contains("cargo build"));
    }
}

/// A slash command that finishes in the app loop (it needs the runner, the
/// terminal or the event thread), signalled through `Err` and downcast once in
/// `App::handle_slash_result`.
#[derive(Debug)]
pub(crate) enum DeferredSlash {
    /// `/compact [instructions]`.
    Compress(Option<String>),
    /// `/init`: the prompt that creates AGENTS.md.
    Init(String),
    /// `/review`: the prompt to run as an internal turn.
    Review(String),
    /// `/memory editor`: the file to open.
    #[cfg(feature = "memory")]
    Editor(std::path::PathBuf),
    /// `/mcp login <server>`: the OAuth login runs as a background task.
    #[cfg(feature = "mcp")]
    McpLogin(String),
}

impl std::fmt::Display for DeferredSlash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Compress(_) => "deferred slash action: compact",
            Self::Init(_) => "deferred slash action: init",
            Self::Review(_) => "deferred slash action: review",
            #[cfg(feature = "memory")]
            Self::Editor(_) => "deferred slash action: editor",
            #[cfg(feature = "mcp")]
            Self::McpLogin(_) => "deferred slash action: mcp login",
        })
    }
}

impl std::error::Error for DeferredSlash {}

#[cfg(test)]
mod argument_split_tests {
    use super::{split_args, split_command, takes_path_args};

    #[test]
    fn command_split_collapses_whitespace_and_keeps_the_rest() {
        assert_eq!(split_command("/help").as_slice(), ["/help"]);
        assert_eq!(
            split_command("  /model   gpt  ").as_slice(),
            ["/model", "gpt"]
        );
        assert_eq!(
            split_command("/rename  my   new name").as_slice(),
            ["/rename", "my", "new name"]
        );
        assert_eq!(
            split_command("/toggle\ttodo off").as_slice(),
            ["/toggle", "todo", "off"]
        );
        assert_eq!(split_command("").as_slice(), [""]);
    }

    #[test]
    fn path_arguments_split_like_a_shell() {
        assert_eq!(split_args(" a.rs  b.rs ").unwrap(), ["a.rs", "b.rs"]);
        assert_eq!(
            split_args(r#""my file.rs" 'other one.md' c"#).unwrap(),
            ["my file.rs", "other one.md", "c"]
        );
        assert_eq!(split_args("''").unwrap(), [""]);
        assert!(split_args("").unwrap().is_empty());
        assert!(split_args("\"open").is_err());
        #[cfg(not(windows))]
        assert_eq!(split_args(r"my\ file.rs").unwrap(), ["my file.rs"]);
        #[cfg(windows)]
        assert_eq!(split_args(r"C:\dir\f.rs").unwrap(), [r"C:\dir\f.rs"]);
        for command in ["/add", "/drop", "/export", "/import"] {
            assert!(takes_path_args(command));
        }
        assert!(!takes_path_args("/rename"));
    }
}

#[cfg(test)]
mod compaction_budget_tests {
    use super::{
        TuiCompactionGate, compact_session_with, plan_tui_compaction, summarizer_input_budget,
    };
    use crate::session::{MessageRole, Session};

    fn output(summary: &str, messages_included: usize) -> crate::provider::CompactionOutput {
        crate::provider::CompactionOutput {
            summary_byte_budget: 16 * 1024,
            summary: summary.to_string(),
            messages_included,
            usage: crate::event::UsageDelta::default(),
        }
    }

    #[test]
    fn known_exhausted_window_does_not_use_unknown_window_fallback() {
        assert_eq!(summarizer_input_budget(8_000, 8_000), 0);
        assert_eq!(summarizer_input_budget(0, 0), 128_000);
    }

    fn over_budget_session() -> Session {
        let mut session = Session::new("openai", "model", 100, "");
        session.overhead_tokens = 50;
        session.add_message(MessageRole::User, &"a".repeat(80));
        session.add_message(MessageRole::Assistant, &"b".repeat(80));
        session.add_message(MessageRole::User, &"c".repeat(16));
        session
    }

    const MAX_TOKENS: u64 = 80;
    // Below the ~4-token estimate of the 16-char tail so exactly two messages are cut.
    const KEEP_RECENT: u64 = 3;
    const KEEP_RECENT_TOOL_RESULTS: usize = crate::session::DEFAULT_KEEP_RECENT_TOOL_RESULTS;

    #[tokio::test]
    async fn tui_compaction_drains_whole_cut_and_second_pass_is_a_noop() {
        let mut session = over_budget_session();
        let tokens_before_expected =
            session.messages[0].estimated_tokens + session.messages[1].estimated_tokens;
        assert_eq!(
            plan_tui_compaction(
                &session,
                true,
                false,
                MAX_TOKENS,
                KEEP_RECENT,
                KEEP_RECENT_TOOL_RESULTS,
            ),
            TuiCompactionGate::Cut(2)
        );

        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = calls.clone();
        let staged = std::cell::RefCell::new(None);
        let (first_kept_index, tokens_before, _) = compact_session_with(
            &mut session,
            2,
            80,
            20,
            |model, messages, previous_summary, input_budget, response_budget| async move {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                assert_eq!(model, "model");
                assert_eq!(messages.len(), 2);
                assert!(previous_summary.is_none());
                assert_eq!(input_budget, 80);
                assert_eq!(response_budget, 20);
                Ok(output("TUI_SUMMARY", 2))
            },
            |summary, first_kept_index| {
                *staged.borrow_mut() = Some((summary.to_string(), first_kept_index));
            },
        )
        .await
        .unwrap();

        assert_eq!(first_kept_index, 2);
        assert_eq!(tokens_before, tokens_before_expected);
        assert_eq!(
            staged.into_inner(),
            Some(("TUI_SUMMARY".to_string(), 2)),
            "memory staging must receive the drained prefix length"
        );
        // Three messages minus the two-message cut plus the summary.
        assert_eq!(session.messages.len(), 2);
        assert_eq!(session.messages[0].role, MessageRole::System);
        assert_eq!(session.messages[0].content, "TUI_SUMMARY");
        assert_eq!(session.messages[1].content, "c".repeat(16));
        assert_eq!(session.compactions.len(), 1);
        assert_eq!(session.compactions[0].summarized_count, 2);

        // Between-turn auto-compaction must not fire again now that the
        // session fits: the gate short-circuits before any summarizer call.
        assert_eq!(
            plan_tui_compaction(
                &session,
                true,
                false,
                MAX_TOKENS,
                KEEP_RECENT,
                KEEP_RECENT_TOOL_RESULTS,
            ),
            TuiCompactionGate::WithinBudget
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn tui_compaction_with_partial_coverage_keeps_unsummarized_messages() {
        let mut session = over_budget_session();
        let (first_kept_index, tokens_before, _) = compact_session_with(
            &mut session,
            2,
            80,
            20,
            |_, messages, _, _, _| async move {
                assert_eq!(messages.len(), 2);
                Ok(output("PARTIAL", 1))
            },
            |_, _| {},
        )
        .await
        .unwrap();

        assert_eq!(first_kept_index, 1);
        assert_eq!(
            tokens_before,
            Session::estimate_tokens(&"a".repeat(80)),
            "tokens_before must cover only the drained prefix"
        );
        assert_eq!(session.messages.len(), 3);
        assert_eq!(session.messages[0].content, "PARTIAL");
        assert_eq!(session.messages[1].content, "b".repeat(80));
        assert_eq!(session.messages[2].content, "c".repeat(16));
    }

    #[tokio::test]
    async fn tui_compaction_rejects_a_summary_that_covers_nothing() {
        let mut session = over_budget_session();
        let error = compact_session_with(
            &mut session,
            2,
            80,
            20,
            |_, _, _, _, _| async move { Ok(output("EMPTY", 0)) },
            |_, _| panic!("nothing must be staged when nothing is drained"),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("nothing to drain"));
        assert_eq!(session.messages.len(), 3);
        assert!(session.compactions.is_empty());
    }

    #[tokio::test]
    async fn compaction_summarizer_sees_retained_results_and_their_calls() {
        let mut session = Session::new("openai", "model", 10_000, "");
        for index in 0..2 {
            let id = format!("call-{index}");
            session.add_tool_call_with_id(
                &id,
                "read",
                &serde_json::json!({"path": format!("file-{index}")}),
            );
            session.add_tool_result_with_id(&id, "read", &format!("full-output-{index}"));
        }

        compact_session_with(
            &mut session,
            4,
            9_000,
            1_000,
            |_, messages, _, _, _| async move {
                assert_eq!(messages.len(), 4, "tool calls must not be dropped");
                assert_eq!(messages[0].role, MessageRole::ToolCall);
                assert_eq!(messages[2].role, MessageRole::ToolCall);
                assert!(messages[1].content.contains("full-output-0"));
                assert!(messages[3].content.contains("full-output-1"));
                Ok(output("UNPRUNED_SUMMARY", 4))
            },
            |_, _| {},
        )
        .await
        .unwrap();

        assert!(session.messages[0].content.starts_with("UNPRUNED_SUMMARY"));
        assert!(session.messages[0].content.contains("file-0"));
        assert!(session.messages[0].content.contains("file-1"));
    }

    #[test]
    fn manual_compress_skips_the_budget_gate_but_respects_keep_recent() {
        let mut session = Session::new("openai", "model", 100_000, "");
        session.add_message(MessageRole::User, "old");
        session.add_message(MessageRole::Assistant, "recent");
        assert_eq!(
            plan_tui_compaction(&session, true, false, 99_000, 1, KEEP_RECENT_TOOL_RESULTS),
            TuiCompactionGate::WithinBudget
        );
        assert_eq!(
            plan_tui_compaction(&session, false, false, 99_000, 1, KEEP_RECENT_TOOL_RESULTS),
            TuiCompactionGate::Cut(1)
        );
        assert_eq!(
            plan_tui_compaction(
                &session,
                false,
                false,
                99_000,
                1_000,
                KEEP_RECENT_TOOL_RESULTS,
            ),
            TuiCompactionGate::NothingToSummarize
        );
    }

    /// mini-agent-xorxl.6: actionable byte pressure at low token pressure must
    /// pass the automatic gate, which used to answer `WithinBudget`.
    #[test]
    fn auto_gate_honours_byte_pressure_below_the_token_budget() {
        let mut session = Session::new("openai", "model", 100_000, "");
        session.add_message(MessageRole::User, "old");
        session.add_message(MessageRole::Assistant, "older reply");
        session.add_message(MessageRole::User, "recent");
        assert_eq!(
            plan_tui_compaction(&session, true, false, 99_000, 1, KEEP_RECENT_TOOL_RESULTS),
            TuiCompactionGate::WithinBudget,
            "no pressure of either kind stays a no-op"
        );
        assert!(matches!(
            plan_tui_compaction(&session, true, true, 99_000, 1, KEEP_RECENT_TOOL_RESULTS),
            TuiCompactionGate::Cut(_)
        ));
    }
}
