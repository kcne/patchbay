//! Agent and route steps with `mode = "interactive"`: Claude Code in a
//! terminal the daemon owns (D14). Its output is recorded byte for byte, its
//! hooks answered as a headless run's are, and its end is told clean or crash
//! by `SessionEnd`. The daemon ends the terminal itself (`GatePassed`) once the
//! turn of a `Stop` that passed the handoff gate is over, a review's answer
//! ended the run (D46), or a review's comments were never taken. The repo's
//! own `Stop` hooks run beside Patchbay's and can send the agent on, so the
//! transcript says when the turn is over, as for the Conductor. Its turns and tokens come from the session's transcript
//! and its cost from the statusline: the `done` frame has no `result` line to
//! read them from. Its version comes from `claude --version`, run once
//! before the terminal starts. A client's interrupt is Esc typed into it;
//! the person's own is read from the transcript as it is written (#410).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use pb_core::{StepMode, TerminalId};
use pb_harness::claude_code::{
    Signal, TranscriptUsage, TurnStep, transcript_began_turn, transcript_interrupts,
    transcript_turns, transcript_usage,
};
use pb_proto::RunHookResult;
use pb_pty::{ExitReport, Output, TerminalHost, TerminalSize, TerminalSpec};
use tokio::runtime::Handle;

use crate::carry::{
    AgentDone, AgentRun, AgentRuns, AgentSignal, NotSent, ResultLine, ShellEnd, Turn,
};
use crate::headless::ForegroundClaude;
use crate::hooks::{HookCall, Hooks, RunToken};
use crate::login_env::StepEnvironment;
use crate::stop::{Ending, delay};

mod conductor;
#[cfg(test)]
#[path = "../tests/common/program.rs"]
mod program;
mod sent;
mod typed;

pub(crate) use conductor::{Conductor, ConductorTools, Escapes, close_conductor, type_in};
mod retry;
use retry::{CONTINUE, GiveUp, Retry, Step};
use sent::{Due, SentComments};
pub(crate) use typed::Typed;

/// Runs agent and route steps in terminals, in exactly the login shell's
/// environment, with the step env and token on top.
pub(crate) struct TerminalClaude<'a> {
    host: &'a dyn TerminalHost,
    /// The daemon's runtime, which the terminal's output is awaited on.
    handle: Handle,
    environment: &'a StepEnvironment,
    ending: Ending,
    hooks: Hooks,
    /// The home folder Claude Code keeps its transcripts under.
    home: Option<PathBuf>,
    /// How long a resumed session gets to take a turn, and typed comments to
    /// be taken.
    taken_within: Duration,
    /// Where clients' typing is noted.
    typed: Typed,
    /// The waits before each `continue` after an API error.
    retry_waits: Vec<Duration>,
}

impl<'a> TerminalClaude<'a> {
    pub(crate) fn new(
        host: &'a dyn TerminalHost,
        handle: Handle,
        environment: &'a StepEnvironment,
        ending: &Ending,
        hooks: Hooks,
    ) -> Self {
        Self {
            host,
            handle,
            environment,
            ending: ending.clone(),
            hooks,
            home: None,
            taken_within: delay("PATCHBAY_TAKEN_WITHIN_MS", conductor::TAKEN_WITHIN),
            typed: Typed::default(),
            retry_waits: retry::waits(),
        }
    }

    /// Where Claude Code's transcripts are looked for: `<home>/.claude/projects`.
    pub(crate) fn with_home(mut self, home: Option<PathBuf>) -> Self {
        self.home = home;
        self
    }

    /// Where `terminal.input` notes what a client types.
    pub(crate) fn with_typed(mut self, typed: Typed) -> Self {
        self.typed = typed;
        self
    }

    /// How long a resumed session gets to take a turn, and typed comments to
    /// be taken.
    #[cfg(test)]
    fn with_taken_within(mut self, within: Duration) -> Self {
        self.taken_within = within;
        self
    }
}

/// A patch's agent runs: each goes where its step's `mode` says, piped for
/// headless and in a terminal for interactive.
pub(crate) struct ClaudeRuns<'a, 'c> {
    pub(crate) headless: ForegroundClaude<'a>,
    pub(crate) terminal: TerminalClaude<'a>,
    /// The patch's Conductor, whose turns a session phase's runs are; none
    /// where nothing keeps one.
    pub(crate) conductor: Option<&'a RefCell<Conductor<'c>>>,
}

impl AgentRuns for ClaudeRuns<'_, '_> {
    fn run(&mut self, run: AgentRun, on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
        match run.mode {
            StepMode::Interactive => self.terminal.run(run, on),
            _ => self.headless.run(run, on),
        }
    }

    fn socket(&self) -> Option<PathBuf> {
        self.terminal.socket()
    }

    fn conducts(&self) -> bool {
        self.conductor.is_some()
    }

    fn turn_terminal(&self) -> Option<TerminalId> {
        self.conductor?.try_borrow().ok()?.terminal()
    }

    fn turn_waits(&self) -> bool {
        self.conductor
            .and_then(|conductor| conductor.try_borrow().ok())
            .is_some_and(|conductor| conductor.turn_waits())
    }

    fn turn(&mut self, turn: Turn, on: &mut dyn FnMut(AgentSignal)) -> Option<AgentDone> {
        match self.conductor {
            Some(conductor) => conductor.borrow_mut().turn(turn, on),
            None => Some(AgentDone {
                end: ShellEnd::NotStarted("there is no Conductor here".to_string()),
            }),
        }
    }
}

/// Passes a hook on, then says that the comments it shows Claude Code took are
/// typed: in that order, so the run is live only once its message is.
fn pass_hook(call: HookCall, comments: &mut Option<SentComments>, on: &mut dyn FnMut(AgentSignal)) {
    let taken = comments
        .as_mut()
        .is_some_and(|comments| comments.hear(&call.params));
    on(AgentSignal::Hook(call));
    if taken {
        *comments = None;
        on(AgentSignal::Typed(Ok(())));
    }
}

/// How often a run's output is set aside to look for a hook that waits.
const HOOK_POLL: Duration = Duration::from_millis(20);

/// The size a run's terminal starts with; a person who attaches resizes it.
const START_SIZE: TerminalSize = TerminalSize {
    rows: 50,
    columns: 160,
};

/// How often a run's transcript is read for an interrupt.
const TRANSCRIPT_POLL: Duration = Duration::from_millis(250);

/// The key a person presses to interrupt Claude Code's turn.
const ESC: u8 = 0x1b;

/// Ends a terminal's title.
const BEL: u8 = 0x07;

/// The most an idle Claude Code draws in 10 s, a third of
/// [`conductor::TAKEN_WITHIN`]. Behind a `SessionStart` hook 2.1.358 draws about
/// 3000 bytes in that time, 530 with `prefersReducedMotion`; at its prompt 63.
const IDLE_DRAWS: usize = 250;

/// Watches a terminal until it sits idle: of a resumed session that has shown no
/// turn, and of a step whose `Stop` no line followed up. A person's slow
/// `SessionStart` hooks and `/compact` hold its first line back for as long as
/// they take, but Claude Code shows that it works all the while: so it is idle
/// only once its time is over and its terminal looks idle too. Its last title
/// says so; where that tells nothing (a dialog sets none, and a person can turn
/// titles off), what it drew in the last window decides. Not the other way
/// round: a status line with a clock draws as much as reduced motion at work.
/// A session a person typed into is not judged again: they are in it, and
/// ending it would lose what they wrote.
struct SitsStill {
    /// How long the terminal is watched at a time.
    window: Duration,
    ends: Instant,
    /// Windows until its time is over.
    left: u32,
    /// Bytes drawn in this window.
    drawn: usize,
    title: Title,
}

impl SitsStill {
    const WINDOWS: u32 = 3;

    /// Of a session whose terminal started at `now` and that gets `within`.
    fn from(now: Instant, within: Duration) -> Self {
        let window = within / Self::WINDOWS;
        Self {
            window,
            ends: now + window,
            left: Self::WINDOWS,
            drawn: 0,
            title: Title::default(),
        }
    }

    /// Watches anew from `now`, keeping what the terminal last said of itself.
    fn restart(&mut self, now: Instant) {
        self.ends = now + self.window;
        self.left = Self::WINDOWS;
        self.drawn = 0;
    }

    /// Takes what its terminal shows.
    fn shown(&mut self, bytes: &[u8]) {
        self.drawn += bytes.len();
        self.title.read(bytes);
    }

    /// Whether, at `now`, its time is over and it looks idle: by its title, else
    /// by having drawn no more than an idle one in the window that ended.
    fn idle(&mut self, now: Instant) -> bool {
        if now < self.ends {
            return false;
        }
        let still = match self.title.says {
            Some(Activity::Idle) => true,
            Some(Activity::Working) => false,
            None => self.drawn <= IDLE_DRAWS,
        };
        self.drawn = 0;
        self.ends = now + self.window;
        self.left = self.left.saturating_sub(1);
        self.left == 0 && still
    }
}

/// What Claude Code says of itself in its terminal's title.
#[derive(Clone, Copy)]
enum Activity {
    Idle,
    Working,
}

impl Activity {
    /// By the title's first character, as 2.1.358 writes it; none for any other.
    fn of(title: &str) -> Option<Self> {
        match title.chars().next()? {
            '✳' => Some(Self::Idle),
            '◐' | '◑' => Some(Self::Working),
            _ => None,
        }
    }
}

/// Reads the titles a terminal is given: `ESC ] 0 ; <title>` or `ESC ] 2 ; …`,
/// up to a BEL or the next ESC. A write can end anywhere in one.
#[derive(Default)]
struct Title {
    at: Escape,
    /// What the last whole title says. Kept, since with `prefersReducedMotion`
    /// it is written once.
    says: Option<Activity>,
}

/// Where in an escape sequence the last write ended.
#[derive(Default)]
enum Escape {
    #[default]
    Outside,
    /// After an ESC.
    Begun,
    /// After `ESC ]`, with the start of what followed.
    Command(Vec<u8>),
}

impl Title {
    /// As much of a command as is kept: `0;`, and the title's first character.
    const KEPT: usize = 8;

    fn read(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.at = match (std::mem::take(&mut self.at), byte) {
                (Escape::Begun, b']') => Escape::Command(Vec::new()),
                (Escape::Command(command), BEL | ESC) => {
                    self.set(&command);
                    if byte == ESC {
                        Escape::Begun
                    } else {
                        Escape::Outside
                    }
                }
                (Escape::Command(mut command), _) => {
                    if command.len() < Self::KEPT {
                        command.push(byte);
                    }
                    Escape::Command(command)
                }
                (_, ESC) => Escape::Begun,
                _ => Escape::Outside,
            };
        }
    }

    /// Takes a whole command; any but a title says nothing of one.
    fn set(&mut self, command: &[u8]) {
        if let [b'0' | b'2', b';', title @ ..] = command {
            // Lossy: the cut can split a later character.
            self.says = Activity::of(&String::from_utf8_lossy(title));
        }
    }
}

/// Whether the turn of the latest `Stop` is over, by what the transcript
/// tells of its `Stop` hooks. A turn an interrupt or an API error cut off
/// isn't: the person has the terminal then.
#[derive(Default)]
struct StopHooks {
    /// One blocked: the turn goes on once all of them ran.
    blocked: bool,
    over: bool,
    /// Since the `Stop`, the transcript showed the turn going on or cut off.
    went_on: bool,
}

impl StopHooks {
    /// A `Stop` is heard: what ran before it says nothing of its turn. A block
    /// stays, as a hook can be faster than Patchbay's.
    fn stops(&mut self) {
        self.over = false;
        self.went_on = false;
    }

    /// Whether nothing told says the turn is still on: the step may end once
    /// its terminal sits idle, though no line says the turn is over.
    fn silent(&self) -> bool {
        !self.blocked && !self.went_on
    }

    fn tells(&mut self, step: TurnStep) {
        self.went_on |= matches!(
            step,
            TurnStep::Blocked
                | TurnStep::GoesOn
                | TurnStep::Replied
                | TurnStep::Interrupted
                | TurnStep::Failed
        );
        match step {
            TurnStep::Blocked => {
                self.blocked = true;
                self.over = false;
            }
            TurnStep::CommandOutput => self.over |= !self.blocked,
            TurnStep::StopsRan => {
                self.over |= !self.blocked;
                self.blocked = false;
            }
            // `Over` ends it whatever the hooks said, as at the most blocks in
            // a row Claude Code takes.
            TurnStep::Over => {
                self.over = true;
                self.blocked = false;
            }
            // Claude Code doesn't write a summary for every block, so a reply
            // after one spends it too.
            TurnStep::GoesOn | TurnStep::Replied | TurnStep::Interrupted | TurnStep::Failed => {
                self.blocked = false;
            }
            _ => {}
        }
    }
}

/// Reads what Claude Code appends to the run's transcript: its interrupts,
/// and what became of its stops. The session can change under a run
/// (`/clear`, `/resume`), and its file with it.
struct Tail {
    /// Where the next read of each transcript starts, by file name, which is
    /// its session: past the last whole line read. The one the run launched
    /// on starts where it ended then, any other at 0. Not by path: a hook may
    /// spell the folder in another way than we guess it.
    offsets: HashMap<OsString, u64>,
    /// When the run launched: an older line, say of a session resumed into,
    /// is not this run's.
    launched: Timestamp,
    read: Instant,
    /// An unreadable file is warned about once.
    warned: bool,
    /// Whether what was appended shows a turn.
    began_turn: bool,
    stop_hooks: StopHooks,
}

impl Tail {
    /// Of a run that launches now, on `transcript` with `offset` bytes in it.
    fn from(transcript: Option<&Path>, offset: u64) -> Self {
        Self {
            offsets: transcript
                .map(|path| (session_file(path), offset))
                .into_iter()
                .collect(),
            launched: Timestamp::now(),
            read: Instant::now(),
            warned: false,
            began_turn: false,
            stop_hooks: StopHooks::default(),
        }
    }

    fn due(&self) -> bool {
        self.read.elapsed() >= TRANSCRIPT_POLL
    }

    /// Tells `on` of each interrupt appended to `path` since the last read.
    fn read(&mut self, path: &Path, on: &mut dyn FnMut(AgentSignal)) {
        let lines = self.appended(path, &mut |text| on(AgentSignal::Warned(text)));
        self.began_turn |= transcript_began_turn(lines.as_slice());
        for line in transcript_turns(lines.as_slice()) {
            if line.at.as_millisecond() >= self.launched.as_millisecond() {
                self.stop_hooks.tells(line.step);
            }
        }
        for line in transcript_interrupts(lines.as_slice()) {
            if line.at >= self.launched {
                on(AgentSignal::TranscriptInterrupted(line));
            }
        }
    }

    /// The whole lines appended to `path` since the last read.
    fn appended(&mut self, path: &Path, warn: &mut dyn FnMut(String)) -> Vec<u8> {
        self.read = Instant::now();
        let offset = self.offsets.entry(session_file(path)).or_default();
        let mut appended = Vec::new();
        let read = fs::File::open(path).and_then(|mut file| {
            file.seek(SeekFrom::Start(*offset))?;
            file.read_to_end(&mut appended)
        });
        if let Err(error) = read {
            // Claude Code writes the file at the first message.
            if error.kind() != io::ErrorKind::NotFound && !self.warned {
                self.warned = true;
                warn(format!(
                    "couldn't read the transcript {}: {error}",
                    path.display()
                ));
            }
            return Vec::new();
        }
        let whole = appended
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |end| end + 1);
        appended.truncate(whole);
        *offset += u64::try_from(whole).unwrap_or(0);
        appended
    }
}

/// The file name of a transcript: its session's id, and `.jsonl`.
fn session_file(transcript: &Path) -> OsString {
    transcript.file_name().unwrap_or_default().to_os_string()
}

/// What a run's hooks have told so far.
#[derive(Default)]
struct Told {
    /// `SessionEnd` ran: the session ended on purpose.
    session_ended: bool,
    /// The session's cost, from the latest statusline.
    cost_usd: Option<f64>,
    /// The agent's last reply, from the latest `Stop`.
    reply: Option<String>,
    /// The transcript, as a hook's payload named it.
    transcript: Option<PathBuf>,
}

impl Told {
    /// Takes what a hook says of the run. Gives the call back when it is
    /// one the carry answers; the statusline and `SessionEnd` are answered here.
    fn hear(&mut self, call: HookCall) -> Option<HookCall> {
        if let Some(path) = call.params.payload["transcript_path"].as_str() {
            self.transcript = Some(PathBuf::from(path));
        }
        match call.params.event.as_str() {
            // The carry answers a `Stop`; its reply is only noted here.
            "stop" => {
                if let Some(reply) = call.params.payload["last_assistant_message"].as_str() {
                    self.reply = Some(reply.to_string());
                }
                return Some(call);
            }
            "statusline" => {
                if let Some(cost) = call.params.payload["cost"]["total_cost_usd"].as_f64() {
                    self.cost_usd = Some(cost);
                }
            }
            "session-end" => self.session_ended = true,
            _ => return Some(call),
        }
        let _ = call.reply.send(Ok(RunHookResult::new(None)));
        None
    }
}

impl AgentRuns for TerminalClaude<'_> {
    fn run(&mut self, run: AgentRun, on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
        // The run's hooks arrive on `calls` while its terminal runs.
        let (calls, hook_calls) = mpsc::channel();
        let token = self.hooks.tokens.issue(calls);
        let end = self.in_terminal(run, &token, &hook_calls, on);
        self.hooks.tokens.retire(&token);
        AgentDone { end }
    }

    fn socket(&self) -> Option<PathBuf> {
        Some(self.hooks.socket.clone())
    }
}

impl TerminalClaude<'_> {
    /// Starts the run's terminal and waits for its program, passing its output,
    /// and the hooks it runs, to `on`.
    fn in_terminal(
        &mut self,
        run: AgentRun,
        token: &RunToken,
        hook_calls: &mpsc::Receiver<HookCall>,
        on: &mut dyn FnMut(AgentSignal),
    ) -> ShellEnd {
        let AgentRun {
            spec,
            terminal,
            session,
            gate,
            interrupt,
            typing,
            asking,
            ..
        } = run;
        let launched_on = self.transcript_of(&spec.cwd, session.as_str(), None);
        let launch_offset = launched_on
            .as_deref()
            .map_or(0, |path| fs::metadata(path).map_or(0, |meta| meta.len()));
        let mut tail = Tail::from(launched_on.as_deref(), launch_offset);
        // A resumed session is judged by its transcript, so only one that is
        // where we look: else a working agent would look idle.
        let judged = spec.args.iter().any(|arg| arg == "--resume")
            && launched_on.as_deref().is_some_and(Path::is_file);
        let mut took_no_turn = false;
        let mut env: Vec<(String, String)> = self
            .environment
            .get()
            .iter()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect();
        env.extend(spec.env.iter().cloned());
        let version = claude_version(&spec.program, &env, &self.ending).unwrap_or_else(|| {
            // One that was cut short says nothing about `claude`.
            if !self.ending.asked() {
                on(AgentSignal::Warned(format!(
                    "{} --version told no version",
                    spec.program.display()
                )));
            }
            "unknown".to_string()
        });
        env.push(("PATCHBAY_TOKEN".to_string(), token.as_str().to_string()));
        let terminal_spec = TerminalSpec {
            program: spec.program.to_string_lossy().into_owned(),
            args: spec.args.clone(),
            workdir: spec.cwd.clone(),
            env,
            exact_env: true,
            size: START_SIZE,
        };
        // Before the terminal is there to type into; until the run ends.
        let watched = self.typed.watch(terminal);
        let mut sent_comments: Option<SentComments> = None;
        let mut retry = Retry::new(self.retry_waits.clone());
        // Set once an API error is the person's: the terminal ends.
        let mut gave_up: Option<GiveUp> = None;
        self.ending.spawning();
        let mut subscription = match self.host.spawn(terminal, terminal_spec) {
            Ok(subscription) => subscription,
            Err(error) => {
                return if self.ending.not_spawned() {
                    ShellEnd::Stopped
                } else {
                    ShellEnd::NotStarted(format!(
                        "couldn't start {}: {error}",
                        spec.program.display()
                    ))
                };
            }
        };
        // From here, not from the version check: that takes its own time.
        let mut untaken = judged.then(|| SitsStill::from(Instant::now(), self.taken_within));
        // The backstop of a step that passed its `Stop`: whatever its transcript
        // leaves out, it doesn't stay live with nothing left to do.
        let mut stopped_still = SitsStill::from(Instant::now(), self.taken_within);
        on(AgentSignal::Spawned);
        // A fresh interactive run is launched with its session's id: no
        // stream says it, nor Claude Code's version.
        on(AgentSignal::Stream(Signal::SessionStarted {
            session: session.clone(),
            version,
        }));
        let mut told = Told::default();
        let mut hooked = false;
        let mut killed = false;
        let report = loop {
            while let Ok(call) = hook_calls.try_recv() {
                if let Some(call) = told.hear(call) {
                    // A `Stop` or a permission: the session is in a turn.
                    hooked = true;
                    if call.params.event == "stop" {
                        // What is there now came before this stop's end.
                        if let Some(path) = self.transcript_of(
                            &spec.cwd,
                            session.as_str(),
                            told.transcript.as_deref(),
                        ) {
                            tail.read(&path, on);
                        }
                        tail.stop_hooks.stops();
                        stopped_still.restart(Instant::now());
                        // What a person types from here on is theirs to finish.
                        watched.forget();
                    }
                    if call.params.event == "stop-failure" {
                        // What an earlier stop passed has gone on since.
                        gate.judge_stop(false);
                        // Only typing from here on keeps `continue` away.
                        watched.forget();
                    }
                    if let Some(why) = retry.hear(&call.params, Instant::now()) {
                        if why == GiveUp::Limit {
                            on(AgentSignal::LimitReached);
                        }
                        gave_up.get_or_insert(why);
                    }
                    pass_hook(call, &mut sent_comments, on);
                }
            }
            if tail.due()
                && let Some(path) =
                    self.transcript_of(&spec.cwd, session.as_str(), told.transcript.as_deref())
            {
                tail.read(&path, on);
            }
            on(AgentSignal::Tick);
            if interrupt.take() {
                let sent = self.host.write(&terminal, &[ESC]);
                on(AgentSignal::InterruptSent(sent.map_err(not_sent)));
                retry.cancel();
                if let Some(comments) = &mut sent_comments {
                    comments.interrupted(Instant::now());
                }
            }
            if let Some(message) = typing.take() {
                watched.forget();
                retry.cancel();
                match type_in(self.host, terminal, &message) {
                    Ok(()) => sent_comments = Some(SentComments::typed(&message, Instant::now())),
                    Err(error) => on(AgentSignal::Typed(Err(error.to_string()))),
                }
            }
            if let Some(comments) = &mut sent_comments {
                if watched.typed() {
                    comments.leave();
                }
                match comments.due(Instant::now(), self.taken_within) {
                    Due::Enter => {
                        // One that ended is heard of next.
                        let _ = self.host.write(&terminal, b"\r");
                    }
                    Due::GiveUp => {
                        sent_comments = None;
                        let why = "claude didn't take them".to_string();
                        on(AgentSignal::Typed(Err(why)));
                    }
                    Due::Nothing => {}
                }
            }
            if watched.typed() {
                retry.cancel();
            }
            if !killed && !self.ending.asked() {
                match retry.due(Instant::now(), self.taken_within, asking.dialog()) {
                    // One that ended is heard of next.
                    Step::Type => {
                        if let Err(error) = type_in(self.host, terminal, CONTINUE) {
                            on(AgentSignal::Warned(format!(
                                "`{CONTINUE}` not sent: {error}"
                            )));
                        }
                    }
                    Step::Enter => {
                        let _ = self.host.write(&terminal, b"\r");
                    }
                    Step::GiveUp(why) => {
                        gave_up.get_or_insert(why);
                    }
                    Step::Nothing => {}
                }
            }
            if watched.typed() {
                // For good: a person who stops to think keeps their draft.
                untaken = None;
            }
            if untaken
                .as_mut()
                .is_some_and(|untaken| untaken.idle(Instant::now()))
            {
                if let Some(path) =
                    self.transcript_of(&spec.cwd, session.as_str(), told.transcript.as_deref())
                {
                    tail.read(&path, on);
                }
                took_no_turn = !hooked && !tail.began_turn;
                untaken = None;
            }
            if gate.stop_passed() {
                // With no transcript there is nothing to tell by.
                let told_of = self
                    .transcript_of(&spec.cwd, session.as_str(), told.transcript.as_deref())
                    .is_some_and(|path| path.is_file());
                if tail.stop_hooks.over
                    || !told_of
                    || (tail.stop_hooks.silent()
                        && !watched.typed()
                        && stopped_still.idle(Instant::now()))
                {
                    gate.pass();
                }
            }
            let ends = self.ending.asked() || gate.passed() || took_no_turn || gave_up.is_some();
            if ends && !killed {
                killed = true;
                // A terminal that already ended is the goal.
                let _ = self.host.kill(&terminal);
            }
            // The timer is made inside the runtime, so it is made in the future.
            let next = self
                .handle
                .block_on(async { tokio::time::timeout(HOOK_POLL, subscription.next()).await });
            match next {
                Ok(Some(Output::Bytes(bytes))) => {
                    stopped_still.shown(&bytes);
                    if let Some(untaken) = &mut untaken {
                        untaken.shown(&bytes);
                    }
                    on(AgentSignal::Shown(bytes));
                }
                Ok(Some(Output::Exited(report))) => break Some(report),
                // Only a subscriber that reads too slowly misses output, and
                // the spawning one never does.
                Ok(Some(_)) => {}
                Ok(None) => break None,
                Err(_) => {}
            }
        };
        // A hook may have come as the program exited.
        while let Ok(call) = hook_calls.try_recv() {
            if let Some(call) = told.hear(call) {
                pass_hook(call, &mut sent_comments, on);
            }
        }
        // Before the exit is recorded: only a live run records an interrupt.
        if let Some(path) =
            self.transcript_of(&spec.cwd, session.as_str(), told.transcript.as_deref())
        {
            tail.read(&path, on);
        }
        let path = self.transcript_of(&spec.cwd, session.as_str(), told.transcript.as_deref());
        let usage = usage(path.as_deref(), launch_offset, on);
        on(AgentSignal::Result(ResultLine {
            duration_ms: None,
            cost_usd: told.cost_usd,
            turns: Some(usage.turns),
            input_tokens: Some(usage.input_tokens),
            output_tokens: Some(usage.output_tokens),
            reply: told.reply.take(),
        }));
        let stopped = self.ending.ended();
        if !stopped && let Some(why) = gave_up {
            return ShellEnd::Unread(match why {
                GiveUp::Limit => "it hit a usage limit".to_string(),
                GiveUp::Ask(why) => why,
            });
        }
        if !stopped && gate.passed() {
            // The carry ended the terminal: its Stop passed the handoff gate,
            // a review's answer ended the run, or the review's comments
            // weren't taken. However the program went, it's no crash.
            return ShellEnd::Exit(0);
        }
        if !stopped && took_no_turn {
            // However the terminal we ended went: its run isn't done.
            return ShellEnd::Unread(
                "the resumed session took no turn and sat still, so its terminal was ended"
                    .to_string(),
            );
        }
        ended(report, told.session_ended, stopped, on)
    }

    /// The transcript of `session` for a run in `cwd`: the file a hook named,
    /// else where Claude Code keeps it under the home folder.
    fn transcript_of(&self, cwd: &Path, session: &str, named: Option<&Path>) -> Option<PathBuf> {
        named.map(Path::to_path_buf).or_else(|| {
            self.home
                .as_deref()
                .map(|home| transcript_path(home, cwd, session))
        })
    }
}

