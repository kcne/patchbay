use std::time::{Duration, Instant};

use pb_theme::Terminal as Palette;

use gpui::Focusable as _;

use super::*;

const SIZE: GridSize = GridSize {
    columns: 40,
    rows: 10,
    cell_width: 8,
    cell_height: 16,
};

fn screen(palette: &Palette) -> (Terminal, OutputReceiver) {
    let (out, replies) = output();
    (Terminal::new(SIZE, palette, out), replies)
}

fn dark() -> Palette {
    Palette::dark()
}

/// Feeds `bytes` and parses them in one tick.
fn show(terminal: &mut Terminal, bytes: &str) {
    terminal.feed(bytes.as_bytes());
    terminal.tick(Instant::now());
}

fn replies(receiver: &OutputReceiver) -> Vec<String> {
    receiver
        .try_iter()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .collect()
}

fn cell_at(terminal: &mut Terminal, row: usize, column: u16) -> Cell {
    terminal.frame().rows[row]
        .cells
        .iter()
        .find(|c| c.column == column)
        .cloned()
        .expect("a cell at that column")
}

fn rgb(color: gpui::Hsla) -> Rgb {
    Rgb::from_hsla(color)
}

#[test]
fn bytes_fed_in_show_up_in_the_frame() {
    let (mut terminal, _) = screen(&dark());

    show(&mut terminal, "hello");

    assert_eq!(terminal.frame().rows[0].text(), "hello");
}

#[test]
fn colours_resolve_through_the_theme_palette() {
    for palette in [Palette::dark(), Palette::light()] {
        let (mut terminal, _) = screen(&palette);

        show(
            &mut terminal,
            "\x1b[31ma\x1b[38;5;2mb\x1b[38;5;196mc\x1b[38;2;1;2;3md\x1b[0;7me\x1b[0m\x1b[2mf\x1b[0;44mg",
        );

        assert_eq!(
            cell_at(&mut terminal, 0, 0).foreground,
            rgb(palette.ansi[1]),
            "named"
        );
        assert_eq!(
            cell_at(&mut terminal, 0, 1).foreground,
            rgb(palette.ansi[2]),
            "indexed ansi"
        );
        assert_eq!(
            cell_at(&mut terminal, 0, 2).foreground,
            Rgb(255, 0, 0),
            "indexed cube"
        );
        assert_eq!(
            cell_at(&mut terminal, 0, 3).foreground,
            Rgb(1, 2, 3),
            "truecolour"
        );
        let inverse = cell_at(&mut terminal, 0, 4);
        assert_eq!(inverse.foreground, rgb(palette.background), "inverse swaps");
        assert_eq!(inverse.background, Some(rgb(palette.foreground)));
        let dim = cell_at(&mut terminal, 0, 5);
        assert!(dim.faint);
        assert_eq!(dim.foreground, rgb(palette.foreground));
        assert_eq!(
            cell_at(&mut terminal, 0, 6).background,
            Some(rgb(palette.ansi[4]))
        );
        assert_eq!(terminal.frame().background, rgb(palette.background));
    }
}

#[test]
fn an_osc_colour_override_wins_over_the_palette() {
    let (mut terminal, _) = screen(&dark());

    show(
        &mut terminal,
        "\x1b]4;1;rgb:aa/bb/cc\x07\x1b]10;rgb:10/20/30\x07\x1b]11;rgb:40/50/60\x07\x1b[31mr\x1b[0mx",
    );

    let frame_background = terminal.frame().background;
    assert_eq!(frame_background, Rgb(0x40, 0x50, 0x60));
    assert_eq!(
        cell_at(&mut terminal, 0, 0).foreground,
        Rgb(0xaa, 0xbb, 0xcc)
    );
    assert_eq!(
        cell_at(&mut terminal, 0, 1).foreground,
        Rgb(0x10, 0x20, 0x30)
    );
}

#[test]
fn a_wide_glyph_takes_two_cells_and_draws_once() {
    let (mut terminal, _) = screen(&dark());

    show(&mut terminal, "a漢b");

    let row = &terminal.frame().rows[0];
    let wide = row
        .cells
        .iter()
        .find(|c| c.text == "漢")
        .expect("the glyph");
    assert_eq!((wide.column, wide.width), (1, 2));
    assert!(
        row.cells.iter().all(|c| c.column != 2),
        "the spacer is not drawn"
    );
    assert_eq!(
        row.cells.iter().find(|c| c.text == "b").map(|c| c.column),
        Some(3)
    );
}

#[test]
fn block_elements_are_drawn_as_geometry() {
    let (mut terminal, _) = screen(&dark());

    show(&mut terminal, "█▀▄░▌");

    let cells = terminal.frame().rows[0].cells.clone();
    assert!(
        cells.iter().all(|c| !c.blocks.is_empty()),
        "every block has rects"
    );
    assert_eq!(
        cells[0].blocks,
        [BlockRect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            alpha: 1.0
        }]
    );
    assert_eq!(
        cells[1].blocks,
        [BlockRect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 0.5,
            alpha: 1.0
        }]
    );
    assert_eq!(
        cells[2].blocks,
        [BlockRect {
            x: 0.0,
            y: 0.5,
            width: 1.0,
            height: 0.5,
            alpha: 1.0
        }]
    );
    assert_eq!(
        cells[3].blocks,
        [BlockRect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            alpha: 0.25
        }]
    );
    assert_eq!(
        cells[4].blocks,
        [BlockRect {
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 1.0,
            alpha: 1.0
        }]
    );
    assert_eq!(block_rects('a'), None);
    assert_eq!(
        block_rects('\u{259f}').map(|r| r.len()),
        Some(3),
        "three quadrants"
    );
}

#[test]
fn every_underline_style_reaches_the_frame() {
    let (mut terminal, _) = screen(&dark());

    show(
        &mut terminal,
        "\x1b[4:1ma\x1b[4:2mb\x1b[4:3mc\x1b[4:4md\x1b[4:5me\x1b[58;2;9;8;7mf\x1b[24mg",
    );

    let styles: Vec<Option<UnderlineStyle>> = (0..7)
        .map(|c| cell_at(&mut terminal, 0, c).underline.map(|u| u.style))
        .collect();
    assert_eq!(
        styles,
        [
            Some(UnderlineStyle::Single),
            Some(UnderlineStyle::Double),
            Some(UnderlineStyle::Curly),
            Some(UnderlineStyle::Dotted),
            Some(UnderlineStyle::Dashed),
            Some(UnderlineStyle::Dashed),
            None
        ]
    );
    assert_eq!(
        cell_at(&mut terminal, 0, 5).underline.map(|u| u.color),
        Some(Rgb(9, 8, 7)),
        "SGR 58"
    );
    let plain = cell_at(&mut terminal, 0, 0);
    assert_eq!(
        plain.underline.map(|u| u.color),
        Some(plain.foreground),
        "else the text colour"
    );
}

#[test]
fn the_cursor_shape_follows_decscusr() {
    let (mut terminal, _) = screen(&dark());
    let mut shapes = Vec::new();

    for code in ["2", "4", "6"] {
        show(&mut terminal, &format!("\x1b[{code} q"));
        shapes.push(terminal.frame().cursor.map(|c| c.shape));
    }

    assert_eq!(
        shapes,
        [
            Some(CursorShape::Block),
            Some(CursorShape::Underline),
            Some(CursorShape::Bar)
        ]
    );
}

#[test]
fn a_colour_query_is_answered_from_the_palette() {
    let palette = dark();
    let (mut terminal, replies_in) = screen(&palette);

    show(&mut terminal, "\x1b]11;?\x07");

    let Rgb(r, g, b) = rgb(palette.background);
    assert_eq!(
        replies(&replies_in),
        [format!(
            "\x1b]11;rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x07"
        )]
    );
}

#[test]
fn a_size_query_is_answered_from_the_cell_size() {
    let (mut terminal, replies_in) = screen(&dark());

    show(&mut terminal, "\x1b[14t\x1b[18t");

    assert_eq!(replies(&replies_in), ["\x1b[4;160;320t", "\x1b[8;10;40t"]);
}

#[test]
fn synchronized_output_is_reported_supported() {
    let (mut terminal, replies_in) = screen(&dark());

    show(&mut terminal, "\x1b[?2026$p");

    assert_eq!(replies(&replies_in), ["\x1b[?2026;2$y"]);
}

#[test]
fn synchronized_output_flushes_after_its_timeout() {
    let (mut terminal, _) = screen(&dark());
    let start = Instant::now();
    terminal.feed(b"\x1b[?2026hlate");

    terminal.tick(start);
    assert_eq!(
        terminal.frame().rows[0].text(),
        "",
        "held back inside the block"
    );
    terminal.tick(start + Terminal::sync_timeout() + Duration::from_millis(1));

    assert_eq!(terminal.frame().rows[0].text(), "late");
}

#[test]
fn resize_changes_the_grid_and_the_size_reply() {
    let (mut terminal, replies_in) = screen(&dark());

    terminal.resize(GridSize {
        columns: 20,
        rows: 5,
        cell_width: 10,
        cell_height: 20,
    });
    show(&mut terminal, "\x1b[14t\x1b[18t");

    assert_eq!(terminal.frame().rows.len(), 5);
    assert_eq!(replies(&replies_in), ["\x1b[4;100;200t", "\x1b[8;5;20t"]);
}

#[test]
fn only_damaged_lines_are_rebuilt() {
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "\r\n\r\n\r\n\r\n");
    terminal.frame();
    assert_eq!(terminal.rebuilt_rows().len(), 10, "the first frame is full");

    show(&mut terminal, "x");
    terminal.frame();

    let mut rebuilt = terminal.rebuilt_rows().to_vec();
    rebuilt.sort_unstable();
    assert_eq!(rebuilt, [4], "cursor on row 4: only it changed");
}

