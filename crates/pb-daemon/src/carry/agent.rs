//! Agent and route steps' runs: headless `claude -p` in the run's workdir.
//! The session is recorded while the process runs; a clean exit lets the
//! handoff gate decide, any other exit makes the run exited (D36, D37).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use anyhow::Context;
use jiff::Timestamp;
use pb_core::{
    CommitSha, Continuation, HandoffCheck, HandoffSha, HarnessId, Outcome, PatchCommand,
    PatchEvent, RunKey, SessionId, SkillRef, Step, StepMode, TerminalId, WantKind, Workflow,
    handoff_path,
};
use pb_git::{RestorePointName, RunBoundary};
use pb_harness::claude_code::{
    FirstMessage, HeadlessRun, LaunchSpec, ReportRule, Resume as SessionResume, RunSettings,
    Signal, StepRef, continue_interactive, continue_session, first_message, headless, interactive,
    jobs_for, settings,
};
use pb_harness::report_file;
use pb_proto::{RunHookParams, RunHookResult};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::harness_ask::{HeldAsk, HookWorld, asks_the_person, says_a_tool_ran};
use super::interrupt::{Interrupts, refuse_late};
use super::review::Reviewed;
use super::{
    AgentRun, AgentSignal, Asking, CarriedPatch, EventSink, GatePassed, Ledger, RunEnd,
    RunRecording, ShellEnd, Turn, TypeAsked, World, exit_code, symlink_under, take_point,
    take_restore_point, within, write_handoff,
};
use crate::log::PatchLog;
use crate::skills::{run_plugin_dir, skill_folder, skill_of, write_run_plugin};

/// How many runs are going, across every patch the daemon carries; one that
/// waits for review isn't. Each splits the machine's cores with the others
/// (`jobs_for`).
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// Counts a run as going until it is dropped.
struct Running;

impl Running {
    fn enter() -> Self {
        RUNNING.fetch_add(1, Ordering::Relaxed);
        Running
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::Relaxed);
    }
}

/// How many runs count as going now.
#[cfg(test)]
pub(crate) fn running() -> u32 {
    RUNNING.load(Ordering::Relaxed)
}

/// The run's share of the cores: its build jobs and test threads.
pub(crate) fn run_jobs() -> u32 {
    let cores = std::thread::available_parallelism().map_or(2, |cores| cores.get());
    jobs_for(
        u32::try_from(cores).unwrap_or(u32::MAX),
        RUNNING.load(Ordering::Relaxed),
    )
}

