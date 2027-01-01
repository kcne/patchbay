//! Setting a worktree aside and taking it again for another branch, keeping its build
//! output.
//!
//! How far each got is recorded in the worktree's git dir, which only Patchbay writes
//! to and which goes with the worktree, so a call cut short is finished by the next
//! (D11):
//!
//! - [`SETTING_ASIDE`]: files are being dropped. Empty while the tracked ones are, when
//!   a change can't be told from a half-done drop; then it holds [`DROPPED`] and the
//!   ignored paths that are going, and any other change is someone's.
//! - [`SET_ASIDE`]: the worktree can be taken. While it is there, nothing that another
//!   record announces has begun.
//! - [`TAKING`]: one caller has claimed the worktree for its branch. It counts only while
//!   HEAD is detached or on that branch: a claim that came too late may be left behind.
//! - [`KEPT`]: the paths kept when it was last set aside, for cleaning up after a hook.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicU64, Ordering};

use pb_core::{Branch, CommitSha};

use crate::cli::{
    GitCli, Source, branch_exists, checked_out_elsewhere, common_dir, delete_branch,
    exclude_handoffs, git, git_ok, held_by_another, run, same_path, source_of, tip_of,
    worktree_add_failed, worktree_entry,
};
use crate::path::kept_paths;
use crate::{Git, GitError, Worktree};

const SETTING_ASIDE: &str = "patchbay-setting-aside";
const SET_ASIDE: &str = "patchbay-set-aside";
const TAKING: &str = "patchbay-taking";
const KEPT: &str = "patchbay-kept";

/// How a [`SETTING_ASIDE`] record starts once the tracked changes are gone.
const DROPPED: &[u8] = b"dropped\0";

/// [`Git::set_aside_worktree`] for [`GitCli`].
pub(crate) fn set_aside(
    repo: &Path,
    at: &Path,
    branch: &Branch,
    keep_branch: bool,
    kept: &[PathBuf],
) -> Result<Option<PathBuf>, GitError> {
    let kept = kept_paths(kept)?;
    let not_it = || GitError::NotTheWorktree {
        path: at.to_path_buf(),
    };
    let admin = linked_worktree(repo, at).ok_or_else(not_it)?;
    let head = head_branch(at)?;
    let taking = taking(&admin, head.as_deref());
    if head.as_ref().is_some_and(|on| *on != full_name(branch))
        || taking.as_ref().is_some_and(|(to, _)| to != branch)
    {
        return Err(not_it());
    }

    let was_set_aside = admin.join(SET_ASIDE).exists();
    let dropping = match dropping(&admin) {
        Some(dropping) if !was_set_aside && head.is_none() => Some(dropping),
        _ => None,
    };
    let going = match &dropping {
        Some(Dropping::Ignored(going)) => going.clone(),
        _ => Vec::new(),
    };
    // A call killed here has already dropped or written files, so they look changed.
    let half_done = match dropping {
        Some(Dropping::Tracked) => true,
        Some(Dropping::Ignored(_)) => false,
        None => taking.is_some() && !was_set_aside,
    };
    if let Some(mut work) = GitCli.unfinished_work(repo, at, branch)? {
        work.changed.retain(|path| !is_going(path, &going));
        if work.locked.is_some() || (!half_done && !work.changed.is_empty()) {
            return Err(GitError::Unfinished {
                path: at.to_path_buf(),
                work: Box::new(work),
            });
        }
    }

    if taking.is_none() {
        // One that came too late, if any: it must not count once HEAD is detached.
        forget(&admin.join(TAKING))?;
    }
    record(&admin.join(KEPT), &joined(&kept))?;
    record(&admin.join(SETTING_ASIDE), b"")?;
    forget(&admin.join(SET_ASIDE))?;
    if half_done {
        forget_git_locks(&admin)?;
    }
    if let Err(error) = drop_tracked(at, &kept) {
        // With nothing of its own left half done, what changes from now on is someone's.
        let changed = GitCli.unfinished_work(repo, at, branch)?;
        if changed.is_none_or(|work| work.changed.iter().all(|path| is_going(path, &going))) {
            record_dropped(at, &admin, going)?;
        }
        return Err(error);
    }
    record_dropped(at, &admin, going)?;
    clean(at, &kept)?;

    // The branch goes only if it can't be someone else's: made after this worktree was
    // set aside, or before a take that was cut short could make it.
    let not_ours = match &taking {
        Some((_, base)) => branch_exists(repo, branch)? && tip_of(repo, branch)? != *base,
        None => was_set_aside,
    };
    let in_use = if keep_branch {
        None
    } else if not_ours {
        checked_out_elsewhere(repo, branch).map(|holder| holder.path)
    } else {
        delete_branch(repo, branch)?
    };
    advance(&admin.join(SETTING_ASIDE), &admin.join(SET_ASIDE))?;
    // Last, so that a repeat still knows whose the branch is.
    forget(&admin.join(TAKING))?;
    Ok(in_use)
}

