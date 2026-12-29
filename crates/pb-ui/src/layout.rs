//! The widget instances of the dock (D55) and the `layout.json` that keeps them.
//!
//! The library's `DockAreaState` holds the geometry; a leaf of it names its
//! instance by `{"id": …}`. The instances hold what a widget is and shows.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use gpui::{Axis, px};
use gpui_component::dock::{DockAreaState, PanelInfo, PanelState};
use pb_proto::PatchId;
use serde::{Deserialize, Serialize};

use crate::tree::TreeState;

/// The shape of `layout.json` this build writes and reads.
const VERSION: u64 = 1;

/// What is shown when the saved file can't be read.
pub(crate) const UNREADABLE: &str = "Your layout couldn't be read; reset to default";

/// What is shown when the file couldn't be read nor moved aside.
const NOT_KEPT: &str =
    "Your layout couldn't be read or backed up; changes won't be saved until View → Reset layout";

/// The kind of a widget: its dock panel's stable name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Kind {
    Patches,
    PatchPage,
    Rail,
    Handoffs,
}

impl Kind {
    pub(crate) const ALL: [Kind; 4] = [Kind::Patches, Kind::PatchPage, Kind::Rail, Kind::Handoffs];

    /// The panel's name in the dock and the file. Never change one.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Kind::Handoffs => "handoffs",
            Kind::Patches => "patches",
            Kind::PatchPage => "patch-page",
            Kind::Rail => "rail",
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Kind::Handoffs => "Handoffs",
            Kind::Patches => "Patches",
            Kind::PatchPage => "Patch page",
            Kind::Rail => "Asks",
        }
    }

    /// Where a new instance opens.
    pub(crate) fn default_place(self) -> Place {
        match self {
            Kind::Patches => Place::Left,
            Kind::PatchPage => Place::Centre,
            Kind::Rail | Kind::Handoffs => Place::Right,
        }
    }

    fn default_scope(self) -> Scope {
        match self {
            Kind::Patches | Kind::Rail => Scope::All { repo: None },
            Kind::PatchPage | Kind::Handoffs => Scope::Selected,
        }
    }

    /// The width or height an instance takes when it opens beside the rest;
    /// none for one that takes the room left.
    pub(crate) fn size(self) -> Option<f32> {
        match self {
            Kind::Patches => Some(pb_theme::SIZE_PATCH_LIST),
            Kind::PatchPage => None,
            Kind::Rail | Kind::Handoffs => Some(pb_theme::SIZE_ASK_RAIL),
        }
    }
}

/// What a widget instance shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Scope {
    /// The patch picked in the window.
    Selected,
    /// Every patch, or those of one repo.
    All {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
    },
    /// One patch, wherever the pick goes.
    Pinned { patch: PatchId },
}

/// Where an instance sits, seen from the patch page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Place {
    Left,
    Right,
    Bottom,
    Centre,
}

/// One widget instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Widget {
    pub(crate) id: String,
    pub(crate) kind: Kind,
    pub(crate) place: Place,
    pub(crate) scope: Scope,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) hidden: bool,
    /// The kind's own settings; today's kinds have none.
    #[serde(default)]
    pub(crate) settings: serde_json::Value,
}

impl Widget {
    /// A new instance of `kind`, as View → Add widget makes it.
    pub(crate) fn new(id: String, kind: Kind) -> Self {
        Self {
            id,
            kind,
            place: kind.default_place(),
            scope: kind.default_scope(),
            hidden: false,
            settings: serde_json::Value::Null,
        }
    }
}

/// The first instance id of `kind` that none of `widgets` has.
pub(crate) fn free_id(widgets: &[Widget], kind: Kind) -> String {
    let taken = |id: &str| widgets.iter().any(|widget| widget.id == id);
    let mut id = kind.name().to_string();
    let mut n = 1;
    while taken(&id) {
        n += 1;
        id = format!("{}-{n}", kind.name());
    }
    id
}

/// The dock's layout: the instances, and where the library draws them.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Layout {
    pub(crate) widgets: Vec<Widget>,
    pub(crate) dock: DockAreaState,
    /// What the person pinned, ordered and collapsed in the patch tree.
    pub(crate) tree: TreeState,
}

/// What reading `layout.json` gave.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Read {
    pub(crate) layout: Layout,
    /// The line to show when the file couldn't be read.
    pub(crate) notice: Option<String>,
    /// The unreadable file is still in its place: a save would destroy it.
    pub(crate) in_the_way: bool,
}

