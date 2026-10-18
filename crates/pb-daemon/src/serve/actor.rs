//! A patch's actor: one blocking thread that owns the patch's log and
//! `CarriedPatch`, carries it, and tells the registry what happened.

use std::mem;
use std::path::PathBuf;

use pb_core::{Decider, Patch, PatchEvent, PatchId, PatchState};
use pb_git::GitCli;
use pb_harness::claude_code::claude_program;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinError, JoinHandle};
use tracing::{error, info_span, warn};

use super::registry::Inbox;
use super::rows;
use crate::carry::{Carried, CarriedPatch, EventSink, World};
use crate::foreground::{RandomIds, RepoRestorePoints, SystemClock};
use crate::headless::ForegroundClaude;
use crate::log::PatchLog;
use crate::login_env::StepEnvironment;
use crate::shell::ForegroundShell;
use crate::skills::user_home;
use crate::stop::{Ending, Endings};

/// What every actor is given.
#[derive(Clone)]
pub(super) struct Actors {
    pub(super) data: PathBuf,
    pub(super) inbox: mpsc::UnboundedSender<Inbox>,
    /// True once a signal asked the daemon to stop.
    pub(super) signalled: watch::Receiver<bool>,
    pub(super) endings: Endings,
    pub(super) handle: Handle,
}

/// Carries `patch` until it closes, waits on an ask, or the daemon stops. A
/// carry that fails makes this patch stuck and nothing else.
pub(super) fn run(patch: PatchId, tools: &Actors) {
    let registered = Registered::new(&tools.endings);
    let ending = &registered.ending;
    // A signal before the registration found nobody to end.
    if *tools.signalled.borrow() {
        ending.end();
    }
    // The span ends before `stuck`, which opens its own.
    let carried = info_span!("patch", id = %patch).in_scope(|| carry(patch, ending, tools));
    if let Err(error) = carried {
        stuck(patch, format!("{error:#}"), &tools.inbox);
    }
}

/// An actor's `Ending`, registered with the signal listener until the actor
/// ends, however it ends.
struct Registered<'a> {
    endings: &'a Endings,
    ending: Ending,
}

impl<'a> Registered<'a> {
    fn new(endings: &'a Endings) -> Self {
        let ending = Ending::new();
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
    actor: JoinHandle<()>,
    inbox: mpsc::UnboundedSender<Inbox>,
) {
    if let Err(error) = actor.await {
        stuck(
            patch,
            format!("the carry panicked: {}", panic_text(error)),
            &inbox,
        );
    }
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

fn carry(patch: PatchId, ending: &Ending, tools: &Actors) -> anyhow::Result<()> {
    let mut log = PatchLog::open_locked(&tools.data, patch)?;
    let mut carried = CarriedPatch::fold(&log)?;
    let git = GitCli;
    let clock = SystemClock;
    let mut ids = RandomIds;
    let restore_points = RepoRestorePoints::of_patch(&tools.data, patch);
    let environment = StepEnvironment::new(ending);
    let named = || claude_program(std::env::var_os("PATCHBAY_CLAUDE").as_deref());
    let program = if carried.runs_claude() {
        ForegroundClaude::new(&environment, ending)
            .find()
            .unwrap_or_else(|_| named())
    } else {
        named()
    };
    let home = user_home();
    let mut events = Reporting {
        patch,
        state: carried.state().clone(),
        inbox: tools.inbox.clone(),
    };
    let mut world = World {
        clock: &clock,
        ids: &mut ids,
        git: &git,
        restore_points: &restore_points,
        ending,
        shells: &mut ForegroundShell::new(&environment, ending),
        agents: &mut ForegroundClaude::new(&environment, ending),
        claude: &program,
        events: &mut events,
        data: &tools.data,
        home: home.as_deref(),
    };
    match carried.carry(&mut log, &mut world)? {
        Carried::Waits(asks) if !asks.is_empty() => {
            // Nobody can answer yet (#225); the log stays locked until the daemon stops.
            let mut signalled = tools.signalled.clone();
            let _ = tools
                .handle
                .block_on(signalled.wait_for(|signalled| *signalled));
        }
        Carried::Waits(_) | Carried::Stopped => {}
    }
    Ok(())
}

/// Tells the registry the patch's row after each event, so a client sees
/// the patch move.
struct Reporting {
    patch: PatchId,
    state: PatchState,
    inbox: mpsc::UnboundedSender<Inbox>,
}

impl EventSink for Reporting {
    fn event(&mut self, event: &PatchEvent) {
        self.state = Patch::evolve(mem::take(&mut self.state), event);
        if let Some(folded) = self.state.summary() {
            let _ = self
                .inbox
                .send(Inbox::Summary(rows::summary(self.patch, &folded)));
        }
    }

    fn warning(&mut self, text: &str) {
        warn!("patch {}: {text}", self.patch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
