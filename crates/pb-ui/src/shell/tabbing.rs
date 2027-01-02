//! What the window does with its patch pages' tab bars.

#[cfg(test)]
use std::collections::VecDeque;

use gpui::{
    AnyElement, App, Context, Focusable as _, InteractiveElement as _, IntoElement, ParentElement,
    Styled, Window, div,
};
use pb_proto::{
    Method, PatchId, PatchStatus, RunKey, TerminalClose, TerminalId, TerminalKind, TerminalOpen,
};
use pb_theme::Theme;

use super::Shell;
use crate::session::{Picked, note_line};
use crate::store::Link;
use crate::tabs::{PageTabs, Selected, Tab, TabBar, TabKind, picked_terminal, plus_menu};

/// Which patch page: none for the window's own, else the widget's id.
pub(crate) type PageKey = Option<String>;

impl Shell {
    pub(super) fn page_patch(&self, key: &PageKey, cx: &App) -> Option<PatchId> {
        match key {
            None => self.store.read(cx).pick,
            Some(id) => self.widget_patch(id, cx),
        }
    }

    pub(super) fn page_key(&self, id: &str) -> PageKey {
        let main = self.dock.main_page().is_some_and(|main| main.id == id);
        (!main).then(|| id.to_string())
    }

    /// Settles the page's tabs on what the daemon last said, and gives the
    /// selected terminal and every shell tab (for its title) a pane. Answers
    /// the terminal the page shows.
    pub(super) fn sync_tabs(
        &mut self,
        key: PageKey,
        cx: &mut Context<'_, Self>,
    ) -> Option<TerminalId> {
        let patch = self.page_patch(&key, cx)?;
        let view = self.store.read(cx).view(patch)?.clone();
        let page = self.tabs.entry((key.clone(), patch)).or_default();
        page.settle(&view);
        let terminal = page.terminal(&view);
        let selected = page.selected.clone();
        let tabs = page.tabs(&view, &[], |_| None);
        let shells = tabs
            .iter()
            .filter(|tab| tab.kind == TabKind::Shell)
            .filter_map(|tab| tab.terminal);
        for at in shells.chain(terminal) {
            // A shell the view doesn't know yet was only just opened.
            let opened = (selected == Some(Selected::Shell(at))).then_some(Picked {
                run: None,
                terminal: at,
                state: pb_proto::RunState::Live,
                ended: None,
            });
            if let Some(picked) = picked_terminal(&view, at).or(opened) {
                self.pane_for(picked, cx);
            }
        }
        if let Some(page) = self.tabs.get_mut(&(key, patch))
            && page.scrolled_to != terminal
        {
            page.scrolled_to = terminal;
            if let Some(at) = page.position(&view, &tabs) {
                // The Conductor stays in place, outside what scrolls.
                let fixed = usize::from(
                    tabs.first()
                        .is_some_and(|tab| tab.kind == TabKind::Conductor),
                );
                page.scroll.scroll_to_item(at.saturating_sub(fixed));
            }
        }
        terminal
    }

    /// Gives the window's page a tab for `run`'s handoff, and picks it.
    pub(crate) fn open_handoff_tab(&mut self, patch: PatchId, run: RunKey) {
        let page = self.tabs.entry((None, patch)).or_default();
        page.handoff = Some(run);
        page.by_hand = true;
        page.selected = Some(Selected::Handoff);
    }

    pub(crate) fn close_handoff_tab(&mut self, patch: PatchId) {
        if let Some(page) = self.tabs.get_mut(&(None, patch)) {
            page.handoff = None;
            if page.selected == Some(Selected::Handoff) {
                page.by_hand = false;
                page.selected = None;
            }
        }
    }

    /// The window's page is on `patch`'s handoff tab.
    pub(crate) fn handoff_tab_selected(&self, patch: PatchId) -> bool {
        self.tabs
            .get(&(None, patch))
            .is_some_and(|page| page.selected == Some(Selected::Handoff))
    }

