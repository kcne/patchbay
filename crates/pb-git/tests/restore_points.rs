//! `ShadowRepo` restore points against real temp folders and repos (#143).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use pb_core::Branch;
use pb_git::{FileStat, Git, GitCli, GitError, RestorePoint, RestorePoints, ShadowRepo};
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

/// Runs git against the shadow repo's object store, for reading what a restore point holds.
fn shadow_git(shadow: &Path, args: &[&str]) -> Setup<String> {
    let out = Command::new("git")
        .env("GIT_DIR", shadow)
        .args(args)
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {args:?}: {stderr}").into());
    }
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

/// The paths in a restore point's tree, sorted.
fn tree_paths(shadow: &Path, point: &RestorePoint) -> Setup<Vec<String>> {
    let listed = shadow_git(
        shadow,
        &["ls-tree", "-r", "--name-only", point.tree.as_str()],
    )?;
    Ok(listed.lines().map(str::to_owned).collect())
}

/// A canonical temp dir (macOS temp dirs sit behind the `/var` → `/private/var` symlink).
fn temp() -> Setup<(TempDir, PathBuf)> {
    let tmp = TempDir::new()?;
    let root = tmp.path().canonicalize()?;
    Ok((tmp, root))
}

/// A plain folder with files, inside no repo.
fn plain_workdir(root: &Path) -> Setup<PathBuf> {
    let workdir = root.join("work");
    fs::create_dir_all(workdir.join("src"))?;
    fs::write(workdir.join("README.md"), "hello\n")?;
    fs::write(workdir.join("src/main.rs"), "fn main() {}\n")?;
    Ok(workdir)
}

/// `root/repo` with one commit of `README.md` and `src/lib.rs`, and a worktree of it at
/// `root/wt`, made the way the daemon makes one. Returns `(repo, worktree)`.
fn repo_and_worktree(root: &Path) -> Setup<(PathBuf, PathBuf)> {
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("src"))?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    fs::write(repo.join("README.md"), "hello\n")?;
    fs::write(repo.join("src/lib.rs"), "pub fn a() {}\n")?;
    git(&repo, &["add", "-A"])?;
    git(&repo, &["commit", "-q", "-m", "first"])?;
    let wt = root.join("wt");
    GitCli.create_worktree(&repo, &Branch::new("pb/x"), &wt)?;
    Ok((repo, wt))
}

/// The loose object file of `sha` under `objects`.
fn loose(objects: &Path, sha: &str) -> PathBuf {
    objects.join(&sha[..2]).join(&sha[2..])
}

/// Everything the user can see of a repo's state, as text.
fn user_repo_state(repo: &Path, wt: &Path) -> Setup<Vec<Vec<u8>>> {
    let mut state = Vec::new();
    for dir in [repo, wt] {
        state.push(git(dir, &["rev-parse", "HEAD"])?.into_bytes());
        state.push(git(dir, &["write-tree"])?.into_bytes());
        state.push(git(dir, &["for-each-ref"])?.into_bytes());
        state.push(git(dir, &["--no-optional-locks", "status", "--porcelain"])?.into_bytes());
    }
    state.push(fs::read(repo.join(".git/index"))?);
    let wt_git_dir = PathBuf::from(git(wt, &["rev-parse", "--absolute-git-dir"])?);
    state.push(fs::read(wt_git_dir.join("index"))?);
    Ok(state)
}

#[test]
fn snapshot_never_touches_user_repo() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    for dir in [&repo, &wt] {
        fs::write(dir.join("staged.txt"), "staged\n").unwrap();
        git(dir, &["add", "staged.txt"]).unwrap();
        fs::write(dir.join("README.md"), "unstaged\n").unwrap();
    }
    let before = user_repo_state(&repo, &wt).unwrap();
    let shadow = ShadowRepo::init(
        &root.join("shadow.git"),
        &wt,
        Some(&repo.join(".git/objects")),
    )
    .unwrap();

    shadow.snapshot().unwrap();
    fs::write(wt.join("new.txt"), "new\n").unwrap();
    fs::write(wt.join("src/lib.rs"), "pub fn b() {}\n").unwrap();
    shadow.snapshot().unwrap();
    fs::remove_file(wt.join("new.txt")).unwrap();
    fs::write(wt.join("src/lib.rs"), "pub fn a() {}\n").unwrap();

    assert_eq!(user_repo_state(&repo, &wt).unwrap(), before);
}

