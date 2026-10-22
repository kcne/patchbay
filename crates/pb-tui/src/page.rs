//! A patch's page: its steps, runs and open asks, one row picked.

use pb_proto::{PatchId, PatchView};

/// A patch's page: its id, the last view heard, and the row picked.
pub(crate) struct PatchPage {
    pub(crate) patch: PatchId,
    pub(crate) view: Option<PatchView>,
    #[allow(dead_code)]
    pick: usize,
}

impl PatchPage {
    pub(crate) fn new(patch: PatchId) -> Self {
        Self {
            patch,
            view: None,
            pick: 0,
        }
    }
}
