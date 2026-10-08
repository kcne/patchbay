//! The Patch decider (D11): carries one brief through its sweeps. It records
//! what happened as events and says what must be true now as wants; the
//! daemon makes each want true and reports back through commands.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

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
    /// The asks no one has answered yet, in the order they opened.
    asks: Vec<AskId>,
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
        match cmd {
            PatchCommand::Open { .. } if state.opened => Err(PatchError::AlreadyOpened),
            PatchCommand::Open {
                patch,
                workflow,
                brief,
                workdir,
                branch,
                autonomy,
                now,
            } => open(*patch, workflow, brief, *workdir, branch, *autonomy, *now),
            PatchCommand::WorkdirReady {
                path,
                branch,
                base,
                now,
            } => state.ready_workdir(path, branch, base, *now),
            PatchCommand::TerminalStarted {
                key,
                terminal,
                restore_point,
                now,
            } => state.start_terminal(key, *terminal, restore_point, *now),
            PatchCommand::TerminalExited {
                key,
                terminal,
                outcome,
                restore_point,
                ask,
                now,
            } => state.exit_terminal(key, *terminal, outcome, restore_point, *ask, *now),
        }
    }

    fn evolve(mut state: PatchState, event: &PatchEvent) -> PatchState {
        state.apply(event);
        state
    }

    fn wants(state: &PatchState) -> Vec<PatchWant> {
        state.wants()
    }

    fn initial() -> PatchState {
        PatchState::default()
    }
}

impl PatchState {
    /// The patch's status: None before `PatchOpened`; NeedsYou while an ask
    /// is open; else Running.
    pub fn status(&self) -> Option<PatchStatus> {
        if !self.opened {
            return None;
        }
        if self.asks.is_empty() {
            Some(PatchStatus::Running)
        } else {
            Some(PatchStatus::NeedsYou)
        }
    }

    /// The workdir exists: the sweep spawns its start step's first run.
    fn ready_workdir(
        &self,
        path: &Path,
        branch: &Branch,
        base: &Option<CommitSha>,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let sweep = self.sweep()?;
        if self.workdir_ready {
            return Err(PatchError::WorkdirAlreadyReady);
        }
        let start = &sweep.workflow.workflow().start;
        Ok(vec![
            PatchEvent::WorkdirReady {
                path: path.to_path_buf(),
                branch: branch.clone(),
                base: base.clone(),
                at: now,
            },
            self.spawn(sweep, start, now)?,
        ])
    }

    /// The daemon started `terminal` for run `key`. The same terminal again
    /// changes nothing (D11); another one is rejected until a run can be
    /// stopped and resumed (#50).
    fn start_terminal(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        restore_point: &Option<CommitSha>,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        match self.run(key)?.state {
            RunState::Pending => Ok(vec![PatchEvent::TerminalStarted {
                key: key.clone(),
                terminal,
                restore_point: restore_point.clone(),
                at: now,
            }]),
            RunState::Live { terminal: live } if live == terminal => Ok(vec![]),
            RunState::Live { .. } => Err(PatchError::RunAlreadyLive(key.clone())),
            RunState::Done => Err(PatchError::RunAlreadyDone(key.clone())),
        }
    }

    /// Run `key`'s terminal exited with `outcome`: the run is done, and the
    /// sweep routes on the outcome.
    fn exit_terminal(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        outcome: &Outcome,
        restore_point: &Option<CommitSha>,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let run = self.run(key)?;
        match run.state {
            RunState::Pending => return Err(PatchError::RunNotLive(key.clone())),
            RunState::Done => return Err(PatchError::RunAlreadyDone(key.clone())),
            RunState::Live { terminal: live } if live != terminal => {
                return Err(PatchError::WrongTerminal(terminal));
            }
            RunState::Live { .. } => {}
        }
        let sweep = self.sweep()?;
        let step = step_in(&sweep.workflow, &run.step)?;
        if !step.can_end_with(outcome) {
            return Err(PatchError::OutcomeNotForKind {
                kind: step.kind(),
                outcome: outcome.clone(),
            });
        }
        let mut events = vec![PatchEvent::RunDone {
            key: key.clone(),
            outcome: Some(outcome.clone()),
            restore_point: restore_point.clone(),
            at: now,
        }];
        events.extend(self.route(sweep, key, &run.step, outcome, ask, now)?);
        Ok(events)
    }

