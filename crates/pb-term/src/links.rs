//! Links in the output: the cells an OSC 8 link or a plain address covers.

use crate::screen::{self, At, Vt};

/// A link in the output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Link {
    pub(crate) uri: String,
    /// Only web and mail links open; the agent's output is untrusted.
    pub(crate) openable: bool,
}

/// The schemes an address in plain text starts with (Alacritty's URL hint).
const SCHEMES: [&str; 13] = [
    "ipfs:",
    "ipns:",
    "magnet:",
    "mailto:",
    "gemini://",
    "gopher://",
    "https://",
    "http://",
    "news:",
    "file:",
    "git://",
    "ssh:",
    "ftp://",
];

/// A link and the first and last cell it covers.
pub(crate) struct LinkSpan {
    pub(crate) link: Link,
    first: At,
    last: At,
}

impl LinkSpan {
    fn new(uri: String, first: At, last: At) -> Self {
        Self {
            link: Link {
                openable: is_openable(&uri),
                uri,
            },
            first,
            last,
        }
    }

    /// Whether `at` is between the first and last cell, in reading order.
    pub(crate) fn covers(&self, at: At) -> bool {
        self.first <= at && at <= self.last
    }

    /// The link on the cell `at`, in a grid `columns` wide whose last line is `bottom`.
    pub(crate) fn find(vt: &Vt, mut at: At, columns: u16, bottom: u32) -> Option<Self> {
        if screen::char_at(vt, at).is_none() && at.1 > 0 {
            at.1 -= 1;
        }
        match screen::hyperlink_at(vt, at) {
            Some(uri) => Some(Self::hyperlink(vt, uri, at, columns, bottom)),
            None => Self::address(vt, at, columns, bottom),
        }
    }

    /// An OSC 8 link: the run of cells that carry the same address.
    fn hyperlink(vt: &Vt, uri: String, at: At, columns: u16, bottom: u32) -> Self {
        let same = |cell: &At| screen::hyperlink_at(vt, *cell).as_ref() == Some(&uri);
        let right = columns.saturating_sub(1);
        let before = |(y, x): At| match x.checked_sub(1) {
            Some(x) => Some((y, x)),
            None => y.checked_sub(1).map(|y| (y, right)),
        };
        let after = |(y, x): At| {
            if x < right {
                Some((y, x + 1))
            } else {
                (y < bottom).then_some((y + 1, 0))
            }
        };
        let (mut first, mut last) = (at, at);
        while let Some(cell) = before(first).filter(same) {
            first = cell;
        }
        while let Some(cell) = after(last).filter(same) {
            last = cell;
        }
        Self::new(uri, first, last)
    }

    /// An address in the text of the wrapped line `at` is on.
    fn address(vt: &Vt, at: At, columns: u16, bottom: u32) -> Option<Self> {
        let (first, last) = screen::logical_line(vt, at.0, bottom);
        let (cells, text): (Vec<At>, Vec<char>) = (first..=last)
            .flat_map(|y| (0..columns).map(move |x| (y, x)))
            .filter_map(|cell| Some((cell, screen::char_at(vt, cell)?)))
            .unzip();
        let mut start = 0;
        while start < text.len() {
            let Some(length) = match_length(&text[start..]) else {
                start += 1;
                continue;
            };
            let end = start + length;
            if cells[start] > at {
                break;
            }
            if at <= cells[end - 1] {
                let address = &text[start..end];
                let kept = url_length(address)?;
                let uri = address[..kept].iter().collect();
                return (at <= cells[start + kept - 1])
                    .then(|| Self::new(uri, cells[start], cells[start + kept - 1]));
            }
            start = end;
        }
        None
    }
}

/// The length of the address `text` starts with: a scheme, then at least one character
/// that can be part of one.
fn match_length(text: &[char]) -> Option<usize> {
    let scheme = SCHEMES.iter().find(|scheme| {
        let mut at = text.iter();
        scheme.chars().all(|c| at.next() == Some(&c))
    })?;
    let part = |c: &&char| {
        !(c.is_control()
            || c.is_whitespace()
            || matches!(
                c,
                '<' | '>' | '"' | '{' | '|' | '}' | '^' | '⟨' | '⟩' | '`' | '\\'
            ))
    };
    let rest = text[scheme.len()..].iter().take_while(part).count();
    (rest > 0).then_some(scheme.len() + rest)
}

/// Only web and mail links open; `file:` or a custom scheme can launch an app.
fn is_openable(uri: &str) -> bool {
    let scheme = uri
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(scheme.as_str(), "http" | "https" | "mailto")
}

/// How much of a match is the address: sentence punctuation after it is not part of it,
/// nor is a closing bracket with no opening one inside (Alacritty's own post-processing).
/// None when only the scheme is left.
fn url_length(text: &[char]) -> Option<usize> {
    let scheme = text.iter().position(|c| *c == ':')? + 1;
    let scheme = scheme + text[scheme..].iter().take_while(|c| **c == '/').count();
    let mut end = text.len();
    while end > scheme {
        let last = text[end - 1];
        let opened = |open: char| text[..end].iter().filter(|c| **c == open).count();
        let trailing = matches!(last, '.' | ',' | ':' | ';' | '!' | '?' | '\'' | '(')
            || (last == ')' && opened('(') < opened(')'))
            || (last == ']' && opened('[') < opened(']'));
        if !trailing {
            break;
        }
        end -= 1;
    }
    (end > scheme).then_some(end)
}
