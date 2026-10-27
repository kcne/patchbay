//! `patchbay tui`: the patches list and the ask queue, live, in a terminal.
//! A person answers `next` and `review` asks and pauses or resumes patches here.

mod keys;
mod output;
mod page;
mod palette;
mod render;
mod shell;
mod view;
mod workflows;

#[cfg(test)]
mod fixtures;

/// Why the TUI ended with an error.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum TuiError {
    #[error("{0}")]
    Connect(#[from] pb_client::ConnectError),
    #[error("{0}")]
    Call(#[from] pb_client::CallError),
    #[error("the terminal failed: {0}")]
    Terminal(#[from] std::io::Error),
}

/// Runs the TUI until the person quits; restores the terminal on exit and panic.
pub fn run() -> Result<(), TuiError> {
    shell::run()
}

/// The workflow a patch started with one prompt runs: one headless Claude Code
/// session, whose task is the prompt. `patchbay mcp` starts bare briefs with it.
pub fn prompt_workflow() -> pb_proto::WorkflowSource {
    view::prompt_workflow()
}
