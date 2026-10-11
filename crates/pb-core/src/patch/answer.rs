//! Answering an ask (D38): the answer closes it, and on a `next` ask its
//! action carries the sweep on. Every action is legal on every `next` ask;
//! only a person goes past a run cap (D22).

use jiff::Timestamp;

use super::{By, Fresh, PatchError, PatchEvent, PatchState, Run, RunState, SpawnedBy};
use crate::{AskId, AskKind, CommitSha, RunKey, StepId};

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
    /// Another workflow in a new sweep (#163).
    FollowUp,
    /// The patch ends (#163).
    Close,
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
        _ask: AskId,
        _reply: Reply,
        _now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        todo!("answer an ask (#167)")
    }

    /// Folds `Answered`.
    pub(super) fn answered(&mut self, _ask: AskId, _text: &Option<String>, _action: &Option<Action>) {
        todo!("fold an answer (#167)")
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
        action: reply.action,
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
            restore_point: None,
            at: now,
        })),
        RunState::Done => Ok(None),
        RunState::Pending { .. } | RunState::Live { .. } => {
            Err(PatchError::RunNotExited(key.clone()))
        }
    }
}
