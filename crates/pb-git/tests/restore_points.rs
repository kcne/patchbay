//! `RestoreRepo` restore points under private refs, against real temp folders and repos (#169).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use pb_core::{Branch, CommitSha, PatchId, RunKey};
use pb_git::{
    FileStat, Git, GitCli, GitError, RestorePointName, RestorePoints, RestoreRepo, RunBoundary,
    remove_restore_points,
};
use tempfile::TempDir;
use uuid::Uuid;

/// A cap no test diff reaches.
const BIG: u64 = 1 << 30;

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
            // Else a setup `commit` starts maintenance in the background, whose
            // `objects/maintenance.lock` comes and goes under the tests that list `.git`.
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
        ])
        .args(args)
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {args:?}: {stderr}").into());
    }
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

/// Runs git against the repo at `git_dir` alone, for reading what a restore point holds.
fn git_at(git_dir: &Path, args: &[&str]) -> Setup<String> {
    let out = Command::new("git")
        .env("GIT_DIR", git_dir)
        .args(args)
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {args:?}: {stderr}").into());
    }
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

/// The paths in a restore point's tree, sorted.
fn tree_paths(git_dir: &Path, point: &CommitSha) -> Setup<Vec<String>> {
    let listed = git_at(git_dir, &["ls-tree", "-r", "--name-only", point.as_str()])?;
    Ok(listed.lines().map(str::to_owned).collect())
}

/// The commit the ref of `name` points at, if any.
fn ref_target(git_dir: &Path, name: &RestorePointName) -> Option<String> {
    git_at(
        git_dir,
        &["rev-parse", "--verify", "--quiet", &name.to_string()],
    )
    .ok()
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

/// `root/repo` with one commit of `README.md` and `src/lib.rs`.
fn repo(root: &Path) -> Setup<PathBuf> {
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("src"))?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    fs::write(repo.join("README.md"), "hello\n")?;
    fs::write(repo.join("src/lib.rs"), "pub fn a() {}\n")?;
    git(&repo, &["add", "-A"])?;
    git(&repo, &["commit", "-q", "-m", "first"])?;
    Ok(repo)
}

/// `root/repo` and a worktree of it at `root/wt`, made the way the daemon makes one.
/// Returns `(repo, worktree)`.
fn repo_and_worktree(root: &Path) -> Setup<(PathBuf, PathBuf)> {
    let repo = repo(root)?;
    let wt = root.join("wt");
    GitCli.create_worktree(&repo, &Branch::new("pb/x"), &wt)?;
    Ok((repo, wt))
}

/// Where a workdir outside git keeps its restore points in these tests.
fn private(root: &Path) -> PathBuf {
    root.join("patches/p1/restore.git")
}

/// Patch `n`'s made-up id.
fn patch(n: u128) -> PatchId {
    PatchId::from_uuid(Uuid::from_u128(n))
}

/// The restore point of patch 1's `run` at `at`.
fn point_name(run: &str, at: RunBoundary) -> RestorePointName {
    point_of(patch(1), run, at)
}

fn point_of(patch: PatchId, run: &str, at: RunBoundary) -> RestorePointName {
    RestorePointName {
        patch,
        run: match run.parse::<RunKey>() {
            Ok(run) => run,
            Err(error) => panic!("run key {run}: {error}"),
        },
        at,
    }
}

fn start() -> RestorePointName {
    point_name("p1/impl#1", RunBoundary::Start)
}

fn end() -> RestorePointName {
    point_name("p1/impl#1", RunBoundary::End)
}

fn replaced() -> RestorePointName {
    point_name("p1/impl#1", RunBoundary::Replaced)
}

/// The loose object file of `sha` under `objects`.
fn loose(objects: &Path, sha: &str) -> PathBuf {
    objects.join(&sha[..2]).join(&sha[2..])
}

/// Everything the user can see of a repo's state besides Patchbay's refs, as bytes.
fn user_repo_state(repo: &Path, wt: &Path) -> Setup<Vec<Vec<u8>>> {
    let mut state = Vec::new();
    for dir in [repo, wt] {
        state.push(git(dir, &["rev-parse", "HEAD"])?.into_bytes());
        state.push(git(dir, &["symbolic-ref", "HEAD"])?.into_bytes());
        state.push(git(dir, &["write-tree"])?.into_bytes());
        state.push(
            git(
                dir,
                &["for-each-ref", "refs/heads/", "refs/tags/", "refs/stash"],
            )?
            .into_bytes(),
        );
        state.push(git(dir, &["log", "--branches", "--oneline"])?.into_bytes());
        state.push(git(dir, &["--no-optional-locks", "status", "--porcelain"])?.into_bytes());
    }
    state.push(fs::read(repo.join(".git/index"))?);
    let wt_git_dir = PathBuf::from(git(wt, &["rev-parse", "--absolute-git-dir"])?);
    state.push(fs::read(wt_git_dir.join("index"))?);
    Ok(state)
}

/// Every path under `dir`, relative and sorted, `.git` included.
fn listing(dir: &Path) -> Setup<Vec<PathBuf>> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Setup<()> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            out.push(path.strip_prefix(base)?.to_path_buf());
            if path.is_dir() && !path.is_symlink() {
                walk(base, &path, out)?;
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out)?;
    out.sort();
    Ok(out)
}

fn read(path: impl AsRef<Path>) -> String {
    let path = path.as_ref();
    match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => panic!("read {}: {error}", path.display()),
    }
}

#[test]
fn restore_point_leaves_branch_index_and_head_untouched() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    fs::write(wt.join("staged.txt"), "staged\n").unwrap();
    git(&wt, &["add", "staged.txt"]).unwrap();
    fs::write(wt.join("README.md"), "unstaged\n").unwrap();
    fs::write(wt.join("untracked.txt"), "untracked\n").unwrap();
    let before = user_repo_state(&repo, &wt).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();

    let point = points.take(&start()).unwrap();

    assert_eq!(user_repo_state(&repo, &wt).unwrap(), before);
    assert_eq!(points.git_dir(), repo.join(".git"));
    assert_eq!(
        ref_target(points.git_dir(), &start()).as_deref(),
        Some(point.as_str())
    );
    assert_eq!(
        start().to_string(),
        "refs/patchbay/00000000-0000-0000-0000-000000000001/p1/impl#1/start"
    );
    assert!(!private(&root).exists());
}

#[test]
fn restore_point_includes_untracked_but_not_handoffs_or_ignored() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    fs::write(wt.join("new.txt"), "new\n").unwrap();
    fs::create_dir_all(wt.join(".patchbay/handoffs")).unwrap();
    fs::write(wt.join(".patchbay/handoffs/x.md"), "handoff\n").unwrap();
    fs::write(wt.join(".gitignore"), "*.log\n").unwrap();
    fs::write(wt.join("debug.log"), "noise\n").unwrap();
    fs::write(wt.join("big.bin"), vec![b'x'; 200]).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root))
        .unwrap()
        .with_size_limit(100);

    let point = points.take(&start()).unwrap();

    assert_eq!(
        tree_paths(&repo.join(".git"), &point).unwrap(),
        vec![".gitignore", "README.md", "new.txt", "src/lib.rs"]
    );
}

#[test]
fn qa_handoffs_are_left_out_in_a_repo_without_the_exclude_line() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    fs::create_dir_all(repo.join(".patchbay/handoffs")).unwrap();
    fs::write(repo.join(".patchbay/handoffs/x.md"), "handoff\n").unwrap();
    fs::write(repo.join(".patchbay/keep.toml"), "kept\n").unwrap();
    let points = RestoreRepo::open(&repo, &private(&root)).unwrap();

    let point = points.take(&start()).unwrap();

    assert_eq!(
        tree_paths(&repo.join(".git"), &point).unwrap(),
        vec![".patchbay/keep.toml", "README.md", "src/lib.rs"]
    );
    let exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap_or_default();
    assert!(!exclude.contains(".patchbay"), "{exclude}");
}

#[test]
fn same_tree_reuses_the_latest_point() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    fs::write(wt.join("new.txt"), "new\n").unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let first = points.take(&start()).unwrap();

    let again = points.take(&end()).unwrap();

    assert_eq!(again, first);
    let git_dir = repo.join(".git");
    assert_eq!(
        ref_target(&git_dir, &start()).as_deref(),
        Some(first.as_str())
    );
    assert_eq!(
        ref_target(&git_dir, &end()).as_deref(),
        Some(first.as_str())
    );

    fs::write(wt.join("new.txt"), "changed\n").unwrap();
    let changed = points.take(&end()).unwrap();

    assert_ne!(changed, first);
    assert_eq!(
        ref_target(&git_dir, &end()).as_deref(),
        Some(changed.as_str())
    );
    assert_eq!(
        ref_target(&git_dir, &start()).as_deref(),
        Some(first.as_str())
    );
}

