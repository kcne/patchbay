//! The right rail: the ask card over the queue, answering through `ask.answer`.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, Entity, EventEmitter,
    FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render,
    ScrollHandle, StatefulInteractiveElement, Styled, Task, Window, div, px,
};
use pb_proto::{
    AnswerAction, AskAnswer, AskId, AskKind, AskView, Cleanup, PatchId, PatchStatus, Resolution,
    ReviewAnswer, RunKey, StepId,
};
use pb_theme::Theme;

pub(crate) mod runs;

use crate::card::{Answering, CardHost, CardView, Returns, card};
use crate::components::{Key, Led, Tone, identity_color};
use crate::layer::age_text;
use crate::settings::{AskGroup, AsksSettings};
use crate::skin::{tokens, typeset};
use crate::store::{Step, Store, identity_mark};

/// What the rail asks the shell to do.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum RailEvent {
    /// Send this `ask.answer` to the daemon.
    Answer(AskAnswer),
    /// Show the queue of every patch.
    Home,
    /// Pick this step on the graph.
    PickStep(StepId),
    /// Open the review page on this run.
    Review(PatchId, RunKey),
    /// Show this patch.
    Open(PatchId),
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
    /// ⏎ typed in the draft box.
    DraftEnter,
    /// A digit, 1 to 9.
    Number(usize),
    Letter(char),
}

/// What a press does to the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Did {
    Send(AskAnswer),
    Open(Form),
    /// Open the review page on the ask's run.
    Review,
    /// The card stays and says why.
    Say(String),
    Nothing,
}

/// Why a review asked about on its Session tab can't be answered yet.
pub(crate) const AGENT_ANSWERING: &str =
    "The agent is answering. Approve and Changes wait for its next stop.";

/// A button on the card: its label, key hint and the press it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Button {
    pub label: String,
    pub hint: String,
    pub press: Press,
}

pub(crate) fn button(label: impl Into<String>, hint: impl Into<String>, press: Press) -> Button {
    Button {
        label: label.into(),
        hint: hint.into(),
        press,
    }
}

