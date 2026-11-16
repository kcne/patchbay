//! Terminals in PTYs behind [`TerminalHost`], and the raw-byte recorder.

mod channel;
mod host;
mod tree;

#[cfg(feature = "fake")]
pub mod fake;

use std::collections::VecDeque;
use std::path::PathBuf;

use tokio::sync::broadcast;

use channel::{Item, Source};

pub use host::{HostSettings, PtyHost};
pub use pb_core::TerminalId;

/// Runs programs in terminals the caller names. In-process today; M2's shim implements it too.
pub trait TerminalHost: Send + Sync {
    /// Starts `spec` in a new terminal called `id`, and returns a subscription that sees its
    /// output from the first byte and never drops any: its queue is unbounded, so the
    /// caller must keep reading (the daemon's recording does), or memory grows. Later
    /// subscriptions from [`subscribe`](Self::subscribe) can lag and are told what they
    /// missed.
    fn spawn(&self, id: TerminalId, spec: TerminalSpec) -> Result<Subscription, Error>;
    /// Receives the terminal's output from now on.
    fn subscribe(&self, id: &TerminalId) -> Result<Subscription, Error>;
    /// Types `bytes` into the terminal.
    ///
    /// Blocks while the program doesn't read its input and the PTY's input queue is full, so
    /// call it off the async runtime (for example in `spawn_blocking`).
    fn write(&self, id: &TerminalId, bytes: &[u8]) -> Result<(), Error>;
    /// Changes the terminal's size.
    fn resize(&self, id: &TerminalId, size: TerminalSize) -> Result<(), Error>;
    /// Ends the terminal and its children; Ok when it already ended.
    ///
    /// SIGHUP, then SIGKILL after the grace period, to the program's process group and to
    /// every descendant found before the signal, including those that left the group
    /// (`setsid`). A descendant that double-forked to init earlier has no parent link left
    /// and is not found. Returns at once: the signals go out from a thread of their own.
    fn kill(&self, id: &TerminalId) -> Result<(), Error>;
}

/// What to run in a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSpec {
    /// The program to start.
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// The directory it starts in.
    pub workdir: PathBuf,
    /// The environment: on top of the daemon's, or the whole of it when `exact_env`.
    pub env: Vec<(String, String)>,
    /// `true`: the program sees only `TERM`, `COLORTERM`, `SHELL` and `env`, nothing
    /// else of the daemon's. portable-pty always sets `SHELL`: from `env`, else the
    /// password database.
    pub exact_env: bool,
    /// The size it starts with.
    pub size: TerminalSize,
}

/// A terminal's size in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    /// Lines.
    pub rows: u16,
    /// Columns.
    pub columns: u16,
}

/// One piece of a terminal's output.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Output {
    /// Bytes the program wrote.
    Bytes(Vec<u8>),
    /// Bytes this subscriber was too slow to receive.
    Missed {
        /// How many bytes were dropped.
        bytes: u64,
    },
    /// The program ended; the last item.
    Exited(ExitReport),
}

/// How a terminal's program ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExitReport {
    /// It exited with this code.
    Code(u32),
    /// This signal ended it, by name (`KILL`, `HUP`).
    Signal(String),
    /// The host could not learn how it ended.
    Unknown,
}

/// Receives a terminal's output from the moment of subscribing.
#[derive(Debug)]
pub struct Subscription {
    receiver: Option<Source>,
    /// Offset of the next byte this subscriber expects.
    position: u64,
    pending: VecDeque<Output>,
}

impl Subscription {
    pub(crate) fn live(receiver: broadcast::Receiver<Item>, position: u64) -> Self {
        Self {
            receiver: Some(Source::Broadcast(receiver)),
            position,
            pending: VecDeque::new(),
        }
    }

    /// The spawning subscription: its queue never drops, so it needs no position.
    pub(crate) fn lossless(queue: tokio::sync::mpsc::UnboundedReceiver<Item>) -> Self {
        Self {
            receiver: Some(Source::Lossless(queue)),
            position: 0,
            pending: VecDeque::new(),
        }
    }

    /// A subscription to a terminal that already ended: it yields the report at once.
    pub(crate) fn ended(report: ExitReport) -> Self {
        Self {
            receiver: None,
            position: 0,
            pending: VecDeque::from([Output::Exited(report)]),
        }
    }

    /// The next item, or None after the exit report.
    pub async fn next(&mut self) -> Option<Output> {
        if let Some(output) = self.pending.pop_front() {
            return Some(output);
        }
        if let Some(Source::Lossless(queue)) = self.receiver.as_mut() {
            return match queue.recv().await {
                Some(item) => Some(self.output_of(item)),
                None => {
                    self.receiver = None;
                    None
                }
            };
        }
        let mut lagged = false;
        loop {
            let Some(Source::Broadcast(receiver)) = self.receiver.as_mut() else {
                return None;
            };
            match receiver.recv().await {
                Ok(item) if lagged => {
                    // The first item after a lag says where the stream is now; the gap is
                    // what we missed.
                    let missed = item.offset().saturating_sub(self.position);
                    let output = self.output_of(item);
                    self.pending.push_back(output);
                    return Some(Output::Missed { bytes: missed });
                }
                Ok(item) => return Some(self.output_of(item)),
                // We can lag again before the next item arrives: keep going.
                Err(broadcast::error::RecvError::Lagged(_)) => lagged = true,
                Err(broadcast::error::RecvError::Closed) => {
                    self.receiver = None;
                    return None;
                }
            }
        }
    }

    fn output_of(&mut self, item: Item) -> Output {
        match item {
            Item::Bytes { offset, data } => {
                self.position = offset + data.len() as u64;
                Output::Bytes(data)
            }
            Item::Exited { report, .. } => {
                self.receiver = None;
                Output::Exited(report)
            }
        }
    }
}

/// Why a [`TerminalHost`] call failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// No terminal has this id.
    #[error("no terminal {0}")]
    Unknown(TerminalId),
    /// The terminal has ended.
    #[error("terminal {0} has ended")]
    Ended(TerminalId),
    /// A live terminal already has this id.
    #[error("terminal {0} is already running")]
    Taken(TerminalId),
    /// The program could not be started.
    #[error("cannot start {program}: {reason}")]
    Spawn {
        /// The program asked for.
        program: String,
        /// What went wrong.
        reason: String,
    },
    /// Reading or writing the terminal failed.
    #[error("terminal I/O: {0}")]
    Io(#[from] std::io::Error),
}
