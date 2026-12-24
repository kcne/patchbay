//! `GitCli::create_worktree` against real temp repos (#126).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use pb_core::Branch;
use pb_git::{FakeGit, Git, GitCli, GitError, Removed, branch_name_is_valid, top_level};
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
fn branch_exists_sees_local_branches() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    git(&repo, &["branch", "pb/taken"]).unwrap();
    let fake = FakeGit::new();
    let at = Path::new("/wt/made");
    fake.create_worktree(&repo, &Branch::new("pb/made"), at)
        .unwrap();

    let real_taken = GitCli.branch_exists(&repo, &Branch::new("pb/taken"));
    let real_free = GitCli.branch_exists(&repo, &Branch::new("pb/free"));
    let fake_made = fake.branch_exists(&repo, &Branch::new("pb/made"));
    let fake_free = fake.branch_exists(&repo, &Branch::new("pb/taken"));

    assert!(real_taken.unwrap());
    assert!(!real_free.unwrap());
    assert!(fake_made.unwrap());
    assert!(!fake_free.unwrap());
}

#[test]
fn branch_exists_outside_a_repo_is_not_a_repo() {
    let tmp = TempDir::new().unwrap();
    let plain = tmp.path().canonicalize().unwrap();

    let err = GitCli
        .branch_exists(&plain, &Branch::new("pb/x"))
        .unwrap_err();

    assert!(matches!(err, GitError::NotARepo { .. }), "{err:?}");
}

#[test]
fn top_level_of_a_subfolder_is_the_repo() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let sub = repo.join("crates").join("core");
    fs::create_dir_all(&sub).unwrap();

    assert_eq!(top_level(&sub).unwrap(), repo);
}

#[test]
fn top_level_outside_a_repo_is_not_a_repo() {
    let tmp = TempDir::new().unwrap();

    let err = top_level(tmp.path()).unwrap_err();

    assert!(matches!(err, GitError::NotARepo { .. }), "{err:?}");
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

#[test]
fn qa_repo_without_commits_is_error_and_creates_nothing() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().canonicalize().unwrap().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]).unwrap();
    let at = repo.parent().unwrap().join("wt");

    let result = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    assert!(result.is_err(), "{result:?}");
    assert!(!branch_exists(&repo, "pb/x").unwrap());
    assert!(!at.exists());
}

#[test]
fn qa_missing_parent_folders_of_at_are_created() {
    // The default worktree path's parents don't exist on a first run.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.parent().unwrap().join("AS/worktrees/repo-abc123/x");

    let worktree = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();

    assert_eq!(worktree.path, at);
    assert_eq!(
        git(&at, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
        "pb/x"
    );
}

#[test]
fn qa_repo_given_as_a_subfolder_excludes_in_its_git_dir() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let sub = repo.join("sub");
    fs::create_dir(&sub).unwrap();
    let at = repo.parent().unwrap().join("wt");

    GitCli
        .create_worktree(&sub, &Branch::new("pb/x"), &at)
        .unwrap();

    let exclude = fs::read_to_string(exclude_file(&repo)).unwrap();
    assert_eq!(handoff_lines(&exclude), 1, "{exclude}");
    assert!(!sub.join(".git").exists());
}

#[test]
fn qa_existing_entry_with_crlf_is_not_added_again() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let before = "*.log\r\n.patchbay/handoffs/\r\n";
    fs::write(exclude_file(&repo), before).unwrap();

    GitCli
        .create_worktree(
            &repo,
            &Branch::new("pb/x"),
            &repo.parent().unwrap().join("wt"),
        )
        .unwrap();

    assert_eq!(fs::read_to_string(exclude_file(&repo)).unwrap(), before);
}

#[test]
fn qa_missing_info_dir_is_created() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    fs::remove_dir_all(repo.join(".git/info")).unwrap();

    GitCli
        .create_worktree(
            &repo,
            &Branch::new("pb/x"),
            &repo.parent().unwrap().join("wt"),
        )
        .unwrap();

    let exclude = fs::read_to_string(exclude_file(&repo)).unwrap();
    assert_eq!(exclude, ".patchbay/handoffs/\n");
}

#[test]
fn qa_handoffs_are_ignored_in_the_new_worktree() {
    // The point of the exclude (D24): handoffs never show in `git status`.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.parent().unwrap().join("wt");
    GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();
    fs::create_dir_all(at.join(".patchbay/handoffs")).unwrap();
    fs::write(at.join(".patchbay/handoffs/plan.md"), "plan").unwrap();
    fs::write(at.join(".patchbay/workflow.toml"), "x").unwrap();

    let status = git(&at, &["status", "--porcelain", "--untracked-files=all"]).unwrap();

    assert_eq!(status, "?? .patchbay/workflow.toml");
}

#[test]
fn qa_non_utf8_exclude_still_gets_the_entry() {
    // Git reads `info/exclude` as bytes; a Latin-1 pattern is valid there.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let before: &[u8] = b"caf\xe9.txt\n";
    fs::write(exclude_file(&repo), before).unwrap();

    let result = GitCli.create_worktree(
        &repo,
        &Branch::new("pb/x"),
        &repo.parent().unwrap().join("wt"),
    );

    assert!(result.is_ok(), "{result:?}");
    let after = fs::read(exclude_file(&repo)).unwrap();
    assert!(after.starts_with(before));
    assert!(after.ends_with(b".patchbay/handoffs/\n"));
}

#[test]
fn qa_dangling_symlink_at_path_is_path_exists() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.parent().unwrap().join("wt");
    std::os::unix::fs::symlink(repo.parent().unwrap().join("nowhere"), &at).unwrap();

    let err = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap_err();

    assert!(matches!(&err, GitError::PathExists { .. }), "{err:?}");
    assert!(!branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn qa_branch_git_rejects_is_error_and_creates_nothing() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.parent().unwrap().join("wt");

    let result = GitCli.create_worktree(&repo, &Branch::new("pb/a..b"), &at);

    assert!(
        matches!(&result, Err(GitError::Failed { .. })),
        "{result:?}"
    );
    assert!(!at.exists());
}

#[test]
fn qa_base_is_head_of_the_checked_out_branch_not_main() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    git(&repo, &["checkout", "-q", "-b", "feature"]).unwrap();
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "second"]).unwrap();
    let head = git(&repo, &["rev-parse", "HEAD"]).unwrap();
    let at = repo.parent().unwrap().join("wt");

    let worktree = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();

    assert_eq!(worktree.base.as_str(), head);
    assert_eq!(git(&at, &["rev-parse", "HEAD"]).unwrap(), head);
}

