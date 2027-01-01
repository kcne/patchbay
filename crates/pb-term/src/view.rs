//! Draws a [`Frame`] as a GPUI element: backgrounds, block geometry, text,
//! underlines, cursor. Sizes and the font come from `pb-theme`.

use std::cell::Cell as Slot;
use std::rc::Rc;
use std::time::Duration;

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, Font, FontStyle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, Pixels, Render, RenderOnce, ScrollDelta, ScrollWheelEvent, SharedString,
    Size, Styled, Subscription, Task, TextAlign, TextRun, UTF16Selection,
    UnderlineStyle as TextUnderline, Window, canvas, div, fill, font, outline, point, px, size,
};

use crate::frame::{
    Cell, Cursor, CursorShape, Frame, Preedit, Rgb, Scrollbar, Underline, UnderlineStyle,
};
use crate::input::{self, Key, KeyCode, KeyKind, Mods, MouseAction, MouseReport};
use crate::{GridSize, Point, SelectionKind, Terminal};

use pb_theme::{
    OPACITY_TERM_FAINT, SIZE_TERM_ADVANCE, SIZE_TERM_BAR as BAR, SIZE_TERM_DASH,
    SIZE_TERM_DASH_GAP, SIZE_TERM_LINE as LINE,
};

/// How long a trackpad is quiet before the view settles on a whole line.
const SETTLE_AFTER: Duration = Duration::from_millis(150);

/// The pixel size of one cell, rounded for the program's size queries.
pub fn cell_size(window: &Window) -> (u16, u16) {
    let (width, height) = cell_metrics(window);
    (width.round() as u16, height.round() as u16)
}

/// The grid that fits `bounds` in whole cells of the terminal font.
pub fn fit_grid(window: &Window, bounds: Size<Pixels>) -> GridSize {
    let (width, height) = cell_metrics(window);
    GridSize::fit(
        f32::from(bounds.width),
        f32::from(bounds.height),
        width,
        height,
    )
}

/// The width of one mono glyph and the terminal line height.
fn cell_metrics(window: &Window) -> (f32, f32) {
    let system = window.text_system();
    let id = system.resolve_font(&mono(false, false));
    let advance = system
        .ch_advance(id, px(pb_theme::TERMINAL.size))
        .map_or(SIZE_TERM_ADVANCE, f32::from);
    (advance, pb_theme::TERMINAL.line_height)
}

fn mono(bold: bool, italic: bool) -> Font {
    let family = pb_theme::FONT_STACK_MONO
        .first()
        .copied()
        .unwrap_or("monospace");
    let mut font = font(family);
    if bold {
        font.weight = FontWeight::BOLD;
    }
    if italic {
        font.style = FontStyle::Italic;
    }
    font
}

/// The terminal screen as an element: give it the [`Frame`] to paint.
#[derive(IntoElement)]
pub struct TerminalView {
    frame: Frame,
}

impl TerminalView {
    pub fn new(frame: &Frame) -> Self {
        Self {
            frame: frame.clone(),
        }
    }
}

impl RenderOnce for TerminalView {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let frame = self.frame;
        canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| paint(&frame, bounds, window, cx),
        )
        .size_full()
    }
}

/// Where one cell sits on screen.
#[derive(Clone, Copy)]
struct Grid {
    origin: gpui::Point<Pixels>,
    width: f32,
    height: f32,
}

impl Grid {
    fn at(&self, column: u16, row: usize) -> gpui::Point<Pixels> {
        self.origin
            + point(
                px(f32::from(column) * self.width),
                px(row as f32 * self.height),
            )
    }
}

