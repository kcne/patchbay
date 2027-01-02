//! The dock: each widget instance is a panel, moved, hidden and saved (D55).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Axis, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, ParentElement, Pixels, Render, Styled, Task, WeakEntity,
    Window, div, px,
};
use gpui_component::Placement;
use gpui_component::dock::{
    BasePanel, DockArea, DockEvent, DockPlacement, DockSkin, InsertTarget, NodeId, PaneNode,
    PaneRef, Panel, PanelControl, PanelEvent, PanelId, PanelInfo, PanelState, panel_handle,
    register_panel,
};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use pb_proto::PatchId;

use crate::layout::{self, Kind, Layout, Place, Scope, Widget};
use crate::rail::AskRail;
use crate::settings::{self, AskGroup, AsksSettings, HandoffsSettings, OpenAs};
use crate::shell::Shell;
use crate::skin::{tokens, typeset};

/// How long the layout rests before it is written.
const SAVE_AFTER: Duration = Duration::from_millis(500);

/// The dock panel of one widget instance. The shell draws what is in it.
pub(crate) struct WidgetPanel {
    id: String,
    kind: Kind,
    shell: WeakEntity<Shell>,
    focus: FocusHandle,
    hidden: bool,
}

impl WidgetPanel {
    fn new(id: String, kind: Kind, shell: &WeakEntity<Shell>, cx: &mut Context<'_, Self>) -> Self {
        if let Some(shell) = shell.upgrade() {
            cx.observe(&shell, |_, _, cx| cx.notify()).detach();
        }
        Self {
            id,
            kind,
            shell: shell.clone(),
            focus: cx.focus_handle(),
            hidden: false,
        }
    }
}

impl EventEmitter<PanelEvent> for WidgetPanel {}

impl Focusable for WidgetPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for WidgetPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let id = self.id.clone();
        let content = self
            .shell
            .update(cx, |shell, cx| shell.widget(&id, window, cx))
            .ok();
        div()
            .size_full()
            .debug_selector(|| format!("widget-{id}"))
            .children(content)
    }
}

impl BasePanel for WidgetPanel {
    fn panel_name(&self) -> &'static str {
        self.kind.name()
    }

    fn visible(&self, _: &App) -> bool {
        !self.hidden
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn dump(&self, _: &App) -> PanelState {
        let mut state = PanelState::new(self.kind.name());
        state.info = PanelInfo::panel(serde_json::json!({ "id": self.id }));
        state
    }
}

impl Panel for WidgetPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let count = self
            .shell
            .upgrade()
            .filter(|_| self.kind == Kind::Rail)
            .and_then(|shell| shell.read(cx).asks_count(&self.id, cx));
        let title = typeset(div(), pb_theme::LABEL)
            .flex()
            .gap(px(pb_theme::SPACE_2))
            .text_color(tokens(cx).text_2)
            .child(self.kind.title());
        title.children(count.filter(|count| *count > 0).map(|count| {
            typeset(div(), pb_theme::MONO_XS)
                .debug_selector(move || format!("asks-count-{count}"))
                .child(count.to_string())
        }))
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    /// The instance's ⋯: its settings, where it sits, and Remove.
    fn dropdown_menu(
        &mut self,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> PopupMenu {
        let Some(shell) = self.shell.upgrade() else {
            return menu;
        };
        let mut menu = menu;
        for (label, scope, on) in shell.read(cx).scopes(&self.id, cx) {
            let (shell, id) = (self.shell.clone(), self.id.clone());
            menu = menu.item(
                PopupMenuItem::new(label)
                    .checked(on)
                    .on_click(move |_, _, cx| {
                        let _ =
                            shell.update(cx, |shell, cx| shell.set_scope(&id, scope.clone(), cx));
                    }),
            );
        }
        let items = shell.read(cx).setting_items(&self.id);
        if !items.is_empty() {
            menu = menu.separator();
        }
        for (label, settings, on) in items {
            let (shell, id) = (self.shell.clone(), self.id.clone());
            menu = menu.item(
                PopupMenuItem::new(label)
                    .checked(on)
                    .on_click(move |_, _, cx| {
                        let settings = settings.clone();
                        let _ = shell.update(cx, |shell, cx| shell.set_settings(&id, settings, cx));
                    }),
            );
        }
        menu = menu.separator();
        for (label, place) in [
            ("Move to the centre", Place::Centre),
            ("Move left", Place::Left),
            ("Move right", Place::Right),
            ("Move to the bottom", Place::Bottom),
        ] {
            let (shell, id) = (self.shell.clone(), self.id.clone());
            menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                let _ = shell.update(cx, |shell, cx| shell.move_widget(&id, place, window, cx));
            }));
        }
        let (shell, id) = (self.shell.clone(), self.id.clone());
        menu.separator()
            .item(PopupMenuItem::new("Remove").on_click(move |_, window, cx| {
                let _ = shell.update(cx, |shell, cx| shell.remove_widget(&id, window, cx));
            }))
    }
}

/// The field of the Asks settings a menu item turns on and off.
type Toggle = fn(&mut AsksSettings) -> &mut bool;

fn asks_items(now: &AsksSettings) -> Vec<(String, serde_json::Value, bool)> {
    let item = |label: String, next: AsksSettings, on: bool| {
        (label, serde_json::to_value(next).unwrap_or_default(), on)
    };
    let mut items: Vec<_> = AskGroup::ALL
        .into_iter()
        .map(|group| {
            let mut next = now.clone();
            let on = !now.hidden.contains(&group);
            if on {
                next.hidden.push(group);
            } else {
                next.hidden.retain(|hidden| *hidden != group);
            }
            item(format!("Show {} asks", group.name()), next, on)
        })
        .collect();
    let toggles: [(&str, Toggle); 6] = [
        ("One-line rows", |s| &mut s.one_line),
        ("Patch title", |s| &mut s.title),
        ("Tool call or question", |s| &mut s.text),
        ("Run", |s| &mut s.run),
        ("Age", |s| &mut s.age),
        ("Quick answers", |s| &mut s.quick),
    ];
    for (label, field) in toggles {
        let mut next = now.clone();
        let value = field(&mut next);
        let on = *value;
        *value = !on;
        items.push(item(label.to_string(), next, on));
    }
    items
}

fn handoffs_items(now: &HandoffsSettings) -> Vec<(String, serde_json::Value, bool)> {
    [
        ("Open in a modal", OpenAs::Modal),
        ("Open in a tab", OpenAs::Tab),
        ("Open in a side panel", OpenAs::Panel),
    ]
    .into_iter()
    .map(|(label, open_as)| {
        let next = serde_json::to_value(HandoffsSettings { open_as }).unwrap_or_default();
        (label.to_string(), next, now.open_as == open_as)
    })
    .collect()
}

/// The shell's dock: the library's area, the instances in it, and their file.
pub(crate) struct Docked {
    pub(crate) area: Entity<DockArea>,
    pub(crate) widgets: Vec<Widget>,
    panels: HashMap<String, Entity<WidgetPanel>>,
    /// The cards of the rail instances past the first, which is the shell's own.
    pub(crate) rails: HashMap<String, Entity<AskRail>>,
    path: Option<PathBuf>,
    /// The write waiting for the layout to rest.
    save: Option<Task<()>>,
    /// An unreadable file sits at `path` with no copy: nothing is written over it.
    in_the_way: bool,
    pub(crate) notice: Option<String>,
}

impl Docked {
    /// An empty dock whose layout lives at `path`, or in memory with none.
    pub(crate) fn new(
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<'_, Shell>,
    ) -> Self {
        let (area, _) = DockSkin::dock_area("patchbay", None, window, cx);
        cx.subscribe(&area, |shell, _, event: &DockEvent, cx| {
            if matches!(event, DockEvent::LayoutChanged) {
                shell.changed(cx);
            }
        })
        .detach();
        Self {
            area,
            widgets: Vec::new(),
            panels: HashMap::new(),
            rails: HashMap::new(),
            path,
            save: None,
            in_the_way: false,
            notice: None,
        }
    }

    fn widget(&self, id: &str) -> Option<&Widget> {
        self.widgets.iter().find(|widget| widget.id == id)
    }

    fn widget_mut(&mut self, id: &str) -> Option<&mut Widget> {
        self.widgets.iter_mut().find(|widget| widget.id == id)
    }

    fn panel_id(&self, id: &str) -> Option<PanelId> {
        self.panels
            .get(id)
            .map(|panel| PanelId::from(panel.entity_id()))
    }

    /// The patch page that is the window's own: the first that follows the pick.
    pub(crate) fn main_page(&self) -> Option<&Widget> {
        self.widgets
            .iter()
            .find(|widget| widget.kind == Kind::PatchPage && widget.scope == Scope::Selected)
    }

    /// The person can see the instance `id`: it is not hidden, and it is the
    /// tab in front where it sits.
    pub(crate) fn in_front(&self, id: &str, cx: &App) -> bool {
        let Some(panel) = self.panel_id(id) else {
            return false;
        };
        let hidden = |panel: &PanelId| {
            self.widgets
                .iter()
                .any(|widget| widget.hidden && self.panel_id(&widget.id) == Some(*panel))
        };
        let area = self.area.read(cx);
        let Some(node) = area
            .layout(DockPlacement::Center)
            .and_then(|tree| tree.find_node(tree.find_panel_node(panel)?))
        else {
            return false;
        };
        let PaneRef::Tabs { panels, active_ix } = node.kind() else {
            return false;
        };
        // The library shows the first tab left when the one in front is hidden.
        panels
            .get(active_ix)
            .filter(|front| !hidden(front))
            .or_else(|| panels.iter().find(|panel| !hidden(panel)))
            == Some(&panel)
    }

    /// The instances of `kind` the person can see.
    pub(crate) fn in_front_of_kind(&self, kind: Kind, cx: &App) -> Vec<String> {
        self.widgets
            .iter()
            .filter(|widget| widget.kind == kind && self.in_front(&widget.id, cx))
            .map(|widget| widget.id.clone())
            .collect()
    }

    /// The kinds of the instances under `node`, without the panel `but`.
    fn kinds_in(&self, node: &PaneNode, but: PanelId) -> Vec<Kind> {
        let mut panels = Vec::new();
        node.walk(&mut |node| {
            if let PaneRef::Tabs { panels: held, .. } = node.kind() {
                panels.extend(held.iter().copied().filter(|panel| *panel != but));
            }
        });
        self.widgets
            .iter()
            .filter(|widget| {
                self.panel_id(&widget.id)
                    .is_some_and(|panel| panels.contains(&panel))
            })
            .map(|widget| widget.kind)
            .collect()
    }

    /// The centre when no patch page is there to say where it is: between the
    /// columns that open on its left and those that open on its right.
    fn between_columns(&self, panel: PanelId, cx: &App) -> Option<InsertTarget> {
        let area = self.area.read(cx);
        let mut node = area.layout(DockPlacement::Center)?.root();
        // The columns sit in the first row; what is under it is at the bottom.
        while let PaneRef::Split {
            axis: Axis::Vertical,
            children,
            ..
        } = node.kind()
        {
            node = children
                .iter()
                .find(|child| !self.kinds_in(child, panel).is_empty())?;
        }
        let columns: Vec<(&PaneNode, Vec<Kind>)> = match node.kind() {
            PaneRef::Split { children, .. } => children.iter().collect(),
            PaneRef::Tabs { .. } => vec![node],
        }
        .into_iter()
        .map(|column| (column, self.kinds_in(column, panel)))
        .filter(|(_, kinds)| !kinds.is_empty())
        .collect();
        let opens = |kinds: &[Kind], place| kinds.iter().any(|kind| kind.default_place() == place);
        let after_left = columns
            .iter()
            .rposition(|(_, kinds)| opens(kinds, Place::Left))
            .map(|ix| ix + 1);
        let before_right = columns
            .iter()
            .position(|(_, kinds)| opens(kinds, Place::Right));
        let alone = columns.len() == 1;
        // With the columns swapped by hand, the middle is between them still.
        let at = after_left
            .filter(|at| alone || *at < columns.len())
            .or(before_right.filter(|at| alone || *at > 0))
            .unwrap_or(columns.len().div_ceil(2));
        let (node, placement) = match columns.get(at) {
            Some((column, _)) => (column.id(), Placement::Left),
            None => (columns.last()?.0.id(), Placement::Right),
        };
        let sides = columns.iter().map(|(_, kinds)| width_of(kinds)).sum();
        Some(InsertTarget::Split {
            node,
            placement,
            size: room_left(area.bounds().size.width, sides),
        })
    }
}

/// The width a column of `kinds` opens at.
fn width_of(kinds: &[Kind]) -> f32 {
    kinds
        .iter()
        .filter_map(|kind| kind.size())
        .fold(0.0, f32::max)
}

/// What `sides` leave of `width` for the patch page; none before the dock is
/// laid out.
fn room_left(width: Pixels, sides: f32) -> Option<Pixels> {
    (width > px(0.0)).then(|| (width - px(sides)).max(width / 3.0))
}

impl Shell {
    /// A shell whose layout lives at `path`, or in memory with no path.
    #[cfg(test)]
    pub(crate) fn open_in(
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        heard: std::sync::mpsc::Receiver<crate::store::Heard>,
        path: Option<PathBuf>,
    ) -> Self {
        Self::build(window, cx, heard, None, path)
    }

    /// Reads the layout and fills the dock with it.
    pub(crate) fn load_layout(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let read = match &self.dock.path {
            Some(path) => layout::read(path),
            None => layout::Read {
                layout: layout::default_layout(),
                notice: None,
                in_the_way: false,
            },
        };
        self.dock.notice = read.notice;
        self.dock.in_the_way = read.in_the_way;
        self.install(read.layout, window, cx);
    }

