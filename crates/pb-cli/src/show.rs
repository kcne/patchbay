//! What `status` and `asks` print.

use pb_proto::{AskView, PatchSummary};

/// One line per patch, its error under it when it is stuck.
pub(crate) fn status(patches: &[&PatchSummary]) -> String {
    if patches.is_empty() {
        return "no patches".to_string();
    }
    let width = patches
        .iter()
        .map(|patch| patch.name.len())
        .max()
        .unwrap_or(0);
    let mut lines = Vec::new();
    for patch in patches {
        let step = patch
            .step
            .as_ref()
            .map_or_else(|| "-".to_string(), ToString::to_string);
        let asks = match patch.open_asks {
            0 => String::new(),
            1 => "  1 ask".to_string(),
            many => format!("  {many} asks"),
        };
        lines.push(format!(
            "{:width$}  {step}  {}{asks}",
            patch.name, patch.status
        ));
        if let Some(stuck) = &patch.stuck {
            lines.push(format!("  stuck: {}", stuck.error));
        }
    }
    lines.join("\n")
}

/// An open ask as the foreground prints it, with its patch's name.
pub(crate) fn ask(ask: &AskView, patch: &str) -> String {
    let mut head = format!("ask {} · {patch} · {}", ask.id, ask.kind);
    if let Some(why) = &ask.why {
        head.push_str(&format!(" · {why}"));
    }
    if let Some(run) = &ask.run {
        head.push_str(&format!(" · {run}"));
    }
    match &ask.text {
        Some(text) => format!("{head}\n  {text}"),
        None => head,
    }
}
