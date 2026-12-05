#[cfg(all(test, feature = "subagents"))]
pub(crate) use app::drive_native_background_fixture;
#[cfg(all(test, feature = "agent-skills"))]
pub(crate) use app::drive_native_instruction_fixture;
#[cfg(all(test, feature = "hooks", feature = "agent-skills"))]
pub(crate) use app::drive_native_stale_session_end_fixture;
#[cfg(test)]
pub(crate) use app::{
    drive_native_effort_fixture, drive_native_fixture_turn, drive_native_fixture_turns,
    drive_native_script, drive_native_steer_fixture, drive_native_title_fixture,
};
mod app;
#[cfg(feature = "multimodal")]
mod clipboard_image;
#[cfg_attr(windows, allow(dead_code))]
mod clipboard_route;
#[cfg(test)]
pub(crate) use app::retire_scoped_task;
#[cfg(all(test, feature = "git-worktree"))]
pub(crate) use app::retire_workspace_owners_and_complete_merge;
#[cfg(test)]
pub(crate) use app::{ClipboardShortcut, clipboard_shortcut};
#[cfg(test)]
pub(crate) use app::{InterruptTarget, interrupt_target};
pub(crate) mod cron;
pub(crate) mod event_handler;
pub(crate) mod events;
pub(crate) mod feed;
mod git_poll;
pub(crate) mod highlight;
pub(crate) mod input;
pub(crate) mod markdown;
#[cfg(feature = "mcp")]
mod mcp_admin;
mod permission_handler;
pub(crate) mod pickers;
mod plan;
pub(crate) mod prebuild;
mod question_handler;
pub(crate) mod renderer;
pub(crate) mod slash;
pub(crate) mod state;
pub(crate) mod statusline;
pub(crate) mod statusline_command;
pub(crate) mod terminal;
pub(crate) mod tool_output;
pub(crate) mod utils;

use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event;
use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use crossterm::style::Color;
use tokio::sync::mpsc;

#[cfg(feature = "mcp")]
use crate::config::Config;
use crate::context::ContextFiles;
use crate::event::UserEvent;
#[cfg(feature = "mcp")]
use crate::extras::mcp::McpClientManager;
use crate::permission::SecurityMode;
use crate::permission::ask::AskReceiver;
use crate::permission::checker::PermCheck;
use crate::provider::AnyAgent;
use crate::session::{MessageRole, Session};
use crate::ui::event_handler::ensure_agent;
#[cfg(feature = "advisor")]
use crate::ui::events::sanitize_output;
use crate::ui::input::InputEditor;
use crate::ui::renderer::Renderer;
use crate::ui::state::{
    AgentRunState, BtwStats, ChainState, PendingMainTurn, SlashState, UiContext,
};

/// What [`apply_prompt_mode`] did with the prompt's `%%mode=` directive, so
/// callers can report the change without re-parsing the prompt.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum PromptModeOutcome {
    /// No directive, an unrecognized mode name, a directive that would raise
    /// the mode above the user's own selection, or no permission checker.
    None,
    /// `%%mode=last_user_mode`: the user-selected mode was restored.
    RestoredUserMode,
    /// `%%mode=<mode>`: the given security mode was applied.
    Applied(SecurityMode),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MainAgentOutcome {
    pub(crate) default_prompt: Option<String>,
    pub(crate) prompt_applied: bool,
    pub(crate) prompt_mode: PromptModeOutcome,
}

/// Select a persona for the main loop. If its frontmatter names a prompt mode,
/// activate that mode through the normal prompt path while keeping the
/// explicit persona authoritative over a conflicting `%%agent=` directive.
pub(crate) fn apply_main_agent(
    name: &str,
    context: &mut ContextFiles,
    permission: &Option<PermCheck>,
) -> Option<MainAgentOutcome> {
    let default_prompt = context.activate_agent(name)?;
    let (prompt_applied, prompt_mode) = match default_prompt.as_deref() {
        Some(prompt) if context.prompts.contains_key(prompt) => {
            let outcome = apply_prompt_mode(prompt, context, permission);
            context.current_agent_name = Some(name.to_string());
            context.current_agent_explicit = true;
            (true, outcome)
        }
        _ => (false, PromptModeOutcome::None),
    };
    Some(MainAgentOutcome {
        default_prompt,
        prompt_applied,
        prompt_mode,
    })
}

/// Select prompt `name` as the current prompt, compose its optional
/// `%%agent=` persona, and apply its optional `%%mode=` directive to the
/// permission checker. Header directives are stripped from the stored prompt
/// content. Unknown prompt names are a no-op.
pub(crate) fn apply_prompt_mode(
    name: &str,
    context: &mut ContextFiles,
    permission: &Option<PermCheck>,
) -> PromptModeOutcome {
    let Some(mode_directive) = context.activate_prompt(name) else {
        return PromptModeOutcome::None;
    };
    arm_prompt_grant(name, context, permission);
    apply_mode_directive(mode_directive.as_deref(), permission)
}

/// Arm the scoped grant requested by an embedded prompt's `%%grant=`
/// directive, or clear a previous prompt's offer. Nothing is granted here:
/// the permission prompt offers it to the user once, on the workflow's first
/// matching request.
pub(crate) fn arm_prompt_grant(name: &str, context: &ContextFiles, permission: &Option<PermCheck>) {
    let Some(perm) = permission else {
        return;
    };
    let offer = crate::paths::process_paths_ref().ok().and_then(|paths| {
        crate::context::prompts::prompt_grant_offer(&context.prompts, name, paths)
    });
    perm.lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_prompt_grant_offer(offer);
}

/// Apply an already-parsed `%%mode=` directive to the permission checker.
pub(crate) fn apply_mode_directive(
    mode_directive: Option<&str>,
    permission: &Option<PermCheck>,
) -> PromptModeOutcome {
    let (Some(mode_str), Some(perm)) = (mode_directive, permission) else {
        return PromptModeOutcome::None;
    };
    let mut guard = perm.lock().unwrap_or_else(|e| e.into_inner());
    if mode_str == "last_user_mode" {
        guard.restore_user_mode();
        PromptModeOutcome::RestoredUserMode
    } else if let Some(mode) = SecurityMode::from_str(mode_str) {
        // Downgrade-only: the checker refuses any directive that would widen
        // the user's CLI/config/`/mode` selection.
        if guard.set_prompt_mode(mode) {
            PromptModeOutcome::Applied(mode)
        } else {
            PromptModeOutcome::None
        }
    } else {
        PromptModeOutcome::None
    }
}

/// Re-apply the current prompt's `%%mode=` directive after a context reload
/// (which restores the raw, unstripped prompt content from disk).
#[cfg(feature = "git-worktree")]
pub(crate) fn apply_current_prompt_mode(
    context: &mut ContextFiles,
    permission: &Option<PermCheck>,
) {
    let Some(name) = context.current_prompt_name.clone() else {
        return;
    };
    let explicit_agent = context
        .current_agent_explicit
        .then(|| context.current_agent_name.clone());
    let mode_directive = context.activate_prompt(&name).flatten();
    arm_prompt_grant(&name, context, permission);
    if let Some(agent) = explicit_agent {
        context.current_agent_name =
            agent.filter(|name| context.agent_definitions.contains_key(name));
        context.current_agent_explicit = true;
    }
    apply_mode_directive(mode_directive.as_deref(), permission);
}

pub(super) const C_AGENT: Color = Color::White;
pub(super) const C_ERROR: Color = Color::Red;
pub(super) const C_TOOL: Color = Color::Yellow;
pub(super) const C_PERM: Color = Color::Magenta;
pub(super) const C_BTW: Color = Color::Cyan;
#[cfg(feature = "advisor")]
pub(super) const C_HANDOFF: Color = Color::Green;

pub(crate) fn refresh_display(
    renderer: &mut Renderer,
    input: &mut InputEditor,
    ui: &UiContext,
    run: &AgentRunState,
    chain: &ChainState,
    btw: BtwStats,
    cron_label: Option<&str>,
) -> io::Result<()> {
    // The chat and bottom regions go out as one synchronized frame: one
    // write and flush per refresh instead of one per painted row. The frame
    // closes before a picker draws, because pickers write their overlay
    // directly and must land on top of it.
    // A permission, question or chain prompt owns the bottom area and the keys,
    // so an open picker (for a draft that is not on screen) stays undrawn until
    // the prompt closes. Its rows already painted above the prompt are marked
    // for repaint once, when the prompt appears.
    let prompt_open = renderer.permission_prompt.is_some() || renderer.chain_prompt.is_some();
    if prompt_open {
        if !input.picker_hidden && input.picker.as_ref().is_some_and(|p| p.active()) {
            renderer.overlay_painted_above_picker_floor();
            input.picker_hidden = true;
        }
    } else {
        input.picker_hidden = false;
    }
    renderer.frame(|renderer| draw_main_frame(renderer, input, ui, run, chain, btw, cron_label))?;
    if prompt_open {
        return Ok(());
    }
    if let Some(ref mut picker) = input.picker {
        let was_active = picker.active();
        picker.draw_with_renderer(renderer)?;
        if was_active {
            // Drawing the list moved the caret; put it back in the input.
            renderer.restore_bottom_cursor()?;
            // The picker painted over chat rows just above its floor, which
            // the row tracking cannot see; repaint that band next frame so a
            // closing picker never leaves remnants behind.
            renderer.overlay_painted_above_picker_floor();
        }
    }
    Ok(())
}

/// Paint the chat viewport and the bottom region (input and statusline) of one
/// refresh into the renderer's open frame.
fn draw_main_frame(
    renderer: &mut Renderer,
    input: &mut InputEditor,
    ui: &UiContext,
    run: &AgentRunState,
    chain: &ChainState,
    btw: BtwStats,
    cron_label: Option<&str>,
) -> io::Result<()> {
    // Reconcile the input height first so the chat viewport is drawn against
    // the size the input is about to occupy (avoids a stale separator when the
    // input shrinks, or chat text hidden under it when the input grows).
    renderer.sync_input_height(&input.buffer)?;
    input.set_wrap_width(renderer.input_wrap_width());
    if let Some((width, text, rows)) = renderer.input_rows() {
        input.adopt_wrap_rows(width, text, rows);
    }
    renderer.set_activity(if run.is_running && renderer.permission_prompt.is_some() {
        crate::ui::terminal::AgentActivity::WaitingForApproval
    } else if run.is_running {
        crate::ui::terminal::AgentActivity::Working
    } else {
        crate::ui::terminal::AgentActivity::Idle
    })?;
    renderer.render_viewport()?;
    let perm_mode = ui
        .permission
        .as_ref()
        .map(|p| p.lock().unwrap_or_else(|e| e.into_inner()).mode().as_str());
    // `round/max`, plus the status word whenever the goal is not simply
    // running (see `GoalStore::status_label`).
    #[cfg(feature = "goal")]
    let goal_label = ui
        .session
        .goal_store
        .status_label_with(run.is_running || run.pending_goal_gate.is_some());
    let retry_label =
        run.retry_wait
            .as_ref()
            .filter(|_| run.is_running)
            .and_then(|(deadline, reason)| {
                crate::ui::statusline::retry_wait_label(
                    *deadline,
                    reason,
                    std::time::Instant::now(),
                )
            });
    let statusline_ctx = crate::ui::statusline::StatusContext {
        workspace: ui.workspace.root(),
        loop_label: chain.loop_label.as_deref(),
        #[cfg(feature = "goal")]
        goal_label: goal_label.as_deref(),
        #[cfg(not(feature = "goal"))]
        goal_label: None,
        cron_label,
        retry_label: retry_label.as_deref(),
        prompt_name: ui.context.current_prompt_name.as_deref(),
        reasoning_effort: ui
            .session
            .reasoning_controls
            .effort
            .or_else(|| {
                run.agent
                    .as_ref()
                    .and_then(|agent| agent.effective_reasoning().ok())
                    .and_then(|effective| effective.effort)
            })
            .or_else(|| {
                ui.cfg
                    .reasoning
                    .as_ref()
                    .and_then(|reasoning| reasoning.effort)
            })
            .map(|effort| effort.as_wire_str()),
        perm_mode,
        chain_label: chain.label_msg.as_deref(),
        background_jobs: ui.sandbox.running_background_job_count(),
        todos: ui.session.todos.progress(),
        queued_inputs: run.pending_inputs.len(),
        btw_cost: btw.cost,
        btw_in: btw.input,
        btw_out: btw.output,
        sandbox_label: crate::ui::statusline::sandbox_auto_allow_label(
            crate::ui::statusline::sandbox_label(&ui.sandbox),
            ui.permission.as_ref().is_some_and(|permission| {
                permission
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .sandbox_auto_allow()
            }),
        ),
    };
    let base_statusline_key = crate::ui::statusline::cache_key(ui.session, &statusline_ctx);
    let vim_label = input.vim_status_label();
    #[cfg(feature = "multimodal")]
    let image_label = clipboard_image::labels(&ui.session.pending_media);
    #[cfg(not(feature = "multimodal"))]
    let image_label = String::new();
    // The key that stops a running turn (mini-agent-z8nnm). Vim mode keeps Esc
    // for the editor, so it advertises Ctrl+C there.
    let interrupt_hint = if !run.is_running || renderer.permission_prompt.is_some() {
        ""
    } else if input.vim_enabled() {
        "ctrl+c to interrupt"
    } else {
        "esc to interrupt"
    };
    let statusline_key =
        if vim_label.is_empty() && image_label.is_empty() && interrupt_hint.is_empty() {
            base_statusline_key
        } else {
            use std::hash::{Hash, Hasher};
            let mut state = std::collections::hash_map::DefaultHasher::new();
            base_statusline_key.hash(&mut state);
            vim_label.hash(&mut state);
            image_label.hash(&mut state);
            interrupt_hint.hash(&mut state);
            state.finish()
        };
    let statusline = renderer.cached_statusline(statusline_key, || {
        let mut lines = crate::ui::statusline::build(ui.session, &statusline_ctx);
        if !image_label.is_empty() {
            if lines.is_empty() {
                lines.push(Vec::new());
            }
            let line = &mut lines[0];
            line.insert(
                0,
                crate::ui::statusline::StatusSpan::Text {
                    text: format!("{image_label} "),
                    fg: None,
                    bg: None,
                    layout: crate::ui::statusline::SpanLayout::Item {
                        // Above every ordinary item: an attachment that is not
                        // shown gets sent by accident.
                        priority: 255,
                        plain: format!("{image_label} "),
                        compact: None,
                        dynamic_color: false,
                    },
                },
            );
        }
        if !vim_label.is_empty()
            && let Some(line) = lines.first_mut()
        {
            line.insert(
                0,
                crate::ui::statusline::StatusSpan::Text {
                    text: format!("{vim_label} "),
                    fg: None,
                    bg: None,
                    layout: crate::ui::statusline::SpanLayout::Item {
                        // Modal editing without a mode indicator misreads
                        // keystrokes, and the search echo has no other home.
                        priority: 255,
                        plain: format!("{vim_label} "),
                        compact: (!vim_label.contains('/'))
                            .then(|| vim_label.chars().next().map(|c| format!("{c} ")))
                            .flatten(),
                        dynamic_color: false,
                    },
                },
            );
        }
        if !interrupt_hint.is_empty()
            && let Some(line) = lines.first_mut()
        {
            line.push(crate::ui::statusline::StatusSpan::Text {
                text: format!(" {interrupt_hint}"),
                fg: None,
                bg: None,
                layout: crate::ui::statusline::SpanLayout::Item {
                    // Dropped first on a narrow terminal.
                    priority: 1,
                    plain: format!(" {interrupt_hint}"),
                    compact: None,
                    dynamic_color: false,
                },
            });
        }
        lines
    });
    renderer.draw_bottom(
        &input.buffer,
        input.cursor,
        &statusline,
        statusline_key,
        run.is_running,
    )?;
    Ok(())
}

