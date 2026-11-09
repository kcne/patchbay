//! The component gallery: every ported component, side by side in both themes,
//! for comparison with the design previews (D30).

use gpui::{
    AnyElement, App, AppContext as _, Context, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, Window, div, px,
};
use pb_proto::{PatchId, PatchStatus, PatchSummary, PatchView, RunState, StepId, Stuck};
use pb_theme::{Appearance, SPACE_2, SPACE_4, SPACE_6, Theme};

use crate::components::{GroupHead, Key, Led, PatchRow, TitleBar, Tone};
use crate::graph::page_graph;
use crate::page::{PatchHeader, WorkflowGraph};
use crate::rail::{AskRail, Form};
use crate::skin::typeset;
use crate::store::{Counts, GroupKind, Heard, Link, Refusal, Store};

/// The components the gallery shows, by name; one entry each, in each theme.
pub const ENTRIES: [&str; 9] = [
    "Led",
    "Key",
    "GroupHead",
    "PatchRow",
    "TitleBar",
    "PatchHeader",
    "WorkflowGraph",
    "Terminal",
    "AskRail",
];

/// The gallery view: one column per theme.
#[derive(Debug, Default)]
pub struct Gallery;

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .id("gallery")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_row()
            .items_start()
            .child(column(Appearance::Dark, window, cx))
            .child(column(Appearance::Light, window, cx))
    }
}

/// One theme's column: every entry, painted with that theme's tokens.
fn column(appearance: Appearance, window: &mut Window, cx: &mut App) -> impl IntoElement {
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
                .child(if entry == "AskRail" {
                    ask_rail_specimens(&theme, appearance, window, cx)
                } else {
                    specimen(entry, &theme, appearance, window)
                }),
        );
    }
    column
}

/// A hard-case program output (colours, wide glyphs, blocks, underlines)
/// replayed through the terminal, in the theme's palette, with a selection and a
/// hovered link.
fn terminal_specimen(appearance: Appearance, window: &Window) -> AnyElement {
    let (cell_width, cell_height) = pb_term::cell_size(window);
    let frame = terminal_specimen_frame(appearance, cell_width, cell_height);
    div()
        .w_full()
        .h(px(f32::from(TERMINAL_ROWS) * pb_theme::TERMINAL.line_height))
        .bg(frame.background.to_hsla())
        .child(pb_term::TerminalView::new(&frame))
        .into_any_element()
}

/// The rows of the terminal specimen.
const TERMINAL_ROWS: u16 = 18;

/// What the terminal specimen paints, with cells of `cell_width` × `cell_height`.
fn terminal_specimen_frame(
    appearance: Appearance,
    cell_width: u16,
    cell_height: u16,
) -> pb_term::Frame {
    let palette = match appearance {
        Appearance::Dark => pb_theme::Terminal::dark(),
        _ => pb_theme::Terminal::light(),
    };
    let (output, _replies) = pb_term::output();
    let size = pb_term::GridSize {
        columns: 72,
        rows: TERMINAL_ROWS,
        cell_width,
        cell_height,
    };
    let mut terminal = pb_term::Terminal::new(size, &palette, output);
    terminal.feed(include_bytes!("../../pb-term/tests/fixtures/fidelity.vt"));
    // The last row holds a link; the person has selected part of the second row and is
    // holding ⌘ over the link.
    terminal.feed(b"\x1b[18;1H\x1b[2Kpull request https://github.com/kcne/patchbay/pull/356");
    terminal.tick(std::time::Instant::now());
    let point = |row, column| pb_term::Point { row, column };
    terminal.select_start(point(1, 2), pb_term::SelectionKind::Simple);
    terminal.select_to(point(1, 20));
    terminal.set_link_hover(Some(point(17, 25)));
    terminal.frame().clone()
}

