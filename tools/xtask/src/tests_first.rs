//! The tests-first rule: a PR that changes a crate's `src/` changes its tests too.
//! CI skips the check for PRs labelled `no-tests-needed`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::workspace::Member;

/// One file changed by the PR, with the text of its added and removed lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: PathBuf,
    pub lines: Vec<String>,
}

/// Text on a changed line that marks it as test code. The attributes are
/// prefixes so argument forms such as `#[tokio::test(start_paused = true)]` count.
const TEST_MARKERS: &[&str] = &["#[test", "#[tokio::test", "#[gpui::test", "proptest!"];

/// Names of members whose `src/` changed without any test change in the same member.
pub fn untested_crates<'a>(members: &'a [Member], changed: &[ChangedFile]) -> Vec<&'a str> {
    members
        .iter()
        .filter(|m| {
            let in_member: Vec<&ChangedFile> = changed
                .iter()
                .filter(|file| file.path.starts_with(&m.dir))
                .collect();
            let src_changed = in_member
                .iter()
                .any(|file| file.path.starts_with(m.dir.join("src")));
            let tests_changed = in_member.iter().any(|file| is_test_change(m, file));
            src_changed && !tests_changed
        })
        .map(|m| m.name.as_str())
        .collect()
}

/// Reads the output of `git diff --unified=0` into one [`ChangedFile`] per file
/// with content changes. Binary files and pure renames carry no lines and are skipped.
pub fn parse_diff(diff: &str) -> Vec<ChangedFile> {
    let mut files: Vec<ChangedFile> = Vec::new();
    let mut in_header = false;
    let mut old_path: Option<&str> = None;

    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            in_header = true;
            old_path = None;
        } else if in_header {
            // git ends a path that contains a space with a tab.
            if let Some(path) = line.strip_prefix("--- a/") {
                old_path = Some(path.trim_end_matches('\t'));
            } else if let Some(rest) = line.strip_prefix("+++ ") {
                // A deleted file's new side is /dev/null; name it by its old path.
                let path = rest
                    .strip_prefix("b/")
                    .map(|path| path.trim_end_matches('\t'))
                    .or(old_path);
                if let Some(path) = path {
                    files.push(ChangedFile {
                        path: path.into(),
                        lines: vec![],
                    });
                }
            } else if line.starts_with("@@") {
                in_header = false;
            }
        } else if let Some(file) = files.last_mut()
            && (line.starts_with('+') || line.starts_with('-'))
        {
            file.lines.push(line[1..].to_string());
        }
    }
    files
}

/// One commit of the branch, with the files it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub id: String,
    pub files: Vec<ChangedFile>,
}

/// A member whose `src/` first changed in a commit before any commit changed its tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrcBeforeTests<'a> {
    pub member: &'a str,
    pub commit: String,
}

/// For each member whose `src/` changed, checks that a commit before the first `src/`
/// one changed its tests. `commits` run oldest first.
///
/// The red commit `/build` makes is not a `src/` change: one that changes the member's
/// tests and whose `src/` changes are only test code (inline `#[test]`s,
/// `src/**/tests.rs`) or carry a `todo!()` stub, with whatever wiring the stub needs.
pub fn src_before_tests<'a>(members: &'a [Member], commits: &[Commit]) -> Vec<SrcBeforeTests<'a>> {
    let mut wrong = Vec::new();
    for member in members {
        let mut tests_seen = false;
        for commit in commits {
            let in_member: Vec<&ChangedFile> = commit
                .files
                .iter()
                .filter(|file| file.path.starts_with(&member.dir))
                .collect();
            let src: Vec<&ChangedFile> = in_member
                .iter()
                .copied()
                .filter(|file| file.path.starts_with(member.dir.join("src")))
                .collect();
            let red_commit = in_member.iter().any(|file| is_test_change(member, file))
                && (src.iter().all(|file| is_test_change(member, file))
                    || src.iter().any(|file| is_stub(file)));
            if !src.is_empty() && !red_commit && !tests_seen {
                wrong.push(SrcBeforeTests {
                    member: member.name.as_str(),
                    commit: commit.id.clone(),
                });
                break;
            }
            // Counted only after the src check: tests in the same commit as src don't count.
            tests_seen |= in_member.iter().any(|file| is_test_change(member, file));
        }
    }
    wrong
}

