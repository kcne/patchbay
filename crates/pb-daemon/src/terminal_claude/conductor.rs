//! The patch's Conductor (D53): one interactive Claude Code session in a patch
//! terminal (D54), which the patch's actor keeps open while the patch is
//! carried. Its hooks and its exit wake the actor. On a session phase it
//! carries the runs as its turns; anywhere else it is a conversation beside
//! the steps, and records nothing but itself.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use pb_core::{
    Action, AskKind, By, Decider, Driver, HarnessId, Patch, PatchCommand, PatchId, PatchWant,
    SessionId, StepMode, TerminalId, TerminalKind, Via,
};
use pb_harness::claude_code::{ConductorRun, RunSettings, Signal, conductor, conductor_settings};
use pb_proto::{RunHookParams, RunHookResult};
use pb_pty::{ExitReport, Output, Subscription, TerminalHost, TerminalSpec};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

use super::{
    ESC, HOOK_POLL, START_SIZE, Tail, claude_version, not_sent, signal_number, transcript_path,
    usage,
};
use crate::carry::agent::{patchbay_binary, run_jobs};
use crate::carry::{AgentDone, AgentSignal, Clock, Ledger, ResultLine, ShellEnd, Turn};
use crate::hooks::{HookCall, Hooks, RunToken};
use crate::login_env::StepEnvironment;
use crate::recording::{Recording, Recordings};
use crate::stop::Ending;
use crate::world::SystemClock;

/// A Conductor that ends this soon after it opened ended quickly; twice in a
/// row leaves the patch stuck.
const QUICK_END: Duration = Duration::from_secs(10);

/// What Claude Code takes between a paste and the Enter that sends it.
const BEFORE_ENTER: Duration = Duration::from_millis(100);

/// What a run's environment says, which the Conductor's never does.
const RUN_VARIABLES: [&str; 3] = ["PATCHBAY_TOKEN", "PATCHBAY_RUN", "PATCHBAY_HANDOFF"];

/// What a patch's actor needs to keep its Conductor.
pub(crate) struct ConductorTools<'a> {
    pub(crate) patch: PatchId,
    pub(crate) host: &'a dyn TerminalHost,
    pub(crate) handle: Handle,
    pub(crate) environment: &'a StepEnvironment,
    pub(crate) ending: Ending,
    pub(crate) hooks: Hooks,
    pub(crate) home: Option<PathBuf>,
    pub(crate) claude: PathBuf,
    /// App Support, where its settings file goes.
    pub(crate) data: PathBuf,
    pub(crate) recordings: Recordings,
    /// Wakes the actor when something arrives while it waits.
    pub(crate) wake: Arc<dyn Fn() + Send + Sync>,
}

/// The Conductor of one patch, open or not.
pub(crate) struct Conductor<'a> {
    tools: ConductorTools<'a>,
    open: Option<Open>,
    /// How many times in a row it ended quickly.
    quick_ends: u32,
}

/// An open Conductor.
struct Open {
    terminal: TerminalId,
    /// The session its harness is on, as its latest hook said.
    session: SessionId,
    version: String,
    token: RunToken,
    events: Receiver<Event>,
    opened: Instant,
    /// The workdir it runs in.
    cwd: PathBuf,
    under_way: Option<UnderWay>,
    /// How its program ended, once it has: `None` inside when the terminal
    /// didn't say.
    exit: Option<Option<ExitReport>>,
    /// `SessionEnd` ran: the session ended on purpose.
    session_ended: bool,
    cost_usd: Option<f64>,
    transcript: Option<PathBuf>,
}

/// What arrives from an open Conductor.
enum Event {
    Hook(HookCall),
    Exited(Option<ExitReport>),
}

/// A turn that began before the daemon took it up: it types nothing.
enum UnderWay {
    /// The message was the launch's argument.
    Launched,
    /// The person typed it; its hook waits until the run's start is recorded.
    Typed(oneshot::Sender<Result<RunHookResult, pb_proto::RpcError>>),
}

impl<'a> Conductor<'a> {
    pub(crate) fn new(tools: ConductorTools<'a>) -> Self {
        Self {
            tools,
            open: None,
            quick_ends: 0,
        }
    }

