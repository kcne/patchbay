//! The patch page's workflow graph as data: where steps sit, how edges are
//! drawn, what each step's count says. Pure functions over a `PatchView`, so
//! tests need no window.

use std::collections::BTreeSet;

use pb_proto::{
    AskKind, EdgeId, EdgeView, Outcome, PatchView, RunState, RunView, StepId, StepKind,
};

use crate::components::Tone;

/// Where one step sits, in graph pixels from the top left.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Place {
    pub(crate) step: StepId,
    pub(crate) layer: usize,
    pub(crate) x: f32,
    pub(crate) y: f32,
}

/// Every step's place, the size they fill, and which edges run backwards.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GraphLayout {
    pub(crate) places: Vec<Place>,
    pub(crate) width: f32,
    pub(crate) height: f32,
    /// Edges that go back to an earlier step: loops.
    pub(crate) back: BTreeSet<EdgeId>,
    /// For each layer, how far right of its column the words of the edges
    /// leaving it reach, and the elbows turn: at least half the gap.
    pub(crate) rooms: Vec<f32>,
}

impl GraphLayout {
    /// How far right of `layer`'s column its edges' words reach.
    pub(crate) fn room(&self, layer: usize) -> f32 {
        self.rooms.get(layer).copied().unwrap_or(GAP_X / 2.0)
    }

    /// The place of `step`.
    pub(crate) fn place(&self, step: &StepId) -> Option<&Place> {
        self.places.iter().find(|place| place.step == *step)
    }
}

/// What the page draws for one edge.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EdgeMark {
    pub(crate) id: EdgeId,
    pub(crate) from: StepId,
    pub(crate) to: StepId,
    pub(crate) on: Option<Outcome>,
    pub(crate) label: Option<String>,
    /// How many times the phase took it.
    pub(crate) taken: usize,
    /// The edge the phase took last.
    pub(crate) latest: bool,
    pub(crate) back: bool,
    /// Drawn under the steps: a back edge, or one whose end is not to the
    /// right of its start (a `[layout]` can put it anywhere).
    pub(crate) under: bool,
    /// Where it leaves its step, among the step's edges drawn the same way.
    pub(crate) out: Port,
    /// Where it reaches its step, among that step's edges drawn the same way.
    pub(crate) into: Port,
    /// For an edge drawn under the steps, which level under them its run
    /// takes, so no two share a line.
    pub(crate) level: usize,
    /// For an edge drawn under the steps, which gutter beside a column an
    /// end with a box under it goes down by: counted among the loops that
    /// touch the same columns, not graph-wide, so it stays near its column.
    pub(crate) gutter: usize,
}

/// One of `of` places along a side of a step box, `index` from the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Port {
    pub(crate) index: usize,
    pub(crate) of: usize,
}

impl Port {
    /// The port's offset along a side `length` long, the ports spread evenly.
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn along(self, length: f32) -> f32 {
        length * (self.index + 1) as f32 / (self.of + 1) as f32
    }

    /// Like [`Port::along`], but the ports at least `gap` apart, centred on
    /// the side, when that many fit: each port's words then have their own
    /// line.
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn along_apart(self, length: f32, gap: f32) -> f32 {
        let even = length / (self.of + 1) as f32;
        let span = gap * self.of.saturating_sub(1) as f32;
        if even >= gap || span > length {
            return self.along(length);
        }
        (length - span) / 2.0 + gap * self.index as f32
    }
}

impl EdgeMark {
    /// What its label says: the outcome it leaves on, and `×N`.
    pub(crate) fn words(&self) -> Option<String> {
        edge_words(self.on.as_ref(), self.taken)
    }
}

