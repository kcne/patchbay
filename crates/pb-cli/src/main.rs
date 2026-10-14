//! patchbay: hook and statusline shims, recording export, init, status, attach, report.

use std::process::ExitCode;

use clap::{Parser, Subcommand};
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

fn report(outcome: &str) -> ExitCode {
    let _ = outcome;
    todo!()
}
