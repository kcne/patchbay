//! The dependency rule: ARCHITECTURE.md § Crates, "May depend on".
//!
//! Change a rule here and in that table in the same PR.

use crate::workspace::Member;

/// Which workspace members a crate may depend on.
pub const RULES: &[(&str, &[&str])] = &[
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
    ("pb-cli", &["pb-proto", "pb-harness"]),
    ("pb-theme", &[]),
    ("pb-term", &["pb-theme"]),
    ("pb-ui", &["pb-proto", "pb-theme", "pb-term"]),
    ("fake-agent", &["pb-core", "pb-proto"]),
    ("mock-anthropic", &[]),
    ("mock-daemon", &["pb-core", "pb-proto"]),
    ("tokens2rust", &[]),
    ("xtask", &[]),
];

/// A member that breaks the dependency rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Violation {
    /// `from` depends on `to`, which its rule doesn't allow.
    Disallowed { from: String, to: String },
    /// `name` has no rule; add it to [`RULES`] and § Crates.
    Unlisted { name: String },
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Violation::Disallowed { from, to } => {
                write!(
                    f,
                    "{from} may not depend on {to} (ARCHITECTURE.md § Crates)"
                )
            }
            Violation::Unlisted { name } => {
                write!(
                    f,
                    "{name} has no dependency rule (ARCHITECTURE.md § Crates)"
                )
            }
        }
    }
}

/// Every internal edge that `RULES` doesn't allow.
pub fn violations(members: &[Member]) -> Vec<Violation> {
    let mut found = Vec::new();
    for member in members {
        let Some((_, allowed)) = RULES.iter().find(|(name, _)| *name == member.name) else {
            found.push(Violation::Unlisted {
                name: member.name.clone(),
            });
            continue;
        };
        for dep in &member.internal_deps {
            if !allowed.contains(&dep.as_str()) {
                found.push(Violation::Disallowed {
                    from: member.name.clone(),
                    to: dep.clone(),
                });
            }
        }
    }
    found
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

    #[test]
    fn allowed_edges_pass() {
        let members = [member("pb-core", &[]), member("pb-proto", &["pb-core"])];

        assert_eq!(violations(&members), []);
    }

    #[test]
    fn crate_without_a_rule_is_reported() {
        let members = [member("pb-utils", &[])];

        assert_eq!(
            violations(&members),
            [Violation::Unlisted {
                name: "pb-utils".into()
            }]
        );
    }
}
