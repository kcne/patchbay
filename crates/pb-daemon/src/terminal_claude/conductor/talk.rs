//! The turn an open Conductor is in, a run's or not, and when it is over.
//!
//! What `claude` 2.1.357 does shapes this. `UserPromptSubmit` begins a turn,
//! and one of `Stop`, `StopFailure` (an API error) or an interrupt line in the
//! transcript ends it. A message sent during a turn fires `UserPromptSubmit`
//! at once; the turn takes it in or it gets a turn of its own, and only the
//! transcript's queue says which. Esc before any output leaves no trace at
//! all, so there, and only there, a terminal that fell still says the turn is
//! over: a `claude` at work, or showing a dialog, can be still for as long as
//! it likes when the person asked it for less motion.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use pb_core::TerminalId;
use pb_harness::claude_code::{QueueChange, QueueStep, TranscriptInterrupt, is_notification};
use pb_proto::RunHookParams;

/// How long a terminal is still for an Esc in it to have ended the turn.
const STILL: Duration = Duration::from_secs(3);

/// What a hook says of whose turn it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Heard {
    /// The launch's own message was submitted.
    Launch,
    /// `claude` told itself that a background task ended: nobody sent this.
    Notification,
    /// Any other message was submitted.
    Message,
    /// The turn is under way: it stopped, failed, or asks.
    Turn,
    /// Nothing of a turn.
    Other,
}

/// The turns of one open Conductor.
#[derive(Debug, Default)]
pub(super) struct Talk {
    /// The launch carried a message whose turn hasn't begun.
    launching: bool,
    now: Option<UnderWay>,
    /// The messages that wait, oldest first: whether each is a notification.
    waiting: VecDeque<bool>,
}

/// A turn that began, and those of the messages sent during it.
#[derive(Debug)]
struct UnderWay {
    /// When it was heard of, as the transcript stamps its lines.
    at: Timestamp,
    since: Instant,
    /// Everything sent during it.
    all: Sent,
    /// What a person or the daemon sent during it.
    messages: Sent,
    /// How many of its turns ended.
    ended: u32,
    /// A permission or a question waits for an answer.
    asking: bool,
}

/// The messages sent during a turn.
#[derive(Debug, Default)]
struct Sent {
    /// Those whose `UserPromptSubmit` came.
    heard: u32,
    /// Those the transcript told of.
    told: u32,
    /// Those that got a turn of their own.
    own_turn: u32,
}

impl Sent {
    /// Whether the last of the turns is over, after `ended` of them; none when
    /// only the transcript can say and it hasn't.
    fn over(&self, ended: u32, waiting: usize) -> Option<bool> {
        if ended > self.heard {
            Some(true)
        } else if ended == 0 {
            Some(false)
        } else if self.told >= self.heard {
            Some(waiting == 0 && ended > self.own_turn.min(self.heard))
        } else {
            None
        }
    }
}

impl UnderWay {
    fn new() -> Self {
        Self {
            at: Timestamp::now(),
            since: Instant::now(),
            all: Sent::default(),
            messages: Sent::default(),
            ended: 0,
            asking: false,
        }
    }
}

impl Talk {
    /// Of a Conductor launched with a message, or with none.
    pub(super) fn launched(with_message: bool) -> Self {
        Self {
            launching: with_message,
            ..Self::default()
        }
    }

    /// Whether the launch's message still has to begin its turn.
    pub(super) fn launching(&self) -> bool {
        self.launching
    }

    /// Whether a turn that began isn't known to be over.
    pub(super) fn under_way(&self) -> bool {
        self.now.is_some()
    }

