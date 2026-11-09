//! alacritty_terminal state drawn as a GPUI element.

mod frame;
mod input;
mod terminal;
mod view;

pub use frame::{
    BlockRect, Cell, Cursor, CursorShape, Frame, Preedit, Rgb, Row, Scrollbar, Underline,
    UnderlineStyle,
};
pub use input::{Key, KeyCode, KeyKind, Mods, MouseAction, MouseButton, MouseReport};
pub use terminal::{GridSize, Output, OutputReceiver, Point, SelectionKind, Terminal, output};
pub use view::{TerminalPane, TerminalView, cell_size, fit_grid};

#[cfg(test)]
use frame::block_rects;
#[cfg(test)]
use terminal::{Link, PARSE_CAP};

#[cfg(test)]
mod tests;
