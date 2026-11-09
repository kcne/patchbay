//! The right rail: the ask card over the queue, answering through `ask.answer`.

use std::collections::HashMap;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, ElementId, Entity,
    EventEmitter, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use pb_proto::{
    AnswerAction, AskAnswer, AskId, AskKind, AskView, Cleanup, PatchId, Resolution, ReviewAnswer,
    StepId,
};
use pb_theme::Theme;

use crate::components::{Key, Led, Tone, identity_color};
use crate::skin::{tokens, typeset};
use crate::store::{Refusal, Step, Store, identity_mark};

/// What the rail asks the shell to do.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum RailEvent {
    /// Send this `ask.answer` to the daemon.
    Answer(AskAnswer),
    /// Show the queue of every patch.
    Home,
}

/// The modes of the right side. Only the ask card now; no tab bar until a second mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum RailMode {
    #[default]
    Ask,
}

/// The sub-form a `next` ask can open.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum Form {
    #[default]
    Main,
    /// `r` pressed: the Rerun button asks `Rerun? ⏎`; any other key goes back.
    ConfirmRerun,
    GoTo,
    FollowUp,
    Close,
    ConfirmClose(Resolution, Cleanup),
    /// The daemon said what closing with delete would lose; ⏎ deletes anyway.
    DeleteAnyway(Resolution, Cleanup),
}

/// A key press, or a click on the button that stands for one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Press {
    Enter,
    Escape,
    /// ⏎ typed in the draft input.
    DraftEnter,
    /// A digit, 1 to 9.
    Number(usize),
    Letter(char),
    /// Any other key on the card.
    Other,
}

/// What a press does to the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Did {
    Send(AskAnswer),
    Open(Form),
    /// The card stays and says why.
    Say(String),
    Nothing,
}

/// A button on the card: its label, key hint and the press it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Button {
    pub label: String,
    pub hint: String,
    pub press: Press,
    /// The one filled button: what ⏎ does.
    pub filled: bool,
}

fn button(label: impl Into<String>, hint: impl Into<String>, press: Press) -> Button {
    Button {
        label: label.into(),
        hint: hint.into(),
        press,
        filled: false,
    }
}

fn answer(ask: &AskView) -> AskAnswer {
    AskAnswer {
        ask: ask.id,
        choice: None,
        text: None,
        action: None,
        review: None,
        confirm: false,
    }
}

