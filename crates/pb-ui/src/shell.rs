//! The window: the toolbar over the dock of widgets, with the store behind them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, Task, Window, actions, deferred, div, point, px,
};
use pb_proto::{
    AnswerAction, AskAnswer, AskId, AskKind, AskView, Cleanup, Method, PatchClose, PatchContinue,
    PatchFollowUp, PatchId, PatchInterrupt, PatchStatus, PatchSummary, Resolution, RunKey, StepId,
    TerminalId,
};
use pb_theme::{Appearance, Theme};

use crate::composer::Composer;
use crate::dock::Docked;
use crate::graph::page_graph;
use crate::handoffs::Opened;
use crate::layer::{AskLayer, LayerEvent};
use crate::layout::Kind;
use crate::menus::{self, MenuState, menu_state};
use crate::page::WorkflowGraph;
use crate::rail::{AskRail, RailEvent, answer};
use crate::review::{ReviewCall, ReviewEvent, ReviewPage};
use crate::search::{SearchEvent, SearchLayer};
use crate::session::{Picked, SessionPane, TerminalCall, picked_run};
use crate::settings::OpenAs;
use crate::sheet::{Choice, Sheet, SheetEvent};
use crate::skin::{self, tokens, typeset};
use crate::store::{Heard, Step, Store};
use crate::tabs::{PageTabs, TabKind, open_ghostty};
use crate::toolbar::Toolbar;
use tabbing::PageKey;

mod composing;
mod tabbing;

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

/// How long the toolbar says a branch was copied.
const COPIED_FOR: Duration = Duration::from_secs(2);

/// How often the window is drawn again for the ages it shows.
const AGE_TICK: Duration = Duration::from_secs(30);

