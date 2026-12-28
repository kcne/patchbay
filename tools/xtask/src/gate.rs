//! The gate: lint and the touched tests, run once per tree.

use std::path::Path;

use anyhow::Result;

/// How a gate run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome {
    /// This tree passed against this merge base before; nothing ran.
    AlreadyPassed,
    /// The checks ran and passed.
    Passed,
    /// The checks ran and failed.
    Failed,
    /// Locked tests are not as written, one line each; nothing ran.
    LocksBroken(Vec<String>),
}

/// Runs `checks` unless the tree of `dir` already passed them.
pub fn run(dir: &Path, checks: impl FnOnce() -> Result<bool>) -> Result<Outcome> {
    let _ = (dir, checks);
    todo!()
}
