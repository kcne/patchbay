//! How a harness hook reaches the run it belongs to (#218). A headless run's
//! terminal is given a random token; the hook command presents it, the
//! registry finds the run's carry thread by it, and that thread answers
//! while the process waits.

use std::path::PathBuf;
use std::sync::mpsc::Sender;

use pb_proto::{RpcError, RunHookParams, RunHookResult};
use tokio::sync::oneshot;
use uuid::Uuid;

/// Proof that a call comes from one terminal of one run. Random, kept in
/// memory only: a restarted daemon ends the terminals of the one before it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct RunToken(String);

impl RunToken {
    pub(crate) fn random() -> Self {
        Self(Uuid::new_v4().simple().to_string())
    }

    pub(crate) fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// A hook the harness ran, waiting for the carry thread's answer.
#[derive(Debug)]
pub(crate) struct HookCall {
    pub(crate) params: RunHookParams,
    pub(crate) reply: oneshot::Sender<Result<RunHookResult, RpcError>>,
}

/// Where a daemon issues tokens, so a carry thread can give its run one.
pub(crate) trait RunTokens: Send {
    /// A token for a terminal: its hooks arrive on `calls`.
    fn issue(&self, calls: Sender<HookCall>) -> RunToken;
    /// The terminal ended: its token stays known, and its hooks are allowed.
    fn retire(&self, token: &RunToken);
}

/// What a daemon that listens gives its headless runs.
pub(crate) struct Hooks {
    pub(crate) socket: PathBuf,
    pub(crate) tokens: Box<dyn RunTokens>,
}
