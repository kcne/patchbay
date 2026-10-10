//! What a `next` ask offers (D38): the answers legal in its run's state, and
//! the one a rule table suggests, often prefilled.

use crate::{RunKey, StepKind};

use super::Why;

#[cfg(test)]
mod tests;

/// One kind of answer to a `next` ask (D38); its parameters are filled in
/// when answering.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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
    /// Retry's note, taken from run `key`'s handoff. Only the reference is
    /// stored: clients read the text from the handoff in the log (D8).
    Note { from: NoteSource, key: RunKey },
    /// Follow up with `instruct`, with its input when the rule has one.
    Instruct { input: Option<String> },
    /// Close's resolution and cleanup.
    Close {
        resolution: Resolution,
        cleanup: Cleanup,
    },
}

/// Which part of a handoff a Retry note is taken from.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteSource {
    /// Its Known gaps section.
    KnownGaps,
    /// Its review's comments, all of them.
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
    /// The run whose handoff a Retry note is taken from: the ask's run, or
    /// for `cap` the capped step's latest run, whose work Retry carries on.
    pub(crate) note_from: RunKey,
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

/// The suggested answer for `why`: the first rule that matches wins.
pub(crate) fn suggest(why: &Why, context: &SuggestContext) -> Suggestion {
    let _ = (why, context);
    todo!()
}
