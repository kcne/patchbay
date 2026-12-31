//! What the screen shows and what a key or an event changes. Plain data; no I/O.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use pb_client::CallError;
use pb_proto::{
    AnswerAction, AskAnswer, AskId, AskKind, AskView, Cleanup, ErrorData, Event, EventBody, Frame,
    Handoff, Method, PatchClose, PatchId, PatchStart, PatchStatus, PatchSummary, Resolution,
    ReviewAnswer, RunKey, RunState, TerminalId, Topic, WorkflowSource, code,
};
use ratatui::layout::{Position, Rect};

use crate::output::{Outputs, ending};
use crate::page::{PatchPage, Row, Tab};
use crate::palette::{self, Command};

/// A key the TUI understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Key {
    Up,
    Down,
    Tab,
    Enter,
    Esc,
    Backspace,
    /// Ctrl-C: quits even while a note is being typed.
    Interrupt,
    /// Ctrl-K: opens the command palette, or closes it.
    Palette,
    Char(char),
}

/// What a click or the wheel landed on, as the last draw laid it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Hit {
    Pane(Pane),
    Patch(PatchId),
    Ask(AskId),
    Tab(Tab),
    /// The page's row at this index of [`PatchPage::rows`].
    PageRow(usize),
    /// A picker's or the palette's row.
    PromptRow(usize),
    /// The session's message box.
    Message,
}

/// What the shell must do after an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Effect {
    Nothing,
    Bell,
}

/// What the shell must do after a key.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Flow {
    Go,
    Quit,
    /// Send this call, then hand its result to [`View::called`].
    Call(Method),
    /// Read the workflows of this repo path, then hand them to [`View::workflows`].
    ReadWorkflows(PathBuf),
    /// Subscribe to these topics, then carry on.
    Subscribe(Vec<Topic>),
    /// Put this text on the terminal's clipboard (OSC 52).
    Copy(String),
    /// Ask for this run's handoff, then hand the result to [`View::handoff`].
    Handoff {
        patch: PatchId,
        run: RunKey,
    },
    /// Start this patch, then hand its id to [`View::started`].
    Start(PatchStart),
}

/// A run's handoff, as the daemon gave it or refused it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HandoffText {
    Fetched(String),
    Refused(String),
}

/// A line under the panes: what a call gave, or why it was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Notice {
    pub(crate) text: String,
    pub(crate) error: bool,
}

/// What a Close being built closes: a `next` ask's answer, or the picked patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Ask(AskId),
    Patch(PatchId),
}

/// What an answer being built is waiting for. Each picker and the note
/// belong to one ask; when that ask goes, the prompt closes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Prompt {
    /// Go to step: one of the ask's steps.
    Steps { ask: AskId, at: usize },
    /// Follow up: one of the repo's workflows.
    Workflows {
        ask: AskId,
        found: Vec<WorkflowSource>,
        at: usize,
    },
    /// Close: done or dropped.
    Resolution { target: Target, at: usize },
    /// Close: keep or delete the workdir.
    Cleanup {
        target: Target,
        resolution: Resolution,
        at: usize,
    },
    /// The answer's optional one-line note, being typed.
    Note { answer: AskAnswer, text: String },
    /// Closing would lose work: `y` sends the refused call again, confirmed.
    Confirm { resend: Method, lost: String },
    /// A new patch's prompt, being typed.
    Start { text: String },
    /// The command palette: what's typed narrows the commands.
    Palette { query: String, at: usize },
    /// A message to the picked run's agent, typed in the session's box.
    Message { text: String },
}

/// A message typed while its run still works: it goes as Continue on the
/// run's `next` ask once the run stops and that ask opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Queued {
    pub(crate) patch: PatchId,
    pub(crate) run: RunKey,
    pub(crate) text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pane {
    /// The left column: every patch.
    Patches,
    /// The middle column: the picked patch's tabs, or an open ask's detail.
    Main,
    /// The right column: the ask queue.
    Asks,
}

/// A pane's pick: the row, and the id on it, so a new list keeps the pick on
/// the same id, or clamps to the nearest row when that id is gone.
struct Pick<Id> {
    at: usize,
    id: Option<Id>,
}

impl<Id: Copy + PartialEq> Pick<Id> {
    fn new() -> Self {
        Self { at: 0, id: None }
    }

    fn refresh(&mut self, ids: &[Id]) {
        let same = self
            .id
            .and_then(|id| ids.iter().position(|other| *other == id));
        self.at = same.unwrap_or_else(|| self.at.min(ids.len().saturating_sub(1)));
        self.id = ids.get(self.at).copied();
    }

    fn step(&mut self, ids: &[Id], down: bool) {
        self.at = if down {
            (self.at + 1).min(ids.len().saturating_sub(1))
        } else {
            self.at.saturating_sub(1)
        };
        self.id = ids.get(self.at).copied();
    }
}

pub(crate) struct View {
    pub(crate) patches: Vec<PatchSummary>,
    pub(crate) asks: Vec<AskView>,
    pub(crate) pane: Pane,
    patch_pick: Pick<PatchId>,
    ask_pick: Pick<AskId>,
    pub(crate) show_closed: bool,
    pub(crate) bell_on: bool,
    pub(crate) help: bool,
    /// The picked ask's detail covers the middle column's tabs.
    pub(crate) detail: bool,
    /// The column the detail was opened from, where its closing goes back to.
    detail_from: Pane,
    /// The picked patch's page, in the middle column.
    pub(crate) page: Option<PatchPage>,
    /// False while the connection is broken and being retried.
    pub(crate) connected: bool,
    /// `NO_COLOR` is set: draw with no colours.
    pub(crate) plain: bool,
    /// Set when the daemon is another build: the line to show.
    pub(crate) version_warning: Option<String>,
    /// Set while the daemon refuses to reconnect over its version: why.
    pub(crate) refused: Option<String>,
    /// Every ask this run has heard of, so none rings twice.
    seen: HashSet<AskId>,
    /// The first asks snapshot only fills `seen`.
    seeded: bool,
    /// The answer being built, if any.
    pub(crate) prompt: Option<Prompt>,
    /// The last call's result or refusal; the next key clears it.
    pub(crate) notice: Option<Notice>,
    /// The call the shell is making; `called` says what its result means.
    sent: Option<Sent>,
    /// Asks answered here that a push may still list: one sent before the
    /// answer must not bring them back.
    answered: HashSet<AskId>,
    /// Every terminal heard this session.
    pub(crate) outputs: Outputs,
    /// Handoffs the daemon gave or refused, kept for the session.
    pub(crate) handoffs: HashMap<(PatchId, RunKey), HandoffText>,
    /// Handoffs asked for, so none is asked twice, answered or not.
    handoffs_asked: HashSet<(PatchId, RunKey)>,
    /// The repo a new patch starts in: where the TUI was started.
    pub(crate) repo: Option<String>,
    /// A patch started here, picked once a push lists it.
    started: Option<PatchId>,
    /// A message waiting for its run to stop.
    pub(crate) queued: Option<Queued>,
    /// What each spot of the last draw shows, drawn order: the last hit
    /// containing a point is on top. Clicks and the wheel look here.
    pub(crate) hits: RefCell<Vec<(Rect, Hit)>>,
}

/// What a [`Flow::Call`] was for.
enum Sent {
    Answer(AskAnswer),
    Close(PatchClose),
    Reopen,
    Pause,
    Resume,
}

impl View {
    pub(crate) fn new() -> Self {
        Self {
            patches: Vec::new(),
            asks: Vec::new(),
            pane: Pane::Patches,
            patch_pick: Pick::new(),
            ask_pick: Pick::new(),
            show_closed: false,
            bell_on: true,
            help: false,
            detail: false,
            detail_from: Pane::Asks,
            page: None,
            connected: true,
            plain: false,
            version_warning: None,
            refused: None,
            seen: HashSet::new(),
            seeded: false,
            prompt: None,
            notice: None,
            sent: None,
            answered: HashSet::new(),
            outputs: Outputs::default(),
            handoffs: HashMap::new(),
            handoffs_asked: HashSet::new(),
            repo: None,
            started: None,
            queued: None,
            hits: RefCell::new(Vec::new()),
        }
    }

    /// The terminal of the run picked on the page, or of the run that raised
    /// the ask picked there.
    pub(crate) fn picked_terminal(&self) -> Option<TerminalId> {
        self.page.as_ref()?.picked_run()?.terminal
    }

    /// The lines under the picked run's output: how it ended, then its handoff.
    pub(crate) fn output_tail(&self) -> Vec<String> {
        let mut tail = Vec::new();
        let Some(page) = &self.page else { return tail };
        let Some(run) = page.picked_run() else {
            return tail;
        };
        let done = run
            .terminal
            .and_then(|terminal| self.outputs.get(terminal))
            .and_then(|output| output.done.as_ref());
        tail.extend(done.map(ending));
        match self.handoffs.get(&(page.patch, run.key.clone())) {
            Some(HandoffText::Fetched(text)) => {
                tail.push("handoff:".to_string());
                tail.extend(text.lines().map(str::to_string));
            }
            Some(HandoffText::Refused(why)) => tail.push(format!("handoff unavailable: {why}")),
            None => {}
        }
        tail
    }

    /// What the shell must do now that the page is connected: subscribe to
    /// the patch again if that was lost, and to the picked run's terminal and
    /// ask for its handoff, each once.
    pub(crate) fn wants(&mut self) -> Vec<Flow> {
        let mut flows = Vec::new();
        // A subscribe sent now would fail; these go out once reconnected.
        if !self.connected {
            return flows;
        }
        if let Some(queued) = &self.queued
            && let Some(ask) = self.waiting_ask(queued.patch, &queued.run)
        {
            let text = queued.text.clone();
            self.queued = None;
            flows.push(self.carry_on(ask, text));
        }
        let Some(page) = &mut self.page else {
            return flows;
        };
        let patch = page.patch;
        if std::mem::take(&mut page.resubscribe) {
            flows.push(Flow::Subscribe(vec![Topic::Patch(patch)]));
        }
        let Some(run) = page.picked_run().cloned() else {
            return flows;
        };
        if let Some(terminal) = run.terminal
            && self.outputs.subscribe_once(terminal)
        {
            flows.push(Flow::Subscribe(vec![Topic::Terminal(terminal)]));
        }
        if run.handoff && self.handoffs_asked.insert((patch, run.key.clone())) {
            flows.push(Flow::Handoff {
                patch,
                run: run.key,
            });
        }
        flows
    }

    /// A subscribe that failed. pb-client only resubscribes topics it
    /// took, so a page or terminal lost to a broken connection is asked
    /// again once it is back. The header already says the connection is
    /// gone, so that leaves no error line to outlive the reconnect.
    pub(crate) fn subscribe_failed(&mut self, topics: &[Topic], error: &CallError) {
        let terminals: Vec<TerminalId> = topics
            .iter()
            .filter_map(|topic| match topic {
                Topic::Terminal(terminal) => Some(*terminal),
                _ => None,
            })
            .collect();
        if matches!(error, CallError::Broken(_)) {
            for topic in topics {
                match (topic, &mut self.page) {
                    (Topic::Terminal(terminal), _) => self.outputs.forget_subscribe(*terminal),
                    (Topic::Patch(patch), Some(page)) if page.patch == *patch => {
                        page.resubscribe = true;
                    }
                    _ => {}
                }
            }
            return;
        }
        // A run whose recording the daemon lacks: the output pane says so in words.
        if let CallError::Rpc(refused) = error
            && refused.code == code::INVALID_PARAMS
            && refused.message.starts_with("unknown terminal")
            && terminals.len() == topics.len()
        {
            for terminal in terminals {
                self.outputs.mark_gone(terminal);
            }
            return;
        }
        self.fail(&error.to_string());
    }

    /// A run's handoff, or why the daemon refused it.
    pub(crate) fn handoff(
        &mut self,
        patch: PatchId,
        run: RunKey,
        result: Result<Handoff, CallError>,
    ) {
        let text = match result {
            Ok(handoff) => HandoffText::Fetched(handoff.text),
            Err(CallError::Rpc(error)) => HandoffText::Refused(error.message),
            // The connection broke, not the daemon refusing: ask again.
            Err(_) => {
                self.handoffs_asked.remove(&(patch, run));
                return;
            }
        };
        self.holding_still(|view| {
            view.handoffs.insert((patch, run), text);
        });
    }

    /// Keeps a frame; a scrolled-back pane holds still while its terminal grows.
    fn hear_frame(&mut self, terminal: TerminalId, frame: &Frame) {
        self.holding_still(|view| view.outputs.hear(terminal, frame));
    }

    /// Makes `change`, growing a scrolled-back pane's offset by what it adds
    /// below the window: output, the closing line or the handoff.
    fn holding_still(&mut self, change: impl FnOnce(&mut Self)) {
        let before = self.below();
        change(self);
        let grown = usize::try_from(self.below().saturating_sub(before)).unwrap_or(0);
        let lines = self.output_lines();
        if let Some(page) = &mut self.page {
            page.hold(grown, lines);
        }
    }

    /// Lines ever added to the picked run's pane, kept or dropped.
    fn below(&self) -> u64 {
        let extent = self
            .picked_terminal()
            .and_then(|terminal| self.outputs.get(terminal))
            .map_or(0, |output| output.extent());
        extent + self.output_tail().len() as u64
    }

    /// The lines the picked run's pane can show: kept output, the dropped
    /// heading, the closing line and the handoff.
    pub(crate) fn output_lines(&self) -> usize {
        let kept = self
            .picked_terminal()
            .and_then(|terminal| self.outputs.get(terminal));
        kept.map_or(0, |output| output.len() + usize::from(output.dropped))
            + self.output_tail().len()
    }

    /// Takes a pushed snapshot; rings for an ask never seen before.
    pub(crate) fn apply(&mut self, event: &Event) -> Effect {
        match &event.body {
            EventBody::Patches(patches) => {
                self.patches = patches.clone();
                self.patch_pick.refresh(&self.visible_patch_ids());
                if let Some(started) = self.started
                    && self.pick_patch(started)
                {
                    self.started = None;
                    self.pane = Pane::Main;
                }
                // Nothing swaps the middle while it is being read: a patch
                // that closes keeps its page until the person moves on.
                if self.pane != Pane::Main || self.page.is_none() {
                    self.follow_pick();
                }
                if let Some(page) = &mut self.page {
                    page.hear_summary(&self.patches);
                }
                Effect::Nothing
            }
            EventBody::Patch(view) => {
                if let Some(page) = self
                    .page
                    .as_mut()
                    .filter(|page| page.patch == view.summary.id)
                {
                    // An ask answered here stays gone until the daemon agrees.
                    let mut view = view.as_ref().clone();
                    view.asks.retain(|ask| !self.answered.contains(&ask.id));
                    page.hear(view);
                }
                Effect::Nothing
            }
            EventBody::Asks(asks) => {
                // A push without an answered ask is past the answer; until
                // then the push is older than what the daemon took.
                self.answered
                    .retain(|answered| asks.iter().any(|ask| ask.id == *answered));
                let asks: Vec<AskView> = asks
                    .iter()
                    .filter(|ask| !self.answered.contains(&ask.id))
                    .cloned()
                    .collect();
                // The detail shows the ask the person opened; once that ask
                // goes, close it before the pick clamps onto a neighbour.
                let opened = self.ask_pick.id;
                if self.detail && !asks.iter().any(|ask| Some(ask.id) == opened) {
                    self.close_detail();
                }
                let effect = self.hear_of(&asks);
                self.asks = asks;
                self.ask_pick.refresh(&self.ask_ids());
                self.close_prompt_of_gone_ask();
                effect
            }
            EventBody::Terminal(frame) => {
                if let Topic::Terminal(terminal) = event.topic {
                    self.hear_frame(terminal, frame);
                }
                Effect::Nothing
            }
            _ => Effect::Nothing,
        }
    }

    /// Marks `asks` seen; rings when one is new and this isn't the first snapshot.
    fn hear_of(&mut self, asks: &[AskView]) -> Effect {
        let mut fresh = false;
        for ask in asks {
            fresh |= self.seen.insert(ask.id);
        }
        let first = !self.seeded;
        self.seeded = true;
        if fresh && !first && self.bell_on {
            Effect::Bell
        } else {
            Effect::Nothing
        }
    }

    /// The patches the top pane lists: closed ones only when asked for.
    pub(crate) fn visible_patches(&self) -> Vec<&PatchSummary> {
        self.patches
            .iter()
            .filter(|patch| self.show_closed || patch.status != PatchStatus::Closed)
            .collect()
    }

    fn visible_patch_ids(&self) -> Vec<PatchId> {
        self.visible_patches()
            .iter()
            .map(|patch| patch.id)
            .collect()
    }

    fn ask_ids(&self) -> Vec<AskId> {
        self.asks.iter().map(|ask| ask.id).collect()
    }

    pub(crate) fn picked_patch(&self) -> Option<PatchId> {
        self.patch_pick.id
    }

    pub(crate) fn picked_ask(&self) -> Option<&AskView> {
        let id = self.ask_pick.id?;
        self.asks.iter().find(|ask| ask.id == id)
    }

    pub(crate) fn key(&mut self, key: Key) -> Flow {
        if key == Key::Interrupt {
            return Flow::Quit;
        }
        self.notice = None;
        if self.prompt.is_some() {
            return self.prompt_key(key);
        }
        if key == Key::Char('q') {
            return Flow::Quit;
        }
        if key == Key::Palette {
            self.help = false;
            self.prompt = Some(Prompt::Palette {
                query: String::new(),
                at: 0,
            });
            return Flow::Go;
        }
        if self.help {
            self.help = false;
            return Flow::Go;
        }
        if let Some(flow) = self.output_key(key) {
            return flow;
        }
        if let Some(flow) = self.action_key(key) {
            return flow;
        }
        match key {
            Key::Up | Key::Char('k') => self.step(false),
            Key::Down | Key::Char('j') => self.step(true),
            Key::Tab => {
                self.detail = false;
                self.pane = match self.pane {
                    Pane::Patches => Pane::Main,
                    Pane::Main => Pane::Asks,
                    Pane::Asks => Pane::Patches,
                };
            }
            Key::Enter => match self.pane {
                Pane::Patches if self.page.is_some() => self.pane = Pane::Main,
                Pane::Main if !self.detail => self.open_row(),
                Pane::Asks => self.open_ask(),
                _ => {}
            },
            Key::Esc if self.detail => self.close_detail(),
            Key::Esc if self.pane == Pane::Main => self.pane = Pane::Patches,
            Key::Char('[' | ']') if self.pane == Pane::Main && !self.detail => {
                if let Some(page) = &mut self.page {
                    page.tab = page.tab.other();
                }
            }
            Key::Char('y') if self.pane != Pane::Asks && self.page.is_some() && !self.detail => {
                return self.copy_workdir();
            }
            Key::Char('a') if !self.detail && self.pane == Pane::Patches => {
                self.show_closed = !self.show_closed;
                self.patch_pick.refresh(&self.visible_patch_ids());
                self.follow_pick();
            }
            Key::Char('n') if !self.detail => {
                self.prompt = Some(Prompt::Start {
                    text: String::new(),
                });
            }
            Key::Char('m') if self.on_the_session() => {
                self.prompt = Some(Prompt::Message {
                    text: String::new(),
                });
            }
            Key::Char('b') => self.bell_on = !self.bell_on,
            Key::Char('?') => self.help = true,
            Key::Esc | Key::Char(_) | Key::Backspace | Key::Interrupt | Key::Palette => {}
        }
        Flow::Go
    }

