//! Milestone notes (D53): the lines a workflow phase's events make for the
//! Conductor. Made as an event is recorded, never as the log is folded, so a
//! restart tells nothing again. Kept in a file until the Conductor takes them,
//! so a daemon that ends loses none. A patch with a parent also makes notes for
//! its parent's Conductor: it asks, or it finished.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::{fs, io};

use pb_core::{AskKind, Driver, Milestone, PatchEvent, PatchId, PhaseNumber, RunKey, Why};
use serde_json::{Value, json};

use super::{CarriedPatch, why_text};

/// What every note's first line starts with, which tells it apart from anything
/// else the Conductor is told.
const NOTE: &str = "[patchbay] ";

/// What a child patch's note starts with, which its parent's Conductor keeps
/// and is held by, whatever the phase and its `[conductor]` say.
const CHILD: &str = "[patchbay] patch ";

/// Whether `note` is a child patch's.
pub(crate) fn of_a_child(note: &str) -> bool {
    note.starts_with(CHILD)
}

/// How much of a handoff a note quotes.
const QUOTED: usize = 2048;

/// The file a patch's notes wait in, in its Conductor's folder. The patch's
/// actor owns it while it lives; with none, the registry adds a child's notes.
#[derive(Debug, Clone)]
pub(crate) struct Queue {
    file: PathBuf,
}

/// What the file holds, oldest first.
#[derive(Debug, Default)]
pub(crate) struct Kept {
    /// Still to be handed to a wake hook.
    pub(crate) pending: Vec<String>,
    /// Handed to one, and not yet told of.
    pub(crate) released: Vec<String>,
    /// A child patch's was handed to one, and the person hasn't typed since.
    /// Written only while it is so.
    pub(crate) held_by_child: bool,
}

impl Queue {
    pub(crate) fn in_folder(folder: &Path) -> Self {
        Self {
            file: folder.join("notes.json"),
        }
    }

    /// That of the patch whose log is at `log`.
    pub(crate) fn beside(log: &Path) -> Self {
        Self::in_folder(&log.with_file_name("conductor"))
    }

    /// That of `patch`, in the daemon's `data` folder.
    pub(crate) fn of_patch(data: &Path, patch: PatchId) -> Self {
        let folder = data.join("patches").join(patch.to_string());
        Self::in_folder(&folder.join("conductor"))
    }

    /// Adds `notes`, to be handed to a wake hook.
    pub(crate) fn add(&self, notes: impl IntoIterator<Item = String>) {
        self.update(|kept| kept.pending.extend(notes));
    }

    pub(crate) fn read(&self) -> Kept {
        let kept = match fs::read(&self.file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::from),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Value::Null),
            Err(error) => Err(error),
        };
        let kept: Value = kept.unwrap_or_else(|error| {
            tracing::warn!(
                "couldn't read the notes at {}: {error}",
                self.file.display()
            );
            Value::Null
        });
        let list = |name: &str| {
            let notes = kept[name].as_array().into_iter().flatten();
            notes
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        };
        Kept {
            pending: list("pending"),
            released: list("released"),
            held_by_child: kept["held_by_child"] == true,
        }
    }

    /// Changes what the file holds. It is written aside and renamed over, and a
    /// failure is only logged: a note is no reason to stop a patch.
    pub(crate) fn update<T>(&self, change: impl FnOnce(&mut Kept) -> T) -> T {
        let mut kept = self.read();
        let out = change(&mut kept);
        let mut text = json!({"pending": kept.pending, "released": kept.released});
        if kept.held_by_child {
            text["held_by_child"] = Value::Bool(true);
        }
        let aside = self.file.with_extension("tmp");
        let written = match self.file.parent() {
            Some(folder) => fs::create_dir_all(folder),
            None => Ok(()),
        }
        .and_then(|()| fs::write(&aside, text.to_string()))
        .and_then(|()| fs::rename(&aside, &self.file));
        if let Err(error) = written {
            tracing::warn!(
                "couldn't keep the notes at {}: {error}",
                self.file.display()
            );
        }
        out
    }
}

/// What the events of one `append_to` are told against: the patch before them.
pub(super) struct Before {
    phase_done: bool,
    started: bool,
}

impl CarriedPatch {
    /// What `notes_of` needs from before `event` is applied.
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

    /// The notes `event`, just applied, makes.
    pub(super) fn notes_of(
        &self,
        event: &PatchEvent,
        before: &Before,
        warn: &mut dyn FnMut(&str),
    ) -> Vec<String> {
        let mut notes = Vec::new();
        let mut keep = |milestone, text| notes.extend(self.listed(milestone, text));
        let finished = self.phase_done && !before.phase_done;
        match event {
            PatchEvent::TerminalStarted { key, .. } if !before.started => {
                let text = format!("{NOTE}{} started", self.run_name(key));
                keep(Milestone::StepStarted, text);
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
                keep(Milestone::StepFinished, text);
            }
            PatchEvent::AskOpened {
                kind,
                run,
                why,
                text,
                ..
            } => {
                let note = self.ask_note(*kind, run.as_ref(), why.as_ref(), text);
                keep(Milestone::AskOpened, note);
            }
            // One that finished was told as it did.
            PatchEvent::PhaseEnded { phase, .. } if !before.phase_done => {
                let text = format!("{NOTE}phase {} ended", number(*phase));
                keep(Milestone::PhaseEnded, text);
            }
            _ => {}
        }
        // After the run's own note: its end is what finished the phase.
        if finished && let Some(phase) = self.phase {
            let text = format!("{NOTE}phase {} finished", number(phase));
            keep(Milestone::PhaseEnded, text);
        }
        notes
    }

    /// The note `event`, just applied, makes for the parent's Conductor.
    pub(super) fn parent_note_of(
        &self,
        event: &PatchEvent,
        before: &Before,
        warn: &mut dyn FnMut(&str),
    ) -> Option<String> {
        let told = match event {
            PatchEvent::AskOpened {
                kind,
                run,
                why,
                text,
                ..
            } => {
                let note = self.ask_note(*kind, run.as_ref(), why.as_ref(), text);
                note.strip_prefix(NOTE).unwrap_or(&note).to_string()
            }
            _ if self.phase_done && !before.phase_done => {
                let mut told = "finished".to_string();
                if let Some((run, handoff)) = self.last_handoff(warn) {
                    // Which may be of an earlier phase.
                    told.push_str(&format!("\nIts last handoff, from {run}:\n"));
                    told.push_str(&quoted(&handoff));
                }
                told
            }
            _ => return None,
        };
        let summary = self.state.summary()?;
        let name = summary.title.unwrap_or_else(|| summary.name.to_string());
        Some(format!("{CHILD}{} ({name}) {told}", self.patch?))
    }

    /// The patch's newest valid handoff: its run and its text.
    fn last_handoff(&self, warn: &mut dyn FnMut(&str)) -> Option<(&RunKey, String)> {
        let (_, key, path) = self
            .handoffs
            .iter()
            .filter_map(|(key, path)| Some((self.seqs.get(key)?, key, path.as_deref()?)))
            .max_by_key(|(seq, ..)| *seq)?;
        Some((key, self.handoff_text(path, warn)?))
    }

    /// `text`, if the phase's `[conductor]` lists `milestone`.
    fn listed(&self, milestone: Milestone, text: String) -> Option<String> {
        // A session phase's runs are the Conductor's own turns.
        let Some(Driver::Workflow(workflow)) = &self.driver else {
            return None;
        };
        let listed = workflow
            .workflow()
            .conductor
            .as_ref()
            .is_none_or(|table| table.milestones.contains(&milestone));
        listed.then_some(text)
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
