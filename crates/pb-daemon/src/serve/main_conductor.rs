//! The main Conductor (D56): the one harness session of the daemon's that
//! belongs to no patch. It opens when first asked for. A task of its own, on a
//! blocking thread, holds its terminal and records it in the daemon's log,
//! `<data>/daemon.jsonl`: the log sits outside the folder the session runs in.
//!
//! A session outlives its terminal. One whose program ended, or whose daemon
//! stopped, is resumed by the next open; `conductor.close` ends it.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use anyhow::Context;
use jiff::Timestamp;
use pb_core::{HarnessId, SessionId, TerminalId, TerminalKind};
use pb_harness::claude_code::{MainConductorRun, main_conductor, main_conductor_settings};
use pb_proto::{Empty, RpcError, RunHookParams, RunHookResult, TerminalOpenedResult};
use pb_pty::{ExitReport, Output, Subscription, TerminalSpec};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tracing::warn;
use uuid::Uuid;

use super::actor::Actors;
use super::registry::{Inbox, internal};
use super::terminals::RunOf;
use super::tokens::{Caller, InboxTokens};
use crate::carry::Clock;
use crate::carry::agent::patchbay_binary;
use crate::headless::ForegroundClaude;
use crate::hooks::{HookCall, RunToken, RunTokens};
use crate::log::{append_lines, read_lines};
use crate::login_env::StepEnvironment;
use crate::recording::Recording;
use crate::skills::user_home;
use crate::stop::Ending;
use crate::terminal_claude::{claude_version, has_transcript, signal_number};
use crate::world::SystemClock;

/// The size it starts at, until a client resizes it.
const START_SIZE: pb_pty::TerminalSize = pb_pty::TerminalSize {
    rows: 24,
    columns: 80,
};

/// What its environment never takes from the daemon's: they are a run's or
/// another Conductor's.
const NOT_ITS_OWN: [&str; 5] = [
    "PATCHBAY_TOKEN",
    "PATCHBAY_RUN",
    "PATCHBAY_HANDOFF",
    "PATCHBAY_CONDUCTOR",
    "PATCHBAY_MAIN_CONDUCTOR",
];

/// What is asked about the main Conductor.
pub(super) enum MainCommand {
    /// Open it, or answer with the open one.
    Open(oneshot::Sender<Result<TerminalOpenedResult, RpcError>>),
    /// End its session.
    Close(oneshot::Sender<Result<Empty, RpcError>>),
}

impl MainCommand {
    /// Answers the client with why nothing was done.
    pub(super) fn refuse(self, error: RpcError) {
        match self {
            Self::Open(reply) => drop(reply.send(Err(error))),
            Self::Close(reply) => drop(reply.send(Err(error))),
        }
    }
}

/// What the task hears of, in order.
enum Heard {
    Command(MainCommand),
    /// A hook of the program in this terminal.
    Hook(TerminalId, HookCall),
    /// The program in this terminal ended.
    Exited(TerminalId),
    /// The daemon stops.
    Stop,
}

/// The registry's end of the task.
pub(super) struct MainConductorHandle {
    heard: Sender<Heard>,
    ending: Ending,
    task: JoinHandle<()>,
}

impl MainConductorHandle {
    pub(super) fn send(&self, command: MainCommand) {
        // A task that panicked drops the command, and its client hears that.
        let _ = self.heard.send(Heard::Command(command));
    }

    /// Kills its program, leaving the session to the next daemon.
    pub(super) async fn stop(self) {
        // Frees a login shell that is still being read.
        self.ending.end();
        let _ = self.heard.send(Heard::Stop);
        if let Err(error) = self.task.await {
            warn!("the main Conductor's task failed: {error}");
        }
    }
}

/// Starts the task.
pub(super) fn start(tools: &Actors) -> MainConductorHandle {
    let (heard, received) = channel();
    let ending = Ending::new();
    tools.endings.register(&ending);
    let task = tools.handle.spawn_blocking({
        let (tools, heard, ending) = (tools.clone(), heard.clone(), ending.clone());
        move || run(&tools, &ending, &heard, &received)
    });
    MainConductorHandle {
        heard,
        ending,
        task,
    }
}

