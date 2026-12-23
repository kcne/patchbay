//! A session run as a turn of the Conductor (D53): its message is typed once
//! the Conductor is idle, and the run ends when the turn does.
//!
//! What `claude` 2.1.357 does shapes this. A message sent during a turn fires
//! `UserPromptSubmit` at once and is answered in that turn or right after it,
//! so a `Stop` says nothing about whose turn ended: only a message typed into
//! an idle Conductor has a turn of its own. An Enter alone grants an open
//! permission dialog, so none is sent under a turn. And Esc or an API error
//! ends a turn with no `Stop`, but a `claude` at work, or asking, redraws its
//! terminal more than once a second, and an idle one doesn't.

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use pb_core::{SessionId, TerminalId};
use pb_harness::claude_code::Signal;
use pb_proto::RunHookResult;
use pb_pty::{ExitReport, TerminalHost};

use super::super::{ESC, HOOK_POLL, Tail, not_sent, signal_number, transcript_path, usage};
use super::{Conductor, Event, Open, UnderWay, note, told};
use crate::carry::{AgentDone, AgentSignal, ResultLine, ShellEnd, Turn};
use crate::stop::delay;

/// What Claude Code takes between a paste and the Enter that sends it.
const BEFORE_ENTER: Duration = Duration::from_millis(100);

/// How long a turn's terminal is still for the turn to be over.
const STILL: Duration = Duration::from_secs(3);

/// How long after an Enter that sent nothing, as while `claude` starts,
/// another is sent.
const ENTER_AGAIN: Duration = Duration::from_secs(2);

/// How long the Conductor gets to take a message: one that resumes a long
/// session is slow to start.
const TAKEN_WITHIN: Duration = Duration::from_secs(30);

/// How long after a `Stop` its status line, with the turn's cost, may come.
const COST_WITHIN: Duration = Duration::from_secs(1);

/// The turn the Conductor is in, a run's or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Talk {
    /// Its `UserPromptSubmit` came. The launch's message hasn't one yet.
    begun: bool,
    /// Another message came during it, which may get a turn of its own.
    queued: bool,
}

impl Talk {
    /// The turn of the launch's own message.
    pub(super) const LAUNCHED: Self = Self {
        begun: false,
        queued: false,
    };

    /// The turn under way once a message is submitted during `now`.
    pub(super) fn submitted(now: Option<Self>) -> Self {
        Self {
            begun: true,
            queued: now.is_some_and(|talk| talk.begun),
        }
    }

