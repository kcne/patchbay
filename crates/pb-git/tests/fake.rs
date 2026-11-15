//! `FakeGit` and `FakeRestorePoints` (feature `fake`) record calls like the real ones (#126, #169).

use std::path::Path;

use pb_core::{Branch, CommitSha, PatchId};
use pb_git::{
    Diff, FakeGit, FakeRestorePoints, Git, GitError, Removed, RestorePointCall, RestorePointName,
    RestorePoints, RunBoundary,
};
use uuid::Uuid;

/// A cap no test diff reaches.
const BIG: u64 = 1 << 30;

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
fn fake_remove_worktree_forgets_the_worktree_and_its_branch() {
    let git = FakeGit::new();
    let repo = Path::new("/code/api");
    let branch = Branch::new("pb/a");
    git.create_worktree(repo, &branch, Path::new("/wt/a"))
        .unwrap();

    let removed = git
        .remove_worktree(repo, Path::new("/wt/a"), &branch, Path::new("/wt"))
        .unwrap();
    let again = git
        .remove_worktree(repo, Path::new("/wt/a"), &branch, Path::new("/wt"))
        .unwrap();

    assert_eq!(removed, Removed::All);
    assert_eq!(again, Removed::All);
    assert!(git.created().is_empty());
    assert!(!git.branch_exists(repo, &branch).unwrap());
    assert_eq!(
        git.unfinished_work(Path::new("/repo"), Path::new("/wt/a"), &branch)
            .unwrap(),
        None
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

fn name(patch: u128, run: &str, at: RunBoundary) -> RestorePointName {
    RestorePointName {
        patch: PatchId::from_uuid(Uuid::from_u128(patch)),
        run: match run.parse() {
            Ok(run) => run,
            Err(error) => panic!("run key {run}: {error}"),
        },
        at,
    }
}

#[test]
fn fake_restore_points_record_calls() {
    let points = FakeRestorePoints::new();
    let start = name(1, "p1/impl#1", RunBoundary::Start);
    let end = name(1, "p1/impl#1", RunBoundary::End);
    let replaced = name(1, "p1/impl#1", RunBoundary::Replaced);

    let a = points.take(&start).unwrap();
    points.change_workdir();
    let b = points.take(&end).unwrap();
    points.restore(&a, &replaced).unwrap();
    let diff = points.diff(&a, &b, BIG).unwrap();

    assert_eq!(diff, Diff::default());
    assert_eq!(
        points.calls(),
        vec![
            RestorePointCall::Take { name: start },
            RestorePointCall::Take { name: end },
            RestorePointCall::Restore {
                point: a.clone(),
                save_as: replaced,
            },
            RestorePointCall::Diff {
                from: a,
                to: b,
                cap: BIG,
            },
        ]
    );
}

#[test]
fn fake_same_tree_gives_the_same_commit() {
    let points = FakeRestorePoints::new();
    let start = name(1, "p1/impl#1", RunBoundary::Start);
    let end = name(1, "p1/impl#1", RunBoundary::End);

    let a = points.take(&start).unwrap();
    let again = points.take(&end).unwrap();
    points.change_workdir();
    let changed = points.take(&end).unwrap();

    assert_eq!(again, a);
    assert_ne!(changed, a);
    assert_eq!(a.as_str().len(), 40);
    assert_eq!(points.point(&start), Some(a));
    assert_eq!(points.point(&end), Some(changed));
}

#[test]
fn fake_restore_saves_the_replaced_state_and_goes_back() {
    let points = FakeRestorePoints::new();
    let start = name(1, "p1/impl#1", RunBoundary::Start);
    let replaced = name(1, "p1/impl#1", RunBoundary::Replaced);
    let a = points.take(&start).unwrap();
    points.change_workdir();

    let saved = points.restore(&a, &replaced).unwrap();
    let after = points
        .take(&name(1, "p1/impl#2", RunBoundary::Start))
        .unwrap();

    assert_ne!(saved, a);
    assert_eq!(points.point(&replaced), Some(saved.clone()));
    assert_eq!(after, a);
    points
        .restore(&saved, &name(1, "p1/impl#2", RunBoundary::Replaced))
        .unwrap();
    assert_eq!(
        points
            .take(&name(1, "p1/impl#2", RunBoundary::End))
            .unwrap(),
        saved
    );
}

#[test]
fn fake_restore_keeps_the_first_replaced_point() {
    let points = FakeRestorePoints::new();
    let start = name(1, "p1/impl#1", RunBoundary::Start);
    let replaced = name(1, "p1/impl#2", RunBoundary::Replaced);
    let a = points.take(&start).unwrap();
    points.change_workdir();
    let first = points.restore(&a, &replaced).unwrap();
    points.change_workdir();

    let again = points.restore(&a, &replaced).unwrap();

    assert_eq!(again, first);
    assert_eq!(points.point(&replaced), Some(first));
}

#[test]
fn fake_restore_to_an_unknown_point_fails_and_changes_nothing() {
    let points = FakeRestorePoints::new();
    let start = name(1, "p1/impl#1", RunBoundary::Start);
    let a = points.take(&start).unwrap();
    points.change_workdir();
    let b = points.take(&start).unwrap();

    let result = points.restore(
        &CommitSha::new("f".repeat(40)),
        &name(1, "p1/impl#1", RunBoundary::Replaced),
    );

    assert!(
        matches!(&result, Err(GitError::RestorePointIncomplete { .. })),
        "{result:?}"
    );
    assert_eq!(points.take(&start).unwrap(), b);
    assert_ne!(b, a);
}

#[test]
fn fake_removal_drops_only_that_patchs_points() {
    let points = FakeRestorePoints::new();
    let a_start = name(1, "p1/impl#1", RunBoundary::Start);
    let a_child = name(1, "p1/research#1/reader.2#1", RunBoundary::End);
    let b_start = name(2, "p1/impl#1", RunBoundary::Start);
    for point in [&a_start, &a_child, &b_start] {
        points.take(point).unwrap();
    }
    let calls = points.calls();

    points.remove_restore_points(&a_start.patch);

    assert_eq!(points.point(&a_start), None);
    assert_eq!(points.point(&a_child), None);
    assert!(points.point(&b_start).is_some());
    assert_eq!(points.calls(), calls);
}

#[test]
fn fake_create_again_at_its_own_path_returns_it() {
    let git = FakeGit::new();
    let repo = Path::new("/code/api");
    let first = git
        .create_worktree(repo, &Branch::new("pb/a"), Path::new("/wt/a"))
        .unwrap();

    let again = git
        .create_worktree(repo, &Branch::new("pb/a"), Path::new("/wt/a"))
        .unwrap();

    assert_eq!(again, first);
    assert_eq!(git.created(), vec![first]);
}

#[test]
fn fake_diff_to_the_workdir_is_empty_until_the_workdir_changes_and_records_the_call() {
    let points = FakeRestorePoints::new();
    let a = points
        .take(&name(1, "p1/impl#1", RunBoundary::Start))
        .unwrap();

    let same = points.diff_to_workdir(&a, BIG).unwrap();
    points.change_workdir();
    let changed = points.diff_to_workdir(&a, BIG).unwrap();
    let cut = points.diff_to_workdir(&a, 3).unwrap();

    assert_eq!(same, Diff::default());
    assert_eq!(changed.files.len(), 1);
    assert!(!changed.cut);
    assert!(cut.cut && cut.unified.len() <= 3, "{cut:?}");
    assert_eq!(cut.files, changed.files);
    assert!(
        points
            .calls()
            .contains(&RestorePointCall::DiffToWorkdir { from: a, cap: BIG })
    );
}

#[test]
fn fake_diff_to_the_workdir_from_an_unknown_point_fails() {
    let points = FakeRestorePoints::new();

    let result = points.diff_to_workdir(&CommitSha::new("f".repeat(40)), BIG);

    assert!(matches!(
        result,
        Err(GitError::RestorePointIncomplete { .. })
    ));
}