pub(crate) fn answer(ask: &AskView) -> AskAnswer {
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

/// The card's press a plain key stands for; modified keys stand for none.
pub(crate) fn key_press(keystroke: &gpui::Keystroke) -> Option<Press> {
    let modifiers = &keystroke.modifiers;
    if modifiers.platform || modifiers.control || modifiers.alt {
        return None;
    }
    match keystroke.key.as_str() {
        "enter" => Some(Press::Enter),
        "escape" => Some(Press::Escape),
        key => match key.chars().next() {
            Some(digit @ '1'..='9') if key.len() == 1 => {
                Some(Press::Number(usize::from(digit as u8 - b'0')))
            }
            Some(letter) if key.len() == 1 => Some(Press::Letter(letter)),
            _ => None,
        },
    }
}

/// Whether `ask` is the decision a phase's end asks for, which the review
/// page can show the work of.
pub(crate) fn ends_phase(ask: &AskView) -> bool {
    ask.kind == AskKind::Next
        && ask
            .why
            .as_deref()
            .is_some_and(|why| why.starts_with("ended("))
}

/// What `press` does on `ask`'s card with `form` open and `draft` typed.
pub(crate) fn pressed(ask: &AskView, form: &Form, press: Press, draft: &str) -> Did {
    let text = some_text(draft);
    match (ask.kind, form, press) {
        (AskKind::Permission, Form::Main, Press::Enter) => Did::Send(AskAnswer {
            choice: Some("allow".into()),
            ..answer(ask)
        }),
        (AskKind::Permission, Form::Main, Press::Letter('d') | Press::DraftEnter) => {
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
        (AskKind::Review, Form::Main, Press::Letter('o')) if ask.run.is_some() => Did::Review,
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
        (AskKind::Next, Form::Main, Press::Letter('r')) => {
            acting(ask, AnswerAction::Rerun { from_start: false }, text)
        }
        (AskKind::Next, Form::Main, Press::Letter('o')) if ends_phase(ask) && ask.run.is_some() => {
            Did::Review
        }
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

/// The buttons of `ask`'s card with `form` open; the first is the filled one.
pub(crate) fn buttons(ask: &AskView, form: &Form) -> Vec<Button> {
    match (ask.kind, form) {
        (AskKind::Permission, _) => vec![
            button("Allow", "⏎", Press::Enter),
            button("Deny", "d", Press::Letter('d')),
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
            button("Open review", "o", Press::Letter('o')),
        ],
        (AskKind::Next, Form::Main) => {
            let mut keys = vec![
                button("Continue", "⏎", Press::Enter),
                button("Rerun", "r", Press::Letter('r')),
                button("Go to step", "g", Press::Letter('g')),
                button("Follow up", "f", Press::Letter('f')),
                button("Close", "c", Press::Letter('c')),
            ];
            if ends_phase(ask) && ask.run.is_some() {
                keys.push(button("Open review", "o", Press::Letter('o')));
            }
            keys
        }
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

/// Whether the card has a draft box.
pub(crate) fn takes_text(ask: &AskView, form: &Form) -> bool {
    match ask.kind {
        AskKind::Permission | AskKind::Question | AskKind::Review => true,
        AskKind::Next => matches!(form, Form::Main | Form::FollowUp),
        _ => false,
    }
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
    draft_focus: FocusHandle,
    /// The ask the card is on; it stays put when an older ask arrives.
    at: Option<AskId>,
    /// A copy of that ask, for the notice if it leaves.
    shown: Option<AskView>,
    gone: Option<Gone>,
    /// Where the shown ask stands in the queue: the ask that comes up when
    /// it leaves takes its place.
    place: usize,
    pub(crate) form: Form,
    /// The patch this card is for, when not the picked one: `Some(None)` is
    /// every patch.
    pin: Option<Option<PatchId>>,
    /// Only the asks of this repo's patches.
    repo: Option<String>,
    settings: AsksSettings,
    /// The ask list's place.
    scroll: ScrollHandle,
    /// The name this card holds its draft and sends its answers under.
    holds: String,
    /// Its widget is not in the dock.
    removed: bool,
    /// The drafts and answers in flight, shared with the ask queue layer.
    answering: Entity<Answering>,
    /// The refusals this card has taken in.
    returns: Returns,
    /// The card's own hint, under the text.
    error: Option<String>,
    /// The tokens to paint with; the app's own theme when `None` (the gallery sets it).
    pub(crate) theme: Option<Theme>,
    /// The time the Runs section reads, in epoch seconds: `clock` read at the
    /// last tick.
    now: i64,
    /// Where `now` comes from: the wall clock, a fixed time in the gallery,
    /// the test executor's clock in tests.
    clock: Rc<dyn Fn() -> i64>,
    /// The timer that rereads `clock` each second; present only while a shown
    /// run is live or ask rows show their age.
    ticker: Option<Task<()>>,
}

pub(crate) fn epoch_second() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
}

impl EventEmitter<RailEvent> for AskRail {}

impl AskRail {
    pub fn new(store: Entity<Store>, cx: &mut Context<'_, Self>) -> Self {
        let answering = cx.new(|_| Answering::default());
        Self::with_answering(store, answering, "rail", cx)
    }

    /// A card whose drafts and answers in flight are `answering`'s, shared
    /// with another surface; `holds` is its name there.
    pub(crate) fn with_answering(
        store: Entity<Store>,
        answering: Entity<Answering>,
        holds: &str,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        cx.observe(&store, |rail, _, cx| rail.sync(cx)).detach();
        // Another surface answering or typing changes what this card shows.
        cx.observe(&answering, |rail, _, cx| rail.sync(cx)).detach();
        let mut rail = Self {
            store,
            focus: cx.focus_handle(),
            draft_focus: cx.focus_handle(),
            at: None,
            shown: None,
            gone: None,
            place: 0,
            form: Form::Main,
            pin: None,
            repo: None,
            settings: AsksSettings::default(),
            scroll: ScrollHandle::new(),
            holds: holds.to_string(),
            removed: false,
            returns: Returns::from_now(answering.read(cx)),
            answering,
            error: None,
            theme: None,
            now: epoch_second(),
            clock: Rc::new(epoch_second),
            ticker: None,
        };
        rail.sync(cx);
        rail
    }

    /// The drafts and answers in flight this card shares with the layer.
    pub(crate) fn answering(&self) -> Entity<Answering> {
        self.answering.clone()
    }

    /// The patch the card is about; none for every patch.
    pub(crate) fn filter(&self, cx: &App) -> Option<PatchId> {
        self.pin.unwrap_or_else(|| self.store.read(cx).pick)
    }

    pub(crate) fn set_pin(&mut self, pin: Option<Option<PatchId>>, cx: &mut Context<'_, Self>) {
        if self.pin != pin {
            self.pin = pin;
            self.sync(cx);
        }
    }

    /// The patch the Patch and Runs sections are about: the pinned one, else
    /// the picked one, whatever patches the ask list has.
    pub(crate) fn about(&self, cx: &App) -> Option<PatchId> {
        self.pin.flatten().or_else(|| self.store.read(cx).pick)
    }

    pub(crate) fn set_repo(&mut self, repo: Option<String>, cx: &mut Context<'_, Self>) {
        if self.repo != repo {
            self.repo = repo;
            self.sync(cx);
        }
    }

    pub(crate) fn set_settings(&mut self, settings: AsksSettings, cx: &mut Context<'_, Self>) {
        if self.settings != settings {
            self.settings = settings;
            self.sync(cx);
        }
    }

    /// The card's widget left the dock, or came back: a card nobody can bring
    /// up keeps no draft.
    pub(crate) fn set_removed(&mut self, removed: bool, cx: &mut Context<'_, Self>) {
        if self.removed != removed {
            self.removed = removed;
            self.sync(cx);
        }
    }

    /// The keys go to this card.
    pub(crate) fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx) || self.draft_focus.contains_focused(window, cx)
    }

    /// How many asks the list has.
    pub(crate) fn count(&self, cx: &App) -> usize {
        self.queue(cx).len()
    }

    /// Whether Esc does something in the card: it goes back a form, or closes
    /// the notice.
    pub(crate) fn takes_escape(&self) -> bool {
        self.form != Form::Main || self.gone.is_some()
    }

    /// The asks the card steps through: the filtered queue less the ones answered.
    fn queue(&self, cx: &App) -> Vec<AskView> {
        let store = self.store.read(cx);
        let answering = self.answering.read(cx);
        store
            .queue(self.filter(cx))
            .into_iter()
            .filter(|ask| !answering.is_sent(ask.id))
            .filter(|ask| self.lists(ask, store))
            .cloned()
            .collect()
    }

    /// Whether the repo and kind filters let `ask` through.
    fn lists(&self, ask: &AskView, store: &Store) -> bool {
        let in_repo = self.repo.as_ref().is_none_or(|repo| {
            store
                .patches
                .iter()
                .any(|patch| patch.id == ask.patch && &patch.repo == repo)
        });
        let shown = AskGroup::of(ask).is_none_or(|group| !self.settings.hidden.contains(&group));
        in_repo && shown
    }

    /// Brings the card in line with the store: finds the ask it is on, notices
    /// one that left, brings back a refused one.
    fn sync(&mut self, cx: &mut Context<'_, Self>) {
        self.now = (self.clock)();
        self.keep_clock(cx);
        let open: Vec<AskId> = self
            .store
            .read(cx)
            .queue(None)
            .iter()
            .map(|ask| ask.id)
            .collect();
        // The card's own ask keeps its draft: it may be leaving for the notice.
        let kept = self.gone.as_ref().map(|gone| gone.ask.id).or(self.at);
        let store = self.store.clone();
        let holds = self.holds.clone();
        let removed = self.removed;
        self.answering.update(cx, |answering, cx| {
            answering.hold(&holds, kept.filter(|_| !removed));
            store.update(cx, |store, _| answering.intake(store, &open));
            if answering.settle(store.read(cx)) {
                cx.notify();
            }
        });
        self.step_back(cx);
        let gone = self.gone.as_ref().map(|gone| gone.ask.id);
        if gone.is_some() {
            cx.notify();
            return;
        }
        if let Some(at) = self.at
            && (!open.contains(&at) || self.patch_left(cx))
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
        let lost = self.answering.read(cx).has_lost();
        if self
            .returns
            .wait(self.answering.read(cx), &queue, self.at, lost)
        {
            self.land(&queue);
            cx.notify();
            return;
        }
        if lost {
            // Another refused ask comes up when the notice is dismissed.
            self.raise_lost(cx);
            cx.notify();
            return;
        }
        match self
            .returns
            .take(self.answering.read(cx), &self.holds, self.at)
        {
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

    /// Leaves "Delete anyway" when the person backed out of it elsewhere.
    fn step_back(&mut self, cx: &App) {
        if let Some(at) = self.at {
            let answering = self.answering.read(cx);
            self.form = answering.allowed(&self.holds, at, self.form.clone());
        }
    }

    /// The person did something on the ask the card is on: see
    /// `Answering::turned_away`.
    fn turned_away(&self, cx: &mut Context<'_, Self>) {
        let Some(ask) = self.at else { return };
        self.answering.update(cx, |answering, cx| {
            if answering.turned_away(&self.holds, ask) {
                cx.notify();
            }
        });
    }

    /// The patch of the ask the card is on left the list, so the filter lost
    /// it: the pick went to another patch by itself, or the repo scope finds
    /// the patch no more. Its ask closes too, but can be heard later: without
    /// this, a note being typed would go on in the next patch's ask.
    fn patch_left(&self, cx: &App) -> bool {
        let Some(patch) = self.shown.as_ref().map(|ask| ask.patch) else {
            return false;
        };
        let patches = &self.store.read(cx).patches;
        let listed = patches.iter().find(|one| one.id == patch);
        let moved = self.filter(cx).is_some_and(|filter| filter != patch);
        (moved && listed.is_none_or(|one| one.status == PatchStatus::Closed))
            || (self.repo.is_some() && listed.is_none())
    }

    /// The settings the ask list draws by.
    #[cfg(test)]
    pub(crate) fn settings(&self) -> &AsksSettings {
        &self.settings
    }

    /// The asks listed, oldest first.
    #[cfg(test)]
    pub(crate) fn listed(&self, cx: &App) -> Vec<AskView> {
        self.queue(cx)
    }

    /// The rows of the Runs section of the picked patch, at the rail's clock.
    pub(crate) fn run_lines(&self, cx: &App) -> Vec<runs::RunLine> {
        let store = self.store.read(cx);
        self.about(cx)
            .and_then(|patch| store.view(patch))
            .map(|view| runs::run_lines(view, self.now))
            .unwrap_or_default()
    }

    /// The Patch section's facts of the picked patch.
    pub(crate) fn patch_facts(&self, cx: &App) -> Option<runs::PatchFacts> {
        let pick = self.about(cx)?;
        let store = self.store.read(cx);
        // The patch's own view is the freshest; the list row stands in until it arrives.
        let summary = match store.view(pick) {
            Some(view) => &view.summary,
            None => store.patches.iter().find(|patch| patch.id == pick)?,
        };
        Some(runs::patch_facts(summary))
    }

    /// Rereads the clock each second while a shown run is live, and stops
    /// when none is. Each tick reads the clock rather than counting, so ticks
    /// a throttled or sleeping app missed don't leave the time behind.
    fn keep_clock(&mut self, cx: &mut Context<'_, Self>) {
        let store = self.store.read(cx);
        let live = self
            .about(cx)
            .and_then(|patch| store.view(patch))
            .is_some_and(runs::has_live_clock);
        // A row's age moves on too.
        let ageing = self.settings.age && self.queue(cx).iter().any(|ask| Some(ask.id) != self.at);
        if !live && !ageing {
            self.ticker = None;
        } else if self.ticker.is_none() {
            self.now = (self.clock)();
            self.ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let ticked = this.update(cx, |rail, cx| {
                        rail.now = (rail.clock)();
                        cx.notify();
                    });
                    if ticked.is_err() {
                        return;
                    }
                }
            }));
        }
    }

    /// Swaps where the Runs section reads the time, and reads it at once.
    pub(crate) fn set_clock(&mut self, clock: Rc<dyn Fn() -> i64>, cx: &mut Context<'_, Self>) {
        self.now = clock();
        self.clock = clock;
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
        self.error.clone().or_else(|| {
            self.answering
                .read(cx)
                .refusal(id)
                .map(|refusal| refusal.why.clone())
                .or_else(|| {
                    self.returns
                        .said(self.answering.read(cx), self.store.read(cx))
                })
        })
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
            .map(|id| self.answering.read(cx).draft(id))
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
    pub(crate) fn draft(&self, cx: &App) -> String {
        self.gone
            .as_ref()
            .map(|gone| gone.ask.id)
            .or(self.at)
            .map(|id| self.answering.read(cx).draft(id))
            .unwrap_or_default()
    }

    /// What the card says when the filtered queue is empty: the asks its
    /// settings hide, and those of the patches it isn't about. None when
    /// nothing asks anywhere.
    pub(crate) fn empty_hint(&self, cx: &App) -> Option<String> {
        if !self.queue(cx).is_empty() || self.gone.is_some() {
            return None;
        }
        let filter = self.filter(cx);
        let answering = self.answering.read(cx);
        let (here, elsewhere): (Vec<_>, Vec<_>) = self
            .store
            .read(cx)
            .queue(None)
            .into_iter()
            .filter(|ask| !answering.is_sent(ask.id))
            .partition(|ask| filter.is_none_or(|patch| ask.patch == patch));
        // Nothing is listed, so every open ask here is a hidden one.
        let here = match here.len() {
            0 if filter.is_none() => return None,
            0 => "Nothing asking here".to_string(),
            1 => "1 ask hidden by this widget's settings".to_string(),
            hidden => format!("{hidden} asks hidden by this widget's settings"),
        };
        Some(match elsewhere.len() {
            0 => here,
            1 => format!("{here} · 1 in another patch →"),
            other => format!("{here} · {other} in other patches →"),
        })
    }

    /// Moves the keyboard focus into the draft box, if the card has one.
    pub(crate) fn focus_draft(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.has_draft_box() {
            self.returns.typing = true;
            window.focus(&self.draft_focus, cx);
        }
    }

    /// The ask on the card: the one its notice is about, if it has one.
    fn on_card(&self) -> Option<&AskView> {
        let gone = self.gone.as_ref().map(|gone| &gone.ask);
        gone.or(self.shown.as_ref())
    }

    fn has_draft_box(&self) -> bool {
        self.on_card()
            .is_some_and(|ask| takes_text(ask, &self.form))
    }

    /// After the person's own key in the draft box: the card takes the keys
    /// if the box went away. Only then: when it goes by itself, a key typed
    /// for the note must not answer anything.
    pub(crate) fn keep_keys(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.draft_focus.is_focused(window) && !self.has_draft_box() {
            self.focus_card(window, cx);
        }
    }

    /// ↑ / ↓ on the keyboard.
    pub(crate) fn step_key(&mut self, step: Step, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.step(step, cx);
        self.keep_keys(window, cx);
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
        self.go_to(&queue, to, cx);
    }

    /// Puts the card on the ask at `to`, by the person's own action.
    fn go_to(&mut self, queue: &[AskView], to: usize, cx: &mut Context<'_, Self>) {
        let Some(ask) = queue.get(to) else { return };
        let left = self.at != Some(ask.id);
        if left {
            self.turned_away(cx);
        }
        self.move_to(Some(ask.id), cx);
        self.land(queue);
        self.scroll.scroll_to_item(to);
        if left && self.returns.leave() {
            self.sync(cx);
        }
    }

    /// The person picked `patch`: a card that lists every patch goes to that
    /// patch's first ask, unless it is on one of its asks already or a note is
    /// being typed.
    pub(crate) fn turn_to(&mut self, patch: PatchId, window: &Window, cx: &mut Context<'_, Self>) {
        let there = self.shown.as_ref().is_some_and(|ask| ask.patch == patch);
        if self.pin != Some(None)
            || there
            || self.gone.is_some()
            || self.draft_focus.is_focused(window)
        {
            return;
        }
        let queue = self.queue(cx);
        if let Some(to) = queue.iter().position(|ask| ask.patch == patch) {
            self.go_to(&queue, to, cx);
        }
    }

    /// Whether the keys go to the card itself, not its draft box, while its ask
    /// is another patch's than `patch`.
    pub(crate) fn keyed_elsewhere(&self, patch: PatchId, window: &Window) -> bool {
        let there = self.on_card().is_some_and(|ask| ask.patch == patch);
        self.focus.is_focused(window) && !there
    }

    /// Whether a bare key may act on the card. One without the focus takes no
    /// key while another patch than its ask's is picked: the person is looking
    /// at that patch. A notice only gets dismissed.
    fn takes_keys(&self, window: &Window, cx: &App) -> bool {
        let pick = self.store.read(cx).pick;
        let elsewhere = self
            .shown
            .as_ref()
            .is_some_and(|ask| pick.is_some_and(|pick| pick != ask.patch));
        self.gone.is_some() || !elsewhere || self.has_focus(window, cx)
    }

    /// A click on a row: the card opens on its ask.
    fn select(&mut self, id: AskId, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.gone.is_some() {
            return;
        }
        let queue = self.queue(cx);
        if let Some(to) = queue.iter().position(|ask| ask.id == id) {
            self.go_to(&queue, to, cx);
            self.focus_card(window, cx);
        }
    }

    /// An answer picked on a row: the card stays where it is, and the patch
    /// is not opened.
    fn quick(&mut self, id: AskId, press: Press, cx: &mut Context<'_, Self>) {
        let Some(ask) = self.queue(cx).into_iter().find(|ask| ask.id == id) else {
            return;
        };
        self.answering.update(cx, |answering, cx| {
            if answering.turned_away(&self.holds, id) {
                cx.notify();
            }
        });
        let draft = self.answering.read(cx).draft(id);
        match pressed(&ask, &Form::Main, press, &draft) {
            Did::Send(_) if self.answering.read(cx).agent_answering(id) => {
                self.error = Some(AGENT_ANSWERING.into());
            }
            Did::Send(answer) => {
                self.answering.update(cx, |answering, cx| {
                    answering.send(&self.holds, &ask, &answer);
                    cx.notify();
                });
                cx.emit(RailEvent::Answer(answer));
                self.sync(cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// What comes up after the ask that stood at `place` in the queue: the
    /// next one of `patch`, if given and it asks, else the one at `place` now,
    /// or the last one.
    fn take_place(&mut self, place: usize, patch: Option<PatchId>, cx: &mut Context<'_, Self>) {
        let queue = self.queue(cx);
        let after = queue.iter().skip(place).chain(&queue);
        let next = patch
            .and_then(|patch| after.into_iter().find(|ask| ask.patch == patch))
            .or(queue.get(place))
            .or(queue.last());
        self.move_to(next.map(|ask| ask.id), cx);
        self.land(&queue);
    }

    fn dismiss(&mut self, patch: Option<PatchId>, cx: &mut Context<'_, Self>) {
        let Some(gone) = self.gone.take() else { return };
        self.at = None;
        self.form = Form::Main;
        self.place = gone.place;
        if self.raise_lost(cx) {
            return;
        }
        self.take_place(gone.place, patch, cx);
        self.returns.dismissed();
        self.sync(cx);
    }

    /// Puts up the notice for the next refused ask that closed meanwhile.
    fn raise_lost(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let Some(ask) = self
            .answering
            .update(cx, |answering, _| answering.pop_lost())
        else {
            return false;
        };
        // The notice still offers the refused text to copy.
        if !self.removed {
            self.answering
                .update(cx, |answering, _| answering.hold(&self.holds, Some(ask.id)));
        }
        self.gone = Some(Gone {
            ask,
            notice: "Answered elsewhere".into(),
            place: self.place,
        });
        true
    }

    /// A key or click on a button: does what the card says it does.
    pub(crate) fn press(&mut self, press: Press, cx: &mut Context<'_, Self>) {
        self.press_for(None, press, cx);
    }

    /// `press`, with the card going on to the next ask of `patch` if it has one.
    fn press_for(&mut self, patch: Option<PatchId>, press: Press, cx: &mut Context<'_, Self>) {
        if self.gone.is_some() {
            if matches!(press, Press::Enter | Press::Escape) {
                self.dismiss(patch, cx);
            }
            return;
        }
        let Some(ask) = self.shown.clone() else {
            return;
        };
        self.turned_away(cx);
        let draft = self.answering.read(cx).draft(ask.id);
        match pressed(&ask, &self.form, press, &draft) {
            // Asked about on the review page: the agent is still changing the work.
            Did::Send(_) if self.answering.read(cx).agent_answering(ask.id) => {
                self.error = Some(AGENT_ANSWERING.into());
            }
            Did::Send(answer) => {
                // The answer leaves the queue at once; a refusal brings it back.
                self.answering.update(cx, |answering, cx| {
                    answering.send(&self.holds, &ask, &answer);
                    cx.notify();
                });
                cx.emit(RailEvent::Answer(answer));
                self.take_place(self.place, patch, cx);
                if self.returns.leave() {
                    self.sync(cx);
                }
            }
            Did::Open(form) => {
                self.form = form;
                self.error = None;
            }
            Did::Review => {
                if let Some(run) = ask.run {
                    cx.emit(RailEvent::Review(ask.patch, run));
                }
            }
            Did::Say(hint) => self.error = Some(hint),
            Did::Nothing => {}
        }
        cx.notify();
    }

    /// Keys typed while no text box has focus.
    pub(crate) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.platform && keystroke.key == "c" {
            self.copy_draft(cx);
            return;
        }
        if keystroke.modifiers.platform || keystroke.modifiers.control || keystroke.modifiers.alt {
            return;
        }
        if keystroke.key == "tab" {
            self.focus_draft(window, cx);
            return;
        }
        // A key held down answers once, not the ask that comes up next too.
        let Some(press) = key_press(keystroke).filter(|_| !event.is_held) else {
            return;
        };
        // Without the focus the card serves the picked patch, not the queue.
        let pick = self.store.read(cx).pick;
        let patch = pick.filter(|_| !self.has_focus(window, cx));
        if self.takes_keys(window, cx) {
            self.press_for(patch, press, cx);
        } else if let Some(patch) = patch {
            // Shows that patch's ask, and leaves the answer to the next press.
            self.turn_to(patch, window, cx);
        }
    }

    /// Changes `ask`'s draft, for every surface that shows it.
    fn type_into(
        &mut self,
        ask: AskId,
        cx: &mut Context<'_, Self>,
        edit: impl FnOnce(&mut String),
    ) {
        self.answering.update(cx, |answering, cx| {
            edit(answering.draft_mut(ask));
            cx.notify();
        });
        cx.notify();
    }

    /// Keys typed in the draft box.
    fn draft_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        cx.stop_propagation();
        let Some(id) = self.shown(cx) else { return };
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "enter" if event.is_held => {}
            "enter" => {
                self.press(Press::DraftEnter, cx);
                self.keep_keys(window, cx);
            }
            "escape" => self.focus_card(window, cx),
            "backspace" => {
                self.type_into(id, cx, |draft| {
                    draft.pop();
                });
            }
            "c" if keystroke.modifiers.platform => self.copy_draft(cx),
            "v" if keystroke.modifiers.platform => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.type_into(id, cx, |draft| draft.push_str(&text));
                }
            }
            _ => {
                let typed = !keystroke.modifiers.platform && !keystroke.modifiers.control;
                if let (true, Some(text)) = (typed, &keystroke.key_char) {
                    self.type_into(id, cx, |draft| draft.push_str(text));
                }
            }
        }
    }
}

impl Focusable for AskRail {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AskRail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.returns.typing = self.draft_focus.is_focused(window);
        let theme = self.theme.clone().unwrap_or_else(|| tokens(cx));
        let card = if let Some(gone) = &self.gone {
            Some(self.card(&gone.ask, Some(&gone.notice), &theme, window, cx))
        } else {
            let ask = self.shown.clone();
            ask.map(|ask| self.card(&ask, None, &theme, window, cx))
        };
        let body = self.list(card, &theme, cx);
        div()
            .id("ask-rail")
            .key_context("AskRail")
            .track_focus(&self.focus)
            .size_full()
            .child(body)
    }
}

