//! The Patch decider (D11): carries one brief through its sweeps. It records
//! what happened as events and says what must be true now as wants; the
//! daemon makes each want true and reports back through commands.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    AskId, AskKind, Autonomy, CommitSha, Decider, EdgeId, Outcome, ParseError, PatchId,
    PatchStatus, RunKey, RunNumber, Step, StepId, StepKind, SweepNumber, TerminalId, ValidWorkflow,
    WorkflowFingerprint,
};

#[cfg(test)]
mod tests;

/// The Patch aggregate (D11): carries one brief through its sweeps.
pub struct Patch;

/// What the Patch decider knows, folded from its events.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PatchState {
    /// True once `PatchOpened`.
    opened: bool,
    /// True once `WorkdirReady`.
    workdir_ready: bool,
    /// The sweep under way; a patch opens with its first.
    sweep: Option<OpenSweep>,
    /// Every run spawned, by key.
    runs: BTreeMap<RunKey, Run>,
    /// The asks no one has answered yet.
    asks: BTreeSet<AskId>,
    /// The `seq` of the latest `RunSpawned`; 0 before any.
    seq: u32,
}

/// The sweep under way: its pinned workflow and the runs each step has had.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenSweep {
    number: SweepNumber,
    /// Boxed: a workflow dwarfs the rest of the state.
    workflow: Box<ValidWorkflow>,
    /// The latest run of each step entered in this sweep; run caps count these (D22).
    runs_per_step: BTreeMap<StepId, RunNumber>,
}

/// One run: the step it carries out and where it is (D37).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Run {
    step: StepId,
    state: RunState,
}

/// Where a run is. Stopped comes with stop and resume (#50).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunState {
    /// Spawned; its terminal hasn't started.
    Pending,
    /// Its terminal is running.
    Live { terminal: TerminalId },
    /// Finished for good.
    Done,
}

/// What the daemon tells the Patch decider.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchCommand {
    /// Open a patch on `workflow`, from `brief`.
    Open {
        patch: PatchId,
        workflow: ValidWorkflow,
        brief: Brief,
        workdir: WorkdirSpec,
        branch: Branch,
        autonomy: Autonomy,
        now: Timestamp,
    },
    /// The daemon made the patch's workdir.
    WorkdirReady {
        path: PathBuf,
        branch: Branch,
        base: Option<CommitSha>,
        now: Timestamp,
    },
    /// The daemon started `terminal` for run `key`.
    TerminalStarted {
        key: RunKey,
        terminal: TerminalId,
        restore_point: Option<CommitSha>,
        now: Timestamp,
    },
    /// Run `key`'s terminal exited with `outcome`; `ask` is used if routing
    /// opens a `next` ask.
    TerminalExited {
        key: RunKey,
        terminal: TerminalId,
        outcome: Outcome,
        restore_point: Option<CommitSha>,
        ask: AskId,
        now: Timestamp,
    },
}

/// What happened to a patch; the log of these is the patch (D8). Never an
/// effect: what must happen next is a [`PatchWant`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchEvent {
    /// The patch exists.
    PatchOpened {
        patch: PatchId,
        brief: Brief,
        workdir: WorkdirSpec,
        branch: Branch,
        autonomy: Autonomy,
        at: Timestamp,
    },
    /// A sweep started, its workflow pinned in full (D38).
    SweepStarted {
        sweep: SweepNumber,
        driver: Driver,
        /// Boxed: a workflow dwarfs every other event.
        workflow: Box<ValidWorkflow>,
        workflow_fingerprint: WorkflowFingerprint,
        origin: Origin,
        at: Timestamp,
    },
    /// The patch's workdir exists at `path`.
    WorkdirReady {
        path: PathBuf,
        branch: Branch,
        base: Option<CommitSha>,
        at: Timestamp,
    },
    /// Run `key` was spawned; `seq` orders it among all the patch's runs, from 1.
    RunSpawned {
        key: RunKey,
        parent: Option<RunKey>,
        by: SpawnedBy,
        seq: u32,
        at: Timestamp,
    },
    /// Run `key` is live in `terminal`.
    TerminalStarted {
        key: RunKey,
        terminal: TerminalId,
        restore_point: Option<CommitSha>,
        at: Timestamp,
    },
    /// Run `key` is done. Its handoff comes with the handoff gate (#49).
    RunDone {
        key: RunKey,
        outcome: Option<Outcome>,
        restore_point: Option<CommitSha>,
        at: Timestamp,
    },
    /// The sweep followed `edge` out of run `from` because it ended with
    /// `outcome`. A run cap can still keep the edge's step from running.
    EdgeTaken {
        from: RunKey,
        edge: EdgeId,
        outcome: Outcome,
        at: Timestamp,
    },
    /// An ask went to the ask queue.
    AskOpened {
        ask: AskId,
        kind: AskKind,
        key: Option<RunKey>,
        why: Option<Why>,
        options: Vec<AnswerOption>,
        suggested: Option<AnswerOption>,
        /// What the person is asked.
        text: String,
        at: Timestamp,
    },
}

