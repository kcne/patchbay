//! The review page: the reviewed run's diff or the phase's, every handoff of
//! the phase, the comments on its lines and the answer bar (D46). View state
//! only.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender;

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, SharedString,
    Subscription, UniformListScrollHandle, Window,
};
use pb_proto::{
    AnswerAction, AskAnswer, AskKind, AskView, DiffView, PatchId, PatchView, RunKey, StepKind,
};
use pb_theme::Theme;

use crate::card::{Answering, CardHost};
use crate::rail::{Did, Form, Press, ends_phase, key_press, pressed, takes_text};
use crate::session::{SessionEvent, SessionPane};
use crate::store::{Step, Store};

use comments::{Anchor, Comments, message, written};
use diff::{FileSection, LineKind, Side, change_kind, file_sections};

pub(crate) mod comments;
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
    /// The reviewed run's terminal, to ask the agent before answering.
    Session,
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
    /// The run under review, the run a phase's end is about, or the done run
    /// being read.
    reviewed: RunKey,
    /// The review is of the whole phase (`scope = "phase"`).
    phase: bool,
    /// The run whose diff shows; none for the phase's.
    picked: Option<RunKey>,
    /// The reviewed run's open review ask, or the `next` ask of its phase's
    /// end, not yet answered here.
    ask: Option<AskView>,
    /// The sub-form a `next` ask's bar has open.
    form: Form,
    tab: ReviewTab,
    /// The reviewed run's terminal, once the patch's view names it.
    session: Option<Entity<SessionPane>>,
    /// Hears the session pane send a question.
    session_sent: Option<Subscription>,
    /// The reply to the last `patch.diff`; none while it is on its way.
    diff: Option<Result<DiffView, String>>,
    sections: Vec<FileSection>,
    file: Option<String>,
    /// The picked file's lines, split once per pick.
    lines: Vec<(LineKind, SharedString)>,
    /// The line of the diff each of them is, for a comment to name.
    numbers: Vec<Option<(Side, u32)>>,
    /// The longest of them, which sizes the sideways scroll.
    widest: usize,
    /// The line whose comment is being typed.
    editing: Option<Anchor>,
    comment_focus: FocusHandle,
    /// The bar's count was clicked: every pending comment is listed, also the
    /// ones the diff on screen has no line for.
    listed: bool,
    /// How many refusals the page has seen come back.
    seen_returns: u64,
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
            form: Form::Main,
            tab: ReviewTab::Files,
            session: None,
            session_sent: None,
            diff: None,
            sections: Vec::new(),
            file: None,
            lines: Vec::new(),
            numbers: Vec::new(),
            widest: 0,
            editing: None,
            comment_focus: cx.focus_handle(),
            listed: false,
            seen_returns: 0,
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
        page.seen_returns = page.answering.read(cx).returned_since(0, "review").0;
        if page
            .ask
            .as_ref()
            .is_some_and(|ask| ask.is_phase_review() || ends_phase(ask))
        {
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

    /// The session pane the Session tab shows.
    #[cfg(test)]
    pub(crate) fn session(&self) -> Option<Entity<SessionPane>> {
        self.session.clone()
    }

    /// The patch and the run under review.
    pub(crate) fn target(&self) -> (PatchId, RunKey) {
        (self.patch, self.reviewed.clone())
    }

    /// The shell hands over the pane of the reviewed run's terminal, or none
    /// when the run has none (it is headless).
    pub(crate) fn set_session(
        &mut self,
        pane: Option<Entity<SessionPane>>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.session.as_ref().map(Entity::entity_id) != pane.as_ref().map(Entity::entity_id) {
            if let Some(old) = &self.session {
                old.update(cx, |old, _| old.hidden());
            }
            self.session_sent = pane
                .as_ref()
                .map(|pane| cx.subscribe(pane, |page, _, _: &SessionEvent, cx| page.asked(cx)));
            self.session = pane;
            cx.notify();
        }
    }

    /// The Session tab sent the agent a question about the open review: the
    /// answers wait for its next stop.
    fn asked(&mut self, cx: &mut Context<'_, Self>) {
        if self.tab != ReviewTab::Session {
            return;
        }
        let Some(ask) = self.ask.clone().filter(|ask| ask.kind == AskKind::Review) else {
            return;
        };
        self.answering.update(cx, |answering, cx| {
            answering.ask_agent(&ask);
            cx.notify();
        });
        cx.notify();
    }

    /// The page stops showing the session pane: it must not answer its
    /// program's queries from out of sight.
    pub(crate) fn hide_session(&self, cx: &mut Context<'_, Self>) {
        if let Some(pane) = &self.session {
            pane.update(cx, |pane, _| pane.hidden());
        }
    }

    /// The person asked the agent something and its next stop hasn't come:
    /// Approve and Changes would act on work still changing.
    pub(crate) fn waiting(&self, cx: &App) -> bool {
        self.ask.as_ref().is_some_and(|ask| {
            ask.kind == AskKind::Review && self.answering.read(cx).agent_answering(ask.id)
        })
    }

    /// The daemon said the reviewed run takes no typing: it is headless.
    pub(crate) fn headless(&self, cx: &App) -> bool {
        self.session
            .as_ref()
            .is_some_and(|pane| pane.read(cx).headless())
    }

    /// Focus is in the session terminal, which gets every key.
    pub(crate) fn session_focused(&self, window: &Window, cx: &App) -> bool {
        self.session.as_ref().is_some_and(|pane| {
            self.tab == ReviewTab::Session
                && pane.read(cx).focus_handle(cx).contains_focused(window, cx)
        })
    }

    #[cfg(test)]
    pub(crate) fn tab(&self) -> ReviewTab {
        self.tab
    }

    fn view(&self, cx: &App) -> Option<PatchView> {
        let store = self.store.read(cx);
        store.view(self.patch).cloned()
    }

    /// The reviewed run's open review or phase-end ask, unless an answer to it is on its way.
    fn open_ask(&self, cx: &App) -> Option<AskView> {
        let answering = self.answering.read(cx);
        self.store
            .read(cx)
            .queue(Some(self.patch))
            .into_iter()
            .find(|ask| {
                (ask.kind == AskKind::Review || ends_phase(ask))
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

    /// The person did something on the ask the page is on: see
    /// `Answering::turned_away`.
    pub(crate) fn turned_away(&self, cx: &mut Context<'_, Self>) {
        let Some(ask) = self.ask.as_ref().map(|ask| ask.id) else {
            return;
        };
        self.answering.update(cx, |answering, cx| {
            if answering.turned_away("review", ask) {
                cx.notify();
            }
        });
    }

    /// Takes in what changed: the ask opening or closing, and the patch moving on.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let ask = self.open_ask(cx);
        let opened = ask.is_some() && ask != self.ask;
        if ask.as_ref().map(|ask| ask.id) != self.ask.as_ref().map(|ask| ask.id) {
            self.said = None;
            self.form = Form::Main;
        }
        // A refused close with delete comes back to its second question.
        let (returns, back) = self
            .answering
            .read(cx)
            .returned_since(self.seen_returns, "review");
        self.seen_returns = returns;
        if let Some((back, Some(form))) = back
            && ask.as_ref().is_some_and(|ask| ask.id == back)
        {
            self.form = form;
        }
        // The person backed out of "Delete anyway" elsewhere.
        if let Some(ask) = &ask {
            let answering = self.answering.read(cx);
            self.form = answering.allowed("review", ask.id, self.form.clone());
        }
        let view = self.view(cx);
        let moved = view != self.seen;
        // The agent stopped again (the patch moved on), or its run is over:
        // the answers can come back.
        let store = self.store.clone();
        self.answering.update(cx, |answering, cx| {
            if answering.settle(store.read(cx)) {
                cx.notify();
            }
        });
        // A phase end's actions act on the whole phase, so its diff shows.
        let widens = !self.phase
            && ask
                .as_ref()
                .is_some_and(|ask| ask.is_phase_review() || ends_phase(ask));
        self.ask = ask;
        // The refetch below asks for the phase's diff; only without one does
        // the widening ask for it.
        let refetches = opened || moved;
        if widens {
            self.phase = true;
            if self.show_run(None, cx) && !refetches {
                self.fetch_diff();
            }
        }
        self.seen = view;
        if opened {
            self.hold(cx);
        }
        // The text fields go with the bar; keys typed at them would be lost.
        if self.ask.is_none()
            && (self.draft_focus.is_focused(window) || self.comment_focus.is_focused(window))
        {
            window.focus(&self.focus, cx);
        }
        if self.ask.is_none() {
            self.stop_editing(cx);
        }
        if refetches {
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
        if self.show_run(run, cx) {
            self.fetch_diff();
        }
    }

    /// Switches the page to `run`'s diff, still unfetched; false when it
    /// already showed it.
    fn show_run(&mut self, run: Option<RunKey>, cx: &mut Context<'_, Self>) -> bool {
        if self.picked == run {
            return false;
        }
        self.picked = run;
        self.diff = None;
        self.sections.clear();
        self.file = None;
        self.stop_editing(cx);
        self.show_file();
        cx.notify();
        true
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
        let numbers = section
            .map(|file| diff::numbers(&file.text))
            .unwrap_or_default();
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
        self.numbers = numbers;
    }

    pub(crate) fn pick_file(&mut self, path: String, cx: &mut Context<'_, Self>) {
        self.file = Some(path);
        self.stop_editing(cx);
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

    /// Shows `tab`; the Session tab's terminal takes the keys, the others give them back.
    pub(crate) fn set_tab(
        &mut self,
        tab: ReviewTab,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.tab == ReviewTab::Session && tab != ReviewTab::Session {
            self.hide_session(cx);
        }
        self.tab = tab;
        let focus = match (&self.session, tab) {
            (Some(pane), ReviewTab::Session) => pane.read(cx).focus_handle(cx),
            _ => self.focus.clone(),
        };
        window.focus(&focus, cx);
        cx.notify();
    }

    fn draft(&self, cx: &App) -> String {
        self.ask
            .as_ref()
            .map(|ask| self.answering.read(cx).draft(ask.id))
            .unwrap_or_default()
    }

    /// What the page's comments are kept under.
    fn review(&self) -> (PatchId, RunKey) {
        (self.patch, self.reviewed.clone())
    }

    fn comments<'a>(&self, cx: &'a App) -> Option<&'a Comments> {
        self.answering.read(cx).comments(&self.review())
    }

    /// The comments and the note, as an answer sends them.
    fn message(&self, cx: &App) -> String {
        let none = Comments::new();
        message(self.comments(cx).unwrap_or(&none), &self.draft(cx))
    }

    /// How many comments the next answer would send.
    pub(crate) fn pending(&self, cx: &App) -> usize {
        self.comments(cx)
            .map_or(0, |comments| written(comments).count())
    }

    /// The comments to list apart from the diff: all of them once the ask
    /// closed before they went, or when the count asks for them.
    pub(crate) fn list(&self, cx: &App) -> Vec<(Anchor, String)> {
        let gone = self.ask.is_none() && !self.answering.read(cx).is_carrying(&self.review());
        if !gone && !(self.listed && self.ask.is_some()) {
            return Vec::new();
        }
        self.comments(cx)
            .map(|comments| {
                written(comments)
                    .map(|(anchor, text)| (anchor.clone(), text.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn change_comments(&mut self, cx: &mut Context<'_, Self>, edit: impl FnOnce(&mut Comments)) {
        let review = self.review();
        self.answering.update(cx, |answering, cx| {
            edit(answering.comments_mut(review));
            cx.notify();
        });
        cx.notify();
    }

    /// Opens the comment field of a line of the picked file. There is nothing
    /// to send a comment with once the ask is gone.
    fn comment_on(
        &mut self,
        side: Side,
        line: u32,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let (Some(file), true) = (self.file.clone(), self.ask.is_some()) else {
            return;
        };
        let anchor = Anchor {
            file,
            line,
            side,
            diff: self.picked.clone(),
        };
        self.said = None;
        self.stop_editing(cx);
        self.editing = Some(anchor.clone());
        self.change_comments(cx, |comments| {
            comments.entry(anchor).or_default();
        });
        window.focus(&self.comment_focus, cx);
    }

    fn discard(&mut self, anchor: &Anchor, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.editing.as_ref() == Some(anchor) {
            self.editing = None;
            window.focus(&self.focus, cx);
        }
        self.change_comments(cx, |comments| {
            comments.remove(anchor);
        });
    }

    /// Leaves the comment field. What was typed is already the comment.
    fn leave_comment(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.stop_editing(cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Closes the comment field; a comment left empty goes with it, so a line
    /// only clicked keeps no row.
    fn stop_editing(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(anchor) = self.editing.take() {
            self.change_comments(cx, |comments| {
                if comments
                    .get(&anchor)
                    .is_some_and(|text| text.trim().is_empty())
                {
                    comments.remove(&anchor);
                }
            });
        }
    }

    /// ⏎ outside the text fields: it approves or continues, but never approves
    /// past a note or a comment.
    fn enter(&mut self, cx: &mut Context<'_, Self>) {
        let reviewing = self
            .ask
            .as_ref()
            .is_some_and(|ask| ask.kind == AskKind::Review);
        if reviewing && self.pending(cx) > 0 {
            self.said = Some("Press c to send your comments as Changes.".into());
        } else if reviewing && !self.draft(cx).trim().is_empty() {
            self.said = Some("Press c to send your note as Changes.".into());
        } else {
            self.press(Press::Enter, cx);
        }
        cx.notify();
    }

    /// Keys typed while the text field doesn't have focus. None goes further:
    /// the rail's card would answer to them.
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        let keystroke = &event.keystroke;
        let modifiers = &keystroke.modifiers;
        // The terminal has the keys, Esc and the answer letters included; the
        // text it is typed goes on to its input, so nothing stops here. Only
        // a line it sends is a question to the agent (`asked`).
        if self.session_focused(window, cx) {
            return;
        }
        cx.stop_propagation();
        let reviewing = self
            .ask
            .as_ref()
            .is_some_and(|ask| ask.kind == AskKind::Review);
        let typing = self
            .ask
            .as_ref()
            .is_some_and(|ask| takes_text(ask, &self.form));
        match keystroke.key.as_str() {
            "escape" if self.form == Form::Main => cx.emit(ReviewEvent::Close),
            "escape" => self.press(Press::Escape, cx),
            // Held down, a key answers once, not the ask that comes up next too.
            "enter" if event.is_held => {}
            "enter" if modifiers.alt && reviewing => self.press(Press::Letter('f'), cx),
            "enter" if !modifiers.modified() => self.enter(cx),
            "tab" if typing => window.focus(&self.draft_focus, cx),
            "left" if !modifiers.platform => self.step_tab(Step::Up, window, cx),
            "right" if !modifiers.platform => self.step_tab(Step::Down, window, cx),
            _ => {
                let press = key_press(keystroke).filter(|_| !event.is_held);
                if let Some(press @ (Press::Letter(_) | Press::Number(_))) = press {
                    self.press(press, cx);
                }
            }
        }
    }

    /// ← →: the tab before or after.
    fn step_tab(&mut self, step: Step, window: &mut Window, cx: &mut Context<'_, Self>) {
        let tabs = [ReviewTab::Files, ReviewTab::Handoffs, ReviewTab::Session];
        let at = tabs.iter().position(|tab| *tab == self.tab).unwrap_or(0);
        let to = match step {
            Step::Up => at.saturating_sub(1),
            Step::Down => (at + 1).min(tabs.len() - 1),
        };
        self.set_tab(tabs[to], window, cx);
    }

    /// Edits the comment being typed, or else the note.
    fn type_into(
        &mut self,
        commenting: bool,
        cx: &mut Context<'_, Self>,
        edit: impl FnOnce(&mut String),
    ) {
        if commenting {
            if let Some(anchor) = self.editing.clone() {
                self.change_comments(cx, |comments| edit(comments.entry(anchor).or_default()));
            }
            return;
        }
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
        // The agent is answering: the review isn't ready to be answered.
        if self.waiting(cx) {
            return;
        }
        self.turned_away(cx);
        // A close carries the note only: the comments stay for the next ask.
        let closing = matches!(
            self.form,
            Form::Close | Form::ConfirmClose(..) | Form::DeleteAnyway(..)
        );
        let text = if closing {
            self.draft(cx)
        } else {
            self.message(cx)
        };
        match pressed(&ask, &self.form, press, &text) {
            Did::Send(answer) => {
                // A close takes no text, and an approval none either.
                let carries = answer.text.is_some()
                    && !matches!(answer.action, Some(AnswerAction::Close { .. }));
                let review = self.review();
                // Gone from the page and every queue at once, so it goes once.
                self.ask = None;
                self.said = None;
                self.stop_editing(cx);
                self.answering.update(cx, |answering, cx| {
                    if carries {
                        answering.carry(ask.id, review);
                    }
                    answering.send("review", &ask, &answer);
                    cx.notify();
                });
                cx.emit(ReviewEvent::Answer(answer));
            }
            Did::Open(form) => {
                self.form = form;
                self.said = None;
            }
            Did::Say(hint) => self.said = Some(hint),
            _ => {}
        }
        cx.notify();
    }

    fn draft_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        cx.stop_propagation();
        let keystroke = &event.keystroke;
        let commenting = self.comment_focus.is_focused(window);
        match keystroke.key.as_str() {
            "enter" if event.is_held => {}
            "enter" if commenting => self.leave_comment(window, cx),
            "escape" if commenting => self.leave_comment(window, cx),
            "enter" if keystroke.modifiers.alt => {
                let reviewing = self
                    .ask
                    .as_ref()
                    .is_some_and(|ask| ask.kind == AskKind::Review);
                if reviewing {
                    self.press(Press::Letter('f'), cx);
                }
            }
            "enter" => self.press(Press::DraftEnter, cx),
            "escape" => window.focus(&self.focus, cx),
            "backspace" => self.type_into(commenting, cx, |draft| {
                draft.pop();
            }),
            "c" if keystroke.modifiers.platform => {
                let text = match &self.editing {
                    Some(anchor) if commenting => self
                        .comments(cx)
                        .and_then(|comments| comments.get(anchor).cloned())
                        .unwrap_or_default(),
                    _ => self.draft(cx),
                };
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            }
            "v" if keystroke.modifiers.platform => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.type_into(commenting, cx, |draft| draft.push_str(&text));
                }
            }
            _ => {
                let typed = !keystroke.modifiers.platform && !keystroke.modifiers.control;
                if let (true, Some(text)) = (typed, &keystroke.key_char) {
                    self.type_into(commenting, cx, |draft| draft.push_str(text));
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
