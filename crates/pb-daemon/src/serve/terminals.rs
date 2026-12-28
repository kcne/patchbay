//! `terminal.input` and `terminal.resize`: what a client types into or sizes
//! on a live interactive run's terminal, and why it is refused otherwise.

use base64::Engine;
use pb_core::TerminalId;
use pb_proto::{ErrorData, RpcError, code};
use pb_pty::{Error, TerminalHost, TerminalSize};

use crate::terminal_claude::{Escapes, Typed};

/// Which run of a patch has a terminal, as its patch's view says. The host
/// knows only live interactive runs' terminals, so this tells what a terminal
/// it doesn't know is: a headless run's, an ended run's, or none at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RunOf {
    /// No run has it.
    None,
    /// A run that has not ended has it.
    Live,
    /// A run that ended has it: the host forgot it, as after a restart.
    Ended,
}

/// Types `bytes_b64` (base64) into `terminal`, and notes an Esc in `escapes`
/// and a person's typing in `typed`.
pub(super) fn input(
    (host, escapes, typed): (&dyn TerminalHost, &Escapes, &Typed),
    run: RunOf,
    terminal: TerminalId,
    bytes_b64: &str,
) -> Result<(), RpcError> {
    // A closed patch terminal may still be dying: its tab is closed all the same.
    if run == RunOf::Ended {
        return Err(refusal(Error::Ended(terminal), run, terminal));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(bytes_b64)
        .map_err(|error| invalid(format!("`bytes` is not base64: {error}")))?;
    // Before the write, which can block while the terminal is judged idle.
    typed.sent(terminal, &bytes);
    host.write(&terminal, &bytes)
        .map_err(|error| refusal(error, run, terminal))?;
    escapes.sent(terminal, &bytes);
    Ok(())
}

/// Gives `terminal` `size`, at least one row and one column. The last
/// resize wins, whoever sent it.
pub(super) fn resize(
    host: &dyn TerminalHost,
    run: RunOf,
    terminal: TerminalId,
    size: TerminalSize,
) -> Result<(), RpcError> {
    if run == RunOf::Ended {
        return Err(refusal(Error::Ended(terminal), run, terminal));
    }
    if size.rows == 0 || size.columns == 0 {
        return Err(invalid(format!(
            "a terminal needs at least one row and one column, not {}x{}",
            size.rows, size.columns
        )));
    }
    host.resize(&terminal, size)
        .map_err(|error| refusal(error, run, terminal))
}

fn invalid(message: String) -> RpcError {
    RpcError {
        code: code::INVALID_PARAMS,
        message,
        data: None,
    }
}

/// What the client reads when the host can't take its call.
fn refusal(error: Error, run: RunOf, terminal: TerminalId) -> RpcError {
    let (code, data, message) = match (error, run) {
        (Error::Ended(_), _) | (Error::Unknown(_), RunOf::Ended) => (
            code::TERMINAL_ENDED,
            ErrorData::TerminalEnded { terminal },
            format!("terminal {terminal} has ended"),
        ),
        (Error::Unknown(_), RunOf::Live) => (
            code::HEADLESS_TERMINAL,
            ErrorData::HeadlessTerminal { terminal },
            format!("terminal {terminal} is a headless run's: it takes no input"),
        ),
        (Error::Unknown(_), RunOf::None) => (
            code::UNKNOWN_TERMINAL,
            ErrorData::UnknownTerminal { terminal },
            format!("no terminal {terminal}"),
        ),
        (other, _) => {
            return RpcError {
                code: code::INTERNAL_ERROR,
                message: other.to_string(),
                data: None,
            };
        }
    };
    RpcError {
        code,
        message,
        data: Some(data),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb_pty::fake::{Call, FakeHost};
    use pb_pty::{ExitReport, TerminalSpec};

    fn id(n: u128) -> TerminalId {
        TerminalId::from_uuid(uuid::Uuid::from_u128(n))
    }

    fn running(host: &FakeHost, terminal: TerminalId) {
        let spec = TerminalSpec {
            program: "claude".to_owned(),
            args: Vec::new(),
            workdir: std::env::temp_dir(),
            env: Vec::new(),
            exact_env: false,
            size: TerminalSize {
                rows: 24,
                columns: 80,
            },
        };
        host.spawn(terminal, spec).expect("spawns");
    }

    fn typed(text: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    fn data_of(error: &RpcError) -> Option<ErrorData> {
        error.data.clone()
    }

    #[test]
    fn input_reaches_a_live_interactive_terminal() {
        let host = FakeHost::new();
        running(&host, id(1));

        input(
            (&host, &Escapes::default(), &Typed::default()),
            RunOf::Live,
            id(1),
            &typed("ls\r"),
        )
        .expect("typed");

        assert!(host.calls().contains(&Call::Write {
            id: id(1),
            bytes: b"ls\r".to_vec(),
        }));
    }

    #[test]
    fn input_notes_that_a_person_typed() {
        let host = FakeHost::new();
        running(&host, id(1));
        let noted = Typed::default();
        let watched = noted.watch(id(1));
        let send = |text| {
            input(
                (&host, &Escapes::default(), &noted),
                RunOf::Live,
                id(1),
                &typed(text),
            )
            .expect("sent");
            watched.typed()
        };

        assert!(!send(""), "a probe");
        assert!(!send("\x1b[I"), "a focus report");
        assert!(send("l"), "a key");
    }

    #[test]
    fn input_to_an_ended_terminal_is_refused() {
        let host = FakeHost::new();
        running(&host, id(1));
        host.exit(&id(1), ExitReport::Code(0));

        let error = input(
            (&host, &Escapes::default(), &Typed::default()),
            RunOf::Live,
            id(1),
            &typed("ls\r"),
        )
        .expect_err("refused");

        assert_eq!(error.code, code::TERMINAL_ENDED);
        assert_eq!(
            data_of(&error),
            Some(ErrorData::TerminalEnded { terminal: id(1) })
        );
    }

    #[test]
    fn input_to_a_headless_runs_terminal_is_refused() {
        let host = FakeHost::new();

        let error = input(
            (&host, &Escapes::default(), &Typed::default()),
            RunOf::Live,
            id(2),
            &typed("ls\r"),
        )
        .expect_err("refused");

        assert_eq!(error.code, code::HEADLESS_TERMINAL);
        assert_eq!(
            data_of(&error),
            Some(ErrorData::HeadlessTerminal { terminal: id(2) })
        );
    }

    #[test]
    fn input_to_an_unknown_terminal_is_refused() {
        let host = FakeHost::new();

        let error = input(
            (&host, &Escapes::default(), &Typed::default()),
            RunOf::None,
            id(3),
            &typed("ls\r"),
        )
        .expect_err("refused");

        assert_eq!(error.code, code::UNKNOWN_TERMINAL);
    }

    #[test]
    fn input_that_is_not_base64_is_invalid_params() {
        let host = FakeHost::new();
        running(&host, id(1));

        let error = input(
            (&host, &Escapes::default(), &Typed::default()),
            RunOf::Live,
            id(1),
            "not base64!",
        )
        .expect_err("refused");

        assert_eq!(error.code, code::INVALID_PARAMS);
        assert!(!host.calls().iter().any(|c| matches!(c, Call::Write { .. })));
    }

    #[test]
    fn resize_changes_the_terminals_size_and_the_last_one_wins() {
        let host = FakeHost::new();
        running(&host, id(1));
        let size = |rows, columns| TerminalSize { rows, columns };

        resize(&host, RunOf::Live, id(1), size(30, 100)).expect("first");
        resize(&host, RunOf::Live, id(1), size(50, 200)).expect("second");

        let sizes: Vec<TerminalSize> = host
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Resize { size, .. } => Some(size),
                _ => None,
            })
            .collect();
        assert_eq!(sizes, [size(30, 100), size(50, 200)]);
    }

    #[test]
    fn resize_of_a_headless_runs_terminal_is_refused() {
        let host = FakeHost::new();

        let error = resize(
            &host,
            RunOf::Live,
            id(2),
            TerminalSize {
                rows: 10,
                columns: 10,
            },
        )
        .expect_err("refused");

        assert_eq!(error.code, code::HEADLESS_TERMINAL);
    }

    #[test]
    fn input_to_an_ended_runs_terminal_the_host_forgot_is_refused_as_ended() {
        let host = FakeHost::new();

        let error = input(
            (&host, &Escapes::default(), &Typed::default()),
            RunOf::Ended,
            id(4),
            &typed("ls\r"),
        )
        .expect_err("refused");

        assert_eq!(error.code, code::TERMINAL_ENDED);
        assert_eq!(
            data_of(&error),
            Some(ErrorData::TerminalEnded { terminal: id(4) })
        );
    }

    #[test]
    fn a_resize_to_zero_rows_or_columns_is_invalid_params() {
        let host = FakeHost::new();
        running(&host, id(1));

        for (rows, columns) in [(0, 80), (24, 0), (0, 0)] {
            let error = resize(&host, RunOf::Live, id(1), TerminalSize { rows, columns })
                .expect_err("refused");
            assert_eq!(error.code, code::INVALID_PARAMS, "{rows}x{columns}");
        }
        assert!(
            !host
                .calls()
                .iter()
                .any(|c| matches!(c, Call::Resize { .. }))
        );
    }
}
