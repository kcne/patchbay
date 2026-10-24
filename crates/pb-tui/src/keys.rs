//! The keys each screen acts on: one table the footer and the `?` help both draw from.

use crate::view::View;

/// One key a screen or pane acts on, as the footer and help show it.
pub(crate) struct KeyRow {
    pub(crate) keys: &'static str,
    pub(crate) does: &'static str,
    pub(crate) footer: bool,
}

/// The keys that act in the view's current screen, pane and prompt, most used first.
pub(crate) fn keys(_view: &View) -> Vec<KeyRow> {
    todo!("the key table")
}