    /// The turn that may be under way after `now`'s `Stop`: the one of what was
    /// queued, which no hook announces.
    pub(super) fn stopped(now: Option<Self>) -> Option<Self> {
        now.filter(|talk| talk.queued).map(|_| Self {
            begun: true,
            queued: false,
        })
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

    fn still(&self) -> bool {
        let drawn = Duration::from_millis(self.at.load(Ordering::Relaxed));
        self.since.elapsed().saturating_sub(drawn) >= STILL
    }

    fn millis(&self) -> u64 {
        u64::try_from(self.since.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

impl Open {
    /// Whether it is in a turn. One whose terminal fell still is over.
    pub(super) fn busy(&mut self) -> bool {
        if self.talk.is_some_and(|talk| talk.begun) && self.drawn.still() {
            self.talk = None;
        }
        self.talk.is_some()
    }
}

/// How far the run's message is.
enum Message {
    /// It waits for the Conductor to be idle.
    Waits,
    /// It was typed at `at`; the last Enter was sent at `entered`.
    Typed { at: Instant, entered: Instant },
    /// Its turn began.
    Taken,
}

/// What a run's use is counted from: the session's own at its turn's start.
struct Start {
    session: SessionId,
    cost_usd: f64,
    /// The transcript the turn began on, and where it ended then.
    offset: u64,
    tail: Tail,
}

impl Conductor<'_> {
    /// One session run as a turn: types its message, unless the turn is under
    /// way, and hears the Conductor until the turn ends. The Conductor stays.
    pub(crate) fn turn(&mut self, turn: Turn, on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
        let end = self.run_turn(turn, on);
        AgentDone { end }
    }

    fn run_turn(&mut self, turn: Turn, on: &mut dyn FnMut(AgentSignal)) -> ShellEnd {
        let host = self.tools.host;
        let home = self.tools.home.clone();
        let Some(open) = &mut self.open else {
            return ShellEnd::NotStarted("the Conductor isn't open".to_string());
        };
        let transcript_of = |open: &Open| {
            open.transcript.clone().or_else(|| {
                Some(transcript_path(
                    home.as_ref()?,
                    &open.cwd,
                    open.session.as_str(),
                ))
            })
        };
        let start_of = |open: &Open| {
            let path = transcript_of(open);
            let offset = path
                .as_deref()
                .map_or(0, |path| fs::metadata(path).map_or(0, |meta| meta.len()));
            Start {
                session: open.session.clone(),
                cost_usd: open.cost_usd.unwrap_or_default(),
                offset,
                tail: Tail::from(path.as_deref(), offset),
            }
        };
        let taken_within = delay("PATCHBAY_TAKEN_WITHIN_MS", TAKEN_WITHIN);
        let mut start = start_of(open);
        on(AgentSignal::Spawned);
        on(AgentSignal::Stream(Signal::SessionStarted {
            session: open.session.clone(),
            version: open.version.clone(),
        }));
        let mut message = match open.under_way.take() {
            Some(UnderWay::Launched) => Message::Taken,
            Some(UnderWay::Typed(hook)) => {
                let _ = hook.send(Ok(RunHookResult::new(None)));
                Message::Taken
            }
            None => Message::Waits,
        };
        let mut reply = None;
        let mut stopped = false;
        let end = loop {
            if self.tools.ending.asked() {
                break ShellEnd::Stopped;
            }
            // What was queued during the turn may have been answered in it.
            if stopped && !open.busy() {
                break ShellEnd::Exit(0);
            }
            match open.next_event(HOOK_POLL) {
                Some(Event::Hook(call)) => {
                    note(open, &call.params);
                    let event = call.params.event.as_str();
                    match message {
                        Message::Taken => {
                            if event == "stop" {
                                stopped = true;
                                reply = call.params.payload["last_assistant_message"]
                                    .as_str()
                                    .map(str::to_string);
                            }
                            if matches!(event, "statusline" | "session-end" | "user-prompt-submit")
                            {
                                let _ = call.reply.send(Ok(RunHookResult::new(None)));
                            } else {
                                on(AgentSignal::Hook(call));
                            }
                        }
                        // An earlier turn's: the person is in it, and it is no run.
                        Message::Waits | Message::Typed { .. } => {
                            if event == "user-prompt-submit"
                                && matches!(message, Message::Typed { .. })
                            {
                                message = Message::Taken;
                            }
                            let _ = call.reply.send(Ok(RunHookResult::new(None)));
                        }
                    }
                }
                Some(Event::Exited(report)) => {
                    let end = exit_of(report.as_ref(), open.session_ended);
                    open.exit = Some(report);
                    break end;
                }
                None => match message {
                    Message::Waits if !open.busy() => {
                        start = start_of(open);
                        let text = open.told(&turn);
                        if let Err(error) = type_in(host, open.terminal, &text) {
                            break ShellEnd::Unread(format!(
                                "couldn't type into the Conductor: {error}"
                            ));
                        }
                        let now = Instant::now();
                        message = Message::Typed {
                            at: now,
                            entered: now,
                        };
                    }
                    Message::Typed { at, .. } if at.elapsed() >= taken_within => {
                        break ShellEnd::Unread(
                            "the Conductor didn't take the message; it may still be in its input \
                             box"
                            .to_string(),
                        );
                    }
                    Message::Typed { at, entered } if entered.elapsed() >= ENTER_AGAIN => {
                        // One that ended is heard of next.
                        let _ = host.write(&open.terminal, b"\r");
                        message = Message::Typed {
                            at,
                            entered: Instant::now(),
                        };
                    }
                    _ => {}
                },
            }
            if matches!(message, Message::Taken)
                && start.tail.due()
                && let Some(path) = transcript_of(open)
            {
                let mut interrupted = false;
                start.tail.read(&path, &mut |signal| {
                    interrupted |= matches!(signal, AgentSignal::TranscriptInterrupted(_));
                    on(signal);
                });
                if interrupted {
                    open.talk = None;
                }
            }
            on(AgentSignal::Tick);
            if turn.interrupt.take() {
                let sent = host.write(&open.terminal, &[ESC]);
                // The turn it ends sends no `Stop`.
                if sent.is_ok() {
                    open.talk = None;
                }
                on(AgentSignal::InterruptSent(sent.map_err(not_sent)));
            }
        };
        if end == ShellEnd::Exit(0) {
            open.hear_the_cost();
        }
        let path = transcript_of(open);
        if let Some(path) = &path {
            start.tail.read(path, on);
        }
        // A session moved to during the turn is the turn's own.
        let moved = open.session != start.session;
        let used = usage(path.as_deref(), if moved { 0 } else { start.offset }, on);
        let cost_usd = open.cost_usd.map(|total| {
            if moved || total < start.cost_usd {
                total
            } else {
                total - start.cost_usd
            }
        });
        on(AgentSignal::Result(ResultLine {
            duration_ms: None,
            cost_usd,
            turns: Some(used.turns),
            input_tokens: Some(used.input_tokens),
            output_tokens: Some(used.output_tokens),
            reply,
        }));
        end
    }
}

impl Open {
    /// What `turn` is told: its message, after the brief when the Conductor
    /// never got it.
    fn told(&mut self, turn: &Turn) -> String {
        let briefed = std::mem::replace(&mut self.briefed, true);
        told(briefed, &turn.brief, &turn.message)
    }

    /// Waits for the status line that follows a `Stop`: the session's cost with
    /// the turn in it. Where no status line ever told a cost, none will.
    fn hear_the_cost(&mut self) {
        let until = Instant::now() + COST_WITHIN;
        while self.cost_usd.is_some() && Instant::now() < until {
            match self.next_event(HOOK_POLL) {
                Some(Event::Hook(call)) if call.params.event == "statusline" => {
                    note(self, &call.params);
                    let _ = call.reply.send(Ok(RunHookResult::new(None)));
                    return;
                }
                // The next turn's, or the exit: heard after this run.
                Some(event) => {
                    self.kept = Some(event);
                    return;
                }
                None => {}
            }
        }
    }
}

/// Types `message` into `terminal` as a paste, then sends it with Enter.
fn type_in(
    host: &dyn TerminalHost,
    terminal: TerminalId,
    message: &str,
) -> Result<(), pb_pty::Error> {
    // An Esc in the message would end the paste early.
    let message = message.replace(char::from(ESC), "");
    host.write(&terminal, format!("\x1b[200~{message}\x1b[201~").as_bytes())?;
    thread::sleep(BEFORE_ENTER);
    host.write(&terminal, b"\r")
}

/// How a turn whose Conductor ended comes to an end: never a clean one, since
/// no `Stop` came.
fn exit_of(report: Option<&ExitReport>, session_ended: bool) -> ShellEnd {
    match report {
        Some(ExitReport::Code(code)) if *code != 0 => {
            ShellEnd::Exit(i32::try_from(*code).unwrap_or(i32::MAX))
        }
        Some(ExitReport::Signal(name)) => match signal_number(name) {
            Some(number) => ShellEnd::Signal(number),
            None => ShellEnd::Unread(format!("ended by signal {name}")),
        },
        _ if session_ended => {
            ShellEnd::Unread("the Conductor's session ended during the turn".to_string())
        }
        _ => ShellEnd::Unread("the Conductor exited during the turn".to_string()),
    }
}
