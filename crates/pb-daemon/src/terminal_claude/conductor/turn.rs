//! A session run as a turn of the Conductor (D53): its message is typed once
//! the Conductor is idle, the run starts as its turn begins, and it ends when
//! the turn does.
//!
//! A message is typed only into an idle Conductor: one sent during a turn may
//! be answered in it, and an Enter alone grants an open permission dialog.
//! Until its turn begins the run waits, as pending as before, so a message
//! that a pause, an exit or a login screen keeps from being taken isn't lost.

use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use pb_core::TerminalId;
use pb_harness::claude_code::Signal;
use pb_proto::RunHookResult;
use pb_pty::{ExitReport, TerminalHost};

use super::super::{ESC, HOOK_POLL, not_sent, signal_number, usage};
use super::talk::Heard;
use super::{Conductor, Event, Open, UNREACHED, UnderWay, Used, note, tell_stuck, told};
use crate::carry::{AgentDone, AgentSignal, NotSent, ResultLine, ShellEnd, Turn};

/// What Claude Code takes between a paste and the Enter that sends it.
const BEFORE_ENTER: Duration = Duration::from_millis(100);

/// How long after an Enter that sent nothing, as while `claude` starts,
/// another is sent.
pub(crate) const ENTER_AGAIN: Duration = Duration::from_secs(2);

/// How long after a turn's end its status line, with the turn's cost, may come.
const COST_WITHIN: Duration = Duration::from_secs(1);

/// How far the run's message is.
enum Message {
    /// It was the launch's argument.
    Launched,
    /// It waits for the Conductor to be idle.
    Waits,
    /// It was typed at `at`; the last Enter was sent at `entered`.
    Typed { at: Instant, entered: Instant },
    /// Its turn began: the run is live.
    Taken,
}

impl Message {
    /// Whether what a hook told begins the message's turn. A notification's
    /// turn is never the message's.
    fn begins(&self, heard: Heard) -> bool {
        match self {
            Self::Launched => matches!(heard, Heard::Launch | Heard::Turn),
            Self::Typed { .. } => heard == Heard::Message,
            Self::Waits | Self::Taken => false,
        }
    }
}

/// How the turn under way ends, once a hook told.
enum Ended {
    /// It stopped. Until [`Talk`](super::talk::Talk) says that it is over, a
    /// `Stop` hook of the repo's may send it on.
    Stop,
    /// An API error, as `claude` words it.
    Failure(String),
}