/// What a run's own lines of the transcript at `path` say it used: those after
/// `offset`, where the file ended when the run started.
fn usage(path: Option<&Path>, offset: u64, on: &mut dyn FnMut(AgentSignal)) -> TranscriptUsage {
    let Some(path) = path else {
        on(AgentSignal::Warned(
            "no transcript to count the run's turns and tokens from".to_string(),
        ));
        return TranscriptUsage::default();
    };
    let read = fs::File::open(path).and_then(|mut file| {
        file.seek(SeekFrom::Start(offset))?;
        Ok(transcript_usage(BufReader::new(file)))
    });
    read.unwrap_or_else(|error| {
        on(AgentSignal::Warned(format!(
            "couldn't read the transcript {}: {error}",
            path.display()
        )));
        TranscriptUsage::default()
    })
}

/// Why a terminal didn't take the Esc.
fn not_sent(error: pb_pty::Error) -> NotSent {
    match error {
        pb_pty::Error::Ended(_) | pb_pty::Error::Unknown(_) => NotSent::Ended,
        error => NotSent::Because(error.to_string()),
    }
}

/// How the terminal's program ended. `SessionEnd` tells a clean exit from a
/// crash: a program that exits without it didn't end on purpose.
fn ended(
    report: Option<ExitReport>,
    session_ended: bool,
    stopped: bool,
    on: &mut dyn FnMut(AgentSignal),
) -> ShellEnd {
    if stopped {
        return ShellEnd::Stopped;
    }
    match report {
        Some(ExitReport::Code(code)) => {
            let code = i32::try_from(code).unwrap_or(i32::MAX);
            if session_ended {
                ShellEnd::Exit(code)
            } else if code == 0 {
                ShellEnd::Unread(
                    "it exited without SessionEnd, so Claude Code didn't end on purpose"
                        .to_string(),
                )
            } else {
                on(AgentSignal::Warned(format!(
                    "it exited {code} without SessionEnd"
                )));
                ShellEnd::Exit(code)
            }
        }
        Some(ExitReport::Signal(name)) => match signal_number(&name) {
            Some(number) => ShellEnd::Signal(number),
            None => ShellEnd::Unread(format!("ended by signal {name}")),
        },
        _ => ShellEnd::Unread("the terminal ended with no exit code".to_string()),
    }
}

/// How long `claude --version` gets before the run starts without it.
const VERSION_PATIENCE: Duration = Duration::from_secs(10);