    /// Routes run `key` of `step` on `outcome`: takes the edge it matches and
    /// spawns the edge's step, or opens a `next` ask when no edge matches,
    /// the edge's step can't be entered yet, or it has had all its runs
    /// (D22, D36).
    fn route(
        &self,
        sweep: &OpenSweep,
        key: &RunKey,
        step: &StepId,
        outcome: &Outcome,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let Some((edge, next)) = sweep.workflow.outgoing_edge(step, outcome) else {
            let text =
                format!("run `{key}` ended with `{outcome}`, and no edge leaves `{step}` on it");
            let why = Why::Ended(outcome.clone());
            return Ok(vec![next_ask(ask, key, why, text, now)]);
        };
        // A workflow may hold steps patches can't enter yet (fan-out). The
        // run is still done, so it asks rather than rejecting the exit.
        if let Err(PatchError::UnsupportedStep(kind)) = enterable_step(&sweep.workflow, &next.to) {
            let text = format!(
                "run `{key}` ended with `{outcome}`, and its edge leads into `{}`, a `{kind}` step patches can't enter yet",
                next.to
            );
            let why = Why::Ended(outcome.clone());
            return Ok(vec![next_ask(ask, key, why, text, now)]);
        }
        let taken = PatchEvent::EdgeTaken {
            from: key.clone(),
            edge,
            outcome: outcome.clone(),
            at: now,
        };
        // The edge is recorded even when the cap stops its step, so the
        // answer knows which step was blocked.
        let then = if sweep.at_cap(&next.to) {
            let cap = sweep.workflow.max_runs(&next.to);
            let text = format!("`{}` has had all {cap} of its runs", next.to);
            next_ask(ask, key, Why::Cap, text, now)
        } else {
            self.spawn(sweep, &next.to, now)?
        };
        Ok(vec![taken, then])
    }

    /// Spawns the next run of `step` in the sweep. One spawn per command, so
    /// its `seq` is the latest one plus 1.
    fn spawn(
        &self,
        sweep: &OpenSweep,
        step: &StepId,
        now: Timestamp,
    ) -> Result<PatchEvent, PatchError> {
        enterable_step(&sweep.workflow, step)?;
        let n = sweep
            .runs_per_step
            .get(step)
            .map_or(RunNumber::FIRST, |latest| latest.next());
        Ok(PatchEvent::RunSpawned {
            key: RunKey::graph(sweep.number, step.clone(), n),
            parent: None,
            by: SpawnedBy::Graph,
            seq: self.seq.saturating_add(1),
            at: now,
        })
    }

    /// The sweep under way; there is one from `Open` on.
    fn sweep(&self) -> Result<&OpenSweep, PatchError> {
        self.sweep.as_ref().ok_or(PatchError::NotOpened)
    }

    /// Run `key`, once the patch is open.
    fn run(&self, key: &RunKey) -> Result<&Run, PatchError> {
        if !self.opened {
            return Err(PatchError::NotOpened);
        }
        self.runs
            .get(key)
            .ok_or_else(|| PatchError::UnknownRun(key.clone()))
    }

    /// Folds one event.
    fn apply(&mut self, event: &PatchEvent) {
        match event {
            PatchEvent::PatchOpened { .. } => self.opened = true,
            PatchEvent::SweepStarted {
                sweep, workflow, ..
            } => {
                self.sweep = Some(OpenSweep {
                    number: *sweep,
                    workflow: workflow.clone(),
                    runs_per_step: BTreeMap::new(),
                });
            }
            PatchEvent::WorkdirReady { .. } => self.workdir_ready = true,
            PatchEvent::RunSpawned { key, seq, .. } => self.spawned(key, *seq),
            PatchEvent::TerminalStarted { key, terminal, .. } => {
                self.set_run_state(
                    key,
                    RunState::Live {
                        terminal: *terminal,
                    },
                );
            }
            PatchEvent::RunDone { key, .. } => self.set_run_state(key, RunState::Done),
            PatchEvent::AskOpened { ask, .. } => {
                self.asks.push(*ask);
            }
            PatchEvent::EdgeTaken { .. } => {}
        }
    }

