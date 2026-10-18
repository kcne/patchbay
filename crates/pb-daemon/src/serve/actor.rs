//! A patch's actor: one blocking thread that owns the patch's log and
//! `CarriedPatch`, carries it, and tells the registry what happened.

use std::mem;
use std::path::PathBuf;

use pb_core::{Decider, Patch, PatchEvent, PatchId, PatchState};
use pb_git::GitCli;
use pb_harness::claude_code::claude_program;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::registry::Inbox;
use super::wire;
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
    pub(super) stopping: watch::Receiver<bool>,
    pub(super) endings: Endings,
    pub(super) handle: Handle,
}

/// Carries `patch` until it closes, waits on an ask, or the daemon stops. A
/// carry that fails makes this patch stuck and nothing else.
pub(super) fn run(patch: PatchId, tools: &Actors) {
    let ending = Ending::new();
    tools.endings.register(&ending);
    // A signal before the registration found nobody to end.
    if *tools.stopping.borrow() {
        ending.end();
    }
    if let Err(error) = carry(patch, &ending, tools) {
        stuck(patch, format!("{error:#}"), &tools.inbox);
    }
    tools.endings.unregister(&ending);
}

/// Waits for `patch`'s actor to end.
pub(super) async fn outlive(
    _patch: PatchId,
    actor: JoinHandle<()>,
    _inbox: mpsc::UnboundedSender<Inbox>,
) {
    let _ = actor.await;
}

/// Lists `patch` stuck and says why on stderr, the daemon's log until #243.
pub(super) fn stuck(patch: PatchId, error: String, inbox: &mpsc::UnboundedSender<Inbox>) {
    eprintln!("error: patch {patch} is stuck: {error}");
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
            let mut stopping = tools.stopping.clone();
            let _ = tools.handle.block_on(stopping.wait_for(|stopped| *stopped));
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
                .send(Inbox::Summary(wire::summary(self.patch, &folded)));
        }
    }

    fn warning(&mut self, text: &str) {
        eprintln!("warning: patch {}: {text}", self.patch);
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
