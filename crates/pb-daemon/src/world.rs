//! The world `serve` carries patches in: the system clock, random IDs and
//! restore points in the user's repo.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use jiff::Timestamp;
use pb_core::{AskId, CommitSha, ParseError, PatchId, SessionId, TerminalId};
use pb_git::{Diff, GitError, RestorePointName, RestorePoints, RestoreRepo};
use uuid::Uuid;

use crate::carry::{Clock, Ids, OpenRestorePoints};

/// The time now.
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// UUID v4s.
pub(crate) struct RandomIds;

impl Ids for RandomIds {
    fn patch(&mut self) -> PatchId {
        PatchId::from_uuid(Uuid::new_v4())
    }

    fn terminal(&mut self) -> TerminalId {
        TerminalId::from_uuid(Uuid::new_v4())
    }

    fn ask(&mut self) -> AskId {
        AskId::from_uuid(Uuid::new_v4())
    }

    fn session(&mut self) -> Result<SessionId, ParseError> {
        SessionId::new(Uuid::new_v4().to_string())
    }
}

/// Restore points in the workdir's own repo, or in `private_git_dir` for a
/// workdir outside git (D40).
pub(crate) struct RepoRestorePoints {
    pub(crate) private_git_dir: PathBuf,
}

impl RepoRestorePoints {
    /// The patch's own place for restore points outside git: `<data>/patches/<id>/restore.git`.
    pub(crate) fn of_patch(data: &Path, patch: PatchId) -> Self {
        Self {
            private_git_dir: data
                .join("patches")
                .join(patch.to_string())
                .join("restore.git"),
        }
    }
}

impl OpenRestorePoints for RepoRestorePoints {
    fn open(&self, workdir: &Path) -> Result<Box<dyn RestorePoints>, GitError> {
        let repo = RestoreRepo::open(workdir, &self.private_git_dir)?;
        let turn = turn_of((repo.git_dir().to_path_buf(), workdir.to_path_buf()));
        Ok(Box::new(Taking { repo, turn }))
    }
}

/// One turn per repo and workdir: the private index they stage in.
type Turn = Arc<Mutex<()>>;

/// A restore points' git dir and the workdir they record.
type TurnKey = (PathBuf, PathBuf);

/// The turns of the workdirs some caller has open. The patch's actor takes
/// and restores points while `patch.diff` stages the workdir off it, and git
/// fails whichever finds the other's index lock (pb-git's `RestorePoints`).
/// A lock around a file, not around domain state: the actor still owns that.
static TURNS: LazyLock<Mutex<HashMap<TurnKey, Weak<Mutex<()>>>>> = LazyLock::new(Mutex::default);

/// The turn of `key`, shared with every caller that has it open now.
fn turn_of(key: TurnKey) -> Turn {
    let mut turns = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
    turns.retain(|_, turn| turn.strong_count() > 0);
    if let Some(turn) = turns.get(&key).and_then(Weak::upgrade) {
        return turn;
    }
    let turn = Turn::default();
    turns.insert(key, Arc::downgrade(&turn));
    turn
}

/// A workdir's restore points, used one caller at a time.
struct Taking {
    repo: RestoreRepo,
    turn: Turn,
}

impl Taking {
    fn in_turn<T>(&self, work: impl FnOnce(&RestoreRepo) -> T) -> T {
        // A panic in another caller's git work leaves nothing half done here.
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        work(&self.repo)
    }
}

impl RestorePoints for Taking {
    fn take(&self, name: &RestorePointName) -> Result<CommitSha, GitError> {
        self.in_turn(|repo| repo.take(name))
    }

    fn restore(
        &self,
        point: &CommitSha,
        save_as: &RestorePointName,
    ) -> Result<CommitSha, GitError> {
        self.in_turn(|repo| repo.restore(point, save_as))
    }

    fn diff(&self, from: &CommitSha, to: &CommitSha, cap: u64) -> Result<Diff, GitError> {
        self.in_turn(|repo| repo.diff(from, to, cap))
    }

    fn diff_to_workdir(&self, from: &CommitSha, cap: u64) -> Result<Diff, GitError> {
        self.in_turn(|repo| repo.diff_to_workdir(from, cap))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb_git::RunBoundary;

    /// A git repo with one empty commit.
    fn repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "first",
            ],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap();
            assert!(status.success());
        }
        dir
    }

    /// `patch.diff` reads the workdir off the patch's actor while it takes
    /// restore points; neither may fail on the other's index lock.
    #[test]
    fn a_diff_to_the_workdir_never_costs_a_restore_point() {
        let repo = repo();
        let workdir = repo.path().canonicalize().unwrap();
        let data = tempfile::TempDir::new().unwrap();
        let patch = PatchId::from_uuid(Uuid::new_v4());
        let opened = RepoRestorePoints::of_patch(data.path(), patch);
        let name = |n: u32| RestorePointName {
            patch,
            run: format!("p1/work#{n}").parse().unwrap(),
            at: RunBoundary::Start,
        };
        let first = opened.open(&workdir).unwrap().take(&name(1)).unwrap();

        let reading = {
            let (workdir, data) = (workdir.clone(), data.path().to_path_buf());
            std::thread::spawn(move || {
                let points = RepoRestorePoints::of_patch(&data, patch);
                (0..40)
                    .map(|_| points.open(&workdir)?.diff_to_workdir(&first, 1 << 20))
                    .filter(Result::is_err)
                    .count()
            })
        };
        let failed_takes = (2..42)
            .map(|n| {
                std::fs::write(workdir.join("a.txt"), n.to_string()).unwrap();
                opened.open(&workdir)?.take(&name(n))
            })
            .filter(|taken| taken.as_ref().is_err())
            .count();

        assert_eq!(failed_takes, 0);
        assert_eq!(reading.join().unwrap(), 0);
    }
}
