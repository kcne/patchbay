//! The Patches widget: a tree, Repo → Patch, with filters (D55).

use std::rc::Rc;
use std::time::Duration;

use gpui::ScrollStrategy;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, Context, Div, ElementId,
    InteractiveElement, IntoElement, ParentElement, Render, RenderOnce, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Transformation, Window, div, percentage, px, relative,
    size, svg,
};
use gpui_component::{VirtualListScrollHandle, v_virtual_list};
use pb_proto::{AskView, PatchId, PatchStatus, PatchSummary};
use pb_theme::{SPACE_1, SPACE_2, SPACE_3, Theme};

use crate::layer::age_text;
use crate::layout::Scope;
use crate::menus::SearchPatches;
use crate::shell::Shell;
use crate::skin::{tokens, typeset};
use crate::store::Store;
use crate::tree::{Filter, Now, RepoNode, RowState, now, repo_name, title, tree};

#[cfg(test)]
mod tests;

/// One row of the patch list: a repo, or a patch under it.
#[derive(Debug, Clone)]
pub(crate) enum ListRow {
    Repo(RepoHead),
    Patch {
        patch: Box<PatchSummary>,
        state: RowState,
        now: Now,
        pinned: bool,
        picked: bool,
    },
}

/// What a repo's own row says.
#[derive(Debug, Clone)]
pub(crate) struct RepoHead {
    pub(crate) path: String,
    pub(crate) pinned: bool,
    pub(crate) collapsed: bool,
    pub(crate) counts: Vec<(RowState, usize)>,
    /// How many patches the filter lists under it, shown while collapsed.
    pub(crate) listed: usize,
}

impl From<&RepoNode<'_>> for RepoHead {
    fn from(repo: &RepoNode<'_>) -> Self {
        Self {
            path: repo.path.to_string(),
            pinned: repo.pinned,
            collapsed: repo.collapsed,
            counts: repo.counts.clone(),
            listed: repo.patches.len(),
        }
    }
}

impl ListRow {
    /// The row's height: the list places every row without drawing it.
    fn height(&self) -> f32 {
        match self {
            Self::Repo(_) => pb_theme::SIZE_ROW,
            // A patch the daemon can't read has an empty second line.
            Self::Patch {
                patch,
                now: Now::Nothing,
                ..
            } if patch.branch.is_empty() && patch.workdir.is_empty() => {
                2.0 * SPACE_1 + pb_theme::BODY_STRONG.line_height
            }
            Self::Patch { patch, .. } => {
                let lines = pb_theme::BODY_STRONG.line_height + pb_theme::MONO_XS.line_height;
                // The `dir` chip's border makes the second line taller.
                let chip = if patch.branch.is_empty() && !patch.workdir.is_empty() {
                    2.0
                } else {
                    0.0
                };
                2.0 * SPACE_1 + lines + chip
            }
        }
    }
}

/// Where one patch list is scrolled, and the pick it last scrolled to.
pub(crate) struct ListScroll {
    handle: VirtualListScrollHandle,
    revealed: Option<PatchId>,
}

impl Default for ListScroll {
    fn default() -> Self {
        Self {
            handle: VirtualListScrollHandle::new(),
            revealed: None,
        }
    }
}

impl ListScroll {
    /// Brings a newly picked patch into view, once: after that the person
    /// scrolls where they like.
    fn reveal(&mut self, pick: Option<PatchId>, rows: &[ListRow]) {
        if pick == self.revealed {
            return;
        }
        let row = rows
            .iter()
            .position(|row| matches!(row, ListRow::Patch { patch, .. } if Some(patch.id) == pick));
        if let Some(row) = row {
            // `Top` moves only as far as it takes to show the row.
            self.handle.scroll_to_item(row, ScrollStrategy::Top);
        }
        // A pick with no row yet is looked for again.
        if row.is_some() || pick.is_none() {
            self.revealed = pick;
        }
    }
}

/// The patches a widget of `scope` is about.
fn scoped(store: &Store, scope: &Scope) -> Vec<PatchSummary> {
    let mut patches = store.patches.clone();
    patches.retain(|patch| match scope {
        Scope::Selected => Some(patch.id) == store.pick,
        Scope::All { repo } => repo.as_ref().is_none_or(|repo| patch.repo == *repo),
        Scope::Pinned { patch: pinned } => patch.id == *pinned,
    });
    patches
}

