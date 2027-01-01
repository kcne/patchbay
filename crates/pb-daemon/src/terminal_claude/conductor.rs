//! The patch's Conductor (D53): one interactive Claude Code session in a patch
//! terminal (D54), which the patch's actor keeps open while the patch is
//! carried. Its hooks and its exit wake the actor. On a session phase it
//! carries the runs as its turns; anywhere else it is a conversation beside
//! the steps, and records nothing but itself.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::BufReader;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use jiff::Timestamp;
use pb_core::{
    Action, AskKind, By, Decider, HarnessId, Patch, PatchCommand, PatchId, PatchWant, SessionId,
    StepMode, TerminalId, TerminalKind, Via,
};
use pb_harness::claude_code::{
    ConductorRun, RunSettings, TranscriptInterrupt, conductor, conductor_settings, is_loop_tick,
    is_notification, is_sent_by_no_person, opening_message, transcript_interrupts,
    transcript_refusal, transcript_scheduled, transcript_turns, transcript_usage,
};
use pb_proto::{RunHookParams, RunHookResult};
use pb_pty::{ExitReport, Output, Subscription, TerminalHost, TerminalSpec};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::oneshot;

pub(crate) use self::talk::Escapes;
use self::talk::{Drawn, Heard, Moment, Talk};
pub(super) use self::turn::ENTER_AGAIN;
pub(crate) use self::turn::type_in;
use super::{START_SIZE, Tail, claude_version, has_transcript, signal_number, transcript_path};
use crate::carry::agent::{patchbay_binary, run_jobs};
use crate::carry::{Clock, Ledger, Opening, Queue};
use crate::hooks::{HookCall, Hooks, NoteWoken, RunToken};
use crate::login_env::StepEnvironment;
use crate::recording::{Recording, Recordings};
use crate::skills::{skill_folder, write_run_plugin};
use crate::stop::{Ending, delay};
use crate::world::SystemClock;

mod notes;
mod talk;
mod turn;

/// Tells `tools.stuck` when `unreached` isn't what it was last told, which
/// `reported` keeps.
fn tell_stuck(tools: &ConductorTools<'_>, reported: &mut bool, unreached: bool) {
    if unreached != *reported {
        *reported = unreached;
        (tools.stuck)(unreached.then(|| UNREACHED.to_string()));
    }
}

/// The patch's folder for its Conductor's files.
fn conductor_folder(tools: &ConductorTools<'_>) -> PathBuf {
    tools
        .data
        .join("patches")
        .join(tools.patch.to_string())
        .join("conductor")
}

/// A Conductor that ends this soon after it opened ended quickly; twice in a
/// row leaves the patch stuck.
const QUICK_END: Duration = Duration::from_secs(10);

/// How long a `claude` gets to take a message: one that resumes a long
/// session is slow to start.
pub(super) const TAKEN_WITHIN: Duration = Duration::from_secs(30);

/// Why a patch is stuck while its Conductor, open all the same, has run no
/// hook in [`TAKEN_WITHIN`]: `claude` runs none before its login and trust
/// screens.
const UNREACHED: &str = "the Conductor hasn't reached its session: look at its terminal, \
                         which may ask to log in or to trust the folder";

/// What a run's environment says, which the Conductor's never does.
const RUN_VARIABLES: [&str; 5] = [
    "PATCHBAY_TOKEN",
    "PATCHBAY_RUN",
    "PATCHBAY_HANDOFF",
    "PATCHBAY_CONDUCTOR",
    "PATCHBAY_MAIN_CONDUCTOR",
];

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
    /// The Escs sent to it.
    pub(crate) escapes: Escapes,
    /// Wakes the actor when something arrives while it waits.
    pub(crate) wake: Arc<dyn Fn() + Send + Sync>,
    /// Told why the patch is stuck on the open one, and None once it isn't.
    pub(crate) stuck: Box<dyn Fn(Option<String>)>,
}

