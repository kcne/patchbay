//! Tests first: a PR that changes a crate's `src/` must also change a test
//! in that crate. CI skips this check for PRs labelled `no-tests-needed`.

use std::path::{Path, PathBuf};

use crate::workspace::Member;

/// One file in a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: PathBuf,
    /// The diff adds a test attribute or macro to this file.
    pub adds_test: bool,
}

/// Parses `git diff --unified=0` output into the files it touches.
pub fn parse_diff(diff: &str) -> Vec<FileChange> {
    let mut changes: Vec<FileChange> = Vec::new();
    for line in diff.lines() {
        if let Some(paths) = line.strip_prefix("diff --git a/") {
            // "a/<old> b/<new>": keep the new path.
            let path = paths.rsplit_once(" b/").map_or(paths, |(_, new)| new);
            changes.push(FileChange {
                path: path.into(),
                adds_test: false,
            });
        } else if line.starts_with('+')
            && !line.starts_with("+++")
            && TEST_MARKERS.iter().any(|marker| line.contains(marker))
            && let Some(change) = changes.last_mut()
        {
            change.adds_test = true;
        }
    }
    changes
}

/// Members whose `src/` changed while none of their tests did.
pub fn crates_missing_tests<'a>(members: &'a [Member], changes: &[FileChange]) -> Vec<&'a str> {
    members
        .iter()
        .filter(|member| {
            let src = member.dir.join("src");
            let changed_src = changes
                .iter()
                .any(|c| c.path.starts_with(&src) && !is_test_file(&c.path));
            let changed_test = changes
                .iter()
                .any(|c| c.path.starts_with(&member.dir) && (c.adds_test || is_test_file(&c.path)));
            changed_src && !changed_test
        })
        .map(|member| member.name.as_str())
        .collect()
}

/// Lines that add a test.
const TEST_MARKERS: &[&str] = &["#[test]", "#[tokio::test", "#[gpui::test", "proptest!"];

/// Files under `tests/` or `snapshots/`, `tests.rs`, `*_tests.rs` and `.snap` files.
fn is_test_file(path: &Path) -> bool {
    let in_test_dir = path
        .components()
        .any(|c| c.as_os_str() == "tests" || c.as_os_str() == "snapshots");
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    in_test_dir
        || file_name == "tests.rs"
        || file_name.ends_with("_tests.rs")
        || file_name.ends_with(".snap")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn members() -> Vec<Member> {
        ["pb-core", "pb-proto"]
            .iter()
            .map(|name| Member {
                name: name.to_string(),
                dir: format!("crates/{name}").into(),
                license: None,
                internal_deps: vec![],
            })
            .collect()
    }

    fn file(path: &str, adds_test: bool) -> FileChange {
        FileChange {
            path: path.into(),
            adds_test,
        }
    }

    #[test]
    fn pr_without_tests_fails_check() {
        let diff = "\
diff --git a/crates/pb-core/src/lib.rs b/crates/pb-core/src/lib.rs
--- a/crates/pb-core/src/lib.rs
+++ b/crates/pb-core/src/lib.rs
@@ -1,0 +2,3 @@
+pub fn track() -> u32 {
+    1
+}
";
        let changes = parse_diff(diff);

        assert_eq!(crates_missing_tests(&members(), &changes), ["pb-core"]);
    }

    #[test]
    fn inline_test_counts_as_a_test_change() {
        let diff = "\
diff --git a/crates/pb-core/src/track.rs b/crates/pb-core/src/track.rs
--- a/crates/pb-core/src/track.rs
+++ b/crates/pb-core/src/track.rs
@@ -1,0 +2,4 @@
+pub fn track() -> u32 { 1 }
+#[cfg(test)]
+mod tests {
+    #[test]
";
        let changes = parse_diff(diff);

        assert_eq!(changes, [file("crates/pb-core/src/track.rs", true)]);
        assert!(crates_missing_tests(&members(), &changes).is_empty());
    }

    #[test]
    fn tests_dir_and_snapshots_count_as_test_changes() {
        let changes = [
            file("crates/pb-core/src/lib.rs", false),
            file("crates/pb-core/tests/decider.rs", false),
            file("crates/pb-proto/src/lib.rs", false),
            file("crates/pb-proto/src/snapshots/schema.snap", false),
        ];

        assert!(crates_missing_tests(&members(), &changes).is_empty());
    }

    #[test]
    fn test_change_in_another_crate_does_not_count() {
        let changes = [
            file("crates/pb-core/src/lib.rs", false),
            file("crates/pb-proto/tests/rpc.rs", false),
        ];

        assert_eq!(crates_missing_tests(&members(), &changes), ["pb-core"]);
    }

    #[test]
    fn changes_outside_src_need_no_tests() {
        let changes = [
            file("crates/pb-core/Cargo.toml", false),
            file("ARCHITECTURE.md", false),
        ];

        assert!(crates_missing_tests(&members(), &changes).is_empty());
    }
}