/// The version `program --version` tells (`2.1.296 (Claude Code)` →
/// `2.1.296`), run once in the run's environment before its terminal starts.
/// None when it doesn't start, fails, says no version, takes too long or is cut
/// short by `ending`.
pub(crate) fn claude_version(
    program: &Path,
    env: &[(String, String)],
    ending: &Ending,
) -> Option<String> {
    let mut child = Command::new(program)
        .arg("--version")
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let until = Instant::now() + VERSION_PATIENCE;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < until && !ending.asked() => thread::sleep(HOOK_POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    let version = out.split_whitespace().next()?;
    (status.success() && version.starts_with(|c: char| c.is_ascii_digit()))
        .then(|| version.to_string())
}

/// The number of signal `name` (`SEGV`, `HUP`…), as this system numbers it.
pub(crate) fn signal_number(name: &str) -> Option<i32> {
    nix::sys::signal::Signal::from_str(&format!("SIG{name}"))
        .ok()
        .map(|signal| signal as i32)
}

/// Where Claude Code writes session `session`'s transcript for a run in `cwd`:
/// `<home>/.claude/projects/<cwd with / and . as ->/<session>.jsonl`. Used when
/// no hook payload has named the file yet.
pub(crate) fn transcript_path(home: &Path, cwd: &Path, session: &str) -> PathBuf {
    let folder: String = cwd
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    home.join(".claude")
        .join("projects")
        .join(folder)
        .join(format!("{session}.jsonl"))
}

/// Whether Claude Code kept a transcript of `session`, in any folder: it names
/// one by the session's id. In `CLAUDE_CONFIG_DIR` where `environment` sets it.
/// None if nobody can look.
pub(crate) fn has_transcript(
    environment: &[(OsString, OsString)],
    home: Option<&Path>,
    session: &str,
) -> Option<bool> {
    let set = environment
        .iter()
        .find(|(name, value)| name == "CLAUDE_CONFIG_DIR" && !value.is_empty())
        .map(|(_, value)| PathBuf::from(value));
    let config = set.or_else(|| Some(home?.join(".claude")))?;
    let file = format!("{session}.jsonl");
    match fs::read_dir(config.join("projects")) {
        Ok(folders) => Some(
            folders
                .flatten()
                .any(|folder| folder.path().join(&file).is_file()),
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use base64::Engine;
    use pb_core::{
        Action, Autonomy, Brief, By, Driver, PatchCommand, PatchEvent, PatchName, ReviewAnswer,
        SessionId, StepMode, TerminalId, Via, WorkdirSpec,
    };
    use pb_git::{GitCli, default_worktree_path};
    use pb_harness::claude_code::LaunchSpec;
    use pb_proto::{RunHookParams, RunHookResult};
    use pb_pty::fake::{Call, FakeHost};
    use pb_pty::{ExitReport, HostSettings, PtyHost};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tokio::sync::oneshot;
    use uuid::Uuid;

    use super::*;
    use crate::carry::{
        Asking, Carried, CarriedPatch, GatePassed, InterruptAsked, LiveAnswer, LiveCommands,
        LiveInterrupt, Quiet, Refused, ResultLine, ShellDone, ShellEnd, ShellRun, ShellRuns,
        TypeAsked, World,
    };
    use crate::hooks::{HookCall, RunToken, RunTokens};
    use crate::log::PatchLog;
    use crate::recording::Recordings;
    use crate::start_checks::branch;
    use crate::workflow_file::load;
    use crate::world::{RandomIds, RepoRestorePoints, SystemClock};

    /// A fake answers at once; a loaded machine gets this long.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// The transcript of a short session, as #382 recorded it: three turns,
    /// 15 input and 32 output tokens.
    const SESSION: &str =
        include_str!("../../pb-harness/tests/fixtures/transcript-session-2.1.296.jsonl");

    /// Hands the run's hook channel to the test.
    struct Tokens(Arc<Mutex<Option<Sender<HookCall>>>>);

    impl RunTokens for Tokens {
        fn issue(&self, calls: Sender<HookCall>) -> RunToken {
            *self.0.lock().expect("lock") = Some(calls);
            RunToken::new("token-1")
        }

        fn retire(&self, _token: &RunToken) {}
    }

    /// What a test script has to work with once the terminal runs.
    struct Scene {
        host: Arc<FakeHost>,
        terminal: TerminalId,
        calls: Arc<Mutex<Option<Sender<HookCall>>>>,
    }

    impl Scene {
        /// Prints `text` in the terminal.
        fn print(&self, text: &str) {
            self.host.play(&self.terminal, text.as_bytes());
        }

        /// The terminal's program ends with `code`.
        fn exit(&self, code: u32) {
            self.host.exit(&self.terminal, ExitReport::Code(code));
        }

        /// Runs the hook `event` with `payload`; the receiver gets the daemon's answer.
        fn hook(
            &self,
            event: &str,
            payload: Value,
        ) -> oneshot::Receiver<Result<RunHookResult, pb_proto::RpcError>> {
            let (reply, answer) = oneshot::channel();
            let params = RunHookParams::new(pb_core::HarnessId::ClaudeCode, event, payload);
            let calls = self.calls.lock().expect("lock");
            let sent = calls
                .as_ref()
                .expect("the run has a token")
                .send(HookCall { params, reply });
            assert!(sent.is_ok(), "the run listens for hooks");
            answer
        }

        /// Claude Code's SessionEnd hook, and the program's exit after it.
        fn ends_cleanly(&self, reason: &str) {
            let answer = self.hook("session-end", json!({"reason": reason}));
            let _ = wait_for(answer);
            self.exit(0);
        }
    }

    fn wait_for<T>(mut answer: oneshot::Receiver<T>) -> T {
        let until = Instant::now() + PATIENCE;
        loop {
            match answer.try_recv() {
                Ok(value) => return value,
                Err(oneshot::error::TryRecvError::Empty) if Instant::now() < until => {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("no answer: {error}"),
            }
        }
    }

    /// Waits until the host was asked to spawn a terminal, and returns the call.
    fn spawned(host: &FakeHost) -> (TerminalId, pb_pty::TerminalSpec) {
        let until = Instant::now() + PATIENCE;
        loop {
            let found = host.calls().into_iter().find_map(|call| match call {
                Call::Spawn { id, spec } => Some((id, spec)),
                _ => None,
            });
            if let Some(found) = found {
                return found;
            }
            assert!(Instant::now() < until, "no terminal was spawned");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// What a run showed its recording, in order.
    #[derive(Debug, PartialEq)]
    enum Seen {
        Spawned,
        Session(String),
        /// The Claude Code version `SessionStarted` records.
        Version(String),
        Shown(Vec<u8>),
        Result(ResultLine),
        Hook(String),
        /// The transcript told of an interrupt; whether it cut a tool use off.
        Typed(bool),
    }

    struct Rig {
        runtime: tokio::runtime::Runtime,
        host: Arc<FakeHost>,
        calls: Arc<Mutex<Option<Sender<HookCall>>>>,
        home: TempDir,
        ending: Ending,
        terminal: TerminalId,
        session: SessionId,
        typed: Typed,
        /// How long a session gets to take what it was given.
        within: Duration,
    }

    impl Rig {
        fn new() -> Self {
            Self {
                runtime: tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()
                    .expect("runtime"),
                host: Arc::new(FakeHost::new()),
                calls: Arc::default(),
                home: tempfile::tempdir().expect("home"),
                ending: Ending::new(),
                terminal: TerminalId::from_uuid(Uuid::new_v4()),
                session: SessionId::new(Uuid::new_v4().to_string()).expect("session"),
                typed: Typed::default(),
                within: conductor::TAKEN_WITHIN,
            }
        }

        fn cwd(&self) -> PathBuf {
            self.home.path().join("work")
        }

        fn run(&self, args: &[&str]) -> AgentRun {
            AgentRun {
                spec: LaunchSpec {
                    program: PathBuf::from("claude"),
                    args: args.iter().map(|arg| (*arg).to_string()).collect(),
                    env: vec![("PATCHBAY_RUN".to_string(), "p1/work#1".to_string())],
                    cwd: self.cwd(),
                },
                mode: StepMode::Interactive,
                terminal: self.terminal,
                session: self.session.clone(),
                gate: GatePassed::default(),
                interrupt: InterruptAsked::default(),
                typing: TypeAsked::default(),
                asking: Asking::default(),
            }
        }

        /// Runs `run` in a terminal of the fake host while `script` plays the
        /// program and its hooks; what the run said to its recording, and how it ended.
        fn drive(
            &self,
            run: AgentRun,
            script: impl FnOnce(&Scene) + Send,
        ) -> (ShellEnd, Vec<Seen>) {
            let environment = StepEnvironment::fixed(Vec::new());
            let hooks = Hooks {
                socket: PathBuf::from("/tmp/patchbayd.sock"),
                tokens: Box::new(Tokens(self.calls.clone())),
            };
            let mut claude = TerminalClaude::new(
                &*self.host,
                self.runtime.handle().clone(),
                &environment,
                &self.ending,
                hooks,
            )
            .with_home(Some(self.home.path().to_path_buf()));
            let mut seen = Vec::new();
            let mut done = None;
            thread::scope(|scope| {
                scope.spawn(|| {
                    let (terminal, _) = spawned(&self.host);
                    script(&Scene {
                        host: self.host.clone(),
                        terminal,
                        calls: self.calls.clone(),
                    });
                });
                let finished = claude.run(run, &mut |signal| match signal {
                    AgentSignal::Spawned => seen.push(Seen::Spawned),
                    AgentSignal::Stream(pb_harness::claude_code::Signal::SessionStarted {
                        session,
                        version,
                    }) => {
                        seen.push(Seen::Session(session.as_str().to_string()));
                        seen.push(Seen::Version(version));
                    }
                    AgentSignal::Shown(bytes) => seen.push(Seen::Shown(bytes)),
                    AgentSignal::Result(result) => seen.push(Seen::Result(result)),
                    AgentSignal::TranscriptInterrupted(line) => {
                        seen.push(Seen::Typed(line.for_tool_use));
                    }
                    AgentSignal::Hook(call) => {
                        seen.push(Seen::Hook(call.params.event.clone()));
                        let _ = call.reply.send(Ok(RunHookResult::new(None)));
                    }
                    _ => {}
                });
                done = Some(finished.end);
            });
            (done.expect("the run ended"), seen)
        }
    }

    fn shown(seen: &[Seen]) -> Vec<u8> {
        seen.iter()
            .filter_map(|seen| match seen {
                Seen::Shown(bytes) => Some(bytes.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn result(seen: &[Seen]) -> Option<&ResultLine> {
        seen.iter().find_map(|seen| match seen {
            Seen::Result(result) => Some(result),
            _ => None,
        })
    }

    /// A fixed-up transcript line of one assistant message with these tokens.
    fn assistant_line(id: &str, input: u64, output: u64) -> String {
        json!({"type": "assistant", "message": {"id": id, "usage":
            {"input_tokens": input, "output_tokens": output}}})
        .to_string()
    }

    // ── the terminal run itself ──────────────────────────────────────────

    #[test]
    fn the_recording_keeps_every_byte_of_a_fast_program() {
        let rig = Rig::new();
        let dir = tempfile::tempdir().expect("dir");
        let program = dir.path().join("fast.sh");
        fs::write(
            &program,
            "#!/bin/sh\nhead -c 2000000 /dev/zero | tr '\\0' 'x'\n",
        )
        .expect("script");
        let mut permissions = fs::metadata(&program).expect("meta").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        fs::set_permissions(&program, permissions).expect("chmod");
        let host = PtyHost::new(HostSettings::default());
        let mut run = rig.run(&[]);
        run.spec.program = program;
        run.spec.cwd = dir.path().to_path_buf();

        let environment = StepEnvironment::fixed(Vec::new());
        let hooks = Hooks {
            socket: PathBuf::from("/tmp/patchbayd.sock"),
            tokens: Box::new(Tokens(rig.calls.clone())),
        };
        let mut claude = TerminalClaude::new(
            &host,
            rig.runtime.handle().clone(),
            &environment,
            &rig.ending,
            hooks,
        );
        let mut seen = Vec::new();
        claude.run(run, &mut |signal| {
            if let AgentSignal::Shown(bytes) = signal {
                seen.push(Seen::Shown(bytes));
            }
        });

        let x = shown(&seen).iter().filter(|byte| **byte == b'x').count();
        assert_eq!(x, 2_000_000);
    }

    #[test]
    fn an_exit_with_session_end_ends_the_run_cleanly() {
        for reason in ["prompt_input_exit", "other"] {
            let rig = Rig::new();

            let (end, seen) = rig.drive(rig.run(&["--session-id", "s"]), |scene| {
                scene.print("hello\r\n");
                scene.ends_cleanly(reason);
            });

            assert_eq!(end, ShellEnd::Exit(0), "{reason}");
            assert_eq!(seen[0], Seen::Spawned);
            assert_eq!(shown(&seen), b"hello\r\n");
        }
    }

    #[test]
    fn an_exit_without_session_end_is_a_crash() {
        let rig = Rig::new();

        let (end, _) = rig.drive(rig.run(&[]), |scene| scene.exit(0));

        let ShellEnd::Unread(why) = end else {
            panic!("a crash isn't a clean exit: {end:?}");
        };
        assert!(why.contains("SessionEnd"), "{why}");
    }

    #[test]
    fn a_program_ended_by_any_signal_ends_with_its_number() {
        use nix::sys::signal::Signal as Sig;
        let signals = [
            ("SEGV", Sig::SIGSEGV),
            ("ABRT", Sig::SIGABRT),
            ("BUS", Sig::SIGBUS),
            ("PIPE", Sig::SIGPIPE),
            ("HUP", Sig::SIGHUP),
        ];
        for (name, signal) in signals {
            let rig = Rig::new();

            let (end, _) = rig.drive(rig.run(&[]), |scene| {
                scene
                    .host
                    .exit(&scene.terminal, ExitReport::Signal(name.to_string()));
            });

            assert_eq!(end, ShellEnd::Signal(signal as i32), "{name}");
        }
    }

    #[test]
    fn the_run_ends_on_the_programs_exit_not_on_session_end() {
        let rig = Rig::new();

        let (end, seen) = rig.drive(rig.run(&[]), |scene| {
            let _ = wait_for(scene.hook("session-end", json!({"reason": "other"})));
            // A child still holds the terminal: the program hasn't exited.
            scene.print("still here\r\n");
            scene.exit(0);
        });

        assert_eq!(end, ShellEnd::Exit(0));
        assert_eq!(shown(&seen), b"still here\r\n");
    }

    #[test]
    fn the_session_is_known_from_the_launch() {
        let rig = Rig::new();

        let (_, seen) = rig.drive(rig.run(&[]), |scene| scene.ends_cleanly("other"));

        assert_eq!(seen[1], Seen::Session(rig.session.as_str().to_string()));
    }

    #[test]
    fn the_session_records_the_version_claude_tells_before_its_terminal_starts() {
        let rig = Rig::new();
        let program = rig.home.path().join("claude");
        let asked = rig.home.path().join("asked");
        fs::write(
            &program,
            format!(
                "#!/bin/sh\necho \"$@\" >> {}\necho '2.1.296 (Claude Code)'\n",
                asked.display()
            ),
        )
        .expect("script");
        let mut permissions = fs::metadata(&program).expect("meta").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        fs::set_permissions(&program, permissions).expect("chmod");
        let mut run = rig.run(&[]);
        run.spec.program = program;

        let (_, seen) = rig.drive(run, |scene| {
            // Asked once, before the terminal started.
            assert_eq!(fs::read_to_string(&asked).expect("asked"), "--version\n");
            scene.ends_cleanly("other");
        });

        assert!(
            seen.contains(&Seen::Version("2.1.296".to_string())),
            "{seen:?}"
        );
    }

    #[test]
    fn a_claude_that_cannot_tell_its_version_records_unknown() {
        let rig = Rig::new();
        let mut run = rig.run(&[]);
        run.spec.program = rig.home.path().join("no-claude-here");

        let (_, seen) = rig.drive(run, |scene| scene.ends_cleanly("other"));

        assert!(
            seen.contains(&Seen::Version("unknown".to_string())),
            "{seen:?}"
        );
    }

    #[test]
    fn the_terminal_is_spawned_with_the_runs_program_env_token_and_workdir() {
        let rig = Rig::new();

        rig.drive(rig.run(&["--session-id", "s", "do it"]), |scene| {
            scene.ends_cleanly("other")
        });

        let (id, spec) = spawned(&rig.host);
        assert_eq!(id, rig.terminal);
        assert_eq!(spec.program, "claude");
        assert_eq!(spec.args, ["--session-id", "s", "do it"]);
        assert_eq!(spec.workdir, rig.cwd());
        let env = |name: &str| {
            spec.env
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(env("PATCHBAY_TOKEN"), Some("token-1"));
        assert_eq!(env("PATCHBAY_RUN"), Some("p1/work#1"));
    }

    #[test]
    fn an_interactive_run_asks_for_the_exact_environment() {
        let rig = Rig::new();

        rig.drive(rig.run(&["--session-id", "s", "do it"]), |scene| {
            scene.ends_cleanly("other")
        });

        let (_, spec) = spawned(&rig.host);
        assert!(spec.exact_env);
    }

    #[test]
    fn stopping_the_patch_kills_the_terminal_and_records_nothing_of_the_end() {
        let rig = Rig::new();

        let (end, _) = rig.drive(rig.run(&[]), |scene| {
            rig.ending.end_for_close();
            let until = Instant::now() + PATIENCE;
            while !scene
                .host
                .calls()
                .iter()
                .any(|call| matches!(call, Call::Kill { .. }))
            {
                assert!(Instant::now() < until, "the terminal was never killed");
                thread::sleep(Duration::from_millis(1));
            }
            scene
                .host
                .exit(&scene.terminal, ExitReport::Signal("HUP".to_string()));
        });

        assert_eq!(end, ShellEnd::Stopped);
    }

    /// Waits until the host was asked to kill a terminal.
    fn killed(host: &FakeHost) {
        let until = Instant::now() + PATIENCE;
        while !host
            .calls()
            .iter()
            .any(|call| matches!(call, Call::Kill { .. }))
        {
            assert!(Instant::now() < until, "the terminal was never killed");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_passed_gate_ends_the_terminal_and_the_run_as_a_clean_exit() {
        let rig = Rig::new();
        let run = rig.run(&[]);
        let gate = run.gate.clone();

        let (end, seen) = rig.drive(run, |scene| {
            scene.print("handed off\r\n");
            gate.pass();
            killed(&scene.host);
            scene
                .host
                .exit(&scene.terminal, ExitReport::Signal("HUP".to_string()));
        });

        assert_eq!(end, ShellEnd::Exit(0));
        assert_eq!(shown(&seen), b"handed off\r\n");
    }

    // ── the done frame ───────────────────────────────────────────────────

    #[test]
    fn the_done_frame_carries_transcript_tokens_and_statusline_cost() {
        let rig = Rig::new();
        let transcript = rig.home.path().join("session.jsonl");
        fs::write(&transcript, SESSION).expect("transcript");

        let (_, seen) = rig.drive(rig.run(&[]), |scene| {
            let path = transcript.to_str().expect("utf-8");
            let _ = wait_for(scene.hook(
                "statusline",
                json!({"transcript_path": path, "cost": {"total_cost_usd": 0.1}}),
            ));
            let _ = wait_for(scene.hook(
                "statusline",
                json!({"transcript_path": path, "cost": {"total_cost_usd": 0.42}}),
            ));
            scene.ends_cleanly("prompt_input_exit");
        });

        let line = result(&seen).expect("a result at the end");
        assert_eq!(line.turns, Some(3));
        assert_eq!(line.input_tokens, Some(15));
        assert_eq!(line.output_tokens, Some(32));
        assert_eq!(line.cost_usd, Some(0.42));
    }

    // A session's handoff is its last reply, which only its hooks tell here.
    #[test]
    fn the_done_frame_carries_the_last_stops_reply() {
        let rig = Rig::new();

        let (_, seen) = rig.drive(rig.run(&[]), |scene| {
            for reply in ["Looking.", "Added the flag."] {
                let _ = wait_for(scene.hook("stop", json!({"last_assistant_message": reply})));
            }
            scene.ends_cleanly("prompt_input_exit");
        });

        let line = result(&seen).expect("a result at the end");
        assert_eq!(line.reply.as_deref(), Some("Added the flag."));
    }

    #[test]
    fn a_run_no_statusline_reached_has_no_cost() {
        let rig = Rig::new();

        let (_, seen) = rig.drive(rig.run(&[]), |scene| scene.ends_cleanly("other"));

        let line = result(&seen).expect("a result at the end");
        assert_eq!((line.cost_usd, line.turns), (None, Some(0)));
    }

    #[test]
    fn a_continue_counts_only_its_own_transcript_lines() {
        let rig = Rig::new();
        let path = transcript_path(rig.home.path(), &rig.cwd(), rig.session.as_str());
        fs::create_dir_all(path.parent().expect("folder")).expect("folder");
        // The earlier run's lines are there when this one launches.
        fs::write(&path, SESSION).expect("transcript");

        let (_, seen) = rig.drive(rig.run(&[]), |scene| {
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .expect("open");
            writeln!(file, "{}", assistant_line("msg_new", 7, 9)).expect("append");
            scene.ends_cleanly("other");
        });

        let line = result(&seen).expect("a result at the end");
        assert_eq!(
            (line.turns, line.input_tokens, line.output_tokens),
            (Some(1), Some(7), Some(9))
        );
    }

    #[test]
    fn a_transcript_that_is_missing_counts_for_nothing_and_does_not_fail_the_run() {
        let rig = Rig::new();

        let (end, seen) = rig.drive(rig.run(&[]), |scene| {
            let _ =
                wait_for(scene.hook("statusline", json!({"transcript_path": "/nowhere/t.jsonl"})));
            scene.ends_cleanly("other");
        });

        assert_eq!(end, ShellEnd::Exit(0));
        let line = result(&seen).expect("a result at the end");
        assert_eq!((line.turns, line.input_tokens), (Some(0), Some(0)));
    }

    #[test]
    fn the_transcript_is_where_claude_code_keeps_it() {
        let path = transcript_path(Path::new("/home/me"), Path::new("/work/my.repo/x"), "abc");

        assert_eq!(
            path,
            Path::new("/home/me/.claude/projects/-work-my-repo-x/abc.jsonl")
        );
    }

    // ── through the carry ────────────────────────────────────────────────

    /// Every step of a shell patch passes.
    struct Passes;

    impl ShellRuns for Passes {
        fn run(&mut self, _run: ShellRun<'_>) -> ShellDone {
            ShellDone {
                end: ShellEnd::Exit(0),
                tail: Vec::new(),
            }
        }
    }

    /// An agent that spawns, says its session, and is stopped with the daemon;
    /// and what each of its runs was launched with.
    #[derive(Default)]
    struct Stopped {
        launched: Vec<AgentRun>,
    }

    impl AgentRuns for Stopped {
        fn run(&mut self, run: AgentRun, on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
            on(AgentSignal::Spawned);
            on(AgentSignal::Stream(
                pb_harness::claude_code::Signal::SessionStarted {
                    session: run.session.clone(),
                    version: "2.1.296".to_string(),
                },
            ));
            self.launched.push(run);
            AgentDone {
                end: ShellEnd::Stopped,
            }
        }
    }

    /// An agent that must never run.
    struct Never;

    impl AgentRuns for Never {
        fn run(&mut self, _run: AgentRun, _on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
            panic!("recovery doesn't launch a run");
        }
    }

    /// What a round does to the patch before it is carried.
    #[derive(Clone, Copy, PartialEq)]
    enum Before {
        Nothing,
        /// A person answers the open ask with Continue.
        Continue,
        /// A person pauses the patch, then resumes it.
        PauseResume,
        /// A person answers the open review ask with Changes.
        Changes,
        /// A person approves the open review ask.
        Approve,
    }

    /// One interactive step, carried in rounds, each with its own `agents`
    /// and what comes first; `live` takes the clients' commands while a run
    /// is live. The log at the end.
    fn carry_rounds(
        dir: &Path,
        rounds: Vec<(&mut dyn AgentRuns, Before)>,
        live: Option<&mut dyn LiveCommands>,
    ) -> (Vec<PatchEvent>, PathBuf) {
        carry_rounds_at(dir, None, rounds, live)
    }

    const INTERACTIVE: &str = "kind = \"agent\"\nharness = \"claude-code\"\nmode = \"interactive\"";
    const HEADLESS: &str = "kind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"";

    /// `carry_rounds` for a person whose home folder is `home`.
    fn carry_rounds_at(
        dir: &Path,
        home: Option<&Path>,
        rounds: Vec<(&mut dyn AgentRuns, Before)>,
        live: Option<&mut dyn LiveCommands>,
    ) -> (Vec<PatchEvent>, PathBuf) {
        carry_step_rounds(dir, home, (INTERACTIVE, &mut Passes), rounds, live)
    }

    /// `carry_rounds_at` for the one step `step` (TOML), its shell runs played by `shells`.
    fn carry_step_rounds(
        dir: &Path,
        home: Option<&Path>,
        (step, shells): (&str, &mut dyn ShellRuns),
        rounds: Vec<(&mut dyn AgentRuns, Before)>,
        mut live: Option<&mut dyn LiveCommands>,
    ) -> (Vec<PatchEvent>, PathBuf) {
        let repo = dir.join("repo");
        fs::create_dir(&repo).expect("repo");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=QA",
                "-c",
                "user.email=qa@patchbay.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "first",
            ],
        ] {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .expect("git");
            assert!(status.success());
        }
        let file = dir.join("one.toml");
        fs::write(
            &file,
            format!("name = \"One\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\n{step}\n"),
        )
        .expect("workflow");
        let workflow = load(&file).expect("valid workflow");
        let data = dir.join("data");
        let (git, clock, mut ids) = (GitCli, SystemClock, RandomIds);
        let patch = crate::carry::Ids::patch(&mut ids);
        let mut log = PatchLog::create(&data, patch).expect("log");
        let restore_points = RepoRestorePoints::of_patch(&data, patch);
        let name = PatchName::new("one").expect("name");
        let workdir = default_worktree_path(&data, &repo, &name);
        let open = PatchCommand::Open {
            patch,
            name: name.clone(),
            driver: Driver::Workflow(Box::new(workflow)),
            brief: Brief::new("qa".to_owned()),
            workdir: WorkdirSpec::Worktree {
                repo: repo.clone(),
                path: workdir.clone(),
            },
            branch: branch(&name),
            autonomy: Autonomy::Manual,
            by: pb_core::By::Person,
            parent: None,
            now: crate::carry::Clock::now(&clock),
        };
        let ending = Ending::new();
        let mut first = true;
        for (agents, before) in rounds {
            let mut carried = CarriedPatch::fold(&log).expect("fold");
            let mut sink = Quiet;
            let mut world = World {
                clock: &clock,
                ids: &mut ids,
                git: &git,
                restore_points: &restore_points,
                ending: &ending,
                shells: &mut *shells,
                agents,
                claude: Path::new("claude"),
                events: &mut sink,
                recordings: &Recordings::new(&data),
                run: None,
                live: live
                    .as_mut()
                    .map(|live| &mut **live as &mut dyn LiveCommands),
                data: &data,
                home,
            };
            if first {
                carried
                    .record(&mut log, &mut world, open.clone())
                    .expect("open");
                first = false;
            }
            if before == Before::PauseResume {
                for cmd in [
                    PatchCommand::Pause {
                        by: By::Person,
                        now: crate::carry::Clock::now(&clock),
                    },
                    PatchCommand::Resume {
                        by: By::Person,
                        now: crate::carry::Clock::now(&clock),
                    },
                ] {
                    carried.record(&mut log, &mut world, cmd).expect("pause");
                }
            }
            if before == Before::Continue {
                let ask = carried.open_asks().first().expect("an open ask").id;
                let answer = PatchCommand::Answer {
                    ask,
                    choice: None,
                    text: None,
                    action: Some(Action::Continue),
                    review: None,
                    next: crate::carry::Ids::ask(world.ids),
                    by: By::Person,
                    via: Via::Cli,
                    now: crate::carry::Clock::now(&clock),
                };
                carried
                    .record(&mut log, &mut world, answer)
                    .expect("answer");
            }
            if let Before::Changes | Before::Approve = before {
                let ask = carried.open_asks().first().expect("an open ask").id;
                let (review, text) = match before {
                    Before::Changes => (ReviewAnswer::Changes { fresh: false }, Some("rename X")),
                    _ => (ReviewAnswer::Approve, None),
                };
                let answer = PatchCommand::Answer {
                    ask,
                    choice: None,
                    text: text.map(str::to_string),
                    action: None,
                    review: Some(review),
                    next: crate::carry::Ids::ask(world.ids),
                    by: By::Person,
                    via: Via::Cli,
                    now: crate::carry::Clock::now(&clock),
                };
                carried
                    .record(&mut log, &mut world, answer)
                    .expect("answer");
            }
            let carried = carried.carry(&mut log, &mut world).expect("carry");
            assert!(matches!(carried, Carried::Waits(_) | Carried::Stopped));
        }
        (log.read().expect("the log"), workdir)
    }

    #[test]
    fn an_interactive_step_runs_in_a_terminal_and_is_recorded() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let rig = Rig::new();
        let environment = StepEnvironment::fixed(Vec::new());
        let hooks = Hooks {
            socket: dir.join("patchbayd.sock"),
            tokens: Box::new(Tokens(rig.calls.clone())),
        };
        let mut claude = TerminalClaude::new(
            &*rig.host,
            rig.runtime.handle().clone(),
            &environment,
            &rig.ending,
            hooks,
        );

        let (events, workdir) = thread::scope(|scope| {
            scope.spawn(|| {
                let (id, _) = spawned(&rig.host);
                let scene = Scene {
                    host: rig.host.clone(),
                    terminal: id,
                    calls: rig.calls.clone(),
                };
                scene.print("hello from claude\r\n");
                scene.ends_cleanly("prompt_input_exit");
            });
            carry_rounds(&dir, vec![(&mut claude, Before::Nothing)], None)
        });

        let (id, spec) = spawned(&rig.host);
        assert!(!spec.args.iter().any(|arg| arg == "-p"), "{:?}", spec.args);
        assert!(spec.args.iter().any(|arg| arg == "--session-id"));
        assert_eq!(spec.workdir, workdir);
        assert!(spec.env.iter().any(|(name, _)| name == "PATCHBAY_TOKEN"));
        let started = events.iter().find_map(|event| match event {
            PatchEvent::TerminalStarted { terminal, .. } => Some(*terminal),
            _ => None,
        });
        assert_eq!(started, Some(id));
        let recording = fs::read_to_string(dir.join(format!("data/recordings/{id}.pbrec")))
            .expect("a recording");
        let bytes: Vec<u8> = recording
            .lines()
            .filter_map(|line| serde_json::from_str::<pb_proto::RecordingLine>(line).ok())
            .filter(|line| !line.frame.bytes_b64.is_empty())
            .flat_map(|line| {
                base64::engine::general_purpose::STANDARD
                    .decode(line.frame.bytes_b64)
                    .expect("base64")
            })
            .collect();
        assert!(
            String::from_utf8_lossy(&bytes).contains("hello from claude"),
            "{recording}"
        );
    }

    #[test]
    fn mode_headless_still_runs_headless() {
        let rig = Rig::new();
        fs::create_dir(rig.cwd()).expect("workdir");
        let environment = StepEnvironment::fixed(Vec::new());
        let hooks = Hooks {
            socket: rig.home.path().join("patchbayd.sock"),
            tokens: Box::new(Tokens(rig.calls.clone())),
        };
        let mut claude = ClaudeRuns {
            headless: ForegroundClaude::new(&environment, &rig.ending),
            terminal: TerminalClaude::new(
                &*rig.host,
                rig.runtime.handle().clone(),
                &environment,
                &rig.ending,
                hooks,
            ),
            conductor: None,
        };
        let mut run = rig.run(&["-c", "exit 3"]);
        run.mode = StepMode::Headless;
        run.spec.program = PathBuf::from("/bin/sh");

        let done = claude.run(run, &mut |_| {});

        assert!(matches!(done.end, ShellEnd::Exit(3)), "{:?}", done.end);
        assert!(rig.host.calls().is_empty(), "{:?}", rig.host.calls());
    }

    /// The handoff file a run's terminal was told to write.
    fn handoff_of(spec: &pb_pty::TerminalSpec) -> PathBuf {
        spec.env
            .iter()
            .find_map(|(name, value)| (name == "PATCHBAY_HANDOFF").then(|| PathBuf::from(value)))
            .expect("the run has a handoff path")
    }

    /// Carries the one interactive step while `script` plays its terminal.
    fn carry_playing(dir: &Path, rig: &Rig, script: impl FnOnce(&Scene) + Send) -> Vec<PatchEvent> {
        carry_playing_within(dir, rig, conductor::TAKEN_WITHIN, script)
    }

    /// [`carry_playing`] with a session that has `within` to sit still.
    fn carry_playing_within(
        dir: &Path,
        rig: &Rig,
        within: Duration,
        script: impl FnOnce(&Scene) + Send,
    ) -> Vec<PatchEvent> {
        let environment = StepEnvironment::fixed(Vec::new());
        let hooks = Hooks {
            socket: dir.join("patchbayd.sock"),
            tokens: Box::new(Tokens(rig.calls.clone())),
        };
        let mut claude = TerminalClaude::new(
            &*rig.host,
            rig.runtime.handle().clone(),
            &environment,
            &rig.ending,
            hooks,
        )
        .with_taken_within(within);
        thread::scope(|scope| {
            scope.spawn(|| {
                let (id, _) = spawned(&rig.host);
                script(&Scene {
                    host: rig.host.clone(),
                    terminal: id,
                    calls: rig.calls.clone(),
                });
            });
            carry_rounds(dir, vec![(&mut claude, Before::Nothing)], None).0
        })
    }

    #[test]
    fn a_valid_stop_ends_an_interactive_workflow_step_and_its_terminal() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let rig = Rig::new();

        let events = carry_playing(&dir, &rig, |scene| {
            let (_, spec) = spawned(&scene.host);
            let handoff = handoff_of(&spec);
            fs::create_dir_all(handoff.parent().expect("a folder")).expect("folder");
            fs::write(&handoff, "## Summary\nDone.\n").expect("handoff");
            scene.print("all done\r\n");
            let reply = wait_for(scene.hook("stop", json!({})));
            assert_eq!(reply.expect("answered").reply, None, "the stop is let go");
            killed(&scene.host);
            scene
                .host
                .exit(&scene.terminal, ExitReport::Signal("HUP".to_string()));
        });

        let done = events.iter().find_map(|event| match event {
            PatchEvent::RunDone { outcome, .. } => Some(outcome.clone()),
            _ => None,
        });
        assert_eq!(done, Some(Some(pb_core::Outcome::Success)), "{events:#?}");
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, PatchEvent::RunExited { .. })),
            "a passed gate is a clean end: {events:#?}"
        );
        let (id, _) = spawned(&rig.host);
        let recording = dir.join(format!("data/recordings/{id}.pbrec"));
        let recording = fs::read_to_string(recording).expect("the recording stays");
        assert!(
            recording.contains(&base64::engine::general_purpose::STANDARD.encode("all done\r\n"))
        );
    }

    // What the repo's own `Stop` hooks make of a valid stop (#465).

    /// What the transcript says of a `Stop` whose hooks all let the turn end.
    fn stops_ran() -> Value {
        json!({"type": "system", "subtype": "stop_hook_summary",
               "preventedContinuation": false, "hookAdditionalContext": []})
    }

    /// Of a hook that blocked the `Stop`.
    fn hook_blocked() -> Value {
        json!({"type": "user", "isMeta": true, "hookFeedback": {"event": "Stop"}})
    }

    /// A workflow step's run whose handoff is valid, with a transcript to
    /// tell what became of its stops.
    struct Stops<'a> {
        scene: &'a Scene,
        handoff: PathBuf,
        transcript: PathBuf,
    }

    impl<'a> Stops<'a> {
        fn new(scene: &'a Scene, dir: &Path) -> Self {
            let (_, spec) = spawned(&scene.host);
            let handoff = handoff_of(&spec);
            fs::create_dir_all(handoff.parent().expect("a folder")).expect("folder");
            fs::write(&handoff, "## Summary\nDone.\n").expect("handoff");
            let transcript = dir.join("session.jsonl");
            fs::write(&transcript, "").expect("transcript");
            Self {
                scene,
                handoff,
                transcript,
            }
        }

        fn hook(&self, event: &str) -> Option<Value> {
            let payload = json!({"transcript_path": self.transcript});
            let answer = wait_for(self.scene.hook(event, payload));
            answer.expect("answered").reply
        }

        /// Appends `lines` to the transcript, stamped now.
        fn tells(&self, lines: &[Value]) {
            for line in lines {
                let mut line = line.clone();
                line["timestamp"] = json!(Timestamp::now().to_string());
                append(&self.transcript, &format!("{line}\n"));
            }
        }

        /// The terminal is still there once the run has looked at all it
        /// was told: two more round trips through its loop, a poll apart.
        fn keeps_its_terminal(&self) {
            self.hook("statusline");
            thread::sleep(TRANSCRIPT_POLL * 2);
            self.hook("statusline");
            self.hook("statusline");
            if was_killed(&self.scene.host) {
                // Ends the run, which a panic here would wait for.
                self.scene.exit(0);
                panic!("the terminal was ended");
            }
        }

        fn loses_its_terminal(&self) {
            let until = Instant::now() + PATIENCE;
            while !was_killed(&self.scene.host) {
                if Instant::now() > until {
                    self.scene.exit(0);
                    panic!("the terminal was never ended");
                }
                thread::sleep(Duration::from_millis(1));
            }
            self.scene
                .host
                .exit(&self.scene.terminal, ExitReport::Signal("HUP".to_string()));
        }
    }

    /// The outcome of the run that finished, and whether it exited instead.
    fn done_as(events: &[PatchEvent]) -> Option<pb_core::Outcome> {
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, PatchEvent::RunExited { .. })),
            "a passed gate is a clean end: {events:#?}"
        );
        events.iter().find_map(|event| match event {
            PatchEvent::RunDone { outcome, .. } => outcome.clone(),
            _ => None,
        })
    }

    #[test]
    fn a_step_the_repos_stop_hook_sends_on_keeps_its_terminal() {
        let mut goes_on = stops_ran();
        goes_on["hookAdditionalContext"] = json!(["run the tests too"]);
        // A hook that blocks, and one that gives the agent more.
        for sent_on in [vec![hook_blocked(), stops_ran()], vec![goes_on]] {
            let tmp = tempfile::tempdir().expect("temp dir");
            let dir = tmp.path().canonicalize().expect("canonical");
            let rig = Rig::new();

            let events = carry_playing(&dir, &rig, |scene| {
                let run = Stops::new(scene, &dir);
                assert_eq!(run.hook("stop"), None);
                run.tells(&sent_on);
                run.keeps_its_terminal();

                // The next stop is judged anew: this one is refused.
                fs::remove_file(&run.handoff).expect("removed");
                assert!(run.hook("stop").is_some());
                run.tells(&[stops_ran()]);
                run.keeps_its_terminal();
                scene.ends_cleanly("prompt_input_exit");
            });

            assert!(!was_killed(&rig.host), "{sent_on:#?}\n{events:#?}");
        }
    }

    /// What a forked skill leaves the main transcript: no summary of its
    /// `Stop` hooks and no duration.
    fn forked_output() -> Vec<Value> {
        vec![
            json!({"type": "user", "isMeta": true,
                   "message": {"role": "user", "content": "<local-command-caveat>"}}),
            json!({"type": "user",
                   "message": {"role": "user", "content": "<command-name>/inspect</command-name>"}}),
            json!({"type": "system", "subtype": "local_command",
                   "content": "<local-command-stdout>Done.</local-command-stdout>"}),
        ]
    }

    /// Plays the step's run, with `within` to sit still, after its valid stop.
    fn after_a_stop(within: Duration, script: impl FnOnce(&Stops<'_>) + Send) -> bool {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let rig = Rig::new();

        carry_playing_within(&dir, &rig, within, |scene| {
            let run = Stops::new(scene, &dir);
            assert_eq!(run.hook("stop"), None);
            script(&run);
        });

        was_killed(&rig.host)
    }

    #[test]
    fn a_step_whose_turn_was_a_forked_command_ends() {
        let ended = after_a_stop(conductor::TAKEN_WITHIN, |run| {
            run.tells(&forked_output());
            run.loses_its_terminal();
        });

        assert!(ended);
    }

    #[test]
    fn a_step_a_hook_blocks_after_a_forked_command_keeps_its_terminal() {
        let ended = after_a_stop(conductor::TAKEN_WITHIN, |run| {
            let mut told = forked_output();
            told.push(hook_blocked());
            run.tells(&told);
            run.keeps_its_terminal();
            run.scene.ends_cleanly("prompt_input_exit");
        });

        assert!(!ended);
    }

    const STILL: Duration = Duration::from_millis(600);

    #[test]
    fn a_step_ends_when_its_stopped_session_sits_idle() {
        let ended = after_a_stop(STILL, |run| {
            run.scene.print("\x1b]0;\u{2733} inspect\x07");
            run.loses_its_terminal();
        });

        assert!(ended);
    }

    #[test]
    fn a_step_keeps_its_terminal_while_a_stop_hook_runs() {
        let ended = after_a_stop(STILL, |run| {
            run.scene.print("\x1b]0;\u{25d0} inspect\x07");
            thread::sleep(STILL * 3);
            run.scene.ends_cleanly("prompt_input_exit");
        });

        assert!(!ended);
    }

    #[test]
    fn a_step_that_went_on_is_not_ended_for_sitting_idle() {
        let ended = after_a_stop(STILL, |run| {
            run.tells(&[hook_blocked(), stops_ran(), replied()]);
            run.scene.print("\x1b]0;\u{2733} inspect\x07");
            thread::sleep(STILL * 3);
            run.scene.ends_cleanly("prompt_input_exit");
        });

        assert!(!ended);
    }

    #[test]
    fn a_step_ends_once_no_stop_hook_sends_it_on() {
        let at_the_limit = json!({"type": "system", "subtype": "informational",
            "content": "A hook blocked the turn from ending 9 times in a row"});
        // At once, after a block, and after all the blocks a hook gets.
        let ends: [Vec<Vec<Value>>; 3] = [
            vec![vec![stops_ran()]],
            vec![vec![hook_blocked(), stops_ran()], vec![stops_ran()]],
            vec![vec![hook_blocked(), stops_ran(), at_the_limit]],
        ];
        for stops in ends {
            let tmp = tempfile::tempdir().expect("temp dir");
            let dir = tmp.path().canonicalize().expect("canonical");
            let rig = Rig::new();

            let events = carry_playing(&dir, &rig, |scene| {
                let run = Stops::new(scene, &dir);
                for told in &stops {
                    assert_eq!(run.hook("stop"), None);
                    // Its hooks still run.
                    run.keeps_its_terminal();
                    run.tells(told);
                }
                run.loses_its_terminal();
            });

            assert_eq!(done_as(&events), Some(pb_core::Outcome::Success));
        }
    }

    #[test]
    fn a_block_told_before_the_stop_is_heard_keeps_the_terminal() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let rig = Rig::new();

        carry_playing(&dir, &rig, |scene| {
            let run = Stops::new(scene, &dir);
            // The repo's hook was faster than Patchbay's.
            run.tells(&[hook_blocked()]);
            assert_eq!(run.hook("stop"), None);
            run.tells(&[stops_ran()]);
            run.keeps_its_terminal();
            scene.ends_cleanly("prompt_input_exit");
        });

        assert!(!was_killed(&rig.host));
    }

    #[test]
    fn an_interrupt_while_the_stop_hooks_run_keeps_the_terminal() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let rig = Rig::new();
        let interrupted = serde_json::from_str(include_str!(
            "../../pb-harness/tests/fixtures/claude-code/2.1.296/transcript-interrupted.json"
        ))
        .expect("a JSON fixture");

        carry_playing(&dir, &rig, |scene| {
            let run = Stops::new(scene, &dir);
            assert_eq!(run.hook("stop"), None);
            run.tells(&[interrupted]);
            run.keeps_its_terminal();
            scene.ends_cleanly("prompt_input_exit");
        });

        assert!(!was_killed(&rig.host));
    }

    /// A reply of the model's, which only a turn that goes on has.
    fn replied() -> Value {
        json!({"type": "assistant", "message": {"id": "msg_1", "model": "claude-opus-4-1",
               "content": [{"type": "text", "text": "On it."}],
               "usage": {"input_tokens": 1, "output_tokens": 1}}})
    }

    /// A reply an API error stands in for.
    fn api_failed() -> Value {
        json!({"type": "assistant", "isApiErrorMessage": true,
               "message": {"id": "msg_2", "model": "<synthetic>",
                           "content": [{"type": "text", "text": "API Error"}]}})
    }

    /// Claude Code 2.1.358 doesn't write a `stop_hook_summary` for every
    /// blocked stop: a first turn that waited for the network has none.
    #[test]
    fn qa_a_block_with_no_summary_says_nothing_of_the_next_stop() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let rig = Rig::new();

        let events = carry_playing(&dir, &rig, |scene| {
            let run = Stops::new(scene, &dir);
            // Patchbay's own gate refuses the first stop.
            let handoff = fs::read(&run.handoff).expect("read");
            fs::remove_file(&run.handoff).expect("removed");
            assert!(run.hook("stop").is_some());
            run.tells(&[hook_blocked(), replied()]);
            run.keeps_its_terminal();

            fs::write(&run.handoff, handoff).expect("handoff");
            assert_eq!(run.hook("stop"), None);
            run.tells(&[stops_ran()]);
            run.loses_its_terminal();
        });

        assert_eq!(done_as(&events), Some(pb_core::Outcome::Success));
    }

    #[test]
    fn qa_a_stop_that_passes_after_a_refused_one_ends_only_once_its_own_hooks_ran() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let rig = Rig::new();

        let events = carry_playing(&dir, &rig, |scene| {
            let run = Stops::new(scene, &dir);
            let handoff = fs::read(&run.handoff).expect("read");
            fs::remove_file(&run.handoff).expect("removed");
            assert!(run.hook("stop").is_some());
            // Written, and not read yet when the next stop comes.
            run.tells(&[hook_blocked(), stops_ran(), replied()]);
            fs::write(&run.handoff, handoff).expect("handoff");
            assert_eq!(run.hook("stop"), None);
            run.keeps_its_terminal();

            run.tells(&[stops_ran()]);
            run.loses_its_terminal();
        });

        assert_eq!(done_as(&events), Some(pb_core::Outcome::Success));
    }

    #[test]
    fn qa_a_sent_on_turn_that_is_cut_off_ends_with_the_next_clean_stop() {
        let interrupted: Value = serde_json::from_str(include_str!(
            "../../pb-harness/tests/fixtures/claude-code/2.1.296/transcript-interrupted.json"
        ))
        .expect("a JSON fixture");
        // Before the hooks all ran, and in the turn that went on.
        for cut_off in [
            vec![hook_blocked(), interrupted.clone()],
            vec![hook_blocked(), api_failed()],
            vec![hook_blocked(), stops_ran(), replied(), interrupted],
            vec![hook_blocked(), stops_ran(), api_failed()],
        ] {
            let tmp = tempfile::tempdir().expect("temp dir");
            let dir = tmp.path().canonicalize().expect("canonical");
            let rig = Rig::new();

            let events = carry_playing(&dir, &rig, |scene| {
                let run = Stops::new(scene, &dir);
                assert_eq!(run.hook("stop"), None);
                run.tells(&cut_off);
                run.keeps_its_terminal();

                // The person sends it on.
                run.tells(&[replied()]);
                assert_eq!(run.hook("stop"), None);
                run.keeps_its_terminal();
                run.tells(&[stops_ran()]);
                run.loses_its_terminal();
            });

            assert_eq!(done_as(&events), Some(pb_core::Outcome::Success));
        }
    }

    #[test]
    fn a_refused_stop_leaves_the_terminal_running() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let rig = Rig::new();

        carry_playing(&dir, &rig, |scene| {
            // No handoff yet: the gate refuses the stop.
            let reply = wait_for(scene.hook("stop", json!({})));
            let reply = reply.expect("answered").reply.expect("a reply");
            assert_eq!(reply["decision"], "block");
            scene.ends_cleanly("prompt_input_exit");
        });

        // The run took the program's own exit, so every kill check it made
        // came after the refusal.
        assert!(
            !was_killed(&rig.host),
            "a refused stop never ends the terminal"
        );
    }

    #[test]
    fn a_stop_let_go_without_a_valid_handoff_leaves_the_terminal_running() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let rig = Rig::new();

        let events = carry_playing(&dir, &rig, |scene| {
            // No handoff ever: the stops are refused until the blocks run out.
            let mut replies = Vec::new();
            for _ in 0..3 {
                let reply = wait_for(scene.hook("stop", json!({})));
                replies.push(reply.expect("answered").reply);
            }
            assert!(replies[0].is_some() && replies[1].is_some(), "{replies:?}");
            assert_eq!(replies[2], None, "the third stop is let go");
            scene.ends_cleanly("prompt_input_exit");
        });

        assert!(
            !was_killed(&rig.host),
            "a stop let go without a valid handoff never ends the terminal"
        );
        assert!(
            !events.iter().any(|event| matches!(
                event,
                PatchEvent::RunDone {
                    outcome: Some(pb_core::Outcome::Success),
                    ..
                }
            )),
            "{events:#?}"
        );
    }

    /// Whether the run killed its terminal.
    fn was_killed(host: &FakeHost) -> bool {
        host.calls()
            .iter()
            .any(|call| matches!(call, Call::Kill { .. }))
    }

    #[test]
    fn a_daemon_restart_ends_a_live_interactive_run_as_paused() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let mut before = Stopped::default();

        let (events, _) = carry_rounds(
            &dir,
            vec![
                (&mut before, Before::Nothing),
                (&mut Never, Before::Nothing),
            ],
            None,
        );

        let count = |is: fn(&PatchEvent) -> bool| events.iter().filter(|event| is(event)).count();
        assert_eq!(
            count(|e| matches!(e, PatchEvent::RunExited { .. })),
            1,
            "{events:#?}"
        );
        // No run was started to carry on: the one terminal is the first.
        assert_eq!(
            count(|e| matches!(e, PatchEvent::TerminalStarted { .. })),
            1
        );
        // The ask is the usual `exited` one, left open.
        assert!(
            events.iter().any(|event| matches!(
                event,
                PatchEvent::AskOpened {
                    why: Some(pb_core::Why::Exited),
                    ..
                }
            )),
            "{events:#?}"
        );
    }

    #[test]
    fn continue_after_a_restart_resumes_the_session() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let (mut before, mut after) = (Stopped::default(), Stopped::default());

        carry_rounds(
            &dir,
            vec![
                (&mut before, Before::Nothing),
                (&mut Never, Before::Nothing),
                (&mut after, Before::Continue),
            ],
            None,
        );

        let session = before.launched[0].session.as_str().to_string();
        let relaunch = after
            .launched
            .first()
            .expect("Continue launched the run again");
        assert_eq!(relaunch.mode, StepMode::Interactive);
        let args = &relaunch.spec.args;
        assert!(!args.iter().any(|arg| arg == "-p"), "{args:?}");
        let at = args
            .iter()
            .position(|arg| arg == "--resume")
            .expect("--resume");
        assert_eq!(args[at + 1], session);
    }

    /// A run stopped with the daemon as its agent waits for a background
    /// command: its session's transcript under `home` ends with that command.
    struct LostATask {
        home: PathBuf,
        stopped: Stopped,
    }

    impl AgentRuns for LostATask {
        fn run(&mut self, run: AgentRun, on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
            let transcript = transcript_path(&self.home, &run.spec.cwd, run.session.as_str());
            fs::create_dir_all(transcript.parent().expect("a folder")).expect("folder");
            let command = json!({"type": "assistant", "message": {"id": "m1", "model": "claude",
                "content": [{"type": "tool_use", "id": "t1", "name": "Bash",
                    "input": {"command": "sleep 600", "run_in_background": true}}]}});
            fs::write(&transcript, format!("{}{command}\n", user_line("start")))
                .expect("transcript");
            self.stopped.run(run, on)
        }
    }

    fn user_line(content: &str) -> String {
        format!(
            "{}\n",
            json!({"type": "user", "timestamp": Timestamp::now().to_string(),
                "message": {"role": "user", "content": content}})
        )
    }

    /// What came of a Continue in [`continue_in_a_terminal`].
    struct Continued {
        /// The log at the end.
        events: Vec<PatchEvent>,
        /// The arguments its terminal was started with.
        args: Vec<String>,
        /// Whether the terminal was ended within the time it was watched.
        ended: bool,
    }

    /// Continues a run the daemon's restart cut, in a real terminal runner whose
    /// session lost a background task: its transcript gets the lines of that
    /// once its terminal is up, then `appended`.
    fn continue_in_a_terminal(appended: &str, watched: Duration) -> Continued {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let home = dir.join("home");
        let rig = Rig::new();
        let environment = StepEnvironment::fixed(Vec::new());
        let hooks = Hooks {
            socket: dir.join("patchbayd.sock"),
            tokens: Box::new(Tokens(rig.calls.clone())),
        };
        let mut claude = TerminalClaude::new(
            &*rig.host,
            rig.runtime.handle().clone(),
            &environment,
            &rig.ending,
            hooks,
        )
        .with_home(Some(home.clone()))
        .with_taken_within(QA_WITHIN);
        let mut before = LostATask {
            home,
            stopped: Stopped::default(),
        };
        let transcript = || {
            let (_, spec) = spawned(&rig.host);
            let at = spec.args.iter().position(|arg| arg == "--resume");
            let session = &spec.args[at.expect("--resume") + 1];
            transcript_path(&dir.join("home"), &spec.workdir, session)
        };
        let killed = || {
            rig.host
                .calls()
                .iter()
                .any(|call| matches!(call, Call::Kill { .. }))
        };

        thread::scope(|scope| {
            let script = scope.spawn(|| {
                let (id, _) = spawned(&rig.host);
                append(&transcript(), &lost_task_lines());
                append(&transcript(), appended);
                let until = Instant::now() + watched;
                while !killed() && Instant::now() < until {
                    thread::sleep(Duration::from_millis(5));
                }
                let ended = killed();
                rig.host.exit(&id, ExitReport::Signal("HUP".to_string()));
                ended
            });
            let (events, _) = carry_rounds(
                &dir,
                vec![
                    (&mut before, Before::Nothing),
                    (&mut Never, Before::Nothing),
                    (&mut claude, Before::Continue),
                ],
                None,
            );
            Continued {
                events,
                args: spawned(&rig.host).1.args,
                ended: script.join().expect("the script"),
            }
        })
    }

    #[test]
    fn continue_after_a_restart_reaches_a_session_that_had_a_background_task() {
        let args = continue_in_a_terminal("", Duration::ZERO).args;

        assert_eq!(
            args[args.len() - 2..],
            [
                "--".to_string(),
                pb_harness::claude_code::CARRY_ON.to_string()
            ],
            "{args:?}"
        );
    }

    #[test]
    fn a_continued_run_that_takes_no_turn_is_not_shown_as_running() {
        let Continued { events, ended, .. } = continue_in_a_terminal("", PATIENCE);

        assert!(ended, "the idle terminal stayed");
        let continued = events
            .iter()
            .rposition(|event| matches!(event, PatchEvent::RunContinued { .. }))
            .expect("continued");
        let after = &events[continued..];
        assert!(
            after
                .iter()
                .any(|event| matches!(event, PatchEvent::RunExited { exit: None, .. })),
            "{events:#?}"
        );
        let asked = after.iter().find_map(|event| match event {
            PatchEvent::AskOpened {
                why: Some(pb_core::Why::Exited),
                text,
                ..
            } => Some(text.as_str()),
            _ => None,
        });
        assert!(
            asked.is_some_and(|text| text.contains("took no turn")),
            "the ask doesn't say why: {asked:?}"
        );
    }

    #[test]
    fn a_continued_run_that_takes_a_turn_is_left_running() {
        let line = user_line(pb_harness::claude_code::CARRY_ON);

        let ended = continue_in_a_terminal(&line, 2 * QA_WITHIN).ended;

        assert!(!ended, "a working session's terminal was ended");
    }

    /// A resumed session as `script` plays it, in a terminal runner that gives
    /// it [`QA_WITHIN`] to take a turn: `program` is launched with `message` on a
    /// transcript that ends with `before`.
    struct Resumed<'a> {
        program: Option<PathBuf>,
        message: &'a str,
        before: String,
    }

    impl Default for Resumed<'_> {
        fn default() -> Self {
            Self {
                program: None,
                message: pb_harness::claude_code::CARRY_ON,
                before: user_line("start"),
            }
        }
    }

    /// Long enough for a script thread that a loaded machine holds up.
    const QA_WITHIN: Duration = Duration::from_secs(2);

    impl Resumed<'_> {
        fn play(self, rig: &Rig, script: impl FnOnce(&Scene, &Path) + Send) -> ShellEnd {
            let session = rig.session.as_str().to_string();
            let transcript = transcript_path(rig.home.path(), &rig.cwd(), &session);
            fs::create_dir_all(transcript.parent().expect("a folder")).expect("folder");
            fs::write(&transcript, &self.before).expect("transcript");
            let mut run = rig.run(&["--resume", &session, "--", self.message]);
            if let Some(program) = self.program {
                run.spec.program = program;
            }
            let environment = StepEnvironment::fixed(Vec::new());
            let hooks = Hooks {
                socket: PathBuf::from("/tmp/patchbayd.sock"),
                tokens: Box::new(Tokens(rig.calls.clone())),
            };
            let mut claude = TerminalClaude::new(
                &*rig.host,
                rig.runtime.handle().clone(),
                &environment,
                &rig.ending,
                hooks,
            )
            .with_home(Some(rig.home.path().to_path_buf()))
            .with_typed(rig.typed.clone())
            .with_taken_within(QA_WITHIN);
            thread::scope(|scope| {
                scope.spawn(|| {
                    let (terminal, _) = spawned(&rig.host);
                    let scene = Scene {
                        host: rig.host.clone(),
                        terminal,
                        calls: rig.calls.clone(),
                    };
                    script(&scene, &transcript);
                });
                claude
                    .run(run, &mut |signal| {
                        if let AgentSignal::Hook(call) = signal {
                            let _ = call.reply.send(Ok(RunHookResult::new(None)));
                        }
                    })
                    .end
            })
        }
    }

    /// Whether the terminal was ended while its session drew, for twice the time
    /// a turn may take; then its program exits.
    fn ended_while_drawing(scene: &Scene) -> bool {
        draws(scene, 2 * QA_WITHIN);
        let ended = was_killed(&scene.host);
        scene
            .host
            .exit(&scene.terminal, ExitReport::Signal("HUP".to_string()));
        ended
    }

    /// Draws as Claude Code does at work, only faster, for `time` or until the
    /// terminal is ended.
    fn draws(scene: &Scene, time: Duration) {
        let until = Instant::now() + time;
        while !was_killed(&scene.host) && Instant::now() < until {
            scene.print(&"*".repeat(100));
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether the terminal was ended by twice the time a turn may take; then
    /// its program exits, so the run ends whatever the answer.
    fn qa_ended(scene: &Scene) -> bool {
        let until = Instant::now() + 2 * QA_WITHIN;
        while !was_killed(&scene.host) && Instant::now() < until {
            thread::sleep(Duration::from_millis(5));
        }
        let ended = was_killed(&scene.host);
        scene
            .host
            .exit(&scene.terminal, ExitReport::Signal("HUP".to_string()));
        ended
    }

    /// What Claude Code 2.1.358 writes as it resumes a session that lost a
    /// background task, before any message.
    fn lost_task_lines() -> String {
        let task = "<task-notification>\n<task-id>b</task-id>\n</task-notification>";
        [
            json!({"type": "queue-operation", "operation": "enqueue", "content": task}),
            json!({"type": "queue-operation", "operation": "dequeue"}),
            json!({"type": "assistant", "message": {"model": "<synthetic>",
                "content": [{"type": "text", "text": "No response requested."}]}}),
            json!({"type": "user", "message": {"role": "user", "content": task}}),
        ]
        .iter()
        .map(|line| format!("{line}\n"))
        .collect()
    }

    // Seen with Claude Code 2.1.358: `claude --resume <id> -- /compact` writes
    // no line for the command until the summary is there, which takes a long
    // session minutes.
    #[test]
    fn qa_a_continue_with_compact_is_not_ended_while_it_compacts() {
        let rig = Rig::new();
        let mut ended = None;
        let resumed = Resumed {
            message: "/compact",
            ..Resumed::default()
        };

        resumed.play(&rig, |scene, transcript| {
            append(transcript, &lost_task_lines());
            ended = Some(ended_while_drawing(scene));
        });

        assert_eq!(ended, Some(false), "ended a session that was compacting");
    }

    // As Claude Code 2.1.358 writes it: the message left the queue at once, and
    // its `user` line comes only when the person's own `SessionStart` hooks
    // are done.
    #[test]
    fn qa_a_message_held_by_a_session_start_hook_is_not_ended() {
        let rig = Rig::new();
        let mut ended = None;

        Resumed::default().play(&rig, |scene, transcript| {
            append(transcript, &lost_task_lines());
            for operation in ["enqueue", "dequeue"] {
                let line = json!({"type": "queue-operation", "operation": operation,
                    "timestamp": Timestamp::now().to_string()});
                append(transcript, &format!("{line}\n"));
            }
            ended = Some(ended_while_drawing(scene));
        });

        assert_eq!(ended, Some(false), "ended a session that has its message");
    }

    // Measured with Claude Code 2.1.358 behind a `SessionStart` hook, with
    // `prefersReducedMotion`: 531 bytes in 10 s, and 63 once at its prompt.
    #[test]
    fn a_session_with_reduced_motion_is_told_from_an_idle_one() {
        let start = Instant::now();
        let window = Duration::from_secs(10);
        let mut untaken = SitsStill::from(start, 3 * window);

        let mut idle_after = |windows: u32, drawn| {
            untaken.drawn = drawn;
            untaken.idle(start + windows * window)
        };

        assert!(!idle_after(1, 63), "its time isn't over");
        assert!(!idle_after(2, 63), "its time isn't over");
        assert!(!idle_after(3, 531), "it draws");
        assert!(!idle_after(4, 531), "it draws");
        assert!(idle_after(5, 63), "it is still");
    }

    /// Whether a session that wrote `output`, one write each, and then drew
    /// `drawn` bytes in every window is idle once its time is over.
    fn idle_after_writing(output: &[&[u8]], drawn: usize) -> bool {
        let start = Instant::now();
        let window = Duration::from_secs(10);
        let mut untaken = SitsStill::from(start, 3 * window);
        for bytes in output {
            untaken.shown(bytes);
        }
        [1, 2, 3].map(|windows| {
            untaken.drawn = drawn;
            untaken.idle(start + windows * window)
        })[2]
    }

    #[test]
    fn a_title_of_a_session_at_work_keeps_it_though_it_draws_little() {
        for title in ["\x1b]0;◐ Claude Code\x07", "\x1b]2;◑ Claude Code\x1b\\"] {
            assert!(!idle_after_writing(&[title.as_bytes()], 0), "{title:?}");
        }
    }

    #[test]
    fn the_last_title_decides() {
        let (work, prompt) = ("\x1b]0;◐ Claude Code\x07", "\x1b]0;✳ Claude Code\x07");

        assert!(idle_after_writing(
            &[work.as_bytes(), prompt.as_bytes()],
            9000
        ));
        assert!(!idle_after_writing(
            &[prompt.as_bytes(), work.as_bytes()],
            0
        ));
        assert!(!idle_after_writing(
            &[format!("{prompt}{work}").as_bytes()],
            0
        ));
    }

    #[test]
    fn a_title_split_anywhere_over_two_writes_is_read() {
        let title = "text\x1b]0;✳ Claude Code\x07text".as_bytes();

        for at in 0..=title.len() {
            let (first, second) = title.split_at(at);
            assert!(idle_after_writing(&[first, second], 9000), "split at {at}");
        }
    }

    // A dialog sets no title, nor does a person who turned them off.
    #[test]
    fn without_a_title_that_tells_what_it_draws_decides() {
        for output in [
            "",
            "✳ no title",
            "\x1b]0;my shell\x07",
            "\x1b]0;✳ Claude Code\x07\x1b]0;\x07",
            "\x1b]8;;✳\x07",
        ] {
            assert!(idle_after_writing(&[output.as_bytes()], 250), "{output:?}");
            assert!(!idle_after_writing(&[output.as_bytes()], 251), "{output:?}");
        }
    }

    #[test]
    fn a_session_that_stops_drawing_with_no_turn_is_ended() {
        let rig = Rig::new();
        let mut ended = (None, None);

        let end = Resumed::default().play(&rig, |scene, _| {
            draws(scene, QA_WITHIN * 3 / 2);
            ended.0 = Some(was_killed(&scene.host));
            // What Claude Code draws at an idle prompt in half a minute.
            scene.print(&"*".repeat(63));
            ended.1 = Some(qa_ended(scene));
        });

        assert_eq!(ended, (Some(false), Some(true)));
        assert!(matches!(end, ShellEnd::Unread(_)), "{end:?}");
    }

    // Measured with Claude Code 2.1.358 and `statusLine.refreshInterval: 1` in
    // the person's settings, which Patchbay's own `statusLine` doesn't undo: at
    // its prompt it draws 417 to 584 bytes in 10 s, as much as one at work with
    // `prefersReducedMotion`. Its title does tell them apart: `✳` at the prompt,
    // `◐` or `◑` behind a hook and while it compacts.
    #[test]
    fn qa_an_idle_session_whose_status_line_has_a_clock_is_ended() {
        let rig = Rig::new();
        let mut ended = None;

        Resumed::default().play(&rig, |scene, transcript| {
            append(transcript, &lost_task_lines());
            scene.print("\x1b]0;✳ Claude Code\x07");
            let until = Instant::now() + 3 * QA_WITHIN;
            let mut second = 0;
            while !was_killed(&scene.host) && Instant::now() < until {
                let path = json!({"transcript_path": transcript});
                let _ = wait_for(scene.hook("statusline", path));
                scene.print(&format!(
                    "\x1b[H\r\x1b[9C\x1b[47B\x1b[38;2;168;168;168m{}\x1b[39m\x1b[50;1H\x1b[46;3H",
                    second % 10
                ));
                second += 1;
                // A second, in a session that gets `QA_WITHIN` and not 30 s.
                thread::sleep(QA_WITHIN / 30);
            }
            ended = Some(was_killed(&scene.host));
            scene
                .host
                .exit(&scene.terminal, ExitReport::Signal("HUP".to_string()));
        });

        assert_eq!(ended, Some(true), "an idle session is shown as running");
    }

    #[test]
    fn qa_a_turn_that_came_late_keeps_a_session_that_then_sits_still() {
        let rig = Rig::new();
        let mut ended = None;

        Resumed::default().play(&rig, |scene, transcript| {
            draws(scene, QA_WITHIN * 3 / 2);
            append(transcript, &user_line("go on"));
            ended = Some(qa_ended(scene));
        });

        assert_eq!(ended, Some(false), "ended a session that took its turn");
    }

    #[test]
    fn qa_only_the_last_window_decides_and_the_limit_itself_is_idle() {
        let start = Instant::now();
        let window = Duration::from_secs(10);
        let idle = |drawn: [usize; 3]| {
            let mut untaken = SitsStill::from(start, 3 * window);
            let mut windows = 0;
            drawn.map(|bytes| {
                windows += 1;
                untaken.drawn = bytes;
                untaken.idle(start + windows * window)
            })
        };

        assert_eq!(idle([9000, 9000, IDLE_DRAWS]), [false, false, true]);
        assert_eq!(idle([0, 0, IDLE_DRAWS + 1]), [false, false, false]);
    }

    // Seen with Claude Code 2.1.358: while a person types at its prompt the
    // title stays `✳`, and each key redraws, about 1000 bytes in 10 s.
    #[test]
    fn qa_a_session_a_person_is_typing_into_is_not_ended() {
        let rig = Rig::new();
        let mut ended = None;

        Resumed::default().play(&rig, |scene, transcript| {
            append(transcript, &lost_task_lines());
            scene.print("\x1b]0;✳ Claude Code\x07");
            let until = Instant::now() + 2 * QA_WITHIN;
            while !was_killed(&scene.host) && Instant::now() < until {
                rig.typed.sent(scene.terminal, b"a");
                scene.print(&"a".repeat(40));
                thread::sleep(Duration::from_millis(20));
            }
            ended = Some(was_killed(&scene.host));
            scene
                .host
                .exit(&scene.terminal, ExitReport::Signal("HUP".to_string()));
        });

        assert_eq!(ended, Some(false), "ended while a person was typing");
    }

    /// Whether a session at its prompt is ended when a client sends it `input`
    /// once and then nothing more.
    fn ended_after_input(input: &str) -> bool {
        let rig = Rig::new();
        let mut ended = None;

        Resumed::default().play(&rig, |scene, _| {
            scene.print("\x1b]0;✳ Claude Code\x07");
            rig.typed.sent(scene.terminal, input.as_bytes());
            ended = Some(qa_ended(scene));
        });

        ended.expect("the script ran")
    }

    #[test]
    fn a_session_a_person_typed_into_once_is_not_ended_while_they_think() {
        assert!(!ended_after_input("a"));
    }

    #[test]
    fn a_session_that_only_got_a_focus_report_is_ended() {
        assert!(ended_after_input("\x1b[I"));
    }

    // The titles Claude Code 2.1.358 sets as it starts behind a hook, between
    // other sequences, one byte a write.
    #[test]
    fn qa_the_titles_of_a_start_behind_a_hook_are_read_byte_by_byte() {
        let start = "\x1b[?2004h\x1b]0;Claude Code\x07\x1b]0;✳ Claude Code\x07\x1b[2J\
            \x1b]8;;https://a.b\x1b\\link\x1b]8;;\x1b\\\x1b]0;◐ Claude Code\x07";
        let done = format!("{start}\x1b[H\x1b]0;✳ Claude Code\x1b\\\x1b]9;4;0;\x07");
        let bytes = |text: &str| -> Vec<Vec<u8>> { text.bytes().map(|b| vec![b]).collect() };

        for (text, idle) in [(start, false), (done.as_str(), true)] {
            let bytes = bytes(text);
            let writes: Vec<&[u8]> = bytes.iter().map(Vec::as_slice).collect();
            assert_eq!(idle_after_writing(&writes, 0), idle, "few bytes drawn");
            assert_eq!(idle_after_writing(&writes, 9000), idle, "many bytes drawn");
        }
    }

    #[test]
    fn qa_a_slow_version_check_does_not_count_against_the_session() {
        let rig = Rig::new();
        let program = rig.home.path().join("claude");
        let slow = QA_WITHIN.as_secs() + 1;
        let script = format!("sleep {slow}\necho '2.1.358 (Claude Code)'\n");
        program::write(&program, script).expect("program");
        let mut ended = None;
        let resumed = Resumed {
            program: Some(program),
            ..Resumed::default()
        };

        resumed.play(&rig, |scene, transcript| {
            append(transcript, &user_line("go on"));
            ended = Some(qa_ended(scene));
        });

        assert_eq!(ended, Some(false), "ended before its time was over");
    }

    #[test]
    fn qa_what_a_resume_writes_and_a_statusline_are_no_turn() {
        let rig = Rig::new();
        let mut ended = None;

        let end = Resumed::default().play(&rig, |scene, transcript| {
            append(transcript, &lost_task_lines());
            let path = json!({"transcript_path": transcript});
            let _ = wait_for(scene.hook("statusline", path));
            ended = Some(qa_ended(scene));
        });

        assert_eq!(ended, Some(true), "an idle session stayed");
        assert!(matches!(end, ShellEnd::Unread(_)), "{end:?}");
    }

    #[test]
    fn qa_a_stop_or_a_permission_shows_a_turn_the_transcript_does_not() {
        for event in ["stop", "permission-request"] {
            let rig = Rig::new();
            let mut ended = None;

            Resumed::default().play(&rig, |scene, _| {
                let _ = wait_for(scene.hook(event, json!({})));
                ended = Some(qa_ended(scene));
            });

            assert_eq!(ended, Some(false), "{event}");
        }
    }

    #[test]
    fn qa_a_message_after_a_line_the_restart_cut_is_a_turn() {
        let rig = Rig::new();
        let mut ended = None;
        let resumed = Resumed {
            before: format!("{}{{\"type\":\"assis", user_line("start")),
            ..Resumed::default()
        };

        resumed.play(&rig, |scene, transcript| {
            append(transcript, &user_line("go on"));
            ended = Some(qa_ended(scene));
        });

        assert_eq!(ended, Some(false));
    }

    #[test]
    fn qa_a_message_after_a_clear_is_a_turn() {
        let rig = Rig::new();
        let mut ended = None;

        Resumed::default().play(&rig, |scene, transcript| {
            let cleared = transcript.with_file_name("another.jsonl");
            append(&cleared, &user_line("something else"));
            let path = json!({"transcript_path": cleared});
            let _ = wait_for(scene.hook("statusline", path));
            ended = Some(qa_ended(scene));
        });

        assert_eq!(ended, Some(false));
    }

    #[test]
    fn qa_an_idle_session_the_daemon_stops_with_is_stopped_not_exited() {
        let rig = Rig::new();

        let end = Resumed::default().play(&rig, |scene, _| {
            until("the idle terminal is ended", || was_killed(&scene.host));
            rig.ending.end_for_close();
            scene
                .host
                .exit(&scene.terminal, ExitReport::Signal("HUP".to_string()));
        });

        assert!(matches!(end, ShellEnd::Stopped), "{end:?}");
    }

    #[test]
    fn pause_then_resume_continues_an_interactive_session() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let (mut before, mut after) = (Stopped::default(), Stopped::default());

        let (events, _) = carry_rounds(
            &dir,
            vec![
                (&mut before, Before::Nothing),
                (&mut after, Before::PauseResume),
            ],
            None,
        );

        let session = before.launched[0].session.as_str().to_string();
        let relaunch = after.launched.first().expect("Resume carried the run on");
        assert_eq!(relaunch.mode, StepMode::Interactive);
        let args = &relaunch.spec.args;
        let at = args
            .iter()
            .position(|arg| arg == "--resume")
            .expect("--resume");
        assert_eq!(args[at + 1], session);
        // Patchbay answered the exit's ask itself: nobody was asked.
        assert!(
            events.iter().any(|event| matches!(
                event,
                PatchEvent::Answered {
                    by: By::Patchbay,
                    ..
                }
            )),
            "{events:#?}"
        );
    }

    /// A person who allows every permission ask the queue is told of.
    #[derive(Default)]
    struct Allows {
        waiting: Vec<LiveAnswer>,
        answered: Vec<pb_core::AskId>,
    }

    impl LiveCommands for Allows {
        fn answers(
            &mut self,
            record: &mut dyn FnMut(
                LiveAnswer,
            )
                -> anyhow::Result<Result<Vec<pb_proto::AskView>, Refused>>,
        ) -> anyhow::Result<()> {
            for answer in self.waiting.drain(..) {
                let ask = answer.ask;
                if record(answer)?.is_ok() {
                    self.answered.push(ask);
                }
            }
            Ok(())
        }

        fn asks_changed(&mut self, asks: Vec<pb_proto::AskView>) {
            for ask in asks {
                if ask.kind == pb_core::AskKind::Permission && !self.answered.contains(&ask.id) {
                    self.waiting.push(LiveAnswer {
                        by: By::Person,
                        ask: ask.id,
                        choice: Some("allow".to_string()),
                        text: None,
                        acts: false,
                        review: None,
                        via: Via::Cli,
                    });
                }
            }
        }
    }

    #[test]
    fn a_permission_ask_from_an_interactive_run_answers_through_the_queue() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let rig = Rig::new();
        let environment = StepEnvironment::fixed(Vec::new());
        let hooks = Hooks {
            socket: dir.join("patchbayd.sock"),
            tokens: Box::new(Tokens(rig.calls.clone())),
        };
        let mut claude = TerminalClaude::new(
            &*rig.host,
            rig.runtime.handle().clone(),
            &environment,
            &rig.ending,
            hooks,
        );
        let mut person = Allows::default();

        let (events, reply) = thread::scope(|scope| {
            let script = scope.spawn(|| {
                let (id, _) = spawned(&rig.host);
                let scene = Scene {
                    host: rig.host.clone(),
                    terminal: id,
                    calls: rig.calls.clone(),
                };
                let reply = wait_for(scene.hook(
                    "permission-request",
                    json!({"session_id": "s", "tool_name": "Bash",
                        "tool_input": {"command": "ls"}, "cwd": "/work",
                        "permission_mode": "default"}),
                ));
                scene.ends_cleanly("other");
                reply
            });
            let (events, _) = carry_rounds(
                &dir,
                vec![(&mut claude, Before::Nothing)],
                Some(&mut person),
            );
            (events, script.join().expect("script"))
        });

        let opened = events.iter().find_map(|event| match event {
            PatchEvent::AskOpened {
                ask,
                kind: pb_core::AskKind::Permission,
                ..
            } => Some(*ask),
            _ => None,
        });
        let opened = opened.expect("a permission ask in the queue");
        assert_eq!(person.answered, [opened]);
        let reply = reply.expect("no error").reply.expect("a decision");
        assert_eq!(
            reply["hookSpecificOutput"]["decision"]["behavior"], "allow",
            "{reply}"
        );
    }

    // ── interrupts ───────────────────────────────────────────────────────

    const INTERRUPTED: &str = include_str!(
        "../../pb-harness/tests/fixtures/claude-code/2.1.296/transcript-interrupted.json"
    );
    const INTERRUPTED_FOR_TOOL_USE: &str = include_str!(
        "../../pb-harness/tests/fixtures/claude-code/2.1.296/transcript-interrupted-for-tool-use.json"
    );

    /// A fixture as one transcript line, stamped `at` if given.
    fn interrupt_line(fixture: &str, at: Option<Timestamp>) -> String {
        let mut value: Value = serde_json::from_str(fixture).expect("a JSON fixture");
        if let Some(at) = at {
            value["timestamp"] = at.to_string().into();
        }
        format!("{value}\n")
    }

    fn append(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("transcript")
            .write_all(text.as_bytes())
            .expect("append");
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let until = Instant::now() + PATIENCE;
        while !done() {
            assert!(Instant::now() < until, "never: {what}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// The clients of a live run: what they send it, and the asks it told of.
    #[derive(Default, Clone)]
    struct Desk {
        interrupts: Arc<Mutex<Vec<LiveInterrupt>>>,
        asks: Arc<Mutex<Vec<pb_proto::AskView>>>,
        answers: Arc<Mutex<Vec<LiveAnswer>>>,
        /// What each answer taken was told: recorded, or why not.
        told: Arc<Mutex<Vec<Result<(), String>>>>,
    }

    impl Desk {
        /// The open review ask, as the queue last told it.
        fn review_ask(&self) -> Option<pb_proto::AskView> {
            self.asks
                .lock()
                .expect("lock")
                .iter()
                .find(|ask| ask.kind == pb_core::AskKind::Review)
                .cloned()
        }

        /// `ask.answer` of the open review ask, once taken and told.
        fn review(&self, review: ReviewAnswer, text: Option<&str>) -> Result<(), String> {
            self.review_via(review, text, Via::Cli)
        }

        fn review_via(
            &self,
            review: ReviewAnswer,
            text: Option<&str>,
            via: Via,
        ) -> Result<(), String> {
            let ask = self.review_ask().expect("a review ask").id;
            let told = self.told.lock().expect("lock").len();
            self.answers.lock().expect("lock").push(LiveAnswer {
                ask,
                acts: false,
                review: Some(review),
                choice: None,
                text: text.map(str::to_string),
                by: By::Person,
                via,
            });
            until("the answer", || {
                self.told.lock().expect("lock").len() > told
            });
            self.told.lock().expect("lock")[told].clone()
        }

        /// `patch.interrupt` through `via`; the receiver gets the client's result.
        fn interrupt(
            &self,
            run: Option<&str>,
            via: Via,
        ) -> oneshot::Receiver<Result<(), pb_proto::RpcError>> {
            self.interrupt_by(By::Person, run, via)
        }

        /// The same, asked by `by`.
        fn interrupt_by(
            &self,
            by: By,
            run: Option<&str>,
            via: Via,
        ) -> oneshot::Receiver<Result<(), pb_proto::RpcError>> {
            let (reply, answer) = oneshot::channel();
            self.interrupts.lock().expect("lock").push(LiveInterrupt {
                by,
                run: run.map(|run| run.parse().expect("a run key")),
                via,
                reply,
            });
            answer
        }

        fn permission_ask(&self) -> Option<pb_proto::AskView> {
            self.asks
                .lock()
                .expect("lock")
                .iter()
                .find(|ask| ask.kind == pb_core::AskKind::Permission)
                .cloned()
        }

        fn has_permission_ask(&self) -> bool {
            self.permission_ask().is_some()
        }
    }

    impl LiveCommands for Desk {
        fn answers(
            &mut self,
            record: &mut dyn FnMut(
                LiveAnswer,
            )
                -> anyhow::Result<Result<Vec<pb_proto::AskView>, Refused>>,
        ) -> anyhow::Result<()> {
            let waiting = std::mem::take(&mut *self.answers.lock().expect("lock"));
            for answer in waiting {
                let told = match record(answer)? {
                    Ok(open) => {
                        self.asks_changed(open);
                        Ok(())
                    }
                    Err(Refused::Because(why)) => Err(why),
                    Err(Refused::Closed(ask)) => Err(format!("{ask} is closed")),
                };
                self.told.lock().expect("lock").push(told);
            }
            Ok(())
        }

        fn interrupts(&mut self) -> Vec<LiveInterrupt> {
            std::mem::take(&mut *self.interrupts.lock().expect("lock"))
        }

        fn asks_changed(&mut self, asks: Vec<pb_proto::AskView>) {
            *self.asks.lock().expect("lock") = asks;
        }
    }

    /// The interactive step's run, as a script plays it.
    struct Playing<'a> {
        scene: &'a Scene,
        desk: Desk,
        dir: &'a Path,
        /// Where Claude Code writes the run's transcript.
        transcript: PathBuf,
        /// The run's `$PATCHBAY_HANDOFF`.
        handoff: PathBuf,
    }

    impl Playing<'_> {
        /// How often the log has an event of this type now.
        fn logged(&self, kind: &str) -> usize {
            let Ok(patches) = fs::read_dir(self.dir.join("data/patches")) else {
                return 0;
            };
            patches
                .filter_map(|patch| fs::read_to_string(patch.ok()?.path().join("log.jsonl")).ok())
                .flat_map(|log| {
                    log.lines()
                        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                        .collect::<Vec<_>>()
                })
                .filter(|event| event["type"] == kind)
                .count()
        }

        /// A permission request, once its ask is in the queue.
        fn ask_permission(&self) -> oneshot::Receiver<Result<RunHookResult, pb_proto::RpcError>> {
            let hook = self.permission_request();
            until("a permission ask", || self.desk.has_permission_ask());
            hook
        }

        /// Returns once the live run had a moment (a tick) after this call.
        fn a_moment(&self) {
            for _ in 0..2 {
                let _ = wait_for(self.scene.hook("statusline", json!({})));
            }
        }
    }

    /// Ends the run of a script that panicked, with no session resumed after
    /// it, so its test fails rather than waits for ever.
    struct EndsOnPanic<'a>(&'a Scene, &'a Ending);

    impl Drop for EndsOnPanic<'_> {
        fn drop(&mut self) {
            if thread::panicking() {
                self.1.end();
                self.0.exit(1);
            }
        }
    }

    /// Carries the one interactive step with a desk of clients while `script`
    /// plays its terminal. The log at the end.
    fn carry_live(
        dir: &Path,
        rig: &Rig,
        script: impl FnOnce(&Playing<'_>) + Send,
    ) -> Vec<PatchEvent> {
        carry_live_step(dir, rig, INTERACTIVE, script)
    }

    /// `carry_live` for the one step `step` (TOML).
    fn carry_live_step(
        dir: &Path,
        rig: &Rig,
        step: &str,
        script: impl FnOnce(&Playing<'_>) + Send,
    ) -> Vec<PatchEvent> {
        carry_live_on(dir, rig, &*rig.host, step, script)
    }

    /// `carry_live_step` with its terminals on `host`, which the rig's is
    /// behind.
    fn carry_live_on(
        dir: &Path,
        rig: &Rig,
        host: &dyn TerminalHost,
        step: &str,
        script: impl FnOnce(&Playing<'_>) + Send,
    ) -> Vec<PatchEvent> {
        let environment = StepEnvironment::fixed(Vec::new());
        let hooks = Hooks {
            socket: dir.join("patchbayd.sock"),
            tokens: Box::new(Tokens(rig.calls.clone())),
        };
        let mut claude = TerminalClaude::new(
            host,
            rig.runtime.handle().clone(),
            &environment,
            &rig.ending,
            hooks,
        )
        .with_home(Some(rig.home.path().to_path_buf()))
        .with_taken_within(rig.within)
        .with_typed(rig.typed.clone());
        let desk = Desk::default();
        let mut clients = desk.clone();
        thread::scope(|scope| {
            let script = scope.spawn(|| {
                let (id, spec) = spawned(&rig.host);
                let scene = Scene {
                    host: rig.host.clone(),
                    terminal: id,
                    calls: rig.calls.clone(),
                };
                let at = spec
                    .args
                    .iter()
                    .position(|arg| arg == "--session-id")
                    .expect("--session-id");
                let _ends = EndsOnPanic(&scene, &rig.ending);
                script(&Playing {
                    scene: &scene,
                    desk,
                    dir,
                    transcript: transcript_path(rig.home.path(), &spec.workdir, &spec.args[at + 1]),
                    handoff: handoff_of(&spec),
                });
            });
            let (events, _) = carry_step_rounds(
                dir,
                None,
                (step, &mut Passes),
                vec![(&mut claude, Before::Nothing)],
                Some(&mut clients),
            );
            script.join().expect("script");
            events
        })
    }

    // ── a reviewed run (D46) ─────────────────────────────────────────────

    const REVIEWED: &str = "kind = \"agent\"\nharness = \"claude-code\"\nmode = \"interactive\"\nreview = { by = \"human\" }";

    impl Playing<'_> {
        /// Writes the handoff and stops; the stop is let go.
        fn stops(&self, summary: &str) {
            fs::create_dir_all(self.handoff.parent().expect("a folder")).expect("folder");
            fs::write(&self.handoff, format!("## Summary\n{summary}\n")).expect("handoff");
            let reply = wait_for(self.scene.hook("stop", json!({})));
            assert_eq!(reply.expect("answered").reply, None, "the stop is let go");
        }
    }

    impl Playing<'_> {
        /// Claude Code takes `prompt`: its `UserPromptSubmit` fires.
        fn takes(&self, prompt: &str) {
            let reply = wait_for(
                self.scene
                    .hook("user-prompt-submit", json!({"prompt": prompt})),
            );
            assert_eq!(reply.expect("answered").reply, None, "nothing is added");
        }

        /// Stops, then gets Changes whose comments Claude Code hasn't taken yet.
        fn comments_wait(&self) {
            self.stops("Done.");
            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(self.desk.review(changes, Some("rename X")), Ok(()));
            until("typed", || written(&self.scene.host).len() >= 2);
        }

        /// Claude Code asks permission for a tool; the reply is what it waits on.
        fn permission_request(
            &self,
        ) -> oneshot::Receiver<Result<RunHookResult, pb_proto::RpcError>> {
            self.scene.hook(
                "permission-request",
                json!({"session_id": "s", "tool_name": "Bash",
                    "tool_input": {"command": "ls"}, "cwd": "/work",
                    "permission_mode": "default"}),
            )
        }
    }

    fn enters(host: &FakeHost) -> usize {
        written(host).iter().filter(|bytes| *bytes == b"\r").count()
    }

    fn resumed_with_the_comments(host: &FakeHost, first: TerminalId) -> TerminalId {
        let mut relaunch = None;
        until("the session resumed", || {
            relaunch = host.calls().into_iter().find_map(|call| match call {
                Call::Spawn { id, spec } if id != first => Some((id, spec)),
                _ => None,
            });
            relaunch.is_some()
        });
        let (second, spec) = relaunch.expect("a second terminal");
        // Ended first: an assertion that fails leaves no run waiting.
        host.exit(&second, ExitReport::Code(1));
        assert!(spec.args.iter().any(|arg| arg == "--resume"), "{spec:?}");
        assert!(
            spec.args.iter().any(|arg| arg.contains("rename X")),
            "{spec:?}"
        );
        second
    }

    #[test]
    fn changes_claude_never_took_are_sent_again() {
        let (_tmp, dir) = carried_dir();
        let mut rig = Rig::new();
        rig.within = Duration::from_secs(3);

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));

            until("Enter pressed again", || enters(&run.scene.host) == 2);
            assert_eq!(run.logged("TerminalStarted"), 1, "not taken yet");
            run.dies_killed();
            resumed_with_the_comments(&run.scene.host, run.scene.terminal);
        });
    }

    // `/model` opens a picker and fires no hook: an Enter would pick from it.
    #[test]
    fn changes_that_are_a_command_get_no_second_enter() {
        let (_tmp, dir) = carried_dir();
        let mut rig = Rig::new();
        rig.within = Duration::from_secs(3);

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("/model rename X")), Ok(()));

            run.dies_killed();
            assert_eq!(enters(&run.scene.host), 1, "an Enter would pick a model");
            resumed_with_the_comments(&run.scene.host, run.scene.terminal);
        });
    }

    #[test]
    fn changes_count_once_claude_took_them() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            until("typed", || written(&run.scene.host).len() == 2);
            run.a_moment();
            assert_eq!(run.logged("TerminalStarted"), 1, "not taken yet");

            run.takes("rename X");

            until("the run live again", || run.logged("TerminalStarted") == 2);
            run.scene.exit(1);
        });
    }

    #[test]
    fn a_background_tasks_notification_is_not_the_comments_taken() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            until("typed", || written(&run.scene.host).len() == 2);

            run.takes("<task-notification>\n<task-id>b</task-id>");

            run.a_moment();
            assert_eq!(run.logged("TerminalStarted"), 1, "not taken yet");
            run.takes("rename X");
            until("the run live again", || run.logged("TerminalStarted") == 2);
            run.scene.exit(1);
        });
    }

    #[test]
    fn no_enter_is_pressed_while_a_permission_is_asked_for() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.comments_wait();
            let _hook = run.permission_request();
            // A tool that ran beside it answers nothing.
            let _ran = run.scene.hook("post-tool-use", json!({}));

            run.dies_killed();
            assert_eq!(enters(&run.scene.host), 1, "an Enter would grant it");
            resumed_with_the_comments(&run.scene.host, run.scene.terminal);
        });
    }

    // They see the dialog, and what is in the input box is theirs to send.
    #[test]
    fn a_terminal_a_person_types_into_is_left_to_them() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.comments_wait();
            rig.typed.sent(run.scene.terminal, b"and");
            let _hook = run.permission_request();
            run.a_moment();

            assert_eq!(enters(&run.scene.host), 1, "their draft stays theirs");
            assert!(!was_killed(&run.scene.host));
            run.takes("rename Xand");
            until("the run live again", || run.logged("TerminalStarted") == 2);
            run.scene.exit(1);
        });
    }

    #[test]
    fn a_message_in_the_session_tab_counts_a_reviewed_run_as_working() {
        use crate::carry::agent::running;
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            until("idle", || running() == 0);

            run.takes("one more thing");

            assert_eq!(running(), 1, "claude works again");
            run.stops("Did that.");
            until("idle again", || running() == 0);
            run.scene.exit(1);
        });
    }

    #[test]
    fn a_reviewed_run_interrupted_in_the_session_tab_idles_again() {
        use crate::carry::agent::running;
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            until("idle", || running() == 0);
            run.takes("one more thing");
            assert_eq!(running(), 1, "claude works again");

            append(
                &run.transcript,
                &interrupt_line(INTERRUPTED, Some(Timestamp::now())),
            );

            until("idle again", || running() == 0);
            run.scene.exit(1);
        });
    }

    // Esc with a message queued: Claude Code goes on with that one at once,
    // and its hook is heard before the interrupt's line is read.
    #[test]
    fn a_message_after_the_interrupt_keeps_a_reviewed_run_working() {
        use crate::carry::agent::running;
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let interrupted = Timestamp::now();
            run.takes("one more thing");
            append(
                &run.transcript,
                &interrupt_line(INTERRUPTED, Some(interrupted)),
            );

            until("the line read", || run.logged("Interrupted") == 1);
            run.a_moment();
            assert_eq!(running(), 1, "claude works on the message");
            run.scene.exit(1);
        });
    }

    // ── qa: comments that wait to be taken (#510) ────────────────────────

    // A turn of Claude Code's own (a background task ended) can ask while the
    // comments' Enter was lost. The run isn't live, so the queue can't show it.
    #[test]
    fn qa_a_permission_asked_while_the_comments_wait_resumes_with_them() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.comments_wait();
            run.takes("<task-notification>\n<task-id>b</task-id>");
            let _hook = run.permission_request();

            run.dies_killed();
            resumed_with_the_comments(&run.scene.host, run.scene.terminal);
        });

        assert_eq!(exits(&events), 1, "only the second terminal's");
    }

    // A client's interrupt, not a person's typing: nobody has to be at the
    // terminal to send what is in its input box.
    #[test]
    fn qa_an_interrupt_while_the_comments_wait_doesnt_strand_the_run() {
        let (_tmp, dir) = carried_dir();
        let mut rig = Rig::new();
        rig.within = Duration::from_secs(1);

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.comments_wait();
            let told = wait_for(run.desk.interrupt(Some("p1/work#1"), Via::Cli));
            assert!(told.is_ok(), "{told:?}");

            run.dies_killed();
            resumed_with_the_comments(&run.scene.host, run.scene.terminal);
        });
    }

    #[test]
    fn qa_a_terminal_that_ends_while_the_comments_wait_resumes_with_them() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.comments_wait();
            run.scene.exit(1);
            resumed_with_the_comments(&run.scene.host, run.scene.terminal);
        });

        assert_eq!(
            count(&events, |e| matches!(e, PatchEvent::RunContinued { .. })),
            1
        );
        assert_eq!(exits(&events), 1, "only the second terminal's");
    }

    #[test]
    fn qa_comments_taken_as_the_program_exits_are_not_sent_twice() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.comments_wait();
            let _hook = run
                .scene
                .hook("user-prompt-submit", json!({"prompt": "rename X"}));
            run.scene.exit(1);
        });

        let spawns = rig
            .host
            .calls()
            .into_iter()
            .filter(|call| matches!(call, Call::Spawn { .. }))
            .count();
        assert_eq!((spawns, exits(&events)), (1, 1), "{events:#?}");
    }

    #[test]
    fn qa_a_stop_while_the_comments_wait_neither_takes_them_nor_asks_again() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.comments_wait();
            run.stops("The turn before.");
            run.a_moment();
            assert_eq!(run.logged("TerminalStarted"), 1, "not taken");
            assert!(run.desk.review_ask().is_none());
            assert!(!was_killed(&run.scene.host));

            run.takes("rename X");
            until("live again", || run.logged("TerminalStarted") == 2);
            run.stops("Renamed.");
            until("asked again", || run.desk.review_ask().is_some());
            assert_eq!(run.desk.review(ReviewAnswer::Approve, None), Ok(()));
            run.dies_killed();
        });
    }

    #[test]
    fn qa_a_draft_from_before_changes_doesnt_keep_the_comments_waiting() {
        let (_tmp, dir) = carried_dir();
        let mut rig = Rig::new();
        rig.within = Duration::from_secs(1);

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            rig.typed.sent(run.scene.terminal, b"a draft");
            run.comments_wait();
            run.dies_killed();
            resumed_with_the_comments(&run.scene.host, run.scene.terminal);
        });
    }

    #[test]
    fn qa_messages_under_review_count_the_run_once() {
        use crate::carry::agent::running;
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.takes("before any review");
            assert_eq!(running(), 1, "counted since its start");
            run.stops("Done.");
            until("idle", || running() == 0);
            run.takes("one");
            run.takes("two");
            assert_eq!(running(), 1);
            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            until("typed", || written(&run.scene.host).len() == 2);
            run.takes("rename X");
            until("live again", || run.logged("TerminalStarted") == 2);
            assert_eq!(running(), 1);
            run.stops("Renamed.");
            until("idle again", || running() == 0);
            run.scene.exit(1);
        });
        assert_eq!(running(), 0);
    }

    // The question's hook is let go, the session resumed, and what the resumed
    // one asks reaches the queue: only the first terminal's dialog was unseen.
    #[test]
    fn qa_a_question_while_the_comments_wait_resumes_and_the_next_ask_is_queued() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.comments_wait();
            let question = run.scene.hook(
                "question",
                json!({"session_id": "s", "tool_name": "AskUserQuestion",
                    "tool_input": {"questions": [{"question": "Which?", "header": "Which",
                        "multiSelect": false, "options": [
                            {"label": "A", "description": "a"},
                            {"label": "B", "description": "b"}]}]}}),
            );
            assert_eq!(wait_for(question).expect("answered").reply, None);
            run.dies_killed();

            let mut second = None;
            until("the session resumed", || {
                second = rig.host.calls().into_iter().find_map(|call| match call {
                    Call::Spawn { id, .. } if id != run.scene.terminal => Some(id),
                    _ => None,
                });
                second.is_some()
            });
            until("live again", || run.logged("TerminalStarted") == 2);
            let resumed = Scene {
                host: rig.host.clone(),
                terminal: second.expect("a second terminal"),
                calls: rig.calls.clone(),
            };
            let _ends = EndsOnPanic(&resumed, &rig.ending);
            let _hook = run.ask_permission();
            resumed.exit(1);
        });

        assert_eq!(exits(&events), 1, "{events:#?}");
    }

    // The Enter was lost and a client interrupts: the next Enter still sends
    // the comments, in the same terminal, and the run goes on to its review.
    #[test]
    fn qa_an_enter_after_an_interrupt_still_sends_the_comments() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.comments_wait();
            for _ in 0..2 {
                let told = wait_for(run.desk.interrupt(None, Via::Cli));
                assert!(told.is_ok(), "{told:?}");
            }
            until("Enter pressed again", || enters(&run.scene.host) == 2);
            let last = written(&run.scene.host).pop();
            assert_eq!(last.as_deref(), Some(b"\r".as_slice()));

            run.takes("rename X");
            until("live again", || run.logged("TerminalStarted") == 2);
            assert!(!was_killed(&run.scene.host));
            run.stops("Renamed.");
            until("asked again", || run.desk.review_ask().is_some());
            run.scene.exit(1);
        });
    }

    // Interrupted under review by a client, in a tool use: idle once, then
    // Changes, a message and a stop count it as any other run.
    #[test]
    fn qa_a_clients_interrupt_under_review_idles_the_run_until_its_changes() {
        use crate::carry::agent::running;
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            until("idle", || running() == 0);
            run.takes("one more thing");
            let _hook = run.ask_permission();
            let told = wait_for(run.desk.interrupt(None, Via::App));
            assert!(told.is_ok(), "{told:?}");
            let line = interrupt_line(INTERRUPTED_FOR_TOOL_USE, Some(Timestamp::now()));
            append(&run.transcript, &line);
            until("idle again", || running() == 0);
            until("the permission closed", || !run.desk.has_permission_ask());
            assert!(run.desk.review_ask().is_some(), "still to be reviewed");

            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            until("Enter", || enters(&run.scene.host) == 1);
            assert_eq!(running(), 0, "not taken yet");
            run.takes("rename X");
            until("live again", || run.logged("TerminalStarted") == 2);
            assert_eq!(running(), 1);
            // The first interrupt's line, once more, is not this turn's.
            append(&run.transcript, &line);
            run.a_moment();
            assert_eq!(running(), 1);
            run.stops("Renamed.");
            until("idle at last", || running() == 0);
            run.scene.exit(1);
        });
        assert_eq!(running(), 0);
    }

    // A permission is in the queue under review (a message in the Session tab
    // asked it), and the person answers the review first.
    #[test]
    fn qa_changes_with_a_permission_already_in_the_queue_dont_answer_it() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            run.takes("one more thing");
            let _hook = run.ask_permission();
            let changes = ReviewAnswer::Changes { fresh: false };
            let told = run.desk.review(changes, Some("rename X"));
            assert!(told.is_err_and(|why| why.contains("answer that first")));
            run.a_moment();
            assert_eq!(enters(&run.scene.host), 0, "an Enter would grant it");

            // Answered, it is no reason to give up on the comments.
            let permission = run.desk.permission_ask().expect("still open").id;
            assert_eq!(run.chooses(permission, "deny"), Ok(()));
            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            until("Enter", || enters(&run.scene.host) == 1);
            run.a_moment();
            assert!(!was_killed(&run.scene.host));
            run.takes("rename X");
            until("live again", || run.logged("TerminalStarted") == 2);
            run.scene.exit(1);
        });
    }

    /// Changes whose comments wait as the daemon stops, then the patch carried
    /// again with `before` done first: what it launches, and the log.
    fn qa_cut_while_the_comments_wait(before: Before) -> (Stopped, Vec<PatchEvent>) {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();
        let environment = StepEnvironment::fixed(Vec::new());
        let hooks = Hooks {
            socket: dir.join("patchbayd.sock"),
            tokens: Box::new(Tokens(rig.calls.clone())),
        };
        let mut claude = TerminalClaude::new(
            &*rig.host,
            rig.runtime.handle().clone(),
            &environment,
            &rig.ending,
            hooks,
        );
        let desk = Desk::default();
        let mut clients = desk.clone();
        let mut after = Stopped::default();
        let events = thread::scope(|scope| {
            scope.spawn(|| {
                let (id, spec) = spawned(&rig.host);
                let scene = Scene {
                    host: rig.host.clone(),
                    terminal: id,
                    calls: rig.calls.clone(),
                };
                let _ends = EndsOnPanic(&scene, &rig.ending);
                let run = Playing {
                    scene: &scene,
                    desk,
                    dir: &dir,
                    transcript: PathBuf::new(),
                    handoff: handoff_of(&spec),
                };
                run.comments_wait();
                let _ = rig.ending.end();
                run.dies_killed();
            });
            let rounds: Vec<(&mut dyn AgentRuns, Before)> =
                vec![(&mut claude, Before::Nothing), (&mut after, before)];
            carry_step_rounds(
                &dir,
                None,
                (REVIEWED, &mut Passes),
                rounds,
                Some(&mut clients),
            )
            .0
        });
        (after, events)
    }

    #[test]
    fn qa_a_restart_or_a_pause_while_the_comments_wait_resumes_with_them() {
        for before in [Before::Nothing, Before::PauseResume] {
            let (after, events) = qa_cut_while_the_comments_wait(before);

            let relaunch = after.launched.first().expect("the session resumed");
            let args = &relaunch.spec.args;
            assert!(args.iter().any(|arg| arg == "--resume"), "{args:?}");
            assert!(args.iter().any(|arg| arg.contains("rename X")), "{args:?}");
            assert_eq!(exits(&events), 0, "{events:#?}");
        }
    }

    fn count(events: &[PatchEvent], is: impl Fn(&PatchEvent) -> bool) -> usize {
        events.iter().filter(|event| is(event)).count()
    }

    fn done_outcomes(events: &[PatchEvent]) -> Vec<Option<pb_core::Outcome>> {
        events
            .iter()
            .filter_map(|event| match event {
                PatchEvent::RunDone { outcome, .. } => Some(outcome.clone()),
                _ => None,
            })
            .collect()
    }

    fn review_points(events: &[PatchEvent]) -> Vec<Option<pb_core::CommitSha>> {
        events
            .iter()
            .filter_map(|event| match event {
                PatchEvent::ReviewRequested { restore_point, .. } => Some(restore_point.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_reviewed_runs_terminal_stays_open_while_its_review_ask_is_open() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");

            run.a_moment();
            assert!(run.desk.review_ask().is_some(), "the queue has the ask");
            assert_eq!(run.logged("ReviewRequested"), 1);
            assert_eq!(run.logged("RunDone") + run.logged("RunExited"), 0);
            assert!(!was_killed(&run.scene.host));
            run.scene.ends_cleanly("other");
        });

        let points = review_points(&events);
        assert!(points[0].is_some(), "the diff has an end: {events:#?}");
    }

    #[test]
    fn a_later_stop_refreshes_the_review_ask_on_the_asks_topic() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let first = run.desk.review_ask().expect("an ask");
            assert_eq!(first.revision, 1);
            fs::write(
                run.handoff.parent().expect("folder").join("../../new.rs"),
                "x",
            )
            .expect("a change");

            run.stops("Done again.");

            let second = run.desk.review_ask().expect("an ask");
            assert_eq!((second.id, second.revision), (first.id, 2));
            run.scene.ends_cleanly("other");
        });

        let points = review_points(&events);
        assert_eq!(points.len(), 2);
        assert_ne!(points[0], points[1], "the later stop's tree");
    }

    #[test]
    fn approve_ends_the_reviewed_run_and_closes_its_terminal() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");

            assert_eq!(run.desk.review(ReviewAnswer::Approve, None), Ok(()));

            killed(&run.scene.host);
            run.scene
                .host
                .exit(&run.scene.terminal, ExitReport::Signal("HUP".to_string()));
        });

        assert_eq!(done_outcomes(&events), [Some(pb_core::Outcome::Success)]);
        assert_eq!(
            count(&events, |e| matches!(e, PatchEvent::RunExited { .. })),
            0
        );
        let done = events.iter().find_map(|event| match event {
            PatchEvent::RunDone { restore_point, .. } => Some(restore_point.clone()),
            _ => None,
        });
        assert_eq!(done, review_points(&events).pop());
    }

    #[test]
    fn changes_types_the_comments_into_the_live_terminal() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");

            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));

            until("the comments typed", || {
                written(&run.scene.host) == [b"\x1b[200~rename X\x1b[201~".to_vec(), b"\r".to_vec()]
            });
            run.takes("rename X");
            until("the run live again", || run.logged("TerminalStarted") == 2);
            assert!(run.desk.review_ask().is_none());
            assert!(!was_killed(&run.scene.host));
            run.stops("Renamed.");
            assert!(run.desk.review_ask().is_some(), "review again");
            assert_eq!(run.desk.review(ReviewAnswer::Approve, None), Ok(()));
            killed(&run.scene.host);
            run.scene
                .host
                .exit(&run.scene.terminal, ExitReport::Signal("HUP".to_string()));
        });

        let terminals: Vec<TerminalId> = events
            .iter()
            .filter_map(|event| match event {
                PatchEvent::TerminalStarted { terminal, .. } => Some(*terminal),
                _ => None,
            })
            .collect();
        assert_eq!(terminals, [terminals[0]; 2], "the same terminal");
        assert_eq!(done_outcomes(&events), [Some(pb_core::Outcome::Success)]);
    }

    #[test]
    fn changes_wait_for_an_open_permission_ask() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let hook = run.ask_permission();

            let changes = ReviewAnswer::Changes { fresh: false };
            let refused = run.desk.review(changes, Some("rename X"));

            assert!(refused.is_err(), "{refused:?}");
            assert!(written(&run.scene.host).is_empty(), "nothing typed");
            run.scene.ends_cleanly("other");
            drop(hook);
        });

        assert_eq!(
            count(&events, |e| matches!(e, PatchEvent::RunContinued { .. })),
            0
        );
    }

    /// A terminal whose input can't be written.
    struct Deaf<'a>(&'a FakeHost);

    impl TerminalHost for Deaf<'_> {
        fn spawn(
            &self,
            id: TerminalId,
            spec: TerminalSpec,
        ) -> Result<pb_pty::Subscription, pb_pty::Error> {
            self.0.spawn(id, spec)
        }

        fn subscribe(&self, id: &TerminalId) -> Result<pb_pty::Subscription, pb_pty::Error> {
            self.0.subscribe(id)
        }

        fn write(&self, id: &TerminalId, _bytes: &[u8]) -> Result<(), pb_pty::Error> {
            Err(pb_pty::Error::Ended(*id))
        }

        fn resize(&self, id: &TerminalId, size: TerminalSize) -> Result<(), pb_pty::Error> {
            self.0.resize(id, size)
        }

        fn kill(&self, id: &TerminalId) -> Result<(), pb_pty::Error> {
            self.0.kill(id)
        }
    }

    #[test]
    fn comments_that_cant_be_typed_resume_the_session() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_on(&dir, &rig, &Deaf(&rig.host), REVIEWED, |run| {
            run.stops("Done.");
            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            run.dies_killed();

            let mut relaunch = None;
            until("the session resumed", || {
                relaunch = run
                    .scene
                    .host
                    .calls()
                    .into_iter()
                    .find_map(|call| match call {
                        Call::Spawn { id, spec } if id != run.scene.terminal => Some((id, spec)),
                        _ => None,
                    });
                relaunch.is_some()
            });
            let (second, spec) = relaunch.expect("a second terminal");
            // Ended first: an assertion that fails leaves no run waiting.
            run.scene.host.exit(&second, ExitReport::Code(1));
            assert!(spec.args.iter().any(|arg| arg == "--resume"), "{spec:?}");
            assert!(
                spec.args.iter().any(|arg| arg.contains("rename X")),
                "{spec:?}"
            );
        });

        assert_eq!(
            count(&events, |e| matches!(e, PatchEvent::RunContinued { .. })),
            1
        );
    }

    #[test]
    fn changes_typed_in_the_terminal_leave_it_open() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let changes = ReviewAnswer::Changes { fresh: false };
            let told = run
                .desk
                .review_via(changes, Some("rename X"), Via::Terminal);
            assert_eq!(told, Ok(()));

            run.a_moment();
            assert!(!was_killed(&run.scene.host), "the run goes on");
            assert!(written(&run.scene.host).is_empty(), "typed already");
            run.stops("Renamed.");
            assert_eq!(run.desk.review(ReviewAnswer::Approve, None), Ok(()));
            run.dies_killed();
        });

        assert_eq!(done_outcomes(&events), [Some(pb_core::Outcome::Success)]);
    }

    /// Counts across the process: nextest gives each test its own.
    #[test]
    fn a_run_under_review_leaves_its_cores_to_the_others() {
        use crate::carry::agent::running;
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            assert_eq!(running(), 1, "working");
            run.stops("Done.");
            until("idle", || running() == 0);

            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            run.takes("rename X");
            until("working again", || running() == 1);
            run.stops("Renamed.");
            until("idle again", || running() == 0);
            run.scene.exit(1);
        });

        assert_eq!(running(), 0);
    }

    /// Counts across the process: nextest gives each test its own.
    #[test]
    fn a_stop_blocked_under_review_counts_the_run_as_working_until_one_is_let_go() {
        use crate::carry::agent::running;
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            until("idle", || running() == 0);

            fs::remove_file(&run.handoff).expect("remove");
            for _ in 0..2 {
                let reply = wait_for(run.scene.hook("stop", json!({})));
                assert!(reply.expect("answered").reply.is_some(), "blocked");
                assert_eq!(running(), 1, "claude goes on");
            }
            let reply = wait_for(run.scene.hook("stop", json!({})));
            assert_eq!(reply.expect("answered").reply, None, "out of blocks");
            until("idle again", || running() == 0);
            run.scene.exit(1);
        });

        assert_eq!(running(), 0);
    }

    /// One reviewed run that stops, then `ends` how its terminal does; then the
    /// patch is carried again by `after`, with `before` done first.
    fn reviewed_then(
        dir: &Path,
        rig: &Rig,
        ends: impl FnOnce(&Scene) + Send,
        (after, before): (&mut impl AgentRuns, Before),
    ) -> Vec<PatchEvent> {
        let environment = StepEnvironment::fixed(Vec::new());
        let hooks = Hooks {
            socket: dir.join("patchbayd.sock"),
            tokens: Box::new(Tokens(rig.calls.clone())),
        };
        let mut claude = TerminalClaude::new(
            &*rig.host,
            rig.runtime.handle().clone(),
            &environment,
            &rig.ending,
            hooks,
        );
        let rounds: Vec<(&mut dyn AgentRuns, Before)> =
            vec![(&mut claude, Before::Nothing), (after, before)];
        thread::scope(|scope| {
            scope.spawn(|| {
                let (id, spec) = spawned(&rig.host);
                let scene = Scene {
                    host: rig.host.clone(),
                    terminal: id,
                    calls: rig.calls.clone(),
                };
                let _ends = EndsOnPanic(&scene, &rig.ending);
                let handoff = handoff_of(&spec);
                fs::create_dir_all(handoff.parent().expect("a folder")).expect("folder");
                fs::write(&handoff, "## Summary\nDone.\n").expect("handoff");
                let reply = wait_for(scene.hook("stop", json!({})));
                assert_eq!(reply.expect("answered").reply, None);
                ends(&scene);
            });
            carry_step_rounds(dir, None, (REVIEWED, &mut Passes), rounds, None).0
        })
    }

    #[test]
    fn changes_after_the_terminal_ended_resumes_the_session() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();
        let mut after = Stopped::default();

        let events = reviewed_then(
            &dir,
            &rig,
            |scene| scene.ends_cleanly("prompt_input_exit"),
            (&mut after, Before::Changes),
        );

        let relaunch = after.launched.first().expect("the session resumed");
        let args = &relaunch.spec.args;
        assert!(args.iter().any(|arg| arg == "--resume"), "{args:?}");
        assert!(args.iter().any(|arg| arg.contains("rename X")), "{args:?}");
        assert_eq!(
            count(&events, |e| matches!(e, PatchEvent::RunContinued { .. })),
            1
        );
    }

    #[test]
    fn a_reviewed_run_whose_terminal_ends_keeps_its_review_ask() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = reviewed_then(
            &dir,
            &rig,
            |scene| scene.exit(1),
            (&mut Never, Before::Approve),
        );

        assert_eq!(
            count(&events, |e| matches!(e, PatchEvent::AskOpened { .. })),
            1,
            "only the review ask: {events:#?}"
        );
        assert_eq!(review_points(&events).len(), 1, "what the stop held");
        let exited = events.iter().find_map(|event| match event {
            PatchEvent::RunExited { restore_point, .. } => Some(restore_point.clone()),
            _ => None,
        });
        assert_eq!(exited, review_points(&events).pop(), "{events:#?}");
        assert_eq!(done_outcomes(&events), [Some(pb_core::Outcome::Success)]);
    }

    #[test]
    fn a_restart_keeps_the_reviews_end_point() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = reviewed_then(
            &dir,
            &rig,
            |scene| {
                let _ = rig.ending.end();
                killed(&scene.host);
                scene
                    .host
                    .exit(&scene.terminal, ExitReport::Signal("HUP".to_string()));
            },
            (&mut Never, Before::Nothing),
        );

        let exited = events.iter().find_map(|event| match event {
            PatchEvent::RunExited { restore_point, .. } => Some(restore_point.clone()),
            _ => None,
        });
        assert_eq!(exited, review_points(&events).pop(), "{events:#?}");
        assert_eq!(
            count(&events, |e| matches!(e, PatchEvent::AskOpened { .. })),
            1
        );
    }

    // ── qa: a reviewed run (D46) ─────────────────────────────────────────

    const QA_ROUNDS: &str = "kind = \"agent\"\nharness = \"claude-code\"\nmode = \"interactive\"\nreview = { by = \"human\", rounds = 1 }";

    impl Playing<'_> {
        /// The terminal's program ends as a kill leaves it.
        fn dies_killed(&self) {
            killed(&self.scene.host);
            self.scene
                .host
                .exit(&self.scene.terminal, ExitReport::Signal("HUP".to_string()));
        }

        /// `ask.answer` of `ask` with a choice, once taken and told.
        fn chooses(&self, ask: pb_core::AskId, choice: &str) -> Result<(), String> {
            let told = self.desk.told.lock().expect("lock").len();
            self.desk.answers.lock().expect("lock").push(LiveAnswer {
                ask,
                acts: false,
                review: None,
                choice: Some(choice.to_string()),
                text: None,
                by: By::Person,
                via: Via::Cli,
            });
            until("the answer", || {
                self.desk.told.lock().expect("lock").len() > told
            });
            self.desk.told.lock().expect("lock")[told].clone()
        }
    }

    fn exits(events: &[PatchEvent]) -> usize {
        count(events, |e| matches!(e, PatchEvent::RunExited { .. }))
    }

    fn asks_opened(events: &[PatchEvent]) -> usize {
        count(events, |e| matches!(e, PatchEvent::AskOpened { .. }))
    }

    #[test]
    fn qa_a_stop_with_a_permission_open_leaves_no_ask_nobody_can_answer() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let hook = run.ask_permission();
            run.stops("Done, a background agent still asks.");
            run.a_moment();

            let listed = run.desk.asks.lock().expect("lock").clone();
            for ask in listed
                .iter()
                .filter(|ask| ask.kind == pb_core::AskKind::Permission)
            {
                assert_eq!(run.chooses(ask.id, "allow"), Ok(()), "a listed ask");
            }
            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            // An exit before that resumes the session, in a terminal this
            // script doesn't play.
            until("typed", || written(&run.scene.host).len() == 2);
            run.takes("rename X");
            drop(hook);
            run.scene.exit(1);
        });
    }

    #[test]
    fn changes_wait_for_a_permission_open_across_a_stop_and_then_are_typed() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let hook = run.ask_permission();
            run.stops("Done, a background agent still asks.");
            let changes = ReviewAnswer::Changes { fresh: false };

            assert!(run.desk.review(changes, Some("rename X")).is_err());
            assert!(written(&run.scene.host).is_empty(), "nothing typed");

            let ask = run.desk.permission_ask().expect("still listed").id;
            assert_eq!(run.chooses(ask, "allow"), Ok(()));
            let reply = wait_for(hook).expect("answered").reply.expect("a decision");
            assert_eq!(
                reply["hookSpecificOutput"]["decision"]["behavior"], "allow",
                "{reply}"
            );
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            until("typed", || written(&run.scene.host).len() == 2);
            run.takes("rename X");
            run.scene.exit(1);
        });
    }

    #[test]
    fn qa_hooks_after_approve_change_nothing() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            assert_eq!(run.desk.review(ReviewAnswer::Approve, None), Ok(()));
            killed(&run.scene.host);
            run.stops("Too late.");
            let late = run.scene.hook(
                "permission-request",
                json!({"session_id": "s", "tool_name": "Bash",
                    "tool_input": {"command": "ls"}, "cwd": "/work",
                    "permission_mode": "default"}),
            );
            assert_eq!(wait_for(late).expect("answered").reply, None);
            run.dies_killed();
        });

        assert_eq!(done_outcomes(&events), [Some(pb_core::Outcome::Success)]);
        assert_eq!(review_points(&events).len(), 1);
        // The review and what the finished phase opens, if anything.
        assert_eq!(
            count(&events, |e| matches!(
                e,
                PatchEvent::AskOpened {
                    kind: pb_core::AskKind::Permission,
                    ..
                }
            )),
            0
        );
        assert_eq!(exits(&events), 0);
    }

    #[test]
    fn qa_approve_with_a_permission_open_lets_its_hook_go() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let hook = run.ask_permission();
            assert_eq!(run.desk.review(ReviewAnswer::Approve, None), Ok(()));
            assert_eq!(wait_for(hook).expect("answered").reply, None);
            assert!(!run.desk.has_permission_ask());
            run.dies_killed();
        });

        assert_eq!(done_outcomes(&events), [Some(pb_core::Outcome::Success)]);
    }

    #[test]
    fn qa_changes_after_a_permission_is_answered_are_typed() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let hook = run.ask_permission();
            let ask = run
                .desk
                .asks
                .lock()
                .expect("lock")
                .iter()
                .find(|ask| ask.kind == pb_core::AskKind::Permission)
                .expect("listed")
                .id;
            assert_eq!(run.chooses(ask, "allow"), Ok(()));
            let _ = wait_for(hook);
            assert!(run.desk.review_ask().is_some(), "the review stands");
            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            until("typed", || written(&run.scene.host).len() == 2);
            run.takes("rename X");
            run.scene.exit(1);
        });
    }

    #[test]
    fn qa_a_second_answer_to_the_review_is_refused() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let stale = run.desk.review_ask().expect("an ask");
            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            run.takes("rename X");
            until("live again", || run.logged("TerminalStarted") == 2);
            run.desk.asks.lock().expect("lock").push(stale);
            assert!(run.desk.review(ReviewAnswer::Approve, None).is_err());
            run.a_moment();
            assert!(!was_killed(&run.scene.host));
            run.stops("Renamed.");
            assert_eq!(run.desk.review(ReviewAnswer::Approve, None), Ok(()));
            run.dies_killed();
        });

        assert_eq!(done_outcomes(&events), [Some(pb_core::Outcome::Success)]);
    }

    #[test]
    fn qa_an_answer_that_doesnt_fit_leaves_the_review_open() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let ask = run.desk.review_ask().expect("an ask").id;
            let changes = ReviewAnswer::Changes { fresh: false };
            assert!(run.desk.review(changes, None).is_err(), "no comments");
            assert!(run.chooses(ask, "allow").is_err(), "a permission's choice");
            assert!(run.desk.review_ask().is_some());
            assert!(!was_killed(&run.scene.host));
            assert!(written(&run.scene.host).is_empty());
            run.scene.exit(1);
        });

        assert_eq!(
            count(&events, |e| matches!(e, PatchEvent::Answered { .. })),
            0
        );
    }

    #[test]
    fn qa_changes_past_the_rounds_end_the_run_and_its_terminal() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, QA_ROUNDS, |run| {
            let changes = ReviewAnswer::Changes { fresh: false };
            run.stops("Done.");
            assert_eq!(run.desk.review(changes, Some("one")), Ok(()));
            run.takes("rename X");
            until("live again", || run.logged("TerminalStarted") == 2);
            run.stops("Done again.");
            assert_eq!(run.desk.review(changes, Some("two")), Ok(()));
            run.dies_killed();
            assert_eq!(written(&run.scene.host).len(), 2, "only the first typed");
        });

        assert_eq!(done_outcomes(&events), [Some(pb_core::Outcome::Changes)]);
        assert_eq!(exits(&events), 0);
    }

    #[test]
    fn qa_an_invalid_stop_under_review_is_blocked_and_the_review_stands() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            fs::remove_file(&run.handoff).expect("remove");
            for _ in 0..2 {
                let reply = wait_for(run.scene.hook("stop", json!({})));
                assert!(reply.expect("answered").reply.is_some(), "blocked");
            }
            let reply = wait_for(run.scene.hook("stop", json!({})));
            assert_eq!(reply.expect("answered").reply, None, "out of blocks");
            run.a_moment();
            assert!(!was_killed(&run.scene.host));
            assert_eq!(run.desk.review(ReviewAnswer::Approve, None), Ok(()));
            run.dies_killed();
        });

        assert_eq!(done_outcomes(&events), [Some(pb_core::Outcome::Success)]);
    }

    /// A reviewed run cut by the daemon's stop with its review open.
    fn qa_cut_then(before: Before, after: &mut impl AgentRuns) -> Vec<PatchEvent> {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();
        reviewed_then(
            &dir,
            &rig,
            |scene| {
                let _ = rig.ending.end();
                killed(&scene.host);
                scene
                    .host
                    .exit(&scene.terminal, ExitReport::Signal("HUP".to_string()));
            },
            (after, before),
        )
    }

    #[test]
    fn qa_pause_and_resume_under_review_keep_the_ask_and_start_nothing() {
        let events = qa_cut_then(Before::PauseResume, &mut Never);

        assert_eq!((asks_opened(&events), exits(&events)), (1, 1));
        assert_eq!(
            count(&events, |e| matches!(e, PatchEvent::Answered { .. })),
            0
        );
    }

    // The answer comes before the carry saw that the terminal is gone, as
    // one that starts a paused patch's actor does.
    #[test]
    fn qa_changes_before_the_dead_terminal_is_noticed_resume_the_session() {
        let mut after = Stopped::default();
        let events = qa_cut_then(Before::Changes, &mut after);

        let args = &after.launched.first().expect("resumed").spec.args;
        assert!(args.iter().any(|arg| arg == "--resume"), "{args:?}");
        assert!(args.iter().any(|arg| arg.contains("rename X")), "{args:?}");
        assert_eq!(asks_opened(&events), 1, "{events:#?}");
    }

    #[test]
    fn qa_approve_before_the_dead_terminal_is_noticed_finishes_the_run() {
        let events = qa_cut_then(Before::Approve, &mut Never);

        assert_eq!(done_outcomes(&events), [Some(pb_core::Outcome::Success)]);
        assert_eq!(exits(&events), 0);
    }

    #[test]
    fn qa_exit_under_review_opens_nothing_more() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            run.scene.exit(0);
        });

        // /exit under review: no second review, no `exited` ask.
        assert_eq!(review_points(&events).len(), 1);
        assert_eq!((asks_opened(&events), exits(&events)), (1, 1));
    }

    // qa recheck: a harness ask left open across a stop.

    /// The asks the log at its end leaves open, by kind.
    fn qa_open_kinds(events: &[PatchEvent]) -> Vec<pb_core::AskKind> {
        use pb_core::{Decider, Patch};
        let state = events
            .iter()
            .fold(pb_core::PatchState::default(), Patch::evolve);
        events
            .iter()
            .filter_map(|event| match event {
                PatchEvent::AskOpened { ask, kind, .. } if state.has_open_ask(*ask) => Some(*kind),
                _ => None,
            })
            .collect()
    }

    /// A reviewed run with a permission open too, cut by the daemon's stop.
    fn qa_cut_with_a_permission_then(
        before: Before,
        after: &mut impl AgentRuns,
    ) -> Vec<PatchEvent> {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();
        reviewed_then(
            &dir,
            &rig,
            |scene| {
                let _hook = scene.hook(
                    "permission-request",
                    json!({"session_id": "s", "tool_name": "Bash",
                        "tool_input": {"command": "ls"}, "cwd": "/work",
                        "permission_mode": "default"}),
                );
                // Answered in order: the request before it was taken.
                let _ = wait_for(scene.hook("statusline", json!({})));
                let _ = rig.ending.end();
                killed(&scene.host);
                scene
                    .host
                    .exit(&scene.terminal, ExitReport::Signal("HUP".to_string()));
            },
            (after, before),
        )
    }

    #[test]
    fn qa_a_restart_with_a_permission_open_under_review_keeps_only_the_review() {
        let events = qa_cut_with_a_permission_then(Before::Nothing, &mut Never);

        assert_eq!(asks_opened(&events), 2, "{events:#?}");
        assert_eq!(exits(&events), 1);
        assert_eq!(qa_open_kinds(&events), [pb_core::AskKind::Review]);
    }

    #[test]
    fn qa_approve_before_the_dead_terminal_is_noticed_takes_the_permission_along() {
        let events = qa_cut_with_a_permission_then(Before::Approve, &mut Never);

        assert_eq!(asks_opened(&events), 2, "{events:#?}");
        assert_eq!(done_outcomes(&events), [Some(pb_core::Outcome::Success)]);
        assert!(qa_open_kinds(&events).is_empty(), "{events:#?}");
    }

    #[test]
    fn qa_changes_before_the_dead_terminal_is_noticed_resume_though_a_permission_was_open() {
        let mut after = Stopped::default();

        let events = qa_cut_with_a_permission_then(Before::Changes, &mut after);

        assert_eq!(asks_opened(&events), 2, "{events:#?}");
        assert_eq!(
            count(&events, |e| matches!(e, PatchEvent::RunContinued { .. })),
            1,
            "{events:#?}"
        );
        assert!(
            qa_open_kinds(&events).is_empty(),
            "the dead claude's permission is still asked"
        );
        assert!(!after.launched.is_empty(), "the session resumed");
    }

    #[test]
    fn qa_exit_under_review_with_a_permission_open_keeps_only_the_review() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            let _hook = run.ask_permission();
            run.stops("Done again.");
            run.scene.exit(1);
        });

        assert_eq!(qa_open_kinds(&events), [pb_core::AskKind::Review]);
        assert_eq!((asks_opened(&events), exits(&events)), (2, 1));
    }

    #[test]
    fn qa_a_background_agent_that_goes_away_after_a_stop_frees_changes() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            let hook = run.ask_permission();
            run.stops("Done.");
            assert!(run.desk.has_permission_ask(), "still asked under review");
            drop(hook);
            until("the ask is gone", || !run.desk.has_permission_ask());
            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            until("typed", || written(&run.scene.host).len() == 2);
            run.takes("rename X");
            run.scene.exit(1);
        });
    }

    /// Invalid stops under review, blocked, up to `times`.
    fn qa_blocked_under_review(run: &Playing<'_>, times: usize) {
        fs::remove_file(&run.handoff).expect("remove");
        for _ in 0..times {
            let reply = wait_for(run.scene.hook("stop", json!({})));
            assert!(reply.expect("answered").reply.is_some(), "blocked");
        }
    }

    /// Counts across the process: nextest gives each test its own.
    #[test]
    fn qa_a_block_then_changes_counts_the_run_once() {
        use crate::carry::agent::running;
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            qa_blocked_under_review(run, 1);
            assert_eq!(running(), 1, "claude goes on");

            let changes = ReviewAnswer::Changes { fresh: false };
            assert_eq!(run.desk.review(changes, Some("rename X")), Ok(()));
            until("typed", || written(&run.scene.host).len() == 2);
            run.takes("rename X");
            run.a_moment();
            assert_eq!(running(), 1, "one run, counted once");

            run.stops("Renamed.");
            assert_eq!(running(), 0, "a valid stop idles it");
            run.scene.exit(1);
        });

        assert_eq!(running(), 0);
    }

    /// Counts across the process: nextest gives each test its own.
    #[test]
    fn qa_a_valid_stop_after_a_block_under_review_idles_the_run() {
        use crate::carry::agent::running;
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            run.stops("Done.");
            qa_blocked_under_review(run, 1);
            run.stops("Done again.");
            assert_eq!(running(), 0, "it waits for review again");

            // Only a stop changes the count: other hooks let go don't.
            run.a_moment();
            assert_eq!(running(), 0);
            qa_blocked_under_review(run, 1);
            run.a_moment();
            assert_eq!(running(), 1, "still working");
            assert_eq!(run.desk.review(ReviewAnswer::Approve, None), Ok(()));
            run.dies_killed();
        });

        assert_eq!(running(), 0, "the end leaves no count behind");
    }

    /// Counts across the process: nextest gives each test its own.
    #[test]
    fn qa_out_of_blocks_before_any_review_still_counts_the_run() {
        use crate::carry::agent::running;
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        carry_live_step(&dir, &rig, REVIEWED, |run| {
            for _ in 0..2 {
                let reply = wait_for(run.scene.hook("stop", json!({})));
                assert!(reply.expect("answered").reply.is_some(), "blocked");
                assert_eq!(running(), 1, "counted once");
            }
            let reply = wait_for(run.scene.hook("stop", json!({})));
            assert_eq!(reply.expect("answered").reply, None, "out of blocks");
            assert!(run.desk.review_ask().is_none());
            assert_eq!(running(), 1, "no review to wait for");
            run.scene.exit(1);
        });

        assert_eq!(running(), 0);
    }

    #[test]
    fn qa_out_of_blocks_with_a_permission_open_ends_on_one_ask() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            let hook = run.ask_permission();
            for _ in 0..2 {
                let reply = wait_for(run.scene.hook("stop", json!({})));
                assert!(reply.expect("answered").reply.is_some(), "blocked");
                assert!(run.desk.has_permission_ask(), "a block ends no run");
            }
            // Let go for want of blocks: the run ends once claude does.
            let _ = wait_for(run.scene.hook("stop", json!({})));
            assert!(run.desk.has_permission_ask());
            run.scene.ends_cleanly("prompt_input_exit");
            drop(hook);
        });

        assert_eq!(qa_open_kinds(&events), [pb_core::AskKind::Next]);
        assert_eq!(done_outcomes(&events), [None]);
    }

    fn written(host: &FakeHost) -> Vec<Vec<u8>> {
        host.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Write { bytes, .. } => Some(bytes),
                _ => None,
            })
            .collect()
    }

    fn interrupts(events: &[PatchEvent]) -> Vec<By> {
        events
            .iter()
            .filter_map(|event| match event {
                PatchEvent::Interrupted { by, .. } => Some(*by),
                _ => None,
            })
            .collect()
    }

    fn answers(events: &[PatchEvent]) -> Vec<(Option<String>, By, Via)> {
        events
            .iter()
            .filter_map(|event| match event {
                PatchEvent::Answered {
                    choice, by, via, ..
                } => Some((choice.clone(), *by, *via)),
                _ => None,
            })
            .collect()
    }

    /// A temp dir, canonical, for a carried patch.
    fn carried_dir() -> (TempDir, PathBuf) {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        (tmp, dir)
    }

    #[test]
    fn patch_interrupt_sends_esc_and_the_run_stays_live() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            let result = wait_for(run.desk.interrupt(Some("p1/work#1"), Via::Cli));

            assert!(result.is_ok(), "{result:?}");
            assert_eq!(written(&run.scene.host), [vec![0x1b]]);
            assert_eq!(run.logged("Interrupted"), 1, "recorded before the reply");
            run.a_moment();
            assert_eq!(run.logged("RunExited") + run.logged("RunDone"), 0);
            assert!(!was_killed(&run.scene.host));
            run.scene.ends_cleanly("other");
        });

        assert_eq!(interrupts(&events), [By::Person]);
    }

    #[test]
    fn patch_interrupt_without_a_run_reaches_every_live_run() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            let result = wait_for(run.desk.interrupt(None, Via::App));

            assert!(result.is_ok(), "{result:?}");
            assert_eq!(written(&run.scene.host), [vec![0x1b]]);
            run.scene.ends_cleanly("other");
        });

        assert_eq!(interrupts(&events), [By::Person]);
    }

    #[test]
    fn an_esc_typed_in_the_terminal_is_recorded_from_the_transcript() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            append(
                &run.transcript,
                &interrupt_line(INTERRUPTED, Some(Timestamp::now())),
            );

            until("Interrupted mid-run", || run.logged("Interrupted") == 1);
            assert_eq!(run.logged("RunExited") + run.logged("RunDone"), 0);
            run.scene.ends_cleanly("other");
        });

        assert_eq!(interrupts(&events), [By::Person]);
        assert_eq!(written(&rig.host), Vec::<Vec<u8>>::new());
    }

    #[test]
    fn a_no_at_a_permission_prompt_closes_the_ask_via_terminal() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            let hook = run.ask_permission();

            // As Claude Code: the hook gets SIGTERM, then the line is written.
            drop(hook);
            run.a_moment();
            append(
                &run.transcript,
                &interrupt_line(INTERRUPTED_FOR_TOOL_USE, Some(Timestamp::now())),
            );

            until("the ask closes mid-run", || !run.desk.has_permission_ask());
            run.scene.ends_cleanly("other");
        });

        assert_eq!(
            answers(&events),
            [(Some("deny".to_string()), By::Person, Via::Terminal)]
        );
        assert_eq!(interrupts(&events), [By::Person]);
    }

    #[test]
    fn claude_exiting_during_a_permission_prompt_is_not_an_interrupt() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            let hook = run.ask_permission();

            drop(hook);
            run.a_moment();
            run.scene.ends_cleanly("other");
        });

        assert_eq!(answers(&events), []);
        assert_eq!(interrupts(&events), []);
    }

    #[test]
    fn a_gone_permission_hook_with_no_reason_is_released_after_the_wait() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            drop(run.ask_permission());

            run.a_moment();
            assert!(run.desk.has_permission_ask(), "it waits for the reason");
            until("the ask closes", || !run.desk.has_permission_ask());
            run.scene.ends_cleanly("other");
        });

        assert_eq!(
            answers(&events),
            [(Some("deny".to_string()), By::Patchbay, Via::Harness)]
        );
        assert_eq!(interrupts(&events), []);
    }

    #[test]
    fn a_patch_interrupt_that_closes_a_permission_ask_carries_the_clients_via() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            let hook = run.ask_permission();
            let result = wait_for(run.desk.interrupt(None, Via::App));
            assert!(result.is_ok(), "{result:?}");

            drop(hook);
            append(
                &run.transcript,
                &interrupt_line(INTERRUPTED_FOR_TOOL_USE, Some(Timestamp::now())),
            );

            until("the ask closes", || !run.desk.has_permission_ask());
            run.scene.ends_cleanly("other");
        });

        assert_eq!(
            answers(&events),
            [(Some("deny".to_string()), By::Person, Via::App)]
        );
        assert_eq!(interrupts(&events), [By::Person]);
    }

    #[test]
    fn qa_the_main_conductors_interrupt_at_a_permission_prompt_answers_as_it() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            let hook = run.ask_permission();
            let result = wait_for(run.desk.interrupt_by(By::MainConductor, None, Via::Mcp));
            assert!(result.is_ok(), "{result:?}");

            drop(hook);
            append(
                &run.transcript,
                &interrupt_line(INTERRUPTED_FOR_TOOL_USE, Some(Timestamp::now())),
            );

            until("the ask closes", || !run.desk.has_permission_ask());
            run.scene.ends_cleanly("other");
        });

        assert_eq!(interrupts(&events), [By::MainConductor]);
        assert_eq!(
            answers(&events),
            [(Some("deny".to_string()), By::MainConductor, Via::Mcp)]
        );
    }

    /// The main Conductor's interrupt is over: a later Esc is the person's.
    #[test]
    fn qa_a_persons_no_after_the_main_conductors_interrupt_is_the_persons() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            let result = wait_for(run.desk.interrupt_by(By::MainConductor, None, Via::Mcp));
            assert!(result.is_ok(), "{result:?}");
            append(
                &run.transcript,
                &interrupt_line(INTERRUPTED, Some(Timestamp::now())),
            );
            let hook = run.ask_permission();

            drop(hook);
            run.a_moment();
            let later = Timestamp::now() + jiff::SignedDuration::from_secs(10);
            append(
                &run.transcript,
                &interrupt_line(INTERRUPTED_FOR_TOOL_USE, Some(later)),
            );

            until("the ask closes", || !run.desk.has_permission_ask());
            run.scene.ends_cleanly("other");
        });

        assert_eq!(interrupts(&events), [By::MainConductor, By::Person]);
        assert_eq!(
            answers(&events),
            [(Some("deny".to_string()), By::Person, Via::Terminal)]
        );
    }

    #[test]
    fn the_transcript_line_of_a_patch_interrupt_is_not_recorded_twice() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            let result = wait_for(run.desk.interrupt(None, Via::Cli));
            assert!(result.is_ok(), "{result:?}");

            append(
                &run.transcript,
                &interrupt_line(INTERRUPTED, Some(Timestamp::now())),
            );
            run.scene.ends_cleanly("other");
        });

        assert_eq!(interrupts(&events), [By::Person]);
    }

    #[test]
    fn an_esc_written_just_before_the_exit_is_recorded_before_it() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            append(
                &run.transcript,
                &interrupt_line(INTERRUPTED, Some(Timestamp::now())),
            );
            run.scene.exit(1);
        });

        let at = |is: fn(&PatchEvent) -> bool| events.iter().position(is);
        let interrupted = at(|e| matches!(e, PatchEvent::Interrupted { .. }));
        let exited = at(|e| matches!(e, PatchEvent::RunExited { .. }));
        assert!(interrupted.is_some() && interrupted < exited, "{events:#?}");
    }

    #[test]
    fn an_interrupt_before_the_run_began_is_not_this_runs() {
        let rig = Rig::new();
        let transcript = transcript_path(rig.home.path(), &rig.cwd(), rig.session.as_str());
        append(&transcript, &interrupt_line(INTERRUPTED, None));
        fs::create_dir_all(rig.cwd()).expect("cwd");

        let (_, seen) = rig.drive(rig.run(&["--resume"]), |scene| {
            append(
                &transcript,
                &interrupt_line(INTERRUPTED_FOR_TOOL_USE, Some(Timestamp::now())),
            );
            scene.ends_cleanly("other");
        });

        let typed: Vec<&Seen> = seen
            .iter()
            .filter(|seen| matches!(seen, Seen::Typed(_)))
            .collect();
        assert_eq!(typed, [&Seen::Typed(true)]);
    }

    /// A run that was live when the daemon went, whose person pressed Esc
    /// while it was down.
    struct EscThenGone(PathBuf);

    impl AgentRuns for EscThenGone {
        fn run(&mut self, run: AgentRun, on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
            let transcript = transcript_path(&self.0, &run.spec.cwd, run.session.as_str());
            let done = Stopped::default().run(run, on);
            // Stamped after the run's terminal started.
            let at = Timestamp::now() + Duration::from_millis(5);
            append(&transcript, &interrupt_line(INTERRUPTED, Some(at)));
            done
        }
    }

    #[test]
    fn a_restart_records_an_interrupt_the_daemon_missed() {
        let (_tmp, dir) = carried_dir();
        let home = tempfile::tempdir().expect("home");
        let mut before = EscThenGone(home.path().to_path_buf());

        let (events, _) = carry_rounds_at(
            &dir,
            Some(home.path()),
            vec![
                (&mut before, Before::Nothing),
                (&mut Never, Before::Nothing),
            ],
            None,
        );

        assert_eq!(interrupts(&events), [By::Person]);
        let at = |is: fn(&PatchEvent) -> bool| events.iter().position(is);
        assert!(
            at(|e| matches!(e, PatchEvent::Interrupted { .. }))
                < at(|e| matches!(e, PatchEvent::RunExited { .. })),
            "{events:#?}"
        );
    }

    #[test]
    fn a_tool_use_line_from_before_the_ask_does_not_close_it() {
        let (_tmp, dir) = carried_dir();
        let rig = Rig::new();

        let events = carry_live(&dir, &rig, |run| {
            let before = Timestamp::now();
            let _hook = run.ask_permission();

            append(
                &run.transcript,
                &interrupt_line(INTERRUPTED_FOR_TOOL_USE, Some(before)),
            );

            until("Interrupted", || run.logged("Interrupted") == 1);
            run.a_moment();
            assert!(run.desk.has_permission_ask(), "claude still waits on it");
            run.scene.ends_cleanly("other");
        });

        assert_eq!(answers(&events), []);
        assert_eq!(interrupts(&events), [By::Person]);
    }

    #[test]
    fn a_new_sessions_transcript_is_read_from_its_start() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let first = tmp.path().join("first.jsonl");
        let cleared = tmp.path().join("cleared.jsonl");
        let before = format!("{}\n", "x".repeat(10_000));
        append(&first, &before);
        // As `/resume` into an older session: its interrupts aren't this run's.
        let old = Timestamp::now() - Duration::from_secs(60);
        append(&cleared, &interrupt_line(INTERRUPTED, Some(old)));
        let mut tail = Tail::from(Some(&first), before.len() as u64);
        let now = Some(Timestamp::now());
        append(&first, &interrupt_line(INTERRUPTED, now));
        append(&cleared, &interrupt_line(INTERRUPTED_FOR_TOOL_USE, now));

        let mut told = |path: &Path| {
            let mut for_tool_use = Vec::new();
            tail.read(path, &mut |signal| match signal {
                AgentSignal::TranscriptInterrupted(line) => for_tool_use.push(line.for_tool_use),
                _ => panic!("only interrupts are told"),
            });
            for_tool_use
        };

        assert_eq!(told(&first), [false]);
        assert_eq!(told(&cleared), [true]);
        // Back in the first session: what was told isn't told again.
        assert_eq!(told(&first), [false; 0]);
    }

    /// An agent whose client interrupts it after its last tick.
    struct InterruptedLate {
        desk: Desk,
        answer: Option<oneshot::Receiver<Result<(), pb_proto::RpcError>>>,
    }

    impl AgentRuns for InterruptedLate {
        fn run(&mut self, _run: AgentRun, on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
            on(AgentSignal::Spawned);
            on(AgentSignal::Tick);
            self.answer = Some(self.desk.interrupt(None, Via::Cli));
            AgentDone {
                end: ShellEnd::Exit(1),
            }
        }
    }

    /// The code `answer` was refused with, now.
    fn refused_now(answer: &mut oneshot::Receiver<Result<(), pb_proto::RpcError>>) -> i64 {
        let answer = answer.try_recv().expect("answered by now");
        answer.expect_err("refused").code
    }

    #[test]
    fn an_interrupt_after_the_runs_last_tick_is_refused() {
        let (_tmp, dir) = carried_dir();
        let mut desk = Desk::default();
        let mut agent = InterruptedLate {
            desk: desk.clone(),
            answer: None,
        };

        let (events, _) = carry_rounds(&dir, vec![(&mut agent, Before::Nothing)], Some(&mut desk));

        let mut answer = agent.answer.expect("the run was interrupted");
        assert_eq!(refused_now(&mut answer), pb_proto::code::RUN_NOT_LIVE);
        assert_eq!(interrupts(&events), []);
    }

    /// An agent that has one tick; whether it was asked to send an interrupt.
    #[derive(Default)]
    struct OneTick {
        asked: bool,
    }

    impl AgentRuns for OneTick {
        fn run(&mut self, run: AgentRun, on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
            on(AgentSignal::Spawned);
            on(AgentSignal::Tick);
            self.asked = run.interrupt.take();
            AgentDone {
                end: ShellEnd::Exit(1),
            }
        }
    }

    #[test]
    fn an_interrupt_from_before_the_run_began_never_reaches_it() {
        let (_tmp, dir) = carried_dir();
        let mut desk = Desk::default();
        let mut answer = desk.interrupt(None, Via::Cli);
        let mut agent = OneTick::default();

        let (events, _) = carry_rounds(&dir, vec![(&mut agent, Before::Nothing)], Some(&mut desk));

        assert!(!agent.asked, "a fresh run was interrupted");
        assert_eq!(refused_now(&mut answer), pb_proto::code::RUN_NOT_LIVE);
        assert_eq!(interrupts(&events), []);
    }

    /// A shell step that looks, as it starts, at what its client's interrupt got.
    struct SeesRefusal {
        answer: oneshot::Receiver<Result<(), pb_proto::RpcError>>,
        code: Option<i64>,
    }

    impl ShellRuns for SeesRefusal {
        fn run(&mut self, _run: ShellRun<'_>) -> ShellDone {
            self.code = Some(refused_now(&mut self.answer));
            ShellDone {
                end: ShellEnd::Exit(0),
                tail: Vec::new(),
            }
        }
    }

    #[test]
    fn an_interrupt_from_before_a_shell_run_is_refused_as_it_starts() {
        let (_tmp, dir) = carried_dir();
        let mut desk = Desk::default();
        let mut shells = SeesRefusal {
            answer: desk.interrupt(None, Via::Cli),
            code: None,
        };

        carry_step_rounds(
            &dir,
            None,
            ("kind = \"shell\"\ncommand = \"true\"", &mut shells),
            vec![(&mut Never, Before::Nothing)],
            Some(&mut desk),
        );

        assert_eq!(shells.code, Some(pb_proto::code::RUN_NOT_LIVE));
    }

    /// A headless run sent a client's interrupt; the daemon goes before its exit.
    struct InterruptedThenGone(Desk);

    impl AgentRuns for InterruptedThenGone {
        fn run(&mut self, run: AgentRun, on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
            let interrupt = run.interrupt.clone();
            let done = Stopped::default().run(run, &mut *on);
            let _client = self.0.interrupt(None, Via::Cli);
            on(AgentSignal::Tick);
            assert!(interrupt.take(), "the run was asked to send it");
            on(AgentSignal::InterruptSent(Ok(())));
            done
        }
    }

    /// The log after a headless run was interrupted, the daemon went before
    /// the run's exit, and `rounds` followed.
    fn interrupted_then(rounds: Vec<(&mut dyn AgentRuns, Before)>) -> Vec<PatchEvent> {
        let (_tmp, dir) = carried_dir();
        let mut desk = Desk::default();
        let mut gone = InterruptedThenGone(desk.clone());
        let mut all: Vec<(&mut dyn AgentRuns, Before)> = vec![(&mut gone, Before::Nothing)];
        for (agents, before) in rounds {
            all.push((agents, before));
        }
        let step = (HEADLESS, &mut Passes as &mut dyn ShellRuns);
        carry_step_rounds(&dir, None, step, all, Some(&mut desk)).0
    }

    #[test]
    fn a_restart_never_carries_an_interrupted_headless_run_on() {
        let events = interrupted_then(vec![(&mut Never, Before::Nothing)]);

        assert_eq!(interrupts(&events), [By::Person]);
        assert_eq!(answers(&events), [], "the person decides");
        assert!(
            matches!(events.last(), Some(PatchEvent::AskOpened { .. })),
            "{events:#?}"
        );
    }

    #[test]
    fn a_restart_carries_on_a_run_continued_since_its_interrupt() {
        let (mut continued, mut after) = (Stopped::default(), Stopped::default());

        interrupted_then(vec![
            (&mut Never, Before::Nothing),
            (&mut continued, Before::Continue),
            (&mut after, Before::Nothing),
        ]);

        assert_eq!(continued.launched.len(), 1);
        assert_eq!(after.launched.len(), 1);
    }

    #[test]
    fn resume_carries_on_an_interrupted_run_a_person_paused() {
        let mut resumed = Stopped::default();

        interrupted_then(vec![(&mut resumed, Before::PauseResume)]);

        assert_eq!(resumed.launched.len(), 1);
    }

    /// A run that was live when the daemon went, its transcript holding only
    /// a line from before its terminal started.
    struct OldThenGone(PathBuf);

    impl AgentRuns for OldThenGone {
        fn run(&mut self, run: AgentRun, on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
            let transcript = transcript_path(&self.0, &run.spec.cwd, run.session.as_str());
            let old = Timestamp::now() - Duration::from_secs(60);
            append(&transcript, &interrupt_line(INTERRUPTED, Some(old)));
            Stopped::default().run(run, on)
        }
    }

    /// One whose transcript holds only a line recorded already.
    struct ToldThenGone(PathBuf);

    impl AgentRuns for ToldThenGone {
        fn run(&mut self, run: AgentRun, on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
            let transcript = transcript_path(&self.0, &run.spec.cwd, run.session.as_str());
            let done = Stopped::default().run(run, &mut *on);
            let at = Timestamp::now() + Duration::from_millis(5);
            let line = interrupt_line(INTERRUPTED, Some(at));
            append(&transcript, &line);
            for told in transcript_interrupts(line.as_bytes()) {
                on(AgentSignal::TranscriptInterrupted(told));
            }
            done
        }
    }

    /// The log after `before` ran and a restart ended its run.
    fn restarted_after(home: &Path, before: &mut (impl AgentRuns + 'static)) -> Vec<PatchEvent> {
        let (_tmp, dir) = carried_dir();
        carry_rounds_at(
            &dir,
            Some(home),
            vec![(before, Before::Nothing), (&mut Never, Before::Nothing)],
            None,
        )
        .0
    }

    #[test]
    fn a_restart_skips_a_line_from_before_the_terminal_started() {
        let home = tempfile::tempdir().expect("home");
        let mut before = OldThenGone(home.path().to_path_buf());

        let events = restarted_after(home.path(), &mut before);

        assert_eq!(interrupts(&events), [], "{events:#?}");
    }

    #[test]
    fn a_restart_skips_a_line_recorded_already() {
        let home = tempfile::tempdir().expect("home");
        let mut before = ToldThenGone(home.path().to_path_buf());

        let events = restarted_after(home.path(), &mut before);

        assert_eq!(interrupts(&events), [By::Person], "{events:#?}");
    }
}
