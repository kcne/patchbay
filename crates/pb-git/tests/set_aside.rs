//! Setting a worktree aside and taking it again, against real temp repos (#555).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Barrier;
use std::time::{Duration, SystemTime};

use pb_core::{Branch, PatchId, RunKey};
use pb_git::{
    FakeGit, Git, GitCli, GitError, RestorePointName, RestorePoints, RestoreRepo, RunBoundary,
    Worktree,
};
use tempfile::TempDir;
use uuid::Uuid;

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

fn write(root: &Path, file: &str, text: &str) -> Setup<()> {
    let path = root.join(file);
    fs::create_dir_all(path.parent().ok_or("no parent")?)?;
    fs::write(path, text)?;
    Ok(())
}

fn commit(dir: &Path, file: &str, text: &str) -> Setup<()> {
    write(dir, file, text)?;
    git(dir, &["add", "--", file])?;
    git(dir, &["commit", "-q", "-m", file])?;
    Ok(())
}

/// A repo that ignores build output, and a worktree of it on `pb/one`.
struct Setting {
    _tmp: TempDir,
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
        commit(
            &repo,
            ".gitignore",
            "target/\nnode_modules/\n*.log\n.work/\n",
        )?;
        commit(&repo, "same.txt", "same\n")?;
        commit(&repo, "changed.txt", "first\n")?;
        let at = root.join("wt");
        GitCli.create_worktree(&repo, &one(), &at)?;
        Ok(Self {
            _tmp: tmp,
            repo,
            at,
        })
    }

    fn set_aside(&self, kept: &[&str]) -> Result<Option<PathBuf>, GitError> {
        let kept: Vec<PathBuf> = kept.iter().map(PathBuf::from).collect();
        GitCli.set_aside_worktree(&self.repo, &self.at, &one(), false, &kept)
    }

    fn take(&self, branch: &str) -> Result<Worktree, GitError> {
        GitCli.take_worktree(&self.repo, &Branch::new(branch), &self.at, false)
    }

    fn exists(&self, file: &str) -> bool {
        self.at.join(file).exists()
    }

    fn head(&self) -> Setup<String> {
        git(&self.at, &["rev-parse", "--abbrev-ref", "HEAD"])
    }

    fn hook(&self, body: &str) -> Setup<PathBuf> {
        let hook = self.repo.join(".git/hooks/post-checkout");
        write(&self.repo, ".git/hooks/post-checkout", body)?;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
        Ok(hook)
    }

    /// The state a take for `branch` leaves when it is killed right after its claim.
    fn cut_take_short(&self, branch: &str) -> Setup<()> {
        let base = git(&self.repo, &["rev-parse", "HEAD"])?;
        fs::remove_file(self.admin_file("patchbay-set-aside")?)?;
        fs::write(
            self.admin_file("patchbay-taking")?,
            format!("{branch}\n{base}\n"),
        )?;
        Ok(())
    }

    fn admin_file(&self, name: &str) -> Setup<PathBuf> {
        let dir = git(&self.at, &["rev-parse", "--absolute-git-dir"])?;
        Ok(PathBuf::from(dir).join(name))
    }
}

fn one() -> Branch {
    Branch::new("pb/one")
}

#[test]
fn a_set_aside_worktree_keeps_only_the_named_paths() {
    let s = Setting::new().unwrap();
    for file in [
        "target/debug/app",
        "web/node_modules/dep",
        "node_modules/dep",
        "run.log",
        ".work/plan.md",
        ".patchbay/handoffs/01.md",
    ] {
        write(&s.at, file, "x").unwrap();
    }

    s.set_aside(&["target", "web/node_modules/"]).unwrap();

    assert!(s.exists("target/debug/app"));
    assert!(s.exists("web/node_modules/dep"));
    assert!(!s.exists("node_modules"));
    assert!(!s.exists("run.log"));
    assert!(!s.exists(".work"));
    assert!(!s.exists(".patchbay"));
    assert_eq!(s.head().unwrap(), "HEAD");
    assert!(!GitCli.branch_exists(&s.repo, &one()).unwrap());
}

