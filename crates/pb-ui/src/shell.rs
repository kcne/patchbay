//! The window: renders any layout tree, with the store behind the panels.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, ScrollHandle, StatefulInteractiveElement,
    Styled, Window, actions, deferred, div, point, px,
};
use gpui_component::resizable::{h_resizable, resizable_panel, v_resizable};
use pb_proto::{AskAnswer, PatchId, RunKey, StepId, TerminalId};
use pb_theme::Theme;

use crate::components::{GroupHead, PatchRow, TitleBar};
use crate::graph::page_graph;
use crate::layer::{AskLayer, LayerEvent};
use crate::layout::{Background, Node, Panel, Size, Slot, instrument};
use crate::page::{PatchHeader, WorkflowGraph};
use crate::rail::{AskRail, RailEvent};
use crate::review::{ReviewCall, ReviewEvent, ReviewPage};
use crate::session::{Picked, SessionPane, TerminalCall, picked_run};
use crate::skin::{tokens, typeset};
use crate::store::{Heard, Step, Store};

actions!(
    patchbay,
    [
        SelectNext,
        SelectPrevious,
        FitGraph,
        FocusTerminal,
        GoHome,
        LeaveTerminal,
        NextAsk,
        PreviousAsk,
        ToggleQueue
    ]
);

/// Keys that work without a mouse.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        // A terminal with focus takes the arrows for its program.
        gpui::KeyBinding::new("down", SelectNext, Some("Shell && !terminal")),
        gpui::KeyBinding::new("up", SelectPrevious, Some("Shell && !terminal")),
        gpui::KeyBinding::new("cmd-0", FitGraph, Some("Shell")),
        gpui::KeyBinding::new("cmd-left", GoHome, Some("Shell")),
        // ⏎ goes into the terminal when no card has the key; ⌘⇧E comes back out.
        gpui::KeyBinding::new("enter", FocusTerminal, Some("Shell && !terminal")),
        gpui::KeyBinding::new("cmd-shift-e", LeaveTerminal, None),
        // The queue opens over any view, a terminal's focus included.
        gpui::KeyBinding::new("cmd-k", ToggleQueue, None),
        // The card's own context is deeper than the shell's, so ↑ ↓ step asks there.
        gpui::KeyBinding::new("down", NextAsk, Some("AskRail")),
        gpui::KeyBinding::new("up", PreviousAsk, Some("AskRail")),
        gpui::KeyBinding::new("down", NextAsk, Some("AskLayer")),
        gpui::KeyBinding::new("up", PreviousAsk, Some("AskLayer")),
    ]);
}

pub struct Shell {
    pub(crate) store: Entity<Store>,
    tree: Node,
    pub(crate) focus: FocusHandle,
    pub(crate) rail: Entity<AskRail>,
    /// The ask queue layer (⌘K), while it is open.
    pub(crate) layer: Option<Entity<crate::layer::AskLayer>>,
    /// Where the terminal pane's focus lives; the rail's keys stand down while it has focus.
    pub(crate) terminal_focus: FocusHandle,
    /// Carries the rail's answers to the daemon link.
    pub(crate) answers: Option<Sender<AskAnswer>>,
    /// Tells the daemon link which patch the page follows.
    watch: Option<Sender<PatchId>>,
    /// The review page, in the patch page's place while it is open.
    pub(crate) review: Option<Entity<ReviewPage>>,
    /// A run the rail asked to review, opened at the next frame, which has the window.
    opening: Option<(PatchId, RunKey)>,
    /// Carries the Patch menu's calls to the daemon link.
    pub(crate) commands: Option<Sender<pb_proto::Method>>,
    /// Carries the review page's reads to the daemon link.
    pub(crate) reviews: Option<Sender<ReviewCall>>,
    /// Carries the session panes' watching, typing and resizing to the daemon link.
    pub(crate) terminals: Option<Sender<TerminalCall>>,
    /// A session pane for every terminal the page has shown, so one comes back as it was.
    panes: HashMap<TerminalId, Entity<SessionPane>>,
    /// The terminal the page shows now.
    shown: Option<TerminalId>,
    /// The run picked by hand: it beats the picked step.
    picked_run: Option<RunKey>,
    /// The step the graph outlines: view state, cleared when the pick moves.
    pub(crate) picked_step: Option<StepId>,
    graph_scroll: ScrollHandle,
    /// The whole graph shrunk into its panel, as each patch is first shown
    /// and through resizes; ⌘0 toggles it with the graph at its size.
    graph_fitted: bool,
}

impl Shell {
    pub fn new(
        cx: &mut Context<'_, Self>,
        heard: Receiver<Heard>,
        watch: Sender<PatchId>,
        answers: Sender<AskAnswer>,
        terminals: Sender<TerminalCall>,
        reviews: Sender<ReviewCall>,
    ) -> Self {
        let mut shell = Self::with_tree(cx, heard, Some(watch), instrument());
        shell.answers = Some(answers);
        shell.terminals = Some(terminals);
        shell.reviews = Some(reviews);
        shell
    }

