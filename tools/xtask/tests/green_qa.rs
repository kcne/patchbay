//! qa: the green mark and the selection against a real throwaway repository.

// unwrap is fine in tests, helpers included.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

use tempfile::TempDir;
use xtask::green;
use xtask::touched::{Selection, nextest_args, select};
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
    write(dir.path(), "crates/pb-git/tests/old.rs", "// 1\n");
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

fn selection_since(dir: &Path, green: &str) -> Selection {
    let changed = green::changed_since(dir, green).unwrap().unwrap();
    select(&members(), &changed)
}

/// nextest fails the whole run ("no binary IDs matched this", exit 94) when a
/// `binary_id(=…)` names a test binary that does not exist, so a deleted test
/// file must never become a binary in the selection.
#[test]
#[ignore = "qa: a deleted tests/<name>.rs selects binary_id(=crate::name), nextest exits 94 and the hook never goes green"]
fn qa_a_deleted_tests_file_names_no_binary() {
    let repo = repo();
    let dir = repo.path();
    let green_tree = green::tree_id(dir).unwrap();

    std::fs::remove_file(dir.join("crates/pb-git/tests/old.rs")).unwrap();

    let selection = selection_since(dir, &green_tree);
    assert!(
        !selection
            .binaries
            .contains(&("pb-git".to_string(), "old".to_string())),
        "{selection:?}"
    );
}

#[test]
#[ignore = "qa: a renamed tests file selects the old binary too, which nextest rejects (exit 94)"]
fn qa_a_renamed_tests_file_names_only_the_new_binary() {
    let repo = repo();
    let dir = repo.path();
    let green_tree = green::tree_id(dir).unwrap();

    std::fs::rename(
        dir.join("crates/pb-git/tests/old.rs"),
        dir.join("crates/pb-git/tests/new.rs"),
    )
    .unwrap();

    let args = nextest_args(&selection_since(dir, &green_tree)).join(" ");
    assert!(!args.contains("pb-git::old"), "{args}");
}

#[test]
#[ignore = "qa: diff-tree quotes non-ASCII paths (\"crates/…\"), so the change selects no crate"]
fn qa_a_non_ascii_file_name_selects_its_crate() {
    let repo = repo();
    let dir = repo.path();
    let green_tree = green::tree_id(dir).unwrap();

    write(dir, "crates/pb-git/tests/fixtures/naïve.txt", "x\n");

    assert_eq!(selection_since(dir, &green_tree).crates, ["pb-git"]);
}

#[test]
fn qa_a_mark_with_trailing_whitespace_or_empty_reads_as_expected() {
    let repo = repo();
    let dir = repo.path();
    let tree = green::tree_id(dir).unwrap();

    std::fs::write(green::mark_path(dir).unwrap(), format!("  {tree}\n\n")).unwrap();
    assert_eq!(green::read_mark(dir).unwrap(), Some(tree));

    std::fs::write(green::mark_path(dir).unwrap(), "\n").unwrap();
    assert_eq!(green::read_mark(dir).unwrap(), None);
}

#[test]
fn qa_a_garbage_mark_falls_back() {
    let repo = repo();
    let dir = repo.path();

    assert_eq!(green::changed_since(dir, "not-a-tree").unwrap(), None);
    // A commit id instead of a tree still names the same files.
    write(dir, "crates/pb-proto/src/lib.rs", "// 2\n");
    let changed = green::changed_since(dir, "HEAD").unwrap().unwrap();
    assert_eq!(changed, [Path::new("crates/pb-proto/src/lib.rs")]);
}

#[test]
fn qa_a_staged_but_unsaved_index_state_does_not_hide_the_working_file() {
    let repo = repo();
    let dir = repo.path();
    write(dir, "crates/pb-git/src/lib.rs", "// staged\n");
    git(dir, &["add", "-A"]);
    let green_tree = green::tree_id(dir).unwrap();

    // Working file moves on, index still holds the staged version.
    write(dir, "crates/pb-git/src/lib.rs", "// working\n");

    assert_eq!(selection_since(dir, &green_tree).crates, ["pb-git"]);
}

#[test]
fn qa_a_deleted_file_since_green_selects_its_crate() {
    let repo = repo();
    let dir = repo.path();
    let green_tree = green::tree_id(dir).unwrap();

    std::fs::remove_file(dir.join("crates/pb-proto/src/lib.rs")).unwrap();

    assert_eq!(selection_since(dir, &green_tree).crates, ["pb-proto"]);
}

#[test]
fn qa_ignored_files_at_any_depth_are_not_a_change() {
    let repo = repo();
    let dir = repo.path();
    let green_tree = green::tree_id(dir).unwrap();

    write(dir, "crates/pb-git/target/debug/x", "ignored\n");
    write(dir, "target/debug/y", "ignored\n");

    // `target/` in .gitignore matches at any depth.
    assert_eq!(selection_since(dir, &green_tree), Selection::default());
}

#[test]
fn qa_tree_id_works_with_no_commit_and_no_index() {
    let dir = TempDir::new().unwrap();
    git(dir.path(), &["init", "--quiet", "-b", "main"]);
    write(dir.path(), "crates/pb-git/src/lib.rs", "// 1\n");

    let tree = green::tree_id(dir.path()).unwrap();
    assert!(
        !dir.path().join(".git/index").exists(),
        "the real index was created"
    );
    write(dir.path(), "crates/pb-git/src/lib.rs", "// 2\n");
    assert_eq!(selection_since(dir.path(), &tree).crates, ["pb-git"]);
}

#[test]
fn qa_tree_id_leaves_no_temp_index_behind() {
    let repo = repo();
    let dir = repo.path();
    green::tree_id(dir).unwrap();

    let leftovers: Vec<_> = std::fs::read_dir(dir.join(".git"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("patchbay-index")
        })
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn qa_the_mark_survives_a_rewrite_and_leaves_no_tmp() {
    let repo = repo();
    let dir = repo.path();
    green::write_mark(dir, "aaa").unwrap();
    green::write_mark(dir, "bbb").unwrap();

    assert_eq!(green::read_mark(dir).unwrap().as_deref(), Some("bbb"));
    assert!(
        !green::mark_path(dir)
            .unwrap()
            .with_extension("tmp")
            .exists()
    );
}
