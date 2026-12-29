//! The `permission` and `question` asks a live run's hooks wait on (#219,
//! #409). One hook is held at a time; the queue's answer is its reply, and a
//! tool that ran after a Yes in the terminal closes its `permission` ask.

use jiff::{SignedDuration, Timestamp};
use pb_core::{AskId, By, PatchCommand, PatchError, PatchEvent, RunKey, TerminalId, Via};
use pb_harness::claude_code::{
    PermissionReply, PermissionRequestInput, QuestionInput, ToolRanInput, ask_text, question_input,
    question_reply, question_text, session_rule,
};
use pb_proto::{RpcError, RunHookParams, RunHookResult};
use serde_json::Value;
use tokio::sync::oneshot;

use super::review::Reviewed;
use super::{CarriedPatch, Clock, EventSink, Ids, LiveAnswer, LiveCommands, Refused};
use crate::log::PatchLog;

/// A hook that waits for the person's answer to its ask.
pub(super) struct HeldAsk {
    pub(super) ask: AskId,
    pub(super) waits: Waits,
    pub(super) reply: oneshot::Sender<Result<RunHookResult, RpcError>>,
    /// In a terminal a hook that goes away may be the person's No or Esc,
    /// which the transcript tells of a moment later: wait for it.
    pub(super) reason_may_follow: bool,
    /// When the hook was first seen gone, while its reason is waited for.
    pub(super) gone: Option<Timestamp>,
}

/// How long a permission hook gone from a terminal run waits for its reason:
/// the transcript's line, or the program's end.
const REASON_WAIT: SignedDuration = SignedDuration::from_secs(2);

/// What the held hook asked, so its reply can be built.
pub(super) enum Waits {
    /// A tool: an `always` answer builds its rule from it, and the same tool
    /// running says the person answered in the terminal.
    Permission(PermissionRequestInput),
    /// `AskUserQuestion`: one ask per question, `answers` holding those
    /// given so far, and one reply after the last.
    Question {
        input: QuestionInput,
        answers: Vec<String>,
    },
}

/// What a hook or a client's answer may use of the world while the run's
/// process goes on.
pub(super) struct HookWorld<'a> {
    pub(super) clock: &'a dyn Clock,
    pub(super) ids: &'a mut dyn Ids,
    pub(super) events: &'a mut dyn EventSink,
}

/// Whether the hook `event` waits on an ask.
pub(super) fn asks_the_person(event: &str) -> bool {
    matches!(event, "permission-request" | "question")
}

/// Whether the hook `event` says a tool ran, or ran and failed.
pub(super) fn says_a_tool_ran(event: &str) -> bool {
    matches!(event, "post-tool-use" | "post-tool-use-failure")
}

impl CarriedPatch {
    /// A permission request or a question of run `key`: the ask it opens, if
    /// it opens one, and what its hook waits with. None when the hook changes
    /// nothing or is refused; it then prints nothing and Claude Code decides,
    /// or asks, for itself.
    pub(super) fn open_harness_ask(
        &mut self,
        log: &mut PatchLog,
        hook_world: HookWorld<'_>,
        (key, terminal): (&RunKey, TerminalId),
        hook: &RunHookParams,
    ) -> anyhow::Result<Option<(AskId, Waits)>> {
        let waits = match read(hook) {
            Ok(Some(waits)) => waits,
            Ok(None) => return Ok(None),
            Err(error) => {
                let event = &hook.event;
                hook_world
                    .events
                    .warning(&format!("{key}: {event} not read: {error}"));
                return Ok(None);
            }
        };
        let ask = self.ask_for(log, hook_world, (key, terminal), &waits)?;
        Ok(ask.map(|ask| (ask, waits)))
    }

    /// Opens the ask for what `waits` asks next, unless the decider refuses
    /// it or the terminal is one the run left.
    fn ask_for(
        &mut self,
        log: &mut PatchLog,
        hook_world: HookWorld<'_>,
        (key, terminal): (&RunKey, TerminalId),
        waits: &Waits,
    ) -> anyhow::Result<Option<AskId>> {
        let ask = hook_world.ids.ask();
        let now = hook_world.clock.now();
        let cmd = match waits {
            Waits::Permission(input) => PatchCommand::PermissionRequested {
                key: key.clone(),
                terminal,
                text: ask_text(input),
                ask,
                now,
            },
            Waits::Question { input, answers } => {
                let Some(question) = input.questions.get(answers.len()) else {
                    return Ok(None);
                };
                PatchCommand::QuestionAsked {
                    key: key.clone(),
                    terminal,
                    text: question_text(question),
                    choices: question.options.iter().map(|o| o.label.clone()).collect(),
                    ask,
                    now,
                }
            }
        };
        let decided = match self.decide(&cmd) {
            Ok(decided) => decided,
            Err(error) => {
                hook_world
                    .events
                    .warning(&format!("{key}: ask refused: {error}"));
                return Ok(None);
            }
        };
        if decided.is_empty() {
            return Ok(None);
        }
        self.append_to(log, hook_world.events, &decided)?;
        Ok(Some(ask))
    }