/// Detaches HEAD and drops every change to a tracked file, hidden ones included.
fn drop_tracked(at: &Path, kept: &[PathBuf]) -> Result<(), GitError> {
    detach(at)?;
    quit_operations(at)?;
    clear_index_marks(at)?;
    refresh(at)?;
    git_ok(at, &["reset", "-q", "--hard", "--no-recurse-submodules"])?;
    empty_submodules(at, kept)
}

/// How far a set-aside that hasn't finished got.
enum Dropping {
    /// Dropping the changes to tracked files.
    Tracked,
    /// Only removing these ignored paths is left.
    Ignored(Vec<PathBuf>),
}

fn dropping(admin: &Path) -> Option<Dropping> {
    let text = fs::read(admin.join(SETTING_ASIDE)).ok()?;
    Some(match text.strip_prefix(DROPPED) {
        Some(going) => Dropping::Ignored(
            entries(going)
                .into_iter()
                .map(|path| PathBuf::from(OsString::from_vec(path)))
                .collect(),
        ),
        None => Dropping::Tracked,
    })
}

/// Records that only ignored files are left to remove, and which: a folder that ignored
/// itself no longer does once its `.gitignore` is gone. `going` are an earlier call's.
fn record_dropped(at: &Path, admin: &Path, mut going: Vec<PathBuf>) -> Result<(), GitError> {
    let status = [
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--ignored=matching",
    ];
    for entry in listed(at, &status)? {
        if let Some(path) = entry.strip_prefix(b"!! ") {
            going.push(PathBuf::from(OsString::from_vec(path.to_vec())));
        }
    }
    let mut text = DROPPED.to_vec();
    text.extend(joined(&going));
    record(&admin.join(SETTING_ASIDE), &text)
}

fn is_going(path: &Path, going: &[PathBuf]) -> bool {
    going.iter().any(|gone| path.starts_with(gone))
}

/// [`Git::take_worktree`] for [`GitCli`].
pub(crate) fn take(
    repo: &Path,
    branch: &Branch,
    at: &Path,
    reuse_branch: bool,
) -> Result<Worktree, GitError> {
    if at.is_relative() {
        return Err(GitError::RelativePath {
            path: at.to_path_buf(),
        });
    }
    let common = common_dir(repo)?;
    exclude_handoffs(&common)?;
    let not_set_aside = || GitError::NotSetAside {
        path: at.to_path_buf(),
    };
    let admin = linked_worktree(repo, at).ok_or_else(not_set_aside)?;
    let worktree = |base| Worktree {
        path: at.to_path_buf(),
        branch: branch.clone(),
        base,
    };
    let head = head_branch(at)?;
    if let Some((to, base)) = taking(&admin, head.as_deref()) {
        if to != *branch {
            return Err(not_set_aside());
        }
        if !admin.join(SET_ASIDE).exists() {
            let base = finish_taking(repo, at, &admin, branch, base, reuse_branch)?;
            return Ok(worktree(base));
        }
        // Killed before it changed anything: start again, with every check.
        forget(&admin.join(TAKING))?;
    }

    if head == Some(full_name(branch)) {
        // A call made again (D11): the base is the one the first call gave.
        let base = if reuse_branch {
            tip_of(repo, branch)?
        } else {
            CommitSha::new(git_ok(repo, &["merge-base", "HEAD", branch.as_str()])?)
        };
        return Ok(worktree(base));
    }
    let status = git_ok(at, &["status", "--porcelain=v1", "--untracked-files=all"])?;
    let locked = worktree_entry(repo, at).is_some_and(|entry| entry.locked.is_some());
    if head.is_some() || !status.is_empty() || locked || !admin.join(SET_ASIDE).exists() {
        return Err(not_set_aside());
    }

    // Every check that can fail comes before anything changes.
    let (base, source) = if reuse_branch {
        let source = source_of(repo, branch)?;
        let base = match source {
            Source::Local => tip_of(repo, branch)?,
            Source::Origin => {
                let remote = format!("refs/remotes/origin/{}", branch.as_str());
                CommitSha::new(git_ok(repo, &["rev-parse", "--verify", &remote])?)
            }
        };
        (base, Some(source))
    } else if branch_exists(repo, branch)? {
        return Err(GitError::BranchExists {
            branch: branch.clone(),
            stderr: String::new(),
        });
    } else {
        let head = git_ok(repo, &["rev-parse", "--verify", "HEAD"])?;
        (CommitSha::new(head), None)
    };
    let before = git_ok(at, &["rev-parse", "--verify", "HEAD"])?;

    if !claim(&admin, branch, &base)? {
        return Err(not_set_aside());
    }
    // A repeated set-aside killed before it dropped anything.
    forget(&admin.join(SETTING_ASIDE))?;
    forget(&admin.join(SET_ASIDE))?;
    let made = !matches!(source, Some(Source::Local));
    let switched = switch(repo, at, &admin, branch, &base, source)
        .and_then(|()| run_checkout_hook(at, base.as_str()));
    if let Err(error) = switched {
        // Back to set aside, so the folder can still be taken. No hooks run on the way.
        let _ = git(at, &["update-ref", "--no-deref", "HEAD", &before]);
        let _ = git(at, &["reset", "-q", "--hard", "--no-recurse-submodules"]);
        let _ = clean_as_set_aside(at, &admin);
        // A branch another process made fails as `BranchExists`, and is not ours.
        if made && !matches!(error, GitError::BranchExists { .. }) {
            let _ = git(repo, &["branch", "-D", "--", branch.as_str()]);
        }
        advance(&admin.join(TAKING), &admin.join(SET_ASIDE))?;
        return Err(error);
    }
    forget(&admin.join(TAKING))?;
    Ok(worktree(base))
}

