//! QA attacks on setting a worktree aside and taking it again (#555).

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use pb_core::Branch;
use pb_git::{FakeGit, Git, GitCli, GitError, Worktree};
use tempfile::TempDir;

/// Helpers fail with a message; the tests unwrap it.
type Setup<T> = Result<T, Box<dyn std::error::Error>>;

/// Runs git in `dir` with a local identity; whether it succeeded, and its trimmed stdout.
fn try_git(dir: &Path, args: &[&str]) -> Setup<(bool, String)> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Patchbay Test",
            "-c",
            "user.email=test@patchbay.invalid",
            // Else a setup `commit` starts maintenance in the background, whose
            // `objects/maintenance.lock` comes and goes while a test copies `.git`.
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
        ])
        .args(args)
        .output()?;
    let text = String::from_utf8(out.stdout)?.trim_end().to_owned();
    Ok((out.status.success(), text))
}

fn git(dir: &Path, args: &[&str]) -> Setup<String> {
    match try_git(dir, args)? {
        (true, text) => Ok(text),
        (false, text) => Err(format!("git {args:?} failed: {text}").into()),
    }
}

fn write(root: &Path, file: &str, text: &str) -> Setup<()> {
    let path = root.join(file);
    fs::create_dir_all(path.parent().ok_or("no parent")?)?;
    fs::write(path, text)?;
    Ok(())
}

fn commit(dir: &Path, file: &str, text: &str) -> Setup<()> {
    write(dir, file, text)?;
    git(dir, &["add", "-f", "--", file])?;
    git(dir, &["commit", "-q", "-m", file])?;
    Ok(())
}

fn b(name: &str) -> Branch {
    Branch::new(name)
}

/// A repo that ignores `target`, and a worktree of it on `pb/one`.
struct Setting {
    _tmp: TempDir,
    root: PathBuf,
    repo: PathBuf,
    at: PathBuf,
}

impl Setting {
    fn new() -> Setup<Self> {
        let tmp = TempDir::new()?;
        let root = tmp.path().canonicalize()?;
        let repo = root.join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-q", "-b", "main"])?;
        commit(&repo, ".gitignore", "target\n*.log\n")?;
        commit(&repo, "same.txt", "same\n")?;
        commit(&repo, "dir/changed.txt", "first\n")?;
        let at = root.join("wt");
        GitCli.create_worktree(&repo, &b("pb/one"), &at)?;
        Ok(Self {
            _tmp: tmp,
            root,
            repo,
            at,
        })
    }

    fn set_aside(&self, branch: &str, kept: &[&str]) -> Result<Option<PathBuf>, GitError> {
        let kept: Vec<PathBuf> = kept.iter().map(PathBuf::from).collect();
        GitCli.set_aside_worktree(&self.repo, &self.at, &b(branch), false, &kept)
    }

    fn take(&self, branch: &str) -> Result<Worktree, GitError> {
        GitCli.take_worktree(&self.repo, &b(branch), &self.at, false)
    }

    fn reuse(&self, branch: &str) -> Result<Worktree, GitError> {
        GitCli.take_worktree(&self.repo, &b(branch), &self.at, true)
    }

    fn has_branch(&self, branch: &str) -> bool {
        GitCli
            .branch_exists(&self.repo, &b(branch))
            .is_ok_and(|found| found)
    }

    fn admin(&self, name: &str) -> Setup<PathBuf> {
        let dir = git(&self.at, &["rev-parse", "--absolute-git-dir"])?;
        Ok(PathBuf::from(dir).join(name))
    }

    fn hook(&self, body: &str) -> Setup<PathBuf> {
        let hook = self.repo.join(".git/hooks/post-checkout");
        write(&self.repo, ".git/hooks/post-checkout", body)?;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
        Ok(hook)
    }

    /// The taken worktree is what `worktree add` at the same commit gives, build output aside.
    fn assert_like_new(&self, branch: &str) -> Setup<()> {
        assert_eq!(
            git(&self.at, &["symbolic-ref", "HEAD"])?,
            format!("refs/heads/{branch}")
        );
        assert_eq!(git(&self.at, &["status", "--porcelain"])?, "");
        let fresh = self.root.join("fresh");
        let fresh_arg = fresh.to_str().ok_or("path")?;
        git(
            &self.repo,
            &["worktree", "add", "-q", "--detach", fresh_arg, branch],
        )?;
        for file in git(&fresh, &["ls-files"])?.lines() {
            assert_eq!(
                fs::read(self.at.join(file)).ok(),
                fs::read(fresh.join(file)).ok(),
                "{file}"
            );
        }
        git(&self.repo, &["worktree", "remove", "--force", fresh_arg])?;
        Ok(())
    }
}

/// Leaves a `git am` open in the worktree, with a patch that doesn't apply: git leaves the
/// files clean.
fn open_am(s: &Setting) -> Setup<()> {
    let patch = "From 0000000000000000000000000000000000000000 Mon Sep 17 00:00:00 2001\n\
        From: A <a@patchbay.invalid>\nDate: Thu, 1 Jan 2026 00:00:00 +0000\nSubject: [PATCH] x\n\n---\n\
        diff --git a/same.txt b/same.txt\n--- a/same.txt\n+++ b/same.txt\n@@ -1 +1 @@\n-other\n+new\n--\n2.0\n";
    let file = s.root.join("x.patch");
    fs::write(&file, patch)?;
    let (applied, _) = try_git(&s.at, &["am", file.to_str().ok_or("not UTF-8")?])?;
    if applied || !s.admin("rebase-apply")?.exists() {
        return Err("the `am` is not open".into());
    }
    Ok(())
}

#[test]
fn qa_a_failed_git_am_does_not_make_the_worktree_untakeable() {
    let s = Setting::new().unwrap();
    open_am(&s).unwrap();

    s.set_aside("pb/one", &[]).unwrap();
    s.take("pb/two").unwrap();

    s.assert_like_new("pb/two").unwrap();
    assert!(!s.admin("rebase-apply").unwrap().exists());
}

