//! Answering an ask (D38): the answer closes it, and on a `next` ask its
//! action carries the sweep on. Every action is legal on every `next` ask;
//! only a person goes past a run cap (D22).

use jiff::Timestamp;

use super::{
    By, Driver, Fresh, MAX_AUTOMATIC_RETRIES, MAX_SWEEPS_PER_PATCH, OpenAsk, OpenSweep, Origin,
    PatchError, PatchEvent, PatchState, PendingStep, ReviewAnswer, Run, RunState, SpawnedBy,
    enterable_step, step_in,
};
use crate::{
    AskId, AskKind, CommitSha, RunKey, StepId, StepKind, ValidWorkflow, WantKind, WorkflowId,
};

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
    /// It is torn down and removed at the close, and the patch can't be reopened.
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
    pub(super) review: Option<ReviewAnswer>,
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
        next: AskId,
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
        if open.kind == AskKind::Review {
            return self.answer_review(open, reply, next, now);
        }
        if reply.review.is_some() {
            return Err(PatchError::AnswerDoesntFit(ask));
        }
        if open.kind == AskKind::Permission {
            // `allow` takes no reason; `deny`'s text is the agent's.
            let fits = match reply.choice.as_deref() {
                Some("allow") => reply.text.is_none(),
                Some("deny") => true,
                _ => false,
            };
            if !fits || reply.action.is_some() {
                return Err(PatchError::AnswerDoesntFit(ask));
            }
            return Ok(vec![answered(ask, reply, now)]);
        }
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
        if open.holds.is_some() && is_retry(Some(&ActionTaken::from(&action))) {
            self.check_retry_cap(&reply)?;
            if open.holds_run() && matches!(action, Action::Continue) {
                // The run waits for its restore; the fold appends the text to
                // its first message.
                let key = open.run.as_ref().ok_or(PatchError::AnswerDoesntFit(ask))?;
                let run = self.run(key)?;
                if reply.text.is_some() && self.is_shell(run) {
                    return Err(PatchError::TextOnShellStep(key.clone()));
                }
                return Ok(vec![answered(ask, reply, now)]);
            }
            if open.holds == Some(WantKind::Workdir)
                && matches!(action, Action::Continue | Action::Rerun { .. })
            {
                // Checked now; WorkdirReady spawns the start step with the
                // text as its note.
                if reply.text.is_some() {
                    let start = self.sweep()?.workflow.workflow().start.clone();
                    self.spawn_answered(&start, ask, &reply, Fresh::noting(&reply), now)?;
                }
                return Ok(vec![answered(ask, reply, now)]);
            }
        }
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
                    if open.holds_run() {
                        self.restart_point(key)?;
                    } else {
                        self.restore_point(&run.step)?;
                    }
                }
                then.extend(left_behind(key, run, open.holds_run(), now)?);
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
                    then.extend(left_behind(key, self.run(key)?, open.holds_run(), now)?);
                }
                let spawned = self.spawn_answered(step, ask, &reply, Fresh::noting(&reply), now)?;
                // Checked now; WorkdirReady spawns it once the held workdir
                // is made.
                if self.workdir_ready {
                    then.push(spawned);
                } else if open.holds.is_none() {
                    return Err(PatchError::WorkdirNotReady);
                }
            }
            Action::FollowUp { workflow } => {
                then.extend(self.leave_sweep(open, now)?);
                then.extend(self.follow_up(workflow, ask, &reply, now)?);
            }
            Action::Close {
                resolution,
                cleanup,
            } => {
                then.extend(self.leave_sweep(open, now)?);
                then.push(PatchEvent::PatchClosed {
                    resolution: *resolution,
                    cleanup: *cleanup,
                    by: reply.by,
                    at: now,
                });
            }
        }
        let mut events = vec![answered(ask, reply, now)];
        events.extend(then);
        Ok(events)
    }

    /// Every action but Close on an ask that holds a want back (a
    /// `failed(workdir)`, `failed(restore)` or `failed(run)` ask, or a
    /// `reopened` one before the workdir was made) retries it: the ask
    /// closes and the want returns. Past 3 automatic retries, only a person
    /// retries (D43).
    fn check_retry_cap(&self, reply: &Reply) -> Result<(), PatchError> {
        if reply.by != By::Person && self.automatic_retries >= MAX_AUTOMATIC_RETRIES {
            return Err(PatchError::RetryCapNeedsPerson);
        }
        Ok(())
    }

    /// Continue (D37): an exited run waits for its next terminal, on its
    /// bound session with the text as its next message (afresh, the text as
    /// a note, when it never bound one), or as its shell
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
        // session it forked. An exited run with neither starts afresh.
        let session = match (shell, run.session.as_ref().or(run.fork.as_ref())) {
            (true, _) => None,
            (false, Some(session)) => Some(session.clone()),
            (false, None) if run.state == RunState::Exited => None,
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
    pub(super) fn spawn_answered(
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

    /// Follow up and Close leave the sweep: the ask's run, if exited, is
    /// done with no outcome, so an ended sweep has only done runs; then
    /// `SweepEnded`.
    fn leave_sweep(&self, open: &OpenAsk, now: Timestamp) -> Result<Vec<PatchEvent>, PatchError> {
        let mut events = Vec::new();
        if let Some(key) = &open.run {
            events.extend(left_behind(key, self.run(key)?, open.holds_run(), now)?);
        }
        events.push(PatchEvent::SweepEnded {
            sweep: self.sweep()?.number,
            answer: open.ask,
            at: now,
        });
        Ok(events)
    }

    /// Follow up: `workflow` in the next sweep, pinned in full, from the
    /// patch's newest handoff, with fresh run caps; its start step's first
    /// run takes the text as its first message. Past the workflow's
    /// `max_sweeps`, or the patch's 10 sweeps, only a person starts one.
    fn follow_up(
        &self,
        workflow: &ValidWorkflow,
        ask: AskId,
        reply: &Reply,
        now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        // Checked now, as on Open, so no run starts a sweep that can't end.
        for step in &workflow.workflow().steps {
            enterable_step(workflow, step.id())?;
        }
        if reply.by != By::Person {
            self.check_sweep_caps(workflow)?;
        }
        let sweep = OpenSweep {
            number: self.sweep()?.number.next(),
            workflow: Box::new(workflow.clone()),
            runs_per_step: Default::default(),
            input: reply.text.clone(),
        };
        let start = &workflow.workflow().start;
        if reply.text.is_some() && step_in(workflow, start)?.kind() == StepKind::Shell {
            let key = RunKey::graph(sweep.number, start.clone(), sweep.next_run(start));
            return Err(PatchError::TextOnShellStep(key));
        }
        let mut events = vec![PatchEvent::SweepStarted {
            sweep: sweep.number,
            driver: Driver::Graph,
            workflow: sweep.workflow.clone(),
            workflow_fingerprint: workflow.workflow().fingerprint(),
            origin: self.origin(),
            input: reply.text.clone(),
            at: now,
        }];
        // Before the workdir is ready, WorkdirReady spawns the start step.
        if self.workdir_ready {
            let by = SpawnedBy::Answer { ask };
            events.push(self.spawn_run(&sweep, start, by, Fresh::default(), now)?);
        }
        Ok(events)
    }

    /// Automatic work stays bounded (D43): `workflow` may sweep the patch
    /// `max_sweeps` times, and the patch has at most 10 sweeps.
    fn check_sweep_caps(&self, workflow: &ValidWorkflow) -> Result<(), PatchError> {
        let id = &workflow.workflow().id;
        let of_workflow = self.sweeps.iter().filter(|swept| *swept == id).count();
        if of_workflow >= usize::try_from(workflow.max_sweeps()).unwrap_or(usize::MAX) {
            return Err(PatchError::SweepCapNeedsPerson(id.clone()));
        }
        if self.sweeps.len() >= usize::try_from(MAX_SWEEPS_PER_PATCH).unwrap_or(usize::MAX) {
            return Err(PatchError::PatchSweepCapNeedsPerson);
        }
        Ok(())
    }

    /// What a Follow up starts from: the patch's newest valid handoff, by
    /// its run's `seq`, from any sweep; else the brief.
    fn origin(&self) -> Origin {
        self.runs
            .iter()
            .filter(|(_, run)| run.handed_off)
            .max_by_key(|(_, run)| run.seq)
            .map_or(Origin::Brief, |(key, _)| Origin::Handoff {
                run: key.clone(),
            })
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

    /// Where a Rerun from start puts the workdir for a run that never
    /// started: its own restore target, else where the step's latest run
    /// in the same sweep that did start began.
    fn restart_point(&self, key: &RunKey) -> Result<CommitSha, PatchError> {
        let run = self.run(key)?;
        if let Some(to) = &run.restore_to {
            return Ok(to.clone());
        }
        self.runs
            .iter()
            .filter(|(other_key, other)| {
                other_key.sweep == key.sweep && other.step == run.step && other.started_at.is_some()
            })
            .max_by_key(|(_, other)| other.seq)
            .and_then(|(_, other)| other.started_at.clone())
            .ok_or_else(|| PatchError::NoRestorePoint(key.clone()))
    }

    /// Folds `Answered`: the ask closes, and what the action spawns next
    /// takes the text and, for a Rerun from start, the restore point. An
    /// automatic retry of a held workdir counts (D43), and the run it
    /// chooses waits for the workdir: a Go to step's, or the start step's
    /// for a Continue or Rerun with text, after a Follow up's input.
    pub(super) fn answered(
        &mut self,
        ask: AskId,
        text: &Option<String>,
        action: &Option<ActionTaken>,
        by: By,
    ) {
        let open = self.asks.iter().find(|open| open.ask == ask);
        let holds = open.and_then(|open| open.holds);
        let run = open.and_then(|open| open.run.clone());
        if holds.is_some() && is_retry(action.as_ref()) && by != By::Person {
            self.automatic_retries = self.automatic_retries.saturating_add(1);
        }
        if matches!(holds, Some(WantKind::Restore | WantKind::Run)) {
            self.append_to_pending_run(run.as_ref(), action, text);
        }
        if holds == Some(WantKind::Workdir) {
            let sweep = self.sweep.as_ref();
            let pending = match (action, text) {
                (Some(ActionTaken::GoToStep { step }), _) => Some((step.clone(), text.clone())),
                // A retry of the same sweep: the text follows a Follow up's.
                (None | Some(ActionTaken::Continue | ActionTaken::Rerun { .. }), Some(text)) => {
                    sweep.map(|sweep| {
                        let note = match &sweep.input {
                            Some(input) => format!("{input}\n\n{text}"),
                            None => text.clone(),
                        };
                        (sweep.workflow.workflow().start.clone(), Some(note))
                    })
                }
                _ => None,
            };
            self.pending_step = pending.map(|(step, note)| PendingStep { step, ask, note });
        }
        let never_started = matches!(holds, Some(WantKind::Restore | WantKind::Run));
        let restore_to = match (action, run) {
            (Some(ActionTaken::Rerun { from_start: true }), Some(key)) => {
                self.runs.get(&key).and_then(|run| {
                    if never_started {
                        self.restart_point(&key).ok()
                    } else {
                        self.restore_point(&run.step).ok()
                    }
                })
            }
            _ => None,
        };
        self.asks.retain(|open| open.ask != ask);
        self.answering = Some(Answering {
            text: text.clone(),
            restore_to,
        });
    }
}

impl PatchState {
    /// A Continue on a `failed(restore)` or `failed(run)` ask: its text
    /// follows the pending run's note in its first message.
    fn append_to_pending_run(
        &mut self,
        key: Option<&RunKey>,
        action: &Option<ActionTaken>,
        text: &Option<String>,
    ) {
        let continues = matches!(action, None | Some(ActionTaken::Continue));
        let (Some(key), Some(text), true) = (key, text, continues) else {
            return;
        };
        if let Some(Run {
            state: RunState::Pending { message, .. },
            ..
        }) = self.runs.get_mut(key)
        {
            *message = Some(match message.take() {
                Some(note) => format!("{note}\n\n{text}"),
                None => text.clone(),
            });
        }
    }
}

impl Fresh {
    /// A fresh session, the answer's text as the run's note.
    pub(super) fn noting(reply: &Reply) -> Self {
        Self {
            note: reply.text.clone(),
            session: None,
        }
    }
}

pub(super) fn answered(ask: AskId, reply: Reply, now: Timestamp) -> PatchEvent {
    PatchEvent::Answered {
        ask,
        choice: reply.choice,
        text: reply.text,
        action: reply.action.as_ref().map(ActionTaken::from),
        review: reply.review,
        by: reply.by,
        via: reply.via,
        at: now,
    }
}

/// Every action but Close, or text alone, which continues: each tries the
/// held want again.
fn is_retry(action: Option<&ActionTaken>) -> bool {
    !matches!(action, Some(ActionTaken::Close { .. }))
}

/// Rerun, Go to step, Follow up and Close leave the ask's run behind: an
/// exited one is done with no outcome; a done one stays as it is. A
/// `failed(restore)` or `failed(run)` ask is about a run that never started:
/// it is done too.
fn left_behind(
    key: &RunKey,
    run: &Run,
    never_started: bool,
    now: Timestamp,
) -> Result<Option<PatchEvent>, PatchError> {
    let done = PatchEvent::RunDone {
        key: key.clone(),
        outcome: None,
        handoff: None,
        restore_point: None,
        at: now,
    };
    match run.state {
        RunState::Exited => Ok(Some(done)),
        RunState::Pending { .. } if never_started => Ok(Some(done)),
        RunState::Done => Ok(None),
        RunState::Pending { .. } | RunState::Live { .. } => {
            Err(PatchError::RunNotExited(key.clone()))
        }
    }
}