/// Poll cadence of the event thread shortly after input. It bounds how long
/// a pause (editor, pager, teardown), which normally follows a key, waits for
/// the reader to notice it should stop.
const IDLE_POLL: Duration = Duration::from_millis(50);

/// Poll cadence once input has been quiet for [`IDLE_RAMP`]: an idle TUI
/// wakes its reader 4 times a second instead of 20.
const IDLE_POLL_QUIET: Duration = Duration::from_millis(250);

/// How long after the last input the reader keeps the short poll.
const IDLE_RAMP: Duration = Duration::from_secs(1);

/// How far ahead the event thread peeks after an `Enter`/`Ctrl+J` to decide
/// whether it is really a pasted newline, and how long it waits for the next
/// event before declaring a paste burst over. Terminals WITHOUT
/// bracketed-paste support (common on Windows conhost and some SSH/tmux
/// chains) deliver a multi-line paste as a rapid stream of key events whose
/// newlines arrive as `KeyCode::Enter` (`VK_RETURN` on Windows, `\r` on
/// Unix) or `Ctrl+J` (raw `\n` on Unix); without coalescing, each pasted
/// line would be submitted/queued separately or gain literal `j`s (#197).
/// 10 ms is far below the time a human needs to press another key after
/// `Enter`, so genuine submits are unaffected.
const PASTE_BURST_WINDOW: Duration = Duration::from_millis(10);

/// What a plain `Enter` keypress means in the current input stream.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EnterVerdict {
    /// Genuine submit: no burst in progress and no input queued behind it.
    Submit,
    /// Pasted newline: mid-burst, or more input is already queued behind it.
    Newline,
}

/// Whether a key event is a candidate pasted newline: a bare `Enter`
/// (Windows conhost injects `VK_RETURN` records for pasted newlines, and
/// `\r` maps to `Enter` on Unix), or `Ctrl+J` — which is how crossterm
/// reports a raw pasted `\n` byte on Unix in raw mode (crossterm issue
/// #371). `Enter`/`j` with any other modifier combo is a deliberate key
/// combination and passes through untouched.
pub(crate) fn is_paste_newline_key(code: KeyCode, modifiers: KeyModifiers) -> bool {
    (code == KeyCode::Enter && modifiers == KeyModifiers::NONE)
        || (code == KeyCode::Char('j') && modifiers == KeyModifiers::CONTROL)
}

/// Paste-burst state for terminals without bracketed paste. A burst starts
/// when a paste-newline key (see [`is_paste_newline_key`]) has more input
/// queued right behind it, and ends once the input stream goes quiet for
/// [`PASTE_BURST_WINDOW`]. While a burst is active every such key is a pasted
/// newline, never a submit (and never a literal `j`) — so a multi-line paste
/// lands in the input buffer whole instead of submitting line by line (#197).
/// Pure state machine so it can be unit-tested without a terminal.
#[derive(Default)]
pub(crate) struct PasteBurst {
    active: bool,
    /// When the reader last received any input event.
    last_input: Option<Instant>,
    /// When the reader last received a key press.
    last_key: Option<Instant>,
}

impl PasteBurst {
    /// Poll timeout for the next event: short while a burst is alive so its
    /// end is detected quickly, idle cadence otherwise.
    pub(crate) fn wait_timeout(&self) -> Duration {
        self.wait_timeout_at(Instant::now())
    }

    /// [`Self::wait_timeout`] at `now`: the burst window, the short idle poll
    /// right after input, or the quiet poll once input has stopped.
    pub(crate) fn wait_timeout_at(&self, now: Instant) -> Duration {
        if self.active {
            PASTE_BURST_WINDOW
        } else if self
            .last_input
            .is_some_and(|last| now.saturating_duration_since(last) < IDLE_RAMP)
        {
            IDLE_POLL
        } else {
            IDLE_POLL_QUIET
        }
    }

    /// Record an input event read at `now` (after classifying it).
    pub(crate) fn on_input(&mut self, now: Instant, key_press: bool) {
        self.last_input = Some(now);
        if key_press {
            self.last_key = Some(now);
        }
    }

    /// How long to peek after a plain `Enter` read at `now` for more input
    /// behind it. Without bracketed paste a pasted line arrives as a stream
    /// of keys microseconds apart, so the full [`PASTE_BURST_WINDOW`] is
    /// waited only when the previous key came that recently; a typed submit
    /// (or a terminal with bracketed paste, where pasted text never arrives
    /// as keys) only checks input that is already queued, adding no delay.
    pub(crate) fn enter_peek_window(&self, now: Instant) -> Duration {
        if self
            .last_key
            .is_some_and(|last| now.saturating_duration_since(last) < PASTE_BURST_WINDOW)
        {
            PASTE_BURST_WINDOW
        } else {
            Duration::ZERO
        }
    }

    /// No event arrived within the window: any burst in progress is over.
    pub(crate) fn on_timeout(&mut self) {
        self.active = false;
    }

    /// Classify a plain `Enter` press and update burst state.
    /// `more_input_pending` is the result of peeking [`PASTE_BURST_WINDOW`]
    /// ahead (callers skip the peek when a burst is already active).
    pub(crate) fn on_enter(&mut self, more_input_pending: bool) -> EnterVerdict {
        if self.active || more_input_pending {
            self.active = true;
            EnterVerdict::Newline
        } else {
            EnterVerdict::Submit
        }
    }
}

fn event_counts_as_paste_followup(event: &event::Event) -> bool {
    matches!(event, event::Event::Key(key) if key.kind == KeyEventKind::Press)
}

/// Peek up to `window` through non-key terminal events without treating
/// them as pasted text; a zero window still sees input already queued. Every
/// event read here is retained in order for normal dispatch.
fn queue_paste_followups(pending: &mut VecDeque<event::Event>, window: Duration) -> bool {
    if pending.iter().any(event_counts_as_paste_followup) {
        return true;
    }
    let deadline = Instant::now() + window;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !matches!(event::poll(remaining), Ok(true)) {
            return false;
        }
        let Ok(next) = event::read() else {
            return false;
        };
        let is_key_press = event_counts_as_paste_followup(&next);
        pending.push_back(next);
        if is_key_press {
            return true;
        }
    }
}

/// What the input reader does after a failed terminal poll or read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReaderErrorAction {
    /// Transient: wait this long, then try again.
    Retry(Duration),
    /// The terminal input is gone; stop reading and ask the app to quit.
    GiveUp,
}

/// Consecutive-error policy for the input reader. A failing `poll` used to be
/// retried in a tight loop (100% CPU) and a single failed `read` stopped the
/// reader for good, leaving the UI deaf to input. Errors now back off
/// exponentially and only a persistent failure ends the reader.
#[derive(Debug, Default)]
pub(crate) struct ReaderErrors {
    consecutive: u32,
}

impl ReaderErrors {
    const MAX_CONSECUTIVE: u32 = 20;
    const BASE_DELAY: Duration = Duration::from_millis(10);
    const MAX_DELAY: Duration = Duration::from_millis(500);

    pub(crate) fn on_success(&mut self) {
        self.consecutive = 0;
    }

    pub(crate) fn on_error(&mut self) -> ReaderErrorAction {
        self.consecutive = self.consecutive.saturating_add(1);
        if self.consecutive >= Self::MAX_CONSECUTIVE {
            return ReaderErrorAction::GiveUp;
        }
        let factor = 1u32 << (self.consecutive - 1).min(16);
        ReaderErrorAction::Retry(Self::BASE_DELAY.saturating_mul(factor).min(Self::MAX_DELAY))
    }
}

/// Where background components (panic hook, formatter) send user-facing lines
/// while the interactive TUI runs.
static NOTICE_SENDER: std::sync::Mutex<Option<mpsc::Sender<UserEvent>>> =
    std::sync::Mutex::new(None);

pub(crate) fn register_notice_sender(tx: mpsc::Sender<UserEvent>) {
    *NOTICE_SENDER
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(tx);
}

/// Queue a one-line notice for the interactive feed. Never blocks; returns
/// whether it was queued (false without a running TUI or when it is closed).
pub(crate) fn post_notice(line: String) -> bool {
    post_notice_to(&NOTICE_SENDER, line)
}

fn post_notice_to(slot: &std::sync::Mutex<Option<mpsc::Sender<UserEvent>>>, line: String) -> bool {
    let sender = slot
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    sender.is_some_and(|tx| tx.try_send(UserEvent::Notice(line)).is_ok())
}

/// A sink for [`FormatAfterEdit::set_notice_sink`] that shows formatter
/// failures in the TUI notice area (they are always logged as well).
///
/// [`FormatAfterEdit::set_notice_sink`]: crate::agent::tools::format_after_edit::FormatAfterEdit::set_notice_sink
pub(crate) fn notice_sink() -> crate::agent::tools::format_after_edit::NoticeSink {
    Arc::new(|line: &str| {
        let _ = post_notice(line.to_string());
    })
}

/// Turn termination requests into an orderly [`UserEvent::Quit`] so the run is
/// stopped, the session saved and the terminal restored (raw mode, mouse,
/// bracketed paste, keyboard protocol, cursor) instead of the process dying
/// with the terminal still in application mode. Unix: SIGTERM, SIGHUP and
/// SIGQUIT. Windows: console close, logoff and shutdown events.
///
/// The TUI no longer reads its channel once it has exited, and a wedged
/// shutdown must not make the process unkillable: a request that cannot be
/// delivered, or the third one, restores the terminal and exits immediately.
pub(crate) fn spawn_termination_listener(user_tx: mpsc::Sender<UserEvent>) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let kinds = [
            SignalKind::terminate(),
            SignalKind::hangup(),
            SignalKind::quit(),
        ];
        for kind in kinds {
            let Ok(mut stream) = signal(kind) else {
                tracing::warn!(?kind, "cannot listen for termination signal");
                continue;
            };
            let tx = user_tx.clone();
            let requests = Arc::clone(&requests);
            tokio::spawn(async move {
                while stream.recv().await.is_some() {
                    let repeated = requests.fetch_add(1, Ordering::AcqRel) + 1;
                    if repeated >= FORCED_TERMINATION_REQUESTS
                        || tx.send(UserEvent::Quit).await.is_err()
                    {
                        force_terminate(128 + kind.as_raw_value());
                    }
                }
            });
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows;
        let tx = user_tx.clone();
        tokio::spawn(async move {
            let (Ok(mut close), Ok(mut logoff), Ok(mut shutdown)) = (
                windows::ctrl_close(),
                windows::ctrl_logoff(),
                windows::ctrl_shutdown(),
            ) else {
                tracing::warn!("cannot listen for console termination events");
                return;
            };
            loop {
                tokio::select! {
                    Some(()) = close.recv() => {}
                    Some(()) = logoff.recv() => {}
                    Some(()) = shutdown.recv() => {}
                    else => break,
                }
                if tx.send(UserEvent::Quit).await.is_err() {
                    break;
                }
            }
        });
    }
    #[cfg(not(any(unix, windows)))]
    drop(user_tx);
}

#[cfg(unix)]
const FORCED_TERMINATION_REQUESTS: usize = 3;

#[cfg(unix)]
fn force_terminate(code: i32) -> ! {
    crate::ui::terminal::restore_for_panic();
    std::process::exit(code)
}

/// The terminal input thread, plus a completion signal so a pause can wait
/// for it to stop without polling `is_finished` in a sleep loop.
pub(crate) struct InputReader {
    handle: std::thread::JoinHandle<()>,
    done: std::sync::mpsc::Receiver<()>,
}

impl InputReader {
    pub(crate) fn spawn(body: impl FnOnce() + Send + 'static) -> Self {
        /// Signals completion when the thread body returns or unwinds.
        struct Done(std::sync::mpsc::SyncSender<()>);
        impl Drop for Done {
            fn drop(&mut self) {
                let _ = self.0.try_send(());
            }
        }
        let (signal, done) = std::sync::mpsc::sync_channel(1);
        let handle = std::thread::spawn(move || {
            let _done = Done(signal);
            body();
        });
        Self { handle, done }
    }

    /// Wait up to `timeout` for the thread to finish; true once it has.
    pub(crate) fn wait_finished(&self, timeout: Duration) -> bool {
        !matches!(
            self.done.recv_timeout(timeout),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        )
    }

    pub(crate) fn join(self) {
        let _ = self.handle.join();
    }
}

pub(crate) fn spawn_event_thread(
    user_tx: mpsc::Sender<UserEvent>,
    running: Arc<AtomicBool>,
) -> InputReader {
    spawn_event_thread_with_events(user_tx, running, VecDeque::new())
}

/// The compaction currently awaiting its summarizer, if any. The input thread
/// consumes an Esc or Ctrl-C while one is registered and wakes it, since the
/// event loop is busy awaiting the compaction and cannot read input itself
/// (mini-agent-sskdu.232).
static ACTIVE_COMPACTION: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>> =
    std::sync::Mutex::new(None);