fn some_text(draft: &str) -> Option<String> {
    let text = draft.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The answer to a `next` ask that does `action`.
fn acting(ask: &AskView, action: AnswerAction, text: Option<String>) -> Did {
    Did::Send(AskAnswer {
        action: Some(action),
        text,
        ..answer(ask)
    })
}

/// What `press` does on `ask`'s card with `form` open and `draft` typed.
pub(crate) fn pressed(ask: &AskView, form: &Form, press: Press, draft: &str) -> Did {
    let text = some_text(draft);
    match (ask.kind, form, press) {
        (AskKind::Permission, Form::Main, Press::Enter) => Did::Send(AskAnswer {
            choice: Some("allow".into()),
            ..answer(ask)
        }),
        (AskKind::Permission, Form::Main, Press::Escape | Press::DraftEnter) => {
            Did::Send(AskAnswer {
                choice: Some("deny".into()),
                text,
                ..answer(ask)
            })
        }
        (AskKind::Question, Form::Main, Press::Number(n)) => {
            ask.choices.get(n - 1).map_or(Did::Nothing, |choice| {
                Did::Send(AskAnswer {
                    choice: Some(choice.clone()),
                    ..answer(ask)
                })
            })
        }
        (AskKind::Question, Form::Main, Press::Enter | Press::DraftEnter) => {
            text.map_or(Did::Say("Type an answer first.".into()), |text| {
                Did::Send(AskAnswer {
                    text: Some(text),
                    ..answer(ask)
                })
            })
        }
        (AskKind::Review, Form::Main, Press::Enter) => Did::Send(AskAnswer {
            review: Some(ReviewAnswer::Approve),
            ..answer(ask)
        }),
        (AskKind::Review, Form::Main, Press::DraftEnter | Press::Letter('c' | 'f')) => {
            let fresh = press == Press::Letter('f');
            text.map_or(Did::Say("Say what to change.".into()), |text| {
                Did::Send(AskAnswer {
                    review: Some(ReviewAnswer::Changes { fresh }),
                    text: Some(text),
                    ..answer(ask)
                })
            })
        }
        (AskKind::Next, Form::Main, Press::Enter | Press::DraftEnter) => {
            acting(ask, AnswerAction::Continue, text)
        }
        // A rerun throws away the step's work so far: it asks once more.
        (AskKind::Next, Form::Main, Press::Letter('r')) => Did::Open(Form::ConfirmRerun),
        (AskKind::Next, Form::ConfirmRerun, Press::Enter) => {
            acting(ask, AnswerAction::Rerun { from_start: false }, text)
        }
        (AskKind::Next, Form::ConfirmRerun, _) => Did::Open(Form::Main),
        (AskKind::Next, Form::Main, Press::Letter('g')) => Did::Open(Form::GoTo),
        (AskKind::Next, Form::Main, Press::Letter('f')) => Did::Open(Form::FollowUp),
        (AskKind::Next, Form::Main, Press::Letter('c')) => Did::Open(Form::Close),
        (AskKind::Next, Form::GoTo, Press::Number(n)) => {
            ask.steps.get(n - 1).map_or(Did::Nothing, |step| {
                acting(ask, AnswerAction::GoToStep { step: step.clone() }, text)
            })
        }
        (AskKind::Next, Form::FollowUp, Press::Enter | Press::DraftEnter) => text
            .map_or(Did::Say("Type the follow-up first.".into()), |text| {
                acting(ask, AnswerAction::FollowUp { workflow: None }, Some(text))
            }),
        (AskKind::Next, Form::Close, Press::Number(n)) => match closing(n) {
            Some((resolution, Cleanup::Delete)) => {
                Did::Open(Form::ConfirmClose(resolution, Cleanup::Delete))
            }
            Some((resolution, cleanup)) => acting(
                ask,
                AnswerAction::Close {
                    resolution,
                    cleanup,
                },
                text,
            ),
            None => Did::Nothing,
        },
        // The daemon refuses the first close if it would lose work, and says what.
        (AskKind::Next, Form::ConfirmClose(resolution, cleanup), Press::Enter) => acting(
            ask,
            AnswerAction::Close {
                resolution: *resolution,
                cleanup: *cleanup,
            },
            text,
        ),
        (AskKind::Next, Form::DeleteAnyway(resolution, cleanup), Press::Enter) => {
            Did::Send(AskAnswer {
                action: Some(AnswerAction::Close {
                    resolution: *resolution,
                    cleanup: *cleanup,
                }),
                text,
                confirm: true,
                ..answer(ask)
            })
        }
        (AskKind::Next, Form::ConfirmClose(..) | Form::DeleteAnyway(..), Press::Escape) => {
            Did::Open(Form::Close)
        }
        (AskKind::Next, Form::GoTo | Form::FollowUp | Form::Close, Press::Escape) => {
            Did::Open(Form::Main)
        }
        _ => Did::Nothing,
    }
}

/// The four ways to close, by number.
fn closing(n: usize) -> Option<(Resolution, Cleanup)> {
    match n {
        1 => Some((Resolution::Done, Cleanup::Keep)),
        2 => Some((Resolution::Dropped, Cleanup::Keep)),
        3 => Some((Resolution::Dropped, Cleanup::Delete)),
        4 => Some((Resolution::Done, Cleanup::Delete)),
        _ => None,
    }
}

/// The buttons of `ask`'s card with `form` open; the first is the filled one
/// unless the form fills another.
pub(crate) fn buttons(ask: &AskView, form: &Form) -> Vec<Button> {
    let mut list = unfilled(ask, form);
    if !list.iter().any(|button| button.filled)
        && let Some(first) = list.first_mut()
    {
        first.filled = true;
    }
    list
}

fn unfilled(ask: &AskView, form: &Form) -> Vec<Button> {
    match (ask.kind, form) {
        (AskKind::Permission, _) => vec![
            button("Allow", "⏎", Press::Enter),
            button("Deny", "⎋", Press::Escape),
        ],
        (AskKind::Question, _) => ask
            .choices
            .iter()
            .take(9)
            .enumerate()
            .map(|(at, choice)| button(choice.clone(), (at + 1).to_string(), Press::Number(at + 1)))
            .collect(),
        (AskKind::Review, _) => vec![
            button("Approve", "⏎", Press::Enter),
            button("Changes", "c", Press::Letter('c')),
            button("Changes, fresh session", "f", Press::Letter('f')),
        ],
        (AskKind::Next, Form::Main) => vec![
            button("Continue", "⏎", Press::Enter),
            button("Rerun", "r", Press::Letter('r')),
            button("Go to step", "g", Press::Letter('g')),
            button("Follow up", "f", Press::Letter('f')),
            button("Close", "c", Press::Letter('c')),
        ],
        // Only the Rerun button changes; the others, Continue too, go back.
        (AskKind::Next, Form::ConfirmRerun) => unfilled(ask, &Form::Main)
            .into_iter()
            .map(|button| match button.press {
                Press::Enter => Button {
                    hint: String::new(),
                    press: Press::Escape,
                    ..button
                },
                Press::Letter('r') => Button {
                    label: "Rerun?".into(),
                    hint: "⏎".into(),
                    press: Press::Enter,
                    filled: true,
                },
                _ => button,
            })
            .collect(),
        (AskKind::Next, Form::GoTo) => {
            let mut keys: Vec<Button> = ask
                .steps
                .iter()
                .take(9)
                .enumerate()
                .map(|(at, step)| {
                    button(
                        step.to_string(),
                        (at + 1).to_string(),
                        Press::Number(at + 1),
                    )
                })
                .collect();
            keys.push(button("Back", "⎋", Press::Escape));
            keys
        }
        (AskKind::Next, Form::FollowUp) => vec![
            button("Follow up in a fresh session", "⏎", Press::Enter),
            button("Back", "⎋", Press::Escape),
        ],
        (AskKind::Next, Form::Close) => vec![
            button("Done, keep workdir", "1", Press::Number(1)),
            button("Dropped, keep workdir", "2", Press::Number(2)),
            button("Dropped, delete workdir", "3", Press::Number(3)),
            button("Done, delete workdir", "4", Press::Number(4)),
            button("Back", "⎋", Press::Escape),
        ],
        (AskKind::Next, Form::ConfirmClose(..)) => vec![
            button("Delete the workdir", "⏎", Press::Enter),
            button("Back", "⎋", Press::Escape),
        ],
        (AskKind::Next, Form::DeleteAnyway(..)) => vec![
            button("Delete anyway", "⏎", Press::Enter),
            button("Back", "⎋", Press::Escape),
        ],
        _ => Vec::new(),
    }
}

/// Whether the card has a draft input.
fn takes_text(ask: &AskView, form: &Form) -> bool {
    match ask.kind {
        AskKind::Permission | AskKind::Question | AskKind::Review => true,
        AskKind::Next => matches!(form, Form::Main | Form::ConfirmRerun | Form::FollowUp),
        _ => false,
    }
}

fn kind_label(kind: AskKind) -> String {
    let word = kind.to_string();
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// An ask that left the queue while the card showed it: the card keeps it,
/// with its draft, until the person dismisses the notice.
struct Gone {
    ask: AskView,
    notice: String,
    /// Where it stood in the queue, for the ask that comes up next.
    place: usize,
}

/// View state of the ask card: the ask it is on, drafts, the open sub-form, the notice.
pub struct AskRail {
    store: Entity<Store>,
    focus: FocusHandle,
    /// The draft input, made on first draw (it needs the window). One input
    /// for every ask: it holds the draft of `input_for`.
    input: Option<Entity<InputState>>,
    /// The ask whose draft the input holds.
    input_for: Option<AskId>,
    /// The ask the card is on; it stays put when an older ask arrives.
    at: Option<AskId>,
    /// A copy of that ask, for the notice if it leaves.
    shown: Option<AskView>,
    gone: Option<Gone>,
    /// Where the shown ask stands in the queue: the ask that comes up when
    /// it leaves takes its place.
    place: usize,
    drafts: HashMap<AskId, String>,
    pub(crate) form: Form,
    /// Answers sent that the daemon has not confirmed or refused, with their
    /// ask; the asks are out of the card's queue until then.
    sent: HashMap<AskId, (AskView, AskAnswer)>,
    /// Refused asks that had closed by the time the refusal came, waiting
    /// for the notice while another one is up.
    lost: Vec<AskView>,
    /// The daemon's refusals, kept with their ask while it is open.
    refused: HashMap<AskId, Refusal>,
    /// The card's own hint, under the text.
    error: Option<String>,
    /// The tokens to paint with; the app's own theme when `None` (the gallery sets it).
    pub(crate) theme: Option<Theme>,
}

impl EventEmitter<RailEvent> for AskRail {}

impl AskRail {
    pub fn new(store: Entity<Store>, cx: &mut Context<'_, Self>) -> Self {
        cx.observe(&store, |rail, _, cx| rail.sync(cx)).detach();
        let mut rail = Self {
            store,
            focus: cx.focus_handle(),
            input: None,
            input_for: None,
            at: None,
            shown: None,
            gone: None,
            place: 0,
            drafts: HashMap::new(),
            form: Form::Main,
            sent: HashMap::new(),
            lost: Vec::new(),
            refused: HashMap::new(),
            error: None,
            theme: None,
        };
        rail.sync(cx);
        rail
    }

    fn filter(&self, cx: &App) -> Option<PatchId> {
        self.store.read(cx).pick
    }

    /// The asks the card steps through: the filtered queue less the ones answered.
    fn queue(&self, cx: &App) -> Vec<AskView> {
        let store = self.store.read(cx);
        store
            .queue(store.pick)
            .into_iter()
            .filter(|ask| !self.sent.contains_key(&ask.id))
            .cloned()
            .collect()
    }

    /// Brings the card in line with the store: finds the ask it is on, notices
    /// one that left, brings back a refused one.
    fn sync(&mut self, cx: &mut Context<'_, Self>) {
        let open: Vec<AskId> = self
            .store
            .read(cx)
            .queue(None)
            .iter()
            .map(|ask| ask.id)
            .collect();
        let mut back = None;
        for ask in self.store.update(cx, |store, _| store.take_confirmed()) {
            self.sent.remove(&ask);
        }
        for (ask, refusal) in self.store.update(cx, |store, _| store.take_refusals()) {
            if let Some((view, sent)) = self.sent.remove(&ask) {
                // Closed before the refusal came (answered elsewhere): the
                // person still hears their answer did not take.
                if !open.contains(&ask) {
                    self.lost.push(view);
                    continue;
                }
                let close = match (refusal.unfinished, sent.action) {
                    (
                        true,
                        Some(AnswerAction::Close {
                            resolution,
                            cleanup,
                        }),
                    ) => Some(Form::DeleteAnyway(resolution, cleanup)),
                    _ => None,
                };
                back = Some((ask, close));
            }
            self.refused.insert(ask, refusal);
        }
        // The card's own ask keeps its draft: it may be leaving for the notice.
        let kept = self.gone.as_ref().map(|gone| gone.ask.id).or(self.at);
        // A sent answer stays until the daemon takes or refuses it, even when
        // its ask closes first: a refusal may still follow.
        self.refused.retain(|id, _| open.contains(id));
        self.drafts
            .retain(|id, _| open.contains(id) || Some(*id) == kept);
        let gone = self.gone.as_ref().map(|gone| gone.ask.id);
        if gone.is_some() {
            cx.notify();
            return;
        }
        if let Some(at) = self.at
            && !open.contains(&at)
            && let Some(ask) = self.shown.take()
        {
            self.gone = Some(Gone {
                ask,
                notice: "Answered elsewhere".into(),
                place: self.place,
            });
            cx.notify();
            return;
        }
        let queue = self.queue(cx);
        if !self.lost.is_empty() {
            // A refused ask still open is where the card goes after the notice.
            if let Some((ask, _)) = back
                && let Some(place) = queue.iter().position(|open| open.id == ask)
            {
                self.place = place;
            }
            self.raise_lost();
            cx.notify();
            return;
        }
        match back {
            // A refused answer: the card goes back to its ask, with the reason.
            Some((ask, close)) if queue.iter().any(|open| open.id == ask) => {
                self.move_to(Some(ask), cx);
                if let Some(form) = close {
                    self.form = form;
                }
            }
            _ if !self
                .at
                .is_some_and(|at| queue.iter().any(|ask| ask.id == at)) =>
            {
                self.move_to(queue.first().map(|ask| ask.id), cx);
            }
            _ => {}
        }
        self.land(&queue);
        cx.notify();
    }

    /// `sync` for a rail not yet in an entity (the gallery builds its states).
    pub(crate) fn sync_now(&mut self, cx: &mut Context<'_, Self>) {
        self.sync(cx);
    }

    fn move_to(&mut self, id: Option<AskId>, cx: &mut Context<'_, Self>) {
        if self.at != id {
            self.at = id;
            self.form = Form::Main;
            self.error = None;
        }
        cx.notify();
    }

    /// Keeps a copy of the ask the card is on, and its place in `queue`.
    fn land(&mut self, queue: &[AskView]) {
        let at = self
            .at
            .and_then(|at| queue.iter().position(|ask| ask.id == at));
        self.shown = at.and_then(|at| queue.get(at).cloned());
        if let Some(at) = at {
            self.place = at;
        }
    }

    /// The hint or the daemon's refusal the card shows under the text.
    pub(crate) fn said(&self, cx: &App) -> Option<String> {
        let id = self.shown(cx)?;
        self.error
            .clone()
            .or_else(|| self.refused.get(&id).map(|refusal| refusal.why.clone()))
    }

    /// A click on a step of the graph of `patch`: with the Go to step picker
    /// open on one of that patch's asks, it answers with that step.
    pub(crate) fn step_picked(
        &mut self,
        patch: PatchId,
        step: &StepId,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(ask) = self.shown.clone() else {
            return;
        };
        if self.gone.is_some() || ask.patch != patch || self.form != Form::GoTo {
            return;
        }
        if let Some(at) = ask.steps.iter().position(|one| one == step) {
            self.press(Press::Number(at + 1), cx);
        }
    }

    /// Puts the shown ask's draft on the clipboard.
    fn copy_draft(&self, cx: &mut Context<'_, Self>) {
        let draft = self
            .shown(cx)
            .and_then(|id| self.drafts.get(&id).cloned())
            .unwrap_or_default();
        if !draft.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(draft));
        }
    }

    /// The ask the card shows.
    pub(crate) fn shown(&self, _cx: &App) -> Option<AskId> {
        self.gone.as_ref().map(|gone| gone.ask.id).or(self.at)
    }

    /// `(n, m)`: the shown ask's place in the queue the card is filtered to.
    pub(crate) fn position(&self, cx: &App) -> Option<(usize, usize)> {
        let queue = self.queue(cx);
        let id = self.shown(cx)?;
        let at = queue.iter().position(|ask| ask.id == id)?;
        Some((at + 1, queue.len()))
    }

    /// The notice over the card, if any.
    #[cfg(test)]
    pub(crate) fn notice(&self) -> Option<String> {
        self.gone.as_ref().map(|gone| gone.notice.clone())
    }

    /// The draft text of the shown ask.
    #[cfg(test)]
    pub(crate) fn draft(&self) -> String {
        self.gone
            .as_ref()
            .map(|gone| gone.ask.id)
            .or(self.at)
            .and_then(|id| self.drafts.get(&id).cloned())
            .unwrap_or_default()
    }

    /// What the card says when the filtered queue is empty.
    pub(crate) fn empty_hint(&self, cx: &App) -> Option<String> {
        if self.filter(cx).is_none() || !self.queue(cx).is_empty() || self.gone.is_some() {
            return None;
        }
        let store = self.store.read(cx);
        Some(match store.open_total() {
            0 => "Nothing asking here".to_string(),
            1 => "Nothing asking here · 1 in another patch →".to_string(),
            other => format!("Nothing asking here · {other} in other patches →"),
        })
    }

    /// Moves the keyboard focus into the draft input.
    pub(crate) fn focus_draft(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let input = self.input(window, cx);
        input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// The draft input, holding the shown ask's draft; made on first use.
    fn input(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> Entity<InputState> {
        let input =
            match &self.input {
                Some(input) => input.clone(),
                None => {
                    let input =
                        cx.new(|cx| InputState::new(window, cx).placeholder("Type a note (tab)"));
                    cx.subscribe_in(&input, window, |rail, input, event: &InputEvent, _, cx| {
                        match event {
                            InputEvent::Change => {
                                if let Some(id) = rail.input_for {
                                    let text = input.read(cx).value().to_string();
                                    rail.drafts.insert(id, text);
                                }
                            }
                            InputEvent::PressEnter { .. } => rail.press(Press::DraftEnter, cx),
                            _ => {}
                        }
                    })
                    .detach();
                    self.input = Some(input.clone());
                    input
                }
            };
        let shown = self.shown(cx);
        if self.input_for != shown {
            let draft = shown
                .and_then(|id| self.drafts.get(&id).cloned())
                .unwrap_or_default();
            input.update(cx, |input, cx| input.set_value(draft, window, cx));
            self.input_for = shown;
        }
        input
    }

    /// Whether the draft input has the keyboard.
    fn typing(&self, window: &Window, cx: &App) -> bool {
        self.input
            .as_ref()
            .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
    }

    /// Moves the keyboard focus to the card, so ↑ and ↓ step through the queue.
    pub(crate) fn focus_card(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        window.focus(&self.focus, cx);
    }

    /// ↑ / ↓: another ask of the queue.
    pub(crate) fn step(&mut self, step: Step, cx: &mut Context<'_, Self>) {
        if self.gone.is_some() {
            return;
        }
        let queue = self.queue(cx);
        let Some(at) = self
            .at
            .and_then(|id| queue.iter().position(|ask| ask.id == id))
        else {
            return;
        };
        let to = match step {
            Step::Down => (at + 1).min(queue.len() - 1),
            Step::Up => at.saturating_sub(1),
        };
        self.move_to(Some(queue[to].id), cx);
        self.land(&queue);
    }

    /// The ask at `place` in the queue, or the last one: what comes up after
    /// the ask that stood there.
    fn take_place(&mut self, place: usize, cx: &mut Context<'_, Self>) {
        let queue = self.queue(cx);
        self.move_to(queue.get(place).or(queue.last()).map(|ask| ask.id), cx);
        self.land(&queue);
    }

    fn dismiss(&mut self, cx: &mut Context<'_, Self>) {
        let Some(gone) = self.gone.take() else { return };
        self.at = None;
        self.form = Form::Main;
        self.place = gone.place;
        if self.raise_lost() {
            return;
        }
        self.take_place(gone.place, cx);
    }

    /// Puts up the notice for the next refused ask that closed meanwhile.
    fn raise_lost(&mut self) -> bool {
        let Some(ask) = self.lost.pop() else {
            return false;
        };
        self.gone = Some(Gone {
            ask,
            notice: "Answered elsewhere".into(),
            place: self.place,
        });
        true
    }

    /// A key or click on a button: does what the card says it does.
    pub(crate) fn press(&mut self, press: Press, cx: &mut Context<'_, Self>) {
        if self.gone.is_some() {
            if matches!(press, Press::Enter | Press::Escape) {
                self.dismiss(cx);
            }
            return;
        }
        let Some(ask) = self.shown.clone() else {
            return;
        };
        let draft = self.drafts.get(&ask.id).cloned().unwrap_or_default();
        match pressed(&ask, &self.form, press, &draft) {
            Did::Send(answer) => {
                // The answer leaves the queue at once; a refusal brings it back.
                self.sent.insert(ask.id, (ask.clone(), answer.clone()));
                self.refused.remove(&ask.id);
                cx.emit(RailEvent::Answer(answer));
                self.take_place(self.place, cx);
            }
            Did::Open(form) => {
                self.form = form;
                self.error = None;
            }
            Did::Say(hint) => self.error = Some(hint),
            Did::Nothing => {}
        }
        cx.notify();
    }

    /// Keys on the card. Typed in the draft input they are text: only ⏎
    /// (through the input) answers, and ⎋ gives the keys back to the card.
    pub(crate) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let keystroke = &event.keystroke;
        let modified =
            keystroke.modifiers.platform || keystroke.modifiers.control || keystroke.modifiers.alt;
        if self.typing(window, cx) {
            if keystroke.key == "escape" && !modified {
                self.focus_card(window, cx);
            }
            return;
        }
        if keystroke.modifiers.platform && keystroke.key == "c" {
            self.copy_draft(cx);
            return;
        }
        if modified {
            return;
        }
        let press = match keystroke.key.as_str() {
            "enter" => Press::Enter,
            "escape" => Press::Escape,
            "tab" => {
                self.press(Press::Other, cx);
                self.focus_draft(window, cx);
                return;
            }
            key => match key.chars().next() {
                Some(digit @ '1'..='9') if key.len() == 1 => {
                    Press::Number(usize::from(digit as u8 - b'0'))
                }
                Some(letter) if key.len() == 1 => Press::Letter(letter),
                _ => Press::Other,
            },
        };
        self.press(press, cx);
    }
}

impl Focusable for AskRail {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AskRail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = self.theme.clone().unwrap_or_else(|| tokens(cx));
        let input = self.input(window, cx);
        // A form without the input (Close, Go to step) takes the keys back.
        let texting = self
            .gone
            .as_ref()
            .map(|gone| &gone.ask)
            .or(self.shown.as_ref())
            .is_some_and(|ask| takes_text(ask, &self.form));
        if !texting && self.typing(window, cx) {
            let focus = self.focus.clone();
            window.defer(cx, move |window, cx| window.focus(&focus, cx));
        }
        let body = if let Some(gone) = &self.gone {
            self.card(&gone.ask, Some(&gone.notice), &input, &theme, cx)
        } else if let Some(ask) = self.shown.clone() {
            self.card(&ask, None, &input, &theme, cx)
        } else {
            self.empty(&theme, cx)
        };
        div()
            .id("ask-rail")
            .key_context("AskRail")
            .track_focus(&self.focus)
            .size_full()
            .child(body)
    }
}

