//! The turn an open Conductor is in, a run's or not, and when it is over.
//!
//! What `claude` 2.1.358 does shapes this. `UserPromptSubmit` begins a turn.
//! `Stop` doesn't end it: `claude` runs the repo's own `Stop` hooks beside
//! Patchbay's, for as long as they take, and one that blocks sends the agent
//! on. The transcript tells once all of them have run, and tells of an
//! interrupt, which can cut them off. An API error fires `StopFailure`.
//!
//! A message sent during a turn fires `UserPromptSubmit` at once and waits in
//! the transcript's queue: the turn takes it in, or it leaves the queue after
//! the turn's end, which begins the next one. All that leave it together share
//! that turn and its one end, so nothing here counts: what happened last
//! decides.
//!
//! What ended a turn can be told after the message that follows it left the
//! queue: `claude` writes that line, and doesn't wait for `StopFailure`. The
//! lines' times don't tell which came first. Their order does: what ended the
//! turn before stands above the line with which the next one begins.
//!
//! A `UserPromptSubmit` hook of the repo's can refuse a message, which then gets
//! no turn. The transcript tells, before Patchbay's hook is heard or after.
//!
//! Some things leave no trace. An Esc before any output ends a turn silently,
//! a slash command that `claude` runs itself never says that it is over, and a
//! message can leave the queue at an Esc and get no turn. There, and where the
//! transcript doesn't tell of a message sent during a turn, time still says so.
//! Nowhere else: a `claude` at work, or showing a dialog, can be still for as
//! long as it likes when the person asked it for less motion.

use super::typing::Typing;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use pb_core::TerminalId;
use pb_harness::claude_code::{QueueStep, Queued, TurnLine, TurnStep, is_notification};
use pb_proto::RunHookParams;

/// How long a terminal is still for what no hook or line tells to be over.
const STILL: Duration = Duration::from_secs(3);

/// How long the transcript may take to tell that a message sent during a turn
/// waits, or that one which left the queue at an interrupt begins its turn:
/// `claude` writes either line right after.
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
    /// When a message was refused, while it isn't known which.
    refusal: Option<Moment>,
    /// The last message was refused, so no turn answers it.
    refused: bool,
}

/// A moment, as the transcript stamps its lines and as Escs are timed.
#[derive(Debug, Clone, Copy)]
pub(super) struct Moment {
    at: Timestamp,
    since: Instant,
}

impl Moment {
    pub(super) fn now() -> Self {
        Self {
            at: Timestamp::now(),
            since: Instant::now(),
        }
    }