    /// The shell over any layout tree; `new` uses the Instrument layout.
    pub(crate) fn with_tree(
        cx: &mut Context<'_, Self>,
        heard: Receiver<Heard>,
        watch: Option<Sender<PatchId>>,
        tree: Node,
    ) -> Self {
        let store = cx.new(|_| Store::default());
        let rail = cx.new(|cx| AskRail::new(store.clone(), cx));
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        // Opening the review page needs a window, which there is none of here:
        // the next frame does it.
        cx.subscribe(&rail, |shell, _, event: &RailEvent, cx| match event {
            RailEvent::Answer(answer) => shell.send(answer),
            RailEvent::Home => shell.go_home(cx),
            RailEvent::PickStep(step) => shell.pick_step(step.clone(), cx),
            RailEvent::Review(patch, run) => {
                shell.opening = Some((*patch, run.clone()));
                cx.notify();
            }
        })
        .detach();
        // The link thread is not gpui's: poll its channel on the foreground executor.
        cx.spawn(async move |this, cx| {
            loop {
                while let Ok(item) = heard.try_recv() {
                    let applied = this.update(cx, |shell, cx| {
                        let item = match item {
                            Heard::Terminal { terminal, frame } => {
                                if let Some(pane) = shell.panes.get(&terminal) {
                                    pane.update(cx, |pane, cx| pane.feed(&frame, cx));
                                }
                                return;
                            }
                            Heard::Refused {
                                terminal,
                                code,
                                why,
                            } => {
                                if let Some(pane) = shell.panes.get(&terminal) {
                                    pane.update(cx, |pane, cx| pane.refused(code, why, cx));
                                }
                                return;
                            }
                            Heard::Diff { patch, run, result } => {
                                if let Some(page) = &shell.review {
                                    page.update(cx, |page, cx| {
                                        page.heard_diff(patch, run, result, cx);
                                    });
                                }
                                return;
                            }
                            Heard::Handoff { patch, run, result } => {
                                if let Some(page) = &shell.review {
                                    page.update(cx, |page, cx| {
                                        page.heard_handoff(patch, run, result, cx);
                                    });
                                }
                                return;
                            }
                            item => item,
                        };
                        // Reads made while the daemon was away are lost.
                        if let (Heard::Back, Some(page)) = (&item, &shell.review) {
                            page.update(cx, |page, cx| page.refetch(cx));
                        }
                        let moved = shell.store.update(cx, |store, cx| {
                            let before = store.pick;
                            store.hear(item);
                            cx.notify();
                            store.pick != before
                        });
                        // The list moves the pick when the picked patch leaves it.
                        if moved {
                            shell.pick_moved(cx);
                        }
                        shell.sync_pane(cx);
                        shell.sync_review_session(cx);
                    });
                    if applied.is_err() {
                        return;
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
            }
        })
        .detach();
        Self {
            store,
            tree,
            focus: cx.focus_handle(),
            rail,
            layer: None,
            terminal_focus: cx.focus_handle(),
            answers: None,
            watch,
            terminals: None,
            review: None,
            reviews: None,
            commands: None,
            opening: None,
            panes: HashMap::new(),
            shown: None,
            picked_run: None,
            picked_step: None,
            graph_scroll: ScrollHandle::new(),
            graph_fitted: true,
        }
    }

    /// The terminal the session pane shows now.
    #[cfg(test)]
    pub(crate) fn shown_terminal(&self) -> Option<TerminalId> {
        self.shown
    }

    /// The session pane showing now.
    pub(crate) fn session_pane(&self) -> Option<Entity<SessionPane>> {
        self.panes.get(&self.shown?).cloned()
    }

    /// Shows the run's terminal: a pick from the rail's runs beats the picked step.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the rail's run lines call it once they pick")
    )]
    pub(crate) fn pick_run(&mut self, run: RunKey, cx: &mut Context<'_, Self>) {
        self.picked_run = Some(run);
        self.sync_pane(cx);
    }

    /// The page shows the terminal of the picked run, step or patch, with a pane of its own.
    fn sync_pane(&mut self, cx: &mut Context<'_, Self>) {
        let before = self.shown;
        self.show_picked_pane(cx);
        if before != self.shown
            && let Some(pane) = before.and_then(|terminal| self.panes.get(&terminal))
        {
            pane.update(cx, |pane, _| pane.hidden());
        }
    }

    fn show_picked_pane(&mut self, cx: &mut Context<'_, Self>) {
        let picked =
            self.store.read(cx).page().and_then(|view| {
                picked_run(view, self.picked_step.as_ref(), self.picked_run.as_ref())
            });
        let Some(picked) = picked else {
            self.shown = None;
            cx.notify();
            return;
        };
        let terminal = picked.terminal;
        self.pane_for(picked, cx);
        self.shown = Some(terminal);
        cx.notify();
    }

    /// The session pane of `picked`'s terminal: the one the page has, else a new one.
    fn pane_for(&mut self, picked: Picked, cx: &mut Context<'_, Self>) -> Entity<SessionPane> {
        let terminal = picked.terminal;
        if let Some(pane) = self.panes.get(&terminal) {
            pane.update(cx, |pane, cx| pane.set_picked(picked, cx));
            return pane.clone();
        }
        let calls = self.terminals.clone();
        let pane = cx.new(|cx| SessionPane::new(picked, calls, cx));
        self.panes.insert(terminal, pane.clone());
        pane
    }

    /// Gives the review page the session pane of the run it reviews, once the
    /// patch's view says which terminal that is; a run without one gets none.
    fn sync_review_session(&mut self, cx: &mut Context<'_, Self>) {
        let Some(page) = self.review.clone() else {
            return;
        };
        let (patch, reviewed) = page.read(cx).target();
        let picked = self
            .store
            .read(cx)
            .view(patch)
            .and_then(|view| picked_run(view, None, Some(&reviewed)));
        let pane = picked.map(|picked| self.pane_for(picked, cx));
        page.update(cx, |page, cx| page.set_session(pane, cx));
    }

