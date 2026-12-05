//! Two-key chord sequences (`ctrl+x ctrl+s`) and the `send_queue` action
//! (mini-agent-w72re).
//!
//! The first key of a configured sequence is held for [`CHORD_WINDOW`]. The
//! next key either completes the sequence (both keys are consumed) or is
//! processed as an ordinary key, so Esc and typing are never swallowed.
use super::*;
use std::time::{Duration, Instant};

/// How long a pending prefix key waits for its second key.
pub(super) const CHORD_WINDOW: Duration = Duration::from_millis(1500);

/// What the chord layer did with a key event.
pub(super) enum ChordOutcome {
    /// The key was consumed (prefix armed, or sequence run).
    Consumed,
    /// Process the key as usual.
    Pass,
}

impl App<'_> {
    /// Whether a key may start or finish a sequence now: no prompt, picker or
    /// search owns the keyboard.
    fn chords_available(&self) -> bool {
        self.permission_prompt.is_none()
            && self.question_prompt.is_none()
            && self.renderer.chain_prompt.is_none()
            && !self.renderer.chain_but_mode
            && self.transcript_search.is_none()
            && !self.input.picker.as_ref().is_some_and(Picker::active)
    }

    /// Resolve a pending prefix or arm a new one. Run before the ordinary key
    /// handling of a `UserEvent::Key`.
    pub(super) fn chord_event(&mut self, key: KeyEvent) -> anyhow::Result<ChordOutcome> {
        if key.kind == crossterm::event::KeyEventKind::Release {
            return Ok(ChordOutcome::Pass);
        }
        let pending = self.pending_chord.take();
        if !self.chords_available() {
            return Ok(ChordOutcome::Pass);
        }
        if let Some((first, at)) = pending {
            if at.elapsed() <= CHORD_WINDOW
                && let Some(action) = self.input.keybindings.sequence_action(first, key)
            {
                self.renderer.clear_notice();
                self.run_chord_action(action)?;
                self.refresh()?;
                return Ok(ChordOutcome::Consumed);
            }
            self.renderer.clear_notice();
        }
        if self.input.keybindings.is_prefix(key) {
            self.pending_chord = Some((key, Instant::now()));
            self.renderer
                .show_notice("waiting for the second key of the chord...", C_TOOL);
            self.refresh()?;
            return Ok(ChordOutcome::Consumed);
        }
        Ok(ChordOutcome::Pass)
    }

    fn run_chord_action(&mut self, action: KeyAction) -> anyhow::Result<()> {
        if action == KeyAction::SendQueue {
            self.send_queue_now()?;
        }
        Ok(())
    }

    /// Deliver the queued prompts to the running turn as steering, in order,
    /// each as its own user message at the next tool-batch boundary. Items
    /// that cannot be delivered stay queued with the reason shown.
    pub(super) fn send_queue_now(&mut self) -> anyhow::Result<()> {
        if self.run.pending_inputs.is_empty() {
            self.renderer.show_notice("queue is empty", C_TOOL);
            return Ok(());
        }
        if !self.run.is_running {
            self.renderer
                .show_notice("nothing running; queued inputs start automatically", C_TOOL);
            return Ok(());
        }
        let mut sent = 0usize;
        let mut stopped: Option<&str> = None;
        while let Some(text) = self.run.pending_inputs.front() {
            #[cfg(feature = "subagents")]
            if !matches!(
                crate::context::mentions::parse_agent_mentions(text, Some(&self.ui.workspace)),
                Ok(None)
            ) {
                stopped = Some("a queued input routes to an @agent and stays queued");
                break;
            }
            let result = self
                .run
                .steering
                .as_ref()
                .ok_or("this run does not accept steering")
                .and_then(|steering| steering.submit(text));
            match result {
                Ok(()) => {
                    self.run.pending_inputs.pop_front();
                    sent += 1;
                }
                Err(reason) => {
                    stopped = Some(reason);
                    break;
                }
            }
        }
        if sent > 0 {
            let noun = if sent == 1 { "input" } else { "inputs" };
            self.renderer.write_line(
                &format!("steering pending ({sent} queued {noun} sent at the next tool boundary)"),
                C_TOOL,
            )?;
        }
        if let Some(reason) = stopped {
            let left = self.run.pending_inputs.len();
            self.renderer
                .write_line(&format!("{reason}; {left} still queued"), C_ERROR)?;
        }
        Ok(())
    }
}