#[test]
fn a_flood_is_parsed_up_to_the_cap_per_frame() {
    let (mut terminal, _) = screen(&dark());
    let line = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\r\n";
    let flood = line.repeat(3 * 1024 * 1024 / line.len());
    terminal.feed(flood.as_bytes());
    terminal.feed(b"END");

    terminal.tick(Instant::now());
    let after_one = terminal.pending_bytes();
    assert!(
        flood.len() + 3 - after_one <= PARSE_CAP,
        "one tick parsed more than the cap"
    );
    assert!(after_one > 0);
    assert!(!terminal.frame().rows[9].text().contains("END"));

    while terminal.pending_bytes() > 0 {
        terminal.tick(Instant::now());
    }

    assert!(
        terminal.frame().rows[9].text().starts_with("END"),
        "the rest arrived, in order"
    );
}

#[test]
fn replies_leave_in_order_on_one_channel() {
    let palette = dark();
    let (mut terminal, replies_in) = screen(&palette);

    show(&mut terminal, "\x1b[18t\x1b]11;?\x07\x1b[?2026$p");

    let all = replies(&replies_in);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0], "\x1b[8;10;40t");
    assert!(all[1].starts_with("\x1b]11;rgb:"));
    assert_eq!(all[2], "\x1b[?2026;2$y");
}

#[test]
fn a_grid_fits_the_bounds_by_whole_cells() {
    let grid = GridSize::fit(805.0, 170.0, 8.0, 17.55);

    assert_eq!(
        grid,
        GridSize {
            columns: 100,
            rows: 9,
            cell_width: 8,
            cell_height: 18,
        }
    );
}

#[test]
fn a_grid_from_tiny_bounds_keeps_the_emulator_minimum() {
    let grid = GridSize::fit(0.0, 3.0, 8.0, 17.55);

    assert_eq!((grid.columns, grid.rows), (2, 1));
}

#[test]
fn a_collapsed_grid_still_takes_input() {
    let (mut terminal, _) = screen(&dark());

    terminal.resize(GridSize {
        columns: 0,
        rows: 0,
        cell_width: 8,
        cell_height: 16,
    });
    show(&mut terminal, "abc\r\nde");

    let frame = terminal.frame();
    assert_eq!(frame.columns, 2);
    assert_eq!(frame.rows.len(), 1);
}

#[test]
fn a_terminal_made_with_no_cells_takes_input() {
    let (out, _replies) = output();
    let mut terminal = Terminal::new(
        GridSize {
            columns: 0,
            rows: 0,
            cell_width: 8,
            cell_height: 16,
        },
        &dark(),
        out,
    );

    show(&mut terminal, "abc");

    assert_eq!(terminal.frame().rows.len(), 1);
}

#[test]
fn the_cursor_carries_the_text_colour_drawn_over_it() {
    for palette in [Palette::dark(), Palette::light()] {
        let (mut terminal, _) = screen(&palette);

        let cursor = terminal.frame().cursor.expect("a cursor");

        assert_eq!(cursor.color, rgb(palette.cursor));
        assert_eq!(cursor.text, rgb(palette.cursor_text));
    }
}

#[test]
fn a_hidden_cursor_stays_hidden_when_the_program_shows_it() {
    let (mut terminal, _) = screen(&dark());

    terminal.hide_cursor(true);
    show(&mut terminal, "\x1b[?25hshown");
    let hidden = terminal.frame().cursor;
    terminal.hide_cursor(false);
    let back = terminal.frame().cursor;

    assert_eq!(hidden, None, "a hidden cursor is not drawn");
    assert!(
        back.is_some(),
        "the program's cursor shows again once unhidden"
    );
    assert!(terminal.frame().rows[0].text().starts_with("shown"));
}

#[test]
fn the_cursor_on_a_wide_glyph_covers_both_cells() {
    let (mut terminal, _) = screen(&dark());

    show(&mut terminal, "a漢\x1b[2G");
    let on_glyph = terminal.frame().cursor.expect("a cursor");
    show(&mut terminal, "\x1b[3G");
    let on_spacer = terminal.frame().cursor.expect("a cursor");
    show(&mut terminal, "\x1b[1G");
    let on_narrow = terminal.frame().cursor.expect("a cursor");

    assert_eq!((on_glyph.column, on_glyph.width), (1, 2));
    assert_eq!((on_spacer.column, on_spacer.width), (1, 2));
    assert_eq!((on_narrow.column, on_narrow.width), (0, 1));
}

#[test]
fn a_hidden_block_element_is_not_drawn() {
    let (mut terminal, _) = screen(&dark());

    show(&mut terminal, "\x1b[8m█▀\x1b[0m");

    let row = &terminal.frame().rows[0];
    assert!(row.cells.iter().all(|c| c.blocks.is_empty()));
}

#[test]
fn the_sync_timeout_is_the_one_the_emulator_sets() {
    let (mut terminal, _) = screen(&dark());
    let start = Instant::now();
    terminal.feed(b"\x1b[?2026hlate");
    terminal.tick(start);

    terminal.tick(start + Terminal::sync_timeout() - Duration::from_millis(1));
    let before = terminal.frame().rows[0].text();
    terminal.tick(start + Terminal::sync_timeout());
    let at = terminal.frame().rows[0].text();

    assert_eq!((before.as_str(), at.as_str()), ("", "late"));
}

// --- selection, scrollback, links (#356) ---

const TALL: GridSize = GridSize {
    columns: 40,
    rows: 24,
    cell_width: 8,
    cell_height: 16,
};

fn tall() -> Terminal {
    let (out, _) = output();
    Terminal::new(TALL, &dark(), out)
}

fn at(row: i32, column: u16) -> Point {
    Point { row, column }
}

/// "line 0" … "line {count-1}", one per row.
fn numbered(count: usize) -> String {
    (0..count)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn screen_text(terminal: &mut Terminal) -> Vec<String> {
    terminal.frame().rows.iter().map(Row::text).collect()
}

#[test]
fn dragging_selects_and_the_frame_marks_the_cells() {
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "alpha beta\r\ngamma delta");

    terminal.select_start(at(0, 2), SelectionKind::Simple);
    terminal.select_to(at(1, 3));

    assert_eq!(terminal.selection_text().as_deref(), Some("pha beta\ngamm"));
    let marked = |terminal: &mut Terminal, row: usize| -> Vec<u16> {
        terminal.frame().rows[row]
            .cells
            .iter()
            .filter(|c| c.selected)
            .map(|c| c.column)
            .collect()
    };
    assert_eq!(marked(&mut terminal, 0).first(), Some(&2));
    assert!(!marked(&mut terminal, 0).contains(&1));
    assert_eq!(marked(&mut terminal, 1), vec![0, 1, 2, 3]);
}

#[test]
fn a_click_without_a_drag_selects_nothing() {
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "alpha beta");

    terminal.select_start(at(0, 2), SelectionKind::Simple);

    assert_eq!(terminal.selection_text(), None);
}

#[test]
fn double_click_selects_a_word_and_triple_click_a_line() {
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "alpha beta\r\ngamma delta");

    terminal.select_start(at(0, 7), SelectionKind::Word);
    terminal.select_to(at(0, 7));
    assert_eq!(terminal.selection_text().as_deref(), Some("beta"));

    terminal.select_start(at(1, 3), SelectionKind::Line);
    terminal.select_to(at(1, 3));
    assert_eq!(terminal.selection_text().as_deref(), Some("gamma delta\n"));
}

#[test]
fn shift_click_extends_the_selection() {
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "alpha beta gamma");

    terminal.select_start(at(0, 0), SelectionKind::Simple);
    terminal.select_to(at(0, 4));
    terminal.select_to(at(0, 9));

    assert_eq!(terminal.selection_text().as_deref(), Some("alpha beta"));
}

#[test]
fn a_selection_spanning_scrollback_copies_in_order() {
    let (mut terminal, _) = screen(&dark());
    // 50 "a" wrap over two rows; then 15 more lines push the top into history.
    let mut text = format!("{}\r\nb", "a".repeat(50));
    for _ in 0..15 {
        text.push_str("\r\nz");
    }
    show(&mut terminal, &text);
    // 18 rows were printed on a 10-row screen: 8 are history, "a…" starts at -8.

    terminal.select_start(at(-8, 0), SelectionKind::Simple);
    terminal.select_to(at(0, 0));

    let expected = format!("{}\nb\nz\nz\nz\nz\nz\nz", "a".repeat(50));
    assert_eq!(terminal.selection_text(), Some(expected));
}

#[test]
fn scrolling_back_shows_history_and_the_scrollbar_position() {
    let mut terminal = tall();
    show(&mut terminal, &numbered(200));
    assert_eq!(terminal.frame().scrollbar.map(|s| s.offset), Some(0));

    terminal.scroll(10);

    let rows = screen_text(&mut terminal);
    assert_eq!(rows[0], "line 166");
    assert_eq!(rows[23], "line 189");
    assert_eq!(
        terminal.frame().scrollbar,
        Some(Scrollbar {
            offset: 10,
            history: 176,
            rows: 24
        })
    );
}

#[test]
fn scrolling_is_clamped_to_the_history() {
    let mut terminal = tall();
    show(&mut terminal, &numbered(30));

    terminal.scroll(1000);
    assert_eq!(terminal.frame().scrollbar.map(|s| s.offset), Some(6));
    terminal.scroll(-1000);

    assert_eq!(terminal.frame().scrollbar.map(|s| s.offset), Some(0));
}