impl AskRail {
    fn empty(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let base = typeset(div(), pb_theme::SMALL)
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(theme.text_3);
        match self.empty_hint(cx) {
            Some(hint) => base
                .id("ask-empty-home")
                .debug_selector(|| "ask-empty-home".to_string())
                .child(hint)
                .cursor_pointer()
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(RailEvent::Home)))
                .into_any_element(),
            None => base
                .debug_selector(|| "ask-empty".to_string())
                .child("Nothing is asking for you.")
                .into_any_element(),
        }
    }

    fn card(
        &self,
        ask: &AskView,
        notice: Option<&String>,
        input: &Entity<InputState>,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let place = self.position(cx);
        let patch = self
            .store
            .read(cx)
            .patches
            .iter()
            .find(|patch| patch.id == ask.patch)
            .map(|patch| {
                (
                    patch.name.clone(),
                    identity_color(theme, identity_mark(&patch.id)),
                )
            });
        let mut card = div()
            .id("ask-card")
            .debug_selector(|| "ask-card".to_string())
            .size_full()
            .flex()
            .flex_col()
            .gap(px(pb_theme::SPACE_3))
            .p(px(pb_theme::SPACE_3))
            .child(self.head(place, theme, cx));
        if let Some((name, mark)) = patch {
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(pb_theme::SPACE_2))
                    .child(
                        div()
                            .size(px(pb_theme::SIZE_ID_MARK))
                            .rounded(px(pb_theme::RADIUS_MARK))
                            .bg(mark),
                    )
                    .child(
                        typeset(div(), pb_theme::BODY_STRONG)
                            .text_color(theme.text_1)
                            .child(name),
                    ),
            );
        }
        let why = ask.why.clone().unwrap_or_default();
        card = card.child(
            typeset(div(), pb_theme::SMALL)
                .text_color(theme.text_2)
                .child(format!(
                    "{}{}",
                    kind_label(ask.kind),
                    if why.is_empty() {
                        String::new()
                    } else {
                        format!(" · {why}")
                    }
                )),
        );
        if let Some(text) = &ask.text {
            card = card.child(
                typeset(div(), pb_theme::MONO)
                    .id("ask-text")
                    .debug_selector(|| "ask-text".to_string())
                    .max_h(px(pb_theme::SIZE_CODE_BOX))
                    .overflow_y_scroll()
                    .p(px(pb_theme::SPACE_2))
                    .rounded(px(pb_theme::RADIUS_1))
                    .bg(theme.bg_well)
                    .text_color(theme.text_1)
                    .child(text.clone()),
            );
        }
        if let Some(notice) = notice {
            card = card.child(
                typeset(div(), pb_theme::SMALL_STRONG)
                    .debug_selector(|| "ask-notice".to_string())
                    .text_color(theme.needs_you)
                    .child(notice.clone()),
            );
        }
        if let Some(said) = self.said(cx) {
            card = card.child(
                typeset(div(), pb_theme::SMALL)
                    .debug_selector(|| "ask-said".to_string())
                    .text_color(theme.failed)
                    .child(said),
            );
        }
        if takes_text(ask, &self.form) {
            card = card.child(draft_input(input, theme));
        }
        card.child(self.buttons(ask, notice.is_some(), theme, cx))
            .into_any_element()
    }

    fn head(
        &self,
        place: Option<(usize, usize)>,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap(px(pb_theme::SPACE_2))
            .child(Led::new(Tone::NeedsYou).theme(theme.clone()))
            .child(
                typeset(div(), pb_theme::LABEL)
                    .text_color(theme.text_1)
                    .child("Next ask"),
            )
            .child(div().flex_1())
            .when_some(place, |head, (n, m)| {
                head.child(
                    typeset(div(), pb_theme::MONO_XS)
                        .text_color(theme.text_2)
                        .child(format!("{n}/{m}")),
                )
                .child(
                    div()
                        .id("ask-up")
                        .child(Key::new("↑").theme(theme.clone()))
                        .on_click(
                            cx.listener(|rail, _: &ClickEvent, _, cx| rail.step(Step::Up, cx)),
                        ),
                )
                .child(
                    div()
                        .id("ask-down")
                        .child(Key::new("↓").theme(theme.clone()))
                        .on_click(
                            cx.listener(|rail, _: &ClickEvent, _, cx| rail.step(Step::Down, cx)),
                        ),
                )
            })
            .into_any_element()
    }

    fn buttons(
        &self,
        ask: &AskView,
        noticed: bool,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let list = if noticed {
            vec![Button {
                filled: true,
                ..button("Dismiss", "⏎", Press::Enter)
            }]
        } else {
            buttons(ask, &self.form)
        };
        let mut row = div().flex().flex_wrap().gap(px(pb_theme::SPACE_2));
        for (at, spec) in list.into_iter().enumerate() {
            let press = spec.press;
            let selector = format!("ask-key-{}", spec.label);
            row = row.child(
                div()
                    .id(ElementId::Name(format!("ask-button-{at}").into()))
                    .debug_selector(|| selector)
                    .on_click(cx.listener(move |rail, _: &ClickEvent, _, cx| rail.press(press, cx)))
                    .child({
                        let key = Key::new(spec.label)
                            .filled(spec.filled)
                            .theme(theme.clone());
                        if spec.hint.is_empty() {
                            key
                        } else {
                            key.hint(spec.hint)
                        }
                    }),
            );
        }
        row.into_any_element()
    }
}

