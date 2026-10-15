//! Worktrees, branches, diff/stat and merge, by shelling out to git.
//!
//! [`Git`] is the port; [`GitCli`] runs the `git` binary on PATH, and `FakeGit`
//! (feature `fake`) records calls in memory for other crates' tests (D21).
//! [`RestorePoints`] is the port for one workdir's restore points (D40); [`RestoreRepo`]
//! keeps them under private refs in the workdir's own repo, and `FakeRestorePoints`
//! records calls.

mod cli;
mod error;
#[cfg(feature = "fake")]
mod fake;
mod path;
mod restore;

use std::path::{Path, PathBuf};

use pb_core::{Branch, CommitSha};

pub use cli::GitCli;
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

    /// Whether `repo` has a local branch named `branch`; `NotARepo` when
    /// `repo` isn't in a git repository.
    fn branch_exists(&self, repo: &Path, branch: &Branch) -> Result<bool, GitError>;
}

/// A worktree Patchbay created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    /// Where it was checked out.
    pub path: PathBuf,
    /// The branch it was created on.
    pub branch: Branch,
    /// The commit the branch started from: the repo's HEAD at the time.
    pub base: CommitSha,
}
