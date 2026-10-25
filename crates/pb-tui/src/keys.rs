//! The keys each screen acts on: one table the footer and the `?` help both draw from.

use pb_proto::AskKind;

use crate::page::{PatchPage, Row, Tab};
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
    match &view.prompt {
        Some(prompt) => prompt_keys(prompt),
        None => screen_keys(view),
    }
}

/// The keys of the screen under any prompt: what the palette lists.
pub(crate) fn screen_keys(view: &View) -> Vec<KeyRow> {
    let bell = if view.bell_on { "bell" } else { "bell (off)" };
    if view.detail {
        let mut rows = detail_keys(view);
        rows.push(row("Ctrl+K", "commands"));
        rows.push(help_only("Tab", "next column"));
        rows.push(help_only("b", bell));
        rows.push(row("?", "help"));
        rows.push(row("Esc", "back"));
        rows.push(help_only("q", "quit"));
        return rows;
    }
    let mut rows = match view.pane {
        Pane::Patches => patches_keys(view),
        Pane::Main => view
            .page
            .as_ref()
            .map(|page| page_keys(view, page))
            .unwrap_or_default(),
        Pane::Asks if view.picked_ask().is_some() => {
            vec![row("↑↓/jk", "move"), row("Enter", "open ask")]
        }
        Pane::Asks => Vec::new(),
    };
    rows.push(if view.pane == Pane::Patches {
        row("n", "new patch")
    } else {
        help_only("n", "new patch")
    });
    rows.push(row("Ctrl+K", "commands"));
    rows.push(row("Tab", "next column"));
    // The middle's footer is long with its tab and patch keys.
    rows.push(if view.pane == Pane::Main {
        help_only("b", bell)
    } else {
        row("b", bell)
    });
    rows.push(row("?", "help"));
    if view.pane == Pane::Main {
        rows.push(row("Esc", "back"));
        rows.push(help_only("q", "quit"));
    } else {
        rows.push(row("q", "quit"));
    }
    rows
}

/// The patch list's keys; those that act on the picked patch only while one is.
fn patches_keys(view: &View) -> Vec<KeyRow> {
    let mut rows = Vec::new();
    if view.picked_patch().is_some() {
        rows.extend([
            row("↑↓/jk", "move"),
            row("Enter", "open"),
            row("p", "pause"),
            row("u", "resume"),
            row("x", "close"),
            row("o", "reopen"),
            help_only("y", "copy the workdir path"),
        ]);
    }
    let closed = if view.show_closed {
        "hide closed"
    } else {
        "show closed"
    };
    rows.push(row("a", closed));
    rows
}

fn prompt_keys(prompt: &Prompt) -> Vec<KeyRow> {
    match prompt {
        Prompt::Note { .. } => vec![row("Enter", "send"), row("Esc", "cancel")],
        Prompt::Start { .. } => vec![row("Enter", "start"), row("Esc", "cancel")],
        Prompt::Message { .. } => vec![row("Enter", "send"), row("Esc", "cancel")],
        Prompt::Palette { .. } => vec![
            row("type", "search"),
            row("↑↓", "move"),
            row("Enter", "run"),
            row("Esc", "cancel"),
        ],
        Prompt::Confirm { .. } => vec![row("y", "delete anyway"), row("any other key", "cancels")],
        _ => vec![
            row("↑↓/jk", "move"),
            row("Enter", "pick"),
            row("Esc", "cancel"),
        ],
    }
}

/// The keys that answer the picked ask, by its kind.
pub(crate) fn detail_keys(view: &View) -> Vec<KeyRow> {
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

/// The page's keys; the session's scroll keys only while there is more
/// output than fits, and `G` only while scrolled back.
fn page_keys(view: &View, page: &PatchPage) -> Vec<KeyRow> {
    let mut rows = match page.tab {
        Tab::Output => {
            let mut rows = Vec::new();
            if view.takes_a_message() {
                rows.push(row("m", "message the agent"));
            }
            // Unknown until the session is first drawn.
            let height = page.output_height.get();
            if height > 0 && view.output_lines() > height {
                rows.push(row("↑↓/jk", "scroll"));
            }
            if !page.following {
                rows.push(row("G", "newest"));
            }
            rows
        }
        Tab::Patch if page.picked().is_some() => vec![row("↑↓/jk", "move")],
        Tab::Patch => Vec::new(),
    };
    if page.tab == Tab::Patch && matches!(page.picked(), Some(Row::Ask(_))) {
        rows.push(row("Enter", "open ask"));
    }
    let other = match page.tab {
        Tab::Patch => "output tab",
        Tab::Output => "patch tab",
    };
    rows.extend([
        row("[ ]", other),
        row("y", "copy the workdir path"),
        row("p", "pause"),
        row("u", "resume"),
        row("x", "close"),
        row("o", "reopen"),
    ]);
    rows
}
