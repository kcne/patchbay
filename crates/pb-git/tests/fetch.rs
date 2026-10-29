//! `Git::fetch_default_branch` against real temp repos (#331).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use pb_git::{Fetched, Git, GitCli, GitError};
use tempfile::TempDir;

type Setup<T> = Result<T, Box<dyn std::error::Error>>;

fn git(dir: &Path, args: &[&str]) -> Setup<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Patchbay Test",
            "-c",
            "user.email=test@patchbay.invalid",
        ])
        .args(args)
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {args:?}: {stderr}").into());
    }
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

/// A repo on `main` with one commit, and the folder it lives in.
fn repo() -> Setup<(TempDir, PathBuf, PathBuf)> {
    let tmp = TempDir::new()?;
    let root = tmp.path().canonicalize()?;
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"])?;
    Ok((tmp, root, repo))
}

/// Gives `repo` a bare `origin` it has fetched from; its path.
fn with_origin(root: &Path, repo: &Path) -> Setup<PathBuf> {
    let origin = root.join("origin.git");
    let (repo_arg, origin_arg) = (repo.display().to_string(), origin.display().to_string());
    git(root, &["clone", "-q", "--bare", &repo_arg, &origin_arg])?;
    git(repo, &["remote", "add", "origin", &origin_arg])?;
    git(repo, &["fetch", "-q", "origin"])?;
    Ok(origin)
}

/// Commits on `origin`'s `main` from another clone, as a merge on GitHub does; the commit.
fn commit_on_origin(root: &Path, origin: &Path) -> Setup<String> {
    let other = root.join("other");
    let (origin_arg, other_arg) = (origin.display().to_string(), other.display().to_string());
    git(root, &["clone", "-q", &origin_arg, &other_arg])?;
    git(&other, &["commit", "-q", "--allow-empty", "-m", "merged"])?;
    git(&other, &["push", "-q", "origin", "main"])?;
    git(&other, &["rev-parse", "HEAD"])
}

/// Long enough for any fetch a test makes that should finish.
const LIMIT: Duration = Duration::from_secs(60);

/// A fetch with [`LIMIT`] that nothing stops.
fn fetch(repo: &Path) -> Result<Fetched, GitError> {
    GitCli.fetch_default_branch(repo, LIMIT, &AtomicBool::new(false))
}

/// Makes `origin` hang for `seconds` before it answers, as a remote that never does.
fn hang_origin(repo: &Path, seconds: u32) -> Setup<()> {
    let pack = format!("sleep {seconds}; git-upload-pack");
    git(repo, &["config", "remote.origin.uploadpack", &pack])?;
    Ok(())
}

#[test]
fn a_fetch_brings_origins_default_branch() {
    let (_tmp, root, repo) = repo().unwrap();
    let origin = with_origin(&root, &repo).unwrap();
    let merged = commit_on_origin(&root, &origin).unwrap();

    assert!(matches!(fetch(&repo).unwrap(), Fetched::Updated));

    assert_eq!(
        git(&repo, &["rev-parse", "refs/remotes/origin/main"]).unwrap(),
        merged
    );
    // The local branch is the person's: a fetch never moves it.
    assert_ne!(git(&repo, &["rev-parse", "main"]).unwrap(), merged);
}

#[test]
fn a_fetch_from_an_origin_that_is_not_there_fails() {
    let (_tmp, root, repo) = repo().unwrap();
    let gone = root.join("gone.git").display().to_string();
    git(&repo, &["remote", "add", "origin", &gone]).unwrap();

    assert!(fetch(&repo).is_err());
}

#[test]
fn a_repo_without_an_origin_has_no_remote_to_fetch() {
    let (_tmp, _root, repo) = repo().unwrap();

    assert!(matches!(fetch(&repo).unwrap(), Fetched::NoRemote));
}

#[test]
fn an_origin_without_the_default_branch_has_no_remote_to_fetch() {
    let (_tmp, root, repo) = repo().unwrap();
    let origin = with_origin(&root, &repo).unwrap();
    let origin_arg = origin.display().to_string();
    git(
        &root,
        &["-C", &origin_arg, "branch", "-q", "-m", "main", "trunk"],
    )
    .unwrap();

    assert!(matches!(fetch(&repo).unwrap(), Fetched::NoRemote));
}

#[test]
fn a_hung_fetch_is_killed_after_its_timeout() {
    let (_tmp, root, repo) = repo().unwrap();
    with_origin(&root, &repo).unwrap();
    hang_origin(&repo, 60).unwrap();

    let began = Instant::now();
    let fetched =
        GitCli.fetch_default_branch(&repo, Duration::from_millis(300), &AtomicBool::new(false));

    assert!(
        matches!(fetched, Err(GitError::TimedOut { .. })),
        "{fetched:?}"
    );
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "{:?}",
        began.elapsed()
    );
}

#[test]
fn a_stopped_fetch_is_killed_at_once() {
    let (_tmp, root, repo) = repo().unwrap();
    with_origin(&root, &repo).unwrap();
    hang_origin(&repo, 60).unwrap();
    let stopped = AtomicBool::new(false);

    let began = Instant::now();
    let fetched = thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(300));
            stopped.store(true, Ordering::SeqCst);
        });
        GitCli.fetch_default_branch(&repo, LIMIT, &stopped)
    });

    assert!(
        matches!(fetched, Err(GitError::Stopped { .. })),
        "{fetched:?}"
    );
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "{:?}",
        began.elapsed()
    );
}
