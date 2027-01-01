//! The component gallery: a browser that shows one component at a time, its
//! states as tabs, in dark, light or both themes (D30).

use std::path::PathBuf;

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use pb_proto::{PatchId, PatchStatus, PatchSummary, PatchView, RunState, Stuck};
use pb_theme::{Appearance, SPACE_1, SPACE_2, SPACE_4, SPACE_6, Theme};

use gpui::prelude::FluentBuilder as _;

use crate::card::Answering;
use crate::components::{Key, Led, Tone};
use crate::composer::{Composer, Menu};
use crate::conductor::ConductorRow;
use crate::graph::page_graph;
use crate::layer::AskLayer;
use crate::page::WorkflowGraph;
use crate::patches::{PatchRow, RepoHead, indented, repo_row};
use crate::rail::{AskRail, Form};
use crate::sheet::{Choice, Sheet};
use crate::shell::Shell;
use crate::skin::{tokens, typeset};
use crate::store::{Heard, Link, Refusal, Store};
use crate::tabs::{Tab, TabBar, TabKind};
use crate::toolbar::Toolbar;
use crate::tree::{Filter, Now, RowState, TreeState, tree};

/// The groups of the sidebar, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    Shell,
    PatchList,
    PatchPage,
    Graph,
    Rail,
    Terminal,
}

impl Group {
    const ALL: [Group; 6] = [
        Group::Shell,
        Group::PatchList,
        Group::PatchPage,
        Group::Graph,
        Group::Rail,
        Group::Terminal,
    ];

    fn slug(self) -> &'static str {
        match self {
            Group::Shell => "shell",
            Group::PatchList => "patch-list",
            Group::PatchPage => "patch-page",
            Group::Graph => "graph",
            Group::Rail => "rail",
            Group::Terminal => "terminal",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Group::Shell => "Shell",
            Group::PatchList => "Patch list",
            Group::PatchPage => "Patch page",
            Group::Graph => "Graph",
            Group::Rail => "Rail",
            Group::Terminal => "Terminal",
        }
    }
}

/// Dark, Light or Both, side by side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThemeMode {
    Dark,
    Light,
    Both,
}

impl ThemeMode {
    const ALL: [ThemeMode; 3] = [ThemeMode::Dark, ThemeMode::Light, ThemeMode::Both];

    fn label(self) -> &'static str {
        match self {
            ThemeMode::Dark => "Dark",
            ThemeMode::Light => "Light",
            ThemeMode::Both => "Both",
        }
    }

    /// The panes shown, left to right.
    fn appearances(self) -> &'static [Appearance] {
        match self {
            ThemeMode::Dark => &[Appearance::Dark],
            ThemeMode::Light => &[Appearance::Light],
            ThemeMode::Both => &[Appearance::Dark, Appearance::Light],
        }
    }

    /// What ⌘T switches to.
    fn next(self) -> Self {
        match self {
            ThemeMode::Both => ThemeMode::Dark,
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Both,
        }
    }
}

/// What a render function paints into: the state, the theme and its appearance.
pub(crate) struct Specimen<'a> {
    state: &'static str,
    theme: &'a Theme,
    appearance: Appearance,
}

/// One gallery entry: where it sits, what it's called, its states and how it paints.
pub(crate) struct Entry {
    group: Group,
    pub(crate) slug: &'static str,
    name: &'static str,
    pub(crate) states: &'static [&'static str],
    pub(crate) render: fn(&Specimen<'_>, &mut Window, &mut App) -> AnyElement,
}

/// The one list a new component adds its entry to.
pub(crate) fn entries() -> Vec<Entry> {
    const DEFAULT: &[&str] = &["default"];
    let entry = |group, slug, name, render| Entry {
        group,
        slug,
        name,
        states: DEFAULT,
        render,
    };
    vec![
        Entry {
            group: Group::Shell,
            slug: "dock",
            name: "Dock",
            states: &["default", "bad-layout", "one-line", "handoff"],
            render: dock_specimen,
        },
        entry(Group::Shell, "toolbar", "Toolbar", toolbar_specimen),
        entry(Group::Shell, "led", "Led", led_specimen),
        entry(Group::Shell, "key", "Key", key_specimen),
        entry(
            Group::PatchList,
            "patch-row",
            "Patch row",
            patch_row_specimen,
        ),
        entry(
            Group::PatchList,
            "patch-tree",
            "Patch tree",
            patch_tree_specimen,
        ),
        Entry {
            group: Group::PatchPage,
            slug: "tab-bar",
            name: "Tab bar",
            states: &["runs", "ended", "preview", "overflow", "closed"],
            render: tab_bar_specimen,
        },
        Entry {
            group: Group::PatchPage,
            slug: "composer",
            name: "New patch",
            states: &[
                "empty",
                "filled",
                "starting",
                "refused",
                "broken-workflow",
                "lost-workflow",
                "daemon-away",
                "repo-open",
                "driver-open",
                "autonomy-open",
                "more",
            ],
            render: composer_specimen,
        },
        Entry {
            group: Group::PatchPage,
            slug: "follow-up",
            name: "Follow up",
            states: &["session", "workflows", "unlisted"],
            render: follow_up_specimen,
        },
        Entry {
            group: Group::PatchPage,
            slug: "review-page",
            name: "Review page",
            states: &[
                "files",
                "handoffs",
                "cut",
                "unrecorded",
                "comments",
                "unsent",
                "phase-end",
                "session",
                "session-headless",
            ],
            render: review_specimen,
        },
        entry(Group::Graph, "graph", "Workflow graph", graph_specimen),
        Entry {
            group: Group::Rail,
            slug: "rail",
            name: "Ask rail",
            states: &[
                "permission",
                "question",
                "next",
                "review",
                "home",
                "empty",
                "notice",
                "patch",
            ],
            render: rail_specimen,
        },
        Entry {
            group: Group::Rail,
            slug: "ask-layer",
            name: "Ask queue layer",
            states: &["list", "refused", "empty"],
            render: layer_specimen,
        },
        entry(Group::Terminal, "terminal", "Terminal", terminal_specimen),
        entry(
            Group::Terminal,
            "scrollback",
            "Scrollback",
            scrollback_specimen,
        ),
        Entry {
            group: Group::Terminal,
            slug: "session-pane",
            name: "Session pane",
            states: &["live", "ended", "headless"],
            render: session_specimen,
        },
    ]
}

/// `entry` or `entry/state`, checked against the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryName {
    slug: &'static str,
    state: &'static str,
}

/// The name is not in the registry; says which names are.
#[derive(Debug, thiserror::Error)]
#[error("no gallery entry or state `{0}`; known: {1}")]
pub struct UnknownEntry(String, String);

impl std::str::FromStr for EntryName {
    type Err = UnknownEntry;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (slug, state) = match text.split_once('/') {
            Some((slug, state)) => (slug, Some(state)),
            None => (text, None),
        };
        let entries = entries();
        let Some(entry) = entries.iter().find(|entry| entry.slug == slug) else {
            let known: Vec<_> = entries.iter().map(|entry| entry.slug).collect();
            return Err(UnknownEntry(text.into(), known.join(", ")));
        };
        let state = match state {
            None => entry.states.first().copied(),
            Some(state) => entry.states.iter().find(|known| **known == state).copied(),
        };
        match state {
            Some(state) => Ok(EntryName {
                slug: entry.slug,
                state,
            }),
            None => Err(UnknownEntry(text.into(), entry.states.join(", "))),
        }
    }
}

#[cfg(feature = "offscreen")]
/// The entries and states `--shots` draws for `names`: every state of a bare
/// `entry`, one for `entry/state`, and all of them when none is named.
/// Any wrong name fails the lot, so no run draws half of what was asked.
pub(crate) fn shot_names(names: &[String]) -> Result<Vec<EntryName>, UnknownEntry> {
    let all = || {
        entries().into_iter().flat_map(|entry| {
            entry.states.iter().map(move |state| EntryName {
                slug: entry.slug,
                state,
            })
        })
    };
    if names.is_empty() {
        return Ok(all().collect());
    }
    let mut shots = Vec::new();
    for name in names {
        let parsed: EntryName = name.parse()?;
        if name.contains('/') {
            shots.push(parsed);
        } else {
            shots.extend(all().filter(|shot| shot.slug == parsed.slug));
        }
    }
    Ok(shots)
}

#[cfg(feature = "offscreen")]
impl EntryName {
    pub(crate) fn slug(&self) -> &'static str {
        self.slug
    }

    pub(crate) fn state(&self) -> &'static str {
        self.state
    }
}

/// Where the gallery remembers the last entry it showed: next to, not inside,
/// the daemon's data dir, since it is a dev tool's convenience.
pub fn last_entry_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library/Application Support/Patchbay Gallery")
            .join("last-entry"),
    )
}

