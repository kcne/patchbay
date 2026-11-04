//! alacritty_terminal state drawn as a GPUI element.

mod frame;
mod terminal;
mod view;

pub use frame::{
    BlockRect, Cell, Cursor, CursorShape, Frame, Rgb, Row, Underline, UnderlineStyle, block_rects,
};
pub use terminal::{GridSize, Output, OutputReceiver, PARSE_CAP, Terminal, output};
pub use view::{TerminalView, cell_size};

#[cfg(test)]
mod tests;
