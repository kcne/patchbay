//! Edge cases for validating a workflow into diagnostics (#45, qa).

use pb_core::{
    CustomOutcome, Diagnostic, DiagnosticId, EdgeId, Outcome, Severity, StepId, ValidWorkflow,
    Workflow, WorkflowId,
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

fn review(id: &str) -> String {
    format!("\n[[step]]\nid = \"{id}\"\nkind = \"review\"\n")
}

fn route(id: &str) -> String {
    format!("\n[[step]]\nid = \"{id}\"\nkind = \"route\"\nharness = \"claude-code\"\n")
}

fn fanout(id: &str, mode: &str) -> String {
    format!(
        "\n[[step]]\nid = \"{id}\"\nkind = \"fanout\"\nmode = \"{mode}\"\nlanes = [{{ harness = \"codex\" }}]\n"
    )
}

fn pick(id: &str, of: &str) -> String {
    format!("\n[[step]]\nid = \"{id}\"\nkind = \"pick\"\nof = \"{of}\"\npicker = \"human\"\n")
}

fn merge(id: &str, of: Option<&str>) -> String {
    let of = of.map(|of| format!("of = \"{of}\"\n")).unwrap_or_default();
    format!("\n[[step]]\nid = \"{id}\"\nkind = \"merge\"\n{of}merge = \"git\"\n")
}

fn edge(from: &str, to: &str) -> String {
    format!("\n[[edge]]\nfrom = \"{from}\"\nto = \"{to}\"\n")
}

fn edge_on(from: &str, to: &str, on: &str) -> String {
    format!("\n[[edge]]\nfrom = \"{from}\"\nto = \"{to}\"\non = \"{on}\"\n")
}

fn edge_capped(from: &str, to: &str, on: &str) -> String {
    format!("\n[[edge]]\nfrom = \"{from}\"\nto = \"{to}\"\non = \"{on}\"\nloop_cap = 2\n")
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
    assert!(ids(&diagnostics, DiagnosticId::UnroutedFail).is_empty());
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
fn review_edge_on_fail_is_outcome_not_for_kind() {
    let text = [
        header("r"),
        review("r"),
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

    // A route step never ends with fail, so it gets no UnroutedFail.
    assert!(
        !valid
            .diagnostics()
            .iter()
            .any(|d| d.id == DiagnosticId::UnroutedFail && d.step == Some(step_id("r")))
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
fn capped_self_loop_is_a_loop_edge() {
    let text = [
        header("a"),
        agent("a"),
        shell("b", "true"),
        edge("a", "b"),
        edge_capped("a", "a", "fail"),
    ]
    .concat();

    let valid = valid(&text);

    assert_eq!(valid.loop_edges(), &[EdgeId::new(1)]);
}

#[test]
fn uncapped_self_loop_is_error() {
    let text = [
        header("a"),
        agent("a"),
        shell("b", "true"),
        edge("a", "b"),
        edge_on("a", "a", "fail"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::LoopWithoutCap),
        vec![Some("a".to_string())]
    );
}

#[test]
fn diamond_has_no_loop_edges() {
    let text = [
        header("a"),
        agent("a"),
        shell("b", "true"),
        shell("c", "true"),
        shell("d", "true"),
        edge("a", "b"),
        edge_on("a", "c", "fail"),
        edge("b", "d"),
        edge("c", "d"),
    ]
    .concat();

    let valid = valid(&text);

    assert!(valid.loop_edges().is_empty());
}

#[test]
fn loop_edges_follow_default_outcome_before_fail_not_file_order() {
    // File order puts a's fail edge first; the DFS still takes a→b
    // (success) first, so b's loop edge is found before x's.
    let text = [
        header("a"),
        agent("a"),
        shell("x", "true"),
        shell("b", "true"),
        shell("end", "true"),
        edge_on("a", "x", "fail"),        // 0
        edge("a", "b"),                   // 1
        edge_capped("x", "a", "success"), // 2
        edge("b", "end"),                 // 3
        edge_capped("b", "a", "fail"),    // 4
    ]
    .concat();

    let valid = valid(&text);

    assert_eq!(valid.loop_edges(), &[EdgeId::new(4), EdgeId::new(2)]);
}

#[test]
fn uncapped_cycle_off_the_start_path_is_only_unreachable() {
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
    assert!(ids(&diagnostics, DiagnosticId::LoopWithoutCap).is_empty());
}

#[test]
fn single_step_is_valid_and_its_own_end() {
    let text = [header("a"), shell("a", "true")].concat();

    let valid = valid(&text);

    assert!(valid.loop_edges().is_empty());
    assert_eq!(
        ids(valid.diagnostics(), DiagnosticId::UnroutedFail),
        vec![Some("a".to_string())]
    );
}

#[test]
fn review_discard_without_edge_is_still_no_end() {
    // Every reachable step has an edge out; an unrouted discard doesn't count
    // as an end.
    let text = [
        header("impl"),
        agent("impl"),
        review("r"),
        edge("impl", "r"),
        edge_capped("r", "impl", "changes"),
        edge_capped("r", "impl", "approve"),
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
        shell("lost", "true"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::ShipWithoutReview),
        vec![Some("pr".to_string())]
    );
    assert_eq!(
        ids(&diagnostics, DiagnosticId::UnroutedFail),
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
fn review_as_start_step_covers_every_ship() {
    let text = [
        header("r"),
        review("r"),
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
fn ship_behind_review_reached_again_by_a_loop_is_not_warned() {
    // impl → review → pr → done; pr's fail goes back to impl. Every path into pr
    // still passes review.
    let text = [
        header("impl"),
        agent("impl"),
        review("r"),
        shell("pr", "gh pr create --fill"),
        shell("done", "true"),
        edge("impl", "r"),
        edge("r", "pr"),
        edge_capped("r", "impl", "changes"),
        edge_capped("pr", "impl", "fail"),
        edge("pr", "done"),
    ]
    .concat();

    let valid = valid(&text);

    assert!(ids(valid.diagnostics(), DiagnosticId::ShipWithoutReview).is_empty());
}

#[test]
fn ship_reached_by_a_fail_edge_around_review_is_warned() {
    let text = [
        header("impl"),
        agent("impl"),
        review("r"),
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
fn takes_closed_only_by_a_merge_is_error() {
    let text = [
        header("t"),
        fanout("t", "takes"),
        merge("m", Some("t")),
        edge("t", "m"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::FanoutNotClosed),
        vec![Some("t".to_string())]
    );
}

#[test]
fn pick_of_another_takes_does_not_close_this_one() {
    let text = [
        header("t1"),
        fanout("t1", "takes"),
        pick("p1", "t1"),
        fanout("t2", "takes"),
        pick("p2", "t1"),
        edge("t1", "p1"),
        edge("p1", "t2"),
        edge("t2", "p2"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::FanoutNotClosed),
        vec![Some("t2".to_string())]
    );
}

#[test]
fn merge_without_of_reachable_from_two_parallel_parts_closes_neither() {
    let text = [
        header("a"),
        agent("a"),
        fanout("p1", "parts"),
        fanout("p2", "parts"),
        merge("m", None),
        edge("a", "p1"),
        edge_on("a", "p2", "fail"),
        edge("p1", "m"),
        edge("p2", "m"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::FanoutNotClosed),
        vec![Some("p1".to_string()), Some("p2".to_string())]
    );
}

#[test]
fn sequential_parts_each_closed_by_merge_without_of() {
    // p1 → m1 → p2 → m2. m2 is reachable from p1 too, but m1 already closed
    // p1; the issue says a merge without `of` closes the parts fan-out it is
    // reachable from, and m2 is the only merge after p2.
    let text = [
        header("p1"),
        fanout("p1", "parts"),
        merge("m1", None),
        fanout("p2", "parts"),
        merge("m2", None),
        edge("p1", "m1"),
        edge("m1", "p2"),
        edge("p2", "m2"),
    ]
    .concat();

    valid(&text);
}

#[test]
fn fanout_fixture_infos_name_every_step_that_can_fail() {
    let valid = valid(FANOUT);

    assert_eq!(
        ids(valid.diagnostics(), DiagnosticId::UnroutedFail),
        vec![
            // Sorted by step id.
            Some("merge".to_string()),
            Some("parts".to_string()),
            Some("pick".to_string()),
            Some("plan".to_string()),
            Some("takes".to_string()),
        ]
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
        review("r"),
        route("ro"),
        shell("x", "true"),
        shell("y", "true"),
        edge("a", "r"),
        edge("r", "ro"),
        edge_capped("r", "a", "changes"),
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
    assert_eq!(to("r", &Outcome::Approve), Some("ro".to_string()));
    assert_eq!(to("r", &Outcome::Changes), Some("a".to_string()));
    assert_eq!(to("r", &Outcome::Discard), None);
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

#[test]
fn nested_parts_inner_merge_without_of_leaves_outer_unclosed() {
    // p1 → p2 → m: m's nearest parts fan-out is p2; p1 needs its own merge.
    let text = [
        header("p1"),
        fanout("p1", "parts"),
        fanout("p2", "parts"),
        merge("m", None),
        edge("p1", "p2"),
        edge("p2", "m"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::FanoutNotClosed),
        vec![Some("p1".to_string())]
    );
}

#[test]
fn nested_parts_each_closed_by_its_own_merge_without_of() {
    // p1 → p2 → m2 → m1: m2 closes p2, and m1 is p1's own merge. Every path
    // from p1 to m1 enters p2 and m2, so p1 is never "nearest" to m1.
    let text = [
        header("p1"),
        fanout("p1", "parts"),
        fanout("p2", "parts"),
        merge("m2", None),
        merge("m1", None),
        edge("p1", "p2"),
        edge("p2", "m2"),
        edge("m2", "m1"),
    ]
    .concat();

    valid(&text);
}

#[test]
fn nested_parts_outer_merge_with_of_is_valid() {
    // The way out of the case above: name the outer fan-out.
    let text = [
        header("p1"),
        fanout("p1", "parts"),
        fanout("p2", "parts"),
        merge("m2", None),
        merge("m1", Some("p1")),
        edge("p1", "p2"),
        edge("p2", "m2"),
        edge("m2", "m1"),
    ]
    .concat();

    valid(&text);
}

#[test]
fn takes_between_parts_and_merge_does_not_hide_the_parts() {
    // Only parts fan-outs and merges stop the nearest search; a takes
    // fan-out and its pick on the way do not.
    let text = [
        header("p"),
        fanout("p", "parts"),
        fanout("t", "takes"),
        pick("k", "t"),
        merge("m", None),
        edge("p", "t"),
        edge("t", "k"),
        edge("k", "m"),
    ]
    .concat();

    valid(&text);
}

#[test]
fn merge_without_of_in_a_capped_loop_closes_its_parts() {
    // p → m, and m loops back to p on fail. m still has p as its only
    // nearest parts fan-out.
    let text = [
        header("p"),
        fanout("p", "parts"),
        merge("m", None),
        agent("done"),
        edge("p", "m"),
        edge_capped("m", "p", "fail"),
        edge("m", "done"),
    ]
    .concat();

    let valid = valid(&text);

    assert_eq!(valid.loop_edges(), &[EdgeId::new(1)]);
}

#[test]
fn sequential_parts_with_a_shortcut_to_the_second_merge_is_ambiguous() {
    // p1 → m1 → p2 → m2, plus p1 → m2 on fail: m2 now has two nearest parts
    // fan-outs, so it closes neither and p2 is left open (p1 has m1).
    let text = [
        header("p1"),
        fanout("p1", "parts"),
        merge("m1", None),
        fanout("p2", "parts"),
        merge("m2", None),
        edge("p1", "m1"),
        edge_on("p1", "m2", "fail"),
        edge("m1", "p2"),
        edge("p2", "m2"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::FanoutNotClosed),
        vec![Some("p2".to_string())]
    );
}

#[test]
fn three_nested_parts_close_inside_out_whatever_the_file_order() {
    // p1 → p2 → p3 → m3 → m2 → m1, no `of` anywhere, steps listed outer
    // merge first: pairing takes three rounds and must not depend on order.
    let text = [
        header("p1"),
        merge("m1", None),
        merge("m2", None),
        merge("m3", None),
        fanout("p3", "parts"),
        fanout("p2", "parts"),
        fanout("p1", "parts"),
        edge("p1", "p2"),
        edge("p2", "p3"),
        edge("p3", "m3"),
        edge("m3", "m2"),
        edge("m2", "m1"),
    ]
    .concat();

    valid(&text);
}

#[test]
fn nested_parts_inner_merge_with_of_lets_outer_merge_without_of_close() {
    // qa-2's manual case: m2 names p2, m1 names nothing.
    let text = [
        header("p1"),
        fanout("p1", "parts"),
        fanout("p2", "parts"),
        merge("m2", Some("p2")),
        merge("m1", None),
        edge("p1", "p2"),
        edge("p2", "m2"),
        edge("m2", "m1"),
    ]
    .concat();

    valid(&text);
}

#[test]
fn outer_parts_with_a_branch_around_the_inner_pair_is_closed() {
    // p1 → p2 → m2 → m1, and p1 → x → m1 on fail.
    let text = [
        header("p1"),
        fanout("p1", "parts"),
        fanout("p2", "parts"),
        agent("x"),
        merge("m2", None),
        merge("m1", None),
        edge("p1", "p2"),
        edge_on("p1", "x", "fail"),
        edge("x", "m1"),
        edge("p2", "m2"),
        edge("m2", "m1"),
    ]
    .concat();

    valid(&text);
}

#[test]
fn two_inner_pairs_side_by_side_under_one_outer_parts() {
    // p1 → p2 → m2 → m1 and p1 → p3 → m3 → m1.
    let text = [
        header("p1"),
        fanout("p1", "parts"),
        fanout("p2", "parts"),
        fanout("p3", "parts"),
        merge("m2", None),
        merge("m3", None),
        merge("m1", None),
        edge("p1", "p2"),
        edge_on("p1", "p3", "fail"),
        edge("p2", "m2"),
        edge("p3", "m3"),
        edge("m2", "m1"),
        edge("m3", "m1"),
    ]
    .concat();

    valid(&text);
}

#[test]
fn nested_parts_in_a_capped_loop_stay_closed() {
    // p1 → p2 → m2 → m1, and m1 loops back to p1 on fail.
    let text = [
        header("p1"),
        fanout("p1", "parts"),
        fanout("p2", "parts"),
        merge("m2", None),
        merge("m1", None),
        agent("done"),
        edge("p1", "p2"),
        edge("p2", "m2"),
        edge("m2", "m1"),
        edge_capped("m1", "p1", "fail"),
        edge("m1", "done"),
    ]
    .concat();

    let valid = valid(&text);

    assert_eq!(valid.loop_edges(), &[EdgeId::new(3)]);
}

#[test]
fn ambiguous_inner_merge_leaves_every_fanout_above_it_open() {
    // p1 → p2 → m and p1 → p3 → m, then m → m1. m has two nearest parts
    // fan-outs and never pairs, so it hides p1 from m1 too.
    let text = [
        header("p1"),
        fanout("p1", "parts"),
        fanout("p2", "parts"),
        fanout("p3", "parts"),
        merge("m", None),
        merge("m1", None),
        edge("p1", "p2"),
        edge_on("p1", "p3", "fail"),
        edge("p2", "m"),
        edge("p3", "m"),
        edge("m", "m1"),
    ]
    .concat();

    let diagnostics = invalid(&text);

    assert_eq!(
        ids(&diagnostics, DiagnosticId::FanoutNotClosed),
        vec![
            Some("p1".to_string()),
            Some("p2".to_string()),
            Some("p3".to_string())
        ]
    );
}