#[test]
fn a_nested_folder_with_a_kept_name_is_removed() {
    let s = Setting::new().unwrap();
    write(&s.at, "target/root", "x").unwrap();
    write(&s.at, "crates/x/target/nested", "x").unwrap();

    s.set_aside(&["target"]).unwrap();

    assert!(s.exists("target/root"));
    assert!(!s.exists("crates"));
}

#[test]
fn a_kept_path_outside_the_worktree_is_refused() {
    let s = Setting::new().unwrap();
    write(&s.at, "run.log", "x").unwrap();

    for kept in [
        "/tmp",
        "..",
        "target/../..",
        "",
        ".",
        ".git",
        ".patchbay",
        ".work",
        ".Git",
        "a/.work",
    ] {
        let err = s.set_aside(&["target", kept]).unwrap_err();
        assert!(matches!(err, GitError::KeptPath { .. }), "{kept}: {err:?}");
    }

    assert!(s.exists("run.log"));
    assert_eq!(s.head().unwrap(), "pb/one");
}

#[test]
fn taking_a_worktree_leaves_unchanged_files_untouched() {
    let s = Setting::new().unwrap();
    s.set_aside(&["target"]).unwrap();
    commit(&s.repo, "changed.txt", "second\n").unwrap();
    let old = SystemTime::now() - Duration::from_secs(3600);
    for file in ["same.txt", "changed.txt"] {
        let file = fs::File::options()
            .write(true)
            .open(s.at.join(file))
            .unwrap();
        file.set_modified(old).unwrap();
    }
    let modified = |file: &str| fs::metadata(s.at.join(file)).unwrap().modified().unwrap();
    let before = modified("same.txt");

    let taken = s.take("pb/two").unwrap();

    assert_eq!(modified("same.txt"), before);
    assert!(modified("changed.txt") > before);
    assert_eq!(s.head().unwrap(), "pb/two");
    assert_eq!(
        taken.base.as_str(),
        git(&s.repo, &["rev-parse", "HEAD"]).unwrap()
    );
    assert_eq!(taken.path, s.at);
}

#[test]
fn a_worktree_with_unfinished_work_is_not_set_aside() {
    let work: [fn(&Setting) -> Setup<()>; 3] = [
        |s| write(&s.at, "same.txt", "edited\n"),
        |s| write(&s.at, "new.txt", "x"),
        |s| {
            let at = s.at.to_str().ok_or("path")?;
            git(&s.repo, &["worktree", "lock", at]).map(drop)
        },
    ];
    for make in work {
        let s = Setting::new().unwrap();
        make(&s).unwrap();
        write(&s.at, "run.log", "x").unwrap();

        let err = s.set_aside(&[]).unwrap_err();

        assert!(matches!(err, GitError::Unfinished { .. }), "{err:?}");
        assert!(s.exists("run.log"));
        assert_eq!(s.head().unwrap(), "pb/one");
    }
}

#[test]
fn a_folder_that_is_not_set_aside_is_never_taken() {
    let s = Setting::new().unwrap();
    let refused = |err: GitError| {
        assert!(matches!(err, GitError::NotSetAside { .. }), "{err:?}");
    };

    // In use, then detached by hand, then changed after being set aside.
    refused(s.take("pb/two").unwrap_err());
    git(&s.at, &["checkout", "-q", "--detach"]).unwrap();
    refused(s.take("pb/two").unwrap_err());
    s.set_aside(&[]).unwrap();
    write(&s.at, "new.txt", "x").unwrap();
    refused(s.take("pb/two").unwrap_err());
    // The main checkout.
    let main = GitCli
        .take_worktree(&s.repo, &Branch::new("pb/two"), &s.repo, false)
        .unwrap_err();
    refused(main);

    assert!(s.exists("new.txt"));
    assert!(
        !GitCli
            .branch_exists(&s.repo, &Branch::new("pb/two"))
            .unwrap()
    );
}