    /// Records run `key` as pending, and as its step's latest run in the sweep.
    fn spawned(&mut self, key: &RunKey, seq: u32) {
        self.seq = seq;
        let Some(segment) = key.path.last() else {
            return;
        };
        self.runs.insert(
            key.clone(),
            Run {
                step: segment.step.clone(),
                state: RunState::Pending,
            },
        );
        if let Some(sweep) = self.sweep.as_mut() {
            sweep.runs_per_step.insert(segment.step.clone(), segment.n);
        }
    }

    fn set_run_state(&mut self, key: &RunKey, state: RunState) {
        if let Some(run) = self.runs.get_mut(key) {
            run.state = state;
        }
    }

    /// The workdir until it is ready, then a terminal for every run that
    /// isn't done, then every open ask.
    fn wants(&self) -> Vec<PatchWant> {
        if !self.opened {
            return vec![];
        }
        let mut wants = Vec::new();
        if !self.workdir_ready {
            wants.push(PatchWant::Workdir);
        }
        for (key, run) in &self.runs {
            if run.state != RunState::Done {
                wants.push(PatchWant::Run {
                    key: key.clone(),
                    resume: None,
                    prompt: None,
                });
            }
        }
        for ask in &self.asks {
            wants.push(PatchWant::Ask { ask: *ask });
        }
        wants
    }
}

impl OpenSweep {
    /// True when `step` has had as many runs in this sweep as its cap allows.
    fn at_cap(&self, step: &StepId) -> bool {
        self.runs_per_step
            .get(step)
            .is_some_and(|latest| latest.get() >= self.workflow.max_runs(step))
    }
}

/// Opens a patch and starts its first sweep, pinning the workflow.
fn open(
    patch: PatchId,
    workflow: &ValidWorkflow,
    brief: &Brief,
    workdir: WorkdirSpec,
    branch: &Branch,
    autonomy: Autonomy,
    now: Timestamp,
) -> Result<Vec<PatchEvent>, PatchError> {
    // Checked now, so no workdir is made for a patch that can't run.
    enterable_step(workflow, &workflow.workflow().start)?;
    Ok(vec![
        PatchEvent::PatchOpened {
            patch,
            brief: brief.clone(),
            workdir,
            branch: branch.clone(),
            autonomy,
            at: now,
        },
        PatchEvent::SweepStarted {
            sweep: SweepNumber::FIRST,
            driver: Driver::Graph,
            workflow: Box::new(workflow.clone()),
            workflow_fingerprint: workflow.workflow().fingerprint(),
            origin: Origin::Brief,
            at: now,
        },
    ])
}

/// A `next` ask about run `key` (D38). Its options and suggestion come with
/// the answers (#141).
fn next_ask(ask: AskId, key: &RunKey, why: Why, text: String, now: Timestamp) -> PatchEvent {
    PatchEvent::AskOpened {
        ask,
        kind: AskKind::Next,
        key: Some(key.clone()),
        why: Some(why),
        options: vec![],
        suggested: None,
        text,
        at: now,
    }
}

/// `step` in `workflow`.
fn step_in<'a>(workflow: &'a ValidWorkflow, step: &StepId) -> Result<&'a Step, PatchError> {
    workflow
        .workflow()
        .step(step)
        .ok_or_else(|| PatchError::UnknownStep(step.clone()))
}

/// Checks that a patch can enter `step` yet: fan-out steps come later.
fn enterable_step(workflow: &ValidWorkflow, step: &StepId) -> Result<(), PatchError> {
    match step_in(workflow, step)?.kind() {
        StepKind::Agent | StepKind::Route | StepKind::Shell => Ok(()),
        kind => Err(PatchError::UnsupportedStep(kind)),
    }
}