/// The gallery view: a sidebar of entries and one entry's states.
pub struct Gallery {
    entries: Vec<Entry>,
    /// Index into `entries` of the entry shown.
    at: usize,
    /// Index into that entry's states.
    state: usize,
    filter: String,
    mode: ThemeMode,
    remembered: PathBuf,
    focus: FocusHandle,
}

impl Gallery {
    /// Opens on `named`, else on the entry remembered in `remembered`, else the first.
    pub fn new(named: Option<EntryName>, remembered: PathBuf, cx: &mut Context<'_, Self>) -> Self {
        let mut gallery = Gallery {
            entries: entries(),
            at: 0,
            state: 0,
            filter: String::new(),
            mode: ThemeMode::Both,
            remembered,
            focus: cx.focus_handle(),
        };
        if let Some(name) = named {
            gallery.go_to(name.slug, name.state);
            gallery.remember();
        } else if let Some(name) = gallery.recall() {
            gallery.go_to(name.slug, name.state);
        }
        gallery
    }

    /// The remembered name, if the file reads and still names an entry.
    fn recall(&self) -> Option<EntryName> {
        let text = std::fs::read_to_string(&self.remembered).ok()?;
        text.trim().parse().ok()
    }

    /// Writes the selection down; a failure is a warning, the gallery carries on.
    fn remember(&self) {
        if self.remembered.as_os_str().is_empty() {
            return;
        }
        let written = self
            .remembered
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&self.remembered, self.selected_name()));
        if let Err(error) = written {
            tracing::warn!(path = %self.remembered.display(), %error, "the gallery could not remember its entry");
        }
    }

    fn selected(&self) -> &Entry {
        &self.entries[self.at]
    }

    fn selected_name(&self) -> String {
        let entry = self.selected();
        format!("{}/{}", entry.slug, entry.states[self.state])
    }

    /// Selects `slug`/`state` without remembering; unknown names change nothing.
    fn go_to(&mut self, slug: &str, state: &str) {
        let Some(at) = self.entries.iter().position(|entry| entry.slug == slug) else {
            return;
        };
        self.at = at;
        self.state = self.entries[at]
            .states
            .iter()
            .position(|known| *known == state)
            .unwrap_or(0);
    }

    fn select(&mut self, slug: &str, state: &str, cx: &mut Context<'_, Self>) {
        self.go_to(slug, state);
        self.remember();
        cx.notify();
    }

    fn matches(&self, entry: &Entry) -> bool {
        let filter = self.filter.to_lowercase();
        entry.slug.contains(&filter) || entry.name.to_lowercase().contains(&filter)
    }

    /// Indices of the entries the filter leaves.
    fn shown(&self) -> Vec<usize> {
        (0..self.entries.len())
            .filter(|at| self.matches(&self.entries[*at]))
            .collect()
    }

    #[cfg(test)]
    fn shown_slugs(&self) -> Vec<&'static str> {
        self.shown()
            .into_iter()
            .map(|at| self.entries[at].slug)
            .collect()
    }

    /// ↑/↓: the next or previous shown entry; stops at either end.
    fn step_entry(&mut self, down: bool, cx: &mut Context<'_, Self>) {
        let shown = self.shown();
        let Some(here) = shown.iter().position(|at| *at == self.at) else {
            return;
        };
        let there = if down {
            (here + 1).min(shown.len() - 1)
        } else {
            here.saturating_sub(1)
        };
        if there != here {
            self.at = shown[there];
            self.state = 0;
            self.remember();
        }
        cx.notify();
    }

    /// ←/→: the next or previous state of the entry; stops at either end.
    fn step_state(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        // Nothing shows, so a state change would land on one never seen.
        if !self.shown().contains(&self.at) {
            return;
        }
        let last = self.selected().states.len() - 1;
        self.state = if forward {
            (self.state + 1).min(last)
        } else {
            self.state.saturating_sub(1)
        };
        self.remember();
        cx.notify();
    }

    /// After the filter changed: keep the selection if it still shows, else the first match.
    fn refilter(&mut self, cx: &mut Context<'_, Self>) {
        let shown = self.shown();
        if let Some(first) = shown.first()
            && !shown.contains(&self.at)
        {
            self.at = *first;
            self.state = 0;
            self.remember();
        }
        cx.notify();
    }

    fn set_mode(&mut self, mode: ThemeMode, cx: &mut Context<'_, Self>) {
        self.mode = mode;
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<'_, Self>) {
        let keystroke = &event.keystroke;
        let modifiers = &keystroke.modifiers;
        if modifiers.platform && keystroke.key == "t" {
            self.set_mode(self.mode.next(), cx);
            return;
        }
        match keystroke.key.as_str() {
            "down" => self.step_entry(true, cx),
            "up" => self.step_entry(false, cx),
            "right" => self.step_state(true, cx),
            "left" => self.step_state(false, cx),
            "escape" => {
                self.filter.clear();
                self.refilter(cx);
            }
            "backspace" => {
                self.filter.pop();
                self.refilter(cx);
            }
            _ => {
                // Plain letters always go to the filter.
                let typed = keystroke.key_char.as_deref().filter(|text| {
                    !modifiers.control
                        && !modifiers.platform
                        && !modifiers.alt
                        && text.chars().all(|ch| !ch.is_control())
                });
                if let Some(text) = typed {
                    self.filter.push_str(text);
                    self.refilter(cx);
                }
            }
        }
    }
}

impl Focusable for Gallery {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = tokens(cx);
        let main = self.main(&theme, window, cx);
        div()
            .id("gallery")
            .key_context("Gallery")
            .track_focus(&self.focus)
            .on_key_down(
                cx.listener(|gallery, event: &KeyDownEvent, _, cx| gallery.key_down(event, cx)),
            )
            .size_full()
            .flex()
            .flex_row()
            .bg(theme.bg_ground)
            .child(self.sidebar(&theme, cx))
            .child(main)
    }
}

/// A flat button of the gallery's own chrome.
fn segment(label: &'static str, active: bool, theme: &Theme) -> gpui::Div {
    let mut segment = typeset(div(), pb_theme::SMALL)
        .px(px(SPACE_2))
        .py(px(SPACE_1))
        .rounded(px(pb_theme::RADIUS_1))
        .cursor_pointer()
        .hover(|style| style.bg(theme.bg_raised))
        .text_color(if active { theme.text_1 } else { theme.text_2 })
        .child(label);
    if active {
        segment = segment.bg(theme.bg_raised);
    }
    segment
}

impl Gallery {
    fn sidebar(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let filter = if self.filter.is_empty() {
            typeset(div(), pb_theme::SMALL)
                .text_color(theme.text_3)
                .child("type to filter")
        } else {
            typeset(div(), pb_theme::SMALL)
                .text_color(theme.text_1)
                .child(self.filter.clone())
        };
        let mut sidebar = div()
            .id("gallery-sidebar")
            .w(px(pb_theme::SIZE_PATCH_LIST))
            .h_full()
            .flex_none()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .bg(theme.bg_panel)
            .border_r_1()
            .border_color(theme.line)
            .child(div().px(px(SPACE_4)).py(px(SPACE_2)).child(filter));
        let shown = self.shown();
        for group in Group::ALL {
            let members: Vec<usize> = shown
                .iter()
                .copied()
                .filter(|at| self.entries[*at].group == group)
                .collect();
            if members.is_empty() {
                continue;
            }
            let slug = group.slug();
            sidebar = sidebar.child(
                typeset(div(), pb_theme::EYEBROW)
                    .debug_selector(move || format!("gallery-group-{slug}"))
                    .px(px(SPACE_4))
                    .pt(px(SPACE_4))
                    .pb(px(SPACE_1))
                    .text_color(theme.text_3)
                    .child(group.title()),
            );
            for at in members {
                let entry = &self.entries[at];
                let slug = entry.slug;
                sidebar = sidebar.child(
                    segment(entry.name, at == self.at, theme)
                        .id(("gallery-entry", at))
                        .debug_selector(move || format!("gallery-entry-{slug}"))
                        .mx(px(SPACE_2))
                        .on_click(cx.listener(move |gallery, _: &ClickEvent, _, cx| {
                            gallery.select(slug, "", cx)
                        })),
                );
            }
        }
        sidebar
    }

