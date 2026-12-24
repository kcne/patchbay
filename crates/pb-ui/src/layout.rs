//! The window as data: a tree of named panels the shell renders, and the
//! widget instances of the dock (D55) with the `layout.json` that keeps them.

use std::path::Path;

use gpui_component::dock::DockAreaState;
use pb_proto::PatchId;
use serde::{Deserialize, Serialize};

/// The kind of a widget: its dock panel's stable name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Kind {
    Patches,
    PatchPage,
    Rail,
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

/// The dock's layout: the instances, and where the library draws them.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Layout {
    pub(crate) widgets: Vec<Widget>,
    pub(crate) dock: DockAreaState,
}

/// What reading `layout.json` gave.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Read {
    pub(crate) layout: Layout,
    /// The line to show when the file couldn't be read.
    pub(crate) notice: Option<String>,
}

/// The layout of a first launch, and of View → Reset layout.
pub(crate) fn default_layout() -> Layout {
    todo!()
}

/// The layout saved at `path`, else the default.
pub(crate) fn read(path: &Path) -> Read {
    todo!("{path:?}")
}

/// Writes `layout` to `path`.
pub(crate) fn write(path: &Path, layout: &Layout) -> std::io::Result<()> {
    todo!("{path:?} {layout:?}")
}

/// How a slot takes room along its parent's axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Size {
    Px(f32),
    Weight(f32),
}

/// Which surface a slot's panel paints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Background {
    Ground,
    Panel,
    Well,
}

/// The named panels the shell knows how to paint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Panel {
    TitleBar,
    PatchList,
    PatchPage,
    AskRail,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Node {
    Row(Vec<Slot>),
    Column(Vec<Slot>),
    Block(Panel),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Slot {
    pub(crate) node: Node,
    pub(crate) size: Size,
    pub(crate) min: Option<f32>,
    pub(crate) max: Option<f32>,
    pub(crate) resizable: bool,
    pub(crate) background: Background,
}

impl Node {
    /// Every panel in the tree, in reading order.
    #[cfg(test)]
    pub(crate) fn panels(&self) -> Vec<Panel> {
        match self {
            Node::Block(panel) => vec![*panel],
            Node::Row(slots) | Node::Column(slots) => {
                slots.iter().flat_map(|slot| slot.node.panels()).collect()
            }
        }
    }
}

/// The Instrument layout: title bar over patch list, patch page, ask rail.
pub(crate) fn instrument() -> Node {
    let side = |panel, px, background| Slot {
        node: Node::Block(panel),
        size: Size::Px(px),
        min: Some(px * 0.75),
        max: Some(px * 1.5),
        resizable: true,
        background,
    };
    Node::Column(vec![
        Slot {
            node: Node::Block(Panel::TitleBar),
            size: Size::Px(pb_theme::SIZE_TITLE_BAR),
            min: None,
            max: None,
            resizable: false,
            background: Background::Well,
        },
        Slot {
            node: Node::Row(vec![
                side(
                    Panel::PatchList,
                    pb_theme::SIZE_PATCH_LIST,
                    Background::Panel,
                ),
                Slot {
                    node: Node::Block(Panel::PatchPage),
                    size: Size::Weight(1.0),
                    min: None,
                    max: None,
                    resizable: false,
                    background: Background::Ground,
                },
                side(Panel::AskRail, pb_theme::SIZE_ASK_RAIL, Background::Panel),
            ]),
            size: Size::Weight(1.0),
            min: None,
            max: None,
            resizable: false,
            background: Background::Ground,
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_layout_is_a_tree_of_named_panels() {
        let tree = instrument();

        assert_eq!(
            tree.panels(),
            [
                Panel::TitleBar,
                Panel::PatchList,
                Panel::PatchPage,
                Panel::AskRail
            ]
        );
        let Node::Column(rows) = &tree else {
            panic!("the window is a column");
        };
        assert_eq!(rows[0].size, Size::Px(pb_theme::SIZE_TITLE_BAR));
        let Node::Row(columns) = &rows[1].node else {
            panic!("under the title bar is a row");
        };
        assert_eq!(columns[0].size, Size::Px(pb_theme::SIZE_PATCH_LIST));
        assert_eq!(columns[2].size, Size::Px(pb_theme::SIZE_ASK_RAIL));
        assert!(columns[0].resizable && columns[2].resizable);
    }
}
