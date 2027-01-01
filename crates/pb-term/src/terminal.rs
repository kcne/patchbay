//! One terminal's screen: a libghostty-vt terminal fed bytes, read through a [`Frame`].

use std::sync::mpsc;
use std::time::{Duration, Instant};

use libghostty_vt::error::Result;
use libghostty_vt::key::KittyKeyFlags;
use libghostty_vt::mode::Mode;
use libghostty_vt::point::{Coordinate, Point as VtPoint};
use libghostty_vt::render::{CellIterator, Dirty, Overscan, RenderState, RowIterator};
use libghostty_vt::report::ColorScheme;
use libghostty_vt::screen::{CellWide, Screen};
use libghostty_vt::terminal::{CursorStyle, ScrollViewport};

use crate::frame::{Cursor, CursorShape, Frame, Preedit, Rgb, Row, Scrollbar};
use crate::input::{Encoders, Key, MouseAction, MouseButton, MouseReport};
use crate::links::{Link, LinkSpan};
use crate::screen::{self, At, Effects, Paint, Palette, Vt};
use crate::selection::{self, Held, SelectionKind};

/// The most bytes one [`Terminal::tick`] parses, so a flood cannot stall a frame.
pub(crate) const PARSE_CAP: usize = 1024 * 1024;

/// How long a synchronized update (DECSET 2026) may stay open.
const SYNC_TIMEOUT: Duration = Duration::from_millis(150);

/// Begins and ends a synchronized update.
const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
const SYNC_END: &[u8] = b"\x1b[?2026l";

/// The lines of history a person can scroll through.
const SCROLLBACK_LINES: usize = 10_000;

/// libghostty's own limit. It drops whole pages of up to about a thousand lines to stay
/// under it, so this keeps at least [`SCROLLBACK_LINES`].
const KEPT_LINES: usize = 12_000;

/// The smallest grid: a wide character needs two columns.
const MIN_COLUMNS: u16 = 2;
const MIN_ROWS: u16 = 1;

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

    /// At least the smallest grid: a 0×0 one has nowhere to print.
    fn clamped(self) -> Self {
        Self {
            columns: self.columns.max(MIN_COLUMNS),
            rows: self.rows.max(MIN_ROWS),
            ..self
        }
    }

    fn report(self) -> (u16, u16, u16, u16) {
        (self.columns, self.rows, self.cell_width, self.cell_height)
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

/// A place in the terminal's grid, scroll-independent: row 0 is the top of the
/// live screen and history rows are negative.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub row: i32,
    pub column: u16,
}

/// One terminal's screen.
pub struct Terminal {
    engine: Engine,
    pending: Vec<u8>,
    palette: Palette,
    size: GridSize,
    output: Output,
    title: Option<String>,
    frame: Frame,
    /// Every row must be rebuilt: the first frame, a resize, a new palette.
    all_dirty: bool,
    rebuilt: Vec<usize>,
    selection: Option<Held>,
    /// Where the pointer is while ⌘ is held, as a view row (0 is the top of the view) and column.
    hover: Option<(i32, u16)>,
    /// The link under the pointer while ⌘ is held.
    hovered: Option<LinkSpan>,
    /// The last frame showed a selection, a link or scrolled-back history, so the next one
    /// rebuilds every row to drop them.
    decorated: bool,
    /// The program gets clicks and drags, as of the last parsed output.
    wants_mouse: bool,
    /// Output was parsed since the last frame.
    output_since_frame: bool,
    /// How far the view is between two lines, as a part of a line further back.
    shift: f32,
    /// Text an input method is composing, shown at the cursor.
    preedit: Option<String>,
    /// The owner hides the cursor, whatever the program asks.
    cursor_hidden: bool,
    /// When the open synchronized update is ended, whether the program did or not.
    sync_deadline: Option<Instant>,
}

/// libghostty-vt's handles. None of them may leave the thread that made them.
struct Engine {
    vt: Vt,
    render: RenderState<'static>,
    rows: RowIterator<'static>,
    cells: CellIterator<'static>,
    encoders: Encoders,
}

