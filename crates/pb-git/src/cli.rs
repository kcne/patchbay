//! [`GitCli`]: the [`Git`] port over the `git` binary.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;

use pb_core::{Branch, CommitSha};

use crate::aside;
use crate::{Fetched, Git, GitError, HANDOFFS_EXCLUDE, Removed, UnfinishedWork, Worktree};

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
            if made_before(&common_dir, branch, at)? {
                // Where the branch leaves the repo's HEAD: the HEAD it was made
                // from, unless that has moved back.
                let base = git_ok(repo, &["merge-base", "HEAD", branch.as_str()])?;
                return Ok(Worktree {
                    path: at.to_path_buf(),
                    branch: branch.clone(),
                    base: CommitSha::new(base),
                });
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
            roll_back_add(repo, branch, at);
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

    fn checkout_worktree(
        &self,
        repo: &Path,
        branch: &Branch,
        at: &Path,
    ) -> Result<Worktree, GitError> {
        if at.is_relative() {
            return Err(GitError::RelativePath {
                path: at.to_path_buf(),
            });
        }
        let common_dir = common_dir(repo)?;
        exclude_handoffs(&common_dir)?;
        // A call made again (D11): the worktree is there, on the branch.
        if made_before(&common_dir, branch, at)? {
            return Ok(Worktree {
                path: at.to_path_buf(),
                branch: branch.clone(),
                base: tip_of(repo, branch)?,
            });
        }
        let source = source_of(repo, branch)?;
        claim(at)?;

        let mut args = vec![OsStr::new("worktree"), OsStr::new("add")];
        let upstream = format!("origin/{}", branch.as_str());
        match source {
            Source::Local => args.extend([
                OsStr::new("--"),
                at.as_os_str(),
                OsStr::new(branch.as_str()),
            ]),
            Source::Origin => args.extend([
                OsStr::new("--track"),
                OsStr::new("-b"),
                OsStr::new(branch.as_str()),
                OsStr::new("--"),
                at.as_os_str(),
                OsStr::new(&upstream),
            ]),
        }
        let run = git(repo, &args)?;
        if !run.success {
            let err = worktree_add_failed(branch, &args, run.stderr);
            roll_back_add(repo, branch, at);
            // Only a branch this call made goes; a racer's makes git fail as
            // `BranchExists`.
            if matches!(source, Source::Origin) && !matches!(err, GitError::BranchExists { .. }) {
                let _ = git(repo, &["branch", "-D", "--", branch.as_str()]);
            }
            return Err(err);
        }
        Ok(Worktree {
            path: at.to_path_buf(),
            branch: branch.clone(),
            base: tip_of(repo, branch)?,
        })
    }

    fn can_check_out(&self, repo: &Path, branch: &Branch) -> Result<(), GitError> {
        source_of(repo, branch).map(drop)
    }

    fn unfinished_work_keeping_branch(
        &self,
        repo: &Path,
        at: &Path,
        branch: &Branch,
    ) -> Result<Option<UnfinishedWork>, GitError> {
        let Some(mut work) = self.unfinished_work(repo, at, branch)? else {
            return Ok(None);
        };
        // Only a detached HEAD can hold commits that go with the worktree.
        (work.commits, work.tip) = if git(at, &["rev-parse", "--git-dir"]).is_ok_and(|r| r.success)
        {
            commits_no_ref_has(at)?
        } else {
            (0, None)
        };
        let nothing = work.changed.is_empty() && work.commits == 0 && work.locked.is_none();
        Ok((!nothing).then_some(work))
    }

    fn remove_worktree_keeping_branch(
        &self,
        repo: &Path,
        at: &Path,
        workdirs: &Path,
    ) -> Result<Removed, GitError> {
        let left = remove_folder(repo, at, workdirs)?;
        if is_repo(repo) {
            git_ok(repo, &["worktree", "prune"])?;
        }
        Ok(match left {
            Some(at) => Removed::FolderLeft {
                at,
                branch_in_use: None,
            },
            None => Removed::All,
        })
    }

    fn set_aside_worktree(
        &self,
        repo: &Path,
        at: &Path,
        branch: &Branch,
        keep_branch: bool,
        kept: &[PathBuf],
    ) -> Result<Option<PathBuf>, GitError> {
        aside::set_aside(repo, at, branch, keep_branch, kept)
    }

    fn take_worktree(
        &self,
        repo: &Path,
        branch: &Branch,
        at: &Path,
        reuse_branch: bool,
    ) -> Result<Worktree, GitError> {
        aside::take(repo, branch, at, reuse_branch)
    }

    fn branch_exists(&self, repo: &Path, branch: &Branch) -> Result<bool, GitError> {
        branch_exists(repo, branch)
    }

    fn merged(
        &self,
        repo: &Path,
        branch: &Branch,
        base: Option<&CommitSha>,
    ) -> Result<bool, GitError> {
        let reference = format!("refs/heads/{}", branch.as_str());
        let tip = git(repo, &["rev-parse", "--verify", "--quiet", &reference])?;
        // Without a base, a branch that never moved can't be told from a merged one.
        let Some(base) = base else {
            return Ok(false);
        };
        if !tip.success || tip.stdout == base.as_str() {
            return Ok(false);
        }
        // Commits that undo each other leave nothing to land.
        let changes = git(repo, &["diff", "--quiet", base.as_str(), &tip.stdout])?;
        if changes.success {
            return Ok(false);
        }
        let target = default_branch_ref(repo)?;
        let ancestor = git(repo, &["merge-base", "--is-ancestor", &tip.stdout, &target])?;
        if ancestor.success {
            return Ok(true);
        }
        // A squash or rebase merge leaves no ancestry: merging the branch in again
        // changes nothing when its diff is already there. Conflicts mean it is not.
        let merge = git(repo, &["merge-tree", "--write-tree", &target, &tip.stdout])?;
        if !merge.success {
            return Ok(false);
        }
        let target_tree = git_ok(repo, &["rev-parse", &format!("{target}^{{tree}}")])?;
        Ok(merge.stdout.lines().next() == Some(target_tree.as_str()))
    }

    fn fetch_default_branch(
        &self,
        repo: &Path,
        limit: Duration,
        stopped: &AtomicBool,
    ) -> Result<Fetched, GitError> {
        if !git(repo, &["config", "--get", "remote.origin.url"])?.success {
            return Ok(Fetched::NoRemote);
        }
        let target = default_branch_ref(repo)?;
        let name = target
            .strip_prefix("refs/remotes/origin/")
            .or_else(|| target.strip_prefix("refs/heads/"))
            .unwrap_or(&target);
        let refspec = format!("+refs/heads/{name}:refs/remotes/origin/{name}");
        let args = ["fetch", "--quiet", "--no-tags", "origin", &refspec];
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(repo)
            .args(args)
            // A daemon has no one to type a password: a remote that wants one fails.
            .env("GIT_TERMINAL_PROMPT", "0")
            // Its messages are read below, so in the one language they are matched in.
            .env("LC_ALL", "C");
        let output = run_killable(&mut command, &args.join(" "), limit, stopped)?;
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if output.status.success() {
            Ok(Fetched::Updated)
        } else if stderr.contains("couldn't find remote ref") {
            Ok(Fetched::NoRemote)
        } else {
            Err(GitError::Failed {
                command: args.join(" "),
                stderr,
            })
        }
    }

    fn unfinished_work(
        &self,
        repo: &Path,
        at: &Path,
        branch: &Branch,
    ) -> Result<Option<UnfinishedWork>, GitError> {
        if fs::symlink_metadata(at).is_err() {
            // Nothing there to lose.
            return Ok(None);
        }
        if !git(at, &["rev-parse", "--git-dir"]).is_ok_and(|run| run.success) {
            return unfinished_work_git_forgot(repo, at, branch);
        }
        // Only looks: by default a status locks the index and may write it, and a take
        // that needs it at that moment would fail.
        let status = git_ok(
            at,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
            ],
        )?;
        let changed = changed_paths(&status);
        let (commits, tip) = commits_no_other_ref_has(at, branch, true)?;
        let locked = lock_of(at, at)?;
        if changed.is_empty() && commits == 0 && locked.is_none() {
            return Ok(None);
        }
        Ok(Some(UnfinishedWork {
            changed,
            commits,
            tip,
            locked,
        }))
    }

    fn remove_worktree(
        &self,
        repo: &Path,
        at: &Path,
        branch: &Branch,
        workdirs: &Path,
    ) -> Result<Removed, GitError> {
        // Every step is harmless to repeat, so a call cut short is made again (D11).
        let repo_left = is_its_repo(repo, at);
        let left = remove_folder(repo, at, workdirs)?;
        // A repo deleted, or no longer a git repo, has no branch left to delete.
        let branch_in_use = if repo_left {
            delete_branch(repo, branch)?
        } else {
            None
        };
        Ok(match (left, branch_in_use) {
            (Some(at), branch_in_use) => Removed::FolderLeft { at, branch_in_use },
            (None, Some(at)) => Removed::BranchInUse { at },
            (None, None) => Removed::All,
        })
    }
}

