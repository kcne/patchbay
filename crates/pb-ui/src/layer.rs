//! The ask queue over any view (⌘K): every open ask, and the selected one's card.

use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, ElementId, Entity, EventEmitter,
    FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render,
    StatefulInteractiveElement, Styled, Task, Window, div, px, relative,
};
use pb_proto::{AskAnswer, AskId, AskView, PatchId};
use pb_theme::Theme;

use crate::card::{Answering, CardHost, CardView, Returns, card};
use crate::components::{Led, Tone, identity_color};
use crate::page::duration_text;
use crate::rail::{
    AGENT_ANSWERING, Did, Form, Press, epoch_second, key_press, pressed, takes_text,
};
use crate::shell::{NextAsk, PreviousAsk};
use crate::skin::{tokens, typeset};
use crate::store::{Step, Store, identity_mark};

/// What the layer asks the shell to do.
#[derive(Debug, Clone)]
pub(crate) enum LayerEvent {
    /// Send this `ask.answer` to the daemon.
    Answer(AskAnswer),
    /// Take the layer down.
    Close,
    /// Close the layer and open the review page on this run.
    Review(pb_proto::PatchId, pb_proto::RunKey),
}

/// An ask that closed elsewhere while selected: the card keeps it, with its
/// draft, until the person dismisses the notice.
struct Gone {
    ask: AskView,
    /// Where it stood in the list, for the ask that takes its place.
    place: usize,
}

/// The ask queue layer: the list and the selected ask's card.
pub(crate) struct AskLayer {
    store: Entity<Store>,
    answering: Entity<Answering>,
    /// The selected ask; it stays put when a newer ask arrives.
    at: Option<AskId>,
    /// A copy of it, for the notice if it leaves.
    shown: Option<AskView>,
    /// Where it stands in the list: the ask that takes its place when it leaves.
    place: usize,
    gone: Option<Gone>,
    form: Form,
    error: Option<String>,
    /// The refusals this card has taken in.
    returns: Returns,
    focus: FocusHandle,
    draft_focus: FocusHandle,
    /// Where the keyboard focus was before the layer opened.
    pub(crate) back_to: Option<FocusHandle>,
    /// The tokens to paint with; the app's own theme when `None` (the gallery sets it).
    pub(crate) theme: Option<Theme>,
    /// The time the rows' ages read, in epoch seconds: `clock` read at the last tick.
    now: i64,
    /// Where `now` comes from: the wall clock, a fixed time in the gallery,
    /// the test executor's clock in tests.
    clock: Rc<dyn Fn() -> i64>,
    /// The timer that rereads `clock` each second; present only while there are rows.
    ticker: Option<Task<()>>,
}

impl EventEmitter<LayerEvent> for AskLayer {}

/// The open asks grouped by patch: the group with the newest ask first, each
/// group's asks newest first. `asks` is in arrival order, oldest first.
pub(crate) fn newest_first_by_patch(asks: &[AskView]) -> Vec<(PatchId, Vec<AskView>)> {
    let mut groups: Vec<(PatchId, Vec<AskView>)> = Vec::new();
    for ask in asks.iter().rev() {
        match groups.iter_mut().find(|(patch, _)| *patch == ask.patch) {
            Some((_, group)) => group.push(ask.clone()),
            None => groups.push((ask.patch, vec![ask.clone()])),
        }
    }
    groups
}

/// The light a row shows for its ask's kind: red for a limit or a time
/// limit gone past, quiet for an idle agent, the needs-you light otherwise.
pub(crate) fn kind_tone(kind: pb_proto::AskKind) -> Tone {
    use pb_proto::AskKind;
    match kind {
        AskKind::Limit | AskKind::Timeout => Tone::Failed,
        AskKind::Idle => Tone::Quiet,
        _ => Tone::NeedsYou,
    }
}

/// `queue`, already in list order, cut into its patches' runs of rows.
fn rows_by_patch(queue: &[AskView]) -> Vec<(PatchId, Vec<AskView>)> {
    let mut groups: Vec<(PatchId, Vec<AskView>)> = Vec::new();
    for ask in queue {
        match groups.last_mut() {
            Some((patch, asks)) if *patch == ask.patch => asks.push(ask.clone()),
            _ => groups.push((ask.patch, vec![ask.clone()])),
        }
    }
    groups
}

/// How long an ask opened at `opened` has waited at `now`, both epoch seconds.
pub(crate) fn age_text(now: i64, opened: i64) -> String {
    duration_text(now - opened)
}

impl AskLayer {
    pub(crate) fn new(
        store: Entity<Store>,
        answering: Entity<Answering>,
        back_to: Option<FocusHandle>,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        cx.observe(&store, |layer, _, cx| layer.sync(cx)).detach();
        cx.observe(&answering, |layer, _, cx| layer.sync(cx))
            .detach();
        let returns = Returns::from_now(answering.read(cx));
        let mut layer = Self {
            store,
            answering,
            at: None,
            shown: None,
            place: 0,
            gone: None,
            form: Form::Main,
            error: None,
            returns,
            focus: cx.focus_handle(),
            draft_focus: cx.focus_handle(),
            back_to,
            theme: None,
            now: epoch_second(),
            clock: Rc::new(epoch_second),
            ticker: None,
        };
        layer.sync(cx);
        layer
    }

    /// The open asks in the order the list shows them, less the ones answered.
    fn queue(&self, cx: &App) -> Vec<AskView> {
        let answering = self.answering.read(cx);
        let open: Vec<AskView> = self
            .store
            .read(cx)
            .queue(None)
            .into_iter()
            .filter(|ask| !answering.is_sent(ask.id))
            .cloned()
            .collect();
        newest_first_by_patch(&open)
            .into_iter()
            .flat_map(|(_, asks)| asks)
            .collect()
    }

    /// The rows as the list shows them: each patch, then its asks.
    #[cfg(test)]
    pub(crate) fn groups(&self, cx: &App) -> Vec<(PatchId, Vec<AskId>)> {
        rows_by_patch(&self.queue(cx))
            .into_iter()
            .map(|(patch, asks)| (patch, asks.iter().map(|ask| ask.id).collect()))
            .collect()
    }