    fn main(&self, theme: &Theme, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let column = div().flex_1().h_full().flex().flex_col().min_w(px(0.0));
        if !self.shown().contains(&self.at) {
            return column
                .p(px(SPACE_6))
                .text_color(theme.text_2)
                .child(format!("No entry matches `{}`.", self.filter))
                .into_any_element();
        }
        let entry = self.selected();
        let state = entry.states[self.state];

        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(SPACE_4))
            .px(px(SPACE_6))
            .h(px(pb_theme::SIZE_PANEL_HEAD))
            .flex_none()
            .border_b_1()
            .border_color(theme.line)
            .child(
                typeset(div(), pb_theme::HEADING)
                    .text_color(theme.text_1)
                    .child(entry.name),
            );
        if entry.states.len() > 1 {
            let mut tabs = div()
                .debug_selector(|| "gallery-tabs".to_string())
                .flex()
                .flex_row()
                .gap(px(SPACE_1));
            for (at, name) in entry.states.iter().enumerate() {
                tabs = tabs.child(
                    segment(name, at == self.state, theme)
                        .id(("gallery-tab", at))
                        .debug_selector(move || format!("gallery-tab-{name}"))
                        .on_click(cx.listener(move |gallery, _: &ClickEvent, _, cx| {
                            gallery.state = at;
                            gallery.remember();
                            cx.notify();
                        })),
                );
            }
            header = header.child(tabs);
        }
        let mut modes = div().ml_auto().flex().flex_row().gap(px(SPACE_1));
        for mode in ThemeMode::ALL {
            modes = modes.child(
                segment(mode.label(), mode == self.mode, theme)
                    .id(("gallery-mode", mode as usize))
                    .on_click(cx.listener(move |gallery, _: &ClickEvent, _, cx| {
                        gallery.set_mode(mode, cx)
                    })),
            );
        }
        header = header.child(modes);

        let mut panes = div()
            .id("gallery-panes")
            .flex_1()
            .flex()
            .flex_row()
            .overflow_y_scroll();
        for appearance in self.mode.appearances() {
            let appearance = *appearance;
            panes = panes.child(pane(entry.render, state, appearance, window, cx));
        }
        column.child(header).child(panes).into_any_element()
    }
}