/// Removes the worktree folder `at`; the folder left behind when it isn't
/// Patchbay's to delete. Harmless to repeat.
fn remove_folder(repo: &Path, at: &Path, workdirs: &Path) -> Result<Option<PathBuf>, GitError> {
    let registered = is_its_repo(repo, at) && worktree_entry(repo, at).is_some();
    if registered {
        // `-f -f` also removes a locked worktree and one with changes.
        let at_arg = [
            OsStr::new("worktree"),
            OsStr::new("remove"),
            OsStr::new("-f"),
            OsStr::new("-f"),
            OsStr::new("--"),
            at.as_os_str(),
        ];
        let run = git(repo, &at_arg)?;
        if !run.success && fs::symlink_metadata(at).is_err() {
            // The folder is gone and git still knows it: the caller prunes.
        } else if !run.success && !is_under(at, workdirs) {
            return Err(GitError::Failed {
                command: format!("worktree remove -f -f -- {}", at.display()),
                stderr: run.stderr,
            });
        }
    }
    let mut left = None;
    if fs::symlink_metadata(at).is_ok() {
        if is_under(at, workdirs) {
            // git forgot the folder, or could not finish removing it.
            fs::remove_dir_all(at).map_err(|source| GitError::RemoveFolder {
                path: at.to_path_buf(),
                source,
            })?;
        } else {
            // Not Patchbay's to delete; git no longer ties it to the branch.
            left = Some(at.to_path_buf());
        }
    }
    Ok(left)
}