    /// ⏎ with nothing else taking it: into the terminal, if there is one.
    fn focus_pane(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // The review page hides the terminal.
        match self.session_pane().filter(|_| self.review.is_none()) {
            Some(pane) => {
                let focus = pane.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            }
            None => cx.propagate(),
        }
    }

    /// Focus is in a terminal: the patch page's, or the review page's Session tab.
    fn in_terminal(&self, window: &Window, cx: &App) -> bool {
        self.terminal_focus.contains_focused(window, cx)
            || self
                .review
                .as_ref()
                .is_some_and(|page| page.read(cx).session_focused(window, cx))
    }

    /// ⌘⇧E: focus goes back to the shell, and keys are the app's again.
    fn leave_terminal(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // On the review page, the page's keys come back, not the shell's.
        let focus = match &self.review {
            Some(page) => page.read(cx).focus_handle(cx),
            None => self.focus.clone(),
        };
        window.focus(&focus, cx);
    }

    fn send(&self, answer: &AskAnswer) {
        if let Some(answers) = &self.answers {
            let _ = answers.send(answer.clone());
        }
    }

    /// Opens the review page on `run`, in the patch page's place, and gives it
    /// the keys.
    fn open_review(
        &mut self,
        patch: PatchId,
        run: RunKey,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.store.read(cx).pick != Some(patch) {
            self.pick(patch, cx);
        }
        self.close_review(cx);
        let store = self.store.clone();
        let answering = self.rail.read(cx).answering();
        let calls = self.reviews.clone();
        let page = cx.new(|cx| ReviewPage::new(store, answering, calls, patch, run, window, cx));
        cx.subscribe_in(
            &page,
            window,
            |shell, _, event: &ReviewEvent, window, cx| match event {
                ReviewEvent::Answer(answer) => shell.send(answer),
                ReviewEvent::Close => {
                    shell.close_review(cx);
                    window.focus(&shell.focus, cx);
                }
            },
        )
        .detach();
        if let Some(pane) = self.session_pane() {
            pane.update(cx, |pane, _| pane.hidden());
        }
        let focus = page.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.review = Some(page);
        self.sync_review_session(cx);
        cx.notify();
    }

    /// The patch page comes back.
    pub(crate) fn close_review(&mut self, cx: &mut Context<'_, Self>) {
        let Some(page) = self.review.take() else {
            return;
        };
        // Its Session tab's pane is out of sight now.
        page.update(cx, |page, cx| page.hide_session(cx));
        // A draft only the page kept can go.
        let answering = self.rail.read(cx).answering();
        answering.update(cx, |answering, cx| {
            answering.hold("review", None);
            cx.notify();
        });
        cx.notify();
    }

    /// ⌘K: opens the ask queue over the view, or takes it down.
    fn toggle_queue(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.layer.is_some() {
            self.close_queue(window, cx);
            return;
        }
        let back_to = window.focused(cx);
        let answering = self.rail.read(cx).answering();
        let store = self.store.clone();
        let layer = cx.new(|cx| AskLayer::new(store, answering, back_to, cx));
        cx.subscribe_in(
            &layer,
            window,
            |shell, _, event: &LayerEvent, window, cx| match event {
                LayerEvent::Answer(answer) => shell.send(answer),
                LayerEvent::Close => shell.close_queue(window, cx),
                LayerEvent::Review(patch, run) => {
                    shell.close_queue(window, cx);
                    shell.open_review(*patch, run.clone(), window, cx);
                }
            },
        )
        .detach();
        let focus = layer.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.layer = Some(layer);
        cx.notify();
    }

    /// Takes the queue down and gives the focus back to where it was.
    fn close_queue(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(layer) = self.layer.take() else {
            return;
        };
        // The closed layer holds no ask: a draft only it kept can go.
        let answering = self.rail.read(cx).answering();
        answering.update(cx, |answering, cx| {
            answering.hold("layer", None);
            cx.notify();
        });
        let back = layer
            .read(cx)
            .back_to
            .clone()
            .unwrap_or_else(|| self.focus.clone());
        window.focus(&back, cx);
        cx.notify();
    }

    fn step(&mut self, step: Step, cx: &mut Context<'_, Self>) {
        self.store.update(cx, |store, cx| {
            store.move_pick(step);
            cx.notify();
        });
        self.pick_moved(cx);
    }

    pub(crate) fn pick(&mut self, id: PatchId, cx: &mut Context<'_, Self>) {
        self.store.update(cx, |store, cx| {
            store.pick = Some(id);
            cx.notify();
        });
        self.pick_moved(cx);
    }

    /// Home: no patch picked, the rail shows the queue of every patch.
    pub(crate) fn go_home(&mut self, cx: &mut Context<'_, Self>) {
        self.store.update(cx, |store, cx| {
            store.pick = None;
            cx.notify();
        });
        self.picked_step = None;
        self.picked_run = None;
        self.close_review(cx);
        self.sync_pane(cx);
    }

    /// A click on a step of the graph: outlines it, and answers the Go to step
    /// picker when the card has it open on this patch's ask.
    pub(crate) fn pick_step(&mut self, step: StepId, cx: &mut Context<'_, Self>) {
        if let Some(patch) = self.store.read(cx).pick {
            self.rail
                .update(cx, |rail, cx| rail.step_picked(patch, &step, cx));
        }
        self.picked_step = Some(step);
        self.picked_run = None;
        self.close_review(cx);
        self.sync_pane(cx);
    }

