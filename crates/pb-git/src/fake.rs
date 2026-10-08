//! [`FakeGit`]: an in-memory [`Git`] for tests (D21).

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use pb_core::Branch;

use crate::{CommitSha, FileStat, Git, GitError, RestorePoint, RestorePoints, Worktree};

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

/// A call made to [`FakeRestorePoints`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestorePointCall {
    /// [`RestorePoints::snapshot`].
    Snapshot,
    /// [`RestorePoints::restore`].
    Restore {
        /// Where the workdir went back to.
        to: RestorePoint,
    },
    /// [`RestorePoints::diff_stat`].
    DiffStat {
        /// From.
        a: RestorePoint,
        /// To.
        b: RestorePoint,
    },
}

/// Records calls in memory; touches no disk and runs no git (D21).
#[derive(Debug, Default)]
pub struct FakeRestorePoints {}

impl FakeRestorePoints {
    /// A fake with no restore points.
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes the workdir differ from every restore point so far.
    pub fn change_workdir(&self) {
        todo!()
    }

    /// The calls so far, oldest first.
    pub fn calls(&self) -> Vec<RestorePointCall> {
        todo!()
    }
}

impl RestorePoints for FakeRestorePoints {
    fn snapshot(&self) -> Result<RestorePoint, GitError> {
        todo!()
    }

    fn restore(&self, _to: &RestorePoint) -> Result<RestorePoint, GitError> {
        todo!()
    }

    fn diff_stat(&self, _a: &RestorePoint, _b: &RestorePoint) -> Result<Vec<FileStat>, GitError> {
        todo!()
    }
}
