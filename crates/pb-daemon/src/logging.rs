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
        .context("couldn't install the log")?;
    log_panics();
    Ok(())
}

/// Panics go through the log too: a detached daemon's stderr is /dev/null,
/// and the stderr layer prints them in the foreground.
fn log_panics() {
    std::panic::set_hook(Box::new(|panic| tracing::error!("{panic}")));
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

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Arc;

    use super::*;

    /// Lines written through it, for the test to read.
    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Written {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .expect("not poisoned")
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_panic_is_logged() {
        let written = Written::default();
        let subscriber = tracing_subscriber::registry().with(layer::layer().json().with_writer({
            let written = written.clone();
            move || written.clone()
        }));

        tracing::subscriber::with_default(subscriber, || {
            log_panics();
            let _ = std::panic::catch_unwind(|| panic!("the set-up broke"));
        });

        let text =
            String::from_utf8(written.0.lock().expect("not poisoned").clone()).expect("utf-8");
        assert!(text.contains("the set-up broke"), "{text}");
        assert!(text.contains("\"ERROR\""), "{text}");
    }
}
