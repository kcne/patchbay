//! What the rail and the ask queue layer share: the answers in flight and
//! the ask card they both draw.

use std::collections::HashMap;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, ClickEvent, Context, ElementId, FocusHandle, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, Keystroke, Modifiers, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px,
};
use gpui_component::input::{Copy, Paste};
use pb_proto::{
    AnswerAction, AskAnswer, AskId, AskKind, AskView, PatchId, PatchView, RunKey, RunState,
};
use pb_theme::Theme;

use crate::components::{Key, Led, Tone};
use crate::rail::{Form, Press, button, buttons, takes_text};
use crate::review::comments::Comments;
use crate::skin::typeset;
use crate::store::{Refusal, Step, Store};

/// Answers in flight and the notes being typed, for every surface that shows
/// asks. One of these is shared, so an answer sent from one surface leaves
/// the queue of the other at once and never reads there as "answered elsewhere".
#[derive(Default)]
pub(crate) struct Answering {
    /// The note typed for each ask.
    drafts: HashMap<AskId, String>,
    /// Answers sent that the daemon has not confirmed or refused; their asks
    /// are out of every queue until then.
    sent: HashMap<AskId, Sent>,
    /// The daemon's refusals, kept with their ask while it is open.
    refused: HashMap<AskId, Refusal>,
    /// Refused asks that had closed by the time the refusal came, waiting
    /// for a surface to say so.
    lost: Vec<AskView>,
    /// The ask each surface is on, whose draft stays even if the ask closes.
    held: HashMap<String, AskId>,
    /// The line comments of each review, by patch and reviewed run. They
    /// outlive the page: only a discard, or an answer the daemon took that
    /// carried them, removes one.
    comments: HashMap<(PatchId, RunKey), Comments>,
    /// The comments each answer in flight carries.
    carrying: HashMap<AskId, ((PatchId, RunKey), Comments)>,
    /// How many refusals have come back, and the last one.
    returns: u64,
    back: Option<(AskId, Option<Form>)>,
    /// Who may still confirm each refused delete: the surface that sent it,
    /// until the person turns away from the ask on another one.
    armed: HashMap<AskId, String>,
    /// How many answers were refused, the asks that closed meanwhile
    /// included, and the last one's ask and reason.
    refusals: u64,
    last_refusal: Option<(AskId, String)>,
    /// Review asks the person asked the agent about on the Session tab: the
    /// agent is answering until its next stop, so Approve and Changes wait,
    /// on every surface.
    questions: HashMap<AskId, Question>,
}

/// An answer on its way, with its ask and the surface that sent it.
struct Sent {
    ask: AskView,
    answer: AskAnswer,
    by: String,
}

/// A question sent to the agent of a reviewed run, with the review's
/// revision when it was sent.
struct Question {
    patch: PatchId,
    run: RunKey,
    revision: u32,
}

/// Whether `key`'s run is live in `view`: only a live run can still stop again.
fn run_is_live(view: &PatchView, key: &RunKey) -> bool {
    view.steps
        .iter()
        .flat_map(|step| step.runs.iter())
        .any(|run| &run.key == key && run.state == RunState::Live)
}

impl Answering {
    /// Takes what the daemon confirmed and refused from `store`; `open` is
    /// every ask the store lists.
    pub(crate) fn intake(&mut self, store: &mut Store, open: &[AskId]) {
        for ask in store.take_confirmed() {
            self.sent.remove(&ask);
            if let Some((review, carried)) = self.carrying.remove(&ask)
                && let Some(comments) = self.comments.get_mut(&review)
            {
                // One rewritten since is another comment, and stays.
                comments.retain(|anchor, text| carried.get(anchor) != Some(text));
            }
        }
        for (ask, refusal) in store.take_refusals() {
            let carried = self.carrying.remove(&ask).is_some();
            if let Some(sent) = self.sent.remove(&ask) {
                self.refusals += 1;
                self.last_refusal = Some((ask, refusal.why.clone()));
                // Line comments are kept as comments, not in the note.
                if let Some(text) = sent.answer.text.filter(|_| !carried) {
                    self.keep_text(ask, &text);
                }
                // Closed before the refusal came (answered elsewhere): the
                // person still hears their answer did not take.
                if !open.contains(&ask) {
                    self.lost.push(sent.ask);
                    continue;
                }
                let form = match (refusal.unfinished, sent.answer.action) {
                    (
                        true,
                        Some(AnswerAction::Close {
                            resolution,
                            cleanup,
                        }),
                    ) => Some(Form::DeleteAnyway(resolution, cleanup)),
                    _ => None,
                };
                if form.is_some() {
                    self.armed.insert(ask, sent.by);
                }
                self.returns += 1;
                self.back = Some((ask, form));
            }
            self.refused.insert(ask, refusal);
        }
        // A sent answer stays until the daemon takes or refuses it, even when
        // its ask closes first: a refusal may still follow.
        self.refused.retain(|id, _| open.contains(id));
        self.armed.retain(|id, _| open.contains(id));
        let held: Vec<AskId> = self.held.values().copied().collect();
        let lost: Vec<AskId> = self.lost.iter().map(|ask| ask.id).collect();
        self.drafts
            .retain(|id, _| open.contains(id) || held.contains(id) || lost.contains(id));
    }

