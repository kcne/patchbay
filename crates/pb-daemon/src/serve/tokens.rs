//! The run tokens of this daemon's terminals (#218). Memory only, owned by
//! the registry's task: a restarted daemon ends the terminals of the one
//! before it, so a token never needs to outlive its daemon.

use std::collections::HashMap;
use std::sync::mpsc::Sender;

use pb_core::PatchId;
use pb_proto::{ErrorData, RpcError, RunHookParams, RunHookResult, code};
use tokio::sync::{mpsc, oneshot};

use super::registry::Inbox;
use crate::hooks::{HookCall, NoteWoken, RunToken, RunTokens};

/// Whose token a connection said hello with.
#[derive(Debug, Clone)]
pub(super) enum Caller {
    /// A run's terminal: a worker.
    Run,
    /// The Conductor of this patch.
    Conductor(PatchId, NoteWoken),
    /// The main Conductor (D56).
    MainConductor,
}

/// The carry thread of each token's terminal's run; none once the terminal ended.
#[derive(Default)]
pub(super) struct Tokens {
    issued: HashMap<RunToken, Option<Sender<HookCall>>>,
    /// Who holds each token that isn't a run's.
    conductors: HashMap<RunToken, Caller>,
}

impl Tokens {
    pub(super) fn issue(&mut self, token: RunToken, caller: Caller, calls: Sender<HookCall>) {
        if !matches!(caller, Caller::Run) {
            self.conductors.insert(token.clone(), caller);
        }
        self.issued.insert(token, Some(calls));
    }

    pub(super) fn retire(&mut self, token: &RunToken) {
        if let Some(calls) = self.issued.get_mut(token) {
            *calls = None;
        }
    }

    /// Who holds `token`, a live terminal's or an ended one's; none if the
    /// daemon never issued it.
    pub(super) fn caller(&self, token: &RunToken) -> Option<Caller> {
        if let Some(caller) = self.conductors.get(token) {
            return Some(caller.clone());
        }
        self.issued.contains_key(token).then_some(Caller::Run)
    }

    /// Hands a hook to the carry thread of `token`'s terminal, which answers
    /// `reply`. A hook of an ended terminal is allowed, and records nothing.
    pub(super) fn hook(
        &self,
        token: Option<&RunToken>,
        params: RunHookParams,
        reply: oneshot::Sender<Result<RunHookResult, RpcError>>,
    ) {
        let Some(calls) = token.and_then(|token| self.issued.get(token)) else {
            let _ = reply.send(Err(unknown_run()));
            return;
        };
        let call = HookCall { params, reply };
        let undelivered = match calls {
            Some(calls) => calls.send(call).err().map(|sent| sent.0),
            None => Some(call),
        };
        // The terminal ended meanwhile: nobody is left to refuse a stop.
        if let Some(call) = undelivered {
            let _ = call.reply.send(Ok(RunHookResult::new(None)));
        }
    }
}

/// The error for a call whose token this daemon never issued.
pub(super) fn unknown_run() -> RpcError {
    RpcError {
        code: code::UNKNOWN_RUN,
        message: "this is not a run of this daemon".to_string(),
        data: Some(ErrorData::UnknownRun),
    }
}

/// Issues tokens through the registry, from an actor's thread. The registry
/// takes the message before it can take a hook that holds the token, because
/// the hook is run by a process started after it.
pub(super) struct InboxTokens(pub(super) mpsc::UnboundedSender<Inbox>);

impl InboxTokens {
    /// A new token for `caller`, whose hooks arrive on `calls`.
    pub(super) fn send(&self, caller: Caller, calls: Sender<HookCall>) -> RunToken {
        let token = RunToken::random();
        let _ = self.0.send(Inbox::IssueToken(token.clone(), caller, calls));
        token
    }
}

impl RunTokens for InboxTokens {
    fn issue(&self, calls: Sender<HookCall>) -> RunToken {
        self.send(Caller::Run, calls)
    }

    fn issue_conductor(
        &self,
        patch: PatchId,
        woken: NoteWoken,
        calls: Sender<HookCall>,
    ) -> RunToken {
        self.send(Caller::Conductor(patch, woken), calls)
    }

    fn retire(&self, token: &RunToken) {
        let _ = self.0.send(Inbox::RetireToken(token.clone()));
    }
}