#[test]
fn restore_brings_back_files_changed_by_bash() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    fs::write(wt.join(".gitignore"), "*.log\n").unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let start_point = points.take(&start()).unwrap();
    let before = user_repo_state(&repo, &wt).unwrap();
    fs::write(wt.join("README.md"), "edited\n").unwrap();
    fs::remove_file(wt.join("src/lib.rs")).unwrap();
    fs::create_dir_all(wt.join("new/deeper")).unwrap();
    fs::write(wt.join("new/deeper/file.rs"), "new\n").unwrap();
    fs::write(wt.join("added.txt"), "added\n").unwrap();
    fs::write(wt.join("debug.log"), "noise\n").unwrap();
    fs::create_dir_all(wt.join(".patchbay/handoffs")).unwrap();
    fs::write(wt.join(".patchbay/handoffs/x.md"), "handoff\n").unwrap();

    let saved = points.restore(&start_point, &replaced()).unwrap();

    assert_eq!(read(wt.join("README.md")), "hello\n");
    assert_eq!(read(wt.join("src/lib.rs")), "pub fn a() {}\n");
    assert!(!wt.join("new/deeper/file.rs").exists());
    assert!(!wt.join("added.txt").exists());
    assert_eq!(read(wt.join("debug.log")), "noise\n");
    assert_eq!(read(wt.join(".patchbay/handoffs/x.md")), "handoff\n");
    assert_eq!(user_repo_state(&repo, &wt).unwrap(), before);
    let git_dir = repo.join(".git");
    assert_eq!(
        ref_target(&git_dir, &replaced()).as_deref(),
        Some(saved.as_str())
    );
    assert_eq!(
        git_at(
            &git_dir,
            &["show", &format!("{}:README.md", saved.as_str())]
        )
        .unwrap(),
        "edited"
    );
    assert!(
        tree_paths(&git_dir, &saved)
            .unwrap()
            .contains(&"new/deeper/file.rs".to_owned())
    );
}

#[test]
fn restore_saves_the_current_state_first() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let start_point = points.take(&start()).unwrap();
    points.take(&end()).unwrap();
    // The person edits after the run ended, then reruns from start.
    fs::write(wt.join("README.md"), "edited after the run\n").unwrap();
    fs::write(wt.join("added.txt"), "added\n").unwrap();

    let saved = points.restore(&start_point, &replaced()).unwrap();
    let back = point_name("p1/impl#2", RunBoundary::Replaced);
    points.restore(&saved, &back).unwrap();

    assert_eq!(
        ref_target(points.git_dir(), &replaced()).as_deref(),
        Some(saved.as_str())
    );
    assert_eq!(read(wt.join("README.md")), "edited after the run\n");
    assert_eq!(read(wt.join("added.txt")), "added\n");
}

#[test]
fn restore_keeps_the_first_replaced_point() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let start_point = points.take(&start()).unwrap();
    fs::write(wt.join("README.md"), "edited after the run\n").unwrap();
    let first = points.restore(&start_point, &replaced()).unwrap();
    // A retry under the same name finds the workdir as the first one left it.
    fs::write(wt.join("README.md"), "half restored\n").unwrap();

    let again = points.restore(&start_point, &replaced()).unwrap();

    assert_eq!(again, first);
    assert_eq!(
        ref_target(points.git_dir(), &replaced()).as_deref(),
        Some(first.as_str())
    );
}

#[test]
fn diff_between_start_and_end_shows_the_runs_changes() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    fs::write(wt.join("logo.png"), [0u8, 1, 2, 0, 3]).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(wt.join("README.md"), "one\ntwo\nthree\n").unwrap();
    fs::write(wt.join("logo.png"), [0u8, 9, 9, 0, 9]).unwrap();
    let b = points.take(&end()).unwrap();

    let diff = points.diff(&a, &b, BIG).unwrap();

    assert_eq!(
        diff.files,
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
    assert!(diff.unified.contains("--- a/README.md"), "{}", diff.unified);
    assert!(diff.unified.contains("-hello\n"), "{}", diff.unified);
    assert!(
        diff.unified.contains("+one\n+two\n+three\n"),
        "{}",
        diff.unified
    );
    assert!(diff.unified.contains("Binary files"), "{}", diff.unified);
}

#[test]
fn qa_diff_counts_deleted_and_added_files_and_same_point_is_empty() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::remove_file(workdir.join("src/main.rs")).unwrap();
    fs::write(workdir.join("new.txt"), "1\n2\n").unwrap();
    let b = points.take(&end()).unwrap();

    let same = points.diff(&a, &a, BIG).unwrap();
    let diff = points.diff(&a, &b, BIG).unwrap();

    assert!(same.files.is_empty());
    assert!(same.unified.is_empty());
    assert_eq!(
        diff.files,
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
fn removing_a_patchs_points_deletes_its_refs() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt_a) = repo_and_worktree(&root).unwrap();
    let wt_b = root.join("wt-b");
    GitCli
        .create_worktree(&repo, &Branch::new("pb/b"), &wt_b)
        .unwrap();
    let (a, b) = (patch(1), patch(2));
    let points_a = RestoreRepo::open(&wt_a, &root.join("a.git")).unwrap();
    let points_b = RestoreRepo::open(&wt_b, &root.join("b.git")).unwrap();
    for at in [RunBoundary::Start, RunBoundary::End] {
        points_a.take(&point_of(a, "p1/impl#1", at)).unwrap();
        points_a
            .take(&point_of(a, "p1/research#1/reader.2#1", at))
            .unwrap();
        points_b.take(&point_of(b, "p1/impl#1", at)).unwrap();
    }
    let git_dir = points_a.git_dir().to_path_buf();
    git(
        &repo,
        &["worktree", "remove", "--force", wt_a.to_str().unwrap()],
    )
    .unwrap();
    assert!(!wt_a.exists());

    remove_restore_points(&git_dir, &a).unwrap();

    let refs = git_at(
        &git_dir,
        &["for-each-ref", "--format=%(refname)", "refs/patchbay/"],
    )
    .unwrap();
    assert_eq!(
        refs.lines().collect::<Vec<_>>(),
        vec![
            point_of(b, "p1/impl#1", RunBoundary::End).to_string(),
            point_of(b, "p1/impl#1", RunBoundary::Start).to_string(),
        ]
    );
    // Removing again, or a patch with no points, is fine.
    remove_restore_points(&git_dir, &a).unwrap();
    remove_restore_points(&git_dir, &patch(3)).unwrap();
}

#[test]
fn dir_workdir_outside_git_uses_a_private_repo() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let before = listing(&workdir).unwrap();
    let private = private(&root);

    let points = RestoreRepo::open(&workdir, &private).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(workdir.join("README.md"), "edited\n").unwrap();
    let b = points.take(&end()).unwrap();
    let diff = points.diff(&a, &b, BIG).unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_eq!(points.git_dir(), private);
    assert_eq!(
        git_at(&private, &["rev-parse", "--is-bare-repository"]).unwrap(),
        "true"
    );
    assert_eq!(ref_target(&private, &start()).as_deref(), Some(a.as_str()));
    assert_eq!(
        tree_paths(&private, &a).unwrap(),
        vec!["README.md", "src/main.rs"]
    );
    assert_eq!(diff.files.len(), 1);
    assert_eq!(read(workdir.join("README.md")), "hello\n");
    assert_eq!(listing(&workdir).unwrap(), before);
    assert!(!workdir.join(".git").exists());
}

#[test]
fn qa_private_repo_reopens_and_keeps_one_exclude_line() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let first = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let a = first.take(&start()).unwrap();
    fs::write(workdir.join("README.md"), "edited\n").unwrap();

    // A daemon restart: only the commit survives, in the event log.
    let reopened = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    reopened.restore(&a, &replaced()).unwrap();

    assert_eq!(read(workdir.join("README.md")), "hello\n");
    let exclude = read(private(&root).join("info/exclude"));
    assert_eq!(exclude.matches(".patchbay/handoffs/").count(), 1);
}

#[test]
fn subfolder_workdir_records_only_its_own_tree() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
    let sub = repo.join("sub dir*");
    fs::create_dir_all(sub.join("inner")).unwrap();
    fs::write(sub.join("a.rs"), "a\n").unwrap();
    fs::write(sub.join("inner/:b.rs"), "b\n").unwrap();
    fs::write(sub.join("debug.log"), "noise\n").unwrap();
    // A sibling a glob on the folder's name would also match.
    let sibling = repo.join("sub dirX");
    fs::create_dir_all(&sibling).unwrap();
    fs::write(sibling.join("s.rs"), "s\n").unwrap();
    let points = RestoreRepo::open(&sub, &private(&root)).unwrap();

    let a = points.take(&start()).unwrap();
    fs::write(sub.join("a.rs"), "changed\n").unwrap();
    fs::write(sub.join("new.rs"), "new\n").unwrap();
    fs::write(repo.join("README.md"), "outside\n").unwrap();
    fs::write(repo.join("outside.txt"), "outside\n").unwrap();
    fs::write(sibling.join("s.rs"), "changed\n").unwrap();
    let b = points.take(&end()).unwrap();
    let diff = points.diff(&a, &b, BIG).unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_eq!(points.git_dir(), repo.join(".git"));
    assert_eq!(
        tree_paths(points.git_dir(), &a).unwrap(),
        vec!["a.rs", "inner/:b.rs"]
    );
    let changed: Vec<PathBuf> = diff.files.into_iter().map(|f| f.path).collect();
    assert_eq!(
        changed,
        vec![PathBuf::from("a.rs"), PathBuf::from("new.rs")]
    );
    assert_eq!(read(sub.join("a.rs")), "a\n");
    assert!(!sub.join("new.rs").exists());
    assert_eq!(read(sub.join("debug.log")), "noise\n");
    assert_eq!(read(repo.join("README.md")), "outside\n");
    assert_eq!(read(repo.join("outside.txt")), "outside\n");
    assert_eq!(read(repo.join("src/lib.rs")), "pub fn a() {}\n");
    assert_eq!(read(sibling.join("s.rs")), "changed\n");
    assert!(!private(&root).exists());
}