impl Engine {
    fn new(size: GridSize, palette: &Palette) -> Result<Self> {
        let mut vt = Vt::new(size.columns, size.rows)?;
        vt.resize(
            size.columns,
            size.rows,
            size.cell_width.into(),
            size.cell_height.into(),
        )?;
        // Lines are the only limit: `None` would be Ghostty's few hundred kilobytes.
        vt.set_scrollback_max_lines(Some(KEPT_LINES))?
            .set_scrollback_max_bytes(Some(usize::MAX))?;
        // No image is drawn, so a program that asks must not hear that they work.
        vt.set_kitty_image_storage_limit(0)?;
        // A full-screen program with no mouse mode gets the wheel as arrows.
        vt.set_default_mode(Mode::ALT_SCROLL, true)?
            .set_mode(Mode::ALT_SCROLL, true)?;
        palette.apply(&mut vt)?;
        vt.register_effects(Effects {
            replies: Vec::new(),
            size: size.report(),
            scheme: palette.scheme(),
        })?
        .with_on_pty_write()?
        .with_on_size()?
        .with_on_device_attributes()?
        .with_on_xtversion()?
        .with_on_color_scheme()?;
        let mut render = RenderState::new()?;
        // The line above the view, for scrolling by a part of a line.
        render.set_overscan(Overscan { above: 1, below: 0 })?;
        Ok(Self {
            vt,
            render,
            rows: RowIterator::new()?,
            cells: CellIterator::new()?,
            encoders: Encoders::new()?,
        })
    }
}

