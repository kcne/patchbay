//! The keys each screen acts on: one table the footer and the `?` help both draw from.

use pb_proto::AskKind;

use crate::page::{PatchPage, Row};
use crate::view::{Pane, Prompt, View};

/// One key a screen or pane acts on, as the footer and help show it.
pub(crate) struct KeyRow {
    pub(crate) keys: &'static str,
    pub(crate) does: &'static str,
    pub(crate) footer: bool,
}

fn row(keys: &'static str, does: &'static str) -> KeyRow {
    KeyRow {
        keys,
        does,
        footer: true,
    }
}

/// A key the help lists but the footer leaves out.
fn help_only(keys: &'static str, does: &'static str) -> KeyRow {
    KeyRow {
        keys,
        does,
        footer: false,
    }
}

/// The keys that act in the view's current screen, pane and prompt, most used first.
/// The footer shows the rows marked `footer`; the help shows all of them. A
/// screen's last two rows are `? help` and its way out.
pub(crate) fn keys(view: &View) -> Vec<KeyRow> {
    if let Some(prompt) = &view.prompt {
        return prompt_keys(prompt);
    }
    let bell = if view.bell_on { "bell" } else { "bell (off)" };
    if view.detail {
        let mut rows = detail_keys(view);
        // On a page, Tab would move the hidden page's focus; it does nothing.
        if view.page.is_none() {
            rows.push(help_only("Tab", "back to the list, other pane"));
        }
        rows.push(help_only("b", bell));
        rows.push(row("?", "help"));
        rows.push(row("Esc", "back"));
        rows.push(help_only("q", "quit"));
        return rows;
    }
    if let Some(page) = &view.page {
        let mut rows = page_keys(page);
        rows.push(help_only("b", bell));
        rows.push(row("?", "help"));
        rows.push(row("Esc", "back"));
        rows.push(help_only("q", "quit"));
        return rows;
    }
    // Keys that act on the picked row are left out while nothing is picked.
    let picked = match view.pane {
        Pane::Patches => view.picked_patch().is_some(),
        Pane::Asks => view.picked_ask().is_some(),
    };
    let mut rows = Vec::new();
    if picked {
        rows.push(row("↑↓/jk", "move"));
    }
    rows.push(row("Tab", "pane"));
    match view.pane {
        Pane::Patches if picked => rows.extend([
            row("Enter", "open patch"),
            row("p", "pause"),
            row("u", "resume"),
            row("x", "close"),
            row("o", "reopen"),
        ]),
        Pane::Asks if picked => rows.push(row("Enter", "open ask")),
        _ => {}
    }
    if view.pane == Pane::Patches {
        let closed = if view.show_closed {
            "hide closed"
        } else {
            "show closed"
        };
        rows.push(row("a", closed));
    }
    rows.push(row("b", bell));
    rows.push(row("?", "help"));
    rows.push(row("q", "quit"));
    rows
}

fn prompt_keys(prompt: &Prompt) -> Vec<KeyRow> {
    match prompt {
        Prompt::Note { .. } => vec![row("Enter", "send"), row("Esc", "cancel")],
        Prompt::Confirm { .. } => vec![row("y", "delete anyway"), row("any other key", "cancels")],
        _ => vec![
            row("↑↓/jk", "move"),
            row("Enter", "pick"),
            row("Esc", "cancel"),
        ],
    }
}

/// The keys that answer the picked ask, by its kind.
fn detail_keys(view: &View) -> Vec<KeyRow> {
    let Some(ask) = view.picked_ask() else {
        return Vec::new();
    };
    match ask.kind {
        AskKind::Next => vec![
            row("c", "continue"),
            row("r", "rerun"),
            row("R", "rerun from the restore point"),
            row("g", "go to step"),
            row("f", "follow up"),
            row("x", "close"),
        ],
        AskKind::Review => vec![
            row("a", "approve"),
            row("C", "changes"),
            row("F", "changes, fresh session"),
        ],
        AskKind::Question if ask.choices.is_empty() => vec![row("n", "note")],
        AskKind::Question => vec![row("1-9", "choose"), row("n", "note")],
        AskKind::Permission => vec![row("1-9", "choose")],
        // The other kinds are answered in the run's terminal or with `patchbay answer`.
        _ => Vec::new(),
    }
}

fn page_keys(page: &PatchPage) -> Vec<KeyRow> {
    let mut rows = if page.output_focus {
        vec![
            row("↑↓/jk", "scroll"),
            row("G", "newest"),
            row("Tab/Esc", "back to the steps"),
        ]
    } else {
        vec![row("↑↓/jk", "move"), row("Tab", "output")]
    };
    if matches!(page.picked(), Some(Row::Ask(_))) {
        rows.push(row("Enter", "open ask"));
    }
    rows.extend([
        row("y", "copy the workdir path"),
        row("p", "pause"),
        row("u", "resume"),
        row("x", "close"),
        row("o", "reopen"),
    ]);
    rows
}
