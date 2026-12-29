//! The main Conductor (D56): the one harness session of the daemon's that
//! belongs to no patch. It opens when first asked for. A task of its own, on a
//! blocking thread, holds its terminal and records it in the daemon's log,
//! `<data>/daemon.jsonl`: the log sits outside the folder the session runs in.
//!
//! A session outlives its terminal. One whose program ended, or whose daemon
//! stopped, is resumed by the next open; `conductor.close` ends it.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use anyhow::Context;
use jiff::Timestamp;
use pb_core::{HarnessId, SessionId, TerminalId, TerminalKind};
use pb_harness::claude_code::{
    MainConductorRun, claude_program, main_conductor, main_conductor_settings,
};
use pb_proto::{Empty, RpcError, RunHookParams, RunHookResult, TerminalOpenedResult};
use pb_pty::{ExitReport, Output, Subscription, TerminalSpec};
use serde::{Deserialize, Serialize};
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
        environment: StepEnvironment::new(ending),
        log: tools.data.join("daemon.jsonl"),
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

/// What the daemon's log says of the main Conductor.
#[derive(Default)]
struct Logged {
    /// The terminal that no `TerminalClosed` followed.
    open: Option<TerminalId>,
    /// The session the next open resumes.
    session: Option<SessionId>,
}

impl Logged {
    fn read(log: &Path) -> anyhow::Result<Self> {
        let lines = read_lines(log).with_context(|| format!("couldn't read {}", log.display()))?;
        let mut logged = Self::default();
        for line in lines.split_inclusive(|byte| *byte == b'\n') {
            let stored: Stored = serde_json::from_slice(line)
                .with_context(|| format!("a bad line in {}", log.display()))?;
            match stored.event {
                DaemonEvent::TerminalOpened {
                    terminal, session, ..
                } => {
                    logged.open = Some(terminal);
                    logged.session = Some(session);
                }
                DaemonEvent::SessionBound { session, .. } => logged.session = Some(session),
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
    environment: StepEnvironment,
    log: PathBuf,
    heard: Sender<Heard>,
    live: Option<Live>,
}

impl MainConductor<'_> {
    fn record(&self, event: DaemonEvent) -> anyhow::Result<()> {
        let mut line = serde_json::to_string(&Stored { v: 1, event })?;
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
        let claude = ForegroundClaude::new(&self.environment, self.ending)
            .find()
            .unwrap_or_else(|_| claude_program(std::env::var_os("PATCHBAY_CLAUDE").as_deref()));
        let home = user_home();
        // `claude` keeps a session only once it got a message, and refuses to
        // resume any other. Where nobody can look, one that was opened counts.
        let (session, resume) = match logged.session {
            Some(session) => {
                let resume =
                    has_transcript(self.environment.get(), home.as_deref(), session.as_str())
                        .unwrap_or(true);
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
        });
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
            .filter(|(name, _)| !NOT_ITS_OWN.contains(&name.as_str()))
            .collect();
        env.extend(spec.env.iter().cloned());
        let version = claude_version(&spec.program, &env).unwrap_or_else(|| "unknown".to_string());
        // A stop may have come while the login shell was read: open nothing.
        anyhow::ensure!(!self.ending.asked(), "the daemon is shutting down");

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
    /// `/clear`.
    fn hook(&mut self, terminal: TerminalId, hook: &RunHookParams) -> anyhow::Result<()> {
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
            recording.exited(clock.now(), ended.0, ended.1);
            let _ = heard.send(Heard::Exited(terminal));
        });
    }
}
