//! The server's list of patches: one task owns it, and everything else
//! talks to it through [`Inbox`] (actors over locks).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use anyhow::Context;
use pb_core::{PatchId, PatchStatus};
use pb_proto::{PatchStart, PatchSummary, RpcError, Stuck, code};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tracing::{error, info_span};
use uuid::Uuid;

use super::actor::{self, Actors, Command, Reply};
use super::{opening, rows};
use crate::carry::CarriedPatch;
use crate::log::{LogError, PatchLog};
use crate::start::Taken;
use crate::stop::Ending;

/// What reaches the task that owns the list.
pub(super) enum Inbox {
    /// A patch's actor recorded an event.
    Summary(PatchSummary),
    /// A patch's actor couldn't carry it on.
    Stuck(PatchId, String),
    /// A patch's actor ended and let go of its log.
    Ended(PatchId),
    /// A client wants every patch.
    List(oneshot::Sender<Vec<PatchSummary>>),
    /// A client starts a patch.
    Start(PatchStart, oneshot::Sender<Result<PatchId, RpcError>>),
    /// A start passed its checks and waits for its name.
    Checked(
        Box<opening::Checked>,
        oneshot::Sender<Result<PatchId, RpcError>>,
    ),
    /// A client pauses a patch.
    Pause(PatchId, Reply),
    /// A client resumes a patch.
    Resume(PatchId, Reply),
    /// The daemon stops: end every actor, wait for them, then answer.
    Shutdown(oneshot::Sender<()>),
}

/// A patch found under `patches/` at startup.
pub(super) struct Found {
    pub(super) summary: PatchSummary,
    /// Whether it is open and unpaused: its actor carries it.
    pub(super) carry: bool,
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
                Ok(summary) => Found {
                    carry: !matches!(summary.status, PatchStatus::Closed | PatchStatus::Paused),
                    summary,
                },
                Err(error) => {
                    info_span!("patch", id = %patch)
                        .in_scope(|| error!("patch {patch} is stuck: {error:#}"));
                    Found {
                        summary: rows::unreadable(patch, format!("{error:#}")),
                        carry: false,
                    }
                }
            }
        })
        .collect()
}

/// The patch a dir under `patches/` is named for: only the spelling
/// patchbayd gives it, so another spelling of the same uuid is no second patch.
fn patch_id(dir: &str) -> Option<PatchId> {
    let patch = PatchId::from_uuid(Uuid::parse_str(dir).ok()?);
    (patch.to_string() == dir).then_some(patch)
}

fn fold(data: &Path, patch: PatchId) -> anyhow::Result<PatchSummary> {
    let log = PatchLog::open_unlocked(data, patch)?;
    let carried = CarriedPatch::fold(&log)?;
    let folded = carried
        .state()
        .summary()
        .context("the log has no PatchOpened")?;
    Ok(rows::summary(patch, &folded))
}

/// A log that can't be folded may be one another patchbayd is still
/// writing, e.g. a `start` before its first line: that is the error to list.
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

/// A client's ask that waits for the patch's actor to let go of its log.
enum Deferred {
    Pause(Reply),
    Resume(Reply),
}

/// The list of patches and their live actors; one task owns it.
struct Registry {
    patches: BTreeMap<String, PatchSummary>,
    live: HashMap<PatchId, Live>,
    deferred: HashMap<PatchId, Vec<Deferred>>,
    actors: JoinSet<()>,
    /// Starts being checked off this task; a stop waits for them.
    checks: JoinSet<()>,
    /// Ended by a stop, so a login shell a check reads doesn't hold it up.
    checks_ending: Ending,
    tools: Actors,
    stopping: bool,
}

/// Owns the list until the daemon stops: it carries every patch `found`
/// says to, and starts, pauses and resumes the others as clients ask.
pub(super) async fn keep(
    found: Vec<Found>,
    mut inbox: mpsc::UnboundedReceiver<Inbox>,
    tools: Actors,
) {
    let mut registry = Registry {
        patches: BTreeMap::new(),
        live: HashMap::new(),
        deferred: HashMap::new(),
        actors: JoinSet::new(),
        checks: JoinSet::new(),
        checks_ending: Ending::new(),
        tools,
        stopping: false,
    };
    for patch in found {
        let id = patch.summary.id;
        registry.patches.insert(id.to_string(), patch.summary);
        if patch.carry {
            registry.spawn_actor(id, None);
        }
    }
    while let Some(message) = inbox.recv().await {
        match message {
            Inbox::Summary(summary) => {
                registry.patches.insert(summary.id.to_string(), summary);
            }
            Inbox::Stuck(patch, error) => {
                if let Some(summary) = registry.patches.get_mut(&patch.to_string()) {
                    summary.stuck = Some(Stuck { error });
                }
            }
            Inbox::Ended(patch) => registry.ended(patch),
            Inbox::List(reply) => {
                let _ = reply.send(registry.patches.values().cloned().collect());
            }
            Inbox::Start(params, reply) => registry.check(params, reply),
            Inbox::Checked(checked, reply) => {
                let _ = reply.send(registry.open(*checked).await);
            }
            Inbox::Pause(patch, reply) => registry.pause(patch, reply),
            Inbox::Resume(patch, reply) => registry.resume(patch, reply),
            Inbox::Shutdown(done) => {
                registry.stop().await;
                let _ = done.send(());
                return;
            }
        }
    }
}

