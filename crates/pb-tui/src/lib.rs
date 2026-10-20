//! `patchbay tui`: the patches list and the ask queue, live, in a terminal.
//! Read-only for now; answering comes with #267.

mod render;
mod shell;
mod view;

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
