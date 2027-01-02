//! The Patch decider (D11): carries one brief through its phases. It records
//! what happened as events and says what must be true now as wants; the
//! daemon makes each want true and reports back through commands.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    AskId, AskKind, Autonomy, CommitSha, Decider, EdgeId, Effort, HandoffSha, HarnessId, Outcome,
    ParseError, PatchId, PatchStatus, PhaseNumber, ReviewScope, RunKey, RunNumber, SessionId, Step,
    StepId, StepKind, TerminalId, TerminalKind, ValidWorkflow, WorkflowId,
};

/// How many phases a patch has before only a person starts another (D43).
const MAX_PHASES_PER_PATCH: u32 = 10;

/// How many times anyone but a person reopens a patch (D43).
const MAX_AUTOMATIC_REOPENS: u32 = 3;

/// How many Changes a review without `rounds` takes before only a person
/// asks for more (D43).
const MAX_AUTOMATIC_CHANGES: u32 = 3;

/// How many times anyone but a person retries a failed workdir (D43).
const MAX_AUTOMATIC_RETRIES: u32 = 3;

mod answer;
mod gate;
mod handoff;
mod json;
mod review;
#[cfg(test)]
mod tests;

pub use answer::{Action, ActionTaken, Cleanup, CloseReason, Resolution, Via};
pub use handoff::{HandoffCheck, HandoffRef, handoff_path};
pub use json::EventReadError;
pub use review::ReviewAnswer;

use answer::Answering;
use review::PendingReview;

/// The Patch aggregate (D11): carries one brief through its phases.
pub struct Patch;

/// What the Patch decider knows, folded from its events.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PatchState {
    /// True once `PatchOpened`.
    opened: bool,
    /// What the Patches list shows of the open; the branch is the workdir's
    /// once it is ready.
    identity: Option<Identity>,
    /// True once `WorkdirReady`.
    workdir_ready: bool,
    /// The phase under way; a patch opens with its first. A closed patch
    /// keeps its last, which Reopen goes back to.
    phase: Option<OpenPhase>,
    /// The workflow id of every phase the patch has had, in order; the phase
    /// caps count these (D43).
    phases: Vec<DriverKind>,
    /// The `at` of the event that last changed `status`; None before open.
    status_since: Option<Timestamp>,
    /// The run spawned last, which Reopen asks about.
    last_run: Option<RunKey>,
    /// Every run spawned, by key.
    runs: BTreeMap<RunKey, Run>,
    /// The asks no one has answered yet, in the order they opened.
    asks: Vec<OpenAsk>,
    /// The `seq` of the latest `RunSpawned`; 0 before any.
    seq: u32,
    /// What the latest answer hands the run it spawns.
    answering: Option<Answering>,
    /// Set while the patch is closed.
    closed: Option<Closed>,
    /// True from `PatchPaused` until `PatchResumed` or `PatchClosed`.
    paused: bool,
    /// True once the daemon removed a deleted patch's workdir.
    workdir_removed: bool,
    /// How many times anyone but a person reopened the patch (D43).
    automatic_reopens: u32,
    /// How many times anyone but a person retried a failed workdir (D43).
    automatic_retries: u32,
    /// The run an answer chose while the workdir wasn't ready, which
    /// `WorkdirReady` spawns: a Go to step's, or the start step's for a
    /// Continue or Rerun with text.
    pending_step: Option<PendingStep>,
    /// The edges the current phase took, in order, repeats kept.
    edges: Vec<EdgeId>,
    /// The patch's own terminals, oldest first, closed ones too.
    terminals: Vec<PatchTerminal>,
    /// The Conductor's harness session, the latest one bound (D53).
    conductor_session: Option<SessionId>,
    /// The latest patch title.
    title: Option<PatchTitle>,
    /// True once a person titled the patch: only a person renames it then.
    titled_by_person: bool,
}

/// A terminal of the patch's own, beside its runs' (D54): never a run.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchTerminal {
    pub terminal: TerminalId,
    pub kind: TerminalKind,
    pub opened: Timestamp,
    /// Set once `TerminalClosed`.
    pub closed: Option<Timestamp>,
}

/// What `PatchOpened` fixes about a patch, for its summary.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Identity {
    name: PatchName,
    brief: Brief,
    repo: PathBuf,
    workdir: PathBuf,
    branch: Branch,
    reused_branch: bool,
    parent: Option<PatchId>,
}

/// A run answered before the workdir was ready: its step, the ask it
/// answered and its text, the run's note.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingStep {
    step: StepId,
    ask: AskId,
    note: Option<String>,
}

/// How a closed patch was closed: what happens to its workdir, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Closed {
    cleanup: Cleanup,
    at: Timestamp,
}

/// The phase under way: its pinned workflow and the runs each step has had.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenPhase {
    number: PhaseNumber,
    /// Boxed: a workflow dwarfs the rest of the state. A session's is its
    /// one `session` step.
    workflow: Box<ValidWorkflow>,
    /// The driver is a session: no handoff file, and only automatic
    /// Continues (and Patchbay's Rerun or Go to step) spend the cap.
    session: bool,
    /// The runs of this phase an automatic Continue, Rerun or Go to step
    /// spawned: a session's cap counts these.
    automatic_runs: u32,
    /// The latest run of each step entered in this phase; run caps count these (D22).
    runs_per_step: BTreeMap<StepId, RunNumber>,
    /// A Follow up's text, kept for the start step's run when the workdir
    /// is ready only after the phase started.
    input: Option<String>,
}

/// An ask no one has answered yet, and the run it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenAsk {
    ask: AskId,
    kind: AskKind,
    run: Option<RunKey>,
    /// The want this ask holds back until it is answered: a `failed(...)`
    /// ask's, or the pending workdir of a patch reopened before it was
    /// ready, so at most one `next` ask is open (D38).
    holds: Option<WantKind>,
    /// Why a `next` ask opened.
    why: Option<Why>,
}

/// One run: the step it carries out and where it is (D37).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Run {
    step: StepId,
    state: RunState,
    /// The harness session its next terminal continues; the latest bound wins.
    session: Option<SessionId>,
    /// The earlier run's session its first terminal resumes (Continue on a
    /// done run, a `continue` edge).
    resumes: Option<SessionId>,
    /// The terminals it had before its current one, and the one it was done
    /// in; their reports and exits change nothing.
    left: Vec<TerminalId>,
    /// Where the workdir was when its first terminal started.
    started_at: Option<CommitSha>,
    /// Where the workdir was when it last ended; cleared when it continues.
    ended_at: Option<CommitSha>,
    /// Where the workdir goes back to before its first terminal (Rerun from start).
    restore_to: Option<CommitSha>,
    /// The stops the handoff gate refused, across its terminals (D23).
    blocks: u8,
    /// The outcome its agent reported last.
    reported: Option<Outcome>,
    /// The handoff file its blocked stops logged since its last passed stop:
    /// another stop on the same file logs nothing new.
    logged: Option<HandoffRef>,
    /// Orders it among all the patch's runs, from 1.
    seq: u32,
    /// It was done with a valid handoff, which a Follow up can start from.
    handed_off: bool,
    /// The ending its open review ask waits on (D46).
    review: Option<PendingReview>,
    /// The Changes that continued it in its session so far (D46).
    rounds: u32,
    /// The ones of those not by a person (D43).
    automatic_changes: u32,
    /// The outcome `RunDone` recorded; None until done.
    ended_with: Option<Outcome>,
    /// When its first terminal started.
    started: Option<Timestamp>,
    /// When it was done or exited; cleared when it continues.
    ended: Option<Timestamp>,
}

impl RunState {
    fn phase(&self) -> RunPhase {
        match self {
            RunState::Pending { .. } => RunPhase::Pending,
            RunState::Live { .. } => RunPhase::Live,
            RunState::Exited => RunPhase::Exited,
            RunState::Done => RunPhase::Done,
        }
    }
}

impl Run {
    /// Whether `terminal` is or was this run's.
    fn had_terminal(&self, terminal: TerminalId) -> bool {
        let current = match &self.state {
            RunState::Pending { open, .. } => *open,
            RunState::Live { terminal } => Some(*terminal),
            RunState::Exited | RunState::Done => None,
        };
        current == Some(terminal) || self.left.contains(&terminal)
    }
}

/// Where a run is (D37): pending → live ⇄ exited → done.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RunState {
    /// Waiting for a terminal: spawned, or continued with an optional
    /// message. `open` is the terminal a reviewed run was live in when it
    /// continued, still open: the daemon may type the message into it.
    Pending {
        message: Option<String>,
        open: Option<TerminalId>,
    },
    /// Its terminal is running.
    Live { terminal: TerminalId },
    /// Its terminal ended before it was done; Continue brings it back (D37).
    Exited,
    /// Finished for good.
    Done,
}

/// One row of the Patches list, from the fold (#240).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchSummary {
    pub name: PatchName,
    pub brief: Brief,
    pub repo: PathBuf,
    /// Fixed at open (D24), in every state: planned, ready, failed, removed.
    pub workdir: PathBuf,
    pub branch: Branch,
    /// The patch title (D53), once someone gave one.
    pub title: Option<String>,
    /// The newest run's step and phase; None before the first run.
    pub current: Option<CurrentRun>,
    pub open_asks: usize,
    pub status: PatchStatus,
    /// When `status` last changed: the `at` of the event that changed it.
    pub status_since: Timestamp,
}

/// The run a patch's row follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentRun {
    pub step: StepId,
    pub phase: RunPhase,
}

/// Where a run is, for readers (D37). Mirrors the private `RunState`.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPhase {
    /// Waiting for a terminal.
    Pending,
    /// Its terminal is running.
    Live,
    /// Its terminal ended before it was done.
    Exited,
    /// Finished for good.
    Done,
}

/// A run of the current phase, for readers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSummary {
    pub key: RunKey,
    /// The step the run carries out.
    pub step: StepId,
    pub phase: RunPhase,
    /// What its agent reported, once it is done.
    pub outcome: Option<Outcome>,
    /// Its live terminal, else the last one it had, so its recording replays.
    pub terminal: Option<TerminalId>,
    /// It was done with a valid handoff.
    pub handed_off: bool,
    /// When its first terminal started; None until then. A run waiting after
    /// a Continue is pending yet keeps this start.
    pub started: Option<Timestamp>,
    /// When it was done or its terminal exited; None while it is live or
    /// waiting after a Continue. A run a phase close ended before it started
    /// has an end and no start.
    pub ended: Option<Timestamp>,
    /// Where the workdir was when its first terminal started; None until
    /// then, and for a run with no restore point.
    pub restore_point: Option<CommitSha>,
    /// Where the workdir was when it last ended (done, exited or waiting for
    /// review); None while it runs, and for a run with no restore point.
    pub end_restore_point: Option<CommitSha>,
}