#[test]
fn snapshot_works_without_a_repo() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow_dir = root.join("patches/p1/shadow.git");

    let shadow = ShadowRepo::init(&shadow_dir, &workdir, None).unwrap();
    let point = shadow.snapshot().unwrap();

    assert_eq!(
        tree_paths(&shadow_dir, &point).unwrap(),
        vec!["README.md", "src/main.rs"]
    );
    assert_eq!(
        shadow_git(&shadow_dir, &["rev-parse", "refs/restore/1"]).unwrap(),
        point.commit.as_str()
    );
}

#[test]
fn identical_tree_reuses_restore_point() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &workdir, None).unwrap();
    let first = shadow.snapshot().unwrap();

    let again = shadow.snapshot().unwrap();

    assert_eq!(again, first);
    assert!(shadow_git(&shadow_dir, &["rev-parse", "--verify", "refs/restore/2"]).is_err());

    fs::write(workdir.join("README.md"), "changed\n").unwrap();
    let changed = shadow.snapshot().unwrap();

    assert_ne!(changed, first);
    assert_eq!(
        shadow_git(&shadow_dir, &["rev-parse", "refs/restore/2"]).unwrap(),
        changed.commit.as_str()
    );
    assert_eq!(
        shadow_git(
            &shadow_dir,
            &["rev-parse", &format!("{}^", changed.commit.as_str())]
        )
        .unwrap(),
        first.commit.as_str()
    );
}

#[test]
fn snapshot_skips_handoffs_ignored_and_large_untracked() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::create_dir_all(workdir.join(".patchbay/handoffs")).unwrap();
    fs::write(workdir.join(".patchbay/handoffs/x.md"), "handoff\n").unwrap();
    fs::write(workdir.join(".gitignore"), "*.log\n").unwrap();
    fs::write(workdir.join("debug.log"), "noise\n").unwrap();
    fs::write(workdir.join("big.bin"), vec![b'x'; 200]).unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &workdir, None)
        .unwrap()
        .with_size_limit(100);

    let point = shadow.snapshot().unwrap();

    assert_eq!(
        tree_paths(&shadow_dir, &point).unwrap(),
        vec![".gitignore", "README.md", "src/main.rs"]
    );
}

#[test]
fn restore_brings_back_files_and_removes_new_ones() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::write(workdir.join(".gitignore"), "*.log\n").unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();
    fs::write(workdir.join("README.md"), "edited\n").unwrap();
    fs::remove_file(workdir.join("src/main.rs")).unwrap();
    fs::create_dir_all(workdir.join("new")).unwrap();
    fs::write(workdir.join("new/file.rs"), "new\n").unwrap();
    fs::write(workdir.join("debug.log"), "noise\n").unwrap();
    fs::create_dir_all(workdir.join(".patchbay/handoffs")).unwrap();
    fs::write(workdir.join(".patchbay/handoffs/x.md"), "handoff\n").unwrap();

    shadow.restore(&a).unwrap();

    assert_eq!(
        fs::read_to_string(workdir.join("README.md")).unwrap(),
        "hello\n"
    );
    assert_eq!(
        fs::read_to_string(workdir.join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert!(!workdir.join("new/file.rs").exists());
    assert_eq!(
        fs::read_to_string(workdir.join("debug.log")).unwrap(),
        "noise\n"
    );
    assert_eq!(
        fs::read_to_string(workdir.join(".patchbay/handoffs/x.md")).unwrap(),
        "handoff\n"
    );
}

#[test]
fn alternates_share_objects_with_user_repo() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let objects = repo.join(".git/objects");
    let shadow_dir = root.join("shadow.git");

    let shadow = ShadowRepo::init(&shadow_dir, &wt, Some(&objects)).unwrap();
    shadow.snapshot().unwrap();

    let alternates = fs::read_to_string(shadow_dir.join("objects/info/alternates")).unwrap();
    assert_eq!(alternates.trim(), objects.to_str().unwrap());
    for file in ["README.md", "src/lib.rs"] {
        let blob = git(&repo, &["rev-parse", &format!("HEAD:{file}")]).unwrap();
        assert!(loose(&objects, &blob).exists());
        assert!(
            !loose(&shadow_dir.join("objects"), &blob).exists(),
            "{file} was stored twice"
        );
    }
}

