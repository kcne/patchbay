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
    let (run, handoff) = match run_env() {
        Ok(env) => env,
        Err(message) => return fail(USAGE, &message),
    };
    let report = match Report::parse(&run, outcome, &[]) {
        Ok(report) => report,
        Err(ReportError::MalformedRun(error)) => {
            return fail(USAGE, &format!("PATCHBAY_RUN: {error}"));
        }
        Err(error) => return fail(USAGE, &error.to_string()),
    };
    if let Err(error) = report_file::write(&handoff, &report) {
        return fail(1, &error.to_string());
    }
    println!("reported {} for {}", report.outcome(), report.run());
    ExitCode::SUCCESS
}

/// `PATCHBAY_RUN` and `PATCHBAY_HANDOFF`, which Patchbay sets for every run it starts.
fn run_env() -> Result<(String, PathBuf), String> {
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
    Ok((run, PathBuf::from(handoff)))
}

fn fail(code: u8, message: &str) -> ExitCode {
    eprintln!("patchbay report: {message}");
    ExitCode::from(code)
}
