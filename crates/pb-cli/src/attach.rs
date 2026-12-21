//! `patchbay attach`: picks the run whose terminal to open, and says how the
//! attachment ended.

use pb_client::{CallError, Client};
use pb_proto::{ErrorData, Method, PatchList, PatchView, RunView, TerminalId, TerminalInput};
use pb_tui::Left;

use crate::{Failure, naming};

/// Attaches to `patch`'s run `word`, else its only live interactive run.
pub(crate) fn run(client: &mut Client, patch: &str, word: Option<&str>) -> Result<(), Failure> {
    let list: PatchList = client.call(Method::PatchList)?;
    let id = naming::patch(&list.patches, patch)?.id;
    let view: PatchView = client.call(Method::PatchGet { patch: id })?;
    let runs: Vec<&RunView> = view.steps.iter().flat_map(|step| &step.runs).collect();
    let (run, terminal) = match word {
        Some(word) => named(client, patch, &runs, word)?,
        None => only_live(client, patch, &runs)?,
    };
    let key = run.key.to_string();
    let left = pb_tui::attach(client, terminal)
        .map_err(|error| Failure::Daemon(format!("run {key}: {error}")))?;
    match left {
        Left::Ended(how) => eprintln!("patchbay attach: run {key} ended: {how}"),
        _ => eprintln!("patchbay attach: detached; run {key} goes on"),
    }
    Ok(())
}

/// The run `word` names, if its terminal takes input.
fn named<'a>(
    client: &mut Client,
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
        return Err(Failure::Daemon(format!(
            "run {word} has no terminal yet (terminal_ended)"
        )));
    };
    match probe(client, terminal)? {
        Takes::Input => Ok((run, terminal)),
        Takes::Headless => Err(Failure::Daemon(headless(word))),
        Takes::Ended => Err(Failure::Daemon(format!(
            "run {word}'s terminal has ended (terminal_ended)"
        ))),
    }
}

/// The patch's one run whose terminal takes input.
fn only_live<'a>(
    client: &mut Client,
    patch: &str,
    runs: &[&'a RunView],
) -> Result<(&'a RunView, TerminalId), Failure> {
    let mut live = Vec::new();
    let mut silent = None;
    for &run in runs {
        let Some(terminal) = run.terminal else {
            continue;
        };
        match probe(client, terminal)? {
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
/// from a live one.
fn probe(client: &mut Client, terminal: TerminalId) -> Result<Takes, CallError> {
    let nothing = Method::TerminalInput(TerminalInput::new(terminal, ""));
    match client.call::<serde_json::Value>(nothing) {
        Ok(_) => Ok(Takes::Input),
        Err(CallError::Rpc(error)) => match error.data {
            Some(ErrorData::HeadlessTerminal { .. }) => Ok(Takes::Headless),
            Some(ErrorData::TerminalEnded { .. } | ErrorData::UnknownTerminal { .. }) => {
                Ok(Takes::Ended)
            }
            _ => Err(CallError::Rpc(error)),
        },
        Err(error) => Err(error),
    }
}