/// The Conductor of one patch, open or not.
pub(crate) struct Conductor<'a> {
    tools: ConductorTools<'a>,
    open: Option<Open>,
    /// How many times in a row it ended quickly.
    quick_ends: u32,
    /// Why it can't be kept open, while a step beside it runs on.
    failure: Option<anyhow::Error>,
    /// The sessions a turn was heard of in.
    heard: HashSet<String>,
    /// What each session cost when its Conductor ended.
    costs: HashMap<String, f64>,
    /// Milestone notes not yet taken.
    notes: notes::Notes,
    /// `tools.stuck` was last told a reason.
    reported: bool,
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
    /// The turn it is in, a run's or not.
    talk: Talk,
    /// Whether the person hasn't typed since a note woke it or it was reopened.
    woken: NoteWoken,
    /// Each wake handed to it whose own prompt hasn't come. Claude Code keeps
    /// one until the turn under way ends, so a `Stop` doesn't say it was taken.
    wakes: Vec<notes::Wake>,
    /// The turn the person last typed into, by its `prompt_id`.
    typed: Option<String>,
    /// The prompts of the cron jobs and `/loop` wakeups it ever made: each
    /// comes back as if the person had typed it. One stays once it is gone from
    /// a `Stop`'s list, as its last prompt may still wait for the turn's end.
    scheduled: HashSet<String>,
    /// How long it gets to take a message.
    taken_within: Duration,
    /// When its terminal last drew.
    drawn: Drawn,
    escapes: Escapes,
    /// It was told the brief, in this session or the one it resumed.
    briefed: bool,
    /// A turn was heard of in its session.
    heard: bool,
    /// One of its hooks ran, so it is past whatever `claude` asks first.
    reached: bool,
    /// What arrived and is still to be heard.
    kept: Option<Event>,
    /// How its program ended, once it has: `None` inside when the terminal
    /// didn't say.
    exit: Option<Option<ExitReport>>,
    /// `SessionEnd` ran: the session ended on purpose.
    session_ended: bool,
    /// It is on a session an earlier Conductor had, whose cost goes on.
    resumed: bool,
    cost_usd: Option<f64>,
    home: Option<PathBuf>,
    /// The transcript, as a hook named it.
    transcript: Option<PathBuf>,
    tail: Tail,
    /// The interrupts the transcript told of, for the run that is live.
    interrupts: Vec<TranscriptInterrupt>,
    /// Why a hook refused the last message that one did.
    refusal: Option<String>,
    /// When it opened, or its last session ended. An older line in a transcript
    /// is of an earlier `claude`, whose session this one took up.
    since: Timestamp,
    /// What its run uses.
    used: Used,
    /// The newest `wake` hook that waits for notes.
    waiter: Option<notes::Waiter>,
    /// How long it has to have waited.
    wake_age: Duration,
}

/// What a run has used so far, over the sessions it moved through.
#[derive(Debug, Default)]
struct Used {
    /// Where the run's part of the session's transcript starts.
    offset: u64,
    /// What the session had cost before. None while a resumed one hasn't told.
    cost_before: Option<f64>,
    /// The transcripts of the sessions it left, and where its part starts.
    left: Vec<(PathBuf, u64)>,
    /// What those sessions cost it.
    cost_left: f64,
}

impl Used {
    /// What the session under way cost the run, when that cost `total`.
    fn cost_of(&self, total: Option<f64>) -> Option<f64> {
        let (total, before) = (total?, self.cost_before?);
        // One that counts from 0 again.
        Some(if total < before {
            total
        } else {
            total - before
        })
    }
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

impl Open {
    /// What arrived, waiting up to `wait` for it.
    fn next_event(&mut self, wait: Duration) -> Option<Event> {
        if let Some(event) = self.kept.take() {
            return Some(event);
        }
        loop {
            let event = self.events.recv_timeout(wait).ok()?;
            self.reached |= matches!(event, Event::Hook(_));
            match event {
                // It only waits: it tells nothing of a turn.
                Event::Hook(call) if call.params.event == "wake" => self.waits(call),
                event => return Some(event),
            }
        }
    }

    /// Whether it is in a turn, or still has the time to begin its launch's.
    fn busy(&mut self) -> bool {
        if self.tail.due() {
            self.read_transcript();
        }
        self.talk.settle(
            Moment::now(),
            self.drawn.last(),
            self.escapes.last(self.terminal),
        );
        self.talk.under_way() || (self.talk.launching() && !self.overdue())
    }

    /// Whether the launch's message should have begun its turn by now: a login
    /// or trust screen may be in its way.
    fn overdue(&self) -> bool {
        self.talk.launching() && self.opened.elapsed() >= self.taken_within
    }

