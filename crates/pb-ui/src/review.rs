//! The review page: the reviewed run's diff or the phase's, every handoff of
//! the phase, and the answer bar (D46). View state only.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender;

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, SharedString,
    Subscription, UniformListScrollHandle, Window,
};
use pb_proto::{AskAnswer, AskKind, AskView, DiffView, PatchId, PatchView, RunKey, StepKind};
use pb_theme::Theme;

use crate::card::{Answering, CardHost};
use crate::rail::{Did, Form, Press, key_press, pressed};
use crate::store::{Step, Store};

use diff::{FileSection, LineKind, change_kind, file_sections};

pub(crate) mod diff;
pub(crate) mod specimen;
#[cfg(test)]
mod tests;
mod view;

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
    /// `added`, `deleted` or `modified`; unknown for a file past the cut.
    pub kind: Option<&'static str>,
    /// Lines added and removed; none for a binary file.
    pub counts: Option<(u32, u32)>,
    pub picked: bool,
}

/// A run of the phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PhaseRun {
    pub key: RunKey,
    pub outcome: Option<String>,
    /// A shell step's run: one of the checks.
    pub check: bool,
}

/// A run on the Handoffs tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HandoffRow {
    pub key: RunKey,
    pub outcome: Option<String>,
    pub open: bool,
    pub text: Option<String>,
    /// Said in place of the text.
    pub note: Option<String>,
}

pub(crate) struct ReviewPage {
    store: Entity<Store>,
    /// The drafts and answers in flight, shared with the rail and the layer.
    answering: Entity<Answering>,
    calls: Option<Sender<ReviewCall>>,
    patch: PatchId,
    /// The run under review, or the done run being read.
    reviewed: RunKey,
    /// The review is of the whole phase (`scope = "phase"`).
    phase: bool,
    /// The run whose diff shows; none for the phase's.
    picked: Option<RunKey>,
    /// The open review ask of the reviewed run, not yet answered here.
    ask: Option<AskView>,
    tab: ReviewTab,
    /// The reply to the last `patch.diff`; none while it is on its way.
    diff: Option<Result<DiffView, String>>,
    sections: Vec<FileSection>,
    file: Option<String>,
    /// The picked file's lines, split once per pick.
    lines: Vec<(LineKind, SharedString)>,
    /// The longest of them, which sizes the sideways scroll.
    widest: usize,
    handoffs: HashMap<RunKey, Result<String, String>>,
    /// The handoffs unfolded.
    open: HashSet<RunKey>,
    /// The patch's view when the page last read from the daemon.
    seen: Option<PatchView>,
    said: Option<String>,
    focus: FocusHandle,
    draft_focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// The tokens to paint with; the app's own theme when `None` (the gallery sets it).
    pub(crate) theme: Option<Theme>,
    _watching: [Subscription; 3],
}

impl EventEmitter<ReviewEvent> for ReviewPage {}

/// The daemon says a review's scope only in the ask's text
/// (`review `p1/build#1`: the phase's diff`).
fn phase_scoped(ask: &AskView) -> bool {
    ask.text
        .as_deref()
        .is_some_and(|text| text.ends_with("the phase's diff"))
}

/// The runs of `of`'s phase, in the order they started.
fn phase_runs(view: &PatchView, of: &RunKey) -> Vec<PhaseRun> {
    let mut runs: Vec<_> = view
        .steps
        .iter()
        .flat_map(|step| step.runs.iter().map(move |run| (step.kind, run)))
        .filter(|(_, run)| run.key.phase == of.phase)
        .collect();
    // A run that never started sorts last.
    runs.sort_by_key(|(_, run)| (run.started.is_none(), run.started, run.key.clone()));
    runs.into_iter()
        .map(|(kind, run)| PhaseRun {
            key: run.key.clone(),
            outcome: run.outcome.as_ref().map(ToString::to_string),
            check: kind == StepKind::Shell,
        })
        .collect()
}

