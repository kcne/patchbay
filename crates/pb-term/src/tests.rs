use std::time::{Duration, Instant};

use pb_theme::Terminal as Palette;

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
