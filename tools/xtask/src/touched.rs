//! Crates to test after a change: the crates whose files changed, plus every
//! crate that depends on them. Used by `just test-touched` and the Stop hook.
//! The integration tests of [`LEFT_TO_CI`] run here only for changed files.

use std::path::{Path, PathBuf};

use crate::workspace::Member;

/// Crates whose integration tests take minutes on a Mac, so CI runs them: it
/// tests the whole workspace on every PR. Their unit tests still run here, and
/// so does a test file that changed.
const LEFT_TO_CI: &[&str] = &["pb-daemon"];

/// Root files that affect every crate.
const SHARED: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "clippy.toml",
    ".cargo/config.toml",
    ".config/nextest.toml",
];

/// Files outside a crate that its tests read, and that crate: pb-core's tests
/// include `schema/workflow.json`, xtask's run the `justfile`.
const READ_BY_TESTS: &[(&str, &str)] = &[("schema", "pb-core"), ("justfile", "xtask")];

/// The crate whose tests read `path` from outside its own folder. xtask's
/// tests load every member's `Cargo.toml` to check the dependency rule.
fn read_by_tests(path: &Path) -> Option<&'static str> {
    if path.file_name()? == "Cargo.toml" {
        return Some("xtask");
    }
    READ_BY_TESTS
        .iter()
        .find(|(input, _)| path.starts_with(input))
        .map(|(_, name)| *name)
}

/// What to run: whole crates, plus single integration-test binaries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Selection {
    /// Crates to test whole, dependents included; see [`LEFT_TO_CI`].
    pub crates: Vec<String>,
    /// `(crate, test file name)` for changes confined to one `tests/<name>.rs`.
    pub binaries: Vec<(String, String)>,
}

/// Selection for `changed` paths. A top-level `tests/<name>.rs` selects only
/// that binary; anything else in a crate selects the whole crate and its
/// dependents. Code shared between test binaries belongs in
/// `tests/<dir>/mod.rs`: a `tests/<name>.rs` pulled in with `mod name;` would
/// select only its own binary, not the ones that use it.
pub fn select(members: &[Member], changed: &[PathBuf]) -> Selection {
    let mut other: Vec<PathBuf> = Vec::new();
    let mut binaries: Vec<(String, String)> = Vec::new();
    for path in changed {
        match test_binary(members, path) {
            Some(binary) => binaries.push(binary),
            None => other.push(path.clone()),
        }
    }

    let crates: Vec<String> = touched_crates(members, &other)
        .into_iter()
        .map(String::from)
        .collect();
    binaries.retain(|(name, _)| left_to_ci(name) || !crates.contains(name));
    binaries.dedup();
    Selection { crates, binaries }
}

fn left_to_ci(name: &str) -> bool {
    LEFT_TO_CI.contains(&name)
}

/// `(crate, name)` when `path` is a top-level `tests/<name>.rs` of a member.
fn test_binary(members: &[Member], path: &Path) -> Option<(String, String)> {
    let member = members.iter().find(|m| path.starts_with(&m.dir))?;
    let in_crate = path.strip_prefix(&member.dir).ok()?;
    let file = in_crate.strip_prefix("tests").ok()?;
    if file.components().count() != 1 || file.extension()? != "rs" {
        return None;
    }
    Some((member.name.clone(), file.file_stem()?.to_str()?.to_string()))
}

/// nextest arguments for a selection: `--package` per crate involved, and a
/// space-free `-E` filterset when single binaries are involved.
pub fn nextest_args(selection: &Selection) -> Vec<String> {
    let mut packages: Vec<&str> = selection.crates.iter().map(String::as_str).collect();
    for (name, _) in &selection.binaries {
        if !packages.contains(&name.as_str()) {
            packages.push(name);
        }
    }

    let mut args: Vec<String> = Vec::new();
    for package in &packages {
        args.push("--package".into());
        args.push(package.to_string());
    }
    let filtered = selection.crates.iter().any(|name| left_to_ci(name));
    if filtered || !selection.binaries.is_empty() {
        let terms: Vec<String> = selection
            .crates
            .iter()
            .map(|name| {
                if left_to_ci(name) {
                    format!("(package(={name})&!kind(test))")
                } else {
                    format!("package(={name})")
                }
            })
            .chain(
                selection
                    .binaries
                    .iter()
                    .map(|(name, file)| format!("binary_id(={name}::{file})")),
            )
            .collect();
        args.push("-E".into());
        args.push(terms.join("|"));
    }
    args
}

