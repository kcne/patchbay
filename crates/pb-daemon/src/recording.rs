//! Recordings: what a terminal shows, kept as frames in
//! `<data>/recordings/<terminal>.pbrec` (one `RecordingLine` of JSON per
//! line) and pushed to whoever follows it. A run's recording ends with a
//! `done` frame; a client that asks for a terminal gets the frames it missed
//! from the file, then the live ones.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine;
use jiff::Timestamp;
use pb_core::TerminalId;
use pb_proto::{Frame, FrameKind, RecordingLine, RunDoneSummary, RunEnded};
use tokio::sync::mpsc;
use tracing::warn;

/// The version of a recording's lines (D25).
const LINE_VERSION: u32 = 1;

/// How many live frames a follower may have waiting before it is dropped.
const FOLLOWER_BUFFER: usize = 256;

/// Why a terminal's frames can't be given.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RecordingError {
    /// No recording by that name: the terminal never started here.
    #[error("unknown terminal {0}")]
    Unknown(TerminalId),
    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// A line that isn't the torn last one doesn't hold a frame.
    #[error("{}: line {line}: {message}", .path.display())]
    Line {
        path: PathBuf,
        line: usize,
        message: String,
    },
}

/// Every recording being written, and where the finished ones are.
#[derive(Clone)]
pub(crate) struct Recordings {
    dir: PathBuf,
    open: Arc<Mutex<HashMap<TerminalId, Open>>>,
}

/// One recording being written.
struct Open {
    file: File,
    /// The file's length after its last whole line.
    len: u64,
    /// A line failed partway and couldn't be cut back: nothing more is
    /// written after it, so it stays the torn last line a read drops.
    torn: bool,
    began: Timestamp,
    last_seq: u64,
    followers: Vec<Follower>,
}

struct Follower {
    frames: mpsc::Sender<Frame>,
    overflowed: Arc<AtomicBool>,
}

/// The live frames of a terminal after what [`Recordings::follow`] replayed.
pub(crate) struct Following {
    pub(crate) frames: mpsc::Receiver<Frame>,
    overflowed: Arc<AtomicBool>,
}

impl Following {
    /// Whether the recording dropped this follower for falling behind, rather
    /// than ending.
    pub(crate) fn overflowed(&self) -> bool {
        self.overflowed.load(Ordering::SeqCst)
    }
}

/// What a client gets of a terminal: the frames it missed, then the live ones
/// while the run goes on.
pub(crate) struct Followed {
    pub(crate) missed: Vec<Frame>,
    pub(crate) live: Option<Following>,
}

impl Recordings {
    pub(crate) fn new(data: &Path) -> Self {
        Self {
            dir: data.join("recordings"),
            open: Arc::default(),
        }
    }

    fn path(&self, terminal: TerminalId) -> PathBuf {
        self.dir.join(format!("{terminal}.pbrec"))
    }

    /// Deletes `terminal`'s recording, if it has one: its patch is forgotten.
    pub(crate) fn remove(&self, terminal: TerminalId) {
        self.lock().remove(&terminal);
        let _ = fs::remove_file(self.path(terminal));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<TerminalId, Open>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Creates `terminal`'s recording, which began at `now`. A recording that
    /// can't be made is warned of; the run goes on without one.
    pub(crate) fn begin(&self, terminal: TerminalId, now: Timestamp) -> Recording {
        let path = self.path(terminal);
        let made = fs::create_dir_all(&self.dir)
            .and_then(|()| OpenOptions::new().append(true).create_new(true).open(&path));
        match made {
            Ok(file) => {
                let open = Open {
                    file,
                    len: 0,
                    torn: false,
                    began: now,
                    last_seq: 0,
                    followers: Vec::new(),
                };
                self.lock().insert(terminal, open);
            }
            Err(error) => warn!("couldn't make {}: {error}", path.display()),
        }
        Recording {
            recordings: self.clone(),
            terminal,
            goes_on: false,
        }
    }

    /// The recording of `terminal`, already begun, for one turn of it: its
    /// done frame goes in and the recording goes on until the terminal exits.
    pub(crate) fn turn(&self, terminal: TerminalId) -> Recording {
        Recording {
            recordings: self.clone(),
            terminal,
            goes_on: true,
        }
    }

    /// The frames of `terminal` after `since`, and the live ones if its run
    /// goes on. The follower joins first, so no frame is twice or missing;
    /// the file is read after, without holding up the runs' writes.
    pub(crate) fn follow(
        &self,
        terminal: TerminalId,
        since: u64,
    ) -> Result<Followed, RecordingError> {
        let (live, upto) = self.join(terminal);
        let missed = self.replay(terminal, since, upto)?;
        Ok(Followed { missed, live })
    }

    /// Follows `terminal`'s live frames if its run goes on, with the last
    /// frame written before: frames up to it are whole in the file.
    fn join(&self, terminal: TerminalId) -> (Option<Following>, Option<u64>) {
        let mut open = self.lock();
        let Some(recording) = open.get_mut(&terminal) else {
            return (None, None);
        };
        let (frames, receiver) = mpsc::channel(FOLLOWER_BUFFER);
        let overflowed = Arc::new(AtomicBool::new(false));
        recording.followers.push(Follower {
            frames,
            overflowed: overflowed.clone(),
        });
        let live = Following {
            frames: receiver,
            overflowed,
        };
        (Some(live), Some(recording.last_seq))
    }

    /// The frames of `terminal`'s file after `since` and up to `upto`, if given.
    fn replay(
        &self,
        terminal: TerminalId,
        since: u64,
        upto: Option<u64>,
    ) -> Result<Vec<Frame>, RecordingError> {
        let path = self.path(terminal);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(RecordingError::Unknown(terminal));
            }
            Err(source) => return Err(RecordingError::Io { path, source }),
        };
        let mut frames = read_frames(&path, &bytes)?;
        frames.retain(|frame| frame.seq > since && upto.is_none_or(|upto| frame.seq <= upto));
        Ok(frames)
    }
}