#[test]
fn setting_aside_twice_is_fine() {
    let s = Setting::new().unwrap();
    write(&s.at, "target/app", "x").unwrap();
    commit(&s.at, "work.txt", "unmerged\n").unwrap();

    s.set_aside(&["target"]).unwrap();
    s.set_aside(&["target"]).unwrap();

    assert!(s.exists("target/app"));
    assert_eq!(s.head().unwrap(), "HEAD");
}

#[test]
fn the_main_checkout_is_never_set_aside() {
    let s = Setting::new().unwrap();
    write(&s.repo, "run.log", "x").unwrap();

    let err = GitCli
        .set_aside_worktree(&s.repo, &s.repo, &Branch::new("main"), true, &[])
        .unwrap_err();

    assert!(matches!(err, GitError::NotTheWorktree { .. }), "{err:?}");
    assert!(s.repo.join("run.log").exists());
}

#[test]
fn a_worktree_on_another_branch_is_not_set_aside() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();
    s.take("pb/two").unwrap();

    let err = s.set_aside(&[]).unwrap_err();

    assert!(matches!(err, GitError::NotTheWorktree { .. }), "{err:?}");
    assert_eq!(s.head().unwrap(), "pb/two");
}

#[test]
fn a_kept_branch_stays() {
    let s = Setting::new().unwrap();

    GitCli
        .set_aside_worktree(&s.repo, &s.at, &one(), true, &[])
        .unwrap();

    assert!(GitCli.branch_exists(&s.repo, &one()).unwrap());
    assert_eq!(s.head().unwrap(), "HEAD");
}

#[test]
fn changes_hidden_by_index_marks_are_dropped() {
    let s = Setting::new().unwrap();
    git(&s.at, &["update-index", "--skip-worktree", "same.txt"]).unwrap();
    git(
        &s.at,
        &["update-index", "--assume-unchanged", "changed.txt"],
    )
    .unwrap();
    write(&s.at, "same.txt", "hidden\n").unwrap();
    write(&s.at, "changed.txt", "hidden\n").unwrap();

    s.set_aside(&[]).unwrap();

    assert_eq!(fs::read_to_string(s.at.join("same.txt")).unwrap(), "same\n");
    assert_eq!(
        fs::read_to_string(s.at.join("changed.txt")).unwrap(),
        "first\n"
    );
    let marks = git(&s.at, &["ls-files", "-v"]).unwrap();
    assert!(marks.lines().all(|line| line.starts_with("H ")), "{marks}");
}

#[test]
fn taking_for_an_existing_branch_gives_its_tip() {
    let s = Setting::new().unwrap();
    git(&s.repo, &["checkout", "-q", "-b", "feature"]).unwrap();
    commit(&s.repo, "feature.txt", "f\n").unwrap();
    let tip = git(&s.repo, &["rev-parse", "HEAD"]).unwrap();
    git(&s.repo, &["checkout", "-q", "main"]).unwrap();
    s.set_aside(&[]).unwrap();

    let taken = GitCli
        .take_worktree(&s.repo, &Branch::new("feature"), &s.at, true)
        .unwrap();

    assert_eq!(taken.base.as_str(), tip);
    assert_eq!(s.head().unwrap(), "feature");
    assert!(s.exists("feature.txt"));
}

#[test]
fn taking_for_a_branch_that_exists_is_refused() {
    let s = Setting::new().unwrap();
    git(&s.repo, &["branch", "pb/two"]).unwrap();
    s.set_aside(&[]).unwrap();

    let err = s.take("pb/two").unwrap_err();

    assert!(matches!(err, GitError::BranchExists { .. }), "{err:?}");
    s.take("pb/three").unwrap();
}

#[test]
fn taking_twice_gives_the_same_worktree() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();

    let first = s.take("pb/two").unwrap();
    write(&s.at, "new.txt", "work").unwrap();
    let again = s.take("pb/two").unwrap();

    assert_eq!(first, again);
    assert!(s.exists("new.txt"));
}

