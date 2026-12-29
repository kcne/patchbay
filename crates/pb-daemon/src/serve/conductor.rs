//! What a Conductor's connection may ask (D53): every read, and the actions a
//! person takes on a patch, on its own patch only. Closing, pausing and
//! starting stay the person's.

use pb_core::PatchId;
use pb_proto::{AnswerAction, ErrorData, Method, RpcError, code};

use super::asks::refused;

/// Whether the Conductor of `own` may ask `method`. An `ask.answer` names no
/// patch: the registry, which knows the ask's, checks that.
pub(super) fn permit(method: &Method, own: PatchId) -> Result<(), RpcError> {
    match method {
        Method::Initialize(_)
        | Method::PatchList
        | Method::PatchGet { .. }
        | Method::PatchHandoff { .. }
        | Method::PatchDiff(_)
        | Method::WorkflowList { .. }
        | Method::AskList
        | Method::Subscribe(_)
        | Method::Unsubscribe(_)
        | Method::RunHook(_) => Ok(()),
        Method::PatchContinue(params) => on_own(params.patch, own),
        Method::PatchFollowUp(params) => on_own(params.patch, own),
        Method::PatchInterrupt(params) => on_own(params.patch, own),
        Method::PatchRename(params) => on_own(params.patch, own),
        Method::AskAnswer(params) if !matches!(params.action, Some(AnswerAction::Close { .. })) => {
            Ok(())
        }
        _ => Err(refused(
            "a Conductor can't do that: it stays the person's".to_string(),
        )),
    }
}

/// Whether the main Conductor's connection may ask `method`: the reads, and its
/// hooks. Acting on patches comes with its own tools.
pub(super) fn permit_main(method: &Method) -> Result<(), RpcError> {
    match method {
        Method::Initialize(_)
        | Method::PatchList
        | Method::PatchGet { .. }
        | Method::PatchHandoff { .. }
        | Method::PatchDiff(_)
        | Method::WorkflowList { .. }
        | Method::AskList
        | Method::Subscribe(_)
        | Method::Unsubscribe(_)
        | Method::RunHook(_) => Ok(()),
        _ => Err(refused("the main Conductor can't do that yet".to_string())),
    }
}

/// Refuses a patch other than the Conductor's own.
pub(super) fn on_own(patch: PatchId, own: PatchId) -> Result<(), RpcError> {
    if patch == own {
        return Ok(());
    }
    Err(RpcError {
        code: code::OTHER_PATCH,
        message: format!("patch {patch} isn't this Conductor's own: it acts on {own} only"),
        data: Some(ErrorData::OtherPatch { patch }),
    })
}

#[cfg(test)]
mod tests {
    use pb_core::PatchId;
    use pb_proto::Method;
    use uuid::Uuid;

    use super::permit_main;

    #[test]
    fn the_main_conductor_reads_and_acts_on_nothing_yet() {
        let patch = PatchId::from_uuid(Uuid::nil());

        assert!(permit_main(&Method::PatchList).is_ok());
        for action in [
            Method::PatchPause { patch },
            Method::PatchForget { patch },
            Method::ConductorClose,
        ] {
            assert!(permit_main(&action).is_err(), "{action:?}");
        }
    }
}
