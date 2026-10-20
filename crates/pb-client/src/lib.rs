//! The connection to `patchbayd`: its socket, spawning it when nothing
//! listens, `initialize`, calls, pushed events, and resubscribing after a break.

use std::path::Path;
use std::time::Duration;

use pb_proto::{Event, InitializeResult, Method, RpcError, Topic};
use serde::de::DeserializeOwned;

/// Why a call didn't give its result.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The daemon refused or failed it.
    #[error("{}", .0.message)]
    Rpc(RpcError),
    /// The connection or a line on it broke.
    #[error("{0}")]
    Broken(String),
}

/// Why the daemon couldn't be reached.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("neither PATCHBAY_HOME nor HOME is set")]
    NoHome,
    #[error("couldn't reach {socket}: {source}")]
    Unreachable {
        socket: String,
        source: std::io::Error,
    },
    #[error("couldn't start {daemon}: {source}")]
    Spawn {
        daemon: String,
        source: std::io::Error,
    },
    #[error("the daemon didn't answer within {secs} s; see {log}")]
    Silent { secs: u64, log: String },
    #[error("couldn't use the socket: {0}")]
    Socket(std::io::Error),
    #[error("{0}")]
    Hello(#[from] CallError),
}

/// A connection to patchbayd: calls, notifications, resubscribe after a break.
pub struct Client {}

impl Client {
    /// Reaches the daemon's socket, spawning `patchbayd serve --detach` when nothing listens; says hello as `name`.
    pub fn connect(name: &str) -> Result<Self, ConnectError> {
        todo!("{name}")
    }

    /// Same at `socket`, never spawning (tests; later proxies, D48).
    pub fn connect_to(socket: &Path, name: &str) -> Result<Self, ConnectError> {
        todo!("{socket:?} {name}")
    }

    /// What `initialize` answered (daemon_version…).
    pub fn hello(&self) -> &InitializeResult {
        todo!()
    }

    /// Sends `method` and reads its result; events that arrive first are kept for `next_event`.
    pub fn call<T: DeserializeOwned>(&mut self, method: Method) -> Result<T, CallError> {
        todo!("{method:?}")
    }

    /// Subscribes and remembers the topics for `reconnect`.
    pub fn subscribe(&mut self, topics: Vec<Topic>) -> Result<(), CallError> {
        todo!("{topics:?}")
    }

    /// The next `event` notification within `wait`; Ok(None) when none came.
    pub fn next_event(&mut self, wait: Duration) -> Result<Option<Event>, CallError> {
        todo!("{wait:?}")
    }

    /// Reaches the daemon again the same way, re-initializes, resubscribes:
    /// terminal topics one call each from their last seq.
    pub fn reconnect(&mut self) -> Result<(), ConnectError> {
        todo!()
    }
}
