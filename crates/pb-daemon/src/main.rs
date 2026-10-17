//! patchbayd: RPC server, patch actors and wiring. For now `patchbayd start`
//! and `patchbayd resume` carry one patch in the foreground (D34).

mod answer;
mod answering;
mod carry;
mod foreground;
mod handoff;
mod headless;
mod log;
mod login_env;
mod name;
mod resume;
mod shell;
mod skills;
mod start;
mod stop;
mod workflow_file;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use pb_devices as _;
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
    /// Carries on a patch that stopped: after Ctrl-C, a crash or a reboot.
    Resume(resume::ResumeArgs),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let endings = match stop::listen() {
        Ok(endings) => endings,
        Err(error) => {
            eprintln!("error: couldn't listen for signals: {error}");
            return ExitCode::FAILURE;
        }
    };
    // The foreground carries one patch.
    let ending = stop::Ending::new();
    endings.register(&ending);
    let code = match cli.command {
        Command::Start(args) => start::run(args, &ending),
        Command::Resume(args) => resume::run(args, &ending),
    };
    // No longer carried: a late signal has no run of it to end or resume line to print.
    endings.unregister(&ending);
    code
}