#[test]
fn qa_two_subfolder_workdirs_of_one_repo_keep_apart() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    for sub in ["one", "two"] {
        fs::create_dir_all(repo.join(sub)).unwrap();
        fs::write(repo.join(sub).join("f.txt"), "first\n").unwrap();
    }
    let one = RestoreRepo::open(&repo.join("one"), &root.join("one.git")).unwrap();
    let two = RestoreRepo::open(&repo.join("two"), &root.join("two.git")).unwrap();
    let one_start = one
        .take(&point_of(patch(1), "p1/impl#1", RunBoundary::Start))
        .unwrap();
    two.take(&point_of(patch(2), "p1/impl#1", RunBoundary::Start))
        .unwrap();
    fs::write(repo.join("one/f.txt"), "changed\n").unwrap();
    fs::write(repo.join("two/f.txt"), "changed\n").unwrap();

    one.restore(
        &one_start,
        &point_of(patch(1), "p1/impl#1", RunBoundary::Replaced),
    )
    .unwrap();

    assert_eq!(read(repo.join("one/f.txt")), "first\n");
    assert_eq!(read(repo.join("two/f.txt")), "changed\n");
}

#[test]
fn qa_empty_subfolder_workdir_takes_and_restores() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    let sub = repo.join("empty");
    fs::create_dir_all(&sub).unwrap();
    let points = RestoreRepo::open(&sub, &private(&root)).unwrap();
    let empty = points.take(&start()).unwrap();
    fs::write(sub.join("new.txt"), "new\n").unwrap();

    points.restore(&empty, &replaced()).unwrap();

    assert!(tree_paths(points.git_dir(), &empty).unwrap().is_empty());
    assert!(!sub.join("new.txt").exists());
    assert_eq!(read(repo.join("README.md")), "hello\n");
}

#[test]
fn point_records_head_as_its_parent() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(wt.join("agent.txt"), "committed by the agent\n").unwrap();
    git(&wt, &["add", "agent.txt"]).unwrap();
    git(&wt, &["commit", "-q", "-m", "agent"]).unwrap();
    let b = points.take(&end()).unwrap();

    let parent = |sha: &CommitSha| {
        git_at(
            &repo.join(".git"),
            &["rev-parse", &format!("{}^", sha.as_str())],
        )
    };
    assert_eq!(
        parent(&a).unwrap(),
        git(&repo, &["rev-parse", "main"]).unwrap()
    );
    assert_eq!(
        parent(&b).unwrap(),
        git(&wt, &["rev-parse", "HEAD"]).unwrap()
    );

    let workdir = plain_workdir(&root).unwrap();
    let outside = RestoreRepo::open(&workdir, &root.join("outside.git")).unwrap();
    let c = outside.take(&start()).unwrap();
    let unborn = root.join("unborn");
    fs::create_dir_all(&unborn).unwrap();
    git(&unborn, &["init", "-q"]).unwrap();
    fs::write(unborn.join("f.txt"), "f\n").unwrap();
    let unborn_points = RestoreRepo::open(&unborn, &root.join("unborn.git")).unwrap();
    let d = unborn_points.take(&start()).unwrap();

    let parents = |git_dir: &Path, sha: &CommitSha| {
        git_at(git_dir, &["rev-list", "--parents", "-n", "1", sha.as_str()]).unwrap()
    };
    assert_eq!(parents(outside.git_dir(), &c), c.as_str());
    assert_eq!(parents(unborn_points.git_dir(), &d), d.as_str());
    assert_eq!(unborn_points.git_dir(), unborn.join(".git"));
}

#[test]
fn run_key_paths_become_valid_ref_names() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let names = [
        point_name("p1/research#1", RunBoundary::Start),
        point_name("p1/research#1/reader.2#1", RunBoundary::Start),
        point_name("p1/research#1/reader.2#1", RunBoundary::End),
        point_name("p1/research#1", RunBoundary::End),
        point_name("p12/impl#10", RunBoundary::Replaced),
    ];

    for (n, name) in names.iter().enumerate() {
        fs::write(wt.join("n.txt"), n.to_string()).unwrap();
        let point = points.take(name).unwrap();
        assert_eq!(
            ref_target(points.git_dir(), name).as_deref(),
            Some(point.as_str()),
            "{name}"
        );
    }
    assert_eq!(
        names[1].to_string(),
        "refs/patchbay/00000000-0000-0000-0000-000000000001/p1/research#1/reader.2#1/start"
    );
}

#[test]
fn qa_large_file_tracked_by_user_repo_is_kept() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    fs::write(repo.join("asset.bin"), vec![b'x'; 200]).unwrap();
    git(&repo, &["add", "asset.bin"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "asset"]).unwrap();
    let points = RestoreRepo::open(&repo, &private(&root))
        .unwrap()
        .with_size_limit(100);

    let point = points.take(&start()).unwrap();

    assert_eq!(
        tree_paths(points.git_dir(), &point).unwrap(),
        vec!["README.md", "asset.bin", "src/lib.rs"]
    );
}

#[test]
fn qa_large_file_in_a_repo_subfolder_workdir() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    fs::write(repo.join("src/asset.bin"), vec![b'x'; 200]).unwrap();
    git(&repo, &["add", "src/asset.bin"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "asset"]).unwrap();
    fs::write(repo.join("src/big.bin"), vec![b'y'; 200]).unwrap();
    let points = RestoreRepo::open(&repo.join("src"), &private(&root))
        .unwrap()
        .with_size_limit(100);

    let point = points.take(&start()).unwrap();

    assert_eq!(
        tree_paths(points.git_dir(), &point).unwrap(),
        vec!["asset.bin", "lib.rs"]
    );
}

#[test]
fn qa_restore_leaves_large_untracked_files_alone() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root))
        .unwrap()
        .with_size_limit(100);
    let a = points.take(&start()).unwrap();
    let big = vec![b'x'; 200];
    fs::write(workdir.join("big.bin"), &big).unwrap();

    points.restore(&a, &replaced()).unwrap();

    assert_eq!(fs::read(workdir.join("big.bin")).unwrap(), big);
}

#[test]
fn qa_restore_keeps_a_large_untracked_file_that_was_small_in_the_target() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::write(workdir.join("data.db"), "small").unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root))
        .unwrap()
        .with_size_limit(100);
    let a = points.take(&start()).unwrap();
    let grown = vec![b'x'; 200];
    fs::write(workdir.join("data.db"), &grown).unwrap();

    let b = points.restore(&a, &replaced()).unwrap();
    points
        .restore(&b, &point_name("p1/impl#2", RunBoundary::Replaced))
        .unwrap();

    assert_eq!(fs::read(workdir.join("data.db")).unwrap(), grown);
}

#[test]
fn qa_take_after_a_recorded_file_grows_past_the_limit() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::write(workdir.join("data.db"), "small").unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root))
        .unwrap()
        .with_size_limit(100);
    points.take(&start()).unwrap();
    fs::write(workdir.join("data.db"), vec![b'x'; 200]).unwrap();

    let point = points.take(&end()).unwrap();

    assert_eq!(
        tree_paths(points.git_dir(), &point).unwrap(),
        vec!["README.md", "src/main.rs"]
    );
}

#[test]
fn qa_grown_file_shrinks_back_and_is_recorded_again() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::write(workdir.join("data.db"), "small").unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root))
        .unwrap()
        .with_size_limit(100);
    let a = points.take(&start()).unwrap();
    fs::write(workdir.join("data.db"), vec![b'x'; 200]).unwrap();
    points.take(&end()).unwrap();
    fs::write(workdir.join("data.db"), "again").unwrap();

    let c = points
        .take(&point_name("p1/impl#2", RunBoundary::Start))
        .unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert!(
        tree_paths(points.git_dir(), &c)
            .unwrap()
            .contains(&"data.db".to_owned())
    );
    assert_eq!(read(workdir.join("data.db")), "small");
}

