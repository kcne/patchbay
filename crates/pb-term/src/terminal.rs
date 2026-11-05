//! One terminal's screen: an `alacritty_terminal::Term` fed bytes, read through a [`Frame`].

use std::cell::{Cell as Slot, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell as GridCell, Flags};
use alacritty_terminal::term::{Config, MIN_COLUMNS, MIN_SCREEN_LINES, Term, TermDamage};
use alacritty_terminal::vte::ansi::{
    Color, CursorShape as GridCursorShape, NamedColor, Processor, Rgb as GridRgb, Timeout,
};

use crate::frame::{
    Cell, Cursor, CursorShape, Frame, Rgb, Row, Underline, UnderlineStyle, block_rects,
};

/// The most bytes one [`Terminal::tick`] parses, so a flood cannot stall a frame.
pub(crate) const PARSE_CAP: usize = 1024 * 1024;

/// How long a synchronized update (DECSET 2026) may stay open: vte's own
/// `SYNC_UPDATE_TIMEOUT`, which it passes to `set_timeout` and does not export.
/// `the_sync_timeout_is_the_one_the_emulator_sets` fails if they drift apart.
const SYNC_TIMEOUT: Duration = Duration::from_millis(150);

/// alacritty_terminal's `Colors` indices for the default colours.
const FOREGROUND: usize = 256;
const BACKGROUND: usize = 257;
const CURSOR: usize = 258;

/// The grid and the pixel size of one cell (for the program's size queries).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridSize {
    pub columns: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl GridSize {
    /// As many whole cells as fit in `width` × `height` pixels, with cells of
    /// `cell_width` × `cell_height` from the font metrics.
    pub fn fit(width: f32, height: f32, cell_width: f32, cell_height: f32) -> Self {
        let count = |space: f32, cell: f32| {
            if cell > 0.0 {
                (space / cell).floor().clamp(0.0, f32::from(u16::MAX)) as u16
            } else {
                0
            }
        };
        let pixels = |cell: f32| cell.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        Self {
            columns: count(width, cell_width),
            rows: count(height, cell_height),
            cell_width: pixels(cell_width),
            cell_height: pixels(cell_height),
        }
        .clamped()
    }

    /// At least the smallest grid alacritty_terminal can print into: it leaves
    /// that clamp to its caller, and a 0×0 grid panics on the next character.
    fn clamped(self) -> Self {
        let at_least = |value: u16, least: usize| value.max(u16::try_from(least).unwrap_or(1));
        Self {
            columns: at_least(self.columns, MIN_COLUMNS),
            rows: at_least(self.rows, MIN_SCREEN_LINES),
            ..self
        }
    }
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        usize::from(self.rows)
    }

    fn screen_lines(&self) -> usize {
        usize::from(self.rows)
    }

    fn columns(&self) -> usize {
        usize::from(self.columns)
    }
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

/// What the emulator asked for while parsing, in the order it asked.
#[derive(Clone, Default)]
struct Requests(Rc<RefCell<VecDeque<Event>>>);

impl EventListener for Requests {
    fn send_event(&self, event: Event) {
        self.0.borrow_mut().push_back(event);
    }
}

/// vte's synchronized-update timer without a clock: it only remembers how long
/// the update may last; [`Terminal::tick`] starts the count from the caller's `now`.
#[derive(Default)]
struct SyncClock {
    open: Slot<bool>,
    /// Asked for by the program, not yet counted from a `now`.
    requested: Slot<Option<Duration>>,
    deadline: Slot<Option<Instant>>,
}

impl Timeout for SyncClock {
    fn set_timeout(&mut self, duration: Duration) {
        self.open.set(true);
        self.requested.set(Some(duration));
        self.deadline.set(None);
    }

    fn clear_timeout(&mut self) {
        self.open.set(false);
        self.requested.set(None);
        self.deadline.set(None);
    }

    fn pending_timeout(&self) -> bool {
        self.open.get()
    }
}

