//! `patch.interrupt` and an interrupt typed in the terminal (#410). A client's
//! is sent first and recorded after; a person's is read from the session's
//! transcript. Each is one `Interrupted`, whoever tells of it, and the run
//! stays live (D37).

use std::fs::File;
use std::io::{self, BufReader};
use std::mem;

use jiff::{SignedDuration, Timestamp};
use pb_core::{By, PatchCommand, RunKey, StepMode, Via};
use pb_harness::claude_code::{TranscriptInterrupt, transcript_interrupts};
use pb_proto::{ErrorData, RpcError, code};

use super::harness_ask::{HeldAsk, HookWorld};
use super::{CarriedPatch, EventSink, InterruptAsked, LiveCommands, LiveInterrupt, NotSent, World};
use crate::log::PatchLog;
use crate::terminal_claude::transcript_path;

/// How long after a recorded `Interrupted` a transcript line is still that
/// interrupt: Claude Code writes its line once it got the Esc.
const SAME_AFTER: SignedDuration = SignedDuration::from_secs(5);

/// How long before it: the line may be stamped as the record is made.
const SAME_BEFORE: SignedDuration = SignedDuration::from_secs(1);

/// Whether the line stamped `line` is the interrupt recorded at `recorded`.
fn same_interrupt(recorded: Timestamp, line: Timestamp) -> bool {
    let after = line.duration_since(recorded);
    -SAME_BEFORE <= after && after <= SAME_AFTER
}

/// There is no live run to interrupt: `run` as the client named it, or none.
pub(crate) fn run_not_live(run: Option<RunKey>) -> RpcError {
    let message = match &run {
        Some(run) => format!("run {run} isn't live"),
        None => "the patch has no live run".to_string(),
    };
    RpcError {
        code: code::RUN_NOT_LIVE,
        message,
        data: Some(ErrorData::RunNotLive { run }),
    }
}

/// Why a client's interrupt of `run` wasn't sent, as it reads it.
fn not_sent(why: &NotSent, run: Option<RunKey>) -> RpcError {
    match why {
        NotSent::Ended => run_not_live(run),
        NotSent::Because(why) => RpcError {
            code: code::INTERNAL_ERROR,
            message: format!("couldn't interrupt the run: {why}"),
            data: None,
        },
    }
}

/// Tells each client its interrupt wasn't sent.
fn refuse(waiting: Vec<LiveInterrupt>, why: &NotSent) {
    for interrupt in waiting {
        let _ = interrupt
            .reply
            .send(Err(not_sent(why, interrupt.run.clone())));
    }
}

