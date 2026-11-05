//! alacritty_terminal state drawn as a GPUI element.

mod frame;
mod terminal;
mod view;

pub use frame::{
    BlockRect, Cell, Cursor, CursorShape, Frame, Rgb, Row, Scrollbar, Underline, UnderlineStyle,
};
pub use terminal::{
    GridSize, Link, Output, OutputReceiver, Point, SelectionKind, Terminal, output,
};
pub use view::{TerminalPane, TerminalView, cell_size, fit_grid};

#[cfg(test)]
use frame::block_rects;
#[cfg(test)]
use terminal::PARSE_CAP;

#[cfg(test)]
mod tests;
