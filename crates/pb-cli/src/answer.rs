//! `patchbay answer`: a typed line becomes an `ask.answer`; closing with
//! delete over unfinished work is confirmed first (D47).

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;

use pb_proto::{
    AnswerAction, AskAnswer, AskId, AskKind, AskList, Empty, ErrorData, LineAction, Method,
    PatchList, code, read_answer,
};

use crate::client::{CallError, Client};
use crate::{Failure, naming, workflow};

/// Answers the ask `word` names with `line`.
pub(crate) fn run(client: &mut Client, word: &str, line: &str, yes: bool) -> Result<(), Failure> {
    let patches: PatchList = client.call(Method::PatchList)?;
    let asks: AskList = client.call(Method::AskList)?;
    let (ask, kind, repo) = match naming::ask(&asks.asks, &patches.patches, word) {
        Ok(open) => {
            let repo = patches
                .patches
                .iter()
                .find(|patch| patch.id == open.patch)
                .map(|patch| PathBuf::from(&patch.repo));
            (open.id, open.kind, repo)
        }
        // A whole id names an ask that may be closed by now: the daemon says so.
        Err(not_one) => match whole_id(word) {
            Some(ask) => (ask, AskKind::Next, None),
            None => return Err(Failure::Usage(not_one.0)),
        },
    };
    let read = read_answer(kind, line).map_err(|error| Failure::Usage(error.to_string()))?;
    let action = match read.action {
        Some(LineAction::Action(action)) => Some(action),
        Some(LineAction::FollowUp { workflow: named }) => {
            let repo = repo.unwrap_or_default();
            let source = workflow::source(&named, &repo).map_err(Failure::Usage)?;
            Some(AnswerAction::FollowUp { workflow: source })
        }
        Some(_) => {
            return Err(Failure::Usage(
                "an action this patchbay doesn't know".into(),
            ));
        }
        None => None,
    };
    let mut answer = AskAnswer {
        ask,
        choice: None,
        text: read.text,
        action,
        review: read.review,
        confirm: yes,
    };
    match client.call::<Empty>(Method::AskAnswer(answer.clone())) {
        Ok(Empty {}) => {}
        Err(CallError::Rpc(error)) if error.code == code::UNFINISHED_WORK => {
            let Some(ErrorData::UnfinishedWork {
                changed,
                commits,
                tip,
                locked,
            }) = error.data
            else {
                return Err(Failure::Daemon(error.message));
            };
            let lost = lost_text(&changed, commits, tip.as_deref(), locked.as_deref());
            if !io::stdin().is_terminal() {
                return Err(Failure::Daemon(format!(
                    "{lost}\nclosing would delete it; add --yes to delete anyway"
                )));
            }
            if !confirmed(&lost) {
                return Err(Failure::Daemon("not closed".to_string()));
            }
            answer.confirm = true;
            client.call::<Empty>(Method::AskAnswer(answer))?;
        }
        Err(CallError::Rpc(error)) if error.code == code::ASK_CLOSED => {
            return Err(Failure::Daemon(format!(
                "ask {ask} is closed: it was answered already"
            )));
        }
        Err(error) => return Err(error.into()),
    }
    println!("answered {ask}");
    Ok(())
}

/// `word` as an ask id, when it is a whole one.
fn whole_id(word: &str) -> Option<AskId> {
    serde_json::from_value(serde_json::Value::String(word.to_string())).ok()
}

/// What closing with delete would lose, one line each.
fn lost_text(changed: &[String], commits: u32, tip: Option<&str>, locked: Option<&str>) -> String {
    let mut lines = vec!["closing and deleting the workdir would lose:".to_string()];
    if !changed.is_empty() {
        lines.push(format!("  uncommitted changes: {}", changed.join(", ")));
    }
    if commits > 0 {
        let tip = tip.map_or_else(String::new, |tip| format!(" (tip {tip})"));
        lines.push(format!("  {commits} commits no other branch has{tip}"));
    }
    if let Some(why) = locked {
        lines.push(format!("  the workdir is locked: {why}"));
    }
    lines.join("\n")
}

/// Shows what would be lost and asks; only `y` or `yes` confirms.
fn confirmed(lost: &str) -> bool {
    println!("{lost}");
    print!("delete anyway? [y/N] ");
    let _ = io::stdout().flush();
    let mut reply = String::new();
    if io::stdin().lock().read_line(&mut reply).is_err() {
        return false;
    }
    matches!(reply.trim().to_lowercase().as_str(), "y" | "yes")
}
