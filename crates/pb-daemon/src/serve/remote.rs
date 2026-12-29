//! A patch's `origin` URL, looked up beside the patches: the registry keeps
//! what was found, in memory only, so a restart looks it up again. Nothing
//! here touches a patch's actor.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use pb_core::PatchId;
use tokio::sync::{mpsc, oneshot};
use tokio::time::MissedTickBehavior;

use super::registry::Inbox;
use crate::stop;

/// How often the watcher looks at each repo's `origin`; a local read.
const CHECK: Duration = Duration::from_secs(5);

/// A listed patch, as far as its remote goes.
pub(super) struct Target {
    pub(super) patch: PatchId,
    pub(super) repo: PathBuf,
}

/// Looks up every listed patch's `origin` until the registry is gone or the
/// task is aborted.
pub(super) async fn watch(inbox: mpsc::UnboundedSender<Inbox>) {
    let mut tick = tokio::time::interval(stop::delay("PATCHBAY_REMOTE_CHECK_MS", CHECK));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // What the registry was last told of each patch.
    let mut told = HashMap::new();
    loop {
        tick.tick().await;
        if look(&inbox, &mut told).await.is_none() {
            return;
        }
    }
}

/// One look at every patch. `None` once the daemon is stopping.
async fn look(
    inbox: &mpsc::UnboundedSender<Inbox>,
    told: &mut HashMap<PatchId, Option<String>>,
) -> Option<()> {
    let (send, receive) = oneshot::channel();
    inbox.send(Inbox::RemoteTargets(send)).ok()?;
    let targets = receive.await.ok()?;
    told.retain(|patch, _| targets.iter().any(|target| target.patch == *patch));
    let found = tokio::task::spawn_blocking(move || read_git(targets))
        .await
        .ok()?;
    for (patch, url) in found {
        if told.get(&patch) != Some(&url) {
            told.insert(patch, url.clone());
            inbox.send(Inbox::Remote(patch, url)).ok()?;
        }
    }
    Some(())
}

/// Each target with its repo's `origin` URL, read once for each repo.
fn read_git(targets: Vec<Target>) -> Vec<(PatchId, Option<String>)> {
    let mut urls: HashMap<PathBuf, Option<String>> = HashMap::new();
    targets
        .into_iter()
        .map(|target| {
            let url = urls
                .entry(target.repo.clone())
                .or_insert_with(|| pb_git::remote_url(&target.repo));
            (target.patch, url.clone())
        })
        .collect()
}