impl AskRail {
    /// Every listed ask in order, the card's own as the card, the rest as
    /// rows; the picked patch's Patch and Runs sections after them.
    fn list(
        &self,
        card: Option<AnyElement>,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let queue = self.queue(cx);
        let held = self.shown(cx);
        let sections = self.sections(theme, cx);
        // Where the card goes: its ask's place, or where the gone one stood.
        let here = queue
            .iter()
            .position(|ask| Some(ask.id) == held)
            .unwrap_or(self.place);
        let mut rows: Vec<AnyElement> = queue
            .iter()
            .enumerate()
            .filter(|(_, ask)| Some(ask.id) != held)
            .map(|(at, ask)| self.row(at, ask, theme, cx))
            .collect();
        match card {
            Some(card) => {
                let card = div().flex_none().child(card).into_any_element();
                rows.insert(here.min(rows.len()), card);
            }
            None if rows.is_empty() => {
                let empty = self.empty(theme, cx);
                // Alone, the hint has the whole widget.
                let hint = match sections {
                    Some(_) => div().flex_none().h(px(pb_theme::SIZE_CODE_BOX)),
                    None => div().flex_1().min_h_0(),
                };
                rows.push(hint.child(empty).into_any_element());
            }
            None => {}
        }
        div()
            .id("asks-list")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(rows)
            .children(sections)
            .into_any_element()
    }

