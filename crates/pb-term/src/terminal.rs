//! One terminal's screen: an `alacritty_terminal::Term` fed bytes, read through a [`Frame`].

use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::frame::Frame;

/// The most bytes one [`Terminal::tick`] parses, so a flood cannot stall a frame.
pub const PARSE_CAP: usize = 1024 * 1024;

/// The grid and the pixel size of one cell (for the program's size queries).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridSize {
    pub columns: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

/// The sending end of the terminal's bytes for the PTY: replies now, keys later.
#[derive(Debug, Clone)]
pub struct Output(mpsc::Sender<Vec<u8>>);

/// The receiving end: what to write to the PTY, in order.
#[derive(Debug)]
pub struct OutputReceiver(mpsc::Receiver<Vec<u8>>);

impl OutputReceiver {
    /// Everything sent so far, without waiting.
    pub fn try_iter(&self) -> impl Iterator<Item = Vec<u8>> + '_ {
        self.0.try_iter()
    }
}

/// One ordered stream of bytes for the PTY.
pub fn output() -> (Output, OutputReceiver) {
    let (sender, receiver) = mpsc::channel();
    (Output(sender), OutputReceiver(receiver))
}

/// One terminal's screen.
pub struct Terminal {}

impl Terminal {
    /// A screen of `size` coloured by `palette`; replies go out on `output`.
    pub fn new(size: GridSize, palette: &pb_theme::Terminal, output: Output) -> Self {
        let _ = (size, palette, output);
        todo!()
    }

    /// Queues bytes from the program; they are parsed on the next [`tick`](Self::tick).
    pub fn feed(&mut self, bytes: &[u8]) {
        let _ = bytes;
        todo!()
    }

    /// Parses queued bytes up to [`PARSE_CAP`] and ends a synchronized update
    /// that outlived [`sync_timeout`](Self::sync_timeout). `now` comes from the caller.
    pub fn tick(&mut self, now: Instant) {
        let _ = now;
        todo!()
    }

    /// How long a synchronized update may stay open.
    pub fn sync_timeout() -> Duration {
        todo!()
    }

    /// Bytes fed but not yet parsed.
    pub fn pending_bytes(&self) -> usize {
        todo!()
    }

    pub fn resize(&mut self, size: GridSize) {
        let _ = size;
        todo!()
    }

    /// Colours the screen with another theme's palette.
    pub fn set_palette(&mut self, palette: &pb_theme::Terminal) {
        let _ = palette;
        todo!()
    }

    /// What to paint; only rows the program changed are rebuilt.
    pub fn frame(&mut self) -> &Frame {
        todo!()
    }

    /// The rows the last [`frame`](Self::frame) call rebuilt.
    pub fn rebuilt_rows(&self) -> &[usize] {
        todo!()
    }
}
