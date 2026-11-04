//! The patch page's workflow graph as data: where steps sit, how edges are
//! drawn, what each step's count says. Pure functions over a `PatchView`, so
//! tests need no window.

use std::collections::BTreeSet;

use pb_proto::{EdgeId, Outcome, PatchView, StepId, StepKind};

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
}

impl GraphLayout {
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
}

impl EdgeMark {
    /// `×N` when a loop took the edge more than once.
    pub(crate) fn count_label(&self) -> Option<String> {
        todo!()
    }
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
    /// The colour of `runs n/max`: amber at the cap, where only a person goes on.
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

/// Where each step sits: `[layout]` when present, else layers from the start.
pub(crate) fn lay_out(view: &PatchView) -> GraphLayout {
    let _ = view;
    todo!()
}

/// Per-edge drawing facts.
pub(crate) fn edge_marks(view: &PatchView) -> Vec<EdgeMark> {
    let _ = view;
    todo!()
}

/// Per-step drawing facts.
pub(crate) fn step_marks(view: &PatchView) -> Vec<StepMark> {
    let _ = view;
    todo!()
}

/// What the graph panel shows for `view`.
pub(crate) fn page_graph(view: &PatchView) -> PageGraph {
    let _ = view;
    todo!()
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
        assert_eq!(looped.count_label().as_deref(), Some("×2"));
        assert!(looped.latest && looped.back);
        assert_eq!(marks[2].count_label(), None);
        assert!(!marks[2].latest);
        assert_eq!(marks[0].taken, 0);
    }

    #[test]
    fn a_step_at_its_cap_is_needs_you() {
        let runs = [
            run("p1/prep#1", "done", Some("success"), 1),
            run("p1/prep#2", "done", Some("success"), 2),
            run("p1/prep#3", "live", None, 3),
        ];
        let mut view = ship_view();
        view.steps[0] = serde_json::from_value(step("prep", "agent", &runs)).expect("step");

        let steps = step_marks(&view);

        assert_eq!((steps[0].runs_used, steps[0].max_runs), (3, 3));
        assert_eq!(steps[0].count_tone, Tone::NeedsYou);
        assert_eq!(steps[0].led, Tone::Running);
        assert_ne!(steps[1].count_tone, Tone::NeedsYou);
    }

    #[test]
    fn a_session_phase_shows_no_graph() {
        let view = with(&ship_view(), "graph", Value::Null);

        assert_eq!(page_graph(&view), PageGraph::Session);
    }
}