#[test]
fn a_failing_checkout_hook_leaves_the_worktree_set_aside() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();
    let hook = s.repo.join(".git/hooks/post-checkout");
    write(&s.repo, ".git/hooks/post-checkout", "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();

    s.take("pb/two").unwrap_err();

    assert!(
        !GitCli
            .branch_exists(&s.repo, &Branch::new("pb/two"))
            .unwrap()
    );
    fs::remove_file(hook).unwrap();
    s.take("pb/two").unwrap();
}

#[test]
fn setting_aside_cut_short_is_finished() {
    let s = Setting::new().unwrap();
    // Stopped after the marks were cleared and before the files were reset.
    git(&s.at, &["checkout", "-q", "--detach"]).unwrap();
    fs::write(s.admin_file("patchbay-setting-aside").unwrap(), "").unwrap();
    write(&s.at, "same.txt", "was hidden\n").unwrap();

    s.set_aside(&[]).unwrap();

    assert_eq!(fs::read_to_string(s.at.join("same.txt")).unwrap(), "same\n");
    s.take("pb/two").unwrap();
}

#[test]
fn taking_cut_short_is_finished() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();
    commit(&s.repo, "changed.txt", "second\n").unwrap();
    let base = git(&s.repo, &["rev-parse", "HEAD"]).unwrap();
    // Stopped after the branch was made and HEAD moved, before the files were written.
    git(&s.repo, &["branch", "pb/two"]).unwrap();
    let aside = s.admin_file("patchbay-set-aside").unwrap();
    fs::remove_file(aside).unwrap();
    let taking = s.admin_file("patchbay-taking").unwrap();
    fs::write(taking, format!("pb/two\n{base}\n")).unwrap();
    git(&s.at, &["symbolic-ref", "HEAD", "refs/heads/pb/two"]).unwrap();

    let taken = s.take("pb/two").unwrap();

    assert_eq!(taken.base.as_str(), base);
    assert_eq!(git(&s.at, &["status", "--porcelain"]).unwrap(), "");
}

#[test]
fn the_fake_takes_only_what_it_set_aside() {
    let fake = FakeGit::new();
    let (repo, at) = (Path::new("/repo"), Path::new("/wt"));
    fake.create_worktree(repo, &one(), at).unwrap();
    let two = Branch::new("pb/two");

    let early = fake.take_worktree(repo, &two, at, false).unwrap_err();
    fake.set_aside_worktree(repo, at, &one(), false, &[])
        .unwrap();
    fake.set_aside_worktree(repo, at, &one(), false, &[])
        .unwrap();
    let taken = fake.take_worktree(repo, &two, at, false).unwrap();
    let again = fake.take_worktree(repo, &two, at, false).unwrap();

    assert!(matches!(early, GitError::NotSetAside { .. }), "{early:?}");
    assert_eq!(taken, again);
    assert!(!fake.branch_exists(repo, &one()).unwrap());
}

/// Makes setting `s` aside fail while it removes ignored files; gives the folder to
/// make writable again.
fn fail_while_cleaning(s: &Setting) -> Setup<PathBuf> {
    write(&s.at, "node_modules/stuck/f", "x")?;
    let stuck = s.at.join("node_modules/stuck");
    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o555))?;
    let failed = s.set_aside(&[]);
    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o755))?;
    assert!(matches!(failed, Err(GitError::Failed { .. })), "{failed:?}");
    Ok(stuck)
}

#[test]
fn edits_made_after_setting_aside_failed_are_refused() {
    for (file, text) in [("same.txt", "mine\n"), ("new.txt", "mine\n")] {
        let s = Setting::new().unwrap();
        fail_while_cleaning(&s).unwrap();
        write(&s.at, file, text).unwrap();

        let err = s.set_aside(&[]).unwrap_err();

        assert!(matches!(err, GitError::Unfinished { .. }), "{err:?}");
        assert_eq!(fs::read_to_string(s.at.join(file)).unwrap(), text);
    }
}

#[test]
fn setting_aside_that_failed_is_finished_by_a_repeat() {
    let s = Setting::new().unwrap();
    fail_while_cleaning(&s).unwrap();

    s.set_aside(&[]).unwrap();

    assert!(!s.exists("node_modules"));
    s.take("pb/two").unwrap();
}