#[test]
fn restore_returns_a_restore_point_of_the_state_it_replaced() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();
    fs::write(workdir.join("README.md"), "edited\n").unwrap();
    fs::write(workdir.join("added.txt"), "added\n").unwrap();

    let b = shadow.restore(&a).unwrap();
    shadow.restore(&b).unwrap();

    assert_eq!(
        fs::read_to_string(workdir.join("README.md")).unwrap(),
        "edited\n"
    );
    assert_eq!(
        fs::read_to_string(workdir.join("added.txt")).unwrap(),
        "added\n"
    );
}

#[test]
fn restore_leaves_large_untracked_files_alone() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None)
        .unwrap()
        .with_size_limit(100);
    let a = shadow.snapshot().unwrap();
    let big = vec![b'x'; 200];
    fs::write(workdir.join("big.bin"), &big).unwrap();

    shadow.restore(&a).unwrap();

    assert_eq!(fs::read(workdir.join("big.bin")).unwrap(), big);
}

#[test]
fn large_file_tracked_by_user_repo_is_kept() {
    let (_tmp, root) = temp().unwrap();
    let (repo, _) = repo_and_worktree(&root).unwrap();
    fs::write(repo.join("asset.bin"), vec![b'x'; 200]).unwrap();
    git(&repo, &["add", "asset.bin"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "asset"]).unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &repo, Some(&repo.join(".git/objects")))
        .unwrap()
        .with_size_limit(100);

    let point = shadow.snapshot().unwrap();

    assert!(
        tree_paths(&shadow_dir, &point)
            .unwrap()
            .contains(&"asset.bin".to_owned()),
        "{:?}",
        tree_paths(&shadow_dir, &point).unwrap()
    );
}

#[test]
fn restore_with_missing_objects_fails_without_touching_workdir() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let objects = repo.join(".git/objects");
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &wt, Some(&objects)).unwrap();
    let a = shadow.snapshot().unwrap();
    let blob = git(&repo, &["rev-parse", "HEAD:README.md"]).unwrap();
    fs::remove_file(loose(&objects, &blob)).unwrap();
    fs::write(wt.join("README.md"), "edited\n").unwrap();
    fs::write(wt.join("added.txt"), "added\n").unwrap();

    let result = shadow.restore(&a);

    assert!(
        matches!(&result, Err(GitError::RestorePointIncomplete { .. })),
        "{result:?}"
    );
    assert_eq!(
        fs::read_to_string(wt.join("README.md")).unwrap(),
        "edited\n"
    );
    assert_eq!(fs::read_to_string(wt.join("added.txt")).unwrap(), "added\n");
    assert_eq!(
        fs::read_to_string(wt.join("src/lib.rs")).unwrap(),
        "pub fn a() {}\n"
    );
}

#[test]
fn diff_stat_lists_files_with_binary_as_none() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::write(workdir.join("logo.png"), [0u8, 1, 2, 0, 3]).unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();
    fs::write(workdir.join("README.md"), "one\ntwo\nthree\n").unwrap();
    fs::write(workdir.join("logo.png"), [0u8, 9, 9, 0, 9]).unwrap();
    let b = shadow.snapshot().unwrap();

    let stats = shadow.diff_stat(&a, &b).unwrap();

    assert_eq!(
        stats,
        vec![
            FileStat {
                path: PathBuf::from("README.md"),
                added: Some(3),
                removed: Some(1),
            },
            FileStat {
                path: PathBuf::from("logo.png"),
                added: None,
                removed: None,
            },
        ]
    );
}

#[test]
fn qa_snapshot_with_a_nested_repo_without_commits() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::create_dir_all(workdir.join("app/src")).unwrap();
    git(&workdir.join("app"), &["init", "-q"]).unwrap();
    fs::write(workdir.join("app/src/main.rs"), "fn main() {}\n").unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();

    let result = shadow.snapshot();

    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn qa_odd_file_names_round_trip() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let names = [":colon", "*star", "sp ace", "new\nline", "tab\tname", "[x]"];
    for name in names {
        fs::write(workdir.join(name), name).unwrap();
    }
    for name in [":big", "*big", "big\nline"] {
        fs::write(workdir.join(name), vec![b'x'; 200]).unwrap();
    }
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &workdir, None)
        .unwrap()
        .with_size_limit(100);
    let a = shadow.snapshot().unwrap();
    for name in names {
        fs::write(workdir.join(name), "changed").unwrap();
    }
    let b = shadow.snapshot().unwrap();

    let stats = shadow.diff_stat(&a, &b).unwrap();
    shadow.restore(&a).unwrap();

    let mut paths: Vec<PathBuf> = stats.into_iter().map(|s| s.path).collect();
    paths.sort();
    let mut expected: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
    expected.sort();
    assert_eq!(paths, expected);
    for name in names {
        assert_eq!(fs::read_to_string(workdir.join(name)).unwrap(), name);
    }
    for name in [":big", "*big", "big\nline"] {
        assert_eq!(fs::read(workdir.join(name)).unwrap(), vec![b'x'; 200]);
    }
}