    /// Whether it should have run a hook by now and ran none: a login or trust
    /// screen may be waiting for the person, and an Enter would answer it.
    fn unreached(&self) -> bool {
        !self.reached && self.opened.elapsed() >= self.taken_within
    }

    /// Its session's transcript: the file a hook named, else where Claude Code
    /// keeps it.
    fn transcript_path(&self) -> Option<PathBuf> {
        self.transcript.clone().or_else(|| {
            let home = self.home.as_ref()?;
            Some(transcript_path(home, &self.cwd, self.session.as_str()))
        })
    }

    /// Hears what the transcript told since the last read.
    fn read_transcript(&mut self) {
        let Some(path) = self.transcript_path() else {
            return;
        };
        let lines = self
            .tail
            .appended(&path, &mut |text| tracing::warn!("{text}"));
        let mut turns = transcript_turns(lines.as_slice());
        turns.retain(|line| line.at >= self.since);
        self.talk.read(&turns, Moment::now());
        self.interrupts.extend(
            transcript_interrupts(lines.as_slice())
                .into_iter()
                .filter(|line| line.at >= self.since),
        );
        if let Some(why) = transcript_refusal(lines.as_slice()) {
            self.refusal = Some(why);
        }
        self.scheduled
            .extend(transcript_scheduled(lines.as_slice()));
    }

    /// Whether the prompt `payload` tells of is a note's, which holds it, or
    /// the person's, which lets it act (D53).
    fn hears_prompt(&mut self, payload: &Value) {
        let Some(prompt) = payload["prompt"].as_str() else {
            return;
        };
        let turn = payload["prompt_id"].as_str();
        if is_notification(prompt) {
            // One taken into the turn the person typed into is part of it.
            let joins = turn.is_some() && turn == self.typed.as_deref();
            if let Some(wake) = self.wakes_on(prompt)
                && !joins
            {
                self.woken.set(true);
                if wake.of_child {
                    self.woken.set_by_child();
                }
            }
        } else if !is_loop_tick(prompt)
            && !is_sent_by_no_person(prompt)
            && !self.scheduled.contains(prompt)
        {
            self.typed = turn.map(str::to_string);
            self.woken.set(false);
        }
    }

    /// It is on `session` now, by `/clear` or `/resume`, and left the
    /// transcript `from`.
    fn moves(&mut self, session: SessionId, from: Option<PathBuf>) {
        self.used.cost_left += self.used.cost_of(self.cost_usd).unwrap_or(0.0);
        self.session = session;
        self.session_ended = false;
        self.heard = false;
        self.cost_usd = None;
        self.resumed = false;
        let to = self.transcript_path();
        if to != from {
            if let Some(from) = from {
                self.used.left.push((from, self.used.offset));
            }
            // What an earlier `claude` used there isn't the run's.
            let (length, used) = to.as_deref().map_or((0, false), |path| {
                let kept = fs::read(path).unwrap_or_default();
                let used = transcript_usage(kept.as_slice()).turns > 0;
                (u64::try_from(kept.len()).unwrap_or(0), used)
            });
            self.resumed = used;
            // It may be back in one it left.
            let known = self
                .used
                .left
                .iter()
                .position(|(left, _)| Some(left) == to.as_ref());
            self.used.offset = known.map_or(length, |at| self.used.left.remove(at).1);
        }
        self.used.cost_before = (!self.resumed).then_some(0.0);
    }
}

impl<'a> Conductor<'a> {
    pub(crate) fn new(tools: ConductorTools<'a>) -> Self {
        let notes = notes::Notes::new(Queue::in_folder(&conductor_folder(&tools)));
        Self {
            tools,
            open: None,
            quick_ends: 0,
            failure: None,
            heard: HashSet::new(),
            costs: HashMap::new(),
            notes,
            reported: false,
        }
    }

    /// Tells `tools.stuck` when the open one is, or no longer is, one that
    /// hasn't reached its session in time.
    fn report(&mut self) {
        let unreached = self.open.as_ref().is_some_and(|open| {
            // A turn under way hears its own events.
            open.under_way.is_none() && open.unreached()
        });
        tell_stuck(&self.tools, &mut self.reported, unreached);
    }