/// Refuses the interrupts no run has taken: those sent to a run that has
/// ended since, so the next run never gets them.
pub(super) fn refuse_late(live: Option<&mut (dyn LiveCommands + '_)>) {
    if let Some(live) = live {
        refuse(live.interrupts(), &NotSent::Ended);
    }
}

/// `by` interrupted run `key`'s turn.
fn interrupted(key: &RunKey, by: By, now: Timestamp) -> PatchCommand {
    PatchCommand::Interrupted {
        key: key.clone(),
        by,
        now,
    }
}

/// The latest `Interrupted` recorded of the live run.
#[derive(Clone, Copy)]
struct Recorded {
    at: Timestamp,
    /// The surface of the client that asked for it; none for a person's own.
    client: Option<Via>,
}

/// What a live run knows of its interrupts.
#[derive(Default)]
pub(super) struct Interrupts {
    /// What runs the process takes this and sends the interrupt.
    pub(super) asked: InterruptAsked,
    /// The clients waiting for it to be sent.
    waiting: Vec<LiveInterrupt>,
    /// One was sent to the process.
    sent: bool,
    last: Option<Recorded>,
}

impl Interrupts {
    /// Takes the clients' interrupts of run `key` and asks for one to be sent.
    pub(super) fn take_from(&mut self, key: &RunKey, live: &mut (dyn LiveCommands + '_)) {
        for interrupt in live.interrupts() {
            if interrupt.run.as_ref().is_some_and(|run| run != key) {
                let _ = interrupt.reply.send(Err(run_not_live(interrupt.run)));
                continue;
            }
            self.waiting.push(interrupt);
            self.asked.ask();
        }
    }

    /// Whether the process was sent an interrupt.
    pub(super) fn sent(&self) -> bool {
        self.sent
    }

    /// The run's process ended before these were sent.
    pub(super) fn refuse_waiting(&mut self) {
        refuse(mem::take(&mut self.waiting), &NotSent::Ended);
    }
}

impl CarriedPatch {
    /// The interrupt was sent to run `key`'s process, or couldn't be: it is
    /// recorded, then each waiting client hears. A headless run has no
    /// transcript to tell of its permission prompt, so its ask closes here.
    /// True if the asks changed.
    pub(super) fn interrupt_sent(
        &mut self,
        log: &mut PatchLog,
        hook_world: HookWorld<'_>,
        key: &RunKey,
        (interrupts, held, headless): (&mut Interrupts, &mut Option<HeldAsk>, bool),
        sent: Result<(), NotSent>,
    ) -> anyhow::Result<bool> {
        let waiting = mem::take(&mut interrupts.waiting);
        let Some((by, via)) = waiting
            .first()
            .map(|interrupt| (interrupt.by, interrupt.via))
        else {
            return Ok(false);
        };
        if let Err(why) = sent {
            refuse(waiting, &why);
            return Ok(false);
        }
        interrupts.sent = true;
        // The turn it cut short came before the run's own: that one is no run,
        // and the run, which waited for it, goes next.
        if !self.live.contains_key(key) {
            for interrupt in waiting {
                let _ = interrupt.reply.send(Ok(()));
            }
            return Ok(false);
        }
        let at = hook_world.clock.now();
        if !self.record_interrupted(log, &mut *hook_world.events, key, (by, at))? {
            refuse(waiting, &NotSent::Ended);
            return Ok(false);
        }
        interrupts.last = Some(Recorded {
            at,
            client: Some(via),
        });
        let closed = headless && self.close_held(log, hook_world, held, ("deny", by, via))?;
        for interrupt in waiting {
            let _ = interrupt.reply.send(Ok(()));
        }
        Ok(closed)
    }

    /// Run `key`'s transcript tells of an interrupt: recorded, unless it is
    /// the one recorded just now. One that cut a tool use off is the No to the
    /// held permission request, unless the request came after the line: the
    /// hooks are heard before the transcript is read. True if the asks changed.
    pub(super) fn transcript_interrupted(
        &mut self,
        log: &mut PatchLog,
        hook_world: HookWorld<'_>,
        key: &RunKey,
        (interrupts, held): (&mut Interrupts, &mut Option<HeldAsk>),
        line: TranscriptInterrupt,
    ) -> anyhow::Result<bool> {
        let same = interrupts
            .last
            .filter(|recorded| same_interrupt(recorded.at, line.at));
        if same.is_none() {
            let at = hook_world.clock.now();
            if self.record_interrupted(log, &mut *hook_world.events, key, (By::Person, at))? {
                interrupts.last = Some(Recorded { at, client: None });
            }
        }
        let asked_later = held
            .as_ref()
            .and_then(|held| self.asks.get(&held.ask))
            .is_some_and(|ask| line.at < ask.opened);
        if !line.for_tool_use || asked_later {
            return Ok(false);
        }
        let via = same.and_then(|recorded| recorded.client);
        self.close_held(
            log,
            hook_world,
            held,
            ("deny", By::Person, via.unwrap_or(Via::Terminal)),
        )
    }

    /// Records that a person interrupted live run `key` at `at`. False, with
    /// a warning, if the patch doesn't take it: an interrupt that can't be
    /// recorded is no reason to fail the run.
    fn record_interrupted(
        &mut self,
        log: &mut PatchLog,
        events: &mut dyn EventSink,
        key: &RunKey,
        (by, at): (By, Timestamp),
    ) -> anyhow::Result<bool> {
        let decided = match self.decide(&interrupted(key, by, at)) {
            Ok(decided) => decided,
            Err(error) => {
                events.warning(&format!("{key}: interrupt not recorded: {error}"));
                return Ok(false);
            }
        };
        self.append_to(log, events, &decided)?;
        Ok(true)
    }

    /// Records the interrupts a person typed into run `key`'s terminal while
    /// no daemon read its transcript, before the run's exit is recorded: the
    /// lines stamped since the terminal started and past the last one recorded.
    pub(super) fn record_missed_interrupts(
        &mut self,
        log: &mut PatchLog,
        world: &mut World<'_>,
        key: &RunKey,
    ) -> anyhow::Result<()> {
        if self.run_mode(&self.step(key)?, world.agents.conducts()) != StepMode::Interactive {
            return Ok(());
        }
        let Some(run) = self.transcripts.get(key).cloned() else {
            return Ok(());
        };
        let cwd = run.cwd.or_else(|| self.workdir.clone());
        let (Some(home), Some(cwd), Some(session), Some(started)) =
            (world.home, cwd, run.session, run.started)
        else {
            return Ok(());
        };
        let path = transcript_path(home, &cwd, session.as_str());
        let lines = match File::open(&path) {
            Ok(file) => transcript_interrupts(BufReader::new(file)),
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    world.warn(&format!(
                        "{key}: couldn't read the transcript {}: {error}",
                        path.display()
                    ));
                }
                return Ok(());
            }
        };
        let mut last = run.interrupted;
        for line in lines {
            let recorded = last.is_some_and(|last| line.at.duration_since(last) <= SAME_AFTER);
            if line.at <= started || recorded {
                continue;
            }
            let at = world.clock.now();
            if !self.record_interrupted(log, &mut *world.events, key, (By::Person, at))? {
                return Ok(());
            }
            last = Some(line.at);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_the_recorded_interrupt_only_close_to_it() {
        let recorded: Timestamp = "2026-10-10T22:00:10Z".parse().expect("a timestamp");
        let line = |millis| recorded + SignedDuration::from_millis(millis);

        assert!(same_interrupt(recorded, line(-1000)));
        assert!(same_interrupt(recorded, line(5000)));
        assert!(!same_interrupt(recorded, line(-1001)));
        assert!(!same_interrupt(recorded, line(5001)));
    }
}