    /// The page follows the picked patch: the link subscribes to it, the
    /// step outline starts over, and its graph opens fitted from its start.
    fn pick_moved(&mut self, cx: &mut Context<'_, Self>) {
        self.close_review(cx);
        self.picked_step = None;
        self.picked_run = None;
        self.graph_fitted = true;
        self.graph_scroll.set_offset(point(px(0.0), px(0.0)));
        if let (Some(watch), Some(pick)) = (&self.watch, self.store.read(cx).pick) {
            let _ = watch.send(pick);
        }
        self.sync_pane(cx);
    }

    /// ⌘0: the whole graph in its panel, or back to its size from its start.
    fn fit_graph(&mut self, cx: &mut Context<'_, Self>) {
        self.graph_fitted = !self.graph_fitted;
        self.graph_scroll.set_offset(point(px(0.0), px(0.0)));
        cx.notify();
    }

    /// `path` is the slot indices from the root: it names each resizable group.
    fn node(
        &self,
        node: &Node,
        path: &[usize],
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        match node {
            Node::Block(panel) => div()
                .size_full()
                .debug_selector(|| format!("panel-{panel:?}"))
                .child(self.panel(*panel, theme, cx))
                .into_any_element(),
            Node::Row(slots) => self.slots(slots, true, path, theme, cx),
            Node::Column(slots) => self.slots(slots, false, path, theme, cx),
        }
    }

    fn slots(
        &self,
        slots: &[Slot],
        row: bool,
        path: &[usize],
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let child_path = |index: usize| [path, &[index]].concat();
        if slots.iter().any(|slot| slot.resizable) {
            let id = group_id(path);
            let mut group = if row {
                h_resizable(id)
            } else {
                v_resizable(id)
            };
            for (index, slot) in slots.iter().enumerate() {
                let mut panel = resizable_panel();
                if let Size::Px(px_size) = slot.size {
                    panel = panel.size(px(px_size));
                }
                if slot.min.is_some() || slot.max.is_some() {
                    let min = px(slot.min.unwrap_or(0.0));
                    let max = px(slot.max.unwrap_or(f32::MAX / 4.0));
                    panel = panel.size_range(min..max);
                }
                group = group.child(panel.child(self.slot(slot, &child_path(index), theme, cx)));
            }
            return group.into_any_element();
        }
        let mut flex = div().size_full().flex();
        if !row {
            flex = flex.flex_col();
        }
        for (index, slot) in slots.iter().enumerate() {
            let cell = self.slot(slot, &child_path(index), theme, cx);
            let mut cell = match slot.size {
                Size::Px(size) if row => div().w(px(size)).h_full().flex_none().child(cell),
                Size::Px(size) => div().h(px(size)).w_full().flex_none().child(cell),
                // Zero minimums let a weighted cell shrink, so a long list
                // scrolls inside it instead of growing it.
                Size::Weight(weight) => div()
                    .flex_grow(weight)
                    .flex_basis(px(0.0))
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .size_full()
                    .child(cell),
            };
            if let Some(min) = slot.min {
                cell = if row {
                    cell.min_w(px(min))
                } else {
                    cell.min_h(px(min))
                };
            }
            if let Some(max) = slot.max {
                cell = if row {
                    cell.max_w(px(max))
                } else {
                    cell.max_h(px(max))
                };
            }
            flex = flex.child(cell);
        }
        flex.into_any_element()
    }

    fn slot(
        &self,
        slot: &Slot,
        path: &[usize],
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let ground = match slot.background {
            Background::Ground => theme.bg_ground,
            Background::Panel => theme.bg_panel,
            Background::Well => theme.bg_well,
        };
        div()
            .size_full()
            .bg(ground)
            .child(self.node(&slot.node, path, theme, cx))
            .into_any_element()
    }

    fn panel(&self, panel: Panel, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        if panel == Panel::PatchList {
            return self.patch_list(theme, cx);
        }
        let store = self.store.read(cx);
        match panel {
            Panel::TitleBar => {
                TitleBar::new(store.counts(), store.repo_label(), store.link.clone())
                    .theme(theme.clone())
                    .into_any_element()
            }
            Panel::PatchList => unreachable!("handled above"),
            Panel::PatchPage => self.page(theme, cx),
            Panel::AskRail => self.rail.clone().into_any_element(),
        }
    }
}

