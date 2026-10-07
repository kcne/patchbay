//! [`FakeGit`]: an in-memory [`Git`] for tests (D21).

use std::path::Path;

use pb_core::Branch;

use crate::{Git, GitError, Worktree};

/// Records the worktrees it is asked to create; touches no disk and runs no git.
#[derive(Debug, Default)]
pub struct FakeGit {}

impl FakeGit {
    /// A fake with no worktrees.
    pub fn new() -> Self {
        Self::default()
    }

    /// The worktrees created so far, oldest first.
    pub fn created(&self) -> Vec<Worktree> {
        todo!()
    }
}

impl Git for FakeGit {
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