/// Undoes a failed `worktree add` at `at`, which `claim` made for this call. A
/// failing `post-checkout` hook leaves it checked out; other failures leave it
/// empty or let git delete it. Best effort: the first error is the one to report.
fn roll_back_add(repo: &Path, branch: &Branch, at: &Path) {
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
}

/// Where a branch to check out comes from.
#[derive(Clone, Copy)]
pub(crate) enum Source {
    Local,
    /// Only on `origin`: a local branch tracks it.
    Origin,
}

/// Where `branch` can be checked out from, or why it can't be.
pub(crate) fn source_of(repo: &Path, branch: &Branch) -> Result<Source, GitError> {
    if is_listed(repo, "refs/heads/", branch)? {
        return match checked_out_elsewhere(repo, branch) {
            Some(holder) => Err(GitError::BranchInUse {
                branch: branch.clone(),
                at: holder.path,
                prunable: holder.prunable,
            }),
            None => Ok(Source::Local),
        };
    }
    if is_listed(repo, "refs/remotes/origin/", branch)? {
        return Ok(Source::Origin);
    }
    Err(GitError::BranchMissing {
        branch: branch.clone(),
    })
}

/// Whether `under` has a ref spelled exactly as `branch`; an error when git
/// would take one spelled in another case for it.
fn is_listed(repo: &Path, under: &str, branch: &Branch) -> Result<bool, GitError> {
    let refs = git_ok(repo, &["for-each-ref", "--format=%(refname)", under])?;
    let names = || refs.lines().filter_map(|name| name.strip_prefix(under));
    if names().any(|name| name == branch.as_str()) {
        return Ok(true);
    }
    let Some(found) = names().find(|name| same_but_for_case(name, branch.as_str())) else {
        return Ok(false);
    };
    // `show-ref` finds the ref file of `topic` under `Topic` when the disk folds
    // case, even if the repo's config doesn't say so. It misses a packed ref.
    let reference = format!("{under}{}", branch.as_str());
    if folds_case(repo) || git(repo, &["show-ref", "--verify", "--quiet", &reference])?.success {
        return Err(GitError::BranchSpelled {
            branch: branch.clone(),
            found: Branch::new(found),
        });
    }
    Ok(false)
}

