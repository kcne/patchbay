//! The patch page's tab bar: the Conductor, live runs, shell tabs, one preview
//! tab and `+`. It shows what runs now and never moves what the person reads.

use gpui::App;
use pb_proto::{RunKey, TerminalId};

use crate::shell::Shell;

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
}

/// One tab of the bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tab {
    pub kind: TabKind,
    pub terminal: TerminalId,
    /// The run a run or preview tab is of.
    pub run: Option<RunKey>,
    pub label: String,
}

#[cfg(test)]
mod tests;

impl Shell {
    /// The tabs of the window's patch page, and which one is selected.
    #[cfg(test)]
    pub(crate) fn tab_list(&self, _cx: &App) -> (Vec<Tab>, Option<usize>) {
        todo!("the tab bar")
    }
}
