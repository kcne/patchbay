//! What the drawer paints: the screen as rows of cells, colours already resolved.
//! The drawer reads only this, so the emulator behind it can change.

use gpui::Hsla;

/// A colour as 8-bit red, green, blue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// The nearest 8-bit colour of a theme colour.
    pub fn from_hsla(color: Hsla) -> Self {
        let c = gpui::Rgba::from(color);
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        Self(byte(c.r), byte(c.g), byte(c.b))
    }

    /// The same colour for the drawer.
    pub fn to_hsla(self) -> Hsla {
        gpui::rgb((u32::from(self.0) << 16) | (u32::from(self.1) << 8) | u32::from(self.2)).into()
    }
}

/// How an underline is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UnderlineStyle {
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

/// An underline and its colour (SGR 58, else the text colour).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Underline {
    pub style: UnderlineStyle,
    pub color: Rgb,
}

/// A filled part of a cell, as fractions of the cell (U+2580–259F are drawn
/// this way so they meet the next cell without a seam).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlockRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// 1.0 is solid; the shade blocks are 0.25, 0.5 and 0.75.
    pub alpha: f32,
}

/// One cell worth drawing. A wide glyph is one cell of `width` 2; its spacer is
/// left out. Blank cells with nothing to paint are left out too.
#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub column: u16,
    pub width: u8,
    pub text: String,
    pub foreground: Rgb,
    /// None for the terminal's own background.
    pub background: Option<Rgb>,
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub strikeout: bool,
    pub underline: Option<Underline>,
    /// Inside the selection (colours already swapped for `term-selection`).
    pub selected: bool,
    /// Part of the link under the pointer while ⌘ is held (underlined).
    pub link: bool,
    /// Geometry replacing the glyph; empty for ordinary text.
    pub blocks: Vec<BlockRect>,
}

/// One screen row.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Row {
    pub cells: Vec<Cell>,
}

impl Row {
    /// The row's text, blanks as spaces, without trailing blanks.
    pub fn text(&self) -> String {
        let mut text = String::new();
        let mut column = 0;
        for cell in &self.cells {
            while column < usize::from(cell.column) {
                text.push(' ');
                column += 1;
            }
            if cell.text.is_empty() {
                text.push(' ');
            } else {
                text.push_str(&cell.text);
            }
            column += usize::from(cell.width);
        }
        text.trim_end().to_owned()
    }
}

/// The cursor's shape, from DECSCUSR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
    HollowBlock,
}

/// A visible cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub column: u16,
    pub row: u16,
    /// 2 on a wide glyph, so the cursor covers all of it.
    pub width: u8,
    pub shape: CursorShape,
    pub color: Rgb,
    /// The colour of the glyph under a block cursor (`term-cursor-text`).
    pub text: Rgb,
}

/// The whole screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub columns: u16,
    pub rows: Vec<Row>,
    pub background: Rgb,
    pub foreground: Rgb,
    /// None when the program hid it.
    pub cursor: Option<Cursor>,
    /// How far, as a part of a line, the rows are drawn below their place while a
    /// trackpad scrolls between two lines; 0 on a whole line.
    pub shift: f32,
    /// The row that comes into view at the top while `shift` is not 0.
    pub above: Option<Row>,
    /// None when there is no history to scroll through.
    pub scrollbar: Option<Scrollbar>,
    /// Text an input method is composing; never sent to the program.
    pub preedit: Option<Preedit>,
}

impl Frame {
    /// How far, as a part of a line, `preedit` is drawn below its place: with the rows,
    /// but not on the last one, where it would be cut off.
    pub(crate) fn preedit_shift(&self, preedit: &Preedit) -> f32 {
        if usize::from(preedit.row) + 1 >= self.rows.len() {
            0.0
        } else {
            self.shift
        }
    }
}

/// Text an input method is composing, and the cell it is drawn at: where the program's
/// cursor is, even when the program hid it (Claude Code and every full-screen program do).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preedit {
    pub text: String,
    pub column: u16,
    /// A view row: 0 is the top of what is on screen.
    pub row: u16,
}

/// Where the view sits in the history, for the scrollbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scrollbar {
    /// Lines scrolled back from the bottom; 0 is the live screen.
    pub offset: usize,
    /// Lines of history above the live screen.
    pub history: usize,
    /// Lines on screen.
    pub rows: usize,
}

/// The parts of a cell that U+2580–259F fill, or None for any other character.
pub(crate) fn block_rects(character: char) -> Option<Vec<BlockRect>> {
    let rect = |x, y, width, height| BlockRect {
        x,
        y,
        width,
        height,
        alpha: 1.0,
    };
    let shade = |alpha| BlockRect {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
        alpha,
    };
    let eighths = |n: u32| n as f32 / 8.0;
    // Quadrants as (upper left, upper right, lower left, lower right).
    let quadrants = |parts: [bool; 4]| {
        let corners = [(0.0, 0.0), (0.5, 0.0), (0.0, 0.5), (0.5, 0.5)];
        corners
            .iter()
            .zip(parts)
            .filter(|(_, on)| *on)
            .map(|((x, y), _)| rect(*x, *y, 0.5, 0.5))
            .collect()
    };
    let code = u32::from(character);
    Some(match code {
        0x2580 => vec![rect(0.0, 0.0, 1.0, 0.5)],
        0x2581..=0x2588 => {
            let height = eighths(code - 0x2580);
            vec![rect(0.0, 1.0 - height, 1.0, height)]
        }
        0x2589..=0x258F => vec![rect(0.0, 0.0, eighths(0x2590 - code), 1.0)],
        0x2590 => vec![rect(0.5, 0.0, 0.5, 1.0)],
        0x2591 => vec![shade(0.25)],
        0x2592 => vec![shade(0.5)],
        0x2593 => vec![shade(0.75)],
        0x2594 => vec![rect(0.0, 0.0, 1.0, eighths(1))],
        0x2595 => vec![rect(eighths(7), 0.0, eighths(1), 1.0)],
        0x2596 => quadrants([false, false, true, false]),
        0x2597 => quadrants([false, false, false, true]),
        0x2598 => quadrants([true, false, false, false]),
        0x2599 => quadrants([true, false, true, true]),
        0x259A => quadrants([true, false, false, true]),
        0x259B => quadrants([true, true, true, false]),
        0x259C => quadrants([true, true, false, true]),
        0x259D => quadrants([false, true, false, false]),
        0x259E => quadrants([false, true, true, false]),
        0x259F => quadrants([false, true, true, true]),
        _ => return None,
    })
}