/// The draft input: gpui-component's, in a well drawn from the tokens.
fn draft_input(input: &Entity<InputState>, theme: &Theme) -> AnyElement {
    typeset(div(), pb_theme::SMALL)
        .id("ask-draft")
        .debug_selector(|| "ask-draft".to_string())
        .min_h(px(pb_theme::SIZE_CONTROL))
        .px(px(pb_theme::SPACE_2))
        .flex()
        .items_center()
        .rounded(px(pb_theme::RADIUS_1))
        .border_1()
        .border_color(theme.line_strong)
        .bg(theme.bg_well)
        .text_color(theme.text_1)
        .child(Input::new(input).appearance(false))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver, Sender};

    use gpui::{TestAppContext, VisualTestContext};
    use pb_proto::{
        AnswerAction, AskView, Cleanup, PatchSummary, Resolution, ReviewAnswer, StepId,
    };
    use serde_json::json;

    use super::*;
    use crate::layout::instrument;
    use crate::shell::{Shell, bind_keys};
    use crate::store::tests::{ask, ask_with, patch};
    use crate::store::{Heard, Refusal};

    struct Rig {
        shell: Entity<Shell>,
        answers: Receiver<AskAnswer>,
        tell: Sender<Heard>,
    }

    fn open(
        cx: &mut TestAppContext,
        patches: Vec<PatchSummary>,
        asks: Vec<AskView>,
    ) -> (Rig, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(patches));
        let _ = tell.send(Heard::Asks(asks));
        let (answer, answers) = mpsc::channel();
        let (shell, cx) = cx.add_window_view(|_, cx| {
            let mut shell = Shell::with_tree(cx, heard, None, instrument());
            shell.answers = Some(answer);
            shell
        });
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        (
            Rig {
                shell,
                answers,
                tell,
            },
            cx,
        )
    }

    fn rail(rig: &Rig, cx: &VisualTestContext) -> Entity<AskRail> {
        cx.read_entity(&rig.shell, |shell, _| shell.rail.clone())
    }

    fn position(rig: &Rig, cx: &mut VisualTestContext) -> Option<(usize, usize)> {
        let rail = rail(rig, cx);
        cx.update(|_, cx| rail.read(cx).position(cx))
    }

    fn shown(rig: &Rig, cx: &mut VisualTestContext) -> Option<AskId> {
        let rail = rail(rig, cx);
        cx.update(|_, cx| rail.read(cx).shown(cx))
    }

    fn pick(rig: &Rig, n: u8, cx: &mut VisualTestContext) {
        let id = patch(n, "running").id;
        rig.shell.update_in(cx, |shell, _, cx| shell.pick(id, cx));
        cx.run_until_parked();
    }

    /// Opens a fresh window with one ask, plays `keys`, and returns what was sent.
    fn sent_after(cx: &mut TestAppContext, one: AskView, keys: &[&str]) -> Option<AskAnswer> {
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one]);
        for keys in keys {
            if let Some(text) = keys.strip_prefix('"') {
                let rail = rail(&rig, cx);
                rail.update_in(cx, |rail, window, cx| rail.focus_draft(window, cx));
                cx.simulate_input(text.trim_end_matches('"'));
            } else {
                cx.simulate_keystrokes(keys);
            }
        }
        rig.answers.try_recv().ok()
    }

    fn base(id: AskId) -> AskAnswer {
        AskAnswer {
            ask: id,
            choice: None,
            text: None,
            action: None,
            review: None,
            confirm: false,
        }
    }

    #[gpui::test]
    fn home_shows_the_queue_across_patches_oldest_first(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 2, "permission"),
            ask(2, 1, "question"),
            ask(3, 3, "next"),
        ];
        let patches = vec![
            patch(1, "needs-you"),
            patch(2, "needs-you"),
            patch(3, "needs-you"),
        ];
        let (rig, cx) = open(cx, patches, asks);

        assert_eq!(position(&rig, cx), Some((1, 3)));
        assert_eq!(shown(&rig, cx), Some(ask(1, 2, "permission").id));

        cx.simulate_keystrokes("cmd-left");
        cx.simulate_keystrokes("down");

        assert_eq!(position(&rig, cx), Some((2, 3)));
        assert_eq!(shown(&rig, cx), Some(ask(2, 1, "question").id));
    }

    #[gpui::test]
    fn a_selected_patch_shows_only_its_asks(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 1, "permission"),
            ask(2, 1, "question"),
            ask(3, 2, "next"),
        ];
        let (rig, cx) = open(cx, vec![patch(1, "needs-you"), patch(2, "needs-you")], asks);

        pick(&rig, 2, cx);

        assert_eq!(position(&rig, cx), Some((1, 1)));
        assert_eq!(shown(&rig, cx), Some(ask(3, 2, "next").id));
    }

    #[gpui::test]
    fn an_empty_patch_points_home_with_the_other_count(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 1, "question")];
        let (rig, cx) = open(cx, vec![patch(1, "needs-you"), patch(2, "running")], asks);

        pick(&rig, 2, cx);

        let rail = rail(&rig, cx);
        let hint = cx.update(|_, cx| rail.read(cx).empty_hint(cx));
        assert_eq!(
            hint.as_deref(),
            Some("Nothing asking here · 2 in other patches →")
        );
        assert_eq!(position(&rig, cx), None);
    }

    #[gpui::test]
    fn permission_allow_and_deny_send_the_choice(cx: &mut TestAppContext) {
        let one = ask(1, 1, "permission");
        let allowed = sent_after(cx, one.clone(), &["enter"]);
        assert_eq!(
            allowed,
            Some(AskAnswer {
                choice: Some("allow".into()),
                ..base(one.id)
            })
        );

        let denied = sent_after(cx, one.clone(), &["\"too risky\"", "enter"]);
        assert_eq!(
            denied,
            Some(AskAnswer {
                choice: Some("deny".into()),
                text: Some("too risky".into()),
                ..base(one.id)
            })
        );

        let bare = sent_after(cx, one.clone(), &["escape"]);
        assert_eq!(
            bare,
            Some(AskAnswer {
                choice: Some("deny".into()),
                ..base(one.id)
            })
        );
    }

    #[gpui::test]
    fn question_choices_answer_by_number(cx: &mut TestAppContext) {
        let one = ask_with(
            1,
            1,
            "question",
            json!({"choices": ["red", "green", "blue"]}),
        );

        let sent = sent_after(cx, one.clone(), &["2"]);

        assert_eq!(
            sent,
            Some(AskAnswer {
                choice: Some("green".into()),
                ..base(one.id)
            })
        );
    }

    #[gpui::test]
    fn next_continue_and_its_other_answers_send_their_action(cx: &mut TestAppContext) {
        let one = ask_with(
            1,
            1,
            "next",
            json!({"steps": ["build", "qa"], "why": "failed(workdir)"}),
        );
        let with = |action| AskAnswer {
            action: Some(action),
            ..base(one.id)
        };

        assert_eq!(
            sent_after(cx, one.clone(), &["enter"]),
            Some(with(AnswerAction::Continue))
        );
        assert_eq!(
            sent_after(cx, one.clone(), &["\"keep going\"", "enter"]),
            Some(AskAnswer {
                text: Some("keep going".into()),
                ..with(AnswerAction::Continue)
            })
        );
        assert_eq!(
            sent_after(cx, one.clone(), &["r", "enter"]),
            Some(with(AnswerAction::Rerun { from_start: false }))
        );
        assert_eq!(
            sent_after(cx, one.clone(), &["g", "2"]),
            Some(with(AnswerAction::GoToStep {
                step: serde_json::from_value(json!("qa")).expect("a step id")
            }))
        );
        assert_eq!(
            sent_after(cx, one.clone(), &["f", "\"also docs\"", "enter"]),
            Some(AskAnswer {
                text: Some("also docs".into()),
                ..with(AnswerAction::FollowUp { workflow: None })
            })
        );
    }

    #[gpui::test]
    fn close_with_delete_confirms_first(cx: &mut TestAppContext) {
        let one = ask(1, 1, "next");
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one.clone()]);

        cx.simulate_keystrokes("c 3");
        assert!(
            rig.answers.try_recv().is_err(),
            "nothing is sent before the confirm"
        );
        cx.simulate_keystrokes("enter");
        let close = AskAnswer {
            action: Some(AnswerAction::Close {
                resolution: Resolution::Dropped,
                cleanup: Cleanup::Delete,
            }),
            ..base(one.id)
        };
        assert_eq!(
            rig.answers.try_recv().ok(),
            Some(close.clone()),
            "the first close lets the daemon say what would be lost"
        );

        let _ = rig.tell.send(Heard::Answered {
            ask: one.id,
            result: Err(Refusal {
                why: "closing and deleting the workdir would lose:\n  uncommitted changes: src/lib.rs"
                    .into(),
                unfinished: true,
            }),
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        let rail = rail(&rig, cx);
        let said = cx.update(|_, cx| rail.read(cx).said(cx));
        assert!(
            said.as_deref()
                .is_some_and(|said| said.contains("uncommitted changes: src/lib.rs")),
            "the card shows what would be lost: {said:?}"
        );
        assert!(cx.debug_bounds("ask-key-Delete anyway").is_some());
        cx.simulate_keystrokes("enter");

        assert_eq!(
            rig.answers.try_recv().ok(),
            Some(AskAnswer {
                confirm: true,
                ..close
            })
        );
    }

    #[gpui::test]
    fn dismissing_a_notice_brings_up_the_ask_after_the_gone_one(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 1, "permission"),
            ask(2, 1, "question"),
            ask(3, 1, "review"),
        ];
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], asks);
        cx.simulate_keystrokes("cmd-left down");
        assert_eq!(shown(&rig, cx), Some(ask(2, 1, "question").id));

        let _ = rig.tell.send(Heard::Asks(vec![
            ask(1, 1, "permission"),
            ask(3, 1, "review"),
        ]));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        let rail = rail(&rig, cx);
        assert!(cx.update(|_, cx| rail.read(cx).notice()).is_some());
        cx.simulate_keystrokes("enter");

        assert_eq!(shown(&rig, cx), Some(ask(3, 1, "review").id));
    }

    #[gpui::test]
    fn a_patch_row_click_gives_the_arrows_back_to_the_patch_list(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "question")];
        let (rig, cx) = open(cx, vec![patch(1, "needs-you"), patch(2, "needs-you")], asks);
        cx.simulate_keystrokes("cmd-left");
        let row = cx
            .debug_bounds("patch-row-patch-1")
            .expect("a row is drawn");
        cx.simulate_click(row.center(), gpui::Modifiers::none());

        cx.simulate_keystrokes("down");

        let picked = cx.update(|_, cx| rig.shell.read(cx).store.read(cx).pick);
        assert_eq!(picked, Some(patch(2, "needs-you").id));
    }

    #[gpui::test]
    fn the_draft_copies_with_cmd_c(cx: &mut TestAppContext) {
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![ask(1, 1, "permission")],
        );
        let rail = rail(&rig, cx);
        rail.update_in(cx, |rail, window, cx| rail.focus_draft(window, cx));
        cx.simulate_input("keep this");

        // In the input ⌘C copies the selection; on the card, the whole draft.
        cx.simulate_keystrokes("escape cmd-c");

        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("keep this"));
    }

    #[gpui::test]
    fn a_graph_click_goes_to_that_step_while_the_picker_is_open(cx: &mut TestAppContext) {
        let one = ask_with(1, 1, "next", json!({"steps": ["build", "qa"]}));
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one.clone()]);
        pick(&rig, 1, cx);
        let qa: StepId = serde_json::from_value(json!("qa")).expect("a step id");
        rig.shell
            .update_in(cx, |shell, _, cx| shell.pick_step(qa.clone(), cx));
        assert!(
            rig.answers.try_recv().is_err(),
            "a graph click only outlines the step while the picker is shut"
        );

        cx.simulate_keystrokes("g");
        rig.shell
            .update_in(cx, |shell, _, cx| shell.pick_step(qa.clone(), cx));

        assert_eq!(
            rig.answers.try_recv().ok(),
            Some(AskAnswer {
                action: Some(AnswerAction::GoToStep { step: qa }),
                ..base(one.id)
            })
        );
    }

    #[gpui::test]
    fn an_answer_leaves_the_queue_at_once_and_a_refusal_brings_it_back(cx: &mut TestAppContext) {
        let first = ask(1, 1, "permission");
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![first.clone(), ask(2, 1, "question")],
        );

        cx.simulate_keystrokes("enter");

        assert!(rig.answers.try_recv().is_ok());
        assert_eq!(shown(&rig, cx), Some(ask(2, 1, "question").id));
        assert_eq!(position(&rig, cx), Some((1, 1)));

        let _ = rig.tell.send(Heard::Answered {
            ask: first.id,
            result: Err(Refusal {
                why: "the run has ended".into(),
                unfinished: false,
            }),
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();

        assert_eq!(shown(&rig, cx), Some(first.id));
        let rail = rail(&rig, cx);
        assert_eq!(
            cx.update(|_, cx| rail.read(cx).said(cx)).as_deref(),
            Some("the run has ended")
        );
    }

    #[gpui::test]
    fn a_refusal_for_an_ask_that_closed_meanwhile_raises_the_notice(cx: &mut TestAppContext) {
        let first = ask(1, 1, "permission");
        let second = ask(2, 1, "question");
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![first.clone(), second.clone()],
        );
        cx.simulate_keystrokes("enter");
        assert!(rig.answers.try_recv().is_ok());

        // The CLI answered first: the refusal and the queue without the ask
        // reach the store in one update, before the rail syncs.
        let store = cx.read_entity(&rig.shell, |shell, _| shell.store.clone());
        store.update(cx, |store, cx| {
            store.hear(Heard::Answered {
                ask: first.id,
                result: Err(Refusal {
                    why: "the ask is closed".into(),
                    unfinished: false,
                }),
            });
            store.hear(Heard::Asks(vec![second.clone()]));
            cx.notify();
        });
        cx.run_until_parked();

        let rail = rail(&rig, cx);
        assert_eq!(
            cx.update(|_, cx| rail.read(cx).notice()).as_deref(),
            Some("Answered elsewhere")
        );
        assert_eq!(shown(&rig, cx), Some(first.id));
        cx.simulate_keystrokes("enter");
        assert_eq!(cx.update(|_, cx| rail.read(cx).notice()), None);
        assert_eq!(shown(&rig, cx), Some(second.id));
    }

    #[gpui::test]
    fn after_the_notice_the_card_goes_back_to_an_ask_refused_in_the_same_update(
        cx: &mut TestAppContext,
    ) {
        let first = ask(1, 1, "permission");
        let second = ask(2, 1, "permission");
        let third = ask(3, 1, "permission");
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![first.clone(), second.clone(), third.clone()],
        );
        // Answer the third, then the first: the card ends on the second,
        // before the third in the queue.
        let rail = rail(&rig, cx);
        let step = |to: Step, cx: &mut VisualTestContext| {
            rail.update(cx, |rail, cx| rail.step(to, cx));
            cx.run_until_parked();
        };
        step(Step::Down, cx);
        step(Step::Down, cx);
        assert_eq!(shown(&rig, cx), Some(third.id));
        cx.simulate_keystrokes("enter");
        assert!(rig.answers.try_recv().is_ok());
        step(Step::Up, cx);
        assert_eq!(shown(&rig, cx), Some(first.id));
        cx.simulate_keystrokes("enter");
        assert!(rig.answers.try_recv().is_ok());
        assert_eq!(shown(&rig, cx), Some(second.id));

        // One update: the first ask closed elsewhere and both answers came back refused.
        let store = cx.read_entity(&rig.shell, |shell, _| shell.store.clone());
        store.update(cx, |store, cx| {
            store.hear(Heard::Answered {
                ask: first.id,
                result: Err(Refusal {
                    why: "the ask is closed".into(),
                    unfinished: false,
                }),
            });
            store.hear(Heard::Answered {
                ask: third.id,
                result: Err(Refusal {
                    why: "the run has ended".into(),
                    unfinished: false,
                }),
            });
            store.hear(Heard::Asks(vec![second.clone(), third.clone()]));
            cx.notify();
        });
        cx.run_until_parked();

        assert_eq!(
            cx.update(|_, cx| rail.read(cx).notice()).as_deref(),
            Some("Answered elsewhere")
        );
        cx.simulate_keystrokes("enter");
        assert_eq!(cx.update(|_, cx| rail.read(cx).notice()), None);
        assert_eq!(shown(&rig, cx), Some(third.id));
        assert_eq!(
            cx.update(|_, cx| rail.read(cx).said(cx)).as_deref(),
            Some("the run has ended")
        );
    }

    #[gpui::test]
    fn a_refusal_after_its_ask_closed_raises_the_notice(cx: &mut TestAppContext) {
        let first = ask(1, 1, "permission");
        let second = ask(2, 1, "question");
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![first.clone(), second.clone()],
        );
        cx.simulate_keystrokes("enter");
        assert!(rig.answers.try_recv().is_ok());

        // The CLI answered first: the ask closes, then the daemon refuses ours.
        let _ = rig.tell.send(Heard::Asks(vec![second.clone()]));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        let _ = rig.tell.send(Heard::Answered {
            ask: first.id,
            result: Err(Refusal {
                why: "the ask is closed".into(),
                unfinished: false,
            }),
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();

        let rail = rail(&rig, cx);
        assert_eq!(
            cx.update(|_, cx| rail.read(cx).notice()).as_deref(),
            Some("Answered elsewhere")
        );
        assert_eq!(shown(&rig, cx), Some(first.id));
    }

    #[gpui::test]
    fn a_confirmed_answer_raises_no_notice(cx: &mut TestAppContext) {
        let first = ask(1, 1, "permission");
        let second = ask(2, 1, "question");
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![first.clone(), second.clone()],
        );
        cx.simulate_keystrokes("enter");

        let _ = rig.tell.send(Heard::Asks(vec![second.clone()]));
        let _ = rig.tell.send(Heard::Answered {
            ask: first.id,
            result: Ok(()),
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();

        let rail = rail(&rig, cx);
        assert_eq!(cx.update(|_, cx| rail.read(cx).notice()), None);
        assert_eq!(shown(&rig, cx), Some(second.id));
    }

    #[gpui::test]
    fn a_refusal_stays_with_its_ask_when_the_card_steps_away(cx: &mut TestAppContext) {
        let first = ask(1, 1, "permission");
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![first.clone(), ask(2, 1, "question")],
        );
        cx.simulate_keystrokes("enter");
        let _ = rig.tell.send(Heard::Answered {
            ask: first.id,
            result: Err(Refusal {
                why: "the run has ended".into(),
                unfinished: false,
            }),
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        let rail = rail(&rig, cx);

        cx.simulate_keystrokes("cmd-left down");
        assert_eq!(cx.update(|_, cx| rail.read(cx).said(cx)), None);
        cx.simulate_keystrokes("up");

        assert_eq!(shown(&rig, cx), Some(first.id));
        assert_eq!(
            cx.update(|_, cx| rail.read(cx).said(cx)).as_deref(),
            Some("the run has ended")
        );
    }

    #[gpui::test]
    fn a_long_text_scrolls_in_its_box_and_keeps_the_keys_in_the_rail(cx: &mut TestAppContext) {
        let long: Vec<String> = (1..=120).map(|n| format!("line {n}")).collect();
        let one = ask_with(1, 1, "permission", json!({"text": long.join("\n")}));
        let (_rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one]);

        let panel = cx.debug_bounds("panel-AskRail").expect("the rail is drawn");
        let text = cx.debug_bounds("ask-text").expect("the code box is drawn");
        let allow = cx
            .debug_bounds("ask-key-Allow")
            .expect("the keys are drawn");

        assert!(text.size.height <= px(pb_theme::SIZE_CODE_BOX));
        assert!(
            panel.contains(&allow.center()),
            "the keys stay in the rail: {allow:?} in {panel:?}"
        );
    }

    #[gpui::test]
    fn review_approve_and_changes(cx: &mut TestAppContext) {
        let one = ask(1, 1, "review");

        let approved = sent_after(cx, one.clone(), &["enter"]);
        let changes = sent_after(cx, one.clone(), &["\"rename it\"", "enter"]);

        assert_eq!(
            approved,
            Some(AskAnswer {
                review: Some(ReviewAnswer::Approve),
                ..base(one.id)
            })
        );
        assert_eq!(
            changes,
            Some(AskAnswer {
                review: Some(ReviewAnswer::Changes { fresh: false }),
                text: Some("rename it".into()),
                ..base(one.id)
            })
        );
    }

    #[gpui::test]
    fn answered_elsewhere_keeps_the_draft_with_a_notice(cx: &mut TestAppContext) {
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![ask(1, 1, "permission"), ask(2, 1, "question")],
        );
        let rail = rail(&rig, cx);
        rail.update_in(cx, |rail, window, cx| rail.focus_draft(window, cx));
        cx.simulate_input("not that one");

        let _ = rig.tell.send(Heard::Asks(vec![ask(2, 1, "question")]));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();

        assert_eq!(
            cx.update(|_, cx| rail.read(cx).notice()).as_deref(),
            Some("Answered elsewhere")
        );
        assert_eq!(cx.update(|_, cx| rail.read(cx).draft()), "not that one");
        cx.simulate_keystrokes("escape enter");
        assert_eq!(cx.update(|_, cx| rail.read(cx).notice()), None);
        assert_eq!(shown(&rig, cx), Some(ask(2, 1, "question").id));
        assert!(rig.answers.try_recv().is_err());
    }

    #[gpui::test]
    fn rerun_key_asks_to_confirm_first(cx: &mut TestAppContext) {
        let one = ask_with(1, 1, "next", json!({"steps": ["build", "qa"]}));
        let with = |action| AskAnswer {
            action: Some(action),
            ..base(one.id)
        };
        let confirming = buttons(&one, &Form::ConfirmRerun);
        assert!(
            confirming
                .iter()
                .any(|b| b.label == "Rerun?" && b.hint == "⏎" && b.filled),
            "{confirming:?}"
        );
        assert!(
            confirming
                .iter()
                .filter(|b| b.label != "Rerun?")
                .all(|b| b.press != Press::Enter && !b.filled),
            "only Rerun? answers ⏎: {confirming:?}"
        );

        assert_eq!(sent_after(cx, one.clone(), &["r"]), None);
        assert_eq!(
            sent_after(cx, one.clone(), &["r", "enter"]),
            Some(with(AnswerAction::Rerun { from_start: false }))
        );
        assert_eq!(
            sent_after(cx, one.clone(), &["r", "escape", "enter"]),
            Some(with(AnswerAction::Continue)),
            "⎋ cancels the rerun"
        );
        assert_eq!(
            sent_after(cx, one.clone(), &["r", "x", "enter"]),
            Some(with(AnswerAction::Continue)),
            "any other key cancels the rerun"
        );

        // A click on Rerun asks too; ⏎ sends it.
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one.clone()]);
        let rerun = cx.debug_bounds("ask-key-Rerun").expect("the Rerun button");
        cx.simulate_click(rerun.center(), gpui::Modifiers::none());
        assert!(
            rig.answers.try_recv().is_err(),
            "a click alone sends nothing"
        );
        assert!(
            cx.debug_bounds("ask-key-Rerun?").is_some(),
            "it asks Rerun?"
        );
        cx.simulate_keystrokes("enter");
        assert_eq!(
            rig.answers.try_recv().ok(),
            Some(with(AnswerAction::Rerun { from_start: false }))
        );
    }

    #[gpui::test]
    fn typing_in_the_draft_answers_only_with_enter(cx: &mut TestAppContext) {
        let one = ask_with(
            1,
            1,
            "question",
            json!({"choices": ["yes", "no"], "text": "Rename it?"}),
        );
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one.clone()]);
        let rail = rail(&rig, cx);
        rail.update_in(cx, |rail, window, cx| rail.focus_draft(window, cx));

        cx.simulate_keystrokes("1 r c");
        cx.simulate_keystrokes("escape");
        assert!(
            rig.answers.try_recv().is_err(),
            "keys in the input are text"
        );
        assert_eq!(cx.update(|_, cx| rail.read(cx).draft()), "1rc");

        // ⎋ gave the keys back to the card: tab goes into the input again.
        cx.simulate_keystrokes("tab enter");
        assert_eq!(
            rig.answers.try_recv().ok(),
            Some(AskAnswer {
                text: Some("1rc".into()),
                ..base(one.id)
            })
        );
    }

    #[gpui::test]
    fn escape_in_the_draft_does_not_deny(cx: &mut TestAppContext) {
        let one = ask(1, 1, "permission");
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one.clone()]);
        let rail = rail(&rig, cx);
        rail.update_in(cx, |rail, window, cx| rail.focus_draft(window, cx));
        cx.simulate_input("not there");

        cx.simulate_keystrokes("escape");
        assert!(rig.answers.try_recv().is_err());

        cx.simulate_keystrokes("escape");
        assert_eq!(
            rig.answers.try_recv().ok(),
            Some(AskAnswer {
                choice: Some("deny".into()),
                text: Some("not there".into()),
                ..base(one.id)
            })
        );
    }

    #[gpui::test]
    fn each_ask_keeps_its_own_draft(cx: &mut TestAppContext) {
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![ask(1, 1, "permission"), ask(2, 1, "review")],
        );
        let rail = rail(&rig, cx);
        rail.update_in(cx, |rail, window, cx| rail.focus_draft(window, cx));
        cx.simulate_input("first");
        cx.simulate_keystrokes("escape down tab");
        assert_eq!(cx.update(|_, cx| rail.read(cx).draft()), "");
        cx.simulate_input("second");

        cx.simulate_keystrokes("escape up");
        assert_eq!(cx.update(|_, cx| rail.read(cx).draft()), "first");
        cx.simulate_keystrokes("down");
        assert_eq!(cx.update(|_, cx| rail.read(cx).draft()), "second");
        cx.simulate_keystrokes("tab enter");
        assert_eq!(
            rig.answers.try_recv().ok(),
            Some(AskAnswer {
                review: Some(ReviewAnswer::Changes { fresh: false }),
                text: Some("second".into()),
                ..base(ask(2, 1, "review").id)
            }),
            "the input holds the shown ask's draft"
        );
    }

    #[gpui::test]
    fn keys_do_nothing_while_a_terminal_has_focus(cx: &mut TestAppContext) {
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![ask(1, 1, "permission")],
        );
        // The page, and with it the terminal, shows only for a picked patch.
        pick(&rig, 1, cx);
        cx.update(|window, cx| {
            let terminal = rig.shell.read(cx).terminal_focus.clone();
            window.focus(&terminal, cx);
        });

        cx.simulate_keystrokes("enter");

        assert!(rig.answers.try_recv().is_err());
    }

    #[gpui::test]
    fn cmd_left_goes_home(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "question")];
        let (rig, cx) = open(cx, vec![patch(1, "needs-you"), patch(2, "needs-you")], asks);
        pick(&rig, 1, cx);
        assert_eq!(position(&rig, cx), Some((1, 1)));

        cx.simulate_keystrokes("cmd-left");

        assert_eq!(position(&rig, cx), Some((1, 2)));
        let total = cx.update(|_, cx| rig.shell.read(cx).store.read(cx).open_total());
        assert_eq!(total, 2, "the Home row counts every open ask");
    }
}
