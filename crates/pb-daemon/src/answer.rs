//! Reading one line a person typed as the answer to an ask (D38, D46):
//! `continue`, `rerun from-start`, `goto fix`, `followup lint`, `close
//! dropped -- flaky` on a `next` ask; `approve` or `changes <comments>` on a
//! `review` ask. Pure: a Follow up's workflow is still only its name here.

use pb_core::{Action, AskKind, ReviewAnswer};
use thiserror::Error;

/// What a line said: an action, a review answer and text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AnswerLine {
    pub(crate) action: Option<LineAction>,
    pub(crate) review: Option<ReviewAnswer>,
    pub(crate) text: Option<String>,
}

/// A `next` ask's action; a Follow up names its workflow by name or path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LineAction {
    Action(Action),
    FollowUp { workflow: String },
}

/// Why a line isn't an answer; printed before asking again.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub(crate) enum LineError {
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
pub(crate) fn read_answer(kind: AskKind, line: &str) -> Result<AnswerLine, LineError> {
    let _ = (kind, line);
    todo!()
}

#[cfg(test)]
mod tests {
    use pb_core::{Cleanup, Resolution, StepId};

    use super::*;

    fn next(line: &str) -> AnswerLine {
        read_answer(AskKind::Next, line).unwrap()
    }

    fn review(line: &str) -> AnswerLine {
        read_answer(AskKind::Review, line).unwrap()
    }

    fn action(action: Action, text: Option<&str>) -> AnswerLine {
        AnswerLine {
            action: Some(LineAction::Action(action)),
            review: None,
            text: text.map(str::to_owned),
        }
    }

    fn close(resolution: Resolution, cleanup: Cleanup, reason: Option<&str>) -> AnswerLine {
        action(
            Action::Close {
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

        assert_eq!(answer, action(Action::Continue, None));
    }

    #[test]
    fn continue_takes_the_rest_as_text() {
        let answer = next("  continue   try the other port ");

        assert_eq!(answer, action(Action::Continue, Some("try the other port")));
    }

    #[test]
    fn rerun_alone_starts_fresh_without_restoring() {
        let answer = next("rerun");

        assert_eq!(answer, action(Action::Rerun { from_start: false }, None));
    }

    #[test]
    fn rerun_note_is_text() {
        let answer = next("rerun the cache was cold");

        assert_eq!(
            answer,
            action(
                Action::Rerun { from_start: false },
                Some("the cache was cold")
            )
        );
    }

    #[test]
    fn rerun_from_start_restores_and_takes_a_note() {
        let answer = next("rerun from-start clean slate");

        assert_eq!(
            answer,
            action(Action::Rerun { from_start: true }, Some("clean slate"))
        );
    }

    #[test]
    fn goto_names_the_step_and_takes_a_note() {
        let answer = next("goto fix the test is flaky");

        assert_eq!(
            answer,
            action(
                Action::GoToStep { step: step("fix") },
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
            action(Action::Continue, Some("the port is taken, use 4001"))
        );
    }

    #[test]
    fn action_words_only_count_as_the_first_word() {
        let answer = next("please close it");

        assert_eq!(answer, action(Action::Continue, Some("please close it")));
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