    /// The ask the card shows.
    pub(crate) fn selected(&self) -> Option<AskId> {
        self.gone.as_ref().map(|gone| gone.ask.id).or(self.at)
    }

    /// The number of open asks, as the header says.
    #[cfg(test)]
    pub(crate) fn count(&self, cx: &App) -> usize {
        self.queue(cx).len()
    }

    /// The draft of the selected ask.
    #[cfg(test)]
    pub(crate) fn draft(&self, cx: &App) -> String {
        self.selected()
            .map(|id| self.answering.read(cx).draft(id))
            .unwrap_or_default()
    }

    /// Brings the layer in line with the store: finds the selected ask,
    /// notices one that left, goes back to a refused one.
    fn sync(&mut self, cx: &mut Context<'_, Self>) {
        let open: Vec<AskId> = self
            .store
            .read(cx)
            .queue(None)
            .iter()
            .map(|ask| ask.id)
            .collect();
        self.keep_clock(!open.is_empty(), cx);
        let kept = self.selected();
        let store = self.store.clone();
        self.answering.update(cx, |answering, cx| {
            answering.hold("layer", kept);
            store.update(cx, |store, _| answering.intake(store, &open));
        });
        // The person backed out of "Delete anyway" elsewhere.
        if let Some(at) = self.at {
            let answering = self.answering.read(cx);
            self.form = answering.allowed("layer", at, self.form.clone());
        }
        if self.gone.is_some() {
            cx.notify();
            return;
        }
        if let Some(at) = self.at
            && !open.contains(&at)
            && let Some(ask) = self.shown.take()
        {
            self.gone = Some(Gone {
                ask,
                place: self.place,
            });
            cx.notify();
            return;
        }
        let queue = self.queue(cx);
        // The rail says it when a refused ask closed meanwhile.
        if self
            .returns
            .wait(self.answering.read(cx), &queue, self.at, false)
        {
            self.land(&queue);
            cx.notify();
            return;
        }
        match self.returns.take(self.answering.read(cx), "layer", self.at) {
            // A refused answer: back to its ask, with the reason.
            Some((ask, close)) if queue.iter().any(|open| open.id == ask) => {
                self.move_to(Some(ask));
                if let Some(form) = close {
                    self.form = form;
                }
            }
            _ if !self
                .at
                .is_some_and(|at| queue.iter().any(|ask| ask.id == at)) =>
            {
                let to = queue.get(self.place).or(queue.last()).map(|ask| ask.id);
                self.move_to(to);
            }
            _ => {}
        }
        self.land(&queue);
        cx.notify();
    }

    /// `sync` for a layer not yet in an entity (the gallery builds its states).
    pub(crate) fn sync_now(&mut self, cx: &mut Context<'_, Self>) {
        self.sync(cx);
    }

    fn move_to(&mut self, id: Option<AskId>) {
        if self.at != id {
            self.at = id;
            self.form = Form::Main;
            self.error = None;
        }
    }

    /// Keeps a copy of the selected ask, and its place in `queue`.
    fn land(&mut self, queue: &[AskView]) {
        let at = self
            .at
            .and_then(|at| queue.iter().position(|ask| ask.id == at));
        self.shown = at.and_then(|at| queue.get(at).cloned());
        if let Some(at) = at {
            self.place = at;
        }
    }

    /// Swaps where the rows' ages read the time, and reads it at once.
    pub(crate) fn set_clock(&mut self, clock: Rc<dyn Fn() -> i64>, cx: &mut Context<'_, Self>) {
        self.now = clock();
        self.clock = clock;
        cx.notify();
    }

    /// The age text of each row, in the order the list draws them.
    #[cfg(test)]
    fn row_ages(&self, cx: &App) -> Vec<String> {
        rows_by_patch(&self.queue(cx))
            .iter()
            .flat_map(|(_, asks)| asks.iter().map(|ask| self.age(ask)))
            .collect()
    }

    /// How long `ask` has waited, at the layer's clock; never negative.
    fn age(&self, ask: &AskView) -> String {
        age_text(self.now, ask.opened.as_second())
    }

    /// Rereads the clock each second while there are rows, and stops when
    /// there are none. Each tick reads the clock rather than counting, so
    /// ticks a throttled or sleeping app missed don't leave the time behind.
    /// The layer's life is the ticker's: closing it drops the task.
    fn keep_clock(&mut self, has_rows: bool, cx: &mut Context<'_, Self>) {
        if !has_rows {
            self.ticker = None;
        } else if self.ticker.is_none() {
            self.now = (self.clock)();
            self.ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let ticked = this.update(cx, |layer, cx| {
                        layer.now = (layer.clock)();
                        cx.notify();
                    });
                    if ticked.is_err() {
                        return;
                    }
                }
            }));
        }
    }

    /// Selects `ask`, as a click on its row does.
    pub(crate) fn select(&mut self, ask: AskId, cx: &mut Context<'_, Self>) {
        if self.gone.is_some() {
            return;
        }
        let queue = self.queue(cx);
        if queue.iter().any(|open| open.id == ask) {
            if self.at != Some(ask) {
                self.turned_away(cx);
            }
            self.returns.picked(ask);
            self.move_to(Some(ask));
            self.land(&queue);
            self.sync(cx);
        }
    }

    /// The person did something on the ask the card is on: see
    /// `Answering::turned_away`.
    pub(crate) fn turned_away(&self, cx: &mut Context<'_, Self>) {
        let Some(ask) = self.at else { return };
        self.answering.update(cx, |answering, cx| {
            if answering.turned_away("layer", ask) {
                cx.notify();
            }
        });
    }

    /// The hint or the daemon's refusal the card shows under the text.
    fn said(&self, cx: &App) -> Option<String> {
        let id = self.selected()?;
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

    fn dismiss(&mut self, cx: &mut Context<'_, Self>) {
        let Some(gone) = self.gone.take() else { return };
        self.at = None;
        self.form = Form::Main;
        self.place = gone.place;
        let queue = self.queue(cx);
        let to = queue.get(gone.place).or(queue.last()).map(|ask| ask.id);
        self.move_to(to);
        self.land(&queue);
        self.returns.dismissed();
        self.sync(cx);
    }

    fn copy_draft(&self, cx: &mut Context<'_, Self>) {
        let draft = self
            .selected()
            .map(|id| self.answering.read(cx).draft(id))
            .unwrap_or_default();
        if !draft.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(draft));
        }
    }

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

    /// Keys typed while no text box has focus.
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        // Nothing typed here reaches the views under the layer.
        cx.stop_propagation();
        let keystroke = &event.keystroke;
        if keystroke.modifiers.platform && keystroke.key == "c" {
            self.copy_draft(cx);
            return;
        }
        if keystroke.key == "tab" {
            let shown = self.gone.as_ref().map(|gone| &gone.ask);
            if shown
                .or(self.shown.as_ref())
                .is_some_and(|ask| takes_text(ask, &self.form))
            {
                self.returns.typing = true;
                window.focus(&self.draft_focus, cx);
            }
            return;
        }
        // A key held down answers once, not the ask that comes up next too.
        if let Some(press) = key_press(keystroke).filter(|_| !event.is_held) {
            self.press(press, cx);
        }
    }
}

