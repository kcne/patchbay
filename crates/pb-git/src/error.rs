//! Why a git operation failed.

use std::path::PathBuf;
use std::time::Duration;

use pb_core::Branch;

use crate::UnfinishedWork;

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
    /// The branch to check out is neither a local branch nor on `origin`, as last fetched.
    #[error("there is no local branch `{}`, nor one last fetched from origin; if it was pushed since, run `git fetch` first", branch.as_str())]
    BranchMissing {
        /// The branch asked for.
        branch: Branch,
    },
    /// The branch to check out is there under another spelling: on a disk that
    /// folds case, git takes both for one branch and would check it out twice.
    #[error("there is no branch `{}`, only `{}`", branch.as_str(), found.as_str())]
    BranchSpelled {
        /// The branch asked for.
        branch: Branch,
        /// The branch as the repo has it.
        found: Branch,
    },
    /// Another worktree has the branch checked out, or is rebasing or bisecting it.
    #[error("branch `{}` is checked out in `{}`{}", branch.as_str(), at.display(), if *prunable { ", which is gone or no longer a worktree; `git worktree prune` in the repo frees the branch" } else { "" })]
    BranchInUse {
        /// The branch asked for.
        branch: Branch,
        /// The worktree that has it.
        at: PathBuf,
        /// Whether its folder is gone or no longer a worktree, so `git worktree prune`
        /// frees the branch.
        prunable: bool,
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
    /// A path to keep in a set-aside worktree is not a plain path inside it.
    #[error("`{}` can't be kept: name a path inside the workdir, not `.git`, `.patchbay` or `.work`", path.display())]
    KeptPath {
        /// The path given.
        path: PathBuf,
    },
    /// The folder to set aside is not a linked worktree of the repo on the expected branch.
    #[error("`{}` is not this branch's worktree", path.display())]
    NotTheWorktree {
        /// The folder.
        path: PathBuf,
    },
    /// The worktree to set aside holds uncommitted files or a lock.
    #[error("`{}` holds unfinished work", path.display())]
    Unfinished {
        /// The worktree.
        path: PathBuf,
        /// What setting it aside would lose.
        work: Box<UnfinishedWork>,
    },
    /// The folder to take is not a set-aside worktree of the repo, or no longer a clean one.
    #[error("`{}` is not a set-aside worktree", path.display())]
    NotSetAside {
        /// The folder.
        path: PathBuf,
    },
    /// The record of how far setting a worktree aside or taking it got could not be written.
    #[error("could not write `{}`: {source}", path.display())]
    SetAsideRecord {
        /// The file in the worktree's git dir.
        path: PathBuf,
        /// The I/O error.
        source: std::io::Error,
    },
    /// The worktree's folder could not be created.
    #[error("could not create `{}`: {source}", path.display())]
    WorktreeFolder {
        /// Where the worktree should have gone.
        path: PathBuf,
        /// The I/O error.
        source: std::io::Error,
    },
    /// A worktree's folder could not be removed.
    #[error("could not remove `{}`: {source}", path.display())]
    RemoveFolder {
        /// The folder.
        path: PathBuf,
        /// The I/O error.
        source: std::io::Error,
    },
    /// A folder git no longer knows could not be read.
    #[error("could not read `{}`: {source}", path.display())]
    ReadFolder {
        /// The folder.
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
    /// The repo lacks the restore point or objects it needs, e.g. ones a `git gc`
    /// pruned. The workdir was left as it was.
    #[error("restore point {commit} is incomplete: {missing}")]
    RestorePointIncomplete {
        /// The restore point's commit.
        commit: String,
        /// The missing objects, or what git printed.
        missing: String,
    },
    /// The workdir isn't there any more, e.g. deleted or on an unmounted volume.
    #[error("workdir `{}` is missing", path.display())]
    WorkdirMissing {
        /// The workdir.
        path: PathBuf,
    },
    /// The private repo of a workdir outside git is not a valid repo but holds restore
    /// points; it is left as it was, never replaced, so they can be recovered.
    #[error("private repo `{}` is broken and holds restore points", path.display())]
    PrivateRepoBroken {
        /// The private repo's git dir.
        path: PathBuf,
    },
    /// The private repo of a workdir outside git could not be created.
    #[error("could not create private repo `{}`: {source}", path.display())]
    PrivateRepo {
        /// The private repo's git dir.
        path: PathBuf,
        /// The I/O error.
        source: std::io::Error,
    },
    /// A restore couldn't remove files it should have, e.g. in a read-only folder: git
    /// only warns, so the workdir would look restored and still hold them. What the
    /// workdir held before is the restore's saved point.
    #[error("the restore couldn't remove {}", paths.iter().map(|path| path.display().to_string()).collect::<Vec<_>>().join(", "))]
    RestoreLeftFiles {
        /// The files still there, relative to the workdir.
        paths: Vec<PathBuf>,
    },
    /// git ran past its time limit and was killed.
    #[error("`git {command}` gave no answer in {}s and was killed", after.as_secs())]
    TimedOut {
        /// The git subcommand and its arguments.
        command: String,
        /// The limit it ran past.
        after: Duration,
    },
    /// The caller stopped, so git was killed before it ended.
    #[error("`git {command}` was killed: stopping")]
    Stopped {
        /// The git subcommand and its arguments.
        command: String,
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