/// The right rail's states: each ask kind, a `next` ask's close confirm, Home
/// over a queue, an empty patch, and the answered-elsewhere notice.
fn ask_rail_specimens(
    theme: &Theme,
    appearance: Appearance,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let ask = |n: u8, kind: &str, extra: serde_json::Value| {
        let mut ask = serde_json::json!({
            "id": format!("00000000-0000-0000-0000-0000000001{n:02x}"),
            "patch": format!("00000000-0000-0000-0000-0000000000{:02x}", n % 3 + 1),
            "kind": kind, "why": null, "run": null, "text": null, "steps": [],
        });
        if let (Some(base), Some(extra)) = (ask.as_object_mut(), extra.as_object()) {
            base.extend(extra.clone());
        }
        serde_json::from_value::<pb_proto::AskView>(ask)
    };
    let cards: Vec<(&str, Vec<serde_json::Value>, Option<u128>, &str)> = vec![
        (
            "permission",
            vec![
                serde_json::json!({"kind": "permission", "text": "Bash: cargo test -p pb-core --no-fail-fast"}),
            ],
            None,
            "",
        ),
        (
            "question",
            vec![
                serde_json::json!({"kind": "question", "text": "Which database should the store use?", "choices": ["SQLite", "Postgres"]}),
            ],
            None,
            "",
        ),
        (
            "review",
            vec![
                serde_json::json!({"kind": "review", "text": "The inspect step is done; review its diff."}),
            ],
            None,
            "",
        ),
        (
            "next",
            vec![
                serde_json::json!({"kind": "next", "why": "failed(workdir)", "text": "The workdir is gone.", "steps": ["build", "qa"]}),
            ],
            None,
            "",
        ),
        (
            "close",
            vec![
                serde_json::json!({"kind": "next", "why": "reopened", "text": "Close this patch?"}),
            ],
            None,
            "close",
        ),
        (
            "home",
            vec![
                serde_json::json!({"kind": "permission", "text": "Write: src/lib.rs"}),
                serde_json::json!({"kind": "question", "text": "Rename the crate?", "choices": ["yes", "no"]}),
                serde_json::json!({"kind": "review", "text": "Review the diff."}),
            ],
            None,
            "",
        ),
        (
            "empty",
            vec![
                serde_json::json!({"kind": "permission", "text": "Bash: cargo build"}),
                serde_json::json!({"kind": "review", "text": "Review the diff."}),
            ],
            Some(1),
            "",
        ),
        (
            "notice",
            vec![serde_json::json!({"kind": "permission", "text": "Bash: rm -rf target"})],
            None,
            "gone",
        ),
        (
            "lost",
            vec![
                serde_json::json!({"kind": "next", "why": "reopened", "text": "Close this patch?"}),
            ],
            None,
            "lost",
        ),
        (
            "rerun",
            vec![
                serde_json::json!({"kind": "next", "why": "failed(workdir)", "text": "The workdir is gone.", "steps": ["build", "qa"]}),
            ],
            None,
            "rerun",
        ),
    ];
    let mut stack = div().flex().flex_col().gap(px(SPACE_4));
    for (at, (name, extras, filter, state)) in cards.into_iter().enumerate() {
        let asks: Vec<pb_proto::AskView> = extras
            .into_iter()
            .enumerate()
            .filter_map(|(n, extra)| {
                let kind = extra["kind"].as_str().unwrap_or("next").to_string();
                ask(u8::try_from(at * 4 + n + 1).unwrap_or(1), &kind, extra).ok()
            })
            .collect();
        let key = format!("ask-rail-{}-{name}", theme_name(appearance));
        let rail = window.use_keyed_state(key, cx, |_, cx| {
            let patches = (1..=3)
                .map(|n| sample(n, &format!("patch-{n}"), PatchStatus::NeedsYou))
                .collect();
            let store = cx.new(|_| Store::default());
            store.update(cx, |store, _| {
                store.hear(Heard::Patches(patches));
                store.hear(Heard::Asks(asks.clone()));
                store.pick = filter.map(|n| sample(n, "", PatchStatus::NeedsYou).id);
            });
            let mut rail = AskRail::new(store.clone(), cx);
            rail.theme = Some(theme.clone());
            match state {
                "rerun" => rail.form = Form::ConfirmRerun,
                "close" => {
                    rail.form =
                        Form::ConfirmClose(pb_proto::Resolution::Dropped, pb_proto::Cleanup::Delete)
                }
                "gone" => {
                    store.update(cx, |store, _| store.hear(Heard::Asks(Vec::new())));
                    rail.sync_now(cx);
                }
                "lost" => {
                    if let Some(first) = asks.first() {
                        let refused = Heard::Answered {
                            ask: first.id,
                            result: Err(Refusal {
                                why: "Deleting the workdir would lose:\nuncommitted changes: \
                                      src/lib.rs\n2 commits no other branch has (tip 4f2c9e1)"
                                    .into(),
                                unfinished: true,
                            }),
                        };
                        store.update(cx, |store, _| store.hear(refused));
                    }
                    rail.sync_now(cx);
                    rail.form =
                        Form::DeleteAnyway(pb_proto::Resolution::Dropped, pb_proto::Cleanup::Delete)
                }
                _ => {}
            }
            rail
        });
        let selector = format!("gallery-{}-AskRail-{name}", theme_name(appearance));
        stack = stack.child(
            div()
                .debug_selector(move || selector)
                .w(px(pb_theme::SIZE_ASK_RAIL))
                .h(px(pb_theme::SIZE_ASK_CARD))
                .bg(theme.bg_panel)
                .child(rail),
        );
    }
    stack.into_any_element()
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
        "PatchHeader" => div()
            .flex()
            .flex_col()
            .child(
                PatchHeader::new(&sample(3, "the-patch-page", PatchStatus::Running), 0)
                    .theme(theme.clone()),
            )
            .child(
                PatchHeader::new(&sample(1, "ask-queue", PatchStatus::NeedsYou), 0)
                    .theme(theme.clone()),
            )
            .into_any_element(),
        "WorkflowGraph" => div()
            .flex()
            .flex_col()
            .gap(px(SPACE_2))
            .child(match sample_view() {
                Ok(view) => WorkflowGraph::new(page_graph(&view))
                    .picked(StepId::new("resolve").ok())
                    .theme(theme.clone())
                    .into_any_element(),
                // A broken sample shows plainly, never as another graph.
                Err(error) => div()
                    .text_color(theme.failed)
                    .child(format!("the sample workflow does not parse: {error}"))
                    .into_any_element(),
            })
            .child(WorkflowGraph::new(page_graph(&session_view())).theme(theme.clone()))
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

/// `ship.toml` held at a cap: the loop through inspect taken three times,
/// so inspect's cap ask is open (needs you) and resolve, at its cap too,
/// waits on nothing (plain).
fn sample_view() -> Result<PatchView, serde_json::Error> {
    let run = |key: &str, state: &str, outcome: Option<&str>, used: u32| {
        serde_json::json!({
            "key": key, "state": state, "outcome": outcome, "runs_used": used,
            "terminal": null, "handoff": false
        })
    };
    let step = |id: &str, runs: Vec<serde_json::Value>| serde_json::json!({"id": id, "kind": "agent", "max_runs": 3, "runs": runs});
    let edge = |id: u32, from: &str, to: &str, on: Option<&str>| serde_json::json!({"id": id, "from": from, "to": to, "on": on});
    let taken =
        |id: u32, from: &str, to: &str| serde_json::json!({"id": id, "from": from, "to": to});
    let view = serde_json::json!({
        "summary": sample(3, "the-patch-page", PatchStatus::Running),
        "steps": [
            step("prep", vec![run("p1/prep#1", "done", Some("success"), 1)]),
            step("build", vec![run("p1/build#1", "done", Some("success"), 1)]),
            step("inspect", vec![
                run("p1/inspect#1", "done", Some("success"), 1),
                run("p1/inspect#2", "done", Some("success"), 2),
                run("p1/inspect#3", "done", Some("success"), 3),
            ]),
            step("resolve", vec![
                run("p1/resolve#1", "done", Some("inspect"), 1),
                run("p1/resolve#2", "done", Some("inspect"), 2),
                run("p1/resolve#3", "done", Some("inspect"), 3),
            ]),
            step("pr", vec![]),
            step("blocked", vec![]),
        ],
        "edges_taken": [
            taken(0, "prep", "build"), taken(1, "build", "inspect"),
            taken(2, "inspect", "resolve"), taken(4, "resolve", "inspect"),
            taken(2, "inspect", "resolve"), taken(4, "resolve", "inspect"),
            taken(2, "inspect", "resolve"), taken(4, "resolve", "inspect"),
        ],
        "graph": {"edges": [
            edge(0, "prep", "build", None), edge(1, "build", "inspect", None),
            edge(2, "inspect", "resolve", None), edge(3, "resolve", "pr", Some("done")),
            edge(4, "resolve", "inspect", Some("inspect")),
            edge(5, "resolve", "blocked", Some("blocked")),
        ]},
        "asks": [{
            "id": "00000000-0000-0000-0000-0000000000a1",
            "patch": "00000000-0000-0000-0000-000000000003",
            "kind": "next", "why": "cap", "run": "p1/inspect#3",
            "text": "`inspect` has had all 3 of its runs", "steps": []
        }]
    });
    serde_json::from_value(view)
}

/// A session phase: no graph, so the panel says so in one line.
fn session_view() -> PatchView {
    PatchView {
        summary: sample(3, "the-patch-page", PatchStatus::Running),
        steps: Vec::new(),
        edges_taken: Vec::new(),
        graph: None,
        asks: Vec::new(),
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

    #[test]
    fn the_sample_workflow_parses() {
        let view = sample_view().expect("the sample is a patch view");

        assert!(view.graph.is_some());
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

    #[gpui::test]
    fn the_ask_rail_shows_each_kind_home_empty_and_the_notice_in_both_themes(
        cx: &mut TestAppContext,
    ) {
        let cx = open(cx);
        for theme in ["Dark", "Light"] {
            for state in [
                "permission",
                "question",
                "review",
                "next",
                "rerun",
                "close",
                "home",
                "empty",
                "notice",
                "lost",
            ] {
                assert!(
                    cx.debug_bounds(selector(format!("gallery-{theme}-AskRail-{state}")))
                        .is_some(),
                    "no {state} card in the {theme} column"
                );
            }
        }
        assert!(
            cx.debug_bounds("ask-empty-home").is_some(),
            "the empty state points at the asks of other patches"
        );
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

    #[test]
    fn the_terminal_specimen_shows_a_selection_and_a_hovered_link() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let frame = terminal_specimen_frame(appearance, 8, 16);

            assert!(
                frame.rows[1].cells.iter().any(|cell| cell.selected),
                "{appearance:?}: no selected cell on row 1"
            );
            assert!(
                frame.rows[17].cells.iter().any(|cell| cell.link),
                "{appearance:?}: no hovered link on row 17"
            );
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
