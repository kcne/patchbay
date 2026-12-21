//! Ctrl-C, SIGTERM and SIGHUP end a foreground patchbayd with its patch open
//! (D11: crash-only, every appended event is already on disk). A step in
//! flight is asked to stop and its end is never recorded, so `resume` finds
//! its run live and exits it. Shell steps run in their own process group, so
//! the terminal's Ctrl-C reaches only the daemon, which forwards it: one
//! path for Ctrl-C and `kill -INT`. git runs in its own process group too,
//! and a stop while it makes the workdir waits for the workdir's event.
//!
//! Each carried patch has an [`Ending`]: its step's process group, its login
//! shell and whether it was asked to end. Ending one patch's live run never
//! touches another's. The signal listener holds the [`Endings`] of every
//! patch the process carries.

use std::env;
use std::io::{self, Write};
use std::process;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use nix::errno::Errno;
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use pb_core::PatchId;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

/// No step is running.
const NO_STEP: i32 = 0;
/// A step is being spawned, its process group not known yet, or the workdir
/// is being made or removed: the busy side acts on the flag when it is done.
const SPAWNING: i32 = -1;

/// How long a step gets after SIGINT before SIGTERM, and after SIGTERM before SIGKILL.
const TERM_AFTER: Duration = Duration::from_secs(10);
const KILL_AFTER: Duration = Duration::from_secs(5);

/// Starts listening for INT, TERM and HUP. A first one ends every registered
/// patch's live run and, once nothing runs, exits; a second kills every
/// running step now.
pub(crate) fn listen() -> io::Result<Endings> {
    listen_with(|registry| {
        if registry.on_signal() {
            registry.exit_stopped();
        }
    })
}

/// Like [`listen`] for `patchbayd serve`, which never exits from here: it
/// calls `signalled` first, so that an actor registered after the signal knows
/// to end, then ends every registered patch's live run. The patches' actors
/// return, and the daemon exits once they all have.
pub(crate) fn listen_serving(signalled: impl Fn() + Send + 'static) -> io::Result<Endings> {
    listen_with(move |registry| {
        signalled();
        registry.on_signal();
    })
}

/// Stops the daemon (as SIGTERM would) once the process `PATCHBAY_EXIT_WITH`
/// names is gone; does nothing without it. A test knob: a test process killed
/// before its `Drop` runs would otherwise leave its daemon (which `--detach`
/// moved to its own session) running for days.
pub(crate) fn exit_with_watched() -> io::Result<()> {
    let Ok(value) = env::var("PATCHBAY_EXIT_WITH") else {
        return Ok(());
    };
    let pid = value
        .parse::<i32>()
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("PATCHBAY_EXIT_WITH must be a process id, not {value:?}"),
            )
        })?;
    thread::spawn(move || {
        while kill(Pid::from_raw(pid), None) != Err(Errno::ESRCH) {
            thread::sleep(Duration::from_secs(1));
        }
        // Our own SIGTERM: shutdown reuses `listen_serving` unchanged.
        let _ = kill(Pid::this(), Signal::SIGTERM);
    });
    Ok(())
}

fn listen_with(on_signal: impl Fn(&Endings) + Send + 'static) -> io::Result<Endings> {
    let endings = Endings::default();
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
    let registry = endings.clone();
    thread::spawn(move || {
        for _ in signals.forever() {
            on_signal(&registry);
        }
    });
    Ok(endings)
}

/// What a signal calls for, for one patch.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OnSignal {
    /// No step runs: its carry returns before it starts another.
    Exit,
    /// Ask the running step to stop.
    StopStep,
    /// A second signal: kill the step now.
    KillStep,
    /// A step is being spawned or the workdir made or removed; that side acts on the flag.
    Wait,
}

#[derive(Default)]
struct Inner {
    /// The process group of the running step, or `NO_STEP` or `SPAWNING`.
    step_group: AtomicI32,
    /// The login shell being read (`login_env`), or 0. It leads a process
    /// group of its own, so exiting kills the group: the shell and the jobs
    /// its startup files run.
    login_shell: AtomicI32,
    /// Whether a signal asked this patch to end.
    asked: AtomicBool,
    /// Whether the end was a Close's, which a stopped run's recording says.
    closing: AtomicBool,
    /// The patch being carried, for the line that says how to resume it.
    patch: OnceLock<PatchId>,
    /// Whether the patch's last line (closed, still needs you, or how to
    /// resume it) was said: the carry and the signal listener race to say it.
    said_last: Mutex<bool>,
}

