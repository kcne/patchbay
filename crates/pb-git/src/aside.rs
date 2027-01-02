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
//!   record announces has begun, and only a take may change the worktree: setting it
//!   aside again only looks.
//! - [`TAKING`]: one caller has claimed the worktree for its branch. It counts only while
//!   HEAD is detached or on that branch: a claim that came too late may be left behind.
//!   The caller holds a lock on it, which ends with its process, so a take that still
//!   runs is told from one that was cut short.
//! - [`KEPT`]: the paths kept when it was last set aside, for cleaning up after a hook.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicU64, Ordering};

use nix::errno::Errno;
use pb_core::{Branch, CommitSha};

use crate::cli::{
    GitCli, Source, branch_exists, checked_out_elsewhere, common_dir, delete_branch,
    exclude_handoffs, git, git_ok, held_by_another, run, same_path, source_of, tip_of,
    worktree_add_failed, worktree_entry,
};
use crate::path::kept_paths;
use crate::restore::INDEX;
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
    // Read in this order, as a take may begin or end meanwhile: one that ends puts HEAD on
    // its branch before its claim goes, and one that fails puts the first record back.
    let had_record = admin.join(SET_ASIDE).exists();
    let claim = Claim::read(&admin);
    let head = head_branch(at)?;
    let is_set_aside = admin.join(SET_ASIDE).exists();
    let claim = claim.filter(|claim| claim.counts(head.as_deref()));
    if head.as_ref().is_some_and(|on| *on != full_name(branch))
        || claim.as_ref().is_some_and(|claim| claim.branch != *branch)
        || (had_record && !is_set_aside)
    {
        return Err(not_it());
    }
    if let Some(claim) = &claim
        && !claim.hold(&admin)?
    {
        return Err(not_it());
    }
    if is_set_aside && head.is_none() {
        return look_again(repo, at, &admin, branch, keep_branch, claim.as_ref());
    }

    let dropping = match dropping(&admin) {
        Some(dropping) if head.is_none() => Some(dropping),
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
        None => claim.is_some() && !is_set_aside,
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

    if claim.is_none() {
        // One that came too late, if any: it must not count once HEAD is detached.
        forget(&admin.join(TAKING))?;
    }
    forget(&admin.join(SET_ASIDE))?;
    if head.is_some() {
        // Left by an earlier set-aside, after which the patch went on.
        forget(&admin.join(SETTING_ASIDE))?;
    }
    if half_done {
        forget_git_locks(&admin)?;
    }
    // Before the record, which would otherwise count when the patch goes on after a kill
    // here and detaches HEAD itself.
    detach(at)?;
    record(&admin.join(KEPT), &joined(&kept))?;
    record(&admin.join(SETTING_ASIDE), b"")?;
    if let Err(error) = drop_tracked(at) {
        // With nothing of its own left half done, what changes from now on is someone's.
        let changed = GitCli.unfinished_work(repo, at, branch)?;
        if changed.is_none_or(|work| work.changed.iter().all(|path| is_going(path, &going))) {
            record_dropped(at, &admin, going)?;
        }
        return Err(error);
    }
    record_dropped(at, &admin, going)?;
    clean(at, &kept)?;
    // What was kept may have been ignored only by a file that is gone now.
    clean_untracked(at)?;
    forget_restore_index(&admin)?;

    // Someone else may have made the branch before a take that was cut short could. With
    // no take, HEAD was on it, or an earlier call cut short had just detached it.
    let not_ours = match &claim {
        Some(claim) => branch_exists(repo, branch)? && tip_of(repo, branch)? != claim.base,
        None => false,
    };
    let in_use = if keep_branch {
        None
    } else if not_ours {
        checked_out_elsewhere(repo, branch).map(|holder| holder.path)
    } else {
        delete_branch(repo, branch)?
    };
    advance(&admin.join(SETTING_ASIDE), &admin.join(SET_ASIDE))?;
    if claim.is_some() {
        // Last, so that a repeat still knows whose the branch is. With no claim, one that
        // is there now is a new take's.
        forget(&admin.join(TAKING))?;
    }
    Ok(in_use)
}

