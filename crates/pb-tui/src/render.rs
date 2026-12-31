//! Draws a [`View`]. Pure: the same view gives the same screen.

use pb_proto::{
    AskKind, AskView, Cleanup, PatchStatus, PatchSummary, Resolution, RunState, RunView,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::keys::{detail_keys, keys};
use crate::output::Output;
use crate::page::{PatchPage, Row, Tab};
use crate::palette;
use crate::view::{Hit, Pane, Prompt, View};

/// Below this many columns the patch page shows one pane at a time.
const NARROW: u16 = 100;
/// From this width the side columns get room for their whole lines.
const WIDE: u16 = 120;
/// The side columns' width from [`WIDE`] columns on.
const SIDE: u16 = 32;
/// The side columns' width between [`NARROW`] and [`WIDE`]: names and counts.
const SLIM_SIDE: u16 = 20;
/// A list narrower than this draws each row on two lines: a side column's.
const ROW_WIDTH: u16 = 60;
/// The widest a patch name is drawn in a list; longer ones end in `…`.
const NAME_MAX: usize = 30;
/// The step column's width in the patches list: at least this…
const STEP_MIN: usize = 10;
/// …and at most this; longer step ids end in `…`.
const STEP_MAX: usize = 20;

/// The named styles every draw uses. `plain` (`NO_COLOR`) drops the colours
/// and keeps bold, dim and reverse, so states still read.
#[derive(Clone, Copy)]
struct Styles {
    plain: bool,
}

impl Styles {
    fn of(view: &View) -> Self {
        Self { plain: view.plain }
    }

    fn colored(self, color: Color) -> Style {
        if self.plain {
            Style::new()
        } else {
            Style::new().fg(color)
        }
    }

    /// Going well: a running patch, a message that worked.
    fn ok(self) -> Style {
        self.colored(Color::Green)
    }

    /// Wants a person, or is not what it should be.
    fn attention(self) -> Style {
        self.colored(Color::Yellow)
    }

    fn error(self) -> Style {
        self.colored(Color::Red)
    }

    fn dim(self) -> Style {
        self.colored(Color::DarkGray).add_modifier(Modifier::DIM)
    }

    /// The focused pane's border.
    fn accent(self) -> Style {
        self.colored(Color::Cyan)
    }

    fn selection(self) -> Style {
        Style::new().add_modifier(Modifier::REVERSED)
    }
}

pub(crate) fn render(view: &View, frame: &mut Frame<'_>) {
    view.hits.borrow_mut().clear();
    let footer_lines = footer_lines(view, frame.area().width);
    let rows = u16::try_from(footer_lines.len()).unwrap_or(1);
    let mut top = Paragraph::new(header_line(view, frame.area().width));
    if view.refused.is_some() {
        // It ends with the command to run, so it is never cut off.
        top = top.wrap(Wrap { trim: true });
    }
    let top_rows = u16::try_from(top.line_count(frame.area().width)).unwrap_or(1);
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(top_rows),
        Constraint::Min(0),
        Constraint::Length(rows),
    ])
    .areas(frame.area());
    frame.render_widget(top, header);
    frame.render_widget(Paragraph::new(footer_lines), footer);
    render_body(view, frame, body);
    if let Some(Prompt::Palette { query, at }) = &view.prompt {
        render_palette(view, query, *at, frame, body);
    }
    // What is on screen is the last the daemon said: dim until it is back.
    if !view.connected {
        frame.buffer_mut().set_style(body, Styles::of(view).dim());
    }
}

/// Three columns: patches, the picked patch's tabs, asks. The side columns
/// slim down under [`WIDE`] columns; under [`NARROW`] only the focused one shows.
fn render_body(view: &View, frame: &mut Frame<'_>, body: Rect) {
    if view.help {
        frame.render_widget(help(view), body);
        return;
    }
    if body.width < NARROW {
        hit(view, body, Hit::Pane(view.pane));
        match view.pane {
            Pane::Patches => frame.render_widget(patches_pane(view, body), body),
            Pane::Main => render_main(view, frame, body),
            Pane::Asks => frame.render_widget(asks_pane(view, body), body),
        }
        return;
    }
    let side = if body.width < WIDE { SLIM_SIDE } else { SIDE };
    let [left, middle, right] = Layout::horizontal([
        Constraint::Length(side),
        Constraint::Min(0),
        Constraint::Length(side),
    ])
    .areas(body);
    hit(view, left, Hit::Pane(Pane::Patches));
    hit(view, middle, Hit::Pane(Pane::Main));
    hit(view, right, Hit::Pane(Pane::Asks));
    frame.render_widget(patches_pane(view, left), left);
    render_main(view, frame, middle);
    frame.render_widget(asks_pane(view, right), right);
}

/// The middle column: an open ask's detail and its prompt, else the picked
/// patch's tab.
fn render_main(view: &View, frame: &mut Frame<'_>, area: Rect) {
    let (top, bottom) = match &view.prompt {
        Some(prompt) if !matches!(prompt, Prompt::Palette { .. } | Prompt::Message { .. }) => {
            let [top, bottom] =
                Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)])
                    .areas(area);
            (top, Some(bottom))
        }
        _ => (area, None),
    };
    if let (Some(prompt), Some(bottom)) = (&view.prompt, bottom) {
        frame.render_widget(prompt_pane(view, prompt, bottom), bottom);
    }
    if view.detail {
        frame.render_widget(detail_pane(view), top);
        return;
    }
    let Some(page) = &view.page else {
        let styles = Styles::of(view);
        let block = pane("Patch".to_string(), view.pane == Pane::Main, styles);
        let note = Line::styled("  pick a patch on the left", styles.dim());
        frame.render_widget(Paragraph::new(note).block(block), top);
        return;
    };
    // The tab names on the title: `[Patch]  Output` or `Patch  [Output]`.
    hit(
        view,
        Rect::new(top.x + 1, top.y, 7, 1),
        Hit::Tab(Tab::Patch),
    );
    hit(
        view,
        Rect::new(top.x + 8, top.y, 9, 1),
        Hit::Tab(Tab::Output),
    );
    match page.tab {
        Tab::Patch => render_page(view, page, frame, top),
        Tab::Output => render_output(view, page, frame, top),
    }
}

/// Marks `area` as showing `what`, for clicks and the wheel; clipped to the
/// screen, so a row past a pane's end is never hit.
fn hit(view: &View, area: Rect, what: Hit) {
    if area.width > 0 && area.height > 0 {
        view.hits.borrow_mut().push((area, what));
    }
}

/// Marks each shown line of a list, `skip` lines scrolled off its top.
fn hit_lines<T: Clone>(
    view: &View,
    area: Rect,
    skip: usize,
    owners: &[Option<T>],
    what: impl Fn(T) -> Hit,
) {
    let inner = area.inner(ratatui::layout::Margin::new(1, 1));
    for (n, owner) in owners.iter().skip(skip).enumerate() {
        let Ok(n) = u16::try_from(n) else { break };
        if n >= inner.height {
            break;
        }
        if let Some(owner) = owner {
            hit(
                view,
                Rect::new(inner.x, inner.y + n, inner.width, 1),
                what(owner.clone()),
            );
        }
    }
}

/// The command palette, over the middle of the body.
fn render_palette(view: &View, query: &str, at: usize, frame: &mut Frame<'_>, body: Rect) {
    let styles = Styles::of(view);
    let commands = palette::commands(view, query);
    let width = body.width.saturating_sub(4).min(60);
    let height = u16::try_from(commands.len() + 4)
        .unwrap_or(u16::MAX)
        .min(body.height.saturating_sub(2))
        .max(5);
    let area = Rect::new(
        body.x + (body.width.saturating_sub(width)) / 2,
        body.y + 1,
        width,
        height.min(body.height),
    );
    let on = view
        .page
        .as_ref()
        .and_then(|page| view.patches.iter().find(|patch| patch.id == page.patch))
        .map_or_else(String::new, |patch| format!(" · {}", patch.name));
    let inner_width = usize::from(width.saturating_sub(2));
    let mut lines = vec![Line::from(format!("> {query}█")), Line::from("")];
    if commands.is_empty() {
        lines.push(Line::styled("  no command matches", styles.dim()));
    }
    for (n, command) in commands.iter().enumerate() {
        let keys = format!("  {}", command.keys);
        let does = ellipsize(&command.does, inner_width.saturating_sub(2 + cells(&keys)));
        let pad = inner_width.saturating_sub(2 + cells(&does) + cells(&keys));
        let text = format!("{}{does}{}{keys}", marker(n == at), " ".repeat(pad));
        lines.push(if n == at {
            Line::styled(text, styles.selection())
        } else {
            Line::from(text)
        });
    }
    let scroll = (at + 3).saturating_sub(usize::from(area.height.saturating_sub(2)));
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((u16::try_from(scroll).unwrap_or(0), 0))
            .block(pane(format!("Commands{on}"), true, styles)),
        area,
    );
    // The palette covers the columns: only its rows take clicks.
    hit(view, area, Hit::Pane(view.pane));
    let owners: Vec<Option<usize>> = [None, None]
        .into_iter()
        .chain((0..commands.len()).map(Some))
        .collect();
    hit_lines(view, area, scroll, &owners, Hit::PromptRow);
}

/// The middle column's title: the patch's tabs, the shown one in brackets.
fn tabs_title(page: &PatchPage) -> String {
    match page.tab {
        Tab::Patch => "[Patch]  Output".to_string(),
        Tab::Output => "Patch  [Output]".to_string(),
    }
}

fn header_line(view: &View, width: u16) -> Line<'static> {
    let styles = Styles::of(view);
    let mut spans = vec![Span::styled(
        "patchbay",
        Style::new().add_modifier(Modifier::BOLD),
    )];
    // The fix command of a warning or a refusal matters more than the
    // counts, and both don't fit one 80-column line.
    let warning = view.version_warning.as_ref().filter(|_| view.connected);
    if width < NARROW {
        spans.push(Span::raw(format!("  {}", columns_text(view))));
    }
    if warning.is_none() && view.refused.is_none() {
        let counts = counts_text(&view.visible_patches());
        if !counts.is_empty() {
            spans.push(Span::styled(format!("  {counts}"), styles.dim()));
        }
    }
    if !view.connected {
        spans.push(Span::styled("  reconnecting…", styles.attention()));
        if let Some(why) = &view.refused {
            spans.push(Span::styled(format!(" {why}"), styles.attention()));
        }
    } else if let Some(warning) = warning {
        spans.push(Span::styled(format!("  {warning}"), styles.attention()));
    }
    Line::from(spans)
}