    /// Keys for the output pane while it has the focus; `None` for any other key.
    fn output_key(&mut self, key: Key) -> Option<Flow> {
        if self.detail || self.pane != Pane::Main {
            return None;
        }
        let lines = self.output_lines();
        let page = self.page.as_mut().filter(|page| page.tab == Tab::Output)?;
        match key {
            Key::Up | Key::Char('k') => page.scroll_back(lines),
            Key::Down | Key::Char('j') => page.scroll_forward(),
            Key::Char('G') => page.scroll_to_end(),
            _ => return None,
        }
        Some(Flow::Go)
    }

    /// Keys that answer the open ask, or pause, resume, close or reopen the
    /// picked patch; `None` for any other key.
    fn action_key(&mut self, key: Key) -> Option<Flow> {
        let Key::Char(c) = key else { return None };
        if self.detail {
            let ask = self.picked_ask()?.clone();
            return match ask.kind {
                AskKind::Next => self.next_key(c, &ask),
                AskKind::Review => self.review_key(c, &ask),
                AskKind::Question | AskKind::Permission => self.harness_key(c, &ask),
                _ => "crRgfxaCF".contains(c).then_some(Flow::Go),
            };
        }
        let patch = match self.pane {
            Pane::Patches | Pane::Main => self.page.as_ref().map(|page| page.patch),
            Pane::Asks => return None,
        };
        let (method, sent) = match c {
            'p' | 'u' | 'o' if self.offline() => return Some(Flow::Go),
            'p' => (Method::PatchPause { patch: patch? }, Sent::Pause),
            'u' => (Method::PatchResume { patch: patch? }, Sent::Resume),
            'o' => (Method::PatchReopen { patch: patch? }, Sent::Reopen),
            'x' => {
                let target = Target::Patch(patch?);
                self.prompt = Some(Prompt::Resolution { target, at: 0 });
                return Some(Flow::Go);
            }
            _ => return None,
        };
        self.sent = Some(sent);
        Some(Flow::Call(method))
    }

    /// Keeps the middle column on the patch picked on the left: a newly
    /// picked patch gets a new page, whose subscribe [`View::wants`] sends.
    /// It opens on the output of the run working now.
    fn follow_pick(&mut self) {
        let picked = self.patch_pick.id;
        if self.page.as_ref().map(|page| page.patch) == picked {
            return;
        }
        self.page = picked.map(PatchPage::new);
    }

    /// Enter in the ask queue: the picked ask's detail opens in the middle,
    /// and the left picks its patch.
    fn open_ask(&mut self) {
        let Some(ask) = self.picked_ask() else { return };
        let patch = ask.patch;
        if let Some(at) = self.visible_patch_ids().iter().position(|id| *id == patch) {
            self.patch_pick.at = at;
            self.patch_pick.id = Some(patch);
            self.follow_pick();
        }
        self.detail = true;
        self.detail_from = Pane::Asks;
        self.pane = Pane::Main;
    }

    /// Enter on the page: an ask opens its detail; a run has nothing to open yet.
    fn open_row(&mut self) {
        let Some(Row::Ask(ask)) = self.page.as_ref().and_then(PatchPage::picked) else {
            return;
        };
        let id = ask.id;
        // The detail is the queue's: an ask the patch's view lists before the
        // `asks` push does joins the queue now; that push confirms it.
        let at = match self.asks.iter().position(|ask| ask.id == id) {
            Some(at) => at,
            None => {
                self.asks.push(ask.clone());
                self.asks.len() - 1
            }
        };
        self.ask_pick.at = at;
        self.ask_pick.id = Some(id);
        self.detail = true;
        self.detail_from = Pane::Main;
    }

    /// Whether the middle has the focus and shows the picked run's session.
    pub(crate) fn on_the_session(&self) -> bool {
        self.pane == Pane::Main
            && !self.detail
            && self
                .page
                .as_ref()
                .is_some_and(|page| page.tab == Tab::Output)
    }

    /// A key in the session's message box: Enter sends it to the picked run.
    fn message_key(&mut self, key: Key, mut text: String) -> Flow {
        match key {
            Key::Enter => return self.message(text),
            Key::Esc => return Flow::Go,
            Key::Backspace => {
                text.pop();
            }
            Key::Char(c) => text.push(c),
            Key::Up | Key::Down | Key::Tab | Key::Interrupt | Key::Palette => {}
        }
        self.prompt = Some(Prompt::Message { text });
        Flow::Go
    }

    /// Sends a message to the picked run's agent: at once as Continue on the
    /// run's open `next` ask, or once it opens while the run still works.
    fn message(&mut self, text: String) -> Flow {
        let typed = text.trim().to_string();
        if typed.is_empty() {
            self.fail("type a message first, or Esc to cancel");
            self.prompt = Some(Prompt::Message { text });
            return Flow::Go;
        }
        let Some((patch, run)) = self
            .page
            .as_ref()
            .and_then(|page| Some((page.patch, page.picked_run()?.clone())))
        else {
            self.fail("this patch has no run to message yet");
            return Flow::Go;
        };
        if let Some(ask) = self.waiting_ask(patch, &run.key) {
            return self.carry_on(ask, typed);
        }
        if matches!(run.state, RunState::Pending | RunState::Live) {
            self.queued = Some(Queued {
                patch,
                run: run.key,
                text: typed,
            });
            self.tell("the message goes to the agent when it stops");
            return Flow::Go;
        }
        self.fail("this run is neither working nor waiting for you");
        Flow::Go
    }

    /// Whether the picked run takes a message: it works, or it stopped and
    /// waits for the person.
    pub(crate) fn takes_a_message(&self) -> bool {
        let Some(page) = &self.page else { return false };
        page.picked_run().is_some_and(|run| {
            matches!(run.state, RunState::Pending | RunState::Live)
                || self.waiting_ask(page.patch, &run.key).is_some()
        })
    }

    /// The open `next` ask run `run` of `patch` raised when it stopped, as the
    /// queue or the patch's page lists it.
    pub(crate) fn waiting_ask(&self, patch: PatchId, run: &RunKey) -> Option<AskId> {
        let on_the_page = self
            .page
            .iter()
            .filter(|page| page.patch == patch)
            .filter_map(|page| page.view.as_ref())
            .flat_map(|view| &view.asks);
        self.asks
            .iter()
            .chain(on_the_page)
            .find(|ask| {
                ask.patch == patch && ask.kind == AskKind::Next && ask.run.as_ref() == Some(run)
            })
            .map(|ask| ask.id)
    }

    /// Continue on `ask` with `text` as the agent's next message.
    fn carry_on(&mut self, ask: AskId, text: String) -> Flow {
        let mut answer = self.answer_of(ask, None, Some(AnswerAction::Continue), None);
        answer.text = Some(text);
        self.send(answer)
    }

    fn copy_workdir(&mut self) -> Flow {
        let path = self
            .page
            .as_ref()
            .and_then(|page| page.workdir(&self.patches));
        match path {
            Some(path) => {
                self.tell("copied the workdir path");
                Flow::Copy(path)
            }
            None => Flow::Go,
        }
    }

    fn next_key(&mut self, c: char, ask: &AskView) -> Option<Flow> {
        let action = match c {
            'c' => AnswerAction::Continue,
            'r' => AnswerAction::Rerun { from_start: false },
            'R' => AnswerAction::Rerun { from_start: true },
            'g' => {
                if ask.steps.is_empty() {
                    self.fail("this ask has no steps to go to");
                } else {
                    self.prompt = Some(Prompt::Steps { ask: ask.id, at: 0 });
                }
                return Some(Flow::Go);
            }
            'f' => return Some(self.read_workflows(ask)),
            'x' => {
                let target = Target::Ask(ask.id);
                self.prompt = Some(Prompt::Resolution { target, at: 0 });
                return Some(Flow::Go);
            }
            _ => return None,
        };
        self.ask_note(ask.id, Some(action), None);
        Some(Flow::Go)
    }

    fn review_key(&mut self, c: char, ask: &AskView) -> Option<Flow> {
        let review = match c {
            'a' => ReviewAnswer::Approve,
            'C' => ReviewAnswer::Changes { fresh: false },
            'F' => ReviewAnswer::Changes { fresh: true },
            _ => return None,
        };
        self.ask_note(ask.id, None, Some(review));
        Some(Flow::Go)
    }

    /// A question or permission ask: `1`-`9` pick that choice; on a question,
    /// `n` answers with a note alone. Choices past the ninth are answered by
    /// note. A permission answer is `allow`, `always` or `deny`, so `n` is not
    /// bound there.
    fn harness_key(&mut self, c: char, ask: &AskView) -> Option<Flow> {
        let answer = match c {
            'n' if ask.kind == AskKind::Question => self.answer_of(ask.id, None, None, None),
            // A question with no choices takes a note alone.
            '1'..='9' if ask.choices.is_empty() => return None,
            '1'..='9' => {
                let at = c as usize - '1' as usize;
                let Some(choice) = ask.choices.get(at) else {
                    self.fail("this ask has no such choice");
                    return Some(Flow::Go);
                };
                // A permission's `allow` and `always` take no reason, so they go at once.
                if ask.kind == AskKind::Permission && matches!(choice.as_str(), "allow" | "always")
                {
                    if self.offline() {
                        return Some(Flow::Go);
                    }
                    let answer = self.answer_of(ask.id, Some(choice.clone()), None, None);
                    return Some(self.send(answer));
                }
                self.answer_of(ask.id, Some(choice.clone()), None, None)
            }
            _ => return None,
        };
        self.prompt = Some(Prompt::Note {
            answer,
            text: String::new(),
        });
        Some(Flow::Go)
    }

    /// Opens the note prompt for an answer with this action or review.
    fn ask_note(&mut self, ask: AskId, action: Option<AnswerAction>, review: Option<ReviewAnswer>) {
        let answer = self.answer_of(ask, None, action, review);
        self.prompt = Some(Prompt::Note {
            answer,
            text: String::new(),
        });
    }

    fn answer_of(
        &self,
        ask: AskId,
        choice: Option<String>,
        action: Option<AnswerAction>,
        review: Option<ReviewAnswer>,
    ) -> AskAnswer {
        AskAnswer {
            ask,
            choice,
            text: None,
            action,
            review,
            confirm: false,
        }
    }

    fn read_workflows(&mut self, ask: &AskView) -> Flow {
        let repo = self.patches.iter().find(|patch| patch.id == ask.patch);
        match repo {
            Some(patch) => Flow::ReadWorkflows(PathBuf::from(&patch.repo)),
            None => {
                self.fail("this ask's patch isn't listed yet; try again in a moment");
                Flow::Go
            }
        }
    }

    pub(crate) fn fail(&mut self, text: &str) {
        self.notice = Some(Notice {
            text: text.to_string(),
            error: true,
        });
    }

    pub(crate) fn tell(&mut self, text: &str) {
        self.notice = Some(Notice {
            text: text.to_string(),
            error: false,
        });
    }

    /// Whether the daemon is out of reach; says so when it is. A call made now
    /// would only fail with a socket error, and one kept for later could
    /// answer an ask that was answered elsewhere in the meantime.
    fn offline(&mut self) -> bool {
        if !self.connected {
            self.fail("not connected, try again once reconnected");
        }
        !self.connected
    }

    /// A key while a picker, the note or the confirm box is open.
    fn prompt_key(&mut self, key: Key) -> Flow {
        let Some(prompt) = self.prompt.take() else {
            return Flow::Go;
        };
        let sends = matches!(
            (&prompt, key),
            (
                Prompt::Note { .. } | Prompt::Start { .. } | Prompt::Message { .. },
                Key::Enter
            ) | (Prompt::Confirm { .. }, Key::Char('y'))
                | (
                    Prompt::Cleanup {
                        target: Target::Patch(_),
                        ..
                    },
                    Key::Enter
                )
        );
        if sends && self.offline() {
            // The prompt, and a half-typed note, wait for the daemon.
            self.prompt = Some(prompt);
            return Flow::Go;
        }
        match prompt {
            Prompt::Note { answer, text } => self.note_key(key, answer, text),
            Prompt::Start { text } => self.start_key(key, text),
            Prompt::Message { text } => self.message_key(key, text),
            Prompt::Palette { query, at } => self.palette_key(key, query, at),
            Prompt::Confirm { resend, .. } => match key {
                Key::Char('y') => self.confirmed(resend),
                // Any other key cancels, as the footer says.
                _ => Flow::Go,
            },
            picker => self.picker_key(key, picker),
        }
    }

    fn note_key(&mut self, key: Key, mut answer: AskAnswer, mut text: String) -> Flow {
        match key {
            Key::Enter => {
                answer.text = (!text.trim().is_empty()).then(|| text.trim().to_string());
                // The core refuses an answer that says nothing; keep typing.
                if answer.text.is_none()
                    && answer.choice.is_none()
                    && answer.action.is_none()
                    && answer.review.is_none()
                {
                    self.fail("type a note first, or Esc to cancel");
                    self.prompt = Some(Prompt::Note { answer, text });
                    return Flow::Go;
                }
                return self.send(answer);
            }
            Key::Esc => return Flow::Go,
            Key::Backspace => {
                text.pop();
            }
            Key::Char(c) => text.push(c),
            Key::Up | Key::Down | Key::Tab | Key::Interrupt | Key::Palette => {}
        }
        self.prompt = Some(Prompt::Note { answer, text });
        Flow::Go
    }

    /// A key in the new patch's prompt: Enter starts it in [`View::repo`].
    fn start_key(&mut self, key: Key, mut text: String) -> Flow {
        match key {
            Key::Enter => {
                let brief = text.trim().to_string();
                if brief.is_empty() {
                    self.fail("type what the patch should do first, or Esc to cancel");
                    self.prompt = Some(Prompt::Start { text });
                    return Flow::Go;
                }
                let Some(repo) = self.repo.clone() else {
                    self.fail("start the TUI in a repo to start a patch there");
                    return Flow::Go;
                };
                return Flow::Start(PatchStart {
                    repo,
                    workflow: None,
                    brief,
                    name: None,
                    branch: None,
                    reuse_branch: false,
                    autonomy: None,
                });
            }
            Key::Esc => return Flow::Go,
            Key::Backspace => {
                text.pop();
            }
            Key::Char(c) => text.push(c),
            Key::Up | Key::Down | Key::Tab | Key::Interrupt | Key::Palette => {}
        }
        self.prompt = Some(Prompt::Start { text });
        Flow::Go
    }

    /// The daemon's reply to a [`Flow::Start`]: the new patch is picked once
    /// a push lists it.
    pub(crate) fn started(&mut self, result: Result<PatchId, CallError>) {
        match result {
            Ok(patch) => {
                self.tell("started");
                if self.pick_patch(patch) {
                    self.pane = Pane::Main;
                } else {
                    self.started = Some(patch);
                }
            }
            Err(error) => self.fail(&error.to_string()),
        }
    }

    /// A key in the palette: typing narrows, Enter runs the picked command
    /// as its key, Esc or Ctrl-K closes it.
    fn palette_key(&mut self, key: Key, mut query: String, mut at: usize) -> Flow {
        let len = palette::commands(self, &query).len();
        match key {
            Key::Enter => {
                let command = palette::commands(self, &query).into_iter().nth(at);
                return match command {
                    Some(Command { key, .. }) => self.key(key),
                    None => Flow::Go,
                };
            }
            Key::Esc | Key::Palette => return Flow::Go,
            Key::Up => at = at.saturating_sub(1),
            Key::Down | Key::Tab => at = (at + 1).min(len.saturating_sub(1)),
            Key::Backspace => {
                query.pop();
                at = 0;
            }
            Key::Char(c) => {
                query.push(c);
                at = 0;
            }
            Key::Interrupt => {}
        }
        self.prompt = Some(Prompt::Palette { query, at });
        Flow::Go
    }

    /// Picks this patch on the left and shows it in the middle; false when
    /// no list shows it yet.
    fn pick_patch(&mut self, patch: PatchId) -> bool {
        let Some(at) = self.visible_patch_ids().iter().position(|id| *id == patch) else {
            return false;
        };
        self.patch_pick.at = at;
        self.patch_pick.id = Some(patch);
        self.follow_pick();
        true
    }

    /// What the last draw shows at this cell, topmost first.
    fn hit_at(&self, column: u16, row: u16) -> Option<Hit> {
        let at = Position::new(column, row);
        self.hits
            .borrow()
            .iter()
            .rev()
            .find(|(area, _)| area.contains(at))
            .map(|(_, hit)| hit.clone())
    }

    /// A left click: picks what is under it, and opens an ask, a picker's
    /// row or a page's already-picked ask.
    pub(crate) fn click(&mut self, column: u16, row: u16) -> Flow {
        self.notice = None;
        self.help = false;
        let Some(hit) = self.hit_at(column, row) else {
            return Flow::Go;
        };
        if self.prompt.is_some() {
            return match hit {
                Hit::PromptRow(row) => {
                    self.set_prompt_row(row);
                    self.key(Key::Enter)
                }
                _ => Flow::Go,
            };
        }
        match hit {
            Hit::Pane(pane) => {
                if pane != Pane::Main {
                    self.detail = false;
                }
                self.pane = pane;
            }
            Hit::Patch(patch) => {
                self.detail = false;
                self.pane = Pane::Patches;
                self.pick_patch(patch);
            }
            Hit::Ask(ask) => {
                self.pane = Pane::Asks;
                if let Some(at) = self.ask_ids().iter().position(|id| *id == ask) {
                    self.ask_pick.at = at;
                    self.ask_pick.id = Some(ask);
                    self.open_ask();
                }
            }
            Hit::Tab(tab) => {
                self.detail = false;
                self.pane = Pane::Main;
                if let Some(page) = &mut self.page {
                    page.tab = tab;
                }
            }
            Hit::PageRow(at) => {
                self.pane = Pane::Main;
                let again = self.page.as_mut().and_then(|page| page.pick_row(at));
                if again == Some(true) {
                    self.open_row();
                }
            }
            Hit::Message => {
                self.pane = Pane::Main;
                self.prompt = Some(Prompt::Message {
                    text: String::new(),
                });
            }
            Hit::PromptRow(_) => {}
        }
        Flow::Go
    }