#[test]
fn a_failed_git_am_is_ended_where_git_knows_no_identity() {
    let s = Setting::new().unwrap();
    open_am(&s).unwrap();
    // Over whatever identity the machine has.
    git(&s.repo, &["config", "user.name", ""]).unwrap();
    git(&s.repo, &["config", "user.email", ""]).unwrap();

    s.set_aside("pb/one", &[]).unwrap();
    s.take("pb/two").unwrap();

    assert!(!s.admin("rebase-apply").unwrap().exists());
}

#[test]
fn qa_a_sparse_checkout_does_not_reach_the_next_branch() {
    let s = Setting::new().unwrap();
    git(&s.at, &["sparse-checkout", "set", "nothing"]).unwrap();
    assert!(!s.at.join("dir/changed.txt").exists());

    s.set_aside("pb/one", &[]).unwrap();
    s.take("pb/two").unwrap();

    s.assert_like_new("pb/two").unwrap();
}

#[test]
fn qa_kept_output_the_new_branch_does_not_ignore_is_not_its_change() {
    let s = Setting::new().unwrap();
    // The finished patch is the one that began ignoring `out`.
    commit(&s.at, ".gitignore", "target\n*.log\nout\n").unwrap();
    write(&s.at, "out/app", "x").unwrap();
    write(&s.at, "target/app", "x").unwrap();
    s.set_aside("pb/one", &["target", "out"]).unwrap();

    s.take("pb/two").unwrap();

    assert!(s.at.join("target/app").exists());
    s.assert_like_new("pb/two").unwrap();
}

#[test]
fn qa_finishing_a_take_respects_another_worktree_on_the_branch() {
    let s = Setting::new().unwrap();
    git(&s.repo, &["branch", "feature"]).unwrap();
    let base = git(&s.repo, &["rev-parse", "feature"]).unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    // The take stopped before its switch; the person then checked the branch out.
    fs::remove_file(s.admin("patchbay-set-aside").unwrap()).unwrap();
    fs::write(
        s.admin("patchbay-taking").unwrap(),
        format!("feature\n{base}\n"),
    )
    .unwrap();
    git(&s.repo, &["checkout", "-q", "feature"]).unwrap();

    let err = s.reuse("feature").unwrap_err();

    assert!(matches!(err, GitError::BranchInUse { .. }), "{err:?}");
}

#[test]
fn qa_setting_aside_a_cut_short_take_keeps_a_branch_someone_else_made() {
    let s = Setting::new().unwrap();
    let base = git(&s.repo, &["rev-parse", "HEAD"]).unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    // The take stopped before it made the branch; the person then made one of that name.
    fs::remove_file(s.admin("patchbay-set-aside").unwrap()).unwrap();
    fs::write(
        s.admin("patchbay-taking").unwrap(),
        format!("pb/two\n{base}\n"),
    )
    .unwrap();
    git(&s.repo, &["checkout", "-q", "-b", "pb/two"]).unwrap();
    commit(&s.repo, "theirs.txt", "x").unwrap();
    git(&s.repo, &["checkout", "-q", "main"]).unwrap();
    let err = s.take("pb/two").unwrap_err();
    assert!(matches!(err, GitError::BranchExists { .. }), "{err:?}");

    let _ = s.set_aside("pb/two", &[]);

    assert!(s.has_branch("pb/two"));
}

#[test]
fn qa_odd_kept_names_match_only_themselves() {
    let s = Setting::new().unwrap();
    let names = [
        "a*b",
        "q?",
        "[x]",
        "back\\slash",
        "end ",
        " lead",
        "#hash",
        "!bang",
        "tab\t",
        "{a,b}",
        "-dash",
        "žć",
        "new\nline",
        "deep/in/side",
        "**",
    ];
    let decoys = [
        "aXb",
        "qq",
        "x",
        "backslash",
        "end",
        "lead",
        "hash",
        "bang",
        "deep/in/other",
    ];
    // Everything here is ignored, so nothing counts as unfinished.
    fs::write(s.repo.join(".git/info/exclude"), "*\n").unwrap();
    for name in names.iter().chain(&decoys) {
        write(&s.at, &format!("{name}/f"), "x").unwrap();
        write(&s.at, &format!("sub/{name}/f"), "x").unwrap();
    }

    s.set_aside("pb/one", &names).unwrap();

    for name in names {
        assert!(s.at.join(name).join("f").exists(), "{name:?} is gone");
    }
    for name in decoys {
        assert!(!s.at.join(name).exists(), "{name:?} stayed");
    }
    assert!(!s.at.join("sub").exists());
}

#[test]
fn qa_a_kept_symlink_stays_and_a_removed_one_is_not_followed() {
    let s = Setting::new().unwrap();
    write(&s.root, "cache/f", "x").unwrap();
    symlink(s.root.join("cache"), s.at.join("target")).unwrap();
    symlink(s.root.join("cache"), s.at.join("x.log")).unwrap();

    s.set_aside("pb/one", &["target"]).unwrap();

    assert!(s.at.join("target/f").exists());
    assert!(fs::symlink_metadata(s.at.join("x.log")).is_err());
    assert!(s.root.join("cache/f").exists());
    s.take("pb/two").unwrap();
    s.assert_like_new("pb/two").unwrap();
}

#[test]
fn qa_an_ignored_nested_repo_is_removed() {
    let s = Setting::new().unwrap();
    let nested = s.at.join("x.log");
    fs::create_dir(&nested).unwrap();
    git(&nested, &["init", "-q"]).unwrap();
    commit(&nested, "f", "x").unwrap();

    s.set_aside("pb/one", &[]).unwrap();

    assert!(!nested.exists());
}

#[test]
fn qa_an_open_rebase_or_bisect_does_not_reach_the_next_branch() {
    let open: [fn(&Setting) -> Setup<()>; 2] = [
        |s| {
            commit(&s.at, "one.txt", "1")?;
            try_git(&s.at, &["rebase", "-q", "--exec", "false", "HEAD~1"]).map(drop)
        },
        |s| {
            commit(&s.at, "one.txt", "1")?;
            commit(&s.at, "two.txt", "2")?;
            commit(&s.at, "three.txt", "3")?;
            git(&s.at, &["bisect", "start", "HEAD", "HEAD~3"]).map(drop)
        },
    ];
    for start in open {
        let s = Setting::new().unwrap();
        start(&s).unwrap();
        assert!(
            !try_git(&s.at, &["symbolic-ref", "-q", "HEAD"]).unwrap().0,
            "nothing is open"
        );

        s.set_aside("pb/one", &[]).unwrap();

        assert!(!s.has_branch("pb/one"));
        s.take("pb/two").unwrap();
        s.assert_like_new("pb/two").unwrap();
    }
}

