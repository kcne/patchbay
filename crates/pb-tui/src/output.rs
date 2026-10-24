//! What terminals said: their frames as plain text lines, kept for the whole
//! session so moving between runs is instant.

use std::collections::{HashMap, HashSet, VecDeque};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

use pb_proto::{Frame, FrameKind, RunDoneSummary, RunEnded, TerminalId};

/// The most lines kept per terminal; the oldest go first.
pub(crate) const CAP: usize = 10_000;

/// Every terminal heard this session: kept lines, last seq, how it ended.
#[derive(Default)]
pub(crate) struct Outputs {
    terminals: HashMap<TerminalId, Output>,
    /// Terminals the TUI has subscribed to: never again, or the daemon
    /// replays from seq 0.
    asked: HashSet<TerminalId>,
    /// Terminals the daemon has no recording of.
    gone: HashSet<TerminalId>,
}

impl Outputs {
    /// Takes a frame; drops one already seen. Ok to call for any terminal.
    pub(crate) fn hear(&mut self, terminal: TerminalId, frame: &Frame) {
        self.terminals.entry(terminal).or_default().hear(frame);
    }

    /// Notes that this terminal is being subscribed; true the first time only.
    pub(crate) fn subscribe_once(&mut self, terminal: TerminalId) -> bool {
        self.asked.insert(terminal)
    }

    /// The subscribe didn't take: the next [`Outputs::subscribe_once`] is true again.
    pub(crate) fn forget_subscribe(&mut self, terminal: TerminalId) {
        self.asked.remove(&terminal);
    }

    /// The daemon doesn't know this terminal: its run ended before it recorded, or the recording was removed.
    pub(crate) fn mark_gone(&mut self, terminal: TerminalId) {
        self.gone.insert(terminal);
    }

    pub(crate) fn is_gone(&self, terminal: TerminalId) -> bool {
        self.gone.contains(&terminal)
    }

    pub(crate) fn get(&self, terminal: TerminalId) -> Option<&Output> {
        self.terminals.get(&terminal)
    }
}

/// The closing line of a run: how it ended, how long it took, and its cost.
pub(crate) fn ending(summary: &RunDoneSummary) -> String {
    let word = match (summary.ended, summary.signal, summary.exit) {
        (Some(RunEnded::Paused), ..) => "paused".to_string(),
        (Some(RunEnded::Closed), ..) => "closed".to_string(),
        (Some(RunEnded::NotStarted), ..) => "never started".to_string(),
        (Some(_), ..) => "lost".to_string(),
        (None, Some(signal), _) => format!("signal {signal}"),
        (None, None, Some(code)) if code != 0 => format!("exit {code}"),
        _ => "done".to_string(),
    };
    let finished = word == "done";
    let mut parts = vec![word, duration(summary.duration_ms)];
    if finished {
        if let Some(cost) = summary.cost_usd {
            parts.push(format!("${cost:.2}"));
        }
        match summary.turns {
            Some(1) => parts.push("1 turn".to_string()),
            Some(turns) => parts.push(format!("{turns} turns")),
            None => {}
        }
    }
    parts.join(" · ")
}

fn duration(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        3600.. => format!("{}h{:02}m", secs / 3600, secs % 3600 / 60),
        60.. => format!("{}m{:02}s", secs / 60, secs % 60),
        _ => format!("{secs}s"),
    }
}

/// One line of output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OutputLine {
    pub(crate) text: String,
    pub(crate) warning: bool,
}

/// Where the text stripper is inside a control sequence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Escape {
    #[default]
    Text,
    /// After ESC.
    Start,
    /// Inside `ESC [`, until a final byte.
    Csi,
    /// Inside `ESC ]`, until BEL or `ESC \`.
    Osc,
    /// Inside an OSC, after an ESC.
    OscEnd,
}

/// One terminal's kept output, at most [`CAP`] lines.
#[derive(Default)]
pub(crate) struct Output {
    /// Finished lines.
    lines: VecDeque<OutputLine>,
    /// The line being written; shown once it has text.
    current: OutputLine,
    last_seq: u64,
    pub(crate) done: Option<RunDoneSummary>,
    pub(crate) dropped: bool,
    evicted: u64,
    escape: Escape,
    /// A `\r` came: the next text restarts the line, unless a `\n` follows.
    carriage: bool,
    /// The start of a multi-byte character cut by the end of a frame.
    carry: Vec<u8>,
    /// Text being written belongs to a warning frame.
    warning: bool,
}