    fn install(&mut self, layout: Layout, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.dock.widgets = layout.widgets;
        self.store.update(cx, |store, cx| {
            store.tree = layout.tree;
            store.tree.note(&store.patches);
            cx.notify();
        });
        self.dock.panels.clear();
        self.lists.clear();
        let dropped: Vec<String> = self.dock.rails.drain().map(|(id, _)| id).collect();
        for id in &dropped {
            self.let_go(id, cx);
        }
        self.mark_first_rail(cx);
        let built = Rc::new(RefCell::new(Vec::new()));
        let shell = cx.weak_entity();
        for kind in Kind::ALL {
            let (built, shell) = (built.clone(), shell.clone());
            register_panel(cx, kind.name(), move |context, _, cx| {
                let id = match context.info() {
                    PanelInfo::Panel(info) => info["id"].as_str().unwrap_or_default().to_string(),
                    _ => String::new(),
                };
                let panel = cx.new(|cx| WidgetPanel::new(id.clone(), kind, &shell, cx));
                built.borrow_mut().push((id, panel.clone()));
                panel_handle(panel)
            });
        }
        let loaded = self
            .dock
            .area
            .update(cx, |area, cx| area.load(layout.dock, window, cx));
        if let Err(error) = loaded {
            tracing::warn!(%error, "the dock did not take the layout");
        }
        self.dock.panels.extend(built.borrow_mut().drain(..));
        let ids: Vec<String> = self.dock.widgets.iter().map(|w| w.id.clone()).collect();
        for id in &ids {
            if !self.dock.panels.contains_key(id) {
                self.place_widget(id, window, cx);
            }
            if let Some(hidden) = self.dock.widget(id).map(|widget| widget.hidden) {
                self.draw_hidden(id, hidden, cx);
            }
            self.apply_scope(id, cx);
        }
        cx.notify();
    }

    /// Gives the instance `id` a panel, where its place says.
    fn place_widget(&mut self, id: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some((kind, place)) = self.dock.widget(id).map(|w| (w.kind, w.place)) else {
            return;
        };
        let shell = cx.weak_entity();
        let panel = cx.new(|cx| WidgetPanel::new(id.to_string(), kind, &shell, cx));
        let fronts: Vec<String> = Kind::ALL
            .into_iter()
            .flat_map(|kind| self.dock.in_front_of_kind(kind, cx))
            .collect();
        self.dock.panels.insert(id.to_string(), panel.clone());
        self.dock.area.update(cx, |area, cx| {
            area.add_panel_view(panel_handle(panel), DockPlacement::Center, None, window, cx);
        });
        self.move_panel(id, place, window, cx);
        // The library opens a panel in the first tabs, over the one in front
        // there; once it moved on, that one comes back.
        let new = self.group_of(id, cx);
        for front in fronts {
            if self.group_of(&front, cx) != new {
                self.select(&front, window, cx);
            }
        }
        if kind == Kind::PatchPage && place == Place::Centre {
            self.widen_page(id, window, cx);
        }
    }

    /// The tabs the instance `id` is in.
    fn group_of(&self, id: &str, cx: &App) -> Option<NodeId> {
        let panel = self.dock.panel_id(id)?;
        let area = self.dock.area.read(cx);
        area.layout(DockPlacement::Center)?.find_panel_node(panel)
    }

    /// Brings the instance `id` to the front of its tabs.
    fn select(&mut self, id: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(panel) = self.dock.panel_id(id) {
            self.dock
                .area
                .update(cx, |area, cx| area.select_panel(panel, window, cx));
        }
    }

    /// Shows the instance `id`, whatever hid or covered it.
    pub(crate) fn bring_forward(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.dock.widget(id).is_some_and(|widget| widget.hidden) {
            self.set_hidden(id, false, cx);
        }
        self.select(id, window, cx);
    }

    /// Gives the page `id`, back in a row that had filled the window without
    /// it, the room its neighbours open with; in tabs it has its room.
    fn widen_page(&mut self, id: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(panel) = self.dock.panel_id(id) else {
            return;
        };
        let area = self.dock.area.read(cx);
        let width = area.bounds().size.width;
        let mut row = None;
        if let Some(tree) = area.layout(DockPlacement::Center) {
            tree.root().walk(&mut |node| {
                if let PaneRef::Split {
                    axis: Axis::Horizontal,
                    children,
                    ..
                } = node.kind()
                {
                    let alone = |child: &PaneNode| {
                        matches!(child.kind(), PaneRef::Tabs { panels, .. } if panels == [panel])
                    };
                    if let Some(at) = children.iter().position(alone) {
                        let widths: Vec<f32> = children
                            .iter()
                            .map(|child| width_of(&self.dock.kinds_in(child, panel)))
                            .collect();
                        row = Some((node.id(), at, widths));
                    }
                }
            });
        }
        let Some((row, at, widths)) = row else {
            return;
        };
        let Some(room) = room_left(width, widths.iter().sum()) else {
            return;
        };
        let mut sizes: Vec<Pixels> = widths.into_iter().map(px).collect();
        // A second page beside it has no width of its own: leave that row be.
        if sizes.iter().filter(|size| **size == px(0.0)).count() != 1 {
            return;
        }
        sizes[at] = room;
        self.dock
            .area
            .update(cx, |area, cx| area.set_split_sizes(row, sizes, window, cx));
    }

    /// Moves the panel of `id` to `place`: beside everything else, or as a tab
    /// of the patch page.
    fn move_panel(
        &mut self,
        id: &str,
        place: Place,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(panel) = self.dock.panel_id(id) else {
            return;
        };
        let size = self.dock.widget(id).and_then(|w| w.kind.size()).map(px);
        let page = self
            .dock
            .widgets
            .iter()
            .filter(|widget| widget.kind == Kind::PatchPage && widget.id != id)
            .find_map(|widget| self.dock.panel_id(&widget.id));
        let between = self.dock.between_columns(panel, cx);
        self.dock.area.update(cx, |area, cx| {
            let Some(tree) = area.layout(DockPlacement::Center) else {
                return;
            };
            let beside = |placement, size| InsertTarget::Split {
                node: tree.root().id(),
                placement,
                size,
            };
            let target = match place {
                Place::Left => beside(Placement::Left, size),
                Place::Right => beside(Placement::Right, size),
                Place::Bottom => beside(Placement::Bottom, Some(px(pb_theme::SIZE_ASK_RAIL))),
                Place::Centre => match page.and_then(|page| tree.find_panel_node(page)) {
                    Some(node) => InsertTarget::Tabs {
                        node,
                        ix: None,
                        activate: true,
                    },
                    None => match between {
                        Some(target) => target,
                        None => return,
                    },
                },
            };
            area.move_panel(panel, target, window, cx);
        });
    }

    #[cfg(test)]
    pub(crate) fn widgets(&self) -> &[Widget] {
        &self.dock.widgets
    }

    /// The patch the instance `id` shows; none when it shows all of them.
    pub(crate) fn widget_patch(&self, id: &str, cx: &App) -> Option<PatchId> {
        match self.dock.widget(id)?.scope {
            Scope::Selected => self.store.read(cx).pick,
            Scope::All { .. } => None,
            Scope::Pinned { patch } => Some(patch),
        }
    }

    /// The scopes the instance `id` can take, each with its label and whether
    /// it is the one it has.
    pub(crate) fn scopes(&self, id: &str, cx: &App) -> Vec<(String, Scope, bool)> {
        let Some(widget) = self.dock.widget(id) else {
            return Vec::new();
        };
        let store = self.store.read(cx);
        let follow = ("Follow the selected patch".to_string(), Scope::Selected);
        let all = ("All patches".to_string(), Scope::All { repo: None });
        let only = || {
            let mut repos: Vec<&String> = store.patches.iter().map(|p| &p.repo).collect();
            repos.sort();
            repos.dedup();
            repos.into_iter().map(|repo| {
                let name = crate::tree::repo_name(repo);
                let repo = Some(repo.clone());
                (format!("Only {name}"), Scope::All { repo })
            })
        };
        let mut scopes = match widget.kind {
            Kind::Patches => std::iter::once(all).chain(only()).collect(),
            Kind::PatchPage | Kind::Handoffs => vec![follow],
            Kind::Rail => [follow, all].into_iter().chain(only()).collect::<Vec<_>>(),
        };
        if widget.kind != Kind::Patches {
            let pinned = match widget.scope {
                Scope::Pinned { patch } => Some(patch),
                _ => store.pick,
            };
            if let Some(patch) = pinned {
                let name = store
                    .patches
                    .iter()
                    .find(|summary| summary.id == patch)
                    .map_or_else(|| "this patch".to_string(), crate::tree::name);
                scopes.push((format!("Pin to {name}"), Scope::Pinned { patch }));
            }
        }
        scopes
            .into_iter()
            .map(|(label, scope)| {
                let on = scope == widget.scope;
                (label, scope, on)
            })
            .collect()
    }

    pub(crate) fn move_widget(
        &mut self,
        id: &str,
        place: Place,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(widget) = self.dock.widget_mut(id) else {
            return;
        };
        widget.place = place;
        self.set_hidden(id, false, cx);
        self.move_panel(id, place, window, cx);
        self.changed(cx);
    }

    /// The View menu's show/hide of a kind: every instance of it, or a new one
    /// when there is none.
    pub(crate) fn toggle_kind(
        &mut self,
        kind: Kind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let of_kind: Vec<(String, bool)> = self
            .dock
            .widgets
            .iter()
            .filter(|widget| widget.kind == kind)
            .map(|widget| (widget.id.clone(), widget.hidden))
            .collect();
        if of_kind.is_empty() {
            self.add_widget(kind, window, cx);
            return;
        }
        let hide = of_kind.iter().any(|(_, hidden)| !hidden);
        for (id, _) in of_kind {
            self.set_hidden(&id, hide, cx);
        }
    }

    fn set_hidden(&mut self, id: &str, hidden: bool, cx: &mut Context<'_, Self>) {
        let Some(widget) = self.dock.widget_mut(id) else {
            return;
        };
        widget.hidden = hidden;
        self.draw_hidden(id, hidden, cx);
        self.changed(cx);
    }

    fn draw_hidden(&mut self, id: &str, hidden: bool, cx: &mut Context<'_, Self>) {
        if let Some(panel) = self.dock.panels.get(id) {
            panel.update(cx, |panel, cx| {
                panel.hidden = hidden;
                cx.notify();
            });
        }
        self.dock.area.update(cx, |_, cx| cx.notify());
    }

    /// Another instance of `kind`; its id.
    pub(crate) fn add_widget(
        &mut self,
        kind: Kind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> String {
        let id = layout::free_id(&self.dock.widgets, kind);
        self.dock.widgets.push(Widget::new(id.clone(), kind));
        self.mark_first_rail(cx);
        self.place_widget(&id, window, cx);
        self.apply_scope(&id, cx);
        self.changed(cx);
        id
    }

    pub(crate) fn remove_widget(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.dock.widgets.retain(|widget| widget.id != id);
        // The id can be given out again: the next list starts at its top.
        self.lists.remove(id);
        if self.dock.rails.remove(id).is_some() {
            self.let_go(id, cx);
        }
        self.mark_first_rail(cx);
        if let Some(panel) = self.dock.panels.remove(id) {
            self.dock
                .area
                .update(cx, |area, cx| area.remove_panel(panel, window, cx));
        }
        self.changed(cx);
    }

    /// The card of the rail `id` left: it holds no draft any more.
    fn let_go(&self, id: &str, cx: &mut Context<'_, Self>) {
        let answering = self.rail.read(cx).answering();
        answering.update(cx, |answering, _| answering.hold(id, None));
    }

    /// The first rail's card outlives its widget: it learns whether it has one.
    fn mark_first_rail(&self, cx: &mut Context<'_, Self>) {
        let removed = self.dock.widget(Kind::Rail.name()).is_none();
        self.rail
            .update(cx, |rail, cx| rail.set_removed(removed, cx));
    }

    /// The cards of the rails the person can see.
    pub(crate) fn rails_in_front(&self, cx: &App) -> Vec<Entity<AskRail>> {
        self.dock
            .in_front_of_kind(Kind::Rail, cx)
            .iter()
            .filter_map(|id| {
                if id == Kind::Rail.name() {
                    Some(self.rail.clone())
                } else {
                    self.dock.rails.get(id).cloned()
                }
            })
            .collect()
    }

    /// Keeps the instance's settings, and makes it show them.
    pub(crate) fn set_settings(
        &mut self,
        id: &str,
        settings: serde_json::Value,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(widget) = self.dock.widget_mut(id) else {
            return;
        };
        widget.settings = settings;
        self.apply_scope(id, cx);
        self.changed(cx);
    }

    /// The settings the ⋯ of the instance `id` offers: each with its label,
    /// what picking it saves, and whether it is on.
    pub(crate) fn setting_items(&self, id: &str) -> Vec<(String, serde_json::Value, bool)> {
        let Some(widget) = self.dock.widget(id) else {
            return Vec::new();
        };
        match widget.kind {
            Kind::Rail => asks_items(&settings::read(&widget.settings)),
            Kind::Handoffs => handoffs_items(&settings::read(&widget.settings)),
            Kind::Patches | Kind::PatchPage => Vec::new(),
        }
    }

    /// How many asks the Asks instance `id` lists.
    pub(crate) fn asks_count(&self, id: &str, cx: &App) -> Option<usize> {
        let rail = if id == Kind::Rail.name() {
            &self.rail
        } else {
            self.dock.rails.get(id)?
        };
        Some(rail.read(cx).count(cx))
    }

    pub(crate) fn widgets_of(&self, kind: Kind) -> impl Iterator<Item = &Widget> {
        self.dock.widgets.iter().filter(move |w| w.kind == kind)
    }

    pub(crate) fn main_page_id(&self) -> Option<String> {
        self.dock.main_page().map(|page| page.id.clone())
    }

    pub(crate) fn set_scope(&mut self, id: &str, scope: Scope, cx: &mut Context<'_, Self>) {
        let Some(widget) = self.dock.widget_mut(id) else {
            return;
        };
        widget.scope = scope;
        self.apply_scope(id, cx);
        self.changed(cx);
    }

    /// Makes the instance `id` show what its scope says.
    fn apply_scope(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let Some((kind, scope)) = self.dock.widget(id).map(|w| (w.kind, w.scope.clone())) else {
            return;
        };
        if let Scope::Pinned { patch } = scope {
            self.follow(patch);
        }
        match kind {
            Kind::Patches | Kind::Handoffs => {}
            Kind::PatchPage => self.sync_pane(cx),
            Kind::Rail => {
                let (pin, repo) = match scope {
                    Scope::Selected => (None, None),
                    Scope::All { repo } => (Some(None), repo),
                    Scope::Pinned { patch } => (Some(Some(patch)), None),
                };
                let settings = self
                    .dock
                    .widget(id)
                    .map(|widget| settings::read(&widget.settings))
                    .unwrap_or_default();
                let rail = self.rail_of(id, cx);
                rail.update(cx, |rail, cx| {
                    rail.set_pin(pin, cx);
                    rail.set_repo(repo, cx);
                    rail.set_settings(settings, cx);
                });
            }
        }
    }

    /// The card of the rail instance `id`: the first has the shell's own.
    pub(crate) fn rail_of(&mut self, id: &str, cx: &mut Context<'_, Self>) -> Entity<AskRail> {
        if id == Kind::Rail.name() {
            return self.rail.clone();
        }
        if let Some(rail) = self.dock.rails.get(id) {
            return rail.clone();
        }
        let store = self.store.clone();
        let answering = self.rail.read(cx).answering();
        let rail = cx.new(|cx| AskRail::with_answering(store, answering, id, cx));
        self.hear_rail(&rail, cx);
        self.dock.rails.insert(id.to_string(), rail.clone());
        rail
    }

    /// View → Reset layout.
    pub(crate) fn reset_layout(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.dock.notice = None;
        self.dock.in_the_way = false;
        self.install(layout::default_layout(), window, cx);
        self.changed(cx);
    }

    /// The layout changed: redraw, and write it once it rests.
    pub(crate) fn changed(&mut self, cx: &mut Context<'_, Self>) {
        cx.notify();
        if self.dock.path.is_none() {
            return;
        }
        self.dock.save = Some(cx.spawn(async move |shell, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = shell.update(cx, |shell, cx| shell.save_now(cx));
        }));
    }

