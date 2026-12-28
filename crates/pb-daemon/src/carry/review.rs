//! A reviewed run that waits on its `review` ask with its terminal open (D46).

use super::{CarriedPatch, LiveAnswer};

impl CarriedPatch {
    /// A client's answer to the live run's open review ask.
    pub(super) fn answer_live_review(&mut self, _answer: &LiveAnswer) -> anyhow::Result<()> {
        todo!()
    }
}
