//! A patch's event log: one JSON event per line in `<data>/patches/<id>/log.jsonl`
//! (D34), appended before anything acts on an event.

use std::env;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use pb_core::{PatchEvent, PatchId};
use thiserror::Error;

/// `PATCHBAY_HOME`, else `~/Library/Application Support/Patchbay`.
pub(crate) fn data_dir() -> anyhow::Result<PathBuf> {
    if let Some(home) = env::var_os("PATCHBAY_HOME") {
        return Ok(PathBuf::from(home));
    }
    let home = env::var_os("HOME").context("neither PATCHBAY_HOME nor HOME is set")?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("Patchbay"))
}

/// How long `open_locked` waits on a held lock before it says `Locked`.
const LOCK_GRACE: Duration = Duration::from_secs(2);

/// A patch's event log, one JSON event per line; appended before anything acts on an event.
pub(crate) struct PatchLog {
    path: PathBuf,
    /// Held open for its lock (see `open_locked`); the lock goes with the file.
    _lock: Option<File>,
}

/// Why a patch's log couldn't be written or read.
#[derive(Debug, Error)]
pub(crate) enum LogError {
    /// The file or its folder couldn't be created, written or read.
    #[error("{}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    /// There is no log for the patch.
    #[error("no patch {patch} in {}", .data.display())]
    NoSuchPatch { patch: PatchId, data: PathBuf },
    /// Another process carries the patch.
    #[error("patch {patch} is already being carried by another patchbayd")]
    Locked { patch: PatchId },
    /// A line that isn't the torn last one doesn't hold an event.
    #[error("{}: line {line}: {message}", .path.display())]
    Line {
        path: PathBuf,
        line: usize,
        message: String,
    },
}

impl PatchLog {
    /// Creates `<data>/patches/<id>/log.jsonl`; fails if it exists.
    pub(crate) fn create(data: &Path, patch: PatchId) -> Result<Self, LogError> {
        let dir = data.join("patches").join(patch.to_string());
        fs::create_dir_all(&dir).map_err(|source| io_error(&dir, source))?;
        let path = dir.join("log.jsonl");
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|source| io_error(&path, source))?;
        Self::lock(file, path, patch)
    }

    /// Opens the patch's existing log and holds it for one carrier: a second
    /// `open_locked` fails with `Locked` until this log is dropped or its
    /// process ends, however it ends (D11). Reads and appends go on as usual.
    ///
    /// A lock let go within [`LOCK_GRACE`] is taken: a child this process
    /// forked while another handle on the log was open shares that handle's
    /// lock until it execs, so a log just dropped here can stay locked for a
    /// moment (#278).
    pub(crate) fn open_locked(data: &Path, patch: PatchId) -> Result<Self, LogError> {
        let deadline = Instant::now() + LOCK_GRACE;
        loop {
            let (file, path) = Self::open_file(data, patch)?;
            match Self::lock(file, path, patch) {
                Err(LogError::Locked { .. }) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                locked => return locked,
            }
        }
    }

    /// Opens the patch's existing log to read it, taking no lock: whoever
    /// carries the patch may append meanwhile.
    pub(crate) fn open_unlocked(data: &Path, patch: PatchId) -> Result<Self, LogError> {
        let (_, path) = Self::open_file(data, patch)?;
        Ok(Self { path, _lock: None })
    }

    fn open_file(data: &Path, patch: PatchId) -> Result<(File, PathBuf), LogError> {
        let path = data
            .join("patches")
            .join(patch.to_string())
            .join("log.jsonl");
        match OpenOptions::new().read(true).open(&path) {
            Ok(file) => Ok((file, path)),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Err(LogError::NoSuchPatch {
                patch,
                data: data.to_path_buf(),
            }),
            Err(source) => Err(io_error(&path, source)),
        }
    }

    /// Takes the exclusive lock on the open log file.
    fn lock(file: File, path: PathBuf, patch: PatchId) -> Result<Self, LogError> {
        match file.try_lock() {
            Ok(()) => Ok(Self {
                path,
                _lock: Some(file),
            }),
            Err(TryLockError::WouldBlock) => Err(LogError::Locked { patch }),
            Err(TryLockError::Error(source)) => Err(io_error(&path, source)),
        }
    }

    /// The log's file.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Appends events, each as one line, and flushes them to disk. A torn last
    /// line goes first, so a new line never joins it.
    pub(crate) fn append(&mut self, events: &[PatchEvent]) -> Result<(), LogError> {
        let mut lines = String::new();
        for event in events {
            lines.push_str(&event.to_json().to_string());
            lines.push('\n');
        }
        append_lines(&self.path, &lines).map_err(|source| io_error(&self.path, source))
    }

    /// Every event; a torn last line is dropped, any other bad line is an error naming it.
    pub(crate) fn read(&self) -> Result<Vec<PatchEvent>, LogError> {
        let bytes = fs::read(&self.path).map_err(|source| io_error(&self.path, source))?;
        bytes[..whole_lines(&bytes)]
            .split_inclusive(|&b| b == b'\n')
            .enumerate()
            .map(|(index, line)| {
                event(line).map_err(|message| LogError::Line {
                    path: self.path.clone(),
                    line: index + 1,
                    message,
                })
            })
            .collect()
    }
}