#[test]
fn qa_odd_file_names_round_trip() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let names = [
        ":colon",
        "*star",
        "sp ace",
        "new\nline",
        "tab\tname",
        "[x]",
        "#hash",
    ];
    for name in names {
        fs::write(wt.join(name), name).unwrap();
    }
    for name in [":big", "*big", "big\nline"] {
        fs::write(wt.join(name), vec![b'x'; 200]).unwrap();
    }
    let points = RestoreRepo::open(&wt, &private(&root))
        .unwrap()
        .with_size_limit(100);
    let a = points.take(&start()).unwrap();
    for name in names {
        fs::write(wt.join(name), "changed").unwrap();
    }
    let b = points.take(&end()).unwrap();

    let diff = points.diff(&a, &b, BIG).unwrap();
    points.restore(&a, &replaced()).unwrap();

    let mut paths: Vec<PathBuf> = diff.files.into_iter().map(|s| s.path).collect();
    paths.sort();
    let mut expected: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
    expected.sort();
    assert_eq!(paths, expected);
    for name in names {
        assert_eq!(read(wt.join(name)), name);
    }
    for name in [":big", "*big", "big\nline"] {
        assert_eq!(fs::read(wt.join(name)).unwrap(), vec![b'x'; 200]);
    }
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
    let points = RestoreRepo::open(&workdir, &private(&root))
        .unwrap()
        .with_size_limit(100);
    let a = points.take(&start()).unwrap();
    let grown = vec![b'x'; 200];
    for name in names {
        fs::write(workdir.join(name), &grown).unwrap();
    }
    fs::write(workdir.join("agrow"), "changed").unwrap();
    fs::write(workdir.join("dir/a"), "changed").unwrap();

    let b = points.take(&end()).unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_eq!(
        tree_paths(points.git_dir(), &b).unwrap(),
        vec!["README.md", "agrow", "dir/a", "src/main.rs"]
    );
    for name in names {
        assert_eq!(fs::read(workdir.join(name)).unwrap(), grown, "{name:?}");
    }
    assert_eq!(read(workdir.join("agrow")), "keep");
    assert_eq!(read(workdir.join("dir/a")), "keep");
}

#[test]
fn qa_nested_repo_without_commits_is_left_out_and_kept_by_a_restore() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::create_dir_all(workdir.join("app/src")).unwrap();
    git(&workdir.join("app"), &["init", "-q"]).unwrap();
    fs::write(workdir.join("app/src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(workdir.join("README.md"), "changed\n").unwrap();
    let b = points.take(&end()).unwrap();

    let saved = points.restore(&a, &replaced()).unwrap();

    assert_eq!(saved, b);
    assert_eq!(read(workdir.join("README.md")), "hello\n");
    assert_eq!(read(workdir.join("app/src/main.rs")), "fn main() {}\n");
    points
        .restore(&b, &point_name("p1/impl#2", RunBoundary::Replaced))
        .unwrap();
    assert_eq!(read(workdir.join("README.md")), "changed\n");
}

#[test]
fn qa_nested_repo_gets_its_first_commit_later() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::create_dir_all(workdir.join("app")).unwrap();
    git(&workdir.join("app"), &["init", "-q"]).unwrap();
    fs::write(workdir.join("app/lib.rs"), "x\n").unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    git(&workdir.join("app"), &["add", "-A"]).unwrap();
    git(&workdir.join("app"), &["commit", "-q", "-m", "first"]).unwrap();
    fs::write(workdir.join("README.md"), "changed\n").unwrap();

    let b = points.take(&end()).unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_ne!(a, b);
    assert_eq!(read(workdir.join("README.md")), "hello\n");
    assert_eq!(read(workdir.join("app/lib.rs")), "x\n");
}

#[test]
fn qa_nested_repo_with_a_broken_git_file_is_left_out() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::create_dir_all(workdir.join("app")).unwrap();
    fs::write(workdir.join("app/.git"), "gitdir: /nowhere\n").unwrap();
    fs::write(workdir.join("app/lib.rs"), "x\n").unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();

    let result = points.take(&start());

    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn qa_restore_where_the_target_has_a_file_at_a_left_out_repos_path() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    fs::write(workdir.join("app"), "a file\n").unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::remove_file(workdir.join("app")).unwrap();
    fs::create_dir_all(workdir.join("app")).unwrap();
    git(&workdir.join("app"), &["init", "-q"]).unwrap();
    fs::write(workdir.join("app/main.rs"), "fn main() {}\n").unwrap();

    let result = points.restore(&a, &replaced());

    // Restoring may fail, but never deletes the left-out repo's files.
    assert_eq!(
        read(workdir.join("app/main.rs")),
        "fn main() {}\n",
        "{result:?}"
    );
}

#[test]
fn qa_caller_git_env_does_not_leak() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let before = user_repo_state(&repo, &wt).unwrap();
    let workdir = plain_workdir(&root).unwrap();
    // Every test in this binary runs with these: harmless only if restore points ignore them.
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "qa_child_take", "--include-ignored"])
        .env("QA_PRIVATE", private(&root))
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
    assert_eq!(git(&repo, &["for-each-ref", "refs/patchbay/"]).unwrap(), "");
    let listed = git_at(
        &private(&root),
        &["ls-tree", "-r", "--name-only", &start().to_string()],
    )
    .unwrap();
    assert_eq!(listed, "README.md\nsrc/main.rs");
}

/// Run by `qa_caller_git_env_does_not_leak` under a caller's `GIT_*` env.
#[test]
#[ignore = "child process of qa_caller_git_env_does_not_leak"]
fn qa_child_take() {
    let (Some(private), Some(workdir)) = (
        std::env::var_os("QA_PRIVATE"),
        std::env::var_os("QA_WORKDIR"),
    ) else {
        return;
    };
    let points = RestoreRepo::open(Path::new(&workdir), Path::new(&private)).unwrap();
    points.take(&start()).unwrap();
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
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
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

    points.restore(&a, &replaced()).unwrap();

    assert_eq!(read(workdir.join("x")), "file\n");
    assert_eq!(read(workdir.join("d/inner")), "inner\n");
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
fn qa_empty_workdir_takes_and_restores() {
    let (_tmp, root) = temp().unwrap();
    let workdir = root.join("empty");
    fs::create_dir_all(&workdir).unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let empty = points.take(&start()).unwrap();
    fs::write(workdir.join("new.txt"), "new\n").unwrap();

    points.restore(&empty, &replaced()).unwrap();

    assert!(!workdir.join("new.txt").exists());
}

#[test]
fn qa_workdir_behind_a_symlink() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(&workdir, &link).unwrap();
    let points = RestoreRepo::open(&link, &private(&root)).unwrap();

    let a = points.take(&start()).unwrap();
    fs::write(workdir.join("README.md"), "edited\n").unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_eq!(
        tree_paths(points.git_dir(), &a).unwrap(),
        vec!["README.md", "src/main.rs"]
    );
    assert_eq!(read(workdir.join("README.md")), "hello\n");
}

#[test]
fn qa_restore_with_missing_objects_fails_without_touching_workdir() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    let blob = git(&repo, &["rev-parse", "HEAD:README.md"]).unwrap();
    fs::remove_file(loose(&repo.join(".git/objects"), &blob)).unwrap();
    fs::write(wt.join("README.md"), "edited\n").unwrap();
    fs::write(wt.join("added.txt"), "added\n").unwrap();

    let result = points.restore(&a, &replaced());

    assert!(
        matches!(&result, Err(GitError::RestorePointIncomplete { .. })),
        "{result:?}"
    );
    assert_eq!(read(wt.join("README.md")), "edited\n");
    assert_eq!(read(wt.join("added.txt")), "added\n");
    assert_eq!(read(wt.join("src/lib.rs")), "pub fn a() {}\n");
}

#[test]
fn qa_restore_to_an_unknown_point_fails_without_touching_workdir() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let other = root.join("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("only-there.txt"), "elsewhere\n").unwrap();
    let foreign = RestoreRepo::open(&other, &root.join("other.git"))
        .unwrap()
        .take(&start())
        .unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    points.take(&start()).unwrap();
    fs::write(workdir.join("README.md"), "edited\n").unwrap();

    for unknown in [foreign, CommitSha::new("HEAD"), CommitSha::new("")] {
        let result = points.restore(&unknown, &replaced());

        assert!(
            matches!(&result, Err(GitError::RestorePointIncomplete { .. })),
            "{unknown:?}: {result:?}"
        );
        assert_eq!(read(workdir.join("README.md")), "edited\n");
        assert!(!workdir.join("only-there.txt").exists());
    }
}

#[test]
fn qa_take_while_the_user_repo_index_is_locked() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    fs::write(wt.join("big.bin"), vec![b'x'; 200]).unwrap();
    let wt_git_dir = PathBuf::from(git(&wt, &["rev-parse", "--absolute-git-dir"]).unwrap());
    fs::write(wt_git_dir.join("index.lock"), "").unwrap();
    let points = RestoreRepo::open(&wt, &private(&root))
        .unwrap()
        .with_size_limit(100);

    let point = points.take(&start()).unwrap();

    assert_eq!(
        tree_paths(points.git_dir(), &point).unwrap(),
        vec!["README.md", "src/lib.rs"]
    );
    assert_eq!(fs::read(wt_git_dir.join("index.lock")).unwrap(), b"");
}

