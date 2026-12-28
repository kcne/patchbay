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
}

/// The carry thread of each token's terminal's run; none once the terminal ended.
#[derive(Default)]
pub(super) struct Tokens {
    issued: HashMap<RunToken, Option<Sender<HookCall>>>,
    /// The patch of each Conductor's token.
    conductors: HashMap<RunToken, (PatchId, NoteWoken)>,
}

impl Tokens {
    pub(super) fn issue(
        &mut self,
        token: RunToken,
        conductor: Option<(PatchId, NoteWoken)>,
        calls: Sender<HookCall>,
    ) {
        if let Some(conductor) = conductor {
            self.conductors.insert(token.clone(), conductor);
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
        if let Some((patch, woken)) = self.conductors.get(token) {
            return Some(Caller::Conductor(*patch, woken.clone()));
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
    fn send(&self, conductor: Option<(PatchId, NoteWoken)>, calls: Sender<HookCall>) -> RunToken {
        let token = RunToken::random();
        let _ = self
            .0
            .send(Inbox::IssueToken(token.clone(), conductor, calls));
        token
    }
}

impl RunTokens for InboxTokens {
    fn issue(&self, calls: Sender<HookCall>) -> RunToken {
        self.send(None, calls)
    }

    fn issue_conductor(
        &self,
        patch: PatchId,
        woken: NoteWoken,
        calls: Sender<HookCall>,
    ) -> RunToken {
        self.send(Some((patch, woken)), calls)
    }

    fn retire(&self, token: &RunToken) {
        let _ = self.0.send(Inbox::RetireToken(token.clone()));
    }
}
