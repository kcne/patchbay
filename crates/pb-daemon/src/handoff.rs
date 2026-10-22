//! The handoff Patchbay writes for a shell step's run (§ Runs and handoffs):
//! frontmatter, then the command and the last lines of its output.

use jiff::Timestamp;
use pb_core::{Outcome, PatchId, RunKey, ShellStep};

use crate::carry::{ShellDone, ShellEnd};

/// What a shell run's handoff says.
pub(crate) struct ShellHandoff<'a> {
    pub(crate) patch: PatchId,
    pub(crate) key: &'a RunKey,
    pub(crate) step: &'a ShellStep,
    pub(crate) outcome: &'a Outcome,
    pub(crate) done: &'a ShellDone,
    pub(crate) started: Timestamp,
    pub(crate) finished: Timestamp,
}

/// The handoff's text: frontmatter with `exit`, `signal` or `error`, then
/// `## Command` and `## Output`, each fenced.
pub(crate) fn shell_handoff(handoff: &ShellHandoff<'_>) -> String {
    let end = match &handoff.done.end {
        ShellEnd::Exit(code) => format!("exit: {code}"),
        ShellEnd::Signal(signal) => format!("signal: {signal}"),
        // Quoted: the reason may hold a `: `.
        ShellEnd::NotStarted(reason) | ShellEnd::Unread(reason) => {
            format!("error: {}", quoted(reason))
        }
        // A stopped step is never recorded, so it has no handoff.
        ShellEnd::Stopped => "error: stopped by the daemon".to_string(),
    };
    let output = handoff.done.tail.join("\n");
    format!(
        "---\npatch: {}\nstep: {}\nrun: {}\noutcome: {}\n{end}\nstarted: {}\nfinished: {}\n---\n\n\
         ## Command\n\n{}\n\n## Output\n\n{}\n",
        handoff.patch,
        handoff.step.id,
        handoff.key,
        handoff.outcome,
        handoff.started,
        handoff.finished,
        fenced("sh", &handoff.step.command),
        fenced("text", &output),
    )
}

/// `text` in a code fence longer than any run of backticks inside it.
fn fenced(info: &str, text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    if text.is_empty() {
        return format!("{fence}{info}\n{fence}");
    }
    format!("{fence}{info}\n{text}\n{fence}")
}

/// A double-quoted string, as YAML and JSON both read it.
fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fence_outgrows_backticks_inside() {
        let text = "a ``` b";

        let fenced = fenced("sh", text);

        assert_eq!(fenced, "````sh\na ``` b\n````");
    }
}