/// Registration of a cancellable compaction; deregisters on drop.
pub(crate) struct CompactionCancel(Arc<tokio::sync::Notify>);

#[cfg(test)]
thread_local! {
    /// The compaction registered on this (test) thread, so a test can cancel
    /// its own without reaching one a parallel test registered.
    static TEST_COMPACTION: std::cell::RefCell<Option<Arc<tokio::sync::Notify>>> =
        const { std::cell::RefCell::new(None) };
}

/// Cancel this thread's registered compaction as an Esc press would; true when
/// one was waiting.
#[cfg(test)]
pub(crate) fn cancel_test_compaction() -> bool {
    TEST_COMPACTION.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|notify| notify.notify_one())
            .is_some()
    })
}

impl CompactionCancel {
    pub(crate) fn begin() -> Self {
        let notify = Arc::new(tokio::sync::Notify::new());
        #[cfg(test)]
        TEST_COMPACTION.with(|slot| *slot.borrow_mut() = Some(notify.clone()));
        *ACTIVE_COMPACTION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(notify.clone());
        Self(notify)
    }

    pub(crate) async fn cancelled(&self) {
        self.0.notified().await;
    }
}

impl Drop for CompactionCancel {
    fn drop(&mut self) {
        #[cfg(test)]
        TEST_COMPACTION.with(|slot| *slot.borrow_mut() = None);
        *ACTIVE_COMPACTION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// Whether `key` cancels a running compaction.
fn is_compaction_cancel_key(key: &crossterm::event::KeyEvent) -> bool {
    key.code == KeyCode::Esc
        || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
}

/// Wake the registered compaction for a cancel key; true when one consumed it.
fn cancel_active_compaction(key: &crossterm::event::KeyEvent) -> bool {
    if !is_compaction_cancel_key(key) {
        return false;
    }
    let active = ACTIVE_COMPACTION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match active.as_ref() {
        Some(notify) => {
            notify.notify_one();
            true
        }
        None => false,
    }
}

pub(crate) fn spawn_event_thread_with_events(
    user_tx: mpsc::Sender<UserEvent>,
    running: Arc<AtomicBool>,
    mut pending_events: VecDeque<event::Event>,
) -> InputReader {
    InputReader::spawn(move || {
        let mut paste_burst = PasteBurst::default();
        let mut errors = ReaderErrors::default();
        let on_error = |errors: &mut ReaderErrors| match errors.on_error() {
            ReaderErrorAction::Retry(delay) => {
                std::thread::sleep(delay);
                true
            }
            ReaderErrorAction::GiveUp => {
                tracing::error!("terminal input failed persistently; quitting");
                let _ = user_tx.blocking_send(UserEvent::Quit);
                false
            }
        };
        let mut enter_peek = PASTE_BURST_WINDOW;
        while running.load(Ordering::Relaxed) {
            let next_event = if let Some(pending) = pending_events.pop_front() {
                Ok(pending)
            } else {
                let Ok(ready) = event::poll(paste_burst.wait_timeout()) else {
                    if on_error(&mut errors) {
                        continue;
                    }
                    break;
                };
                if !ready {
                    paste_burst.on_timeout();
                    continue;
                }
                event::read()
            };
            let read_at = Instant::now();
            if let Ok(event) = &next_event {
                errors.on_success();
                // Classify an Enter against the key before it, then record.
                let key_press = event_counts_as_paste_followup(event);
                let window = paste_burst.enter_peek_window(read_at);
                paste_burst.on_input(read_at, key_press);
                enter_peek = window;
            }
            match next_event {
                Ok(event::Event::Key(key)) => {
                    if key.kind != KeyEventKind::Press {
                        continue;
                    }
                    if cancel_active_compaction(&key) {
                        continue;
                    }
                    // A paste-newline key (bare Enter, or Ctrl+J — a raw
                    // pasted '\n' on Unix) is either a submit/normal key or
                    // — during a paste burst — a pasted newline (see
                    // PasteBurst). Enter/j with other modifiers passes
                    // through (Shift/Alt+Enter = literal newline).
                    let ev = if is_paste_newline_key(key.code, key.modifiers) {
                        let pending = paste_burst.active
                            || queue_paste_followups(&mut pending_events, enter_peek);
                        match paste_burst.on_enter(pending) {
                            EnterVerdict::Submit => UserEvent::Key(key),
                            // Reuse the paste path: inserts a literal '\n'
                            // into the input buffer.
                            EnterVerdict::Newline => UserEvent::Paste("\n".to_string()),
                        }
                    } else {
                        UserEvent::Key(key)
                    };
                    if user_tx.blocking_send(ev).is_err() {
                        break;
                    }
                }
                Ok(event::Event::Mouse(m)) => match m.kind {
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        let scroll = wheel_event(m.kind == MouseEventKind::ScrollUp, m.modifiers);
                        if user_tx.blocking_send(scroll).is_err() {
                            break;
                        }
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        let _ = user_tx.blocking_send(UserEvent::MouseDown {
                            row: m.row,
                            col: m.column,
                        });
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        let _ = user_tx.blocking_send(UserEvent::MouseDrag {
                            row: m.row,
                            col: m.column,
                        });
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        let _ = user_tx.blocking_send(UserEvent::MouseUp {
                            row: m.row,
                            col: m.column,
                        });
                    }
                    _ => {}
                },
                Ok(event::Event::Resize(_cols, _rows)) => {
                    let _ = user_tx.blocking_send(UserEvent::Resize);
                }
                Ok(event::Event::Paste(data)) => {
                    let _ = user_tx.blocking_send(UserEvent::Paste(data));
                }
                Ok(event::Event::FocusGained) => terminal::set_terminal_focus(true),
                Ok(event::Event::FocusLost) => terminal::set_terminal_focus(false),
                Err(_) if !on_error(&mut errors) => break,
                Err(_) => {}
            }
        }
    })
}

/// Lazily initialise the MCP client manager (connects only on first use).
#[cfg(feature = "mcp")]
pub(crate) async fn ensure_mcp_manager<'a>(
    mcp: &'a mut Option<McpClientManager>,
    cfg: &'a Config,
    workspace: &std::sync::Arc<crate::paths::WorkspaceBinding>,
) -> Option<&'a McpClientManager> {
    if mcp.is_none() && cfg.mcp_servers.is_some() {
        *mcp = Some(McpClientManager::connect_config_in_binding(cfg, workspace).await);
    }
    #[cfg(feature = "hooks")]
    bind_current_mcp_hook_peers(mcp.as_ref());
    mcp.as_ref()
}

#[cfg(all(feature = "mcp", feature = "git-worktree"))]
pub(crate) async fn rebind_mcp_manager(
    mcp: &mut Option<McpClientManager>,
    cfg: &Config,
    workspace: &std::sync::Arc<crate::paths::WorkspaceBinding>,
) {
    // The previous worktree's servers drain while the new binding connects;
    // both futures are boxed so this future stays small on the event loop.
    let previous = mcp.take();
    let shutdown = Box::pin(async move {
        if let Some(previous) = previous {
            previous.shutdown().await;
        }
    });
    if cfg.mcp_servers.is_some() {
        let connect = Box::pin(McpClientManager::connect_config_in_binding(cfg, workspace));
        let ((), manager) = tokio::join!(shutdown, connect);
        *mcp = Some(manager);
    } else {
        shutdown.await;
    }
    #[cfg(feature = "hooks")]
    bind_current_mcp_hook_peers(mcp.as_ref());
}

#[cfg(all(feature = "hooks", feature = "mcp"))]
pub(crate) fn bind_current_mcp_hook_peers(manager: Option<&McpClientManager>) {
    if let Some(scope) = crate::agent::runner::current_hook_work_scope() {
        scope.set_hook_mcp_peers(
            manager
                .map(McpClientManager::hook_peers)
                .unwrap_or_default(),
        );
    }
}

/// What to do with a submitted line, given whether a main run is already active.
/// Pure decision so it can be unit-tested without a TUI/agent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SubmitAction {
    /// Idle: start a run now.
    Run,
    /// Running + plain text: queue and replay after the current run finishes.
    Queue,
    /// Running + a command (`/`, `.`, `!`): can't queue meaningfully — tell the
    /// user to wait or Ctrl-C.
    RejectWhileRunning,
    /// Empty submit: ignore.
    Ignore,
}

/// Commands that are safe to run *even while a main run is active* because they
/// don't spawn or mutate the main run — the single "bypass" whitelist. Add
/// future parallel-safe commands here. Currently: `/queue` (queue management),
/// `/btw` (isolated, tool-less side question on its own event stream), and the
/// read-or-park `/goal` verbs, `/loop` status/stop controls and every `/cron`
/// verb.
///
/// A goal relaunches back to back, so a run is active almost continuously for
/// as long as the goal lasts. Without these, asking what the goal is doing or
/// telling it to stop after this round would be unreachable for the entire
/// life of the thing you most want to ask about, leaving Ctrl-C as the only
/// control. Neither spawns anything: one reads the record, the other writes a
/// status the driver checks before it relaunches.
/// Map one wheel notch to a user event: Shift or Ctrl + wheel pages the
/// transcript, a plain notch scrolls by lines.
pub(crate) fn wheel_event(up: bool, modifiers: KeyModifiers) -> UserEvent {
    let page = modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL);
    match (up, page) {
        (true, false) => UserEvent::ScrollUp,
        (false, false) => UserEvent::ScrollDown,
        (true, true) => UserEvent::ScrollPageUp,
        (false, true) => UserEvent::ScrollPageDown,
    }
}

#[cfg(test)]
mod wheel_event_tests {
    use super::*;

    #[test]
    fn shift_or_ctrl_wheel_pages_and_a_plain_notch_scrolls_lines() {
        for (modifiers, page) in [
            (KeyModifiers::NONE, false),
            (KeyModifiers::ALT, false),
            (KeyModifiers::SHIFT, true),
            (KeyModifiers::CONTROL, true),
            (KeyModifiers::SHIFT | KeyModifiers::ALT, true),
        ] {
            assert!(
                matches!(
                    (wheel_event(true, modifiers), page),
                    (UserEvent::ScrollPageUp, true) | (UserEvent::ScrollUp, false)
                ),
                "{modifiers:?}"
            );
            assert!(
                matches!(
                    (wheel_event(false, modifiers), page),
                    (UserEvent::ScrollPageDown, true) | (UserEvent::ScrollDown, false)
                ),
                "{modifiers:?}"
            );
        }
    }
}

pub(crate) fn allowed_while_running(text: &str) -> bool {
    let t = text.trim_start();
    crate::ui::slash::is_readonly_diagnostic(t)
        || crate::ui::slash::is_readonly_view(t)
        || crate::ui::slash::is_jobs_control(t)
        || crate::ui::slash::is_tasks_control(t)
        || t.trim_end() == "/effort"
        || t == "/queue"
        || crate::ui::slash::is_input_control(t)
        || t.starts_with("/queue ")
        || crate::ui::tool_output::fold_command(t).is_some()
        || t == "/steer"
        || t.starts_with("/steer ")
        || t == "/btw"
        || t.starts_with("/btw ")
        || goal_control_while_running(t)
        || loop_control_while_running(t)
        || cron_control_while_running(t)
        || remote_control_while_running(t)
}

/// `/remote` only starts or stops the browser view; it never touches the run.
#[cfg(feature = "remote")]
fn remote_control_while_running(text: &str) -> bool {
    crate::extras::remote::bridge::command_args(text).is_some()
}

#[cfg(not(feature = "remote"))]
fn remote_control_while_running(_text: &str) -> bool {
    false
}

/// Every `/cron` verb passes while running: arming, listing, stopping and
/// marking an entry due only edit the schedule; a fire itself waits for idle.
fn cron_control_while_running(text: &str) -> bool {
    crate::ui::slash::is_cron_control(text)
}

/// A running loop can be inspected or stopped, but a new loop cannot replace
/// the active agent's work until the current run settles.
#[cfg(feature = "loop")]
fn loop_control_while_running(text: &str) -> bool {
    matches!(
        text.split_whitespace().collect::<Vec<_>>().as_slice(),
        ["/loop"] | ["/loop", "status"] | ["/loop", "stop"]
    )
}

#[cfg(not(feature = "loop"))]
fn loop_control_while_running(_text: &str) -> bool {
    false
}

/// Why a native (direct Anthropic) session cannot start a turn while a goal is
/// running. Shown inline by the TUI; the headless path reports it as an error.
#[cfg(feature = "goal")]
pub(crate) const NATIVE_GOAL_NOTICE: &str = "a goal is running, and the direct Anthropic route cannot drive automatic goal rounds; \
     the input is retained. Run /goal pause or /goal clear, or switch to a non-native \
     provider route";

/// Whether starting a turn now would hit [`NATIVE_GOAL_NOTICE`].
#[cfg(feature = "goal")]
pub(crate) fn native_goal_blocks_start(ui: &UiContext<'_>) -> bool {
    let native = matches!(&ui.client, crate::provider::AnyClient::Anthropic(_))
        || ui.session.native_history_snapshot().is_some();
    native && ui.session.goal_store.is_active()
}

/// `/goal status`, `pause`, `bounds` and `check`: the verbs that only read or
/// edit the goal record. `resume`, `reopen`, `clear` and a new objective wait.
#[cfg(feature = "goal")]
fn goal_control_while_running(text: &str) -> bool {
    matches!(
        text.split_whitespace().collect::<Vec<_>>().as_slice(),
        ["/goal", "status"]
            | ["/goal", "pause"]
            | ["/goal"]
            // These only edit the record the gate reads at the next round
            // boundary, so they are safe while a round runs.
            | ["/goal", "bounds", ..]
            | ["/goal", "check", ..]
    )
}

#[cfg(not(feature = "goal"))]
fn goal_control_while_running(_text: &str) -> bool {
    false
}

/// Build the rewind picker's list of `(message_index, preview)` for every user
/// turn in the conversation, oldest first. Only user turns are offered: a rewind
/// lands just before a message you sent, dropping everything after it.
pub(crate) fn rewind_targets(session: &Session) -> Vec<(usize, String)> {
    session
        .messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == MessageRole::User)
        .map(|(idx, m)| {
            let text: std::borrow::Cow<str> =
                match crate::session::shell_interaction_command(&m.content) {
                    Some(command) => format!("[shell] {command}").into(),
                    None => std::borrow::Cow::Borrowed(&*m.content),
                };
            let preview: String = text
                .chars()
                .take(80)
                .map(|c| if c == '\n' { ' ' } else { c })
                .collect();
            (idx, preview)
        })
        .collect()
}