    /// Puts a refused answer's text back in its ask's draft. A dialog's text
    /// was never in it, and goes after the note that is.
    fn keep_text(&mut self, ask: AskId, text: &str) {
        let draft = self.drafts.entry(ask).or_default();
        // A card's own text is the whole draft; a dialog's that was refused
        // before is its last lines.
        let there = draft.trim();
        if there
            .strip_suffix(text.trim())
            .is_some_and(|before| before.is_empty() || before.ends_with('\n'))
        {
            return;
        }
        if !draft.is_empty() {
            draft.push('\n');
        }
        draft.push_str(text);
    }

    /// The person sent the agent of `ask`'s run a question.
    pub(crate) fn ask_agent(&mut self, ask: &AskView) {
        let Some(run) = ask.run.clone() else {
            return;
        };
        self.questions.insert(
            ask.id,
            Question {
                patch: ask.patch,
                run,
                revision: ask.revision,
            },
        );
    }

    /// The agent is answering a question about `ask`: it isn't ready to be answered.
    pub(crate) fn agent_answering(&self, ask: AskId) -> bool {
        self.questions.contains_key(&ask)
    }

    /// The person stopped waiting for the agent's answer about `ask`.
    pub(crate) fn stop_waiting(&mut self, ask: AskId) {
        self.questions.remove(&ask);
    }

    /// Ends the waits the agent's next stop answered: the review moved to a
    /// new revision, the run is no longer live, or the ask is gone. True when
    /// one ended.
    pub(crate) fn settle(&mut self, store: &Store) -> bool {
        let before = self.questions.len();
        self.questions.retain(|id, question| {
            let view = store.view(question.patch);
            let waiting = store
                .queue(Some(question.patch))
                .iter()
                .any(|ask| ask.id == *id && ask.revision == question.revision);
            waiting && view.is_some_and(|view| run_is_live(view, &question.run))
        });
        self.questions.len() != before
    }

    /// The refusal that came back since `seen` refusals, with the form it
    /// opens on the surface `who`, and the count now. Only the surface that
    /// sent a delete asks to confirm it: anywhere else a ⏎ would delete what
    /// the person may have just backed out of.
    pub(crate) fn returned_since(
        &self,
        seen: u64,
        who: &str,
    ) -> (u64, Option<(AskId, Option<Form>)>) {
        let back = self.back.clone().filter(|_| self.returns != seen);
        let back = back.map(|(ask, form)| (ask, form.map(|form| self.allowed(who, ask, form))));
        (self.returns, back)
    }

    fn back_since(&self, seen: u64) -> Option<AskId> {
        let back = self.back.as_ref().filter(|_| self.returns != seen);
        back.map(|(ask, _)| *ask)
    }

    /// `form` as the surface `who` may show it on `ask`: "Delete anyway" steps
    /// back to the choice of how to close when it may not confirm.
    pub(crate) fn allowed(&self, who: &str, ask: AskId, form: Form) -> Form {
        let confirms = matches!(form, Form::DeleteAnyway(..));
        if confirms && self.armed.get(&ask).is_none_or(|by| by != who) {
            return Form::Close;
        }
        form
    }