impl CardHost for AskLayer {
    /// A key or click on a button: does what the card says, and closes on an
    /// Esc the card has no use for.
    fn press(&mut self, press: Press, cx: &mut Context<'_, Self>) {
        if self.gone.is_some() {
            if matches!(press, Press::Enter | Press::Escape) {
                self.dismiss(cx);
            }
            return;
        }
        let Some(ask) = self.shown.clone() else {
            if press == Press::Escape {
                cx.emit(LayerEvent::Close);
            }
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
                self.answering.update(cx, |answering, cx| {
                    answering.send("layer", &ask, &answer);
                    cx.notify();
                });
                cx.emit(LayerEvent::Answer(answer));
                let queue = self.queue(cx);
                let to = queue.get(self.place).or(queue.last()).map(|ask| ask.id);
                self.move_to(to);
                self.land(&queue);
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
                    cx.emit(LayerEvent::Review(ask.patch, run));
                }
            }
            Did::Say(hint) => self.error = Some(hint),
            Did::Nothing if press == Press::Escape => cx.emit(LayerEvent::Close),
            Did::Nothing => {}
        }
        cx.notify();
    }

    fn draft_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        cx.stop_propagation();
        let Some(id) = self.selected() else { return };
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "enter" if event.is_held => {}
            "enter" => self.press(Press::DraftEnter, cx),
            "escape" => window.focus(&self.focus, cx),
            "backspace" => self.type_into(id, cx, |draft| {
                draft.pop();
            }),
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

    /// ↑ / ↓: the row above or below.
    fn step(&mut self, step: Step, cx: &mut Context<'_, Self>) {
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
        let left = self.at != Some(queue[to].id);
        if left {
            self.turned_away(cx);
        }
        self.move_to(Some(queue[to].id));
        self.land(&queue);
        if left && self.returns.leave() {
            self.sync(cx);
        }
        cx.notify();
    }
}

impl Focusable for AskLayer {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AskLayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.returns.typing = self.draft_focus.is_focused(window);
        let theme = self.theme.clone().unwrap_or_else(|| tokens(cx));
        let queue = self.queue(cx);
        let panel = div()
            .id("layer-panel")
            .debug_selector(|| "layer-panel".to_string())
            // A click inside the panel is not a click outside it.
            .on_click(|_: &ClickEvent, _, cx| cx.stop_propagation())
            .occlude()
            .w(px(pb_theme::SIZE_PATCH_LIST + pb_theme::SIZE_ASK_RAIL))
            .max_w(relative(0.9))
            .h(relative(0.7))
            .flex()
            .flex_col()
            .rounded(px(pb_theme::RADIUS_2))
            .border_1()
            .border_color(theme.line_strong)
            .bg(theme.bg_panel)
            .overflow_hidden()
            .child(self.header(queue.len(), &theme))
            .child(if queue.is_empty() && self.gone.is_none() {
                self.empty(&theme)
            } else {
                self.body(&queue, &theme, window, cx)
            });
        div()
            .id("layer")
            .key_context("AskLayer")
            .track_focus(&self.focus)
            .on_action(cx.listener(|layer, _: &NextAsk, _, cx| layer.step(Step::Down, cx)))
            .on_action(cx.listener(|layer, _: &PreviousAsk, _, cx| layer.step(Step::Up, cx)))
            .on_key_down(cx.listener(|layer, event: &KeyDownEvent, window, cx| {
                layer.key_down(event, window, cx)
            }))
            // A click outside the panel closes the layer and reaches nothing under it.
            .occlude()
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(LayerEvent::Close)))
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(panel)
    }
}

impl AskLayer {
    fn header(&self, count: usize, theme: &Theme) -> AnyElement {
        div()
            .flex_none()
            .h(px(pb_theme::SIZE_PANEL_HEAD))
            .px(px(pb_theme::SPACE_3))
            .flex()
            .items_center()
            .gap(px(pb_theme::SPACE_2))
            .border_b_1()
            .border_color(theme.line)
            .child(
                typeset(div(), pb_theme::LABEL)
                    .text_color(theme.text_1)
                    .child("Ask queue"),
            )
            .child(
                typeset(div(), pb_theme::MONO_XS)
                    .text_color(theme.text_2)
                    .child(count.to_string()),
            )
            .child(div().flex_1())
            .child(
                typeset(div(), pb_theme::SMALL)
                    .text_color(theme.text_3)
                    .child("↑↓ select · ⏎ answer · ⎋ close"),
            )
            .into_any_element()
    }