#[cfg(test)]
mod rewind_target_tests {
    use super::*;

    #[test]
    fn rewind_targets_label_shell_commands_without_captured_output() {
        let mut session = Session::new("openrouter", "test-model", 128_000, "");
        session.add_message(MessageRole::User, "ordinary\nprompt");
        session.add_message(MessageRole::Assistant, "answer");
        session.add_shell_interaction("!printf héllo", "CAPTURED_SHELL_TRANSCRIPT");
        assert_eq!(
            rewind_targets(&session),
            vec![
                (0, "ordinary prompt".into()),
                (2, "[shell] !printf héllo".into()),
            ]
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DotSubmission<'a> {
    Literal,
    Picker,
    Switch(&'a str),
    OneShot { prompt: &'a str, message: &'a str },
    Unknown(&'a str),
}

/// Share the dot shortcut grammar between the busy gate and its idle handler.
/// Unknown names with a message, filenames and ellipses are ordinary text;
/// an unknown bare identifier remains a useful prompt-typo diagnostic.
pub(crate) fn dot_submission<'a>(
    text: &'a str,
    prompts: &std::collections::HashMap<String, String>,
) -> DotSubmission<'a> {
    let Some(after_dot) = text.trim_start().strip_prefix('.') else {
        return DotSubmission::Literal;
    };
    let after_dot = after_dot.trim();
    if after_dot.is_empty() {
        return DotSubmission::Picker;
    }
    let (prompt, message) = after_dot
        .split_once(char::is_whitespace)
        .map(|(prompt, message)| (prompt, message.trim()))
        .unwrap_or((after_dot, ""));
    if prompts.contains_key(prompt) {
        if message.is_empty() {
            DotSubmission::Switch(prompt)
        } else {
            DotSubmission::OneShot { prompt, message }
        }
    } else if message.is_empty()
        && prompt
            .chars()
            .all(|character| character.is_alphanumeric() || matches!(character, '_' | '-'))
    {
        DotSubmission::Unknown(prompt)
    } else {
        DotSubmission::Literal
    }
}

/// Whether `text` is a slash command rather than a prompt that happens to
/// start with `/`. A terminal inserts an absolute path when a file is dragged
/// into it (`/Users/me/x.png why is this blurry`), so a first word that holds
/// another `/`, a `.` extension or a `~` is a path, not a command name.
/// Command names (built-in, and custom ones, which use `namespace:name`) never
/// contain those characters; a mistyped command such as `/hepl` still counts.
pub(crate) fn is_slash_command_text(text: &str) -> bool {
    let Some(rest) = text.trim_start().strip_prefix('/') else {
        return false;
    };
    let word = rest.split_whitespace().next().unwrap_or("");
    !word.contains(['/', '\\', '.', '~'])
}

pub(crate) fn classify_submission(
    is_running: bool,
    text: &str,
    prompts: &std::collections::HashMap<String, String>,
) -> SubmitAction {
    // Whitespace-only input is never a prompt: providers reject it.
    if text.trim().is_empty() {
        return SubmitAction::Ignore;
    }
    // Idle, or a whitelisted parallel-safe command → let it through to its
    // handler. Everything else, while running, is gated.
    if !is_running || allowed_while_running(text) {
        return SubmitAction::Run;
    }
    let t = text.trim_start();
    if t.is_empty() {
        SubmitAction::Ignore
    } else if is_slash_command_text(t)
        || t.starts_with('!')
        || dot_submission(text, prompts) != DotSubmission::Literal
    {
        SubmitAction::RejectWhileRunning
    } else {
        SubmitAction::Queue
    }
}

#[cfg(feature = "git-worktree")]
pub(crate) fn rebind_worktree_workspace(
    session: &mut Session,
    context: &mut ContextFiles,
    permission: &Option<crate::permission::checker::PermCheck>,
    active_workspace: &mut std::sync::Arc<crate::paths::WorkspaceBinding>,
    sandbox: &mut crate::sandbox::Sandbox,
    workspace: &std::path::Path,
    no_context_files: bool,
) -> anyhow::Result<()> {
    let replacement = std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(workspace)?);
    let replacement_sandbox = sandbox
        .clone()
        .rebind_workspace_binding(replacement.clone())
        .map_err(anyhow::Error::msg)?;
    if let Some(permission) = permission {
        permission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .rebind_working_dir(replacement.root())?;
    }

    session.working_dir = compact_str::CompactString::new(replacement.root().to_string_lossy());
    #[cfg(feature = "goal")]
    move_goal_plan_to_workspace(
        &session.goal_store,
        active_workspace.root(),
        replacement.root(),
    );
    context.reload_from_binding(no_context_files, &replacement);
    #[cfg(feature = "hooks")]
    crate::extras::hooks::set_active_workspace(replacement.root());
    *sandbox = replacement_sandbox;
    *active_workspace = replacement;
    Ok(())
}

/// Point a running `/loop`'s plan at the workspace the session just moved to
/// (mini-agent-mw7ae).
///
/// A plan the new workspace does not have yet is carried over, so the loop
/// keeps its state rather than starting the next round without a plan; one the
/// new workspace already has is used as it is. A copy that fails is logged and
/// the loop reads whatever the new workspace holds.
#[cfg(all(feature = "goal", feature = "git-worktree"))]
pub(crate) fn move_goal_plan_to_workspace(
    store: &crate::extras::goal::GoalStore,
    from: &std::path::Path,
    to: &std::path::Path,
) {
    let Some(Some((previous, rebased))) = store.with_mut(|goal| goal.rebase_context_file(from, to))
    else {
        return;
    };
    if previous.is_file() && !rebased.exists() {
        let copied = rebased
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::copy(&previous, &rebased).map(drop));
        if let Err(error) = copied {
            tracing::warn!(
                %error,
                from = %previous.display(),
                to = %rebased.display(),
                "goal: could not carry the loop plan into the new workspace"
            );
        }
    }
}

/// `/undo stash`: stash the workspace's changes through the hardened Git
/// runner (identity-pinned executable, allow-listed environment, repository
/// hooks, fsmonitor, and drivers neutralised), never a PATH-resolved `git`
/// with the full process environment.
pub(crate) async fn git_stash_in_workspace(
    workspace: &std::path::Path,
) -> Result<crate::sandbox::CommandOutput, String> {
    let runner = tokio::task::spawn_blocking(crate::git::runner::GitRunner::discover)
        .await
        .map_err(|_| "git stash failed: Git executable discovery failed".to_string())?
        .map_err(|error| format!("git stash failed: {error}"))?;
    // A stash walks the whole work tree, including repositories the model
    // may have nested in it (mini-agent-jj4qw).
    runner
        .probing_nested_repositories()
        .run(
            workspace,
            "stash",
            ["stash"],
            crate::git::runner::LOCAL_MUTATION_LIMITS,
        )
        .await
        .map_err(String::from)
}

/// Result of a background agent prebuild.
#[cfg(feature = "mcp")]
pub(crate) type PrebuildPayload = (AnyAgent, Option<McpClientManager>);
#[cfg(not(feature = "mcp"))]
pub(crate) type PrebuildPayload = AnyAgent;

/// Consume startup services before using any cached foreground agent. A model
/// or context rebuild must not leave a late startup result available for reuse.
pub(crate) async fn resolve_prebuild(
    agent: &mut Option<AnyAgent>,
    ui: &mut UiContext<'_>,
    prebuild: &mut Option<prebuild::AgentPrebuild>,
    reasoning_enabled: bool,
) {
    if let Some(prebuild) = prebuild.as_mut()
        && let Some(payload) = prebuild.recv().await
    {
        adopt_prebuild(
            agent,
            ui,
            payload,
            prebuild.agent_is_current(),
            reasoning_enabled,
        )
        .await;
    }
}

pub(crate) async fn adopt_prebuild(
    agent: &mut Option<AnyAgent>,
    ui: &mut UiContext<'_>,
    payload: PrebuildPayload,
    current: bool,
    reasoning_enabled: bool,
) {
    let current = current && agent.is_none();
    #[cfg(feature = "mcp")]
    let (built_agent, manager) = payload;
    #[cfg(not(feature = "mcp"))]
    let built_agent = payload;
    #[cfg(feature = "mcp")]
    let current = {
        let current = current && ui.mcp_manager.is_none();
        if ui.mcp_manager.is_none() {
            ui.mcp_manager = manager;
            #[cfg(feature = "hooks")]
            bind_current_mcp_hook_peers(ui.mcp_manager.as_ref());
        } else if let Some(manager) = manager {
            // A newer foreground connection remains authoritative. The stale
            // agent must release its clients before retiring duplicate services.
            drop(built_agent);
            manager.shutdown().await;
            *agent = None;
            ensure_agent(agent, ui, reasoning_enabled).await;
            return;
        }
        current
    };
    if current {
        *agent = Some(built_agent);
    } else {
        drop(built_agent);
        *agent = None;
        ensure_agent(agent, ui, reasoning_enabled).await;
    }
}

/// Starts a single main agent run for `text` and records its abort handle.
/// The ONLY place that sets `agent_rx`/`is_running` for user-driven runs, so the
/// "at most one main run" invariant is enforced in one spot. Callers must ensure
/// no run is already active (otherwise the previous one would be orphaned).
pub(crate) async fn start_main_run(
    text: &str,
    record_chat_history: bool,
    question_origin: crate::question::QuestionOrigin,
    run: &mut AgentRunState,
    ui: &mut UiContext<'_>,
    slash: &SlashState,
    prebuild: &mut Option<prebuild::AgentPrebuild>,
) -> anyhow::Result<()> {
    start_main_run_with_directive(
        text,
        None,
        None,
        record_chat_history,
        question_origin,
        run,
        ui,
        slash,
        prebuild,
    )
    .await
}

/// Register the turn-scoped `schedule_wakeup` tool when the scheduler armed
/// [`AgentRunState::cron_wakeup`] for this turn; a no-op otherwise.
async fn register_cron_wakeup(run: &mut AgentRunState) -> anyhow::Result<()> {
    if let Some(cell) = run.cron_wakeup_cell.as_ref()
        && let Some(agent) = run.agent.as_ref()
    {
        agent
            .add_turn_tool(crate::agent::tools::schedule_wakeup::ScheduleWakeup::new(
                cell.clone(),
            ))
            .await?;
    }
    Ok(())
}

/// The runner input for a main turn: the captured prompt plus the
/// non-persisted directive and, for a forced mention turn, the typed
/// first-request tool marker (see `crate::agent::first_tool`).
fn directed_input(
    input: crate::agent::input::PromptInput,
    turn_directive: Option<String>,
    first_request_tool: Option<&'static str>,
) -> crate::agent::input::PromptInput {
    let input = input.with_turn_directive(turn_directive);
    #[cfg(feature = "subagents")]
    let input = input.with_first_request_tool(first_request_tool);
    #[cfg(not(feature = "subagents"))]
    let _ = first_request_tool;
    input
}

/// The budget scope for a main run started here. Every start through this
/// path is a new runner after the previous one ended (including a chain
/// phase continuing the user turn), so it gets a fresh `max_agent_turns` /
/// `turn_token_budget` scope. Only context-relief respawns share the carry,
/// and they do not come through here.
fn main_start_budget_carry(
    run: &mut AgentRunState,
    _origin: crate::question::QuestionOrigin,
) -> std::sync::Arc<crate::agent::runner::HeadlessBudgetCarry> {
    run.fresh_budget_carry()
}

