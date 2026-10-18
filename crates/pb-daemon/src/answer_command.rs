//! The `PatchCommand::Answer` a person's answer makes, whether it was read
//! from a line on stdin or came as the typed fields of `ask.answer`.

use pb_core::{Action, AskId, By, Cleanup, PatchCommand, ReviewAnswer, Via};

use crate::carry::World;

/// What a person answered, with the surface it came through.
pub(crate) struct Reply {
    pub(crate) ask: AskId,
    pub(crate) choice: Option<String>,
    pub(crate) text: Option<String>,
    pub(crate) action: Option<Action>,
    pub(crate) review: Option<ReviewAnswer>,
    pub(crate) via: Via,
}

/// The command for `reply`. A person answers, so `by` is always a person; the
/// id of the `next` ask the answer may open and the time come from `world`.
pub(crate) fn command(world: &mut World<'_>, reply: Reply) -> PatchCommand {
    PatchCommand::Answer {
        ask: reply.ask,
        choice: reply.choice,
        text: reply.text,
        action: reply.action,
        review: reply.review,
        next: world.ids.ask(),
        by: By::Person,
        via: reply.via,
        now: world.clock.now(),
    }
}

/// Whether `cmd` closes the patch and deletes its workdir.
pub(crate) fn deletes(cmd: &PatchCommand) -> bool {
    matches!(
        cmd,
        PatchCommand::Answer {
            action: Some(Action::Close {
                cleanup: Cleanup::Delete,
                ..
            }),
            ..
        }
    )
}
