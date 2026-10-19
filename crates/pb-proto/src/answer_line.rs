//! Reading one line a person typed as the answer to an ask (D38, D46):
//! `continue`, `rerun from-start`, `goto fix`, `followup lint`, `close
//! dropped -- flaky` on a `next` ask; `approve` or `changes <comments>` on a
//! `review` ask. Pure: a Follow up's workflow is still only its name here.

use pb_core::{AskKind, StepId};
use thiserror::Error;

use crate::method::{AnswerAction, Cleanup, Resolution, ReviewAnswer};

/// What a line said: an action, a review answer and text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerLine {
    pub action: Option<LineAction>,
    pub review: Option<ReviewAnswer>,
    pub text: Option<String>,
}

/// A `next` ask's action; a Follow up names its workflow by name or path.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineAction {
    Action(AnswerAction),
    FollowUp { workflow: String },
}

/// Why a line isn't an answer; printed before asking again.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LineError {
    #[error("type an answer")]
    Empty,
    #[error("goto needs a step: `goto <step> [note]`")]
    MissingStep,
    #[error("`{step}` isn't a step id: {reason}")]
    BadStep { step: String, reason: String },
    #[error("followup needs a workflow: `followup <name or path> [input]`")]
    MissingWorkflow,
    #[error("close takes done or dropped, keep or delete, then `-- reason`; not `{0}`")]
    CloseWord(String),
    #[error("close takes one of `{first}` and `{second}`")]
    CloseClash { first: String, second: String },
}

/// Reads `line` as an answer to an ask of `kind`.
pub fn read_answer(kind: AskKind, line: &str) -> Result<AnswerLine, LineError> {
    let line = line.trim();
    if line.is_empty() {
        return Err(LineError::Empty);
    }
    match kind {
        AskKind::Next => next_answer(line),
        AskKind::Review => Ok(review_answer(line)),
        // A harness's own asks (#128) take the line as their text.
        _ => Ok(AnswerLine {
            action: None,
            review: None,
            text: Some(line.to_owned()),
        }),
    }
}

/// A `next` ask's line: an action word first, else the whole line continues.
fn next_answer(line: &str) -> Result<AnswerLine, LineError> {
    let (word, rest) = first_word(line);
    let (action, text) = match word {
        "continue" => (LineAction::Action(AnswerAction::Continue), rest),
        "rerun" => {
            let (from, note) = first_word(rest);
            match from {
                "from-start" => (
                    LineAction::Action(AnswerAction::Rerun { from_start: true }),
                    note,
                ),
                _ => (
                    LineAction::Action(AnswerAction::Rerun { from_start: false }),
                    rest,
                ),
            }
        }
        "goto" => {
            let (step, note) = first_word(rest);
            if step.is_empty() {
                return Err(LineError::MissingStep);
            }
            let step = StepId::new(step).map_err(|error| LineError::BadStep {
                step: step.to_owned(),
                reason: error.to_string(),
            })?;
            (LineAction::Action(AnswerAction::GoToStep { step }), note)
        }
        "followup" => {
            let (workflow, input) = first_word(rest);
            if workflow.is_empty() {
                return Err(LineError::MissingWorkflow);
            }
            let workflow = workflow.to_owned();
            (LineAction::FollowUp { workflow }, input)
        }
        "close" => {
            let (words, reason) = close_reason(rest);
            (LineAction::Action(close(words)?), reason.trim())
        }
        _ => (LineAction::Action(AnswerAction::Continue), line),
    };
    Ok(AnswerLine {
        action: Some(action),
        review: None,
        text: some_text(text),
    })
}

/// Close's words and its reason: what follows the first `--` that stands
/// alone, so `done--x` stays one word to refuse.
fn close_reason(rest: &str) -> (&str, &str) {
    let alone = |at: usize| {
        let before = rest[..at].chars().next_back();
        let after = rest[at + 2..].chars().next();
        before.is_none_or(char::is_whitespace) && after.is_none_or(char::is_whitespace)
    };
    rest.match_indices("--")
        .map(|(at, _)| at)
        .find(|at| alone(*at))
        .map_or((rest, ""), |at| (&rest[..at], &rest[at + 2..]))
}

/// Close's words: done or dropped, keep or delete, in any order; done and
/// keep when left out. Strict, so a typo never closes the wrong way.
fn close(words: &str) -> Result<AnswerAction, LineError> {
    let mut resolution: Option<(&str, Resolution)> = None;
    let mut cleanup: Option<(&str, Cleanup)> = None;
    for word in words.split_whitespace() {
        match word {
            "done" | "dropped" => {
                let chosen = if word == "done" {
                    Resolution::Done
                } else {
                    Resolution::Dropped
                };
                if let Some((first, _)) = resolution {
                    return Err(clash(first, word));
                }
                resolution = Some((word, chosen));
            }
            "keep" | "delete" => {
                let chosen = if word == "keep" {
                    Cleanup::Keep
                } else {
                    Cleanup::Delete
                };
                if let Some((first, _)) = cleanup {
                    return Err(clash(first, word));
                }
                cleanup = Some((word, chosen));
            }
            _ => return Err(LineError::CloseWord(word.to_owned())),
        }
    }
    Ok(AnswerAction::Close {
        resolution: resolution.map_or(Resolution::Done, |(_, chosen)| chosen),
        cleanup: cleanup.map_or(Cleanup::Keep, |(_, chosen)| chosen),
    })
}

