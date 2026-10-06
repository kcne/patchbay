//! Acceptance tests for validating a workflow into diagnostics (#45).

use std::collections::{BTreeSet, VecDeque};

use pb_core::{
    AgentStep, Diagnostic, DiagnosticId, Edge, EdgeId, HarnessId, Layout, Outcome, Severity,
    ShellStep, Step, StepId, ValidWorkflow, Workflow, WorkflowId,
};
use proptest::prelude::*;

const FEATURE: &str = include_str!("fixtures/feature.toml");
const FANOUT: &str = include_str!("fixtures/fanout.toml");

fn step_id(id: &str) -> StepId {
    match StepId::new(id) {
        Ok(id) => id,
        Err(error) => panic!("bad step id `{id}`: {error}"),
    }
}

fn parse(text: &str) -> Workflow {
    let id = match WorkflowId::new("test") {
        Ok(id) => id,
        Err(error) => panic!("bad workflow id: {error}"),
    };
    match Workflow::from_toml(id, text) {
        Ok(workflow) => workflow,
        Err(error) => panic!("parse failed: {error}\n{text}"),
    }
}

fn valid(text: &str) -> ValidWorkflow {
    match parse(text).validate() {
        Ok(valid) => valid,
        Err(diagnostics) => panic!("expected Ok, got {diagnostics:#?}"),
    }
}

fn invalid(text: &str) -> Vec<Diagnostic> {
    match parse(text).validate() {
        Ok(valid) => panic!("expected Err, got {:#?}", valid.diagnostics()),
        Err(diagnostics) => diagnostics,
    }
}

fn has(
    diagnostics: &[Diagnostic],
    id: DiagnosticId,
    severity: Severity,
    step: Option<&str>,
) -> bool {
    diagnostics.iter().any(|diagnostic| {
        diagnostic.id == id
            && diagnostic.severity == severity
            && diagnostic.step.as_ref().map(StepId::as_str) == step
            && !diagnostic.message.is_empty()
    })
}

fn has_id(diagnostics: &[Diagnostic], id: DiagnosticId) -> bool {
    diagnostics.iter().any(|diagnostic| diagnostic.id == id)
}

#[test]
fn missing_start_is_error() {
    let text = r#"
name = "x"
start = "nope"

[[step]]
id = "a"
kind = "shell"
command = "true"
"#;

    let diagnostics = invalid(text);

    assert!(has(
        &diagnostics,
        DiagnosticId::MissingStart,
        Severity::Error,
        None
    ));
}

#[test]
fn unreachable_step_is_error() {
    let text = r#"
name = "x"
start = "a"

[[step]]
id = "a"
kind = "shell"
command = "true"

[[step]]
id = "b"
kind = "shell"
command = "true"

[[step]]
id = "lost"
kind = "shell"
command = "true"

[[edge]]
from = "a"
to = "b"
"#;

    let diagnostics = invalid(text);

    assert!(has(
        &diagnostics,
        DiagnosticId::Unreachable,
        Severity::Error,
        Some("lost")
    ));
    assert_eq!(
        diagnostics
            .iter()
            .filter(|d| d.id == DiagnosticId::Unreachable)
            .count(),
        1
    );
}

#[test]
fn loop_edge_without_loop_cap_is_error() {
    let text = r#"
name = "x"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"

[[step]]
id = "tc"
kind = "shell"
command = "true"

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "impl"
to = "tc"

[[edge]]
from = "tc"
to = "done"

[[edge]]
from = "tc"
to = "impl"
on = "fail"
"#;

    let diagnostics = invalid(text);

    assert!(has(
        &diagnostics,
        DiagnosticId::LoopWithoutCap,
        Severity::Error,
        Some("tc")
    ));
}

const ROUTE_ONE_OUT: &str = r#"
name = "x"
start = "r"

[[step]]
id = "r"
kind = "route"
harness = "claude-code"

[[step]]
id = "a"
kind = "shell"
command = "true"

[[edge]]
from = "r"
to = "a"
on = "small"
"#;

