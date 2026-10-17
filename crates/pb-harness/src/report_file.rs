//! `<handoff>.outcome.json`: the outcome an agent reported with `patchbay report`,
//! next to its run's handoff, until `run.report` exists (D36, #145).
//!
//! `pb-cli` writes it; the daemon reads it when the run's turn ends.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub use pb_core::Outcome;
use pb_core::{ParseError, RunKey};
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
    /// lowercased, a name, and one of `allowed` (the run's outcomes).
    pub fn parse(run: &str, outcome: &str, allowed: &[Outcome]) -> Result<Report, ReportError> {
        let typed = outcome.trim().to_ascii_lowercase();
        if typed.is_empty() {
            return Err(ReportError::EmptyOutcome);
        }
        let report = Report::from_file(run, &typed)?;
        if !allowed.contains(&report.outcome) {
            return Err(ReportError::NotForRun {
                outcome: report.outcome,
                allowed: allowed.to_vec(),
            });
        }
        Ok(report)
    }

    /// A file's report as written: no folding, no list (the daemon matches it
    /// against the step at turn end).
    fn from_file(run: &str, outcome: &str) -> Result<Report, ReportError> {
        let run = run.parse().map_err(ReportError::MalformedRun)?;
        let outcome = outcome.parse().map_err(ReportError::MalformedOutcome)?;
        Ok(Report { run, outcome })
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
        Report::from_file(&json.run, &json.outcome)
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
    /// The outcome is not a lowercase name.
    #[error(transparent)]
    MalformedOutcome(ParseError),
    /// The outcome is not one the run may report; lists them.
    #[error(
        "\"{outcome}\" is not an outcome of this step; {}",
        what_to_report(allowed)
    )]
    NotForRun {
        /// What was reported.
        outcome: Outcome,
        /// What the run may report.
        allowed: Vec<Outcome>,
    },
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
    /// The file's folder, or the one above it, is a symlink: it could lead outside
    /// the workdir, so it is neither written nor read through.
    #[error("{} is a symlink", path.display())]
    Symlink {
        /// The folder that is a link.
        path: PathBuf,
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

/// The outcomes in `PATCHBAY_OUTCOMES`: names separated by `,` (safe, since a
/// name can't hold one). An empty list allows no outcome.
pub fn parse_outcomes(list: &str) -> Result<Vec<Outcome>, ParseError> {
    if list.is_empty() {
        return Ok(Vec::new());
    }
    list.split(',').map(str::parse).collect()
}

/// What a run may report, for an agent that reported something else.
pub fn what_to_report(allowed: &[Outcome]) -> String {
    if allowed.is_empty() {
        return "this run may report no outcome".to_string();
    }
    let list = allowed
        .iter()
        .map(Outcome::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    format!("report one of: {list}")
}

/// `<handoff>.outcome.json`, next to the run's handoff.
pub fn path(handoff: &Path) -> PathBuf {
    let mut path = handoff.as_os_str().to_owned();
    path.push(".outcome.json");
    PathBuf::from(path)
}

/// Refuses a report whose folder (`handoffs`) or the one above it (`.patchbay`)
/// is a symlink: Patchbay chose the workdir, but a repo or a step can leave links
/// below it. A folder that doesn't exist yet is fine.
fn refuse_symlinked_folders(path: &Path) -> Result<(), ReportError> {
    let folders = path.ancestors().skip(1).take(2);
    // Walk from the outer folder in, so the first link found is the outermost.
    for folder in folders.collect::<Vec<_>>().into_iter().rev() {
        if fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_symlink()) {
            return Err(ReportError::Symlink {
                path: folder.to_path_buf(),
            });
        }
    }
    Ok(())
}

/// Writes the report atomically: a temp file in the same folder, then a
/// rename. Creates the handoffs folder when it doesn't exist yet. A link at the
/// report's own path is replaced, never written through; a link in place of
/// `handoffs` or `.patchbay` is an error.
pub fn write(handoff: &Path, report: &Report) -> Result<(), ReportError> {
    let path = path(handoff);
    refuse_symlinked_folders(&path)?;
    let json = serde_json::to_vec(report).map_err(|source| ReportError::Json {
        path: path.clone(),
        source,
    })?;
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).map_err(|source| ReportError::Io {
            path: folder.to_path_buf(),
            source,
        })?;
    }
    let temp = temp_path(&path);
    let written = write_new(&temp, &json).and_then(|()| fs::rename(&temp, &path));
    if let Err(source) = written {
        // Best effort: the write already failed, and that is the error to report.
        let _ = fs::remove_file(&temp);
        return Err(ReportError::Io { path, source });
    }
    Ok(())
}