fn clash(first: &str, second: &str) -> LineError {
    LineError::CloseClash {
        first: first.to_owned(),
        second: second.to_owned(),
    }
}

/// A `review` ask's line: `approve`, `changes [fresh] <comments>`, else the
/// whole line is the comments.
fn review_answer(line: &str) -> AnswerLine {
    let (word, rest) = first_word(line);
    let (review, text) = match word {
        "approve" => (ReviewAnswer::Approve, rest),
        "changes" => match first_word(rest) {
            ("fresh", comments) => (ReviewAnswer::Changes { fresh: true }, comments),
            _ => (ReviewAnswer::Changes { fresh: false }, rest),
        },
        _ => (ReviewAnswer::Changes { fresh: false }, line),
    };
    AnswerLine {
        action: None,
        review: Some(review),
        text: some_text(text),
    }
}

/// The first word and the rest, both trimmed; empty when there is none.
fn first_word(text: &str) -> (&str, &str) {
    let text = text.trim();
    match text.split_once(char::is_whitespace) {
        Some((word, rest)) => (word, rest.trim()),
        None => (text, ""),
    }
}

fn some_text(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(line: &str) -> AnswerLine {
        read_answer(AskKind::Next, line).unwrap()
    }

    fn review(line: &str) -> AnswerLine {
        read_answer(AskKind::Review, line).unwrap()
    }

    fn action(action: AnswerAction, text: Option<&str>) -> AnswerLine {
        AnswerLine {
            action: Some(LineAction::Action(action)),
            review: None,
            text: text.map(str::to_owned),
        }
    }

    fn close(resolution: Resolution, cleanup: Cleanup, reason: Option<&str>) -> AnswerLine {
        action(
            AnswerAction::Close {
                resolution,
                cleanup,
            },
            reason,
        )
    }

    fn reviewed(review: ReviewAnswer, text: Option<&str>) -> AnswerLine {
        AnswerLine {
            action: None,
            review: Some(review),
            text: text.map(str::to_owned),
        }
    }

    fn step(id: &str) -> StepId {
        StepId::new(id).unwrap()
    }

    #[test]
    fn continue_alone_has_no_text() {
        let answer = next("continue");

        assert_eq!(answer, action(AnswerAction::Continue, None));
    }

    #[test]
    fn continue_takes_the_rest_as_text() {
        let answer = next("  continue   try the other port ");

        assert_eq!(
            answer,
            action(AnswerAction::Continue, Some("try the other port"))
        );
    }

    #[test]
    fn rerun_alone_starts_fresh_without_restoring() {
        let answer = next("rerun");

        assert_eq!(
            answer,
            action(AnswerAction::Rerun { from_start: false }, None)
        );
    }

    #[test]
    fn rerun_note_is_text() {
        let answer = next("rerun the cache was cold");

        assert_eq!(
            answer,
            action(
                AnswerAction::Rerun { from_start: false },
                Some("the cache was cold")
            )
        );
    }

    #[test]
    fn rerun_from_start_restores_and_takes_a_note() {
        let answer = next("rerun from-start clean slate");

        assert_eq!(
            answer,
            action(
                AnswerAction::Rerun { from_start: true },
                Some("clean slate")
            )
        );
    }

    #[test]
    fn goto_names_the_step_and_takes_a_note() {
        let answer = next("goto fix the test is flaky");

        assert_eq!(
            answer,
            action(
                AnswerAction::GoToStep { step: step("fix") },
                Some("the test is flaky")
            )
        );
    }

    #[test]
    fn goto_without_a_step_is_rejected() {
        let error = read_answer(AskKind::Next, "goto").unwrap_err();

        assert_eq!(error, LineError::MissingStep);
    }

    #[test]
    fn goto_with_a_step_that_cant_be_an_id_is_rejected() {
        let error = read_answer(AskKind::Next, "goto Fix!").unwrap_err();

        assert!(matches!(error, LineError::BadStep { .. }), "{error:?}");
    }

    #[test]
    fn followup_names_its_workflow_and_takes_input() {
        let answer = next("followup lint only the changed files");

        assert_eq!(
            answer,
            AnswerLine {
                action: Some(LineAction::FollowUp {
                    workflow: "lint".to_owned()
                }),
                review: None,
                text: Some("only the changed files".to_owned()),
            }
        );
    }

    #[test]
    fn followup_keeps_a_path_as_typed() {
        let answer = next("followup ../flows/ship.toml");

        assert_eq!(
            answer.action,
            Some(LineAction::FollowUp {
                workflow: "../flows/ship.toml".to_owned()
            })
        );
        assert_eq!(answer.text, None);
    }

    #[test]
    fn followup_without_a_workflow_is_rejected() {
        let error = read_answer(AskKind::Next, "followup").unwrap_err();

        assert_eq!(error, LineError::MissingWorkflow);
    }

    #[test]
    fn close_alone_is_done_and_keeps_the_workdir() {
        let answer = next("close");

        assert_eq!(answer, close(Resolution::Done, Cleanup::Keep, None));
    }

    #[test]
    fn close_takes_its_words_in_any_order() {
        let one = next("close delete dropped");
        let other = next("close dropped delete");

        let expected = close(Resolution::Dropped, Cleanup::Delete, None);
        assert_eq!(one, expected);
        assert_eq!(other, expected);
    }

    #[test]
    fn close_takes_either_word_alone() {
        assert_eq!(
            next("close dropped"),
            close(Resolution::Dropped, Cleanup::Keep, None)
        );
        assert_eq!(
            next("close delete"),
            close(Resolution::Done, Cleanup::Delete, None)
        );
        assert_eq!(
            next("close done keep"),
            close(Resolution::Done, Cleanup::Keep, None)
        );
    }

    #[test]
    fn close_reason_follows_two_dashes() {
        let answer = next("close dropped -- flaky, not worth it");

        assert_eq!(
            answer,
            close(
                Resolution::Dropped,
                Cleanup::Keep,
                Some("flaky, not worth it")
            )
        );
    }

    #[test]
    fn close_with_an_empty_reason_has_none() {
        let answer = next("close --  ");

        assert_eq!(answer, close(Resolution::Done, Cleanup::Keep, None));
    }

    #[test]
    fn close_with_an_unknown_word_is_rejected() {
        let error = read_answer(AskKind::Next, "close dleete").unwrap_err();

        assert_eq!(error, LineError::CloseWord("dleete".to_owned()));
    }

    #[test]
    fn close_dashes_inside_a_word_are_no_separator() {
        let error = read_answer(AskKind::Next, "close done--x").unwrap_err();

        assert_eq!(error, LineError::CloseWord("done--x".to_owned()));
    }

    #[test]
    fn close_reason_keeps_its_own_dashes() {
        let answer = next("close dropped -- flaky--twice -- maybe");

        assert_eq!(
            answer,
            close(
                Resolution::Dropped,
                Cleanup::Keep,
                Some("flaky--twice -- maybe")
            )
        );
    }

    #[test]
    fn close_with_clashing_words_is_rejected() {
        for line in ["close done dropped", "close keep delete", "close keep keep"] {
            let error = read_answer(AskKind::Next, line).unwrap_err();

            assert!(
                matches!(error, LineError::CloseClash { .. }),
                "{line}: {error:?}"
            );
        }
    }

    #[test]
    fn any_other_line_continues_with_the_line_as_text() {
        let answer = next("the port is taken, use 4001");

        assert_eq!(
            answer,
            action(AnswerAction::Continue, Some("the port is taken, use 4001"))
        );
    }

    #[test]
    fn action_words_only_count_as_the_first_word() {
        let answer = next("please close it");

        assert_eq!(
            answer,
            action(AnswerAction::Continue, Some("please close it"))
        );
    }

    #[test]
    fn empty_line_is_rejected() {
        for kind in [AskKind::Next, AskKind::Review] {
            let error = read_answer(kind, "   ").unwrap_err();

            assert_eq!(error, LineError::Empty);
        }
    }

    #[test]
    fn approve_approves() {
        let answer = review("approve");

        assert_eq!(answer, reviewed(ReviewAnswer::Approve, None));
    }

    #[test]
    fn changes_takes_the_comments() {
        let answer = review("changes rename the flag");

        assert_eq!(
            answer,
            reviewed(
                ReviewAnswer::Changes { fresh: false },
                Some("rename the flag")
            )
        );
    }

    #[test]
    fn changes_fresh_starts_over_with_the_comments() {
        let answer = review("changes fresh start from the spec");

        assert_eq!(
            answer,
            reviewed(
                ReviewAnswer::Changes { fresh: true },
                Some("start from the spec")
            )
        );
    }

    #[test]
    fn any_other_review_line_is_changes_with_the_line_as_comments() {
        let answer = review("the error message is wrong");

        assert_eq!(
            answer,
            reviewed(
                ReviewAnswer::Changes { fresh: false },
                Some("the error message is wrong")
            )
        );
    }

    #[test]
    fn next_words_on_a_review_ask_are_comments() {
        let answer = review("close");

        assert_eq!(
            answer,
            reviewed(ReviewAnswer::Changes { fresh: false }, Some("close"))
        );
    }
}