#[test]
fn a_half_removed_folder_that_ignored_itself_is_finished() {
    let s = Setting::new().unwrap();
    // Like a Python venv: its own `.gitignore` is what ignores it.
    write(&s.at, "venv/.gitignore", "*\n").unwrap();
    write(&s.at, "venv/lib/f", "x").unwrap();
    let lib = s.at.join("venv/lib");
    fs::set_permissions(&lib, fs::Permissions::from_mode(0o555)).unwrap();
    s.set_aside(&[]).unwrap_err();
    fs::set_permissions(&lib, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!s.exists("venv/.gitignore"));

    s.set_aside(&[]).unwrap();

    assert!(!s.exists("venv"));
}

#[test]
fn edits_made_after_a_locked_index_stopped_setting_aside_are_refused() {
    let s = Setting::new().unwrap();
    let lock = s.admin_file("index.lock").unwrap();
    fs::write(&lock, "").unwrap();
    s.set_aside(&[]).unwrap_err();
    assert!(lock.exists());
    fs::remove_file(&lock).unwrap();
    write(&s.at, "same.txt", "mine\n").unwrap();

    let err = s.set_aside(&[]).unwrap_err();

    assert!(matches!(err, GitError::Unfinished { .. }), "{err:?}");
    assert_eq!(fs::read_to_string(s.at.join("same.txt")).unwrap(), "mine\n");
}

#[test]
fn a_head_lock_left_by_a_killed_git_does_not_stop_a_repeat() {
    let s = Setting::new().unwrap();
    git(&s.at, &["checkout", "-q", "--detach"]).unwrap();
    fs::write(s.admin_file("patchbay-setting-aside").unwrap(), "").unwrap();
    fs::write(s.admin_file("HEAD.lock").unwrap(), "").unwrap();
    s.set_aside(&[]).unwrap();

    s.cut_take_short("pb/two").unwrap();
    fs::write(s.admin_file("HEAD.lock").unwrap(), "").unwrap();
    s.take("pb/two").unwrap();

    assert_eq!(s.head().unwrap(), "pb/two");
}

#[test]
fn only_one_of_two_takes_gets_the_worktree() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();
    for round in 0..15 {
        let barrier = Barrier::new(2);
        let names = [format!("pb/a{round}"), format!("pb/b{round}")];
        let results = std::thread::scope(|scope| {
            let (s, barrier) = (&s, &barrier);
            let takes = names.each_ref().map(|name| {
                scope.spawn(move || {
                    barrier.wait();
                    s.take(name)
                })
            });
            takes.map(|take| take.join().unwrap())
        });

        let winner = results.iter().position(Result::is_ok).unwrap();
        let lost = results[1 - winner].as_ref().unwrap_err();
        assert!(matches!(lost, GitError::NotSetAside { .. }), "{lost:?}");
        assert_eq!(s.head().unwrap(), names[winner]);
        let other = Branch::new(&names[1 - winner]);
        assert!(!GitCli.branch_exists(&s.repo, &other).unwrap());
        let won = Branch::new(&names[winner]);
        GitCli
            .set_aside_worktree(&s.repo, &s.at, &won, false, &[])
            .unwrap();
    }
}

#[test]
fn a_claim_that_came_too_late_does_not_reach_the_winner() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();
    s.take("pb/two").unwrap();
    write(&s.at, "new.txt", "work").unwrap();
    // The loser was killed before it could withdraw its claim.
    let base = git(&s.repo, &["rev-parse", "HEAD"]).unwrap();
    let taking = s.admin_file("patchbay-taking").unwrap();
    fs::write(taking, format!("pb/three\n{base}\n")).unwrap();

    let err = s.take("pb/three").unwrap_err();

    assert!(matches!(err, GitError::NotSetAside { .. }), "{err:?}");
    assert!(s.exists("new.txt"));
    assert_eq!(s.head().unwrap(), "pb/two");
    fs::remove_file(s.at.join("new.txt")).unwrap();
    GitCli
        .set_aside_worktree(&s.repo, &s.at, &Branch::new("pb/two"), false, &[])
        .unwrap();
    s.take("pb/three").unwrap();
}