/// One theme's pane of an entry's state: the ground, and the specimen on it.
/// The gallery window and `--shots` both draw this, so a shot is what the gallery shows.
pub(crate) fn pane(
    render: fn(&Specimen<'_>, &mut Window, &mut App) -> AnyElement,
    state: &'static str,
    appearance: Appearance,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Div {
    let pane_theme = Theme::for_appearance(appearance);
    let name = theme_name(appearance);
    let specimen = Specimen {
        state,
        theme: &pane_theme,
        appearance,
    };
    let painted = render(&specimen, window, cx);
    div()
        .debug_selector(move || format!("gallery-{name}"))
        .flex_1()
        // What is too long for the pane is cut as it would be in the window.
        .min_w_0()
        .min_h_full()
        .p(px(SPACE_6))
        .bg(pane_theme.bg_ground)
        .child(
            div()
                .debug_selector(move || format!("gallery-specimen-{name}-{state}"))
                .child(painted),
        )
}

/// The cards of the right rail by name; a state shows some of them.
fn rail_cards(state: &str) -> &'static [&'static str] {
    match state {
        "next" => &["next", "close", "lost"],
        "permission" => &["permission"],
        "question" => &["question"],
        "review" => &["review"],
        "home" => &["home"],
        "empty" => &["empty"],
        "patch" => &["patch"],
        _ => &["notice"],
    }
}

/// The ask queue layer over a window's worth of ground: asks of three
/// patches, one with the daemon's refusal, and the empty queue.
fn layer_specimen(specimen: &Specimen<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    let (theme, appearance) = (specimen.theme, specimen.appearance);
    let state = specimen.state;
    let key = format!("ask-layer-{}-{state}", theme_name(appearance));
    let layer = window.use_keyed_state(key, cx, |_, cx| {
        let store = cx.new(|_| Store::default());
        let answering = cx.new(|_| Answering::default());
        let patches = (1..=3)
            .map(|n| sample(n, &format!("patch-{n}"), PatchStatus::NeedsYou))
            .collect();
        let ask = |n: u8, kind: &str, text: &str| {
            serde_json::from_value::<pb_proto::AskView>(serde_json::json!({
                "id": format!("00000000-0000-0000-0000-0000000001{n:02x}"),
                "patch": format!("00000000-0000-0000-0000-0000000000{:02x}", n % 3 + 1),
                "kind": kind, "why": null, "run": null, "text": text, "steps": [],
                "opened": "2026-11-18T10:00:00Z",
            }))
            .ok()
        };
        let asks: Vec<pb_proto::AskView> = if state == "empty" {
            Vec::new()
        } else {
            [
                (
                    1,
                    "permission",
                    "Bash: cargo test -p pb-core --no-fail-fast",
                ),
                (2, "review", "The inspect step is done; review its diff."),
                (3, "permission", "Write: src/lib.rs"),
                (4, "permission", "Bash: git push origin main"),
            ]
            .into_iter()
            .filter_map(|(n, kind, text)| ask(n, kind, text))
            .collect()
        };
        store.update(cx, |store, _| {
            store.hear(Heard::Patches(patches));
            store.hear(Heard::Asks(asks.clone()));
        });
        let mut layer = AskLayer::new(store.clone(), answering.clone(), None, cx);
        layer.theme = Some(theme.clone());
        layer.set_clock(std::rc::Rc::new(|| LAYER_NOW), cx);
        if state == "refused"
            && let Some(last) = asks.last()
        {
            let refused = Heard::Answered {
                ask: last.id,
                result: Err(Refusal {
                    why: "the run has ended".into(),
                    unfinished: false,
                }),
            };
            // The answer went out, then came back refused.
            answering.update(cx, |answering, _| {
                answering.send(
                    "layer",
                    last,
                    &pb_proto::AskAnswer {
                        ask: last.id,
                        choice: Some("allow".into()),
                        text: None,
                        action: None,
                        review: None,
                        confirm: false,
                    },
                )
            });
            store.update(cx, |store, _| store.hear(refused));
            layer.sync_now(cx);
        }
        layer
    });
    let selector = format!("gallery-{}-AskLayer-{state}", theme_name(appearance));
    div()
        .debug_selector(move || selector)
        .relative()
        .w(px(pb_theme::SIZE_PATCH_LIST
            + pb_theme::SIZE_ASK_RAIL
            + 2.0 * SPACE_4))
        .h(px(pb_theme::SIZE_GRAPH * 1.5))
        .bg(theme.bg_ground)
        .child(layer)
        .into_any_element()
}

/// The new-patch composer: a draft in each of the states it can be seen in.
fn composer_specimen(specimen: &Specimen<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    let (theme, state) = (specimen.theme, specimen.state);
    let key = format!("composer-{}-{state}", theme_name(specimen.appearance));
    let composer = window.use_keyed_state(key, cx, |window, cx| {
        let repo = "/work/patchbay";
        let store = cx.new(|_| Store::default());
        let mut patch = sample(1, "new-patch-composer", PatchStatus::Running);
        patch.repo = repo.to_string();
        store.update(cx, |store, _| {
            if state != "daemon-away" {
                store.hear(Heard::Back);
            }
            store.hear(Heard::Patches(vec![patch]));
        });
        let mut composer = Composer::new(store, None, window, cx);
        composer.theme = Some(theme.clone());
        let entry = |id: &str| {
            let source = pb_proto::WorkflowSource {
                text: String::new(),
                path: format!("{repo}/.patchbay/workflows/{id}.toml"),
            };
            pb_proto::WorkflowEntry::new(id, source)
        };
        let mut ship = entry("ship");
        ship.warnings = vec!["step \"qa\" has no handoff".to_string()];
        let mut full = entry("ship-full");
        if state == "broken-workflow" || state == "driver-open" {
            full.error = Some("step \"qa\" names no harness".to_string());
        }
        composer.listed(repo, Ok(vec![entry("ship-light"), ship, full]), cx);
        if state != "empty" {
            composer.set_brief(
                "Build the new-patch composer in the middle pane of the window.\n\
                 Keep the draft when the daemon refuses the start.",
                window,
                cx,
            );
        }
        match state {
            "starting" => composer.start(cx),
            "refused" => composer.refused(
                "the branch pb/new-patch-composer already exists".to_string(),
                cx,
            ),
            "broken-workflow" => composer.pick_driver(Some("ship".to_string()), cx),
            "lost-workflow" => {
                composer.pick_driver(Some("ship".to_string()), cx);
                composer.listed(repo, Ok(vec![entry("ship-light")]), cx);
            }
            "repo-open" => composer.toggle_menu(Menu::Repo, cx),
            "driver-open" => composer.toggle_menu(Menu::Driver, cx),
            "autonomy-open" => composer.toggle_menu(Menu::Autonomy, cx),
            "more" => composer.toggle_more(cx),
            _ => {}
        }
        composer
    });
    div()
        .h(px(pb_theme::SIZE_GRAPH * 2.0))
        .child(composer)
        .into_any_element()
}

/// The Follow up dialog: before the repo's workflows are heard, with them,
/// and when they can't be listed.
fn follow_up_specimen(specimen: &Specimen<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    let (theme, state) = (specimen.theme, specimen.state);
    let key = format!("follow-up-{}-{state}", theme_name(specimen.appearance));
    let sheet = window.use_keyed_state(key, cx, |window, cx| {
        let repo = "/work/patchbay";
        let choices = vec![("Follow up".to_string(), Choice::FollowUp)];
        let mut sheet = Sheet::new("Follow up new-patch-composer", None, choices, cx)
            .input("What next?", window, cx)
            .drivers(repo);
        sheet.theme = Some(theme.clone());
        let entry = |id: &str| {
            let source = pb_proto::WorkflowSource {
                text: String::new(),
                path: format!("{repo}/.patchbay/workflows/{id}.toml"),
            };
            pb_proto::WorkflowEntry::new(id, source)
        };
        match state {
            "workflows" => {
                let mut full = entry("ship-full");
                full.error = Some("step \"qa\" names no harness".to_string());
                sheet.listed(repo, Ok(vec![entry("ship-light"), entry("ship"), full]), cx);
            }
            "unlisted" => sheet.listed(repo, Err("the daemon hung up".to_string()), cx),
            _ => {}
        }
        sheet
    });
    div()
        .relative()
        .h(px(pb_theme::SIZE_GRAPH * 2.0))
        .child(sheet)
        .into_any_element()
}

/// The right rail's states: each ask kind, a `next` ask with its close confirm and
/// lost-work refusal, Home over a queue, an empty patch, and the answered-elsewhere notice.
fn rail_specimen(specimen: &Specimen<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    let (theme, appearance) = (specimen.theme, specimen.appearance);
    let ask = |n: u8, kind: &str, extra: serde_json::Value| {
        let mut ask = serde_json::json!({
            "id": format!("00000000-0000-0000-0000-0000000001{n:02x}"),
            "patch": format!("00000000-0000-0000-0000-0000000000{:02x}", n % 3 + 1),
            "kind": kind, "why": null, "run": null, "text": null, "steps": [],
            "opened": "2026-11-18T10:00:00Z",
        });
        if let (Some(base), Some(extra)) = (ask.as_object_mut(), extra.as_object()) {
            base.extend(extra.clone());
        }
        serde_json::from_value::<pb_proto::AskView>(ask)
    };
    let cards: Vec<(&str, Vec<serde_json::Value>, Option<u128>, &str)> = vec![
        (
            "permission",
            vec![
                serde_json::json!({"kind": "permission", "text": "Bash: cargo test -p pb-core --no-fail-fast"}),
            ],
            None,
            "",
        ),
        (
            "question",
            vec![
                serde_json::json!({"kind": "question", "text": "Which database should the store use?", "choices": ["SQLite", "Postgres"]}),
            ],
            None,
            "",
        ),
        (
            "review",
            vec![
                serde_json::json!({"kind": "review", "text": "The inspect step is done; review its diff."}),
            ],
            None,
            "",
        ),
        (
            "next",
            vec![
                serde_json::json!({"kind": "next", "why": "failed(workdir)", "text": "The workdir is gone.", "steps": ["build", "qa"]}),
            ],
            None,
            "",
        ),
        (
            "close",
            vec![
                serde_json::json!({"kind": "next", "why": "reopened", "text": "Close this patch?"}),
            ],
            None,
            "close",
        ),
        (
            "home",
            vec![
                serde_json::json!({"kind": "permission", "text": "Write: src/lib.rs"}),
                serde_json::json!({"kind": "question", "text": "Rename the crate?", "choices": ["yes", "no"]}),
                serde_json::json!({"kind": "review", "text": "Review the diff."}),
            ],
            None,
            "",
        ),
        (
            "empty",
            vec![
                serde_json::json!({"kind": "permission", "text": "Bash: cargo build"}),
                serde_json::json!({"kind": "review", "text": "Review the diff."}),
            ],
            Some(1),
            "",
        ),
        (
            "notice",
            vec![serde_json::json!({"kind": "permission", "text": "Bash: rm -rf target"})],
            None,
            "gone",
        ),
        (
            "lost",
            vec![
                serde_json::json!({"kind": "next", "why": "reopened", "text": "Close this patch?"}),
            ],
            None,
            "lost",
        ),
        (
            "patch",
            vec![
                serde_json::json!({"kind": "permission", "text": "Bash: cargo test -p pb-ui", "patch": sample(1, "", PatchStatus::Running).id}),
            ],
            Some(1),
            "patch",
        ),
    ];
    let shown = rail_cards(specimen.state);
    let mut stack = div().flex().flex_col().gap(px(SPACE_4));
    for (at, (name, extras, filter, state)) in cards.into_iter().enumerate() {
        if !shown.contains(&name) {
            continue;
        }
        let asks: Vec<pb_proto::AskView> = extras
            .into_iter()
            .enumerate()
            .filter_map(|(n, extra)| {
                let kind = extra["kind"].as_str().unwrap_or("next").to_string();
                ask(u8::try_from(at * 4 + n + 1).unwrap_or(1), &kind, extra).ok()
            })
            .collect();
        let key = format!("ask-rail-{}-{name}", theme_name(appearance));
        let rail = window.use_keyed_state(key, cx, |_, cx| {
            let patches = (1..=3)
                .map(|n| sample(n, &format!("patch-{n}"), PatchStatus::NeedsYou))
                .collect();
            let store = cx.new(|_| Store::default());
            store.update(cx, |store, _| {
                store.hear(Heard::Patches(patches));
                store.hear(Heard::Asks(asks.clone()));
                store.pick = filter.map(|n| sample(n, "", PatchStatus::NeedsYou).id);
            });
            let mut rail = AskRail::new(store.clone(), cx);
            rail.theme = Some(theme.clone());
            match state {
                "close" => {
                    rail.form =
                        Form::ConfirmClose(pb_proto::Resolution::Dropped, pb_proto::Cleanup::Delete)
                }
                "gone" => {
                    store.update(cx, |store, _| store.hear(Heard::Asks(Vec::new())));
                    rail.sync_now(cx);
                }
                "patch" => {
                    if let Ok(view) = rail_patch_view() {
                        store.update(cx, |store, _| store.hear(Heard::Patch(Box::new(view))));
                    }
                    rail.set_clock(std::rc::Rc::new(|| RAIL_NOW), cx);
                    rail.sync_now(cx);
                }
                "lost" => {
                    if let Some(first) = asks.first() {
                        let refused = Heard::Answered {
                            ask: first.id,
                            result: Err(Refusal {
                                why: "Deleting the workdir would lose:\nuncommitted changes: \
                                      src/lib.rs\n2 commits no other branch has (tip 4f2c9e1)"
                                    .into(),
                                unfinished: true,
                            }),
                        };
                        store.update(cx, |store, _| store.hear(refused));
                    }
                    rail.sync_now(cx);
                    rail.form =
                        Form::DeleteAnyway(pb_proto::Resolution::Dropped, pb_proto::Cleanup::Delete)
                }
                _ => {}
            }
            rail
        });
        let selector = format!("gallery-{}-AskRail-{name}", theme_name(appearance));
        stack = stack.child(
            div()
                .debug_selector(move || selector)
                .w(px(pb_theme::SIZE_ASK_RAIL))
                .h(px(
                    pb_theme::SIZE_ASK_CARD * if name == "patch" { 2.0 } else { 1.0 }
                ))
                .bg(theme.bg_panel)
                .child(rail),
        );
    }
    stack.into_any_element()
}

fn review_specimen(s: &Specimen<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    let key = format!("review-page-{}-{}", theme_name(s.appearance), s.state);
    let patch = sample(1, "fix-login", PatchStatus::NeedsYou);
    crate::review::specimen::page(key, s.state, patch, s.theme, window, cx)
}

/// The second the layer's clock stands at: 2026-11-18T10:01:30Z.
/// Ninety seconds after the gallery's asks opened, so the layer's rows read `1m`.
const LAYER_NOW: i64 = 1_794_996_000 + 90;

/// The second the `patch` state's clock stands at: 2026-11-10T10:02:05Z.
const RAIL_NOW: i64 = 1_794_304_800 + 125;

/// Patch 1 with a live run, an ended one, a pending one and one closed before it started.
fn rail_patch_view() -> Result<PatchView, serde_json::Error> {
    let run = |key: &str, state: &str, started: Option<&str>, ended: Option<&str>| {
        let outcome = (state == "done").then_some("success");
        serde_json::json!({
            "key": key, "state": state, "outcome": outcome, "runs_used": 1,
            "terminal": null, "handoff": false, "started": started, "ended": ended,
        })
    };
    let step = |id: &str, runs: Vec<serde_json::Value>| serde_json::json!({"id": id, "kind": "agent", "max_runs": 3, "runs": runs});
    let mut summary = sample(1, "fix-login", PatchStatus::Running);
    summary.brief = "Fix the login redirect\nand keep the query string".into();
    serde_json::from_value(serde_json::json!({
        "summary": summary,
        "steps": [
            step("impl", vec![
                run("p1/impl#1", "done", Some("2026-11-10T10:00:00Z"), Some("2026-11-10T10:01:00Z")),
                run("p1/impl#2", "live", Some("2026-11-10T10:01:05Z"), None),
            ]),
            step("qa", vec![run("p1/qa#1", "pending", None, None)]),
            step("pr", vec![run("p1/pr#1", "done", None, Some("2026-11-10T10:01:30Z"))]),
        ],
        "edges_taken": [],
        "graph": {"edges": [
            {"id": 0, "from": "impl", "to": "qa", "on": null},
            {"id": 1, "from": "qa", "to": "pr", "on": null},
        ]},
        "asks": [],
    }))
}

fn theme_name(appearance: Appearance) -> &'static str {
    match appearance {
        Appearance::Light => "Light",
        _ => "Dark",
    }
}