#[test]
fn qa_a_failed_take_never_deletes_a_branch_it_did_not_make() {
    let s = Setting::new().unwrap();
    git(&s.repo, &["checkout", "-q", "-b", "feature"]).unwrap();
    commit(&s.repo, "feature.txt", "f").unwrap();
    git(&s.repo, &["checkout", "-q", "main"]).unwrap();
    write(&s.at, "target/app", "x").unwrap();
    s.set_aside("pb/one", &["target"]).unwrap();
    let hook = s.hook("#!/bin/sh\necho x > hook.txt\nexit 1\n").unwrap();

    s.reuse("feature").unwrap_err();

    assert!(s.has_branch("feature"));
    assert!(!s.at.join("feature.txt").exists());
    assert!(s.at.join("target/app").exists());
    fs::remove_file(hook).unwrap();
    s.reuse("feature").unwrap();
    s.assert_like_new("feature").unwrap();
}

#[test]
fn qa_taking_a_branch_only_on_origin_tracks_it() {
    let s = Setting::new().unwrap();
    let origin = s.root.join("origin.git");
    let origin_arg = origin.to_str().unwrap();
    git(&s.repo, &["init", "-q", "--bare", origin_arg]).unwrap();
    git(&s.repo, &["remote", "add", "origin", origin_arg]).unwrap();
    git(&s.repo, &["checkout", "-q", "-b", "feature"]).unwrap();
    commit(&s.repo, "feature.txt", "f").unwrap();
    git(&s.repo, &["push", "-q", "origin", "feature"]).unwrap();
    git(&s.repo, &["checkout", "-q", "main"]).unwrap();
    git(&s.repo, &["branch", "-D", "feature"]).unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    let hook = s.hook("#!/bin/sh\nexit 1\n").unwrap();
    s.reuse("feature").unwrap_err();
    assert!(!s.has_branch("feature"));
    fs::remove_file(hook).unwrap();

    let taken = s.reuse("feature").unwrap();

    assert_eq!(
        taken.base.as_str(),
        git(&s.repo, &["rev-parse", "origin/feature"]).unwrap()
    );
    assert_eq!(
        git(&s.at, &["rev-parse", "--abbrev-ref", "@{upstream}"]).unwrap(),
        "origin/feature"
    );
    s.assert_like_new("feature").unwrap();
}

#[test]
fn qa_a_branch_the_repo_cannot_give_is_refused_and_the_folder_stays_takeable() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();

    let in_use = s.reuse("main").unwrap_err();
    let missing = s.reuse("nope").unwrap_err();
    // `main` is a branch, so nothing can be under it.
    s.take("main/x").unwrap_err();

    assert!(matches!(in_use, GitError::BranchInUse { .. }), "{in_use:?}");
    assert!(
        matches!(missing, GitError::BranchMissing { .. }),
        "{missing:?}"
    );
    let branches = git(&s.repo, &["for-each-ref", "--format=%(refname)"]).unwrap();
    assert_eq!(branches, "refs/heads/main");
    s.take("pb/two").unwrap();
    s.assert_like_new("pb/two").unwrap();
}

#[test]
fn qa_a_file_the_new_branch_tracks_in_a_kept_folder_wins() {
    let s = Setting::new().unwrap();
    write(&s.at, "target/config", "old").unwrap();
    write(&s.at, "target/app", "x").unwrap();
    s.set_aside("pb/one", &["target"]).unwrap();
    commit(&s.repo, "target/config", "tracked").unwrap();

    s.take("pb/two").unwrap();

    assert!(s.at.join("target/app").exists());
    s.assert_like_new("pb/two").unwrap();
}

#[test]
fn qa_a_subfolder_or_another_repos_worktree_is_never_touched() {
    let s = Setting::new().unwrap();
    let other = Setting::new().unwrap();
    write(&s.at, "run.log", "x").unwrap();
    let one = b("pb/one");

    for (repo, at) in [(&s.repo, s.at.join("dir")), (&other.repo, s.at.clone())] {
        let err = GitCli
            .set_aside_worktree(repo, &at, &one, false, &[])
            .unwrap_err();
        assert!(matches!(err, GitError::NotTheWorktree { .. }), "{err:?}");
    }
    assert!(s.at.join("run.log").exists());

    s.set_aside("pb/one", &[]).unwrap();
    for (repo, at) in [(&s.repo, s.at.join("dir")), (&other.repo, s.at.clone())] {
        let err = GitCli
            .take_worktree(repo, &b("pb/two"), &at, false)
            .unwrap_err();
        assert!(matches!(err, GitError::NotSetAside { .. }), "{err:?}");
    }
}

#[test]
fn qa_edits_after_setting_aside_are_not_dropped_by_a_repeat() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    write(&s.at, "same.txt", "mine\n").unwrap();

    let err = s.set_aside("pb/one", &[]).unwrap_err();

    assert!(matches!(err, GitError::Unfinished { .. }), "{err:?}");
    assert_eq!(fs::read_to_string(s.at.join("same.txt")).unwrap(), "mine\n");
}

/// Not a check of its own: the process `kill_at_every_git_call` kills.
#[test]
fn qa_child() {
    let Ok(root) = std::env::var("QA_ROOT").map(PathBuf::from) else {
        return;
    };
    let (repo, at) = (root.join("repo"), root.join("wt"));
    let kept = [PathBuf::from("target")];
    if std::env::var("QA_OP").unwrap() == "take" {
        GitCli
            .take_worktree(&repo, &b("pb/two"), &at, false)
            .unwrap();
    } else {
        GitCli
            .set_aside_worktree(&repo, &at, &b("pb/one"), false, &kept)
            .unwrap();
    }
}