#[test]
fn a_view_point_follows_the_scroll() {
    let mut terminal = tall();
    show(&mut terminal, &numbered(200));
    assert_eq!(terminal.view_point(0, 3), at(0, 3));

    terminal.scroll(10);

    assert_eq!(terminal.view_point(0, 3), at(-10, 3));
    assert_eq!(terminal.view_point(2, 500), at(-8, 39));
}

#[test]
fn no_history_means_no_scrollbar() {
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "hello");

    assert_eq!(terminal.frame().scrollbar, None);
}

#[test]
fn new_output_while_scrolled_back_keeps_the_view() {
    let mut terminal = tall();
    show(&mut terminal, &numbered(200));
    terminal.scroll(10);

    show(
        &mut terminal,
        "\r\nmore 1\r\nmore 2\r\nmore 3\r\nmore 4\r\nmore 5",
    );

    let rows = screen_text(&mut terminal);
    assert_eq!(rows[0], "line 166");
    let bar = terminal.frame().scrollbar;
    assert_eq!(bar.map(|s| s.offset), Some(15));
    assert_eq!(bar.map(|s| s.history), Some(181));
}

#[test]
fn the_alternate_screen_has_no_scrollback() {
    let mut terminal = tall();
    show(&mut terminal, &numbered(100));

    show(&mut terminal, "\x1b[?1049h\x1b[Halt screen");
    terminal.scroll(10);
    assert_eq!(terminal.frame().scrollbar, None);
    assert_eq!(screen_text(&mut terminal)[0], "alt screen");

    show(&mut terminal, "\x1b[?1049l");
    terminal.scroll(10);
    assert_eq!(terminal.frame().scrollbar.map(|s| s.offset), Some(10));
}

#[test]
fn an_osc8_link_is_found_under_the_pointer() {
    let (mut terminal, _) = screen(&dark());
    show(
        &mut terminal,
        "go \x1b]8;;https://x.dev\x07click here\x1b]8;;\x07 now",
    );

    let link = terminal.link_at(at(0, 5));

    assert_eq!(
        link,
        Some(Link {
            uri: "https://x.dev".into(),
            openable: true
        })
    );
    assert_eq!(terminal.link_at(at(0, 1)), None);
    assert_eq!(terminal.link_at(at(0, 20)), None);
}

#[test]
fn a_plain_url_is_detected() {
    let (mut terminal, _) = screen(&dark());
    show(
        &mut terminal,
        "see https://github.com/kcne/patchbay/pull/1.",
    );

    let link = terminal.link_at(at(0, 10));

    assert_eq!(
        link.map(|l| l.uri).as_deref(),
        Some("https://github.com/kcne/patchbay/pull/1")
    );
    assert_eq!(terminal.link_at(at(0, 1)), None);
    // 44 characters wrap at column 40: the dot is row 1, column 3 and not part of the link
    assert_eq!(terminal.link_at(at(1, 2)).map(|l| l.openable), Some(true));
    assert_eq!(terminal.link_at(at(1, 3)), None);
}

#[test]
fn only_web_and_mail_links_open() {
    let (mut terminal, _) = screen(&dark());
    show(
        &mut terminal,
        "\x1b]8;;file:///Applications/Calculator.app\x07calc\x1b]8;;\x07 \x1b]8;;x-custom:run\x07run\x1b]8;;\x07 \x1b]8;;mailto:a@b.dev\x07mail\x1b]8;;\x07",
    );

    let calc = terminal.link_at(at(0, 1));
    let custom = terminal.link_at(at(0, 6));
    let mail = terminal.link_at(at(0, 11));

    assert_eq!(calc.map(|l| l.openable), Some(false));
    assert_eq!(custom.map(|l| l.openable), Some(false));
    assert_eq!(mail.map(|l| l.openable), Some(true));
}

#[test]
fn cmd_hover_underlines_the_whole_link() {
    let (mut terminal, _) = screen(&dark());
    // 20 + 30 characters wrap over two 40-column rows.
    show(
        &mut terminal,
        &format!("https://example.com/{} tail", "a".repeat(30)),
    );
    let linked = |terminal: &mut Terminal, row: usize| -> Vec<u16> {
        terminal.frame().rows[row]
            .cells
            .iter()
            .filter(|c| c.link)
            .map(|c| c.column)
            .collect()
    };
    assert!(linked(&mut terminal, 0).is_empty());

    terminal.set_link_hover(Some(at(0, 5)));

    assert_eq!(linked(&mut terminal, 0), (0..40).collect::<Vec<u16>>());
    assert_eq!(linked(&mut terminal, 1), (0..10).collect::<Vec<u16>>());

    terminal.set_link_hover(None);
    assert!(linked(&mut terminal, 0).is_empty());
}

#[test]
fn output_into_the_selection_clears_it() {
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "alpha beta");
    terminal.select_start(at(0, 0), SelectionKind::Simple);
    terminal.select_to(at(0, 4));
    assert!(terminal.selection_text().is_some());

    show(&mut terminal, "\r\x1b[2KXYZ");

    assert_eq!(terminal.selection_text(), None);
    assert!(terminal.frame().rows[0].cells.iter().all(|c| !c.selected));
}

#[test]
fn output_that_overwrites_the_selection_drops_it() {
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "alpha beta");
    terminal.select_start(at(0, 0), SelectionKind::Simple);
    terminal.select_to(at(0, 4));

    show(&mut terminal, "\rXYZ");

    assert_eq!(terminal.selection_text(), None);
    assert!(terminal.frame().rows[0].cells.iter().all(|c| !c.selected));
}

/// Ten rows `line0`..`line9`, the screen full.
fn ten_lines(terminal: &mut Terminal) {
    let lines: Vec<String> = (0..10).map(|n| format!("line{n}")).collect();
    show(terminal, &lines.join("\r\n"));
}

#[test]
fn a_selection_follows_output_that_scrolls_the_grid() {
    let (mut terminal, _) = screen(&dark());
    ten_lines(&mut terminal);
    terminal.select_start(at(0, 0), SelectionKind::Simple);
    terminal.select_to(at(0, 4));

    show(&mut terminal, &"\r\nnew".repeat(5));
    assert_eq!(terminal.selection_text().as_deref(), Some("line0"));
    // line0 is now 5 rows into the history; line1 is just below it.
    terminal.select_to(at(-4, 4));

    assert_eq!(terminal.selection_text().as_deref(), Some("line0\nline1"));
}

#[test]
fn a_selection_follows_a_resize_that_moves_the_grid() {
    let (mut terminal, _) = screen(&dark());
    ten_lines(&mut terminal);
    terminal.select_start(at(5, 0), SelectionKind::Simple);
    terminal.select_to(at(5, 4));

    // Four fewer rows push line0..line3 into the history; line5 is now on row 1.
    terminal.resize(GridSize { rows: 6, ..SIZE });
    assert_eq!(terminal.selection_text().as_deref(), Some("line5"));
    terminal.select_to(at(0, 0));

    assert_eq!(terminal.selection_text().as_deref(), Some("line4\nl"));
}

#[test]
fn a_click_follows_output_that_scrolls_the_grid() {
    let (mut terminal, _) = screen(&dark());
    ten_lines(&mut terminal);
    terminal.select_start(at(0, 0), SelectionKind::Simple);

    show(&mut terminal, &"\r\nnew".repeat(5));
    terminal.select_to(at(-5, 4));

    assert_eq!(terminal.selection_text().as_deref(), Some("line0"));
}

#[test]
fn a_dropped_selection_does_not_come_back_on_shift_click() {
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "alpha beta");
    terminal.select_start(at(0, 0), SelectionKind::Simple);
    terminal.select_to(at(0, 4));

    show(&mut terminal, "\x1b[2J");
    terminal.select_to(at(0, 9));

    assert_eq!(terminal.selection_text(), None);
}

#[test]
fn the_hovered_link_follows_output_that_scrolls_the_grid() {
    let (mut terminal, _) = screen(&dark());
    show(
        &mut terminal,
        &format!("{}https://x.dev/a", "\r\n".repeat(9)),
    );
    terminal.set_link_hover(Some(at(9, 3)));
    assert!(terminal.frame().rows[9].cells.iter().any(|c| c.link));

    // The link scrolls up from under the pointer; `new` takes its row.
    show(&mut terminal, &"\r\nnew".repeat(5));

    let frame = terminal.frame();
    assert!(
        frame
            .rows
            .iter()
            .all(|row| row.cells.iter().all(|c| !c.link)),
        "a cell is underlined though no link is under the pointer"
    );
}

#[test]
fn a_click_without_a_drag_keeps_damage_tracking() {
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "\r\n\r\n\r\n\r\n");
    terminal.frame();
    terminal.select_start(at(0, 2), SelectionKind::Simple);
    terminal.frame();

    show(&mut terminal, "x");
    terminal.frame();

    assert_eq!(
        terminal.rebuilt_rows(),
        [4],
        "cursor on row 4: only it changed"
    );
}

#[test]
fn a_hovered_link_is_underlined_in_the_link_colour() {
    let palette = dark();
    let (mut terminal, _) = screen(&palette);
    show(&mut terminal, "see https://x.dev now");

    terminal.set_link_hover(Some(at(0, 6)));

    let underline = cell_at(&mut terminal, 0, 6).underline.map(|u| u.color);
    assert_eq!(underline, Some(Rgb::from_hsla(palette.link)));
}

#[test]
fn a_plain_file_url_is_shown_but_does_not_open() {
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "open file:///tmp/x.txt now");

    let link = terminal.link_at(at(0, 8));

    assert_eq!(
        link,
        Some(Link {
            uri: "file:///tmp/x.txt".into(),
            openable: false
        })
    );
}

