//! Carrying a patch (D11): fold its log, make each want true and record what
//! happened, until the patch waits on an ask. Synchronous and free of terminal
//! I/O; the patch actor wraps it later (D34). Every event is in the log before
//! anything acts on it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tracing::info_span;

use anyhow::{Context, bail};
use jiff::Timestamp;
use pb_core::{
    Action, ActionTaken, AskId, AskKind, Autonomy, Branch, Brief, By, CommitSha, Continuation,
    Decider, Driver, Effort, HandoffRef, HandoffSha, Origin, Outcome, ParseError, Patch,
    PatchCommand, PatchError, PatchEvent, PatchId, PatchState, PatchStatus, PatchWant, PhaseNumber,
    RunKey, SessionId, SessionOf, ShellStep, SkillRef, SpawnedBy, Step, StepMode, TerminalId,
    ValidWorkflow, Via, WantKind, Why, WorkdirSpec, handoff_path,
};
use pb_git::{
    Git, GitError, Removed, RestorePointName, RestorePoints, RunBoundary, UnfinishedWork,
    common_dir, remove_restore_points,
};
use pb_harness::claude_code::{CARRY_ON, LaunchSpec, Signal, TranscriptInterrupt};
use pb_proto::{RpcError, RunDoneSummary, RunEnded};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use crate::handoff::{ShellHandoff, shell_handoff};
use crate::hooks::HookCall;
use crate::log::PatchLog;
use crate::recording::{Recording, Recordings};
use crate::stop::Ending;

pub(crate) mod agent;
#[cfg(test)]
mod carried_tests;
mod harness_ask;
mod interrupt;
mod notes;
mod review;

pub(crate) use notes::{Kept, Queue, of_a_child};

pub(crate) use interrupt::run_not_live;

/// The time, which comes in through commands (D21).
pub(crate) trait Clock {
    fn now(&self) -> Timestamp;
}

/// New IDs, which come in through commands (D21).
pub(crate) trait Ids {
    fn patch(&mut self) -> PatchId;
    fn terminal(&mut self) -> TerminalId;
    fn ask(&mut self) -> AskId;
    /// A harness session id, for a run's fresh session.
    fn session(&mut self) -> Result<SessionId, ParseError>;
}

/// Opens a workdir's restore points (D40).
pub(crate) trait OpenRestorePoints {
    fn open(&self, workdir: &Path) -> Result<Box<dyn RestorePoints>, GitError>;
}

/// Runs shell steps' commands.
pub(crate) trait ShellRuns {
    /// Runs `run.command` with `sh -c` in `run.workdir` until it ends.
    fn run(&mut self, run: ShellRun<'_>) -> ShellDone;
}

/// Runs agent and route steps' headless `claude`.
pub(crate) trait AgentRuns {
    /// Starts `run.spec` and waits for it to end, calling `on` for `Spawned`
    /// once it runs and for each stream line Patchbay uses as it arrives.
    fn run(&mut self, run: AgentRun, on: &mut dyn FnMut(AgentSignal)) -> AgentDone;

    /// Whether a session phase's runs are turns of the patch's Conductor.
    fn conducts(&self) -> bool {
        false
    }

    /// The open Conductor's terminal, which its turns run in.
    fn turn_terminal(&self) -> Option<TerminalId> {
        None
    }

    /// Whether the next turn's message is still to be typed, once the
    /// Conductor is idle.
    fn turn_waits(&self) -> bool {
        false
    }

    /// Runs one turn of the Conductor, as `run` does a process: `Starting`
    /// before its message goes, `Spawned` as the turn begins, then what
    /// happens until it ends. None if the Conductor ended before that: the
    /// run still waits for its turn.
    fn turn(&mut self, _turn: Turn, _on: &mut dyn FnMut(AgentSignal)) -> Option<AgentDone> {
        Some(AgentDone {
            end: ShellEnd::NotStarted("there is no Conductor here".to_string()),
        })
    }

    /// The socket the runs' hooks reach the daemon on; none where no daemon listens.
    fn socket(&self) -> Option<PathBuf> {
        None
    }
}

/// Where what happened goes as it is recorded: the human lines.
pub(crate) trait EventSink {
    fn event(&mut self, event: &PatchEvent);
    /// Something went wrong that doesn't stop the patch.
    fn warning(&mut self, text: &str);
    /// A note for the Conductor of `parent`, the patch's parent (D53).
    fn parent_note(&mut self, _parent: PatchId, _note: String) {}
}

/// A `next` ask's why, as D38 names it: `ended(success)`, `cap`, `failed(workdir)`…
pub(crate) fn why_text(why: &Why) -> String {
    match why {
        Why::Ended(outcome) => format!("ended({outcome})"),
        Why::Cap => "cap".to_string(),
        Why::Exited => "exited".to_string(),
        Why::Limit {
            resets_at: Some(at),
        } => format!("limit, resets {at}"),
        Why::Limit { resets_at: None } => "limit".to_string(),
        Why::NoReport => "no report".to_string(),
        Why::Failed(want) => format!("failed({want})"),
        Why::Reopened => "reopened".to_string(),
        _ => format!("{why:?}"),
    }
}

/// Hears nothing: a test's carry whose events only the log keeps.
#[cfg(test)]
pub(crate) struct Quiet;

#[cfg(test)]
impl EventSink for Quiet {
    fn event(&mut self, _event: &PatchEvent) {}

    fn warning(&mut self, _text: &str) {}
}

/// One shell step's command to run.
pub(crate) struct ShellRun<'a> {
    /// Called every few moments while the step runs.
    pub(crate) tick: &'a mut dyn FnMut(),
    pub(crate) command: &'a str,
    pub(crate) workdir: &'a Path,
    /// Called with each line the command prints, newline included, as it prints it.
    pub(crate) shown: &'a mut dyn FnMut(&[u8]),
}

/// One agent or route run's `claude` to start.
pub(crate) struct AgentRun {
    pub(crate) spec: LaunchSpec,
    /// Where the run's `claude` goes: a piped process, or a terminal.
    pub(crate) mode: StepMode,
    /// The run's terminal, which `TerminalStarted` records: an interactive
    /// run's terminal gets this id.
    pub(crate) terminal: TerminalId,
    /// The run's Claude Code session, which a fresh interactive run learns
    /// from its own launch rather than from a stream.
    pub(crate) session: SessionId,
    /// Set once the run's `Stop` passed the handoff gate with a valid
    /// handoff: an interactive run's terminal then ends (D14).
    pub(crate) gate: GatePassed,
    /// Set while a client's interrupt waits for the run's process to be sent it.
    pub(crate) interrupt: InterruptAsked,
    /// What to type into a terminal run's terminal as its next message.
    pub(crate) typing: TypeAsked,
    /// Which of the run's dialogs may be on its terminal's screen.
    pub(crate) asking: Asking,
}

/// One session run as a turn of the Conductor (D53).
pub(crate) struct Turn {
    /// What it is told, unless its turn is already under way.
    pub(crate) message: String,
    /// The patch's brief, which a Conductor that never got it is told first.
    pub(crate) brief: String,
    /// Set while a client's interrupt waits to be sent.
    pub(crate) interrupt: InterruptAsked,
}

/// A client asked to interrupt the live run. The carry sets it; what runs the
/// process takes it, sends the harness's interrupt and says how that went.
#[derive(Clone, Debug, Default)]
pub(crate) struct InterruptAsked(Arc<AtomicBool>);

impl InterruptAsked {
    pub(crate) fn ask(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// True once, if it was asked since the last take.
    pub(crate) fn take(&self) -> bool {
        self.0.swap(false, Ordering::SeqCst)
    }
}

/// A message waiting to be typed into the live run's terminal: a review's
/// comments (D46).
#[derive(Debug, Clone, Default)]
pub(crate) struct TypeAsked(Arc<Mutex<Option<String>>>);

impl TypeAsked {
    pub(crate) fn ask(&self, message: String) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(message);
    }

    pub(crate) fn take(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// Why the run's process wasn't sent an interrupt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotSent {
    /// It has ended.
    Ended,
    /// Another reason, in words for the person.
    Because(String),
}

/// A client's `patch.interrupt` of the live run.
#[derive(Debug)]
pub(crate) struct LiveInterrupt {
    /// The one run it names; none for every live run.
    pub(crate) run: Option<RunKey>,
    pub(crate) by: pb_core::By,
    pub(crate) via: pb_core::Via,
    /// Answered once the interrupt is recorded, or with why it isn't.
    pub(crate) reply: oneshot::Sender<Result<(), RpcError>>,
}

/// The run is over for its terminal: the turn of a valid stop ended, a
/// review's answer ended the run, or Claude never took its comments. The carry
/// sets it for a review, and says what it made of the latest stop; the terminal
/// the run is in sets it once a valid stop's turn is over, and then ends.
#[derive(Clone, Debug, Default)]
pub(crate) struct GatePassed {
    over: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl GatePassed {
    pub(crate) fn pass(&self) {
        self.over.store(true, Ordering::SeqCst);
    }

    pub(crate) fn passed(&self) -> bool {
        self.over.load(Ordering::SeqCst)
    }

    /// Whether the latest `Stop` passed the handoff gate. Its turn may still
    /// go on: the repo's own `Stop` hooks can send the agent on.
    pub(crate) fn judge_stop(&self, valid: bool) {
        self.stop.store(valid, Ordering::SeqCst);
    }

    pub(crate) fn stop_passed(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

/// What of the live run's `permission` and `question` dialogs may be on its
/// terminal's screen, where an Enter would answer one. The carry sets it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Asking {
    waits: Arc<AtomicBool>,
    unanswered: Arc<AtomicBool>,
}

/// See [`Asking`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dialog {
    None,
    /// An ask of the run's waits in the queue.
    Asked,
    /// A hook got no decision, so no ask tells when its dialog is gone.
    Unanswered,
}

impl Asking {
    pub(crate) fn set(&self, waits: bool) {
        self.waits.store(waits, Ordering::SeqCst);
    }

