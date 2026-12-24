//! The turn an open Conductor is in, a run's or not, and when it is over.
//!
//! What `claude` 2.1.357 does shapes this. `UserPromptSubmit` begins a turn,
//! and one of `Stop`, `StopFailure` (an API error) or an interrupt line in the
//! transcript ends it. A message sent during a turn fires `UserPromptSubmit`
//! at once and waits in the transcript's queue: the turn takes it in, or it
//! leaves the queue after the turn's end, which begins the next one. All that
//! leave it together share that turn and its one `Stop`, so nothing here
//! counts: what happened last decides. `claude` waits for the `Stop` hook
//! before it goes on, but not for `StopFailure`, which can come after the next
//! turn began.
//!
//! Two things leave no trace. An Esc before any output ends a turn silently,
//! and a slash command that `claude` runs itself never says that it is over.
//! There, and where the transcript doesn't tell of a message sent during a
//! turn, a terminal that fell still says so. Nowhere else: a `claude` at work,
//! or showing a dialog, can be still for as long as it likes when the person
//! asked it for less motion.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use pb_core::TerminalId;
use pb_harness::claude_code::{
    QueueChange, QueueStep, Queued, TranscriptInterrupt, is_notification,
};
use pb_proto::RunHookParams;

/// How long a terminal is still for what no hook or line tells to be over.
const STILL: Duration = Duration::from_secs(3);

/// How long the transcript may take to tell that a message sent during a turn
/// waits: `claude` writes that line right after the message's hook.
const TOLD_WITHIN: Duration = Duration::from_secs(1);

/// What a hook says of whose turn it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Heard {
    /// The launch's own message was submitted.
    Launch,
    /// The turn is one `claude` started itself as a background task ended:
    /// nobody sent it anything.
    Notification,
    /// Any other message was submitted.
    Message,
    /// A message's turn is under way: it stopped, failed, or asks.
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
    /// When the last turn ended.
    ended: Option<Moment>,
    /// The last turn that answered a message was interrupted.
    interrupted: bool,
    /// The transcript's queue, oldest first.
    waiting: VecDeque<Waiting>,
    /// The messages sent during a turn that the transcript hasn't told of.
    untold: VecDeque<Moment>,
}

/// A moment, as the transcript stamps its lines and as Escs are timed.
#[derive(Debug, Clone, Copy)]
struct Moment {
    at: Timestamp,
    since: Instant,
}

impl Moment {
    fn now() -> Self {
        Self {
            at: Timestamp::now(),
            since: Instant::now(),
        }
    }

    /// The moment a transcript line was written at.
    fn of(at: Timestamp) -> Self {
        let now = Self::now();
        let ago = Duration::try_from(now.at.duration_since(at)).unwrap_or_default();
        Self {
            at,
            since: now.since.checked_sub(ago).unwrap_or(now.since),
        }
    }
}

/// A turn that began and isn't known to be over.
#[derive(Debug)]
struct UnderWay {
    began: Moment,
    /// What it answers. A slash command until it proves to be a prompt.
    whose: Queued,
    /// A permission or a question waits for an answer.
    asking: bool,
    /// It took a message sent during the turn before it, whose end no hook
    /// told yet: a `StopFailure` may.
    follows_untold: bool,
}

impl UnderWay {
    fn new(whose: Queued, began: Moment) -> Self {
        Self {
            began,
            whose,
            asking: false,
            follows_untold: false,
        }
    }
}

/// What waits in the transcript's queue.
#[derive(Debug)]
struct Waiting {
    at: Timestamp,
    what: Queued,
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

    /// Whether a turn isn't known to be over, or something waits for its own.
    pub(super) fn under_way(&self) -> bool {
        self.now.is_some() || !self.waiting.is_empty() || !self.untold.is_empty()
    }

    /// Whether every message was answered or interrupted: what is left, if
    /// anything, is a notification's turn.
    pub(super) fn answered(&self) -> bool {
        self.now
            .as_ref()
            .is_none_or(|now| now.whose == Queued::Notification)
            && self
                .waiting
                .iter()
                .all(|waiting| waiting.what == Queued::Notification)
            && self.untold.is_empty()
    }

    /// Whether the last turn that answered a message was interrupted.
    pub(super) fn interrupted(&self) -> bool {
        self.interrupted
    }