impl Terminal {
    /// A screen of `size` coloured by `palette`; replies go out on `output`.
    pub fn new(size: GridSize, palette: &pb_theme::Terminal, output: Output) -> Self {
        let size = size.clamped();
        let palette = Palette::new(palette);
        // It only fails when memory runs out, which ends the app either way.
        let Ok(engine) = Engine::new(size, &palette) else {
            std::alloc::handle_alloc_error(std::alloc::Layout::new::<Engine>());
        };
        let frame = Frame {
            columns: size.columns,
            rows: Vec::new(),
            background: palette.background(),
            foreground: palette.foreground(),
            cursor: None,
            shift: 0.0,
            above: None,
            scrollbar: None,
            preedit: None,
        };
        Self {
            engine,
            pending: Vec::new(),
            palette,
            size,
            output,
            title: None,
            frame,
            all_dirty: true,
            rebuilt: Vec::new(),
            selection: None,
            hover: None,
            hovered: None,
            cursor_hidden: false,
            decorated: false,
            wants_mouse: false,
            output_since_frame: false,
            shift: 0.0,
            preedit: None,
            sync_deadline: None,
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
        let began = self.parse(&chunk);

        if !self.mode(Mode::SYNC_OUTPUT) {
            self.sync_deadline = None;
        } else if began || self.sync_deadline.is_none() {
            self.sync_deadline = Some(now + SYNC_TIMEOUT);
        } else if self.sync_deadline.is_some_and(|deadline| deadline <= now) {
            let _ = self.engine.vt.set_mode(Mode::SYNC_OUTPUT, false);
            self.sync_deadline = None;
            self.output_since_frame = true;
        }
        // The alternate screen has no history to be part of a line into.
        if self.alternate_screen() {
            self.shift = 0.0;
        }
        self.answer_requests();
        self.title = self.engine.vt.title().ok().and_then(|title| {
            let title = String::from_utf8_lossy(title);
            let title = title.trim();
            (!title.is_empty()).then(|| title.to_string())
        });
    }

    /// Hands the emulator `chunk`. What came before a synchronized update it leaves open
    /// is drawn first, then held on screen. True when an update began.
    fn parse(&mut self, chunk: &[u8]) -> bool {
        if chunk.is_empty() {
            return false;
        }
        let begin = find_last(chunk, SYNC_BEGIN);
        let open = begin.filter(|at| find_last(&chunk[*at..], SYNC_END).is_none());
        let (before, rest) = chunk.split_at(open.unwrap_or(0));
        if open.is_some() {
            if !before.is_empty() {
                self.write(before);
            }
            if !self.mode(Mode::SYNC_OUTPUT) {
                self.refresh();
            }
        }
        self.write(rest);
        begin.is_some()
    }

    fn write(&mut self, bytes: &[u8]) {
        self.engine.vt.vt_write(bytes);
        self.wants_mouse = self.engine.encoders.sends_mouse(&self.engine.vt);
        self.output_since_frame = true;
        self.follow_output();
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

    /// A new grid size; below the minimum it keeps the minimum.
    pub fn resize(&mut self, size: GridSize) {
        let size = size.clamped();
        self.size = size;
        if let Ok(effects) = self.engine.vt.effect_handler_mut::<Effects>() {
            effects.size = size.report();
        }
        let _ = self.engine.vt.resize(
            size.columns,
            size.rows,
            size.cell_width.into(),
            size.cell_height.into(),
        );
        self.all_dirty = true;
        self.follow_output();
        self.answer_requests();
    }

    /// Draws no cursor while `hidden`, even one the program shows; a screen nobody types into
    /// hides it. Kept out of the byte stream, so it never cuts into a sequence the program sent.
    pub fn hide_cursor(&mut self, hidden: bool) {
        self.cursor_hidden = hidden;
    }

    /// Colours the screen with another theme's palette, and tells the program if it asked
    /// to hear of it.
    pub fn set_palette(&mut self, palette: &pb_theme::Terminal) {
        self.palette = Palette::new(palette);
        let _ = self.palette.apply(&mut self.engine.vt);
        let scheme = self.palette.scheme();
        if let Ok(effects) = self.engine.vt.effect_handler_mut::<Effects>() {
            effects.scheme = scheme;
        }
        if self.mode(Mode::COLOR_SCHEME_REPORT) {
            let report: &[u8] = match scheme {
                ColorScheme::Dark => b"\x1b[?997;1n",
                ColorScheme::Light => b"\x1b[?997;2n",
            };
            let _ = self.output.0.send(report.to_vec());
        }
        self.all_dirty = true;
    }

    /// What to paint; only rows the program changed are rebuilt. While a synchronized
    /// update is open, the screen from before it.
    pub fn frame(&mut self) -> &Frame {
        if self.mode(Mode::SYNC_OUTPUT) && self.frame.rows.len() == usize::from(self.size.rows) {
            self.rebuilt.clear();
        } else {
            self.refresh();
        }
        &self.frame
    }

    fn refresh(&mut self) {
        let rows = usize::from(self.size.rows);
        let (history, offset) = self.scroll_position();
        let selected = self.engine.vt.selection().is_ok_and(|s| s.is_some());
        let decorated = offset != 0 || selected || self.hovered.is_some();
        // A selection, a hovered link or scrolled-back history are not in the emulator's
        // damage, so output under them (and their going) rebuilds every row. A view that
        // only moved by a part of a line keeps the rows it has.
        let output = std::mem::take(&mut self.output_since_frame);
        let full = self.all_dirty
            || self.frame.rows.len() != rows
            || (decorated && output)
            || (self.decorated && !decorated);
        self.all_dirty = false;
        self.decorated = decorated;

        self.frame.rows.resize_with(rows, Row::default);
        self.frame.shift = self.shift();
        if self.frame.shift == 0.0 {
            self.frame.above = None;
        }
        self.rebuilt.clear();
        // An error leaves rows as they were, so the next frame rebuilds them all.
        if self
            .build_rows(self.lines_above() - offset, full, output)
            .is_err()
        {
            self.all_dirty = true;
        }

        self.frame.columns = self.size.columns;
        self.frame.preedit = self.build_preedit(offset);
        self.frame.scrollbar = (history > 0).then_some(Scrollbar {
            offset,
            history,
            rows,
        });
    }

    /// Rebuilds the rows that changed, and the colours and cursor over them. `top` is the
    /// line at the top of the view, counted from the oldest one.
    fn build_rows(&mut self, top: usize, full: bool, output: bool) -> Result<()> {
        let offset = self.scroll_position().1;
        let Engine {
            vt,
            render,
            rows,
            cells,
            ..
        } = &mut self.engine;
        let snapshot = render.update(vt)?;
        let full = full || snapshot.dirty()? == Dirty::Full;
        let style = snapshot.cursor()?.visual_style;
        let paint = Paint {
            palette: &self.palette,
            colors: snapshot.colors()?,
        };
        let mut text = String::new();
        let mut iteration = rows.update(&snapshot)?;
        while let Some(row) = iteration.next() {
            let y = row.viewport_y()?;
            let wanted = match usize::try_from(y) {
                Ok(line) if line < self.frame.rows.len() => full || row.dirty()?,
                Ok(_) => false,
                Err(_) => {
                    y == -1
                        && self.frame.shift != 0.0
                        && (full || output || self.frame.above.is_none())
                }
            };
            if !wanted {
                continue;
            }
            let line = u32::try_from(i64::try_from(top).unwrap_or(0) + i64::from(y)).unwrap_or(0);
            let mut built = Row::default();
            let mut cell_iteration = cells.update(row)?;
            let mut column = 0;
            while let Some(cell) = cell_iteration.next() {
                let link = self
                    .hovered
                    .as_ref()
                    .is_some_and(|span| span.covers((line, column)));
                built
                    .cells
                    .extend(paint.cell(column, cell, link, &mut text)?);
                column += 1;
            }
            match usize::try_from(y) {
                Ok(index) => {
                    self.frame.rows[index] = built;
                    self.rebuilt.push(index);
                }
                Err(_) => self.frame.above = Some(built),
            }
        }
        self.frame.foreground = screen::rgb(paint.colors.foreground);
        self.frame.background = screen::rgb(paint.colors.background);
        let color = paint
            .colors
            .cursor
            .map_or(self.frame.foreground, screen::rgb);
        snapshot.clean()?;
        self.frame.cursor = if self.cursor_hidden {
            None
        } else {
            self.build_cursor(offset, style, color)?
        };
        Ok(())
    }

    /// The lines kept above the live screen: where it starts in the grid.
    fn lines_above(&self) -> usize {
        self.engine.vt.scrollback_rows().unwrap_or(0)
    }

    /// The lines of history above the live screen, and how many of them the view is
    /// scrolled back.
    fn scroll_position(&self) -> (usize, usize) {
        let history = self.lines_above().min(SCROLLBACK_LINES);
        let offset = self
            .engine
            .vt
            .scrollbar()
            .map_or(0, |bar| bar.total.saturating_sub(bar.offset + bar.len));
        (history, usize::try_from(offset).unwrap_or(0).min(history))
    }

    /// The grid point under screen row `row` (0 is the top of the view) and `column`,
    /// whatever the view is scrolled to.
    pub(crate) fn view_point(&self, row: i32, column: u16) -> Point {
        let offset = self.scroll_position().1;
        let last_column = self.size.columns.saturating_sub(1);
        Point {
            row: row - i32::try_from(offset).unwrap_or(0),
            column: column.min(last_column),
        }
    }

    /// Starts a selection at `point`. A plain click selects nothing until
    /// [`select_to`](Self::select_to) moves the end; a word or a line is selected at once.
    pub fn select_start(&mut self, point: Point, kind: SelectionKind) {
        let at = self.grid_at(point);
        self.selection = Held::start(&mut self.engine.vt, at, kind).ok();
        self.all_dirty = true;
    }

    /// Moves the selection's end (a drag, or shift-click).
    pub fn select_to(&mut self, point: Point) {
        let at = self.grid_at(point);
        if let Some(selection) = self.selection.as_mut() {
            if selection.extend(&mut self.engine.vt, at).is_err() {
                self.clear_selection();
            }
            self.all_dirty = true;
        }
    }

    /// Drops the selection.
    pub fn clear_selection(&mut self) {
        let _ = self.engine.vt.set_selection(None);
        self.selection = None;
        self.all_dirty = true;
    }

    /// After output: the selection moves with the grid or is dropped, and the hovered link
    /// is looked up again under the pointer.
    fn follow_output(&mut self) {
        self.keep_in_history();
        if let Some(selection) = self.selection.as_mut()
            && !selection.follow(&mut self.engine.vt)
        {
            self.clear_selection();
        }
        if let Some((row, column)) = self.hover {
            let point = self.view_point(row, column);
            self.hovered = self.link_span(point);
        }
    }

    /// The selected text, None when nothing is selected.
    pub fn selection_text(&self) -> Option<String> {
        let kind = self.selection.as_ref()?.kind();
        selection::text(&self.engine.vt, kind)
    }

    /// Scrolls the view back (positive) or forward by whole lines, onto a whole line;
    /// clamped; none on the alternate screen.
    pub fn scroll(&mut self, lines: i32) {
        if self.alternate_screen() {
            return;
        }
        self.shift = 0.0;
        // libghostty counts up as negative.
        let delta = -(lines as isize);
        let _ = self.engine.vt.scroll_viewport(ScrollViewport::Delta(delta));
        self.keep_in_history();
        self.all_dirty = true;
    }

    /// Brings a view that is further back than the history shown onto its top.
    fn keep_in_history(&mut self) {
        let offset = self
            .engine
            .vt
            .scrollbar()
            .map_or(0, |bar| bar.total.saturating_sub(bar.offset + bar.len));
        let beyond = usize::try_from(offset)
            .unwrap_or(0)
            .saturating_sub(SCROLLBACK_LINES);
        if beyond > 0 {
            let down = ScrollViewport::Delta(beyond as isize);
            let _ = self.engine.vt.scroll_viewport(down);
        }
    }

    /// Scrolls the view by `lines`, which may end between two lines; clamped to the
    /// history and the live screen; none on the alternate screen.
    pub(crate) fn scroll_by(&mut self, lines: f32) {
        if self.alternate_screen() {
            return;
        }
        let (history, offset) = self.scroll_position();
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
        let (history, offset) = self.scroll_position();
        if offset < history { self.shift } else { 0.0 }
    }

    /// Whether the view shows history rather than the live screen.
    pub(crate) fn scrolled_back(&self) -> bool {
        self.scroll_position().1 != 0 || self.shift() != 0.0
    }

    /// Brings the live screen back into view.
    pub(crate) fn scroll_to_bottom(&mut self) {
        self.shift = 0.0;
        if self.scroll_position().1 != 0 {
            let _ = self.engine.vt.scroll_viewport(ScrollViewport::Bottom);
            self.all_dirty = true;
        }
    }

    /// Sends a key as the program's modes ask, and scrolls to the live screen.
    pub fn key(&mut self, key: &Key) {
        match self.engine.encoders.key(key, &self.engine.vt) {
            Ok(bytes) if !bytes.is_empty() => self.send_input(bytes),
            _ => {}
        }
    }

    /// Whether the program asked for every key as an escape code.
    pub(crate) fn reports_all_keys(&self) -> bool {
        self.engine
            .vt
            .kitty_keyboard_flags()
            .is_ok_and(|flags| flags.contains(KittyKeyFlags::REPORT_ALL))
    }

    fn mode(&self, mode: Mode) -> bool {
        self.engine.vt.mode(mode).unwrap_or(false)
    }

    fn alternate_screen(&self) -> bool {
        self.engine
            .vt
            .active_screen()
            .is_ok_and(|screen| screen == Screen::Alternate)
    }

    /// Whether the program asked for mouse events, so clicks and drags go to it.
    pub(crate) fn wants_mouse(&self) -> bool {
        self.wants_mouse
    }

    /// Whether the wheel is the program's: it asked for the mouse, or it is a
    /// full-screen one that takes the wheel as arrows.
    pub(crate) fn takes_wheel(&self) -> bool {
        self.wants_mouse() || (self.alternate_screen() && self.mode(Mode::ALT_SCROLL))
    }

    /// Sends a mouse event if the program asked for the mouse. False: it did not, and the
    /// caller selects or scrolls instead.
    pub fn mouse(&mut self, report: MouseReport) -> bool {
        if self.wants_mouse() {
            match self
                .engine
                .encoders
                .mouse(report, self.size, &self.engine.vt)
            {
                Ok(bytes) if !bytes.is_empty() => self.send_input(bytes),
                _ => {}
            }
            return true;
        }
        let arrow = match report.button {
            MouseButton::WheelUp => 'A',
            MouseButton::WheelDown => 'B',
            _ => return false,
        };
        // Alternate scroll: a full-screen program with no mouse mode gets the wheel as arrows.
        if !self.takes_wheel() {
            return false;
        }
        if report.action == MouseAction::Press {
            let intro = if self.mode(Mode::DECCKM) { 'O' } else { '[' };
            self.send_input(format!("\x1b{intro}{arrow}").into_bytes());
        }
        true
    }

    /// Sends pasted text. A program that asked for bracketed paste gets it in brackets, with
    /// the ESC bytes taken out so the text cannot end the bracket itself; any other gets
    /// line breaks as the Return key sends them.
    pub fn paste(&mut self, text: &str) {
        let bytes = if self.mode(Mode::BRACKETED_PASTE) {
            let text = text.replace("\x1b[201~", "").replace('\x1b', "");
            format!("\x1b[200~{text}\x1b[201~")
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r")
        };
        self.send_input(bytes.into_bytes());
    }

    /// Tells the program the pane gained or lost focus, if it asked.
    pub fn focus(&mut self, focused: bool) {
        if self.mode(Mode::FOCUS_EVENT) {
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
        let offset = i32::try_from(self.scroll_position().1).unwrap_or(0);
        self.hover = point.map(|point| (point.row + offset, point.column));
        self.hovered = point.and_then(|point| self.link_span(point));
        self.all_dirty = true;
    }

    /// `point` inside the grid.
    fn grid_at(&self, point: Point) -> At {
        let history = i64::try_from(self.lines_above()).unwrap_or(0);
        let bottom = history + i64::from(self.size.rows) - 1;
        let line = (history + i64::from(point.row)).clamp(0, bottom);
        (
            u32::try_from(line).unwrap_or(0),
            point.column.min(self.size.columns.saturating_sub(1)),
        )
    }

    /// The link under `point` and the cells it covers.
    fn link_span(&self, point: Point) -> Option<LinkSpan> {
        let bottom = self.lines_above() + usize::from(self.size.rows) - 1;
        let bottom = u32::try_from(bottom).unwrap_or(u32::MAX);
        LinkSpan::find(
            &self.engine.vt,
            self.grid_at(point),
            self.size.columns,
            bottom,
        )
    }

    /// The rows the last [`frame`](Self::frame) call rebuilt.
    #[cfg(test)]
    pub(crate) fn rebuilt_rows(&self) -> &[usize] {
        &self.rebuilt
    }

    /// Sends what the emulator asked for to the PTY, in the order it asked.
    fn answer_requests(&mut self) {
        let Ok(effects) = self.engine.vt.effect_handler_mut::<Effects>() else {
            return;
        };
        for reply in effects.replies.drain(..) {
            // A closed receiver means nobody listens any more; nothing to do.
            let _ = self.output.0.send(reply);
        }
    }

    /// The title the program set for its terminal, if it has one.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// The composed text at the cursor's cell, hidden or not. A cursor scrolled out of view
    /// puts it on the last row, nearest the live screen it will be typed into.
    fn build_preedit(&self, offset: usize) -> Option<Preedit> {
        let text = self.preedit.clone()?;
        let column = self.engine.vt.cursor_x().ok()?;
        let line = usize::from(self.engine.vt.cursor_y().ok()?) + offset;
        let last = usize::from(self.size.rows).saturating_sub(1);
        Some(Preedit {
            text,
            column,
            row: u16::try_from(line.min(last)).unwrap_or(u16::MAX),
        })
    }

    fn build_cursor(
        &self,
        offset: usize,
        style: CursorStyle,
        color: Rgb,
    ) -> Result<Option<Cursor>> {
        let vt = &self.engine.vt;
        if !vt.is_cursor_visible()? {
            return Ok(None);
        }
        let line = vt.cursor_y()?;
        let Ok(row) = u16::try_from(usize::from(line) + offset) else {
            return Ok(None);
        };
        if row >= self.size.rows {
            return Ok(None);
        }
        // On a wide glyph, or on its spacer, the cursor covers the whole glyph.
        let mut column = vt.cursor_x()?;
        let active = |x| VtPoint::Active(Coordinate { x, y: line.into() });
        let mut wide = vt.grid_ref(active(column))?.cell()?.wide()?;
        if wide == CellWide::SpacerTail && column > 0 {
            column -= 1;
            wide = vt.grid_ref(active(column))?.cell()?.wide()?;
        }
        Ok(Some(Cursor {
            column,
            row,
            width: if wide == CellWide::Wide { 2 } else { 1 },
            shape: match style {
                CursorStyle::Bar => CursorShape::Bar,
                CursorStyle::Underline => CursorShape::Underline,
                CursorStyle::BlockHollow => CursorShape::HollowBlock,
                _ => CursorShape::Block,
            },
            color,
            text: self.palette.cursor_text,
        }))
    }
}

/// Where `needle` last starts in `bytes`.
fn find_last(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    bytes.windows(needle.len()).rposition(|w| w == needle)
}