impl Registry {
    /// Starts one actor for `patch`, with `first` already asked of it. The
    /// registry is the only place that spawns one: two would fight over the log.
    fn spawn_actor(&mut self, patch: PatchId, first: Option<Command>) {
        reap(&mut self.actors);
        let ending = Ending::new();
        let (commands, received) = mpsc::unbounded_channel();
        let pausing = matches!(first, Some(Command::Pause(_)));
        if let Some(first) = first {
            let _ = commands.send(first);
        }
        let actor = tokio::task::spawn_blocking({
            let (tools, ending) = (self.tools.clone(), ending.clone());
            move || actor::run(patch, &tools, ending, received)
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

    /// Checks a start off this task, which goes on answering meanwhile; a
    /// start that passes comes back as [`Inbox::Checked`].
    fn check(&mut self, params: PatchStart, reply: oneshot::Sender<Result<PatchId, RpcError>>) {
        if self.stopping {
            return drop(reply.send(Err(shutting_down())));
        }
        reap(&mut self.checks);
        let (inbox, ending) = (self.tools.inbox.clone(), self.checks_ending.clone());
        self.checks.spawn(async move {
            let checked = tokio::task::spawn_blocking({
                let ending = ending.clone();
                move || opening::check(params, &ending)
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
                    // A stop waits for this, then drops the inbox and `reply` in it: the client hears so.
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
        let data = self.tools.data.clone();
        let opened = tokio::task::spawn_blocking(move || {
            let taken = Taken {
                names: &names,
                branches: &branches,
            };
            opening::open(&data, checked, taken)
        })
        .await
        .map_err(|error| internal(format!("the start broke: {error}")))??;
        let patch = opened.id;
        self.patches.insert(patch.to_string(), opened);
        self.spawn_actor(patch, None);
        Ok(patch)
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

    fn pause(&mut self, patch: PatchId, reply: Reply) {
        if self.stopping {
            return refuse(reply, shutting_down());
        }
        let summary = match self.row(patch) {
            Ok(summary) => summary,
            Err(error) => return refuse(reply, error),
        };
        match self.live.get_mut(&patch) {
            Some(live) if live.pausing => self.defer(patch, Deferred::Pause(reply)),
            Some(live) => match live.commands.send(Command::Pause(reply)) {
                Ok(()) => {
                    live.pausing = true;
                    // After the command is sent: the carry returns, finds it and records it.
                    live.ending.end();
                }
                // The actor is already gone; its end is on its way here.
                Err(mpsc::error::SendError(Command::Pause(reply))) => {
                    self.defer(patch, Deferred::Pause(reply));
                }
                Err(_) => {}
            },
            // Stuck: no actor holds the log, so one is started to record the pause.
            None if summary.stuck.is_some() => {
                self.spawn_actor(patch, Some(Command::Pause(reply)));
            }
            None => {
                let _ = reply.send(Ok(summary));
            }
        }
    }

    fn resume(&mut self, patch: PatchId, reply: Reply) {
        if self.stopping {
            return refuse(reply, shutting_down());
        }
        let summary = match self.row(patch) {
            Ok(summary) => summary,
            Err(error) => return refuse(reply, error),
        };
        match self.live.get(&patch) {
            Some(live) if live.pausing => self.defer(patch, Deferred::Resume(reply)),
            // Carried and not paused: nothing to resume, and never a second actor.
            Some(_) => {
                let _ = reply.send(Ok(summary));
            }
            None if summary.stuck.is_some() || summary.status != PatchStatus::Closed => {
                if let Some(row) = self.patches.get_mut(&patch.to_string()) {
                    row.stuck = None;
                }
                self.spawn_actor(patch, Some(Command::Resume(reply)));
            }
            None => {
                let _ = reply.send(Ok(summary));
            }
        }
    }

    fn defer(&mut self, patch: PatchId, ask: Deferred) {
        self.deferred.entry(patch).or_default().push(ask);
    }

    /// `patch`'s actor let go of its log: what waited for that happens now.
    fn ended(&mut self, patch: PatchId) {
        self.live.remove(&patch);
        for ask in self.deferred.remove(&patch).unwrap_or_default() {
            match ask {
                Deferred::Pause(reply) => self.pause(patch, reply),
                Deferred::Resume(reply) => self.resume(patch, reply),
            }
        }
    }

    /// Ends every actor, a waiting one too, and waits for them.
    async fn stop(&mut self) {
        self.stopping = true;
        for live in self.live.values() {
            let _ = live.commands.send(Command::Stop);
        }
        // `outlive` turns an actor's panic into its patch's stuck row.
        while self.actors.join_next().await.is_some() {}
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

fn refuse(reply: Reply, error: RpcError) {
    let _ = reply.send(Err(error));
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
}