    /// The person pressed a key on `ask` on the surface `who`, or left it
    /// there: a delete another surface sent is no longer that one's to
    /// confirm. True when that changed something.
    pub(crate) fn turned_away(&mut self, who: &str, ask: AskId) -> bool {
        let others = self.armed.get(&ask).is_some_and(|by| by != who);
        if others {
            self.armed.remove(&ask);
        }
        others
    }

    /// The last answer refused since `seen` refusals, with why, and the count now.
    pub(crate) fn refused_since(&self, seen: u64) -> (u64, Option<(AskId, String)>) {
        let last = (self.refusals != seen)
            .then(|| self.last_refusal.clone())
            .flatten();
        (self.refusals, last)
    }

    /// The surface `who` is on `ask`: its draft stays while it is.
    pub(crate) fn hold(&mut self, who: &str, ask: Option<AskId>) {
        match ask {
            Some(ask) => self.held.insert(who.to_string(), ask),
            None => self.held.remove(who),
        };
    }

    /// The surface `who` sends an answer: the ask leaves every queue until the
    /// daemon takes it.
    pub(crate) fn send(&mut self, who: &str, ask: &AskView, answer: &AskAnswer) {
        let sent = Sent {
            ask: ask.clone(),
            answer: answer.clone(),
            by: who.to_string(),
        };
        self.sent.insert(ask.id, sent);
        self.armed.remove(&ask.id);
        self.refused.remove(&ask.id);
    }

    pub(crate) fn is_sent(&self, ask: AskId) -> bool {
        self.sent.contains_key(&ask)
    }

    pub(crate) fn comments(&self, review: &(PatchId, RunKey)) -> Option<&Comments> {
        self.comments.get(review)
    }

    pub(crate) fn comments_mut(&mut self, review: (PatchId, RunKey)) -> &mut Comments {
        self.comments.entry(review).or_default()
    }

    /// The answer to `ask` carries `review`'s comments as they are now.
    pub(crate) fn carry(&mut self, ask: AskId, review: (PatchId, RunKey)) {
        if let Some(comments) = self.comments.get(&review) {
            let carried = comments.clone();
            self.carrying.insert(ask, (review, carried));
        }
    }

    /// Whether an answer on its way carries `review`'s comments.
    pub(crate) fn is_carrying(&self, review: &(PatchId, RunKey)) -> bool {
        self.carrying.values().any(|(of, _)| of == review)
    }

    /// The next refused ask that closed meanwhile.
    pub(crate) fn pop_lost(&mut self) -> Option<AskView> {
        self.lost.pop()
    }

    pub(crate) fn has_lost(&self) -> bool {
        !self.lost.is_empty()
    }

    pub(crate) fn refusal(&self, ask: AskId) -> Option<&Refusal> {
        self.refused.get(&ask)
    }

    pub(crate) fn draft(&self, ask: AskId) -> String {
        self.drafts.get(&ask).cloned().unwrap_or_default()
    }

    pub(crate) fn draft_mut(&mut self, ask: AskId) -> &mut String {
        self.drafts.entry(ask).or_default()
    }
}

/// The refusals a surface has taken in. One that comes while the person has a
/// note going waits until their card leaves that ask: moving the card would
/// send the rest of the note, or the key that sends it, to another ask.
#[derive(Default)]
pub(crate) struct Returns {
    /// How many refusals the surface has seen come back.
    seen: u64,
    /// The draft box has the focus.
    pub(crate) typing: bool,
    /// The ask the card stays on although a refusal came.
    stays_on: Option<AskId>,
    /// The person just left that ask: what waited comes up now.
    due: bool,
}

impl Returns {
    /// Starts after every refusal `answering` has had.
    pub(crate) fn from_now(answering: &Answering) -> Self {
        Self {
            seen: answering.returns,
            ..Self::default()
        }
    }

    /// Whether what came back waits, with the card on `on`. `queue` is the
    /// asks the surface shows; `lost` says a refused ask closed meanwhile.
    pub(crate) fn wait(
        &mut self,
        answering: &Answering,
        queue: &[AskView],
        on: Option<AskId>,
        lost: bool,
    ) -> bool {
        let on = on.filter(|on| queue.iter().any(|ask| ask.id == *on));
        let back = answering
            .back_since(self.seen)
            .filter(|back| queue.iter().any(|ask| ask.id == *back) && Some(*back) != on);
        let writing = on.is_some_and(|on| {
            self.typing || self.stays_on == Some(on) || !answering.draft(on).is_empty()
        });
        let waits = (lost || back.is_some()) && writing && !self.due;
        // The ask left by itself, answered from the menu: what waited comes up
        // under the person's keys all the same.
        self.due |= self.stays_on.is_some() && !waits;
        self.stays_on = on.filter(|_| waits);
        waits
    }

