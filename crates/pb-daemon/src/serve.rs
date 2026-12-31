//! `patchbayd serve`: the daemon. It takes `<data>/patchbayd.lock`, serves
//! JSON-RPC lines on `<data>/patchbayd.sock`, and carries on an actor of its
//! own every open, unpaused patch, and every closed one whose workdir removal
//! was cut short (D11: startup and recovery are the same). INT, TERM and HUP
//! end every live run, then the daemon exits
//! 0: a patch that could not be carried is listed stuck, never the daemon's
//! exit code.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use clap::Args;
use nix::errno::Errno;
use nix::sys::signal::kill;
use nix::sys::stat::{Mode, umask};
use nix::unistd::Pid;
use pb_pty::{HostSettings, PtyHost};
use tokio::net::UnixListener;
use tokio::runtime::Builder;
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{error, warn};

use crate::log::data_dir;
use crate::logging;
use crate::recording::Recordings;
use crate::shell::mute_steps;
use crate::stop::{self, Endings};

mod actor;
mod asks;
mod conductor;
mod connection;
mod detach;
mod diff;
mod main_conductor;
mod opening;
mod registry;
mod remote;
mod rows;
mod shell_tabs;
mod terminals;
mod tokens;

use actor::Actors;
use detach::Report;
use registry::Inbox;

/// How long a stopping daemon waits for its last replies to be sent.
const UNSENT: Duration = Duration::from_secs(2);

/// What `patchbayd serve` takes.
#[derive(Args)]
pub(crate) struct ServeArgs {
    /// Returns once the daemon answers on its socket; the daemon runs on with no terminal.
    #[arg(long)]
    detach: bool,
}

/// Runs the daemon until a signal; 0 after a signal, 1 if it couldn't start.
pub(crate) fn run(args: ServeArgs) -> ExitCode {
    let mut report = if args.detach {
        match forked() {
            Ok(detach::Side::Ended(code)) => return code,
            Ok(detach::Side::Daemon(report)) => Some(report),
            Err(error) => {
                eprintln!("error: {error:#}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    if let Err(error) = logging::serve_logs(report.is_some()) {
        // No log to write to: the parent or the terminal says why.
        match report {
            Some(mut report) => report.failed(&format!("{error:#}")),
            None => eprintln!("error: {error:#}"),
        }
        return ExitCode::FAILURE;
    }
    match serve(report.as_mut()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Logged, so a daemon nobody watched start leaves its reason behind.
            error!("{error:#}");
            // Detached, stderr is /dev/null: the parent prints it.
            if let Some(mut report) = report {
                report.failed(&format!("{error:#}"));
            }
            ExitCode::FAILURE
        }
    }
}

/// Forks the daemon off the terminal; paths are read before, as the parent prints them.
fn forked() -> anyhow::Result<detach::Side> {
    let socket = data_dir()?.join("patchbayd.sock");
    detach::detach(&socket, &logging::log_file()?)
}

fn serve(report: Option<&mut Report>) -> anyhow::Result<()> {
    let data = data_dir()?;
    fs::create_dir_all(&data).with_context(|| format!("couldn't make {}", data.display()))?;
    // Held until the daemon ends; a crash frees it too.
    let _lock = DaemonLock::take(&data.join("patchbayd.lock"))?;
    mute_steps();
    let (signalled_tx, signalled) = watch::channel(false);
    let endings = stop::listen_serving(move || {
        let _ = signalled_tx.send(true);
    })
    .context("couldn't listen for signals")?;
    stop::exit_with_watched().context("couldn't watch the process in PATCHBAY_EXIT_WITH")?;
    let runtime = Builder::new_multi_thread()
        .enable_io()
        .enable_time()
        .build()
        .context("couldn't start the runtime")?;
    runtime.block_on(daemon(data, endings, signalled, report))
}

/// Serves until `signalled` flips, then waits for every actor to end.
async fn daemon(
    data: PathBuf,
    endings: Endings,
    mut signalled: watch::Receiver<bool>,
    report: Option<&mut Report>,
) -> anyhow::Result<()> {
    let socket = data.join("patchbayd.sock");
    let listener = bind(&socket)?;
    let (inbox, inbox_rx) = mpsc::unbounded_channel();

    let (found, main_terminals) = {
        let data = data.clone();
        tokio::task::spawn_blocking(move || {
            (
                registry::scan(&data),
                main_conductor::ended_terminals(&data),
            )
        })
        .await?
    };
    let recordings = Recordings::new(&data);
    let tools = Actors {
        recordings: recordings.clone(),
        data,
        inbox: inbox.clone(),
        signalled: signalled.clone(),
        endings,
        handle: tokio::runtime::Handle::current(),
        terminals: Arc::new(PtyHost::new(HostSettings::default())),
        escapes: crate::terminal_claude::Escapes::default(),
        typed: crate::terminal_claude::Typed::default(),
        notify: crate::notify::from_environment(),
    };
    let registry = tokio::spawn(registry::keep(
        found,
        main_terminals,
        inbox_rx,
        tools,
        crate::awake::from_environment(),
    ));
    // Each answer being made holds a `busy`, so the daemon can wait for them to be sent.
    let (busy, mut idle) = mpsc::channel::<()>(1);
    let accepting = tokio::spawn(accept(
        listener,
        inbox.clone(),
        busy.downgrade(),
        recordings,
    ));
    if let Some(report) = report {
        report.ready();
    }

    // The sender is dropped only when the process ends.
    let _ = signalled.wait_for(|signalled| *signalled).await;
    accepting.abort();
    // The registry ends every actor and waits for them.
    let (done, ended) = oneshot::channel();
    if inbox.send(Inbox::Shutdown(done)).is_ok() {
        let _ = ended.await;
    }
    let _ = registry.await;
    // A reply the registry gave or dropped as it stopped is still to be written;
    // a client that never reads can't keep the daemon up past `UNSENT`.
    drop(busy);
    if tokio::time::timeout(UNSENT, idle.recv()).await.is_err() {
        warn!("a client didn't read its replies; stopping without them");
    }
    // A stale socket file would only make the next start remove it.
    let _ = fs::remove_file(&socket);
    Ok(())
}

async fn accept(
    listener: UnixListener,
    inbox: mpsc::UnboundedSender<Inbox>,
    busy: mpsc::WeakSender<()>,
    recordings: Recordings,
) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(connection::serve(
                    stream,
                    inbox.clone(),
                    busy.clone(),
                    recordings.clone(),
                ));
            }
            Err(error) => warn!("couldn't accept a connection: {error}"),
        }
    }
}

