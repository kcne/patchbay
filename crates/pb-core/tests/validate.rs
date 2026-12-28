//! Acceptance tests for validating a workflow into diagnostics (#45), with
//! reviews and joins (#139) and edge sessions (#168).

use std::collections::{BTreeSet, VecDeque};
use std::num::NonZeroU32;

use pb_core::{
    AgentStep, CustomOutcome, Diagnostic, DiagnosticId, Edge, EdgeSession, FanoutMode, FanoutStep,
    HarnessId, Join, Layout, MergeBy, Outcome, Picker, Review, ReviewScope, Reviewer, RouteStep,
    Severity, ShellStep, Step, StepId, StepMode, ValidWorkflow, Workflow, WorkflowId,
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

const FANOUT_JOIN: &str = r#"
name = "x"
start = "fan"

[[step]]
id = "fan"
kind = "fanout"
mode = "MODE"
count = 2
join = JOIN
"#;

#[test]
fn fanout_join_must_match_mode() {
    let fanout = |mode: &str, join: &str| FANOUT_JOIN.replace("MODE", mode).replace("JOIN", join);

    let takes_merged = invalid(&fanout("takes", r#"{ merge = "git" }"#));
    let parts_picked = invalid(&fanout("parts", r#"{ pick = "human" }"#));
    let takes_picked = valid(&fanout("takes", r#"{ pick = "human" }"#));
    let parts_merged = valid(&fanout("parts", r#"{ merge = "handoffs" }"#));

    assert!(has(
        &takes_merged,
        DiagnosticId::JoinNotForMode,
        Severity::Error,
        Some("fan")
    ));
    assert!(has(
        &parts_picked,
        DiagnosticId::JoinNotForMode,
        Severity::Error,
        Some("fan")
    ));
    assert!(!has_id(
        takes_picked.diagnostics(),
        DiagnosticId::JoinNotForMode
    ));
    assert!(!has_id(
        parts_merged.diagnostics(),
        DiagnosticId::JoinNotForMode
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
    // plan → check (reviewed) → pr, but plan's fail edge goes around check.
    let around = format!(
        "{SHIP}
[[step]]
id = \"check\"
kind = \"agent\"
harness = \"codex\"
review = {{ by = \"human\" }}

[[edge]]
from = \"plan\"
to = \"check\"

[[edge]]
from = \"check\"
to = \"pr\"

[[edge]]
from = \"plan\"
to = \"pr\"
on = \"fail\"
"
    );

    let direct = valid(&direct);
    let around = valid(&around);

    assert!(has(
        direct.diagnostics(),
        DiagnosticId::ShipWithoutReview,
        Severity::Warning,
        Some("pr")
    ));
    assert!(has(
        around.diagnostics(),
        DiagnosticId::ShipWithoutReview,
        Severity::Warning,
        Some("pr")
    ));
}

/// SHIP with `plan` set to `review`, and plan → pr.
fn ship_after_review(review: &str) -> String {
    let plan = "harness = \"claude-code\"\n";
    let reviewed = SHIP.replacen(plan, &format!("{plan}review = {review}\n"), 1);
    format!("{reviewed}\n[[edge]]\nfrom = \"plan\"\nto = \"pr\"\n")
}

#[test]
fn ship_without_review_is_silent_after_a_reviewed_step() {
    let reviewed = valid(&ship_after_review(r#"{ by = "human" }"#));
    let unreviewed = valid(&format!("{SHIP}\n[[edge]]\nfrom = \"plan\"\nto = \"pr\"\n"));

    assert!(!has_id(
        reviewed.diagnostics(),
        DiagnosticId::ShipWithoutReview
    ));
    assert!(has(
        unreviewed.diagnostics(),
        DiagnosticId::ShipWithoutReview,
        Severity::Warning,
        Some("pr")
    ));
}

#[test]
fn judge_review_silences_ship_without_review() {
    let text = ship_after_review(r#"{ by = "judge", judge = { harness = "codex" } }"#);

    let valid = valid(&text);

    assert!(!has_id(
        valid.diagnostics(),
        DiagnosticId::ShipWithoutReview
    ));
}

#[test]
fn ship_review_on_the_shipping_step_itself_still_warns() {
    // pr's own review comes after it already pushed.
    let text = format!(
        "{}\nreview = {{ by = \"human\" }}\n\n[[edge]]\nfrom = \"plan\"\nto = \"pr\"\n",
        SHIP.trim_end()
    );

    let valid = valid(&text);

    assert!(has(
        valid.diagnostics(),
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
fn unrouted_outcome_names_changes_on_reviewed_step() {
    let text = r#"
name = "x"
start = "a"

[[step]]
id = "a"
kind = "agent"
harness = "claude-code"
review = { by = "human" }

[[step]]
id = "b"
kind = "shell"
command = "true"

[[step]]
id = "c"
kind = "shell"
command = "true"

[[edge]]
from = "a"
to = "b"

[[edge]]
from = "b"
to = "c"
"#;

    let valid = valid(text);

    let unrouted: Vec<(String, String)> = valid
        .diagnostics()
        .iter()
        .filter(|d| d.id == DiagnosticId::UnroutedOutcome)
        .map(|d| {
            assert_eq!(d.severity, Severity::Info);
            let step = d.step.as_ref().map(StepId::as_str).unwrap_or_default();
            let outcome = ["changes", "fail", "success"]
                .into_iter()
                .find(|on| d.message.contains(on))
                .unwrap_or_default();
            (step.to_string(), outcome.to_string())
        })
        .collect();
    assert_eq!(
        unrouted,
        vec![
            ("a".to_string(), "fail".to_string()),
            ("a".to_string(), "changes".to_string()),
            ("b".to_string(), "fail".to_string()),
        ]
    );
}

#[test]
fn reviewed_step_can_end_with_changes() {
    let text = r#"
name = "x"
start = "a"

[[step]]
id = "a"
kind = "agent"
harness = "claude-code"
review = { by = "human" }

[[step]]
id = "b"
kind = "shell"
command = "true"

[[edge]]
from = "a"
to = "b"

[[edge]]
from = "a"
to = "a"
on = "changes"
"#;

    let valid = valid(text);

    let a = valid.workflow().step(&step_id("a"));
    assert_eq!(a.map(|a| a.can_end_with(&Outcome::Changes)), Some(true));
    assert_eq!(
        valid
            .outgoing(&step_id("a"), &Outcome::Changes)
            .map(|edge| &edge.to),
        Some(&step_id("a"))
    );
}

#[test]
fn changes_edge_on_unreviewed_step_is_outcome_not_for_kind() {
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
from = "a"
to = "a"
on = "changes"
"#;

    let diagnostics = invalid(text);

    assert!(has(
        &diagnostics,
        DiagnosticId::OutcomeNotForKind,
        Severity::Error,
        Some("a")
    ));
    let a = parse(text);
    assert_eq!(
        a.step(&step_id("a"))
            .map(|a| a.can_end_with(&Outcome::Changes)),
        Some(false)
    );
}

#[test]
fn reviewed_route_step_may_route_changes() {
    let reviewed = ROUTE_ONE_OUT.replace(
        "harness = \"claude-code\"\n",
        "harness = \"claude-code\"\nreview = { by = \"human\" }\n",
    );
    let changes = "\n[[edge]]\nfrom = \"r\"\nto = \"r\"\non = \"changes\"\n";
    let two_routes = format!(
        "{reviewed}{changes}\n[[step]]\nid = \"b\"\nkind = \"shell\"\ncommand = \"true\"\n\n[[edge]]\nfrom = \"r\"\nto = \"b\"\non = \"large\"\n"
    );
    let one_route = format!("{reviewed}{changes}");

    let two_routes = valid(&two_routes);
    let one_route = invalid(&one_route);

    assert!(!has_id(
        two_routes.diagnostics(),
        DiagnosticId::RouteEdgeWithoutOutcome
    ));
    assert!(has(
        &one_route,
        DiagnosticId::RouteNeedsTwoOuts,
        Severity::Error,
        Some("r")
    ));
    assert!(!has_id(&one_route, DiagnosticId::RouteEdgeWithoutOutcome));
}

#[test]
fn feature_and_fanout_fixtures_are_valid() {
    let feature = valid(FEATURE);
    let fanout = valid(FANOUT);

    let changes = feature.outgoing(&step_id("tc"), &Outcome::Changes);
    assert_eq!(changes.map(|edge| &edge.to), Some(&step_id("impl")));
    let success = feature.outgoing(&step_id("tc"), &Outcome::Success);
    assert_eq!(success.map(|edge| &edge.to), Some(&step_id("pr")));
    assert!(!has_id(
        feature.diagnostics(),
        DiagnosticId::ShipWithoutReview
    ));
    assert!(
        fanout
            .diagnostics()
            .iter()
            .all(|d| d.severity == Severity::Info)
    );
}

// #168: edge sessions.

#[test]
fn continue_into_a_fanout_step_is_an_error() {
    let text = r#"
name = "x"
start = "a"

[[step]]
id = "a"
kind = "agent"
harness = "claude-code"

[[step]]
id = "f"
kind = "fanout"
mode = "takes"
lanes = [{ harness = "codex" }]
join = { pick = "human" }

[[edge]]
from = "a"
to = "f"
session = "continue"
"#;

    let diagnostics = invalid(text);

    assert!(
        has(
            &diagnostics,
            DiagnosticId::ContinueNeedsSession,
            Severity::Error,
            Some("f")
        ),
        "{diagnostics:#?}"
    );
}

const CONTINUE_BEFORE_RUN: &str = r#"
name = "x"
start = "plan"

[[step]]
id = "plan"
kind = "agent"
harness = "claude-code"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"

[[edge]]
from = "plan"
to = "impl"
session = "continue"
"#;

const CONTINUE_AFTER_RUN: &str = r#"
name = "x"
start = "plan"

[[step]]
id = "plan"
kind = "agent"
harness = "claude-code"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"

[[step]]
id = "tc"
kind = "shell"
command = "pnpm tsc"

[[step]]
id = "pr"
kind = "shell"
command = "true"

[[edge]]
from = "plan"
to = "impl"

[[edge]]
from = "impl"
to = "tc"

[[edge]]
from = "tc"
to = "pr"

[[edge]]
from = "tc"
to = "impl"
on = "fail"
session = "continue"
"#;

const CONTINUE_SELF_LOOP: &str = r#"
name = "x"
start = "plan"

[[step]]
id = "plan"
kind = "agent"
harness = "claude-code"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"

[[step]]
id = "pr"
kind = "shell"
command = "true"

[[edge]]
from = "plan"
to = "impl"

[[edge]]
from = "impl"
to = "impl"
on = "fail"
session = "continue"

[[edge]]
from = "impl"
to = "pr"
"#;

#[test]
fn continue_before_the_step_ran_warns() {
    let before = valid(CONTINUE_BEFORE_RUN);
    let after = valid(CONTINUE_AFTER_RUN);
    let self_loop = valid(CONTINUE_SELF_LOOP);

    assert!(
        has(
            before.diagnostics(),
            DiagnosticId::ContinueBeforeRun,
            Severity::Warning,
            Some("impl")
        ),
        "{:#?}",
        before.diagnostics()
    );
    assert!(
        before
            .diagnostics()
            .iter()
            .any(|d| d.id == DiagnosticId::ContinueBeforeRun && d.message.contains("plan → impl")),
        "{:#?}",
        before.diagnostics()
    );
    assert!(!has_id(
        after.diagnostics(),
        DiagnosticId::ContinueBeforeRun
    ));
    assert!(!has_id(
        self_loop.diagnostics(),
        DiagnosticId::ContinueBeforeRun
    ));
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
            skill: None,
            prompt: None,
            handoff: None,
            devices: None,
            permissions: None,
            mode: StepMode::Headless,
            max_runs: None,
            review: None,
        })
    } else {
        Step::Shell(ShellStep {
            id,
            label: None,
            command: "true".to_string(),
            max_runs: None,
            review: None,
        })
    }
}

/// A workflow of agent and shell steps `s0..`, starting at `s0`, with the
/// given edges.
fn workflow(kinds: &[bool], edges: &[(usize, usize, bool)]) -> Workflow {
    let id = match WorkflowId::new("prop") {
        Ok(id) => id,
        Err(error) => panic!("{error}"),
    };
    Workflow {
        id,
        name: "prop".to_string(),
        start: step_id("s0"),
        max_runs: None,
        max_phases: None,
        conductor: None,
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
                label: None,
                session: EdgeSession::Fresh,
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

/// One step of any kind, as the `validation_never_panics` generator draws it:
/// kind, run cap, review (0 none, 1 human, 2 judge), fan-out mode and join.
type AnyStep = (u8, Option<u32>, u8, bool, bool);

/// An edge's `on`: none, a built-in outcome, or one of two custom ones.
fn any_on(pick: u8) -> Option<Outcome> {
    let custom = |name: &str| CustomOutcome::new(name).ok().map(Outcome::Custom);
    match pick % 6 {
        0 => None,
        1 => Some(Outcome::Success),
        2 => Some(Outcome::Fail),
        3 => Some(Outcome::Changes),
        4 => custom("small"),
        _ => custom("large"),
    }
}

fn any_step(index: usize, (kind, max_runs, review, takes, picked): AnyStep) -> Step {
    let id = step_id(&format!("s{index}"));
    let max_runs = max_runs.and_then(NonZeroU32::new);
    let lane = || pb_core::LaneSpec {
        harness: harness(),
        model: None,
    };
    let review = match review % 3 {
        0 => None,
        by => Some(Review {
            by: if by == 1 {
                Reviewer::Human
            } else {
                Reviewer::Judge(lane())
            },
            rounds: Some(NonZeroU32::MIN),
            scope: ReviewScope::Run,
        }),
    };
    match kind % 4 {
        0 => Step::Agent(AgentStep {
            id,
            label: None,
            harness: harness(),
            model: None,
            effort: None,
            skill: None,
            prompt: None,
            handoff: None,
            devices: None,
            permissions: None,
            mode: StepMode::Headless,
            max_runs,
            review,
        }),
        1 => Step::Shell(ShellStep {
            id,
            label: None,
            command: "git push".to_string(),
            max_runs,
            review,
        }),
        2 => Step::Route(RouteStep {
            id,
            label: None,
            harness: harness(),
            model: None,
            effort: None,
            skill: None,
            prompt: None,
            permissions: None,
            mode: StepMode::Headless,
            max_runs,
            review,
        }),
        _ => Step::Fanout(FanoutStep {
            id,
            label: None,
            mode: if takes {
                FanoutMode::Takes
            } else {
                FanoutMode::Parts
            },
            lanes: vec![lane()],
            lanes_from: None,
            count: None,
            on_lane_fail: None,
            join: if picked {
                Join::Pick {
                    picker: Picker::Human,
                }
            } else {
                Join::Merge {
                    by: MergeBy::Git,
                    on_conflict: None,
                }
            },
            max_runs,
            review,
        }),
    }
}

fn any_workflow() -> impl Strategy<Value = Workflow> {
    (1usize..=8).prop_flat_map(|count| {
        (
            prop::collection::vec(
                (
                    any::<u8>(),
                    prop::option::of(0u32..5),
                    any::<u8>(),
                    any::<bool>(),
                    any::<bool>(),
                ),
                count,
            ),
            prop::collection::vec((0..count + 1, 0..count + 1, any::<u8>()), 0..=count * 2),
            prop::option::of(0u32..5),
            0..count + 1,
        )
            .prop_map(|(steps, edges, max_runs, start)| {
                let name = |at: usize| step_id(&format!("s{at}"));
                Workflow {
                    id: WorkflowId::new("prop").unwrap_or_else(|e| panic!("{e}")),
                    name: "prop".to_string(),
                    // One past the last step names no step.
                    start: name(start),
                    max_runs: max_runs.and_then(NonZeroU32::new),
                    max_phases: None,
                    conductor: None,
                    steps: steps
                        .into_iter()
                        .enumerate()
                        .map(|(at, drawn)| any_step(at, drawn))
                        .collect(),
                    edges: edges
                        .into_iter()
                        .map(|(from, to, on)| Edge {
                            from: name(from),
                            to: name(to),
                            on: any_on(on),
                            label: None,
                            // The high bit, which `any_on` doesn't look at.
                            session: if on >= 128 {
                                EdgeSession::Continue
                            } else {
                                EdgeSession::Fresh
                            },
                        })
                        .collect(),
                    layout: Layout::default(),
                }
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
    fn validation_never_panics(workflow in any_workflow()) {
        let steps: Vec<StepId> = workflow.steps.iter().map(|step| step.id().clone()).collect();

        let result = workflow.validate();

        match result {
            Ok(valid) => {
                prop_assert!(valid.diagnostics().iter().all(|d| d.severity != Severity::Error));
                for step in &steps {
                    prop_assert!(valid.max_runs(step) >= 1);
                }
            }
            Err(diagnostics) => {
                prop_assert!(diagnostics.iter().any(|d| d.severity == Severity::Error));
            }
        }
    }
}