#[test]
fn qa_branch_name_in_a_tag_namespace_collision_still_creates_branch() {
    // A tag with the same name is not a branch; creation goes ahead.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    git(&repo, &["tag", "pb/x"]).unwrap();
    let at = repo.parent().unwrap().join("wt");

    GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();

    assert!(branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn relative_at_is_error_and_creates_nothing() {
    // The pre-check would look under the cwd, but git would create it under `repo`.
    let (_tmp, repo) = repo_with_one_commit().unwrap();

    let err = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), Path::new("wt"))
        .unwrap_err();

    assert!(matches!(&err, GitError::RelativePath { .. }), "{err:?}");
    assert!(!repo.join("wt").exists());
    assert!(!branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn qa2_failed_worktree_add_leaves_no_branch() {
    // `at`'s parent is a file, so git can't make the folder; the plan promises no branch is left behind.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let file = repo.parent().unwrap().join("a-file");
    fs::write(&file, "x").unwrap();
    let at = file.join("wt");

    let result = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    assert!(result.is_err(), "{result:?}");
    assert!(!branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn qa2_branch_under_an_existing_branch_name_creates_nothing() {
    // `refs/heads/pb` blocks `refs/heads/pb/x`.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    git(&repo, &["branch", "pb"]).unwrap();
    let at = repo.parent().unwrap().join("wt");

    let result = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    assert!(result.is_err(), "{result:?}");
    assert!(!at.exists());
    assert!(!branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn qa2_detached_head_is_the_base() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "second"]).unwrap();
    git(&repo, &["checkout", "-q", "--detach", "HEAD~1"]).unwrap();
    let head = git(&repo, &["rev-parse", "HEAD"]).unwrap();
    let at = repo.parent().unwrap().join("wt");

    let worktree = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();

    assert_eq!(worktree.base.as_str(), head);
}

#[test]
fn qa2_at_with_spaces_and_unicode() {
    // App Support is `~/Library/Application Support`: a space in every default path.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo
        .parent()
        .unwrap()
        .join("Application Support/worktrees/café-1/x");

    let worktree = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();

    assert_eq!(worktree.path, at);
    assert_eq!(
        git(&at, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
        "pb/x"
    );
}

#[test]
fn qa2_relative_at_leaves_exclude_untouched() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let before = fs::read(exclude_file(&repo)).ok();

    let err = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), Path::new(""))
        .unwrap_err();

    assert!(matches!(&err, GitError::RelativePath { .. }), "{err:?}");
    assert_eq!(fs::read(exclude_file(&repo)).ok(), before);
}

#[test]
fn qa2_entry_with_leading_space_does_not_count() {
    // Git keeps leading spaces in a pattern, so ` .patchbay/handoffs/` ignores nothing.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    fs::write(exclude_file(&repo), " .patchbay/handoffs/\n").unwrap();
    let at = repo.parent().unwrap().join("wt");

    GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();

    fs::create_dir_all(at.join(".patchbay/handoffs")).unwrap();
    fs::write(at.join(".patchbay/handoffs/h.md"), "x").unwrap();
    let status = git(&at, &["status", "--porcelain", "--untracked-files=all"]).unwrap();
    assert!(!status.contains("handoffs"), "{status}");
}

#[test]
fn qa2_bare_repo_gets_a_worktree_and_its_exclude() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let bare = repo.parent().unwrap().join("bare.git");
    git(
        repo.parent().unwrap(),
        &["clone", "-q", "--bare", repo.to_str().unwrap(), "bare.git"],
    )
    .unwrap();
    let at = repo.parent().unwrap().join("wt");

    GitCli
        .create_worktree(&bare, &Branch::new("pb/x"), &at)
        .unwrap();

    let exclude = fs::read_to_string(bare.join("info/exclude")).unwrap();
    assert_eq!(handoff_lines(&exclude), 1, "{exclude}");
}

#[test]
fn qa3_failing_post_checkout_hook_leaves_nothing_or_succeeds() {
    // A post-checkout hook that fails (git-lfs's, when `git-lfs` isn't on the app's PATH) makes
    // `worktree add` exit non-zero after the branch and the folder exist.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let hook = repo.join(".git/hooks/post-checkout");
    fs::write(&hook, "#!/bin/sh\nexit 2\n").unwrap();
    let mut perms = fs::metadata(&hook).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    fs::set_permissions(&hook, perms).unwrap();
    let at = repo.parent().unwrap().join("wt");

    let result = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    if result.is_err() {
        assert!(
            !at.exists(),
            "error {result:?}, but the worktree folder is left"
        );
        assert!(
            !branch_exists(&repo, "pb/x").unwrap(),
            "error {result:?}, but the branch is left"
        );
    }
}