    /// One ask that isn't the card's: a card of its own, or one line.
    fn row(
        &self,
        at: usize,
        ask: &AskView,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let settings = &self.settings;
        let id = ask.id;
        let name = settings.title.then(|| {
            let store = self.store.read(cx);
            store
                .patches
                .iter()
                .find(|one| one.id == ask.patch)
                .map(crate::tree::name)
        });
        let name = name.flatten();
        // One line has no room for both: the patch says more than the kind,
        // which the answers beside it show.
        let kind = (!settings.one_line || name.is_none()).then(|| {
            typeset(div(), pb_theme::SMALL)
                .flex_none()
                .text_color(theme.text_2)
                .child(ask.kind.to_string())
        });
        let meta = |text: String| {
            typeset(div(), pb_theme::MONO_XS)
                .flex_none()
                .text_color(theme.text_3)
                .child(text)
        };
        let head = div()
            .flex()
            .items_center()
            .gap(px(pb_theme::SPACE_2))
            .min_w_0()
            .child(Led::new(Tone::NeedsYou).theme(theme.clone()))
            .children(kind)
            .children(name.map(|name| {
                typeset(div(), pb_theme::SMALL_STRONG)
                    .min_w_0()
                    .truncate()
                    .text_color(theme.text_1)
                    .child(name)
            }))
            .child(div().flex_1())
            .children(
                ask.run
                    .as_ref()
                    .filter(|_| settings.run)
                    .map(|run| meta(run.to_string())),
            )
            .children(
                settings
                    .age
                    .then(|| meta(age_text(self.now, ask.opened.as_second()))),
            );
        let text = ask
            .text
            .clone()
            .or_else(|| ask.why.clone())
            .filter(|_| settings.text)
            .map(|text| {
                typeset(div(), pb_theme::MONO_XS)
                    .min_w_0()
                    .truncate()
                    .text_color(theme.text_1)
                    .child(text)
            });
        let keys = settings.quick.then(|| self.row_keys(at, ask, theme, cx));
        let hover = theme.bg_hover;
        let row = div()
            .id(("asks-row", at))
            .debug_selector(|| format!("asks-row-{at}"))
            .flex_none()
            .min_w_0()
            .flex()
            .gap(px(pb_theme::SPACE_2))
            .px(px(pb_theme::SPACE_3))
            .py(px(pb_theme::SPACE_2))
            .border_b_1()
            .border_color(theme.line)
            .cursor_pointer()
            .hover(move |row| row.bg(hover))
            .on_click(cx.listener(move |rail, _: &ClickEvent, window, cx| {
                rail.select(id, window, cx);
            }));
        if settings.one_line {
            // What the line has no room for is cut, never drawn over the keys.
            row.items_center()
                .child(head.flex_1().overflow_hidden())
                .children(text.map(|text| text.flex_1()))
                .children(keys)
        } else {
            row.flex_col().child(head).children(text).children(keys)
        }
        .into_any_element()
    }