/// Reads `git log -p --unified=0 --format=commit:%H` output into commits, in log order.
pub fn parse_log(log: &str) -> Vec<Commit> {
    let mut commits: Vec<(String, String)> = Vec::new();
    for line in log.lines() {
        if let Some(id) = line.strip_prefix("commit:") {
            commits.push((id.to_string(), String::new()));
        } else if let Some((_, diff)) = commits.last_mut() {
            diff.push_str(line);
            diff.push('\n');
        }
    }
    commits
        .into_iter()
        .map(|(id, diff)| Commit {
            id,
            files: parse_diff(&diff),
        })
        .collect()
}

/// The non-merge commits in `base..HEAD`, oldest first.
pub fn commits_since(root: &Path, base: &str) -> Result<Vec<Commit>> {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args([
            "log",
            "--no-merges",
            "--reverse",
            "-p",
            "--no-color",
            "--no-ext-diff",
            "--unified=0",
            // parse_diff needs a/ and b/, whatever diff.noprefix or mnemonicPrefix say.
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--format=commit:%H",
        ])
        .arg(format!("{base}..HEAD"))
        .output()
        .context("running git log")?;
    if !output.status.success() {
        bail!(
            "git log {base}..HEAD failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(parse_log(&String::from_utf8_lossy(&output.stdout)))
}

/// A changed `todo!()`: scaffolding the red tests need to compile. The rule trusts
/// it: lines carry no `+`/`-`, so a commit that changes tests and adds or replaces a
/// `todo!()` passes as red whatever else it adds, and so does code beside tests in
/// one file. It catches the commit that lands code and tests with no stub at all.
fn is_stub(file: &ChangedFile) -> bool {
    file.lines.iter().any(|line| line.contains("todo!("))
}

/// A file under `tests/`, an insta snapshot, or a line with a test attribute.
fn is_test_change(member: &Member, file: &ChangedFile) -> bool {
    file.path.starts_with(member.dir.join("tests"))
        || file.path.extension().is_some_and(|ext| ext == "snap")
        || file
            .lines
            .iter()
            .any(|line| TEST_MARKERS.iter().any(|marker| line.contains(marker)))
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

        for marker in [
            "#[test]",
            "    #[tokio::test]",
            "    #[gpui::test]",
            "proptest! {",
        ] {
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
    fn parse_diff_reads_paths_and_changed_lines() {
        let diff = "\
diff --git a/crates/pb-git/src/lib.rs b/crates/pb-git/src/lib.rs
index 1111111..2222222 100644
--- a/crates/pb-git/src/lib.rs
+++ b/crates/pb-git/src/lib.rs
@@ -1 +1,2 @@
-pub fn old() {}
+pub fn new() {}
+--- not a header
diff --git a/crates/pb-git/tests/gone.rs b/crates/pb-git/tests/gone.rs
deleted file mode 100644
--- a/crates/pb-git/tests/gone.rs
+++ /dev/null
@@ -1 +0,0 @@
-#[test]
diff --git a/design/logo.png b/design/logo.png
Binary files a/design/logo.png and b/design/logo.png differ
";

        let files = parse_diff(diff);

        assert_eq!(
            files,
            [
                file(
                    "crates/pb-git/src/lib.rs",
                    &["pub fn old() {}", "pub fn new() {}", "--- not a header"]
                ),
                file("crates/pb-git/tests/gone.rs", &["#[test]"]),
            ]
        );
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

    fn member(dir: &str, name: &str) -> Member {
        Member {
            name: name.into(),
            dir: dir.into(),
            license: None,
            internal_deps: vec![],
        }
    }

    #[test]
    fn tokio_test_with_arguments_counts_as_test() {
        let members = members();
        let changed = [
            code_change("crates/pb-git/src/lib.rs"),
            file(
                "crates/pb-git/src/actor.rs",
                &["#[tokio::test(start_paused = true)]"],
            ),
        ];

        let untested = untested_crates(&members, &changed);

        assert!(untested.is_empty(), "got {untested:?}");
    }

    #[test]
    fn no_changes_reports_nothing() {
        let members = members();

        assert!(untested_crates(&members, &[]).is_empty());
    }

    #[test]
    fn sibling_dir_with_shared_prefix_is_not_the_same_member() {
        let members = [
            member("crates/pb-git", "pb-git"),
            member("crates/pb-gitx", "pb-gitx"),
        ];
        let changed = [
            code_change("crates/pb-git/src/lib.rs"),
            code_change("crates/pb-gitx/tests/x.rs"),
        ];

        let untested = untested_crates(&members, &changed);

        assert_eq!(untested, ["pb-git"]);
    }

    #[test]
    fn snapshot_in_another_crate_does_not_count() {
        let members = members();
        let changed = [
            code_change("crates/pb-git/src/lib.rs"),
            file("crates/pb-proto/src/snapshots/a.snap", &["{}"]),
        ];

        let untested = untested_crates(&members, &changed);

        assert_eq!(untested, ["pb-git"]);
    }

    #[test]
    fn tool_src_change_needs_a_test_too() {
        let members = [member("tools/xtask", "xtask")];
        let changed = [code_change("tools/xtask/src/main.rs")];

        let untested = untested_crates(&members, &changed);

        assert_eq!(untested, ["xtask"]);
    }

    #[test]
    fn several_untested_crates_are_all_reported_in_member_order() {
        let members = members();
        let changed = [
            code_change("crates/pb-git/src/lib.rs"),
            code_change("crates/pb-core/src/lib.rs"),
        ];

        let untested = untested_crates(&members, &changed);

        assert_eq!(untested, ["pb-core", "pb-git"]);
    }

    #[test]
    fn removed_test_line_counts_as_test_change() {
        let members = members();
        let changed = [file(
            "crates/pb-git/src/lib.rs",
            &["pub fn x() {}", "#[test]", "fn old_case() {}"],
        )];

        assert!(untested_crates(&members, &changed).is_empty());
    }

    #[test]
    fn src_file_named_tests_rs_is_not_a_tests_dir() {
        let members = members();
        let changed = [code_change("crates/pb-git/src/tests.rs")];

        assert_eq!(untested_crates(&members, &changed), ["pb-git"]);
    }

    #[test]
    fn parse_diff_new_file_uses_new_path() {
        let diff = "\
diff --git a/crates/pb-git/src/new.rs b/crates/pb-git/src/new.rs
new file mode 100644
index 0000000..1111111
--- /dev/null
+++ b/crates/pb-git/src/new.rs
@@ -0,0 +1 @@
+pub fn new() {}
";

        assert_eq!(
            parse_diff(diff),
            [file("crates/pb-git/src/new.rs", &["pub fn new() {}"])]
        );
    }

    #[test]
    fn parse_diff_rename_with_edits_uses_new_path() {
        let diff = "\
diff --git a/crates/pb-git/src/old.rs b/crates/pb-git/src/new.rs
similarity index 90%
rename from crates/pb-git/src/old.rs
rename to crates/pb-git/src/new.rs
index 1111111..2222222 100644
--- a/crates/pb-git/src/old.rs
+++ b/crates/pb-git/src/new.rs
@@ -1 +1 @@
-pub fn a() {}
+pub fn b() {}
";

        assert_eq!(
            parse_diff(diff),
            [file(
                "crates/pb-git/src/new.rs",
                &["pub fn a() {}", "pub fn b() {}"]
            )]
        );
    }

    #[test]
    fn parse_diff_skips_pure_rename_and_mode_change() {
        let diff = "\
diff --git a/crates/pb-git/src/old.rs b/crates/pb-git/src/new.rs
similarity index 100%
rename from crates/pb-git/src/old.rs
rename to crates/pb-git/src/new.rs
diff --git a/scripts/run.sh b/scripts/run.sh
old mode 100644
new mode 100755
diff --git a/crates/pb-core/src/lib.rs b/crates/pb-core/src/lib.rs
index 1111111..2222222 100644
--- a/crates/pb-core/src/lib.rs
+++ b/crates/pb-core/src/lib.rs
@@ -1 +1 @@
-a
+b
";

        assert_eq!(
            parse_diff(diff),
            [file("crates/pb-core/src/lib.rs", &["a", "b"])]
        );
    }

    #[test]
    fn parse_diff_ignores_no_newline_marker_and_header_like_content() {
        let diff = "\
diff --git a/crates/pb-git/src/lib.rs b/crates/pb-git/src/lib.rs
index 1111111..2222222 100644
--- a/crates/pb-git/src/lib.rs
+++ b/crates/pb-git/src/lib.rs
@@ -1 +1 @@
-old
\\ No newline at end of file
+++ b/fake/path.rs
@@ -5,0 +6 @@
+--- a/fake/path.rs
\\ No newline at end of file
";

        assert_eq!(
            parse_diff(diff),
            [file(
                "crates/pb-git/src/lib.rs",
                &["old", "++ b/fake/path.rs", "--- a/fake/path.rs"]
            )]
        );
    }

    #[test]
    fn parse_diff_of_empty_input_is_empty() {
        assert!(parse_diff("").is_empty());
    }

    #[test]
    fn parse_diff_lines_that_are_only_a_sign_become_empty_lines() {
        let diff = "\
diff --git a/crates/pb-git/src/lib.rs b/crates/pb-git/src/lib.rs
index 1111111..2222222 100644
--- a/crates/pb-git/src/lib.rs
+++ b/crates/pb-git/src/lib.rs
@@ -1 +1,2 @@
-
+
+x
";

        assert_eq!(
            parse_diff(diff),
            [file("crates/pb-git/src/lib.rs", &["", "", "x"])]
        );
    }

    #[test]
    fn rustfmt_wrapped_tokio_test_counts_as_test() {
        let members = members();
        let changed = [file(
            "crates/pb-git/src/actor.rs",
            &[
                "#[tokio::test(",
                "    flavor = \"multi_thread\",",
                ")]",
                "async fn runs() {}",
            ],
        )];

        assert!(untested_crates(&members, &changed).is_empty());
    }

    #[test]
    fn cfg_test_alone_is_not_a_test_change() {
        let members = members();
        let changed = [file(
            "crates/pb-git/src/lib.rs",
            &["#[cfg(test)]", "mod tests {}"],
        )];

        assert_eq!(untested_crates(&members, &changed), ["pb-git"]);
    }

    #[test]
    fn parse_diff_drops_trailing_tab_after_path_with_space() {
        // Real `git diff` output: a path with a space gets a tab after it on the ---/+++ lines.
        let diff = "\
diff --git a/crates/pb-git/src/snapshots/my case.snap b/crates/pb-git/src/snapshots/my case.snap
index 1111111..2222222 100644
--- a/crates/pb-git/src/snapshots/my case.snap\t
+++ b/crates/pb-git/src/snapshots/my case.snap\t
@@ -1 +1 @@
-a
+b
";

        assert_eq!(
            parse_diff(diff),
            [file(
                "crates/pb-git/src/snapshots/my case.snap",
                &["a", "b"]
            )]
        );
    }

    #[test]
    fn parse_diff_deleted_src_file_is_named_by_old_path() {
        let diff = "\
diff --git a/crates/pb-git/src/gone.rs b/crates/pb-git/src/gone.rs
deleted file mode 100644
index 1111111..0000000
--- a/crates/pb-git/src/gone.rs
+++ /dev/null
@@ -1 +0,0 @@
-pub fn gone() {}
";

        assert_eq!(
            parse_diff(diff),
            [file("crates/pb-git/src/gone.rs", &["pub fn gone() {}"])]
        );
    }

    #[test]
    fn parse_diff_deleted_file_with_space_drops_trailing_tab() {
        // Real `git diff` output: only the old side carries the tab; the new side is /dev/null.
        let diff = "\
diff --git a/crates/pb-git/src/old one.rs b/crates/pb-git/src/old one.rs
deleted file mode 100644
index 1111111..0000000
--- a/crates/pb-git/src/old one.rs\t
+++ /dev/null
@@ -1 +0,0 @@
-a
";

        assert_eq!(
            parse_diff(diff),
            [file("crates/pb-git/src/old one.rs", &["a"])]
        );
    }

    #[test]
    fn parse_diff_new_file_with_space_drops_trailing_tab() {
        let diff = "\
diff --git a/crates/pb-git/tests/new one.rs b/crates/pb-git/tests/new one.rs
new file mode 100644
index 0000000..1111111
--- /dev/null
+++ b/crates/pb-git/tests/new one.rs\t
@@ -0,0 +1 @@
+a
";

        assert_eq!(
            parse_diff(diff),
            [file("crates/pb-git/tests/new one.rs", &["a"])]
        );
    }

    #[test]
    fn snapshot_with_space_in_name_counts_as_test_end_to_end() {
        let members = members();
        let diff = "\
diff --git a/crates/pb-git/src/lib.rs b/crates/pb-git/src/lib.rs
index 1111111..2222222 100644
--- a/crates/pb-git/src/lib.rs
+++ b/crates/pb-git/src/lib.rs
@@ -1 +1 @@
-pub fn a() {}
+pub fn b() {}
diff --git a/crates/pb-git/src/snapshots/my case.snap b/crates/pb-git/src/snapshots/my case.snap
index 1111111..2222222 100644
--- a/crates/pb-git/src/snapshots/my case.snap\t
+++ b/crates/pb-git/src/snapshots/my case.snap\t
@@ -1 +1 @@
-a
+b
";

        assert!(untested_crates(&members, &parse_diff(diff)).is_empty());
    }

    fn commit(id: &str, files: Vec<ChangedFile>) -> Commit {
        Commit {
            id: id.into(),
            files,
        }
    }

    fn test_file(path: &str) -> ChangedFile {
        file(path, &["#[test]", "fn red() {}"])
    }

    #[test]
    fn src_before_tests_is_rejected() {
        let members = members();
        let commits = [commit(
            "7880df5",
            vec![
                code_change("crates/pb-core/src/lib.rs"),
                test_file("crates/pb-core/tests/x.rs"),
            ],
        )];

        let wrong = src_before_tests(&members, &commits);

        assert_eq!(
            wrong,
            [SrcBeforeTests {
                member: "pb-core",
                commit: "7880df5".into()
            }]
        );
    }

    #[test]
    fn red_tests_first_passes() {
        let members = members();
        let commits = [
            commit("a1", vec![test_file("crates/pb-core/tests/x.rs")]),
            commit("b2", vec![code_change("crates/pb-core/src/lib.rs")]),
        ];

        assert!(src_before_tests(&members, &commits).is_empty());
    }

    #[test]
    fn a_member_without_src_changes_is_not_checked() {
        let members = members();
        let commits = [
            commit("a1", vec![code_change("crates/pb-core/Cargo.toml")]),
            commit("b2", vec![test_file("crates/pb-git/tests/x.rs")]),
        ];

        assert!(src_before_tests(&members, &commits).is_empty());
    }

    fn stub(path: &str) -> ChangedFile {
        file(
            path,
            &["pub fn branch_name() -> String {", "    todo!()", "}"],
        )
    }

    #[test]
    fn red_commit_with_todo_stubs_passes() {
        let members = members();
        let commits = [
            commit(
                "a1",
                vec![
                    test_file("crates/pb-core/tests/x.rs"),
                    stub("crates/pb-core/src/lib.rs"),
                ],
            ),
            commit("b2", vec![code_change("crates/pb-core/src/lib.rs")]),
        ];

        assert!(src_before_tests(&members, &commits).is_empty());
    }

    #[test]
    fn red_commit_wiring_beside_todo_stubs_passes() {
        // Like 87e94fa: a stub, the subcommand that calls it, and its tests.
        let members = members();
        let commits = [
            commit(
                "a1",
                vec![
                    stub("crates/pb-core/src/daemon.rs"),
                    file("crates/pb-core/src/main.rs", &["mod daemon;", "Restart,"]),
                    test_file("crates/pb-core/tests/daemon.rs"),
                ],
            ),
            commit("b2", vec![code_change("crates/pb-core/src/daemon.rs")]),
        ];

        assert!(src_before_tests(&members, &commits).is_empty());
    }

    #[test]
    fn todo_stubs_without_tests_are_rejected() {
        let members = members();
        let commits = [
            commit("a1", vec![stub("crates/pb-core/src/lib.rs")]),
            commit("b2", vec![test_file("crates/pb-core/tests/x.rs")]),
        ];

        let wrong = src_before_tests(&members, &commits);

        assert_eq!(
            wrong,
            [SrcBeforeTests {
                member: "pb-core",
                commit: "a1".into()
            }]
        );
    }

    #[test]
    fn inline_red_tests_in_src_pass() {
        let members = members();
        let commits = [
            commit(
                "a1",
                vec![
                    test_file("crates/pb-core/src/patch/tests.rs"),
                    stub("crates/pb-core/src/patch.rs"),
                ],
            ),
            commit("b2", vec![code_change("crates/pb-core/src/patch.rs")]),
        ];

        assert!(src_before_tests(&members, &commits).is_empty());
    }

    #[test]
    fn code_beside_red_tests_in_src_is_still_rejected() {
        let members = members();
        let commits = [commit(
            "a1",
            vec![
                test_file("crates/pb-core/src/patch/tests.rs"),
                code_change("crates/pb-core/src/patch.rs"),
            ],
        )];

        let wrong = src_before_tests(&members, &commits);

        assert_eq!(
            wrong,
            [SrcBeforeTests {
                member: "pb-core",
                commit: "a1".into()
            }]
        );
    }

    #[test]
    fn parse_log_splits_commits_and_keeps_their_files() {
        let log = "\
commit:aaa
diff --git a/crates/pb-core/tests/x.rs b/crates/pb-core/tests/x.rs
--- a/crates/pb-core/tests/x.rs
+++ b/crates/pb-core/tests/x.rs
@@ -0,0 +1 @@
+#[test]
commit:bbb
diff --git a/crates/pb-core/src/lib.rs b/crates/pb-core/src/lib.rs
--- a/crates/pb-core/src/lib.rs
+++ b/crates/pb-core/src/lib.rs
@@ -0,0 +1 @@
+pub fn a() {}
";

        let commits = parse_log(log);

        assert_eq!(
            commits,
            [
                commit("aaa", vec![file("crates/pb-core/tests/x.rs", &["#[test]"])]),
                commit(
                    "bbb",
                    vec![file("crates/pb-core/src/lib.rs", &["pub fn a() {}"])]
                ),
            ]
        );
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .current_dir(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn write(dir: &Path, path: &str, text: &str) {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }

    #[test]
    fn merge_commits_are_skipped() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-q", "-b", "main"]);
        write(dir, "README", "base");
        git(dir, &["add", "."]);
        git(dir, &["commit", "-q", "-m", "base"]);
        git(dir, &["checkout", "-q", "-b", "side"]);
        write(dir, "crates/pb-core/tests/x.rs", "#[test]\nfn red() {}\n");
        git(dir, &["add", "."]);
        git(dir, &["commit", "-q", "-m", "red"]);
        git(dir, &["checkout", "-q", "main"]);
        write(dir, "crates/pb-core/src/lib.rs", "pub fn a() {}\n");
        git(dir, &["add", "."]);
        git(dir, &["commit", "-q", "-m", "main moves"]);
        git(dir, &["checkout", "-q", "side"]);
        git(dir, &["merge", "-q", "--no-ff", "-m", "merge main", "main"]);

        let commits = commits_since(dir, "main").unwrap();

        // Only the red commit: the merge, and main's own commit, are not the branch's.
        assert_eq!(commits.len(), 1);
        assert_eq!(
            commits[0].files[0].path,
            PathBuf::from("crates/pb-core/tests/x.rs")
        );
    }
}
