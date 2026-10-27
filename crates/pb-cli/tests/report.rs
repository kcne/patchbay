//! `patchbay report --outcome <name>`, run as the built binary inside a fake run.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

const RUN: &str = "p1/triage#1";

fn handoff_in(dir: &Path) -> PathBuf {
    dir.join(".patchbay/handoffs/02-triage-r1.md")
}

fn report_file(handoff: &Path) -> PathBuf {
    let mut name = handoff.as_os_str().to_owned();
    name.push(".outcome.json");
    PathBuf::from(name)
}

/// `patchbay report --outcome <outcome>` with only the `PATCHBAY_*` variables given,
/// so a developer's shell inside a Patchbay run can't leak in.
fn report(outcome: &str, env: &[(&str, &Path)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_patchbay"));
    command
        .args(["report", "--outcome", outcome])
        .env_remove("PATCHBAY_RUN")
        .env_remove("PATCHBAY_HANDOFF")
        .env_remove("PATCHBAY_OUTCOMES");
    for (name, value) in env {
        command.env(name, value);
    }
    match command.output() {
        Ok(output) => output,
        Err(error) => panic!("patchbay did not run: {error}"),
    }
}

/// The run's environment, with no handoff written.
fn in_run_without_handoff(outcome: &str, run: &str, handoff: &Path) -> Output {
    report(
        outcome,
        &[
            ("PATCHBAY_RUN", Path::new(run)),
            ("PATCHBAY_HANDOFF", handoff),
            ("PATCHBAY_OUTCOMES", Path::new("small,big")),
        ],
    )
}

/// The run's environment; the run has written its handoff, as a run must
/// before it reports.
fn in_run(outcome: &str, run: &str, handoff: &Path) -> Output {
    if !handoff.exists() {
        fs::create_dir_all(handoff.parent().unwrap()).unwrap();
        fs::write(handoff, "## What I did\nit\n").unwrap();
    }
    in_run_without_handoff(outcome, run, handoff)
}

fn read_report(handoff: &Path) -> Value {
    let path = report_file(handoff);
    let json = match fs::read_to_string(&path) {
        Ok(json) => json,
        Err(error) => panic!("{} unreadable: {error}", path.display()),
    };
    match serde_json::from_str(&json) {
        Ok(report) => report,
        Err(error) => panic!("{} is not JSON: {error}", path.display()),
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn report_writes_outcome_for_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());
    fs::create_dir_all(handoff.parent().unwrap()).unwrap();

    let output = in_run("big", RUN, &handoff);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("big"),
        "stdout: {}",
        stdout(&output)
    );
    assert!(stdout(&output).contains(RUN), "stdout: {}", stdout(&output));
    assert_eq!(read_report(&handoff), json!({"run": RUN, "outcome": "big"}));
}

#[test]
fn report_without_run_env_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());
    let cases = [
        (
            "PATCHBAY_RUN",
            report("big", &[("PATCHBAY_HANDOFF", &handoff)]),
        ),
        (
            "PATCHBAY_HANDOFF",
            report("big", &[("PATCHBAY_RUN", Path::new(RUN))]),
        ),
    ];

    for (missing, output) in cases {
        assert_eq!(output.status.code(), Some(2), "missing {missing}");
        let stderr = stderr(&output);
        assert!(stderr.contains(missing), "stderr: {stderr}");
        assert!(
            stderr.contains("only inside a run Patchbay started"),
            "stderr: {stderr}"
        );
        assert!(!report_file(&handoff).exists());
    }
}

#[test]
fn report_overwrites_previous_report() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());
    let first = in_run("small", RUN, &handoff);
    assert_eq!(first.status.code(), Some(0), "stderr: {}", stderr(&first));

    let output = in_run("big", RUN, &handoff);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(read_report(&handoff), json!({"run": RUN, "outcome": "big"}));
}

#[test]
fn report_rejects_empty_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());

    for outcome in ["", "   "] {
        let output = in_run(outcome, RUN, &handoff);

        assert_eq!(output.status.code(), Some(2), "outcome {outcome:?}");
        assert!(!report_file(&handoff).exists());
    }
}

