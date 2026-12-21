//! The escape sequences `attach` has to read on their way through: what a
//! replayed recording asks of a terminal, the modes it turns on, and the
//! detach key in the input.

/// What the output has done to the person's terminal so far.
#[derive(Default)]
pub(crate) struct Modes;

impl Modes {
    /// `bytes` as the person's terminal should get them. A replay (`live`
    /// false) loses its queries: their answers would be typed into the run.
    /// A sequence cut off at the end waits for the next call.
    pub(crate) fn pass(&mut self, _bytes: &[u8], _live: bool) -> Vec<u8> {
        todo!()
    }

    /// What puts the terminal back as it was.
    pub(crate) fn undo(&self) -> Vec<u8> {
        todo!()
    }
}

/// Where `Ctrl-\` starts in `input`, however the terminal encodes it.
pub(crate) fn detach_at(_input: &[u8]) -> Option<usize> {
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replayed(chunks: &[&str]) -> String {
        let mut modes = Modes;
        chunks
            .iter()
            .map(|chunk| String::from_utf8_lossy(&modes.pass(chunk.as_bytes(), false)).into_owned())
            .collect()
    }

    #[test]
    fn a_replay_loses_its_queries_and_keeps_the_rest() {
        let queries = "\x1b[c\x1b[>c\x1b[>0q\x1b[5n\x1b[6n\x1b[?6n\x1b[?u\x1b[?2026$p\x1b[18t\
                       \x1bZ\x1b]10;?\x07\x1b]11;?\x1b\\\x1bP+q544e\x1b\\\x1bP$qm\x1b\\";
        let kept = "a\x1b[1;31m\x1b[2 q\x1b[>4;2m\x1b]0;title?\x07\x1b7é\x1b[u";

        let out = replayed(&[queries, kept]);

        assert_eq!(out, kept);
    }

    #[test]
    fn a_query_cut_between_two_frames_is_still_dropped() {
        assert_eq!(replayed(&["a\x1b[", "6nb\x1b]11;", "?\x07c"]), "abc");
    }

    #[test]
    fn a_live_query_reaches_the_terminal() {
        assert_eq!(Modes.pass(b"\x1b[6n", true), b"\x1b[6n");
    }

    #[test]
    fn undo_pops_only_the_keyboard_modes_the_output_pushed() {
        let mut plain = Modes;
        plain.pass(b"hello", false);
        let mut pushed = Modes;
        pushed.pass(b"\x1b[>1u\x1b[>5u\x1b[<u\x1b[?1049h\x1b[>1u", false);

        let plain = String::from_utf8_lossy(&plain.undo()).into_owned();
        let pushed = String::from_utf8_lossy(&pushed.undo()).into_owned();

        assert!(
            !plain.contains("\x1b[<") && !plain.contains("?1049l"),
            "{plain:?}"
        );
        assert!(pushed.contains("\x1b[<1u\x1b[?1049l\x1b[<1u"), "{pushed:?}");
    }

    #[test]
    fn ctrl_backslash_is_found_in_every_encoding() {
        for key in ["\x1c", "\x1b[92;5u", "\x1b[92;133:1u", "\x1b[27;5;92~"] {
            assert_eq!(
                detach_at(format!("ab{key}c").as_bytes()),
                Some(2),
                "{key:?}"
            );
        }
        for key in ["\\", "\x1b[92u", "\x1b[92;5:3u", "\x1b[92;6u", "\x1b[99;5u"] {
            assert_eq!(detach_at(key.as_bytes()), None, "{key:?}");
        }
    }
}
