//! The handoff gate (D23, D36): a run's turn ends, and it is done only with
//! a valid handoff and, on a route step, a reported outcome. Otherwise the
//! stop is refused, at most twice per run, then a `next` ask opens.

use std::path::PathBuf;

use jiff::Timestamp;

use super::handoff::sections;
use super::{
    Ending, HandoffCheck, HandoffRef, PatchError, PatchEvent, PatchState, Run, RunState, Why,
    next_ask,
};
use crate::{AskId, CommitSha, Outcome, RunKey, StepKind, TerminalId};

/// The stops the gate refuses per run, across its terminals (D23).
const MAX_BLOCKS: u8 = 2;

/// What the daemon saw when a run's turn ended.
pub(super) struct Stop {
    pub(super) handoff: Option<HandoffCheck>,
    pub(super) can_block: bool,
    pub(super) restore_point: Option<CommitSha>,
}

/// What a stop still lacks; one value, told to the agent as a block's
/// reason and to the person as a `no report` ask.
struct Missing {
    /// There is no handoff file.
    file: bool,
    /// Required sections absent or empty, in the order the step names them.
    sections: Vec<String>,
    /// A route step's outcomes, when none was reported.
    outcomes: Option<Vec<Outcome>>,
}

impl PatchState {
    /// Run `key`'s agent reported `outcome`: stored when its step can end
    /// with it, so the latest legal one counts; rejected at once otherwise.
    pub(super) fn report(
        &self,
        key: &RunKey,
        outcome: &Outcome,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let run = self.run(key)?;
        match run.state {
            RunState::Live { .. } => {}
            RunState::Done => return Err(PatchError::RunAlreadyDone(key.clone())),
            RunState::Pending { .. } | RunState::Exited => {
                return Err(PatchError::RunNotLive(key.clone()));
            }
        }
        let legal = self.phase()?.workflow.legal_outcomes(&run.step);
        if !legal.contains(outcome) {
            return Err(PatchError::OutcomeNotLegal {
                step: run.step.clone(),
                outcome: outcome.clone(),
                legal,
            });
        }
        if run.reported.as_ref() == Some(outcome) {
            return Ok(vec![]);
        }
        Ok(vec![PatchEvent::OutcomeReported {
            key: key.clone(),
            outcome: outcome.clone(),
            at: now,
        }])
    }

    /// Run `key`'s turn ended in `terminal`: the handoff gate. A valid stop
    /// finishes the run on its reported outcome, else `success`. An invalid
    /// one is refused while the harness can refuse it and the run has blocks
    /// left; then the run is done with no outcome and a `next` ask opens.
    /// Any handoff file is logged either way.
    pub(super) fn end_turn(
        &self,
        key: &RunKey,
        terminal: TerminalId,
        stop: Stop,
        ask: AskId,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        let run = self.run(key)?;
        if !self.in_current_terminal(key, run, terminal)? {
            return Ok(vec![]);
        }
        let handoff = stop.handoff.as_ref().map(HandoffCheck::to_ref);
        let missing = self.missing(run, stop.handoff.as_ref())?;
        if missing.is_empty() {
            let outcome = run.reported.clone().unwrap_or(Outcome::Success);
            let ending = Ending {
                handoff,
                restore_point: stop.restore_point,
                // A harness that can't refuse the stop has ended. With an
                // ask of its open, a review records that end too: only the
                // run's end closes the ask.
                exited: !stop.can_block && self.harness_ask_of(key).is_some(),
                exit: None,
                reason: None,
            };
            return self.finish(key, run, &outcome, ending, ask, now);
        }
        let mut events = Vec::new();
        if let Some(handoff) = &handoff {
            events.extend(handoff_written(key, run, handoff, now)?);
        }
        if stop.can_block && run.blocks < MAX_BLOCKS {
            events.push(PatchEvent::StopBlocked {
                key: key.clone(),
                reason: missing.reason(),
                at: now,
            });
            return Ok(events);
        }
        // The run already passed a stop: its review stands.
        if run.review.is_some() {
            return Ok(events);
        }
        events.push(PatchEvent::RunDone {
            key: key.clone(),
            outcome: None,
            handoff: None,
            restore_point: stop.restore_point,
            at: now,
        });
        // At most one `next` ask is open (D38); the open one covers this run.
        if !self.next_ask_open() {
            let path = stop.handoff.map(|handoff| handoff.path);
            let text = missing.for_person(key, path);
            events.push(next_ask(ask, key.clone(), Why::NoReport, text, now));
        }
        Ok(events)
    }