impl CarriedPatch {
    /// Runs agent or route step `step` as run `key`: starts `claude`, records
    /// `TerminalStarted` once it runs and the session from its `init` line,
    /// then how it ended. A `claude` that never starts is a failed `run` want;
    /// one stopped with the daemon is recorded as nothing past what it said.
    pub(super) fn run_agent(
        &mut self,
        log: &mut PatchLog,
        world: &mut World<'_>,
        key: &RunKey,
        step: &Step,
        continuation: Option<Continuation>,
        message: Option<String>,
    ) -> anyhow::Result<RunEnd> {
        let patch = self.patch.context("the patch has no id")?;
        let workdir = self.workdir.clone().context("the patch has no workdir")?;
        let seq = *self.seqs.get(key).context("the run was never spawned")?;
        let handoff = handoff_path(&workdir, seq, key);
        // A session phase's run is a turn of the open Conductor: no launch.
        let brief = self.brief_text();
        let conductor = world.agents.turn_terminal().filter(|_| self.session);
        let mut running = None;
        // When Claude Code last took a message.
        let mut prompted: Option<Timestamp> = None;
        let mut launch = None;
        let mut turn = None;
        if conductor.is_some() {
            turn = Some(self.turn_message(key, message, &mut |text| world.warn(text)));
        } else {
            let plugin = match self.write_plugin(world, key, step) {
                Ok(plugin) => plugin,
                Err(error) => {
                    self.fail_run(log, world, format!("{error:#}"))?;
                    return Ok(RunEnd::Ended);
                }
            };
            let settings = match self.write_settings(world, key, step) {
                Ok(settings) => settings,
                Err(error) => {
                    self.fail_run(log, world, format!("{error:#}"))?;
                    return Ok(RunEnd::Ended);
                }
            };
            running = Some(Running::enter());
            launch = Some(self.launch_spec(
                world,
                (key, step),
                (&continuation, message),
                (&handoff, plugin.as_deref(), &settings),
            )?);
        }
        let points = world.restore_points.open(&workdir);
        let point = |at| RestorePointName {
            patch,
            run: key.clone(),
            at,
        };
        // A turn's is taken right before its message goes: an earlier turn may
        // still be changing files.
        let mut start_point = match conductor {
            Some(_) => None,
            None => take_restore_point(world, &points, &point(RunBoundary::Start)),
        };
        let terminal = conductor.unwrap_or_else(|| world.ids.terminal());
        let mode = self.run_mode(step, conductor.is_some());

        // Where the run waits for the Conductor's earlier turn, that turn is
        // what there is to interrupt.
        if !world.agents.turn_waits() || conductor.is_none() {
            refuse_late(world.live.as_deref_mut());
        }
        let mut spawned = false;
        let mut failure: Option<anyhow::Error> = None;
        // Whether the run hit a usage limit, and its reset time if told.
        let mut limit: Option<Option<Timestamp>> = None;
        let clock = world.clock;
        let events = &mut *world.events;
        let recordings = world.recordings;
        let run_recording = &mut world.run;
        let ids = &mut *world.ids;
        let live = &mut world.live;
        let ending = world.ending;
        let mut held: Option<HeldAsk> = None;
        let gate = GatePassed::default();
        let mut interrupts = Interrupts::default();
        let terminal_run = mode == StepMode::Interactive;
        let agents = &mut *world.agents;
        let (interrupt, passed) = (interrupts.asked.clone(), gate.clone());
        let typing = TypeAsked::default();
        let typed = typing.clone();
        let asking = Asking::default();
        let asked = asking.clone();
        let mut on = |signal| {
            let now = clock.now();
            match signal {
                AgentSignal::Hook(call) => {
                    let asks = asks_the_person(&call.params.event);
                    if asks {
                        // A new request can come before a tick saw the old hook go,
                        // and settles it: no reason is waited for any more.
                        if let Some(held) = held.as_mut() {
                            held.reason_may_follow = false;
                        }
                        match self.release_gone_hook(
                            log,
                            (&mut *events, clock),
                            (key, terminal),
                            (&mut held, ending.asked()),
                        ) {
                            Ok(true) => {
                                if let Some(live) = live.as_mut() {
                                    live.asks_changed(self.open_asks());
                                }
                            }
                            Ok(false) => {}
                            Err(error) => {
                                failure.get_or_insert(error);
                            }
                        }
                    }
                    let hook_world = HookWorld {
                        clock,
                        ids: &mut *ids,
                        events: &mut *events,
                    };
                    if asks && failure.is_some() {
                        // The run reports a failure once it ends: an ask held now
                        // would keep claude waiting on its hook until it times out.
                        asking.unanswered();
                        let _ = call.reply.send(Ok(RunHookResult::new(None)));
                        return;
                    }
                    if asks {
                        match self.open_harness_ask(log, hook_world, (key, terminal), &call.params)
                        {
                            Ok(Some((ask, waits))) => {
                                held = Some(HeldAsk {
                                    ask,
                                    waits,
                                    reply: call.reply,
                                    reason_may_follow: terminal_run,
                                    gone: None,
                                });
                                if let Some(live) = live.as_mut() {
                                    live.asks_changed(self.open_asks());
                                }
                            }
                            Ok(None) => {
                                // Claude Code asks in the terminal instead.
                                asking.unanswered();
                                let _ = call.reply.send(Ok(RunHookResult::new(None)));
                            }
                            Err(error) => {
                                failure.get_or_insert(error);
                                asking.unanswered();
                                let _ = call.reply.send(Ok(RunHookResult::new(None)));
                            }
                        }
                        return;
                    }
                    if says_a_tool_ran(&call.params.event) {
                        if failure.is_none() {
                            match self.tool_ran(log, hook_world, &call.params.payload, &mut held) {
                                Ok(true) => {
                                    if let Some(live) = live.as_mut() {
                                        live.asks_changed(self.open_asks());
                                    }
                                }
                                Ok(false) => {}
                                Err(error) => failure = Some(error),
                            }
                        }
                        let _ = call.reply.send(Ok(RunHookResult::new(None)));
                        return;
                    }
                    // Under review it idled; a message sets it working again.
                    if call.params.event == "user-prompt-submit" {
                        prompted = Some(now);
                        running.get_or_insert_with(Running::enter);
                    }
                    // Where the run's terminal stays open, a stop that
                    // asks for review is recorded now, with its own end.
                    let mut end = |events: &mut dyn EventSink| {
                        take_point(&points, &point(RunBoundary::End), &mut |text| {
                            events.warning(text);
                        })
                    };
                    let end: Option<EndPoint<'_>> = terminal_run.then_some(&mut end);
                    let gated = self.hook(
                        log,
                        hook_world,
                        (key, terminal),
                        (&handoff, end),
                        &call.params,
                    );
                    if call.params.event == "stop" {
                        gate.judge_stop(matches!(gated, Ok(Gated::Passed)));
                    }
                    let reply = match gated {
                        Ok(Gated::Passed) => None,
                        Ok(Gated::Refused(reply)) => {
                            // Under review it idled; now it works again.
                            running.get_or_insert_with(Running::enter);
                            Some(reply)
                        }
                        Ok(Gated::Reviewing) => {
                            // It idles until its answer, maybe for days.
                            running = None;
                            if let Some(live) = live.as_mut() {
                                live.asks_changed(self.open_asks());
                            }
                            None
                        }
                        Ok(Gated::Not) => {
                            // Out of blocks: the review stands and the run idles.
                            if call.params.event == "stop" && self.review_ask(key).is_some() {
                                running = None;
                            }
                            None
                        }
                        Err(error) => {
                            failure.get_or_insert(error);
                            None
                        }
                    };
                    let _ = call.reply.send(Ok(RunHookResult::new(reply)));
                    return;
                }
                AgentSignal::Tick => {
                    if failure.is_some() {
                        // Nothing more is recorded; let a held hook go, no decision,
                        // so claude carries on and the run can end and report.
                        if let Some(held) = held.take() {
                            asking.unanswered();
                            let _ = held.reply.send(Ok(RunHookResult::new(None)));
                        }
                        return;
                    }
                    let result = self.live_ask(
                        log,
                        (&mut *events, &mut *ids, clock),
                        (key, terminal),
                        (&mut held, ending.asked()),
                        live.as_mut().map(|live| &mut **live),
                    );
                    match result {
                        Ok(Some(Reviewed::Ends)) => gate.pass(),
                        Ok(Some(Reviewed::Types(message))) => typing.ask(message),
                        Ok(None) => {}
                        Err(error) => failure = Some(error),
                    }
                    // A `Tick` comes before the terminal types anything.
                    asking.set(held.is_some());
                    if failure.is_none()
                        && let Some(live) = live.as_mut()
                    {
                        interrupts.take_from(key, &mut **live);
                        let ledger = Ledger {
                            carried: self,
                            log,
                            events: &mut *events,
                            clock,
                            ids: &mut *ids,
                        };
                        failure = live.terminals(ledger).err();
                    }
                    return;
                }
                AgentSignal::InterruptSent(_) | AgentSignal::TranscriptInterrupted(_) => {
                    if failure.is_some() {
                        return;
                    }
                    let hook_world = HookWorld {
                        clock,
                        ids: &mut *ids,
                        events: &mut *events,
                    };
                    let changed = match signal {
                        AgentSignal::InterruptSent(sent) => self.interrupt_sent(
                            log,
                            hook_world,
                            key,
                            (&mut interrupts, &mut held, !terminal_run),
                            sent,
                        ),
                        AgentSignal::TranscriptInterrupted(line) => {
                            // Under review it idles again, with no stop to say
                            // so, unless a message came after the interrupt.
                            if self.review_ask(key).is_some()
                                && prompted.is_none_or(|prompted| line.at >= prompted)
                            {
                                running = None;
                            }
                            self.transcript_interrupted(
                                log,
                                hook_world,
                                key,
                                (&mut interrupts, &mut held),
                                line,
                            )
                        }
                        _ => Ok(false),
                    };
                    match changed {
                        Ok(true) => {
                            if let Some(live) = live.as_mut() {
                                live.asks_changed(self.open_asks());
                            }
                        }
                        Ok(false) => {}
                        Err(error) => failure = Some(error),
                    }
                    return;
                }
                AgentSignal::Starting => {
                    start_point = take_point(&points, &point(RunBoundary::Start), &mut |text| {
                        events.warning(text);
                    });
                    return;
                }
                AgentSignal::Shown(text) => {
                    if let Some(run) = run_recording {
                        run.recording.output(now, &text);
                    }
                    return;
                }
                AgentSignal::Result(result) => {
                    if let Some(run) = run_recording {
                        run.result = Some(result);
                    }
                    return;
                }
                AgentSignal::Warned(text) => {
                    let text = format!("{key}: {text}");
                    events.warning(&text);
                    if let Some(run) = run_recording {
                        run.recording.warning(now, &text);
                    }
                    return;
                }
                AgentSignal::Typed(Err(error)) => {
                    // The run waits for its comments: with its terminal
                    // ended, its session is resumed with them.
                    events.warning(&format!("{key}: comments not sent: {error}"));
                    gate.pass();
                    return;
                }
                _ => {}
            }
            if failure.is_some() {
                return;
            }
            let cmd = match signal {
                AgentSignal::Typed(Ok(())) => {
                    running = Some(Running::enter());
                    PatchCommand::TerminalStarted {
                        key: key.clone(),
                        terminal,
                        restore_point: None,
                        now,
                    }
                }
                AgentSignal::Spawned => {
                    spawned = true;
                    *run_recording = Some(RunRecording {
                        recording: match conductor {
                            Some(_) => recordings.turn(terminal),
                            None => recordings.begin(terminal, now),
                        },
                        began: now,
                        result: None,
                        end: None,
                    });
                    PatchCommand::TerminalStarted {
                        key: key.clone(),
                        terminal,
                        restore_point: start_point.clone(),
                        now,
                    }
                }
                AgentSignal::Stream(Signal::SessionStarted { session, version }) => {
                    PatchCommand::SessionStarted {
                        key: key.clone(),
                        session,
                        harness: HarnessId::ClaudeCode,
                        version,
                        cwd: workdir.clone(),
                        now,
                    }
                }
                AgentSignal::Stream(Signal::LimitReached { resets_at }) => {
                    limit = Some(Some(resets_at));
                    return;
                }
                AgentSignal::LimitReached => {
                    limit = Some(None);
                    return;
                }
                _ => return,
            };
            if let Err(error) = self.record_if_new(log, &mut *events, &cmd) {
                failure = Some(error);
            }
        };
        let done = match (launch, turn) {
            (Some((spec, session)), _) => Some(agents.run(
                AgentRun {
                    spec,
                    mode,
                    terminal,
                    session,
                    gate: passed,
                    interrupt,
                    typing: typed,
                    asking: asked,
                },
                &mut on,
            )),
            (None, turn) => agents.turn(
                Turn {
                    message: turn.unwrap_or_default(),
                    brief,
                    interrupt,
                },
                &mut on,
            ),
        };
        interrupts.refuse_waiting();
        refuse_late(world.live.as_deref_mut());
        if let (Some(run), Some(done)) = (&mut world.run, &done) {
            run.end = Some(done.end.clone());
        }
        if let Some(error) = failure {
            return Err(error);
        }
        let Some(done) = done else {
            return Ok(RunEnd::Ended);
        };
        // A review's answer recorded the run's end, or that its comments
        // wait for a session to resume: nothing is left to record of it.
        if spawned && done.end != ShellEnd::Stopped && !self.live.contains_key(key) {
            world.end_recording();
            return Ok(RunEnd::Ended);
        }
        let reviewing = self.review_point(key);
        // The limit wins over how the process ended: its handoff, report and
        // exit code count for nothing. Recorded once the process is gone, so
        // the run's end restore point is there to take. A stop still stops
        // patchbayd: the limit ask waits for the next resume.
        if let Some(resets_at) = limit.filter(|_| spawned) {
            let cmd = PatchCommand::LimitReached {
                key: key.clone(),
                terminal,
                resets_at,
                restore_point: reviewing.unwrap_or_else(|| {
                    take_restore_point(world, &points, &point(RunBoundary::End))
                }),
                ask: world.ids.ask(),
                now: world.clock.now(),
            };
            world.end_recording();
            self.record(log, world, cmd)?;
            if done.end == ShellEnd::Stopped {
                return Ok(RunEnd::Stopped);
            }
            return Ok(RunEnd::Ended);
        }
        if done.end == ShellEnd::Stopped {
            world.end_recording();
            return Ok(RunEnd::Stopped);
        }
        if !spawned {
            let error = match done.end {
                ShellEnd::NotStarted(reason) => reason,
                other => format!("{other:?}"),
            };
            self.fail_run(log, world, error)?;
            return Ok(RunEnd::Ended);
        }
        let reason = match &done.end {
            ShellEnd::NotStarted(reason) | ShellEnd::Unread(reason) => Some(reason.clone()),
            _ => None,
        };
        if let Some(reason) = &reason {
            world.warn(&format!("{key}: {reason}"));
        }
        // A run under review keeps what its stop held, however its
        // terminal ended.
        let end_point = match reviewing.clone() {
            Some(held) => held,
            None => take_restore_point(world, &points, &point(RunBoundary::End)),
        };
        // `claude -p` exits 0 on SIGINT too: an interrupted turn was cut off,
        // never finished, so nothing routes on it.
        let cut_off = !terminal_run && interrupts.sent();
        if done.end == ShellEnd::Exit(0) && !cut_off && reviewing.is_none() {
            self.turn_ended(log, world, key, terminal, &handoff, end_point)?;
            return Ok(RunEnd::Ended);
        }
        let cmd = PatchCommand::TerminalExited {
            reason,
            exit: exit_code(&done.end),
            key: key.clone(),
            terminal,
            outcome: None,
            handoff: None,
            restore_point: end_point,
            ask: world.ids.ask(),
            now: world.clock.now(),
        };
        world.end_recording();
        self.record(log, world, cmd)?;
        Ok(RunEnd::Ended)
    }

