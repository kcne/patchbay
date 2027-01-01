//! A patch's actor: one blocking thread that owns the patch's log and
//! `CarriedPatch`, carries it, and tells the registry what happened.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::mem;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use jiff::Timestamp;
use pb_core::{
    Action, AskKind, By, Cleanup, CloseReason, Decider, Driver, Patch, PatchCommand, PatchError,
    PatchEvent, PatchId, PatchState, PatchStatus, Resolution, RunKey, Via,
};
use pb_git::GitCli;
use pb_harness::claude_code::claude_program;
use pb_proto::{AnswerAction, AskAnswer, PatchClose, PatchSummary, RpcError, code};
use pb_pty::TerminalHost;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinError, JoinHandle};
use tracing::{error, info_span, warn};

use super::asks::{self, Answer, AnswerReply, Proceeding};
use super::registry::Inbox;
use super::rows;
use super::shell_tabs::{ShellTabs, TabCommand};
use super::tokens::InboxTokens;
use crate::answer_command::{self, deletes};
use crate::carry::Queue as NoteQueue;
use crate::carry::{
    Carried, CarriedPatch, EventSink, Ledger, LiveAnswer, LiveCommands, LiveInterrupt, Refused,
    World, run_not_live,
};
use crate::headless::ForegroundClaude;
use crate::hooks::Hooks;
use crate::log::PatchLog;
use crate::login_env::StepEnvironment;
use crate::notify::{Notify, ask_line};
use crate::recording::Recordings;
use crate::shell::ForegroundShell;
use crate::skills::user_home;
use crate::stop::{Ending, Endings};
use crate::terminal_claude::{
    ClaudeRuns, Conductor, ConductorTools, Escapes, TerminalClaude, Typed, close_conductor,
};
use crate::workflow_file::warnings;
use crate::world::{RandomIds, RepoRestorePoints, SystemClock};

/// What every actor is given.
#[derive(Clone)]
pub(super) struct Actors {
    pub(super) data: PathBuf,
    pub(super) inbox: mpsc::UnboundedSender<Inbox>,
    /// True once a signal asked the daemon to stop.
    pub(super) signalled: watch::Receiver<bool>,
    pub(super) endings: Endings,
    pub(super) handle: Handle,
    /// The recordings of every patch's terminals.
    pub(super) recordings: Recordings,
    /// The terminals of every patch's interactive runs.
    pub(super) terminals: Arc<dyn TerminalHost>,
    /// The Escs sent to them.
    pub(super) escapes: Escapes,
    /// Which of them a person typed into.
    pub(super) typed: Typed,
    /// Tells a person an ask opened.
    pub(super) notify: Arc<dyn Notify>,
}

/// How often notes that wait for the Conductor are tried again.
const NOTES_AGAIN: Duration = Duration::from_millis(250);

/// How often a landed check held back by a turn of the Conductor's looks
/// whether that turn is over.
const CHECK_LANDED_AGAIN: Duration = Duration::from_secs(1);

/// What a client asks of a patch's actor.
pub(super) enum Command {
    /// Record the pause, answer with the patch's row, and end.
    Pause(By, Reply),
    /// Record the resume, if the patch is paused, answer, and carry on.
    Resume(By, Reply),
    /// Record the answer, and a resume if the patch is paused, answer, and
    /// carry on.
    Answer(Answer, AnswerReply),
    /// Close the patch: the answer to its open `next` ask, else a close with
    /// no ask. Answer with the patch's row and end; another actor carries a
    /// deleted patch's cleanup, or a refused close's patch.
    Close(PatchClose, (By, Via), Reply),
    /// Interrupt the live run: the carry takes it while the run is live, and
    /// refuses one that came too late for it before the next run starts.
    Interrupt(LiveInterrupt),
    /// Record the reopen, answer, and wait on the `next` ask it opens.
    Reopen(By, Reply),
    /// Record the next message of a finished phase, answer, and carry on.
    Proceed(Proceeding, Reply),
    /// Record the patch title and answer, a live run or not.
    Rename(Rename),
    /// Open or close one of the patch's own terminals.
    Terminal(TabCommand),
    /// Keep a child patch's note for the Conductor.
    Note(String),
    /// The Conductor's hook or exit arrived, which the actor doesn't wait on
    /// the channel for.
    Wake,
    /// Check whether the patch landed, once its Conductor is idle.
    CheckLanded,
    /// The daemon is stopping: end, as a signal ends a run.
    Stop,
}

/// A client's `patch.rename` of this actor's patch.
pub(super) struct Rename {
    pub(super) title: String,
    pub(super) by: By,
    pub(super) reply: Reply,
}

impl Rename {
    fn command(&self, now: Timestamp) -> PatchCommand {
        PatchCommand::Rename {
            title: self.title.clone(),
            by: self.by,
            now,
        }
    }
}

/// The commands waiting for a patch's actor: those the receiver holds, and
/// those taken off it but not done yet.
struct Queue<'a> {
    commands: &'a mut mpsc::UnboundedReceiver<Command>,
    asked: Vec<Command>,
    notes: NoteQueue,
}

impl Queue<'_> {
    /// Holds `command` until it is done. A child's note is kept at once: a
    /// long step mustn't delay it, nor a carry that fails lose it.
    fn hold(&mut self, command: Command) {
        match command {
            Command::Note(note) => self.notes.add([note]),
            other => self.asked.push(other),
        }
    }

    /// Everything asked so far, in order.
    fn take(&mut self) -> Vec<Command> {
        while let Ok(command) = self.commands.try_recv() {
            self.hold(command);
        }
        mem::take(&mut self.asked)
    }

    #[cfg(test)]
    fn wait(&mut self, handle: &Handle) -> bool {
        self.wait_at_most(handle, None)
    }

    /// Waits until something is asked, no longer than `at_most` if given;
    /// false once no client can ask. A command the live run took off the
    /// channel but did not own is answered first: waiting on the channel would
    /// leave its client hanging. The daemon's stop is a command too.
    fn wait_at_most(&mut self, handle: &Handle, at_most: Option<Duration>) -> bool {
        if !self.asked.is_empty() {
            return true;
        }
        let command = handle.block_on(async {
            match at_most {
                Some(at_most) => tokio::time::timeout(at_most, self.commands.recv()).await,
                None => Ok(self.commands.recv().await),
            }
        });
        match command {
            Ok(Some(command)) => {
                self.hold(command);
                true
            }
            Ok(None) => false,
            // Nothing was asked in that time.
            Err(_) => true,
        }
    }

    /// What was taken off the receiver but not done yet; what comes after
    /// stays on it for the next take.
    fn held(&mut self) -> Vec<Command> {
        mem::take(&mut self.asked)
    }

    /// Takes no more commands; what raced the end, in order.
    fn close(&mut self) -> Vec<Command> {
        self.commands.close();
        self.take()
    }
}

/// What the carry sees of the queue while a run is live (#219): only the
/// answers, one at a time, never a command it does not own.
struct Live<'a, 'c> {
    tabs: &'a ShellTabs<'a>,
    conductor: &'a RefCell<Conductor<'c>>,
    queue: &'a RefCell<Queue<'a>>,
    patch: PatchId,
    inbox: &'a mpsc::UnboundedSender<Inbox>,
}