impl Conductor<'_> {
    /// One session run as a turn: types its message, unless the turn is under
    /// way, and hears the Conductor until the turn ends. The Conductor stays.
    /// None when the Conductor ended before the turn began: the run still
    /// waits, with its message.
    pub(crate) fn turn(
        &mut self,
        turn: Turn,
        on: &mut dyn FnMut(AgentSignal),
    ) -> Option<AgentDone> {
        self.run_turn(turn, on).map(|end| AgentDone { end })
    }

    fn run_turn(&mut self, turn: Turn, on: &mut dyn FnMut(AgentSignal)) -> Option<ShellEnd> {
        let host = self.tools.host;
        let Some(open) = &mut self.open else {
            return Some(ShellEnd::NotStarted("the Conductor isn't open".to_string()));
        };
        let mut start = open.counts();
        let mut message = match open.under_way.take() {
            Some(UnderWay::Launched) => {
                on(AgentSignal::Starting);
                Message::Launched
            }
            Some(UnderWay::Typed(hook)) => {
                on(AgentSignal::Starting);
                open.begins(on);
                let _ = hook.send(Ok(RunHookResult::new(None)));
                Message::Taken
            }
            None => Message::Waits,
        };
        let mut reply = None;
        let mut ended: Option<Ended> = None;
        let end = loop {
            let taken = matches!(message, Message::Taken);
            if self.tools.ending.asked() {
                break ShellEnd::Stopped;
            }
            // Reads the transcript too.
            let busy = open.busy();
            if taken {
                for line in open.interrupts.drain(..) {
                    if line.at >= start {
                        on(AgentSignal::TranscriptInterrupted(line));
                    }
                }
            }
            // The turn of its last message decides: an interrupted one leaves the
            // run live, for the next message.
            if open.talk.answered() && !open.talk.interrupted() {
                if taken && ended.is_none() && open.talk.refused() {
                    let why = open.refusal.take().unwrap_or_default();
                    break ShellEnd::Unread(format!(
                        "a UserPromptSubmit hook refused the message: {why}"
                    ));
                }
                match ended.take() {
                    Some(Ended::Stop) => break ShellEnd::Exit(0),
                    Some(Ended::Failure(why)) => {
                        break ShellEnd::Unread(format!("the turn failed: {why}"));
                    }
                    None => {}
                }
            }
            let event = open.next_event(HOOK_POLL);
            // Nothing else looks until the turn is over.
            tell_stuck(&self.tools, &mut self.reported, open.unreached());
            // What comes after the turn's end isn't the run's, though the
            // transcript told of that end only since the last look.
            if ended.is_some() && event.as_ref().is_some_and(Event::may_follow_the_end) {
                open.read_transcript();
                if open.talk.answered() && !open.talk.interrupted() {
                    open.kept = event;
                    continue;
                }
                // The turn went on after its `Stop`, or a message was next, and
                // is cut off now.
                if !event.as_ref().is_some_and(Event::submits) && open.talk.owes_an_answer() {
                    ended = None;
                }
            }
            match event {
                Some(Event::Hook(call)) => {
                    self.notes.heard(&call.params);
                    let heard = note(open, &call.params);
                    self.notes.keep_hold(open.woken.by_child());
                    if message.begins(heard) {
                        open.begins(on);
                        message = Message::Taken;
                    }
                    // Before it, an earlier turn's: the person is in it, and it
                    // is no run.
                    let own = matches!(message, Message::Taken);
                    // A turn `claude` started itself answers no message of the run's.
                    let answers = own && heard == Heard::Turn;
                    let text = &call.params.payload["last_assistant_message"];
                    match call.params.event.as_str() {
                        "stop" if answers => {
                            ended = Some(Ended::Stop);
                            reply = text.as_str().map(str::to_string);
                            on(AgentSignal::Hook(call));
                        }
                        "stop-failure" if answers => {
                            let why = text.as_str().unwrap_or("an API error");
                            ended = Some(Ended::Failure(why.to_string()));
                            let _ = call.reply.send(Ok(RunHookResult::new(None)));
                        }
                        "statusline" => {
                            // A resumed session's first says what it cost before.
                            if ended.is_none() {
                                open.used.cost_before = open.used.cost_before.or(open.cost_usd);
                            }
                            let _ = call.reply.send(Ok(RunHookResult::new(None)));
                        }
                        "session-end" | "user-prompt-submit" | "stop" | "stop-failure" => {
                            let _ = call.reply.send(Ok(RunHookResult::new(None)));
                        }
                        _ if own => on(AgentSignal::Hook(call)),
                        _ => {
                            let _ = call.reply.send(Ok(RunHookResult::new(None)));
                        }
                    }
                }
                Some(Event::Exited(report)) => {
                    let end = exit_of(report.as_ref(), open.session_ended);
                    open.exit = Some(report);
                    if !taken {
                        return None;
                    }
                    break end;
                }
                None => match message {
                    // An Enter could answer a login or trust screen.
                    Message::Launched | Message::Waits if open.unreached() => {
                        break ShellEnd::NotStarted(UNREACHED.to_string());
                    }
                    Message::Launched | Message::Waits if open.overdue() => {
                        break ShellEnd::NotStarted(
                            "the Conductor hasn't begun its first turn: look at its terminal, \
                             which may ask to log in or to trust the folder"
                                .to_string(),
                        );
                    }
                    // A note may be waking it: the message waits for that turn.
                    Message::Waits if !busy && !self.notes.waking(open.taken_within) => {
                        start = open.counts();
                        on(AgentSignal::Starting);
                        let text = open.told(&turn);
                        if let Err(error) = type_in(host, open.terminal, &text) {
                            break ShellEnd::NotStarted(format!(
                                "couldn't type into the Conductor: {error}"
                            ));
                        }
                        let now = Instant::now();
                        message = Message::Typed {
                            at: now,
                            entered: now,
                        };
                    }
                    // Under a turn `claude` started meanwhile it waits.
                    Message::Typed { entered, .. } if busy => {
                        message = Message::Typed {
                            at: Instant::now(),
                            entered,
                        };
                    }
                    Message::Typed { at, .. } if at.elapsed() >= open.taken_within => {
                        break ShellEnd::NotStarted(
                            "the Conductor didn't take the message: look at its terminal, where \
                             it may still be in the input box"
                                .to_string(),
                        );
                    }
                    // Never one that could answer a login or trust screen.
                    Message::Typed { at, entered }
                        if entered.elapsed() >= ENTER_AGAIN && !open.unreached() =>
                    {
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
            on(AgentSignal::Tick);
            if turn.interrupt.take() {
                // Before the run's own turn, it is the earlier one that ends.
                let sent = if matches!(message, Message::Taken) || open.talk.under_way() {
                    open.escapes.sent(open.terminal, &[ESC]);
                    host.write(&open.terminal, &[ESC]).map_err(not_sent)
                } else {
                    Err(NotSent::Ended)
                };
                on(AgentSignal::InterruptSent(sent));
            }
        };
        if !matches!(message, Message::Taken) {
            return Some(end);
        }
        if end == ShellEnd::Exit(0) {
            open.hear_the_cost();
        }
        open.read_transcript();
        for line in open.interrupts.drain(..) {
            if line.at >= start {
                on(AgentSignal::TranscriptInterrupted(line));
            }
        }
        let mut used = usage(open.transcript_path().as_deref(), open.used.offset, on);
        // One that got no message has no transcript.
        for (path, offset) in open.used.left.iter().filter(|(path, _)| path.exists()) {
            let left = usage(Some(path), *offset, on);
            used.turns += left.turns;
            used.input_tokens += left.input_tokens;
            used.output_tokens += left.output_tokens;
        }
        let cost_usd = open
            .used
            .cost_of(open.cost_usd)
            .map(|cost| cost + open.used.cost_left);
        on(AgentSignal::Result(ResultLine {
            duration_ms: None,
            cost_usd,
            turns: Some(used.turns),
            input_tokens: Some(used.input_tokens),
            output_tokens: Some(used.output_tokens),
            reply,
        }));
        Some(end)
    }
}

impl Event {
    /// Whether it is a message's `UserPromptSubmit`.
    fn submits(&self) -> bool {
        matches!(self, Self::Hook(call) if call.params.event == "user-prompt-submit")
    }

    /// Whether it can be the first thing after a turn's end.
    fn may_follow_the_end(&self) -> bool {
        match self {
            Self::Hook(call) => self.submits() || call.params.event == "session-end",
            Self::Exited(_) => true,
        }
    }
}

impl Open {
    /// Counts what a run uses from now on. Its start.
    fn counts(&mut self) -> Timestamp {
        self.used = Used {
            offset: self
                .transcript_path()
                .map_or(0, |path| fs::metadata(path).map_or(0, |meta| meta.len())),
            cost_before: self.cost_usd.or((!self.resumed).then_some(0.0)),
            ..Used::default()
        };
        Timestamp::now()
    }

    /// Tells `on` that the run's turn began.
    fn begins(&mut self, on: &mut dyn FnMut(AgentSignal)) {
        self.talk.run_begins();
        on(AgentSignal::Spawned);
        on(AgentSignal::Stream(Signal::SessionStarted {
            session: self.session.clone(),
            version: self.version.clone(),
        }));
    }

    /// What `turn` is told: its message, after the brief when the Conductor
    /// never got it.
    fn told(&mut self, turn: &Turn) -> String {
        let briefed = std::mem::replace(&mut self.briefed, true);
        told(briefed, &turn.brief, &turn.message)
    }

    /// Waits for the status line that follows a turn's end: the session's cost
    /// with the turn in it. Where no status line ever told a cost, none will.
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
pub(crate) fn type_in(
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::mpsc::{Sender, channel};

    use pb_core::{HarnessId, PatchId, SessionId};
    use pb_proto::RunHookParams;
    use pb_pty::TerminalSpec;
    use pb_pty::fake::{Call, FakeHost};
    use serde_json::json;
    use tempfile::TempDir;
    use tokio::sync::oneshot;
    use uuid::Uuid;

    use super::super::super::{START_SIZE, Tail};
    use super::super::talk::{Drawn, Escapes, Talk};
    use super::super::{ConductorTools, UNREACHED};
    use super::*;
    use crate::carry::InterruptAsked;
    use crate::hooks::{HookCall, Hooks, NoteWoken, RunToken, RunTokens};
    use crate::login_env::StepEnvironment;
    use crate::recording::Recordings;
    use crate::stop::Ending;

    struct NoTokens;

    impl RunTokens for NoTokens {
        fn issue(&self, _calls: Sender<HookCall>) -> RunToken {
            RunToken::new("token")
        }

        fn retire(&self, _token: &RunToken) {}
    }

    /// What a test's Conductor is made of.
    struct Scene {
        host: FakeHost,
        environment: StepEnvironment,
        runtime: tokio::runtime::Runtime,
        folder: TempDir,
        /// What `tools.stuck` was told.
        told: Rc<RefCell<Vec<Option<String>>>>,
    }

    impl Scene {
        fn new() -> Self {
            Self {
                host: FakeHost::new(),
                environment: StepEnvironment::new(&Ending::new()),
                runtime: tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("a runtime"),
                folder: tempfile::tempdir().expect("a folder"),
                told: Rc::default(),
            }
        }

        /// A Conductor reopened with no message `ago`, which ran no hook and
        /// gets `taken_within`; and what sends its events.
        fn reopened(
            &self,
            ago: Duration,
            taken_within: Duration,
        ) -> (Conductor<'_>, Sender<Event>) {
            let told = Rc::clone(&self.told);
            let terminal = TerminalId::from_uuid(Uuid::from_u128(1));
            let data = self.folder.path().to_path_buf();
            let mut conductor = Conductor::new(ConductorTools {
                patch: PatchId::from_uuid(Uuid::from_u128(2)),
                host: &self.host,
                handle: self.runtime.handle().clone(),
                environment: &self.environment,
                ending: Ending::new(),
                hooks: Hooks {
                    socket: data.join("socket"),
                    tokens: Box::new(NoTokens),
                },
                home: None,
                claude: "claude".into(),
                data: data.clone(),
                recordings: Recordings::new(&data),
                escapes: Escapes::default(),
                wake: Arc::new(|| {}),
                stuck: Box::new(move |error| told.borrow_mut().push(error)),
            });
            self.host
                .spawn(
                    terminal,
                    TerminalSpec {
                        program: "claude".to_string(),
                        args: Vec::new(),
                        workdir: data.clone(),
                        env: Vec::new(),
                        exact_env: true,
                        size: START_SIZE,
                    },
                )
                .expect("a terminal");
            let (sender, events) = channel();
            conductor.open = Some(Open {
                terminal,
                session: SessionId::new("session").expect("an id"),
                version: "2.1.358".to_string(),
                token: RunToken::new("token"),
                events,
                opened: Instant::now().checked_sub(ago).expect("an instant"),
                cwd: data,
                under_way: None,
                talk: Talk::launched(false),
                woken: NoteWoken::default(),
                wakes: Vec::new(),
                typed: None,
                scheduled: HashSet::new(),
                taken_within,
                drawn: Drawn::new(),
                escapes: Escapes::default(),
                briefed: true,
                heard: false,
                reached: false,
                kept: None,
                exit: None,
                session_ended: false,
                resumed: true,
                cost_usd: None,
                home: None,
                transcript: None,
                tail: Tail::from(None, 0),
                interrupts: Vec::new(),
                refusal: None,
                since: Timestamp::now(),
                used: Used::default(),
                waiter: None,
                wake_age: Duration::ZERO,
            });
            (conductor, sender)
        }

        /// How often the terminal was written to.
        fn writes(&self) -> usize {
            let calls = self.host.calls();
            calls
                .iter()
                .filter(|call| matches!(call, Call::Write { .. }))
                .count()
        }
    }

    fn docs() -> Turn {
        Turn {
            message: "docs".to_string(),
            brief: String::new(),
            interrupt: InterruptAsked::default(),
        }
    }

    fn hook(event: &str) -> Event {
        let (reply, _) = oneshot::channel();
        Event::Hook(HookCall {
            params: RunHookParams::new(HarnessId::ClaudeCode, event, json!({})),
            reply,
        })
    }

    #[test]
    fn a_hook_first_heard_in_a_turn_says_that_the_conductor_is_no_longer_stuck() {
        let scene = Scene::new();
        let (mut conductor, events) = scene.reopened(Duration::ZERO, Duration::ZERO);
        conductor.report();
        // Both arrive between the last look beside the turn and its first.
        events.send(hook("statusline")).expect("a hook");
        events.send(Event::Exited(None)).expect("an exit");

        let end = conductor.turn(docs(), &mut |_| {});

        assert!(end.is_none());
        assert_eq!(*scene.told.borrow(), [Some(UNREACHED.to_string()), None]);
    }

    #[test]
    fn an_enter_isnt_sent_again_once_a_screen_may_be_in_its_way() {
        let scene = Scene::new();
        // Its time is up before `ENTER_AGAIN`, and the message's after it.
        let (mut conductor, _events) =
            scene.reopened(Duration::from_millis(1500), Duration::from_secs(3));

        let end = conductor.turn(docs(), &mut |_| {});

        assert!(
            matches!(&end, Some(AgentDone { end: ShellEnd::NotStarted(why) }) if why.contains("didn't take")),
        );
        // The paste and its first Enter.
        assert_eq!(scene.writes(), 2);
        assert_eq!(*scene.told.borrow(), [Some(UNREACHED.to_string())]);
    }
}