    /// Whether it is in a turn, a run's or not.
    pub(crate) fn busy(&mut self) -> bool {
        self.open
            .as_mut()
            .is_some_and(|open| open.busy() || self.notes.waking(open.taken_within))
    }

    /// Whether a run's message is still to be typed: its turn isn't the
    /// launch's nor one the person began.
    pub(crate) fn turn_waits(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.under_way.is_none())
    }

    /// Its terminal, while it is open.
    pub(crate) fn terminal(&self) -> Option<TerminalId> {
        self.open.as_ref().map(|open| open.terminal)
    }

    /// Makes the `Conductor` want true: hears the open one, then opens one if
    /// the patch wants it and none is live. Whether that recorded anything.
    pub(crate) fn keep(&mut self, ledger: &mut Ledger<'_>) -> anyhow::Result<bool> {
        if let Some(failure) = self.failure.take() {
            return Err(failure);
        }
        let changed = self.serve(ledger)?;
        let opened = self.open_if_wanted(ledger)?;
        self.deliver(ledger);
        self.report();
        Ok(opened || changed)
    }

    /// Hears the open Conductor beside what the patch does. One that can't be
    /// kept open is no reason to lose a live step's result, so that waits for
    /// [`Self::keep`], and no other opens until then. Whether that recorded
    /// anything.
    pub(crate) fn serve_beside(&mut self, ledger: &mut Ledger<'_>) -> bool {
        if self.failure.is_some() {
            return false;
        }
        let changed = self.serve(ledger).unwrap_or_else(|error| {
            self.failure = Some(error);
            true
        });
        self.deliver(ledger);
        self.report();
        changed
    }

