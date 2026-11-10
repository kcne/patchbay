//! `PtyHost`: terminals in real PTYs through portable-pty.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::channel::Channel;
use crate::{
    Error, ExitReport, Subscription, TerminalHost, TerminalId, TerminalSize, TerminalSpec,
};

/// Settings of a [`PtyHost`].
#[derive(Debug, Clone)]
pub struct HostSettings {
    /// How long a killed program may take to end after SIGHUP before SIGKILL.
    pub grace: Duration,
    /// How many output chunks a subscriber may lag behind before it misses some.
    pub channel_capacity: usize,
}

impl Default for HostSettings {
    fn default() -> Self {
        Self {
            grace: Duration::from_secs(3),
            channel_capacity: 1024,
        }
    }
}

/// The PTY's two ends we keep while the program runs.
struct Io {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
}

struct Terminal {
    channel: Arc<Channel>,
    io: Mutex<Option<Io>>,
    /// The program is its own session leader, so its pid is its process group.
    group: Option<Pid>,
}

/// Runs terminals in-process.
pub struct PtyHost {
    settings: HostSettings,
    terminals: Mutex<HashMap<TerminalId, Arc<Terminal>>>,
}

impl PtyHost {
    /// A host with these settings.
    pub fn new(settings: HostSettings) -> Self {
        Self {
            settings,
            terminals: Mutex::new(HashMap::new()),
        }
    }

    fn terminals(&self) -> MutexGuard<'_, HashMap<TerminalId, Arc<Terminal>>> {
        self.terminals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn terminal(&self, id: &TerminalId) -> Result<Arc<Terminal>, Error> {
        self.terminals().get(id).cloned().ok_or(Error::Unknown(*id))
    }

    /// The terminal, if it still runs.
    fn live(&self, id: &TerminalId) -> Result<Arc<Terminal>, Error> {
        let terminal = self.terminal(id)?;
        if terminal.channel.exit().is_some() {
            return Err(Error::Ended(*id));
        }
        Ok(terminal)
    }
}

fn pty_size(size: TerminalSize) -> PtySize {
    PtySize {
        rows: size.rows,
        cols: size.columns,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn spawn_error(spec: &TerminalSpec, reason: impl std::fmt::Display) -> Error {
    Error::Spawn {
        program: spec.program.clone(),
        reason: reason.to_string(),
    }
}

/// portable-pty names a signal with `strsignal` ("Killed: 9", "Hangup"); we report `KILL`, `HUP`.
fn signal_name(text: &str) -> String {
    let known = [
        ("Hangup", "HUP"),
        ("Interrupt", "INT"),
        ("Quit", "QUIT"),
        ("Killed", "KILL"),
        ("Terminated", "TERM"),
        ("Segmentation", "SEGV"),
        ("Abort", "ABRT"),
        ("Broken pipe", "PIPE"),
    ];
    known
        .iter()
        .find(|(prefix, _)| text.starts_with(prefix))
        .map_or_else(|| text.to_string(), |(_, name)| (*name).to_string())
}

fn read_output(mut reader: Box<dyn Read + Send>, channel: &Channel) {
    let mut buffer = [0u8; 8192];
    // EOF or an error (EIO on Linux once the slave closes) both end the stream.
    while let Ok(n) = reader.read(&mut buffer) {
        if n == 0 {
            break;
        }
        channel.push(buffer[..n].to_vec());
    }
}

impl TerminalHost for PtyHost {
    fn spawn(&self, id: TerminalId, spec: TerminalSpec) -> Result<(), Error> {
        let mut terminals = self.terminals();
        if terminals
            .get(&id)
            .is_some_and(|t| t.channel.exit().is_none())
        {
            return Err(Error::Taken(id));
        }

        let pair = native_pty_system()
            .openpty(pty_size(spec.size))
            .map_err(|e| spawn_error(&spec, e))?;
        let mut command = CommandBuilder::new(&spec.program);
        command.args(&spec.args);
        command.cwd(&spec.workdir);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        for (key, value) in &spec.env {
            command.env(key, value);
        }
        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(|e| spawn_error(&spec, e))?;
        // Ours must go, or the reader never sees the end of the output.
        drop(pair.slave);
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| spawn_error(&spec, e))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| spawn_error(&spec, e))?;

        let channel = Arc::new(Channel::new(self.settings.channel_capacity));
        let group = child
            .process_id()
            .and_then(|pid| i32::try_from(pid).ok())
            .map(Pid::from_raw);
        let terminal = Arc::new(Terminal {
            channel: channel.clone(),
            io: Mutex::new(Some(Io {
                master: pair.master,
                writer,
            })),
            group,
        });

        let reader_channel = channel.clone();
        let reader_thread = thread::Builder::new()
            .name(format!("pty-read-{id}"))
            .spawn(move || read_output(reader, &reader_channel))?;

        let waiting = terminal.clone();
        thread::Builder::new()
            .name(format!("pty-wait-{id}"))
            .spawn(move || {
                let status = child.wait();
                // The leader is gone; anything still holding the PTY would keep the reader open.
                if let Some(group) = waiting.group {
                    let _ = killpg(group, Signal::SIGKILL);
                }
                let _ = reader_thread.join();
                *waiting.io.lock().unwrap_or_else(PoisonError::into_inner) = None;
                let report = match status {
                    Ok(status) => match status.signal() {
                        Some(signal) => ExitReport {
                            code: None,
                            signal: Some(signal_name(signal)),
                        },
                        None => ExitReport {
                            code: Some(status.exit_code()),
                            signal: None,
                        },
                    },
                    Err(_) => ExitReport {
                        code: None,
                        signal: None,
                    },
                };
                waiting.channel.finish(report);
            })?;

        terminals.insert(id, terminal);
        Ok(())
    }

    fn subscribe(&self, id: &TerminalId) -> Result<Subscription, Error> {
        Ok(self.terminal(id)?.channel.subscribe())
    }

    fn write(&self, id: &TerminalId, bytes: &[u8]) -> Result<(), Error> {
        let terminal = self.live(id)?;
        let mut io = terminal.io.lock().unwrap_or_else(PoisonError::into_inner);
        let io = io.as_mut().ok_or(Error::Ended(*id))?;
        io.writer.write_all(bytes)?;
        io.writer.flush()?;
        Ok(())
    }

    fn resize(&self, id: &TerminalId, size: TerminalSize) -> Result<(), Error> {
        let terminal = self.live(id)?;
        let io = terminal.io.lock().unwrap_or_else(PoisonError::into_inner);
        let io = io.as_ref().ok_or(Error::Ended(*id))?;
        io.master
            .resize(pty_size(size))
            .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))
    }

    fn kill(&self, id: &TerminalId) -> Result<(), Error> {
        let terminal = self.terminal(id)?;
        let Some(group) = terminal.group else {
            return Ok(());
        };
        if terminal.channel.exit().is_some() {
            return Ok(());
        }
        // What closing a terminal window sends: lets the program say goodbye.
        let _ = killpg(group, Signal::SIGHUP);
        let grace = self.settings.grace;
        thread::Builder::new()
            .name(format!("pty-kill-{id}"))
            .spawn(move || {
                let deadline = Instant::now() + grace;
                while terminal.channel.exit().is_none() {
                    if Instant::now() >= deadline {
                        let _ = killpg(group, Signal::SIGKILL);
                        return;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            })?;
        Ok(())
    }
}