    /// The wheel: moves the list or scrolls the output under the pointer,
    /// or a picker's row, as `j`/`k` would.
    pub(crate) fn wheel(&mut self, column: u16, row: u16, down: bool) -> Flow {
        let key = if down { Key::Down } else { Key::Up };
        if matches!(
            self.prompt,
            Some(Prompt::Palette { .. } | Prompt::Steps { .. } | Prompt::Workflows { .. })
                | Some(Prompt::Resolution { .. } | Prompt::Cleanup { .. })
        ) {
            return self.key(key);
        }
        if self.prompt.is_some() || self.help {
            return Flow::Go;
        }
        let pane = match self.hit_at(column, row) {
            Some(Hit::Pane(pane)) => pane,
            Some(Hit::Patch(_)) => Pane::Patches,
            Some(Hit::Ask(_)) => Pane::Asks,
            Some(Hit::Tab(_) | Hit::PageRow(_)) => Pane::Main,
            _ => return Flow::Go,
        };
        if self.detail && pane != Pane::Main {
            self.detail = false;
        }
        self.pane = pane;
        self.key(key)
    }

    fn set_prompt_row(&mut self, row: usize) {
        if let Some(
            Prompt::Steps { at, .. }
            | Prompt::Workflows { at, .. }
            | Prompt::Resolution { at, .. }
            | Prompt::Cleanup { at, .. }
            | Prompt::Palette { at, .. },
        ) = &mut self.prompt
        {
            *at = row;
        }
    }

    /// Sends the call a refusal stopped, now confirmed.
    fn confirmed(&mut self, mut resend: Method) -> Flow {
        match &mut resend {
            Method::AskAnswer(answer) => answer.confirm = true,
            Method::PatchClose(close) => close.confirm = true,
            _ => return Flow::Go,
        }
        match resend {
            Method::AskAnswer(answer) => self.send(answer),
            Method::PatchClose(close) => self.send_close(close),
            _ => Flow::Go,
        }
    }

    fn send_close(&mut self, close: PatchClose) -> Flow {
        self.sent = Some(Sent::Close(close.clone()));
        Flow::Call(Method::PatchClose(close))
    }

    fn send(&mut self, answer: AskAnswer) -> Flow {
        self.sent = Some(Sent::Answer(answer.clone()));
        Flow::Call(Method::AskAnswer(answer))
    }

    /// Moves in a picker, picks, or backs out of it.
    fn picker_key(&mut self, key: Key, mut prompt: Prompt) -> Flow {
        let len = self.picker_len(&prompt);
        let at = match &mut prompt {
            Prompt::Steps { at, .. }
            | Prompt::Workflows { at, .. }
            | Prompt::Resolution { at, .. }
            | Prompt::Cleanup { at, .. } => at,
            _ => return Flow::Go,
        };
        match key {
            Key::Up | Key::Char('k') => *at = at.saturating_sub(1),
            Key::Down | Key::Char('j') => *at = (*at + 1).min(len.saturating_sub(1)),
            Key::Enter => return self.pick(prompt),
            Key::Esc => return Flow::Go,
            _ => {}
        }
        self.prompt = Some(prompt);
        Flow::Go
    }

    fn picker_len(&self, prompt: &Prompt) -> usize {
        match prompt {
            Prompt::Steps { ask, .. } => self
                .asks
                .iter()
                .find(|other| other.id == *ask)
                .map_or(0, |ask| ask.steps.len()),
            Prompt::Workflows { found, .. } => found.len(),
            _ => 2,
        }
    }

    /// The row a picker is on becomes the answer's action, then its note; a
    /// patch's Close has no note and is sent at once.
    fn pick(&mut self, prompt: Prompt) -> Flow {
        match prompt {
            Prompt::Steps { ask, at } => {
                let step = self
                    .asks
                    .iter()
                    .find(|other| other.id == ask)
                    .and_then(|ask| ask.steps.get(at).cloned());
                if let Some(step) = step {
                    self.ask_note(ask, Some(AnswerAction::GoToStep { step }), None);
                }
                Flow::Go
            }
            Prompt::Workflows { ask, found, at } => {
                if let Some(workflow) = found.get(at).cloned() {
                    self.ask_note(
                        ask,
                        Some(AnswerAction::FollowUp {
                            workflow: Some(workflow),
                        }),
                        None,
                    );
                }
                Flow::Go
            }
            Prompt::Resolution { target, at } => {
                let resolution = [Resolution::Done, Resolution::Dropped][at.min(1)];
                self.prompt = Some(Prompt::Cleanup {
                    target,
                    resolution,
                    at: 0,
                });
                Flow::Go
            }
            Prompt::Cleanup {
                target,
                resolution,
                at,
            } => {
                let cleanup = [Cleanup::Keep, Cleanup::Delete][at.min(1)];
                match target {
                    Target::Ask(ask) => {
                        let action = AnswerAction::Close {
                            resolution,
                            cleanup,
                        };
                        self.ask_note(ask, Some(action), None);
                        Flow::Go
                    }
                    Target::Patch(patch) => self.send_close(PatchClose {
                        patch,
                        resolution,
                        cleanup,
                        confirm: false,
                    }),
                }
            }
            Prompt::Note { .. }
            | Prompt::Confirm { .. }
            | Prompt::Start { .. }
            | Prompt::Message { .. }
            | Prompt::Palette { .. } => Flow::Go,
        }
    }

    /// Pasted text: typed into an open note on one line, so a newline in it
    /// never sends the answer; ignored anywhere else.
    pub(crate) fn paste(&mut self, pasted: &str) {
        if let Some(
            Prompt::Note { text, .. }
            | Prompt::Start { text }
            | Prompt::Message { text }
            | Prompt::Palette { query: text, .. },
        ) = &mut self.prompt
        {
            // The note is one line: a pasted newline (`\r`, `\n` or both)
            // or tab becomes one space, so the words on either side stay
            // apart; other control characters would only garble the screen.
            for c in pasted.chars() {
                if matches!(c, '\r' | '\n' | '\t') {
                    if !text.is_empty() && !text.ends_with(' ') {
                        text.push(' ');
                    }
                } else if !c.is_control() {
                    text.push(c);
                }
            }
        }
    }

    /// The daemon's reply to the last [`Flow::Call`].
    pub(crate) fn called(&mut self, result: Result<(), CallError>) {
        let Some(sent) = self.sent.take() else { return };
        match (sent, result) {
            (Sent::Answer(answer), Ok(())) => {
                self.answered.insert(answer.ask);
                self.drop_ask(answer.ask);
                self.tell("answered");
            }
            (Sent::Close(_), Ok(())) => self.tell("closed"),
            (Sent::Reopen, Ok(())) => self.tell("reopened"),
            (Sent::Pause, Ok(())) => self.tell("paused"),
            (Sent::Resume, Ok(())) => self.tell("resumed"),
            (Sent::Answer(answer), Err(CallError::Rpc(error)))
                if error.code == code::ASK_CLOSED =>
            {
                self.answered.insert(answer.ask);
                self.drop_ask(answer.ask);
                self.fail("that ask was already answered");
            }
            (sent @ (Sent::Answer(_) | Sent::Close(_)), Err(CallError::Rpc(error)))
                if error.code == code::UNFINISHED_WORK =>
            {
                match error.data {
                    Some(ErrorData::UnfinishedWork {
                        changed,
                        commits,
                        tip,
                        locked,
                    }) => {
                        let lost = lost_text(&changed, commits, tip.as_deref(), locked.as_deref());
                        let resend = match sent {
                            Sent::Answer(answer) => Method::AskAnswer(answer),
                            Sent::Close(close) => Method::PatchClose(close),
                            _ => return,
                        };
                        self.prompt = Some(Prompt::Confirm { resend, lost });
                    }
                    _ => self.fail(&error.message),
                }
            }
            (_, Err(error)) => self.fail(&error.to_string()),
        }
    }

    /// The repo's workflow files for the Follow up picker, or why they couldn't be read.
    pub(crate) fn workflows(&mut self, found: Result<Vec<WorkflowSource>, String>) {
        let Some(ask) = self.picked_ask().map(|ask| ask.id) else {
            return;
        };
        match found {
            Ok(found) if found.is_empty() => {
                self.fail("this repo has no workflows to follow up with")
            }
            Ok(found) => self.prompt = Some(Prompt::Workflows { ask, found, at: 0 }),
            Err(why) => self.fail(&why),
        }
    }

    /// An answered ask leaves the queue at once; the next `asks` push confirms it.
    fn drop_ask(&mut self, ask: AskId) {
        self.asks.retain(|other| other.id != ask);
        if let Some(page) = &mut self.page {
            page.forget_ask(ask);
        }
        self.ask_pick.refresh(&self.ask_ids());
        self.close_detail();
        self.prompt = None;
    }

    /// The detail closes, and the focus goes back to the column it was
    /// opened from: the queue, to pick the next ask, or the patch's tab.
    fn close_detail(&mut self) {
        if self.detail {
            self.detail = false;
            self.pane = self.detail_from;
        }
    }

    fn close_prompt_of_gone_ask(&mut self) {
        let ask = match &self.prompt {
            Some(
                Prompt::Steps { ask, .. }
                | Prompt::Workflows { ask, .. }
                | Prompt::Resolution {
                    target: Target::Ask(ask),
                    ..
                }
                | Prompt::Cleanup {
                    target: Target::Ask(ask),
                    ..
                },
            ) => *ask,
            Some(Prompt::Note { answer, .. }) => answer.ask,
            Some(Prompt::Confirm {
                resend: Method::AskAnswer(answer),
                ..
            }) => answer.ask,
            // A patch's Close, or no prompt: no ask to go.
            _ => return,
        };
        if !self.asks.iter().any(|other| other.id == ask) {
            self.prompt = None;
            self.fail("ask answered elsewhere");
        }
    }

    fn step(&mut self, down: bool) {
        if self.detail {
            return;
        }
        match self.pane {
            Pane::Patches => {
                let ids = self.visible_patch_ids();
                self.patch_pick.step(&ids, down);
                self.follow_pick();
            }
            Pane::Main => {
                if let Some(page) = &mut self.page {
                    page.step(down);
                }
            }
            Pane::Asks => {
                let ids = self.ask_ids();
                self.ask_pick.step(&ids, down);
            }
        }
    }

    /// The connection broke.
    pub(crate) fn lost(&mut self) {
        self.connected = false;
    }

    /// The daemon answered `initialize` (again), as `daemon_version`.
    pub(crate) fn found(&mut self, daemon_version: &str, mine: &str) {
        self.connected = true;
        self.refused = None;
        self.version_warning = (daemon_version != mine).then(|| {
            format!("the daemon is {daemon_version}, this is {mine}; run `patchbay daemon restart`")
        });
    }
}