    /// Writes the layout out at once.
    pub(crate) fn save_now(&mut self, cx: &App) {
        self.dock.save = None;
        if self.dock.in_the_way {
            return;
        }
        let Some(path) = &self.dock.path else {
            return;
        };
        let dock = self.dock.area.read(cx).dump(cx);
        if let Some(page) = self.dock.widgets.iter().find(|w| w.kind == Kind::PatchPage) {
            let page = page.id.clone();
            layout::settle_places(&mut self.dock.widgets, &dock, &page);
        }
        let layout = Layout {
            widgets: self.dock.widgets.clone(),
            dock,
            tree: self.store.read(cx).tree.clone(),
        };
        if let Err(error) = layout::write(path, &layout) {
            tracing::warn!(%error, "the layout was not saved");
        }
    }

    /// The window closed: a change still resting is written now.
    pub(crate) fn save_pending(&mut self, cx: &App) {
        if self.dock.save.is_some() {
            self.save_now(cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn notice(&self) -> Option<&str> {
        self.dock.notice.as_deref()
    }

    /// What the panel of instance `id` draws.
    pub(crate) fn widget(
        &mut self,
        id: &str,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = tokens(cx);
        let Some(widget) = self.dock.widget(id).cloned() else {
            return div().into_any_element();
        };
        let (ground, content) = match widget.kind {
            Kind::Handoffs => (theme.bg_panel, self.handoff_list(id, &theme, cx)),
            Kind::Patches => (
                theme.bg_panel,
                self.patch_list(id, &widget.scope, &theme, cx),
            ),
            Kind::PatchPage => {
                let main = self.dock.main_page().is_some_and(|main| main.id == id);
                let page = if main {
                    self.page(&theme, cx)
                } else {
                    self.other_page(id, &theme, cx)
                };
                (theme.bg_ground, page)
            }
            Kind::Rail => (theme.bg_panel, self.rail_of(id, cx).into_any_element()),
        };
        div()
            .size_full()
            .bg(ground)
            .child(content)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use crate::store::Heard;
    use std::path::Path;
    use std::sync::mpsc;

    use gpui::{Bounds, Entity, TestAppContext, VisualTestContext};
    use pb_proto::{Method, PatchSummary};

    use super::*;
    use crate::menus::{ContinuePatch, MenuState, menu_state, menus};
    use crate::store::tests::patch;

    type Cx<'a> = &'a mut VisualTestContext;

    fn open<'a>(
        cx: &'a mut TestAppContext,
        path: Option<&Path>,
        patches: Vec<PatchSummary>,
    ) -> (Entity<Shell>, Cx<'a>) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            crate::shell::bind_keys(cx);
        });
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(patches));
        let path = path.map(Path::to_path_buf);
        let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, path));
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        (shell, cx)
    }

    fn bounds(cx: Cx<'_>, id: &'static str) -> Option<Bounds<Pixels>> {
        cx.run_until_parked();
        cx.debug_bounds(id)
    }

    fn drawn(cx: Cx<'_>, id: &'static str) -> Bounds<Pixels> {
        bounds(cx, id).unwrap_or_else(|| panic!("{id} is drawn"))
    }

    fn assert_default(cx: Cx<'_>) {
        let list = drawn(cx, "widget-patches");
        let page = drawn(cx, "widget-patch-page");
        let rail = drawn(cx, "widget-rail");
        assert!(list.right() <= page.left(), "{list:?} {page:?}");
        assert!(page.right() <= rail.left(), "{page:?} {rail:?}");
    }

    fn do_in(
        shell: &Entity<Shell>,
        cx: Cx<'_>,
        act: impl FnOnce(&mut Shell, &mut Window, &mut Context<'_, Shell>),
    ) {
        cx.update(|window, cx| shell.update(cx, |shell, cx| act(shell, window, cx)));
        cx.run_until_parked();
    }

    fn saved(path: &Path) -> serde_json::Value {
        let text = std::fs::read_to_string(path).expect("a saved layout");
        serde_json::from_str(&text).expect("json")
    }

    fn saved_widget(path: &Path, id: &str) -> serde_json::Value {
        saved(path)["widgets"]
            .as_array()
            .and_then(|all| all.iter().find(|w| w["id"] == id))
            .cloned()
            .unwrap_or_else(|| panic!("no widget {id} in the file"))
    }

    fn folder() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("layout.json");
        (dir, path)
    }

    fn patches() -> Vec<PatchSummary> {
        vec![patch(1, "running"), patch(2, "running")]
    }

    fn pick(shell: &Entity<Shell>, cx: Cx<'_>, n: u8) {
        let id = patch(n, "running").id;
        do_in(shell, cx, |shell, _, cx| shell.pick(id, cx));
    }

    fn shown(shell: &Entity<Shell>, cx: Cx<'_>, id: &str) -> Option<PatchId> {
        cx.update(|_, cx| shell.read(cx).widget_patch(id, cx))
    }

    #[gpui::test]
    fn the_default_layout_puts_patches_left_the_patch_page_centre_and_the_rail_right(
        cx: &mut TestAppContext,
    ) {
        let (_shell, cx) = open(cx, None, patches());

        assert_default(cx);
    }

    #[gpui::test]
    fn a_moved_widget_comes_back_after_a_restart(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let (shell, first) = open(cx, Some(&path), patches());
        do_in(&shell, first, |shell, window, cx| {
            shell.move_widget("patches", Place::Bottom, window, cx);
            shell.save_now(cx);
        });

        let (_shell, cx) = open(cx, Some(&path), patches());

        let list = drawn(cx, "widget-patches");
        let page = drawn(cx, "widget-patch-page");
        assert!(page.bottom() <= list.top(), "{page:?} {list:?}");
        assert_eq!(saved_widget(&path, "patches")["place"], "bottom");
    }

    #[gpui::test]
    fn the_patch_page_can_be_docked_like_any_widget(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());

        do_in(&shell, cx, |shell, window, cx| {
            shell.move_widget("patch-page", Place::Right, window, cx);
        });

        let page = drawn(cx, "widget-patch-page");
        let rail = drawn(cx, "widget-rail");
        let list = drawn(cx, "widget-patches");
        assert!(rail.right() <= page.left(), "{rail:?} {page:?}");
        assert!(list.right() <= rail.left(), "{list:?} {rail:?}");
    }

    #[gpui::test]
    fn hiding_a_widget_from_the_view_menu_hides_it_and_saves(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let (shell, cx) = open(cx, Some(&path), patches());

        cx.dispatch_action(crate::menus::ToggleRail);

        assert_eq!(bounds(cx, "widget-rail"), None);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        assert_eq!(saved_widget(&path, "rail")["hidden"], true);
        cx.dispatch_action(crate::menus::ToggleRail);
        assert!(drawn(cx, "widget-rail").left() >= drawn(cx, "widget-patch-page").right());
        assert!(cx.update(|_, cx| shell.read(cx).widgets().iter().all(|w| !w.hidden)));
    }

    #[gpui::test]
    fn reset_layout_restores_the_default(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let (shell, cx) = open(cx, Some(&path), patches());
        do_in(&shell, cx, |shell, window, cx| {
            shell.move_widget("patches", Place::Right, window, cx);
            shell.toggle_kind(Kind::Rail, window, cx);
            shell.add_widget(Kind::Patches, window, cx);
        });

        cx.dispatch_action(crate::menus::ResetLayout);

        assert_default(cx);
        assert_eq!(bounds(cx, "widget-patches-2"), None);
        do_in(&shell, cx, |shell, _, cx| shell.save_now(cx));
        assert_eq!(saved(&path)["widgets"].as_array().map(Vec::len), Some(4));
    }

    #[gpui::test]
    fn an_unreadable_layout_starts_the_default_keeps_a_backup_and_says_so(cx: &mut TestAppContext) {
        let (dir, path) = folder();
        std::fs::write(&path, "{nope").expect("write");

        let (shell, cx) = open(cx, Some(&path), patches());

        assert_default(cx);
        let kept = std::fs::read_to_string(dir.path().join("layout.json.bak")).expect("a backup");
        assert_eq!(kept, "{nope");
        let notice = cx.update(|_, cx| shell.read(cx).notice().map(str::to_string));
        assert_eq!(
            notice.as_deref(),
            Some("Your layout couldn't be read; reset to default")
        );
        drawn(cx, "notice");
    }

    #[gpui::test]
    fn a_widget_the_saved_layout_doesnt_know_opens_in_its_default_place(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let mut older = crate::layout::default_layout();
        older.widgets.retain(|widget| widget.kind != Kind::Rail);
        crate::layout::write(&path, &older).expect("write");
        let mut file = saved(&path);
        file["kinds"] = serde_json::json!(["patches", "patch-page"]);
        std::fs::write(&path, file.to_string()).expect("write");

        let (shell, cx) = open(cx, Some(&path), patches());

        assert_default(cx);
        assert!(cx.update(|_, cx| shell.read(cx).notice().is_none()));
    }

    #[gpui::test]
    fn a_second_instance_of_a_widget_keeps_its_own_settings(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let (shell, cx) = open(cx, Some(&path), patches());
        let scope = Scope::All {
            repo: Some("/repos/one".into()),
        };

        do_in(&shell, cx, |shell, window, cx| {
            let id = shell.add_widget(Kind::Patches, window, cx);
            shell.set_scope(&id, scope.clone(), cx);
            shell.save_now(cx);
        });

        let (again, cx) = open(cx, Some(&path), patches());
        let scopes = cx.update(|_, cx| {
            let widgets = again.read(cx).widgets();
            widgets
                .iter()
                .filter(|w| w.kind == Kind::Patches)
                .map(|w| (w.id.clone(), w.scope.clone()))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            scopes,
            [
                ("patches".to_string(), Scope::All { repo: None }),
                ("patches-2".to_string(), scope),
            ]
        );
        drawn(cx, "widget-patches-2");
    }

    #[gpui::test]
    fn a_widget_scoped_to_the_selected_patch_follows_the_selection(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());

        do_in(&shell, cx, |shell, _, cx| {
            shell.set_scope("rail", Scope::Selected, cx)
        });
        pick(&shell, cx, 1);
        assert_eq!(shown(&shell, cx, "rail"), Some(patch(1, "running").id));
        pick(&shell, cx, 2);

        assert_eq!(shown(&shell, cx, "rail"), Some(patch(2, "running").id));
        assert_eq!(
            shown(&shell, cx, "patch-page"),
            Some(patch(2, "running").id)
        );
    }

    #[gpui::test]
    fn a_widget_pinned_to_a_patch_keeps_it_when_the_selection_moves(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        let one = patch(1, "running").id;
        pick(&shell, cx, 1);
        do_in(&shell, cx, |shell, _, cx| {
            shell.set_scope("rail", Scope::Pinned { patch: one }, cx);
        });

        pick(&shell, cx, 2);

        assert_eq!(shown(&shell, cx, "rail"), Some(one));
        let facts = cx.update(|_, cx| {
            let rail = shell.read(cx).rail.clone();
            rail.read(cx).patch_facts(cx)
        });
        assert_eq!(facts.map(|facts| facts.branch), Some("pb/1".to_string()));
        assert_eq!(
            shown(&shell, cx, "patch-page"),
            Some(patch(2, "running").id)
        );
    }

    #[gpui::test]
    fn a_patch_menu_item_is_disabled_without_an_open_patch(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        let names = [
            "Continue",
            "Follow up…",
            "Pause",
            "Resume",
            "Interrupt",
            "Rerun…",
            "Go to step…",
            "Close…",
            "Copy branch",
            "Copy path",
        ];
        let disabled = |state: &MenuState| {
            let menus = menus(state);
            let menu = menus
                .into_iter()
                .find(|m| m.name == "Patch")
                .expect("Patch");
            menu.items
                .into_iter()
                .filter_map(|item| match item {
                    gpui::MenuItem::Action { name, disabled, .. } => {
                        Some((name.to_string(), disabled))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let state = cx.update(|_, cx| menu_state(shell.read(cx).store.read(cx)));

        let expected: Vec<_> = names.iter().map(|n| (n.to_string(), true)).collect();
        assert_eq!(disabled(&state), expected);
        pick(&shell, cx, 1);
        let state = cx.update(|_, cx| menu_state(shell.read(cx).store.read(cx)));
        let enabled: Vec<_> = disabled(&state)
            .into_iter()
            .filter(|(_, off)| !off)
            .map(|(name, _)| name)
            .collect();
        assert_eq!(enabled, ["Pause", "Close…", "Copy branch", "Copy path"]);
    }

    #[gpui::test]
    fn the_patch_menu_continue_sends_patch_continue(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, vec![patch(1, "finished")]);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        pick(&shell, cx, 1);

        cx.dispatch_action(ContinuePatch);
        cx.run_until_parked();

        let sent: Vec<Method> = sent.try_iter().collect();
        let [Method::PatchContinue(params)] = sent.as_slice() else {
            panic!("one patch.continue: {sent:?}");
        };
        assert_eq!(params.patch, patch(1, "finished").id);
        assert!(!params.text.is_empty());
    }

    #[gpui::test]
    fn a_widget_dragged_by_its_title_docks_where_it_is_dropped(cx: &mut TestAppContext) {
        let (_shell, cx) = open(cx, None, patches());
        let list = drawn(cx, "widget-patches");
        let page = drawn(cx, "widget-patch-page");
        // The title sits above the panel's content.
        let title = gpui::point(list.left() + gpui::px(20.), list.top() - gpui::px(15.));
        let bottom = gpui::point(page.center().x, page.bottom() - gpui::px(20.));

        let none = gpui::Modifiers::none();
        cx.simulate_mouse_down(title, gpui::MouseButton::Left, none);
        cx.simulate_mouse_move(
            title + gpui::point(gpui::px(40.), gpui::px(0.)),
            gpui::MouseButton::Left,
            none,
        );
        cx.simulate_mouse_move(bottom, gpui::MouseButton::Left, none);
        cx.simulate_mouse_up(bottom, gpui::MouseButton::Left, none);

        let page = drawn(cx, "widget-patch-page");
        let list = drawn(cx, "widget-patches");
        assert!(page.bottom() <= list.top(), "{page:?} {list:?}");
    }

    #[gpui::test]
    fn a_removed_widget_stays_removed_until_reset(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let (shell, cx) = open(cx, Some(&path), patches());
        do_in(&shell, cx, |shell, window, cx| {
            shell.remove_widget("rail", window, cx);
            shell.save_now(cx);
        });

        let (again, cx) = open(cx, Some(&path), patches());
        assert_eq!(bounds(cx, "widget-rail"), None);

        do_in(&again, cx, |shell, window, cx| {
            shell.reset_layout(window, cx)
        });
        assert_default(cx);
    }

    #[gpui::test]
    fn a_patch_page_pinned_beside_the_windows_own_shows_both(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        let one = patch(1, "running").id;
        do_in(&shell, cx, |shell, window, cx| {
            let id = shell.add_widget(Kind::PatchPage, window, cx);
            shell.set_scope(&id, Scope::Pinned { patch: one }, cx);
            shell.move_widget(&id, Place::Bottom, window, cx);
        });

        pick(&shell, cx, 2);

        assert_eq!(shown(&shell, cx, "patch-page-2"), Some(one));
        let main = drawn(cx, "widget-patch-page");
        assert!(main.bottom() <= drawn(cx, "widget-patch-page-2").top());
    }

    /// A shell with the finished patch 1 open and its menu calls read.
    fn with_commands<'a>(
        cx: &'a mut TestAppContext,
    ) -> (Entity<Shell>, mpsc::Receiver<Method>, Cx<'a>) {
        let (shell, cx) = open(cx, None, vec![patch(1, "finished")]);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        pick(&shell, cx, 1);
        (shell, sent, cx)
    }

    #[gpui::test]
    fn follow_up_sends_what_was_typed(cx: &mut TestAppContext) {
        let (_shell, sent, cx) = with_commands(cx);

        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(acts(&sent).count(), 0, "nothing typed, nothing sent");
        cx.simulate_input("add a test");
        cx.simulate_keystrokes("enter");

        let sent: Vec<Method> = acts(&sent).collect();
        let [Method::PatchFollowUp(params)] = sent.as_slice() else {
            panic!("one patch.follow_up: {sent:?}");
        };
        assert_eq!(params.text, "add a test");
        assert_eq!(bounds(cx, "sheet"), None);
    }

    #[gpui::test]
    fn follow_up_sends_the_picked_workflow(cx: &mut TestAppContext) {
        let source = pb_proto::WorkflowSource {
            text: "name = \"ship\"".to_string(),
            path: "/work/patchbay/.patchbay/workflows/ship.toml".to_string(),
        };
        let mut ship = pb_proto::WorkflowEntry::new("ship", source.clone());
        ship.name = Some("Ship it".to_string());
        // A finished patch is followed up on its own, or through its `next` ask.
        for through_ask in [false, true] {
            let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
            let answers = answers_of(&shell, cx);
            let (commands, sent) = mpsc::channel();
            do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
            pick(&shell, cx, 1);
            if through_ask {
                let next = crate::store::tests::ask(1, 1, "next");
                say(&tell, Heard::Asks(vec![next]), cx);
            }

            cx.dispatch_action(crate::menus::FollowUpPatch);
            cx.run_until_parked();
            let repo = patch(1, "finished").repo;
            let listed = sent
                .try_iter()
                .any(|call| matches!(&call, Method::WorkflowList { repo: of } if *of == repo));
            assert!(listed, "the repo's workflows are asked for");
            let workflows = Heard::Workflows {
                repo,
                result: Ok(vec![ship.clone()]),
            };
            say(&tell, workflows, cx);
            drawn(cx, "sheet-driver-session");
            cx.simulate_input("add a test");
            let at = drawn(cx, "sheet-driver-ship").center();
            cx.simulate_click(at, gpui::Modifiers::none());
            cx.run_until_parked();
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();

            if through_ask {
                let answer = answers.try_recv().expect("the follow-up went out");
                assert_eq!(
                    answer.action,
                    Some(pb_proto::AnswerAction::FollowUp {
                        workflow: Some(source.clone())
                    })
                );
                assert_eq!(answer.text.as_deref(), Some("add a test"));
            } else {
                let calls: Vec<Method> = sent.try_iter().collect();
                let [Method::PatchFollowUp(call)] = calls.as_slice() else {
                    panic!("one patch.follow_up: {calls:?}");
                };
                assert_eq!(call.workflow, Some(source.clone()));
                assert_eq!(call.text, "add a test");
            }
        }
    }

    #[gpui::test]
    fn escape_leaves_the_dialog_without_a_call(cx: &mut TestAppContext) {
        let (_shell, sent, cx) = with_commands(cx);

        cx.dispatch_action(crate::menus::ClosePatch);
        drawn(cx, "sheet");
        cx.simulate_keystrokes("escape");

        assert_eq!(bounds(cx, "sheet"), None);
        assert_eq!(sent.try_iter().count(), 0);
    }

    #[gpui::test]
    fn a_close_that_would_lose_work_asks_before_deleting_anyway(cx: &mut TestAppContext) {
        let (shell, sent, cx) = with_commands(cx);
        cx.dispatch_action(crate::menus::ClosePatch);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        let first: Vec<Method> = sent.try_iter().collect();
        assert!(matches!(first.as_slice(), [Method::PatchClose(close)] if !close.confirm));

        let call = Method::PatchClose(pb_proto::PatchClose {
            patch: patch(1, "finished").id,
            resolution: pb_proto::Resolution::Done,
            cleanup: pb_proto::Cleanup::Delete,
            confirm: false,
        });
        do_in(&shell, cx, |shell, window, cx| {
            shell.show_refusal(&call, "2 files changed".into(), true, window, cx);
        });
        cx.simulate_keystrokes("enter");
        assert_eq!(sent.try_iter().count(), 0, "⏎ alone deletes nothing");
        cx.simulate_keystrokes("cmd-enter");

        let again: Vec<Method> = sent.try_iter().collect();
        assert!(
            matches!(again.as_slice(), [Method::PatchClose(close)] if close.confirm),
            "{again:?}"
        );
    }

    #[gpui::test]
    fn the_only_patch_page_moved_to_a_side_goes_back_to_the_centre(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        do_in(&shell, cx, |shell, window, cx| {
            shell.move_widget("patch-page", Place::Right, window, cx);
        });

        do_in(&shell, cx, |shell, window, cx| {
            shell.move_widget("patch-page", Place::Centre, window, cx);
        });

        let page = drawn(cx, "widget-patch-page");
        let rail = drawn(cx, "widget-rail");
        assert!(page.right() <= rail.left(), "{page:?} {rail:?}");
    }

    #[gpui::test]
    fn the_menu_works_after_home_with_the_rail_hidden(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        cx.dispatch_action(crate::menus::ToggleRail);
        assert_eq!(bounds(cx, "widget-rail"), None);

        cx.simulate_keystrokes("cmd-left");
        cx.run_until_parked();
        cx.simulate_keystrokes("down");
        cx.run_until_parked();

        let pick = cx.update(|_, cx| shell.read(cx).store.read(cx).pick);
        assert_eq!(pick, Some(patch(1, "running").id), "↓ picks a patch");
        cx.simulate_keystrokes("cmd-left");
        cx.dispatch_action(crate::menus::ToggleRail);
        drawn(cx, "widget-rail");
    }

    #[gpui::test]
    fn the_menu_works_after_a_reset_that_drops_the_focused_rail(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        do_in(&shell, cx, |shell, window, cx| {
            let id = shell.add_widget(Kind::Rail, window, cx);
            let rail = shell.rail_of(&id, cx);
            rail.update(cx, |rail, cx| rail.focus_card(window, cx));
        });
        cx.dispatch_action(crate::menus::ResetLayout);
        assert_eq!(bounds(cx, "widget-rail-2"), None);

        cx.dispatch_action(crate::menus::ToggleRail);

        assert_eq!(bounds(cx, "widget-rail"), None);
    }

    #[gpui::test]
    fn a_review_opens_in_front_when_the_patch_page_is_behind_a_tab(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        pick(&shell, cx, 1);
        do_in(&shell, cx, |shell, window, cx| {
            shell.move_widget("rail", Place::Centre, window, cx);
        });
        assert_eq!(bounds(cx, "widget-patch-page"), None, "behind the rail");

        let rail = cx.update(|_, cx| shell.read(cx).rail.clone());
        let run = serde_json::from_value(serde_json::json!("p1/impl#1")).expect("a run key");
        let one = patch(1, "running").id;
        cx.update(|_, cx| {
            rail.update(cx, |_, cx| {
                cx.emit(crate::rail::RailEvent::Review(one, run));
            });
        });
        cx.run_until_parked();

        assert!(cx.update(|_, cx| shell.read(cx).review.is_some()));
        drawn(cx, "widget-patch-page");
    }

    #[gpui::test]
    fn a_dock_with_every_widget_removed_comes_back_and_takes_new_ones(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let (shell, first) = open(cx, Some(&path), patches());
        do_in(&shell, first, |shell, window, cx| {
            for id in ["patch-page", "patches", "rail"] {
                shell.remove_widget(id, window, cx);
            }
            shell.save_now(cx);
        });

        let (again, cx) = open(cx, Some(&path), patches());
        assert!(cx.update(|_, cx| again.read(cx).notice().is_none()));
        assert_eq!(bounds(cx, "widget-rail"), None);
        cx.dispatch_action(crate::menus::TogglePatches);
        drawn(cx, "widget-patches");
        cx.dispatch_action(crate::menus::ToggleRail);

        assert!(drawn(cx, "widget-patches").right() <= drawn(cx, "widget-rail").left());
    }

    #[gpui::test]
    fn a_removed_patch_page_opens_again_between_the_others(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        do_in(&shell, cx, |shell, window, cx| {
            shell.remove_widget("patch-page", window, cx);
        });

        cx.dispatch_action(crate::menus::TogglePatchPage);

        assert_default(cx);
    }

    #[gpui::test]
    fn every_widget_hidden_comes_back_in_place_after_a_restart(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let (shell, first) = open(cx, Some(&path), patches());
        do_in(&shell, first, |shell, window, cx| {
            for kind in Kind::ALL {
                shell.toggle_kind(kind, window, cx);
            }
            shell.save_now(cx);
        });

        let (_again, cx) = open(cx, Some(&path), patches());
        assert_eq!(bounds(cx, "widget-patches"), None);
        assert_eq!(bounds(cx, "widget-patch-page"), None);
        cx.dispatch_action(crate::menus::ToggleRail);
        cx.dispatch_action(crate::menus::TogglePatches);
        cx.dispatch_action(crate::menus::TogglePatchPage);

        assert_default(cx);
    }

    #[gpui::test]
    fn a_widget_moved_into_a_hidden_patch_pages_tabs_is_drawn(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        cx.dispatch_action(crate::menus::TogglePatchPage);

        do_in(&shell, cx, |shell, window, cx| {
            shell.move_widget("patches", Place::Centre, window, cx);
        });

        drawn(cx, "widget-patches");
        cx.dispatch_action(crate::menus::TogglePatchPage);
        let either = bounds(cx, "widget-patches").or(bounds(cx, "widget-patch-page"));
        assert!(either.is_some());
    }

    #[gpui::test]
    fn continue_picked_twice_goes_on_once(cx: &mut TestAppContext) {
        let (shell, sent, cx) = with_commands(cx);
        let (answer, answers) = mpsc::channel();
        do_in(&shell, cx, |shell, _, cx| {
            shell.answers = Some(answer);
            shell.store.update(cx, |store, cx| {
                store.hear(Heard::Asks(vec![crate::store::tests::ask(1, 1, "next")]));
                cx.notify();
            });
        });

        cx.dispatch_action(ContinuePatch);
        cx.run_until_parked();
        cx.dispatch_action(ContinuePatch);
        cx.run_until_parked();

        assert_eq!(answers.try_iter().count(), 1, "the ask is answered");
        let sent: Vec<Method> = sent.try_iter().collect();
        assert!(sent.is_empty(), "a second go on: {sent:?}");
    }

    #[gpui::test]
    fn a_menu_answer_refused_with_the_rail_hidden_is_said(cx: &mut TestAppContext) {
        let (shell, _sent, cx) = with_commands(cx);
        let next = crate::store::tests::ask(1, 1, "next");
        let id = next.id;
        do_in(&shell, cx, |shell, window, cx| {
            shell.toggle_kind(Kind::Rail, window, cx);
            shell.store.update(cx, |store, cx| {
                store.hear(Heard::Asks(vec![next]));
                cx.notify();
            });
        });
        cx.dispatch_action(ContinuePatch);
        cx.run_until_parked();

        do_in(&shell, cx, |shell, _, cx| {
            shell.store.update(cx, |store, cx| {
                store.hear(Heard::Answered {
                    ask: id,
                    result: Err(crate::store::Refusal {
                        why: "a live run refuses a next answer".into(),
                        unfinished: false,
                    }),
                });
                cx.notify();
            });
        });

        let notice = cx.update(|_, cx| shell.read(cx).notice().map(str::to_string));
        let rail = bounds(cx, "widget-rail");
        assert!(
            notice.is_some_and(|text| text.contains("a live run refuses")) || rail.is_some(),
            "the refusal shows nowhere"
        );
    }

    #[gpui::test]
    fn the_ask_keys_reach_the_only_rail_left(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        let (answer, answers) = mpsc::channel();
        do_in(&shell, cx, |shell, window, cx| {
            shell.answers = Some(answer);
            shell.add_widget(Kind::Rail, window, cx);
            shell.remove_widget("rail", window, cx);
            shell.store.update(cx, |store, cx| {
                store.hear(Heard::Asks(vec![crate::store::tests::ask(
                    1,
                    1,
                    "permission",
                )]));
                cx.notify();
            });
        });
        pick(&shell, cx, 1);
        drawn(cx, "widget-rail-2");

        cx.simulate_keystrokes("d");
        cx.run_until_parked();

        assert_eq!(answers.try_iter().count(), 1);
    }

    #[gpui::test]
    fn the_layout_saved_is_the_one_shown_when_the_window_closes(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let (shell, cx) = open(cx, Some(&path), patches());
        do_in(&shell, cx, |shell, window, cx| {
            shell.move_widget("patches", Place::Bottom, window, cx);
        });
        drop(shell);

        cx.update(|window, _| window.remove_window());
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();

        assert_eq!(saved_widget(&path, "patches")["place"], "bottom");
    }

    /// Any run of moves, hides, adds and removes: every shown instance has one
    /// leaf in the file, and the file reads back as it was written.
    #[gpui::test]
    fn any_sequence_of_changes_reads_back_the_same(cx: &mut TestAppContext) {
        for seed in 1..=12 {
            change_at_random(cx, seed);
        }
    }

    fn change_at_random(cx: &mut TestAppContext, seed: usize) {
        // A small generator: the same changes on every run.
        let mut state = seed * 7919;
        let mut next = |below: usize| {
            state = (state * 1_103_515_245 + 12_345) % (1 << 31);
            (state >> 8) % below
        };
        let (_dir, path) = folder();
        let (shell, cx) = open(cx, Some(&path), patches());
        for _ in 0..25 {
            let (act, at) = (next(6), next(64));
            do_in(&shell, cx, |shell, window, cx| {
                let kind = Kind::ALL[at % 3];
                let place = [Place::Left, Place::Right, Place::Bottom, Place::Centre][at % 4];
                let id = match shell.dock.widgets.len() {
                    0 => String::new(),
                    n => shell.dock.widgets[at % n].id.clone(),
                };
                match act {
                    0 => drop(shell.add_widget(kind, window, cx)),
                    1 => shell.remove_widget(&id, window, cx),
                    2 => shell.toggle_kind(kind, window, cx),
                    _ => shell.move_widget(&id, place, window, cx),
                }
            });
        }
        do_in(&shell, cx, |shell, _, cx| shell.save_now(cx));

        let read = crate::layout::read(&path);

        assert_eq!(read.notice, None);
        let widgets = cx.update(|_, cx| shell.read(cx).widgets().to_vec());
        assert_eq!(read.layout.widgets, widgets, "seed {seed}");
        let text = saved(&path)["dock"].to_string();
        for widget in &widgets {
            let leaf = serde_json::json!({ "id": widget.id }).to_string();
            assert_eq!(
                text.matches(&leaf).count(),
                1,
                "seed {seed}: {} in {text}",
                widget.id
            );
        }
        let dock = cx.update(|_, cx| shell.read(cx).dock.area.read(cx).dump(cx));
        assert_eq!(read.layout.dock.center, dock.center, "seed {seed}");
    }

    #[gpui::test]
    fn the_ask_keys_reach_the_rail_with_no_focus_in_it(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        let (answer, answers) = mpsc::channel();
        do_in(&shell, cx, |shell, _, cx| {
            shell.answers = Some(answer);
            shell.store.update(cx, |store, cx| {
                store.hear(Heard::Asks(vec![crate::store::tests::ask(
                    1,
                    1,
                    "permission",
                )]));
                cx.notify();
            });
        });
        pick(&shell, cx, 1);

        cx.simulate_keystrokes("d");
        cx.run_until_parked();

        assert_eq!(answers.try_iter().count(), 1);
    }

    #[gpui::test]
    fn a_rerun_whose_ask_was_answered_meanwhile_is_not_lost_silently(cx: &mut TestAppContext) {
        let (shell, sent, cx) = with_commands(cx);
        let hear = |shell: &mut Shell, asks, cx: &mut Context<'_, Shell>| {
            shell.store.update(cx, |store, cx| {
                store.hear(Heard::Asks(asks));
                cx.notify();
            });
        };
        do_in(&shell, cx, |shell, _, cx| {
            hear(shell, vec![crate::store::tests::ask(1, 1, "next")], cx);
        });
        cx.dispatch_action(crate::menus::RerunPatch);
        drawn(cx, "sheet");
        cx.simulate_input("try the other way");
        do_in(&shell, cx, |shell, _, cx| hear(shell, Vec::new(), cx));

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        assert_eq!(sent.try_iter().count(), 0);
        let said = cx.update(|_, cx| shell.read(cx).notice().is_some());
        assert!(
            said || bounds(cx, "sheet").is_some(),
            "the note is gone and nothing says the rerun did not happen"
        );
    }

    #[gpui::test]
    fn widgets_pinned_to_a_patch_that_closes_and_leaves_keep_drawing(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let one = patch(1, "running").id;
        let (shell, first) = open(cx, Some(&path), patches());
        do_in(&shell, first, |shell, _, cx| {
            shell.set_scope("rail", Scope::Pinned { patch: one }, cx);
            shell.set_scope("patch-page", Scope::Pinned { patch: one }, cx);
            shell.save_now(cx);
        });

        for left in [
            vec![patch(1, "closed"), patch(2, "running")],
            vec![patch(2, "running")],
            Vec::new(),
        ] {
            let (again, cx) = open(cx, Some(&path), left);
            assert_default(cx);
            assert_eq!(shown(&again, cx, "rail"), Some(one));
            assert_eq!(shown(&again, cx, "patch-page"), Some(one));
        }
    }

    /// `open`, with the link's end of the channel kept, so the daemon can speak.
    fn open_told<'a>(
        cx: &'a mut TestAppContext,
        path: Option<&Path>,
        patches: Vec<PatchSummary>,
    ) -> (Entity<Shell>, mpsc::Sender<Heard>, Cx<'a>) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            crate::shell::bind_keys(cx);
        });
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(patches));
        let path = path.map(Path::to_path_buf);
        let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, path));
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        (shell, tell, cx)
    }

    /// The daemon says `item`, and the shell hears it.
    fn say(tell: &mpsc::Sender<Heard>, item: Heard, cx: Cx<'_>) {
        let _ = tell.send(item);
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
    }

    fn permission(n: u8, of: u8) -> pb_proto::AskView {
        crate::store::tests::ask(n, of, "permission")
    }

    /// The calls that act on a patch: all but the reads a dialog makes.
    fn acts(sent: &mpsc::Receiver<Method>) -> impl Iterator<Item = Method> {
        sent.try_iter()
            .filter(|call| !matches!(call, Method::WorkflowList { .. }))
    }

    fn answers_of(shell: &Entity<Shell>, cx: Cx<'_>) -> mpsc::Receiver<pb_proto::AskAnswer> {
        let (answer, answers) = mpsc::channel();
        do_in(shell, cx, |shell, _, _| shell.answers = Some(answer));
        answers
    }

    /// Brings the instance `id` to the front of its tabs.
    fn to_front(shell: &Entity<Shell>, cx: Cx<'_>, id: &str) {
        do_in(shell, cx, |shell, window, cx| {
            let panel = shell.dock.panel_id(id).expect("a panel");
            shell.dock.area.update(cx, |area, cx| {
                area.select_panel(panel, window, cx);
            });
        });
    }

    fn unfinished_close() -> Heard {
        Heard::CommandRefused {
            call: Box::new(Method::PatchClose(pb_proto::PatchClose {
                patch: patch(1, "finished").id,
                resolution: pb_proto::Resolution::Done,
                cleanup: pb_proto::Cleanup::Delete,
                confirm: false,
            })),
            why: crate::store::Refusal {
                why: "2 files changed".into(),
                unfinished: true,
            },
        }
    }

    #[gpui::test]
    fn enter_never_answers_an_ask_on_a_rail_behind_a_tab(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        do_in(&shell, cx, |shell, window, cx| {
            shell.move_widget("rail", Place::Centre, window, cx);
        });
        to_front(&shell, cx, "patch-page");
        assert_eq!(bounds(cx, "widget-rail"), None, "behind the page");
        say(&tell, Heard::Asks(vec![permission(1, 1)]), cx);

        cx.simulate_keystrokes("enter d");
        cx.run_until_parked();

        assert_eq!(answers.try_iter().count(), 0);
    }

    #[gpui::test]
    fn the_ask_keys_go_to_the_rail_in_front(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        do_in(&shell, cx, |shell, window, cx| {
            shell.move_widget("rail", Place::Centre, window, cx);
            let id = shell.add_widget(Kind::Rail, window, cx);
            let two = patch(2, "running").id;
            shell.set_scope(&id, Scope::Pinned { patch: two }, cx);
        });
        to_front(&shell, cx, "patch-page");
        say(
            &tell,
            Heard::Asks(vec![permission(1, 1), permission(2, 2)]),
            cx,
        );

        cx.simulate_keystrokes("d");
        cx.run_until_parked();

        let answered: Vec<_> = answers.try_iter().map(|answer| answer.ask).collect();
        assert_eq!(answered, [permission(2, 2).id]);
    }

    #[gpui::test]
    fn the_queue_stays_closed_while_a_dialog_is_open(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        say(&tell, Heard::Asks(vec![permission(1, 1)]), cx);
        cx.dispatch_action(crate::menus::About);
        drawn(cx, "sheet");

        cx.simulate_keystrokes("cmd-k");
        cx.run_until_parked();
        assert!(cx.update(|_, cx| shell.read(cx).layer.is_none()));
        cx.simulate_keystrokes("enter");

        assert_eq!(answers.try_iter().count(), 0);
        assert_eq!(bounds(cx, "sheet"), None, "⏎ was the dialog's");
    }

    #[gpui::test]
    fn a_dialog_opened_over_the_queue_closes_it(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        say(&tell, Heard::Asks(vec![permission(1, 1)]), cx);
        cx.simulate_keystrokes("cmd-k");
        cx.run_until_parked();
        assert!(cx.update(|_, cx| shell.read(cx).layer.is_some()));

        cx.dispatch_action(crate::menus::About);
        drawn(cx, "sheet");
        assert!(cx.update(|_, cx| shell.read(cx).layer.is_none()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.simulate_keystrokes("down");

        let pick = cx.update(|_, cx| shell.read(cx).store.read(cx).pick);
        assert_eq!(pick, Some(patch(1, "running").id), "the shell has the keys");
    }

    #[gpui::test]
    fn a_dialog_keeps_its_keys_from_the_apps_shortcuts(cx: &mut TestAppContext) {
        let (_shell, _tell, cx) = open_told(cx, None, patches());
        for keys in ["cmd-left", "cmd-shift-e"] {
            cx.dispatch_action(crate::menus::About);
            drawn(cx, "sheet");

            cx.simulate_keystrokes(keys);
            cx.dispatch_action(crate::menus::ToggleRail);
            cx.simulate_keystrokes("escape");

            assert_eq!(bounds(cx, "sheet"), None, "Esc after {keys}");
        }
    }

    #[gpui::test]
    fn a_refused_delete_waits_for_the_open_dialog(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        pick(&shell, cx, 1);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_input("half a tho");

        say(&tell, unfinished_close(), cx);
        cx.simulate_input("ught");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        let first: Vec<Method> = acts(&sent).collect();
        let [Method::PatchFollowUp(params)] = first.as_slice() else {
            panic!("the follow-up: {first:?}");
        };
        assert_eq!(params.text, "half a thought");
        drawn(cx, "sheet");
        cx.simulate_keystrokes("enter");
        assert_eq!(acts(&sent).count(), 0, "⏎ deletes nothing");
        cx.simulate_keystrokes("cmd-enter");
        let last: Vec<Method> = acts(&sent).collect();
        assert!(matches!(last.as_slice(), [Method::PatchClose(close)] if close.confirm));
    }

    #[gpui::test]
    fn a_refused_delete_waits_for_the_ask_queue(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        cx.simulate_keystrokes("cmd-k");

        say(&tell, unfinished_close(), cx);
        assert!(cx.update(|_, cx| shell.read(cx).layer.is_some()));
        assert_eq!(bounds(cx, "sheet"), None);
        cx.simulate_keystrokes("cmd-k");

        drawn(cx, "sheet");
    }

    #[gpui::test]
    fn a_removed_rail_lets_go_of_a_closed_asks_draft(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        say(&tell, Heard::Asks(vec![permission(1, 1)]), cx);
        type_in(&shell, cx, "rail");

        do_in(&shell, cx, |shell, window, cx| {
            shell.remove_widget("rail", window, cx);
        });
        assert_eq!(draft(&shell, cx, 1, 1), "no", "the ask is still open");
        say(&tell, Heard::Asks(Vec::new()), cx);

        assert_eq!(draft(&shell, cx, 1, 1), "");
    }

    #[gpui::test]
    fn a_reset_lets_go_of_the_dropped_rails_draft(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        pick(&shell, cx, 1);
        do_in(&shell, cx, |shell, window, cx| {
            let id = shell.add_widget(Kind::Rail, window, cx);
            let two = patch(2, "running").id;
            shell.set_scope(&id, Scope::Pinned { patch: two }, cx);
        });
        let both = vec![permission(1, 1), permission(2, 2)];
        say(&tell, Heard::Asks(both), cx);
        type_in(&shell, cx, "rail-2");

        cx.dispatch_action(crate::menus::ResetLayout);
        cx.run_until_parked();
        say(&tell, Heard::Asks(vec![permission(1, 1)]), cx);

        assert_eq!(draft(&shell, cx, 2, 2), "");
    }

    fn type_in(shell: &Entity<Shell>, cx: Cx<'_>, rail: &str) {
        do_in(shell, cx, |shell, window, cx| {
            let rail = shell.rail_of(rail, cx);
            rail.update(cx, |rail, cx| rail.focus_draft(window, cx));
        });
        cx.simulate_keystrokes("n o");
        cx.run_until_parked();
    }

    fn draft(shell: &Entity<Shell>, cx: Cx<'_>, n: u8, of: u8) -> String {
        cx.update(|_, cx| {
            let answering = shell.read(cx).rail.read(cx).answering();
            answering.read(cx).draft(permission(n, of).id)
        })
    }

    #[gpui::test]
    fn a_menu_answer_refused_after_its_ask_closed_is_said(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let _answers = answers_of(&shell, cx);
        let next = crate::store::tests::ask(1, 1, "next");
        let id = next.id;
        cx.dispatch_action(crate::menus::ToggleRail);
        say(&tell, Heard::Asks(vec![next]), cx);
        pick(&shell, cx, 1);
        cx.dispatch_action(ContinuePatch);
        cx.run_until_parked();

        say(&tell, Heard::Asks(Vec::new()), cx);
        let why = crate::store::Refusal {
            why: "already answered".into(),
            unfinished: false,
        };
        let refused = Heard::Answered {
            ask: id,
            result: Err(why),
        };
        say(&tell, refused, cx);

        let notice = cx.update(|_, cx| shell.read(cx).notice().map(str::to_string));
        assert_eq!(notice.as_deref(), Some("already answered"));
    }

    #[gpui::test]
    fn a_refusal_its_rail_shows_is_not_said_twice(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let _answers = answers_of(&shell, cx);
        let next = crate::store::tests::ask(1, 1, "next");
        let id = next.id;
        say(&tell, Heard::Asks(vec![next]), cx);
        pick(&shell, cx, 1);
        cx.dispatch_action(ContinuePatch);
        cx.run_until_parked();

        let why = crate::store::Refusal {
            why: "a live run refuses".into(),
            unfinished: false,
        };
        let refused = Heard::Answered {
            ask: id,
            result: Err(why),
        };
        say(&tell, refused, cx);

        assert!(cx.update(|_, cx| shell.read(cx).notice().is_none()));
        let rail = cx.update(|_, cx| shell.read(cx).rail.read(cx).said(cx));
        assert_eq!(rail.as_deref(), Some("a live run refuses"));
    }

    #[gpui::test]
    fn a_follow_up_typed_while_its_ask_was_answered_stays_in_the_dialog(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let answers = answers_of(&shell, cx);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        let next = crate::store::tests::ask(1, 1, "next");
        say(&tell, Heard::Asks(vec![next]), cx);
        pick(&shell, cx, 1);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_input("add a test");
        cx.dispatch_action(ContinuePatch);
        cx.run_until_parked();
        assert_eq!(answers.try_iter().count(), 1);

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        assert_eq!(answers.try_iter().count(), 0);
        assert_eq!(acts(&sent).count(), 0, "nothing on top of the answer");
        drawn(cx, "sheet");
    }

    #[gpui::test]
    fn a_layout_that_cant_be_kept_aside_is_never_written_over(cx: &mut TestAppContext) {
        let (dir, path) = folder();
        std::fs::write(&path, "{nope").expect("write");
        // A folder with something in it, where the backup goes.
        std::fs::create_dir_all(dir.path().join("layout.json.bak/x")).expect("a folder");

        let (shell, cx) = open(cx, Some(&path), patches());
        do_in(&shell, cx, |shell, window, cx| {
            shell.move_widget("patches", Place::Bottom, window, cx);
            shell.save_now(cx);
        });

        let kept = || std::fs::read_to_string(&path).expect("the file");
        assert_eq!(kept(), "{nope");
        let notice = cx.update(|_, cx| shell.read(cx).notice().map(str::to_string));
        assert!(
            notice
                .as_deref()
                .is_some_and(|text| text.contains("won't be saved")),
            "{notice:?}"
        );
        // Reset layout is the person's word that the old file can go.
        cx.dispatch_action(crate::menus::ResetLayout);
        cx.run_until_parked();
        do_in(&shell, cx, |shell, _, cx| shell.save_now(cx));
        assert_ne!(kept(), "{nope");
    }

    #[gpui::test]
    fn a_patch_page_opened_again_gets_the_most_room(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        do_in(&shell, cx, |shell, window, cx| {
            shell.remove_widget("patch-page", window, cx);
        });

        cx.dispatch_action(crate::menus::TogglePatchPage);

        let page = drawn(cx, "widget-patch-page").size.width;
        assert!(page > drawn(cx, "widget-patches").size.width);
        assert!(page > drawn(cx, "widget-rail").size.width);
    }

    #[gpui::test]
    fn a_new_widget_leaves_the_other_tabs_as_they_were(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        do_in(&shell, cx, |shell, window, cx| {
            for id in ["patches", "rail"] {
                shell.move_widget(id, Place::Centre, window, cx);
            }
        });
        to_front(&shell, cx, "patch-page");
        drawn(cx, "widget-patch-page");

        do_in(&shell, cx, |shell, window, cx| {
            shell.add_widget(Kind::Patches, window, cx);
        });

        drawn(cx, "widget-patches-2");
        drawn(cx, "widget-patch-page");
    }

    #[gpui::test]
    fn a_review_shows_the_hidden_page_and_leaves_the_others(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        let one = patch(1, "running").id;
        pick(&shell, cx, 1);
        cx.dispatch_action(crate::menus::TogglePatchPage);
        do_in(&shell, cx, |shell, window, cx| {
            let id = shell.add_widget(Kind::PatchPage, window, cx);
            shell.set_scope(&id, Scope::Pinned { patch: one }, cx);
            shell.move_widget(&id, Place::Bottom, window, cx);
        });
        assert_eq!(bounds(cx, "widget-patch-page"), None);

        let rail = cx.update(|_, cx| shell.read(cx).rail.clone());
        let run = serde_json::from_value(serde_json::json!("p1/impl#1")).expect("a run key");
        cx.update(|_, cx| {
            rail.update(cx, |_, cx| {
                cx.emit(crate::rail::RailEvent::Review(one, run));
            });
        });
        cx.run_until_parked();

        drawn(cx, "widget-patch-page");
        drawn(cx, "widget-patch-page-2");
    }

    /// Any run of changes, tabs brought forward included: the keys go by what is
    /// drawn, the patch page can always be shown, and the menu keeps working.
    #[gpui::test]
    fn what_counts_as_in_front_is_what_is_drawn(cx: &mut TestAppContext) {
        for seed in 1..=20 {
            fronts_at_random(cx, seed);
        }
    }

    fn fronts_at_random(cx: &mut TestAppContext, seed: usize) {
        let mut state = seed * 6007;
        let mut next = |below: usize| {
            state = (state * 1_103_515_245 + 12_345) % (1 << 31);
            (state >> 8) % below
        };
        let (shell, cx) = open(cx, None, patches());
        for turn in 0..20 {
            let (act, at) = (next(8), next(64));
            do_in(&shell, cx, |shell, window, cx| {
                let kind = Kind::ALL[at % 3];
                let place = [Place::Left, Place::Right, Place::Bottom, Place::Centre][at % 4];
                let Some(widget) = shell.dock.widgets.get(at % shell.dock.widgets.len().max(1))
                else {
                    shell.add_widget(kind, window, cx);
                    return;
                };
                let id = widget.id.clone();
                match act {
                    0 if shell.dock.widgets.len() < 6 => {
                        shell.add_widget(kind, window, cx);
                    }
                    1 => shell.remove_widget(&id, window, cx),
                    2 => shell.toggle_kind(kind, window, cx),
                    3 | 4 => shell.bring_forward(&id, window, cx),
                    _ => shell.move_widget(&id, place, window, cx),
                }
            });
            let widgets = cx.update(|_, cx| shell.read(cx).widgets().to_vec());
            for widget in &widgets {
                let name: &'static str = Box::leak(format!("widget-{}", widget.id).into());
                let front = cx.update(|_, cx| shell.read(cx).dock.in_front(&widget.id, cx));
                assert_eq!(
                    front,
                    bounds(cx, name).is_some(),
                    "seed {seed}, turn {turn}: {}",
                    widget.id
                );
            }
        }
        // Every patch page gone, the menu brings one back where it can be seen.
        do_in(&shell, cx, |shell, window, cx| {
            let pages: Vec<String> = shell
                .dock
                .widgets
                .iter()
                .filter(|widget| widget.kind == Kind::PatchPage)
                .map(|widget| widget.id.clone())
                .collect();
            for id in pages {
                shell.remove_widget(&id, window, cx);
            }
        });
        cx.dispatch_action(crate::menus::TogglePatchPage);
        let page = drawn(cx, "widget-patch-page").size;
        assert!(page.width > px(100.0), "seed {seed}: {page:?}");
        assert!(page.height > px(50.0), "seed {seed}: {page:?}");
    }

    #[gpui::test]
    fn answering_from_the_second_rails_draft_keeps_the_keys_there(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        do_in(&shell, cx, |shell, window, cx| {
            let id = shell.add_widget(Kind::Rail, window, cx);
            let two = patch(2, "running").id;
            shell.set_scope(&id, Scope::Pinned { patch: two }, cx);
        });
        pick(&shell, cx, 1);
        say(
            &tell,
            Heard::Asks(vec![permission(1, 1), permission(2, 2), permission(3, 2)]),
            cx,
        );
        type_in(&shell, cx, "rail-2");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let first: Vec<_> = answers.try_iter().map(|answer| answer.ask).collect();
        assert_eq!(first, [permission(2, 2).id]);

        cx.simulate_keystrokes("escape d");
        cx.run_until_parked();

        let then: Vec<_> = answers.try_iter().map(|answer| answer.ask).collect();
        assert_eq!(then, [permission(3, 2).id]);
    }

    #[gpui::test]
    fn two_refused_deletes_are_asked_one_after_the_other(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        let _ = tell.send(unfinished_close());
        say(&tell, unfinished_close(), cx);

        for _ in 0..2 {
            drawn(cx, "sheet");
            cx.simulate_keystrokes("cmd-enter");
            cx.run_until_parked();
            assert_eq!(sent.try_iter().count(), 1);
        }

        assert_eq!(bounds(cx, "sheet"), None);
    }

    #[gpui::test]
    fn no_ask_is_answered_from_behind_a_dialog(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        say(&tell, Heard::Asks(vec![permission(1, 1)]), cx);
        say(&tell, unfinished_close(), cx);
        drawn(cx, "sheet");

        cx.simulate_keystrokes("d a enter tab 1");
        cx.run_until_parked();

        assert_eq!(answers.try_iter().count(), 0);
        drawn(cx, "sheet");
    }

    #[gpui::test]
    fn keys_typed_in_a_draft_whose_ask_closes_answer_no_other_ask(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        say(
            &tell,
            Heard::Asks(vec![permission(1, 1), permission(3, 1)]),
            cx,
        );
        type_in(&shell, cx, "rail");

        say(&tell, Heard::Asks(vec![permission(3, 1)]), cx);
        cx.simulate_keystrokes("t space d o space i t");
        cx.run_until_parked();

        assert_eq!(answers.try_iter().count(), 0);
    }

    #[gpui::test]
    fn a_note_typed_as_its_patch_leaves_answers_no_other_patchs_ask(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        let two = permission(2, 2);
        say(&tell, Heard::Asks(vec![permission(1, 1), two.clone()]), cx);
        pick(&shell, cx, 1);
        type_in(&shell, cx, "rail");

        say(&tell, Heard::Patches(vec![patch(2, "running")]), cx);
        say(&tell, Heard::Asks(vec![two]), cx);
        cx.simulate_input("t yet");
        cx.simulate_keystrokes("enter d");
        cx.run_until_parked();

        assert_eq!(answers.try_iter().count(), 0);
        assert_eq!(draft(&shell, cx, 2, 2), "", "meant for the other patch");
    }

    #[gpui::test]
    fn a_follow_up_typed_while_its_ask_is_answered_elsewhere_stays(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "needs-you")]);
        let answers = answers_of(&shell, cx);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        say(
            &tell,
            Heard::Asks(vec![crate::store::tests::ask(1, 1, "next")]),
            cx,
        );
        pick(&shell, cx, 1);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_input("add a test");

        say(&tell, Heard::Patches(vec![patch(1, "running")]), cx);
        say(&tell, Heard::Asks(Vec::new()), cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        assert_eq!(answers.try_iter().count(), 0);
        assert_eq!(acts(&sent).count(), 0, "the daemon would refuse it");
        drawn(cx, "sheet");
    }

    #[gpui::test]
    fn a_refused_follow_up_is_there_the_next_time(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        pick(&shell, cx, 1);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_input("add a test");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let call = acts(&sent).next().expect("the follow-up went out");

        let refused = Heard::CommandRefused {
            call: Box::new(call.clone()),
            why: crate::store::Refusal {
                why: "patch-1 is running".into(),
                unfinished: false,
            },
        };
        say(&tell, refused, cx);

        let notice = cx.update(|_, cx| shell.read(cx).dock.notice.clone());
        assert_eq!(
            notice.as_deref(),
            Some("patch-1 is running. Follow up… still has your text.")
        );
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(acts(&sent).next(), Some(call));
    }

    #[gpui::test]
    fn qa_a_refused_follow_up_keeps_the_picked_workflow(cx: &mut TestAppContext) {
        let source = pb_proto::WorkflowSource {
            text: "name = \"ship\"".to_string(),
            path: "/work/patchbay/.patchbay/workflows/ship.toml".to_string(),
        };
        let ship = pb_proto::WorkflowEntry::new("ship", source);
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        pick(&shell, cx, 1);
        let listed = || Heard::Workflows {
            repo: patch(1, "finished").repo,
            result: Ok(vec![ship.clone()]),
        };
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        say(&tell, listed(), cx);
        let at = drawn(cx, "sheet-driver-ship").center();
        cx.simulate_click(at, gpui::Modifiers::none());
        cx.simulate_input("add a test");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let call = acts(&sent).next().expect("the follow-up went out");

        let refused = Heard::CommandRefused {
            call: Box::new(call.clone()),
            why: crate::store::Refusal {
                why: "patch-1 is running".into(),
                unfinished: false,
            },
        };
        say(&tell, refused, cx);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        say(&tell, listed(), cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        assert_eq!(acts(&sent).next(), Some(call));
    }

    #[gpui::test]
    fn a_refused_delete_names_its_patch_and_what_is_lost(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);

        say(&tell, unfinished_close(), cx);

        let (title, body) = cx.update(|_, cx| {
            let sheet = shell.read(cx).sheet.clone().expect("a dialog");
            let sheet = sheet.read(cx);
            (sheet.title.clone(), sheet.body.clone())
        });
        assert_eq!(title, "patch-1 has unfinished work");
        assert_eq!(
            body.as_deref(),
            Some("Deleting the workdir loses that work for good.")
        );
    }

    #[gpui::test]
    fn the_edit_menu_copies_from_and_pastes_into_a_draft(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        say(&tell, Heard::Asks(vec![permission(1, 1)]), cx);
        type_in(&shell, cx, "rail");

        cx.dispatch_action(gpui_component::input::Copy);
        cx.dispatch_action(gpui_component::input::Paste);
        cx.run_until_parked();

        assert_eq!(draft(&shell, cx, 1, 1), "nono");
    }

    #[gpui::test]
    fn after_a_note_empties_the_rail_the_next_ask_takes_its_keys(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        say(&tell, Heard::Asks(vec![permission(1, 1)]), cx);
        cx.simulate_keystrokes("tab n o enter");
        cx.run_until_parked();
        assert_eq!(answers.try_iter().count(), 1, "the note went out");

        say(&tell, Heard::Asks(Vec::new()), cx);
        say(&tell, Heard::Asks(vec![permission(2, 1)]), cx);
        cx.simulate_keystrokes("d");
        cx.run_until_parked();

        let answered: Vec<_> = answers.try_iter().map(|answer| answer.ask).collect();
        assert_eq!(answered, [permission(2, 1).id]);
    }

    #[gpui::test]
    fn a_note_typed_as_another_answer_is_refused_stays_with_its_ask(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        say(
            &tell,
            Heard::Asks(vec![permission(1, 1), permission(2, 2)]),
            cx,
        );
        cx.simulate_keystrokes("d");
        cx.run_until_parked();
        assert_eq!(answers.try_iter().count(), 1);
        type_in(&shell, cx, "rail");

        let refusal = crate::store::Refusal {
            why: "the hook is gone".into(),
            unfinished: false,
        };
        let refused = Heard::Answered {
            ask: permission(1, 1).id,
            result: Err(refusal),
        };
        say(&tell, refused, cx);
        cx.simulate_keystrokes("t enter");
        cx.run_until_parked();

        let to_first = answers
            .try_iter()
            .filter(|answer| answer.ask == permission(1, 1).id)
            .count();
        assert_eq!(to_first, 0, "the note was for the second ask");
        assert_eq!(draft(&shell, cx, 1, 1), "");
    }

    #[gpui::test]
    fn a_follow_up_to_a_finished_patch_without_an_ask_is_sent(cx: &mut TestAppContext) {
        let (shell, _tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        pick(&shell, cx, 1);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_input("add a test");

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        let sent: Vec<_> = acts(&sent).collect();
        assert!(
            matches!(&sent[..], [Method::PatchFollowUp(call)] if call.text == "add a test"),
            "{sent:?}"
        );
    }

    #[gpui::test]
    fn the_rail_moves_with_the_pick_while_the_old_patch_is_listed(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        do_in(&shell, cx, |shell, _, cx| {
            shell.set_scope("rail", Scope::Selected, cx)
        });
        say(
            &tell,
            Heard::Asks(vec![permission(1, 1), permission(2, 2)]),
            cx,
        );
        pick(&shell, cx, 1);
        type_in(&shell, cx, "rail");

        pick(&shell, cx, 2);

        let (at, notice) = cx.update(|_, cx| {
            let rail = shell.read(cx).rail.read(cx);
            (rail.shown(cx), rail.notice())
        });
        assert_eq!((at, notice), (Some(permission(2, 2).id), None));
        assert_eq!(draft(&shell, cx, 1, 1), "no");
    }

    #[gpui::test]
    fn a_click_that_sends_the_note_leaves_the_keys_alive(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        say(&tell, Heard::Asks(vec![permission(1, 1)]), cx);
        type_in(&shell, cx, "rail");
        let deny = drawn(cx, "ask-key-Deny");
        cx.simulate_click(deny.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(answers.try_iter().count(), 1, "the note went out");

        say(&tell, Heard::Asks(Vec::new()), cx);
        say(&tell, Heard::Asks(vec![permission(2, 1)]), cx);
        cx.simulate_keystrokes("d");
        cx.run_until_parked();

        let answered: Vec<_> = answers.try_iter().map(|answer| answer.ask).collect();
        assert_eq!(answered, [permission(2, 1).id]);
    }

    #[gpui::test]
    fn a_menu_answer_sent_from_the_draft_box_leaves_the_keys_alive(cx: &mut TestAppContext) {
        for dialog in [false, true] {
            let (shell, tell, cx) = open_told(cx, None, patches());
            let answers = answers_of(&shell, cx);
            pick(&shell, cx, 1);
            let next = crate::store::tests::ask(1, 1, "next");
            say(&tell, Heard::Asks(vec![next]), cx);
            type_in(&shell, cx, "rail");
            if dialog {
                cx.dispatch_action(crate::menus::FollowUpPatch);
                cx.run_until_parked();
                cx.simulate_input("add a test");
                cx.simulate_keystrokes("enter");
            } else {
                cx.dispatch_action(crate::menus::ContinuePatch);
            }
            cx.run_until_parked();
            assert_eq!(answers.try_iter().count(), 1, "the menu's answer went out");

            say(&tell, Heard::Asks(Vec::new()), cx);
            say(&tell, Heard::Asks(vec![permission(2, 1)]), cx);
            cx.simulate_keystrokes("d");
            cx.run_until_parked();

            let answered: Vec<_> = answers.try_iter().map(|answer| answer.ask).collect();
            assert_eq!(answered, [permission(2, 1).id], "dialog: {dialog}");
        }
    }

    #[gpui::test]
    fn a_kept_follow_up_goes_on_where_the_text_ends(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        pick(&shell, cx, 1);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_input("add a test");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let call = acts(&sent).next().expect("the follow-up went out");
        let refused = Heard::CommandRefused {
            call: Box::new(call),
            why: crate::store::Refusal {
                why: "patch-1 is running".into(),
                unfinished: false,
            },
        };
        say(&tell, refused, cx);

        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_input(" too");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        let sent: Vec<_> = acts(&sent).collect();
        assert!(
            matches!(&sent[..], [Method::PatchFollowUp(call)] if call.text == "add a test too"),
            "{sent:?}"
        );
    }

    #[gpui::test]
    fn picking_the_patch_of_a_waiting_refused_delete_does_not_arm_the_delete(
        cx: &mut TestAppContext,
    ) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        do_in(&shell, cx, |shell, _, cx| {
            shell.set_scope("rail", Scope::Selected, cx)
        });
        let answers = answers_of(&shell, cx);
        let next = crate::store::tests::ask(1, 1, "next");
        say(&tell, Heard::Asks(vec![next.clone(), permission(2, 2)]), cx);
        cx.simulate_keystrokes("c 3 enter");
        cx.run_until_parked();
        assert_eq!(answers.try_iter().count(), 1, "the delete went out");
        type_in(&shell, cx, "rail");
        let refused = Heard::Answered {
            ask: next.id,
            result: Err(crate::store::Refusal {
                why: "the workdir has unfinished work".into(),
                unfinished: true,
            }),
        };
        say(&tell, refused, cx);

        pick(&shell, cx, 1);
        cx.simulate_keystrokes("t enter");
        cx.run_until_parked();

        let sent: Vec<_> = answers.try_iter().collect();
        assert!(sent.iter().all(|answer| !answer.confirm), "{sent:?}");
        assert_eq!(draft(&shell, cx, 2, 2), "no");
    }

    fn refused_answer(ask: &pb_proto::AskView, why: &str, unfinished: bool) -> Heard {
        Heard::Answered {
            ask: ask.id,
            result: Err(crate::store::Refusal {
                why: why.into(),
                unfinished,
            }),
        }
    }

    fn focus_rail(shell: &Entity<Shell>, cx: Cx<'_>, id: &str) {
        do_in(shell, cx, |shell, window, cx| {
            let rail = shell.rail_of(id, cx);
            rail.update(cx, |rail, cx| rail.focus_card(window, cx));
        });
    }

    #[gpui::test]
    fn a_refused_delete_is_armed_only_on_the_rail_that_sent_it(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        do_in(&shell, cx, |shell, window, cx| {
            shell.add_widget(Kind::Rail, window, cx);
        });
        let next = crate::store::tests::ask(1, 1, "next");
        say(&tell, Heard::Asks(vec![next.clone()]), cx);
        focus_rail(&shell, cx, "rail");
        cx.simulate_keystrokes("c 3 enter");
        cx.run_until_parked();
        assert_eq!(answers.try_iter().count(), 1, "the delete went out");
        say(&tell, refused_answer(&next, "unfinished work", true), cx);
        cx.simulate_keystrokes("escape escape");

        focus_rail(&shell, cx, "rail-2");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let confirmed = answers.try_iter().filter(|sent| sent.confirm).count();
        assert_eq!(confirmed, 0, "the other rail deletes nothing");

        focus_rail(&shell, cx, "rail");
        cx.simulate_keystrokes("c 3 enter");
        cx.run_until_parked();
        say(&tell, refused_answer(&next, "unfinished work", true), cx);
        cx.simulate_keystrokes("enter");
        let confirmed = answers.try_iter().filter(|sent| sent.confirm).count();
        assert_eq!(confirmed, 1, "the rail that sent it still confirms");
    }

    #[gpui::test]
    fn a_rail_added_after_a_declined_delete_is_not_armed(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        let add = |shell: &mut Shell, window: &mut Window, cx: &mut Context<'_, Shell>| {
            shell.add_widget(Kind::Rail, window, cx);
        };
        do_in(&shell, cx, add);
        let next = crate::store::tests::ask(1, 1, "next");
        say(&tell, Heard::Asks(vec![next.clone()]), cx);
        focus_rail(&shell, cx, "rail-2");
        cx.simulate_keystrokes("c 3 enter");
        cx.run_until_parked();
        say(&tell, refused_answer(&next, "unfinished work", true), cx);
        cx.simulate_keystrokes("escape escape");
        do_in(&shell, cx, |shell, window, cx| {
            shell.remove_widget("rail-2", window, cx);
        });

        do_in(&shell, cx, add);
        focus_rail(&shell, cx, "rail-2");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        let confirmed = answers.try_iter().filter(|sent| sent.confirm).count();
        assert_eq!(confirmed, 0);
    }

    #[gpui::test]
    fn a_rerun_from_the_draft_box_leaves_the_keys_alive(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        pick(&shell, cx, 1);
        let next = crate::store::tests::ask(1, 1, "next");
        say(&tell, Heard::Asks(vec![next]), cx);
        type_in(&shell, cx, "rail");
        cx.dispatch_action(crate::menus::RerunPatch);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(answers.try_iter().count(), 1, "the rerun went out");

        say(&tell, Heard::Asks(vec![permission(2, 1)]), cx);
        cx.simulate_keystrokes("d");
        cx.run_until_parked();

        let answered: Vec<_> = answers.try_iter().map(|answer| answer.ask).collect();
        assert_eq!(answered, [permission(2, 1).id]);
    }

    #[gpui::test]
    fn a_refused_delete_that_waited_is_not_armed_by_a_menu_answer(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        let one = crate::store::tests::ask(1, 1, "next");
        let two = crate::store::tests::ask(2, 2, "next");
        do_in(&shell, cx, |shell, _, cx| {
            shell.set_scope("rail", Scope::All { repo: None }, cx);
        });
        pick(&shell, cx, 2);
        say(&tell, Heard::Asks(vec![one.clone(), two]), cx);
        focus_rail(&shell, cx, "rail");
        cx.simulate_keystrokes("c 3 enter");
        cx.run_until_parked();
        assert_eq!(answers.try_iter().count(), 1, "the delete went out");
        type_in(&shell, cx, "rail");
        say(&tell, refused_answer(&one, "unfinished work", true), cx);
        cx.dispatch_action(ContinuePatch);
        cx.run_until_parked();
        assert_eq!(answers.try_iter().count(), 1, "the menu's answer went out");

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        let confirmed = answers.try_iter().filter(|sent| sent.confirm).count();
        assert_eq!(confirmed, 0);
    }

    #[gpui::test]
    fn escape_on_the_reopened_follow_up_keeps_its_text(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        pick(&shell, cx, 1);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_input("add a test");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let call = acts(&sent).next().expect("the follow-up went out");
        let refused = Heard::CommandRefused {
            call: Box::new(call.clone()),
            why: crate::store::Refusal {
                why: "patch-1 is running".into(),
                unfinished: false,
            },
        };
        say(&tell, refused, cx);

        for keys in ["escape", "enter"] {
            cx.dispatch_action(crate::menus::FollowUpPatch);
            cx.run_until_parked();
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
        }
        assert_eq!(acts(&sent).collect::<Vec<_>>(), [call]);

        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(acts(&sent).count(), 0, "once sent, the text is gone");
    }

    #[gpui::test]
    fn a_workflow_refused_through_its_ask_is_still_picked(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        pick(&shell, cx, 1);
        let next = crate::store::tests::ask(1, 1, "next");
        say(&tell, Heard::Asks(vec![next.clone()]), cx);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        say(&tell, listing(vec![workflow_entry("ship", None)]), cx);
        click_at(cx, "sheet-driver-ship");
        cx.simulate_input("add a test");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let first = answers.try_recv().expect("the follow-up went out");

        say(&tell, refused_answer(&next, "a live run", false), cx);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        // Before the list is heard the pick can't be sent, nor made a session.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(answers.try_iter().count(), 0);
        say(&tell, listing(vec![workflow_entry("ship", None)]), cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        let again = answers.try_recv().expect("the retry went out");
        assert_eq!((again.action, again.text), (first.action, first.text));
    }

    #[gpui::test]
    fn qa_a_follow_up_resent_from_the_card_is_not_offered_again(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let answers = answers_of(&shell, cx);
        pick(&shell, cx, 1);
        let next = crate::store::tests::ask(1, 1, "next");
        say(&tell, Heard::Asks(vec![next.clone()]), cx);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        say(&tell, listing(vec![workflow_entry("ship", None)]), cx);
        click_at(cx, "sheet-driver-ship");
        cx.simulate_input("add a test");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        answers.try_recv().expect("the follow-up went out");
        say(&tell, refused_answer(&next, "a live run", false), cx);

        // The text is in the card's draft: send it from there.
        focus_rail(&shell, cx, "rail");
        cx.simulate_keystrokes("f enter");
        cx.run_until_parked();
        let resent = answers.try_recv().expect("the card sent it");
        assert_eq!(resent.text.as_deref(), Some("add a test"));
        say(
            &tell,
            Heard::Answered {
                ask: next.id,
                result: Ok(()),
            },
            cx,
        );
        say(&tell, Heard::Asks(Vec::new()), cx);

        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        drawn(cx, "sheet");
        say(&tell, listing(vec![workflow_entry("ship", None)]), cx);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        assert_eq!(acts(&sent).next(), None, "the old follow-up went again");
        assert_eq!(
            answers.try_iter().count(),
            0,
            "the old follow-up went again"
        );
    }

    #[gpui::test]
    fn a_restored_pick_that_could_not_be_listed_says_so(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        pick(&shell, cx, 1);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        say(&tell, listing(vec![workflow_entry("ship", None)]), cx);
        click_at(cx, "sheet-driver-ship");
        cx.simulate_input("add a test");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let call = acts(&sent).next().expect("the follow-up went out");
        let refused = |call| Heard::CommandRefused {
            call: Box::new(call),
            why: crate::store::Refusal {
                why: "patch-1 is running".into(),
                unfinished: false,
            },
        };
        say(&tell, refused(call), cx);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        let repo = patch(1, "finished").repo;
        say(&tell, refused(Method::WorkflowList { repo }), cx);

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        assert_eq!(acts(&sent).count(), 0);
        let said = cx.update(|_, cx| {
            let sheet = shell.read(cx).sheet.clone().expect("the dialog");
            sheet.read(cx).body.clone()
        });
        assert_eq!(
            said.as_deref(),
            Some("ship couldn't be listed. Pick Session, or reopen Follow up….")
        );
    }

    /// Follows up patch 1 through its `next` ask, with `note` in the ask's draft.
    fn follow_up_through_the_ask(
        shell: &Entity<Shell>,
        tell: &mpsc::Sender<Heard>,
        cx: Cx<'_>,
        note: bool,
    ) -> pb_proto::AskView {
        let answers = answers_of(shell, cx);
        pick(shell, cx, 1);
        let next = crate::store::tests::ask(1, 1, "next");
        say(tell, Heard::Asks(vec![next.clone()]), cx);
        if note {
            type_in(shell, cx, "rail");
        }
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_input("add a test");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let sent = answers.try_recv().expect("the follow-up went out");
        assert_eq!(sent.text.as_deref(), Some("add a test"));
        next
    }

    #[gpui::test]
    fn a_follow_up_refused_through_its_ask_comes_back_as_the_draft(cx: &mut TestAppContext) {
        for (note, kept) in [(false, "add a test"), (true, "no\nadd a test")] {
            let (shell, tell, cx) = open_told(cx, None, patches());
            let next = follow_up_through_the_ask(&shell, &tell, cx, note);

            say(&tell, refused_answer(&next, "a live run", false), cx);

            assert_eq!(draft(&shell, cx, 1, 1), kept);
        }
    }

    #[gpui::test]
    fn a_follow_up_refused_after_its_ask_closed_can_be_copied(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let next = follow_up_through_the_ask(&shell, &tell, cx, false);
        say(&tell, Heard::Asks(Vec::new()), cx);

        say(&tell, refused_answer(&next, "already answered", false), cx);
        focus_rail(&shell, cx, "rail");
        cx.simulate_keystrokes("cmd-c");

        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("add a test"));
    }

    #[gpui::test]
    fn a_follow_up_refused_twice_is_kept_once(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let next = follow_up_through_the_ask(&shell, &tell, cx, true);
        say(&tell, refused_answer(&next, "a live run", false), cx);
        let next = follow_up_through_the_ask(&shell, &tell, cx, false);

        say(&tell, refused_answer(&next, "a live run", false), cx);

        assert_eq!(draft(&shell, cx, 1, 1), "no\nadd a test");
    }

    #[gpui::test]
    fn a_follow_up_refused_after_its_ask_closed_is_kept_without_a_rail(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        cx.dispatch_action(crate::menus::ToggleRail);
        cx.run_until_parked();
        let next = follow_up_through_the_ask(&shell, &tell, cx, false);
        say(&tell, Heard::Asks(Vec::new()), cx);
        say(&tell, refused_answer(&next, "already answered", false), cx);

        cx.dispatch_action(crate::menus::ToggleRail);
        cx.run_until_parked();
        focus_rail(&shell, cx, "rail");
        cx.simulate_keystrokes("cmd-c");

        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("add a test"));
    }

    #[gpui::test]
    fn a_menu_answer_with_the_focus_in_the_second_rails_draft_keeps_its_keys(
        cx: &mut TestAppContext,
    ) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        do_in(&shell, cx, |shell, window, cx| {
            shell.add_widget(Kind::Rail, window, cx);
        });
        pick(&shell, cx, 1);
        let next = crate::store::tests::ask(1, 1, "next");
        say(&tell, Heard::Asks(vec![next]), cx);
        type_in(&shell, cx, "rail-2");
        cx.dispatch_action(ContinuePatch);
        cx.run_until_parked();
        assert_eq!(answers.try_iter().count(), 1, "Continue went out");

        say(&tell, Heard::Asks(vec![permission(2, 1)]), cx);
        cx.simulate_keystrokes("d");
        cx.run_until_parked();

        let answered: Vec<_> = answers.try_iter().map(|answer| answer.ask).collect();
        assert_eq!(answered, [permission(2, 1).id]);
    }

    #[gpui::test]
    fn a_delete_declined_on_another_rail_is_not_armed_where_it_was_sent(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        do_in(&shell, cx, |shell, window, cx| {
            shell.add_widget(Kind::Rail, window, cx);
        });
        let next = crate::store::tests::ask(1, 1, "next");
        say(&tell, Heard::Asks(vec![next.clone()]), cx);
        focus_rail(&shell, cx, "rail");
        cx.simulate_keystrokes("c 3 enter");
        cx.run_until_parked();
        assert_eq!(answers.try_iter().count(), 1, "the delete went out");
        focus_rail(&shell, cx, "rail-2");
        say(&tell, refused_answer(&next, "unfinished work", true), cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        focus_rail(&shell, cx, "rail");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let confirmed = answers.try_iter().filter(|sent| sent.confirm).count();
        assert_eq!(confirmed, 0);

        cx.simulate_keystrokes("3 enter");
        cx.run_until_parked();
        say(&tell, refused_answer(&next, "unfinished work", true), cx);
        cx.simulate_keystrokes("enter");
        let confirmed = answers.try_iter().filter(|sent| sent.confirm).count();
        assert_eq!(confirmed, 1, "a delete sent again asks again");
    }

    #[gpui::test]
    fn a_refused_follow_up_that_is_part_of_the_note_is_kept(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, patches());
        let answers = answers_of(&shell, cx);
        pick(&shell, cx, 1);
        let next = crate::store::tests::ask(1, 1, "next");
        say(&tell, Heard::Asks(vec![next.clone()]), cx);
        type_in(&shell, cx, "rail");

        // Refused twice, it is there once.
        for _ in 0..2 {
            cx.dispatch_action(crate::menus::FollowUpPatch);
            cx.run_until_parked();
            cx.simulate_input("n");
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert_eq!(answers.try_iter().count(), 1, "the follow-up went out");
            say(&tell, refused_answer(&next, "a live run", false), cx);
            assert_eq!(draft(&shell, cx, 1, 1), "no\nn");
        }
    }

    fn workflow_entry(id: &str, error: Option<&str>) -> pb_proto::WorkflowEntry {
        let source = pb_proto::WorkflowSource {
            text: format!("name = \"{id}\""),
            path: format!("/work/patchbay/.patchbay/workflows/{id}.toml"),
        };
        let mut entry = pb_proto::WorkflowEntry::new(id, source);
        entry.error = error.map(str::to_string);
        entry
    }

    fn listing(entries: Vec<pb_proto::WorkflowEntry>) -> Heard {
        Heard::Workflows {
            repo: patch(1, "finished").repo,
            result: Ok(entries),
        }
    }

    fn click_at(cx: Cx<'_>, id: &'static str) {
        let at = drawn(cx, id).center();
        cx.simulate_click(at, gpui::Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_broken_workflow_is_never_followed_up_with(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open_told(cx, None, vec![patch(1, "finished")]);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        pick(&shell, cx, 1);
        cx.dispatch_action(crate::menus::FollowUpPatch);
        cx.run_until_parked();
        cx.simulate_input("add a test");
        let broken = workflow_entry("broken", Some("step \"qa\" names no harness"));
        say(
            &tell,
            listing(vec![broken, workflow_entry("ship", None)]),
            cx,
        );
        click_at(cx, "sheet-driver-ship");

        // The picked one breaks before ⏎.
        say(
            &tell,
            listing(vec![workflow_entry("ship", Some("gone"))]),
            cx,
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        assert_eq!(acts(&sent).count(), 0, "no session in its place");
        drawn(cx, "sheet");

        click_at(cx, "sheet-driver-session");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let sent: Vec<Method> = acts(&sent).collect();
        assert!(
            matches!(&sent[..], [Method::PatchFollowUp(call)] if call.workflow.is_none()),
            "{sent:?}"
        );
    }
}
