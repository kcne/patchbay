//! Ctrl-C, SIGTERM and SIGHUP end a foreground patchbayd with its patch open
//! (D11: crash-only, every appended event is already on disk). A step in
//! flight is asked to stop and its end is never recorded, so `resume` finds
//! its run live and exits it. Shell steps run in their own process group, so
//! the terminal's Ctrl-C reaches only the daemon, which forwards it: one
//! path for Ctrl-C and `kill -INT`. git runs in its own process group too,
//! and a stop while it makes the workdir waits for the workdir's event.

use std::env;
use std::io::{self, Write};
use std::process;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::thread;
use std::time::Duration;

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use pb_core::PatchId;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

/// No step is running.
const NO_STEP: i32 = 0;
/// A step is being spawned, its process group not known yet, or the workdir
/// is being made or removed: the busy side acts on the flag when it is done.
const SPAWNING: i32 = -1;

/// The process group of the running step, or `NO_STEP` or `SPAWNING`.
static STEP_GROUP: AtomicI32 = AtomicI32::new(NO_STEP);
/// The login shell being read (`login_env`), or 0: it isn't in a process
/// group of its own, so exiting kills it by pid.
static LOGIN_SHELL: AtomicI32 = AtomicI32::new(0);
/// Whether a signal asked the daemon to stop.
static STOPPING: AtomicBool = AtomicBool::new(false);
/// The patch being carried, for the line that says how to resume it.
static PATCH: OnceLock<PatchId> = OnceLock::new();

/// How long a step gets after SIGINT before SIGTERM, and after SIGTERM before SIGKILL.
const TERM_AFTER: Duration = Duration::from_secs(10);
const KILL_AFTER: Duration = Duration::from_secs(5);

/// Starts listening for INT, TERM and HUP. A first one stops the daemon; a
/// second kills the running step now.
pub(crate) fn listen() -> io::Result<()> {
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
    thread::spawn(move || {
        for _ in signals.forever() {
            match on_signal() {
                OnSignal::Exit => exit_stopped(),
                OnSignal::StopStep => stop_step(),
                OnSignal::KillStep => kill_step(Signal::SIGKILL),
                // `spawned` or `not_spawned` sees the flag.
                OnSignal::Wait => {}
            }
        }
    });
    Ok(())
}

/// What a signal calls for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OnSignal {
    /// No step runs: exit now.
    Exit,
    /// Ask the running step to stop.
    StopStep,
    /// A second signal: kill the step now.
    KillStep,
    /// A step is being spawned or the workdir made or removed; that side acts on the flag.
    Wait,
}

/// Marks the daemon as stopping and says what to do about it.
pub(crate) fn on_signal() -> OnSignal {
    if STOPPING.swap(true, Ordering::SeqCst) {
        return OnSignal::KillStep;
    }
    match STEP_GROUP.load(Ordering::SeqCst) {
        NO_STEP => OnSignal::Exit,
        SPAWNING => OnSignal::Wait,
        _ => OnSignal::StopStep,
    }
}

/// Says which patch the daemon carries, so stopping can say how to resume it.
pub(crate) fn carrying(patch: PatchId) {
    let _ = PATCH.set(patch);
}

/// What `resume` is told to the person who stopped the daemon.
pub(crate) fn resume_text(patch: PatchId) -> String {
    format!("patch {patch} stopped and stays open; carry on with `patchbayd resume {patch}`.")
}

/// Whether a signal asked the daemon to stop.
fn stopping() -> bool {
    STOPPING.load(Ordering::SeqCst)
}

/// A step is about to be spawned.
pub(crate) fn spawning() {
    STEP_GROUP.store(SPAWNING, Ordering::SeqCst);
}

/// The spawn failed: no step is running. True if a signal asked the daemon to
/// stop; from here on a signal finds no step and exits.
pub(crate) fn not_spawned() -> bool {
    STEP_GROUP.store(NO_STEP, Ordering::SeqCst);
    stopping()
}

/// The step runs in process group `group`. If a signal came while it was
/// spawning, the step is stopped now.
pub(crate) fn spawned(group: i32) {
    STEP_GROUP.store(group, Ordering::SeqCst);
    if stopping() {
        stop_step();
    }
}