/// [`start_main_run`] with an optional non-persisted host directive for this
/// request only. `first_request_tool` is the typed marker of an `@agent`
/// mention turn under `agent_mention_tool_choice = "force"`. `text` alone is captured by `PendingMainTurn`, saved as the
/// user message and passed to the UserPromptSubmit hook; the directive is
/// attached only to the runner's `PromptInput` (see
/// `PromptInput::with_turn_directive`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn start_main_run_with_directive(
    text: &str,
    turn_directive: Option<String>,
    first_request_tool: Option<&'static str>,
    record_chat_history: bool,
    question_origin: crate::question::QuestionOrigin,
    run: &mut AgentRunState,
    ui: &mut UiContext<'_>,
    slash: &SlashState,
    prebuild: &mut Option<prebuild::AgentPrebuild>,
) -> anyhow::Result<()> {
    #[cfg(feature = "multimodal")]
    let user = clipboard_image::user_message(&ui.session.pending_media, text)?;
    anyhow::ensure!(
        run.native_owner.is_none(),
        "the previous native context is still settling"
    );
    // A chain that cannot be replayed restarts here when nothing earlier did
    // (an interactive caller shows the notice itself, so this one is a log).
    if let Some(notice) = reconcile_native_chain(run, ui).await? {
        tracing::info!("{notice}");
    }
    if let Some(reason) = run.native_blocked {
        return Err(reason.into());
    }
    let native = matches!(&ui.client, crate::provider::AnyClient::Anthropic(_))
        || ui.session.native_history_snapshot().is_some();
    #[cfg(feature = "goal")]
    anyhow::ensure!(
        !(native && ui.session.goal_store.is_active()),
        NATIVE_GOAL_NOTICE
    );
    let mut native_owner = if native {
        let scope = crate::agent::runner::AgentWorkScope::new();
        let ticket = if ui.cli.no_session {
            None
        } else {
            let ticket = match ui.native_ticket.take() {
                Some(ticket) => ticket,
                None => crate::session::native_publication::begin_owned(ui.session, &scope).await?,
            };
            // The previous turn's permit is superseded by this actor; the next
            // retirement mints its successor.
            run.native_session_end = None;
            Some(ticket)
        };
        Some(crate::provider::NativeRunOwner::with_scope(ticket, scope))
    } else {
        None
    };
    // A goal that asked the user a question is waiting, not finished. The
    // answer is the thing it was waiting for, so typing one resumes it — the
    // guide has always said so, and without this the user has to discover
    // `/goal resume` to get the work moving again.
    #[cfg(feature = "goal")]
    ui.session.goal_store.with_mut(|goal| {
        if !native && goal.status == crate::extras::goal::GoalStatus::AwaitingUser {
            goal.resume();
        }
    });

    #[allow(unused_mut)]
    let mut pending_turn = PendingMainTurn::capture(ui.session, text);
    #[cfg(feature = "multimodal")]
    pending_turn.set_user(user);
    #[cfg(feature = "memory")]
    if ui
        .context
        .refresh_memory_if_changed(ui.session.active_compaction_ref().map(str::to_string))
        .await
    {
        // A queued result still owns services; retire it before rebuilding.
        run.agent = None;
        if let Some(stale) = prebuild.take() {
            stale.retire(Duration::from_secs(5)).await?;
        }
    }
    // A server announced `tools/list_changed`: rebuild so this turn's first
    // request advertises the relisted tool set.
    #[cfg(feature = "mcp")]
    if ui
        .mcp_manager
        .as_ref()
        .is_some_and(|manager| manager.tool_list_changed())
    {
        run.agent = None;
        if let Some(stale) = prebuild.take() {
            stale.retire(Duration::from_secs(5)).await?;
        }
    }
    // Even an explicitly rebuilt agent must wait for pending startup services.
    resolve_prebuild(&mut run.agent, ui, prebuild, slash.reasoning_enabled).await;

    ensure_agent(&mut run.agent, ui, slash.reasoning_enabled).await;
    // A self-paced `/cron` fire offers `schedule_wakeup` on the exact agent
    // this turn runs (after any rebuild above), before its first request.
    // Every turn re-registers it (idempotent) while a self-paced entry exists,
    // so a rebuilt agent keeps the same tool list as the one it replaced.
    register_cron_wakeup(run).await?;
    run.request_tool_results_cleared = ui
        .session
        .tool_results_cleared_for_retention(ui.cfg.resolve_keep_recent_tool_results());
    let history = crate::agent::runner::convert_history_shared_with_tool_result_retention(
        ui.session,
        ui.cfg.resolve_keep_recent_tool_results(),
    );
    #[cfg(feature = "multimodal")]
    let history = {
        let media = pending_turn.take_pending_media(ui.session);
        if media.is_empty() {
            history
        } else {
            let mut h = history.to_vec();
            h.extend(crate::agent::runner::media_to_messages(
                media.iter().filter(|item| {
                    !matches!(
                        item,
                        crate::extras::multimodal::MediaAttachment::Image { .. }
                    )
                }),
            ));
            h.into()
        }
    };
    if question_origin.starts_new_turn() {
        ui.session.pending_question = None;
    }
    run.question_turn = question_origin.capture(run.question_turn.take());
    let question_turn = run.question_turn.clone();
    let budget_carry = main_start_budget_carry(run, question_origin);
    #[cfg(feature = "agent-skills")]
    {
        if run.instruction_turn.is_none() || question_origin.starts_new_turn() {
            run.instruction_turn = Some(match run.pending_skill_turn.take() {
                Some(prepared) => prepared,
                None => crate::extras::skills::session::InstructionTurn::new(
                    ui.instruction_services()?,
                    None,
                ),
            });
        }
    }
    let agent = crate::startup::heap_future(|| {
        std::future::ready(
            run.agent
                .as_ref()
                .unwrap()
                .clone()
                .with_main_session(ui.cfg, ui.session),
        )
    })
    .await;
    #[cfg(feature = "agent-skills")]
    let agent = agent.with_instruction_turn(run.instruction_turn.clone());
    let file_checkpoints = ui.session.file_checkpoints.recorder(
        &ui.session.id,
        pending_turn.message_index(),
        ui.cli.no_session,
    );
    let agent = agent
        .with_file_checkpoints(file_checkpoints.clone())
        .with_budget_carry(budget_carry);
    let mut pending_turn = Some(pending_turn);
    run.native_checkpointed = false;
    let runner = if let Some(mut owner) = native_owner.take() {
        use crate::session::native_replay::ReplayBoundary;
        let spend =
            crate::spend::run::Run::for_session(ui.session, ui.cfg, question_origin.request_kind());
        owner.scope.run(async { spend.prepare().await }).await?;
        let boundary = match ui.session.native_history_snapshot() {
            Some(saved) => saved.saved_boundary()?,
            None => ReplayBoundary::CompletedTurn,
        };
        #[cfg_attr(not(feature = "hooks"), allow(unused_mut))]
        let (agent, mut binding) = crate::startup::heap_future(|| {
            std::future::ready(
                agent
                    .with_spend(Some(spend))
                    .with_question_turn(question_turn)
                    .bind_native_turn(
                        ui.session,
                        history,
                        boundary,
                        crate::provider::RecordedToolIds::Lifecycle,
                    ),
            )
        })
        .await?;
        #[cfg(feature = "hooks")]
        if let Some(context) = ui.pending_session_start_context.take() {
            binding.append_owned_startup_context(ui.session, context)?;
            pending_turn
                .as_mut()
                .unwrap()
                .rebase_after_owned_startup_context(ui.session);
            file_checkpoints.rebase_turn(pending_turn.as_ref().unwrap().message_index());
            owner.progress(ui.session).await?;
        }
        if let Some(ticket) = &mut owner.ticket {
            binding.pair_publication(ui.session, ticket)?;
        }
        let history = binding.history();
        owner.binding = Some(binding);
        let scope = owner.scope.clone();
        let paused = crate::startup::heap_future(|| {
            agent.spawn_runner_paused_input_in_scope(
                directed_input(
                    pending_turn.as_ref().unwrap().input(),
                    turn_directive,
                    first_request_tool,
                ),
                history,
                ui.cfg.retry.clone(),
                #[cfg(feature = "hooks")]
                None,
                scope,
            )
        })
        .await;
        #[cfg(any(feature = "hooks", feature = "memory", feature = "subagents"))]
        let mut paused = paused;
        #[cfg(any(feature = "hooks", feature = "memory", feature = "subagents"))]
        adopt_runner_hook_context(&mut paused, pending_turn.as_mut(), ui.session);
        let pending = pending_turn.take().unwrap();
        if record_chat_history {
            record_started_main_turn(pending, run, ui);
        } else {
            mark_main_turn_started(ui.session, run, pending);
        }
        // The exact literal/typed input is durable as denied data before the
        // paused model's start barrier is released.
        owner.progress(ui.session).await?;
        run.native_owner = Some(owner);
        paused.start_interactive()
    } else {
        let paused = crate::startup::heap_future(|| {
            agent
                .with_spend_for_session(ui.session, ui.cfg, question_origin.request_kind())
                .with_question_turn(question_turn)
                .spawn_runner_paused_input(
                    directed_input(
                        pending_turn.as_ref().unwrap().input(),
                        turn_directive,
                        first_request_tool,
                    ),
                    history,
                    ui.cfg.retry.clone(),
                    #[cfg(feature = "hooks")]
                    None,
                )
        })
        .await;
        #[cfg(any(feature = "hooks", feature = "memory", feature = "subagents"))]
        let mut paused = paused;
        #[cfg(any(feature = "hooks", feature = "memory", feature = "subagents"))]
        adopt_runner_hook_context(&mut paused, pending_turn.as_mut(), ui.session);
        paused.start_interactive()
    };
    adopt_started_runner(run, ui.status_signals.as_ref(), runner);
    if let Some(pending_turn) = pending_turn {
        if record_chat_history {
            record_started_main_turn(pending_turn, run, ui);
        } else {
            mark_main_turn_started(ui.session, run, pending_turn);
        }
    }
    Ok(())
}

/// Drop the Anthropic-native thinking chain when it can no longer be replayed
/// and continue from the display transcript as a new epoch: it is near its
/// finite frame/byte bounds, belongs to another model, no longer matches a
/// compacted transcript, or a recoverable refusal (also an earlier mid-turn
/// overflow) made it unreplayable. Idle only; an unfinished (`InFlight`)
/// context is never discarded. Returns the one-line notice to show.
pub(crate) async fn reconcile_native_chain(
    run: &mut AgentRunState,
    ui: &mut UiContext<'_>,
) -> anyhow::Result<Option<&'static str>> {
    if run.is_running || run.native_owner.is_some() {
        return Ok(None);
    }
    let rebound = rebind_native_session(run, ui).await?;
    let Some(cause) = ui.session.native_restart_cause() else {
        return Ok(rebound);
    };
    if ui.cli.no_session {
        // Ephemeral: nothing is published, the in-memory chain simply goes.
        ui.session.restart_native_chain()?;
    } else if let Some(owner) = run.native_session_end.as_mut() {
        crate::startup::heap_future(|| owner.restart_chain(ui.session)).await?;
    } else if let Some(ticket) = ui.native_ticket.as_mut() {
        let scope = crate::agent::runner::AgentWorkScope::new();
        let cleanup = crate::agent::runner::AgentRunCleanupGuard::auxiliary(scope.clone());
        let result =
            crate::session::native_publication::restart_with_ticket(ui.session, ticket, &scope)
                .await;
        cleanup.settle().await;
        result?;
    } else {
        anyhow::bail!(
            "unfinished native context requires recovery before it can restart; run `/fork` (or restart with `--continue --fork-session`) to continue from the visible transcript"
        );
    }
    run.native_blocked = None;
    Ok(Some(cause.notice()))
}

/// Keep the idle native owner bound to the session that is actually open.
///
/// Every idle session is held by a retired publication and a
/// [`NativeSessionEndOwner`](crate::provider::NativeSessionEndOwner). A session
/// switch (`/sessions`, `/fork`) replaces the `Session` but not the UI's owner:
/// an owner or startup ticket that belongs to the session that was left is
/// dropped (the file it left on disk is already a healthy checkpoint), and a
/// native-bearing session entered without an owner is opened and published
/// healthy. A publication a failed write left unfinished, or metadata that
/// changed while idle, is republished from the transcript. Returns the one-line
/// notice when a native chain was restarted.
pub(crate) async fn rebind_native_session(
    run: &mut AgentRunState,
    ui: &mut UiContext<'_>,
) -> anyhow::Result<Option<&'static str>> {
    if ui.cli.no_session
        || run.is_running
        || run.native_owner.is_some()
        || ui.native_startup.is_some()
    {
        return Ok(None);
    }
    let mut stale = false;
    if run
        .native_session_end
        .as_ref()
        .is_some_and(|owner| !owner.belongs_to(ui.session))
    {
        run.native_session_end = None;
        stale = true;
    }
    if ui
        .native_ticket
        .as_ref()
        .is_some_and(|ticket| !ticket.belongs_to(ui.session))
    {
        ui.native_ticket = None;
        stale = true;
    }
    if stale {
        run.native_blocked = None;
        run.native_checkpointed = false;
    }
    if !crate::session::native_publication::is_native_bearing(ui.session) {
        return Ok(None);
    }
    let (republished, mut cause) = crate::session::native_publication::recover_idle(ui.session)
        .inspect_err(|_| {
            if run.native_blocked.is_none() {
                run.native_blocked = Some(crate::session::native_replay::RestartReason::InFlight);
            }
        })?;
    if republished {
        run.native_blocked = None;
    }
    if run.native_session_end.is_none() && ui.native_ticket.is_none() {
        if ui.session.native_publication.is_none() {
            cause = cause
                .or(crate::session::native_publication::publish_new_session(ui.session).await?);
        }
        // A publication another path left active (a leaked ticket) cannot mint
        // a permit; the strict paths report it.
        if let Ok(permit) = crate::session::native_publication::idle_permit(ui.session) {
            run.native_session_end =
                Some(crate::provider::NativeSessionEndOwner::from_idle(permit));
        }
    }
    Ok(cause.map(|cause| cause.notice()))
}

/// Attaches only the completed capture of the exact retired foreground actor.
/// Usage was already applied by its real UsageDelta events.
pub(crate) async fn settle_native_main_turn(
    run: &mut AgentRunState,
    session: &mut Session,
    outcome: crate::session::native_replay::RetiredNativeOutcome,
) -> anyhow::Result<()> {
    let Some(mut owner) = run.native_owner.take() else {
        return Ok(());
    };
    owner.outcome = outcome;
    let binding = owner
        .binding
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("native model did not settle"))?;
    let attachment = binding.settle_into_with_outcome(session, outcome);
    if let Err(reason) = attachment {
        run.native_blocked = Some(reason);
    }
    let publication = owner.finish(session).await;
    if let Err(error) = publication {
        run.native_blocked = Some(crate::session::native_replay::RestartReason::InFlight);
        return Err(error);
    }
    run.native_checkpointed = true;
    run.native_session_end = owner.take_retired_session_end();
    attachment?;
    Ok(())
}

/// Close the goal round that just ran and open the next one in the record.
///
/// Two things have to happen at a round boundary, and both were missing.
///
/// The round that finished is a complete turn even though the conversation
/// continues: the agent ran and the gate decided. Leaving its transaction open
/// until the goal stops means a fifty-round goal writes nothing until round
/// fifty, and a crash at round thirty loses all thirty — while
/// `persist_session_if_settled` returns a silent `false` the whole way, because
/// a turn is still pending.
///
/// The instruction the next round is launched with belongs in the record too.
/// In `continue` mode that round's history is rebuilt from the session, so an
/// instruction that never lands there is one the model never sees: the
/// transcript becomes a run of assistant messages with no account of why any
/// of them happened.
///
/// Returns any chat-history errors the caller should surface.
#[cfg(feature = "goal")]
pub(crate) fn record_goal_round_boundary(
    session: &mut Session,
    run: &mut AgentRunState,
    persistence_enabled: bool,
    next_prompt: &str,
    notice: impl FnMut(&str),
) -> Result<Vec<anyhow::Error>, anyhow::Error> {
    let settled = match run.pending_turn.take() {
        Some(pending) if persistence_enabled => {
            crate::session::storage::save_session_recovering(session, notice)?;
            pending.commit_side_effects(true)
        }
        _ => Vec::new(),
    };
    mark_main_turn_started(session, run, PendingMainTurn::capture(session, next_prompt));
    Ok(settled)
}

/// Records a freshly started interactive runner on the run state: its steering
/// handle, compaction-decision channel, event receiver and abort handle, then
/// marks the run live and signals the status integration. Every TUI path that
/// starts a main-agent run (typed turn, `/init`, the first `/loop` round, goal
/// rounds, mid-turn continuation) goes through this so a run's capabilities
/// never depend on which site started it.
pub(crate) fn adopt_started_runner(
    run: &mut AgentRunState,
    status_signals: Option<&crate::extras::status_signals::StatusSignals>,
    runner: crate::agent::runner::AgentRunner,
) {
    run.steering = Some(runner.steering);
    run.compaction_decision_tx = runner.compaction_decision_tx;
    run.agent_rx = Some(runner.event_rx);
    run.main_abort = Some(runner.abort_handle);
    run.is_running = true;
    if let Some(ss) = status_signals {
        ss.send_start();
    }
}

