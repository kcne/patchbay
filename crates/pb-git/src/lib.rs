//! Worktrees, branches, diff/stat and merge, by shelling out to git.
//!
//! [`Git`] is the port; [`GitCli`] runs the `git` binary on PATH, and `FakeGit`
//! (feature `fake`) records calls in memory for other crates' tests (D21).
//! [`RestorePoints`] is the port for one workdir's restore points (D40); [`RestoreRepo`]
//! keeps them under private refs in the workdir's own repo, and `FakeRestorePoints`
//! records calls.

mod aside;
mod cli;
mod error;
#[cfg(feature = "fake")]
mod fake;
mod path;
mod restore;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use pb_core::{Branch, CommitSha};

pub use cli::{GitCli, branch_name_is_valid, common_dir, remote_url, top_level};
pub use error::GitError;
#[cfg(feature = "fake")]
pub use fake::{FakeGit, FakeRestorePoints, RestorePointCall};
pub use path::default_worktree_path;
pub use restore::{
    Diff, FileStat, RestorePointName, RestorePoints, RestoreRepo, RunBoundary,
    remove_restore_points,
};

/// The line `create_worktree` keeps in the repo's `info/exclude`: handoffs stay
/// out of `git status` without touching committed files (D24).
const HANDOFFS_EXCLUDE: &str = ".patchbay/handoffs/";

/// Creates worktrees in a user's repo.
pub trait Git {
    /// Creates `at` as a worktree on the new branch `branch`, from the repo's
    /// HEAD, after excluding `.patchbay/handoffs/` in the repo's `info/exclude`.
    /// `at` must be absolute. When an earlier call already made `at` on
    /// `branch`, returns that worktree instead of `BranchExists` (D11).
    fn create_worktree(
        &self,
        repo: &Path,
        branch: &Branch,
        at: &Path,
    ) -> Result<Worktree, GitError>;

    /// Creates `at` as a worktree of the existing branch `branch`: the local
    /// one, else `origin/<branch>`, which a new local branch tracks. Refuses a
    /// branch that is in neither ([`GitError::BranchMissing`]), that is only there
    /// under another spelling ([`GitError::BranchSpelled`]) or that another
    /// worktree has checked out ([`GitError::BranchInUse`]). The worktree's
    /// base is the branch's tip. Like [`Git::create_worktree`] otherwise.
    fn checkout_worktree(
        &self,
        repo: &Path,
        branch: &Branch,
        at: &Path,
    ) -> Result<Worktree, GitError>;

    /// Whether [`Git::checkout_worktree`] can check `branch` out, and why not.
    fn can_check_out(&self, repo: &Path, branch: &Branch) -> Result<(), GitError>;

    /// [`Git::unfinished_work`] when the branch stays: its commits are not lost,
    /// only files, a lock and commits on a detached HEAD.
    fn unfinished_work_keeping_branch(
        &self,
        repo: &Path,
        at: &Path,
        branch: &Branch,
    ) -> Result<Option<UnfinishedWork>, GitError>;

    /// [`Git::remove_worktree`], leaving `branch` in `repo`.
    fn remove_worktree_keeping_branch(
        &self,
        repo: &Path,
        at: &Path,
        workdirs: &Path,
    ) -> Result<Removed, GitError>;

    /// Sets the finished worktree `at` of `repo` aside, so that [`Git::take_worktree`] can
    /// give it to another branch: detaches HEAD, deletes `branch` unless `keep_branch`,
    /// drops every tracked change, including ones an index mark hides, and removes
    /// everything untracked or ignored except the `kept` paths, which match from the
    /// worktree's root. Nothing inside a submodule is kept. Uncommitted or untracked files
    /// and a lock are refused ([`GitError::Unfinished`]); commits are the caller's
    /// question, asked with [`Git::unfinished_work`] as before a removal. Returns the
    /// other worktree that has `branch` checked out, which is then kept. Harmless to
    /// repeat (D11): once it is set aside, a repeat changes nothing, not even what was
    /// kept, and a worktree taken meanwhile is refused ([`GitError::NotTheWorktree`]).
    fn set_aside_worktree(
        &self,
        repo: &Path,
        at: &Path,
        branch: &Branch,
        keep_branch: bool,
        kept: &[PathBuf],
    ) -> Result<Option<PathBuf>, GitError>;