/// The theme's palette as 8-bit colours.
#[derive(Debug, Clone)]
struct Palette {
    ansi: [Rgb; 16],
    foreground: Rgb,
    background: Rgb,
    cursor: Rgb,
    cursor_text: Rgb,
}

impl Palette {
    fn new(theme: &pb_theme::Terminal) -> Self {
        Self {
            ansi: theme.ansi.map(Rgb::from_hsla),
            foreground: Rgb::from_hsla(theme.foreground),
            background: Rgb::from_hsla(theme.background),
            cursor: Rgb::from_hsla(theme.cursor),
            cursor_text: Rgb::from_hsla(theme.cursor_text),
        }
    }

    /// The colour of an alacritty colour index, before any program override.
    fn indexed(&self, index: usize) -> Rgb {
        match index {
            0..=15 => self.ansi[index],
            16..=231 => {
                let level = |n: usize| if n == 0 { 0 } else { (55 + 40 * n) as u8 };
                let cube = index - 16;
                Rgb(level(cube / 36), level(cube / 6 % 6), level(cube % 6))
            }
            232..=255 => {
                let grey = (8 + 10 * (index - 232)) as u8;
                Rgb(grey, grey, grey)
            }
            BACKGROUND => self.background,
            CURSOR => self.cursor,
            // Dim black..white (259..=266) look like their normal colours; the
            // drawer fades a faint cell.
            259..=266 => self.ansi[index - 259],
            _ => self.foreground,
        }
    }
}

/// A place in the terminal's grid, scroll-independent: row 0 is the top of the
/// live screen and history rows are negative.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub row: i32,
    pub column: u16,
}

/// How a selection grows: by cell, by word, by line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SelectionKind {
    Simple,
    Word,
    Line,
}

/// A link in the output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub uri: String,
    /// Only web and mail links open; the agent's output is untrusted.
    pub openable: bool,
}

/// One terminal's screen.
pub struct Terminal {
    term: Term<Requests>,
    parser: Processor<SyncClock>,
    requests: Requests,
    pending: Vec<u8>,
    palette: Palette,
    size: GridSize,
    output: Output,
    frame: Frame,
    /// Every row must be rebuilt: the first frame, a resize, a new palette.
    all_dirty: bool,
    rebuilt: Vec<usize>,
}

impl Terminal {
    /// A screen of `size` coloured by `palette`; replies go out on `output`.
    pub fn new(size: GridSize, palette: &pb_theme::Terminal, output: Output) -> Self {
        let size = size.clamped();
        let requests = Requests::default();
        let term = Term::new(Config::default(), &size, requests.clone());
        let palette = Palette::new(palette);
        let frame = Frame {
            columns: size.columns,
            rows: Vec::new(),
            background: palette.background,
            foreground: palette.foreground,
            cursor: None,
            scrollbar: None,
        };
        Self {
            term,
            parser: Processor::new(),
            requests,
            pending: Vec::new(),
            palette,
            size,
            output,
            frame,
            all_dirty: true,
            rebuilt: Vec::new(),
        }
    }

    /// Queues bytes from the program; they are parsed on the next [`tick`](Self::tick).
    pub fn feed(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
    }

    /// Parses queued bytes up to [`PARSE_CAP`] and ends a synchronized update
    /// that outlived [`sync_timeout`](Self::sync_timeout). `now` comes from the caller.
    pub fn tick(&mut self, now: Instant) {
        let take = self.pending.len().min(PARSE_CAP);
        let chunk: Vec<u8> = self.pending.drain(..take).collect();
        self.parser.advance(&mut self.term, &chunk);

        let clock = self.parser.sync_timeout();
        if let Some(window) = clock.requested.take() {
            clock.deadline.set(Some(now + window));
        }
        if clock.deadline.get().is_some_and(|deadline| deadline <= now) {
            self.parser.stop_sync(&mut self.term);
        }
        self.answer_requests();
    }

    /// How long a synchronized update may stay open.
    pub fn sync_timeout() -> Duration {
        SYNC_TIMEOUT
    }