/// What the daemon tells the Patch decider.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchCommand {
    /// Open a patch on `driver`, from `brief`.
    Open {
        patch: PatchId,
        name: PatchName,
        driver: Driver,
        brief: Brief,
        workdir: WorkdirSpec,
        branch: Branch,
        autonomy: Autonomy,
        by: By,
        /// The patch whose Conductor starts it (D53).
        parent: Option<PatchId>,
        now: Timestamp,
    },
    /// `by` gives the open patch its title (D53): one line of 1 to 80
    /// characters. A person's title is never overwritten by anyone else.
    Rename {
        title: String,
        by: By,
        now: Timestamp,
    },
    /// `by` pauses the open patch: it wants nothing that acts until resumed.
    Pause { by: By, now: Timestamp },
    /// `by` resumes the paused patch: it wants what it wanted before.
    Resume { by: By, now: Timestamp },
    /// The daemon made the patch's workdir.
    WorkdirReady {
        path: PathBuf,
        branch: Branch,
        base: Option<CommitSha>,
        now: Timestamp,
    },
    /// The daemon couldn't make a want of kind `want` true: `error` says
    /// why. `ask` is the `next` ask it opens.
    EffectFailed {
        want: WantKind,
        error: String,
        ask: AskId,
        now: Timestamp,
    },
    /// The daemon started `terminal` for run `key`.
    TerminalStarted {
        key: RunKey,
        terminal: TerminalId,
        restore_point: Option<CommitSha>,
        now: Timestamp,
    },
    /// Run `key`'s terminal exited or is gone (a closed window, a daemon
    /// restart), with `outcome` when its run reported one (a shell step's
    /// exit code); `None` makes the run exited. `handoff` is the one
    /// Patchbay wrote for a run that ends with an outcome (a shell step's).
    /// `ask` is used if a `next` ask opens.
    TerminalExited {
        key: RunKey,
        terminal: TerminalId,
        /// The terminal's exit code, when it left one.
        exit: Option<i32>,
        /// Why it ended, when the daemon knows more than the code: the ask
        /// that opens says it.
        reason: Option<String>,
        outcome: Option<Outcome>,
        handoff: Option<HandoffRef>,
        restore_point: Option<CommitSha>,
        ask: AskId,
        now: Timestamp,
    },
    /// Run `key`'s harness rejected a usage limit in `terminal`: the run
    /// exits and a `next` ask opens with why `limit` (D37, D38), unless a
    /// `next` ask is open already or the run waits for review. A stale
    /// terminal changes nothing.
    LimitReached {
        key: RunKey,
        terminal: TerminalId,
        /// None where the harness tells none.
        resets_at: Option<Timestamp>,
        restore_point: Option<CommitSha>,
        ask: AskId,
        now: Timestamp,
    },
    /// `by` interrupted live run `key`'s turn through the harness; the run
    /// stays live (D37).
    Interrupted { key: RunKey, by: By, now: Timestamp },
    /// Run `key`'s agent reported `outcome` (MCP `report` or `patchbay report`).
    Report {
        key: RunKey,
        outcome: Outcome,
        now: Timestamp,
    },
    /// Run `key`'s turn ended in `terminal`; `handoff` is its file, if one
    /// exists. `can_block` is false when the harness can't refuse a stop or
    /// the run is headless: the handoff gate then checks once. `ask` is used
    /// if a `next` ask opens.
    TurnEnded {
        key: RunKey,
        terminal: TerminalId,
        handoff: Option<HandoffCheck>,
        can_block: bool,
        restore_point: Option<CommitSha>,
        ask: AskId,
        now: Timestamp,
    },
    /// `by` answered open ask `ask` through `via`: a choice, text or both,
    /// on a `next` ask an action, and on a `review` ask its review; text
    /// alone on a `next` ask continues. `next` is used if a `next` ask
    /// opens (a reviewed run that ends routes).
    Answer {
        ask: AskId,
        choice: Option<String>,
        text: Option<String>,
        action: Option<Action>,
        review: Option<ReviewAnswer>,
        next: AskId,
        by: By,
        via: Via,
        now: Timestamp,
    },
    /// `by` sends the next message on the finished phase, with no ask: Continue,
    /// Follow up or Close (D38). Refused unless the phase has finished.
    Proceed {
        text: Option<String>,
        action: Action,
        by: By,
        via: Via,
        now: Timestamp,
    },
    /// Run `key`'s harness started or resumed `session`.
    SessionStarted {
        key: RunKey,
        session: SessionId,
        harness: HarnessId,
        version: String,
        cwd: PathBuf,
        now: Timestamp,
    },
    /// The Conductor's harness in open `terminal` moved to `session`, such as
    /// after `/clear`; the latest one wins.
    ConductorSessionStarted {
        terminal: TerminalId,
        session: SessionId,
        harness: HarnessId,
        version: String,
        cwd: PathBuf,
        now: Timestamp,
    },
    /// `by` reopens a closed patch whose workdir still exists; `ask` is the
    /// `next` ask it opens.
    Reopen { by: By, ask: AskId, now: Timestamp },
    /// `by` closes the open patch with no `next` ask open: live and exited
    /// runs end with no outcome, the phase ends, and every open ask closes
    /// (D39).
    Close {
        resolution: Resolution,
        cleanup: Cleanup,
        by: By,
        reason: CloseReason,
        now: Timestamp,
    },
    /// The daemon removed a deleted patch's workdir.
    WorkdirRemoved { now: Timestamp },
    /// Run `key`'s harness asks to use a tool no permission rule decides, in
    /// `terminal`; `text` is the tool and its input as the adapter renders
    /// them (`Bash: cargo publish`). `ask` is the `permission` ask it opens.
    /// A terminal the run left changes nothing.
    PermissionRequested {
        key: RunKey,
        terminal: TerminalId,
        text: String,
        ask: AskId,
        now: Timestamp,
    },
    /// Run `key`'s harness asks the person a question with these choices
    /// (`AskUserQuestion`); `ask` is the `question` ask it opens. A terminal
    /// the run left changes nothing.
    QuestionAsked {
        key: RunKey,
        terminal: TerminalId,
        text: String,
        choices: Vec<String>,
        ask: AskId,
        now: Timestamp,
    },
    /// The hook holding run `key`'s open ask went away in `terminal` before
    /// anyone answered: Patchbay records the close, as a deny for a
    /// `permission` ask and with no answer for a `question` ask.
    HarnessAskReleased {
        key: RunKey,
        terminal: TerminalId,
        now: Timestamp,
    },
    /// Open the patch terminal `terminal`, a shell tab or the Conductor's;
    /// `session` only with the Conductor.
    OpenTerminal {
        terminal: TerminalId,
        kind: TerminalKind,
        session: Option<SessionId>,
        now: Timestamp,
    },
    /// Close the open patch terminal `terminal`.
    CloseTerminal {
        terminal: TerminalId,
        now: Timestamp,
    },
}

/// What happened to a patch; the log of these is the patch (D8). Never an
/// effect: what must happen next is a [`PatchWant`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchEvent {
    /// `by` opened the patch.
    PatchOpened {
        patch: PatchId,
        name: PatchName,
        brief: Brief,
        workdir: WorkdirSpec,
        branch: Branch,
        autonomy: Autonomy,
        by: By,
        /// The patch whose Conductor started this one (D53).
        parent: Option<PatchId>,
        at: Timestamp,
    },
    /// A phase started, its driver pinned in full: a workflow's whole graph
    /// (D38).
    PhaseStarted {
        phase: PhaseNumber,
        driver: Driver,
        origin: Origin,
        /// A Follow up's text, which its first run takes as its first message.
        input: Option<String>,
        at: Timestamp,
    },
    /// The phase ended, by the answer to `answer` (Follow up or Close), or by
    /// a Close with no ask when `None`. A phase a Reopen resumed ends again,
    /// with another `PhaseEnded` for the same number.
    PhaseEnded {
        phase: PhaseNumber,
        answer: Option<AskId>,
        at: Timestamp,
    },
    /// `by` closed the patch, for `reason`.
    PatchClosed {
        resolution: Resolution,
        cleanup: Cleanup,
        by: By,
        reason: CloseReason,
        at: Timestamp,
    },
    /// The patch got its title; the latest one wins.
    PatchTitled {
        title: PatchTitle,
        by: By,
        at: Timestamp,
    },
    /// Someone paused the patch.
    PatchPaused { by: By, at: Timestamp },
    /// Someone resumed the paused patch.
    PatchResumed { by: By, at: Timestamp },
    /// `by` reopened the closed patch; a pending cleanup is off. The patch
    /// carries on in `phase`, its last one, which ended on the Close; the
    /// next Close or Follow up ends it again with another `PhaseEnded`.
    PatchReopened {
        phase: PhaseNumber,
        by: By,
        at: Timestamp,
    },
    /// The daemon removed the deleted patch's workdir; it can't be reopened.
    WorkdirRemoved { at: Timestamp },
    /// The patch's workdir exists at `path`.
    WorkdirReady {
        path: PathBuf,
        branch: Branch,
        base: Option<CommitSha>,
        at: Timestamp,
    },
    /// The daemon couldn't make a want of kind `want` true, for `error`.
    EffectFailed {
        want: WantKind,
        error: String,
        at: Timestamp,
    },
    /// Run `key` was spawned; `seq` orders it among all the patch's runs, from 1.
    RunSpawned {
        key: RunKey,
        parent: Option<RunKey>,
        by: SpawnedBy,
        seq: u32,
        /// The note a Rerun or Go to step gave it, or the Follow up text a
        /// phase's start step takes once its late workdir is ready.
        note: Option<String>,
        /// The session it resumes (Continue on a done run, or a `continue`
        /// edge).
        session: Option<SessionId>,
        at: Timestamp,
    },
    /// Run `key` is live in `terminal`.
    TerminalStarted {
        key: RunKey,
        terminal: TerminalId,
        restore_point: Option<CommitSha>,
        at: Timestamp,
    },
    /// A harness session is `session`: a run's, whose next terminal
    /// continues it, or the Conductor's, when its harness moved it to a new
    /// one.
    SessionBound {
        of: SessionOf,
        session: SessionId,
        harness: HarnessId,
        version: String,
        cwd: PathBuf,
        at: Timestamp,
    },
    /// `by` interrupted live run `key`'s turn; it stays live.
    Interrupted { key: RunKey, by: By, at: Timestamp },
    /// Run `key`'s terminal ended before it was done; its workdir at `restore_point`.
    RunExited {
        key: RunKey,
        /// The terminal's exit code, when it left one; above 128 it is a signal.
        exit: Option<i32>,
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
    /// Run `key`'s agent reported `outcome`; the latest one counts.
    OutcomeReported {
        key: RunKey,
        outcome: Outcome,
        at: Timestamp,
    },
    /// The handoff gate refused run `key`'s stop; `reason` goes back to its agent.
    StopBlocked {
        key: RunKey,
        reason: String,
        at: Timestamp,
    },
    /// Run `key`'s handoff file at `path` had content `sha`; the store copies
    /// it into the log (D8), valid or not.
    HandoffWritten {
        key: RunKey,
        path: PathBuf,
        sha: HandoffSha,
        at: Timestamp,
    },
    /// Run `key` is done, with the handoff the next step takes when it left
    /// a valid one.
    RunDone {
        key: RunKey,
        outcome: Option<Outcome>,
        handoff: Option<HandoffRef>,
        restore_point: Option<CommitSha>,
        at: Timestamp,
    },
    /// The phase followed `edge` out of run `from` because it ended with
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
        /// The run the ask is about; a `cap` ask's is the capped step's latest run.
        run: Option<RunKey>,
        why: Option<Why>,
        /// What the person is asked.
        text: String,
        /// A harness question's choices; empty for every other kind.
        choices: Vec<String>,
        at: Timestamp,
    },
    /// `by` answered ask `ask` through `via`; the ask is closed.
    Answered {
        /// None when a finished phase took the answer (D38).
        ask: Option<AskId>,
        choice: Option<String>,
        text: Option<String>,
        action: Option<ActionTaken>,
        review: Option<ReviewAnswer>,
        by: By,
        via: Via,
        at: Timestamp,
    },
    /// Run `key` passed its stop and waits for review; Approve finishes it
    /// with these.
    ReviewRequested {
        key: RunKey,
        outcome: Outcome,
        handoff: Option<HandoffRef>,
        restore_point: Option<CommitSha>,
        scope: ReviewScope,
        at: Timestamp,
    },
    /// A patch terminal opened (D54); `session` is the Conductor's.
    TerminalOpened {
        terminal: TerminalId,
        kind: TerminalKind,
        session: Option<SessionId>,
        at: Timestamp,
    },
    /// A patch terminal closed: its tab closed, its program exited, or the
    /// patch did.
    TerminalClosed { terminal: TerminalId, at: Timestamp },
}