fn paint(frame: &Frame, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let (width, height) = cell_metrics(window);
    let grid = Grid {
        origin: bounds.origin,
        width,
        height,
    };
    window.paint_quad(fill(bounds, frame.background.to_hsla()));
    // Between two lines the rows sit lower; what leaves the grid is cut off.
    let lower = |shift: f32| Grid {
        origin: grid.origin + point(px(0.0), px(shift * height)),
        ..grid
    };
    let shifted = lower(frame.shift);
    let screen = Bounds::new(
        bounds.origin,
        size(bounds.size.width, px(frame.rows.len() as f32 * height)),
    );
    window.with_content_mask(Some(ContentMask { bounds: screen }), |window| {
        if let Some(line) = &frame.above {
            let above = Grid {
                origin: shifted.origin - point(px(0.0), px(height)),
                ..grid
            };
            paint_row(&line.cells, 0, above, window, cx);
        }
        for (row, line) in frame.rows.iter().enumerate() {
            paint_row(&line.cells, row, shifted, window, cx);
        }
        if let Some(cursor) = frame.cursor {
            paint_cursor(cursor, shifted, window);
            if cursor.shape == CursorShape::Block {
                paint_under_block_cursor(frame, cursor, shifted, window, cx);
            }
        }
        if let Some(preedit) = &frame.preedit {
            let at = lower(frame.preedit_shift(preedit));
            paint_preedit(preedit, frame, at, window, cx);
        }
    });
    if let Some(scrollbar) = frame.scrollbar {
        paint_scrollbar(scrollbar, frame.shift, frame.foreground, bounds, window);
    }
}

fn paint_row(cells: &[Cell], row: usize, grid: Grid, window: &mut Window, cx: &mut App) {
    paint_backgrounds(cells, row, grid, window);
    for cell in cells {
        paint_blocks(cell, row, grid, window);
    }
    paint_text(cells, row, grid, window, cx);
    for cell in cells {
        paint_lines(cell, row, grid, window);
    }
}

