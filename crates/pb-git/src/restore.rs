//! Restore points (D40): a patch's workdir recorded as commits in its private shadow repo.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::cli::{exclude_handoffs, run};
use crate::{CommitSha, GitError};

/// Files the user's repo doesn't track are left out above this size, unless overridden.
const DEFAULT_SIZE_LIMIT: u64 = 10 * 1024 * 1024;

/// Variables through which the caller's environment would point git at another repo,
/// index or object store, or change how pathspecs read. Shadow commands never inherit them.
const CALLER_GIT_ENV: [&str; 11] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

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
    /// Creates `shadow`, or opens it, as the shadow repo of `workdir`: a bare repo
    /// whose every command runs with `workdir` as its work tree, and which leaves out
    /// `.patchbay/handoffs/`. `alternates` is the user's repo's `objects` folder, when
    /// the workdir is in a repo: the shadow repo borrows its objects instead of copying
    /// them. All three paths must be absolute.
    pub fn init(
        shadow: &Path,
        workdir: &Path,
        alternates: Option<&Path>,
    ) -> Result<Self, GitError> {
        for path in [Some(shadow), Some(workdir), alternates]
            .into_iter()
            .flatten()
        {
            if path.is_relative() {
                return Err(GitError::RelativePath {
                    path: path.to_path_buf(),
                });
            }
        }
        // No templates: no sample hooks, and `info/exclude` holds only our line.
        let mut init = caller_free_git();
        init.args(["init", "--quiet", "--bare", "--template="])
            .arg(shadow);
        checked(&mut init, "init --bare", &[])?;
        exclude_handoffs(shadow)?;
        if let Some(objects) = alternates {
            write_alternates(shadow, objects)?;
        }
        Ok(Self {
            shadow: shadow.to_path_buf(),
            workdir: workdir.to_path_buf(),
            size_limit: DEFAULT_SIZE_LIMIT,
        })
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

/// `git`, cleared of the caller's [`CALLER_GIT_ENV`].
fn caller_free_git() -> Command {
    let mut git = Command::new("git");
    for var in CALLER_GIT_ENV {
        git.env_remove(var);
    }
    git
}

/// Runs `git`, returning its stdout, or [`GitError::Failed`] naming `what` ran.
fn checked(git: &mut Command, what: &str, stdin: &[u8]) -> Result<Vec<u8>, GitError> {
    let output = run(git, stdin)?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(GitError::Failed {
            command: what.to_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

/// Points the shadow repo's object lookups at `objects` as well as its own.
fn write_alternates(shadow: &Path, objects: &Path) -> Result<(), GitError> {
    let path = shadow.join("objects").join("info").join("alternates");
    let mut line = objects.as_os_str().as_encoded_bytes().to_vec();
    line.push(b'\n');
    fs::write(&path, line).map_err(|source| GitError::Alternates { path, source })
}