/// A terminal's recording, as its run writes it. Every write that fails is
/// warned of and dropped: a run never stops for its recording.
#[derive(Clone)]
pub(crate) struct Recording {
    recordings: Recordings,
    terminal: TerminalId,
    /// Its done frame ends a turn, not the terminal.
    goes_on: bool,
}

impl Recording {
    /// Output the terminal showed, as it showed it.
    pub(crate) fn output(&self, now: Timestamp, text: &[u8]) {
        self.append(now, text, None);
    }

    /// A warning about the run, also in the daemon's log.
    pub(crate) fn warning(&self, now: Timestamp, text: &str) {
        self.append(
            now,
            format!("warning: {text}\n").as_bytes(),
            Some(FrameKind::Warning),
        );
    }

    /// The run's end: the recording's last frame, after which it is closed,
    /// unless the run was a turn of a terminal that goes on.
    pub(crate) fn done(&self, now: Timestamp, summary: RunDoneSummary) {
        let text = format!("── {}\n", done_text(&summary));
        self.append(now, text.as_bytes(), Some(FrameKind::Done(summary)));
        if !self.goes_on {
            self.recordings.lock().remove(&self.terminal);
        }
    }

    /// A patch terminal's end: the recording's last frame, after which it is
    /// closed.
    pub(crate) fn exited(&self, now: Timestamp, code: Option<i32>, signal: Option<i32>) {
        let text = match (code, signal) {
            (Some(code), _) => format!("── exit {code}\n"),
            (None, Some(signal)) => format!("── signal {signal}\n"),
            (None, None) => "── ended\n".to_string(),
        };
        self.append(now, text.as_bytes(), Some(FrameKind::Exit { code, signal }));
        self.recordings.lock().remove(&self.terminal);
    }

    fn append(&self, now: Timestamp, text: &[u8], kind: Option<FrameKind>) {
        let mut open = self.recordings.lock();
        let Some(recording) = open.get_mut(&self.terminal) else {
            return;
        };
        recording.last_seq += 1;
        let millis = now.as_millisecond() - recording.began.as_millisecond();
        let frame = Frame {
            seq: recording.last_seq,
            t: u64::try_from(millis).unwrap_or_default(),
            bytes_b64: base64::engine::general_purpose::STANDARD.encode(text),
            kind,
            live: false,
        };
        let line = RecordingLine {
            v: LINE_VERSION,
            frame: frame.clone(),
        };
        if !recording.torn {
            let written = serde_json::to_string(&line).map_err(std::io::Error::other);
            let written = written.and_then(|json| {
                let line = format!("{json}\n");
                append_line(&mut recording.file, &mut recording.len, line.as_bytes()).map_err(
                    |(error, torn)| {
                        recording.torn = torn;
                        error
                    },
                )
            });
            if let Err(error) = written {
                warn!(
                    "couldn't write {}: {error}",
                    self.recordings.path(self.terminal).display()
                );
            }
        }
        recording
            .followers
            .retain(|follower| match follower.frames.try_send(frame.clone()) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    follower.overflowed.store(true, Ordering::SeqCst);
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            });
    }
}