    /// Takes what a hook tells, after what the transcript told so far.
    pub(super) fn hear(&mut self, hook: &RunHookParams) -> Heard {
        match hook.event.as_str() {
            "user-prompt-submit"
                if hook.payload["prompt"].as_str().is_some_and(is_notification) =>
            {
                if self.now.is_none() {
                    self.begin(Queued::Notification, Moment::now());
                }
                Heard::Notification
            }
            "user-prompt-submit" => self.submitted(),
            "stop-failure" if self.failed_before() => Heard::Other,
            event @ ("stop" | "stop-failure") => {
                let notification = self.is_notifications();
                let mut ended = Moment::now();
                match &self.now {
                    // It failed at some time before now, and what waited may
                    // have left the queue since.
                    Some(now) if event == "stop-failure" && self.untold.is_empty() => {
                        ended.at = now.began.at;
                    }
                    Some(_) => {}
                    // The turn of what the transcript never told of.
                    None => self.untold.clear(),
                }
                self.end(ended);
                if notification {
                    return Heard::Notification;
                }
                self.launching = false;
                self.interrupted = false;
                Heard::Turn
            }
            "permission-request" | "question" => {
                let notification = self.is_notifications();
                let now = self
                    .now
                    .get_or_insert_with(|| UnderWay::new(Queued::Message, Moment::now()));
                now.asking = true;
                if notification {
                    return Heard::Notification;
                }
                now.whose = Queued::Message;
                self.launching = false;
                Heard::Turn
            }
            "post-tool-use" | "post-tool-use-failure" => {
                if let Some(now) = &mut self.now {
                    now.asking = false;
                }
                Heard::Other
            }
            "session-end" => {
                self.end(Moment::now());
                self.waiting.clear();
                self.untold.clear();
                Heard::Other
            }
            _ => Heard::Other,
        }
    }

    /// A message was submitted: it begins a turn, or was sent during one.
    fn submitted(&mut self) -> Heard {
        let launch = std::mem::take(&mut self.launching);
        match &mut self.now {
            None => self.begin(Queued::Message, Moment::now()),
            // In a resumed session it may have left the queue already.
            Some(now) if launch && now.whose == Queued::Message => {}
            // The command's own, which comes as its turn begins.
            Some(now) if now.whose == Queued::SlashCommand => now.whose = Queued::Message,
            Some(_) => self.untold.push_back(Moment::now()),
        }
        if launch {
            Heard::Launch
        } else {
            Heard::Message
        }
    }

    /// Whether the turn under way is a notification's alone.
    fn is_notifications(&self) -> bool {
        self.untold.is_empty()
            && self
                .now
                .as_ref()
                .is_some_and(|now| now.whose == Queued::Notification)
    }

    /// Whether a `StopFailure` that comes now is the turn's before this one.
    /// Asked once: the next is this turn's.
    fn failed_before(&mut self) -> bool {
        self.now.as_mut().is_some_and(|now| {
            std::mem::take(&mut now.follows_untold) && now.began.since.elapsed() < TOLD_WITHIN
        })
    }

    fn begin(&mut self, whose: Queued, began: Moment) {
        self.now = Some(UnderWay::new(whose, began));
    }

    fn end(&mut self, ended: Moment) {
        self.now = None;
        self.ended = Some(ended);
    }

    /// Takes what the transcript tells, by the time of its lines: in the file,
    /// the `dequeue` stands before the interrupt it follows.
    pub(super) fn read(&mut self, changes: &[QueueChange], interrupts: &[TranscriptInterrupt]) {
        let mut interrupts = interrupts.iter().peekable();
        let mut changes = changes.to_vec();
        changes.sort_by_key(|change| change.at);
        for change in changes {
            while let Some(interrupt) = interrupts.next_if(|line| line.at <= change.at) {
                self.cut_off(interrupt.at);
            }
            self.queue(change);
        }
        for interrupt in interrupts {
            self.cut_off(interrupt.at);
        }
    }

    /// An interrupt line written at `at` ends the turn it came in; one from
    /// before the turn is an earlier one's.
    fn cut_off(&mut self, at: Timestamp) {
        if let Some(now) = self.now.as_ref().filter(|now| at > now.began.at) {
            self.interrupted |= now.whose != Queued::Notification;
            self.end(Moment::of(at));
        }
    }

