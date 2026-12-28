//! The gate and the test locks against a real throwaway git repository.

// unwrap is fine in tests, helpers included.
#![allow(clippy::unwrap_used)]

use std::cell::Cell;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;
use xtask::gate::{self, Outcome};
use xtask::lock;

const FILE: &str = "crates/pb-git/tests/diff.rs";

const TESTS: &str = r#"
fn helper() -> u32 {
    1
}

#[test]
fn a_diff_is_empty() {
    assert_eq!(helper(), 1);
}

mod nested {
    #[tokio::test(start_paused = true)]
    async fn a_diff_waits() {
        assert!(true);
    }
}

proptest! {
    #[test]
    fn a_diff_of_anything(n in 0..10u32) {
        prop_assert!(n < 10);
    }
}
"#;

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
    write(dir.path(), ".gitignore", "target/\n.work/\n");
    write(dir.path(), FILE, TESTS);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "--quiet", "-m", "init"]);
    git(
        dir.path(),
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    dir
}

/// Runs the gate with checks that end in `passes`; returns how it ended and
/// whether the checks ran.
fn gate_with(dir: &Path, passes: bool) -> (Outcome, bool) {
    let ran = Cell::new(false);
    let outcome = gate::run(
        dir,
        || Ok(true),
        || {
            ran.set(true);
            Ok(passes)
        },
    )
    .unwrap();
    (outcome, ran.get())
}

/// Locks `name`, rewrites the test file and returns what the gate says.
fn gate_after_edit(name: &str, from: &str, to: &str) -> (Outcome, bool) {
    let repo = repo();
    lock::lock(repo.path(), &[name.to_string()]).unwrap();
    assert!(TESTS.contains(from), "{from}");
    write(repo.path(), FILE, &TESTS.replacen(from, to, 1));
    gate_with(repo.path(), true)
}

fn broken_lines(outcome: Outcome) -> Vec<String> {
    match outcome {
        Outcome::LocksBroken(lines) => lines,
        other => panic!("expected broken locks, got {other:?}"),
    }
}

#[test]
fn a_tree_that_passed_is_not_checked_again() {
    let repo = repo();
    assert_eq!(gate_with(repo.path(), true), (Outcome::Passed, true));

    let again = gate_with(repo.path(), true);

    assert_eq!(again, (Outcome::AlreadyPassed, false));
}

#[test]
fn a_changed_file_is_checked_again() {
    let repo = repo();
    gate_with(repo.path(), true);

    write(repo.path(), FILE, "// changed\n");

    assert_eq!(gate_with(repo.path(), true), (Outcome::Passed, true));
}

#[test]
fn a_new_untracked_file_is_checked_again() {
    let repo = repo();
    gate_with(repo.path(), true);

    write(repo.path(), "crates/pb-git/src/new.rs", "// new\n");

    assert_eq!(gate_with(repo.path(), true), (Outcome::Passed, true));
}

#[test]
fn a_failed_gate_records_nothing() {
    let repo = repo();
    assert_eq!(gate_with(repo.path(), false), (Outcome::Failed, true));

    let again = gate_with(repo.path(), true);

    assert_eq!(again, (Outcome::Passed, true));
}

#[test]
fn checks_that_error_record_nothing() {
    let repo = repo();
    gate::run(repo.path(), || Ok(true), || anyhow::bail!("no just")).unwrap_err();

    assert_eq!(gate_with(repo.path(), true), (Outcome::Passed, true));
}

#[test]
fn a_moved_merge_base_is_checked_again() {
    let repo = repo();
    let dir = repo.path();
    git(dir, &["commit", "--quiet", "--allow-empty", "-m", "ahead"]);
    gate_with(dir, true);

    git(dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);

    assert_eq!(gate_with(dir, true), (Outcome::Passed, true));
}

#[test]
fn a_file_edited_during_the_checks_is_not_recorded() {
    let repo = repo();
    let dir = repo.path();
    gate::run(
        dir,
        || Ok(true),
        || {
            write(dir, "crates/pb-git/src/late.rs", "// late\n");
            Ok(true)
        },
    )
    .unwrap();

    assert_eq!(gate_with(dir, true), (Outcome::Passed, true));
    std::fs::remove_file(dir.join("crates/pb-git/src/late.rs")).unwrap();
    assert_eq!(gate_with(dir, true), (Outcome::Passed, true));
}

#[test]
fn a_passed_tree_with_wrong_commits_fails_the_gate() {
    let repo = repo();
    gate_with(repo.path(), true);

    // Committing the work leaves the tree as it was, but not the commits.
    let wrong = gate::run(repo.path(), || Ok(false), || panic!("the tree passed")).unwrap();

    assert_eq!(wrong, Outcome::Failed);
    assert_eq!(
        gate_with(repo.path(), true),
        (Outcome::AlreadyPassed, false)
    );
}

#[test]
fn a_changed_locked_test_fails_the_gate() {
    let (outcome, ran) = gate_after_edit("a_diff_is_empty", "helper(), 1", "helper(), helper()");

    assert_eq!(
        broken_lines(outcome),
        [format!("{FILE}: a_diff_is_empty changed")]
    );
    assert!(!ran);
}