/// Whose harness session a `SessionBound` names: a run's, or the
/// Conductor's terminal's (D54). Stored as a `key` or a `terminal`.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionOf {
    Run(RunKey),
    Conductor(TerminalId),
}

/// What must be true now for a patch; computed, never stored (D11).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchWant {
    /// The patch's workdir exists.
    Workdir,
    /// Run `key` has a live terminal: its current one. A pending run wants a
    /// new terminal, on `continuation` when it has one. `message` is a resumed
    /// run's next message (none on a `continue` edge, which goes on from the
    /// handoff that sent it back), or a fresh run's note for its step's prompt.
    Run {
        key: RunKey,
        continuation: Option<Continuation>,
        message: Option<String>,
    },
    /// The workdir is back at `to` before run `key`'s first terminal (Rerun
    /// from start).
    Restore { key: RunKey, to: CommitSha },
    /// Ask `ask` is in the ask queue.
    Ask { ask: AskId },
    /// The patch's Conductor is live: in `terminal` once one is open, on
    /// `session` once it has one (D53).
    Conductor {
        terminal: Option<TerminalId>,
        session: Option<SessionId>,
    },
    /// The closed patch's workdir is removed.
    Cleanup,
}

/// How a run's next terminal continues it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Continuation {
    /// On the harness session bound to the run.
    Session(SessionId),
    /// On the harness session an earlier run of the same step bound, as a
    /// new run (a Continue on a done run, an edge with `session = "continue"`).
    Resume(SessionId),
    /// On a fork of an earlier run's session; fan-out's, none runs today.
    Fork(SessionId),
}

/// Who acted: a person, the Patch's Conductor for one (D53), or Patchbay on
/// its own (#156). Only `Person` is a person. Rules and the
/// orchestrator come with D35.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Person,
    /// The patch's Conductor, acting when the person asks it to (D53).
    Conductor,
    /// The main Conductor, acting when the person asks it to (D56).
    MainConductor,
    Patchbay,
}

/// Which workdir provider a patch uses. `copy` and `dir` come with their providers.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkdirSpec {
    /// A git worktree of `repo` at `path`, on the patch's branch; fixed at open (D24).
    Worktree { repo: PathBuf, path: PathBuf },
    /// The same, on a branch that was there before the patch: Patchbay didn't
    /// make it, so it is never deleted with the workdir (D24).
    ReusedBranch { repo: PathBuf, path: PathBuf },
}

/// What decides a phase's next run (D44). `script` is M2.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Driver {
    /// The phase's workflow graph, pinned in full.
    Workflow(Box<ValidWorkflow>),
    /// One agent conversation on the workdir: each message after a run is
    /// done is a new run on the same harness session.
    Session {
        harness: HarnessId,
        model: Option<String>,
        effort: Option<Effort>,
    },
}

/// Which driver a phase had, as the phase caps count it and `Answered`
/// records a Follow up: a workflow by its id, a session apart from every
/// workflow whatever its id.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverKind {
    Workflow(WorkflowId),
    Session,
}

impl std::fmt::Display for DriverKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Workflow(id) => write!(f, "workflow `{id}`"),
            Self::Session => write!(f, "a session"),
        }
    }
}

impl Driver {
    /// The kind the phase caps count and `Answered` records.
    pub fn kind(&self) -> DriverKind {
        match self {
            Self::Workflow(workflow) => DriverKind::Workflow(workflow.workflow().id.clone()),
            Self::Session { .. } => DriverKind::Session,
        }
    }

    /// The workflow of a workflow driver.
    pub fn workflow(&self) -> Option<&ValidWorkflow> {
        match self {
            Self::Workflow(workflow) => Some(workflow),
            Self::Session { .. } => None,
        }
    }

    /// The graph the phase's steps, caps and edges come from: the workflow,
    /// or a session's single `session` step.
    pub fn graph(&self) -> ValidWorkflow {
        match self {
            Self::Workflow(workflow) => (**workflow).clone(),
            Self::Session {
                harness,
                model,
                effort,
            } => ValidWorkflow::session(harness.clone(), model.clone(), *effort),
        }
    }
}

/// What a phase starts from.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// The patch's brief.
    Brief,
    /// The patch's newest valid handoff, on run `run`'s `RunDone`.
    Handoff { run: RunKey },
}

/// Who spawned a run.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnedBy {
    /// The phase's graph, entering a step.
    Graph,
    /// An answer to ask `ask`.
    Answer { ask: Option<AskId> },
}

/// Why a `next` ask opened (D38).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// The run ended with an outcome no edge routes on.
    Ended(Outcome),
    /// An edge led into a step that has had all its runs.
    Cap,
    /// The run's terminal ended before it was done.
    Exited,
    /// A usage limit the harness won't wait out (#156).
    Limit { resets_at: Option<Timestamp> },
    /// The run's turn ended without a valid handoff (#49).
    NoReport,
    /// The daemon couldn't make a want of this kind true. Named by its kind,
    /// never by the error's text.
    Failed(WantKind),
    /// Someone reopened the closed patch.
    Reopened,
}

/// The kind of a [`PatchWant`], without its data.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WantKind {
    Workdir,
    Run,
    Ask,
    Restore,
}

impl fmt::Display for WantKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Workdir => "workdir",
            Self::Run => "run",
            Self::Ask => "ask",
            Self::Restore => "restore",
        })
    }
}

/// Why the Patch decider rejected a command.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PatchError {
    /// A person titled the patch, so only a person renames it (D53).
    #[error("a person titled this patch: only a person renames it")]
    TitledByPerson,
    /// A title is one line of 1 to 80 characters.
    #[error("a title is one line of 1 to {MAX_TITLE_CHARS} characters")]
    InvalidTitle,
    /// The Conductor answered an ask about a run on its own session.
    #[error("the Conductor can't answer an ask about its own run `{0}`: a person does")]
    OwnRunsAsk(RunKey),
    /// Only a person answers an ask on a paused patch; the main Conductor may
    /// only close it (D56).
    #[error("the patch is paused")]
    Paused,
    /// The patch was already opened.
    #[error("the patch was already opened")]
    AlreadyOpened,
    /// The patch already has a terminal with this id.
    #[error("the patch already has a terminal {0}")]
    TerminalTaken(TerminalId),
    /// An agent's terminal is a run's, never the patch's.
    #[error("an agent's terminal belongs to a run, not to the patch")]
    NotAPatchTerminal,
    /// Only the Conductor's terminal carries a session.
    #[error("only the Conductor's terminal has a session")]
    SessionWithoutConductor,
    /// The patch's Conductor is open; a patch has one at a time.
    #[error("the patch's Conductor is already open")]
    ConductorOpen,
    /// A session phase's run starts in the open Conductor's terminal, as its
    /// turn (D53), and not in this one.
    #[error("a session phase's run starts in the Conductor's terminal, not {0}")]
    NotConductorTerminal(TerminalId),
    /// The patch never opened this patch terminal.
    #[error("the patch has no terminal {0}")]
    UnknownTerminal(TerminalId),
    /// The patch terminal was already closed.
    #[error("terminal {0} is already closed")]
    TerminalAlreadyClosed(TerminalId),
    /// The patch hasn't been opened yet.
    #[error("the patch hasn't been opened")]
    NotOpened,
    /// A Proceed needs a finished phase.
    #[error("the phase hasn't finished")]
    NotFinished,
    /// A finished phase takes only Continue, Follow up and Close.
    #[error("a finished phase takes only Continue, Follow up and Close")]
    ActionNotForFinished,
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
    /// is nothing to continue; Rerun it.
    #[error("run `{0}` has no session to continue")]
    NoSessionToContinue(RunKey),
    /// The session's directory isn't UTF-8, so its event couldn't be stored.
    #[error("session directory `{}` isn't UTF-8", .0.display())]
    SessionCwdNotUtf8(PathBuf),
    /// A step of this kind can't end with this outcome.
    #[error("{} step can't end with `{outcome}`", .kind.with_article())]
    OutcomeNotForKind { kind: StepKind, outcome: Outcome },
    /// Run's `permission` or `question` ask `0` is still open; the harness
    /// asks one at a time.
    #[error("the run's ask `{0}` is still open")]
    HarnessAskOpen(AskId),
    /// No ask with this id is open.
    #[error("no ask `{0}` is open")]
    AskNotOpen(AskId),
    /// The answer doesn't fit its ask: an action on an ask that isn't
    /// `next`, nothing at all, or Continue or Rerun on an ask about no run.
    #[error("the answer doesn't fit ask `{0}`")]
    AnswerDoesntFit(AskId),
    /// Going past the step's run cap needs a person (D22).
    #[error("only a person goes past `{0}`'s run cap")]
    CapNeedsPerson(StepId),
    /// The step's latest run started with no restore point to go back to.
    #[error("run `{0}` started with no restore point")]
    NoRestorePoint(RunKey),
    /// Only a person starts one more phase of the workflow than its
    /// `max_phases` allows (D22, D43).
    #[error("only a person starts another phase of {0} past its max_phases")]
    PhaseCapNeedsPerson(DriverKind),
    /// Only a person starts a phase past the patch's 10.
    #[error("only a person starts a phase past the patch's {MAX_PHASES_PER_PATCH}")]
    PatchPhaseCapNeedsPerson,
    /// A `next` ask is open: answer it to close the patch.
    #[error("answer ask `{0}` to close the patch")]
    NextAskOpen(AskId),
    /// The patch is closed: only Reopen and WorkdirRemoved act on it.
    #[error("the patch is closed")]
    PatchClosed,
    /// Only a closed patch is reopened or has its workdir removed.
    #[error("the patch isn't closed")]
    PatchNotClosed,
    /// Only a person reopens a patch already reopened automatically 3 times (D43).
    #[error("only a person reopens a patch after {MAX_AUTOMATIC_REOPENS} automatic reopens")]
    ReopenCapNeedsPerson,
    /// The patch's workdir was removed, so it can't be reopened.
    #[error("the patch's workdir was removed")]
    WorkdirRemoved,
    /// The patch was closed with `delete`, so it can't be reopened.
    #[error("the patch was closed with delete")]
    Deleted,
    /// The run's step has no edge or kind that ends with this outcome.
    #[error("`{step}` can't end with `{outcome}`; report one of: {}", gate::listed(.legal))]
    OutcomeNotLegal {
        step: StepId,
        outcome: Outcome,
        legal: Vec<Outcome>,
    },
    /// The handoff's path isn't UTF-8, so its event couldn't be stored.
    #[error("handoff path `{}` isn't UTF-8", .0.display())]
    HandoffPathNotUtf8(PathBuf),
    /// A terminal exited with a handoff but no outcome: only a run that ends
    /// with an outcome leaves one.
    #[error("run `{0}` exited with a handoff but no outcome")]
    HandoffWithoutOutcome(RunKey),
    /// Past the automatic Changes limit of a review without `rounds`, only
    /// a person asks for changes (D43).
    #[error(
        "only a person asks run `{0}` for changes after {MAX_AUTOMATIC_CHANGES} automatic ones"
    )]
    ReviewNeedsPerson(RunKey),
    /// The patch doesn't want this right now, so it can't be done or fail.
    #[error("the patch doesn't want its {0} now")]
    NotWanted(WantKind),
    /// No run starts before the workdir is ready.
    #[error("no run starts before the workdir is ready")]
    WorkdirNotReady,
    /// The daemon reports no failure of this kind of want yet.
    #[error("a {0} want can't be reported as failed")]
    CantFail(WantKind),
    /// Only a person retries a failed workdir after 3 automatic retries (D43).
    #[error("only a person retries after {MAX_AUTOMATIC_RETRIES} automatic retries")]
    RetryCapNeedsPerson,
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

