//! The patch page's tab bar: the Conductor, live runs, shell tabs, one preview
//! tab and `+`. It shows what runs now and never moves what the person reads.

use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, ElementId, FontStyle, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_component::Disableable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use pb_proto::{
    AskView, PatchStatus, PatchTerminalView, PatchView, RunKey, RunState, RunView, TerminalId,
    TerminalKind,
};
use pb_theme::Theme;

use crate::components::{Led, Tone};
use crate::menus::{NewShell, OpenInGhostty};
use crate::session::{Picked, picked_run};
use crate::skin::{tokens, typeset};
use crate::tree::run_label;

/// What a tab is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TabKind {
    /// The patch's Conductor.
    Conductor,
    /// A run: live, or over while still the tab picked.
    Run { ended: bool, asking: bool },
    /// A shell tab.
    Shell,
    /// The preview of a run that is over.
    Preview,
    /// A run's handoff, opened from the Handoffs widget.
    Handoff,
}

/// One tab of the bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tab {
    pub kind: TabKind,
    /// None for a handoff's tab.
    pub terminal: Option<TerminalId>,
    /// The run a run or preview tab is of.
    pub run: Option<RunKey>,
    pub label: String,
}

/// The tab picked on a page. Each knows enough to stay when the view moves on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Selected {
    /// Whichever terminal is the Conductor's now.
    Conductor,
    Shell(TerminalId),
    Run {
        key: RunKey,
        terminal: TerminalId,
    },
    Preview,
    Handoff,
}

/// One page's tabs for one patch, kept since the app started.
#[derive(Default)]
pub(crate) struct PageTabs {
    pub selected: Option<Selected>,
    /// The person picked it; a default is forgotten when they leave the patch.
    pub by_hand: bool,
    /// The one run that is over, opened from the graph or the Runs list.
    pub preview: Option<(RunKey, TerminalId)>,
    /// The run whose handoff has a tab.
    pub handoff: Option<RunKey>,
    pub scroll: ScrollHandle,
    /// The tab last scrolled into view.
    pub scrolled_to: Option<TerminalId>,
    /// A patch just started: the Conductor is picked before its terminal opens.
    awaiting_conductor: bool,
}

impl PageTabs {
    /// Picks the Conductor of a patch that may not have one yet.
    pub(crate) fn await_conductor(&mut self) {
        self.selected = Some(Selected::Conductor);
        self.by_hand = true;
        self.awaiting_conductor = true;
    }

    /// The person picked `tab`.
    pub(crate) fn pick(&mut self, tab: &Tab) {
        self.by_hand = true;
        self.awaiting_conductor = false;
        self.selected = match (&tab.kind, &tab.run, tab.terminal) {
            (TabKind::Conductor, ..) => Some(Selected::Conductor),
            (TabKind::Preview, ..) => Some(Selected::Preview),
            (TabKind::Handoff, ..) => Some(Selected::Handoff),
            (TabKind::Run { .. }, Some(key), Some(terminal)) => Some(Selected::Run {
                key: key.clone(),
                terminal,
            }),
            (TabKind::Shell | TabKind::Run { .. }, _, terminal) => terminal.map(Selected::Shell),
        };
    }

    /// Opens the run `key`: its own tab while it is live, the Conductor's for
    /// one of its turns, else the preview tab.
    pub(crate) fn open_run(&mut self, view: &PatchView, key: &RunKey) {
        let Some((run, terminal)) = run_of(view, key).and_then(|run| Some((run, run.terminal?)))
        else {
            return;
        };
        let kept = matches!(&self.selected, Some(Selected::Run { key: kept, .. }) if kept == key);
        self.by_hand = true;
        self.selected = Some(if conducts(view, terminal) {
            Selected::Conductor
        } else if kept || (run.state == RunState::Live && view.graph.is_some()) {
            Selected::Run {
                key: key.clone(),
                terminal,
            }
        } else {
            self.preview = Some((key.clone(), terminal));
            Selected::Preview
        });
    }