/// The rows a list of `patches` shows, top to bottom. `asks` are all the open ones.
pub(crate) fn rows(store: &Store, patches: &[PatchSummary], asks: &[AskView]) -> Vec<ListRow> {
    let mut rows = Vec::new();
    for repo in tree(patches, asks, &store.tree, store.filter) {
        rows.push(ListRow::Repo(RepoHead::from(&repo)));
        if repo.collapsed {
            continue;
        }
        rows.extend(repo.patches.iter().map(|node| {
            let id = node.patch.id;
            ListRow::Patch {
                patch: Box::new(node.patch.clone()),
                state: node.state,
                now: now(node.patch, asks, store.view(id)),
                pinned: node.pinned,
                picked: store.pick == Some(id),
            }
        }));
    }
    rows
}

#[cfg(test)]
thread_local! {
    /// The patches whose rows were drawn on this test's thread.
    pub(crate) static DRAWN: std::cell::RefCell<std::collections::HashSet<PatchId>> =
        std::cell::RefCell::default();
}

type Click = Box<dyn Fn(&mut Window, &mut App)>;

/// One turn of a running patch's icon, and how often it is redrawn.
const SPIN: Duration = Duration::from_millis(1200);
const SPIN_FPS: f32 = 20.0;

fn icon(path: &'static str, color: gpui::Hsla) -> gpui::Svg {
    svg()
        .path(path)
        .size(px(pb_theme::BODY.size))
        .flex_none()
        .text_color(color)
}

fn state_icon(state: RowState) -> &'static str {
    match state {
        RowState::NeedsYou => "icons/needs-you.svg",
        RowState::Running => "icons/running.svg",
        RowState::Failed => "icons/failed.svg",
        RowState::Finished | RowState::Closed => "icons/finished.svg",
        RowState::Waiting => "icons/waiting.svg",
        RowState::Paused => "icons/paused.svg",
    }
}

fn state_color(theme: &Theme, state: RowState) -> gpui::Hsla {
    match state {
        RowState::NeedsYou => theme.needs_you,
        RowState::Running => theme.ok,
        RowState::Failed => theme.failed,
        RowState::Finished => theme.text_2,
        RowState::Waiting | RowState::Paused | RowState::Closed => theme.text_3,
    }
}

/// A row's state icon; a running patch's turns, so it reads as at work.
fn row_icon(theme: &Theme, state: RowState) -> AnyElement {
    let icon = icon(state_icon(state), state_color(theme, state));
    if state != RowState::Running {
        return icon.into_any_element();
    }
    // A shared clock keeps the rows in step; few frames keep a window with a
    // patch at work cheap.
    let turn = Animation::new(SPIN).repeat_synced().with_max_fps(SPIN_FPS);
    icon.with_animation("running-icon", turn, |icon, delta| {
        icon.with_transformation(Transformation::rotate(percentage(delta)))
    })
    .into_any_element()
}

/// A pin that shows while pinned, or while its row (`group`) is hovered.
fn pin_button(
    theme: &Theme,
    group: SharedString,
    selector: String,
    pinned: bool,
    click: Option<Click>,
) -> Stateful<Div> {
    let color = if pinned { theme.text_2 } else { theme.text_3 };
    div()
        .id(ElementId::Name(selector.clone().into()))
        .debug_selector(|| selector)
        .flex_none()
        .when(!pinned, |pin| {
            pin.opacity(0.0)
                .group_hover(group, |style| style.opacity(1.0))
        })
        .when_some(click, |pin, click| {
            pin.on_click(move |_, window, cx| {
                // The row under the pin is not clicked.
                cx.stop_propagation();
                click(window, cx);
            })
        })
        .child(icon("icons/pin.svg", color))
}

/// A long path as its last two folders, so the workdir's own name is never
/// the part a narrow row cuts off.
fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    match parts[..] {
        [_, _, .., parent, folder] => format!("…/{parent}/{folder}"),
        _ => path.to_string(),
    }
}

/// Where a found patch lives: its repo, and its branch or folder if it has one.
pub(crate) fn whereabouts(patch: &PatchSummary) -> String {
    let repo = repo_name(&patch.repo);
    let place = if patch.branch.is_empty() {
        short_path(&patch.workdir)
    } else {
        patch.branch.clone()
    };
    if place.is_empty() {
        repo.to_string()
    } else {
        format!("{repo} · {place}")
    }
}

