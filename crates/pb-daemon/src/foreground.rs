//! The world `start` carries a patch in: the system clock, random IDs, the
//! user's repo, and this terminal for the human lines and the answers.

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use pb_core::{AskId, PatchEvent, PatchId, TerminalId, Why};
use pb_git::{GitError, RestorePoints, RestoreRepo};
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
}

/// Restore points in the workdir's own repo, or in `private_git_dir` for a
/// workdir outside git (D40).
pub(crate) struct RepoRestorePoints {
    pub(crate) private_git_dir: PathBuf,
}

impl OpenRestorePoints for RepoRestorePoints {
    fn open(&self, workdir: &Path) -> Result<Box<dyn RestorePoints>, GitError> {
        Ok(Box::new(RestoreRepo::open(workdir, &self.private_git_dir)?))
    }
}

/// Answers typed on stdin, after a `> ` prompt when stdin is a terminal.
pub(crate) struct StdinAnswers;

impl Answers for StdinAnswers {
    fn line(&mut self) -> Option<String> {
        let stdin = io::stdin();
        if stdin.is_terminal() {
            let mut out = io::stdout().lock();
            let _ = out.write_all(b"> ").and_then(|()| out.flush());
        }
        // Bytes, so a line that isn't UTF-8 is still a line to refuse, not the end.
        let mut line = Vec::new();
        match stdin.lock().read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(String::from_utf8_lossy(&line).into_owned()),
        }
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

/// `s1/test#1 · RunDone fail`: what the event is about, its type, and the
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
fn why_text(why: &Why) -> String {
    match why {
        Why::Ended(outcome) => format!("ended({outcome})"),
        Why::Cap => "cap".to_string(),
        Why::Exited => "exited".to_string(),
        Why::Limit { .. } => "limit".to_string(),
        Why::NoReport => "no report".to_string(),
        Why::Failed(want) => format!("failed({want})"),
        Why::Reopened => "reopened".to_string(),
        _ => format!("{why:?}"),
    }
}
