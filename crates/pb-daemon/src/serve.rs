//! `patchbayd serve`: carries every open patch and answers clients on a socket.

use std::process::ExitCode;

use clap::Args;

/// What `patchbayd serve` takes: nothing yet.
#[derive(Args)]
pub(crate) struct ServeArgs;

/// Runs the daemon until a signal; 0 after a signal, 1 if it couldn't start.
pub(crate) fn run(_args: ServeArgs) -> ExitCode {
    todo!("serve")
}
