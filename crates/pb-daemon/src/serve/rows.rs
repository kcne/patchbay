//! What `pb-core` knows about a patch, as the RPC lists it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::terminals::RunOf;
use jiff::Timestamp;
use pb_core::{
    CommitSha, Driver, EdgeId, PatchId, PatchState, PatchStatus, RunKey, RunPhase, RunSummary,
    TerminalId, ValidWorkflow,
};
use pb_proto::{
    AskView, EdgeView, GraphView, PatchSummary, PatchTerminalView, PatchView, RunState, RunView,
    StepView, Stuck, TakenEdge,
};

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
        title: folded.title.clone(),
        step: current.map(|run| run.step.clone()),
        run_state: current.and_then(|run| run_state(run.phase)),
        open_asks: u32::try_from(folded.open_asks).unwrap_or(u32::MAX),
        status: folded.status,
        status_since: folded.status_since,
        stuck: None,
        remote_url: None,
    }
}

/// What a patch's view shows besides its row and its asks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Shape {
    steps: Vec<StepView>,
    edges_taken: Vec<TakenEdge>,
    graph: Option<GraphView>,
    /// Whether the patch's branch was there before it, so a delete keeps it.
    pub(super) reused_branch: bool,
    /// The patch whose Conductor started this one, if one did (D53).
    pub(super) parent: Option<PatchId>,
    /// The patch's own terminals, oldest first.
    terminals: Vec<PatchTerminalView>,
    /// Every run the patch spawned, in any phase, with where its valid
    /// handoff was when it ended.
    pub(super) handoffs: BTreeMap<RunKey, Option<PathBuf>>,
    /// The current phase's runs in spawn order, with their restore points.
    pub(super) restore_points: Vec<RunPoints>,
}

/// Where the workdir was when a run started and when it last ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RunPoints {
    pub(super) key: RunKey,
    pub(super) start: Option<CommitSha>,
    pub(super) end: Option<CommitSha>,
}

impl Shape {
    /// The patch terminal `terminal`, if the patch ever opened it.
    pub(super) fn patch_terminal(&self, terminal: TerminalId) -> Option<&PatchTerminalView> {
        self.terminals.iter().find(|tab| tab.terminal == terminal)
    }

    /// The runs that wait for a terminal or have one running.
    pub(super) fn unfinished_runs(&self) -> impl Iterator<Item = &RunKey> {
        self.steps
            .iter()
            .flat_map(|step| &step.runs)
            .filter(|run| matches!(run.state, RunState::Pending | RunState::Live))
            .map(|run| &run.key)
    }

    /// Whether a patch terminal is open.
    pub(super) fn has_open_terminals(&self) -> bool {
        self.terminals.iter().any(|tab| tab.closed.is_none())
    }

    /// Which run of the current phase has this terminal, and whether it ended.
    pub(super) fn run_of(&self, terminal: TerminalId) -> RunOf {
        if let Some(tab) = self.patch_terminal(terminal) {
            return if tab.closed.is_some() {
                RunOf::Ended
            } else {
                RunOf::Live
            };
        }
        let run = self
            .steps
            .iter()
            .flat_map(|step| &step.runs)
            .find(|run| run.terminal == Some(terminal));
        match run {
            None => RunOf::None,
            Some(run) if run.ended.is_some() => RunOf::Ended,
            Some(_) => RunOf::Live,
        }
    }
}

/// The steps of the current phase's driver in order, each with the runs it
/// had, and the edges the phase took. Only a workflow driver has a graph: a
/// session's one `session` step is not a workflow the person drew.
pub(super) fn shape(
    driver: &Driver,
    state: &PatchState,
    handoffs: &BTreeMap<RunKey, Option<PathBuf>>,
) -> Shape {
    let session;
    let workflow = match driver.workflow() {
        Some(workflow) => workflow,
        None => {
            session = driver.graph();
            &session
        }
    };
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
        graph: driver.workflow().map(graph),
        reused_branch: state.reuses_branch(),
        parent: state.parent(),
        terminals: state
            .patch_terminals()
            .iter()
            .map(|tab| PatchTerminalView {
                terminal: tab.terminal,
                kind: tab.kind,
                opened: tab.opened,
                closed: tab.closed,
            })
            .collect(),
        handoffs: handoffs.clone(),
        restore_points: runs
            .iter()
            .map(|run| RunPoints {
                key: run.key.clone(),
                start: run.restore_point.clone(),
                end: run.end_restore_point.clone(),
            })
            .collect(),
    }
}

/// Every edge of the workflow, taken or not, and the file's `[layout]`.
fn graph(workflow: &ValidWorkflow) -> GraphView {
    let workflow = workflow.workflow();
    let edges = workflow
        .edges
        .iter()
        .enumerate()
        .map(|(index, edge)| EdgeView {
            id: EdgeId::new(u32::try_from(index).unwrap_or(u32::MAX)),
            from: edge.from.clone(),
            to: edge.to.clone(),
            on: edge.on.clone(),
            label: edge.label.clone(),
        })
        .collect();
    GraphView {
        edges,
        layout: workflow.layout.0.clone(),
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
        started: run.started,
        ended: run.ended,
    }
}