#[test]
fn qa3_racing_creates_of_one_branch_keep_the_winners_branch() {
    // Two callers pass the pre-checks together; the loser's rollback must not delete the winner's branch.
    for _ in 0..20 {
        let (_tmp, repo) = repo_with_one_commit().unwrap();
        let parent = repo.parent().unwrap().to_path_buf();
        let results: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..4)
                .map(|i| {
                    let repo = repo.clone();
                    let at = parent.join(format!("wt{i}"));
                    s.spawn(move || GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at))
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let won: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
        assert!(won.len() <= 1, "{results:?}");
        for w in won {
            assert!(branch_exists(&repo, "pb/x").unwrap(), "{results:?}");
            assert_eq!(
                git(&w.path, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
                "pb/x"
            );
        }
    }
}

fn failing_post_checkout_hook(hooks: &Path, body: &str) -> Setup<()> {
    let hook = hooks.join("post-checkout");
    fs::write(&hook, format!("#!/bin/sh\n{body}\nexit 2\n"))?;
    let mut perms = fs::metadata(&hook)?.permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    fs::set_permissions(&hook, perms)?;
    Ok(())
}

#[test]
fn qa4_racing_creates_at_one_path_keep_the_winners_worktree() {
    // Callers with different branches pass the `PathExists` pre-check together; the loser's
    // rollback must not `worktree remove` the folder the winner just made.
    for _ in 0..20 {
        let (_tmp, repo) = repo_with_one_commit().unwrap();
        let at = repo.parent().unwrap().join("wt");
        let results: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..4)
                .map(|i| {
                    let repo = repo.clone();
                    let at = at.clone();
                    s.spawn(move || {
                        GitCli.create_worktree(&repo, &Branch::new(format!("pb/x{i}")), &at)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let won: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
        assert!(won.len() <= 1, "{results:?}");
        for w in won {
            assert!(at.exists(), "winner's worktree removed: {results:?}");
            assert_eq!(
                git(&at, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
                w.branch.as_str(),
                "{results:?}"
            );
        }
    }
}

#[test]
fn qa4_failing_hook_that_writes_files_leaves_nothing() {
    // The hook leaves untracked and nested files in the new worktree before failing.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    failing_post_checkout_hook(
        &repo.join(".git/hooks"),
        "mkdir -p deep/er && echo x > deep/er/file && echo y > top",
    )
    .unwrap();
    let at = repo.parent().unwrap().join("wt");

    let result = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    assert!(matches!(result, Err(GitError::Failed { .. })), "{result:?}");
    assert!(!at.exists(), "worktree folder left: {result:?}");
    assert!(!branch_exists(&repo, "pb/x").unwrap());
    let list = git(&repo, &["worktree", "list", "--porcelain"]).unwrap();
    assert_eq!(list.matches("worktree ").count(), 1, "{list}");
}

#[test]
fn qa4_failing_hook_in_a_linked_worktree_repo_leaves_nothing() {
    // `repo` is itself a linked worktree: hooks live in the common dir, and the rollback
    // must still find and remove the new worktree and branch.
    let (_tmp, main) = repo_with_one_commit().unwrap();
    let repo = main.parent().unwrap().join("linked");
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            repo.to_str().unwrap(),
        ],
    )
    .unwrap();
    failing_post_checkout_hook(&main.join(".git/hooks"), "").unwrap();
    let at = main.parent().unwrap().join("wt");

    let result = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    assert!(result.is_err(), "{result:?}");
    assert!(!at.exists(), "worktree folder left: {result:?}");
    assert!(!branch_exists(&main, "pb/x").unwrap());
    assert!(repo.exists(), "the user's linked worktree was removed");
}

#[test]
fn qa4_failing_hook_keeps_the_hooks_stderr() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    failing_post_checkout_hook(&repo.join(".git/hooks"), "echo 'git-lfs: not found' >&2").unwrap();
    let at = repo.parent().unwrap().join("wt");

    let result = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    match result {
        Err(GitError::Failed { stderr, .. }) => {
            assert!(stderr.contains("git-lfs: not found"), "{stderr}")
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn qa4_retry_after_a_failing_hook_is_fixed_succeeds() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    failing_post_checkout_hook(&repo.join(".git/hooks"), "").unwrap();
    let at = repo.parent().unwrap().join("wt");
    let branch = Branch::new("pb/x");
    assert!(GitCli.create_worktree(&repo, &branch, &at).is_err());

    fs::remove_file(repo.join(".git/hooks/post-checkout")).unwrap();
    let worktree = GitCli.create_worktree(&repo, &branch, &at).unwrap();

    assert_eq!(worktree.path, at);
    assert_eq!(
        git(&at, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
        "pb/x"
    );
}

#[test]
fn qa5_racing_creates_of_one_branch_leave_no_loser_folders() {
    // Each loser claimed its own `at`; its rollback must remove that empty folder.
    for _ in 0..10 {
        let (_tmp, repo) = repo_with_one_commit().unwrap();
        let parent = repo.parent().unwrap().to_path_buf();
        let results: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..4)
                .map(|i| {
                    let repo = repo.clone();
                    let at = parent.join(format!("wt{i}"));
                    s.spawn(move || GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at))
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for (i, result) in results.iter().enumerate() {
            let at = parent.join(format!("wt{i}"));
            assert_eq!(result.is_ok(), at.exists(), "wt{i}: {results:?}");
        }
    }
}

#[test]
fn qa5_empty_folder_at_path_is_path_exists_and_kept() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.parent().unwrap().join("wt");
    fs::create_dir(&at).unwrap();

    let err = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap_err();

    assert!(
        matches!(&err, GitError::PathExists { path } if path == &at),
        "{err:?}"
    );
    assert!(at.is_dir(), "the caller's empty folder was removed");
    assert!(!branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn qa5_existing_branch_does_not_claim_the_path() {
    // BranchExists is checked before the claim, so the folder is never made.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    git(&repo, &["branch", "pb/x"]).unwrap();
    let at = repo.parent().unwrap().join("missing/parents/wt");

    let err = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap_err();

    assert!(matches!(&err, GitError::BranchExists { .. }), "{err:?}");
    assert!(!repo.parent().unwrap().join("missing").exists());
}

#[test]
fn qa5_file_in_place_of_a_grandparent_folder_is_worktree_folder_error() {
    // `at` itself does not exist; a file blocks one of its parents further up.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let blocker = repo.parent().unwrap().join("worktrees");
    fs::write(&blocker, "not a folder").unwrap();
    let at = blocker.join("api-abc123/wt");

    let err = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap_err();

    assert!(
        matches!(&err, GitError::WorktreeFolder { path, .. } if path == &at),
        "{err:?}"
    );
    assert!(!branch_exists(&repo, "pb/x").unwrap());
    assert_eq!(fs::read_to_string(&blocker).unwrap(), "not a folder");
}

#[test]
fn qa5_file_in_place_of_the_parent_folder_is_worktree_folder_error() {
    // `at` does not exist; its direct parent is a file. `create_dir_all(parent)` fails with
    // AlreadyExists, which `claim` reads as "`at` already exists".
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let blocker = repo.parent().unwrap().join("api-abc123");
    fs::write(&blocker, "not a folder").unwrap();
    let at = blocker.join("wt");

    let err = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap_err();

    assert!(
        matches!(&err, GitError::WorktreeFolder { path, .. } if path == &at),
        "{err:?}"
    );
    assert!(!branch_exists(&repo, "pb/x").unwrap());
    assert_eq!(fs::read_to_string(&blocker).unwrap(), "not a folder");
}

#[test]
fn qa5_read_only_parent_is_worktree_folder_error() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let parent = repo.parent().unwrap().join("locked");
    fs::create_dir(&parent).unwrap();
    let mut perms = fs::metadata(&parent).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o555);
    fs::set_permissions(&parent, perms.clone()).unwrap();
    let at = parent.join("wt");

    let result = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    fs::set_permissions(&parent, perms).unwrap();
    assert!(
        matches!(&result, Err(GitError::WorktreeFolder { path, .. }) if path == &at),
        "{result:?}"
    );
    assert!(!at.exists());
    assert!(!branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn qa5_at_inside_the_repo_rolls_back_without_touching_the_repo() {
    // `checked_out_on` runs `git -C <at>`; an empty claimed `at` inside the repo resolves to
    // the repo itself, whose HEAD is not the new branch, so only the empty folder goes.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.join("nested/wt");

    let result = GitCli.create_worktree(&repo, &Branch::new("pb/a..b"), &at);

    assert!(
        matches!(&result, Err(GitError::Failed { .. })),
        "{result:?}"
    );
    assert!(!at.exists());
    assert_eq!(
        git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
        "main"
    );
    let list = git(&repo, &["worktree", "list", "--porcelain"]).unwrap();
    assert_eq!(list.matches("worktree ").count(), 1, "{list}");
}

#[test]
fn creating_again_at_its_own_path_returns_the_worktree() {
    // A daemon killed after `worktree add` but before recording it retries (D11).
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.parent().unwrap().join("wt");
    let first = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();

    let again = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();

    assert_eq!(again, first);
}

#[test]
fn the_branchs_worktree_at_another_path_is_still_branch_exists() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.parent().unwrap().join("wt");
    GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();
    let elsewhere = repo.parent().unwrap().join("wt2");

    let err = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &elsewhere)
        .unwrap_err();

    assert!(matches!(&err, GitError::BranchExists { .. }), "{err:?}");
    assert!(!elsewhere.exists());
}

#[test]
fn another_repos_checkout_of_the_branch_is_still_branch_exists() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    git(&repo, &["branch", "pb/x"]).unwrap();
    let (_other_tmp, other) = repo_with_one_commit().unwrap();
    git(&other, &["checkout", "-q", "-b", "pb/x"]).unwrap();

    let err = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &other)
        .unwrap_err();

    assert!(matches!(&err, GitError::BranchExists { .. }), "{err:?}");
}

#[test]
fn qa_creating_again_through_a_symlinked_folder_returns_the_worktree() {
    // PATCHBAY_HOME (or HOME) reached through a symlink, e.g. /tmp on macOS:
    // `at` isn't canonical, git's `--show-toplevel` is.
    let (tmp, repo) = repo_with_one_commit().unwrap();
    let real = tmp.path().canonicalize().unwrap().join("home");
    std::fs::create_dir(&real).unwrap();
    let link = tmp.path().canonicalize().unwrap().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let at = link.join("wt");
    let first = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();

    let again = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    assert_eq!(again.ok(), Some(first));
}

/// The state `git worktree add` leaves when killed mid-way: the worktree still locked
/// as "initializing", nothing checked out yet, HEAD as given.
fn half_made_worktree(head: &str) -> Setup<(TempDir, PathBuf, PathBuf)> {
    let (tmp, repo) = repo_with_one_commit()?;
    fs::write(repo.join("tracked"), "one")?;
    git(&repo, &["add", "tracked"])?;
    git(&repo, &["commit", "-q", "-m", "tracked"])?;
    let at = repo.parent().ok_or("no parent")?.join("wt");
    let at_str = at.to_str().ok_or("path")?;
    git(&repo, &["worktree", "add", "-q", "-b", "pb/x", at_str])?;
    let git_dir = PathBuf::from(git(&at, &["rev-parse", "--absolute-git-dir"])?);
    fs::write(git_dir.join("locked"), "initializing")?;
    fs::write(git_dir.join("HEAD"), head)?;
    fs::remove_file(at.join("tracked"))?;
    git(&at, &["read-tree", "--empty"])?;
    Ok((tmp, repo, at))
}

#[test]
fn creating_again_after_a_kill_mid_checkout_finishes_the_checkout() {
    let (_tmp, repo, at) = half_made_worktree("ref: refs/heads/pb/x\n").unwrap();

    let again = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();

    assert_eq!(again.path, at);
    assert_eq!(fs::read_to_string(at.join("tracked")).unwrap(), "one");
    assert_eq!(git(&at, &["status", "--porcelain"]).unwrap(), "");
    let list = git(&repo, &["worktree", "list", "--porcelain"]).unwrap();
    assert!(!list.contains("locked"), "{list}");
}

#[test]
fn creating_again_after_a_kill_before_head_was_set_finishes_the_checkout() {
    let zero = "0".repeat(40);
    let (_tmp, repo, at) = half_made_worktree(&format!("{zero}\n")).unwrap();

    let again = GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &at)
        .unwrap();

    assert_eq!(again.path, at);
    assert_eq!(
        git(&at, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
        "pb/x"
    );
    assert_eq!(fs::read_to_string(at.join("tracked")).unwrap(), "one");
}

#[test]
#[ignore = "#194: git killed mid `worktree add` deletes the folder, keeps the branch; again → BranchExists"]
fn qa_creating_again_after_git_cleaned_up_an_interrupted_add_makes_the_worktree() {
    // A signal aimed at `git worktree add` itself kills it before the caller's rollback.
    // git's own cleanup removes `at` and its metadata but keeps the branch `-b` made,
    // still at the base.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.parent().unwrap().join("wt");
    git(&repo, &["branch", "pb/x"]).unwrap();

    let again = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    let again = again.unwrap();
    assert_eq!(again.path, at);
    assert_eq!(
        git(&at, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
        "pb/x"
    );
}

#[test]
#[ignore = "#194: killed between `claim` and git: the empty folder makes every retry PathExists"]
fn qa_creating_again_after_a_kill_before_git_ran_makes_the_worktree() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.parent().unwrap().join("wt");
    fs::create_dir(&at).unwrap();

    let again = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    let again = again.unwrap();
    assert_eq!(again.path, at);
    assert!(branch_exists(&repo, "pb/x").unwrap());
}

#[test]
#[ignore = "#194: killed after `-b` made the branch, before the folder got its .git: BranchExists forever"]
fn qa_creating_again_after_a_kill_after_the_branch_was_made_makes_the_worktree() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let at = repo.parent().unwrap().join("wt");
    fs::create_dir(&at).unwrap();
    git(&repo, &["branch", "pb/x"]).unwrap();

    let again = GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at);

    let again = again.unwrap();
    assert_eq!(again.path, at);
}