/// What closing and deleting would lose, as `patchbay answer` words it.
fn lost_text(changed: &[String], commits: u32, tip: Option<&str>, locked: Option<&str>) -> String {
    let mut lines = vec!["closing and deleting the workdir would lose:".to_string()];
    if !changed.is_empty() {
        lines.push(format!("  uncommitted changes: {}", changed.join(", ")));
    }
    if commits > 0 {
        let tip = tip.map_or_else(String::new, |tip| format!(" (tip {tip})"));
        lines.push(format!("  {commits} commits no other branch has{tip}"));
    }
    if let Some(why) = locked {
        lines.push(format!("  the workdir is locked: {why}"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::*;

    fn asks_event(asks: &[AskView]) -> Event {
        event("asks", "asks", serde_json::json!(asks))
    }

    #[test]
    fn a_daemon_of_another_build_is_named_with_its_commit() {
        let mut view = View::new();

        view.found("0.0.0 (abc1234)", "0.0.0 (dev)");

        assert_eq!(
            view.version_warning.as_deref(),
            Some(
                "the daemon is 0.0.0 (abc1234), this is 0.0.0 (dev); run `patchbay daemon restart`"
            )
        );
    }

    #[test]
    fn new_ask_rings_once() {
        let (a, b, c) = (ask(1, 1, "next"), ask(2, 1, "review"), ask(3, 2, "next"));
        let mut view = View::new();
        view.found("1.0.0", "1.0.0");

        let first = view.apply(&asks_event(std::slice::from_ref(&a)));
        let second = view.apply(&asks_event(&[a.clone(), b.clone()]));
        let same = view.apply(&asks_event(&[a.clone(), b.clone()]));
        view.lost();
        view.found("1.0.0", "1.0.0");
        let after_reconnect = view.apply(&asks_event(&[a, b, c]));

        assert_eq!(first, Effect::Nothing);
        assert_eq!(second, Effect::Bell);
        assert_eq!(same, Effect::Nothing);
        assert_eq!(after_reconnect, Effect::Bell);
    }

    #[test]
    fn an_ask_seen_before_never_rings_again() {
        let (a, b) = (ask(1, 1, "next"), ask(2, 1, "next"));
        let mut view = View::new();
        view.apply(&asks_event(std::slice::from_ref(&a)));
        view.apply(&asks_event(&[a.clone(), b.clone()]));

        let back = view.apply(&asks_event(std::slice::from_ref(&b)));
        let again = view.apply(&asks_event(&[a, b]));

        assert_eq!(back, Effect::Nothing);
        assert_eq!(again, Effect::Nothing);
    }

    #[test]
    fn the_bell_key_silences_the_bell() {
        let mut view = View::new();
        view.apply(&asks_event(&[]));
        view.key(Key::Char('b'));

        let rang = view.apply(&asks_event(&[ask(1, 1, "next")]));

        assert_eq!(rang, Effect::Nothing);
    }

    #[test]
    fn hidden_closed_patches_show_on_key() {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running"), patch(2, "done-one", "closed")]),
        ));
        let before = view.visible_patches().len();

        view.key(Key::Char('a'));
        let after = view.visible_patches().len();

        assert_eq!((before, after), (1, 2));
    }

    #[test]
    fn selection_stays_on_its_ask_or_clamps() {
        let (a, b, c) = (ask(1, 1, "next"), ask(2, 1, "next"), ask(3, 1, "next"));
        let mut view = View::new();
        view.apply(&asks_event(&[a.clone(), b.clone(), c.clone()]));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Down);
        view.key(Key::Down);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(c.id));

        view.apply(&asks_event(&[a.clone(), c.clone()]));
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(c.id));

        view.apply(&asks_event(&[a, b.clone()]));
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(b.id));
    }

    #[test]
    fn q_quits_and_keys_move_between_panes() {
        let mut view = View::new();

        assert_eq!(view.key(Key::Tab), Flow::Go);
        assert_eq!(view.pane, Pane::Main);
        assert_eq!(view.key(Key::Tab), Flow::Go);
        assert_eq!(view.pane, Pane::Asks);
        assert_eq!(view.key(Key::Char('q')), Flow::Quit);
    }

    #[test]
    fn the_detail_closes_when_its_ask_goes() {
        let (a, b) = (ask(1, 1, "next"), ask(2, 2, "review"));
        let mut view = View::new();
        view.apply(&asks_event(&[a.clone(), b.clone()]));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);
        assert!(view.detail);

        view.apply(&asks_event(std::slice::from_ref(&b)));

        assert!(
            !view.detail,
            "the detail now shows {:?}, not the ask the person opened",
            view.picked_ask().map(|ask| ask.id)
        );
    }

    #[test]
    fn the_detail_stays_on_its_ask_while_others_come_and_go() {
        let (a, b, c) = (ask(1, 1, "next"), ask(2, 2, "review"), ask(3, 3, "next"));
        let mut view = View::new();
        view.apply(&asks_event(&[a.clone(), b.clone()]));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Down);
        view.key(Key::Enter);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(b.id));

        view.apply(&asks_event(&[c.clone(), b.clone()]));
        assert!(view.detail);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(b.id));

        view.apply(&asks_event(&[b.clone(), a, c]));
        assert!(view.detail);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(b.id));
    }

    #[test]
    fn a_closed_detail_reopens_on_the_neighbour_not_the_gone_ask() {
        let (a, b) = (ask(1, 1, "next"), ask(2, 2, "review"));
        let mut view = View::new();
        view.apply(&asks_event(&[a.clone(), b.clone()]));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);

        view.apply(&asks_event(std::slice::from_ref(&b)));
        view.key(Key::Enter);

        assert!(view.detail);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(b.id));
    }

    #[test]
    fn the_last_ask_going_closes_the_detail() {
        let a = ask(1, 1, "next");
        let mut view = View::new();
        view.apply(&asks_event(std::slice::from_ref(&a)));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);

        view.apply(&asks_event(&[]));
        view.key(Key::Enter);

        assert!(!view.detail);
        assert!(view.picked_ask().is_none());
    }

    #[test]
    fn a_patch_closing_moves_the_pick_off_it() {
        let mut view = View::new();
        let patches = |second: &str| {
            event(
                "patches",
                "patches",
                serde_json::json!([patch(1, "alpha", "running"), patch(2, "beta", second)]),
            )
        };
        view.apply(&patches("running"));
        view.key(Key::Down);
        assert_eq!(view.picked_patch(), view.patches.get(1).map(|p| p.id));

        view.apply(&patches("closed"));

        assert_eq!(view.picked_patch(), view.patches.first().map(|p| p.id));
        view.key(Key::Char('a'));
        assert_eq!(view.picked_patch(), view.patches.first().map(|p| p.id));
    }

    #[test]
    fn an_empty_first_snapshot_still_seeds() {
        let mut view = View::new();
        let first = view.apply(&asks_event(&[]));
        let second = view.apply(&asks_event(&[ask(1, 1, "next")]));

        assert_eq!((first, second), (Effect::Nothing, Effect::Bell));
    }

    #[test]
    fn a_patches_snapshot_does_not_seed_the_bell() {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running")]),
        ));

        let first_asks = view.apply(&asks_event(&[ask(1, 1, "next")]));

        assert_eq!(first_asks, Effect::Nothing);
    }

    #[test]
    fn help_swallows_one_key_but_not_quit() {
        let mut view = View::new();
        view.key(Key::Char('?'));
        assert_eq!(view.key(Key::Tab), Flow::Go);
        assert_eq!(view.pane, Pane::Patches, "the key only closed the help");
        assert!(!view.help);
        view.key(Key::Char('?'));
        assert_eq!(view.key(Key::Char('q')), Flow::Quit);
    }

    #[test]
    fn moving_in_an_empty_pane_picks_nothing() {
        let mut view = View::new();
        view.key(Key::Down);
        view.key(Key::Up);
        view.key(Key::Tab);
        view.key(Key::Down);
        view.key(Key::Enter);

        assert!(view.picked_patch().is_none());
        assert!(view.picked_ask().is_none());
        assert!(!view.detail);
    }

    use pb_proto::{AnswerAction, ErrorData, RpcError, code};

    /// A view with `asks` queued, the first one's detail open.
    fn detail_of(asks: &[AskView]) -> View {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running")]),
        ));
        view.apply(&asks_event(asks));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);
        view
    }

    fn type_in(view: &mut View, text: &str) {
        for c in text.chars() {
            view.key(Key::Char(c));
        }
    }

    fn answer(ask: AskId, text: Option<&str>, action: Option<AnswerAction>) -> AskAnswer {
        AskAnswer {
            ask,
            choice: None,
            text: text.map(str::to_string),
            action,
            review: None,
            confirm: false,
        }
    }

    fn refused(code: i64, data: Option<ErrorData>) -> CallError {
        CallError::Rpc(RpcError {
            code,
            message: "refused".to_string(),
            data,
        })
    }

    fn source(name: &str) -> WorkflowSource {
        WorkflowSource {
            text: format!("name = \"{name}\""),
            path: format!("/r/.patchbay/workflows/{name}.toml"),
        }
    }

    #[test]
    fn answering_sends_ask_answer_and_drops_the_ask() {
        let a = ask(1, 1, "next");
        let mut view = detail_of(std::slice::from_ref(&a));

        assert_eq!(view.key(Key::Char('c')), Flow::Go);
        type_in(&mut view, "looks good");
        let flow = view.key(Key::Enter);
        view.called(Ok(()));

        let sent = answer(a.id, Some("looks good"), Some(AnswerAction::Continue));
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
        assert!(
            view.asks.is_empty(),
            "the ask leaves the queue before the push"
        );
        assert!(view.prompt.is_none());
    }

    #[test]
    fn closed_ask_answer_shows_the_error() {
        let a = ask(1, 1, "next");
        let mut view = detail_of(std::slice::from_ref(&a));
        view.key(Key::Char('c'));
        view.key(Key::Enter);

        view.called(Err(refused(
            code::ASK_CLOSED,
            Some(ErrorData::AskClosed { ask: a.id }),
        )));

        let notice = view.notice.clone().expect("an error line");
        assert!(notice.error);
        assert!(notice.text.contains("already answered"), "{}", notice.text);
        assert!(view.asks.is_empty());
    }

    #[test]
    fn close_with_unfinished_work_confirms_first() {
        let a = ask(1, 1, "next");
        let lost = || {
            refused(
                code::UNFINISHED_WORK,
                Some(ErrorData::UnfinishedWork {
                    changed: vec!["src/a.rs".to_string()],
                    commits: 3,
                    tip: Some("abc123".to_string()),
                    locked: Some("merging".to_string()),
                }),
            )
        };
        let closed = |confirm| {
            let mut sent = answer(
                a.id,
                None,
                Some(AnswerAction::Close {
                    resolution: Resolution::Done,
                    cleanup: pb_proto::Cleanup::Delete,
                }),
            );
            sent.confirm = confirm;
            Flow::Call(Method::AskAnswer(sent))
        };
        let mut view = detail_of(std::slice::from_ref(&a));
        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.key(Key::Down);
        view.key(Key::Enter);
        assert_eq!(view.key(Key::Enter), closed(false));

        view.called(Err(lost()));

        let Some(Prompt::Confirm { lost, .. }) = &view.prompt else {
            panic!("no confirm box: {:?}", view.prompt);
        };
        for part in ["src/a.rs", "3 commits", "abc123", "merging"] {
            assert!(lost.contains(part), "{part} missing from {lost}");
        }
        assert_eq!(view.key(Key::Char('y')), closed(true));

        // Any other key cancels and sends nothing.
        view.called(Err(lost_again()));
        assert_eq!(view.key(Key::Char('n')), Flow::Go);
        assert!(view.prompt.is_none());
    }

    fn patches_with_a_closed_one() -> View {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running"), patch(2, "done-one", "closed")]),
        ));
        view
    }

    #[test]
    fn closed_patches_list_and_reopen_from_the_tui() {
        let mut view = patches_with_a_closed_one();
        view.key(Key::Char('a'));
        view.key(Key::Down);
        let closed = view.picked_patch().expect("the closed row is picked");

        let flow = view.key(Key::Char('o'));
        view.called(Err(CallError::Rpc(RpcError {
            code: code::INVALID_PARAMS,
            message: "the patch was closed with delete".to_string(),
            data: None,
        })));

        assert_eq!(flow, Flow::Call(Method::PatchReopen { patch: closed }));
        let notice = view.notice.clone().expect("the daemon's reason");
        assert!(notice.error);
        assert_eq!(notice.text, "the patch was closed with delete");
    }

    #[test]
    fn x_on_an_open_patch_runs_the_close_pickers_then_closes_it() {
        let mut view = patches_with_a_closed_one();
        let open = view.picked_patch().expect("the open row is picked");

        view.key(Key::Char('x'));
        assert!(matches!(view.prompt, Some(Prompt::Resolution { .. })));
        view.key(Key::Down);
        view.key(Key::Enter);
        assert!(matches!(view.prompt, Some(Prompt::Cleanup { .. })));
        view.key(Key::Down);
        let flow = view.key(Key::Enter);

        assert_eq!(
            flow,
            Flow::Call(Method::PatchClose(pb_proto::PatchClose {
                patch: open,
                resolution: Resolution::Dropped,
                cleanup: Cleanup::Delete,
                confirm: false,
            }))
        );
    }

    #[test]
    fn closing_a_patch_over_unfinished_work_confirms_then_resends_confirmed() {
        let mut view = patches_with_a_closed_one();
        let open = view.picked_patch().expect("the open row is picked");
        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.key(Key::Down);
        view.key(Key::Enter);

        view.called(Err(refused(
            code::UNFINISHED_WORK,
            Some(ErrorData::UnfinishedWork {
                changed: vec!["src/a.rs".to_string()],
                commits: 0,
                tip: None,
                locked: None,
            }),
        )));
        assert!(matches!(view.prompt, Some(Prompt::Confirm { .. })));
        let flow = view.key(Key::Char('y'));

        assert_eq!(
            flow,
            Flow::Call(Method::PatchClose(pb_proto::PatchClose {
                patch: open,
                resolution: Resolution::Done,
                cleanup: Cleanup::Delete,
                confirm: true,
            }))
        );
    }

    #[test]
    fn qa_esc_out_of_a_patch_close_picker_sends_nothing() {
        let mut view = patches_with_a_closed_one();
        view.key(Key::Char('x'));
        view.key(Key::Enter);

        let backed_out = view.key(Key::Esc);
        let next = view.key(Key::Enter);

        assert_eq!(backed_out, Flow::Go);
        assert!(view.prompt.is_none());
        assert!(
            !matches!(next, Flow::Call(Method::PatchClose(_))),
            "{next:?}"
        );
    }

    #[test]
    fn qa_any_key_but_y_cancels_a_patch_close_confirm() {
        let mut view = patches_with_a_closed_one();
        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.key(Key::Down);
        view.key(Key::Enter);
        view.called(Err(refused(
            code::UNFINISHED_WORK,
            Some(ErrorData::UnfinishedWork {
                changed: vec!["src/a.rs".to_string()],
                commits: 0,
                tip: None,
                locked: None,
            }),
        )));

        let flow = view.key(Key::Char('n'));

        assert_eq!(flow, Flow::Go);
        assert!(view.prompt.is_none());
    }

    #[test]
    fn qa_a_patch_close_confirm_stays_when_the_asks_change() {
        let mut view = patches_with_a_closed_one();
        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.key(Key::Down);
        view.key(Key::Enter);
        view.called(Err(refused(
            code::UNFINISHED_WORK,
            Some(ErrorData::UnfinishedWork {
                changed: vec!["src/a.rs".to_string()],
                commits: 0,
                tip: None,
                locked: None,
            }),
        )));

        view.apply(&event("asks", "asks", serde_json::json!([])));

        assert!(matches!(view.prompt, Some(Prompt::Confirm { .. })));
    }

    #[test]
    fn qa_closing_and_reopening_say_so_or_why_not() {
        let mut view = patches_with_a_closed_one();
        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.key(Key::Enter);
        view.called(Ok(()));
        let closed = view.notice.clone().expect("closed");
        view.key(Key::Char('a'));
        view.key(Key::Down);
        view.key(Key::Char('o'));
        view.called(Ok(()));
        let reopened = view.notice.clone().expect("reopened");
        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.key(Key::Enter);
        view.called(Err(CallError::Rpc(RpcError {
            code: code::INVALID_PARAMS,
            message: "the patch is closed".to_string(),
            data: None,
        })));
        let refused = view.notice.clone().expect("refused");

        assert_eq!((closed.text.as_str(), closed.error), ("closed", false));
        assert_eq!(
            (reopened.text.as_str(), reopened.error),
            ("reopened", false)
        );
        assert_eq!(refused.text, "the patch is closed");
        assert!(refused.error);
    }

    #[test]
    fn qa_x_with_no_patches_opens_no_picker() {
        let mut view = View::new();

        view.key(Key::Char('x'));
        view.key(Key::Char('o'));

        assert!(view.prompt.is_none());
    }

    fn lost_again() -> CallError {
        refused(
            code::UNFINISHED_WORK,
            Some(ErrorData::UnfinishedWork {
                changed: Vec::new(),
                commits: 1,
                tip: None,
                locked: None,
            }),
        )
    }

    #[test]
    fn follow_up_picker_sends_the_workflow_text() {
        let a = ask(1, 1, "next");
        let mut view = detail_of(std::slice::from_ref(&a));

        let read = view.key(Key::Char('f'));
        view.workflows(Ok(vec![source("instruct"), source("ship")]));
        view.key(Key::Down);
        view.key(Key::Enter);
        type_in(&mut view, "go");
        let flow = view.key(Key::Enter);

        assert_eq!(read, Flow::ReadWorkflows(PathBuf::from("/r")));
        let action = AnswerAction::FollowUp {
            workflow: Some(source("ship")),
        };
        let sent = answer(a.id, Some("go"), Some(action));
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    #[test]
    fn pause_and_resume_keys_send_their_calls() {
        let mut view = View::new();
        assert_eq!(view.key(Key::Char('p')), Flow::Go);
        assert_eq!(view.key(Key::Char('u')), Flow::Go);
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running")]),
        ));
        let id = view.patches[0].id;

        let paused = view.key(Key::Char('p'));
        let resumed = view.key(Key::Char('u'));

        assert_eq!(paused, Flow::Call(Method::PatchPause { patch: id }));
        assert_eq!(resumed, Flow::Call(Method::PatchResume { patch: id }));
    }

    #[test]
    fn an_ask_answered_elsewhere_closes_the_prompt() {
        let a = ask(1, 1, "next");
        let mut view = detail_of(std::slice::from_ref(&a));
        view.key(Key::Char('c'));
        type_in(&mut view, "half a note");

        view.apply(&asks_event(&[]));

        assert!(view.prompt.is_none());
        let notice = view.notice.clone().expect("a line");
        assert!(
            notice.text.contains("answered elsewhere"),
            "{}",
            notice.text
        );
    }

    fn choice_detail(kind: &str, choices: &[&str]) -> (View, AskView) {
        let a = crate::fixtures::choice_ask(1, 1, kind, choices);
        (detail_of(std::slice::from_ref(&a)), a)
    }

    fn choice_answer(ask: AskId, choice: Option<&str>, text: Option<&str>) -> AskAnswer {
        AskAnswer {
            choice: choice.map(str::to_string),
            ..answer(ask, text, None)
        }
    }

    #[test]
    fn question_answer_sends_the_choice() {
        let (mut view, a) = choice_detail("question", &["a", "b", "c"]);

        assert_eq!(view.key(Key::Char('2')), Flow::Go);
        let bare = view.key(Key::Enter);

        let (mut view, _) = choice_detail("question", &["a", "b", "c"]);
        view.key(Key::Char('2'));
        type_in(&mut view, "because");
        let noted = view.key(Key::Enter);

        let sent = choice_answer(a.id, Some("b"), None);
        assert_eq!(bare, Flow::Call(Method::AskAnswer(sent)));
        let sent = choice_answer(a.id, Some("b"), Some("because"));
        assert_eq!(noted, Flow::Call(Method::AskAnswer(sent)));
    }

    #[test]
    fn permission_always_goes_at_once_like_allow() {
        let (mut view, a) = choice_detail("permission", &["allow", "always", "deny"]);

        let always = view.key(Key::Char('2'));

        assert_eq!(
            always,
            Flow::Call(Method::AskAnswer(choice_answer(a.id, Some("always"), None)))
        );
        assert!(view.prompt.is_none(), "always takes no note");
    }

    #[test]
    fn permission_answer_sends_allow_or_deny() {
        let (mut view, a) = choice_detail("permission", &["allow", "deny"]);

        let allow = view.key(Key::Char('1'));

        assert_eq!(
            allow,
            Flow::Call(Method::AskAnswer(choice_answer(a.id, Some("allow"), None)))
        );
        assert!(view.prompt.is_none(), "allow takes no note");

        let (mut view, a) = choice_detail("permission", &["allow", "deny"]);
        assert_eq!(view.key(Key::Char('2')), Flow::Go);
        type_in(&mut view, "not on main");
        let deny = view.key(Key::Enter);
        assert_eq!(
            deny,
            Flow::Call(Method::AskAnswer(choice_answer(
                a.id,
                Some("deny"),
                Some("not on main")
            )))
        );

        let (mut view, a) = choice_detail("permission", &["allow", "deny"]);
        view.key(Key::Char('2'));
        let bare = view.key(Key::Enter);
        assert_eq!(
            bare,
            Flow::Call(Method::AskAnswer(choice_answer(a.id, Some("deny"), None)))
        );
    }

    #[test]
    fn question_without_choices_takes_a_note() {
        let (mut view, a) = choice_detail("question", &[]);

        assert_eq!(view.key(Key::Char('n')), Flow::Go);
        type_in(&mut view, "use sqlite");
        let flow = view.key(Key::Enter);

        let sent = choice_answer(a.id, None, Some("use sqlite"));
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));

        let (mut view, _) = choice_detail("question", &[]);
        view.key(Key::Char('n'));
        let empty = view.key(Key::Enter);
        assert_eq!(empty, Flow::Go, "core refuses an empty answer");
        assert!(view.sent.is_none());
    }

    #[test]
    fn a_choice_past_the_ninth_is_listed_not_keyed() {
        let names: Vec<String> = (1..=10).map(|n| format!("c{n}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let (mut view, _) = choice_detail("question", &refs);

        let zero = view.key(Key::Char('0'));

        assert_eq!(zero, Flow::Go);
        assert!(view.prompt.is_none());
        assert_eq!(view.picked_ask().map(|a| a.choices.len()), Some(10));
        for c in '1'..='9' {
            view.key(Key::Char(c));
            let Some(Prompt::Note { answer, .. }) = view.prompt.take() else {
                panic!("{c} opens a note");
            };
            assert_ne!(answer.choice.as_deref(), Some("c10"));
        }
    }

    #[test]
    fn a_digit_with_no_such_choice_does_nothing() {
        let (mut view, _) = choice_detail("question", &["a", "b", "c"]);

        let flow = view.key(Key::Char('5'));

        assert_eq!(flow, Flow::Go);
        assert!(view.prompt.is_none());
        assert!(view.sent.is_none());
        assert!(view.notice.is_some());
    }

    #[test]
    fn a_question_prompt_closes_when_its_ask_goes() {
        let (mut view, _) = choice_detail("question", &["a", "b"]);
        view.key(Key::Char('1'));
        type_in(&mut view, "half a note");

        view.apply(&asks_event(&[]));

        assert!(view.prompt.is_none());
        let notice = view.notice.clone().expect("a line");
        assert!(
            notice.text.contains("answered elsewhere"),
            "{}",
            notice.text
        );
    }

    #[test]
    fn a_closed_question_answer_shows_the_error() {
        let (mut view, a) = choice_detail("question", &["a", "b"]);
        view.key(Key::Char('1'));
        view.key(Key::Enter);

        view.called(Err(refused(
            code::ASK_CLOSED,
            Some(ErrorData::AskClosed { ask: a.id }),
        )));

        let notice = view.notice.clone().expect("an error line");
        assert!(notice.error);
        assert!(notice.text.contains("already answered"), "{}", notice.text);
        assert!(view.asks.is_empty());
    }

    // qa: attacks on the answer prompts.

    fn next_detail(steps: &[&str]) -> (View, AskView) {
        let a = crate::fixtures::next_ask(1, 1, steps);
        (detail_of(std::slice::from_ref(&a)), a)
    }

    #[test]
    fn qa_global_keys_are_text_in_the_note() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('c'));
        type_in(&mut view, "q?jkpuabx");
        view.key(Key::Backspace);
        let flow = view.key(Key::Enter);

        let sent = answer(a.id, Some("q?jkpuab"), Some(AnswerAction::Continue));
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
        assert!(!view.help);
        assert!(!view.show_closed);
    }

    #[test]
    fn qa_ctrl_c_quits_from_every_prompt() {
        let (mut view, _) = next_detail(&["plan"]);
        view.key(Key::Char('c'));
        assert_eq!(view.key(Key::Interrupt), Flow::Quit);
        view.key(Key::Esc);
        view.key(Key::Char('g'));
        assert_eq!(view.key(Key::Interrupt), Flow::Quit);
    }

    #[test]
    fn qa_esc_drops_the_note_and_the_next_answer_starts_clean() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('r'));
        type_in(&mut view, "stale");
        assert_eq!(view.key(Key::Esc), Flow::Go);
        assert!(view.prompt.is_none());
        assert!(view.detail, "Esc leaves the answer, not the detail");

        view.key(Key::Char('c'));
        let flow = view.key(Key::Enter);
        assert_eq!(
            flow,
            Flow::Call(Method::AskAnswer(answer(
                a.id,
                None,
                Some(AnswerAction::Continue)
            )))
        );
    }

    #[test]
    fn qa_a_blank_note_sends_no_text() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('R'));
        type_in(&mut view, "   ");
        let flow = view.key(Key::Enter);
        let sent = answer(a.id, None, Some(AnswerAction::Rerun { from_start: true }));
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    #[test]
    fn qa_go_to_step_picker_clamps_at_both_ends() {
        let (mut view, a) = next_detail(&["plan", "work", "review"]);
        view.key(Key::Char('g'));
        view.key(Key::Char('k'));
        for _ in 0..5 {
            view.key(Key::Char('j'));
        }
        view.key(Key::Enter);
        let flow = view.key(Key::Enter);

        let step = a.steps[2].clone();
        let sent = answer(a.id, None, Some(AnswerAction::GoToStep { step }));
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    #[test]
    fn qa_go_to_step_without_steps_says_so() {
        let (mut view, _) = next_detail(&[]);
        assert_eq!(view.key(Key::Char('g')), Flow::Go);
        assert!(view.prompt.is_none());
        assert!(view.notice.as_ref().is_some_and(|notice| notice.error));
    }

    #[test]
    fn qa_close_dropped_and_kept_sends_that() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('x'));
        view.key(Key::Down);
        view.key(Key::Enter);
        view.key(Key::Enter);
        let flow = view.key(Key::Enter);
        let action = AnswerAction::Close {
            resolution: Resolution::Dropped,
            cleanup: Cleanup::Keep,
        };
        assert_eq!(
            flow,
            Flow::Call(Method::AskAnswer(answer(a.id, None, Some(action))))
        );
    }

    #[test]
    fn qa_review_keys_send_a_review_and_no_action() {
        for (c, review) in [
            ('a', ReviewAnswer::Approve),
            ('C', ReviewAnswer::Changes { fresh: false }),
            ('F', ReviewAnswer::Changes { fresh: true }),
        ] {
            let a = ask(1, 1, "review");
            let mut view = detail_of(std::slice::from_ref(&a));
            view.key(Key::Char(c));
            type_in(&mut view, "ok");
            let flow = view.key(Key::Enter);
            let mut sent = answer(a.id, Some("ok"), None);
            sent.review = Some(review);
            assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)), "key {c}");
            assert!(!view.show_closed, "{c} toggled the closed patches");
        }
    }

    #[test]
    fn qa_a_broken_call_keeps_the_ask_and_says_why() {
        let (mut view, _) = next_detail(&[]);
        view.key(Key::Char('c'));
        view.key(Key::Enter);
        view.called(Err(CallError::Broken("socket closed".to_string())));

        assert_eq!(view.asks.len(), 1, "an unsent answer must not drop the ask");
        let notice = view.notice.clone().expect("a line");
        assert!(notice.error && notice.text.contains("socket closed"));
    }

    #[test]
    fn qa_unfinished_work_without_data_shows_the_message() {
        let (mut view, _) = next_detail(&[]);
        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.key(Key::Down);
        view.key(Key::Enter);
        view.key(Key::Enter);
        view.called(Err(refused(
            code::UNFINISHED_WORK,
            Some(ErrorData::Unknown),
        )));

        assert!(view.prompt.is_none());
        assert!(view.notice.as_ref().is_some_and(|notice| notice.error));
        assert_eq!(view.asks.len(), 1);
    }

    #[test]
    fn qa_confirmed_close_drops_the_ask_and_keeps_the_note() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.key(Key::Down);
        view.key(Key::Enter);
        type_in(&mut view, "bye");
        view.key(Key::Enter);
        view.called(Err(lost_again()));
        let Flow::Call(Method::AskAnswer(sent)) = view.key(Key::Char('y')) else {
            panic!("y sent nothing");
        };
        view.called(Ok(()));

        assert!(sent.confirm);
        assert_eq!(sent.text.as_deref(), Some("bye"));
        assert_eq!(sent.ask, a.id);
        assert!(view.asks.is_empty());
        assert!(!view.notice.as_ref().is_some_and(|notice| notice.error));
    }

    #[test]
    fn qa_the_confirm_box_closes_when_its_ask_goes() {
        let (mut view, _) = next_detail(&[]);
        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.key(Key::Down);
        view.key(Key::Enter);
        view.key(Key::Enter);
        view.called(Err(lost_again()));

        view.apply(&asks_event(&[]));

        assert!(view.prompt.is_none());
        assert!(!view.detail);
        // `y` is the middle column's copy key now; it must not resend the close.
        assert!(!matches!(view.key(Key::Char('y')), Flow::Call(_)));
    }

    #[test]
    fn qa_a_picker_closes_when_its_ask_goes_and_others_stay() {
        let (mut view, _) = next_detail(&["plan"]);
        view.key(Key::Char('g'));
        let other = crate::fixtures::next_ask(2, 1, &[]);

        view.apply(&asks_event(std::slice::from_ref(&other)));

        assert!(view.prompt.is_none());
        assert!(!view.detail, "the detail must not jump to the other ask");
        assert_eq!(view.key(Key::Enter), Flow::Go);
        assert_eq!(view.asks.len(), 1);
    }

    #[test]
    fn qa_a_push_that_keeps_the_ask_keeps_the_note() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('c'));
        type_in(&mut view, "half");
        view.apply(&asks_event(std::slice::from_ref(&a)));
        type_in(&mut view, " done");
        let flow = view.key(Key::Enter);
        let sent = answer(a.id, Some("half done"), Some(AnswerAction::Continue));
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    #[test]
    fn qa_follow_up_with_no_workflows_or_a_read_error_says_so() {
        let (mut view, _) = next_detail(&[]);
        view.key(Key::Char('f'));
        view.workflows(Ok(Vec::new()));
        assert!(view.prompt.is_none());
        assert!(view.notice.as_ref().is_some_and(|notice| notice.error));

        view.key(Key::Char('f'));
        view.workflows(Err("no such dir".to_string()));
        assert!(view.prompt.is_none());
        let notice = view.notice.clone().expect("a line");
        assert!(notice.error && notice.text.contains("no such dir"));
    }

    #[test]
    fn qa_pause_refusal_shows_and_the_next_key_clears_it() {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running")]),
        ));
        view.key(Key::Char('p'));
        view.called(Err(refused(-32000, None)));
        assert!(view.notice.as_ref().is_some_and(|notice| notice.error));

        view.key(Key::Down);
        assert!(view.notice.is_none());
        view.called(Ok(()));
        assert!(
            view.notice.is_none(),
            "a reply with nothing sent is ignored"
        );
    }

    #[test]
    fn qa_pause_keys_do_nothing_in_the_asks_pane() {
        let a = ask(1, 1, "next");
        let mut view = detail_of(std::slice::from_ref(&a));
        view.key(Key::Esc);
        assert_eq!(view.pane, Pane::Asks);
        assert_eq!(view.key(Key::Char('p')), Flow::Go);
        assert_eq!(view.key(Key::Char('u')), Flow::Go);
    }

    #[test]
    fn qa_answer_keys_do_nothing_outside_the_detail() {
        let a = ask(1, 1, "next");
        let mut view = detail_of(std::slice::from_ref(&a));
        view.key(Key::Esc);
        for c in "crRgfx".chars() {
            assert_eq!(view.key(Key::Char(c)), Flow::Go, "key {c}");
            assert!(view.prompt.is_none(), "key {c}");
        }
    }

    // resolve: qa's known gaps and inspect's findings.

    #[test]
    fn follow_up_on_an_unlisted_patch_says_so() {
        let a = ask(1, 9, "next");
        let mut view = detail_of(std::slice::from_ref(&a));

        assert_eq!(view.key(Key::Char('f')), Flow::Go);

        assert!(view.notice.as_ref().is_some_and(|notice| notice.error));
    }

    #[test]
    fn a_stale_push_does_not_bring_an_answered_ask_back() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('c'));
        view.key(Key::Enter);
        view.called(Ok(()));

        view.apply(&asks_event(std::slice::from_ref(&a)));
        assert!(view.asks.is_empty(), "a push sent before the answer");

        view.apply(&asks_event(&[]));
        let again = crate::fixtures::next_ask(2, 1, &[]);
        view.apply(&asks_event(std::slice::from_ref(&again)));
        assert_eq!(view.asks.len(), 1);
    }

    #[test]
    fn backspace_cancels_the_confirm_box() {
        let (mut view, _) = next_detail(&[]);
        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.key(Key::Down);
        view.key(Key::Enter);
        view.key(Key::Enter);
        view.called(Err(lost_again()));

        view.key(Key::Backspace);

        assert!(view.prompt.is_none());
    }

    #[test]
    fn a_paste_lands_in_the_note_on_one_line() {
        let (mut view, a) = next_detail(&[]);
        view.paste("ignored outside a note");
        assert!(view.prompt.is_none());
        view.key(Key::Char('c'));

        view.paste("first line\nsecond line\r\n");
        let flow = view.key(Key::Enter);

        let sent = answer(
            a.id,
            Some("first line second line"),
            Some(AnswerAction::Continue),
        );
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    #[test]
    fn a_paste_with_carriage_returns_keeps_its_lines_apart() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('c'));

        view.paste("\rpasted one\rpasted two\r");
        let flow = view.key(Key::Enter);

        let sent = answer(
            a.id,
            Some("pasted one pasted two"),
            Some(AnswerAction::Continue),
        );
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    // qa round 2: the answered filter and pastes.

    #[test]
    fn qa_a_stale_push_keeps_the_detail_on_the_ask_opened_next() {
        let a = crate::fixtures::next_ask(1, 1, &[]);
        let b = crate::fixtures::next_ask(2, 1, &[]);
        let mut view = detail_of(&[a.clone(), b.clone()]);
        view.key(Key::Char('c'));
        view.key(Key::Enter);
        view.called(Ok(()));
        view.key(Key::Enter);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(b.id));
        view.key(Key::Char('r'));
        type_in(&mut view, "half");

        let effect = view.apply(&asks_event(&[a.clone(), b.clone()]));

        assert_eq!(effect, Effect::Nothing);
        assert_eq!(view.ask_ids(), vec![b.id]);
        assert!(view.detail);
        assert!(matches!(&view.prompt, Some(Prompt::Note { text, .. }) if text == "half"));
    }

    #[test]
    fn qa_an_ask_found_closed_stays_gone_on_a_stale_push() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('c'));
        view.key(Key::Enter);
        view.called(Err(refused(code::ASK_CLOSED, None)));

        view.apply(&asks_event(std::slice::from_ref(&a)));

        assert!(view.asks.is_empty());
    }

    #[test]
    fn qa_a_failed_answer_is_not_filtered_from_the_next_push() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('c'));
        view.key(Key::Enter);
        view.called(Err(CallError::Broken("socket closed".to_string())));

        view.apply(&asks_event(std::slice::from_ref(&a)));

        assert_eq!(view.ask_ids(), vec![a.id]);
    }

    #[test]
    fn qa_a_paste_into_a_picker_or_the_confirm_box_does_nothing() {
        let (mut view, _) = next_detail(&["plan", "work"]);
        view.key(Key::Char('g'));
        view.paste("y\n");
        assert!(matches!(view.prompt, Some(Prompt::Steps { at: 0, .. })));
        view.key(Key::Esc);

        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.key(Key::Down);
        view.key(Key::Enter);
        view.key(Key::Enter);
        view.called(Err(lost_again()));
        view.paste("y");
        assert!(matches!(view.prompt, Some(Prompt::Confirm { .. })));
    }

    #[test]
    fn typing_after_a_pasted_line_starts_a_new_word() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('c'));
        view.paste("line\n");
        type_in(&mut view, "more");
        let flow = view.key(Key::Enter);

        let sent = answer(a.id, Some("line more"), Some(AnswerAction::Continue));
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    #[test]
    fn a_pasted_tab_is_a_space_and_other_control_characters_are_dropped() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('c'));
        view.paste("col\tvalue\u{1b}[31m red\u{7}");
        let flow = view.key(Key::Enter);

        let sent = answer(
            a.id,
            Some("col value[31m red"),
            Some(AnswerAction::Continue),
        );
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    #[test]
    fn qa_typing_after_a_paste_appends_and_backspace_reaches_into_it() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('c'));
        type_in(&mut view, "see: ");
        view.paste("héllo wörld");
        view.key(Key::Backspace);
        type_in(&mut view, "D!");
        let flow = view.key(Key::Enter);

        let sent = answer(
            a.id,
            Some("see: héllo wörlD!"),
            Some(AnswerAction::Continue),
        );
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    // qa round 3: pastes made of newlines and control characters.

    #[test]
    fn qa_a_paste_of_only_newlines_sends_no_note() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('c'));
        view.paste("\r\n\n\t\u{1b}");
        let flow = view.key(Key::Enter);

        let sent = answer(a.id, None, Some(AnswerAction::Continue));
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    #[test]
    fn qa_a_crlf_paragraph_paste_keeps_one_space_between_lines() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('c'));
        type_in(&mut view, "see ");
        view.paste("\r\nfirst\r\n\r\nsecond\r\n");
        type_in(&mut view, "third");
        let flow = view.key(Key::Enter);

        let sent = answer(
            a.id,
            Some("see first second third"),
            Some(AnswerAction::Continue),
        );
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    #[test]
    fn qa_backspace_after_a_pasted_newline_removes_the_space() {
        let (mut view, a) = next_detail(&[]);
        view.key(Key::Char('c'));
        view.paste("line\n");
        view.key(Key::Backspace);
        type_in(&mut view, "s");
        let flow = view.key(Key::Enter);

        let sent = answer(a.id, Some("lines"), Some(AnswerAction::Continue));
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    // qa #271: question and permission answers.

    #[test]
    fn digits_and_n_in_a_choice_note_are_typed() {
        let (mut view, a) = choice_detail("question", &["a", "b", "c"]);
        view.key(Key::Char('1'));
        type_in(&mut view, "2n 9");

        let flow = view.key(Key::Enter);

        let sent = choice_answer(a.id, Some("a"), Some("2n 9"));
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    #[test]
    fn n_on_a_permission_ask_never_sends_without_a_choice() {
        let (mut view, _) = choice_detail("permission", &["allow", "deny"]);

        let flow = view.key(Key::Char('n'));

        assert_eq!(flow, Flow::Go);
        assert!(view.prompt.is_none(), "{:?}", view.prompt);
        assert!(view.detail);
    }

    #[test]
    fn allow_is_sent_at_once_only_on_a_permission_ask() {
        let (mut view, _) = choice_detail("question", &["allow", "deny"]);

        let flow = view.key(Key::Char('1'));

        assert_eq!(flow, Flow::Go);
        assert!(matches!(
            &view.prompt,
            Some(Prompt::Note { answer, .. }) if answer.choice.as_deref() == Some("allow")
        ));
        assert!(view.sent.is_none());
    }

    #[test]
    fn a_closed_permission_allow_shows_the_error() {
        let (mut view, a) = choice_detail("permission", &["allow", "deny"]);
        view.key(Key::Char('1'));

        view.called(Err(refused(
            code::ASK_CLOSED,
            Some(ErrorData::AskClosed { ask: a.id }),
        )));

        let notice = view.notice.clone().expect("an error line");
        assert!(notice.error);
        assert!(notice.text.contains("already answered"), "{}", notice.text);
        assert!(view.asks.is_empty());
    }

    #[test]
    fn esc_on_a_choice_note_sends_nothing_and_keeps_the_detail() {
        let (mut view, _) = choice_detail("question", &["a", "b"]);
        view.key(Key::Char('2'));
        type_in(&mut view, "half");

        let flow = view.key(Key::Esc);

        assert_eq!(flow, Flow::Go);
        assert!(view.prompt.is_none());
        assert!(view.sent.is_none());
        assert!(view.detail);
    }

    #[test]
    fn a_blank_note_alone_sends_nothing_and_keeps_the_prompt() {
        let (mut view, _) = choice_detail("question", &[]);
        view.key(Key::Char('n'));
        type_in(&mut view, "   ");

        let flow = view.key(Key::Enter);

        assert_eq!(flow, Flow::Go);
        assert!(view.sent.is_none());
        assert!(matches!(&view.prompt, Some(Prompt::Note { .. })));
        type_in(&mut view, "ok");
        let flow = view.key(Key::Enter);
        assert!(matches!(
            flow,
            Flow::Call(Method::AskAnswer(AskAnswer { text: Some(ref t), .. })) if t == "ok"
        ));
    }

    #[test]
    fn help_and_quit_still_work_in_a_question_detail() {
        let (mut view, _) = choice_detail("question", &["a"]);

        view.key(Key::Char('?'));

        assert!(view.help);
        assert!(view.prompt.is_none());
        view.key(Key::Char('x'));
        assert_eq!(view.key(Key::Char('q')), Flow::Quit);
    }

    #[test]
    fn a_digit_on_a_question_ask_with_no_choices_sends_nothing() {
        let (mut view, _) = choice_detail("question", &[]);

        let flow = view.key(Key::Char('1'));

        assert_eq!(flow, Flow::Go);
        assert!(view.prompt.is_none());
        assert!(view.sent.is_none());
    }

    /// A view of one patch, picked, with its page open and its first view heard.
    fn page_of(asks: &[AskView]) -> (View, PatchId) {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running")]),
        ));
        view.apply(&asks_event(asks));
        let id = view.picked_patch().expect("a patch is picked");
        view.key(Key::Enter);
        view.apply(&patch_event(1, patch_view(1, "alpha", "running", asks)));
        on_the_first_row(&mut view);
        (view, id)
    }

    #[test]
    fn enter_opens_the_patch_and_esc_returns() {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running")]),
        ));
        let id = view.picked_patch().expect("a patch is picked");
        assert_eq!(view.wants(), vec![Flow::Subscribe(vec![Topic::Patch(id)])]);

        assert_eq!(view.key(Key::Enter), Flow::Go);
        assert_eq!(view.pane, Pane::Main);
        assert_eq!(view.page.as_ref().map(|page| page.patch), Some(id));

        view.key(Key::Esc);

        assert_eq!(view.pane, Pane::Patches);
        assert_eq!(view.picked_patch(), Some(id));
        assert!(view.page.is_some(), "the middle keeps the patch");
        view.key(Key::Enter);
        assert!(
            view.wants().is_empty(),
            "the same page needs no new subscribe"
        );
    }

    #[test]
    fn a_closed_patch_keeps_its_page() {
        let (mut view, _) = page_of(&[]);

        view.apply(&patch_event(1, patch_view(1, "alpha", "closed", &[])));
        let closed = |view: &View| {
            let page = view.page.as_ref().expect("the page stays");
            let seen = page.view.as_ref().expect("the last view stays");
            seen.summary.status == PatchStatus::Closed && seen.steps.len() == 3
        };
        assert!(closed(&view), "a patch snapshot");

        let (mut view, _) = page_of(&[]);
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "closed")]),
        ));
        assert!(closed(&view), "a patches snapshot");

        let (mut view, _) = page_of(&[]);
        view.apply(&event("patches", "patches", serde_json::json!([])));
        assert!(closed(&view), "the patch gone from patches");
    }

    #[test]
    fn y_copies_the_workdir_path() {
        let (mut view, _) = page_of(&[]);

        let flow = view.key(Key::Char('y'));

        assert_eq!(flow, Flow::Copy("/w".to_string()));
        let notice = view.notice.clone().expect("a notice says it was copied");
        assert!(!notice.error);
        assert!(notice.text.contains("copied"), "{}", notice.text);
    }

    #[test]
    fn an_inline_ask_opens_its_detail() {
        let mut inline = next_ask(1, 1, &["fix"]);
        inline.run = Some(from(serde_json::json!("p1/build#2")));
        let (mut view, _) = page_of(std::slice::from_ref(&inline));

        // Rows: plan#1, build#1, build#2, then the ask under build#2.
        for _ in 0..3 {
            view.key(Key::Char('j'));
        }
        view.key(Key::Enter);

        assert!(view.detail);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(inline.id));
        view.key(Key::Char('c'));
        let answered = view.key(Key::Enter);
        assert!(
            matches!(answered, Flow::Call(Method::AskAnswer(_))),
            "{answered:?}"
        );

        let (mut view, _) = page_of(std::slice::from_ref(&inline));
        for _ in 0..3 {
            view.key(Key::Char('j'));
        }
        view.key(Key::Enter);
        view.key(Key::Esc);

        assert!(!view.detail);
        assert!(
            view.page.is_some(),
            "Esc goes back to the page, not the queue"
        );
    }

    #[test]
    fn patch_keys_act_on_the_open_patch() {
        let (mut view, id) = page_of(&[]);

        assert_eq!(
            view.key(Key::Char('p')),
            Flow::Call(Method::PatchPause { patch: id })
        );
        assert_eq!(
            view.key(Key::Char('u')),
            Flow::Call(Method::PatchResume { patch: id })
        );
        assert_eq!(
            view.key(Key::Char('o')),
            Flow::Call(Method::PatchReopen { patch: id })
        );
        view.key(Key::Char('x'));
        assert!(matches!(
            view.prompt,
            Some(Prompt::Resolution { target: Target::Patch(patch), .. }) if patch == id
        ));

        let mut inline = next_ask(1, 1, &["fix"]);
        inline.run = Some(from(serde_json::json!("p1/build#2")));
        let (mut view, _) = page_of(std::slice::from_ref(&inline));
        for _ in 0..3 {
            view.key(Key::Char('j'));
        }
        view.key(Key::Enter);
        view.key(Key::Char('x'));
        assert!(
            matches!(
                view.prompt,
                Some(Prompt::Resolution {
                    target: Target::Ask(_),
                    ..
                })
            ),
            "the open ask's own key wins"
        );
    }

    // qa: a reopened page and other patches' pages.

    #[test]
    fn reopening_a_page_shows_its_last_view() {
        let (mut view, id) = page_of(&[]);
        view.key(Key::Esc);

        let flow = view.key(Key::Enter);

        let page = view.page.as_ref().expect("the page opens again");
        assert_eq!(page.patch, id);
        // Either the page keeps the view it heard, or it asks the daemon for
        // a fresh snapshot (subscribing again sends one); not a page that
        // waits for a change that may never come.
        assert!(
            page.view.is_some() || flow == Flow::Subscribe(vec![Topic::Patch(id)]),
            "{flow:?}"
        );
    }

    #[test]
    fn going_back_to_an_earlier_page_shows_its_newest_view() {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running"), patch(2, "beta", "running")]),
        ));
        view.wants();
        view.apply(&patch_event(1, patch_view(1, "alpha", "running", &[])));
        view.key(Key::Char('j'));
        let beta = view.picked_patch().expect("beta");
        assert_eq!(
            view.wants(),
            vec![Flow::Subscribe(vec![Topic::Patch(beta)])]
        );
        // alpha changes while beta is in the middle.
        view.apply(&patch_event(1, patch_view(1, "alpha", "paused", &[])));
        view.key(Key::Char('k'));
        let alpha = view.picked_patch().expect("alpha");

        // A fresh snapshot (subscribing again sends one); not a page that
        // waits for a change that may never come.
        assert_eq!(
            view.wants(),
            vec![Flow::Subscribe(vec![Topic::Patch(alpha)])]
        );
        assert!(view.page.as_ref().is_some_and(|page| page.view.is_none()));
    }

    #[test]
    fn another_patchs_snapshot_leaves_the_page_alone() {
        let (mut view, _) = page_of(&[]);

        view.apply(&patch_event(2, patch_view(2, "beta", "closed", &[])));

        let page = view.page.as_ref().expect("the page");
        let seen = page.view.as_ref().expect("its view");
        assert_eq!(seen.summary.name, "alpha");
        assert_eq!(seen.summary.status, PatchStatus::Running);
    }

    #[test]
    fn a_page_heard_before_its_snapshot_copies_the_lists_path() {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running")]),
        ));
        view.key(Key::Enter);

        assert_eq!(view.key(Key::Char('y')), Flow::Copy("/w".to_string()));
        assert_eq!(view.key(Key::Char('j')), Flow::Go, "no rows, no panic");
        assert_eq!(view.key(Key::Enter), Flow::Go);
    }

    #[test]
    fn a_closed_patch_reopened_updates_its_page() {
        let (mut view, _) = page_of(&[]);
        view.apply(&event("patches", "patches", serde_json::json!([])));
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running")]),
        ));

        let page = view.page.as_ref().expect("the page");
        let seen = page.view.as_ref().expect("its view");
        assert_eq!(seen.summary.status, PatchStatus::Running);
    }

    #[test]
    fn the_pick_stays_on_its_run_when_a_row_comes_above_it() {
        let (mut view, _) = page_of(&[]);
        // Pick the live run p1/build#2.
        view.key(Key::Char('j'));
        view.key(Key::Char('j'));
        let key_of = |view: &View| match view.page.as_ref().and_then(PatchPage::picked) {
            Some(Row::Run(run)) => Some(run.key.to_string()),
            _ => None,
        };
        assert_eq!(key_of(&view).as_deref(), Some("p1/build#2"));

        // The patch raises an ask that no run raised: it lists above the steps.
        let ask = next_ask(1, 1, &["fix"]);
        view.apply(&asks_event(std::slice::from_ref(&ask)));
        view.apply(&patch_event(1, patch_view(1, "alpha", "running", &[ask])));

        assert_eq!(key_of(&view).as_deref(), Some("p1/build#2"));
    }

    #[test]
    fn the_pick_clamps_when_rows_shrink() {
        let mut inline = next_ask(1, 1, &["fix"]);
        inline.run = Some(from(serde_json::json!("p1/build#2")));
        let (mut view, _) = page_of(std::slice::from_ref(&inline));
        for _ in 0..10 {
            view.key(Key::Char('j'));
        }
        assert!(matches!(
            view.page.as_ref().and_then(PatchPage::picked),
            Some(Row::Ask(_))
        ));

        view.apply(&asks_event(&[]));
        view.apply(&patch_event(1, patch_view(1, "alpha", "running", &[])));

        assert!(matches!(
            view.page.as_ref().and_then(PatchPage::picked),
            Some(Row::Run(run)) if run.key.to_string() == "p1/build#2"
        ));
    }

    #[test]
    fn an_ask_answered_from_the_page_leaves_it_at_once() {
        let mut inline = next_ask(1, 1, &["fix"]);
        inline.run = Some(from(serde_json::json!("p1/build#2")));
        let (mut view, _) = page_of(std::slice::from_ref(&inline));
        for _ in 0..10 {
            view.key(Key::Char('j'));
        }
        view.key(Key::Enter);
        view.key(Key::Char('c'));
        assert!(
            matches!(view.key(Key::Enter), Flow::Call(_)),
            "continue sent"
        );

        view.called(Ok(()));
        let has_ask = |view: &View| {
            view.page
                .as_ref()
                .is_some_and(|page| page.rows().iter().any(|row| matches!(row, Row::Ask(_))))
        };
        assert!(!has_ask(&view), "gone before the next snapshot");

        // A snapshot from before the answer still lists it.
        view.apply(&patch_event(
            1,
            patch_view(1, "alpha", "running", std::slice::from_ref(&inline)),
        ));
        assert!(!has_ask(&view), "an older snapshot doesn't bring it back");
    }

    #[test]
    fn enter_on_an_ask_the_queue_has_not_heard_opens_it() {
        let mut inline = next_ask(1, 1, &["fix"]);
        inline.run = Some(from(serde_json::json!("p1/build#2")));
        let (mut view, _) = page_of(&[]);
        // The patch's snapshot lists the ask before the `asks` push does.
        view.apply(&patch_event(
            1,
            patch_view(1, "alpha", "running", std::slice::from_ref(&inline)),
        ));
        for _ in 0..10 {
            view.key(Key::Char('j'));
        }

        view.key(Key::Enter);

        assert!(view.detail);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(inline.id));
    }

    #[test]
    fn an_answered_ask_closes_its_detail_back_to_the_page() {
        let mut inline = next_ask(1, 1, &["fix"]);
        inline.run = Some(from(serde_json::json!("p1/build#2")));
        let (mut view, id) = page_of(std::slice::from_ref(&inline));
        for _ in 0..3 {
            view.key(Key::Char('j'));
        }
        view.key(Key::Enter);
        assert!(view.detail);

        view.apply(&asks_event(&[]));

        assert!(!view.detail);
        assert_eq!(view.page.as_ref().map(|page| page.patch), Some(id));
        assert_eq!(
            view.key(Key::Char('p')),
            Flow::Call(Method::PatchPause { patch: id }),
            "patch keys act on the page again"
        );
    }

    #[test]
    fn the_page_keys_ignore_the_asks_pane() {
        let ask = next_ask(1, 2, &["fix"]);
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running")]),
        ));
        view.apply(&asks_event(std::slice::from_ref(&ask)));
        let id = view.picked_patch().expect("alpha");
        view.key(Key::Enter);
        assert_eq!(
            view.key(Key::Char('o')),
            Flow::Call(Method::PatchReopen { patch: id }),
            "the middle's patch keys act"
        );
        view.called(Ok(()));

        view.key(Key::Tab);
        assert_eq!(view.pane, Pane::Asks);
        for c in "puoxy".chars() {
            assert_eq!(view.key(Key::Char(c)), Flow::Go, "key {c}");
            assert!(view.prompt.is_none(), "key {c}");
        }
    }

    #[test]
    fn a_picked_ask_stays_picked_when_a_run_comes_above_it() {
        let mut inline = next_ask(1, 1, &["fix"]);
        inline.run = Some(from(serde_json::json!("p1/build#2")));
        let (mut view, _) = page_of(std::slice::from_ref(&inline));
        for _ in 0..10 {
            view.key(Key::Char('j'));
        }
        let picked_ask = |view: &View| match view.page.as_ref().and_then(PatchPage::picked) {
            Some(Row::Ask(ask)) => Some(ask.id),
            _ => None,
        };
        assert_eq!(picked_ask(&view), Some(inline.id));

        // The plan step reruns: a run lists above the picked ask.
        let mut seen = patch_view(1, "alpha", "running", std::slice::from_ref(&inline));
        seen["steps"][0] = crate::fixtures::step(
            "plan",
            "route",
            &[
                crate::fixtures::run("p1/plan#1", "done", Some("small"), 1),
                crate::fixtures::run("p1/plan#2", "live", None, 2),
            ],
        );
        view.apply(&patch_event(1, seen));

        assert_eq!(picked_ask(&view), Some(inline.id));
    }

    #[test]
    fn a_page_only_ask_stays_open_when_the_queue_hears_it() {
        let mut inline = next_ask(1, 1, &["fix"]);
        inline.run = Some(from(serde_json::json!("p1/build#2")));
        let other = next_ask(2, 2, &["fix"]);
        let (mut view, _) = page_of(std::slice::from_ref(&other));
        view.apply(&patch_event(
            1,
            patch_view(1, "alpha", "running", std::slice::from_ref(&inline)),
        ));
        for _ in 0..10 {
            view.key(Key::Char('j'));
        }
        view.key(Key::Enter);
        assert!(view.detail);

        // The `asks` push confirms it, listing it before the other ask.
        view.apply(&asks_event(&[inline.clone(), other]));

        assert!(view.detail, "the detail stays open");
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(inline.id));
    }

    #[test]
    fn a_reopened_page_takes_the_fresh_snapshot() {
        let (mut view, _) = page_of(&[]);
        view.key(Key::Esc);
        view.key(Key::Enter);

        view.apply(&patch_event(1, patch_view(1, "alpha", "paused", &[])));

        let page = view.page.as_ref().expect("the page");
        let seen = page.view.as_ref().expect("its view");
        assert_eq!(seen.summary.status, PatchStatus::Paused);
    }

    // qa #271 recheck.

    #[test]
    fn allow_goes_at_once_wherever_it_is_listed() {
        let (mut view, a) = choice_detail("permission", &["deny", "allow"]);

        let flow = view.key(Key::Char('2'));

        let sent = choice_answer(a.id, Some("allow"), None);
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
        assert!(view.prompt.is_none());
    }

    #[test]
    fn n_on_a_question_still_takes_a_note_alone() {
        let (mut view, a) = choice_detail("question", &["a", "b"]);
        view.key(Key::Char('n'));
        type_in(&mut view, "neither");

        let flow = view.key(Key::Enter);

        let sent = choice_answer(a.id, None, Some("neither"));
        assert_eq!(flow, Flow::Call(Method::AskAnswer(sent)));
    }

    // #285: the output pane.

    fn hears(view: &mut View, terminal: u32, seq: u64, text: &str) {
        view.apply(&frame_event(terminal, &frame(seq, text)));
    }

    fn lines_ending(view: &View, terminal: u32, from_end: usize, height: usize) -> Vec<String> {
        let output = view.outputs.get(terminal_id(terminal)).expect("heard");
        output
            .window(from_end, height)
            .iter()
            .map(|line| line.text.clone())
            .collect()
    }

    #[test]
    fn output_pane_follows_until_scrolled_back() {
        let mut view = output_page();
        view.key(Key::Down);
        view.wants();
        hears(&mut view, 2, 1, "a\nb\nc\n");
        view.key(Key::Char(']'));
        let page = view.page.as_ref().expect("the page");
        assert!(page.tab == Tab::Output && page.following);

        view.key(Key::Char('k'));
        hears(&mut view, 2, 2, "d\ne\nf\n");

        let page = view.page.as_ref().expect("the page");
        assert!(!page.following);
        assert_eq!(lines_ending(&view, 2, page.offset, 1), ["b"], "stays put");

        view.key(Key::Char('G'));

        let page = view.page.as_ref().expect("the page");
        assert!(page.following && page.offset == 0);
        hears(&mut view, 2, 3, "g\n");
        assert_eq!(lines_ending(&view, 2, 0, 1), ["g"]);
    }

    #[test]
    fn scrolling_to_the_end_follows_again() {
        let mut view = output_page();
        view.key(Key::Down);
        view.wants();
        hears(&mut view, 2, 1, "a\nb\nc\n");
        view.key(Key::Tab);
        view.key(Key::Char('k'));

        view.key(Key::Char('j'));

        let page = view.page.as_ref().expect("the page");
        assert!(page.following && page.offset == 0);
    }

    #[test]
    fn earlier_run_shows_its_recording_cost_and_handoff() {
        let mut view = output_page();
        let patch_id = view.page.as_ref().expect("the page").patch;

        let wants = view.wants();

        let topic = Topic::Terminal(terminal_id(1));
        let run: pb_proto::RunKey = from(serde_json::json!("p1/build#1"));
        assert_eq!(
            wants,
            [
                Flow::Subscribe(vec![topic]),
                Flow::Handoff {
                    patch: patch_id,
                    run: run.clone()
                }
            ]
        );
        hears(&mut view, 1, 1, "built it\n");
        view.apply(&frame_event(
            1,
            &done_frame(
                2,
                serde_json::json!({"duration_ms": 252000, "cost_usd": 0.83, "turns": 31}),
            ),
        ));
        view.handoff(
            patch_id,
            run.clone(),
            Ok(pb_proto::Handoff {
                text: "all green".to_string(),
            }),
        );
        let output = view.outputs.get(terminal_id(1)).expect("heard");
        assert_eq!(lines_ending(&view, 1, 0, 9), ["built it"]);
        assert!(output.done.is_some());
        assert_eq!(
            view.handoffs.get(&(patch_id, run)),
            Some(&HandoffText::Fetched("all green".to_string()))
        );
        assert_eq!(
            view.output_tail(),
            ["done · 4m12s · $0.83 · 31 turns", "handoff:", "all green"]
        );
    }

    #[test]
    fn moving_between_runs_subscribes_each_terminal_once() {
        let mut view = output_page();
        assert_eq!(view.wants().len(), 2);

        view.key(Key::Down);
        let second = view.wants();
        view.key(Key::Up);
        view.key(Key::Down);
        let again = view.wants();

        assert_eq!(
            second,
            [Flow::Subscribe(vec![Topic::Terminal(terminal_id(2))])]
        );
        assert!(again.is_empty());
    }

    #[test]
    fn a_picked_ask_shows_its_runs_output() {
        let mut ask = ask(1, 1, "question");
        ask.run = Some(from(serde_json::json!("p1/build#2")));
        let mut view = output_page_with(
            &[run_with_terminal("p1/build#2", "live", None, 2, false)],
            &[ask],
        );
        view.key(Key::Down);

        let wants = view.wants();

        assert_eq!(
            wants,
            [Flow::Subscribe(vec![Topic::Terminal(terminal_id(2))])]
        );
        assert_eq!(view.picked_terminal(), Some(terminal_id(2)));
    }

    #[test]
    fn an_ask_with_no_run_has_no_output() {
        let mut view = output_page_with(
            &[run_with_terminal("p1/build#2", "live", None, 2, false)],
            &[ask(1, 1, "question")],
        );

        assert_eq!(view.picked_terminal(), None);
        assert!(view.wants().is_empty());
    }

    #[test]
    fn a_pending_run_subscribes_when_its_terminal_starts() {
        let mut view = output_page_with(&[run("p1/build#1", "pending", None, 1)], &[]);
        assert!(view.wants().is_empty());

        let mut seen = patch_view(1, "alpha", "running", &[]);
        seen["steps"] = serde_json::json!([step(
            "build",
            "agent",
            &[run_with_terminal("p1/build#1", "live", None, 1, false)]
        )]);
        view.apply(&patch_event(1, seen));

        assert_eq!(
            view.wants(),
            [Flow::Subscribe(vec![Topic::Terminal(terminal_id(1))])]
        );
        assert!(view.wants().is_empty());
    }

    #[test]
    fn a_refused_handoff_shows_inline() {
        let mut view = output_page();
        view.wants();
        let patch_id = view.page.as_ref().expect("the page").patch;
        let run: pb_proto::RunKey = from(serde_json::json!("p1/build#1"));

        view.handoff(patch_id, run.clone(), Err(refused(-32602, None)));
        view.key(Key::Down);
        view.key(Key::Up);

        assert!(matches!(
            view.handoffs.get(&(patch_id, run)),
            Some(HandoffText::Refused(_))
        ));
        assert!(view.wants().is_empty(), "not retried");
    }

    #[test]
    fn brackets_switch_to_the_output_and_back() {
        let mut view = output_page();
        let tab = |view: &View| view.page.as_ref().expect("the page").tab;
        view.key(Key::Char(']'));
        assert_eq!(tab(&view), Tab::Output);

        view.key(Key::Char('j'));
        let picked = view.picked_terminal();
        view.key(Key::Char('['));
        view.key(Key::Down);
        view.key(Key::Char(']'));
        view.key(Key::Esc);

        assert_eq!(view.pane, Pane::Patches, "Esc leaves the middle");
        assert_eq!(tab(&view), Tab::Output, "and keeps its tab");
        assert_eq!(picked, Some(terminal_id(1)), "j scrolled, did not pick");
        assert_eq!(view.picked_terminal(), Some(terminal_id(2)), "Down picked");
    }

    #[test]
    fn a_handoff_lost_to_a_broken_connection_is_asked_again() {
        let mut view = output_page();
        view.wants();
        let patch_id = view.page.as_ref().expect("the page").patch;
        let run: pb_proto::RunKey = from(serde_json::json!("p1/build#1"));

        view.handoff(
            patch_id,
            run.clone(),
            Err(CallError::Broken("connection reset".to_string())),
        );

        assert_eq!(view.handoffs.get(&(patch_id, run.clone())), None);
        assert_eq!(
            view.wants(),
            [Flow::Handoff {
                patch: patch_id,
                run
            }]
        );
    }

    #[test]
    fn a_failed_terminal_subscribe_is_asked_again() {
        let mut view = output_page();
        let wants = view.wants();
        let topic = Topic::Terminal(terminal_id(1));
        assert!(wants.contains(&Flow::Subscribe(vec![topic.clone()])));

        view.subscribe_failed(
            std::slice::from_ref(&topic),
            &CallError::Broken("connection reset".to_string()),
        );

        assert_eq!(view.wants(), [Flow::Subscribe(vec![topic])]);
    }

    #[test]
    fn a_terminal_subscribe_lost_to_a_broken_connection_leaves_no_error_line() {
        let mut view = output_page();
        view.wants();

        view.subscribe_failed(
            &[Topic::Terminal(terminal_id(1))],
            &CallError::Broken("connection reset".to_string()),
        );

        assert!(view.notice.is_none(), "{:?}", view.notice);
    }

    #[test]
    fn a_patch_subscribe_lost_to_a_broken_connection_is_asked_again() {
        let mut view = output_page();
        view.wants();
        let patch = view.page.as_ref().expect("the page").patch;

        view.subscribe_failed(
            &[Topic::Patch(patch)],
            &CallError::Broken("connection reset".to_string()),
        );

        // The page would otherwise wait for its snapshot forever; the header
        // says reconnecting meanwhile.
        assert_eq!(
            view.wants(),
            vec![Flow::Subscribe(vec![Topic::Patch(patch)])]
        );
    }

    #[test]
    fn a_refused_terminal_subscribe_is_not_asked_again() {
        let mut view = output_page();
        view.wants();

        view.subscribe_failed(&[Topic::Terminal(terminal_id(1))], &refused(-32602, None));

        assert!(view.wants().is_empty());
        assert!(view.notice.as_ref().is_some_and(|notice| notice.error));
    }

    // #252: one key table for the footer and the help; reconnecting.

    fn drawn(view: &View) -> String {
        let mut terminal = match ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24))
        {
            Ok(terminal) => terminal,
            Err(error) => panic!("terminal: {error}"),
        };
        if let Err(error) = terminal.draw(|frame| crate::render::render(view, frame)) {
            panic!("draw: {error}");
        }
        terminal.backend().to_string()
    }

    /// Whether a table row's `keys` text names `key`.
    fn covers(row_keys: &str, key: Key) -> bool {
        row_keys.split([' ', '/']).any(|token| match (token, key) {
            ("any", _) => true,
            ("Enter", Key::Enter) | ("Tab", Key::Tab) | ("Esc", Key::Esc) => true,
            ("Ctrl+K", Key::Palette) => true,
            ("↑↓", Key::Up | Key::Down) => true,
            ("1-9", Key::Char('1'..='9')) => true,
            (token, Key::Char(c)) => token.chars().count() <= 2 && token.contains(c),
            _ => false,
        })
    }

    fn two_patches_and_asks() -> View {
        let mut view = View::new();
        view.found("1.0.0", "1.0.0");
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running"), patch(2, "beta", "running")]),
        ));
        view.apply(&asks_event(&[
            next_ask(1, 1, &["plan", "build"]),
            next_ask(2, 2, &["plan"]),
        ]));
        view
    }

    fn in_asks_pane() -> View {
        let mut view = two_patches_and_asks();
        view.key(Key::Tab);
        view.key(Key::Tab);
        view
    }

    fn detail_with(ask: AskView) -> View {
        let mut view = detail_of(&[ask]);
        view.found("1.0.0", "1.0.0");
        view
    }

    fn after(mut view: View, keys: &[Key]) -> View {
        for key in keys {
            view.key(*key);
        }
        view
    }

    fn all_keys() -> Vec<Key> {
        let mut keys = vec![
            Key::Up,
            Key::Down,
            Key::Tab,
            Key::Enter,
            Key::Esc,
            Key::Palette,
        ];
        keys.extend(('a'..='z').chain('A'..='Z').chain('0'..='9').map(Key::Char));
        keys.extend([Key::Char('?'), Key::Char('['), Key::Char(']')]);
        keys
    }

    #[test]
    fn every_handled_key_is_in_the_footer_or_help() {
        let confirm = || {
            let mut view = two_patches_and_asks();
            view.prompt = Some(Prompt::Confirm {
                resend: Method::PatchResume {
                    patch: view.picked_patch().expect("a patch"),
                },
                lost: "x".to_string(),
            });
            view
        };
        type State = (&'static str, Box<dyn Fn() -> View>, Vec<Key>);
        let states: Vec<State> = vec![
            ("patches", Box::new(two_patches_and_asks), all_keys()),
            ("asks", Box::new(in_asks_pane), all_keys()),
            (
                "next",
                Box::new(|| detail_with(next_ask(1, 1, &["plan", "build"]))),
                all_keys(),
            ),
            (
                "review",
                Box::new(|| detail_with(ask(1, 1, "review"))),
                all_keys(),
            ),
            (
                "question",
                Box::new(|| detail_with(choice_ask(1, 1, "question", &["x", "y"]))),
                all_keys(),
            ),
            (
                "question without choices",
                Box::new(|| detail_with(choice_ask(1, 1, "question", &[]))),
                all_keys(),
            ),
            (
                "permission",
                Box::new(|| detail_with(choice_ask(1, 1, "permission", &["allow", "deny"]))),
                all_keys(),
            ),
            (
                "pick",
                Box::new(|| detail_with(ask(1, 1, "pick"))),
                all_keys(),
            ),
            ("page", Box::new(output_page), all_keys()),
            (
                "output",
                Box::new(|| after(output_page(), &[Key::Tab])),
                all_keys(),
            ),
            (
                "resolution picker",
                Box::new(|| after(two_patches_and_asks(), &[Key::Char('x')])),
                all_keys(),
            ),
            (
                "steps picker",
                Box::new(|| {
                    after(
                        detail_with(next_ask(1, 1, &["plan", "build"])),
                        &[Key::Char('g')],
                    )
                }),
                all_keys(),
            ),
            (
                "note",
                Box::new(|| after(detail_with(next_ask(1, 1, &[])), &[Key::Char('c')])),
                vec![Key::Enter, Key::Esc],
            ),
            ("confirm", Box::new(confirm), vec![Key::Char('y'), Key::Esc]),
        ];

        for (name, build, candidates) in states {
            let table = crate::keys::keys(&build());
            for key in candidates {
                let mut view = build();
                let before = drawn(&view);

                let flow = view.key(key);

                let acted = flow != Flow::Go || drawn(&view) != before;
                assert!(
                    !acted || table.iter().any(|row| covers(row.keys, key)),
                    "{name}: {key:?} acts but no row of its key table names it"
                );
            }
        }
    }

    #[test]
    fn every_key_a_screen_offers_acts() {
        let empty = || {
            let mut view = View::new();
            view.found("1.0.0", "1.0.0");
            view.apply(&event("patches", "patches", serde_json::json!([])));
            view.apply(&asks_event(&[]));
            view
        };
        let detail_from_page = || {
            let mut inline = next_ask(1, 1, &["fix"]);
            inline.run = Some(from(serde_json::json!("p1/build#2")));
            let (view, _) = page_of(std::slice::from_ref(&inline));
            let mut keys = vec![Key::Char('j'); 10];
            keys.push(Key::Enter);
            after(view, &keys)
        };
        let long_output = || {
            let mut view = after(output_page(), &[Key::Down]);
            view.wants();
            let text: String = (0..60).map(|n| format!("line {n}\n")).collect();
            hears(&mut view, 2, 1, &text);
            // Scrolled back one line, so `G` has somewhere to go.
            after(view, &[Key::Tab, Key::Up])
        };
        type State = (&'static str, Box<dyn Fn() -> View>);
        let states: Vec<State> = vec![
            ("patches", Box::new(two_patches_and_asks)),
            ("asks", Box::new(in_asks_pane)),
            ("no patches", Box::new(empty)),
            (
                "no asks",
                Box::new(move || after(empty(), &[Key::Tab, Key::Tab])),
            ),
            (
                "middle",
                Box::new(|| after(two_patches_and_asks(), &[Key::Tab])),
            ),
            (
                "next",
                Box::new(|| detail_with(next_ask(1, 1, &["plan", "build"]))),
            ),
            ("review", Box::new(|| detail_with(ask(1, 1, "review")))),
            ("page", Box::new(output_page)),
            ("output scrolled back", Box::new(long_output)),
            ("detail from a page", Box::new(detail_from_page)),
        ];

        for (name, build) in states {
            for row in crate::keys::keys(&build()) {
                let acts = all_keys().into_iter().any(|key| {
                    if !covers(row.keys, key) {
                        return false;
                    }
                    let mut view = build();
                    let before = (drawn(&view), view.bell_on);
                    let flow = view.key(key);
                    flow != Flow::Go
                        || view.notice.is_some()
                        || (drawn(&view), view.bell_on) != before
                });
                assert!(
                    acts,
                    "{name}: `{} {}` is offered but does nothing",
                    row.keys, row.does
                );
            }
        }
    }

    #[test]
    fn a_call_while_reconnecting_keeps_the_prompt_and_its_note() {
        let mut view = detail_with(next_ask(1, 1, &["plan"]));
        view.key(Key::Char('c'));
        type_in(&mut view, "keep going");
        view.lost();

        let flow = view.key(Key::Enter);

        assert_eq!(flow, Flow::Go);
        match &view.prompt {
            Some(Prompt::Note { text, .. }) => assert_eq!(text, "keep going"),
            other => panic!("the note stays: {other:?}"),
        }
        let notice = view.notice.as_ref().expect("a line says why");
        assert!(
            notice.error && notice.text.contains("not connected"),
            "{}",
            notice.text
        );
    }

    #[test]
    fn once_reconnected_enter_sends_the_kept_note() {
        let mut view = detail_with(next_ask(1, 1, &["plan"]));
        view.key(Key::Char('c'));
        type_in(&mut view, "keep going");
        view.lost();
        view.key(Key::Enter);
        view.found("1.0.0", "1.0.0");

        let flow = view.key(Key::Enter);

        assert!(matches!(flow, Flow::Call(Method::AskAnswer(_))), "{flow:?}");
    }

    #[test]
    fn pausing_while_reconnecting_sends_nothing_and_says_so() {
        let mut view = two_patches_and_asks();
        view.lost();

        let flow = view.key(Key::Char('p'));

        assert_eq!(flow, Flow::Go);
        let notice = view.notice.as_ref().expect("a line says why");
        assert!(notice.text.contains("not connected"), "{}", notice.text);
    }

    #[test]
    fn an_unknown_terminal_is_marked_gone_not_shown_raw() {
        let mut view = output_page();
        view.wants();
        let error = CallError::Rpc(RpcError {
            code: code::INVALID_PARAMS,
            message: format!(
                "unknown terminal {}",
                "00000000-0000-0000-0000-000000000201"
            ),
            data: None,
        });

        view.subscribe_failed(&[Topic::Terminal(terminal_id(1))], &error);

        assert!(view.notice.is_none(), "{:?}", view.notice);
        assert!(view.wants().is_empty());
    }

    #[test]
    fn qa_opening_a_patch_while_reconnecting_sends_nothing_and_says_so() {
        let mut view = two_patches_and_asks();
        view.wants();
        view.lost();

        view.key(Key::Down);

        // A subscribe now fails with a socket error, and pb-client keeps
        // only topics it took, so it waits for the reconnect.
        assert!(view.wants().is_empty());
        view.found("1.0.0", "1.0.0");
        let patch = view.picked_patch().expect("beta");
        assert_eq!(
            view.wants(),
            vec![Flow::Subscribe(vec![Topic::Patch(patch)])]
        );
    }

    #[test]
    fn qa_a_patch_subscribe_lost_to_the_connection_shows_no_socket_error() {
        let mut view = two_patches_and_asks();
        view.key(Key::Enter);
        let id = view.picked_patch().expect("a patch");

        view.subscribe_failed(
            &[Topic::Patch(id)],
            &CallError::Broken("the daemon hung up".to_string()),
        );

        assert!(view.notice.is_none(), "{:?}", view.notice);
    }

    #[test]
    fn a_page_whose_subscribe_was_lost_subscribes_again_once_reconnected() {
        let mut view = two_patches_and_asks();
        view.key(Key::Enter);
        let id = view.picked_patch().expect("a patch");
        view.subscribe_failed(
            &[Topic::Patch(id)],
            &CallError::Broken("the daemon hung up".to_string()),
        );
        view.lost();
        view.found("1.0.0", "1.0.0");

        let wants = view.wants();

        assert_eq!(wants, vec![Flow::Subscribe(vec![Topic::Patch(id)])]);
        assert!(view.wants().is_empty(), "once");
    }

    #[test]
    fn qa_closing_a_patch_while_reconnecting_keeps_the_picker() {
        let mut view = two_patches_and_asks();
        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.lost();

        let flow = view.key(Key::Enter);

        assert_eq!(flow, Flow::Go);
        assert!(
            matches!(view.prompt, Some(Prompt::Cleanup { .. })),
            "{:?}",
            view.prompt
        );
        assert!(view.sent.is_none());
    }

    #[test]
    fn qa_allow_while_reconnecting_sends_nothing() {
        let mut view = detail_with(choice_ask(1, 1, "permission", &["allow", "deny"]));
        view.lost();

        let flow = view.key(Key::Char('1'));

        assert_eq!(flow, Flow::Go);
        assert!(view.sent.is_none());
        let notice = view.notice.as_ref().expect("a line says why");
        assert!(notice.text.contains("not connected"), "{}", notice.text);
    }

    #[test]
    fn qa_confirm_while_reconnecting_keeps_the_box() {
        let mut view = two_patches_and_asks();
        let patch = view.picked_patch().expect("a patch");
        view.prompt = Some(Prompt::Confirm {
            resend: Method::PatchResume { patch },
            lost: "x".to_string(),
        });
        view.lost();

        let flow = view.key(Key::Char('y'));

        assert_eq!(flow, Flow::Go);
        assert!(matches!(view.prompt, Some(Prompt::Confirm { .. })));
    }

    #[test]
    fn qa_page_keys_while_reconnecting_send_nothing() {
        let mut view = output_page();
        view.lost();

        for c in ['p', 'u', 'o'] {
            let flow = view.key(Key::Char(c));
            assert_eq!(flow, Flow::Go, "key {c}");
        }
        assert!(view.sent.is_none());
    }

    #[test]
    fn qa_a_patch_resubscribe_lost_again_offline_is_kept() {
        let mut view = output_page();
        view.wants();
        let patch = view.page.as_ref().expect("the page").patch;
        let topic = Topic::Patch(patch);
        let broken = CallError::Broken("connection reset".to_string());
        view.subscribe_failed(std::slice::from_ref(&topic), &broken);
        view.lost();

        // A key while still offline runs the wants: nothing goes out, and
        // the retry is kept for the reconnect.
        assert!(view.wants().is_empty());
        view.found("1.0.0", "1.0.0");

        assert!(view.wants().contains(&Flow::Subscribe(vec![topic])));
        assert!(view.notice.is_none(), "{:?}", view.notice);
    }

    #[test]
    fn qa_reopening_a_page_after_its_lost_subscribe_asks_once() {
        let mut view = two_patches_and_asks();
        view.wants();
        let patch = view.picked_patch().expect("a patch");
        view.subscribe_failed(
            &[Topic::Patch(patch)],
            &CallError::Broken("connection reset".to_string()),
        );

        assert_eq!(
            view.wants(),
            vec![Flow::Subscribe(vec![Topic::Patch(patch)])]
        );
        assert!(view.wants().is_empty(), "subscribed once");
    }

    mod columns {
        use super::*;

        fn two_patches() -> View {
            let mut view = View::new();
            view.found("1.0.0", "1.0.0");
            view.apply(&event(
                "patches",
                "patches",
                serde_json::json!([patch(1, "alpha", "running"), patch(2, "beta", "running")]),
            ));
            view
        }

        fn page_patch(view: &View) -> Option<PatchId> {
            view.page.as_ref().map(|page| page.patch)
        }

        #[test]
        fn picking_a_patch_switches_the_middle() {
            let mut view = two_patches();
            let first = view.picked_patch();

            assert_eq!(page_patch(&view), first, "the middle shows the first patch");
            let wants = view.wants();
            assert!(wants.contains(&Flow::Subscribe(vec![Topic::Patch(first.unwrap())])));

            view.key(Key::Down);
            let second = view.picked_patch();
            assert_ne!(second, first);
            assert_eq!(page_patch(&view), second, "no Enter needed");
            assert!(
                view.wants()
                    .contains(&Flow::Subscribe(vec![Topic::Patch(second.unwrap())]))
            );
        }

        #[test]
        fn tab_cycles_patches_middle_asks() {
            let mut view = two_patches();
            assert_eq!(view.pane, Pane::Patches);
            view.key(Key::Tab);
            assert_eq!(view.pane, Pane::Main);
            view.key(Key::Tab);
            assert_eq!(view.pane, Pane::Asks);
            view.key(Key::Tab);
            assert_eq!(view.pane, Pane::Patches);
        }

        #[test]
        fn an_opened_ask_shows_in_the_middle_and_esc_returns_to_the_tab() {
            let mut view = two_patches();
            view.apply(&asks_event(&[ask(1, 2, "next")]));
            view.key(Key::Tab);
            view.key(Key::Char(']'));
            view.key(Key::Tab);
            assert_eq!(view.pane, Pane::Asks);

            view.key(Key::Enter);

            assert!(view.detail, "the detail opens");
            assert_eq!(view.pane, Pane::Main, "in the middle");
            assert_eq!(page_patch(&view), Some(from(serde_json::json!(uuid(2)))));
            assert_eq!(
                view.picked_patch(),
                page_patch(&view),
                "the left picks its patch"
            );

            view.key(Key::Esc);

            assert!(!view.detail);
            assert_eq!(view.pane, Pane::Asks, "the focus goes back to the queue");
            assert_eq!(view.page.as_ref().map(|page| page.tab), Some(Tab::Output));
        }

        #[test]
        fn the_middle_tabs_switch_between_patch_and_output() {
            let mut view = two_patches();
            let tab = |view: &View| view.page.as_ref().map(|page| page.tab);
            assert_eq!(tab(&view), Some(Tab::Output));

            view.key(Key::Char(']'));
            assert_eq!(tab(&view), Some(Tab::Output), "only in the middle");

            view.key(Key::Tab);
            view.key(Key::Char(']'));
            assert_eq!(tab(&view), Some(Tab::Patch));
            view.key(Key::Char(']'));
            assert_eq!(tab(&view), Some(Tab::Output), "wraps");
            view.key(Key::Char('['));
            assert_eq!(tab(&view), Some(Tab::Patch));
        }

        #[test]
        fn enter_on_a_patch_focuses_the_middle_and_esc_comes_back() {
            let mut view = two_patches();
            view.key(Key::Enter);
            assert_eq!(view.pane, Pane::Main);
            view.key(Key::Esc);
            assert_eq!(view.pane, Pane::Patches);
            assert!(view.page.is_some(), "the middle keeps the picked patch");
        }
    }

    // #298: a picked patch opens on the output of the run working now.
    mod live_output {
        use super::*;

        fn one_patch() -> View {
            let mut view = View::new();
            view.found("1.0.0", "1.0.0");
            view.apply(&event(
                "patches",
                "patches",
                serde_json::json!([patch(1, "alpha", "running"), patch(2, "beta", "running")]),
            ));
            view
        }

        fn hear(view: &mut View, steps: serde_json::Value) {
            let mut seen = patch_view(1, "alpha", "running", &[]);
            seen["steps"] = steps;
            view.apply(&patch_event(1, seen));
        }

        fn picked_run(view: &View) -> Option<String> {
            let page = view.page.as_ref()?;
            Some(page.picked_run()?.key.to_string())
        }

        fn tab(view: &View) -> Option<Tab> {
            view.page.as_ref().map(|page| page.tab)
        }

        #[test]
        fn a_picked_patch_opens_on_its_output() {
            let mut view = one_patch();
            assert_eq!(tab(&view), Some(Tab::Output));

            view.key(Key::Tab);
            view.key(Key::Char('['));
            assert_eq!(tab(&view), Some(Tab::Patch));
            view.key(Key::Esc);
            view.key(Key::Down);

            assert_eq!(
                tab(&view),
                Some(Tab::Output),
                "each patch picked opens on it"
            );
        }

        #[test]
        fn the_output_shows_the_live_run() {
            let mut view = one_patch();
            hear(
                &mut view,
                serde_json::json!([
                    step(
                        "plan",
                        "route",
                        &[run("p1/plan#1", "done", Some("small"), 1)]
                    ),
                    step("build", "agent", &[run("p1/build#1", "live", None, 1)]),
                    step("ship", "shell", &[]),
                ]),
            );

            assert_eq!(picked_run(&view).as_deref(), Some("p1/build#1"));
        }

        #[test]
        fn with_no_live_run_the_newest_run_shows() {
            let mut view = one_patch();
            hear(
                &mut view,
                serde_json::json!([
                    step(
                        "plan",
                        "route",
                        &[run("p1/plan#1", "done", Some("small"), 1)]
                    ),
                    step(
                        "build",
                        "agent",
                        &[run("p1/build#1", "done", Some("fail"), 1)]
                    ),
                ]),
            );

            assert_eq!(picked_run(&view).as_deref(), Some("p1/build#1"));
        }

        #[test]
        fn the_output_moves_on_to_the_next_live_run() {
            let mut view = one_patch();
            hear(
                &mut view,
                serde_json::json!([step(
                    "build",
                    "agent",
                    &[run("p1/build#1", "live", None, 1)]
                )]),
            );
            hear(
                &mut view,
                serde_json::json!([
                    step(
                        "build",
                        "agent",
                        &[run("p1/build#1", "done", Some("pass"), 1)]
                    ),
                    step("ship", "agent", &[run("p1/ship#1", "live", None, 1)]),
                ]),
            );

            assert_eq!(picked_run(&view).as_deref(), Some("p1/ship#1"));
        }

        #[test]
        fn a_run_picked_by_hand_stays_picked() {
            let mut view = one_patch();
            hear(
                &mut view,
                serde_json::json!([step(
                    "build",
                    "agent",
                    &[
                        run("p1/build#1", "done", Some("fail"), 1),
                        run("p1/build#2", "live", None, 2)
                    ]
                )]),
            );
            view.key(Key::Tab);
            view.key(Key::Char('['));
            view.key(Key::Up);
            hear(
                &mut view,
                serde_json::json!([
                    step(
                        "build",
                        "agent",
                        &[
                            run("p1/build#1", "done", Some("fail"), 1),
                            run("p1/build#2", "done", Some("pass"), 2)
                        ]
                    ),
                    step("ship", "agent", &[run("p1/ship#1", "live", None, 1)]),
                ]),
            );

            assert_eq!(picked_run(&view).as_deref(), Some("p1/build#1"));
        }
    }

    // #298: the session's message box talks to the picked run's agent.
    mod message {
        use super::*;

        /// Patch 1 open on its session, its one run `p1/agent#1` in `state`,
        /// and these asks in the queue and on the page.
        fn session(state: &str, asks: &[AskView]) -> View {
            let mut view = View::new();
            view.found("1.0.0", "1.0.0");
            view.apply(&event(
                "patches",
                "patches",
                serde_json::json!([patch(1, "alpha", "running")]),
            ));
            hear(&mut view, state, asks);
            view.key(Key::Tab);
            view
        }

        fn hear(view: &mut View, state: &str, asks: &[AskView]) {
            let outcome = (state == "done").then_some("pass");
            let mut seen = patch_view(1, "alpha", "running", asks);
            seen["steps"] = serde_json::json!([step(
                "agent",
                "agent",
                &[run("p1/agent#1", state, outcome, 1)]
            )]);
            view.apply(&patch_event(1, seen));
            view.apply(&asks_event(asks));
        }

        /// The `next` ask the run opened when it stopped.
        fn stopped() -> AskView {
            let mut ask = next_ask(1, 1, &[]);
            ask.run = Some(from(serde_json::json!("p1/agent#1")));
            ask
        }

        fn typed(view: &mut View, text: &str) -> Flow {
            view.key(Key::Char('m'));
            view.paste(text);
            view.key(Key::Enter)
        }

        fn carry_on(ask: &AskView, text: &str) -> Flow {
            Flow::Call(Method::AskAnswer(AskAnswer {
                ask: ask.id,
                choice: None,
                text: Some(text.to_string()),
                action: Some(AnswerAction::Continue),
                review: None,
                confirm: false,
            }))
        }

        #[test]
        fn m_on_the_session_opens_the_message_box() {
            let mut view = session("live", &[]);

            view.key(Key::Char('m'));

            assert!(matches!(view.prompt, Some(Prompt::Message { .. })));
        }

        #[test]
        fn a_message_to_a_stopped_run_continues_its_session() {
            let mut view = session("done", &[stopped()]);

            let flow = typed(&mut view, "now add tests");

            assert_eq!(flow, carry_on(&stopped(), "now add tests"));
        }

        #[test]
        fn a_message_to_a_working_run_goes_when_it_stops() {
            let mut view = session("live", &[]);
            view.wants();

            assert_eq!(typed(&mut view, "also update the docs"), Flow::Go);
            assert!(view.prompt.is_none());
            assert!(view.wants().is_empty(), "not while it works");

            hear(&mut view, "done", &[stopped()]);
            assert_eq!(
                view.wants(),
                vec![carry_on(&stopped(), "also update the docs")]
            );
            assert!(view.wants().is_empty(), "sent once");
        }

        #[test]
        fn an_empty_message_keeps_the_box_open() {
            let mut view = session("done", &[stopped()]);

            let flow = typed(&mut view, "  ");

            assert_eq!(flow, Flow::Go);
            assert!(matches!(view.prompt, Some(Prompt::Message { .. })));
            assert!(view.notice.as_ref().is_some_and(|notice| notice.error));
        }

        #[test]
        fn a_run_neither_working_nor_waiting_takes_no_message() {
            let mut view = session("done", &[]);

            let flow = typed(&mut view, "hello");

            assert_eq!(flow, Flow::Go);
            assert!(view.queued.is_none());
            assert!(view.notice.as_ref().is_some_and(|notice| notice.error));
        }

        #[test]
        fn esc_cancels_the_message() {
            let mut view = session("live", &[]);
            view.key(Key::Char('m'));
            view.paste("never mind");

            view.key(Key::Esc);

            assert!(view.prompt.is_none() && view.queued.is_none());
        }
    }

    // #298: starting a patch with one prompt.
    mod start {
        use super::*;

        fn in_repo() -> View {
            let mut view = two_patches_and_asks();
            view.repo = Some("/Users/me/repo".to_string());
            view
        }

        #[test]
        fn the_tui_starts_a_prompt_patch_without_a_workflow() {
            let mut view = in_repo();

            assert_eq!(view.key(Key::Char('n')), Flow::Go);
            type_in(&mut view, "fix the flaky test");
            let flow = view.key(Key::Enter);

            let Flow::Start(start) = flow else {
                panic!("a start, not {flow:?}");
            };
            assert_eq!(start.repo, "/Users/me/repo");
            assert_eq!(start.brief, "fix the flaky test");
            assert_eq!(start.workflow, None);
            assert_eq!(
                (start.name, start.branch, start.autonomy),
                (None, None, None)
            );
            assert_eq!(view.prompt, None);
        }

        #[test]
        fn the_tui_never_reuses_a_branch() {
            let mut view = in_repo();
            view.key(Key::Char('n'));
            type_in(&mut view, "fix it");

            let flow = view.key(Key::Enter);

            assert!(matches!(flow, Flow::Start(start) if !start.reuse_branch));
        }

        #[test]
        fn the_new_patch_prompt_takes_q_and_keys_as_text() {
            let mut view = in_repo();
            view.key(Key::Char('n'));

            type_in(&mut view, "quit p x");

            assert_eq!(
                view.prompt,
                Some(Prompt::Start {
                    text: "quit p x".to_string()
                })
            );
        }

        #[test]
        fn an_empty_prompt_starts_nothing_and_says_so() {
            let mut view = in_repo();
            view.key(Key::Char('n'));
            type_in(&mut view, "   ");

            assert_eq!(view.key(Key::Enter), Flow::Go);

            assert!(matches!(view.prompt, Some(Prompt::Start { .. })));
            assert!(view.notice.as_ref().is_some_and(|notice| notice.error));
        }

        #[test]
        fn without_a_repo_the_prompt_says_where_to_start() {
            let mut view = two_patches_and_asks();
            view.key(Key::Char('n'));
            type_in(&mut view, "do it");

            assert_eq!(view.key(Key::Enter), Flow::Go);

            let notice = view.notice.clone().map(|notice| notice.text);
            assert_eq!(
                notice.as_deref(),
                Some("start the TUI in a repo to start a patch there")
            );
        }

        #[test]
        fn a_pasted_prompt_stays_on_one_line() {
            let mut view = in_repo();
            view.key(Key::Char('n'));

            view.paste("fix it\nthen test");

            assert_eq!(
                view.prompt,
                Some(Prompt::Start {
                    text: "fix it then test".to_string()
                })
            );
        }

        #[test]
        fn a_started_patch_is_picked_once_a_push_lists_it() {
            let mut view = in_repo();
            let new: PatchId = from(serde_json::json!(crate::fixtures::uuid(3)));

            view.started(Ok(new));
            assert_ne!(view.picked_patch(), Some(new));
            view.apply(&event(
                "patches",
                "patches",
                serde_json::json!([
                    patch(1, "alpha", "running"),
                    patch(2, "beta", "running"),
                    patch(3, "gamma", "running")
                ]),
            ));

            assert_eq!(view.picked_patch(), Some(new));
            assert_eq!(view.page.as_ref().map(|page| page.patch), Some(new));
            assert_eq!(view.pane, Pane::Main);
        }

        #[test]
        fn a_refused_start_says_why() {
            let mut view = in_repo();

            view.started(Err(refused(-32602, None)));

            assert!(view.notice.as_ref().is_some_and(|notice| notice.error));
        }

        #[test]
        fn n_on_a_questions_detail_is_still_its_note() {
            let (mut view, _) = choice_detail("question", &["yes"]);

            view.key(Key::Char('n'));

            assert!(matches!(view.prompt, Some(Prompt::Note { .. })));
        }
    }

    // #298: the command palette.
    mod palette {
        use super::*;
        use crate::palette::commands;

        fn does(view: &View, query: &str) -> Vec<String> {
            commands(view, query)
                .into_iter()
                .map(|command| command.does)
                .collect()
        }

        #[test]
        fn ctrl_k_opens_the_palette_on_the_screens_commands() {
            let mut view = two_patches_and_asks();

            view.key(Key::Palette);

            assert!(matches!(view.prompt, Some(Prompt::Palette { .. })));
            let all = does(&view, "");
            for command in [
                "new patch",
                "pause",
                "resume",
                "close",
                "show closed",
                "quit",
            ] {
                assert!(all.iter().any(|does| does == command), "{command}: {all:?}");
            }
            assert!(!all.iter().any(|does| does == "move"), "{all:?}");
            assert!(!all.iter().any(|does| does == "commands"), "{all:?}");
        }

        #[test]
        fn typing_narrows_the_commands() {
            let mut view = two_patches_and_asks();
            view.key(Key::Palette);

            type_in(&mut view, "PATCH");

            assert_eq!(
                view.prompt,
                Some(Prompt::Palette {
                    query: "PATCH".to_string(),
                    at: 0
                })
            );
            assert_eq!(does(&view, "PATCH"), ["new patch"]);
            assert_eq!(does(&view, "the path"), ["copy the workdir path"]);
            assert_eq!(does(&view, "nothing like it"), Vec::<String>::new());
        }

        #[test]
        fn a_word_starting_as_typed_comes_first() {
            let view = two_patches_and_asks();

            let found = does(&view, "p");

            assert_eq!(
                found.first().map(String::as_str),
                Some("pause"),
                "{found:?}"
            );
        }

        #[test]
        fn enter_runs_the_picked_command_as_its_key() {
            let mut view = two_patches_and_asks();
            view.key(Key::Palette);
            type_in(&mut view, "pause");

            let flow = view.key(Key::Enter);

            let patch = view.picked_patch().expect("a pick");
            assert_eq!(flow, Flow::Call(Method::PatchPause { patch }));
            assert_eq!(view.prompt, None);
        }

        #[test]
        fn new_patch_from_the_palette_opens_its_prompt() {
            let mut view = two_patches_and_asks();
            view.key(Key::Palette);
            type_in(&mut view, "new");

            view.key(Key::Enter);

            assert_eq!(
                view.prompt,
                Some(Prompt::Start {
                    text: String::new()
                })
            );
        }

        #[test]
        fn arrows_move_the_pick_and_esc_closes_it() {
            let mut view = two_patches_and_asks();
            view.key(Key::Palette);
            view.key(Key::Down);
            view.key(Key::Down);
            view.key(Key::Up);

            assert!(matches!(view.prompt, Some(Prompt::Palette { at: 1, .. })));
            assert_eq!(view.key(Key::Esc), Flow::Go);
            assert_eq!(view.prompt, None);
            view.key(Key::Palette);
            view.key(Key::Palette);
            assert_eq!(view.prompt, None, "Ctrl-K closes it too");
        }

        #[test]
        fn an_open_asks_answers_are_commands_and_a_questions_choices_one_by_one() {
            let next = detail_with(next_ask(1, 1, &["plan"]));
            let (question, _) = choice_detail("question", &["yes", "no"]);

            let next = does(&next, "");
            let question = does(&question, "");

            for command in ["continue", "rerun", "follow up", "go to step"] {
                assert!(
                    next.iter().any(|does| does == command),
                    "{command}: {next:?}"
                );
            }
            assert!(
                question.iter().any(|does| does == "choose yes"),
                "{question:?}"
            );
            assert!(
                question.iter().any(|does| does == "choose no"),
                "{question:?}"
            );
        }

        #[test]
        fn choosing_a_choice_from_the_palette_opens_its_note() {
            let (mut view, ask) = choice_detail("question", &["yes", "no"]);
            view.key(Key::Palette);
            type_in(&mut view, "choose no");

            view.key(Key::Enter);

            assert_eq!(
                view.prompt,
                Some(Prompt::Note {
                    answer: choice_answer(ask.id, Some("no"), None),
                    text: String::new()
                })
            );
        }
    }
}