    fn empty(&self, theme: &Theme) -> AnyElement {
        typeset(div(), pb_theme::SMALL)
            .debug_selector(|| "layer-empty".to_string())
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_color(theme.text_3)
            .child("No open asks")
            .into_any_element()
    }

    fn body(
        &self,
        queue: &[AskView],
        theme: &Theme,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(self.list(queue, theme, cx))
            .child(self.card(theme, window, cx))
            .into_any_element()
    }

    fn list(&self, queue: &[AskView], theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let selected = self.selected();
        let mut list = div()
            .id("layer-list")
            .w(px(pb_theme::SIZE_PATCH_LIST))
            .flex_none()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(theme.line);
        let mut row_at = 0;
        for (patch, asks) in rows_by_patch(queue) {
            let name = self
                .store
                .read(cx)
                .patches
                .iter()
                .find(|one| one.id == patch)
                .map(|one| one.name.clone())
                .unwrap_or_default();
            list = list.child(
                div()
                    .h(px(pb_theme::SIZE_GROUP_HEAD))
                    .px(px(pb_theme::SPACE_3))
                    .flex()
                    .items_center()
                    .gap(px(pb_theme::SPACE_2))
                    .child(
                        div()
                            .size(px(pb_theme::SIZE_ID_MARK))
                            .rounded(px(pb_theme::RADIUS_MARK))
                            .bg(identity_color(theme, identity_mark(&patch))),
                    )
                    .child(
                        typeset(div(), pb_theme::SMALL_STRONG)
                            .text_color(theme.text_2)
                            .child(name),
                    ),
            );
            for ask in asks {
                let id = ask.id;
                let line = ask
                    .text
                    .as_deref()
                    .and_then(|text| text.lines().next())
                    .unwrap_or_default()
                    .to_string();
                list = list.child(
                    div()
                        .id(ElementId::Name(format!("layer-row-{row_at}").into()))
                        .debug_selector(|| format!("layer-row-{row_at}"))
                        .h(px(pb_theme::SIZE_ROW))
                        .px(px(pb_theme::SPACE_3))
                        .flex()
                        .items_center()
                        .gap(px(pb_theme::SPACE_2))
                        .when(Some(id) == selected, |row| row.bg(theme.bg_selected))
                        .child(
                            div()
                                .debug_selector(|| format!("layer-row-{row_at}-light"))
                                .flex_none()
                                .child(Led::new(kind_tone(ask.kind)).theme(theme.clone())),
                        )
                        .child(
                            typeset(div(), pb_theme::SMALL_STRONG)
                                .text_color(theme.text_1)
                                .child(ask.kind.to_string()),
                        )
                        .child(
                            typeset(div(), pb_theme::SMALL)
                                .min_w_0()
                                .flex_1()
                                .overflow_hidden()
                                .text_color(theme.text_2)
                                .child(line),
                        )
                        .child(
                            typeset(div(), pb_theme::SMALL)
                                .debug_selector(|| format!("layer-row-{row_at}-age"))
                                .flex_none()
                                .text_color(theme.text_3)
                                .child(self.age(&ask)),
                        )
                        .on_click(
                            cx.listener(move |layer, _: &ClickEvent, _, cx| layer.select(id, cx)),
                        ),
                );
                row_at += 1;
            }
        }
        list.into_any_element()
    }

    fn card(&self, theme: &Theme, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let shown = self
            .gone
            .as_ref()
            .map(|gone| &gone.ask)
            .or(self.shown.as_ref());
        let Some(ask) = shown else {
            return div().flex_1().into_any_element();
        };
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
        let notice = self.gone.as_ref().map(|_| "Answered elsewhere");
        let view = CardView {
            prefix: "layer",
            ask,
            form: &self.form,
            notice,
            said: self.said(cx),
            draft: &draft,
            draft_focus: &self.draft_focus,
            patch,
            head: None,
        };
        div()
            .flex_1()
            .min_w_0()
            .child(card(view, theme, window, cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext, VisualTestContext};
    use pb_proto::AskAnswer;

    use super::*;
    use crate::rail::tests::{Rig, base, hold_enter, noted, open, rail, refuse, shown};
    use crate::store::Heard;
    use crate::store::tests::{ask, patch};

    fn layer(rig: &Rig, cx: &VisualTestContext) -> Entity<AskLayer> {
        cx.read_entity(&rig.shell, |shell, _| shell.layer.clone())
            .expect("the ask queue layer is open")
    }

    fn is_open(rig: &Rig, cx: &VisualTestContext) -> bool {
        cx.read_entity(&rig.shell, |shell, _| shell.layer.is_some())
    }

    fn groups(rig: &Rig, cx: &mut VisualTestContext) -> Vec<(PatchId, Vec<AskId>)> {
        let layer = layer(rig, cx);
        cx.update(|_, cx| layer.read(cx).groups(cx))
    }

    fn selected(rig: &Rig, cx: &mut VisualTestContext) -> Option<AskId> {
        let layer = layer(rig, cx);
        cx.update(|_, cx| layer.read(cx).selected())
    }

    fn two_patches(
        cx: &mut TestAppContext,
        asks: Vec<pb_proto::AskView>,
    ) -> (Rig, &mut VisualTestContext) {
        open(cx, vec![patch(1, "needs-you"), patch(2, "needs-you")], asks)
    }

    fn deny(id: AskId) -> AskAnswer {
        AskAnswer {
            choice: Some("deny".into()),
            ..base(id)
        }
    }

    #[test]
    fn newest_first_groups_by_the_newest_ask() {
        let asks = [
            ask(1, 1, "permission"),
            ask(2, 2, "permission"),
            ask(3, 1, "permission"),
        ];

        let grouped = newest_first_by_patch(&asks);

        let ids: Vec<(PatchId, Vec<AskId>)> = grouped
            .iter()
            .map(|(patch, asks)| (*patch, asks.iter().map(|ask| ask.id).collect()))
            .collect();
        assert_eq!(
            ids,
            [
                (patch(1, "running").id, vec![asks[2].id, asks[0].id]),
                (patch(2, "running").id, vec![asks[1].id]),
            ]
        );
    }

    #[gpui::test]
    fn cmd_k_opens_the_queue_over_any_view(cx: &mut TestAppContext) {
        let (rig, cx) = two_patches(cx, vec![ask(1, 1, "permission"), ask(2, 2, "permission")]);
        assert!(!is_open(&rig, cx));

        cx.simulate_keystrokes("cmd-k");

        assert!(is_open(&rig, cx), "open at Home");
        assert_eq!(groups(&rig, cx).iter().map(|g| g.1.len()).sum::<usize>(), 2);
        cx.simulate_keystrokes("escape");
        crate::rail::tests::pick(&rig, 1, cx);

        cx.simulate_keystrokes("cmd-k");

        assert!(is_open(&rig, cx), "open over a patch page");
        assert_eq!(
            groups(&rig, cx).iter().map(|g| g.1.len()).sum::<usize>(),
            2,
            "every open ask, not only the picked patch's"
        );
    }

    #[gpui::test]
    fn the_layer_lists_every_open_ask_newest_first_grouped_by_patch(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 1, "permission"),
            ask(2, 2, "permission"),
            ask(3, 1, "permission"),
        ];
        let (rig, cx) = two_patches(cx, asks.clone());

        cx.simulate_keystrokes("cmd-k");

        assert_eq!(
            groups(&rig, cx),
            [
                (patch(1, "running").id, vec![asks[2].id, asks[0].id]),
                (patch(2, "running").id, vec![asks[1].id]),
            ]
        );
        let layer = layer(&rig, cx);
        assert_eq!(cx.update(|_, cx| layer.read(cx).count(cx)), 3);
    }