#[test]
fn route_with_one_out_is_error() {
    let unnamed = format!(
        "{ROUTE_ONE_OUT}
[[step]]
id = \"b\"
kind = \"shell\"
command = \"true\"

[[edge]]
from = \"r\"
to = \"b\"
"
    );

    let one_out = invalid(ROUTE_ONE_OUT);
    let without_outcome = invalid(&unnamed);

    assert!(has(
        &one_out,
        DiagnosticId::RouteNeedsTwoOuts,
        Severity::Error,
        Some("r")
    ));
    assert!(has(
        &without_outcome,
        DiagnosticId::RouteEdgeWithoutOutcome,
        Severity::Error,
        Some("r")
    ));
    assert!(!has_id(&without_outcome, DiagnosticId::RouteNeedsTwoOuts));
}

#[test]
fn fanout_without_pick_or_merge_is_error() {
    let takes = r#"
name = "x"
start = "takes"

[[step]]
id = "takes"
kind = "fanout"
mode = "takes"
lanes = [{ harness = "claude-code" }, { harness = "codex" }]

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "takes"
to = "done"
"#;
    let parts_with_pick = r#"
name = "x"
start = "parts"

[[step]]
id = "parts"
kind = "fanout"
mode = "parts"
count = 2

[[step]]
id = "pick"
kind = "pick"
of = "parts"
picker = "human"

[[edge]]
from = "parts"
to = "pick"
"#;

    let unclosed = invalid(takes);
    let mismatched = invalid(parts_with_pick);

    assert!(has(
        &unclosed,
        DiagnosticId::FanoutNotClosed,
        Severity::Error,
        Some("takes")
    ));
    assert!(has(
        &mismatched,
        DiagnosticId::FanoutNotClosed,
        Severity::Error,
        Some("parts")
    ));
}

#[test]
fn no_end_is_error() {
    let text = r#"
name = "x"
start = "a"

[[step]]
id = "a"
kind = "agent"
harness = "claude-code"

[[step]]
id = "b"
kind = "shell"
command = "true"

[[edge]]
from = "a"
to = "b"

[[edge]]
from = "b"
to = "a"
loop_cap = 3
"#;

    let diagnostics = invalid(text);

    assert!(has(
        &diagnostics,
        DiagnosticId::NoEnd,
        Severity::Error,
        None
    ));
}

const SHIP: &str = r#"
name = "x"
start = "plan"

[[step]]
id = "plan"
kind = "agent"
harness = "claude-code"

[[step]]
id = "pr"
kind = "shell"
command = "gh pr create --fill"
"#;

#[test]
fn ship_without_review_is_warning() {
    let direct = format!("{SHIP}\n[[edge]]\nfrom = \"plan\"\nto = \"pr\"\n");
    let reviewed = format!(
        "{SHIP}
[[step]]
id = \"review\"
kind = \"review\"

[[edge]]
from = \"plan\"
to = \"review\"

[[edge]]
from = \"review\"
to = \"pr\"
"
    );
    let around = format!("{reviewed}\n[[edge]]\nfrom = \"plan\"\nto = \"pr\"\non = \"fail\"\n");

    let direct = valid(&direct);
    let reviewed = valid(&reviewed);
    let around = valid(&around);

    assert!(has(
        direct.diagnostics(),
        DiagnosticId::ShipWithoutReview,
        Severity::Warning,
        Some("pr")
    ));
    assert!(!has_id(
        reviewed.diagnostics(),
        DiagnosticId::ShipWithoutReview
    ));
    assert!(has(
        around.diagnostics(),
        DiagnosticId::ShipWithoutReview,
        Severity::Warning,
        Some("pr")
    ));
}

#[test]
fn unknown_step_is_error() {
    let text = r#"
name = "x"
start = "a"

[[step]]
id = "a"
kind = "shell"
command = "true"

[[edge]]
from = "a"
to = "ghost"
"#;

    let diagnostics = invalid(text);

    assert!(has(
        &diagnostics,
        DiagnosticId::UnknownStep,
        Severity::Error,
        Some("a")
    ));
}