/// The outcome an edge leaves on, and `×N` when a loop took it more than once.
fn edge_words(on: Option<&Outcome>, taken: usize) -> Option<String> {
    let words: Vec<String> = [
        on.map(ToString::to_string),
        (taken > 1).then(|| format!("×{taken}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// How far one mono glyph advances, in ems: the fonts in the mono stack
/// draw near 0.6, so a little more keeps the room on the safe side.
const MONO_ADVANCE: f32 = 0.62;

/// How wide `words` draw on one line in `MONO_XS`, in graph pixels.
#[allow(clippy::cast_precision_loss)]
pub(crate) fn words_width(words: &str) -> f32 {
    words.chars().count() as f32 * pb_theme::MONO_XS.size * MONO_ADVANCE
}

/// What the page draws for one step.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StepMark {
    pub(crate) id: StepId,
    pub(crate) kind: StepKind,
    /// The LED: the step's latest run.
    pub(crate) led: Tone,
    pub(crate) runs_used: u32,
    pub(crate) max_runs: u32,
    /// The colour of `runs n/max`: needs-you only while the step's cap ask
    /// is open, since only then must a person act; else quiet.
    pub(crate) count_tone: Tone,
}

/// The page's middle panel for a patch view.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PageGraph {
    /// A session phase has no graph; the page says so in one line.
    Session,
    Graph {
        layout: GraphLayout,
        steps: Vec<StepMark>,
        edges: Vec<EdgeMark>,
    },
}

/// Space between layers, and between steps of one layer.
pub(crate) const GAP_X: f32 = pb_theme::SPACE_8 * 2.0;
const GAP_Y: f32 = pb_theme::SPACE_6;

/// Where each step sits: `[layout]` when present, else layers from the start.
pub(crate) fn lay_out(view: &PatchView) -> GraphLayout {
    let empty = Vec::new();
    let edges = view.graph.as_ref().map_or(&empty, |graph| &graph.edges);
    let ids: Vec<&StepId> = view.steps.iter().map(|step| &step.id).collect();
    let index_of = |id: &StepId| ids.iter().position(|other| *other == id);
    // (edge, from, to) over steps the view lists.
    let links: Vec<(EdgeId, usize, usize)> = edges
        .iter()
        .filter_map(|edge| Some((edge.id, index_of(&edge.from)?, index_of(&edge.to)?)))
        .collect();

    let back = back_edges(ids.len(), &links);
    let layers = layers_of(ids.len(), &links, &back);

    // Each layer's room: its edges' words, one line each, before the elbows.
    let mut rooms = vec![GAP_X / 2.0; ids.len() + 1];
    for edge in edges {
        let (Some(from), Some(_)) = (index_of(&edge.from), index_of(&edge.to)) else {
            continue;
        };
        let taken = view
            .edges_taken
            .iter()
            .filter(|taken| taken.id == edge.id)
            .count();
        if let Some(words) = edge_words(edge.on.as_ref(), taken) {
            let room = &mut rooms[layers[from]];
            *room = room.max(words_width(&words) + pb_theme::SPACE_1 * 2.0);
        }
    }
    // A layer's left: the layers before it, each with its room and the
    // other half of the gap, where edges turn into the next column.
    let lefts: Vec<f32> = rooms
        .iter()
        .scan(0.0, |left, room| {
            let this = *left;
            *left += pb_theme::SIZE_STEP_W + room + GAP_X / 2.0;
            Some(this)
        })
        .collect();

    let mut rows_in_layer = vec![0usize; ids.len() + 1];
    let layout = view.graph.as_ref().map(|graph| &graph.layout);
    let mut places = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        let layer = layers[index];
        let row = rows_in_layer[layer];
        rows_in_layer[layer] += 1;
        let (x, y) = match layout.and_then(|layout| layout.get(*id)) {
            #[allow(clippy::cast_precision_loss)]
            Some([x, y]) => (*x as f32, *y as f32),
            #[allow(clippy::cast_precision_loss)]
            None => (lefts[layer], row as f32 * (pb_theme::SIZE_STEP_H + GAP_Y)),
        };
        places.push(Place {
            step: (*id).clone(),
            layer,
            x,
            y,
        });
    }
    let width = places
        .iter()
        .map(|place| place.x + pb_theme::SIZE_STEP_W)
        .fold(0.0, f32::max);
    let height = places
        .iter()
        .map(|place| place.y + pb_theme::SIZE_STEP_H)
        .fold(0.0, f32::max);
    GraphLayout {
        places,
        width,
        height,
        back: links
            .iter()
            .filter(|(_, from, to)| back.contains(&(*from, *to)))
            .map(|(id, _, _)| *id)
            .collect(),
        rooms,
    }
}

/// The edges that close a loop: a depth-first walk from every step with no
/// way in (then any step left), in file order, that meets a step still on
/// its path. Returned as (from, to) step indices.
fn back_edges(count: usize, links: &[(EdgeId, usize, usize)]) -> BTreeSet<(usize, usize)> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        OnPath,
        Done,
    }
    fn walk(
        at: usize,
        links: &[(EdgeId, usize, usize)],
        marks: &mut [Mark],
        back: &mut BTreeSet<(usize, usize)>,
    ) {
        marks[at] = Mark::OnPath;
        for (_, from, to) in links {
            if *from != at {
                continue;
            }
            match marks[*to] {
                Mark::OnPath => {
                    back.insert((*from, *to));
                }
                Mark::New => walk(*to, links, marks, back),
                Mark::Done => {}
            }
        }
        marks[at] = Mark::Done;
    }

    let mut marks = vec![Mark::New; count];
    let mut back = BTreeSet::new();
    let roots = (0..count).filter(|step| links.iter().all(|(_, _, to)| to != step));
    for root in roots.chain(0..count) {
        if marks[root] == Mark::New {
            walk(root, links, &mut marks, &mut back);
        }
    }
    back
}

