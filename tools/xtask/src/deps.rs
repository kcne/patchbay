//! The dependency rule: the "May depend on" column of ARCHITECTURE.md § Crates.
//! Changing an allowed edge means editing [`ALLOWED`] and that table together.

use std::path::Path;

use crate::workspace::Member;

/// Each product crate and the internal crates it may depend on.
/// A product crate missing here may depend on nothing, and [`unlisted`] reports it,
/// so a new crate fails the check until it gets a row (here and in § Crates).
const ALLOWED: &[(&str, &[&str])] = &[
    ("pb-core", &[]),
    ("pb-proto", &["pb-core"]),
    ("pb-store", &["pb-core"]),
    ("pb-git", &["pb-core"]),
    ("pb-pty", &["pb-core"]),
    ("pb-harness", &["pb-core", "pb-proto"]),
    ("pb-devices", &["pb-core"]),
    (
        "pb-daemon",
        &[
            "pb-core",
            "pb-proto",
            "pb-store",
            "pb-git",
            "pb-pty",
            "pb-harness",
            "pb-devices",
        ],
    ),
    ("pb-client", &["pb-proto"]),
    ("pb-tui", &["pb-proto", "pb-client"]),
    ("pb-cli", &["pb-proto", "pb-harness", "pb-client", "pb-tui"]),
    ("pb-theme", &[]),
    ("pb-term", &["pb-theme"]),
    ("pb-ui", &["pb-proto", "pb-client", "pb-theme", "pb-term"]),
];

/// An internal dependency the rule in ARCHITECTURE.md § Crates forbids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub from: String,
    pub to: String,
}

/// Every edge in `members` that § Crates does not allow; empty when the workspace obeys the rule.
pub fn violations(members: &[Member]) -> Vec<Violation> {
    // Tools (under `tools/`) may depend on anything; they are never linked into the product.
    // A crate depending on itself is no edge: it dev-depends on itself to turn on its `fake` feature.
    members
        .iter()
        .filter(|m| is_product(m))
        .flat_map(|m| {
            m.internal_deps
                .iter()
                .filter(|dep| **dep != m.name && !allowed(&m.name).contains(&dep.as_str()))
                .map(|dep| Violation {
                    from: m.name.clone(),
                    to: dep.clone(),
                })
        })
        .collect()
}

/// Names of product crates with no row in [`ALLOWED`], so § Crates can't be missing one.
pub fn unlisted(members: &[Member]) -> Vec<&str> {
    members
        .iter()
        .filter(|m| is_product(m))
        .map(|m| m.name.as_str())
        .filter(|name| !ALLOWED.iter().any(|(listed, _)| listed == name))
        .collect()
}

fn is_product(member: &Member) -> bool {
    member.dir.starts_with(Path::new("crates"))
}

