//! Answering an ask (D38): the answer closes it, and on a `next` ask its
//! action carries the sweep on. Every action is legal on every `next` ask;
//! only a person goes past a run cap (D22).

use jiff::Timestamp;

use super::{By, Fresh, PatchError, PatchEvent, PatchState, Run, RunState, SpawnedBy};
use crate::{AskId, AskKind, CommitSha, RunKey, StepId, ValidWorkflow, WorkflowId};

/// What a `next` ask's answer does (D38). Every one is legal on every `next` ask.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// The text goes to the step's last session.
    Continue,
    /// A new run of the step in a fresh session, the text as its note;
    /// `from_start` restores the workdir to where the step's latest run started.
    Rerun { from_start: bool },
    /// The next run of `step`, picked by hand, the text as its note.
    GoToStep { step: StepId },
    /// `workflow` in a new sweep, from the patch's newest handoff, the text
    /// as its first run's first message.
    FollowUp { workflow: Box<ValidWorkflow> },
    /// The patch ends.
    Close {
        resolution: Resolution,
        cleanup: Cleanup,
    },
}

/// What `Answered` records of a `next` ask's action: a Follow up by its
/// workflow's id, since `SweepStarted` pins the workflow in full.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionTaken {
    Continue,
    Rerun {
        from_start: bool,
    },
    GoToStep {
        step: StepId,
    },
    FollowUp {
        workflow: WorkflowId,
    },
    Close {
        resolution: Resolution,
        cleanup: Cleanup,
    },
}

/// How a closed patch ended (D39).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// Its work is done.
    Done,
    /// Its work was given up.
    Dropped,
}

/// What happens to a closed patch's workdir (D39).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cleanup {
    /// It stays, and the patch can be reopened.
    Keep,
    /// It is torn down and removed 7 days after the close.
    Delete,
}

impl From<&Action> for ActionTaken {
    fn from(action: &Action) -> Self {
        match action {
            Action::Continue => Self::Continue,
            Action::Rerun { from_start } => Self::Rerun {
                from_start: *from_start,
            },
            Action::GoToStep { step } => Self::GoToStep { step: step.clone() },
            Action::FollowUp { workflow } => Self::FollowUp {
                workflow: workflow.workflow().id.clone(),
            },
            Action::Close {
                resolution,
                cleanup,
            } => Self::Close {
                resolution: *resolution,
                cleanup: *cleanup,
            },
        }
    }
}

/// The client an answer came through.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    App,
    Cli,
    Mcp,
    /// A person typed into the run's terminal.
    Terminal,
}

/// An answer as the client sent it.
pub(super) struct Reply {
    pub(super) choice: Option<String>,
    pub(super) text: Option<String>,
    pub(super) action: Option<Action>,
    pub(super) by: By,
    pub(super) via: Via,
}

/// What the latest answer hands the run it spawns: its first message, and
/// where the workdir goes back to first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Answering {
    pub(super) text: Option<String>,
    pub(super) restore_to: Option<CommitSha>,
}

impl PatchState {
    /// `reply` answers open ask `ask`: `Answered` closes it, then a `next`
    /// ask's action follows.
    pub(super) fn answer(
        &self,
        ask: AskId,
        reply: Reply,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        if !self.opened {
            return Err(PatchError::NotOpened);
        }
        let open = self
            .asks
            .iter()
            .find(|open| open.ask == ask)
            .ok_or(PatchError::AskNotOpen(ask))?;
        let said_nothing = reply.choice.is_none() && reply.text.is_none();
        if open.kind != AskKind::Next {
            if reply.action.is_some() || said_nothing {
                return Err(PatchError::AnswerDoesntFit(ask));
            }
            return Ok(vec![answered(ask, reply, now)]);
        }
        // Text alone continues.
        let action = match &reply.action {
            Some(action) => action.clone(),
            None if reply.text.is_some() => Action::Continue,
            None => return Err(PatchError::AnswerDoesntFit(ask)),
        };
        let mut then = Vec::new();
        match &action {
            Action::Continue => {
                let key = open.run.as_ref().ok_or(PatchError::AnswerDoesntFit(ask))?;
                then.push(self.continue_run(key, ask, &reply, now)?);
            }
            Action::Rerun { from_start } => {
                let key = open.run.as_ref().ok_or(PatchError::AnswerDoesntFit(ask))?;
                let run = self.run(key)?;
                if *from_start {
                    self.restore_point(&run.step)?;
                }
                then.extend(left_behind(key, run, now)?);
                then.push(self.spawn_answered(
                    &run.step,
                    ask,
                    &reply,
                    Fresh::noting(&reply),
                    now,
                )?);
            }
            Action::GoToStep { step } => {
                if let Some(key) = &open.run {
                    then.extend(left_behind(key, self.run(key)?, now)?);
                }
                then.push(self.spawn_answered(step, ask, &reply, Fresh::noting(&reply), now)?);
            }
            Action::FollowUp { .. } | Action::Close { .. } => todo!(),
        }
        let mut events = vec![answered(ask, reply, now)];
        events.extend(then);
        Ok(events)
    }

