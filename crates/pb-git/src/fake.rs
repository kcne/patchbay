//! [`FakeGit`] and [`FakeRestorePoints`]: in-memory ports for tests (D21).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use pb_core::{Branch, CommitSha, PatchId};

use crate::path::kept_paths;
use crate::restore::cut_at_line;

use crate::{
    Diff, Fetched, FileStat, Git, GitError, Removed, RestorePointName, RestorePoints,
    UnfinishedWork, Worktree,
};

/// Records the worktrees it is asked to create; touches no disk and runs no git.
/// Every worktree starts from the same made-up commit.
#[derive(Debug, Default)]
pub struct FakeGit {
    created: Mutex<Vec<Worktree>>,
    merged: Mutex<Vec<Branch>>,
    set_aside: Mutex<Vec<PathBuf>>,
    /// Branches that outlived their worktree when it was set aside.
    kept_branches: Mutex<Vec<Branch>>,
}

impl FakeGit {
    /// The commit every fake worktree starts from.
    const BASE: &str = "0000000000000000000000000000000000000000";

    /// A fake with no worktrees.
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes [`Git::merged`] say `branch` has landed.
    pub fn merge(&self, branch: &Branch) {
        let mut merged = self.merged.lock().unwrap_or_else(PoisonError::into_inner);
        merged.push(branch.clone());
    }