impl Output {
    fn hear(&mut self, frame: &Frame) {
        if frame.seq <= self.last_seq {
            return;
        }
        self.last_seq = frame.seq;
        match &frame.kind {
            Some(FrameKind::Done(summary)) => self.done = Some(summary.clone()),
            Some(FrameKind::Warning) => {
                // The daemon's own text: the PTY's half-read escape sequence
                // or character resumes after it.
                let escape = std::mem::replace(&mut self.escape, Escape::Text);
                let carry = std::mem::take(&mut self.carry);
                self.finish_line();
                self.warning = true;
                self.write(frame);
                self.finish_line();
                self.warning = false;
                self.escape = escape;
                self.carry = carry;
            }
            _ => self.write(frame),
        }
        self.trim();
    }

    fn write(&mut self, frame: &Frame) {
        // Bad base64 is shown as nothing rather than breaking the pane.
        let mut bytes = std::mem::take(&mut self.carry);
        bytes.extend(BASE64.decode(&frame.bytes_b64).unwrap_or_default());
        let mut rest: &[u8] = &bytes;
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(text) => {
                    self.feed(text);
                    break;
                }
                Err(error) => {
                    let (good, bad) = rest.split_at(error.valid_up_to());
                    self.feed(&String::from_utf8_lossy(good));
                    match error.error_len() {
                        Some(skip) => {
                            self.feed("\u{fffd}");
                            rest = &bad[skip..];
                        }
                        None => {
                            self.carry = bad.to_vec();
                            break;
                        }
                    }
                }
            }
        }
    }

    fn feed(&mut self, text: &str) {
        for c in text.chars() {
            match (self.escape, c) {
                (Escape::Text, '\x1b') => self.escape = Escape::Start,
                (Escape::Text, '\n') => {
                    self.carriage = false;
                    self.push_line();
                }
                (Escape::Text, '\r') => self.carriage = true,
                (Escape::Text, '\t') => self.put(c),
                (Escape::Text, c) if !c.is_control() => self.put(c),
                (Escape::Text, _) => {}
                (Escape::Start, '[') => self.escape = Escape::Csi,
                (Escape::Start, ']') => self.escape = Escape::Osc,
                // `ESC ( B` and the like: the intermediates, then one more.
                (Escape::Start, '\u{20}'..='\u{2f}') => {}
                (Escape::Start, _) => self.escape = Escape::Text,
                (Escape::Csi, '\u{40}'..='\u{7e}') => self.escape = Escape::Text,
                (Escape::Csi, _) => {}
                (Escape::Osc, '\x07') => self.escape = Escape::Text,
                (Escape::Osc, '\x1b') => self.escape = Escape::OscEnd,
                (Escape::Osc, _) => {}
                (Escape::OscEnd, '\\') => self.escape = Escape::Text,
                (Escape::OscEnd, _) => self.escape = Escape::Osc,
            }
        }
    }

    fn put(&mut self, c: char) {
        if self.carriage {
            self.carriage = false;
            self.current.text.clear();
        }
        self.current.warning = self.warning;
        self.current.text.push(c);
    }

    fn push_line(&mut self) {
        let line = std::mem::take(&mut self.current);
        self.lines.push_back(OutputLine {
            warning: line.warning || self.warning,
            ..line
        });
    }

    /// Ends a half-written line, so a warning starts on its own line.
    fn finish_line(&mut self) {
        if !self.current.text.is_empty() {
            self.push_line();
        }
        self.carriage = false;
    }

    fn trim(&mut self) {
        while self.len() > CAP && !self.lines.is_empty() {
            self.lines.pop_front();
            self.evicted += 1;
            self.dropped = true;
        }
    }

    /// How many lines there are to show.
    pub(crate) fn len(&self) -> usize {
        self.lines.len() + usize::from(!self.current.text.is_empty())
    }

    /// Lines ever added, kept or dropped: grows by one per new line, so a
    /// scrolled-back window can hold still.
    pub(crate) fn extent(&self) -> u64 {
        self.evicted + self.len() as u64
    }

    /// `height` lines ending `from_end` lines before the last.
    pub(crate) fn window(&self, from_end: usize, height: usize) -> Vec<&OutputLine> {
        let end = self.len().saturating_sub(from_end);
        let start = end.saturating_sub(height);
        self.lines
            .iter()
            .chain((!self.current.text.is_empty()).then_some(&self.current))
            .skip(start)
            .take(end - start)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{frame, terminal_id, warning_frame};

    fn texts(output: &Output) -> Vec<String> {
        output
            .window(0, usize::MAX)
            .iter()
            .map(|line| line.text.clone())
            .collect()
    }

    fn heard(chunks: &[&str]) -> Outputs {
        let mut outputs = Outputs::default();
        for (at, chunk) in chunks.iter().enumerate() {
            outputs.hear(terminal_id(1), &frame(at as u64 + 1, chunk));
        }
        outputs
    }

    #[test]
    fn frames_already_seen_are_dropped() {
        let mut outputs = heard(&["one\n", "two\n"]);

        outputs.hear(terminal_id(1), &frame(2, "again\n"));
        outputs.hear(terminal_id(1), &frame(1, "again\n"));

        let output = outputs.get(terminal_id(1)).expect("heard");
        assert_eq!(texts(output), ["one", "two"]);
    }

    #[test]
    fn control_sequences_are_stripped() {
        let outputs = heard(&[
            "\x1b[1;31mred\x1b[0m \x1b]0;title\x07ok\x1b]8;;x\x1b\\!\n",
            "a\tb\x1b(B\n",
        ]);

        let output = outputs.get(terminal_id(1)).expect("heard");

        assert_eq!(texts(output), ["red ok!", "a\tb"]);
    }

    #[test]
    fn a_sequence_split_between_frames_is_still_stripped() {
        let outputs = heard(&["a\x1b[3", "1mb\n"]);

        let output = outputs.get(terminal_id(1)).expect("heard");

        assert_eq!(texts(output), ["ab"]);
    }

    #[test]
    fn a_crlf_is_a_newline_and_a_lone_cr_rewrites_the_line() {
        let outputs = heard(&["one\r\ntwo\r", "three\n", "x\r", "\n"]);

        let output = outputs.get(terminal_id(1)).expect("heard");

        assert_eq!(texts(output), ["one", "three", "x"]);
    }

    #[test]
    fn output_keeps_the_last_ten_thousand_lines() {
        let mut outputs = Outputs::default();
        let text: String = (1..=CAP + 5).map(|n| format!("line {n}\n")).collect();

        outputs.hear(terminal_id(1), &frame(1, &text));

        let output = outputs.get(terminal_id(1)).expect("heard");
        assert_eq!(output.len(), CAP);
        assert!(output.dropped);
        assert_eq!(texts(output)[0], "line 6");
        assert_eq!(output.extent(), (CAP + 5) as u64);
    }

    #[test]
    fn warning_frames_are_flagged_lines() {
        let mut outputs = heard(&["partial"]);

        outputs.hear(terminal_id(1), &warning_frame(2, "careful"));

        let output = outputs.get(terminal_id(1)).expect("heard");
        let lines = output.window(0, 10);
        assert_eq!(lines.len(), 2);
        assert!(!lines[0].warning);
        assert!(lines[1].warning && lines[1].text == "careful");
    }

    #[test]
    fn a_terminal_is_subscribed_once() {
        let mut outputs = Outputs::default();

        assert!(outputs.subscribe_once(terminal_id(1)));
        assert!(!outputs.subscribe_once(terminal_id(1)));
        assert!(outputs.subscribe_once(terminal_id(2)));
    }

    #[test]
    fn invalid_utf8_and_base64_never_panic() {
        let mut outputs = Outputs::default();
        let mut bad = frame(1, "");
        bad.bytes_b64 = "not base64!!".to_string();
        let mut latin = frame(2, "");
        latin.bytes_b64 = "/w==".to_string();

        outputs.hear(terminal_id(1), &bad);
        outputs.hear(terminal_id(1), &latin);

        assert!(outputs.get(terminal_id(1)).is_some());
    }

    #[test]
    fn the_window_ends_where_asked() {
        let outputs = heard(&["a\nb\nc\nd\n"]);
        let output = outputs.get(terminal_id(1)).expect("heard");

        let lines: Vec<&str> = output
            .window(1, 2)
            .iter()
            .map(|line| line.text.as_str())
            .collect();

        assert_eq!(lines, ["b", "c"]);
    }

    fn summary(json: serde_json::Value) -> RunDoneSummary {
        crate::fixtures::from(json)
    }

    #[test]
    fn a_finished_run_ends_with_its_time_cost_and_turns() {
        let done = summary(serde_json::json!({
            "duration_ms": 252000, "cost_usd": 0.83, "turns": 31
        }));

        assert_eq!(ending(&done), "done · 4m12s · $0.83 · 31 turns");
    }

    #[test]
    fn a_run_that_did_not_finish_says_how_it_ended() {
        let said = |json| ending(&summary(json));

        assert_eq!(
            said(serde_json::json!({"duration_ms": 5000, "ended": "paused", "cost_usd": 1.0})),
            "paused · 5s"
        );
        assert_eq!(
            said(serde_json::json!({"duration_ms": 5000, "ended": "closed"})),
            "closed · 5s"
        );
        assert_eq!(
            said(serde_json::json!({"duration_ms": 0, "ended": "not_started"})),
            "never started · 0s"
        );
        assert_eq!(
            said(serde_json::json!({"duration_ms": 5000, "ended": "error"})),
            "lost · 5s"
        );
        assert_eq!(
            said(serde_json::json!({"duration_ms": 61000, "exit": 2})),
            "exit 2 · 1m01s"
        );
        assert_eq!(
            said(serde_json::json!({"duration_ms": 5000, "signal": 9})),
            "signal 9 · 5s"
        );
        assert_eq!(
            said(serde_json::json!({"duration_ms": 3700000})),
            "done · 1h01m"
        );
    }

    // qa #285

    #[test]
    fn a_character_split_between_frames_is_kept_whole() {
        use base64::Engine;
        let bytes = "é—\n".as_bytes();
        let mut outputs = Outputs::default();
        for (at, cut) in [&bytes[..1], &bytes[1..3], &bytes[3..]].iter().enumerate() {
            let mut piece = frame(at as u64 + 1, "");
            piece.bytes_b64 = BASE64.encode(cut);
            outputs.hear(terminal_id(1), &piece);
        }

        assert_eq!(texts(outputs.get(terminal_id(1)).expect("heard")), ["é—"]);
    }

    #[test]
    fn a_cr_then_an_erase_sequence_rewrites_the_line() {
        let outputs = heard(&["50%\r\x1b[K", "100%\n"]);

        assert_eq!(texts(outputs.get(terminal_id(1)).expect("heard")), ["100%"]);
    }

    #[test]
    fn a_replay_after_reconnect_adds_nothing_twice() {
        let mut outputs = heard(&["one\n", "two", " half\n"]);

        for (seq, text) in [(2, "two"), (3, " half\n"), (4, "four\n")] {
            outputs.hear(terminal_id(1), &frame(seq, text));
        }

        assert_eq!(
            texts(outputs.get(terminal_id(1)).expect("heard")),
            ["one", "two half", "four"]
        );
    }

    #[test]
    fn a_warning_after_a_lone_cr_keeps_the_earlier_line() {
        let mut outputs = heard(&["progress\r"]);

        outputs.hear(terminal_id(1), &warning_frame(2, "careful\n"));
        outputs.hear(terminal_id(1), &frame(3, "after\n"));

        let output = outputs.get(terminal_id(1)).expect("heard");
        assert_eq!(texts(output), ["progress", "careful", "after"]);
        assert!(!output.window(0, 1)[0].warning);
    }

    #[test]
    fn a_warning_between_halves_of_an_escape_sequence_is_kept_whole() {
        let mut outputs = heard(&["\x1b[3"]);

        outputs.hear(terminal_id(1), &warning_frame(2, "careful\n"));
        outputs.hear(terminal_id(1), &frame(3, "1mafter\n"));

        let output = outputs.get(terminal_id(1)).expect("heard");
        assert_eq!(texts(output), ["careful", "after"]);
    }

    #[test]
    fn the_extent_grows_once_per_line() {
        let mut outputs = heard(&["a"]);
        let first = outputs.get(terminal_id(1)).expect("heard").extent();

        outputs.hear(terminal_id(1), &frame(2, "b\n"));
        outputs.hear(terminal_id(1), &frame(3, "c\nd"));

        assert_eq!(first, 1);
        assert_eq!(outputs.get(terminal_id(1)).expect("heard").extent(), 3);
    }

    #[test]
    fn a_frame_from_seq_one_is_kept() {
        let outputs = heard(&["first\n"]);

        assert_eq!(
            texts(outputs.get(terminal_id(1)).expect("heard")),
            ["first"]
        );
    }

    // qa #285, round 2

    #[test]
    fn a_warning_between_halves_of_a_character_is_kept_whole() {
        use base64::Engine;
        let bytes = "é\n".as_bytes();
        let mut outputs = Outputs::default();
        let mut first = frame(1, "");
        first.bytes_b64 = BASE64.encode(&bytes[..1]);
        outputs.hear(terminal_id(1), &first);
        outputs.hear(terminal_id(1), &warning_frame(2, "careful\n"));
        let mut rest = frame(3, "");
        rest.bytes_b64 = BASE64.encode(&bytes[1..]);
        outputs.hear(terminal_id(1), &rest);

        assert_eq!(
            texts(outputs.get(terminal_id(1)).expect("heard")),
            ["careful", "é"]
        );
    }
}
