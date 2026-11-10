//! What the rail says about the picked patch: its facts and its runs.

use pb_proto::{PatchSummary, PatchView, RunView, StepId};

use crate::components::Tone;

/// The facts of a patch the rail shows under the ask card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PatchFacts {
    pub(crate) workdir: String,
    pub(crate) branch: String,
    /// The brief's first line.
    pub(crate) brief: String,
}

/// The facts the Patch section shows for `summary`.
pub(crate) fn patch_facts(_summary: &PatchSummary) -> PatchFacts {
    todo!()
}

/// One run as the Runs section lists it: its step and view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunRow {
    pub(crate) step: StepId,
    pub(crate) run: RunView,
}

/// What one row of the Runs section says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunLine {
    pub(crate) step: StepId,
    pub(crate) key: String,
    pub(crate) tone: Tone,
    /// The outcome's name; none while the run has none.
    pub(crate) outcome: Option<String>,
    pub(crate) time: Option<String>,
}

/// The patch's runs, newest first: a run never started comes first, then by
/// start (by end for one closed before it started), later run keys first.
pub(crate) fn runs_newest_first(_view: &PatchView) -> Vec<RunRow> {
    todo!()
}

/// A run's time text at `now_second`: elapsed while it has a start and no
/// end, the duration once ended, none without a start.
pub(crate) fn run_time(_run: &RunView, _now_second: i64) -> Option<String> {
    todo!()
}

/// The rows of the Runs section at `now_second`.
pub(crate) fn run_lines(_view: &PatchView, _now_second: i64) -> Vec<RunLine> {
    todo!()
}

/// Whether a shown run is running its clock: it has a start and no end.
pub(crate) fn has_live_clock(_view: &PatchView) -> bool {
    todo!()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn run(started: Option<&str>, ended: Option<&str>) -> RunView {
        serde_json::from_value(json!({
            "key": "p1/impl#1", "state": "live", "outcome": null, "runs_used": 1,
            "terminal": null, "handoff": false, "started": started, "ended": ended,
        }))
        .expect("a run view")
    }

    const T100: &str = "1970-01-01T00:01:40Z";
    const T160: &str = "1970-01-01T00:02:40Z";

    #[test]
    fn a_run_without_a_start_has_no_time() {
        assert_eq!(run_time(&run(None, Some(T160)), 1000), None);
        assert_eq!(run_time(&run(None, None), 1000), None);
    }

    #[test]
    fn a_live_run_shows_the_time_since_its_start() {
        assert_eq!(
            run_time(&run(Some(T100), None), 145).as_deref(),
            Some("45s")
        );
    }

    #[test]
    fn an_ended_run_shows_its_duration_whatever_the_clock() {
        assert_eq!(
            run_time(&run(Some(T100), Some(T160)), 99_999).as_deref(),
            Some("1m")
        );
    }
}
