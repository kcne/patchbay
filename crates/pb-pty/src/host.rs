//! `PtyHost`: terminals in real PTYs through portable-pty.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use portable_pty::{Child, CommandBuilder, ExitStatus, MasterPty, PtySize, native_pty_system};

use crate::channel::Channel;
use crate::tree::{descendants, outside_group};
use crate::{
    Error, ExitReport, Subscription, TerminalHost, TerminalId, TerminalSize, TerminalSpec,
};

/// Settings of a [`PtyHost`].
#[derive(Debug, Clone)]
pub struct HostSettings {
    /// How long a killed program may take to end after SIGHUP before SIGKILL; also how long
    /// the exit report waits for the last output once the program has ended.
    pub grace: Duration,
    /// How many output chunks a subscriber may lag behind before it misses some. The
    /// spawning subscription is exempt: it never misses.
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

/// The report for what `wait` returned.
fn report_of(status: std::io::Result<ExitStatus>) -> ExitReport {
    match status {
        Ok(status) => match status.signal() {
            Some(signal) => ExitReport::Signal(signal_name(signal)),
            None => ExitReport::Code(status.exit_code()),
        },
        Err(_) => ExitReport::Unknown,
    }
}

/// Ends a program we started but could not wire up, so it doesn't run in a PTY nobody tracks.
fn abandon(group: Option<Pid>, child: &mut dyn Child) {
    match group {
        Some(group) => {
            let _ = killpg(group, Signal::SIGKILL);
        }
        None => {
            let _ = child.kill();
        }
    }
    let _ = child.wait();
}

/// Whether none of `pids` exists any more.
fn none_alive(pids: &[Pid]) -> bool {
    pids.iter()
        .all(|pid| kill(*pid, None) == Err(nix::errno::Errno::ESRCH))
}

/// Waits for the program, then publishes how it ended.
fn report_exit(
    child: &mut dyn Child,
    terminal: &Terminal,
    reader_finished: &mpsc::Receiver<()>,
    grace: Duration,
) {
    let status = child.wait();
    // The leader is gone; anything still holding the PTY would keep the reader open.
    if let Some(group) = terminal.group {
        let _ = killpg(group, Signal::SIGKILL);
    }
    // A descendant that left the group (setsid) can hold the PTY for as long as it likes
    // (Linux; macOS revokes the terminal when the leader exits): the last output gets
    // `grace`, then the report goes anyway.
    let _ = reader_finished.recv_timeout(grace);
    *terminal.io.lock().unwrap_or_else(PoisonError::into_inner) = None;
    terminal.channel.finish(report_of(status));
}

impl TerminalHost for PtyHost {
    fn spawn(&self, id: TerminalId, spec: TerminalSpec) -> Result<Subscription, Error> {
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
        if spec.exact_env {
            todo!("clear the inherited environment")
        }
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
        let group = child
            .process_id()
            .and_then(|pid| i32::try_from(pid).ok())
            .map(Pid::from_raw);

        let ends = pair
            .master
            .try_clone_reader()
            .and_then(|reader| Ok((reader, pair.master.take_writer()?)));
        let (reader, writer) = match ends {
            Ok(ends) => ends,
            Err(e) => {
                abandon(group, &mut *child);
                return Err(spawn_error(&spec, e));
            }
        };

        // The subscription comes with the channel, before the reader starts, so the caller
        // sees the first byte and never misses one.
        let (channel, subscription) = Channel::new(self.settings.channel_capacity);
        let channel = Arc::new(channel);
        let terminal = Arc::new(Terminal {
            channel: channel.clone(),
            io: Mutex::new(Some(Io {
                master: pair.master,
                writer,
            })),
            group,
        });

        let (read_done, reader_finished) = mpsc::channel::<()>();
        let reader_channel = channel.clone();
        let reading = thread::Builder::new()
            .name(format!("pty-read-{id}"))
            .spawn(move || {
                let _done = read_done;
                read_output(reader, &reader_channel);
            });
        if let Err(e) = reading {
            abandon(group, &mut *child);
            return Err(e.into());
        }

        let waiting = terminal.clone();
        let grace = self.settings.grace;
        let waiter = thread::Builder::new()
            .name(format!("pty-wait-{id}"))
            .spawn(move || report_exit(&mut *child, &waiting, &reader_finished, grace));
        if let Err(e) = waiter {
            // The child went with the closure; its group is all we can still reach.
            if let Some(group) = group {
                let _ = killpg(group, Signal::SIGKILL);
            }
            return Err(e.into());
        }

        terminals.insert(id, terminal);
        Ok(subscription)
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
        let grace = self.settings.grace;
        // Reading the process table takes tens of milliseconds, too long for an async caller.
        thread::Builder::new()
            .name(format!("pty-kill-{id}"))
            .spawn(move || {
                // Before the signal: once the leader dies, its children go to init and are lost.
                let tree = descendants(group);
                // What closing a terminal window sends: lets the program say goodbye.
                let _ = killpg(group, Signal::SIGHUP);
                // Group members already got it; a second would run their HUP handler twice.
                for pid in outside_group(&tree, group) {
                    let _ = kill(pid, Signal::SIGHUP);
                }
                let tree: Vec<Pid> = tree.iter().map(|child| child.pid).collect();
                let deadline = Instant::now() + grace;
                while !(terminal.channel.exit().is_some() && none_alive(&tree)) {
                    if Instant::now() >= deadline {
                        if terminal.channel.exit().is_none() {
                            let _ = killpg(group, Signal::SIGKILL);
                        }
                        // Even after the leader ended. A pid could in theory have been
                        // reused within the grace period; we accept that tiny risk.
                        for pid in &tree {
                            let _ = kill(*pid, Signal::SIGKILL);
                        }
                        return;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_results_become_exit_reports() {
        assert_eq!(
            report_of(Ok(ExitStatus::with_exit_code(3))),
            ExitReport::Code(3)
        );
        assert_eq!(
            report_of(Ok(ExitStatus::with_signal("Killed: 9"))),
            ExitReport::Signal("KILL".into())
        );
        assert_eq!(
            report_of(Err(std::io::Error::other("no child"))),
            ExitReport::Unknown
        );
    }

    #[test]
    fn the_exit_report_does_not_wait_for_a_reader_that_never_finishes() {
        let pair = native_pty_system()
            .openpty(pty_size(TerminalSize {
                rows: 24,
                columns: 80,
            }))
            .unwrap();
        let mut child = pair
            .slave
            .spawn_command(CommandBuilder::new("true"))
            .unwrap();
        let terminal = Terminal {
            channel: Arc::new(Channel::new(8).0),
            io: Mutex::new(None),
            group: None,
        };
        // Its sender stays alive: the reader is blocked behind a held PTY.
        let (_reader_still_running, reader_finished) = mpsc::channel::<()>();
        let (reported, report) = mpsc::channel();

        thread::spawn(move || {
            report_exit(
                &mut *child,
                &terminal,
                &reader_finished,
                Duration::from_millis(100),
            );
            let _ = reported.send(terminal.channel.exit());
        });

        let report = report.recv_timeout(Duration::from_secs(5));
        assert_eq!(report, Ok(Some(ExitReport::Code(0))));
    }

    #[test]
    fn an_abandoned_program_is_ended_and_reaped() {
        let pair = native_pty_system()
            .openpty(pty_size(TerminalSize {
                rows: 24,
                columns: 80,
            }))
            .unwrap();
        let mut command = CommandBuilder::new("sleep");
        command.arg("60");
        let mut child = pair.slave.spawn_command(command).unwrap();
        let pid = Pid::from_raw(i32::try_from(child.process_id().unwrap()).unwrap());

        abandon(Some(pid), &mut *child);

        assert_eq!(
            nix::sys::signal::kill(pid, None),
            Err(nix::errno::Errno::ESRCH)
        );
    }
}
