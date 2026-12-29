//! The settings a widget instance keeps in `layout.json`, per kind (D55).

use serde::{Deserialize, Serialize};

/// The kinds of ask the Asks widget's filter names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AskGroup {
    Permission,
    Question,
    Review,
    Next,
    Limit,
    /// A `next` ask that stands for something that failed.
    Failed,
}

/// The Asks widget's settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AsksSettings {
    /// The groups filtered out; all show by default.
    pub(crate) hidden: Vec<AskGroup>,
    /// One-line rows instead of cards.
    pub(crate) one_line: bool,
    /// Which lines a row shows.
    pub(crate) title: bool,
    pub(crate) text: bool,
    pub(crate) run: bool,
    pub(crate) age: bool,
    /// Simple asks are answered on their row.
    pub(crate) quick: bool,
}

impl Default for AsksSettings {
    fn default() -> Self {
        Self {
            hidden: Vec::new(),
            one_line: false,
            title: true,
            text: true,
            run: false,
            age: true,
            quick: true,
        }
    }
}

/// Where a handoff opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum OpenAs {
    /// Over the window.
    #[default]
    Modal,
    /// A tab of the patch page.
    Tab,
    /// Beside the patch page's terminal.
    Panel,
}

/// The Handoffs widget's settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct HandoffsSettings {
    pub(crate) open_as: OpenAs,
}