/// Each step's layer: the longest path to it over forward edges.
fn layers_of(
    count: usize,
    links: &[(EdgeId, usize, usize)],
    back: &BTreeSet<(usize, usize)>,
) -> Vec<usize> {
    let forward: Vec<(usize, usize)> = links
        .iter()
        .map(|(_, from, to)| (*from, *to))
        .filter(|link| !back.contains(link))
        .collect();
    let mut layers = vec![0usize; count];
    // The forward edges have no cycle, so `count` passes settle every layer.
    for _ in 0..count {
        for (from, to) in &forward {
            layers[*to] = layers[*to].max(layers[*from] + 1);
        }
    }
    layers
}

/// Per-edge drawing facts.
pub(crate) fn edge_marks(view: &PatchView) -> Vec<EdgeMark> {
    let Some(graph) = &view.graph else {
        return Vec::new();
    };
    let layout = lay_out(view);
    let latest = view.edges_taken.last().map(|taken| taken.id);
    let under = |edge: &EdgeView| {
        layout.back.contains(&edge.id)
            || match (layout.place(&edge.from), layout.place(&edge.to)) {
                (Some(from), Some(to)) => to.x <= from.x + pb_theme::SIZE_STEP_W,
                _ => false,
            }
    };
    let drawn: Vec<(&EdgeView, bool)> = graph.edges.iter().map(|e| (e, under(e))).collect();
    // The port of the edge at `index` among the edges `side` puts on its step.
    let port = |index: usize, side: fn(&EdgeView) -> &StepId| {
        let (edge, way) = drawn[index];
        let same = |(other, other_way): &&(&EdgeView, bool)| {
            *other_way == way && side(other) == side(edge)
        };
        Port {
            index: drawn[..index].iter().filter(same).count(),
            of: drawn.iter().filter(same).count(),
        }
    };
    let layer = |step: &StepId| layout.place(step).map(|place| place.layer);
    // Each loop's gutter: the lowest slot no earlier loop sharing one of its
    // columns holds. A loop with both ends in one column holds two slots
    // there, so its way back in can take the next one when both ends land
    // on one side.
    let mut held: Vec<(usize, [Option<usize>; 2], usize)> = Vec::new();
    let gutters: Vec<usize> = drawn
        .iter()
        .map(|&(edge, way)| {
            if !way {
                return 0;
            }
            let ends = [layer(&edge.from), layer(&edge.to)];
            let width = if ends[0] == ends[1] { 2 } else { 1 };
            let taken: BTreeSet<usize> = held
                .iter()
                .filter(|(_, others, _)| others.iter().any(|end| ends.contains(end)))
                .flat_map(|(slot, _, w)| *slot..slot + w)
                .collect();
            let slot = (0..)
                .find(|slot| (*slot..slot + width).all(|s| !taken.contains(&s)))
                .unwrap_or(0);
            held.push((slot, ends, width));
            slot
        })
        .collect();
    drawn
        .iter()
        .enumerate()
        .map(|(index, &(edge, under))| EdgeMark {
            id: edge.id,
            from: edge.from.clone(),
            to: edge.to.clone(),
            on: edge.on.clone(),
            label: edge.label.clone(),
            taken: view
                .edges_taken
                .iter()
                .filter(|taken| taken.id == edge.id)
                .count(),
            latest: latest == Some(edge.id),
            back: layout.back.contains(&edge.id),
            under,
            out: port(index, |edge| &edge.from),
            into: port(index, |edge| &edge.to),
            level: drawn[..index].iter().filter(|(_, way)| *way).count(),
            gutter: gutters[index],
        })
        .collect()
}

