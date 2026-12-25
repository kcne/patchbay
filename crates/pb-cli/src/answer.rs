//! `patchbay answer`: a typed line becomes an `ask.answer`, or the next
//! message of a finished patch; closing with delete over unfinished work is
//! confirmed first (D47).

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use pb_proto::{
    AnswerAction, AskAnswer, AskId, AskKind, AskList, Empty, ErrorData, LineAction, Method,
    PatchContinue, PatchFollowUp, PatchList, PatchStatus, PatchSummary, code, read_answer,
};

use crate::{Failure, naming, workflow};
use pb_client::{CallError, Client};

/// `--yes` confirms wherever it stands before the `--` reason; `line` without
/// it, and whether it was there.
pub(crate) fn take_yes(words: Vec<String>) -> (String, bool) {
    let reason = words
        .iter()
        .position(|word| word == "--")
        .unwrap_or(words.len());
    let yes = words[..reason].iter().any(|word| word == "--yes");
    let kept: Vec<String> = words
        .iter()
        .enumerate()
        .filter(|(at, word)| *at >= reason || *word != "--yes")
        .map(|(_, word)| word.clone())
        .collect();
    (kept.join(" "), yes)
}

/// Answers the ask `word` names with `line`.
pub(crate) fn run(client: &mut Client, word: &str, line: &str, yes: bool) -> Result<(), Failure> {
    let patches: PatchList = client.call(Method::PatchList)?;
    let asks: AskList = client.call(Method::AskList)?;
    let open = match naming::ask(&asks.asks, &patches.patches, word) {
        Ok(open) => open,
        // A finished patch takes its next message with no ask (D38).
        Err(_)
            if let Ok(patch) = naming::patch(&patches.patches, word)
                && patch.status == PatchStatus::Finished =>
        {
            return proceed(client, patch, line);
        }
        // A whole id that isn't open names an ask answered by now.
        Err(not_one) => match whole_id(word) {
            Some(ask) => return Err(closed(ask)),
            None => return Err(Failure::Usage(not_one.0)),
        },
    };
    let (ask, kind) = (open.id, open.kind);
    let repo = patches
        .patches
        .iter()
        .find(|patch| patch.id == open.patch)
        .map_or_else(PathBuf::default, |patch| PathBuf::from(&patch.repo));
    let mut answer = request(ask, kind, line, &repo, yes)?;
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
                    "{lost}\nclosing would delete it; to delete anyway: patchbay answer --yes {} {}",
                    shell_word(word),
                    pasteable(line),
                )));
            }
            if !confirmed(&lost) {
                return Err(Failure::Daemon("not closed".to_string()));
            }
            answer.confirm = true;
            client.call::<Empty>(Method::AskAnswer(answer))?;
        }
        Err(CallError::Rpc(error)) if error.code == code::ASK_CLOSED => return Err(closed(ask)),
        Err(error) => return Err(error.into()),
    }
    println!("answered {ask}");
    Ok(())
}

/// Sends `line` to the finished `patch`: `followup -- <text>` starts a fresh
/// session, `followup <workflow> <text>` that workflow, and any other line
/// carries on its phase.
fn proceed(client: &mut Client, patch: &PatchSummary, line: &str) -> Result<(), Failure> {
    let method = match message(line)? {
        Message::Continue(text) => Method::PatchContinue(PatchContinue {
            patch: patch.id,
            text,
        }),
        Message::FollowUp { workflow, text } => {
            let repo = PathBuf::from(&patch.repo);
            let workflow = workflow
                .map(|named| workflow::source(&named, &repo))
                .transpose()
                .map_err(Failure::Usage)?;
            Method::PatchFollowUp(PatchFollowUp {
                patch: patch.id,
                workflow,
                text,
            })
        }
    };
    client.call::<PatchSummary>(method)?;
    println!("sent to {}", patch.name);
    Ok(())
}

/// The next message a finished patch takes.
#[derive(Debug, PartialEq, Eq)]
enum Message {
    Continue(String),
    FollowUp {
        workflow: Option<String>,
        text: String,
    },
}