#[test]
fn qa_restore_keeps_a_large_untracked_file_that_was_small_in_the_target() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::write(workdir.join("data.db"), "small").unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None)
        .unwrap()
        .with_size_limit(100);
    let a = shadow.snapshot().unwrap();
    let grown = vec![b'x'; 200];
    fs::write(workdir.join("data.db"), &grown).unwrap();

    let b = shadow.restore(&a).unwrap();
    shadow.restore(&b).unwrap();

    assert_eq!(fs::read(workdir.join("data.db")).unwrap(), grown);
}

#[test]
fn qa_large_file_in_a_repo_subfolder_workdir() {
    let (_tmp, root) = temp().unwrap();
    let (repo, _) = repo_and_worktree(&root).unwrap();
    fs::write(repo.join("src/asset.bin"), vec![b'x'; 200]).unwrap();
    git(&repo, &["add", "src/asset.bin"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "asset"]).unwrap();
    fs::write(repo.join("src/big.bin"), vec![b'y'; 200]).unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(
        &shadow_dir,
        &repo.join("src"),
        Some(&repo.join(".git/objects")),
    )
    .unwrap()
    .with_size_limit(100);

    let point = shadow.snapshot().unwrap();

    assert_eq!(
        tree_paths(&shadow_dir, &point).unwrap(),
        vec!["asset.bin", "lib.rs"]
    );
}

#[test]
fn qa_workdir_behind_a_symlink() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(&workdir, &link).unwrap();
    fs::write(workdir.join("big.bin"), vec![b'x'; 200]).unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &link, None)
        .unwrap()
        .with_size_limit(100);

    let a = shadow.snapshot().unwrap();
    fs::write(workdir.join("README.md"), "edited\n").unwrap();
    shadow.restore(&a).unwrap();

    assert_eq!(
        tree_paths(&shadow_dir, &a).unwrap(),
        vec!["README.md", "src/main.rs"]
    );
    assert_eq!(
        fs::read_to_string(workdir.join("README.md")).unwrap(),
        "hello\n"
    );
}

#[test]
fn qa_caller_git_env_does_not_leak_into_shadow() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let before = user_repo_state(&repo, &wt).unwrap();
    let shadow_dir = root.join("shadow.git");
    let workdir = plain_workdir(&root).unwrap();
    // Every test in this binary runs with these: harmless only if the shadow ignores them.
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "qa_child_snapshot", "--include-ignored"])
        .env("QA_SHADOW", &shadow_dir)
        .env("QA_WORKDIR", &workdir)
        .env("GIT_DIR", repo.join(".git"))
        .env("GIT_WORK_TREE", &repo)
        .env("GIT_INDEX_FILE", repo.join(".git/index"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    assert_eq!(user_repo_state(&repo, &wt).unwrap(), before);
    let listed = shadow_git(
        &shadow_dir,
        &["ls-tree", "-r", "--name-only", "refs/restore/1"],
    )
    .unwrap();
    assert_eq!(listed, "README.md\nsrc/main.rs");
}

/// Run by `qa_caller_git_env_does_not_leak_into_shadow` under a caller's `GIT_*` env.
#[test]
#[ignore = "child process of qa_caller_git_env_does_not_leak_into_shadow"]
fn qa_child_snapshot() {
    let (Some(shadow), Some(workdir)) = (
        std::env::var_os("QA_SHADOW"),
        std::env::var_os("QA_WORKDIR"),
    ) else {
        return;
    };
    let shadow = ShadowRepo::init(Path::new(&shadow), Path::new(&workdir), None).unwrap();
    shadow.snapshot().unwrap();
}

#[test]
fn qa_snapshot_after_a_recorded_file_grows_past_the_limit() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::write(workdir.join("data.db"), "small").unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &workdir, None)
        .unwrap()
        .with_size_limit(100);
    shadow.snapshot().unwrap();
    fs::write(workdir.join("data.db"), vec![b'x'; 200]).unwrap();

    let point = shadow.snapshot();

    let point = point.unwrap();
    assert_eq!(
        tree_paths(&shadow_dir, &point).unwrap(),
        vec!["README.md", "src/main.rs"]
    );
}