    /// A held hook that went away closes its ask by Patchbay, a permission
    /// as a deny; true if it did. While the run is `ending` (a pause, stop or
    /// close), a hook gone with claude's process group is no answer: the
    /// run's end closes the ask, with no event. So does a claude that exits
    /// while a terminal run's permission waits for its reason.
    pub(super) fn release_gone_hook(
        &mut self,
        log: &mut PatchLog,
        (events, clock): (&mut dyn EventSink, &dyn Clock),
        (key, terminal): (&RunKey, TerminalId),
        (held, ending): (&mut Option<HeldAsk>, bool),
    ) -> anyhow::Result<bool> {
        if ending {
            return Ok(false);
        }
        let Some(waiting) = held.as_mut().filter(|waiting| waiting.reply.is_closed()) else {
            return Ok(false);
        };
        if waiting.reason_may_follow && matches!(waiting.waits, Waits::Permission(_)) {
            let now = clock.now();
            if now.duration_since(*waiting.gone.get_or_insert(now)) < REASON_WAIT {
                return Ok(false);
            }
        }
        *held = None;
        let cmd = PatchCommand::HarnessAskReleased {
            key: key.clone(),
            terminal,
            now: clock.now(),
        };
        self.record_if_new(log, events, &cmd)?;
        Ok(true)
    }

    /// A tool ran. If it is the one the held permission request asked about,
    /// the person said Yes in the terminal: the ask closes so, and the hook,
    /// which Claude Code left running, prints nothing. True if it did.
    pub(super) fn tool_ran(
        &mut self,
        log: &mut PatchLog,
        hook_world: HookWorld<'_>,
        payload: &Value,
        held: &mut Option<HeldAsk>,
    ) -> anyhow::Result<bool> {
        let Some(HeldAsk {
            waits: Waits::Permission(asked),
            ..
        }) = held.as_ref()
        else {
            return Ok(false);
        };
        let ran: ToolRanInput = match serde_json::from_value(payload.clone()) {
            Ok(ran) => ran,
            Err(error) => {
                hook_world
                    .events
                    .warning(&format!("tool hook not read: {error}"));
                return Ok(false);
            }
        };
        // Another tool's result, say of a parallel call, answers nothing.
        if ran.tool_name != asked.tool_name || ran.tool_input != asked.tool_input {
            return Ok(false);
        }
        self.close_held(log, hook_world, held, ("allow", By::Person, Via::Terminal))
    }

    /// The held permission request was answered somewhere its hook doesn't
    /// hear of: the ask closes with `choice`, by `by`, and the hook, if still
    /// there, prints nothing. True if there was one.
    pub(super) fn close_held(
        &mut self,
        log: &mut PatchLog,
        hook_world: HookWorld<'_>,
        held: &mut Option<HeldAsk>,
        (choice, by, via): (&str, By, Via),
    ) -> anyhow::Result<bool> {
        let Some(HeldAsk {
            ask,
            waits: Waits::Permission(_),
            ..
        }) = held.as_ref()
        else {
            return Ok(false);
        };
        let (ask, next, now) = (*ask, hook_world.ids.ask(), hook_world.clock.now());
        let answer = |by| PatchCommand::Answer {
            ask,
            choice: Some(choice.to_string()),
            text: None,
            action: None,
            review: None,
            next,
            by,
            via,
            now,
        };
        let mut cmd = answer(by);
        let mut decided = self.decide(&cmd);
        // A Conductor may interrupt its own session's run but never answers
        // its asks (D53). The turn is over all the same, so Patchbay closes it.
        if matches!(decided, Err(PatchError::OwnRunsAsk(_))) {
            cmd = answer(By::Patchbay);
            decided = self.decide(&cmd);
        }
        // The core may have closed the ask already, at the run's end: then
        // there is nothing to record, but the hook still goes.
        let decided = match decided {
            Ok(decided) => decided,
            Err(PatchError::AskNotOpen(_)) => Vec::new(),
            Err(error) => {
                return Err(anyhow::Error::new(error).context(format!("rejected {cmd:?}")));
            }
        };
        self.append_to(log, &mut *hook_world.events, &decided)?;
        if let Some(held) = held.take() {
            let _ = held.reply.send(Ok(RunHookResult::new(None)));
        }
        Ok(true)
    }