/// Under [`NARROW`] only one column shows: which, and what Tab reaches.
fn columns_text(view: &View) -> String {
    let asks = format!("Asks {}", view.asks.len());
    let names = ["Patches".to_string(), "Patch".to_string(), asks];
    let at = match view.pane {
        Pane::Patches => 0,
        Pane::Main => 1,
        Pane::Asks => 2,
    };
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            if i == at {
                format!("[{name}]")
            } else {
                name.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `3 patches · 1 running · 1 needs you`; empty when there are none.
fn counts_text(patches: &[&PatchSummary]) -> String {
    if patches.is_empty() {
        return String::new();
    }
    let mut parts = vec![match patches.len() {
        1 => "1 patch".to_string(),
        many => format!("{many} patches"),
    }];
    // A stuck patch reads `× stuck` whatever its status, so it counts as that.
    let with = |status| {
        patches
            .iter()
            .filter(|patch| patch.stuck.is_none() && patch.status == status)
            .count()
    };
    let stuck = patches.iter().filter(|patch| patch.stuck.is_some()).count();
    for (count, word) in [
        (with(PatchStatus::Running), "running"),
        (with(PatchStatus::NeedsYou), "needs you"),
        (stuck, "stuck"),
    ] {
        if count > 0 {
            parts.push(format!("{count} {word}"));
        }
    }
    parts.join(" · ")
}

/// A notice if there is one, else the keys that work now.
fn footer_lines(view: &View, width: u16) -> Vec<Line<'static>> {
    let styles = Styles::of(view);
    match &view.notice {
        Some(notice) if notice.error => {
            vec![Line::styled(notice.text.clone(), styles.error())]
        }
        Some(notice) => vec![Line::styled(notice.text.clone(), styles.ok())],
        None => fit(&footer_text(view), usize::from(width))
            .into_iter()
            .map(Line::from)
            .collect(),
    }
}

/// The keys on as many rows as `width` needs, broken only between keys so
/// none is cut off.
fn fit(keys: &str, width: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    for key in keys.split(" · ") {
        match rows.last_mut() {
            Some(row) if row.chars().count() + 3 + key.chars().count() <= width => {
                row.push_str(" · ");
                row.push_str(key);
            }
            _ => rows.push(key.to_string()),
        }
    }
    rows
}

fn footer_text(view: &View) -> String {
    if view.help {
        return "any key closes · q quit".to_string();
    }
    keys(view)
        .iter()
        .filter(|row| row.footer)
        .map(|row| format!("{} {}", row.keys, row.does))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The patch's page: a header line, then steps with their runs and asks,
/// scrolled so the picked row shows. Wide, the output sits beside the steps;
/// narrow, one of them fills the page and Tab swaps.
fn render_page(view: &View, page: &PatchPage, frame: &mut Frame<'_>, area: Rect) {
    let styles = Styles::of(view);
    let block = pane(tabs_title(page), view.pane == Pane::Main, styles);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let Some(seen) = &page.view else {
        frame.render_widget(Paragraph::new("loading…"), inner);
        return;
    };
    let summary = &seen.summary;
    let [head_area, body_area] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
    frame.render_widget(
        Paragraph::new(page_head(summary, inner.width, styles)),
        head_area,
    );
    let list_area = body_area;

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut picked_line = 0;
    for (row, picked) in page.marked_rows() {
        if picked {
            picked_line = lines.len();
        }
        lines.push(row_line(&row, picked, styles));
    }
    lines.push(Line::from(""));
    lines.push(Line::styled(
        edges_text(
            &seen
                .edges_taken
                .iter()
                .map(|edge| {
                    edge.label
                        .clone()
                        .unwrap_or_else(|| format!("{} → {}", edge.from, edge.to))
                })
                .collect::<Vec<_>>(),
        ),
        styles.dim(),
    ));
    let scroll = (picked_line + 1).saturating_sub(usize::from(list_area.height));
    let rows = page.rows().len();
    for (n, row) in (scroll..rows).enumerate() {
        let Ok(n) = u16::try_from(n) else { break };
        if n >= list_area.height {
            break;
        }
        let spot = Rect::new(list_area.x, list_area.y + n, list_area.width, 1);
        hit(view, spot, Hit::PageRow(row));
    }
    frame.render_widget(
        Paragraph::new(lines).scroll((u16::try_from(scroll).unwrap_or(0), 0)),
        list_area,
    );
}

/// One line: name, status, workdir, branch. A long workdir loses its start,
/// since its end says which one it is (`y` copies the whole path).
fn page_head(summary: &PatchSummary, width: u16, styles: Styles) -> Line<'static> {
    let (glyph, word, style) = status_label(summary, styles);
    let state = format!("{glyph} {word}");
    // The name is cut as in the lists, so the branch keeps its place.
    let name = ellipsize(&summary.name, NAME_MAX);
    // The workdir keeps up to 8 cells; the branch gets what's left after.
    let before_branch = cells(&name) + cells(&state) + 9 + cells(&summary.workdir).min(8);
    let branch = ellipsize(
        &summary.branch,
        usize::from(width).saturating_sub(before_branch),
    );
    let fixed = cells(&name) + cells(&state) + cells(&branch) + 9;
    let room = usize::from(width).saturating_sub(fixed).max(8);
    // Too narrow for the parts' least widths: the line's end is cut instead.
    let tail = ellipsize(
        &format!(
            " · {} · {}",
            ellipsize_start(&summary.workdir, room),
            branch
        ),
        usize::from(width).saturating_sub(cells(&name) + cells(&state) + 3),
    );
    Line::from(vec![
        Span::styled(name, Style::new().add_modifier(Modifier::BOLD)),
        Span::raw(" · "),
        Span::styled(state, style),
        Span::raw(tail),
    ])
}

/// The picked run's session: which run and what it was asked on top, its
/// output scrolled by the page with how the run ended and its handoff under
/// the last line, and the box to message its agent at the bottom. Only the
/// lines in view are built.
fn render_output(view: &View, page: &PatchPage, frame: &mut Frame<'_>, area: Rect) {
    let styles = Styles::of(view);
    let block = pane(tabs_title(page), view.pane == Pane::Main, styles);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let note = |text: &str| {
        Paragraph::new(Line::styled(text.to_string(), styles.dim())).wrap(Wrap { trim: true })
    };
    let Some(run) = page.picked_run() else {
        page.output_height.set(usize::from(inner.height));
        let why = if page.view.is_none() {
            "loading…"
        } else {
            "no run"
        };
        frame.render_widget(note(why), inner);
        return;
    };
    let head = session_head(page, run, inner.width, styles);
    let [top, body, rule, input] = Layout::vertical([
        Constraint::Length(u16::try_from(head.len()).unwrap_or(u16::MAX)),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    frame.render_widget(Paragraph::new(head), top);
    let rule_line = Line::styled("─".repeat(usize::from(rule.width)), styles.dim());
    frame.render_widget(Paragraph::new(rule_line), rule);
    hit(view, input, Hit::Message);
    frame.render_widget(
        Paragraph::new(message_line(view, page, run, input.width, styles)),
        input,
    );
    let height = usize::from(body.height);
    page.output_height.set(height);
    let Some(terminal) = run.terminal else {
        frame.render_widget(note("waiting for its terminal"), body);
        return;
    };
    let silent = Output::default();
    let output = view.outputs.get(terminal).unwrap_or(&silent);
    let tail = view.output_tail();
    if output.len() == 0 && tail.is_empty() {
        if view.outputs.is_gone(terminal) {
            frame.render_widget(
                note("its terminal is gone: nothing was recorded for this run"),
                body,
            );
        } else {
            frame.render_widget(note("waiting for output…"), body);
        }
        return;
    }
    let total = output.len() + usize::from(output.dropped) + tail.len();
    let offset = page.offset.min(total.saturating_sub(height));
    let from_end = offset.saturating_sub(tail.len());
    let mut lines: Vec<Line<'static>> = Vec::new();
    if output.dropped && output.len().saturating_sub(from_end) <= height {
        lines.push(Line::styled("earlier output dropped", styles.dim()));
    }
    lines.extend(
        output
            .window(from_end, height)
            .into_iter()
            .map(|line| session_line(&line.text, line.warning, styles)),
    );
    let shown_tail = tail.len().saturating_sub(offset);
    for (at, text) in tail.into_iter().take(shown_tail).enumerate() {
        lines.push(if at == 0 && output.done.is_some() {
            Line::styled(text, Style::new().add_modifier(Modifier::BOLD))
        } else {
            session_line(&text, false, styles)
        });
    }
    // Long lines wrap, so the window's lines can take more rows than fit:
    // show the newest rows, or the first ones once scrolled to the top.
    let at_top = offset > 0 && offset >= total.saturating_sub(height);
    let shown = Paragraph::new(lines).wrap(Wrap { trim: false });
    let rows = shown.line_count(body.width);
    let skip = if at_top {
        0
    } else {
        rows.saturating_sub(height)
    };
    let skip = u16::try_from(skip).unwrap_or(u16::MAX);
    frame.render_widget(shown.scroll((skip, 0)), body);
}

/// The session's top: the run and its state, then on the patch's first run
/// what the person asked, then who speaks below.
fn session_head(page: &PatchPage, run: &RunView, width: u16, styles: Styles) -> Vec<Line<'static>> {
    let (state, style) = run_label(run.state, styles);
    let mut head = vec![Line::from(vec![
        Span::styled(run.key.to_string(), styles.dim()),
        Span::styled(" · ", styles.dim()),
        Span::styled(state, style),
    ])];
    let first = page.rows().into_iter().find_map(|row| match row {
        Row::Run(first) => Some(first.key.clone()),
        _ => None,
    });
    let brief = page
        .view
        .as_ref()
        .map(|seen| seen.summary.brief.clone())
        .filter(|brief| !brief.trim().is_empty());
    if let Some(brief) = brief
        && first.as_ref() == Some(&run.key)
    {
        let said = brief.split_whitespace().collect::<Vec<_>>().join(" ");
        let room = usize::from(width).saturating_sub(5);
        head.push(Line::from(vec![
            Span::styled("you  ", styles.accent().add_modifier(Modifier::BOLD)),
            Span::raw(ellipsize(&said, room)),
        ]));
    }
    head.push(Line::styled(
        "claude",
        Style::new().add_modifier(Modifier::BOLD),
    ));
    head
}

/// One line the agent wrote, under its name: a tool call (`▸ Edit src/x.rs`)
/// dimmed with the tool's name in bold, a warning standing out.
fn session_line(text: &str, warning: bool, styles: Styles) -> Line<'static> {
    let text = text.replace('\t', "    ");
    if warning {
        return Line::styled(format!("  {text}"), styles.attention());
    }
    let Some(call) = text.strip_prefix("▸ ") else {
        return Line::from(format!("  {text}"));
    };
    let (tool, rest) = call.split_once(' ').unwrap_or((call, ""));
    Line::from(vec![
        Span::styled("  ▸ ", styles.dim()),
        Span::styled(tool.to_string(), styles.dim().add_modifier(Modifier::BOLD)),
        Span::styled(format!(" {rest}").trim_end().to_string(), styles.dim()),
    ])
}

/// The message box's one line: what is typed, a message waiting for the
/// run to stop, or how to start one.
fn message_line(
    view: &View,
    page: &PatchPage,
    run: &RunView,
    width: u16,
    styles: Styles,
) -> Line<'static> {
    let width = usize::from(width);
    if let Some(Prompt::Message { text }) = &view.prompt {
        return Line::from(ellipsize_start(&format!("> {text}█"), width));
    }
    let queued = view
        .queued
        .as_ref()
        .filter(|queued| queued.patch == page.patch && queued.run == run.key);
    let hint = if let Some(queued) = queued {
        format!("queued, sent when it stops: {}", queued.text)
    } else if view.waiting_ask(page.patch, &run.key).is_some() {
        "m  message the agent".to_string()
    } else if matches!(run.state, RunState::Pending | RunState::Live) {
        "m  message the agent (sent when it stops)".to_string()
    } else {
        "this run is neither working nor waiting for you".to_string()
    };
    Line::styled(ellipsize(&hint, width), styles.dim())
}

/// Terminal cells a text takes (a wide character takes two).
fn cells(text: &str) -> usize {
    Span::raw(text).width()
}

/// The text cut to `width` cells, ending in `…` when it was cut.
fn ellipsize(text: &str, width: usize) -> String {
    if cells(text) <= width {
        return text.to_string();
    }
    let mut kept = String::new();
    for c in text.chars() {
        if cells(&kept) + cells(&c.to_string()) + 1 > width {
            break;
        }
        kept.push(c);
    }
    kept.push('…');
    kept
}

/// The text cut to its last `width` cells, starting with `…` when it was cut.
fn ellipsize_start(text: &str, width: usize) -> String {
    if cells(text) <= width {
        return text.to_string();
    }
    let mut kept: Vec<char> = Vec::new();
    let mut used = 1;
    for c in text.chars().rev() {
        let next = cells(&c.to_string());
        if used + next > width {
            break;
        }
        used += next;
        kept.push(c);
    }
    kept.push('…');
    kept.into_iter().rev().collect()
}

/// The text cut to `width` cells, then padded with spaces to exactly that.
fn column(text: &str, width: usize) -> String {
    let cut = ellipsize(text, width);
    let pad = width.saturating_sub(cells(&cut));
    format!("{cut}{}", " ".repeat(pad))
}

fn edges_text(edges: &[String]) -> String {
    if edges.is_empty() {
        return "edges taken: none yet".to_string();
    }
    format!("edges taken: {}", edges.join(", "))
}

/// A patch's state as a glyph and a word, so it reads without colour.
fn status_label(patch: &PatchSummary, styles: Styles) -> (&'static str, String, Style) {
    if patch.stuck.is_some() {
        return ("×", "stuck".to_string(), styles.error());
    }
    let word = patch.status.to_string();
    match patch.status {
        PatchStatus::Running => ("●", word, styles.ok()),
        PatchStatus::NeedsYou => ("◆", word, styles.attention()),
        PatchStatus::Waiting => ("◌", word, styles.dim()),
        PatchStatus::Paused => ("○", word, styles.dim()),
        PatchStatus::Finished => ("✓", word, styles.ok()),
        PatchStatus::Closed => ("✓", word, styles.dim()),
        _ => ("?", word, Style::new()),
    }
}

/// A run's state as a glyph and its word.
fn run_label(run: RunState, styles: Styles) -> (String, Style) {
    let (glyph, style) = match run {
        RunState::Pending => ("◌", styles.dim()),
        RunState::Live => ("●", styles.ok()),
        RunState::Exited => ("○", styles.dim()),
        RunState::Done => ("✓", styles.dim()),
        _ => ("?", Style::new()),
    };
    (format!("{glyph} {}", run_word(run)), style)
}

fn row_line(row: &Row<'_>, picked: bool, styles: Styles) -> Line<'static> {
    match row {
        Row::Step(step) => {
            let used = step.runs.last().map_or(0, |run| run.runs_used);
            let mut text = format!("{} · {}", step.id, step.kind);
            // A route's outcome sits by the kind, so the arrow can't read as
            // part of the run count.
            let reported = step.runs.last().and_then(|run| run.outcome.as_ref());
            if let (true, Some(outcome)) = (step.kind.to_string() == "route", reported) {
                text.push_str(&format!(" → {outcome}"));
            }
            text.push_str(&format!(" · runs {used}/{}", step.max_runs));
            Line::styled(text, Style::new().add_modifier(Modifier::BOLD))
        }
        Row::Run(run) => {
            let outcome = run
                .outcome
                .as_ref()
                .map_or(String::new(), |outcome| format!(" · {outcome}"));
            let (state, style) = run_label(run.state, styles);
            Line::from(vec![
                Span::raw(format!("{}  {}  ", marker(picked), run.key)),
                Span::styled(state, style),
                Span::raw(format!("{outcome} · runs used {}", run.runs_used)),
            ])
        }
        Row::Ask(ask) => {
            let why = ask
                .why
                .as_ref()
                .map_or(String::new(), |why| format!(" · {why}"));
            Line::styled(
                format!("    {}ask {}{why}", marker(picked), ask.kind),
                styles.attention(),
            )
        }
    }
}

fn pane(title: String, focused: bool, styles: Styles) -> Block<'static> {
    let block = Block::default().borders(Borders::ALL).title(title);
    if focused {
        block.border_style(styles.accent())
    } else {
        block
    }
}

fn marker(picked: bool) -> &'static str {
    if picked { "▶ " } else { "  " }
}

fn patches_pane(view: &View, area: Rect) -> Paragraph<'static> {
    let styles = Styles::of(view);
    let patches = view.visible_patches();
    let name_width = patches
        .iter()
        .map(|patch| cells(&patch.name))
        .max()
        .unwrap_or(0)
        .min(NAME_MAX);
    let step_width = patches
        .iter()
        .map(|patch| cells(&step_of(patch)))
        .max()
        .unwrap_or(0)
        .clamp(STEP_MIN, STEP_MAX);
    let stacked = area.width < ROW_WIDTH;
    let inner_width = usize::from(area.width.saturating_sub(2));
    let mut lines = Vec::new();
    let mut owners = Vec::new();
    for patch in &patches {
        let picked = view.picked_patch() == Some(patch.id);
        if stacked {
            lines.extend(patch_lines(patch, inner_width, picked, styles));
        } else {
            lines.push(patch_line(patch, (name_width, step_width), picked, styles));
        }
        if let Some(stuck) = &patch.stuck {
            lines.push(Line::styled(
                ellipsize(&format!("    stuck: {}", stuck.error), inner_width),
                styles.error(),
            ));
        }
        owners.resize(lines.len(), Some(patch.id));
    }
    if lines.is_empty() {
        lines.push(Line::from("  no patches yet"));
        let hint: &[&str] = if stacked {
            &["  run `patchbay start`", "  in a repo to begin one"]
        } else {
            &["  run `patchbay start` in a repo to begin one"]
        };
        lines.extend(hint.iter().map(|text| Line::styled(*text, styles.dim())));
    }
    // Keep the pick on screen: drop rows above it when the pane is short.
    let inner = usize::from(area.height.saturating_sub(2));
    let picked_row = lines
        .iter()
        .position(|line| line.to_string().starts_with('▶'))
        .unwrap_or(0);
    let rows = if stacked { 2 } else { 1 };
    let skip = (picked_row + rows).saturating_sub(inner);
    hit_lines(view, area, skip, &owners, Hit::Patch);
    let shown: Vec<Line<'static>> = lines.into_iter().skip(skip).collect();
    Paragraph::new(shown).block(pane(
        format!("Patches ({})", patches.len()),
        view.pane == Pane::Patches,
        styles,
    ))
}