impl Shell {
    fn patch_list(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let groups = self.store.read(cx).groups();
        let pick = self.store.read(cx).pick;
        let mut list = div()
            .id("patch-list")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .pb(px(pb_theme::SPACE_2));
        for group in groups {
            list = list.child(GroupHead::new(group.kind, group.patches.len()).theme(theme.clone()));
            for patch in &group.patches {
                let id = patch.id;
                list = list.child(
                    PatchRow::new(patch, group.kind)
                        .picked(pick == Some(id))
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            // The arrows move the pick again, even after ⌘← gave them to the card.
                            window.focus(&shell.focus, cx);
                            shell.pick(id, cx);
                        }))
                        .theme(theme.clone()),
                );
            }
        }
        // The Home row stays put above the list as it scrolls.
        div()
            .size_full()
            .flex()
            .flex_col()
            .pt(px(pb_theme::SPACE_2))
            .child(self.home_row(theme, cx))
            .child(list)
            .into_any_element()
    }

    /// The pinned Home row: the queue of every patch, with the open-ask count.
    fn home_row(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let store = self.store.read(cx);
        let total = store.open_total();
        let at_home = store.pick.is_none();
        let (hover, wash) = (theme.bg_hover, theme.bg_selected);
        typeset(div(), pb_theme::BODY)
            .id("home-row")
            .debug_selector(|| "home-row".to_string())
            .h(px(pb_theme::SIZE_ROW))
            .px(px(pb_theme::SPACE_3))
            .flex()
            .items_center()
            .gap(px(pb_theme::SPACE_2))
            .rounded(px(pb_theme::RADIUS_1))
            .when(at_home, |row| row.bg(wash))
            .hover(|row| row.bg(hover))
            .text_color(if at_home { theme.text_1 } else { theme.text_2 })
            .on_click(cx.listener(|shell, _, window, cx| {
                shell.go_home(cx);
                shell
                    .rail
                    .update(cx, |rail, cx| rail.focus_card(window, cx));
            }))
            .child(div().flex_1().child("Home"))
            .when(total > 0, |row| {
                row.child(
                    typeset(div(), pb_theme::MONO_XS)
                        .text_color(theme.needs_you)
                        .child(total.to_string()),
                )
            })
            .into_any_element()
    }

    /// The picked patch's page: header, workflow graph, and an empty state
    /// where the terminal goes.
    fn page(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        if let Some(review) = &self.review {
            return review.clone().into_any_element();
        }
        let store = self.store.read(cx);
        let Some(summary) = store
            .pick
            .and_then(|pick| store.patches.iter().find(|patch| patch.id == pick))
        else {
            return empty(theme, "Pick a patch to see it here.");
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| {
                i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
            });
        let mut page = div()
            .size_full()
            .flex()
            .flex_col()
            .child(PatchHeader::new(summary, now).theme(theme.clone()));
        if let Some(view) = store.page() {
            page = page.child(
                WorkflowGraph::new(page_graph(view))
                    .picked(self.picked_step.clone())
                    .scroll(&self.graph_scroll)
                    .fitted(self.graph_fitted)
                    .on_pick(cx.listener(|shell, step: &StepId, _, cx| {
                        shell.pick_step(step.clone(), cx);
                    }))
                    .theme(theme.clone()),
            );
        }
        page.child(
            div()
                .flex_1()
                .track_focus(&self.terminal_focus)
                // A click anywhere else takes the keys back to the app.
                .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                    if this.terminal_focus.contains_focused(window, cx) {
                        this.leave_terminal(window, cx);
                    }
                }))
                .child(match self.session_pane() {
                    Some(pane) => div().size_full().child(pane).into_any_element(),
                    None => empty(theme, "The terminal opens here."),
                }),
        )
        .into_any_element()
    }
}

/// The id of a resizable group.
fn group_id(path: &[usize]) -> String {
    let path: Vec<String> = path.iter().map(ToString::to_string).collect();
    format!("slots-{}", path.join("."))
}

