//! `patchbayd serve --detach`: the daemon forks off before anything else
//! runs (no thread, no runtime yet), leaves its terminal and session, and
//! tells the parent over a pipe when it serves. The parent returns once the
//! socket answers `initialize`.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::unistd::{ForkResult, dup2_stderr, dup2_stdin, dup2_stdout, fork, pipe, setsid};
use pb_proto::{
    InitializeParams, InitializeResult, Line, Method, PROTOCOL_VERSION, Request, RequestId,
};

/// How long the parent waits for the daemon to answer.
const PATIENCE: Duration = Duration::from_secs(10);
const READY: u8 = b'R';
const FAILED: u8 = b'E';

/// Which side of the fork this process is.
pub(super) enum Side {
    /// Nothing left to serve: the parent has waited, or the daemon told it why
    /// it can't serve. The process ends with this code.
    Ended(ExitCode),
    /// The daemon, to serve and to report to its parent.
    Daemon(Report),
}

/// The daemon's end of the pipe to the parent that waits for it.
pub(super) struct Report {
    pipe: File,
}

impl Report {
    /// The socket is bound and accepted on.
    pub(super) fn ready(&mut self) {
        let _ = self.pipe.write_all(&[READY]);
    }

    /// The daemon could not serve; the parent prints why.
    pub(super) fn failed(&mut self, error: &str) {
        let _ = self.pipe.write_all(&[&[FAILED], error.as_bytes()].concat());
    }
}

/// Forks. Call it before any thread exists: a fork keeps only the calling thread.
pub(super) fn detach(socket: &Path, log: &Path) -> anyhow::Result<Side> {
    let (read, write) = pipe().context("couldn't make a pipe")?;
    // Steps must not inherit either end.
    for end in [&read, &write] {
        fcntl(end, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).context("couldn't set up a pipe")?;
    }
    // SAFETY: the process is single-threaded here (see above), so the child
    // may do anything the parent could.
    match unsafe { fork() }.context("couldn't fork")? {
        ForkResult::Parent { .. } => {
            drop(write);
            Ok(Side::Ended(wait_for(read, socket, log, PATIENCE)))
        }
        ForkResult::Child => {
            drop(read);
            Ok(daemon(Report { pipe: write.into() }, leave_terminal()))
        }
    }
}

/// The daemon's side once it tried to leave the terminal.
fn daemon(mut report: Report, left: anyhow::Result<()>) -> Side {
    match left {
        Ok(()) => Side::Daemon(report),
        // Its stderr may still be the terminal: the parent prints it, once.
        Err(error) => {
            report.failed(&format!("{error:#}"));
            Side::Ended(ExitCode::FAILURE)
        }
    }
}

/// A session of its own (no terminal, so no SIGHUP when it closes) and no stdio.
fn leave_terminal() -> anyhow::Result<()> {
    setsid().context("couldn't leave the terminal's session")?;
    let null = File::options()
        .read(true)
        .write(true)
        .open("/dev/null")
        .context("couldn't open /dev/null")?;
    dup2_stdin(&null)?;
    dup2_stdout(&null)?;
    dup2_stderr(&null)?;
    Ok(())
}