#[test]
fn qa_open_rejects_relative_paths() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    for (work, private) in [
        (workdir.as_path(), Path::new("restore.git")),
        (Path::new("work"), root.join("r.git").as_path()),
    ] {
        let result = RestoreRepo::open(work, private);
        assert!(
            matches!(result, Err(GitError::RelativePath { .. })),
            "{result:?}"
        );
    }
    let removal = remove_restore_points(Path::new(".git"), &patch(1));
    assert!(
        matches!(removal, Err(GitError::RelativePath { .. })),
        "{removal:?}"
    );
}

#[test]
fn missing_workdir_is_named() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::remove_dir_all(&workdir).unwrap();

    let taken = points.take(&end());
    let restored = points.restore(&a, &replaced());
    let opened = RestoreRepo::open(&workdir, &private(&root));

    for result in [taken.map(|_| ()), restored.map(|_| ()), opened.map(|_| ())] {
        assert!(
            matches!(&result, Err(GitError::WorkdirMissing { path }) if *path == workdir),
            "{result:?}"
        );
    }
    assert!(!workdir.exists());
}

// qa (#169): attacks on the restore point invariants.

#[test]
fn qa2_restore_after_the_agent_git_inits_a_dir_workdir_and_the_daemon_restarts() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let start = points.take(&start()).unwrap();
    // The agent starts a project from scratch: `git init` and a first commit.
    fs::write(workdir.join("README.md"), "edited\n").unwrap();
    git(&workdir, &["init", "-q", "-b", "main"]).unwrap();
    git(&workdir, &["add", "-A"]).unwrap();
    git(&workdir, &["commit", "-q", "-m", "agent"]).unwrap();

    // A daemon restart opens the workdir again; the event log holds `start`.
    let reopened = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let restored = reopened.restore(&start, &replaced());

    assert!(restored.is_ok(), "{restored:?}");
    assert_eq!(read(workdir.join("README.md")), "hello\n");
}

#[test]
fn qa2_take_after_the_agent_git_inits_a_dir_workdir_leaves_its_git_dir_alone() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let start = points.take(&start()).unwrap();
    git(&workdir, &["init", "-q", "-b", "main"]).unwrap();
    git(&workdir, &["add", "-A"]).unwrap();
    git(&workdir, &["commit", "-q", "-m", "agent"]).unwrap();
    let head = git(&workdir, &["rev-parse", "HEAD"]).unwrap();

    let end = points.take(&end()).unwrap();
    points.restore(&start, &replaced()).unwrap();

    assert_eq!(start, end);
    assert!(
        tree_paths(&private(&root), &end)
            .unwrap()
            .iter()
            .all(|path| !path.starts_with(".git/"))
    );
    assert_eq!(git(&workdir, &["rev-parse", "HEAD"]).unwrap(), head);
}

#[test]
fn qa2_a_restored_workdir_takes_the_same_point_again() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    fs::write(wt.join("untracked.txt"), "u\n").unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let start = points.take(&start()).unwrap();
    fs::remove_file(wt.join("untracked.txt")).unwrap();
    fs::create_dir_all(wt.join("new/deep")).unwrap();
    fs::write(wt.join("new/deep/f.txt"), "f\n").unwrap();
    fs::write(wt.join("src/lib.rs"), "changed\n").unwrap();

    points.restore(&start, &replaced()).unwrap();
    let again = points.take(&end()).unwrap();

    assert_eq!(again, start);
    assert!(!wt.join("new").exists());
}

#[test]
fn qa2_handoffs_in_a_subfolder_workdir_are_left_out_and_kept_by_a_restore() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    let sub = repo.join("src");
    fs::create_dir_all(sub.join(".patchbay/handoffs")).unwrap();
    fs::write(sub.join(".patchbay/handoffs/x.md"), "handoff\n").unwrap();
    let points = RestoreRepo::open(&sub, &private(&root)).unwrap();
    let start = points.take(&start()).unwrap();
    fs::write(sub.join(".patchbay/handoffs/y.md"), "later\n").unwrap();

    points.restore(&start, &replaced()).unwrap();

    assert_eq!(
        tree_paths(points.git_dir(), &start).unwrap(),
        vec!["lib.rs"]
    );
    assert_eq!(read(sub.join(".patchbay/handoffs/x.md")), "handoff\n");
    assert_eq!(read(sub.join(".patchbay/handoffs/y.md")), "later\n");
}

#[test]
fn qa2_removal_deletes_packed_refs_too() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    points.take(&start()).unwrap();
    git(&repo, &["pack-refs", "--all"]).unwrap();
    fs::write(wt.join("x"), "x\n").unwrap();
    points.take(&end()).unwrap();

    remove_restore_points(points.git_dir(), &patch(1)).unwrap();

    assert_eq!(git(&repo, &["for-each-ref", "refs/patchbay/"]).unwrap(), "");
}

#[test]
fn qa2_diff_works_after_the_worktree_is_removed() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(wt.join("README.md"), "edited\n").unwrap();
    let b = points.take(&end()).unwrap();
    git(
        &repo,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    )
    .unwrap();

    let diff = points.diff(&a, &b, BIG).unwrap();

    assert_eq!(diff.files.len(), 1);
    assert!(diff.unified.contains("+edited"));
    assert!(!diff.unified.starts_with(a.as_str()));
}

#[test]
fn qa2_staged_user_changes_survive_a_restore_in_the_user_index() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let start = points.take(&start()).unwrap();
    fs::write(wt.join("README.md"), "staged\n").unwrap();
    git(&wt, &["add", "README.md"]).unwrap();
    let before = user_repo_state(&repo, &wt).unwrap();
    let staged = git(&wt, &["diff", "--cached", "--name-only"]).unwrap();

    points.restore(&start, &replaced()).unwrap();

    assert_eq!(read(wt.join("README.md")), "hello\n");
    assert_eq!(
        git(&wt, &["diff", "--cached", "--name-only"]).unwrap(),
        staged
    );
    // Only the working tree moved; status differs, the rest is as it was.
    let after = user_repo_state(&repo, &wt).unwrap();
    assert_eq!(before[6..11], after[6..11]);
    assert_eq!(before[12..], after[12..]);
}

#[test]
fn diff_rejects_a_sha_that_is_not_a_full_hex_sha() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let start = points.take(&start()).unwrap();
    let written = root.join("written-by-git");
    let option = CommitSha::new(format!("--output={}", written.display()));

    for bad in [option, CommitSha::new("HEAD")] {
        let result = points.diff(&bad, &start, BIG);

        assert!(
            matches!(&result, Err(GitError::RestorePointIncomplete { .. })),
            "{bad:?}: {result:?}"
        );
    }
    assert!(!written.exists());
}

#[test]
fn qa3_points_across_a_restart_after_git_init_stay_in_one_repo_and_diff() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let start = points.take(&start()).unwrap();
    git(&workdir, &["init", "-q", "-b", "main"]).unwrap();
    git(&workdir, &["add", "-A"]).unwrap();
    git(&workdir, &["commit", "-q", "-m", "agent"]).unwrap();
    fs::write(workdir.join("README.md"), "edited\n").unwrap();

    let reopened = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let end = reopened.take(&end()).unwrap();
    let diff = reopened.diff(&start, &end, BIG).unwrap();

    assert_eq!(reopened.git_dir(), private(&root));
    assert_eq!(
        diff.files
            .iter()
            .map(|f| f.path.clone())
            .collect::<Vec<_>>(),
        vec![PathBuf::from("README.md")]
    );
    assert!(ref_target(&private(&root), &point_name("p1/impl#1", RunBoundary::End)).is_some());
    remove_restore_points(reopened.git_dir(), &patch(1)).unwrap();
    assert!(
        ref_target(
            &private(&root),
            &point_name("p1/impl#1", RunBoundary::Start)
        )
        .is_none()
    );
    assert!(ref_target(&private(&root), &point_name("p1/impl#1", RunBoundary::End)).is_none());
}

#[test]
fn qa3_restore_after_a_restart_leaves_the_agents_repo_alone() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let start = points.take(&start()).unwrap();
    git(&workdir, &["init", "-q", "-b", "main"]).unwrap();
    fs::write(workdir.join("new.txt"), "n\n").unwrap();
    git(&workdir, &["add", "-A"]).unwrap();
    git(&workdir, &["commit", "-q", "-m", "agent"]).unwrap();
    fs::write(workdir.join("staged.txt"), "s\n").unwrap();
    git(&workdir, &["add", "staged.txt"]).unwrap();
    let head = git(&workdir, &["rev-parse", "HEAD"]).unwrap();
    let index = fs::read(workdir.join(".git/index")).unwrap();

    let reopened = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let saved = reopened.restore(&start, &replaced()).unwrap();

    assert!(!workdir.join("new.txt").exists());
    assert!(!workdir.join("staged.txt").exists());
    assert_eq!(git(&workdir, &["rev-parse", "HEAD"]).unwrap(), head);
    assert_eq!(fs::read(workdir.join(".git/index")).unwrap(), index);
    assert!(
        tree_paths(&private(&root), &saved)
            .unwrap()
            .iter()
            .all(|path| !path.starts_with(".git/"))
    );
    // And back again: the replaced state comes back from the same private repo.
    reopened.restore(&saved, &replaced()).unwrap();
    assert_eq!(read(workdir.join("new.txt")), "n\n");
}

