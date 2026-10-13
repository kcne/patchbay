//! [`FakeGit`] and [`FakeRestorePoints`]: in-memory ports for tests (D21).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use pb_core::{Branch, CommitSha, PatchId};

use crate::{Diff, Git, GitError, RestorePointName, RestorePoints, Worktree};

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
    /// [`RestorePoints::take`].
    Take {
        /// The name it was taken under.
        name: RestorePointName,
    },
    /// [`RestorePoints::restore`].
    Restore {
        /// Where the workdir went back to.
        point: CommitSha,
        /// The name the replaced state was saved under.
        save_as: RestorePointName,
    },
    /// [`RestorePoints::diff`].
    Diff {
        /// From.
        from: CommitSha,
        /// To.
        to: CommitSha,
    },
}

/// Records calls in memory; touches no disk and runs no git (D21). Like [`crate::RestoreRepo`],
/// the same workdir gives the same commit, and a restore saves the replaced state first.
/// The workdir is a made-up tree, changed by [`Self::change_workdir`]; `diff` is empty.
#[derive(Debug, Default)]
pub struct FakeRestorePoints {
    state: Mutex<FakeRepo>,
}

#[derive(Debug, Default)]
struct FakeRepo {
    calls: Vec<RestorePointCall>,
    /// How often the workdir changed; each change makes a new made-up tree.
    changes: u64,
    /// The made-up tree the workdir holds now.
    workdir: u64,
    /// The made-up tree each commit records.
    trees: HashMap<CommitSha, u64>,
    /// The refs: which commit each name points at.
    refs: HashMap<RestorePointName, CommitSha>,
}

impl FakeRestorePoints {
    /// A fake with no restore points.
    pub fn new() -> Self {
        todo!()
    }

    /// Makes the workdir differ from every restore point so far.
    pub fn change_workdir(&self) {
        todo!()
    }

    /// The calls so far, oldest first.
    pub fn calls(&self) -> Vec<RestorePointCall> {
        todo!()
    }

    /// The commit stored under `name`, if any.
    pub fn point(&self, name: &RestorePointName) -> Option<CommitSha> {
        todo!()
    }

    /// Like [`crate::remove_restore_points`]: forgets every name of `patch`; not a recorded call.
    pub fn remove_restore_points(&self, patch: &PatchId) {
        todo!()
    }

    fn lock(&self) -> MutexGuard<'_, FakeRepo> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl RestorePoints for FakeRestorePoints {
    fn take(&self, name: &RestorePointName) -> Result<CommitSha, GitError> {
        todo!()
    }

    fn restore(
        &self,
        point: &CommitSha,
        save_as: &RestorePointName,
    ) -> Result<CommitSha, GitError> {
        todo!()
    }

    fn diff(&self, from: &CommitSha, to: &CommitSha) -> Result<Diff, GitError> {
        todo!()
    }
}