/// Builds the paused runner for a main-agent turn that starts from a prompt
/// string (`/init`, the first `/loop` round, goal rounds). The caller has
/// already prepared the run's question and instruction turns; this attaches
/// them, the session-bound agent settings, spend ledger, file-checkpoint
/// recorder (`checkpoint_index` is the message index the turn's edits are
/// recorded against) and a fresh budget carry.
pub(crate) async fn build_paused_main_runner(
    ui: &mut UiContext<'_>,
    run: &mut AgentRunState,
    agent: crate::provider::AnyAgent,
    prompt: String,
    history: std::sync::Arc<[rig::completion::Message]>,
    checkpoint_index: usize,
) -> crate::agent::runner::PausedAgentRunner {
    #[cfg(feature = "agent-skills")]
    let agent = agent.with_instruction_turn(run.instruction_turn.clone());
    let budget_carry = run.fresh_budget_carry();
    let question_turn = run.question_turn.clone();
    crate::startup::heap_future(|| {
        agent
            .with_main_session(ui.cfg, ui.session)
            .with_spend_for_session(ui.session, ui.cfg, crate::spend::RequestKind::Turn)
            .with_file_checkpoints(ui.session.file_checkpoints.recorder(
                &ui.session.id,
                checkpoint_index,
                ui.cli.no_session,
            ))
            .with_question_turn(question_turn)
            .with_budget_carry(budget_carry)
            .spawn_runner_paused(
                prompt,
                history,
                ui.cfg.retry.clone(),
                #[cfg(feature = "hooks")]
                None,
            )
    })
    .await
}

#[cfg(any(feature = "hooks", feature = "memory", feature = "subagents"))]
pub(crate) fn adopt_runner_hook_context(
    paused: &mut crate::agent::runner::PausedAgentRunner,
    pending: Option<&mut PendingMainTurn>,
    session: &mut Session,
) {
    let notices = paused.take_hook_context();
    if let Some(pending) = pending {
        pending.record_hook_context(session, notices);
    } else {
        for notice in notices {
            session.add_message(MessageRole::System, &notice);
        }
    }
}

pub(crate) fn mark_main_turn_started(
    session: &mut Session,
    run: &mut AgentRunState,
    pending_turn: PendingMainTurn,
) {
    if let Some(user) = pending_turn.user() {
        session.add_user_message(user.clone());
    } else {
        session.add_message(MessageRole::User, pending_turn.prompt());
    }
    run.pending_turn = Some(pending_turn);
    run.reactive_relief_used = false;
}

/// Records the common bookkeeping for a main turn only after its runner has
/// started. Startup auto-triggers and editor-submitted turns must use the same
/// path so rollback and chat history cannot drift apart.
pub(crate) fn record_started_main_turn(
    pending_turn: PendingMainTurn,
    run: &mut AgentRunState,
    ui: &mut UiContext<'_>,
) {
    // Only user-authored starts enter global input history. Internal main-run
    // prompts (such as the worktree merge controller) call
    // mark_main_turn_started directly and deliberately remain ineligible.
    mark_main_turn_started(ui.session, run, pending_turn);
    run.pending_turn
        .as_mut()
        .expect("main turn was just recorded")
        .record_started(ui.session.updated_at.clone());
}

pub(crate) fn rollback_pending_main_turn(
    run: &mut AgentRunState,
    session: &mut Session,
) -> Option<String> {
    run.pending_turn.take().map(|turn| turn.rollback(session))
}

pub(crate) fn pending_main_turn_has_progress(run: &AgentRunState, session: &Session) -> bool {
    run.pending_turn
        .as_ref()
        .is_some_and(|turn| turn.has_progress(session, &run.response_buf, &run.turn_trace))
}

/// Make an interrupted turn protocol-complete before committing its partial
/// transcript. This is infallible so callers can use it on error-unwind and
/// Ctrl-C paths without risking a second rollback-triggering failure.
pub(crate) fn preserve_pending_main_turn_progress(
    run: &mut AgentRunState,
    session: &mut Session,
) -> bool {
    let has_progress = pending_main_turn_has_progress(run, session);
    commit_pending_main_turn_progress(run, session, has_progress)
}

/// The second half of [`preserve_pending_main_turn_progress`], for callers that
/// decided `has_progress` before they aborted the run. An interrupt must abort
/// the task, kill its commands and retire the run first: a foreground command's
/// guard registers what it printed only when its future is dropped, and the
/// unresolved calls are closed from that text here (mini-agent-nvnkx.160).
pub(crate) fn commit_pending_main_turn_progress(
    run: &mut AgentRunState,
    session: &mut Session,
    has_progress: bool,
) -> bool {
    if !has_progress {
        return false;
    }

    let needs_trace_recap = run
        .pending_turn
        .as_ref()
        .is_some_and(|turn| !turn.has_recorded_turn_messages(session))
        && run.response_buf.trim().is_empty()
        && !run.turn_trace.is_empty();
    if let Some(turn) = run.pending_turn.as_ref() {
        turn.finalize_unresolved_tool_calls(session);
    }
    if !run.response_buf.trim().is_empty() {
        session.add_message(MessageRole::Assistant, &run.response_buf);
    } else if needs_trace_recap {
        let recap = format!(
            "[Interrupted turn progress]\n{}",
            run.turn_trace
                .iter()
                .map(compact_str::CompactString::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        );
        session.add_message(MessageRole::Assistant, &recap);
    }
    true
}

/// Record in the transcript that the turn was cut off by an interrupt or a
/// failure, so the next request does not read a truncated assistant message as
/// a finished one and does not re-run a call whose effects may already have
/// happened (mini-agent-sskdu.191). Not used when the turn continues after a
/// compaction, where nothing was cut off.
pub(crate) fn record_interrupted_turn_notice(session: &mut Session) {
    session.add_message(
        MessageRole::System,
        &crate::agent::input::host_instruction(
            "the previous turn was cut off",
            "The previous turn ended here before the model finished it (the user interrupted it, or it failed). Text above may be incomplete, and tool calls marked unknown may have run partially or completely: inspect the workspace before repeating them.",
        ),
    );
}

/// Persist only a settled session. Tool events mutate the live transaction,
/// but the disk snapshot remains at the pre-turn state until the turn reaches
/// one terminal success/failure/cancellation transition.
pub(crate) fn persist_session_if_settled(
    session: &mut Session,
    persistence_enabled: bool,
    run: &AgentRunState,
    mut notice: impl FnMut(&str),
) -> anyhow::Result<bool> {
    crate::session::storage::report_pending_save_notices(session, &mut notice);
    if !persistence_enabled {
        return Ok(false);
    }
    if let Some(turn) = run.pending_turn.as_ref() {
        // The snapshot stays at the pre-turn state, but a crash must not lose
        // the turn's tool calls: append them to the turn journal
        // (mini-agent-nvnkx.46). Native sessions have their own checkpoint.
        if run.native_owner.is_none() && session.native_history_snapshot().is_none() {
            crate::session::turn_journal::append(session, turn.base_message_len());
        }
        return Ok(false);
    }
    // Turn-end snapshots are serialized here and written off the UI task;
    // exit and session switch join them (see `flush_deferred_sessions`).
    crate::session::storage::save_session_deferred_recovering(session, notice)?;
    Ok(true)
}

/// Continuation prompt injected after a mid-turn compaction; shared with the
/// headless and ACP paths (mini-agent-sskdu.186).
const MID_TURN_CONTINUE_PROMPT: &str = crate::agent::runner::HEADLESS_CONTEXT_RELIEF_PROMPT;

/// Mid-turn auto-compaction (PR H). Invoked when real provider prompt pressure
/// (`CompletionCall` usage / context window) crosses
/// `mid_turn_compact_threshold`, and only when `compact_enabled` is true.
///
/// The runner reaches this function only after it has correlated every
/// in-flight tool result and emitted the exact structured interaction prefix.
/// The UI has already persisted those ordered call/result records, so
/// compaction summarizes the canonical session transcript instead of a capped
/// presentation trace. No tool future is aborted to create this boundary.
pub(crate) async fn mid_turn_compact_and_respawn(
    pressure: f64,
    interactions: &[rig::message::Message],
    renderer: &mut Renderer,
    run: &mut AgentRunState,
    ui: &mut UiContext<'_>,
    slash: &SlashState,
) -> anyhow::Result<()> {
    crate::startup::heap_future(|| {
        compact_and_respawn(Some(pressure), interactions, renderer, run, ui, slash)
    })
    .await
}

/// Reactive context relief (mini-agent-cj9oh): the provider rejected a request
/// for exceeding its context window, so compact regardless of the local
/// estimate (which may be wrong for an unknown window or a tokenizer mismatch)
/// and resume the turn once. The caller bounds this to once per turn.
pub(crate) async fn reactive_compact_and_respawn(
    interactions: &[rig::message::Message],
    renderer: &mut Renderer,
    run: &mut AgentRunState,
    ui: &mut UiContext<'_>,
    slash: &SlashState,
) -> anyhow::Result<()> {
    crate::startup::heap_future(|| {
        compact_and_respawn(None, interactions, renderer, run, ui, slash)
    })
    .await
}

/// A model/admission failure is recoverable at the turn boundary. Keep it
/// distinct from a renderer or runner-preparation failure for the App owner.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub(crate) struct ContextReliefFailure(anyhow::Error);

async fn compact_and_respawn(
    pressure: Option<f64>,
    interactions: &[rig::message::Message],
    renderer: &mut Renderer,
    run: &mut AgentRunState,
    ui: &mut UiContext<'_>,
    slash: &SlashState,
) -> anyhow::Result<()> {
    // The runner sent the boundary event and returned voluntarily. Dropping
    // its handle is bookkeeping, not cancellation of a tool or provider call.
    // Retain the old slot through every fallible preparation step. The App
    // failure transition can then recover it if rendering or respawn fails.
    let previous_steering = run.steering.clone();
    run.main_abort.take();
    run.is_running = false;
    run.agent_rx = None;
    run.compaction_decision_tx = None;
    run.pending_compaction_pressure = None;
    run.was_reasoning = false;

    tracing::debug!(
        structured_interactions = interactions.len(),
        "compacting at a protocol-complete runner boundary"
    );

    // Tool calls and results are already exact structured session records.
    // Preserve only an outstanding prose segment; never synthesize a tool
    // recap from `turn_trace`.
    let mut recap = String::new();
    if !run.response_buf.trim().is_empty() {
        recap.push_str(run.response_buf.trim());
    }
    // The open-todo block is not repeated here: compaction re-attaches it to
    // the summary itself (mini-agent-sskdu.236).
    let recap = recap.trim();
    if !recap.is_empty() {
        ui.session.add_message(MessageRole::Assistant, recap);
    }
    run.turn_trace.clear();
    run.response_buf.clear();
    run.response_start_block = None;
    run.agent_line_started = false;

    match pressure {
        Some(pressure) => renderer.write_line(
            &format!(
                "mid-turn context relief, restarting (at {}%)...",
                (pressure * 100.0).round() as u64
            ),
            Color::DarkGrey,
        )?,
        None => renderer.write_line(
            "the provider rejected the prompt as too long; compacting and retrying once...",
            Color::DarkGrey,
        )?,
    }

    // Measured provider pressure is authoritative even when the local
    // window-minus-reserve estimate is lower (mini-agent-p0h9g.3).
    let compactions_before = ui.session.compaction_count();
    crate::startup::heap_future(|| {
        crate::ui::slash::handle_compress_with_force(
            None,
            true,
            true,
            run,
            renderer,
            ui,
            slash.reasoning_enabled,
        )
    })
    .await
    .map_err(|error| {
        if error.is::<std::io::Error>() {
            error
        } else {
            ContextReliefFailure(error).into()
        }
    })?;
    // No old prefix is a legitimate no-op, not a successful relief. Continue
    // this prompt without repeatedly stopping at the same irreducible batch.
    // Compaction cannot touch the protected recent tail: when one tool batch
    // alone exceeds the window, shrink its largest results to previews
    // (mini-agent-xtrwg).
    let window = ui.session.context_window;
    let reserve = ui.cfg.resolve_reserve_tokens(
        &ui.session.model,
        crate::config::quick_models_map(ui.cfg),
        window,
    );
    let shrunk = ui
        .session
        .shrink_recent_tool_results_to_fit(window.saturating_sub(reserve));
    if shrunk > 0 {
        renderer.write_line(
            &format!(
                "shrank oversized recent tool results to previews (freed ~{shrunk} tokens); full output is saved on disk"
            ),
            Color::DarkGrey,
        )?;
    }
    run.mid_turn_compaction_disabled =
        ui.session.compaction_count() == compactions_before && shrunk == 0;

    // 4. Respawn on the compacted history with the continuation prompt.
    crate::startup::heap_future(|| ensure_agent(&mut run.agent, ui, slash.reasoning_enabled)).await;
    // Context relief may have rebuilt the agent; a self-paced `/cron` turn
    // keeps its `schedule_wakeup` across the respawn.
    crate::startup::heap_future(|| register_cron_wakeup(run)).await?;
    run.request_tool_results_cleared = ui
        .session
        .tool_results_cleared_for_retention(ui.cfg.resolve_keep_recent_tool_results());
    let history = crate::agent::runner::convert_history_shared_with_tool_result_retention(
        ui.session,
        ui.cfg.resolve_keep_recent_tool_results(),
    );
    let agent = crate::startup::heap_future(|| {
        std::future::ready(
            run.agent
                .as_ref()
                .unwrap()
                .clone()
                .with_main_session(ui.cfg, ui.session),
        )
    })
    .await;
    #[cfg(feature = "agent-skills")]
    let agent = agent.with_instruction_turn(run.instruction_turn.clone());
    let paused = crate::startup::heap_future(|| {
        agent
            .with_spend_for_session(ui.session, ui.cfg, crate::spend::RequestKind::Turn)
            .with_file_checkpoints(ui.session.file_checkpoints.recorder(
                &ui.session.id,
                ui.session.messages.len(),
                ui.cli.no_session,
            ))
            .with_question_turn(run.question_turn.clone())
            .with_budget_carry(std::sync::Arc::clone(&run.budget_carry))
            .spawn_runner_paused(
                MID_TURN_CONTINUE_PROMPT.to_string(),
                history,
                ui.cfg.retry.clone(),
                #[cfg(feature = "hooks")]
                None,
            )
    })
    .await;
    #[cfg(any(feature = "hooks", feature = "memory", feature = "subagents"))]
    let mut paused = paused;
    #[cfg(any(feature = "hooks", feature = "memory", feature = "subagents"))]
    adopt_runner_hook_context(&mut paused, run.pending_turn.as_mut(), ui.session);
    if let Some(text) = previous_steering
        .as_ref()
        .and_then(|steering| steering.pending_text())
    {
        paused
            .restore_steering_at_boundary(&text)
            .map_err(anyhow::Error::msg)?;
    }
    let runner = paused.start_interactive();
    adopt_started_runner(run, ui.status_signals.as_ref(), runner);
    if let Some(previous) = previous_steering {
        previous.take_pending();
    }
    Ok(())
}

/// Hard stop for a turn whose context cannot be brought under the mid-turn
/// ceiling even after a compaction. What remains is the irreducible floor
/// (system prompt, tool schemas, kept-recent transcript, reserved response
/// space), so compacting again is futile. Aborts the run and shows the user the
/// full arithmetic — the model and context-window combination is simply too
/// small to run the agentic loop on this task.
pub(crate) fn stop_turn_context_exhausted(
    prompt_tokens: u64,
    threshold: f64,
    renderer: &mut Renderer,
    ui: &UiContext,
    run: &mut AgentRunState,
) -> anyhow::Result<()> {
    if let Some(h) = run.main_abort.take() {
        h.abort();
    }
    run.is_running = false;
    run.agent_rx = None;
    run.compaction_decision_tx = None;
    run.pending_compaction_pressure = None;
    run.was_reasoning = false;
    run.agent_line_started = false;
    run.turn_trace.clear();
    run.response_buf.clear();
    run.response_start_block = None;
    if let Some(ss) = ui.status_signals.as_ref() {
        ss.send_stop();
    }

    renderer.write_line("error: not enough context to continue this turn.", C_ERROR)?;
    renderer.write_line(
        "Compaction ran, but the next prompt was still over the mid-turn ceiling. \
         Compacting again cannot help: what remains is the irreducible floor (system \
         prompt, tool schemas, the kept-recent transcript, and reserved response \
         space). Stopping the turn so the conversation is not corrupted.",
        Color::White,
    )?;
    renderer.write_line("", Color::White)?;
    for line in context_exhausted_report(
        prompt_tokens,
        threshold,
        ui.session.context_window,
        ui.cfg.resolve_reserve_tokens(
            &ui.session.model,
            crate::config::quick_models_map(ui.cfg),
            ui.session.context_window,
        ),
        ui.cfg.resolve_keep_recent_tokens(ui.session.context_window),
    ) {
        renderer.write_line(&line, Color::White)?;
    }
    Ok(())
}

/// Builds the math-and-guidance body for a context-exhaustion stop. Pure (no
/// I/O) so the arithmetic can be unit-tested. `window` must be non-zero (the
/// caller only reaches here after gating on `context_window > 0`).
pub(crate) fn context_exhausted_report(
    prompt_tokens: u64,
    threshold: f64,
    window: u64,
    reserve: u64,
    keep_recent: u64,
) -> Vec<String> {
    let ceiling = (threshold * window as f64) as u64;
    let pressure_pct = prompt_tokens as f64 / window as f64 * 100.0;
    let overflow = prompt_tokens.saturating_sub(ceiling);
    vec![
        format!("  context window .............. {window} tokens"),
        format!(
            "  mid-turn ceiling ............ {ceiling} tokens  ({:.0}% of window)",
            threshold * 100.0
        ),
        format!(
            "  prompt after compaction ..... {prompt_tokens} tokens  ({pressure_pct:.0}% of window)"
        ),
        format!("  overflow above ceiling ...... {overflow} tokens"),
        format!("  reserved for response ....... {reserve} tokens"),
        format!("  kept-recent budget .......... {keep_recent} tokens"),
        String::new(),
        "This model and context-window combination is too small to run mini-agent's \
         agentic loop on this task. To proceed you can:"
            .to_string(),
        "  - increase context_window (and the model server's real KV cache) so the \
         window clears the floor above;"
            .to_string(),
        format!(
            "  - raise mid_turn_compact_threshold above {pressure_pct:.0}% so this prompt \
             fits under the ceiling (trades safety for room: the real KV cache must still \
             hold {prompt_tokens}+ tokens);"
        ),
        "  - lower keep_recent_tokens or reserve_tokens to shrink the floor;".to_string(),
        "  - switch to a model/server with a larger context window, or split the task \
         into smaller pieces."
            .to_string(),
    ]
}

pub async fn run_interactive(
    ui: UiContext<'_>,
    agent: Option<AnyAgent>,
    ask_rx: Option<AskReceiver>,
    auto_trigger_msg: Option<String>,
    #[cfg(feature = "advisor")] handoff_rx: Option<crate::extras::advisor::HandoffReceiver>,
    #[cfg(feature = "hooks")] session_start_task: Option<
        tokio::task::JoinHandle<crate::extras::hooks::OwnedSessionStartContext>,
    >,
) -> anyhow::Result<()> {
    let mut app = crate::startup::heap_future(|| {
        app::App::new(
            ui,
            agent,
            ask_rx,
            auto_trigger_msg,
            #[cfg(feature = "advisor")]
            handoff_rx,
            #[cfg(feature = "hooks")]
            session_start_task,
        )
    })
    .await?;
    let result = app.run().await;
    app.teardown_owners().await;
    #[cfg(any(feature = "hooks", feature = "subagents"))]
    let result = result.and(crate::startup::heap_future(|| app.finish_session_end()).await);
    #[cfg(feature = "subagents")]
    let result = result.and(app.persist_background_state());
    app.shutdown_services().await;
    // Leaving the alternate screen takes the conversation with it, so tell the
    // user, on the restored primary screen, how to come back to it.
    let summary = app.exit_summary();
    drop(app);
    if let Some(summary) = summary {
        use std::io::IsTerminal;
        if io::stdout().is_terminal() && io::stderr().is_terminal() {
            eprintln!("{summary}");
        }
    }
    result
}

/// Plain text printed to the normal screen when the TUI exits: the session and
/// the exact command that resumes it, with the usage totals the status line
/// tracks. `None` for a session that was not saved or has no turn yet.
pub(crate) fn exit_summary(session: &Session, no_session: bool) -> Option<String> {
    let turns = session
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::User)
        .count();
    if no_session || turns == 0 {
        return None;
    }
    let title = if !session.name.is_empty() {
        Some(session.name.to_string())
    } else {
        session.generated_title.as_ref().map(ToString::to_string)
    };
    let title = title
        .map(|title| format!(" \"{}\"", crate::ui::events::sanitize_output(&title)))
        .unwrap_or_default();
    let mut usage = format!(
        "{turns} turn{}, {} in / {} out tokens",
        if turns == 1 { "" } else { "s" },
        session.total_input_tokens,
        session.total_output_tokens
    );
    // Interrupted streams are charged at an estimate; their tokens are in the
    // cost but not in the session totals, so name them (mini-agent-4zov7).
    let (estimated_in, estimated_out) = session.spend_account.estimated_tokens();
    if estimated_in + estimated_out > 0 {
        usage.push_str(&format!(
            " (+{estimated_in} in / +{estimated_out} out estimated for interrupted requests)"
        ));
    }
    let cost = session.recorded_total_cost();
    if cost > 0.0 {
        let marker = if session.cost_is_incomplete() {
            "+?"
        } else {
            ""
        };
        usage.push_str(&format!(", ${cost:.4}{marker}"));
    }
    Some(format!(
        "Session {}{title}: {usage}\nResume it with: mini-agent --session {}   (or: mini-agent -c for the most recent)",
        session.id.chars().take(8).collect::<String>(),
        session.id
    ))
}