/// The LED of a run: running while live, its outcome's colour once ended.
pub(crate) fn run_tone(run: &RunView) -> Tone {
    match run.state {
        RunState::Live => Tone::Running,
        RunState::Done | RunState::Exited => match run.outcome {
            Some(Outcome::Fail) => Tone::Failed,
            Some(_) => Tone::Running,
            None => Tone::Quiet,
        },
        _ => Tone::Quiet,
    }
}

/// Per-step drawing facts.
pub(crate) fn step_marks(view: &PatchView) -> Vec<StepMark> {
    // The steps an open cap ask stops: a `next` ask the daemon gives the why
    // `cap`, on the capped step's latest run.
    let capped: BTreeSet<&StepId> = view
        .asks
        .iter()
        .filter(|ask| ask.kind == AskKind::Next && ask.why.as_deref() == Some("cap"))
        .filter_map(|ask| ask.run.as_ref()?.path.last())
        .map(|segment| &segment.step)
        .collect();
    view.steps
        .iter()
        .map(|step| {
            let runs_used = step.runs.iter().map(|run| run.runs_used).max().unwrap_or(0);
            let led = step.runs.last().map_or(Tone::Quiet, run_tone);
            StepMark {
                id: step.id.clone(),
                kind: step.kind,
                led,
                runs_used,
                max_runs: step.max_runs,
                count_tone: if capped.contains(&step.id) {
                    Tone::NeedsYou
                } else {
                    Tone::Quiet
                },
            }
        })
        .collect()
}