/// The longest patch title, in characters.
pub const MAX_TITLE_CHARS: usize = 80;

/// A patch's display title (D53): one line of 1 to [`MAX_TITLE_CHARS`]
/// characters, trimmed. The patch name stays its handle.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PatchTitle(String);

impl From<PatchTitle> for String {
    fn from(title: PatchTitle) -> Self {
        title.0
    }
}

impl TryFrom<String> for PatchTitle {
    type Error = ParseError;

    fn try_from(title: String) -> Result<Self, ParseError> {
        Self::new(title)
    }
}

impl PatchTitle {
    /// Trims `title`; fails unless one line of 1 to 80 characters is left.
    pub fn new(title: impl Into<String>) -> Result<Self, ParseError> {
        let title = title.into().trim().to_string();
        let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
        if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS || title.chars().any(breaks)
        {
            return Err(ParseError::InvalidPatchTitle);
        }
        Ok(Self(title))
    }

    /// The title.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A patch's short readable name, e.g. `rate-limit`: lowercase ASCII letters,
/// digits and `-`, not starting with `-`. Safe as one folder name and in `pb/<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PatchName(String);

impl From<PatchName> for String {
    fn from(name: PatchName) -> Self {
        name.0
    }
}

impl TryFrom<String> for PatchName {
    type Error = ParseError;

    fn try_from(name: String) -> Result<Self, ParseError> {
        Self::new(name)
    }
}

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
        if state.closed.is_some() {
            return state.decide_closed(cmd);
        }
        match cmd {
            PatchCommand::Open { .. } if state.opened => Err(PatchError::AlreadyOpened),
            PatchCommand::Open {
                patch,
                name,
                driver,
                brief,
                workdir,
                branch,
                autonomy,
                by,
                parent,
                now,
            } => {
                let opened = PatchEvent::PatchOpened {
                    patch: *patch,
                    name: name.clone(),
                    brief: brief.clone(),
                    workdir: workdir.clone(),
                    branch: branch.clone(),
                    autonomy: *autonomy,
                    by: *by,
                    parent: *parent,
                    at: *now,
                };
                open(driver, opened, *now)
            }
            PatchCommand::WorkdirReady {
                path,
                branch,
                base,
                now,
            } => state.ready_workdir(path, branch, base, *now),
            PatchCommand::EffectFailed {
                want,
                error,
                ask,
                now,
            } => state.effect_failed(*want, error, *ask, *now),
            PatchCommand::TerminalStarted {
                key,
                terminal,
                restore_point,
                now,
            } => state.start_terminal(key, *terminal, restore_point, *now),
            PatchCommand::TerminalExited {
                key,
                terminal,
                exit,
                reason,
                outcome,
                handoff,
                restore_point,
                ask,
                now,
            } => state.exit_terminal(
                key,
                *terminal,
                outcome,
                Ending {
                    handoff: handoff.clone(),
                    restore_point: restore_point.clone(),
                    exited: false,
                    exit: *exit,
                    reason: reason.clone(),
                },
                *ask,
                *now,
            ),
            PatchCommand::LimitReached {
                key,
                terminal,
                resets_at,
                restore_point,
                ask,
                now,
            } => state.limit_reached(key, *terminal, *resets_at, restore_point, *ask, *now),
            PatchCommand::SessionStarted {
                key,
                session,
                harness,
                version,
                cwd,
                now,
            } => state.bind_session(key, session, harness, version, cwd, *now),
            PatchCommand::Rename { title, by, now } => state.rename(title, *by, *now),
            PatchCommand::ConductorSessionStarted {
                terminal,
                session,
                harness,
                version,
                cwd,
                now,
            } => state.bind_conductor_session(*terminal, session, harness, version, cwd, *now),
            PatchCommand::Reopen { by, ask, now } => state.reopen(*by, *ask, *now),
            PatchCommand::Close {
                resolution,
                cleanup,
                by,
                reason,
                now,
            } => state.close(*resolution, *cleanup, *by, *reason, *now),
            PatchCommand::Pause { by, now } => state.pause(*by, *now),
            PatchCommand::Resume { by, now } => state.resume(*by, *now),
            PatchCommand::WorkdirRemoved { now } => state.remove_workdir(*now),
            PatchCommand::Interrupted { key, by, now } => state.interrupt(key, *by, *now),
            PatchCommand::Report { key, outcome, now } => state.report(key, outcome, *now),
            PatchCommand::PermissionRequested {
                key,
                terminal,
                text,
                ask,
                now,
            } => state.permission_requested(key, *terminal, text, *ask, *now),
            PatchCommand::QuestionAsked {
                key,
                terminal,
                text,
                choices,
                ask,
                now,
            } => state.question_asked(key, *terminal, (text, choices), *ask, *now),
            PatchCommand::HarnessAskReleased { key, terminal, now } => {
                state.permission_released(key, *terminal, *now)
            }
            PatchCommand::TurnEnded {
                key,
                terminal,
                handoff,
                can_block,
                restore_point,
                ask,
                now,
            } => state.end_turn(
                key,
                *terminal,
                gate::Stop {
                    handoff: handoff.clone(),
                    can_block: *can_block,
                    restore_point: restore_point.clone(),
                },
                *ask,
                *now,
            ),
            PatchCommand::OpenTerminal {
                terminal,
                kind,
                session,
                now,
            } => state.open_terminal(*terminal, *kind, session.clone(), *now),
            PatchCommand::CloseTerminal { terminal, now } => state.close_terminal(*terminal, *now),
            PatchCommand::Proceed {
                text,
                action,
                by,
                via,
                now,
            } => state.proceed(
                answer::Reply {
                    choice: None,
                    text: text.clone(),
                    action: Some(action.clone()),
                    review: None,
                    by: *by,
                    via: *via,
                },
                *now,
            ),
            PatchCommand::Answer {
                ask,
                choice,
                text,
                action,
                review,
                next,
                by,
                via,
                now,
            } => state.answer(
                *ask,
                answer::Reply {
                    choice: choice.clone(),
                    text: text.clone(),
                    action: action.clone(),
                    review: *review,
                    by: *by,
                    via: *via,
                },
                *next,
                *now,
            ),
        }
    }

    fn evolve(mut state: PatchState, event: &PatchEvent) -> PatchState {
        let before = state.status();
        state.apply(event);
        if state.status() != before {
            state.status_since = Some(event.at());
        }
        state
    }

    fn wants(state: &PatchState) -> Vec<PatchWant> {
        state.wants()
    }

    fn initial() -> PatchState {
        PatchState::default()
    }
}

impl PatchEvent {
    /// When the event happened; every event carries `at`.
    pub(crate) fn at(&self) -> Timestamp {
        match self {
            PatchEvent::PatchOpened { at, .. }
            | PatchEvent::PhaseStarted { at, .. }
            | PatchEvent::PhaseEnded { at, .. }
            | PatchEvent::PatchClosed { at, .. }
            | PatchEvent::PatchPaused { at, .. }
            | PatchEvent::PatchResumed { at, .. }
            | PatchEvent::PatchReopened { at, .. }
            | PatchEvent::WorkdirRemoved { at, .. }
            | PatchEvent::WorkdirReady { at, .. }
            | PatchEvent::EffectFailed { at, .. }
            | PatchEvent::RunSpawned { at, .. }
            | PatchEvent::TerminalStarted { at, .. }
            | PatchEvent::SessionBound { at, .. }
            | PatchEvent::Interrupted { at, .. }
            | PatchEvent::RunExited { at, .. }
            | PatchEvent::RunContinued { at, .. }
            | PatchEvent::OutcomeReported { at, .. }
            | PatchEvent::StopBlocked { at, .. }
            | PatchEvent::HandoffWritten { at, .. }
            | PatchEvent::RunDone { at, .. }
            | PatchEvent::EdgeTaken { at, .. }
            | PatchEvent::AskOpened { at, .. }
            | PatchEvent::Answered { at, .. }
            | PatchEvent::ReviewRequested { at, .. }
            | PatchEvent::TerminalOpened { at, .. }
            | PatchEvent::TerminalClosed { at, .. }
            | PatchEvent::PatchTitled { at, .. } => *at,
        }
    }
}

impl PatchState {
    /// The current phase's runs, in spawn order (seq).
    pub fn runs(&self) -> Vec<RunSummary> {
        let Some(phase) = &self.phase else {
            return Vec::new();
        };
        let mut runs: Vec<(&RunKey, &Run)> = self
            .runs
            .iter()
            .filter(|(key, _)| key.phase == phase.number)
            .collect();
        runs.sort_by_key(|(_, run)| run.seq);
        runs.into_iter()
            .map(|(key, run)| run.summary(key))
            .collect()
    }

    /// The patch's own terminals, oldest first, closed ones too.
    pub fn patch_terminals(&self) -> &[PatchTerminal] {
        &self.terminals
    }

    /// Whether `ask` is open.
    pub fn has_open_ask(&self, ask: AskId) -> bool {
        self.asks.iter().any(|open| open.ask == ask)
    }

    /// The edges the current phase took, in order, repeats kept.
    pub fn edges_taken(&self) -> &[EdgeId] {
        &self.edges
    }

    /// The patch whose Conductor started this one, if one did (D53).
    pub fn parent(&self) -> Option<PatchId> {
        self.identity.as_ref().and_then(|identity| identity.parent)
    }

    /// Whether the patch works on a branch that was there before it.
    pub fn reuses_branch(&self) -> bool {
        self.identity
            .as_ref()
            .is_some_and(|identity| identity.reused_branch)
    }

    /// The patch's Patches-list row; None before `PatchOpened`.
    pub fn summary(&self) -> Option<PatchSummary> {
        let identity = self.identity.as_ref()?;
        let current = self.last_run.as_ref().and_then(|key| self.runs.get(key));
        Some(PatchSummary {
            name: identity.name.clone(),
            brief: identity.brief.clone(),
            repo: identity.repo.clone(),
            workdir: identity.workdir.clone(),
            branch: identity.branch.clone(),
            title: self.title.as_ref().map(|title| title.as_str().to_string()),
            current: current.map(|run| CurrentRun {
                step: run.step.clone(),
                phase: run.state.phase(),
            }),
            open_asks: self.asks.len(),
            status: self.status()?,
            status_since: self.status_since?,
        })
    }

    /// The patch's status: None before `PatchOpened`; Closed once closed;
    /// Paused while someone has it paused; NeedsYou while an ask is open;
    /// Finished once its phase ended with `success`; else Running.
    pub fn status(&self) -> Option<PatchStatus> {
        if !self.opened {
            return None;
        }
        if self.closed.is_some() {
            return Some(PatchStatus::Closed);
        }
        if self.paused {
            return Some(PatchStatus::Paused);
        }
        if !self.asks.is_empty() {
            Some(PatchStatus::NeedsYou)
        } else if self.phase_finished() {
            Some(PatchStatus::Finished)
        } else {
            Some(PatchStatus::Running)
        }
    }

    /// A closed patch takes only Reopen and WorkdirRemoved, and ignores Pause
    /// and Resume; a late turn end or exit from a terminal one of its runs had
    /// before changes nothing.
    fn decide_closed(&self, cmd: &PatchCommand) -> Result<Vec<PatchEvent>, PatchError> {
        match cmd {
            PatchCommand::Open { .. } => Err(PatchError::AlreadyOpened),
            PatchCommand::Reopen { by, ask, now } => self.reopen(*by, *ask, *now),
            PatchCommand::WorkdirRemoved { now } => self.remove_workdir(*now),
            PatchCommand::Pause { .. } | PatchCommand::Resume { .. } => Ok(vec![]),
            PatchCommand::TerminalExited { key, terminal, .. }
            | PatchCommand::LimitReached { key, terminal, .. }
            | PatchCommand::TurnEnded { key, terminal, .. }
            | PatchCommand::PermissionRequested { key, terminal, .. }
            | PatchCommand::QuestionAsked { key, terminal, .. }
            | PatchCommand::HarnessAskReleased { key, terminal, .. }
                if self
                    .runs
                    .get(key)
                    .is_some_and(|run| run.left.contains(terminal)) =>
            {
                Ok(vec![])
            }
            _ => Err(PatchError::PatchClosed),
        }
    }