#[test]
fn qa3_a_reopened_worktree_patch_still_uses_the_users_repo() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let start = points.take(&start()).unwrap();
    fs::write(wt.join("README.md"), "edited\n").unwrap();

    let reopened = RestoreRepo::open(&wt, &private(&root)).unwrap();
    reopened.restore(&start, &replaced()).unwrap();

    assert!(!private(&root).exists());
    assert_eq!(reopened.git_dir(), repo.join(".git"));
    assert_eq!(read(wt.join("README.md")), "hello\n");
}

#[test]
fn qa3_diff_rejects_short_and_non_hex_shas_on_either_side() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let start = points.take(&start()).unwrap();
    let short = CommitSha::new(&start.as_str()[..12]);
    let non_hex = CommitSha::new("g".repeat(40));
    let empty = CommitSha::new("");

    for bad in [short, non_hex, empty] {
        let forward = points.diff(&start, &bad, BIG);
        let backward = points.diff(&bad, &start, BIG);

        assert!(
            matches!(&forward, Err(GitError::RestorePointIncomplete { .. })),
            "{bad:?}: {forward:?}"
        );
        assert!(
            matches!(&backward, Err(GitError::RestorePointIncomplete { .. })),
            "{bad:?}: {backward:?}"
        );
    }
    assert!(points.diff(&start, &start, BIG).unwrap().files.is_empty());
}

// Owner review of #179: qa's known gaps, fixed.

#[test]
fn dir_workdir_in_an_ignored_folder_uses_the_private_repo() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    fs::write(repo.join(".gitignore"), "scratch/\n").unwrap();
    git(&repo, &["add", ".gitignore"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "ignore scratch"]).unwrap();
    let scratch = repo.join("scratch");
    fs::create_dir_all(&scratch).unwrap();
    fs::write(scratch.join("notes.txt"), "first\n").unwrap();
    let user_git_dir = listing(&repo.join(".git")).unwrap();
    let private = private(&root);

    let points = RestoreRepo::open(&scratch, &private).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(scratch.join("notes.txt"), "changed\n").unwrap();
    let b = points.take(&end()).unwrap();
    let diff = points.diff(&a, &b, BIG).unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_eq!(points.git_dir(), private);
    assert_eq!(tree_paths(&private, &a).unwrap(), vec!["notes.txt"]);
    assert_eq!(
        diff.files,
        vec![FileStat {
            path: PathBuf::from("notes.txt"),
            added: Some(1),
            removed: Some(1),
        }]
    );
    assert_eq!(read(scratch.join("notes.txt")), "first\n");
    assert_eq!(listing(&repo.join(".git")).unwrap(), user_git_dir);
    assert_eq!(git(&repo, &["for-each-ref", "refs/patchbay/"]).unwrap(), "");
}

#[test]
fn half_made_private_repo_is_recreated() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let private = private(&root);
    // A crash during `git init --bare`: `HEAD` written, `config` cut off mid-write.
    fs::create_dir_all(&private).unwrap();
    fs::write(private.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(private.join("config"), "[core\n\trepositoryformatver").unwrap();

    let points = RestoreRepo::open(&workdir, &private).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(workdir.join("README.md"), "edited\n").unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_eq!(read(workdir.join("README.md")), "hello\n");
    assert_eq!(ref_target(&private, &start()).as_deref(), Some(a.as_str()));
    let exclude = read(private.join("info/exclude"));
    assert_eq!(exclude.matches(".patchbay/handoffs/").count(), 1);
}

#[test]
fn broken_private_repo_with_points_is_an_error() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let private = private(&root);
    let points = RestoreRepo::open(&workdir, &private).unwrap();
    points.take(&start()).unwrap();
    fs::remove_file(private.join("HEAD")).unwrap();

    let reopened = RestoreRepo::open(&workdir, &private);

    assert!(
        matches!(reopened, Err(GitError::PrivateRepoBroken { .. })),
        "{reopened:?}"
    );
    assert!(private.join(start().to_string()).is_file());
}

#[test]
fn writing_points_runs_no_user_hook() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let marker = root.join("hook-ran");
    let hook = repo.join(".git/hooks/reference-transaction");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(
        &hook,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();

    let taken = points.take(&start());
    let removed = remove_restore_points(points.git_dir(), &patch(1));

    assert!(taken.is_ok(), "{taken:?}");
    assert!(removed.is_ok(), "{removed:?}");
    assert!(!marker.exists());
    assert_eq!(ref_target(points.git_dir(), &start()), None);
}

#[test]
fn tracked_file_that_is_now_ignored_is_in_points() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    fs::write(repo.join("settings.env"), "debug=false\n").unwrap();
    git(&repo, &["add", "settings.env"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "settings"]).unwrap();
    fs::write(repo.join(".gitignore"), "settings.env\n").unwrap();
    git(&repo, &["add", ".gitignore"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "ignore settings"]).unwrap();
    let wt = root.join("wt");
    GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &wt)
        .unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();

    let a = points.take(&start()).unwrap();
    fs::write(wt.join("settings.env"), "debug=true\n").unwrap();
    let b = points.take(&end()).unwrap();
    let diff = points.diff(&a, &b, BIG).unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_eq!(
        diff.files,
        vec![FileStat {
            path: PathBuf::from("settings.env"),
            added: Some(1),
            removed: Some(1),
        }]
    );
    assert_eq!(read(wt.join("settings.env")), "debug=false\n");
}

#[test]
fn crlf_files_restore_byte_exact_under_autocrlf() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    fs::write(repo.join("tracked.txt"), b"a\r\nb\r\n").unwrap();
    git(&repo, &["add", "tracked.txt"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "crlf"]).unwrap();
    git(&repo, &["config", "core.autocrlf", "input"]).unwrap();
    let wt = root.join("wt");
    GitCli
        .create_worktree(&repo, &Branch::new("pb/x"), &wt)
        .unwrap();
    fs::write(wt.join("untracked.txt"), b"x\r\ny\r\n").unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();

    let a = points.take(&start()).unwrap();
    fs::write(wt.join("tracked.txt"), b"changed\r\n").unwrap();
    fs::write(wt.join("untracked.txt"), b"changed\r\n").unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_eq!(fs::read(wt.join("tracked.txt")).unwrap(), b"a\r\nb\r\n");
    assert_eq!(fs::read(wt.join("untracked.txt")).unwrap(), b"x\r\ny\r\n");
}

#[test]
fn qa4_workdir_deep_in_an_ignored_folder_uses_the_private_repo() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    fs::create_dir_all(repo.join("tools")).unwrap();
    fs::write(repo.join(".gitignore"), "build/\n").unwrap();
    // A pattern without a slash, from a nested `.gitignore`.
    fs::write(repo.join("tools/.gitignore"), "cache\n").unwrap();
    git(&repo, &["add", ".gitignore", "tools/.gitignore"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "ignores"]).unwrap();

    for (n, sub) in ["build/out/app", "tools/cache/x"].into_iter().enumerate() {
        let workdir = repo.join(sub);
        fs::create_dir_all(&workdir).unwrap();
        fs::write(workdir.join("f.txt"), "first\n").unwrap();
        let private = root.join(format!("patches/p{n}/restore.git"));

        let points = RestoreRepo::open(&workdir, &private).unwrap();
        let a = points.take(&start()).unwrap();
        fs::write(workdir.join("f.txt"), "changed\n").unwrap();
        points.restore(&a, &replaced()).unwrap();

        assert_eq!(points.git_dir(), private, "{sub}");
        assert_eq!(tree_paths(&private, &a).unwrap(), vec!["f.txt"], "{sub}");
        assert_eq!(read(workdir.join("f.txt")), "first\n", "{sub}");
    }
    assert_eq!(git(&repo, &["for-each-ref", "refs/patchbay/"]).unwrap(), "");
}

#[test]
fn qa4_reopened_ignored_folder_workdir_keeps_its_points() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    fs::write(repo.join(".gitignore"), "scratch/\n").unwrap();
    git(&repo, &["add", ".gitignore"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "ignore scratch"]).unwrap();
    let scratch = repo.join("scratch");
    fs::create_dir_all(&scratch).unwrap();
    fs::write(scratch.join("notes.txt"), "first\n").unwrap();
    let private = private(&root);
    let a = RestoreRepo::open(&scratch, &private)
        .unwrap()
        .take(&start())
        .unwrap();
    fs::write(scratch.join("notes.txt"), "changed\n").unwrap();

    let reopened = RestoreRepo::open(&scratch, &private).unwrap();
    reopened.restore(&a, &replaced()).unwrap();

    assert_eq!(reopened.git_dir(), private);
    assert_eq!(read(scratch.join("notes.txt")), "first\n");
}