fn empty(theme: &Theme, text: &str) -> AnyElement {
    typeset(div(), pb_theme::SMALL)
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme.text_3)
        .child(text.to_string())
        .into_any_element()
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if let Some((patch, run)) = self.opening.take() {
            cx.defer_in(window, move |shell, window, cx| {
                shell.open_review(patch, run, window, cx);
            });
        }
        let theme = tokens(cx);
        let tree = self.tree.clone();
        // A terminal with focus gets every key, ⏎ included.
        let inside = self.in_terminal(window, cx);
        div()
            .key_context(if inside { "Shell terminal" } else { "Shell" })
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(Step::Down, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(Step::Up, cx)))
            .on_action(
                cx.listener(|this, _: &ToggleQueue, window, cx| this.toggle_queue(window, cx)),
            )
            .on_action(cx.listener(|this, _: &FitGraph, _, cx| this.fit_graph(cx)))
            .on_action(
                cx.listener(|this, _: &FocusTerminal, window, cx| this.focus_pane(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &LeaveTerminal, window, cx| this.leave_terminal(window, cx)),
            )
            .on_action(cx.listener(|this, _: &GoHome, window, cx| {
                this.go_home(cx);
                this.rail.update(cx, |rail, cx| rail.focus_card(window, cx));
            }))
            .on_action(cx.listener(|this, _: &NextAsk, _, cx| {
                this.rail.update(cx, |rail, cx| rail.step(Step::Down, cx));
            }))
            .on_action(cx.listener(|this, _: &PreviousAsk, _, cx| {
                this.rail.update(cx, |rail, cx| rail.step(Step::Up, cx));
            }))
            // The ask card's keys; a terminal that has focus keeps them for itself.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.layer.is_none() && !this.in_terminal(window, cx) {
                    this.rail
                        .update(cx, |rail, cx| rail.key_down(event, window, cx));
                }
            }))
            .relative()
            .size_full()
            .bg(theme.bg_ground)
            .child(self.node(&tree, &[], &theme, cx))
            .children(self.layer.clone().map(deferred))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use pb_proto::PatchSummary;

    use super::*;
    use crate::store::tests::patch;

    fn slot(node: Node, size: Size) -> Slot {
        Slot {
            node,
            size,
            min: None,
            max: None,
            resizable: false,
            background: Background::Ground,
        }
    }

    /// A shell in a test window over `tree`, after the store heard `patches`.
    fn open(
        cx: &mut TestAppContext,
        tree: Node,
        patches: Vec<PatchSummary>,
    ) -> (Entity<Shell>, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(patches));
        let (shell, cx) = cx.add_window_view(|_, cx| Shell::with_tree(cx, heard, None, tree));
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        (shell, cx)
    }

    fn picked(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Option<String> {
        cx.update(|_, cx| {
            let store = shell.read(cx).store.read(cx);
            store
                .pick
                .and_then(|id| store.patches.iter().find(|p| p.id == id))
                .map(|p| p.name.clone())
        })
    }

    #[gpui::test]
    fn another_tree_renders_with_no_shell_change(cx: &mut TestAppContext) {
        let tree = Node::Row(vec![
            slot(Node::Block(Panel::AskRail), Size::Weight(1.0)),
            slot(
                Node::Column(vec![
                    slot(Node::Block(Panel::PatchList), Size::Weight(1.0)),
                    slot(Node::Block(Panel::TitleBar), Size::Px(40.0)),
                ]),
                Size::Weight(2.0),
            ),
        ]);

        let (_shell, cx) = open(cx, tree, vec![patch(1, "running"), patch(2, "needs-you")]);

        let rail = cx
            .debug_bounds("panel-AskRail")
            .expect("the ask rail is drawn");
        let list = cx
            .debug_bounds("panel-PatchList")
            .expect("the list is drawn");
        let bar = cx
            .debug_bounds("panel-TitleBar")
            .expect("the title bar is drawn");
        let row = cx
            .debug_bounds("patch-row-patch-1")
            .expect("a row is drawn");
        assert!(rail.right() <= list.left(), "the rail is left of the list");
        assert!(
            list.bottom() <= bar.top(),
            "the title bar is under the list"
        );
        assert!(list.contains(&row.center()), "the row is in the list");
    }

    #[gpui::test]
    fn a_picked_patch_shows_its_header_and_graph(cx: &mut TestAppContext) {
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(vec![crate::store::tests::patch(
            1, "running",
        )]));
        let _ = tell.send(Heard::Patch(Box::new(crate::graph::tests::ship_view())));
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (shell, cx) =
            cx.add_window_view(|_, cx| Shell::with_tree(cx, heard, None, instrument()));
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("workflow-graph").is_none());

        cx.simulate_keystrokes("down");

        assert!(cx.debug_bounds("patch-header").is_some());
        assert!(cx.debug_bounds("workflow-graph").is_some());
        assert!(cx.debug_bounds("graph-step-resolve").is_some());
    }

    #[gpui::test]
    fn a_step_box_shows_its_kind(cx: &mut TestAppContext) {
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(vec![crate::store::tests::patch(
            1, "running",
        )]));
        let _ = tell.send(Heard::Patch(Box::new(crate::graph::tests::ship_view())));
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (shell, cx) =
            cx.add_window_view(|_, cx| Shell::with_tree(cx, heard, None, instrument()));
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("down");

        let step = cx
            .debug_bounds("graph-step-resolve")
            .expect("resolve is drawn");
        let kind = cx
            .debug_bounds("graph-step-resolve-agent")
            .expect("resolve's kind is drawn");
        assert!(step.contains(&kind.center()), "the kind is in the box");
    }

    #[gpui::test]
    fn fitting_brings_the_whole_graph_into_its_panel(cx: &mut TestAppContext) {
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(vec![crate::store::tests::patch(
            1, "running",
        )]));
        // Ten steps in a row: wider than any test window's graph panel.
        let steps = ["s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9"];
        let edges: Vec<(u32, &str, &str)> = (0..9)
            .map(|n| (u32::try_from(n).expect("small"), steps[n], steps[n + 1]))
            .collect();
        let view = crate::graph::tests::graph_view(&steps, &edges);
        let _ = tell.send(Heard::Patch(Box::new(view)));
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (shell, cx) =
            cx.add_window_view(|_, cx| Shell::with_tree(cx, heard, None, instrument()));
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down");
        // The graph opens fitted: ⌘0 shows it at its size.
        cx.simulate_keystrokes("cmd-0");
        cx.run_until_parked();
        let panel = cx.debug_bounds("workflow-graph").expect("the graph panel");
        let last = cx.debug_bounds("graph-step-s9").expect("s9 is drawn");
        assert!(
            last.right() > panel.right(),
            "the sample must be wider than the panel: {last:?} in {panel:?}"
        );

        cx.simulate_keystrokes("cmd-0");
        cx.run_until_parked();

        let panel = cx.debug_bounds("workflow-graph").expect("the graph panel");
        for step in steps {
            let step = cx
                .debug_bounds(Box::leak(format!("graph-step-{step}").into_boxed_str()))
                .expect("the step is drawn");
            assert!(
                panel.contains(&step.origin) && step.right() <= panel.right(),
                "{step:?} is outside {panel:?}"
            );
            assert!(
                step.bottom() <= panel.bottom(),
                "{step:?} is below {panel:?}"
            );
        }
    }

    #[gpui::test]
    fn arrow_keys_move_the_pick(cx: &mut TestAppContext) {
        // Display order: Needs you (6), Running (1, 2), Finished (3).
        let patches = vec![
            patch(1, "running"),
            patch(2, "running"),
            patch(3, "finished"),
            patch(6, "needs-you"),
        ];
        let (shell, cx) = open(cx, instrument(), patches);
        assert_eq!(picked(&shell, cx), None);

        let mut walked = Vec::new();
        for _ in 0..5 {
            cx.simulate_keystrokes("down");
            walked.push(picked(&shell, cx));
        }
        for _ in 0..4 {
            cx.simulate_keystrokes("up");
            walked.push(picked(&shell, cx));
        }

        let walked: Vec<_> = walked.into_iter().flatten().collect();
        assert_eq!(
            walked,
            [
                "patch-6", "patch-1", "patch-2", "patch-3", "patch-3", "patch-2", "patch-1",
                "patch-6", "patch-6"
            ]
        );
    }

    #[gpui::test]
    fn a_click_on_a_row_picks_it(cx: &mut TestAppContext) {
        let (shell, cx) = open(
            cx,
            instrument(),
            vec![patch(1, "running"), patch(2, "running")],
        );

        let row = cx
            .debug_bounds("patch-row-patch-2")
            .expect("row 2 is drawn");
        cx.simulate_click(row.center(), Modifiers::none());

        assert_eq!(picked(&shell, cx).as_deref(), Some("patch-2"));
    }

    #[gpui::test]
    fn the_home_row_stays_pinned_while_the_list_scrolls(cx: &mut TestAppContext) {
        let patches = (1..=60).map(|n| patch(n, "running")).collect();
        let (_shell, cx) = open(cx, instrument(), patches);
        let before = cx.debug_bounds("home-row").expect("the Home row is drawn");
        let list = cx
            .debug_bounds("panel-PatchList")
            .expect("the list is drawn");

        cx.simulate_event(gpui::ScrollWheelEvent {
            position: list.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(-600.0))),
            ..Default::default()
        });
        cx.run_until_parked();

        let first = cx.debug_bounds("patch-row-patch-1");
        assert!(
            first.is_none_or(|row| row.top() < before.top()),
            "the list scrolled: {first:?}"
        );
        let after = cx.debug_bounds("home-row").expect("the Home row is drawn");
        assert_eq!(after.top(), before.top());
    }

    #[gpui::test]
    fn two_resizable_groups_of_one_size_render_side_by_side(cx: &mut TestAppContext) {
        let resizable = |panel| Slot {
            resizable: true,
            ..slot(Node::Block(panel), Size::Px(200.0))
        };
        let tree = Node::Column(vec![
            slot(
                Node::Row(vec![
                    resizable(Panel::PatchList),
                    resizable(Panel::PatchPage),
                ]),
                Size::Weight(1.0),
            ),
            slot(
                Node::Row(vec![resizable(Panel::AskRail), resizable(Panel::TitleBar)]),
                Size::Weight(1.0),
            ),
        ]);

        let ids = [vec![0usize], vec![1]].map(|path| group_id(&path));

        assert_ne!(ids[0], ids[1]);
        let (_shell, cx) = open(cx, tree, vec![]);
        assert!(cx.debug_bounds("panel-AskRail").is_some());
    }

    #[gpui::test]
    fn a_weighted_list_in_a_column_scrolls_inside_its_cell(cx: &mut TestAppContext) {
        let tree = Node::Column(vec![
            slot(Node::Block(Panel::TitleBar), Size::Px(40.0)),
            Slot {
                max: Some(200.0),
                ..slot(Node::Block(Panel::PatchList), Size::Weight(1.0))
            },
        ]);
        let many: Vec<_> = (1..=60).map(|n| patch(n, "running")).collect();

        let (_shell, cx) = open(cx, tree, many);

        let list = cx
            .debug_bounds("panel-PatchList")
            .expect("the list is drawn");
        assert!(
            list.size.height <= px(200.0),
            "the list keeps its max height, got {:?}",
            list.size.height
        );
    }

    #[gpui::test]
    fn a_long_list_in_a_weighted_cell_stays_in_the_window(cx: &mut TestAppContext) {
        let tree = Node::Column(vec![
            slot(Node::Block(Panel::TitleBar), Size::Px(40.0)),
            slot(Node::Block(Panel::PatchList), Size::Weight(1.0)),
        ]);
        let many: Vec<_> = (1..=120).map(|n| patch(n, "running")).collect();

        let (_shell, cx) = open(cx, tree, many);

        let window = cx.update(|window, _| window.viewport_size());
        let list = cx
            .debug_bounds("panel-PatchList")
            .expect("the list is drawn");
        assert!(
            list.bottom() <= px(0.0) + window.height,
            "the list ends at {:?}, the window at {:?}",
            list.bottom(),
            window.height
        );
    }

    /// qa: the list moves the pick when the picked patch leaves it (closed);
    /// the page must follow the new pick, or it stays blank.
    #[gpui::test]
    fn a_pick_the_list_moves_is_followed_by_the_page(cx: &mut TestAppContext) {
        let (tell, heard) = mpsc::channel();
        let (watch, watched) = mpsc::channel();
        let _ = tell.send(Heard::Patches(vec![
            patch(1, "running"),
            patch(2, "running"),
        ]));
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (shell, cx) =
            cx.add_window_view(|_, cx| Shell::with_tree(cx, heard, Some(watch), instrument()));
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down");
        assert_eq!(picked(&shell, cx).as_deref(), Some("patch-1"));
        let followed: Vec<PatchId> = watched.try_iter().collect();
        assert_eq!(followed, [patch(1, "running").id]);

        // patch-1 is closed: the list drops it and picks patch-2.
        let _ = tell.send(Heard::Patches(vec![patch(2, "running")]));
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();

        assert_eq!(picked(&shell, cx).as_deref(), Some("patch-2"));
        let followed: Vec<PatchId> = watched.try_iter().collect();
        assert_eq!(
            followed,
            [patch(2, "running").id],
            "the page follows patch-2"
        );
    }
}