    /// Bytes fed but not yet parsed.
    #[cfg(test)]
    pub(crate) fn pending_bytes(&self) -> usize {
        self.pending.len()
    }

    /// The grid size in use, after the clamp.
    pub fn size(&self) -> GridSize {
        self.size
    }

    /// A new grid size; below alacritty's minimum it keeps the minimum.
    pub fn resize(&mut self, size: GridSize) {
        let size = size.clamped();
        self.size = size;
        self.term.resize(size);
        self.all_dirty = true;
    }

    /// Colours the screen with another theme's palette.
    pub fn set_palette(&mut self, palette: &pb_theme::Terminal) {
        self.palette = Palette::new(palette);
        self.all_dirty = true;
    }

    /// What to paint; only rows the program changed are rebuilt.
    pub fn frame(&mut self) -> &Frame {
        let rows = self.term.screen_lines();
        // Ask even when every row is rebuilt: it moves the emulator's cursor
        // bookkeeping on, so the next frame does not see a stale cursor row.
        let reported: Vec<usize> = match self.term.damage() {
            TermDamage::Full => (0..rows).collect(),
            TermDamage::Partial(lines) => lines.map(|bounds| bounds.line).collect(),
        };
        let damaged = if self.all_dirty || self.frame.rows.len() != rows {
            (0..rows).collect()
        } else {
            reported
        };
        self.term.reset_damage();
        self.all_dirty = false;

        self.frame.rows.resize_with(rows, Row::default);
        for &line in &damaged {
            self.frame.rows[line] = self.build_row(line);
        }
        self.rebuilt = damaged;

        self.frame.columns = self.size.columns;
        self.frame.foreground = self.color_at(FOREGROUND);
        self.frame.background = self.color_at(BACKGROUND);
        self.frame.cursor = self.build_cursor();
        &self.frame
    }

    /// Starts a selection at `point`.
    pub fn select_start(&mut self, _point: Point, _kind: SelectionKind) {
        todo!()
    }

    /// Moves the selection's end.
    pub fn select_to(&mut self, _point: Point) {
        todo!()
    }

    /// Drops the selection.
    pub fn clear_selection(&mut self) {
        todo!()
    }

    /// The selected text, None when nothing is selected.
    pub fn selection_text(&self) -> Option<String> {
        todo!()
    }

    /// Scrolls the view back (positive) or forward; clamped; none on the alternate screen.
    pub fn scroll(&mut self, _lines: i32) {
        todo!()
    }

    /// The link under `point`, if any.
    pub fn link_at(&self, _point: Point) -> Option<Link> {
        todo!()
    }

    /// Marks the link under `point` (or none) as hovered, so the frame underlines it.
    pub fn set_link_hover(&mut self, _point: Option<Point>) {
        todo!()
    }

    /// The rows the last [`frame`](Self::frame) call rebuilt.
    #[cfg(test)]
    pub(crate) fn rebuilt_rows(&self) -> &[usize] {
        &self.rebuilt
    }

    /// Sends what the emulator asked for to the PTY, in the order it asked.
    fn answer_requests(&mut self) {
        let asked: Vec<Event> = self.requests.0.borrow_mut().drain(..).collect();
        for event in asked {
            let reply = match event {
                Event::PtyWrite(text) => text,
                Event::ColorRequest(index, format) => {
                    let Rgb(r, g, b) = self.color_at(index);
                    format(GridRgb { r, g, b })
                }
                Event::TextAreaSizeRequest(format) => format(WindowSize {
                    num_lines: self.size.rows,
                    num_cols: self.size.columns,
                    cell_width: self.size.cell_width,
                    cell_height: self.size.cell_height,
                }),
                _ => continue,
            };
            // A closed receiver means nobody listens any more; nothing to do.
            let _ = self.output.0.send(reply.into_bytes());
        }
    }

    /// A palette entry, unless the program overrode it (OSC 4, 10, 11, 12).
    fn color_at(&self, index: usize) -> Rgb {
        match self.term.colors()[index] {
            Some(GridRgb { r, g, b }) => Rgb(r, g, b),
            None => self.palette.indexed(index),
        }
    }

