//! Shell steps in the foreground: `sh -c <command>` in the workdir, its
//! output streamed to this terminal and its last lines kept for the handoff.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::carry::{ShellDone, ShellEnd, ShellRun, ShellRuns};
use crate::login_env::StepEnvironment;
use crate::stop::Ending;

/// How many lines of output a shell handoff keeps (§ Runs and handoffs).
const KEPT_LINES: usize = 200;

/// How often a running step is ticked.
const TICK: Duration = Duration::from_millis(20);

/// Runs shell steps with this process's terminal as their output, in the
/// login shell's environment.
pub(crate) struct ForegroundShell<'a> {
    environment: &'a StepEnvironment,
    ending: Ending,
}

impl<'a> ForegroundShell<'a> {
    pub(crate) fn new(environment: &'a StepEnvironment, ending: &Ending) -> Self {
        Self {
            environment,
            ending: ending.clone(),
        }
    }
}

/// Which of the process's outputs a line came from.
#[derive(Clone, Copy)]
pub(crate) enum Stream {
    Out,
    Err,
}

impl ShellRuns for ForegroundShell<'_> {
    fn run(&mut self, run: ShellRun<'_>) -> ShellDone {
        let shown = run.shown;
        let environment = self.environment.get().to_vec();
        self.ending.spawning();
        let spawned = Command::new("sh")
            .env_clear()
            .envs(environment)
            .arg("-c")
            .arg(run.command)
            .current_dir(run.workdir)
            // Stdin stays the daemon's: answers come in through it.
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Its own process group: the terminal's Ctrl-C reaches only the
            // daemon, which stops the step (see `stop`).
            .process_group(0)
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                let end = if self.ending.not_spawned() {
                    ShellEnd::Stopped
                } else {
                    ShellEnd::NotStarted(format!("couldn't start: {error}"))
                };
                return ShellDone {
                    end,
                    tail: Vec::new(),
                };
            }
        };
        self.ending
            .spawned(i32::try_from(child.id()).unwrap_or_default());
        let (lines, received) = mpsc::channel();
        let mut tail = VecDeque::with_capacity(KEPT_LINES);
        // One reader per pipe sends whole lines here, so stdout and stderr
        // interleave as they arrive and neither pipe fills while we wait.
        thread::scope(|scope| {
            if let Some(out) = child.stdout.take() {
                let lines = lines.clone();
                scope.spawn(move || forward(out, Stream::Out, lines));
            }
            if let Some(err) = child.stderr.take() {
                let lines = lines.clone();
                scope.spawn(move || forward(err, Stream::Err, lines));
            }
            drop(lines);
            let mut ticked = Instant::now();
            loop {
                let received = received.recv_timeout(TICK);
                // By the clock: a step that never stops printing is ticked too.
                if ticked.elapsed() >= TICK {
                    (run.tick)();
                    ticked = Instant::now();
                }
                let (stream, line) = match received {
                    Ok(line) => line,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                show(stream, &line);
                shown(&lined(&line));
                if tail.len() == KEPT_LINES {
                    tail.pop_front();
                }
                tail.push_back(plain(&line));
            }
        });
        let waited = child.wait();
        // A step the daemon asked to stop ends however it ends; nothing is recorded of it.
        let stopped = self.ending.ended();
        let end = match waited {
            _ if stopped => ShellEnd::Stopped,
            Ok(status) => match (status.code(), status.signal()) {
                (Some(code), _) => ShellEnd::Exit(code),
                (None, Some(signal)) => ShellEnd::Signal(signal),
                (None, None) => ShellEnd::Unread("ended with no exit code".to_string()),
            },
            Err(error) => ShellEnd::Unread(format!("couldn't wait for it: {error}")),
        };
        ShellDone {
            end,
            tail: tail.into(),
        }
    }
}

/// Sends each line `pipe` prints, newline included, until it closes.
pub(crate) fn forward(pipe: impl Read, stream: Stream, lines: Sender<(Stream, Vec<u8>)>) {
    let mut reader = BufReader::new(pipe);
    loop {
        let mut line = Vec::new();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                if lines.send((stream, line)).is_err() {
                    return;
                }
            }
        }
    }
}

/// The line with a newline at its end; an unterminated last line gets one.
pub(crate) fn lined(line: &[u8]) -> Vec<u8> {
    let mut lined = line.to_vec();
    if !lined.ends_with(b"\n") {
        lined.push(b'\n');
    }
    lined
}

/// Set once by `patchbayd serve`: nobody is at its terminal, and the
/// patches' steps would print into each other.
static MUTED: AtomicBool = AtomicBool::new(false);

/// From now on [`show`] echoes nothing.
pub(crate) fn mute_steps() {
    MUTED.store(true, Ordering::SeqCst);
}

/// Echoes a line as the process printed it, to the same stream. An
/// unterminated last line gets a newline, so the next human line starts its
/// own line.
pub(crate) fn show(stream: Stream, line: &[u8]) {
    if MUTED.load(Ordering::SeqCst) {
        return;
    }
    let end: &[u8] = if line.ends_with(b"\n") { b"" } else { b"\n" };
    // A closed terminal doesn't stop the run.
    let _ = match stream {
        Stream::Out => io::stdout().lock().write_all(&[line, end].concat()),
        Stream::Err => io::stderr().lock().write_all(&[line, end].concat()),
    };
}

/// The line as text without its newline or terminal escape codes.
fn plain(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    without_escapes(text.trim_end_matches(['\n', '\r']))
}

/// Removes terminal escape codes: CSI (`ESC [ … final`), OSC (`ESC ] … BEL`
/// or `ESC \`) and the shorter `ESC …` ones.
fn without_escapes(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            plain.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                // Parameters and intermediates, then one final byte in `@`..=`~`.
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            // `ESC ( B` and the like: intermediates, then one final character.
            Some(c) if (' '..='/').contains(&c) => {
                while chars.next_if(|c| (' '..='/').contains(c)).is_some() {}
                chars.next();
            }
            _ => {}
        }
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_escapes_removes_colour_and_titles() {
        let text = "\u{1b}[1;31mred\u{1b}[0m and \u{1b}]0;title\u{7}plain\u{1b}(B";

        let plain = without_escapes(text);

        assert_eq!(plain, "red and plain");
    }

    #[test]
    fn a_stop_during_a_spawn_that_fails_is_a_stop() {
        // The signal lands before the spawn fails: the daemon must stop, not
        // record a failure and carry on deaf to further signals.
        let ending = Ending::new();
        let _ = ending.end();
        let environment = StepEnvironment::fixed(Vec::new());
        let mut shell = ForegroundShell::new(&environment, &ending);

        let done = shell.run(ShellRun {
            tick: &mut || {},
            command: "true",
            workdir: std::path::Path::new("/no/such/workdir"),
            shown: &mut |_| {},
        });

        assert_eq!(done.end, ShellEnd::Stopped);
    }
}
