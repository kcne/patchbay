//! Reviewing a run (D46): a reviewed step's run that passes its stop waits
//! on a `review` ask. Approve finishes it with its own outcome; Changes sends
//! the comments back to the step, or ends the run with `changes`.

use jiff::Timestamp;

use super::answer::{Reply, answered};
use super::{
    By, Ending, Fresh, HandoffRef, MAX_AUTOMATIC_CHANGES, OpenAsk, PatchError, PatchEvent,
    PatchState, Run, RunState, Via, step_in,
};
use crate::{AskId, AskKind, CommitSha, Outcome, ReviewScope, RunKey};

/// How a review ask is answered (D46).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewAnswer {
    /// The run is done with its own outcome.
    Approve,
    /// The comments (the answer's text) go back to the step: the same
    /// session, or a fresh run when `fresh`.
    Changes { fresh: bool },
}

/// The ending a run's review waits on, from its latest `ReviewRequested`:
/// Approve finishes the run with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PendingReview {
    pub(super) outcome: Outcome,
    pub(super) handoff: Option<HandoffRef>,
    pub(super) restore_point: Option<CommitSha>,
}

impl PatchState {
    /// Run `key` passed its stop with `outcome`: it waits for review, and a
    /// review ask opens unless one is open for it already (a later stop
    /// refreshes what it waits on). A run that ended on its terminal's exit
    /// is exited meanwhile.
    pub(super) fn request_review(
        &self,
        key: &RunKey,
        run: &Run,
        outcome: &Outcome,
        ending: Ending,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let scope = step_in(&self.phase()?.workflow, &run.step)?
            .review()
            .map(|review| review.scope)
            .unwrap_or_default();
        let mut events = vec![PatchEvent::ReviewRequested {
            key: key.clone(),
            outcome: outcome.clone(),
            handoff: ending.handoff,
            restore_point: ending.restore_point.clone(),
            scope,
            at: now,
        }];
        if run.review.is_none() {
            events.push(PatchEvent::AskOpened {
                ask,
                kind: AskKind::Review,
                run: Some(key.clone()),
                why: None,
                text: review_text(key, scope),
                choices: Vec::new(),
                at: now,
            });
        }
        if ending.exited {
            events.push(PatchEvent::RunExited {
                key: key.clone(),
                exit: ending.exit,
                restore_point: ending.restore_point,
                at: now,
            });
        }
        Ok(events)
    }

    /// `reply` answers review ask `open`: `Answered` closes it, then Approve
    /// or Changes. `next` is the `next` ask a run that ends may route into.
    pub(super) fn answer_review(
        &self,
        open: &OpenAsk,
        reply: Reply,
        next: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let doesnt_fit = PatchError::AnswerDoesntFit(open.ask);
        let Some(review) = reply.review.filter(|_| reply.action.is_none()) else {
            return Err(doesnt_fit);
        };
        let key = open.run.as_ref().ok_or(doesnt_fit.clone())?;
        let run = self.run(key)?;
        let pending = run.review.clone().ok_or(doesnt_fit.clone())?;
        let then = match review {
            ReviewAnswer::Approve => {
                let outcome = pending.outcome.clone();
                self.end_reviewed(key, run, outcome, pending, next, now)?
            }
            ReviewAnswer::Changes { .. } if reply.text.is_none() => return Err(doesnt_fit),
            ReviewAnswer::Changes { .. } => self.changes(key, run, &reply, open.ask, next, now)?,
        };
        let mut events = vec![answered(open.ask, reply, now)];
        events.extend(then);
        Ok(events)
    }

    /// Changes, in order: a `changes` edge or a shell step ends the run with
    /// `changes`; fresh starts the step over with the comments as its note;
    /// used-up rounds end the run with `changes`; else the run continues in
    /// its session with the comments. Without rounds, only a person asks
    /// past 3 automatic Changes (D43).
    fn changes(
        &self,
        key: &RunKey,
        run: &Run,
        reply: &Reply,
        ask: AskId,
        next: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let doesnt_fit = PatchError::AnswerDoesntFit(ask);
        let pending = run.review.clone().ok_or(doesnt_fit.clone())?;
        let fresh = match reply.review {
            Some(ReviewAnswer::Changes { fresh }) => fresh,
            _ => return Err(doesnt_fit),
        };
        let phase = self.phase()?;
        let has_edge = phase
            .workflow
            .outgoing_edge(&run.step, &Outcome::Changes)
            .is_some();
        if has_edge || self.is_shell(run) {
            return self.end_reviewed(key, run, Outcome::Changes, pending, next, now);
        }
        if fresh {
            let left = PatchEvent::RunDone {
                key: key.clone(),
                outcome: None,
                handoff: None,
                restore_point: pending.restore_point,
                at: now,
            };
            let spawned =
                self.spawn_answered(&run.step, Some(ask), reply, Fresh::noting(reply), now)?;
            return Ok(vec![left, spawned]);
        }
        let rounds = step_in(&phase.workflow, &run.step)?
            .review()
            .and_then(|review| review.rounds);
        match rounds {
            Some(rounds) if run.rounds >= rounds.get() => {
                return self.end_reviewed(key, run, Outcome::Changes, pending, next, now);
            }
            None if reply.by != By::Person && run.automatic_changes >= MAX_AUTOMATIC_CHANGES => {
                return Err(PatchError::ReviewNeedsPerson(key.clone()));
            }
            _ => {}
        }
        // Typed into its live terminal, the comments are there already.
        let typed = reply.via == Via::Terminal && matches!(run.state, RunState::Live { .. });
        if !typed && run.session.is_none() && run.resumes.is_none() {
            return Err(PatchError::NoSessionToContinue(key.clone()));
        }
        Ok(vec![PatchEvent::RunContinued {
            key: key.clone(),
            text: reply.text.clone().filter(|_| !typed),
            by: reply.by,
            at: now,
        }])
    }

    /// The reviewed run is done with `outcome` and what its review held,
    /// and the phase routes on it.
    fn end_reviewed(
        &self,
        key: &RunKey,
        run: &Run,
        outcome: Outcome,
        pending: PendingReview,
        next: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let mut events = vec![PatchEvent::RunDone {
            key: key.clone(),
            outcome: Some(outcome.clone()),
            handoff: pending.handoff,
            restore_point: pending.restore_point,
            at: now,
        }];
        events.extend(self.route(key, &run.step, &outcome, next, now)?);
        Ok(events)
    }
}

/// What a review ask asks: the run, and the diff it looks at.
fn review_text(key: &RunKey, scope: ReviewScope) -> String {
    let diff = match scope {
        ReviewScope::Phase => "the phase's diff",
        ReviewScope::Run => "its diff",
    };
    format!("review `{key}`: {diff}")
}