/// The layout of a first launch, and of View → Reset layout: Patches left of
/// the patch page, Asks over Handoffs right of it.
pub(crate) fn default_layout() -> Layout {
    let widgets: Vec<Widget> = Kind::ALL
        .into_iter()
        .map(|kind| Widget::new(kind.name().to_string(), kind))
        .collect();
    // One split of the centre, not the library's side docks: a panel alone in
    // its dock can't be dragged out of it. A size of zero takes the room left.
    let group = |widget: &Widget| {
        let mut leaf = PanelState::new(widget.kind.name());
        leaf.info = PanelInfo::panel(serde_json::json!({ "id": widget.id }));
        let mut group = PanelState::new("TabPanel");
        group.info = PanelInfo::tabs(0);
        group.add_child(leaf);
        group
    };
    let (right, left): (Vec<&Widget>, Vec<&Widget>) = widgets
        .iter()
        .partition(|widget| widget.kind.default_place() == Place::Right);
    let mut column = PanelState::new("StackPanel");
    column.info = PanelInfo::stack(vec![px(0.0); right.len()], Axis::Vertical);
    for widget in &right {
        column.add_child(group(widget));
    }
    let mut sizes: Vec<_> = left
        .iter()
        .map(|widget| px(widget.kind.size().unwrap_or(0.0)))
        .collect();
    sizes.push(px(pb_theme::SIZE_ASK_RAIL));
    let mut row = PanelState::new("StackPanel");
    row.info = PanelInfo::stack(sizes, Axis::Horizontal);
    for widget in &left {
        row.add_child(group(widget));
    }
    row.add_child(column);
    let dock = DockAreaState {
        center: row,
        ..DockAreaState::default()
    };
    Layout {
        widgets,
        dock,
        tree: TreeState::default(),
    }
}

/// The file's shape.
#[derive(Serialize, Deserialize)]
struct File {
    v: u64,
    /// The kinds the writing build knew: one missing here is new, and opens in
    /// its default place; one listed with no instance was removed.
    kinds: Vec<String>,
    widgets: Vec<serde_json::Value>,
    dock: DockAreaState,
    /// Absent in a file written before the patch tree.
    #[serde(default)]
    tree: TreeState,
}

/// The layout saved at `path`, else the default. A file that can't be read is
/// kept beside it as `.bak`.
pub(crate) fn read(path: &Path) -> Read {
    // The default, with the unreadable file kept beside it.
    let start_over = || {
        let kept = keep(path);
        Read {
            layout: default_layout(),
            notice: Some(if kept { UNREADABLE } else { NOT_KEPT }.to_string()),
            in_the_way: !kept,
        }
    };
    let fine = |layout| Read {
        layout,
        notice: None,
        in_the_way: false,
    };
    let text = match std::fs::read(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return fine(default_layout()),
        Err(error) => {
            tracing::warn!(%error, "the layout did not open");
            return start_over();
        }
    };
    match parse(&text) {
        Ok(layout) => fine(layout),
        Err(why) => {
            tracing::warn!(why, "the layout can't be read");
            start_over()
        }
    }
}

/// Moves an unreadable file aside, so the next save doesn't write over it;
/// whether that worked.
fn keep(path: &Path) -> bool {
    std::fs::rename(path, sibling(path, "bak"))
        .inspect_err(|error| tracing::warn!(%error, "the unreadable layout was not kept"))
        .is_ok()
}

/// `layout.json` → `layout.json.<extension>`.
fn sibling(path: &Path, extension: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(extension);
    PathBuf::from(name)
}

fn parse(text: &[u8]) -> Result<Layout, String> {
    let value: serde_json::Value =
        serde_json::from_slice(text).map_err(|error| error.to_string())?;
    // The version first: another shape need not parse as this one.
    if value.get("v").and_then(serde_json::Value::as_u64) != Some(VERSION) {
        return Err("another version of the layout".to_string());
    }
    let file: File = serde_json::from_value(value).map_err(|error| error.to_string())?;
    let mut widgets: Vec<Widget> = Vec::new();
    for entry in file.widgets {
        let kind = entry.get("kind").cloned().unwrap_or_default();
        // A kind this build doesn't know is dropped, and only it.
        if serde_json::from_value::<Kind>(kind).is_err() {
            continue;
        }
        let widget: Widget = serde_json::from_value(entry).map_err(|error| error.to_string())?;
        if widgets.iter().all(|held| held.id != widget.id) {
            widgets.push(widget);
        }
    }
    for kind in Kind::ALL {
        let new = !file.kinds.iter().any(|known| known == kind.name());
        if new && widgets.iter().all(|widget| widget.kind != kind) {
            widgets.push(Widget::new(free_id(&widgets, kind), kind));
        }
    }
    let mut dock = file.dock;
    let mut seen = HashSet::new();
    dock.center = prune(dock.center, &widgets, &mut seen).unwrap_or_default();
    // Only the centre is ours.
    dock.left_dock = None;
    dock.right_dock = None;
    dock.bottom_dock = None;
    Ok(Layout {
        widgets,
        dock,
        tree: file.tree,
    })
}

