//! A workflow's graph, drawn. The patch page shows none; #515 decides where
//! the progress goes.

use gpui::{
    AnyElement, App, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use pb_theme::{SIZE_GRAPH, SIZE_STEP_H, SIZE_STEP_W, SPACE_1, SPACE_2, SPACE_3, SPACE_4, Theme};

use crate::components::{Led, Tone};
use crate::graph::{EdgeMark, GAP_X, GraphLayout, PageGraph, Place, Port, StepMark};
use crate::skin::{tokens, typeset};

/// A length of time as the rail and the panes say it: `45s`, `3m`, `2h`, `4d`.
pub(crate) fn duration_text(seconds: i64) -> String {
    match seconds.max(0) {
        seconds @ 0..60 => format!("{seconds}s"),
        seconds @ 60..3600 => format!("{}m", seconds / 60),
        seconds @ 3600..86400 => format!("{}h", seconds / 3600),
        seconds => format!("{}d", seconds / 86400),
    }
}

/// A straight piece of an edge, in graph pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Segment {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
}

/// One pixel of line.
const LINE: f32 = 1.0;
/// How far apart the runs under the steps are, the first one this far below.
pub(crate) const LOOP_DROP: f32 = pb_theme::SPACE_4;
/// The height of an edge's words.
const WORDS_H: f32 = pb_theme::MONO_XS.line_height;

/// The pieces of an edge from `from` to `to`: elbows going forward, from its
/// outcome's port on the right side; a run under the steps going back, at
/// its own level under the lowest box.
pub(crate) fn route(layout: &GraphLayout, edge: &EdgeMark) -> Vec<Segment> {
    let (Some(from), Some(to)) = (layout.place(&edge.from), layout.place(&edge.to)) else {
        return Vec::new();
    };
    let seg = |x: f32, y: f32, w: f32, h: f32| Segment { x, y, w, h };
    if !edge.under {
        let (x1, y1) = (
            from.x + SIZE_STEP_W,
            from.y + edge.out.along_apart(SIZE_STEP_H, WORDS_H),
        );
        let (x2, y2) = (to.x, to.y + edge.into.along_apart(SIZE_STEP_H, WORDS_H));
        // It turns once its step's words are past, when the gap has room
        // for them and the turn; else halfway, as a `[layout]` may squeeze it.
        let room = layout.room(from.layer);
        let mid = if x2 - x1 >= room + GAP_X / 2.0 {
            x1 + room
        } else {
            x1 + (x2 - x1) / 2.0
        };
        return vec![
            seg(x1, y1, mid - x1, LINE),
            seg(mid, y1.min(y2), LINE, (y2 - y1).abs() + LINE),
            seg(mid, y2, x2 - mid, LINE),
        ];
    }
    under_route(layout, edge, from, to).0
}

/// Whether another box sits under `place`, in its column: a line straight
/// down out of it would run through that box.
fn has_box_under(layout: &GraphLayout, place: &Place) -> bool {
    layout.places.iter().any(|other| {
        other.step != place.step
            && other.y > place.y
            && other.x < place.x + SIZE_STEP_W
            && other.x + SIZE_STEP_W > place.x
    })
}

/// How many gutters fit beside a column, `SPACE_1` apart, inside half the
/// gap: the other half is where the forward elbows turn.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
const GUTTERS: usize = ((GAP_X / 2.0 - LINE) / SPACE_1) as usize;

/// How far out of its column the gutter `slot` runs. Past [`GUTTERS`] loops
/// at one column the slots wrap rather than reach the elbows or the next box.
#[allow(clippy::cast_precision_loss)]
fn gutter_offset(slot: usize) -> f32 {
    SPACE_1 * (slot % GUTTERS + 1) as f32
}

/// The x of the gutter `offset` beside `place`: on the right when `right`,
/// else on the left; the other side when a box below covers that one, so
/// the line down never runs through a box.
fn gutter_x(layout: &GraphLayout, place: &Place, offset: f32, right: bool) -> f32 {
    let (right_x, left_x) = (place.x + SIZE_STEP_W + offset, place.x - offset);
    let covered = |x: f32| {
        layout.places.iter().any(|other| {
            other.step != place.step
                && other.y > place.y
                && other.x - LINE <= x
                && x <= other.x + SIZE_STEP_W + LINE
        })
    };
    let (first, other) = if right {
        (right_x, left_x)
    } else {
        (left_x, right_x)
    };
    if covered(first) && !covered(other) {
        other
    } else {
        first
    }
}

