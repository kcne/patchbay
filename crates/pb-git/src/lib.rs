//! Worktrees, branches, diff/stat and merge, by shelling out to git.
//!
//! [`Git`] is the port; [`GitCli`] runs the `git` binary on PATH, and `FakeGit`
//! (feature `fake`) records calls in memory for other crates' tests (D21).
//! [`RestorePoints`] is the port for one patch's restore points (D40); [`ShadowRepo`]
//! keeps them in the patch's shadow repo, and `FakeRestorePoints` records calls.

mod cli;
mod error;
#[cfg(feature = "fake")]
mod fake;
mod path;
mod restore;

use std::fmt;
use std::path::{Path, PathBuf};

use pb_core::Branch;

pub use cli::GitCli;
pub use error::GitError;
#[cfg(feature = "fake")]
pub use fake::{FakeGit, FakeRestorePoints, RestorePointCall};
pub use path::default_worktree_path;
pub use restore::{FileStat, RestorePoint, RestorePoints, ShadowRepo, TreeSha};

/// The line `create_worktree` keeps in the repo's `info/exclude`: handoffs stay
/// out of `git status` without touching committed files (D24).
const HANDOFFS_EXCLUDE: &str = ".patchbay/handoffs/";

/// Creates worktrees in a user's repo.
pub trait Git {
    /// Creates `at` as a worktree on the new branch `branch`, from the repo's
    /// HEAD, after excluding `.patchbay/handoffs/` in the repo's `info/exclude`.
    /// `at` must be absolute.
    fn create_worktree(
        &self,
        repo: &Path,
        branch: &Branch,
        at: &Path,
    ) -> Result<Worktree, GitError>;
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

/// A full commit sha, as `git rev-parse` prints it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommitSha(String);

impl CommitSha {
    fn new(sha: impl Into<String>) -> Self {
        Self(sha.into())
    }

    /// The sha in hex.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CommitSha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