fn message(line: &str) -> Result<Message, Failure> {
    let line = line.trim();
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    let read = match word {
        "followup" => {
            let rest = rest.trim_start();
            let (named, text) = rest.split_once(' ').unwrap_or((rest, ""));
            match named {
                "" | "--" => Message::FollowUp {
                    workflow: None,
                    text: text.trim().to_string(),
                },
                _ => Message::FollowUp {
                    workflow: Some(named.to_string()),
                    text: after_separator(text).to_string(),
                },
            }
        }
        "continue" => Message::Continue(rest.trim().to_string()),
        _ => Message::Continue(line.to_string()),
    };
    match &read {
        // A workflow's first step may take no text; a session needs a message.
        Message::Continue(text)
        | Message::FollowUp {
            workflow: None,
            text,
        } if text.is_empty() => Err(Failure::Usage(
            "type the next message: `<text>` or `followup [workflow] -- <text>`".into(),
        )),
        _ => Ok(read),
    }
}

/// `text` without the lone `--` that separates it from a follow-up's workflow.
fn after_separator(text: &str) -> &str {
    let text = text.trim();
    match text.strip_prefix("--") {
        Some(after) if after.is_empty() || after.starts_with(char::is_whitespace) => after.trim(),
        _ => text,
    }
}

/// The `ask.answer` that `line` makes for the ask `ask` of `kind`; a follow-up
/// workflow is read from `repo`.
pub(crate) fn request(
    ask: AskId,
    kind: AskKind,
    line: &str,
    repo: &Path,
    confirm: bool,
) -> Result<AskAnswer, Failure> {
    if kind == AskKind::Permission {
        let (choice, text) = permission_choice(line)?;
        return Ok(AskAnswer {
            ask,
            choice: Some(choice),
            text,
            action: None,
            review: None,
            confirm,
        });
    }
    // A session follow-up, spelled as a finished patch takes it.
    if kind == AskKind::Next
        && let Some(("followup", rest)) = line.trim().split_once(char::is_whitespace)
        && rest.split_whitespace().next() == Some("--")
    {
        let text = after_separator(rest);
        if text.is_empty() {
            return Err(Failure::Usage("`followup --` needs a message".into()));
        }
        return Ok(AskAnswer {
            ask,
            choice: None,
            text: Some(text.to_string()),
            action: Some(AnswerAction::FollowUp { workflow: None }),
            review: None,
            confirm,
        });
    }
    let mut read = read_answer(kind, line).map_err(|error| Failure::Usage(error.to_string()))?;
    if let Some(LineAction::FollowUp { .. }) = read.action {
        read.text = read
            .text
            .map(|text| after_separator(&text).to_string())
            .filter(|text| !text.is_empty());
    }
    let action = match read.action {
        Some(LineAction::Action(action)) => Some(action),
        Some(LineAction::FollowUp { workflow: named }) => {
            let source = workflow::source(&named, repo).map_err(Failure::Usage)?;
            Some(AnswerAction::FollowUp {
                workflow: Some(source),
            })
        }
        Some(_) => {
            return Err(Failure::Usage(
                "an action this patchbay doesn't know".into(),
            ));
        }
        None => None,
    };
    Ok(AskAnswer {
        ask,
        choice: None,
        text: read.text,
        action,
        review: read.review,
        confirm,
    })
}

/// A `permission` ask's line: `allow`, `always`, or `deny` and the reason the agent reads.
fn permission_choice(line: &str) -> Result<(String, Option<String>), Failure> {
    let line = line.trim();
    let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let rest = rest.trim();
    match word {
        "allow" | "always" if rest.is_empty() => Ok((word.to_string(), None)),
        "deny" => Ok((
            "deny".to_string(),
            (!rest.is_empty()).then(|| rest.to_string()),
        )),
        _ => Err(Failure::Usage(
            "a permission ask takes `allow`, `always` or `deny [reason]`".to_string(),
        )),
    }
}

fn closed(ask: AskId) -> Failure {
    Failure::Daemon(format!("ask {ask} is closed: it was answered already"))
}

/// `word` as an ask id, when it is a whole one.
fn whole_id(word: &str) -> Option<AskId> {
    serde_json::from_value(serde_json::Value::String(word.to_string())).ok()
}

