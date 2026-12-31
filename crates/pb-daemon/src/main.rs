//! patchbayd: RPC server, patch actors and wiring. `patchbayd serve` carries
//! every open patch; `patchbay` starts and answers them over its socket (D52).

mod answer_command;
mod awake;
mod carry;
mod handoff;
mod headless;
mod hooks;
mod log;
mod logging;
mod login_env;
mod name;
mod notify;
mod recording;
mod serve;
mod shell;
mod skills;
mod start_checks;
mod stop;
mod terminal_claude;
mod workflow_file;
mod world;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use pb_devices as _;
use pb_proto as _;
use pb_pty as _;
use pb_store as _;

#[derive(Parser)]
#[command(name = "patchbayd", about = "Patchbay's daemon", version = pb_proto::build())]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serves every open patch over a socket until a signal ends it.
    Serve(serve::ServeArgs),
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Serve(args) => serve::run(args),
    }
}
