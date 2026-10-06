//! Acceptance tests for reading and writing workflow files (#44).

use pb_core::{
    Edge, FanoutMode, HarnessId, MergeBy, OnConflict, OnLaneFail, Outcome, Picker, Step, StepId,
    StepKind, Workflow, WorkflowError, WorkflowFingerprint, WorkflowId, workflow_schema,
};

const FEATURE: &str = include_str!("fixtures/feature.toml");
const FANOUT: &str = include_str!("fixtures/fanout.toml");

fn workflow_id(id: &str) -> WorkflowId {
    match WorkflowId::new(id) {
        Ok(id) => id,
        Err(error) => panic!("bad workflow id `{id}`: {error}"),
    }
}

fn step_id(id: &str) -> StepId {
    match StepId::new(id) {
        Ok(id) => id,
        Err(error) => panic!("bad step id `{id}`: {error}"),
    }
}

fn parse(text: &str) -> Workflow {
    match Workflow::from_toml(workflow_id("feature"), text) {
        Ok(workflow) => workflow,
        Err(error) => panic!("parse failed: {error}"),
    }
}

fn parse_error(text: &str) -> WorkflowError {
    match Workflow::from_toml(workflow_id("feature"), text) {
        Ok(workflow) => panic!("expected an error, parsed {workflow:?}"),
        Err(error) => error,
    }
}

fn shape_path(error: &WorkflowError) -> &str {
    match error {
        WorkflowError::Shape { path, .. } => path,
        other => panic!("expected a shape error, got {other:?}"),
    }
}

fn fingerprint(text: &str) -> WorkflowFingerprint {
    parse(text).fingerprint()
}

fn replace_once(text: &str, from: &str, to: &str) -> String {
    assert_eq!(text.matches(from).count(), 1, "`{from}` must occur once");
    text.replace(from, to)
}

fn roundtrip(workflow: &Workflow) -> Workflow {
    let text = match workflow.to_toml() {
        Ok(text) => text,
        Err(error) => panic!("to_toml failed: {error}"),
    };
    match Workflow::from_toml(workflow.id.clone(), &text) {
        Ok(back) => back,
        Err(error) => panic!("written workflow did not parse: {error}\n{text}"),
    }
}

#[test]
fn feature_workflow_roundtrips() {
    let workflow = parse(FEATURE);

    let back = roundtrip(&workflow);

    assert_eq!(back, workflow);
    assert_eq!(workflow.steps.len(), 5);
    assert_eq!(workflow.edges.len(), 6);
    assert_eq!(workflow.layout.0.len(), 5);
}

#[test]
fn layout_change_keeps_fingerprint() {
    let moved = replace_once(FEATURE, "plan = [30, 190]", "plan = [999, 5]");

    let before = fingerprint(FEATURE);
    let after = fingerprint(&moved);

    assert_eq!(before, after);
}

#[test]
fn step_change_changes_fingerprint() {
    let changed = replace_once(
        FEATURE,
        "model = \"sonnet\"\neffort = \"high\"\ndevices",
        "model = \"opus\"\neffort = \"high\"\ndevices",
    );

    let before = fingerprint(FEATURE);
    let after = fingerprint(&changed);

    assert_ne!(before, after);
}

const MISSING_ON: &str = r#"
name = "Defaults"
start = "work"

[[step]]
id = "work"
kind = "agent"
harness = "claude-code"

[[step]]
id = "check"
kind = "review"

[[step]]
id = "size"
kind = "route"
harness = "claude-code"

[[edge]]
from = "work"
to = "check"

[[edge]]
from = "check"
to = "size"

[[edge]]
from = "size"
to = "work"
"#;

#[test]
fn missing_on_defaults_by_kind() {
    let workflow = parse(MISSING_ON);

    let outcomes: Vec<Option<Outcome>> = workflow
        .edges
        .iter()
        .map(|edge| workflow.edge_outcome(edge))
        .collect();

    assert_eq!(
        outcomes,
        vec![Some(Outcome::Success), Some(Outcome::Approve), None]
    );
    assert!(workflow.edges.iter().all(|edge| edge.on.is_none()));
}

#[test]
fn unknown_key_reports_path() {
    let typo = replace_once(
        FEATURE,
        "id = \"impl\"\n",
        "id = \"impl\"\nmodle = \"opus\"\n",
    );
    let top_level = format!("nmae = \"Feature\"\n{FEATURE}");

    let error = parse_error(&typo);
    let top_level_error = parse_error(&top_level);

    assert_eq!(shape_path(&error), "step[1].modle");
    assert!(
        error.to_string().contains("step[1].modle"),
        "Display should name the path: {error}"
    );
    assert_eq!(shape_path(&top_level_error), "nmae");
}

#[test]
fn workflow_schema_snapshot() {
    let schema = workflow_schema();

    insta::assert_json_snapshot!(schema);
}

