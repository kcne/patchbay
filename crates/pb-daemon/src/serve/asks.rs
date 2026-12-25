//! What `ask.answer` makes of a client's typed fields: the surface it came
//! through, the action the decider takes, and the errors a client reads.

use std::path::Path;

use pb_core::{Action, AskId, By, Cleanup, Driver, PatchId, Resolution, ReviewAnswer, Via};
use pb_git::UnfinishedWork;
use pb_proto::{AnswerAction, AskAnswer, ErrorData, RpcError, code};
use tokio::sync::oneshot;

use crate::carry::CarriedPatch;
use crate::skills::skills_present;
use crate::start_checks::claude_only;
use crate::workflow_file::parse;

/// A client's answer, with the surface it came through.
pub(super) struct Answer {
    pub(super) params: AskAnswer,
    pub(super) via: Via,
    pub(super) by: By,
    /// The patch whose Conductor sent it: it may answer only that patch's.
    pub(super) conductor: Option<PatchId>,
}

/// The next message a client sends a finished phase, with no ask: Continue
/// or Follow up.
pub(super) struct Proceeding {
    pub(super) action: AnswerAction,
    pub(super) text: String,
    pub(super) via: Via,
    pub(super) by: By,
}

/// Where an answer's result goes: `{}` once it is recorded.
pub(super) type AnswerReply = oneshot::Sender<Result<(), RpcError>>;

/// The surface a client answers through, from the `client` it gave `initialize`
/// (D25). A client that never said who it is reads as the CLI.
pub(super) fn via(client: Option<&str>) -> Via {
    match client {
        Some("patchbay-app") => Via::App,
        Some("patchbay-mcp") => Via::Mcp,
        _ => Via::Cli,
    }
}

/// The error for an ask that is answered already, or that nobody knows.
pub(super) fn ask_closed(ask: AskId) -> RpcError {
    RpcError {
        code: code::ASK_CLOSED,
        message: format!("ask {ask} is closed"),
        data: Some(ErrorData::AskClosed { ask }),
    }
}

/// An answer the patch refuses: the client may send another.
pub(super) fn refused(message: String) -> RpcError {
    RpcError {
        code: code::INVALID_PARAMS,
        message,
        data: None,
    }
}

/// What a Close with delete would lose.
pub(super) fn unfinished_work(work: &UnfinishedWork) -> RpcError {
    RpcError {
        code: code::UNFINISHED_WORK,
        message:
            "closing with delete would lose unfinished work; send the answer again with `confirm`"
                .to_string(),
        data: Some(ErrorData::UnfinishedWork {
            changed: work
                .changed
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            commits: work.commits,
            tip: work.tip.as_ref().map(|tip| tip.as_str().to_string()),
            locked: work.locked.clone(),
        }),
    }
}

/// The action a client chose. A Follow up's workflow comes as text and is
/// checked as `patch.start` checks its own.
pub(super) fn action(
    chosen: AnswerAction,
    carried: &CarriedPatch,
    home: Option<&Path>,
) -> Result<Action, RpcError> {
    Ok(match chosen {
        AnswerAction::Continue => Action::Continue,
        AnswerAction::Rerun { from_start } => Action::Rerun { from_start },
        AnswerAction::GoToStep { step } => Action::GoToStep { step },
        AnswerAction::FollowUp { workflow } => {
            let Some(workflow) = workflow else {
                return Ok(Action::FollowUp {
                    driver: super::opening::session(),
                });
            };
            let workflow = parse(&workflow.text, &workflow.path)
                .map_err(|error| refused(error.to_string()))?;
            claude_only(&workflow).map_err(refused)?;
            let repo = carried
                .repo()
                .map_err(|error| refused(format!("{error:#}")))?;
            skills_present(&workflow, carried.workdir().as_deref(), &repo, home)
                .map_err(|error| refused(error.to_string()))?;
            Action::FollowUp {
                driver: Driver::Workflow(Box::new(workflow)),
            }
        }
        AnswerAction::Close {
            resolution,
            cleanup,
        } => {
            let (resolution, cleanup) = closing(resolution, cleanup)?;
            Action::Close {
                resolution,
                cleanup,
            }
        }
        _ => return Err(refused("an action this daemon doesn't know".to_string())),
    })
}

/// How a client chose to close a patch.
pub(super) fn closing(
    resolution: pb_proto::Resolution,
    cleanup: pb_proto::Cleanup,
) -> Result<(Resolution, Cleanup), RpcError> {
    let resolution = match resolution {
        pb_proto::Resolution::Done => Resolution::Done,
        pb_proto::Resolution::Dropped => Resolution::Dropped,
        _ => return Err(refused("a resolution this daemon doesn't know".to_string())),
    };
    let cleanup = match cleanup {
        pb_proto::Cleanup::Keep => Cleanup::Keep,
        pb_proto::Cleanup::Delete => Cleanup::Delete,
        _ => return Err(refused("a cleanup this daemon doesn't know".to_string())),
    };
    Ok((resolution, cleanup))
}

/// The review answer a client gave.
pub(super) fn review(answer: pb_proto::ReviewAnswer) -> Result<ReviewAnswer, RpcError> {
    match answer {
        pb_proto::ReviewAnswer::Approve => Ok(ReviewAnswer::Approve),
        pb_proto::ReviewAnswer::Changes { fresh } => Ok(ReviewAnswer::Changes { fresh }),
        _ => Err(refused(
            "a review answer this daemon doesn't know".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_initialize_client_names_the_surface() {
        assert_eq!(via(Some("patchbay-app")), Via::App);
        assert_eq!(via(Some("patchbay-mcp")), Via::Mcp);
        assert_eq!(via(Some("patchbay-cli")), Via::Cli);
        assert_eq!(via(Some("something else")), Via::Cli);
        assert_eq!(via(None), Via::Cli);
    }
}
