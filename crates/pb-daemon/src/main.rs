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
mod serve;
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
    /// Serves every open patch over a socket until a signal ends it.
    Serve(serve::ServeArgs),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // The daemon listens for signals its own way: it carries many patches.
    let command = match cli.command {
        Command::Serve(args) => return serve::run(args),
        command => command,
    };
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
    let code = match command {
        Command::Start(args) => start::run(args, &ending),
        Command::Resume(args) => resume::run(args, &ending),
        Command::Serve(_) => ExitCode::FAILURE,
    };
    // No longer carried: a late signal has no run of it to end or resume line to print.
    endings.unregister(&ending);
    code
}