/// Claims the set-aside worktree for `branch`; false when another caller has or had it.
fn claim(admin: &Path, branch: &Branch, base: &CommitSha) -> Result<bool, GitError> {
    static CLAIMS: AtomicU64 = AtomicU64::new(0);
    let taking = admin.join(TAKING);
    let nth = CLAIMS.fetch_add(1, Ordering::Relaxed);
    let own = admin.join(format!("{TAKING}.{}-{nth}", process::id()));
    let text = format!("{}\n{}\n", branch.as_str(), base.as_str());
    fs::write(&own, text).map_err(record_failed(&own))?;
    // Unlike a rename, a link fails when the record is there.
    let linked = fs::hard_link(&own, &taking);
    forget(&own)?;
    match linked {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(record_failed(&taking)(e)),
    }
    if admin.join(SET_ASIDE).exists() {
        return Ok(true);
    }
    // Another caller took it, start to end, since this one looked.
    forget(&taking)?;
    Ok(false)
}

/// Makes `branch` if `source` says it isn't local yet, and switches `at` to it,
/// writing only the files that differ. The hook is left to [`run_checkout_hook`].
fn switch(
    repo: &Path,
    at: &Path,
    admin: &Path,
    branch: &Branch,
    base: &CommitSha,
    source: Option<Source>,
) -> Result<(), GitError> {
    make_branch(repo, branch, base, source)?;
    if use_repo_settings(repo, at, admin)? {
        clear_index_marks(at)?;
        git_ok(at, &["reset", "-q", "--hard", "--no-recurse-submodules"])?;
    }
    refresh(at)?;
    let args = [
        "-c",
        "core.hooksPath=/dev/null",
        "switch",
        "--quiet",
        "--no-guess",
        "--no-recurse-submodules",
        branch.as_str(),
    ];
    let run = git(at, &args)?;
    if run.success {
        return clean_untracked(at);
    }
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    Err(worktree_add_failed(branch, &args, run.stderr))
}

/// Runs the repo's `post-checkout` hook as `worktree add` does: an all-zero old commit
/// tells it the worktree is new, and so has nothing of its own set up.
fn run_checkout_hook(at: &Path, commit: &str) -> Result<(), GitError> {
    let none = "0".repeat(commit.len());
    let args = ["hook", "run", "--ignore-missing", "post-checkout", "--"];
    git_ok(at, &[&args[..], &[&none, commit, "1"]].concat())?;
    Ok(())
}

