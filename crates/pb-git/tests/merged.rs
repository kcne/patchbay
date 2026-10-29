//! `Git::merged` against real temp repos and the fake (#331).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use pb_core::{Branch, CommitSha};
use pb_git::{FakeGit, Git, GitCli};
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

/// A repo on `main` with one commit, and a branch `pb/a` forked from it.
fn repo_with_branch() -> Setup<(TempDir, PathBuf, CommitSha)> {
    let tmp = TempDir::new()?;
    let repo = tmp.path().canonicalize()?.join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"])?;
    let base = CommitSha::new(git(&repo, &["rev-parse", "HEAD"])?);
    git(&repo, &["branch", "pb/a"])?;
    Ok((tmp, repo, base))
}

/// Commits a file on `pb/a` without leaving `main`.
fn commit_on_branch(repo: &Path, file: &str) -> Setup<()> {
    git(repo, &["checkout", "-q", "pb/a"])?;
    fs::write(repo.join(file), file)?;
    git(repo, &["add", file])?;
    git(repo, &["commit", "-q", "-m", file])?;
    git(repo, &["checkout", "-q", "main"])?;
    Ok(())
}

fn merged(repo: &Path, base: &CommitSha) -> Result<bool, pb_git::GitError> {
    GitCli.merged(repo, &Branch::new("pb/a"), Some(base))
}

#[test]
fn a_fast_forward_merge_is_merged() {
    let (_tmp, repo, base) = repo_with_branch().unwrap();
    commit_on_branch(&repo, "a.txt").unwrap();
    git(&repo, &["merge", "-q", "--ff-only", "pb/a"]).unwrap();

    assert!(merged(&repo, &base).unwrap());
}

#[test]
fn a_merge_commit_is_merged() {
    let (_tmp, repo, base) = repo_with_branch().unwrap();
    commit_on_branch(&repo, "a.txt").unwrap();
    fs::write(repo.join("m.txt"), "m").unwrap();
    git(&repo, &["add", "m.txt"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "main moves on"]).unwrap();
    git(&repo, &["merge", "-q", "--no-ff", "-m", "merge", "pb/a"]).unwrap();

    assert!(merged(&repo, &base).unwrap());
}

#[test]
fn a_squash_merge_of_several_commits_is_merged() {
    let (_tmp, repo, base) = repo_with_branch().unwrap();
    commit_on_branch(&repo, "a.txt").unwrap();
    commit_on_branch(&repo, "b.txt").unwrap();
    git(&repo, &["merge", "-q", "--squash", "pb/a"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "squashed"]).unwrap();

    assert!(merged(&repo, &base).unwrap());
}

#[test]
fn a_rebase_merge_is_merged() {
    let (_tmp, repo, base) = repo_with_branch().unwrap();
    commit_on_branch(&repo, "a.txt").unwrap();
    fs::write(repo.join("m.txt"), "m").unwrap();
    git(&repo, &["add", "m.txt"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "main moves on"]).unwrap();
    git(&repo, &["cherry-pick", "pb/a"]).unwrap();

    assert!(merged(&repo, &base).unwrap());
}

#[test]
fn a_branch_main_has_not_taken_is_not_merged() {
    let (_tmp, repo, base) = repo_with_branch().unwrap();
    commit_on_branch(&repo, "a.txt").unwrap();

    assert!(!merged(&repo, &base).unwrap());
}

#[test]
fn a_branch_with_no_commits_of_its_own_is_not_merged() {
    let (_tmp, repo, base) = repo_with_branch().unwrap();

    assert!(!merged(&repo, &base).unwrap());
}

#[test]
fn the_fake_merges_the_branches_it_is_told_to() {
    let git = FakeGit::new();
    let repo = Path::new("/code/api");
    git.merge(&Branch::new("pb/a"));

    assert!(git.merged(repo, &Branch::new("pb/a"), None).unwrap());
    assert!(!git.merged(repo, &Branch::new("pb/b"), None).unwrap());
}

#[test]
fn a_branch_whose_commits_undo_each_other_is_not_merged() {
    let (_tmp, repo, base) = repo_with_branch().unwrap();
    commit_on_branch(&repo, "a.txt").unwrap();
    git(&repo, &["checkout", "-q", "pb/a"]).unwrap();
    git(&repo, &["rm", "-q", "a.txt"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "undo"]).unwrap();
    git(&repo, &["checkout", "-q", "main"]).unwrap();

    assert!(!merged(&repo, &base).unwrap());
}

#[test]
fn a_merge_on_origin_main_is_seen_without_origin_head() {
    let (_tmp, repo, base) = repo_with_branch().unwrap();
    commit_on_branch(&repo, "a.txt").unwrap();
    // A remote added after the clone has no `origin/HEAD`; a fetch moved
    // `origin/main` past the merge, and the local `main` is behind.
    let tip = git(&repo, &["rev-parse", "pb/a"]).unwrap();
    git(&repo, &["update-ref", "refs/remotes/origin/main", &tip]).unwrap();

    assert!(merged(&repo, &base).unwrap());
}