    /// Gives the set-aside worktree `at` to `branch`, with the base and result that
    /// [`Git::checkout_worktree`] (`reuse_branch`) or [`Git::create_worktree`] would give.
    /// Only files that differ are written, or every tracked file when a `.gitattributes`
    /// differs, as those change how files are written. A folder that is not a set-aside,
    /// clean, detached worktree of `repo` is refused ([`GitError::NotSetAside`]). Harmless
    /// to repeat (D11).
    fn take_worktree(
        &self,
        repo: &Path,
        branch: &Branch,
        at: &Path,
        reuse_branch: bool,
    ) -> Result<Worktree, GitError>;

    /// Whether `repo` has a local branch named `branch`; `NotARepo` when
    /// `repo` isn't in a git repository.
    fn branch_exists(&self, repo: &Path, branch: &Branch) -> Result<bool, GitError>;

    /// What removing the worktree `at` of `repo` would lose: none when it is clean.
    fn unfinished_work(
        &self,
        repo: &Path,
        at: &Path,
        branch: &Branch,
    ) -> Result<Option<UnfinishedWork>, GitError>;

    /// Whether the work of `branch` has landed in the default branch of `repo`: by a
    /// fast-forward, a merge commit, or a squash or rebase merge, which leave no ancestry.
    /// A branch still at `base`, the commit it was made from, has no work to land.
    fn merged(
        &self,
        repo: &Path,
        branch: &Branch,
        base: Option<&CommitSha>,
    ) -> Result<bool, GitError>;

    /// Fetches the default branch of `repo` from its `origin` into
    /// `refs/remotes/origin/<name>`, so [`Git::merged`] sees what was merged on the
    /// remote. Never moves a local branch. [`Fetched::NoRemote`] when there is no
    /// `origin` or it has no such branch; fails when it can't be reached. Kills git
    /// after `limit` ([`GitError::TimedOut`]) or once `stopped` is set
    /// ([`GitError::Stopped`]), so a remote that never answers holds up no one.
    fn fetch_default_branch(
        &self,
        repo: &Path,
        limit: Duration,
        stopped: &AtomicBool,
    ) -> Result<Fetched, GitError>;

    /// Removes the worktree `at` and `branch` from `repo`; what is already gone is
    /// fine (D11). `workdirs` is Patchbay's own folder: a folder git forgot is
    /// deleted only under it.
    fn remove_worktree(
        &self,
        repo: &Path,
        at: &Path,
        branch: &Branch,
        workdirs: &Path,
    ) -> Result<Removed, GitError>;
}

/// What [`Git::fetch_default_branch`] found.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetched {
    /// The default branch came from `origin`.
    Updated,
    /// Nothing to fetch from: no `origin`, or one without the default branch.
    NoRemote,
}

/// What removing a worktree would lose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfinishedWork {
    /// Files with uncommitted changes, or not yet tracked, relative to the worktree.
    pub changed: Vec<PathBuf>,
    /// Commits on the branch (or a detached HEAD) that no other branch, tag or remote has.
    pub commits: u32,
    /// The tip of those commits.
    pub tip: Option<CommitSha>,
    /// Why the worktree is locked, if it is.
    pub locked: Option<String>,
}

/// How far `remove_worktree` got; the person's own leftovers are kept, not an error.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removed {
    /// The worktree and the branch are gone.
    All,
    /// The branch is checked out in another worktree, so it was kept.
    BranchInUse {
        /// The other worktree.
        at: PathBuf,
    },
    /// git no longer knew the folder and it lies outside Patchbay's workdirs, so it was left.
    /// The branch went as with [`Removed::All`], unless checked out in another worktree.
    FolderLeft {
        /// The folder.
        at: PathBuf,
        /// The other worktree the branch is checked out in, so it was kept.
        branch_in_use: Option<PathBuf>,
    },
}

/// A worktree Patchbay created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    /// Where it was checked out.
    pub path: PathBuf,
    /// The branch it was created on.
    pub branch: Branch,
    /// The commit the branch was at then: the repo's HEAD for a new one, else its tip.
    pub base: CommitSha,
}