/// Names of the members to test, in `members` order.
pub fn touched_crates<'a>(members: &'a [Member], changed: &[PathBuf]) -> Vec<&'a str> {
    let shared_changed = changed
        .iter()
        .any(|path| SHARED.iter().any(|shared| path == Path::new(shared)));
    if shared_changed {
        return members.iter().map(|m| m.name.as_str()).collect();
    }

    let mut selected: Vec<&str> = members
        .iter()
        .filter(|m| {
            changed.iter().any(|path| {
                path.starts_with(&m.dir) || read_by_tests(path) == Some(m.name.as_str())
            })
        })
        .map(|m| m.name.as_str())
        .collect();

    // Add dependents of selected crates until a pass adds nothing new.
    loop {
        let before = selected.len();
        for member in members {
            let depends_on_selected = member
                .internal_deps
                .iter()
                .any(|dep| selected.contains(&dep.as_str()));
            if depends_on_selected && !selected.contains(&member.name.as_str()) {
                selected.push(&member.name);
            }
        }
        if selected.len() == before {
            break;
        }
    }

    members
        .iter()
        .map(|m| m.name.as_str())
        .filter(|name| selected.contains(name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(name: &str, deps: &[&str]) -> Member {
        Member {
            name: name.into(),
            dir: format!("crates/{name}").into(),
            license: None,
            internal_deps: deps.iter().map(|d| d.to_string()).collect(),
        }
    }

    fn members() -> Vec<Member> {
        vec![
            member("pb-core", &[]),
            member("pb-proto", &["pb-core"]),
            member("pb-git", &["pb-core"]),
            member("pb-harness", &["pb-core", "pb-proto"]),
            member(
                "pb-daemon",
                &["pb-core", "pb-proto", "pb-git", "pb-harness"],
            ),
        ]
    }

    fn paths(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn test_touched_selects_changed_crates() {
        let changed = paths(&["crates/pb-git/src/lib.rs", "ARCHITECTURE.md"]);

        assert_eq!(
            touched_crates(&members(), &changed),
            ["pb-git", "pb-daemon"]
        );
    }

    #[test]
    fn dependents_are_selected_transitively() {
        let changed = paths(&["crates/pb-proto/src/lib.rs"]);

        assert_eq!(
            touched_crates(&members(), &changed),
            ["pb-proto", "pb-harness", "pb-daemon"]
        );
    }

    #[test]
    fn shared_root_file_selects_every_crate() {
        let changed = paths(&["Cargo.lock"]);

        assert_eq!(touched_crates(&members(), &changed).len(), members().len());
    }

    #[test]
    fn docs_only_change_selects_nothing() {
        let changed = paths(&["ARCHITECTURE.md", "CLAUDE.md"]);

        assert!(touched_crates(&members(), &changed).is_empty());
    }

    #[test]
    fn a_tests_file_selects_only_its_binary() {
        let changed = paths(&["crates/pb-git/tests/foo.rs"]);

        let selection = select(&members(), &changed);

        assert!(selection.crates.is_empty());
        assert_eq!(
            selection.binaries,
            [("pb-git".to_string(), "foo".to_string())]
        );
        assert_eq!(
            nextest_args(&selection),
            ["--package", "pb-git", "-E", "binary_id(=pb-git::foo)"]
        );
    }

    #[test]
    fn a_tests_helper_selects_the_whole_crate() {
        for file in [
            "crates/pb-git/tests/common/mod.rs",
            "crates/pb-git/tests/snapshots/foo.snap",
            "crates/pb-git/tests/fixtures/repo.txt",
        ] {
            let selection = select(&members(), &paths(&[file]));

            assert_eq!(selection.crates, ["pb-git", "pb-daemon"], "{file}");
            assert!(selection.binaries.is_empty(), "{file}");
        }
    }

    #[test]
    fn a_src_change_wins_over_a_binary_of_the_same_crate() {
        let changed = paths(&["crates/pb-git/tests/foo.rs", "crates/pb-git/src/lib.rs"]);

        let selection = select(&members(), &changed);

        assert_eq!(selection.crates, ["pb-git", "pb-daemon"]);
        assert!(selection.binaries.is_empty());
    }

    #[test]
    fn whole_crates_and_binaries_share_one_filterset() {
        let changed = paths(&["crates/pb-proto/src/lib.rs", "crates/pb-git/tests/foo.rs"]);

        let args = nextest_args(&select(&members(), &changed));

        assert_eq!(
            args,
            [
                "--package",
                "pb-proto",
                "--package",
                "pb-harness",
                "--package",
                "pb-daemon",
                "--package",
                "pb-git",
                "-E",
                "package(=pb-proto)|package(=pb-harness)|(package(=pb-daemon)&!kind(test))|binary_id(=pb-git::foo)"
            ]
        );
    }

    #[test]
    fn whole_crates_alone_need_no_filterset() {
        let args = nextest_args(&select(
            &members(),
            &paths(&["crates/pb-daemon/Cargo.toml"]),
        ));

        assert!(
            args.contains(&"-E".to_string()),
            "the daemon's are filtered"
        );
        let harness = Selection {
            crates: vec!["pb-harness".into()],
            binaries: Vec::new(),
        };
        assert_eq!(nextest_args(&harness), ["--package", "pb-harness"]);
    }

    #[test]
    fn the_daemons_integration_tests_are_left_to_ci() {
        let args = nextest_args(&select(&members(), &paths(&["crates/pb-git/src/lib.rs"])));

        assert_eq!(
            args,
            [
                "--package",
                "pb-git",
                "--package",
                "pb-daemon",
                "-E",
                "package(=pb-git)|(package(=pb-daemon)&!kind(test))"
            ]
        );
    }

    #[test]
    fn a_changed_daemon_test_file_still_runs_beside_its_source() {
        let changed = paths(&[
            "crates/pb-daemon/src/main.rs",
            "crates/pb-daemon/tests/start.rs",
        ]);

        let args = nextest_args(&select(&members(), &changed));

        assert_eq!(
            args,
            [
                "--package",
                "pb-daemon",
                "-E",
                "(package(=pb-daemon)&!kind(test))|binary_id(=pb-daemon::start)"
            ]
        );
    }

    #[test]
    fn shared_files_still_select_everything() {
        for file in [
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".cargo/config.toml",
            ".config/nextest.toml",
        ] {
            let selection = select(&members(), &paths(&[file, "crates/pb-git/tests/foo.rs"]));

            assert_eq!(selection.crates.len(), members().len(), "{file}");
            assert!(selection.binaries.is_empty(), "{file}");
        }
    }

    #[test]
    fn docs_only_change_since_green_selects_nothing_to_run() {
        let selection = select(&members(), &paths(&["ARCHITECTURE.md"]));

        assert_eq!(selection, Selection::default());
        assert!(nextest_args(&selection).is_empty());
    }

    fn members_with_xtask() -> Vec<Member> {
        let mut members = members();
        members.push(Member {
            name: "xtask".into(),
            dir: "tools/xtask".into(),
            license: None,
            internal_deps: Vec::new(),
        });
        members
    }

    #[test]
    fn a_schema_change_selects_the_crate_whose_tests_read_it() {
        let changed = paths(&["schema/workflow.json"]);

        assert_eq!(
            touched_crates(&members(), &changed),
            ["pb-core", "pb-proto", "pb-git", "pb-harness", "pb-daemon"]
        );
    }

    #[test]
    fn a_justfile_change_selects_xtask() {
        let changed = paths(&["justfile"]);

        assert_eq!(touched_crates(&members_with_xtask(), &changed), ["xtask"]);
    }

    #[test]
    fn a_member_manifest_change_selects_xtask_too() {
        let changed = paths(&["crates/pb-git/Cargo.toml"]);

        assert_eq!(
            touched_crates(&members_with_xtask(), &changed),
            ["pb-git", "pb-daemon", "xtask"]
        );
    }
}