    /// The refused ask the card of `who` goes back to, and the form it opens.
    pub(crate) fn take(
        &mut self,
        answering: &Answering,
        who: &str,
        on: Option<AskId>,
    ) -> Option<(AskId, Option<Form>)> {
        let due = std::mem::take(&mut self.due);
        let (returns, back) = answering.returned_since(self.seen, who);
        self.seen = returns;
        back.map(|(ask, form)| {
            let form = match form {
                // It comes up under the keys of another ask, where a second ⏎
                // must not delete: they choose how to close it again.
                Some(_) if due => Some(Form::Close),
                // They picked its row themselves.
                _ if on == Some(ask) => None,
                form => form,
            };
            (ask, form)
        })
    }

    /// The card left its ask by the person's own action. True when something
    /// waited for that, and the surface has to sync.
    pub(crate) fn leave(&mut self) -> bool {
        self.due = self.stays_on.take().is_some();
        self.due
    }

    /// The person dismissed a notice, which holds every refusal back.
    pub(crate) fn dismissed(&mut self) {
        self.stays_on = None;
        self.due = true;
    }

    /// The person picked `ask` themselves: what waits goes on waiting there.
    pub(crate) fn picked(&mut self, ask: AskId) {
        if self.stays_on.is_some() {
            self.stays_on = Some(ask);
        }
    }

    /// What the card says while a refusal waits.
    pub(crate) fn said(&self, answering: &Answering, store: &Store) -> Option<String> {
        self.stays_on?;
        let back = answering.back_since(self.seen);
        let patch = store
            .queue(None)
            .into_iter()
            .find(|ask| Some(ask.id) == back)
            .map(|ask| ask.patch)
            .or(answering.lost.last().map(|ask| ask.patch))?;
        let name = store
            .patches
            .iter()
            .find(|one| one.id == patch)
            .map_or("another patch", |one| one.name.as_str());
        Some(format!(
            "Your answer to {name} was refused. It comes up after this ask."
        ))
    }
}

/// What a surface does when the card is pressed, typed into or stepped.
pub(crate) trait CardHost: Sized + 'static {
    fn press(&mut self, press: Press, cx: &mut Context<'_, Self>);
    fn draft_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>);
    fn step(&mut self, step: Step, cx: &mut Context<'_, Self>);
}

/// Everything the card draws, read off the surface that shows it.
pub(crate) struct CardView<'a> {
    /// Names the card's elements: `ask` on the rail, `layer` in the layer.
    pub prefix: &'static str,
    pub ask: &'a AskView,
    pub form: &'a Form,
    /// The "answered elsewhere" notice, when the ask is gone.
    pub notice: Option<&'a str>,
    /// The hint or refusal under the text.
    pub said: Option<String>,
    pub draft: &'a str,
    pub draft_focus: &'a FocusHandle,
    /// The patch's name and identity colour.
    pub patch: Option<(String, Hsla)>,
    /// `Some` draws the "Next ask" head, with this place in the queue.
    pub head: Option<Option<(usize, usize)>>,
}

fn kind_label(kind: AskKind) -> String {
    let word = kind.to_string();
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The ask card: what is asked, the note box and the buttons.
pub(crate) fn card<T: CardHost>(
    view: CardView<'_>,
    theme: &Theme,
    window: &Window,
    cx: &mut Context<'_, T>,
) -> AnyElement {
    let CardView {
        prefix,
        ask,
        form,
        notice,
        said,
        draft,
        draft_focus,
        patch,
        head: head_place,
    } = view;
    let mut card = div()
        .id(ElementId::Name(format!("{prefix}-card").into()))
        .debug_selector(|| format!("{prefix}-card"))
        .size_full()
        .flex()
        .flex_col()
        .gap(px(pb_theme::SPACE_3))
        .p(px(pb_theme::SPACE_3));
    if let Some(place) = head_place {
        card = card.child(head(place, theme, cx));
    }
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
                .id(ElementId::Name(format!("{prefix}-text").into()))
                .debug_selector(|| format!("{prefix}-text"))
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
                .debug_selector(|| format!("{prefix}-notice"))
                .text_color(theme.needs_you)
                .child(notice.to_string()),
        );
    }
    if let Some(said) = said {
        card = card.child(
            typeset(div(), pb_theme::SMALL)
                .debug_selector(|| format!("{prefix}-said"))
                .text_color(theme.failed)
                .child(said),
        );
    }
    if takes_text(ask, form) {
        card = card.child(draft_box(prefix, draft, draft_focus, theme, window, cx));
    }
    card.child(keys(prefix, ask, form, notice.is_some(), theme, cx))
        .into_any_element()
}