    /// `by` titles the open patch (D53). A title a person gave stays until a
    /// person changes it.
    fn rename(&self, title: &str, by: By, now: Timestamp) -> Result<Vec<PatchEvent>, PatchError> {
        if !self.opened {
            return Err(PatchError::NotOpened);
        }
        let title = PatchTitle::new(title).map_err(|_| PatchError::InvalidTitle)?;
        if by != By::Person && self.titled_by_person {
            return Err(PatchError::TitledByPerson);
        }
        Ok(vec![PatchEvent::PatchTitled { title, by, at: now }])
    }

    /// Opens a patch terminal on an open patch with its workdir: never a run.
    fn open_terminal(
        &self,
        terminal: TerminalId,
        kind: TerminalKind,
        session: Option<SessionId>,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        if !self.opened {
            return Err(PatchError::NotOpened);
        }
        if kind == TerminalKind::Agent {
            return Err(PatchError::NotAPatchTerminal);
        }
        if session.is_some() && kind != TerminalKind::Conductor {
            return Err(PatchError::SessionWithoutConductor);
        }
        if !self.workdir_ready {
            return Err(PatchError::WorkdirNotReady);
        }
        if self.has_terminal(terminal) {
            return Err(PatchError::TerminalTaken(terminal));
        }
        if kind == TerminalKind::Conductor && self.open_conductor().is_some() {
            return Err(PatchError::ConductorOpen);
        }
        Ok(vec![PatchEvent::TerminalOpened {
            terminal,
            kind,
            session,
            at: now,
        }])
    }

    /// Whether `terminal` is a patch terminal of this patch or one of a run's.
    fn has_terminal(&self, terminal: TerminalId) -> bool {
        self.terminals.iter().any(|tab| tab.terminal == terminal)
            || self.runs.values().any(|run| run.had_terminal(terminal))
    }

    fn close_terminal(
        &self,
        terminal: TerminalId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        match self.terminals.iter().find(|tab| tab.terminal == terminal) {
            None => Err(PatchError::UnknownTerminal(terminal)),
            Some(tab) if tab.closed.is_some() => Err(PatchError::TerminalAlreadyClosed(terminal)),
            Some(_) => Ok(vec![PatchEvent::TerminalClosed { terminal, at: now }]),
        }
    }

    /// `TerminalClosed` for every open patch terminal, which every close
    /// writes before `PatchClosed`.
    fn closing_terminals(&self, now: Timestamp) -> impl Iterator<Item = PatchEvent> {
        self.terminals
            .iter()
            .filter(|tab| tab.closed.is_none())
            .map(move |tab| PatchEvent::TerminalClosed {
                terminal: tab.terminal,
                at: now,
            })
    }

    /// `by` pauses the open patch; pausing a paused patch changes nothing.
    fn pause(&self, by: By, now: Timestamp) -> Result<Vec<PatchEvent>, PatchError> {
        if !self.opened {
            return Err(PatchError::NotOpened);
        }
        if self.paused {
            return Ok(vec![]);
        }
        Ok(vec![PatchEvent::PatchPaused { by, at: now }])
    }

    /// `by` resumes the paused patch; an unpaused one changes nothing.
    fn resume(&self, by: By, now: Timestamp) -> Result<Vec<PatchEvent>, PatchError> {
        if !self.opened {
            return Err(PatchError::NotOpened);
        }
        if !self.paused {
            return Ok(vec![]);
        }
        Ok(vec![PatchEvent::PatchResumed { by, at: now }])
    }

    /// `by` closes the open patch with no `next` ask open: every run of the
    /// phase that isn't done ends with no outcome, then the phase, then the
    /// patch. The daemon ends the live terminals after recording.
    fn close(
        &self,
        resolution: Resolution,
        cleanup: Cleanup,
        by: By,
        reason: CloseReason,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        if !self.opened {
            return Err(PatchError::NotOpened);
        }
        if let Some(next) = self.asks.iter().find(|open| open.kind == AskKind::Next) {
            return Err(PatchError::NextAskOpen(next.ask));
        }
        let phase = self.phase()?.number;
        let mut unfinished: Vec<(&RunKey, &Run)> = self
            .runs
            .iter()
            .filter(|(key, run)| key.phase == phase && run.state != RunState::Done)
            .collect();
        unfinished.sort_by_key(|(_, run)| run.seq);
        let mut events: Vec<PatchEvent> = unfinished
            .into_iter()
            .map(|(key, _)| PatchEvent::RunDone {
                key: key.clone(),
                outcome: None,
                handoff: None,
                restore_point: None,
                at: now,
            })
            .collect();
        events.push(PatchEvent::PhaseEnded {
            phase,
            answer: None,
            at: now,
        });
        events.extend(self.closing_terminals(now));
        events.push(PatchEvent::PatchClosed {
            resolution,
            cleanup,
            by,
            reason,
            at: now,
        });
        Ok(events)
    }

    /// How the patch was closed; an error unless it is.
    fn closed(&self) -> Result<&Closed, PatchError> {
        if !self.opened {
            return Err(PatchError::NotOpened);
        }
        self.closed.as_ref().ok_or(PatchError::PatchNotClosed)
    }

    /// `by` reopens the closed patch while its workdir exists: a `next` ask
    /// about its last run, why `reopened` (D39), in its last phase. A Close with
    /// `delete` is final. Past 3 automatic reopens, only a person reopens (D43).
    fn reopen(&self, by: By, ask: AskId, now: Timestamp) -> Result<Vec<PatchEvent>, PatchError> {
        let closed = self.closed()?;
        if self.workdir_removed {
            return Err(PatchError::WorkdirRemoved);
        }
        if closed.cleanup == Cleanup::Delete {
            return Err(PatchError::Deleted);
        }
        if by != By::Person && self.automatic_reopens >= MAX_AUTOMATIC_REOPENS {
            return Err(PatchError::ReopenCapNeedsPerson);
        }
        let reopened = PatchEvent::PatchReopened {
            phase: self.phase()?.number,
            by,
            at: now,
        };
        // A phase that had finished is finished again: nothing to ask.
        if self.phase_finished() {
            return Ok(vec![reopened]);
        }
        Ok(vec![
            reopened,
            PatchEvent::AskOpened {
                ask,
                kind: AskKind::Next,
                run: self.last_run.clone(),
                why: Some(Why::Reopened),
                text: "the patch was reopened".to_string(),
                choices: Vec::new(),
                at: now,
            },
        ])
    }

    /// The daemon removed the workdir of a closed patch: at once after a `delete`,
    /// or later, on a person's word, after a `keep`.
    fn remove_workdir(&self, now: Timestamp) -> Result<Vec<PatchEvent>, PatchError> {
        self.closed()?;
        if self.workdir_removed {
            return Err(PatchError::WorkdirRemoved);
        }
        Ok(vec![PatchEvent::WorkdirRemoved { at: now }])
    }

    /// The run carries out a shell step.
    fn is_shell(&self, run: &Run) -> bool {
        self.is_shell_step(&run.step)
    }

    fn is_shell_step(&self, step: &StepId) -> bool {
        self.phase
            .as_ref()
            .and_then(|phase| phase.workflow.workflow().step(step))
            .is_some_and(|step| step.kind() == StepKind::Shell)
    }

    /// The workdir exists: the phase spawns the run an answer chose while
    /// it wasn't ready, else its start step's first run. While a
    /// `failed(workdir)` ask is open the patch wants no workdir, so none is
    /// reported.
    fn ready_workdir(
        &self,
        path: &Path,
        branch: &Branch,
        base: &Option<CommitSha>,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let phase = self.phase()?;
        if self.workdir_ready {
            return Err(PatchError::WorkdirAlreadyReady);
        }
        if !self.wants_workdir() {
            return Err(PatchError::NotWanted(WantKind::Workdir));
        }
        if path.to_str().is_none() {
            return Err(PatchError::WorkdirPathNotUtf8(path.to_path_buf()));
        }
        let ready = PatchEvent::WorkdirReady {
            path: path.to_path_buf(),
            branch: branch.clone(),
            base: base.clone(),
            at: now,
        };
        let first = match &self.pending_step {
            Some(pending) => {
                let fresh = Fresh {
                    note: pending.note.clone(),
                    session: None,
                };
                let by = SpawnedBy::Answer {
                    ask: Some(pending.ask),
                };
                self.spawn_run(phase, &pending.step, by, fresh, now)?
            }
            None => self.first_run(phase, now)?,
        };
        Ok(vec![ready, first])
    }

    /// The phase's start step's first run, which takes a Follow up's text
    /// as its first message.
    fn first_run(&self, phase: &OpenPhase, now: Timestamp) -> Result<PatchEvent, PatchError> {
        let fresh = Fresh {
            note: phase.input.clone(),
            session: None,
        };
        let start = &phase.workflow.workflow().start;
        self.spawn_run(phase, start, SpawnedBy::Graph, fresh, now)
    }

    /// The daemon couldn't make a want true: a `next` ask, why
    /// `failed(workdir)`, `failed(restore)` or `failed(run)`, which holds
    /// the want back until it is answered.
    fn effect_failed(
        &self,
        want: WantKind,
        error: &str,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        self.phase()?;
        let text = match want {
            WantKind::Workdir => format!("the workdir couldn't be made: {error}"),
            WantKind::Restore => {
                let key = self.wanted_restore().ok_or(PatchError::NotWanted(want))?;
                let to = self
                    .run(&key)?
                    .restore_to
                    .clone()
                    .ok_or(PatchError::NotWanted(want))?;
                return Ok(vec![
                    PatchEvent::EffectFailed {
                        want,
                        error: error.to_string(),
                        at: now,
                    },
                    PatchEvent::AskOpened {
                        ask,
                        kind: AskKind::Next,
                        run: Some(key.clone()),
                        why: Some(Why::Failed(want)),
                        text: format!(
                            "{key} didn't start: the workdir couldn't be restored to {}: {error}",
                            to.as_str()
                        ),
                        choices: Vec::new(),
                        at: now,
                    },
                ]);
            }
            WantKind::Run => {
                let key = self.wanted_run().ok_or(PatchError::NotWanted(want))?;
                return Ok(vec![
                    PatchEvent::EffectFailed {
                        want,
                        error: error.to_string(),
                        at: now,
                    },
                    PatchEvent::AskOpened {
                        ask,
                        kind: AskKind::Next,
                        run: Some(key.clone()),
                        why: Some(Why::Failed(want)),
                        text: format!("{key} didn't start: {error}"),
                        choices: Vec::new(),
                        at: now,
                    },
                ]);
            }
            WantKind::Ask => return Err(PatchError::CantFail(want)),
        };
        if !self.wants_workdir() {
            return Err(PatchError::NotWanted(want));
        }
        Ok(vec![
            PatchEvent::EffectFailed {
                want,
                error: error.to_string(),
                at: now,
            },
            PatchEvent::AskOpened {
                ask,
                kind: AskKind::Next,
                run: None,
                why: Some(Why::Failed(want)),
                text,
                choices: Vec::new(),
                at: now,
            },
        ])
    }

    /// Whether the open patch wants its workdir now: until it is ready,
    /// unless an ask holding it back is open: a `failed(workdir)` one, or a
    /// `reopened` one before it was made.
    fn wants_workdir(&self) -> bool {
        let held_back = self
            .asks
            .iter()
            .any(|open| open.holds == Some(WantKind::Workdir));
        !self.workdir_ready && !held_back
    }

