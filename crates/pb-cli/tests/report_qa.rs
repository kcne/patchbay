//! Edge cases for `patchbay report` (#144, qa).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

const RUN: &str = "p1/triage#1";

fn report_file(handoff: &Path) -> PathBuf {
    let mut name = handoff.as_os_str().to_owned();
    name.push(".outcome.json");
    PathBuf::from(name)
}

/// `patchbay <args>` in `dir`, with only the given `PATCHBAY_*` variables.
fn patchbay(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_patchbay"));
    command
        .current_dir(dir)
        .args(args)
        .env_remove("PATCHBAY_RUN")
        .env_remove("PATCHBAY_HANDOFF")
        .env("PATCHBAY_OUTCOMES", "success,fail,small,big");
    for (name, value) in env {
        command.env(name, value);
        if *name == "PATCHBAY_HANDOFF" {
            write_handoff(&dir.join(value));
        }
    }
    match command.output() {
        Ok(output) => output,
        Err(error) => panic!("patchbay did not run: {error}"),
    }
}

/// The handoff a run has written before it reports. Left unwritten when its
/// folder can't be made, for the test that wants the report to fail.
fn write_handoff(handoff: &Path) {
    if let Some(folder) = handoff.parent()
        && fs::create_dir_all(folder).is_ok()
        && !handoff.exists()
    {
        let _ = fs::write(handoff, "## What I did\nit\n");
    }
}

fn read_report(path: &Path) -> Value {
    let json = match fs::read_to_string(path) {
        Ok(json) => json,
        Err(error) => panic!("{} unreadable: {error}", path.display()),
    };
    match serde_json::from_str(&json) {
        Ok(report) => report,
        Err(error) => panic!("{} is not JSON: {error}", path.display()),
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn report_without_outcome_flag_exits_2_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = dir.path().join(".patchbay/handoffs/02-triage-r1.md");
    let handoff_str = handoff.to_str().unwrap();

    for args in [
        &["report"][..],
        &["report", "big"][..],
        &["report", "--outcome"][..],
    ] {
        let output = patchbay(
            dir.path(),
            args,
            &[("PATCHBAY_RUN", RUN), ("PATCHBAY_HANDOFF", handoff_str)],
        );

        assert_eq!(output.status.code(), Some(2), "args {args:?}");
        assert!(!report_file(&handoff).exists(), "args {args:?}");
    }
}

#[test]
fn report_with_empty_handoff_env_exits_2() {
    let dir = tempfile::tempdir().unwrap();

    let output = patchbay(
        dir.path(),
        &["report", "--outcome", "big"],
        &[("PATCHBAY_RUN", RUN), ("PATCHBAY_HANDOFF", "")],
    );

    assert_eq!(output.status.code(), Some(2));
    assert!(
        text(&output.stderr).contains("PATCHBAY_HANDOFF"),
        "stderr: {}",
        text(&output.stderr)
    );
    assert!(!dir.path().join(".outcome.json").exists());
}

#[test]
fn report_with_relative_handoff_lands_next_to_it() {
    let dir = tempfile::tempdir().unwrap();

    let output = patchbay(
        dir.path(),
        &["report", "--outcome", "big"],
        &[
            ("PATCHBAY_RUN", RUN),
            ("PATCHBAY_HANDOFF", ".patchbay/handoffs/02-triage-r1.md"),
        ],
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        text(&output.stderr)
    );
    assert_eq!(
        read_report(
            &dir.path()
                .join(".patchbay/handoffs/02-triage-r1.md.outcome.json")
        ),
        json!({"run": RUN, "outcome": "big"})
    );
}

#[test]
fn report_with_bare_handoff_name_lands_in_current_folder() {
    let dir = tempfile::tempdir().unwrap();

    let output = patchbay(
        dir.path(),
        &["report", "--outcome", "big"],
        &[
            ("PATCHBAY_RUN", RUN),
            ("PATCHBAY_HANDOFF", "02-triage-r1.md"),
        ],
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        text(&output.stderr)
    );
    assert!(dir.path().join("02-triage-r1.md.outcome.json").exists());
}

#[test]
fn report_fail_on_an_agent_step() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = dir.path().join(".patchbay/handoffs/03-impl-r1.md");

    let output = patchbay(
        dir.path(),
        &["report", "--outcome", "FAIL"],
        &[
            ("PATCHBAY_RUN", "p1/impl#1"),
            ("PATCHBAY_HANDOFF", handoff.to_str().unwrap()),
        ],
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        text(&output.stderr)
    );
    assert_eq!(text(&output.stdout).trim(), "reported fail for p1/impl#1");
    assert_eq!(
        read_report(&report_file(&handoff)),
        json!({"run": "p1/impl#1", "outcome": "fail"})
    );
}

#[test]
fn report_with_outcome_given_with_equals() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = dir.path().join(".patchbay/handoffs/02-triage-r1.md");
    let env = [
        ("PATCHBAY_RUN", RUN),
        ("PATCHBAY_HANDOFF", handoff.to_str().unwrap()),
    ];

    let output = patchbay(dir.path(), &["report", "--outcome=Small"], &env);

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        text(&output.stderr)
    );
    assert_eq!(
        read_report(&report_file(&handoff)),
        json!({"run": RUN, "outcome": "small"})
    );
}