/// `state` without the leaves that are no instance of `widgets`, or a second
/// one; `None` when nothing is left of it.
fn prune(
    mut state: PanelState,
    widgets: &[Widget],
    seen: &mut HashSet<String>,
) -> Option<PanelState> {
    if let PanelInfo::Panel(info) = &state.info {
        let id = info.get("id")?.as_str()?;
        let known = widgets
            .iter()
            .any(|widget| widget.id == id && widget.kind.name() == state.panel_name);
        return (known && seen.insert(id.to_string())).then_some(state);
    }
    let children = std::mem::take(&mut state.children);
    let mut kept = Vec::new();
    for (ix, child) in children.into_iter().enumerate() {
        if let Some(child) = prune(child, widgets, seen) {
            kept.push(ix);
            state.add_child(child);
        }
    }
    match &mut state.info {
        PanelInfo::Stack { sizes, .. } => {
            *sizes = kept
                .iter()
                .map(|&ix| sizes.get(ix).copied().unwrap_or_default())
                .collect();
        }
        PanelInfo::Tabs { active_index } => {
            // The tab in front stays there; when it went, the one after it.
            *active_index = kept
                .iter()
                .position(|ix| ix >= active_index)
                .unwrap_or(kept.len().saturating_sub(1));
        }
        PanelInfo::Panel(_) => {}
    }
    (!state.children.is_empty()).then_some(state)
}

/// Writes `layout` to `path`, whole or not at all.
pub(crate) fn write(path: &Path, layout: &Layout) -> std::io::Result<()> {
    let widgets = layout
        .widgets
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<_, _>>()?;
    let file = File {
        v: VERSION,
        kinds: Kind::ALL.map(|kind| kind.name().to_string()).to_vec(),
        widgets,
        dock: layout.dock.clone(),
        tree: layout.tree.clone(),
    };
    let text = serde_json::to_vec_pretty(&file)?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let part = sibling(path, "tmp");
    std::fs::write(&part, text)?;
    std::fs::rename(part, path)
}

/// Where each instance in the dock sits from the patch page `page`: the split
/// that parts the two says. Instances not in the dock, and the page itself,
/// keep their place.
pub(crate) fn settle_places(widgets: &mut [Widget], dock: &DockAreaState, page: &str) {
    let Some(page_path) = path_of(&dock.center, page) else {
        return;
    };
    for widget in widgets.iter_mut().filter(|widget| widget.id != page) {
        let Some(path) = path_of(&dock.center, &widget.id) else {
            continue;
        };
        if let Some(place) = place_from(&dock.center, &path, &page_path) {
            widget.place = place;
        }
    }
}

/// The child indices from `state` down to the leaf of instance `id`.
fn path_of(state: &PanelState, id: &str) -> Option<Vec<usize>> {
    if let PanelInfo::Panel(info) = &state.info {
        return (info.get("id")?.as_str()? == id).then(Vec::new);
    }
    state.children.iter().enumerate().find_map(|(ix, child)| {
        let mut path = path_of(child, id)?;
        path.insert(0, ix);
        Some(path)
    })
}

