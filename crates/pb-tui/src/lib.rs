//! `patchbay tui`: the patches list and the ask queue, live, in a terminal.
//! A person answers `next` and `review` asks and pauses or resumes patches here.
//! `patchbay attach` opens one run's terminal as it is.

mod attach;
mod escapes;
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

pub use attach::{Left, Until, attach};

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