#[gpui::test]
fn cmd_c_copies_the_selection_to_the_clipboard(cx: &mut gpui::TestAppContext) {
    let (pane, cx) = cx.add_window_view(|_, cx| {
        let (out, _) = output();
        TerminalPane::new(Terminal::new(SIZE, &dark(), out), cx)
    });
    pane.update(cx, |pane, _| {
        let terminal = pane.terminal_mut();
        show(terminal, "alpha beta");
        terminal.select_start(at(0, 6), SelectionKind::Simple);
        terminal.select_to(at(0, 9));
    });
    cx.update(|window, cx| pane.focus_handle(cx).focus(window, cx));

    cx.simulate_keystrokes("cmd-c");

    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("beta"));
}

#[gpui::test]
fn an_owner_copies_the_selection_and_pastes_the_clipboard(cx: &mut gpui::TestAppContext) {
    let (out, sent) = output();
    let (pane, cx) =
        cx.add_window_view(|_, cx| TerminalPane::new(Terminal::new(SIZE, &dark(), out), cx));
    pane.update(cx, |pane, cx| {
        pane.copy(cx);
        assert!(cx.read_from_clipboard().is_none(), "nothing is selected");
        let terminal = pane.terminal_mut();
        show(terminal, "alpha beta");
        terminal.select_start(at(0, 6), SelectionKind::Simple);
        terminal.select_to(at(0, 9));

        pane.copy(cx);
        pane.paste(cx);
    });

    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("beta"));
    assert_eq!(replies(&sent).concat(), "beta");
}

// ---- keys, mouse, paste, focus and IME (#358) ----

fn key(code: KeyCode) -> Key {
    Key {
        code,
        text: None,
        modifiers: Mods::default(),
        kind: KeyKind::Press,
    }
}

fn ch(c: char) -> Key {
    Key {
        text: Some(c.to_string()),
        ..key(KeyCode::Char(c))
    }
}

impl Key {
    fn shift(mut self) -> Self {
        self.modifiers.shift = true;
        self
    }
    fn alt(mut self) -> Self {
        self.modifiers.alt = true;
        self
    }
    fn ctrl(mut self) -> Self {
        self.modifiers.ctrl = true;
        self.text = None;
        self
    }
    fn logo(mut self) -> Self {
        self.modifiers.logo = true;
        self
    }
    fn kind(mut self, kind: KeyKind) -> Self {
        self.kind = kind;
        self
    }
}

/// What the key sends, as text, on a fresh terminal after `setup` bytes.
fn sent(setup: &str, key: &Key) -> Option<String> {
    let (mut terminal, out) = screen(&dark());
    show(&mut terminal, setup);
    let _ = replies(&out);
    terminal.key(key);
    let all: String = replies(&out).concat();
    (!all.is_empty()).then_some(all)
}

fn text(s: &str) -> Option<String> {
    Some(s.to_string())
}

#[test]
fn kitty_keyboard_is_answered() {
    let (mut terminal, out) = screen(&dark());

    show(&mut terminal, "\x1b[?u");
    assert_eq!(replies(&out), ["\x1b[?0u"]);

    show(&mut terminal, "\x1b[>5u\x1b[?u");
    assert_eq!(replies(&out), ["\x1b[?5u"]);
}

#[test]
fn shift_enter_under_kitty_is_csi_13_2_u() {
    assert_eq!(
        sent("\x1b[>5u", &key(KeyCode::Enter).shift()),
        text("\x1b[13;2u")
    );
    assert_eq!(sent("\x1b[>5u", &key(KeyCode::Enter)), text("\r"));
}

#[test]
fn legacy_keys_match_xterm() {
    let rows: Vec<(&str, Key, &str)> = vec![
        ("", key(KeyCode::Up), "\x1b[A"),
        ("", key(KeyCode::Down), "\x1b[B"),
        ("", key(KeyCode::Right), "\x1b[C"),
        ("", key(KeyCode::Left), "\x1b[D"),
        ("\x1b[?1h", key(KeyCode::Up), "\x1bOA"),
        ("\x1b[?1h", key(KeyCode::Left), "\x1bOD"),
        ("", key(KeyCode::Up).shift(), "\x1b[1;2A"),
        ("", key(KeyCode::Right).ctrl(), "\x1b[1;5C"),
        ("", key(KeyCode::Home), "\x1b[H"),
        ("", key(KeyCode::End), "\x1b[F"),
        ("\x1b[?1h", key(KeyCode::Home), "\x1bOH"),
        ("", key(KeyCode::PageUp), "\x1b[5~"),
        ("", key(KeyCode::PageDown), "\x1b[6~"),
        ("", key(KeyCode::Insert), "\x1b[2~"),
        ("", key(KeyCode::Delete), "\x1b[3~"),
        ("", key(KeyCode::F(1)), "\x1bOP"),
        ("", key(KeyCode::F(2)), "\x1bOQ"),
        ("", key(KeyCode::F(3)), "\x1bOR"),
        ("", key(KeyCode::F(4)), "\x1bOS"),
        ("", key(KeyCode::F(5)), "\x1b[15~"),
        ("", key(KeyCode::F(6)), "\x1b[17~"),
        ("", key(KeyCode::F(7)), "\x1b[18~"),
        ("", key(KeyCode::F(8)), "\x1b[19~"),
        ("", key(KeyCode::F(9)), "\x1b[20~"),
        ("", key(KeyCode::F(10)), "\x1b[21~"),
        ("", key(KeyCode::F(11)), "\x1b[23~"),
        ("", key(KeyCode::F(12)), "\x1b[24~"),
        ("", key(KeyCode::F(5)).shift(), "\x1b[15;2~"),
        ("", key(KeyCode::Backspace), "\x7f"),
        ("", key(KeyCode::Enter), "\r"),
        ("", key(KeyCode::Enter).shift(), "\r"),
        ("", key(KeyCode::Enter).alt(), "\x1b\r"),
        ("", key(KeyCode::Tab), "\t"),
        ("", key(KeyCode::Tab).shift(), "\x1b[Z"),
        ("", key(KeyCode::Escape), "\x1b"),
        ("", ch('a'), "a"),
        ("", ch('A').shift(), "A"),
        (
            "",
            Key {
                text: Some("é".into()),
                ..key(KeyCode::Char('e'))
            },
            "é",
        ),
        ("", ch('c').ctrl(), "\x03"),
        ("", ch('a').ctrl(), "\x01"),
        ("", ch('z').ctrl(), "\x1a"),
        ("", ch('[').ctrl(), "\x1b"),
        ("", ch(' ').ctrl(), "\0"),
        ("", ch('c').ctrl().shift(), "\x03"),
        // No C0 byte: xterm sends the character itself.
        ("", ch('1').ctrl(), "1"),
        ("", ch('.').ctrl(), "."),
        ("", ch(',').ctrl(), ","),
        ("", ch('1').ctrl().alt(), "\x1b1"),
    ];

    for (setup, key, expected) in rows {
        assert_eq!(sent(setup, &key), text(expected), "{key:?} after {setup:?}");
    }
}

#[test]
fn kitty_table() {
    // Flags: 1 disambiguate, 2 event types, 4 alternate keys, 8 all keys as escapes.
    // Each row is checked against the kitty keyboard protocol's text.
    // The three bugs of the #349 spike (`.work/logs/keys.md`): Escape came out as `CSI 27;1u`
    // (modifier 1 is omitted); Ctrl+letter, Ctrl+Backspace and Alt+letter stayed legacy
    // bytes under disambiguate; Shift+Tab stayed `CSI Z` (the spec says `CSI 9;2u`).
    let press = KeyKind::Press;
    let rows: Vec<(u8, Key, Option<&str>)> = vec![
        // flag 1
        (1, key(KeyCode::Escape), Some("\x1b[27u")),
        (1, key(KeyCode::Enter), Some("\r")),
        (1, key(KeyCode::Enter).shift(), Some("\x1b[13;2u")),
        (1, key(KeyCode::Enter).alt(), Some("\x1b[13;3u")),
        (1, key(KeyCode::Tab), Some("\t")),
        (1, key(KeyCode::Tab).shift(), Some("\x1b[9;2u")),
        (1, key(KeyCode::Backspace), Some("\x7f")),
        (1, key(KeyCode::Backspace).ctrl(), Some("\x1b[127;5u")),
        (1, ch('c').ctrl(), Some("\x1b[99;5u")),
        (1, ch('c').ctrl().shift(), Some("\x1b[99;6u")),
        (1, ch('j').ctrl(), Some("\x1b[106;5u")),
        (1, ch(' ').ctrl(), Some("\x1b[32;5u")),
        (1, ch('b').alt(), Some("\x1b[98;3u")),
        (1, ch('b').alt().shift(), Some("\x1b[98;4u")),
        (1, ch('a').logo(), Some("\x1b[97;9u")),
        (1, ch('a'), Some("a")),
        (1, ch('A').shift(), Some("A")),
        (1, key(KeyCode::Up), Some("\x1b[A")),
        (1, key(KeyCode::Up).shift(), Some("\x1b[1;2A")),
        (1, key(KeyCode::Up).ctrl(), Some("\x1b[1;5A")),
        (1, key(KeyCode::Home), Some("\x1b[H")),
        (1, key(KeyCode::Delete), Some("\x1b[3~")),
        (1, key(KeyCode::F(1)), Some("\x1bOP")),
        (1, key(KeyCode::F(1)).shift(), Some("\x1b[1;2P")),
        (1, key(KeyCode::F(5)), Some("\x1b[15~")),
        (1, key(KeyCode::F(5)).shift(), Some("\x1b[15;2~")),
        // a release is not reported without flag 2
        (1, ch('c').ctrl().kind(KeyKind::Release), None),
        // flags 4 and 8: every key is an escape, with the shifted key as alternate
        (12, key(KeyCode::Escape), Some("\x1b[27u")),
        (12, key(KeyCode::Enter), Some("\x1b[13u")),
        (12, key(KeyCode::Tab), Some("\x1b[9u")),
        (12, key(KeyCode::Backspace), Some("\x1b[127u")),
        (12, ch('a'), Some("\x1b[97u")),
        (12, ch('A').shift(), Some("\x1b[97:65;2u")),
        (12, ch('a').ctrl(), Some("\x1b[97;5u")),
        (12, key(KeyCode::Up), Some("\x1b[A")),
        (12, key(KeyCode::F(5)), Some("\x1b[15~")),
        // flags 1 and 2: press, repeat and release
        (3, key(KeyCode::Escape), Some("\x1b[27u")),
        (
            3,
            key(KeyCode::Escape).kind(KeyKind::Release),
            Some("\x1b[27;1:3u"),
        ),
        (
            3,
            key(KeyCode::Up).kind(KeyKind::Repeat),
            Some("\x1b[1;1:2A"),
        ),
        (
            3,
            key(KeyCode::Up).kind(KeyKind::Release),
            Some("\x1b[1;1:3A"),
        ),
        (
            3,
            ch('c').ctrl().kind(KeyKind::Repeat),
            Some("\x1b[99;5:2u"),
        ),
        (
            3,
            ch('c').ctrl().kind(KeyKind::Release),
            Some("\x1b[99;5:3u"),
        ),
        (3, key(KeyCode::Enter).kind(KeyKind::Release), None),
        (3, key(KeyCode::Tab).kind(KeyKind::Release), None),
        (3, key(KeyCode::Backspace).kind(KeyKind::Release), None),
        (3, ch('a').kind(KeyKind::Release), None),
        // flags 2 and 8: those releases are reported too
        (
            10,
            key(KeyCode::Enter).kind(KeyKind::Release),
            Some("\x1b[13;1:3u"),
        ),
        (10, ch('a').kind(KeyKind::Release), Some("\x1b[97;1:3u")),
        (10, ch('a').kind(KeyKind::Repeat), Some("\x1b[97;1:2u")),
        (10, ch('a').kind(press), Some("\x1b[97u")),
    ];

    for (flags, key, expected) in rows {
        let setup = format!("\x1b[>{flags}u");
        assert_eq!(
            sent(&setup, &key),
            expected.map(str::to_string),
            "{key:?} under flags {flags}"
        );
    }
}