/// Waits for the daemon's word and its answer; 0 once it answers.
fn wait_for(pipe: OwnedFd, socket: &Path, log: &Path, patience: Duration) -> ExitCode {
    let deadline = Instant::now() + patience;
    let mut pipe = File::from(pipe);
    if fcntl(&pipe, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).is_err() {
        eprintln!("error: couldn't set up a pipe");
        return ExitCode::FAILURE;
    }
    let mut said = Vec::new();
    let mut ended = false;
    loop {
        ended |= drain(&mut pipe, &mut said);
        match said.first() {
            Some(&READY) if answers(socket) => return ExitCode::SUCCESS,
            Some(&FAILED) if ended => {
                eprintln!("error: {}", String::from_utf8_lossy(&said[1..]));
                return ExitCode::FAILURE;
            }
            // Ended after its word, or before it: either way it won't answer.
            Some(&READY) | None if ended => {
                eprintln!(
                    "error: patchbayd ended before it answered; see {}",
                    log.display()
                );
                return ExitCode::FAILURE;
            }
            _ => {}
        }
        if Instant::now() >= deadline {
            // Not killed: it may only be slow, and it owns the patches.
            eprintln!(
                "error: patchbayd didn't answer within {} s; see {}",
                patience.as_secs(),
                log.display()
            );
            return ExitCode::FAILURE;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Reads what is there into `said`; whether the daemon closed its end.
fn drain(pipe: &mut File, said: &mut Vec<u8>) -> bool {
    let mut buffer = [0; 1024];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => return true,
            Ok(count) => said.extend_from_slice(&buffer[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return false,
            Err(_) => return true,
        }
    }
}

/// Whether a connection to `socket` is answered `initialize`.
fn answers(socket: &Path) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket) else {
        return false;
    };
    let timeout = Some(Duration::from_secs(1));
    if stream.set_read_timeout(timeout).is_err() || stream.set_write_timeout(timeout).is_err() {
        return false;
    }
    let params = InitializeParams {
        client: "patchbayd serve --detach".to_string(),
        protocol_version: PROTOCOL_VERSION,
        token: None,
    };
    let request = Line::Request(Request {
        id: RequestId::Number(1),
        method: Method::Initialize(params),
    });
    let Ok(line) = pb_proto::to_line(&request) else {
        return false;
    };
    if writeln!(stream, "{line}").is_err() {
        return false;
    }
    let mut answer = String::new();
    let mut byte = [0];
    // One line, read a byte at a time: the stream is dropped after it.
    while stream.read(&mut byte).is_ok_and(|count| count == 1) && byte[0] != b'\n' {
        answer.push(char::from(byte[0]));
    }
    match pb_proto::from_line(&answer) {
        Ok(Line::Response(response)) => response.result_as::<InitializeResult>().is_ok(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A parent's wait on a pipe the test speaks for the daemon on.
    fn waited(said: &[u8], ends: bool, patience: Duration) -> (ExitCode, Duration) {
        let (read, write) = pipe().expect("a pipe");
        let mut write = File::from(write);
        write.write_all(said).expect("written");
        let _open = (!ends).then_some(write);
        let home = tempfile::tempdir().expect("a temp dir");
        let started = Instant::now();
        let code = wait_for(
            read,
            &home.path().join("patchbayd.sock"),
            &home.path().join("patchbayd.log"),
            patience,
        );
        (code, started.elapsed())
    }

    #[test]
    fn a_daemon_that_cannot_leave_its_terminal_tells_the_parent() {
        let (read, write) = pipe().expect("a pipe");
        let report = Report { pipe: write.into() };

        let side = daemon(report, Err(anyhow::anyhow!("couldn't leave the terminal")));

        assert!(matches!(side, Side::Ended(code) if code == ExitCode::FAILURE));
        let mut said = String::new();
        File::from(read).read_to_string(&mut said).expect("read");
        assert_eq!(said, "Ecouldn't leave the terminal");
    }

    #[test]
    fn a_daemon_that_ends_after_its_ready_is_reported_at_once() {
        let (code, took) = waited(&[READY], true, PATIENCE);

        assert_eq!(code, ExitCode::FAILURE);
        assert!(took < Duration::from_secs(5), "waited {took:?}");
    }

    #[test]
    fn a_daemon_that_ends_without_a_word_is_reported_at_once() {
        let (code, took) = waited(&[], true, PATIENCE);

        assert_eq!(code, ExitCode::FAILURE);
        assert!(took < Duration::from_secs(5), "waited {took:?}");
    }

    #[test]
    fn a_daemon_that_never_answers_is_given_up_on() {
        let (code, took) = waited(&[], false, Duration::from_millis(200));

        assert_eq!(code, ExitCode::FAILURE);
        assert!(took >= Duration::from_millis(200), "waited {took:?}");
    }
}