/// What must be true now for a patch; computed, never stored (D11).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchWant {
    /// The patch's workdir exists.
    Workdir,
    /// Run `key` has a live terminal.
    Run {
        key: RunKey,
        resume: Option<Resume>,
        prompt: Option<String>,
    },
    /// Ask `ask` is in the ask queue.
    Ask { ask: AskId },
}

/// How a run's next terminal continues it. Stop and resume (#50) gives it variants.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resume {}

/// Which workdir provider a patch uses. `copy` and `dir` come with their providers.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkdirSpec {
    /// A git worktree on the patch's branch.
    Worktree,
}

/// What decides a sweep's next run (D44). `script` is M2.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Driver {
    /// The sweep's workflow graph.
    Graph,
}

/// What a sweep starts from. A Follow up's handoff comes with #141.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The patch's brief.
    Brief,
}

/// Who spawned a run.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnedBy {
    /// The sweep's graph, entering a step.
    Graph,
}

/// Why a `next` ask opened (D38).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// The run ended with an outcome no edge routes on.
    Ended(Outcome),
    /// An edge led into a step that has had all its runs.
    Cap,
}

/// One legal answer to an ask. The five answers come with #141.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerOption {}

/// Why the Patch decider rejected a command.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PatchError {
    /// The patch was already opened.
    #[error("the patch was already opened")]
    AlreadyOpened,
    /// The patch hasn't been opened yet.
    #[error("the patch hasn't been opened")]
    NotOpened,
    /// The patch already has its workdir.
    #[error("the patch already has its workdir")]
    WorkdirAlreadyReady,
    /// The workflow has no step with this id.
    #[error("the workflow has no step `{0}`")]
    UnknownStep(StepId),
    /// Patches can't enter this kind of step yet.
    #[error("a {0} step isn't supported yet")]
    UnsupportedStep(StepKind),
    /// The patch has no run with this key.
    #[error("the patch has no run `{0}`")]
    UnknownRun(RunKey),
    /// The run has no terminal, so none can exit.
    #[error("run `{0}` isn't live")]
    RunNotLive(RunKey),
    /// The run is live in another terminal.
    #[error("run `{0}` is already live in another terminal")]
    RunAlreadyLive(RunKey),
    /// The run is done; a done run never runs again (D37).
    #[error("run `{0}` is done")]
    RunAlreadyDone(RunKey),
    /// The command names another terminal than the run's.
    #[error("terminal `{0}` isn't the run's")]
    WrongTerminal(TerminalId),
    /// A step of this kind can't end with this outcome.
    #[error("{} step can't end with `{outcome}`", .kind.with_article())]
    OutcomeNotForKind { kind: StepKind, outcome: Outcome },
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
    type Want = PatchWant;
    type Error = PatchError;

    fn decide(state: &PatchState, cmd: &PatchCommand) -> Result<Vec<PatchEvent>, PatchError> {
        todo!()
    }

    fn evolve(state: PatchState, event: &PatchEvent) -> PatchState {
        todo!()
    }

    fn wants(state: &PatchState) -> Vec<PatchWant> {
        todo!()
    }

    fn initial() -> PatchState {
        PatchState::default()
    }
}

impl PatchState {
    /// The patch's status: None before `PatchOpened`; NeedsYou while an ask
    /// is open; else Running.
    pub fn status(&self) -> Option<PatchStatus> {
        todo!()
    }
}
