//! One terminal's screen: an `alacritty_terminal::Term` fed bytes, read through a [`Frame`].

use std::cell::{Cell as Slot, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::term::cell::{Cell as GridCell, Flags};
use alacritty_terminal::term::search::RegexSearch;
use alacritty_terminal::term::{Config, MIN_COLUMNS, MIN_SCREEN_LINES, Term, TermDamage, TermMode};
use alacritty_terminal::vte::ansi::{
    Color, CursorShape as GridCursorShape, NamedColor, Processor, Rgb as GridRgb, Timeout,
};

use crate::frame::{
    Cell, Cursor, CursorShape, Frame, Preedit, Rgb, Row, Scrollbar, Underline, UnderlineStyle,
    block_rects,
};
use crate::input::{Key, MouseAction, MouseButton, MouseReport, encode_key, encode_mouse};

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
    selection: Rgb,
    selection_text: Rgb,
    link: Rgb,
}

impl Palette {
    fn new(theme: &pb_theme::Terminal) -> Self {
        Self {
            ansi: theme.ansi.map(Rgb::from_hsla),
            foreground: Rgb::from_hsla(theme.foreground),
            background: Rgb::from_hsla(theme.background),
            cursor: Rgb::from_hsla(theme.cursor),
            cursor_text: Rgb::from_hsla(theme.cursor_text),
            selection: Rgb::from_hsla(theme.selection),
            selection_text: Rgb::from_hsla(theme.selection_fg),
            link: Rgb::from_hsla(theme.link),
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
pub(crate) struct Link {
    pub(crate) uri: String,
    /// Only web and mail links open; the agent's output is untrusted.
    pub(crate) openable: bool,
}

/// Alacritty's default URL hint regex: a known scheme, then anything up to a
/// space, a control character or a delimiter.
const URL_REGEX: &str = "(ipfs:|ipns:|magnet:|mailto:|gemini://|gopher://|https://|http://|news:|file:|git://|ssh:|ftp://)[^\u{0000}-\u{001F}\u{007F}-\u{009F}<>\"\\s{-}\\^⟨⟩`\\\\]+";

/// One terminal's screen.
pub struct Terminal {
    term: Term<Requests>,
    parser: Processor<SyncClock>,
    requests: Requests,
    pending: Vec<u8>,
    palette: Palette,
    size: GridSize,
    output: Output,
    title: Option<String>,
    frame: Frame,
    /// Every row must be rebuilt: the first frame, a resize, a new palette.
    all_dirty: bool,
    rebuilt: Vec<usize>,
    /// Where the selection began and how it grows; the selection is rebuilt from it on every move.
    anchor: Option<(Point, SelectionKind)>,
    /// The selected text when the selection was made: output that changes it drops the selection.
    selected_text: Option<String>,
    /// Where the pointer is while ⌘ is held, as a view row (0 is the top of the view) and column.
    hover: Option<(i32, u16)>,
    /// The link under the pointer while ⌘ is held: its first and last cell.
    hovered: Option<LinkSpan>,
    /// The URL regex, built on the first lookup.
    urls: Option<RegexSearch>,
    /// The last frame showed a selection, a link or scrolled-back history, so the next one
    /// rebuilds every row to drop them.
    decorated: bool,
    /// Output was parsed since the last frame.
    output_since_frame: bool,
    /// How far the view is between two lines, as a part of a line further back.
    shift: f32,
    /// Text an input method is composing, shown at the cursor.
    preedit: Option<String>,
    /// The owner hides the cursor, whatever the program asks.
    cursor_hidden: bool,
}

impl Terminal {
    /// A screen of `size` coloured by `palette`; replies go out on `output`.
    pub fn new(size: GridSize, palette: &pb_theme::Terminal, output: Output) -> Self {
        let size = size.clamped();
        let requests = Requests::default();
        // Claude Code asks for the kitty keyboard protocol (`CSI ? u`); off, it is never answered.
        let config = Config {
            kitty_keyboard: true,
            ..Config::default()
        };
        let term = Term::new(config, &size, requests.clone());
        let palette = Palette::new(palette);
        let frame = Frame {
            columns: size.columns,
            rows: Vec::new(),
            background: palette.background,
            foreground: palette.foreground,
            cursor: None,
            shift: 0.0,
            above: None,
            scrollbar: None,
            preedit: None,
        };
        Self {
            term,
            parser: Processor::new(),
            requests,
            pending: Vec::new(),
            palette,
            size,
            output,
            title: None,
            frame,
            all_dirty: true,
            rebuilt: Vec::new(),
            anchor: None,
            selected_text: None,
            hover: None,
            hovered: None,
            urls: None,
            cursor_hidden: false,
            decorated: false,
            output_since_frame: false,
            shift: 0.0,
            preedit: None,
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
        let anchor_line = self.anchor_line();
        self.parser.advance(&mut self.term, &chunk);
        if !chunk.is_empty() {
            self.follow_output(anchor_line);
            self.output_since_frame = true;
        }

        let clock = self.parser.sync_timeout();
        if let Some(window) = clock.requested.take() {
            clock.deadline.set(Some(now + window));
        }
        if clock.deadline.get().is_some_and(|deadline| deadline <= now) {
            self.parser.stop_sync(&mut self.term);
            self.output_since_frame = true;
        }
        // The alternate screen has no history to be part of a line into.
        if self.term.mode().contains(TermMode::ALT_SCREEN) {
            self.shift = 0.0;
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
        let anchor_line = self.anchor_line();
        self.term.resize(size);
        self.all_dirty = true;
        // The emulator moves the selection when the rows change and drops it
        // when the columns change; the anchor and hovered link follow.
        self.follow_output(anchor_line);
    }

    /// Draws no cursor while `hidden`, even one the program shows; a screen nobody types into
    /// hides it. Kept out of the byte stream, so it never cuts into a sequence the program sent.
    pub fn hide_cursor(&mut self, hidden: bool) {
        self.cursor_hidden = hidden;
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
        let offset = self.term.grid().display_offset();
        let selection = self
            .term
            .selection
            .as_ref()
            .and_then(|selection| selection.to_range(&self.term));
        // A click without a drag leaves an empty selection: nothing to paint.
        let decorated = offset != 0 || selection.is_some() || self.hovered.is_some();
        // A selection, a hovered link or scrolled-back history are not in the emulator's
        // damage, so output under them (and their going) rebuilds every row. A view that
        // only moved by a part of a line keeps the rows it has.
        let output = std::mem::take(&mut self.output_since_frame);
        let full = self.all_dirty
            || self.frame.rows.len() != rows
            || (decorated && output)
            || (self.decorated && !decorated);
        let damaged = if full { (0..rows).collect() } else { reported };
        self.term.reset_damage();
        self.all_dirty = false;
        self.decorated = decorated;

        self.frame.rows.resize_with(rows, Row::default);
        for &line in &damaged {
            let grid_line = Line(line as i32 - offset as i32);
            self.frame.rows[line] = self.build_row(grid_line, selection);
        }
        self.rebuilt = damaged;

        self.frame.shift = self.shift();
        if self.frame.shift == 0.0 {
            self.frame.above = None;
        } else if full || output || self.frame.above.is_none() {
            let grid_line = Line(-(offset as i32) - 1);
            self.frame.above = Some(self.build_row(grid_line, selection));
        }

        self.frame.columns = self.size.columns;
        self.frame.foreground = self.color_at(FOREGROUND);
        self.frame.background = self.color_at(BACKGROUND);
        self.frame.cursor = if self.cursor_hidden {
            None
        } else {
            self.build_cursor(offset)
        };
        self.frame.preedit = self.build_preedit(offset);
        let history = self.term.history_size();
        self.frame.scrollbar = (history > 0).then_some(Scrollbar {
            offset,
            history,
            rows,
        });
        &self.frame
    }

    /// The grid point under screen row `row` (0 is the top of the view) and `column`,
    /// whatever the view is scrolled to.
    pub(crate) fn view_point(&self, row: i32, column: u16) -> Point {
        let offset = self.term.grid().display_offset();
        let last_column = self.size.columns.saturating_sub(1);
        Point {
            row: row - i32::try_from(offset).unwrap_or(0),
            column: column.min(last_column),
        }
    }

    /// Starts a selection at `point`. A plain click selects nothing until
    /// [`select_to`](Self::select_to) moves the end; a word or a line is selected at once.
    pub fn select_start(&mut self, point: Point, kind: SelectionKind) {
        self.anchor = Some((point, kind));
        self.select_between(point, point);
    }

    /// Moves the selection's end (a drag, or shift-click).
    pub fn select_to(&mut self, point: Point) {
        if let Some((anchor, _)) = self.anchor {
            self.select_between(anchor, point);
        }
    }

    /// Drops the selection.
    pub fn clear_selection(&mut self) {
        self.term.selection = None;
        self.forget_selection();
        self.all_dirty = true;
    }

    /// Forgets where the selection began, once the selection is gone.
    fn forget_selection(&mut self) {
        self.anchor = None;
        self.selected_text = None;
    }

    /// The grid line the selection began on, wherever output has moved it since.
    /// The emulator moves its selection with the grid but keeps the start private,
    /// so a copy is stretched to the last cell and its range read back.
    fn anchor_line(&self) -> Option<i32> {
        let mut probe = self.term.selection.clone()?;
        probe.ty = SelectionType::Simple;
        let last = GridPoint::new(self.term.bottommost_line(), self.term.last_column());
        probe.update(last, Side::Right);
        probe.to_range(&self.term).map(|range| range.start.line.0)
    }

    /// After output: the selection's anchor moves with the grid, a selection the
    /// emulator dropped or whose text changed is forgotten, and the hovered link is
    /// looked up again under the pointer.
    fn follow_output(&mut self, anchor_line: Option<i32>) {
        if self.anchor.is_some() {
            match (anchor_line, self.anchor_line()) {
                (Some(before), Some(after)) => {
                    if let Some((point, _)) = self.anchor.as_mut() {
                        point.row += after - before;
                    }
                }
                (Some(_), None) => self.clear_selection(),
                _ => {}
            }
            if self.term.selection.is_none() {
                self.forget_selection();
            } else if self.selection_text() != self.selected_text {
                self.clear_selection();
            }
        }
        if let Some((row, column)) = self.hover {
            let offset = i32::try_from(self.term.grid().display_offset()).unwrap_or(0);
            let point = Point {
                row: row - offset,
                column,
            };
            self.hovered = self.link_span(point);
        }
    }

    /// The selected text, None when nothing is selected.
    pub fn selection_text(&self) -> Option<String> {
        self.term
            .selection_to_string()
            .filter(|text| !text.is_empty())
    }

    /// Scrolls the view back (positive) or forward by whole lines, onto a whole line;
    /// clamped; none on the alternate screen.
    pub fn scroll(&mut self, lines: i32) {
        if self.term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        self.shift = 0.0;
        self.term.scroll_display(Scroll::Delta(lines));
        self.all_dirty = true;
    }

    /// Scrolls the view by `lines`, which may end between two lines; clamped to the
    /// history and the live screen; none on the alternate screen.
    pub(crate) fn scroll_by(&mut self, lines: f32) {
        if self.term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let offset = self.term.grid().display_offset();
        let history = self.term.history_size();
        let position = (offset as f32 + self.shift() + lines).clamp(0.0, history as f32);
        let whole = position.floor();
        let delta = whole as i32 - offset as i32;
        if delta != 0 {
            self.scroll(delta);
        }
        self.shift = position - whole;
    }

    /// Moves a view that is between two lines onto the nearer one.
    pub(crate) fn settle(&mut self) {
        let up = self.shift() >= 0.5;
        self.shift = 0.0;
        if up {
            self.scroll(1);
        }
    }

    /// The part of a line the view is further back than its whole lines; 0 at the top
    /// of the history, where nothing is left to come into view.
    pub(crate) fn shift(&self) -> f32 {
        if self.term.grid().display_offset() < self.term.history_size() {
            self.shift
        } else {
            0.0
        }
    }

    /// Whether the view shows history rather than the live screen.
    pub(crate) fn scrolled_back(&self) -> bool {
        self.term.grid().display_offset() != 0 || self.shift() != 0.0
    }

    /// Brings the live screen back into view.
    pub(crate) fn scroll_to_bottom(&mut self) {
        self.shift = 0.0;
        if self.term.grid().display_offset() != 0 {
            self.term.scroll_display(Scroll::Bottom);
            self.all_dirty = true;
        }
    }

    /// Sends a key as the program's modes ask, and scrolls to the live screen.
    pub fn key(&mut self, key: &Key) {
        let mode = *self.term.mode();
        if let Some(bytes) = encode_key(key, mode) {
            self.send_input(bytes);
        }
    }

    /// The emulator's modes: what the program asked for.
    pub(crate) fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    /// Whether the program asked for mouse events, so clicks and drags go to it.
    pub(crate) fn wants_mouse(&self) -> bool {
        self.term.mode().intersects(TermMode::MOUSE_MODE)
    }

    /// Whether the wheel is the program's: it asked for the mouse, or it is a
    /// full-screen one that takes the wheel as arrows.
    pub(crate) fn takes_wheel(&self) -> bool {
        let mode = *self.term.mode();
        mode.intersects(TermMode::MOUSE_MODE)
            || mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
    }

    /// Sends a mouse event if the program asked for the mouse. False: it did not, and the
    /// caller selects or scrolls instead.
    pub fn mouse(&mut self, report: MouseReport) -> bool {
        let mode = *self.term.mode();
        let wheel = match report.button {
            MouseButton::WheelUp => Some(b'A'),
            MouseButton::WheelDown => Some(b'B'),
            _ => None,
        };
        if mode.intersects(TermMode::MOUSE_MODE) {
            if let Some(bytes) = encode_mouse(report, mode) {
                self.send_input(bytes);
            }
            return true;
        }
        // Alternate scroll: a full-screen program with no mouse mode gets the wheel as arrows.
        let alternate = TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL;
        if let Some(arrow) = wheel
            && mode.contains(alternate)
        {
            if report.action == MouseAction::Press {
                let intro = if mode.contains(TermMode::APP_CURSOR) {
                    'O'
                } else {
                    '['
                };
                self.send_input(format!("\x1b{intro}{}", arrow as char).into_bytes());
            }
            return true;
        }
        false
    }

    /// Sends pasted text. A program that asked for bracketed paste gets it in brackets, with
    /// the ESC bytes taken out so the text cannot end the bracket itself; any other gets
    /// line breaks as the Return key sends them.
    pub fn paste(&mut self, text: &str) {
        let bytes = if self.term.mode().contains(TermMode::BRACKETED_PASTE) {
            let text = text.replace("\x1b[201~", "").replace('\x1b', "");
            format!("\x1b[200~{text}\x1b[201~")
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r")
        };
        self.send_input(bytes.into_bytes());
    }

    /// Tells the program the pane gained or lost focus, if it asked.
    pub fn focus(&mut self, focused: bool) {
        if self.term.mode().contains(TermMode::FOCUS_IN_OUT) {
            let report: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
            let _ = self.output.0.send(report.to_vec());
        }
    }

    /// Sends text an input method committed.
    pub fn commit_text(&mut self, text: &str) {
        self.preedit = None;
        if !text.is_empty() {
            self.send_input(text.as_bytes().to_vec());
        }
    }

    /// Shows (or clears) the text an input method is composing. It is never sent.
    pub fn set_preedit(&mut self, text: Option<String>) {
        self.preedit = text.filter(|text| !text.is_empty());
    }

    /// Writes what the person typed, and brings the live screen back into view.
    fn send_input(&mut self, bytes: Vec<u8>) {
        let _ = self.output.0.send(bytes);
        self.scroll_to_bottom();
    }

    /// The link under `point`, if any.
    pub(crate) fn link_at(&mut self, point: Point) -> Option<Link> {
        self.link_span(point).map(|span| span.link)
    }

    /// Marks the link under `point` (or none) as hovered, so the frame underlines it.
    pub fn set_link_hover(&mut self, point: Option<Point>) {
        let offset = i32::try_from(self.term.grid().display_offset()).unwrap_or(0);
        self.hover = point.map(|point| (point.row + offset, point.column));
        self.hovered = point.and_then(|point| self.link_span(point));
        self.all_dirty = true;
    }

    /// The selection from `anchor` to `end`. The side of each cell decides whether
    /// it is inside: dragging forward keeps the anchor cell and the end cell, and
    /// dragging back does the same.
    fn select_between(&mut self, anchor: Point, end: Point) {
        let Some((_, kind)) = self.anchor else {
            return;
        };
        let kind = match kind {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
        };
        let (anchor_side, end_side) = if (end.row, end.column) > (anchor.row, anchor.column) {
            (Side::Left, Side::Right)
        } else if (end.row, end.column) < (anchor.row, anchor.column) {
            (Side::Right, Side::Left)
        } else {
            (Side::Left, Side::Left)
        };
        let mut selection = Selection::new(kind, self.grid_point(anchor), anchor_side);
        selection.update(self.grid_point(end), end_side);
        self.term.selection = Some(selection);
        self.selected_text = self.selection_text();
        self.all_dirty = true;
    }

    /// `point` inside the grid.
    fn grid_point(&self, point: Point) -> GridPoint {
        let row = point
            .row
            .clamp(self.term.topmost_line().0, self.term.bottommost_line().0);
        let column = usize::from(point.column).min(self.term.last_column().0);
        GridPoint::new(Line(row), Column(column))
    }

    /// The link under `point` and the cells it covers.
    fn link_span(&mut self, point: Point) -> Option<LinkSpan> {
        let mut at = self.grid_point(point);
        if self.term.grid()[at].flags.contains(Flags::WIDE_CHAR_SPACER) && at.column.0 > 0 {
            at.column -= 1;
        }
        self.hyperlink_span(at).or_else(|| self.url_span(at))
    }

    /// An OSC 8 link: the run of cells that carry the same hyperlink.
    fn hyperlink_span(&self, at: GridPoint) -> Option<LinkSpan> {
        let link = self.term.grid()[at].hyperlink()?;
        let same = |point: GridPoint| self.term.grid()[point].hyperlink().as_ref() == Some(&link);
        let (mut first, mut last) = (at, at);
        while let Some(before) = self.previous_cell(first).filter(|p| same(*p)) {
            first = before;
        }
        while let Some(after) = self.next_cell(last).filter(|p| same(*p)) {
            last = after;
        }
        Some(LinkSpan::new(link.uri(), first, last))
    }

    /// An address in the text, found with Alacritty's URL regex in the logical line
    /// (wrapped rows joined) under `at`.
    fn url_span(&mut self, at: GridPoint) -> Option<LinkSpan> {
        let begin = self.term.line_search_left(at);
        let finish = self.term.line_search_right(at);
        let mut regex = self
            .urls
            .take()
            .or_else(|| RegexSearch::new(URL_REGEX).ok())?;
        let mut found = None;
        let mut origin = begin;
        while let Some(url) = self.term.regex_search_right(&mut regex, origin, finish) {
            let (start, end) = (*url.start(), *url.end());
            if start > at {
                break;
            }
            if at <= end {
                found = Some((start, end));
                break;
            }
            let Some(next) = self.next_cell(end).filter(|next| *next <= finish) else {
                break;
            };
            origin = next;
        }
        self.urls = Some(regex);

        let (start, end) = found?;
        let mut cells: Vec<(GridPoint, char)> = Vec::new();
        let mut point = start;
        loop {
            let cell = &self.term.grid()[point];
            if !cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                cells.push((point, cell.c));
            }
            if point == end {
                break;
            }
            let Some(next) = self.next_cell(point) else {
                break;
            };
            point = next;
        }
        let text: Vec<char> = cells.iter().map(|(_, c)| *c).collect();
        let length = url_length(&text)?;
        let last = cells[length - 1].0;
        if at > last {
            return None;
        }
        let uri: String = text[..length].iter().collect();
        Some(LinkSpan::new(&uri, start, last))
    }

    /// The cell before `point` in reading order, across rows.
    fn previous_cell(&self, point: GridPoint) -> Option<GridPoint> {
        if point.column.0 > 0 {
            Some(GridPoint::new(point.line, point.column - 1))
        } else if point.line > self.term.topmost_line() {
            Some(GridPoint::new(point.line - 1, self.term.last_column()))
        } else {
            None
        }
    }

    /// The cell after `point` in reading order, across rows.
    fn next_cell(&self, point: GridPoint) -> Option<GridPoint> {
        if point.column < self.term.last_column() {
            Some(GridPoint::new(point.line, point.column + 1))
        } else if point.line < self.term.bottommost_line() {
            Some(GridPoint::new(point.line + 1, Column(0)))
        } else {
            None
        }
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
                Event::Title(title) => {
                    let title = title.trim();
                    self.title = (!title.is_empty()).then(|| title.to_string());
                    continue;
                }
                Event::ResetTitle => {
                    self.title = None;
                    continue;
                }
                _ => continue,
            };
            // A closed receiver means nobody listens any more; nothing to do.
            let _ = self.output.0.send(reply.into_bytes());
        }
    }

    /// The title the program set for its terminal, if it has one.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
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

    /// The cells of one line of the grid; history lines are negative.
    fn build_row(&self, grid_line: Line, selection: Option<SelectionRange>) -> Row {
        let grid_row = &self.term.grid()[grid_line];
        let cells = (0..usize::from(self.size.columns))
            .filter_map(|column| {
                let point = GridPoint::new(grid_line, Column(column));
                let selected = selection.is_some_and(|range| range.contains(point));
                let link = self.hovered.as_ref().is_some_and(|span| span.covers(point));
                self.build_cell(column, &grid_row[Column(column)], selected, link)
            })
            .collect();
        Row { cells }
    }

    /// None for a spacer and for a blank cell with nothing to paint.
    fn build_cell(
        &self,
        column: usize,
        cell: &GridCell,
        selected: bool,
        link: bool,
    ) -> Option<Cell> {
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
        if selected {
            foreground = self.palette.selection_text;
            background = Some(self.palette.selection);
        }
        let underline = if link {
            Some(Underline {
                style: UnderlineStyle::Single,
                color: self.palette.link,
            })
        } else {
            underline_style(flags).map(|style| Underline {
                style,
                color: cell
                    .underline_color()
                    .map_or(foreground, |c| self.resolve(c)),
            })
        };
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
            selected,
            link,
            blocks,
        })
    }