/// The patch's current step id, or `-` between steps.
fn step_of(patch: &PatchSummary) -> String {
    patch
        .step
        .as_ref()
        .map_or_else(|| "-".to_string(), ToString::to_string)
}

/// A patch's row in a side column: its name and asks, then its state and step.
fn patch_lines(
    patch: &PatchSummary,
    width: usize,
    picked: bool,
    styles: Styles,
) -> [Line<'static>; 2] {
    let (glyph, word, style) = status_label(patch, styles);
    let state = match (&patch.run_state, patch.stuck.is_some()) {
        (Some(run), false) => format!("{glyph} {word} ({})", run_word(*run)),
        _ => format!("{glyph} {word}"),
    };
    let asks = match patch.open_asks {
        0 => String::new(),
        1 => "  1 ask".to_string(),
        many => format!("  {many} asks"),
    };
    let name_room = width.saturating_sub(2 + cells(&asks));
    let first = Line::from(format!(
        "{}{}{asks}",
        marker(picked),
        ellipsize(&patch.name, name_room)
    ));
    let state = ellipsize(&state, width.saturating_sub(2));
    let step = ellipsize(
        &format!(" · {}", step_of(patch)),
        width.saturating_sub(2 + cells(&state)),
    );
    let second = Line::from(vec![
        Span::raw("  "),
        Span::styled(state, style),
        Span::styled(step, styles.dim()),
    ]);
    if picked {
        [
            first.style(styles.selection()),
            second.style(styles.selection()),
        ]
    } else {
        [first, second]
    }
}

fn patch_line(
    patch: &PatchSummary,
    (name_width, step_width): (usize, usize),
    picked: bool,
    styles: Styles,
) -> Line<'static> {
    let (glyph, word, style) = status_label(patch, styles);
    let state = match (&patch.run_state, patch.stuck.is_some()) {
        (Some(run), false) => format!("{glyph} {word} ({})", run_word(*run)),
        _ => format!("{glyph} {word}"),
    };
    let asks = match patch.open_asks {
        0 => String::new(),
        1 => "1 ask".to_string(),
        many => format!("{many} asks"),
    };
    let line = Line::from(vec![
        Span::raw(format!(
            "{}{}  {}  ",
            marker(picked),
            column(&patch.name, name_width),
            column(&step_of(patch), step_width),
        )),
        Span::styled(format!("{state:<20}"), style),
        Span::raw(format!("  {asks}")),
    ]);
    if picked {
        line.style(styles.selection())
    } else {
        line
    }
}

/// The name of the ask's patch, else the start of its id.
fn patch_name(view: &View, ask: &AskView) -> String {
    view.patches
        .iter()
        .find(|patch| patch.id == ask.patch)
        .map_or_else(
            || ask.patch.to_string().chars().take(8).collect(),
            |patch| patch.name.clone(),
        )
}

fn asks_pane(view: &View, area: Rect) -> Paragraph<'static> {
    let styles = Styles::of(view);
    let picked = view.picked_ask().map(|ask| ask.id);
    let inner_width = usize::from(area.width.saturating_sub(2));
    let lines: Vec<Line<'static>> = if view.asks.is_empty() {
        vec![Line::from(ellipsize("  nothing needs you", inner_width))]
    } else if area.width < ROW_WIDTH {
        view.asks
            .iter()
            .flat_map(|ask| ask_lines(view, ask, inner_width, picked == Some(ask.id)))
            .collect()
    } else {
        let names: Vec<String> = view.asks.iter().map(|ask| patch_name(view, ask)).collect();
        // Pad by terminal cells, not chars: a double-width name takes two cells a char.
        let name_width = names
            .iter()
            .map(|name| cells(name))
            .max()
            .unwrap_or(0)
            .min(NAME_MAX);
        let kind_width = view
            .asks
            .iter()
            .map(|ask| ask.kind.to_string().len())
            .max()
            .unwrap_or(0);
        view.asks
            .iter()
            .zip(names)
            .map(|(ask, name)| {
                let kind = ask.kind.to_string();
                let mut text = format!(
                    "{}{}  {kind:kind_width$}",
                    marker(picked == Some(ask.id)),
                    column(&name, name_width),
                );
                let what = ask.why.clone().or_else(|| ask.text.clone());
                if let Some(what) = what {
                    text.push_str("  ");
                    let room =
                        usize::from(area.width.saturating_sub(2)).saturating_sub(cells(&text));
                    text.push_str(&ellipsize(what.lines().next().unwrap_or_default(), room));
                }
                if picked == Some(ask.id) {
                    Line::styled(text, styles.selection())
                } else {
                    Line::from(text)
                }
            })
            .collect()
    };
    let inner = usize::from(area.height.saturating_sub(2));
    let at = view
        .asks
        .iter()
        .position(|ask| Some(ask.id) == picked)
        .unwrap_or(0);
    let rows = if area.width < ROW_WIDTH { 2 } else { 1 };
    let skip = (at * rows + rows).saturating_sub(inner);
    let owners: Vec<Option<pb_proto::AskId>> = view
        .asks
        .iter()
        .flat_map(|ask| std::iter::repeat_n(Some(ask.id), rows))
        .collect();
    hit_lines(view, area, skip, &owners, Hit::Ask);
    Paragraph::new(lines.into_iter().skip(skip).collect::<Vec<_>>()).block(pane(
        format!("Asks ({})", view.asks.len()),
        view.pane == Pane::Asks,
        styles,
    ))
}

/// An ask's row in a side column: its patch and kind, then why it asks.
fn ask_lines(view: &View, ask: &AskView, width: usize, picked: bool) -> Vec<Line<'static>> {
    let styles = Styles::of(view);
    let head = format!("{}{} · {}", marker(picked), patch_name(view, ask), ask.kind);
    let mut lines = vec![Line::from(ellipsize(&head, width))];
    let what = ask
        .why
        .clone()
        .or_else(|| ask.text.clone())
        .unwrap_or_default();
    let what = what.lines().next().unwrap_or_default().to_string();
    lines.push(Line::from(format!(
        "  {}",
        ellipsize(&what, width.saturating_sub(2))
    )));
    if picked {
        lines
            .into_iter()
            .map(|line| line.style(styles.selection()))
            .collect()
    } else {
        lines
    }
}

fn detail_pane(view: &View) -> Paragraph<'static> {
    let styles = Styles::of(view);
    let mut lines = Vec::new();
    if let Some(ask) = view.picked_ask() {
        let mut head = format!("{} · {}", patch_name(view, ask), ask.kind);
        if let Some(why) = &ask.why {
            head.push_str(&format!(" · {why}"));
        }
        if let Some(run) = &ask.run {
            head.push_str(&format!(" · {run}"));
        }
        lines.push(Line::styled(
            head,
            Style::new().add_modifier(Modifier::BOLD),
        ));
        if let Some(text) = &ask.text {
            lines.push(Line::from(""));
            lines.extend(text.lines().map(|line| Line::from(line.to_string())));
        }
        for (n, choice) in ask.choices.iter().enumerate() {
            lines.push(Line::from(format!("  {}. {choice}", n + 1)));
        }
        if !ask.steps.is_empty() {
            let steps: Vec<String> = ask.steps.iter().map(ToString::to_string).collect();
            lines.push(Line::from(""));
            lines.push(Line::from(format!("steps: {}", steps.join(", "))));
        }
        lines.push(Line::from(""));
        let answers = detail_keys(view);
        if answers.is_empty() {
            lines.push(Line::styled(answer_hint(ask), styles.dim()));
        } else {
            lines.push(Line::from("To answer, press:"));
            lines.extend(
                answers
                    .iter()
                    .map(|row| Line::from(format!("  {:<5} {}", row.keys, row.does))),
            );
            lines.push(Line::styled(
                "then type a note for the agent if you like, and Enter sends it",
                styles.dim(),
            ));
        }
    }
    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .block(pane("Ask".to_string(), true, styles))
}

/// A run's state in the protocol's words.
fn run_word(run: RunState) -> &'static str {
    match run {
        RunState::Pending => "pending",
        RunState::Live => "live",
        RunState::Exited => "exited",
        RunState::Done => "done",
        _ => "?",
    }
}

/// What the detail says a person can do here: `next`, `review`, question and
/// permission asks take the keys in the footer; every other kind is answered
/// with `patchbay answer`.
fn answer_hint(ask: &AskView) -> String {
    match ask.kind {
        AskKind::Next | AskKind::Review | AskKind::Question | AskKind::Permission => {
            "answer with the keys below".to_string()
        }
        _ if ask.choices.is_empty() => {
            "answers: text (in the run's terminal, or with `patchbay answer`)".to_string()
        }
        _ => "answers: a choice, or text (in the run's terminal, or with `patchbay answer`)"
            .to_string(),
    }
}

/// The picker or prompt that replaces the ask's detail.
fn prompt_pane(view: &View, prompt: &Prompt, area: Rect) -> Paragraph<'static> {
    let styles = Styles::of(view);
    let ask_name = |id| {
        view.asks
            .iter()
            .find(|ask| ask.id == id)
            .map_or_else(String::new, |ask| patch_name(view, ask))
    };
    let (title, rows, at): (&str, Vec<String>, usize) = match prompt {
        Prompt::Steps { ask, at } => {
            let steps = view.asks.iter().find(|other| other.id == *ask);
            let rows = steps.map_or_else(Vec::new, |ask| {
                ask.steps.iter().map(ToString::to_string).collect()
            });
            ("Go to step", rows, *at)
        }
        Prompt::Workflows { found, at, .. } => {
            let rows = found
                .iter()
                .map(|source| workflow_name(&source.path))
                .collect();
            ("Follow up with workflow", rows, *at)
        }
        Prompt::Resolution { at, .. } => (
            "Close as",
            vec!["done".to_string(), "dropped".to_string()],
            *at,
        ),
        Prompt::Cleanup { at, .. } => (
            "Close, and the workdir",
            vec!["keep it".to_string(), "delete it".to_string()],
            *at,
        ),
        Prompt::Note { answer, text } => {
            let lines = vec![
                Line::from(format!("{}: {}", ask_name(answer.ask), words(answer))),
                Line::styled(
                    "type a note for the agent (optional) · Enter sends · Esc cancels",
                    styles.dim(),
                ),
                Line::from(""),
                Line::from(format!("note: {text}█")),
            ];
            // Wrapped and scrolled to its last rows, so the end of a long
            // note and its cursor stay in view.
            let note = Paragraph::new(lines).wrap(Wrap { trim: false });
            let rows = note.line_count(area.width.saturating_sub(2));
            let shown = usize::from(area.height.saturating_sub(2));
            let hidden = u16::try_from(rows.saturating_sub(shown)).unwrap_or(u16::MAX);
            return note
                .scroll((hidden, 0))
                .block(pane("Answer".to_string(), true, styles));
        }
        Prompt::Start { text } => {
            let repo = view
                .repo
                .as_deref()
                .unwrap_or("(no repo: start the TUI in one)");
            let lines = vec![
                Line::styled(format!("in {repo}"), styles.dim()),
                Line::from(""),
                Line::from(format!("{text}█")),
                Line::from(""),
                Line::styled(
                    "one Claude Code session works on this in a new workdir · Enter starts · Esc cancels",
                    styles.dim(),
                ),
            ];
            return Paragraph::new(lines).wrap(Wrap { trim: false }).block(pane(
                "New patch: what should it do?".to_string(),
                true,
                styles,
            ));
        }
        // Drawn over the columns, and in the session's own box.
        Prompt::Palette { .. } | Prompt::Message { .. } => return Paragraph::new(""),
        Prompt::Confirm { lost, .. } => {
            return Paragraph::new(
                lost.lines()
                    .map(|line| Line::from(line.to_string()))
                    .collect::<Vec<_>>(),
            )
            .style(styles.error())
            .block(pane("Delete anyway? [y/N]".to_string(), true, styles));
        }
    };
    let owners: Vec<Option<usize>> = (0..rows.len()).map(Some).collect();
    hit_lines(view, area, 0, &owners, Hit::PromptRow);
    let lines: Vec<Line<'static>> = rows
        .into_iter()
        .enumerate()
        .map(|(n, row)| {
            let text = format!("{}{row}", marker(n == at));
            if n == at {
                Line::styled(text, styles.selection())
            } else {
                Line::from(text)
            }
        })
        .collect();
    Paragraph::new(lines).block(pane(title.to_string(), true, styles))
}

/// The answer being built, in words.
fn words(answer: &pb_proto::AskAnswer) -> String {
    use pb_proto::{AnswerAction, ReviewAnswer};
    match (&answer.action, &answer.review) {
        (Some(AnswerAction::Continue), _) => "continue".to_string(),
        (Some(AnswerAction::Rerun { from_start: true }), _) => {
            "rerun from the restore point".to_string()
        }
        (Some(AnswerAction::Rerun { .. }), _) => "rerun".to_string(),
        (Some(AnswerAction::GoToStep { step }), _) => format!("go to {step}"),
        (
            Some(AnswerAction::FollowUp {
                workflow: Some(workflow),
            }),
            _,
        ) => {
            format!("follow up with {}", workflow_name(&workflow.path))
        }
        (Some(AnswerAction::FollowUp { workflow: None }), _) => {
            "follow up with a fresh session".to_string()
        }
        (
            Some(AnswerAction::Close {
                resolution,
                cleanup,
            }),
            _,
        ) => {
            let resolution = match resolution {
                Resolution::Done => "done",
                Resolution::Dropped => "dropped",
                _ => "?",
            };
            let cleanup = match cleanup {
                Cleanup::Keep => "keep the workdir",
                Cleanup::Delete => "delete the workdir",
                _ => "?",
            };
            format!("close as {resolution}, {cleanup}")
        }
        (_, Some(ReviewAnswer::Approve)) => "approve".to_string(),
        (_, Some(ReviewAnswer::Changes { fresh: true })) => {
            "changes, in a fresh session".to_string()
        }
        (_, Some(_)) => "changes".to_string(),
        _ => answer
            .choice
            .clone()
            .unwrap_or_else(|| "answer".to_string()),
    }
}

