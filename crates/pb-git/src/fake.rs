//! [`FakeGit`]: an in-memory [`Git`] for tests (D21).

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use pb_core::Branch;

use crate::{CommitSha, FileStat, Git, GitError, RestorePoint, RestorePoints, TreeSha, Worktree};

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

/// Records calls in memory; touches no disk and runs no git (D21). Like [`crate::ShadowRepo`],
/// `snapshot` of an unchanged workdir returns the latest restore point, and a restore
/// records the replaced state first. The workdir is a made-up tree; `diff_stat` is empty,
/// and `restore_point` is a lookup, not a recorded call.
#[derive(Debug, Default)]
pub struct FakeRestorePoints {
    state: Mutex<FakeShadow>,
}

#[derive(Debug)]
struct FakeShadow {
    calls: Vec<RestorePointCall>,
    /// How often the workdir changed; each change makes a new made-up tree.
    changes: u64,
    /// The made-up tree the workdir holds now.
    workdir: TreeSha,
    /// The restore points so far, oldest first.
    points: Vec<RestorePoint>,
}

impl Default for FakeShadow {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            changes: 0,
            workdir: fake_sha(0, TreeSha::new),
            points: Vec::new(),
        }
    }
}

/// A full-length made-up sha from `n`.
fn fake_sha<T>(n: u64, sha: impl Fn(String) -> T) -> T {
    sha(format!("{n:040x}"))
}

impl FakeShadow {
    fn snapshot(&mut self) -> RestorePoint {
        if let Some(latest) = self.points.last()
            && latest.tree == self.workdir
        {
            return latest.clone();
        }
        let point = RestorePoint {
            commit: fake_sha(self.points.len() as u64 + 1, CommitSha::new),
            tree: self.workdir.clone(),
        };
        self.points.push(point.clone());
        point
    }
}

impl FakeRestorePoints {
    /// A fake with no restore points.
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes the workdir differ from every restore point so far.
    pub fn change_workdir(&self) {
        let mut state = self.lock();
        state.changes += 1;
        state.workdir = fake_sha(state.changes, TreeSha::new);
    }

    /// The calls so far, oldest first.
    pub fn calls(&self) -> Vec<RestorePointCall> {
        self.lock().calls.clone()
    }

    fn lock(&self) -> MutexGuard<'_, FakeShadow> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl RestorePoints for FakeRestorePoints {
    fn snapshot(&self) -> Result<RestorePoint, GitError> {
        let mut state = self.lock();
        state.calls.push(RestorePointCall::Snapshot);
        Ok(state.snapshot())
    }

    fn restore(&self, to: &RestorePoint) -> Result<RestorePoint, GitError> {
        let mut state = self.lock();
        state
            .calls
            .push(RestorePointCall::Restore { to: to.clone() });
        let replaced = state.snapshot();
        state.workdir = to.tree.clone();
        Ok(replaced)
    }

    fn diff_stat(&self, a: &RestorePoint, b: &RestorePoint) -> Result<Vec<FileStat>, GitError> {
        self.lock().calls.push(RestorePointCall::DiffStat {
            a: a.clone(),
            b: b.clone(),
        });
        Ok(Vec::new())
    }

    fn restore_point(&self, commit: &str) -> Result<RestorePoint, GitError> {
        self.lock()
            .points
            .iter()
            .find(|point| point.commit.as_str() == commit)
            .cloned()
            .ok_or_else(|| GitError::UnknownRestorePoint {
                commit: commit.to_owned(),
            })
    }
}