// Removing worktrees and reading what that would lose (#190).

/// A repo with a worktree `wt` on `pb/x` under `workdirs/`; the workdirs folder is returned too.
fn repo_with_worktree() -> Setup<(TempDir, PathBuf, PathBuf, PathBuf)> {
    let (tmp, repo) = repo_with_one_commit()?;
    let workdirs = repo.parent().ok_or("no parent")?.join("workdirs");
    let at = workdirs.join("wt");
    GitCli.create_worktree(&repo, &Branch::new("pb/x"), &at)?;
    Ok((tmp, repo, workdirs, at))
}

#[test]
fn remove_worktree_removes_folder_and_branch() {
    let (_tmp, repo, workdirs, at) = repo_with_worktree().unwrap();

    let removed = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(removed, Removed::All);
    assert!(!at.exists());
    assert!(!branch_exists(&repo, "pb/x").unwrap());
    let list = git(&repo, &["worktree", "list", "--porcelain"]).unwrap();
    assert_eq!(list.matches("worktree ").count(), 1, "{list}");
}

#[test]
fn remove_worktree_already_gone_is_ok() {
    let (_tmp, repo, workdirs, at) = repo_with_worktree().unwrap();
    GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    let again = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(again, Removed::All);
}

#[test]
fn remove_worktree_keeps_branch_checked_out_elsewhere() {
    let (tmp, repo, workdirs, at) = repo_with_worktree().unwrap();
    let elsewhere = tmp.path().canonicalize().unwrap().join("elsewhere");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--force",
            elsewhere.to_str().unwrap(),
            "pb/x",
        ],
    )
    .unwrap();

    let removed = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert!(
        matches!(&removed, Removed::BranchInUse { at } if at == &elsewhere),
        "{removed:?}"
    );
    assert!(!at.exists());
    assert!(branch_exists(&repo, "pb/x").unwrap());
    assert!(elsewhere.exists());
}

