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
    AskId, AskKind, Autonomy, CommitSha, Decider, EdgeId, HarnessId, Outcome, ParseError, PatchId,
    PatchStatus, RunKey, RunNumber, SessionId, Step, StepId, StepKind, SweepNumber, TerminalId,
    ValidWorkflow, WorkflowFingerprint,
};

mod answer;
mod json;
#[cfg(test)]
mod tests;

pub use answer::{AnswerOption, Cleanup, NoteSource, Prefill, Resolution};
pub use json::EventReadError;

use answer::{SuggestContext, Suggestion};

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
    asks: Vec<OpenAsk>,
    /// The `seq` of the latest `RunSpawned`; 0 before any.
    seq: u32,
    /// The `next` ask opened by the first run that stopped; it closes once no
    /// run is stopped.
    stop_ask: Option<AskId>,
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

/// An ask no one has answered yet, and the run it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenAsk {
    ask: AskId,
    key: Option<RunKey>,
}

/// One run: the step it carries out and where it is (D37).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Run {
    step: StepId,
    state: RunState,
    /// The harness session its next terminal continues; the latest bound wins.
    session: Option<SessionId>,
    /// The terminals it had before its current one; their exits change nothing.
    left: Vec<TerminalId>,
}

/// Where a run is (D37): pending → live ⇄ stopped → done.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RunState {
    /// Waiting for a terminal: spawned, or resumed with an optional prompt.
    Pending { prompt: Option<String> },
    /// Its terminal is running; `stopping` once a stop was requested, with
    /// the cause the run stops with when the terminal exits.
    Live {
        terminal: TerminalId,
        stopping: Option<StopCause>,
    },
    /// Didn't finish; can be resumed.
    Stopped { cause: StopCause },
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
    /// Run `key`'s terminal exited, with `outcome` when its run reported one
    /// (a shell step's exit code); `None` makes a run that isn't stopping
    /// lost. `ask` is used if a `next` ask opens.
    TerminalExited {
        key: RunKey,
        terminal: TerminalId,
        outcome: Option<Outcome>,
        restore_point: Option<CommitSha>,
        ask: AskId,
        now: Timestamp,
    },
    /// Run `key`'s terminal is gone without an exit (a closed window, a
    /// daemon restart); the run is lost unless it was stopping.
    TerminalLost {
        key: RunKey,
        terminal: TerminalId,
        restore_point: Option<CommitSha>,
        ask: AskId,
        now: Timestamp,
    },
    /// Stop every live and pending run of the patch. `ask` is used if a
    /// pending run stops at once and opens the `next` ask.
    Stop { by: By, ask: AskId, now: Timestamp },
    /// Resume stopped run `key`, or every stopped run without one; with a
    /// `prompt`, also a live run (resteer).
    Resume {
        key: Option<RunKey>,
        prompt: Option<String>,
        by: By,
        now: Timestamp,
    },
    /// `by` interrupted live run `key`'s turn through the harness; the run
    /// stays live (D37).
    Interrupted {
        key: RunKey,
        by: By,
        now: Timestamp,
    },
    /// `by` continued exited run `key` on its session, with `text` as its
    /// next message.
    Continue {
        key: RunKey,
        text: Option<String>,
        by: By,
        now: Timestamp,
    },
    /// Run `key`'s harness started or forked `session`.
    SessionStarted {
        key: RunKey,
        session: SessionId,
        harness: HarnessId,
        version: String,
        cwd: PathBuf,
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
    /// Run `key`'s harness session is `session`; its next terminal continues it.
    SessionBound {
        key: RunKey,
        session: SessionId,
        harness: HarnessId,
        version: String,
        cwd: PathBuf,
        at: Timestamp,
    },
    /// `by` asked live run `key` to stop; it is stopped once its terminal exits.
    /// Only a person stops today, so the cause is implied; a Patchbay stop for
    /// another cause (stuck, refusal, deadlock: #149) needs it on the event.
    StopRequested { key: RunKey, by: By, at: Timestamp },
    /// Run `key` stopped with `cause`, its workdir at `restore_point`.
    RunStopped {
        key: RunKey,
        cause: StopCause,
        restore_point: Option<CommitSha>,
        at: Timestamp,
    },
    /// `by` resumed run `key`, with `prompt` as its next message; it waits
    /// for its next terminal. On a live run this is a resteer: the harness
    /// restarts on the session. Steering in place needs a way to tell the
    /// decider the prompt went into the same terminal (a harness issue).
    RunResumed {
        key: RunKey,
        prompt: Option<String>,
        by: By,
        at: Timestamp,
    },
    /// `by` interrupted live run `key`'s turn; it stays live.
    Interrupted { key: RunKey, by: By, at: Timestamp },
    /// Run `key`'s terminal ended before it was done; its workdir at `restore_point`.
    RunExited {
        key: RunKey,
        restore_point: Option<CommitSha>,
        at: Timestamp,
    },
    /// `by` continued exited run `key`, with `text` as its next message.
    RunContinued {
        key: RunKey,
        text: Option<String>,
        by: By,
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
        /// What the suggested answer comes filled in with.
        prefill: Option<Prefill>,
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
    /// Run `key` has a live terminal: its current one. A pending run wants a
    /// new terminal, and a terminal it had before (left on a resteer) meets
    /// nothing, so the daemon ends it.
    Run {
        key: RunKey,
        resume: Option<Resume>,
        message: Option<String>,
    },
    /// Run `key`'s terminal `terminal` has exited, so its stop can complete:
    /// wanted from `StopRequested` until the exit records `RunStopped`. The
    /// daemon ends the terminal; if it has already exited, the daemon reports
    /// that exit (`TerminalExited` or `TerminalLost`) so the stop completes.
    Stop { key: RunKey, terminal: TerminalId },
    /// Ask `ask` is in the ask queue.
    Ask { ask: AskId },
}

/// How a run's next terminal continues it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resume {
    /// On the harness session bound to the run.
    Session(SessionId),
}

