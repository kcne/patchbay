//! [`GitCli`]: the [`Git`] port over the `git` binary.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use pb_core::Branch;

use crate::{CommitSha, Git, GitError, HANDOFFS_EXCLUDE, Worktree};

/// The `git` binary on PATH. Blocking: an async caller wraps calls in `spawn_blocking`.
#[derive(Debug, Clone, Copy, Default)]
pub struct GitCli;

impl Git for GitCli {
    fn create_worktree(
        &self,
        repo: &Path,
        branch: &Branch,
        at: &Path,
    ) -> Result<Worktree, GitError> {
        // Every check that can fail comes before git creates anything, so a
        // failure leaves no branch or worktree behind.
        if at.is_relative() {
            // The pre-check would resolve it against the cwd, git against `repo`.
            return Err(GitError::RelativePath {
                path: at.to_path_buf(),
            });
        }
        let common_dir = common_dir(repo)?;
        exclude_handoffs(&common_dir)?;
        let base = CommitSha::new(git_ok(repo, &["rev-parse", "--verify", "HEAD"])?);
        if fs::symlink_metadata(at).is_ok() {
            return Err(GitError::PathExists {
                path: at.to_path_buf(),
            });
        }
        if branch_exists(repo, branch)? {
            return Err(GitError::BranchExists {
                branch: branch.clone(),
                stderr: String::new(),
            });
        }

        let args = [
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("-b"),
            OsStr::new(branch.as_str()),
            OsStr::new("--"),
            at.as_os_str(),
            OsStr::new(base.as_str()),
        ];
        let run = git(repo, &args)?;
        if !run.success {
            let err = worktree_add_failed(branch, &args, run.stderr);
            if !matches!(err, GitError::BranchExists { .. }) {
                // `worktree add -b` makes the branch before the folder and keeps it when
                // the folder fails; a failing `post-checkout` hook keeps both. The
                // pre-check proved `at` absent, so this call made it. Best effort:
                // the original error is the one to report.
                if fs::symlink_metadata(at).is_ok() {
                    let remove = [
                        OsStr::new("worktree"),
                        OsStr::new("remove"),
                        OsStr::new("--force"),
                        OsStr::new("--"),
                        at.as_os_str(),
                    ];
                    let _ = git(repo, &remove);
                }
                let _ = git(repo, &["branch", "-D", "--", branch.as_str()]);
            }
            return Err(err);
        }
        Ok(Worktree {
            path: at.to_path_buf(),
            branch: branch.clone(),
            base,
        })
    }
}

/// What one `git` invocation printed.
struct GitRun {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Runs `git -C <repo> <args>`; fails only when git can't be started.
fn git<S: AsRef<OsStr>>(repo: &Path, args: &[S]) -> Result<GitRun, GitError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|source| GitError::GitMissing { source })?;
    Ok(GitRun {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

/// Runs git and returns its trimmed stdout, or [`GitError::Failed`].
fn git_ok(repo: &Path, args: &[&str]) -> Result<String, GitError> {
    let run = git(repo, args)?;
    if run.success {
        Ok(run.stdout)
    } else {
        Err(GitError::Failed {
            command: args.join(" "),
            stderr: run.stderr,
        })
    }
}

/// The repo's git common dir: `.git` of the main checkout, also when `repo` is a linked worktree.
fn common_dir(repo: &Path) -> Result<PathBuf, GitError> {
    let run = git(repo, &["rev-parse", "--git-common-dir"])?;
    if !run.success {
        return Err(GitError::NotARepo { stderr: run.stderr });
    }
    // Git prints it relative to `repo` in a main checkout; `join` keeps an absolute one as is.
    Ok(repo.join(run.stdout))
}

/// Adds `.patchbay/handoffs/` to `<common dir>/info/exclude` unless a line already says it.
fn exclude_handoffs(common_dir: &Path) -> Result<(), GitError> {
    let path = common_dir.join("info").join("exclude");
    append_once(&path).map_err(|source| GitError::Exclude { path, source })
}

fn append_once(path: &Path) -> io::Result<()> {
    // Bytes, not UTF-8: git reads this file as bytes, and users' patterns may be Latin-1.
    let existing = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    // Only the end: git keeps a pattern's leading spaces, so ` .patchbay/handoffs/` excludes nothing.
    if existing
        .split(|&b| b == b'\n')
        .any(|line| line.trim_ascii_end() == HANDOFFS_EXCLUDE.as_bytes())
    {
        return Ok(());
    }
    if let Some(info) = path.parent() {
        fs::create_dir_all(info)?;
    }
    let separator = if existing.is_empty() || existing.ends_with(b"\n") {
        ""
    } else {
        "\n"
    };
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{separator}{HANDOFFS_EXCLUDE}")
}

fn branch_exists(repo: &Path, branch: &Branch) -> Result<bool, GitError> {
    let reference = format!("refs/heads/{}", branch.as_str());
    let run = git(repo, &["show-ref", "--verify", "--quiet", &reference])?;
    Ok(run.success)
}

/// Maps a failed `git worktree add`. The pre-checks catch the usual causes;
/// this covers a race with another process creating the branch.
fn worktree_add_failed(branch: &Branch, args: &[&OsStr], stderr: String) -> GitError {
    if stderr.contains("a branch named") {
        return GitError::BranchExists {
            branch: branch.clone(),
            stderr,
        };
    }
    let command = args
        .iter()
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    GitError::Failed { command, stderr }
}
