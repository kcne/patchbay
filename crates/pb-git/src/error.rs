//! Why a git operation failed.

use std::path::PathBuf;

use pb_core::Branch;

/// A git operation failed; the variants a caller acts on are named, the rest is [`GitError::Failed`].
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// The `git` binary could not be run.
    #[error("could not run git: {source}")]
    GitMissing {
        /// Why spawning `git` failed.
        source: std::io::Error,
    },
    /// The given folder is not inside a git repository.
    #[error("not a git repository: {stderr}")]
    NotARepo {
        /// What git printed.
        stderr: String,
    },
    /// The branch to create already exists in the repo.
    #[error("branch `{}` already exists", branch.as_str())]
    BranchExists {
        /// The branch that exists.
        branch: Branch,
        /// What git printed, if git reported it.
        stderr: String,
    },
    /// Something already exists where the worktree should go.
    #[error("`{}` already exists", path.display())]
    PathExists {
        /// Where the worktree should have gone.
        path: PathBuf,
    },
    /// The worktree's path is relative; it must be absolute.
    #[error("`{}` is not an absolute path", path.display())]
    RelativePath {
        /// The path given.
        path: PathBuf,
    },
    /// The worktree's folder could not be created.
    #[error("could not create `{}`: {source}", path.display())]
    WorktreeFolder {
        /// Where the worktree should have gone.
        path: PathBuf,
        /// The I/O error.
        source: std::io::Error,
    },
    /// The repo's `info/exclude` could not be read or written.
    #[error("could not update `{}`: {source}", path.display())]
    Exclude {
        /// The exclude file.
        path: PathBuf,
        /// The I/O error.
        source: std::io::Error,
    },
    /// The shadow repo's `objects/info/alternates` could not be written.
    #[error("could not write `{}`: {source}", path.display())]
    Alternates {
        /// The alternates file.
        path: PathBuf,
        /// The I/O error.
        source: std::io::Error,
    },
    /// The shadow repo lacks objects the restore point needs, e.g. ones the user's repo
    /// pruned after lending them through alternates. The workdir was left as it was.
    #[error("restore point {commit} is incomplete: {missing}")]
    RestorePointIncomplete {
        /// The restore point's commit.
        commit: String,
        /// The missing objects, or what git printed.
        missing: String,
    },
    /// The shadow repo has no restore point with this commit.
    #[error("no restore point {commit}")]
    UnknownRestorePoint {
        /// The commit asked for.
        commit: String,
    },
    /// The workdir isn't there any more, e.g. deleted or on an unmounted volume.
    #[error("workdir `{}` is missing", path.display())]
    WorkdirMissing {
        /// The workdir.
        path: PathBuf,
    },
    /// Any other git failure.
    #[error("`git {command}` failed: {stderr}")]
    Failed {
        /// The git subcommand and its arguments.
        command: String,
        /// What git printed.
        stderr: String,
    },
}
