//! The green mark against a real throwaway git repository.

// unwrap is fine in tests, helpers included.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;
use xtask::green;
use xtask::touched::{Selection, select};
use xtask::workspace::Member;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn write(dir: &Path, file: &str, text: &str) {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    git(dir.path(), &["init", "--quiet", "-b", "main"]);
    write(dir.path(), ".gitignore", "target/\n");
    write(dir.path(), "crates/pb-git/src/lib.rs", "// 1\n");
    write(dir.path(), "crates/pb-proto/src/lib.rs", "// 1\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "--quiet", "-m", "init"]);
    dir
}

fn members() -> Vec<Member> {
    let member = |name: &str, deps: &[&str]| Member {
        name: name.into(),
        dir: format!("crates/{name}").into(),
        license: None,
        internal_deps: deps.iter().map(|d| d.to_string()).collect(),
    };
    vec![member("pb-git", &[]), member("pb-proto", &[])]
}

fn changed_crates(dir: &Path, green: &str) -> Selection {
    let changed = green::changed_since(dir, green).unwrap().unwrap();
    select(&members(), &changed)
}

#[test]
fn touched_since_last_green_is_only_the_new_change() {
    let repo = repo();
    let dir = repo.path();
    write(dir, "crates/pb-git/src/lib.rs", "// 2\n");
    let green_tree = green::tree_id(dir).unwrap();
    green::write_mark(dir, &green_tree).unwrap();

    write(dir, "crates/pb-proto/src/lib.rs", "// 2\n");

    let mark = green::read_mark(dir).unwrap().unwrap();
    assert_eq!(changed_crates(dir, &mark).crates, ["pb-proto"]);
}

#[test]
fn a_failing_run_is_not_a_green_mark() {
    let repo = repo();
    let dir = repo.path();
    let green_tree = green::tree_id(dir).unwrap();
    green::write_mark(dir, &green_tree).unwrap();
    write(dir, "crates/pb-git/src/lib.rs", "// broken\n");

    // The run took the tree, failed, and wrote nothing.
    let _failed_run_tree = green::tree_id(dir).unwrap();
    write(dir, "crates/pb-proto/src/lib.rs", "// 2\n");

    let mark = green::read_mark(dir).unwrap().unwrap();
    assert_eq!(mark, green_tree);
    assert_eq!(changed_crates(dir, &mark).crates, ["pb-git", "pb-proto"]);
}

#[test]
fn a_change_reverted_after_green_is_selected() {
    let repo = repo();
    let dir = repo.path();
    write(dir, "crates/pb-git/src/lib.rs", "// 2\n");
    let green_tree = green::tree_id(dir).unwrap();

    write(dir, "crates/pb-git/src/lib.rs", "// 1\n");

    assert_eq!(changed_crates(dir, &green_tree).crates, ["pb-git"]);
}

#[test]
fn a_tree_with_no_change_since_green_selects_nothing() {
    let repo = repo();
    let dir = repo.path();
    write(dir, "target/junk", "ignored\n");
    let green_tree = green::tree_id(dir).unwrap();
    write(dir, "target/more-junk", "ignored\n");

    assert_eq!(green::tree_id(dir).unwrap(), green_tree);
    assert_eq!(changed_crates(dir, &green_tree), Selection::default());
}

#[test]
fn untracked_files_count_and_the_real_index_is_untouched() {
    let repo = repo();
    let dir = repo.path();
    let green_tree = green::tree_id(dir).unwrap();

    write(dir, "crates/pb-proto/tests/new.rs", "// new\n");

    let selection = changed_crates(dir, &green_tree);
    assert_eq!(selection.binaries, [("pb-proto".into(), "new".into())]);
    let status = Command::new("git")
        .current_dir(dir)
        .args(["diff", "--cached", "--quiet"])
        .status()
        .unwrap();
    assert!(status.success(), "the real index was modified");
}

#[test]
fn no_green_mark_falls_back_to_origin_main() {
    let repo = repo();
    let dir = repo.path();

    assert_eq!(green::read_mark(dir).unwrap(), None);
    let pruned = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(green::changed_since(dir, pruned).unwrap(), None);
}

#[test]
fn the_mark_is_per_worktree() {
    let repo = repo();
    let dir = repo.path();
    let other = TempDir::new().unwrap();
    let other_dir: PathBuf = other.path().join("wt");
    git(
        dir,
        &["worktree", "add", "--quiet", other_dir.to_str().unwrap()],
    );
    green::write_mark(dir, &green::tree_id(dir).unwrap()).unwrap();

    assert_eq!(green::read_mark(&other_dir).unwrap(), None);
}

#[test]
fn a_tests_file_deleted_on_the_branch_names_no_binary() {
    let repo = repo();
    let dir = repo.path();
    write(dir, "crates/pb-git/tests/old.rs", "// 1\n");
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "--quiet", "-m", "old test"]);
    git(dir, &["checkout", "--quiet", "-b", "topic"]);

    git(dir, &["rm", "--quiet", "crates/pb-git/tests/old.rs"]);
    git(dir, &["commit", "--quiet", "-m", "drop old test"]);
    write(dir, "crates/pb-git/tests/new.rs", "// 1\n");

    let selection = select(&members(), &green::changed_since_main(dir).unwrap());
    assert_eq!(selection.crates, ["pb-git"]);
    assert!(selection.binaries.is_empty(), "{selection:?}");
}

#[test]
fn a_non_ascii_file_name_on_the_branch_selects_its_crate() {
    let repo = repo();
    let dir = repo.path();
    git(dir, &["checkout", "--quiet", "-b", "topic"]);

    write(dir, "crates/pb-git/src/naïve.rs", "// 1\n");
    write(dir, "crates/pb-proto/src/lib.rs", "// ü\n");
    git(
        dir,
        &[
            "mv",
            "crates/pb-proto/src/lib.rs",
            "crates/pb-proto/src/lïb.rs",
        ],
    );
    git(dir, &["commit", "--quiet", "-m", "rename"]);

    let changed = green::changed_since_main(dir).unwrap();
    assert_eq!(select(&members(), &changed).crates, ["pb-git", "pb-proto"]);
}

/// Gives `path` the modification time `time`.
fn touch(path: &Path, time: std::time::SystemTime) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

#[test]
fn a_same_size_edit_in_the_index_second_is_seen() {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    let second = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    git(dir, &["init", "--quiet", "-b", "main"]);
    // The change time moves with any edit; the bug is where it can't tell.
    git(dir, &["config", "core.trustctime", "false"]);
    write(dir, "a.txt", "1\n");
    touch(&dir.join("a.txt"), second);
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "--quiet", "-m", "init"]);
    // The index was written in the second the file was.
    touch(&dir.join(".git/index"), second);
    let before = green::tree_id(dir).unwrap();

    write(dir, "a.txt", "2\n");
    touch(&dir.join("a.txt"), second);
    let after = green::tree_id(dir).unwrap();

    assert_ne!(before, after);
}