    /// Records that run `key`'s `run` want failed: a failed(run) ask follows.
    fn fail_run(
        &mut self,
        log: &mut PatchLog,
        world: &mut World<'_>,
        error: String,
    ) -> anyhow::Result<()> {
        let cmd = PatchCommand::EffectFailed {
            want: WantKind::Run,
            error,
            ask: world.ids.ask(),
            now: world.clock.now(),
        };
        self.record(log, world, cmd)
    }

    /// The run's own `patchbay` plugin, written fresh for this launch so a
    /// Continue sees where the skill is now; none for a step with no skill.
    /// The skill missing now is an error, as it is a failed `run` want.
    fn write_plugin(
        &self,
        world: &World<'_>,
        key: &RunKey,
        step: &Step,
    ) -> anyhow::Result<Option<PathBuf>> {
        let Some(skill) = skill_of(step) else {
            return Ok(None);
        };
        let patch = self.patch.context("the patch has no id")?;
        let seq = *self.seqs.get(key).context("the run was never spawned")?;
        let repo = self.repo()?;
        let folder = skill_folder(skill, self.workdir.as_deref(), &repo, world.home)?;
        let patch_dir = world.data.join("patches").join(patch.to_string());
        let plugin = run_plugin_dir(&patch_dir, seq, key);
        write_run_plugin(&plugin, skill, &folder)
            .with_context(|| format!("couldn't write the plugin at {}", plugin.display()))?;
        Ok(Some(plugin))
    }

