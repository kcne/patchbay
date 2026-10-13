//! The handoff gate (D23, D36): a run's turn ends, and it is done only with
//! a valid handoff and, on a route step, a reported outcome. Otherwise the
//! stop is refused, at most twice per run, then a `next` ask opens.

use jiff::Timestamp;

use super::{HandoffCheck, PatchError, PatchEvent, PatchState};
use crate::{AskId, CommitSha, Outcome, RunKey, TerminalId};

/// What the daemon saw when a run's turn ended.
pub(super) struct Stop {
    pub(super) handoff: Option<HandoffCheck>,
    pub(super) can_block: bool,
    pub(super) restore_point: Option<CommitSha>,
}

impl PatchState {
    /// Run `key`'s agent reported `outcome`.
    pub(super) fn report(
        &self,
        key: &RunKey,
        outcome: &Outcome,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let _ = (key, outcome, now);
        todo!()
    }

    /// Run `key`'s turn ended in `terminal`: the handoff gate.
    pub(super) fn end_turn(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        stop: Stop,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let _ = (
            key,
            terminal,
            stop.handoff,
            stop.can_block,
            stop.restore_point,
            ask,
            now,
        );
        todo!()
    }
}

/// Outcomes as a reason lists them: `big, small`.
pub(super) fn listed(outcomes: &[Outcome]) -> String {
    outcomes
        .iter()
        .map(Outcome::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}
