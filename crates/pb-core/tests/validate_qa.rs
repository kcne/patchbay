//! Edge cases for validating a workflow into diagnostics (#45, qa).

use pb_core::{
    CustomOutcome, Diagnostic, DiagnosticId, Outcome, Severity, StepId, ValidWorkflow, Workflow,
    WorkflowId,
};

const FANOUT: &str = include_str!("fixtures/fanout.toml");

fn step_id(id: &str) -> StepId {
    match StepId::new(id) {
        Ok(id) => id,
        Err(error) => panic!("bad step id `{id}`: {error}"),
    }
}

fn parse(text: &str) -> Workflow {
    let id = match WorkflowId::new("qa") {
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
        Err(diagnostics) => panic!("expected Ok, got {diagnostics:#?}\n{text}"),
    }
}

fn invalid(text: &str) -> Vec<Diagnostic> {
    match parse(text).validate() {
        Ok(valid) => panic!("expected Err, got {:#?}\n{text}", valid.diagnostics()),
        Err(diagnostics) => diagnostics,
    }
}

fn ids(diagnostics: &[Diagnostic], id: DiagnosticId) -> Vec<Option<String>> {
    diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.id == id)
        .map(|diagnostic| {
            diagnostic
                .step
                .as_ref()
                .map(|step| step.as_str().to_string())
        })
        .collect()
}

fn header(start: &str) -> String {
    format!("name = \"qa\"\nstart = \"{start}\"\n")
}

fn shell(id: &str, command: &str) -> String {
    format!("\n[[step]]\nid = \"{id}\"\nkind = \"shell\"\ncommand = \"{command}\"\n")
}

fn agent(id: &str) -> String {
    format!("\n[[step]]\nid = \"{id}\"\nkind = \"agent\"\nharness = \"claude-code\"\n")
}

/// An agent step with a human review.
fn reviewed(id: &str) -> String {
    format!(
        "\n[[step]]\nid = \"{id}\"\nkind = \"agent\"\nharness = \"claude-code\"\nreview = {{ by = \"human\" }}\n"
    )
}

fn route(id: &str) -> String {
    format!("\n[[step]]\nid = \"{id}\"\nkind = \"route\"\nharness = \"claude-code\"\n")
}

fn reviewed_route(id: &str) -> String {
    format!("{}review = {{ by = \"human\" }}\n", route(id))
}

fn edge(from: &str, to: &str) -> String {
    format!("\n[[edge]]\nfrom = \"{from}\"\nto = \"{to}\"\n")
}

fn edge_on(from: &str, to: &str, on: &str) -> String {
    format!("\n[[edge]]\nfrom = \"{from}\"\nto = \"{to}\"\non = \"{on}\"\n")
}

#[test]
fn empty_workflow_is_missing_start() {
    let text = header("a");

    let diagnostics = invalid(&text);

    assert_eq!(ids(&diagnostics, DiagnosticId::MissingStart), vec![None]);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
}

