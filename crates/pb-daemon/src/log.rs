//! A patch's event log: one JSON event per line in `<data>/patches/<id>/log.jsonl`
//! (D34), appended before anything acts on an event.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use pb_core::{PatchEvent, PatchId};
use thiserror::Error;

/// A patch's event log, one JSON event per line; appended before anything acts on an event.
pub(crate) struct PatchLog {
    path: PathBuf,
}

/// Why a patch's log couldn't be written or read.
#[derive(Debug, Error)]
pub(crate) enum LogError {
    /// The file or its folder couldn't be created, written or read.
    #[error("{}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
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
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|source| io_error(&path, source))?;
        Ok(Self { path })
    }

    /// The log's file.
    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Appends events, each as one line, and flushes them to disk. A torn last
    /// line goes first, so a new line never joins it.
    pub(crate) fn append(&mut self, events: &[PatchEvent]) -> Result<(), LogError> {
        let io = |source| io_error(&self.path, source);
        self.drop_torn_line().map_err(io)?;
        let mut lines = String::new();
        for event in events {
            lines.push_str(&event.to_json().to_string());
            lines.push('\n');
        }
        let mut file = OpenOptions::new()
            .append(true)
            .open(&self.path)
            .map_err(io)?;
        file.write_all(lines.as_bytes()).map_err(io)?;
        file.sync_data().map_err(io)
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

    /// Cuts the file back to its last newline: what a crash mid-write left
    /// after it never happened (D11).
    fn drop_torn_line(&self) -> io::Result<()> {
        let bytes = fs::read(&self.path)?;
        let whole = whole_lines(&bytes);
        if whole == bytes.len() {
            return Ok(());
        }
        let file = OpenOptions::new().write(true).open(&self.path)?;
        file.set_len(whole as u64)?;
        file.sync_data()
    }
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
    fn creating_a_log_twice_fails() {
        let tmp = TempDir::new().unwrap();
        let mut log = PatchLog::create(tmp.path(), PatchId::from_uuid(Uuid::nil())).unwrap();
        log.append(&[event(1)]).unwrap();

        let again = PatchLog::create(tmp.path(), PatchId::from_uuid(Uuid::nil()));

        assert!(matches!(again, Err(LogError::Io { .. })));
        assert_eq!(log.read().unwrap(), vec![event(1)]);
    }
}