#[test]
fn duplicate_step_is_error() {
    let text = r#"
name = "x"
start = "a"

[[step]]
id = "a"
kind = "shell"
command = "true"

[[step]]
id = "a"
kind = "shell"
command = "false"
"#;

    let diagnostics = invalid(text);

    assert!(has(
        &diagnostics,
        DiagnosticId::DuplicateStep,
        Severity::Error,
        Some("a")
    ));
}

#[test]
fn outcome_not_for_kind_is_error() {
    let text = r#"
name = "x"
start = "a"

[[step]]
id = "a"
kind = "shell"
command = "true"

[[step]]
id = "b"
kind = "shell"
command = "true"

[[edge]]
from = "a"
to = "b"
on = "approve"
"#;

    let diagnostics = invalid(text);

    assert!(has(
        &diagnostics,
        DiagnosticId::OutcomeNotForKind,
        Severity::Error,
        Some("a")
    ));
}

#[test]
fn unrouted_fail_is_info() {
    let text = r#"
name = "x"
start = "a"

[[step]]
id = "a"
kind = "agent"
harness = "claude-code"

[[step]]
id = "b"
kind = "review"

[[edge]]
from = "a"
to = "b"
"#;

    let valid = valid(text);

    assert!(has(
        valid.diagnostics(),
        DiagnosticId::UnroutedFail,
        Severity::Info,
        Some("a")
    ));
    // A review step can't fail.
    assert!(!has(
        valid.diagnostics(),
        DiagnosticId::UnroutedFail,
        Severity::Info,
        Some("b")
    ));
}

#[test]
fn merge_without_of_closes_nearest_parts() {
    let text = r#"
name = "x"
start = "parts"

[[step]]
id = "parts"
kind = "fanout"
mode = "parts"
count = 2

[[step]]
id = "merge"
kind = "merge"
merge = "git"

[[edge]]
from = "parts"
to = "merge"
"#;

    let valid = valid(text);

    assert!(!has_id(valid.diagnostics(), DiagnosticId::FanoutNotClosed));
}

#[test]
fn feature_and_fanout_fixtures_are_valid() {
    let feature = valid(FEATURE);
    let fanout = valid(FANOUT);

    let loop_edges: BTreeSet<EdgeId> = feature.loop_edges().iter().copied().collect();
    assert_eq!(loop_edges, BTreeSet::from([EdgeId::new(3), EdgeId::new(5)]));
    assert_eq!(feature.loop_edges().len(), 2);
    let approve = feature.outgoing(&step_id("review"), &Outcome::Approve);
    assert_eq!(approve.map(|edge| &edge.to), Some(&step_id("pr")));
    assert!(fanout.loop_edges().is_empty());
}

// ---- properties ----

fn harness() -> HarnessId {
    HarnessId::ClaudeCode
}

fn step(index: usize, agent: bool) -> Step {
    let id = step_id(&format!("s{index}"));
    if agent {
        Step::Agent(AgentStep {
            id,
            label: None,
            harness: harness(),
            model: None,
            effort: None,
            prompt: None,
            handoff: None,
            devices: None,
        })
    } else {
        Step::Shell(ShellStep {
            id,
            label: None,
            command: "true".to_string(),
        })
    }
}

/// A workflow of agent and shell steps `s0..`, starting at `s0`, with the
/// given edges; every edge has a loop cap.
fn workflow(kinds: &[bool], edges: &[(usize, usize, bool)]) -> Workflow {
    let id = match WorkflowId::new("prop") {
        Ok(id) => id,
        Err(error) => panic!("{error}"),
    };
    Workflow {
        id,
        name: "prop".to_string(),
        start: step_id("s0"),
        steps: kinds
            .iter()
            .enumerate()
            .map(|(index, agent)| step(index, *agent))
            .collect(),
        edges: edges
            .iter()
            .map(|(from, to, fail)| Edge {
                from: step_id(&format!("s{from}")),
                to: step_id(&format!("s{to}")),
                on: fail.then_some(Outcome::Fail),
                loop_cap: Some(2),
                label: None,
            })
            .collect(),
        layout: Layout::default(),
    }
}