    /// Its terminal, while it is open.
    pub(crate) fn terminal(&self) -> Option<TerminalId> {
        self.open.as_ref().map(|open| open.terminal)
    }

    /// Makes the `Conductor` want true: hears the open one, then opens one if
    /// the patch wants it and none is live. Whether that recorded anything.
    pub(crate) fn keep(&mut self, ledger: &mut Ledger<'_>) -> anyhow::Result<bool> {
        let changed = self.serve(ledger)?;
        Ok(self.open_if_wanted(ledger)? || changed)
    }

    /// Hears what arrived from the open Conductor; one that ended is recorded
    /// closed and opened again. Whether that recorded anything.
    pub(crate) fn serve(&mut self, ledger: &mut Ledger<'_>) -> anyhow::Result<bool> {
        let Some(open) = &mut self.open else {
            return Ok(false);
        };
        let terminal = open.terminal;
        let recorded_open = ledger
            .state()
            .patch_terminals()
            .iter()
            .any(|tab| tab.terminal == terminal && tab.closed.is_none());
        if !recorded_open {
            // Closed with its patch; the daemon kills it on that event.
            self.forget();
            return Ok(false);
        }
        // A turn under way is heard by the turn, unless its run never comes.
        if open.under_way.is_some() && !run_wanted(ledger) {
            open.under_way = None;
        }
        let mut changed = false;
        while let Some(open) = &mut self.open {
            if open.exit.is_some() {
                self.ended(ledger)?;
                self.open_if_wanted(ledger)?;
                return Ok(true);
            }
            if open.under_way.is_some() {
                break;
            }
            match open.events.try_recv() {
                Ok(Event::Hook(call)) => changed |= self.hear(ledger, call)?,
                Ok(Event::Exited(report)) => open.exit = Some(report),
                Err(_) => break,
            }
        }
        Ok(self.bind_session(ledger)? || changed)
    }

    /// Records it closed, which kills it, and lets it go.
    pub(crate) fn close(&mut self, ledger: &mut Ledger<'_>) -> anyhow::Result<()> {
        close_conductor(ledger)?;
        self.forget();
        Ok(())
    }

    /// Lets the open one go: its token and, if it still runs, its program.
    fn forget(&mut self) {
        if let Some(open) = self.open.take() {
            self.tools.hooks.tokens.retire(&open.token);
            // One that already ended is the goal.
            let _ = self.tools.host.kill(&open.terminal);
        }
    }

    /// The open one's program ended: recorded closed. Two quick ends in a row
    /// are an error, which leaves the patch stuck.
    fn ended(&mut self, ledger: &mut Ledger<'_>) -> anyhow::Result<()> {
        let Some(open) = self.open.as_ref() else {
            return Ok(());
        };
        let quick = open.opened.elapsed() < QUICK_END;
        let how = match &open.exit {
            Some(Some(ExitReport::Code(code))) => format!("exit {code}"),
            Some(Some(ExitReport::Signal(name))) => format!("signal {name}"),
            _ => "no exit code".to_string(),
        };
        self.close(ledger)?;
        self.quick_ends = if quick { self.quick_ends + 1 } else { 0 };
        if self.quick_ends >= 2 {
            self.quick_ends = 0;
            bail!("the Conductor ended twice within 10 s of opening ({how})");
        }
        Ok(())
    }

    /// Opens a Conductor if the patch wants one and none is live: on its
    /// session if it has one, with the message of the session run that waits
    /// for it, or the brief the first time.
    fn open_if_wanted(&mut self, ledger: &mut Ledger<'_>) -> anyhow::Result<bool> {
        if self.open.is_some() || self.tools.ending.asked() {
            return Ok(false);
        }
        let wants = Patch::wants(ledger.state());
        let Some(session) = wants.iter().find_map(|want| match want {
            PatchWant::Conductor {
                terminal: None,
                session,
            } => Some(session.clone()),
            _ => None,
        }) else {
            return Ok(false);
        };
        let resume = session.is_some();
        let session = match session {
            Some(session) => session,
            None => ledger.ids.session()?,
        };
        let run = wants.iter().find_map(|want| match want {
            PatchWant::Run {
                continuation,
                message,
                ..
            } if ledger.carried.in_session() => Some((continuation.clone(), message.clone())),
            _ => None,
        });
        let launched = run.is_some();
        let message = match run {
            Some((continuation, message)) => {
                ledger.carried.turn_message(continuation.as_ref(), message)
            }
            None if !resume => ledger.carried.turn_message(None, None),
            None => String::new(),
        };
        self.open(ledger, (session, resume), &message, launched)?;
        Ok(true)
    }

