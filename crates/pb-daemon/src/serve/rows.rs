//! What `pb-core` knows about a patch, as the RPC lists it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::Timestamp;
use pb_core::{PatchId, PatchState, PatchStatus, RunKey, RunPhase, RunSummary, ValidWorkflow};
use pb_proto::{AskView, PatchSummary, PatchView, RunState, RunView, StepView, Stuck, TakenEdge};

/// The Patches-list row for what the decider folded.
pub(super) fn summary(patch: PatchId, folded: &pb_core::PatchSummary) -> PatchSummary {
    let current = folded.current.as_ref();
    PatchSummary {
        id: patch,
        name: folded.name.to_string(),
        brief: folded.brief.as_str().to_string(),
        repo: folded.repo.display().to_string(),
        workdir: folded.workdir.display().to_string(),
        branch: folded.branch.as_str().to_string(),
        step: current.map(|run| run.step.clone()),
        run_state: current.and_then(|run| run_state(run.phase)),
        open_asks: u32::try_from(folded.open_asks).unwrap_or(u32::MAX),
        status: folded.status,
        status_since: folded.status_since,
        stuck: None,
    }
}

/// What a patch's view shows besides its row and its asks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Shape {
    steps: Vec<StepView>,
    edges_taken: Vec<TakenEdge>,
    /// Every run the patch spawned, in any phase, with where its valid
    /// handoff was when it ended.
    pub(super) handoffs: BTreeMap<RunKey, Option<PathBuf>>,
}

/// The steps of the current phase's workflow in order, each with the runs
/// it had, and the edges the phase took.
pub(super) fn shape(
    workflow: &ValidWorkflow,
    state: &PatchState,
    handoffs: &BTreeMap<RunKey, Option<PathBuf>>,
) -> Shape {
    let runs = state.runs();
    let steps = workflow
        .workflow()
        .steps
        .iter()
        .map(|step| StepView {
            id: step.id().clone(),
            kind: step.kind(),
            max_runs: workflow.max_runs(step.id()),
            runs: runs
                .iter()
                .filter(|run| run.step == *step.id())
                .map(run_view)
                .collect(),
        })
        .collect();
    Shape {
        steps,
        edges_taken: taken_edges(workflow, state),
        handoffs: handoffs.clone(),
    }
}

/// The edges the phase took, with their ends. An id the workflow lacks is a
/// bug; it is skipped with a warning rather than failing the view.
fn taken_edges(workflow: &ValidWorkflow, state: &PatchState) -> Vec<TakenEdge> {
    let edges = &workflow.workflow().edges;
    state
        .edges_taken()
        .iter()
        .filter_map(|id| {
            let Some(edge) = edges.get(usize::try_from(id.get()).unwrap_or(usize::MAX)) else {
                tracing::warn!(
                    edge = id.get(),
                    "a taken edge is not in the phase's workflow"
                );
                return None;
            };
            Some(TakenEdge {
                id: *id,
                from: edge.from.clone(),
                to: edge.to.clone(),
                label: edge.label.clone(),
            })
        })
        .collect()
}

fn run_view(run: &RunSummary) -> RunView {
    RunView {
        key: run.key.clone(),
        state: run_state(run.phase).unwrap_or(RunState::Pending),
        outcome: run.outcome.clone(),
        // What the run cap counts: the run's number for its step.
        runs_used: run.key.path.last().map_or(1, |segment| segment.n.into()),
        terminal: run.terminal,
        handoff: run.handed_off,
    }
}

/// One patch with its steps, runs and asks.
pub(super) fn view(summary: PatchSummary, shape: &Shape, asks: Vec<AskView>) -> PatchView {
    PatchView {
        summary,
        steps: shape.steps.clone(),
        edges_taken: shape.edges_taken.clone(),
        asks,
    }
}

/// A patch the daemon can't read: only its id is known.
pub(super) fn unreadable(patch: PatchId, error: String) -> PatchSummary {
    PatchSummary {
        id: patch,
        name: String::new(),
        brief: String::new(),
        repo: String::new(),
        workdir: String::new(),
        branch: String::new(),
        step: None,
        run_state: None,
        open_asks: 0,
        status: PatchStatus::Waiting,
        status_since: Timestamp::UNIX_EPOCH,
        stuck: Some(Stuck { error }),
    }
}

fn run_state(phase: RunPhase) -> Option<RunState> {
    match phase {
        RunPhase::Pending => Some(RunState::Pending),
        RunPhase::Live => Some(RunState::Live),
        RunPhase::Exited => Some(RunState::Exited),
        RunPhase::Done => Some(RunState::Done),
        // A phase this build doesn't know shows as none.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use pb_core::{Branch, Brief, PatchName};

    use super::*;

    #[test]
    fn patch_summary_says_since_when_its_status_holds() {
        let since = Timestamp::from_second(1_800_000_240).unwrap();
        let folded = pb_core::PatchSummary {
            name: PatchName::new("rate-limit").unwrap(),
            brief: Brief::new("Rate-limit the API"),
            repo: PathBuf::from("/repo"),
            workdir: PathBuf::from("/worktrees/rate-limit"),
            branch: Branch::new("pb/rate-limit"),
            current: None,
            open_asks: 1,
            status: PatchStatus::NeedsYou,
            status_since: since,
        };

        let row = summary(PatchId::from_uuid(uuid::Uuid::nil()), &folded);

        assert_eq!(row.status_since, since);
    }
}