#[test]
fn explicit_default_on_keeps_fingerprint() {
    let explicit = replace_once(
        FEATURE,
        "from = \"plan\"\nto = \"impl\"\n",
        "from = \"plan\"\nto = \"impl\"\non = \"success\"\n",
    );

    let before = fingerprint(FEATURE);
    let after = fingerprint(&explicit);

    assert_eq!(before, after);
}

#[test]
fn edit_and_revert_restores_fingerprint() {
    let original = "prompt = \"Diff, checks and handoff\"";
    let edited = replace_once(FEATURE, original, "prompt = \"Only the diff\"");
    let reverted = replace_once(&edited, "prompt = \"Only the diff\"", original);

    let before = fingerprint(FEATURE);
    let during = fingerprint(&edited);
    let after = fingerprint(&reverted);

    assert_ne!(before, during);
    assert_eq!(before, after);
}

#[test]
fn fanout_pick_merge_steps_parse() {
    let workflow = parse(FANOUT);

    let back = roundtrip(&workflow);

    assert_eq!(back, workflow);
    let kinds: Vec<StepKind> = workflow.steps.iter().map(Step::kind).collect();
    assert_eq!(
        kinds,
        vec![
            StepKind::Agent,
            StepKind::Fanout,
            StepKind::Pick,
            StepKind::Fanout,
            StepKind::Merge
        ]
    );
    let Some(Step::Fanout(takes)) = workflow.step(&step_id("takes")) else {
        panic!("takes is not a fan-out step");
    };
    assert_eq!(takes.mode, FanoutMode::Takes);
    assert_eq!(takes.lanes.len(), 3);
    assert_eq!(takes.lanes[1].harness, HarnessId::Codex);
    assert_eq!(takes.lanes[1].model.as_deref(), Some("gpt-5.3"));
    assert_eq!(takes.on_lane_fail, Some(OnLaneFail::Continue));
    let Some(Step::Pick(pick)) = workflow.step(&step_id("pick")) else {
        panic!("pick is not a pick step");
    };
    assert_eq!(pick.of, step_id("takes"));
    assert_eq!(pick.picker, Picker::Judge);
    assert_eq!(
        pick.judge.as_ref().map(|judge| judge.harness.clone()),
        Some(HarnessId::ClaudeCode)
    );
    assert!(pick.criteria.is_some());
    let Some(Step::Fanout(parts)) = workflow.step(&step_id("parts")) else {
        panic!("parts is not a fan-out step");
    };
    assert_eq!(parts.mode, FanoutMode::Parts);
    let lanes_from = parts.lanes_from.as_ref().map(|from| from.section.as_str());
    assert_eq!(lanes_from, Some("Subtasks"));
    assert_eq!(parts.on_lane_fail, Some(OnLaneFail::RetryOnce));
    let Some(Step::Merge(merge)) = workflow.step(&step_id("merge")) else {
        panic!("merge is not a merge step");
    };
    assert_eq!(merge.of, Some(step_id("parts")));
    assert_eq!(merge.merge, MergeBy::Git);
    assert_eq!(merge.on_conflict, Some(OnConflict::Ask));
}

#[test]
fn unknown_device_is_an_error() {
    let text = replace_once(
        FEATURE,
        "devices.permissions",
        "devices.bundle_size = { max_kb = 200 }\ndevices.permissions",
    );

    let error = parse_error(&text);

    assert_eq!(shape_path(&error), "step[1].devices.bundle_size");
}

#[test]
fn fingerprint_ignores_id() {
    let feature = parse(FEATURE);
    let copy = match Workflow::from_toml(workflow_id("feature-copy"), FEATURE) {
        Ok(workflow) => workflow,
        Err(error) => panic!("parse failed: {error}"),
    };

    assert_ne!(feature.id, copy.id);
    assert_eq!(feature.fingerprint(), copy.fingerprint());
}

#[test]
fn edge_keeps_its_written_on() {
    let workflow = parse(FEATURE);

    let ons: Vec<Option<String>> = workflow
        .edges
        .iter()
        .map(|edge: &Edge| edge.on.as_ref().map(Outcome::to_string))
        .collect();

    assert_eq!(
        ons,
        vec![
            None,
            None,
            None,
            Some("fail".to_string()),
            None,
            Some("changes".to_string())
        ]
    );
}

#[test]
fn fingerprint_values_are_pinned() {
    let feature = fingerprint(FEATURE);
    let fanout = fingerprint(FANOUT);

    assert_eq!(
        feature.as_str(),
        "2c8ad2a7f5e6f7d9ce906cbe5a486e93c50c63ed251f8e26147d317b14bf85e7"
    );
    assert_eq!(
        fanout.as_str(),
        "016ed7d45bad46d7fecc81311de2a18839778f262a0e896cdfe9d0dc5826a6c5"
    );
}
