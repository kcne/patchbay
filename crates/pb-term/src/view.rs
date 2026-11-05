//! Draws a [`Frame`] as a GPUI element: backgrounds, block geometry, text,
//! underlines, cursor. Sizes and the font come from `pb-theme`.

use gpui::{
    App, Bounds, Context, FocusHandle, Focusable, Render, Font, FontStyle, FontWeight, Hsla, IntoElement, Pixels, RenderOnce, SharedString,
    Size, Styled, TextAlign, TextRun, UnderlineStyle as TextUnderline, Window, canvas, fill, font,
    outline, point, px, size,
};

use crate::{GridSize, Terminal};
use crate::frame::{Cell, Cursor, CursorShape, Frame, Underline, UnderlineStyle};

use pb_theme::{
    OPACITY_TERM_FAINT, SIZE_TERM_ADVANCE, SIZE_TERM_BAR as BAR, SIZE_TERM_DASH,
    SIZE_TERM_DASH_GAP, SIZE_TERM_LINE as LINE,
};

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
    for (row, line) in frame.rows.iter().enumerate() {
        paint_backgrounds(&line.cells, row, grid, window);
        for cell in &line.cells {
            paint_blocks(cell, row, grid, window);
        }
        paint_text(&line.cells, row, grid, window, cx);
        for cell in &line.cells {
            paint_lines(cell, row, grid, window);
        }
    }
    if let Some(cursor) = frame.cursor {
        paint_cursor(cursor, grid, window);
        if cursor.shape == CursorShape::Block {
            paint_under_block_cursor(frame, cursor, grid, window, cx);
        }
    }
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
}

impl TerminalPane {
    pub fn new(terminal: Terminal, cx: &mut Context<'_, Self>) -> Self {
        Self {
            terminal,
            focus: cx.focus_handle(),
        }
    }

    /// The screen, for the owner that feeds it the program's output.
    pub fn terminal_mut(&mut self) -> &mut Terminal {
        &mut self.terminal
    }
}

impl Focusable for TerminalPane {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalPane {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        todo!();
        #[allow(unreachable_code)]
        gpui::div()
    }
}