#[test]
fn qa4_subfolder_workdir_keeps_a_tracked_file_that_is_now_ignored() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    fs::create_dir_all(repo.join("app dir")).unwrap();
    fs::write(repo.join("app dir/settings.env"), "debug=false\n").unwrap();
    fs::write(repo.join("app dir/main.rs"), "fn main() {}\n").unwrap();
    git(&repo, &["add", "app dir"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "app"]).unwrap();
    fs::write(repo.join(".gitignore"), "settings.env\n").unwrap();
    git(&repo, &["add", ".gitignore"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "ignore settings"]).unwrap();
    let workdir = repo.join("app dir");
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();

    let a = points.take(&start()).unwrap();
    fs::write(workdir.join("settings.env"), "debug=true\n").unwrap();
    let b = points.take(&end()).unwrap();
    let diff = points.diff(&a, &b, BIG).unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_eq!(
        tree_paths(points.git_dir(), &a).unwrap(),
        vec!["main.rs", "settings.env"]
    );
    assert_eq!(
        diff.files,
        vec![FileStat {
            path: PathBuf::from("settings.env"),
            added: Some(1),
            removed: Some(1),
        }]
    );
    assert_eq!(read(workdir.join("settings.env")), "debug=false\n");
    assert_eq!(read(repo.join("README.md")), "hello\n");
}

#[test]
fn qa4_tracked_file_deleted_before_the_first_point_stays_gone() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    fs::remove_file(wt.join("README.md")).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();

    let a = points.take(&start()).unwrap();
    fs::write(wt.join("src/lib.rs"), "changed\n").unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_eq!(
        tree_paths(points.git_dir(), &a).unwrap(),
        vec!["src/lib.rs"]
    );
    assert!(!wt.join("README.md").exists());
    assert_eq!(read(wt.join("src/lib.rs")), "pub fn a() {}\n");
}

#[test]
fn qa4_index_hooks_do_not_run() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let marker = root.join("hook-ran");
    let hook = repo.join(".git/hooks/post-index-change");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();

    let a = points.take(&start()).unwrap();
    fs::write(wt.join("README.md"), "changed\n").unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert!(!marker.exists());
    assert_eq!(read(wt.join("README.md")), "hello\n");
}

#[test]
fn qa4_split_index_in_the_user_config_leaves_the_user_index_alone() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    git(&repo, &["config", "core.splitIndex", "true"]).unwrap();
    git(&repo, &["config", "core.untrackedCache", "true"]).unwrap();
    fs::write(wt.join("new.txt"), "new\n").unwrap();
    git(&wt, &["add", "new.txt"]).unwrap();
    let before = user_repo_state(&repo, &wt).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();

    let a = points.take(&start()).unwrap();
    fs::write(wt.join("README.md"), "changed\n").unwrap();
    let b = points.take(&end()).unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_ne!(a, b);
    assert_eq!(read(wt.join("README.md")), "hello\n");
    assert_eq!(user_repo_state(&repo, &wt).unwrap(), before);
}

#[test]
fn qa4_empty_private_folder_made_ahead_is_used() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let private = private(&root);
    fs::create_dir_all(&private).unwrap();

    let points = RestoreRepo::open(&workdir, &private).unwrap();
    let a = points.take(&start()).unwrap();

    assert_eq!(points.git_dir(), private);
    assert_eq!(ref_target(&private, &start()).as_deref(), Some(a.as_str()));
}

#[test]
fn qa4_leftover_temp_repo_from_a_crash_is_ignored() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let private = private(&root);
    let leftover = private.with_file_name("restore.git.tmp-1-2");
    fs::create_dir_all(&leftover).unwrap();
    fs::write(leftover.join("HEAD"), "ref: refs/heads/main\n").unwrap();

    let points = RestoreRepo::open(&workdir, &private).unwrap();
    let a = points.take(&start()).unwrap();
    let reopened = RestoreRepo::open(&workdir, &private).unwrap();
    fs::write(workdir.join("README.md"), "changed\n").unwrap();
    reopened.restore(&a, &replaced()).unwrap();

    assert_eq!(read(workdir.join("README.md")), "hello\n");
    assert!(!workdir.join(".git").exists());
}

#[test]
fn qa4_subfolder_workdir_where_head_has_a_file() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    // `notes` was a committed file; the user made it a folder and opens it as a workdir.
    fs::write(repo.join("notes"), "old\n").unwrap();
    git(&repo, &["add", "notes"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "notes"]).unwrap();
    fs::remove_file(repo.join("notes")).unwrap();
    fs::create_dir_all(repo.join("notes")).unwrap();
    fs::write(repo.join("notes/a.md"), "a\n").unwrap();
    let workdir = repo.join("notes");

    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let a = points.take(&start());

    let a = a.unwrap();
    assert_eq!(tree_paths(points.git_dir(), &a).unwrap(), vec!["a.md"]);
}

#[test]
fn ignored_folder_named_like_pathspec_magic_uses_the_private_repo() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    fs::write(repo.join(".gitignore"), ":scratch/\n").unwrap();
    git(&repo, &["add", ".gitignore"]).unwrap();
    git(&repo, &["commit", "-q", "-m", "ignore :scratch"]).unwrap();
    let workdir = repo.join(":scratch/n");
    fs::create_dir_all(&workdir).unwrap();
    fs::write(workdir.join("notes.txt"), "first\n").unwrap();
    let private = private(&root);

    let points = RestoreRepo::open(&workdir, &private).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(workdir.join("notes.txt"), "changed\n").unwrap();
    points.restore(&a, &replaced()).unwrap();

    assert_eq!(points.git_dir(), private);
    assert_eq!(tree_paths(&private, &a).unwrap(), vec!["notes.txt"]);
    assert_eq!(read(workdir.join("notes.txt")), "first\n");
    assert_eq!(git(&repo, &["for-each-ref", "refs/patchbay/"]).unwrap(), "");
}

#[test]
fn restore_that_cant_remove_a_file_fails_and_names_it() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let start_point = points.take(&start()).unwrap();
    // A run made a file in a folder it then made read-only: git can't unlink it.
    let out = wt.join("out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("made"), "made\n").unwrap();
    fs::set_permissions(&out, fs::Permissions::from_mode(0o555)).unwrap();

    let result = points.restore(&start_point, &replaced());

    fs::set_permissions(&out, fs::Permissions::from_mode(0o755)).unwrap();
    match result {
        Err(error @ GitError::RestoreLeftFiles { .. }) => {
            assert_eq!(error.to_string(), "the restore couldn't remove out/made");
            let GitError::RestoreLeftFiles { paths } = error else {
                unreachable!()
            };
            assert_eq!(paths, vec![PathBuf::from("out/made")]);
        }
        other => panic!("expected RestoreLeftFiles: {other:?}"),
    }
    assert!(
        ref_target(points.git_dir(), &replaced()).is_some(),
        "what the workdir held is saved first"
    );
}

#[test]
fn restore_of_a_name_changed_only_in_case_is_not_a_file_left_behind() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let start_point = points.take(&start()).unwrap();
    // The run removed `README.md` and, after a restore point, made `readme.md`: on
    // a case-insensitive filesystem the two are one file.
    fs::remove_file(wt.join("README.md")).unwrap();
    points.take(&end()).unwrap();
    fs::write(wt.join("readme.md"), "made\n").unwrap();

    points.restore(&start_point, &replaced()).unwrap();

    let names: Vec<String> = fs::read_dir(&wt)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.contains(&"README.md".to_owned()), "{names:?}");
    assert!(!names.contains(&"readme.md".to_owned()), "{names:?}");
    assert_eq!(read(wt.join("README.md")), "hello\n");
}

#[test]
fn qa_a_retried_restore_reaches_the_point_and_keeps_what_the_first_saved() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let start_point = points.take(&start()).unwrap();
    fs::write(wt.join("README.md"), "edited after the run\n").unwrap();
    fs::write(wt.join("added.txt"), "added\n").unwrap();
    let first = points.restore(&start_point, &replaced()).unwrap();
    // As if the first restore had stopped partway: some files back, others new.
    fs::write(wt.join("added.txt"), "added\n").unwrap();
    fs::write(wt.join("half.txt"), "half\n").unwrap();

    points.restore(&start_point, &replaced()).unwrap();

    assert!(!wt.join("added.txt").exists());
    assert!(!wt.join("half.txt").exists());
    assert_ne!(read(wt.join("README.md")), "edited after the run\n");
    let saved = tree_paths(points.git_dir(), &first).unwrap();
    assert!(saved.contains(&"added.txt".to_owned()), "{saved:?}");
    assert!(!saved.contains(&"half.txt".to_owned()), "{saved:?}");
    // Going back to the first save still gives the person's edits.
    let back = point_name("p1/impl#2", RunBoundary::Replaced);
    points.restore(&first, &back).unwrap();
    assert_eq!(read(wt.join("README.md")), "edited after the run\n");
    assert!(!wt.join("half.txt").exists());
}

/// `n` changed files `f00.txt`…, each a few lines long: a diff of known size.
fn change_many(workdir: &Path, n: usize) -> Setup<()> {
    for i in 0..n {
        let lines: String = (0..4).map(|l| format!("line {l} of file {i}\n")).collect();
        fs::write(workdir.join(format!("f{i:02}.txt")), lines)?;
    }
    Ok(())
}