    /// The answers a row takes without opening anything, and Open.
    fn row_keys(
        &self,
        at: usize,
        ask: &AskView,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let quick: &[(&'static str, Press)] = match ask.kind {
            AskKind::Permission => &[("Allow", Press::Enter), ("Deny", Press::Letter('d'))],
            AskKind::Next => &[("Continue", Press::Enter), ("Rerun", Press::Letter('r'))],
            _ => &[],
        };
        let (id, patch) = (ask.id, ask.patch);
        let review = ask.run.clone().filter(|_| ask.kind == AskKind::Review);
        let open = if review.is_some() {
            "Open review"
        } else {
            "Open"
        };
        let compact = self.settings.one_line;
        let key = |label: &'static str| {
            let face = if compact {
                typeset(div(), pb_theme::SMALL_STRONG)
                    .text_color(theme.text_1)
                    .child(label)
            } else {
                div().child(Key::new(label).theme(theme.clone()))
            };
            face.id((label, at))
                .debug_selector(move || format!("asks-row-{at}-{label}"))
        };
        let mut keys = div().flex().flex_none().gap(px(pb_theme::SPACE_2));
        for &(label, press) in quick {
            keys = keys.child(key(label).on_click(cx.listener(
                move |rail, _: &ClickEvent, _, cx| {
                    // The row's own click would open the card on it.
                    cx.stop_propagation();
                    rail.quick(id, press, cx);
                },
            )));
        }
        // One line has room for the answers only.
        if compact && !quick.is_empty() {
            return keys.into_any_element();
        }
        keys.child(
            key(open).on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                cx.emit(match &review {
                    Some(run) => RailEvent::Review(patch, run.clone()),
                    None => RailEvent::Open(patch),
                });
            })),
        )
        .into_any_element()
    }

    /// The Patch and Runs sections of the picked patch, under the card.
    fn sections(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let facts = self.patch_facts(cx)?;
        let lines = self.run_lines(cx);
        Some(
            div()
                .id("rail-sections")
                .flex_none()
                .border_t_1()
                .border_color(theme.line)
                .child(runs::patch_section(&facts, theme))
                .child(runs::runs_section(self.about(cx), &lines, theme, cx))
                .into_any_element(),
        )
    }

    fn empty(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let base = typeset(div(), pb_theme::SMALL)
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(theme.text_3);
        match self.empty_hint(cx) {
            // Every patch is listed already: Home has nothing more to show.
            Some(hint) if self.filter(cx).is_none() => base
                .debug_selector(|| "ask-hidden".to_string())
                .child(hint)
                .into_any_element(),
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
        theme: &Theme,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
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
        let draft = self.answering.read(cx).draft(ask.id);
        let view = CardView {
            prefix: "ask",
            ask,
            form: &self.form,
            notice: notice.map(String::as_str),
            said: self.said(cx),
            draft: &draft,
            draft_focus: &self.draft_focus,
            patch,
            head: Some(self.position(cx)),
        };
        card(view, theme, window, cx)
    }
}

