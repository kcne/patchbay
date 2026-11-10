//! One terminal's output stream: what the reader pushes and subscribers receive.

use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::sync::broadcast;

use crate::{ExitReport, Subscription};

/// What travels to subscribers. `offset` counts bytes since the terminal started, so a
/// subscriber that lagged can tell how many bytes it missed.
#[derive(Debug, Clone)]
pub(crate) enum Item {
    Bytes { offset: u64, data: Vec<u8> },
    Exited { offset: u64, report: ExitReport },
}

impl Item {
    pub(crate) fn offset(&self) -> u64 {
        match self {
            Item::Bytes { offset, .. } | Item::Exited { offset, .. } => *offset,
        }
    }
}

#[derive(Debug, Default)]
struct State {
    total: u64,
    exit: Option<ExitReport>,
}

/// Broadcasts to all subscribers; a slow one lags, the sender never waits.
#[derive(Debug)]
pub(crate) struct Channel {
    sender: broadcast::Sender<Item>,
    state: Mutex<State>,
}

impl Channel {
    pub(crate) fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(1));
        Self {
            sender,
            state: Mutex::new(State::default()),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn push(&self, data: Vec<u8>) {
        let mut state = self.state();
        let offset = state.total;
        state.total += data.len() as u64;
        // No subscriber is fine: the daemon's recording is a subscriber of its own.
        let _ = self.sender.send(Item::Bytes { offset, data });
    }

    /// Ends the stream; later calls change nothing.
    pub(crate) fn finish(&self, report: ExitReport) {
        let mut state = self.state();
        if state.exit.is_some() {
            return;
        }
        state.exit = Some(report.clone());
        let offset = state.total;
        let _ = self.sender.send(Item::Exited { offset, report });
    }

    pub(crate) fn exit(&self) -> Option<ExitReport> {
        self.state().exit.clone()
    }

    pub(crate) fn subscribe(&self) -> Subscription {
        // Under the lock, so no item slips between reading the offset and subscribing.
        let state = self.state();
        match &state.exit {
            Some(report) => Subscription::ended(report.clone()),
            None => Subscription::live(self.sender.subscribe(), state.total),
        }
    }
}
