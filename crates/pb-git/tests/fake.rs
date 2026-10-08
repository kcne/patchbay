//! `FakeGit` and `FakeRestorePoints` (feature `fake`) record calls like the real ones (#126, #143).

use std::path::Path;

use pb_core::Branch;
use pb_git::{FakeGit, FakeRestorePoints, Git, GitError, RestorePointCall, RestorePoints};

#[test]
fn fake_records_created_worktrees() {
    let git = FakeGit::new();
    let repo = Path::new("/code/api");

    let a = git
        .create_worktree(repo, &Branch::new("pb/a"), Path::new("/wt/a"))
        .unwrap();
    let b = git
        .create_worktree(repo, &Branch::new("pb/b"), Path::new("/wt/b"))
        .unwrap();
    let again = git.create_worktree(repo, &Branch::new("pb/a"), Path::new("/wt/a2"));

    assert_eq!(git.created(), vec![a.clone(), b.clone()]);
    assert_eq!(a.path, Path::new("/wt/a"));
    assert_eq!(a.branch, Branch::new("pb/a"));
    assert_eq!(b.path, Path::new("/wt/b"));
    assert!(
        matches!(&again, Err(GitError::BranchExists { branch, .. }) if branch.as_str() == "pb/a"),
        "{again:?}"
    );
}

#[test]
fn qa_fake_failed_create_is_not_recorded() {
    let git = FakeGit::new();
    let repo = Path::new("/code/api");
    git.create_worktree(repo, &Branch::new("pb/a"), Path::new("/wt/a"))
        .unwrap();

    let _ = git.create_worktree(repo, &Branch::new("pb/a"), Path::new("/wt/b"));

    assert_eq!(git.created().len(), 1);
}

#[test]
fn qa_fake_base_is_a_full_sha() {
    let git = FakeGit::new();

    let w = git
        .create_worktree(Path::new("/r"), &Branch::new("pb/a"), Path::new("/wt/a"))
        .unwrap();

    assert_eq!(w.base.as_str().len(), 40);
    assert!(w.base.as_str().chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn fake_restore_points_record_calls() {
    let points = FakeRestorePoints::new();

    let a = points.snapshot().unwrap();
    let again = points.snapshot().unwrap();
    points.change_workdir();
    let b = points.snapshot().unwrap();
    let replaced = points.restore(&a).unwrap();
    let stats = points.diff_stat(&a, &b).unwrap();

    assert_eq!(again, a);
    assert_ne!(b, a);
    assert_eq!(replaced, b);
    assert!(stats.is_empty());
    assert_eq!(
        points.calls(),
        vec![
            RestorePointCall::Snapshot,
            RestorePointCall::Snapshot,
            RestorePointCall::Snapshot,
            RestorePointCall::Restore { to: a.clone() },
            RestorePointCall::DiffStat { a, b },
        ]
    );
}

#[test]
fn qa_fake_restore_points_mirror_the_real_sequences() {
    let points = FakeRestorePoints::new();
    let a = points.snapshot().unwrap();

    // Restoring to the current point records nothing new, like the real one.
    assert_eq!(points.restore(&a).unwrap(), a);
    points.change_workdir();
    let b = points.snapshot().unwrap();
    let replaced = points.restore(&a).unwrap();
    // Back at A's tree after a restore: a new point, since only the latest is reused.
    let after = points.snapshot().unwrap();

    assert_eq!(replaced, b);
    assert_eq!(after.tree, a.tree);
    assert_ne!(after.commit, a.commit);
    assert_eq!(points.snapshot().unwrap(), after);
}

#[test]
fn fake_restore_point_from_its_commit() {
    let points = FakeRestorePoints::new();
    let a = points.snapshot().unwrap();
    points.change_workdir();
    points.snapshot().unwrap();

    let found = points.restore_point(a.commit.as_str()).unwrap();
    let unknown = points.restore_point(&"f".repeat(40));

    assert_eq!(found, a);
    assert!(
        matches!(&unknown, Err(GitError::UnknownRestorePoint { .. })),
        "{unknown:?}"
    );
}

#[test]
fn qa_fake_restore_point_finds_the_replaced_point_and_records_no_call() {
    let points = FakeRestorePoints::new();
    let a = points.snapshot().unwrap();
    points.change_workdir();
    let replaced = points.restore(&a).unwrap();
    let calls = points.calls();

    let found = points.restore_point(replaced.commit.as_str()).unwrap();

    assert_eq!(found, replaced);
    assert_eq!(points.calls(), calls);
}