/// Step indexes reachable from `from` over `edges`.
fn bfs(count: usize, edges: &[(usize, usize)], from: usize) -> BTreeSet<usize> {
    let mut seen = BTreeSet::from([from]);
    let mut queue = VecDeque::from([from]);
    while let Some(at) = queue.pop_front() {
        for (_, to) in edges.iter().filter(|(source, _)| *source == at) {
            if *to < count && seen.insert(*to) {
                queue.push_back(*to);
            }
        }
    }
    seen
}

fn random_workflow() -> impl Strategy<Value = (Vec<bool>, Vec<(usize, usize, bool)>)> {
    (1usize..=8).prop_flat_map(|count| {
        (
            prop::collection::vec(any::<bool>(), count),
            prop::collection::vec((0..count, 0..count, any::<bool>()), 0..=count * 2),
        )
    })
}

/// A chain `s0 → s1 → … → s(n-1)` plus random edges that never leave the
/// last step, so every step is reachable and the last one is an end.
fn valid_random_workflow() -> impl Strategy<Value = (Vec<bool>, Vec<(usize, usize, bool)>)> {
    (2usize..=8).prop_flat_map(|count| {
        (
            prop::collection::vec(any::<bool>(), count),
            prop::collection::vec((0..count - 1, 0..count, any::<bool>()), 0..=count * 2),
        )
            .prop_map(move |(kinds, extra)| {
                let mut edges: Vec<(usize, usize, bool)> =
                    (0..count - 1).map(|from| (from, from + 1, false)).collect();
                edges.extend(extra);
                (kinds, edges)
            })
    })
}

proptest! {
    #[test]
    fn proptest_reachability_matches_bfs((kinds, edges) in random_workflow()) {
        let plain: Vec<(usize, usize)> = edges.iter().map(|(from, to, _)| (*from, *to)).collect();
        let expected = bfs(kinds.len(), &plain, 0);

        let diagnostics = match workflow(&kinds, &edges).validate() {
            Ok(valid) => valid.diagnostics().to_vec(),
            Err(diagnostics) => diagnostics,
        };

        let unreachable: BTreeSet<String> = diagnostics
            .iter()
            .filter(|d| d.id == DiagnosticId::Unreachable)
            .filter_map(|d| d.step.as_ref().map(|step| step.as_str().to_string()))
            .collect();
        let reached: BTreeSet<usize> = (0..kinds.len())
            .filter(|index| !unreachable.contains(&format!("s{index}")))
            .collect();
        prop_assert_eq!(reached, expected);
    }

    #[test]
    fn proptest_loop_edges_close_cycles((kinds, edges) in valid_random_workflow()) {
        let valid = match workflow(&kinds, &edges).validate() {
            Ok(valid) => valid,
            Err(diagnostics) => panic!("expected Ok, got {diagnostics:#?}"),
        };

        let loops: BTreeSet<usize> = valid
            .loop_edges()
            .iter()
            .map(|edge| edge.get() as usize)
            .collect();
        let plain: Vec<(usize, usize)> = edges.iter().map(|(from, to, _)| (*from, *to)).collect();
        for index in &loops {
            let (from, to) = plain[*index];
            prop_assert!(bfs(kinds.len(), &plain, to).contains(&from));
        }
        let forward: Vec<(usize, usize)> = plain
            .iter()
            .enumerate()
            .filter(|(index, _)| !loops.contains(index))
            .map(|(_, edge)| *edge)
            .collect();
        prop_assert!(is_acyclic(kinds.len(), &forward));
    }
}

/// Kahn's algorithm: true when every node can be ordered.
fn is_acyclic(count: usize, edges: &[(usize, usize)]) -> bool {
    let mut incoming = vec![0usize; count];
    for (_, to) in edges {
        incoming[*to] += 1;
    }
    let mut ready: Vec<usize> = (0..count).filter(|node| incoming[*node] == 0).collect();
    let mut ordered = 0;
    while let Some(node) = ready.pop() {
        ordered += 1;
        for (_, to) in edges.iter().filter(|(from, _)| *from == node) {
            incoming[*to] -= 1;
            if incoming[*to] == 0 {
                ready.push(*to);
            }
        }
    }
    ordered == count
}