/// Writes `bytes` to a file that didn't exist before: whatever sits at `temp`
/// (a leftover, or a link a repo committed there) is removed first, never
/// followed, and `create_new` refuses anything that appears in between.
fn write_new(temp: &Path, bytes: &[u8]) -> io::Result<()> {
    match fs::remove_file(temp) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temp)?
        .write_all(bytes)
}

/// `.<name>.tmp-<pid>` in the report's own folder, so the rename stays on one
/// filesystem and is atomic. The leading dot and the suffix keep it from
/// matching a handoff or a report, and the pid keeps two writers apart.
fn temp_path(path: &Path) -> PathBuf {
    let mut name = OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".tmp-{}", std::process::id()));
    path.with_file_name(name)
}

/// The run's report, or None when the agent reported nothing (#128). A link in
/// place of the file, `handoffs` or `.patchbay` is an error.
pub fn read(handoff: &Path) -> Result<Option<Report>, ReportError> {
    let path = path(handoff);
    refuse_symlinked_folders(&path)?;
    if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_symlink()) {
        return Err(ReportError::Symlink { path });
    }
    let json = match fs::read(&path) {
        Ok(json) => json,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(ReportError::Io { path, source }),
    };
    serde_json::from_slice(&json)
        .map(Some)
        .map_err(|source| ReportError::Json { path, source })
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
        let report = Report::parse("s1/triage#1", "big", &outcomes(&["big"])).unwrap();

        write(&handoff, &report).unwrap();

        assert_eq!(read(&handoff).unwrap(), Some(report));
        let on_disk: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path(&handoff)).unwrap()).unwrap();
        assert_eq!(
            on_disk,
            serde_json::json!({"run": "s1/triage#1", "outcome": "big"})
        );
    }

    fn outcomes(names: &[&str]) -> Vec<Outcome> {
        names.iter().map(|name| name.parse().unwrap()).collect()
    }

    #[test]
    fn report_rejects_non_slug_outcome() {
        let allowed = outcomes(&["needs-work"]);

        let result = Report::parse("s1/triage#1", "needs work", &allowed);

        assert!(
            matches!(result, Err(ReportError::MalformedOutcome(_))),
            "{result:?}"
        );
    }

    #[test]
    fn report_rejects_outcome_the_step_lacks() {
        let allowed = outcomes(&["small", "big"]);

        let error = Report::parse("s1/triage#1", "smal", &allowed).unwrap_err();

        assert_eq!(
            error.to_string(),
            r#""smal" is not an outcome of this step; report one of: small, big"#
        );
    }

    #[test]
    fn report_folds_only_ascii_capitals() {
        // The Kelvin sign lowercases to an ASCII `k`; only a typed `K` should.
        let allowed = outcomes(&["k"]);

        let result = Report::parse("s1/triage#1", "\u{212A}", &allowed);

        assert!(
            matches!(result, Err(ReportError::MalformedOutcome(_))),
            "{result:?}"
        );
    }

    #[test]
    fn report_in_a_run_with_no_outcomes_says_so() {
        let error = Report::parse("s1/triage#1", "big", &[]).unwrap_err();

        assert_eq!(
            error.to_string(),
            r#""big" is not an outcome of this step; this run may report no outcome"#
        );
    }

    #[test]
    fn what_to_report_lists_the_runs_outcomes() {
        assert_eq!(
            what_to_report(&outcomes(&["small", "big"])),
            "report one of: small, big"
        );
        assert_eq!(what_to_report(&[]), "this run may report no outcome");
    }

    #[test]
    fn report_folds_case_and_whitespace_before_checking() {
        let allowed = outcomes(&["small"]);

        let report = Report::parse("s1/triage#1", "  Small ", &allowed).unwrap();

        assert_eq!(report.outcome().to_string(), "small");
    }

    #[test]
    fn report_file_reads_an_outcome_without_the_runs_list() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = handoff_in(dir.path());
        std::fs::create_dir_all(handoff.parent().unwrap()).unwrap();
        std::fs::write(path(&handoff), r#"{"run":"s1/triage#1","outcome":"big"}"#).unwrap();

        let report = read(&handoff).unwrap().unwrap();

        assert_eq!(report.outcome().to_string(), "big");
    }

    #[test]
    fn report_file_with_non_slug_outcome_fails_to_read() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = handoff_in(dir.path());
        std::fs::create_dir_all(handoff.parent().unwrap()).unwrap();
        std::fs::write(path(&handoff), r#"{"run":"s1/triage#1","outcome":"Big"}"#).unwrap();

        assert!(read(&handoff).is_err());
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
        let report = Report::parse("s1/triage#1", "big", &outcomes(&["big"])).unwrap();

        write(&handoff, &report).unwrap();

        let names: Vec<String> = std::fs::read_dir(dir.path().join(".patchbay/handoffs"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["02-triage-r1.md.outcome.json".to_string()]);
    }

    /// A report for run `s1/triage#1`.
    fn report() -> Report {
        Report::from_file("s1/triage#1", "big").expect("a report")
    }

    #[test]
    fn report_is_not_written_through_a_symlinked_folder() {
        for linked in [".patchbay", ".patchbay/handoffs"] {
            let dir = tempfile::tempdir().expect("temp dir");
            let outside = dir.path().join("outside");
            fs::create_dir(&outside).expect("outside");
            let workdir = dir.path().join("work");
            fs::create_dir_all(workdir.join(".patchbay")).expect("workdir");
            let link = workdir.join(linked);
            if linked == ".patchbay" {
                fs::remove_dir(&link).expect("remove");
            }
            std::os::unix::fs::symlink(&outside, &link).expect("link");
            let handoff = workdir.join(".patchbay/handoffs/01-triage-r1.md");

            let written = write(&handoff, &report());

            assert!(written.is_err(), "{linked}: wrote");
            let left = fs::read_dir(&outside).expect("outside").count();
            assert_eq!(left, 0, "{linked}: wrote outside");
        }
    }

    #[test]
    fn report_is_not_written_through_a_link_at_its_temp_name() {
        let dir = tempfile::tempdir().expect("temp dir");
        let handoff = handoff_in(dir.path());
        fs::create_dir_all(handoff.parent().expect("folder")).expect("folder");
        let target = dir.path().join("target.json");
        fs::write(&target, "untouched").expect("target");
        std::os::unix::fs::symlink(&target, temp_path(&path(&handoff))).expect("link");

        write(&handoff, &report()).expect("written");

        assert_eq!(fs::read_to_string(&target).expect("target"), "untouched");
        assert_eq!(read(&handoff).expect("read"), Some(report()));
    }

    #[test]
    fn report_link_at_its_own_path_is_replaced() {
        let dir = tempfile::tempdir().expect("temp dir");
        let handoff = handoff_in(dir.path());
        fs::create_dir_all(handoff.parent().expect("folder")).expect("folder");
        let target = dir.path().join("target.json");
        fs::write(&target, "untouched").expect("target");
        std::os::unix::fs::symlink(&target, path(&handoff)).expect("link");

        write(&handoff, &report()).expect("written");

        assert_eq!(fs::read_to_string(&target).expect("target"), "untouched");
        let meta = fs::symlink_metadata(path(&handoff)).expect("report");
        assert!(meta.is_file());
        assert_eq!(read(&handoff).expect("read"), Some(report()));
    }

    #[test]
    fn report_is_not_read_through_a_symlinked_folder() {
        let dir = tempfile::tempdir().expect("temp dir");
        let handoff = handoff_in(dir.path());
        let real = dir.path().join("real");
        fs::create_dir_all(&real).expect("real");
        let there = real.join(handoff.file_name().expect("name"));
        write(&there, &report()).expect("written");
        let folder = handoff.parent().expect("folder");
        fs::create_dir_all(folder.parent().expect("parent")).expect("parent");
        std::os::unix::fs::symlink(&real, folder).expect("link");

        let read = read(&handoff);

        assert!(read.is_err(), "{read:?}");
    }

    #[test]
    fn qa_report_is_not_read_through_a_link_at_its_own_path() {
        let dir = tempfile::tempdir().expect("temp dir");
        let handoff = handoff_in(dir.path());
        fs::create_dir_all(handoff.parent().expect("folder")).expect("folder");
        let outside = dir.path().join("outside.md");
        write(&outside, &report()).expect("written");
        std::os::unix::fs::symlink(path(&outside), path(&handoff)).expect("link");

        assert!(read(&handoff).is_err());
    }

    #[test]
    fn qa_report_dangling_link_at_its_own_path_is_an_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        let handoff = handoff_in(dir.path());
        fs::create_dir_all(handoff.parent().expect("folder")).expect("folder");
        std::os::unix::fs::symlink(dir.path().join("nowhere"), path(&handoff)).expect("link");

        assert!(read(&handoff).is_err());
    }

    #[test]
    fn qa_report_is_not_written_through_a_dangling_patchbay_link() {
        let dir = tempfile::tempdir().expect("temp dir");
        let handoff = handoff_in(dir.path());
        let nowhere = dir.path().join("nowhere");
        std::os::unix::fs::symlink(&nowhere, dir.path().join(".patchbay")).expect("link");

        assert!(write(&handoff, &report()).is_err());
        assert!(!nowhere.exists(), "made the link's target");
    }

    #[test]
    fn qa_report_write_makes_missing_folders_real() {
        let dir = tempfile::tempdir().expect("temp dir");
        let handoff = handoff_in(dir.path());

        write(&handoff, &report()).expect("written");

        for folder in [
            dir.path().join(".patchbay"),
            dir.path().join(".patchbay/handoffs"),
        ] {
            let meta = fs::symlink_metadata(&folder).expect("folder");
            assert!(meta.is_dir() && !meta.is_symlink());
        }
        assert_eq!(read(&handoff).expect("read"), Some(report()));
    }

    #[test]
    fn qa_report_dangling_link_at_its_temp_name_is_not_followed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let handoff = handoff_in(dir.path());
        fs::create_dir_all(handoff.parent().expect("folder")).expect("folder");
        let target = dir.path().join("never-made.json");
        std::os::unix::fs::symlink(&target, temp_path(&path(&handoff))).expect("link");

        write(&handoff, &report()).expect("written");

        assert!(
            fs::symlink_metadata(&target).is_err(),
            "link target was made"
        );
        assert!(fs::symlink_metadata(temp_path(&path(&handoff))).is_err());
        assert_eq!(read(&handoff).expect("read"), Some(report()));
    }

    #[test]
    fn qa_report_stale_temp_file_is_replaced_not_appended() {
        let dir = tempfile::tempdir().expect("temp dir");
        let handoff = handoff_in(dir.path());
        fs::create_dir_all(handoff.parent().expect("folder")).expect("folder");
        fs::write(
            temp_path(&path(&handoff)),
            "a much longer stale leftover from a crash ".repeat(20),
        )
        .expect("leftover");

        write(&handoff, &report()).expect("written");

        assert_eq!(read(&handoff).expect("read"), Some(report()));
        assert!(fs::symlink_metadata(temp_path(&path(&handoff))).is_err());
    }
}
