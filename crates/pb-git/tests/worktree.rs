//! `GitCli::create_worktree` against real temp repos (#126).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use pb_core::Branch;
use pb_git::{Git, GitCli, GitError};
use tempfile::TempDir;

/// Helpers fail with a message; the tests unwrap it.
type Setup<T> = Result<T, Box<dyn std::error::Error>>;

/// Runs git in `dir` with a local identity, never the user's global one; returns trimmed stdout.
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

/// A temp dir holding `repo/`: a git repo with one commit. Paths are canonical
/// (macOS temp dirs sit behind the `/var` → `/private/var` symlink).
fn repo_with_one_commit() -> Setup<(TempDir, PathBuf)> {
    let tmp = TempDir::new()?;
    let repo = tmp.path().canonicalize()?.join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"])?;
    Ok((tmp, repo))
}

fn branch_exists(repo: &Path, branch: &str) -> Setup<bool> {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .status()?;
    Ok(status.success())
}

fn exclude_file(repo: &Path) -> PathBuf {
    repo.join(".git/info/exclude")
}

fn handoff_lines(exclude: &str) -> usize {
    exclude
        .lines()
        .filter(|l| l.trim() == ".patchbay/handoffs/")
        .count()
}

#[test]
fn creates_worktree_on_new_branch() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.parent().unwrap().join("wt");
    let head = git(&repo, &["rev-parse", "HEAD"]).unwrap();

    let worktree = GitCli
        .create_worktree(&repo, &Branch::new("pb/rate-limit"), &at)
        .unwrap();

    assert_eq!(worktree.path, at);
    assert_eq!(worktree.branch, Branch::new("pb/rate-limit"));
    assert_eq!(worktree.base.as_str(), head);
    assert_eq!(
        git(&at, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
        "pb/rate-limit"
    );
    assert_eq!(
        PathBuf::from(git(&at, &["rev-parse", "--show-toplevel"]).unwrap()),
        at
    );
    assert_eq!(git(&at, &["rev-parse", "HEAD"]).unwrap(), head);
}

#[test]
fn existing_branch_is_error() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    git(&repo, &["branch", "pb/x"]).unwrap();
    let at = repo.parent().unwrap().join("wt");

    let err = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap_err();

    assert!(
        matches!(&err, GitError::BranchExists { branch, .. } if branch.as_str() == "pb/x"),
        "{err:?}"
    );
    assert!(err.to_string().contains("pb/x"), "{err}");
    assert!(!at.exists());
}

#[test]
fn not_a_repo_is_error() {
    let tmp = TempDir::new().unwrap();
    let plain = tmp.path().canonicalize().unwrap();
    let at = plain.join("wt");

    let err = GitCli
        .create_worktree(&plain, &Branch::new("pb/x"), &at)
        .unwrap_err();

    assert!(
        matches!(&err, GitError::NotARepo { stderr } if !stderr.is_empty()),
        "{err:?}"
    );
    assert!(!at.exists());
}

#[test]
fn excludes_handoffs_dir_once() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let mut exclude = fs::read_to_string(exclude_file(&repo)).unwrap();
    exclude.push_str("*.log");
    fs::write(exclude_file(&repo), &exclude).unwrap();
    let parent = repo.parent().unwrap();

    GitCli
        .create_worktree(&repo, &Branch::new("pb/a"), &parent.join("a"))
        .unwrap();
    GitCli
        .create_worktree(&repo, &Branch::new("pb/b"), &parent.join("b"))
        .unwrap();

    let after = fs::read_to_string(exclude_file(&repo)).unwrap();
    assert_eq!(handoff_lines(&after), 1, "{after}");
    assert!(after.starts_with(&exclude), "{after}");
    assert!(after.lines().any(|l| l == "*.log"), "{after}");
}

#[test]
fn existing_path_is_error() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.parent().unwrap().join("wt");
    fs::create_dir(&at).unwrap();
    fs::write(at.join("keep.txt"), "mine").unwrap();

    let err = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap_err();

    assert!(
        matches!(&err, GitError::PathExists { path } if path == &at),
        "{err:?}"
    );
    assert!(!branch_exists(&repo, "pb/x").unwrap());
    assert_eq!(fs::read_to_string(at.join("keep.txt")).unwrap(), "mine");
}

#[test]
fn exclude_written_before_worktree() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let info = repo.join(".git/info");
    fs::remove_dir_all(&info).unwrap();
    fs::write(&info, "not a folder").unwrap();
    let at = repo.parent().unwrap().join("wt");

    let result = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    assert!(
        matches!(&result, Err(GitError::Exclude { .. })),
        "{result:?}"
    );
    assert!(!branch_exists(&repo, "pb/x").unwrap());
    assert!(!at.exists());
}

#[test]
fn excludes_in_common_dir_from_a_worktree() {
    let (_tmp, main) = repo_with_one_commit().unwrap();
    let side = main.parent().unwrap().join("side");
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            side.to_str().unwrap(),
        ],
    )
    .unwrap();
    let at = main.parent().unwrap().join("wt");

    GitCli
        .create_worktree(&side, &Branch::new("pb/x"), &at)
        .unwrap();

    let exclude = fs::read_to_string(exclude_file(&main)).unwrap();
    assert_eq!(handoff_lines(&exclude), 1, "{exclude}");
    assert!(side.join(".git").is_file());
    assert_eq!(
        git(&at, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
        "pb/x"
    );
}
