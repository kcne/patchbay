//! `Git::fetch_default_branch` against real temp repos (#331).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use pb_git::{Git, GitCli};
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

#[test]
fn a_fetch_brings_origins_default_branch() {
    let (_tmp, root, repo) = repo().unwrap();
    let origin = with_origin(&root, &repo).unwrap();
    let merged = commit_on_origin(&root, &origin).unwrap();

    GitCli.fetch_default_branch(&repo).unwrap();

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

    assert!(GitCli.fetch_default_branch(&repo).is_err());
}

#[test]
fn a_fetch_with_no_origin_fails() {
    let (_tmp, _root, repo) = repo().unwrap();

    assert!(GitCli.fetch_default_branch(&repo).is_err());
}