#[test]
fn option_is_alt() {
    // Option+b types "∫" on a Mac; the key itself is `b`.
    let option_b = Key {
        text: Some("∫".into()),
        ..ch('b').alt()
    };

    assert_eq!(sent("", &option_b), text("\x1bb"));
    assert_eq!(sent("\x1b[>1u", &option_b), text("\x1b[98;3u"));
}

#[test]
fn typing_scrolls_to_the_bottom() {
    let (mut terminal, _out) = screen(&dark());
    show(&mut terminal, &numbered(30));
    terminal.select_start(at(5, 0), SelectionKind::Simple);
    terminal.select_to(at(5, 3));
    terminal.scroll(10);
    assert_eq!(terminal.frame().scrollbar.map(|s| s.offset), Some(10));

    terminal.key(&ch('x'));

    assert_eq!(terminal.frame().scrollbar.map(|s| s.offset), Some(0));
    assert!(terminal.selection_text().is_some());
}

fn click(button: MouseButton, action: MouseAction, column: u16, row: u16) -> MouseReport {
    MouseReport {
        button,
        action,
        column,
        row,
        modifiers: Mods::default(),
    }
}

/// What the terminal sent for `report` after `setup` bytes, and whether it took the event.
fn mouse_sent(setup: &str, report: MouseReport) -> (bool, Option<String>) {
    let (mut terminal, out) = screen(&dark());
    show(&mut terminal, setup);
    let _ = replies(&out);
    let taken = terminal.mouse(report);
    let all: String = replies(&out).concat();
    (taken, (!all.is_empty()).then_some(all))
}

#[test]
fn mouse_reports_follow_the_programs_mode() {
    use MouseAction::*;
    use MouseButton::*;
    let press = click(Left, Press, 4, 2);
    let release = click(Left, Release, 4, 2);

    // no mode: nothing sent, the caller selects
    assert_eq!(mouse_sent("", press), (false, None));
    assert_eq!(mouse_sent("", click(WheelUp, Press, 4, 2)), (false, None));

    // ?1000: press and release, no drag
    assert_eq!(mouse_sent("\x1b[?1000h", press), (true, text("\x1b[M %#")));
    assert_eq!(
        mouse_sent("\x1b[?1000h", release),
        (true, text("\x1b[M#%#"))
    );
    assert_eq!(
        mouse_sent("\x1b[?1000h", click(Left, Drag, 5, 2)),
        (true, None)
    );

    // SGR
    assert_eq!(
        mouse_sent("\x1b[?1000h\x1b[?1006h", press),
        (true, text("\x1b[<0;5;3M"))
    );
    assert_eq!(
        mouse_sent("\x1b[?1000h\x1b[?1006h", release),
        (true, text("\x1b[<0;5;3m"))
    );
    assert_eq!(
        mouse_sent("\x1b[?1000h\x1b[?1006h", click(Right, Press, 4, 2)),
        (true, text("\x1b[<2;5;3M"))
    );

    // ?1002: drag; ?1003: motion
    assert_eq!(
        mouse_sent("\x1b[?1002h\x1b[?1006h", click(Left, Drag, 5, 2)),
        (true, text("\x1b[<32;6;3M"))
    );
    assert_eq!(
        mouse_sent("\x1b[?1002h\x1b[?1006h", click(Motionless, Move, 5, 2)),
        (true, None)
    );
    assert_eq!(
        mouse_sent("\x1b[?1003h\x1b[?1006h", click(Motionless, Move, 5, 2)),
        (true, text("\x1b[<35;6;3M"))
    );

    // modifiers
    let shift_alt_ctrl = MouseReport {
        modifiers: Mods {
            shift: true,
            alt: true,
            ctrl: true,
            logo: false,
        },
        ..press
    };
    assert_eq!(
        mouse_sent("\x1b[?1000h\x1b[?1006h", shift_alt_ctrl),
        (true, text("\x1b[<28;5;3M"))
    );

    // X10 encoding: coordinates past 223 are dropped
    assert_eq!(
        mouse_sent("\x1b[?1000h", click(Left, Press, 223, 2)),
        (true, None)
    );
    assert_eq!(
        mouse_sent("\x1b[?1000h", click(Left, Press, 4, 223)),
        (true, None)
    );

    // wheel: buttons 64 and 65 under a mouse mode
    assert_eq!(
        mouse_sent("\x1b[?1000h\x1b[?1006h", click(WheelUp, Press, 4, 2)),
        (true, text("\x1b[<64;5;3M"))
    );
    assert_eq!(
        mouse_sent("\x1b[?1000h\x1b[?1006h", click(WheelDown, Press, 4, 2)),
        (true, text("\x1b[<65;5;3M"))
    );

    // alternate scroll: arrows on the alternate screen
    assert_eq!(
        mouse_sent("\x1b[?1049h\x1b[?1007h", click(WheelUp, Press, 4, 2)),
        (true, text("\x1b[A"))
    );
    assert_eq!(
        mouse_sent(
            "\x1b[?1049h\x1b[?1007h\x1b[?1h",
            click(WheelDown, Press, 4, 2)
        ),
        (true, text("\x1bOB"))
    );
    assert_eq!(
        mouse_sent("\x1b[?1007h", click(WheelUp, Press, 4, 2)),
        (false, None)
    );
}

#[test]
fn a_program_that_asks_for_the_mouse_in_pixels_gets_the_middle_of_the_cell() {
    use MouseAction::*;
    use MouseButton::*;
    let pixels = "\x1b[?1003h\x1b[?1016h";

    assert_eq!(
        mouse_sent(pixels, click(Left, Press, 10, 5)),
        (true, text("\x1b[<0;84;88M"))
    );
    assert_eq!(
        mouse_sent(pixels, click(Left, Release, 10, 5)),
        (true, text("\x1b[<0;84;88m"))
    );
    assert_eq!(
        mouse_sent(pixels, click(Motionless, Move, 39, 9)),
        (true, text("\x1b[<35;316;152M")),
        "the last cell"
    );
    assert_eq!(
        mouse_sent(pixels, click(WheelDown, Press, 0, 0)),
        (true, text("\x1b[<65;4;8M"))
    );
}

#[test]
fn clicks_reach_the_program_before_the_cell_size_is_known() {
    let (out, written) = output();
    let size = GridSize {
        cell_width: 0,
        cell_height: 0,
        ..SIZE
    };
    let mut terminal = Terminal::new(size, &dark(), out);
    show(&mut terminal, "\x1b[?1000h\x1b[?1006h");

    terminal.mouse(click(MouseButton::Left, MouseAction::Press, 4, 2));

    assert_eq!(replies(&written), ["\x1b[<0;5;3M"]);
}

/// A pane in a test window, drawn once so its bounds are known, and what it writes.
fn pane_window(
    cx: &mut gpui::TestAppContext,
) -> (
    gpui::Entity<TerminalPane>,
    &mut gpui::VisualTestContext,
    OutputReceiver,
) {
    let (out, written) = output();
    let (pane, cx) =
        cx.add_window_view(|_, cx| TerminalPane::new(Terminal::new(SIZE, &dark(), out), cx));
    // A test window starts inactive.
    cx.update(|window, cx| {
        window.activate_window();
        pane.focus_handle(cx).focus(window, cx);
    });
    cx.run_until_parked();
    (pane, cx, written)
}