/// Runs `op` in a process that dies right after its `nth` git call; whether it lived to the end.
fn run_killed(s: &Setting, bin: &Path, op: &str, nth: usize) -> Setup<bool> {
    let count = s.root.join("count");
    fs::write(&count, "")?;
    let path = std::env::var("PATH")?;
    let out = Command::new(std::env::current_exe()?)
        .args(["qa_child", "--exact"])
        .env("PATH", format!("{}:{path}", bin.display()))
        .env("QA_REAL_PATH", &path)
        .env("QA_ROOT", &s.root)
        .env("QA_OP", op)
        .env("QA_COUNT", &count)
        .env("QA_NTH", nth.to_string())
        .output()?;
    Ok(out.status.success())
}

#[test]
fn qa_setting_aside_killed_at_any_git_call_is_finished_by_a_repeat() {
    kill_at_every_git_call("set_aside").unwrap();
}

#[test]
fn qa_taking_killed_at_any_git_call_is_finished_by_a_repeat() {
    kill_at_every_git_call("take").unwrap();
}

/// A folder with a `git` that runs `body`, where the real one is the next on `PATH`.
fn git_that(body: &str) -> Setup<TempDir> {
    let tools = TempDir::new()?;
    let wrapper = tools.path().join("git");
    fs::write(
        &wrapper,
        format!("#!/bin/sh\nPATH=$QA_REAL_PATH\n{body}\nexec git \"$@\"\n"),
    )?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))?;
    Ok(tools)
}

/// Kills its caller right after the `QA_NTH` call.
const KILLS: &str = "echo x >> \"$QA_COUNT\"\n\
    n=$(($(wc -l < \"$QA_COUNT\")))\n\
    if [ $n = $QA_NTH ]; then\n  git \"$@\"\n  kill -9 $PPID\n  exit 1\nfi";

fn kill_at_every_git_call(op: &str) -> Setup<()> {
    let tools = git_that(KILLS)?;

    let s = Setting::new()?;
    write(&s.at, "target/app", "x")?;
    write(&s.at, "run.log", "x")?;
    git(&s.at, &["update-index", "--skip-worktree", "same.txt"])?;
    write(&s.at, "same.txt", "hidden\n")?;
    if op == "take" {
        s.set_aside("pb/one", &["target"])?;
    }
    commit(&s.repo, "dir/changed.txt", "second\n")?;
    let base = git(&s.repo, &["rev-parse", "HEAD"])?;
    // Each case starts from this copy, put back at the same paths.
    let start = TempDir::new()?;
    for dir in [&s.repo, &s.at] {
        copy(dir, start.path())?;
    }

    let mut kills = 0;
    for nth in 1..100 {
        for dir in [&s.repo, &s.at] {
            fs::remove_dir_all(dir)?;
            copy(&start.path().join(dir.file_name().ok_or("name")?), &s.root)?;
        }

        let lived = run_killed(&s, tools.path(), op, nth)?;

        let case = format!("{op}, call {nth}");
        if op == "set_aside" {
            if let Err(e) = s.set_aside("pb/one", &["target"]) {
                panic!("{case}: {e:?}");
            }
            assert!(!s.has_branch("pb/one"), "{case}");
            assert!(!s.at.join("run.log").exists(), "{case}");
        }
        match s.take("pb/two") {
            Ok(taken) => assert_eq!(taken.base.as_str(), base, "{case}"),
            Err(e) => panic!("{case}: {e:?}"),
        }
        assert!(s.at.join("target/app").exists(), "{case}");
        for (file, text) in [("same.txt", "same\n"), ("dir/changed.txt", "second\n")] {
            let found = fs::read_to_string(s.at.join(file))?;
            assert_eq!(found, text, "{case}");
        }
        assert_eq!(git(&s.at, &["status", "--porcelain"])?, "", "{case}");
        if lived {
            break;
        }
        kills += 1;
    }
    assert!(kills > 10, "{op}: only {kills} kills");
    Ok(())
}

fn copy(from: &Path, into: &Path) -> Setup<()> {
    let out = Command::new("cp").arg("-pR").args([from, into]).output()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "copying {}: {stderr}", from.display());
    Ok(())
}

#[test]
fn qa_the_fake_forgets_a_removed_worktree_it_set_aside() {
    let fake = FakeGit::new();
    let (repo, at) = (Path::new("/repo"), Path::new("/wt"));
    fake.create_worktree(repo, &b("pb/one"), at).unwrap();
    fake.set_aside_worktree(repo, at, &b("pb/one"), false, &[])
        .unwrap();
    fake.remove_worktree_keeping_branch(repo, at, Path::new("/"))
        .unwrap();

    let err = fake
        .take_worktree(repo, &b("pb/two"), at, false)
        .unwrap_err();

    assert!(matches!(err, GitError::NotSetAside { .. }), "{err:?}");
}

#[test]
fn qa_the_fake_treats_a_kept_branch_as_git_does() {
    let fake = FakeGit::new();
    let (repo, at, one) = (Path::new("/repo"), Path::new("/wt"), b("pb/one"));
    fake.create_worktree(repo, &one, at).unwrap();
    fake.set_aside_worktree(repo, at, &one, true, &[]).unwrap();

    // As a new branch it is refused; taken over and then deleted, it is gone.
    let new = fake.take_worktree(repo, &one, at, false);
    assert!(matches!(new, Err(GitError::BranchExists { .. })), "{new:?}");
    fake.take_worktree(repo, &one, at, true).unwrap();
    fake.set_aside_worktree(repo, at, &one, false, &[]).unwrap();
    assert!(!fake.branch_exists(repo, &one).unwrap());
}

#[test]
fn qa_a_kept_path_in_a_folder_that_ignores_itself_leaves_a_takeable_worktree() {
    let s = Setting::new().unwrap();
    // As a Python venv, ruff and pytest do: the folder's own `.gitignore` hides it.
    write(&s.at, ".venv/.gitignore", "*\n").unwrap();
    write(&s.at, ".venv/lib/f", "x").unwrap();
    s.set_aside("pb/one", &[".venv/lib"]).unwrap();

    s.take("pb/two").unwrap();

    s.assert_like_new("pb/two").unwrap();
}

