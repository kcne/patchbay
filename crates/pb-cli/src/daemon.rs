//! `patchbay daemon restart`: replaces the running daemon with the installed one.

use std::env;
use std::fs::{self, File, TryLockError};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pb_client::Client;
use pb_proto::{Method, PatchList, PatchStatus};

/// How long the old daemon gets to end its runs and let go of its socket: its
/// own worst case is `TERM_AFTER` (10 s) and `KILL_AFTER` (5 s) in
/// `pb-daemon/src/stop.rs`, then `UNSENT` (2 s) in `pb-daemon/src/serve.rs`.
const PATIENCE: Duration = Duration::from_secs(20);

/// Stops the daemon holding the lock, starts the installed `patchbayd`, and
/// says which version answers.
pub fn restart() -> Result<String, String> {
    let home = pb_client::data_dir().map_err(|error| error.to_string())?;
    let socket = home.join("patchbayd.sock");
    if let Some(pid) = running_daemon(&home.join("patchbayd.lock"))? {
        if let Some(open) = open_patches(&socket)
            && open > 0
        {
            let carry = if open == 1 {
                "patch carries"
            } else {
                "patches carry"
            };
            eprintln!(
                "patchbay: {open} open {carry} on; a build that changes stored events \
                 (label `stored-format`) needs them closed first"
            );
        }
        stop(pid)?;
    }
    // Spawns the installed `patchbayd` when nothing answers. Another client
    // (the TUI's reconnect, a hook) may have spawned one in the gap; it is
    // already the installed one, so this connects to it.
    let client = Client::connect("patchbay-cli").map_err(|error| error.to_string())?;
    Ok(format!(
        "patchbayd {} running",
        client.hello().daemon_version
    ))
}

/// The pid in the lock file while a daemon holds the lock. A lock nobody
/// holds is stale, and its pid may belong to another process by now.
fn running_daemon(lock: &Path) -> Result<Option<u32>, String> {
    let file = match File::open(lock) {
        Ok(file) => file,
        Err(_) => return Ok(None),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(None),
        Err(TryLockError::WouldBlock) => {
            // The holder writes its pid just after taking the lock, over the
            // pid of the daemon before it, which may be dead or reused.
            let deadline = Instant::now() + Duration::from_secs(1);
            loop {
                let pid = fs::read_to_string(lock).unwrap_or_default();
                if let Ok(pid) = pid.trim().parse::<u32>()
                    && pid > 0
                    && alive(pid)
                {
                    return Ok(Some(pid));
                }
                if Instant::now() >= deadline {
                    return Err(format!("{} is held but names no live pid", lock.display()));
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
        Err(TryLockError::Error(error)) => {
            Err(format!("couldn't check {}: {error}", lock.display()))
        }
    }
}

fn open_patches(socket: &Path) -> Option<usize> {
    let mut client = Client::connect_to(socket, "patchbay-cli").ok()?;
    let list: PatchList = client.call(Method::PatchList).ok()?;
    Some(
        list.patches
            .iter()
            // A stuck patch has no actor, so nothing of it carries on. One stuck
            // on its Conductor does carry on, and is left out all the same: the
            // list doesn't tell the two apart.
            .filter(|patch| patch.status != PatchStatus::Closed && patch.stuck.is_none())
            .count(),
    )
}

/// SIGTERM, then waits until the daemon is gone. Not on its socket: a client
/// may spawn the next daemon, and its socket, before the old one exits.
fn stop(pid: u32) -> Result<(), String> {
    let sent = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .map_err(|error| format!("couldn't run kill: {error}"))?;
    if !sent.success() {
        return Err(format!("couldn't stop the daemon (pid {pid})"));
    }
    let patience = patience();
    let deadline = Instant::now() + patience;
    while alive(pid) {
        if Instant::now() >= deadline {
            return Err(format!(
                "the daemon (pid {pid}) is still there after {:.1} s; it is still ending its runs. \
                 The installed patchbayd starts with the next `patchbay` call (or another \
                 `patchbay daemon restart`) once it has gone",
                patience.as_secs_f64()
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// `PATIENCE`, or `PATCHBAY_RESTART_PATIENCE_MS` (tests).
fn patience() -> Duration {
    env::var("PATCHBAY_RESTART_PATIENCE_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(PATIENCE)
}

fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_lock_names_its_holder_not_the_dead_daemon_it_replaced() {
        let home = tempfile::tempdir().expect("a temp dir");
        let lock = home.path().join("patchbayd.lock");
        let mut ended = Command::new("true").spawn().expect("true");
        let dead = ended.id();
        ended.wait().expect("waited");
        fs::write(&lock, dead.to_string()).expect("the previous daemon's pid");
        let held = File::options().write(true).open(&lock).expect("the lock");
        held.lock().expect("held");
        let holder = thread::spawn({
            let lock = lock.clone();
            move || {
                thread::sleep(Duration::from_millis(100));
                fs::write(&lock, std::process::id().to_string()).expect("the holder's pid");
            }
        });

        let named = running_daemon(&lock);

        holder.join().expect("joined");
        assert_eq!(named, Ok(Some(std::process::id())));
    }

    #[test]
    fn a_held_lock_that_never_names_a_live_pid_is_an_error() {
        let home = tempfile::tempdir().expect("a temp dir");
        let lock = home.path().join("patchbayd.lock");
        fs::write(&lock, "not a pid").expect("garbage");
        let held = File::options().write(true).open(&lock).expect("the lock");
        held.lock().expect("held");

        assert!(running_daemon(&lock).is_err());
    }
}