/// One carried patch's way to end its live run. Clones share the same state.
#[derive(Clone, Default)]
pub(crate) struct Ending {
    inner: Arc<Inner>,
}

impl Ending {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Says which patch this carries, so ending can say how to resume it.
    pub(crate) fn carrying(&self, patch: PatchId) {
        let _ = self.inner.patch.set(patch);
    }

    fn group(&self) -> i32 {
        self.inner.step_group.load(Ordering::SeqCst)
    }

    fn set_group(&self, group: i32) {
        self.inner.step_group.store(group, Ordering::SeqCst);
    }

    /// Says the patch's last line unless it was said already, by the carry
    /// or by the signal listener's resume line.
    pub(crate) fn say_last(&self, say: impl FnOnce()) {
        // A panic elsewhere doesn't make the flag wrong.
        let mut said = self
            .inner
            .said_last
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !*said {
            say();
            *said = true;
        }
    }

    /// Whether a signal asked this patch to end.
    pub(crate) fn asked(&self) -> bool {
        self.inner.asked.load(Ordering::SeqCst)
    }

    /// Ends the live run because the patch is being closed: the run's
    /// recording says so, where a pause's says `paused`.
    pub(crate) fn end_for_close(&self) -> OnSignal {
        self.inner.closing.store(true, Ordering::SeqCst);
        self.end()
    }

    /// Whether the end asked for was a Close's.
    pub(crate) fn closing(&self) -> bool {
        self.inner.closing.load(Ordering::SeqCst)
    }

    /// Marks the patch as asked to end and says what to do about it.
    fn ask(&self) -> OnSignal {
        if self.inner.asked.swap(true, Ordering::SeqCst) {
            return OnSignal::KillStep;
        }
        match self.group() {
            NO_STEP => OnSignal::Exit,
            SPAWNING => OnSignal::Wait,
            _ => OnSignal::StopStep,
        }
    }

    /// Asks the patch to end and acts on the running step: a first time
    /// SIGINT (then TERM and KILL if it stays), a second time SIGKILL.
    pub(crate) fn end(&self) -> OnSignal {
        let on_signal = self.ask();
        match on_signal {
            OnSignal::StopStep => {
                self.stop_step();
            }
            OnSignal::KillStep => self.kill(Signal::SIGKILL),
            OnSignal::Exit | OnSignal::Wait => {}
        }
        on_signal
    }

    /// SIGINT to the running step's process group, which is how `claude -p`
    /// takes a person's interrupt. Nothing is marked as asked to end, and
    /// nothing follows it. False if no step is running.
    pub(crate) fn interrupt(&self) -> bool {
        let group = self.group();
        group > 0 && killpg(Pid::from_raw(group), Signal::SIGINT).is_ok()
    }

    /// A step is about to be spawned.
    pub(crate) fn spawning(&self) {
        self.set_group(SPAWNING);
    }

    /// The spawn failed: no step is running. True if a signal asked the patch
    /// to end; from here on a signal finds no step.
    pub(crate) fn not_spawned(&self) -> bool {
        self.set_group(NO_STEP);
        self.asked()
    }

    /// The step runs in process group `group`. If a signal came while it was
    /// spawning, the step is stopped now.
    pub(crate) fn spawned(&self, group: i32) {
        self.set_group(group);
        if self.asked() {
            self.stop_step();
        }
    }

    /// The workdir is about to be made. Exiting mid-way would leave git's half,
    /// which a retry can't take as this patch's, so a stop waits for its end.
    pub(crate) fn making_workdir(&self) {
        self.set_group(SPAWNING);
    }

    /// The workdir is made, or failed. True if a signal asked the patch to
    /// end; from here on a signal finds nothing running.
    pub(crate) fn workdir_made(&self) -> bool {
        self.set_group(NO_STEP);
        self.asked()
    }

    /// The workdir is about to be removed. Exiting mid-way would leave the removal
    /// unrecorded, so a stop waits for its end and the patch finishes closing.
    pub(crate) fn removing_workdir(&self) {
        self.set_group(SPAWNING);
    }