    /// The run's `settings.json`, beside its plugin folder and written fresh
    /// for each launch. It holds the step's rules and, where a daemon listens
    /// and `patchbay` is beside it, the `Stop`, permission and question hooks
    /// (#218): a hook command that can't reach a daemon blocks every stop.
    fn write_settings(
        &self,
        world: &World<'_>,
        key: &RunKey,
        step: &Step,
    ) -> anyhow::Result<PathBuf> {
        let patch = self.patch.context("the patch has no id")?;
        let seq = *self.seqs.get(key).context("the run was never spawned")?;
        let patch_dir = world.data.join("patches").join(patch.to_string());
        let run_dir = run_plugin_dir(&patch_dir, seq, key)
            .parent()
            .map(Path::to_path_buf)
            .context("the run has no folder")?;
        let permissions = match step {
            Step::Agent(step) => step.permissions.as_ref(),
            Step::Route(step) => step.permissions.as_ref(),
            _ => None,
        };
        let patchbay = world.agents.socket().and_then(|_| patchbay_binary());
        let file = settings(&RunSettings {
            mode: step_mode(step),
            patchbay: patchbay.as_deref(),
            permissions,
        });
        let path = run_dir.join("settings.json");
        fs::create_dir_all(&run_dir)
            .and_then(|()| fs::write(&path, file.to_string()))
            .with_context(|| format!("couldn't write the settings at {}", path.display()))?;
        Ok(path)
    }