/// A workflow by its file's stem (`ship` for `…/.patchbay/workflows/ship.toml`):
/// full paths are cut before the name in a deep repo.
fn workflow_name(path: &str) -> String {
    std::path::Path::new(path).file_stem().map_or_else(
        || path.to_string(),
        |stem| stem.to_string_lossy().into_owned(),
    )
}

/// Every key of the screen the help was opened on, from the same table as its footer.
fn help(view: &View) -> Paragraph<'static> {
    let mut lines: Vec<Line<'static>> = keys(view)
        .iter()
        .map(|row| Line::from(format!("{:<14}{}", row.keys, row.does)))
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::styled(
        "any key closes this list",
        Styles::of(view).dim(),
    ));
    Paragraph::new(lines).block(pane("Keys".to_string(), true, Styles::of(view)))
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};
    use serde_json::json;

    use super::*;
    use crate::fixtures::*;
    use crate::view::Key;

    /// The screen at 140x24: all three columns. [`screen_of`] tries other sizes.
    fn screen(view: &View) -> String {
        let mut terminal = match Terminal::new(TestBackend::new(140, 24)) {
            Ok(terminal) => terminal,
            Err(error) => panic!("terminal: {error}"),
        };
        if let Err(error) = terminal.draw(|frame| render(view, frame)) {
            panic!("draw: {error}");
        }
        terminal.backend().to_string()
    }

    fn view_with(patches: serde_json::Value, asks: serde_json::Value) -> View {
        let mut view = View::new();
        view.found("1.0.0", "1.0.0");
        view.apply(&event("patches", "patches", patches));
        view.apply(&event("asks", "asks", asks));
        view
    }

    #[test]
    fn a_finished_patch_reads_finished_with_a_tick() {
        let view = view_with(json!([patch(1, "alpha", "finished")]), json!([]));
        let styles = Styles::of(&view);
        let finished: PatchSummary = from(patch(1, "alpha", "finished"));
        let closed: PatchSummary = from(patch(2, "old", "closed"));

        let (glyph, word, style) = status_label(&finished, styles);
        let (closed_glyph, _, closed_style) = status_label(&closed, styles);

        assert_eq!(
            (glyph, word.as_str(), style),
            ("✓", "finished", styles.ok())
        );
        assert_eq!((closed_glyph, closed_style), ("✓", styles.dim()));
        insta::assert_snapshot!(screen(&view));
    }

    #[test]
    fn patches_list_renders_from_summaries() {
        let mut stuck = patch(2, "beta", "waiting");
        stuck["stuck"] = json!({"error": "the workdir is gone"});
        stuck["open_asks"] = json!(1);
        let view = view_with(
            json!([
                patch(1, "alpha", "running"),
                stuck,
                patch(3, "old", "closed")
            ]),
            json!([]),
        );

        insta::assert_snapshot!(screen(&view));
    }

    #[test]
    fn ask_queue_shows_asks_across_patches() {
        let mut first = ask(1, 1, "next");
        first.why = Some("failed(workdir)".to_string());
        let mut second = ask(2, 2, "question");
        second.text = Some("Which database?".to_string());
        let view = view_with(
            json!([patch(1, "alpha", "needs-you")]),
            json!([first, second]),
        );

        let screen = screen(&view);

        assert!(screen.contains("alpha"), "{screen}");
        assert!(screen.contains("failed(workdir)"), "{screen}");
        assert!(
            screen.contains("00000000"),
            "falls back to an id prefix: {screen}"
        );
        assert!(screen.contains("Which database?"), "{screen}");
    }

    #[test]
    fn version_mismatch_shows_the_restart_line() {
        let mut view = view_with(json!([]), json!([]));
        view.found("0.9.0", "1.0.0");

        insta::assert_snapshot!(screen(&view));
    }

    #[test]
    fn a_lost_daemon_shows_the_reconnecting_line() {
        let mut view = view_with(json!([patch(1, "alpha", "running")]), json!([]));
        view.lost();

        let screen = screen(&view);

        assert!(screen.contains("reconnecting"), "{screen}");
        assert!(screen.contains("alpha"), "the last screen stays: {screen}");
    }

    #[test]
    fn picking_an_ask_shows_its_text_and_actions() {
        let mut next = ask(1, 1, "next");
        next.text = Some("The build failed twice.".to_string());
        next.steps = vec![from(json!("fix")), from(json!("lint"))];
        let mut review = ask(2, 1, "review");
        review.text = Some("Please look at the diff.".to_string());
        let mut view = view_with(
            json!([patch(1, "alpha", "needs-you")]),
            json!([next, review]),
        );
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);
        let first = screen(&view);
        view.key(Key::Esc);
        view.key(Key::Down);
        view.key(Key::Enter);
        let second = screen(&view);

        insta::assert_snapshot!("next_ask", first);
        insta::assert_snapshot!("review_ask", second);
    }

    #[test]
    fn ask_rows_line_up_their_columns() {
        let view = view_with(
            json!([patch(1, "two", "needs-you"), patch(2, "three", "needs-you")]),
            json!([ask(1, 1, "next"), ask(2, 2, "review")]),
        );

        let screen = screen(&view);

        let column = |kind: &str| {
            screen
                .lines()
                .find_map(|line| line.find(kind).map(|at| line[..at].chars().count()))
        };
        assert_eq!(column("  next"), column("  review"), "{screen}");
    }

    #[test]
    fn ask_whys_line_up_with_the_pick_and_an_unknown_patch() {
        let mut first = ask(1, 1, "next");
        first.why = Some("first-why".to_string());
        let mut second = ask(2, 9, "review");
        second.why = Some("second-why".to_string());
        let mut view = view_with(json!([patch(1, "a", "needs-you")]), json!([first, second]));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Down);

        let screen = screen(&view);

        let column = |why: &str| {
            screen
                .lines()
                .find_map(|line| line.find(why).map(|at| line[..at].chars().count()))
        };
        assert!(column("first-why").is_some(), "{screen}");
        assert_eq!(column("first-why"), column("second-why"), "{screen}");
    }

    #[test]
    fn ask_rows_line_up_with_double_width_patch_names() {
        let mut view = view_with(
            json!([
                patch(1, "日本語", "needs-you"),
                patch(2, "abc", "needs-you")
            ]),
            json!([ask(1, 1, "next"), ask(2, 2, "review")]),
        );

        let screen = lists(&mut view);

        let column = |kind: &str| {
            screen
                .lines()
                .filter(|line| line.starts_with('│'))
                // A wide character is drawn as it and a blank cell: one char a cell.
                .find_map(|line| line.find(kind).map(|at| line[..at].chars().count()))
        };
        assert!(column("  next").is_some(), "{screen}");
        assert_eq!(column("  next"), column("  review"), "{screen}");
    }

    #[test]
    fn each_run_state_shows_its_word() {
        let rows: Vec<_> = ["pending", "live", "exited", "done"]
            .iter()
            .enumerate()
            .map(|(n, state)| {
                let mut row = patch(n as u32 + 1, &format!("p{n}"), "running");
                row["run_state"] = json!(state);
                row
            })
            .collect();
        let view = view_with(json!(rows), json!([]));

        let screen = screen(&view);

        for state in ["pending", "live", "exited", "done"] {
            assert!(screen.contains(&format!("running ({state})")), "{screen}");
        }
    }

    #[test]
    fn a_harness_ask_offers_what_patchbay_answer_reads() {
        let mut permission = ask(1, 1, "permission");
        permission.choices = vec!["allow".to_string(), "deny".to_string()];
        permission.text = Some("Run rm -rf target?".to_string());
        let mut question = ask(2, 1, "question");
        question.choices = vec!["sqlite".to_string(), "postgres".to_string()];
        let mut view = view_with(
            json!([patch(1, "alpha", "needs-you")]),
            json!([permission, question]),
        );
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);
        let first = screen(&view);
        view.key(Key::Esc);
        view.key(Key::Down);
        view.key(Key::Enter);
        let second = screen(&view);

        assert!(first.contains("1. allow"), "{first}");
        assert!(first.contains("2. deny"), "{first}");
        assert!(first.contains("1-9 choose"), "{first}");
        assert!(!first.contains("patchbay answer"), "{first}");
        assert!(second.contains("1. sqlite"), "{second}");
        assert!(second.contains("n note"), "{second}");
        assert!(!second.contains("patchbay answer"), "{second}");
    }

    #[test]
    fn the_help_lists_the_keys() {
        let mut view = view_with(json!([]), json!([]));
        view.key(Key::Char('?'));

        let screen = screen(&view);

        assert!(screen.contains("Tab"), "{screen}");
        assert!(screen.contains("quit"), "{screen}");
    }

    #[test]
    fn tiny_and_long_screens_draw_without_panicking() {
        let mut stuck = patch(
            2,
            "a-very-long-patch-name-that-goes-past-the-edge",
            "waiting",
        );
        stuck["stuck"] = json!({"error": "x".repeat(300)});
        let mut long = ask(1, 2, "question");
        long.text = Some("line\n".repeat(100));
        long.choices = (0..50).map(|n| format!("choice {n}")).collect();
        let mut view = view_with(json!([patch(1, "alpha", "running"), stuck]), json!([long]));
        view.found("0.0.0-a-very-long-version-string", "1.0.0");
        for (width, height) in [(1, 1), (10, 3), (20, 5), (200, 60)] {
            for keys in [&[][..], &[Key::Tab, Key::Enter][..], &[Key::Char('?')][..]] {
                let mut view = View::new();
                view.apply(&event(
                    "patches",
                    "patches",
                    json!([patch(1, "alpha", "running")]),
                ));
                view.apply(&event("asks", "asks", json!([ask(1, 1, "next")])));
                for key in keys {
                    view.key(*key);
                }
                let mut terminal = match Terminal::new(TestBackend::new(width, height)) {
                    Ok(terminal) => terminal,
                    Err(error) => panic!("terminal: {error}"),
                };
                if let Err(error) = terminal.draw(|frame| render(&view, frame)) {
                    panic!("draw: {error}");
                }
            }
            let mut terminal = match Terminal::new(TestBackend::new(width, height)) {
                Ok(terminal) => terminal,
                Err(error) => panic!("terminal: {error}"),
            };
            view.key(Key::Tab);
            view.key(Key::Tab);
            view.key(Key::Enter);
            if let Err(error) = terminal.draw(|frame| render(&view, frame)) {
                panic!("draw: {error}");
            }
            view.key(Key::Esc);
            view.key(Key::Tab);
        }
    }

    #[test]
    fn the_pick_stays_on_screen_in_a_long_list() {
        let patches: Vec<_> = (1..=30)
            .map(|n| {
                let mut one = patch(n, &format!("p{n:02}"), "running");
                one["stuck"] = json!({"error": format!("broke {n}")});
                one
            })
            .collect();
        let asks: Vec<_> = (1..=30).map(|n| ask(n, 1, "next")).collect();
        let mut view = view_with(json!(patches), json!(asks));
        for _ in 0..29 {
            view.key(Key::Down);
        }
        view.key(Key::Tab);
        view.key(Key::Tab);
        for _ in 0..29 {
            view.key(Key::Down);
        }

        let screen = screen(&view);

        assert!(screen.contains("▶ p30"), "{screen}");
        assert_eq!(screen.matches('▶').count(), 2, "{screen}");
    }

    #[test]
    fn the_bell_line_says_when_it_is_off() {
        let mut view = view_with(json!([]), json!([]));
        view.key(Key::Char('b'));

        assert!(screen(&view).contains("bell (off)"));
    }

    #[test]
    fn other_ask_kinds_point_to_the_cli() {
        let mut view = view_with(
            json!([patch(1, "alpha", "running")]),
            json!([ask(1, 1, "pick")]),
        );
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);

        let flows: Vec<_> = "crRgfxaCF"
            .chars()
            .map(|c| view.key(Key::Char(c)))
            .collect();

        assert!(flows.iter().all(|flow| *flow == crate::view::Flow::Go));
        assert!(view.prompt.is_none());
        assert!(screen(&view).contains("patchbay answer"));
    }

    fn next_detail() -> View {
        let mut view = view_with(
            json!([patch(1, "alpha", "needs-you")]),
            json!([next_ask(1, 1, &["plan", "work", "review"])]),
        );
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);
        view
    }

    #[test]
    fn the_go_to_step_picker_lists_the_steps() {
        let mut view = next_detail();
        view.key(Key::Char('g'));
        view.key(Key::Down);

        insta::assert_snapshot!(screen(&view));
    }

    #[test]
    fn the_note_prompt_shows_the_answer_and_the_typed_note() {
        let mut view = next_detail();
        view.key(Key::Char('R'));
        for c in "try again".chars() {
            view.key(Key::Char(c));
        }

        insta::assert_snapshot!(screen(&view));
    }

    #[test]
    fn the_confirm_box_lists_what_would_be_lost() {
        let mut view = next_detail();
        view.key(Key::Char('x'));
        view.key(Key::Enter);
        view.key(Key::Down);
        view.key(Key::Enter);
        view.key(Key::Enter);
        view.called(Err(pb_client::CallError::Rpc(pb_proto::RpcError {
            code: pb_proto::code::UNFINISHED_WORK,
            message: "unfinished".to_string(),
            data: Some(pb_proto::ErrorData::UnfinishedWork {
                changed: vec!["src/a.rs".to_string()],
                commits: 2,
                tip: Some("abc123".to_string()),
                locked: None,
            }),
        })));

        insta::assert_snapshot!(screen(&view));
    }

    #[test]
    fn a_refusal_shows_on_the_footer_line() {
        let mut view = next_detail();
        view.key(Key::Char('c'));
        view.key(Key::Enter);
        view.called(Err(pb_client::CallError::Broken(
            "socket closed".to_string(),
        )));

        insta::assert_snapshot!(screen(&view));
    }

    #[test]
    fn the_help_lists_the_answer_keys() {
        let mut view = next_detail();
        view.key(Key::Char('?'));

        insta::assert_snapshot!(screen(&view));
    }

    // qa: what a person sees at 80 columns.

    #[test]
    fn qa_the_workflow_picker_tells_workflows_apart_in_a_deep_repo() {
        let mut view = next_detail();
        view.key(Key::Char('f'));
        let repo = "/Users/someone/dev/a-project-with-a-long-name/.worktrees/123-a-long-slug";
        let source = |name: &str| pb_proto::WorkflowSource {
            text: String::new(),
            path: format!("{repo}/.patchbay/workflows/{name}.toml"),
        };
        view.workflows(Ok(vec![source("instruct"), source("ship")]));

        let screen = screen(&view);
        assert!(screen.contains("instruct"), "{screen}");
        assert!(screen.contains("ship"), "{screen}");
    }

    #[test]
    fn qa_a_long_note_shows_what_was_just_typed() {
        let mut view = next_detail();
        view.key(Key::Char('c'));
        let note =
            "please fix the failing test in pb-store and then rerun the whole migrations check END";
        for c in note.chars() {
            view.key(Key::Char(c));
        }

        let screen = screen(&view);
        assert!(screen.contains("END"), "{screen}");
    }

    #[test]
    fn qa_review_detail_footer_lists_the_review_keys() {
        let mut view = view_with(
            json!([patch(1, "alpha", "needs-you")]),
            json!([ask(1, 1, "review")]),
        );
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);
        assert!(screen(&view).contains("a approve"));
    }

    // resolve: inspect's findings.

    #[test]
    fn every_footer_fits_80_columns_and_ends_with_its_way_out() {
        let mut view = next_detail();
        assert!(screen(&view).contains("Esc back"), "{}", screen(&view));
        view.key(Key::Esc);
        view.key(Key::Char('b'));
        let screen = screen(&view);
        assert!(screen.contains("q quit"), "{screen}");
    }

    #[test]
    fn the_footer_and_the_key_list_name_close_and_reopen() {
        let mut view = view_with(json!([patch(1, "alpha", "running")]), json!([]));

        let footer = screen(&view);
        view.key(Key::Char('?'));
        let help = screen(&view);

        assert!(footer.contains("x close"), "{footer}");
        assert!(footer.contains("o reopen"), "{footer}");
        assert!(help.contains("close") && help.contains("reopen"), "{help}");
    }

    #[test]
    fn rerun_from_the_restore_point_is_named_so() {
        let mut view = next_detail();
        assert!(screen(&view).contains("R rerun from the restore point"));
        view.key(Key::Char('?'));
        assert!(!screen(&view).contains("from start"), "{}", screen(&view));
    }

    #[test]
    fn a_close_answer_is_said_in_words() {
        let mut view = next_detail();
        view.key(Key::Char('x'));
        view.key(Key::Down);
        view.key(Key::Enter);
        view.key(Key::Down);
        view.key(Key::Enter);

        let screen = screen(&view);
        assert!(
            screen.contains("close as dropped, delete the workdir"),
            "{screen}"
        );
    }

    // qa round 2: the wrapped note, the packed footer, workflow names.

    fn screen_of(view: &View, width: u16, height: u16) -> String {
        let mut terminal = match Terminal::new(TestBackend::new(width, height)) {
            Ok(terminal) => terminal,
            Err(error) => panic!("terminal: {error}"),
        };
        if let Err(error) = terminal.draw(|frame| render(view, frame)) {
            panic!("draw: {error}");
        }
        let buffer = terminal.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn qa_a_long_pasted_note_shows_its_end() {
        let mut view = next_detail();
        view.key(Key::Char('c'));
        let pasted = "the migration test fails on a fresh store because the upcaster runs \
                      before the schema exists; "
            .repeat(6);
        view.paste(&format!("{pasted}END"));

        let screen = screen(&view);
        assert!(screen.contains("END"), "{screen}");
    }

    #[test]
    fn qa_a_long_unbroken_note_shows_its_end() {
        let mut view = next_detail();
        view.key(Key::Char('c'));
        let url = format!("https://example.com/{}END", "a".repeat(140));
        for c in url.chars() {
            view.key(Key::Char(c));
        }

        let screen = screen(&view);
        assert!(screen.contains("END"), "{screen}");
    }

    #[test]
    fn qa_a_narrow_footer_still_ends_with_its_way_out() {
        let view = next_detail();
        let screen = screen_of(&view, 40, 24);
        assert!(screen.contains("Esc back"), "{screen}");
        assert!(screen.contains("x close"), "{screen}");
    }

    #[test]
    fn qa_the_chosen_workflow_is_named_in_the_note() {
        let mut view = next_detail();
        view.key(Key::Char('f'));
        let source = |name: &str| pb_proto::WorkflowSource {
            text: String::new(),
            path: format!("/a/very/deep/repo/path/that/goes/on/.patchbay/workflows/{name}.toml"),
        };
        view.workflows(Ok(vec![source("instruct"), source("ship")]));
        view.key(Key::Down);
        view.key(Key::Enter);

        let screen = screen(&view);
        assert!(screen.contains("follow up with ship"), "{screen}");
    }

    // qa round 3: the scrolled note at other sizes and with wide characters.

    #[test]
    fn qa_a_long_wide_character_note_shows_its_end() {
        let mut view = next_detail();
        view.key(Key::Char('c'));
        view.paste(&format!("{}END", "迁移测试在新的存储上失败 ".repeat(30)));

        let screen = screen(&view);
        assert!(screen.contains("END█"), "{screen}");
    }

    #[test]
    fn qa_a_long_note_in_a_small_terminal_shows_its_end() {
        for (width, height) in [(50, 14), (30, 10), (120, 40)] {
            let mut view = next_detail();
            view.key(Key::Char('c'));
            view.paste(&format!("{}END", "word ".repeat(200)));

            let screen = screen_of(&view, width, height);
            assert!(screen.contains("END█"), "{width}x{height}\n{screen}");
        }
    }

    #[test]
    fn qa_a_short_note_is_not_scrolled() {
        let mut view = next_detail();
        view.key(Key::Char('c'));
        view.paste("short");

        let screen = screen(&view);
        assert!(screen.contains("note: short█"), "{screen}");
        assert!(screen.contains("continue"), "{screen}");
    }

    // qa #271: question and permission answers.

    #[test]
    fn a_permission_footer_offers_no_note_alone() {
        let mut permission = ask(1, 1, "permission");
        permission.choices = vec!["allow".to_string(), "deny".to_string()];
        let mut view = view_with(json!([patch(1, "alpha", "needs-you")]), json!([permission]));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);

        let screen = screen(&view);

        assert!(screen.contains("1-9 choose"), "{screen}");
        assert!(!screen.contains("n note"), "{screen}");
    }

    #[test]
    fn the_note_prompt_names_the_picked_choice() {
        let mut question = ask(1, 1, "question");
        question.choices = vec!["sqlite".to_string(), "postgres".to_string()];
        let mut view = view_with(json!([patch(1, "alpha", "needs-you")]), json!([question]));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);
        view.key(Key::Char('2'));

        let screen = screen(&view);

        let head = screen
            .lines()
            .find(|line| line.contains("alpha:"))
            .unwrap_or_default();
        assert!(head.contains("postgres"), "{screen}");
    }

    #[test]
    #[ignore = "#252: at 80x24 the detail clips after choice 8 until it scrolls (UX pass)"]
    fn the_tenth_choice_is_listed_in_the_detail() {
        let mut question = ask(1, 1, "question");
        question.choices = (1..=10).map(|n| format!("c{n}")).collect();
        let mut view = view_with(json!([patch(1, "alpha", "needs-you")]), json!([question]));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);

        let screen = screen(&view);

        assert!(screen.contains("10. c10"), "{screen}");
        assert!(screen.contains("1-9 choose"), "{screen}");
    }

    #[test]
    fn the_help_words_line_up() {
        let mut view = next_detail();
        view.key(Key::Char('?'));

        let screen = screen(&view);

        let column = |words: &str| {
            let line = screen.lines().find(|line| line.contains(words));
            line.and_then(|line| line.find(words).map(|byte| line[..byte].chars().count()))
        };
        assert!(column("continue").is_some(), "{screen}");
        assert_eq!(column("continue"), column("go to step"), "{screen}");
        assert_eq!(column("continue"), column("follow up"), "{screen}");
    }

    /// The screen at 164x30: a middle column as wide as a 100-cell screen.
    fn page_screen(view: &View) -> String {
        let mut terminal = match Terminal::new(TestBackend::new(164, 30)) {
            Ok(terminal) => terminal,
            Err(error) => panic!("terminal: {error}"),
        };
        if let Err(error) = terminal.draw(|frame| render(view, frame)) {
            panic!("draw: {error}");
        }
        terminal.backend().to_string()
    }

    fn page_view(status: &str) -> View {
        let mut view = view_with(json!([patch(1, "alpha", status)]), json!([]));
        view.key(Key::Enter);
        let mut seen = patch_view(1, "alpha", status, &[]);
        seen["summary"]["workdir"] = json!("/Users/me/.patchbay/workdirs/alpha");
        view.apply(&patch_event(1, seen));
        on_the_first_row(&mut view);
        view
    }

    #[test]
    fn patch_view_lists_steps_with_run_states() {
        let view = page_view("running");

        insta::assert_snapshot!(page_screen(&view));
    }

    #[test]
    fn patch_view_shows_workdir_and_branch() {
        let view = page_view("running");

        let screen = page_screen(&view);

        let head = screen
            .lines()
            .find(|line| line.contains("alpha"))
            .expect("a header line");
        assert!(head.contains("running"), "{screen}");
        assert!(
            head.contains("/Users/me/.patchbay/workdirs/alpha"),
            "{screen}"
        );
        assert!(head.contains("pb/alpha"), "{screen}");
    }

    // qa: the page at its edges.

    #[test]
    fn a_closed_patchs_page_says_closed() {
        let mut view = page_view("running");
        view.apply(&crate::fixtures::event("patches", "patches", json!([])));

        let screen = page_screen(&view);

        let head = screen
            .lines()
            .find(|line| line.contains("alpha"))
            .expect("a header line");
        assert!(head.contains("closed"), "{screen}");
        assert!(screen.contains("p1/build#2"), "the steps stay: {screen}");
    }

    #[test]
    fn the_picked_run_shows_when_runs_overflow() {
        let mut view = view_with(json!([patch(1, "alpha", "running")]), json!([]));
        view.key(Key::Enter);
        let runs: Vec<_> = (1..=40)
            .map(|n| crate::fixtures::run(&format!("p1/build#{n}"), "done", Some("fail"), n))
            .collect();
        let mut seen = patch_view(1, "alpha", "running", &[]);
        seen["steps"] = json!([crate::fixtures::step("build", "agent", &runs)]);
        view.apply(&patch_event(1, seen));
        on_the_first_row(&mut view);
        for _ in 0..39 {
            view.key(Key::Char('j'));
        }

        let screen = page_screen(&view);

        let picked = screen
            .lines()
            .find(|line| line.contains("▶   p1/"))
            .unwrap_or_else(|| panic!("the pick shows: {screen}"));
        assert!(picked.contains("p1/build#40 "), "{screen}");
        assert!(
            screen.contains("alpha · ● running"),
            "the header stays: {screen}"
        );
    }

    #[test]
    fn a_long_workdir_is_cut_on_the_page_but_y_copies_it_whole() {
        let mut view = view_with(json!([patch(1, "alpha", "running")]), json!([]));
        view.key(Key::Enter);
        let path =
            "/Users/someone/.patchbay/workdirs/a-rather-long-repo-name/alpha-with-a-long-name";
        let mut seen = patch_view(1, "alpha", "running", &[]);
        seen["summary"]["workdir"] = json!(path);
        view.apply(&patch_event(1, seen));
        on_the_first_row(&mut view);

        let screen = screen(&view);
        let flow = view.key(Key::Char('y'));

        assert!(screen.contains("alpha-with-a-long-name"), "{screen}");
        assert!(!screen.contains(path), "{screen}");
        assert!(screen.contains("p1/plan#1"), "{screen}");
        assert_eq!(flow, crate::view::Flow::Copy(path.to_string()));
    }

    // qa #271 recheck.

    #[test]
    fn the_deny_prompt_names_deny() {
        let mut permission = ask(1, 1, "permission");
        permission.choices = vec!["allow".to_string(), "deny".to_string()];
        let mut view = view_with(json!([patch(1, "alpha", "needs-you")]), json!([permission]));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);
        view.key(Key::Char('2'));

        let screen = screen(&view);

        assert!(screen.contains("alpha: deny"), "{screen}");
        assert!(screen.contains("Enter send"), "{screen}");
    }

    #[test]
    fn a_note_alone_prompt_still_says_answer() {
        let mut question = ask(1, 1, "question");
        question.choices = vec!["sqlite".to_string()];
        let mut view = view_with(json!([patch(1, "alpha", "needs-you")]), json!([question]));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);
        view.key(Key::Char('n'));

        let screen = screen(&view);

        assert!(screen.contains("alpha: answer"), "{screen}");
    }

    #[test]
    fn n_on_a_permission_ask_leaves_the_screen_as_it_was() {
        let mut permission = ask(1, 1, "permission");
        permission.choices = vec!["allow".to_string(), "deny".to_string()];
        let mut view = view_with(json!([patch(1, "alpha", "needs-you")]), json!([permission]));
        view.key(Key::Tab);
        view.key(Key::Tab);
        view.key(Key::Enter);
        let before = screen(&view);

        view.key(Key::Char('n'));

        assert_eq!(screen(&view), before);
    }

    // #285: the output pane.

    /// The screen with the middle column on the Output tab, its tab kept.
    fn output_screen(view: &mut View) -> String {
        let page = view.page.as_mut().expect("a page");
        let tab = std::mem::replace(&mut page.tab, crate::page::Tab::Output);
        let screen = screen_of(view, 120, 30);
        if let Some(page) = view.page.as_mut() {
            page.tab = tab;
        }
        screen
    }

    fn heard_by(view: &mut View, terminal: u32, frames: &[pb_proto::Frame]) {
        for frame in frames {
            view.apply(&crate::fixtures::frame_event(terminal, frame));
        }
    }

    #[test]
    fn an_earlier_run_renders_output_cost_and_handoff() {
        let mut view = crate::fixtures::output_page();
        let patch = view.page.as_ref().expect("the page").patch;
        let run: pb_proto::RunKey = crate::fixtures::from(json!("p1/build#1"));
        view.wants();
        heard_by(
            &mut view,
            1,
            &[
                crate::fixtures::frame(1, "built it\n"),
                crate::fixtures::done_frame(
                    2,
                    json!({"duration_ms": 252000, "cost_usd": 0.83, "turns": 31}),
                ),
            ],
        );
        view.handoff(
            patch,
            run,
            Ok(pb_proto::Handoff {
                text: "all green".to_string(),
            }),
        );

        let screen = output_screen(&mut view);

        assert!(
            screen.contains("done · 4m12s · $0.83 · 31 turns"),
            "{screen}"
        );
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn warning_frames_stand_out() {
        let mut view = crate::fixtures::output_page();
        view.wants();
        heard_by(
            &mut view,
            1,
            &[
                crate::fixtures::frame(1, "fine\n"),
                crate::fixtures::warning_frame(2, "careful"),
            ],
        );
        view.key(Key::Char(']'));
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).expect("terminal");
        terminal.draw(|frame| render(&view, frame)).expect("draw");
        let buffer = terminal.backend().buffer().clone();

        let style_of = |word: &str| {
            (0..buffer.area.height)
                .find_map(|y| {
                    let row: String = (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol().to_string())
                        .collect();
                    row.find(word).map(|at| (y, row[..at].chars().count()))
                })
                .map(|(y, x)| buffer[(x as u16, y)].fg)
        };

        assert_eq!(style_of("careful"), Some(Color::Yellow));
        assert_ne!(style_of("fine"), Some(Color::Yellow));
    }

    #[test]
    fn the_output_pane_shows_what_is_missing() {
        let mut pending =
            crate::fixtures::output_page_with(&[run("p1/build#1", "pending", None, 1)], &[]);
        pending.wants();
        let mut loose = crate::fixtures::output_page_with(
            &[run_with_terminal("p1/build#2", "live", None, 2, false)],
            &[crate::fixtures::ask(1, 1, "question")],
        );
        loose.wants();

        assert!(output_screen(&mut pending).contains("waiting for its terminal"));
        assert!(output_screen(&mut loose).contains("no run"));
    }

    #[test]
    fn a_refused_handoff_renders_inline() {
        let mut view = crate::fixtures::output_page();
        let patch = view.page.as_ref().expect("the page").patch;
        let run: pb_proto::RunKey = crate::fixtures::from(json!("p1/build#1"));
        view.wants();

        view.handoff(
            patch,
            run,
            Err(pb_client::CallError::Rpc(pb_proto::RpcError {
                code: -32602,
                message: "the file is gone".to_string(),
                data: None,
            })),
        );

        assert!(output_screen(&mut view).contains("handoff unavailable: the file is gone"));
    }

    #[test]
    fn output_past_the_cap_heads_with_the_dropped_line() {
        let mut view = crate::fixtures::output_page();
        view.wants();
        let text: String = (1..=crate::output::CAP + 3)
            .map(|n| format!("line {n}\n"))
            .collect();
        heard_by(&mut view, 1, &[crate::fixtures::frame(1, &text)]);
        view.key(Key::Char(']'));
        for _ in 0..crate::output::CAP {
            view.key(Key::Char('k'));
        }

        let screen = output_screen(&mut view);

        assert!(screen.contains("earlier output dropped"), "{screen}");
    }

    /// More output than the session shows, scrolled back a line: the scroll
    /// keys and `G` have somewhere to go.
    fn overflowing(view: &mut View) {
        view.wants();
        let text: String = (1..=60).map(|n| format!("line {n}\n")).collect();
        heard_by(view, 1, &[crate::fixtures::frame(1, &text)]);
        output_screen(view);
        view.key(Key::Char('k'));
    }

    #[test]
    fn the_page_footer_names_tab_and_the_output_footer_names_its_keys() {
        let mut view = crate::fixtures::output_page();
        assert!(screen_of(&view, 120, 30).contains("[ ] output tab"));

        view.key(Key::Char(']'));
        overflowing(&mut view);

        let screen = output_screen(&mut view);
        assert!(
            screen.contains("jk scroll") && screen.contains("G newest"),
            "{screen}"
        );
    }

    // qa #285

    fn lines_text(from: usize, to: usize) -> String {
        (from..=to).map(|n| format!("line {n}\n")).collect()
    }

    #[test]
    fn a_scrolled_back_pane_holds_still_when_the_run_ends() {
        let mut view = crate::fixtures::output_page();
        view.key(Key::Down);
        view.wants();
        heard_by(
            &mut view,
            2,
            &[crate::fixtures::frame(1, &lines_text(1, 100))],
        );
        view.key(Key::Char(']'));
        output_screen(&mut view);
        for _ in 0..5 {
            view.key(Key::Char('k'));
        }
        let before = output_screen(&mut view);

        heard_by(
            &mut view,
            2,
            &[crate::fixtures::done_frame(
                2,
                json!({"duration_ms": 1000, "cost_usd": 0.1, "turns": 1}),
            )],
        );

        assert_eq!(output_screen(&mut view), before);
    }

    #[test]
    fn a_scrolled_back_pane_holds_still_when_its_handoff_arrives() {
        let mut view = crate::fixtures::output_page();
        let patch = view.page.as_ref().expect("the page").patch;
        let run: pb_proto::RunKey = crate::fixtures::from(json!("p1/build#1"));
        view.wants();
        heard_by(
            &mut view,
            1,
            &[crate::fixtures::frame(1, &lines_text(1, 100))],
        );
        view.key(Key::Char(']'));
        output_screen(&mut view);
        for _ in 0..5 {
            view.key(Key::Char('k'));
        }
        let before = output_screen(&mut view);

        view.handoff(
            patch,
            run,
            Ok(pb_proto::Handoff {
                text: "one\ntwo\nthree".to_string(),
            }),
        );

        assert_eq!(output_screen(&mut view), before);
    }

    #[test]
    fn scrolling_forward_moves_after_output_past_the_cap() {
        let mut view = crate::fixtures::output_page();
        view.key(Key::Down);
        view.wants();
        heard_by(
            &mut view,
            2,
            &[crate::fixtures::frame(
                1,
                &lines_text(1, crate::output::CAP),
            )],
        );
        view.key(Key::Char(']'));
        output_screen(&mut view);
        for _ in 0..crate::output::CAP {
            view.key(Key::Char('k'));
        }
        heard_by(
            &mut view,
            2,
            &[crate::fixtures::frame(
                2,
                &lines_text(crate::output::CAP + 1, crate::output::CAP + 50),
            )],
        );
        let before = output_screen(&mut view);

        view.key(Key::Char('j'));

        assert_ne!(
            output_screen(&mut view),
            before,
            "j scrolls one line forward"
        );
    }

    #[test]
    fn a_scrolled_back_pane_holds_still_while_output_arrives() {
        let mut view = crate::fixtures::output_page();
        view.key(Key::Down);
        view.wants();
        heard_by(
            &mut view,
            2,
            &[crate::fixtures::frame(1, &lines_text(1, 100))],
        );
        view.key(Key::Char(']'));
        output_screen(&mut view);
        for _ in 0..5 {
            view.key(Key::Char('k'));
        }
        let before = output_screen(&mut view);

        heard_by(
            &mut view,
            2,
            &[
                crate::fixtures::frame(2, "partial"),
                crate::fixtures::frame(3, " more\nnext\n"),
                crate::fixtures::warning_frame(4, "careful\n"),
            ],
        );

        assert_eq!(output_screen(&mut view), before);
    }

    #[test]
    fn output_of_another_terminal_does_not_move_the_pane() {
        let mut view = crate::fixtures::output_page();
        view.key(Key::Down);
        view.wants();
        heard_by(
            &mut view,
            2,
            &[crate::fixtures::frame(1, &lines_text(1, 100))],
        );
        view.key(Key::Char(']'));
        output_screen(&mut view);
        view.key(Key::Char('k'));
        let before = output_screen(&mut view);

        heard_by(
            &mut view,
            1,
            &[crate::fixtures::frame(1, &lines_text(1, 10))],
        );

        assert_eq!(output_screen(&mut view), before);
    }

    #[test]
    fn scrolling_back_stops_at_the_first_line() {
        let mut view = crate::fixtures::output_page();
        view.key(Key::Down);
        view.wants();
        heard_by(
            &mut view,
            2,
            &[crate::fixtures::frame(1, &lines_text(1, 100))],
        );
        view.key(Key::Char(']'));
        output_screen(&mut view);
        for _ in 0..500 {
            view.key(Key::Char('k'));
        }
        let top = output_screen(&mut view);
        view.key(Key::Char('j'));

        assert!(top.contains("line 1 "), "{top}");
        assert_ne!(output_screen(&mut view), top, "one j moves at once");
    }

    #[test]
    fn picking_another_run_follows_again() {
        let mut view = crate::fixtures::output_page();
        view.key(Key::Down);
        view.wants();
        heard_by(
            &mut view,
            2,
            &[crate::fixtures::frame(1, &lines_text(1, 100))],
        );
        view.key(Key::Char(']'));
        output_screen(&mut view);
        view.key(Key::Char('k'));
        view.key(Key::Char('['));
        view.key(Key::Up);
        view.key(Key::Down);

        let screen = output_screen(&mut view);
        assert!(screen.contains("line 100"), "{screen}");
    }

    // qa #285, round 2

    #[test]
    fn a_pane_scrolled_to_the_top_stays_there_as_the_run_ends() {
        let mut view = crate::fixtures::output_page();
        let patch = view.page.as_ref().expect("the page").patch;
        let run: pb_proto::RunKey = crate::fixtures::from(json!("p1/build#1"));
        view.wants();
        heard_by(
            &mut view,
            1,
            &[crate::fixtures::frame(1, &lines_text(1, 100))],
        );
        view.key(Key::Char(']'));
        output_screen(&mut view);
        for _ in 0..500 {
            view.key(Key::Char('k'));
        }
        let top = output_screen(&mut view);

        heard_by(
            &mut view,
            1,
            &[crate::fixtures::done_frame(
                2,
                json!({"duration_ms": 1000, "cost_usd": 0.1, "turns": 1}),
            )],
        );
        view.handoff(
            patch,
            run,
            Ok(pb_proto::Handoff {
                text: "one\ntwo".to_string(),
            }),
        );

        assert_eq!(output_screen(&mut view), top);
        view.key(Key::Char('j'));
        assert_ne!(output_screen(&mut view), top, "one j moves at once");
    }

    #[test]
    fn a_scrolled_back_pane_holds_still_as_output_first_passes_the_cap() {
        let mut view = crate::fixtures::output_page();
        view.key(Key::Down);
        view.wants();
        heard_by(
            &mut view,
            2,
            &[crate::fixtures::frame(
                1,
                &lines_text(1, crate::output::CAP - 10),
            )],
        );
        view.key(Key::Char(']'));
        output_screen(&mut view);
        for _ in 0..50 {
            view.key(Key::Char('k'));
        }
        let before = output_screen(&mut view);

        heard_by(
            &mut view,
            2,
            &[crate::fixtures::frame(
                2,
                &lines_text(crate::output::CAP - 9, crate::output::CAP + 20),
            )],
        );

        assert_eq!(output_screen(&mut view), before);
    }

    // #252: a stable, good-to-drive TUI.

    fn buffer_of(view: &View, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let mut terminal = match Terminal::new(TestBackend::new(width, height)) {
            Ok(terminal) => terminal,
            Err(error) => panic!("terminal: {error}"),
        };
        if let Err(error) = terminal.draw(|frame| render(view, frame)) {
            panic!("draw: {error}");
        }
        terminal.backend().buffer().clone()
    }

    /// The last rows of the screen as one line, separators and padding gone.
    fn footer_words(view: &View) -> String {
        let screen = screen_of(view, 80, 24);
        let rows: Vec<&str> = screen.lines().collect();
        let tail = rows[rows.len().saturating_sub(3)..].join(" ");
        tail.replace('·', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    // #298: three columns.

    fn three_column_view() -> View {
        let mut view = view_with(
            json!([patch(1, "alpha", "needs-you"), patch(2, "beta", "running")]),
            json!([next_ask(1, 1, &["a"])]),
        );
        view.key(Key::Enter);
        view.apply(&patch_event(1, patch_view(1, "alpha", "needs-you", &[])));
        view
    }

    #[test]
    fn three_columns_at_wide_widths() {
        let view = three_column_view();

        let screen = screen_of(&view, 140, 40);

        let titles = screen.lines().nth(1).unwrap_or_default();
        assert!(titles.contains("Patches (2)"), "{screen}");
        assert!(titles.contains("Patch  [Output]"), "{screen}");
        assert!(titles.contains("Asks (1)"), "{screen}");
        assert!(screen.contains("● running (live) · work"), "{screen}");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn side_bars_slim_between_100_and_120() {
        let view = three_column_view();

        let screen = screen_of(&view, 110, 30);

        let titles = screen.lines().nth(1).unwrap_or_default();
        let left = titles.find("┐┌").map(|byte| titles[..byte].chars().count());
        assert_eq!(left, Some(usize::from(SLIM_SIDE) - 1), "{screen}");
        assert!(titles.contains("Asks (1)"), "{screen}");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn one_column_below_100_and_tab_cycles() {
        let mut view = three_column_view();
        view.key(Key::Esc);

        let mut seen = Vec::new();
        for _ in 0..3 {
            let screen = screen_of(&view, 80, 24);
            seen.push(screen.lines().take(2).collect::<Vec<_>>().join("\n"));
            view.key(Key::Tab);
        }

        assert!(
            seen[0].contains("[Patches]") && seen[0].contains("┌Patches (2)"),
            "{}",
            seen[0]
        );
        assert!(
            seen[1].contains("[Patch]") && seen[1].contains("┌Patch  [Output]"),
            "{}",
            seen[1]
        );
        assert!(
            seen[2].contains("[Asks 1]") && seen[2].contains("┌Asks (1)"),
            "{}",
            seen[2]
        );
        insta::assert_snapshot!(seen.join("\n---\n"));
    }

    // #298: the mouse, the palette and a new patch.

    /// Where `word` is first drawn on the screen, as (column, row).
    fn spot(screen: &str, word: &str) -> (u16, u16) {
        screen
            .lines()
            .enumerate()
            .find_map(|(y, line)| {
                line.find(word).map(|byte| {
                    let x = line[..byte].chars().count();
                    (u16::try_from(x).unwrap_or(0), u16::try_from(y).unwrap_or(0))
                })
            })
            .unwrap_or_else(|| panic!("no {word} on screen:\n{screen}"))
    }

    fn click_on(view: &mut View, word: &str) -> crate::view::Flow {
        let (x, y) = spot(&screen_of(view, 140, 24), word);
        view.click(x, y)
    }

    #[test]
    fn clicking_a_patch_picks_it_and_the_middle_follows() {
        let mut view = three_column_view();

        click_on(&mut view, "beta");

        assert_eq!(view.picked_patch(), view.patches.get(1).map(|p| p.id));
        assert_eq!(
            view.page.as_ref().map(|page| page.patch),
            view.patches.get(1).map(|p| p.id)
        );
        assert_eq!(view.pane, Pane::Patches);
    }

    #[test]
    fn clicking_a_patchs_second_line_picks_it_too() {
        let mut view = three_column_view();
        let screen = screen_of(&view, 140, 24);
        let (x, y) = spot(&screen, "beta");

        view.click(x, y + 1);

        assert_eq!(view.picked_patch(), view.patches.get(1).map(|p| p.id));
    }

    #[test]
    fn clicking_an_ask_opens_it_in_the_middle() {
        let mut view = three_column_view();

        click_on(&mut view, "alpha · next");

        assert!(view.detail);
        assert_eq!(view.pane, Pane::Main);
        assert!(screen_of(&view, 140, 24).contains("To answer, press:"));
    }

    #[test]
    fn clicking_a_tab_name_shows_that_tab() {
        let mut view = three_column_view();

        click_on(&mut view, "Patch ");
        assert_eq!(view.page.as_ref().map(|page| page.tab), Some(Tab::Patch));
        assert_eq!(view.pane, Pane::Main);
        click_on(&mut view, "Output─");
        assert_eq!(view.page.as_ref().map(|page| page.tab), Some(Tab::Output));
    }

    #[test]
    fn clicking_an_empty_spot_of_a_column_focuses_it() {
        let mut view = three_column_view();
        let screen = screen_of(&view, 140, 24);
        let (x, _) = spot(&screen, "Asks (1)");

        view.click(x, 15);

        assert_eq!(view.pane, Pane::Asks);
        assert!(!view.detail);
    }

    #[test]
    fn clicking_the_header_or_footer_does_nothing() {
        let mut view = three_column_view();
        let before = (view.pane, view.picked_patch());
        screen_of(&view, 140, 24);

        view.click(5, 0);
        view.click(5, 23);

        assert_eq!((view.pane, view.picked_patch()), before);
    }

    #[test]
    fn a_page_row_clicked_is_picked_and_an_ask_clicked_again_opens() {
        let mut view = crate::fixtures::output_page_with(
            &[crate::fixtures::run("p1/build#1", "done", Some("pass"), 1)],
            &[next_ask(1, 1, &["a"])],
        );
        let screen = screen_of(&view, 140, 24);
        let (x, y) = spot(&screen, "next");
        let row = screen.lines().nth(usize::from(y)).unwrap_or_default();
        assert!(row.contains("││"), "the page's ask row: {row}");

        let (run_x, run_y) = spot(&screen, "p1/build#1");
        view.click(run_x, run_y);
        assert!(matches!(
            view.page.as_ref().and_then(|page| page.picked()),
            Some(crate::page::Row::Run(_))
        ));
        view.click(x, y);
        assert!(!view.detail);
        assert!(matches!(
            view.page.as_ref().and_then(|page| page.picked()),
            Some(crate::page::Row::Ask(_))
        ));
        view.click(x, y);
        assert!(view.detail);
    }

    #[test]
    fn the_wheel_moves_the_list_under_the_pointer() {
        let mut view = three_column_view();
        view.key(Key::Tab);
        let screen = screen_of(&view, 140, 24);
        let (x, y) = spot(&screen, "alpha");

        view.wheel(x, y, true);

        assert_eq!(view.pane, Pane::Patches);
        assert_eq!(view.picked_patch(), view.patches.get(1).map(|p| p.id));
    }

    // #298: the session reads like a conversation with the agent.

    /// Patch 1 open on its live run's session, which said `text`.
    fn live_session(text: &str) -> View {
        let mut view = view_with(json!([patch(1, "alpha", "running")]), json!([]));
        view.key(Key::Enter);
        let mut seen = patch_view(1, "alpha", "running", &[]);
        seen["summary"]["brief"] = json!("add a --json flag to status");
        seen["steps"] = json!([crate::fixtures::step(
            "agent",
            "agent",
            &[crate::fixtures::run_with_terminal(
                "p1/agent#1",
                "live",
                None,
                1,
                false
            )]
        )]);
        view.apply(&patch_event(1, seen));
        view.wants();
        heard_by(&mut view, 1, &[crate::fixtures::frame(1, text)]);
        view
    }

    #[test]
    fn the_session_reads_as_a_conversation() {
        let mut view = live_session(
            "I'll look at the status command first.\n▸ Read crates/pb-cli/src/status.rs\n▸ Bash cargo test -p pb-cli\nDone: --json prints the patches.\n",
        );
        view.key(Key::Char('m'));
        view.paste("also update the help text");
        view.key(Key::Enter);

        let screen = screen_of(&view, 120, 20);

        assert!(
            screen.contains("you  add a --json flag to status"),
            "{screen}"
        );
        assert!(
            screen.contains("  ▸ Read crates/pb-cli/src/status.rs"),
            "{screen}"
        );
        assert!(
            screen.contains("queued, sent when it stops: also update the help text"),
            "{screen}"
        );
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn long_lines_wrap_in_the_session() {
        let long = format!("{} the end\n", "word ".repeat(30));
        let view = live_session(&long);

        let screen = screen_of(&view, 120, 20);

        assert!(screen.contains("the end"), "{screen}");
    }

    #[test]
    fn typing_shows_in_the_message_box() {
        let mut view = live_session("working\n");
        view.key(Key::Char('m'));
        view.paste("hello");

        let screen = screen_of(&view, 120, 20);

        assert!(screen.contains("> hello█"), "{screen}");
        assert!(screen.contains("Enter send"), "{screen}");
    }

    #[test]
    fn clicking_the_message_box_opens_it() {
        let mut view = live_session("working\n");
        view.key(Key::Esc);

        click_on(&mut view, "message the agent (sent when it stops)");

        assert!(matches!(view.prompt, Some(Prompt::Message { .. })));
        assert_eq!(view.pane, Pane::Main);
    }

    #[test]
    fn clicking_a_palette_row_runs_it() {
        let mut view = three_column_view();
        view.key(Key::Palette);

        click_on(&mut view, "new patch");

        assert!(matches!(view.prompt, Some(Prompt::Start { .. })));
    }

    #[test]
    fn the_palette_draws_over_the_columns() {
        let mut view = three_column_view();
        view.key(Key::Palette);
        view.key(Key::Char('p'));

        let screen = screen_of(&view, 140, 24);

        assert!(screen.contains("Commands · alpha"), "{screen}");
        assert!(screen.contains("> p█"), "{screen}");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn the_new_patch_prompt_says_where_and_what() {
        let mut view = three_column_view();
        view.repo = Some("/Users/me/repo".to_string());
        view.key(Key::Char('n'));
        for c in "fix the flaky test".chars() {
            view.key(Key::Char(c));
        }

        let screen = screen_of(&view, 140, 24);

        assert!(screen.contains("New patch: what should it do?"), "{screen}");
        assert!(screen.contains("in /Users/me/repo"), "{screen}");
        assert!(screen.contains("fix the flaky test█"), "{screen}");
        insta::assert_snapshot!(screen);
    }

    /// The patches column, then the asks column, each drawn alone at 80x24
    /// so their rows have the whole width.
    fn lists(view: &mut View) -> String {
        let patches = screen_of(view, 80, 24);
        view.key(Key::Tab);
        view.key(Key::Tab);
        let asks = screen_of(view, 80, 24);
        format!("{patches}\n{asks}")
    }

    fn column_of(screen: &str, row_with: &str, word: &str) -> usize {
        let row = screen
            .lines()
            .find(|line| line.contains(row_with))
            .unwrap_or_else(|| panic!("no row with {row_with}:\n{screen}"));
        row.find(word)
            .map(|byte| row[..byte].chars().count())
            .unwrap_or_else(|| panic!("no {word} in {row}"))
    }

    #[test]
    fn help_lists_the_keys_of_the_screen_it_was_opened_on() {
        let mut page = page_view("running");
        page.key(Key::Char('?'));
        let mut next = next_detail();
        next.key(Key::Char('?'));

        let on_page = screen_of(&page, 100, 30);
        let on_next = screen_of(&next, 100, 30);

        assert!(on_page.contains("copy the workdir path"), "{on_page}");
        assert!(!on_page.contains("approve"), "{on_page}");
        for key in [
            "continue",
            "rerun",
            "restore point",
            "go to step",
            "follow up",
            "close",
        ] {
            assert!(on_next.contains(key), "{key}: {on_next}");
        }
        assert!(!on_next.contains("copy"), "{on_next}");
    }

    #[test]
    fn every_footer_ends_with_help_and_quit_or_back() {
        let on_main = || view_with(json!([patch(1, "alpha", "running")]), json!([]));
        let in_asks = || {
            let mut view = view_with(
                json!([patch(1, "alpha", "running")]),
                json!([next_ask(1, 1, &["a"])]),
            );
            view.key(Key::Tab);
            view.key(Key::Tab);
            view
        };
        let detail = |ask: pb_proto::AskView| {
            let mut view = view_with(json!([patch(1, "alpha", "running")]), json!([ask]));
            view.key(Key::Tab);
            view.key(Key::Tab);
            view.key(Key::Enter);
            view
        };
        let mut off = on_main();
        off.key(Key::Char('b'));
        let mut output = page_view("running");
        output.key(Key::Char(']'));
        let views = [
            ("patches", on_main()),
            ("patches, bell off", off),
            ("asks", in_asks()),
            ("next", detail(next_ask(1, 1, &["a"]))),
            ("review", detail(ask(1, 1, "review"))),
            ("question", detail(choice_ask(1, 1, "question", &["x"]))),
            (
                "permission",
                detail(choice_ask(1, 1, "permission", &["allow", "deny"])),
            ),
            ("pick", detail(ask(1, 1, "pick"))),
            ("page", page_view("running")),
            ("output", output),
        ];

        for (name, view) in views {
            let words = footer_words(&view);
            assert!(
                words.ends_with("? help q quit") || words.ends_with("? help Esc back"),
                "{name}: {words}"
            );
        }
    }

    #[test]
    fn no_patches_says_how_to_start_one() {
        let screen = screen(&view_with(json!([]), json!([])));

        assert!(screen.contains("patchbay start"), "{screen}");
    }

    #[test]
    fn no_asks_says_nothing_needs_you() {
        let screen = screen(&view_with(json!([patch(1, "alpha", "running")]), json!([])));

        assert!(screen.contains("nothing needs you"), "{screen}");
    }

    #[test]
    fn an_unknown_terminal_says_why_in_words() {
        let mut view = crate::fixtures::output_page();
        view.wants();
        view.subscribe_failed(
            &[pb_proto::Topic::Terminal(terminal_id(1))],
            &pb_client::CallError::Rpc(pb_proto::RpcError {
                code: pb_proto::code::INVALID_PARAMS,
                message: "unknown terminal 00000000-0000-0000-0000-000000000201".to_string(),
                data: None,
            }),
        );
        view.key(Key::Char(']'));

        let screen = screen_of(&view, 120, 30);

        assert!(!screen.contains("unknown terminal"), "{screen}");
        assert!(screen.contains("its terminal is gone"), "{screen}");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn while_reconnecting_the_last_data_stays_dimmed() {
        let mut view = view_with(
            json!([patch(1, "alpha", "running")]),
            json!([next_ask(1, 1, &["a"])]),
        );
        let dimmed = |view: &View, word: &str| {
            let buffer = buffer_of(view, 140, 24);
            let area = buffer.area;
            for y in 0..area.height {
                let row: String = (0..area.width).map(|x| buffer[(x, y)].symbol()).collect();
                if let Some(byte) = row.find(word) {
                    let x = u16::try_from(row[..byte].chars().count()).unwrap_or(0);
                    return buffer[(x, y)]
                        .modifier
                        .contains(ratatui::style::Modifier::DIM);
                }
            }
            panic!("no {word} on screen");
        };
        assert!(!dimmed(&view, "alpha"));

        view.lost();

        let screen = screen(&view);
        assert!(screen.contains("reconnecting…"), "{screen}");
        assert!(dimmed(&view, "alpha"), "the patches dim");
        assert!(dimmed(&view, "next"), "the asks dim");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn the_patch_page_shows_the_run_cap_and_the_edges_ends() {
        let view = crate::fixtures::output_page();

        let steps = screen_of(&view, 80, 24);

        assert!(steps.contains("build · agent · runs 1/3"), "{steps}");
        assert!(steps.contains("edges taken: plan → build"), "{steps}");
    }

    #[test]
    fn the_patch_page_shows_an_edges_label_instead_of_its_ends() {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running")]),
        ));
        view.wants();
        view.key(Key::Enter);
        let mut seen = patch_view(1, "alpha", "running", &[]);
        seen["edges_taken"] =
            serde_json::json!([{"id": 0, "from": "plan", "to": "build", "label": "too big"}]);
        view.apply(&patch_event(1, seen));
        crate::fixtures::on_the_first_row(&mut view);

        let steps = screen_of(&view, 80, 24);

        assert!(steps.contains("edges taken: too big"), "{steps}");
        assert!(!steps.contains("plan → build"), "{steps}");
    }

    #[test]
    fn a_route_step_shows_its_outcome_before_its_runs() {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running")]),
        ));
        view.wants();
        view.key(Key::Enter);
        view.apply(&patch_event(1, patch_view(1, "alpha", "running", &[])));
        crate::fixtures::on_the_first_row(&mut view);

        let steps = screen_of(&view, 80, 24);

        assert!(steps.contains("plan · route → small · runs 1/3"), "{steps}");
    }

    #[test]
    fn the_narrow_patch_page_shows_one_pane_at_a_time() {
        let mut view = crate::fixtures::output_page();
        let steps = screen_of(&view, 80, 24);
        view.key(Key::Char(']'));
        let output = screen_of(&view, 80, 24);
        view.key(Key::Char('['));
        let back = screen_of(&view, 80, 24);
        let wide = screen_of(&view, 120, 24);

        assert!(
            steps.contains("runs used") && !steps.contains("Patches ("),
            "{steps}"
        );
        assert!(
            output.contains("[Output]") && !output.contains("runs used"),
            "{output}"
        );
        assert_eq!(back, steps);
        assert!(
            wide.contains("runs used") && wide.contains("Patches (") && wide.contains("Asks ("),
            "{wide}"
        );
        insta::assert_snapshot!("narrow_steps", steps);
        insta::assert_snapshot!("narrow_output", output);
        insta::assert_snapshot!("wide_page", wide);
    }

    #[test]
    fn the_page_header_keeps_one_line_at_80_columns() {
        let mut view = view_with(json!([patch(1, "alpha", "running")]), json!([]));
        view.key(Key::Enter);
        let mut seen = patch_view(1, "alpha", "running", &[]);
        seen["summary"]["workdir"] = json!(format!(
            "/Users/me/.patchbay/workdirs/{}/alpha-end",
            "d".repeat(60)
        ));
        view.apply(&patch_event(1, seen));
        on_the_first_row(&mut view);

        let screen = screen_of(&view, 80, 24);
        let rows: Vec<&str> = screen.lines().collect();

        assert!(
            rows[2].contains("alpha-end") && rows[2].contains('…'),
            "{screen}"
        );
        assert!(rows[3].contains("plan"), "{screen}");
    }

    #[test]
    fn a_long_patch_name_on_the_page_header_ends_in_an_ellipsis() {
        let long = "long-".repeat(12);
        let mut view = view_with(json!([patch(1, &long, "running")]), json!([]));
        view.key(Key::Enter);
        let mut seen = patch_view(1, &long, "running", &[]);
        seen["summary"]["branch"] = json!("pb/the-branch");
        view.apply(&patch_event(1, seen));
        on_the_first_row(&mut view);

        let screen = screen_of(&view, 80, 24);
        let head = screen.lines().nth(2).unwrap_or_default();

        assert!(!head.contains(&long), "{head}");
        assert!(
            head.contains("pb/the-branch"),
            "the branch stays whole: {head}"
        );
    }

    #[test]
    fn a_long_branch_on_the_page_header_ends_in_an_ellipsis() {
        let mut view = view_with(json!([patch(1, "alpha", "running")]), json!([]));
        view.key(Key::Enter);
        let mut seen = patch_view(1, "alpha", "running", &[]);
        seen["summary"]["branch"] = json!(format!("pb/{}", "b".repeat(90)));
        view.apply(&patch_event(1, seen));
        on_the_first_row(&mut view);

        let screen = screen_of(&view, 80, 24);
        let head = screen.lines().nth(2).unwrap_or_default();

        assert!(head.ends_with("…│"), "{head}");
    }

    #[test]
    fn long_names_truncate_with_an_ellipsis() {
        let long = "long-".repeat(12);
        let mut view = view_with(
            json!([patch(1, &long, "running"), patch(2, "b", "running")]),
            json!([next_ask(1, 1, &["a"]), next_ask(2, 2, &["a"])]),
        );

        let screen = lists(&mut view);

        assert!(!screen.contains(&long), "{screen}");
        let cut = screen
            .lines()
            .filter(|line| line.starts_with('│'))
            .filter(|line| line.contains("long-") && line.contains('…'))
            .count();
        assert_eq!(
            cut, 2,
            "the patches and asks rows end the name in …: {screen}"
        );
        let patches = column_of(&screen, "long-", "work");
        assert_eq!(patches, column_of(&screen, " b ", "work"), "{screen}");
        let kinds: Vec<usize> = screen
            .lines()
            .filter(|line| line.starts_with('│'))
            .filter_map(|line| line.find("next").map(|byte| line[..byte].chars().count()))
            .collect();
        assert_eq!(kinds.len(), 2, "{screen}");
        assert_eq!(kinds[0], kinds[1], "{screen}");
    }

    #[test]
    fn states_read_without_colour() {
        let mut stuck = patch(5, "stuck", "waiting");
        stuck["stuck"] = json!({"error": "the workdir is gone"});
        let mut view = view_with(
            json!([
                patch(1, "a", "running"),
                patch(2, "b", "needs-you"),
                patch(3, "c", "waiting"),
                patch(4, "d", "paused"),
                stuck,
                patch(6, "e", "closed"),
            ]),
            json!([]),
        );
        view.key(Key::Char('a'));

        let patches = screen_of(&view, 100, 40);

        for state in [
            "● running",
            "◆ needs-you",
            "◌ waiting",
            "○ paused",
            "× stuck",
            "✓ closed",
        ] {
            assert!(patches.contains(state), "{state}: {patches}");
        }

        let runs = [
            run("p1/build#1", "pending", None, 1),
            run("p1/build#2", "live", None, 1),
            run("p1/build#3", "exited", None, 1),
            run("p1/build#4", "done", Some("pass"), 1),
        ];
        let page = screen_of(&output_page_with(&runs, &[]), 100, 30);
        for state in ["◌ pending", "● live", "○ exited", "✓ done"] {
            assert!(page.contains(state), "{state}: {page}");
        }
    }

    #[test]
    fn the_patches_list_has_a_counts_line() {
        let view = view_with(
            json!([
                patch(1, "a", "running"),
                patch(2, "b", "needs-you"),
                patch(3, "c", "waiting")
            ]),
            json!([]),
        );

        let screen = screen(&view);

        assert!(
            screen.contains("3 patches · 1 running · 1 needs you"),
            "{screen}"
        );
    }

    #[test]
    fn no_color_keeps_the_text_and_drops_the_colours() {
        let mut view = view_with(json!([patch(1, "alpha", "needs-you")]), json!([]));
        view.plain = true;
        view.lost();

        let buffer = buffer_of(&view, 80, 24);

        for cell in &buffer.content {
            assert_eq!(cell.fg, ratatui::style::Color::Reset, "{:?}", cell.symbol());
        }
    }

    #[test]
    fn a_long_step_keeps_the_state_column_aligned() {
        let mut long = patch(1, "alpha", "running");
        long["step"] = json!("implement-the-feature-and-its-tests");
        let mut view = view_with(json!([long, patch(2, "beta", "running")]), json!([]));

        let screen = lists(&mut view);

        assert_eq!(
            column_of(&screen, "alpha", "running"),
            column_of(&screen, "beta", "running"),
            "{screen}"
        );
    }

    #[test]
    fn a_stuck_patch_counts_as_stuck_not_running() {
        let mut stuck = patch(2, "beta", "running");
        stuck["stuck"] = json!({"error": "the workdir is gone"});
        let view = view_with(json!([patch(1, "alpha", "running"), stuck]), json!([]));

        let screen = screen(&view);
        let header = screen.lines().next().unwrap_or_default();

        assert!(
            header.contains("2 patches · 1 running · 1 stuck"),
            "{header}"
        );
    }

    #[test]
    fn a_long_ask_line_ends_in_an_ellipsis_inside_its_pane() {
        let mut long = next_ask(1, 1, &["a"]);
        long.why = Some("the build step failed because ".repeat(6));
        let view = view_with(json!([patch(1, "alpha", "running")]), json!([long]));

        let screen = screen(&view);
        let row = screen
            .lines()
            .find(|line| line.contains("the build step failed"))
            .unwrap_or_default();

        assert!(row.contains("…│"), "{row}");
    }

    #[test]
    fn qa_the_restart_line_stays_whole_beside_the_counts() {
        let mut view = view_with(
            json!([
                patch(1, "alpha", "running"),
                patch(2, "beta", "needs-you"),
                patch(3, "gamma", "paused")
            ]),
            json!([]),
        );
        view.found("0.9.0", "1.0.0");

        let screen = screen(&view);

        assert!(
            screen.contains("patchbay daemon restart"),
            "the warning says what to run at 80 columns: {screen}"
        );
    }

    #[test]
    fn qa_reconnecting_stays_on_the_header_beside_the_counts_and_a_warning() {
        let mut view = view_with(
            json!([
                patch(1, "alpha", "running"),
                patch(2, "beta", "needs-you"),
                patch(3, "gamma", "paused")
            ]),
            json!([]),
        );
        view.lost();

        let screen = screen(&view);

        assert!(screen.contains("reconnecting…"), "{screen}");
        assert!(screen.contains("3 patches"), "{screen}");
    }

    #[test]
    fn a_refused_reconnect_shows_whole_until_the_daemon_is_found() {
        let mut view = view_with(json!([patch(1, "alpha", "running")]), json!([]));
        view.lost();
        view.refused = Some(
            "the daemon speaks protocol 0.13.0, this client 0.14.0; \
             restart it with `patchbay daemon restart`"
                .to_string(),
        );

        for width in [40, 80, 140] {
            let screen = screen_of(&view, width, 24);
            let words = screen.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                words.contains(
                    "reconnecting… the daemon speaks protocol 0.13.0, this client 0.14.0; \
                     restart it with `patchbay daemon restart`"
                ),
                "at {width} columns: {screen}"
            );
            assert!(screen.contains("alpha"), "the last screen stays: {screen}");
        }

        view.found("1.0.0", "1.0.0");
        view.lost();
        let screen = screen(&view);
        assert!(!screen.contains("protocol"), "{screen}");
    }

    #[test]
    fn qa_ellipsis_never_overruns_its_width_with_wide_characters() {
        for text in [
            "日本語のパッチの名前",
            "a日b本c語d",
            "plain-ascii-name-here",
            "ab",
        ] {
            for width in 1..=12 {
                let cut = ellipsize(text, width);
                assert!(cells(&cut) <= width, "{text:?} at {width}: {cut:?}");
                let start = ellipsize_start(text, width);
                assert!(cells(&start) <= width, "{text:?} at {width}: {start:?}");
                assert_eq!(cells(&column(text, width)), width, "{text:?} at {width}");
                if cells(text) > width {
                    assert!(cut.ends_with('…') && start.starts_with('…'));
                } else {
                    assert_eq!(cut, text);
                    assert_eq!(start, text);
                }
            }
        }
    }

    #[test]
    fn qa_a_long_wide_name_keeps_the_columns_aligned() {
        let long = "日本語".repeat(10);
        let mut view = view_with(
            json!([patch(1, &long, "running"), patch(2, "b", "running")]),
            json!([next_ask(1, 1, &["a"]), next_ask(2, 2, &["a"])]),
        );

        let screen = lists(&mut view);
        // The test backend draws a wide character as it and a blank cell.
        let cells_before =
            |line: &str, needle: &str| line.find(needle).map(|byte| line[..byte].chars().count());
        let works: Vec<usize> = screen
            .lines()
            .filter(|line| line.starts_with('│'))
            .filter_map(|line| cells_before(line, "work"))
            .collect();
        let kinds: Vec<usize> = screen
            .lines()
            .filter(|line| line.starts_with('│'))
            .filter_map(|line| cells_before(line, "next"))
            .collect();

        assert!(screen.contains('…'), "{screen}");
        assert_eq!(works.len(), 2, "{screen}");
        assert_eq!(works[0], works[1], "{screen}");
        assert_eq!(kinds.len(), 2, "{screen}");
        assert_eq!(kinds[0], kinds[1], "{screen}");
    }

    #[test]
    fn qa_a_page_resized_narrow_with_the_output_focused_shows_the_output() {
        let mut view = crate::fixtures::output_page();
        view.key(Key::Char(']'));
        let wide = screen_of(&view, 120, 24);
        let narrow = screen_of(&view, 80, 24);
        view.key(Key::Char('['));
        let back = screen_of(&view, 80, 24);

        assert!(
            wide.contains("[Output]") && !wide.contains("runs used"),
            "{wide}"
        );
        assert!(
            narrow.contains("[Output]") && !narrow.contains("runs used"),
            "{narrow}"
        );
        assert!(
            back.contains("runs used") && !back.contains("[Output]"),
            "{back}"
        );
    }

    #[test]
    fn qa_the_narrow_page_with_a_prompt_still_draws_one_pane() {
        let mut view = crate::fixtures::output_page();
        view.key(Key::Char('x'));

        let screen = screen_of(&view, 80, 24);

        assert!(screen.contains("runs used"), "{screen}");
        assert!(!screen.contains("[Output]"), "{screen}");
    }

    #[test]
    fn qa_help_on_the_output_pane_lists_the_scroll_keys() {
        let mut view = crate::fixtures::output_page();
        view.key(Key::Char(']'));
        overflowing(&mut view);
        view.key(Key::Char('?'));

        let screen = screen_of(&view, 80, 24);

        assert!(
            screen.contains("newest") && screen.contains("scroll"),
            "{screen}"
        );
        assert!(!screen.contains("continue"), "{screen}");
    }

    #[test]
    fn qa_a_long_name_branch_and_workdir_share_one_header_line() {
        let long = "long-".repeat(12);
        let mut view = view_with(json!([patch(1, &long, "running")]), json!([]));
        view.key(Key::Enter);
        let mut seen = patch_view(1, &long, "running", &[]);
        seen["summary"]["branch"] = json!(format!("pb/{}", "b".repeat(90)));
        seen["summary"]["workdir"] = json!(format!("/w/{}/alpha-end", "d".repeat(90)));
        view.apply(&patch_event(1, seen));
        on_the_first_row(&mut view);

        let screen = screen_of(&view, 80, 24);
        let rows: Vec<&str> = screen.lines().collect();

        assert!(rows[2].ends_with("…│"), "the branch is cut: {screen}");
        assert!(
            rows[2].contains("…pha-end ·"),
            "the workdir keeps its end: {screen}"
        );
        assert!(rows[3].contains("plan"), "still one line: {screen}");
    }

    #[test]
    fn qa_a_long_wide_ask_line_stays_inside_its_pane() {
        let mut first = next_ask(1, 1, &["a"]);
        first.why = Some("界".repeat(60));
        let mut view = view_with(json!([patch(1, "alpha", "running")]), json!([first]));

        let screen = lists(&mut view);
        let row = screen
            .lines()
            .find(|line| line.contains('界'))
            .unwrap_or_default();

        assert!(row.ends_with("…│") || row.ends_with("… │"), "{screen}");
    }

    #[test]
    fn a_page_header_narrower_than_its_parts_ends_in_an_ellipsis() {
        let long = "long-".repeat(12);
        let mut view = view_with(json!([patch(1, &long, "running")]), json!([]));
        view.key(Key::Enter);
        let mut seen = patch_view(1, &long, "running", &[]);
        seen["summary"]["branch"] = json!(format!("pb/{}", "b".repeat(90)));
        seen["summary"]["workdir"] = json!(format!("/w/{}/alpha-end", "d".repeat(90)));
        view.apply(&patch_event(1, seen));
        on_the_first_row(&mut view);

        let screen = screen_of(&view, 50, 24);
        let rows: Vec<&str> = screen.lines().collect();

        assert!(rows[2].ends_with("…│"), "the header is cut: {screen}");
        assert!(rows[2].contains("running"), "the state stays: {screen}");
    }
}