/// Where a recording's lines are written.
trait LineFile: Write {
    fn set_len(&mut self, len: u64) -> std::io::Result<()>;
}

impl LineFile for File {
    fn set_len(&mut self, len: u64) -> std::io::Result<()> {
        File::set_len(self, len)
    }
}

/// Appends `line` to `file`, which is `len` long, whole or not at all: a
/// crash leaves at most a torn last line, and a write that fails partway (a
/// full disk) is cut back so later lines still read. The error says whether
/// the cut failed too, leaving a torn line at the end.
fn append_line(
    file: &mut impl LineFile,
    len: &mut u64,
    line: &[u8],
) -> Result<(), (std::io::Error, bool)> {
    match file.write_all(line) {
        Ok(()) => {
            *len += line.len() as u64;
            Ok(())
        }
        Err(error) => match file.set_len(*len) {
            Ok(()) => Err((error, false)),
            Err(_) => Err((error, true)),
        },
    }
}

/// The frames in a recording's `bytes`; a torn last line is dropped, any
/// other line that isn't a frame is an error naming it.
fn read_frames(path: &Path, bytes: &[u8]) -> Result<Vec<Frame>, RecordingError> {
    let whole = bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |last| last + 1);
    bytes[..whole]
        .split_inclusive(|&b| b == b'\n')
        .enumerate()
        .map(|(index, line)| {
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            serde_json::from_slice::<RecordingLine>(line)
                .map(|line| line.frame)
                .map_err(|error| RecordingError::Line {
                    path: path.to_path_buf(),
                    line: index + 1,
                    message: error.to_string(),
                })
        })
        .collect()
}

/// What a done frame shows: `done · $0.84 · 6m12s · 41 turns`, or how the
/// process ended when Claude didn't say.
pub(crate) fn done_text(summary: &RunDoneSummary) -> String {
    if summary.ended == Some(RunEnded::NotStarted) {
        return "didn't start".to_string();
    }
    let mut parts = vec![match (summary.ended, summary.exit, summary.signal) {
        (Some(RunEnded::Paused), ..) => "paused".to_string(),
        (Some(RunEnded::Closed), ..) => "closed".to_string(),
        (Some(RunEnded::Error), ..) => "error".to_string(),
        (_, Some(code), _) if code != 0 => format!("exit {code}"),
        (_, _, Some(signal)) => format!("signal {signal}"),
        _ => "done".to_string(),
    }];
    if let Some(cost) = summary.cost_usd {
        parts.push(format!("${cost:.2}"));
    }
    parts.push(duration_text(summary.duration_ms));
    if let Some(turns) = summary.turns {
        parts.push(format!("{turns} turn{}", if turns == 1 { "" } else { "s" }));
    }
    parts.join(" · ")
}