/// Appends whole lines to the log at `path`, which is made when missing, and
/// flushes them to disk. A torn last line goes first, so a new line never joins
/// it.
pub(crate) fn append_lines(path: &Path, lines: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)?;
    drop_torn_line(path)?;
    file.write_all(lines.as_bytes())?;
    file.sync_data()
}

/// The whole lines of the log at `path`; none if there is no log.
pub(crate) fn read_lines(path: &Path) -> io::Result<Vec<u8>> {
    match fs::read(path) {
        Ok(mut bytes) => {
            bytes.truncate(whole_lines(&bytes));
            Ok(bytes)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// Cuts the file back to its last newline: what a crash mid-write left after it
/// never happened (D11).
fn drop_torn_line(path: &Path) -> io::Result<()> {
    let bytes = fs::read(path)?;
    let whole = whole_lines(&bytes);
    if whole == bytes.len() {
        return Ok(());
    }
    let file = OpenOptions::new().write(true).open(path)?;
    file.set_len(whole as u64)?;
    file.sync_data()
}

/// How many bytes the whole lines take, up to and with the last newline. A
/// torn last line is the daemon dying mid-write; its event was never acted on.
fn whole_lines(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |last| last + 1)
}

/// Reads one line as an event.
fn event(line: &[u8]) -> Result<PatchEvent, String> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let json = serde_json::from_slice(line).map_err(|error| error.to_string())?;
    PatchEvent::from_json(json).map_err(|error| error.to_string())
}

fn io_error(path: &Path, source: io::Error) -> LogError {
    LogError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use jiff::Timestamp;
    use pb_core::Branch;
    use tempfile::TempDir;
    use uuid::Uuid;

    use super::*;

    fn event(n: i64) -> PatchEvent {
        PatchEvent::WorkdirReady {
            path: PathBuf::from(format!("/wt/{n}")),
            branch: Branch::new("pb/x"),
            base: None,
            at: Timestamp::from_second(n).unwrap(),
        }
    }

    fn line(event: &PatchEvent) -> String {
        format!("{}\n", event.to_json())
    }

    fn log_holding(text: &str) -> (TempDir, PatchLog) {
        let tmp = TempDir::new().unwrap();
        let log = PatchLog::create(tmp.path(), PatchId::from_uuid(Uuid::nil())).unwrap();
        fs::write(log.path(), text).unwrap();
        (tmp, log)
    }

    #[test]
    fn torn_last_log_line_is_dropped() {
        let torn = line(&event(3));
        let text = format!("{}{}{}", line(&event(1)), line(&event(2)), &torn[..20]);
        let (_tmp, log) = log_holding(&text);

        let events = log.read().unwrap();

        assert_eq!(events, vec![event(1), event(2)]);
    }

    #[test]
    fn malformed_log_line_is_an_error() {
        let torn = line(&event(2));
        let not_an_event = format!("{}not json\n{}", line(&event(1)), line(&event(3)));
        let torn_in_middle = format!("{}{}\n{}", line(&event(1)), &torn[..20], line(&event(3)));

        for text in [not_an_event, torn_in_middle] {
            let (_tmp, log) = log_holding(&text);

            let err = log.read().unwrap_err();

            assert!(matches!(err, LogError::Line { line: 2, .. }), "{err:?}");
            assert!(err.to_string().contains("line 2"), "{err}");
        }
    }

    // qa (#127): the torn-line rule at its edges.

    #[test]
    fn empty_log_reads_as_no_events() {
        let (_tmp, log) = log_holding("");

        assert_eq!(log.read().unwrap(), vec![]);
    }

    #[test]
    fn log_of_only_a_torn_line_reads_as_no_events() {
        let torn = line(&event(1));
        let (_tmp, log) = log_holding(&torn[..20]);

        assert_eq!(log.read().unwrap(), vec![]);
    }

    #[test]
    fn append_after_a_torn_line_drops_it() {
        let torn = line(&event(2));
        let (_tmp, mut log) = log_holding(&format!("{}{}", line(&event(1)), &torn[..20]));

        log.append(&[event(3), event(4)]).unwrap();

        assert_eq!(log.read().unwrap(), vec![event(1), event(3), event(4)]);
        let text = fs::read_to_string(log.path()).unwrap();
        assert_eq!(
            text,
            format!("{}{}{}", line(&event(1)), line(&event(3)), line(&event(4)))
        );
    }

    #[test]
    fn appended_events_read_back_in_order() {
        let tmp = TempDir::new().unwrap();
        let mut log = PatchLog::create(tmp.path(), PatchId::from_uuid(Uuid::nil())).unwrap();

        log.append(&[event(1)]).unwrap();
        log.append(&[]).unwrap();
        log.append(&[event(2), event(3)]).unwrap();

        assert_eq!(log.read().unwrap(), vec![event(1), event(2), event(3)]);
    }

    #[test]
    fn a_log_held_by_one_carrier_refuses_a_second() {
        let tmp = TempDir::new().unwrap();
        let patch = PatchId::from_uuid(Uuid::nil());
        let held = PatchLog::create(tmp.path(), patch).unwrap();

        let second = PatchLog::open_locked(tmp.path(), patch);

        assert!(matches!(second, Err(LogError::Locked { .. })));
        drop(held);
        assert!(PatchLog::open_locked(tmp.path(), patch).is_ok());
    }

    #[test]
    fn a_lock_let_go_moments_later_is_taken() {
        // A child forked while the log was open holds the lock until it
        // execs (#278); the carrier that comes next waits that moment out.
        let tmp = TempDir::new().unwrap();
        let patch = PatchId::from_uuid(Uuid::nil());
        let held = PatchLog::create(tmp.path(), patch).unwrap();
        let letting_go = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(held);
        });

        let next = PatchLog::open_locked(tmp.path(), patch);

        letting_go.join().unwrap();
        assert!(next.is_ok(), "{:?}", next.err());
    }

    #[test]
    fn opening_a_missing_log_says_there_is_no_such_patch() {
        let tmp = TempDir::new().unwrap();

        let opened = PatchLog::open_locked(tmp.path(), PatchId::from_uuid(Uuid::nil()));

        assert!(matches!(opened, Err(LogError::NoSuchPatch { .. })));
    }

    #[test]
    fn creating_a_log_twice_fails() {
        let tmp = TempDir::new().unwrap();
        let mut log = PatchLog::create(tmp.path(), PatchId::from_uuid(Uuid::nil())).unwrap();
        log.append(&[event(1)]).unwrap();

        let again = PatchLog::create(tmp.path(), PatchId::from_uuid(Uuid::nil()));

        assert!(matches!(again, Err(LogError::Io { .. })));
        assert_eq!(log.read().unwrap(), vec![event(1)]);
    }
}