/// The workdir is about to be made. Exiting mid-way would leave git's half,
/// which a retry can't take as this patch's, so a stop waits for its end.
pub(crate) fn making_workdir() {
    STEP_GROUP.store(SPAWNING, Ordering::SeqCst);
}

/// The workdir is made, or failed. True if a signal asked the daemon to stop;
/// from here on a signal finds nothing running and exits.
pub(crate) fn workdir_made() -> bool {
    STEP_GROUP.store(NO_STEP, Ordering::SeqCst);
    stopping()
}

/// The workdir is about to be removed. Exiting mid-way would leave the removal
/// unrecorded, so a stop waits for its end and the patch finishes closing.
pub(crate) fn removing_workdir() {
    STEP_GROUP.store(SPAWNING, Ordering::SeqCst);
}

/// The workdir is removed, or failed to be; from here on a signal exits.
pub(crate) fn workdir_removed() {
    STEP_GROUP.store(NO_STEP, Ordering::SeqCst);
}

/// The login shell `pid` is being read; exiting kills it.
pub(crate) fn login_shell_started(pid: u32) {
    LOGIN_SHELL.store(i32::try_from(pid).unwrap_or_default(), Ordering::SeqCst);
}

/// The login shell has been read, or killed.
pub(crate) fn login_shell_ended() {
    LOGIN_SHELL.store(0, Ordering::SeqCst);
}

/// The step has ended. True if a signal asked the daemon to stop; from here
/// on a signal finds no step and exits, so none is left unanswered.
pub(crate) fn ended() -> bool {
    STEP_GROUP.store(NO_STEP, Ordering::SeqCst);
    stopping()
}

/// The delays before escalating, from the environment (tests make them short).
fn escalation() -> (Duration, Duration) {
    (
        delay("PATCHBAY_TERM_AFTER_MS", TERM_AFTER),
        delay("PATCHBAY_KILL_AFTER_MS", KILL_AFTER),
    )
}

fn delay(variable: &str, default: Duration) -> Duration {
    env::var(variable)
        .ok()
        .and_then(|text| text.parse().ok())
        .map_or(default, Duration::from_millis)
}

/// SIGINT to the step now, then SIGTERM and SIGKILL if it is still there.
fn stop_step() {
    let (term_after, kill_after) = escalation();
    let group = STEP_GROUP.load(Ordering::SeqCst);
    kill_step(Signal::SIGINT);
    thread::spawn(move || {
        for (wait, signal) in [(term_after, Signal::SIGTERM), (kill_after, Signal::SIGKILL)] {
            thread::sleep(wait);
            // A step that ended, or another one since, isn't ours to signal.
            if STEP_GROUP.load(Ordering::SeqCst) != group {
                return;
            }
            kill_step(signal);
        }
    });
}

/// Sends `signal` to the running step's process group, if there is one.
fn kill_step(signal: Signal) {
    let group = STEP_GROUP.load(Ordering::SeqCst);
    if group > 0 {
        // A group that is already gone is the goal.
        let _ = killpg(Pid::from_raw(group), signal);
    }
}

/// Nothing is running: the patch is open and the log is on disk.
fn exit_stopped() -> ! {
    let login_shell = LOGIN_SHELL.load(Ordering::SeqCst);
    if login_shell > 0 {
        // KILL: an interactive shell ignores TERM. One that already ended is the goal.
        let _ = nix::sys::signal::kill(Pid::from_raw(login_shell), Signal::SIGKILL);
    }
    let mut out = io::stdout().lock();
    // Ctrl-C leaves the cursor after `^C` or the prompt.
    let _ = writeln!(out);
    if let Some(patch) = PATCH.get() {
        let _ = writeln!(out, "{}", resume_text(*patch));
    }
    let _ = out.flush();
    process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_while_spawning_is_seen_when_the_spawn_fails() {
        spawning();

        assert_eq!(on_signal(), OnSignal::Wait);
        assert!(not_spawned());
    }

    #[test]
    fn a_signal_before_the_step_ended_is_seen_by_ended() {
        STEP_GROUP.store(i32::MAX, Ordering::SeqCst);

        assert_eq!(on_signal(), OnSignal::StopStep);
        assert!(ended());
    }

    #[test]
    fn a_signal_after_the_step_ended_exits() {
        STEP_GROUP.store(i32::MAX, Ordering::SeqCst);
        assert!(!ended());

        assert_eq!(on_signal(), OnSignal::Exit);
    }
}
