//! The Patch decider (D11): routes one brief through its workflow, from
//! `StartPatch` along the edges its runs' outcomes pick, until it halts or completes.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    AskId, AskKind, Autonomy, Decider, Edge, EdgeId, Outcome, ParseError, PatchId, PatchStatus,
    RunNumber, Step, StepId, StepKind, TerminalId, ValidWorkflow, WorkflowFingerprint,
};

mod json;
#[cfg(test)]
mod tests;

pub use json::EventReadError;

/// The Patch aggregate (D11): routes one brief through its workflow.
pub struct Patch;

/// What the Patch decider knows, folded from its events.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PatchState {
    /// None until `PatchCreated`.
    started: Option<Started>,
}

/// A started patch: its pinned workflow and where it is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Started {
    workflow: ValidWorkflow,
    /// Where the patch is in its lifecycle.
    phase: Phase,
    /// The latest run of each step entered so far.
    runs: BTreeMap<StepId, RunNumber>,
    /// How many times the patch took each edge; loop caps count these.
    edge_takes: BTreeMap<EdgeId, u32>,
}

/// Where a started patch is, with only the data that phase has.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    /// The worktree was requested and isn't ready yet.
    AwaitingWorktree,
    /// Run `run` of `step` requested its terminal, which hasn't started yet.
    AwaitingTerminal { step: StepId, run: RunNumber },
    /// Run `run` of `step` is in progress in `terminal`.
    Running {
        step: StepId,
        run: RunNumber,
        terminal: TerminalId,
    },
    /// Run `run` of review `step` waits for a person to answer `ask`.
    AwaitingReview {
        step: StepId,
        run: RunNumber,
        ask: AskId,
    },
    /// Patchbay halted the patch at run `run` of `step`; `ask` says why.
    Halted {
        step: StepId,
        run: RunNumber,
        ask: AskId,
    },
    /// The patch completed.
    Completed,
}

/// What the daemon asks the Patch decider to do.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchCommand {
    /// Start a patch: request its worktree.
    StartPatch {
        patch: PatchId,
        workflow: ValidWorkflow,
        brief: Brief,
        branch: Branch,
        autonomy: Autonomy,
        now: Timestamp,
    },
    /// The daemon created the worktree; `ask` is used if the start step raises one.
    WorktreeCreated {
        path: PathBuf,
        branch: Branch,
        ask: AskId,
        now: Timestamp,
    },
    /// The daemon started the requested terminal.
    TerminalStarted {
        terminal: TerminalId,
        now: Timestamp,
    },
    /// The run's terminal finished with `outcome`; `ask` is used if routing raises an ask.
    RunFinished {
        terminal: TerminalId,
        outcome: Outcome,
        ask: AskId,
        now: Timestamp,
    },
    /// A person answered the open review ask with `outcome`; `next_ask` is
    /// used if routing raises an ask.
    HumanAnswered {
        ask: AskId,
        outcome: Outcome,
        next_ask: AskId,
        now: Timestamp,
    },
}

/// What happened to a patch; the log of these is the patch (D8).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchEvent {
    /// The patch exists, pinned to its workflow.
    PatchCreated {
        patch: PatchId,
        /// Boxed: a workflow dwarfs every other event.
        workflow: Box<ValidWorkflow>,
        workflow_fingerprint: WorkflowFingerprint,
        brief: Brief,
        branch: Branch,
        autonomy: Autonomy,
        at: Timestamp,
    },
    /// Effect: the daemon should create the patch's worktree on `branch`.
    WorktreeRequested { branch: Branch, at: Timestamp },
    /// The worktree exists at `path`.
    WorktreeReady {
        path: PathBuf,
        branch: Branch,
        at: Timestamp,
    },
    /// The patch entered `step`, starting its run `run`.
    StepEntered {
        step: StepId,
        run: RunNumber,
        at: Timestamp,
    },
    /// Effect: the daemon should start a terminal for the run.
    TerminalRequested {
        step: StepId,
        run: RunNumber,
        kind: TerminalKind,
        at: Timestamp,
    },
    /// Effect: an ask goes to the ask queue.
    AskRaised {
        ask: AskId,
        kind: AskKind,
        step: StepId,
        run: RunNumber,
        /// What the person is asked.
        text: String,
        at: Timestamp,
    },
    /// The run's terminal started.
    RunStarted {
        terminal: TerminalId,
        step: StepId,
        run: RunNumber,
        at: Timestamp,
    },
    /// The run ended with `outcome`.
    RunFinished {
        step: StepId,
        run: RunNumber,
        outcome: Outcome,
        at: Timestamp,
    },
    /// The patch followed `edge` because the run ended with `outcome`.
    EdgeTaken {
        edge: EdgeId,
        outcome: Outcome,
        at: Timestamp,
    },
    /// Taking `edge` again would pass its loop cap.
    LoopCapReached { edge: EdgeId, at: Timestamp },
    /// Patchbay halted the patch; a halted ask says why.
    PatchHalted { at: Timestamp },
    /// The patch reached a step with no edges out and ended on its default outcome.
    PatchCompleted { at: Timestamp },
}