fn head<T: CardHost>(
    place: Option<(usize, usize)>,
    theme: &Theme,
    cx: &mut Context<'_, T>,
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
                        cx.listener(|host: &mut T, _: &ClickEvent, _, cx| host.step(Step::Up, cx)),
                    ),
            )
            .child(
                div()
                    .id("ask-down")
                    .child(Key::new("↓").theme(theme.clone()))
                    .on_click(
                        cx.listener(|host: &mut T, _: &ClickEvent, _, cx| {
                            host.step(Step::Down, cx)
                        }),
                    ),
            )
        })
        .into_any_element()
}

fn command_key(key: &str) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers::command(),
            key: key.into(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    }
}

pub(crate) fn draft_box<T: CardHost>(
    prefix: &'static str,
    draft: &str,
    draft_focus: &FocusHandle,
    theme: &Theme,
    window: &Window,
    cx: &mut Context<'_, T>,
) -> AnyElement {
    let focused = draft_focus.is_focused(window);
    let shown: SharedString = if draft.is_empty() && !focused {
        "Type a note (tab)".into()
    } else if focused {
        format!("{draft}▏").into()
    } else {
        draft.to_string().into()
    };
    typeset(div(), pb_theme::SMALL)
        .id(ElementId::Name(format!("{prefix}-draft").into()))
        .debug_selector(|| format!("{prefix}-draft"))
        .track_focus(draft_focus)
        .on_key_down(
            cx.listener(|host: &mut T, event: &KeyDownEvent, window, cx| {
                host.draft_key(event, window, cx)
            }),
        )
        // Edit → Copy and Paste do what ⌘C and ⌘V do here.
        .on_action(cx.listener(|host: &mut T, _: &Copy, window, cx| {
            host.draft_key(&command_key("c"), window, cx);
        }))
        .on_action(cx.listener(|host: &mut T, _: &Paste, window, cx| {
            host.draft_key(&command_key("v"), window, cx);
        }))
        .min_h(px(pb_theme::SIZE_CONTROL))
        .px(px(pb_theme::SPACE_2))
        .py(px(pb_theme::SPACE_1))
        .rounded(px(pb_theme::RADIUS_1))
        .border_1()
        .border_color(if focused {
            theme.text_2
        } else {
            theme.line_strong
        })
        .text_color(if draft.is_empty() {
            theme.text_3
        } else {
            theme.text_1
        })
        .child(shown)
        .into_any_element()
}

fn keys<T: CardHost>(
    prefix: &'static str,
    ask: &AskView,
    form: &Form,
    noticed: bool,
    theme: &Theme,
    cx: &mut Context<'_, T>,
) -> AnyElement {
    let list = if noticed {
        vec![button("Dismiss", "⏎", Press::Enter)]
    } else {
        buttons(ask, form)
    };
    let mut row = div().flex().flex_wrap().gap(px(pb_theme::SPACE_2));
    for (at, spec) in list.into_iter().enumerate() {
        let press = spec.press;
        let selector = format!("{prefix}-key-{}", spec.label);
        row = row.child(
            div()
                .id(ElementId::Name(format!("{prefix}-button-{at}").into()))
                .debug_selector(|| selector)
                .on_click(
                    cx.listener(move |host: &mut T, _: &ClickEvent, _, cx| host.press(press, cx)),
                )
                .child(
                    Key::new(spec.label)
                        .hint(spec.hint)
                        .filled(at == 0)
                        .theme(theme.clone()),
                ),
        );
    }
    row.into_any_element()
}