    /// What starts `claude` for run `key`: a fresh session, or `continuation`.
    fn launch_spec(
        &self,
        world: &mut World<'_>,
        (key, step): (&RunKey, &Step),
        (continuation, message): (&Option<Continuation>, Option<String>),
        (handoff, plugin_dir, settings): (&Path, Option<&Path>, &Path),
    ) -> anyhow::Result<(LaunchSpec, SessionId)> {
        let workflow = self.workflow.as_ref().context("the patch has no phase")?;
        let workdir = self.workdir.as_ref().context("the patch has no workdir")?;
        let autonomy = self.autonomy.context("the patch has no autonomy")?;
        let step_ref = match step {
            Step::Agent(step) => StepRef::Agent(step),
            Step::Route(step) => StepRef::Route(step),
            other => anyhow::bail!("{key}: {} steps don't run headless", other.kind()),
        };
        let outcomes = outcomes_of(workflow.workflow(), step);
        // A resumed session keeps its id; a fresh or forked one gets a new one.
        let session = match continuation {
            Some(Continuation::Session(session) | Continuation::Resume(session)) => session.clone(),
            _ => world.ids.session()?,
        };
        let first = match continuation {
            // An edge's resume has no person's text: it goes on from the
            // handoff that sent the run back.
            Some(Continuation::Resume(_)) if message.is_none() && self.sent_back.contains(key) => {
                self.previous_handoff(world)
                    .map(|handoff| format!("Previous handoff:\n\n{handoff}"))
                    .unwrap_or_default()
            }
            Some(_) => String::new(),
            None => self.first_message(
                world,
                step_ref,
                skill_of(step),
                message.as_deref(),
                &outcomes,
            ),
        };
        let socket = world.agents.socket();
        let run = HeadlessRun {
            step: step_ref,
            message: match continuation {
                Some(_) => message.as_deref().unwrap_or(&first),
                None => &first,
            },
            workdir,
            session: &session,
            autonomy,
            run: key,
            handoff,
            outcomes: &outcomes,
            jobs: run_jobs(),
            plugin_dir,
            claude: world.claude,
            settings,
            socket: socket.as_deref(),
        };
        let spec = match (step_mode(step), continuation) {
            (StepMode::Interactive, None) => interactive(&run),
            (StepMode::Interactive, Some(Continuation::Session(_) | Continuation::Resume(_))) => {
                continue_interactive(&run, SessionResume::Same)
            }
            (StepMode::Interactive, Some(Continuation::Fork(from))) => {
                continue_interactive(&run, SessionResume::Fork { from })
            }
            (_, None) => headless(&run),
            (_, Some(Continuation::Session(_) | Continuation::Resume(_))) => {
                continue_session(&run, SessionResume::Same)
            }
            (_, Some(Continuation::Fork(from))) => {
                continue_session(&run, SessionResume::Fork { from })
            }
            (_, Some(_)) => anyhow::bail!("{key}: patchbayd can't resume that way yet"),
        };
        Ok((spec, session))
    }

    /// The first message of a fresh session.
    fn first_message(
        &self,
        world: &mut World<'_>,
        step: StepRef<'_>,
        skill: Option<&SkillRef>,
        note: Option<&str>,
        outcomes: &[Outcome],
    ) -> String {
        let brief = self.brief.as_ref().map(|brief| brief.as_str());
        let previous = self.previous_handoff(world);
        let (prompt, report) = match step {
            StepRef::Agent(step) => (step.prompt.as_deref(), ReportRule::Agent),
            StepRef::Route(step) => (step.prompt.as_deref(), ReportRule::Route(outcomes)),
            _ => (None, ReportRule::Agent),
        };
        first_message(&FirstMessage {
            skill,
            prompt,
            brief: brief.unwrap_or_default(),
            previous_handoff: previous.as_deref(),
            note,
            earlier_runs: self.seqs.len() > 1,
            report,
        })
    }

    /// The text of the newest handoff a run ended with, unless a link in its
    /// way could quote a file from outside the workdir.
    fn previous_handoff(&self, world: &mut World<'_>) -> Option<String> {
        let handoff = self.last_handoff.as_ref()?;
        self.handoff_text(&handoff.path, &mut |text| world.warn(text))
    }

