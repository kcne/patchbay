//! [`FakeGit`]: an in-memory [`Git`] for tests (D21).

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use pb_core::Branch;

use crate::{CommitSha, Git, GitError, Worktree};

/// Records the worktrees it is asked to create; touches no disk and runs no git.
/// Every worktree starts from the same made-up commit.
#[derive(Debug, Default)]
pub struct FakeGit {
    created: Mutex<Vec<Worktree>>,
}

impl FakeGit {
    /// The commit every fake worktree starts from.
    const BASE: &str = "0000000000000000000000000000000000000000";

    /// A fake with no worktrees.
    pub fn new() -> Self {
        Self::default()
    }

    /// The worktrees created so far, oldest first.
    pub fn created(&self) -> Vec<Worktree> {
        self.created
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Git for FakeGit {
    fn create_worktree(
        &self,
        _repo: &Path,
        branch: &Branch,
        at: &Path,
    ) -> Result<Worktree, GitError> {
        let mut created = self.created.lock().unwrap_or_else(PoisonError::into_inner);
        if created.iter().any(|w| &w.branch == branch) {
            return Err(GitError::BranchExists {
                branch: branch.clone(),
                stderr: String::new(),
            });
        }
        let worktree = Worktree {
            path: at.to_path_buf(),
            branch: branch.clone(),
            base: CommitSha::new(Self::BASE),
        };
        created.push(worktree.clone());
        Ok(worktree)
    }
}
