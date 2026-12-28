//! What the person typed into a terminal, and whether a prompt has taken it
//! since (D53). A milestone note is typed only where nothing of theirs is
//! left: a draft, or a picker they opened, which no hook tells of.

use std::collections::VecDeque;
use std::time::Instant;

/// How many Enters are kept, for a prompt that is heard of late.
const ENTERS_KEPT: usize = 16;

/// One terminal's typing.
#[derive(Debug, Default)]
pub(super) struct Typing {
    /// When they last typed.
    last: Option<Instant>,
    /// Their latest Enters, oldest first.
    enters: VecDeque<Instant>,
    /// The Enter of the last prompt taken.
    taken: Option<Instant>,
}

impl Typing {
    /// A client sent `bytes` at `at`.
    pub(super) fn typed(&mut self, bytes: &[u8], at: Instant) {
        if !holds_a_key(bytes) {
            return;
        }
        self.last = Some(at);
        if ends_in_enter(bytes) {
            if self.enters.len() == ENTERS_KEPT {
                self.enters.pop_front();
            }
            self.enters.push_back(at);
        }
    }

    /// A prompt was submitted, heard of `at`: it takes what was entered by
    /// then. One no Enter of theirs came before takes nothing.
    pub(super) fn prompted(&mut self, at: Instant) {
        let entered = self.enters.iter().rev().find(|entered| **entered <= at);
        self.taken = self.taken.max(entered.copied());
    }

    /// Whether they typed something no prompt has taken.
    pub(super) fn drafting(&self) -> bool {
        self.last > self.taken
    }

    /// Whether they typed at `since` or after.
    pub(super) fn since(&self, since: Instant) -> bool {
        self.last >= Some(since)
    }
}

/// Whether `bytes` hold anything the person typed. A terminal also sends on its
/// own: focus reports, answers to what `claude` asked it, the pointer moving.
fn holds_a_key(mut bytes: &[u8]) -> bool {
    while let Some(rest) = after_report(bytes) {
        bytes = rest;
    }
    !bytes.is_empty()
}

/// Whether `bytes` end with the Enter that sends a prompt, not with the
/// Option+Enter that breaks a line.
fn ends_in_enter(bytes: &[u8]) -> bool {
    match bytes {
        [.., 0x1b, b'\r'] => false,
        [.., b'\r'] => true,
        // The kitty keyboard protocol's.
        _ => bytes.ends_with(b"\x1b[13u") || bytes.ends_with(b"\x1b[13;1u"),
    }
}

/// `bytes` after the report at their start, when they start with one.
fn after_report(bytes: &[u8]) -> Option<&[u8]> {
    match bytes {
        [0x1b, b'[', rest @ ..] => after_csi_report(rest),
        // OSC, DCS and APC: a colour, the terminal's name, a capability.
        [0x1b, b']' | b'P' | b'_', rest @ ..] => after_string(rest),
        _ => None,
    }
}

fn after_csi_report(bytes: &[u8]) -> Option<&[u8]> {
    let end = bytes.iter().position(|byte| (0x40..=0x7e).contains(byte))?;
    let params = &bytes[..end];
    let report = match bytes[end] {
        // Focus in and out.
        b'I' | b'O' => params.is_empty(),
        // The cursor's position. `CSI R` alone is F3.
        b'R' => params.contains(&b';'),
        // Its status, and the window's size.
        b'n' | b't' => !params.is_empty(),
        // What it is.
        b'c' => matches!(params.first(), Some(b'?' | b'>' | b'=')),
        // A mode it was asked about.
        b'y' => params.ends_with(b"$"),
        // The kitty keyboard flags it was asked for: a key has no `?`.
        b'u' => params.starts_with(b"?"),
        // The pointer moving or its wheel. A click may open a dialog.
        b'M' => button(params).is_some_and(|button| button & (32 | 64) != 0),
        // A button let go.
        b'm' => params.starts_with(b"<"),
        _ => false,
    };
    report.then(|| &bytes[end + 1..])
}

/// The button of a mouse report's parameters.
fn button(params: &[u8]) -> Option<u16> {
    let params = str::from_utf8(params.strip_prefix(b"<")?).ok()?;
    params.split(';').next()?.parse().ok()
}