    fn queue(&mut self, change: QueueChange) {
        let at = change.at;
        match change.step {
            QueueStep::Queued(what) => {
                if what == Queued::Message
                    && self
                        .untold
                        .front()
                        .is_some_and(|sent| at >= as_stamped(sent.at))
                {
                    self.untold.pop_front();
                }
                self.waiting.push_back(Waiting { at, what });
            }
            QueueStep::TakenIn(what) => {
                let found = self.waiting.iter().position(|one| one.what == what);
                self.waiting.remove(found.unwrap_or_default());
                if let Some(now) = &mut self.now {
                    now.whose = together(now.whose, what);
                }
            }
            QueueStep::OwnTurn => {
                let next = self.waiting.pop_front();
                let what = next.as_ref().map_or(Queued::Message, |next| next.what);
                match &mut self.now {
                    // What was sent during a turn, and what follows a command,
                    // leaves the queue only once that is over.
                    Some(now)
                        if now.whose == Queued::SlashCommand
                            || next.is_some_and(|next| next.at > now.began.at) =>
                    {
                        *now = UnderWay {
                            follows_untold: now.whose != Queued::SlashCommand,
                            ..UnderWay::new(what, Moment::of(at))
                        };
                    }
                    Some(now) => now.whose = together(now.whose, what),
                    None if self.ended.is_none_or(|ended| at >= as_stamped(ended.at)) => {
                        self.begin(what, Moment::of(at));
                    }
                    // Its turn is over already.
                    None => {}
                }
            }
            _ => self.waiting.clear(),
        }
    }

    /// Settles by `now` what no hook or line tells, from when the terminal last
    /// drew and when an Esc was last sent to it.
    pub(super) fn settle(&mut self, now: Instant, drawn: Instant, escaped: Option<Instant>) {
        let still_since = |at: Instant| now.saturating_duration_since(at.max(drawn)) >= STILL;
        while let Some(sent) = self.untold.front().copied() {
            if now.saturating_duration_since(sent.since) < TOLD_WITHIN {
                return;
            }
            match (&mut self.now, self.ended) {
                // The Esc ended the turn, so it didn't wait: it began the next.
                (Some(turn), _) if escaped.is_some_and(|at| at > turn.began.since) => {
                    turn.began = sent;
                    turn.whose = Queued::Message;
                }
                // The transcript doesn't tell. The turn may still answer it.
                (Some(_), _) => return,
                // That turn may have been its own, or another follows.
                (None, Some(ended)) if ended.at >= sent.at => {
                    if !still_since(ended.since) {
                        return;
                    }
                }
                (None, _) => self.begin(Queued::Message, sent),
            }
            self.untold.pop_front();
        }
        // Nothing else says that an Esc before any output ended the turn, or
        // that a command `claude` ran itself is over. Never while it asks.
        let Some(turn) = self.now.as_ref().filter(|turn| !turn.asking) else {
            return;
        };
        let since = escaped
            .filter(|at| *at > turn.began.since)
            .or((turn.whose == Queued::SlashCommand).then_some(turn.began.since));
        if since.is_some_and(still_since) {
            self.interrupted |= turn.whose == Queued::Message;
            self.end(Moment::now());
        }
    }
}

/// Whose turn it is that answers both.
fn together(one: Queued, other: Queued) -> Queued {
    match (one, other) {
        (Queued::Notification, Queued::Notification) => Queued::Notification,
        (Queued::SlashCommand, Queued::SlashCommand) => Queued::SlashCommand,
        _ => Queued::Message,
    }
}