fn row() -> gpui::Div {
    div().flex().flex_row().items_center().gap(px(SPACE_4))
}

fn led_specimen(s: &Specimen<'_>, _: &mut Window, _: &mut App) -> AnyElement {
    row()
        .children(
            [Tone::NeedsYou, Tone::Running, Tone::Quiet, Tone::Failed]
                .map(|tone| Led::new(tone).theme(s.theme.clone())),
        )
        .into_any_element()
}

fn key_specimen(s: &Specimen<'_>, _: &mut Window, _: &mut App) -> AnyElement {
    let theme = s.theme;
    row()
        .child(
            Key::new("↵")
                .hint("answer")
                .filled(true)
                .theme(theme.clone()),
        )
        .child(Key::new("↑↓").hint("pick").theme(theme.clone()))
        .child(Key::new("esc").theme(theme.clone()))
        .into_any_element()
}

/// The made-up rows: one per state a row can be in.
fn sample_rows() -> Vec<(PatchSummary, RowState, Now)> {
    let ask = |run: &str, text: &str| Now::Ask {
        run: Some(run.to_string()),
        text: text.to_string(),
    };
    let run = |label: &str, session| Now::Run {
        label: label.to_string(),
        session,
    };
    let mut stuck = sample(2, "restore-point", PatchStatus::Running);
    stuck.stuck = Some(Stuck {
        error: "carry loop ended".into(),
    });
    let mut dir = sample(5, "zsh-prompt", PatchStatus::Running);
    dir.branch = String::new();
    vec![
        (
            sample(1, "ask-queue", PatchStatus::NeedsYou),
            RowState::NeedsYou,
            ask("qa#1", "allow Bash?"),
        ),
        (stuck, RowState::Failed, Now::Nothing),
        (
            sample(3, "title-bar", PatchStatus::Running),
            RowState::Running,
            run("build#2", false),
        ),
        (dir, RowState::Running, run("session#3", true)),
        (
            sample(4, "reconnect", PatchStatus::Finished),
            RowState::Finished,
            Now::Nothing,
        ),
    ]
}

/// The gallery's clock: an hour after the samples' status time.
const SAMPLE_NOW: i64 = 1_793_617_200;

fn sample_row(theme: &Theme, (patch, state, now): (PatchSummary, RowState, Now)) -> PatchRow {
    PatchRow::new(&patch, state, now, SAMPLE_NOW).theme(theme.clone())
}

fn patch_row_specimen(s: &Specimen<'_>, _: &mut Window, _: &mut App) -> AnyElement {
    let theme = s.theme;
    div()
        .flex()
        .flex_col()
        .w(px(pb_theme::SIZE_PATCH_LIST))
        .bg(theme.bg_panel)
        .children(
            sample_rows()
                .into_iter()
                .enumerate()
                .map(|(at, row)| sample_row(theme, row).picked(at == 2).pinned(at == 3)),
        )
        .into_any_element()
}

fn patch_tree_specimen(s: &Specimen<'_>, _: &mut Window, _: &mut App) -> AnyElement {
    let theme = s.theme;
    let rows = sample_rows();
    let patches: Vec<PatchSummary> = rows.iter().map(|(patch, ..)| patch.clone()).collect();
    let mut other = sample(6, "carpet-seed", PatchStatus::Running);
    other.repo = "/work/bai-pilot".to_string();
    let all: Vec<PatchSummary> = patches.iter().cloned().chain([other]).collect();
    let mut state = TreeState::default();
    state.collapse("/work/bai-pilot");
    let mut list = div()
        .flex()
        .flex_col()
        .w(px(pb_theme::SIZE_PATCH_LIST))
        .bg(theme.bg_panel)
        .child(ConductorRow::new().theme(theme.clone()))
        .child(ConductorRow::new().picked(true).theme(theme.clone()));
    for repo in tree(&all, &[], &state, Filter::All) {
        list = list.child(repo_row(theme, &RepoHead::from(&repo)));
        if !repo.collapsed {
            let shown = rows.iter().cloned().map(|row| sample_row(theme, row));
            list = list.child(indented(theme).children(shown));
        }
    }
    list.into_any_element()
}

fn tab_bar_specimen(s: &Specimen<'_>, _: &mut Window, _: &mut App) -> AnyElement {
    let Ok(terminal) =
        serde_json::from_value(serde_json::json!("00000000-0000-0000-0001-000000000001"))
    else {
        return div().into_any_element();
    };
    let tab = |kind: TabKind, label: &str| Tab {
        kind,
        terminal: Some(terminal),
        run: label
            .contains('#')
            .then(|| "p1/build#1".parse().ok())
            .flatten(),
        label: label.to_string(),
    };
    let conductor = tab(TabKind::Conductor, "Conductor");
    let live = |asking| TabKind::Run {
        ended: false,
        asking,
    };
    let (tabs, selected) = match s.state {
        "ended" => (
            vec![
                conductor,
                tab(
                    TabKind::Run {
                        ended: true,
                        asking: false,
                    },
                    "build#2",
                ),
                tab(live(false), "qa#1"),
            ],
            1,
        ),
        "preview" => (
            vec![
                conductor,
                tab(TabKind::Shell, "shell"),
                tab(TabKind::Preview, "build#1"),
            ],
            2,
        ),
        "overflow" => (
            std::iter::once(conductor)
                .chain((1..=12).map(|n| tab(TabKind::Shell, &format!("cargo watch {n}"))))
                .collect(),
            0,
        ),
        "closed" => (vec![conductor], 0),
        _ => (
            vec![
                conductor,
                tab(live(false), "build#2"),
                tab(live(true), "qa#1"),
                tab(TabKind::Shell, "shell"),
                tab(TabKind::Shell, "vim notes"),
            ],
            1,
        ),
    };
    let mut bar = TabBar::new("specimen-tabs", tabs)
        .selected(Some(selected))
        .on_close(|_, _, _| {})
        .theme(s.theme.clone());
    if s.state != "closed" {
        bar = bar.plus(true, |menu, _, _| menu);
    }
    div().w_full().child(bar).into_any_element()
}

fn graph_specimen(s: &Specimen<'_>, _: &mut Window, _: &mut App) -> AnyElement {
    let theme = s.theme;
    div()
        .flex()
        .flex_col()
        .gap(px(SPACE_2))
        .child(match sample_view() {
            Ok(view) => WorkflowGraph::new(page_graph(&view))
                .theme(theme.clone())
                .into_any_element(),
            // A broken sample shows plainly, never as another graph.
            Err(error) => div()
                .text_color(theme.failed)
                .child(format!("the sample workflow does not parse: {error}"))
                .into_any_element(),
        })
        .into_any_element()
}