/// The middle of cell (`column`, `row`) in window pixels.
fn cell_center(
    cx: &mut gpui::VisualTestContext,
    column: u16,
    row: u16,
) -> gpui::Point<gpui::Pixels> {
    let (width, height) = cx.update(|window, _| cell_size(window));
    gpui::point(
        gpui::px((f32::from(column) + 0.5) * f32::from(width)),
        gpui::px((f32::from(row) + 0.5) * f32::from(height)),
    )
}

/// Drags the left button from cell (1, 0) to cell (4, 0) with `modifiers` held.
fn drag(cx: &mut gpui::VisualTestContext, modifiers: gpui::Modifiers) {
    let left = gpui::MouseButton::Left;
    let (from, to) = (cell_center(cx, 1, 0), cell_center(cx, 4, 0));
    cx.simulate_mouse_down(from, left, modifiers);
    cx.simulate_mouse_move(to, left, modifiers);
    cx.simulate_mouse_up(to, left, modifiers);
}

#[gpui::test]
fn shift_drag_selects_even_when_the_program_has_the_mouse(cx: &mut gpui::TestAppContext) {
    let (pane, cx, written) = pane_window(cx);
    pane.update(cx, |pane, _| {
        show(pane.terminal_mut(), "\x1b[?1000h\x1b[?1006hhello world");
        let plain = gpui::Modifiers::default();
        let shift = gpui::Modifiers::shift();
        assert!(!pane.selects(plain));
        assert!(pane.selects(shift));
    });
    let _ = replies(&written);

    drag(cx, gpui::Modifiers::shift());

    let selected = pane.update(cx, |pane, _| pane.terminal_mut().selection_text());
    assert_eq!(selected.as_deref(), Some("ello"));
    assert!(
        replies(&written).is_empty(),
        "a Shift-drag reached the program"
    );

    pane.update(cx, |pane, _| pane.terminal_mut().clear_selection());
    drag(cx, gpui::Modifiers::default());

    let selected = pane.update(cx, |pane, _| pane.terminal_mut().selection_text());
    assert_eq!(selected, None);
    assert_eq!(replies(&written).concat(), "\x1b[<0;2;1M\x1b[<0;5;1m");

    pane.update(cx, |pane, _| {
        show(pane.terminal_mut(), "\x1b[?1000l");
        assert!(pane.selects(gpui::Modifiers::default()));
    });
}

#[gpui::test]
fn focus_out_is_reported_when_the_window_deactivates(cx: &mut gpui::TestAppContext) {
    let (pane, cx, written) = pane_window(cx);
    pane.update(cx, |pane, _| show(pane.terminal_mut(), "\x1b[?1004h"));
    let _ = replies(&written);

    cx.deactivate_window();
    assert_eq!(replies(&written), ["\x1b[O"]);

    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert_eq!(replies(&written), ["\x1b[I"]);
}

/// A window that shows a pane only once it is opened, as a new tab would.
struct Tab {
    pane: Option<gpui::Entity<TerminalPane>>,
}

impl gpui::Render for Tab {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        gpui::ParentElement::children(gpui::div(), self.pane.clone())
    }
}

#[gpui::test]
fn focus_out_is_reported_for_a_pane_focused_before_its_first_draw(cx: &mut gpui::TestAppContext) {
    let (tab, cx) = cx.add_window_view(|_, _| Tab { pane: None });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    let (out, written) = output();
    let pane = tab.update_in(cx, |tab, window, cx| {
        let pane = gpui::AppContext::new(cx, |cx| {
            TerminalPane::new(Terminal::new(SIZE, &dark(), out), cx)
        });
        pane.focus_handle(cx).focus(window, cx);
        tab.pane = Some(pane.clone());
        cx.notify();
        pane
    });
    cx.run_until_parked();
    pane.update(cx, |pane, _| show(pane.terminal_mut(), "\x1b[?1004h"));
    let _ = replies(&written);

    cx.deactivate_window();
    assert_eq!(replies(&written), ["\x1b[O"]);
}

/// A pane with history above the live screen, the program holding the mouse.
fn scrollable_pane(
    cx: &mut gpui::TestAppContext,
) -> (
    gpui::Entity<TerminalPane>,
    &mut gpui::VisualTestContext,
    OutputReceiver,
) {
    let (pane, cx, written) = pane_window(cx);
    pane.update(cx, |pane, _| {
        let lines: String = (0..30).map(|n| format!("line {n}\r\n")).collect();
        show(pane.terminal_mut(), &lines);
        // 1003: every move is reported, so a move could pull the view back too.
        show(pane.terminal_mut(), "\x1b[?1003h\x1b[?1006h");
    });
    let _ = replies(&written);
    (pane, cx, written)
}

fn view_offset(
    pane: &gpui::Entity<TerminalPane>,
    cx: &mut gpui::VisualTestContext,
) -> Option<usize> {
    pane.update(cx, |pane, _| {
        pane.terminal_mut().frame().scrollbar.map(|bar| bar.offset)
    })
}

#[gpui::test]
fn shift_wheel_scrolls_back_with_a_horizontal_delta(cx: &mut gpui::TestAppContext) {
    let (pane, cx, written) = scrollable_pane(cx);
    let position = cell_center(cx, 2, 2);

    // macOS turns Shift+wheel on a mouse into a horizontal scroll.
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Lines(gpui::point(3.0, 0.0)),
        modifiers: gpui::Modifiers::shift(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });

    assert_eq!(view_offset(&pane, cx), Some(3));
    assert!(replies(&written).is_empty());
}

#[gpui::test]
fn a_click_while_scrolled_back_returns_to_the_live_screen_unreported(
    cx: &mut gpui::TestAppContext,
) {
    let (pane, cx, written) = scrollable_pane(cx);
    pane.update(cx, |pane, _| pane.terminal_mut().scroll(5));
    let position = cell_center(cx, 2, 2);

    cx.simulate_mouse_move(position, None, gpui::Modifiers::default());
    assert_eq!(view_offset(&pane, cx), Some(5), "a move left the history");
    cx.simulate_click(position, gpui::Modifiers::default());

    assert_eq!(view_offset(&pane, cx), Some(0));
    assert!(
        replies(&written).is_empty(),
        "the program saw a click on history"
    );

    cx.simulate_click(position, gpui::Modifiers::default());
    assert_eq!(replies(&written).concat(), "\x1b[<0;3;3M\x1b[<0;3;3m");
}

#[test]
fn paste_is_bracketed_when_asked() {
    let (mut terminal, out) = screen(&dark());

    terminal.paste("a\nb");
    assert_eq!(replies(&out).concat(), "a\rb");

    show(&mut terminal, "\x1b[?2004h");
    terminal.paste("a\nb");
    assert_eq!(replies(&out).concat(), "\x1b[200~a\nb\x1b[201~");

    terminal.paste("x\x1b[201~y\x1bz");
    assert_eq!(replies(&out).concat(), "\x1b[200~xyz\x1b[201~");
}

#[test]
fn focus_reports_when_asked() {
    let (mut terminal, out) = screen(&dark());

    terminal.focus(true);
    assert!(replies(&out).is_empty());

    show(&mut terminal, "\x1b[?1004h");
    terminal.focus(true);
    terminal.focus(false);
    assert_eq!(replies(&out), ["\x1b[I", "\x1b[O"]);
}

#[test]
fn ime_commits_text_and_shows_the_preedit() {
    let (mut terminal, out) = screen(&dark());

    terminal.set_preedit(Some("に".into()));
    assert_eq!(
        terminal.frame().preedit.as_ref().map(|p| p.text.as_str()),
        Some("に")
    );
    assert!(replies(&out).is_empty());

    terminal.commit_text("日本");
    terminal.set_preedit(None);
    assert_eq!(replies(&out).concat(), "日本");
    assert_eq!(terminal.frame().preedit, None);
}

#[test]
fn ime_preedit_shows_where_the_hidden_cursor_is() {
    // Claude Code and every full-screen program hide the cursor and draw their own.
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "\x1b[?25l\x1b[3;5H");

    terminal.set_preedit(Some("に".into()));

    let frame = terminal.frame();
    assert_eq!(frame.cursor, None);
    assert_eq!(
        frame.preedit,
        Some(Preedit {
            text: "に".into(),
            column: 4,
            row: 2,
        })
    );
}

#[gpui::test]
fn typing_in_the_pane_writes_to_the_output(cx: &mut gpui::TestAppContext) {
    let (out, written) = output();
    let (pane, cx) =
        cx.add_window_view(|_, cx| TerminalPane::new(Terminal::new(SIZE, &dark(), out), cx));
    cx.update(|window, cx| pane.focus_handle(cx).focus(window, cx));
    pane.update(cx, |pane, _| show(pane.terminal_mut(), "\x1b[>5u"));

    cx.simulate_keystrokes("a shift-enter ctrl-c left");

    let sent: String = written
        .try_iter()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .collect();
    assert_eq!(sent, "a\x1b[13;2u\x1b[99;5u\x1b[D");
}

#[test]
fn x10_reports_the_last_cell_it_can() {
    let report = click(MouseButton::Left, MouseAction::Press, 222, 2);

    let (mut terminal, out) = screen(&dark());
    show(&mut terminal, "\x1b[?1000h");
    terminal.resize(GridSize {
        columns: 240,
        ..SIZE
    });
    terminal.mouse(report);

    let sent: Vec<Vec<u8>> = out.try_iter().collect();
    assert_eq!(sent, [vec![0x1b, b'[', b'M', 32, 255, 35]]);
}

// --- smooth scrolling (#448) ---

/// A pane with 21 lines of history above a live screen of `line 21` to `line 29` and a blank row.
fn history_pane(
    cx: &mut gpui::TestAppContext,
) -> (
    gpui::Entity<TerminalPane>,
    &mut gpui::VisualTestContext,
    OutputReceiver,
) {
    let (pane, cx, written) = pane_window(cx);
    pane.update(cx, |pane, _| {
        let lines: String = (0..30).map(|n| format!("line {n}\r\n")).collect();
        show(pane.terminal_mut(), &lines);
    });
    let _ = replies(&written);
    (pane, cx, written)
}