/// `bytes` after the end of a string sequence: BEL, or ESC `\`.
fn after_string(bytes: &[u8]) -> Option<&[u8]> {
    (0..bytes.len()).find_map(|at| match bytes[at..] {
        [0x07, ..] => Some(&bytes[at + 1..]),
        [0x1b, b'\\', ..] => Some(&bytes[at + 2..]),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// A terminal's typing, on a clock of its own.
    struct Person {
        typing: Typing,
        began: Instant,
    }

    impl Person {
        fn new() -> Self {
            Self {
                typing: Typing::default(),
                began: Instant::now(),
            }
        }

        fn at(&self, second: u64) -> Instant {
            self.began + Duration::from_secs(second)
        }

        fn types(&mut self, bytes: &str, second: u64) {
            let at = self.at(second);
            self.typing.typed(bytes.as_bytes(), at);
        }

        fn prompted(&mut self, second: u64) {
            let at = self.at(second);
            self.typing.prompted(at);
        }

        fn drafting(&self) -> bool {
            self.typing.drafting()
        }
    }

    #[test]
    fn a_key_or_a_paste_is_typing() {
        let keys = [
            "a",
            "\r",
            "\x1b",
            "\x03",
            "\x1b[A",
            "\x1b[1;5C",
            "\x1b[3~",
            "\x1b[R",
            "\x1b[c",
            "\x1bOP",
            "\x1b]",
            "\x1bP",
            "\x1b[97;5u",
            "\x1b[200~pasted\x1b[201~",
            // A click may open a dialog.
            "\x1b[<0;3;4M",
            // A report and a key in one read.
            "\x1b[Ix",
        ];
        for key in keys {
            let mut person = Person::new();
            person.types(key, 1);
            assert!(person.drafting(), "{key:?}");
        }
    }

    #[test]
    fn what_a_terminal_sends_on_its_own_is_not_typing() {
        let reports = [
            "",
            "\x1b[I",
            "\x1b[O",
            "\x1b[12;40R",
            "\x1b[?12;40R",
            "\x1b[0n",
            "\x1b[?997;1n",
            "\x1b[?62;22c",
            "\x1b[>0;276;0c",
            "\x1b[?1u",
            "\x1b[?2026;2$y",
            "\x1b[8;24;80t",
            "\x1b]11;rgb:0000/0000/0000\x07",
            "\x1b]10;rgb:ffff/ffff/ffff\x1b\\",
            "\x1bP>|WezTerm 2024\x1b\\",
            "\x1b_Gi=1;OK\x1b\\",
            // The pointer moving, its wheel, a button let go.
            "\x1b[<35;3;4M",
            "\x1b[<64;3;4M",
            "\x1b[<0;3;4m",
            "\x1b[O\x1b[I",
        ];
        for report in reports {
            let mut person = Person::new();
            person.types(report, 1);
            assert!(!person.drafting(), "{report:?}");
        }
    }

    #[test]
    fn a_prompt_takes_what_was_entered() {
        let mut person = Person::new();
        person.types("fix it", 1);
        person.types("\r", 2);
        assert!(person.drafting(), "not yet taken");
        person.prompted(3);
        assert!(!person.drafting());

        // A picker's command is entered and submits no prompt.
        person.types("/model\r", 4);
        assert!(person.drafting());

        person.types("\x1b", 5);
        person.types("go on", 6);
        person.types("\x1b[13u", 7);
        person.prompted(8);
        assert!(!person.drafting());
    }

    #[test]
    fn what_was_typed_after_the_enter_outlives_its_prompt() {
        let mut person = Person::new();
        person.types("fix it\r", 1);
        person.types("and", 2);
        person.prompted(3);
        assert!(person.drafting());
    }

    #[test]
    fn an_enter_after_the_prompt_was_heard_of_is_not_its() {
        let mut person = Person::new();
        person.types("fix it\r", 1);
        person.types("/model\r", 3);
        person.prompted(2);
        assert!(person.drafting());
    }

    #[test]
    fn a_line_break_takes_nothing() {
        let mut person = Person::new();
        person.types("one", 1);
        person.types("\x1b\r", 2);
        // Somebody else's prompt.
        person.prompted(3);
        assert!(person.drafting());
    }
}