#[test]
fn report_creates_missing_handoffs_folder() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());

    let output = in_run("big", RUN, &handoff);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert!(report_file(&handoff).exists());
}

#[test]
fn report_trims_and_lowercases_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());

    let output = in_run(" Big\n", RUN, &handoff);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(read_report(&handoff), json!({"run": RUN, "outcome": "big"}));
}

#[test]
fn report_with_malformed_run_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());

    let output = in_run("big", "not a key", &handoff);

    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("PATCHBAY_RUN"),
        "stderr: {}",
        stderr(&output)
    );
    assert!(!report_file(&handoff).exists());
}

#[test]
fn report_needs_outcomes_env() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());

    let output = report(
        "big",
        &[
            ("PATCHBAY_RUN", Path::new(RUN)),
            ("PATCHBAY_HANDOFF", &handoff),
        ],
    );

    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("PATCHBAY_OUTCOMES"),
        "stderr: {}",
        stderr(&output)
    );
    assert!(!report_file(&handoff).exists());
}

#[test]
fn report_lists_the_outcomes_the_run_has() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());

    let output = in_run("needs work", RUN, &handoff);

    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("report one of: small, big"),
        "stderr: {}",
        stderr(&output)
    );
    assert!(!report_file(&handoff).exists());
}

#[test]
fn report_in_a_run_with_no_outcomes_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());

    let output = report(
        "big",
        &[
            ("PATCHBAY_RUN", Path::new(RUN)),
            ("PATCHBAY_HANDOFF", &handoff),
            ("PATCHBAY_OUTCOMES", Path::new("")),
        ],
    );

    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("this run may report no outcome"),
        "stderr: {}",
        stderr(&output)
    );
    assert!(!report_file(&handoff).exists());
}

#[test]
fn report_with_outcome_the_run_lacks_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());

    let output = in_run("smal", RUN, &handoff);

    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("report one of: small, big"),
        "stderr: {}",
        stderr(&output)
    );
    assert!(!report_file(&handoff).exists());
}

#[test]
fn report_with_malformed_outcomes_env_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());

    let output = report(
        "big",
        &[
            ("PATCHBAY_RUN", Path::new(RUN)),
            ("PATCHBAY_HANDOFF", &handoff),
            ("PATCHBAY_OUTCOMES", Path::new("big,Not Ok")),
        ],
    );

    assert_eq!(output.status.code(), Some(2));
    assert!(!report_file(&handoff).exists());
}

#[test]
fn report_with_empty_outcomes_env_allows_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());

    let output = report(
        "big",
        &[
            ("PATCHBAY_RUN", Path::new(RUN)),
            ("PATCHBAY_HANDOFF", &handoff),
            ("PATCHBAY_OUTCOMES", Path::new("")),
        ],
    );

    assert_eq!(output.status.code(), Some(2));
    assert!(!report_file(&handoff).exists());
}

#[test]
fn report_help_points_at_the_runs_outcomes() {
    let output = match Command::new(env!("CARGO_BIN_EXE_patchbay"))
        .args(["report", "--help"])
        .output()
    {
        Ok(output) => output,
        Err(error) => panic!("patchbay did not run: {error}"),
    };
    let help = String::from_utf8_lossy(&output.stdout);

    assert!(help.contains("PATCHBAY_OUTCOMES"), "{help}");
    assert!(!help.contains("or `fail`"), "{help}");
}

#[test]
fn report_without_a_handoff_file_refuses_and_names_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());

    let output = in_run_without_handoff("big", RUN, &handoff);

    assert_ne!(output.status.code(), Some(0));
    let stderr = stderr(&output);
    assert!(stderr.contains(&handoff.display().to_string()), "{stderr}");
    assert!(!report_file(&handoff).exists());
}

#[test]
fn report_with_an_empty_handoff_file_refuses_and_names_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());
    fs::create_dir_all(handoff.parent().unwrap()).unwrap();
    fs::write(&handoff, "  \n").unwrap();

    let output = in_run_without_handoff("big", RUN, &handoff);

    assert_ne!(output.status.code(), Some(0));
    let stderr = stderr(&output);
    assert!(stderr.contains(&handoff.display().to_string()), "{stderr}");
    assert!(!report_file(&handoff).exists());
}