/// Gives the worktree the settings `worktree add` would: the repo's own sparse checkout
/// and `git config --worktree`, not what the finished patch set. Whether any changed.
fn use_repo_settings(repo: &Path, at: &Path, admin: &Path) -> Result<bool, GitError> {
    let from = PathBuf::from(git_ok(repo, &["rev-parse", "--absolute-git-dir"])?);
    let is_on = |name: &str| {
        git(repo, &["config", "--type=bool", "--get", name])
            .map(|run| run.success && run.stdout == "true")
    };
    let sparse = if is_on("core.sparseCheckout")? {
        read_if_there(&from.join("info/sparse-checkout"))?
    } else {
        None
    };
    let config = if is_on("extensions.worktreeConfig")? {
        match read_if_there(&from.join("config.worktree"))? {
            Some(config) => Some(without_place(at, admin, &config)?),
            None => None,
        }
    } else {
        None
    };
    let sparse_changed = put(&admin.join("info/sparse-checkout"), sparse.as_deref())?;
    let config_changed = put(&admin.join("config.worktree"), config.as_deref())?;
    Ok(sparse_changed || config_changed)
}

/// `config` without the settings that say where the main checkout is.
fn without_place(at: &Path, admin: &Path, config: &[u8]) -> Result<Vec<u8>, GitError> {
    let part = admin.join("patchbay-config.part");
    fs::write(&part, config).map_err(record_failed(&part))?;
    let file = part.to_string_lossy();
    for name in ["core.bare", "core.worktree"] {
        if git(at, &["config", "--file", &file, "--get-all", name])?.success {
            git_ok(at, &["config", "--file", &file, "--unset-all", name])?;
        }
    }
    let config = fs::read(&part).map_err(record_failed(&part))?;
    forget(&part)?;
    Ok(config)
}

