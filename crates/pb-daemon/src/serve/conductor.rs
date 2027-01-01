//! What a Conductor's connection may ask (D53): every read, the actions a
//! person takes on a patch, on its own patch only, and starting a patch.
//! Closing and pausing stay the person's. A milestone note that woke it is not
//! the person, nor is a restart, so until they type it only reads and names its
//! patch.

use pb_core::PatchId;
use pb_proto::{AnswerAction, ErrorData, Method, RpcError, code};

use super::asks::refused;

/// Whether the Conductor of `own` may ask `method`; `woken` when the person
/// hasn't typed since a note woke it or it was reopened. An `ask.answer` names
/// no patch: the registry, which knows the ask's, checks that.
pub(super) fn permit(method: &Method, own: PatchId, woken: bool) -> Result<(), RpcError> {
    let acts = matches!(
        method,
        Method::PatchContinue(_)
            | Method::PatchFollowUp(_)
            | Method::PatchInterrupt(_)
            | Method::AskAnswer(_)
            | Method::PatchStart(_)
    );
    if woken && acts {
        return Err(refused(
            "the person hasn't typed here since a milestone note or a restart, and neither \
             is a reason to act: tell them what you would do, and do it once they type here"
                .to_string(),
        ));
    }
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
        | Method::RunHook(_)
        | Method::PatchStart(_) => Ok(()),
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

/// Whether the main Conductor's connection may ask `method`: the reads, its
/// hooks, and the actions on any patch. Forgetting one stays the person's.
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
        | Method::RunHook(_)
        | Method::PatchStart(_)
        | Method::AskAnswer(_)
        | Method::PatchContinue(_)
        | Method::PatchFollowUp(_)
        | Method::PatchInterrupt(_)
        | Method::PatchPause { .. }
        | Method::PatchResume { .. }
        | Method::PatchClose(_)
        | Method::PatchReopen { .. } => Ok(()),
        _ => Err(refused(
            "the main Conductor can't do that: it stays the person's".to_string(),
        )),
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
    fn the_main_conductor_acts_on_patches_but_forgets_none() {
        let patch = PatchId::from_uuid(Uuid::nil());

        assert!(permit_main(&Method::PatchList).is_ok());
        assert!(permit_main(&Method::PatchPause { patch }).is_ok());
        for action in [Method::PatchForget { patch }, Method::ConductorClose] {
            assert!(permit_main(&action).is_err(), "{action:?}");
        }
    }
}
