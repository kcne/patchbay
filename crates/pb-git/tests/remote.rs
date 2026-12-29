//! `remote_url` against real temp repos (#432).

use std::path::Path;
use std::process::Command;

use pb_git::remote_url;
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