#[test]
fn a_claim_killed_before_it_began_drops_no_edits() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();
    let base = git(&s.repo, &["rev-parse", "HEAD"]).unwrap();
    let taking = s.admin_file("patchbay-taking").unwrap();
    fs::write(taking, format!("pb/two\n{base}\n")).unwrap();
    write(&s.at, "same.txt", "mine\n").unwrap();

    let err = s.take("pb/two").unwrap_err();

    assert!(matches!(err, GitError::NotSetAside { .. }), "{err:?}");
    assert_eq!(fs::read_to_string(s.at.join("same.txt")).unwrap(), "mine\n");
    git(&s.at, &["checkout", "-q", "--", "same.txt"]).unwrap();
    s.take("pb/two").unwrap();
}

/// Writes `setup.log` only for a new worktree, as git tells a hook by an all-zero old commit.
const SETS_UP_NEW_WORKTREES: &str =
    "#!/bin/sh\ncase $1 in *[!0]*) ;; *) echo \"$2 $3\" > setup.log ;; esac\n";

#[test]
fn a_hook_that_sets_up_new_worktrees_runs_on_a_take() {
    let s = Setting::new().unwrap();
    s.hook(SETS_UP_NEW_WORKTREES).unwrap();
    s.set_aside(&[]).unwrap();

    let taken = s.take("pb/two").unwrap();

    let said = fs::read_to_string(s.at.join("setup.log")).unwrap();
    assert_eq!(said, format!("{} 1\n", taken.base.as_str()));
}

#[test]
fn a_hook_that_sets_up_new_worktrees_runs_when_a_take_is_finished() {
    let s = Setting::new().unwrap();
    s.hook(SETS_UP_NEW_WORKTREES).unwrap();
    s.set_aside(&[]).unwrap();
    s.cut_take_short("pb/two").unwrap();

    s.take("pb/two").unwrap();

    assert!(s.exists("setup.log"));
}

#[test]
fn files_a_hook_makes_stay_and_those_of_a_failed_one_go() {
    let s = Setting::new().unwrap();
    write(&s.at, "target/app", "x").unwrap();
    s.set_aside(&["target"]).unwrap();
    s.hook("#!/bin/sh\necho x > made.txt\necho x > made.log\nexit 1\n")
        .unwrap();
    s.take("pb/two").unwrap_err();
    assert!(!s.exists("made.txt"));
    assert!(!s.exists("made.log"));
    assert!(s.exists("target/app"));

    s.hook("#!/bin/sh\necho x > made.txt\n").unwrap();
    s.take("pb/two").unwrap();

    assert!(s.exists("made.txt"));
    assert!(s.exists("target/app"));
}

#[test]
fn a_take_ends_a_set_aside_that_was_cut_short_before_it_began() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();
    // A repeat killed before it dropped anything.
    fs::write(s.admin_file("patchbay-setting-aside").unwrap(), "").unwrap();

    s.take("pb/two").unwrap();
    git(&s.at, &["checkout", "-q", "--detach"]).unwrap();
    write(&s.at, "same.txt", "mine\n").unwrap();

    let err = GitCli
        .set_aside_worktree(&s.repo, &s.at, &Branch::new("pb/two"), false, &[])
        .unwrap_err();
    assert!(matches!(err, GitError::Unfinished { .. }), "{err:?}");
    assert_eq!(fs::read_to_string(s.at.join("same.txt")).unwrap(), "mine\n");
}

#[test]
fn a_repeat_keeps_a_branch_made_since() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();
    git(&s.repo, &["branch", "pb/one"]).unwrap();

    s.set_aside(&[]).unwrap();

    assert!(GitCli.branch_exists(&s.repo, &one()).unwrap());
}