/// Who acted: a person, or Patchbay on its own (#156). Rules and the
/// orchestrator come with D35.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Person,
    Patchbay,
}

/// Why a run stopped (D37).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopCause {
    /// A person stopped it.
    Person,
    /// Its account hit a limit, which resets at `resets_at`.
    Limit { resets_at: Timestamp },
    /// Its terminal ended without the run being done: a crash, a closed
    /// window, a daemon restart.
    Lost,
    /// Its handoff didn't pass the handoff gate.
    HandoffInvalid,
    /// It made no progress.
    Stuck,
    /// Its model refused.
    Refusal,
    /// Its sweep's runs wait on each other.
    Deadlock,
}

impl fmt::Display for StopCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Person => "person",
            Self::Limit { .. } => "limit",
            Self::Lost => "lost",
            Self::HandoffInvalid => "handoff invalid",
            Self::Stuck => "stuck",
            Self::Refusal => "refusal",
            Self::Deadlock => "deadlock",
        };
        f.write_str(name)
    }
}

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

/// What a sweep starts from. A Follow up's handoff comes with #163.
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
    /// A run stopped with this cause.
    Stopped(StopCause),
    /// The run's terminal ended before it was done.
    Exited,
    /// A review asked for changes once more than its rounds allow (#142).
    Changes,
    /// A person stopped the run and had it hand off (#157).
    HandedOff,
    /// The daemon couldn't make a want of this kind true. Named by its kind,
    /// never by the error's text.
    Failed(WantKind),
}