#[test]
fn qa_a_change_to_a_tracked_file_in_an_ignored_folder_is_refused_after_a_failed_set_aside() {
    let s = Setting::new().unwrap();
    commit(&s.at, "target/config", "tracked\n").unwrap();
    write(&s.at, "target/stuck/f", "x").unwrap();
    let stuck = s.at.join("target/stuck");
    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o555)).unwrap();
    s.set_aside("pb/one", &[]).unwrap_err();
    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o755)).unwrap();
    write(&s.at, "target/config", "mine\n").unwrap();

    let err = s.set_aside("pb/one", &[]).unwrap_err();

    assert!(matches!(err, GitError::Unfinished { .. }), "{err:?}");
    assert_eq!(
        fs::read_to_string(s.at.join("target/config")).unwrap(),
        "mine\n"
    );
}

#[test]
fn qa_a_file_the_new_branch_tracks_replaces_a_kept_folder_and_the_other_way_round() {
    let s = Setting::new().unwrap();
    write(&s.at, "target/deep/app", "x").unwrap();
    write(&s.at, "x.log", "x").unwrap();
    s.set_aside("pb/one", &["target", "x.log"]).unwrap();
    commit(&s.repo, "target", "a file").unwrap();
    commit(&s.repo, "x.log/f", "in a folder").unwrap();

    s.take("pb/two").unwrap();

    s.assert_like_new("pb/two").unwrap();
}

#[test]
fn qa_new_gitattributes_apply_to_files_whose_blob_did_not_change() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    commit(&s.repo, ".gitattributes", "same.txt text eol=crlf\n").unwrap();

    s.take("pb/two").unwrap();

    s.assert_like_new("pb/two").unwrap();
}

/// What the repo's hook sees: its folder, arguments and git's own variables.
const SPY: &str = "#!/bin/sh\n\
    { echo \"$(pwd) $*\"; env | grep '^GIT_' | grep -v '^GIT_EXEC_PATH' | sort; } >> \"$SPY\"\n";

#[test]
fn qa_the_hook_sees_on_a_take_what_it_sees_in_a_new_worktree() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    let log = s.root.join("spy");
    s.hook(&SPY.replace("$SPY", log.to_str().unwrap())).unwrap();
    s.take("pb/two").unwrap();
    let taken = fs::read_to_string(&log).unwrap();
    fs::remove_file(&log).unwrap();

    let fresh = s.root.join("new");
    GitCli
        .create_worktree(&s.repo, &b("pb/three"), &fresh)
        .unwrap();

    let new = fs::read_to_string(&log).unwrap();
    assert_eq!(
        taken,
        new.replace(fresh.to_str().unwrap(), s.at.to_str().unwrap())
    );
}

#[test]
fn qa_a_hook_from_the_config_runs_once_on_a_take() {
    let s = Setting::new().unwrap();
    let log = s.root.join("spy");
    let script = s.root.join("spy.sh");
    fs::write(&script, SPY.replace("$SPY", log.to_str().unwrap())).unwrap();
    let command = format!("sh {}", script.display());
    git(&s.repo, &["config", "hook.spy.command", &command]).unwrap();
    git(&s.repo, &["config", "hook.spy.event", "post-checkout"]).unwrap();
    let fresh = s.root.join("new");
    GitCli
        .create_worktree(&s.repo, &b("pb/three"), &fresh)
        .unwrap();
    // git before 2.54 knows no hooks from the config.
    let Ok(new) = fs::read_to_string(&log) else {
        return;
    };
    s.set_aside("pb/one", &[]).unwrap();
    fs::remove_file(&log).unwrap();

    s.take("pb/two").unwrap();

    // Its folder and arguments; `git hook run` also sets `GIT_` variables for such a hook.
    let runs = |log: &str| -> Vec<String> {
        let lines = log.lines().filter(|line| !line.starts_with("GIT_"));
        lines.map(str::to_owned).collect()
    };
    let taken = fs::read_to_string(&log).unwrap();
    assert_eq!(
        runs(&taken),
        runs(&new.replace(fresh.to_str().unwrap(), s.at.to_str().unwrap()))
    );
}

#[test]
fn qa_a_hook_that_is_not_executable_does_not_stop_a_take() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    write(&s.repo, ".git/hooks/post-checkout", "#!/bin/sh\nexit 1\n").unwrap();

    s.take("pb/two").unwrap();

    s.assert_like_new("pb/two").unwrap();
}

#[test]
fn qa_where_the_repo_says_its_checkout_is_does_not_reach_a_taken_worktree() {
    let s = Setting::new().unwrap();
    git(&s.repo, &["config", "extensions.worktreeConfig", "true"]).unwrap();
    let repo = s.repo.to_str().unwrap();
    git(&s.repo, &["config", "--worktree", "core.worktree", repo]).unwrap();
    git(&s.repo, &["config", "--worktree", "core.bare", "false"]).unwrap();
    write(&s.repo, "same.txt", "the person's edit\n").unwrap();
    s.set_aside("pb/one", &[]).unwrap();

    s.take("pb/two").unwrap();

    assert_eq!(
        git(&s.at, &["rev-parse", "--show-toplevel"]).unwrap(),
        s.at.to_str().unwrap()
    );
    assert_eq!(
        fs::read_to_string(s.repo.join("same.txt")).unwrap(),
        "the person's edit\n"
    );
    s.assert_like_new("pb/two").unwrap();
}