/// An edge drawn under the steps: its pieces, the x where it reaches its run
/// from `from`, and the run's y.
fn under_route(
    layout: &GraphLayout,
    edge: &EdgeMark,
    from: &Place,
    to: &Place,
) -> (Vec<Segment>, f32, f32) {
    let seg = |x: f32, y: f32, w: f32, h: f32| Segment { x, y, w, h };
    let gutter = gutter_offset(edge.gutter);
    // It leaves the right half of its step's bottom, the shallowest level
    // outermost so the runs never cross; it comes back on the left half, so
    // a self-loop is a loop too. An end with a box under it goes down a
    // gutter beside its column instead, so it never runs through that box:
    // out on the right and back on the left, unless a box below covers that
    // side.
    let a = if has_box_under(layout, from) {
        Some(gutter_x(layout, from, gutter, true))
    } else {
        None
    };
    let b = if has_box_under(layout, to) {
        Some(gutter_x(layout, to, gutter, false))
    } else {
        None
    };
    // Both ends down one gutter would fold the loop onto itself: its way
    // back in takes the next gutter out, on the side its way out took, and
    // meets the box one step higher so its stub passes over the way out.
    let folded = matches!((a, b), (Some(a), Some(b)) if (a - b).abs() < LINE);
    let b = match a {
        Some(a) if folded => Some(gutter_x(
            layout,
            to,
            gutter_offset(edge.gutter + 1),
            a > to.x,
        )),
        _ => b,
    };
    let (from_boxed, to_boxed) = (a.is_some(), b.is_some());
    let a = a.unwrap_or(from.x + SIZE_STEP_W - edge.out.along(SIZE_STEP_W / 2.0));
    let b = b.unwrap_or(to.x + edge.into.along(SIZE_STEP_W / 2.0));
    let (lo, hi) = (a.min(b), a.max(b));
    // Under the lowest box the run passes, not just its two ends: a box
    // between them would hide it.
    let base = layout
        .places
        .iter()
        .filter(|place| place.x <= hi && place.x + SIZE_STEP_W >= lo)
        .map(|place| place.y + SIZE_STEP_H)
        .fold(from.y.max(to.y) + SIZE_STEP_H, f32::max);
    #[allow(clippy::cast_precision_loss)]
    let bottom = base + LOOP_DROP * (edge.level + 1) as f32;
    // A gutter end leaves its box's side near the bottom, one step up per port.
    #[allow(clippy::cast_precision_loss)]
    let side =
        |place: &Place, port: Port| place.y + SIZE_STEP_H - SPACE_1 * (port.index + 1) as f32;
    // The piece from the box's nearer side out to its gutter at `x`.
    let stub = |place: &Place, x: f32, y: f32| {
        let side = if x > place.x {
            place.x + SIZE_STEP_W
        } else {
            place.x
        };
        seg(side.min(x), y, (x - side).abs(), LINE)
    };
    let mut pieces = Vec::new();
    if from_boxed {
        let y = side(from, edge.out);
        pieces.push(stub(from, a, y));
        pieces.push(seg(a, y, LINE, bottom - y));
    } else {
        let y = from.y + SIZE_STEP_H;
        pieces.push(seg(a, y, LINE, bottom - y));
    }
    pieces.push(seg(lo, bottom, hi - lo + LINE, LINE));
    if to_boxed {
        let y = side(to, edge.into) - if folded { SPACE_1 } else { 0.0 };
        pieces.push(seg(b, y, LINE, bottom - y));
        pieces.push(stub(to, b, y));
    } else {
        let y = to.y + SIZE_STEP_H;
        pieces.push(seg(b, y, LINE, bottom - y));
    }
    (pieces, a, bottom)
}

/// The top left of an edge's words, drawn on one line: on its first piece,
/// before its elbow, going forward; beside the turn into its run under the
/// steps going back, where no box covers them.
pub(crate) fn words_at(layout: &GraphLayout, edge: &EdgeMark) -> Option<(f32, f32)> {
    if edge.under {
        let (from, to) = (layout.place(&edge.from)?, layout.place(&edge.to)?);
        let (_, a, bottom) = under_route(layout, edge, from, to);
        return Some((a + SPACE_1, bottom - WORDS_H / 2.0));
    }
    let first = route(layout, edge).into_iter().next()?;
    Some((first.x + SPACE_1, first.y - WORDS_H))
}

/// The workflow graph panel: every step and edge of the current phase, and
/// nothing when the phase is a session.
#[derive(IntoElement)]
pub struct WorkflowGraph {
    graph: PageGraph,
    theme: Option<Theme>,
}

impl WorkflowGraph {
    pub(crate) fn new(graph: PageGraph) -> Self {
        Self { graph, theme: None }
    }

    pub fn theme(mut self, theme: Theme) -> Self {
        self.theme = Some(theme);
        self
    }
}

impl RenderOnce for WorkflowGraph {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = self.theme.clone().unwrap_or_else(|| tokens(cx));
        let panel = div()
            .id("workflow-graph")
            .debug_selector(|| "workflow-graph".to_string())
            .h(px(SIZE_GRAPH))
            .flex_none()
            .w_full()
            .border_b_1()
            .border_color(theme.line)
            .bg(theme.bg_ground);
        let PageGraph::Graph {
            layout,
            steps,
            edges,
        } = &self.graph
        else {
            return gpui::Empty.into_any_element();
        };
        let levels = edges.iter().filter(|edge| edge.under).count();
        #[allow(clippy::cast_precision_loss)]
        let drop = if levels == 0 {
            0.0
        } else {
            LOOP_DROP * levels as f32 + WORDS_H / 2.0
        };
        let size = (
            layout.width + SPACE_4 * 2.0,
            layout.height + drop + SPACE_4 * 2.0,
        );
        let mut canvas = div().relative().flex_none().w(px(size.0)).h(px(size.1));
        for edge in edges {
            canvas = canvas.child(self.edge(layout, edge, &theme));
        }
        for step in steps {
            canvas = canvas.child(self.step(layout, step, &theme));
        }
        panel.overflow_scroll().child(canvas).into_any_element()
    }
}