#[test]
fn qa_restore_swaps_files_and_folders_symlinks_and_modes() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::write(workdir.join("x"), "file\n").unwrap();
    fs::create_dir_all(workdir.join("d")).unwrap();
    fs::write(workdir.join("d/inner"), "inner\n").unwrap();
    symlink("README.md", workdir.join("link")).unwrap();
    fs::write(workdir.join("run.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(workdir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();
    fs::remove_file(workdir.join("x")).unwrap();
    fs::create_dir_all(workdir.join("x")).unwrap();
    fs::write(workdir.join("x/nested"), "nested\n").unwrap();
    fs::remove_dir_all(workdir.join("d")).unwrap();
    fs::write(workdir.join("d"), "now a file\n").unwrap();
    fs::remove_file(workdir.join("link")).unwrap();
    fs::write(workdir.join("link"), "plain\n").unwrap();
    fs::set_permissions(workdir.join("run.sh"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::create_dir_all(workdir.join("deep/er")).unwrap();
    fs::write(workdir.join("deep/er/f"), "f\n").unwrap();

    shadow.restore(&a).unwrap();

    assert_eq!(fs::read_to_string(workdir.join("x")).unwrap(), "file\n");
    assert_eq!(
        fs::read_to_string(workdir.join("d/inner")).unwrap(),
        "inner\n"
    );
    assert_eq!(
        fs::read_link(workdir.join("link")).unwrap(),
        PathBuf::from("README.md")
    );
    let mode = fs::metadata(workdir.join("run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111);
    assert!(!workdir.join("deep").exists(), "empty folders stay behind");
}

#[test]
fn qa_restore_to_the_current_point_changes_nothing() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();

    let replaced = shadow.restore(&a).unwrap();

    assert_eq!(replaced, a);
    assert!(shadow_git(&shadow_dir, &["rev-parse", "--verify", "refs/restore/2"]).is_err());
    assert_eq!(
        fs::read_to_string(workdir.join("README.md")).unwrap(),
        "hello\n"
    );
}

#[test]
fn qa_back_to_an_older_tree_is_a_new_point_and_reopen_keeps_counting() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();
    fs::write(workdir.join("README.md"), "b\n").unwrap();
    let b = shadow.snapshot().unwrap();
    fs::write(workdir.join("README.md"), "hello\n").unwrap();

    let reopened = ShadowRepo::init(&shadow_dir, &workdir, None).unwrap();
    let again = reopened.snapshot().unwrap();

    assert_eq!(again.tree, a.tree);
    assert_ne!(again.commit, a.commit);
    assert_eq!(
        shadow_git(&shadow_dir, &["rev-parse", "refs/restore/3"]).unwrap(),
        again.commit.as_str()
    );
    assert_eq!(
        shadow_git(
            &shadow_dir,
            &["rev-parse", &format!("{}^", again.commit.as_str())]
        )
        .unwrap(),
        b.commit.as_str()
    );
    let exclude = fs::read_to_string(shadow_dir.join("info/exclude")).unwrap();
    assert_eq!(exclude.matches(".patchbay/handoffs/").count(), 1);
    // Ten and beyond sort after nine, not after one.
    for n in 0..8 {
        fs::write(workdir.join("README.md"), format!("{n}\n")).unwrap();
        reopened.snapshot().unwrap();
    }
    let latest = reopened.snapshot().unwrap();
    assert_eq!(
        shadow_git(&shadow_dir, &["rev-parse", "refs/restore/11"]).unwrap(),
        latest.commit.as_str()
    );
}

#[test]
fn qa_empty_workdir_snapshots_and_restores() {
    let (_tmp, root) = temp().unwrap();
    let workdir = root.join("empty");
    fs::create_dir_all(&workdir).unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();
    let empty = shadow.snapshot().unwrap();
    fs::write(workdir.join("new.txt"), "new\n").unwrap();

    shadow.restore(&empty).unwrap();

    assert!(!workdir.join("new.txt").exists());
}

#[test]
fn qa_restore_to_an_unknown_point_fails_without_touching_workdir() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let other = root.join("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("only-there.txt"), "elsewhere\n").unwrap();
    let foreign = ShadowRepo::init(&root.join("other.git"), &other, None)
        .unwrap()
        .snapshot()
        .unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();
    shadow.snapshot().unwrap();
    fs::write(workdir.join("README.md"), "edited\n").unwrap();

    let result = shadow.restore(&foreign);

    assert!(
        matches!(&result, Err(GitError::RestorePointIncomplete { .. })),
        "{result:?}"
    );
    assert_eq!(
        fs::read_to_string(workdir.join("README.md")).unwrap(),
        "edited\n"
    );
    assert!(!workdir.join("only-there.txt").exists());
}

#[test]
fn qa_diff_stat_counts_deleted_and_added_files_and_same_point_is_empty() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();
    fs::remove_file(workdir.join("src/main.rs")).unwrap();
    fs::write(workdir.join("new.txt"), "1\n2\n").unwrap();
    let b = shadow.snapshot().unwrap();

    assert!(shadow.diff_stat(&a, &a).unwrap().is_empty());
    assert_eq!(
        shadow.diff_stat(&a, &b).unwrap(),
        vec![
            FileStat {
                path: PathBuf::from("new.txt"),
                added: Some(2),
                removed: Some(0)
            },
            FileStat {
                path: PathBuf::from("src/main.rs"),
                added: Some(0),
                removed: Some(1)
            },
        ]
    );
}

#[test]
fn qa_init_rejects_relative_paths() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    for (shadow, work, alt) in [
        (Path::new("shadow.git"), workdir.as_path(), None),
        (root.join("s.git").as_path(), Path::new("work"), None),
        (
            root.join("s.git").as_path(),
            workdir.as_path(),
            Some(Path::new("objects")),
        ),
    ] {
        let result = ShadowRepo::init(shadow, work, alt);
        assert!(
            matches!(result, Err(GitError::RelativePath { .. })),
            "{result:?}"
        );
    }
}

#[test]
fn qa_snapshot_while_the_user_repo_index_is_locked() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    fs::write(wt.join("big.bin"), vec![b'x'; 200]).unwrap();
    let wt_git_dir = PathBuf::from(git(&wt, &["rev-parse", "--absolute-git-dir"]).unwrap());
    fs::write(wt_git_dir.join("index.lock"), "").unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &wt, Some(&repo.join(".git/objects")))
        .unwrap()
        .with_size_limit(100);

    let point = shadow.snapshot().unwrap();

    assert_eq!(
        tree_paths(&shadow_dir, &point).unwrap(),
        vec!["README.md", "src/lib.rs"]
    );
    assert_eq!(fs::read(wt_git_dir.join("index.lock")).unwrap(), b"");
}

