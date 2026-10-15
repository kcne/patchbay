//! patchbayd: RPC server, patch actors and wiring. For now `patchbayd start`
//! carries one patch in the foreground (D34).

mod answer;
mod answering;
mod carry;
mod foreground;
mod handoff;
mod log;
mod name;
mod shell;
mod start;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use pb_devices as _;
use pb_harness as _;
use pb_proto as _;
use pb_pty as _;
use pb_store as _;

#[derive(Parser)]
#[command(name = "patchbayd", about = "Patchbay's daemon")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Opens a patch on a workflow and carries it until it needs you.
    Start(start::StartArgs),
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Start(args) => start::run(args),
    }
}