    /// The text of the handoff at `path`, unless a link is in its way.
    pub(super) fn handoff_text(&self, path: &Path, warn: &mut dyn FnMut(&str)) -> Option<String> {
        let workdir = self.workdir.as_ref()?;
        if let Some(link) = symlink_under(workdir, path) {
            warn(&format!(
                "handoff {}: {} is a symlink; not quoted",
                within(workdir, path),
                within(workdir, &link)
            ));
            return None;
        }
        fs::read_to_string(path).ok()
    }

    /// A clean exit: the handoff file and any report for this run go to the
    /// decider, which finishes the run or opens a `no report` ask (D36). A
    /// stop the `Stop` hook already allowed is not gated twice: it recorded
    /// nothing, so this is the run's one pass.
    fn turn_ended(
        &mut self,
        log: &mut PatchLog,
        world: &mut World<'_>,
        key: &RunKey,
        terminal: TerminalId,
        handoff: &Path,
        restore_point: Option<CommitSha>,
    ) -> anyhow::Result<()> {
        let workdir = self.workdir.clone().context("the patch has no workdir")?;
        if self.session {
            write_reply(world, &workdir, handoff);
        }
        let check = read_handoff(&mut |text| world.warn(text), &workdir, handoff);
        let now = world.clock.now();
        if let Some(warning) = self.record_report(log, &mut *world.events, key, handoff, now)? {
            world.warn(&warning);
        }
        let cmd = PatchCommand::TurnEnded {
            key: key.clone(),
            terminal,
            handoff: check,
            can_block: false,
            restore_point,
            ask: world.ids.ask(),
            now: world.clock.now(),
        };
        world.end_recording();
        self.record(log, world, cmd)
    }

    /// Records the outcome the run's report file holds, if it is this run's
    /// and a legal one. Says why when it isn't.
    fn record_report(
        &mut self,
        log: &mut PatchLog,
        events: &mut dyn EventSink,
        key: &RunKey,
        handoff: &Path,
        now: Timestamp,
    ) -> anyhow::Result<Option<String>> {
        match report_file::read(handoff) {
            Ok(Some(report)) if report.run() == key => {
                let cmd = PatchCommand::Report {
                    key: key.clone(),
                    outcome: report.outcome().clone(),
                    now,
                };
                match self.decide(&cmd) {
                    Ok(decided) => {
                        self.append_to(log, events, &decided)?;
                        Ok(None)
                    }
                    Err(error) => Ok(Some(format!("{key}: report ignored: {error}"))),
                }
            }
            Ok(_) => Ok(None),
            Err(error) => Ok(Some(format!("{key}: no report: {error}"))),
        }
    }