#[test]
fn a_diff_to_the_workdir_shows_uncommitted_and_untracked_changes() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(wt.join("README.md"), "hello\nmore\n").unwrap();
    fs::write(wt.join("new.txt"), "fresh\n").unwrap();
    fs::remove_file(wt.join("src/lib.rs")).unwrap();

    let diff = points.diff_to_workdir(&a, BIG).unwrap();

    let stat = |path: &str, added, removed| FileStat {
        path: PathBuf::from(path),
        added: Some(added),
        removed: Some(removed),
    };
    assert_eq!(
        diff.files,
        vec![
            stat("README.md", 1, 0),
            stat("new.txt", 1, 0),
            stat("src/lib.rs", 0, 1),
        ]
    );
    assert!(diff.unified.contains("+more\n"), "{}", diff.unified);
    assert!(diff.unified.contains("+fresh\n"), "{}", diff.unified);
    assert!(
        diff.unified.contains("-pub fn a() {}\n"),
        "{}",
        diff.unified
    );
    assert!(!diff.cut);
}

#[test]
fn a_diff_to_the_workdir_writes_no_ref_and_leaves_the_index_alone() {
    let (_tmp, root) = temp().unwrap();
    let (repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(wt.join("README.md"), "changed\n").unwrap();
    fs::write(wt.join("new.txt"), "fresh\n").unwrap();
    let wt_git_dir = PathBuf::from(git(&wt, &["rev-parse", "--absolute-git-dir"]).unwrap());
    let index = wt_git_dir.join("index");
    let refs = |dir: &Path| git(dir, &["for-each-ref"]).unwrap();
    let (refs_before, state_before) = (refs(&repo), user_repo_state(&repo, &wt).unwrap());
    let (index_bytes, index_mtime) = (
        fs::read(&index).unwrap(),
        fs::metadata(&index).unwrap().modified().unwrap(),
    );

    points.diff_to_workdir(&a, BIG).unwrap();

    // Checked first: reading the state below may itself touch the index.
    assert_eq!(fs::read(&index).unwrap(), index_bytes);
    assert_eq!(
        fs::metadata(&index).unwrap().modified().unwrap(),
        index_mtime
    );
    assert_eq!(refs(&repo), refs_before);
    assert_eq!(user_repo_state(&repo, &wt).unwrap(), state_before);
    assert_eq!(read(wt.join("README.md")), "changed\n");
}

#[test]
fn a_take_after_a_diff_to_the_workdir_records_the_same_tree_on_the_same_head() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(wt.join("new.txt"), "fresh\n").unwrap();
    // The expected tree, from a throwaway index of our own.
    let scratch = root.join("scratch-index");
    let status = Command::new("git")
        .current_dir(&wt)
        .env("GIT_INDEX_FILE", &scratch)
        .args(["add", "--all", "--", ".", ":(exclude).patchbay"])
        .status()
        .unwrap();
    assert!(status.success());
    let expected = Command::new("git")
        .current_dir(&wt)
        .env("GIT_INDEX_FILE", &scratch)
        .arg("write-tree")
        .output()
        .unwrap();
    let expected = String::from_utf8(expected.stdout).unwrap();

    points.diff_to_workdir(&a, BIG).unwrap();
    points.diff_to_workdir(&a, BIG).unwrap();
    let after = points.take(&end()).unwrap();

    let tree = git(&wt, &["rev-parse", &format!("{}^{{tree}}", after.as_str())]).unwrap();
    assert_eq!(tree, expected.trim());
    let parent = git(&wt, &["rev-parse", &format!("{}^", after.as_str())]).unwrap();
    assert_eq!(parent, git(&wt, &["rev-parse", "HEAD"]).unwrap());
}

#[test]
fn a_diff_to_the_workdir_leaves_out_what_restore_points_leave_out() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root))
        .unwrap()
        .with_size_limit(10);
    let a = points.take(&start()).unwrap();
    fs::write(wt.join("big.bin"), "x".repeat(100)).unwrap();
    fs::create_dir_all(wt.join(".patchbay/handoffs")).unwrap();
    fs::write(wt.join(".patchbay/handoffs/h.md"), "note\n").unwrap();
    fs::write(wt.join("ok.txt"), "ok\n").unwrap();

    let diff = points.diff_to_workdir(&a, BIG).unwrap();

    let paths: Vec<_> = diff.files.iter().map(|f| f.path.clone()).collect();
    assert_eq!(paths, vec![PathBuf::from("ok.txt")]);
}

#[test]
fn a_diff_to_the_workdir_works_outside_git_and_empty_means_empty() {
    let (_tmp, root) = temp().unwrap();
    let workdir = plain_workdir(&root).unwrap();
    let points = RestoreRepo::open(&workdir, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();

    let none = points.diff_to_workdir(&a, BIG).unwrap();
    fs::write(workdir.join("README.md"), "hello\nmore\n").unwrap();
    let some = points.diff_to_workdir(&a, BIG).unwrap();

    assert!(none.files.is_empty() && none.unified.is_empty() && !none.cut);
    assert_eq!(some.files.len(), 1);
}

#[test]
fn a_diff_to_the_workdir_from_an_unknown_point_fails() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();

    let result = points.diff_to_workdir(&CommitSha::new("a".repeat(40)), BIG);

    assert!(
        matches!(result, Err(GitError::RestorePointIncomplete { .. })),
        "{result:?}"
    );
}

#[test]
fn a_diff_to_the_workdir_of_a_subfolder_lists_only_its_own_files() {
    let (_tmp, root) = temp().unwrap();
    let repo = repo(&root).unwrap();
    let sub = repo.join("sub");
    fs::create_dir_all(sub.join("inner")).unwrap();
    fs::write(sub.join("a.rs"), "a\n").unwrap();
    fs::write(sub.join("inner/b.rs"), "b\n").unwrap();
    let points = RestoreRepo::open(&sub, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(sub.join("inner/b.rs"), "changed\n").unwrap();
    fs::write(sub.join("new.rs"), "new\n").unwrap();
    fs::write(repo.join("README.md"), "outside\n").unwrap();
    fs::write(repo.join("outside.txt"), "outside\n").unwrap();

    let diff = points.diff_to_workdir(&a, BIG).unwrap();

    let changed: Vec<PathBuf> = diff.files.into_iter().map(|f| f.path).collect();
    assert_eq!(
        changed,
        vec![PathBuf::from("inner/b.rs"), PathBuf::from("new.rs")]
    );
    assert!(
        diff.unified.contains("+++ b/inner/b.rs\n"),
        "{}",
        diff.unified
    );
    assert!(!diff.unified.contains("outside"), "{}", diff.unified);
}

#[test]
fn a_diff_past_the_cap_says_it_was_cut() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    // Multi-byte text, so a cut by bytes could land inside a character.
    fs::write(wt.join("big.txt"), "ünïcödé line of text\n".repeat(500)).unwrap();
    let b = points.take(&end()).unwrap();

    let cut_point = points.diff(&a, &b, 100).unwrap();
    let cut_workdir = points.diff_to_workdir(&a, 100).unwrap();
    let whole = points.diff(&a, &b, BIG).unwrap();
    let exact = points.diff(&a, &b, whole.unified.len() as u64).unwrap();

    for cut in [&cut_point, &cut_workdir] {
        assert!(cut.cut);
        assert!(cut.unified.len() <= 100, "{}", cut.unified.len());
        assert!(cut.unified.ends_with('\n'), "{:?}", cut.unified);
        assert!(whole.unified.starts_with(&cut.unified));
    }
    assert!(!whole.cut);
    assert!(!exact.cut && exact.unified == whole.unified);
}

#[test]
fn a_cap_smaller_than_the_first_line_cuts_at_a_character_boundary() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(wt.join("ü.txt"), "ü\n").unwrap();

    for cap in [0, 1, 5, 17, 18, 19] {
        let diff = points.diff_to_workdir(&a, cap).unwrap();

        assert!(diff.unified.len() as u64 <= cap, "cap {cap}");
        assert!(diff.cut, "cap {cap}");
    }
}

#[test]
fn a_cut_diff_still_counts_every_file() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    change_many(&wt, 50).unwrap();
    let b = points.take(&end()).unwrap();

    let diff = points.diff_to_workdir(&a, 200).unwrap();
    let between = points.diff(&a, &b, 200).unwrap();

    for diff in [diff, between] {
        assert!(diff.cut);
        assert_eq!(diff.files.len(), 50);
        assert!(diff.files.iter().all(|f| f.added == Some(4)));
    }
}

#[test]
fn a_binary_file_in_a_workdir_diff_has_no_line_counts() {
    let (_tmp, root) = temp().unwrap();
    let (_repo, wt) = repo_and_worktree(&root).unwrap();
    let points = RestoreRepo::open(&wt, &private(&root)).unwrap();
    let a = points.take(&start()).unwrap();
    fs::write(wt.join("logo.png"), [0x89u8, b'P', b'N', b'G', 0, 1, 2]).unwrap();

    let diff = points.diff_to_workdir(&a, BIG).unwrap();

    assert_eq!(
        diff.files,
        vec![FileStat {
            path: PathBuf::from("logo.png"),
            added: None,
            removed: None
        }]
    );
    assert!(diff.unified.contains("Binary files"), "{}", diff.unified);
}
