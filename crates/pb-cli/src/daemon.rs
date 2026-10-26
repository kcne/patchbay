//! `patchbay daemon restart`: replaces the running daemon with the installed one.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pb_client::Client;
use pb_proto::{Method, PatchList, PatchStatus};

/// How long the old daemon gets to end its runs and let go of its socket.
const PATIENCE: Duration = Duration::from_secs(10);

/// Stops the daemon named by its lock file, starts the installed `patchbayd`,
/// and says which version answers.
pub fn restart() -> Result<String, String> {
    let home = pb_client::data_dir().map_err(|error| error.to_string())?;
    let socket = home.join("patchbayd.sock");
    if let Some(pid) = running_daemon(&home) {
        if let Some(open) = open_patches(&socket) {
            if open > 0 {
                eprintln!(
                    "patchbay: {open} open patches carry on; a build that changes stored events \
                     (label `stored-format`) needs them closed first"
                );
            }
        }
        stop(&pid, &socket)?;
    }
    start()?;
    let client = Client::connect_to(&socket, "patchbay-cli").map_err(|error| error.to_string())?;
    Ok(format!(
        "patchbayd {} running",
        client.hello().daemon_version
    ))
}

/// The pid in the lock file, if it is a live `patchbayd` (a stale pid may be reused).
fn running_daemon(home: &Path) -> Option<String> {
    let pid = fs::read_to_string(home.join("patchbayd.lock")).ok()?;
    let pid = pid.trim().to_string();
    let command = Command::new("ps")
        .args(["-o", "command=", "-p", &pid])
        .output()
        .ok()?;
    String::from_utf8_lossy(&command.stdout)
        .contains("patchbayd")
        .then_some(pid)
}

fn open_patches(socket: &Path) -> Option<usize> {
    let mut client = Client::connect_to(socket, "patchbay-cli").ok()?;
    let list: PatchList = client.call(Method::PatchList).ok()?;
    Some(
        list.patches
            .iter()
            .filter(|patch| patch.status != PatchStatus::Closed)
            .count(),
    )
}

/// SIGTERM, then waits until the daemon is gone and its socket with it.
fn stop(pid: &str, socket: &Path) -> Result<(), String> {
    let sent = Command::new("kill")
        .args(["-TERM", pid])
        .status()
        .map_err(|error| format!("couldn't run kill: {error}"))?;
    if !sent.success() {
        return Err(format!("couldn't stop the daemon (pid {pid})"));
    }
    let deadline = Instant::now() + PATIENCE;
    while socket.exists() || alive(pid) {
        if Instant::now() >= deadline {
            return Err(format!(
                "the daemon (pid {pid}) is still there after {} s",
                PATIENCE.as_secs()
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// `patchbayd serve --detach` returns once the new daemon answers.
fn start() -> Result<(), String> {
    let daemon = installed_daemon();
    let status = Command::new(&daemon)
        .args(["serve", "--detach"])
        .stdin(Stdio::null())
        .status()
        .map_err(|error| format!("couldn't start {}: {error}", daemon.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} serve --detach failed", daemon.display()))
    }
}

/// The `patchbayd` beside this program, else the one on `PATH`.
fn installed_daemon() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("patchbayd")))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("patchbayd"))
}
