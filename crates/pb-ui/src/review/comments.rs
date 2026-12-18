//! The comments on a review's lines, pending until one answer sends them.

use std::collections::BTreeMap;

use pb_proto::RunKey;

use super::diff::Side;

/// The line a comment is on. The order of the fields is the order the comments
/// are sent in: file, then line.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Anchor {
    pub file: String,
    pub line: u32,
    pub side: Side,
    /// The run whose diff the line is of; none for the phase's. Line numbers
    /// differ from one diff to the next.
    pub diff: Option<RunKey>,
}

/// A review's comments by their line. An empty one is a field still to type in.
pub(crate) type Comments = BTreeMap<Anchor, String>;

impl Anchor {
    /// `path:line`, saying so when the line is one the diff removed.
    pub(crate) fn heading(&self) -> String {
        let removed = match self.side {
            Side::Old => " (removed)",
            Side::New => "",
        };
        format!("{}:{}{removed}", self.file, self.line)
    }

    /// Names the line's elements: `new-12`.
    pub(crate) fn slug(&self) -> String {
        slug(self.side, self.line)
    }
}

pub(crate) fn slug(side: Side, line: u32) -> String {
    match side {
        Side::Old => format!("old-{line}"),
        Side::New => format!("new-{line}"),
    }
}

/// The comments that say something.
pub(crate) fn written(comments: &Comments) -> impl Iterator<Item = (&Anchor, &str)> {
    comments
        .iter()
        .map(|(anchor, text)| (anchor, text.trim()))
        .filter(|(_, text)| !text.is_empty())
}

/// What the answer says: each comment under its line, then the overall note.
pub(crate) fn message(comments: &Comments, note: &str) -> String {
    let mut blocks: Vec<String> = written(comments)
        .map(|(anchor, text)| format!("{}\n{text}", anchor.heading()))
        .collect();
    if !note.trim().is_empty() {
        blocks.push(note.trim().to_string());
    }
    blocks.join("\n\n")
}
