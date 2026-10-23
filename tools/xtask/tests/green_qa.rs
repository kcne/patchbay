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

// qa round 2: the `--name-status -z` parsing in `changed_since_main`.

#[test]
fn qa_a_merge_conflict_on_the_branch_selects_the_conflicted_crate() {
    let repo = repo();
    let dir = repo.path();
    git(dir, &["checkout", "--quiet", "-b", "topic"]);
    write(dir, "crates/pb-proto/src/lib.rs", "// topic\n");
    git(dir, &["commit", "--quiet", "-am", "topic"]);
    git(dir, &["checkout", "--quiet", "main"]);
    write(dir, "crates/pb-proto/src/lib.rs", "// main\n");
    git(dir, &["commit", "--quiet", "-am", "main"]);
    git(dir, &["checkout", "--quiet", "topic"]);
    let merged = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["merge", "--quiet", "main"])
        .output()
        .unwrap();
    assert!(!merged.status.success(), "expected a conflict");

    let changed = green::changed_since_main(dir).unwrap();
    assert_eq!(select(&members(), &changed).crates, ["pb-proto"]);
}

#[test]
fn qa_untracked_names_with_newlines_and_non_ascii_select_their_crate() {
    let repo = repo();
    let dir = repo.path();
    git(dir, &["checkout", "--quiet", "-b", "topic"]);
    write(dir, "crates/pb-git/src/a\nb.rs", "// 1\n");
    write(dir, "crates/pb-proto/src/ü.rs", "// 1\n");

    let changed = green::changed_since_main(dir).unwrap();
    assert!(
        changed.contains(&"crates/pb-git/src/a\nb.rs".into()),
        "{changed:?}"
    );
    assert_eq!(select(&members(), &changed).crates, ["pb-git", "pb-proto"]);
}

#[test]
fn qa_a_tests_file_deleted_and_another_edited_since_green_runs_the_crate_once() {
    let repo = repo();
    let dir = repo.path();
    write(dir, "crates/pb-git/tests/kept.rs", "// 1\n");
    let green_tree = green::tree_id(dir).unwrap();

    std::fs::remove_file(dir.join("crates/pb-git/tests/old.rs")).unwrap();
    write(dir, "crates/pb-git/tests/kept.rs", "// 2\n");

    let selection = selection_since(dir, &green_tree);
    assert_eq!(selection.crates, ["pb-git"]);
    assert!(selection.binaries.is_empty(), "{selection:?}");
    assert_eq!(nextest_args(&selection), ["--package", "pb-git"]);
}

#[test]
fn qa_a_tests_file_only_removed_from_the_index_names_no_gone_binary() {
    let repo = repo();
    let dir = repo.path();
    git(dir, &["checkout", "--quiet", "-b", "topic"]);
    git(
        dir,
        &["rm", "--quiet", "--cached", "crates/pb-git/tests/old.rs"],
    );

    let changed = green::changed_since_main(dir).unwrap();
    let args = nextest_args(&select(&members(), &changed)).join(" ");
    assert!(!args.contains("binary_id"), "{args}");
}

/// `git gc` prunes an unreachable green tree's objects one by one, so a
/// subtree can go while the root stays.
#[test]
fn qa_a_green_tree_missing_a_subtree_falls_back() {
    let repo = repo();
    let dir = repo.path();
    write(dir, "crates/pb-git/src/new.rs", "// 1\n");
    let green_tree = green::tree_id(dir).unwrap();
    let subtree = Command::new("git")
        .current_dir(dir)
        .args(["rev-parse", &format!("{green_tree}:crates/pb-git/src")])
        .output()
        .unwrap();
    let subtree = String::from_utf8(subtree.stdout).unwrap();
    let (fanout, rest) = subtree.trim().split_at(2);
    std::fs::remove_file(dir.join(".git/objects").join(fanout).join(rest)).unwrap();

    write(dir, "crates/pb-git/src/new.rs", "// 2\n");

    assert_eq!(green::changed_since(dir, &green_tree).unwrap(), None);
}