    /// Hears what arrived from the open Conductor; one that ended is recorded
    /// closed and opened again. Whether that recorded anything.
    fn serve(&mut self, ledger: &mut Ledger<'_>) -> anyhow::Result<bool> {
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
            match open.next_event(Duration::ZERO) {
                Some(Event::Hook(call)) => changed |= self.hear(ledger, call)?,
                Some(Event::Exited(report)) => open.exit = Some(report),
                None => break,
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
            // Handed over and never taken: the next one gets them.
            self.notes.requeue();
            if open.heard {
                self.heard.insert(open.session.as_str().to_string());
            }
            if let Some(cost) = open.cost_usd {
                self.costs.insert(open.session.as_str().to_string(), cost);
            }
            self.tools.escapes.forget(open.terminal);
            self.tools.hooks.tokens.retire(&open.token);
            // One that already ended is the goal.
            let _ = self.tools.host.kill(&open.terminal);
        }
        self.report();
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

    /// Whether `claude` has `session` to resume: it keeps one only once it got
    /// a message, deletes it when it is old, and refuses `--resume` of any
    /// other. Its transcript decides, or what was heard where nobody can look.
    fn resumable(&self, ledger: &Ledger<'_>, session: &SessionId) -> bool {
        has_transcript(
            self.tools.environment.get(),
            self.tools.home.as_deref(),
            session.as_str(),
        )
        .unwrap_or_else(|| {
            self.heard.contains(session.as_str()) || ledger.carried.ended_in(session)
        })
    }

    /// Opens a Conductor if the patch wants one and none is live: on its
    /// session if `claude` has it, with the message of the session run that
    /// waits for it, or with the brief while a workflow it directs is under
    /// way. Any other opens with no message: nobody asked it for anything, and
    /// a session's finished work isn't to be done again. A run whose workdir
    /// is still to be put back is told by its turn, once it is.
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
        let session = match session {
            Some(session) => session,
            None => ledger.ids.session()?,
        };
        let resume = self.resumable(ledger, &session);
        let restores = wants
            .iter()
            .any(|want| matches!(want, PatchWant::Restore { .. }));
        let run = wants.iter().find_map(|want| match want {
            PatchWant::Run { key, message, .. } if ledger.carried.in_session() && !restores => {
                Some((key.clone(), message.clone()))
            }
            _ => None,
        });
        let launched = run.is_some();
        let brief = ledger.carried.brief_text();
        let message = match run {
            Some((key, message)) => {
                let events = &mut *ledger.events;
                let message = ledger
                    .carried
                    .turn_message(&key, message, &mut |text| events.warning(text));
                told(resume, &brief, &message)
            }
            None if !resume && !restores && ledger.carried.in_workflow() => {
                let opening = ledger.carried.opening();
                opening_message(opening.skill.as_ref(), opening.prompt.as_deref(), &brief)
            }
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
        let opening = ledger.carried.opening();
        // Only the opening message calls the skill, and no run is launched with
        // it. Any other launch goes on without one that is gone by now.
        let calls_skill = !launched && !message.is_empty();
        let plugin = match self.write_plugin(ledger, &opening) {
            Ok(plugin) => plugin,
            Err(error) if !calls_skill => {
                ledger.events.warning(&format!(
                    "opening the Conductor without its skill: {error:#}"
                ));
                None
            }
            Err(error) => return Err(error),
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
            model: opening.model.as_deref(),
            effort: opening.effort,
            plugin_dir: plugin.as_deref(),
            jobs: run_jobs(),
            claude: &self.tools.claude,
            settings: &settings,
            socket: Some(&self.tools.hooks.socket),
            patchbay: patchbay_binary().as_deref(),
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
        env.extend(spec.env.iter().cloned());
        let version = claude_version(&spec.program, &env, &self.tools.ending)
            .unwrap_or_else(|| "unknown".to_string());
        // A stop may have come while the login shell or the version was read:
        // open nothing.
        if self.tools.ending.asked() {
            return Ok(());
        }
        let (sender, events) = channel();
        // A workflow's `[conductor]` prompt or skill may say what to do on a
        // milestone, so its own notes never hold its connections (D53).
        let woken = NoteWoken::default();
        // `--resume` brings its cron jobs back, so a turn may start with nobody
        // there, and what the person typed before is over.
        woken.set(resume);
        // Nor is a reopening the person typing, which a child's note waits for.
        if self.notes.held_by_child() {
            woken.set_by_child();
        }
        let prompted = opening
            .prompt
            .as_ref()
            .is_some_and(|prompt| !prompt.trim().is_empty());
        let held = if prompted || opening.skill.is_some() {
            woken.held_by_children_only()
        } else {
            woken.clone()
        };
        let token = self.issue_token(held, sender.clone());
        env.push(("PATCHBAY_TOKEN".to_string(), token.as_str().to_string()));
        // Says the token is a Conductor's, and of which patch (D53).
        env.push((
            "PATCHBAY_CONDUCTOR".to_string(),
            self.tools.patch.to_string(),
        ));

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
        let drawn = Drawn::new();
        let cost_usd = self.costs.get(session.as_str()).copied().filter(|_| resume);
        // From where it ends now: what an earlier Conductor did is over.
        let kept = self
            .tools
            .home
            .as_deref()
            .map(|home| transcript_path(home, &spec.cwd, session.as_str()));
        let length = kept
            .as_deref()
            .map_or(0, |path| fs::metadata(path).map_or(0, |meta| meta.len()));
        let tail = Tail::from(kept.as_deref(), length);
        let scheduled = kept
            .as_deref()
            .filter(|_| resume)
            .and_then(|path| fs::File::open(path).ok())
            .map(|file| transcript_scheduled(BufReader::new(file)))
            .unwrap_or_default();
        let since = tail.launched;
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
            talk: Talk::launched(!message.is_empty()),
            woken,
            wakes: Vec::new(),
            typed: None,
            scheduled: scheduled.into_iter().collect(),
            taken_within: delay("PATCHBAY_TAKEN_WITHIN_MS", TAKEN_WITHIN),
            drawn: drawn.clone(),
            escapes: self.tools.escapes.clone(),
            briefed: resume || !message.is_empty(),
            heard: false,
            reached: false,
            kept: None,
            exit: None,
            session_ended: false,
            resumed: resume,
            cost_usd,
            home: self.tools.home.clone(),
            transcript: None,
            tail,
            interrupts: Vec::new(),
            refusal: None,
            since,
            used: Used::default(),
            waiter: None,
            wake_age: delay("PATCHBAY_WAKE_AGE_MS", notes::WAKE_AGE),
        });
        match spawned {
            Ok(output) => {
                self.follow(output, (recording, drawn), sender);
                self.wake_when_overdue();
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

    /// Wakes the actor once the Conductor just opened should have reached its
    /// session: one that waits on a screen sends nothing that would.
    fn wake_when_overdue(&self) {
        let Some(open) = &self.open else {
            return;
        };
        let within = open.taken_within;
        let wake = Arc::clone(&self.tools.wake);
        self.tools.handle.spawn(async move {
            tokio::time::sleep(within).await;
            wake();
        });
    }

    /// The `patchbay` plugin that carries a `[conductor]` table's skill,
    /// written fresh for each launch.
    fn write_plugin(
        &self,
        ledger: &Ledger<'_>,
        opening: &Opening,
    ) -> anyhow::Result<Option<PathBuf>> {
        let Some(skill) = &opening.skill else {
            return Ok(None);
        };
        let workdir = ledger.workdir();
        let folder = skill_folder(
            skill,
            workdir.as_deref(),
            &ledger.carried.repo()?,
            self.tools.home.as_deref(),
        )?;
        let plugin = conductor_folder(&self.tools).join("plugin");
        write_run_plugin(&plugin, skill, &folder)
            .with_context(|| format!("couldn't write the plugin at {}", plugin.display()))?;
        Ok(Some(plugin))
    }

    /// The Conductor's `settings.json`, written fresh for each launch.
    fn write_settings(&self) -> anyhow::Result<PathBuf> {
        let folder = conductor_folder(&self.tools);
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
    fn issue_token(&self, woken: NoteWoken, events: Sender<Event>) -> RunToken {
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
        self.tools
            .hooks
            .tokens
            .issue_conductor(self.tools.patch, woken, calls)
    }

    /// Records the terminal's output until its program ends.
    fn follow(
        &self,
        mut output: Subscription,
        (recording, drawn): (Recording, Drawn),
        events: Sender<Event>,
    ) {
        let wake = Arc::clone(&self.tools.wake);
        self.tools.handle.spawn(async move {
            let clock = SystemClock;
            let mut ended = None;
            while let Some(chunk) = output.next().await {
                match chunk {
                    Output::Bytes(bytes) => {
                        drawn.now();
                        recording.output(clock.now(), &bytes);
                    }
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
        // The launch's own message is the daemon's, and a background task's
        // notification is nobody's: only what the person typed is theirs. On a
        // session phase with no run live, it is what `patch.continue` would
        // record.
        self.notes.heard(&call.params);
        let heard = note(open, &call.params);
        self.notes.keep_hold(open.woken.by_child());
        if heard != Heard::Message || !ledger.carried.in_session() || run_wanted(ledger) {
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

/// What a Conductor is told: `message`, after the brief when it never got it.
fn told(briefed: bool, brief: &str, message: &str) -> String {
    if briefed || message.contains(brief) {
        message.to_string()
    } else {
        format!("{brief}\n\n{message}")
    }
}

/// Keeps what any hook of the Conductor's tells of its session and its turn,
/// after what the transcript told before a turn's hook. What it told of the
/// turn.
fn note(open: &mut Open, hook: &RunHookParams) -> Heard {
    let payload = &hook.payload;
    let before = open.transcript_path();
    if let Some(path) = payload["transcript_path"].as_str() {
        let path = Some(PathBuf::from(path));
        if path != before {
            // What it still says of the turn, before it is left.
            open.read_transcript();
        }
        open.transcript = path;
    }
    if let Some(session) = payload["session_id"]
        .as_str()
        .and_then(|id| SessionId::new(id).ok())
        && session != open.session
    {
        open.moves(session, before);
    }
    match hook.event.as_str() {
        "statusline" => {
            if let Some(cost) = payload["cost"]["total_cost_usd"].as_f64() {
                open.cost_usd = Some(cost);
            }
        }
        "user-prompt-submit" | "stop" => {
            open.heard = true;
            // First, as only the transcript tells of a cron job that a turn
            // with no `Stop` made.
            open.read_transcript();
            open.hears_prompt(payload);
            if let Some(crons) = payload["session_crons"].as_array() {
                let prompts = crons.iter().filter_map(|cron| cron["prompt"].as_str());
                open.scheduled.extend(prompts.map(str::to_string));
            }
        }
        "stop-failure" => open.read_transcript(),
        "session-end" => {
            open.session_ended = true;
            open.read_transcript();
            open.since = Timestamp::now();
        }
        _ => {}
    }
    open.talk.hear(hook, Moment::now())
}