    /// The moment at which a transcript line read by now was written.
    fn of_line(self, at: Timestamp) -> Self {
        let ago = Duration::try_from(self.at.duration_since(at)).unwrap_or_default();
        Self {
            at,
            since: self.since.checked_sub(ago).unwrap_or(self.since),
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
    /// Its `Stop` came: it is over once all `Stop` hooks ran, unless one of
    /// them sends it on.
    stopping: bool,
    /// A `Stop` hook blocked: it goes on once all of them ran.
    blocked: bool,
    /// When an API error ended it, whose `StopFailure` is still to come.
    failed: Option<Timestamp>,
    /// How it left the queue, when that is what began it.
    left: Option<Left>,
}

/// How a turn began that left the queue.
#[derive(Debug)]
struct Left {
    /// What it left the queue as.
    what: Queued,
    /// The transcript has its beginning, so all it tells next is this turn's.
    begun: bool,
    /// Whose turn was before it, while the transcript doesn't tell how that
    /// one ended.
    before: Option<Queued>,
    /// Whose turn before it an API error ended, while no `StopFailure` told.
    failed_before: Option<Queued>,
    /// An interrupt ended the turn before it, and may have been its own end
    /// too.
    cut: Option<Moment>,
}

impl UnderWay {
    fn new(whose: Queued, began: Moment) -> Self {
        Self {
            began,
            whose,
            asking: false,
            stopping: false,
            blocked: false,
            failed: None,
            left: None,
        }
    }

    /// One that left the queue as `what`, right after the turn `before`.
    fn left(what: Queued, began: Moment, before: Option<&Self>) -> Self {
        let failed = before.is_some_and(|turn| turn.failed.is_some());
        let whose = before.map(|turn| turn.whose);
        Self {
            left: Some(Left {
                what,
                begun: false,
                before: whose.filter(|_| !failed),
                failed_before: whose.filter(|_| failed),
                cut: None,
            }),
            ..Self::new(what, began)
        }
    }

    /// Whether `next`, which left the queue as `what`, is answered in this
    /// turn: only what leaves it together is.
    fn shares(&self, next: Option<&Waiting>, what: Queued) -> bool {
        // What was sent during a turn leaves the queue only once that is over,
        // as does anything after a command.
        !self.stopping
            && self.failed.is_none()
            && next.is_none_or(|next| next.at <= self.began.at)
            && what != Queued::SlashCommand
            && self
                .left
                .as_ref()
                .is_none_or(|left| !left.begun && left.what == what)
    }

    /// Whether an end that the transcript tells of, at `at`, is an earlier
    /// turn's.
    fn is_after(&self, at: Timestamp) -> bool {
        match &self.left {
            Some(left) if !left.begun => true,
            _ => at <= self.began.at,
        }
    }

    /// It did something, so it began.
    fn acts(&mut self) {
        if let Some(left) = &mut self.left {
            left.cut = None;
        }
    }

    /// The transcript told how the turn before it ended.
    fn told_of_before(&mut self) -> Option<Queued> {
        self.left.as_mut().and_then(|left| left.before.take())
    }

    /// Whose failed turn before this one a `StopFailure` that comes now is of,
    /// if any.
    fn failure_before(&mut self) -> Option<Queued> {
        if self.failed.is_some() {
            return None;
        }
        let left = self.left.as_mut()?;
        // Its own would come after its beginning.
        left.failed_before
            .take()
            .or_else(|| left.before.take_if(|_| !left.begun))
    }

    /// The transcript has its beginning.
    fn begun(&mut self) {
        if let Some(left) = &mut self.left {
            left.begun = true;
            left.before = None;
            left.cut = None;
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

    /// Whether the last message was refused, and got no turn.
    pub(super) fn refused(&self) -> bool {
        self.refused
    }

    /// Whether a message still waits for its answer, or for the rest of it: not
    /// when its turn stopped, nor for a command that `claude` runs itself.
    pub(super) fn owes_an_answer(&self) -> bool {
        self.now
            .as_ref()
            .is_some_and(|turn| turn.whose == Queued::Message && !turn.stopping)
            || self
                .waiting
                .iter()
                .any(|waiting| waiting.what == Queued::Message)
            || !self.untold.is_empty()
    }

    /// A run begins with the message submitted last: how an earlier one ended
    /// is nothing to it.
    pub(super) fn run_begins(&mut self) {
        self.interrupted = false;
    }

    /// Takes what a hook tells `now`, after what the transcript told so far.
    pub(super) fn hear(&mut self, hook: &RunHookParams, now: Moment) -> Heard {
        match hook.event.as_str() {
            "user-prompt-submit"
                if hook.payload["prompt"].as_str().is_some_and(is_notification) =>
            {
                let refused = self.takes_refusal(now);
                match &mut self.now {
                    _ if refused => {
                        if self.is_notifications() {
                            self.end(now);
                        }
                    }
                    Some(turn) => turn.acts(),
                    None => self.begin(UnderWay::new(Queued::Notification, now)),
                }
                Heard::Notification
            }
            "user-prompt-submit" => self.submitted(now),
            "stop" => self.stops(now),
            "stop-failure" => self.fails(now),
            "permission-request" | "question" => {
                let notification = self.is_notifications();
                let turn = self
                    .now
                    .get_or_insert_with(|| UnderWay::new(Queued::Message, now));
                turn.acts();
                turn.asking = true;
                if notification {
                    return Heard::Notification;
                }
                turn.whose = Queued::Message;
                self.launching = false;
                Heard::Turn
            }
            "post-tool-use" | "post-tool-use-failure" => {
                if let Some(turn) = &mut self.now {
                    turn.asking = false;
                }
                Heard::Other
            }
            "session-end" => {
                self.end(now);
                self.waiting.clear();
                self.untold.clear();
                Heard::Other
            }
            _ => Heard::Other,
        }
    }

    /// A message was submitted: it begins a turn, or was sent during one.
    fn submitted(&mut self, now: Moment) -> Heard {
        let launch = std::mem::take(&mut self.launching);
        self.refused = false;
        let refused = self.takes_refusal(now);
        match &mut self.now {
            _ if refused => {
                let command = self
                    .now
                    .as_ref()
                    .is_some_and(|turn| turn.whose == Queued::SlashCommand);
                if command {
                    self.end(now);
                }
                self.refused = self.now.is_none();
            }
            None => self.begin(UnderWay::new(Queued::Message, now)),
            // In a resumed session it may have left the queue already.
            Some(turn) if launch && turn.whose == Queued::Message => {}
            // The command's own, which comes as its turn begins.
            Some(turn) if turn.whose == Queued::SlashCommand => {
                turn.acts();
                turn.whose = Queued::Message;
            }
            Some(_) => self.untold.push_back(now),
        }
        if launch {
            Heard::Launch
        } else {
            Heard::Message
        }
    }

    /// Whether the message submitted `now` is one the transcript told already
    /// that a hook refused.
    fn takes_refusal(&mut self, now: Moment) -> bool {
        self.refusal
            .take()
            .is_some_and(|at| now.since.saturating_duration_since(at.since) < STILL)
    }

    /// A message was refused at `at`: the last one sent during a turn, or one
    /// that `submitted` or `settle` finds.
    fn refuses(&mut self, at: Moment) {
        if self
            .untold
            .pop_back_if(|sent| at.at >= as_stamped(sent.at))
            .is_none()
        {
            self.refusal = Some(at);
        }
    }

    /// The turn under way stopped: its hooks may still send it on.
    fn stops(&mut self, now: Moment) -> Heard {
        let notification = self.is_notifications();
        if self.now.is_none() {
            // The turn of what the transcript never told of.
            self.untold.clear();
        }
        let turn = self
            .now
            .get_or_insert_with(|| UnderWay::new(Queued::Message, now));
        // `claude` waits for this hook, so no other turn's can come now.
        turn.begun();
        turn.stopping = true;
        turn.asking = false;
        turn.failed = None;
        if notification {
            return Heard::Notification;
        }
        self.launching = false;
        self.interrupted = false;
        Heard::Turn
    }

    /// An API error ended a turn: the one under way, or the one before it.
    fn fails(&mut self, now: Moment) -> Heard {
        if let Some(whose) = self.now.as_mut().and_then(UnderWay::failure_before) {
            if whose == Queued::Notification {
                return Heard::Other;
            }
            self.interrupted = false;
            // With a message still to answer, that one's turn decides.
            if !self.answered() {
                return Heard::Other;
            }
            self.launching = false;
            return Heard::Turn;
        }
        let notification = self.is_notifications();
        let mut ended = now;
        match &self.now {
            Some(turn) => {
                if let Some(at) = turn.failed {
                    ended = now.of_line(at);
                } else if self.untold.is_empty() {
                    // It failed at some time before now, and what waited may
                    // have left the queue since.
                    ended.at = turn.began.at;
                }
            }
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

    /// Whether the turn under way is a notification's alone.
    fn is_notifications(&self) -> bool {
        self.untold.is_empty()
            && self
                .now
                .as_ref()
                .is_some_and(|turn| turn.whose == Queued::Notification)
    }

    fn begin(&mut self, turn: UnderWay) {
        self.now = Some(turn);
    }

    fn end(&mut self, ended: Moment) {
        self.now = None;
        self.ended = Some(ended);
    }

    /// Takes what the transcript, read by `now`, tells, in its order.
    pub(super) fn read(&mut self, lines: &[TurnLine], now: Moment) {
        for line in lines {
            let written = now.of_line(line.at);
            if let TurnStep::Queue(step) = line.step {
                self.queue(step, written);
                continue;
            }
            if line.step == TurnStep::Refused {
                self.refuses(written);
                continue;
            }
            let Some(turn) = &mut self.now else {
                // A turn no hook told of, as a `!command`'s, whose `Stop` is
                // still to be heard.
                if line.step == TurnStep::Blocked
                    && self.ended.is_none_or(|ended| line.at > ended.at)
                {
                    let mut turn = UnderWay::new(Queued::Message, written);
                    turn.blocked = true;
                    self.begin(turn);
                }
                continue;
            };
            if line.step == TurnStep::Began {
                turn.begun();
            } else if turn.is_after(line.at) {
                self.tells_of_before(line.step, now, written);
            } else {
                self.tells(line.step, written);
            }
        }
    }

    /// What a line written at `at` tells of the turn under way.
    fn tells(&mut self, step: TurnStep, at: Moment) {
        let Some(turn) = &mut self.now else {
            return;
        };
        match step {
            TurnStep::Blocked => turn.blocked = true,
            TurnStep::StopsRan if !turn.blocked => self.end(at),
            TurnStep::StopsRan | TurnStep::GoesOn => {
                turn.blocked = false;
                turn.stopping = false;
            }
            TurnStep::Over => self.end(at),
            TurnStep::Failed => turn.failed = Some(at.at),
            TurnStep::Interrupted => {
                self.interrupted |= turn.whose != Queued::Notification;
                self.end(at);
            }
            _ => {}
        }
    }

    /// What a line written at `at`, and read by `now`, tells of the turn before
    /// the one under way.
    fn tells_of_before(&mut self, step: TurnStep, now: Moment, at: Moment) {
        let Some(turn) = &mut self.now else {
            return;
        };
        match step {
            TurnStep::StopsRan | TurnStep::Over => {
                turn.told_of_before();
            }
            TurnStep::Failed => {
                let whose = turn.told_of_before();
                if let Some(left) = turn.left.as_mut().filter(|_| whose.is_some()) {
                    left.failed_before = whose;
                }
            }
            TurnStep::Interrupted => match turn.told_of_before() {
                Some(whose) => {
                    self.interrupted |= whose != Queued::Notification;
                    if let Some(left) = &mut turn.left {
                        left.cut = Some(Moment {
                            at: at.at,
                            since: now.since,
                        });
                    }
                }
                // The one before was over already, so it is this one's.
                None if turn.left.as_ref().is_some_and(|left| !left.begun) => {
                    self.tells(step, at);
                }
                None => {}
            },
            _ => {}
        }
    }

    fn queue(&mut self, step: QueueStep, written: Moment) {
        let at = written.at;
        match step {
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
                if let Some(turn) = &mut self.now {
                    turn.whose = together(turn.whose, what);
                }
            }
            QueueStep::OwnTurn => {
                let next = self.waiting.pop_front();
                let what = next.as_ref().map_or(Queued::Message, |next| next.what);
                match &mut self.now {
                    Some(turn) if turn.shares(next.as_ref(), what) => {
                        turn.whose = together(turn.whose, what);
                    }
                    Some(turn) => *turn = UnderWay::left(what, written, Some(turn)),
                    None if self.ended.is_none_or(|ended| at >= as_stamped(ended.at)) => {
                        self.begin(UnderWay::left(what, written, None));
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
    pub(super) fn settle(&mut self, now: Moment, drawn: Instant, escaped: Option<Instant>) {
        let passed = |since: Instant| now.since.saturating_duration_since(since);
        let still_since = |at: Instant| passed(at.max(drawn)) >= STILL;
        // It left the queue at an interrupt, and never began.
        let never_began = self.now.as_ref().and_then(|turn| {
            let cut = turn.left.as_ref()?.cut?;
            (passed(cut.since) >= TOLD_WITHIN).then_some((cut, turn.whose))
        });
        if let Some((cut, whose)) = never_began {
            self.interrupted |= whose != Queued::Notification;
            self.end(cut);
        }
        // No other message came that it could be of.
        if let Some(at) = self.refusal
            && self.now.is_some()
            && passed(at.since) >= TOLD_WITHIN
        {
            self.refusal = None;
            // One that left the queue had passed the hooks when it was sent.
            if let Some(turn) = self.now.as_ref().filter(|turn| {
                !turn.stopping
                    && turn
                        .left
                        .as_ref()
                        .is_none_or(|left| left.what == Queued::SlashCommand)
            }) {
                self.refused = turn.whose != Queued::Notification;
                self.end(at);
            }
        }
        while let Some(sent) = self.untold.front().copied() {
            if passed(sent.since) < TOLD_WITHIN {
                return;
            }
            match (&mut self.now, self.ended) {
                // The Esc ended the turn, so it didn't wait: it began the next.
                (Some(turn), _) if escaped.is_some_and(|at| at > turn.began.since) => {
                    *turn = UnderWay::new(Queued::Message, sent);
                }
                // The transcript doesn't tell. The turn may still answer it.
                (Some(_), _) => return,
                // That turn may have been its own, or another follows.
                (None, Some(ended)) if ended.at >= sent.at => {
                    if !still_since(ended.since) {
                        return;
                    }
                }
                (None, _) => self.begin(UnderWay::new(Queued::Message, sent)),
            }
            self.untold.pop_front();
        }
        // Nothing else says that an Esc before any output ended the turn, or
        // that a command `claude` ran itself is over. Never while it asks, nor
        // while the `Stop` hooks run, where an Esc leaves its line.
        let Some(turn) = self
            .now
            .as_ref()
            .filter(|turn| !turn.asking && !turn.stopping)
        else {
            return;
        };
        let since = escaped
            .filter(|at| *at > turn.began.since)
            .or((turn.whose == Queued::SlashCommand).then_some(turn.began.since));
        if since.is_some_and(still_since) {
            self.interrupted |= turn.whose == Queued::Message;
            self.end(now);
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
pub(crate) struct Escapes {
    escapes: Arc<Mutex<HashMap<TerminalId, Instant>>>,
    /// What a person typed into each, by `terminal.input`.
    typing: Arc<Mutex<HashMap<TerminalId, Typing>>>,
}

impl Escapes {
    /// `bytes` were sent to `terminal`.
    pub(crate) fn sent(&self, terminal: TerminalId, bytes: &[u8]) {
        if interrupts(bytes) {
            self.map().insert(terminal, Instant::now());
        }
    }

    /// A client sent `bytes` to `terminal`.
    pub(crate) fn typed(&self, terminal: TerminalId, bytes: &[u8]) {
        let mut typing = lock(&self.typing);
        typing
            .entry(terminal)
            .or_default()
            .typed(bytes, Instant::now());
    }

    /// `terminal`'s harness took a prompt, heard of `at`.
    pub(super) fn prompted(&self, terminal: TerminalId, at: Instant) {
        if let Some(typing) = lock(&self.typing).get_mut(&terminal) {
            typing.prompted(at);
        }
    }

    /// Whether `terminal` holds something typed that no prompt has taken.
    pub(super) fn drafting(&self, terminal: TerminalId) -> bool {
        lock(&self.typing)
            .get(&terminal)
            .is_some_and(Typing::drafting)
    }

    /// Whether the person typed into `terminal` at `since` or after.
    pub(super) fn typed_since(&self, terminal: TerminalId, since: Instant) -> bool {
        lock(&self.typing)
            .get(&terminal)
            .is_some_and(|typing| typing.since(since))
    }

    pub(super) fn last(&self, terminal: TerminalId) -> Option<Instant> {
        self.map().get(&terminal).copied()
    }

    pub(super) fn forget(&self, terminal: TerminalId) {
        self.map().remove(&terminal);
        lock(&self.typing).remove(&terminal);
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<TerminalId, Instant>> {
        lock(&self.escapes)
    }
}

fn lock<T>(map: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    map.lock().unwrap_or_else(PoisonError::into_inner)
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
    use pb_core::HarnessId;
    use serde_json::json;

    const NOTE: &str = "<task-notification>\n<task-id>b</task-id>";

    const QUEUED: TurnStep = TurnStep::Queue(QueueStep::Queued(Queued::Message));
    const COMMAND: TurnStep = TurnStep::Queue(QueueStep::Queued(Queued::SlashCommand));
    const TASK: TurnStep = TurnStep::Queue(QueueStep::Queued(Queued::Notification));
    const TAKEN_IN: TurnStep = TurnStep::Queue(QueueStep::TakenIn(Queued::Message));
    const LEFT: TurnStep = TurnStep::Queue(QueueStep::OwnTurn);
    use TurnStep::{Began, Blocked, Failed, GoesOn, Interrupted, Over, Refused, StopsRan};

    const MS: Duration = Duration::from_millis(1);

    /// A `Talk` told things at the times of a clock that only `pass` moves.
    #[derive(Debug)]
    struct Told {
        talk: Talk,
        now: Moment,
    }

    impl Told {
        fn new() -> Self {
            Self::of(Talk::default())
        }

        fn of(talk: Talk) -> Self {
            let now = Moment {
                at: "2026-12-24T10:00:00Z".parse().expect("a timestamp"),
                since: Instant::now(),
            };
            Self { talk, now }
        }

        /// In the turn of a message.
        fn asked() -> Self {
            let mut told = Self::new();
            told.hear("user-prompt-submit");
            told
        }

        fn after(&self, time: Duration) -> Moment {
            Moment {
                at: self.now.at + time,
                since: self.now.since + time,
            }
        }

        fn pass(&mut self, time: Duration) {
            self.now = self.after(time);
        }

        fn hear(&mut self, event: &str) -> Heard {
            self.said(event, "do it")
        }

        fn said(&mut self, event: &str, prompt: &str) -> Heard {
            self.pass(2 * MS);
            let hook = RunHookParams::new(HarnessId::ClaudeCode, event, json!({"prompt": prompt}));
            let heard = self.talk.hear(&hook, self.now);
            self.pass(2 * MS);
            heard
        }

        /// A line written now.
        fn line(&self, step: TurnStep) -> TurnLine {
            self.line_at(self.now.at, step)
        }

        fn line_at(&self, at: Timestamp, step: TurnStep) -> TurnLine {
            let mut line = pb_harness::claude_code::transcript_turns(
                br#"{"type":"user","timestamp":"2026-01-01T00:00:00Z"}"#.as_slice(),
            )[0];
            line.at = as_stamped(at);
            line.step = step;
            line
        }

        fn read(&mut self, lines: &[TurnLine]) {
            self.talk.read(lines, self.now);
        }

        /// The transcript tells `steps`, all written now, in one read.
        fn told(&mut self, steps: &[TurnStep]) {
            let lines: Vec<_> = steps.iter().map(|step| self.line(*step)).collect();
            self.read(&lines);
            self.pass(MS);
        }

        /// The turn stops, and its hooks let it.
        fn stops(&mut self) -> Heard {
            let heard = self.hear("stop");
            self.told(&[StopsRan]);
            heard
        }

        /// A message sent during a turn, as the hook and then the transcript
        /// tell.
        fn sent_during(&mut self) {
            self.hear("user-prompt-submit");
            self.told(&[QUEUED]);
        }

        /// Settles `after` from now, with a terminal that last drew now.
        fn settle(&mut self, after: Duration, escaped: Option<Instant>) {
            let drawn = self.now.since;
            self.talk.settle(self.after(after), drawn, escaped);
        }

        /// A turn that answers a message is on, or one waits for its own.
        fn is_asked(&self) -> bool {
            assert!(self.talk.under_way() || self.talk.answered());
            !self.talk.answered()
        }

        fn is_idle(&self) -> bool {
            !self.talk.under_way()
        }
    }

    #[test]
    fn a_turn_ends_once_its_stop_hooks_ran_or_at_its_failure() {
        let mut told = Told::of(Talk::launched(true));
        assert_eq!(told.hear("user-prompt-submit"), Heard::Launch);
        assert!(told.is_asked() && !told.talk.launching());
        assert_eq!(told.hear("stop"), Heard::Turn);
        assert!(told.is_asked());
        told.told(&[StopsRan]);
        assert!(told.is_idle() && !told.talk.interrupted());

        told.hear("user-prompt-submit");
        assert_eq!(told.hear("stop-failure"), Heard::Turn);
        assert!(told.is_idle() && !told.talk.interrupted());
    }

    // What the repo's own `Stop` hooks make of a `Stop` (2.1.358).

    #[test]
    fn a_turn_whose_stop_a_hook_blocks_goes_on_however_often() {
        let mut told = Told::asked();
        for _ in 0..2 {
            assert_eq!(told.hear("stop"), Heard::Turn);
            told.told(&[Blocked]);
            assert!(told.is_asked());
            told.told(&[StopsRan]);
            assert!(told.talk.owes_an_answer());
        }

        told.stops();

        assert!(told.is_idle());
    }

    #[test]
    fn a_block_told_before_the_stop_is_heard_sends_the_turn_on_too() {
        let mut told = Told::asked();
        told.told(&[Blocked]);
        told.stops();
        assert!(told.is_asked());

        told.stops();
        assert!(told.is_idle());
    }

    #[test]
    fn a_turn_a_hook_gives_more_to_go_on_with_goes_on() {
        let mut told = Told::asked();
        told.hear("stop");
        told.told(&[GoesOn]);
        assert!(told.is_asked());

        told.stops();
        assert!(told.is_idle());
    }

    #[test]
    fn a_turn_claude_ends_though_a_hook_blocked_is_over() {
        let mut told = Told::asked();
        told.hear("stop");

        told.told(&[Blocked, StopsRan, Over]);

        assert!(told.is_idle());
    }

    #[test]
    fn a_turn_whose_stop_hooks_run_isnt_over_however_still_it_is() {
        let mut told = Told::asked();
        let escaped = Some(told.now.since);
        told.hear("stop");

        told.settle(Duration::from_secs(900), escaped);

        assert!(told.is_asked());
    }

    #[test]
    fn an_esc_while_the_stop_hooks_run_interrupts_the_turn() {
        let mut told = Told::asked();
        told.hear("stop");

        told.told(&[Interrupted]);

        assert!(told.is_idle() && told.talk.interrupted());
    }

    #[test]
    fn a_message_sent_while_the_stop_hooks_run_gets_its_turn_after_them() {
        // Whether the line that they ran is read before the `dequeue` or after.
        for lines in [[StopsRan, LEFT, Began], [LEFT, StopsRan, Began]] {
            let mut told = Told::asked();
            told.hear("stop");
            told.sent_during();
            assert!(told.is_asked());

            for line in lines {
                told.told(&[line]);
            }
            assert!(told.is_asked());

            told.stops();
            assert!(told.is_idle() && !told.talk.interrupted());
        }
    }

    #[test]
    fn a_message_sent_as_the_stop_hooks_ended_has_its_own_turn() {
        let mut told = Told::asked();
        told.hear("stop");
        let ran = told.line(StopsRan);
        told.pass(MS);
        // It was idle by then, so nothing waits in the queue.
        told.hear("user-prompt-submit");
        told.read(&[ran]);
        told.settle(TOLD_WITHIN, None);
        assert!(told.is_asked());

        told.stops();
        assert!(told.is_idle());
    }

    #[test]
    fn a_stop_with_no_turn_known_is_over_once_its_hooks_ran() {
        // As after a `!command`, which submits nothing.
        let mut told = Told::new();
        told.hear("stop");
        told.told(&[Blocked, StopsRan]);
        assert!(told.talk.under_way());

        told.stops();
        assert!(told.is_idle());
    }

    #[test]
    fn a_block_told_before_a_stop_with_no_turn_known_sends_it_on() {
        let mut told = Told::asked();
        told.stops();
        told.told(&[Blocked]);
        told.stops();
        assert!(told.is_asked());

        told.stops();
        assert!(told.is_idle());
    }

    // What the repo's own `UserPromptSubmit` hooks refuse (2.1.358).

    #[test]
    fn a_refused_message_has_no_turn_whichever_is_told_first() {
        let mut told = Told::asked();
        told.told(&[Refused]);
        told.settle(TOLD_WITHIN, None);
        assert!(told.is_idle() && told.talk.refused());

        told.told(&[Refused]);
        told.pass(TOLD_WITHIN * 2);
        assert_eq!(told.hear("user-prompt-submit"), Heard::Message);
        assert!(told.is_idle() && told.talk.refused());

        told.hear("user-prompt-submit");
        told.settle(TOLD_WITHIN * 2, None);
        assert!(told.is_asked() && !told.talk.refused());
    }

    #[test]
    fn a_message_refused_during_a_turn_leaves_the_turn_on() {
        for refused_first in [true, false] {
            let mut told = Told::asked();
            if refused_first {
                told.told(&[Refused]);
            }
            told.hear("user-prompt-submit");
            if !refused_first {
                told.told(&[Refused]);
            }
            told.settle(TOLD_WITHIN * 2, None);
            assert!(told.is_asked(), "{refused_first}");

            told.stops();
            assert!(told.is_idle() && !told.talk.refused(), "{refused_first}");
        }
    }

    #[test]
    fn a_refused_queued_command_has_no_turn_whichever_is_told_first() {
        for refused_first in [true, false] {
            let mut told = Told::asked();
            told.told(&[COMMAND]);
            told.stops();
            told.told(&[LEFT]);
            if refused_first {
                told.told(&[Refused]);
            }
            told.said("user-prompt-submit", "/tidy");
            if !refused_first {
                told.told(&[Refused]);
            }
            told.settle(TOLD_WITHIN, None);

            assert!(told.is_idle(), "{refused_first}");
        }
    }

    #[test]
    fn a_refusal_nobody_was_heard_of_for_is_soon_nobodys() {
        let mut told = Told::new();
        told.told(&[Refused]);
        told.pass(STILL);

        told.hear("user-prompt-submit");
        told.settle(TOLD_WITHIN * 2, None);

        assert!(told.is_asked());
    }

    #[test]
    fn only_a_message_owes_an_answer() {
        let mut told = Told::asked();
        assert!(told.talk.owes_an_answer());
        told.hear("stop");
        assert!(!told.talk.owes_an_answer());

        // Queued while the `Stop` hooks run, as `/clear`.
        told.told(&[COMMAND, StopsRan, LEFT]);
        assert!(told.is_asked() && !told.talk.owes_an_answer());

        told.sent_during();
        assert!(told.talk.owes_an_answer());
    }

    // The orders `claude` was seen to tell things in.

    #[test]
    fn two_queued_messages_answered_together_are_one_turn() {
        let mut told = Told::asked();
        told.sent_during();
        told.sent_during();

        told.stops();
        assert!(told.is_asked());
        told.told(&[LEFT, LEFT]);
        assert!(told.is_asked());

        told.stops();
        assert!(told.is_idle());
    }

    #[test]
    fn queued_messages_the_turn_took_in_are_over_with_it() {
        let mut told = Told::asked();
        told.sent_during();
        told.sent_during();
        told.told(&[TAKEN_IN, TAKEN_IN]);

        told.stops();

        assert!(told.is_idle());
    }

    /// A queued message's turn after an interrupt, whose line is stamped `cut`
    /// milliseconds after the `dequeue` that stands before it.
    fn interrupted_before_a_queued_messages_turn(cut: i64, in_one_read: bool) {
        let mut told = Told::asked();
        told.sent_during();
        told.pass(100 * MS);
        let at = told.now.at + jiff::SignedDuration::from_millis(cut);
        let lines = [told.line(LEFT), told.line_at(at, Interrupted)];
        told.pass(100 * MS);
        if in_one_read {
            told.read(&lines);
        } else {
            told.read(&lines[..1]);
            told.read(&lines[1..]);
        }
        assert!(told.is_asked() && told.talk.interrupted(), "{cut}");
        told.told(&[Began]);
        told.settle(TOLD_WITHIN * 2, None);
        assert!(told.is_asked(), "{cut}");

        told.stops();
        assert!(told.is_idle() && !told.talk.interrupted(), "{cut}");
    }

    #[test]
    fn an_esc_with_a_message_queued_ends_its_turn_and_begins_the_messages() {
        // 2.1.349 and 2.1.353 stamped them in either order.
        for cut in [-20, 0, 14] {
            interrupted_before_a_queued_messages_turn(cut, true);
            interrupted_before_a_queued_messages_turn(cut, false);
        }
    }

    #[test]
    fn a_message_that_left_the_queue_at_an_esc_and_got_no_turn_is_over() {
        // 2.1.352, with the `Stop` hooks running: 84 ms apart.
        let mut told = Told::asked();
        told.hear("stop");
        told.sent_during();
        told.told(&[LEFT]);
        told.pass(84 * MS);
        told.told(&[Interrupted]);
        told.settle(TOLD_WITHIN / 2, None);
        assert!(told.is_asked());

        told.settle(TOLD_WITHIN, None);

        assert!(told.is_idle() && told.talk.interrupted());
    }

    #[test]
    fn a_message_sent_right_after_an_esc_that_dropped_another_has_its_turn() {
        let mut told = Told::asked();
        told.sent_during();
        told.told(&[LEFT, Interrupted]);
        told.pass(TOLD_WITHIN / 2);
        told.hear("user-prompt-submit");
        told.settle(TOLD_WITHIN, None);
        assert!(told.is_asked());

        told.stops();
        assert!(told.is_idle() && !told.talk.interrupted());
    }

    #[test]
    fn a_notifications_turn_after_a_queued_messages_is_nobodys() {
        let mut told = Told::asked();
        told.sent_during();
        told.told(&[TASK]);
        told.stops();
        told.told(&[LEFT]);
        assert!(told.is_asked());

        assert_eq!(told.stops(), Heard::Turn);
        assert!(!told.is_asked() && told.talk.under_way());
        told.told(&[LEFT]);
        told.said("user-prompt-submit", NOTE);
        assert!(!told.is_asked() && told.talk.under_way());

        assert_eq!(told.stops(), Heard::Notification);
        assert!(told.is_idle());
    }

    #[test]
    fn a_queued_slash_command_submits_as_its_turn_begins() {
        let mut told = Told::asked();
        told.told(&[COMMAND]);
        told.stops();
        assert!(told.is_asked());

        told.told(&[LEFT]);
        told.hear("user-prompt-submit");
        told.settle(STILL * 2, None);
        assert!(told.is_asked());

        told.stops();
        assert!(told.is_idle());
    }

    #[test]
    fn a_resumed_session_with_a_task_cut_off_is_in_one_turn() {
        let mut told = Told::of(Talk::launched(true));
        told.told(&[TASK]);
        told.told(&[LEFT]);
        told.told(&[QUEUED]);
        told.told(&[LEFT]);

        assert_eq!(told.hear("user-prompt-submit"), Heard::Launch);
        told.settle(TOLD_WITHIN, None);
        assert!(told.is_asked());

        assert_eq!(told.stops(), Heard::Turn);
        assert!(told.is_idle());
    }

    #[test]
    fn a_command_claude_ran_itself_is_over_once_the_terminal_is_still() {
        let mut told = Told::asked();
        told.told(&[COMMAND]);
        told.stops();
        told.told(&[LEFT]);

        told.settle(STILL / 2, None);
        assert!(told.talk.under_way());
        told.settle(STILL, None);

        assert!(told.is_idle() && !told.talk.interrupted());
    }

    #[test]
    fn a_message_after_a_command_claude_ran_itself_has_its_own_turn() {
        let mut told = Told::asked();
        told.told(&[COMMAND]);
        told.sent_during();
        told.stops();
        told.told(&[LEFT, LEFT]);

        told.settle(STILL * 2, None);
        assert!(told.is_asked());

        told.stops();
        assert!(told.is_idle());
    }

    // Whose `StopFailure` it is: `claude` doesn't wait for it.

    #[test]
    fn a_failure_heard_after_the_next_turn_began_is_the_earlier_ones() {
        // However much of the transcript was read by then.
        for lines in [&[LEFT][..], &[LEFT, Failed], &[LEFT, Failed, Began]] {
            let mut told = Told::asked();
            told.sent_during();
            told.told(lines);
            // A slow hook: no time limit decides.
            told.pass(TOLD_WITHIN * 5);

            assert_eq!(told.hear("stop-failure"), Heard::Other, "{lines:?}");
            assert!(told.is_asked());
            if !lines.contains(&Failed) {
                told.told(&[Failed, Began]);
            }

            told.told(&[Failed]);
            assert_eq!(told.hear("stop-failure"), Heard::Turn, "{lines:?}");
            assert!(told.is_idle());
        }
    }

    #[test]
    fn a_failure_soon_after_an_earlier_turn_that_didnt_fail_is_the_turns_own() {
        let mut told = Told::asked();
        told.sent_during();
        told.stops();
        told.told(&[LEFT, Began, Failed]);

        assert_eq!(told.hear("stop-failure"), Heard::Turn);

        assert!(told.is_idle());
    }

    #[test]
    fn a_messages_failure_heard_in_a_notifications_turn_is_the_messages() {
        let mut told = Told::asked();
        told.told(&[TASK]);
        told.told(&[Failed]);
        told.told(&[LEFT]);

        assert_eq!(told.hear("stop-failure"), Heard::Turn);
        assert!(!told.is_asked() && told.talk.under_way());

        assert_eq!(told.stops(), Heard::Notification);
        assert!(told.is_idle());
    }

    #[test]
    fn a_failed_commands_turn_isnt_shared_by_the_message_behind_it() {
        let mut told = Told::asked();
        told.told(&[COMMAND]);
        told.sent_during();
        told.stops();
        told.told(&[LEFT]);
        told.said("user-prompt-submit", "/tidy");
        told.told(&[LEFT]);

        assert_eq!(told.hear("stop-failure"), Heard::Other);
        assert!(told.is_asked());

        told.stops();
        assert!(told.is_idle());
    }

    #[test]
    fn a_turn_that_began_before_the_earlier_failure_was_heard_goes_on() {
        let mut told = Told::asked();
        told.sent_during();
        let lines = [told.line(LEFT), told.line(Failed), told.line(Began)];

        assert_eq!(told.hear("stop-failure"), Heard::Turn);
        told.read(&lines);
        assert!(told.is_asked());

        told.stops();
        assert!(told.is_idle());
    }

    // What an Esc does, and what only stillness tells.

    #[test]
    fn an_interrupted_turn_stays_so_until_another_answers_a_message() {
        let mut told = Told::asked();
        told.sent_during();
        told.stops();
        told.told(&[LEFT, Began]);

        told.told(&[Interrupted]);
        assert!(told.is_idle() && told.talk.interrupted());

        told.said("user-prompt-submit", NOTE);
        assert_eq!(told.stops(), Heard::Notification);
        assert!(told.talk.interrupted());

        told.hear("user-prompt-submit");
        told.stops();
        assert!(!told.talk.interrupted());
    }

    #[test]
    fn an_interrupt_after_a_turn_known_to_be_over_is_the_next_ones() {
        let mut told = Told::asked();
        told.sent_during();
        told.stops();
        told.told(&[LEFT]);

        told.told(&[Interrupted]);

        assert!(told.is_idle() && told.talk.interrupted());
    }

    #[test]
    fn a_still_terminal_ends_only_a_turn_an_esc_was_sent_in() {
        let mut told = Told::new();
        let before = told.now.since;
        told.hear("user-prompt-submit");

        told.settle(STILL * 2, None);
        told.settle(STILL * 2, Some(before));
        let escaped = Some(told.now.since);
        told.settle(STILL / 2, escaped);
        assert!(told.talk.under_way());

        told.settle(STILL, escaped);
        assert!(told.is_idle() && told.talk.interrupted());
    }

    #[test]
    fn an_esc_into_a_terminal_that_was_still_gets_its_time() {
        let mut told = Told::new();
        let drawn = told.now.since;
        told.hear("user-prompt-submit");
        told.pass(STILL * 2);
        let escaped = Some(told.now.since);

        told.talk.settle(told.now, drawn, escaped);
        assert!(told.talk.under_way());

        told.talk.settle(told.after(STILL), drawn, escaped);
        assert!(told.is_idle());
    }

    #[test]
    fn a_turn_that_asks_isnt_over_however_still_it_is() {
        let mut told = Told::asked();
        let escaped = Some(told.now.since);
        told.hear("permission-request");

        told.settle(STILL * 2, escaped);
        assert!(told.talk.under_way());

        told.hear("post-tool-use");
        told.settle(STILL * 2, escaped);
        assert!(told.is_idle());
    }

    #[test]
    fn a_queued_message_waits_however_still_the_terminal_is() {
        let mut told = Told::asked();
        told.sent_during();
        told.stops();

        told.settle(STILL * 2, None);

        assert!(told.is_asked());
    }

    #[test]
    fn a_message_queued_after_an_esc_that_ended_nothing_is_part_of_the_turn() {
        let mut told = Told::asked();
        let escaped = Some(told.now.since);
        told.sent_during();
        told.settle(TOLD_WITHIN, escaped);

        told.stops();
        assert!(told.is_asked());

        told.told(&[LEFT]);
        told.stops();
        assert!(told.is_idle());
    }

    #[test]
    fn a_message_sent_into_a_turn_wrongly_let_go_still_ends_with_its_own_stop() {
        let mut told = Told::asked();
        // The Esc closed a dialog, and nothing drew for a while.
        told.settle(STILL, Some(told.now.since));
        assert!(told.is_idle());
        told.pass(STILL);
        told.sent_during();

        told.stops();
        assert!(told.is_asked());

        told.told(&[LEFT]);
        told.stops();
        assert!(told.talk.answered() && !told.talk.interrupted());
    }

    #[test]
    fn a_message_the_transcript_doesnt_tell_of_began_a_turn() {
        let mut told = Told::asked();
        let escaped = Some(told.now.since);
        told.hear("user-prompt-submit");
        // The Esc was in the turn before it.
        told.settle(STILL * 2, escaped);
        assert!(told.talk.under_way());

        told.stops();
        assert!(told.is_idle());
    }

    #[test]
    fn a_message_no_line_tells_of_may_get_a_turn_until_the_terminal_is_still() {
        let mut told = Told::asked();
        told.hear("user-prompt-submit");
        told.settle(STILL * 2, None);
        told.stops();
        told.settle(STILL / 2, None);
        assert!(told.is_asked());

        told.settle(STILL, None);
        assert!(told.is_idle());
    }

    #[test]
    fn a_message_no_line_tells_of_is_over_with_its_own_stop() {
        let mut told = Told::asked();
        told.hear("user-prompt-submit");
        told.stops();
        assert!(told.is_asked());

        told.stops();

        assert!(told.is_idle());
    }

    #[test]
    fn a_message_sent_before_the_interrupt_was_read_keeps_its_turn() {
        let mut told = Told::asked();
        let cut = told.line(Interrupted);
        told.hear("user-prompt-submit");
        told.read(&[cut]);

        told.settle(TOLD_WITHIN, None);
        assert!(told.is_asked());

        told.stops();
        assert!(told.is_idle() && !told.talk.interrupted());
    }

    #[test]
    fn an_earlier_turns_end_ends_nothing() {
        for step in [Interrupted, StopsRan, Over, Failed] {
            let mut told = Told::new();
            let old = told.line(step);
            told.pass(MS);
            told.hear("user-prompt-submit");

            told.read(&[old]);

            assert!(told.is_asked() && !told.talk.interrupted(), "{step:?}");
        }
    }

    #[test]
    fn a_line_read_after_its_turn_ended_begins_nothing() {
        let mut told = Told::asked();
        told.sent_during();
        told.stops();
        let left = told.line(LEFT);
        told.hear("stop-failure");

        told.read(&[left]);

        assert!(told.is_idle());
    }

    // Whose turn it is.

    #[test]
    fn a_notifications_turn_before_the_launchs_message_isnt_its() {
        let mut told = Told::of(Talk::launched(true));

        assert_eq!(told.said("user-prompt-submit", NOTE), Heard::Notification);
        assert_eq!(told.hear("permission-request"), Heard::Notification);
        assert_eq!(told.stops(), Heard::Notification);
        assert!(told.talk.launching());

        assert_eq!(told.hear("user-prompt-submit"), Heard::Launch);
        assert_eq!(told.stops(), Heard::Turn);
    }

    #[test]
    fn a_message_a_notifications_turn_took_in_is_answered_by_it() {
        let mut told = Told::new();
        told.said("user-prompt-submit", NOTE);
        told.sent_during();
        told.told(&[TAKEN_IN]);
        assert!(told.is_asked());

        assert_eq!(told.stops(), Heard::Turn);
        assert!(!told.is_asked());
    }

    #[test]
    fn a_session_that_ended_leaves_nothing_waiting() {
        let mut told = Told::asked();
        told.sent_during();

        told.hear("session-end");

        assert!(told.is_idle());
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

    /// A `claude` that tells `talk` of its turns as 2.1.358 was seen to: what
    /// it writes waits in `file` until something reads it. A turn's lines get
    /// there late, after the queue's, but in their order.
    struct Model {
        told: Told,
        /// What answers what: the turn under way.
        turn: Option<Queued>,
        queue: VecDeque<Queued>,
        /// A turn's lines on their way to the file.
        late: Vec<TurnLine>,
        file: Vec<TurnLine>,
        interrupted: bool,
        parted: bool,
        seed: u64,
        did: Vec<&'static str>,
    }

    impl Model {
        fn new(seed: u64) -> Self {
            Self {
                told: Told::new(),
                turn: None,
                queue: VecDeque::new(),
                late: Vec::new(),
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

        /// A line of the queue's, in the file at once.
        fn write(&mut self, step: TurnStep) {
            let line = self.told.line(step);
            self.file.push(line);
        }

        /// A line of the turn's.
        fn tell(&mut self, step: TurnStep) {
            let line = self.told.line(step);
            self.late.push(line);
            self.may_be_read();
        }

        /// The daemon may read what is in the file at any time.
        fn may_be_read(&mut self) {
            if self.parted && self.pick(2) == 0 {
                let there = self.late.len() as u64 + 1;
                let there = usize::try_from(self.pick(there)).unwrap_or(0);
                self.file.extend(self.late.drain(..there));
                let lines = std::mem::take(&mut self.file);
                self.told.read(&lines);
            }
        }

        /// The daemon reads all.
        fn read(&mut self) {
            self.file.append(&mut self.late);
            let lines = std::mem::take(&mut self.file);
            self.told.read(&lines);
        }

        /// A turn's hook, before which the daemon reads the transcript.
        fn hook(&mut self, event: &str, prompt: &str) -> Heard {
            self.read();
            self.told.said(event, prompt)
        }

        fn sends(&mut self) {
            self.did.push("sends");
            self.hook("user-prompt-submit", "do it");
            if self.turn.is_some() {
                self.queue.push_back(Queued::Message);
                self.write(QUEUED);
            } else {
                self.turn = Some(Queued::Message);
                self.tell(Began);
            }
        }

        fn queues(&mut self, what: Queued) {
            self.did.push(if what == Queued::Notification {
                "task"
            } else {
                "command"
            });
            self.queue.push_back(what);
            self.write(TurnStep::Queue(QueueStep::Queued(what)));
            self.told.pass(2 * MS);
            if self.turn.is_none() {
                self.goes_on();
                self.begins();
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
                self.write(TurnStep::Queue(QueueStep::TakenIn(what)));
                if what == Queued::Message {
                    self.turn = Some(Queued::Message);
                }
            }
        }

        /// The turn is over: what waits leaves the queue for the next.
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
            self.told.pass(2 * MS);
            self.turn = Some(what);
            self.may_be_read();
        }

        /// What a turn that left the queue tells as it begins.
        fn begins(&mut self) {
            if self.turn.is_some() {
                self.tell(Began);
            }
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

        /// The turn stops, and a `Stop` hook sends it on up to twice.
        fn stops(&mut self) {
            let own = self.turn != Some(Queued::Notification);
            for _ in 0..self.pick(3) {
                self.did.push("is sent on");
                self.hook("stop", "");
                if own {
                    self.interrupted = false;
                }
                if self.pick(3) == 0 {
                    self.tell(GoesOn);
                } else {
                    self.tell(Blocked);
                    self.tell(StopsRan);
                }
                self.agrees();
            }
            self.did.push("stops");
            let heard = self.hook("stop", "");
            assert_eq!(heard == Heard::Turn, own, "{:?}", self.did);
            if own {
                self.interrupted = false;
            }
            self.tell(StopsRan);
            if self.pick(4) > 0 {
                self.tell(Over);
            }
            self.told.pass(MS);
            self.goes_on();
            self.begins();
        }

        fn fails(&mut self) {
            self.did.push("fails");
            let own = self.turn != Some(Queued::Notification);
            if own {
                self.interrupted = false;
            }
            self.tell(Failed);
            self.told.pass(50 * MS);
            // The hook isn't waited for: the next turn has begun already.
            self.goes_on();
            let last = !self
                .turn
                .iter()
                .chain(&self.queue)
                .any(|what| *what != Queued::Notification);
            let begun = self.pick(2) == 0;
            if begun && self.turn.is_some() {
                self.tell(Began);
            }
            self.may_be_read();
            let heard = self.told.said("stop-failure", "");
            if own && last {
                assert_eq!(heard, Heard::Turn, "{:?}", self.did);
            }
            if begun && self.turn.is_some() {
                self.told.pass(MS);
            }
            self.begins();
        }

        /// An Esc, before or while the `Stop` hooks run.
        fn is_cut_off(&mut self) {
            if self.pick(3) == 0 {
                self.did.push("stops, still");
                self.hook("stop", "");
            }
            self.did.push("cut off");
            if self.turn != Some(Queued::Notification) {
                self.interrupted = true;
            }
            // The `dequeue`s stand before it, with an earlier time or a later.
            let mut cut = self.told.line(Interrupted);
            self.told.pass(2 * MS);
            self.goes_on();
            if self.pick(2) == 0 {
                cut.at = as_stamped(self.told.now.at) + 14 * MS;
            }
            self.told.pass(20 * MS);
            self.late.push(cut);
            self.may_be_read();
            // What left the queue may get no turn.
            if self.turn.is_some() && self.queue.is_empty() && self.pick(3) == 0 {
                self.did.push("and what waited");
                self.interrupted |= self.turn != Some(Queued::Notification);
                self.turn = None;
                self.read();
                self.told.pass(TOLD_WITHIN);
                self.told.settle(Duration::ZERO, None);
            }
            self.begins();
        }

        fn agrees(&mut self) {
            self.read();
            let own = |what: &Queued| *what != Queued::Notification;
            let busy = self.turn.is_some() || !self.queue.is_empty();
            let answered = !self.turn.iter().chain(&self.queue).any(own);
            let talk = &self.told.talk;
            let told = (talk.under_way(), talk.answered());
            assert_eq!(told, (busy, answered), "{:?} {talk:?}", self.did);
            if answered {
                assert_eq!(talk.interrupted(), self.interrupted, "{:?}", self.did);
            }
        }
    }

    /// Random orders of 12 steps each. `fails` lets turns end with an API
    /// error; `parted` lets the daemon read the transcript at any line.
    fn random_orders(fails: bool, parted: bool) {
        for seed in 1..=2000 {
            let mut model = Model::new(seed);
            model.parted = parted;
            for _ in 0..12 {
                let on = model.turn.is_some();
                match model.pick(10) {
                    0..=2 => model.sends(),
                    3 => model.queues(Queued::Notification),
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
    fn qa_random_orders_with_api_errors_leave_talk_agreeing_with_claude() {
        random_orders(true, false);
    }

    #[test]
    fn qa_random_orders_read_in_parts_leave_talk_agreeing_with_claude() {
        random_orders(false, true);
        random_orders(true, true);
    }
}
