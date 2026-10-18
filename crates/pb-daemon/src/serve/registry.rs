//! The server's list of patches: one task owns it, and everything else
//! talks to it through [`Inbox`] (actors over locks).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::Context;
use pb_core::{PatchId, PatchStatus};
use pb_proto::{PatchSummary, Stuck};
use tokio::sync::{mpsc, oneshot};
use tracing::{error, info_span};
use uuid::Uuid;

use super::rows;
use crate::carry::CarriedPatch;
use crate::log::{LogError, PatchLog};

/// What reaches the task that owns the list.
pub(super) enum Inbox {
    /// A patch's actor recorded an event.
    Summary(PatchSummary),
    /// A patch's actor couldn't carry it on.
    Stuck(PatchId, String),
    /// A client wants every patch.
    List(oneshot::Sender<Vec<PatchSummary>>),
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

/// Owns the list until every sender is gone.
pub(super) async fn keep(found: Vec<PatchSummary>, mut inbox: mpsc::UnboundedReceiver<Inbox>) {
    let mut patches: BTreeMap<String, PatchSummary> = found
        .into_iter()
        .map(|summary| (summary.id.to_string(), summary))
        .collect();
    while let Some(message) = inbox.recv().await {
        match message {
            Inbox::Summary(summary) => {
                patches.insert(summary.id.to_string(), summary);
            }
            Inbox::Stuck(patch, error) => {
                if let Some(summary) = patches.get_mut(&patch.to_string()) {
                    summary.stuck = Some(Stuck { error });
                }
            }
            Inbox::List(reply) => {
                let _ = reply.send(patches.values().cloned().collect());
            }
        }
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
}