    /// Keeps the selection while it still stands for something; else shows the
    /// Conductor, else what the page would pick by itself.
    pub(crate) fn settle(&mut self, view: &PatchView) {
        self.leave_preview(view);
        let closed = view.summary.status == PatchStatus::Closed;
        self.awaiting_conductor &= !closed && conductors(view).next().is_none();
        let stands = match &self.selected {
            None => false,
            Some(Selected::Conductor) => {
                self.awaiting_conductor || conductors(view).next().is_some()
            }
            // One the view doesn't know yet was only just opened.
            Some(Selected::Shell(terminal)) => {
                !closed
                    && !view
                        .terminals
                        .iter()
                        .any(|tab| tab.terminal == *terminal && tab.closed.is_some())
            }
            Some(Selected::Run { .. }) => !closed,
            Some(Selected::Preview) => self.preview.is_some(),
            Some(Selected::Handoff) => self.handoff.is_some(),
        };
        if stands {
            return;
        }
        self.by_hand = false;
        self.selected = if conductor_tab(view, false).is_some() {
            Some(Selected::Conductor)
        } else {
            picked_run(view, None, None).and_then(|picked| {
                let key = picked.run?;
                if picked.state == RunState::Live {
                    Some(Selected::Run {
                        key,
                        terminal: picked.terminal,
                    })
                } else {
                    self.preview = Some((key, picked.terminal));
                    Some(Selected::Preview)
                }
            })
        };
    }

    /// A previewed run that is live again has its own tab, which takes the
    /// preview's place and its selection.
    fn leave_preview(&mut self, view: &PatchView) {
        let Some((key, _)) = &self.preview else {
            return;
        };
        let live = run_of(view, key)
            .filter(|run| view.graph.is_some() && run.state == RunState::Live)
            .and_then(|run| run.terminal)
            .filter(|terminal| !conducts(view, *terminal));
        let Some(terminal) = live else {
            return;
        };
        if self.selected == Some(Selected::Preview) {
            self.selected = Some(Selected::Run {
                key: key.clone(),
                terminal,
            });
        }
        self.preview = None;
    }

    /// The terminal of the selected tab.
    pub(crate) fn terminal(&self, view: &PatchView) -> Option<TerminalId> {
        match self.selected.as_ref()? {
            Selected::Conductor => conductor_tab(view, true).map(|tab| tab.terminal),
            Selected::Shell(terminal) => Some(*terminal),
            Selected::Run { key, terminal } => Some(
                run_of(view, key)
                    .and_then(|run| run.terminal)
                    .unwrap_or(*terminal),
            ),
            Selected::Preview => self.preview.as_ref().map(|(_, terminal)| *terminal),
            Selected::Handoff => None,
        }
    }

    /// The bar, left to right. `title` is what a terminal calls itself.
    pub(crate) fn tabs(
        &self,
        view: &PatchView,
        asks: &[&AskView],
        title: impl Fn(TerminalId) -> Option<String>,
    ) -> Vec<Tab> {
        let closed = view.summary.status == PatchStatus::Closed;
        let selected = self.selected == Some(Selected::Conductor);
        let mut tabs: Vec<Tab> = conductor_tab(view, selected)
            .map(|conductor| Tab {
                kind: TabKind::Conductor,
                terminal: Some(conductor.terminal),
                run: None,
                label: "Conductor".to_string(),
            })
            .into_iter()
            .collect();
        if !closed {
            tabs.extend(self.run_tabs(view, asks));
            tabs.extend(self.shell_tabs(view, title));
        }
        if let Some((key, terminal)) = &self.preview {
            tabs.push(Tab {
                kind: TabKind::Preview,
                terminal: Some(*terminal),
                run: Some(key.clone()),
                label: run_label(key),
            });
        }
        if let Some(key) = &self.handoff {
            tabs.push(Tab {
                kind: TabKind::Handoff,
                terminal: None,
                run: Some(key.clone()),
                label: format!("handoff {}", run_label(key)),
            });
        }
        tabs
    }

    /// Where the selected tab is in `tabs`.
    pub(crate) fn position(&self, view: &PatchView, tabs: &[Tab]) -> Option<usize> {
        if self.selected == Some(Selected::Handoff) {
            return tabs.iter().position(|tab| tab.kind == TabKind::Handoff);
        }
        let terminal = Some(self.terminal(view)?);
        let preview = self.selected == Some(Selected::Preview);
        tabs.iter()
            .position(|tab| tab.terminal == terminal && (tab.kind == TabKind::Preview) == preview)
    }