/// What a row says of where the patch lives and what runs or waits on it.
fn second_line(theme: &Theme, patch: &PatchSummary, now: &Now) -> Div {
    // A workdir that is a plain folder has no branch.
    let dir = patch.branch.is_empty();
    let place = if dir {
        short_path(&patch.workdir)
    } else {
        // Every branch Patchbay makes starts with `pb/`: the row's room is for the rest.
        let branch = patch.branch.as_str();
        branch.strip_prefix("pb/").unwrap_or(branch).to_string()
    };
    // A patch the daemon can't read has no place to name.
    let placed = !place.is_empty();
    let selector = format!("place-{}-{place}", patch.name);
    let kind = if dir {
        "icons/folder.svg"
    } else {
        "icons/branch.svg"
    };
    let line = typeset(div(), pb_theme::MONO_XS)
        .flex()
        .w_full()
        .items_center()
        .gap(px(SPACE_1))
        .text_color(theme.text_3)
        .when(placed, |line| {
            line.child(icon(kind, theme.text_3)).child(
                div()
                    .debug_selector(|| selector)
                    .min_w_0()
                    .truncate()
                    // A path's own folder is at its end.
                    .when(dir, |place| place.text_ellipsis_start())
                    .child(place),
            )
        })
        .when(dir && placed, |line| {
            line.child(
                div()
                    .flex_none()
                    .px(px(SPACE_1))
                    .rounded(px(pb_theme::RADIUS_1))
                    .border_1()
                    .border_color(theme.line_strong)
                    .child("dir"),
            )
        })
        .child(div().flex_1());
    let right = |selector: String| {
        div()
            .debug_selector(|| selector)
            .max_w(relative(0.6))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(SPACE_1))
    };
    match now {
        Now::Nothing => line,
        Now::Run { label, session } => {
            let kind = if *session {
                "icons/chat.svg"
            } else {
                "icons/workflow.svg"
            };
            line.child(
                right(format!("now-{}-{label}", patch.name))
                    .text_color(theme.text_2)
                    .child(icon(kind, theme.text_2))
                    .child(label.clone()),
            )
        }
        Now::Ask { run, text } => {
            let said = match run {
                Some(run) => format!("{run} · {text}"),
                None => text.clone(),
            };
            line.child(
                right(format!("now-{}-{said}", patch.name))
                    .px(px(SPACE_1))
                    .rounded(px(pb_theme::RADIUS_1))
                    .bg(theme.needs_you_wash)
                    .text_color(theme.needs_you)
                    .child(div().min_w_0().truncate().child(said)),
            )
        }
    }
}

/// One patch in the tree: two lines.
#[derive(IntoElement)]
pub(crate) struct PatchRow {
    patch: PatchSummary,
    state: RowState,
    now: Now,
    pinned: bool,
    picked: bool,
    /// Seconds since the epoch, to age the row against.
    at: i64,
    on_click: Option<Click>,
    on_pin: Option<Click>,
    theme: Option<Theme>,
}

impl PatchRow {
    pub(crate) fn new(patch: &PatchSummary, state: RowState, now: Now, at: i64) -> Self {
        Self {
            patch: patch.clone(),
            state,
            now,
            pinned: false,
            picked: false,
            at,
            on_click: None,
            on_pin: None,
            theme: None,
        }
    }

    pub(crate) fn pinned(mut self, pinned: bool) -> Self {
        self.pinned = pinned;
        self
    }

    pub(crate) fn picked(mut self, picked: bool) -> Self {
        self.picked = picked;
        self
    }

    /// Runs when the row is clicked; the tree picks the patch with it.
    pub(crate) fn on_click(mut self, click: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(click));
        self
    }

    pub(crate) fn on_pin(mut self, click: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_pin = Some(Box::new(click));
        self
    }

    pub(crate) fn theme(mut self, theme: Theme) -> Self {
        self.theme = Some(theme);
        self
    }
}

