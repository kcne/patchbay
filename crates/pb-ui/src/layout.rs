//! The window as data: a tree of named panels the shell renders.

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

    #[test]
    fn another_tree_renders_with_no_shell_change() {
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

        assert_eq!(
            tree.panels(),
            [Panel::AskRail, Panel::PatchList, Panel::TitleBar]
        );
    }
}