fn toolbar_specimen(s: &Specimen<'_>, _: &mut Window, _: &mut App) -> AnyElement {
    let theme = s.theme;
    let repo = "/work/patchbay";
    let open = |title: &str, branch: &str| {
        Toolbar::new(Link::Connected)
            .patch(repo, title, branch)
            .theme(theme.clone())
    };
    let bars = [
        Toolbar::new(Link::default()).theme(theme.clone()),
        Toolbar::new(Link::Connected).asks(0).theme(theme.clone()),
        open(
            "Open and keep every Conductor",
            "pb/450-open-and-keep-every",
        ),
        open("The window toolbar", "pb/458-window-toolbar").asks(2),
        open("A scratch folder", "").asks(0),
        open("The window toolbar", "pb/458-window-toolbar").copied(true),
        open(
            "A title so long that it can't fit beside its branch and the Asks button, \
             so it is cut with an ellipsis while they stay whole",
            "pb/458-window-toolbar",
        )
        .asks(12),
        Toolbar::new(Link::Reconnecting {
            why: "the daemon closed the connection".into(),
        })
        .patch(repo, "The window toolbar", "pb/458-window-toolbar")
        .asks(1)
        .theme(theme.clone()),
        Toolbar::new(Link::Reconnecting {
            why: "the daemon speaks protocol 0.13.0, this client 0.14.0; \
                  restart it with `patchbay daemon restart`"
                .into(),
        })
        .patch(
            repo,
            "Refuse a daemon older than the client's protocol",
            "pb/359-refuse-old-daemon",
        )
        .asks(1)
        .theme(theme.clone()),
    ];
    div()
        .flex()
        .flex_col()
        .gap(px(SPACE_2))
        .children(bars.map(|bar| div().h(px(pb_theme::SIZE_TITLE_BAR)).child(bar)))
        .into_any_element()
}

/// A hard-case program output (colours, wide glyphs, blocks, underlines)
/// replayed through the terminal, in the theme's palette, with a selection and a
/// hovered link.
fn terminal_specimen(s: &Specimen<'_>, window: &mut Window, _: &mut App) -> AnyElement {
    let appearance = s.appearance;
    let (cell_width, cell_height) = pb_term::cell_size(window);
    let frame = terminal_specimen_frame(appearance, cell_width, cell_height);
    div()
        .w_full()
        .h(px(f32::from(TERMINAL_ROWS) * pb_theme::TERMINAL.line_height))
        .bg(frame.background.to_hsla())
        .child(pb_term::TerminalView::new(&frame))
        .into_any_element()
}

/// A live terminal pane over a long history, to try scrolling on.
fn scrollback_specimen(s: &Specimen<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    let appearance = s.appearance;
    let (cell_width, cell_height) = pb_term::cell_size(window);
    let key = format!("scrollback-{}", theme_name(appearance));
    let pane = window.use_keyed_state(key, cx, |_, cx| {
        let terminal = scrollback_terminal(appearance, cell_width, cell_height);
        pb_term::TerminalPane::new(terminal, cx)
    });
    div()
        .w_full()
        .h(px(f32::from(TERMINAL_ROWS) * pb_theme::TERMINAL.line_height))
        .child(pane)
        .into_any_element()
}

/// The history of the scrollback specimen: as many lines as a terminal keeps.
const SCROLLBACK_LINES: u16 = 10_000;

/// A terminal filled with numbered lines, every tenth one coloured so a scroll shows.
fn scrollback_terminal(
    appearance: Appearance,
    cell_width: u16,
    cell_height: u16,
) -> pb_term::Terminal {
    let palette = match appearance {
        Appearance::Dark => pb_theme::Terminal::dark(),
        _ => pb_theme::Terminal::light(),
    };
    let (output, _replies) = pb_term::output();
    let size = pb_term::GridSize {
        columns: 72,
        rows: TERMINAL_ROWS,
        cell_width,
        cell_height,
    };
    let mut terminal = pb_term::Terminal::new(size, &palette, output);
    let lines: String = (1..=SCROLLBACK_LINES + TERMINAL_ROWS)
        .map(|n| {
            let color = if n % 10 == 0 { "\x1b[32m" } else { "" };
            format!("\r\n{color}line {n}: the quick brown fox jumps over the lazy dog\x1b[0m")
        })
        .collect();
    terminal.feed(lines.as_bytes());
    // Well under what one tick parses.
    terminal.tick(std::time::Instant::now());
    terminal
}

/// The session pane as the patch page shows it: a live run has no line under
/// it; an ended or headless run says why it takes no typing.
fn session_specimen(s: &Specimen<'_>, window: &mut Window, _: &mut App) -> AnyElement {
    let (cell_width, cell_height) = pb_term::cell_size(window);
    let frame = terminal_specimen_frame(s.appearance, cell_width, cell_height);
    let note = match s.state {
        "ended" => Some("ended 3m ago"),
        "headless" => Some("headless run: output only"),
        _ => None,
    };
    div()
        .w_full()
        .child(
            div()
                .w_full()
                .h(px(f32::from(TERMINAL_ROWS) * pb_theme::TERMINAL.line_height))
                .bg(frame.background.to_hsla())
                .child(pb_term::TerminalView::new(&frame)),
        )
        .when_some(note, |pane, note| {
            pane.child(crate::session::note_line(s.theme, note.to_string()))
        })
        .into_any_element()
}

/// The rows of the terminal specimen.
const TERMINAL_ROWS: u16 = 18;

/// What the terminal specimen paints, with cells of `cell_width` × `cell_height`.
fn terminal_specimen_frame(
    appearance: Appearance,
    cell_width: u16,
    cell_height: u16,
) -> pb_term::Frame {
    let palette = match appearance {
        Appearance::Dark => pb_theme::Terminal::dark(),
        _ => pb_theme::Terminal::light(),
    };
    let (output, _replies) = pb_term::output();
    let size = pb_term::GridSize {
        columns: 72,
        rows: TERMINAL_ROWS,
        cell_width,
        cell_height,
    };
    let mut terminal = pb_term::Terminal::new(size, &palette, output);
    terminal.feed(include_bytes!("../../pb-term/tests/fixtures/fidelity.vt"));
    // The last row holds a link; the person has selected part of the second row and is
    // holding ⌘ over the link.
    terminal.feed(b"\x1b[18;1H\x1b[2Kpull request https://github.com/kcne/patchbay/pull/356");
    terminal.tick(std::time::Instant::now());
    let point = |row, column| pb_term::Point { row, column };
    terminal.select_start(point(1, 2), pb_term::SelectionKind::Simple);
    terminal.select_to(point(1, 20));
    terminal.set_link_hover(Some(point(17, 25)));
    terminal.frame().clone()
}

/// `ship.toml` held at a cap: the loop through inspect taken three times,
/// so inspect's cap ask is open (needs you) and resolve, at its cap too,
/// waits on nothing (plain).
fn sample_view() -> Result<PatchView, serde_json::Error> {
    let run = |key: &str, state: &str, outcome: Option<&str>, used: u32| {
        serde_json::json!({
            "key": key, "state": state, "outcome": outcome, "runs_used": used,
            "terminal": null, "handoff": true
        })
    };
    let step = |id: &str, runs: Vec<serde_json::Value>| serde_json::json!({"id": id, "kind": "agent", "max_runs": 3, "runs": runs});
    let edge = |id: u32, from: &str, to: &str, on: Option<&str>| serde_json::json!({"id": id, "from": from, "to": to, "on": on});
    let taken =
        |id: u32, from: &str, to: &str| serde_json::json!({"id": id, "from": from, "to": to});
    let view = serde_json::json!({
        "summary": sample(3, "the-patch-page", PatchStatus::Running),
        "steps": [
            step("prep", vec![run("p1/prep#1", "done", Some("success"), 1)]),
            step("build", vec![run("p1/build#1", "done", Some("success"), 1)]),
            step("inspect", vec![
                run("p1/inspect#1", "done", Some("success"), 1),
                run("p1/inspect#2", "done", Some("success"), 2),
                run("p1/inspect#3", "done", Some("success"), 3),
            ]),
            step("resolve", vec![
                run("p1/resolve#1", "done", Some("inspect"), 1),
                run("p1/resolve#2", "done", Some("inspect"), 2),
                run("p1/resolve#3", "done", Some("inspect"), 3),
            ]),
            step("pr", vec![]),
            step("blocked", vec![]),
        ],
        "edges_taken": [
            taken(0, "prep", "build"), taken(1, "build", "inspect"),
            taken(2, "inspect", "resolve"), taken(4, "resolve", "inspect"),
            taken(2, "inspect", "resolve"), taken(4, "resolve", "inspect"),
            taken(2, "inspect", "resolve"), taken(4, "resolve", "inspect"),
        ],
        "graph": {"edges": [
            edge(0, "prep", "build", None), edge(1, "build", "inspect", None),
            edge(2, "inspect", "resolve", None), edge(3, "resolve", "pr", Some("done")),
            edge(4, "resolve", "inspect", Some("inspect")),
            edge(5, "resolve", "blocked", Some("blocked")),
        ]},
        "asks": [{
            "id": "00000000-0000-0000-0000-0000000000a1",
            "patch": "00000000-0000-0000-0000-000000000003",
            "kind": "next", "why": "cap", "run": "p1/inspect#3",
            "text": "`inspect` has had all 3 of its runs", "steps": [],
            "opened": "2026-11-18T10:00:00Z"
        }]
    });
    serde_json::from_value(view)
}

