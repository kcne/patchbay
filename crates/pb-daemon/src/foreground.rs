//! The world `start` carries a patch in: the system clock, random IDs, the
//! user's repo, and this terminal for the human lines and the answers.

use std::collections::HashMap;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use jiff::Timestamp;
use pb_core::{AskId, CommitSha, ParseError, PatchEvent, PatchId, SessionId, TerminalId, Why};
use pb_git::{Diff, GitError, RestorePointName, RestorePoints, RestoreRepo};
use serde_json::Value;
use uuid::Uuid;

use crate::answer::Answers;
use crate::carry::{AskView, Clock, EventSink, Ids, OpenRestorePoints};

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

/// Answers typed on stdin, after a `> ` prompt when stdin is a terminal.
pub(crate) struct StdinAnswers;

impl Answers for StdinAnswers {
    fn line(&mut self) -> io::Result<Option<String>> {
        let stdin = io::stdin();
        let mut stdout = io::stdout();
        let prompt: Option<&mut dyn Write> = if stdin.is_terminal() {
            Some(&mut stdout)
        } else {
            None
        };
        read_line(&mut stdin.lock(), prompt)
    }
}

/// Reads one line from `input`, after a `> ` prompt on `prompt` when there is
/// one; `None` once the input has ended. A failed read is an error, not the
/// end: the person didn't choose to stop answering.
fn read_line(
    input: &mut dyn BufRead,
    prompt: Option<&mut dyn Write>,
) -> io::Result<Option<String>> {
    let mut prompt = prompt;
    if let Some(out) = prompt.as_mut() {
        let _ = out.write_all(b"> ").and_then(|()| out.flush());
    }
    // Bytes, so a line that isn't UTF-8 is still a line to refuse, not the end.
    let mut line = Vec::new();
    let read = input.read_until(b'\n', &mut line);
    // Ctrl-D and a failed read echo nothing: end the prompt's line for what prints next.
    if let (Ok(0) | Err(_), Some(out)) = (&read, prompt) {
        let _ = out.write_all(b"\n");
    }
    match read? {
        0 => Ok(None),
        _ => Ok(Some(String::from_utf8_lossy(&line).into_owned())),
    }
}

/// Prints each event as one human line, warnings to stderr.
pub(crate) struct TerminalLines;

impl EventSink for TerminalLines {
    fn event(&mut self, event: &PatchEvent) {
        say(&human_line(event));
    }

    fn warning(&mut self, text: &str) {
        // Like `say`, for stderr.
        let _ = writeln!(io::stderr().lock(), "warning: {text}");
    }
}

/// Prints one line to stdout. A closed stdout (`| head`) doesn't stop the
/// patch: its runs go on and the log is the record, so the error is dropped
/// where `println!` would panic mid-run.
pub(crate) fn say(text: &str) {
    let _ = writeln!(io::stdout().lock(), "{text}");
}

/// `p1/test#1 · RunDone fail`: what the event is about, its type, and the
/// one detail worth reading.
pub(crate) fn human_line(event: &PatchEvent) -> String {
    let json = event.to_json();
    let field = |name: &str| json.get(name).and_then(Value::as_str).map(str::to_owned);
    let about = field("key")
        .or_else(|| field("from"))
        .or_else(|| field("run"))
        .unwrap_or_else(|| "patch".to_string());
    let mut line = format!("{about} · {}", field("type").unwrap_or_default());
    let detail = match event {
        PatchEvent::PatchOpened { branch, .. } => Some(branch.as_str().to_owned()),
        PatchEvent::WorkdirReady { path, .. } => Some(path.display().to_string()),
        PatchEvent::EffectFailed { error, .. } => Some(error.clone()),
        PatchEvent::AskOpened { kind, why, .. } => Some(match why {
            Some(why) => format!("{kind} {}", why_text(why)),
            None => kind.to_string(),
        }),
        _ => field("outcome"),
    };
    if let Some(detail) = detail {
        line.push(' ');
        line.push_str(&detail);
    }
    line
}

/// How an ask prints when the patch waits on it.
pub(crate) fn ask_text(ask: &AskView) -> String {
    let mut head = format!("ask {} · {}", ask.ask, ask.kind);
    if let Some(why) = &ask.why {
        head.push_str(&format!(" · {}", why_text(why)));
    }
    if let Some(run) = &ask.run {
        head.push_str(&format!(" · {run}"));
    }
    format!("{head}\n  {}", ask.text)
}

/// A `next` ask's why, as D38 names it: `ended(success)`, `cap`, `failed(workdir)`…
pub(crate) fn why_text(why: &Why) -> String {
    match why {
        Why::Ended(outcome) => format!("ended({outcome})"),
        Why::Cap => "cap".to_string(),
        Why::Exited => "exited".to_string(),
        Why::Limit { resets_at } => format!("limit, resets {resets_at}"),
        Why::NoReport => "no report".to_string(),
        Why::Failed(want) => format!("failed({want})"),
        Why::Reopened => "reopened".to_string(),
        _ => format!("{why:?}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, BufReader, Read};

    use super::*;
    use pb_git::RunBoundary;

    /// A stdin that fails on read, as a closed or broken terminal does.
    struct Broken;

    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("broken stdin"))
        }
    }

    #[test]
    fn prompt_comes_before_the_line_on_a_terminal() {
        let mut out = Vec::new();

        let line = read_line(&mut "close\n".as_bytes(), Some(&mut out)).unwrap();

        assert_eq!(out, b"> ");
        assert_eq!(line.as_deref(), Some("close\n"));
    }

    #[test]
    fn no_prompt_off_a_terminal() {
        let line = read_line(&mut "close\n".as_bytes(), None).unwrap();

        assert_eq!(line.as_deref(), Some("close\n"));
    }

    #[test]
    fn ended_input_is_none() {
        let line = read_line(&mut "".as_bytes(), None).unwrap();

        assert_eq!(line, None);
    }

    #[test]
    fn ended_input_after_a_prompt_ends_the_prompt_line() {
        let mut out = Vec::new();

        let line = read_line(&mut "".as_bytes(), Some(&mut out)).unwrap();

        // Ctrl-D echoes nothing, so what prints next would follow `> `.
        assert_eq!(out, b"> \n");
        assert_eq!(line, None);
    }

    #[test]
    fn a_failed_read_is_an_error_not_the_end() {
        let read = read_line(&mut BufReader::new(Broken), None);

        assert_eq!(read.unwrap_err().to_string(), "broken stdin");
    }

    #[test]
    fn a_failed_read_after_a_prompt_ends_the_prompt_line() {
        let mut out = Vec::new();

        let read = read_line(&mut BufReader::new(Broken), Some(&mut out));

        // The error prints next and would follow `> `.
        assert_eq!(out, b"> \n");
        assert_eq!(read.unwrap_err().to_string(), "broken stdin");
    }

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
