//! What `pb-core` knows about a patch, as the RPC lists it.

use pb_core::{PatchId, PatchStatus, RunPhase};
use pb_proto::{PatchSummary, RunState, Stuck};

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