/// Binds the socket, owner only. The lock is held, so a file already there
/// is a dead daemon's.
fn bind(socket: &Path) -> anyhow::Result<UnixListener> {
    match fs::remove_file(socket) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => bail!(
            "couldn't remove the old socket {}: {error}",
            socket.display()
        ),
    }
    // Made owner-only, not chmod'ed after: a connection made in between
    // would outlive the chmod. No other thread makes files yet.
    let before = umask(Mode::from_bits_truncate(0o177));
    let bound = UnixListener::bind(socket);
    umask(before);
    bound.with_context(|| {
        format!(
            "couldn't bind {} (a socket path is at most about 100 bytes)",
            socket.display()
        )
    })
}

/// How long a lock whose daemon is dead may stay taken.
const LOCK_OUTLIVES: Duration = Duration::from_secs(5);

/// The one-daemon lock: an exclusive lock on `patchbayd.lock`, holding the
/// daemon's pid for the message of the daemon that finds it taken.
struct DaemonLock {
    _file: File,
}

impl DaemonLock {
    fn take(path: &Path) -> anyhow::Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("couldn't open {}", path.display()))?;
        let deadline = Instant::now() + LOCK_OUTLIVES;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    let pid = holder(path);
                    // A child that a killed daemon was just forking has its
                    // lock until it runs its program.
                    if !alive(&pid) && Instant::now() < deadline {
                        continue;
                    }
                    bail!(
                        "patchbayd is already running (pid {pid}); lock {}",
                        path.display()
                    );
                }
                Err(TryLockError::Error(error)) => {
                    return Err(error).with_context(|| format!("couldn't lock {}", path.display()));
                }
            }
        }
        file.set_len(0)?;
        write!(file, "{}", std::process::id())?;
        file.flush()?;
        Ok(Self { _file: file })
    }
}

/// The pid in a taken lock. Its holder writes it just after taking the lock,
/// over what a crashed daemon may have left, so a daemon that lost a race
/// waits a moment for a pid that is alive.
fn holder(lock: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let pid = fs::read_to_string(lock).unwrap_or_default();
        if alive(pid.trim()) || Instant::now() >= deadline {
            return pid.trim().to_string();
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Whether `pid` names a live process; EPERM means alive, someone else's.
fn alive(pid: &str) -> bool {
    match pid.parse::<i32>() {
        Ok(pid) if pid > 0 => !matches!(kill(Pid::from_raw(pid), None), Err(Errno::ESRCH)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dead_daemons_pid_is_not_named_while_the_winner_writes_its_own() {
        let home = tempfile::tempdir().expect("a temp dir");
        let lock = home.path().join("patchbayd.lock");
        let mut ended = std::process::Command::new("true").spawn().expect("true");
        let dead = ended.id();
        ended.wait().expect("waited");
        fs::write(&lock, dead.to_string()).expect("a crashed daemon's pid");
        let winner = thread::spawn({
            let lock = lock.clone();
            move || {
                thread::sleep(Duration::from_millis(100));
                fs::write(&lock, std::process::id().to_string()).expect("the winner's pid");
            }
        });

        let named = holder(&lock);

        winner.join().expect("joined");
        assert_eq!(named, std::process::id().to_string());
    }

    #[test]
    fn a_lock_that_outlives_its_killed_daemon_for_a_moment_is_taken() {
        let home = tempfile::tempdir().expect("a temp dir");
        let path = home.path().join("patchbayd.lock");
        let mut ended = std::process::Command::new("true").spawn().expect("true");
        let dead = ended.id();
        ended.wait().expect("waited");
        fs::write(&path, dead.to_string()).expect("the killed daemon's pid");
        // As a child it forked just before it was killed does.
        let kept = File::open(&path).expect("the lock file");
        kept.lock().expect("locked");
        let child = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            drop(kept);
        });

        let taken = DaemonLock::take(&path);

        child.join().expect("joined");
        assert!(taken.is_ok(), "{:?}", taken.err());
    }
}