fn wheel(cx: &mut gpui::VisualTestContext, delta: gpui::ScrollDelta, phase: gpui::TouchPhase) {
    let position = cell_center(cx, 2, 2);
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta,
        modifiers: gpui::Modifiers::default(),
        touch_phase: phase,
        source: gpui::ScrollSource::Pointer,
    });
}

/// A trackpad moving the view by `lines` of a line height, back into history when positive.
fn trackpad(cx: &mut gpui::VisualTestContext, lines: f32) {
    // Not `cell_size`, which rounds the line height to whole pixels.
    let height = pb_theme::TERMINAL.line_height;
    let delta = gpui::point(gpui::px(0.0), gpui::px(lines * height));
    wheel(
        cx,
        gpui::ScrollDelta::Pixels(delta),
        gpui::TouchPhase::Moved,
    );
}

/// Lets a gesture and its momentum be over.
fn pause(cx: &mut gpui::VisualTestContext) {
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
}

/// The lines the view is scrolled back and the part of a line on top of that.
fn view_position(
    pane: &gpui::Entity<TerminalPane>,
    cx: &mut gpui::VisualTestContext,
) -> (usize, f32) {
    pane.update(cx, |pane, _| {
        let frame = pane.terminal_mut().frame();
        let offset = frame.scrollbar.map_or(0, |bar| bar.offset);
        (offset, frame.shift)
    })
}

fn above_text(
    pane: &gpui::Entity<TerminalPane>,
    cx: &mut gpui::VisualTestContext,
) -> Option<String> {
    pane.update(cx, |pane, _| {
        pane.terminal_mut().frame().above.as_ref().map(Row::text)
    })
}

#[gpui::test]
fn a_trackpad_scroll_moves_the_view_by_pixels_not_lines(cx: &mut gpui::TestAppContext) {
    let (pane, cx, _written) = history_pane(cx);

    trackpad(cx, 0.25);
    assert_eq!(view_position(&pane, cx), (0, 0.25));
    assert_eq!(above_text(&pane, cx).as_deref(), Some("line 20"));

    trackpad(cx, 1.0);
    assert_eq!(view_position(&pane, cx), (1, 0.25));
    assert_eq!(above_text(&pane, cx).as_deref(), Some("line 19"));

    trackpad(cx, -0.5);
    assert_eq!(view_position(&pane, cx), (0, 0.75));
}

#[gpui::test]
fn a_scroll_that_ends_settles_on_a_whole_line(cx: &mut gpui::TestAppContext) {
    let (pane, cx, _written) = history_pane(cx);
    let nothing = gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.0), gpui::px(0.0)));

    // The fingers lift and momentum carries on: the view does not snap in between.
    trackpad(cx, 0.75);
    wheel(cx, nothing, gpui::TouchPhase::Ended);
    assert_eq!(view_position(&pane, cx), (0, 0.75));
    trackpad(cx, 0.5);
    assert_eq!(view_position(&pane, cx), (1, 0.25));

    pause(cx);
    assert_eq!(view_position(&pane, cx), (1, 0.0));
    assert_eq!(above_text(&pane, cx), None);

    // No `Ended` at all: quiet is enough, and more than half a line rounds up.
    trackpad(cx, 0.75);
    pause(cx);
    assert_eq!(view_position(&pane, cx), (2, 0.0));
}

#[gpui::test]
fn a_mouse_wheel_still_scrolls_by_lines(cx: &mut gpui::TestAppContext) {
    let (pane, cx, _written) = history_pane(cx);
    let lines = |y| gpui::ScrollDelta::Lines(gpui::point(0.0, y));

    wheel(cx, lines(3.0), gpui::TouchPhase::Moved);
    assert_eq!(view_position(&pane, cx), (3, 0.0));

    trackpad(cx, 0.25);
    wheel(cx, lines(-1.0), gpui::TouchPhase::Moved);
    assert_eq!(view_position(&pane, cx), (2, 0.0));
}

#[gpui::test]
fn smooth_scroll_stops_at_the_top_of_history_and_at_the_live_bottom(cx: &mut gpui::TestAppContext) {
    let (pane, cx, _written) = history_pane(cx);

    trackpad(cx, 100.5);
    assert_eq!(view_position(&pane, cx), (21, 0.0));
    assert_eq!(above_text(&pane, cx), None);
    trackpad(cx, 0.25);
    assert_eq!(view_position(&pane, cx), (21, 0.0));
    // Nothing of the overshoot is left to unwind.
    trackpad(cx, -0.25);
    assert_eq!(view_position(&pane, cx), (20, 0.75));

    trackpad(cx, -100.5);
    assert_eq!(view_position(&pane, cx), (0, 0.0));
    trackpad(cx, -0.25);
    assert_eq!(view_position(&pane, cx), (0, 0.0));
    trackpad(cx, 0.25);
    assert_eq!(view_position(&pane, cx), (0, 0.25));
}

#[gpui::test]
fn a_program_with_the_mouse_still_gets_one_report_per_line(cx: &mut gpui::TestAppContext) {
    let (pane, cx, written) = scrollable_pane(cx);

    for _ in 0..3 {
        trackpad(cx, 0.25);
    }
    assert!(replies(&written).is_empty());
    assert_eq!(view_position(&pane, cx), (0, 0.0));
    trackpad(cx, 0.25);
    assert_eq!(replies(&written), ["\x1b[<64;3;3M"]);
    trackpad(cx, -2.0);
    assert_eq!(replies(&written), ["\x1b[<65;3;3M", "\x1b[<65;3;3M"]);
    assert_eq!(view_position(&pane, cx), (0, 0.0));
}

#[gpui::test]
fn selection_after_a_smooth_scroll_lands_on_the_right_cells(cx: &mut gpui::TestAppContext) {
    let (pane, cx, _written) = history_pane(cx);
    let (width, _) = cx.update(|window, _| cell_size(window));
    let height = pb_theme::TERMINAL.line_height;
    // The middle of "line N"'s first four cells, `rows` line heights below the top.
    let drag_word = |cx: &mut gpui::VisualTestContext, rows: f32| {
        let at =
            |column: f32| gpui::point(gpui::px(column * f32::from(width)), gpui::px(rows * height));
        let left = gpui::MouseButton::Left;
        let plain = gpui::Modifiers::default();
        cx.simulate_mouse_down(at(0.25), left, plain);
        cx.simulate_mouse_move(at(6.75), left, plain);
        cx.simulate_mouse_up(at(6.75), left, plain);
    };
    let selected = |cx: &mut gpui::VisualTestContext| {
        pane.update(cx, |pane, _| pane.terminal_mut().selection_text())
    };

    // Mid-gesture, one and a half lines back: screen row 0 ("line 20") is drawn half a
    // line lower, under the lower half of "line 19".
    trackpad(cx, 1.5);
    drag_word(cx, 1.25);
    assert_eq!(selected(cx).as_deref(), Some("line 20"));
    drag_word(cx, 0.25);
    assert_eq!(selected(cx).as_deref(), Some("line 19"));

    // Settled, the rows line up with the cells again: two lines back.
    pause(cx);
    drag_word(cx, 0.5);
    assert_eq!(selected(cx).as_deref(), Some("line 19"));
}

#[gpui::test]
fn typing_during_a_smooth_scroll_returns_to_the_live_screen(cx: &mut gpui::TestAppContext) {
    let (pane, cx, _written) = history_pane(cx);

    trackpad(cx, 0.25);
    pane.update(cx, |pane, _| pane.terminal_mut().commit_text("a"));

    assert_eq!(view_position(&pane, cx), (0, 0.0));
}

#[gpui::test]
fn moving_by_a_part_of_a_line_rebuilds_no_rows(cx: &mut gpui::TestAppContext) {
    let (pane, cx, _written) = history_pane(cx);
    trackpad(cx, 3.25);

    trackpad(cx, 0.25);

    pane.update(cx, |pane, _| {
        let terminal = pane.terminal_mut();
        let _ = terminal.frame();
        assert_eq!(terminal.rebuilt_rows(), [0; 0]);
    });
}

#[gpui::test]
fn output_while_scrolled_back_redraws_the_history_in_view(cx: &mut gpui::TestAppContext) {
    let (pane, cx, _written) = history_pane(cx);
    trackpad(cx, 3.25);

    pane.update(cx, |pane, _| show(pane.terminal_mut(), "new\r\n"));

    // libghostty keeps the view on the same lines.
    assert_eq!(view_position(&pane, cx), (4, 0.25));
    assert_eq!(above_text(&pane, cx).as_deref(), Some("line 17"));
    let top = pane.update(cx, |pane, _| pane.terminal_mut().frame().rows[0].text());
    assert_eq!(top, "line 18");
}

#[gpui::test]
fn the_alternate_screen_leaves_no_part_of_a_line_behind(cx: &mut gpui::TestAppContext) {
    let (pane, cx, _written) = history_pane(cx);
    trackpad(cx, 0.25);

    // In and out before the view settles.
    pane.update(cx, |pane, _| {
        show(pane.terminal_mut(), "\x1b[?1049h");
        show(pane.terminal_mut(), "\x1b[?1049l");
    });

    assert_eq!(view_position(&pane, cx), (0, 0.0));
}