    /// One tab per live run, in start order, and the selected one though its
    /// run is over. A session phase's runs are turns, with no tab.
    fn run_tabs(&self, view: &PatchView, asks: &[&AskView]) -> Vec<Tab> {
        let kept = match &self.selected {
            Some(Selected::Run { key, terminal }) => Some((key, *terminal)),
            _ => None,
        };
        let mut runs: Vec<&RunView> = view
            .steps
            .iter()
            .flat_map(|step| &step.runs)
            .filter(|run| {
                let is_kept = kept.is_some_and(|(key, _)| *key == run.key);
                view.graph.is_some()
                    && run.terminal.is_some_and(|at| !conducts(view, at))
                    && (run.state == RunState::Live || is_kept)
            })
            .collect();
        runs.sort_by_key(|run| run.started);
        let mut tabs: Vec<Tab> = runs
            .into_iter()
            .filter_map(|run| {
                Some(Tab {
                    kind: TabKind::Run {
                        ended: run.state != RunState::Live,
                        asking: asks.iter().any(|ask| ask.run.as_ref() == Some(&run.key)),
                    },
                    terminal: Some(run.terminal?),
                    run: Some(run.key.clone()),
                    label: run_label(&run.key),
                })
            })
            .collect();
        // A later phase's view no longer has the run being read: it stays too.
        if let Some((key, terminal)) = kept
            && run_of(view, key).is_none()
        {
            tabs.insert(
                0,
                Tab {
                    kind: TabKind::Run {
                        ended: true,
                        asking: false,
                    },
                    terminal: Some(terminal),
                    run: Some(key.clone()),
                    label: run_label(key),
                },
            );
        }
        tabs
    }

    /// The open shell tabs, oldest first, and one just opened.
    fn shell_tabs(
        &self,
        view: &PatchView,
        title: impl Fn(TerminalId) -> Option<String>,
    ) -> Vec<Tab> {
        let mut shells: Vec<&PatchTerminalView> = view
            .terminals
            .iter()
            .filter(|tab| tab.kind == TerminalKind::Shell && tab.closed.is_none())
            .collect();
        shells.sort_by_key(|tab| tab.opened);
        let mut terminals: Vec<TerminalId> = shells.iter().map(|tab| tab.terminal).collect();
        if let Some(Selected::Shell(pending)) = self.selected
            && !view.terminals.iter().any(|tab| tab.terminal == pending)
        {
            terminals.push(pending);
        }
        terminals
            .into_iter()
            .map(|terminal| Tab {
                kind: TabKind::Shell,
                terminal: Some(terminal),
                run: None,
                label: title(terminal).unwrap_or_else(|| "shell".to_string()),
            })
            .collect()
    }
}

/// The Conductor's terminals, open and closed.
fn conductors(view: &PatchView) -> impl Iterator<Item = &PatchTerminalView> {
    view.terminals
        .iter()
        .filter(|tab| tab.kind == TerminalKind::Conductor)
}

/// Whether `terminal` is a Conductor's.
fn conducts(view: &PatchView, terminal: TerminalId) -> bool {
    conductors(view).any(|tab| tab.terminal == terminal)
}

/// The newest open Conductor terminal. A closed patch, and a page already on
/// the Conductor while the daemon opens the next, have the newest one's recording.
fn conductor_tab(view: &PatchView, selected: bool) -> Option<&PatchTerminalView> {
    let open = conductors(view)
        .filter(|tab| tab.closed.is_none())
        .max_by_key(|tab| tab.opened);
    let recorded = selected || view.summary.status == PatchStatus::Closed;
    open.or_else(|| {
        recorded
            .then(|| conductors(view).max_by_key(|tab| tab.opened))
            .flatten()
    })
}

fn run_of<'a>(view: &'a PatchView, key: &RunKey) -> Option<&'a RunView> {
    view.steps
        .iter()
        .flat_map(|step| &step.runs)
        .find(|run| run.key == *key)
}