/// `line` as shell words that give it back: the reason after `--` stays one word.
fn pasteable(line: &str) -> String {
    // `take_yes` joined the words with single spaces, so this splits them back.
    let words: Vec<&str> = line.split(' ').collect();
    let reason = words.iter().position(|word| *word == "--");
    let head = &words[..reason.unwrap_or(words.len())];
    let mut quoted: Vec<String> = head.iter().map(|word| shell_word(word)).collect();
    if let Some(at) = reason {
        quoted.push("--".to_string());
        quoted.push(shell_word(&words[at + 1..].join(" ")));
    }
    quoted.join(" ")
}

/// `word` as one shell word: as it is when it is plain, else single-quoted.
fn shell_word(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:@%+=,".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// What closing with delete would lose, one line each.
pub(crate) fn lost_text(
    changed: &[String],
    commits: u32,
    tip: Option<&str>,
    locked: Option<&str>,
) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn permission(line: &str) -> Result<AskAnswer, Failure> {
        request(
            whole_id("00000000-0000-0000-0000-000000000001").expect("an id"),
            AskKind::Permission,
            line,
            Path::new("."),
            false,
        )
    }

    #[test]
    fn cli_answer_sends_allow_and_deny_as_a_choice() {
        let (Ok(allow), Ok(deny), Ok(bare)) = (
            permission("allow"),
            permission("deny don't publish"),
            permission("deny"),
        ) else {
            panic!("allow and deny are answers");
        };

        assert_eq!(allow.choice.as_deref(), Some("allow"));
        assert_eq!(allow.text, None);
        assert_eq!(deny.choice.as_deref(), Some("deny"));
        assert_eq!(deny.text.as_deref(), Some("don't publish"));
        assert_eq!(bare.text, None);
    }

    #[test]
    fn answer_always_sends_the_choice() {
        let Ok(always) = permission("always") else {
            panic!("always is an answer");
        };

        assert_eq!(always.choice.as_deref(), Some("always"));
        assert_eq!(always.text, None);
        assert!(matches!(permission("always x"), Err(Failure::Usage(_))));
    }

    #[test]
    fn a_permission_ask_answered_with_free_text_is_a_usage_error_naming_allow_and_deny() {
        for line in ["sure", "allow it", "yes please"] {
            let Err(Failure::Usage(message)) = permission(line) else {
                panic!("{line}: not a usage error");
            };

            assert!(
                message.contains("allow") && message.contains("deny"),
                "{message}"
            );
        }
    }

    // qa #219: the words around allow and deny.
    #[test]
    fn qa_permission_words_take_surrounding_and_inner_whitespace() {
        let (Ok(allow), Ok(deny)) = (permission("  allow \n"), permission("deny\t open  a PR "))
        else {
            panic!("allow and deny are answers");
        };

        assert_eq!(allow.choice.as_deref(), Some("allow"));
        assert_eq!(allow.text, None);
        assert_eq!(deny.choice.as_deref(), Some("deny"));
        assert_eq!(deny.text.as_deref(), Some("open  a PR"));
    }

    #[test]
    fn qa_an_empty_line_or_a_word_starting_with_deny_is_a_usage_error() {
        for line in ["", "   ", "denying", "allowed"] {
            assert!(
                matches!(permission(line), Err(Failure::Usage(_))),
                "{line:?}: not a usage error"
            );
        }
    }

    #[test]
    fn a_next_asks_line_takes_the_followup_forms_a_finished_patch_does() {
        let next = |line: &str| {
            let ask = whole_id("00000000-0000-0000-0000-000000000001").expect("an id");
            request(ask, AskKind::Next, line, Path::new("."), false)
                .ok()
                .map(|answer| (answer.action, answer.text))
        };
        let session = Some(AnswerAction::FollowUp { workflow: None });

        assert_eq!(
            next("followup -- fix it"),
            Some((session, Some("fix it".to_string())))
        );
        assert_eq!(next("followup --"), None);
    }

    #[test]
    fn answer_followup_with_a_workflow_strips_the_separator() {
        let followup = |text: &str| {
            Some(Message::FollowUp {
                workflow: Some("lint".into()),
                text: text.into(),
            })
        };

        assert_eq!(message("followup lint -- fix it").ok(), followup("fix it"));
        assert_eq!(message("followup lint --").ok(), followup(""));
        assert_eq!(message("followup lint --\tfix it").ok(), followup("fix it"));
        assert_eq!(message("followup lint --x").ok(), followup("--x"));
    }
}
