//! What `status` and `asks` print.

use pb_proto::{AskView, PatchSummary, RunView};

/// One line per patch, its error under it when it is stuck.
pub(crate) fn status(patches: &[&PatchSummary]) -> String {
    if patches.is_empty() {
        return "no patches".to_string();
    }
    let width = patches
        .iter()
        // `{:width$}` pads by chars, so the width counts chars too.
        .map(|patch| patch.name.chars().count())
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

/// A run of a patch: its key, where it is, and its outcome once it has one.
pub(crate) fn run(run: &RunView) -> String {
    // `RunState` has no `Display`; its wire name reads well.
    let state = serde_json::to_value(run.state)
        .ok()
        .and_then(|state| state.as_str().map(str::to_string))
        .unwrap_or_default();
    let mut line = format!("run {} · {state}", run.key);
    if let Some(outcome) = &run.outcome {
        line.push_str(&format!(" · {outcome}"));
    }
    if run.handoff {
        line.push_str(" · handoff");
    }
    line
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

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(name: &str) -> PatchSummary {
        let json = serde_json::json!({
            "id": "00000000-0000-0000-0000-000000000001",
            "name": name,
            "brief": "",
            "repo": "/r",
            "workdir": "/w",
            "branch": "b",
            "step": null,
            "run_state": null,
            "open_asks": 0,
            "status": "running",
            "status_since": "2026-11-02T10:00:00Z",
        });
        match serde_json::from_value(json) {
            Ok(summary) => summary,
            Err(error) => panic!("a summary: {error}"),
        }
    }

    #[test]
    fn a_summary_from_the_daemon_carries_status_since() {
        let since = summary("tea").status_since;

        assert_eq!(since.to_string(), "2026-11-02T10:00:00Z");
    }

    #[test]
    fn status_aligns_names_that_are_not_ascii() {
        let (wide, plain) = (summary("café"), summary("tea"));

        let shown = status(&[&wide, &plain]);

        let columns: Vec<usize> = shown
            .lines()
            .map(|line| line.chars().position(|c| c == '-').unwrap_or(0))
            .collect();
        assert_eq!(columns, vec![6, 6], "{shown}");
    }
}
