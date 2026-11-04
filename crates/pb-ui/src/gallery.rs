//! The component gallery: every ported component, side by side in both themes,
//! for comparison with the design previews (D30).

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use pb_proto::{PatchId, PatchStatus, PatchSummary, RunState, Stuck};
use pb_theme::{Appearance, SPACE_2, SPACE_4, SPACE_6, Theme};

use crate::components::{GroupHead, Key, Led, PatchRow, TitleBar, Tone};
use crate::skin::typeset;
use crate::store::{Counts, GroupKind, Link};

/// The components the gallery shows, by name; one entry each, in each theme.
pub const ENTRIES: [&str; 6] = [
    "Led",
    "Key",
    "GroupHead",
    "PatchRow",
    "TitleBar",
    "Terminal",
];

/// The gallery view: one column per theme.
#[derive(Debug, Default)]
pub struct Gallery;

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .id("gallery")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_row()
            .items_start()
            .child(column(Appearance::Dark, window))
            .child(column(Appearance::Light, window))
    }
}

/// One theme's column: every entry, painted with that theme's tokens.
fn column(appearance: Appearance, window: &Window) -> impl IntoElement {
    let theme = Theme::for_appearance(appearance);
    let name = theme_name(appearance);
    let mut column = div()
        .debug_selector(move || format!("gallery-{name}"))
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(SPACE_6))
        .p(px(SPACE_6))
        .bg(theme.bg_ground)
        .child(
            typeset(div(), pb_theme::HEADING)
                .text_color(theme.text_1)
                .child(name),
        );
    for entry in ENTRIES {
        column = column.child(
            div()
                .debug_selector(move || format!("gallery-{name}-{entry}"))
                .flex()
                .flex_col()
                .gap(px(SPACE_2))
                .child(
                    typeset(div(), pb_theme::EYEBROW)
                        .text_color(theme.text_3)
                        .child(entry),
                )
                .child(specimen(entry, &theme, appearance, window)),
        );
    }
    column
}

/// A hard-case program output (colours, wide glyphs, blocks, underlines)
/// replayed through the terminal, in the theme's palette.
fn terminal_specimen(appearance: Appearance, window: &Window) -> AnyElement {
    const COLUMNS: u16 = 72;
    const ROWS: u16 = 18;
    let palette = match appearance {
        Appearance::Dark => pb_theme::Terminal::dark(),
        _ => pb_theme::Terminal::light(),
    };
    let (cell_width, cell_height) = pb_term::cell_size(window);
    let (output, _replies) = pb_term::output();
    let size = pb_term::GridSize {
        columns: COLUMNS,
        rows: ROWS,
        cell_width,
        cell_height,
    };
    let mut terminal = pb_term::Terminal::new(size, &palette, output);
    terminal.feed(include_bytes!("../../pb-term/tests/fixtures/fidelity.vt"));
    terminal.tick(std::time::Instant::now());
    let frame = terminal.frame().clone();
    div()
        .w_full()
        .h(px(f32::from(ROWS) * pb_theme::TERMINAL.line_height))
        .bg(frame.background.to_hsla())
        .child(pb_term::TerminalView::new(&frame))
        .into_any_element()
}

fn theme_name(appearance: Appearance) -> &'static str {
    match appearance {
        Appearance::Light => "Light",
        _ => "Dark",
    }
}