#[test]
fn a_sparse_repo_gives_a_taken_worktree_its_own_sparse_checkout() {
    let s = Setting::new().unwrap();
    commit(&s.repo, "in/f", "x").unwrap();
    commit(&s.repo, "out/f", "x").unwrap();
    // The finished patch asked for another part of the repo than the repo has now.
    git(&s.at, &["merge", "-q", "main"]).unwrap();
    git(&s.at, &["sparse-checkout", "set", "out"]).unwrap();
    git(&s.repo, &["sparse-checkout", "set", "in"]).unwrap();
    s.set_aside(&[]).unwrap();

    s.take("pb/two").unwrap();

    let fresh = s.repo.with_file_name("fresh");
    GitCli
        .create_worktree(&s.repo, &Branch::new("pb/fresh"), &fresh)
        .unwrap();
    for (file, there) in [("in/f", true), ("out/f", false), ("same.txt", true)] {
        assert_eq!(fresh.join(file).exists(), there, "fresh {file}");
        assert_eq!(s.exists(file), there, "{file}");
    }
    assert_eq!(git(&s.at, &["status", "--porcelain"]).unwrap(), "");
}

#[test]
fn the_finished_patchs_own_git_config_does_not_reach_the_next_branch() {
    let s = Setting::new().unwrap();
    git(&s.repo, &["config", "extensions.worktreeConfig", "true"]).unwrap();
    git(&s.repo, &["config", "--worktree", "patchbay.repo", "yes"]).unwrap();
    git(&s.at, &["config", "--worktree", "core.hooksPath", "/nope"]).unwrap();
    s.set_aside(&[]).unwrap();

    s.take("pb/two").unwrap();

    assert!(git(&s.at, &["config", "core.hooksPath"]).is_err());
    assert_eq!(git(&s.at, &["config", "patchbay.repo"]).unwrap(), "yes");
}

#[test]
fn finishing_a_take_gives_the_tip_the_branch_has_now() {
    let s = Setting::new().unwrap();
    git(&s.repo, &["branch", "feature"]).unwrap();
    s.set_aside(&[]).unwrap();
    s.cut_take_short("feature").unwrap();
    git(&s.repo, &["checkout", "-q", "feature"]).unwrap();
    commit(&s.repo, "feature.txt", "f").unwrap();
    git(&s.repo, &["checkout", "-q", "main"]).unwrap();

    let taken = GitCli
        .take_worktree(&s.repo, &Branch::new("feature"), &s.at, true)
        .unwrap();

    let tip = git(&s.repo, &["rev-parse", "feature"]).unwrap();
    assert_eq!(taken.base.as_str(), tip);
}

#[test]
fn a_repeat_removes_the_claim_its_first_call_was_killed_before_removing() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();
    // It undid a cut-short take for its branch, and was killed before its last step.
    let base = git(&s.repo, &["rev-parse", "HEAD"]).unwrap();
    let taking = s.admin_file("patchbay-taking").unwrap();
    fs::write(&taking, format!("pb/one\n{base}\n")).unwrap();

    s.set_aside(&[]).unwrap();

    assert!(!taking.exists());
    s.take("pb/two").unwrap();
}

#[test]
fn a_repeat_refuses_a_worktree_another_branch_has_claimed() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();
    let base = git(&s.repo, &["rev-parse", "HEAD"]).unwrap();
    let taking = s.admin_file("patchbay-taking").unwrap();
    fs::write(&taking, format!("pb/two\n{base}\n")).unwrap();

    let err = s.set_aside(&[]).unwrap_err();

    assert!(matches!(err, GitError::NotTheWorktree { .. }), "{err:?}");
    assert!(taking.exists());
    s.take("pb/two").unwrap();
}

#[test]
fn a_repeat_leaves_what_the_first_call_kept() {
    let s = Setting::new().unwrap();
    write(&s.at, "target/app", "x").unwrap();
    s.set_aside(&["target"]).unwrap();

    s.set_aside(&[]).unwrap();

    assert!(s.exists("target/app"));
}