    /// The run whose Restore is wanted now: the first of the wants, so none
    /// held back by a `failed(restore)` ask. A pause doesn't hide it: the
    /// daemon may have been restoring when the pause came in.
    fn wanted_restore(&self) -> Option<RunKey> {
        self.unpaused_wants()
            .into_iter()
            .find_map(|want| match want {
                PatchWant::Restore { key, .. } => Some(key),
                _ => None,
            })
    }

    /// The run whose harness is wanted now: the first of the wants, so none
    /// held back by a `failed(restore)` or `failed(run)` ask. Only a pending
    /// run can fail to start; a live one is wanted too, but it already has.
    /// A pause doesn't hide it: the daemon may have been spawning the
    /// harness when the pause came in.
    fn wanted_run(&self) -> Option<RunKey> {
        self.unpaused_wants()
            .into_iter()
            .find_map(|want| match want {
                PatchWant::Run { key, .. } => self
                    .runs
                    .get(&key)
                    .is_some_and(|run| matches!(run.state, RunState::Pending { .. }))
                    .then_some(key),
                _ => None,
            })
    }

    /// The daemon started `terminal` for run `key`. The same terminal again,
    /// or one the run had before, changes nothing (D11), but for the open
    /// Conductor's, where a session run's next turn starts; another one is
    /// rejected while the run is live, and an exited run starts none until
    /// it is continued, nor a run a `failed(...)` ask holds back.
    fn start_terminal(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        restore_point: &Option<CommitSha>,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let run = self.run(key)?;
        // The Conductor's terminal outlives a run that exits in it, and the
        // run's next turn is in it again.
        let turns_again =
            matches!(run.state, RunState::Pending { .. }) && self.conducts_in(terminal);
        if run.left.contains(&terminal) && !turns_again {
            return Ok(vec![]);
        }
        match run.state {
            RunState::Pending { .. } if self.start_failed_for(key) => {
                Err(PatchError::NotWanted(WantKind::Run))
            }
            RunState::Pending { .. } if !self.may_start_in(terminal) => {
                Err(PatchError::NotConductorTerminal(terminal))
            }
            RunState::Pending { .. } => Ok(vec![PatchEvent::TerminalStarted {
                key: key.clone(),
                terminal,
                restore_point: restore_point.clone(),
                at: now,
            }]),
            RunState::Live { terminal: live } if live == terminal => Ok(vec![]),
            RunState::Live { .. } => Err(PatchError::RunAlreadyLive(key.clone())),
            RunState::Exited => Err(PatchError::RunIsExited(key.clone())),
            RunState::Done => Err(PatchError::RunAlreadyDone(key.clone())),
        }
    }

    /// Whether a run may start in `terminal`: a session phase's runs are the
    /// open Conductor's turns (D53). With no Conductor open, as where a patch
    /// is carried with no daemon to keep one, any terminal will do.
    fn may_start_in(&self, terminal: TerminalId) -> bool {
        !self.in_session_phase() || self.open_conductor().is_none() || self.conducts_in(terminal)
    }

    /// Whether the current phase's runs are turns in `terminal`, the open
    /// Conductor's.
    fn conducts_in(&self, terminal: TerminalId) -> bool {
        self.in_session_phase()
            && self
                .open_conductor()
                .is_some_and(|tab| tab.terminal == terminal)
    }

    pub(super) fn in_session_phase(&self) -> bool {
        self.phase.as_ref().is_some_and(|phase| phase.session)
    }

    /// The Conductor's open terminal, if it has one.
    fn open_conductor(&self) -> Option<&PatchTerminal> {
        self.terminals
            .iter()
            .find(|tab| tab.kind == TerminalKind::Conductor && tab.closed.is_none())
    }

    /// The session a session phase's runs are turns of: the Conductor's, once
    /// it has one (D53).
    fn conductors_session(&self, session_phase: bool) -> Option<SessionId> {
        self.conductor_session.clone().filter(|_| session_phase)
    }