    /// The composed text at the cursor's cell, hidden or not. A cursor scrolled out of view
    /// puts it on the last row, nearest the live screen it will be typed into.
    fn build_preedit(&self, offset: usize) -> Option<Preedit> {
        let text = self.preedit.clone()?;
        let point = self.term.grid().cursor.point;
        let last = self.term.screen_lines().saturating_sub(1);
        let row = usize::try_from(point.line.0 + offset as i32)
            .unwrap_or(0)
            .min(last);
        Some(Preedit {
            text,
            column: u16::try_from(point.column.0).unwrap_or(u16::MAX),
            row: u16::try_from(row).unwrap_or(u16::MAX),
        })
    }

    fn build_cursor(&self, offset: usize) -> Option<Cursor> {
        let cursor = self.term.renderable_content().cursor;
        let shape = match cursor.shape {
            GridCursorShape::Block => CursorShape::Block,
            GridCursorShape::Underline => CursorShape::Underline,
            GridCursorShape::Beam => CursorShape::Bar,
            GridCursorShape::HollowBlock => CursorShape::HollowBlock,
            GridCursorShape::Hidden => return None,
        };
        let row = u16::try_from(cursor.point.line.0 + offset as i32).ok()?;
        if usize::from(row) >= self.term.screen_lines() {
            return None;
        }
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

/// A link and the first and last cell it covers.
struct LinkSpan {
    link: Link,
    first: GridPoint,
    last: GridPoint,
}

impl LinkSpan {
    fn new(uri: &str, first: GridPoint, last: GridPoint) -> Self {
        Self {
            link: Link {
                uri: uri.to_owned(),
                openable: is_openable(uri),
            },
            first,
            last,
        }
    }

    /// Whether `point` is between the first and last cell, in reading order.
    fn covers(&self, point: GridPoint) -> bool {
        self.first <= point && point <= self.last
    }
}

/// Only web and mail links open; `file:` or a custom scheme can launch an app.
fn is_openable(uri: &str) -> bool {
    let scheme = uri
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(scheme.as_str(), "http" | "https" | "mailto")
}

/// How much of a regex match is the address: sentence punctuation after it is not
/// part of it, nor is a closing bracket with no opening one inside (Alacritty's own
/// post-processing). None when only the scheme is left.
fn url_length(text: &[char]) -> Option<usize> {
    let scheme = text.iter().position(|c| *c == ':')? + 1;
    let scheme = scheme + text[scheme..].iter().take_while(|c| **c == '/').count();
    let mut end = text.len();
    while end > scheme {
        let last = text[end - 1];
        let opened = |open: char| text[..end].iter().filter(|c| **c == open).count();
        let trailing = matches!(last, '.' | ',' | ':' | ';' | '!' | '?' | '\'' | '(')
            || (last == ')' && opened('(') < opened(')'))
            || (last == ']' && opened('[') < opened(']'));
        if !trailing {
            break;
        }
        end -= 1;
    }
    (end > scheme).then_some(end)
}
