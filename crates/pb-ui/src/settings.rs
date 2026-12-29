//! The settings a widget instance keeps in `layout.json`, per kind (D55).

use pb_proto::{AskKind, AskView};
use serde::de::DeserializeOwned;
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

impl AskGroup {
    pub(crate) const ALL: [AskGroup; 6] = [
        AskGroup::Permission,
        AskGroup::Question,
        AskGroup::Review,
        AskGroup::Next,
        AskGroup::Limit,
        AskGroup::Failed,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            AskGroup::Permission => "permission",
            AskGroup::Question => "question",
            AskGroup::Review => "review",
            AskGroup::Next => "next",
            AskGroup::Limit => "limit",
            AskGroup::Failed => "failed",
        }
    }

    /// The group of `ask`; none for a kind the filter doesn't name, which
    /// always shows.
    pub(crate) fn of(ask: &AskView) -> Option<AskGroup> {
        let why = ask.why.as_deref().unwrap_or_default();
        Some(match ask.kind {
            AskKind::Permission => AskGroup::Permission,
            AskKind::Question => AskGroup::Question,
            AskKind::Review => AskGroup::Review,
            AskKind::Limit => AskGroup::Limit,
            AskKind::Next if why.starts_with("limit") => AskGroup::Limit,
            AskKind::Next
                if why.starts_with("failed(") || why == "ended(fail)" || why == "exited" =>
            {
                AskGroup::Failed
            }
            AskKind::Next => AskGroup::Next,
            _ => return None,
        })
    }
}

/// A kind's settings as `layout.json` holds them; the defaults for none, or
/// for ones this build can't read.
pub(crate) fn read<T: DeserializeOwned + Default>(value: &serde_json::Value) -> T {
    T::deserialize(value).unwrap_or_default()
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
