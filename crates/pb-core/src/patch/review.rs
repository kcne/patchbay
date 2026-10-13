//! Answering a review ask (D46): Approve finishes the reviewed run with its
//! own outcome; Changes sends the comments back to the step.

use jiff::Timestamp;

use super::answer::Reply;
use super::{OpenAsk, PatchError, PatchEvent, PatchState};
use crate::AskId;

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

impl PatchState {
    /// `reply` answers review ask `open`.
    pub(super) fn answer_review(
        &self,
        _open: &OpenAsk,
        _reply: Reply,
        _next: AskId,
        _now: Timestamp,
    ) -> Result<Vec<PatchEvent>, PatchError> {
        todo!("answer a review ask")
    }
}
