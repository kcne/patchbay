//! Shell tabs (D54): the patch terminals a patch's actor opens and closes. It
//! records each in the log, spawns the person's login shell through the
//! terminal host, and records its output until it ends.

use std::path::Path;

use pb_core::{PatchCommand, PatchError, PatchId, TerminalId, TerminalKind};
use pb_proto::{Empty, ErrorData, RpcError, TerminalOpenedResult, code};
use pb_pty::{Error, ExitReport, Output, Subscription, TerminalSize, TerminalSpec};
use tokio::sync::oneshot;
use tracing::warn;

use super::actor::Actors;
use super::registry::Inbox;
use crate::carry::{Clock, Ledger};
use crate::foreground::SystemClock;
use crate::login_env::StepEnvironment;
use crate::recording::Recording;
use crate::terminal_claude::signal_number;

/// The size a shell starts at, until the client resizes it.
const START_SIZE: TerminalSize = TerminalSize {
    rows: 24,
    columns: 80,
};

/// What the person's shell never gets from the daemon: they belong to a run.
const RUN_VARIABLES: [&str; 3] = ["PATCHBAY_TOKEN", "PATCHBAY_RUN", "PATCHBAY_HANDOFF"];

/// What is asked about a patch's own terminals.
pub(super) enum TabCommand {
    /// Open a shell tab and answer with its terminal.
    Open(oneshot::Sender<Result<TerminalOpenedResult, RpcError>>),
    /// Kill a shell tab.
    Close(TerminalId, oneshot::Sender<Result<Empty, RpcError>>),
    /// Its program ended on its own.
    Exited(TerminalId),
}

impl TabCommand {
    /// Answers the client with why nothing was done.
    pub(super) fn refuse(self, error: RpcError) {
        match self {
            Self::Open(reply) => drop(reply.send(Err(error))),
            Self::Close(_, reply) => drop(reply.send(Err(error))),
            Self::Exited(_) => {}
        }
    }
}

/// What a patch's actor needs to run its shell tabs.
pub(super) struct ShellTabs<'a> {
    pub(super) patch: PatchId,
    pub(super) environment: &'a StepEnvironment,
    pub(super) tools: &'a Actors,
}

impl ShellTabs<'_> {
    /// Does `command`; an error is a log that can't be written.
    pub(super) fn handle(
        &self,
        ledger: &mut Ledger<'_>,
        command: TabCommand,
    ) -> anyhow::Result<()> {
        match command {
            TabCommand::Open(reply) => match self.open(ledger) {
                Ok(opened) => drop(reply.send(opened)),
                Err(error) => {
                    let _ = reply.send(Err(internal(format!("{error:#}"))));
                    return Err(error);
                }
            },
            TabCommand::Close(terminal, reply) => match close(ledger, terminal) {
                Ok(closed) => drop(reply.send(closed)),
                Err(error) => {
                    let _ = reply.send(Err(internal(format!("{error:#}"))));
                    return Err(error);
                }
            },
            TabCommand::Exited(terminal) => {
                // Refused once closed, say by the close that killed it.
                close(ledger, terminal)?.ok();
            }
        }
        Ok(())
    }

    /// Records every open patch terminal the host doesn't know as closed: a
    /// daemon before this one had it, and it ended with that daemon.
    pub(super) fn close_lost(&self, ledger: &mut Ledger<'_>) -> anyhow::Result<()> {
        let lost: Vec<TerminalId> = ledger
            .state()
            .patch_terminals()
            .iter()
            .filter(|tab| tab.closed.is_none())
            .map(|tab| tab.terminal)
            .filter(|terminal| {
                matches!(
                    self.tools.terminals.subscribe(terminal),
                    Err(Error::Unknown(_))
                )
            })
            .collect();
        for terminal in lost {
            close(ledger, terminal)?.ok();
        }
        Ok(())
    }

    /// Records `TerminalOpened`, then spawns the shell; a shell that can't be
    /// spawned is recorded closed.
    fn open(
        &self,
        ledger: &mut Ledger<'_>,
    ) -> anyhow::Result<Result<TerminalOpenedResult, RpcError>> {
        let terminal = ledger.ids.terminal();
        let now = ledger.clock.now();
        // Made before the log says the terminal is there, so it can be followed.
        let recording = self.tools.recordings.begin(terminal, now);
        let opened = ledger.record(PatchCommand::OpenTerminal {
            terminal,
            kind: TerminalKind::Shell,
            session: None,
            now,
        });
        match opened {
            Ok(Ok(())) => {}
            Ok(Err(refused)) => {
                self.tools.recordings.remove(terminal);
                return Ok(Err(invalid(refused.to_string())));
            }
            Err(error) => {
                self.tools.recordings.remove(terminal);
                return Err(error);
            }
        }
        match self.spawn(ledger.workdir().as_deref(), terminal) {
            Ok(subscription) => {
                self.follow(terminal, subscription, recording);
                Ok(Ok(TerminalOpenedResult { terminal }))
            }
            Err(reason) => {
                recording.exited(ledger.clock.now(), None, None);
                close(ledger, terminal)?.ok();
                Ok(Err(internal(format!("couldn't start the shell: {reason}"))))
            }
        }
    }

    /// The user's login shell in `workdir`, in exactly the login shell's
    /// environment and with no run's variables.
    fn spawn(&self, workdir: Option<&Path>, terminal: TerminalId) -> Result<Subscription, String> {
        let workdir = workdir.ok_or("the patch has no workdir")?;
        let env: Vec<(String, String)> = self
            .environment
            .get()
            .iter()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .filter(|(name, _)| !RUN_VARIABLES.contains(&name.as_str()))
            .collect();
        let program = login_shell(&env, std::env::var("SHELL").ok());
        let spec = TerminalSpec {
            program,
            args: vec!["-l".to_string()],
            workdir: workdir.to_path_buf(),
            env,
            exact_env: true,
            size: START_SIZE,
        };
        self.tools
            .terminals
            .spawn(terminal, spec)
            .map_err(|error| error.to_string())
    }

    /// Records the terminal's output until its program ends, then tells the
    /// registry, so the patch's actor records the close.
    fn follow(&self, terminal: TerminalId, mut output: Subscription, recording: Recording) {
        let (inbox, patch) = (self.tools.inbox.clone(), self.patch);
        self.tools.handle.spawn(async move {
            let clock = SystemClock;
            let mut ended = (None, None);
            while let Some(chunk) = output.next().await {
                match chunk {
                    Output::Bytes(bytes) => recording.output(clock.now(), &bytes),
                    Output::Missed { bytes } => warn!("terminal {terminal}: missed {bytes} bytes"),
                    Output::Exited(report) => ended = exit_of(&report),
                    _ => {}
                }
            }
            recording.exited(clock.now(), ended.0, ended.1);
            let _ = inbox.send(Inbox::ShellExited(patch, terminal));
        });
    }
}