impl CardHost for AskRail {
    fn press(&mut self, press: Press, cx: &mut Context<'_, Self>) {
        AskRail::press(self, press, cx);
    }

    fn draft_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        AskRail::draft_key(self, event, window, cx);
    }

    fn step(&mut self, step: Step, cx: &mut Context<'_, Self>) {
        AskRail::step(self, step, cx);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::mpsc::{self, Receiver, Sender};

    use gpui::px;
    use gpui::{TestAppContext, VisualTestContext};
    use pb_proto::{
        AnswerAction, AskView, Cleanup, PatchSummary, Resolution, ReviewAnswer, StepId,
    };
    use serde_json::json;

    use super::*;
    use crate::shell::{Shell, bind_keys};
    use crate::store::tests::{ask, ask_with, patch};
    use crate::store::{Heard, Refusal};

    pub(crate) struct Rig {
        pub(crate) shell: Entity<Shell>,
        pub(crate) answers: Receiver<AskAnswer>,
        pub(crate) reviews: Receiver<crate::review::ReviewCall>,
        pub(crate) terminals: Receiver<crate::session::TerminalCall>,
        pub(crate) tell: Sender<Heard>,
    }

    pub(crate) fn open(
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
        let (review, reviews) = mpsc::channel();
        let (terminal, terminals) = mpsc::channel();
        let (shell, cx) = cx.add_window_view(|window, cx| {
            let mut shell = Shell::open_in(window, cx, heard, None);
            shell.answers = Some(answer);
            shell.reviews = Some(review);
            shell.terminals = Some(terminal);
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
                reviews,
                terminals,
                tell,
            },
            cx,
        )
    }

    pub(crate) fn rail(rig: &Rig, cx: &VisualTestContext) -> Entity<AskRail> {
        cx.read_entity(&rig.shell, |shell, _| shell.rail.clone())
    }

    fn position(rig: &Rig, cx: &mut VisualTestContext) -> Option<(usize, usize)> {
        let rail = rail(rig, cx);
        cx.update(|_, cx| rail.read(cx).position(cx))
    }

    pub(crate) fn shown(rig: &Rig, cx: &mut VisualTestContext) -> Option<AskId> {
        let rail = rail(rig, cx);
        cx.update(|_, cx| rail.read(cx).shown(cx))
    }

    /// Scopes the rail to the picked patch; it lists every patch by default.
    pub(crate) fn follow_pick(rig: &Rig, cx: &mut VisualTestContext) {
        rig.shell.update(cx, |shell, cx| {
            shell.set_scope("rail", crate::layout::Scope::Selected, cx);
        });
        cx.run_until_parked();
    }

    pub(crate) fn pick(rig: &Rig, n: u8, cx: &mut VisualTestContext) {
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

    pub(crate) fn base(id: AskId) -> AskAnswer {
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

        follow_pick(&rig, cx);
        pick(&rig, 2, cx);

        assert_eq!(position(&rig, cx), Some((1, 1)));
        assert_eq!(shown(&rig, cx), Some(ask(3, 2, "next").id));
    }

    #[gpui::test]
    fn an_empty_patch_points_home_with_the_other_count(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 1, "question")];
        let (rig, cx) = open(cx, vec![patch(1, "needs-you"), patch(2, "running")], asks);

        follow_pick(&rig, cx);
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

        let bare = sent_after(cx, one.clone(), &["d"]);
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
            sent_after(cx, one.clone(), &["r"]),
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

        cx.simulate_keystrokes("cmd-c");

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

    /// The daemon refuses the answer to `ask`.
    pub(crate) fn refuse(rig: &Rig, ask: AskId, unfinished: bool, cx: &mut VisualTestContext) {
        let _ = rig.tell.send(Heard::Answered {
            ask,
            result: Err(Refusal {
                why: "the run has ended".into(),
                unfinished,
            }),
        });
        settle(cx);
    }

    fn settle(cx: &mut VisualTestContext) {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
    }

    /// ⏎ still down from the press before.
    pub(crate) fn hold_enter(cx: &mut VisualTestContext) {
        cx.simulate_event(KeyDownEvent {
            keystroke: gpui::Keystroke::parse("enter").expect("a key"),
            is_held: true,
            prefer_character_input: false,
        });
        cx.run_until_parked();
    }

    pub(crate) fn noted(id: AskId, note: &str) -> AskAnswer {
        AskAnswer {
            choice: Some("deny".into()),
            text: Some(note.into()),
            ..base(id)
        }
    }

    fn said(rig: &Rig, cx: &mut VisualTestContext) -> Option<String> {
        let rail = rail(rig, cx);
        cx.update(|_, cx| rail.read(cx).said(cx))
    }

    fn two_patches<'a>(
        cx: &'a mut TestAppContext,
        asks: &[AskView],
    ) -> (Rig, &'a mut VisualTestContext) {
        let patches = vec![patch(1, "needs-you"), patch(2, "needs-you")];
        open(cx, patches, asks.to_vec())
    }

    #[gpui::test]
    fn a_refusal_waits_until_the_note_being_typed_is_sent(cx: &mut TestAppContext) {
        let asks = [ask(1, 1, "permission"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, &asks);
        cx.simulate_keystrokes("d tab n o");
        assert_eq!(rig.answers.try_iter().count(), 1);

        refuse(&rig, asks[0].id, false, cx);

        assert_eq!(shown(&rig, cx), Some(asks[1].id));
        assert_eq!(
            said(&rig, cx).as_deref(),
            Some("Your answer to patch-1 was refused. It comes up after this ask.")
        );
        cx.simulate_keystrokes("t enter");
        let sent: Vec<_> = rig.answers.try_iter().collect();
        assert_eq!(sent, [noted(asks[1].id, "not")]);
        assert_eq!(shown(&rig, cx), Some(asks[0].id));
        assert_eq!(said(&rig, cx).as_deref(), Some("the run has ended"));
    }

    #[gpui::test]
    fn a_note_sent_with_another_key_after_a_refusal_goes_to_its_ask(cx: &mut TestAppContext) {
        let asks = [ask(1, 1, "next"), ask(2, 2, "next")];
        let (rig, cx) = two_patches(cx, &asks);
        cx.simulate_keystrokes("enter tab n o");
        assert_eq!(rig.answers.try_iter().count(), 1);

        refuse(&rig, asks[0].id, false, cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.simulate_keystrokes("r");

        let sent: Vec<_> = rig
            .answers
            .try_iter()
            .map(|one| (one.ask, one.text))
            .collect();
        assert_eq!(sent, [(asks[1].id, Some("no".to_string()))]);
    }

    #[gpui::test]
    fn a_refused_delete_is_not_confirmed_from_a_note(cx: &mut TestAppContext) {
        let asks = [ask(1, 1, "next"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, &asks);
        cx.simulate_keystrokes("c 3 enter tab n o");
        assert_eq!(rig.answers.try_iter().count(), 1);

        refuse(&rig, asks[0].id, true, cx);
        cx.simulate_keystrokes("t enter");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");

        let sent: Vec<_> = rig.answers.try_iter().collect();
        assert_eq!(sent, [noted(asks[1].id, "not")]);
        assert_eq!(shown(&rig, cx), Some(asks[0].id));
        assert!(cx.debug_bounds("ask-key-Delete anyway").is_none());
        cx.simulate_keystrokes("3 enter");
        let again: Vec<_> = rig.answers.try_iter().collect();
        assert_eq!(again.len(), 1, "the keys work on the card");
        assert!(!again[0].confirm);
    }

    #[gpui::test]
    fn a_waiting_refusal_comes_up_on_a_step_away(cx: &mut TestAppContext) {
        let asks = [
            ask(1, 1, "permission"),
            ask(2, 2, "permission"),
            ask(3, 2, "permission"),
        ];
        let (rig, cx) = two_patches(cx, &asks);
        cx.simulate_keystrokes("d tab n o");
        refuse(&rig, asks[0].id, false, cx);

        cx.simulate_keystrokes("down");

        assert_eq!(shown(&rig, cx), Some(asks[0].id));
    }

    #[gpui::test]
    fn a_refusal_for_a_closed_ask_waits_for_the_note_too(cx: &mut TestAppContext) {
        let asks = [ask(1, 1, "permission"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, &asks);
        cx.simulate_keystrokes("d tab n o");
        assert_eq!(rig.answers.try_iter().count(), 1);

        let _ = rig.tell.send(Heard::Asks(vec![asks[1].clone()]));
        refuse(&rig, asks[0].id, false, cx);
        cx.simulate_keystrokes("t enter");

        let sent: Vec<_> = rig.answers.try_iter().collect();
        assert_eq!(sent, [noted(asks[1].id, "not")]);
        let rail = rail(&rig, cx);
        assert_eq!(
            cx.update(|_, cx| rail.read(cx).notice()).as_deref(),
            Some("Answered elsewhere")
        );
        assert_eq!(shown(&rig, cx), Some(asks[0].id));
    }

    #[gpui::test]
    fn a_refusal_heard_during_a_notice_comes_up_after_it(cx: &mut TestAppContext) {
        let asks = [
            ask(1, 1, "next"),
            ask(2, 2, "permission"),
            ask(3, 2, "permission"),
        ];
        let (rig, cx) = two_patches(cx, &asks);
        cx.simulate_keystrokes("c 3 enter");
        assert_eq!(rig.answers.try_iter().count(), 1);
        let left = vec![asks[0].clone(), asks[2].clone()];
        let _ = rig.tell.send(Heard::Asks(left));
        settle(cx);
        refuse(&rig, asks[0].id, true, cx);
        assert_eq!(shown(&rig, cx), Some(asks[1].id), "the notice stays");

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(shown(&rig, cx), Some(asks[0].id));
        cx.simulate_keystrokes("enter");

        assert_eq!(rig.answers.try_iter().count(), 0);
    }

    #[gpui::test]
    fn the_arrows_go_on_from_the_draft_box_past_an_ask_without_one(cx: &mut TestAppContext) {
        let asks = [
            ask(1, 1, "permission"),
            ask(2, 1, "limit"),
            ask(3, 2, "permission"),
        ];
        let (rig, cx) = two_patches(cx, &asks);

        cx.simulate_keystrokes("tab down");
        cx.run_until_parked();
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(shown(&rig, cx), Some(asks[2].id));

        cx.simulate_keystrokes("tab up");
        cx.run_until_parked();
        cx.simulate_keystrokes("up");
        assert_eq!(shown(&rig, cx), Some(asks[0].id));
    }

    #[gpui::test]
    fn tab_on_an_ask_without_a_draft_box_keeps_the_keys(cx: &mut TestAppContext) {
        let asks = [ask(1, 1, "limit"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, &asks);

        cx.simulate_keystrokes("cmd-left tab");
        cx.run_until_parked();
        cx.simulate_keystrokes("down d");

        let sent: Vec<_> = rig.answers.try_iter().map(|one| one.ask).collect();
        assert_eq!(sent, [asks[1].id]);
    }

    #[gpui::test]
    fn a_held_enter_answers_one_ask(cx: &mut TestAppContext) {
        let asks = [ask(1, 1, "permission"), ask(2, 2, "permission")];
        for keys in ["enter", "tab n o enter"] {
            let (rig, cx) = two_patches(cx, &asks);
            cx.simulate_keystrokes(keys);
            hold_enter(cx);
            assert_eq!(rig.answers.try_iter().count(), 1, "{keys}");
        }
    }

    #[gpui::test]
    fn a_long_text_scrolls_in_its_box_and_keeps_the_keys_in_the_rail(cx: &mut TestAppContext) {
        let long: Vec<String> = (1..=120).map(|n| format!("line {n}")).collect();
        let one = ask_with(1, 1, "permission", json!({"text": long.join("\n")}));
        let (_rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one]);

        let panel = cx.debug_bounds("widget-rail").expect("the rail is drawn");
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
        assert_eq!(cx.update(|_, cx| rail.read(cx).draft(cx)), "not that one");
        cx.simulate_keystrokes("escape enter");
        assert_eq!(cx.update(|_, cx| rail.read(cx).notice()), None);
        assert_eq!(shown(&rig, cx), Some(ask(2, 1, "question").id));
        assert!(rig.answers.try_recv().is_err());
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
        follow_pick(&rig, cx);
        pick(&rig, 1, cx);
        assert_eq!(position(&rig, cx), Some((1, 1)));

        cx.simulate_keystrokes("cmd-left");

        assert_eq!(position(&rig, cx), Some((1, 2)));
        let total = cx.update(|_, cx| rig.shell.read(cx).store.read(cx).open_total());
        assert_eq!(total, 2, "the Home row counts every open ask");
    }

    fn at(second: i64) -> String {
        format!(
            "1970-01-01T{:02}:{:02}:{:02}Z",
            second / 3600,
            second / 60 % 60,
            second % 60
        )
    }

    /// A run of step `step` as the daemon sends it.
    fn run(key: &str, state: &str, started: Option<i64>, ended: Option<i64>) -> serde_json::Value {
        let outcome = (state == "done").then_some("success");
        json!({
            "key": key, "state": state, "outcome": outcome, "runs_used": 1,
            "terminal": null, "handoff": false,
            "started": started.map(at), "ended": ended.map(at),
        })
    }

    /// Patch 1's view: a workflow of `impl` and `qa` with these runs, and the
    /// facts the Patch section shows.
    fn send_view(
        rig: &Rig,
        cx: &mut VisualTestContext,
        impl_runs: Vec<serde_json::Value>,
        qa_runs: Vec<serde_json::Value>,
    ) {
        let mut summary = serde_json::to_value(patch(1, "running")).expect("json");
        summary["workdir"] = json!("/w/fix-login");
        summary["branch"] = json!("pb/fix-login");
        summary["brief"] = json!("Fix the login redirect\nmore");
        let view = json!({
            "summary": summary,
            "steps": [
                {"id": "impl", "kind": "agent", "max_runs": 3, "runs": impl_runs},
                {"id": "qa", "kind": "agent", "max_runs": 3, "runs": qa_runs},
            ],
            "edges_taken": [],
            "graph": {"edges": [{"id": 0, "from": "impl", "to": "qa", "on": null}]},
            "asks": [],
        });
        let view = serde_json::from_value(view).expect("a patch view");
        let _ = rig.tell.send(Heard::Patch(Box::new(view)));
        // The shell polls its channel every 50 ms.
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
    }

    /// Sets the rail's clock to `second`, moving on with the test executor's clock.
    fn set_now(rig: &Rig, second: i64, cx: &mut VisualTestContext) {
        let rail = rail(rig, cx);
        rail.update(cx, |rail, cx| {
            let executor = cx.background_executor().clone();
            let start = executor.now();
            let clock = move || {
                let gone = executor.now().duration_since(start).as_secs();
                second + i64::try_from(gone).expect("a test's seconds fit")
            };
            rail.set_clock(Rc::new(clock), cx);
        });
        cx.run_until_parked();
    }

    fn lines(
        rig: &Rig,
        cx: &mut VisualTestContext,
    ) -> Vec<(String, Option<String>, Option<String>)> {
        let rail = rail(rig, cx);
        cx.update(|_, cx| {
            rail.read(cx)
                .run_lines(cx)
                .into_iter()
                .map(|line| (line.key, line.outcome, line.time))
                .collect()
        })
    }

    #[gpui::test]
    fn the_rail_shows_the_patchs_facts(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "running")], vec![]);
        send_view(&rig, cx, vec![], vec![]);
        pick(&rig, 1, cx);

        let rail = rail(&rig, cx);
        let facts = cx
            .update(|_, cx| rail.read(cx).patch_facts(cx))
            .expect("facts");

        assert_eq!(facts.workdir, "/w/fix-login");
        assert_eq!(facts.branch, "pb/fix-login");
        assert_eq!(facts.brief, "Fix the login redirect");
        for selector in [
            "rail-patch",
            "rail-fact-workdir",
            "rail-fact-branch",
            "rail-fact-brief",
        ] {
            assert!(cx.debug_bounds(selector).is_some(), "{selector} is drawn");
        }
    }

    #[gpui::test]
    fn runs_are_newest_first_with_state_outcome_and_time(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "running")], vec![]);
        send_view(
            &rig,
            cx,
            vec![
                run("p1/impl#1", "done", Some(100), Some(160)),
                run("p1/impl#2", "live", Some(200), None),
                run("p1/impl#3", "done", None, Some(150)),
            ],
            vec![run("p1/qa#1", "pending", None, None)],
        );
        pick(&rig, 1, cx);
        set_now(&rig, 230, cx);

        let got = lines(&rig, cx);

        let success = Some("success".to_string());
        assert_eq!(
            got,
            [
                ("p1/qa#1".to_string(), None, None),
                ("p1/impl#2".to_string(), None, Some("30s".to_string())),
                ("p1/impl#3".to_string(), success.clone(), None),
                ("p1/impl#1".to_string(), success, Some("1m".to_string())),
            ]
        );
        assert!(cx.debug_bounds("rail-runs").is_some());
    }

    #[gpui::test]
    fn a_running_runs_time_ticks(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "running")], vec![]);
        send_view(
            &rig,
            cx,
            vec![run("p1/impl#1", "live", Some(995), None)],
            vec![],
        );
        pick(&rig, 1, cx);
        set_now(&rig, 1000, cx);
        assert_eq!(lines(&rig, cx)[0].2.as_deref(), Some("5s"));

        for _ in 0..3 {
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
        }

        assert_eq!(lines(&rig, cx)[0].2.as_deref(), Some("8s"));
    }

    #[gpui::test]
    fn clicking_a_run_selects_its_step(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "running")], vec![]);
        send_view(
            &rig,
            cx,
            vec![
                run("p1/impl#1", "done", Some(100), Some(160)),
                run("p1/impl#2", "done", Some(200), Some(260)),
            ],
            vec![run("p1/qa#1", "done", Some(300), Some(360))],
        );
        pick(&rig, 1, cx);
        let qa: StepId = serde_json::from_value(json!("qa")).expect("a step id");
        rig.shell
            .update_in(cx, |shell, _, cx| shell.pick_step(qa, cx));
        let row = cx
            .debug_bounds("rail-run-p1/impl#2")
            .expect("the row is drawn");

        cx.simulate_click(row.center(), gpui::Modifiers::none());

        let picked = cx.update(|_, cx| rig.shell.read(cx).picked_step.clone());
        let impl_step: StepId = serde_json::from_value(json!("impl")).expect("a step id");
        assert_eq!(picked, Some(impl_step));
    }

    #[gpui::test]
    fn a_patch_with_no_runs_says_so(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "running")], vec![]);
        send_view(&rig, cx, vec![], vec![]);

        pick(&rig, 1, cx);

        assert!(lines(&rig, cx).is_empty());
        assert!(cx.debug_bounds("rail-runs-none").is_some());
    }

    #[gpui::test]
    fn home_shows_no_patch_or_runs_sections(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "running")], vec![]);
        send_view(&rig, cx, vec![], vec![]);
        pick(&rig, 1, cx);
        cx.simulate_keystrokes("cmd-left");

        assert!(cx.debug_bounds("rail-patch").is_none());
        assert!(cx.debug_bounds("rail-runs").is_none());
    }

    #[gpui::test]
    fn a_running_runs_time_keeps_up_after_missed_ticks(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "running")], vec![]);
        send_view(
            &rig,
            cx,
            vec![run("p1/impl#1", "live", Some(995), None)],
            vec![],
        );
        pick(&rig, 1, cx);
        let wall = Rc::new(std::cell::Cell::new(1000));
        let rail = rail(&rig, cx);
        let read = wall.clone();
        rail.update(cx, |rail, cx| {
            rail.set_clock(Rc::new(move || read.get()), cx)
        });
        assert_eq!(lines(&rig, cx)[0].2.as_deref(), Some("5s"));

        // A throttled or sleeping app: ten seconds pass, the timer fires once.
        wall.set(1010);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();

        assert_eq!(lines(&rig, cx)[0].2.as_deref(), Some("15s"));
    }

    #[gpui::test]
    fn the_clock_stops_when_no_run_is_live(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "running")], vec![]);
        send_view(
            &rig,
            cx,
            vec![run("p1/impl#1", "live", Some(995), None)],
            vec![],
        );
        pick(&rig, 1, cx);
        let rail = rail(&rig, cx);
        assert!(
            cx.update(|_, cx| rail.read(cx).ticker.is_some()),
            "a live run runs the clock"
        );

        send_view(
            &rig,
            cx,
            vec![run("p1/impl#1", "done", Some(995), Some(1000))],
            vec![],
        );

        assert!(
            cx.update(|_, cx| rail.read(cx).ticker.is_none()),
            "an ended run stops it"
        );
    }

    #[gpui::test]
    fn the_clock_stops_on_home(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "running")], vec![]);
        send_view(
            &rig,
            cx,
            vec![run("p1/impl#1", "live", Some(995), None)],
            vec![],
        );
        pick(&rig, 1, cx);
        let rail = rail(&rig, cx);
        assert!(
            cx.update(|_, cx| rail.read(cx).ticker.is_some()),
            "a live run runs the clock"
        );

        cx.simulate_keystrokes("cmd-left");

        assert!(
            cx.update(|_, cx| rail.read(cx).ticker.is_none()),
            "Home stops it"
        );
    }
}