impl ReviewPage {
    pub(crate) fn new(
        store: Entity<Store>,
        answering: Entity<Answering>,
        calls: Option<Sender<ReviewCall>>,
        patch: PatchId,
        reviewed: RunKey,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let watching = [
            cx.observe_in(&store, window, |page, _, window, cx| page.sync(window, cx)),
            cx.observe_in(&answering, window, |page, _, window, cx| {
                page.sync(window, cx);
            }),
            // A later stop can refresh an ask and change nothing the app is
            // told, so coming back to the window reads again.
            cx.observe_window_activation(window, |page: &mut Self, window, cx| {
                if window.is_window_active() {
                    page.refetch(cx);
                }
            }),
        ];
        let mut page = Self {
            store,
            answering,
            calls,
            patch,
            open: HashSet::from([reviewed.clone()]),
            picked: Some(reviewed.clone()),
            reviewed,
            phase: false,
            ask: None,
            tab: ReviewTab::Files,
            diff: None,
            sections: Vec::new(),
            file: None,
            lines: Vec::new(),
            widest: 0,
            handoffs: HashMap::new(),
            seen: None,
            said: None,
            focus: cx.focus_handle(),
            draft_focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            theme: None,
            _watching: watching,
        };
        page.ask = page.open_ask(cx);
        if page.ask.as_ref().is_some_and(phase_scoped) {
            page.phase = true;
            page.picked = None;
        }
        page.hold(cx);
        page.seen = page.view(cx);
        page.refetch(cx);
        page
    }

    #[cfg(test)]
    pub(crate) fn reviewed(&self) -> &RunKey {
        &self.reviewed
    }

    #[cfg(test)]
    pub(crate) fn picked(&self) -> Option<&RunKey> {
        self.picked.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn tab(&self) -> ReviewTab {
        self.tab
    }

    fn view(&self, cx: &App) -> Option<PatchView> {
        let store = self.store.read(cx);
        store.view(self.patch).cloned()
    }

    /// The reviewed run's open review ask, unless an answer to it is on its way.
    fn open_ask(&self, cx: &App) -> Option<AskView> {
        let answering = self.answering.read(cx);
        self.store
            .read(cx)
            .queue(Some(self.patch))
            .into_iter()
            .find(|ask| {
                ask.kind == AskKind::Review
                    && ask.run.as_ref() == Some(&self.reviewed)
                    && !answering.is_sent(ask.id)
            })
            .cloned()
    }

    /// Keeps the ask's draft even if the ask closes under the page.
    fn hold(&self, cx: &mut Context<'_, Self>) {
        if let Some(ask) = self.ask.as_ref().map(|ask| ask.id) {
            self.answering.update(cx, |answering, _| {
                answering.hold("review", Some(ask));
            });
        }
    }

    /// Takes in what changed: the ask opening or closing, and the patch moving on.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let ask = self.open_ask(cx);
        let opened = ask.is_some() && ask != self.ask;
        if ask.as_ref().map(|ask| ask.id) != self.ask.as_ref().map(|ask| ask.id) {
            self.said = None;
        }
        let view = self.view(cx);
        let moved = view != self.seen;
        self.ask = ask;
        self.seen = view;
        if opened {
            self.hold(cx);
        }
        // The text field goes with the bar; keys typed at it would be lost.
        if self.ask.is_none() && self.draft_focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        if opened || moved {
            self.refetch(cx);
        }
        cx.notify();
    }

    fn call(&self, call: ReviewCall) {
        if let Some(calls) = &self.calls {
            let _ = calls.send(call);
        }
    }

    fn fetch_diff(&self) {
        self.call(ReviewCall::Diff {
            patch: self.patch,
            run: self.picked.clone(),
        });
    }

    /// Reads the diff and every handoff again; what shows stays until the reply.
    pub(crate) fn refetch(&mut self, cx: &mut Context<'_, Self>) {
        self.fetch_diff();
        let mut runs: Vec<RunKey> = self.runs(cx).into_iter().map(|run| run.key).collect();
        if !runs.contains(&self.reviewed) {
            runs.insert(0, self.reviewed.clone());
        }
        for run in runs {
            self.call(ReviewCall::Handoff {
                patch: self.patch,
                run,
            });
        }
    }

    fn runs(&self, cx: &App) -> Vec<PhaseRun> {
        self.store
            .read(cx)
            .view(self.patch)
            .map(|view| phase_runs(view, &self.reviewed))
            .unwrap_or_default()
    }

    /// The diffs the phase offers: the whole phase, then each run.
    pub(crate) fn run_choices(&self, cx: &App) -> Vec<Option<RunKey>> {
        std::iter::once(None)
            .chain(self.runs(cx).into_iter().map(|run| Some(run.key)))
            .collect()
    }

    pub(crate) fn pick_run(&mut self, run: Option<RunKey>, cx: &mut Context<'_, Self>) {
        if self.picked == run {
            return;
        }
        self.picked = run;
        self.diff = None;
        self.sections.clear();
        self.file = None;
        self.show_file();
        self.fetch_diff();
        cx.notify();
    }