#[test]
fn remove_worktree_removes_a_locked_worktree() {
    let (_tmp, repo, workdirs, at) = repo_with_worktree().unwrap();
    git(
        &repo,
        &[
            "worktree",
            "lock",
            "--reason",
            "on a usb stick",
            at.to_str().unwrap(),
        ],
    )
    .unwrap();

    let removed = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(removed, Removed::All);
    assert!(!at.exists());
    assert!(!branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn remove_worktree_folder_git_forgot_under_workdirs_is_removed() {
    let (_tmp, repo, workdirs, at) = repo_with_worktree().unwrap();
    git(&repo, &["worktree", "prune"]).unwrap();
    fs::remove_file(at.join(".git")).unwrap();
    fs::write(at.join("leftover.txt"), "x").unwrap();
    git(&repo, &["worktree", "prune"]).unwrap();

    let removed = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(removed, Removed::All);
    assert!(!at.exists());
    assert!(!branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn remove_worktree_folder_git_forgot_outside_workdirs_is_left() {
    let (_tmp, repo, workdirs, at) = repo_with_worktree().unwrap();
    let other_workdirs = repo.parent().unwrap().join("not-ours");
    fs::remove_file(at.join(".git")).unwrap();
    git(&repo, &["worktree", "prune"]).unwrap();

    let removed = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &other_workdirs)
        .unwrap();

    assert_eq!(
        removed,
        Removed::FolderLeft {
            at: at.clone(),
            branch_in_use: None
        }
    );
    assert!(at.exists());
    drop(workdirs);
}

#[test]
fn unfinished_work_of_a_clean_worktree_is_none() {
    let (_tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap();

    assert_eq!(work, None);
    drop(repo);
}

#[test]
fn unfinished_work_lists_uncommitted_and_untracked() {
    let (_tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    fs::write(at.join("tracked.txt"), "1").unwrap();
    git(&at, &["add", "tracked.txt"]).unwrap();
    git(&at, &["commit", "-q", "-m", "tracked"]).unwrap();
    git(&repo, &["merge", "-q", "pb/x"]).unwrap();
    fs::write(at.join("tracked.txt"), "2").unwrap();
    fs::write(at.join("new.txt"), "n").unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();

    let mut changed = work.changed.clone();
    changed.sort();
    assert_eq!(
        changed,
        [PathBuf::from("new.txt"), PathBuf::from("tracked.txt")]
    );
    assert_eq!(work.commits, 0);
    assert_eq!(work.tip, None);
}

#[test]
fn unfinished_work_counts_commits_no_other_ref_has() {
    let (_tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    for n in ["a", "b"] {
        fs::write(at.join(n), n).unwrap();
        git(&at, &["add", n]).unwrap();
        git(&at, &["commit", "-q", "-m", n]).unwrap();
    }
    let tip = git(&at, &["rev-parse", "HEAD"]).unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();

    assert_eq!(work.commits, 2);
    assert_eq!(
        work.tip.as_ref().map(|tip| tip.as_str()),
        Some(tip.as_str())
    );
    // Pushed: a remote-tracking ref has them.
    git(&repo, &["update-ref", "refs/remotes/origin/pb-x", &tip]).unwrap();
    let pushed = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap();
    assert_eq!(pushed, None);
}

#[test]
fn unfinished_work_follows_a_detached_head() {
    let (_tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    git(&at, &["checkout", "-q", "--detach"]).unwrap();
    fs::write(at.join("a"), "a").unwrap();
    git(&at, &["add", "a"]).unwrap();
    git(&at, &["commit", "-q", "-m", "a"]).unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();

    assert_eq!(work.commits, 1);
}

#[test]
fn unfinished_work_reports_a_lock() {
    let (_tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    git(
        &repo,
        &[
            "worktree",
            "lock",
            "--reason",
            "on a usb stick",
            at.to_str().unwrap(),
        ],
    )
    .unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();

    assert_eq!(work.locked.as_deref(), Some("on a usb stick"));
}

#[test]
fn unfinished_work_ignores_handoffs_and_ignored_files() {
    let (_tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    fs::create_dir_all(at.join(".patchbay/handoffs")).unwrap();
    fs::write(at.join(".patchbay/handoffs/a.md"), "h").unwrap();
    fs::write(at.join(".gitignore"), "target/\n").unwrap();
    git(&at, &["add", ".gitignore"]).unwrap();
    git(&at, &["commit", "-q", "-m", "ignore"]).unwrap();
    fs::create_dir(at.join("target")).unwrap();
    fs::write(at.join("target/out"), "o").unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();

    assert!(work.changed.is_empty(), "{work:?}");
    assert_eq!(work.commits, 1);
}

#[test]
fn qa_remove_worktree_after_the_repo_was_deleted_removes_the_folder() {
    let (_tmp, repo, workdirs, at) = repo_with_worktree().unwrap();
    fs::remove_dir_all(&repo).unwrap();

    let removed = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(removed, Removed::All);
    assert!(!at.exists());
}

#[test]
fn qa_remove_worktree_after_a_worktree_move_keeps_the_moved_worktree_and_branch() {
    let (tmp, repo, workdirs, at) = repo_with_worktree().unwrap();
    let moved = tmp.path().canonicalize().unwrap().join("moved");
    git(
        &repo,
        &[
            "worktree",
            "move",
            at.to_str().unwrap(),
            moved.to_str().unwrap(),
        ],
    )
    .unwrap();

    let removed = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(removed, Removed::BranchInUse { at: moved.clone() });
    assert!(moved.join(".git").exists());
    assert!(branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn qa_remove_worktree_through_a_symlinked_workdirs_path() {
    let (tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    let link = tmp.path().canonicalize().unwrap().join("link");
    std::os::unix::fs::symlink(repo.parent().unwrap(), &link).unwrap();
    let workdirs = link.join("workdirs");

    let removed = GitCli
        .remove_worktree(&repo, &workdirs.join("wt"), &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(removed, Removed::All);
    assert!(!at.exists());
    assert!(!branch_exists(&repo, "pb/x").unwrap());
    let list = git(&repo, &["worktree", "list", "--porcelain"]).unwrap();
    assert_eq!(list.matches("worktree ").count(), 1, "{list}");
}

#[test]
fn qa_remove_worktree_with_the_repo_given_as_a_subfolder() {
    let (_tmp, repo, workdirs, at) = repo_with_worktree().unwrap();
    let sub = repo.join("sub");
    fs::create_dir(&sub).unwrap();

    let removed = GitCli
        .remove_worktree(&sub, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(removed, Removed::All);
    assert!(!at.exists());
    assert!(!branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn qa_unfinished_work_of_a_folder_that_is_gone_is_none() {
    let (_tmp, repo, workdirs, at) = repo_with_worktree().unwrap();
    GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap();

    assert_eq!(work, None);
}

#[test]
fn qa_unfinished_work_lists_a_rename_once_and_odd_names_whole() {
    let (_tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    fs::write(at.join("old.txt"), "1").unwrap();
    git(&at, &["add", "old.txt"]).unwrap();
    git(&at, &["commit", "-q", "-m", "old"]).unwrap();
    git(&repo, &["merge", "-q", "pb/x"]).unwrap();
    git(&at, &["mv", "old.txt", "new.txt"]).unwrap();
    fs::write(at.join(" lead and trail "), "s").unwrap();
    fs::write(at.join("naïve\tname"), "u").unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();

    let mut changed = work.changed.clone();
    changed.sort();
    assert_eq!(
        changed,
        [
            PathBuf::from(" lead and trail "),
            PathBuf::from("naïve\tname"),
            PathBuf::from("new.txt"),
        ]
    );
}

#[test]
fn qa_unfinished_work_counts_branch_commits_after_a_switch_away() {
    let (_tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    fs::write(at.join("a"), "a").unwrap();
    git(&at, &["add", "a"]).unwrap();
    git(&at, &["commit", "-q", "-m", "a"]).unwrap();
    git(&at, &["checkout", "-q", "-b", "elsewhere", "main"]).unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();

    assert_eq!(work.commits, 1, "{work:?}");
}

#[test]
fn remove_worktree_after_the_repo_lost_its_git_dir_removes_the_folder() {
    let (_tmp, repo, workdirs, at) = repo_with_worktree().unwrap();
    fs::remove_dir_all(repo.join(".git")).unwrap();

    let removed = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(removed, Removed::All);
    assert!(!at.exists());
}

#[test]
fn unfinished_work_of_a_worktree_git_pruned_lists_its_files_and_commits() {
    let (_tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    fs::write(at.join("done.txt"), "1").unwrap();
    git(&at, &["add", "done.txt"]).unwrap();
    git(&at, &["commit", "-q", "-m", "done"]).unwrap();
    let tip = git(&at, &["rev-parse", "HEAD"]).unwrap();
    fs::create_dir(at.join("notes")).unwrap();
    fs::write(at.join("notes").join("draft.txt"), "2").unwrap();
    fs::create_dir_all(at.join(".patchbay").join("handoffs")).unwrap();
    fs::write(at.join(".patchbay").join("handoffs").join("h.md"), "h").unwrap();
    fs::remove_dir_all(repo.join(".git").join("worktrees").join("wt")).unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();

    let mut changed = work.changed.clone();
    changed.sort();
    assert_eq!(
        changed,
        vec![PathBuf::from("done.txt"), PathBuf::from("notes/draft.txt")]
    );
    assert_eq!(work.commits, 1);
    assert_eq!(
        work.tip.map(|sha| sha.as_str().to_owned()),
        Some(tip.trim().to_owned())
    );
}

#[test]
fn remove_worktree_folder_git_forgot_outside_workdirs_still_deletes_the_branch() {
    let (_tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    let other_workdirs = repo.parent().unwrap().join("not-ours");
    fs::remove_file(at.join(".git")).unwrap();
    git(&repo, &["worktree", "prune"]).unwrap();

    let removed = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &other_workdirs)
        .unwrap();

    assert_eq!(
        removed,
        Removed::FolderLeft {
            at: at.clone(),
            branch_in_use: None
        }
    );
    assert!(at.exists());
    assert!(!branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn remove_worktree_folder_left_names_a_branch_checked_out_elsewhere() {
    let (tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    let other_workdirs = repo.parent().unwrap().join("not-ours");
    fs::remove_file(at.join(".git")).unwrap();
    git(&repo, &["worktree", "prune"]).unwrap();
    let elsewhere = tmp.path().canonicalize().unwrap().join("elsewhere");
    git(
        &repo,
        &["worktree", "add", "-q", elsewhere.to_str().unwrap(), "pb/x"],
    )
    .unwrap();

    let removed = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &other_workdirs)
        .unwrap();

    assert_eq!(
        removed,
        Removed::FolderLeft {
            at: at.clone(),
            branch_in_use: Some(elsewhere)
        }
    );
    assert!(branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn qa_unfinished_work_of_a_pruned_worktree_with_a_relative_gitdir_counts_commits() {
    // `worktree.useRelativePaths` (git 2.48+) writes the `.git` file relative to the worktree.
    let (_tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    fs::write(at.join("done.txt"), "1").unwrap();
    git(&at, &["add", "done.txt"]).unwrap();
    git(&at, &["commit", "-q", "-m", "done"]).unwrap();
    let name = repo.file_name().unwrap().to_str().unwrap().to_owned();
    fs::write(
        at.join(".git"),
        format!("gitdir: ../../{name}/.git/worktrees/wt\n"),
    )
    .unwrap();
    fs::remove_dir_all(repo.join(".git").join("worktrees").join("wt")).unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();

    assert_eq!(work.commits, 1);
}

#[test]
fn unfinished_work_of_a_worktree_without_its_git_file_counts_the_branch_commits() {
    let (_tmp, repo, _workdirs, at) = repo_with_worktree().unwrap();
    fs::write(at.join("done.txt"), "1").unwrap();
    git(&at, &["add", "done.txt"]).unwrap();
    git(&at, &["commit", "-q", "-m", "done"]).unwrap();
    fs::remove_file(at.join(".git")).unwrap();
    git(&repo, &["worktree", "prune"]).unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();

    assert_eq!(work.commits, 1);
}

#[test]
fn remove_worktree_of_a_repo_that_lost_git_inside_another_repo_leaves_that_repo_alone() {
    let (tmp, repo, workdirs, at) = repo_with_worktree().unwrap();
    let outer = tmp.path().canonicalize().unwrap();
    git(&outer, &["init", "-q", "-b", "main"]).unwrap();
    git(&outer, &["commit", "-q", "--allow-empty", "-m", "first"]).unwrap();
    git(&outer, &["branch", "pb/x"]).unwrap();
    git(
        &outer,
        &["commit", "-q", "--allow-empty", "-m", "outer work"],
    )
    .unwrap();
    git(&outer, &["branch", "-f", "pb/x"]).unwrap();
    git(&outer, &["reset", "-q", "--hard", "HEAD~1"]).unwrap();
    fs::remove_dir_all(repo.join(".git")).unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap();
    GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(work, None);
    assert!(!at.exists());
    assert!(branch_exists(&outer, "pb/x").unwrap());
}

/// Makes a worktree with one commit on `pb/x` from `repo`, under `workdirs`.
fn worktree_with_a_commit(repo: &Path, workdirs: &Path) -> Setup<PathBuf> {
    let at = workdirs.join("wt");
    GitCli.create_worktree(repo, &Branch::new("pb/x"), &at)?;
    fs::write(at.join("done.txt"), "1")?;
    git(&at, &["add", "done.txt"])?;
    git(&at, &["commit", "-q", "-m", "done"])?;
    Ok(at)
}

#[test]
fn qa3_remove_worktree_of_a_bare_repo_deletes_the_branch() {
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let parent = repo.parent().unwrap().to_path_buf();
    git(
        &parent,
        &["clone", "-q", "--bare", repo.to_str().unwrap(), "bare.git"],
    )
    .unwrap();
    let bare = parent.join("bare.git");
    let workdirs = parent.join("workdirs");
    let at = worktree_with_a_commit(&bare, &workdirs).unwrap();

    let work = GitCli
        .unfinished_work(&bare, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();
    assert_eq!(work.commits, 1);
    let removed = GitCli
        .remove_worktree(&bare, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(removed, Removed::All);
    assert!(!at.exists());
    assert!(!branch_exists(&bare, "pb/x").unwrap());
}

#[test]
fn qa3_remove_worktree_whose_repo_is_a_linked_worktree_deletes_the_branch() {
    let (_tmp, main) = repo_with_one_commit().unwrap();
    let parent = main.parent().unwrap().to_path_buf();
    let repo = parent.join("linked");
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            repo.to_str().unwrap(),
        ],
    )
    .unwrap();
    let workdirs = parent.join("workdirs");
    let at = worktree_with_a_commit(&repo, &workdirs).unwrap();
    // git pruned the admin dir: only the `.git` file still names the repo.
    fs::remove_dir_all(main.join(".git/worktrees/wt")).unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();
    assert_eq!(work.commits, 1);
    let removed = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(removed, Removed::All);
    assert!(!at.exists());
    assert!(!branch_exists(&main, "pb/x").unwrap());
    assert!(repo.exists(), "the user's linked worktree was removed");
}

#[test]
fn qa3_remove_worktree_of_a_submodule_deletes_the_branch() {
    let (_tmp, sub_src) = repo_with_one_commit().unwrap();
    let parent = sub_src.parent().unwrap().to_path_buf();
    let sup = parent.join("super");
    fs::create_dir(&sup).unwrap();
    git(&sup, &["init", "-q", "-b", "main"]).unwrap();
    git(
        &sup,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            sub_src.to_str().unwrap(),
            "sub",
        ],
    )
    .unwrap();
    let repo = sup.join("sub");
    assert!(repo.join(".git").is_file());
    let workdirs = parent.join("workdirs");
    let at = worktree_with_a_commit(&repo, &workdirs).unwrap();

    let work = GitCli
        .unfinished_work(&repo, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();
    assert_eq!(work.commits, 1);
    let removed = GitCli
        .remove_worktree(&repo, &at, &Branch::new("pb/x"), &workdirs)
        .unwrap();

    assert_eq!(removed, Removed::All);
    assert!(!at.exists());
    assert!(!branch_exists(&repo, "pb/x").unwrap());
}

#[test]
fn qa3_pruned_worktree_of_a_repo_given_in_other_case_counts_commits() {
    // macOS volumes are case-insensitive by default: the same repo under another case.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    let workdirs = repo.parent().unwrap().join("workdirs");
    let at = worktree_with_a_commit(&repo, &workdirs).unwrap();
    fs::remove_dir_all(repo.join(".git/worktrees/wt")).unwrap();
    let upper = repo.parent().unwrap().join("REPO");
    if !upper.exists() {
        return; // A case-sensitive volume: no such alias.
    }

    let work = GitCli
        .unfinished_work(&upper, &at, &Branch::new("pb/x"))
        .unwrap()
        .unwrap();

    assert_eq!(work.commits, 1);
}

#[test]
fn a_branch_git_would_expand_is_not_valid() {
    // `check-ref-format --branch` turns `@{-1}` into the branch checked out before and
    // succeeds, but `worktree add -b @{-1}` can't make it.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    git(&repo, &["checkout", "-q", "-b", "other"]).unwrap();
    git(&repo, &["checkout", "-q", "main"]).unwrap();

    let valid = branch_name_is_valid(&repo, &Branch::new("@{-1}"));

    assert!(matches!(valid, Ok(false)), "{valid:?}");
}

#[test]
fn qa_a_branch_git_would_expand_to_an_upstream_is_not_valid() {
    // `@{u}`, `main@{upstream}` print the upstream's name, as `@{-1}` prints the last one.
    let (_tmp, repo) = repo_with_one_commit().unwrap();
    git(&repo, &["branch", "-q", "other"]).unwrap();
    git(&repo, &["branch", "-q", "--set-upstream-to=other"]).unwrap();

    for branch in ["@{u}", "@{upstream}", "main@{u}"] {
        let valid = branch_name_is_valid(&repo, &Branch::new(branch));
        assert!(matches!(valid, Ok(false)), "{branch}: {valid:?}");
    }
}

#[test]
fn qa_a_branch_git_keeps_as_is_stays_valid() {
    // Comparing git's printed name must not refuse an ordinary one.
    let (_tmp, repo) = repo_with_one_commit().unwrap();

    for branch in ["feature/x", "pb/a-b_c.1", "é", "@"] {
        let valid = branch_name_is_valid(&repo, &Branch::new(branch));
        assert!(matches!(valid, Ok(true)), "{branch}: {valid:?}");
    }
}

/// A repo with a branch `topic` one commit ahead of the checked-out one.
fn repo_with_topic(dir: &Path) -> Setup<(PathBuf, String)> {
    let repo = dir.join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"])?;
    git(&repo, &["checkout", "-q", "-b", "topic"])?;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "by hand"])?;
    let tip = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["checkout", "-q", "main"])?;
    Ok((repo, tip))
}

#[test]
fn a_checkout_made_again_is_the_same_worktree() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, tip) = repo_with_topic(dir.path())?;
    let at = dir.path().join("wt");
    let topic = Branch::new("topic");

    let first = GitCli.checkout_worktree(&repo, &topic, &at)?;
    let again = GitCli.checkout_worktree(&repo, &topic, &at)?;

    assert_eq!(first, again);
    assert_eq!(first.base.as_str(), tip);
    Ok(())
}

#[test]
fn a_checkout_where_something_is_leaves_the_branch() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, _) = repo_with_topic(dir.path())?;
    let at = dir.path().join("wt");
    fs::create_dir(&at)?;
    let topic = Branch::new("topic");

    let made = GitCli.checkout_worktree(&repo, &topic, &at);

    assert!(matches!(made, Err(GitError::PathExists { .. })), "{made:?}");
    assert!(GitCli.branch_exists(&repo, &topic)?);
    Ok(())
}

#[test]
fn removing_a_checkout_keeps_its_branch_and_counts_only_detached_commits() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, tip) = repo_with_topic(dir.path())?;
    let workdirs = dir.path().join("workdirs");
    let at = workdirs.join("wt");
    let topic = Branch::new("topic");
    GitCli.checkout_worktree(&repo, &topic, &at)?;

    let clean = GitCli.unfinished_work_keeping_branch(&repo, &at, &topic)?;
    git(&at, &["checkout", "-q", "--detach"])?;
    git(&at, &["commit", "-q", "--allow-empty", "-m", "detached"])?;
    let detached = GitCli.unfinished_work_keeping_branch(&repo, &at, &topic)?;
    let removed = GitCli.remove_worktree_keeping_branch(&repo, &at, &workdirs)?;

    assert_eq!(clean, None);
    assert_eq!(detached.map(|work| work.commits), Some(1));
    assert_eq!(removed, Removed::All);
    assert!(!at.exists());
    assert_eq!(git(&repo, &["rev-parse", "topic"])?, tip);
    Ok(())
}

/// A repo with branches `main` and `topic` that conflict, and `elsewhere`, a
/// worktree on `topic`.
fn repo_with_conflicting_topic(dir: &Path) -> Setup<(PathBuf, PathBuf)> {
    let (repo, _) = repo_with_topic(dir)?;
    let elsewhere = dir.canonicalize()?.join("elsewhere");
    let path = elsewhere.display().to_string();
    git(&repo, &["worktree", "add", "-q", &path, "topic"])?;
    for at in [&repo, &elsewhere] {
        fs::write(at.join("both.txt"), at.display().to_string())?;
        git(at, &["add", "both.txt"])?;
        git(at, &["commit", "-q", "-m", "both"])?;
    }
    Ok((repo, elsewhere))
}

/// `topic` can't be checked out, because the worktree `at` holds it.
fn assert_held_by(repo: &Path, at: &Path) {
    let refused = GitCli.can_check_out(repo, &Branch::new("topic"));
    assert!(
        matches!(&refused, Err(GitError::BranchInUse { at: held, .. }) if held == at),
        "{refused:?}"
    );
}

#[test]
fn a_branch_spelled_in_another_case_is_not_checked_out_twice() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, _) = repo_with_topic(dir.path())?;
    let topic = Branch::new("topic");
    GitCli.checkout_worktree(&repo, &topic, &dir.path().join("wt"))?;
    let at = dir.path().join("second");

    let second = GitCli.checkout_worktree(&repo, &Branch::new("Topic"), &at);

    // A disk that folds case finds `topic` under `Topic`; another finds nothing.
    match &second {
        Err(GitError::BranchSpelled { found, .. }) => assert_eq!(found, &topic),
        Err(GitError::BranchMissing { .. }) => {}
        other => panic!("{other:?}"),
    }
    assert!(!at.exists());
    Ok(())
}

/// Tells git, and so `GitCli`, whether the repo's disk folds case, whatever this one does.
fn set_folds_case(repo: &Path, folds: bool) -> Setup<()> {
    git(repo, &["config", "core.ignorecase", &folds.to_string()])?;
    Ok(())
}

/// A worktree of `repo` whose HEAD names `branch`, as `git worktree add <path> Topic`
/// leaves it on a disk that folds case when only `topic` exists.
fn worktree_naming(repo: &Path, branch: &str) -> Setup<PathBuf> {
    let parent = repo.parent().ok_or("no parent")?.canonicalize()?;
    let held = parent.join("held");
    let path = held.display().to_string();
    git(repo, &["worktree", "add", "-q", "--detach", &path])?;
    let head = format!("refs/heads/{branch}");
    git(&held, &["symbolic-ref", "HEAD", &head])?;
    Ok(held)
}

#[test]
fn a_branch_held_under_another_case_is_in_use() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, _) = repo_with_topic(dir.path())?;
    set_folds_case(&repo, true)?;
    let held = worktree_naming(&repo, "Topic")?;

    assert_held_by(&repo, &held);
    Ok(())
}

#[test]
fn a_branch_being_rebased_under_another_case_is_in_use() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, elsewhere) = repo_with_conflicting_topic(dir.path())?;
    set_folds_case(&repo, true)?;
    let rebased = git(&elsewhere, &["rebase", "--merge", "main"]);
    let git_dir = git(&elsewhere, &["rev-parse", "--absolute-git-dir"])?;
    let head_name = Path::new(&git_dir).join("rebase-merge/head-name");
    fs::write(head_name, "refs/heads/Topic\n")?;

    assert!(rebased.is_err(), "no conflict");
    assert_held_by(&repo, &elsewhere);
    Ok(())
}

#[test]
fn a_branch_on_origin_is_not_made_beside_a_local_one_in_another_case() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, tip) = repo_with_topic(dir.path())?;
    set_folds_case(&repo, true)?;
    git(&repo, &["update-ref", "refs/remotes/origin/Topic", &tip])?;
    // Packed, `topic` has no ref file for the disk to find under `Topic`.
    git(&repo, &["pack-refs", "--all"])?;
    let at = dir.path().join("wt");

    let made = GitCli.checkout_worktree(&repo, &Branch::new("Topic"), &at);

    assert!(
        matches!(&made, Err(GitError::BranchSpelled { found, .. }) if found.as_str() == "topic"),
        "{made:?}"
    );
    assert!(!at.exists());
    Ok(())
}

#[test]
fn branches_that_differ_in_case_are_two_where_the_disk_keeps_case() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, tip) = repo_with_topic(dir.path())?;
    set_folds_case(&repo, false)?;
    git(&repo, &["update-ref", "refs/remotes/origin/TOPIC", &tip])?;
    // Packed one after the other, so both exist on a disk that folds case too.
    git(&repo, &["pack-refs", "--all"])?;
    git(&repo, &["branch", "Topic", "main"])?;
    git(&repo, &["pack-refs", "--all"])?;
    worktree_naming(&repo, "Topic")?;

    GitCli.can_check_out(&repo, &Branch::new("topic"))?;
    GitCli.can_check_out(&repo, &Branch::new("TOPIC"))?;
    Ok(())
}

#[test]
fn removing_a_worktree_keeps_its_branch_while_another_holds_it_in_another_case() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, _) = repo_with_topic(dir.path())?;
    set_folds_case(&repo, true)?;
    let workdirs = dir.path().canonicalize()?.join("workdirs");
    let at = workdirs.join("wt");
    let mine = Branch::new("mine");
    GitCli.create_worktree(&repo, &mine, &at)?;
    let held = worktree_naming(&repo, "Mine")?;

    let removed = GitCli.remove_worktree(&repo, &at, &mine, &workdirs)?;

    assert_eq!(removed, Removed::BranchInUse { at: held });
    assert!(GitCli.branch_exists(&repo, &mine)?);
    Ok(())
}

/// Why `topic` can't be checked out.
fn refusal(repo: &Path) -> Setup<String> {
    match GitCli.can_check_out(repo, &Branch::new("topic")) {
        Err(refused @ GitError::BranchInUse { .. }) => Ok(refused.to_string()),
        other => Err(format!("{other:?}").into()),
    }
}

#[test]
fn a_branch_held_by_a_deleted_folder_says_how_to_free_it() -> Setup<()> {
    for rebasing in [false, true] {
        let dir = TempDir::new()?;
        let (repo, elsewhere) = repo_with_conflicting_topic(dir.path())?;
        if rebasing {
            assert!(git(&elsewhere, &["rebase", "main"]).is_err(), "no conflict");
        }
        let there = refusal(&repo)?;
        fs::remove_dir_all(&elsewhere)?;

        let gone = refusal(&repo)?;

        assert!(!there.contains("git worktree prune"), "{there}");
        assert!(gone.contains("git worktree prune"), "{gone}");
        git(&repo, &["worktree", "prune"])?;
        GitCli.can_check_out(&repo, &Branch::new("topic"))?;
    }
    Ok(())
}

#[test]
fn a_branch_a_deleted_folder_was_rebasing_is_in_use_with_relative_worktree_paths() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, elsewhere) = repo_with_conflicting_topic(dir.path())?;
    git(&repo, &["config", "worktree.useRelativePaths", "true"])?;
    // A move writes the paths again, now relative (git 2.48 on; older ones stay absolute).
    let held = elsewhere.with_file_name("held");
    move_worktree(&repo, &elsewhere, &held)?;
    assert!(git(&held, &["rebase", "main"]).is_err(), "no conflict");
    fs::remove_dir_all(&held)?;

    assert_held_by(&repo, &held);
    Ok(())
}

#[test]
fn a_branch_a_deleted_folder_was_rebasing_is_in_use_after_a_plain_folder_takes_its_place()
-> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, elsewhere) = repo_with_conflicting_topic(dir.path())?;
    // Inside the checkout, git run in the plain folder answers for the main checkout.
    let worktrees = repo.canonicalize()?.join(".worktrees");
    fs::create_dir(&worktrees)?;
    let held = worktrees.join("held");
    move_worktree(&repo, &elsewhere, &held)?;
    assert!(git(&held, &["rebase", "main"]).is_err(), "no conflict");
    fs::remove_dir_all(&held)?;
    fs::create_dir(&held)?;

    assert_held_by(&repo, &held);
    let refused = refusal(&repo)?;
    assert!(refused.contains("no longer a worktree"), "{refused}");
    Ok(())
}