    fn resolve(&self, color: Color) -> Rgb {
        match color {
            Color::Spec(GridRgb { r, g, b }) => Rgb(r, g, b),
            Color::Indexed(index) => self.color_at(usize::from(index)),
            Color::Named(name) => self.color_at(name as usize),
        }
    }

    fn build_row(&self, line: usize) -> Row {
        let grid_row = &self.term.grid()[Line(line as i32)];
        let cells = (0..usize::from(self.size.columns))
            .filter_map(|column| self.build_cell(column, &grid_row[Column(column)]))
            .collect();
        Row { cells }
    }

    /// None for a spacer and for a blank cell with nothing to paint.
    fn build_cell(&self, column: usize, cell: &GridCell) -> Option<Cell> {
        let flags = cell.flags;
        if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            return None;
        }
        let mut foreground = self.resolve(cell.fg);
        let mut background = match cell.bg {
            Color::Named(NamedColor::Background) => None,
            other => Some(self.resolve(other)),
        };
        if flags.contains(Flags::INVERSE) {
            let text_color = foreground;
            foreground = background.unwrap_or_else(|| self.color_at(BACKGROUND));
            background = Some(text_color);
        }
        let underline = underline_style(flags).map(|style| Underline {
            style,
            color: cell
                .underline_color()
                .map_or(foreground, |c| self.resolve(c)),
        });
        let strikeout = flags.contains(Flags::STRIKEOUT);

        let mut text = String::new();
        let mut blocks = Vec::new();
        if !flags.contains(Flags::HIDDEN) {
            if cell.c != ' ' {
                text.push(cell.c);
                text.extend(cell.zerowidth().unwrap_or_default());
            }
            blocks = block_rects(cell.c).unwrap_or_default();
        }
        if text.is_empty() && background.is_none() && underline.is_none() && !strikeout {
            return None;
        }
        Some(Cell {
            column: column as u16,
            width: if flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            },
            text,
            foreground,
            background,
            bold: flags.contains(Flags::BOLD),
            italic: flags.contains(Flags::ITALIC),
            faint: flags.contains(Flags::DIM),
            strikeout,
            underline,
            selected: false,
            link: false,
            blocks,
        })
    }

    fn build_cursor(&self) -> Option<Cursor> {
        let cursor = self.term.renderable_content().cursor;
        let shape = match cursor.shape {
            GridCursorShape::Block => CursorShape::Block,
            GridCursorShape::Underline => CursorShape::Underline,
            GridCursorShape::Beam => CursorShape::Bar,
            GridCursorShape::HollowBlock => CursorShape::HollowBlock,
            GridCursorShape::Hidden => return None,
        };
        let row = u16::try_from(cursor.point.line.0).ok()?;
        // On a wide glyph, or on its spacer, the cursor covers the whole glyph.
        let mut column = cursor.point.column.0;
        let flags = self.term.grid()[cursor.point].flags;
        if flags.contains(Flags::WIDE_CHAR_SPACER) && column > 0 {
            column -= 1;
        }
        let wide = flags.intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER);
        Some(Cursor {
            column: column as u16,
            row,
            width: if wide { 2 } else { 1 },
            shape,
            color: self.color_at(CURSOR),
            text: self.palette.cursor_text,
        })
    }
}

fn underline_style(flags: Flags) -> Option<UnderlineStyle> {
    if flags.contains(Flags::UNDERCURL) {
        Some(UnderlineStyle::Curly)
    } else if flags.contains(Flags::DOUBLE_UNDERLINE) {
        Some(UnderlineStyle::Double)
    } else if flags.contains(Flags::DOTTED_UNDERLINE) {
        Some(UnderlineStyle::Dotted)
    } else if flags.contains(Flags::DASHED_UNDERLINE) {
        Some(UnderlineStyle::Dashed)
    } else if flags.contains(Flags::UNDERLINE) {
        Some(UnderlineStyle::Single)
    } else {
        None
    }
}
