//! The dependency rule: the "May depend on" column of ARCHITECTURE.md § Crates.
//! Changing an allowed edge means editing [`ALLOWED`] and that table together.

use crate::workspace::Member;

/// An internal dependency the rule in ARCHITECTURE.md § Crates forbids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub from: String,
    pub to: String,
}

/// Every edge in `members` that § Crates does not allow; empty when the workspace obeys the rule.
pub fn violations(members: &[Member]) -> Vec<Violation> {
    let _ = members;
    todo!()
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
}