#[test]
fn a_branch_the_main_checkout_is_rebasing_is_in_use() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, elsewhere) = repo_with_conflicting_topic(dir.path())?;
    git(
        &repo,
        &["worktree", "remove", &elsewhere.display().to_string()],
    )?;
    git(&repo, &["checkout", "-q", "topic"])?;
    assert!(git(&repo, &["rebase", "main"]).is_err(), "no conflict");

    assert_held_by(&repo, &repo.canonicalize()?);
    Ok(())
}

fn move_worktree(repo: &Path, from: &Path, to: &Path) -> Setup<()> {
    let (from, to) = (from.display().to_string(), to.display().to_string());
    git(repo, &["worktree", "move", &from, &to])?;
    Ok(())
}

#[test]
fn a_branch_held_by_a_locked_missing_folder_does_not_suggest_a_prune() -> Setup<()> {
    // Locked, e.g. on an unplugged disk: a prune would leave it.
    let dir = TempDir::new()?;
    let (repo, elsewhere) = repo_with_conflicting_topic(dir.path())?;
    git(
        &repo,
        &["worktree", "lock", &elsewhere.display().to_string()],
    )?;
    fs::remove_dir_all(&elsewhere)?;

    let refused = refusal(&repo)?;

    assert!(!refused.contains("git worktree prune"), "{refused}");
    Ok(())
}

