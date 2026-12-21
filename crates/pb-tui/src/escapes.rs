//! The escape sequences `attach` has to read on their way through: what a
//! replayed recording asks of a terminal, the modes it turns on, and the
//! detach key in the input.

/// The longest sequence held back for its end; a longer one passes through.
const HELD: usize = 4096;

/// What the output has done to the person's terminal so far.
#[derive(Default)]
pub(crate) struct Modes {
    /// The start of a sequence the last bytes cut off.
    cut: Vec<u8>,
    /// On the alternate screen.
    alternate: bool,
    /// Kitty keyboard modes pushed, on the main screen and the alternate one,
    /// which keep a stack each.
    pushed: [u32; 2],
    /// A scroll region was set.
    region: bool,
}

impl Modes {
    /// `bytes` as the person's terminal should get them. A replay (`live`
    /// false) loses its queries: their answers would be typed into the run.
    /// A sequence cut off at the end waits for the next call.
    pub(crate) fn pass(&mut self, bytes: &[u8], live: bool) -> Vec<u8> {
        let mut input = std::mem::take(&mut self.cut);
        input.extend_from_slice(bytes);
        let mut out = Vec::with_capacity(input.len());
        let mut rest = input.as_slice();
        while let Some(at) = rest.iter().position(|byte| *byte == ESC) {
            out.extend_from_slice(&rest[..at]);
            rest = &rest[at..];
            let Some((sequence, length)) = Sequence::read(rest) else {
                if rest.len() < HELD {
                    self.cut = rest.to_vec();
                    return out;
                }
                break;
            };
            self.note(&sequence);
            if live || !sequence.is_query() {
                out.extend_from_slice(&rest[..length]);
            }
            rest = &rest[length..];
        }
        out.extend_from_slice(rest);
        out
    }

    fn note(&mut self, sequence: &Sequence<'_>) {
        let Sequence::Control {
            params,
            intermediates,
            last,
        } = sequence
        else {
            return;
        };
        if !intermediates.is_empty() {
            return;
        }
        let screen = usize::from(self.alternate);
        match (params.first(), last) {
            (Some(b'?'), b'h' | b'l') => {
                if params[1..]
                    .split(|byte| *byte == b';')
                    .any(|mode| matches!(mode, b"47" | b"1047" | b"1049"))
                {
                    self.alternate = *last == b'h';
                }
            }
            (Some(b'>'), b'u') => self.pushed[screen] = self.pushed[screen].saturating_add(1),
            (Some(b'<'), b'u') => {
                let popped = number(&params[1..]).unwrap_or(1).max(1);
                self.pushed[screen] = self.pushed[screen].saturating_sub(popped);
            }
            (first, b'r') if first.is_none_or(u8::is_ascii_digit) => self.region = true,
            _ => {}
        }
    }

    /// What puts the terminal back as it was.
    pub(crate) fn undo(&self) -> Vec<u8> {
        let mut out = String::new();
        let pop = |out: &mut String, pushed: u32| {
            if pushed > 0 {
                out.push_str(&format!("\x1b[<{pushed}u"));
            }
        };
        if self.alternate {
            pop(&mut out, self.pushed[1]);
            out.push_str("\x1b[?1049l");
        }
        pop(&mut out, self.pushed[0]);
        // Setting the region moves the cursor, so it is saved around it.
        if self.region {
            out.push_str("\x1b7\x1b[r\x1b8");
        }
        // Synchronized output, paste, focus, mouse, color scheme reports,
        // cursor keys, keypad, modifyOtherKeys, color, cursor shape and cursor.
        out.push_str(
            "\x1b[?2026l\x1b[?2004l\x1b[?1004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\
             \x1b[?2031l\x1b[?1l\x1b>\x1b[>4m\x1b[0m\x1b[0 q\x1b[?25h",
        );
        out.into_bytes()
    }
}

const ESC: u8 = 0x1b;