/// The exit code, or the signal, a program ended with.
fn exit_of(report: &ExitReport) -> (Option<i32>, Option<i32>) {
    match report {
        ExitReport::Code(code) => (i32::try_from(*code).ok(), None),
        ExitReport::Signal(name) => (None, signal_number(name)),
        _ => (None, None),
    }
}

/// Records the terminal closed; the daemon kills it as it sees the event.
fn close(ledger: &mut Ledger<'_>, terminal: TerminalId) -> anyhow::Result<Result<Empty, RpcError>> {
    let now = ledger.clock.now();
    let closed = ledger.record(PatchCommand::CloseTerminal { terminal, now })?;
    Ok(closed.map(|()| Empty {}).map_err(|refused| match refused {
        PatchError::TerminalAlreadyClosed(_) => RpcError {
            code: code::TERMINAL_ENDED,
            message: format!("terminal {terminal} has ended"),
            data: Some(ErrorData::TerminalEnded { terminal }),
        },
        other => invalid(other.to_string()),
    }))
}

fn invalid(message: String) -> RpcError {
    RpcError {
        code: code::INVALID_PARAMS,
        message,
        data: None,
    }
}

fn internal(message: String) -> RpcError {
    RpcError {
        code: code::INTERNAL_ERROR,
        message,
        data: None,
    }
}

/// The person's login shell: `SHELL` in the login environment, else the
/// daemon's own, else `/bin/sh`, which every Unix has (a Linux daemon may
/// have no zsh).
fn login_shell(env: &[(String, String)], daemons: Option<String>) -> String {
    env.iter()
        .find(|(name, _)| name == "SHELL")
        .map(|(_, shell)| shell.clone())
        .or(daemons)
        .unwrap_or_else(|| "/bin/sh".to_string())
}

#[cfg(test)]
mod tests {
    use super::login_shell;

    #[test]
    fn the_login_shell_comes_from_the_login_environment_first() {
        let env = vec![("SHELL".to_string(), "/usr/bin/fish".to_string())];

        assert_eq!(
            login_shell(&env, Some("/bin/bash".to_string())),
            "/usr/bin/fish"
        );
        assert_eq!(login_shell(&[], Some("/bin/bash".to_string())), "/bin/bash");
    }

    #[test]
    fn with_no_shell_named_anywhere_the_tab_runs_bin_sh() {
        assert_eq!(login_shell(&[], None), "/bin/sh");
    }
}