#[test]
fn qa_a_worktree_of_a_bare_repo_is_set_aside_and_taken() {
    let s = Setting::new().unwrap();
    let bare = s.root.join("bare.git");
    let bare_arg = bare.to_str().unwrap();
    let repo = s.repo.to_str().unwrap();
    git(&s.root, &["clone", "-q", "--bare", repo, bare_arg]).unwrap();
    // `git sparse-checkout` and `worktree` docs have `core.bare` live here.
    git(&bare, &["config", "extensions.worktreeConfig", "true"]).unwrap();
    git(&bare, &["config", "--unset", "core.bare"]).unwrap();
    git(&bare, &["config", "--worktree", "core.bare", "true"]).unwrap();
    let at = s.root.join("of-bare");
    GitCli.create_worktree(&bare, &b("pb/x"), &at).unwrap();
    write(&at, "target/app", "x").unwrap();
    GitCli
        .set_aside_worktree(&bare, &at, &b("pb/x"), false, &["target".into()])
        .unwrap();

    GitCli.take_worktree(&bare, &b("pb/y"), &at, false).unwrap();

    assert_eq!(git(&at, &["status", "--porcelain"]).unwrap(), "");
    assert_eq!(
        git(&at, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
        "pb/y"
    );
    assert!(at.join("target/app").exists());
}

const LOCAL: [&str; 2] = ["-c", "protocol.file.allow=always"];

/// `s.repo` gets a submodule `vendor`, checked out in `s.at`.
fn with_submodule(s: &Setting) -> Setup<PathBuf> {
    let lib = s.root.join("lib");
    fs::create_dir(&lib)?;
    git(&lib, &["init", "-q", "-b", "main"])?;
    commit(&lib, ".gitignore", "target\n")?;
    commit(&lib, "f", "1\n")?;
    let url = lib.to_str().ok_or("path")?;
    git(
        &s.repo,
        &[&LOCAL[..], &["submodule", "add", "-q", url, "vendor"]].concat(),
    )?;
    git(&s.repo, &["commit", "-q", "-m", "vendor"])?;
    git(&s.at, &["merge", "-q", "main"])?;
    update_submodules(&s.at)?;
    assert!(s.at.join("vendor/f").exists());
    Ok(lib)
}

fn update_submodules(at: &Path) -> Setup<()> {
    git(
        at,
        &[&LOCAL[..], &["submodule", "update", "-q", "--init"]].concat(),
    )
    .map(drop)
}

/// The patch in `s.at` moves its submodule to a newer commit, and commits that.
fn bump_submodule(s: &Setting, lib: &Path) -> Setup<()> {
    commit(lib, "f", "2\n")?;
    let vendor = s.at.join("vendor");
    git(&vendor, &[&LOCAL[..], &["fetch", "-q"]].concat())?;
    git(&vendor, &["checkout", "-q", "origin/main"])?;
    git(&s.at, &["commit", "-q", "-am", "bump"]).map(drop)
}

#[test]
fn qa_a_submodule_can_be_checked_out_again_after_a_take() {
    let s = Setting::new().unwrap();
    let lib = with_submodule(&s).unwrap();
    bump_submodule(&s, &lib).unwrap();
    write(&s.at, "vendor/target/app", "x").unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    s.take("pb/two").unwrap();
    assert_eq!(git(&s.at, &["status", "--porcelain"]).unwrap(), "");

    update_submodules(&s.at).unwrap();

    assert_eq!(git(&s.at, &["status", "--porcelain"]).unwrap(), "");
    assert_eq!(fs::read_to_string(s.at.join("vendor/f")).unwrap(), "1\n");
    assert!(!s.at.join("vendor/target").exists());
}

#[test]
fn qa_a_kept_path_in_a_submodule_does_not_leave_its_commit_as_a_change() {
    let s = Setting::new().unwrap();
    let lib = with_submodule(&s).unwrap();
    bump_submodule(&s, &lib).unwrap();
    write(&s.at, "vendor/target/app", "x").unwrap();
    s.set_aside("pb/one", &["vendor/target"]).unwrap();

    s.take("pb/two").unwrap();

    assert_eq!(git(&s.at, &["status", "--porcelain"]).unwrap(), "");
}

/// Runs `outer` in a process of its own, and `inner` to its end right after `outer`'s
/// `nth` git call. Whether each succeeded; `None` for an `inner` that never ran.
fn run_within(s: &Setting, outer: &str, inner: &str, nth: usize) -> Setup<(bool, Option<bool>)> {
    let tools = TempDir::new()?;
    let wrapper = tools.path().join("git");
    fs::write(
        &wrapper,
        "#!/bin/sh\nPATH=$QA_REAL_PATH\necho x >> \"$QA_COUNT\"\n\
         n=$(($(wc -l < \"$QA_COUNT\")))\n\
         if [ $n != $QA_NTH ]; then exec git \"$@\"; fi\n\
         git \"$@\"\ncode=$?\n\
         QA_OP=$QA_INNER \"$QA_EXE\" qa_child --exact > /dev/null 2>&1 < /dev/null\n\
         echo $? > \"$QA_COUNT.inner\"\n\
         exit $code\n",
    )?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))?;
    let inner_code = s.root.join("count.inner");
    let _ = fs::remove_file(&inner_code);
    let exe = std::env::current_exe()?;
    let lived = {
        let path = std::env::var("PATH")?;
        let count = s.root.join("count");
        fs::write(&count, "")?;
        Command::new(&exe)
            .args(["qa_child", "--exact"])
            .env("PATH", format!("{}:{path}", tools.path().display()))
            .env("QA_REAL_PATH", &path)
            .env("QA_ROOT", &s.root)
            .env("QA_OP", outer)
            .env("QA_INNER", inner)
            .env("QA_EXE", &exe)
            .env("QA_COUNT", &count)
            .env("QA_NTH", nth.to_string())
            .output()?
            .status
            .success()
    };
    let inner = fs::read_to_string(inner_code).ok();
    Ok((lived, inner.map(|code| code.trim() == "0")))
}

/// The git calls of `outer` after which a whole `inner` leaves a taken worktree off its branch.
fn calls_that_lose_a_taken_worktree(outer: &str, inner: &str) -> Setup<Vec<usize>> {
    let mut lost = Vec::new();
    for nth in 1..100 {
        let s = Setting::new()?;
        s.set_aside("pb/one", &["target"])?;

        let (outer_ok, inner_ok) = run_within(&s, outer, inner, nth)?;

        let Some(inner_ok) = inner_ok else {
            assert!(nth > 5, "{outer} made only {nth} git calls");
            return Ok(lost);
        };
        let taken = if outer == "take" { outer_ok } else { inner_ok };
        let head = try_git(&s.at, &["symbolic-ref", "HEAD"])?.1;
        if taken && head != "refs/heads/pb/two" {
            lost.push(nth);
        }
    }
    Err("never ran to its end".into())
}

#[test]
fn qa_a_take_during_a_repeated_set_aside_keeps_its_worktree() {
    let lost = calls_that_lose_a_taken_worktree("set_aside", "take").unwrap();
    assert!(lost.is_empty(), "off its branch after git calls {lost:?}");
}