impl PatchEvent {
    /// The stored `type`: the variant's name.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::PatchCreated { .. } => "PatchCreated",
            Self::WorktreeRequested { .. } => "WorktreeRequested",
            Self::WorktreeReady { .. } => "WorktreeReady",
            Self::StepEntered { .. } => "StepEntered",
            Self::TerminalRequested { .. } => "TerminalRequested",
            Self::AskRaised { .. } => "AskRaised",
            Self::RunStarted { .. } => "RunStarted",
            Self::RunFinished { .. } => "RunFinished",
            Self::EdgeTaken { .. } => "EdgeTaken",
            Self::LoopCapReached { .. } => "LoopCapReached",
            Self::PatchHalted { .. } => "PatchHalted",
            Self::PatchCompleted { .. } => "PatchCompleted",
        }
    }

    /// The stored `v` (D25); 1 for every event today.
    pub fn version(&self) -> u32 {
        1
    }

    /// When it happened.
    pub fn at(&self) -> Timestamp {
        match self {
            Self::PatchCreated { at, .. }
            | Self::WorktreeRequested { at, .. }
            | Self::WorktreeReady { at, .. }
            | Self::StepEntered { at, .. }
            | Self::TerminalRequested { at, .. }
            | Self::AskRaised { at, .. }
            | Self::RunStarted { at, .. }
            | Self::RunFinished { at, .. }
            | Self::EdgeTaken { at, .. }
            | Self::LoopCapReached { at, .. }
            | Self::PatchHalted { at }
            | Self::PatchCompleted { at } => *at,
        }
    }
}

/// What a terminal runs: a harness for agent and route steps, a command for shell steps.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalKind {
    /// An agent CLI, the step's harness.
    Agent,
    /// The step's shell command.
    Shell,
}

/// Why the Patch decider rejected a command.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PatchError {
    /// The patch was already started.
    #[error("the patch was already started")]
    AlreadyStarted,
    /// The patch hasn't been started yet.
    #[error("the patch hasn't been started")]
    NotStarted,
    /// The patch already has its worktree.
    #[error("the patch already has its worktree")]
    WorktreeAlreadyReady,
    /// No terminal was requested, so none can start.
    #[error("no terminal was requested")]
    NoTerminalRequested,
    /// The workflow has no step with this id.
    #[error("the workflow has no step `{0}`")]
    UnknownStep(StepId),
    /// Patches can't enter this kind of step yet.
    #[error("a {0} step isn't supported yet")]
    UnsupportedStep(StepKind),
    /// No run of the current step has started, so none can finish.
    #[error("no run is in progress")]
    NoRunInProgress,
    /// The command names another terminal than the current run's.
    #[error("terminal `{0}` isn't the current run's")]
    WrongTerminal(TerminalId),
    /// A review step ends when a person answers its ask, not when a terminal finishes.
    #[error("the review step waits for a person's answer")]
    AwaitingReview,
    /// The patch isn't in a review step, so there is nothing to answer.
    #[error("the patch isn't in a review step")]
    NotAReview,
    /// The patch has no open review ask with this id.
    #[error("the patch has no open review ask `{0}`")]
    UnknownAsk(AskId),
    /// A step of this kind can't end with this outcome.
    #[error("a {kind} step can't end with `{outcome}`")]
    OutcomeNotForKind { kind: StepKind, outcome: Outcome },
    /// The patch halted; it takes no more runs until a person answers.
    #[error("the patch has halted")]
    Halted,
    /// The patch completed.
    #[error("the patch has completed")]
    Completed,
}

/// The issue or note a patch carries out.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Brief(String);