/// What a session pane shows for `terminal`, a run's or a patch terminal's;
/// none when the view doesn't have it.
pub(crate) fn picked_terminal(view: &PatchView, terminal: TerminalId) -> Option<Picked> {
    let run = view
        .steps
        .iter()
        .flat_map(|step| &step.runs)
        .find(|run| run.terminal == Some(terminal) && !conducts(view, terminal));
    if let Some(run) = run {
        return Some(Picked {
            run: Some(run.key.clone()),
            terminal,
            state: run.state,
            ended: run.ended,
        });
    }
    let own = view.terminals.iter().find(|tab| tab.terminal == terminal)?;
    Some(Picked {
        run: None,
        terminal,
        state: if own.closed.is_some() {
            RunState::Done
        } else {
            RunState::Live
        },
        ended: own.closed,
    })
}

type OnTab = Rc<dyn Fn(&usize, &mut Window, &mut App)>;
type Plus = Rc<dyn Fn(PopupMenu, &mut Window, &mut App) -> PopupMenu>;

/// The patch page's top row. The Conductor and `+` stay in place; the other
/// tabs scroll sideways.
#[derive(IntoElement)]
pub struct TabBar {
    id: ElementId,
    tabs: Vec<Tab>,
    selected: Option<usize>,
    scroll: ScrollHandle,
    on_pick: Option<OnTab>,
    on_close: Option<OnTab>,
    plus: Option<(bool, Plus)>,
    theme: Option<Theme>,
}

impl TabBar {
    pub(crate) fn new(id: impl Into<ElementId>, tabs: Vec<Tab>) -> Self {
        Self {
            id: id.into(),
            tabs,
            selected: None,
            scroll: ScrollHandle::new(),
            on_pick: None,
            on_close: None,
            plus: None,
            theme: None,
        }
    }

    pub(crate) fn selected(mut self, selected: Option<usize>) -> Self {
        self.selected = selected;
        self
    }

    pub(crate) fn scroll(mut self, scroll: &ScrollHandle) -> Self {
        self.scroll = scroll.clone();
        self
    }

    /// A click on the tab at that place.
    pub(crate) fn on_pick(
        mut self,
        on_pick: impl Fn(&usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_pick = Some(Rc::new(on_pick));
        self
    }

    /// A click on a preview tab's close button.
    pub(crate) fn on_close(
        mut self,
        on_close: impl Fn(&usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_close = Some(Rc::new(on_close));
        self
    }

    /// The `+` key and what its menu holds; disabled while the daemon is away.
    pub(crate) fn plus(
        mut self,
        enabled: bool,
        menu: impl Fn(PopupMenu, &mut Window, &mut App) -> PopupMenu + 'static,
    ) -> Self {
        self.plus = Some((enabled, Rc::new(menu)));
        self
    }

    pub(crate) fn theme(mut self, theme: Theme) -> Self {
        self.theme = Some(theme);
        self
    }

    fn tab(&self, at: usize, tab: &Tab, theme: &Theme) -> impl IntoElement + use<> {
        let selected = self.selected == Some(at);
        let mark = match tab.kind {
            TabKind::Run { ended: true, .. } => {
                Some(div().text_color(theme.text_3).child("✓").into_any_element())
            }
            TabKind::Run { asking, .. } => {
                let tone = if asking {
                    Tone::NeedsYou
                } else {
                    Tone::Running
                };
                Some(Led::new(tone).theme(theme.clone()).into_any_element())
            }
            _ => None,
        };
        // Run keys are machine text; the preview's is in the system font, the
        // only one of the two with an italic.
        let font = if tab.run.is_some() && !matches!(tab.kind, TabKind::Preview | TabKind::Handoff)
        {
            pb_theme::MONO_XS
        } else {
            pb_theme::SMALL
        };
        let hover = theme.bg_hover;
        // Closing the only tab would open the same run again at once.
        let close = (tab.kind == TabKind::Handoff
            || (tab.kind == TabKind::Preview && self.tabs.len() > 1))
            .then(|| self.on_close.clone())
            .flatten()
            .map(|on_close| {
                div()
                    .id(("tab-close", at))
                    .debug_selector(|| "tab-close".to_string())
                    .text_color(theme.text_3)
                    .child("×")
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_close(&at, window, cx);
                    })
            });
        typeset(div(), font)
            .id(("tab", at))
            .debug_selector(move || format!("tab-{at}"))
            .flex_none()
            .h_full()
            .px(px(pb_theme::SPACE_3))
            .flex()
            .items_center()
            .gap(px(pb_theme::SPACE_2))
            .border_r_1()
            .border_color(theme.line)
            .when(selected, |tab| tab.bg(theme.bg_selected))
            .hover(|tab| tab.bg(hover))
            .text_color(if selected { theme.text_1 } else { theme.text_2 })
            .when(tab.kind == TabKind::Preview, |mut tab| {
                tab.style().text.font_style = Some(FontStyle::Italic);
                tab
            })
            .when_some(self.on_pick.clone(), |tab, on_pick| {
                tab.on_click(move |_, window, cx| on_pick(&at, window, cx))
            })
            .children(mark)
            .child(
                div()
                    // As wide as a graph step, which names the same things.
                    .max_w(px(pb_theme::SIZE_STEP_W))
                    .truncate()
                    .child(SharedString::from(tab.label.clone())),
            )
            .children(close)
    }
}