#[test]
fn report_for_a_lane_run() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = dir.path().join(".patchbay/handoffs/04-impl.l1-r1.md");

    let output = patchbay(
        dir.path(),
        &["report", "--outcome", "big"],
        &[
            ("PATCHBAY_RUN", "p1/fan#1/impl.1#1"),
            ("PATCHBAY_HANDOFF", handoff.to_str().unwrap()),
        ],
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        text(&output.stderr)
    );
    assert_eq!(
        read_report(&report_file(&handoff)),
        json!({"run": "p1/fan#1/impl.1#1", "outcome": "big"})
    );
}

#[test]
fn report_that_cannot_write_exits_1_and_says_where() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = dir.path().join(".patchbay/handoffs/02-triage-r1.md");
    // The handoff is there; the report's own file is not writable.
    fs::create_dir_all(report_file(&handoff)).unwrap();

    let output = patchbay(
        dir.path(),
        &["report", "--outcome", "big"],
        &[
            ("PATCHBAY_RUN", RUN),
            ("PATCHBAY_HANDOFF", handoff.to_str().unwrap()),
        ],
    );

    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stderr).contains("outcome.json"),
        "stderr: {}",
        text(&output.stderr)
    );
    assert!(output.stdout.is_empty());
}

#[test]
fn report_rejects_outcome_of_only_unicode_whitespace() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = dir.path().join(".patchbay/handoffs/02-triage-r1.md");

    let output = patchbay(
        dir.path(),
        &["report", "--outcome", "\t\u{a0}\n"],
        &[
            ("PATCHBAY_RUN", RUN),
            ("PATCHBAY_HANDOFF", handoff.to_str().unwrap()),
        ],
    );

    assert_eq!(output.status.code(), Some(2));
    assert!(!report_file(&handoff).exists());
}

// ---- PATCHBAY_OUTCOMES (#184, qa) ----

#[test]
fn report_fail_on_an_agent_step_with_its_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = dir.path().join(".patchbay/handoffs/03-impl-r1.md");

    let output = patchbay(
        dir.path(),
        &["report", "--outcome", " Fail "],
        &[
            ("PATCHBAY_RUN", "p1/impl#1"),
            ("PATCHBAY_HANDOFF", handoff.to_str().unwrap()),
            ("PATCHBAY_OUTCOMES", "success,fail"),
        ],
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        text(&output.stderr)
    );
    assert_eq!(
        read_report(&report_file(&handoff)),
        json!({"run": "p1/impl#1", "outcome": "fail"})
    );
}

#[test]
fn report_with_malformed_outcomes_env_names_the_var() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = dir.path().join(".patchbay/handoffs/02-triage-r1.md");

    for list in ["small,", "small, big", "Small,big"] {
        let output = patchbay(
            dir.path(),
            &["report", "--outcome", "small"],
            &[
                ("PATCHBAY_RUN", RUN),
                ("PATCHBAY_HANDOFF", handoff.to_str().unwrap()),
                ("PATCHBAY_OUTCOMES", list),
            ],
        );

        assert_eq!(output.status.code(), Some(2), "list {list:?}");
        assert!(
            text(&output.stderr).contains("PATCHBAY_OUTCOMES"),
            "list {list:?}: {}",
            text(&output.stderr)
        );
        assert!(!report_file(&handoff).exists(), "list {list:?}");
    }
}

#[test]
fn report_with_non_unicode_outcomes_env_exits_2() {
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::tempdir().unwrap();
    let handoff = dir.path().join(".patchbay/handoffs/02-triage-r1.md");
    let mut command = Command::new(env!("CARGO_BIN_EXE_patchbay"));
    command
        .current_dir(dir.path())
        .args(["report", "--outcome", "small"])
        .env("PATCHBAY_RUN", RUN)
        .env("PATCHBAY_HANDOFF", &handoff)
        .env(
            "PATCHBAY_OUTCOMES",
            std::ffi::OsStr::from_bytes(b"small,\xff"),
        );

    let output = command.output().unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).contains("PATCHBAY_OUTCOMES"));
    assert!(!report_file(&handoff).exists());
}

#[test]
fn report_of_an_outcome_the_run_lacks_names_the_typed_text_folded() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = dir.path().join(".patchbay/handoffs/02-triage-r1.md");

    let output = patchbay(
        dir.path(),
        &["report", "--outcome", " Medium "],
        &[
            ("PATCHBAY_RUN", RUN),
            ("PATCHBAY_HANDOFF", handoff.to_str().unwrap()),
            ("PATCHBAY_OUTCOMES", "small,big"),
        ],
    );

    assert_eq!(output.status.code(), Some(2));
    assert!(
        text(&output.stderr)
            .contains(r#""medium" is not an outcome of this step; report one of: small, big"#),
        "stderr: {}",
        text(&output.stderr)
    );
    assert!(!report_file(&handoff).exists());
}
