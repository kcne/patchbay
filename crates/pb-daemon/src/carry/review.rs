//! A reviewed run that waits on its `review` ask with its terminal open (D46):
//! the answer to that ask is taken while the run is live.

use pb_core::{AskId, AskKind, CommitSha, PatchCommand, PatchError, PatchEvent, RunKey};

use super::harness_ask::HookWorld;
use super::{CarriedPatch, LiveAnswer, Refused};
use crate::log::PatchLog;

/// What a review's answer leaves the run's terminal to do.
pub(super) enum Reviewed {
    /// The run is done: its terminal ends.
    Ends,
    /// The run goes on: the comments are typed into its terminal.
    Types(String),
}

impl CarriedPatch {
    /// The open review ask of run `key`, if it waits on one.
    pub(super) fn review_ask(&self, key: &RunKey) -> Option<AskId> {
        self.asks
            .values()
            .find(|ask| ask.kind == AskKind::Review && ask.run.as_ref() == Some(key))
            .map(|ask| ask.ask)
    }

    /// Where run `key` waits for review, the restore point the review holds:
    /// its terminal's end must not move it.
    pub(super) fn review_point(&self, key: &RunKey) -> Option<Option<CommitSha>> {
        self.review_ask(key)?;
        let run = self.state.runs().into_iter().find(|run| run.key == *key)?;
        Some(run.end_restore_point)
    }

    /// A client's answer to the live run's open review ask. `harness_waits`
    /// while a permission or question of the run is unanswered: comments
    /// typed then would answer it. None where the terminal has nothing to do:
    /// the person typed the comments into it.
    pub(super) fn answer_live_review(
        &mut self,
        log: &mut PatchLog,
        hook_world: HookWorld<'_>,
        harness_waits: bool,
        answer: LiveAnswer,
    ) -> anyhow::Result<Result<Option<Reviewed>, Refused>> {
        if answer.acts {
            return Ok(Err(Refused::Because(
                "a review takes approve or changes".to_string(),
            )));
        }
        let cmd = PatchCommand::Answer {
            ask: answer.ask,
            choice: answer.choice,
            text: answer.text,
            action: None,
            review: answer.review,
            next: hook_world.ids.ask(),
            by: answer.by,
            via: answer.via,
            now: hook_world.clock.now(),
        };
        let decided = match self.decide(&cmd) {
            Ok(decided) => decided,
            Err(PatchError::AskNotOpen(ask)) => return Ok(Err(Refused::Closed(ask))),
            Err(error) => return Ok(Err(Refused::Because(error.to_string()))),
        };
        let typed = decided.iter().find_map(|event| match event {
            PatchEvent::RunContinued { text, .. } => text.clone(),
            _ => None,
        });
        if typed.is_some() && harness_waits {
            return Ok(Err(Refused::Because(
                "claude waits on a permission or question: answer that first".to_string(),
            )));
        }
        self.append_to(log, hook_world.events, &decided)?;
        let ends = decided
            .iter()
            .any(|event| matches!(event, PatchEvent::RunDone { .. }));
        let then = if ends {
            Some(Reviewed::Ends)
        } else {
            typed.map(Reviewed::Types)
        };
        Ok(Ok(then))
    }
}
