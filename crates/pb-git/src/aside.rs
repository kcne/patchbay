//! Setting a worktree aside and taking it again for another branch, keeping its build
//! output.
//!
//! How far each got is recorded in the worktree's git dir, which only Patchbay writes
//! to and which goes with the worktree, so a call cut short is finished by the next
//! (D11): [`SETTING_ASIDE`] while files are being dropped, [`SET_ASIDE`] once the
//! worktree can be taken, and [`TAKING`] while it is switched to its new branch.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use pb_core::{Branch, CommitSha};

use crate::cli::{
    GitCli, Source, branch_exists, common_dir, delete_branch, exclude_handoffs, git, git_ok, run,
    same_path, source_of, tip_of, worktree_add_failed, worktree_entry,
};
use crate::path::kept_paths;
use crate::{Git, GitError, Worktree};

const SETTING_ASIDE: &str = "patchbay-setting-aside";
const SET_ASIDE: &str = "patchbay-set-aside";
const TAKING: &str = "patchbay-taking";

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
    let taking = taking(&admin);
    let own = format!("refs/heads/{}", branch.as_str());
    if head.as_ref().is_some_and(|on| *on != own)
        || taking.as_ref().is_some_and(|(to, _)| to != branch)
    {
        return Err(not_it());
    }

    // A call cut short has already dropped files, so they look changed; nothing has
    // run in the worktree since.
    let cut_short = taking.is_some() || (head.is_none() && admin.join(SETTING_ASIDE).exists());
    if let Some(work) = GitCli.unfinished_work(repo, at, branch)?
        && (work.locked.is_some() || (!cut_short && !work.changed.is_empty()))
    {
        return Err(GitError::Unfinished {
            path: at.to_path_buf(),
            work: Box::new(work),
        });
    }

    record(&admin.join(SETTING_ASIDE), "")?;
    forget(&admin.join(SET_ASIDE))?;
    forget(&admin.join(TAKING))?;
    if cut_short {
        // Left by the git that was killed.
        forget(&admin.join("index.lock"))?;
    }
    detach(at)?;
    quit_operations(at)?;
    clear_index_marks(at)?;
    refresh(at)?;
    git_ok(at, &["reset", "-q", "--hard", "--no-recurse-submodules"])?;
    empty_submodules(at, &kept)?;
    clean(at, &kept)?;
    let in_use = if keep_branch {
        None
    } else {
        delete_branch(repo, branch)?
    };
    advance(&admin.join(SETTING_ASIDE), &admin.join(SET_ASIDE))?;
    Ok(in_use)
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
    if let Some((to, base)) = taking(&admin) {
        if to != *branch {
            return Err(not_set_aside());
        }
        finish_taking(repo, at, &admin, branch, &base, reuse_branch)?;
        return Ok(worktree(base));
    }

    let head = head_branch(at)?;
    if head.as_deref() == Some(format!("refs/heads/{}", branch.as_str()).as_str()) {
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

    let record_file = admin.join(TAKING);
    let line = format!("{}\n{}\n", branch.as_str(), base.as_str());
    record(&record_file, &line)?;
    forget(&admin.join(SET_ASIDE))?;
    let made = !matches!(source, Some(Source::Local));
    if let Err(error) = switch(repo, at, branch, &base, source) {
        // Back to set aside, so the folder can still be taken. No hooks run on the way.
        let _ = git(at, &["update-ref", "--no-deref", "HEAD", &before]);
        let _ = git(at, &["reset", "-q", "--hard", "--no-recurse-submodules"]);
        let _ = git(at, &["clean", "-q", "-fd"]);
        // A branch another process made fails as `BranchExists`, and is not ours.
        if made && !matches!(error, GitError::BranchExists { .. }) {
            let _ = git(repo, &["branch", "-D", "--", branch.as_str()]);
        }
        advance(&record_file, &admin.join(SET_ASIDE))?;
        return Err(error);
    }
    forget(&record_file)?;
    Ok(worktree(base))
}

/// Makes `branch` if `source` says it isn't local yet, and switches `at` to it,
/// writing only the files that differ.
fn switch(
    repo: &Path,
    at: &Path,
    branch: &Branch,
    base: &CommitSha,
    source: Option<Source>,
) -> Result<(), GitError> {
    make_branch(repo, branch, base, source)?;
    refresh(at)?;
    let args = [
        "switch",
        "--quiet",
        "--no-guess",
        "--no-recurse-submodules",
        branch.as_str(),
    ];
    let run = git(at, &args)?;
    if run.success {
        return Ok(());
    }
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    Err(worktree_add_failed(branch, &args, run.stderr))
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

/// Finishes a take that was killed mid-way. Nothing has run in the worktree since, so
/// pointing HEAD at `branch` and checking it out loses no work.
fn finish_taking(
    repo: &Path,
    at: &Path,
    admin: &Path,
    branch: &Branch,
    base: &CommitSha,
    reuse_branch: bool,
) -> Result<(), GitError> {
    if !branch_exists(repo, branch)? {
        let source = if reuse_branch {
            Some(source_of(repo, branch)?)
        } else {
            None
        };
        make_branch(repo, branch, base, source)?;
    } else if !reuse_branch && tip_of(repo, branch)? != *base {
        // Someone else made it in the meantime.
        return Err(GitError::BranchExists {
            branch: branch.clone(),
            stderr: String::new(),
        });
    }
    forget(&admin.join("index.lock"))?;
    let head = format!("refs/heads/{}", branch.as_str());
    git_ok(at, &["symbolic-ref", "HEAD", &head])?;
    git_ok(at, &["reset", "-q", "--hard", "--no-recurse-submodules"])?;
    git_ok(at, &["clean", "-q", "-fd"])?;
    forget(&admin.join(TAKING))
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

/// The branch and base of a take that hasn't finished.
fn taking(admin: &Path) -> Option<(Branch, CommitSha)> {
    let text = fs::read_to_string(admin.join(TAKING)).ok()?;
    let (branch, base) = text.trim_end().split_once('\n')?;
    Some((Branch::new(branch), CommitSha::new(base)))
}

fn record_failed(path: &Path) -> impl FnOnce(io::Error) -> GitError {
    let path = path.to_path_buf();
    move |source| GitError::SetAsideRecord { path, source }
}

fn record(path: &Path, text: &str) -> Result<(), GitError> {
    // Written beside it and renamed, so a record is never read half written.
    let part = path.with_extension("part");
    fs::write(&part, text)
        .and_then(|()| fs::rename(&part, path))
        .map_err(record_failed(path))
}

fn advance(from: &Path, to: &Path) -> Result<(), GitError> {
    // The text of a take is dropped: a set-aside record holds nothing.
    fs::rename(from, to).map_err(record_failed(to))
}

/// Removes the file `path`; one that isn't there is fine.
fn forget(path: &Path) -> Result<(), GitError> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(record_failed(path)(e)),
        _ => Ok(()),
    }
}

/// Leaves HEAD at its commit and on no branch, without touching a file.
fn detach(at: &Path) -> Result<(), GitError> {
    let commit = git_ok(at, &["rev-parse", "--verify", "HEAD"])?;
    git_ok(at, &["update-ref", "--no-deref", "HEAD", &commit])?;
    Ok(())
}

/// Ends a rebase, bisect, cherry-pick or revert left open, which would tie the
/// worktree to its old branch.
fn quit_operations(at: &Path) -> Result<(), GitError> {
    // Each fails or does nothing when there is none to quit.
    for args in [
        ["rebase", "--quit"],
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
    Ok(output
        .stdout
        .split(|&byte| byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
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
