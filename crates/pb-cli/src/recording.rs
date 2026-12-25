//! A terminal's recording as the plain text a model reads (#442): the escapes
//! gone, only the last part kept.

/// How much of a recording is kept: its last 16 KB.
pub(crate) const KEPT: usize = 16 * 1024;

/// The last [`KEPT`] bytes of `raw` as plain text, and whether the rest was
/// cut off.
pub(crate) fn plain_tail(raw: &[u8]) -> (String, bool) {
    let text = plain(&String::from_utf8_lossy(raw));
    let mut start = text.len().saturating_sub(KEPT);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    (text[start..].to_string(), start > 0)
}

/// `text` without escape sequences and control characters. A program that
/// draws moves the cursor instead of writing spaces and line breaks, so those
/// moves become them.
fn plain(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters, then one final byte.
                Some('[') => {
                    let mut count = String::new();
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            match c {
                                'C' => {
                                    let width = count.parse().unwrap_or(1).min(200);
                                    plain.extend(std::iter::repeat_n(' ', width));
                                }
                                'G' => plain.push(' '),
                                'A' | 'B' | 'E' | 'F' | 'H' | 'd' | 'f' => plain.push('\n'),
                                _ => {}
                            }
                            break;
                        }
                        count.push(c);
                    }
                }
                // OSC and the other strings: up to BEL or ST.
                Some(']' | 'P' | '_' | '^') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next().is_some()) {
                            break;
                        }
                    }
                }
                // A charset choice has one more byte.
                Some('(' | ')' | '#') => {
                    chars.next();
                }
                _ => {}
            },
            '\n' | '\t' => plain.push(c),
            // Alone it redraws the line: what follows is not the same words.
            '\r' if chars.peek() != Some(&'\n') => plain.push('\n'),
            c if c.is_control() => {}
            c => plain.push(c),
        }
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_go_and_cursor_moves_keep_words_apart() {
        let raw = b"\x1b]0;title\x07\x1b[31mred\x1b[0m\x1b[1Cwords\r\n\x1b[2;1Hnext\x1b(B";

        let (text, cut) = plain_tail(raw);

        assert_eq!(text, "red words\n\nnext");
        assert!(!cut);
    }

    #[test]
    fn a_long_recording_keeps_its_tail_on_a_character_boundary() {
        let raw = "č".repeat(KEPT);

        let (text, cut) = plain_tail(raw.as_bytes());

        assert!(cut);
        assert!(text.len() <= KEPT && text.chars().all(|c| c == 'č'));
    }

    #[test]
    fn qa_cursor_moves_to_a_column_or_row_keep_words_apart() {
        for raw in [&b"one\x1b[10Gtwo"[..], b"one\x1b[3dtwo", b"one\x1b[Btwo"] {
            let (text, _) = plain_tail(raw);

            assert_ne!(text, "onetwo", "{raw:?}");
        }
    }

    #[test]
    fn a_redraw_from_the_start_of_the_line_is_its_own_line() {
        let (text, _) = plain_tail(b"one\rtwo\r\nthree\x1b[5;1fend\r");

        assert_eq!(text, "one\ntwo\nthree\nend\n");
    }
}
