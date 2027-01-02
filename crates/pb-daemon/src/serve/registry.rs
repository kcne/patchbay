//! The server's list of patches: one task owns it, and everything else
//! talks to it through [`Inbox`] (actors over locks).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Context;
use pb_core::{
    AskId, Branch, By, CommitSha, Decider, Patch, PatchError, PatchId, PatchStatus, RunKey,
    TerminalId, TerminalKind, Via,
};
use pb_git::{Fetched, Git, GitCli, GitError, common_dir, remove_restore_points};
use pb_proto::{
    AskView, Cleanup, DiffView, Empty, ErrorData, PatchClose, PatchDiff, PatchInterrupt,
    PatchRename, PatchStart, PatchSummary, PatchView, RpcError, RunState, StepKind, Stuck,
    TerminalClose, TerminalInput, TerminalOpen, TerminalOpenedResult, TerminalResize, Topic, code,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use tracing::{debug, error, info_span, warn};
use uuid::Uuid;

use super::actor::{self, Actors, Command, Rename, Reply};
use super::asks::{Answer, AnswerReply, Proceeding, ask_closed, refused, unfinished_work};
use super::conductor;
use super::main_conductor::{self, MainCommand, MainConductorHandle};
use super::opening::{self, Parent};
use super::rows::Shape;
use super::shell_tabs::TabCommand;
use super::terminals::RunOf;
use super::tokens::Caller;
use super::tokens::Tokens;
use super::{diff, remote, rows, terminals};
use crate::awake::Awake;
use crate::carry::{CarriedPatch, LiveInterrupt, Queue, run_not_live};
use crate::hooks::{HookCall, RunToken};
use crate::log::{LogError, PatchLog};
use crate::start_checks::{OpenPatch, Taken};
use crate::stop::{self, Ending};
use crate::world::RepoRestorePoints;

/// How often finished patches are checked for a merge on the remote.
const LAND_CHECK: Duration = Duration::from_secs(5 * 60);

/// How long one fetch before that check may take before git is killed.
const FETCH_LIMIT: Duration = Duration::from_secs(60);

/// What reaches the task that owns the list.
pub(super) enum Inbox {
    /// A patch's actor recorded an event.
    Summary(PatchSummary),
    /// A patch's actor says what its steps and runs look like now.
    Shape(PatchId, Shape),
    /// A patch's actor says which asks are open now.
    Asks(PatchId, Vec<AskView>),
    /// A patch's actor recorded its workdir at this path.
    Workdir(PatchId, PathBuf, Option<CommitSha>),
    /// What the watcher found of a patch's remote.
    Remote(PatchId, Option<String>),
    /// The watcher asks which patches to look up.
    RemoteTargets(oneshot::Sender<Vec<remote::Target>>),
    /// A patch's actor couldn't carry it on.
    Stuck(PatchId, String),
    /// Why the patch's Conductor is stuck while its actor carries on; None
    /// once it isn't.
    ConductorStuck(PatchId, Option<String>),
    /// A patch's actor ended. When a command that raced its end left the
    /// patch to carry, it hands over its log, still locked, for the next one;
    /// otherwise it let go of it.
    Ended(PatchId, Option<PatchLog>),
    /// A client wants every patch.
    List(oneshot::Sender<Vec<PatchSummary>>),
    /// An actor's reply is about to go to a client, which gets the row as
    /// [`Self::List`] has it.
    Shown(PatchSummary, oneshot::Sender<PatchSummary>),
    /// A client starts a patch.
    Start(
        PatchStart,
        (By, Option<PatchId>),
        oneshot::Sender<Result<PatchId, RpcError>>,
    ),
    /// A start passed its checks and waits for its name.
    Checked(
        Box<opening::Checked>,
        oneshot::Sender<Result<PatchId, RpcError>>,
    ),
    /// A client wants one patch in full.
    Get(PatchId, oneshot::Sender<Result<PatchView, RpcError>>),
    /// A client wants the paths a run's handoff may be at, best first.
    Handoff(
        PatchId,
        RunKey,
        oneshot::Sender<Result<Vec<PathBuf>, RpcError>>,
    ),
    /// A client wants every open ask.
    AskList(oneshot::Sender<Vec<AskView>>),
    /// A client answers an ask.
    Answer(Answer, AnswerReply),
    /// A client interrupts a patch's live agent runs.
    Interrupt(PatchInterrupt, (By, Via), AnswerReply),
    /// The actor answered a client's answer to `ask`: whether it was recorded.
    Answered(AskId, bool),
    /// A client subscribes to snapshot topics; refused whole when a
    /// `patch:<id>` names no patch.
    Subscribe(
        ConnectionId,
        Subscriber,
        oneshot::Sender<Result<(), RpcError>>,
    ),
    /// A client stops its subscription to topics; answered once the
    /// connection's views hold only the topics it has left.
    Unsubscribe(ConnectionId, Vec<Topic>, oneshot::Sender<()>),
    /// A client pauses a patch.
    Pause(PatchId, By, Reply),
    /// A client resumes a patch.
    Resume(PatchId, By, Reply),
    /// A client closes a patch.
    Close(PatchClose, (By, Via), Reply),
    /// A close with delete found no unfinished work in the workdir.
    CloseChecked(PatchClose, (By, Via), Reply),
    /// A client reopens a closed patch.
    Reopen(PatchId, By, Reply),
    /// The default branches of the repos of `0`, finished patches, were
    /// fetched, or failed to be, as `1` says per repo: their actors check
    /// whether they landed.
    Fetched(Vec<PatchId>, Vec<(PathBuf, Result<Fetched, GitError>)>),
    /// The actor closed a finished patch whose work had landed and removed its
    /// workdir: nothing of it is worth keeping once the actor lets go of its log.
    Landed(PatchId),
    /// A client forgets a closed patch whose workdir is gone.
    Forget(PatchId, oneshot::Sender<Result<Empty, RpcError>>),
    /// A client sends a finished phase its next message.
    Proceed(PatchId, Proceeding, Reply),
    /// A client names a patch.
    Rename(PatchRename, By, Reply),
    /// A child of patch `0` made a note for its Conductor.
    ParentNote(PatchId, String),
    /// A headless run's terminal started: its hooks go to `1`.
    IssueToken(RunToken, Caller, std::sync::mpsc::Sender<HookCall>),
    /// A terminal ended: its token stays known, its hooks are allowed.
    RetireToken(RunToken),
    /// A connection says it is a worker with this token: whether it is one of ours.
    Caller(RunToken, oneshot::Sender<Option<Caller>>),
    /// A worker's hook. No token, or one never issued, is `unknown_run`.
    Hook(
        Option<RunToken>,
        pb_proto::RunHookParams,
        oneshot::Sender<Result<pb_proto::RunHookResult, RpcError>>,
    ),
    /// A client asks for a run's or the phase's diff.
    Diff(PatchDiff, oneshot::Sender<Result<DiffView, RpcError>>),
    /// A client types into a terminal: base64 bytes.
    TerminalInput(TerminalInput, oneshot::Sender<Result<Empty, RpcError>>),
    /// A client resizes a terminal.
    TerminalResize(TerminalResize, oneshot::Sender<Result<Empty, RpcError>>),
    /// A client opens a patch terminal.
    TerminalOpen(
        TerminalOpen,
        oneshot::Sender<Result<TerminalOpenedResult, RpcError>>,
    ),
    /// A client closes a patch terminal.
    TerminalClose(TerminalClose, oneshot::Sender<Result<Empty, RpcError>>),
    /// A shell tab's program ended.
    ShellExited(PatchId, TerminalId),
    /// A client opens or closes the main Conductor.
    MainConductor(MainCommand),
    /// The main Conductor opened terminal `0`, or closed it.
    MainTerminal(TerminalId, RunOf),
    /// The daemon stops: end every actor, wait for them, then answer.
    Shutdown(oneshot::Sender<()>),
}

/// One client connection, so subscribing again replaces its own stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ConnectionId(u64);

impl ConnectionId {
    pub(super) fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Where a connection wants snapshots. A topic it left out keeps whatever
/// the connection subscribed to before. Latest wins: the registry replaces
/// the value and never waits for the reader.
#[derive(Default)]
pub(super) struct Subscriber {
    pub(super) patches: Option<watch::Sender<Option<Vec<PatchSummary>>>>,
    pub(super) asks: Option<watch::Sender<Option<Vec<AskView>>>>,
    /// The `patch:<id>` topics this request names.
    pub(super) patch_ids: HashSet<PatchId>,
    /// Where a connection's views go; sent with its first `patch:<id>` topic only.
    pub(super) patch_views: Option<watch::Sender<HashMap<PatchId, PatchView>>>,
}

/// A patch found under `patches/` at startup.
pub(super) struct Found {
    pub(super) summary: PatchSummary,
    /// The asks it has open.
    pub(super) asks: Vec<AskView>,
    /// Its steps and runs.
    pub(super) shape: Shape,
    /// The workdir its log recorded, if one was made.
    pub(super) workdir: Option<PathBuf>,
    pub(super) base: Option<CommitSha>,
    /// Whether its actor carries it: it is open and unpaused, or closed with
    /// its workdir removal still wanted, a removal a stop cut short.
    pub(super) carry: bool,
    /// Whether it closed itself on a landed branch and is cleaned up: a stop
    /// came before it was forgotten, so it is forgotten now.
    pub(super) landed: bool,
    /// Why a closed patch's log no longer loads: it is left out of the list,
    /// and reopening it is refused with this.
    pub(super) unreadable_closed: Option<String>,
}

/// Folds every patch under `<data>/patches/` once. A folder that isn't a
/// patch id is ignored; a log that can't be read is listed stuck and logged.
pub(super) fn scan(data: &Path) -> Vec<Found> {
    let Ok(dirs) = fs::read_dir(data.join("patches")) else {
        return Vec::new();
    };
    let mut ids: Vec<PatchId> = dirs
        .filter_map(Result::ok)
        .filter_map(|dir| patch_id(&dir.file_name().to_string_lossy()))
        .collect();
    ids.sort_by_key(PatchId::to_string);
    ids.into_iter()
        .map(|patch| {
            match fold(data, patch).map_err(|error| carried_elsewhere(data, patch, error)) {
                Ok(Folded {
                    summary,
                    asks,
                    shape,
                    workdir,
                    base,
                    cleaned_up,
                    landed,
                }) => Found {
                    // A closed patch whose workdir removal was cut short is
                    // carried too: startup and recovery are the same (D11).
                    // So is any patch with a patch terminal still open.
                    carry: (summary.status != PatchStatus::Paused
                        && (summary.status != PatchStatus::Closed || !cleaned_up))
                        || shape.has_open_terminals(),
                    landed,
                    unreadable_closed: None,
                    summary,
                    asks,
                    shape,
                    workdir,
                    base,
                },
                Err(error) => {
                    // A patch that was done with isn't stuck; its log is just
                    // one this build can't read, e.g. after a format change.
                    let closed = ends_closed(data, patch);
                    info_span!("patch", id = %patch).in_scope(|| {
                        if closed {
                            warn!(
                                "closed patch {patch} is left out, its log is unreadable: {error:#}"
                            );
                        } else {
                            error!("patch {patch} is stuck: {error:#}");
                        }
                    });
                    Found {
                        summary: rows::unreadable(patch, format!("{error:#}")),
                        asks: Vec::new(),
                        shape: Shape::default(),
                        workdir: None,
                        base: None,
                        carry: false,
                        landed: false,
                        unreadable_closed: closed.then(|| format!("{error:#}")),
                    }
                }
            }
        })
        .collect()
}

/// Whether the last line of a patch's log is `PatchClosed`, read without
/// loading the log.
fn ends_closed(data: &Path, patch: PatchId) -> bool {
    let path = data
        .join("patches")
        .join(patch.to_string())
        .join("log.jsonl");
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Some(last) = text.lines().rev().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(last)
        .is_ok_and(|event| event["type"] == "PatchClosed")
}

/// The patch a dir under `patches/` is named for: only the spelling
/// patchbayd gives it, so another spelling of the same uuid is no second patch.
fn patch_id(dir: &str) -> Option<PatchId> {
    let patch = PatchId::from_uuid(Uuid::parse_str(dir).ok()?);
    (patch.to_string() == dir).then_some(patch)
}

/// What the startup fold of one log knows.
struct Folded {
    summary: PatchSummary,
    asks: Vec<AskView>,
    shape: Shape,
    workdir: Option<PathBuf>,
    base: Option<CommitSha>,
    /// Closed, with nothing left to make true.
    cleaned_up: bool,
    landed: bool,
}

fn fold(data: &Path, patch: PatchId) -> anyhow::Result<Folded> {
    let log = PatchLog::open_unlocked(data, patch)?;
    let carried = CarriedPatch::fold(&log)?;
    let folded = carried
        .state()
        .summary()
        .context("the log has no PatchOpened")?;
    let shape = carried
        .driver()
        .map(|driver| rows::shape(driver, carried.state(), carried.handoffs()))
        .unwrap_or_default();
    let cleaned_up = carried.state().status() == Some(PatchStatus::Closed)
        && Patch::wants(carried.state()).is_empty();
    let landed = cleaned_up && actor::closed_as_landed(&log)?;
    Ok(Folded {
        summary: rows::summary(patch, &folded),
        asks: carried.open_asks(),
        shape,
        workdir: carried.workdir(),
        base: carried.base(),
        cleaned_up,
        landed,
    })
}

/// A log that can't be folded may be one another process is still
/// writing, e.g. before its first line: that is the error to list.
fn carried_elsewhere(data: &Path, patch: PatchId, error: anyhow::Error) -> anyhow::Error {
    match PatchLog::open_locked(data, patch) {
        Err(locked @ LogError::Locked { .. }) => locked.into(),
        _ => error,
    }
}

/// A patch's actor, as the registry knows it.
struct Live {
    commands: mpsc::UnboundedSender<Command>,
    ending: Ending,
    /// A pause was sent: the actor is on its way out.
    pausing: bool,
}

/// An answer in flight for an ask.
#[derive(Default)]
struct Answering {
    /// The answers that arrived meanwhile.
    waiting: Vec<(Answer, AnswerReply)>,
}

/// A client's ask that waits for the patch's actor to let go of its log.
enum Deferred {
    Pause(By, Reply),
    Resume(By, Reply),
    Close(PatchClose, (By, Via), Reply),
    Reopen(By, Reply),
    Proceed(Proceeding, Reply),
    Rename(PatchId, Rename),
    Answer(Answer, AnswerReply),
    Terminal(TabCommand),
    ParentNote(String),
}

/// What the land check's fetches found: the repos with no remote to fetch
/// from, remembered for the daemon run.
#[derive(Default)]
struct Fetches {
    no_remote: HashSet<PathBuf>,
}

impl Fetches {
    /// Logs what each fetch found: a repo with no remote is no failure, so it is
    /// said once, quietly; a remote that fails is a warning each time.
    fn log(&mut self, fetches: Vec<(PathBuf, Result<Fetched, GitError>)>) {
        for (repo, fetched) in fetches {
            match fetched {
                Ok(Fetched::NoRemote) => {
                    if self.no_remote.insert(repo.clone()) {
                        debug!("{} has no remote to fetch from", repo.display());
                    }
                }
                Ok(_) => {}
                Err(GitError::Stopped { .. }) => {}
                Err(error) => warn!(
                    "couldn't fetch the default branch of {}: {error}",
                    repo.display()
                ),
            }
        }
    }
}

/// The list of patches and their live actors; one task owns it.
struct Registry {
    patches: BTreeMap<String, PatchSummary>,
    live: HashMap<PatchId, Live>,
    deferred: HashMap<PatchId, Vec<Deferred>>,
    /// The open asks of each patch, from its actor's reports and the startup fold.
    asks: HashMap<PatchId, Vec<AskView>>,
    /// The steps and runs of each patch, from its actor's reports and the startup fold.
    shapes: HashMap<PatchId, Shape>,
    /// Kept beside the rows, which mean by `stuck` that no actor carries the
    /// patch; clients are shown both.
    conductors_stuck: HashMap<PatchId, String>,
    /// The workdir each patch's log recorded, from its actor's reports and
    /// the startup fold: a planned one that was never made has nothing to lose.
    workdirs: HashMap<PatchId, PathBuf>,
    /// The commit each patch's branch was at when it opened, where its workdir has one.
    bases: HashMap<PatchId, CommitSha>,
    /// Closed patches whose logs don't load, with the error: not listed, and
    /// not reopened.
    unreadable_closed: HashMap<PatchId, String>,
    /// The asks one answer is in flight for, with the answers that arrived
    /// meanwhile: the first answer wins, and the rest wait only for its reply.
    answering: HashMap<AskId, Answering>,
    /// Patches that landed and are forgotten once their actor ends.
    landed: HashSet<PatchId>,
    /// A fetch before a landed check is under way, and what stops it: the next
    /// waits for it, and a stop kills it.
    fetching: Option<Arc<AtomicBool>>,
    /// What the fetches found so far.
    fetches: Fetches,
    /// The main Conductor's task, started when first asked for.
    main_conductor: Option<MainConductorHandle>,
    /// The terminals it has had, `Ended` once closed.
    main_terminals: HashMap<TerminalId, RunOf>,
    actors: JoinSet<()>,
    /// Starts being checked off this task; a stop waits for them.
    checks: JoinSet<()>,
    /// Ended by a stop, so a login shell a check reads doesn't hold it up.
    checks_ending: Ending,
    tools: Actors,
    tokens: Tokens,
    stopping: bool,
    subscribers: HashMap<ConnectionId, Subscriber>,
    /// What was last pushed on each topic: a push happens only when it changes.
    pushed_patches: Vec<PatchSummary>,
    pushed_asks: Vec<AskView>,
}

/// Owns the list until the daemon stops: it carries every patch `found`
/// says to, and starts, pauses and resumes the others as clients ask.
/// `main_terminals` are those the main Conductor had under earlier daemons.
pub(super) async fn keep(
    found: Vec<Found>,
    main_terminals: HashMap<TerminalId, RunOf>,
    mut inbox: mpsc::UnboundedReceiver<Inbox>,
    tools: Actors,
    mut awake: Awake,
) {
    let mut registry = Registry {
        patches: BTreeMap::new(),
        live: HashMap::new(),
        deferred: HashMap::new(),
        asks: HashMap::new(),
        shapes: HashMap::new(),
        conductors_stuck: HashMap::new(),
        workdirs: HashMap::new(),
        bases: HashMap::new(),
        unreadable_closed: HashMap::new(),
        answering: HashMap::new(),
        landed: HashSet::new(),
        fetching: None,
        fetches: Fetches::default(),
        main_conductor: None,
        main_terminals,
        actors: JoinSet::new(),
        checks: JoinSet::new(),
        checks_ending: Ending::new(),
        tools,
        tokens: Tokens::default(),
        stopping: false,
        subscribers: HashMap::new(),
        pushed_patches: Vec::new(),
        pushed_asks: Vec::new(),
    };
    for patch in found {
        let id = patch.summary.id;
        if let Some(error) = patch.unreadable_closed {
            registry.unreadable_closed.insert(id, error);
            continue;
        }
        registry.patches.insert(id.to_string(), patch.summary);
        registry.asks.insert(id, patch.asks);
        registry.shapes.insert(id, patch.shape);
        if let Some(workdir) = patch.workdir {
            registry.workdirs.insert(id, workdir);
        }
        if let Some(base) = patch.base {
            registry.bases.insert(id, base);
        }
        if patch.carry {
            registry.spawn_actor(id, None, None);
        }
        if patch.landed {
            registry.forget_landed(id);
        }
    }
    registry.publish();
    awake.keep(registry.working());
    let watcher = tokio::spawn(remote::watch(registry.tools.inbox.clone()));
    // A merge on the remote shows only after a fetch, so a finished patch is checked again
    // now and then; the actors run the check, the registry only says when.
    let period = stop::delay("PATCHBAY_LAND_CHECK_MS", LAND_CHECK);
    let mut land_check = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    land_check.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let message = tokio::select! {
            message = inbox.recv() => match message {
                Some(message) => message,
                None => break,
            },
            _ = land_check.tick() => {
                registry.fetch_for_land_check();
                continue;
            }
        };
        match message {
            Inbox::Summary(mut summary) => {
                // An actor's row says nothing of the remote: the watcher's stays.
                registry.complete(&mut summary);
                registry.patches.insert(summary.id.to_string(), summary);
            }
            Inbox::Remote(patch, url) => {
                if let Some(summary) = registry.patches.get_mut(&patch.to_string()) {
                    summary.remote_url = url;
                }
            }
            Inbox::RemoteTargets(reply) => {
                let _ = reply.send(registry.remote_targets());
            }
            Inbox::Asks(patch, asks) => {
                registry.asks.insert(patch, asks);
            }
            Inbox::Shape(patch, shape) => {
                registry.shapes.insert(patch, shape);
            }
            Inbox::Workdir(patch, workdir, base) => {
                registry.workdirs.insert(patch, workdir);
                if let Some(base) = base {
                    registry.bases.insert(patch, base);
                }
            }
            Inbox::Stuck(patch, error) => {
                if let Some(summary) = registry.patches.get_mut(&patch.to_string()) {
                    summary.stuck = Some(Stuck { error });
                }
            }
            Inbox::ConductorStuck(patch, error) => match error {
                Some(error) => {
                    registry.conductors_stuck.insert(patch, error);
                }
                None => {
                    registry.conductors_stuck.remove(&patch);
                }
            },
            Inbox::Ended(patch, log) => registry.ended(patch, log),
            Inbox::List(reply) => {
                let _ = reply.send(registry.listed());
            }
            Inbox::Shown(mut row, reply) => {
                registry.complete(&mut row);
                let _ = reply.send(registry.shown(row));
            }
            Inbox::Start(params, starter, reply) => registry.check(params, starter, reply),
            Inbox::Checked(checked, reply) => {
                let _ = reply.send(registry.open(*checked).await);
            }
            Inbox::Get(patch, reply) => {
                let _ = reply.send(registry.view(patch));
            }
            Inbox::Handoff(patch, run, reply) => {
                let _ = reply.send(registry.handoff_paths(patch, &run));
            }
            Inbox::Diff(params, reply) => registry.diff(params, reply),
            Inbox::TerminalInput(params, reply) => registry.terminal_input(params, reply),
            Inbox::TerminalResize(params, reply) => registry.terminal_resize(params, reply),
            Inbox::TerminalOpen(params, reply) => registry.terminal_open(params, reply),
            Inbox::TerminalClose(params, reply) => registry.terminal_close(params, reply),
            Inbox::ShellExited(patch, terminal) => registry.shell_exited(patch, terminal),
            Inbox::AskList(reply) => {
                let _ = reply.send(registry.ask_list());
            }
            Inbox::Answer(answer, reply) => registry.answer(answer, reply),
            Inbox::Answered(ask, recorded) => registry.answered(ask, recorded),
            Inbox::IssueToken(token, caller, calls) => {
                registry.tokens.issue(token, caller, calls);
            }
            Inbox::RetireToken(token) => registry.tokens.retire(&token),
            Inbox::Caller(token, reply) => {
                let _ = reply.send(registry.tokens.caller(&token));
            }
            Inbox::Hook(token, params, reply) => {
                registry.tokens.hook(token.as_ref(), params, reply);
            }
            Inbox::Subscribe(connection, subscriber, reply) => {
                let known = registry.known(&subscriber);
                if known.is_ok() {
                    registry.subscribe(connection, subscriber);
                }
                let _ = reply.send(known);
            }
            Inbox::Unsubscribe(connection, topics, reply) => {
                registry.unsubscribe(connection, &topics);
                let _ = reply.send(());
            }
            Inbox::Interrupt(params, actor, reply) => registry.interrupt(params, actor, reply),
            Inbox::Rename(params, by, reply) => registry.rename(params, by, reply),
            Inbox::ParentNote(parent, note) => registry.note_parent(parent, note),
            Inbox::Pause(patch, by, reply) => registry.pause(patch, by, reply),
            Inbox::Resume(patch, by, reply) => registry.resume(patch, by, reply),
            Inbox::Close(params, actor, reply) => registry.close(params, actor, reply),
            Inbox::CloseChecked(params, actor, reply) => {
                registry.close_checked(params, actor, reply)
            }
            Inbox::Reopen(patch, by, reply) => registry.reopen(patch, by, reply),
            Inbox::Fetched(patches, fetches) => {
                registry.fetches.log(fetches);
                registry.check_landed(patches);
            }
            Inbox::Landed(patch) => {
                registry.landed.insert(patch);
            }
            Inbox::Forget(patch, reply) => registry.forget(patch, reply),
            Inbox::Proceed(patch, proceeding, reply) => registry.proceed(patch, proceeding, reply),
            Inbox::MainConductor(command) => registry.main_conductor(command),
            Inbox::MainTerminal(terminal, run) => {
                registry.main_terminals.insert(terminal, run);
            }
            Inbox::Shutdown(done) => {
                watcher.abort();
                registry.stop().await;
                // Every actor has ended, so the notes' files are nobody else's.
                // Those that waited for an actor's end came first.
                let mut notes = registry.deferred_notes();
                notes.extend(refuse_unread(&mut inbox));
                for (parent, note) in notes {
                    registry.keep_note(parent, note);
                }
                let _ = done.send(());
                return;
            }
        }
        registry.publish();
        awake.keep(registry.working());
    }
}

impl Registry {
    /// Whether any run is working: an actor carries its unpaused patch, it
    /// waits for or has a terminal, and no open ask is about it.
    fn working(&self) -> bool {
        self.live.keys().any(|patch| {
            let paused = self
                .patches
                .get(&patch.to_string())
                .is_some_and(|row| row.status == PatchStatus::Paused);
            let asks = self.asks.get(patch).map_or(&[][..], Vec::as_slice);
            !paused
                && self.shapes.get(patch).is_some_and(|shape| {
                    shape
                        .unfinished_runs()
                        .any(|run| asks.iter().all(|ask| ask.run.as_ref() != Some(run)))
                })
        })
    }

    /// Starts one actor for `patch`, with `first` already asked of it. The
    /// registry is the only place that spawns one: two would fight over the log.
    fn spawn_actor(&mut self, patch: PatchId, first: Option<Command>, log: Option<PatchLog>) {
        reap(&mut self.actors);
        let ending = Ending::new();
        let (commands, received) = mpsc::unbounded_channel();
        // A pause, a close, or an actor started for a terminal ends: what
        // comes meanwhile waits for it.
        let pausing = matches!(
            first,
            Some(Command::Pause(..) | Command::Close(..) | Command::Terminal(_))
        );
        let for_terminals = matches!(first, Some(Command::Terminal(_)));
        if let Some(first) = first {
            let _ = commands.send(first);
        }
        let wake = commands.downgrade();
        let actor = tokio::task::spawn_blocking({
            let (tools, ending) = (self.tools.clone(), ending.clone());
            move || actor::run(patch, &tools, ending, received, wake, (log, for_terminals))
        });
        self.actors
            .spawn(actor::outlive(patch, actor, self.tools.inbox.clone()));
        self.live.insert(
            patch,
            Live {
                commands,
                ending,
                pausing,
            },
        );
    }

    /// `patch` as the parent of a patch its Conductor starts, when it may start
    /// one. A Conductor's connection can outlast its patch, so one that is
    /// closed or not listed is refused.
    fn parent(&self, patch: PatchId) -> Result<Parent, RpcError> {
        // A row whose log couldn't be read names no repo, and its shape no parent.
        let known = self
            .patches
            .get(&patch.to_string())
            .filter(|row| !row.repo.is_empty());
        let (Some(row), Some(shape)) = (known, self.shapes.get(&patch)) else {
            return Err(refused(
                "Patchbay no longer lists this patch (it was forgotten, or its log can't be \
                 read), so its Conductor can't start patches: tell the person, who can"
                    .to_string(),
            ));
        };
        // One level, so patches can't multiply on their own (D53).
        if shape.parent.is_some() {
            return Err(refused(
                "this patch was started by another patch's Conductor, so its own can't \
                 start patches: tell the person, who can"
                    .to_string(),
            ));
        }
        if row.status == PatchStatus::Closed {
            return Err(refused(
                "this patch is closed, so its Conductor can't start patches: tell the \
                 person, who can"
                    .to_string(),
            ));
        }
        Ok(Parent {
            patch,
            repo: PathBuf::from(&row.repo),
        })
    }

    /// Checks a start off this task, which goes on answering meanwhile; a
    /// start that passes comes back as [`Inbox::Checked`].
    fn check(
        &mut self,
        params: PatchStart,
        (by, parent): (By, Option<PatchId>),
        reply: oneshot::Sender<Result<PatchId, RpcError>>,
    ) {
        if self.stopping {
            return drop(reply.send(Err(shutting_down())));
        }
        let parent = match parent.map(|parent| self.parent(parent)).transpose() {
            Ok(parent) => parent,
            Err(error) => return drop(reply.send(Err(error))),
        };
        reap(&mut self.checks);
        let (inbox, ending) = (self.tools.inbox.clone(), self.checks_ending.clone());
        self.checks.spawn(async move {
            let checked = tokio::task::spawn_blocking({
                let ending = ending.clone();
                move || opening::check(params, (by, parent), &ending)
            })
            .await
            .map_err(|error| internal(format!("the start broke: {error}")))
            .and_then(|checked| checked);
            // Cut off mid-read, a check finds no `claude`; the stop is the answer.
            if ending.asked() {
                return drop(reply.send(Err(shutting_down())));
            }
            match checked {
                Ok(checked) => {
                    // A stop waits for this, then answers `reply` in the inbox.
                    let _ = inbox.send(Inbox::Checked(Box::new(checked), reply));
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            }
        });
    }

    /// Names a checked start, opens it and carries it. One at a time, so two
    /// with one brief or one branch see each other's.
    async fn open(&mut self, checked: opening::Checked) -> Result<PatchId, RpcError> {
        if self.stopping {
            return Err(shutting_down());
        }
        let repo = checked.repo();
        let names: Vec<String> = self.patches.values().map(|p| p.name.clone()).collect();
        let branches: Vec<String> = self
            .patches
            .values()
            .filter(|p| p.repo == repo)
            .map(|p| p.branch.clone())
            .collect();
        let open: Vec<OpenPatch> = self
            .patches
            .values()
            .filter(|p| p.repo == repo && p.status != PatchStatus::Closed)
            .map(|p| OpenPatch {
                name: p.name.clone(),
                branch: p.branch.clone(),
                workdir: PathBuf::from(&p.workdir),
            })
            .collect();
        let data = self.tools.data.clone();
        let opened = tokio::task::spawn_blocking(move || {
            let taken = Taken {
                names: &names,
                branches: &branches,
                open: &open,
            };
            opening::open(&data, checked, taken)
        })
        .await
        .map_err(|error| internal(format!("the start broke: {error}")))??;
        let (opened, shape, log) = opened;
        let patch = opened.id;
        self.patches.insert(patch.to_string(), opened);
        self.shapes.insert(patch, shape);
        self.spawn_actor(patch, None, Some(log));
        Ok(patch)
    }

    /// Puts what is known of the patch's remote on a row that lacks it.
    fn complete(&self, summary: &mut PatchSummary) {
        if let Some(known) = self.patches.get(&summary.id.to_string()) {
            summary.remote_url.clone_from(&known.remote_url);
        }
    }

    /// The patches whose remote is looked up: every one the daemon can read.
    fn remote_targets(&self) -> Vec<remote::Target> {
        self.patches
            .values()
            .filter(|summary| !summary.repo.is_empty())
            .map(|summary| remote::Target {
                patch: summary.id,
                repo: PathBuf::from(&summary.repo),
            })
            .collect()
    }

    fn row(&self, patch: PatchId) -> Result<PatchSummary, RpcError> {
        self.patches
            .get(&patch.to_string())
            .cloned()
            .ok_or_else(|| RpcError {
                code: code::INVALID_PARAMS,
                message: format!("no such patch {patch}"),
                data: None,
            })
    }

    /// Gets a child's note to `parent`'s Conductor: through its actor, which
    /// owns the notes' file while it lives.
    fn note_parent(&mut self, parent: PatchId, note: String) {
        match self.live.get(&parent) {
            Some(live) if live.pausing => self.defer(parent, Deferred::ParentNote(note)),
            Some(live) => {
                // The actor is already gone; its end is on its way here.
                if let Err(mpsc::error::SendError(Command::Note(note))) =
                    live.commands.send(Command::Note(note))
                {
                    self.defer(parent, Deferred::ParentNote(note));
                }
            }
            None => self.keep_note(parent, note),
        }
    }

    /// Takes the notes that still wait for their parent's actor to end.
    fn deferred_notes(&mut self) -> Vec<(PatchId, String)> {
        let mut notes = Vec::new();
        for (parent, waiting) in &mut self.deferred {
            for deferred in std::mem::take(waiting) {
                match deferred {
                    Deferred::ParentNote(note) => notes.push((*parent, note)),
                    other => waiting.push(other),
                }
            }
        }
        notes
    }

    /// Writes a note for `parent`, which has no actor, unless it is closed or
    /// forgotten: those get none.
    fn keep_note(&self, parent: PatchId, note: String) {
        let open = self
            .patches
            .get(&parent.to_string())
            .is_some_and(|row| row.status != PatchStatus::Closed);
        if open {
            Queue::of_patch(&self.tools.data, parent).add([note]);
        }
    }

    fn pause(&mut self, patch: PatchId, by: By, reply: Reply) {
        if self.stopping {
            return refuse(reply, shutting_down());
        }
        let summary = match self.row(patch) {
            Ok(summary) => summary,
            Err(error) => return refuse(reply, error),
        };
        match self.live.get_mut(&patch) {
            Some(live) if live.pausing => self.defer(patch, Deferred::Pause(by, reply)),
            Some(live) => match live.commands.send(Command::Pause(by, reply)) {
                Ok(()) => {
                    live.pausing = true;
                    // After the command is sent: the carry returns, finds it and records it.
                    live.ending.end();
                }
                // The actor is already gone; its end is on its way here.
                Err(mpsc::error::SendError(Command::Pause(by, reply))) => {
                    self.defer(patch, Deferred::Pause(by, reply));
                }
                Err(_) => {}
            },
            // Stuck: no actor holds the log, so one is started to record the pause.
            None if summary.stuck.is_some() => {
                self.spawn_actor(patch, Some(Command::Pause(by, reply)), None);
            }
            None => {
                let _ = reply.send(Ok(summary));
            }
        }
    }

    /// Hands an interrupt to the patch's actor, whose live run takes it; one
    /// with nothing to interrupt is refused at once.
    fn interrupt(&mut self, params: PatchInterrupt, (by, via): (By, Via), reply: AnswerReply) {
        if self.stopping {
            return drop(reply.send(Err(shutting_down())));
        }
        if let Err(error) = self.interruptible(params.patch, params.run.as_ref()) {
            return drop(reply.send(Err(error)));
        }
        let interrupt = LiveInterrupt {
            run: params.run,
            by,
            via,
            reply,
        };
        let unsent = match self.live.get(&params.patch) {
            Some(live) if !live.pausing => {
                match live.commands.send(Command::Interrupt(interrupt)) {
                    Err(mpsc::error::SendError(Command::Interrupt(interrupt))) => interrupt,
                    _ => return,
                }
            }
            // No actor, or one on its way out: no run of the patch's is live.
            _ => interrupt,
        };
        let _ = unsent.reply.send(Err(run_not_live(unsent.run)));
    }

    /// Whether the patch has a live run, `run` if one is named, with a turn
    /// to interrupt: a shell step has none (D37).
    fn interruptible(&self, patch: PatchId, run: Option<&RunKey>) -> Result<(), RpcError> {
        let view = self.view(patch)?;
        let mut live = view
            .steps
            .iter()
            .flat_map(|step| step.runs.iter().map(move |live| (step.kind, live)))
            // A pending one may wait for a turn of the Conductor's, which its
            // actor knows of, and which is what there is to interrupt.
            .filter(|(kind, live)| {
                live.state == RunState::Live
                    || (live.state == RunState::Pending && *kind != StepKind::Shell)
            })
            .filter(|(_, live)| run.is_none_or(|run| live.key == *run))
            .peekable();
        if live.peek().is_none() {
            return Err(run_not_live(run.cloned()));
        }
        if live.all(|(kind, _)| kind == StepKind::Shell) {
            return Err(refused(
                "a shell step has no turn to interrupt: pause the patch to stop it".to_string(),
            ));
        }
        Ok(())
    }

    fn resume(&mut self, patch: PatchId, by: By, reply: Reply) {
        if self.stopping {
            return refuse(reply, shutting_down());
        }
        let summary = match self.row(patch) {
            Ok(summary) => summary,
            Err(error) => return refuse(reply, error),
        };
        match self.live.get(&patch) {
            Some(live) if live.pausing => self.defer(patch, Deferred::Resume(by, reply)),
            // Started for an answer, or ending after refusing one: the actor
            // records it, and one that ends on it says so in its end.
            Some(live) if summary.status == PatchStatus::Paused => {
                if let Err(mpsc::error::SendError(Command::Resume(by, reply))) =
                    live.commands.send(Command::Resume(by, reply))
                {
                    // The actor is already gone; its end is on its way here.
                    self.defer(patch, Deferred::Resume(by, reply));
                }
            }
            // Carried and not paused: nothing to resume, and never a second actor.
            Some(_) => {
                let _ = reply.send(Ok(summary));
            }
            None if summary.stuck.is_some() || summary.status != PatchStatus::Closed => {
                if let Some(row) = self.patches.get_mut(&patch.to_string()) {
                    row.stuck = None;
                }
                self.spawn_actor(patch, Some(Command::Resume(by, reply)), None);
            }
            None => {
                let _ = reply.send(Ok(summary));
            }
        }
    }

    /// Closes `patch`: its actor answers the open `next` ask with the Close,
    /// or closes it with no ask, and ends the live run. A delete is first
    /// checked for unfinished work off this task, so one refused for it
    /// leaves the run going and a stuck patch stuck.
    fn close(&mut self, params: PatchClose, actor: (By, Via), reply: Reply) {
        let summary = match self.closable(params.patch, params.cleanup) {
            Ok(summary) => summary,
            Err(error) => return refuse(reply, error),
        };
        let workdir = match self.workdirs.get(&params.patch) {
            Some(workdir) if params.cleanup == Cleanup::Delete && !params.confirm => {
                workdir.clone()
            }
            _ => return self.close_checked(params, actor, reply),
        };
        reap(&mut self.checks);
        let reused = self
            .shapes
            .get(&params.patch)
            .is_some_and(|shape| shape.reused_branch);
        let (inbox, ending) = (self.tools.inbox.clone(), self.checks_ending.clone());
        self.checks.spawn(async move {
            let checked = tokio::task::spawn_blocking(move || {
                let repo = Path::new(&summary.repo);
                let branch = Branch::new(summary.branch);
                if reused {
                    GitCli.unfinished_work_keeping_branch(repo, &workdir, &branch)
                } else {
                    GitCli.unfinished_work(repo, &workdir, &branch)
                }
            })
            .await;
            // A stop came meanwhile: the inbox is no longer read.
            if ending.asked() {
                return refuse(reply, shutting_down());
            }
            match checked {
                Ok(Ok(None)) => {
                    let _ = inbox.send(Inbox::CloseChecked(params, actor, reply));
                }
                Ok(Ok(Some(work))) => refuse(reply, unfinished_work(&work)),
                Ok(Err(error)) => refuse(reply, internal(error.to_string())),
                Err(error) => refuse(reply, internal(format!("the close broke: {error}"))),
            }
        });
    }

    /// The row of `patch`, if a close may be sent to it: an open patch, or a
    /// closed one whose workdir is still there and `cleanup` deletes.
    fn closable(&self, patch: PatchId, cleanup: Cleanup) -> Result<PatchSummary, RpcError> {
        if self.stopping {
            return Err(shutting_down());
        }
        let summary = self.row(patch)?;
        // Closed already, its cleanup perhaps still running: nothing to close.
        if summary.status == PatchStatus::Closed {
            let kept = self
                .workdirs
                .get(&patch)
                .is_some_and(|workdir| workdir.exists());
            if cleanup != Cleanup::Delete || !kept {
                return Err(refused("the patch is closed".to_string()));
            }
        }
        Ok(summary)
    }

    /// Sends a close that needs no more checks to `patch`'s actor.
    fn close_checked(&mut self, params: PatchClose, actor: (By, Via), reply: Reply) {
        // Checked off this task: the patch may have closed meanwhile.
        if let Err(error) = self.closable(params.patch, params.cleanup) {
            return refuse(reply, error);
        }
        let patch = params.patch;
        match self.live.get_mut(&patch) {
            Some(live) if live.pausing => self.defer(patch, Deferred::Close(params, actor, reply)),
            Some(live) => match live.commands.send(Command::Close(params, actor, reply)) {
                Ok(()) => {
                    live.pausing = true;
                    // After the command is sent: the carry returns, finds it and records it.
                    live.ending.end_for_close();
                }
                // The actor is already gone; its end is on its way here.
                Err(mpsc::error::SendError(Command::Close(params, actor, reply))) => {
                    self.defer(patch, Deferred::Close(params, actor, reply));
                }
                Err(_) => {}
            },
            // Paused or stuck: no actor holds the log, so one is started to record it.
            None => {
                if let Some(row) = self.patches.get_mut(&patch.to_string()) {
                    row.stuck = None;
                }
                self.spawn_actor(patch, Some(Command::Close(params, actor, reply)), None);
            }
        }
    }

    /// Forgets `patch`: removes its log, recordings and restore points, and
    /// lists it no more. Only a closed patch whose workdir is gone.
    fn forget(&mut self, patch: PatchId, reply: oneshot::Sender<Result<Empty, RpcError>>) {
        let _ = reply.send(self.forgotten(patch).map(|()| Empty {}));
    }

    fn forgotten(&mut self, patch: PatchId) -> Result<(), RpcError> {
        if self.stopping {
            return Err(shutting_down());
        }
        let summary = self.row(patch)?;
        if summary.status != PatchStatus::Closed || self.live.contains_key(&patch) {
            return Err(refused("only a closed patch can be forgotten".to_string()));
        }
        if self
            .workdirs
            .get(&patch)
            .is_some_and(|workdir| workdir.exists())
        {
            return Err(refused(
                "its workdir is still there: close it with delete first".to_string(),
            ));
        }
        self.forget_files(patch, Path::new(&summary.repo))
            .map_err(|error| internal(format!("couldn't forget {patch}: {error:#}")))?;
        self.drop_rows(patch);
        Ok(())
    }

    /// Removes what `patch` left on disk: its recordings, restore points and,
    /// last, its folder with the log.
    fn forget_files(&self, patch: PatchId, repo: &Path) -> anyhow::Result<()> {
        let folder = self.tools.data.join("patches").join(patch.to_string());
        let log = fs::read_to_string(folder.join("log.jsonl")).unwrap_or_default();
        for line in log.lines() {
            let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if event["type"] != "TerminalStarted" && event["type"] != "TerminalOpened" {
                continue;
            }
            if let Ok(terminal) = serde_json::from_value(event["terminal"].clone()) {
                self.tools.recordings.remove(terminal);
            }
        }
        match common_dir(repo) {
            Ok(git_dir) => remove_restore_points(&git_dir, &patch)?,
            // A repo deleted, or no longer a git repo, took its restore points with it.
            Err(GitError::NotARepo { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        match fs::remove_dir_all(folder) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    fn drop_rows(&mut self, patch: PatchId) {
        self.patches.remove(&patch.to_string());
        self.asks.remove(&patch);
        self.shapes.remove(&patch);
        self.conductors_stuck.remove(&patch);
        self.workdirs.remove(&patch);
        self.bases.remove(&patch);
    }

    /// Reopens `patch`; its actor, started if it has none, records it and
    /// waits on the `next` ask it opens.
    fn reopen(&mut self, patch: PatchId, by: By, reply: Reply) {
        if self.stopping {
            return refuse(reply, shutting_down());
        }
        if let Some(error) = self.unreadable_closed.get(&patch) {
            return refuse(reply, refused(format!("its log no longer loads: {error}")));
        }
        match self.row(patch) {
            Err(error) => return refuse(reply, error),
            // Refused at once, not after the live run its actor carries ends.
            Ok(summary) if summary.status != PatchStatus::Closed => {
                return refuse(reply, refused(PatchError::PatchNotClosed.to_string()));
            }
            Ok(_) => {}
        }
        match self.live.get(&patch) {
            Some(live) if live.pausing => self.defer(patch, Deferred::Reopen(by, reply)),
            Some(live) => {
                if let Err(mpsc::error::SendError(Command::Reopen(by, reply))) =
                    live.commands.send(Command::Reopen(by, reply))
                {
                    self.defer(patch, Deferred::Reopen(by, reply));
                }
            }
            None => self.spawn_actor(patch, Some(Command::Reopen(by, reply)), None),
        }
    }

    /// Gives a patch its title: its actor, started if it has none, records it,
    /// whether or not a run is live.
    fn rename(&mut self, params: PatchRename, by: By, reply: Reply) {
        if self.stopping {
            return refuse(reply, shutting_down());
        }
        let PatchRename { patch, title } = params;
        match self.row(patch) {
            Err(error) => return refuse(reply, error),
            Ok(summary) if summary.status == PatchStatus::Closed => {
                return refuse(reply, refused(PatchError::PatchClosed.to_string()));
            }
            Ok(_) => {}
        }
        let rename = Rename { title, by, reply };
        match self.live.get(&patch) {
            Some(live) if live.pausing => self.defer(patch, Deferred::Rename(patch, rename)),
            Some(live) => {
                if let Err(mpsc::error::SendError(Command::Rename(rename))) =
                    live.commands.send(Command::Rename(rename))
                {
                    self.defer(patch, Deferred::Rename(patch, rename));
                }
            }
            None => self.spawn_actor(patch, Some(Command::Rename(rename)), None),
        }
    }

    /// Sends `patch`'s finished phase its next message: its actor, started if it has none,
    /// records it and carries the new run on.
    fn proceed(&mut self, patch: PatchId, proceeding: Proceeding, reply: Reply) {
        if self.stopping {
            return refuse(reply, shutting_down());
        }
        match self.row(patch) {
            Err(error) => return refuse(reply, error),
            Ok(summary) if summary.status == PatchStatus::Closed => {
                return refuse(reply, refused(PatchError::PatchClosed.to_string()));
            }
            // Refused at once, not after the live run its actor carries ends.
            Ok(summary) if summary.status != PatchStatus::Finished => {
                return refuse(reply, refused(PatchError::NotFinished.to_string()));
            }
            Ok(_) => {}
        }
        match self.live.get(&patch) {
            Some(live) if live.pausing => self.defer(patch, Deferred::Proceed(proceeding, reply)),
            Some(live) => {
                if let Err(mpsc::error::SendError(Command::Proceed(proceeding, reply))) =
                    live.commands.send(Command::Proceed(proceeding, reply))
                {
                    self.defer(patch, Deferred::Proceed(proceeding, reply));
                }
            }
            None => self.spawn_actor(patch, Some(Command::Proceed(proceeding, reply)), None),
        }
    }

    /// Sends `command` to the main Conductor's task, started if it has none.
    fn main_conductor(&mut self, command: MainCommand) {
        if self.stopping {
            return command.refuse(shutting_down());
        }
        self.main_conductor
            .get_or_insert_with(|| main_conductor::start(&self.tools))
            .send(command);
    }

    /// Has `patch`'s actor open a shell tab; a client asks for no other kind.
    fn terminal_open(
        &mut self,
        params: TerminalOpen,
        reply: oneshot::Sender<Result<TerminalOpenedResult, RpcError>>,
    ) {
        let refusal = if params.kind != TerminalKind::Shell {
            Some(invalid(
                "only a shell tab is opened by a client".to_string(),
            ))
        } else {
            match self.row(params.patch) {
                Err(error) => Some(error),
                Ok(summary) if summary.status == PatchStatus::Closed => {
                    Some(invalid(PatchError::PatchClosed.to_string()))
                }
                Ok(_) => None,
            }
        };
        match refusal {
            Some(error) => drop(reply.send(Err(error))),
            None => self.send_terminal(params.patch, TabCommand::Open(reply)),
        }
    }

    /// Has the patch that has `terminal` close it, if it is an open shell tab.
    fn terminal_close(
        &mut self,
        params: TerminalClose,
        reply: oneshot::Sender<Result<Empty, RpcError>>,
    ) {
        let terminal = params.terminal;
        let found = self.shapes.iter().find_map(|(patch, shape)| {
            shape
                .patch_terminal(terminal)
                .map(|tab| (*patch, tab.kind, tab.closed.is_some()))
        });
        let error = match found {
            _ if self.main_terminals.contains_key(&terminal) => invalid(
                "the main Conductor's terminal isn't closed by a client: use conductor.close"
                    .to_string(),
            ),
            Some((_, TerminalKind::Conductor, _)) => {
                invalid("the Conductor's terminal isn't closed by a client".to_string())
            }
            Some((_, _, true)) => RpcError {
                code: code::TERMINAL_ENDED,
                message: format!("terminal {terminal} has ended"),
                data: Some(ErrorData::TerminalEnded { terminal }),
            },
            Some((patch, _, false)) => {
                return self.send_terminal(patch, TabCommand::Close(terminal, reply));
            }
            None if self.run_of(terminal) != RunOf::None => invalid(format!(
                "terminal {terminal} is a run's: it ends with its run"
            )),
            None => RpcError {
                code: code::UNKNOWN_TERMINAL,
                message: format!("no terminal {terminal}"),
                data: Some(ErrorData::UnknownTerminal { terminal }),
            },
        };
        let _ = reply.send(Err(error));
    }

    /// Records a shell tab's own end; a stopping daemon leaves that to the next.
    fn shell_exited(&mut self, patch: PatchId, terminal: TerminalId) {
        let open = self
            .shapes
            .get(&patch)
            .and_then(|shape| shape.patch_terminal(terminal))
            .is_some_and(|tab| tab.closed.is_none());
        if open && !self.stopping {
            self.send_terminal(patch, TabCommand::Exited(terminal));
        }
    }

    /// Sends `command` to `patch`'s actor, starting one if the patch has none.
    fn send_terminal(&mut self, patch: PatchId, command: TabCommand) {
        if self.stopping {
            return command.refuse(shutting_down());
        }
        if let Err(error) = self.row(patch) {
            return command.refuse(error);
        }
        match self.live.get(&patch) {
            Some(live) if live.pausing => self.defer(patch, Deferred::Terminal(command)),
            Some(live) => {
                if let Err(mpsc::error::SendError(Command::Terminal(command))) =
                    live.commands.send(Command::Terminal(command))
                {
                    self.defer(patch, Deferred::Terminal(command));
                }
            }
            // A stuck patch stays listed stuck: its shell is how it gets fixed.
            None => self.spawn_actor(patch, Some(Command::Terminal(command)), None),
        }
    }

    /// Which run has `terminal`: the host only knows live interactive ones.
    fn run_of(&self, terminal: TerminalId) -> RunOf {
        if let Some(run) = self.main_terminals.get(&terminal) {
            return *run;
        }
        self.shapes
            .values()
            .map(|shape| shape.run_of(terminal))
            .find(|run| *run != RunOf::None)
            .unwrap_or(RunOf::None)
    }

    /// Types into a terminal off this task: a write blocks while the program
    /// doesn't read.
    fn terminal_input(
        &self,
        params: TerminalInput,
        reply: oneshot::Sender<Result<Empty, RpcError>>,
    ) {
        let (host, run) = (self.tools.terminals.clone(), self.run_of(params.terminal));
        let (escapes, typed) = (self.tools.escapes.clone(), self.tools.typed.clone());
        tokio::task::spawn_blocking(move || {
            let to = (&*host, &escapes, &typed);
            let sent = terminals::input(to, run, params.terminal, &params.bytes);
            let _ = reply.send(sent.map(|()| Empty {}));
        });
    }

    /// Resizes a terminal off this task: a PTY's resize waits for its
    /// terminal's lock, which a blocked write holds.
    fn terminal_resize(
        &self,
        params: TerminalResize,
        reply: oneshot::Sender<Result<Empty, RpcError>>,
    ) {
        let (host, run) = (self.tools.terminals.clone(), self.run_of(params.terminal));
        let size = pb_pty::TerminalSize {
            rows: params.rows,
            columns: params.columns,
        };
        tokio::task::spawn_blocking(move || {
            let sized = terminals::resize(&*host, run, params.terminal, size);
            let _ = reply.send(sized.map(|()| Empty {}));
        });
    }

    /// One patch in full: its row, steps, runs and open asks.
    fn view(&self, patch: PatchId) -> Result<PatchView, RpcError> {
        let summary = self.shown(self.row(patch)?);
        let asks = self.asks.get(&patch).cloned().unwrap_or_default();
        let shape = self.shapes.get(&patch).cloned().unwrap_or_default();
        Ok(rows::view(summary, &shape, asks))
    }

    /// Where a done run's valid handoff may be: in the workdir, else in the
    /// copy kept when the workdir was deleted (D24). Only paths: the caller
    /// reads them, so this task never touches the disk.
    fn handoff_paths(&self, patch: PatchId, run: &RunKey) -> Result<Vec<PathBuf>, RpcError> {
        self.row(patch)?;
        let Some(handoff) = self
            .shapes
            .get(&patch)
            .and_then(|shape| shape.handoffs.get(run))
        else {
            return Err(refused(format!("patch {patch} has no run {run}")));
        };
        let Some(path) = handoff else {
            return Err(refused(format!("run {run} has no handoff")));
        };
        let mut paths = vec![path.clone()];
        if let Some(name) = path.file_name() {
            let kept = self.tools.data.join("patches").join(patch.to_string());
            paths.push(kept.join("handoffs").join(name));
        }
        Ok(paths)
    }

    /// A run's or the phase's diff, read off this task: git takes a while.
    fn diff(&self, params: PatchDiff, reply: oneshot::Sender<Result<DiffView, RpcError>>) {
        let span = self.row(params.patch).and_then(|row| {
            let private = RepoRestorePoints::of_patch(&self.tools.data, params.patch);
            if params.base {
                if params.run.is_some() {
                    return Err(RpcError {
                        code: code::INVALID_PARAMS,
                        message: "a final diff takes no run".to_string(),
                        data: None,
                    });
                }
                return Ok(diff::Span::final_diff(
                    self.bases.get(&params.patch).cloned(),
                    PathBuf::from(&row.workdir),
                    private.private_git_dir,
                ));
            }
            let shape = self.shapes.get(&params.patch);
            let points = shape.map_or(&[][..], |shape| &shape.restore_points[..]);
            diff::Span::new(
                points,
                params.run.as_ref(),
                PathBuf::from(&row.workdir),
                private.private_git_dir,
            )
        });
        match span {
            Ok(span) => {
                tokio::task::spawn_blocking(move || {
                    let _ = reply.send(span.read());
                });
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    /// Whether every `patch:<id>` topic `subscriber` names is a patch.
    fn known(&self, subscriber: &Subscriber) -> Result<(), RpcError> {
        subscriber
            .patch_ids
            .iter()
            .try_for_each(|patch| self.row(*patch).map(drop))
    }

    /// `row` as clients see it. A paused or closed patch has no Conductor,
    /// though word that it went may still be on its way.
    fn shown(&self, mut row: PatchSummary) -> PatchSummary {
        let kept = !matches!(row.status, PatchStatus::Paused | PatchStatus::Closed);
        if row.stuck.is_none() && kept {
            let error = self.conductors_stuck.get(&row.id);
            row.stuck = error.map(|error| Stuck {
                error: error.clone(),
            });
        }
        row
    }

    /// Every row, as clients see it.
    fn listed(&self) -> Vec<PatchSummary> {
        let rows = self.patches.values().cloned();
        rows.map(|row| self.shown(row)).collect()
    }

    /// Every open ask, patch by patch.
    fn ask_list(&self) -> Vec<AskView> {
        self.patches
            .values()
            .filter_map(|summary| self.asks.get(&summary.id))
            .flatten()
            .cloned()
            .collect()
    }

    /// Starts pushing to `subscriber`, its snapshots first.
    fn subscribe(&mut self, connection: ConnectionId, subscriber: Subscriber) {
        let (current_patches, current_asks) = (self.listed(), self.ask_list());
        let slot = self.subscribers.entry(connection).or_default();
        if let Some(patches) = subscriber.patches {
            patches.send_replace(Some(current_patches));
            slot.patches = Some(patches);
        }
        if let Some(asks) = subscriber.asks {
            asks.send_replace(Some(current_asks));
            slot.asks = Some(asks);
        }
        if subscriber.patch_views.is_some() {
            slot.patch_views = subscriber.patch_views;
        }
        slot.patch_ids.extend(subscriber.patch_ids);
        let ids = slot.patch_ids.clone();
        let current = self.views_of(&ids);
        if let Some(views) = self
            .subscribers
            .get(&connection)
            .and_then(|slot| slot.patch_views.as_ref())
        {
            // A fresh snapshot of every patch topic, also of one it already had.
            views.send_replace(current);
        }
    }

    /// Stops pushing `topics` to `connection`. A topic it never had is left alone.
    fn unsubscribe(&mut self, connection: ConnectionId, topics: &[Topic]) {
        let Some(slot) = self.subscribers.get_mut(&connection) else {
            return;
        };
        for topic in topics {
            match topic {
                Topic::Patches => slot.patches = None,
                Topic::Asks => slot.asks = None,
                Topic::Patch(patch) => {
                    slot.patch_ids.remove(patch);
                }
                _ => {}
            }
        }
        let ids = slot.patch_ids.clone();
        let current = self.views_of(&ids);
        if let Some(views) = self
            .subscribers
            .get(&connection)
            .and_then(|slot| slot.patch_views.as_ref())
        {
            // The views of the topics left replace the ones sent before.
            views.send_replace(current);
        }
    }

    /// The views of the patches in `ids` that are listed.
    fn views_of(&self, ids: &HashSet<PatchId>) -> HashMap<PatchId, PatchView> {
        ids.iter()
            .filter_map(|patch| Some((*patch, self.view(*patch).ok()?)))
            .collect()
    }

    /// Pushes a snapshot to every subscriber of a topic that changed since the last push.
    fn publish(&mut self) {
        // A connection that hung up dropped its receivers.
        for subscriber in self.subscribers.values_mut() {
            subscriber.patches.take_if(|sender| sender.is_closed());
            subscriber.asks.take_if(|sender| sender.is_closed());
            if subscriber
                .patch_views
                .take_if(|sender| sender.is_closed())
                .is_some()
            {
                subscriber.patch_ids.clear();
            }
        }
        self.subscribers.retain(|_, subscriber| {
            subscriber.patches.is_some()
                || subscriber.asks.is_some()
                || subscriber.patch_views.is_some()
        });
        let patches = self.listed();
        if patches != self.pushed_patches {
            for sender in self.subscribers.values().filter_map(|s| s.patches.as_ref()) {
                sender.send_replace(Some(patches.clone()));
            }
            self.pushed_patches = patches;
        }
        for subscriber in self.subscribers.values() {
            if let Some(views) = &subscriber.patch_views {
                // Latest wins: a patch's view goes out only when it differs from the last one.
                let current = self.views_of(&subscriber.patch_ids);
                views.send_if_modified(|pushed| {
                    let changed = *pushed != current;
                    if changed {
                        *pushed = current;
                    }
                    changed
                });
            }
        }
        let asks = self.ask_list();
        if asks != self.pushed_asks {
            for sender in self.subscribers.values().filter_map(|s| s.asks.as_ref()) {
                sender.send_replace(Some(asks.clone()));
            }
            self.pushed_asks = asks;
        }
    }

    /// A client answers `ask`. The first answer is forwarded to the patch;
    /// one that arrives while it is in flight waits for its reply, which is
    /// at once, never after the run the answer starts.
    fn answer(&mut self, answer: Answer, reply: AnswerReply) {
        if self.stopping {
            return drop(reply.send(Err(shutting_down())));
        }
        let ask = answer.params.ask;
        let Some(patch) = self.patch_of(ask) else {
            return drop(reply.send(Err(ask_closed(ask))));
        };
        if let Some(own) = answer.conductor
            && let Err(error) = conductor::on_own(patch, own)
        {
            return drop(reply.send(Err(error)));
        }
        if let Some(answering) = self.answering.get_mut(&ask) {
            answering.waiting.push((answer, reply));
            return;
        }
        self.answering.insert(ask, Answering::default());
        // The actor's result passes through a task that tells the registry first.
        let (send, receive) = oneshot::channel();
        let inbox = self.tools.inbox.clone();
        tokio::spawn(async move {
            let result = receive.await.unwrap_or_else(|_| Err(shutting_down()));
            let _ = inbox.send(Inbox::Answered(ask, result.is_ok()));
            let _ = reply.send(result);
        });
        self.forward(patch, answer, send);
    }

    /// Sends the answer to `patch`'s actor, starting one if the patch has none.
    fn forward(&mut self, patch: PatchId, answer: Answer, send: AnswerReply) {
        // Deferred until a stop ended the actor it waited for.
        if self.stopping {
            return drop(send.send(Err(shutting_down())));
        }
        match self.live.get(&patch) {
            // Waits for the pause's actor to let go of its log.
            Some(live) if live.pausing => self.defer(patch, Deferred::Answer(answer, send)),
            Some(live) => {
                if let Err(mpsc::error::SendError(Command::Answer(answer, send))) =
                    live.commands.send(Command::Answer(answer, send))
                {
                    // The actor is already gone; its end is on its way here.
                    self.defer(patch, Deferred::Answer(answer, send));
                }
            }
            // Paused or stuck: no actor holds the log, so one is started to record it.
            None => {
                if let Some(row) = self.patches.get_mut(&patch.to_string()) {
                    row.stuck = None;
                }
                self.spawn_actor(patch, Some(Command::Answer(answer, send)), None);
            }
        }
    }

    /// The answer in flight for `ask` got its reply. Recorded, the answers that
    /// waited find the ask closed; refused, the next one gets its turn.
    fn answered(&mut self, ask: AskId, recorded: bool) {
        // Refused on a paused patch, the actor may end: it answers what races
        // its end, and the registry learns how it ended from its end.
        let answering = self.answering.remove(&ask).unwrap_or_default();
        for (answer, reply) in answering.waiting {
            if recorded {
                let _ = reply.send(Err(ask_closed(ask)));
            } else {
                self.answer(answer, reply);
            }
        }
    }

    /// The patch `ask` is open on.
    fn patch_of(&self, ask: AskId) -> Option<PatchId> {
        self.asks
            .iter()
            .find(|(_, asks)| asks.iter().any(|open| open.id == ask))
            .map(|(patch, _)| *patch)
    }

    fn defer(&mut self, patch: PatchId, ask: Deferred) {
        self.deferred.entry(patch).or_default().push(ask);
    }

    /// `patch`'s actor ended: what waited for that happens now. One that
    /// ended on a patch left to carry handed over its `log`, and is followed
    /// by another, which gets the log and what waited, so a pause that
    /// waited pauses it.
    fn ended(&mut self, patch: PatchId, log: Option<PatchLog>) {
        self.live.remove(&patch);
        // Its Conductor went with it.
        self.conductors_stuck.remove(&patch);
        let landed = self.landed.remove(&patch) && log.is_none();
        if landed {
            // What waited is answered below, and finds the patch gone.
            self.forget_landed(patch);
        } else if let Some(log) = log
            && !self.stopping
        {
            self.spawn_actor(patch, None, Some(log));
        }
        for ask in self.deferred.remove(&patch).unwrap_or_default() {
            match ask {
                Deferred::Pause(by, reply) => self.pause(patch, by, reply),
                Deferred::Resume(by, reply) => self.resume(patch, by, reply),
                Deferred::Close(params, actor, reply) => self.close(params, actor, reply),
                Deferred::Reopen(by, reply) => self.reopen(patch, by, reply),
                Deferred::Proceed(proceeding, reply) => self.proceed(patch, proceeding, reply),
                Deferred::Rename(patch, Rename { title, by, reply }) => {
                    self.rename(PatchRename { patch, title }, by, reply);
                }
                Deferred::Answer(answer, reply) => self.forward(patch, answer, reply),
                Deferred::Terminal(command) => self.send_terminal(patch, command),
                Deferred::ParentNote(note) => self.note_parent(patch, note),
            }
        }
    }

    /// Fetches the default branch of each repo a finished patch is in, off this task,
    /// then has them checked. A fetch that fails is logged and the check goes on with
    /// what the repo has: never an ask, and the patch stays finished.
    fn fetch_for_land_check(&mut self) {
        let finished: Vec<(PatchId, PathBuf)> = self
            .patches
            .values()
            .filter(|summary| self.waits_finished(summary.id))
            .map(|summary| (summary.id, PathBuf::from(&summary.repo)))
            .collect();
        if self.fetching.is_some() || self.stopping || finished.is_empty() {
            return;
        }
        let stopped = Arc::new(AtomicBool::new(false));
        self.fetching = Some(Arc::clone(&stopped));
        let inbox = self.tools.inbox.clone();
        // Not one of `checks`: a stop kills it rather than wait on the network.
        tokio::task::spawn_blocking(move || {
            let repos: BTreeSet<PathBuf> = finished.iter().map(|(_, repo)| repo.clone()).collect();
            let mut fetches = Vec::new();
            for repo in repos {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let fetched = GitCli.fetch_default_branch(&repo, FETCH_LIMIT, &stopped);
                fetches.push((repo, fetched));
            }
            let patches = finished.into_iter().map(|(patch, _)| patch).collect();
            let _ = inbox.send(Inbox::Fetched(patches, fetches));
        });
    }

    /// Has the actor of each patch still finished check whether it landed: one carry
    /// of a finished patch closes it if it did. One with no actor gets one.
    fn check_landed(&mut self, patches: Vec<PatchId>) {
        self.fetching = None;
        for patch in patches {
            if !self.waits_finished(patch) || self.stopping {
                continue;
            }
            match self.live.get(&patch) {
                Some(live) if !live.pausing => {
                    let _ = live.commands.send(Command::CheckLanded);
                }
                Some(_) => {}
                None => self.spawn_actor(patch, None, None),
            }
        }
    }

    /// Whether `patch` is finished with no ask and nothing stuck: a carry of it
    /// would only check whether it landed.
    fn waits_finished(&self, patch: PatchId) -> bool {
        self.patches.get(&patch.to_string()).is_some_and(|summary| {
            summary.status == PatchStatus::Finished
                && summary.stuck.is_none()
                && summary.open_asks == 0
        }) && !self.deferred.contains_key(&patch)
    }

    /// Forgets a patch that landed. Failing to is no loss: the closed patch stays listed.
    fn forget_landed(&mut self, patch: PatchId) {
        let Some(summary) = self.patches.get(&patch.to_string()) else {
            return;
        };
        let repo = PathBuf::from(&summary.repo);
        match self.forget_files(patch, &repo) {
            Ok(()) => self.drop_rows(patch),
            Err(error) => warn!("couldn't forget the landed patch {patch}: {error:#}"),
        }
    }

    /// Ends every actor, a waiting one too, and waits for them.
    async fn stop(&mut self) {
        self.stopping = true;
        if let Some(fetching) = &self.fetching {
            fetching.store(true, Ordering::SeqCst);
        }
        for live in self.live.values() {
            let _ = live.commands.send(Command::Stop);
        }
        // `outlive` turns an actor's panic into its patch's stuck row.
        while self.actors.join_next().await.is_some() {}
        if let Some(main_conductor) = self.main_conductor.take() {
            main_conductor.stop().await;
        }
        // Else the runtime drops a check's task, and its client's reply with it.
        self.checks_ending.end();
        while self.checks.join_next().await.is_some() {}
    }
}

/// Forgets the tasks in `tasks` that have ended, so a long-lived daemon
/// keeps no entry per start. `outlive` already turned a panic into a row.
fn reap(tasks: &mut JoinSet<()>) {
    while tasks.try_join_next().is_some() {}
}

/// Answers what a check left in the inbox before the stop ended it, and gives
/// back the notes for parents that were still there.
fn refuse_unread(inbox: &mut mpsc::UnboundedReceiver<Inbox>) -> Vec<(PatchId, String)> {
    let mut notes = Vec::new();
    while let Ok(message) = inbox.try_recv() {
        match message {
            Inbox::MainConductor(command) => command.refuse(shutting_down()),
            Inbox::CloseChecked(_, _, reply) => refuse(reply, shutting_down()),
            Inbox::Checked(_, reply) => drop(reply.send(Err(shutting_down()))),
            Inbox::ParentNote(parent, note) => notes.push((parent, note)),
            _ => {}
        }
    }
    notes
}

fn refuse(reply: Reply, error: RpcError) {
    let _ = reply.send(Err(error));
}

fn invalid(message: String) -> RpcError {
    RpcError {
        code: code::INVALID_PARAMS,
        message,
        data: None,
    }
}

fn shutting_down() -> RpcError {
    internal("the daemon is shutting down".to_string())
}

pub(super) fn internal(message: String) -> RpcError {
    RpcError {
        code: code::INTERNAL_ERROR,
        message,
        data: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb_core::PatchEvent;

    /// On a case-insensitive filesystem an uppercase dir is the lowercase
    /// one, so the spelling rule is tested here, away from the filesystem.
    #[test]
    fn only_the_canonical_spelling_names_a_patch() {
        let uuid = Uuid::new_v4();
        let patch = PatchId::from_uuid(uuid);
        assert_eq!(patch_id(&patch.to_string()), Some(patch));
        assert_eq!(patch_id(&patch.to_string().to_uppercase()), None);
        assert_eq!(patch_id(&uuid.simple().to_string()), None);
        assert_eq!(patch_id(&uuid.urn().to_string()), None);
        assert_eq!(patch_id("not-a-uuid"), None);
    }

    /// A daemon runs for weeks; each start leaves a check task behind.
    #[test]
    fn a_finished_task_leaves_no_entry() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let mut tasks = JoinSet::new();
            let (done, finished) = oneshot::channel();
            tasks.spawn(async move {
                let _ = done.send(());
            });
            tasks.spawn(std::future::pending());
            finished.await.expect("the first task ran");
            tokio::task::yield_now().await;

            reap(&mut tasks);

            assert_eq!(tasks.len(), 1);
        });
    }

    /// A registry whose `patch` has `ask` open and an actor that is pausing,
    /// so an answer to it waits for that actor to end.
    fn pausing(
        data: &Path,
        inbox: mpsc::UnboundedSender<Inbox>,
        patch: PatchId,
        ask: AskId,
    ) -> Registry {
        let mut registry = bare(
            data,
            inbox,
            Arc::new(pb_pty::PtyHost::new(pb_pty::HostSettings::default())),
        );
        registry.asks.insert(
            patch,
            vec![AskView {
                id: ask,
                patch,
                kind: pb_core::AskKind::Next,
                why: None,
                run: None,
                text: None,
                steps: Vec::new(),
                choices: Vec::new(),
                scope: None,
                revision: 0,
                opened: jiff::Timestamp::UNIX_EPOCH,
            }],
        );
        let (commands, _gone) = mpsc::unbounded_channel();
        registry.live.insert(
            patch,
            Live {
                commands,
                ending: Ending::new(),
                pausing: true,
            },
        );
        registry
    }

    /// A terminal host whose resize waits until the test lets it go, as a
    /// PTY's resize waits for its terminal's lock while a write into a full
    /// input queue holds it. It gives up after a while, so a regression
    /// fails the test instead of hanging it.
    struct Held(std::sync::Mutex<std::sync::mpsc::Receiver<()>>);

    impl pb_pty::TerminalHost for Held {
        fn spawn(
            &self,
            id: TerminalId,
            _spec: pb_pty::TerminalSpec,
        ) -> Result<pb_pty::Subscription, pb_pty::Error> {
            Err(pb_pty::Error::Unknown(id))
        }

        fn subscribe(&self, id: &TerminalId) -> Result<pb_pty::Subscription, pb_pty::Error> {
            Err(pb_pty::Error::Unknown(*id))
        }

        fn write(&self, id: &TerminalId, _bytes: &[u8]) -> Result<(), pb_pty::Error> {
            Err(pb_pty::Error::Unknown(*id))
        }

        fn resize(
            &self,
            _id: &TerminalId,
            _size: pb_pty::TerminalSize,
        ) -> Result<(), pb_pty::Error> {
            let held = self.0.lock().expect("held");
            let _ = held.recv_timeout(Duration::from_secs(5));
            Ok(())
        }

        fn kill(&self, _id: &TerminalId) -> Result<(), pb_pty::Error> {
            Ok(())
        }
    }

    /// The registry task serves every patch: a resize that waits on its
    /// terminal must not hold it.
    #[test]
    fn a_resize_waiting_on_its_terminal_leaves_the_registry_free() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let data = tempfile::tempdir().expect("data");
            let (inbox, _inbox) = mpsc::unbounded_channel();
            let (release, held) = std::sync::mpsc::channel();
            let registry = bare(
                data.path(),
                inbox,
                Arc::new(Held(std::sync::Mutex::new(held))),
            );
            let terminal = TerminalId::from_uuid(Uuid::new_v4());
            let (reply, mut sized) = oneshot::channel();

            registry.terminal_resize(TerminalResize::new(terminal, 30, 100), reply);

            assert!(
                sized.try_recv().is_err(),
                "the resize ran on the registry task"
            );
            release.send(()).expect("release");
            assert!(sized.await.expect("answered").is_ok());
        });
    }

    /// A registry with no patches, on `terminals`.
    fn bare(
        data: &Path,
        inbox: mpsc::UnboundedSender<Inbox>,
        terminals: Arc<dyn pb_pty::TerminalHost>,
    ) -> Registry {
        let (_signal, signalled) = tokio::sync::watch::channel(false);
        Registry {
            patches: BTreeMap::new(),
            live: HashMap::new(),
            deferred: HashMap::new(),
            landed: HashSet::new(),
            fetching: None,
            fetches: Fetches::default(),
            main_conductor: None,
            main_terminals: HashMap::new(),
            asks: HashMap::new(),
            shapes: HashMap::new(),
            conductors_stuck: HashMap::new(),
            workdirs: HashMap::new(),
            bases: HashMap::new(),
            unreadable_closed: HashMap::new(),
            answering: HashMap::new(),
            actors: JoinSet::new(),
            checks: JoinSet::new(),
            checks_ending: Ending::new(),
            tools: Actors {
                recordings: crate::recording::Recordings::new(data),
                data: data.to_path_buf(),
                inbox,
                signalled,
                endings: crate::stop::Endings::default(),
                handle: tokio::runtime::Handle::current(),
                terminals,
                escapes: crate::terminal_claude::Escapes::default(),
                typed: crate::terminal_claude::Typed::default(),
                notify: Arc::new(crate::notify::Silent),
            },
            tokens: Tokens::default(),
            stopping: false,
            subscribers: HashMap::new(),
            pushed_patches: Vec::new(),
            pushed_asks: Vec::new(),
        }
    }

    /// What `log` writes for `fetches`, captured at debug level.
    fn logged(seen: &mut Fetches, fetches: Vec<(PathBuf, Result<Fetched, GitError>)>) -> String {
        let written = Arc::new(std::sync::Mutex::new(Vec::new()));
        let writer = Arc::clone(&written);
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .without_time()
            .with_writer(move || Captured(Arc::clone(&writer)))
            .finish();
        tracing::subscriber::with_default(subscriber, || seen.log(fetches));
        let bytes = written.lock().expect("captured").clone();
        String::from_utf8(bytes).expect("utf-8")
    }

    struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);

    impl io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("captured").extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The land check runs every 5 minutes: a repo with no remote is said once
    /// per daemon run, quietly, and a second repo with none is said once too.
    #[test]
    fn a_repo_without_a_remote_is_said_once_per_daemon_run() {
        let mut seen = Fetches::default();
        let first = PathBuf::from("/repos/first");
        let second = PathBuf::from("/repos/second");

        let said = logged(&mut seen, vec![(first.clone(), Ok(Fetched::NoRemote))]);
        assert_eq!(said.lines().count(), 1, "{said}");
        assert!(said.contains("DEBUG"), "{said}");
        assert!(
            said.contains("/repos/first has no remote to fetch from"),
            "{said}"
        );

        let again = logged(&mut seen, vec![(first.clone(), Ok(Fetched::NoRemote))]);
        assert_eq!(again, "");

        let other = logged(
            &mut seen,
            vec![
                (first, Ok(Fetched::NoRemote)),
                (second, Ok(Fetched::NoRemote)),
            ],
        );
        assert_eq!(other.lines().count(), 1, "{other}");
        assert!(
            other.contains("/repos/second has no remote to fetch from"),
            "{other}"
        );
    }

    /// A remote that fails is a warning at every check, not only the first.
    #[test]
    fn a_failing_fetch_is_a_warning_each_time() {
        let mut seen = Fetches::default();
        let repo = PathBuf::from("/repos/remote");
        let failed = || GitError::Stopped {
            command: "fetch".to_string(),
        };
        let stopped = logged(&mut seen, vec![(repo.clone(), Err(failed()))]);
        assert_eq!(stopped, "", "a stopped fetch is not logged");

        for _ in 0..2 {
            let said = logged(
                &mut seen,
                vec![(
                    repo.clone(),
                    Err(GitError::GitMissing {
                        source: io::Error::other("refused"),
                    }),
                )],
            );
            assert_eq!(said.lines().count(), 1, "{said}");
            assert!(said.contains("WARN"), "{said}");
            assert!(
                said.contains("couldn't fetch the default branch of /repos/remote"),
                "{said}"
            );
        }
    }

    /// A subscriber that hangs up is forgotten at the next change.
    #[test]
    fn a_client_that_hangs_up_is_forgotten() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            let connection = ConnectionId::next();
            let (patches, listening) = watch::channel(None);
            registry.subscribe(
                connection,
                Subscriber {
                    patches: Some(patches),
                    asks: None,
                    ..Subscriber::default()
                },
            );
            assert_eq!(registry.subscribers.len(), 1);

            drop(listening);
            registry.publish();

            assert!(registry.subscribers.is_empty());
        });
    }

    /// The case the `asks` topic exists for: one ask replaced by another
    /// in one report, so the patches and the count of asks stay the same.
    #[test]
    fn an_ask_replaced_in_one_change_is_pushed() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let first = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, first);
            registry.patches.insert(
                patch.to_string(),
                PatchSummary {
                    id: patch,
                    name: "check".to_string(),
                    brief: String::new(),
                    repo: String::new(),
                    workdir: String::new(),
                    branch: String::new(),
                    title: None,
                    step: None,
                    run_state: None,
                    open_asks: 1,
                    status: PatchStatus::NeedsYou,
                    stuck: None,
                    status_since: jiff::Timestamp::UNIX_EPOCH,
                    remote_url: None,
                },
            );
            registry.publish();
            let (asks, mut listening) = watch::channel(None);
            registry.subscribe(
                ConnectionId::next(),
                Subscriber {
                    patches: None,
                    asks: Some(asks),
                    ..Subscriber::default()
                },
            );
            let snapshot = listening.borrow_and_update().clone().expect("a snapshot");
            assert_eq!(
                snapshot.iter().map(|a| a.id).collect::<Vec<_>>(),
                vec![first]
            );

            let second = AskId::from_uuid(Uuid::new_v4());
            let mut replaced = snapshot;
            replaced[0].id = second;
            registry.asks.insert(patch, replaced);
            registry.publish();

            assert!(listening.has_changed().expect("still subscribed"));
            let pushed = listening.borrow_and_update().clone().expect("a snapshot");
            assert_eq!(
                pushed.iter().map(|a| a.id).collect::<Vec<_>>(),
                vec![second]
            );
        });
    }

    /// A patch's view goes out when its steps, runs or asks change, not on
    /// every report.
    #[test]
    fn a_patch_view_is_pushed_only_when_it_changes() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            registry
                .patches
                .insert(patch.to_string(), rows::unreadable(patch, String::new()));
            let (views, mut listening) = watch::channel(HashMap::new());
            registry.subscribe(
                ConnectionId::next(),
                Subscriber {
                    patch_ids: HashSet::from([patch]),
                    patch_views: Some(views),
                    ..Subscriber::default()
                },
            );
            let snapshot = listening.borrow_and_update().clone();
            assert_eq!(snapshot.len(), 1);

            registry.publish();
            assert!(!listening.has_changed().expect("still subscribed"));

            registry.asks.insert(patch, Vec::new());
            registry.publish();

            assert!(listening.has_changed().expect("still subscribed"));
            let pushed = listening.borrow_and_update().clone();
            assert!(pushed[&patch].asks.is_empty());
        });
    }

    fn continue_on(ask: AskId) -> Answer {
        Answer {
            by: pb_core::By::Person,
            conductor: None,
            params: pb_proto::AskAnswer {
                ask,
                choice: None,
                text: None,
                action: Some(pb_proto::AnswerAction::Continue),
                review: None,
                confirm: false,
            },
            via: pb_core::Via::Cli,
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
    }

    /// A pause that waited on the actor of a patch that landed gets its reply
    /// once the patch is forgotten, not a dropped channel.
    #[test]
    fn a_pause_deferred_behind_a_landed_end_gets_its_reply() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            registry.landed.insert(patch);
            let (reply, mut replied) = oneshot::channel();
            registry.defer(patch, Deferred::Pause(By::Person, reply));

            registry.ended(patch, None);
            let replied = replied.try_recv().expect("the pause got its reply");

            assert!(replied.is_err(), "{replied:?}");
            registry.stop().await;
        });
    }

    /// A second `Answered` for one answer would end the arbitration of the
    /// answer forwarded after it.
    #[test]
    fn an_answer_deferred_behind_a_pause_reports_its_reply_once() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, mut received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            let (reply, replied) = oneshot::channel();
            registry.answer(continue_on(ask), reply);

            // The pause's actor lets go; the answer's actor finds no log.
            registry.ended(patch, None);
            let replied = replied.await.expect("the answer got its reply");

            assert!(replied.is_err(), "{replied:?}");
            let mut reports = 0;
            while let Ok(message) = received.try_recv() {
                if matches!(message, Inbox::Answered(answered, _) if answered == ask) {
                    reports += 1;
                }
            }
            assert_eq!(reports, 1);
            registry.stop().await;
        });
    }

    /// The first answer is refused (its actor finds no log), so the one
    /// that waited on it is forwarded in turn, never told the ask is closed.
    #[test]
    fn an_answer_that_waited_on_a_refused_one_gets_its_turn() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, mut received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            let (first, first_replied) = oneshot::channel();
            let (second, mut second_replied) = oneshot::channel();
            registry.answer(continue_on(ask), first);
            registry.answer(continue_on(ask), second);

            registry.ended(patch, None);
            let first_replied = first_replied.await.expect("the first got its reply");
            // What the registry's task would do with its inbox, until the
            // second answer has its reply.
            let second_replied = loop {
                if let Ok(replied) = second_replied.try_recv() {
                    break replied;
                }
                match received.recv().await.expect("the inbox is open") {
                    Inbox::Answered(answered, recorded) => registry.answered(answered, recorded),
                    Inbox::Ended(ended, log) => registry.ended(ended, log),
                    _ => {}
                }
            };

            assert!(first_replied.is_err(), "{first_replied:?}");
            let second = second_replied.expect_err("no log to record it in");
            assert_ne!(second.code, code::ASK_CLOSED, "{second:?}");
            registry.stop().await;
        });
    }

    /// The actor that refused an answer to a paused patch ends; a resume
    /// that arrives first waits for it, as one sent with a pause does.
    #[test]
    fn a_resume_right_after_a_refused_answer_to_a_paused_patch_waits_for_the_actor() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            if let Some(live) = registry.live.get_mut(&patch) {
                live.pausing = false;
            }
            registry.patches.insert(
                patch.to_string(),
                PatchSummary {
                    id: patch,
                    name: "check".to_string(),
                    brief: String::new(),
                    repo: String::new(),
                    workdir: String::new(),
                    branch: String::new(),
                    title: None,
                    step: None,
                    run_state: None,
                    open_asks: 1,
                    status: PatchStatus::Paused,
                    stuck: None,
                    status_since: jiff::Timestamp::UNIX_EPOCH,
                    remote_url: None,
                },
            );
            registry.answering.insert(ask, Answering::default());

            registry.answered(ask, false);
            let (reply, mut replied) = oneshot::channel();
            registry.resume(patch, By::Person, reply);

            assert!(
                matches!(replied.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
                "the resume found the refusing actor and did nothing"
            );
            registry.stop().await;
        });
    }

    /// The refusing actor's end can beat the relay's `Answered`, and another
    /// client's resume start a fresh actor meanwhile: the refusal is not that one's.
    #[test]
    fn a_late_refusal_leaves_the_actor_a_resume_started_carrying() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            registry.live.clear();
            registry.patches.insert(
                patch.to_string(),
                PatchSummary {
                    id: patch,
                    name: "check".to_string(),
                    brief: String::new(),
                    repo: String::new(),
                    workdir: String::new(),
                    branch: String::new(),
                    title: None,
                    step: None,
                    run_state: None,
                    open_asks: 1,
                    status: PatchStatus::Paused,
                    stuck: None,
                    status_since: jiff::Timestamp::UNIX_EPOCH,
                    remote_url: None,
                },
            );
            let (reply, _replied) = oneshot::channel();
            registry.answer(continue_on(ask), reply);

            registry.ended(patch, None);
            let (reply, _resumed) = oneshot::channel();
            registry.resume(patch, By::Person, reply);
            registry.answered(ask, false);

            assert!(
                registry.live.get(&patch).is_some_and(|live| !live.pausing),
                "the resume's actor was marked on its way out"
            );
            registry.stop().await;
        });
    }

    /// A resume that reached the answer's actor in the refusal's batch keeps
    /// it carrying, though the row still reads paused when the refusal comes.
    #[test]
    fn a_refusal_leaves_carrying_the_actor_a_resume_reached() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            registry.live.clear();
            registry.patches.insert(
                patch.to_string(),
                PatchSummary {
                    id: patch,
                    name: "check".to_string(),
                    brief: String::new(),
                    repo: String::new(),
                    workdir: String::new(),
                    branch: String::new(),
                    title: None,
                    step: None,
                    run_state: None,
                    open_asks: 1,
                    status: PatchStatus::Paused,
                    stuck: None,
                    status_since: jiff::Timestamp::UNIX_EPOCH,
                    remote_url: None,
                },
            );
            let (reply, _replied) = oneshot::channel();
            registry.answer(continue_on(ask), reply);
            let (reply, _resumed) = oneshot::channel();
            registry.resume(patch, By::Person, reply);

            registry.answered(ask, false);

            assert!(
                registry.live.get(&patch).is_some_and(|live| !live.pausing),
                "the actor the resume reached was marked on its way out"
            );
            registry.stop().await;
        });
    }

    /// An actor that resumed its patch on its way out asks for another, so
    /// the patch never reads running with nothing carrying it.
    #[test]
    fn an_actor_that_resumed_its_patch_on_its_way_out_is_followed_by_another() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);

            registry.ended(
                patch,
                Some(PatchLog::create(data.path(), patch).expect("log")),
            );

            assert!(
                registry.live.contains_key(&patch),
                "no actor carries the resumed patch"
            );
            registry.stop().await;
        });
    }

    /// A resume that lands while an answer to the paused patch is in flight
    /// goes to the answer's actor, so a refusal still leaves the patch resumed.
    #[test]
    fn a_resume_during_an_answer_to_a_paused_patch_goes_to_its_actor() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, mut received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            registry.live.clear();
            registry.patches.insert(
                patch.to_string(),
                PatchSummary {
                    id: patch,
                    name: "check".to_string(),
                    brief: String::new(),
                    repo: String::new(),
                    workdir: String::new(),
                    branch: String::new(),
                    title: None,
                    step: None,
                    run_state: None,
                    open_asks: 1,
                    status: PatchStatus::Paused,
                    stuck: None,
                    status_since: jiff::Timestamp::UNIX_EPOCH,
                    remote_url: None,
                },
            );
            let (reply, _replied) = oneshot::channel();
            registry.answer(continue_on(ask), reply);

            let (reply, mut resumed) = oneshot::channel();
            registry.resume(patch, By::Person, reply);
            // A resume that finds the actor gone waits for its end.
            let resumed = loop {
                if let Ok(resumed) = resumed.try_recv() {
                    break resumed;
                }
                // An actor reports its end after its replies.
                if let Some(Inbox::Ended(ended, log)) = received.recv().await {
                    registry.ended(ended, log);
                }
            };

            // The actor finds no log, so it answers the resume with why.
            assert!(resumed.is_err(), "nothing to resume: {resumed:?}");
            registry.stop().await;
        });
    }

    /// A stop that lands while a delete is checked for unfinished work
    /// answers the close with why, rather than leaving it in the inbox.
    #[test]
    fn a_close_checked_while_the_daemon_stops_is_refused() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            registry.live.clear();
            registry.patches.insert(
                patch.to_string(),
                PatchSummary {
                    id: patch,
                    name: "check".to_string(),
                    brief: String::new(),
                    repo: String::new(),
                    workdir: String::new(),
                    branch: String::new(),
                    title: None,
                    step: None,
                    run_state: None,
                    open_asks: 1,
                    status: PatchStatus::NeedsYou,
                    stuck: None,
                    status_since: jiff::Timestamp::UNIX_EPOCH,
                    remote_url: None,
                },
            );
            registry.workdirs.insert(patch, data.path().join("gone"));
            let close = PatchClose {
                patch,
                resolution: pb_proto::Resolution::Dropped,
                cleanup: Cleanup::Delete,
                confirm: false,
            };
            let (reply, mut replied) = oneshot::channel();
            registry.close(close, (By::Person, Via::Cli), reply);

            registry.stop().await;

            assert_eq!(replied.try_recv(), Ok(Err(shutting_down())));
        });
    }

    /// A delete's check that ended just before a stop left its close in the
    /// inbox: the stop answers it with why, rather than dropping its reply.
    #[test]
    fn a_close_checked_just_before_the_daemon_stops_is_refused() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, mut received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox.clone(), patch, ask);
            registry.live.clear();
            let close = PatchClose {
                patch,
                resolution: pb_proto::Resolution::Dropped,
                cleanup: Cleanup::Delete,
                confirm: false,
            };
            let (reply, mut replied) = oneshot::channel();
            let _ = inbox.send(Inbox::CloseChecked(close, (By::Person, Via::Cli), reply));

            registry.stop().await;
            refuse_unread(&mut received);

            assert_eq!(replied.try_recv(), Ok(Err(shutting_down())));
        });
    }

    /// A stop ended the pause's actor the answer waited for: the answer is
    /// refused, and no actor is started for it.
    #[test]
    fn an_answer_deferred_when_the_daemon_stops_is_refused() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            let (reply, replied) = oneshot::channel();
            registry.answer(continue_on(ask), reply);
            registry.stopping = true;

            registry.ended(patch, None);
            let replied = replied.await.expect("the answer got its reply");

            assert_eq!(replied, Err(shutting_down()));
            assert!(registry.live.is_empty());
            registry.stop().await;
        });
    }

    /// qa: a late resume reported while the daemon stops starts no actor:
    /// the stop waits only for the actors it already ended.
    #[test]
    fn an_actor_that_resumed_its_patch_while_the_daemon_stops_is_followed_by_none() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            registry.stopping = true;

            registry.ended(
                patch,
                Some(PatchLog::create(data.path(), patch).expect("log")),
            );

            assert!(registry.live.is_empty(), "an actor started during a stop");
            assert!(registry.actors.is_empty());
        });
    }

    /// qa: a pause that waited for an actor which ended on a resumed patch
    /// goes to the actor that follows it, not answered as nothing to do.
    #[test]
    fn a_pause_that_waited_reaches_the_actor_that_follows_a_late_resume() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let ask = AskId::from_uuid(Uuid::new_v4());
        runtime().block_on(async {
            let mut registry = pausing(data.path(), inbox, patch, ask);
            registry.patches.insert(
                patch.to_string(),
                PatchSummary {
                    id: patch,
                    name: "check".to_string(),
                    brief: String::new(),
                    repo: String::new(),
                    workdir: String::new(),
                    branch: String::new(),
                    title: None,
                    step: None,
                    run_state: None,
                    open_asks: 0,
                    status: PatchStatus::Running,
                    stuck: None,
                    status_since: jiff::Timestamp::UNIX_EPOCH,
                    remote_url: None,
                },
            );
            let (reply, mut paused) = oneshot::channel();
            registry.pause(patch, By::Person, reply);

            registry.ended(
                patch,
                Some(PatchLog::create(data.path(), patch).expect("log")),
            );

            assert!(
                registry.live.get(&patch).is_some_and(|live| live.pausing),
                "the pause that waited missed the actor carrying the patch"
            );
            assert!(paused.try_recv().is_err(), "answered without an actor");
            registry.stop().await;
        });
    }

    /// qa: replay. A daemon that restarts folds the log; a session phase after
    /// a workflow phase must show the same view the live actor reported.
    #[test]
    fn a_folded_session_phase_after_a_workflow_has_no_graph() {
        use pb_core::{
            Autonomy, Brief, Driver, HarnessId, Origin, PatchName, WorkdirSpec, Workflow,
            WorkflowId,
        };
        let at = |second: i64| jiff::Timestamp::from_second(1_800_000_000 + second).unwrap();
        let data = tempfile::tempdir().unwrap();
        let patch = PatchId::from_uuid(Uuid::from_u128(1));
        let workflow = Workflow::from_toml(
            WorkflowId::new("ship").unwrap(),
            include_str!("../../../../.patchbay/workflows/ship.toml"),
        )
        .unwrap()
        .validate()
        .unwrap();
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
                driver: Driver::Workflow(Box::new(workflow.clone())),
                origin: Origin::Brief,
                input: None,
                at: at(1),
            },
            PatchEvent::PhaseStarted {
                phase: "p2/session#1".parse::<RunKey>().unwrap().phase,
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
        let mut log = PatchLog::create(data.path(), patch).unwrap();
        log.append(&events[..2]).unwrap();
        drop(log);

        let folded = fold(data.path(), patch).unwrap();
        let view = rows::view(folded.summary, &folded.shape, vec![]);
        assert_eq!(view.graph.map(|graph| graph.edges.len()), Some(6));

        let mut log = PatchLog::open_unlocked(data.path(), patch).unwrap();
        log.append(&events[2..]).unwrap();
        drop(log);

        let folded = fold(data.path(), patch).unwrap();
        let view = rows::view(folded.summary, &folded.shape, vec![]);
        assert_eq!(view.graph, None);
        let ids: Vec<_> = view.steps.iter().map(|step| step.id.as_str()).collect();
        assert_eq!(ids, ["session"]);
    }

    /// A listed patch whose log can't be read, for which no actor lasts.
    fn unreadable(data: &Path, patch: PatchId) -> Found {
        let log = PatchLog::create(data, patch).expect("log");
        fs::write(log.path(), "no event\n").expect("garbage");
        Found {
            summary: PatchSummary {
                id: patch,
                name: "check".to_string(),
                brief: String::new(),
                repo: String::new(),
                workdir: String::new(),
                branch: String::new(),
                title: None,
                step: None,
                run_state: None,
                open_asks: 0,
                status: PatchStatus::Running,
                stuck: Some(Stuck {
                    error: "unreadable".to_string(),
                }),
                status_since: jiff::Timestamp::UNIX_EPOCH,
                remote_url: None,
            },
            asks: Vec::new(),
            shape: Shape::default(),
            workdir: None,
            base: None,
            carry: false,
            landed: false,
            unreadable_closed: None,
        }
    }

    /// The notes that wait for `patch`'s Conductor.
    fn waiting_notes(data: &Path, patch: PatchId) -> Vec<String> {
        let folder = data.join("patches").join(patch.to_string());
        Queue::in_folder(&folder.join("conductor")).read().pending
    }

    /// A child finishes while its parent is being paused and the daemon stops:
    /// the note waits for the parent's actor, and a clean stop loses none.
    #[test]
    fn qa_a_childs_note_deferred_when_the_daemon_stops_is_kept() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, received) = mpsc::unbounded_channel();
        let parent = PatchId::from_uuid(Uuid::new_v4());
        let note = "[patchbay] patch 1 (docs) finished".to_string();
        runtime().block_on(async {
            let tools = bare(
                data.path(),
                inbox.clone(),
                Arc::new(pb_pty::PtyHost::new(pb_pty::HostSettings::default())),
            )
            .tools;
            let (reply, _replied) = oneshot::channel();
            let (done, stopped) = oneshot::channel();
            // All there before the registry looks, so the pausing actor's end
            // comes after the stop.
            for message in [
                Inbox::Pause(parent, By::Person, reply),
                Inbox::ParentNote(parent, note.clone()),
                Inbox::Shutdown(done),
            ] {
                assert!(inbox.send(message).is_ok());
            }

            keep(
                vec![unreadable(data.path(), parent)],
                HashMap::new(),
                received,
                tools,
                Awake::new(None),
            )
            .await;
            stopped.await.expect("stopped");
        });

        assert_eq!(waiting_notes(data.path(), parent), [note]);
    }

    /// The parent's actor can't start, say after a resume of a stuck patch: a
    /// note it was sent meanwhile waits for the Conductor of the next one.
    #[test]
    fn qa_a_childs_note_sent_to_an_actor_that_cant_start_is_kept() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, _received) = mpsc::unbounded_channel();
        let parent = PatchId::from_uuid(Uuid::new_v4());
        let note = "[patchbay] patch 1 (docs) finished".to_string();
        drop(unreadable(data.path(), parent));
        runtime().block_on(async {
            let registry = bare(
                data.path(),
                inbox,
                Arc::new(pb_pty::PtyHost::new(pb_pty::HostSettings::default())),
            );
            let tools = registry.tools.clone();
            let (commands, received) = mpsc::unbounded_channel();
            assert!(commands.send(Command::Note(note.clone())).is_ok());
            let wake = commands.downgrade();

            let ran = tokio::task::spawn_blocking(move || {
                actor::run(parent, &tools, Ending::new(), received, wake, (None, false))
            });

            assert!(ran.await.expect("no panic").is_none());
        });

        assert_eq!(waiting_notes(data.path(), parent), [note]);
    }

    /// Notes left at a stop keep their order, those deferred before those
    /// unread, beside what the file held; a closed or forgotten parent gets none.
    #[test]
    fn qa_notes_left_at_a_stop_are_kept_in_order_and_only_for_open_parents() {
        let data = tempfile::tempdir().expect("data");
        let (inbox, received) = mpsc::unbounded_channel();
        let [parent, closed, forgotten] = [(); 3].map(|()| PatchId::from_uuid(Uuid::new_v4()));
        let note = |n: u32| format!("[patchbay] patch {n} (docs) finished");
        Queue::of_patch(data.path(), parent).update(|kept| {
            kept.pending.push(note(0));
            kept.held_by_child = true;
        });
        runtime().block_on(async {
            let tools = bare(
                data.path(),
                inbox.clone(),
                Arc::new(pb_pty::PtyHost::new(pb_pty::HostSettings::default())),
            )
            .tools;
            let (reply, _replied) = oneshot::channel();
            let (done, stopped) = oneshot::channel();
            for message in [
                Inbox::Pause(parent, By::Person, reply),
                Inbox::ParentNote(parent, note(1)),
                Inbox::ParentNote(closed, note(7)),
                Inbox::ParentNote(parent, note(2)),
                Inbox::Shutdown(done),
                Inbox::ParentNote(parent, note(3)),
                Inbox::ParentNote(closed, note(8)),
                Inbox::ParentNote(forgotten, note(9)),
            ] {
                assert!(inbox.send(message).is_ok());
            }
            let mut ended = unreadable(data.path(), closed);
            ended.summary.status = PatchStatus::Closed;

            keep(
                vec![unreadable(data.path(), parent), ended],
                HashMap::new(),
                received,
                tools,
                Awake::new(None),
            )
            .await;
            stopped.await.expect("stopped");
        });

        assert_eq!(
            waiting_notes(data.path(), parent),
            [note(0), note(1), note(2), note(3)]
        );
        assert!(Queue::of_patch(data.path(), parent).read().held_by_child);
        assert!(waiting_notes(data.path(), closed).is_empty());
        let folder = data.path().join("patches").join(forgotten.to_string());
        assert!(!folder.exists(), "a forgotten patch's folder came back");
    }
}