impl Brief {
    /// Wraps the brief's text.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The brief's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A git branch name, e.g. `pb/rate-limit`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Branch(String);

impl Branch {
    /// Wraps a branch name.
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// The branch name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A patch's short readable name, e.g. `rate-limit`: lowercase ASCII letters,
/// digits and `-`, not starting with `-`. Safe as one folder name and in `pb/<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PatchName(String);

impl PatchName {
    /// Parses a patch name; fails on anything that isn't safe as one path segment.
    pub fn new(name: impl Into<String>) -> Result<Self, ParseError> {
        let name = name.into();
        let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if name.is_empty() || name.starts_with('-') || !name.chars().all(allowed) {
            return Err(ParseError::InvalidPatchName { name });
        }
        Ok(Self(name))
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PatchName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl Decider for Patch {
    type State = PatchState;
    type Command = PatchCommand;
    type Event = PatchEvent;
    type Error = PatchError;

    fn decide(state: &PatchState, cmd: &PatchCommand) -> Result<Vec<PatchEvent>, PatchError> {
        match cmd {
            PatchCommand::StartPatch {
                patch,
                workflow,
                brief,
                branch,
                autonomy,
                now,
            } => state.start(*patch, workflow, brief, branch, *autonomy, *now),
            PatchCommand::WorktreeCreated {
                path,
                branch,
                ask,
                now,
            } => state.live()?.create_worktree(path, branch, *ask, *now),
            PatchCommand::TerminalStarted { terminal, now } => {
                state.live()?.start_terminal(*terminal, *now)
            }
            PatchCommand::RunFinished {
                terminal,
                outcome,
                ask,
                now,
            } => state.live()?.finish_run(*terminal, outcome, *ask, *now),
            PatchCommand::HumanAnswered {
                ask,
                outcome,
                next_ask,
                now,
            } => state.live()?.answer(*ask, outcome, *next_ask, *now),
        }
    }

    fn evolve(mut state: PatchState, event: &PatchEvent) -> PatchState {
        if let PatchEvent::PatchCreated { workflow, .. } = event {
            state.started = Some(Started {
                workflow: ValidWorkflow::clone(workflow),
                phase: Phase::AwaitingWorktree,
                runs: BTreeMap::new(),
                edge_takes: BTreeMap::new(),
            });
        } else if let Some(started) = state.started.as_mut() {
            started.evolve(event);
        }
        state
    }

    fn initial() -> PatchState {
        PatchState::default()
    }
}

impl PatchState {
    /// The patch's status: None before `PatchCreated`; Running while it awaits
    /// its worktree or a terminal or a run is in progress; NeedsYou at a review
    /// or halted ask; Done once completed.
    pub fn status(&self) -> Option<PatchStatus> {
        let status = match self.started.as_ref()?.phase {
            Phase::AwaitingWorktree | Phase::AwaitingTerminal { .. } | Phase::Running { .. } => {
                PatchStatus::Running
            }
            Phase::AwaitingReview { .. } | Phase::Halted { .. } => PatchStatus::NeedsYou,
            Phase::Completed => PatchStatus::Done,
        };
        Some(status)
    }

    /// Starts the patch: pins its workflow and requests its worktree.
    fn start(
        &self,
        patch: PatchId,
        workflow: &ValidWorkflow,
        brief: &Brief,
        branch: &Branch,
        autonomy: Autonomy,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        if self.started.is_some() {
            return Err(PatchError::AlreadyStarted);
        }
        // Checked now, so no worktree is created for a patch that can't run.
        let start = &workflow.workflow().start;
        let kind = workflow
            .workflow()
            .step(start)
            .ok_or_else(|| PatchError::UnknownStep(start.clone()))?
            .kind();
        if !can_enter(kind) {
            return Err(PatchError::UnsupportedStep(kind));
        }
        Ok(vec![
            PatchEvent::PatchCreated {
                patch,
                workflow: Box::new(workflow.clone()),
                workflow_fingerprint: workflow.workflow().fingerprint(),
                brief: brief.clone(),
                branch: branch.clone(),
                autonomy,
                at: now,
            },
            PatchEvent::WorktreeRequested {
                branch: branch.clone(),
                at: now,
            },
        ])
    }

    /// The started patch, while it still takes commands: checked before any
    /// other, so an ended patch reports why it ended.
    fn live(&self) -> Result<&Started, PatchError> {
        let started = self.started.as_ref().ok_or(PatchError::NotStarted)?;
        match started.phase {
            Phase::Halted { .. } => Err(PatchError::Halted),
            Phase::Completed => Err(PatchError::Completed),
            _ => Ok(started),
        }
    }
}

impl Started {
    /// The worktree is ready: enters the start step.
    fn create_worktree(
        &self,
        path: &Path,
        branch: &Branch,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        if self.phase != Phase::AwaitingWorktree {
            return Err(PatchError::WorktreeAlreadyReady);
        }
        let mut events = vec![PatchEvent::WorktreeReady {
            path: path.to_path_buf(),
            branch: branch.clone(),
            at: now,
        }];
        let start = self.workflow.workflow().start.clone();
        events.extend(self.enter(start, ask, now)?);
        Ok(events)
    }

    /// The requested terminal started: its run is in progress.
    fn start_terminal(
        &self,
        terminal: TerminalId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        match &self.phase {
            Phase::AwaitingTerminal { step, run } => Ok(vec![PatchEvent::RunStarted {
                terminal,
                step: step.clone(),
                run: *run,
                at: now,
            }]),
            _ => Err(PatchError::NoTerminalRequested),
        }
    }

    /// The current run's terminal finished with `outcome`: routes on it.
    fn finish_run(
        &self,
        terminal: TerminalId,
        outcome: &Outcome,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        match &self.phase {
            Phase::Running {
                step,
                run,
                terminal: current,
            } if *current == terminal => self.finish(step.clone(), *run, outcome, ask, now),
            Phase::Running { .. } => Err(PatchError::WrongTerminal(terminal)),
            Phase::AwaitingReview { .. } => Err(PatchError::AwaitingReview),
            _ => Err(PatchError::NoRunInProgress),
        }
    }

    /// A person answered the open review ask with `outcome`: routes on it.
    fn answer(
        &self,
        ask: AskId,
        outcome: &Outcome,
        next_ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        match &self.phase {
            Phase::AwaitingReview {
                step,
                run,
                ask: open,
            } if *open == ask => self.finish(step.clone(), *run, outcome, next_ask, now),
            Phase::AwaitingReview { .. } => Err(PatchError::UnknownAsk(ask)),
            _ => Err(PatchError::NotAReview),
        }
    }

    /// The step the patch is in and its run, or where it halted; None before
    /// it enters its start step and once it completes. Only tests read it.
    #[cfg(test)]
    fn current(&self) -> Option<(StepId, RunNumber)> {
        match &self.phase {
            Phase::AwaitingTerminal { step, run }
            | Phase::Running { step, run, .. }
            | Phase::AwaitingReview { step, run, .. }
            | Phase::Halted { step, run, .. } => Some((step.clone(), *run)),
            Phase::AwaitingWorktree | Phase::Completed => None,
        }
    }

    /// The kind of `step` in the pinned workflow.
    fn kind(&self, step: &StepId) -> Result<StepKind, PatchError> {
        self.workflow
            .workflow()
            .step(step)
            .map(Step::kind)
            .ok_or_else(|| PatchError::UnknownStep(step.clone()))
    }

    /// Ends run `run` of `step` with `outcome`, then routes on it: takes the
    /// matching edge into the next step, completes the patch at a final
    /// step's default outcome, or halts it with an ask (with id `ask`).
    fn finish(
        &self,
        step: StepId,
        run: RunNumber,
        outcome: &Outcome,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let kind = self.kind(&step)?;
        if !kind.ends_with(outcome) {
            return Err(PatchError::OutcomeNotForKind {
                kind,
                outcome: outcome.clone(),
            });
        }
        let mut events = vec![PatchEvent::RunFinished {
            step: step.clone(),
            run,
            outcome: outcome.clone(),
            at: now,
        }];
        match self.workflow.outgoing_edge(&step, outcome) {
            Some((edge, next)) if self.loop_cap_reached(edge, next) => {
                events.push(PatchEvent::LoopCapReached { edge, at: now });
                events.extend(halt(ask, step, run, "loop cap reached".to_string(), now));
            }
            Some((edge, next)) => {
                events.push(PatchEvent::EdgeTaken {
                    edge,
                    outcome: outcome.clone(),
                    at: now,
                });
                events.extend(self.enter(next.to.clone(), ask, now)?);
            }
            None if self.is_final(&step) && kind.default_outcome().as_ref() == Some(outcome) => {
                events.push(PatchEvent::PatchCompleted { at: now });
            }
            None => events.extend(halt(
                ask,
                step,
                run,
                format!("no route for outcome {outcome}"),
                now,
            )),
        }
        Ok(events)
    }

    /// True when `edge` is a loop edge already taken as often as its cap allows.
    fn loop_cap_reached(&self, id: EdgeId, edge: &Edge) -> bool {
        let taken = self.edge_takes.get(&id).copied().unwrap_or(0);
        self.workflow.loop_edges().contains(&id) && edge.loop_cap.is_some_and(|cap| taken >= cap)
    }

    /// True when no edge leaves `step`.
    fn is_final(&self, step: &StepId) -> bool {
        !self
            .workflow
            .workflow()
            .edges
            .iter()
            .any(|edge| &edge.from == step)
    }

    /// Enters `step` as its next run, then requests what the step needs:
    /// a terminal, or an ask (with id `ask`) for a review step.
    fn enter(
        &self,
        step: StepId,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let kind = self.kind(&step)?;
        let run = self
            .runs
            .get(&step)
            .map_or(RunNumber::FIRST, |run| run.next());
        let effect = match kind {
            StepKind::Agent | StepKind::Route => PatchEvent::TerminalRequested {
                step: step.clone(),
                run,
                kind: TerminalKind::Agent,
                at: now,
            },
            StepKind::Shell => PatchEvent::TerminalRequested {
                step: step.clone(),
                run,
                kind: TerminalKind::Shell,
                at: now,
            },
            StepKind::Review => PatchEvent::AskRaised {
                ask,
                kind: AskKind::Review,
                step: step.clone(),
                run,
                text: self.review_text(&step),
                at: now,
            },
            _ => return Err(PatchError::UnsupportedStep(kind)),
        };
        Ok(vec![PatchEvent::StepEntered { step, run, at: now }, effect])
    }

    /// What a review step's ask says: its prompt, else `Review <step>`.
    fn review_text(&self, step: &StepId) -> String {
        match self.workflow.workflow().step(step) {
            Some(Step::Review(review)) => review
                .prompt
                .clone()
                .unwrap_or_else(|| format!("Review {step}")),
            _ => format!("Review {step}"),
        }
    }

    /// Folds one event; the phase changes only on events that carry its data.
    fn evolve(&mut self, event: &PatchEvent) {
        match event {
            PatchEvent::StepEntered { step, run, .. } => {
                self.runs.insert(step.clone(), *run);
            }
            PatchEvent::TerminalRequested { step, run, .. } => {
                self.phase = Phase::AwaitingTerminal {
                    step: step.clone(),
                    run: *run,
                };
            }
            PatchEvent::RunStarted {
                terminal,
                step,
                run,
                ..
            } => {
                self.phase = Phase::Running {
                    step: step.clone(),
                    run: *run,
                    terminal: *terminal,
                };
            }
            PatchEvent::AskRaised {
                ask,
                kind: AskKind::Review,
                step,
                run,
                ..
            } => {
                self.phase = Phase::AwaitingReview {
                    step: step.clone(),
                    run: *run,
                    ask: *ask,
                };
            }
            PatchEvent::AskRaised {
                ask,
                kind: AskKind::Halted,
                step,
                run,
                ..
            } => {
                self.phase = Phase::Halted {
                    step: step.clone(),
                    run: *run,
                    ask: *ask,
                };
            }
            PatchEvent::EdgeTaken { edge, .. } => {
                *self.edge_takes.entry(*edge).or_insert(0) += 1;
            }
            PatchEvent::PatchCompleted { .. } => self.phase = Phase::Completed,
            _ => {}
        }
    }
}

/// Halts the patch at run `run` of `step`, raising a halted ask that says why.
fn halt(ask: AskId, step: StepId, run: RunNumber, text: String, now: Timestamp) -> [PatchEvent; 2] {
    [
        PatchEvent::PatchHalted { at: now },
        PatchEvent::AskRaised {
            ask,
            kind: AskKind::Halted,
            step,
            run,
            text,
            at: now,
        },
    ]
}

/// Whether a patch can enter a step of this kind yet.
fn can_enter(kind: StepKind) -> bool {
    matches!(
        kind,
        StepKind::Agent | StepKind::Route | StepKind::Shell | StepKind::Review
    )
}