fn allowed(name: &str) -> &'static [&'static str] {
    ALLOWED
        .iter()
        .find(|(crate_name, _)| *crate_name == name)
        .map(|(_, deps)| *deps)
        .unwrap_or(&[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace;

    fn product(name: &str, deps: &[&str]) -> Member {
        member(&format!("crates/{name}"), name, deps)
    }

    fn tool(name: &str, deps: &[&str]) -> Member {
        member(&format!("tools/{name}"), name, deps)
    }

    fn member(dir: &str, name: &str, deps: &[&str]) -> Member {
        Member {
            name: name.into(),
            dir: dir.into(),
            license: None,
            internal_deps: deps.iter().map(|d| d.to_string()).collect(),
        }
    }

    fn violation(from: &str, to: &str) -> Violation {
        Violation {
            from: from.into(),
            to: to.into(),
        }
    }

    #[test]
    fn ci_rejects_disallowed_internal_dependency() {
        let members = [
            product("pb-core", &["pb-proto"]),
            product("pb-proto", &["pb-core"]),
        ];

        let found = violations(&members);

        assert_eq!(found, [violation("pb-core", "pb-proto")]);
    }

    #[test]
    fn crate_may_dev_depend_on_itself() {
        // pb-git's tests turn on its own `fake` feature this way (D21).
        let members = [product("pb-git", &["pb-core", "pb-git"])];

        let found = violations(&members);

        assert_eq!(found, []);
    }

    #[test]
    fn ci_accepts_current_workspace() {
        let members = workspace::load(&workspace::root()).unwrap();

        let found = violations(&members);

        assert_eq!(found, []);
    }

    #[test]
    fn product_crate_may_not_depend_on_tool() {
        let members = [
            product("pb-daemon", &["pb-core", "fake-agent"]),
            product("pb-core", &[]),
            tool("fake-agent", &[]),
        ];

        let found = violations(&members);

        assert_eq!(found, [violation("pb-daemon", "fake-agent")]);
    }

    #[test]
    fn tool_may_depend_on_any_crate() {
        let members = [
            product("pb-core", &[]),
            product("pb-proto", &["pb-core"]),
            tool("mock-daemon", &["pb-proto"]),
            tool("xtask", &["pb-core"]),
        ];

        let found = violations(&members);

        assert_eq!(found, []);
    }

    #[test]
    fn unknown_product_crate_is_reported() {
        let members = [product("pb-core", &[]), product("pb-new", &["pb-core"])];

        let found = violations(&members);

        assert_eq!(found, [violation("pb-new", "pb-core")]);
    }

    #[test]
    fn unknown_product_crate_without_deps_is_reported() {
        // ALLOWED's doc says a new crate fails until it gets a row.
        let members = [
            product("pb-core", &[]),
            product("pb-new", &[]),
            tool("xtask", &[]),
        ];

        let found = unlisted(&members);

        assert_eq!(found, ["pb-new"], "pb-new has no row in ALLOWED");
    }

    #[test]
    fn every_disallowed_edge_of_one_crate_is_listed() {
        let members = [
            product("pb-core", &[]),
            product("pb-proto", &["pb-core"]),
            product("pb-theme", &[]),
            product("pb-ui", &["pb-core", "pb-proto", "pb-theme", "pb-daemon"]),
            product("pb-daemon", &["pb-core"]),
        ];

        let found = violations(&members);

        assert_eq!(
            found,
            [
                violation("pb-ui", "pb-core"),
                violation("pb-ui", "pb-daemon")
            ]
        );
    }

    #[test]
    fn pb_ui_may_use_pb_client() {
        let members = [
            product("pb-proto", &[]),
            product("pb-client", &["pb-proto"]),
            product("pb-ui", &["pb-proto", "pb-client"]),
        ];

        let found = violations(&members);

        assert_eq!(found, []);
    }

    #[test]
    fn daemon_may_not_depend_on_ui_crates() {
        let members = [product("pb-daemon", &["pb-theme", "pb-term", "pb-ui"])];

        let found = violations(&members);

        assert_eq!(
            found,
            [
                violation("pb-daemon", "pb-theme"),
                violation("pb-daemon", "pb-term"),
                violation("pb-daemon", "pb-ui"),
            ]
        );
    }

    #[test]
    fn every_product_crate_in_workspace_has_a_row() {
        let members = workspace::load(&workspace::root()).unwrap();

        assert_eq!(unlisted(&members), Vec::<&str>::new());
    }

    #[test]
    fn several_unlisted_crates_are_reported_in_member_order() {
        let members = [
            product("pb-zeta", &[]),
            product("pb-core", &[]),
            product("pb-alpha", &[]),
        ];

        assert_eq!(unlisted(&members), ["pb-zeta", "pb-alpha"]);
    }

    #[test]
    fn unlisted_crate_with_deps_is_also_a_violation() {
        // check-deps prints both, so a new crate's edges are visible before its row exists.
        let members = [product("pb-core", &[]), product("pb-new", &["pb-core"])];

        assert_eq!(unlisted(&members), ["pb-new"]);
        assert_eq!(violations(&members), [violation("pb-new", "pb-core")]);
    }

    #[test]
    fn tui_reaches_the_daemon_only_through_the_client() {
        let members = [
            product("pb-client", &["pb-proto", "pb-core"]),
            product("pb-tui", &["pb-proto", "pb-client", "pb-daemon"]),
            product("pb-cli", &["pb-proto", "pb-harness", "pb-client", "pb-tui"]),
        ];

        let found = violations(&members);

        assert_eq!(
            found,
            [
                violation("pb-client", "pb-core"),
                violation("pb-tui", "pb-daemon"),
            ]
        );
    }
}
