//! patchbay: hook and statusline shims, recording export, init, status, attach, report.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use pb_harness::report_file::{self, Report, ReportError};
use pb_proto as _;

/// Patchbay from the terminal.
#[derive(Parser)]
#[command(name = "patchbay", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Report this run's outcome; works only inside a run Patchbay started.
    Report {
        /// One of the step's outcomes, or `fail` when the work couldn't be done.
        #[arg(long)]
        outcome: String,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Report { outcome } => report(&outcome),
    }
}

/// Exit code for a usage error, as clap's own: missing or malformed
/// environment, or an outcome that isn't one.
const USAGE: u8 = 2;

/// Records the outcome next to the run's handoff, where the daemon reads it
/// when the turn ends. Never talks to the daemon.
fn report(outcome: &str) -> ExitCode {
    let (run, handoff, allowed) = match run_env() {
        Ok(env) => env,
        Err(message) => return fail(USAGE, &message),
    };
    let report = match Report::parse(&run, outcome, &allowed) {
        Ok(report) => report,
        Err(ReportError::MalformedRun(error)) => {
            return fail(USAGE, &format!("PATCHBAY_RUN: {error}"));
        }
        // An agent that typed a non-name still needs the list to pick from.
        Err(error @ ReportError::MalformedOutcome(_)) => {
            let hint = report_file::what_to_report(&allowed);
            return fail(USAGE, &format!("{error}; {hint}"));
        }
        Err(error) => return fail(USAGE, &error.to_string()),
    };
    if let Err(error) = report_file::write(&handoff, &report) {
        return fail(1, &error.to_string());
    }
    println!("reported {} for {}", report.outcome(), report.run());
    ExitCode::SUCCESS
}

/// `PATCHBAY_RUN`, `PATCHBAY_HANDOFF` and `PATCHBAY_OUTCOMES` (comma-separated),
/// which Patchbay sets for every run it starts.
fn run_env() -> Result<(String, PathBuf, Vec<report_file::Outcome>), String> {
    let missing = |name: &str| {
        format!("{name} is not set: `patchbay report` works only inside a run Patchbay started")
    };
    let run = env::var("PATCHBAY_RUN").map_err(|error| match error {
        env::VarError::NotPresent => missing("PATCHBAY_RUN"),
        env::VarError::NotUnicode(_) => "PATCHBAY_RUN is not a run key".to_string(),
    })?;
    // An empty path would put the report in the current folder, away from any handoff.
    let handoff = env::var_os("PATCHBAY_HANDOFF")
        .filter(|handoff| !handoff.is_empty())
        .ok_or_else(|| missing("PATCHBAY_HANDOFF"))?;
    let outcomes = env::var("PATCHBAY_OUTCOMES").map_err(|error| match error {
        env::VarError::NotPresent => missing("PATCHBAY_OUTCOMES"),
        env::VarError::NotUnicode(_) => "PATCHBAY_OUTCOMES is not a list of outcomes".to_string(),
    })?;
    Ok((
        run,
        PathBuf::from(handoff),
        report_file::parse_outcomes(&outcomes)
            .map_err(|error| format!("PATCHBAY_OUTCOMES: {error}"))?,
    ))
}

fn fail(code: u8, message: &str) -> ExitCode {
    eprintln!("patchbay report: {message}");
    ExitCode::from(code)
}
