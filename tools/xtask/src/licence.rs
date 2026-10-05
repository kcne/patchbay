//! Every crate carries the dual licence (D17).

use crate::workspace::Member;

pub const LICENCE: &str = "Apache-2.0 OR MIT";

/// Names of the members whose `license` field isn't exactly [`LICENCE`].
pub fn missing_licence(members: &[Member]) -> Vec<&str> {
    members
        .iter()
        .filter(|m| m.license.as_deref() != Some(LICENCE))
        .map(|m| m.name.as_str())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(name: &str, license: Option<&str>) -> Member {
        Member {
            name: name.into(),
            dir: format!("crates/{name}").into(),
            license: license.map(Into::into),
            internal_deps: vec![],
        }
    }

    #[test]
    fn missing_licence_names_crates_without_the_dual_licence() {
        let members = [
            member("pb-core", Some("Apache-2.0 OR MIT")),
            member("pb-proto", None),
            member("pb-git", Some("MIT")),
        ];

        assert_eq!(missing_licence(&members), ["pb-proto", "pb-git"]);
    }
}
