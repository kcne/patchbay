//! `patchbay attach`: picks the run whose terminal to open, and says how the
//! attachment ended.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use pb_client::{CallError, Client};
use pb_proto::{
    ErrorData, Method, PatchList, PatchView, RunView, TerminalId, TerminalInput,
    TerminalOpenedResult,
};
use pb_tui::{Left, Until};

use crate::{Failure, naming};

/// How long the daemon has to say what a run's terminal does with typing.
const PROBE: Duration = Duration::from_secs(1);

/// Attaches to `patch`'s run `word`, else its only live interactive run.
pub(crate) fn run(client: &mut Client, patch: &str, word: Option<&str>) -> Result<(), Failure> {
    let list: PatchList = client.call(Method::PatchList)?;
    let id = naming::patch(&list.patches, patch)?.id;
    let view: PatchView = client.call(Method::PatchGet { patch: id })?;
    let runs: Vec<&RunView> = view.steps.iter().flat_map(|step| &step.runs).collect();
    let (run, terminal) = match word {
        Some(word) => named(patch, &runs, word)?,
        None => only_live(patch, &runs)?,
    };
    let key = run.key.to_string();
    // A session's runs are turns of the Conductor's terminal, which outlives them.
    let own = view.terminals.iter().any(|tab| tab.terminal == terminal);
    let until = if own { Until::Exit } else { Until::RunDone };
    let left = pb_tui::attach(terminal, until)
        .map_err(|error| Failure::Daemon(format!("run {key}: {error}")))?;
    match left {
        Left::Ended(how) => eprintln!("patchbay attach: run {key} ended: {how}"),
        _ => eprintln!("patchbay attach: detached; run {key} goes on"),
    }
    Ok(())
}

/// Opens the main Conductor and attaches to it (D56).
pub(crate) fn main_conductor(client: &mut Client) -> Result<(), Failure> {
    let opened: TerminalOpenedResult = client.call(Method::ConductorOpen)?;
    // Its terminal outlives any run: only its program's end closes it.
    let left = pb_tui::attach(opened.terminal, Until::Exit)
        .map_err(|error| Failure::Daemon(format!("the main Conductor: {error}")))?;
    match left {
        Left::Ended(how) => eprintln!("patchbay attach: the main Conductor ended: {how}"),
        _ => eprintln!("patchbay attach: detached; the main Conductor goes on"),
    }
    Ok(())
}

/// The run `word` names, if its terminal takes input.
fn named<'a>(
    patch: &str,
    runs: &[&'a RunView],
    word: &str,
) -> Result<(&'a RunView, TerminalId), Failure> {
    let Some(run) = runs.iter().find(|run| run.key.to_string() == word) else {
        return Err(Failure::Usage(format!(
            "no run `{word}` in patch `{patch}`; runs: {}",
            keys(runs)
        )));
    };
    let Some(terminal) = run.terminal else {
        return Err(Failure::Daemon(format!("run {word} has no terminal yet")));
    };
    match probe(terminal)? {
        Takes::Input => Ok((run, terminal)),
        Takes::Headless => Err(Failure::Daemon(headless(word))),
        Takes::Ended => Err(Failure::Daemon(format!(
            "run {word}'s terminal has ended (terminal_ended)"
        ))),
    }
}

/// The patch's one run whose terminal takes input. Runs that share a terminal,
/// the Conductor's turns, count once: as the latest.
fn only_live<'a>(patch: &str, runs: &[&'a RunView]) -> Result<(&'a RunView, TerminalId), Failure> {
    let mut live = Vec::new();
    let mut silent = None;
    for (at, &run) in runs.iter().enumerate() {
        let Some(terminal) = run.terminal else {
            continue;
        };
        let again = |later: &&RunView| later.terminal == Some(terminal);
        if runs.iter().skip(at + 1).any(again) {
            continue;
        }
        match probe(terminal)? {
            Takes::Input => live.push((run, terminal)),
            Takes::Headless => silent = Some(run),
            Takes::Ended => {}
        }
    }
    match live.as_slice() {
        [one] => Ok(*one),
        [] => Err(Failure::Daemon(match silent {
            Some(run) => headless(&run.key.to_string()),
            None => format!("patch `{patch}` has no live run (terminal_ended)"),
        })),
        several => Err(Failure::Usage(format!(
            "patch `{patch}` has several live runs; name one:\n{}",
            several
                .iter()
                .map(|(run, _)| format!("  patchbay attach {patch} {}", run.key))
                .collect::<Vec<_>>()
                .join("\n")
        ))),
    }
}

fn headless(key: &str) -> String {
    format!("run {key} is headless: there is no terminal to type into (headless_terminal)")
}

fn keys(runs: &[&RunView]) -> String {
    if runs.is_empty() {
        return "none".to_string();
    }
    let keys: Vec<String> = runs.iter().map(|run| run.key.to_string()).collect();
    keys.join(", ")
}

/// What a run's terminal does with typing.
enum Takes {
    Input,
    Headless,
    Ended,
}

/// Asks the daemon by typing nothing: only it knows a headless run's terminal
/// from a live one. A write already waiting for the program holds up the
/// answer for good, and only a live terminal has one, so silence is a yes. The
/// connection is the probe's own: that silence would hold up every later call.
fn probe(terminal: TerminalId) -> Result<Takes, Failure> {
    let mut client =
        Client::connect("patchbay-cli").map_err(|error| Failure::Daemon(error.to_string()))?;
    let nothing = Method::TerminalInput(TerminalInput::new(terminal, ""));
    let (tell, answer) = mpsc::channel();
    thread::spawn(move || tell.send(client.call::<serde_json::Value>(nothing)));
    let error = match answer.recv_timeout(PROBE) {
        Ok(Ok(_)) | Err(RecvTimeoutError::Timeout) => return Ok(Takes::Input),
        Ok(Err(error)) => error,
        Err(RecvTimeoutError::Disconnected) => {
            return Err(Failure::Daemon("the daemon hung up".to_string()));
        }
    };
    match error {
        CallError::Rpc(error) => match error.data {
            Some(ErrorData::HeadlessTerminal { .. }) => Ok(Takes::Headless),
            Some(ErrorData::TerminalEnded { .. } | ErrorData::UnknownTerminal { .. }) => {
                Ok(Takes::Ended)
            }
            _ => Err(CallError::Rpc(error).into()),
        },
        error => Err(error.into()),
    }
}
