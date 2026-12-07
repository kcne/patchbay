//! The review page: the reviewed run's diff or the phase's, every handoff of
//! the phase, and the answer bar (D46). View state only.

use std::sync::mpsc::Sender;

use gpui::{App, Context, Entity, EventEmitter, IntoElement, Render, Window, div};
use pb_proto::{AskAnswer, DiffView, PatchId, RunKey};

use crate::card::Answering;
use crate::store::Store;

pub(crate) mod diff;
#[cfg(test)]
mod tests;

/// What the page asks the daemon link to read; both are reads (D47).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReviewCall {
    /// `patch.diff`: one run's changes, or with no run the phase's.
    Diff { patch: PatchId, run: Option<RunKey> },
    /// `patch.handoff`.
    Handoff { patch: PatchId, run: RunKey },
}

/// The page's two tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReviewTab {
    Files,
    Handoffs,
}

/// What the page asks the shell to do.
#[derive(Debug, Clone)]
pub(crate) enum ReviewEvent {
    Answer(AskAnswer),
    Close,
}

/// A row of the file list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileRow {
    pub path: String,
}

/// A run on the Handoffs tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HandoffRow {
    pub key: RunKey,
    pub open: bool,
    pub text: Option<String>,
    /// Said in place of the text.
    pub note: Option<String>,
}

pub(crate) struct ReviewPage {
    reviewed: RunKey,
}

impl EventEmitter<ReviewEvent> for ReviewPage {}

impl ReviewPage {
    #[allow(dead_code)]
    pub(crate) fn new(
        _store: Entity<Store>,
        _answering: Entity<Answering>,
        _calls: Option<Sender<ReviewCall>>,
        _patch: PatchId,
        _reviewed: RunKey,
        _window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) -> Self {
        todo!()
    }

    pub(crate) fn reviewed(&self) -> &RunKey {
        &self.reviewed
    }

    pub(crate) fn picked(&self) -> Option<&RunKey> {
        todo!()
    }

    pub(crate) fn tab(&self) -> ReviewTab {
        todo!()
    }

    /// The diffs the phase offers: the whole phase, then each run.
    pub(crate) fn run_choices(&self, _cx: &App) -> Vec<Option<RunKey>> {
        todo!()
    }

    pub(crate) fn pick_run(&mut self, _run: Option<RunKey>, _cx: &mut Context<'_, Self>) {
        todo!()
    }

    pub(crate) fn pick_file(&mut self, _path: String, _cx: &mut Context<'_, Self>) {
        todo!()
    }

    pub(crate) fn file_rows(&self) -> Vec<FileRow> {
        todo!()
    }

    /// What the diff pane says in place of a diff.
    pub(crate) fn diff_note(&self) -> Option<String> {
        todo!()
    }

    pub(crate) fn handoff_rows(&self, _cx: &App) -> Vec<HandoffRow> {
        todo!()
    }
}

impl Render for ReviewPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
    }
}
