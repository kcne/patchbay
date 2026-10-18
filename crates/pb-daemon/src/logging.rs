//! What patchbayd says about itself, through `tracing`. The daemon writes
//! JSON lines to its log file, spans `patch{id}` > `run{key}` in each; a
//! daemon that still has a terminal and the foreground `start` and `resume`
//! also print plain `warning: …` / `error: …` lines on stderr.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::Context;
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{Layer, fmt as layer};

/// Where the daemon logs: `$PATCHBAY_HOME/patchbayd.log`, else
/// `~/Library/Logs/Patchbay/patchbayd.log`.
pub(crate) fn log_file() -> anyhow::Result<PathBuf> {
    if let Some(home) = std::env::var_os("PATCHBAY_HOME") {
        return Ok(PathBuf::from(home).join("patchbayd.log"));
    }
    let home = std::env::var_os("HOME").context("neither PATCHBAY_HOME nor HOME is set")?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Logs")
        .join("Patchbay")
        .join("patchbayd.log"))
}

/// Installs the daemon's subscriber: JSON to the log file, plus plain lines
/// to stderr unless the daemon is detached from its terminal.
pub(crate) fn serve_logs(detached: bool) -> anyhow::Result<()> {
    let path = log_file()?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("couldn't make {}", dir.display()))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("couldn't open {}", path.display()))?;
    let json = layer::layer()
        .json()
        .with_span_list(true)
        .with_current_span(false)
        .with_writer(Mutex::new(file));
    let stderr = (!detached).then(plain_stderr);
    tracing_subscriber::registry()
        .with(json)
        .with(stderr)
        .try_init()
        .context("couldn't install the log")
}

/// Installs start/resume's subscriber: stderr only, `warning: …` / `error: …`.
pub(crate) fn foreground_logs() {
    // Already installed (a test in this process): keep it.
    let _ = tracing_subscriber::registry()
        .with(plain_stderr())
        .try_init();
}

fn plain_stderr<S>() -> impl Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    layer::layer()
        .event_format(Plain)
        .with_writer(std::io::stderr)
}

/// An event as one line: `error: text`, `warning: text`, else the text alone.
struct Plain;

impl<S, N> FormatEvent<S, N> for Plain
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        match *event.metadata().level() {
            Level::ERROR => write!(writer, "error: ")?,
            Level::WARN => write!(writer, "warning: ")?,
            _ => {}
        }
        ctx.field_format().format_fields(writer.by_ref(), event)?;
        writeln!(writer)
    }
}
