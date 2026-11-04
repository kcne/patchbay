//! alacritty_terminal state drawn as a GPUI element.

mod frame;
mod terminal;

pub use frame::{
    BlockRect, Cell, Cursor, CursorShape, Frame, Rgb, Row, Underline, UnderlineStyle, block_rects,
};
pub use terminal::{GridSize, Output, OutputReceiver, PARSE_CAP, Terminal, output};

#[cfg(test)]
mod tests;