impl WorkflowGraph {
    /// Graph pixels sit inside a margin, so edges and boxes line up.
    fn at(x: f32, y: f32) -> (gpui::Pixels, gpui::Pixels) {
        (px(x + SPACE_4), px(y + SPACE_4))
    }

    fn edge(&self, layout: &GraphLayout, edge: &EdgeMark, theme: &Theme) -> AnyElement {
        let color = if edge.latest {
            theme.text_1
        } else if edge.taken > 0 {
            theme.text_2
        } else {
            theme.line_strong
        };
        let pieces = route(layout, edge);
        let mut group = div().absolute().top_0().left_0();
        for piece in &pieces {
            let (x, y) = Self::at(piece.x, piece.y);
            group = group.child(
                div()
                    .absolute()
                    .left(x)
                    .top(y)
                    .w(px(piece.w.max(LINE)))
                    .h(px(piece.h.max(LINE)))
                    .bg(color),
            );
        }
        // The outcome it leaves on, and `×N`, on one line: the group has
        // no width, so words left to wrap would stand one letter a line.
        if let (Some((x, y)), Some(words)) = (words_at(layout, edge), edge.words()) {
            let (x, y) = Self::at(x, y);
            let selector = format!("graph-words-{}", edge.id);
            group = group.child(
                typeset(div(), pb_theme::MONO_XS)
                    .debug_selector(|| selector)
                    .absolute()
                    .left(x)
                    .top(y)
                    .whitespace_nowrap()
                    .text_color(if edge.taken > 0 { color } else { theme.text_3 })
                    .child(words),
            );
        }
        group.into_any_element()
    }

