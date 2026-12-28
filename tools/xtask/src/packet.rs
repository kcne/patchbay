//! `cargo xtask packet`: what a person needs to decide a merge, as the block
//! of Markdown a pull request carries.

use std::path::PathBuf;

/// Where the packet reads from, for one issue.
#[derive(Debug, Clone)]
pub struct Sources {
    pub issue: u32,
    /// The issue's body; none when it couldn't be read.
    pub body: Option<String>,
    /// The issue's worktree: its branch, gate record and `.work/` reports.
    pub worktree: PathBuf,
    /// The main checkout, where the ledger is.
    pub repo: PathBuf,
}

/// The packet. A field whose source is missing or unreadable says "unknown",
/// and no absolute path gets through: the repo is public.
pub fn packet(_sources: &Sources) -> String {
    todo!()
}