    /// A `patch.diff` reply; one for a diff no longer picked is dropped.
    pub(crate) fn heard_diff(
        &mut self,
        patch: PatchId,
        run: Option<RunKey>,
        result: Result<DiffView, String>,
        cx: &mut Context<'_, Self>,
    ) {
        if patch != self.patch || run != self.picked || self.diff.as_ref() == Some(&result) {
            return;
        }
        self.sections = result
            .as_ref()
            .map(|diff| file_sections(&diff.unified))
            .unwrap_or_default();
        let files = result.as_ref().map(|diff| diff.files.as_slice());
        let files = files.unwrap_or_default();
        let kept = |path: &String| files.iter().any(|file| &file.path == path);
        if !self.file.as_ref().is_some_and(kept) {
            self.file = files.first().map(|file| file.path.clone());
        }
        self.diff = Some(result);
        self.show_file();
        cx.notify();
    }

    pub(crate) fn heard_handoff(
        &mut self,
        patch: PatchId,
        run: RunKey,
        result: Result<String, String>,
        cx: &mut Context<'_, Self>,
    ) {
        if patch == self.patch {
            self.handoffs.insert(run, result);
            cx.notify();
        }
    }

    fn section(&self, path: &str) -> Option<&FileSection> {
        self.sections.iter().find(|file| file.path == path)
    }

    /// Splits the picked file's section into the lines the pane draws.
    fn show_file(&mut self) {
        let section = self.file.as_deref().and_then(|path| self.section(path));
        let lines: Vec<(LineKind, SharedString)> = section
            .map(|file| diff::lines(&file.text))
            .unwrap_or_default()
            .into_iter()
            .map(|(kind, line)| (kind, line.replace('\t', "    ").into()))
            .collect();
        self.widest = lines
            .iter()
            .enumerate()
            .max_by_key(|(_, (_, line))| line.chars().count())
            .map_or(0, |(at, _)| at);
        self.lines = lines;
    }

    pub(crate) fn pick_file(&mut self, path: String, cx: &mut Context<'_, Self>) {
        self.file = Some(path);
        self.show_file();
        self.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
        cx.notify();
    }

    /// ↑ ↓: the file above or below.
    fn step_file(&mut self, step: Step, cx: &mut Context<'_, Self>) {
        let rows = self.file_rows();
        let Some(at) = rows.iter().position(|row| row.picked) else {
            return;
        };
        let to = match step {
            Step::Up => at.checked_sub(1),
            Step::Down => Some(at + 1),
        };
        if let Some(row) = to.and_then(|to| rows.get(to)) {
            self.pick_file(row.path.clone(), cx);
        }
    }

    pub(crate) fn file_rows(&self) -> Vec<FileRow> {
        let Some(Ok(diff)) = &self.diff else {
            return Vec::new();
        };
        diff.files
            .iter()
            .map(|file| FileRow {
                path: file.path.clone(),
                kind: self
                    .section(&file.path)
                    .map(|section| change_kind(&section.text)),
                counts: file.added.zip(file.removed),
                picked: self.file.as_ref() == Some(&file.path),
            })
            .collect()
    }

    /// What the diff pane says in place of a diff.
    pub(crate) fn diff_note(&self) -> Option<String> {
        let note = match &self.diff {
            None => "Reading the diff…",
            Some(Err(why)) => return Some(why.clone()),
            Some(Ok(diff)) if !diff.recorded => {
                "Nothing to compare: this run has no restore point."
            }
            Some(Ok(diff)) if diff.files.is_empty() => "No files changed.",
            Some(Ok(diff)) => {
                let shown = self.file.as_deref().and_then(|path| self.section(path));
                match shown {
                    None if diff.cut => "The diff of this file isn't shown: it is past the cut.",
                    None => "This file has no text diff.",
                    Some(_) => return None,
                }
            }
        };
        Some(note.to_string())
    }

    fn cut(&self) -> bool {
        matches!(&self.diff, Some(Ok(diff)) if diff.cut)
    }