    fn step(&self, layout: &GraphLayout, step: &StepMark, theme: &Theme) -> AnyElement {
        let Some(place) = layout.place(&step.id) else {
            return div().into_any_element();
        };
        let (x, y) = Self::at(place.x, place.y);
        // Needs-you means a person must act now; any other count is plain.
        let count_color = match step.count_tone {
            Tone::NeedsYou => theme.needs_you,
            _ => theme.text_2,
        };
        let selector = format!("graph-step-{}", step.id);
        let kind_selector = format!("graph-step-{}-{}", step.id, step.kind);
        div()
            .debug_selector(|| selector)
            .absolute()
            .left(x)
            .top(y)
            .w(px(SIZE_STEP_W))
            .h(px(SIZE_STEP_H))
            .px(px(SPACE_3))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(SPACE_1))
            .rounded(px(pb_theme::RADIUS_1))
            .bg(theme.bg_panel)
            .border_1()
            .border_color(theme.line_strong)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(Led::new(step.led).theme(theme.clone()))
                    .child(
                        typeset(div(), pb_theme::BODY)
                            .flex_1()
                            .truncate()
                            .text_color(theme.text_1)
                            .child(step.id.to_string()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(SPACE_2))
                    .child(
                        typeset(div(), pb_theme::MONO_XS)
                            .debug_selector(|| kind_selector)
                            .text_color(theme.text_3)
                            .child(step.kind.to_string()),
                    )
                    .child(
                        typeset(div(), pb_theme::MONO_XS)
                            .text_color(count_color)
                            .child(format!("runs {}/{}", step.runs_used, step.max_runs)),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use pb_proto::PatchView;

    use super::*;
    use crate::graph::{edge_marks, lay_out, tests::ship_view, words_width};

    #[test]
    fn a_loop_runs_under_its_steps_and_a_forward_edge_in_an_elbow() {
        let view = ship_view();
        let layout = lay_out(&view);
        let marks = edge_marks(&view);

        let forward = route(&layout, &marks[0]);
        let looped = route(&layout, &marks[4]);

        assert_eq!(forward.len(), 3);
        // Its long run sits a drop below the two steps it joins.
        assert!(
            looped
                .iter()
                .any(|piece| piece.y == SIZE_STEP_H + LOOP_DROP && piece.w > 1.0)
        );
    }

    #[test]
    fn each_outcome_leaves_its_step_from_its_own_port() {
        let view = ship_view();
        let layout = lay_out(&view);
        let marks = edge_marks(&view);

        let done = route(&layout, &marks[3]);
        let blocked = route(&layout, &marks[5]);

        assert_ne!((done[0].x, done[0].y), (blocked[0].x, blocked[0].y));
        assert_ne!(words_at(&layout, &marks[3]), words_at(&layout, &marks[5]));
    }

    #[test]
    fn a_loops_words_sit_under_its_step() {
        let view = ship_view();
        let layout = lay_out(&view);
        let marks = edge_marks(&view);
        let resolve = layout.place(&marks[4].from).expect("resolve has a place");

        let (_, y) = words_at(&layout, &marks[4]).expect("the loop has words");

        assert!(
            y >= resolve.y + SIZE_STEP_H,
            "`inspect` at y={y} is hidden under the resolve box"
        );
    }

    // qa: the header and the graph's drawing, against real workflows.

    pub(crate) fn ship_full_view() -> pb_proto::PatchView {
        // ship-full.toml: prep → build → qa → inspect → resolve; resolve goes
        // on to pr or blocked, or back to qa or to inspect.
        let mut json = serde_json::to_value(ship_view()).expect("json");
        json["steps"] = serde_json::json!(
            ["prep", "build", "qa", "inspect", "resolve", "pr", "blocked"].map(
                |id| serde_json::json!({"id": id, "kind": "agent", "max_runs": 3, "runs": []})
            )
        );
        let edge = |id: u32, from: &str, to: &str, on: Option<&str>| serde_json::json!({"id": id, "from": from, "to": to, "on": on});
        json["graph"]["edges"] = serde_json::json!([
            edge(0, "prep", "build", None),
            edge(1, "build", "qa", None),
            edge(2, "qa", "inspect", None),
            edge(3, "inspect", "resolve", None),
            edge(4, "resolve", "pr", Some("done")),
            edge(5, "resolve", "qa", Some("recheck")),
            edge(6, "resolve", "inspect", Some("inspect")),
            edge(7, "resolve", "blocked", Some("blocked")),
        ]);
        serde_json::from_value(json).expect("a patch view")
    }

    /// ship-full.toml as the owner saw it finished: qa and inspect looped
    /// three times, so `×3` and the outcomes have their longest words.
    pub(crate) fn ship_full_taken() -> pb_proto::PatchView {
        let mut json = serde_json::to_value(ship_full_view()).expect("json");
        let ends = [
            (0, "prep", "build"),
            (1, "build", "qa"),
            (2, "qa", "inspect"),
            (3, "inspect", "resolve"),
            (5, "resolve", "qa"),
            (2, "qa", "inspect"),
            (3, "inspect", "resolve"),
            (6, "resolve", "inspect"),
            (3, "inspect", "resolve"),
            (5, "resolve", "qa"),
            (2, "qa", "inspect"),
            (3, "inspect", "resolve"),
            (5, "resolve", "qa"),
            (2, "qa", "inspect"),
            (3, "inspect", "resolve"),
            (4, "resolve", "pr"),
        ];
        json["edges_taken"] = ends
            .iter()
            .map(|(id, from, to)| serde_json::json!({"id": id, "from": from, "to": to}))
            .collect();
        serde_json::from_value(json).expect("a patch view")
    }

    /// The box an edge's words take.
    fn words_box(layout: &GraphLayout, mark: &EdgeMark) -> Option<Segment> {
        let words = mark.words()?;
        let (x, y) = words_at(layout, mark)?;
        Some(Segment {
            x,
            y,
            w: words_width(&words),
            h: WORDS_H,
        })
    }

    fn overlap(a: &Segment, b: &Segment) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    /// No two edges' words cover each other, and none covers a step box.
    pub(crate) fn assert_words_apart(view: &PatchView) {
        let layout = lay_out(view);
        let marks = edge_marks(view);
        let boxes: Vec<(String, Segment)> = marks
            .iter()
            .filter_map(|mark| Some((mark.words()?, words_box(&layout, mark)?)))
            .collect();
        assert!(!boxes.is_empty(), "no edge has words");
        for (n, (words, at)) in boxes.iter().enumerate() {
            for (other, other_at) in &boxes[n + 1..] {
                assert!(
                    !overlap(at, other_at),
                    "`{words}` {at:?} covers `{other}` {other_at:?}"
                );
            }
            for place in &layout.places {
                let step = Segment {
                    x: place.x,
                    y: place.y,
                    w: SIZE_STEP_W,
                    h: SIZE_STEP_H,
                };
                assert!(
                    !overlap(at, &step),
                    "`{words}` {at:?} covers the {:?} box",
                    place.step
                );
            }
        }
    }

    #[test]
    fn no_two_labels_overlap_on_ship_full() {
        assert_words_apart(&ship_full_taken());
        assert_words_apart(&ship_full_view());
    }

    #[test]
    fn a_forward_edges_words_sit_on_its_line_before_its_elbow() {
        let view = ship_full_taken();
        let layout = lay_out(&view);
        for mark in edge_marks(&view).iter().filter(|mark| !mark.under) {
            let Some(words) = words_box(&layout, mark) else {
                continue;
            };
            let pieces = route(&layout, mark);
            let (line, elbow) = (pieces[0], pieces[1]);
            assert!(
                words.x + words.w < elbow.x,
                "{:?}: {words:?} runs past its elbow at x={}",
                mark.words(),
                elbow.x
            );
            assert!(
                words.x >= line.x,
                "{:?} starts before its port",
                mark.words()
            );
            assert!(
                (words.y + words.h - line.y).abs() < 1.0,
                "{:?} does not sit on its line",
                mark.words()
            );
        }
    }

    #[test]
    fn a_layer_with_no_words_keeps_the_plain_gap() {
        let view =
            crate::graph::tests::graph_view(&["a", "b", "c"], &[(0, "a", "b"), (1, "b", "c")]);
        let layout = lay_out(&view);
        let xs: Vec<f32> = layout.places.iter().map(|place| place.x).collect();

        assert_eq!(xs, [0.0, SIZE_STEP_W + GAP_X, 2.0 * (SIZE_STEP_W + GAP_X)]);
    }

    /// The horizontal pieces of a route, as (y, from x, to x).
    fn runs(route: &[Segment]) -> Vec<(f32, f32, f32)> {
        route
            .iter()
            .filter(|piece| piece.w > LINE)
            .map(|piece| (piece.y, piece.x, piece.x + piece.w))
            .collect()
    }

    #[test]
    fn two_loops_from_one_step_run_apart() {
        let view = ship_full_view();
        let layout = lay_out(&view);
        let marks = edge_marks(&view);
        assert!(marks[5].back && marks[6].back);

        let to_qa = runs(&route(&layout, &marks[5]));
        let to_inspect = runs(&route(&layout, &marks[6]));

        // Two loops on one line overlap: a person can't tell which was taken.
        for (y, start, end) in &to_qa {
            for (other_y, other_start, other_end) in &to_inspect {
                let overlap = start.max(*other_start) < end.min(*other_end);
                assert!(
                    !(y == other_y && overlap),
                    "resolve→qa {to_qa:?} and resolve→inspect {to_inspect:?} share a line"
                );
            }
        }
    }

    #[test]
    fn a_self_loop_is_drawn_as_a_loop() {
        // A self-loop is valid (validate.rs: "A self-loop always follows a run").
        let mut json = serde_json::to_value(ship_view()).expect("json");
        json["graph"]["edges"]
            .as_array_mut()
            .expect("edges")
            .push(serde_json::json!({"id": 6, "from": "build", "to": "build", "on": "retry"}));
        let view: pb_proto::PatchView = serde_json::from_value(json).expect("a patch view");
        let layout = lay_out(&view);
        let marks = edge_marks(&view);

        let pieces = route(&layout, &marks[6]);

        assert!(
            !runs(&pieces).is_empty(),
            "a self-loop needs a visible run, not a stub: {pieces:?}"
        );
    }
}

#[cfg(test)]
mod qa_tests {
    use pb_proto::PatchView;
    use pb_proto::StepId;
    use serde_json::json;

    use super::tests::assert_words_apart;
    use super::*;
    use crate::graph::{edge_marks, lay_out, tests::ship_view};

    fn view_with(steps: &[&str], edges: &[(u32, &str, &str, Option<&str>)]) -> PatchView {
        let mut view = serde_json::to_value(ship_view()).expect("json");
        view["steps"] = json!(
            steps
                .iter()
                .map(|id| json!({"id": id, "kind": "agent", "max_runs": 3, "runs": []}))
                .collect::<Vec<_>>()
        );
        view["graph"] = json!({"edges": edges
            .iter()
            .map(|(id, from, to, on)| json!({"id": id, "from": from, "to": to, "on": on}))
            .collect::<Vec<_>>()});
        serde_json::from_value(view).expect("a patch view")
    }

    /// qa: a review step with three outcomes going on (pass, fail, blocked):
    /// each outcome's words sit at its own port, so they must not overlap.
    #[test]
    fn three_outcomes_from_one_step_keep_their_words_apart() {
        let view = view_with(
            &["review", "pr", "fix", "blocked"],
            &[
                (0, "review", "pr", Some("success")),
                (1, "review", "fix", Some("fail")),
                (2, "review", "blocked", Some("blocked")),
            ],
        );
        assert_words_apart(&view);
        let layout = lay_out(&view);
        let marks = edge_marks(&view);
        let words: Vec<(f32, f32)> = marks
            .iter()
            .map(|mark| words_at(&layout, mark).expect("words"))
            .collect();

        for (i, a) in words.iter().enumerate() {
            for b in &words[i + 1..] {
                let apart = (a.0 - b.0).abs() >= 40.0 || (a.1 - b.1).abs() >= WORDS_H;
                assert!(
                    apart,
                    "words at {a:?} and {b:?} overlap ({WORDS_H} px tall)"
                );
            }
        }
    }

    fn assert_clear_of_boxes(view: &PatchView) {
        let layout = lay_out(view);
        for mark in edge_marks(view).iter().filter(|mark| mark.under) {
            for piece in route(&layout, mark) {
                for place in &layout.places {
                    let inside_x = piece.x < place.x + SIZE_STEP_W && piece.x + piece.w > place.x;
                    let inside_y = piece.y < place.y + SIZE_STEP_H && piece.y + piece.h > place.y;
                    assert!(
                        !(inside_x && inside_y),
                        "{:?}→{:?} piece {piece:?} runs through {:?}",
                        mark.from,
                        mark.to,
                        place.step
                    );
                }
            }
        }
    }

    #[test]
    fn four_outcomes_from_one_step_keep_their_words_apart() {
        let view = view_with(
            &["review", "pr", "fix", "ask", "stop"],
            &[
                (0, "review", "pr", Some("success")),
                (1, "review", "fix", Some("fail")),
                (2, "review", "ask", Some("changes")),
                (3, "review", "stop", Some("blocked")),
            ],
        );
        assert_words_apart(&view);
        let layout = lay_out(&view);
        let words: Vec<(f32, f32)> = edge_marks(&view)
            .iter()
            .map(|mark| words_at(&layout, mark).expect("words"))
            .collect();

        for (i, a) in words.iter().enumerate() {
            for b in &words[i + 1..] {
                assert!(
                    (a.1 - b.1).abs() >= WORDS_H,
                    "words at {a:?} and {b:?} overlap"
                );
            }
        }
    }

    #[test]
    fn a_loop_back_into_a_step_with_a_box_under_it_goes_round_that_box() {
        let view = view_with(
            &["review", "fix", "ask", "done"],
            &[
                (0, "review", "fix", Some("fail")),
                (1, "review", "ask", Some("blocked")),
                (2, "fix", "done", None),
                (3, "ask", "done", None),
                (4, "done", "fix", Some("fail")),
            ],
        );

        assert_clear_of_boxes(&view);
    }

    /// qa: two branches that both loop back. The second loop's run under the
    /// steps must not pass through the box stacked under its own step: there
    /// it is hidden, and its drop reads as an edge into that box.
    #[test]
    fn a_loop_never_runs_through_a_step_box() {
        let view = view_with(
            &["review", "fix", "ask"],
            &[
                (0, "review", "fix", Some("fail")),
                (1, "review", "ask", Some("blocked")),
                (2, "ask", "review", None),
                (3, "fix", "review", None),
            ],
        );
        let layout = lay_out(&view);
        let marks = edge_marks(&view);

        for mark in marks.iter().filter(|mark| mark.under) {
            for piece in route(&layout, mark) {
                for place in &layout.places {
                    let id = &place.step;
                    let inside_x = piece.x < place.x + SIZE_STEP_W && piece.x + piece.w > place.x;
                    let inside_y = piece.y < place.y + SIZE_STEP_H && piece.y + piece.h > place.y;
                    assert!(
                        !(inside_x && inside_y),
                        "{:?}→{:?} piece {piece:?} runs through {id:?} at {place:?}",
                        mark.from,
                        mark.to
                    );
                }
            }
        }
    }

    /// Two pieces lying on one line for more than a pixel: they read as one
    /// edge.
    fn along_each_other(a: &Segment, b: &Segment) -> bool {
        let upright = |s: &Segment| s.w <= LINE && s.h > LINE;
        let flat = |s: &Segment| s.h <= LINE && s.w > LINE;
        let shared = |a0: f32, a1: f32, b0: f32, b1: f32| a1.min(b1) - a0.max(b0) > LINE;
        if upright(a) && upright(b) && (a.x - b.x).abs() < LINE {
            return shared(a.y, a.y + a.h, b.y, b.y + b.h);
        }
        if flat(a) && flat(b) && (a.y - b.y).abs() < LINE {
            return shared(a.x, a.x + a.w, b.x, b.x + b.w);
        }
        false
    }

    fn assert_no_two_edges_share_a_line(view: &PatchView) {
        let layout = lay_out(view);
        let marks = edge_marks(view);
        for (i, a) in marks.iter().enumerate() {
            for b in &marks[i + 1..] {
                for pa in route(&layout, a) {
                    for pb in route(&layout, b) {
                        assert!(
                            !along_each_other(&pa, &pb),
                            "{:?}→{:?} {pa:?} runs along {:?}→{:?} {pb:?}",
                            a.from,
                            a.to,
                            b.from,
                            b.to
                        );
                    }
                }
            }
        }
    }

    /// qa: a workflow with four loops, the fourth out of a step with a box
    /// under it. Its gutter (four levels out) lands on the middle of the
    /// gap, where the forward elbows out of that column turn: the loop and
    /// an elbow then draw as one line.
    #[test]
    fn a_loop_round_a_stacked_box_never_runs_along_a_forward_elbow() {
        let view = view_with(
            &["review", "fix", "ask", "done"],
            &[
                (0, "review", "fix", Some("fail")),
                (1, "review", "ask", Some("blocked")),
                (2, "fix", "done", None),
                (3, "ask", "done", None),
                (4, "done", "review", Some("a")),
                (5, "done", "review", Some("b")),
                (6, "done", "review", Some("c")),
                (7, "fix", "review", Some("again")),
            ],
        );

        assert_no_two_edges_share_a_line(&view);
    }

    /// qa: the same shape with one loop: the gutter sits clear of the
    /// elbows' turn.
    #[test]
    fn one_loop_round_a_stacked_box_keeps_off_the_forward_elbows() {
        let view = view_with(
            &["review", "fix", "ask", "done"],
            &[
                (0, "review", "fix", Some("fail")),
                (1, "review", "ask", Some("blocked")),
                (2, "fix", "done", None),
                (3, "ask", "done", None),
                (4, "fix", "review", Some("again")),
                (5, "done", "fix", Some("redo")),
            ],
        );

        assert_no_two_edges_share_a_line(&view);
        assert_clear_of_boxes(&view);
    }

    /// qa: a self-loop on a step with a box stacked under it goes round
    /// that box, out of one side and into the other.
    #[test]
    fn a_self_loop_on_a_stacked_step_goes_round_the_box_under_it() {
        let view = view_with(
            &["review", "fix", "ask"],
            &[
                (0, "review", "fix", Some("fail")),
                (1, "review", "ask", Some("blocked")),
                (2, "fix", "fix", Some("again")),
            ],
        );
        let layout = lay_out(&view);
        let fix = layout.place(&StepId::new("fix").expect("id")).expect("fix");
        let ask = layout.place(&StepId::new("ask").expect("id")).expect("ask");
        assert!(
            ask.y > fix.y && (ask.x - fix.x).abs() < 1.0,
            "ask under fix"
        );

        assert_clear_of_boxes(&view);
        let mark = edge_marks(&view)
            .into_iter()
            .find(|mark| mark.from == mark.to)
            .expect("the self-loop");
        let pieces = route(&layout, &mark);
        assert!(
            pieces.iter().all(|p| p.w >= 0.0 && p.h >= 0.0),
            "{pieces:?}"
        );
        let run = pieces
            .iter()
            .find(|p| p.h <= LINE && p.w > SIZE_STEP_W)
            .expect("a run");
        assert!(run.y > ask.y + SIZE_STEP_H, "the run {run:?} is under ask");
        assert!(words_at(&layout, &mark).is_some());
    }

    /// qa: three loops out of one stacked step: each goes round the box
    /// under it on its own line.
    #[test]
    fn several_loops_out_of_one_stacked_step_keep_apart_and_clear() {
        let view = view_with(
            &["review", "fix", "ask"],
            &[
                (0, "review", "fix", Some("fail")),
                (1, "review", "ask", Some("blocked")),
                (2, "fix", "review", Some("a")),
                (3, "fix", "review", Some("b")),
                (4, "fix", "review", Some("c")),
            ],
        );

        assert_clear_of_boxes(&view);
        assert_no_two_edges_share_a_line(&view);
        let layout = lay_out(&view);
        let words: Vec<(f32, f32)> = edge_marks(&view)
            .iter()
            .filter(|mark| mark.under)
            .map(|mark| words_at(&layout, mark).expect("words"))
            .collect();
        for (i, a) in words.iter().enumerate() {
            for b in &words[i + 1..] {
                assert!(
                    (a.1 - b.1).abs() >= WORDS_H || (a.0 - b.0).abs() >= 40.0,
                    "loop words at {a:?} and {b:?} overlap"
                );
            }
        }
    }

    /// qa: a `[layout]` that stacks a box under the loop's target, half a
    /// box to the left: the gutter beside the target must not cross it.
    #[test]
    fn a_layout_with_a_box_half_under_the_target_keeps_the_loop_clear() {
        let mut json = serde_json::to_value(view_with(
            &["review", "fix", "ask"],
            &[
                (0, "review", "fix", Some("fail")),
                (1, "fix", "ask", None),
                (2, "ask", "review", Some("again")),
            ],
        ))
        .expect("json");
        json["graph"]["layout"] = json!({
            "review": [300, 0],
            "fix": [600, 0],
            "ask": [260, 100],
        });
        let view: PatchView = serde_json::from_value(json).expect("a view");
        assert_clear_of_boxes(&view);
        assert_no_two_edges_share_a_line(&view);
    }

    /// Seven loops out of one stacked step: every gutter stays in the half of
    /// the gap next to its column, clear of the elbows' turn and the next box.
    #[test]
    fn seven_loops_beside_one_column_keep_their_gutters_inside_half_the_gap() {
        let mut edges = vec![
            (0, "review", "fix", Some("fail")),
            (1, "review", "ask", Some("blocked")),
            (2, "fix", "done", None),
            (3, "ask", "done", None),
        ];
        let words = ["a", "b", "c", "d", "e", "f", "g"];
        for (i, word) in words.iter().enumerate() {
            edges.push((
                4 + u32::try_from(i).expect("small"),
                "fix",
                "review",
                Some(word),
            ));
        }
        let view = view_with(&["review", "fix", "ask", "done"], &edges);
        let layout = lay_out(&view);
        let fix = layout.place(&StepId::new("fix").expect("id")).expect("fix");
        let right = fix.x + SIZE_STEP_W;

        for mark in edge_marks(&view).iter().filter(|mark| mark.under) {
            for piece in route(&layout, mark) {
                if piece.x > right && piece.w <= LINE {
                    assert!(piece.x < right + GAP_X / 2.0 - LINE, "{piece:?}");
                }
            }
        }
        assert_clear_of_boxes(&view);
        assert_no_two_edges_share_a_line(&view);
    }

    /// Two pieces of one edge lying on one line: the edge folds onto itself
    /// and its two ends read as one.
    fn assert_no_edge_runs_along_itself(view: &PatchView) {
        let layout = lay_out(view);
        for mark in edge_marks(view) {
            let pieces = route(&layout, &mark);
            for (i, a) in pieces.iter().enumerate() {
                for b in &pieces[i + 1..] {
                    assert!(
                        !along_each_other(a, b),
                        "{:?}→{:?} {a:?} runs along its own {b:?}",
                        mark.from,
                        mark.to
                    );
                }
            }
        }
    }

    /// inspect: two loops out of a stacked step back to two earlier steps,
    /// after loops that touch only one of their columns each, must still
    /// take different gutters.
    #[test]
    fn loops_out_of_one_stacked_step_to_two_earlier_steps_take_their_own_gutters() {
        let view = view_with(
            &["s0", "s1", "s2", "s3", "s3b"],
            &[
                (0, "s0", "s1", None),
                (1, "s1", "s2", None),
                (2, "s2", "s3", Some("a")),
                (3, "s2", "s3b", Some("b")),
                (4, "s2", "s0", Some("c")),
                (5, "s2", "s0", Some("d")),
                (6, "s2", "s1", Some("e")),
                (7, "s3", "s0", Some("f")),
                (8, "s3", "s1", Some("g")),
            ],
        );

        assert_no_two_edges_share_a_line(&view);
        assert_clear_of_boxes(&view);
    }

    /// inspect: a `[layout]` that covers a step's right side with a box
    /// below: its self-loop goes out on the left, and its way back in must
    /// take another gutter there, not fold onto the way out.
    #[test]
    fn a_self_loop_whose_right_side_is_covered_keeps_its_two_ends_apart() {
        let mut json = serde_json::to_value(view_with(
            &["review", "fix", "ask"],
            &[
                (0, "review", "fix", Some("fail")),
                (1, "review", "ask", Some("blocked")),
                (2, "fix", "fix", Some("again")),
            ],
        ))
        .expect("json");
        json["graph"]["layout"] = json!({
            "review": [0, 0],
            "fix": [300, 0],
            "ask": [380, 100],
        });
        let view: PatchView = serde_json::from_value(json).expect("a view");

        assert_no_edge_runs_along_itself(&view);
        assert_no_two_edges_share_a_line(&view);
    }

    /// A loop's two ends never share one gutter, on every shape these tests
    /// draw loops round.
    #[test]
    fn no_loop_folds_onto_itself() {
        type Edges<'a> = &'a [(u32, &'a str, &'a str, Option<&'a str>)];
        let shapes: [Edges<'_>; 3] = [
            &[
                (0, "review", "fix", Some("fail")),
                (1, "review", "ask", Some("blocked")),
                (2, "fix", "fix", Some("again")),
            ],
            &[
                (0, "review", "fix", Some("fail")),
                (1, "review", "ask", Some("blocked")),
                (2, "ask", "fix", Some("up")),
                (3, "fix", "ask", Some("down")),
            ],
            &[
                (0, "review", "fix", Some("fail")),
                (1, "review", "ask", Some("blocked")),
                (2, "fix", "review", Some("a")),
                (3, "ask", "review", Some("b")),
            ],
        ];
        for edges in shapes {
            assert_no_edge_runs_along_itself(&view_with(&["review", "fix", "ask"], edges));
        }
    }
}

#[cfg(test)]
mod drawn_tests {
    use gpui::{Context, Render, TestAppContext, VisualTestContext};
    use pb_proto::PatchView;

    use super::*;
    use crate::graph::{page_graph, tests::ship_view};

    struct Drawn(PatchView);

    impl Render for Drawn {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            WorkflowGraph::new(page_graph(&self.0))
        }
    }

    /// The graph of `view` alone in a test window.
    fn draw(cx: &mut TestAppContext, view: PatchView) -> &mut VisualTestContext {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
        });
        let (_, cx) = cx.add_window_view(|_, _| Drawn(view));
        cx.run_until_parked();
        cx
    }

    #[gpui::test]
    fn a_step_box_shows_its_kind(cx: &mut TestAppContext) {
        let cx = draw(cx, ship_view());

        let step = cx
            .debug_bounds("graph-step-resolve")
            .expect("resolve is drawn");
        let kind = cx
            .debug_bounds("graph-step-resolve-agent")
            .expect("resolve's kind is drawn");

        assert!(step.contains(&kind.center()), "the kind is in the box");
    }

    #[gpui::test]
    fn edge_labels_draw_on_one_line_reading_across(cx: &mut TestAppContext) {
        let cx = draw(cx, super::tests::ship_full_taken());

        // recheck ×3, inspect, done, blocked, and the ×3 on qa → inspect → resolve.
        for edge in [2, 3, 4, 5, 6, 7] {
            let words = cx
                .debug_bounds(Box::leak(format!("graph-words-{edge}").into_boxed_str()))
                .unwrap_or_else(|| panic!("edge {edge}'s words are drawn"));
            // One line tall: wrapped, `×3` alone stands two lines high.
            assert!(
                f32::from(words.size.height) <= pb_theme::MONO_XS.line_height + 0.5,
                "edge {edge}'s words wrap: {words:?}"
            );
        }
    }
}
