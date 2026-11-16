//! `patch.diff`: what a run, or the whole phase, changed in the workdir,
//! read from the restore points Patchbay took (D40).

use std::path::PathBuf;

use pb_core::{CommitSha, RunKey};
use pb_git::Diff;
use pb_proto::{DiffView, FileChange, RpcError};

use super::asks::refused;
use super::registry::internal;
use super::rows::RunPoints;
use crate::carry::OpenRestorePoints;
use crate::foreground::RepoRestorePoints;

/// The unified text a diff keeps at most, in bytes.
const CAP: u64 = 1 << 20;

/// What to compare, worked out on the registry's task so the git work can
/// run off it.
pub(super) struct Span {
    workdir: PathBuf,
    private_git_dir: PathBuf,
    /// None: the run has no restore point.
    from: Option<CommitSha>,
    /// None: the workdir as it is now.
    to: Option<CommitSha>,
}

impl Span {
    /// A run's restore point to the next run's, or to the workdir for the
    /// newest; with no `run`, the phase's first run's point to the workdir.
    pub(super) fn new(
        points: &[RunPoints],
        run: Option<&RunKey>,
        workdir: PathBuf,
        private_git_dir: PathBuf,
    ) -> Result<Self, RpcError> {
        let (from, to) = match run {
            None => (points.first().and_then(|run| run.start.clone()), None),
            Some(run) => {
                let Some(at) = points.iter().position(|points| &points.key == run) else {
                    return Err(refused(format!(
                        "run {run} is not in the patch's current phase"
                    )));
                };
                let next = points[at + 1..].iter().find_map(|run| run.start.clone());
                (points[at].start.clone(), next)
            }
        };
        Ok(Self {
            workdir,
            private_git_dir,
            from,
            to,
        })
    }

    /// Reads the diff; blocks on git.
    pub(super) fn read(self) -> Result<DiffView, RpcError> {
        let Some(from) = self.from else {
            return Ok(DiffView::unrecorded());
        };
        // Opened as the patch's actor opens them, so this read waits its turn
        // with the actor's restore points instead of failing either.
        let points = RepoRestorePoints {
            private_git_dir: self.private_git_dir,
        }
        .open(&self.workdir)
        .map_err(|error| failed(&error))?;
        let diff = match &self.to {
            Some(to) => points.diff(&from, to, CAP),
            None => points.diff_to_workdir(&from, CAP),
        }
        .map_err(|error| failed(&error))?;
        Ok(view(diff))
    }
}

fn view(diff: Diff) -> DiffView {
    DiffView {
        recorded: true,
        files: diff
            .files
            .into_iter()
            .map(|file| FileChange {
                path: file.path.display().to_string(),
                added: file.added,
                removed: file.removed,
            })
            .collect(),
        unified: diff.unified,
        cut: diff.cut,
    }
}

fn failed(error: &pb_git::GitError) -> RpcError {
    internal(format!("couldn't read the diff: {error}"))
}