    /// A hook of run `key`'s `claude`, answered while the process waits.
    /// `Stop` is the handoff gate: the stop is refused, with the reason, while
    /// the handoff is invalid or a route step has not reported, at most twice
    /// per run (D23). An allowed stop records nothing here: the exit that
    /// follows is the gate's one recorded pass. A reviewed run's terminal
    /// stays open instead (D46): given `end`, its stop records the review.
    /// A valid stop of any other run passes the gate, and an interactive run's
    /// terminal ends once that stop's turn is over (D14): another `Stop` hook
    /// can still send the agent on. A session's stop is never gated, so a
    /// session never ends on its own (D38).
    fn hook(
        &mut self,
        log: &mut PatchLog,
        hook_world: HookWorld<'_>,
        (key, terminal): (&RunKey, TerminalId),
        (handoff, end): (&Path, Option<EndPoint<'_>>),
        hook: &RunHookParams,
    ) -> anyhow::Result<Gated> {
        // A session run's handoff is its last reply, which exists only at its end.
        if hook.event != "stop" || self.session {
            return Ok(Gated::Not);
        }
        let workdir = self.workdir.clone().context("the patch has no workdir")?;
        let check = read_handoff(
            &mut |text| hook_world.events.warning(text),
            &workdir,
            handoff,
        );
        let now = hook_world.clock.now();
        if let Some(warning) =
            self.record_report(log, &mut *hook_world.events, key, handoff, now)?
        {
            hook_world.events.warning(&warning);
        }
        let mut cmd = PatchCommand::TurnEnded {
            key: key.clone(),
            terminal,
            handoff: check,
            can_block: true,
            restore_point: None,
            ask: hook_world.ids.ask(),
            now,
        };
        let decided = match self.decide(&cmd) {
            Ok(decided) => decided,
            Err(error) => {
                hook_world
                    .events
                    .warning(&format!("{key}: stop not gated: {error}"));
                return Ok(Gated::Not);
            }
        };
        let reason = decided.iter().find_map(|event| match event {
            PatchEvent::StopBlocked { reason, .. } => Some(reason.clone()),
            _ => None,
        });
        let reviews = decided
            .iter()
            .any(|event| matches!(event, PatchEvent::ReviewRequested { .. }));
        if let (None, true, Some(end)) = (&reason, reviews, end) {
            if let PatchCommand::TurnEnded { restore_point, .. } = &mut cmd {
                *restore_point = end(&mut *hook_world.events);
            }
            let decided = self.decide(&cmd)?;
            self.append_to(log, hook_world.events, &decided)?;
            return Ok(Gated::Reviewing);
        }
        let Some(reason) = reason else {
            // A stop let go for want of blocks left finishes nothing.
            let valid = decided.iter().any(|event| {
                matches!(
                    event,
                    PatchEvent::RunDone {
                        outcome: Some(_),
                        ..
                    } | PatchEvent::ReviewRequested { .. }
                )
            });
            return Ok(if valid { Gated::Passed } else { Gated::Not });
        };
        self.append_to(log, hook_world.events, &decided)?;
        Ok(Gated::Refused(
            serde_json::json!({"decision": "block", "reason": reason}),
        ))
    }
}

/// What the handoff gate made of a hook.
enum Gated {
    /// Not a gated stop, or one let go without a valid handoff.
    Not,
    /// A valid stop: the run is done once its agent ends.
    Passed,
    /// The stop is refused; the reply tells the agent why.
    Refused(Value),
    /// A valid stop of a reviewed run whose terminal stays open: its review
    /// is recorded.
    Reviewing,
}

/// Takes a run's end restore point, for a stop that keeps its terminal.
type EndPoint<'a> = &'a mut dyn FnMut(&mut dyn EventSink) -> Option<CommitSha>;

/// Where the step's `claude` runs: an agent or route step's own `mode`.
pub(super) fn step_mode(step: &Step) -> StepMode {
    match step {
        Step::Agent(step) => step.mode,
        Step::Route(step) => step.mode,
        _ => StepMode::Headless,
    }
}

/// A session run's handoff is its last reply, which the agent never wrote to
/// a file: the daemon does, so a Follow up starts from it. The agent owns the
/// workdir, so the write never follows a link it left on the way.
fn write_reply(world: &mut World<'_>, workdir: &Path, handoff: &Path) {
    let reply = world
        .run
        .as_ref()
        .and_then(|run| run.result.as_ref())
        .and_then(|result| result.reply.clone())
        .filter(|reply| !reply.trim().is_empty());
    let Some(reply) = reply else {
        return;
    };
    if let Err(error) = write_handoff(workdir, handoff, &format!("{}\n", reply.trim_end())) {
        world.warn(&format!("handoff {}: {error}", within(workdir, handoff)));
    }
}

/// The handoff file as the decider reads it, if the run wrote one. Anything
/// but a plain file, or behind a link in a folder, counts as none: it could
/// point outside the workdir.
fn read_handoff(warn: &mut dyn FnMut(&str), workdir: &Path, path: &Path) -> Option<HandoffCheck> {
    if let Some(link) = symlink_under(workdir, path) {
        warn(&format!(
            "handoff {}: {} is a symlink",
            within(workdir, path),
            within(workdir, &link)
        ));
        return None;
    }
    if !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) {
        return None;
    }
    let text = fs::read_to_string(path)
        .map_err(|error| {
            warn(&format!("handoff {}: {error}", path.display()));
        })
        .ok()?;
    let sha: String = Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(HandoffCheck {
        path: path.to_path_buf(),
        sha: HandoffSha::new(sha),
        text,
    })
}

/// The `patchbay` binary the run's hooks call: beside `patchbayd`, as
/// `just install` and `cargo build` leave them. None, with a warning, where
/// it is missing: the run then has no hooks and its exit does the gate.
pub(crate) fn patchbay_binary() -> Option<PathBuf> {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let exe = std::env::current_exe().ok()?;
    patchbay_beside(&exe, &WARNED, &mut |text| tracing::warn!("{text}"))
}

/// `patchbay` beside `exe`, else None, warning only the first time `warned`
/// sees it missing: one line per daemon, not one per run.
fn patchbay_beside(exe: &Path, warned: &AtomicBool, warn: &mut dyn FnMut(&str)) -> Option<PathBuf> {
    let beside = exe.parent()?.join("patchbay");
    if beside.is_file() {
        return Some(beside);
    }
    if !warned.swap(true, Ordering::Relaxed) {
        warn(&format!(
            "{} isn't there: runs get no hooks",
            beside.display()
        ));
    }
    None
}