/// A repeat of a finished set-aside: a take may begin at any moment, so nothing in the
/// worktree is changed.
fn look_again(
    repo: &Path,
    at: &Path,
    admin: &Path,
    branch: &Branch,
    keep_branch: bool,
    claim: Option<&Claim>,
) -> Result<Option<PathBuf>, GitError> {
    if let Some(work) = GitCli.unfinished_work(repo, at, branch)?
        && (work.locked.is_some() || !work.changed.is_empty())
    {
        // The files a take is writing look like changes.
        if !admin.join(SET_ASIDE).exists() {
            return Err(GitError::NotTheWorktree {
                path: at.to_path_buf(),
            });
        }
        return Err(GitError::Unfinished {
            path: at.to_path_buf(),
            work: Box::new(work),
        });
    }
    if claim.is_some() {
        // The first call was killed before its last step. Every later take for another
        // branch would be refused.
        forget(&admin.join(TAKING))?;
    }
    // A branch there now was kept, or made since.
    Ok(if keep_branch {
        None
    } else {
        checked_out_elsewhere(repo, branch).map(|holder| holder.path)
    })
}

/// Drops every change to a tracked file, hidden ones included.
fn drop_tracked(at: &Path) -> Result<(), GitError> {
    quit_operations(at)?;
    clear_index_marks(at)?;
    refresh(at)?;
    git_ok(at, &["reset", "-q", "--hard", "--no-recurse-submodules"])?;
    empty_submodules(at)
}