fn run(tools: &Actors, ending: &Ending, heard: &Sender<Heard>, received: &Receiver<Heard>) {
    let mut conductor = MainConductor {
        tools,
        ending,
        log: log_in(&tools.data),
        heard: heard.clone(),
        live: None,
    };
    for message in received {
        match message {
            Heard::Command(MainCommand::Open(reply)) => {
                let opened = conductor.open().map_err(|error| {
                    internal(format!("couldn't open the main Conductor: {error:#}"))
                });
                let _ = reply.send(opened);
            }
            Heard::Command(MainCommand::Close(reply)) => {
                let closed = conductor.close().map_err(|error| {
                    internal(format!("couldn't close the main Conductor: {error:#}"))
                });
                let _ = reply.send(closed.map(|()| Empty {}));
            }
            Heard::Hook(terminal, call) => {
                if let Err(error) = conductor.hook(terminal, &call.params) {
                    warn!("the main Conductor's session isn't recorded: {error:#}");
                }
                // Its questions and permissions are the person's to answer, in
                // its own terminal.
                let _ = call.reply.send(Ok(RunHookResult::new(None)));
            }
            Heard::Exited(terminal) => {
                if let Err(error) = conductor.exited(terminal) {
                    warn!("the main Conductor's end isn't recorded: {error:#}");
                }
            }
            Heard::Stop => break,
        }
    }
    conductor.kill();
}

/// The daemon's log.
fn log_in(data: &Path) -> PathBuf {
    data.join("daemon.jsonl")
}

/// The terminals the main Conductor had under earlier daemons: all ended with
/// them. A log nobody can read is told by the next `conductor.open`; it
/// doesn't keep the daemon from its patches.
pub(super) fn ended_terminals(data: &Path) -> HashMap<TerminalId, RunOf> {
    let events = read_events(&log_in(data)).unwrap_or_else(|error| {
        warn!("the main Conductor's earlier terminals aren't known: {error:#}");
        Vec::new()
    });
    events
        .into_iter()
        .filter_map(|event| match event {
            DaemonEvent::TerminalOpened { terminal, .. } => Some((terminal, RunOf::Ended)),
            _ => None,
        })
        .collect()
}

/// The version of the events this build writes, and the only one it reads.
const EVENT_VERSION: u32 = 1;

/// An event of the daemon's log, with `type` and `v` as a patch's have.
#[derive(Serialize, Deserialize)]
struct Stored {
    v: u32,
    #[serde(flatten)]
    event: DaemonEvent,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum DaemonEvent {
    TerminalOpened {
        terminal: TerminalId,
        kind: TerminalKind,
        session: SessionId,
        at: Timestamp,
    },
    SessionBound {
        terminal: TerminalId,
        session: SessionId,
        harness: HarnessId,
        version: String,
        cwd: PathBuf,
        at: Timestamp,
    },
    TerminalClosed {
        terminal: TerminalId,
        at: Timestamp,
    },
    /// `conductor.close`: its session is over.
    ConductorClosed {
        at: Timestamp,
    },
}

/// Every event of the daemon's log. A line this build can't read is an error
/// that names it, never skipped.
fn read_events(log: &Path) -> anyhow::Result<Vec<DaemonEvent>> {
    let lines = read_lines(log).with_context(|| format!("couldn't read {}", log.display()))?;
    (1..)
        .zip(lines.split_inclusive(|byte| *byte == b'\n'))
        .map(|(number, line): (usize, _)| {
            read_event(line).with_context(|| format!("line {number} of {}", log.display()))
        })
        .collect()
}

fn read_event(line: &[u8]) -> anyhow::Result<DaemonEvent> {
    let json: Value = serde_json::from_slice(line).context("not JSON")?;
    // Before the fields, which another version may have changed.
    match json["v"].as_u64() {
        Some(v) if v == u64::from(EVENT_VERSION) => {}
        Some(v) => anyhow::bail!("an event of version {v}, which this patchbayd can't read"),
        None => anyhow::bail!("`v` is missing or not a number"),
    }
    let stored: Stored = serde_json::from_value(json)?;
    Ok(stored.event)
}

/// What the daemon's log says of the main Conductor.
#[derive(Default)]
struct Logged {
    /// The terminal that no `TerminalClosed` followed.
    open: Option<TerminalId>,
    /// The session the next open resumes.
    session: Option<SessionId>,
    /// Whether that session got a message: a hook of a turn named it.
    messaged: bool,
}

impl Logged {
    fn read(log: &Path) -> anyhow::Result<Self> {
        let mut logged = Self::default();
        for event in read_events(log)? {
            match event {
                DaemonEvent::TerminalOpened {
                    terminal, session, ..
                } => {
                    logged.open = Some(terminal);
                    logged.messaged &= logged.session.as_ref() == Some(&session);
                    logged.session = Some(session);
                }
                DaemonEvent::SessionBound { session, .. } => {
                    logged.session = Some(session);
                    logged.messaged = true;
                }
                DaemonEvent::TerminalClosed { .. } => logged.open = None,
                DaemonEvent::ConductorClosed { .. } => logged.session = None,
            }
        }
        Ok(logged)
    }
}

/// The open one.
struct Live {
    terminal: TerminalId,
    token: RunToken,
    /// The session its `SessionBound` named last.
    bound: Option<SessionId>,
    version: String,
    cwd: PathBuf,
}

struct MainConductor<'a> {
    tools: &'a Actors,
    ending: &'a Ending,
    log: PathBuf,
    heard: Sender<Heard>,
    live: Option<Live>,
}