impl LiveCommands for Live<'_, '_> {
    fn answers(
        &mut self,
        record: &mut dyn FnMut(
            LiveAnswer,
        ) -> anyhow::Result<Result<Vec<pb_proto::AskView>, Refused>>,
    ) -> anyhow::Result<()> {
        let waiting = self.queue.borrow_mut().take();
        let mut kept = Vec::new();
        let mut commands = waiting.into_iter();
        while let Some(command) = commands.next() {
            let Command::Answer(answer, reply) = command else {
                kept.push(command);
                continue;
            };
            let params = answer.params;
            let review = match params.review.map(asks::review).transpose() {
                Ok(review) => review,
                Err(error) => {
                    let _ = reply.send(Err(error));
                    continue;
                }
            };
            let recorded = record(LiveAnswer {
                ask: params.ask,
                acts: params.action.is_some(),
                review,
                choice: params.choice,
                text: params.text,
                by: answer.by,
                via: answer.via,
            });
            match recorded {
                Ok(Ok(open)) => {
                    // Before the reply: the next answer to the ask finds it closed.
                    self.asks_changed(open);
                    let _ = reply.send(Ok(()));
                }
                Ok(Err(Refused::Closed(ask))) => {
                    let _ = reply.send(Err(asks::ask_closed(ask)));
                }
                Ok(Err(Refused::Because(why))) => {
                    let _ = reply.send(Err(asks::refused(why)));
                }
                Err(error) => {
                    let _ = reply.send(Err(failed(&format!("{error:#}"))));
                    kept.extend(commands);
                    self.queue.borrow_mut().asked = kept;
                    return Err(error);
                }
            }
        }
        self.queue.borrow_mut().asked = kept;
        Ok(())
    }

    fn interrupts(&mut self) -> Vec<LiveInterrupt> {
        let mut taken = Vec::new();
        let mut queue = self.queue.borrow_mut();
        for command in queue.take() {
            match command {
                Command::Interrupt(interrupt) => taken.push(interrupt),
                other => queue.asked.push(other),
            }
        }
        taken
    }

    fn asks_changed(&mut self, asks: Vec<pb_proto::AskView>) {
        let _ = self.inbox.send(Inbox::Asks(self.patch, asks));
    }

    fn terminals(&mut self, mut ledger: Ledger<'_>) -> anyhow::Result<()> {
        let waiting = self.queue.borrow_mut().take();
        let mut kept = Vec::new();
        let mut commands = waiting.into_iter();
        let mut done = Ok(());
        for command in commands.by_ref() {
            match command {
                Command::Terminal(command) => done = self.tabs.handle(&mut ledger, command),
                // A title touches no run, so a live one never makes it wait:
                // the Conductor gives it during its first turn.
                Command::Rename(rename) => done = rename_live(self.patch, &mut ledger, rename),
                other => kept.push(other),
            }
            if done.is_err() {
                break;
            }
        }
        kept.extend(commands);
        self.queue.borrow_mut().asked = kept;
        done?;
        // Borrowed while a turn of the Conductor is the live run: the turn
        // hears it then.
        if let Ok(mut conductor) = self.conductor.try_borrow_mut()
            && conductor.serve_beside(&mut ledger)
        {
            self.asks_changed(ledger.carried.open_asks());
        }
        Ok(())
    }

    fn keep_conductor(&mut self, mut ledger: Ledger<'_>) -> anyhow::Result<bool> {
        let changed = self.conductor.borrow_mut().keep(&mut ledger)?;
        if changed {
            self.asks_changed(ledger.carried.open_asks());
        }
        Ok(changed)
    }
}

/// Records `rename` beside a live run and answers it with the patch's row.
fn rename_live(patch: PatchId, ledger: &mut Ledger<'_>, rename: Rename) -> anyhow::Result<()> {
    let cmd = rename.command(ledger.clock.now());
    let answered = match ledger.record(cmd) {
        Ok(Ok(())) => row(patch, ledger.carried),
        Ok(Err(refused)) => {
            let _ = rename.reply.send(Err(asks::refused(refused.to_string())));
            return Ok(());
        }
        Err(error) => Err(error),
    };
    match answered {
        Ok(summary) => {
            let _ = rename.reply.send(Ok(summary));
            Ok(())
        }
        Err(error) => {
            let _ = rename.reply.send(Err(failed(&format!("{error:#}"))));
            Err(error)
        }
    }
}

/// Where an actor answers a client.
pub(super) type Reply = oneshot::Sender<Result<PatchSummary, RpcError>>;

/// Carries `patch` until it closes, waits on an ask, is paused, or the daemon
/// stops. A carry that fails makes this patch stuck and nothing else. Gives
/// back the log, still locked, when the patch is left for another actor. An
/// actor started `for_terminals` only opens and closes the patch's terminals.
pub(super) fn run(
    patch: PatchId,
    tools: &Actors,
    ending: Ending,
    mut commands: mpsc::UnboundedReceiver<Command>,
    wake: mpsc::WeakUnboundedSender<Command>,
    (log, for_terminals): (Option<PatchLog>, bool),
) -> Option<PatchLog> {
    let registered = Registered::new(&tools.endings, ending);
    let ending = &registered.ending;
    // A signal before the registration found nobody to end.
    if *tools.signalled.borrow() {
        ending.end();
    }
    // The span ends before `stuck`, which opens its own.
    let carried = info_span!("patch", id = %patch).in_scope(|| {
        carry(
            patch,
            ending,
            (&mut commands, wake),
            tools,
            (log, for_terminals),
        )
    });
    match carried {
        Ok(log) => log,
        Err(error) => {
            let error = format!("{error:#}");
            // Nobody else answers what was asked of an actor that couldn't start.
            let mut left = Queue {
                commands: &mut commands,
                asked: Vec::new(),
                notes: NoteQueue::of_patch(&tools.data, patch),
            };
            for command in left.close() {
                fail(command, &error);
            }
            stuck(patch, error, &tools.inbox);
            None
        }
    }
}

/// Answers `command` with why it can't be done.
fn fail(command: Command, error: &str) {
    match command {
        Command::Pause(_, reply)
        | Command::Resume(_, reply)
        | Command::Reopen(_, reply)
        | Command::Proceed(_, reply) => {
            let _ = reply.send(Err(failed(error)));
        }
        Command::Rename(rename) => {
            let _ = rename.reply.send(Err(failed(error)));
        }
        Command::Answer(_, reply) => {
            let _ = reply.send(Err(failed(error)));
        }
        Command::Close(_, _, reply) => {
            let _ = reply.send(Err(failed(error)));
        }
        Command::Interrupt(interrupt) => {
            let _ = interrupt.reply.send(Err(failed(error)));
        }
        Command::Terminal(command) => command.refuse(failed(error)),
        // The queue kept a note as it took it.
        Command::Note(_) | Command::Wake | Command::CheckLanded | Command::Stop => {}
    }
}

fn failed(error: &str) -> RpcError {
    RpcError {
        code: code::INTERNAL_ERROR,
        message: error.to_string(),
        data: None,
    }
}

/// An actor's `Ending`, registered with the signal listener until the actor
/// ends, however it ends.
struct Registered<'a> {
    endings: &'a Endings,
    ending: Ending,
}

impl<'a> Registered<'a> {
    fn new(endings: &'a Endings, ending: Ending) -> Self {
        endings.register(&ending);
        Self { endings, ending }
    }
}

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        self.endings.unregister(&self.ending);
    }
}

/// Waits for `patch`'s actor to end. An actor that panicked leaves its
/// patch stuck, never the daemon's exit code.
pub(super) async fn outlive(
    patch: PatchId,
    actor: JoinHandle<Option<PatchLog>>,
    inbox: mpsc::UnboundedSender<Inbox>,
) {
    let log = actor.await.unwrap_or_else(|error| {
        stuck(
            patch,
            format!("the carry panicked: {}", panic_text(error)),
            &inbox,
        );
        None
    });
    // A log handed back is still locked; any other is unlocked now, so the
    // registry may start another actor for the patch either way.
    let _ = inbox.send(Inbox::Ended(patch, log));
}

