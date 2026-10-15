//! [`GitCli`]: the [`Git`] port over the `git` binary.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;

use pb_core::{Branch, CommitSha};

use crate::{Git, GitError, HANDOFFS_EXCLUDE, Removed, UnfinishedWork, Worktree};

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
        // Every check that can fail comes before anything is created, and a failing
        // `worktree add` is rolled back, so an error leaves no branch or worktree behind.
        if at.is_relative() {
            // `claim` would resolve it against the cwd, git against `repo`.
            return Err(GitError::RelativePath {
                path: at.to_path_buf(),
            });
        }
        let common_dir = common_dir(repo)?;
        exclude_handoffs(&common_dir)?;
        let base = CommitSha::new(git_ok(repo, &["rev-parse", "--verify", "HEAD"])?);
        if branch_exists(repo, branch)? {
            if let Some(worktree) = made_before(repo, &common_dir, branch, at)? {
                return Ok(worktree);
            }
            return Err(GitError::BranchExists {
                branch: branch.clone(),
                stderr: String::new(),
            });
        }
        claim(at)?;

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
            // `at` is this call's: `claim` made it. A failing `post-checkout` hook
            // leaves it checked out; other failures leave it empty or let git delete it.
            // Best effort: the original error is the one to report.
            if checked_out_on(at, branch) {
                let remove = [
                    OsStr::new("worktree"),
                    OsStr::new("remove"),
                    OsStr::new("--force"),
                    OsStr::new("--"),
                    at.as_os_str(),
                ];
                let _ = git(repo, &remove);
            } else {
                let _ = fs::remove_dir(at);
            }
            if !matches!(err, GitError::BranchExists { .. }) {
                // `worktree add -b` makes the branch before the folder and keeps it
                // when the folder fails. A racer's branch makes git fail as
                // `BranchExists`, and that branch is not ours to delete.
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

    fn branch_exists(&self, repo: &Path, branch: &Branch) -> Result<bool, GitError> {
        branch_exists(repo, branch)
    }

    fn unfinished_work(
        &self,
        _at: &Path,
        _branch: &Branch,
    ) -> Result<Option<UnfinishedWork>, GitError> {
        todo!("unfinished_work")
    }

    fn remove_worktree(
        &self,
        _repo: &Path,
        _at: &Path,
        _branch: &Branch,
        _workdirs: &Path,
    ) -> Result<Removed, GitError> {
        todo!("remove_worktree")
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
    let output = run(Command::new("git").arg("-C").arg(repo).args(args), &[])?;
    Ok(GitRun {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

/// Runs a prepared git `command` with `stdin` as its input; fails only when git can't be started.
pub(crate) fn run(command: &mut Command, stdin: &[u8]) -> Result<Output, GitError> {
    let git_missing = |source| GitError::GitMissing { source };
    let mut child = command
        // Its own process group: the terminal's Ctrl-C reaches only the caller,
        // which decides when to stop, and never cuts a `worktree add` in half.
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(git_missing)?;
    let input = child.stdin.take();
    // Another thread writes stdin, so a git that prints while it reads can't fill its
    // stdout pipe and wait on us while we wait on it. A failed write shows in git's exit.
    thread::scope(|scope| {
        if let Some(mut pipe) = input {
            scope.spawn(move || pipe.write_all(stdin));
        }
        child.wait_with_output()
    })
    .map_err(git_missing)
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

/// Creates `at` as an empty folder, failing if anything is there already. Creating it
/// is atomic, so of several calls racing to one `at` exactly one goes on to run git; the
/// others never reach git, whose own cleanup would delete the winner's folder.
fn claim(at: &Path) -> Result<(), GitError> {
    let folder_error = |source| GitError::WorktreeFolder {
        path: at.to_path_buf(),
        source,
    };
    // A file in place of the parent also fails as `AlreadyExists`, but `at` is not there.
    if let Some(parent) = at.parent() {
        fs::create_dir_all(parent).map_err(folder_error)?;
    }
    match fs::create_dir(at) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(GitError::PathExists {
            path: at.to_path_buf(),
        }),
        Err(source) => Err(folder_error(source)),
    }
}

/// The worktree an earlier call made at `at` on `branch` of this repo, so a caller that
/// died before recording it can make it again harmlessly (D11). Its base is where the
/// branch leaves the repo's HEAD: the HEAD it was made from, unless that has moved back.
fn made_before(
    repo: &Path,
    repo_common_dir: &Path,
    branch: &Branch,
    at: &Path,
) -> Result<Option<Worktree>, GitError> {
    let ours = fs::symlink_metadata(at).is_ok()
        && git(at, &["rev-parse", "--show-toplevel"])
            .is_ok_and(|run| run.success && same_path(Path::new(&run.stdout), at))
        && common_dir(at).is_ok_and(|theirs| same_path(&theirs, repo_common_dir));
    if !ours {
        return Ok(None);
    }
    finish_if_half_made(at, branch)?;
    if !checked_out_on(at, branch) {
        return Ok(None);
    }
    let base = git_ok(repo, &["merge-base", "HEAD", branch.as_str()])?;
    Ok(Some(Worktree {
        path: at.to_path_buf(),
        branch: branch.clone(),
        base: CommitSha::new(base),
    }))
}

/// Finishes a worktree whose `git worktree add` was killed mid-way. git keeps it locked
/// until the checkout is done, so a lock on a worktree nobody has recorded yet means
/// nothing ran in it: pointing HEAD at `branch` and checking it out loses no work.
fn finish_if_half_made(at: &Path, branch: &Branch) -> Result<(), GitError> {
    let git_dir = PathBuf::from(git_ok(at, &["rev-parse", "--absolute-git-dir"])?);
    if fs::symlink_metadata(git_dir.join("locked")).is_err() {
        return Ok(());
    }
    let head = format!("refs/heads/{}", branch.as_str());
    git_ok(at, &["symbolic-ref", "HEAD", &head])?;
    git_ok(at, &["reset", "-q", "--hard", "--no-recurse-submodules"])?;
    git_ok(at, &["worktree", "unlock", "."])?;
    Ok(())
}

fn same_path(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Whether `at` is a checkout whose HEAD is `branch`.
fn checked_out_on(at: &Path, branch: &Branch) -> bool {
    fs::symlink_metadata(at).is_ok()
        && git(at, &["rev-parse", "--abbrev-ref", "HEAD"])
            .is_ok_and(|run| run.success && run.stdout == branch.as_str())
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
pub(crate) fn exclude_handoffs(common_dir: &Path) -> Result<(), GitError> {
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
    // `show-ref` fails the same way outside a repo, which isn't "no such branch".
    common_dir(repo)?;
    let reference = format!("refs/heads/{}", branch.as_str());
    let run = git(repo, &["show-ref", "--verify", "--quiet", &reference])?;
    Ok(run.success)
}

/// Maps a failed `git worktree add`. The pre-checks catch the usual causes;
/// this covers a race with another process creating the branch.
fn worktree_add_failed(branch: &Branch, args: &[&OsStr], stderr: String) -> GitError {
    // A racer that made the branch first fails us one of two ways, by how close the race was.
    let locked = format!(
        "cannot lock ref 'refs/heads/{}': reference already exists",
        branch.as_str()
    );
    if stderr.contains("a branch named") || stderr.contains(&locked) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_racer_holding_the_branch_ref_is_branch_exists() {
        // Git reports a racer that made the branch first in either of two ways; both
        // must keep the rollback from deleting the racer's branch.
        let stderr = "Preparing worktree (new branch 'pb/x')\n\
                      fatal: cannot lock ref 'refs/heads/pb/x': reference already exists";
        let args = [OsStr::new("worktree"), OsStr::new("add")];
        let err = worktree_add_failed(&Branch::new("pb/x"), &args, stderr.to_string());
        assert!(matches!(err, GitError::BranchExists { .. }), "{err:?}");
    }

    #[test]
    fn another_branchs_locked_ref_is_no_branch_exists() {
        let stderr = "fatal: cannot lock ref 'refs/heads/pb/y': reference already exists";
        let args = [OsStr::new("worktree"), OsStr::new("add")];
        let err = worktree_add_failed(&Branch::new("pb/x"), &args, stderr.to_string());
        assert!(matches!(err, GitError::Failed { .. }), "{err:?}");
    }
}