/// Whether the repo's disk folds case, as git found when it made the repo: then
/// `topic` and `Topic` share one ref file.
fn folds_case(repo: &Path) -> bool {
    git(repo, &["config", "--type=bool", "--get", "core.ignorecase"])
        .is_ok_and(|run| run.stdout == "true")
}

fn same_but_for_case(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The commit the local branch `branch` points at.
pub(crate) fn tip_of(repo: &Path, branch: &Branch) -> Result<CommitSha, GitError> {
    let reference = format!("refs/heads/{}", branch.as_str());
    git_ok(repo, &["rev-parse", "--verify", &reference]).map(CommitSha::new)
}

/// The commits on `HEAD` of `at` that no branch, tag or remote has.
fn commits_no_ref_has(at: &Path) -> Result<(u32, Option<CommitSha>), GitError> {
    let args = [
        "rev-list",
        "HEAD",
        "--not",
        "--branches",
        "--remotes",
        "--tags",
    ];
    let run = git(at, &args)?;
    if !run.success {
        // An unborn HEAD has no commits to lose.
        return Ok((0, None));
    }
    Ok(counted(&run.stdout))
}

/// How many commits `rev-list` printed, and the newest.
fn counted(rev_list: &str) -> (u32, Option<CommitSha>) {
    let commits: Vec<&str> = rev_list.lines().collect();
    let tip = commits.first().map(|sha| CommitSha::new(*sha));
    (u32::try_from(commits.len()).unwrap_or(u32::MAX), tip)
}

/// Deletes `branch` from `repo` unless another worktree has it checked out: then it is
/// kept, and that worktree returned.
pub(crate) fn delete_branch(repo: &Path, branch: &Branch) -> Result<Option<PathBuf>, GitError> {
    git_ok(repo, &["worktree", "prune"])?;
    if !branch_exists(repo, branch)? {
        return Ok(None);
    }
    if let Some(other) = checked_out_elsewhere(repo, branch) {
        return Ok(Some(other.path));
    }
    git_ok(repo, &["branch", "-D", "--", branch.as_str()])?;
    Ok(None)
}

/// Whether `path` is inside `dir`, and not `dir` itself.
fn is_under(path: &Path, dir: &Path) -> bool {
    path != dir && path.starts_with(dir)
}

/// The paths of `git status --porcelain=v1 -z`: `XY path`, and a rename or copy
/// is followed by the path it came from.
fn changed_paths(status: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut fields = status.split('\0').filter(|field| !field.is_empty());
    while let Some(field) = fields.next() {
        let Some(path) = field.get(3..) else { continue };
        paths.push(PathBuf::from(path));
        if field.starts_with(['R', 'C']) || field[1..].starts_with(['R', 'C']) {
            fields.next();
        }
    }
    paths
}

/// What removing `at` would lose when git no longer reads it as a worktree (its admin dir
/// was pruned): every file in it, since git can't tell the committed ones, and the
/// branch's own commits in `repo`, where `remove_worktree` deletes the branch.
fn unfinished_work_git_forgot(
    repo: &Path,
    at: &Path,
    branch: &Branch,
) -> Result<Option<UnfinishedWork>, GitError> {
    let mut changed = Vec::new();
    files_under(at, Path::new(""), &mut changed).map_err(|source| GitError::ReadFolder {
        path: at.to_path_buf(),
        source,
    })?;
    let (commits, tip) = if is_its_repo(repo, at) {
        commits_no_other_ref_has(repo, branch, false)?
    } else {
        (0, None)
    };
    if changed.is_empty() && commits == 0 {
        return Ok(None);
    }
    Ok(Some(UnfinishedWork {
        changed,
        commits,
        tip,
        locked: None,
    }))
}

/// The files under `dir`, as paths relative to the worktree. Its `.git` and Patchbay's
/// `.patchbay` aren't the person's work; a symlink is listed, not followed.
fn files_under(dir: &Path, relative: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = relative.join(entry.file_name());
        if relative.as_os_str().is_empty()
            && (name == Path::new(".git") || name == Path::new(".patchbay"))
        {
            continue;
        }
        if entry.file_type()?.is_dir() {
            files_under(&entry.path(), &name, files)?;
        } else {
            files.push(name);
        }
    }
    Ok(())
}

