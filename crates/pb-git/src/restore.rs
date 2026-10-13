//! Restore points (D40): a workdir recorded as commits under private refs in its own repo.

use std::fmt;
use std::path::{Path, PathBuf};

use pb_core::{CommitSha, PatchId, RunKey};

use crate::GitError;

/// Files the user's repo doesn't track are left out above this size, unless overridden.
const DEFAULT_SIZE_LIMIT: u64 = 10 * 1024 * 1024;

/// Every restore point's ref starts with this, then the patch: `refs/patchbay/<patch>/`.
const RESTORE_REFS: &str = "refs/patchbay/";

/// The name a restore point is stored under: `refs/patchbay/<patch>/<run>/<at>`, shown by `Display`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RestorePointName {
    /// The patch whose workdir it records.
    pub patch: PatchId,
    /// The run it was taken for.
    pub run: RunKey,
    /// Which end of the run.
    pub at: RunBoundary,
}

/// A run key's segments always end in `#<n>`, so no run's folder of refs is named
/// like a leaf: a parent run's `start` and its child runs' refs can't clash.
impl fmt::Display for RestorePointName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{RESTORE_REFS}{}/{}/{}",
            self.patch,
            self.run,
            self.at.leaf()
        )
    }
}

/// Which end of a run a restore point was taken at.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunBoundary {
    /// Before the run's first terminal started.
    Start,
    /// When the run exited or was done.
    End,
    /// The state a restore replaced, so it can be undone.
    Replaced,
}

impl RunBoundary {
    /// The last part of the ref.
    fn leaf(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::End => "end",
            Self::Replaced => "replaced",
        }
    }
}

/// Records a workdir as restore points and puts it back (D40). One per patch workdir.
pub trait RestorePoints {
    /// Records the workdir under `name`; an identical tree gives the same commit.
    fn take(&self, name: &RestorePointName) -> Result<CommitSha, GitError>;
    /// Records the workdir under `save_as`, then makes it match `point`; returns the saved point.
    fn restore(&self, point: &CommitSha, save_as: &RestorePointName)
    -> Result<CommitSha, GitError>;
    /// Per-file stat and unified diff from `from` to `to`.
    fn diff(&self, from: &CommitSha, to: &CommitSha) -> Result<Diff, GitError>;
}

/// Changes between two restore points.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diff {
    /// Each changed file, in path order.
    pub files: Vec<FileStat>,
    /// The changes as a unified diff; a binary file shows as "Binary files … differ".
    pub unified: String,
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

/// A workdir's restore points in its own repo, or in a private one outside git.
#[derive(Debug, Clone)]
pub struct RestoreRepo {
    git_dir: PathBuf,
    size_limit: u64,
}

impl RestoreRepo {
    /// Opens the repo `workdir` is in, or creates/opens `private_git_dir` when it is in none. Absolute paths.
    pub fn open(workdir: &Path, private_git_dir: &Path) -> Result<Self, GitError> {
        todo!()
    }

    /// Overrides the limit above which a file the user's repo doesn't track is left out.
    pub fn with_size_limit(self, bytes: u64) -> Self {
        Self {
            size_limit: bytes,
            ..self
        }
    }

    /// The git dir holding the refs (the common dir for a worktree): what removal is keyed by.
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }
}

impl RestorePoints for RestoreRepo {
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

/// Deletes every ref under `refs/patchbay/<patch>/` in the repo at `git_dir`; the workdir may be gone.
pub fn remove_restore_points(git_dir: &Path, patch: &PatchId) -> Result<(), GitError> {
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(run: &str, at: RunBoundary) -> RestorePointName {
        RestorePointName {
            patch: PatchId::from_uuid(uuid::Uuid::from_u128(0xab)),
            run: run.parse().unwrap(),
            at,
        }
    }

    #[test]
    fn nested_run_keys_map_to_ref_paths() {
        let parent = name("s1/research#1", RunBoundary::End);
        let child = name("s1/research#1/reader.2#1", RunBoundary::Start);
        let replaced = name("s2/impl#3", RunBoundary::Replaced);

        let refs = [parent, child, replaced].map(|name| name.to_string());

        assert_eq!(
            refs,
            [
                "refs/patchbay/00000000-0000-0000-0000-0000000000ab/s1/research#1/end",
                "refs/patchbay/00000000-0000-0000-0000-0000000000ab/s1/research#1/reader.2#1/start",
                "refs/patchbay/00000000-0000-0000-0000-0000000000ab/s2/impl#3/replaced",
            ]
        );
    }
}