/// One escape sequence, as far as `attach` tells them apart.
enum Sequence<'a> {
    /// `ESC [`: parameters, intermediates and the final byte.
    Control {
        params: &'a [u8],
        intermediates: &'a [u8],
        last: u8,
    },
    /// `ESC ]`: a command to the operating system, without its end.
    Command(&'a [u8]),
    /// `ESC P`: a device control string, without its end.
    Device(&'a [u8]),
    /// Any other: `ESC`, intermediates and one byte.
    Other(u8),
}

impl<'a> Sequence<'a> {
    /// The sequence `bytes` starts with and its length; none when it is cut off.
    fn read(bytes: &'a [u8]) -> Option<(Self, usize)> {
        let body = bytes.get(2..)?;
        let count = |from: &[u8], low: u8, high: u8| {
            from.iter()
                .take_while(|byte| (low..=high).contains(*byte))
                .count()
        };
        match bytes[1] {
            b'[' => {
                let params = count(body, 0x30, 0x3f);
                let intermediates = count(&body[params..], 0x20, 0x2f);
                let end = params + intermediates;
                let sequence = Self::Control {
                    params: &body[..params],
                    intermediates: &body[params..end],
                    last: *body.get(end)?,
                };
                Some((sequence, end + 3))
            }
            kind @ (b']' | b'P' | b'_' | b'^' | b'X') => {
                let (end, length) = body.iter().enumerate().find_map(|(at, byte)| {
                    match (byte, body.get(at + 1)) {
                        (0x07, _) if kind == b']' => Some((at, at + 3)),
                        (&ESC, Some(b'\\')) => Some((at, at + 4)),
                        _ => None,
                    }
                })?;
                let body = &body[..end];
                let sequence = match kind {
                    b']' => Self::Command(body),
                    b'P' => Self::Device(body),
                    _ => Self::Other(kind),
                };
                Some((sequence, length))
            }
            _ => {
                let intermediates = count(&bytes[1..], 0x20, 0x2f);
                let last = *bytes.get(1 + intermediates)?;
                Some((Self::Other(last), intermediates + 2))
            }
        }
    }

    /// Whether a terminal answers it, which types into the program reading it.
    fn is_query(&self) -> bool {
        match *self {
            Self::Control {
                params,
                intermediates,
                last,
            } => match (intermediates, last) {
                (b"", b'c') => true,
                (b"", b'n') => !params.starts_with(b">"),
                (b"", b'q') => params.starts_with(b">"),
                (b"", b'u') => params == b"?",
                (b"", b't') => matches!(
                    number(
                        params
                            .split(|byte| *byte == b';')
                            .next()
                            .unwrap_or_default()
                    ),
                    Some(11 | 13..=16 | 18..=21)
                ),
                (b"$", b'p') => true,
                _ => false,
            },
            Self::Command(body) => body.ends_with(b";?"),
            Self::Device(body) => body.starts_with(b"$q") || body.starts_with(b"+q"),
            Self::Other(last) => last == b'Z',
        }
    }
}

fn number(digits: &[u8]) -> Option<u32> {
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// Where `Ctrl-\` starts in `input`, however the terminal encodes it: the
/// byte, kitty's `CSI 92;5u` or xterm's `CSI 27;5;92~`. A program's output
/// turns those on, so the person's terminal sends them.
pub(crate) fn detach_at(input: &[u8]) -> Option<usize> {
    (0..input.len()).find(|at| {
        let rest = &input[*at..];
        match rest.first() {
            Some(0x1c) => true,
            Some(&ESC) => {
                matches!(Sequence::read(rest), Some((sequence, _)) if detaches(&sequence))
            }
            _ => false,
        }
    })
}

fn detaches(sequence: &Sequence<'_>) -> bool {
    let Sequence::Control {
        params,
        intermediates: b"",
        last,
    } = *sequence
    else {
        return false;
    };
    let fields: Vec<&[u8]> = params.split(|byte| *byte == b';').collect();
    // A key's code or modifiers may carry more after a `:`.
    let value = |field: &[u8]| number(field.split(|byte| *byte == b':').next().unwrap_or_default());
    // Modifiers are one more than their bits; Caps and Num Lock don't count.
    let ctrl_alone = |field: &[u8]| value(field).is_some_and(|m| m.wrapping_sub(1) & 0x3f == 4);
    match (last, fields.as_slice()) {
        // Not the key's release, event 3.
        (b'u', [key, modifiers]) => {
            value(key) == Some(92) && ctrl_alone(modifiers) && !modifiers.ends_with(b":3")
        }
        (b'~', [other, modifiers, key]) => {
            value(other) == Some(27) && value(key) == Some(92) && ctrl_alone(modifiers)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replayed(chunks: &[&str]) -> String {
        let mut modes = Modes::default();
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
        assert_eq!(Modes::default().pass(b"\x1b[6n", true), b"\x1b[6n");
    }

    #[test]
    fn a_replay_writes_no_clipboard_and_notifies_nobody() {
        let once = "\x1b]52;c;aGk=\x07\x1b]777;notify;Claude;done\x1b\\\x1b]9;done\x07\x07\
                    \x1b]99;i=1;done\x1b\\";
        let kept = "a\x1b]9;4;3\x07\x1b]0;title\x07";

        assert_eq!(replayed(&[once, kept]), kept);
        let live = Modes::default().pass(once.as_bytes(), true);
        assert_eq!(live, once.as_bytes());
    }

    #[test]
    fn a_long_clipboard_write_is_dropped_whole_across_frames() {
        let part = "A".repeat(HELD);
        for end in ["\x07", "\x1b\\"] {
            let start = format!("a\x1b]52;c;{part}");
            let last = format!("{part}{end}b\x1b[6nc");
            assert_eq!(replayed(&[&start, &part, &last]), "abc", "{end:?}");
        }
        // Its end cut in two, and an end that never comes.
        let start = format!("a\x1b]52;c;{part}");
        assert_eq!(replayed(&[&start, "A\x1b", "\\b"]), "ab");
        assert_eq!(replayed(&[&start, "A\x1b[1mb"]), "a\x1b[1mb");
    }

    #[test]
    fn a_long_image_keeps_its_end() {
        let image = format!("\x1b]1337;File=:{}", "A".repeat(HELD));
        let kept = format!("{image}A\x07b");
        assert_eq!(replayed(&[&image, "A\x07b\x1b[6n"]), kept);
    }

    #[test]
    fn undo_ends_the_progress_and_pointer_the_output_left_on() {
        let undone = |output: &str| {
            let mut modes = Modes::default();
            modes.pass(output.as_bytes(), true);
            String::from_utf8_lossy(&modes.undo()).into_owned()
        };
        let (progress, pointer) = ("\x1b]9;4;0\x07", "\x1b]22;\x07");

        let left_on = undone("\x1b]9;4;3\x07\x1b]22;pointer\x1b\\");
        assert!(
            left_on.contains(progress) && left_on.contains(pointer),
            "{left_on:?}"
        );
        for output in [
            "plain",
            "\x1b]9;4;3;\x07\x1b]22;text\x07\x1b]9;4;0;\x07\x1b]22;\x07",
        ] {
            let off = undone(output);
            assert!(!off.contains(progress) && !off.contains(pointer), "{off:?}");
        }
    }

    #[test]
    fn undo_pops_only_the_keyboard_modes_the_output_pushed() {
        let mut plain = Modes::default();
        plain.pass(b"hello", false);
        let mut pushed = Modes::default();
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
        for key in [
            "\x1c",
            "\x1b[92;5u",
            "\x1b[92;133:1u",
            "\x1b[27;5;92~",
            // Another letter on the person's layout, on the backslash's key.
            "\x1b[382::92;5u",
            "\x1b[382:321:92;5:1u",
        ] {
            assert_eq!(
                detach_at(format!("ab{key}c").as_bytes()),
                Some(2),
                "{key:?}"
            );
        }
        for key in [
            "\\",
            "\x1b[92u",
            "\x1b[92;5:3u",
            "\x1b[92;6u",
            "\x1b[99;5u",
            "\x1b[382::92;5:3u",
            "\x1b[99:92;5u",
        ] {
            assert_eq!(detach_at(key.as_bytes()), None, "{key:?}");
        }
    }
}
