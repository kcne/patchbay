//! What `pb-core` knows about a patch, as the RPC lists it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use pb_core::{
    EdgeId, PatchId, PatchState, PatchStatus, RunKey, RunPhase, RunSummary, ValidWorkflow,
};
use pb_proto::{AskView, PatchSummary, PatchView, RunState, RunView, StepView, Stuck};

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
        stuck: None,
    }
}

/// What a patch's view shows besides its row and its asks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Shape {
    steps: Vec<StepView>,
    edges_taken: Vec<EdgeId>,
    /// Where each done run's valid handoff was when it ended.
    pub(super) handoffs: BTreeMap<RunKey, PathBuf>,
}

impl Shape {
    /// Whether the patch has a run with this key.
    pub(super) fn has_run(&self, key: &RunKey) -> bool {
        self.steps
            .iter()
            .any(|step| step.runs.iter().any(|run| run.key == *key))
    }
}

/// The steps of the current sweep's workflow in order, each with the runs
/// it had, and the edges the sweep took.
pub(super) fn shape(
    workflow: &ValidWorkflow,
    state: &PatchState,
    handoffs: &BTreeMap<RunKey, PathBuf>,
) -> Shape {
    let runs = state.runs();
    let steps = workflow
        .workflow()
        .steps
        .iter()
        .map(|step| StepView {
            id: step.id().clone(),
            kind: step.kind(),
            runs: runs
                .iter()
                .filter(|run| run.step == *step.id())
                .map(run_view)
                .collect(),
        })
        .collect();
    Shape {
        steps,
        edges_taken: state.edges_taken().to_vec(),
        handoffs: handoffs.clone(),
    }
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
