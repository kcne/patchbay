//! `mock-anthropic --script <file> [--port 0]`: serves one script on
//! 127.0.0.1 until SIGINT or SIGTERM. Its address is the first line of stdout;
//! refusals and the turns served go to stderr, and a refusal or a turn left
//! unserved makes the exit code non-zero.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::thread;

use anyhow::{Context, bail};
use mock_anthropic::{Script, serve};
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const USAGE: &str = "usage: mock-anthropic --script <file> [--port <port>]";

fn main() -> anyhow::Result<ExitCode> {
    let (script, port) = arguments()?;
    let script = Script::load(&script)?;
    let turns = script.turns.len();
    // Listened for before the address is told, so a signal is never missed.
    let mut signals = Signals::new([SIGINT, SIGTERM]).context("couldn't listen for signals")?;
    let (stop, stopped) = oneshot::channel::<()>();
    thread::spawn(move || {
        let _ = signals.forever().next();
        let _ = stop.send(());
    });

    let runtime = tokio::runtime::Runtime::new()?;
    let report = runtime.block_on(async {
        let listener = TcpListener::bind(("127.0.0.1", port)).await?;
        let mut stdout = std::io::stdout();
        writeln!(stdout, "http://{}", listener.local_addr()?)?;
        stdout.flush()?;
        let report = serve(listener, script, async {
            let _ = stopped.await;
        })
        .await;
        anyhow::Ok(report)
    })?;

    let served = report.served;
    eprintln!("mock-anthropic: served {served} of {turns} turns");
    // A client that stopped early is a run cut short, not a pass.
    Ok(if report.refused.is_empty() && served == turns {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn arguments() -> anyhow::Result<(PathBuf, u16)> {
    let mut args = std::env::args_os().skip(1);
    let (mut script, mut port) = (None, 0);
    while let Some(flag) = args.next() {
        let value = args.next().context(USAGE)?;
        match flag.to_str() {
            Some("--script") => script = Some(PathBuf::from(value)),
            Some("--port") => port = value.to_str().context(USAGE)?.parse().context(USAGE)?,
            _ => bail!(USAGE),
        }
    }
    Ok((script.context(USAGE)?, port))
}