fn place_from(root: &PanelState, path: &[usize], page: &[usize]) -> Option<Place> {
    let mut node = root;
    for (&ix, &page_ix) in path.iter().zip(page) {
        if ix != page_ix {
            return Some(match node.info.axis() {
                None => Place::Centre,
                Some(Axis::Horizontal) if ix < page_ix => Place::Left,
                Some(Axis::Horizontal) => Place::Right,
                Some(Axis::Vertical) if ix > page_ix => Place::Bottom,
                Some(Axis::Vertical) => Place::Centre,
            });
        }
        node = node.children.get(ix)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(change: impl FnOnce(&mut serde_json::Value)) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("layout.json");
        write(&path, &default_layout()).expect("write");
        let mut file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        change(&mut file);
        std::fs::write(&path, file.to_string()).expect("write");
        (dir, path)
    }

    #[test]
    fn a_written_layout_reads_back_the_same() {
        let (_dir, path) = saved(|_| {});

        let read = read(&path);

        assert_eq!(read.notice, None);
        assert_eq!(read.layout, default_layout());
    }

    #[test]
    fn no_file_is_the_default_and_says_nothing() {
        let dir = tempfile::tempdir().expect("a temp dir");

        let read = read(&dir.path().join("layout.json"));

        assert_eq!(read.notice, None);
        assert_eq!(read.layout, default_layout());
    }

    #[test]
    fn an_older_or_newer_shape_is_kept_aside() {
        for v in [0, 2] {
            let (dir, path) = saved(|file| file["v"] = v.into());

            let read = read(&path);

            assert_eq!(read.notice.as_deref(), Some(UNREADABLE), "v {v}");
            assert!(dir.path().join("layout.json.bak").is_file());
            assert!(!path.exists());
        }
    }

    #[test]
    fn a_kind_this_build_doesnt_know_is_dropped_and_the_rest_stays() {
        let (_dir, path) = saved(|file| {
            let mut tree = file["widgets"][0].clone();
            tree["id"] = "patch-tree".into();
            tree["kind"] = "patch-tree".into();
            file["widgets"].as_array_mut().expect("widgets").push(tree);
            let group = serde_json::json!({
                "panel_name": "TabPanel",
                "info": {"tabs": {"active_index": 0}},
                "children": [{
                    "panel_name": "patch-tree",
                    "info": {"panel": {"id": "patch-tree"}},
                    "children": [],
                }],
            });
            let row = &mut file["dock"]["center"];
            row["children"]
                .as_array_mut()
                .expect("row")
                .insert(0, group);
            row["info"]["stack"]["sizes"]
                .as_array_mut()
                .expect("sizes")
                .insert(0, 100.into());
        });

        let read = read(&path);

        assert_eq!(read.notice, None);
        assert_eq!(read.layout, default_layout());
    }

    #[test]
    fn a_removed_kind_stays_removed() {
        let (_dir, path) = saved(|file| {
            file["widgets"].as_array_mut().expect("widgets").pop();
        });

        let read = read(&path);

        assert_eq!(read.layout.widgets.len(), 3);
        assert!(read.layout.widgets.iter().all(|w| w.kind != Kind::Handoffs));
    }

    #[test]
    fn a_place_is_told_from_the_patch_page() {
        let mut layout = default_layout();

        settle_places(&mut layout.widgets, &layout.dock, "patch-page");

        let places: Vec<Place> = layout.widgets.iter().map(|w| w.place).collect();
        assert_eq!(
            places,
            [Place::Left, Place::Centre, Place::Right, Place::Right]
        );
    }

    #[test]
    fn the_tab_in_front_stays_in_front_when_one_before_it_is_dropped() {
        let (_dir, path) = saved(|file| {
            let tab = |name: &str| {
                serde_json::json!({
                    "panel_name": name,
                    "info": {"panel": {"id": name}},
                    "children": [],
                })
            };
            file["dock"]["center"] = serde_json::json!({
                "panel_name": "TabPanel",
                "info": {"tabs": {"active_index": 1}},
                "children": [tab("patch-tree"), tab("patches"), tab("patch-page"), tab("rail")],
            });
        });

        let read = read(&path);

        assert_eq!(read.notice, None);
        assert_eq!(read.layout.dock.center.children.len(), 3);
        assert_eq!(read.layout.dock.center.info.active_index(), Some(0));
    }

    #[test]
    fn odd_files_are_read_or_kept_aside_never_a_panic() {
        for text in [
            "",
            "null",
            "[]",
            "{}",
            r#"{"v":1}"#,
            r#"{"v":"1"}"#,
            r#"{"v":1,"kinds":[],"widgets":[],"dock":{}}"#,
            r#"{"v":1,"kinds":[],"widgets":[{"kind":"rail"}],"dock":null}"#,
        ] {
            let dir = tempfile::tempdir().expect("a temp dir");
            let path = dir.path().join("layout.json");
            std::fs::write(&path, text).expect("write");

            let read = read(&path);

            assert_eq!(read.layout, default_layout(), "{text}");
            assert!(read.notice.is_some(), "{text}");
            let kept = std::fs::read_to_string(dir.path().join("layout.json.bak"));
            assert_eq!(kept.expect("a backup"), text);
        }
    }
}