    /// For good: nothing says when that dialog is answered.
    pub(crate) fn unanswered(&self) {
        self.unanswered.store(true, Ordering::SeqCst);
    }

    pub(crate) fn dialog(&self) -> Dialog {
        if self.waits.load(Ordering::SeqCst) {
            Dialog::Asked
        } else if self.unanswered.load(Ordering::SeqCst) {
            Dialog::Unanswered
        } else {
            Dialog::None
        }
    }
}

/// What happens while `claude` runs.
#[derive(Debug)]
pub(crate) enum AgentSignal {
    /// The Conductor is about to be told the run's message, or was launched
    /// with it: the workdir is as the turn finds it.
    Starting,
    /// The process started: the run has a terminal from here on.
    Spawned,
    /// A `stream-json` line Patchbay uses.
    Stream(Signal),
    /// A terminal run's turn hit a usage limit, which told no reset time.
    LimitReached,
    /// What the terminal showed, newline included: Claude's text, a tool
    /// call's line, a line of stderr; or a terminal's raw bytes.
    Shown(Vec<u8>),
    /// Claude's `result` line, which says what the run cost.
    Result(ResultLine),
    /// A hook the run's `claude` ran, which waits for the answer (#218).
    Hook(HookCall),
    /// Something went wrong that doesn't end the run.
    Warned(String),
    /// Claude took the message asked to be typed into the terminal, or why not.
    Typed(Result<(), String>),
    /// The interrupt asked for was sent to the process, or why not.
    InterruptSent(Result<(), NotSent>),
    /// The session's transcript tells of an interrupt.
    TranscriptInterrupted(TranscriptInterrupt),
    /// A moment passed with the run live (every 20 ms): what it waits on can
    /// be answered, and a hook that went away noticed.
    Tick,
}

/// Why a live run does not take an answer.
#[derive(Debug)]
pub(crate) enum Refused {
    /// The ask is closed, or never was.
    Closed(AskId),
    /// Another reason, in words for the person.
    Because(String),
}

/// A client's answer while a run is live: a choice and its words to the held
/// `permission` or `question` ask, or a review to the run's `review` ask.
#[derive(Debug)]
pub(crate) struct LiveAnswer {
    pub(crate) ask: AskId,
    pub(crate) choice: Option<String>,
    pub(crate) text: Option<String>,
    /// The answer carries an action, which a `permission`, `question` or
    /// `review` ask does not take.
    pub(crate) acts: bool,
    /// The answer to a review ask.
    pub(crate) review: Option<pb_core::ReviewAnswer>,
    pub(crate) by: pb_core::By,
    pub(crate) via: pb_core::Via,
}

/// The commands clients send a patch while its run is live (#219). Only the
/// answer to the run's open `permission`, `question` or `review` ask is taken;
/// every other command stays queued for after the run.
pub(crate) trait LiveCommands {
    /// Takes the answers waiting: `record` is called with each one, and the
    /// client gets its result at once. A recorded answer gives the asks
    /// still open, which the queue is told before the client hears.
    fn answers(
        &mut self,
        record: &mut dyn FnMut(
            LiveAnswer,
        ) -> anyhow::Result<Result<Vec<pb_proto::AskView>, Refused>>,
    ) -> anyhow::Result<()>;

    /// Takes the interrupts waiting; each is answered once the run is sent it.
    fn interrupts(&mut self) -> Vec<LiveInterrupt> {
        Vec::new()
    }

    /// The patch's open asks changed while the run is live: tell the queue.
    fn asks_changed(&mut self, asks: Vec<pb_proto::AskView>);

    /// Takes what is asked about the patch's own terminals, which a live run
    /// never makes wait.
    fn terminals(&mut self, _ledger: Ledger<'_>) -> anyhow::Result<()> {
        Ok(())
    }

    /// Makes the patch's `Conductor` want true; whether that recorded anything.
    fn keep_conductor(&mut self, _ledger: Ledger<'_>) -> anyhow::Result<bool> {
        Ok(false)
    }
}

/// A patch's log as its actor writes it, for what is recorded beside the
/// runs' events: the patch terminals.
pub(crate) struct Ledger<'a> {
    pub(crate) carried: &'a mut CarriedPatch,
    pub(crate) log: &'a mut PatchLog,
    pub(crate) events: &'a mut dyn EventSink,
    pub(crate) clock: &'a dyn Clock,
    pub(crate) ids: &'a mut dyn Ids,
}

impl Ledger<'_> {
    pub(crate) fn state(&self) -> &PatchState {
        self.carried.state()
    }

    pub(crate) fn workdir(&self) -> Option<PathBuf> {
        self.carried.workdir()
    }

    /// Records what `cmd` gives, unless the patch refuses it.
    pub(crate) fn record(&mut self, cmd: PatchCommand) -> anyhow::Result<Result<(), PatchError>> {
        match self.carried.decide(&cmd) {
            Ok(events) => {
                self.carried.append_to(self.log, self.events, &events)?;
                Ok(Ok(()))
            }
            Err(refused) => Ok(Err(refused)),
        }
    }
}

/// What Claude's `result` line says about the run. Absent where it didn't say.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ResultLine {
    pub(crate) duration_ms: Option<u64>,
    pub(crate) cost_usd: Option<f64>,
    pub(crate) turns: Option<u32>,
    pub(crate) input_tokens: Option<u64>,
    pub(crate) output_tokens: Option<u64>,
    /// The agent's last reply.
    pub(crate) reply: Option<String>,
}

/// How an agent's `claude` ended; `NotStarted` before `Spawned` means it never ran.
pub(crate) struct AgentDone {
    pub(crate) end: ShellEnd,
}

/// How a shell process ended, and the last lines it printed, without colour codes.
pub(crate) struct ShellDone {
    pub(crate) end: ShellEnd,
    pub(crate) tail: Vec<String>,
}

/// What `patch.resume` tells a run whose turn Patchbay's stop cut off.
const STOPPED_MESSAGE: &str = "Patchbay was stopped during your turn; carry on where you left off.";

/// What a turn is told first when the workdir was put back for it: the
/// conversation remembers files as they were.
const PUT_BACK: &str = "The workdir was put back to how it was when this step last started, so \
what you changed since is gone.";

/// How a shell process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ShellEnd {
    Exit(i32),
    Signal(i32),
    /// It never ran, or its end couldn't be read; the text says why.
    NotStarted(String),
    /// It ran, and how it ended couldn't be read; the text says why.
    Unread(String),
    /// The daemon was asked to stop and stopped it; how it ended isn't recorded.
    Stopped,
}

/// The exit code a shell left: a signal's is 128 plus its number, as a shell
/// reports it.
pub(crate) fn exit_code(end: &ShellEnd) -> Option<i32> {
    match end {
        ShellEnd::Exit(code) => Some(*code),
        ShellEnd::Signal(signal) => Some(128 + signal),
        _ => None,
    }
}

/// What carrying a patch came to.
pub(crate) enum Carried {
    /// The patch waits on these asks; none once it is closed.
    Waits(Vec<AskView>),
    /// The daemon was asked to stop during a step, whose end isn't recorded,
    /// or while the workdir was made, which is.
    Stopped,
}

/// Where the patch's worktree goes: chosen before the patch opens and kept in
/// `PatchOpened` (D24), so a resumed patch makes the same one.
#[derive(Debug, Clone)]
pub(crate) struct WorkdirPlan {
    pub(crate) repo: PathBuf,
    pub(crate) path: PathBuf,
    /// The branch was there before the patch: it is checked out as it is, and
    /// never deleted with the workdir.
    pub(crate) reused: bool,
}

/// What carrying a patch needs from the world.
pub(crate) struct World<'a> {
    pub(crate) clock: &'a dyn Clock,
    pub(crate) ids: &'a mut dyn Ids,
    pub(crate) git: &'a dyn Git,
    pub(crate) restore_points: &'a dyn OpenRestorePoints,
    /// How this patch's live run is ended.
    pub(crate) ending: &'a Ending,
    pub(crate) shells: &'a mut dyn ShellRuns,
    pub(crate) agents: &'a mut dyn AgentRuns,
    /// The `claude` program agent and route steps start.
    pub(crate) claude: &'a Path,
    pub(crate) events: &'a mut dyn EventSink,
    /// Where terminals' recordings go.
    pub(crate) recordings: &'a Recordings,
    /// The run in progress and its recording; none between runs.
    pub(crate) run: Option<RunRecording>,
    /// The clients' commands, where the patch's actor takes them while a run is live.
    pub(crate) live: Option<&'a mut dyn LiveCommands>,
    /// App Support: the patches' logs and kept handoffs, and the worktrees' folder.
    pub(crate) data: &'a Path,
    /// The person's home folder: their skill library is in it. None when
    /// `HOME` isn't set.
    pub(crate) home: Option<&'a Path>,
}