/// The asks the dock's Asks widget lists, one of each kind of row.
fn dock_asks() -> Vec<pb_proto::AskView> {
    let ask = |id: u8, patch: u8, kind: &str, run: &str, text: &str| {
        serde_json::from_value::<pb_proto::AskView>(serde_json::json!({
            "id": format!("00000000-0000-0000-0000-0000000001{id:02}"),
            "patch": format!("00000000-0000-0000-0000-0000000000{patch:02}"),
            "kind": kind, "why": null, "run": run, "text": text, "steps": [],
            "opened": "2026-11-02T10:00:00Z"
        }))
    };
    [
        ask(
            1,
            1,
            "question",
            "p1/plan#1",
            "Which database should the history use?",
        ),
        ask(
            2,
            1,
            "permission",
            "p1/build#1",
            "Bash(cargo nextest run -p pb-tui)",
        ),
        ask(3, 4, "next", "p1/check#1", "check#1 failed: 2 tests red"),
        ask(
            4,
            3,
            "review",
            "p1/build#1",
            "3 files changed, checks green",
        ),
    ]
    .into_iter()
    .filter_map(Result::ok)
    .collect()
}

/// The window's shell over made-up patches: the widgets as they open, with the
/// notice of a layout that couldn't be read, with one-line ask rows, and with
/// a handoff open.
fn dock_specimen(s: &Specimen<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    let state = s.state;
    let key = gpui::SharedString::from(format!("dock-{state}-{:?}", s.appearance));
    let shell = window.use_keyed_state(key, cx, |window, cx| {
        let (_, heard) = std::sync::mpsc::channel();
        let mut shell = Shell::build(window, cx, heard, None, None);
        let patches = vec![
            sample(1, "asks-from-hooks", PatchStatus::NeedsYou),
            sample(3, "the-patch-page", PatchStatus::Running),
            sample(4, "fix-the-gate", PatchStatus::Finished),
        ];
        shell.rail.update(cx, |rail, cx| {
            rail.set_clock(std::rc::Rc::new(|| RAIL_NOW), cx);
        });
        shell.store.update(cx, |store, cx| {
            store.hear(Heard::Patches(patches));
            if let Ok(view) = sample_view() {
                store.hear(Heard::Patch(Box::new(view)));
            }
            store.hear(Heard::Asks(dock_asks()));
            store.hear(Heard::Back);
            store.pick = Some(sample(3, "", PatchStatus::Running).id);
            cx.notify();
        });
        if state == "one-line" {
            shell.set_settings("rail", serde_json::json!({ "one_line": true }), cx);
        }
        if state == "handoff" {
            shell.show_handoff(
                sample(3, "", PatchStatus::Running).id,
                "## What I did\n\n- built the **ask list**\n- added `handoffs.rs`\n\n\
                 ## For the next step\n\nLook at the settings menu.",
            );
        }
        if state == "bad-layout" {
            shell.dock.notice = Some(crate::layout::UNREADABLE.to_string());
        }
        shell
    });
    div()
        .w_full()
        .h(px(pb_theme::SIZE_PATCH_LIST * 3.0))
        .child(shell.clone())
        .into_any_element()
}