#[cfg(test)]
mod qa_tests {
    use std::sync::mpsc;

    use gpui::TestAppContext;

    use super::*;
    use crate::layout::instrument;
    use crate::store::tests::patch;

    /// qa: ⌘0 pressed on a session's page (no graph drawn yet), then a
    /// workflow patch picked: the fitted graph must fit on its first page,
    /// not wait for some later frame.
    #[gpui::test]
    fn a_fit_chosen_before_any_graph_fits_the_first_graph(cx: &mut TestAppContext) {
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(vec![
            patch(1, "running"),
            patch(2, "running"),
        ]));
        let mut session = serde_json::to_value(crate::graph::tests::ship_view()).expect("json");
        session["graph"] = serde_json::Value::Null;
        let session: pb_proto::PatchView = serde_json::from_value(session).expect("a view");
        let _ = tell.send(Heard::Patch(Box::new(session)));
        let steps = ["s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9"];
        let edges: Vec<(u32, &str, &str)> = (0..9)
            .map(|n| (u32::try_from(n).expect("small"), steps[n], steps[n + 1]))
            .collect();
        let mut wide =
            serde_json::to_value(crate::graph::tests::graph_view(&steps, &edges)).expect("json");
        wide["summary"] = serde_json::to_value(patch(2, "running")).expect("json");
        let wide: pb_proto::PatchView = serde_json::from_value(wide).expect("a view");
        let _ = tell.send(Heard::Patch(Box::new(wide)));
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (shell, cx) =
            cx.add_window_view(|_, cx| Shell::with_tree(cx, heard, None, instrument()));
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("down");
        cx.simulate_keystrokes("cmd-0");
        cx.simulate_keystrokes("down");
        cx.run_until_parked();