    /// Leaving a patch forgets what its page showed without being asked.
    pub(super) fn forget_defaults(&mut self) {
        for ((key, _), page) in &mut self.tabs {
            if key.is_none() && !page.by_hand {
                page.selected = None;
            }
        }
    }

    /// The terminal the page `key` shows, synced or not yet.
    pub(super) fn tab_terminal(&self, key: &PageKey, cx: &App) -> Option<TerminalId> {
        let patch = self.page_patch(key, cx)?;
        let view = self.store.read(cx).view(patch)?;
        match self.tabs.get(&(key.clone(), patch)) {
            Some(page) if page.selected.is_some() => page.terminal(view),
            _ => {
                let mut page = PageTabs::default();
                page.settle(view);
                page.terminal(view)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn shells_asked(&self) -> usize {
        self.asked_shell.values().map(VecDeque::len).sum()
    }

    /// The page's tabs, and where the selected one is.
    pub(crate) fn page_tabs(&self, key: &PageKey, cx: &App) -> (Vec<Tab>, Option<usize>) {
        let store = self.store.read(cx);
        let Some(patch) = self.page_patch(key, cx) else {
            return (Vec::new(), None);
        };
        let (Some(view), Some(page)) = (store.view(patch), self.tabs.get(&(key.clone(), patch)))
        else {
            return (Vec::new(), None);
        };
        let tabs = page.tabs(view, &store.queue(Some(patch)), |terminal| {
            self.panes.get(&terminal)?.read(cx).title(cx)
        });
        let selected = page.position(view, &tabs);
        (tabs, selected)
    }

    /// The patch page the keys are about: the one whose terminal has them,
    /// else the window's own.
    fn keyed_page(&self, window: &Window, cx: &App) -> PageKey {
        let focused = self.panes.iter().find_map(|(terminal, pane)| {
            pane.read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
                .then_some(*terminal)
        });
        focused
            .and_then(|terminal| {
                self.pages_in_front(cx)
                    .iter()
                    .find(|id| self.page_terminal(id, cx) == Some(terminal))
                    .map(|id| self.page_key(id))
            })
            .flatten()
    }

    /// A tab key or menu item acts only on a patch page the person can see.
    fn tabs_key(&self, window: &Window, cx: &App) -> Option<PageKey> {
        if self.is_covered() || self.review_in_front(cx) {
            return None;
        }
        let key = self.keyed_page(window, cx);
        self.page_seen(&key, cx).then_some(key)
    }

    /// A page showing `key` is where the person can see it.
    pub(super) fn page_seen(&self, key: &PageKey, cx: &App) -> bool {
        // The composer covers the window's own page.
        !(self.composing && key.is_none())
            && self
                .pages_in_front(cx)
                .iter()
                .any(|id| self.page_key(id) == *key)
    }

    /// Shows the tab at `at`. Keys that were in a terminal go on into the new one.
    fn pick_tab(&mut self, key: PageKey, at: usize, typing: bool, cx: &mut Context<'_, Self>) {
        let (tabs, _) = self.page_tabs(&key, cx);
        let (Some(tab), Some(patch)) = (tabs.get(at), self.page_patch(&key, cx)) else {
            return;
        };
        self.tabs.entry((key.clone(), patch)).or_default().pick(tab);
        self.shell_refused = None;
        if typing {
            self.focus_next = tab.terminal.map(|terminal| (key, terminal));
        }
        self.sync_pane(cx);
    }

    /// ⌘1–⌘9: the tab at that place.
    pub(super) fn tab_at(&mut self, at: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(key) = self.tabs_key(window, cx) else {
            return;
        };
        let typing = self.in_terminal(window, cx);
        self.pick_tab(key, at, typing, cx);
    }

    /// ⌘⇧[ and ⌘⇧]: the previous or next tab, round.
    pub(super) fn next_tab(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(key) = self.tabs_key(window, cx) else {
            return;
        };
        let (tabs, selected) = self.page_tabs(&key, cx);
        if tabs.is_empty() {
            return;
        }
        let step = if forward { 1 } else { tabs.len() - 1 };
        let at = selected.map_or(0, |at| (at + step) % tabs.len());
        let typing = self.in_terminal(window, cx);
        self.pick_tab(key, at, typing, cx);
    }

    /// ⌘W and the preview's ×: closes a shell or preview tab, showing its
    /// neighbour if it was the selected one.
    fn close_tab_at(&mut self, key: PageKey, at: usize, cx: &mut Context<'_, Self>) {
        let (tabs, selected) = self.page_tabs(&key, cx);
        let (Some(tab), Some(patch)) = (tabs.get(at), self.page_patch(&key, cx)) else {
            return;
        };
        match tab.kind {
            TabKind::Shell if self.connected(cx) => {
                if let Some(terminal) = tab.terminal {
                    self.command(Method::TerminalClose(TerminalClose::new(terminal)));
                }
            }
            TabKind::Handoff => {}
            TabKind::Preview if tabs.len() > 1 => {}
            _ => return,
        }
        let neighbour = tabs.get(at.checked_sub(1).unwrap_or(1));
        let page = self.tabs.entry((key, patch)).or_default();
        if tab.kind == TabKind::Preview {
            page.preview = None;
        }
        let handoff = tab.kind == TabKind::Handoff;
        if handoff {
            page.handoff = None;
        }
        if selected == Some(at) {
            match neighbour {
                Some(neighbour) => page.pick(neighbour),
                None => page.selected = None,
            }
        }
        if handoff {
            self.handoff = None;
        }
        self.sync_pane(cx);
    }

    pub(super) fn close_tab(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(key) = self.tabs_key(window, cx) else {
            return;
        };
        if let (_, Some(at)) = self.page_tabs(&key, cx) {
            self.close_tab_at(key, at, cx);
        }
    }

    fn connected(&self, cx: &App) -> bool {
        self.store.read(cx).link == Link::Connected
    }

    /// Whether `patch` is there, with a workdir for a shell or Ghostty.
    fn patch_open(&self, patch: PatchId, cx: &App) -> bool {
        self.store
            .read(cx)
            .patches
            .iter()
            .any(|one| one.id == patch && one.status != PatchStatus::Closed)
    }

    /// Whether ⌘T would ask for a shell on the page `key`.
    pub(super) fn takes_shell(&self, key: &PageKey, cx: &App) -> bool {
        self.connected(cx)
            && self
                .page_patch(key, cx)
                .is_some_and(|patch| self.patch_open(patch, cx))
    }

    fn open_shell(&mut self, key: PageKey, cx: &mut Context<'_, Self>) {
        let Some(patch) = self.page_patch(&key, cx) else {
            return;
        };
        if !self.takes_shell(&key, cx) {
            return;
        }
        self.shell_refused = None;
        self.asked_shell.entry(patch).or_default().push_back(key);
        self.command(Method::TerminalOpen(TerminalOpen::new(
            patch,
            TerminalKind::Shell,
        )));
        cx.notify();
    }

    pub(super) fn new_shell(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(key) = self.tabs_key(window, cx) {
            self.open_shell(key, cx);
        }
    }

    /// The oldest shell still owed on `patch`, and no longer owed: the daemon
    /// answers in the order it was asked.
    pub(super) fn forget_shell(&mut self, patch: PatchId) -> Option<PageKey> {
        self.asked_shell.get_mut(&patch)?.pop_front()
    }

    /// The shell the person asked for is there: its tab is shown, with the keys.
    pub(super) fn shell_opened(
        &mut self,
        patch: PatchId,
        terminal: TerminalId,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(key) = self.forget_shell(patch) else {
            return;
        };
        let page = self.tabs.entry((key.clone(), patch)).or_default();
        page.selected = Some(Selected::Shell(terminal));
        page.by_hand = true;
        self.focus_next = Some((key, terminal));
        self.sync_pane(cx);
        cx.notify();
    }

    /// Gives the keys to the terminal a key press or a new shell asked for,
    /// once this frame has drawn it.
    pub(super) fn take_keys(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some((key, terminal)) = self.focus_next.take() else {
            return;
        };
        cx.defer_in(window, move |shell, window, cx| {
            let on_page = if key.is_none() && shell.conductor.shown {
                shell.shown
            } else {
                shell.tab_terminal(&key, cx)
            };
            if shell.is_covered()
                || (shell.composing && key.is_none())
                || shell.review_in_front(cx)
                || on_page != Some(terminal)
            {
                return;
            }
            if let Some(pane) = shell.panes.get(&terminal) {
                let focus = pane.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            }
        });
    }

    fn open_in_ghostty(&mut self, key: &PageKey, cx: &mut Context<'_, Self>) {
        let patch = self
            .page_patch(key, cx)
            .filter(|patch| self.patch_open(*patch, cx));
        let store = self.store.read(cx);
        let Some(workdir) = patch
            .and_then(|patch| store.patches.iter().find(|one| one.id == patch))
            .map(|one| one.workdir.clone())
        else {
            return;
        };
        let ghostty = self.ghostty.clone();
        let opening = cx
            .background_executor()
            .spawn(async move { ghostty(&workdir) });
        cx.spawn(async move |shell, cx| {
            if !opening.await {
                let _ = shell.update(cx, |shell, cx| {
                    shell.dock.notice = Some("Ghostty isn't installed.".to_string());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Ghostty needs only the patch's workdir, so no page has to be in front.
    pub(crate) fn ghostty_here(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.is_covered() && !self.composing && !self.review_in_front(cx) {
            let key = self.keyed_page(window, cx);
            self.open_in_ghostty(&key, cx);
        }
    }

    /// The page's top row.
    pub(super) fn tab_bar(
        &self,
        key: PageKey,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let (tabs, selected) = self.page_tabs(&key, cx);
        let patch = self.page_patch(&key, cx);
        let id = format!("tab-bar-{}", key.as_deref().unwrap_or("window"));
        let mut bar = TabBar::new(gpui::SharedString::from(id), tabs)
            .selected(selected)
            .theme(theme.clone());
        if let Some(page) = patch.and_then(|patch| self.tabs.get(&(key.clone(), patch))) {
            bar = bar.scroll(&page.scroll);
        }
        let shell = cx.entity();
        let (on_pick, on_close) = (key.clone(), key.clone());
        bar = bar
            .on_pick({
                let shell = shell.clone();
                move |at, _, cx| {
                    let at = *at;
                    shell.update(cx, |shell, cx| {
                        shell.pick_tab(on_pick.clone(), at, false, cx);
                    });
                }
            })
            .on_close({
                let shell = shell.clone();
                move |at, _, cx| {
                    let at = *at;
                    shell.update(cx, |shell, cx| {
                        shell.close_tab_at(on_close.clone(), at, cx);
                    });
                }
            });
        if patch.is_some_and(|patch| self.patch_open(patch, cx)) {
            bar = bar.plus(self.connected(cx), move |menu, _, _| {
                let (new_shell, ghostty) = (shell.clone(), shell.clone());
                let (first, second) = (key.clone(), key.clone());
                plus_menu(
                    menu,
                    move |_, cx| {
                        new_shell.update(cx, |shell, cx| shell.open_shell(first.clone(), cx));
                    },
                    move |_, cx| {
                        ghostty.update(cx, |shell, cx| shell.open_in_ghostty(&second, cx));
                    },
                )
            });
        }
        bar.into_any_element()
    }

    /// Why the daemon opened no shell, under the terminal of the patch it was for.
    pub(super) fn shell_refusal(&self, patch: PatchId, theme: &Theme) -> Option<AnyElement> {
        let (refused, why) = self.shell_refused.as_ref()?;
        (*refused == patch).then(|| {
            div()
                .flex_none()
                .debug_selector(|| "shell-refused".to_string())
                .child(note_line(theme, why.clone()))
                .into_any_element()
        })
    }
}