    /// Takes what a hook tells. `escaped` is when an Esc was last sent.
    pub(super) fn hear(&mut self, hook: &RunHookParams, escaped: Option<Instant>) -> Heard {
        match hook.event.as_str() {
            "user-prompt-submit" => self.submitted(
                hook.payload["prompt"].as_str().is_some_and(is_notification),
                escaped,
            ),
            // One that no turn is known for ends nothing.
            "stop" | "stop-failure" => {
                self.launching = false;
                if let Some(now) = &mut self.now {
                    now.ended += 1;
                    now.asking = false;
                }
                self.settle();
                Heard::Turn
            }
            "permission-request" | "question" => {
                self.launching = false;
                self.now.get_or_insert_with(UnderWay::new).asking = true;
                Heard::Turn
            }
            "post-tool-use" | "post-tool-use-failure" => {
                if let Some(now) = &mut self.now {
                    now.asking = false;
                }
                Heard::Other
            }
            "session-end" => {
                self.now = None;
                self.waiting.clear();
                Heard::Other
            }
            _ => Heard::Other,
        }
    }

    fn submitted(&mut self, notification: bool, escaped: Option<Instant>) -> Heard {
        let ended = self
            .now
            .as_ref()
            .is_none_or(|now| escaped.is_some_and(|at| at > now.since));
        if ended {
            self.now = Some(UnderWay::new());
        } else if let Some(now) = &mut self.now {
            now.all.heard += 1;
            now.messages.heard += u32::from(!notification);
        }
        if notification {
            Heard::Notification
        } else if std::mem::take(&mut self.launching) {
            Heard::Launch
        } else {
            Heard::Message
        }
    }

    /// Takes what the transcript tells. Lines older than the turn are an
    /// earlier one's.
    pub(super) fn read(&mut self, changes: &[QueueChange], interrupts: &[TranscriptInterrupt]) {
        for change in changes {
            let now = self.now.as_mut().filter(|now| change.at >= now.at);
            match change.step {
                QueueStep::Queued { notification } => {
                    self.waiting.push_back(notification);
                    if let Some(now) = now {
                        now.all.told += 1;
                        now.messages.told += u32::from(!notification);
                    }
                }
                QueueStep::TakenIn { notification } => {
                    if let Some(at) = self.waiting.iter().position(|kind| *kind == notification) {
                        self.waiting.remove(at);
                    }
                }
                QueueStep::OwnTurn => {
                    let notification = self.waiting.pop_front().unwrap_or_default();
                    if let Some(now) = now {
                        now.all.own_turn += 1;
                        now.messages.own_turn += u32::from(!notification);
                    }
                }
                _ => self.waiting.clear(),
            }
        }
        for interrupt in interrupts {
            if let Some(now) = self.now.as_mut().filter(|now| interrupt.at >= now.at) {
                now.ended += 1;
                now.asking = false;
            }
        }
        self.settle();
    }

    /// Lets the turn go if it, and those of what was sent during it, are over.
    fn settle(&mut self) {
        let waiting = self.waiting.len();
        if self
            .now
            .as_ref()
            .is_some_and(|now| now.all.over(now.ended, waiting) == Some(true))
        {
            self.now = None;
        }
    }

    /// Lets go of a turn that only a `still` terminal can tell the end of: one
    /// an Esc was sent in, or the one a queued message may have got when the
    /// transcript doesn't say. Never while `claude` asks.
    pub(super) fn fell_still(&mut self, still: bool, escaped: Option<Instant>) {
        let waiting = self.waiting.len();
        if still
            && self.now.as_ref().is_some_and(|now| {
                !now.asking
                    && (escaped.is_some_and(|at| at > now.since)
                        || now.all.over(now.ended, waiting).is_none())
            })
        {
            self.now = None;
        }
    }

    /// Whether every message sent during the turn was answered: what is left
    /// under way, if anything, is a notification's turn.
    pub(super) fn answered(&self) -> bool {
        let waiting = self.waiting.iter().filter(|kind| !**kind).count();
        self.now
            .as_ref()
            .is_none_or(|now| now.messages.over(now.ended, waiting) == Some(true))
    }
}

/// When a terminal last drew.
#[derive(Debug, Clone)]
pub(super) struct Drawn {
    since: Instant,
    at: Arc<AtomicU64>,
}