#[test]
fn restore_point_from_its_commit() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow_dir = root.join("shadow.git");
    let first = ShadowRepo::init(&shadow_dir, &workdir, None).unwrap();
    let a = first.snapshot().unwrap();
    fs::write(workdir.join("README.md"), "changed\n").unwrap();
    first.snapshot().unwrap();
    // A daemon restart: only the commit survives, in the event log.
    let reopened = ShadowRepo::init(&shadow_dir, &workdir, None).unwrap();

    let found = reopened.restore_point(a.commit.as_str()).unwrap();
    let unknown = reopened.restore_point(&a.tree.to_string());

    assert_eq!(found, a);
    reopened.restore(&found).unwrap();
    assert_eq!(
        fs::read_to_string(workdir.join("README.md")).unwrap(),
        "hello\n"
    );
    assert!(
        matches!(&unknown, Err(GitError::UnknownRestorePoint { commit }) if commit == a.tree.as_str()),
        "{unknown:?}"
    );
}

#[test]
fn missing_workdir_is_named() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();
    fs::remove_dir_all(&workdir).unwrap();

    let result = shadow.snapshot();

    assert!(
        matches!(&result, Err(GitError::WorkdirMissing { path }) if *path == workdir),
        "{result:?}"
    );
}

#[test]
fn qa_restore_with_a_nested_repo_without_commits_keeps_it_and_restores_the_rest() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();
    fs::create_dir_all(workdir.join("app/src")).unwrap();
    git(&workdir.join("app"), &["init", "-q"]).unwrap();
    fs::write(workdir.join("app/src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(workdir.join("README.md"), "changed\n").unwrap();
    let b = shadow.snapshot().unwrap();

    let replaced = shadow.restore(&a).unwrap();

    assert_eq!(replaced, b);
    assert_eq!(
        fs::read_to_string(workdir.join("README.md")).unwrap(),
        "hello\n"
    );
    assert_eq!(
        fs::read_to_string(workdir.join("app/src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    shadow.restore(&b).unwrap();
    assert_eq!(
        fs::read_to_string(workdir.join("README.md")).unwrap(),
        "changed\n"
    );
}

#[test]
fn qa_folder_recorded_then_turned_into_a_repo_without_commits() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::create_dir_all(workdir.join("app/src")).unwrap();
    fs::write(workdir.join("app/src/main.rs"), "fn main() {}\n").unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();
    git(&workdir.join("app"), &["init", "-q"]).unwrap();
    fs::write(workdir.join("app/src/main.rs"), "fn main() { new() }\n").unwrap();

    let b = shadow.snapshot().unwrap();
    let recorded = shadow_git(
        &shadow_dir,
        &["show", &format!("{}:app/src/main.rs", b.tree)],
    );
    let replaced = shadow.restore(&a).unwrap();
    let after_restore = fs::read_to_string(workdir.join("app/src/main.rs")).unwrap();
    shadow.restore(&replaced).unwrap();

    // Either left out (and kept through the restore) or recorded with its current
    // content (and brought back by undoing the restore); never a stale copy.
    match recorded {
        Ok(content) => assert_eq!(content, "fn main() { new() }"),
        Err(_) => assert_eq!(after_restore, "fn main() { new() }\n"),
    }
    assert_eq!(
        fs::read_to_string(workdir.join("app/src/main.rs")).unwrap(),
        "fn main() { new() }\n"
    );
    assert!(workdir.join("app/.git").is_dir());
}

#[test]
fn qa_nested_repo_gets_its_first_commit_later() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::create_dir_all(workdir.join("app")).unwrap();
    git(&workdir.join("app"), &["init", "-q"]).unwrap();
    fs::write(workdir.join("app/lib.rs"), "x\n").unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();
    git(&workdir.join("app"), &["add", "-A"]).unwrap();
    git(&workdir.join("app"), &["commit", "-q", "-m", "first"]).unwrap();
    fs::write(workdir.join("README.md"), "changed\n").unwrap();

    let b = shadow.snapshot().unwrap();
    shadow.restore(&a).unwrap();

    assert_ne!(a, b);
    assert_eq!(
        fs::read_to_string(workdir.join("README.md")).unwrap(),
        "hello\n"
    );
    assert_eq!(
        fs::read_to_string(workdir.join("app/lib.rs")).unwrap(),
        "x\n"
    );
}

#[test]
fn qa_nested_repo_with_a_broken_git_file_is_left_out() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::create_dir_all(workdir.join("app")).unwrap();
    fs::write(workdir.join("app/.git"), "gitdir: /nowhere\n").unwrap();
    fs::write(workdir.join("app/lib.rs"), "x\n").unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();

    let result = shadow.snapshot();

    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn qa_odd_named_files_grow_past_the_limit_and_survive_a_restore() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let names = ["*grow", ":(glob)x", "sp ace", "new\nline", "dir/[a]"];
    fs::create_dir_all(workdir.join("dir")).unwrap();
    for name in names {
        fs::write(workdir.join(name), "small").unwrap();
    }
    // Neighbours a glob or prefix match would catch too.
    fs::write(workdir.join("agrow"), "keep").unwrap();
    fs::write(workdir.join("dir/a"), "keep").unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &workdir, None)
        .unwrap()
        .with_size_limit(100);
    let a = shadow.snapshot().unwrap();
    let grown = vec![b'x'; 200];
    for name in names {
        fs::write(workdir.join(name), &grown).unwrap();
    }
    fs::write(workdir.join("agrow"), "changed").unwrap();
    fs::write(workdir.join("dir/a"), "changed").unwrap();

    let b = shadow.snapshot().unwrap();
    shadow.restore(&a).unwrap();

    assert_eq!(
        tree_paths(&shadow_dir, &b).unwrap(),
        vec!["README.md", "agrow", "dir/a", "src/main.rs"]
    );
    for name in names {
        assert_eq!(fs::read(workdir.join(name)).unwrap(), grown, "{name:?}");
    }
    assert_eq!(fs::read_to_string(workdir.join("agrow")).unwrap(), "keep");
    assert_eq!(fs::read_to_string(workdir.join("dir/a")).unwrap(), "keep");
}