    /// The Conductor's harness in open `terminal` is on `session`. The latest
    /// binding wins (a harness may move to a new session, as `/clear` does);
    /// the same one again changes nothing.
    fn bind_conductor_session(
        &self,
        terminal: TerminalId,
        session: &SessionId,
        harness: &HarnessId,
        version: &str,
        cwd: &Path,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        if !self.opened {
            return Err(PatchError::NotOpened);
        }
        match self.open_conductor() {
            Some(tab) if tab.terminal == terminal => {}
            _ => return Err(PatchError::UnknownTerminal(terminal)),
        }
        if cwd.to_str().is_none() {
            return Err(PatchError::SessionCwdNotUtf8(cwd.to_path_buf()));
        }
        if self.conductor_session.as_ref() == Some(session) {
            return Ok(vec![]);
        }
        Ok(vec![PatchEvent::SessionBound {
            of: SessionOf::Conductor(terminal),
            session: session.clone(),
            harness: harness.clone(),
            version: version.to_string(),
            cwd: cwd.to_path_buf(),
            at: now,
        }])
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
            RunState::Pending { .. } | RunState::Exited => {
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
            of: SessionOf::Run(key.clone()),
            session: session.clone(),
            harness: harness.clone(),
            version: version.to_string(),
            cwd: cwd.to_path_buf(),
            at: now,
        }])
    }

    /// `by` interrupted live run `key`'s turn (D37): recorded, and nothing
    /// else changes; the run stays live in the same terminal. A run that
    /// isn't live rejects it, so the daemon reports an interrupt it reads
    /// from a transcript before the terminal's exit.
    fn interrupt(
        &self,
        key: &RunKey,
        by: By,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        match self.run(key)?.state {
            RunState::Live { .. } => Ok(vec![PatchEvent::Interrupted {
                key: key.clone(),
                by,
                at: now,
            }]),
            RunState::Done => Err(PatchError::RunAlreadyDone(key.clone())),
            RunState::Pending { .. } | RunState::Exited => Err(PatchError::RunNotLive(key.clone())),
        }
    }

    /// Run `key`'s terminal exited. One it had before or was done in
    /// changes nothing. With
    /// `outcome` the run is done, with `handoff` when Patchbay wrote one, and
    /// the phase routes on it; without one it is exited, and a handoff is
    /// rejected.
    fn exit_terminal(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        outcome: &Option<Outcome>,
        ending: Ending,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        if outcome.is_none() && ending.handoff.is_some() {
            return Err(PatchError::HandoffWithoutOutcome(key.clone()));
        }
        let run = self.run(key)?;
        if !self.in_current_terminal(key, run, terminal)? {
            return Ok(vec![]);
        }
        if let Some(outcome) = outcome {
            let ending = Ending {
                exited: true,
                ..ending
            };
            return self.finish(key, run, outcome, ending, ask, now);
        }
        let mut events = vec![PatchEvent::RunExited {
            key: key.clone(),
            exit: ending.exit,
            restore_point: ending.restore_point,
            at: now,
        }];
        // A run waiting for review isn't stuck: its review ask stands.
        if run.review.is_none() {
            events.extend(self.exited_ask(ask, key, ending.exit, ending.reason.as_deref(), now));
        }
        Ok(events)
    }

    /// Run `key`'s harness rejected a usage limit in `terminal`: the run is
    /// exited, and a `limit` ask opens unless a `next` ask is open already
    /// or the run waits for review. A terminal it had before changes nothing.
    fn limit_reached(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        resets_at: Option<Timestamp>,
        restore_point: &Option<CommitSha>,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let run = self.run(key)?;
        if !self.in_current_terminal(key, run, terminal)? {
            return Ok(vec![]);
        }
        let mut events = vec![PatchEvent::RunExited {
            key: key.clone(),
            exit: None,
            restore_point: restore_point.clone(),
            at: now,
        }];
        if run.review.is_none() && !self.next_ask_open() {
            let text = format!("run `{key}` hit a usage limit");
            let why = Why::Limit { resets_at };
            events.push(next_ask(ask, key.clone(), why, text, now));
        }
        Ok(events)
    }

    /// Run `key`'s harness asks in `terminal` to use a tool no rule decides:
    /// a `permission` ask opens and the run waits, live.
    fn permission_requested(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        text: &str,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let choices = answer::PERMISSION_CHOICES.map(str::to_string).to_vec();
        let kind = AskKind::Permission;
        self.harness_asked(key, terminal, (kind, text, choices), ask, now)
    }

    /// Run `key`'s harness asks the person a question in `terminal`: a
    /// `question` ask opens and the run waits, live.
    fn question_asked(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        (text, choices): (&str, &[String]),
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let kind = AskKind::Question;
        self.harness_asked(key, terminal, (kind, text, choices.to_vec()), ask, now)
    }

    /// A harness's ask is no decision point: no phase end, no cap spent. A
    /// terminal the run left changes nothing; a run asks one at a time.
    fn harness_asked(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        (kind, text, choices): (AskKind, &str, Vec<String>),
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let run = self.run(key)?;
        if !self.in_current_terminal(key, run, terminal)? {
            return Ok(vec![]);
        }
        if let Some(open) = self.harness_ask_of(key) {
            return Err(PatchError::HarnessAskOpen(open.ask));
        }
        Ok(vec![PatchEvent::AskOpened {
            ask,
            kind,
            run: Some(key.clone()),
            why: None,
            text: text.to_string(),
            choices,
            at: now,
        }])
    }

    /// Run `key`'s hook went away: its open `permission` ask closes as a deny
    /// by Patchbay, its `question` ask with no answer. A stale terminal or no
    /// open ask changes nothing.
    fn permission_released(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let run = self.run(key)?;
        if !self.in_current_terminal(key, run, terminal)? {
            return Ok(vec![]);
        }
        let Some(open) = self.harness_ask_of(key) else {
            return Ok(vec![]);
        };
        Ok(vec![PatchEvent::Answered {
            ask: Some(open.ask),
            choice: (open.kind == AskKind::Permission).then(|| "deny".to_string()),
            text: None,
            action: None,
            review: None,
            by: By::Patchbay,
            via: Via::Harness,
            at: now,
        }])
    }

    /// Run `key`'s open `permission` or `question` ask, if it has one.
    fn harness_ask_of(&self, key: &RunKey) -> Option<&OpenAsk> {
        self.asks
            .iter()
            .find(|open| waits_in_harness(open.kind) && open.run.as_ref() == Some(key))
    }

    /// Run `key` ended, or waits for a new terminal with comments: the harness
    /// is no longer waiting, so its `permission` or `question` ask leaves the
    /// queue with no event.
    fn close_harness_ask(&mut self, key: &RunKey) {
        self.asks
            .retain(|open| !(waits_in_harness(open.kind) && open.run.as_ref() == Some(key)));
    }

    /// Whether `terminal` is live run `key`'s own: false for one it had
    /// before or was done in, whose reports change nothing; an error for any
    /// other terminal or a run that isn't live.
    fn in_current_terminal(
        &self,
        key: &RunKey,
        run: &Run,
        terminal: TerminalId,
    ) -> Result<bool, PatchError> {
        if run.left.contains(&terminal) {
            return Ok(false);
        }
        match run.state {
            RunState::Pending {
                open: Some(open), ..
            } if open == terminal => Ok(false),
            RunState::Pending { .. } | RunState::Exited => Err(PatchError::RunNotLive(key.clone())),
            RunState::Done => Err(PatchError::RunAlreadyDone(key.clone())),
            RunState::Live { terminal: live } if live != terminal => {
                Err(PatchError::WrongTerminal(terminal))
            }
            RunState::Live { .. } => Ok(true),
        }
    }

    /// The `next` ask for a run that exited, unless a `next` ask is open
    /// already: at most one is (D38), and the open one covers this exit too.
    fn exited_ask(
        &self,
        ask: AskId,
        key: &RunKey,
        exit: Option<i32>,
        reason: Option<&str>,
        now: Timestamp,
    ) -> Option<PatchEvent> {
        if self.next_ask_open() {
            return None;
        }
        let mut text = match exit {
            Some(code) => format!(
                "run `{key}` exited ({}) before it was done",
                describe_exit(code)
            ),
            None => format!("run `{key}` exited before it was done"),
        };
        if let Some(reason) = reason {
            text.push_str(": ");
            text.push_str(reason);
        }
        Some(next_ask(ask, key.clone(), Why::Exited, text, now))
    }

    /// A `next` ask is open. Only an answer closes one.
    fn next_ask_open(&self) -> bool {
        self.asks.iter().any(|open| open.kind == AskKind::Next)
    }

    /// Run `key` ended with `outcome`: its handoff goes into the log, it is
    /// done, and the phase routes on it. A reviewed run waits for review
    /// instead (D46).
    fn finish(
        &self,
        key: &RunKey,
        run: &Run,
        outcome: &Outcome,
        ending: Ending,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let phase = self.phase()?;
        let step = step_in(&phase.workflow, &run.step)?;
        if !step.can_end_with(outcome) {
            return Err(PatchError::OutcomeNotForKind {
                kind: step.kind(),
                outcome: outcome.clone(),
            });
        }
        let mut events = Vec::new();
        if let Some(handoff) = &ending.handoff {
            events.extend(gate::handoff_written(key, run, handoff, now)?);
        }
        if step.review().is_some() {
            events.extend(self.request_review(key, run, outcome, ending, ask, now)?);
            return Ok(events);
        }
        events.push(PatchEvent::RunDone {
            key: key.clone(),
            outcome: Some(outcome.clone()),
            handoff: ending.handoff,
            restore_point: ending.restore_point,
            at: now,
        });
        let routed = self.route(key, &run.step, outcome, ask, now)?;
        events.extend(routed);
        Ok(events)
    }

    /// Routes run `key` of `step` on `outcome`: takes the edge it matches and
    /// spawns the edge's step, or opens a `next` ask when no edge matches or
    /// the edge's step has had all its runs (D22, D36).
    fn route(
        &self,
        key: &RunKey,
        step: &StepId,
        outcome: &Outcome,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let phase = self.phase()?;
        let Some((edge, next)) = phase.workflow.outgoing_edge(step, outcome) else {
            // A success end finishes the phase: nothing to answer (D36).
            if *outcome == Outcome::Success {
                return Ok(vec![]);
            }
            let text = format!("run `{key}` ended with `{outcome}`");
            let why = Why::Ended(outcome.clone());
            return Ok(vec![next_ask(ask, key.clone(), why, text, now)]);
        };
        let taken = PatchEvent::EdgeTaken {
            from: key.clone(),
            edge,
            outcome: outcome.clone(),
            at: now,
        };
        // The edge is recorded even when the cap stops its step, so the
        // answer knows which step was blocked.
        let then = if let Some(latest) = phase.latest_at_cap(&next.to) {
            let cap = phase.workflow.max_runs(&next.to);
            let text = format!("`{}` has had all {cap} of its runs", next.to);
            // The ask acts on the capped step: Continue or Rerun gives it one
            // more run.
            let capped = RunKey::graph(phase.number, next.to.clone(), latest);
            next_ask(ask, capped, Why::Cap, text, now)
        } else {
            // `session = "continue"` resumes the session of the entered
            // step's latest run, else the run starts a new one.
            let session = (!next.session.is_fresh())
                .then(|| self.latest_session(phase, &next.to))
                .flatten();
            let fresh = Fresh {
                note: None,
                session,
            };
            self.spawn_run(phase, &next.to, SpawnedBy::Graph, fresh, now)?
        };
        Ok(vec![taken, then])
    }

    /// The session of `step`'s latest run in the phase that has one: the
    /// one it bound, else the one it resumed.
    fn latest_session(&self, phase: &OpenPhase, step: &StepId) -> Option<SessionId> {
        self.runs
            .iter()
            .filter(|(key, run)| key.phase == phase.number && &run.step == step)
            .max_by_key(|(_, run)| run.seq)
            .and_then(|(_, run)| run.session.clone().or_else(|| run.resumes.clone()))
    }

    /// Spawns the next run of `step` in the phase, `by` the graph or an
    /// answer. One spawn per command, so its `seq` is the latest one plus 1.
    fn spawn_run(
        &self,
        phase: &OpenPhase,
        step: &StepId,
        by: SpawnedBy,
        mut fresh: Fresh,
        now: Timestamp,
    ) -> Result<PatchEvent, PatchError> {
        enterable_step(&phase.workflow, step)?;
        // A session phase's runs are the Conductor's turns, on its session.
        if let Some(session) = self.conductors_session(phase.session) {
            fresh.session = Some(session);
        }
        Ok(PatchEvent::RunSpawned {
            key: RunKey::graph(phase.number, step.clone(), phase.next_run(step)),
            parent: None,
            by,
            seq: self.seq.saturating_add(1),
            note: fresh.note,
            session: fresh.session,
            at: now,
        })
    }

    /// The phase under way; there is one from `Open` on.
    fn phase(&self) -> Result<&OpenPhase, PatchError> {
        self.phase.as_ref().ok_or(PatchError::NotOpened)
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
            PatchEvent::PatchOpened {
                name,
                brief,
                workdir,
                branch,
                parent,
                ..
            } => {
                self.opened = true;
                let (repo, path, reused_branch) = match workdir {
                    WorkdirSpec::Worktree { repo, path } => (repo, path, false),
                    WorkdirSpec::ReusedBranch { repo, path } => (repo, path, true),
                };
                self.identity = Some(Identity {
                    name: name.clone(),
                    brief: brief.clone(),
                    repo: repo.clone(),
                    workdir: path.clone(),
                    branch: branch.clone(),
                    reused_branch,
                    parent: *parent,
                });
            }
            // The ask it opens holds the want back.
            PatchEvent::EffectFailed { .. } => {}
            PatchEvent::PhaseStarted {
                phase,
                driver,
                input,
                ..
            } => {
                self.pending_step = None;
                self.edges.clear();
                self.phases.push(driver.kind());
                self.phase = Some(OpenPhase {
                    number: *phase,
                    session: matches!(driver, Driver::Session { .. }),
                    workflow: Box::new(driver.graph()),
                    automatic_runs: 0,
                    runs_per_step: BTreeMap::new(),
                    input: input.clone(),
                });
            }
            // The phase stays, so a reopened patch carries on in it; a Follow
            // up's PhaseStarted replaces it.
            PatchEvent::PhaseEnded { .. } => {}
            PatchEvent::PatchClosed { cleanup, at, .. } => {
                self.paused = false;
                // A close takes the other open asks with it; a reopen
                // opens its own.
                self.asks.clear();
                self.closed = Some(Closed {
                    cleanup: *cleanup,
                    at: *at,
                });
            }
            PatchEvent::TerminalOpened {
                terminal,
                kind,
                session,
                at,
            } => {
                self.terminals.push(PatchTerminal {
                    terminal: *terminal,
                    kind: *kind,
                    opened: *at,
                    closed: None,
                });
                if session.is_some() {
                    self.conductor_session = session.clone();
                }
            }
            PatchEvent::TerminalClosed { terminal, at } => {
                if let Some(tab) = self
                    .terminals
                    .iter_mut()
                    .find(|tab| tab.terminal == *terminal)
                {
                    tab.closed = Some(*at);
                }
            }
            PatchEvent::PatchReopened { by, .. } => {
                self.closed = None;
                if *by != By::Person {
                    self.automatic_reopens = self.automatic_reopens.saturating_add(1);
                }
            }
            PatchEvent::PatchTitled { title, by, .. } => {
                self.title = Some(title.clone());
                self.titled_by_person |= *by == By::Person;
            }
            PatchEvent::PatchPaused { .. } => {
                // A pause kills the live run: no harness waits any more.
                self.paused = true;
                self.asks.retain(|open| !waits_in_harness(open.kind));
            }
            PatchEvent::PatchResumed { .. } => self.paused = false,
            PatchEvent::WorkdirRemoved { .. } => self.workdir_removed = true,
            PatchEvent::WorkdirReady { branch, .. } => {
                self.workdir_ready = true;
                if let Some(identity) = self.identity.as_mut() {
                    identity.branch = branch.clone();
                }
            }
            PatchEvent::RunSpawned {
                key,
                seq,
                by,
                note,
                session,
                ..
            } => {
                self.pending_step = None;
                self.spawned(key, *seq, *by, note, session);
            }
            PatchEvent::TerminalStarted {
                key,
                terminal,
                restore_point,
                at,
            } => {
                if let Some(run) = self.runs.get_mut(key) {
                    run.start(*terminal, restore_point, *at);
                }
            }
            // A run the gate finished keeps its terminal open (an interactive
            // one); its later reports and exit change nothing.
            PatchEvent::RunDone {
                key,
                outcome,
                handoff,
                restore_point,
                at,
            } => {
                if let Some(run) = self.runs.get_mut(key) {
                    // Close ends an exited or review-waiting run with no
                    // point of its own; it keeps the one it recorded.
                    if let Some(point) = restore_point {
                        run.ended_at = Some(point.clone());
                    }
                    run.leave_terminal();
                    run.state = RunState::Done;
                    run.handed_off = handoff.is_some();
                    run.ended_with = outcome.clone();
                    run.ended = Some(*at);
                    run.review = None;
                    run.logged = None;
                }
                self.close_harness_ask(key);
            }
            PatchEvent::AskOpened {
                ask,
                kind,
                run,
                why,
                ..
            } => {
                let holds = match why {
                    Some(Why::Failed(want)) => Some(*want),
                    Some(Why::Reopened) if !self.workdir_ready => Some(WantKind::Workdir),
                    _ => None,
                };
                self.asks.push(OpenAsk {
                    ask: *ask,
                    kind: *kind,
                    run: run.clone(),
                    holds,
                    why: why.clone(),
                });
            }
            PatchEvent::Answered {
                ask,
                text,
                action,
                by,
                ..
            } => self.answered(*ask, text, action, *by),
            PatchEvent::EdgeTaken { edge, .. } => self.edges.push(*edge),
            PatchEvent::ReviewRequested {
                key,
                outcome,
                handoff,
                restore_point,
                ..
            } => {
                if let Some(run) = self.runs.get_mut(key) {
                    run.ended_at = restore_point.clone();
                    run.review = Some(PendingReview {
                        outcome: outcome.clone(),
                        handoff: handoff.clone(),
                        restore_point: restore_point.clone(),
                    });
                    // A passed stop ends the turn; the next one logs afresh.
                    run.logged = None;
                }
                // The run isn't over: a background subagent's hook may still
                // wait, so its ask stays open.
            }
            PatchEvent::OutcomeReported { key, outcome, .. } => {
                if let Some(run) = self.runs.get_mut(key) {
                    run.reported = Some(outcome.clone());
                }
            }
            PatchEvent::StopBlocked { key, .. } => {
                if let Some(run) = self.runs.get_mut(key) {
                    run.blocks = run.blocks.saturating_add(1);
                }
            }
            PatchEvent::HandoffWritten { key, path, sha, .. } => {
                if let Some(run) = self.runs.get_mut(key) {
                    run.logged = Some(HandoffRef {
                        path: path.clone(),
                        sha: sha.clone(),
                    });
                }
            }
            PatchEvent::SessionBound {
                of: SessionOf::Run(key),
                session,
                ..
            } => {
                if let Some(run) = self.runs.get_mut(key) {
                    run.session = Some(session.clone());
                }
            }
            PatchEvent::SessionBound {
                of: SessionOf::Conductor(_),
                session,
                ..
            } => {
                self.conductor_session = Some(session.clone());
            }
            // The run stays live; an interrupt is a record, not a transition.
            PatchEvent::Interrupted { .. } => {}
            PatchEvent::RunExited {
                key,
                restore_point,
                at,
                ..
            } => {
                if let Some(run) = self.runs.get_mut(key) {
                    run.ended_at = restore_point.clone();
                    run.leave_terminal();
                    run.state = RunState::Exited;
                    run.ended = Some(*at);
                }
                self.close_harness_ask(key);
            }
            PatchEvent::RunContinued { key, text, by, .. } => {
                self.answering = None;
                if let Some(run) = self.runs.get_mut(key) {
                    run.continued(text, *by);
                }
                // Without text the run stays live, and its harness may wait.
                if text.is_some() {
                    self.close_harness_ask(key);
                }
            }
        }
    }

    /// Records run `key` as pending, and as its step's latest run in the
    /// phase. A run an answer spawned takes the answer's text as its first
    /// message, and its restore point.
    fn spawned(
        &mut self,
        key: &RunKey,
        seq: u32,
        by: SpawnedBy,
        note: &Option<String>,
        resumes: &Option<SessionId>,
    ) {
        self.seq = seq;
        self.last_run = Some(key.clone());
        let Some(segment) = key.path.last() else {
            return;
        };
        let answering = match by {
            SpawnedBy::Answer { .. } => self.answering.take().unwrap_or_default(),
            SpawnedBy::Graph => Answering::default(),
        };
        let automatic = answering.automatic;
        self.runs.insert(
            key.clone(),
            Run {
                step: segment.step.clone(),
                state: RunState::Pending {
                    message: note.clone().or(answering.text),
                    open: None,
                },
                session: None,
                resumes: resumes.clone(),
                left: Vec::new(),
                started_at: None,
                ended_at: None,
                restore_to: answering.restore_to,
                blocks: 0,
                reported: None,
                logged: None,
                seq,
                handed_off: false,
                review: None,
                rounds: 0,
                automatic_changes: 0,
                ended_with: None,
                started: None,
                ended: None,
            },
        );
        if let Some(phase) = self.phase.as_mut() {
            phase.runs_per_step.insert(segment.step.clone(), segment.n);
            if automatic {
                phase.automatic_runs = phase.automatic_runs.saturating_add(1);
            }
        }
    }

    /// What the patch wants now: its unpaused wants, but only its open asks
    /// while it is paused, since a paused patch does nothing on its own and
    /// resume restores the rest.
    fn wants(&self) -> Vec<PatchWant> {
        if self.paused {
            return self.asks_wanted();
        }
        self.unpaused_wants()
    }

    /// The workdir until it is ready, unless an ask holds it back (a
    /// `failed(workdir)` one, or a `reopened` one before it was made); a
    /// terminal for every pending or live run; every open ask. A closed
    /// patch wants only its workdir's cleanup, when it was closed with
    /// `delete` and the workdir is still there.
    fn unpaused_wants(&self) -> Vec<PatchWant> {
        if !self.opened {
            return vec![];
        }
        if let Some(closed) = &self.closed {
            return closed.wants(self.workdir_removed);
        }
        let mut wants = Vec::new();
        if self.wants_workdir() {
            wants.push(PatchWant::Workdir);
        }
        if self.workdir_ready {
            wants.push(PatchWant::Conductor {
                terminal: self.open_conductor().map(|tab| tab.terminal),
                session: self.conductor_session.clone(),
            });
        }
        for (key, run) in &self.runs {
            if !self.start_failed_for(key) {
                wants.extend(run.wants(key));
            }
        }
        wants.extend(self.asks_wanted());
        wants
    }

    /// Every open ask is in the ask queue.
    fn asks_wanted(&self) -> Vec<PatchWant> {
        self.asks
            .iter()
            .map(|open| PatchWant::Ask { ask: open.ask })
            .collect()
    }
}