impl Drawn {
    pub(super) fn new() -> Self {
        Self {
            since: Instant::now(),
            at: Arc::new(AtomicU64::new(0)),
        }
    }

    /// It drew now.
    pub(super) fn now(&self) {
        self.at.store(self.millis(), Ordering::Relaxed);
    }

    pub(super) fn still(&self) -> bool {
        let drawn = Duration::from_millis(self.at.load(Ordering::Relaxed));
        self.since.elapsed().saturating_sub(drawn) >= STILL
    }

    fn millis(&self) -> u64 {
        u64::try_from(self.since.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// When a key that interrupts `claude` was last sent to each terminal, by a
/// person or by the daemon. What a client types reaches the terminal without
/// passing the patch's actor.
#[derive(Debug, Clone, Default)]
pub(crate) struct Escapes(Arc<Mutex<HashMap<TerminalId, Instant>>>);

impl Escapes {
    /// `bytes` were sent to `terminal`.
    pub(crate) fn sent(&self, terminal: TerminalId, bytes: &[u8]) {
        if interrupts(bytes) {
            self.map().insert(terminal, Instant::now());
        }
    }

    pub(super) fn last(&self, terminal: TerminalId) -> Option<Instant> {
        self.map().get(&terminal).copied()
    }

    pub(super) fn forget(&self, terminal: TerminalId) {
        self.map().remove(&terminal);
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<TerminalId, Instant>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether `bytes` hold an Esc or a Ctrl-C, plain or as a terminal with the
/// kitty keyboard protocol sends them. Other keys start with an Esc byte too.
fn interrupts(bytes: &[u8]) -> bool {
    const KITTY: [&[u8]; 4] = [b"\x1b[27u", b"\x1b[27;", b"\x1b[99;5u", b"\x1b[99;5:"];
    bytes.ends_with(b"\x1b")
        || bytes.contains(&0x03)
        || KITTY
            .iter()
            .any(|key| bytes.windows(key.len()).any(|part| part == *key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::SignedDuration;
    use pb_core::HarnessId;
    use serde_json::json;

    fn hear(talk: &mut Talk, event: &str) -> Heard {
        said(talk, event, "do it", None)
    }

    fn said(talk: &mut Talk, event: &str, prompt: &str, escaped: Option<Instant>) -> Heard {
        let payload = json!({"prompt": prompt});
        talk.hear(
            &RunHookParams::new(HarnessId::ClaudeCode, event, payload),
            escaped,
        )
    }

    fn line(step: QueueStep) -> QueueChange {
        let mut change = pb_harness::claude_code::transcript_queue(
            br#"{"type":"queue-operation","operation":"dequeue","timestamp":"2026-01-01T00:00:00Z"}"#
                .as_slice(),
        )[0];
        change.at = Timestamp::now();
        change.step = step;
        change
    }

    const QUEUED: QueueStep = QueueStep::Queued {
        notification: false,
    };
    const TAKEN_IN: QueueStep = QueueStep::TakenIn {
        notification: false,
    };

    fn interrupt(at: Timestamp) -> TranscriptInterrupt {
        let line = format!(
            "{}\n",
            json!({"type": "user", "timestamp": at.to_string(),
                "message": {"content": [{"type": "text", "text": "[Request interrupted by user]"}]}})
        );
        pb_harness::claude_code::transcript_interrupts(line.as_bytes())[0]
    }

    #[test]
    fn a_turn_ends_at_its_stop_or_its_failure() {
        for end in ["stop", "stop-failure"] {
            let mut talk = Talk::launched(true);
            assert_eq!(hear(&mut talk, "user-prompt-submit"), Heard::Launch);
            assert!(talk.under_way() && !talk.launching());

            hear(&mut talk, end);

            assert!(!talk.under_way(), "{end}");
        }
    }

    #[test]
    fn a_still_terminal_ends_only_a_turn_an_esc_was_sent_in() {
        let mut talk = Talk::default();
        let before = Instant::now();
        hear(&mut talk, "user-prompt-submit");

        talk.fell_still(true, None);
        talk.fell_still(true, Some(before));
        assert!(talk.under_way());

        talk.fell_still(false, Some(Instant::now()));
        assert!(talk.under_way());

        talk.fell_still(true, Some(Instant::now()));
        assert!(!talk.under_way());
    }

    #[test]
    fn a_turn_that_asks_isnt_over_however_still_it_is() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        let escaped = Some(Instant::now());
        hear(&mut talk, "permission-request");

        talk.fell_still(true, escaped);
        assert!(talk.under_way());

        hear(&mut talk, "post-tool-use");
        talk.fell_still(true, escaped);
        assert!(!talk.under_way());
    }

    #[test]
    fn a_queued_message_the_turn_took_in_is_over_with_it() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        hear(&mut talk, "user-prompt-submit");
        talk.read(&[line(QUEUED), line(TAKEN_IN)], &[]);

        hear(&mut talk, "stop");

        assert!(!talk.under_way());
    }

    #[test]
    fn a_queued_message_with_a_turn_of_its_own_keeps_it_going_however_still() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        hear(&mut talk, "user-prompt-submit");
        talk.read(&[line(QUEUED)], &[]);
        hear(&mut talk, "stop");
        talk.fell_still(true, None);
        assert!(talk.under_way() && !talk.answered());

        talk.read(&[line(QueueStep::OwnTurn)], &[]);
        talk.fell_still(true, None);
        assert!(talk.under_way() && !talk.answered());

        hear(&mut talk, "stop");
        assert!(!talk.under_way());
    }

    #[test]
    fn an_interrupt_ends_its_turn_and_a_queued_message_still_gets_its_own() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        hear(&mut talk, "user-prompt-submit");
        talk.read(
            &[line(QUEUED), line(QueueStep::OwnTurn)],
            &[interrupt(Timestamp::now())],
        );
        assert!(talk.under_way());

        hear(&mut talk, "stop");
        assert!(!talk.under_way());
    }

    #[test]
    fn an_earlier_turns_interrupt_ends_nothing() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");

        talk.read(
            &[],
            &[interrupt(Timestamp::now() - SignedDuration::from_secs(9))],
        );

        assert!(talk.under_way());
    }

    #[test]
    fn a_notifications_turn_is_nobodys_message() {
        let note = "<task-notification>\n<task-id>b</task-id>";
        let mut talk = Talk::launched(true);

        assert_eq!(
            said(&mut talk, "user-prompt-submit", note, None),
            Heard::Notification
        );

        assert!(talk.launching() && talk.under_way() && !talk.answered());
    }

    #[test]
    fn a_notification_queued_in_a_turn_keeps_the_conductor_busy_but_not_the_message() {
        let notification = true;
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        said(&mut talk, "user-prompt-submit", "<task-notification>", None);
        talk.read(&[line(QueueStep::Queued { notification })], &[]);

        hear(&mut talk, "stop");

        assert!(talk.answered() && talk.under_way());
    }

    #[test]
    fn a_message_after_an_esc_is_a_turn_of_its_own() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");

        said(
            &mut talk,
            "user-prompt-submit",
            "rather this",
            Some(Instant::now()),
        );
        hear(&mut talk, "stop");

        assert!(!talk.under_way());
    }

    #[test]
    fn an_esc_is_told_from_other_keys() {
        for key in [
            &b"\x1b"[..],
            b"\x1b\x1b",
            b"\x03",
            b"\x1b[27u",
            b"\x1b[27;1:1u",
            b"\x1b[99;5u",
        ] {
            assert!(interrupts(key), "{key:?}");
        }
        for key in [
            &b"\x1b[A"[..],
            b"docs\r",
            b"\x1b[200~hi\x1b[201~",
            b"\x1b[99u",
        ] {
            assert!(!interrupts(key), "{key:?}");
        }
    }
}
