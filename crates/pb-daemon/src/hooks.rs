//! How a harness hook reaches the run it belongs to (#218). A headless run's
//! terminal is given a random token; the hook command presents it, the
//! registry finds the run's carry thread by it, and that thread answers
//! while the process waits.

use pb_core::PatchId;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// Whether the person hasn't typed since a milestone note woke a Conductor or
/// it was reopened on its session: it may read then, but not act (D53). The
/// Conductor's carry thread writes it, and its connections read it.
#[derive(Debug, Clone, Default)]
pub(crate) struct NoteWoken(Arc<AtomicBool>);

impl NoteWoken {
    pub(crate) fn set(&self, woken: bool) {
        self.0.store(woken, Ordering::SeqCst);
    }

    pub(crate) fn get(&self) -> bool {
        self.0.load(Ordering::SeqCst)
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
    /// A token for `patch`'s Conductor, which also lets its connection act on
    /// that patch (D53), except while `woken` says the person hasn't typed
    /// since a note woke it or it was reopened.
    fn issue_conductor(
        &self,
        patch: PatchId,
        woken: NoteWoken,
        calls: Sender<HookCall>,
    ) -> RunToken {
        let _ = (patch, woken);
        self.issue(calls)
    }
    /// The terminal ended: its token stays known, and its hooks are allowed.
    fn retire(&self, token: &RunToken);
}

/// What a daemon that listens gives its headless runs.
pub(crate) struct Hooks {
    pub(crate) socket: PathBuf,
    pub(crate) tokens: Box<dyn RunTokens>,
}