/// Whether `repo` is still the git repo of the worktree `at`: a repo, and the one `at`'s
/// `.git` file names when it has one. A repo that lost its `.git` inside another repo
/// would otherwise make git act on the outer one.
fn is_its_repo(repo: &Path, at: &Path) -> bool {
    if !is_repo(repo) {
        return false;
    }
    match named_common_dir(at) {
        Some(named) => common_dir(repo).is_ok_and(|ours| same_path(&named, &ours)),
        None => true,
    }
}

/// The common dir a worktree's `.git` file names (`gitdir: <common>/worktrees/<name>`).
fn named_common_dir(at: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(at.join(".git")).ok()?;
    // A relative path (`worktree.useRelativePaths`) is relative to the worktree; `join`
    // keeps an absolute one as is.
    let admin = at.join(text.strip_prefix("gitdir:")?.trim());
    Some(admin.parent()?.parent()?.to_path_buf())
}

/// The commits of `branch`, and of HEAD when `with_head`, that no other branch, tag or
/// remote-tracking ref has, and the newest of them. Restore points don't count: they are
/// Patchbay's own.
fn commits_no_other_ref_has(
    at: &Path,
    branch: &Branch,
    with_head: bool,
) -> Result<(u32, Option<CommitSha>), GitError> {
    let own = format!("refs/heads/{}", branch.as_str());
    // `--exclude` globs are relative to `refs/heads/`.
    let exclude = format!("--exclude={}", branch.as_str());
    let mut args = vec!["rev-list"];
    if with_head {
        args.push("HEAD");
    }
    if git(at, &["show-ref", "--verify", "--quiet", &own])?.success {
        args.push(&own);
    }
    args.extend(["--not", &exclude, "--branches", "--remotes", "--tags"]);
    let run = git(at, &args)?;
    if !run.success {
        // An unborn HEAD has no commits to lose.
        return Ok((0, None));
    }
    Ok(counted(&run.stdout))
}

/// One worktree `git worktree list --porcelain` printed.
pub(crate) struct WorktreeEntry {
    pub(crate) path: PathBuf,
    branch: Option<String>,
    /// `Some` when locked: the reason, empty when none was given.
    pub(crate) locked: Option<String>,
    /// Whether `git worktree prune` would forget it: its folder is gone or no longer a
    /// worktree, and it isn't locked.
    pub(crate) prunable: bool,
}

fn worktree_entries(repo: &Path) -> Vec<WorktreeEntry> {
    let Ok(run) = git(repo, &["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    if !run.success {
        return Vec::new();
    }
    let mut entries: Vec<WorktreeEntry> = Vec::new();
    for line in run.stdout.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            entries.push(WorktreeEntry {
                path: PathBuf::from(path),
                branch: None,
                locked: None,
                prunable: false,
            });
        } else if let Some(entry) = entries.last_mut() {
            if let Some(branch) = line.strip_prefix("branch refs/heads/") {
                entry.branch = Some(branch.to_owned());
            } else if line == "locked" {
                entry.locked = Some(String::new());
            } else if let Some(reason) = line.strip_prefix("locked ") {
                entry.locked = Some(reason.to_owned());
            } else if line.starts_with("prunable") {
                entry.prunable = true;
            }
        }
    }
    entries
}

/// `at` as git prints it: its folder may be gone, so only the parent is resolved.
fn as_git_prints(at: &Path) -> PathBuf {
    match (at.parent().map(Path::canonicalize), at.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        _ => at.to_path_buf(),
    }
}

pub(crate) fn worktree_entry(repo: &Path, at: &Path) -> Option<WorktreeEntry> {
    let wanted = as_git_prints(at);
    worktree_entries(repo)
        .into_iter()
        .find(|entry| entry.path == wanted || entry.path == at)
}

/// Why the worktree `at` is locked, found through the repo `from` belongs to.
fn lock_of(from: &Path, at: &Path) -> Result<Option<String>, GitError> {
    Ok(worktree_entry(from, at).and_then(|entry| entry.locked))
}

/// The worktree that has `branch` checked out, or is rebasing or bisecting it, if any.
/// Where the disk folds case, one that has it under another spelling counts too.
pub(crate) fn checked_out_elsewhere(repo: &Path, branch: &Branch) -> Option<WorktreeEntry> {
    holders(repo, branch).into_iter().next()
}