/// The run being recorded: its recording, and what its done frame needs.
pub(crate) struct RunRecording {
    pub(crate) recording: Recording,
    pub(crate) began: Timestamp,
    pub(crate) result: Option<ResultLine>,
    /// How the process ended, once it has.
    pub(crate) end: Option<ShellEnd>,
}

impl World<'_> {
    /// Something went wrong that doesn't stop the patch: in the log, and in
    /// the recording of the run it happened in.
    pub(crate) fn warn(&mut self, text: &str) {
        self.events.warning(text);
        if let Some(run) = &self.run {
            run.recording.warning(self.clock.now(), text);
        }
    }

    /// Starts recording terminal `terminal`, which began now.
    pub(crate) fn begin_recording(&mut self, terminal: TerminalId, began: Timestamp) {
        self.run = Some(RunRecording {
            recording: self.recordings.begin(terminal, began),
            began,
            result: None,
            end: None,
        });
    }

    /// Ends the run's recording with how the run ended: Claude's `result`
    /// when it said, and the process's end, else the time it took. Called
    /// before the event that ends the run, so whoever sees that end finds the
    /// done frame. Not so for a review answered while the run is live: the
    /// answer ends the run, and the frame follows once its process exits. A
    /// run with no recording, or already ended, ends none.
    pub(crate) fn end_recording(&mut self) {
        self.close_recording(None);
    }

    /// Ends the run's recording as one that ended in an error.
    pub(crate) fn end_recording_in_error(&mut self) {
        self.close_recording(Some(RunEnded::Error));
    }

    /// Ends the run's recording; `ended`, when given, wins over what the
    /// process's end says.
    fn close_recording(&mut self, ended: Option<RunEnded>) {
        let Some(run) = self.run.take() else { return };
        let now = self.clock.now();
        let elapsed = now.as_millisecond() - run.began.as_millisecond();
        let elapsed = u64::try_from(elapsed).unwrap_or_default();
        let result = run.result.unwrap_or_default();
        let stopped = if self.ending.closing() {
            RunEnded::Closed
        } else {
            RunEnded::Paused
        };
        let summary = RunDoneSummary {
            duration_ms: result.duration_ms.unwrap_or(elapsed),
            cost_usd: result.cost_usd,
            turns: result.turns,
            input_tokens: result.input_tokens,
            output_tokens: result.output_tokens,
            exit: match run.end {
                Some(ShellEnd::Exit(code)) => Some(code),
                _ => None,
            },
            signal: match run.end {
                Some(ShellEnd::Signal(signal)) => Some(signal),
                _ => None,
            },
            ended: ended.or(match run.end {
                Some(ShellEnd::Stopped) => Some(stopped),
                Some(ShellEnd::NotStarted(_)) => Some(RunEnded::NotStarted),
                Some(ShellEnd::Unread(_)) => Some(RunEnded::Error),
                _ => None,
            }),
        };
        run.recording.done(now, summary);
    }
}

/// An open ask, as `AskOpened` put it.
#[derive(Debug, Clone)]
pub(crate) struct AskView {
    pub(crate) ask: AskId,
    pub(crate) kind: AskKind,
    pub(crate) run: Option<RunKey>,
    pub(crate) why: Option<Why>,
    pub(crate) text: String,
    /// A harness question's choices.
    pub(crate) choices: Vec<String>,
    pub(crate) opened: Timestamp,
}

/// What a restart needs to read the interrupts a run's transcript holds.
#[derive(Debug, Clone, Default)]
struct RunTranscript {
    session: Option<SessionId>,
    /// Where `SessionBound` says it ran; a resumed run's is the workdir.
    cwd: Option<PathBuf>,
    /// When its latest terminal started.
    started: Option<Timestamp>,
    /// When its latest terminal's last `Interrupted` was recorded; the log's
    /// order says whose it is, since the clock may stand still or be set back.
    interrupted: Option<Timestamp>,
}

/// Why a session phase's new run is a turn of its own, and not the person's
/// next message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewTurn {
    /// It starts the phase.
    Phase,
    /// Rerun, the workdir put back first when `from_start`.
    Rerun { from_start: bool },
}

/// How the patch's Conductor is launched: what its first phase's driver said
/// (D53). Its session goes on, so no later phase changes it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Opening {
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<Effort>,
    /// A `[conductor]` table's skill and prompt, which open its first message.
    pub(crate) skill: Option<SkillRef>,
    pub(crate) prompt: Option<String>,
}

impl Opening {
    fn of(driver: &Driver) -> Self {
        match driver {
            Driver::Session { model, effort, .. } => Self {
                model: model.clone(),
                effort: *effort,
                ..Self::default()
            },
            Driver::Workflow(workflow) => workflow
                .workflow()
                .conductor
                .as_ref()
                .map(|table| Self {
                    model: table.model.clone(),
                    effort: table.effort,
                    skill: table.skill.clone(),
                    prompt: table.prompt.clone(),
                })
                .unwrap_or_default(),
            // `Driver` is non-exhaustive.
            _ => Self::default(),
        }
    }
}

/// A patch folded from its log, with what the daemon needs beyond the decider's state.
#[derive(Default)]
pub(crate) struct CarriedPatch {
    state: PatchState,
    patch: Option<PatchId>,
    branch: Option<Branch>,
    workflow: Option<ValidWorkflow>,
    /// The current phase's driver, as its `PhaseStarted` pinned it.
    driver: Option<Driver>,
    /// The first phase's, once it started.
    opening: Option<Opening>,
    /// The current phase's number.
    phase: Option<PhaseNumber>,
    /// The current phase is a session: its runs' handoff is their last reply.
    session: bool,
    /// How many times the patch became finished.
    finishes: usize,
    /// The current phase finished, and nothing ran in it since: resuming or
    /// reopening the patch makes it finished again, which is not news (D53).
    phase_done: bool,
    /// The current phase's Follow up text.
    input: Option<String>,
    /// What the current phase starts from.
    origin: Option<Origin>,
    /// The action of the latest answer, until a run it spawns.
    answered: Option<ActionTaken>,
    /// A session phase's runs that haven't started, but for those that go on
    /// from an earlier turn.
    new_turns: BTreeMap<RunKey, NewTurn>,
    /// The sessions a run ended in: `claude` can resume those.
    ended_in: BTreeSet<String>,
    plan: Option<WorkdirPlan>,
    workdir: Option<PathBuf>,
    /// The commit the workdir's branch was made from.
    base: Option<CommitSha>,
    brief: Option<Brief>,
    autonomy: Option<Autonomy>,
    /// Each run's `seq`, which names its handoff.
    seqs: BTreeMap<RunKey, u32>,
    /// Every run the patch spawned, in any phase, with where its valid handoff was when it
    /// ended.
    handoffs: BTreeMap<RunKey, Option<PathBuf>>,
    asks: HashMap<AskId, AskView>,
    /// The terminal each live run is in, from `TerminalStarted` until the run's end.
    live: BTreeMap<RunKey, TerminalId>,
    /// The live runs a pause ended: a person stopped them, so Resume carries
    /// them on, as a restart doesn't an interactive one.
    paused: BTreeSet<RunKey>,
    /// The runs that have a harness session to continue: bound, or resumed.
    sessions: BTreeSet<RunKey>,
    /// What finds each run's transcript again, and what it was told since.
    transcripts: BTreeMap<RunKey, RunTranscript>,
    /// The newest handoff a run ended with: the next fresh run's context.
    last_handoff: Option<HandoffRef>,
    /// The runs an edge, or a Continue past the cap an edge hit, spawned on
    /// an earlier run's session: their first message is the handoff that
    /// sent them back.
    sent_back: BTreeSet<RunKey>,
    /// The asks a run cap opened: Continue on one goes on where the edge
    /// that hit the cap would have.
    cap_asks: HashSet<AskId>,
    /// Each reviewed run's latest review scope and how many times it
    /// stopped for review: what its open review ask tells the app.
    reviews: HashMap<RunKey, (pb_core::ReviewScope, u32)>,
}

impl CarriedPatch {
    /// The driver of the current phase.
    pub(crate) fn driver(&self) -> Option<&Driver> {
        self.driver.as_ref()
    }

    /// How the Conductor is launched.
    pub(crate) fn opening(&self) -> Opening {
        self.opening.clone().unwrap_or_default()
    }

    /// Folds the log.
    pub(crate) fn fold(log: &PatchLog) -> anyhow::Result<Self> {
        let mut patch = Self::default();
        for event in log.read()? {
            patch.apply(&event);
        }
        Ok(patch)
    }

    /// What the log folded to.
    pub(crate) fn state(&self) -> &PatchState {
        &self.state
    }

    /// Every run the patch spawned, with where its valid handoff was.
    pub(crate) fn handoffs(&self) -> &BTreeMap<RunKey, Option<PathBuf>> {
        &self.handoffs
    }

    /// The patch's id.
    pub(crate) fn patch(&self) -> anyhow::Result<PatchId> {
        self.patch.context("the patch has no id")
    }