#[test]
fn qa_grown_file_shrinks_back_and_is_recorded_again() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::write(workdir.join("data.db"), "small").unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &workdir, None)
        .unwrap()
        .with_size_limit(100);
    let a = shadow.snapshot().unwrap();
    fs::write(workdir.join("data.db"), vec![b'x'; 200]).unwrap();
    shadow.snapshot().unwrap();
    fs::write(workdir.join("data.db"), "again").unwrap();

    let c = shadow.snapshot().unwrap();
    shadow.restore(&a).unwrap();

    assert!(
        tree_paths(&shadow_dir, &c)
            .unwrap()
            .contains(&"data.db".to_owned())
    );
    assert_eq!(
        fs::read_to_string(workdir.join("data.db")).unwrap(),
        "small"
    );
}

#[test]
fn qa_restore_leaves_no_index_behind_and_repeats() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::write(workdir.join("data.db"), "small").unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &workdir, None)
        .unwrap()
        .with_size_limit(100);
    let a = shadow.snapshot().unwrap();
    fs::write(workdir.join("data.db"), vec![b'x'; 200]).unwrap();
    fs::write(workdir.join("README.md"), "changed\n").unwrap();

    let b = shadow.restore(&a).unwrap();
    shadow.restore(&b).unwrap();
    shadow.restore(&a).unwrap();

    assert!(!shadow_dir.join("restore-index").exists());
    assert!(!shadow_dir.join("restore-index.lock").exists());
    assert_eq!(
        fs::read_to_string(workdir.join("README.md")).unwrap(),
        "hello\n"
    );
}

