//! The daemon's tests make programs only through `tests/common/program.rs`.

use std::path::Path;

use xtask::test_programs::{check, violations};

const DAEMON_TEST: &str = "crates/pb-daemon/tests/start.rs";

#[test]
fn a_test_that_sets_an_execute_bit_is_named_with_its_line() {
    let text = "fn f() {\n    fs::set_permissions(&p, fs::Permissions::from_mode(0o755));\n    from_mode(0o700);\n}\n";

    let found = violations(Path::new(DAEMON_TEST), text);

    assert_eq!(
        found,
        [format!("{DAEMON_TEST}:2"), format!("{DAEMON_TEST}:3")]
    );
}

#[test]
fn a_mode_without_an_execute_bit_passes() {
    let text = "from_mode(0o644); from_mode(0o444); from_mode(0o000);\nlet m = mode & 0o777;\n";

    assert!(violations(Path::new(DAEMON_TEST), text).is_empty());
}

#[test]
fn the_launcher_itself_may_set_one() {
    let launcher = Path::new("crates/pb-daemon/tests/common/program.rs");

    assert!(violations(launcher, "from_mode(0o555)").is_empty());
}

#[test]
fn this_repo_passes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

    let found = check(&root).expect("readable tests");

    assert!(found.is_empty(), "{found:?}");
}