#[test]
fn a_branch_being_rebased_in_another_worktree_is_in_use() -> Setup<()> {
    for backend in ["--merge", "--apply"] {
        let dir = TempDir::new()?;
        let (repo, elsewhere) = repo_with_conflicting_topic(dir.path())?;

        let rebased = git(&elsewhere, &["rebase", backend, "main"]);

        assert!(rebased.is_err(), "{backend} had no conflict");
        assert_eq!(git(&elsewhere, &["branch", "--show-current"])?, "");
        assert_held_by(&repo, &elsewhere);
    }
    Ok(())
}

#[test]
fn a_branch_being_bisected_in_another_worktree_is_in_use() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, elsewhere) = repo_with_conflicting_topic(dir.path())?;

    git(&elsewhere, &["bisect", "start", "topic", "topic~2"])?;

    assert_eq!(git(&elsewhere, &["branch", "--show-current"])?, "");
    assert_held_by(&repo, &elsewhere);
    Ok(())
}

#[test]
fn a_detached_worktree_holds_no_branch() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, elsewhere) = repo_with_conflicting_topic(dir.path())?;

    git(&elsewhere, &["checkout", "-q", "--detach"])?;

    GitCli.can_check_out(&repo, &Branch::new("topic"))?;
    Ok(())
}