fn duration_text(millis: u64) -> String {
    let seconds = millis / 1000;
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m{s:02}s"),
        (h, m, _) => format!("{h}h{m:02}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(seq: u64) -> String {
        let frame = Frame {
            seq,
            t: 0,
            bytes_b64: String::new(),
            kind: None,
            live: false,
        };
        format!(
            "{}\n",
            serde_json::to_string(&RecordingLine { v: 1, frame }).unwrap()
        )
    }

    #[test]
    fn a_torn_last_frame_is_dropped_on_read() {
        let torn = format!("{}{}{{\"v\":1,\"seq\":3", line(1), line(2));

        let frames = read_frames(Path::new("a.pbrec"), torn.as_bytes()).unwrap();

        let seqs: Vec<u64> = frames.iter().map(|frame| frame.seq).collect();
        assert_eq!(seqs, [1, 2]);
    }

    #[test]
    fn a_malformed_line_before_the_last_is_an_error_naming_file_and_line() {
        let bad = format!("{}not json\n{}", line(1), line(3));

        let error = read_frames(Path::new("a.pbrec"), bad.as_bytes()).unwrap_err();

        let text = error.to_string();
        assert!(text.starts_with("a.pbrec: line 2: "), "{text}");
    }

    #[test]
    fn a_blank_line_before_the_last_is_an_error_naming_it() {
        let blank = format!("{}\n{}", line(1), line(2));

        let error = read_frames(Path::new("a.pbrec"), blank.as_bytes()).unwrap_err();

        let text = error.to_string();
        assert!(text.starts_with("a.pbrec: line 2: "), "{text}");
    }

    #[test]
    fn a_malformed_line_after_a_blank_one_is_named_by_its_own_number() {
        let bad = format!("{}\n{}not json\n{}", line(1), line(2), line(3));

        let error = read_frames(Path::new("a.pbrec"), bad.as_bytes()).unwrap_err();

        let text = error.to_string();
        assert!(text.starts_with("a.pbrec: line 2: "), "{text}");
    }

    /// A file that takes `room` more bytes, then fails, as a full disk does.
    struct Full {
        bytes: Vec<u8>,
        room: usize,
    }

    impl Write for Full {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.room == 0 {
                return Err(std::io::Error::other("no space left"));
            }
            let taken = buf.len().min(self.room);
            self.bytes.extend_from_slice(&buf[..taken]);
            self.room -= taken;
            Ok(taken)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl LineFile for Full {
        fn set_len(&mut self, len: u64) -> std::io::Result<()> {
            self.bytes.truncate(usize::try_from(len).unwrap());
            Ok(())
        }
    }

    #[test]
    fn a_line_that_fails_partway_is_cut_back_so_later_lines_read() {
        let (one, two, three) = (line(1), line(2), line(3));
        let mut file = Full {
            bytes: Vec::new(),
            room: one.len() + 5,
        };
        let mut len = 0;

        append_line(&mut file, &mut len, one.as_bytes()).unwrap();
        let failed = append_line(&mut file, &mut len, two.as_bytes());
        file.room = usize::MAX;
        append_line(&mut file, &mut len, three.as_bytes()).unwrap();

        assert!(failed.is_err());
        let frames = read_frames(Path::new("a.pbrec"), &file.bytes).unwrap();
        let seqs: Vec<u64> = frames.iter().map(|frame| frame.seq).collect();
        assert_eq!(seqs, [1, 3]);
    }

    #[test]
    fn done_text_tells_what_claude_or_the_process_said() {
        let result = RunDoneSummary {
            duration_ms: 372_000,
            cost_usd: Some(0.84),
            turns: Some(41),
            ..RunDoneSummary::default()
        };
        let failed = RunDoneSummary {
            duration_ms: 2_999,
            exit: Some(3),
            ..RunDoneSummary::default()
        };
        let killed = RunDoneSummary {
            duration_ms: 3_725_000,
            signal: Some(9),
            ..RunDoneSummary::default()
        };
        let clean = RunDoneSummary {
            exit: Some(0),
            turns: Some(1),
            ..RunDoneSummary::default()
        };

        let texts = [result, failed, killed, clean].map(|summary| done_text(&summary));

        assert_eq!(
            texts,
            [
                "done · $0.84 · 6m12s · 41 turns",
                "exit 3 · 2s",
                "signal 9 · 1h02m",
                "done · 0s · 1 turn",
            ]
        );
    }

    fn at(ms: i64) -> Timestamp {
        Timestamp::from_millisecond(ms).unwrap()
    }

    fn terminal() -> TerminalId {
        TerminalId::from_uuid(uuid::Uuid::new_v4())
    }

    #[test]
    fn a_recording_never_stores_live() {
        let data = tempfile::tempdir().unwrap();
        let recordings = Recordings::new(data.path());
        let terminal = terminal();
        let recording = recordings.begin(terminal, at(1_000));
        let _followed = recordings.follow(terminal, 0).unwrap();

        recording.output(at(1_010), b"claude> ");

        let file = std::fs::read_to_string(recordings.path(terminal)).unwrap();
        assert!(file.contains("\"seq\":1"), "{file}");
        assert!(!file.contains("live"), "{file}");
    }

    #[test]
    fn a_subscriber_from_the_start_replays_the_whole_session() {
        let data = tempfile::tempdir().unwrap();
        let recordings = Recordings::new(data.path());
        let terminal = terminal();
        let recording = recordings.begin(terminal, at(1_000));
        recording.output(at(1_010), b"claude> ");
        recording.output(at(1_020), b"ls\r\n");
        recording.output(at(1_030), b"Cargo.toml\r\n");

        let followed = recordings.follow(terminal, 0).unwrap();
        recording.output(at(1_040), b"claude> ");

        let replayed: Vec<u8> = followed
            .missed
            .iter()
            .flat_map(|frame| {
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &frame.bytes_b64)
                    .unwrap()
            })
            .collect();
        assert_eq!(replayed, b"claude> ls\r\nCargo.toml\r\n");
        let mut live = followed.live.expect("live");
        assert_eq!(live.frames.try_recv().map(|frame| frame.seq), Ok(4));
    }

    #[test]
    fn qa_a_follower_gets_the_missed_frames_then_the_live_ones_once_each() {
        let data = tempfile::tempdir().unwrap();
        let recordings = Recordings::new(data.path());
        let terminal = terminal();
        let recording = recordings.begin(terminal, at(1_000));
        recording.output(at(1_010), b"a\n");
        recording.output(at(1_020), b"b\n");

        let followed = recordings.follow(terminal, 1).unwrap();
        recording.output(at(1_030), b"c\n");
        recording.done(at(1_040), RunDoneSummary::default());

        let missed: Vec<(u64, u64)> = followed.missed.iter().map(|f| (f.seq, f.t)).collect();
        assert_eq!(missed, [(2, 20)]);
        let mut live = followed.live.expect("live");
        let mut seqs = Vec::new();
        while let Ok(frame) = live.frames.try_recv() {
            seqs.push(frame.seq);
        }
        assert_eq!(seqs, [3, 4]);
        assert!(live.frames.is_closed());
        assert!(!live.overflowed());
    }

    #[test]
    fn a_frame_written_while_the_file_is_read_comes_once_live() {
        let data = tempfile::tempdir().unwrap();
        let recordings = Recordings::new(data.path());
        let terminal = terminal();
        let recording = recordings.begin(terminal, at(0));
        recording.output(at(1), b"a\n");

        let (live, upto) = recordings.join(terminal);
        recording.output(at(2), b"b\n");
        let missed = recordings.replay(terminal, 0, upto).unwrap();

        let missed: Vec<u64> = missed.iter().map(|frame| frame.seq).collect();
        assert_eq!(missed, [1]);
        let mut live = live.expect("live");
        assert_eq!(live.frames.try_recv().map(|frame| frame.seq).ok(), Some(2));
    }

    #[test]
    fn qa_an_ended_recording_has_no_live_frames_and_ignores_later_writes() {
        let data = tempfile::tempdir().unwrap();
        let recordings = Recordings::new(data.path());
        let terminal = terminal();
        let recording = recordings.begin(terminal, at(0));
        recording.done(at(5), RunDoneSummary::default());
        recording.warning(at(6), "late");

        let followed = recordings.follow(terminal, 0).unwrap();

        assert!(followed.live.is_none());
        assert_eq!(followed.missed.len(), 1);
    }

    #[test]
    fn qa_a_follower_that_falls_behind_is_dropped_and_told() {
        let data = tempfile::tempdir().unwrap();
        let recordings = Recordings::new(data.path());
        let terminal = terminal();
        let recording = recordings.begin(terminal, at(0));
        let mut live = recordings.follow(terminal, 0).unwrap().live.expect("live");

        for _ in 0..=FOLLOWER_BUFFER {
            recording.output(at(1), b"x\n");
        }

        let mut received = 0;
        while live.frames.try_recv().is_ok() {
            received += 1;
        }
        assert_eq!(received, FOLLOWER_BUFFER);
        assert!(live.frames.is_closed());
        assert!(live.overflowed());
    }

    #[test]
    fn qa_an_unknown_terminal_is_unknown() {
        let data = tempfile::tempdir().unwrap();
        let recordings = Recordings::new(data.path());
        let terminal = terminal();

        let error = recordings.follow(terminal, 0).err().expect("unknown");

        assert_eq!(error.to_string(), format!("unknown terminal {terminal}"));
    }

    #[test]
    fn done_text_says_how_an_unfinished_run_ended() {
        let texts = [
            pb_proto::RunEnded::Paused,
            pb_proto::RunEnded::NotStarted,
            pb_proto::RunEnded::Error,
        ]
        .map(|ended| {
            done_text(&RunDoneSummary {
                duration_ms: 12_000,
                ended: Some(ended),
                ..RunDoneSummary::default()
            })
        });

        assert_eq!(texts, ["paused · 12s", "didn't start", "error · 12s"]);
    }

    #[test]
    fn qa_done_text_says_a_closed_run_was_closed() {
        let stopped = [None, Some(15)].map(|signal| {
            done_text(&RunDoneSummary {
                duration_ms: 12_000,
                signal,
                ended: Some(pb_proto::RunEnded::Closed),
                ..RunDoneSummary::default()
            })
        });

        assert_eq!(stopped, ["closed · 12s", "closed · 12s"]);
    }

    #[test]
    fn qa_done_text_at_unit_boundaries() {
        let texts = [59_999, 60_000, 3_599_999, 3_600_000].map(|duration_ms| {
            done_text(&RunDoneSummary {
                duration_ms,
                ..RunDoneSummary::default()
            })
        });

        assert_eq!(
            texts,
            [
                "done · 59s",
                "done · 1m00s",
                "done · 59m59s",
                "done · 1h00m"
            ]
        );
    }
}