impl RenderOnce for PatchRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        #[cfg(test)]
        DRAWN.with_borrow_mut(|drawn| drawn.insert(self.patch.id));
        let theme = self.theme.unwrap_or_else(|| tokens(cx));
        // A patch that wants the person lights its own row.
        let background = match self.state {
            _ if self.picked => theme.bg_selected,
            RowState::NeedsYou => theme.needs_you_wash,
            RowState::Failed => theme.failed_wash,
            _ => gpui::transparent_black(),
        };
        let quiet = matches!(self.state, RowState::Finished | RowState::Closed);
        let name = if quiet && !self.picked {
            theme.text_2
        } else {
            theme.text_1
        };
        // A stuck patch's status time is unknown.
        let age = (self.patch.stuck.is_none())
            .then(|| age_text(self.at, self.patch.status_since.as_second()));
        let hover = theme.bg_hover;
        let group = SharedString::from(self.patch.id.to_string());
        let selector = format!("patch-row-{}", self.patch.name);
        let pin = pin_button(
            &theme,
            group.clone(),
            format!("pin-{}", self.patch.name),
            self.pinned,
            self.on_pin,
        );
        div()
            .id(ElementId::Name(group.clone()))
            .group(group)
            .debug_selector(|| selector)
            .when_some(self.on_click, |row, click| {
                row.on_click(move |_, window, cx| click(window, cx))
            })
            .flex()
            .gap(px(SPACE_2))
            .px(px(SPACE_2))
            .py(px(SPACE_1))
            .rounded(px(pb_theme::RADIUS_1))
            .bg(background)
            .hover(|row| row.bg(hover))
            .child(
                // As tall as the title's line, so the icon sits at its middle.
                div()
                    .h(px(pb_theme::BODY_STRONG.line_height))
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(row_icon(&theme, self.state)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                typeset(div(), pb_theme::BODY_STRONG)
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(name)
                                    .child(title(&self.patch)),
                            )
                            .child(pin)
                            .children(age.map(|age| {
                                typeset(div(), pb_theme::MONO_XS)
                                    .flex_none()
                                    .text_color(theme.text_3)
                                    .child(age)
                            })),
                    )
                    .child(second_line(&theme, &self.patch, &self.now)),
            )
    }
}

/// A repo dragged to another place in the tree.
#[derive(Clone)]
struct DraggedRepo {
    path: String,
    theme: Theme,
}

impl Render for DraggedRepo {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        typeset(div(), pb_theme::BODY_STRONG)
            .px(px(SPACE_2))
            .rounded(px(pb_theme::RADIUS_1))
            .bg(self.theme.bg_raised)
            .text_color(self.theme.text_1)
            .child(repo_name(&self.path).to_string())
    }
}

/// A repo's row: folder, name, and how many of its patches are in each state.
pub(crate) fn repo_row(theme: &Theme, repo: &RepoHead) -> Stateful<Div> {
    let name = repo_name(&repo.path).to_string();
    let hover = theme.bg_hover;
    let selector = format!("repo-{name}");
    let chevron = if repo.collapsed {
        "icons/chevron-right.svg"
    } else {
        "icons/chevron-down.svg"
    };
    let counts = repo.counts.iter().map(|(state, n)| {
        let selector = format!("count-{name}-{}-{n}", state.slug());
        let color = state_color(theme, *state);
        typeset(div(), pb_theme::MONO_XS)
            .debug_selector(|| selector)
            .flex()
            .items_center()
            .gap(px(SPACE_1))
            .text_color(color)
            .child(icon(state_icon(*state), color))
            .child(n.to_string())
    });
    let counts: Vec<_> = counts.collect();
    div()
        .id(ElementId::Name(repo.path.clone().into()))
        .group(SharedString::from(repo.path.clone()))
        .debug_selector(|| selector)
        .h(px(pb_theme::SIZE_ROW))
        .px(px(SPACE_1))
        .flex()
        .items_center()
        .gap(px(SPACE_2))
        .rounded(px(pb_theme::RADIUS_1))
        .hover(|row| row.bg(hover))
        .child(icon(chevron, theme.text_3))
        .child(icon("icons/folder.svg", theme.text_2))
        .child(
            typeset(div(), pb_theme::BODY_STRONG)
                .min_w_0()
                .truncate()
                .text_color(theme.text_1)
                .child(name.clone()),
        )
        .when(repo.collapsed, |row| {
            row.child(
                typeset(div(), pb_theme::MONO_XS)
                    .flex_none()
                    .text_color(theme.text_3)
                    .child(repo.listed.to_string()),
            )
        })
        .child(div().flex_1())
        .children(counts)
}

/// The rows under a repo, behind their indent guide.
pub(crate) fn indented(theme: &Theme) -> Div {
    div()
        .ml(px(SPACE_3))
        .pl(px(SPACE_2))
        .border_l_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
}

