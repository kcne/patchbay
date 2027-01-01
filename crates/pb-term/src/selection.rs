//! The selection: where it began and ends, followed through output by tracked
//! references, and grown by cell, word or line.

use libghostty_vt::error::Result;
use libghostty_vt::fmt::{Format, Formatter};
use libghostty_vt::grid_ref::TrackedGridRef;
use libghostty_vt::point::Space;
use libghostty_vt::screen::Screen;

use crate::screen::{self, At, Vt};

/// What ends a word, besides blanks (Alacritty's semantic escape characters).
const WORD_BOUNDARIES: [char; 18] = [
    '\0', ' ', '\t', ',', '│', '`', '|', ':', '"', '\'', '(', ')', '[', ']', '{', '}', '<', '>',
];

/// How a selection grows: by cell, by word, by line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SelectionKind {
    Simple,
    Word,
    Line,
}

/// A selection the person is making or has made.
pub(crate) struct Held {
    anchor: TrackedGridRef<'static>,
    end: TrackedGridRef<'static>,
    kind: SelectionKind,
    /// The screen it was made on: the other one has other text.
    screen: Screen,
    /// The selected text when the selection was made: output that changes it drops the
    /// selection.
    text: Option<String>,
}

impl Held {
    /// A selection that begins and ends at `at`.
    pub(crate) fn start(vt: &mut Vt, at: At, kind: SelectionKind) -> Result<Self> {
        let mut held = Self {
            anchor: vt.track_grid_ref(screen::point(at))?,
            end: vt.track_grid_ref(screen::point(at))?,
            kind,
            screen: vt.active_screen()?,
            text: None,
        };
        held.install(vt)?;
        held.text = text(vt, kind);
        Ok(held)
    }

    pub(crate) fn kind(&self) -> SelectionKind {
        self.kind
    }

    /// Moves the end (a drag, or shift-click).
    pub(crate) fn extend(&mut self, vt: &mut Vt, at: At) -> Result<()> {
        self.end.set(vt, screen::point(at))?;
        self.install(vt)?;
        self.text = text(vt, self.kind);
        Ok(())
    }

    /// After output or a resize moved the grid: selects the same cells again. False: they
    /// are gone or hold other text, so the selection is over.
    pub(crate) fn follow(&mut self, vt: &mut Vt) -> bool {
        vt.active_screen().is_ok_and(|now| now == self.screen)
            && self.install(vt).is_ok()
            && text(vt, self.kind) == self.text
    }

    /// Hands the terminal the cells between the two ends; none for a click without a drag.
    fn install(&mut self, vt: &mut Vt) -> Result<()> {
        let (Some(anchor), Some(end)) = (
            self.anchor.point(Space::Screen)?,
            self.end.point(Space::Screen)?,
        ) else {
            return Err(libghostty_vt::Error::InvalidValue);
        };
        let (anchor, end) = ((anchor.y, anchor.x), (end.y, end.x));
        let (mut first, mut last) = (anchor.min(end), anchor.max(end));
        match self.kind {
            SelectionKind::Simple if first == last => {
                vt.set_selection(None)?;
                return Ok(());
            }
            SelectionKind::Simple => {}
            SelectionKind::Word => {
                first = word(vt, first)?.0;
                last = word(vt, last)?.1;
            }
            SelectionKind::Line => {
                let bottom = u32::try_from(vt.total_rows()?.saturating_sub(1)).unwrap_or(u32::MAX);
                first = (screen::logical_line(vt, first.0, bottom).0, 0);
                last = (
                    screen::logical_line(vt, last.0, bottom).1,
                    vt.cols()?.saturating_sub(1),
                );
            }
        }
        let selection = vt.select(
            vt.grid_ref(screen::point(first))?,
            vt.grid_ref(screen::point(last))?,
            false,
        );
        vt.set_selection(Some(selection))?;
        Ok(())
    }
}

/// The first and last cell of the word at `at`; `at` itself where there is none.
fn word(vt: &Vt, at: At) -> Result<(At, At)> {
    let cell = vt.grid_ref(screen::point(at))?;
    let word = vt
        .select_word(cell)
        .with_boundary_codepoints(&WORD_BOUNDARIES)
        .finish()?;
    let Some(word) = word else {
        return Ok((at, at));
    };
    let place = |cell| {
        let point = vt.point_from_grid_ref(cell, Space::Screen)?;
        Ok::<At, libghostty_vt::Error>(point.map_or(at, |p| (p.y, p.x)))
    };
    let (start, end) = (place(word.start())?, place(word.end())?);
    Ok((start.min(end), start.max(end)))
}

/// The selected text, None when nothing is selected.
pub(crate) fn text(vt: &Vt, kind: SelectionKind) -> Option<String> {
    let selection = vt.selection().ok()??;
    let mut formatter = Formatter::new(vt).ok()?;
    formatter
        .set_format(Format::Plain)
        .ok()?
        .set_unwrap(true)
        .ok()?
        .set_trim(true)
        .ok()?
        .set_selection(Some(selection))
        .ok()?;
    let bytes = formatter.format_alloc(None).ok()?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if kind == SelectionKind::Line {
        // A selected line ends in its line break, as when lines are pasted one after another.
        text.push('\n');
    } else {
        // Blank lines under the text add none: pasted into a shell, it would run the command.
        text.truncate(text.trim_end_matches('\n').len());
    }
    (!text.is_empty()).then_some(text)
}
