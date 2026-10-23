//! What terminals said: their frames as plain text lines, kept for the whole
//! session so moving between runs is instant.

use std::collections::{HashMap, VecDeque};

use pb_proto::{Frame, RunDoneSummary, TerminalId};

/// The most lines kept per terminal; the oldest go first.
pub(crate) const CAP: usize = 10_000;

/// Every terminal heard this session: kept lines, last seq, how it ended.
#[derive(Default)]
pub(crate) struct Outputs {
    terminals: HashMap<TerminalId, Output>,
    /// Terminals the TUI has subscribed to: never again, or the daemon replays from seq 0.
    asked: std::collections::HashSet<TerminalId>,
}

impl Outputs {
    /// Takes a frame; drops one already seen. Ok to call for any terminal.
    pub(crate) fn hear(&mut self, terminal: TerminalId, frame: &Frame) {
        todo!()
    }

    /// Notes that this terminal is being subscribed; true the first time only.
    pub(crate) fn subscribe_once(&mut self, terminal: TerminalId) -> bool {
        todo!()
    }

    pub(crate) fn get(&self, terminal: TerminalId) -> Option<&Output> {
        todo!()
    }
}

/// The closing line of a run: how it ended, how long it took, and its cost.
pub(crate) fn ending(summary: &RunDoneSummary) -> String {
    todo!()
}

/// One line of output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutputLine {
    pub(crate) text: String,
    pub(crate) warning: bool,
}

/// One terminal's kept output, at most [`CAP`] lines.
#[derive(Default)]
pub(crate) struct Output {
    lines: VecDeque<OutputLine>,
    last_seq: u64,
    pub(crate) done: Option<RunDoneSummary>,
    pub(crate) dropped: bool,
    evicted: u64,
}

impl Output {
    /// How many lines there are to show.
    pub(crate) fn len(&self) -> usize {
        todo!()
    }

    /// Lines ever added, kept or dropped: grows by one per new line, so a
    /// scrolled-back window can hold still.
    pub(crate) fn extent(&self) -> u64 {
        todo!()
    }

    /// `height` lines ending `from_end` lines before the last.
    pub(crate) fn window(&self, from_end: usize, height: usize) -> Vec<&OutputLine> {
        todo!()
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
}