fn read_if_there(path: &Path) -> Result<Option<Vec<u8>>, GitError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(GitError::ReadFolder {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Makes the file `path` hold `bytes`, or not be there; whether that changed it.
fn put(path: &Path, bytes: Option<&[u8]>) -> Result<bool, GitError> {
    if read_if_there(path)?.as_deref() == bytes {
        return Ok(false);
    }
    let Some(bytes) = bytes else {
        forget(path)?;
        return Ok(true);
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(record_failed(path))?;
    }
    record(path, bytes)?;
    Ok(true)
}

fn make_branch(
    repo: &Path,
    branch: &Branch,
    base: &CommitSha,
    source: Option<Source>,
) -> Result<(), GitError> {
    let upstream = format!("origin/{}", branch.as_str());
    let args = match source {
        Some(Source::Local) => return Ok(()),
        Some(Source::Origin) => ["branch", "--track", "--", branch.as_str(), &upstream],
        None => ["branch", "--no-track", "--", branch.as_str(), base.as_str()],
    };
    let run = git(repo, &args)?;
    if run.success {
        return Ok(());
    }
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    Err(worktree_add_failed(branch, &args, run.stderr))
}

/// Finishes a take that was killed mid-way, and gives the branch's base. Nothing but the
/// repo's hook has run in the worktree since, so pointing HEAD at `branch` and checking
/// it out loses no work.
fn finish_taking(
    repo: &Path,
    at: &Path,
    admin: &Path,
    branch: &Branch,
    base: CommitSha,
    reuse_branch: bool,
) -> Result<CommitSha, GitError> {
    if !branch_exists(repo, branch)? {
        let source = if reuse_branch {
            Some(source_of(repo, branch)?)
        } else {
            None
        };
        make_branch(repo, branch, &base, source)?;
    } else if !reuse_branch && tip_of(repo, branch)? != base {
        // Someone else made it in the meantime.
        return Err(GitError::BranchExists {
            branch: branch.clone(),
            stderr: String::new(),
        });
    } else if let Some(holder) = held_by_another(repo, branch, at) {
        return Err(GitError::BranchInUse {
            branch: branch.clone(),
            at: holder.path,
            prunable: holder.prunable,
        });
    }
    // An existing branch may have moved since.
    let base = if reuse_branch {
        tip_of(repo, branch)?
    } else {
        base
    };
    forget_git_locks(admin)?;
    use_repo_settings(repo, at, admin)?;
    git_ok(at, &["symbolic-ref", "HEAD", &full_name(branch)])?;
    // Also when the settings didn't change just now: the killed call may have changed them.
    clear_index_marks(at)?;
    git_ok(at, &["reset", "-q", "--hard", "--no-recurse-submodules"])?;
    clean_as_set_aside(at, admin)?;
    run_checkout_hook(at, base.as_str())?;
    forget(&admin.join(SETTING_ASIDE))?;
    forget(&admin.join(TAKING))?;
    Ok(base)
}

/// Removes what a hook may have left: everything untracked or ignored but what was kept
/// when the worktree was set aside, and of that what this commit doesn't ignore.
fn clean_as_set_aside(at: &Path, admin: &Path) -> Result<(), GitError> {
    if let Some(kept) = read_if_there(&admin.join(KEPT))? {
        let kept: Vec<PathBuf> = entries(&kept)
            .into_iter()
            .map(|path| PathBuf::from(OsString::from_vec(path)))
            .collect();
        clean(at, &kept)?;
    }
    clean_untracked(at)
}

/// Removes what the commit checked out doesn't ignore: kept output may be ignored only on
/// the branch that made it.
fn clean_untracked(at: &Path) -> Result<(), GitError> {
    git_ok(at, &["clean", "-q", "-ffd"])?;
    Ok(())
}

/// The git dir of `at` when it is a linked worktree of `repo`, never the main checkout.
fn linked_worktree(repo: &Path, at: &Path) -> Option<PathBuf> {
    let top = git_ok(at, &["rev-parse", "--show-toplevel"]).ok()?;
    let admin = PathBuf::from(git_ok(at, &["rev-parse", "--absolute-git-dir"]).ok()?);
    let ours = common_dir(repo).ok()?;
    let linked = same_path(Path::new(&top), at)
        && same_path(&common_dir(at).ok()?, &ours)
        && !same_path(&admin, &ours);
    linked.then_some(admin)
}

/// The ref HEAD of `at` is on; `None` when detached.
fn head_branch(at: &Path) -> Result<Option<String>, GitError> {
    let run = git(at, &["symbolic-ref", "--quiet", "HEAD"])?;
    Ok(run.success.then_some(run.stdout))
}

fn full_name(branch: &Branch) -> String {
    format!("refs/heads/{}", branch.as_str())
}

/// The branch and base of a take that hasn't finished, in a worktree with HEAD on `head`.
fn taking(admin: &Path, head: Option<&str>) -> Option<(Branch, CommitSha)> {
    let text = fs::read_to_string(admin.join(TAKING)).ok()?;
    let (branch, base) = text.trim_end().split_once('\n')?;
    let branch = Branch::new(branch);
    // On another branch, the worktree is that branch's and the claim came too late.
    let counts = head.is_none_or(|on| on == full_name(&branch));
    counts.then(|| (branch, CommitSha::new(base)))
}

fn record_failed(path: &Path) -> impl FnOnce(io::Error) -> GitError {
    let path = path.to_path_buf();
    move |source| GitError::SetAsideRecord { path, source }
}

fn record(path: &Path, text: &[u8]) -> Result<(), GitError> {
    // Written beside it and renamed, so a record is never read half written.
    let part = path.with_extension("part");
    fs::write(&part, text)
        .and_then(|()| fs::rename(&part, path))
        .map_err(record_failed(path))
}

fn advance(from: &Path, to: &Path) -> Result<(), GitError> {
    // The text stays, and is never read: that a set-aside record is there says it all.
    fs::rename(from, to).map_err(record_failed(to))
}

/// Removes the file `path`; one that isn't there is fine.
fn forget(path: &Path) -> Result<(), GitError> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(record_failed(path)(e)),
        _ => Ok(()),
    }
}

/// Removes the locks a killed git left in the worktree's own git dir.
fn forget_git_locks(admin: &Path) -> Result<(), GitError> {
    for lock in ["index.lock", "HEAD.lock"] {
        forget(&admin.join(lock))?;
    }
    Ok(())
}

/// Leaves HEAD at its commit and on no branch, without touching a file.
fn detach(at: &Path) -> Result<(), GitError> {
    let commit = git_ok(at, &["rev-parse", "--verify", "HEAD"])?;
    git_ok(at, &["update-ref", "--no-deref", "HEAD", &commit])?;
    Ok(())
}

/// Ends a rebase, `am`, bisect, cherry-pick or revert left open, which would tie the
/// worktree to its old branch.
fn quit_operations(at: &Path) -> Result<(), GitError> {
    // Each fails or does nothing when there is none to quit.
    for args in [
        ["rebase", "--quit"],
        ["am", "--quit"],
        ["cherry-pick", "--quit"],
        ["revert", "--quit"],
        ["merge", "--quit"],
    ] {
        git(at, &args)?;
    }
    git(at, &["bisect", "reset", "HEAD"])?;
    Ok(())
}