/// The outcomes `step`'s run may report, as `PATCHBAY_OUTCOMES` lists them.
fn outcomes_of(workflow: &Workflow, step: &Step) -> Vec<Outcome> {
    let mut outcomes = match step {
        Step::Route(route) => {
            let mut custom: Vec<Outcome> = Vec::new();
            for edge in workflow.edges.iter().filter(|edge| edge.from == route.id) {
                if let Some(outcome) = workflow.edge_outcome(edge)
                    && !custom.contains(&outcome)
                {
                    custom.push(outcome);
                }
            }
            custom
        }
        _ => vec![Outcome::Success, Outcome::Fail],
    };
    if step.review().is_some() {
        outcomes.push(Outcome::Changes);
    }
    outcomes
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::AtomicBool;

    use pb_core::{
        AskId, AskKind, PatchEvent, PatchId, PhaseNumber, RunKey, RunNumber, StepId, TerminalId,
        Via,
    };
    use tokio::sync::oneshot;

    use super::patchbay_beside;
    use crate::carry::Quiet;
    use crate::carry::harness_ask::{HeldAsk, Waits};
    use crate::carry::{CarriedPatch, LiveAnswer, LiveCommands, Refused};
    use crate::log::PatchLog;
    use crate::world::{RandomIds, SystemClock};

    /// Clients' answers while a run is live, and what each was told.
    struct Answers {
        waiting: Vec<LiveAnswer>,
        told: Vec<Refused>,
    }

    impl LiveCommands for Answers {
        fn answers(
            &mut self,
            record: &mut dyn FnMut(
                LiveAnswer,
            )
                -> anyhow::Result<Result<Vec<pb_proto::AskView>, Refused>>,
        ) -> anyhow::Result<()> {
            for answer in self.waiting.drain(..) {
                if let Err(refused) = record(answer)? {
                    self.told.push(refused);
                }
            }
            Ok(())
        }

        fn asks_changed(&mut self, _asks: Vec<pb_proto::AskView>) {}
    }

    fn ask_id(n: u128) -> AskId {
        AskId::from_uuid(uuid::Uuid::from_u128(n))
    }

    fn answer(ask: AskId, acts: bool) -> LiveAnswer {
        LiveAnswer {
            ask,
            by: pb_core::By::Person,
            choice: Some("allow".to_string()),
            text: None,
            acts,
            review: None,
            via: Via::Cli,
        }
    }

    /// Feeds `waiting` to a live run holding `held`'s permission ask, with
    /// a `next` ask (id 1) open beside it; gives what the clients were told.
    fn told(held: Option<AskId>, waiting: Vec<LiveAnswer>) -> (Vec<Refused>, bool) {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut log = PatchLog::create(dir.path(), PatchId::from_uuid(uuid::Uuid::from_u128(9)))
            .expect("log");
        let mut carried = CarriedPatch::default();
        carried.apply(&PatchEvent::AskOpened {
            ask: ask_id(1),
            kind: AskKind::Next,
            run: None,
            why: None,
            text: "what next?".to_string(),
            choices: Vec::new(),
            at: jiff::Timestamp::from_second(1_800_000_000).expect("time"),
        });
        let key = RunKey::graph(
            PhaseNumber::FIRST,
            StepId::new("impl").expect("step"),
            RunNumber::new(1).expect("run"),
        );
        let (reply, _hook) = oneshot::channel();
        let input = serde_json::from_value(serde_json::json!({
            "session_id": "s", "tool_name": "Bash", "tool_input": {"command": "ls"},
            "cwd": "/work", "permission_mode": "default",
        }))
        .expect("a request");
        let waits = Waits::Permission(input);
        let mut held = held.map(|ask| HeldAsk {
            ask,
            waits,
            reply,
            reason_may_follow: false,
            gone: None,
        });
        let mut live = Answers {
            waiting,
            told: Vec::new(),
        };
        carried
            .live_ask(
                &mut log,
                (&mut Quiet, &mut RandomIds, &SystemClock),
                (&key, TerminalId::from_uuid(uuid::Uuid::from_u128(3))),
                (&mut held, false),
                Some(&mut live),
            )
            .expect("live ask");
        (live.told, held.is_some())
    }

    #[test]
    fn an_answer_to_another_open_ask_while_the_run_is_live_is_refused_with_a_reason() {
        let (told, still_held) = told(Some(ask_id(2)), vec![answer(ask_id(1), false)]);

        assert!(
            matches!(&told[..], [Refused::Because(why)] if why.contains("once the run ends")),
            "{told:?}"
        );
        assert!(still_held);
    }

    #[test]
    fn an_answer_with_an_action_to_a_closed_ask_is_refused_as_closed() {
        let (told, _) = told(Some(ask_id(2)), vec![answer(ask_id(7), true)]);

        assert!(
            matches!(&told[..], [Refused::Closed(ask)] if *ask == ask_id(7)),
            "{told:?}"
        );
    }

    #[test]
    fn an_answer_with_an_action_to_the_held_permission_ask_is_refused_and_it_stays_held() {
        let (told, still_held) = told(Some(ask_id(2)), vec![answer(ask_id(2), true)]);

        assert!(
            matches!(&told[..], [Refused::Because(why)] if why.contains("allow, always or deny")),
            "{told:?}"
        );
        assert!(still_held);
    }

    #[test]
    fn a_missing_patchbay_is_warned_about_once() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let exe = dir.path().join("patchbayd");
        let warned = AtomicBool::new(false);
        let mut warnings = Vec::new();

        let first = patchbay_beside(&exe, &warned, &mut |text| warnings.push(text.to_string()));
        let second = patchbay_beside(&exe, &warned, &mut |text| warnings.push(text.to_string()));

        assert_eq!((first, second), (None, None));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn patchbay_beside_the_daemon_is_found() {
        let dir = tempfile::tempdir().expect("a temp dir");
        fs::write(dir.path().join("patchbay"), "").expect("a stand-in");
        let warned = AtomicBool::new(false);

        let found = patchbay_beside(&dir.path().join("patchbayd"), &warned, &mut |_| {});

        assert_eq!(found, Some(dir.path().join("patchbay")));
    }
}