#[gpui::test]
fn the_input_method_opens_where_composed_text_is_drawn(cx: &mut gpui::TestAppContext) {
    use gpui::EntityInputHandler as _;

    let (pane, cx, _written) = history_pane(cx);
    let height = pb_theme::TERMINAL.line_height;
    // How many line heights below the top the input method is told the text is.
    let told = |cx: &mut gpui::VisualTestContext| {
        let bounds = pane.update_in(cx, |pane, window, cx| {
            pane.replace_and_mark_text_in_range(None, "に", None, window, cx);
            pane.bounds_for_range(0..1, gpui::Bounds::default(), window, cx)
        });
        f32::from(bounds.expect("the text has a place").origin.y) / height
    };
    trackpad(cx, 0.25);

    // The last row is drawn in its place, so the text is not cut off.
    assert_eq!(told(cx), 9.0);

    // Any other row is drawn lower, with the rest of the screen.
    pane.update(cx, |pane, _| show(pane.terminal_mut(), "\x1b[5;1H"));
    assert_eq!(told(cx), 4.25);
}

#[test]
fn the_title_is_the_one_the_program_sets() {
    let (mut terminal, _) = screen(&dark());
    assert_eq!(terminal.title(), None);

    show(&mut terminal, "\x1b]0;vim notes\x07");
    assert_eq!(terminal.title(), Some("vim notes"));

    show(&mut terminal, "\x1b]2;\x07");
    assert_eq!(terminal.title(), None);
}

// --- libghostty-vt (#504) ---

/// The whole suite above runs on the engine the manifest names.
#[test]
fn the_terminal_tests_pass_on_ghostty() {
    let manifest = include_str!("../Cargo.toml");

    assert!(manifest.contains("libghostty-vt"));
    assert!(!manifest.contains("alacritty_terminal.workspace"));
}

/// Claude Code asks for the protocol, then pushes "disambiguate escape codes".
#[test]
fn claude_codes_kitty_keys_are_encoded() {
    let keys = [
        (key(KeyCode::Enter).shift(), "\x1b[13;2u"),
        (key(KeyCode::Enter), "\r"),
        (key(KeyCode::Escape), "\x1b[27u"),
        (ch('c').ctrl(), "\x1b[99;5u"),
        (ch('o').ctrl(), "\x1b[111;5u"),
        (key(KeyCode::Tab).shift(), "\x1b[9;2u"),
        (key(KeyCode::Backspace), "\x7f"),
        (key(KeyCode::Up), "\x1b[A"),
        (ch('a'), "a"),
        (ch('?').shift(), "?"),
    ];

    for (key, expected) in keys {
        assert_eq!(sent("\x1b[?u\x1b[>1u", &key), text(expected), "{key:?}");
    }
}

#[test]
fn a_query_from_the_program_is_answered() {
    let (mut terminal, out) = screen(&dark());

    show(&mut terminal, "ab\x1b[c\x1b[>c\x1b[5n\x1b[6n");

    assert_eq!(
        replies(&out),
        ["\x1b[?6c", "\x1b[>0;2600;1c", "\x1b[0n", "\x1b[1;3R"]
    );
}

#[test]
fn selection_copies_the_same_text() {
    let (mut terminal, _) = screen(&dark());
    let wrapped = "w".repeat(45);
    show(
        &mut terminal,
        &format!("one   \r\n\r\n  漢字 é\r\n{wrapped}\r\n(src/a.rs) end"),
    );

    terminal.select_start(at(0, 0), SelectionKind::Simple);
    terminal.select_to(at(4, 39));
    assert_eq!(
        terminal.selection_text(),
        Some(format!("one\n\n  漢字 é\n{wrapped}"))
    );

    terminal.select_start(at(5, 3), SelectionKind::Word);
    assert_eq!(terminal.selection_text().as_deref(), Some("src/a.rs"));

    terminal.select_start(at(4, 1), SelectionKind::Line);
    assert_eq!(terminal.selection_text(), Some(format!("{wrapped}\n")));
}

/// Keys Ghostty would send as `CSI 27 ; …` or a control byte of its own.
#[test]
fn a_legacy_key_ghostty_encodes_differently_stays_xterm() {
    let rows = [
        (key(KeyCode::Backspace).ctrl(), "\x7f"),
        (key(KeyCode::Escape).shift(), "\x1b"),
        (key(KeyCode::Tab).ctrl(), "\t"),
        (key(KeyCode::F(3)).shift(), "\x1b[1;2R"),
    ];

    for (key, expected) in rows {
        assert_eq!(sent("", &key), text(expected), "{key:?}");
    }
}

#[test]
fn what_came_before_an_open_synchronized_update_is_drawn() {
    let (mut terminal, _) = screen(&dark());

    show(&mut terminal, "before\x1b[?2026h\x1b[2J\x1b[Hafter");
    let held = terminal.frame().rows[0].text();
    show(&mut terminal, "\x1b[?2026l");
    let released = terminal.frame().rows[0].text();

    assert_eq!((held.as_str(), released.as_str()), ("before", "after"));
}

#[test]
fn history_is_kept_up_to_its_limit() {
    let (mut terminal, _) = screen(&dark());

    show(&mut terminal, &numbered(30_000));

    let history = terminal.frame().scrollbar.map_or(0, |s| s.history);
    assert_eq!(history, 10_000);

    // New output does not carry a view at the top past it.
    terminal.scroll(20_000);
    show(&mut terminal, &"\r\nmore".repeat(500));
    assert_eq!(terminal.frame().scrollbar.map(|s| s.offset), Some(10_000));
}

/// Nothing here draws an image, so a program that asks must fall back to text.
#[test]
fn a_program_is_not_told_that_images_work() {
    let query = "\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";
    for before in ["", "\x1b[?1049h", "\x1bc", "\x1b[?1049h\x1bc"] {
        let (mut terminal, out) = screen(&dark());

        show(&mut terminal, &format!("{before}{query}"));

        assert_eq!(replies(&out), [""; 0], "{before:?}");
    }
}

/// A program that matches on "ghostty" would count on features that are not here.
#[test]
fn a_program_that_asks_for_the_terminals_name_gets_patchbay() {
    let (mut terminal, out) = screen(&dark());

    show(&mut terminal, "\x1b[>q");

    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(replies(&out), [format!("\x1bP>|Patchbay {version}\x1b\\")]);
}

#[test]
fn double_click_stops_at_angle_brackets() {
    let (mut terminal, _) = screen(&dark());
    show(&mut terminal, "<src/a.rs> Vec<String>");

    terminal.select_start(at(0, 3), SelectionKind::Word);
    assert_eq!(terminal.selection_text().as_deref(), Some("src/a.rs"));

    terminal.select_start(at(0, 17), SelectionKind::Word);
    assert_eq!(terminal.selection_text().as_deref(), Some("String"));
}

/// Turning one mouse mode off stops the reports even when an older one was never turned
/// off, so clicks and the wheel are the person's again.
#[test]
fn the_mouse_is_the_persons_again_once_reports_stop() {
    use MouseAction::Press;
    use MouseButton::{Left, WheelUp};

    for setup in [
        "\x1b[?1002h\x1b[?1003h\x1b[?1003l",
        "\x1b[?1003h\x1b[?1000h\x1b[?1000l",
        "\x1b[?1000h\x1bc",
    ] {
        for button in [Left, WheelUp] {
            let sent = mouse_sent(setup, click(button, Press, 4, 2));
            assert_eq!(sent, (false, None), "{setup:?} {button:?}");
        }
    }
}

/// 2,046 bytes is the longest address libghostty's parser takes.
#[test]
fn the_longest_osc8_address_ghostty_reads_is_kept_whole() {
    let (mut terminal, _) = screen(&dark());
    let start = "https://example.com/";
    let uri = format!("{start}{}", "a".repeat(2046 - start.len()));
    show(&mut terminal, &format!("\x1b]8;;{uri}\x1b\\here"));

    let link = terminal.link_at(at(0, 1)).map(|link| link.uri);

    // Not `assert_eq!`: a failure would print the address twice.
    assert!(link == Some(uri), "the whole address");
}

/// A line break at the end would run the command when it is pasted into a shell.
#[test]
fn a_drag_that_ends_on_a_blank_line_copies_no_line_break_after_the_text() {
    let (mut terminal, _) = screen(&dark());
    // Lines a program blanked with spaces, as a full-screen one does.
    show(&mut terminal, "one\r\ntwo\r\n     \r\n     ");

    for kind in [SelectionKind::Simple, SelectionKind::Word] {
        for last in [2, 3, 4] {
            terminal.select_start(at(0, 0), kind);
            terminal.select_to(at(last, 5));
            assert_eq!(
                terminal.selection_text().as_deref(),
                Some("one\ntwo"),
                "{kind:?} to row {last}"
            );
        }
    }
}

#[test]
fn a_program_that_asks_hears_whether_the_theme_is_dark() {
    for (palette, answer) in [
        (Palette::dark(), "\x1b[?997;1n"),
        (Palette::light(), "\x1b[?997;2n"),
    ] {
        let (mut terminal, out) = screen(&palette);

        show(&mut terminal, "\x1b[?996n");

        assert_eq!(replies(&out), [answer]);
    }
}

#[test]
fn a_theme_change_reaches_the_program_that_asked_for_it() {
    let (mut terminal, out) = screen(&dark());

    terminal.set_palette(&Palette::light());
    assert_eq!(replies(&out), [""; 0], "it did not ask");

    show(&mut terminal, "\x1b[?2031h");
    terminal.set_palette(&Palette::dark());
    assert_eq!(replies(&out), ["\x1b[?997;1n"]);
    terminal.set_palette(&Palette::light());
    assert_eq!(replies(&out), ["\x1b[?997;2n"]);
    show(&mut terminal, "\x1b[?996n");
    assert_eq!(replies(&out), ["\x1b[?997;2n"], "a later query agrees");

    show(&mut terminal, "\x1b[?2031l");
    terminal.set_palette(&Palette::dark());
    assert_eq!(replies(&out), [""; 0], "it stopped asking");
}