/// The filter keys: All, the three states, then History.
fn filter_key(theme: &Theme, filter: Filter, on: bool, count: usize) -> Stateful<Div> {
    let (slug, label, path, color) = match filter {
        Filter::All => ("all", Some("All"), None, theme.text_1),
        Filter::NeedsYou => (
            "needs-you",
            None,
            Some("icons/needs-you.svg"),
            theme.needs_you,
        ),
        Filter::Running => ("running", None, Some("icons/running.svg"), theme.ok),
        Filter::Failed => ("failed", None, Some("icons/failed.svg"), theme.failed),
        Filter::History => (
            "history",
            Some("History"),
            Some("icons/history.svg"),
            theme.text_2,
        ),
    };
    let hover = theme.bg_raised;
    let selector = format!("filter-{slug}");
    typeset(div(), pb_theme::SMALL)
        .id(slug)
        .debug_selector(|| selector)
        .h(px(pb_theme::SIZE_CONTROL))
        .px(px(SPACE_1))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(SPACE_1))
        .rounded(px(pb_theme::RADIUS_1))
        .when(on, |key| key.bg(theme.bg_selected))
        .hover(|key| key.bg(hover))
        .text_color(color)
        .children(path.map(|path| icon(path, color)))
        .children(label)
        .when(filter != Filter::History, |key| {
            let selector = format!("filter-{slug}-{count}");
            key.child(
                typeset(div(), pb_theme::MONO_XS)
                    .debug_selector(|| selector)
                    .child(count.to_string()),
            )
        })
}

/// Opens the patch search, without going Home under it.
fn search_key(theme: &Theme) -> Stateful<Div> {
    typeset(div(), pb_theme::MONO_XS)
        .id("search-key")
        .debug_selector(|| "search-key".to_string())
        .flex_none()
        .flex()
        .items_center()
        .gap(px(SPACE_1))
        .px(px(SPACE_1))
        .rounded(px(pb_theme::RADIUS_1))
        .border_1()
        .border_color(theme.line_strong)
        .text_color(theme.text_2)
        .on_click(|_, window, cx| {
            cx.stop_propagation();
            window.dispatch_action(Box::new(SearchPatches), cx);
        })
        .child(icon("icons/search.svg", theme.text_2))
        .child("⌘P")
}

impl Shell {
    /// Follows the patches whose rows say what runs on them.
    pub(crate) fn follow_rows(&mut self, cx: &mut Context<'_, Self>) {
        let live: Vec<PatchId> = self
            .store
            .read(cx)
            .patches
            .iter()
            .filter(|patch| matches!(patch.status, PatchStatus::Running | PatchStatus::NeedsYou))
            .map(|patch| patch.id)
            .filter(|patch| !self.followed_rows.contains(patch))
            .collect();
        for patch in live {
            self.followed_rows.insert(patch);
            self.follow(patch);
        }
    }

    /// A change to the tree the person made: drawn and saved.
    fn change_tree(
        &mut self,
        cx: &mut Context<'_, Self>,
        change: impl FnOnce(&mut crate::tree::TreeState),
    ) {
        self.store.update(cx, |store, cx| {
            change(&mut store.tree);
            cx.notify();
        });
        self.changed(cx);
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<'_, Self>) {
        self.store.update(cx, |store, cx| {
            store.filter = filter;
            cx.notify();
        });
    }

