//! [`GitCli`]: the [`Git`] port over the `git` binary.

use std::path::Path;

use pb_core::Branch;

use crate::{Git, GitError, Worktree};

/// The `git` binary on PATH. Blocking: an async caller wraps calls in `spawn_blocking`.
#[derive(Debug, Clone, Copy, Default)]
pub struct GitCli;

impl Git for GitCli {
    fn create_worktree(
        &self,
        repo: &Path,
        branch: &Branch,
        at: &Path,
    ) -> Result<Worktree, GitError> {
        let _ = (repo, branch, at);
        todo!()
    }
}
