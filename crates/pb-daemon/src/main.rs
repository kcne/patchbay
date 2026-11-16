//! patchbayd: RPC server, patch actors and wiring. For now `patchbayd start`
//! and `patchbayd resume` carry one patch in the foreground (D34).

mod answer;
mod answer_command;
mod answering;
mod carry;
mod foreground;
mod handoff;
mod headless;
mod hooks;
mod log;
mod logging;
mod login_env;
mod name;
mod notify;
mod recording;
mod resume;
mod serve;
mod shell;
mod skills;
mod start;
mod stop;
mod terminal_claude;
mod workflow_file;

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
    /// Opens a patch on a workflow and carries it until it needs you.
    Start(start::StartArgs),
    /// Carries on a patch that stopped: after Ctrl-C, a crash or a reboot.
    Resume(resume::ResumeArgs),
    /// Serves every open patch over a socket until a signal ends it.
    Serve(serve::ServeArgs),
}

fn main() -> ExitCode {
    match Cli::parse().command {
        // The daemon listens for signals its own way: it carries many patches.
        Command::Serve(args) => serve::run(args),
        Command::Start(args) => foreground(|ending| start::run(args, ending)),
        Command::Resume(args) => foreground(|ending| resume::run(args, ending)),
    }
}

/// Carries one patch in the foreground, where a signal ends its live run.
fn foreground(carry: impl FnOnce(&stop::Ending) -> ExitCode) -> ExitCode {
    logging::foreground_logs();
    let endings = match stop::listen() {
        Ok(endings) => endings,
        Err(error) => {
            eprintln!("error: couldn't listen for signals: {error}");
            return ExitCode::FAILURE;
        }
    };
    let ending = stop::Ending::new();
    endings.register(&ending);
    let code = carry(&ending);
    // No longer carried: a late signal has no run of it to end or resume line to print.
    endings.unregister(&ending);
    code
}