/// A made-up patch for the gallery, never one from the daemon.
fn sample(n: u128, name: &str, status: PatchStatus) -> PatchSummary {
    PatchSummary {
        id: PatchId::from_uuid(uuid::Uuid::from_u128(n)),
        name: name.into(),
        brief: String::new(),
        repo: "/work/patchbay".into(),
        workdir: format!("/work/patchbay/.worktrees/{name}"),
        branch: format!("pb/{name}"),
        title: None,
        step: None,
        run_state: Some(RunState::Live),
        open_asks: u32::from(status == PatchStatus::NeedsYou),
        status,
        status_since: "2026-11-02T10:00:00Z".parse().unwrap_or_default(),
        stuck: None,
        remote_url: None,
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};

    use super::*;

    /// gpui looks debug selectors up by `&'static str`.
    fn selector(name: String) -> &'static str {
        Box::leak(name.into_boxed_str())
    }

    /// A gallery on a temp "last entry" file, focused like the bin does.
    fn open_on<'a>(
        cx: &'a mut TestAppContext,
        named: Option<&str>,
        file: &std::path::Path,
    ) -> (Entity<Gallery>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
        });
        let named = named.map(|name| name.parse::<EntryName>().expect("a known name"));
        let file = file.to_path_buf();
        let (gallery, cx) = cx.add_window_view(|_, cx| Gallery::new(named, file, cx));
        cx.update(|window, cx| gallery.focus_handle(cx).focus(window, cx));
        cx.run_until_parked();
        (gallery, cx)
    }

    fn open(
        cx: &mut TestAppContext,
    ) -> (Entity<Gallery>, &mut VisualTestContext, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let file = dir.path().join("last-entry");
        let (gallery, cx) = open_on(cx, None, &file);
        (gallery, cx, dir)
    }

    fn name_of(gallery: &Entity<Gallery>, cx: &VisualTestContext) -> String {
        gallery.read_with(cx, |gallery, _| gallery.selected_name())
    }

    fn shown(gallery: &Entity<Gallery>, cx: &VisualTestContext) -> Vec<&'static str> {
        gallery.read_with(cx, |gallery, _| gallery.shown_slugs())
    }

    #[test]
    fn the_sample_workflow_parses() {
        let view = sample_view().expect("the sample is a patch view");

        assert!(view.graph.is_some());
    }

    #[gpui::test]
    fn every_entry_is_listed_in_its_group(cx: &mut TestAppContext) {
        let (_gallery, cx, _dir) = open(cx);

        for (at, group) in Group::ALL.iter().copied().enumerate() {
            let Some(heading) =
                cx.debug_bounds(selector(format!("gallery-group-{}", group.slug())))
            else {
                panic!("no heading for {}", group.slug());
            };
            let next_heading = Group::ALL[at + 1..].iter().find_map(|later| {
                cx.debug_bounds(selector(format!("gallery-group-{}", later.slug())))
            });
            for entry in entries().iter().filter(|entry| entry.group == group) {
                let Some(row) = cx.debug_bounds(selector(format!("gallery-entry-{}", entry.slug)))
                else {
                    panic!("no sidebar row for {}", entry.slug);
                };
                assert!(
                    heading.top() < row.top(),
                    "{} sits above its heading",
                    entry.slug
                );
                if let Some(next) = next_heading {
                    assert!(
                        row.top() < next.top(),
                        "{} sits under a later group's heading",
                        entry.slug
                    );
                }
            }
        }
    }

    #[gpui::test]
    fn arrow_keys_step_through_entries_and_typing_filters(cx: &mut TestAppContext) {
        let (gallery, cx, _dir) = open(cx);
        let all = shown(&gallery, cx);
        assert_eq!(
            name_of(&gallery, cx).split('/').next(),
            all.first().copied()
        );

        cx.simulate_keystrokes("down");
        assert_eq!(name_of(&gallery, cx).split('/').next(), all.get(1).copied());
        cx.simulate_keystrokes("up up");
        assert_eq!(
            name_of(&gallery, cx).split('/').next(),
            all.first().copied()
        );
        for _ in 0..all.len() + 2 {
            cx.simulate_keystrokes("down");
        }
        assert_eq!(name_of(&gallery, cx).split('/').next(), all.last().copied());

        cx.simulate_input("gra");
        assert_eq!(shown(&gallery, cx), vec!["graph"]);
        assert_eq!(name_of(&gallery, cx), "graph/default");
        cx.simulate_keystrokes("escape");
        assert_eq!(shown(&gallery, cx), all);
        assert_eq!(name_of(&gallery, cx), "graph/default");
    }

    #[gpui::test]
    fn an_entry_shows_one_state_at_a_time_as_tabs(cx: &mut TestAppContext) {
        let (gallery, cx, _dir) = open(cx);
        gallery.update(cx, |gallery, cx| gallery.select("rail", "permission", cx));
        cx.run_until_parked();

        for state in [
            "permission",
            "question",
            "next",
            "review",
            "home",
            "empty",
            "notice",
        ] {
            assert!(
                cx.debug_bounds(selector(format!("gallery-tab-{state}")))
                    .is_some(),
                "no {state} tab"
            );
        }
        assert!(
            cx.debug_bounds("gallery-specimen-Dark-permission")
                .is_some()
        );
        assert!(cx.debug_bounds("gallery-specimen-Dark-question").is_none());

        let Some(tab) = cx.debug_bounds("gallery-tab-question") else {
            panic!("no question tab");
        };
        cx.simulate_click(tab.center(), Modifiers::none());
        assert_eq!(name_of(&gallery, cx), "rail/question");
        assert!(
            cx.debug_bounds("gallery-specimen-Dark-permission")
                .is_none()
        );
        assert!(cx.debug_bounds("gallery-specimen-Dark-question").is_some());

        cx.simulate_keystrokes("right");
        assert_eq!(name_of(&gallery, cx), "rail/next");

        gallery.update(cx, |gallery, cx| gallery.select("led", "default", cx));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("gallery-tabs").is_none(),
            "one state, no tab bar"
        );
    }

    #[gpui::test]
    fn the_theme_switch_shows_dark_light_or_both(cx: &mut TestAppContext) {
        let (gallery, cx, _dir) = open(cx);

        gallery.update(cx, |gallery, cx| gallery.set_mode(ThemeMode::Dark, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("gallery-Dark").is_some());
        assert!(cx.debug_bounds("gallery-Light").is_none());

        gallery.update(cx, |gallery, cx| gallery.set_mode(ThemeMode::Light, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("gallery-Dark").is_none());
        assert!(cx.debug_bounds("gallery-Light").is_some());

        gallery.update(cx, |gallery, cx| gallery.set_mode(ThemeMode::Both, cx));
        cx.run_until_parked();
        let (Some(dark), Some(light)) = (
            cx.debug_bounds("gallery-Dark"),
            cx.debug_bounds("gallery-Light"),
        ) else {
            panic!("a theme pane is missing");
        };
        assert!(dark.right() <= light.left());
        assert_eq!(dark.top(), light.top());

        // ⌘T cycles Both → Dark → Light → Both.
        cx.simulate_keystrokes("cmd-t");
        assert!(cx.debug_bounds("gallery-Light").is_none());
        cx.simulate_keystrokes("cmd-t");
        assert!(cx.debug_bounds("gallery-Dark").is_none());
        cx.simulate_keystrokes("cmd-t");
        assert!(cx.debug_bounds("gallery-Dark").is_some());
        assert!(cx.debug_bounds("gallery-Light").is_some());
    }

    #[gpui::test]
    fn a_named_entry_opens_directly(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let file = dir.path().join("last-entry");

        let (gallery, cx) = open_on(cx, Some("rail/next"), &file);
        assert_eq!(name_of(&gallery, cx), "rail/next");
    }

    #[gpui::test]
    fn a_name_without_a_state_opens_the_first_state(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let file = dir.path().join("last-entry");

        let (gallery, cx) = open_on(cx, Some("rail"), &file);
        assert_eq!(name_of(&gallery, cx), "rail/permission");
    }

    #[test]
    fn an_unknown_name_or_state_is_an_error_naming_the_known_ones() {
        let entry = "nope".parse::<EntryName>().expect_err("not an entry");
        assert!(entry.to_string().contains("rail"), "{entry}");

        let state = "rail/nope".parse::<EntryName>().expect_err("not a state");
        assert!(state.to_string().contains("permission"), "{state}");
    }

    #[gpui::test]
    fn the_last_entry_is_remembered(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let file = dir.path().join("last-entry");
        let (gallery, cx) = open_on(cx, None, &file);
        gallery.update(cx, |gallery, cx| gallery.select("graph", "default", cx));

        let (again, cx) = open_on(cx, None, &file);

        assert_eq!(name_of(&again, cx), "graph/default");
    }

    #[gpui::test]
    fn a_named_entry_is_remembered(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let file = dir.path().join("last-entry");
        let (_named, cx) = open_on(cx, Some("rail/next"), &file);

        let (again, cx) = open_on(cx, None, &file);

        assert_eq!(name_of(&again, cx), "rail/next");
    }

    #[gpui::test]
    fn left_and_right_do_nothing_while_the_filter_matches_nothing(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let file = dir.path().join("last-entry");
        let (gallery, cx) = open_on(cx, Some("rail/permission"), &file);

        cx.simulate_input("zzz");
        assert!(shown(&gallery, cx).is_empty());
        cx.simulate_keystrokes("right");

        assert_eq!(name_of(&gallery, cx), "rail/permission");
        let (again, cx) = open_on(cx, None, &file);
        assert_eq!(name_of(&again, cx), "rail/permission");
    }

    #[gpui::test]
    fn a_missing_unreadable_or_stale_file_opens_the_first_entry(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let first = entries()[0].slug;
        let missing = dir.path().join("missing");
        let stale = dir.path().join("stale");
        std::fs::write(&stale, "gone/default\n").expect("a stale file");
        let unreadable = dir.path().join("a-directory");
        std::fs::create_dir(&unreadable).expect("a directory");

        for file in [missing, stale, unreadable] {
            let (gallery, cx) = open_on(cx, None, &file);
            assert!(
                name_of(&gallery, cx).starts_with(&format!("{first}/")),
                "{}",
                file.display()
            );
        }
    }

    #[gpui::test]
    fn every_entry_renders_in_both_themes(cx: &mut TestAppContext) {
        let (gallery, cx, _dir) = open(cx);
        gallery.update(cx, |gallery, cx| gallery.set_mode(ThemeMode::Both, cx));

        for entry in entries() {
            for state in entry.states {
                gallery.update(cx, |gallery, cx| gallery.select(entry.slug, state, cx));
                cx.run_until_parked();
                for theme in ["Dark", "Light"] {
                    let name = format!("gallery-specimen-{theme}-{state}");
                    let Some(bounds) = cx.debug_bounds(selector(name)) else {
                        panic!("{}/{state} did not paint in {theme}", entry.slug);
                    };
                    assert!(
                        bounds.size.width > gpui::px(0.0) && bounds.size.height > gpui::px(0.0),
                        "{}/{state} is empty in {theme}",
                        entry.slug
                    );
                }
            }
        }
    }

    #[gpui::test]
    fn the_rail_shows_its_home_close_confirm_and_lost_work(cx: &mut TestAppContext) {
        let (gallery, cx, _dir) = open(cx);

        gallery.update(cx, |gallery, cx| gallery.select("rail", "empty", cx));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("ask-empty-home").is_some(),
            "the empty state points at the asks of other patches"
        );

        gallery.update(cx, |gallery, cx| gallery.select("rail", "next", cx));
        cx.run_until_parked();
        for theme in ["Dark", "Light"] {
            for card in ["next", "close", "lost"] {
                assert!(
                    cx.debug_bounds(selector(format!("gallery-{theme}-AskRail-{card}")))
                        .is_some(),
                    "no {card} card in {theme}"
                );
            }
        }
    }

    #[gpui::test]
    fn the_ask_queue_layer_renders_each_state_in_both_themes(cx: &mut TestAppContext) {
        let (gallery, cx, _dir) = open(cx);
        gallery.update(cx, |gallery, cx| gallery.set_mode(ThemeMode::Both, cx));

        for state in ["list", "refused", "empty"] {
            gallery.update(cx, |gallery, cx| gallery.select("ask-layer", state, cx));
            cx.run_until_parked();
            for theme in ["Dark", "Light"] {
                assert!(
                    cx.debug_bounds(selector(format!("gallery-{theme}-AskLayer-{state}")))
                        .is_some(),
                    "no {state} layer in {theme}"
                );
            }
        }
    }

    #[gpui::test]
    fn the_terminal_specimen_shows_its_rows_in_both_themes(cx: &mut TestAppContext) {
        let (gallery, cx, _dir) = open(cx);
        gallery.update(cx, |gallery, cx| gallery.select("terminal", "default", cx));
        cx.run_until_parked();

        for theme in ["Dark", "Light"] {
            let Some(bounds) =
                cx.debug_bounds(selector(format!("gallery-specimen-{theme}-default")))
            else {
                panic!("no Terminal in {theme}");
            };
            // 18 rows of terminal text, each one terminal line high.
            let rows = f32::from(bounds.size.height) / pb_theme::TERMINAL.line_height;
            assert!(rows >= 18.0, "{theme}: only {rows} rows tall");
        }
    }

    #[test]
    fn the_scrollback_specimen_has_a_long_history() {
        let mut terminal = scrollback_terminal(Appearance::Dark, 8, 16);

        let history = terminal.frame().scrollbar.map(|bar| bar.history);

        assert_eq!(history, Some(usize::from(SCROLLBACK_LINES)));
    }

    #[test]
    fn the_terminal_specimen_shows_a_selection_and_a_hovered_link() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let frame = terminal_specimen_frame(appearance, 8, 16);

            assert!(
                frame.rows[1].cells.iter().any(|cell| cell.selected),
                "{appearance:?}: no selected cell on row 1"
            );
            assert!(
                frame.rows[17].cells.iter().any(|cell| cell.link),
                "{appearance:?}: no hovered link on row 17"
            );
        }
    }
}