    /// The workdir is removed, or failed to be; from here on a signal finds nothing running.
    pub(crate) fn workdir_removed(&self) {
        self.set_group(NO_STEP);
    }

    /// The login shell `pid` is being read; exiting kills it.
    pub(crate) fn login_shell_started(&self, pid: u32) {
        let pid = i32::try_from(pid).unwrap_or_default();
        self.inner.login_shell.store(pid, Ordering::SeqCst);
    }

    /// The login shell has been read, or killed.
    pub(crate) fn login_shell_ended(&self) {
        self.inner.login_shell.store(0, Ordering::SeqCst);
    }

    /// The step has ended. True if a signal asked the patch to end; from here
    /// on a signal finds no step, so none is left unanswered.
    pub(crate) fn ended(&self) -> bool {
        self.set_group(NO_STEP);
        self.asked()
    }

    /// SIGINT to the step now, then SIGTERM and SIGKILL if it is still there.
    fn stop_step(&self) -> thread::JoinHandle<()> {
        let (term_after, kill_after) = escalation();
        self.stop_step_with(term_after, kill_after)
    }

    fn stop_step_with(&self, term_after: Duration, kill_after: Duration) -> thread::JoinHandle<()> {
        let group = self.group();
        self.kill(Signal::SIGINT);
        let ending = self.clone();
        thread::spawn(move || {
            for (wait, signal) in [(term_after, Signal::SIGTERM), (kill_after, Signal::SIGKILL)] {
                thread::sleep(wait);
                // A step that ended, or another one since, isn't ours to signal.
                if ending.group() != group {
                    return;
                }
                ending.kill(signal);
            }
        })
    }

    /// Sends `signal` to the running step's process group, if there is one.
    fn kill(&self, signal: Signal) {
        let group = self.group();
        if group > 0 {
            // A group that is already gone is the goal.
            let _ = killpg(Pid::from_raw(group), signal);
        }
    }
}

/// The signal listener's registry: every patch this process carries.
#[derive(Clone, Default)]
pub(crate) struct Endings {
    live: Arc<Mutex<Vec<Ending>>>,
}

impl Endings {
    pub(crate) fn register(&self, ending: &Ending) {
        self.endings().push(ending.clone());
    }

    /// The patch closed: a signal no longer ends it or says how to resume it.
    pub(crate) fn unregister(&self, ending: &Ending) {
        self.endings()
            .retain(|listed| !Arc::ptr_eq(&listed.inner, &ending.inner));
    }

    /// A signal arrived: ends every patch's live run (a second one kills each
    /// running step). True if nothing is running anywhere, so the foreground
    /// may exit.
    pub(crate) fn on_signal(&self) -> bool {
        let endings = self.endings().clone();
        // Every patch is asked, even after one that is busy: collect before judging.
        let on_signals: Vec<OnSignal> = endings.iter().map(Ending::end).collect();
        on_signals
            .iter()
            .all(|on_signal| *on_signal == OnSignal::Exit)
    }

    fn endings(&self) -> std::sync::MutexGuard<'_, Vec<Ending>> {
        // A panic elsewhere doesn't make the list wrong.
        self.live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Nothing is running: the patches are open and their logs are on disk.
    fn exit_stopped(&self) -> ! {
        let endings = self.endings().clone();
        for ending in &endings {
            let login_shell = ending.inner.login_shell.load(Ordering::SeqCst);
            if login_shell > 0 {
                // KILL: an interactive shell ignores TERM. One that already ended is the goal.
                let _ = killpg(Pid::from_raw(login_shell), Signal::SIGKILL);
            }
        }
        self.say_stopped();
        process::exit(0)
    }

    /// What the person who stopped the daemon reads last.
    fn say_stopped(&self) {
        // Unlocked: each line takes stdout inside `say_last`, as the carry's
        // `say` does. Holding stdout across `say_resume_lines` would wait on
        // a carry that is waiting on stdout.
        let mut out = io::stdout();
        // Ctrl-C leaves the cursor after `^C` or the prompt.
        let _ = writeln!(out);
        self.say_resume_lines(&mut out);
        let _ = out.flush();
    }