#[cfg(test)]
mod exit_summary_tests {
    use super::*;

    #[test]
    fn a_saved_session_with_a_turn_prints_the_resume_command_and_totals() {
        let mut session = Session::new("p", "m", 1000, "my session");
        assert!(exit_summary(&session, false).is_none(), "no turn yet");
        session.add_message(MessageRole::User, "hi");
        session.total_input_tokens = 1200;
        session.total_output_tokens = 300;
        let text = exit_summary(&session, false).unwrap();
        assert!(
            text.contains(&format!("mini-agent --session {}", session.id)),
            "{text}"
        );
        assert!(
            text.contains("\"my session\"") && text.contains("1 turn, 1200 in / 300 out"),
            "{text}"
        );
        assert!(
            exit_summary(&session, true).is_none(),
            "unsaved sessions cannot be resumed"
        );
    }
}

#[cfg(feature = "advisor")]
async fn read_handoff_response(
    user_rx: &mut mpsc::Receiver<UserEvent>,
    deferred: &mut VecDeque<UserEvent>,
    reply: &mut tokio::sync::oneshot::Sender<String>,
    mut render_preview: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<String> {
    let mut buffer = String::new();
    loop {
        let event = tokio::select! {
            biased;
            _ = reply.closed() => return Ok(String::new()),
            event = user_rx.recv() => match event {
                Some(event) => event,
                None => return Ok(String::new()),
            },
        };
        match event {
            UserEvent::Key(key) => {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('c' | 'C' | 'd' | 'D'))
                {
                    return Ok(String::new());
                }
                if !matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) {
                    continue;
                }
                match key.code {
                    KeyCode::Enter => return Ok(buffer),
                    KeyCode::Esc => return Ok(String::new()),
                    KeyCode::Char(c) => buffer.push(c),
                    KeyCode::Backspace => {
                        buffer.pop();
                    }
                    _ => continue,
                }
            }
            UserEvent::Paste(text) => buffer.push_str(&text),
            event => {
                deferred.push_back(event);
                continue;
            }
        }
        render_preview(&sanitize_output(&buffer))?;
    }
}

#[cfg(feature = "advisor")]
pub(crate) async fn handle_human_handoff(
    mut req: crate::extras::advisor::HandoffRequest,
    renderer: &mut Renderer,
    user_rx: &mut mpsc::Receiver<UserEvent>,
    deferred: &mut VecDeque<UserEvent>,
    run: &mut AgentRunState,
) -> anyhow::Result<()> {
    if req.reply.is_closed() {
        return Ok(());
    }
    run.was_reasoning = false;
    if run.agent_line_started {
        renderer.write_line("", Color::White)?;
        run.agent_line_started = false;
    }

    renderer.write_line("[handoff] Model requests your guidance:", C_HANDOFF)?;
    for line in req.question.lines() {
        renderer.write_line(&format!("  | {}", sanitize_output(line)), C_HANDOFF)?;
    }
    renderer.write_line("", C_HANDOFF)?;
    renderer.write_line(
        "  Type or paste your response and press Enter (ESC or Ctrl-C to cancel):",
        C_HANDOFF,
    )?;

    let response = read_handoff_response(user_rx, deferred, &mut req.reply, |preview| {
        renderer.write_line(&format!("  > {preview}"), C_HANDOFF)
    })
    .await?;

    if response.is_empty() {
        renderer.write_line("  [cancelled]", C_HANDOFF)?;
    } else {
        renderer.write_line(
            &format!("  [sent: {}]", sanitize_output(&response)),
            C_HANDOFF,
        )?;
    }
    renderer.write_line("", Color::White)?;

    let _ = req.reply.send(response);
    Ok(())
}

#[cfg(all(test, feature = "goal"))]
mod goal_round_boundary_tests {
    use super::*;

    /// Every goal round is a turn in the record.
    ///
    /// The user's turn stays pending for the whole goal, so the ordinary
    /// "persist once the turn settles" path returned false on every round and
    /// nothing reached disk until the goal stopped. And the instruction each
    /// round was launched with was never written down at all, so a `continue`
    /// round rebuilt its history from the session and found a run of assistant
    /// messages with no account of why any of them happened.
    #[test]
    fn a_round_boundary_settles_the_finished_turn_and_records_the_next_prompt() {
        let mut session = Session::new("openrouter", "test", 128_000, "");
        session.add_message(MessageRole::User, "start the work");
        session.add_message(MessageRole::Assistant, "round one done");

        let mut run = AgentRunState {
            pending_turn: Some(PendingMainTurn::capture(&session, "start the work")),
            ..AgentRunState::default()
        };

        // Persistence is off in this test, so the save is skipped; the record
        // keeping either side of it is what this covers.
        let errors = record_goal_round_boundary(
            &mut session,
            &mut run,
            false,
            "Verification failed, so the goal is not met yet:\ncargo test",
            |_| {},
        )
        .expect("the boundary is recorded");
        assert!(errors.is_empty());

        assert!(
            run.pending_turn.is_some(),
            "the next round opens its own transaction, so its own failure rolls back"
        );
        assert_eq!(
            run.pending_turn.as_ref().map(PendingMainTurn::prompt),
            Some("Verification failed, so the goal is not met yet:\ncargo test"),
        );

        let last = session.messages.last().expect("a message was added");
        assert_eq!(last.role, MessageRole::User);
        assert!(
            last.content.contains("Verification failed"),
            "the gate's instruction is in the record the next round reads: {}",
            last.content
        );
    }
}