#[test]
fn qa_a_repeated_set_aside_during_a_take_leaves_it_the_worktree() {
    let lost = calls_that_lose_a_taken_worktree("take", "set_aside").unwrap();
    assert!(lost.is_empty(), "off its branch after git calls {lost:?}");
}

/// The state a take for `branch` leaves when it is killed right after its claim.
fn cut_take_short(s: &Setting, branch: &str) -> Setup<()> {
    let base = git(&s.repo, &["rev-parse", "HEAD"])?;
    fs::remove_file(s.admin("patchbay-set-aside")?)?;
    fs::write(s.admin("patchbay-taking")?, format!("{branch}\n{base}\n"))?;
    Ok(())
}

#[test]
fn qa_a_take_killed_between_its_settings_and_its_files_is_finished() {
    let s = Setting::new().unwrap();
    git(&s.at, &["sparse-checkout", "set", "nothing"]).unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    cut_take_short(&s, "pb/two").unwrap();
    // The repo's settings are in place; the files the finished patch left out are not.
    fs::remove_file(s.admin("info/sparse-checkout").unwrap()).unwrap();
    fs::remove_file(s.admin("config.worktree").unwrap()).unwrap();

    s.take("pb/two").unwrap();

    s.assert_like_new("pb/two").unwrap();
}

#[test]
fn qa_a_set_aside_killed_between_its_records_is_finished() {
    // Which records are there once it is done, and which one it had yet to remove or write.
    let left: [&[&str]; 3] = [
        &["patchbay-set-aside", "patchbay-setting-aside"],
        &["patchbay-setting-aside"],
        &["patchbay-set-aside"],
    ];
    for records in left {
        let s = Setting::new().unwrap();
        write(&s.at, "target/app", "x").unwrap();
        s.set_aside("pb/one", &["target"]).unwrap();
        fs::remove_file(s.admin("patchbay-set-aside").unwrap()).unwrap();
        for record in records {
            fs::write(s.admin(record).unwrap(), "").unwrap();
        }

        s.set_aside("pb/one", &["target"]).unwrap();
        s.take("pb/two").unwrap();

        assert!(s.at.join("target/app").exists(), "{records:?}");
        s.assert_like_new("pb/two").unwrap();
        for record in [
            "patchbay-set-aside",
            "patchbay-setting-aside",
            "patchbay-taking",
        ] {
            assert!(!s.admin(record).unwrap().exists(), "{records:?}: {record}");
        }
    }
}

#[test]
fn qa_a_finished_take_whose_hook_fails_can_be_repeated_or_set_aside() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    cut_take_short(&s, "pb/two").unwrap();
    let hook = s.hook("#!/bin/sh\necho x > hook.txt\nexit 1\n").unwrap();
    s.take("pb/two").unwrap_err();
    fs::remove_file(hook).unwrap();

    s.set_aside("pb/two", &[]).unwrap();

    assert!(!s.has_branch("pb/two"));
    s.take("pb/two").unwrap();
    s.assert_like_new("pb/two").unwrap();
}

#[test]
fn a_set_aside_killed_before_it_detached_head_does_not_cost_later_edits() {
    let tools = git_that(KILLS).unwrap();
    let mut on_branch = 0;
    for nth in 1..100 {
        let s = Setting::new().unwrap();
        let lived = run_killed(&s, tools.path(), "set_aside", nth).unwrap();
        if lived || !try_git(&s.at, &["symbolic-ref", "HEAD"]).unwrap().0 {
            break;
        }
        on_branch += 1;
        // The patch goes on instead, and detaches HEAD, as a rebase does.
        git(&s.at, &["checkout", "-q", "--detach"]).unwrap();
        write(&s.at, "same.txt", "mine\n").unwrap();

        let err = s.set_aside("pb/one", &[]).unwrap_err();

        assert!(
            matches!(err, GitError::Unfinished { .. }),
            "call {nth}: {err:?}"
        );
        let text = fs::read_to_string(s.at.join("same.txt")).unwrap();
        assert_eq!(text, "mine\n", "call {nth}");
    }
    assert!(on_branch > 5, "only {on_branch} kills before it detached");
}

#[test]
fn a_second_take_for_the_same_branch_does_not_finish_one_that_still_runs() {
    for nth in 1..100 {
        let s = Setting::new().unwrap();
        s.set_aside("pb/one", &[]).unwrap();
        let log = s.root.join("hook-runs");
        s.hook(&format!("#!/bin/sh\necho x >> '{}'\n", log.display()))
            .unwrap();

        let (outer, inner) = run_within(&s, "take", "take", nth).unwrap();

        let Some(inner) = inner else {
            assert!(nth > 5, "a take made only {nth} git calls");
            return;
        };
        assert!(outer || inner, "call {nth}");
        let runs = fs::read_to_string(&log).unwrap();
        assert_eq!(runs, "x\n", "call {nth}: set up more than once");
        s.assert_like_new("pb/two").unwrap();
    }
    panic!("never ran to its end");
}

#[test]
fn setting_aside_a_take_that_still_runs_leaves_it_alone() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    cut_take_short(&s, "pb/two").unwrap();
    let claim = fs::File::open(s.admin("patchbay-taking").unwrap()).unwrap();
    claim.try_lock().unwrap();

    let err = s.set_aside("pb/two", &[]).unwrap_err();

    assert!(matches!(err, GitError::NotTheWorktree { .. }), "{err:?}");
    drop(claim);
    s.set_aside("pb/two", &[]).unwrap();
}

#[test]
fn the_hook_file_runs_with_a_git_that_has_no_hook_command() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    s.hook("#!/bin/sh\necho x > made.log\n").unwrap();
    let tools = git_that("case \" $* \" in *\" hook run \"*) exit 1 ;; esac").unwrap();

    let lived = run_killed(&s, tools.path(), "take", 0).unwrap();

    assert!(lived);
    assert!(s.at.join("made.log").exists());
}

#[test]
fn qa_a_hook_without_a_shebang_runs_on_a_take_as_in_a_new_worktree() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    // git hands such a file to `sh`.
    s.hook("echo x > made.log\n").unwrap();
    let fresh = s.root.join("fresh");
    GitCli
        .create_worktree(&s.repo, &b("pb/fresh"), &fresh)
        .unwrap();
    assert!(fresh.join("made.log").exists());

    s.take("pb/two").unwrap();

    assert!(s.at.join("made.log").exists());
}

