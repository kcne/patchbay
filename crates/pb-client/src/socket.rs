//! Finding the daemon's socket, and starting the daemon when nothing listens.

use std::env;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::ConnectError;

/// How long a missing daemon gets to answer after it is spawned.
const PATIENCE: Duration = Duration::from_secs(2);

/// `PATCHBAY_HOME`, else `~/Library/Application Support/Patchbay`: the same
/// folder as `pb-daemon/src/log.rs::data_dir`, which the daemon uses.
pub fn data_dir() -> Result<PathBuf, ConnectError> {
    if let Some(home) = env::var_os("PATCHBAY_HOME") {
        return Ok(PathBuf::from(home));
    }
    let home = env::var_os("HOME").ok_or(ConnectError::NoHome)?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("Patchbay"))
}

/// Where the daemon logs, for the message when it won't start
/// (`pb-daemon/src/logging.rs::log_file`).
fn log_file() -> Result<PathBuf, ConnectError> {
    if let Some(home) = env::var_os("PATCHBAY_HOME") {
        return Ok(PathBuf::from(home).join("patchbayd.log"));
    }
    let home = env::var_os("HOME").ok_or(ConnectError::NoHome)?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Logs")
        .join("Patchbay")
        .join("patchbayd.log"))
}

/// Where the default daemon listens.
pub(crate) fn path() -> Result<PathBuf, ConnectError> {
    Ok(data_dir()?.join("patchbayd.sock"))
}

/// The daemon's socket; spawns the daemon and retries when nobody listens.
pub(crate) fn reach() -> Result<UnixStream, ConnectError> {
    let socket = path()?;
    if let Ok(stream) = UnixStream::connect(&socket) {
        return Ok(stream);
    }
    spawn()?;
    let deadline = Instant::now() + PATIENCE;
    let mut wait = Duration::from_millis(10);
    loop {
        // A second client that spawned at once loses the daemon's lock and
        // exits; the winner's socket is what this connects to.
        if let Ok(stream) = UnixStream::connect(&socket) {
            return Ok(stream);
        }
        if Instant::now() >= deadline {
            return Err(ConnectError::Silent {
                secs: PATIENCE.as_secs(),
                log: log_file()?.display().to_string(),
            });
        }
        thread::sleep(wait);
        wait = (wait * 2).min(Duration::from_millis(200));
    }
}

/// Starts `patchbayd serve --detach`, the one beside this program, else on `PATH`.
fn spawn() -> Result<(), ConnectError> {
    let beside = env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("patchbayd")))
        .filter(|path| path.is_file());
    let daemon = beside.unwrap_or_else(|| PathBuf::from("patchbayd"));
    Command::new(&daemon)
        .args(["serve", "--detach"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|source| ConnectError::Spawn {
            daemon: daemon.display().to_string(),
            source,
        })
}