    /// What `run`'s stop lacks with `handoff` as its file; empty when it
    /// lacks nothing.
    fn missing(&self, run: &Run, handoff: Option<&HandoffCheck>) -> Result<Missing, PatchError> {
        let phase = self.phase()?;
        // A session's handoff is the run's last reply: nothing to write.
        if phase.session {
            return Ok(Missing {
                file: false,
                sections: Vec::new(),
                outcomes: None,
            });
        }
        let workflow = &phase.workflow;
        let step = super::step_in(workflow, &run.step)?;
        let required = step.required_sections();
        let sections = match handoff {
            None => required.to_vec(),
            Some(handoff) => {
                let written = sections(&handoff.text);
                required
                    .iter()
                    .filter(|name| {
                        !written
                            .iter()
                            .any(|(heading, filled)| heading == *name && *filled)
                    })
                    .cloned()
                    .collect()
            }
        };
        let outcomes = (step.kind() == StepKind::Route && run.reported.is_none())
            .then(|| workflow.legal_outcomes(&run.step));
        Ok(Missing {
            file: handoff.is_none(),
            sections,
            outcomes,
        })
    }
}

impl Missing {
    /// The stop lacks nothing.
    fn is_empty(&self) -> bool {
        !self.file && self.sections.is_empty() && self.outcomes.is_none()
    }

    /// The block's reason, for the agent: what to write and what to report.
    fn reason(&self) -> String {
        let mut parts = Vec::new();
        if self.file || !self.sections.is_empty() {
            let mut write = "Write your handoff to $PATCHBAY_HANDOFF".to_string();
            if !self.sections.is_empty() {
                write.push_str(&format!(" with sections: {}", self.sections.join(", ")));
            }
            parts.push(write);
        }
        if let Some(outcomes) = &self.outcomes {
            parts.push(format!("report one of: {}", listed(outcomes)));
        }
        parts.join("; ")
    }

    /// The `no report` ask's text, for the person: what was still missing,
    /// and where the incomplete handoff is when there is one.
    fn for_person(&self, key: &RunKey, path: Option<PathBuf>) -> String {
        let mut parts = Vec::new();
        if self.file {
            parts.push("no handoff".to_string());
        } else if !self.sections.is_empty() {
            parts.push(format!(
                "sections missing or empty: {}",
                self.sections.join(", ")
            ));
        }
        if let Some(outcomes) = &self.outcomes {
            parts.push(format!(
                "no outcome reported (one of: {})",
                listed(outcomes)
            ));
        }
        let mut text = format!(
            "run `{key}` stopped without a valid handoff: {}",
            parts.join("; ")
        );
        if let Some(path) = path {
            text.push_str(&format!(
                "; the incomplete handoff is at `{}`",
                path.display()
            ));
        }
        text
    }
}

impl HandoffCheck {
    /// The file as the log keeps it: its path and hash, never its text.
    fn to_ref(&self) -> HandoffRef {
        HandoffRef {
            path: self.path.clone(),
            sha: self.sha.clone(),
        }
    }
}

/// Run `key`'s handoff `handoff` goes into the log, unless `run` already
/// logged this very file: a blocked stop and the next one often see the same.
pub(super) fn handoff_written(
    key: &RunKey,
    run: &Run,
    handoff: &HandoffRef,
    now: Timestamp,
) -> Result<Option<PatchEvent>, PatchError> {
    if handoff.path.to_str().is_none() {
        return Err(PatchError::HandoffPathNotUtf8(handoff.path.clone()));
    }
    if run.logged.as_ref() == Some(handoff) {
        return Ok(None);
    }
    Ok(Some(PatchEvent::HandoffWritten {
        key: key.clone(),
        path: handoff.path.clone(),
        sha: handoff.sha.clone(),
        at: now,
    }))
}

/// Outcomes as a reason lists them: `small, big`.
pub(super) fn listed(outcomes: &[Outcome]) -> String {
    outcomes
        .iter()
        .map(Outcome::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}