    /// The worktrees created so far, oldest first.
    pub fn created(&self) -> Vec<Worktree> {
        self.created
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn kept_branches(&self) -> MutexGuard<'_, Vec<Branch>> {
        self.kept_branches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Forgets that `at` was set aside: its folder is gone.
    fn forget_set_aside(&self, at: &Path) {
        let mut set_aside = self
            .set_aside
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        set_aside.retain(|aside| aside != at);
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
        if let Some(made) = created.iter().find(|w| &w.branch == branch && w.path == at) {
            return Ok(made.clone());
        }
        if created.iter().any(|w| &w.branch == branch) || self.kept_branches().contains(branch) {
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

    fn checkout_worktree(
        &self,
        repo: &Path,
        branch: &Branch,
        at: &Path,
    ) -> Result<Worktree, GitError> {
        // The fake knows only the branches it made, so any other one is free.
        self.kept_branches().retain(|kept| kept != branch);
        self.create_worktree(repo, branch, at)
    }

    fn can_check_out(&self, _repo: &Path, _branch: &Branch) -> Result<(), GitError> {
        Ok(())
    }

    fn unfinished_work_keeping_branch(
        &self,
        _repo: &Path,
        _at: &Path,
        _branch: &Branch,
    ) -> Result<Option<UnfinishedWork>, GitError> {
        Ok(None)
    }

    fn remove_worktree_keeping_branch(
        &self,
        _repo: &Path,
        at: &Path,
        _workdirs: &Path,
    ) -> Result<Removed, GitError> {
        let mut created = self.created.lock().unwrap_or_else(PoisonError::into_inner);
        created.retain(|w| w.path != at);
        // Released first: setting aside locks the two in the other order.
        drop(created);
        self.forget_set_aside(at);
        Ok(Removed::All)
    }

    fn set_aside_worktree(
        &self,
        _repo: &Path,
        at: &Path,
        branch: &Branch,
        keep_branch: bool,
        kept: &[PathBuf],
    ) -> Result<Option<PathBuf>, GitError> {
        kept_paths(kept)?;
        let mut set_aside = self
            .set_aside
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if set_aside.iter().any(|aside| aside == at) {
            return Ok(None);
        }
        let mut created = self.created.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(index) = created
            .iter()
            .position(|w| w.path == at && &w.branch == branch)
        else {
            return Err(GitError::NotTheWorktree {
                path: at.to_path_buf(),
            });
        };
        created.remove(index);
        set_aside.push(at.to_path_buf());
        if keep_branch {
            self.kept_branches().push(branch.clone());
        }
        Ok(None)
    }

    fn take_worktree(
        &self,
        repo: &Path,
        branch: &Branch,
        at: &Path,
        reuse_branch: bool,
    ) -> Result<Worktree, GitError> {
        let mut set_aside = self
            .set_aside
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let taken = self
            .created()
            .iter()
            .any(|w| w.path == at && &w.branch == branch);
        if !taken && !set_aside.iter().any(|aside| aside == at) {
            return Err(GitError::NotSetAside {
                path: at.to_path_buf(),
            });
        }
        let worktree = if reuse_branch {
            self.checkout_worktree(repo, branch, at)?
        } else {
            self.create_worktree(repo, branch, at)?
        };
        set_aside.retain(|aside| aside != at);
        Ok(worktree)
    }

    /// Only the branches it created exist.
    fn branch_exists(&self, _repo: &Path, branch: &Branch) -> Result<bool, GitError> {
        let created = self.created.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(created.iter().any(|w| &w.branch == branch) || self.kept_branches().contains(branch))
    }

    /// A fake has no remote to fetch from, so there is nothing new.
    fn fetch_default_branch(
        &self,
        _repo: &Path,
        _limit: Duration,
        _stopped: &AtomicBool,
    ) -> Result<Fetched, GitError> {
        Ok(Fetched::NoRemote)
    }

    fn merged(
        &self,
        _repo: &Path,
        branch: &Branch,
        _base: Option<&CommitSha>,
    ) -> Result<bool, GitError> {
        let merged = self.merged.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(merged.contains(branch))
    }

    fn unfinished_work(
        &self,
        _repo: &Path,
        _at: &Path,
        _branch: &Branch,
    ) -> Result<Option<UnfinishedWork>, GitError> {
        // A made-up worktree is never touched, so nothing is unfinished.
        Ok(None)
    }

    fn remove_worktree(
        &self,
        _repo: &Path,
        at: &Path,
        branch: &Branch,
        _workdirs: &Path,
    ) -> Result<Removed, GitError> {
        let mut created = self.created.lock().unwrap_or_else(PoisonError::into_inner);
        created.retain(|w| w.path != at && &w.branch != branch);
        // Released first: setting aside locks the two in the other order.
        drop(created);
        self.forget_set_aside(at);
        self.kept_branches().retain(|kept| kept != branch);
        Ok(Removed::All)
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
    /// [`RestorePoints::diff_to_workdir`].
    DiffToWorkdir {
        /// From.
        from: CommitSha,
        /// The byte cap on the unified text.
        cap: u64,
    },
    /// [`RestorePoints::diff`].
    Diff {
        /// From.
        from: CommitSha,
        /// To.
        to: CommitSha,
        /// The byte cap on the unified text.
        cap: u64,
    },
}

/// Records calls in memory; touches no disk and runs no git (D21). Like [`crate::RestoreRepo`],
/// the same workdir gives the same commit, and a restore saves the replaced state first.
/// The workdir is a made-up tree, changed by [`Self::change_workdir`]; `diff` is empty, and
/// `diff_to_workdir` from a point of another tree shows one made-up file, cut at the cap.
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

impl FakeRepo {
    /// The commit of the workdir now: the same tree gives the same commit.
    fn record(&mut self, name: &RestorePointName) -> CommitSha {
        let commit = CommitSha::new(format!("{:040x}", self.workdir + 1));
        self.trees.insert(commit.clone(), self.workdir);
        self.refs.insert(name.clone(), commit.clone());
        commit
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
        state.workdir = state.changes;
    }

    /// The calls so far, oldest first.
    pub fn calls(&self) -> Vec<RestorePointCall> {
        self.lock().calls.clone()
    }

    /// The commit stored under `name`, if any.
    pub fn point(&self, name: &RestorePointName) -> Option<CommitSha> {
        self.lock().refs.get(name).cloned()
    }

    /// Like [`crate::remove_restore_points`]: forgets every name of `patch`; not a recorded call.
    pub fn remove_restore_points(&self, patch: &PatchId) {
        self.lock().refs.retain(|name, _| name.patch != *patch);
    }

    fn lock(&self) -> MutexGuard<'_, FakeRepo> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl RestorePoints for FakeRestorePoints {
    fn take(&self, name: &RestorePointName) -> Result<CommitSha, GitError> {
        let mut state = self.lock();
        state
            .calls
            .push(RestorePointCall::Take { name: name.clone() });
        Ok(state.record(name))
    }

    fn restore(
        &self,
        point: &CommitSha,
        save_as: &RestorePointName,
    ) -> Result<CommitSha, GitError> {
        let mut state = self.lock();
        state.calls.push(RestorePointCall::Restore {
            point: point.clone(),
            save_as: save_as.clone(),
        });
        // Like `RestoreRepo`, a name that exists keeps its first commit.
        let saved = match state.refs.get(save_as).cloned() {
            Some(first) => first,
            None => state.record(save_as),
        };
        let tree =
            state
                .trees
                .get(point)
                .copied()
                .ok_or_else(|| GitError::RestorePointIncomplete {
                    commit: point.as_str().to_owned(),
                    missing: "no such commit".to_owned(),
                })?;
        state.workdir = tree;
        Ok(saved)
    }

    fn diff_to_workdir(&self, from: &CommitSha, cap: u64) -> Result<Diff, GitError> {
        let mut state = self.lock();
        state.calls.push(RestorePointCall::DiffToWorkdir {
            from: from.clone(),
            cap,
        });
        let tree =
            state
                .trees
                .get(from)
                .copied()
                .ok_or_else(|| GitError::RestorePointIncomplete {
                    commit: from.as_str().to_owned(),
                    missing: "no such commit".to_owned(),
                })?;
        if tree == state.workdir {
            return Ok(Diff::default());
        }
        // The made-up change: one file with one new line, cut like the real diff.
        let whole = "--- /dev/null\n+++ b/workdir.txt\n+changed\n";
        let (unified, cut) = cut_at_line(whole, cap);
        Ok(Diff {
            files: vec![FileStat {
                path: PathBuf::from("workdir.txt"),
                added: Some(1),
                removed: Some(0),
            }],
            unified,
            cut,
        })
    }

    fn diff(&self, from: &CommitSha, to: &CommitSha, cap: u64) -> Result<Diff, GitError> {
        self.lock().calls.push(RestorePointCall::Diff {
            from: from.clone(),
            to: to.clone(),
            cap,
        });
        Ok(Diff::default())
    }
}