    /// The patch's workdir, once made.
    pub(crate) fn workdir(&self) -> Option<PathBuf> {
        self.workdir.clone()
    }

    /// The commit the patch's branch was at when it opened, when the workdir has one.
    pub(crate) fn base(&self) -> Option<CommitSha> {
        self.base.clone()
    }

    /// The repo the patch's worktree is of.
    pub(crate) fn repo(&self) -> anyhow::Result<PathBuf> {
        let plan = self
            .plan
            .as_ref()
            .context("the patch has no workdir plan")?;
        Ok(plan.repo.clone())
    }

    /// Decides `cmd`, appends its events to the log, then folds and shows them.
    pub(crate) fn record(
        &mut self,
        log: &mut PatchLog,
        world: &mut World<'_>,
        cmd: PatchCommand,
    ) -> anyhow::Result<()> {
        let events = self
            .decide(&cmd)
            .with_context(|| format!("rejected {cmd:?}"))?;
        if events.is_empty() {
            // Carrying would make the same want true forever.
            bail!("{cmd:?} changed nothing");
        }
        self.append(log, world, &events)
    }

    /// Like `record` for a command that may change nothing, which is no error,
    /// and that is recorded while another part of the world is in use.
    pub(crate) fn record_if_new(
        &mut self,
        log: &mut PatchLog,
        sink: &mut dyn EventSink,
        cmd: &PatchCommand,
    ) -> anyhow::Result<()> {
        let events = self
            .decide(cmd)
            .with_context(|| format!("rejected {cmd:?}"))?;
        self.append_to(log, sink, &events)
    }

    /// What `cmd` would record, or why the patch refuses it; nothing is written.
    pub(crate) fn decide(&self, cmd: &PatchCommand) -> Result<Vec<PatchEvent>, PatchError> {
        Patch::decide(&self.state, cmd)
    }

    /// Appends events `decide` gave to the log, then folds and shows them.
    pub(crate) fn append(
        &mut self,
        log: &mut PatchLog,
        world: &mut World<'_>,
        events: &[PatchEvent],
    ) -> anyhow::Result<()> {
        self.append_to(log, &mut *world.events, events)
    }

    pub(crate) fn append_to(
        &mut self,
        log: &mut PatchLog,
        sink: &mut dyn EventSink,
        events: &[PatchEvent],
    ) -> anyhow::Result<()> {
        log.append(events)?;
        let mut made = Vec::new();
        for event in events {
            let before = self.before(event);
            self.apply(event);
            sink.event(event);
            made.extend(self.notes_of(event, &before, &mut |text| sink.warning(text)));
            if let Some(parent) = self.state.parent()
                && let Some(note) =
                    self.parent_note_of(event, &before, &mut |text| sink.warning(text))
            {
                sink.parent_note(parent, note);
            }
        }
        // At once: the Conductor may not look for a while.
        if !made.is_empty() {
            Queue::beside(log.path()).add(made);
        }
        Ok(())
    }

    /// Makes the patch's wants true, one at a time, until it waits on an
    /// ask, or the daemon is asked to stop.
    pub(crate) fn carry(
        &mut self,
        log: &mut PatchLog,
        world: &mut World<'_>,
    ) -> anyhow::Result<Carried> {
        loop {
            if self.end_live_terminal(log, world)? {
                // A terminal left by a crash closed its run's asks: the queue
                // hears before the next run, which may be long.
                if let Some(live) = world.live.as_mut() {
                    live.asks_changed(self.open_asks());
                }
                continue;
            }
            if let Some(live) = world.live.as_mut() {
                let ledger = Ledger {
                    carried: self,
                    log,
                    events: &mut *world.events,
                    clock: world.clock,
                    ids: &mut *world.ids,
                };
                if live.keep_conductor(ledger)? {
                    continue;
                }
            }
            let wants = beside_conductor(Patch::wants(&self.state));
            let waits = wants
                .iter()
                .any(|want| matches!(want, PatchWant::Ask { .. }));
            // A closed patch, its workdir kept or removed, or one whose phase
            // finished wants nothing.
            if waits || wants.is_empty() {
                return Ok(Carried::Waits(
                    wants.iter().filter_map(|want| self.ask(want)).collect(),
                ));
            }
            // Ended between steps: no new run starts, and the patch stays open.
            if world.ending.asked() {
                return Ok(Carried::Stopped);
            }
            match &wants[0] {
                PatchWant::Workdir => {
                    if self.make_workdir(log, world)? {
                        return Ok(Carried::Stopped);
                    }
                }
                // Wanted until the run's first terminal, so the run starts
                // right after.
                PatchWant::Restore { key, to } => {
                    if let Err(error) = self.restore(world, key, to) {
                        let cmd = PatchCommand::EffectFailed {
                            want: WantKind::Restore,
                            error: format!("{error:#}"),
                            ask: world.ids.ask(),
                            now: world.clock.now(),
                        };
                        self.record(log, world, cmd)?;
                        continue;
                    }
                    let (continuation, message) = run_want(&wants, key);
                    if self.run(log, world, key, continuation, message)? == RunEnd::Stopped {
                        return Ok(Carried::Stopped);
                    }
                }
                PatchWant::Run {
                    key,
                    continuation,
                    message,
                } => {
                    let (continuation, message) = (continuation.clone(), message.clone());
                    if self.run(log, world, key, continuation, message)? == RunEnd::Stopped {
                        return Ok(Carried::Stopped);
                    }
                }
                PatchWant::Cleanup => self.cleanup(log, world)?,
                want => bail!("patchbayd can't make {want:?} true yet"),
            }
        }
    }

    /// The open asks as the ask queue lists them, oldest first. A `next` ask
    /// can go to any step of the workflow.
    pub(crate) fn open_asks(&self) -> Vec<pb_proto::AskView> {
        let (Some(patch), Some(workflow)) = (self.patch, &self.workflow) else {
            return Vec::new();
        };
        let steps: Vec<pb_core::StepId> = workflow
            .workflow()
            .steps
            .iter()
            .map(|step| step.id().clone())
            .collect();
        let mut asks: Vec<&AskView> = self.asks.values().collect();
        asks.sort_by_key(|ask| (ask.opened, ask.ask.to_string()));
        asks.into_iter()
            .map(|ask| {
                let review = ask
                    .run
                    .as_ref()
                    .filter(|_| ask.kind == AskKind::Review)
                    .and_then(|run| self.reviews.get(run));
                pb_proto::AskView {
                    id: ask.ask,
                    patch,
                    kind: ask.kind,
                    why: ask.why.as_ref().map(why_text),
                    run: ask.run.clone(),
                    text: Some(ask.text.clone()),
                    steps: if ask.kind == AskKind::Next {
                        steps.clone()
                    } else {
                        Vec::new()
                    },
                    choices: ask.choices.clone(),
                    scope: review.map(|(scope, _)| *scope),
                    revision: review.map_or(0, |(_, stops)| *stops),
                    opened: ask.opened,
                }
            })
            .collect()
    }

    /// What deleting the workdir would lose, if anything; none when there is no workdir.
    pub(crate) fn unfinished_work(
        &self,
        world: &World<'_>,
    ) -> anyhow::Result<Option<UnfinishedWork>> {
        let (Some(plan), Some(workdir), Some(branch)) = (&self.plan, &self.workdir, &self.branch)
        else {
            return Ok(None);
        };
        let work = if plan.reused {
            world
                .git
                .unfinished_work_keeping_branch(&plan.repo, workdir, branch)
        } else {
            world.git.unfinished_work(&plan.repo, workdir, branch)
        };
        Ok(work?)
    }

    /// Whether the patch's work has landed in the repo's default branch and its
    /// workdir holds nothing more: a finished patch like that closes itself.
    pub(crate) fn landed(&self, world: &World<'_>) -> anyhow::Result<bool> {
        let (Some(plan), Some(branch)) = (&self.plan, &self.branch) else {
            return Ok(false);
        };
        if !world.git.merged(&plan.repo, branch, self.base.as_ref())? {
            return Ok(false);
        }
        // A squash or rebase merge leaves the branch's own commits on no other ref, and
        // they are in the default branch all the same: only files and a lock still count.
        Ok(self
            .unfinished_work(world)?
            .is_none_or(|work| work.changed.is_empty() && work.locked.is_none()))
    }

    /// Removes the workdir a Close with delete leaves wanted gone, and records it. Each step
    /// is harmless to repeat, so a run cut short is finished by the next (D11); a stop waits
    /// for it. The handoffs are copied out first, then the worktree and branch go, then the
    /// restore points.
    pub(crate) fn cleanup(
        &mut self,
        log: &mut PatchLog,
        world: &mut World<'_>,
    ) -> anyhow::Result<()> {
        let patch = self.patch()?;
        world.ending.removing_workdir();
        let removed = self.remove_workdir(world, patch);
        world.ending.workdir_removed();
        if let Err(error) = removed {
            // Nothing is recorded: the want stays, and `patch.resume` makes it true again.
            bail!("couldn't delete the workdir: {error:#}; finish with `patchbay resume {patch}`");
        }
        let now = world.clock.now();
        self.record(log, world, PatchCommand::WorkdirRemoved { now })
    }