#[test]
fn removing_a_worktree_keeps_its_branch_while_another_rebases_it() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, elsewhere) = repo_with_conflicting_topic(dir.path())?;
    let workdirs = dir.path().canonicalize()?.join("workdirs");
    let at = workdirs.join("wt");
    let mine = Branch::new("mine");
    GitCli.create_worktree(&repo, &mine, &at)?;
    // The patch let go of its branch, and the other worktree took it.
    git(&at, &["checkout", "-q", "--detach"])?;
    git(&elsewhere, &["checkout", "-q", "-B", "mine", "topic"])?;
    let rebased = git(&elsewhere, &["rebase", "main"]);

    let removed = GitCli.remove_worktree(&repo, &at, &mine, &workdirs)?;

    assert!(rebased.is_err(), "no conflict");
    assert_eq!(removed, Removed::BranchInUse { at: elsewhere });
    assert!(GitCli.branch_exists(&repo, &mine)?);
    Ok(())
}

#[test]
fn a_checkout_of_a_branch_with_its_own_history_can_be_made_again() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, _) = repo_with_topic(dir.path())?;
    git(&repo, &["checkout", "-q", "--orphan", "gh-pages"])?;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "pages"])?;
    git(&repo, &["checkout", "-q", "main"])?;
    let at = dir.path().join("wt");
    let pages = Branch::new("gh-pages");

    let first = GitCli.checkout_worktree(&repo, &pages, &at)?;
    let again = GitCli.checkout_worktree(&repo, &pages, &at)?;

    assert_eq!(first, again);
    Ok(())
}

#[test]
fn a_checked_out_branch_squash_merged_before_has_nothing_new_to_land() -> Setup<()> {
    let dir = TempDir::new()?;
    let (repo, _) = repo_with_topic(dir.path())?;
    git(&repo, &["checkout", "-q", "topic"])?;
    fs::write(repo.join("topic.txt"), "topic")?;
    git(&repo, &["add", "topic.txt"])?;
    git(&repo, &["commit", "-q", "-m", "topic"])?;
    git(&repo, &["checkout", "-q", "main"])?;
    git(&repo, &["merge", "-q", "--squash", "topic"])?;
    git(&repo, &["commit", "-q", "-m", "squashed"])?;
    let topic = Branch::new("topic");

    let made = GitCli.checkout_worktree(&repo, &topic, &dir.path().join("wt"))?;

    assert!(!GitCli.merged(&repo, &topic, Some(&made.base))?);
    Ok(())
}