/// `at` as a transcript line has it, whose milliseconds are whole.
fn as_stamped(at: Timestamp) -> Timestamp {
    Timestamp::from_millisecond(at.as_millisecond()).unwrap_or(at)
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

    pub(super) fn last(&self) -> Instant {
        self.since + Duration::from_millis(self.at.load(Ordering::Relaxed))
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

    const NOTE: &str = "<task-notification>\n<task-id>b</task-id>";

    fn hear(talk: &mut Talk, event: &str) -> Heard {
        said(talk, event, "do it")
    }

    fn said(talk: &mut Talk, event: &str, prompt: &str) -> Heard {
        // Lines have whole milliseconds, and a hook is never in the same one.
        std::thread::sleep(Duration::from_millis(2));
        let payload = json!({"prompt": prompt});
        let heard = talk.hear(&RunHookParams::new(HarnessId::ClaudeCode, event, payload));
        std::thread::sleep(Duration::from_millis(2));
        heard
    }

    fn line_at(at: Timestamp, step: QueueStep) -> QueueChange {
        let mut change = pb_harness::claude_code::transcript_queue(
            br#"{"type":"queue-operation","operation":"dequeue","timestamp":"2026-01-01T00:00:00Z"}"#
                .as_slice(),
        )[0];
        change.at = as_stamped(at);
        change.step = step;
        change
    }

    /// The transcript tells of each of `steps`, now.
    fn told(talk: &mut Talk, steps: &[QueueStep]) {
        let now = Timestamp::now();
        let lines: Vec<_> = steps.iter().map(|step| line_at(now, *step)).collect();
        talk.read(&lines, &[]);
    }

    /// A message sent during a turn, as the hook and then the transcript tell.
    fn sent_during(talk: &mut Talk) {
        hear(talk, "user-prompt-submit");
        told(talk, &[QUEUED]);
    }

    /// Settles `after` from now, with a terminal that last drew now.
    fn settle(talk: &mut Talk, after: Duration, escaped: Option<Instant>) {
        let now = Instant::now();
        talk.settle(now + after, now, escaped);
    }

    const QUEUED: QueueStep = QueueStep::Queued(Queued::Message);
    const COMMAND: QueueStep = QueueStep::Queued(Queued::SlashCommand);
    const TASK: QueueStep = QueueStep::Queued(Queued::Notification);
    const TAKEN_IN: QueueStep = QueueStep::TakenIn(Queued::Message);
    const LEFT: QueueStep = QueueStep::OwnTurn;

    fn interrupt(at: Timestamp) -> TranscriptInterrupt {
        let line = format!(
            "{}\n",
            json!({"type": "user", "timestamp": as_stamped(at).to_string(),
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

            assert_eq!(hear(&mut talk, end), Heard::Turn);

            assert!(!talk.under_way() && talk.answered(), "{end}");
        }
    }

    // The orders `claude` 2.1.357 was seen to tell things in.

    #[test]
    fn two_queued_messages_answered_together_are_one_turn() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        sent_during(&mut talk);
        sent_during(&mut talk);

        hear(&mut talk, "stop");
        assert!(talk.under_way() && !talk.answered());
        told(&mut talk, &[LEFT, LEFT]);
        assert!(talk.under_way() && !talk.answered());

        hear(&mut talk, "stop");
        assert!(!talk.under_way() && talk.answered());
    }

    #[test]
    fn queued_messages_the_turn_took_in_are_over_with_it() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        sent_during(&mut talk);
        sent_during(&mut talk);
        told(&mut talk, &[TAKEN_IN, TAKEN_IN]);

        hear(&mut talk, "stop");

        assert!(!talk.under_way());
    }

    #[test]
    fn an_esc_with_messages_queued_ends_its_turn_and_begins_theirs() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        sent_during(&mut talk);
        sent_during(&mut talk);
        let cut = Timestamp::now();
        let left = cut + SignedDuration::from_millis(6);

        // In the file the `dequeue`s stand before the interrupt.
        talk.read(
            &[line_at(left, LEFT), line_at(left, LEFT)],
            &[interrupt(cut)],
        );
        assert!(talk.under_way() && !talk.answered());

        hear(&mut talk, "stop");
        assert!(!talk.under_way() && !talk.interrupted());
    }

    #[test]
    fn an_interrupt_read_after_the_turn_that_followed_it_ends_nothing() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        sent_during(&mut talk);
        let cut = Timestamp::now();

        talk.read(&[line_at(cut + SignedDuration::from_millis(6), LEFT)], &[]);
        talk.read(&[], &[interrupt(cut)]);

        assert!(talk.under_way() && !talk.interrupted());
    }

    #[test]
    fn a_notifications_turn_after_a_queued_messages_is_nobodys() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        sent_during(&mut talk);
        told(&mut talk, &[TASK]);
        hear(&mut talk, "stop");
        told(&mut talk, &[LEFT]);
        assert!(!talk.answered());

        assert_eq!(hear(&mut talk, "stop"), Heard::Turn);
        assert!(talk.answered() && talk.under_way());
        told(&mut talk, &[LEFT]);
        said(&mut talk, "user-prompt-submit", NOTE);
        assert!(talk.answered() && talk.under_way());

        assert_eq!(hear(&mut talk, "stop"), Heard::Notification);
        assert!(!talk.under_way());
    }

    #[test]
    fn a_queued_slash_command_submits_as_its_turn_begins() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        told(&mut talk, &[COMMAND]);
        hear(&mut talk, "stop");
        assert!(talk.under_way() && !talk.answered());

        told(&mut talk, &[LEFT]);
        hear(&mut talk, "user-prompt-submit");
        settle(&mut talk, STILL * 2, None);
        assert!(talk.under_way() && !talk.answered());

        hear(&mut talk, "stop");
        assert!(!talk.under_way());
    }

    #[test]
    fn a_resumed_session_with_a_task_cut_off_is_in_one_turn() {
        let mut talk = Talk::launched(true);
        told(&mut talk, &[TASK]);
        told(&mut talk, &[LEFT]);
        std::thread::sleep(Duration::from_millis(2));
        told(&mut talk, &[QUEUED]);
        told(&mut talk, &[LEFT]);

        assert_eq!(hear(&mut talk, "user-prompt-submit"), Heard::Launch);
        settle(&mut talk, TOLD_WITHIN, None);
        assert!(talk.under_way() && !talk.answered());

        assert_eq!(hear(&mut talk, "stop"), Heard::Turn);
        assert!(!talk.under_way());
    }

    #[test]
    fn a_failure_heard_after_the_next_turn_began_is_the_earlier_ones() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        sent_during(&mut talk);
        told(&mut talk, &[LEFT]);

        assert_eq!(hear(&mut talk, "stop-failure"), Heard::Other);
        assert!(talk.under_way() && !talk.answered());

        assert_eq!(hear(&mut talk, "stop-failure"), Heard::Turn);
        assert!(!talk.under_way());
    }

    #[test]
    fn a_turn_that_began_before_the_earlier_failure_was_heard_goes_on() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        sent_during(&mut talk);
        let left = Timestamp::now();

        assert_eq!(hear(&mut talk, "stop-failure"), Heard::Turn);
        talk.read(&[line_at(left, LEFT)], &[]);
        assert!(talk.under_way() && !talk.answered());

        hear(&mut talk, "stop");
        assert!(!talk.under_way());
    }

    #[test]
    fn a_command_claude_ran_itself_is_over_once_the_terminal_is_still() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        told(&mut talk, &[COMMAND]);
        hear(&mut talk, "stop");
        told(&mut talk, &[LEFT]);

        settle(&mut talk, STILL / 2, None);
        assert!(talk.under_way());
        settle(&mut talk, STILL, None);

        assert!(!talk.under_way() && !talk.interrupted());
    }

    #[test]
    fn a_message_after_a_command_claude_ran_itself_has_its_own_turn() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        told(&mut talk, &[COMMAND]);
        sent_during(&mut talk);
        hear(&mut talk, "stop");
        told(&mut talk, &[LEFT, LEFT]);

        settle(&mut talk, STILL * 2, None);
        assert!(talk.under_way() && !talk.answered());

        hear(&mut talk, "stop");
        assert!(!talk.under_way());
    }

    // What an Esc does, and what only stillness tells.

    #[test]
    fn an_interrupted_turn_stays_so_until_another_answers_a_message() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        sent_during(&mut talk);
        hear(&mut talk, "stop");
        told(&mut talk, &[LEFT]);
        std::thread::sleep(Duration::from_millis(2));

        talk.read(&[], &[interrupt(Timestamp::now())]);
        assert!(!talk.under_way() && talk.interrupted());

        said(&mut talk, "user-prompt-submit", NOTE);
        assert_eq!(hear(&mut talk, "stop"), Heard::Notification);
        assert!(talk.interrupted());

        hear(&mut talk, "user-prompt-submit");
        hear(&mut talk, "stop");
        assert!(!talk.interrupted());
    }

    #[test]
    fn a_still_terminal_ends_only_a_turn_an_esc_was_sent_in() {
        let mut talk = Talk::default();
        let before = Instant::now();
        hear(&mut talk, "user-prompt-submit");

        settle(&mut talk, STILL * 2, None);
        settle(&mut talk, STILL * 2, Some(before));
        settle(&mut talk, STILL / 2, Some(Instant::now()));
        assert!(talk.under_way());

        settle(&mut talk, STILL, Some(Instant::now()));
        assert!(!talk.under_way() && talk.interrupted());
    }

    #[test]
    fn an_esc_into_a_terminal_that_was_still_gets_its_time() {
        let mut talk = Talk::default();
        let drawn = Instant::now();
        hear(&mut talk, "user-prompt-submit");
        let escaped = Instant::now() + STILL * 2;

        talk.settle(escaped, drawn, Some(escaped));
        assert!(talk.under_way());

        talk.settle(escaped + STILL, drawn, Some(escaped));
        assert!(!talk.under_way());
    }

    #[test]
    fn a_turn_that_asks_isnt_over_however_still_it_is() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        let escaped = Some(Instant::now());
        hear(&mut talk, "permission-request");

        settle(&mut talk, STILL * 2, escaped);
        assert!(talk.under_way());

        hear(&mut talk, "post-tool-use");
        settle(&mut talk, STILL * 2, escaped);
        assert!(!talk.under_way());
    }

    #[test]
    fn a_queued_message_waits_however_still_the_terminal_is() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        sent_during(&mut talk);
        hear(&mut talk, "stop");

        settle(&mut talk, STILL * 2, None);

        assert!(talk.under_way() && !talk.answered());
    }

    #[test]
    fn a_message_queued_after_an_esc_that_ended_nothing_is_part_of_the_turn() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        let escaped = Some(Instant::now());
        sent_during(&mut talk);
        settle(&mut talk, TOLD_WITHIN, escaped);

        hear(&mut talk, "stop");
        assert!(talk.under_way() && !talk.answered());

        told(&mut talk, &[LEFT]);
        hear(&mut talk, "stop");
        assert!(!talk.under_way());
    }

    #[test]
    fn a_message_sent_into_a_turn_wrongly_let_go_still_ends_with_its_own_stop() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        // The Esc closed a dialog, and nothing drew for a while.
        settle(&mut talk, STILL, Some(Instant::now()));
        assert!(!talk.under_way());
        sent_during(&mut talk);

        hear(&mut talk, "stop");
        assert!(talk.under_way() && !talk.answered());

        told(&mut talk, &[LEFT]);
        hear(&mut talk, "stop");
        assert!(talk.answered() && !talk.interrupted());
    }

    #[test]
    fn a_message_the_transcript_doesnt_tell_of_began_a_turn() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        let escaped = Some(Instant::now());
        hear(&mut talk, "user-prompt-submit");
        // The Esc was in the turn before it.
        settle(&mut talk, STILL * 2, escaped);
        assert!(talk.under_way());

        hear(&mut talk, "stop");
        assert!(!talk.under_way());
    }

    #[test]
    fn a_message_no_line_tells_of_may_get_a_turn_until_the_terminal_is_still() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        hear(&mut talk, "user-prompt-submit");
        settle(&mut talk, STILL * 2, None);
        hear(&mut talk, "stop");
        settle(&mut talk, STILL / 2, None);
        assert!(talk.under_way() && !talk.answered());

        settle(&mut talk, STILL, None);
        assert!(!talk.under_way() && talk.answered());
    }

    #[test]
    fn a_message_no_line_tells_of_is_over_at_its_own_stop() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        hear(&mut talk, "user-prompt-submit");
        hear(&mut talk, "stop");

        hear(&mut talk, "stop");

        assert!(!talk.under_way() && talk.answered());
    }

    #[test]
    fn a_message_sent_before_the_interrupt_was_read_keeps_its_turn() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        let cut = Timestamp::now();
        hear(&mut talk, "user-prompt-submit");
        talk.read(&[], &[interrupt(cut)]);

        settle(&mut talk, TOLD_WITHIN, None);
        assert!(talk.under_way() && !talk.answered());

        hear(&mut talk, "stop");
        assert!(!talk.under_way() && !talk.interrupted());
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
    fn a_line_read_after_its_turn_ended_begins_nothing() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        sent_during(&mut talk);
        hear(&mut talk, "stop");
        let left = Timestamp::now();
        hear(&mut talk, "stop");

        talk.read(&[line_at(left, LEFT)], &[]);

        assert!(!talk.under_way());
    }

    // Whose turn it is.

    #[test]
    fn a_notifications_turn_before_the_launchs_message_isnt_its() {
        let mut talk = Talk::launched(true);

        assert_eq!(
            said(&mut talk, "user-prompt-submit", NOTE),
            Heard::Notification
        );
        assert_eq!(hear(&mut talk, "permission-request"), Heard::Notification);
        assert_eq!(hear(&mut talk, "stop"), Heard::Notification);
        assert!(talk.launching());

        assert_eq!(hear(&mut talk, "user-prompt-submit"), Heard::Launch);
        assert_eq!(hear(&mut talk, "stop"), Heard::Turn);
    }

    #[test]
    fn a_message_a_notifications_turn_took_in_is_answered_by_it() {
        let mut talk = Talk::default();
        said(&mut talk, "user-prompt-submit", NOTE);
        sent_during(&mut talk);
        told(&mut talk, &[TAKEN_IN]);
        assert!(!talk.answered());

        assert_eq!(hear(&mut talk, "stop"), Heard::Turn);
        assert!(talk.answered());
    }

    #[test]
    fn a_session_that_ended_leaves_nothing_waiting() {
        let mut talk = Talk::default();
        hear(&mut talk, "user-prompt-submit");
        sent_during(&mut talk);

        hear(&mut talk, "session-end");

        assert!(!talk.under_way() && talk.answered());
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

    // Random orders of what `claude` tells (#450, qa).

    /// A `claude` that tells `talk` of its turns as 2.1.357 was seen to: what
    /// it writes waits in `file` until something reads it.
    struct Model {
        talk: Talk,
        /// What answers what: the turn under way.
        turn: Option<Queued>,
        queue: VecDeque<Queued>,
        file: Vec<Written>,
        interrupted: bool,
        parted: bool,
        seed: u64,
        did: Vec<&'static str>,
    }

    #[derive(Clone, Copy)]
    enum Written {
        Queue(QueueChange),
        Cut(TranscriptInterrupt),
    }

    impl Model {
        fn new(seed: u64) -> Self {
            Self {
                talk: Talk::default(),
                turn: None,
                queue: VecDeque::new(),
                file: Vec::new(),
                interrupted: false,
                parted: false,
                seed: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
                did: Vec::new(),
            }
        }

        fn pick(&mut self, of: u64) -> u64 {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 7;
            self.seed ^= self.seed << 17;
            (self.seed >> 11) % of
        }

        fn write(&mut self, step: QueueStep) {
            self.file
                .push(Written::Queue(line_at(Timestamp::now(), step)));
        }

        /// Reads the first `lines` that wait.
        fn read(&mut self, lines: usize) {
            let lines: Vec<_> = self.file.drain(..lines).collect();
            let (mut changes, mut cuts) = (Vec::new(), Vec::new());
            for line in lines {
                match line {
                    Written::Queue(change) => changes.push(change),
                    Written::Cut(cut) => cuts.push(cut),
                }
            }
            self.talk.read(&changes, &cuts);
        }

        /// A turn's hook, before which the daemon reads the transcript.
        fn hook(&mut self, event: &str, prompt: &str) -> Heard {
            self.read(self.file.len());
            said(&mut self.talk, event, prompt)
        }

        fn sends(&mut self) {
            self.did.push("sends");
            self.hook("user-prompt-submit", "do it");
            if self.turn.is_some() {
                self.queue.push_back(Queued::Message);
                self.write(QUEUED);
            } else {
                self.turn = Some(Queued::Message);
            }
        }

        fn queues(&mut self, what: Queued) {
            self.did.push(if what == Queued::Notification {
                "task"
            } else {
                "command"
            });
            self.queue.push_back(what);
            self.write(QueueStep::Queued(what));
            std::thread::sleep(Duration::from_millis(2));
            if self.turn.is_none() {
                self.goes_on();
            }
        }

        fn takes_in(&mut self) {
            self.did.push("takes in");
            while let Some(at) = self
                .queue
                .iter()
                .position(|one| *one != Queued::SlashCommand)
            {
                let what = self.queue.remove(at).unwrap_or(Queued::Message);
                self.write(QueueStep::TakenIn(what));
                if what == Queued::Message {
                    self.turn = Some(Queued::Message);
                }
            }
        }

        /// The turn is over: what waits begins the next.
        fn goes_on(&mut self) {
            self.turn = None;
            let Some(what) = self.queue.pop_front() else {
                return;
            };
            self.write(LEFT);
            while what != Queued::SlashCommand && self.queue.front() == Some(&what) {
                self.queue.pop_front();
                self.write(LEFT);
            }
            std::thread::sleep(Duration::from_millis(2));
            self.turn = Some(what);
        }

        /// What a turn that left the queue tells as it begins.
        fn begins(&mut self) {
            match self.turn {
                Some(Queued::Notification) => {
                    self.hook("user-prompt-submit", NOTE);
                }
                Some(Queued::SlashCommand) => {
                    self.hook("user-prompt-submit", "/tidy");
                    self.turn = Some(Queued::Message);
                }
                _ => {}
            }
        }

        fn stops(&mut self) {
            self.did.push("stops");
            let whose = self.turn;
            let heard = self.hook("stop", "");
            let own = whose != Some(Queued::Notification);
            assert_eq!(heard == Heard::Turn, own, "{:?}", self.did);
            if own {
                self.interrupted = false;
            }
            self.goes_on();
            self.begins();
        }

        fn fails(&mut self) {
            self.did.push("fails");
            if self.turn != Some(Queued::Notification) {
                self.interrupted = false;
            }
            let own = self.turn != Some(Queued::Notification);
            // The hook isn't waited for: the next turn has begun already.
            self.goes_on();
            let heard = self.hook("stop-failure", "");
            if own
                && !self
                    .turn
                    .iter()
                    .chain(&self.queue)
                    .any(|what| *what != Queued::Notification)
            {
                assert_eq!(heard, Heard::Turn, "{:?}", self.did);
            }
            self.begins();
        }

        fn is_cut_off(&mut self) {
            self.did.push("cut off");
            if self.turn != Some(Queued::Notification) {
                self.interrupted = true;
            }
            let cut = interrupt(Timestamp::now());
            std::thread::sleep(Duration::from_millis(2));
            // The `dequeue`s stand before it, and a read may part them.
            self.goes_on();
            if self.parted && self.pick(2) == 0 {
                self.read(self.file.len());
            }
            self.file.push(Written::Cut(cut));
            self.begins();
        }

        fn agrees(&mut self) {
            self.read(self.file.len());
            let own = |what: &Queued| *what != Queued::Notification;
            let busy = self.turn.is_some() || !self.queue.is_empty();
            let answered = !self.turn.iter().chain(&self.queue).any(own);
            let told = (self.talk.under_way(), self.talk.answered());
            assert_eq!(told, (busy, answered), "{:?} {:?}", self.did, self.talk);
            if answered {
                assert_eq!(self.talk.interrupted(), self.interrupted, "{:?}", self.did);
            }
        }
    }

    /// 60 random orders of 12 steps each. `fails` lets turns end with an API
    /// error; `parted` lets a read end between a `dequeue` and the interrupt.
    fn random_orders(fails: bool, parted: bool) {
        for seed in 1..=60 {
            let mut model = Model::new(seed);
            model.parted = parted;
            for _ in 0..12 {
                let on = model.turn.is_some();
                match model.pick(10) {
                    0..=2 => model.sends(),
                    3 => {
                        model.queues(Queued::Notification);
                        if !on {
                            model.begins();
                        }
                    }
                    4 if on => model.queues(Queued::SlashCommand),
                    5 if on => model.takes_in(),
                    6 if on && fails => model.fails(),
                    7 if on => model.is_cut_off(),
                    _ if on => model.stops(),
                    _ => {}
                }
                model.agrees();
            }
        }
    }

    #[test]
    fn qa_random_orders_leave_talk_agreeing_with_claude() {
        random_orders(false, false);
    }

    #[test]
    #[ignore = "qa: a late StopFailure is dropped or ends the next turn"]
    fn qa_random_orders_with_api_errors_leave_talk_agreeing_with_claude() {
        random_orders(true, false);
    }

    #[test]
    #[ignore = "qa: an interrupt read after the next dequeue is lost"]
    fn qa_random_orders_read_in_parts_leave_talk_agreeing_with_claude() {
        random_orders(false, true);
    }
}
