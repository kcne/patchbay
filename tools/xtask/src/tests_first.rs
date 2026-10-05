//! The tests-first rule: a PR that changes a crate's `src/` changes its tests too.
//! CI skips the check for PRs labelled `no-tests-needed`.

use std::path::PathBuf;

use crate::workspace::Member;

/// One file changed by the PR, with the text of its added and removed lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: PathBuf,
    pub lines: Vec<String>,
}

/// Names of members whose `src/` changed without any test change in the same member.
pub fn untested_crates<'a>(members: &'a [Member], changed: &[ChangedFile]) -> Vec<&'a str> {
    let _ = (members, changed);
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn members() -> Vec<Member> {
        ["pb-core", "pb-proto", "pb-git"]
            .into_iter()
            .map(|name| Member {
                name: name.into(),
                dir: format!("crates/{name}").into(),
                license: None,
                internal_deps: vec![],
            })
            .collect()
    }

    fn file(path: &str, lines: &[&str]) -> ChangedFile {
        ChangedFile {
            path: path.into(),
            lines: lines.iter().map(|l| l.to_string()).collect(),
        }
    }

    fn code_change(path: &str) -> ChangedFile {
        file(path, &["pub fn branch_name() -> String {", "}"])
    }

    #[test]
    fn pr_without_tests_fails_check() {
        let changed = [code_change("crates/pb-git/src/lib.rs")];

        let members = members();
        let untested = untested_crates(&members, &changed);

        assert_eq!(untested, ["pb-git"]);
    }

    #[test]
    fn change_under_tests_dir_counts_as_test() {
        let changed = [
            code_change("crates/pb-git/src/lib.rs"),
            code_change("crates/pb-git/tests/x.rs"),
        ];

        let members = members();
        let untested = untested_crates(&members, &changed);

        assert!(untested.is_empty());
    }

    #[test]
    fn snapshot_change_counts_as_test() {
        let changed = [
            code_change("crates/pb-proto/src/lib.rs"),
            file("crates/pb-proto/src/snapshots/a.snap", &["{}"]),
        ];

        let members = members();
        let untested = untested_crates(&members, &changed);

        assert!(untested.is_empty());
    }

    #[test]
    fn test_attribute_line_counts_as_test() {
        let members = members();

        for marker in ["#[test]", "    #[tokio::test]", "proptest! {"] {
            let changed = [
                code_change("crates/pb-git/src/lib.rs"),
                file("crates/pb-git/src/branch.rs", &[marker]),
            ];

            let untested = untested_crates(&members, &changed);

            assert!(untested.is_empty(), "{marker} should count as a test");
        }
    }

    #[test]
    fn change_outside_src_needs_no_test() {
        let changed = [file("crates/pb-git/Cargo.toml", &["tempfile = \"3\""])];

        let members = members();
        let untested = untested_crates(&members, &changed);

        assert!(untested.is_empty());
    }

    #[test]
    fn test_in_another_crate_does_not_count() {
        let changed = [
            code_change("crates/pb-git/src/lib.rs"),
            code_change("crates/pb-core/tests/x.rs"),
        ];

        let members = members();
        let untested = untested_crates(&members, &changed);

        assert_eq!(untested, ["pb-git"]);
    }
}