/// The states of one component worth comparing with its design preview.
fn specimen(entry: &str, theme: &Theme, appearance: Appearance, window: &Window) -> AnyElement {
    let row = || div().flex().flex_row().items_center().gap(px(SPACE_4));
    match entry {
        "Led" => row()
            .children(
                [Tone::NeedsYou, Tone::Running, Tone::Quiet, Tone::Failed]
                    .map(|tone| Led::new(tone).theme(theme.clone())),
            )
            .into_any_element(),
        "Key" => row()
            .child(
                Key::new("↵")
                    .hint("answer")
                    .filled(true)
                    .theme(theme.clone()),
            )
            .child(Key::new("↑↓").hint("pick").theme(theme.clone()))
            .child(Key::new("esc").theme(theme.clone()))
            .into_any_element(),
        "GroupHead" => div()
            .flex()
            .flex_col()
            .bg(theme.bg_panel)
            .children(
                [
                    (GroupKind::NeedsYou, 2),
                    (GroupKind::Stuck, 1),
                    (GroupKind::Running, 3),
                    (GroupKind::Finished, 1),
                ]
                .map(|(kind, count)| GroupHead::new(kind, count).theme(theme.clone())),
            )
            .into_any_element(),
        "PatchRow" => div()
            .flex()
            .flex_col()
            .bg(theme.bg_panel)
            .child(
                PatchRow::new(
                    &sample(1, "ask-queue", PatchStatus::NeedsYou),
                    GroupKind::NeedsYou,
                )
                .theme(theme.clone()),
            )
            .child(stuck_row(theme))
            .child(
                PatchRow::new(
                    &sample(3, "title-bar", PatchStatus::Running),
                    GroupKind::Running,
                )
                .picked(true)
                .theme(theme.clone()),
            )
            .child(
                PatchRow::new(
                    &sample(4, "reconnect", PatchStatus::Finished),
                    GroupKind::Finished,
                )
                .theme(theme.clone()),
            )
            .into_any_element(),
        "Terminal" => terminal_specimen(appearance, window),
        _ => div()
            .flex()
            .flex_col()
            .gap(px(SPACE_2))
            .child(TitleBar::new(counts(0, 0), None, Link::default()).theme(theme.clone()))
            .child(
                TitleBar::new(counts(2, 3), Some("patchbay".into()), Link::Connected)
                    .theme(theme.clone()),
            )
            .child(
                TitleBar::new(
                    counts(2, 3),
                    Some("patchbay".into()),
                    Link::Reconnecting {
                        why: "the daemon closed the connection".into(),
                    },
                )
                .theme(theme.clone()),
            )
            .into_any_element(),
    }
}

fn stuck_row(theme: &Theme) -> PatchRow {
    let mut patch = sample(2, "restore-point", PatchStatus::Running);
    patch.stuck = Some(Stuck {
        error: "carry loop ended".into(),
    });
    PatchRow::new(&patch, GroupKind::Stuck).theme(theme.clone())
}

fn counts(needs_you: usize, running: usize) -> Counts {
    Counts { needs_you, running }
}

/// A made-up patch for the gallery, never one from the daemon.
fn sample(n: u128, name: &str, status: PatchStatus) -> PatchSummary {
    PatchSummary {
        id: PatchId::from_uuid(uuid::Uuid::from_u128(n)),
        name: name.into(),
        brief: String::new(),
        repo: "/work/patchbay".into(),
        workdir: format!("/work/patchbay/.worktrees/{name}"),
        branch: format!("pb/{name}"),
        step: None,
        run_state: Some(RunState::Live),
        open_asks: u32::from(status == PatchStatus::NeedsYou),
        status,
        status_since: "2026-11-02T10:00:00Z".parse().unwrap_or_default(),
        stuck: None,
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    /// gpui looks debug selectors up by `&'static str`.
    fn selector(name: String) -> &'static str {
        Box::leak(name.into_boxed_str())
    }

    fn open(cx: &mut TestAppContext) -> &mut VisualTestContext {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
        });
        let (_gallery, cx) = cx.add_window_view(|_, _| Gallery);
        cx.run_until_parked();
        cx
    }

    #[gpui::test]
    fn the_gallery_shows_every_component_in_both_themes(cx: &mut TestAppContext) {
        let cx = open(cx);
        for theme in ["Dark", "Light"] {
            assert!(
                cx.debug_bounds(selector(format!("gallery-{theme}")))
                    .is_some(),
                "no {theme} column"
            );
            for entry in ENTRIES {
                assert!(
                    cx.debug_bounds(selector(format!("gallery-{theme}-{entry}")))
                        .is_some(),
                    "no {entry} in the {theme} column"
                );
            }
        }
    }

    #[test]
    fn the_terminal_is_a_gallery_entry() {
        assert!(ENTRIES.contains(&"Terminal"));
    }

    #[gpui::test]
    fn the_terminal_specimen_shows_its_rows_in_both_themes(cx: &mut TestAppContext) {
        let cx = open(cx);
        for theme in ["Dark", "Light"] {
            let Some(bounds) = cx.debug_bounds(selector(format!("gallery-{theme}-Terminal")))
            else {
                panic!("no Terminal in the {theme} column");
            };
            // 18 rows of terminal text, each one terminal line high.
            let rows = f32::from(bounds.size.height) / pb_theme::TERMINAL.line_height;
            assert!(rows >= 18.0, "{theme}: only {rows} rows tall");
        }
    }

    #[gpui::test]
    fn the_dark_column_sits_left_of_the_light_one(cx: &mut TestAppContext) {
        let cx = open(cx);
        let dark = cx.debug_bounds("gallery-Dark");
        let light = cx.debug_bounds("gallery-Light");
        let (Some(dark), Some(light)) = (dark, light) else {
            panic!("a theme column is missing");
        };
        assert!(dark.right() <= light.left());
        assert_eq!(dark.top(), light.top());
    }
}