#[test]
fn qa_restore_point_finds_the_point_a_restore_returned() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow_dir = root.join("shadow.git");
    let shadow = ShadowRepo::init(&shadow_dir, &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();
    fs::write(workdir.join("README.md"), "unsnapshotted\n").unwrap();
    let replaced = shadow.restore(&a).unwrap();
    let reopened = ShadowRepo::init(&shadow_dir, &workdir, None).unwrap();

    let found = reopened.restore_point(replaced.commit.as_str()).unwrap();
    reopened.restore(&found).unwrap();

    assert_eq!(found, replaced);
    assert_eq!(
        fs::read_to_string(workdir.join("README.md")).unwrap(),
        "unsnapshotted\n"
    );
}

#[test]
fn qa_restore_point_rejects_abbreviated_empty_and_user_repo_commits() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let shadow = ShadowRepo::init(
        &root.join("shadow.git"),
        &wt,
        Some(&repo.join(".git/objects")),
    )
    .unwrap();
    let a = shadow.snapshot().unwrap();
    let user_head = git(&repo, &["rev-parse", "HEAD"]).unwrap();

    for commit in [
        &a.commit.as_str()[..7],
        "",
        user_head.as_str(),
        "HEAD",
        "refs/restore/1",
    ] {
        let result = shadow.restore_point(commit);
        assert!(
            matches!(&result, Err(GitError::UnknownRestorePoint { commit: c }) if c == commit),
            "{commit:?}: {result:?}"
        );
    }
}

#[test]
fn qa_restore_point_on_a_new_shadow_is_unknown() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();

    let result = shadow.restore_point(&"a".repeat(40));

    assert!(
        matches!(&result, Err(GitError::UnknownRestorePoint { .. })),
        "{result:?}"
    );
}

#[test]
fn qa_workdir_removed_between_snapshot_and_restore_is_named() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();
    fs::remove_dir_all(&workdir).unwrap();

    let result = shadow.restore(&a);

    assert!(
        matches!(&result, Err(GitError::WorkdirMissing { path }) if *path == workdir),
        "{result:?}"
    );
    assert!(!workdir.exists());
}

#[test]
fn qa_restore_where_the_target_has_a_file_at_a_left_out_repos_path() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::write(workdir.join("app"), "a file\n").unwrap();
    let shadow = ShadowRepo::init(&root.join("shadow.git"), &workdir, None).unwrap();
    let a = shadow.snapshot().unwrap();
    fs::remove_file(workdir.join("app")).unwrap();
    fs::create_dir_all(workdir.join("app")).unwrap();
    git(&workdir.join("app"), &["init", "-q"]).unwrap();
    fs::write(workdir.join("app/main.rs"), "fn main() {}\n").unwrap();

    let result = shadow.restore(&a);

    // Restoring may fail, but never deletes the left-out repo's files.
    assert_eq!(
        fs::read_to_string(workdir.join("app/main.rs")).unwrap(),
        "fn main() {}\n",
        "{result:?}"
    );
}