    /// Records `TerminalOpened`, then starts `claude` in it.
    fn open(
        &mut self,
        ledger: &mut Ledger<'_>,
        (session, resume): (SessionId, bool),
        message: &str,
        launched: bool,
    ) -> anyhow::Result<()> {
        let workdir = ledger.workdir().context("the patch has no workdir")?;
        let settings = self.write_settings()?;
        let (model, effort, workflow) = match ledger.carried.driver() {
            Some(Driver::Session { model, effort, .. }) => (model.clone(), *effort, false),
            _ => (None, None, true),
        };
        let autonomy = ledger
            .carried
            .autonomy()
            .context("the patch has no autonomy")?;
        let spec = conductor(&ConductorRun {
            session: &session,
            resume,
            message,
            workdir: &workdir,
            autonomy,
            model: model.as_deref(),
            effort,
            workflow,
            jobs: run_jobs(),
            claude: &self.tools.claude,
            settings: &settings,
            socket: Some(&self.tools.hooks.socket),
        });
        let mut env: Vec<(String, String)> = self
            .tools
            .environment
            .get()
            .iter()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .filter(|(name, _)| !RUN_VARIABLES.contains(&name.as_str()))
            .collect();
        // A stop may have come while the login shell was read: open nothing.
        if self.tools.ending.asked() {
            return Ok(());
        }
        env.extend(spec.env.iter().cloned());
        let version = claude_version(&spec.program, &env).unwrap_or_else(|| "unknown".to_string());
        let (sender, events) = channel();
        let token = self.issue_token(sender.clone());
        env.push(("PATCHBAY_TOKEN".to_string(), token.as_str().to_string()));

        let terminal = ledger.ids.terminal();
        let now = ledger.clock.now();
        // Made before the log says the terminal is there, so it can be followed.
        let recording = self.tools.recordings.begin(terminal, now);
        let opened = ledger.record(PatchCommand::OpenTerminal {
            terminal,
            kind: TerminalKind::Conductor,
            session: Some(session.clone()),
            now,
        });
        if !matches!(opened, Ok(Ok(()))) {
            self.tools.hooks.tokens.retire(&token);
            self.tools.recordings.remove(terminal);
            opened?.context("couldn't open the Conductor's terminal")?;
        }
        let spawned = self.tools.host.spawn(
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
        self.open = Some(Open {
            terminal,
            session,
            version,
            token,
            events,
            opened: Instant::now(),
            cwd: spec.cwd.clone(),
            under_way: launched.then_some(UnderWay::Launched),
            exit: None,
            session_ended: false,
            cost_usd: None,
            transcript: None,
        });
        match spawned {
            Ok(output) => {
                self.follow(output, recording, sender);
                Ok(())
            }
            Err(error) => {
                recording.exited(ledger.clock.now(), None, None);
                self.close(ledger)?;
                bail!(
                    "couldn't start the Conductor, {}: {error}",
                    spec.program.display()
                )
            }
        }
    }

    /// The Conductor's `settings.json`, written fresh for each launch.
    fn write_settings(&self) -> anyhow::Result<PathBuf> {
        let folder = self
            .tools
            .data
            .join("patches")
            .join(self.tools.patch.to_string())
            .join("conductor");
        let patchbay = patchbay_binary();
        let file = conductor_settings(&RunSettings {
            mode: StepMode::Interactive,
            patchbay: patchbay.as_deref(),
            permissions: None,
        });
        let path = folder.join("settings.json");
        fs::create_dir_all(&folder)
            .and_then(|()| fs::write(&path, file.to_string()))
            .with_context(|| format!("couldn't write the settings at {}", path.display()))?;
        Ok(path)
    }

    /// A token whose hooks arrive on `events`, waking the actor. The thread
    /// ends when the token is retired.
    fn issue_token(&self, events: Sender<Event>) -> RunToken {
        let (calls, hooks) = channel::<HookCall>();
        let wake = Arc::clone(&self.tools.wake);
        thread::spawn(move || {
            for call in hooks {
                if events.send(Event::Hook(call)).is_err() {
                    break;
                }
                wake();
            }
        });
        self.tools.hooks.tokens.issue(calls)
    }

    /// Records the terminal's output until its program ends.
    fn follow(&self, mut output: Subscription, recording: Recording, events: Sender<Event>) {
        let wake = Arc::clone(&self.tools.wake);
        self.tools.handle.spawn(async move {
            let clock = SystemClock;
            let mut ended = None;
            while let Some(chunk) = output.next().await {
                match chunk {
                    Output::Bytes(bytes) => recording.output(clock.now(), &bytes),
                    Output::Exited(report) => ended = Some(report),
                    _ => {}
                }
            }
            let (code, signal) = match &ended {
                Some(ExitReport::Code(code)) => (i32::try_from(*code).ok(), None),
                Some(ExitReport::Signal(name)) => (None, signal_number(name)),
                _ => (None, None),
            };
            recording.exited(clock.now(), code, signal);
            if events.send(Event::Exited(ended)).is_ok() {
                wake();
            }
        });
    }

    /// A hook heard outside a session run. Permissions and questions pass
    /// through to the terminal's own dialog: the person is in it. Whether
    /// that recorded anything.
    fn hear(&mut self, ledger: &mut Ledger<'_>, call: HookCall) -> anyhow::Result<bool> {
        let Some(open) = &mut self.open else {
            return Ok(false);
        };
        note(open, &call.params);
        if call.params.event != "user-prompt-submit" {
            let _ = call.reply.send(Ok(RunHookResult::new(None)));
            return Ok(false);
        }
        // On a session phase with no run live, what the person typed is what
        // `patch.continue` would record.
        if !ledger.carried.in_session() || run_wanted(ledger) {
            let _ = call.reply.send(Ok(RunHookResult::new(None)));
            return Ok(false);
        }
        let text = call.params.payload["prompt"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string);
        let next = ledger
            .carried
            .open_asks()
            .into_iter()
            .find(|ask| ask.kind == AskKind::Next);
        let now = ledger.clock.now();
        let cmd = match next {
            Some(ask) => PatchCommand::Answer {
                ask: ask.id,
                choice: None,
                text,
                action: Some(Action::Continue),
                review: None,
                next: ledger.ids.ask(),
                by: By::Person,
                via: Via::Terminal,
                now,
            },
            None => PatchCommand::Proceed {
                text,
                action: Action::Continue,
                by: By::Person,
                via: Via::Terminal,
                now,
            },
        };
        let recorded = match ledger.record(cmd)? {
            Ok(()) => true,
            Err(refused) => {
                ledger
                    .events
                    .warning(&format!("the typed turn is no run: {refused}"));
                false
            }
        };
        if recorded
            && run_wanted(ledger)
            && let Some(open) = &mut self.open
        {
            open.under_way = Some(UnderWay::Typed(call.reply));
        } else {
            let _ = call.reply.send(Ok(RunHookResult::new(None)));
        }
        Ok(recorded)
    }

    /// Records the session its harness moved to, as `/clear` does.
    fn bind_session(&mut self, ledger: &mut Ledger<'_>) -> anyhow::Result<bool> {
        let Some(open) = &self.open else {
            return Ok(false);
        };
        let Some(cwd) = ledger.workdir() else {
            return Ok(false);
        };
        let cmd = PatchCommand::ConductorSessionStarted {
            terminal: open.terminal,
            session: open.session.clone(),
            harness: HarnessId::ClaudeCode,
            version: open.version.clone(),
            cwd,
            now: ledger.clock.now(),
        };
        if ledger
            .carried
            .decide(&cmd)
            .is_ok_and(|events| events.is_empty())
        {
            return Ok(false);
        }
        match ledger.record(cmd)? {
            Ok(()) => Ok(true),
            Err(refused) => {
                ledger.events.warning(&format!(
                    "the Conductor's session isn't recorded: {refused}"
                ));
                Ok(false)
            }
        }
    }

    /// One session run as a turn: types its message, unless the turn is under
    /// way, and hears the Conductor until its `Stop`. The Conductor stays.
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
        let started_on = transcript_of(open);
        let offset = started_on
            .as_deref()
            .map_or(0, |path| fs::metadata(path).map_or(0, |meta| meta.len()));
        let mut tail = Tail::from(started_on.as_deref(), offset);
        on(AgentSignal::Spawned);
        on(AgentSignal::Stream(Signal::SessionStarted {
            session: open.session.clone(),
            version: open.version.clone(),
        }));
        let mut reply = None;
        let end = match open.under_way.take() {
            Some(UnderWay::Launched) => None,
            Some(UnderWay::Typed(hook)) => {
                let _ = hook.send(Ok(RunHookResult::new(None)));
                None
            }
            None => type_in(host, open.terminal, &turn.message)
                .err()
                .map(|error| {
                    ShellEnd::Unread(format!("couldn't type into the Conductor: {error}"))
                }),
        };
        let end = loop {
            if let Some(end) = end.clone() {
                break end;
            }
            if self.tools.ending.asked() {
                break ShellEnd::Stopped;
            }
            match open.events.recv_timeout(HOOK_POLL) {
                Ok(Event::Hook(call)) => {
                    note(open, &call.params);
                    let stopped = call.params.event == "stop";
                    if stopped {
                        reply = call.params.payload["last_assistant_message"]
                            .as_str()
                            .map(str::to_string);
                    }
                    match call.params.event.as_str() {
                        "statusline" | "session-end" | "user-prompt-submit" => {
                            let _ = call.reply.send(Ok(RunHookResult::new(None)));
                        }
                        _ => on(AgentSignal::Hook(call)),
                    }
                    if stopped {
                        break ShellEnd::Exit(0);
                    }
                }
                Ok(Event::Exited(report)) => {
                    let end = exit_of(report.as_ref(), open.session_ended);
                    open.exit = Some(report);
                    break end;
                }
                Err(_) => {}
            }
            if tail.due()
                && let Some(path) = transcript_of(open)
            {
                tail.read(&path, on);
            }
            on(AgentSignal::Tick);
            if turn.interrupt.take() {
                let sent = host.write(&open.terminal, &[ESC]);
                on(AgentSignal::InterruptSent(sent.map_err(not_sent)));
            }
        };
        let path = transcript_of(open);
        if let Some(path) = &path {
            tail.read(path, on);
        }
        let used = usage(path.as_deref(), offset, on);
        on(AgentSignal::Result(ResultLine {
            duration_ms: None,
            cost_usd: open.cost_usd,
            turns: Some(used.turns),
            input_tokens: Some(used.input_tokens),
            output_tokens: Some(used.output_tokens),
            reply,
        }));
        end
    }
}

