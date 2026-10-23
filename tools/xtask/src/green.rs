//! The green mark: the tree of the working directory at the last passing test
//! run, kept per worktree so the Stop hook tests only what changed since.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// Git tree id of everything in the working directory except ignored files,
/// computed through a temporary index so the real one is untouched.
pub fn tree_id(_dir: &Path) -> Result<String> {
    todo!()
}

/// Where the mark lives: inside this worktree's own git directory.
pub fn mark_path(_dir: &Path) -> Result<PathBuf> {
    todo!()
}

/// The tree id of the last green run, if there was one.
pub fn read_mark(_dir: &Path) -> Result<Option<String>> {
    todo!()
}

/// Records `tree` as green, atomically.
pub fn write_mark(_dir: &Path, _tree: &str) -> Result<()> {
    todo!()
}

/// Files that differ between the `green` tree and the working directory now.
/// `None` when the green tree no longer exists (pruned), so the caller falls
/// back to the diff against `origin/main`.
pub fn changed_since(_dir: &Path, _green: &str) -> Result<Option<Vec<PathBuf>>> {
    todo!()
}