/// The kind of a [`PatchWant`], without its data.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WantKind {
    Workdir,
    Run,
    Stop,
    Ask,
}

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
    /// The workdir's path isn't UTF-8, so its event couldn't be stored.
    #[error("workdir path `{}` isn't UTF-8", .0.display())]
    WorkdirPathNotUtf8(PathBuf),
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
    /// The run is stopped, so no terminal starts for it until it is resumed.
    #[error("run `{0}` is stopped")]
    RunIsStopped(RunKey),
    /// Patchbay doesn't stop runs on its own yet: a stored stop records its
    /// cause, and only a person's stop has one today (stuck, refusal,
    /// deadlock: #149).
    #[error("Patchbay can't stop runs on its own yet")]
    PatchbayStopUnsupported,
    /// No run is live or pending, so nothing can stop.
    #[error("no run is live or pending")]
    NothingToStop,
    /// No run is stopped, so nothing can resume.
    #[error("no run is stopped")]
    NothingToResume,
    /// Only a stopped run resumes, or a live one with a prompt.
    #[error("run `{0}` isn't stopped")]
    RunNotStopped(RunKey),
    /// A shell step has nowhere for a prompt to go.
    #[error("run `{0}` is a shell step, which takes no prompt")]
    PromptOnShellStep(RunKey),
    /// The run is exited, so no terminal starts for it until it is continued.
    #[error("run `{0}` is exited")]
    RunIsExited(RunKey),
    /// Only an exited run continues.
    #[error("run `{0}` isn't exited")]
    RunNotExited(RunKey),
    /// A shell step has nowhere for text to go.
    #[error("run `{0}` is a shell step, which takes no text")]
    TextOnShellStep(RunKey),
    /// The agent run's terminal ended before a session was bound, so there
    /// is nothing to continue; Rerun it (#167).
    #[error("run `{0}` has no session to continue")]
    NoSessionToContinue(RunKey),
    /// The session's directory isn't UTF-8, so its event couldn't be stored.
    #[error("session directory `{}` isn't UTF-8", .0.display())]
    SessionCwdNotUtf8(PathBuf),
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
            // Gone without an exit is an exit without an outcome.
            PatchCommand::TerminalLost {
                key,
                terminal,
                restore_point,
                ask,
                now,
            } => state.exit_terminal(key, *terminal, &None, restore_point, *ask, *now),
            PatchCommand::Stop { by, ask, now } => state.stop(*by, *ask, *now),
            PatchCommand::Resume {
                key,
                prompt,
                by,
                now,
            } => state.resume(key.as_ref(), prompt, *by, *now),
            PatchCommand::SessionStarted {
                key,
                session,
                harness,
                version,
                cwd,
                now,
            } => state.bind_session(key, session, harness, version, cwd, *now),
            PatchCommand::Interrupted { .. } => todo!("#166"),
            PatchCommand::Continue { .. } => todo!("#166"),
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

    /// The answers open ask `ask` offers, from its run's state (D38); none
    /// for an ask that isn't open, and no Set outcome without a run.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the Answer command checks against it (#162)")
    )]
    pub(crate) fn offered(&self, ask: AskId) -> Vec<AnswerOption> {
        let Some(open) = self.asks.iter().find(|open| open.ask == ask) else {
            return vec![];
        };
        match &open.key {
            Some(key) => answer::options(self.resumable(key)),
            None => answer::options(false)
                .into_iter()
                .filter(|option| *option != AnswerOption::SetOutcome)
                .collect(),
        }
    }

    /// Run `key` is stopped and can go on as the same run: on its bound
    /// session, as a shell step run again, or, never having had a terminal,
    /// started for the first time. An agent whose terminal started but bound
    /// no session has nothing to go on from.
    fn resumable(&self, key: &RunKey) -> bool {
        let Some(run) = self.runs.get(key) else {
            return false;
        };
        if !matches!(run.state, RunState::Stopped { .. }) {
            return false;
        }
        let shell = self
            .sweep
            .as_ref()
            .and_then(|sweep| sweep.workflow.workflow().step(&run.step))
            .is_some_and(|step| step.kind() == StepKind::Shell);
        run.session.is_some() || shell || run.left.is_empty()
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
        if path.to_str().is_none() {
            return Err(PatchError::WorkdirPathNotUtf8(path.to_path_buf()));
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

    /// The daemon started `terminal` for run `key`. The same terminal again,
    /// or one the run had before, changes nothing (D11); another one is
    /// rejected while the run is live, and a stopped run starts none until
    /// it is resumed.
    fn start_terminal(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        restore_point: &Option<CommitSha>,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let run = self.run(key)?;
        if run.left.contains(&terminal) {
            return Ok(vec![]);
        }
        match run.state {
            RunState::Pending { .. } => Ok(vec![PatchEvent::TerminalStarted {
                key: key.clone(),
                terminal,
                restore_point: restore_point.clone(),
                at: now,
            }]),
            RunState::Live { terminal: live, .. } if live == terminal => Ok(vec![]),
            RunState::Live { .. } => Err(PatchError::RunAlreadyLive(key.clone())),
            RunState::Stopped { .. } => Err(PatchError::RunIsStopped(key.clone())),
            RunState::Done => Err(PatchError::RunAlreadyDone(key.clone())),
        }
    }

    /// Run `key`'s harness started `session`. The latest binding wins (a
    /// harness may fork a new session on resume); the same one again changes
    /// nothing.
    fn bind_session(
        &self,
        key: &RunKey,
        session: &SessionId,
        harness: &HarnessId,
        version: &str,
        cwd: &Path,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let run = self.run(key)?;
        match run.state {
            RunState::Live { .. } => {}
            RunState::Done => return Err(PatchError::RunAlreadyDone(key.clone())),
            RunState::Pending { .. } | RunState::Stopped { .. } => {
                return Err(PatchError::RunNotLive(key.clone()));
            }
        }
        if cwd.to_str().is_none() {
            return Err(PatchError::SessionCwdNotUtf8(cwd.to_path_buf()));
        }
        if run.session.as_ref() == Some(session) {
            return Ok(vec![]);
        }
        Ok(vec![PatchEvent::SessionBound {
            key: key.clone(),
            session: session.clone(),
            harness: harness.clone(),
            version: version.to_string(),
            cwd: cwd.to_path_buf(),
            at: now,
        }])
    }

    /// Stops every live and pending run (D37). A live run is asked to stop
    /// and stops when its terminal exits; a pending one stops at once, so no
    /// agent starts after Stop. Runs already stopping change nothing.
    fn stop(&self, by: By, ask: AskId, now: Timestamp) -> Result<Vec<PatchEvent>, PatchError> {
        self.sweep()?;
        if by != By::Person {
            return Err(PatchError::PatchbayStopUnsupported);
        }
        let mut under_way = false;
        let mut events = Vec::new();
        let mut first_stopped = None;
        for (key, run) in &self.runs {
            match run.state {
                RunState::Live { stopping: None, .. } => {
                    events.push(PatchEvent::StopRequested {
                        key: key.clone(),
                        by,
                        at: now,
                    });
                }
                RunState::Pending { .. } => {
                    first_stopped.get_or_insert(key);
                    events.push(PatchEvent::RunStopped {
                        key: key.clone(),
                        cause: StopCause::Person,
                        restore_point: None,
                        at: now,
                    });
                }
                RunState::Live {
                    stopping: Some(_), ..
                } => {}
                RunState::Stopped { .. } | RunState::Done => continue,
            }
            under_way = true;
        }
        if !under_way {
            return Err(PatchError::NothingToStop);
        }
        if let Some(key) = first_stopped {
            events.extend(self.stop_ask(&events, ask, key, StopCause::Person, now));
        }
        Ok(events)
    }

    /// Resumes stopped run `key`, or every stopped run in key order without
    /// one. With a prompt a live run resumes too: a resteer.
    fn resume(
        &self,
        key: Option<&RunKey>,
        prompt: &Option<String>,
        by: By,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let keys = match key {
            Some(key) => vec![key],
            None => {
                self.sweep()?;
                let stopped: Vec<&RunKey> = self
                    .runs
                    .iter()
                    .filter(|(_, run)| matches!(run.state, RunState::Stopped { .. }))
                    .map(|(key, _)| key)
                    .collect();
                if stopped.is_empty() {
                    return Err(PatchError::NothingToResume);
                }
                stopped
            }
        };
        let mut events = Vec::new();
        for key in keys {
            self.check_resumable(key, prompt)?;
            events.push(PatchEvent::RunResumed {
                key: key.clone(),
                prompt: prompt.clone(),
                by,
                at: now,
            });
        }
        Ok(events)
    }

    /// Run `key` can resume: it is stopped, or live with a prompt, and a
    /// prompt has somewhere to go.
    fn check_resumable(&self, key: &RunKey, prompt: &Option<String>) -> Result<(), PatchError> {
        let run = self.run(key)?;
        match run.state {
            RunState::Done => return Err(PatchError::RunAlreadyDone(key.clone())),
            RunState::Pending { .. } => return Err(PatchError::RunNotStopped(key.clone())),
            RunState::Live { .. } if prompt.is_none() => {
                return Err(PatchError::RunNotStopped(key.clone()));
            }
            RunState::Live { .. } | RunState::Stopped { .. } => {}
        }
        let kind = step_in(&self.sweep()?.workflow, &run.step)?.kind();
        if prompt.is_some() && kind == StepKind::Shell {
            return Err(PatchError::PromptOnShellStep(key.clone()));
        }
        Ok(())
    }

    /// Run `key`'s terminal exited. One it had before changes nothing. A run
    /// that was stopping is stopped, even with an outcome: Stop wins, and
    /// nothing routes. Else with `outcome` it is done and the sweep routes
    /// on it; without one it is lost.
    fn exit_terminal(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        outcome: &Option<Outcome>,
        restore_point: &Option<CommitSha>,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let run = self.run(key)?;
        if run.left.contains(&terminal) {
            return Ok(vec![]);
        }
        let stopping = match run.state {
            RunState::Pending { .. } | RunState::Stopped { .. } => {
                return Err(PatchError::RunNotLive(key.clone()));
            }
            RunState::Done => return Err(PatchError::RunAlreadyDone(key.clone())),
            RunState::Live { terminal: live, .. } if live != terminal => {
                return Err(PatchError::WrongTerminal(terminal));
            }
            RunState::Live { stopping, .. } => stopping,
        };
        let cause = match (stopping, outcome) {
            (Some(cause), _) => cause,
            (None, None) => StopCause::Lost,
            (None, Some(outcome)) => {
                return self.finish(key, run, outcome, restore_point, ask, now);
            }
        };
        let mut events = vec![PatchEvent::RunStopped {
            key: key.clone(),
            cause,
            restore_point: restore_point.clone(),
            at: now,
        }];
        events.extend(self.stop_ask(&events, ask, key, cause, now));
        Ok(events)
    }

    /// The `next` ask for a run that stopped with `cause`, unless one is open
    /// already: later stops join it (D38). `decided` are this command's
    /// events so far.
    fn stop_ask(
        &self,
        decided: &[PatchEvent],
        ask: AskId,
        key: &RunKey,
        cause: StopCause,
        now: Timestamp,
    ) -> Option<PatchEvent> {
        if self.stop_ask.is_some() {
            return None;
        }
        let next = NextAsk {
            ask,
            key: key.clone(),
            why: Why::Stopped(cause),
            text: format!("run `{key}` stopped ({cause})"),
            note_from: key.clone(),
        };
        Some(self.next_ask(decided, next, now))
    }

    /// The `next` ask `next` opens once `decided`, this command's events so
    /// far, apply: it offers what its run's state then allows, the same
    /// options `offered` reads, and suggests by the rule table (D38).
    fn next_ask(&self, decided: &[PatchEvent], next: NextAsk, now: Timestamp) -> PatchEvent {
        let mut after = self.clone();
        for event in decided {
            after.apply(event);
        }
        let resumable = after.resumable(&next.key);
        let step_of = |key: &RunKey| {
            after
                .runs
                .get(key)
                .and_then(|run| after.sweep.as_ref()?.workflow.workflow().step(&run.step))
        };
        let step = step_of(&next.key);
        // A shell run writes no handoff, so a Retry of it takes no note.
        let note_from = match step_of(&next.note_from) {
            Some(Step::Shell(_)) => None,
            _ => Some(next.note_from),
        };
        let context = SuggestContext {
            kind: step.map_or(StepKind::Agent, Step::kind),
            resumable,
            command: match step {
                Some(Step::Shell(shell)) => Some(shell.command.clone()),
                _ => None,
            },
            note_from,
        };
        let Suggestion { option, prefill } = answer::suggest(&next.why, &context);
        PatchEvent::AskOpened {
            ask: next.ask,
            kind: AskKind::Next,
            key: Some(next.key),
            why: Some(next.why),
            options: answer::options(resumable),
            suggested: Some(option),
            prefill,
            text: next.text,
            at: now,
        }
    }

    /// Run `key` ended with `outcome`: it is done, and the sweep routes on it.
    fn finish(
        &self,
        key: &RunKey,
        run: &Run,
        outcome: &Outcome,
        restore_point: &Option<CommitSha>,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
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
        let routed = self.route(&events, key, &run.step, outcome, ask, now)?;
        events.extend(routed);
        Ok(events)
    }

    /// Routes run `key` of `step` on `outcome`: takes the edge it matches and
    /// spawns the edge's step, or opens a `next` ask when no edge matches or
    /// the edge's step has had all its runs (D22, D36). `decided` are this
    /// command's events so far.
    fn route(
        &self,
        decided: &[PatchEvent],
        key: &RunKey,
        step: &StepId,
        outcome: &Outcome,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let sweep = self.sweep()?;
        let Some((edge, next)) = sweep.workflow.outgoing_edge(step, outcome) else {
            let ended = NextAsk {
                ask,
                key: key.clone(),
                why: Why::Ended(outcome.clone()),
                text: format!(
                    "run `{key}` ended with `{outcome}`, and no edge leaves `{step}` on it"
                ),
                note_from: key.clone(),
            };
            return Ok(vec![self.next_ask(decided, ended, now)]);
        };
        let taken = PatchEvent::EdgeTaken {
            from: key.clone(),
            edge,
            outcome: outcome.clone(),
            at: now,
        };
        // The edge is recorded even when the cap stops its step, so the
        // answer knows which step was blocked.
        let then = if let Some(latest) = sweep.latest_at_cap(&next.to) {
            let cap = sweep.workflow.max_runs(&next.to);
            let capped = NextAsk {
                ask,
                key: key.clone(),
                why: Why::Cap,
                text: format!("`{}` has had all {cap} of its runs", next.to),
                // Retry runs the capped step once more, carrying on its latest run.
                note_from: RunKey::graph(sweep.number, next.to.clone(), latest),
            };
            let mut decided = decided.to_vec();
            decided.push(taken.clone());
            self.next_ask(&decided, capped, now)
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
                        stopping: None,
                    },
                );
            }
            PatchEvent::RunDone { key, .. } => self.set_run_state(key, RunState::Done),
            PatchEvent::AskOpened { ask, key, why, .. } => {
                if let Some(Why::Stopped(_)) = why {
                    self.stop_ask = Some(*ask);
                }
                self.asks.push(OpenAsk {
                    ask: *ask,
                    key: key.clone(),
                });
            }
            PatchEvent::EdgeTaken { .. } => {}
            PatchEvent::SessionBound { key, session, .. } => {
                if let Some(run) = self.runs.get_mut(key) {
                    run.session = Some(session.clone());
                }
            }
            PatchEvent::StopRequested { key, .. } => {
                if let Some(run) = self.runs.get_mut(key)
                    && let RunState::Live { stopping, .. } = &mut run.state
                {
                    // Stop is a person's for now; #149 stops for other causes.
                    *stopping = Some(StopCause::Person);
                }
            }
            PatchEvent::RunStopped { key, cause, .. } => {
                if let Some(run) = self.runs.get_mut(key) {
                    run.leave_terminal();
                    run.state = RunState::Stopped { cause: *cause };
                }
            }
            PatchEvent::RunResumed { key, prompt, .. } => self.resumed(key, prompt),
            PatchEvent::Interrupted { .. }
            | PatchEvent::RunExited { .. }
            | PatchEvent::RunContinued { .. } => todo!("#166"),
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
                state: RunState::Pending { prompt: None },
                session: None,
                left: Vec::new(),
            },
        );
        if let Some(sweep) = self.sweep.as_mut() {
            sweep.runs_per_step.insert(segment.step.clone(), segment.n);
        }
    }

    /// Run `key` waits for its next terminal, and the stop's `next` ask
    /// closes once no run is stopped. Closing is derived, so a replay closes
    /// the same ask; #162 records it as an answer.
    fn resumed(&mut self, key: &RunKey, prompt: &Option<String>) {
        if let Some(run) = self.runs.get_mut(key) {
            run.leave_terminal();
            run.state = RunState::Pending {
                prompt: prompt.clone(),
            };
        }
        let any_stopped = self
            .runs
            .values()
            .any(|run| matches!(run.state, RunState::Stopped { .. }));
        if !any_stopped && let Some(ask) = self.stop_ask.take() {
            self.asks.retain(|open| open.ask != ask);
        }
    }

    fn set_run_state(&mut self, key: &RunKey, state: RunState) {
        if let Some(run) = self.runs.get_mut(key) {
            run.state = state;
        }
    }

    /// The workdir until it is ready, then a terminal for every pending or
    /// live run (or its exit, for one stopping), then every open ask.
    fn wants(&self) -> Vec<PatchWant> {
        if !self.opened {
            return vec![];
        }
        let mut wants = Vec::new();
        if !self.workdir_ready {
            wants.push(PatchWant::Workdir);
        }
        for (key, run) in &self.runs {
            wants.extend(run.want(key));
        }
        for open in &self.asks {
            wants.push(PatchWant::Ask { ask: open.ask });
        }
        wants
    }
}