/// What the graph panel shows for `view`.
pub(crate) fn page_graph(view: &PatchView) -> PageGraph {
    if view.graph.is_none() {
        return PageGraph::Session;
    }
    PageGraph::Graph {
        layout: lay_out(view),
        steps: step_marks(view),
        edges: edge_marks(view),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn run(key: &str, state: &str, outcome: Option<&str>, used: u32) -> Value {
        json!({
            "key": key, "state": state, "outcome": outcome, "runs_used": used,
            "terminal": null, "handoff": false
        })
    }

    fn step(id: &str, kind: &str, runs: &[Value]) -> Value {
        json!({"id": id, "kind": kind, "max_runs": 3, "runs": runs})
    }

    fn edge(id: u32, from: &str, to: &str, on: Option<&str>) -> Value {
        json!({"id": id, "from": from, "to": to, "on": on})
    }

    fn summary() -> Value {
        json!({
            "id": "00000000-0000-0000-0000-000000000001",
            "name": "the-patch-page", "brief": "", "repo": "/repo",
            "workdir": "/repo/.worktrees/1", "branch": "pb/1",
            "step": "resolve", "run_state": "live", "open_asks": 0,
            "status": "running", "status_since": "2026-11-02T10:00:00Z"
        })
    }

    /// `ship.toml`: prep → build → inspect → resolve, then resolve routes to
    /// pr (`done`), back to inspect (`inspect`) or to blocked (`blocked`).
    pub(crate) fn ship_view() -> PatchView {
        let steps = ["prep", "build", "inspect", "resolve", "pr", "blocked"]
            .map(|id| step(id, "agent", &[]));
        serde_json::from_value(json!({
            "summary": summary(),
            "steps": steps,
            "edges_taken": [],
            "graph": {"edges": [
                edge(0, "prep", "build", None),
                edge(1, "build", "inspect", None),
                edge(2, "inspect", "resolve", None),
                edge(3, "resolve", "pr", Some("done")),
                edge(4, "resolve", "inspect", Some("inspect")),
                edge(5, "resolve", "blocked", Some("blocked")),
            ]},
            "asks": []
        }))
        .expect("a patch view")
    }

    fn with(view: &PatchView, field: &str, value: Value) -> PatchView {
        let mut json = serde_json::to_value(view).expect("json");
        json[field] = value;
        serde_json::from_value(json).expect("a patch view")
    }

    fn layer(layout: &GraphLayout, id: &str) -> usize {
        let id = StepId::new(id).expect("a step id");
        layout.place(&id).expect("a place").layer
    }

    #[test]
    fn the_graph_lays_out_steps_in_layers_from_start() {
        let layout = lay_out(&ship_view());

        assert_eq!(layer(&layout, "prep"), 0);
        assert!(layer(&layout, "pr") > layer(&layout, "resolve"));
        assert!(layer(&layout, "blocked") > layer(&layout, "resolve"));
        assert_eq!(layout.back, BTreeSet::from([EdgeId::new(4)]));
    }

    #[test]
    fn layout_positions_win_over_the_auto_layout() {
        let mut json = serde_json::to_value(ship_view()).expect("json");
        json["graph"]["layout"] = json!({"build": [500, 20]});
        let view: PatchView = serde_json::from_value(json).expect("a patch view");

        let layout = lay_out(&view);

        let build = layout
            .place(&StepId::new("build").expect("id"))
            .expect("place");
        assert_eq!((build.x, build.y), (500.0, 20.0));
        let prep = layout
            .place(&StepId::new("prep").expect("id"))
            .expect("place");
        assert_eq!((prep.x, prep.y), (0.0, 0.0));
    }

    #[test]
    fn an_edge_taken_twice_shows_x2() {
        let view = with(
            &ship_view(),
            "edges_taken",
            json!([
                {"id": 4, "from": "resolve", "to": "inspect"},
                {"id": 2, "from": "inspect", "to": "resolve"},
                {"id": 4, "from": "resolve", "to": "inspect"},
            ]),
        );

        let marks = edge_marks(&view);

        let looped = &marks[4];
        assert_eq!(looped.words().as_deref(), Some("inspect ×2"));
        assert!(looped.latest && looped.back);
        assert_eq!(marks[2].words(), None);
        assert!(!marks[2].latest);
        assert_eq!(marks[0].taken, 0);
    }

    /// An open ask in the queue: `next` with its why, on `run`.
    fn ask(why: &str, run: &str) -> Value {
        json!({
            "id": "00000000-0000-0000-0000-0000000000a1",
            "patch": "00000000-0000-0000-0000-000000000001",
            "kind": "next", "why": why, "run": run, "text": null, "steps": [],
            "opened": "2026-11-18T10:00:00Z"
        })
    }

    /// prep at its cap: three runs of three, all done.
    fn prep_at_its_cap() -> PatchView {
        let runs = [
            run("p1/prep#1", "done", Some("success"), 1),
            run("p1/prep#2", "done", Some("success"), 2),
            run("p1/prep#3", "done", Some("success"), 3),
        ];
        let mut view = ship_view();
        view.steps[0] = serde_json::from_value(step("prep", "agent", &runs)).expect("step");
        view
    }

    #[test]
    fn a_step_with_an_open_cap_ask_is_needs_you() {
        let view = with(&prep_at_its_cap(), "asks", json!([ask("cap", "p1/prep#3")]));

        let steps = step_marks(&view);

        assert_eq!((steps[0].runs_used, steps[0].max_runs), (3, 3));
        assert_eq!(steps[0].count_tone, Tone::NeedsYou);
        assert_eq!(steps[0].led, Tone::Running);
        assert_ne!(steps[1].count_tone, Tone::NeedsYou);
    }

    #[test]
    fn a_finished_step_at_its_cap_is_not_amber() {
        let steps = step_marks(&prep_at_its_cap());

        assert_eq!((steps[0].runs_used, steps[0].max_runs), (3, 3));
        assert_eq!(steps[0].count_tone, Tone::Quiet);
    }

    #[test]
    fn an_ask_that_is_not_the_steps_cap_leaves_its_count_quiet() {
        // A `next` ask for another reason, and a cap ask on another step.
        let asks = json!([
            ask("failed(workdir)", "p1/prep#3"),
            ask("cap", "p1/build#1")
        ]);
        let view = with(&prep_at_its_cap(), "asks", asks);

        let steps = step_marks(&view);

        assert_eq!(steps[0].count_tone, Tone::Quiet);
        assert_eq!(steps[1].count_tone, Tone::NeedsYou);
    }

    #[test]
    fn a_session_phase_shows_no_graph() {
        let view = with(&ship_view(), "graph", Value::Null);

        assert_eq!(page_graph(&view), PageGraph::Session);
    }

    // qa: lay_out over odd graphs a workflow file can hold.

    pub(crate) fn graph_view(steps: &[&str], edges: &[(u32, &str, &str)]) -> PatchView {
        let steps: Vec<Value> = steps.iter().map(|id| step(id, "agent", &[])).collect();
        let edges: Vec<Value> = edges
            .iter()
            .map(|(id, from, to)| edge(*id, from, to, None))
            .collect();
        with(
            &with(&ship_view(), "steps", json!(steps)),
            "graph",
            json!({"edges": edges}),
        )
    }

    fn check_layers(view: &PatchView) {
        let layout = lay_out(view);
        assert_eq!(
            layout.places.len(),
            view.steps.len(),
            "every step has a place"
        );
        for edge in &view.graph.as_ref().expect("a graph").edges {
            let (Some(from), Some(to)) = (layout.place(&edge.from), layout.place(&edge.to)) else {
                continue;
            };
            if !layout.back.contains(&edge.id) {
                assert!(
                    to.layer > from.layer,
                    "forward edge {:?} goes right",
                    edge.id
                );
            }
        }
        assert_eq!(lay_out(view), layout, "the layout is deterministic");
    }

    #[test]
    fn a_cycle_with_no_root_still_lays_out() {
        let view = graph_view(
            &["a", "b", "c"],
            &[(0, "a", "b"), (1, "b", "c"), (2, "c", "a")],
        );
        check_layers(&view);
        assert_eq!(lay_out(&view).back, BTreeSet::from([EdgeId::new(2)]));
    }

    #[test]
    fn an_edge_to_a_step_the_view_lacks_is_left_out() {
        let view = graph_view(&["a", "b"], &[(0, "a", "b"), (1, "b", "gone")]);
        check_layers(&view);
        assert_eq!(edge_marks(&view).len(), 2);
        assert!(lay_out(&view).back.is_empty());
    }

    #[test]
    fn a_self_loop_is_a_back_edge() {
        let view = graph_view(&["a", "b"], &[(0, "a", "b"), (1, "b", "b")]);
        check_layers(&view);
        assert_eq!(lay_out(&view).back, BTreeSet::from([EdgeId::new(1)]));
    }

    #[test]
    fn every_ring_and_chord_lays_out_forward() {
        // Rings of 2..6 steps with each chord i → j: every shape of loop and skip.
        let names = ["a", "b", "c", "d", "e", "f"];
        for size in 2..=names.len() {
            for from in 0..size {
                for to in 0..size {
                    let mut edges: Vec<(u32, &str, &str)> = (0..size)
                        .map(|i| (i as u32, names[i], names[(i + 1) % size]))
                        .collect();
                    edges.push((size as u32, names[from], names[to]));
                    check_layers(&graph_view(&names[..size], &edges));
                }
            }
        }
    }

    #[test]
    fn a_layout_for_a_step_the_view_lacks_changes_nothing() {
        let mut json = serde_json::to_value(ship_view()).expect("json");
        json["graph"]["layout"] = json!({"gone": [900, 900]});
        let view: PatchView = serde_json::from_value(json).expect("a patch view");

        assert_eq!(lay_out(&view), lay_out(&ship_view()));
    }

    #[test]
    fn edges_taken_in_order_mark_only_the_last_latest() {
        let view = with(
            &ship_view(),
            "edges_taken",
            json!([
                {"id": 0, "from": "prep", "to": "build"},
                {"id": 1, "from": "build", "to": "inspect"},
            ]),
        );
        let marks = edge_marks(&view);
        let latest: Vec<u32> = marks
            .iter()
            .filter(|m| m.latest)
            .map(|m| m.id.get())
            .collect();
        assert_eq!(latest, [1]);
        assert_eq!((marks[0].taken, marks[1].taken), (1, 1));
    }

    #[test]
    fn a_failed_last_run_lights_the_step_failed_and_no_run_is_quiet() {
        let mut view = ship_view();
        view.steps[1] = serde_json::from_value(step(
            "build",
            "agent",
            &[
                run("p1/build#1", "done", Some("success"), 1),
                run("p1/build#2", "done", Some("fail"), 2),
            ],
        ))
        .expect("step");

        let steps = step_marks(&view);

        assert_eq!(steps[1].led, Tone::Failed);
        assert_eq!(steps[1].count_tone, Tone::Quiet);
        assert_eq!(steps[0].led, Tone::Quiet);
        assert_eq!(steps[0].runs_used, 0);
    }
}
