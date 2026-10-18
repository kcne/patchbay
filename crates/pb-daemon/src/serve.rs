//! `patchbayd serve`: the daemon. It takes `<data>/patchbayd.lock`, serves
//! JSON-RPC lines on `<data>/patchbayd.sock`, and carries every open,
//! unpaused patch on an actor of its own (D11: startup and recovery are the
//! same). INT, TERM and HUP end every live run as Ctrl-C does in the
//! foreground, then the daemon exits 0: a patch that could not be carried is
//! listed stuck, never the daemon's exit code.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use clap::Args;
use nix::sys::stat::{Mode, umask};
use tokio::net::UnixListener;
use tokio::runtime::Builder;
use tokio::sync::{mpsc, watch};
use tracing::warn;

use crate::log::data_dir;
use crate::logging;
use crate::shell::mute_steps;
use crate::stop::{self, Endings};

mod actor;
mod connection;
mod registry;
mod rows;

use actor::Actors;
use registry::Inbox;

/// What `patchbayd serve` takes.
#[derive(Args)]
pub(crate) struct ServeArgs {
    /// Returns once the daemon answers on its socket; the daemon runs on with no terminal.
    #[arg(long)]
    detach: bool,
}

/// Runs the daemon until a signal; 0 after a signal, 1 if it couldn't start.
pub(crate) fn run(args: ServeArgs) -> ExitCode {
    match serve(args.detach) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn serve(detached: bool) -> anyhow::Result<()> {
    logging::serve_logs(detached)?;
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
    let runtime = Builder::new_multi_thread()
        .enable_io()
        .build()
        .context("couldn't start the runtime")?;
    runtime.block_on(daemon(data, endings, signalled))
}

/// Serves until `signalled` flips, then waits for every actor to end.
async fn daemon(
    data: PathBuf,
    endings: Endings,
    mut signalled: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let socket = data.join("patchbayd.sock");
    let listener = bind(&socket)?;
    let (inbox, inbox_rx) = mpsc::unbounded_channel();

    let found = {
        let data = data.clone();
        tokio::task::spawn_blocking(move || registry::scan(&data)).await?
    };
    let tools = Actors {
        data,
        inbox: inbox.clone(),
        signalled: signalled.clone(),
        endings,
        handle: tokio::runtime::Handle::current(),
    };
    let mut actors = Vec::new();
    let mut summaries = Vec::new();
    for patch in found {
        if patch.carry {
            let id = patch.summary.id;
            let actor = tokio::task::spawn_blocking({
                let tools = tools.clone();
                move || actor::run(id, &tools)
            });
            actors.push(tokio::spawn(actor::outlive(id, actor, inbox.clone())));
        }
        summaries.push(patch.summary);
    }
    tokio::spawn(registry::keep(summaries, inbox_rx));
    let accepting = tokio::spawn(accept(listener, inbox));

    // The sender is dropped only when the process ends.
    let _ = signalled.wait_for(|signalled| *signalled).await;
    accepting.abort();
    for actor in actors {
        // `outlive` turns an actor's panic into its patch's stuck row.
        let _ = actor.await;
    }
    // A stale socket file would only make the next start remove it.
    let _ = fs::remove_file(&socket);
    Ok(())
}

async fn accept(listener: UnixListener, inbox: mpsc::UnboundedSender<Inbox>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(connection::serve(stream, inbox.clone()));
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
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let pid = fs::read_to_string(path).unwrap_or_default();
                bail!(
                    "patchbayd is already running (pid {}); lock {}",
                    pid.trim(),
                    path.display()
                );
            }
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("couldn't lock {}", path.display()));
            }
        }
        file.set_len(0)?;
        write!(file, "{}", std::process::id())?;
        file.flush()?;
        Ok(Self { _file: file })
    }
}
