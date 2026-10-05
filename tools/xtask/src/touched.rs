//! Crates to test after a change: the crates whose files changed, plus every
//! crate that depends on them. Used by `just test-touched` and the Stop hook.

use std::path::{Path, PathBuf};

use crate::workspace::Member;

/// Root files that affect every crate.
const SHARED: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "clippy.toml",
    ".cargo/config.toml",
];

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
        .filter(|m| changed.iter().any(|path| path.starts_with(&m.dir)))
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
}