    /// How to resume each patch whose carry hasn't said its last line.
    fn say_resume_lines(&self, out: &mut impl Write) {
        let endings = self.endings().clone();
        for ending in &endings {
            if let Some(patch) = ending.inner.patch.get() {
                ending.say_last(|| {
                    let _ = writeln!(out, "{}", resume_text(*patch));
                });
            }
        }
    }
}

/// What `resume` is told to the person who stopped the daemon.
pub(crate) fn resume_text(patch: PatchId) -> String {
    format!("patch {patch} stopped and stays open; carry on with `patchbayd resume {patch}`.")
}

/// The delays before escalating, from the environment (tests make them short).
fn escalation() -> (Duration, Duration) {
    (
        delay("PATCHBAY_TERM_AFTER_MS", TERM_AFTER),
        delay("PATCHBAY_KILL_AFTER_MS", KILL_AFTER),
    )
}

/// `default`, or the milliseconds `variable` holds (tests make delays short).
pub(crate) fn delay(variable: &str, default: Duration) -> Duration {
    env::var(variable)
        .ok()
        .and_then(|text| text.parse().ok())
        .map_or(default, Duration::from_millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_while_spawning_is_seen_when_the_spawn_fails() {
        let ending = Ending::new();
        ending.spawning();

        assert_eq!(ending.end(), OnSignal::Wait);
        assert!(ending.not_spawned());
    }

    #[test]
    fn a_signal_before_the_step_ended_is_seen_by_ended() {
        let ending = Ending::new();
        ending.set_group(i32::MAX);

        assert_eq!(ending.ask(), OnSignal::StopStep);
        assert!(ending.ended());
    }

    #[test]
    fn a_signal_after_the_step_ended_exits() {
        let ending = Ending::new();
        ending.set_group(i32::MAX);
        assert!(!ending.ended());

        assert_eq!(ending.end(), OnSignal::Exit);
    }

    use std::ffi::OsString;
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use crate::carry::{ShellEnd, ShellRun, ShellRuns};
    use crate::login_env::StepEnvironment;
    use crate::shell::ForegroundShell;
    use std::os::unix::process::CommandExt;

    /// Runs `command` as a shell step of `ending` on a thread of its own.
    fn step(ending: &Ending, command: String, workdir: &Path) -> thread::JoinHandle<ShellEnd> {
        let (ending, workdir) = (ending.clone(), workdir.to_path_buf());
        thread::spawn(move || {
            let environment = StepEnvironment::fixed(vec![(
                OsString::from("PATH"),
                OsString::from("/usr/bin:/bin"),
            )]);
            let mut shell = ForegroundShell::new(&environment, &ending);
            shell
                .run(ShellRun {
                    tick: &mut || {},
                    command: &command,
                    workdir: &workdir,
                    shown: &mut |_| {},
                })
                .end
        })
    }

    /// Waits until `path` exists: the step is running.
    fn until_exists(path: &Path) {
        while !path.exists() {
            thread::yield_now();
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// A step that marks that it runs, then waits for `go`.
    fn waits_for_go(dir: &Path, name: &str) -> String {
        let (marker, go) = (dir.join(name), dir.join("go"));
        format!(
            "touch {}; while [ ! -e {} ]; do sleep 0.05; done",
            marker.display(),
            go.display()
        )
    }

    #[test]
    fn ending_one_patch_leaves_another_running() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (one, other) = (Ending::new(), Ending::new());
        let ended = step(
            &one,
            format!("touch {}; sleep 30", dir.path().join("one").display()),
            dir.path(),
        );
        let running = step(&other, waits_for_go(dir.path(), "other"), dir.path());
        until_exists(&dir.path().join("one"));
        until_exists(&dir.path().join("other"));

        one.end();

        assert_eq!(ended.join().expect("thread"), ShellEnd::Stopped);
        assert!(!running.is_finished());
        fs::write(dir.path().join("go"), "").expect("go");
        assert_eq!(running.join().expect("thread"), ShellEnd::Exit(0));
    }

    #[test]
    fn a_signal_ends_every_patch() {
        let dir = tempfile::tempdir().expect("temp dir");
        let endings = Endings::default();
        let (one, other) = (Ending::new(), Ending::new());
        endings.register(&one);
        endings.register(&other);
        let first = step(
            &one,
            format!("touch {}; sleep 30", dir.path().join("one").display()),
            dir.path(),
        );
        let second = step(
            &other,
            format!("touch {}; sleep 30", dir.path().join("other").display()),
            dir.path(),
        );
        until_exists(&dir.path().join("one"));
        until_exists(&dir.path().join("other"));

        let idle = endings.on_signal();

        assert!(!idle);
        assert_eq!(first.join().expect("thread"), ShellEnd::Stopped);
        assert_eq!(second.join().expect("thread"), ShellEnd::Stopped);
    }

    #[test]
    fn a_signal_leaves_an_unregistered_patch_running() {
        let dir = tempfile::tempdir().expect("temp dir");
        let endings = Endings::default();
        let (closed, open) = (Ending::new(), Ending::new());
        endings.register(&closed);
        endings.register(&open);
        endings.unregister(&closed);
        let running = step(&closed, waits_for_go(dir.path(), "closed"), dir.path());
        until_exists(&dir.path().join("closed"));

        assert!(endings.on_signal());

        assert!(!running.is_finished());
        fs::write(dir.path().join("go"), "").expect("go");
        assert_eq!(running.join().expect("thread"), ShellEnd::Exit(0));
    }

    #[test]
    fn unregistering_a_clone_unregisters_its_patch() {
        let dir = tempfile::tempdir().expect("temp dir");
        let endings = Endings::default();
        let closed = Ending::new();
        endings.register(&closed);
        endings.unregister(&closed.clone());
        let running = step(&closed, waits_for_go(dir.path(), "closed"), dir.path());
        until_exists(&dir.path().join("closed"));

        assert!(endings.on_signal());

        assert!(!running.is_finished());
        fs::write(dir.path().join("go"), "").expect("go");
        assert_eq!(running.join().expect("thread"), ShellEnd::Exit(0));
    }

    #[test]
    fn the_resume_line_is_said_once_when_the_carry_and_the_signal_both_stop() {
        let endings = Endings::default();
        let ending = Ending::new();
        let patch = PatchId::from_uuid(uuid::Uuid::new_v4());
        ending.carrying(patch);
        endings.register(&ending);
        let mut carry_said = Vec::new();
        ending.say_last(|| carry_said.push(resume_text(patch)));

        let mut out = Vec::new();
        endings.say_resume_lines(&mut out);

        assert_eq!(carry_said, vec![resume_text(patch)]);
        assert!(
            !String::from_utf8(out)
                .expect("utf-8")
                .contains(&resume_text(patch))
        );
    }

    #[test]
    fn a_closed_patch_gets_no_resume_line() {
        let endings = Endings::default();
        let (closed, open) = (Ending::new(), Ending::new());
        let (closed_patch, open_patch) = (
            PatchId::from_uuid(uuid::Uuid::new_v4()),
            PatchId::from_uuid(uuid::Uuid::new_v4()),
        );
        closed.carrying(closed_patch);
        open.carrying(open_patch);
        endings.register(&closed);
        endings.register(&open);
        closed.say_last(|| {});

        let mut out = Vec::new();
        endings.say_resume_lines(&mut out);

        let out = String::from_utf8(out).expect("utf-8");
        assert!(!out.contains(&resume_text(closed_patch)));
        assert!(out.contains(&resume_text(open_patch)));
    }

    /// The carry says its last line with `foreground::say`, which locks
    /// stdout inside `say_last`. A Ctrl-C landing while the carry prints its
    /// last line must not leave it and the listener waiting on each other.
    #[test]
    fn a_signal_while_the_carry_says_its_last_line_does_not_hang() {
        let endings = Endings::default();
        let ending = Ending::new();
        let patch = PatchId::from_uuid(uuid::Uuid::new_v4());
        ending.carrying(patch);
        endings.register(&ending);
        let (entered, carry_in) = std::sync::mpsc::channel();
        let (signalled, listener_in) = std::sync::mpsc::channel::<()>();
        // The carry: inside its last line, between `say("")` and the resume line.
        let carry = {
            let ending = ending.clone();
            thread::spawn(move || {
                ending.say_last(|| {
                    let _ = entered.send(());
                    let _ = listener_in.recv();
                    // Let the listener reach stdout first.
                    thread::sleep(Duration::from_millis(50));
                    crate::foreground::say(&resume_text(patch));
                });
            })
        };
        carry_in.recv().expect("carry entered");
        // The listener, as `exit_stopped` does it after the kills.
        let listener = thread::spawn(move || {
            let _ = signalled.send(());
            endings.say_stopped();
        });

        carry.join().expect("carry");
        listener.join().expect("listener");
    }

    #[test]
    fn a_patch_says_its_last_line_once() {
        let ending = Ending::new();
        let mut said = 0;
        ending.say_last(|| said += 1);
        ending.clone().say_last(|| said += 1);

        assert_eq!(said, 1);
    }

    #[test]
    fn a_signal_with_nothing_running_exits() {
        let endings = Endings::default();
        endings.register(&Ending::new());

        assert!(endings.on_signal());
    }

    #[test]
    fn second_signal_kills_every_live_step() {
        let dir = tempfile::tempdir().expect("temp dir");
        let endings = Endings::default();
        let (one, other) = (Ending::new(), Ending::new());
        endings.register(&one);
        endings.register(&other);
        // Both ignore INT, so only the second signal ends them.
        let stubborn = |name: &str| {
            format!(
                "trap '' INT; touch {}; sleep 30",
                dir.path().join(name).display()
            )
        };
        let first = step(&one, stubborn("one"), dir.path());
        let second = step(&other, stubborn("other"), dir.path());
        until_exists(&dir.path().join("one"));
        until_exists(&dir.path().join("other"));
        endings.on_signal();

        endings.on_signal();

        assert_eq!(first.join().expect("thread"), ShellEnd::Stopped);
        assert_eq!(second.join().expect("thread"), ShellEnd::Stopped);
    }

    #[test]
    fn ending_mid_workdir_waits_for_its_event() {
        let (one, other) = (Ending::new(), Ending::new());
        one.making_workdir();

        assert_eq!(one.end(), OnSignal::Wait);

        assert_eq!(other.end(), OnSignal::Exit);
        assert!(one.workdir_made());
    }

    #[test]
    fn escalation_never_signals_another_handles_group() {
        let (one, other) = (Ending::new(), Ending::new());
        let mut own = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("sleep");
        let mut neighbour = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("sleep");
        one.spawned(i32::try_from(own.id()).expect("pid"));
        other.spawned(i32::try_from(neighbour.id()).expect("pid"));

        let escalation = one.stop_step_with(Duration::ZERO, Duration::ZERO);

        own.wait().expect("own ends");
        escalation.join().expect("timer");
        assert!(neighbour.try_wait().expect("status").is_none());
        neighbour.kill().expect("kill");
    }

    #[test]
    fn an_end_racing_the_spawn_always_reaches_the_step() {
        for _ in 0..50 {
            let ending = Ending::new();
            let mut step = Command::new("sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .expect("sleep");
            let group = i32::try_from(step.id()).expect("pid");
            ending.spawning();
            let signal = {
                let ending = ending.clone();
                thread::spawn(move || ending.end())
            };

            ending.spawned(group);

            signal.join().expect("signal");
            let began = std::time::Instant::now();
            while step.try_wait().expect("status").is_none() {
                if began.elapsed() > Duration::from_secs(5) {
                    let _ = step.kill();
                    panic!("the step was never asked to end");
                }
                thread::sleep(Duration::from_millis(5));
            }
            assert!(ending.ended());
        }
    }

    #[test]
    fn a_second_handle_asked_after_the_first_ended_still_ends_its_step() {
        let dir = tempfile::tempdir().expect("temp dir");
        let endings = Endings::default();
        let (one, other) = (Ending::new(), Ending::new());
        endings.register(&one);
        endings.register(&other);
        let first = step(
            &one,
            format!("touch {}; sleep 30", dir.path().join("one").display()),
            dir.path(),
        );
        until_exists(&dir.path().join("one"));
        one.end();
        assert_eq!(first.join().expect("thread"), ShellEnd::Stopped);
        let second = step(
            &other,
            format!("touch {}; sleep 30", dir.path().join("other").display()),
            dir.path(),
        );
        until_exists(&dir.path().join("other"));

        let idle = endings.on_signal();

        assert!(!idle);
        assert_eq!(second.join().expect("thread"), ShellEnd::Stopped);
    }
}
