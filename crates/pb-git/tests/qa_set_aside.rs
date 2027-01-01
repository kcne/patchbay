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

#[test]
#[ignore = "qa: an open `git am` survives set-aside, and every take then fails"]
fn qa_a_failed_git_am_does_not_make_the_worktree_untakeable() {
    let s = Setting::new().unwrap();
    // A patch that doesn't apply: git leaves the files clean and the `am` open.
    let patch = "From 0000000000000000000000000000000000000000 Mon Sep 17 00:00:00 2001\n\
        From: A <a@patchbay.invalid>\nDate: Thu, 1 Jan 2026 00:00:00 +0000\nSubject: [PATCH] x\n\n---\n\
        diff --git a/same.txt b/same.txt\n--- a/same.txt\n+++ b/same.txt\n@@ -1 +1 @@\n-other\n+new\n--\n2.0\n";
    let file = s.root.join("x.patch");
    fs::write(&file, patch).unwrap();
    let (applied, _) = try_git(&s.at, &["am", file.to_str().unwrap()]).unwrap();
    assert!(!applied);
    assert!(s.admin("rebase-apply").unwrap().exists());

    s.set_aside("pb/one", &[]).unwrap();
    s.take("pb/two").unwrap();

    s.assert_like_new("pb/two").unwrap();
    assert!(!s.admin("rebase-apply").unwrap().exists());
}

#[test]
#[ignore = "qa: the next branch misses the files a sparse checkout left out"]
fn qa_a_sparse_checkout_does_not_reach_the_next_branch() {
    let s = Setting::new().unwrap();
    git(&s.at, &["sparse-checkout", "set", "nothing"]).unwrap();
    assert!(!s.at.join("dir/changed.txt").exists());

    s.set_aside("pb/one", &[]).unwrap();
    s.take("pb/two").unwrap();

    s.assert_like_new("pb/two").unwrap();
}

#[test]
#[ignore = "qa: kept output the new branch does not ignore shows up as its untracked files"]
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
#[ignore = "qa: finishing a take checks out a branch another worktree holds"]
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
#[ignore = "qa: setting aside a cut-short take deletes a branch the take did not make"]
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

fn kill_at_every_git_call(op: &str) -> Setup<()> {
    let tools = TempDir::new()?;
    let wrapper = tools.path().join("git");
    fs::write(
        &wrapper,
        "#!/bin/sh\nPATH=$QA_REAL_PATH\necho x >> \"$QA_COUNT\"\n\
         n=$(($(wc -l < \"$QA_COUNT\")))\n\
         if [ $n = $QA_NTH ]; then\n  git \"$@\"\n  kill -9 $PPID\n  exit 1\nfi\n\
         exec git \"$@\"\n",
    )?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))?;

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
    let status = Command::new("cp").arg("-pR").args([from, into]).status();
    assert!(status?.success());
    Ok(())
}

#[test]
#[ignore = "qa: the fake still takes a worktree that was removed"]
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
#[ignore = "qa: the fake makes a new branch over a kept one and never deletes it"]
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
