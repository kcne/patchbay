//! Checks against the real workspace (issue #40).

use xtask::{deps, licence, workspace};

const CRATES: [&str; 16] = [
    "pb-core",
    "pb-proto",
    "pb-store",
    "pb-git",
    "pb-pty",
    "pb-harness",
    "pb-devices",
    "pb-daemon",
    "pb-cli",
    "pb-theme",
    "pb-term",
    "pb-ui",
    "fake-agent",
    "mock-anthropic",
    "mock-daemon",
    "tokens2rust",
];

#[test]
fn workspace_has_every_crate() {
    let members = workspace::load(&workspace::root()).unwrap();
    let names: Vec<&str> = members.iter().map(|m| m.name.as_str()).collect();

    let missing: Vec<&str> = CRATES.into_iter().filter(|c| !names.contains(c)).collect();
    assert!(missing.is_empty(), "missing crates: {missing:?}");
}

#[test]
fn each_crate_has_licence_field() {
    let members = workspace::load(&workspace::root()).unwrap();
    let licensed: Vec<&str> = members
        .iter()
        .filter(|m| m.license.as_deref() == Some(licence::LICENCE))
        .map(|m| m.name.as_str())
        .collect();

    let unlicensed: Vec<&str> = CRATES
        .into_iter()
        .filter(|c| !licensed.contains(c))
        .collect();
    assert!(
        unlicensed.is_empty(),
        "crates without the licence: {unlicensed:?}"
    );
    assert_eq!(licence::missing_licence(&members), Vec::<&str>::new());
}

// Issue #41: the dependency rule.

#[test]
fn ci_rejects_disallowed_internal_dependency() {
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/disallowed-edge");
    let members = workspace::load(&fixture).unwrap();

    assert_eq!(
        deps::violations(&members),
        [deps::Violation::Disallowed {
            from: "pb-core".into(),
            to: "pb-ui".into(),
        }]
    );
}

#[test]
fn ci_accepts_current_workspace() {
    let members = workspace::load(&workspace::root()).unwrap();

    assert_eq!(deps::violations(&members), []);
}