/// One patch with its steps, runs and asks.
pub(super) fn view(summary: PatchSummary, shape: &Shape, asks: Vec<AskView>) -> PatchView {
    PatchView {
        terminals: shape.terminals.clone(),
        summary,
        steps: shape.steps.clone(),
        edges_taken: shape.edges_taken.clone(),
        graph: shape.graph.clone(),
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
        title: None,
        step: None,
        run_state: None,
        open_asks: 0,
        status: PatchStatus::Waiting,
        // Unknown: the patch's events can't be read. The wire doc says the
        // epoch means that, so clients hide the age of a stuck row.
        status_since: Timestamp::UNIX_EPOCH,
        stuck: Some(Stuck { error }),
        remote_url: None,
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
    use pb_core::{
        AskId, AskKind, Autonomy, Branch, Brief, Decider, Driver, EdgeId, HandoffSha, HarnessId,
        Origin, Outcome, Patch, PatchEvent, PatchName, PhaseNumber, RunNumber, SessionId,
        SpawnedBy, StepId, TerminalId, WantKind, Why, WorkdirSpec, Workflow, WorkflowId,
    };
    use uuid::Uuid;

    use super::*;

    const AGENT: &str = r#"
name = "agent"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
"#;

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + second).unwrap()
    }

    fn key() -> RunKey {
        RunKey::graph(
            PhaseNumber::FIRST,
            StepId::new("impl").unwrap(),
            RunNumber::new(1).unwrap(),
        )
    }

    /// A patch that went to needs-you at second 9 and has had only run
    /// output after it.
    fn history() -> Vec<PatchEvent> {
        let workflow = Workflow::from_toml(WorkflowId::new("test").unwrap(), AGENT)
            .unwrap()
            .validate()
            .unwrap();
        vec![
            PatchEvent::PatchOpened {
                name: PatchName::new("rate-limit").unwrap(),
                patch: PatchId::from_uuid(Uuid::from_u128(1)),
                brief: Brief::new("Rate-limit the API"),
                workdir: WorkdirSpec::Worktree {
                    repo: PathBuf::from("/repo"),
                    path: PathBuf::from("/worktrees/rate-limit"),
                },
                branch: Branch::new("pb/rate-limit"),
                autonomy: Autonomy::Manual,
                by: pb_core::By::Person,
                parent: None,
                at: at(0),
            },
            PatchEvent::PhaseStarted {
                phase: PhaseNumber::FIRST,
                driver: Driver::Workflow(Box::new(workflow)),
                origin: Origin::Brief,
                input: None,
                at: at(0),
            },
            PatchEvent::WorkdirReady {
                path: PathBuf::from("/worktrees/rate-limit"),
                branch: Branch::new("pb/rate-limit"),
                base: None,
                at: at(1),
            },
            PatchEvent::RunSpawned {
                key: key(),
                parent: None,
                by: SpawnedBy::Graph,
                seq: 1,
                note: None,
                session: None,
                at: at(2),
            },
            PatchEvent::AskOpened {
                ask: AskId::from_uuid(Uuid::from_u128(2)),
                kind: AskKind::Next,
                run: Some(key()),
                why: Some(Why::Failed(WantKind::Workdir)),
                text: "stuck".to_string(),
                choices: vec![],
                at: at(9),
            },
            PatchEvent::TerminalStarted {
                key: key(),
                terminal: TerminalId::from_uuid(Uuid::from_u128(3)),
                restore_point: None,
                at: at(12),
            },
            PatchEvent::SessionBound {
                of: pb_core::SessionOf::Run(key()),
                session: SessionId::new("session-1").unwrap(),
                harness: HarnessId::ClaudeCode,
                version: "1.0.0".to_string(),
                cwd: PathBuf::from("/worktrees/rate-limit"),
                at: at(13),
            },
            PatchEvent::HandoffWritten {
                key: key(),
                path: PathBuf::from("/worktrees/rate-limit/.patchbay/handoff.md"),
                sha: HandoffSha::new("5d41402abc4b2a76b9719d911017c592"),
                at: at(14),
            },
        ]
    }

    #[test]
    fn patch_summary_says_since_when_its_status_holds() {
        let state = history()
            .iter()
            .fold(PatchState::default(), |state, event| {
                Patch::evolve(state, event)
            });
        let folded = state.summary().unwrap();

        let row = summary(PatchId::from_uuid(Uuid::from_u128(1)), &folded);

        assert_eq!(row.status, PatchStatus::NeedsYou);
        assert_eq!(row.status_since, at(9));
    }

    fn custom(on: &str) -> Outcome {
        Outcome::Custom(pb_core::CustomOutcome::new(on).unwrap())
    }

    fn run_after(extra: Vec<PatchEvent>) -> RunView {
        let state = history()
            .into_iter()
            .chain(extra)
            .fold(PatchState::default(), |state, event| {
                Patch::evolve(state, &event)
            });
        run_view(&state.runs()[0])
    }

    #[test]
    fn a_run_view_carries_its_start_and_end() {
        let done = PatchEvent::RunDone {
            key: key(),
            outcome: Some(Outcome::Success),
            handoff: None,
            restore_point: None,
            at: at(30),
        };

        let view = run_after(vec![done]);

        assert_eq!(view.started, Some(at(12)));
        assert_eq!(view.ended, Some(at(30)));
    }

    #[test]
    fn a_live_run_view_has_no_end() {
        let view = run_after(vec![]);

        assert_eq!(view.started, Some(at(12)));
        assert_eq!(view.ended, None);
    }

    #[test]
    fn a_pending_run_view_has_neither() {
        let mut events = history();
        events.retain(|event| !matches!(event, PatchEvent::TerminalStarted { .. }));
        let state = events.iter().fold(PatchState::default(), |state, event| {
            Patch::evolve(state, event)
        });

        let view = run_view(&state.runs()[0]);

        assert_eq!((view.started, view.ended), (None, None));
    }

    #[test]
    fn patch_view_carries_the_phase_graph() {
        let workflow = Workflow::from_toml(
            WorkflowId::new("ship").unwrap(),
            include_str!("../../../../.patchbay/workflows/ship.toml"),
        )
        .unwrap()
        .validate()
        .unwrap();
        let state = PatchState::default();
        let folded_summary = summary(
            PatchId::from_uuid(Uuid::from_u128(1)),
            &history()
                .iter()
                .fold(PatchState::default(), |state, event| {
                    Patch::evolve(state, event)
                })
                .summary()
                .unwrap(),
        );

        let shape = shape(
            &Driver::Workflow(Box::new(workflow)),
            &state,
            &BTreeMap::new(),
        );
        let view = view(folded_summary, &shape, vec![]);

        let graph = view.graph.unwrap();
        let on = |from: &str, to: &str| {
            graph
                .edges
                .iter()
                .find(|edge| edge.from.as_str() == from && edge.to.as_str() == to)
                .map(|edge| edge.on.clone())
        };
        assert_eq!(graph.edges.len(), 6);
        assert_eq!(on("resolve", "pr"), Some(Some(custom("done"))));
        assert_eq!(on("resolve", "inspect"), Some(Some(custom("inspect"))));
        assert_eq!(on("resolve", "blocked"), Some(Some(custom("blocked"))));
        assert_eq!(on("prep", "build"), Some(None));
    }

    #[test]
    fn a_session_phase_has_no_graph_in_the_view() {
        let session = Driver::Session {
            harness: pb_core::HarnessId::ClaudeCode,
            model: None,
            effort: None,
        };

        let shape = shape(&session, &PatchState::default(), &BTreeMap::new());

        assert_eq!(shape.graph, None);
    }

    #[test]
    fn a_taken_edge_the_workflow_lacks_is_left_out_of_the_view() {
        let mut events = history();
        events.push(PatchEvent::EdgeTaken {
            from: key(),
            edge: EdgeId::new(7),
            outcome: Outcome::Success,
            at: at(15),
        });
        let state = events.iter().fold(PatchState::default(), |state, event| {
            Patch::evolve(state, event)
        });
        let workflow = Workflow::from_toml(WorkflowId::new("test").unwrap(), AGENT)
            .unwrap()
            .validate()
            .unwrap();

        assert_eq!(state.edges_taken(), [EdgeId::new(7)]);
        assert!(taken_edges(&workflow, &state).is_empty());
    }
    fn agent_shape(extra: Vec<PatchEvent>) -> Shape {
        let workflow = Workflow::from_toml(WorkflowId::new("test").unwrap(), AGENT)
            .unwrap()
            .validate()
            .unwrap();
        let state = history()
            .into_iter()
            .chain(extra)
            .fold(PatchState::default(), |state, event| {
                Patch::evolve(state, &event)
            });
        shape(
            &Driver::Workflow(Box::new(workflow)),
            &state,
            &BTreeMap::new(),
        )
    }

    #[test]
    fn a_runs_terminal_is_live_until_the_run_ends() {
        let terminal = TerminalId::from_uuid(Uuid::from_u128(3));
        let done = PatchEvent::RunDone {
            key: key(),
            outcome: Some(Outcome::Success),
            handoff: None,
            restore_point: None,
            at: at(30),
        };

        assert_eq!(agent_shape(vec![]).run_of(terminal), RunOf::Live);
        assert_eq!(agent_shape(vec![done]).run_of(terminal), RunOf::Ended);
        assert_eq!(
            agent_shape(vec![]).run_of(TerminalId::from_uuid(Uuid::from_u128(9))),
            RunOf::None
        );
    }
}