        let panel = cx.debug_bounds("workflow-graph").expect("the graph panel");
        let last = cx.debug_bounds("graph-step-s9").expect("s9 is drawn");
        assert!(
            last.right() <= panel.right(),
            "fitted, yet s9 {last:?} is outside {panel:?}"
        );
    }

    /// A shell over the Instrument layout that heard `patches` and `pages`,
    /// with the first patch picked.
    fn shown(
        cx: &mut TestAppContext,
        patches: Vec<pb_proto::PatchSummary>,
        pages: Vec<pb_proto::PatchView>,
    ) -> &mut gpui::VisualTestContext {
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(patches));
        for page in pages {
            let _ = tell.send(Heard::Patch(Box::new(page)));
        }
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (shell, cx) =
            cx.add_window_view(|_, cx| Shell::with_tree(cx, heard, None, instrument()));
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        cx
    }

    /// Ten steps in a row: wider than any panel at full size.
    fn wide_view(n: u8) -> pb_proto::PatchView {
        let steps = ["s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9"];
        let edges: Vec<(u32, &str, &str)> = (0..9)
            .map(|i| (u32::try_from(i).expect("small"), steps[i], steps[i + 1]))
            .collect();
        let mut wide =
            serde_json::to_value(crate::graph::tests::graph_view(&steps, &edges)).expect("json");
        wide["summary"] = serde_json::to_value(patch(n, "running")).expect("json");
        serde_json::from_value(wide).expect("a view")
    }

    fn assert_whole_graph_shown(cx: &mut gpui::VisualTestContext) {
        let panel = cx.debug_bounds("workflow-graph").expect("the graph panel");
        let first = cx.debug_bounds("graph-step-s0").expect("s0 is drawn");
        let last = cx.debug_bounds("graph-step-s9").expect("s9 is drawn");
        assert!(
            first.left() >= panel.left() && last.right() <= panel.right(),
            "s0 {first:?} to s9 {last:?} is not all inside {panel:?}"
        );
    }

    #[gpui::test]
    fn a_patch_first_shown_fits_its_graph(cx: &mut TestAppContext) {
        let cx = shown(cx, vec![patch(1, "running")], vec![wide_view(1)]);

        assert_whole_graph_shown(cx);
    }

    #[gpui::test]
    fn a_fitted_graph_stays_fitted_when_the_window_resizes(cx: &mut TestAppContext) {
        let cx = shown(cx, vec![patch(1, "running")], vec![wide_view(1)]);

        cx.simulate_resize(gpui::size(px(900.0), px(700.0)));
        cx.run_until_parked();

        assert_whole_graph_shown(cx);
    }

    #[gpui::test]
    fn the_next_patch_shown_is_fitted_again(cx: &mut TestAppContext) {
        let cx = shown(
            cx,
            vec![patch(1, "running"), patch(2, "running")],
            vec![wide_view(1), wide_view(2)],
        );
        // Full size on the first patch, then the next one.
        cx.simulate_keystrokes("cmd-0");
        cx.simulate_keystrokes("down");
        cx.run_until_parked();

        assert_whole_graph_shown(cx);
    }

    #[gpui::test]
    fn edge_labels_draw_on_one_line_reading_across(cx: &mut TestAppContext) {
        let mut view = serde_json::to_value(crate::page::tests::ship_full_taken()).expect("json");
        view["summary"] = serde_json::to_value(patch(1, "finished")).expect("json");
        let view: pb_proto::PatchView = serde_json::from_value(view).expect("a view");
        let cx = shown(cx, vec![patch(1, "finished")], vec![view]);

        // recheck ×3, inspect, done, blocked, and the ×3 on qa → inspect → resolve.
        for edge in [2, 3, 4, 5, 6, 7] {
            let words = cx
                .debug_bounds(Box::leak(format!("graph-words-{edge}").into_boxed_str()))
                .unwrap_or_else(|| panic!("edge {edge}'s words are drawn"));
            // One line tall: wrapped, `×3` alone stands two lines high.
            assert!(
                f32::from(words.size.height) <= pb_theme::MONO_XS.line_height + 0.5,
                "edge {edge}'s words wrap: {words:?}"
            );
        }
    }
}
