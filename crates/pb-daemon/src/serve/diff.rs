//! `patch.diff`: what a run, or the whole phase, changed in the workdir,
//! read from the restore points Patchbay took (D40), and the patch's final
//! diff, read from its base commit.

use std::path::PathBuf;

use pb_core::{CommitSha, RunKey};
use pb_git::Diff;
use pb_proto::{DiffView, FileChange, RpcError};

use super::asks::refused;
use super::registry::internal;
use super::rows::RunPoints;
use crate::carry::OpenRestorePoints;
use crate::world::RepoRestorePoints;

/// The unified text a diff keeps at most, in bytes.
const CAP: u64 = 1 << 20;

/// What to compare, worked out on the registry's task so the git work can
/// run off it.
pub(super) struct Span {
    workdir: PathBuf,
    private_git_dir: PathBuf,
    /// None: the run has no restore point, or the workdir no base.
    from: Option<CommitSha>,
    /// None: the workdir as it is now.
    to: Option<CommitSha>,
}

impl Span {
    /// A run's restore point to where it last ended, else to the next run's
    /// start (a Rerun from start begins where the run it reruns did, so that
    /// would hide what the run did), else to the workdir; with no `run`, the
    /// phase's first restore point to the workdir.
    pub(super) fn new(
        points: &[RunPoints],
        run: Option<&RunKey>,
        workdir: PathBuf,
        private_git_dir: PathBuf,
    ) -> Result<Self, RpcError> {
        let (from, to) = match run {
            None => (points.iter().find_map(|run| run.start.clone()), None),
            Some(run) => {
                let Some(at) = points.iter().position(|points| &points.key == run) else {
                    return Err(refused(format!(
                        "run {run} is not in the patch's current phase"
                    )));
                };
                let ended = points[at].end.clone();
                let next = || points[at + 1..].iter().find_map(|run| run.start.clone());
                (points[at].start.clone(), ended.or_else(next))
            }
        };
        Ok(Self {
            workdir,
            private_git_dir,
            from,
            to,
        })
    }

    /// Everything from the patch's base commit to the workdir; unrecorded
    /// without a base.
    pub(super) fn final_diff(
        base: Option<CommitSha>,
        workdir: PathBuf,
        private_git_dir: PathBuf,
    ) -> Self {
        Self {
            workdir,
            private_git_dir,
            from: base,
            to: None,
        }
    }

    /// Reads the diff; blocks on git.
    pub(super) fn read(self) -> Result<DiffView, RpcError> {
        let Some(from) = self.from else {
            return Ok(DiffView::unrecorded());
        };
        if !self.workdir.is_dir() {
            return Err(refused("the patch's workdir is gone".to_string()));
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(digit: char) -> CommitSha {
        CommitSha::new(digit.to_string().repeat(40))
    }

    fn run(n: u32, start: Option<char>, end: Option<char>) -> RunPoints {
        RunPoints {
            key: format!("p1/work#{n}").parse().unwrap(),
            start: start.map(sha),
            end: end.map(sha),
        }
    }

    fn span(points: &[RunPoints], run: Option<u32>) -> Span {
        let key: Option<RunKey> = run.map(|n| format!("p1/work#{n}").parse().unwrap());
        Span::new(points, key.as_ref(), "/w".into(), "/g".into()).unwrap()
    }

    #[test]
    fn the_final_diff_of_a_dir_workdir_is_not_recorded() {
        // A `dir` workdir records no base commit; no workdir here is one yet,
        // so this is the span the daemon makes for it.
        let span = Span::final_diff(None, "/w".into(), "/g".into());

        let diff = span.read().unwrap();

        assert_eq!(diff, DiffView::unrecorded());
    }

    #[test]
    fn a_phase_whose_first_run_has_no_point_starts_at_the_next_one() {
        let points = [run(1, None, None), run(2, Some('b'), None)];

        let span = span(&points, None);

        assert_eq!(span.from, Some(sha('b')));
        assert_eq!(span.to, None);
    }

    #[test]
    fn an_ended_run_ends_at_its_own_end_point() {
        // Rerun from start: run 2 starts where run 1 did.
        let points = [run(1, Some('a'), Some('c')), run(2, Some('a'), None)];

        let span = span(&points, Some(1));

        assert_eq!((span.from, span.to), (Some(sha('a')), Some(sha('c'))));
    }

    #[test]
    fn a_run_with_no_end_point_ends_at_the_next_runs_start() {
        let points = [run(1, Some('a'), None), run(2, Some('b'), None)];

        let span = span(&points, Some(1));

        assert_eq!((span.from, span.to), (Some(sha('a')), Some(sha('b'))));
    }
}
