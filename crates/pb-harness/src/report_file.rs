//! `<handoff>.outcome.json`: the outcome an agent reported with `patchbay report`,
//! next to its run's handoff, until `run.report` exists (D36, #145).
//!
//! `pb-cli` writes it; the daemon reads it when the run's turn ends.

use std::path::{Path, PathBuf};

use pb_core::{Outcome, ParseError, RunKey};
use serde::{Deserialize, Serialize};

/// What an agent reported for its run, until `run.report` exists (D36).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReportJson", into = "ReportJson")]
pub struct Report {
    run: RunKey,
    outcome: Outcome,
}

impl Report {
    /// Parses `PATCHBAY_RUN`'s run key and the outcome as typed: trimmed,
    /// lowercased, non-empty. Legality is the decider's job, not this.
    pub fn parse(run: &str, outcome: &str) -> Result<Report, ReportError> {
        let _ = (run, outcome);
        todo!()
    }

    /// The run the outcome is for.
    pub fn run(&self) -> &RunKey {
        &self.run
    }

    /// The outcome the agent reported.
    pub fn outcome(&self) -> &Outcome {
        &self.outcome
    }
}

/// The file's JSON: both fields as their text, `{"run": "s1/triage#1", "outcome": "big"}`.
#[derive(Serialize, Deserialize)]
struct ReportJson {
    run: String,
    outcome: String,
}

impl TryFrom<ReportJson> for Report {
    type Error = ReportError;

    fn try_from(json: ReportJson) -> Result<Self, Self::Error> {
        Report::parse(&json.run, &json.outcome)
    }
}

impl From<Report> for ReportJson {
    fn from(report: Report) -> Self {
        ReportJson {
            run: report.run.to_string(),
            outcome: report.outcome.to_string(),
        }
    }
}

/// Why a report could not be parsed, written or read.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum ReportError {
    /// `PATCHBAY_RUN` is not a run key.
    #[error(transparent)]
    MalformedRun(ParseError),
    /// The outcome was empty or only whitespace.
    #[error("outcome must not be empty")]
    EmptyOutcome,
    /// The file or its folder could not be written or read.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file or folder.
        path: PathBuf,
        /// What went wrong.
        source: std::io::Error,
    },
    /// The file is not a report.
    #[error("{}: {source}", path.display())]
    Json {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        source: serde_json::Error,
    },
}

/// `<handoff>.outcome.json`, next to the run's handoff.
pub fn path(handoff: &Path) -> PathBuf {
    let _ = handoff;
    todo!()
}

/// Writes the report atomically: a temp file in the same folder, then a
/// rename. Creates the handoffs folder when it doesn't exist yet.
pub fn write(handoff: &Path, report: &Report) -> Result<(), ReportError> {
    let _ = (handoff, report);
    todo!()
}

/// The run's report, or None when the agent reported nothing (#128).
pub fn read(handoff: &Path) -> Result<Option<Report>, ReportError> {
    let _ = handoff;
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handoff_in(dir: &Path) -> PathBuf {
        dir.join(".patchbay/handoffs/02-triage-r1.md")
    }

    #[test]
    fn report_file_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = handoff_in(dir.path());
        let report = Report::parse("s1/triage#1", "big").unwrap();

        write(&handoff, &report).unwrap();

        assert_eq!(read(&handoff).unwrap(), Some(report));
        let on_disk: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path(&handoff)).unwrap()).unwrap();
        assert_eq!(
            on_disk,
            serde_json::json!({"run": "s1/triage#1", "outcome": "big"})
        );
    }

    #[test]
    fn report_file_absent_reads_none() {
        let dir = tempfile::tempdir().unwrap();

        let report = read(&handoff_in(dir.path())).unwrap();

        assert_eq!(report, None);
    }

    #[test]
    fn report_file_write_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = handoff_in(dir.path());
        let report = Report::parse("s1/triage#1", "big").unwrap();

        write(&handoff, &report).unwrap();

        let names: Vec<String> = std::fs::read_dir(dir.path().join(".patchbay/handoffs"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["02-triage-r1.md.outcome.json".to_string()]);
    }
}