    /// Continue (D37): an exited run waits for its next terminal, on its
    /// bound session with the text as its next message, or as its shell
    /// command run again. A done run never runs again, so its step gets a
    /// new run: an agent's forks its session, a shell step's starts fresh.
    fn continue_run(
        &self,
        key: &RunKey,
        ask: AskId,
        reply: &Reply,
        now: Timestamp,
    ) -> Result<PatchEvent, PatchError> {
        let run = self.run(key)?;
        let shell = self.is_shell(run);
        if shell && reply.text.is_some() {
            return Err(PatchError::TextOnShellStep(key.clone()));
        }
        // A fork that exited before its own session bound still has the
        // session it forked.
        let session = match (shell, run.session.as_ref().or(run.fork.as_ref())) {
            (true, _) => None,
            (false, Some(session)) => Some(session.clone()),
            (false, None) => return Err(PatchError::NoSessionToContinue(key.clone())),
        };
        match run.state {
            RunState::Exited => Ok(PatchEvent::RunContinued {
                key: key.clone(),
                text: reply.text.clone(),
                by: reply.by,
                at: now,
            }),
            RunState::Done => {
                let fresh = Fresh {
                    note: None,
                    session,
                };
                self.spawn_answered(&run.step, ask, reply, fresh, now)
            }
            RunState::Pending { .. } | RunState::Live { .. } => {
                Err(PatchError::RunNotExited(key.clone()))
            }
        }
    }

    /// The next run of `step`, spawned by the answer to `ask`. Past the
    /// step's cap only a person spawns it (D22). A shell step has no use
    /// for a note.
    fn spawn_answered(
        &self,
        step: &StepId,
        ask: AskId,
        reply: &Reply,
        fresh: Fresh,
        now: Timestamp,
    ) -> Result<PatchEvent, PatchError> {
        let sweep = self.sweep()?;
        if fresh.note.is_some() && self.is_shell_step(step) {
            let key = RunKey::graph(sweep.number, step.clone(), sweep.next_run(step));
            return Err(PatchError::TextOnShellStep(key));
        }
        let past_cap = sweep.next_run(step).get() > sweep.workflow.max_runs(step);
        if past_cap && reply.by != By::Person {
            return Err(PatchError::CapNeedsPerson(step.clone()));
        }
        self.spawn_run(sweep, step, SpawnedBy::Answer { ask }, fresh, now)
    }

    /// Where `step`'s latest run started, for a Rerun from start.
    fn restore_point(&self, step: &StepId) -> Result<CommitSha, PatchError> {
        let sweep = self.sweep()?;
        let latest = sweep
            .runs_per_step
            .get(step)
            .copied()
            .ok_or_else(|| PatchError::UnknownStep(step.clone()))?;
        let key = RunKey::graph(sweep.number, step.clone(), latest);
        self.runs
            .get(&key)
            .and_then(|run| run.started_at.clone())
            .ok_or(PatchError::NoRestorePoint(key))
    }

    /// Folds `Answered`: the ask closes, and what the action spawns next
    /// takes the text and, for a Rerun from start, the restore point.
    pub(super) fn answered(
        &mut self,
        ask: AskId,
        text: &Option<String>,
        action: &Option<ActionTaken>,
    ) {
        let run = self
            .asks
            .iter()
            .find(|open| open.ask == ask)
            .and_then(|open| open.run.clone());
        let restore_to = match (action, run) {
            (Some(ActionTaken::Rerun { from_start: true }), Some(key)) => self
                .runs
                .get(&key)
                .and_then(|run| self.restore_point(&run.step).ok()),
            _ => None,
        };
        self.asks.retain(|open| open.ask != ask);
        self.answering = Some(Answering {
            text: text.clone(),
            restore_to,
        });
    }
}

impl Fresh {
    /// A fresh session, the answer's text as the run's note.
    fn noting(reply: &Reply) -> Self {
        Self {
            note: reply.text.clone(),
            session: None,
        }
    }
}

fn answered(ask: AskId, reply: Reply, now: Timestamp) -> PatchEvent {
    PatchEvent::Answered {
        ask,
        choice: reply.choice,
        text: reply.text,
        action: reply.action.as_ref().map(ActionTaken::from),
        by: reply.by,
        via: reply.via,
        at: now,
    }
}

/// Rerun or Go to step leaves the ask's run behind: an exited one is done
/// with no outcome; a done one stays as it is.
fn left_behind(key: &RunKey, run: &Run, now: Timestamp) -> Result<Option<PatchEvent>, PatchError> {
    match run.state {
        RunState::Exited => Ok(Some(PatchEvent::RunDone {
            key: key.clone(),
            outcome: None,
            handoff: None,
            restore_point: None,
            at: now,
        })),
        RunState::Done => Ok(None),
        RunState::Pending { .. } | RunState::Live { .. } => {
            Err(PatchError::RunNotExited(key.clone()))
        }
    }
}