/// The files a restore point of `workdir` holds.
fn restore_point(s: &Setting, workdir: &Path) -> Setup<String> {
    let points = RestoreRepo::open(workdir, &s.repo.with_file_name("private"))?;
    let point = points.take(&RestorePointName {
        patch: PatchId::from_uuid(Uuid::from_u128(1)),
        run: "p1/impl#1".parse::<RunKey>()?,
        at: RunBoundary::Start,
    })?;
    git(&s.repo, &["ls-tree", "-r", point.as_str()])
}

#[test]
fn restore_points_after_a_take_start_from_the_new_branch() {
    for (folder, killed) in [("", false), ("sub", false), ("", true)] {
        let s = Setting::new().unwrap();
        commit(&s.repo, "sub/f", "x").unwrap();
        git(&s.at, &["merge", "-q", "main"]).unwrap();
        restore_point(&s, &s.at.join(folder)).unwrap();
        let index = fs::read_dir(s.admin_file("").unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .find(|name| name.starts_with("patchbay-index"))
            .unwrap();
        if killed {
            // The finished patch's last restore point, half way.
            fs::write(s.admin_file(&format!("{index}.lock")).unwrap(), "").unwrap();
        }
        s.set_aside(&[]).unwrap();
        // Tracked, though `.gitignore` matches it.
        git(&s.repo, &["checkout", "-q", "main"]).unwrap();
        write(&s.repo, "sub/tracked.log", "x").unwrap();
        git(&s.repo, &["add", "-f", "sub/tracked.log"]).unwrap();
        git(&s.repo, &["commit", "-q", "-m", "log"]).unwrap();

        s.take("pb/two").unwrap();

        let fresh = s.repo.with_file_name("fresh");
        GitCli
            .create_worktree(&s.repo, &Branch::new("pb/fresh"), &fresh)
            .unwrap();
        let new = restore_point(&s, &fresh.join(folder)).unwrap();
        assert!(new.contains("tracked.log"), "{new}");
        assert_eq!(restore_point(&s, &s.at.join(folder)).unwrap(), new);
    }
}

const CRLF: &str = "same.txt text eol=crlf\n";

#[test]
fn new_gitattributes_reach_a_take_that_was_cut_short() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();
    commit(&s.repo, ".gitattributes", CRLF).unwrap();
    s.cut_take_short("pb/two").unwrap();
    git(&s.repo, &["branch", "pb/two"]).unwrap();
    git(&s.at, &["symbolic-ref", "HEAD", "refs/heads/pb/two"]).unwrap();

    s.take("pb/two").unwrap();

    let text = fs::read_to_string(s.at.join("same.txt")).unwrap();
    assert_eq!(text, "same\r\n");
}

#[test]
fn the_gitattributes_of_a_failed_take_do_not_stay() {
    let s = Setting::new().unwrap();
    s.set_aside(&[]).unwrap();
    commit(&s.repo, ".gitattributes", CRLF).unwrap();
    let hook = s.hook("#!/bin/sh\nexit 1\n").unwrap();
    s.take("pb/two").unwrap_err();
    fs::remove_file(hook).unwrap();
    git(&s.repo, &["rm", "-q", ".gitattributes"]).unwrap();
    git(&s.repo, &["commit", "-q", "-m", "no attributes"]).unwrap();

    s.take("pb/two").unwrap();

    assert_eq!(fs::read_to_string(s.at.join("same.txt")).unwrap(), "same\n");
}

#[test]
fn a_tracked_file_the_new_branch_lacks_goes_also_when_the_gitattributes_changed() {
    let s = Setting::new().unwrap();
    // Ignored, so once untracked only its being tracked before tells it apart.
    write(&s.at, "target/old", "x").unwrap();
    git(&s.at, &["add", "-f", "target/old"]).unwrap();
    git(&s.at, &["commit", "-q", "-m", "old"]).unwrap();
    s.set_aside(&["target"]).unwrap();
    commit(&s.repo, ".gitattributes", CRLF).unwrap();

    s.take("pb/two").unwrap();

    assert!(!s.exists("target/old"));
}
