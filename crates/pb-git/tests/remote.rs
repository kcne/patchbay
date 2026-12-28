//! `remote_url` and `on_origin` against real temp repos (#432).

use std::path::Path;
use std::process::Command;

use pb_git::{on_origin, remote_url};
use tempfile::TempDir;

type Setup<T> = Result<T, Box<dyn std::error::Error>>;

fn git(dir: &Path, args: &[&str]) -> Setup<()> {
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
    Ok(())
}

/// A repo on `main` with one commit, in its own temp dir.
fn repo() -> Setup<TempDir> {
    let tmp = TempDir::new()?;
    git(tmp.path(), &["init", "-q", "-b", "main"])?;
    git(
        tmp.path(),
        &["commit", "-q", "--allow-empty", "-m", "first"],
    )?;
    Ok(tmp)
}

#[test]
fn the_url_is_origins_and_none_without_it() -> Setup<()> {
    let repo = repo()?;
    let before = remote_url(repo.path());

    git(
        repo.path(),
        &["remote", "add", "origin", "git@github.com:me/app.git"],
    )?;

    assert_eq!(before, None);
    assert_eq!(
        remote_url(repo.path()),
        Some("git@github.com:me/app.git".to_string())
    );
    Ok(())
}

/// `git remote get-url` prints the remote's name when it has no URL.
#[test]
fn an_origin_without_a_url_has_none() -> Setup<()> {
    let repo = repo()?;
    let fetch = "+refs/heads/*:refs/remotes/origin/*";

    git(repo.path(), &["config", "remote.origin.fetch", fetch])?;

    assert_eq!(remote_url(repo.path()), None);
    Ok(())
}

#[test]
fn a_branch_is_on_origin_once_pushed() -> Setup<()> {
    let repo = repo()?;
    let origin = TempDir::new()?;
    git(origin.path(), &["init", "-q", "--bare"])?;
    let url = origin.path().display().to_string();
    git(repo.path(), &["remote", "add", "origin", &url])?;
    let before = on_origin(repo.path(), "main");

    git(repo.path(), &["push", "-q", "origin", "main"])?;

    assert!(!before);
    assert!(on_origin(repo.path(), "main"));
    Ok(())
}

/// `git clone --depth 1` and `--single-branch` fetch one branch only, so a push
/// of another leaves no remote-tracking ref; `push -u` still records it.
#[test]
fn qa_a_branch_pushed_from_a_single_branch_clone_is_on_origin() -> Setup<()> {
    let origin = repo()?;
    let tmp = TempDir::new()?;
    let url = origin.path().display().to_string();
    git(tmp.path(), &["clone", "-q", "--single-branch", &url, "app"])?;
    let clone = tmp.path().join("app");
    git(&clone, &["checkout", "-q", "-b", "pb/one"])?;
    let before = on_origin(&clone, "pb/one");

    git(&clone, &["push", "-q", "-u", "origin", "pb/one"])?;

    assert!(!before);
    assert!(on_origin(&clone, "pb/one"));
    Ok(())
}

/// A branch made from `origin/main` tracks `main`, which says nothing of a push.
#[test]
fn a_branch_that_tracks_another_one_is_not_on_origin() -> Setup<()> {
    let origin = repo()?;
    let tmp = TempDir::new()?;
    let url = origin.path().display().to_string();
    git(tmp.path(), &["clone", "-q", &url, "app"])?;
    let clone = tmp.path().join("app");

    git(
        &clone,
        &["checkout", "-q", "-b", "pb/one", "--track", "origin/main"],
    )?;

    assert!(!on_origin(&clone, "pb/one"));
    Ok(())
}

/// Git splits a config key at its first and last dot, so a branch with dots,
/// capitals or `=` in its name must still be found by it.
#[test]
fn qa_an_unusual_branch_name_pushed_from_a_single_branch_clone_is_on_origin() -> Setup<()> {
    let origin = repo()?;
    let tmp = TempDir::new()?;
    let url = origin.path().display().to_string();
    git(tmp.path(), &["clone", "-q", "--single-branch", &url, "app"])?;
    let clone = tmp.path().join("app");
    for branch in ["pb/v1.2.remote", "Fix=It", "432", "pb/ćilim"] {
        git(&clone, &["checkout", "-q", "-b", branch])?;
        assert!(!on_origin(&clone, branch), "{branch} before");

        git(&clone, &["push", "-q", "-u", "origin", branch])?;

        assert!(on_origin(&clone, branch), "{branch}");
    }
    Ok(())
}

/// Pushed to a fork, or to `origin` under another name: `gh` asked for this
/// name there would answer for someone else's branch.
#[test]
fn qa_a_branch_pushed_elsewhere_or_under_another_name_is_not_on_origin() -> Setup<()> {
    let origin = repo()?;
    let fork = TempDir::new()?;
    git(fork.path(), &["init", "-q", "--bare"])?;
    let tmp = TempDir::new()?;
    let url = origin.path().display().to_string();
    git(tmp.path(), &["clone", "-q", "--single-branch", &url, "app"])?;
    let clone = tmp.path().join("app");
    let fork_url = fork.path().display().to_string();
    git(&clone, &["remote", "add", "fork", &fork_url])?;
    git(&clone, &["branch", "pb/fork"])?;
    git(&clone, &["branch", "pb/renamed"])?;

    git(&clone, &["push", "-q", "-u", "fork", "pb/fork"])?;
    git(&clone, &["push", "-q", "-u", "origin", "pb/renamed:other"])?;

    assert!(!on_origin(&clone, "pb/fork"));
    assert!(!on_origin(&clone, "pb/renamed"));
    Ok(())
}