    /// The reviewed run first, then the rest of the phase in run order.
    pub(crate) fn handoff_rows(&self, cx: &App) -> Vec<HandoffRow> {
        let mut runs = self.runs(cx);
        runs.sort_by_key(|run| run.key != self.reviewed);
        runs.into_iter()
            .map(|run| {
                let (text, note) = match self.handoffs.get(&run.key) {
                    None => (None, Some("Reading the handoff…".to_string())),
                    Some(Ok(text)) => (Some(text.clone()), None),
                    Some(Err(why)) => (None, Some(format!("No valid handoff: {why}"))),
                };
                HandoffRow {
                    open: self.open.contains(&run.key),
                    key: run.key,
                    outcome: run.outcome,
                    text,
                    note,
                }
            })
            .collect()
    }

    fn toggle(&mut self, run: RunKey, cx: &mut Context<'_, Self>) {
        if !self.open.remove(&run) {
            self.open.insert(run);
        }
        cx.notify();
    }

    fn set_tab(&mut self, tab: ReviewTab, cx: &mut Context<'_, Self>) {
        self.tab = tab;
        cx.notify();
    }

    fn draft(&self, cx: &App) -> String {
        self.ask
            .as_ref()
            .map(|ask| self.answering.read(cx).draft(ask.id))
            .unwrap_or_default()
    }

    /// ⏎: from the text field it sends Changes; elsewhere it approves, unless
    /// a typed note would be dropped.
    pub(crate) fn enter(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.draft_focus.is_focused(window) {
            self.press(Press::DraftEnter, cx);
        } else if self.draft(cx).trim().is_empty() {
            self.press(Press::Enter, cx);
        } else {
            self.said = Some("Press c to send your note as Changes.".into());
            cx.notify();
        }
    }

    /// Keys typed while the text field doesn't have focus. None goes further:
    /// the rail's card would answer to them.
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        cx.stop_propagation();
        let keystroke = &event.keystroke;
        let modifiers = &keystroke.modifiers;
        match keystroke.key.as_str() {
            "escape" => cx.emit(ReviewEvent::Close),
            "enter" if modifiers.alt => self.press(Press::Letter('f'), cx),
            "tab" if self.ask.is_some() => window.focus(&self.draft_focus, cx),
            "left" if !modifiers.platform => self.set_tab(ReviewTab::Files, cx),
            "right" if !modifiers.platform => self.set_tab(ReviewTab::Handoffs, cx),
            _ => {
                if let Some(press @ Press::Letter('c' | 'f')) = key_press(keystroke) {
                    self.press(press, cx);
                }
            }
        }
    }

    fn type_into(&mut self, cx: &mut Context<'_, Self>, edit: impl FnOnce(&mut String)) {
        let Some(ask) = self.ask.as_ref().map(|ask| ask.id) else {
            return;
        };
        self.answering.update(cx, |answering, cx| {
            edit(answering.draft_mut(ask));
            cx.notify();
        });
        cx.notify();
    }
}

impl CardHost for ReviewPage {
    /// The answer bar's keys: the same answers the ask card sends.
    fn press(&mut self, press: Press, cx: &mut Context<'_, Self>) {
        let Some(ask) = self.ask.clone() else {
            return;
        };
        match pressed(&ask, &Form::Main, press, &self.draft(cx)) {
            Did::Send(answer) => {
                // Gone from the page and every queue at once, so it goes once.
                self.ask = None;
                self.said = None;
                self.answering.update(cx, |answering, cx| {
                    answering.send(&ask, &answer);
                    cx.notify();
                });
                cx.emit(ReviewEvent::Answer(answer));
            }
            Did::Say(hint) => self.said = Some(hint),
            _ => {}
        }
        cx.notify();
    }

    fn draft_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        cx.stop_propagation();
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "enter" if keystroke.modifiers.alt => self.press(Press::Letter('f'), cx),
            "enter" => self.press(Press::DraftEnter, cx),
            "escape" => window.focus(&self.focus, cx),
            "backspace" => self.type_into(cx, |draft| {
                draft.pop();
            }),
            "c" if keystroke.modifiers.platform => {
                let draft = self.draft(cx);
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(draft));
            }
            "v" if keystroke.modifiers.platform => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.type_into(cx, |draft| draft.push_str(&text));
                }
            }
            _ => {
                let typed = !keystroke.modifiers.platform && !keystroke.modifiers.control;
                if let (true, Some(text)) = (typed, &keystroke.key_char) {
                    self.type_into(cx, |draft| draft.push_str(text));
                }
            }
        }
    }

    fn step(&mut self, step: Step, cx: &mut Context<'_, Self>) {
        self.step_file(step, cx);
    }
}

impl Focusable for ReviewPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
