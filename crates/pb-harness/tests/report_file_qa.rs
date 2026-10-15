//! Edge cases for `report_file`, the outcome a run reported (#144, qa).

use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use pb_core::Outcome;
use pb_harness::report_file::{self, Report, ReportError};
use proptest::prelude::*;

fn handoff_in(dir: &Path) -> PathBuf {
    dir.join(".patchbay/handoffs/02-triage-r1.md")
}

fn parsed(run: &str, outcome: &str) -> Report {
    let allowed: Vec<Outcome> = outcome.trim().to_lowercase().parse().into_iter().collect();
    match Report::parse(run, outcome, &allowed) {
        Ok(report) => report,
        Err(error) => panic!("{run:?} {outcome:?} did not parse: {error}"),
    }
}

fn big() -> Vec<Outcome> {
    match Outcome::from_str("big") {
        Ok(big) => vec![big],
        Err(error) => panic!("big is not an outcome: {error}"),
    }
}

fn names_in(folder: &Path) -> Vec<String> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) => panic!("{} unreadable: {error}", folder.display()),
    };
    let mut names: Vec<String> = entries
        .map(|entry| match entry {
            Ok(entry) => entry.file_name().to_string_lossy().into_owned(),
            Err(error) => panic!("bad entry: {error}"),
        })
        .collect();
    names.sort();
    names
}

#[test]
fn built_in_outcomes_read_back_as_their_variants() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());

    for (typed, expected) in [
        ("success", Outcome::Success),
        (" FAIL ", Outcome::Fail),
        ("Changes", Outcome::Changes),
    ] {
        report_file::write(&handoff, &parsed("s1/impl#1", typed)).unwrap();

        let report = report_file::read(&handoff).unwrap().unwrap();
        assert_eq!(report.outcome(), &expected, "typed {typed:?}");
    }
}

#[test]
fn lane_and_nested_run_keys_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = dir.path().join(".patchbay/handoffs/03-impl.l2-r1.md");

    for run in ["s1/impl.2#1", "s12/fan#3/impl.0#2", "s1/triage#10"] {
        let report = parsed(run, "big");
        report_file::write(&handoff, &report).unwrap();

        let back = report_file::read(&handoff).unwrap().unwrap();
        assert_eq!(back, report);
        assert_eq!(back.run().to_string(), run);
    }
}

#[test]
fn malformed_run_keys_are_rejected() {
    for run in [
        "",
        " s1/triage#1",
        "s1/triage#1\n",
        "s0/triage#1",
        "s1",
        "s1/triage",
        "s1/triage#0",
    ] {
        assert!(
            matches!(
                Report::parse(run, "big", &big()),
                Err(ReportError::MalformedRun(_))
            ),
            "run {run:?}"
        );
    }
}

#[test]
fn whitespace_only_outcomes_are_empty() {
    for outcome in ["", " ", "\n", "\t \r\n", "\u{3000}"] {
        assert!(
            matches!(
                Report::parse("s1/triage#1", outcome, &big()),
                Err(ReportError::EmptyOutcome)
            ),
            "outcome {outcome:?}"
        );
    }
}

#[test]
fn write_leaves_the_handoff_alone() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());
    fs::create_dir_all(handoff.parent().unwrap()).unwrap();
    fs::write(&handoff, "## What I did\n").unwrap();

    report_file::write(&handoff, &parsed("s1/triage#1", "small")).unwrap();
    report_file::write(&handoff, &parsed("s1/triage#1", "big")).unwrap();

    assert_eq!(fs::read_to_string(&handoff).unwrap(), "## What I did\n");
    assert_eq!(
        names_in(handoff.parent().unwrap()),
        vec!["02-triage-r1.md", "02-triage-r1.md.outcome.json"]
    );
    assert_eq!(
        report_file::read(&handoff)
            .unwrap()
            .unwrap()
            .outcome()
            .to_string(),
        "big"
    );
}

#[test]
fn reports_of_two_runs_stay_apart() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join(".patchbay/handoffs/02-triage-r1.md");
    let second = dir.path().join(".patchbay/handoffs/05-triage-r2.md");

    report_file::write(&first, &parsed("s1/triage#1", "small")).unwrap();

    assert_eq!(report_file::read(&second).unwrap(), None);
    report_file::write(&second, &parsed("s1/triage#2", "big")).unwrap();
    assert_eq!(
        report_file::read(&first).unwrap(),
        Some(parsed("s1/triage#1", "small"))
    );
}

#[test]
fn path_appends_to_the_handoff_name() {
    assert_eq!(
        report_file::path(Path::new("/w/.patchbay/handoffs/03-impl.l2-r1.md")),
        PathBuf::from("/w/.patchbay/handoffs/03-impl.l2-r1.md.outcome.json")
    );
}

#[test]
fn read_of_a_file_that_is_not_a_report_is_a_json_error() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = handoff_in(dir.path());
    fs::create_dir_all(handoff.parent().unwrap()).unwrap();

    for body in [
        "",
        "not json",
        r#"{"run": "s1/triage#1"}"#,
        r#"{"run": "not a key", "outcome": "big"}"#,
        r#"{"run": "s1/triage#1", "outcome": "  "}"#,
    ] {
        fs::write(report_file::path(&handoff), body).unwrap();

        let error = report_file::read(&handoff).unwrap_err();
        assert!(
            matches!(error, ReportError::Json { .. }),
            "body {body:?}: {error:?}"
        );
        assert!(
            error.to_string().contains("02-triage-r1.md.outcome.json"),
            "message: {error}"
        );
    }
}

#[test]
fn write_into_a_folder_that_is_a_file_is_an_io_error_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join(".patchbay")).unwrap();
    fs::write(dir.path().join(".patchbay/handoffs"), "").unwrap();

    let error =
        report_file::write(&handoff_in(dir.path()), &parsed("s1/triage#1", "big")).unwrap_err();

    assert!(matches!(error, ReportError::Io { .. }), "{error:?}");
    assert!(error.to_string().contains("handoffs"), "message: {error}");
}

/// What an agent may type: a name in any case, with spaces around it.
const OUTCOME_TEXT: &str = "[ \t]{0,3}[A-Za-z0-9][A-Za-z0-9_-]{0,20}[ \t\n]{0,3}";

proptest! {
    /// Whatever an agent types, if it parses, the daemon reads back the same report.
    #[test]
    fn any_parsed_report_reads_back_the_same(outcome in OUTCOME_TEXT) {
        let dir = tempfile::tempdir().unwrap();
        let handoff = handoff_in(dir.path());
        let report = parsed("s1/triage#1", &outcome);

        report_file::write(&handoff, &report).unwrap();

        prop_assert_eq!(report_file::read(&handoff).unwrap(), Some(report));
    }

    /// Normalising twice changes nothing, so the file is stable across rewrites.
    #[test]
    fn parsing_a_written_outcome_again_is_the_same(outcome in OUTCOME_TEXT) {
        let report = parsed("s1/triage#1", &outcome);

        let again = parsed("s1/triage#1", &report.outcome().to_string());

        prop_assert_eq!(again, report);
    }
}