/// Keys that work without a mouse.
pub fn bind_keys(cx: &mut App) {
    cx.on_action(|_: &menus::Quit, cx| cx.quit());
    cx.bind_keys([
        gpui::KeyBinding::new("cmd-q", menus::Quit, None),
        // A terminal with focus takes the arrows for its program.
        gpui::KeyBinding::new("down", SelectNext, Some("Shell && !terminal")),
        gpui::KeyBinding::new("up", SelectPrevious, Some("Shell && !terminal")),
        gpui::KeyBinding::new("cmd-0", FitGraph, Some("Shell")),
        // The tab keys work while a terminal has focus. macOS reports a shifted
        // bracket as a brace.
        gpui::KeyBinding::new("cmd-n", menus::NewPatch, Some("Shell")),
        gpui::KeyBinding::new("cmd-t", menus::NewShell, Some("Shell")),
        gpui::KeyBinding::new("cmd-w", menus::CloseTab, Some("Shell")),
        gpui::KeyBinding::new("cmd-shift-[", menus::PreviousTab, Some("Shell")),
        gpui::KeyBinding::new("cmd-shift-]", menus::NextTab, Some("Shell")),
        gpui::KeyBinding::new("cmd-{", menus::PreviousTab, Some("Shell")),
        gpui::KeyBinding::new("cmd-}", menus::NextTab, Some("Shell")),
        gpui::KeyBinding::new("cmd-1", menus::Tab1, Some("Shell")),
        gpui::KeyBinding::new("cmd-2", menus::Tab2, Some("Shell")),
        gpui::KeyBinding::new("cmd-3", menus::Tab3, Some("Shell")),
        gpui::KeyBinding::new("cmd-4", menus::Tab4, Some("Shell")),
        gpui::KeyBinding::new("cmd-5", menus::Tab5, Some("Shell")),
        gpui::KeyBinding::new("cmd-6", menus::Tab6, Some("Shell")),
        gpui::KeyBinding::new("cmd-7", menus::Tab7, Some("Shell")),
        gpui::KeyBinding::new("cmd-8", menus::Tab8, Some("Shell")),
        gpui::KeyBinding::new("cmd-9", menus::Tab9, Some("Shell")),
        gpui::KeyBinding::new("cmd-left", GoHome, Some("Shell")),
        gpui::KeyBinding::new("cmd-p", menus::SearchPatches, None),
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
    /// The widgets and where they sit.
    pub(crate) dock: Docked,
    /// The dialog a menu item opened, while it is open.
    pub(crate) sheet: Option<Entity<Sheet>>,
    /// Where the keyboard focus was before the dialog opened.
    sheet_back: Option<FocusHandle>,
    /// Menu calls the daemon refused, not shown yet: the next frame has the
    /// window, and one that asks again waits for what is open to close.
    refused: VecDeque<(Method, String, bool)>,
    /// Follow-ups the daemon refused, by patch: the dialog opens with them.
    unsent: HashMap<PatchId, String>,
    /// The patch whose branch was just copied, until the note goes.
    copied: Option<(PatchId, Task<()>)>,
    /// How many refused answers the shell has looked at.
    refusals_seen: u64,
    /// This shell is the app's, so the menu bar is its to set.
    pub(crate) menu_bar: bool,
    /// What the menu bar was last built from.
    pub(crate) menu_shown: Option<MenuState>,
    /// The theme picked from View; `None` follows macOS.
    theme_choice: Option<Appearance>,
    pub(crate) focus: FocusHandle,
    /// Has the focus once what the person typed in went away by itself. The
    /// menu and the ⌘ keys work from here; the ask keys and ⏎ wait until the
    /// person clicks or moves the focus: what they type was meant elsewhere.
    adrift: FocusHandle,
    pub(crate) rail: Entity<AskRail>,
    /// The ask queue layer (⌘K), while it is open.
    pub(crate) layer: Option<Entity<crate::layer::AskLayer>>,
    /// The patch search (⌘P), while it is open.
    pub(crate) search: Option<Entity<SearchLayer>>,
    /// The patches the tree follows for what runs on them.
    pub(crate) followed_rows: HashSet<PatchId>,
    /// Where the terminal pane's focus lives; the rail's keys stand down while it has focus.
    pub(crate) terminal_focus: FocusHandle,
    /// Carries the rail's answers to the daemon link.
    pub(crate) answers: Option<Sender<AskAnswer>>,
    /// Tells the daemon link which patch the page follows.
    watch: Option<Sender<PatchId>>,
    /// The review page, in the patch page's place while it is open.
    pub(crate) review: Option<Entity<ReviewPage>>,
    /// The handoff on screen.
    pub(crate) handoff: Option<Opened>,
    /// The keys of a handoff opened over the window.
    pub(crate) handoff_focus: FocusHandle,
    /// The new-patch draft, kept until its patch starts or the app quits.
    composer: Option<Entity<Composer>>,
    /// The composer is in the patch page's place.
    composing: bool,
    /// Where the keyboard focus was before the composer opened.
    composer_back: Option<FocusHandle>,
    /// The repo the composer last started a patch in.
    last_repo: Option<String>,
    /// A run the rail asked to review, opened at the next frame, which has the window.
    opening: Option<(PatchId, RunKey)>,
    /// The patch just picked, until the next frame, which knows the focus,
    /// turns the ask cards to it.
    turning: Option<PatchId>,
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
    /// Each page's tabs for each patch it has shown.
    tabs: HashMap<(PageKey, PatchId), PageTabs>,
    /// The shell tabs asked for and not opened yet, and for which page.
    asked_shell: HashMap<PatchId, VecDeque<PageKey>>,
    /// Why the daemon opened no shell tab, and for which patch.
    shell_refused: Option<(PatchId, String)>,
    /// The terminal the next frame gives the keys.
    focus_next: Option<(PageKey, TerminalId)>,
    /// The step the graph outlines: view state, cleared when the pick moves.
    pub(crate) picked_step: Option<StepId>,
    graph_scroll: ScrollHandle,
    /// The whole graph shrunk into its panel, as each patch is first shown
    /// and through resizes; ⌘0 toggles it with the graph at its size.
    graph_fitted: bool,
    /// Opens Ghostty in a workdir; false when it can't.
    pub(crate) ghostty: std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl Shell {
    #[expect(clippy::too_many_arguments, reason = "one channel per job of the link")]
    pub fn new(
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        heard: Receiver<Heard>,
        watch: Sender<PatchId>,
        answers: Sender<AskAnswer>,
        terminals: Sender<TerminalCall>,
        reviews: Sender<ReviewCall>,
        commands: Sender<Method>,
        layout: Option<PathBuf>,
    ) -> Self {
        let mut shell = Self::build(window, cx, heard, Some(watch), layout);
        shell.answers = Some(answers);
        shell.terminals = Some(terminals);
        shell.reviews = Some(reviews);
        shell.commands = Some(commands);
        shell.menu_bar = true;
        // Follow macOS when it switches between dark and light.
        cx.observe_window_appearance(window, |shell, window, cx| shell.paint(window, cx))
            .detach();
        shell
    }

    /// The shell and its dock; `open_in` is this with no link to follow patches.
    pub(crate) fn build(
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        heard: Receiver<Heard>,
        watch: Option<Sender<PatchId>>,
        layout: Option<PathBuf>,
    ) -> Self {
        let store = cx.new(|_| Store::default());
        let rail = cx.new(|cx| AskRail::new(store.clone(), cx));
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        let answering = rail.read(cx).answering();
        cx.observe(&answering, |_, _, cx| cx.notify()).detach();
        // What had the focus is hidden, covered or gone. Keys and menu actions
        // start from the focus, so without this they would reach nothing.
        cx.on_focus_lost(window, |shell, window, cx| {
            // A pane that no longer draws can't see that focus left it.
            for pane in shell.panes.values() {
                pane.update(cx, |pane, _| pane.hidden());
            }
            let to = if shell.is_covered() {
                shell.home_focus(cx)
            } else {
                shell.adrift.clone()
            };
            window.focus(&to, cx);
        })
        .detach();
        cx.on_release(|shell, cx| shell.save_pending(cx)).detach();
        // The link thread is not gpui's: poll its channel on the foreground executor.
        cx.spawn(async move |this, cx| {
            loop {
                while let Ok(item) = heard.try_recv() {
                    let applied = this.update(cx, |shell, cx| {
                        let item = match item {
                            Heard::Terminal { terminal, frame } => {
                                if let Some(pane) = shell.panes.get(&terminal) {
                                    let title = pane.read(cx).title(cx);
                                    pane.update(cx, |pane, cx| pane.feed(&frame, cx));
                                    // A tab is labelled with it.
                                    if pane.read(cx).title(cx) != title {
                                        cx.notify();
                                    }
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
                                shell.heard_handoff(patch, &run, &result, cx);
                                if let Some(page) = &shell.review {
                                    page.update(cx, |page, cx| {
                                        page.heard_handoff(patch, run, result, cx);
                                    });
                                }
                                return;
                            }
                            Heard::Workflows { repo, result } => {
                                shell.workflows_listed(&repo, result, cx);
                                return;
                            }
                            Heard::PatchStarted { patch } => {
                                shell.patch_started(patch, cx);
                                return;
                            }
                            Heard::ShellOpened { patch, terminal } => {
                                shell.shell_opened(patch, terminal, cx);
                                return;
                            }
                            Heard::CommandRefused { call, why } => {
                                if let Method::TerminalOpen(open) = &*call {
                                    shell.forget_shell(open.patch);
                                    shell.shell_refused = Some((open.patch, why.why));
                                    cx.notify();
                                    return;
                                }
                                if matches!(
                                    &*call,
                                    Method::PatchStart(_) | Method::WorkflowList { .. }
                                ) {
                                    shell.composer_refused(&call, why.why, cx);
                                    return;
                                }
                                let refused = (*call, why.why, why.unfinished);
                                shell.refused.push_back(refused);
                                cx.notify();
                                return;
                            }
                            item => item,
                        };
                        // A shell asked of a daemon that went is never told of.
                        if let Heard::Lost(_) = &item {
                            shell.asked_shell.clear();
                        }
                        // Reads made while the daemon was away are lost.
                        if let (Heard::Back, Some(page)) = (&item, &shell.review) {
                            page.update(cx, |page, cx| page.refetch(cx));
                        }
                        if let (Heard::Back, Some(composer)) = (&item, &shell.composer) {
                            composer.update(cx, |composer, cx| composer.reload(cx));
                        }
                        let (moved, placed) = shell.store.update(cx, |store, cx| {
                            let (pick, tree) = (store.pick, store.tree.clone());
                            store.hear(item);
                            cx.notify();
                            (store.pick != pick, store.tree != tree)
                        });
                        // A patch's place is kept from the first time it is seen.
                        if placed {
                            shell.changed(cx);
                        }
                        // The list moves the pick when the picked patch leaves it.
                        if moved {
                            shell.pick_moved(cx);
                        }
                        shell.follow_rows(cx);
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
        // The rows' ages move on with nothing heard.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AGE_TICK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();
        cx.on_app_quit(|shell, cx| {
            shell.save_now(cx);
            std::future::ready(())
        })
        .detach();
        let dock = Docked::new(layout, window, cx);
        let mut shell = Self {
            store,
            dock,
            sheet: None,
            sheet_back: None,
            refused: VecDeque::new(),
            unsent: HashMap::new(),
            copied: None,
            refusals_seen: 0,
            menu_bar: false,
            menu_shown: None,
            theme_choice: None,
            focus: cx.focus_handle(),
            adrift: cx.focus_handle(),
            rail,
            layer: None,
            search: None,
            followed_rows: HashSet::new(),
            terminal_focus: cx.focus_handle(),
            answers: None,
            watch,
            terminals: None,
            review: None,
            reviews: None,
            commands: None,
            opening: None,
            turning: None,
            composer: None,
            composing: false,
            composer_back: None,
            last_repo: None,
            panes: HashMap::new(),
            shown: None,
            tabs: HashMap::new(),
            asked_shell: HashMap::new(),
            shell_refused: None,
            focus_next: None,
            picked_step: None,
            handoff: None,
            handoff_focus: cx.focus_handle(),
            graph_scroll: ScrollHandle::new(),
            graph_fitted: true,
            ghostty: std::sync::Arc::new(open_ghostty),
        };
        let rail = shell.rail.clone();
        shell.hear_rail(&rail, cx);
        shell.load_layout(window, cx);
        shell
    }

    /// Takes what a rail card asks of the shell.
    pub(crate) fn hear_rail(&mut self, rail: &Entity<AskRail>, cx: &mut Context<'_, Self>) {
        // Opening the review page needs a window, which there is none of here:
        // the next frame does it.
        cx.subscribe(rail, |shell, rail, event: &RailEvent, cx| match event {
            RailEvent::Answer(answer) => shell.send(answer),
            RailEvent::Home => shell.go_home(cx),
            RailEvent::Open(patch) => shell.pick(*patch, cx),
            RailEvent::PickStep(step) => {
                // A card pinned elsewhere doesn't move the picked patch's page.
                if rail.read(cx).about(cx) == shell.store.read(cx).pick {
                    shell.pick_step(step.clone(), cx);
                }
            }
            RailEvent::Review(patch, run) => {
                shell.opening = Some((*patch, run.clone()));
                cx.notify();
            }
        })
        .detach();
    }

    /// Asks the link to subscribe a patch a widget shows.
    pub(crate) fn follow(&self, patch: PatchId) {
        if let Some(watch) = &self.watch {
            let _ = watch.send(patch);
        }
    }

    /// The terminal the session pane shows now.
    #[cfg(test)]
    pub(crate) fn shown_terminal(&self) -> Option<TerminalId> {
        self.shown
    }

    /// The session pane of `terminal`.
    #[cfg(test)]
    pub(crate) fn pane_of(&self, terminal: TerminalId) -> Option<Entity<SessionPane>> {
        self.panes.get(&terminal).cloned()
    }

    /// The session pane showing now.
    pub(crate) fn session_pane(&self) -> Option<Entity<SessionPane>> {
        self.panes.get(&self.shown?).cloned()
    }

    /// Opens the run in a tab of the window's page.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the rail's run lines call it once they pick")
    )]
    pub(crate) fn pick_run(&mut self, run: RunKey, cx: &mut Context<'_, Self>) {
        self.open_run(&run, cx);
        self.sync_pane(cx);
    }

    fn open_run(&mut self, run: &RunKey, cx: &mut Context<'_, Self>) {
        let Some(view) = self.store.read(cx).page().cloned() else {
            return;
        };
        self.tabs
            .entry((None, view.summary.id))
            .or_default()
            .open_run(&view, run);
    }

    /// The page shows the terminal of its selected tab, with a pane of its own.
    pub(crate) fn sync_pane(&mut self, cx: &mut Context<'_, Self>) {
        let before = self.shown;
        self.show_picked_pane(cx);
        let others = self.sync_other_pages(cx);
        if before != self.shown
            && before.is_none_or(|terminal| !others.contains(&terminal))
            && let Some(pane) = before.and_then(|terminal| self.panes.get(&terminal))
        {
            pane.update(cx, |pane, _| pane.hidden());
        }
    }

    fn show_picked_pane(&mut self, cx: &mut Context<'_, Self>) {
        self.shown = self.sync_tabs(None, cx);
        cx.notify();
    }

    /// Gives every patch page instance past the window's own a pane for its
    /// patch's terminal; answers the terminals they show.
    fn sync_other_pages(&mut self, cx: &mut Context<'_, Self>) -> Vec<TerminalId> {
        let main = self.dock.main_page().map(|widget| widget.id.clone());
        let ids: Vec<String> = self
            .dock
            .widgets
            .iter()
            .filter(|w| w.kind == Kind::PatchPage && Some(&w.id) != main.as_ref())
            .map(|w| w.id.clone())
            .collect();
        let mut terminals = Vec::new();
        for id in ids {
            terminals.extend(self.sync_tabs(Some(id), cx));
        }
        terminals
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

    /// ⏎ with nothing else taking it: into the terminal, if the person sees one.
    fn focus_pane(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.composing {
            cx.propagate();
            return;
        }
        if self.adrift.is_focused(window) {
            return;
        }
        // A card with the focus, a dialog and the queue have ⏎ for themselves.
        let on_card = self
            .rails_in_front(cx)
            .iter()
            .any(|rail| rail.read(cx).has_focus(window, cx) && rail.read(cx).shown(cx).is_some());
        let pane = (!on_card && !self.is_covered() && !self.review_in_front(cx))
            .then(|| {
                self.pages_in_front(cx)
                    .iter()
                    .find_map(|id| self.panes.get(&self.page_terminal(id, cx)?))
            })
            .flatten();
        match pane {
            Some(pane) => {
                let focus = pane.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            }
            None => cx.propagate(),
        }
    }

    /// A dialog or the ask queue is over the view, and has the keys.
    fn is_covered(&self) -> bool {
        self.sheet.is_some()
            || self.layer.is_some()
            || self.search.is_some()
            || self.modal_handoff()
    }

    /// The review page is open where the person can see it.
    fn review_in_front(&self, cx: &App) -> bool {
        !self.composing
            && self.review.is_some()
            && self
                .dock
                .main_page()
                .is_some_and(|main| self.dock.in_front(&main.id, cx))
    }

    /// Where the keys go when nothing on the page has them.
    fn home_focus(&self, cx: &App) -> FocusHandle {
        if self.modal_handoff() {
            return self.handoff_focus.clone();
        }
        if let Some(sheet) = &self.sheet {
            return sheet.read(cx).focus_handle(cx);
        }
        if let Some(layer) = &self.layer {
            return layer.read(cx).focus_handle(cx);
        }
        if let Some(search) = &self.search {
            return search.read(cx).focus_handle(cx);
        }
        if let Some(composer) = self.composer.as_ref().filter(|_| self.composing) {
            return composer.read(cx).focus_handle(cx);
        }
        match &self.review {
            Some(page) if self.review_in_front(cx) => page.read(cx).focus_handle(cx),
            _ => self.focus.clone(),
        }
    }

    /// The patch pages the person can see, the window's own first.
    fn pages_in_front(&self, cx: &App) -> Vec<String> {
        let main = self.dock.main_page().map(|main| main.id.clone());
        let mut pages = self.dock.in_front_of_kind(Kind::PatchPage, cx);
        pages.sort_by_key(|id| Some(id) != main.as_ref());
        pages
    }

    /// The terminal the patch page `id` is about.
    fn page_terminal(&self, id: &str, cx: &App) -> Option<TerminalId> {
        if self.dock.main_page().is_some_and(|main| main.id == id) {
            return self.shown;
        }
        self.tab_terminal(&self.page_key(id), cx)
    }

    /// Focus is in a terminal: the patch page's, or the review page's Session tab.
    fn in_terminal(&self, window: &Window, cx: &App) -> bool {
        self.terminal_focus.contains_focused(window, cx)
            || self
                .panes
                .values()
                .any(|pane| pane.read(cx).focus_handle(cx).contains_focused(window, cx))
            || self
                .review
                .as_ref()
                .is_some_and(|page| page.read(cx).session_focused(window, cx))
    }

    /// Focus is in the composer, whose typing is no card's answer.
    fn in_composer(&self, window: &Window, cx: &App) -> bool {
        self.composing
            && self
                .composer
                .as_ref()
                .is_some_and(|composer| composer.read(cx).has_focus(window, cx))
    }

    /// Focus is in an ask card with something for Esc to go back from.
    fn card_takes_escape(&self, window: &Window, cx: &App) -> bool {
        self.rails_in_front(cx).iter().any(|rail| {
            let rail = rail.read(cx);
            rail.has_focus(window, cx) && rail.takes_escape()
        })
    }

    /// ⌘⇧E: focus goes back to the shell, and keys are the app's again.
    fn leave_terminal(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        window.focus(&self.home_focus(cx), cx);
    }

    /// The keys go to the first rail in front, else to the shell.
    pub(crate) fn focus_rail(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        match self.rails_in_front(cx).first() {
            Some(rail) => rail.update(cx, |rail, cx| rail.focus_card(window, cx)),
            None => window.focus(&self.focus, cx),
        }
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
        self.leave_composer(cx);
        self.close_review(cx);
        // The review takes the patch page's place, so one has to be in front.
        let place = match self.dock.main_page() {
            Some(page) => page.id.clone(),
            None => self.add_widget(Kind::PatchPage, window, cx),
        };
        self.bring_forward(&place, window, cx);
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
        page.update(cx, |page, cx| {
            page.hide_session(cx);
            page.turned_away(cx);
        });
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
        // One thing over the view at a time: an open dialog keeps the keys.
        if self.sheet.is_some() || self.modal_handoff() {
            return;
        }
        self.close_search(window, cx);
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
        layer.update(cx, |layer, cx| layer.turned_away(cx));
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

    /// ⌘P: opens the patch search over the view, or takes it down.
    fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.search.is_some() {
            self.close_search(window, cx);
            return;
        }
        if self.sheet.is_some() || self.modal_handoff() {
            return;
        }
        self.close_queue(window, cx);
        let back_to = window.focused(cx);
        let store = self.store.clone();
        let search = cx.new(|cx| SearchLayer::new(store, back_to, window, cx));
        cx.subscribe_in(
            &search,
            window,
            |shell, _, event: &SearchEvent, window, cx| {
                shell.close_search(window, cx);
                if let SearchEvent::Open(patch) = event {
                    shell.pick(*patch, cx);
                }
            },
        )
        .detach();
        let focus = search.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.search = Some(search);
        cx.notify();
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(search) = self.search.take() else {
            return;
        };
        let back = search
            .read(cx)
            .back_to
            .clone()
            .unwrap_or_else(|| self.focus.clone());
        window.focus(&back, cx);
        cx.notify();
    }

    fn step(&mut self, step: Step, cx: &mut Context<'_, Self>) {
        self.leave_composer(cx);
        self.store.update(cx, |store, cx| {
            store.move_pick(step);
            cx.notify();
        });
        self.turning = self.store.read(cx).pick;
        self.pick_moved(cx);
    }

    pub(crate) fn pick(&mut self, id: PatchId, cx: &mut Context<'_, Self>) {
        self.leave_composer(cx);
        self.store.update(cx, |store, cx| {
            store.pick = Some(id);
            cx.notify();
        });
        self.turning = Some(id);
        self.pick_moved(cx);
    }

    /// Home: no patch picked, the rail shows the queue of every patch.
    pub(crate) fn go_home(&mut self, cx: &mut Context<'_, Self>) {
        self.leave_composer(cx);
        self.store.update(cx, |store, cx| {
            store.pick = None;
            cx.notify();
        });
        self.picked_step = None;
        self.forget_defaults();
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
        let latest = self
            .store
            .read(cx)
            .page()
            .and_then(|view| picked_run(view, Some(&step), None).and_then(|picked| picked.run));
        self.picked_step = Some(step);
        if let Some(run) = latest {
            self.open_run(&run, cx);
        }
        self.close_review(cx);
        self.sync_pane(cx);
    }

    /// The page follows the picked patch: the link subscribes to it, the
    /// step outline starts over, and its graph opens fitted from its start.
    fn pick_moved(&mut self, cx: &mut Context<'_, Self>) {
        self.close_review(cx);
        self.picked_step = None;
        self.forget_defaults();
        self.graph_fitted = true;
        self.graph_scroll.set_offset(point(px(0.0), px(0.0)));
        cx.notify();
        if let (Some(watch), Some(pick)) = (&self.watch, self.store.read(cx).pick) {
            let _ = watch.send(pick);
        }
        self.sync_pane(cx);
    }

    /// Every ask card that lists all patches goes to `patch`'s first ask. One
    /// that has the keys and stays on another patch's ask loses them, so no
    /// key answers an ask the person has just turned away from.
    fn turn_cards(&self, patch: PatchId, window: &mut Window, cx: &mut Context<'_, Self>) {
        for rail in std::iter::once(&self.rail).chain(self.dock.rails.values()) {
            rail.update(cx, |rail, cx| rail.turn_to(patch, window, cx));
            if rail.read(cx).keyed_elsewhere(patch, window) {
                window.focus(&self.home_focus(cx), cx);
            }
        }
    }

    /// ⌘0: the whole graph in its panel, or back to its size from its start.
    fn fit_graph(&mut self, cx: &mut Context<'_, Self>) {
        self.graph_fitted = !self.graph_fitted;
        self.graph_scroll.set_offset(point(px(0.0), px(0.0)));
        cx.notify();
    }
}

impl Shell {
    /// The picked patch's page: the tab bar, the workflow graph, and the
    /// selected tab's terminal.
    pub(crate) fn page(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        if let Some(composer) = self.composer.as_ref().filter(|_| self.composing) {
            return composer.clone().into_any_element();
        }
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
        let patch = summary.id;
        let bar = self.tab_bar(None, theme, cx);
        let store = self.store.read(cx);
        let mut page = div().size_full().flex().flex_col().child(bar);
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
        let open = self.handoff.as_ref().filter(|open| open.patch == patch);
        let body = match open {
            Some(open) if open.at == OpenAs::Tab && self.handoff_tab_selected(patch) => {
                self.handoff_view(open, "handoff-tab", theme, cx)
            }
            _ => div()
                .size_full()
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
                })
                .into_any_element(),
        };
        let panel = open.filter(|open| open.at == OpenAs::Panel).map(|open| {
            div()
                .w(px(pb_theme::SIZE_ASK_RAIL))
                .flex_none()
                .border_l_1()
                .border_color(theme.line)
                .child(self.handoff_view(open, "handoff-panel", theme, cx))
        });
        page.child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .child(div().flex_1().min_w(px(0.0)).child(body))
                .children(panel),
        )
        .children(self.shell_refusal(patch, theme))
        .into_any_element()
    }
}

/// The patch page instances past the window's own, and what the menu bar does.
impl Shell {
    /// A patch page of its own: tabs, graph and terminal of its patch. The
    /// review page and the step picks belong to the window's page.
    pub(crate) fn other_page(
        &self,
        id: &str,
        scroll: &ScrollHandle,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let patch = self.widget_patch(id, cx);
        let store = self.store.read(cx);
        let Some(summary) =
            patch.and_then(|patch| store.patches.iter().find(|summary| summary.id == patch))
        else {
            return empty(theme, "Pick a patch to see it here.");
        };
        let patch = summary.id;
        let bar = self.tab_bar(self.page_key(id), theme, cx);
        let store = self.store.read(cx);
        let mut page = div().size_full().flex().flex_col().child(bar);
        let view = store.view(patch);
        if let Some(view) = view {
            page = page.child(
                WorkflowGraph::new(page_graph(view))
                    .scroll(scroll)
                    .fitted(true)
                    .theme(theme.clone()),
            );
        }
        let terminal = self.page_terminal(id, cx);
        // A terminal draws in one place: the first page in front that has it.
        let elsewhere = terminal.is_some()
            && self
                .pages_in_front(cx)
                .iter()
                .take_while(|page| *page != id)
                .any(|page| self.page_terminal(page, cx) == terminal);
        let pane = terminal.and_then(|terminal| self.panes.get(&terminal));
        page.child(div().flex_1().min_h(px(0.0)).child(match pane {
            _ if elsewhere => empty(theme, "Its terminal is open in another patch page."),
            Some(pane) => div().size_full().child(pane.clone()).into_any_element(),
            None => empty(theme, "The terminal opens here."),
        }))
        .children(self.shell_refusal(patch, theme))
        .into_any_element()
    }

    /// The open patch, and its row.
    fn open_patch(&self, cx: &App) -> Option<PatchSummary> {
        let store = self.store.read(cx);
        let pick = store.pick?;
        store.patches.iter().find(|patch| patch.id == pick).cloned()
    }

    fn command(&self, call: Method) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(call);
        }
    }

    /// The open `next` ask of `patch` that no card has answered yet.
    fn next_ask(&self, patch: PatchId, cx: &App) -> Option<AskView> {
        let answering = self.rail.read(cx).answering();
        let answering = answering.read(cx);
        self.store
            .read(cx)
            .queue(Some(patch))
            .into_iter()
            .find(|ask| ask.kind == AskKind::Next && !answering.is_sent(ask.id))
            .cloned()
    }

    /// The answer to the `next` ask of `patch` is on its way: the patch is
    /// already going on.
    fn next_is_answered(&self, patch: PatchId, cx: &App) -> bool {
        let answering = self.rail.read(cx).answering();
        let answering = answering.read(cx);
        self.store
            .read(cx)
            .queue(Some(patch))
            .into_iter()
            .any(|ask| ask.kind == AskKind::Next && answering.is_sent(ask.id))
    }

    /// `patch` is finished and nothing sent moves it on, so it takes the next
    /// message without an ask.
    fn waits(&self, patch: PatchId, cx: &App) -> bool {
        let patches = &self.store.read(cx).patches;
        !self.next_is_answered(patch, cx)
            && patches
                .iter()
                .any(|one| one.id == patch && one.status == PatchStatus::Finished)
    }

    /// What applies to the open patch, less what an answer on its way rules out.
    fn menu_state(&self, cx: &App) -> MenuState {
        let store = self.store.read(cx);
        // The patch menu is about the page, which the composer covers.
        if self.composing {
            return MenuState::default();
        }
        let mut state = menu_state(store);
        if store
            .pick
            .is_some_and(|patch| self.next_is_answered(patch, cx))
        {
            state.proceed = false;
            state.rerun = false;
            state.go_to_step = false;
        }
        state
    }

    /// Says a refused answer in the notice line when nothing in front shows it.
    fn say_refusals(&mut self, cx: &mut Context<'_, Self>) {
        let answering = self.rail.read(cx).answering();
        let (count, last) = answering.read(cx).refused_since(self.refusals_seen);
        self.refusals_seen = count;
        if let Some((ask, why)) = last
            && !self.shows_ask(ask, cx)
        {
            self.dock.notice = Some(why);
        }
    }

    /// Whether a card the person sees is on `ask`.
    fn shows_ask(&self, ask: AskId, cx: &App) -> bool {
        let store = self.store.read(cx);
        let reviewed = || {
            let (patch, run) = self.review.as_ref()?.read(cx).target();
            let open = store.queue(Some(patch));
            open.into_iter()
                .find(|open| open.id == ask && open.run.as_ref() == Some(&run))
        };
        self.rails_in_front(cx)
            .iter()
            .any(|rail| rail.read(cx).shown(cx) == Some(ask))
            || self
                .layer
                .as_ref()
                .is_some_and(|layer| layer.read(cx).selected() == Some(ask))
            || (self.review_in_front(cx) && reviewed().is_some())
    }

    /// Answers the `next` ask as a card does, so a refusal comes back to it.
    fn act_on(
        &mut self,
        ask: &AskView,
        action: AnswerAction,
        text: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let answer = AskAnswer {
            action: Some(action),
            text: (!text.is_empty()).then_some(text),
            ..answer(ask)
        };
        self.rail.read(cx).answering().update(cx, |answering, cx| {
            answering.send("menu", ask, &answer);
            cx.notify();
        });
        self.send(&answer);
        // The draft box that had the focus may go away with the ask, once the
        // rail has heard that it was answered.
        cx.defer_in(window, |shell, window, cx| {
            for rail in shell.rails_in_front(cx) {
                rail.update(cx, |rail, cx| rail.keep_keys(window, cx));
            }
        });
    }

    fn continue_patch(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.menu_state(cx).proceed {
            return;
        }
        let Some(patch) = self.open_patch(cx) else {
            return;
        };
        match self.next_ask(patch.id, cx) {
            Some(ask) => self.act_on(&ask, AnswerAction::Continue, String::new(), window, cx),
            None => self.command(Method::PatchContinue(PatchContinue {
                patch: patch.id,
                text: "Continue.".to_string(),
            })),
        }
    }

    fn pause(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(patch) = self.open_patch(cx)
            && self.menu_state(cx).pause
        {
            self.command(Method::PatchPause { patch: patch.id });
        }
    }

    fn resume(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(patch) = self.open_patch(cx)
            && self.menu_state(cx).resume
        {
            self.command(Method::PatchResume { patch: patch.id });
        }
    }

    fn interrupt(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(patch) = self.open_patch(cx)
            && self.menu_state(cx).interrupt
        {
            self.command(Method::PatchInterrupt(PatchInterrupt::new(patch.id, None)));
        }
    }

    fn copy(&mut self, text: impl Fn(&PatchSummary) -> &String, cx: &mut Context<'_, Self>) {
        if let Some(patch) = self.open_patch(cx) {
            cx.write_to_clipboard(ClipboardItem::new_string(text(&patch).clone()));
        }
    }

    fn follow_up(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.menu_state(cx).proceed {
            return;
        }
        let Some(patch) = self.open_patch(cx) else {
            return;
        };
        let choices = vec![("Follow up".to_string(), Choice::FollowUp)];
        let title = format!("Follow up {}", patch.name);
        let sheet = cx.new(|cx| {
            Sheet::new(title, Some(patch.id), choices, cx).input("What next?", window, cx)
        });
        if let Some(text) = self.unsent.get(&patch.id).cloned() {
            sheet.update(cx, |sheet, cx| sheet.type_in(text, window, cx));
        }
        self.open_sheet(sheet, window, cx);
    }

    fn rerun(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.menu_state(cx).rerun {
            return;
        }
        let Some(patch) = self.open_patch(cx) else {
            return;
        };
        let choices = vec![
            ("Rerun".to_string(), Choice::Rerun { from_start: false }),
            (
                "Rerun from start".to_string(),
                Choice::Rerun { from_start: true },
            ),
        ];
        let title = format!("Rerun {}", patch.name);
        let sheet = cx.new(|cx| {
            Sheet::new(title, Some(patch.id), choices, cx).input("A note (optional)", window, cx)
        });
        self.open_sheet(sheet, window, cx);
    }

    fn go_to_step(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(patch) = self.open_patch(cx) else {
            return;
        };
        let Some(ask) = self
            .next_ask(patch.id, cx)
            .filter(|ask| !ask.steps.is_empty())
        else {
            return;
        };
        let choices = ask
            .steps
            .iter()
            .map(|step| (step.to_string(), Choice::GoTo(step.clone())))
            .collect();
        let title = format!("Go to step in {}", patch.name);
        let sheet = cx.new(|cx| {
            Sheet::new(title, Some(patch.id), choices, cx).input("A note (optional)", window, cx)
        });
        self.open_sheet(sheet, window, cx);
    }

    fn close_patch(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.menu_state(cx).close {
            return;
        }
        let Some(patch) = self.open_patch(cx) else {
            return;
        };
        let choices = [
            ("Done, keep the workdir", Resolution::Done, Cleanup::Keep),
            (
                "Done, delete the workdir",
                Resolution::Done,
                Cleanup::Delete,
            ),
            (
                "Dropped, keep the workdir",
                Resolution::Dropped,
                Cleanup::Keep,
            ),
            (
                "Dropped, delete the workdir",
                Resolution::Dropped,
                Cleanup::Delete,
            ),
        ]
        .map(|(label, how, then)| (label.to_string(), Choice::Close(how, then)))
        .to_vec();
        let title = format!("Close {}", crate::tree::name(&patch));
        let sheet = cx.new(|cx| Sheet::new(title, Some(patch.id), choices, cx));
        self.open_sheet(sheet, window, cx);
    }

    fn about(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let choices = vec![("OK".to_string(), Choice::Dismiss)];
        let sheet = cx.new(|cx| {
            Sheet::new("Patchbay", None, choices, cx)
                .body(concat!("Version ", env!("CARGO_PKG_VERSION")))
        });
        self.open_sheet(sheet, window, cx);
    }

    fn open_sheet(
        &mut self,
        sheet: Entity<Sheet>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        cx.subscribe_in(
            &sheet,
            window,
            |shell, sheet, event: &SheetEvent, window, cx| {
                let patch = sheet.read(cx).patch;
                match event {
                    SheetEvent::Cancel => shell.close_sheet(window, cx),
                    SheetEvent::Chose(choice, text) => {
                        shell.chose(patch, choice.clone(), text.clone(), window, cx);
                    }
                }
            },
        )
        .detach();
        // One thing over the view at a time.
        self.close_queue(window, cx);
        self.close_search(window, cx);
        if self.sheet.is_none() {
            self.sheet_back = window.focused(cx);
        }
        let focus = sheet.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.sheet = Some(sheet);
        cx.notify();
    }

    fn close_sheet(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.sheet.take().is_some() {
            // Gone from view meanwhile, `on_focus_lost` moves it on.
            let back = self.sheet_back.take();
            window.focus(&back.unwrap_or_else(|| self.home_focus(cx)), cx);
            cx.notify();
        }
    }

    fn chose(
        &mut self,
        patch: Option<PatchId>,
        choice: Choice,
        text: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // A follow-up is its text: the dialog waits for one.
        if choice == Choice::FollowUp && text.is_empty() {
            return;
        }
        let ask = patch.and_then(|patch| self.next_ask(patch, cx));
        let answered = match &choice {
            Choice::Rerun { .. } => ask.is_none(),
            Choice::GoTo(step) => ask.as_ref().is_none_or(|ask| !ask.steps.contains(step)),
            Choice::FollowUp => ask.is_none() && patch.is_some_and(|patch| !self.waits(patch, cx)),
            _ => false,
        };
        // The dialog stays, with what was typed.
        if answered && let Some(sheet) = &self.sheet {
            sheet.update(cx, |sheet, cx| {
                sheet.say("The patch moved on meanwhile, so nothing was sent.", cx);
            });
            return;
        }
        self.close_sheet(window, cx);
        let Some(patch) = patch else {
            return;
        };
        match choice {
            Choice::Dismiss => {}
            Choice::FollowUp => {
                self.unsent.remove(&patch);
                match ask {
                    Some(ask) => {
                        self.act_on(
                            &ask,
                            AnswerAction::FollowUp { workflow: None },
                            text,
                            window,
                            cx,
                        );
                    }
                    None => self.command(Method::PatchFollowUp(PatchFollowUp {
                        patch,
                        workflow: None,
                        text,
                    })),
                }
            }
            Choice::Rerun { from_start } => {
                if let Some(ask) = ask {
                    self.act_on(&ask, AnswerAction::Rerun { from_start }, text, window, cx);
                }
            }
            Choice::GoTo(step) => {
                if let Some(ask) = ask {
                    self.act_on(&ask, AnswerAction::GoToStep { step }, text, window, cx);
                }
            }
            Choice::Close(how, Cleanup::Delete) => {
                let choices = vec![("Delete and close".to_string(), Choice::CloseAndDelete(how))];
                let sheet = cx.new(|cx| {
                    Sheet::new("Delete the workdir?", Some(patch), choices, cx)
                        .body("This is final: the patch can't be reopened.")
                });
                self.open_sheet(sheet, window, cx);
            }
            Choice::Close(how, then) => self.send_close(patch, how, then, false),
            Choice::CloseAndDelete(how) => self.send_close(patch, how, Cleanup::Delete, false),
            Choice::DeleteAnyway(how) => self.send_close(patch, how, Cleanup::Delete, true),
        }
    }

    fn send_close(&self, patch: PatchId, resolution: Resolution, cleanup: Cleanup, confirm: bool) {
        self.command(Method::PatchClose(PatchClose {
            patch,
            resolution,
            cleanup,
            confirm,
        }));
    }

    /// A refused menu call: a close that would lose work asks again, anything
    /// else is said in the notice line.
    pub(crate) fn show_refusal(
        &mut self,
        call: &Method,
        why: String,
        unfinished: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match call {
            Method::PatchClose(close) if unfinished => {
                let choices = vec![(
                    "Delete anyway".to_string(),
                    Choice::DeleteAnyway(close.resolution),
                )];
                // It can open long after the close: it says which patch it is about.
                let patches = &self.store.read(cx).patches;
                let name = patches
                    .iter()
                    .find(|patch| patch.id == close.patch)
                    .map_or_else(|| "The patch".to_string(), crate::tree::name);
                let title = format!("{name} has unfinished work");
                let patch = Some(close.patch);
                let sheet = cx.new(|cx| {
                    Sheet::new(title, patch, choices, cx)
                        .body("Deleting the workdir loses that work for good.")
                        .guarded()
                });
                self.open_sheet(sheet, window, cx);
            }
            Method::PatchFollowUp(call) => {
                self.unsent.insert(call.patch, call.text.clone());
                let why = why.trim_end_matches('.');
                self.dock.notice = Some(format!("{why}. Follow up… still has your text."));
            }
            _ => self.dock.notice = Some(why),
        }
        // The next one waiting shows at the next frame.
        cx.notify();
    }

    fn choose_theme(
        &mut self,
        theme: Option<Appearance>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.theme_choice = theme;
        self.paint(window, cx);
    }

    /// Applies the picked theme, or the one macOS shows.
    fn paint(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let appearance = self
            .theme_choice
            .unwrap_or_else(|| skin::appearance_of(window.appearance()));
        skin::set(cx, appearance);
        window.refresh();
        cx.notify();
    }

    /// Rebuilds the menu bar when what it shows changed.
    fn sync_menus(&mut self, cx: &mut Context<'_, Self>) {
        let shown = Kind::ALL
            .into_iter()
            .filter(|kind| {
                self.dock
                    .widgets
                    .iter()
                    .any(|w| w.kind == *kind && !w.hidden)
            })
            .collect();
        let (tabs, selected) = self.page_tabs(&None, cx);
        let seen = self.page_seen(&None, cx);
        let closes = seen
            && selected
                .and_then(|at| tabs.get(at))
                .is_some_and(|tab| match tab.kind {
                    TabKind::Shell | TabKind::Handoff => true,
                    TabKind::Preview => tabs.len() > 1,
                    _ => false,
                });
        let state = MenuState {
            new_shell: seen && self.takes_shell(&None, cx),
            close_tab: closes,
            tabs: tabs.len(),
            shown,
            theme: self.theme_choice,
            ..self.menu_state(cx)
        };
        if self.menu_shown.as_ref() != Some(&state) {
            cx.set_menus(menus::menus(&state));
            self.menu_shown = Some(state);
        }
    }

    /// The card the ask keys go to: of those the person sees, the one with the
    /// focus, else the first.
    fn keyed_rail(&self, window: &Window, cx: &App) -> Option<Entity<AskRail>> {
        let rails = self.rails_in_front(cx);
        rails
            .iter()
            .find(|rail| rail.read(cx).has_focus(window, cx))
            .or(rails.first())
            .cloned()
    }

    /// The toolbar for the open patch. It offers Asks only while the person
    /// can see no Asks widget.
    fn toolbar(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Toolbar {
        let store = self.store.read(cx);
        let mut toolbar = Toolbar::new(store.link.clone()).theme(theme.clone());
        let open = store.open_total();
        if self.composing {
            let composer = self.composer.as_ref();
            let repo = composer.and_then(|composer| composer.read(cx).repo());
            toolbar = toolbar.patch(repo.unwrap_or_default(), "New patch", "");
        } else if let Some(patch) = self.open_patch(cx) {
            let copied = self.copied.as_ref().is_some_and(|(id, _)| *id == patch.id);
            toolbar = toolbar
                .patch(&patch.repo, &crate::tree::name(&patch), &patch.branch)
                .copied(copied)
                .on_copy(cx.listener(|shell, _, _, cx| shell.copy_branch(cx)));
        }
        toolbar =
            toolbar.on_new_patch(cx.listener(|shell, _, window, cx| shell.new_patch(window, cx)));
        if self.rails_in_front(cx).is_empty() {
            toolbar = toolbar
                .asks(open)
                .on_asks(cx.listener(|shell, _, window, cx| shell.toggle_queue(window, cx)));
        }
        toolbar
    }

    /// Copies the open patch's branch and says so for a moment.
    fn copy_branch(&mut self, cx: &mut Context<'_, Self>) {
        let Some(patch) = self.open_patch(cx) else {
            return;
        };
        self.copy(|patch| &patch.branch, cx);
        let gone = cx.spawn(async move |shell, cx| {
            cx.background_executor().timer(COPIED_FOR).await;
            let _ = shell.update(cx, |shell, cx| {
                shell.copied = None;
                cx.notify();
            });
        });
        self.copied = Some((patch.id, gone));
        cx.notify();
    }

    /// The line under the toolbar, until it is clicked away.
    fn notice_line(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let text = self.dock.notice.clone()?;
        Some(
            typeset(div(), pb_theme::SMALL)
                .id("notice")
                .debug_selector(|| "notice".to_string())
                .flex_none()
                .px(px(pb_theme::SPACE_3))
                .py(px(pb_theme::SPACE_1))
                .bg(theme.bg_raised)
                .border_b_1()
                .border_color(theme.line)
                .text_color(theme.text_1)
                .on_click(cx.listener(|shell, _, _, cx| {
                    shell.dock.notice = None;
                    cx.notify();
                }))
                .child(text)
                .into_any_element(),
        )
    }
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
        if let Some(patch) = self.turning.take() {
            cx.defer_in(window, move |shell, window, cx| {
                shell.turn_cards(patch, window, cx);
            });
        }
        self.say_refusals(cx);
        let ready = |(_, _, asks): &(_, _, bool)| !asks || !self.is_covered();
        if let Some((call, why, unfinished)) = self
            .refused
            .iter()
            .position(ready)
            .and_then(|at| self.refused.remove(at))
        {
            cx.defer_in(window, move |shell, window, cx| {
                shell.show_refusal(&call, why, unfinished, window, cx);
            });
        }
        self.take_keys(window, cx);
        if self.menu_bar {
            self.sync_menus(cx);
        }
        let theme = tokens(cx);
        // A terminal with focus gets every key, ⏎ included; so does a dialog.
        let inside = self.in_terminal(window, cx)
            || self.in_composer(window, cx)
            || self.sheet.is_some()
            || self.modal_handoff();
        let toolbar = self.toolbar(&theme, cx);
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
                if this.is_covered() {
                    return;
                }
                this.go_home(cx);
                this.focus_rail(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextAsk, window, cx| {
                if let Some(rail) = this.keyed_rail(window, cx) {
                    rail.update(cx, |rail, cx| rail.step_key(Step::Down, window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &PreviousAsk, window, cx| {
                if let Some(rail) = this.keyed_rail(window, cx) {
                    rail.update(cx, |rail, cx| rail.step_key(Step::Up, window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &menus::ContinuePatch, window, cx| {
                this.continue_patch(window, cx)
            }))
            .on_action(cx.listener(|this, _: &menus::FollowUpPatch, window, cx| {
                this.follow_up(window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::PausePatch, _, cx| this.pause(cx)))
            .on_action(cx.listener(|this, _: &menus::ResumePatch, _, cx| this.resume(cx)))
            .on_action(cx.listener(|this, _: &menus::InterruptPatch, _, cx| this.interrupt(cx)))
            .on_action(
                cx.listener(|this, _: &menus::RerunPatch, window, cx| this.rerun(window, cx)),
            )
            .on_action(cx.listener(|this, _: &menus::GoToStepPatch, window, cx| {
                this.go_to_step(window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::ClosePatch, window, cx| {
                this.close_patch(window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::CopyBranch, _, cx| {
                this.copy(|patch| &patch.branch, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::CopyPath, _, cx| {
                this.copy(|patch| &patch.workdir, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::TogglePatches, window, cx| {
                this.toggle_kind(Kind::Patches, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::TogglePatchPage, window, cx| {
                this.toggle_kind(Kind::PatchPage, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::ToggleRail, window, cx| {
                this.toggle_kind(Kind::Rail, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::AddPatches, window, cx| {
                this.add_widget(Kind::Patches, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::AddPatchPage, window, cx| {
                this.add_widget(Kind::PatchPage, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::ToggleHandoffs, window, cx| {
                this.toggle_kind(Kind::Handoffs, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::AddHandoffs, window, cx| {
                this.add_widget(Kind::Handoffs, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::AddRail, window, cx| {
                this.add_widget(Kind::Rail, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::ResetLayout, window, cx| {
                this.reset_layout(window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::ThemeDark, window, cx| {
                this.choose_theme(Some(Appearance::Dark), window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::ThemeLight, window, cx| {
                this.choose_theme(Some(Appearance::Light), window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::ThemeSystem, window, cx| {
                this.choose_theme(None, window, cx);
            }))
            .on_action(cx.listener(|_, _: &menus::MinimizeWindow, window, _| {
                window.minimize_window();
            }))
            .on_action(cx.listener(|_, _: &menus::ZoomWindow, window, _| window.zoom_window()))
            .on_action(cx.listener(|_, _: &menus::ReportIssue, _, cx| {
                cx.open_url("https://github.com/kcne/patchbay/issues/new");
            }))
            .on_action(
                cx.listener(|this, _: &menus::NewPatch, window, cx| this.new_patch(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menus::NewShell, window, cx| this.new_shell(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menus::CloseTab, window, cx| this.close_tab(window, cx)),
            )
            .on_action(cx.listener(|this, _: &menus::PreviousTab, window, cx| {
                this.next_tab(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::NextTab, window, cx| {
                this.next_tab(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::OpenInGhostty, window, cx| {
                this.ghostty_here(window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::Tab1, window, cx| {
                this.tab_at(0, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::Tab2, window, cx| {
                this.tab_at(1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::Tab3, window, cx| {
                this.tab_at(2, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::Tab4, window, cx| {
                this.tab_at(3, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::Tab5, window, cx| {
                this.tab_at(4, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::Tab6, window, cx| {
                this.tab_at(5, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::Tab7, window, cx| {
                this.tab_at(6, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::Tab8, window, cx| {
                this.tab_at(7, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::Tab9, window, cx| {
                this.tab_at(8, window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::SearchPatches, window, cx| {
                this.toggle_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &menus::About, window, cx| this.about(window, cx)))
            // The ask card's keys; a terminal that has focus keeps them for itself.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.composing
                    && !this.is_covered()
                    && !this.in_terminal(window, cx)
                    && !this.card_takes_escape(window, cx)
                    && event.keystroke.key == "escape"
                {
                    this.leave_composer(cx);
                    cx.stop_propagation();
                } else if !this.is_covered()
                    && !this.in_composer(window, cx)
                    && !this.adrift.is_focused(window)
                    && !this.in_terminal(window, cx)
                    && let Some(rail) = this.keyed_rail(window, cx)
                {
                    rail.update(cx, |rail, cx| rail.key_down(event, window, cx));
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_ground)
            .child(
                div()
                    .debug_selector(|| "toolbar".to_string())
                    .flex_none()
                    .h(px(pb_theme::SIZE_TITLE_BAR))
                    .child(toolbar),
            )
            .children(self.notice_line(&theme, cx))
            .child(div().flex_1().min_h(px(0.0)).child(self.dock.area.clone()))
            .child(div().track_focus(&self.adrift))
            .children(self.handoff_modal(&theme, cx).map(deferred))
            .children(self.layer.clone().map(deferred))
            .children(self.search.clone().map(deferred))
            .children(self.sheet.clone().map(deferred))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use pb_proto::PatchSummary;

    use super::*;
    use crate::store::tests::patch;

    /// A shell in a test window, after the store heard `patches`.
    fn open(
        cx: &mut TestAppContext,
        patches: Vec<PatchSummary>,
    ) -> (Entity<Shell>, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(patches));
        let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, None));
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
    fn a_picked_patch_shows_its_tabs_and_graph(cx: &mut TestAppContext) {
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
        let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, None));
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("workflow-graph").is_none());

        cx.simulate_keystrokes("down");

        assert!(cx.debug_bounds("tab-bar").is_some());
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
        let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, None));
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
        let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, None));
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
    fn the_patch_page_draws_no_workflow_graph(cx: &mut TestAppContext) {
        // patch-1 runs a workflow, patch-2 a session.
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(vec![
            patch(1, "running"),
            patch(2, "running"),
        ]));
        let _ = tell.send(Heard::Patch(Box::new(crate::graph::tests::ship_view())));
        let mut session = serde_json::to_value(crate::graph::tests::ship_view()).expect("json");
        session["summary"] = serde_json::to_value(patch(2, "running")).expect("json");
        session["graph"] = serde_json::Value::Null;
        let session: pb_proto::PatchView = serde_json::from_value(session).expect("a view");
        let _ = tell.send(Heard::Patch(Box::new(session)));
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, None));
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();

        for name in ["patch-1", "patch-2"] {
            cx.simulate_keystrokes("down");
            cx.run_until_parked();
            assert_eq!(picked(&shell, cx).as_deref(), Some(name));
            assert!(cx.debug_bounds("tab-bar").is_some(), "{name}");
            assert!(cx.debug_bounds("workflow-graph").is_none(), "{name}");
            // A page of its own, next to the window's.
            cx.dispatch_action(menus::AddPatchPage);
            cx.run_until_parked();
            assert!(cx.debug_bounds("workflow-graph").is_none(), "{name}");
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
        let (shell, cx) = open(cx, patches);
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
                "patch-1", "patch-2", "patch-3", "patch-6", "patch-6", "patch-3", "patch-2",
                "patch-1", "patch-1"
            ]
        );
    }

    #[gpui::test]
    fn a_click_on_a_row_picks_it(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, vec![patch(1, "running"), patch(2, "running")]);

        let row = cx
            .debug_bounds("patch-row-patch-2")
            .expect("row 2 is drawn");
        cx.simulate_click(row.center(), Modifiers::none());

        assert_eq!(picked(&shell, cx).as_deref(), Some("patch-2"));
    }

    #[gpui::test]
    fn the_home_row_stays_pinned_while_the_list_scrolls(cx: &mut TestAppContext) {
        let patches = (1..=60).map(|n| patch(n, "running")).collect();
        let (_shell, cx) = open(cx, patches);
        let before = cx.debug_bounds("home-row").expect("the Home row is drawn");
        let list = cx
            .debug_bounds("widget-patches")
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
    fn a_long_list_in_its_widget_stays_in_the_window(cx: &mut TestAppContext) {
        let many: Vec<_> = (1..=120).map(|n| patch(n, "running")).collect();

        let (_shell, cx) = open(cx, many);

        let window = cx.update(|window, _| window.viewport_size());
        let list = cx
            .debug_bounds("widget-patches")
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
        // Finished, so the tree follows neither for what runs on it.
        let _ = tell.send(Heard::Patches(vec![
            patch(1, "finished"),
            patch(2, "finished"),
        ]));
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (shell, cx) =
            cx.add_window_view(|window, cx| Shell::build(window, cx, heard, Some(watch), None));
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
        let _ = tell.send(Heard::Patches(vec![patch(2, "finished")]));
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
        let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, None));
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
        let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, None));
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