impl Drop for Conductor<'_> {
    fn drop(&mut self) {
        self.forget();
    }
}

/// Records the Conductor's terminal closed, if the log has one open. The
/// daemon kills it as it sees the event.
pub(crate) fn close_conductor(ledger: &mut Ledger<'_>) -> anyhow::Result<()> {
    let open: Vec<TerminalId> = ledger
        .state()
        .patch_terminals()
        .iter()
        .filter(|tab| tab.kind == TerminalKind::Conductor && tab.closed.is_none())
        .map(|tab| tab.terminal)
        .collect();
    for terminal in open {
        let now = ledger.clock.now();
        ledger
            .record(PatchCommand::CloseTerminal { terminal, now })?
            .with_context(|| format!("couldn't close the Conductor's terminal {terminal}"))?;
    }
    Ok(())
}

/// Whether a run is pending or live.
fn run_wanted(ledger: &Ledger<'_>) -> bool {
    Patch::wants(ledger.state())
        .iter()
        .any(|want| matches!(want, PatchWant::Run { .. }))
}

/// Keeps what any hook of the Conductor's tells of its session.
fn note(open: &mut Open, hook: &RunHookParams) {
    let payload = &hook.payload;
    if let Some(path) = payload["transcript_path"].as_str() {
        open.transcript = Some(PathBuf::from(path));
    }
    if let Some(session) = payload["session_id"]
        .as_str()
        .and_then(|id| SessionId::new(id).ok())
    {
        open.session = session;
    }
    match hook.event.as_str() {
        "statusline" => {
            if let Some(cost) = payload["cost"]["total_cost_usd"].as_f64() {
                open.cost_usd = Some(cost);
            }
        }
        "session-end" => open.session_ended = true,
        _ => {}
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