#[test]
fn an_ignored_or_removed_locked_test_fails_the_gate() {
    let (ignored, _) = gate_after_edit(
        "a_diff_waits",
        "async fn a_diff_waits",
        "#[ignore = \"qa: slow\"]\n    async fn a_diff_waits",
    );
    let (removed, _) = gate_after_edit("a_diff_of_anything", "fn a_diff_of_anything", "fn other");

    assert_eq!(
        broken_lines(ignored),
        [format!("{FILE}: nested::a_diff_waits gained #[ignore]")]
    );
    assert_eq!(
        broken_lines(removed),
        [format!("{FILE}: a_diff_of_anything is gone")]
    );
}

#[test]
fn a_removed_file_breaks_its_locks() {
    let repo = repo();
    lock::lock(repo.path(), &["a_diff_is_empty".into()]).unwrap();

    std::fs::remove_file(repo.path().join(FILE)).unwrap();

    assert_eq!(
        lock::broken(repo.path()).unwrap(),
        [format!("{FILE}: a_diff_is_empty is gone")]
    );
}

#[test]
fn an_edit_elsewhere_in_the_file_keeps_the_lock() {
    let (outcome, ran) = gate_after_edit(
        "a_diff_is_empty",
        "fn helper() -> u32 {\n    1",
        "fn helper() -> u32 {\n    // still one\n    2 - 1",
    );

    assert_eq!((outcome, ran), (Outcome::Passed, true));
}

#[test]
fn a_new_lock_is_checked_on_a_tree_that_passed() {
    let repo = repo();
    lock::lock(repo.path(), &["a_diff_is_empty".into()]).unwrap();
    gate_with(repo.path(), true);
    let locks = repo.path().join(".work/locks.json");
    let text = std::fs::read_to_string(&locks).unwrap();

    // The lock file is ignored, so the tree stays the one that passed.
    std::fs::write(&locks, text.replace("a_diff_is_empty", "a_diff_was")).unwrap();

    assert_eq!(broken_lines(gate_with(repo.path(), true).0).len(), 1);
}

#[test]
fn a_second_lock_keeps_the_first() {
    let repo = repo();
    lock::lock(repo.path(), &["a_diff_is_empty".into()]).unwrap();
    lock::lock(repo.path(), &["a_diff_waits".into()]).unwrap();

    write(repo.path(), FILE, "");

    assert_eq!(lock::broken(repo.path()).unwrap().len(), 2);
}

#[test]
fn a_name_that_is_no_test_locks_nothing() {
    let repo = repo();
    let names = ["a_diff_is_empty".to_string(), "helper".to_string()];

    let error = lock::lock(repo.path(), &names).unwrap_err();

    assert!(error.to_string().contains("helper"), "{error}");
    assert!(!repo.path().join(".work/locks.json").exists());
}

/// Locks `t` in a file of `before`, rewrites the file to `after` and returns
/// the broken locks.
fn broken_after(before: &str, after: &str) -> Vec<String> {
    let repo = repo();
    write(repo.path(), FILE, before);
    lock::lock(repo.path(), &["t".into()]).unwrap();
    write(repo.path(), FILE, after);
    lock::broken(repo.path()).unwrap()
}

#[test]
fn a_method_chain_split_over_lines_keeps_the_lock() {
    let broken = broken_after(
        "#[test]\nfn t() -> Option<()> {\n    a()?.b()\n}\n",
        "#[test]\nfn t() -> Option<()> {\n    a()?\n        .b()\n}\n",
    );

    assert_eq!(broken, Vec::<String>::new());
}

#[test]
fn a_call_wrapped_with_a_trailing_comma_keeps_the_lock() {
    let broken = broken_after(
        "#[test]\nfn t() {\n    a(1, 2);\n}\n",
        "#[test]\nfn t() {\n    a(\n        1,\n        2,\n    );\n}\n",
    );

    assert_eq!(broken, Vec::<String>::new());
}

/// rustfmt drops the braces of the match arm, so a lock on this test could
/// not outlive `cargo fmt`.
#[test]
fn a_test_that_cargo_fmt_would_change_is_not_locked() {
    let repo = repo();
    let unformatted = "#[test]\nfn t() {\n    match 1 {\n        _ => { a() }\n    }\n}\n";
    write(repo.path(), FILE, unformatted);

    let error = lock::lock(repo.path(), &["t".into()]).unwrap_err();

    assert!(error.to_string().contains("cargo fmt"), "{error}");
    assert!(!repo.path().join(".work/locks.json").exists());
}

#[test]
fn a_helper_that_only_mentions_tests_is_not_locked() {
    for attribute in [
        "/// A helper for the tests.",
        "#[cfg(test)]",
        "#[doc = \"test\"]",
        "#[test_only]",
    ] {
        let repo = repo();
        write(repo.path(), FILE, &format!("{attribute}\nfn t() {{}}\n"));

        let error = lock::lock(repo.path(), &["t".into()]).unwrap_err();

        assert!(error.to_string().contains("no test named t"), "{error}");
    }
}

#[test]
fn a_name_given_twice_is_locked_once() {
    let repo = repo();
    let name = "a_diff_is_empty".to_string();

    lock::lock(repo.path(), &[name.clone(), name]).unwrap();
    write(repo.path(), FILE, "");

    assert_eq!(lock::broken(repo.path()).unwrap().len(), 1);
}