impl RenderOnce for TabBar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = self.theme.clone().unwrap_or_else(|| tokens(cx));
        let fixed = usize::from(
            self.tabs
                .first()
                .is_some_and(|tab| tab.kind == TabKind::Conductor),
        );
        let conductor: Vec<_> = self.tabs[..fixed]
            .iter()
            .enumerate()
            .map(|(at, tab)| self.tab(at, tab, &theme))
            .collect();
        let others: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .skip(fixed)
            .map(|(at, tab)| self.tab(at, tab, &theme))
            .collect();
        let plus = self.plus.clone().map(|(enabled, menu)| {
            div()
                .debug_selector(|| "tab-plus".to_string())
                .flex_none()
                .px(px(pb_theme::SPACE_2))
                .child(
                    Button::new("plus")
                        .label("+")
                        .ghost()
                        .disabled(!enabled)
                        .dropdown_menu(move |popup, window, cx| menu(popup, window, cx)),
                )
        });
        div()
            .id(self.id.clone())
            .debug_selector(|| "tab-bar".to_string())
            .flex_none()
            .w_full()
            .h(px(pb_theme::SIZE_ROW))
            .flex()
            .items_center()
            .border_b_1()
            .border_color(theme.line)
            .children(conductor)
            .child(
                div()
                    .id("tabs-scroll")
                    .debug_selector(|| "tabs-scroll".to_string())
                    .min_w(px(0.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .overflow_x_scroll()
                    .track_scroll(&self.scroll)
                    .children(others),
            )
            .children(plus)
    }
}

/// The `+` menu: a new shell tab, or Ghostty in the patch's workdir.
pub(crate) fn plus_menu(
    menu: PopupMenu,
    new_shell: impl Fn(&mut Window, &mut App) + 'static,
    ghostty: impl Fn(&mut Window, &mut App) + 'static,
) -> PopupMenu {
    menu.item(
        PopupMenuItem::new("New shell")
            .action(Box::new(NewShell))
            .on_click(move |_, window, cx| new_shell(window, cx)),
    )
    .item(
        PopupMenuItem::new("Open in Ghostty")
            .action(Box::new(OpenInGhostty))
            .on_click(move |_, window, cx| ghostty(window, cx)),
    )
}

/// Opens Ghostty in `workdir`; false when macOS has no Ghostty to open.
pub(crate) fn open_ghostty(workdir: &str) -> bool {
    std::process::Command::new("open")
        .args(["-na", "Ghostty", "--args"])
        .arg(format!("--working-directory={workdir}"))
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
impl crate::shell::Shell {
    /// The tabs of the window's patch page, and which one is selected.
    pub(crate) fn tab_list(&self, cx: &App) -> (Vec<Tab>, Option<usize>) {
        self.page_tabs(&None, cx)
    }
}

#[cfg(test)]
mod tests;
