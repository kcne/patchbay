//! Shell tabs (D54): the patch terminals a patch's actor opens and closes. It
//! records each in the log, spawns the person's login shell through the
//! terminal host, and records its output until it ends.

use std::ffi::OsString;
use std::path::Path;

use pb_core::{PatchCommand, PatchError, PatchId, TerminalId, TerminalKind};
use pb_proto::{Empty, ErrorData, RpcError, TerminalOpenedResult, code};
use pb_pty::{Error, ExitReport, Output, Subscription, TerminalSize, TerminalSpec};
use tokio::sync::oneshot;
use tracing::warn;

use super::actor::Actors;
use super::registry::Inbox;
use crate::carry::{Clock, Ledger};
use crate::login_env::StepEnvironment;
use crate::recording::Recording;
use crate::terminal_claude::signal_number;
use crate::world::SystemClock;

/// The size a shell starts at, until the client resizes it.
const START_SIZE: TerminalSize = TerminalSize {
    rows: 24,
    columns: 80,
};

/// What the person's shell never gets from the daemon: they belong to a run.
const RUN_VARIABLES: [&str; 5] = [
    "PATCHBAY_TOKEN",
    "PATCHBAY_RUN",
    "PATCHBAY_HANDOFF",
    "PATCHBAY_CONDUCTOR",
    "PATCHBAY_MAIN_CONDUCTOR",
];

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
    /// daemon before this one had it, and it ended with that daemon. An open
    /// Conductor's is always one: an actor before this one had it.
    pub(super) fn close_lost(&self, ledger: &mut Ledger<'_>) -> anyhow::Result<()> {
        let lost: Vec<TerminalId> = ledger
            .state()
            .patch_terminals()
            .iter()
            .filter(|tab| tab.closed.is_none())
            .filter(|tab| {
                tab.kind == TerminalKind::Conductor
                    || matches!(
                        self.tools.terminals.subscribe(&tab.terminal),
                        Err(Error::Unknown(_))
                    )
            })
            .map(|tab| tab.terminal)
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
        let program = tab_shell(&env, std::env::var_os("SHELL"));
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
/// daemon's own, skipping one that isn't an executable file; else `/bin/sh`.
fn tab_shell(env: &[(String, String)], daemons: Option<OsString>) -> String {
    let logins = env
        .iter()
        .find(|(name, _)| name == "SHELL")
        .map(|(_, shell)| OsString::from(shell));
    [logins, daemons]
        .into_iter()
        .flatten()
        .find(|shell| is_executable(Path::new(shell)))
        .map_or_else(
            || "/bin/sh".to_string(),
            |shell| shell.to_string_lossy().into_owned(),
        )
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::tab_shell;

    fn shell_file(dir: &tempfile::TempDir, name: &str, mode: u32) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.path().join(name);
        std::fs::write(&path, "#!/bin/sh\n").expect("shell file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("mode");
        path.display().to_string()
    }

    #[test]
    fn the_login_shell_comes_from_the_login_environment_first() {
        let dir = tempfile::tempdir().expect("tempdir");
        let logins = shell_file(&dir, "fish", 0o755);
        let daemons = shell_file(&dir, "bash", 0o755);
        let env = vec![("SHELL".to_string(), logins.clone())];

        assert_eq!(tab_shell(&env, Some(OsString::from(&daemons))), logins);
        assert_eq!(tab_shell(&[], Some(OsString::from(&daemons))), daemons);
    }

    #[test]
    fn with_no_shell_named_anywhere_the_tab_runs_bin_sh() {
        assert_eq!(tab_shell(&[], None), "/bin/sh");
    }

    #[test]
    fn a_shell_that_is_missing_or_not_executable_falls_back_to_bin_sh() {
        let dir = tempfile::tempdir().expect("tempdir");
        let plain = shell_file(&dir, "plain", 0o644);
        let env = vec![("SHELL".to_string(), "/no/such/zsh".to_string())];

        assert_eq!(tab_shell(&env, Some(OsString::from(plain))), "/bin/sh");
    }
}
