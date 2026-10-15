//! Shell steps in the foreground: `sh -c <command>` in the workdir, its
//! output streamed to this terminal and its last lines kept for the handoff.

use std::collections::VecDeque;
use std::env;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::thread;

use crate::carry::{ShellDone, ShellEnd, ShellRun, ShellRuns};
use crate::login_env::{self, LoginEnvError, login_environment};
use crate::stop;

/// How many lines of output a shell handoff keeps (§ Runs and handoffs).
const KEPT_LINES: usize = 200;

/// Runs shell steps with this process's terminal as their output, in the
/// login shell's environment.
#[derive(Default)]
pub(crate) struct ForegroundShell {
    /// Read at the first step, once for the process.
    login_env: Option<Vec<(OsString, OsString)>>,
}

/// Which of the process's outputs a line came from.
#[derive(Clone, Copy)]
enum Stream {
    Out,
    Err,
}

impl ForegroundShell {
    /// The environment steps get: the login shell's, else this process's own;
    /// the daemon's `PATCHBAY_*` variables win.
    fn environment(&mut self) -> &[(OsString, OsString)] {
        self.login_env.get_or_insert_with(|| {
            let mut env = match read_login_environment() {
                Ok(env) => env,
                Err(error) => {
                    eprintln!("warning: {error}; steps get patchbayd's own environment");
                    env::vars_os().collect()
                }
            };
            env.extend(
                env::vars_os().filter(|(name, _)| name.as_bytes().starts_with(b"PATCHBAY_")),
            );
            env
        })
    }
}

fn read_login_environment() -> Result<Vec<(OsString, OsString)>, LoginEnvError> {
    let shell = env::var_os("SHELL").unwrap_or_else(|| OsString::from("/bin/zsh"));
    login_environment(&shell, login_env::TIMEOUT)
}

impl ShellRuns for ForegroundShell {
    fn run(&mut self, run: ShellRun<'_>) -> ShellDone {
        let environment = self.environment().to_vec();
        stop::spawning();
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
                let end = if stop::not_spawned() {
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
        stop::spawned(i32::try_from(child.id()).unwrap_or_default());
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
            for (stream, line) in received {
                show(stream, &line);
                if tail.len() == KEPT_LINES {
                    tail.pop_front();
                }
                tail.push_back(plain(&line));
            }
        });
        let waited = child.wait();
        // A step the daemon asked to stop ends however it ends; nothing is recorded of it.
        let stopped = stop::ended();
        let end = match waited {
            _ if stopped => ShellEnd::Stopped,
            Ok(status) => match (status.code(), status.signal()) {
                (Some(code), _) => ShellEnd::Exit(code),
                (None, Some(signal)) => ShellEnd::Signal(signal),
                (None, None) => ShellEnd::NotStarted("ended with no exit code".to_string()),
            },
            Err(error) => ShellEnd::NotStarted(format!("couldn't wait for it: {error}")),
        };
        ShellDone {
            end,
            tail: tail.into(),
        }
    }
}

/// Sends each line `pipe` prints, newline included, until it closes.
fn forward(pipe: impl Read, stream: Stream, lines: Sender<(Stream, Vec<u8>)>) {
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

/// Echoes a line as the process printed it, to the same stream. An
/// unterminated last line gets a newline, so the next human line starts its
/// own line.
fn show(stream: Stream, line: &[u8]) {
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
        let _ = stop::on_signal();
        let mut shell = ForegroundShell {
            login_env: Some(Vec::new()),
        };

        let done = shell.run(ShellRun {
            command: "true",
            workdir: std::path::Path::new("/no/such/workdir"),
        });

        assert_eq!(done.end, ShellEnd::Stopped);
    }
}