#[test]
fn shape_errors_are_all_reported_together() {
    let text = [
        header("nope"),
        shell("a", "true"),
        shell("a", "true"),
        edge("a", "ghost"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(ids(&diagnostics, DiagnosticId::MissingStart), vec![None]);
    assert_eq!(
        ids(&diagnostics, DiagnosticId::DuplicateStep),
        vec![Some("a".to_string())]
    );
    assert_eq!(
        ids(&diagnostics, DiagnosticId::UnknownStep),
        vec![Some("a".to_string())]
    );
}

#[test]
fn shape_error_skips_graph_rules() {
    // `lost` is unreachable and the edge into `ghost` is unknown: only the
    // shape error is reported.
    let text = [
        header("a"),
        shell("a", "true"),
        shell("lost", "true"),
        edge("a", "ghost"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert!(ids(&diagnostics, DiagnosticId::Unreachable).is_empty());
    assert!(ids(&diagnostics, DiagnosticId::UnroutedOutcome).is_empty());
    assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
}

#[test]
fn duplicate_three_times_is_one_diagnostic() {
    let text = [
        header("a"),
        shell("a", "true"),
        shell("a", "true"),
        shell("a", "true"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(ids(&diagnostics, DiagnosticId::DuplicateStep).len(), 1);
}

#[test]
fn reviewed_route_edge_on_fail_is_outcome_not_for_kind() {
    // A review adds `changes`, never `fail`, to a route step's outcomes.
    let text = [
        header("r"),
        reviewed_route("r"),
        shell("x", "true"),
        edge_on("r", "x", "fail"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::OutcomeNotForKind),
        vec![Some("r".to_string())]
    );
}

#[test]
fn agent_edge_on_custom_outcome_is_outcome_not_for_kind() {
    let text = [
        header("a"),
        agent("a"),
        shell("x", "true"),
        edge_on("a", "x", "small"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::OutcomeNotForKind),
        vec![Some("a".to_string())]
    );
}

#[test]
fn route_edge_on_success_is_outcome_not_for_kind() {
    let text = [
        header("r"),
        route("r"),
        shell("x", "true"),
        shell("y", "true"),
        edge_on("r", "x", "success"),
        edge_on("r", "y", "small"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::OutcomeNotForKind),
        vec![Some("r".to_string())]
    );
}

#[test]
fn route_with_two_custom_outs_is_valid() {
    let text = [
        header("r"),
        route("r"),
        shell("x", "true"),
        shell("y", "true"),
        edge_on("r", "x", "small"),
        edge_on("r", "y", "large"),
    ]
    .concat();

    let valid = valid(&text);

    // A route step never ends with fail, and its custom outcomes are exactly
    // its edges, so it gets no UnroutedOutcome.
    assert!(
        !valid
            .diagnostics()
            .iter()
            .any(|d| d.id == DiagnosticId::UnroutedOutcome && d.step == Some(step_id("r")))
    );
}

#[test]
fn route_with_no_outs_is_error() {
    let text = [header("a"), shell("a", "true"), route("r"), edge("a", "r")].concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::RouteNeedsTwoOuts),
        vec![Some("r".to_string())]
    );
}

#[test]
fn self_loop_needs_no_cap() {
    // Every step has a run cap, so any loop is finite (D22).
    let text = [
        header("a"),
        agent("a"),
        shell("b", "true"),
        edge("a", "b"),
        edge_on("a", "a", "fail"),
    ]
    .concat();

    let valid = valid(&text);

    assert!(valid.diagnostics().is_empty(), "{:#?}", valid.diagnostics());
}

#[test]
fn cycle_off_the_start_path_is_only_unreachable() {
    let text = [
        header("a"),
        shell("a", "true"),
        shell("p", "true"),
        shell("q", "true"),
        edge("p", "q"),
        edge("q", "p"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::Unreachable),
        vec![Some("p".to_string()), Some("q".to_string())]
    );
    assert_eq!(diagnostics.len(), 2, "{diagnostics:#?}");
}

#[test]
fn single_step_is_valid_and_its_own_end() {
    let text = [header("a"), shell("a", "true")].concat();

    let valid = valid(&text);

    // No edges out: an end on every outcome, so nothing is unrouted (D36).
    assert!(valid.diagnostics().is_empty(), "{:#?}", valid.diagnostics());
}

#[test]
fn unrouted_fail_is_still_no_end() {
    // Every reachable step has an edge out; an unrouted fail doesn't count
    // as an end.
    let text = [
        header("impl"),
        agent("impl"),
        reviewed("r"),
        edge("impl", "r"),
        edge_on("r", "impl", "changes"),
        edge_on("r", "impl", "success"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(ids(&diagnostics, DiagnosticId::NoEnd), vec![None]);
}

#[test]
fn err_is_sorted_by_severity_and_keeps_warnings() {
    // `lost` is unreachable (error); `pr` ships unreviewed (warning); `pr`
    // has no fail edge (info).
    let text = [
        header("pr"),
        shell("pr", "gh pr create --fill"),
        shell("done", "true"),
        shell("lost", "true"),
        edge("pr", "done"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::ShipWithoutReview),
        vec![Some("pr".to_string())]
    );
    assert_eq!(
        ids(&diagnostics, DiagnosticId::UnroutedOutcome),
        vec![Some("pr".to_string())]
    );
    let severities: Vec<Severity> = diagnostics.iter().map(|d| d.severity).collect();
    let mut sorted = severities.clone();
    sorted.sort();
    assert_eq!(severities, sorted);
    assert_eq!(severities.first(), Some(&Severity::Error));
}

#[test]
fn ship_as_start_step_is_warning() {
    let text = [header("pr"), shell("pr", "git push origin HEAD")].concat();

    let valid = valid(&text);

    assert_eq!(
        ids(valid.diagnostics(), DiagnosticId::ShipWithoutReview),
        vec![Some("pr".to_string())]
    );
}

#[test]
fn reviewed_start_step_covers_every_ship() {
    let text = [
        header("r"),
        reviewed("r"),
        shell("pr", "gh pr merge --squash"),
        edge("r", "pr"),
    ]
    .concat();

    let valid = valid(&text);

    assert!(ids(valid.diagnostics(), DiagnosticId::ShipWithoutReview).is_empty());
}

#[test]
fn gh_pr_merge_and_git_push_ship() {
    let text = [
        header("a"),
        shell("a", "gh pr merge --auto"),
        shell("b", "git push --force-with-lease"),
        shell("c", "git status"),
        edge("a", "b"),
        edge("b", "c"),
    ]
    .concat();

    let valid = valid(&text);

    assert_eq!(
        ids(valid.diagnostics(), DiagnosticId::ShipWithoutReview),
        vec![Some("a".to_string()), Some("b".to_string())]
    );
}

#[test]
fn ship_behind_reviewed_step_reached_again_by_a_loop_is_not_warned() {
    // impl → review → pr → done; pr's fail goes back to impl. Every path into pr
    // still passes review.
    let text = [
        header("impl"),
        agent("impl"),
        reviewed("r"),
        shell("pr", "gh pr create --fill"),
        shell("done", "true"),
        edge("impl", "r"),
        edge("r", "pr"),
        edge_on("r", "impl", "changes"),
        edge_on("pr", "impl", "fail"),
        edge("pr", "done"),
    ]
    .concat();

    let valid = valid(&text);

    assert!(ids(valid.diagnostics(), DiagnosticId::ShipWithoutReview).is_empty());
}

#[test]
fn ship_reached_by_a_fail_edge_around_reviewed_step_is_warned() {
    let text = [
        header("impl"),
        agent("impl"),
        reviewed("r"),
        shell("pr", "gh pr create --fill"),
        edge("impl", "r"),
        edge("r", "pr"),
        edge_on("impl", "pr", "fail"),
    ]
    .concat();

    let valid = valid(&text);

    assert_eq!(
        ids(valid.diagnostics(), DiagnosticId::ShipWithoutReview),
        vec![Some("pr".to_string())]
    );
}

#[test]
fn fanout_fixture_infos_name_every_step_that_can_fail() {
    let valid = valid(FANOUT);

    // `parts` has no edges out: an end on every outcome.
    assert_eq!(
        ids(valid.diagnostics(), DiagnosticId::UnroutedOutcome),
        vec![Some("plan".to_string()), Some("takes".to_string())]
    );
    assert!(
        valid
            .diagnostics()
            .iter()
            .all(|d| d.severity == Severity::Info)
    );
}

#[test]
fn outgoing_resolves_default_custom_and_missing_outcomes() {
    let text = [
        header("a"),
        agent("a"),
        reviewed("r"),
        route("ro"),
        shell("x", "true"),
        shell("y", "true"),
        edge("a", "r"),
        edge("r", "ro"),
        edge_on("r", "a", "changes"),
        edge_on("ro", "x", "small"),
        edge_on("ro", "y", "large"),
    ]
    .concat();
    let small = match CustomOutcome::new("small") {
        Ok(on) => Outcome::Custom(on),
        Err(error) => panic!("{error}"),
    };

    let valid = valid(&text);

    let to = |step: &str, outcome: &Outcome| {
        valid
            .outgoing(&step_id(step), outcome)
            .map(|edge| edge.to.as_str().to_string())
    };
    assert_eq!(to("a", &Outcome::Success), Some("r".to_string()));
    assert_eq!(to("a", &Outcome::Fail), None);
    assert_eq!(to("r", &Outcome::Success), Some("ro".to_string()));
    assert_eq!(to("r", &Outcome::Changes), Some("a".to_string()));
    assert_eq!(to("r", &Outcome::Fail), None);
    assert_eq!(to("ro", &small), Some("x".to_string()));
    assert_eq!(to("x", &Outcome::Success), None);
    assert_eq!(to("nowhere", &Outcome::Success), None);
}

#[test]
fn outgoing_matches_an_explicit_default_outcome() {
    let text = [
        header("a"),
        agent("a"),
        shell("b", "true"),
        edge_on("a", "b", "success"),
    ]
    .concat();

    let valid = valid(&text);

    assert!(valid.outgoing(&step_id("a"), &Outcome::Success).is_some());
}

#[test]
fn valid_workflow_keeps_the_workflow_unchanged() {
    let workflow = parse(FANOUT);

    let valid = match workflow.clone().validate() {
        Ok(valid) => valid,
        Err(diagnostics) => panic!("{diagnostics:#?}"),
    };

    assert_eq!(valid.workflow(), &workflow);
    assert_eq!(valid.workflow().fingerprint(), workflow.fingerprint());
}