impl MainConductor<'_> {
    fn record(&self, event: DaemonEvent) -> anyhow::Result<()> {
        let mut line = serde_json::to_string(&Stored {
            v: EVENT_VERSION,
            event,
        })?;
        line.push('\n');
        append_lines(&self.log, &line)
            .with_context(|| format!("couldn't write {}", self.log.display()))
    }

    /// The open one's terminal; else records a `claude` in a new one, on the
    /// session the log left it, if any.
    fn open(&mut self) -> anyhow::Result<TerminalOpenedResult> {
        if let Some(live) = &self.live {
            return Ok(TerminalOpenedResult {
                terminal: live.terminal,
            });
        }
        let logged = Logged::read(&self.log)?;
        // Read again for each launch: what the person changed since the last
        // one, a PATH or a key, counts.
        let environment = StepEnvironment::new(self.ending);
        environment.get();
        // A stop frees a login shell that is being read: open nothing.
        self.stay_open()?;
        // Before anything is recorded: its error says what to do.
        let claude = ForegroundClaude::new(&environment, self.ending)
            .find()
            .map_err(anyhow::Error::msg)?;
        // A daemon before this one had it, and it ended with that daemon.
        if let Some(terminal) = logged.open {
            self.record(DaemonEvent::TerminalClosed {
                terminal,
                at: SystemClock.now(),
            })?;
        }
        let cwd = self.tools.data.join("conductor");
        let settings = cwd.join("settings.json");
        let patchbay = patchbay_binary();
        fs::create_dir_all(&cwd)
            .and_then(|()| {
                let file = main_conductor_settings(patchbay.as_deref());
                fs::write(&settings, file.to_string())
            })
            .with_context(|| format!("couldn't write {}", settings.display()))?;
        let home = user_home();
        // `claude` keeps a session only once it got a message, and refuses to
        // resume any other. Where nobody can look, its hooks told of a message.
        let (session, resume) = match logged.session {
            Some(session) => {
                let resume = has_transcript(environment.get(), home.as_deref(), session.as_str())
                    .unwrap_or(logged.messaged);
                (session, resume)
            }
            None => (SessionId::new(Uuid::new_v4().to_string())?, false),
        };
        let spec = main_conductor(&MainConductorRun {
            session: &session,
            resume,
            cwd: &cwd,
            claude: &claude,
            settings: &settings,
            socket: &self.tools.data.join("patchbayd.sock"),
            patchbay: patchbay.as_deref(),
        });
        let mut env: Vec<(String, String)> = environment
            .get()
            .iter()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .filter(|(name, _)| !NOT_ITS_OWN.contains(&name.as_str()))
            .collect();
        env.extend(spec.env.iter().cloned());
        let version = claude_version(&spec.program, &env, self.ending)
            .unwrap_or_else(|| "unknown".to_string());
        // A stop cuts the version short too.
        self.stay_open()?;

        let terminal = TerminalId::from_uuid(Uuid::new_v4());
        let token = self.issue_token(terminal);
        env.push(("PATCHBAY_TOKEN".to_string(), token.as_str().to_string()));
        // Says the token is the main Conductor's, so the CLI acts on nothing.
        env.push(("PATCHBAY_MAIN_CONDUCTOR".to_string(), "1".to_string()));
        let now = SystemClock.now();
        // Made before the log says the terminal is there, so it can be followed.
        let recording = self.tools.recordings.begin(terminal, now);
        if let Err(error) = self.record(DaemonEvent::TerminalOpened {
            terminal,
            kind: TerminalKind::Conductor,
            session,
            at: now,
        }) {
            self.retire(&token);
            self.tools.recordings.remove(terminal);
            return Err(error);
        }
        let spawned = self.tools.terminals.spawn(
            terminal,
            TerminalSpec {
                program: spec.program.to_string_lossy().into_owned(),
                args: spec.args.clone(),
                workdir: spec.cwd.clone(),
                env,
                exact_env: true,
                size: START_SIZE,
            },
        );
        self.live = Some(Live {
            terminal,
            token,
            bound: None,
            version,
            cwd: spec.cwd.clone(),
        });
        self.tell(terminal, RunOf::Live);
        match spawned {
            Ok(output) => {
                self.follow(terminal, output, recording);
                Ok(TerminalOpenedResult { terminal })
            }
            Err(error) => {
                recording.exited(SystemClock.now(), None, None);
                self.exited(terminal)?;
                Err(error).with_context(|| format!("couldn't start {}", spec.program.display()))
            }
        }
    }

    /// An error once the daemon was asked to stop.
    fn stay_open(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.ending.asked(), "the daemon is shutting down");
        Ok(())
    }

    /// Ends the session, open or not. With none, nothing is recorded.
    fn close(&mut self) -> anyhow::Result<()> {
        if let Some(terminal) = self.live.as_ref().map(|live| live.terminal) {
            self.kill();
            self.exited(terminal)?;
        }
        let logged = Logged::read(&self.log)?;
        let at = SystemClock.now();
        if let Some(terminal) = logged.open {
            self.record(DaemonEvent::TerminalClosed { terminal, at })?;
        }
        if logged.session.is_some() {
            self.record(DaemonEvent::ConductorClosed { at })?;
        }
        Ok(())
    }

    /// Kills the open one's program; the log still says it is open.
    fn kill(&self) {
        if let Some(live) = &self.live {
            self.retire(&live.token);
            // One that already ended is the goal.
            let _ = self.tools.terminals.kill(&live.terminal);
        }
    }

    /// Records the open one's terminal closed, if `terminal` is its. The next
    /// open resumes the session.
    fn exited(&mut self, terminal: TerminalId) -> anyhow::Result<()> {
        let Some(live) = self.live.take_if(|live| live.terminal == terminal) else {
            return Ok(());
        };
        self.retire(&live.token);
        self.tell(terminal, RunOf::Ended);
        self.record(DaemonEvent::TerminalClosed {
            terminal,
            at: SystemClock.now(),
        })
    }

    /// Records the session its hooks say it is on, when that changed, as on
    /// `/clear`. Only a turn's start and end count: `claude` waits for those
    /// hooks, where one of a tool may arrive after the next session's prompt,
    /// and a session's end may come without a message ever sent.
    fn hook(&mut self, terminal: TerminalId, hook: &RunHookParams) -> anyhow::Result<()> {
        if !matches!(hook.event.as_str(), "user-prompt-submit" | "stop") {
            return Ok(());
        }
        let Some(session) = hook.payload["session_id"]
            .as_str()
            .and_then(|id| SessionId::new(id).ok())
        else {
            return Ok(());
        };
        let Some(live) = self.live.as_ref().filter(|live| live.terminal == terminal) else {
            return Ok(());
        };
        if live.bound.as_ref() == Some(&session) {
            return Ok(());
        }
        self.record(DaemonEvent::SessionBound {
            terminal,
            session: session.clone(),
            harness: HarnessId::ClaudeCode,
            version: live.version.clone(),
            cwd: live.cwd.clone(),
            at: SystemClock.now(),
        })?;
        if let Some(live) = &mut self.live {
            live.bound = Some(session);
        }
        Ok(())
    }

    /// Tells the registry about its terminal, before the client hears of it.
    fn tell(&self, terminal: TerminalId, run: RunOf) {
        let _ = self.tools.inbox.send(Inbox::MainTerminal(terminal, run));
    }

    /// A token whose hooks arrive as `terminal`'s. Its thread ends when the
    /// token is retired.
    fn issue_token(&self, terminal: TerminalId) -> RunToken {
        let (calls, hooks) = channel::<HookCall>();
        let heard = self.heard.clone();
        thread::spawn(move || {
            for call in hooks {
                if heard.send(Heard::Hook(terminal, call)).is_err() {
                    break;
                }
            }
        });
        InboxTokens(self.tools.inbox.clone()).send(Caller::MainConductor, calls)
    }

    fn retire(&self, token: &RunToken) {
        InboxTokens(self.tools.inbox.clone()).retire(token);
    }

    /// Records the terminal's output until its program ends.
    fn follow(&self, terminal: TerminalId, mut output: Subscription, recording: Recording) {
        let heard = self.heard.clone();
        self.tools.handle.spawn(async move {
            let clock = SystemClock;
            let mut ended = (None, None);
            while let Some(chunk) = output.next().await {
                match chunk {
                    Output::Bytes(bytes) => recording.output(clock.now(), &bytes),
                    Output::Exited(ExitReport::Code(code)) => {
                        ended = (i32::try_from(code).ok(), None);
                    }
                    Output::Exited(ExitReport::Signal(name)) => {
                        ended = (None, signal_number(&name));
                    }
                    _ => {}
                }
            }
            // First, so a client that saw the end never opens this one again.
            let _ = heard.send(Heard::Exited(terminal));
            recording.exited(clock.now(), ended.0, ended.1);
        });
    }
}