    /// One moment of a live run: a hook that went away closes the held ask;
    /// otherwise the clients' waiting answers are taken, and the one to that
    /// ask goes to the hook.
    pub(super) fn live_ask(
        &mut self,
        log: &mut PatchLog,
        (events, ids, clock): (&mut dyn EventSink, &mut dyn Ids, &dyn Clock),
        (key, terminal): (&RunKey, TerminalId),
        (held, ending): (&mut Option<HeldAsk>, bool),
        live: Option<&mut (dyn LiveCommands + '_)>,
    ) -> anyhow::Result<Option<Reviewed>> {
        let Some(live) = live else {
            return Ok(None);
        };
        if self.release_gone_hook(log, (&mut *events, clock), (key, terminal), (held, ending))? {
            live.asks_changed(self.open_asks());
        }
        let mut reviewed = None;
        live.answers(&mut |answer| {
            let hook_world = HookWorld {
                clock,
                ids: &mut *ids,
                events: &mut *events,
            };
            if self.review_ask(key) != Some(answer.ask) {
                return self.answer_held(log, hook_world, (key, terminal), held, answer);
            }
            let answered = self.answer_live_review(log, hook_world, held.is_some(), answer)?;
            Ok(answered.map(|then| {
                // A run that ends takes its harness ask with it.
                if matches!(then, Some(Reviewed::Ends))
                    && let Some(held) = held.take()
                {
                    let _ = held.reply.send(Ok(RunHookResult::new(None)));
                }
                if then.is_some() {
                    reviewed = then;
                }
                self.open_asks()
            }))
        })?;
        Ok(reviewed)
    }

    /// A client's answer to the held ask: recorded, then replied to the hook,
    /// or, with questions left, followed by the next one's ask.
    fn answer_held(
        &mut self,
        log: &mut PatchLog,
        hook_world: HookWorld<'_>,
        run: (&RunKey, TerminalId),
        held: &mut Option<HeldAsk>,
        answer: LiveAnswer,
    ) -> anyhow::Result<Result<Vec<pb_proto::AskView>, Refused>> {
        let Some(waiting) = held.as_mut().filter(|waiting| waiting.ask == answer.ask) else {
            return Ok(Err(if self.asks.contains_key(&answer.ask) {
                Refused::Because("a run is live: answer that ask once the run ends".to_string())
            } else {
                Refused::Closed(answer.ask)
            }));
        };
        if waiting.gone.is_some() {
            return Ok(Err(Refused::Because(
                "claude no longer waits on that ask: it is closing".to_string(),
            )));
        }
        if answer.acts || answer.review.is_some() {
            let takes = match waiting.waits {
                Waits::Permission(_) => "allow, always or deny",
                Waits::Question { .. } => "a choice or text",
            };
            return Ok(Err(Refused::Because(format!(
                "a run is live: its ask takes {takes}"
            ))));
        }
        let cmd = PatchCommand::Answer {
            ask: waiting.ask,
            choice: answer.choice,
            text: answer.text,
            action: None,
            review: None,
            next: hook_world.ids.ask(),
            by: answer.by,
            via: answer.via,
            now: hook_world.clock.now(),
        };
        let decided = match self.decide(&cmd) {
            Ok(decided) => decided,
            Err(PatchError::AskNotOpen(ask)) => return Ok(Err(Refused::Closed(ask))),
            Err(error) => return Ok(Err(Refused::Because(error.to_string()))),
        };
        self.append_to(log, &mut *hook_world.events, &decided)?;
        let answered = decided.iter().find_map(|event| match event {
            PatchEvent::Answered { choice, text, .. } => Some((choice.as_deref(), text.as_deref())),
            _ => None,
        });
        let Some((choice, text)) = answered else {
            return Ok(Ok(self.open_asks()));
        };
        let reply = match &mut waiting.waits {
            Waits::Permission(input) => Some(permission_reply(input, choice, text).to_json()),
            Waits::Question { input, answers } => {
                answers.push(said(choice, text));
                (answers.len() >= input.questions.len()).then(|| question_reply(input, answers))
            }
        };
        let reply = match reply {
            Some(reply) => Some(reply),
            None => match self.ask_for(log, hook_world, run, &waiting.waits)? {
                Some(next) => {
                    waiting.ask = next;
                    return Ok(Ok(self.open_asks()));
                }
                // No ask for the next question: Claude asks them all itself.
                None => None,
            },
        };
        if let Some(waiting) = held.take() {
            let _ = waiting.reply.send(Ok(RunHookResult::new(reply)));
        }
        Ok(Ok(self.open_asks()))
    }
}

/// What the hook asks; none for a question call with no question.
fn read(hook: &RunHookParams) -> Result<Option<Waits>, serde_json::Error> {
    if hook.event == "question" {
        let input = question_input(&hook.payload)?;
        return Ok((!input.questions.is_empty()).then(|| Waits::Question {
            input,
            answers: Vec::new(),
        }));
    }
    let input = serde_json::from_value(hook.payload.clone())?;
    Ok(Some(Waits::Permission(input)))
}

/// The reply to a permission request: the decider only lets `allow`,
/// `always` and `deny` through.
fn permission_reply(
    input: &PermissionRequestInput,
    choice: Option<&str>,
    text: Option<&str>,
) -> PermissionReply {
    match choice {
        Some("allow") => PermissionReply::Allow,
        Some("always") => match session_rule(input) {
            Some(rule) => PermissionReply::AllowForSession { rule },
            None => PermissionReply::Allow,
        },
        _ => PermissionReply::Deny {
            message: text.map(str::to_string),
        },
    }
}

/// A question's answer as Claude reads it, one string: the choice, the text,
/// or the choice with the text on the next line.
fn said(choice: Option<&str>, text: Option<&str>) -> String {
    [choice, text]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}
