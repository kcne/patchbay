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

/// Whether the person hasn't typed since a note woke a Conductor or it was
/// reopened on its session: it may read then, but not act (D53). The
/// Conductor's carry thread writes it, and its connections read it.
#[derive(Debug, Clone, Default)]
pub(crate) struct NoteWoken {
    woken: Arc<AtomicBool>,
    by_child: Arc<AtomicBool>,
}

impl NoteWoken {
    /// `false` says the person typed, which ends a child's hold too.
    pub(crate) fn set(&self, woken: bool) {
        self.woken.store(woken, Ordering::SeqCst);
        if !woken {
            self.by_child.store(false, Ordering::SeqCst);
        }
    }

    /// A child patch's note woke it.
    pub(crate) fn set_by_child(&self) {
        self.by_child.store(true, Ordering::SeqCst);
    }

    /// Whether a child patch's note holds it.
    pub(crate) fn by_child(&self) -> bool {
        self.by_child.load(Ordering::SeqCst)
    }

    /// What a Conductor reads that its own milestones don't hold: a child's
    /// note still does.
    pub(crate) fn held_by_children_only(&self) -> Self {
        Self {
            woken: Arc::default(),
            by_child: Arc::clone(&self.by_child),
        }
    }

    pub(crate) fn get(&self) -> bool {
        self.woken.load(Ordering::SeqCst) || self.by_child()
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