/// Removes the restore points' private indexes: the next patch's points would start from
/// the finished patch's files.
fn forget_restore_index(admin: &Path) -> Result<(), GitError> {
    let unreadable = |source| GitError::ReadFolder {
        path: admin.to_path_buf(),
        source,
    };
    for entry in fs::read_dir(admin).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        if entry.file_name().as_bytes().starts_with(INDEX.as_bytes()) {
            forget(&entry.path())?;
        }
    }
    Ok(())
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
    if let Some(claim) = Claim::read(&admin).filter(|claim| claim.counts(head.as_deref())) {
        // Held to the end of this block, so that only one call finishes it.
        if claim.branch != *branch || !claim.hold(&admin)? {
            return Err(not_set_aside());
        }
        if !admin.join(SET_ASIDE).exists() {
            let base = finish_taking(repo, at, &admin, branch, claim.base, reuse_branch)?;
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
    // Without a lock on the index, which another take may need at this moment.
    let status = [
        "--no-optional-locks",
        "status",
        "--porcelain=v1",
        "--untracked-files=all",
    ];
    let status = git_ok(at, &status)?;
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

    let Some(_claim) = Claim::make(&admin, branch, &base)? else {
        return Err(not_set_aside());
    };
    // A repeated set-aside killed before it dropped anything.
    forget(&admin.join(SETTING_ASIDE))?;
    forget(&admin.join(SET_ASIDE))?;
    let made = !matches!(source, Some(Source::Local));
    let checked_out = make_branch(repo, branch, &base, source)
        .and_then(|()| check_out(repo, at, &admin, branch))
        .and_then(|()| clean_untracked(at))
        .and_then(|()| run_checkout_hook(at, base.as_str()));
    if let Err(error) = checked_out {
        // Back to set aside, so the folder can still be taken. No hooks run on the way.
        let _ = git(at, &["update-ref", "--no-deref", "HEAD", &before]);
        let _ = write_files(at);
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

/// A take's [`TAKING`] record: the branch and base it claimed the worktree for. Whoever
/// made or [holds](Claim::hold) it has it locked until this is dropped.
struct Claim {
    branch: Branch,
    base: CommitSha,
    file: File,
}

impl Claim {
    fn read(admin: &Path) -> Option<Self> {
        let mut file = File::open(admin.join(TAKING)).ok()?;
        let mut text = String::new();
        file.read_to_string(&mut text).ok()?;
        let (branch, base) = text.trim_end().split_once('\n')?;
        Some(Self {
            branch: Branch::new(branch),
            base: CommitSha::new(base),
            file,
        })
    }

    /// Claims the set-aside worktree for `branch`; none when another caller has or had it.
    fn make(admin: &Path, branch: &Branch, base: &CommitSha) -> Result<Option<Self>, GitError> {
        static CLAIMS: AtomicU64 = AtomicU64::new(0);
        let taking = admin.join(TAKING);
        let nth = CLAIMS.fetch_add(1, Ordering::Relaxed);
        let own = admin.join(format!("{TAKING}.{}-{nth}", process::id()));
        let mut file = File::create(&own).map_err(record_failed(&own))?;
        let text = format!("{}\n{}\n", branch.as_str(), base.as_str());
        file.write_all(text.as_bytes())
            .map_err(record_failed(&own))?;
        // Locked before it can be seen.
        lock(&file, &own)?;
        // Unlike a rename, a link fails when the record is there.
        let linked = fs::hard_link(&own, &taking);
        forget(&own)?;
        match linked {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(None),
            Err(e) => return Err(record_failed(&taking)(e)),
        }
        if admin.join(SET_ASIDE).exists() {
            return Ok(Some(Self {
                branch: branch.clone(),
                base: base.clone(),
                file,
            }));
        }
        // Another caller took it, start to end, since this one looked.
        forget(&taking)?;
        Ok(None)
    }

    /// Whether it counts in a worktree with HEAD on `head`. On another branch, the
    /// worktree is that branch's and the claim came too late.
    fn counts(&self, head: Option<&str>) -> bool {
        head.is_none_or(|on| on == full_name(&self.branch))
    }

    /// Locks it; false when the take that made it still runs, or has ended since.
    fn hold(&self, admin: &Path) -> Result<bool, GitError> {
        let taking = admin.join(TAKING);
        if !lock(&self.file, &taking)? {
            return Ok(false);
        }
        let own = self.file.metadata().map_err(record_failed(&taking))?;
        Ok(fs::metadata(&taking).is_ok_and(|now| (now.dev(), now.ino()) == (own.dev(), own.ino())))
    }
}

/// Locks `file` until it is closed; false when someone else has it locked.
fn lock(file: &File, path: &Path) -> Result<bool, GitError> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        // A disk without locks: as if each take that is there had been cut short.
        Err(TryLockError::Error(e)) if e.kind() == io::ErrorKind::Unsupported => Ok(true),
        Err(TryLockError::Error(e)) => Err(record_failed(path)(e)),
    }
}

/// Points HEAD of `at` at `branch`, which exists, and writes the files that differ. No
/// hook runs: that is left to [`run_checkout_hook`].
fn check_out(repo: &Path, at: &Path, admin: &Path, branch: &Branch) -> Result<(), GitError> {
    if let Some(holder) = held_by_another(repo, branch, at) {
        return Err(GitError::BranchInUse {
            branch: branch.clone(),
            at: holder.path,
            prunable: holder.prunable,
        });
    }
    use_repo_settings(repo, at, admin)?;
    git_ok(at, &["symbolic-ref", "HEAD", &full_name(branch)])?;
    // A sparse checkout marks the files it leaves out.
    clear_index_marks(at)?;
    refresh(at)?;
    write_files(at)
}

/// Makes the index and the tracked files match HEAD. Writes only the files that differ,
/// unless the `.gitattributes` do: those change how a file is written, and git doesn't
/// look again at one whose content is the same.
fn write_files(at: &Path) -> Result<(), GitError> {
    // Against the index, which says what is checked out, also after a call cut short.
    let attributes = [
        "diff",
        "--cached",
        "--quiet",
        "HEAD",
        "--",
        ":(glob)**/.gitattributes",
    ];
    if !git(at, &attributes)?.success {
        // Removes every tracked file, so that all are written.
        let nothing = git_ok(at, &["hash-object", "-t", "tree", "/dev/null"])?;
        git_ok(at, &["read-tree", "--reset", "-u", &nothing])?;
    }
    git_ok(at, &["reset", "-q", "--hard", "--no-recurse-submodules"])?;
    Ok(())
}

/// Runs the repo's `post-checkout` hooks as `worktree add` does: an all-zero old commit
/// tells them the worktree is new, and so has nothing of its own set up.
fn run_checkout_hook(at: &Path, commit: &str) -> Result<(), GitError> {
    let none = "0".repeat(commit.len());
    let hook_args = [none.as_str(), commit, "1"];
    // Only hooks set in the config need `git hook run`: it gives a hook a `GIT_DIR` that
    // `worktree add` doesn't, and git before 2.36 has no such command.
    if git(at, &["config", "--get-regexp", r"^hook\..*\.command$"])?.success {
        let args = [
            "-c",
            "core.hooksPath=/dev/null",
            "hook",
            "run",
            "--ignore-missing",
            "post-checkout",
            "--",
        ];
        git_ok(at, &[&args[..], &hook_args].concat())?;
    }
    let hook = at.join(git_ok(
        at,
        &["rev-parse", "--git-path", "hooks/post-checkout"],
    )?);
    let runs = fs::metadata(&hook)
        .is_ok_and(|hook| hook.is_file() && hook.permissions().mode() & 0o111 != 0);
    if !runs {
        return Ok(());
    }
    let failed = |stderr| GitError::Failed {
        command: "post-checkout hook".to_owned(),
        stderr,
    };
    // As git does, so that a hook finds the commands that are only there.
    let mut path = OsString::from(git_ok(at, &["--exec-path"])?);
    if let Some(inherited) = env::var_os("PATH") {
        path.push(":");
        path.push(inherited);
    }
    let run_it = |mut command: Command| {
        command
            .args(hook_args)
            .current_dir(at)
            .env("PATH", &path)
            .env("GIT_PREFIX", "");
        run(&mut command, &[])
    };
    let started = match run_it(Command::new(&hook)) {
        // A file without a `#!`, which git hands to `sh`. macOS does that by itself.
        Err(GitError::GitMissing { source })
            if source.raw_os_error() == Some(Errno::ENOEXEC as i32) =>
        {
            let mut shell = Command::new("/bin/sh");
            shell.arg(&hook);
            run_it(shell)
        }
        started => started,
    };
    let output = match started {
        Ok(output) => output,
        // It is the hook that could not be started, not git.
        Err(GitError::GitMissing { source }) => return Err(failed(source.to_string())),
        Err(error) => return Err(error),
    };
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(failed(stderr.trim().to_owned()))
}

/// Gives the worktree the settings `worktree add` would: the repo's own sparse checkout
/// and `git config --worktree`, not what the finished patch set.
fn use_repo_settings(repo: &Path, at: &Path, admin: &Path) -> Result<(), GitError> {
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
    put(&admin.join("info/sparse-checkout"), sparse.as_deref())?;
    put(&admin.join("config.worktree"), config.as_deref())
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

/// Makes the file `path` hold `bytes`, or not be there.
fn put(path: &Path, bytes: Option<&[u8]>) -> Result<(), GitError> {
    let Some(bytes) = bytes else {
        return forget(path);
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(record_failed(path))?;
    }
    record(path, bytes)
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
    }
    // An existing branch may have moved since.
    let base = if reuse_branch {
        tip_of(repo, branch)?
    } else {
        base
    };
    forget_git_locks(admin)?;
    check_out(repo, at, admin, branch)?;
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
    for operation in ["rebase", "am", "cherry-pick", "revert", "merge"] {
        // `am` wants an identity even to quit, and the machine may have none. Nothing is
        // written with it.
        let identity = ["user.name=Patchbay", "user.email=patchbay@localhost"];
        let args = ["-c", identity[0], "-c", identity[1], operation, "--quit"];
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
fn empty_submodules(at: &Path) -> Result<(), GitError> {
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
        if !is_folder {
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