    fn remove_workdir(&self, world: &mut World<'_>, patch: PatchId) -> anyhow::Result<()> {
        let (Some(plan), Some(workdir), Some(branch)) = (&self.plan, &self.workdir, &self.branch)
        else {
            // The workdir was never made: nothing to remove.
            return Ok(());
        };
        keep_handoffs(workdir, &world.data.join("patches").join(patch.to_string()))?;
        let workdirs = world.data.join("worktrees");
        let removed = if plan.reused {
            world
                .git
                .remove_worktree_keeping_branch(&plan.repo, workdir, &workdirs)?
        } else {
            world
                .git
                .remove_worktree(&plan.repo, workdir, branch, &workdirs)?
        };
        let (left, branch_in_use) = match removed {
            Removed::BranchInUse { at } => (None, Some(at)),
            Removed::FolderLeft { at, branch_in_use } => (Some(at), branch_in_use),
            _ => (None, None),
        };
        if let Some(at) = left {
            world
                .events
                .warning(&format!("git no longer knows {}; it stays", at.display()));
        }
        if let Some(at) = branch_in_use {
            world.events.warning(&format!(
                "branch {} is checked out in {}; it stays",
                branch.as_str(),
                at.display()
            ));
        }
        match common_dir(&plan.repo) {
            Ok(git_dir) => remove_restore_points(&git_dir, &patch)?,
            // A repo deleted, or no longer a git repo, took its restore points with it.
            Err(GitError::NotARepo { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    /// Ends a terminal the log says is live, as a restart does (D11): this
    /// process ends every terminal it starts, so a live one is a dead
    /// process's. Its run is exited, no outcome known (D37); true if one ended.
    fn end_live_terminal(
        &mut self,
        log: &mut PatchLog,
        world: &mut World<'_>,
    ) -> anyhow::Result<bool> {
        let Some((key, terminal)) = self.live.iter().next() else {
            return Ok(false);
        };
        let (key, terminal) = (key.clone(), *terminal);
        let paused = self.paused.contains(&key);
        // Before the exit: only a live run records an interrupt.
        self.record_missed_interrupts(log, world, &key)?;
        let restore_point = self.review_point(&key).flatten();
        let ask = world.ids.ask();
        let cmd = PatchCommand::TerminalExited {
            reason: None,
            exit: None,
            key: key.clone(),
            terminal,
            outcome: None,
            handoff: None,
            restore_point,
            ask,
            now: world.clock.now(),
        };
        self.record(log, world, cmd)?;
        // Ctrl-C, a crash and a reboot all leave an agent's turn unfinished:
        // carry on without asking, but only in the ask this exit opened. A
        // shell step's command isn't run again unasked, and neither is an
        // interactive session a restart cut: a person's terminal doesn't
        // reopen on its own, so the run waits on its ask until someone answers
        // Continue. Nor is a headless turn a person interrupted, whose exit
        // the daemon missed. One a person paused, Resume carries on.
        let step = self.step(&key)?;
        let agent = matches!(step, Step::Agent(_) | Step::Route(_))
            && (paused
                || (self.run_mode(&step, world.agents.conducts()) == StepMode::Headless
                    && !self.interrupted_in_terminal(&key)));
        if agent
            && self
                .asks
                .get(&ask)
                .is_some_and(|view| view.why == Some(Why::Exited))
        {
            self.carry_on(log, world, &key, ask)?;
        }
        Ok(true)
    }

    /// Where `step`'s run runs: a session's is a turn of the Conductor's
    /// terminal where there is one, whatever its step says.
    fn run_mode(&self, step: &Step, conducts: bool) -> StepMode {
        if self.session && conducts {
            StepMode::Interactive
        } else {
            agent::step_mode(step)
        }
    }

    /// What the Conductor is told as run `key`: the run's message. With none,
    /// a new turn gets what its phase starts from and any other carries on;
    /// a Rerun from start says that the files changed under the conversation.
    pub(crate) fn turn_message(
        &self,
        key: &RunKey,
        message: Option<String>,
        warn: &mut dyn FnMut(&str),
    ) -> String {
        let new = self.new_turns.get(key);
        let again = match new {
            Some(NewTurn::Rerun { .. }) if message.is_none() => {
                Some(format!("Do this again:\n\n{}", self.phase_message(warn)))
            }
            _ => None,
        };
        let text = match (message.or(again), new) {
            (Some(text), _) => text,
            (None, Some(_)) => self.phase_message(warn),
            (None, None) => CARRY_ON.to_string(),
        };
        if new == Some(&NewTurn::Rerun { from_start: true }) {
            format!("{PUT_BACK}\n\n{text}")
        } else {
            text
        }
    }

    /// What the current phase starts from: its Follow up text, else the
    /// handoff it began on, else the brief.
    fn phase_message(&self, warn: &mut dyn FnMut(&str)) -> String {
        if let Some(input) = &self.input {
            return input.clone();
        }
        let handoff = match &self.origin {
            Some(Origin::Handoff { run }) => self
                .handoffs
                .get(run)
                .and_then(Option::as_deref)
                .and_then(|path| self.handoff_text(path, warn)),
            _ => None,
        };
        match handoff {
            Some(handoff) => format!("Previous handoff:\n\n{handoff}"),
            None => self.brief_text(),
        }
    }

    /// The patch's brief; empty before it opens.
    pub(crate) fn brief_text(&self) -> String {
        self.brief
            .as_ref()
            .map(|brief| brief.as_str().to_string())
            .unwrap_or_default()
    }

    /// Whether a run ended in `session`, so `claude` has it to resume.
    pub(crate) fn ended_in(&self, session: &SessionId) -> bool {
        self.ended_in.contains(session.as_str())
    }

    /// The patch's autonomy, once it is open.
    pub(crate) fn autonomy(&self) -> Option<Autonomy> {
        self.autonomy
    }

    /// Whether its phase ended with nothing left to do.
    pub(crate) fn is_finished(&self) -> bool {
        self.state.status() == Some(PatchStatus::Finished)
    }

    /// How many times the patch became finished.
    pub(crate) fn finishes(&self) -> usize {
        self.finishes
    }

    /// Whether the current phase is a session.
    pub(crate) fn in_session(&self) -> bool {
        self.session
    }

    /// Whether a workflow phase is under way: started, and not finished.
    pub(crate) fn in_workflow(&self) -> bool {
        self.driver.is_some() && !self.session && !self.is_finished()
    }

    /// Whether the patch wants its Conductor, open or not.
    pub(crate) fn wants_conductor(&self) -> bool {
        Patch::wants(&self.state)
            .iter()
            .any(|want| matches!(want, PatchWant::Conductor { .. }))
    }

    /// Whether run `key` was interrupted since its latest terminal started.
    fn interrupted_in_terminal(&self, key: &RunKey) -> bool {
        self.transcripts
            .get(key)
            .is_some_and(|run| run.interrupted.is_some())
    }

    /// Answers the `exited` ask `ask` of run `key` with Continue, as Patchbay.
    /// A run with a session is told what happened; one without starts afresh
    /// on the message it would have had.
    fn carry_on(
        &mut self,
        log: &mut PatchLog,
        world: &mut World<'_>,
        key: &RunKey,
        ask: AskId,
    ) -> anyhow::Result<()> {
        let text = self
            .sessions
            .contains(key)
            .then(|| STOPPED_MESSAGE.to_string());
        let cmd = PatchCommand::Answer {
            ask,
            choice: None,
            text,
            action: Some(Action::Continue),
            review: None,
            next: world.ids.ask(),
            by: By::Patchbay,
            via: Via::Cli,
            now: world.clock.now(),
        };
        self.record(log, world, cmd)
    }

    fn ask(&self, want: &PatchWant) -> Option<AskView> {
        match want {
            PatchWant::Ask { ask } => self.asks.get(ask).cloned(),
            _ => None,
        }
    }

    /// Creates the worktree, or records why it couldn't be. True if the
    /// daemon was asked to stop meanwhile: it stops once that is recorded.
    fn make_workdir(&mut self, log: &mut PatchLog, world: &mut World<'_>) -> anyhow::Result<bool> {
        let branch = self.branch.clone().context("the patch has no branch")?;
        let plan = self.plan.clone().context("the patch has no workdir plan")?;
        world.ending.making_workdir();
        let made = if plan.reused {
            world.git.checkout_worktree(&plan.repo, &branch, &plan.path)
        } else {
            world.git.create_worktree(&plan.repo, &branch, &plan.path)
        };
        let stopped = world.ending.workdir_made();
        let now = world.clock.now();
        let cmd = match made {
            Ok(worktree) => PatchCommand::WorkdirReady {
                path: worktree.path,
                branch: worktree.branch,
                base: Some(worktree.base),
                now,
            },
            Err(error) => PatchCommand::EffectFailed {
                want: WantKind::Workdir,
                error: error.to_string(),
                ask: world.ids.ask(),
                now,
            },
        };
        self.record(log, world, cmd)?;
        Ok(stopped)
    }

    /// Puts the workdir back at `to` before run `key` starts (Rerun from
    /// start), keeping what it held as the run's `replaced` restore point. A
    /// run on the wrong tree would look fine and mean nothing, so a failed
    /// restore is the caller's to record, and its error says where what the
    /// workdir held is kept: a restore that failed partway may have changed
    /// some files. The ask around it names the run and the target.
    fn restore(&self, world: &World<'_>, key: &RunKey, to: &CommitSha) -> anyhow::Result<()> {
        let patch = self.patch.context("the patch has no id")?;
        let workdir = self.workdir.as_ref().context("the patch has no workdir")?;
        let save_as = RestorePointName {
            patch,
            run: key.clone(),
            at: RunBoundary::Replaced,
        };
        world
            .restore_points
            .open(workdir)
            .and_then(|points| points.restore(to, &save_as))
            .map_err(|error| {
                anyhow::anyhow!(
                    "{error}; what the workdir held before {key}'s first restore is kept in \
                     {save_as}"
                )
            })?;
        Ok(())
    }

    /// Runs run `key`'s step in a new terminal. `continuation` and `message` are the
    /// want's: only an agent or route run has a session to continue.
    fn run(
        &mut self,
        log: &mut PatchLog,
        world: &mut World<'_>,
        key: &RunKey,
        continuation: Option<Continuation>,
        message: Option<String>,
    ) -> anyhow::Result<RunEnd> {
        let _in_run = info_span!("run", key = %key).entered();
        world.run = None;
        let ended = match self.step(key)? {
            Step::Shell(step) => self.run_shell(log, world, key, &step),
            step @ (Step::Agent(_) | Step::Route(_)) => {
                self.run_agent(log, world, key, &step, continuation, message)
            }
            step => bail!("{key}: {} steps don't run yet", step.kind()),
        };
        // A run that ended in an error, or stopped before its process said
        // how it ended, ends its recording here.
        if ended.is_err() {
            world.end_recording_in_error();
        } else {
            world.end_recording();
        }
        ended
    }

    /// Runs shell step `step` of run `key` in a new terminal, between its
    /// restore points, and records how it ended with Patchbay's handoff; a
    /// step stopped with the daemon is recorded as nothing past `TerminalStarted`.
    fn run_shell(
        &mut self,
        log: &mut PatchLog,
        world: &mut World<'_>,
        key: &RunKey,
        step: &ShellStep,
    ) -> anyhow::Result<RunEnd> {
        let patch = self.patch.context("the patch has no id")?;
        let workdir = self.workdir.clone().context("the patch has no workdir")?;
        let seq = *self.seqs.get(key).context("the run was never spawned")?;
        let points = world.restore_points.open(&workdir);
        let point = |at| RestorePointName {
            patch,
            run: key.clone(),
            at,
        };

        let terminal = world.ids.terminal();
        let started = world.clock.now();
        let restore_point = take_restore_point(world, &points, &point(RunBoundary::Start));
        world.begin_recording(terminal, started);
        self.record(
            log,
            world,
            PatchCommand::TerminalStarted {
                key: key.clone(),
                terminal,
                restore_point,
                now: started,
            },
        )?;
        let recording = world.run.as_ref().map(|run| run.recording.clone());
        interrupt::refuse_late(world.live.as_deref_mut());
        let clock = world.clock;
        let events = &mut *world.events;
        let ids = &mut *world.ids;
        let live = &mut world.live;
        let mut failure = None;
        let done = world.shells.run(ShellRun {
            tick: &mut || {
                if failure.is_none()
                    && let Some(live) = live.as_mut()
                {
                    let ledger = Ledger {
                        carried: self,
                        log,
                        events: &mut *events,
                        clock,
                        ids: &mut *ids,
                    };
                    failure = live.terminals(ledger).err();
                }
            },
            command: &step.command,
            workdir: &workdir,
            shown: &mut |bytes| {
                if let Some(recording) = &recording {
                    recording.output(clock.now(), bytes);
                }
            },
        });
        if let Some(run) = &mut world.run {
            run.end = Some(done.end.clone());
        }
        if let Some(error) = failure {
            return Err(error);
        }
        if done.end == ShellEnd::Stopped {
            world.end_recording();
            return Ok(RunEnd::Stopped);
        }
        let finished = world.clock.now();
        if let ShellEnd::NotStarted(reason) | ShellEnd::Unread(reason) = &done.end {
            world.warn(&format!("{key}: {reason}"));
        }
        let restore_point = take_restore_point(world, &points, &point(RunBoundary::End));
        let outcome = match done.end {
            ShellEnd::Exit(0) => Outcome::Success,
            _ => Outcome::Fail,
        };
        let handoff = ShellHandoff {
            patch,
            key,
            step,
            outcome: &outcome,
            done: &done,
            started,
            finished,
        };
        let path = handoff_path(&workdir, seq, key);
        let handoff = write_handoff(&workdir, &path, &shell_handoff(&handoff))
            .map_err(|error| world.warn(&format!("handoff: {error:#}")))
            .ok();
        let ask = world.ids.ask();
        let now = world.clock.now();
        world.end_recording();
        self.record(
            log,
            world,
            PatchCommand::TerminalExited {
                reason: None,
                exit: None,
                key: key.clone(),
                terminal,
                outcome: Some(outcome),
                handoff,
                restore_point,
                ask,
                now,
            },
        )?;
        Ok(RunEnd::Ended)
    }

    /// The step run `key` carries out.
    fn step(&self, key: &RunKey) -> anyhow::Result<Step> {
        let workflow = self.workflow.as_ref().context("the patch has no phase")?;
        let id = &key.path.last().context("an empty run key")?.step;
        match workflow.workflow().step(id) {
            Some(step) => Ok(step.clone()),
            None => bail!("{key}: the workflow has no step `{id}`"),
        }
    }

    /// Folds one event into the decider's state and the daemon's view.
    fn apply(&mut self, event: &PatchEvent) {
        let finished = self.is_finished();
        self.state = Patch::evolve(std::mem::take(&mut self.state), event);
        if self.is_finished() && !finished {
            self.finishes += 1;
            self.phase_done = true;
        }
        if matches!(
            event,
            PatchEvent::PhaseStarted { .. }
                | PatchEvent::RunSpawned { .. }
                | PatchEvent::TerminalStarted { .. }
        ) {
            self.phase_done = false;
        }
        if let PatchEvent::ReviewRequested { key, scope, .. } = event {
            let stops = self.reviews.get(key).map_or(0, |(_, stops)| *stops);
            self.reviews.insert(key.clone(), (*scope, stops + 1));
        }
        match event {
            PatchEvent::PatchOpened {
                patch,
                brief,
                branch,
                workdir,
                autonomy,
                ..
            } => {
                self.patch = Some(*patch);
                self.brief = Some(brief.clone());
                self.autonomy = Some(*autonomy);
                self.branch = Some(branch.clone());
                let planned = |repo: &PathBuf, path: &PathBuf, reused| WorkdirPlan {
                    repo: repo.clone(),
                    path: path.clone(),
                    reused,
                };
                self.plan = match workdir {
                    WorkdirSpec::Worktree { repo, path } => Some(planned(repo, path, false)),
                    WorkdirSpec::ReusedBranch { repo, path } => Some(planned(repo, path, true)),
                    // `WorkdirSpec` is non-exhaustive.
                    _ => None,
                };
            }
            PatchEvent::PhaseStarted {
                phase,
                driver,
                input,
                origin,
                ..
            } => {
                self.phase = Some(*phase);
                if self.opening.is_none() {
                    self.opening = Some(Opening::of(driver));
                }
                self.input = input.clone();
                self.origin = Some(origin.clone());
                self.workflow = Some(driver.graph());
                self.session = matches!(driver, Driver::Session { .. });
                self.driver = Some(driver.clone());
            }
            PatchEvent::WorkdirReady { path, base, .. } => {
                self.workdir = Some(path.clone());
                self.base = base.clone();
            }
            PatchEvent::RunSpawned {
                key,
                seq,
                session,
                by,
                ..
            } => {
                self.seqs.insert(key.clone(), *seq);
                self.handoffs.insert(key.clone(), None);
                let new = match self.answered.take() {
                    // On a run with no session to go on in, Continue starts it.
                    Some(ActionTaken::Continue) if session.is_some() => None,
                    Some(ActionTaken::Rerun { from_start }) => Some(NewTurn::Rerun { from_start }),
                    _ => Some(NewTurn::Phase),
                };
                if let Some(new) = new.filter(|_| self.session) {
                    self.new_turns.insert(key.clone(), new);
                }
                if session.is_some() {
                    self.transcripts.entry(key.clone()).or_default().session = session.clone();
                    self.sessions.insert(key.clone());
                    let past_cap = matches!(by, SpawnedBy::Answer { ask: Some(ask) } if self.cap_asks.contains(ask));
                    if *by == SpawnedBy::Graph || past_cap {
                        self.sent_back.insert(key.clone());
                    }
                }
            }
            PatchEvent::SessionBound {
                of: SessionOf::Run(key),
                session,
                cwd,
                ..
            } => {
                self.sessions.insert(key.clone());
                let run = self.transcripts.entry(key.clone()).or_default();
                run.session = Some(session.clone());
                run.cwd = Some(cwd.clone());
            }
            PatchEvent::TerminalStarted {
                key, terminal, at, ..
            } => {
                self.live.insert(key.clone(), *terminal);
                self.new_turns.remove(key);
                let run = self.transcripts.entry(key.clone()).or_default();
                run.started = Some(*at);
                run.interrupted = None;
            }
            PatchEvent::Interrupted { key, at, .. } => {
                self.transcripts.entry(key.clone()).or_default().interrupted = Some(*at);
            }
            // A run continued with a message isn't live until it has it: a
            // terminal that ends first ends nothing of the run's.
            PatchEvent::RunContinued {
                key, text: Some(_), ..
            } => {
                self.live.remove(key);
            }
            PatchEvent::RunExited { key, .. } => {
                self.live.remove(key);
                self.paused.remove(key);
            }
            PatchEvent::PatchPaused { .. } => {
                self.paused.extend(self.live.keys().cloned());
            }
            PatchEvent::RunDone { key, handoff, .. } => {
                let session = self
                    .transcripts
                    .get(key)
                    .and_then(|run| run.session.clone());
                self.ended_in
                    .extend(session.map(|session| session.as_str().to_string()));
                self.live.remove(key);
                self.paused.remove(key);
                if let Some(handoff) = handoff {
                    self.handoffs
                        .insert(key.clone(), Some(handoff.path.clone()));
                    self.last_handoff = Some(handoff.clone());
                }
            }
            // A run under review holds its handoff until Approve, and the
            // review page reads it before then.
            PatchEvent::ReviewRequested {
                key,
                handoff: Some(handoff),
                ..
            } => {
                self.handoffs
                    .insert(key.clone(), Some(handoff.path.clone()));
            }
            PatchEvent::AskOpened {
                ask,
                kind,
                run,
                why,
                text,
                choices,
                at,
            } => {
                let view = AskView {
                    ask: *ask,
                    kind: *kind,
                    run: run.clone(),
                    why: why.clone(),
                    text: text.clone(),
                    choices: choices.clone(),
                    opened: *at,
                };
                if *why == Some(Why::Cap) {
                    self.cap_asks.insert(*ask);
                }
                self.asks.insert(*ask, view);
            }
            PatchEvent::Answered { action, .. } => {
                self.answered = action.clone();
            }
            _ => {}
        }
        // The core says when an ask closes: its answer, its run's end, a
        // pause or the patch's close.
        let state = &self.state;
        self.asks.retain(|ask, _| state.has_open_ask(*ask));
    }
}

/// How a run's step came to an end.
#[derive(Debug, PartialEq, Eq)]
enum RunEnd {
    /// It ended and the end is recorded.
    Ended,
    /// The daemon stopped it.
    Stopped,
}

/// The wants this loop makes true one at a time. The Conductor (D53) is kept
/// beside them, by [`LiveCommands::keep_conductor`].
fn beside_conductor(mut wants: Vec<PatchWant>) -> Vec<PatchWant> {
    wants.retain(|want| !matches!(want, PatchWant::Conductor { .. }));
    wants
}

/// The continuation and message of run `key`'s `Run` want, if the patch wants one.
fn run_want(wants: &[PatchWant], key: &RunKey) -> (Option<Continuation>, Option<String>) {
    wants
        .iter()
        .find_map(|want| match want {
            PatchWant::Run {
                key: wanted,
                continuation,
                message,
            } if wanted == key => Some((continuation.clone(), message.clone())),
            _ => None,
        })
        .unwrap_or((None, None))
}

/// Records the workdir as a restore point. A missing restore point costs the
/// run's diff, not the run, so it is only a warning.
fn take_restore_point(
    world: &mut World<'_>,
    points: &Result<Box<dyn RestorePoints>, GitError>,
    name: &RestorePointName,
) -> Option<CommitSha> {
    take_point(points, name, &mut |text| world.warn(text))
}

/// The restore point `name`, taken now; none, with a warning, if it can't be.
fn take_point(
    points: &Result<Box<dyn RestorePoints>, GitError>,
    name: &RestorePointName,
    warn: &mut dyn FnMut(&str),
) -> Option<CommitSha> {
    let taken = match points {
        Ok(points) => points.take(name).map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    };
    taken
        .map_err(|error| warn(&format!("restore point {name}: {error}")))
        .ok()
}

/// Copies the handoffs in `workdir` to `<patch dir>/handoffs`, so the log's refs to them keep
/// meaning something once the workdir is gone. Overwrites, as a repeat must; a workdir
/// without handoffs, or already gone, has nothing to copy.
fn keep_handoffs(workdir: &Path, patch_dir: &Path) -> anyhow::Result<()> {
    let patchbay = workdir.join(".patchbay");
    let handoffs = patchbay.join("handoffs");
    // A symlink in place of either folder could copy from outside the workdir.
    if !is_real_dir(&patchbay) || !is_real_dir(&handoffs) {
        return Ok(());
    }
    copy_files(&handoffs, &patch_dir.join("handoffs"))
}

/// Whether `path` is a folder, and not a symlink to one.
fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Copies the files under `from` to `to`, folders included. A step or an agent
/// can write anything there, so a symlink or other special file is skipped:
/// it isn't a handoff, and following it could copy from outside the workdir.
fn copy_files(from: &Path, to: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(to).with_context(|| format!("couldn't create {}", to.display()))?;
    let entries =
        fs::read_dir(from).with_context(|| format!("couldn't read {}", from.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("couldn't read {}", from.display()))?;
        let source = entry.path();
        let kind = entry
            .file_type()
            .with_context(|| format!("couldn't read {}", source.display()))?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_files(&source, &target)?;
        } else if kind.is_file() {
            fs::copy(&source, &target)
                .with_context(|| format!("couldn't copy {}", source.display()))?;
        }
    }
    Ok(())
}

/// The first part of `path` under `workdir` that is a symlink, if any. The walk
/// stops at a part that doesn't exist yet, and never looks at `workdir` itself:
/// Patchbay chose it (D24), and a temp dir may sit behind a link.
fn symlink_under(workdir: &Path, path: &Path) -> Option<PathBuf> {
    let below = path.strip_prefix(workdir).ok()?;
    let mut at = workdir.to_path_buf();
    for part in below.components() {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_symlink() => return Some(at),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
    None
}

/// `path` as the warnings name it: relative to `workdir`, never a link's target.
fn within(workdir: &Path, path: &Path) -> String {
    path.strip_prefix(workdir)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Makes the folders down to `dir` that don't exist yet, one at a time, so a link
/// that appears meanwhile is refused instead of followed.
fn create_real_dirs(workdir: &Path, dir: &Path) -> anyhow::Result<()> {
    let below = dir.strip_prefix(workdir).unwrap_or(dir);
    let mut at = workdir.to_path_buf();
    for part in below.components() {
        at.push(part);
        if let Err(error) = fs::create_dir(&at)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            bail!("couldn't create {}: {error}", within(workdir, &at));
        }
        if symlink_under(workdir, &at).is_some() {
            bail!("{} is a symlink", within(workdir, &at));
        }
    }
    Ok(())
}

/// Writes a handoff Patchbay made into `workdir` and returns its place in the
/// log. A workdir that is gone isn't made again just to hold it. The folders on
/// the way are never followed if they are links; a link at the file's own name
/// is replaced, since the file is written aside and renamed over it.
fn write_handoff(workdir: &Path, path: &Path, text: &str) -> anyhow::Result<HandoffRef> {
    if !workdir.is_dir() {
        bail!("the workdir {} is gone", workdir.display());
    }
    if let Some(dir) = path.parent() {
        if let Some(link) = symlink_under(workdir, dir) {
            bail!("{} is a symlink", within(workdir, &link));
        }
        create_real_dirs(workdir, dir)?;
    }
    let temp = temp_beside(path);
    let written = write_new(&temp, text.as_bytes()).and_then(|()| fs::rename(&temp, path));
    if let Err(error) = written {
        // Best effort: the write already failed, and that is the error to report.
        let _ = fs::remove_file(&temp);
        bail!("couldn't write {}: {error}", within(workdir, path));
    }
    let sha: String = Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(HandoffRef {
        path: path.to_path_buf(),
        sha: HandoffSha::new(sha),
    })
}

/// Writes `bytes` to a file that didn't exist before: whatever sits at `temp`
/// (a leftover, or a link a repo committed there) is removed first, never
/// followed, and `create_new` refuses anything that appears in between.
fn write_new(temp: &Path, bytes: &[u8]) -> io::Result<()> {
    match fs::remove_file(temp) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temp)?
        .write_all(bytes)
}

/// `.<name>.tmp-<pid>` beside `path`: the rename stays on one filesystem, and the
/// dot keeps it from passing for a handoff.
fn temp_beside(path: &Path) -> PathBuf {
    let mut name = OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".tmp-{}", std::process::id()));
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_ask_carries_when_it_opened() {
        let at = jiff::Timestamp::from_second(1_800_000_000).expect("time");
        let mut carried = CarriedPatch {
            patch: Some(PatchId::from_uuid(uuid::Uuid::from_u128(7))),
            workflow: Some(
                Driver::Session {
                    harness: pb_core::HarnessId::ClaudeCode,
                    model: None,
                    effort: None,
                }
                .graph(),
            ),
            ..CarriedPatch::default()
        };
        carried.apply(&PatchEvent::AskOpened {
            ask: AskId::from_uuid(uuid::Uuid::from_u128(1)),
            kind: pb_core::AskKind::Next,
            run: None,
            why: None,
            text: "what next?".to_string(),
            choices: Vec::new(),
            at,
        });

        let listed = carried.open_asks();

        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].opened, at);
    }

    /// A review of `p1/impl#1` asked and opened, as the events came in a
    /// stop's order: `ReviewRequested` first, then the ask the first time.
    fn reviewing(scope: pb_core::ReviewScope) -> CarriedPatch {
        let mut carried = CarriedPatch {
            patch: Some(PatchId::from_uuid(uuid::Uuid::from_u128(7))),
            workflow: Some(
                Driver::Session {
                    harness: pb_core::HarnessId::ClaudeCode,
                    model: None,
                    effort: None,
                }
                .graph(),
            ),
            ..CarriedPatch::default()
        };
        carried.apply(&review_requested(scope, 10));
        carried.apply(&PatchEvent::AskOpened {
            ask: AskId::from_uuid(uuid::Uuid::from_u128(1)),
            kind: pb_core::AskKind::Review,
            run: Some("p1/impl#1".parse().expect("a run key")),
            why: None,
            text: "review `p1/impl#1`".to_string(),
            choices: Vec::new(),
            at: Timestamp::from_second(1_800_000_010).expect("time"),
        });
        carried
    }

    fn review_requested(scope: pb_core::ReviewScope, second: i64) -> PatchEvent {
        PatchEvent::ReviewRequested {
            key: "p1/impl#1".parse().expect("a run key"),
            outcome: pb_core::Outcome::Success,
            handoff: None,
            restore_point: None,
            scope,
            at: Timestamp::from_second(1_800_000_000 + second).expect("time"),
        }
    }

    #[test]
    fn a_phase_review_ask_carries_its_scope() {
        let phase = reviewing(pb_core::ReviewScope::Phase).open_asks();
        let run = reviewing(pb_core::ReviewScope::Run).open_asks();

        assert_eq!(phase[0].scope, Some(pb_core::ReviewScope::Phase));
        assert_eq!(run[0].scope, Some(pb_core::ReviewScope::Run));
    }

    #[test]
    fn a_refreshed_review_ask_tells_the_app() {
        let mut carried = reviewing(pb_core::ReviewScope::Phase);
        let before = carried.open_asks();

        // The agent stopped again: the same ask stays, no new one opens.
        carried.apply(&review_requested(pb_core::ReviewScope::Phase, 20));
        let after = carried.open_asks();

        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, before[0].id);
        assert_ne!(after[0], before[0], "the app is sent something new");
        assert!(after[0].revision > before[0].revision);
    }

    #[test]
    fn an_answer_with_no_ask_closes_no_ask() {
        let ask = AskId::from_uuid(uuid::Uuid::from_u128(1));
        let at = jiff::Timestamp::from_second(1_800_000_000).expect("time");
        let opened = PatchEvent::AskOpened {
            ask,
            kind: pb_core::AskKind::Next,
            run: None,
            why: None,
            text: "what next?".to_string(),
            choices: Vec::new(),
            at,
        };
        let answered = |ask| PatchEvent::Answered {
            ask,
            choice: None,
            text: None,
            action: None,
            review: None,
            by: pb_core::By::Person,
            via: pb_core::Via::App,
            at,
        };
        let mut carried = CarriedPatch::default();
        carried.apply(&opened);

        carried.apply(&answered(None));
        assert!(carried.asks.contains_key(&ask));

        carried.apply(&answered(Some(ask)));
        assert!(carried.asks.is_empty());
    }

    /// Whether run `work` counts as interrupted in its terminal after a
    /// terminal started (`s`) or an interrupt was recorded (`i`), in order,
    /// each at its second.
    fn interrupted_after(events: &[(char, i64)]) -> bool {
        let key: RunKey = "p1/work#1".parse().expect("a run key");
        let mut carried = CarriedPatch::default();
        for (what, second) in events {
            let at = Timestamp::from_second(1_800_000_000 + second).expect("time");
            carried.apply(&match what {
                's' => PatchEvent::TerminalStarted {
                    key: key.clone(),
                    terminal: TerminalId::from_uuid(uuid::Uuid::from_u128(1)),
                    restore_point: None,
                    at,
                },
                _ => PatchEvent::Interrupted {
                    key: key.clone(),
                    by: By::Person,
                    at,
                },
            });
        }
        carried.interrupted_in_terminal(&key)
    }

    #[test]
    fn an_interrupt_counts_for_the_terminal_it_was_recorded_in() {
        assert!(!interrupted_after(&[('s', 0)]));
        assert!(interrupted_after(&[('s', 0), ('i', 1)]));
        assert!(!interrupted_after(&[('s', 0), ('i', 1), ('s', 2)]));
        assert!(interrupted_after(&[('s', 0), ('i', 1), ('s', 2), ('i', 3)]));
    }

    #[test]
    fn an_interrupt_is_told_from_a_terminals_start_by_the_logs_order_not_the_clock() {
        // The same instant.
        assert!(interrupted_after(&[('s', 0), ('i', 0)]));
        assert!(!interrupted_after(&[('s', 0), ('i', 0), ('s', 0)]));
        // The clock was set back in between.
        assert!(interrupted_after(&[('s', 9), ('i', 1)]));
        assert!(!interrupted_after(&[('s', 0), ('i', 9), ('s', 1)]));
    }

    #[test]
    fn handoff_is_not_written_through_a_link_at_its_temp_name() {
        let dir = tempfile::tempdir().expect("temp dir");
        let workdir = dir.path().join("work");
        let path = workdir.join(".patchbay/handoffs/01-test-r1.md");
        fs::create_dir_all(path.parent().expect("folder")).expect("folder");
        let target = dir.path().join("target.md");
        fs::write(&target, "untouched").expect("target");
        std::os::unix::fs::symlink(&target, temp_beside(&path)).expect("link");

        let written = write_handoff(&workdir, &path, "Found the bug.\n").expect("written");

        assert_eq!(fs::read_to_string(&target).expect("target"), "untouched");
        assert_eq!(
            fs::read_to_string(&written.path).expect("handoff"),
            "Found the bug.\n"
        );
        assert!(
            fs::symlink_metadata(temp_beside(&path)).is_err(),
            "temp left behind"
        );
    }

    #[test]
    fn qa_stale_temp_file_from_a_crash_does_not_block_the_handoff() {
        let dir = tempfile::tempdir().expect("temp dir");
        let workdir = dir.path().join("work");
        let path = workdir.join(".patchbay/handoffs/01-test-r1.md");
        fs::create_dir_all(path.parent().expect("folder")).expect("folder");
        fs::write(
            temp_beside(&path),
            "stale leftover, longer than the handoff ".repeat(10),
        )
        .expect("leftover");

        let written = write_handoff(&workdir, &path, "Found the bug.\n").expect("written");

        assert_eq!(
            fs::read_to_string(&written.path).expect("handoff"),
            "Found the bug.\n"
        );
        assert!(fs::symlink_metadata(temp_beside(&path)).is_err());
    }

    #[test]
    fn qa_folder_at_the_temp_name_is_an_error_and_leaves_no_handoff() {
        let dir = tempfile::tempdir().expect("temp dir");
        let workdir = dir.path().join("work");
        let path = workdir.join(".patchbay/handoffs/01-test-r1.md");
        fs::create_dir_all(temp_beside(&path)).expect("folder at temp");

        assert!(write_handoff(&workdir, &path, "Found the bug.\n").is_err());
        assert!(
            fs::symlink_metadata(&path).is_err(),
            "handoff written anyway"
        );
        assert!(
            temp_beside(&path).is_dir(),
            "the folder is not Patchbay's to remove"
        );
    }

    #[test]
    fn a_run_whose_end_isnt_known_still_ends_its_recording() {
        let dir = tempfile::tempdir().expect("temp dir");
        let data = dir.path();
        let (clock, mut ids) = (crate::world::SystemClock, crate::world::RandomIds);
        let ending = Ending::new();
        let environment = crate::login_env::StepEnvironment::fixed(Vec::new());
        let recordings = Recordings::new(data);
        let mut world = World {
            clock: &clock,
            ids: &mut ids,
            git: &pb_git::GitCli,
            restore_points: &crate::world::RepoRestorePoints::of_patch(
                data,
                pb_core::PatchId::from_uuid(uuid::Uuid::new_v4()),
            ),
            ending: &ending,
            shells: &mut crate::shell::ForegroundShell::new(&environment, &ending),
            agents: &mut crate::headless::ForegroundClaude::new(&environment, &ending),
            claude: Path::new("claude"),
            events: &mut Quiet,
            recordings: &recordings,
            run: None,
            live: None,
            data,
            home: None,
        };
        let terminal = TerminalId::from_uuid(uuid::Uuid::new_v4());
        world.begin_recording(terminal, clock.now());

        // As `run` does after a run that ended in an error, before its process did.
        world.end_recording_in_error();

        let followed = recordings.follow(terminal, 0).expect("recorded");
        assert!(followed.live.is_none(), "still open");
        let last = followed.missed.last().expect("a frame");
        let Some(pb_proto::FrameKind::Done(summary)) = &last.kind else {
            panic!("not a done frame: {last:?}");
        };
        assert_eq!(summary.ended, Some(pb_proto::RunEnded::Error));
    }
}
