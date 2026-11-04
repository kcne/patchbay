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
    pub shape: CursorShape,
    pub color: Rgb,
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
}

/// The parts of a cell that U+2580–259F fill, or None for any other character.
pub fn block_rects(character: char) -> Option<Vec<BlockRect>> {
    let _ = character;
    todo!()
}