impl Run {
    /// Remembers its live terminal as one it had, whose exit changes nothing.
    fn leave_terminal(&mut self) {
        if let RunState::Live { terminal, .. } = self.state {
            self.left.push(terminal);
        }
    }

    /// A terminal while the run is pending or live; its terminal's exit
    /// while it is stopping. A pending run's next terminal continues its
    /// bound session, with the prompt it was resumed with; a live one
    /// already has its terminal.
    fn want(&self, key: &RunKey) -> Option<PatchWant> {
        let (resume, prompt) = match &self.state {
            RunState::Pending { prompt } => {
                (self.session.clone().map(Resume::Session), prompt.clone())
            }
            RunState::Live { stopping: None, .. } => (None, None),
            RunState::Live {
                terminal,
                stopping: Some(_),
            } => {
                return Some(PatchWant::Stop {
                    key: key.clone(),
                    terminal: *terminal,
                });
            }
            RunState::Stopped { .. } | RunState::Done => return None,
        };
        Some(PatchWant::Run {
            key: key.clone(),
            resume,
            message: prompt,
        })
    }
}

impl OpenSweep {
    /// `step`'s latest run, when it has had as many runs in this sweep as
    /// its cap allows.
    fn latest_at_cap(&self, step: &StepId) -> Option<RunNumber> {
        self.runs_per_step
            .get(step)
            .copied()
            .filter(|latest| latest.get() >= self.workflow.max_runs(step))
    }
}

/// A `next` ask about to open: what it is about and what it says.
struct NextAsk {
    ask: AskId,
    key: RunKey,
    why: Why,
    text: String,
    /// The run whose handoff a suggested Retry's note is taken from.
    note_from: RunKey,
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
    // Checked now, for every step and not only the start, so no workdir is
    // made and no run spends anything on a patch that can't reach its end.
    for step in &workflow.workflow().steps {
        enterable_step(workflow, step.id())?;
    }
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