#[cfg(all(test, feature = "advisor"))]
mod handoff_input_tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use tokio::sync::oneshot;

    fn key(code: KeyCode) -> UserEvent {
        UserEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[tokio::test]
    async fn editing_and_paste_preserve_exact_reply_and_defer_background_events() {
        let (tx, mut rx) = mpsc::channel(10);
        let (mut reply, reply_rx) = oneshot::channel();
        let pasted = "Привет\n\x1b[31mred\x1b[0m";
        for event in [
            UserEvent::Resize,
            UserEvent::Paste(pasted.into()),
            key(KeyCode::Char('界')),
            key(KeyCode::Backspace),
            UserEvent::LinkOpenFailed("open failed".into()),
            UserEvent::Key(KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::SHIFT)),
            key(KeyCode::Enter),
            UserEvent::ScrollDown,
        ] {
            tx.send(event).await.unwrap();
        }
        drop(tx);
        let mut deferred = VecDeque::from([UserEvent::ScrollUp]);
        let mut previews = Vec::new();
        let response = read_handoff_response(&mut rx, &mut deferred, &mut reply, |text| {
            previews.push(text.to_owned());
            Ok(())
        })
        .await
        .unwrap();
        reply.send(response).unwrap();
        assert_eq!(reply_rx.await.unwrap(), format!("{pasted}Z"));
        assert_eq!(previews.last().unwrap(), "Привет\nredZ");
        assert!(previews.iter().all(|text| !text.contains('\x1b')));
        assert!(matches!(deferred.pop_front(), Some(UserEvent::ScrollUp)));
        assert!(matches!(deferred.pop_front(), Some(UserEvent::Resize)));
        assert!(
            matches!(deferred.pop_front(), Some(UserEvent::LinkOpenFailed(s)) if s == "open failed")
        );
        assert!(deferred.is_empty());
        assert!(matches!(rx.try_recv(), Ok(UserEvent::ScrollDown)));
    }

    #[tokio::test]
    async fn interrupts_cancel_and_unrelated_shortcuts_cannot_edit_or_submit() {
        let mut cases = vec![(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), "")];
        for c in ['c', 'C', 'd', 'D'] {
            for modifiers in [
                KeyModifiers::CONTROL,
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ] {
                cases.push((KeyEvent::new(KeyCode::Char(c), modifiers), ""));
            }
        }
        for event in [
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT),
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Esc, KeyModifiers::ALT),
            KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
            KeyEvent::new_with_kind(
                KeyCode::Char('x'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            ),
            KeyEvent::new_with_kind(KeyCode::Char('x'), KeyModifiers::NONE, KeyEventKind::Repeat),
        ] {
            cases.push((event, "draft"));
        }
        for (event, expected) in cases {
            let (tx, mut rx) = mpsc::channel(4);
            let (mut reply, _reply_rx) = oneshot::channel();
            tx.send(UserEvent::Paste("draft".into())).await.unwrap();
            tx.send(UserEvent::Key(event)).await.unwrap();
            tx.send(key(KeyCode::Enter)).await.unwrap();
            tx.send(UserEvent::ScrollDown).await.unwrap();
            drop(tx);
            let mut deferred = VecDeque::new();
            assert_eq!(
                read_handoff_response(&mut rx, &mut deferred, &mut reply, |_| Ok(()))
                    .await
                    .unwrap(),
                expected,
                "{event:?}"
            );
            assert!(deferred.is_empty());
            if expected.is_empty() {
                assert!(matches!(rx.try_recv(), Ok(UserEvent::Key(k)) if k.code == KeyCode::Enter));
            }
            assert!(matches!(rx.try_recv(), Ok(UserEvent::ScrollDown)));
        }
    }

    #[tokio::test]
    async fn closed_input_cancels_partial_response_and_preview_errors_propagate() {
        for render_fails in [false, true] {
            let (tx, mut rx) = mpsc::channel(2);
            let (mut reply, _reply_rx) = oneshot::channel();
            tx.send(UserEvent::Resize).await.unwrap();
            tx.send(UserEvent::Paste("unfinished".into()))
                .await
                .unwrap();
            drop(tx);
            let mut deferred = VecDeque::new();
            let result = read_handoff_response(&mut rx, &mut deferred, &mut reply, |_| {
                if render_fails {
                    Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed display"))
                } else {
                    Ok(())
                }
            })
            .await;
            if render_fails {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
            } else {
                assert_eq!(result.unwrap(), "");
            }
            assert!(matches!(deferred.pop_front(), Some(UserEvent::Resize)));
            assert!(deferred.is_empty());
        }
    }

    #[tokio::test]
    async fn requester_cancellation_wakes_prompt_without_consuming_later_input() {
        for already_closed in [false, true] {
            let (tx, mut rx) = mpsc::channel(2);
            let (mut reply, reply_rx) = oneshot::channel();
            let mut receiver = Some(reply_rx);
            let mut deferred = VecDeque::new();
            if already_closed {
                drop(receiver.take());
            }
            {
                let response =
                    read_handoff_response(&mut rx, &mut deferred, &mut reply, |_| Ok(()));
                tokio::pin!(response);
                if !already_closed {
                    // Poll into a pending receive before cancelling the requesting task.
                    tokio::select! {
                        biased;
                        result = &mut response => panic!("live prompt finished early: {result:?}"),
                        _ = std::future::ready(()) => {}
                    }
                    drop(receiver.take());
                }
                tx.send(key(KeyCode::Char('n'))).await.unwrap();
                assert_eq!(
                    tokio::time::timeout(Duration::from_secs(1), &mut response)
                        .await
                        .expect("orphaned prompt must close")
                        .unwrap(),
                    ""
                );
            }
            assert!(matches!(rx.try_recv(), Ok(UserEvent::Key(k)) if k.code == KeyCode::Char('n')));
            assert!(deferred.is_empty());
        }
    }
}

#[cfg(test)]
mod reader_error_tests {
    use super::*;

    #[test]
    fn input_errors_back_off_instead_of_spinning_or_stopping() {
        let mut errors = ReaderErrors::default();
        let first = errors.on_error();
        let second = errors.on_error();
        assert_eq!(first, ReaderErrorAction::Retry(Duration::from_millis(10)));
        assert_eq!(second, ReaderErrorAction::Retry(Duration::from_millis(20)));
        for _ in 0..10 {
            assert!(
                matches!(errors.on_error(), ReaderErrorAction::Retry(d) if d <= Duration::from_millis(500))
            );
        }
        errors.on_success();
        assert_eq!(
            errors.on_error(),
            ReaderErrorAction::Retry(Duration::from_millis(10)),
            "a successful read resets the backoff"
        );
    }

    #[test]
    fn a_persistent_input_failure_eventually_gives_up() {
        let mut errors = ReaderErrors::default();
        let actions: Vec<_> = (0..ReaderErrors::MAX_CONSECUTIVE)
            .map(|_| errors.on_error())
            .collect();
        assert_eq!(actions.last(), Some(&ReaderErrorAction::GiveUp));
        assert!(
            actions[..actions.len() - 1]
                .iter()
                .all(|action| matches!(action, ReaderErrorAction::Retry(_)))
        );
    }
}

#[cfg(test)]
mod paste_followup_tests {
    use super::*;

    #[test]
    fn paste_followup_retains_startup_replay_and_detects_its_pending_key_without_io() {
        let original = VecDeque::from([
            event::Event::Resize(80, 24),
            event::Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char('雪'),
                KeyModifiers::NONE,
            )),
            event::Event::Paste("two\nlines".into()),
        ]);
        let mut pending = original.clone();
        assert!(queue_paste_followups(&mut pending, PASTE_BURST_WINDOW));
        assert_eq!(pending, original);
        let mut burst = PasteBurst::default();
        assert_eq!(
            burst.on_enter(queue_paste_followups(&mut pending, Duration::ZERO)),
            EnterVerdict::Newline
        );
    }

    #[test]
    fn typed_enter_skips_the_paste_peek_but_a_keystream_enter_waits_for_it() {
        let start = Instant::now();
        let mut burst = PasteBurst::default();
        // No key yet, or the previous key long ago: only queued input counts.
        assert_eq!(burst.enter_peek_window(start), Duration::ZERO);
        burst.on_input(start, true);
        assert_eq!(
            burst.enter_peek_window(start + Duration::from_millis(250)),
            Duration::ZERO
        );
        // A key microseconds before the Enter is how an unbracketed paste
        // arrives: keep the full heuristic window.
        assert_eq!(
            burst.enter_peek_window(start + Duration::from_millis(1)),
            PASTE_BURST_WINDOW
        );
        // Mouse or resize events do not make an Enter look pasted.
        let later = start + Duration::from_secs(5);
        burst.on_input(later, false);
        assert_eq!(burst.enter_peek_window(later), Duration::ZERO);
    }

    #[test]
    fn idle_poll_lengthens_once_input_goes_quiet() {
        let start = Instant::now();
        let mut burst = PasteBurst::default();
        assert_eq!(burst.wait_timeout_at(start), IDLE_POLL_QUIET);
        burst.on_input(start, true);
        assert_eq!(burst.wait_timeout_at(start), IDLE_POLL);
        assert_eq!(
            burst.wait_timeout_at(start + IDLE_RAMP - Duration::from_millis(1)),
            IDLE_POLL
        );
        assert_eq!(burst.wait_timeout_at(start + IDLE_RAMP), IDLE_POLL_QUIET);
        assert_eq!(burst.on_enter(true), EnterVerdict::Newline);
        assert_eq!(burst.wait_timeout_at(start + IDLE_RAMP), PASTE_BURST_WINDOW);
    }

    #[test]
    fn input_reader_signals_completion_without_polling() {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let reader = InputReader::spawn(move || {
            let _ = wait.recv();
        });
        assert!(!reader.wait_finished(Duration::from_millis(5)));
        release.send(()).unwrap();
        assert!(reader.wait_finished(Duration::from_secs(2)));
        // Repeated waits after completion return at once.
        assert!(reader.wait_finished(Duration::from_secs(2)));
        reader.join();
        let panicking = InputReader::spawn(|| panic!("reader failed"));
        assert!(panicking.wait_finished(Duration::from_secs(2)));
        panicking.join();
    }

    #[test]
    fn only_key_presses_extend_an_unbracketed_paste_burst() {
        assert!(!event_counts_as_paste_followup(&event::Event::Resize(
            80, 24
        )));
        assert!(!event_counts_as_paste_followup(&event::Event::Paste(
            "payload".into()
        )));
        assert!(event_counts_as_paste_followup(&event::Event::Key(
            crossterm::event::KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)
        )));
    }
}

#[cfg(all(test, feature = "goal", feature = "git-worktree"))]
mod goal_plan_workspace_tests {
    use super::*;

    /// `/loop` then `/worktree`: later rounds read the new workspace's plan,
    /// which is seeded from the original when it has none, and an existing
    /// plan there is never overwritten (mini-agent-mw7ae).
    #[test]
    fn a_running_loop_reads_the_plan_of_the_workspace_it_moved_to() {
        let root = std::env::temp_dir().join(format!("mini-agent-mw7ae-{}", uuid::Uuid::new_v4()));
        let original = root.join("repo");
        let linked = root.join("linked");
        std::fs::create_dir_all(&original).unwrap();
        std::fs::create_dir_all(&linked).unwrap();
        std::fs::write(original.join("LOOP_PLAN.md"), "- [x] step one\n").unwrap();

        let store = crate::extras::goal::GoalStore::default();
        let mut goal = crate::extras::goal::Goal::new("iterate", Vec::new()).unwrap();
        goal.context_file = Some(original.join("LOOP_PLAN.md"));
        store.set(goal, false).unwrap();

        move_goal_plan_to_workspace(&store, &original, &linked);
        let plan = linked.join("LOOP_PLAN.md");
        assert_eq!(store.snapshot().unwrap().context_file, Some(plan.clone()));
        assert_eq!(std::fs::read_to_string(&plan).unwrap(), "- [x] step one\n");
        let prompt = crate::extras::goal::driver::first_round_prompt(&store.snapshot().unwrap());
        assert!(prompt.contains(&plan.display().to_string()), "{prompt}");

        // The agent edits the new workspace's plan; moving back and forth
        // again never overwrites a plan the destination already has.
        std::fs::write(&plan, "- [x] step two\n").unwrap();
        move_goal_plan_to_workspace(&store, &linked, &original);
        assert_eq!(
            std::fs::read_to_string(original.join("LOOP_PLAN.md")).unwrap(),
            "- [x] step one\n"
        );
        move_goal_plan_to_workspace(&store, &original, &linked);
        assert_eq!(std::fs::read_to_string(&plan).unwrap(), "- [x] step two\n");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod main_start_budget_carry_tests {
    use super::*;

    /// A chain phase (plan -> build) continues the user turn but is a brand-new
    /// runner after the previous phase ended, so it must not inherit the
    /// previous phase's spent turns and tokens (mini-agent-xorxl.5).
    #[test]
    fn chain_continuation_starts_with_a_fresh_budget_scope() {
        let mut run = AgentRunState::default();
        let previous = std::sync::Arc::clone(&run.budget_carry);
        for origin in [
            crate::question::QuestionOrigin::ContinueUserTurn,
            crate::question::QuestionOrigin::NewUserTurn,
            crate::question::QuestionOrigin::Scheduled,
        ] {
            run.mid_turn_compaction_disabled = true;
            run.awaiting_compaction_relief = true;
            let carry = main_start_budget_carry(&mut run, origin);
            assert!(!run.mid_turn_compaction_disabled && !run.awaiting_compaction_relief);
            assert!(!std::sync::Arc::ptr_eq(&carry, &previous));
            assert!(std::sync::Arc::ptr_eq(&carry, &run.budget_carry));
            run.budget_carry = std::sync::Arc::clone(&previous);
        }
    }
}

#[cfg(test)]
mod compaction_cancel_tests {
    use super::*;

    #[test]
    fn only_esc_and_ctrl_c_cancel_a_compaction() {
        // mini-agent-sskdu.232
        let key = |code, modifiers| crossterm::event::KeyEvent::new(code, modifiers);
        assert!(is_compaction_cancel_key(&key(
            KeyCode::Esc,
            KeyModifiers::NONE
        )));
        assert!(is_compaction_cancel_key(&key(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL
        )));
        assert!(!is_compaction_cancel_key(&key(
            KeyCode::Char('c'),
            KeyModifiers::NONE
        )));
        assert!(!is_compaction_cancel_key(&key(
            KeyCode::Enter,
            KeyModifiers::NONE
        )));
    }

    #[tokio::test]
    async fn a_registered_compaction_is_woken() {
        let cancel = CompactionCancel::begin();
        cancel.0.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(1), cancel.cancelled())
            .await
            .expect("a notified compaction wakes");
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    #[tokio::test]
    async fn notices_reach_the_channel_without_blocking() {
        let slot = std::sync::Mutex::new(None);
        assert!(!post_notice_to(&slot, "nobody listens".into()));
        let (tx, mut rx) = mpsc::channel::<UserEvent>(1);
        *slot.lock().unwrap() = Some(tx);
        assert!(post_notice_to(&slot, "internal task panicked".into()));
        assert!(
            matches!(rx.recv().await, Some(UserEvent::Notice(line)) if line.contains("panicked"))
        );
        // A full channel drops the line instead of blocking the panicking thread.
        assert!(post_notice_to(&slot, "a".into()));
        assert!(!post_notice_to(&slot, "b".into()));
    }
}