/// Clears `skip-worktree` and `assume-unchanged`, which hide a file's changes from git.
fn clear_index_marks(at: &Path) -> Result<(), GitError> {
    let mut marked = Vec::new();
    // `-v` tags a skip-worktree file `S`, and an assume-unchanged one in lower case.
    for entry in listed(at, &["ls-files", "-v", "-z"])? {
        if let [tag, b' ', path @ ..] = entry.as_slice()
            && (*tag == b'S' || tag.is_ascii_lowercase())
        {
            marked.extend_from_slice(path);
            marked.push(0);
        }
    }
    if marked.is_empty() {
        return Ok(());
    }
    for unmark in ["--no-skip-worktree", "--no-assume-unchanged"] {
        let args = ["update-index", unmark, "-z", "--stdin"];
        let output = run(Command::new("git").arg("-C").arg(at).args(args), &marked)?;
        if !output.status.success() {
            return Err(GitError::Failed {
                command: args.join(" "),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
    }
    Ok(())
}

/// The NUL-separated entries `git <args>` printed in `at`, as the bytes they are.
fn listed(at: &Path, args: &[&str]) -> Result<Vec<Vec<u8>>, GitError> {
    let output = run(Command::new("git").arg("-C").arg(at).args(args), &[])?;
    if !output.status.success() {
        return Err(GitError::Failed {
            command: args.join(" "),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(entries(&output.stdout))
}

fn entries(text: &[u8]) -> Vec<Vec<u8>> {
    text.split(|&byte| byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(<[u8]>::to_vec)
        .collect()
}

/// `paths` as [`entries`] reads them back.
fn joined(paths: &[PathBuf]) -> Vec<u8> {
    let mut text = Vec::new();
    for path in paths {
        text.extend_from_slice(path.as_os_str().as_bytes());
        text.push(0);
    }
    text
}

/// Brings the index's file times up to date, so a file that only looks touched isn't
/// written again.
fn refresh(at: &Path) -> Result<(), GitError> {
    // Fails when a file really differs, which the caller is about to deal with.
    git(at, &["update-index", "-q", "--refresh"])?;
    Ok(())
}

/// Empties each checked-out submodule: `clean` and `reset` leave what is in them.
/// `submodule deinit` would change the config the main checkout shares.
fn empty_submodules(at: &Path, kept: &[PathBuf]) -> Result<(), GitError> {
    for entry in listed(at, &["ls-files", "--stage", "-z"])? {
        // `160000 <sha> <stage>\t<path>` is a submodule.
        let Some(tab) = entry.iter().position(|&byte| byte == b'\t') else {
            continue;
        };
        if !entry.starts_with(b"160000 ") {
            continue;
        }
        let relative = PathBuf::from(OsString::from_vec(entry[tab + 1..].to_vec()));
        let folder = at.join(&relative);
        let is_folder = fs::symlink_metadata(&folder).is_ok_and(|found| found.is_dir());
        if !is_folder || kept.iter().any(|path| path.starts_with(&relative)) {
            continue;
        }
        fs::remove_dir_all(&folder)
            .and_then(|()| fs::create_dir(&folder))
            .map_err(|source| GitError::RemoveFolder {
                path: folder.clone(),
                source,
            })?;
    }
    Ok(())
}

/// Removes everything untracked or ignored except the `kept` paths.
fn clean(at: &Path, kept: &[PathBuf]) -> Result<(), GitError> {
    let excluded: Vec<OsString> = kept.iter().map(|path| from_root(path)).collect();
    let clean = |how: &str| {
        let mut args = vec![OsStr::new("clean"), OsStr::new(how)];
        for pattern in &excluded {
            args.extend([OsStr::new("-e"), pattern]);
        }
        git(at, &args)
    };
    let removal = clean("-ffdxq")?;
    // git only warns about some files it couldn't remove, so look again.
    let left = clean("-ffdxn")?;
    if removal.success && left.success && left.stdout.is_empty() {
        return Ok(());
    }
    Err(GitError::Failed {
        command: "clean -ffdx".to_owned(),
        stderr: format!("{}\n{}", removal.stderr, left.stdout)
            .trim()
            .to_owned(),
    })
}

/// `path` as an exclude pattern that matches it at the worktree's root and nothing else.
fn from_root(path: &Path) -> OsString {
    let mut pattern = vec![b'/'];
    for &byte in path.as_os_str().as_bytes() {
        if matches!(byte, b'*' | b'?' | b'[' | b'\\' | b' ') {
            pattern.push(b'\\');
        }
        pattern.push(byte);
    }
    OsString::from_vec(pattern)
}
