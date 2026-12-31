//! libghostty-vt state drawn as a GPUI element.

mod frame;
mod input;
mod links;
mod screen;
mod selection;
mod terminal;
mod view;

pub use frame::{
    BlockRect, Cell, Cursor, CursorShape, Frame, Preedit, Rgb, Row, Scrollbar, Underline,
    UnderlineStyle,
};
pub use input::{Key, KeyCode, KeyKind, Mods, MouseAction, MouseButton, MouseReport};
pub use selection::SelectionKind;
pub use terminal::{GridSize, Output, OutputReceiver, Point, Terminal, output};
pub use view::{TerminalPane, TerminalView, cell_size, fit_grid};

#[cfg(test)]
use frame::block_rects;
#[cfg(test)]
use links::Link;
#[cfg(test)]
use terminal::PARSE_CAP;

#[cfg(test)]
mod tests;