/// The worktree other than `at` that [`checked_out_elsewhere`] means, if any.
pub(crate) fn held_by_another(repo: &Path, branch: &Branch, at: &Path) -> Option<WorktreeEntry> {
    let own = as_git_prints(at);
    holders(repo, branch)
        .into_iter()
        .find(|entry| entry.path != own && entry.path != at)
}

fn holders(repo: &Path, branch: &Branch) -> Vec<WorktreeEntry> {
    let folds = folds_case(repo);
    let is_it =
        |name: &str| name == branch.as_str() || (folds && same_but_for_case(name, branch.as_str()));
    worktree_entries(repo)
        .into_iter()
        .filter(|entry| match &entry.branch {
            Some(on) => is_it(on),
            None => returns_to(repo, &entry.path, is_it),
        })
        .collect()
}

/// Whether the detached worktree `at` goes back to the branch `is_it` accepts when its
/// rebase or bisect ends. git lists it with no branch, and refuses to check it out elsewhere.
fn returns_to(repo: &Path, at: &Path, is_it: impl Fn(&str) -> bool) -> bool {
    let Some(git_dir) = git_dir_of(repo, at) else {
        return false;
    };
    let names = |file: &str| {
        fs::read_to_string(git_dir.join(file)).is_ok_and(|text| {
            let name = text.trim_end();
            is_it(name.strip_prefix("refs/heads/").unwrap_or(name))
        })
    };
    [
        "rebase-merge/head-name",
        "rebase-apply/head-name",
        "BISECT_START",
    ]
    .into_iter()
    .any(names)
}

/// The git dir of the worktree `at` of `repo`. The repo's own record goes first: it
/// outlives the folder, and in a plain folder made there since, git answers for whichever
/// repo is around it.
fn git_dir_of(repo: &Path, at: &Path) -> Option<PathBuf> {
    admin_dir_of(repo, at).or_else(|| {
        // The main checkout has no record.
        git_ok(at, &["rev-parse", "--absolute-git-dir"])
            .ok()
            .map(PathBuf::from)
    })
}

/// Where `repo` keeps the linked worktree `at`: the `worktrees/<id>` whose `gitdir` names it.
fn admin_dir_of(repo: &Path, at: &Path) -> Option<PathBuf> {
    let worktrees = common_dir(repo).ok()?.join("worktrees");
    let admin_dirs = fs::read_dir(worktrees.canonicalize().ok()?).ok()?;
    admin_dirs.flatten().map(|dir| dir.path()).find(|admin| {
        // A relative path (`worktree.useRelativePaths`) is relative to the admin dir.
        fs::read_to_string(admin.join("gitdir")).is_ok_and(|text| {
            let dot_git = without_parent_steps(&admin.join(text.trim_end()));
            dot_git.parent() == Some(at)
        })
    })
}

/// `path` with each `..` taken by name: its folder may be gone, so the disk can't resolve it.
fn without_parent_steps(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            resolved.pop();
        } else {
            resolved.push(part);
        }
    }
    resolved
}

/// The URL of `repo`'s `origin` remote; `None` without one.
pub fn remote_url(repo: &Path) -> Option<String> {
    let run = git(repo, &["remote", "get-url", "origin"]).ok()?;
    // Git prints the remote's own name for one that is configured without a URL.
    (run.success && run.stdout != "origin").then(|| without_credentials(&run.stdout))
}

