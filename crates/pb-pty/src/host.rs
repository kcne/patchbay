//! `PtyHost`: terminals in real PTYs through portable-pty.

use std::time::Duration;

use crate::{Error, Subscription, TerminalHost, TerminalId, TerminalSize, TerminalSpec};

/// Settings of a [`PtyHost`].
#[derive(Debug, Clone)]
pub struct HostSettings {
    /// How long a killed program may take to end after SIGHUP before SIGKILL.
    pub grace: Duration,
    /// How many output chunks a subscriber may lag behind.
    pub channel_capacity: usize,
}

impl Default for HostSettings {
    fn default() -> Self {
        Self {
            grace: Duration::from_secs(3),
            channel_capacity: 1024,
        }
    }
}

/// Runs terminals in-process.
#[derive(Debug)]
pub struct PtyHost {}

impl PtyHost {
    /// A host with these settings.
    pub fn new(_settings: HostSettings) -> Self {
        todo!()
    }
}

impl TerminalHost for PtyHost {
    fn spawn(&self, _id: TerminalId, _spec: TerminalSpec) -> Result<(), Error> {
        todo!()
    }
    fn subscribe(&self, _id: &TerminalId) -> Result<Subscription, Error> {
        todo!()
    }
    fn write(&self, _id: &TerminalId, _bytes: &[u8]) -> Result<(), Error> {
        todo!()
    }
    fn resize(&self, _id: &TerminalId, _size: TerminalSize) -> Result<(), Error> {
        todo!()
    }
    fn kill(&self, _id: &TerminalId) -> Result<(), Error> {
        todo!()
    }
}
