//! Restore points (D40): a patch's workdir recorded as commits in its private shadow repo.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::{CommitSha, GitError};

/// Records one patch's workdir as restore points in its shadow repo and puts it back (D40).
pub trait RestorePoints {
    /// Records the workdir as a restore point; returns the latest one when its tree is identical.
    fn snapshot(&self) -> Result<RestorePoint, GitError>;
    /// Records the workdir, then makes it match `to`; returns the restore point of the replaced state.
    fn restore(&self, to: &RestorePoint) -> Result<RestorePoint, GitError>;
    /// Per-file line counts from `a` to `b`.
    fn diff_stat(&self, a: &RestorePoint, b: &RestorePoint) -> Result<Vec<FileStat>, GitError>;
}

/// A commit in a shadow repo and its tree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RestorePoint {
    /// The commit, under `refs/restore/<n>`.
    pub commit: CommitSha,
    /// The workdir's files as git stored them.
    pub tree: TreeSha,
}

/// A full tree sha, as `git write-tree` prints it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TreeSha(String);

impl TreeSha {
    pub(crate) fn new(sha: impl Into<String>) -> Self {
        Self(sha.into())
    }

    /// The sha in hex.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TreeSha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// One file's change between two restore points; the counts are `None` for a binary file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    /// The file, relative to the workdir.
    pub path: PathBuf,
    /// Lines added.
    pub added: Option<u32>,
    /// Lines removed.
    pub removed: Option<u32>,
}

/// One patch's shadow repo, over the `git` binary. Blocking, like [`crate::GitCli`].
#[derive(Debug, Clone)]
pub struct ShadowRepo {
    shadow: PathBuf,
    workdir: PathBuf,
    size_limit: u64,
}

impl ShadowRepo {
    /// Creates `shadow`, or opens it, as the shadow repo of `workdir`.
    pub fn init(
        shadow: &Path,
        workdir: &Path,
        alternates: Option<&Path>,
    ) -> Result<Self, GitError> {
        let _ = (shadow, workdir, alternates);
        todo!()
    }

    /// Overrides the limit above which a file the user's repo doesn't track is left out.
    pub fn with_size_limit(self, bytes: u64) -> Self {
        Self {
            size_limit: bytes,
            ..self
        }
    }
}

impl RestorePoints for ShadowRepo {
    fn snapshot(&self) -> Result<RestorePoint, GitError> {
        todo!()
    }

    fn restore(&self, to: &RestorePoint) -> Result<RestorePoint, GitError> {
        let _ = to;
        todo!()
    }

    fn diff_stat(&self, a: &RestorePoint, b: &RestorePoint) -> Result<Vec<FileStat>, GitError> {
        let _ = (a, b);
        todo!()
    }
}
