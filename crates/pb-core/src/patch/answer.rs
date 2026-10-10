//! What a `next` ask offers (D38): the answers legal in its run's state, and
//! the one a rule table suggests, often prefilled.

use crate::{Outcome, RunKey, StepKind};

use super::{StopCause, Why};

#[cfg(test)]
mod tests;

/// One kind of answer to a `next` ask (D38); its parameters are filled in
/// when answering.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerOption {
    /// The same run continues: on its session, or a shell step runs again,
    /// or a run that never had a terminal starts.
    Resume,
    /// The step gets its next run, with an optional note.
    Retry,
    /// The person decides the run's outcome, and the sweep routes on it.
    SetOutcome,
    /// Another workflow starts from the last handoff, in a new sweep.
    FollowUp,
    /// The patch ends.
    Close,
}

/// What a suggested answer comes filled in with.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prefill {
    /// Resume's prompt.
    Prompt(String),
    /// Retry's note, taken from run `key`'s handoff (Known gaps) or its
    /// review (comments). Only the reference is stored: clients read the
    /// text from the log (D8).
    Note { from: NoteSource, key: RunKey },
    /// Follow up with `instruct`, with its input when the rule has one.
    Instruct { input: Option<String> },
    /// Close's resolution and cleanup.
    Close {
        resolution: Resolution,
        cleanup: Cleanup,
    },
}

/// Where a Retry note is taken from: a part of a run's handoff, or its
/// review.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteSource {
    /// Its Known gaps section.
    KnownGaps,
    /// The comments of its review's `changes` answer, all of them (D46);
    /// not part of the handoff.
    ReviewComments,
}

/// How a patch ended (D39).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Done,
    Dropped,
}

/// What happens to a closed patch's workdir (D39).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cleanup {
    Keep,
    Delete,
}

/// The suggested answer to a `next` ask, and what it comes filled in with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Suggestion {
    pub(crate) option: AnswerOption,
    pub(crate) prefill: Option<Prefill>,
}

/// What the rules need beyond the why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SuggestContext {
    /// The kind of the ask's run's step.
    pub(crate) kind: StepKind,
    /// The ask's run can be resumed (see [`options`]).
    pub(crate) resumable: bool,
    /// The shell step's command, for a shell step.
    pub(crate) command: Option<String>,
    /// The run a Retry note is taken from: the ask's run, or for `cap` the
    /// capped step's latest run, whose work Retry carries on. `None` when
    /// that run is a shell step's: it writes no handoff and takes no note.
    pub(crate) note_from: Option<RunKey>,
}

/// The answers a `next` ask on a run offers: Resume only while the run is
/// resumable; Retry, Set outcome, Follow up and Close always.
pub(crate) fn options(resumable: bool) -> Vec<AnswerOption> {
    let mut options = Vec::new();
    if resumable {
        options.push(AnswerOption::Resume);
    }
    options.extend([
        AnswerOption::Retry,
        AnswerOption::SetOutcome,
        AnswerOption::FollowUp,
        AnswerOption::Close,
    ]);
    options
}

/// What a resumed agent is told when its handoff didn't pass the gate.
const REPORT_PROMPT: &str = "Report your outcome with `patchbay report --outcome`, \
    and give your handoff its required sections.";

/// The suggested answer for `why`: the first rule that matches wins.
/// Resume is suggested only for a resumable run, so every suggestion is
/// among the options; the rest fall through to Retry.
pub(crate) fn suggest(why: &Why, context: &SuggestContext) -> Suggestion {
    use AnswerOption::{Close, FollowUp, Resume, Retry};
    match why {
        // 1, 2, 4: the run lost nothing; go on where it was.
        Why::Stopped(StopCause::Limit { .. } | StopCause::Person | StopCause::Deadlock)
            if context.resumable =>
        {
            plain(Resume)
        }
        // 3
        Why::Stopped(StopCause::HandoffInvalid) if context.resumable => {
            with(Resume, Prefill::Prompt(REPORT_PROMPT.to_string()))
        }
        // 5: an unrouted `changes` is the same case.
        Why::Changes | Why::Ended(Outcome::Changes) => {
            retry_noting(NoteSource::ReviewComments, context)
        }
        // 6, 7
        Why::Stopped(_) => plain(Retry),
        Why::Exited => todo!("#166"),
        // 8
        Why::Cap => retry_noting(NoteSource::KnownGaps, context),
        // 9
        Why::Failed(_) => plain(Retry),
        // 10
        Why::HandedOff => with(FollowUp, Prefill::Instruct { input: None }),
        // 11
        Why::Ended(Outcome::Success) => with(
            Close,
            Prefill::Close {
                resolution: Resolution::Done,
                cleanup: Cleanup::Keep,
            },
        ),
        // 12
        Why::Ended(Outcome::Fail) if context.kind == StepKind::Shell => {
            let input = context
                .command
                .as_ref()
                .map(|command| format!("Make `{command}` pass"));
            with(FollowUp, Prefill::Instruct { input })
        }
        // 13
        Why::Ended(Outcome::Fail) => retry_noting(NoteSource::KnownGaps, context),
        // 14: the person picks the workflow.
        Why::Ended(Outcome::Custom(_)) => plain(FollowUp),
    }
}

fn plain(option: AnswerOption) -> Suggestion {
    Suggestion {
        option,
        prefill: None,
    }
}

fn with(option: AnswerOption, prefill: Prefill) -> Suggestion {
    Suggestion {
        option,
        prefill: Some(prefill),
    }
}

/// Retry, its note from `from` of the context's `note_from`; a plain Retry
/// when there is no run to take a note from.
fn retry_noting(from: NoteSource, context: &SuggestContext) -> Suggestion {
    match &context.note_from {
        Some(key) => with(
            AnswerOption::Retry,
            Prefill::Note {
                from,
                key: key.clone(),
            },
        ),
        None => plain(AnswerOption::Retry),
    }
}