/// `url` without the user or token of an `http(s)` one, which a client has no
/// use for and might show.
fn without_credentials(url: &str) -> String {
    let Some((scheme @ ("http" | "https"), rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    format!("{scheme}://{host}{path}")
}

/// What one `git` invocation printed.
pub(crate) struct GitRun {
    pub(crate) success: bool,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

/// Runs `git -C <repo> <args>`; fails only when git can't be started.
pub(crate) fn git<S: AsRef<OsStr>>(repo: &Path, args: &[S]) -> Result<GitRun, GitError> {
    let output = run(Command::new("git").arg("-C").arg(repo).args(args), &[])?;
    Ok(GitRun {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned(),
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

/// Runs `command` with no stdin, killing it and all it started once it runs past
/// `limit` or `stopped` is set. `name` names it in the error.
fn run_killable(
    command: &mut Command,
    name: &str,
    limit: Duration,
    stopped: &AtomicBool,
) -> Result<Output, GitError> {
    let git_missing = |source| GitError::GitMissing { source };
    let mut child = command
        // Its own process group, so a kill reaches the transport git started too.
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(git_missing)?;
    let mut stderr = child.stderr.take();
    // Read off this thread, so a git that prints a lot can't fill the pipe and stall.
    let reader = thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(pipe) = stderr.as_mut() {
            let _ = io::Read::read_to_end(pipe, &mut text);
        }
        text
    });
    let deadline = Instant::now() + limit;
    let gave_up = loop {
        if let Some(status) = child.try_wait().map_err(git_missing)? {
            let stderr = reader.join().unwrap_or_default();
            return Ok(Output {
                status,
                stdout: Vec::new(),
                stderr,
            });
        }
        if stopped.load(Ordering::SeqCst) {
            break GitError::Stopped {
                command: name.to_owned(),
            };
        }
        if Instant::now() >= deadline {
            break GitError::TimedOut {
                command: name.to_owned(),
                after: limit,
            };
        }
        thread::sleep(Duration::from_millis(20));
    };
    let group = i32::try_from(child.id()).map(Pid::from_raw);
    if let Ok(group) = group {
        let _ = killpg(group, Signal::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
    // The group is dead, so the pipe is closed; nothing is left to wait on.
    let _ = reader.join();
    Err(gave_up)
}

/// Runs git and returns its trimmed stdout, or [`GitError::Failed`].
pub(crate) fn git_ok(repo: &Path, args: &[&str]) -> Result<String, GitError> {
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

/// Whether an earlier call made the worktree at `at` on `branch` of this repo, so a
/// caller that died before recording it can make it again harmlessly (D11).
fn made_before(repo_common_dir: &Path, branch: &Branch, at: &Path) -> Result<bool, GitError> {
    let ours = fs::symlink_metadata(at).is_ok()
        && git(at, &["rev-parse", "--show-toplevel"])
            .is_ok_and(|run| run.success && same_path(Path::new(&run.stdout), at))
        && common_dir(at).is_ok_and(|theirs| same_path(&theirs, repo_common_dir));
    if !ours {
        return Ok(false);
    }
    finish_if_half_made(at, branch)?;
    Ok(checked_out_on(at, branch))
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

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Whether `at` is a checkout whose HEAD is `branch`.
fn checked_out_on(at: &Path, branch: &Branch) -> bool {
    fs::symlink_metadata(at).is_ok()
        && git(at, &["rev-parse", "--abbrev-ref", "HEAD"])
            .is_ok_and(|run| run.success && run.stdout == branch.as_str())
}

/// Whether `repo` is still a git repo: not deleted, and not left without its `.git`.
fn is_repo(repo: &Path) -> bool {
    repo.is_dir() && common_dir(repo).is_ok()
}

/// The repo's git common dir: `.git` of the main checkout, also when `repo` is a linked worktree.
pub fn common_dir(repo: &Path) -> Result<PathBuf, GitError> {
    let run = git(repo, &["rev-parse", "--git-common-dir"])?;
    if !run.success {
        return Err(GitError::NotARepo { stderr: run.stderr });
    }
    // Git prints it relative to `repo` in a main checkout; `join` keeps an absolute one as is.
    Ok(repo.join(run.stdout))
}

/// The top folder of the checkout `at` is in, where its `.claude/` sits.
pub fn top_level(at: &Path) -> Result<PathBuf, GitError> {
    let run = git(at, &["rev-parse", "--show-toplevel"])?;
    if !run.success {
        return Err(GitError::NotARepo { stderr: run.stderr });
    }
    Ok(PathBuf::from(run.stdout))
}

/// Whether git would make a branch named `branch`: `check-ref-format --branch`,
/// so `a..b`, `-x` or `HEAD` are refused before anything is written.
pub fn branch_name_is_valid(at: &Path, branch: &Branch) -> Result<bool, GitError> {
    let run = git(at, &["check-ref-format", "--branch", branch.as_str()])?;
    // It expands `@{-1}` to an earlier branch and prints that; only a name kept as is can be made.
    Ok(run.success && run.stdout == branch.as_str())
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

/// The ref the repo's default branch is at: `origin/HEAD`'s target, else
/// `origin/main` or `origin/master` (a remote added after the clone has no
/// `origin/HEAD`, and a fetch moves these before the local branches), else a
/// local `main` or `master`, else what the repo has checked out.
fn default_branch_ref(repo: &Path) -> Result<String, GitError> {
    let remote = git(
        repo,
        &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
    )?;
    if remote.success && !remote.stdout.is_empty() {
        return Ok(remote.stdout);
    }
    for name in ["main", "master"] {
        let reference = format!("refs/remotes/origin/{name}");
        if git(repo, &["show-ref", "--verify", "--quiet", &reference])?.success {
            return Ok(reference);
        }
    }
    for name in ["main", "master"] {
        if branch_exists(repo, &Branch::new(name))? {
            return Ok(format!("refs/heads/{name}"));
        }
    }
    git_ok(repo, &["symbolic-ref", "--quiet", "HEAD"])
}

pub(crate) fn branch_exists(repo: &Path, branch: &Branch) -> Result<bool, GitError> {
    // `show-ref` fails the same way outside a repo, which isn't "no such branch".
    common_dir(repo)?;
    let reference = format!("refs/heads/{}", branch.as_str());
    let run = git(repo, &["show-ref", "--verify", "--quiet", &reference])?;
    Ok(run.success)
}

/// Maps a failed `git worktree add`. The pre-checks catch the usual causes;
/// this covers a race with another process creating the branch or checking it out.
pub(crate) fn worktree_add_failed(branch: &Branch, args: &[&OsStr], stderr: String) -> GitError {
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
    if let Some(at) = used_by(&stderr) {
        return GitError::BranchInUse {
            branch: branch.clone(),
            at,
            // Another process checked it out just now.
            prunable: false,
        };
    }
    let command = args
        .iter()
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    GitError::Failed { command, stderr }
}

/// The worktree git says already has the branch: `fatal: 'x' is already used by
/// worktree at '<path>'`, or `already checked out at` before git 2.42.
fn used_by(stderr: &str) -> Option<PathBuf> {
    let said = ["already used by worktree at '", "already checked out at '"];
    stderr.lines().find_map(|line| {
        let (_, rest) = said.iter().find_map(|said| line.split_once(said))?;
        rest.strip_suffix('\'').map(PathBuf::from)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_urls_credentials_are_left_out() {
        let urls = [
            "https://me:token@github.com/me/app.git",
            "https://github.com/me/app@v2",
            "git@github.com:me/app.git",
        ];

        let kept = urls.map(super::without_credentials);

        assert_eq!(
            kept,
            [
                "https://github.com/me/app.git",
                "https://github.com/me/app@v2",
                "git@github.com:me/app.git",
            ]
        );
    }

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
    fn a_racer_checking_the_branch_out_first_is_branch_in_use() {
        // The second wording is git's before 2.42.
        for said in ["already used by worktree at", "already checked out at"] {
            let stderr = format!(
                "Preparing worktree (checking out 'topic')\nfatal: 'topic' is {said} '/tmp/it's here'"
            );
            let args = [OsStr::new("worktree"), OsStr::new("add")];
            let err = worktree_add_failed(&Branch::new("topic"), &args, stderr);
            assert!(
                matches!(&err, GitError::BranchInUse { at, .. } if at == Path::new("/tmp/it's here")),
                "{err:?}"
            );
        }
    }

    #[test]
    fn only_a_branch_git_can_make_is_valid() {
        let at = std::env::temp_dir();
        for good in ["feature/mine", "pb/x", "taken"] {
            let valid = branch_name_is_valid(&at, &Branch::new(good));
            assert!(matches!(valid, Ok(true)), "{good}: {valid:?}");
        }
        for bad in ["bad..branch", "-x", "HEAD", "a b", ""] {
            let valid = branch_name_is_valid(&at, &Branch::new(bad));
            assert!(matches!(valid, Ok(false)), "{bad}: {valid:?}");
        }
    }

    #[test]
    fn another_branchs_locked_ref_is_no_branch_exists() {
        let stderr = "fatal: cannot lock ref 'refs/heads/pb/y': reference already exists";
        let args = [OsStr::new("worktree"), OsStr::new("add")];
        let err = worktree_add_failed(&Branch::new("pb/x"), &args, stderr.to_string());
        assert!(matches!(err, GitError::Failed { .. }), "{err:?}");
    }
}
