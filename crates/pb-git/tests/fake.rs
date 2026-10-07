//! `FakeGit` (feature `fake`) records worktrees like the real one creates them (#126).

use std::path::Path;

use pb_core::Branch;
use pb_git::{FakeGit, Git, GitError};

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