impl PatchState {
    /// Whether an open `failed(restore)` or `failed(run)` ask holds run
    /// `key` back.
    fn start_failed_for(&self, key: &RunKey) -> bool {
        self.asks
            .iter()
            .any(|open| open.holds_run() && open.run.as_ref() == Some(key))
    }
}

impl OpenAsk {
    /// Whether this is a `failed(restore)` or `failed(run)` ask: about a
    /// run that never started, which it holds back.
    fn holds_run(&self) -> bool {
        matches!(self.holds, Some(WantKind::Restore | WantKind::Run))
    }
}

impl Run {
    /// The run as readers see it.
    fn summary(&self, key: &RunKey) -> RunSummary {
        let phase = self.state.phase();
        let terminal = match self.state {
            // A run continued with changes is still in its open terminal.
            RunState::Live { terminal }
            | RunState::Pending {
                open: Some(terminal),
                ..
            } => Some(terminal),
            _ => self.left.last().copied(),
        };
        RunSummary {
            key: key.clone(),
            step: self.step.clone(),
            phase,
            outcome: self.ended_with.clone(),
            terminal,
            handed_off: self.handed_off,
            started: self.started,
            ended: self.ended,
            restore_point: self.started_at.clone(),
            end_restore_point: self.ended_at.clone(),
        }
    }

    /// Remembers its live or still open terminal as one it had, whose exit
    /// changes nothing.
    fn leave_terminal(&mut self) {
        match self.state {
            RunState::Live { terminal }
            | RunState::Pending {
                open: Some(terminal),
                ..
            } => self.left.push(terminal),
            RunState::Pending { open: None, .. } | RunState::Exited | RunState::Done => {}
        }
    }

    /// Its live terminal, or the record of where it began: the first one
    /// starts with the workdir it found. A new terminal leaves the one it
    /// kept open.
    fn start(&mut self, terminal: TerminalId, restore_point: &Option<CommitSha>, at: Timestamp) {
        self.started.get_or_insert(at);
        if self.never_started() {
            self.started_at = restore_point.clone();
        }
        if !matches!(self.state, RunState::Pending { open: Some(open), .. } if open == terminal) {
            self.leave_terminal();
        }
        self.left.retain(|left| *left != terminal);
        self.state = RunState::Live { terminal };
    }

    /// Pending, and has never had a terminal.
    fn never_started(&self) -> bool {
        matches!(self.state, RunState::Pending { open: None, .. }) && self.left.is_empty()
    }

    /// Folds `RunContinued`: it waits for a terminal with `text` as its next
    /// message, keeping a live one open for the daemon to type it into. Typed
    /// straight into its live terminal (no text), it stays live. Continuing
    /// from a review uses one of its rounds.
    fn continued(&mut self, text: &Option<String>, by: By) {
        self.ended = None;
        self.ended_at = None;
        if self.review.take().is_some() {
            self.rounds = self.rounds.saturating_add(1);
            if by != By::Person {
                self.automatic_changes = self.automatic_changes.saturating_add(1);
            }
        }
        self.state = match self.state {
            RunState::Live { terminal } if text.is_none() => RunState::Live { terminal },
            RunState::Live { terminal } => RunState::Pending {
                message: text.clone(),
                open: Some(terminal),
            },
            RunState::Pending { .. } | RunState::Exited | RunState::Done => RunState::Pending {
                message: text.clone(),
                open: None,
            },
        };
    }

    /// A terminal while the run is pending or live, after a restore if it
    /// is a Rerun from start that hasn't started. A pending run's next
    /// terminal continues its bound session, else resumes the session it was
    /// spawned on; a live one already has its terminal.
    fn wants(&self, key: &RunKey) -> Vec<PatchWant> {
        let (continuation, message) = match &self.state {
            RunState::Pending { message, .. } => {
                let continuation = match (&self.session, &self.resumes) {
                    (Some(session), _) => Some(Continuation::Session(session.clone())),
                    (None, Some(resumed)) => Some(Continuation::Resume(resumed.clone())),
                    (None, None) => None,
                };
                (continuation, message.clone())
            }
            RunState::Live { .. } => (None, None),
            RunState::Exited | RunState::Done => return vec![],
        };
        let mut wants = Vec::new();
        if let Some(to) = self.restore_to.clone().filter(|_| self.never_started()) {
            wants.push(PatchWant::Restore {
                key: key.clone(),
                to,
            });
        }
        wants.push(PatchWant::Run {
            key: key.clone(),
            continuation,
            message,
        });
        wants
    }
}

impl Closed {
    /// Cleanup from the close until the workdir is removed.
    fn wants(&self, workdir_removed: bool) -> Vec<PatchWant> {
        if self.cleanup == Cleanup::Keep || workdir_removed {
            return vec![];
        }
        vec![PatchWant::Cleanup]
    }
}

impl OpenPhase {
    /// `step`'s latest run, when it has had as many runs in this phase as
    /// its cap allows.
    fn latest_at_cap(&self, step: &StepId) -> Option<RunNumber> {
        self.runs_per_step
            .get(step)
            .copied()
            .filter(|latest| latest.get() >= self.workflow.max_runs(step))
    }

    /// The number `step`'s next run in this phase gets.
    fn next_run(&self, step: &StepId) -> RunNumber {
        self.runs_per_step
            .get(step)
            .map_or(RunNumber::FIRST, |latest| latest.next())
    }
}

/// A harness holds an ask of this kind open only while its run waits.
fn waits_in_harness(kind: AskKind) -> bool {
    matches!(kind, AskKind::Permission | AskKind::Question)
}

/// An exit code as the ask shows it: `143, SIGTERM`. The shell reports a
/// signal as 128 plus its number; no signal is above 64, so a code past 192
/// (`exit 255`) is a plain exit.
fn describe_exit(code: i32) -> String {
    let name = match code.checked_sub(128) {
        Some(1) => Some("SIGHUP"),
        Some(2) => Some("SIGINT"),
        Some(3) => Some("SIGQUIT"),
        Some(6) => Some("SIGABRT"),
        Some(9) => Some("SIGKILL"),
        Some(11) => Some("SIGSEGV"),
        Some(13) => Some("SIGPIPE"),
        Some(14) => Some("SIGALRM"),
        Some(15) => Some("SIGTERM"),
        _ => None,
    };
    match name {
        Some(name) => format!("{code}, {name}"),
        None if (129..=192).contains(&code) => format!("{code}, signal {}", code - 128),
        None => code.to_string(),
    }
}

/// What a run that ends leaves: the handoff the next step takes, and where
/// its workdir was.
struct Ending {
    handoff: Option<HandoffRef>,
    restore_point: Option<CommitSha>,
    /// Its terminal is gone: it ended on its exit.
    exited: bool,
    /// The exit code its terminal left.
    exit: Option<i32>,
    /// Why its terminal ended, as the daemon told it.
    reason: Option<String>,
}

/// What a fresh run starts with beyond its step: a note, or a session to
/// resume.
#[derive(Default)]
struct Fresh {
    note: Option<String>,
    session: Option<SessionId>,
}

/// A `next` ask about `run`.
fn next_ask(ask: AskId, run: RunKey, why: Why, text: String, now: Timestamp) -> PatchEvent {
    PatchEvent::AskOpened {
        ask,
        kind: AskKind::Next,
        run: Some(run),
        why: Some(why),
        text,
        choices: Vec::new(),
        at: now,
    }
}

/// Opens a patch and starts its first phase, pinning the workflow.
fn open(
    driver: &Driver,
    opened: PatchEvent,
    now: Timestamp,
) -> Result<Vec<PatchEvent>, PatchError> {
    // Checked now, for every step and not only the start, so no workdir is
    // made and no run spends anything on a patch that can't reach its end.
    let graph = driver.graph();
    for step in &graph.workflow().steps {
        enterable_step(&graph, step.id())?;
    }
    Ok(vec![
        opened,
        PatchEvent::PhaseStarted {
            phase: PhaseNumber::FIRST,
            driver: driver.clone(),
            origin: Origin::Brief,
            input: None,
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