#[test]
fn qa_a_hook_in_a_relative_hooks_path_runs_on_a_take() {
    let s = Setting::new().unwrap();
    // As husky does: the hooks are in the checkout itself.
    write(
        &s.repo,
        ".husky/post-checkout",
        "#!/bin/sh\npwd > made.log\n",
    )
    .unwrap();
    let hook = s.repo.join(".husky/post-checkout");
    fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
    git(&s.repo, &["add", ".husky"]).unwrap();
    git(&s.repo, &["commit", "-q", "-m", "husky"]).unwrap();
    git(&s.repo, &["config", "core.hooksPath", ".husky"]).unwrap();
    s.set_aside("pb/one", &[]).unwrap();

    s.take("pb/two").unwrap();

    let ran_in = fs::read_to_string(s.at.join("made.log")).unwrap();
    assert_eq!(Path::new(ran_in.trim()), s.at);
}

#[test]
fn qa_new_gitattributes_with_recursing_submodules_reach_a_take() {
    for gone in [false, true] {
        let s = Setting::new().unwrap();
        let lib = with_submodule(&s).unwrap();
        bump_submodule(&s, &lib).unwrap();
        git(&s.repo, &["config", "submodule.recurse", "true"]).unwrap();
        s.set_aside("pb/one", &[]).unwrap();
        if gone {
            git(&s.repo, &["rm", "-q", "vendor"]).unwrap();
        }
        commit(&s.repo, ".gitattributes", "same.txt text eol=crlf\n").unwrap();

        s.take("pb/two").unwrap();

        assert_eq!(git(&s.at, &["status", "--porcelain"]).unwrap(), "");
        let text = fs::read_to_string(s.at.join("same.txt")).unwrap();
        assert_eq!(text, "same\r\n");
        if !gone {
            update_submodules(&s.at).unwrap();
            assert_eq!(git(&s.at, &["status", "--porcelain"]).unwrap(), "");
        }
    }
}

#[test]
fn qa_new_gitattributes_in_a_sparse_repo_reach_a_take() {
    for cone in ["--cone", "--no-cone"] {
        let s = Setting::new().unwrap();
        commit(&s.repo, "other/f", "x\n").unwrap();
        commit(&s.repo, "dir/.gitattributes", "*.txt text eol=crlf\n").unwrap();
        git(&s.repo, &["sparse-checkout", "set", cone, "dir"]).unwrap();
        s.set_aside("pb/one", &[]).unwrap();

        s.take("pb/two").unwrap();

        let fresh = s.root.join("fresh");
        GitCli
            .create_worktree(&s.repo, &b("pb/fresh"), &fresh)
            .unwrap();
        for file in ["dir/changed.txt", "other/f", "same.txt", ".gitignore"] {
            assert_eq!(
                fs::read(s.at.join(file)).ok(),
                fs::read(fresh.join(file)).ok(),
                "{cone}: {file}"
            );
        }
        assert_eq!(git(&s.at, &["status", "--porcelain"]).unwrap(), "");
    }
}

#[test]
fn qa_a_take_with_new_gitattributes_killed_at_any_git_call_is_finished() {
    let tools = git_that(KILLS).unwrap();
    for nth in 1..100 {
        let s = Setting::new().unwrap();
        write(&s.at, "target/app", "x").unwrap();
        s.set_aside("pb/one", &["target"]).unwrap();
        commit(&s.repo, ".gitattributes", "same.txt text eol=crlf\n").unwrap();

        let lived = run_killed(&s, tools.path(), "take", nth).unwrap();
        s.take("pb/two").unwrap();

        let text = fs::read_to_string(s.at.join("same.txt")).unwrap();
        assert_eq!(text, "same\r\n", "call {nth}");
        assert!(s.at.join("target/app").exists(), "call {nth}");
        assert_eq!(git(&s.at, &["status", "--porcelain"]).unwrap(), "");
        if lived {
            assert!(nth > 10, "only {nth} git calls");
            return;
        }
    }
    panic!("never ran to its end");
}

/// As a file that a take is writing looks: the same text, another time.
fn touch(file: &Path) -> Setup<()> {
    let file = fs::File::options().write(true).open(file)?;
    file.set_modified(std::time::UNIX_EPOCH)?;
    Ok(())
}

#[test]
fn qa_repeating_a_set_aside_does_not_write_the_index() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    touch(&s.at.join("same.txt")).unwrap();
    let index = s.admin("index").unwrap();
    let before = fs::read(&index).unwrap();

    s.set_aside("pb/one", &[]).unwrap();

    assert!(fs::read(&index).unwrap() == before, "the index was written");
}

#[test]
fn qa_a_hook_finds_gits_own_scripts_on_a_take_as_in_a_new_worktree() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    s.hook("#!/bin/sh\ncommand -v git-merge-octopus > made.log\n")
        .unwrap();
    let fresh = s.root.join("fresh");
    GitCli
        .create_worktree(&s.repo, &b("pb/fresh"), &fresh)
        .unwrap();
    assert!(fresh.join("made.log").exists());

    s.take("pb/two").unwrap();

    assert!(s.at.join("made.log").exists());
}

#[test]
fn a_refused_take_does_not_write_the_index() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    git(&s.repo, &["branch", "pb/two"]).unwrap();
    touch(&s.at.join("same.txt")).unwrap();
    let index = s.admin("index").unwrap();
    let before = fs::read(&index).unwrap();

    let err = s.take("pb/two").unwrap_err();

    assert!(matches!(err, GitError::BranchExists { .. }), "{err:?}");
    assert!(fs::read(&index).unwrap() == before, "the index was written");
}

#[test]
fn a_branch_checked_out_by_hand_in_a_set_aside_worktree_goes_with_it() {
    let s = Setting::new().unwrap();
    s.set_aside("pb/one", &[]).unwrap();
    git(&s.at, &["checkout", "-q", "-b", "pb/two"]).unwrap();

    let in_use = s.set_aside("pb/two", &[]).unwrap();

    assert_eq!(in_use, None);
    assert!(!s.has_branch("pb/two"));
    s.take("pb/three").unwrap();
}