    /// The filters, each with how many of `patches` it lists.
    fn filter_bar(
        &self,
        patches: &[PatchSummary],
        asks: &[AskView],
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let on = self.store.read(cx).filter;
        // Counted without building a tree: this runs on every frame.
        let count = |filter: Filter| {
            patches
                .iter()
                .filter(|patch| filter.lists(patch, asks))
                .count()
        };
        let counted = [
            Filter::All,
            Filter::NeedsYou,
            Filter::Running,
            Filter::Failed,
            Filter::History,
        ]
        .map(|filter| (filter, count(filter)));
        let keys: Vec<_> = counted
            .into_iter()
            .map(|(filter, count)| {
                filter_key(theme, filter, filter == on, count)
                    .on_click(cx.listener(move |shell, _, _, cx| shell.set_filter(filter, cx)))
            })
            .collect();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(SPACE_1))
            .px(px(SPACE_2))
            .pb(px(SPACE_2))
            .children(keys)
    }

    fn repo_entry(
        &self,
        repo: &RepoHead,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> Stateful<Div> {
        let path = repo.path.clone();
        let pin = {
            let (shell, path) = (cx.weak_entity(), path.clone());
            let click: Click = Box::new(move |_, cx| {
                let _ = shell.update(cx, |shell, cx| {
                    shell.change_tree(cx, |tree| tree.pin_repo(&path));
                });
            });
            pin_button(
                theme,
                SharedString::from(repo.path.clone()),
                format!("pin-repo-{}", repo_name(&repo.path)),
                repo.pinned,
                Some(click),
            )
        };
        let dragged = DraggedRepo {
            path: path.clone(),
            theme: theme.clone(),
        };
        let onto = path.clone();
        repo_row(theme, repo)
            .child(pin)
            .on_click(cx.listener(move |shell, _, _, cx| {
                shell.change_tree(cx, |tree| tree.collapse(&path));
            }))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .on_drop(cx.listener(move |shell, dragged: &DraggedRepo, _, cx| {
                let patches = shell.store.read(cx).patches.clone();
                shell.change_tree(cx, |tree| tree.move_repo(&dragged.path, &onto, &patches));
            }))
    }

    fn list_row(
        &self,
        row: &ListRow,
        at: i64,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        match row {
            ListRow::Repo(repo) => self.repo_entry(repo, theme, cx).w_full().into_any_element(),
            ListRow::Patch {
                patch,
                state,
                now,
                pinned,
                picked,
            } => {
                let id = patch.id;
                let shell = cx.weak_entity();
                let pinning = shell.clone();
                let row = PatchRow::new(patch, *state, now.clone(), at)
                    .pinned(*pinned)
                    .picked(*picked)
                    .on_click(move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            // The arrows move the pick again, even after ⌘← gave them to the card.
                            window.focus(&shell.focus, cx);
                            shell.pick(id, cx);
                        });
                    })
                    .on_pin(move |_, cx| {
                        let _ = pinning.update(cx, |shell, cx| {
                            shell.change_tree(cx, |tree| tree.pin_patch(id));
                        });
                    })
                    .theme(theme.clone());
                // The guide's margin needs a parent: a list's item is laid out on its own.
                div()
                    .w_full()
                    .child(indented(theme).child(row))
                    .into_any_element()
            }
        }
    }

    /// The Patches widget `widget`: filters, the Home row and the tree.
    pub(crate) fn patch_list(
        &mut self,
        widget: &str,
        scope: &Scope,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let store = self.store.read(cx);
        let pick = store.pick;
        let patches = scoped(store, scope);
        let asks: Vec<AskView> = store.queue(None).into_iter().cloned().collect();
        let rows = Rc::new(rows(store, &patches, &asks));
        let heights = rows
            .iter()
            .map(|row| size(px(0.0), px(row.height())))
            .collect();
        let at = jiff::Timestamp::now().as_second();
        let scroll = self.lists.entry(widget.to_string()).or_default();
        scroll.reveal(pick, &rows);
        let handle = scroll.handle.clone();
        let row_theme = theme.clone();
        let list = v_virtual_list(
            cx.entity(),
            "patch-list",
            Rc::new(heights),
            move |shell, shown, _, cx| {
                shown
                    .filter_map(|row| rows.get(row))
                    .map(|row| shell.list_row(row, at, &row_theme, cx))
                    .collect()
            },
        )
        .track_scroll(&handle)
        .px(px(SPACE_1))
        .pb(px(SPACE_2));
        // The filters and the Home row stay put above the tree as it scrolls.
        div()
            .size_full()
            .flex()
            .flex_col()
            .pt(px(SPACE_2))
            .child(self.conductor_row(theme, cx))
            .child(self.filter_bar(&patches, &asks, theme, cx))
            .child(self.home_row(theme, cx))
            .child(div().flex_1().min_h(px(0.0)).child(list))
            .into_any_element()
    }

    /// The pinned Home row: the queue of every patch, with the open-ask count.
    fn home_row(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let store = self.store.read(cx);
        let total = store.open_total();
        let at_home = store.pick.is_none() && !self.conductor.shown;
        let (hover, wash) = (theme.bg_hover, theme.bg_selected);
        typeset(div(), pb_theme::BODY)
            .id("home-row")
            .debug_selector(|| "home-row".to_string())
            .h(px(pb_theme::SIZE_ROW))
            .flex_none()
            .px(px(SPACE_3))
            .flex()
            .items_center()
            .gap(px(SPACE_2))
            .rounded(px(pb_theme::RADIUS_1))
            .when(at_home, |row| row.bg(wash))
            .hover(|row| row.bg(hover))
            .text_color(if at_home { theme.text_1 } else { theme.text_2 })
            .on_click(cx.listener(|shell, _, window, cx| {
                shell.go_home(cx);
                shell.focus_rail(window, cx);
            }))
            .child(div().flex_1().child("Home"))
            .when(total > 0, |row| {
                row.child(
                    typeset(div(), pb_theme::MONO_XS)
                        .text_color(theme.needs_you)
                        .child(total.to_string()),
                )
            })
            .child(search_key(theme))
            .into_any_element()
    }
}