    #[gpui::test]
    fn arrows_move_the_selection_and_the_card_follows(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 1, "permission"),
            ask(2, 2, "permission"),
            ask(3, 1, "permission"),
        ];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k");
        assert_eq!(selected(&rig, cx), Some(asks[2].id));

        cx.simulate_keystrokes("down");

        assert_eq!(selected(&rig, cx), Some(asks[0].id));
        assert!(cx.debug_bounds("layer-card").is_some(), "the card is shown");
    }

    #[gpui::test]
    fn an_answer_from_the_layer_sends_it_and_selects_the_next_ask(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 1, "permission"),
            ask(2, 2, "permission"),
            ask(3, 1, "permission"),
        ];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k");

        cx.simulate_keystrokes("enter");

        assert_eq!(
            rig.answers.try_recv().ok(),
            Some(AskAnswer {
                choice: Some("allow".into()),
                ..base(asks[2].id)
            })
        );
        assert_eq!(
            groups(&rig, cx),
            [
                (patch(2, "running").id, vec![asks[1].id]),
                (patch(1, "running").id, vec![asks[0].id]),
            ],
            "the answered ask left the list at once, and p2's ask is now the newest"
        );
        assert_eq!(
            selected(&rig, cx),
            Some(asks[1].id),
            "the row that took its place"
        );
    }

    #[gpui::test]
    fn a_draft_started_on_the_rail_is_there_in_the_layer(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, asks.clone());
        let rail = rail(&rig, cx);
        rail.update_in(cx, |rail, window, cx| rail.focus_draft(window, cx));
        cx.simulate_input("not yet");
        assert_eq!(shown(&rig, cx), Some(asks[0].id));

        cx.simulate_keystrokes("cmd-k");
        let layer = layer(&rig, cx);
        layer.update(cx, |layer, cx| layer.select(asks[0].id, cx));

        assert_eq!(cx.update(|_, cx| layer.read(cx).draft(cx)), "not yet");
        cx.simulate_keystrokes("enter");
        assert_eq!(
            rig.answers.try_recv().ok().map(|answer| answer.ask),
            Some(asks[0].id)
        );
        assert_eq!(shown(&rig, cx), Some(asks[1].id), "the rail dropped it");
        assert_eq!(cx.update(|_, cx| rail.read(cx).notice()), None);
    }

    #[gpui::test]
    fn a_new_ask_does_not_move_the_selection(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k down");
        assert_eq!(selected(&rig, cx), Some(asks[0].id));

        let newer = ask(3, 2, "permission");
        let _ = rig.tell.send(Heard::Asks(vec![
            asks[0].clone(),
            asks[1].clone(),
            newer.clone(),
        ]));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();

        assert_eq!(
            groups(&rig, cx)[0],
            (patch(2, "running").id, vec![newer.id, asks[1].id]),
            "listed first"
        );
        assert_eq!(selected(&rig, cx), Some(asks[0].id));
    }

    #[gpui::test]
    fn esc_goes_back_from_a_sub_form_then_closes(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![ask(1, 1, "next")]);
        cx.simulate_keystrokes("cmd-k");

        cx.simulate_keystrokes("c");
        assert!(cx.debug_bounds("layer-key-Done, keep workdir").is_some());
        cx.simulate_keystrokes("escape");
        assert!(
            cx.debug_bounds("layer-key-Continue").is_some()
                && cx.debug_bounds("layer-key-Done, keep workdir").is_none(),
            "the main form"
        );
        assert!(is_open(&rig, cx));
        cx.simulate_keystrokes("escape");

        assert!(!is_open(&rig, cx));
        assert!(rig.answers.try_recv().is_err());
    }

    #[gpui::test]
    fn esc_never_denies_and_d_does(cx: &mut TestAppContext) {
        let one = ask(1, 1, "permission");
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one.clone()]);

        cx.simulate_keystrokes("escape");
        assert!(
            rig.answers.try_recv().is_err(),
            "the rail: Esc sends nothing"
        );
        cx.simulate_keystrokes("cmd-k escape");
        assert!(
            rig.answers.try_recv().is_err(),
            "the layer: Esc sends nothing"
        );
        assert!(!is_open(&rig, cx));
        cx.simulate_keystrokes("cmd-k d");

        assert_eq!(rig.answers.try_recv().ok(), Some(deny(one.id)));
    }

    #[gpui::test]
    fn cmd_k_opens_the_layer_while_a_terminal_has_focus(cx: &mut TestAppContext) {
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![ask(1, 1, "permission")],
        );
        crate::rail::tests::pick(&rig, 1, cx);
        cx.update(|window, cx| {
            let terminal = rig.shell.read(cx).terminal_focus.clone();
            window.focus(&terminal, cx);
        });

        cx.simulate_keystrokes("cmd-k");

        assert!(is_open(&rig, cx));
    }

    #[gpui::test]
    fn closing_gives_focus_back(cx: &mut TestAppContext) {
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![ask(1, 1, "permission")],
        );
        crate::rail::tests::pick(&rig, 1, cx);
        let terminal = cx.update(|window, cx| {
            let terminal = rig.shell.read(cx).terminal_focus.clone();
            window.focus(&terminal, cx);
            terminal
        });

        cx.simulate_keystrokes("cmd-k");
        assert!(is_open(&rig, cx));
        assert!(!cx.update(|window, _| terminal.is_focused(window)));
        cx.simulate_keystrokes("escape");
        assert!(cx.update(|window, _| terminal.is_focused(window)));

        cx.simulate_keystrokes("cmd-k cmd-k");
        assert!(!is_open(&rig, cx), "⌘K toggles");
        assert!(cx.update(|window, _| terminal.is_focused(window)));
    }

    #[gpui::test]
    fn the_selected_ask_closing_elsewhere_selects_the_next(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k");
        assert_eq!(selected(&rig, cx), Some(asks[1].id));

        let _ = rig.tell.send(Heard::Asks(vec![asks[0].clone()]));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");

        assert_eq!(selected(&rig, cx), Some(asks[0].id));
        assert!(rig.answers.try_recv().is_err(), "the notice took the key");
    }

    /// Clicks the list's row `at` and says which ask it selected.
    fn click_row(rig: &Rig, at: usize, cx: &mut VisualTestContext) -> Option<AskId> {
        let row = cx
            .debug_bounds(Box::leak(format!("layer-row-{at}").into_boxed_str()))
            .expect("the row is drawn");
        cx.simulate_click(row.center(), gpui::Modifiers::none());
        selected(rig, cx)
    }

    #[gpui::test]
    fn the_list_draws_its_rows_in_the_selection_order(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 1, "permission"),
            ask(2, 2, "permission"),
            ask(3, 1, "permission"),
        ];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k");
        let top = cx.debug_bounds("layer-row-0").expect("row 0");
        let next = cx.debug_bounds("layer-row-1").expect("row 1");
        assert!(top.origin.y < next.origin.y, "row 0 is on top");

        let drawn: Vec<Option<AskId>> = (0..3).map(|at| click_row(&rig, at, cx)).collect();

        assert_eq!(
            drawn,
            [Some(asks[2].id), Some(asks[0].id), Some(asks[1].id)],
            "the newest ask on top, its patch's older ask under it, then the other patch"
        );
    }

    #[gpui::test]
    fn a_click_outside_the_panel_reaches_nothing_under_it(cx: &mut TestAppContext) {
        let one = ask(1, 1, "permission");
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one]);
        let allow = cx
            .debug_bounds("ask-key-Allow")
            .expect("the rail's keys are drawn");
        cx.simulate_keystrokes("cmd-k");
        let panel = cx.debug_bounds("layer-panel").expect("the panel is drawn");
        assert!(
            !panel.contains(&allow.center()),
            "the rail's Allow is outside the panel: {allow:?} {panel:?}"
        );

        cx.simulate_click(allow.center(), gpui::Modifiers::none());

        assert!(!is_open(&rig, cx), "a click outside closes the layer");
        assert!(
            rig.answers.try_recv().is_err(),
            "the click did not reach the rail's Allow"
        );
    }

    /// Sets the layer's clock to `second`, moving on with the test executor's clock.
    fn set_now(rig: &Rig, second: i64, cx: &mut VisualTestContext) {
        let layer = layer(rig, cx);
        layer.update(cx, |layer, cx| {
            let executor = cx.background_executor().clone();
            let start = executor.now();
            let clock = move || {
                let gone = executor.now().duration_since(start).as_secs();
                second + i64::try_from(gone).expect("a test's seconds fit")
            };
            layer.set_clock(Rc::new(clock), cx);
        });
        cx.run_until_parked();
    }

    fn ages(rig: &Rig, cx: &mut VisualTestContext) -> Vec<String> {
        let layer = layer(rig, cx);
        cx.update(|_, cx| layer.read(cx).row_ages(cx))
    }

    /// An ask opened at epoch second `at`.
    fn ask_opened(n: u8, at: i64) -> pb_proto::AskView {
        let opened = jiff::Timestamp::from_second(at).expect("a time");
        crate::store::tests::ask_with(
            n,
            1,
            "permission",
            serde_json::json!({ "opened": opened.to_string() }),
        )
    }

    #[test]
    fn an_age_never_reads_below_zero() {
        assert_eq!(age_text(100, 160), "0s");
        assert_eq!(age_text(160, 100), "1m");
    }

    #[gpui::test]
    fn each_layer_row_shows_its_age(cx: &mut TestAppContext) {
        let t = 1_800_000_000;
        let (rig, cx) = two_patches(cx, vec![ask_opened(1, t)]);
        cx.simulate_keystrokes("cmd-k");

        set_now(&rig, t + 90, cx);

        assert!(cx.debug_bounds("layer-row-0-age").is_some());
        assert_eq!(ages(&rig, cx), ["1m"]);
    }

    #[gpui::test]
    fn a_layer_row_age_follows_the_clock(cx: &mut TestAppContext) {
        let t = 1_800_000_000;
        let (rig, cx) = two_patches(cx, vec![ask_opened(1, t)]);
        cx.simulate_keystrokes("cmd-k");
        set_now(&rig, t + 30, cx);
        assert_eq!(ages(&rig, cx), ["30s"]);

        cx.executor()
            .advance_clock(std::time::Duration::from_secs(120));
        cx.run_until_parked();

        assert_eq!(ages(&rig, cx), ["2m"]);
    }

    #[gpui::test]
    fn the_layer_clock_stops_when_the_queue_empties(cx: &mut TestAppContext) {
        let (rig, cx) = two_patches(cx, vec![ask(1, 1, "permission")]);
        cx.simulate_keystrokes("cmd-k");
        let layer = layer(&rig, cx);
        assert!(
            cx.update(|_, cx| layer.read(cx).ticker.is_some()),
            "an open ask runs the clock"
        );

        let _ = rig.tell.send(Heard::Asks(Vec::new()));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();

        assert!(is_open(&rig, cx), "the empty layer stays open");
        assert!(
            cx.update(|_, cx| layer.read(cx).ticker.is_none()),
            "an empty queue stops it"
        );
    }

    #[gpui::test]
    fn each_row_has_a_light_for_its_kind(cx: &mut TestAppContext) {
        let (_rig, cx) = two_patches(cx, vec![ask(1, 1, "permission"), ask(2, 2, "timeout")]);

        cx.simulate_keystrokes("cmd-k");

        assert!(cx.debug_bounds("layer-row-0-light").is_some());
        assert!(cx.debug_bounds("layer-row-1-light").is_some());
        assert_eq!(kind_tone(pb_proto::AskKind::Permission), Tone::NeedsYou);
        assert_eq!(kind_tone(pb_proto::AskKind::Timeout), Tone::Failed);
        assert_eq!(kind_tone(pb_proto::AskKind::Limit), Tone::Failed);
        assert_eq!(kind_tone(pb_proto::AskKind::Idle), Tone::Quiet);
    }

    #[gpui::test]
    fn closing_the_layer_lets_go_of_its_draft(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, asks.clone());
        let answering = cx.read_entity(&rail(&rig, cx), |rail, _| rail.answering());
        cx.simulate_keystrokes("cmd-k");
        assert_eq!(selected(&rig, cx), Some(asks[1].id));
        cx.simulate_keystrokes("tab l a t e r");
        assert_eq!(
            cx.read_entity(&answering, |answering, _| answering.draft(asks[1].id)),
            "later"
        );
        cx.simulate_keystrokes("escape escape");
        assert!(!is_open(&rig, cx));

        let _ = rig.tell.send(Heard::Asks(vec![asks[0].clone()]));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();

        assert_eq!(
            cx.read_entity(&answering, |answering, _| answering.draft(asks[1].id)),
            "",
            "nobody holds the closed ask, so its draft goes"
        );
    }

    #[gpui::test]
    fn an_empty_queue_says_so_and_stays_open(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], Vec::new());

        cx.simulate_keystrokes("cmd-k");

        assert!(is_open(&rig, cx));
        assert!(cx.debug_bounds("layer-empty").is_some(), "No open asks");
    }

    #[gpui::test]
    fn a_refused_delete_is_not_confirmed_from_a_note_in_the_layer(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "next")];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k c 3 enter tab n o");
        assert_eq!(rig.answers.try_iter().count(), 1);

        refuse(&rig, asks[1].id, true, cx);
        assert_eq!(selected(&rig, cx), Some(asks[0].id));
        cx.simulate_keystrokes("t enter");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");

        let sent: Vec<_> = rig.answers.try_iter().collect();
        assert_eq!(sent, [noted(asks[0].id, "not")]);
        assert_eq!(selected(&rig, cx), Some(asks[1].id));
        cx.simulate_keystrokes("3 enter");
        let again: Vec<_> = rig.answers.try_iter().collect();
        assert_eq!(again.len(), 1, "the keys work on the card");
        assert!(!again[0].confirm);
    }

    #[gpui::test]
    fn a_refusal_in_the_layer_waits_until_the_note_is_sent(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k d tab n o");
        assert_eq!(rig.answers.try_iter().count(), 1);

        refuse(&rig, asks[1].id, false, cx);
        let layer = layer(&rig, cx);
        assert_eq!(
            cx.update(|_, cx| layer.read(cx).said(cx)).as_deref(),
            Some("Your answer to patch-2 was refused. It comes up after this ask.")
        );
        cx.simulate_keystrokes("t enter");

        let sent: Vec<_> = rig.answers.try_iter().collect();
        assert_eq!(sent, [noted(asks[0].id, "not")]);
        assert_eq!(selected(&rig, cx), Some(asks[1].id));
    }

    #[gpui::test]
    fn a_row_picked_while_a_refusal_waits_keeps_the_card(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 1, "permission"),
            ask(2, 1, "permission"),
            ask(3, 2, "permission"),
        ];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k d tab n o");
        let on = selected(&rig, cx);
        refuse(&rig, asks[2].id, false, cx);
        let other = asks[..2]
            .iter()
            .map(|one| one.id)
            .find(|id| Some(*id) != on);
        let layer = layer(&rig, cx);

        layer.update(cx, |layer, cx| layer.select(other.expect("an ask"), cx));
        cx.run_until_parked();

        assert_eq!(selected(&rig, cx), other);
    }

    #[gpui::test]
    fn a_held_enter_answers_one_ask_in_the_layer(cx: &mut TestAppContext) {
        for keys in ["cmd-k enter", "cmd-k tab n o enter"] {
            let asks = vec![ask(1, 1, "permission"), ask(2, 2, "permission")];
            let (rig, cx) = two_patches(cx, asks);
            cx.simulate_keystrokes(keys);
            hold_enter(cx);
            assert_eq!(rig.answers.try_iter().count(), 1, "{keys}");
        }
    }

    #[gpui::test]
    fn tab_in_the_layer_without_a_draft_box_keeps_the_keys(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "limit")];
        let (rig, cx) = two_patches(cx, asks.clone());

        cx.simulate_keystrokes("cmd-k tab");
        cx.run_until_parked();
        cx.simulate_keystrokes("down d");

        assert_eq!(rig.answers.try_recv().ok(), Some(deny(asks[0].id)));
    }

    #[gpui::test]
    fn a_refused_delete_declined_in_the_layer_is_not_armed_on_the_rail(cx: &mut TestAppContext) {
        // Without a note, and with one on the other ask that made the refusal wait.
        for (before, after) in [("cmd-k", "escape"), ("tab n o escape cmd-k", "d")] {
            let asks = vec![ask(1, 1, "permission"), ask(2, 2, "next")];
            let (rig, cx) = two_patches(cx, asks.clone());
            cx.simulate_keystrokes(before);
            cx.run_until_parked();
            cx.simulate_keystrokes("c 3 enter");
            assert_eq!(rig.answers.try_iter().count(), 1, "the delete went out");
            refuse(&rig, asks[1].id, true, cx);
            cx.simulate_keystrokes(after);
            cx.run_until_parked();
            cx.simulate_keystrokes("escape escape");
            cx.run_until_parked();
            assert!(!is_open(&rig, cx));

            cx.simulate_keystrokes("enter");

            let confirmed = rig.answers.try_iter().filter(|sent| sent.confirm).count();
            assert_eq!(confirmed, 0, "{before}");
        }
    }

    #[gpui::test]
    fn a_waiting_refusal_answered_elsewhere_leaves_no_later_one_to_take_a_note(
        cx: &mut TestAppContext,
    ) {
        let asks = vec![
            ask(1, 1, "permission"),
            ask(2, 1, "permission"),
            ask(3, 2, "permission"),
        ];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k d");
        let first = rig.answers.try_recv().expect("an answer").ask;
        cx.simulate_keystrokes("d");
        let second = rig.answers.try_recv().expect("an answer").ask;
        cx.simulate_keystrokes("tab n o");
        let on = selected(&rig, cx);
        refuse(&rig, first, false, cx);
        let left = asks.iter().filter(|one| one.id != first).cloned().collect();
        let _ = rig.tell.send(Heard::Asks(left));
        refuse(&rig, second, false, cx);
        assert_eq!(selected(&rig, cx), on);

        cx.simulate_keystrokes("t enter");

        let sent: Vec<_> = rig.answers.try_iter().collect();
        assert_eq!(sent, [noted(on.expect("an ask"), "not")]);
        assert_eq!(selected(&rig, cx), Some(second));
    }

    #[gpui::test]
    fn a_delete_sent_from_the_rail_and_declined_in_the_layer_is_not_armed(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "next"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("c 3 enter cmd-k");
        cx.run_until_parked();
        assert_eq!(rig.answers.try_iter().count(), 1, "the delete went out");
        refuse(&rig, asks[0].id, true, cx);
        assert_eq!(
            selected(&rig, cx),
            Some(asks[0].id),
            "the queue asks how to close"
        );
        cx.simulate_keystrokes("escape escape");
        cx.run_until_parked();
        assert!(!is_open(&rig, cx));

        cx.simulate_keystrokes("enter");

        let confirmed = rig.answers.try_iter().filter(|sent| sent.confirm).count();
        assert_eq!(confirmed, 0);
    }

    #[gpui::test]
    fn a_waiting_delete_closed_elsewhere_leaves_the_next_one_its_question(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 1, "next"),
            ask(2, 2, "permission"),
            ask(3, 2, "next"),
        ];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("c 3 enter tab n o");
        assert_eq!(rig.answers.try_iter().count(), 1);
        refuse(&rig, asks[0].id, true, cx);
        let _ = rig.tell.send(Heard::Asks(asks[1..].to_vec()));
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(shown(&rig, cx), Some(asks[2].id));
        cx.simulate_keystrokes("escape c 3 enter");
        cx.run_until_parked();
        assert_eq!(rig.answers.try_iter().count(), 2, "the note and a delete");

        refuse(&rig, asks[2].id, true, cx);
        cx.simulate_keystrokes("enter");

        let confirmed = rig.answers.try_iter().filter(|sent| sent.confirm).count();
        assert_eq!(confirmed, 1, "the rail that sent it asks to confirm");
    }

    #[gpui::test]
    fn enter_held_through_a_refused_delete_does_not_confirm_it(cx: &mut TestAppContext) {
        for keys in ["c 3 enter", "cmd-k c 3 enter"] {
            let next = ask(1, 1, "next");
            let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![next.clone()]);
            cx.simulate_keystrokes(keys);
            assert_eq!(rig.answers.try_iter().count(), 1, "the delete went out");
            refuse(&rig, next.id, true, cx);

            hold_enter(cx);
            assert_eq!(rig.answers.try_iter().count(), 0, "{keys}");

            cx.simulate_keystrokes("enter");
            let confirmed = rig.answers.try_iter().filter(|sent| sent.confirm).count();
            assert_eq!(confirmed, 1, "{keys}: a new press confirms");
        }
    }

    #[gpui::test]
    fn a_delete_left_in_the_layer_without_esc_is_not_armed_on_the_rail(cx: &mut TestAppContext) {
        // ⌘K takes the queue down; ↓ steps to another ask first.
        for leave in ["cmd-k", "down cmd-k", "up cmd-k"] {
            let asks = vec![
                ask(1, 1, "next"),
                ask(2, 2, "permission"),
                ask(3, 2, "permission"),
            ];
            let (rig, cx) = two_patches(cx, asks.clone());
            cx.simulate_keystrokes("c 3 enter cmd-k");
            cx.run_until_parked();
            assert_eq!(rig.answers.try_iter().count(), 1, "the delete went out");
            refuse(&rig, asks[0].id, true, cx);
            assert_eq!(selected(&rig, cx), Some(asks[0].id));

            cx.simulate_keystrokes(leave);
            cx.run_until_parked();
            assert!(!is_open(&rig, cx));
            assert_eq!(shown(&rig, cx), Some(asks[0].id));
            cx.simulate_keystrokes("enter");

            let confirmed = rig.answers.try_iter().filter(|sent| sent.confirm).count();
            assert_eq!(confirmed, 0, "{leave}");
        }
    }
}
