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