/// The text an input method is composing, drawn over the screen at the cursor with an
/// underline, so the person sees what they type before it is committed.
fn paint_preedit(preedit: &Preedit, frame: &Frame, grid: Grid, window: &mut Window, cx: &mut App) {
    let text = preedit.text.as_str();
    let origin = grid.at(preedit.column, usize::from(preedit.row));
    // Wide scripts take two cells; the text system draws them at their natural width.
    let cells: f32 = text
        .chars()
        .map(|c| if c.len_utf8() >= 3 { 2.0 } else { 1.0 })
        .sum();
    let span = cells * grid.width;
    window.paint_quad(fill(
        Bounds::new(origin, size(px(span), px(grid.height))),
        frame.background.to_hsla(),
    ));
    let color = frame.foreground.to_hsla();
    let run = TextRun {
        len: text.len(),
        font: mono(false, false),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window.text_system().shape_line(
        SharedString::from(text.to_string()),
        px(pb_theme::TERMINAL.size),
        &[run],
        None,
    );
    let _ = shaped.paint(origin, px(grid.height), TextAlign::Left, None, window, cx);
    let at = origin + point(px(0.0), px(grid.height - LINE));
    window.paint_quad(fill(Bounds::new(at, size(px(span), px(LINE))), color));
}

/// Neighbouring cells with the same background are one quad.
fn paint_backgrounds(cells: &[Cell], row: usize, grid: Grid, window: &mut Window) {
    let mut run: Option<(u16, u16, Hsla)> = None;
    let flush = |run: Option<(u16, u16, Hsla)>, window: &mut Window| {
        if let Some((start, end, color)) = run {
            let span = size(px(f32::from(end - start) * grid.width), px(grid.height));
            window.paint_quad(fill(Bounds::new(grid.at(start, row), span), color));
        }
    };
    for cell in cells {
        let Some(background) = cell.background else {
            flush(run.take(), window);
            continue;
        };
        let color = background.to_hsla();
        let end = cell.column + u16::from(cell.width);
        run = match run {
            Some((start, previous_end, current))
                if previous_end == cell.column && current == color =>
            {
                Some((start, end, current))
            }
            other => {
                flush(other, window);
                Some((cell.column, end, color))
            }
        };
    }
    flush(run, window);
}

fn paint_blocks(cell: &Cell, row: usize, grid: Grid, window: &mut Window) {
    let origin = grid.at(cell.column, row);
    for rect in &cell.blocks {
        let at = origin + point(px(rect.x * grid.width), px(rect.y * grid.height));
        let span = size(px(rect.width * grid.width), px(rect.height * grid.height));
        let color = cell.foreground.to_hsla().opacity(rect.alpha);
        window.paint_quad(fill(Bounds::new(at, span), color));
    }
}

/// Text in runs of neighbouring narrow cells, each glyph forced to the cell
/// width; a wide glyph on its own.
fn paint_text(cells: &[Cell], row: usize, grid: Grid, window: &mut Window, cx: &mut App) {
    let mut group: Vec<&Cell> = Vec::new();
    let flush = |group: &mut Vec<&Cell>, window: &mut Window, cx: &mut App| {
        if let Some(first) = group.first() {
            shape_and_paint(group, grid.at(first.column, row), grid, window, cx);
        }
        group.clear();
    };
    for cell in cells {
        if cell.text.is_empty() || !cell.blocks.is_empty() {
            flush(&mut group, window, cx);
            continue;
        }
        let continues = group
            .last()
            .is_some_and(|last| last.column + 1 == cell.column);
        if cell.width == 2 || !continues {
            flush(&mut group, window, cx);
        }
        group.push(cell);
        if cell.width == 2 {
            flush(&mut group, window, cx);
        }
    }
    flush(&mut group, window, cx);
}

fn shape_and_paint(
    cells: &[&Cell],
    origin: gpui::Point<Pixels>,
    grid: Grid,
    window: &mut Window,
    cx: &mut App,
) {
    let mut text = String::new();
    let mut runs: Vec<TextRun> = Vec::new();
    for cell in cells {
        text.push_str(&cell.text);
        let mut color = cell.foreground.to_hsla();
        if cell.faint {
            color = color.opacity(OPACITY_TERM_FAINT);
        }
        let run = TextRun {
            len: cell.text.len(),
            font: mono(cell.bold, cell.italic),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        match runs.last_mut() {
            Some(last) if last.font == run.font && last.color == run.color => last.len += run.len,
            _ => runs.push(run),
        }
    }
    // A wide glyph is shaped at its natural width; narrow ones are pinned to the grid.
    let pinned = (cells.len() > 1 || cells[0].width == 1).then(|| px(grid.width));
    let shaped = window.text_system().shape_line(
        SharedString::from(text),
        px(pb_theme::TERMINAL.size),
        &runs,
        pinned,
    );
    // A glyph that cannot be painted is skipped; the next frame tries again.
    let _ = shaped.paint(origin, px(grid.height), TextAlign::Left, None, window, cx);
}

/// Underlines and strike-through, over the text.
fn paint_lines(cell: &Cell, row: usize, grid: Grid, window: &mut Window) {
    let origin = grid.at(cell.column, row);
    let span = f32::from(cell.width) * grid.width;
    if cell.strikeout {
        let at = origin + point(px(0.0), px(grid.height / 2.0));
        let color = cell.foreground.to_hsla();
        window.paint_quad(fill(Bounds::new(at, size(px(span), px(LINE))), color));
    }
    if let Some(underline) = cell.underline {
        paint_underline(underline, origin, span, grid.height, window);
    }
}

fn paint_underline(
    underline: Underline,
    origin: gpui::Point<Pixels>,
    span: f32,
    height: f32,
    window: &mut Window,
) {
    let color = underline.color.to_hsla();
    let bottom = height - BAR;
    let mut line = |from: f32, length: f32, down: f32| {
        let at = origin + point(px(from), px(down));
        window.paint_quad(fill(Bounds::new(at, size(px(length), px(LINE))), color));
    };
    match underline.style {
        UnderlineStyle::Single => line(0.0, span, bottom),
        UnderlineStyle::Double => {
            line(0.0, span, bottom);
            line(0.0, span, bottom - BAR);
        }
        UnderlineStyle::Dotted => {
            let mut from = 0.0;
            while from < span {
                line(from, LINE, bottom);
                from += BAR;
            }
        }
        UnderlineStyle::Dashed => {
            let (dash, gap) = (SIZE_TERM_DASH, SIZE_TERM_DASH_GAP);
            let mut from = 0.0;
            while from < span {
                line(from, dash.min(span - from), bottom);
                from += dash + gap;
            }
        }
        UnderlineStyle::Curly => {
            let style = TextUnderline {
                thickness: px(LINE),
                color: Some(color),
                wavy: true,
            };
            let at = origin + point(px(0.0), px(bottom - LINE));
            window.paint_underline(at, px(span), &style);
        }
    }
}

/// A thin thumb along the right edge while the view is scrolled back: bottom is the live screen.
fn paint_scrollbar(
    bar: Scrollbar,
    shift: f32,
    color: Rgb,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let offset = bar.offset as f32 + shift;
    if offset == 0.0 || bar.history == 0 {
        return;
    }
    let track = f32::from(bounds.size.height);
    let total = (bar.history + bar.rows) as f32;
    let thumb = (track * bar.rows as f32 / total).max(BAR * 4.0).min(track);
    let behind = 1.0 - (offset / bar.history as f32).min(1.0);
    let top = (track - thumb) * behind;
    let width = BAR * 2.0;
    let at = bounds.origin + point(bounds.size.width - px(width), px(top));
    let color = color.to_hsla().opacity(OPACITY_TERM_FAINT);
    window.paint_quad(fill(Bounds::new(at, size(px(width), px(thumb))), color));
}

fn paint_cursor(cursor: Cursor, grid: Grid, window: &mut Window) {
    let origin = grid.at(cursor.column, usize::from(cursor.row));
    let color = cursor.color.to_hsla();
    let width = f32::from(cursor.width) * grid.width;
    let cell = size(px(width), px(grid.height));
    let quad = match cursor.shape {
        CursorShape::Block => fill(Bounds::new(origin, cell), color),
        CursorShape::Bar => fill(Bounds::new(origin, size(px(BAR), px(grid.height))), color),
        CursorShape::Underline => {
            let at = origin + point(px(0.0), px(grid.height - BAR));
            fill(Bounds::new(at, size(px(width), px(BAR))), color)
        }
        CursorShape::HollowBlock => {
            outline(Bounds::new(origin, cell), color, gpui::BorderStyle::Solid)
        }
    };
    window.paint_quad(quad);
}

/// The glyph (or block element) under a solid block cursor, repainted in `term-cursor-text` so it
/// reads against the cursor, as Ghostty draws it.
fn paint_under_block_cursor(
    frame: &Frame,
    cursor: Cursor,
    grid: Grid,
    window: &mut Window,
    cx: &mut App,
) {
    let row = usize::from(cursor.row);
    let Some(cell) = frame
        .rows
        .get(row)
        .and_then(|line| line.cells.iter().find(|cell| cell.column == cursor.column))
    else {
        return;
    };
    let mut under = cell.clone();
    under.foreground = cursor.text;
    under.faint = false;
    if !under.blocks.is_empty() {
        paint_blocks(&under, row, grid, window);
    } else if !under.text.is_empty() {
        shape_and_paint(&[&under], grid.at(under.column, row), grid, window, cx);
    }
}

/// An interactive terminal: owns a [`Terminal`], turns mouse, scroll and ⌘C into its
/// calls, and paints it with [`TerminalView`].
pub struct TerminalPane {
    terminal: Terminal,
    focus: FocusHandle,
    /// Where the terminal was last painted, to turn the pointer into a cell.
    bounds: Rc<Slot<Bounds<Pixels>>>,
    /// A selection has begun, so shift-click can extend it.
    anchored: bool,
    /// The left button is down after a click that began a selection.
    dragging: bool,
    /// The cell under the pointer, for ⌘-hover when only ⌘ changes.
    pointer: Option<Point>,
    /// The terminal is showing a hovered link.
    hovering: bool,
    /// The hovered link opens, so the pointer is a hand.
    over_link: bool,
    /// Part of a line the wheel has moved that is not yet a whole one: a mouse wheel and
    /// a program's wheel reports go by lines, so slow scrolls still add up.
    scroll_fraction: f32,
    /// Waits for a trackpad gesture and its momentum to be over, then settles the view.
    settle: Option<Task<()>>,
    /// The button the program has seen go down, so its release is reported too.
    reporting: Option<MouseButton>,
    /// The length in UTF-16 units of the text being composed, for the input method.
    preedit_len: Option<usize>,
    /// The last cell a drag or motion was reported at; the same cell is not reported twice.
    reported_cell: Option<(u16, u16)>,
    /// Focus in and out are reported to the program; set on the first render, which has the window.
    focus_reports: Option<[Subscription; 3]>,
    /// The focus last reported, so the pane's blur and the window's deactivation report once.
    focused: bool,
}

impl TerminalPane {
    pub fn new(terminal: Terminal, cx: &mut Context<'_, Self>) -> Self {
        Self {
            terminal,
            focus: cx.focus_handle(),
            bounds: Rc::default(),
            anchored: false,
            dragging: false,
            pointer: None,
            hovering: false,
            over_link: false,
            scroll_fraction: 0.0,
            settle: None,
            reporting: None,
            preedit_len: None,
            reported_cell: None,
            focus_reports: None,
            focused: false,
        }
    }

    /// The screen, for the owner that reads it.
    pub fn terminal(&self) -> &Terminal {
        &self.terminal
    }

    /// The screen, for the owner that feeds it the program's output.
    pub fn terminal_mut(&mut self) -> &mut Terminal {
        &mut self.terminal
    }

    fn set_preedit(&mut self, text: Option<String>) {
        self.preedit_len = text
            .as_deref()
            .filter(|text| !text.is_empty())
            .map(|text| text.encode_utf16().count());
        self.terminal.set_preedit(text);
    }

    /// Whether this click or drag selects text: when the program has not asked for the mouse,
    /// or Shift is held, which takes the mouse back from it.
    pub(crate) fn selects(&self, modifiers: Modifiers) -> bool {
        !self.terminal.wants_mouse() || modifiers.shift
    }

    /// The cell under `position`, clamped to the grid.
    fn point_at(&self, position: gpui::Point<Pixels>, window: &Window) -> Point {
        let (column, row) = self.cell_at(position, window);
        // Between two lines the rows are drawn lower, and the one above shows at the top.
        let shift = self.terminal.shift();
        let row = if shift == 0.0 {
            i32::from(row)
        } else {
            let (_, height) = cell_metrics(window);
            let down = f32::from(position.y - self.bounds.get().origin.y) / height;
            let last = i32::from(self.terminal.size().rows) - 1;
            ((down - shift).floor() as i32).clamp(-1, last)
        };
        self.terminal.view_point(row, column)
    }

    /// The column and view row under `position`, clamped to the grid.
    fn cell_at(&self, position: gpui::Point<Pixels>, window: &Window) -> (u16, u16) {
        let (width, height) = cell_metrics(window);
        let origin = self.bounds.get().origin;
        let size = self.terminal.size();
        let cell = |distance: Pixels, size: f32| (f32::from(distance) / size).floor().max(0.0);
        let column = cell(position.x - origin.x, width).min(f32::from(size.columns - 1)) as u16;
        let row = cell(position.y - origin.y, height).min(f32::from(size.rows - 1)) as u16;
        (column, row)
    }

    /// Sends a mouse event to the program that asked for the mouse.
    fn report_mouse(
        &mut self,
        button: input::MouseButton,
        action: MouseAction,
        position: gpui::Point<Pixels>,
        modifiers: Modifiers,
        window: &Window,
    ) -> bool {
        let (column, row) = self.cell_at(position, window);
        self.terminal.mouse(MouseReport {
            button,
            action,
            column,
            row,
            modifiers: mods(modifiers),
        })
    }

    fn mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.focus.focus(window, cx);
        let point = self.point_at(event.position, window);
        if event.modifiers.platform {
            if let Some(link) = self.terminal.link_at(point).filter(|link| link.openable) {
                cx.open_url(&link.uri);
            }
            return;
        }
        if !self.selects(event.modifiers) {
            // The program's screen is not the one on view: the click brings it back, and
            // is not reported at a cell the person did not see.
            if self.terminal.scrolled_back() {
                self.terminal.scroll_to_bottom();
                cx.notify();
                return;
            }
            if let Some(button) = report_button(event.button) {
                self.reporting = Some(event.button);
                self.reported_cell = Some(self.cell_at(event.position, window));
                self.report_mouse(
                    button,
                    MouseAction::Press,
                    event.position,
                    event.modifiers,
                    window,
                );
                cx.notify();
            }
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        if event.modifiers.shift && self.anchored {
            self.terminal.select_to(point);
        } else {
            let kind = match (event.click_count.max(1) - 1) % 3 {
                0 => SelectionKind::Simple,
                1 => SelectionKind::Word,
                _ => SelectionKind::Line,
            };
            self.terminal.select_start(point, kind);
            self.anchored = true;
        }
        self.dragging = true;
        cx.notify();
    }

    fn mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let point = self.point_at(event.position, window);
        self.pointer = Some(point);
        if self.terminal.wants_mouse() && !event.modifiers.shift {
            // Reporting would pull the view off the history being read.
            if self.terminal.scrolled_back() {
                return;
            }
            let cell = self.cell_at(event.position, window);
            if self.reported_cell != Some(cell) {
                self.reported_cell = Some(cell);
                let (button, action) = match event.pressed_button.and_then(report_button) {
                    Some(button) => (button, MouseAction::Drag),
                    None => (input::MouseButton::Motionless, MouseAction::Move),
                };
                self.report_mouse(button, action, event.position, event.modifiers, window);
            }
            return;
        }
        if self.dragging && event.pressed_button == Some(MouseButton::Left) {
            self.terminal.select_to(point);
            cx.notify();
        } else {
            self.update_hover(event.modifiers, cx);
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, window: &mut Window, _cx: &mut Context<'_, Self>) {
        if self.reporting == Some(event.button) {
            self.reporting = None;
            if let Some(button) = report_button(event.button) {
                self.report_mouse(
                    button,
                    MouseAction::Release,
                    event.position,
                    event.modifiers,
                    window,
                );
            }
        } else if event.button == MouseButton::Left {
            self.dragging = false;
        }
    }

    /// ⌘ over a link underlines it; without ⌘ nothing is hovered.
    fn update_hover(&mut self, modifiers: Modifiers, cx: &mut Context<'_, Self>) {
        let target = self.pointer.filter(|_| modifiers.platform);
        if target.is_none() && !self.hovering {
            return;
        }
        self.terminal.set_link_hover(target);
        self.hovering = target.is_some();
        self.over_link = target
            .and_then(|point| self.terminal.link_at(point))
            .is_some_and(|link| link.openable);
        cx.notify();
    }

    fn scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let (_, height) = cell_metrics(window);
        let delta = event.delta.pixel_delta(px(height));
        // macOS turns Shift+wheel on a mouse into a horizontal scroll; Shift is how the
        // scrollback is kept from a program that has the mouse, so it still scrolls.
        let moved = if event.modifiers.shift && delta.y == px(0.0) {
            f32::from(delta.x)
        } else {
            f32::from(delta.y)
        };
        // A trackpad moves the scrollback by pixels; Shift keeps it from the program.
        let pixels = matches!(event.delta, ScrollDelta::Pixels(_));
        if pixels && (event.modifiers.shift || !self.terminal.takes_wheel()) {
            self.scroll_fraction = 0.0;
            self.terminal.scroll_by(moved / height);
            self.settle_when_quiet(cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        self.scroll_fraction += moved / height;
        let lines = self.scroll_fraction.trunc();
        self.scroll_fraction -= lines;
        if lines == 0.0 {
            return;
        }
        let lines = lines as i32;
        // A program that asked for the mouse, or a full-screen one that takes the wheel as
        // arrows, gets one report per line; Shift keeps the scrollback.
        let button = if lines > 0 {
            input::MouseButton::WheelUp
        } else {
            input::MouseButton::WheelDown
        };
        let taken = !event.modifiers.shift
            && self.report_mouse(
                button,
                MouseAction::Press,
                event.position,
                event.modifiers,
                window,
            );
        if taken {
            for _ in 1..lines.abs() {
                self.report_mouse(
                    button,
                    MouseAction::Press,
                    event.position,
                    event.modifiers,
                    window,
                );
            }
        } else {
            self.terminal.scroll(lines);
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Settles the view on a whole line once no scroll has come for a short while. The
    /// end of a gesture is no sign of this: momentum follows it.
    fn settle_when_quiet(&mut self, cx: &mut Context<'_, Self>) {
        self.settle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE_AFTER).await;
            // A pane that is gone has nothing to settle.
            let _ = this.update(cx, |this, cx| {
                this.terminal.settle();
                cx.notify();
            });
        }));
    }

    /// Puts the selection on the clipboard, if there is one.
    pub fn copy(&self, cx: &mut Context<'_, Self>) {
        if let Some(text) = self.terminal.selection_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Types the clipboard's text into the program.
    pub fn paste(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.terminal.paste(&text);
            cx.notify();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<'_, Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.platform {
            // ⌘C and ⌘V are the pane's; every other ⌘ shortcut is the app's.
            match keystroke.key.as_str() {
                "c" => {
                    self.copy(cx);
                    cx.stop_propagation();
                }
                "v" => {
                    self.paste(cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }
        let kind = if event.is_held {
            KeyKind::Repeat
        } else {
            KeyKind::Press
        };
        let Some(key) = key_from(keystroke, kind) else {
            return;
        };
        // Typed text goes through the input method, which composes dead keys and CJK; it
        // arrives in `replace_text_in_range`.
        if input::is_typed_text(&key, self.terminal.reports_all_keys()) {
            return;
        }
        self.terminal.key(&key);
        cx.stop_propagation();
        cx.notify();
    }

    fn key_up(&mut self, event: &KeyUpEvent, _window: &mut Window, cx: &mut Context<'_, Self>) {
        if event.keystroke.modifiers.platform {
            return;
        }
        if let Some(key) = key_from(&event.keystroke, KeyKind::Release) {
            self.terminal.key(&key);
            cx.stop_propagation();
        }
    }

    /// Reports focus in and out to the program once the window is known: the pane holds
    /// focus only while it has the focus handle and its window is the active one.
    fn report_focus(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.focus_reports.is_some() {
            return;
        }
        // GPUI turns these listeners on only after this draw, so a pane focused before
        // its first draw would miss its own focus event: start from what holds now.
        // Unreported: a report goes out only when focus changes, as in xterm.
        self.focused = window.is_window_active() && self.focus.is_focused(window);
        let focus = self.focus.clone();
        self.focus_reports = Some([
            cx.on_focus(&focus, window, |this, window, _| this.set_focused(window)),
            cx.on_blur(&focus, window, |this, window, _| this.set_focused(window)),
            cx.observe_window_activation(window, |this, window, _| this.set_focused(window)),
        ]);
    }

    fn set_focused(&mut self, window: &Window) {
        let focused = window.is_window_active() && self.focus.is_focused(window);
        if focused != self.focused {
            self.focused = focused;
            self.terminal.focus(focused);
        }
    }
}

/// The pointer button a program is told about; the others (back, forward) are the app's.
fn report_button(button: MouseButton) -> Option<input::MouseButton> {
    match button {
        MouseButton::Left => Some(input::MouseButton::Left),
        MouseButton::Middle => Some(input::MouseButton::Middle),
        MouseButton::Right => Some(input::MouseButton::Right),
        _ => None,
    }
}

fn mods(modifiers: Modifiers) -> Mods {
    Mods {
        shift: modifiers.shift,
        alt: modifiers.alt,
        ctrl: modifiers.control,
        logo: modifiers.platform,
    }
}

/// The key a GPUI keystroke is: its name is the key on the cap, not what it types.
fn key_from(keystroke: &Keystroke, kind: KeyKind) -> Option<Key> {
    let code = match keystroke.key.as_str() {
        "enter" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "backspace" => KeyCode::Backspace,
        "escape" => KeyCode::Escape,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "insert" => KeyCode::Insert,
        "delete" => KeyCode::Delete,
        "space" => KeyCode::Char(' '),
        name => {
            let function = name
                .strip_prefix('f')
                .and_then(|n| n.parse::<u8>().ok())
                .filter(|n| (1..=12).contains(n));
            match function {
                Some(n) => KeyCode::F(n),
                None => {
                    let mut chars = name.chars();
                    match (chars.next(), chars.next()) {
                        (Some(c), None) => KeyCode::Char(c),
                        _ => return None,
                    }
                }
            }
        }
    };
    let text = keystroke
        .key_char
        .clone()
        .filter(|text| !text.is_empty())
        .or_else(|| (code == KeyCode::Char(' ')).then(|| " ".to_string()));
    Some(Key {
        code,
        text,
        modifiers: mods(keystroke.modifiers),
        kind,
    })
}

/// The input method's side of the pane. The terminal has no editable text, so only the
/// composition and the committed text matter.
impl EntityInputHandler for TerminalPane {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        _adjusted: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) -> Option<Range<usize>> {
        self.preedit_len.map(|len| 0..len)
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) {
        self.set_preedit(None);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.preedit_len = None;
        self.terminal.commit_text(text);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.set_preedit(Some(new_text.to_string()));
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) -> Option<Bounds<Pixels>> {
        // The candidate window opens under the composed text, at the cursor even when the
        // program hid it.
        let frame = self.terminal.frame();
        let (column, row, shift) = match (&frame.preedit, frame.cursor) {
            (Some(preedit), _) => (preedit.column, preedit.row, frame.preedit_shift(preedit)),
            (None, Some(cursor)) => (cursor.column, cursor.row, frame.shift),
            (None, None) => return None,
        };
        let (width, height) = cell_metrics(window);
        let origin = self.bounds.get().origin
            + point(
                px(f32::from(column) * width),
                px((f32::from(row) + shift) * height),
            );
        Some(Bounds::new(origin, size(px(width), px(height))))
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) -> Option<usize> {
        None
    }
}

impl Focusable for TerminalPane {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.report_focus(window, cx);
        let frame = self.terminal.frame().clone();
        let bounds = self.bounds.clone();
        let focus = self.focus.clone();
        let pane_entity: Entity<Self> = cx.entity();
        let pane = div()
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_scroll_wheel(cx.listener(Self::scroll_wheel))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                this.update_hover(event.modifiers, cx);
            }))
            .child(TerminalView::new(&frame))
            // Records where the terminal sits, for the next mouse event. Pinned to the
            // corner: an absolute element with no offsets sits after the terminal view.
            .child(
                canvas(
                    move |area, _, _| bounds.set(area),
                    move |area, (), window, cx| {
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(area, pane_entity.clone()),
                            cx,
                        );
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );
        if self.over_link {
            pane.cursor_pointer()
        } else {
            pane
        }
    }
}