fn panic_text(error: JoinError) -> String {
    match error.try_into_panic() {
        Ok(panic) => panic
            .downcast_ref::<&str>()
            .map(|text| text.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_default(),
        Err(error) => error.to_string(),
    }
}

/// Lists `patch` stuck and says why in the log.
pub(super) fn stuck(patch: PatchId, error: String, inbox: &mpsc::UnboundedSender<Inbox>) {
    info_span!("patch", id = %patch).in_scope(|| error!("patch {patch} is stuck: {error}"));
    let _ = inbox.send(Inbox::Stuck(patch, error));
}

fn carry(
    patch: PatchId,
    ending: &Ending,
    (commands, wake): (
        &mut mpsc::UnboundedReceiver<Command>,
        mpsc::WeakUnboundedSender<Command>,
    ),
    tools: &Actors,
    (opened, for_terminals): (Option<PatchLog>, bool),
) -> anyhow::Result<Option<PatchLog>> {
    // A log handed over is still locked from its opening (#259).
    let mut log = match opened {
        Some(log) => log,
        None => PatchLog::open_locked(&tools.data, patch)?,
    };
    let mut carried = CarriedPatch::fold(&log)?;
    let git = GitCli;
    let clock = SystemClock;
    let mut ids = RandomIds;
    let restore_points = RepoRestorePoints::of_patch(&tools.data, patch);
    let environment = StepEnvironment::new(ending);
    let named = || claude_program(std::env::var_os("PATCHBAY_CLAUDE").as_deref());
    // Every carried patch starts `claude`: its Conductor, if nothing else.
    let program = if !for_terminals {
        ForegroundClaude::new(&environment, ending)
            .find()
            .unwrap_or_else(|_| named())
    } else {
        named()
    };
    let home = user_home();
    // Every run is given a token and the socket its hooks reach the daemon on.
    let hooks = || Hooks {
        socket: tools.data.join("patchbayd.sock"),
        tokens: Box::new(InboxTokens(tools.inbox.clone())),
    };
    let mut events = Reporting::of(
        patch,
        &carried,
        tools.inbox.clone(),
        tools.notify.clone(),
        tools.terminals.clone(),
    );
    // The commands clients send; the carry takes the live run's answers.
    let queue = RefCell::new(Queue {
        commands,
        asked: Vec::new(),
        notes: NoteQueue::beside(log.path()),
    });
    let tabs = ShellTabs {
        patch,
        environment: &environment,
        tools,
    };
    let inbox = tools.inbox.clone();
    let conductor = RefCell::new(Conductor::new(ConductorTools {
        patch,
        host: &*tools.terminals,
        handle: tools.handle.clone(),
        environment: &environment,
        ending: ending.clone(),
        hooks: hooks(),
        home: home.clone(),
        claude: program.clone(),
        data: tools.data.clone(),
        recordings: tools.recordings.clone(),
        escapes: tools.escapes.clone(),
        wake: Arc::new(move || {
            if let Some(commands) = wake.upgrade() {
                let _ = commands.send(Command::Wake);
            }
        }),
        stuck: Box::new(move |error| {
            let _ = inbox.send(Inbox::ConductorStuck(patch, error));
        }),
    }));
    let mut live = Live {
        tabs: &tabs,
        conductor: &conductor,
        queue: &queue,
        patch,
        inbox: &tools.inbox,
    };
    let mut world = World {
        clock: &clock,
        ids: &mut ids,
        git: &git,
        restore_points: &restore_points,
        ending,
        shells: &mut ForegroundShell::new(&environment, ending),
        agents: &mut ClaudeRuns {
            headless: ForegroundClaude::new(&environment, ending).with_hooks(hooks()),
            terminal: TerminalClaude::new(
                &*tools.terminals,
                tools.handle.clone(),
                &environment,
                ending,
                hooks(),
            )
            .with_home(home.clone())
            .with_typed(tools.typed.clone()),
            conductor: Some(&conductor),
        },
        claude: &program,
        events: &mut events,
        recordings: &tools.recordings,
        run: None,
        live: Some(&mut live),
        data: &tools.data,
        home: home.as_deref(),
    };
    tabs.close_lost(&mut Ledger {
        carried: &mut carried,
        log: &mut log,
        events: &mut *world.events,
        clock: world.clock,
        ids: &mut *world.ids,
    })?;
    let mut handed_over = false;
    // A patch closed on a landed branch before a stop cut its cleanup short is
    // forgotten once this actor finishes that cleanup, as if it had never stopped (D11).
    let mut landed = carried.state().status() == Some(PatchStatus::Closed)
        && closed_as_landed(&log).unwrap_or(false);
    // Checked as the actor starts, when the phase finishes and when asked: it
    // runs git, so never at each of the Conductor's hooks.
    let mut check_landed = true;
    let mut finishes = carried.finishes();
    loop {
        serve_terminals(&mut world, &mut carried, &mut log)?;
        // An actor started only for the patch's terminals carries nothing on:
        // a stuck step must not run again because a shell was opened. Known
        // from why it started, never from what happens to be queued (a tab
        // opened just after a start must not keep the patch from its run).
        if for_terminals {
            break;
        }
        // What was asked while the last carry ran, or before this actor
        // began. Held, not taken again: a terminal command that came after
        // `serve_terminals` waits on the receiver for the next one.
        let asked = queue.borrow_mut().held();
        check_landed |= asked
            .iter()
            .any(|command| matches!(command, Command::CheckLanded));
        let next = answer(
            patch,
            &mut carried,
            &mut log,
            &mut world,
            &tools.inbox,
            asked,
        )?;
        match next {
            Next::Carry => {}
            Next::End => break,
            Next::HandOver => {
                handed_over = true;
                break;
            }
        }
        let carry = carried.carry(&mut log, &mut world)?;
        report_asks(patch, &carried, &tools.inbox);
        check_landed |= carried.finishes() > finishes;
        finishes = carried.finishes();
        // Closing deletes the workdir, which a turn under way may be using.
        let check_now = check_landed && !conductor.borrow_mut().busy();
        // Notes wait for the Conductor to be free and its wake hook to have waited
        // long enough, which no hook tells of.
        let notes_again = conductor.borrow().notes_pending().then_some(NOTES_AGAIN);
        match carry {
            Carried::Waits(asks) if !asks.is_empty() => {
                if !queue.borrow_mut().wait_at_most(&tools.handle, notes_again) {
                    break;
                }
            }
            Carried::Waits(_)
                if check_now
                    && mem::take(&mut check_landed)
                    && close_if_landed(&mut carried, &mut log, &mut world)? =>
            {
                landed = true;
            }
            // Its Conductor goes on: keep hearing it. A turn can end with no
            // hook to wake this for the check it holds back.
            Carried::Waits(_) if carried.wants_conductor() => {
                let at_most = notes_again.or(check_landed.then_some(CHECK_LANDED_AGAIN));
                if !queue.borrow_mut().wait_at_most(&tools.handle, at_most) {
                    break;
                }
            }
            Carried::Waits(_) | Carried::Stopped => break,
        }
    }
    // Once its workdir is gone, nothing of a landed patch is worth keeping.
    if landed && finished(&carried) {
        let _ = tools.inbox.send(Inbox::Landed(patch));
    }
    // A command that raced the end of this actor is answered, never dropped.
    let late = queue.borrow_mut().close();
    queue.borrow_mut().asked = late;
    serve_terminals(&mut world, &mut carried, &mut log)?;
    let late = queue.borrow_mut().take();
    let carry_on = answer_late(
        patch,
        &mut carried,
        &mut log,
        &mut world,
        &tools.inbox,
        late,
    )?;
    // Kept locked for the next actor, so no forked child can take it between (#259).
    Ok((handed_over || carry_on).then_some(log))
}

/// Opens and closes the patch's terminals as asked, while no run is live; a
/// live run's carry takes them itself.
fn serve_terminals(
    world: &mut World<'_>,
    carried: &mut CarriedPatch,
    log: &mut PatchLog,
) -> anyhow::Result<()> {
    let Some(live) = world.live.as_mut() else {
        return Ok(());
    };
    live.terminals(Ledger {
        carried,
        log,
        events: &mut *world.events,
        clock: world.clock,
        ids: &mut *world.ids,
    })
}

/// Answers what raced the end of the actor. True when that left the patch
/// to carry, say a resume: the actor no longer takes commands, so the
/// registry starts another.
fn answer_late(
    patch: PatchId,
    carried: &mut CarriedPatch,
    log: &mut PatchLog,
    world: &mut World<'_>,
    inbox: &mpsc::UnboundedSender<Inbox>,
    late: Vec<Command>,
) -> anyhow::Result<bool> {
    // No run is live any more, and an interrupt is no reason for another actor.
    let late: Vec<Command> = late
        .into_iter()
        .filter_map(|command| match command {
            Command::Interrupt(interrupt) => {
                not_live(interrupt);
                None
            }
            // Nobody is left to wake.
            Command::Wake | Command::CheckLanded => None,
            other => Some(other),
        })
        .collect();
    if late.is_empty() {
        return Ok(false);
    }
    Ok(answer(patch, carried, log, world, inbox, late)? != Next::End)
}

/// Refuses an interrupt that found no run live.
fn not_live(interrupt: LiveInterrupt) {
    let _ = interrupt.reply.send(Err(run_not_live(interrupt.run)));
}

/// Whether the actor goes on after answering.
#[derive(PartialEq)]
enum Next {
    Carry,
    End,
    /// A close ended this actor's ending, so it can't make what the patch
    /// still wants true (a deleted workdir's removal, a refused close's
    /// run): another actor does.
    HandOver,
}

/// Records and answers what clients asked, in order; ends at a pause, a
/// stop, or a patch left paused. A command that can't be recorded fails the
/// actor, so its patch is listed stuck; it and those after it are answered
/// with why.
fn answer(
    patch: PatchId,
    carried: &mut CarriedPatch,
    log: &mut PatchLog,
    world: &mut World<'_>,
    inbox: &mpsc::UnboundedSender<Inbox>,
    commands: Vec<Command>,
) -> anyhow::Result<Next> {
    let mut next = Next::Carry;
    let mut closing = false;
    let mut commands = commands.into_iter();
    while let Some(command) = commands.next() {
        let now = world.clock.now();
        let (cmd, reply) = match command {
            Command::Pause(by, reply) => (PatchCommand::Pause { by, now }, reply),
            Command::Resume(by, reply) => (PatchCommand::Resume { by, now }, reply),
            Command::Answer(answer, reply) => {
                match record_answer(carried, log, world, answer) {
                    Ok(()) => {
                        // Before the reply: the next answer to the ask finds it closed.
                        report_asks(patch, carried, inbox);
                        let _ = reply.send(Ok(()));
                    }
                    Err(Rejected::Client(error)) => {
                        let _ = reply.send(Err(error));
                    }
                    Err(Rejected::Log(error)) => {
                        let text = format!("{error:#}");
                        let _ = reply.send(Err(failed(&text)));
                        for command in commands {
                            fail(command, &text);
                        }
                        return Err(error);
                    }
                }
                continue;
            }
            Command::Close(_, _, reply)
                if carried.state().status() == Some(PatchStatus::Closed) =>
            {
                // A kept workdir deleted later: the close was checked for unfinished work.
                // A patch closed with delete is being cleaned up already.
                let probe = PatchCommand::WorkdirRemoved {
                    now: world.clock.now(),
                };
                let removed = if finished(carried) && carried.decide(&probe).is_ok() {
                    carried.cleanup(log, world).map_err(|error| {
                        Rejected::Client(failed(&format!("couldn't delete the workdir: {error:#}")))
                    })
                } else {
                    Err(Rejected::Client(asks::refused(
                        "the patch is closed".to_string(),
                    )))
                };
                settle(patch, carried, inbox, removed, reply, &mut commands)?;
                closing = true;
                continue;
            }
            Command::Close(params, actor, reply) => {
                let closed = record_close(carried, log, world, params, actor);
                settle(patch, carried, inbox, closed, reply, &mut commands)?;
                closing = true;
                continue;
            }
            Command::Reopen(by, reply) => {
                let cmd = PatchCommand::Reopen {
                    by,
                    ask: world.ids.ask(),
                    now,
                };
                let reopened = record_command(carried, log, world, &cmd);
                settle(patch, carried, inbox, reopened, reply, &mut commands)?;
                continue;
            }
            Command::Rename(rename) => {
                let renamed = record_command(carried, log, world, &rename.command(now));
                settle(patch, carried, inbox, renamed, rename.reply, &mut commands)?;
                continue;
            }
            Command::Proceed(proceeding, reply) => {
                let proceeded = record_proceed(carried, log, world, proceeding);
                settle(patch, carried, inbox, proceeded, reply, &mut commands)?;
                continue;
            }
            Command::Interrupt(interrupt) => {
                not_live(interrupt);
                continue;
            }
            // Served before anything is answered (`serve_terminals`), and
            // never taken with the commands answered here.
            Command::Terminal(command) => {
                command.refuse(failed("the patch's actor couldn't take it"));
                continue;
            }
            // The carry loop saw it, and the queue kept a note.
            Command::Note(_) | Command::Wake | Command::CheckLanded => continue,
            Command::Stop => {
                next = Next::End;
                continue;
            }
        };
        let pauses = matches!(cmd, PatchCommand::Pause { .. });
        if pauses {
            next = Next::End;
        }
        let summary = match carried
            .record_if_new(log, &mut *world.events, &cmd)
            // Before the reply: a paused patch has no Conductor (D53).
            .and_then(|()| match pauses {
                true => close_conductor(&mut Ledger {
                    carried,
                    log,
                    events: &mut *world.events,
                    clock: world.clock,
                    ids: &mut *world.ids,
                }),
                false => Ok(()),
            })
            .and_then(|()| row(patch, carried))
        {
            Ok(summary) => summary,
            Err(error) => {
                let text = format!("{error:#}");
                let _ = reply.send(Err(failed(&text)));
                for command in commands {
                    fail(command, &text);
                }
                return Err(error);
            }
        };
        // Before the reply: a pause closed the run's permission ask.
        report_asks(patch, carried, inbox);
        let _ = reply.send(Ok(summary));
    }
    // Still paused, say after a refused answer: no actor holds it, so a
    // resume starts one. Decided once, as a later command may resume it.
    if carried.state().status() == Some(PatchStatus::Paused) {
        next = Next::End;
    } else if closing && next != Next::End {
        next = if finished(carried) {
            Next::End
        } else {
            Next::HandOver
        };
    }
    Ok(next)
}

/// Answers a client who closed or reopened the patch with its row, or with why
/// not. A log that can't be written fails the actor: those asked after are
/// answered with why.
fn settle(
    patch: PatchId,
    carried: &CarriedPatch,
    inbox: &mpsc::UnboundedSender<Inbox>,
    recorded: Result<(), Rejected>,
    reply: Reply,
    rest: &mut dyn Iterator<Item = Command>,
) -> anyhow::Result<()> {
    let failure = match recorded {
        Ok(()) => {
            // Before the reply: the next answer to a closed ask finds it closed.
            report_asks(patch, carried, inbox);
            match row(patch, carried) {
                Ok(summary) => {
                    let _ = reply.send(Ok(summary));
                    return Ok(());
                }
                Err(error) => error,
            }
        }
        Err(Rejected::Client(error)) => {
            let _ = reply.send(Err(error));
            return Ok(());
        }
        Err(Rejected::Log(error)) => error,
    };
    let text = format!("{failure:#}");
    let _ = reply.send(Err(failed(&text)));
    for command in rest {
        fail(command, &text);
    }
    Err(failure)
}

/// Closes a finished patch whose work has landed in the default branch:
/// `done`, workdir deleted, by Patchbay. True when it did.
fn close_if_landed(
    carried: &mut CarriedPatch,
    log: &mut PatchLog,
    world: &mut World<'_>,
) -> anyhow::Result<bool> {
    if !carried.is_finished() {
        return Ok(false);
    }
    // A repo that can't say leaves the patch finished: closing is the person's call then.
    match carried.landed(world) {
        Ok(true) => {}
        Ok(false) => return Ok(false),
        Err(error) => {
            world
                .events
                .warning(&format!("couldn't tell if the patch landed: {error:#}"));
            return Ok(false);
        }
    }
    let cmd = PatchCommand::Close {
        resolution: Resolution::Done,
        cleanup: Cleanup::Delete,
        by: By::Patchbay,
        reason: CloseReason::Landed,
        now: world.clock.now(),
    };
    carried.record(log, world, cmd)?;
    Ok(true)
}

/// Whether the patch's last close was on a landed branch.
pub(super) fn closed_as_landed(log: &PatchLog) -> anyhow::Result<bool> {
    Ok(log.read()?.iter().rev().find_map(|event| match event {
        PatchEvent::PatchClosed { reason, .. } => Some(*reason == CloseReason::Landed),
        _ => None,
    }) == Some(true))
}

/// Whether the patch is closed with nothing left to make true.
fn finished(carried: &CarriedPatch) -> bool {
    carried.state().status() == Some(PatchStatus::Closed)
        && Patch::wants(carried.state()).is_empty()
}

/// Records a Close a client sent for the patch: the answer to its open
/// `next` ask, which every client closes with, else a close with no ask.
fn record_close(
    carried: &mut CarriedPatch,
    log: &mut PatchLog,
    world: &mut World<'_>,
    params: PatchClose,
    (by, via): (By, Via),
) -> Result<(), Rejected> {
    let next = carried
        .open_asks()
        .into_iter()
        .find(|ask| ask.kind == AskKind::Next);
    if let Some(ask) = next {
        let answer = Answer {
            params: AskAnswer {
                ask: ask.id,
                choice: None,
                text: None,
                action: Some(AnswerAction::Close {
                    resolution: params.resolution,
                    cleanup: params.cleanup,
                }),
                review: None,
                confirm: params.confirm,
            },
            via,
            by,
            conductor: None,
        };
        return record_answer(carried, log, world, answer);
    }
    let (resolution, cleanup) = asks::closing(params.resolution, params.cleanup)?;
    let cmd = PatchCommand::Close {
        resolution,
        cleanup,
        by,
        reason: CloseReason::Asked,
        now: world.clock.now(),
    };
    let events = carried
        .decide(&cmd)
        .map_err(|error| asks::refused(error.to_string()))?;
    check_unfinished_work(carried, world, &cmd, params.confirm)?;
    carried.append(log, world, &events).map_err(Rejected::Log)
}

/// Records the next message a client sent a finished phase, or says why the
/// patch refuses it.
fn record_proceed(
    carried: &mut CarriedPatch,
    log: &mut PatchLog,
    world: &mut World<'_>,
    proceeding: Proceeding,
) -> Result<(), Rejected> {
    let Proceeding {
        action,
        text,
        via,
        by,
    } = proceeding;
    let action = asks::action(action, carried, world.home)?;
    let followup_warnings = match &action {
        Action::FollowUp {
            driver: Driver::Workflow(workflow),
        } => warnings(workflow),
        _ => Vec::new(),
    };
    let cmd = PatchCommand::Proceed {
        // A blank message is none, so a workflow whose first step takes no
        // text can still be the Follow up.
        text: Some(text).filter(|text| !text.trim().is_empty()),
        action,
        by,
        via,
        now: world.clock.now(),
    };
    record_command(carried, log, world, &cmd)?;
    for line in followup_warnings {
        warn!("{line}");
    }
    Ok(())
}

/// Records `cmd`, or says why the patch refuses it.
fn record_command(
    carried: &mut CarriedPatch,
    log: &mut PatchLog,
    world: &mut World<'_>,
    cmd: &PatchCommand,
) -> Result<(), Rejected> {
    let events = carried
        .decide(cmd)
        .map_err(|error| asks::refused(error.to_string()))?;
    carried.append(log, world, &events).map_err(Rejected::Log)
}

/// Refuses a Close with delete over unfinished work until it is confirmed.
fn check_unfinished_work(
    carried: &CarriedPatch,
    world: &World<'_>,
    cmd: &PatchCommand,
    confirm: bool,
) -> Result<(), RpcError> {
    if !deletes(cmd) || confirm {
        return Ok(());
    }
    let work = carried
        .unfinished_work(world)
        .map_err(|error| failed(&format!("{error:#}")))?;
    match work {
        Some(work) => Err(asks::unfinished_work(&work)),
        None => Ok(()),
    }
}

/// Why an answer wasn't recorded.
enum Rejected {
    /// The client sent one the patch refuses: it may send another, and
    /// the patch goes on as it was.
    Client(RpcError),
    /// The log couldn't be written: the patch can't be carried on.
    Log(anyhow::Error),
}

impl From<RpcError> for Rejected {
    fn from(error: RpcError) -> Self {
        Self::Client(error)
    }
}

/// Decides, checks and records a client's answer. A paused patch resumes unless the answer closed it.
fn record_answer(
    carried: &mut CarriedPatch,
    log: &mut PatchLog,
    world: &mut World<'_>,
    answer: Answer,
) -> Result<(), Rejected> {
    let Answer {
        params, via, by, ..
    } = answer;
    let action = params
        .action
        .map(|action| asks::action(action, carried, world.home))
        .transpose()?;
    // A follow-up's warnings are logged only once the answer is recorded,
    // so a refused one says nothing about a workflow that never runs.
    let followup_warnings = match &action {
        Some(Action::FollowUp {
            driver: Driver::Workflow(workflow),
        }) => warnings(workflow),
        _ => Vec::new(),
    };
    let review = params.review.map(asks::review).transpose()?;
    let cmd = answer_command::command(
        world,
        answer_command::Answer {
            ask: params.ask,
            choice: params.choice,
            text: params.text,
            action,
            review,
            via,
            by,
        },
    );
    let events = carried.decide(&cmd).map_err(|error| match error {
        PatchError::AskNotOpen(ask) => asks::ask_closed(ask),
        other => asks::refused(other.to_string()),
    })?;
    check_unfinished_work(carried, world, &cmd, params.confirm)?;
    carried.append(log, world, &events).map_err(Rejected::Log)?;
    for line in followup_warnings {
        warn!("{line}");
    }
    if carried.state().status() == Some(PatchStatus::Paused) {
        let resume = PatchCommand::Resume {
            by,
            now: world.clock.now(),
        };
        carried
            .record_if_new(log, &mut *world.events, &resume)
            .map_err(Rejected::Log)?;
    }
    Ok(())
}

/// Tells the registry the patch's open asks.
fn report_asks(patch: PatchId, carried: &CarriedPatch, inbox: &mpsc::UnboundedSender<Inbox>) {
    let _ = inbox.send(Inbox::Asks(patch, carried.open_asks()));
    if let Some(driver) = carried.driver() {
        let _ = inbox.send(Inbox::Shape(
            patch,
            rows::shape(driver, carried.state(), carried.handoffs()),
        ));
    }
}

fn row(patch: PatchId, carried: &CarriedPatch) -> anyhow::Result<PatchSummary> {
    let folded = carried
        .state()
        .summary()
        .context("the log has no PatchOpened")?;
    Ok(rows::summary(patch, &folded))
}

/// Tells the registry the patch's row after each event, so a client sees
/// the patch move.
struct Reporting {
    patch: PatchId,
    state: PatchState,
    /// The current phase's driver: its steps order the view, and only a
    /// workflow driver has a graph.
    driver: Option<Driver>,
    /// Every run the patch spawned, with where its valid handoff was.
    handoffs: BTreeMap<RunKey, Option<PathBuf>>,
    inbox: mpsc::UnboundedSender<Inbox>,
    notify: Arc<dyn Notify>,
    /// Where a closed patch terminal is killed.
    terminals: Arc<dyn TerminalHost>,
}

impl Reporting {
    /// Shows a notification titled with the patch's name; a failure is a log line.
    fn tell(&self, text: &str) {
        let name = self
            .state
            .summary()
            .map_or_else(|| self.patch.to_string(), |folded| folded.name.to_string());
        if let Err(error) = self.notify.show(&name, text) {
            warn!("patch {}: couldn't notify: {error}", self.patch);
        }
    }

    /// Reporting for a patch as the actor starts: its folded state, no event of it yet.
    fn of(
        patch: PatchId,
        carried: &CarriedPatch,
        inbox: mpsc::UnboundedSender<Inbox>,
        notify: Arc<dyn Notify>,
        terminals: Arc<dyn TerminalHost>,
    ) -> Self {
        Self {
            terminals,
            patch,
            state: carried.state().clone(),
            driver: carried.driver().cloned(),
            handoffs: carried.handoffs().clone(),
            inbox,
            notify,
        }
    }
}

impl EventSink for Reporting {
    fn event(&mut self, event: &PatchEvent) {
        self.state = Patch::evolve(mem::take(&mut self.state), event);
        // A session phase has steps but no graph: its view must not keep the
        // earlier phase's workflow.
        if let PatchEvent::PhaseStarted { driver, .. } = event {
            self.driver = Some(driver.clone());
        }
        if let PatchEvent::RunSpawned { key, .. } = event {
            self.handoffs.insert(key.clone(), None);
        }
        if let PatchEvent::RunDone {
            key,
            handoff: Some(handoff),
            ..
        } = event
        {
            self.handoffs
                .insert(key.clone(), Some(handoff.path.clone()));
        }
        // Only events as they happen: the log folded at startup never reaches here.
        if let PatchEvent::AskOpened {
            kind, why, text, ..
        } = event
        {
            self.tell(&ask_line(why.as_ref(), *kind, text));
        }
        if let PatchEvent::WorkdirReady { path, base, .. } = event {
            let _ = self
                .inbox
                .send(Inbox::Workdir(self.patch, path.clone(), base.clone()));
        }
        if let Some(driver) = &self.driver {
            let _ = self.inbox.send(Inbox::Shape(
                self.patch,
                rows::shape(driver, &self.state, &self.handoffs),
            ));
        }
        match event {
            // However it was closed: the tab, its patch, or its own exit.
            PatchEvent::TerminalClosed { terminal, .. } => {
                if let Err(error) = self.terminals.kill(terminal) {
                    warn!("couldn't kill terminal {terminal}: {error}");
                }
                return;
            }
            // The row says nothing of terminals, and a stuck one stays stuck.
            PatchEvent::TerminalOpened { .. } => return,
            _ => {}
        }
        if let Some(folded) = self.state.summary() {
            let _ = self
                .inbox
                .send(Inbox::Summary(rows::summary(self.patch, &folded)));
        }
    }

    fn warning(&mut self, text: &str) {
        warn!("patch {}: {text}", self.patch);
    }

    fn parent_note(&mut self, parent: PatchId, note: String) {
        let _ = self.inbox.send(Inbox::ParentNote(parent, note));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use pb_core::{AskId, Autonomy, Brief, PatchName, WorkdirSpec};
    use pb_git::default_worktree_path;

    use super::*;
    use crate::carry::{Clock, Ids, ShellDone, ShellEnd, ShellRun, ShellRuns};

    #[test]
    fn a_command_the_live_run_took_off_is_answered_before_waiting_on_the_channel() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        // A client still connected, so the channel never ends on its own.
        let (_client, mut commands) = mpsc::unbounded_channel();
        let (reply, _answer) = oneshot::channel();
        let mut queue = Queue {
            commands: &mut commands,
            asked: vec![Command::Pause(By::Person, reply)],
            notes: NoteQueue::in_folder(Path::new("/nonexistent")),
        };

        assert!(queue.wait(runtime.handle()));
        assert!(matches!(&queue.take()[..], [Command::Pause(..)]));
    }

    #[test]
    fn a_terminal_command_after_the_terminals_were_served_waits_for_the_next_serving() {
        let (client, mut commands) = mpsc::unbounded_channel();
        let (reply, _answer) = oneshot::channel();
        let mut queue = Queue {
            commands: &mut commands,
            // What `serve_terminals` left: everything but the terminals.
            asked: vec![Command::Pause(By::Person, reply)],
            notes: NoteQueue::in_folder(Path::new("/nonexistent")),
        };
        // A shell tab asked for after that serving, before the answering.
        let (opened, _tab) = oneshot::channel();
        client
            .send(Command::Terminal(TabCommand::Open(opened)))
            .expect("send");

        // Answered now: only what was held, never the new terminal command.
        assert!(matches!(&queue.held()[..], [Command::Pause(..)]));
        assert!(matches!(
            &queue.take()[..],
            [Command::Terminal(TabCommand::Open(_))]
        ));
    }

    /// Whatever ends the actor after that, the note is in its file.
    #[test]
    fn a_childs_note_is_kept_as_it_comes_off_the_channel() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime");
        let data = tempfile::tempdir().expect("data");
        let notes = NoteQueue::in_folder(data.path());
        let (client, mut commands) = mpsc::unbounded_channel();
        let mut queue = Queue {
            commands: &mut commands,
            asked: Vec::new(),
            notes: notes.clone(),
        };

        client
            .send(Command::Note("waited for".into()))
            .expect("send");
        assert!(queue.wait(runtime.handle()));
        assert_eq!(notes.read().pending, ["waited for"]);
        client.send(Command::Note("taken".into())).expect("send");

        assert!(queue.take().is_empty());
        assert_eq!(notes.read().pending, ["waited for", "taken"]);
    }
    use crate::carry::Quiet;
    use crate::start_checks::branch;
    use crate::workflow_file::load;

    /// A `Reporting` for a patch the log has no events of, and the notifier it shows with.
    fn reporting_with(notify: crate::notify::Fake) -> (Reporting, Arc<crate::notify::Fake>) {
        let notify = Arc::new(notify);
        let (inbox, _received) = mpsc::unbounded_channel();
        let reporting = Reporting {
            patch: PatchId::from_uuid(uuid::Uuid::from_u128(1)),
            state: PatchState::default(),
            driver: None,
            handoffs: BTreeMap::new(),
            inbox,
            notify: notify.clone(),
            terminals: Arc::new(pb_pty::fake::FakeHost::new()),
        };
        (reporting, notify)
    }

    fn opened_patch() -> PatchEvent {
        PatchEvent::PatchOpened {
            patch: PatchId::from_uuid(uuid::Uuid::from_u128(1)),
            name: PatchName::new("fix-login").unwrap(),
            brief: Brief::new("fix the login".to_owned()),
            workdir: WorkdirSpec::Worktree {
                repo: PathBuf::from("/tmp/repo"),
                path: PathBuf::from("/tmp/work"),
            },
            branch: crate::start_checks::branch(&PatchName::new("fix-login").unwrap()),
            autonomy: Autonomy::Manual,
            by: pb_core::By::Person,
            parent: None,
            at: jiff::Timestamp::from_second(1_800_000_000).unwrap(),
        }
    }

    fn opened_ask(ask: u128) -> PatchEvent {
        PatchEvent::AskOpened {
            ask: AskId::from_uuid(uuid::Uuid::from_u128(ask)),
            kind: pb_core::AskKind::Next,
            run: None,
            why: Some(pb_core::Why::NoReport),
            text: "build r1 ended without a handoff\nsecond line".to_owned(),
            choices: Vec::new(),
            at: jiff::Timestamp::from_second(1_800_000_001).unwrap(),
        }
    }

    #[test]
    fn ask_opened_notifies_once() {
        let (mut reporting, notify) = reporting_with(crate::notify::Fake::default());

        reporting.event(&opened_patch());
        reporting.event(&opened_ask(2));

        let shown = notify.shown.lock().unwrap().clone();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].0, "fix-login");
        assert!(shown[0].1.contains("no report"), "{}", shown[0].1);
        assert!(shown[0].1.contains("build r1 ended without a handoff"));
        assert!(!shown[0].1.contains("second line"));
    }

    #[test]
    fn folding_a_log_with_an_open_ask_shows_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let patch = PatchId::from_uuid(uuid::Uuid::from_u128(1));
        let mut log = PatchLog::create(dir.path(), patch).unwrap();
        log.append(&[opened_patch(), opened_ask(2)]).unwrap();
        let notify = Arc::new(crate::notify::Fake::default());
        let (inbox, _received) = mpsc::unbounded_channel();

        // As `carry` starts: the log is folded, and only what happens next reaches the sink.
        let carried = CarriedPatch::fold(&log).unwrap();
        let reporting = Reporting::of(
            patch,
            &carried,
            inbox,
            notify.clone(),
            Arc::new(pb_pty::fake::FakeHost::new()),
        );

        assert!(carried.state().summary().is_some());
        assert!(notify.shown.lock().unwrap().is_empty());
        drop(reporting);
    }

    #[test]
    fn failing_notifier_never_fails_the_patch() {
        let fake = crate::notify::Fake {
            fails: true,
            ..Default::default()
        };
        let (mut reporting, _notify) = reporting_with(fake);
        let (inbox, mut received) = mpsc::unbounded_channel();
        reporting.inbox = inbox;

        reporting.event(&opened_patch());
        reporting.event(&opened_ask(2));

        // The row still reached the registry.
        let mut summaries = 0;
        while let Ok(message) = received.try_recv() {
            if matches!(message, Inbox::Summary(_)) {
                summaries += 1;
            }
        }
        assert_eq!(summaries, 2);
    }

    /// A workflow phase, then a Follow up with a session driver: the view
    /// shows the session phase's one step and no graph.
    #[test]
    fn a_session_phase_after_a_workflow_has_no_graph() {
        use pb_core::{Branch, Driver, HarnessId, Origin, Workflow, WorkflowId};
        let at = |second: i64| jiff::Timestamp::from_second(1_800_000_000 + second).unwrap();
        let patch = PatchId::from_uuid(uuid::Uuid::from_u128(1));
        let workflow = Workflow::from_toml(
            WorkflowId::new("ship").unwrap(),
            include_str!("../../../../.patchbay/workflows/ship.toml"),
        )
        .unwrap()
        .validate()
        .unwrap();
        let second = "p2/session#1".parse::<RunKey>().unwrap().phase;
        let events = [
            PatchEvent::PatchOpened {
                patch,
                name: PatchName::new("rate-limit").unwrap(),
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
                phase: "p1/prep#1".parse::<RunKey>().unwrap().phase,
                driver: Driver::Workflow(Box::new(workflow)),
                origin: Origin::Brief,
                input: None,
                at: at(1),
            },
            PatchEvent::PhaseStarted {
                phase: second,
                driver: Driver::Session {
                    harness: HarnessId::ClaudeCode,
                    model: None,
                    effort: None,
                },
                origin: Origin::Brief,
                input: None,
                at: at(2),
            },
        ];
        let (inbox, mut received) = mpsc::unbounded_channel();
        let mut reporting = Reporting {
            patch,
            state: PatchState::default(),
            driver: None,
            handoffs: BTreeMap::new(),
            inbox,
            notify: Arc::new(crate::notify::Silent),
            terminals: Arc::new(pb_pty::fake::FakeHost::new()),
        };

        for event in &events {
            reporting.event(event);
        }

        let mut shape = None;
        let mut summary = None;
        while let Ok(message) = received.try_recv() {
            match message {
                Inbox::Shape(_, found) => shape = Some(found),
                Inbox::Summary(found) => summary = Some(found),
                _ => {}
            }
        }
        let view = rows::view(summary.unwrap(), &shape.unwrap(), vec![]);
        assert_eq!(view.graph, None);
        let ids: Vec<_> = view.steps.iter().map(|step| step.id.as_str()).collect();
        assert_eq!(ids, ["session"]);
        assert_eq!(view.steps[0].max_runs, 3);
    }

    #[test]
    fn an_actor_that_panics_leaves_its_patch_stuck() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let patch = PatchId::from_uuid(uuid::Uuid::new_v4());
        let (inbox, mut received) = mpsc::unbounded_channel();

        runtime.block_on(async {
            let actor = tokio::task::spawn_blocking(|| panic!("the carry broke"));
            outlive(patch, actor, inbox).await;
        });

        match received.try_recv() {
            Ok(Inbox::Stuck(stuck, error)) => {
                assert_eq!(stuck, patch);
                assert!(error.contains("the carry broke"), "{error}");
            }
            _ => panic!("the patch wasn't listed stuck"),
        }
    }

    /// An actor that leaves its patch to carry hands its log to the registry
    /// still locked, so a child forked before the next actor can't take it.
    #[test]
    fn an_actor_that_leaves_its_patch_to_carry_hands_over_its_log_locked() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let data = tempfile::tempdir().unwrap();
        let patch = PatchId::from_uuid(uuid::Uuid::new_v4());
        let log = PatchLog::create(data.path(), patch).unwrap();
        let (inbox, mut received) = mpsc::unbounded_channel();

        runtime.block_on(async {
            let actor = tokio::task::spawn_blocking(move || Some(log));
            outlive(patch, actor, inbox).await;
        });

        let Ok(Inbox::Ended(ended, Some(log))) = received.try_recv() else {
            panic!("the actor's log wasn't handed over");
        };
        assert_eq!(ended, patch);
        // Another handle on the log file, as a forked child's would be.
        let other = fs::File::open(log.path()).unwrap();
        assert!(matches!(
            other.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
    }

    /// Every step exits 1: a success end only finishes the phase, and these
    /// tests need the `next` ask a failed one opens.
    struct Passes;

    impl ShellRuns for Passes {
        fn run(&mut self, _run: ShellRun<'_>) -> ShellDone {
            ShellDone {
                end: ShellEnd::Exit(1),
                tail: Vec::new(),
            }
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=QA", "-c", "user.email=qa@patchbay.invalid"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?}");
    }

    fn bare(ask: AskId) -> Answer {
        Answer {
            by: By::Person,
            conductor: None,
            params: pb_proto::AskAnswer {
                ask,
                choice: None,
                text: None,
                action: None,
                review: None,
                confirm: false,
            },
            via: pb_core::Via::Cli,
        }
    }

    /// Runs `check` on a patch paused on its `next` ask, with that ask.
    fn on_a_paused_patch(
        check: impl FnOnce(PatchId, &mut CarriedPatch, &mut PatchLog, &mut World<'_>, AskId),
    ) {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path().join("repo");
        fs::create_dir(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let file = dir.path().join("check.toml");
        let workflow = "name = \"Check\"\nstart = \"check\"\n\n[[step]]\nid = \"check\"\nkind = \"shell\"\ncommand = \"true\"\n";
        fs::write(&file, workflow).expect("workflow");
        let workflow = load(&file).expect("valid workflow");
        let data = dir.path().join("data");
        let ending = Ending::new();
        let (git_cli, clock, mut ids) = (GitCli, SystemClock, RandomIds);
        let patch = ids.patch();
        let mut log = PatchLog::create(&data, patch).expect("log");
        let restore_points = RepoRestorePoints::of_patch(&data, patch);
        let environment = StepEnvironment::fixed(Vec::new());
        let name = PatchName::new("check").expect("name");
        let open = PatchCommand::Open {
            patch,
            name: name.clone(),
            driver: Driver::Workflow(Box::new(workflow)),
            brief: Brief::new("qa".to_owned()),
            workdir: WorkdirSpec::Worktree {
                repo: repo.clone(),
                path: default_worktree_path(&data, &repo, &name),
            },
            branch: branch(&name),
            autonomy: Autonomy::Manual,
            by: pb_core::By::Person,
            parent: None,
            now: clock.now(),
        };
        let mut world = World {
            clock: &clock,
            ids: &mut ids,
            git: &git_cli,
            restore_points: &restore_points,
            ending: &ending,
            shells: &mut Passes,
            agents: &mut ForegroundClaude::new(&environment, &ending),
            claude: Path::new("claude"),
            events: &mut Quiet,
            recordings: &Recordings::new(&data),
            run: None,
            live: None,
            data: &data,
            home: None,
        };
        let mut carried = CarriedPatch::fold(&log).expect("fold");
        carried.record(&mut log, &mut world, open).expect("open");
        let Carried::Waits(asks) = carried.carry(&mut log, &mut world).expect("carry") else {
            panic!("the patch didn't wait on an ask");
        };
        let pause = PatchCommand::Pause {
            by: By::Person,
            now: clock.now(),
        };
        carried.record(&mut log, &mut world, pause).expect("pause");

        check(patch, &mut carried, &mut log, &mut world, asks[0].ask);
    }

    /// A later command in one batch that resumes the paused patch keeps its
    /// actor: ended, nothing would carry the patch until the daemon restarts.
    #[test]
    fn a_resume_after_a_refused_answer_in_one_batch_keeps_the_actor() {
        on_a_paused_patch(|patch, carried, log, world, ask| {
            let (inbox, _received) = mpsc::unbounded_channel();
            let (refused, _) = oneshot::channel();
            let (resumed, _) = oneshot::channel();

            let next = answer(
                patch,
                carried,
                log,
                world,
                &inbox,
                vec![
                    Command::Answer(bare(ask), refused),
                    Command::Resume(By::Person, resumed),
                ],
            )
            .expect("answered");

            assert_ne!(carried.state().status(), Some(PatchStatus::Paused));
            assert!(next == Next::Carry, "the actor ended on a resumed patch");
        });
    }

    /// A resume that reaches an actor after it decided to end resumes the
    /// patch: the actor says so, and the registry starts another to carry it.
    #[test]
    fn a_resume_that_races_the_end_of_an_actor_asks_for_another() {
        on_a_paused_patch(|patch, carried, log, world, _ask| {
            let (inbox, _received) = mpsc::unbounded_channel();
            let (resumed, _) = oneshot::channel();

            let carry_on = answer_late(
                patch,
                carried,
                log,
                world,
                &inbox,
                vec![Command::Resume(By::Person, resumed)],
            )
            .expect("answered");

            assert!(carry_on, "a resumed patch was left with no actor");
        });
    }

    /// Nothing raced the end, say of a stopped carry: the actor's end is
    /// the patch's, though it isn't paused.
    #[test]
    fn an_actor_that_ends_with_nothing_late_asks_for_no_other() {
        on_a_paused_patch(|patch, carried, log, world, _ask| {
            let (inbox, _received) = mpsc::unbounded_channel();
            let resume = PatchCommand::Resume {
                by: By::Person,
                now: world.clock.now(),
            };
            carried.record(log, world, resume).expect("resume");

            let carry_on =
                answer_late(patch, carried, log, world, &inbox, Vec::new()).expect("answered");

            assert!(!carry_on, "an actor was asked for with nothing to carry");
        });
    }

    /// qa: a resume and then a pause that both raced the end leave the patch
    /// paused, so no other actor is asked for.
    #[test]
    fn a_late_resume_then_pause_asks_for_no_other() {
        on_a_paused_patch(|patch, carried, log, world, _ask| {
            let (inbox, _received) = mpsc::unbounded_channel();
            let (resumed, _) = oneshot::channel();
            let (paused, _) = oneshot::channel();

            let carry_on = answer_late(
                patch,
                carried,
                log,
                world,
                &inbox,
                vec![
                    Command::Resume(By::Person, resumed),
                    Command::Pause(By::Person, paused),
                ],
            )
            .expect("answered");

            assert_eq!(carried.state().status(), Some(PatchStatus::Paused));
            assert!(!carry_on, "an actor was asked for on a paused patch");
        });
    }

    /// qa: a refused answer alone that raced the end leaves the patch paused,
    /// so no other actor is asked for.
    #[test]
    fn a_late_refused_answer_asks_for_no_other() {
        on_a_paused_patch(|patch, carried, log, world, ask| {
            let (inbox, _received) = mpsc::unbounded_channel();
            let (refused, mut replied) = oneshot::channel();

            let carry_on = answer_late(
                patch,
                carried,
                log,
                world,
                &inbox,
                vec![Command::Answer(bare(ask), refused)],
            )
            .expect("answered");

            assert!(
                matches!(replied.try_recv(), Ok(Err(_))),
                "the answer was not refused"
            );
            assert!(!carry_on, "an actor was asked for on a paused patch");
        });
    }

    /// A delete that reaches a patch closed with delete, its workdir not yet
    /// removed, is refused: the close's own cleanup removes it.
    #[test]
    fn a_second_delete_of_a_patch_closing_with_delete_is_refused() {
        on_a_paused_patch(|patch, carried, log, world, _ask| {
            let (inbox, _received) = mpsc::unbounded_channel();
            let delete = PatchClose {
                patch,
                resolution: pb_proto::Resolution::Done,
                cleanup: pb_proto::Cleanup::Delete,
                confirm: true,
            };
            let (first, mut first_replied) = oneshot::channel();
            let (second, mut second_replied) = oneshot::channel();

            answer(
                patch,
                carried,
                log,
                world,
                &inbox,
                vec![
                    Command::Close(delete.clone(), (By::Person, pb_core::Via::Cli), first),
                    Command::Close(delete, (By::Person, pb_core::Via::Cli), second),
                ],
            )
            .expect("answered");

            assert!(matches!(first_replied.try_recv(), Ok(Ok(_))), "not closed");
            assert!(
                matches!(second_replied.try_recv(), Ok(Err(_))),
                "the second delete wasn't refused"
            );
            assert!(
                !finished(carried),
                "the workdir was removed outside the close's cleanup"
            );
        });
    }

    /// An answer that closes the patch as the actor ends asks for another:
    /// only a carry makes the close's wants true, say removing the workdir.
    #[test]
    fn a_late_close_asks_for_another_to_clean_up() {
        on_a_paused_patch(|patch, carried, log, world, ask| {
            let (inbox, _received) = mpsc::unbounded_channel();
            let (closed, mut replied) = oneshot::channel();
            let (resumed, _) = oneshot::channel();
            let mut close = bare(ask);
            close.params.action = Some(pb_proto::AnswerAction::Close {
                resolution: pb_proto::Resolution::Done,
                cleanup: pb_proto::Cleanup::Delete,
            });
            close.params.confirm = true;

            let carry_on = answer_late(
                patch,
                carried,
                log,
                world,
                &inbox,
                vec![
                    Command::Answer(close, closed),
                    Command::Resume(By::Person, resumed),
                ],
            )
            .expect("answered");

            assert!(matches!(replied.try_recv(), Ok(Ok(()))), "not closed");
            assert_eq!(carried.state().status(), Some(PatchStatus::Closed));
            assert!(carry_on, "no actor was asked for to clean up the close");
        });
    }
}
