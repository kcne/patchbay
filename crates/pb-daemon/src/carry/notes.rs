//! Milestone notes (D53): the lines a workflow phase's events make for the
//! Conductor. Made as an event is recorded, never as the log is folded, so a
//! restart tells nothing again.

use std::mem;

use pb_core::{AskKind, Driver, Milestone, PatchEvent, PhaseNumber, RunKey, Why};

use super::{CarriedPatch, why_text};

/// What every note's first line starts with, which tells it from the person's
/// own message.
pub(crate) const NOTE: &str = "[patchbay] ";

/// How much of a handoff a note quotes.
const QUOTED: usize = 2048;

/// What the events of one `append_to` are told against: the patch before them.
pub(super) struct Before {
    phase_done: bool,
    started: bool,
}

impl CarriedPatch {
    /// The notes made since the last take.
    pub(crate) fn take_notes(&mut self) -> Vec<String> {
        mem::take(&mut self.notes)
    }

    /// What `note` needs from before `event` is applied.
    pub(super) fn before(&self, event: &PatchEvent) -> Before {
        let started = match event {
            PatchEvent::TerminalStarted { key, .. } => self
                .transcripts
                .get(key)
                .is_some_and(|run| run.started.is_some()),
            _ => false,
        };
        Before {
            phase_done: self.phase_done,
            started,
        }
    }

    /// Keeps the note `event`, just applied, makes, if the phase's
    /// `[conductor]` lists its milestone.
    pub(super) fn note(&mut self, event: &PatchEvent, before: &Before, warn: &mut dyn FnMut(&str)) {
        let finished = self.phase_done && !before.phase_done;
        match event {
            PatchEvent::TerminalStarted { key, .. } if !before.started => {
                let text = format!("{NOTE}{} started", self.run_name(key));
                self.keep_note(Milestone::StepStarted, text);
            }
            PatchEvent::RunDone { key, outcome, .. } => {
                let mut text = format!("{NOTE}{} finished", self.run_name(key));
                if let Some(outcome) = outcome {
                    text.push_str(&format!(": {outcome}"));
                }
                let handoff = self
                    .handoffs
                    .get(key)
                    .and_then(Option::as_deref)
                    .and_then(|path| self.handoff_text(path, warn));
                if let Some(handoff) = handoff {
                    text.push('\n');
                    text.push_str(&quoted(&handoff));
                }
                self.keep_note(Milestone::StepFinished, text);
            }
            PatchEvent::AskOpened {
                kind,
                run,
                why,
                text,
                ..
            } => {
                let note = self.ask_note(*kind, run.as_ref(), why.as_ref(), text);
                self.keep_note(Milestone::AskOpened, note);
            }
            // One that finished was told as it did.
            PatchEvent::PhaseEnded { phase, .. } if !before.phase_done => {
                let text = format!("{NOTE}phase {} ended", number(*phase));
                self.keep_note(Milestone::PhaseEnded, text);
            }
            _ => {}
        }
        // After the run's own note: its end is what finished the phase.
        if finished && let Some(phase) = self.phase {
            let text = format!("{NOTE}phase {} finished", number(phase));
            self.keep_note(Milestone::PhaseEnded, text);
        }
    }

    fn keep_note(&mut self, milestone: Milestone, text: String) {
        // A session phase's runs are the Conductor's own turns.
        let Some(Driver::Workflow(workflow)) = &self.driver else {
            return;
        };
        let listed = workflow
            .workflow()
            .conductor
            .as_ref()
            .is_none_or(|table| table.milestones.contains(&milestone));
        if listed {
            self.notes.push(text);
        }
    }

    /// `p1/impl#2 (Implement)`, the label only for a step that has one.
    fn run_name(&self, key: &RunKey) -> String {
        let label = key.path.last().and_then(|segment| {
            let workflow = self.workflow.as_ref()?.workflow();
            workflow.step(&segment.step)?.label()
        });
        match label {
            Some(label) => format!("{key} ({label})"),
            None => key.to_string(),
        }
    }

    fn ask_note(
        &self,
        kind: AskKind,
        run: Option<&RunKey>,
        why: Option<&Why>,
        text: &str,
    ) -> String {
        let mut note = format!("{NOTE}ask opened: {kind}");
        if let Some(why) = why {
            note.push_str(&format!(", {}", why_text(why)));
        }
        if let Some(run) = run {
            note.push_str(&format!(" on {}", self.run_name(run)));
        }
        if let Some(line) = text.lines().next() {
            note.push_str(&format!(": {line}"));
        }
        note
    }
}

/// The bare number: a `PhaseNumber` displays as `p1`.
fn number(phase: PhaseNumber) -> String {
    phase.to_string().trim_start_matches('p').to_string()
}

/// `handoff`, cut at [`QUOTED`] bytes, on a character's edge.
fn quoted(handoff: &str) -> String {
    let handoff = handoff.trim_end();
    if handoff.len() <= QUOTED {
        return handoff.to_string();
    }
    let end = handoff.floor_char_boundary(QUOTED);
    format!(
        "{}\n(cut: read the rest with the `handoff` tool)",
        &handoff[..end]
    )
}
