//! Acceptance tests for reading and writing workflow files (#44), and for
//! run caps, reviews and joins in them (#139).

use serde_json::Value;
use sha2::{Digest, Sha256};

use std::num::NonZeroU32;

use pb_core::{
    Edge, FanoutMode, HarnessId, Join, LaneSpec, MergeBy, OnConflict, OnLaneFail, Outcome, Picker,
    Review, ReviewScope, Reviewer, Step, StepId, StepKind, Workflow, WorkflowError,
    WorkflowFingerprint, WorkflowId, workflow_schema,
};

const FEATURE: &str = include_str!("fixtures/feature.toml");
const FANOUT: &str = include_str!("fixtures/fanout.toml");
const EVERY_FIELD: &str = include_str!("fixtures/every_field.toml");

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
    assert_eq!(workflow.steps.len(), 4);
    assert_eq!(workflow.edges.len(), 5);
    assert_eq!(workflow.layout.0.len(), 4);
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
kind = "fanout"
mode = "takes"
join = { pick = "human" }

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
        vec![Some(Outcome::Success), Some(Outcome::Success), None]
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
    let original = "prompt = \"prompts/plan.md\"";
    let edited = replace_once(FEATURE, original, "prompt = \"Only the diff\"");
    let reverted = replace_once(&edited, "prompt = \"Only the diff\"", original);

    let before = fingerprint(FEATURE);
    let during = fingerprint(&edited);
    let after = fingerprint(&reverted);

    assert_ne!(before, during);
    assert_eq!(before, after);
}

#[test]
fn fanout_steps_parse_with_their_joins() {
    let workflow = parse(FANOUT);

    let back = roundtrip(&workflow);

    assert_eq!(back, workflow);
    let kinds: Vec<StepKind> = workflow.steps.iter().map(Step::kind).collect();
    assert_eq!(
        kinds,
        vec![StepKind::Agent, StepKind::Fanout, StepKind::Fanout]
    );
    let Some(Step::Fanout(takes)) = workflow.step(&step_id("takes")) else {
        panic!("takes is not a fan-out step");
    };
    assert_eq!(takes.mode, FanoutMode::Takes);
    assert_eq!(takes.lanes.len(), 3);
    assert_eq!(takes.lanes[1].harness, HarnessId::Codex);
    assert_eq!(takes.lanes[1].model.as_deref(), Some("gpt-5.3"));
    assert_eq!(takes.on_lane_fail, Some(OnLaneFail::Continue));
    let Join::Pick {
        picker: Picker::Judge { judge, criteria },
    } = &takes.join
    else {
        panic!("takes is not joined by a judge's pick: {:?}", takes.join);
    };
    assert_eq!(judge.harness, HarnessId::ClaudeCode);
    assert!(criteria.is_some());
    let Some(Step::Fanout(parts)) = workflow.step(&step_id("parts")) else {
        panic!("parts is not a fan-out step");
    };
    assert_eq!(parts.mode, FanoutMode::Parts);
    let lanes_from = parts.lanes_from.as_ref().map(|from| from.section.as_str());
    assert_eq!(lanes_from, Some("Subtasks"));
    assert_eq!(parts.on_lane_fail, Some(OnLaneFail::RetryOnce));
    assert_eq!(
        parts.join,
        Join::Merge {
            by: MergeBy::Git,
            on_conflict: Some(OnConflict::Ask)
        }
    );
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
        "f07ad02e4766188a1d9ed0215000905736773022833713878ee6359f706bcf24"
    );
    assert_eq!(
        fanout.as_str(),
        "37d04abd7771bf4f093002ac20653498c7586ee085876c8204ff4a56fc460bbb"
    );
}

/// `value` with every object's keys in sorted order.
fn sorted_keys(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, sorted_keys(value)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted_keys).collect()),
        other => other,
    }
}

#[test]
fn fingerprint_hashes_serialized_model() {
    let workflow = parse(EVERY_FIELD);
    let edges: Vec<Edge> = workflow
        .edges
        .iter()
        .map(|edge| Edge {
            on: workflow.edge_outcome(edge),
            ..edge.clone()
        })
        .collect();
    let model = serde_json::json!({
        "name": workflow.name,
        "start": workflow.start,
        "max_runs": workflow.max_runs,
        "steps": workflow.steps,
        "edges": edges,
    });
    let digest = Sha256::digest(sorted_keys(model).to_string());
    let expected: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();

    let fingerprint = workflow.fingerprint();

    assert_eq!(fingerprint.as_str(), expected);
}

#[test]
fn every_field_changes_fingerprint() {
    let edits = [
        ("name", r#"name = "Every field""#, r#"name = "Some fields""#),
        ("start", r#"start = "plan""#, r#"start = "route""#),
        ("workflow max_runs", "max_runs = 5", "max_runs = 2"),
        ("step id", r#"id = "checks""#, r#"id = "tests""#),
        ("step label", r#"label = "Plan""#, r#"label = "Draft""#),
        (
            "agent harness",
            r#"harness = "claude-code""#,
            r#"harness = "acp:claude""#,
        ),
        ("agent model", r#"model = "opus""#, r#"model = "fable""#),
        ("agent effort", r#"effort = "medium""#, r#"effort = "high""#),
        (
            "agent prompt",
            r#"prompt = "Write the plan""#,
            r#"prompt = "Plan it""#,
        ),
        (
            "agent handoff.required",
            r#"["Decisions"]"#,
            r#"["Decisions", "Risks"]"#,
        ),
        ("agent write", r#"write = "allow""#, r#"write = "ask""#),
        ("agent shell", r#"shell = "ask""#, r#"shell = "allow""#),
        ("agent network", r#"network = "deny""#, r#"network = "ask""#),
        (
            "agent git_push",
            r#"git_push = "deny""#,
            r#"git_push = "allow""#,
        ),
        ("agent max_runs", "max_runs = 4", "max_runs = 1"),
        (
            "agent review by",
            r#"review = { by = "human", rounds = 2"#,
            r#"review = { by = "judge", judge = { harness = "codex" }, rounds = 2"#,
        ),
        ("agent review rounds", "rounds = 2", "rounds = 1"),
        (
            "agent review scope",
            r#"scope = "sweep""#,
            r#"scope = "run""#,
        ),
        (
            "shell command",
            r#"command = "just test""#,
            r#"command = "just lint""#,
        ),
        ("shell max_runs", "max_runs = 6", "max_runs = 9"),
        (
            "shell review judge harness",
            r#"harness = "acp:kimi""#,
            r#"harness = "codex""#,
        ),
        (
            "shell review judge model",
            r#"model = "k2""#,
            r#"model = "k3""#,
        ),
        (
            "route harness",
            r#"harness = "codex""#,
            r#"harness = "claude-code""#,
        ),
        ("route model", r#"model = "gpt-5.3""#, r#"model = "gpt-5""#),
        ("route effort", r#"effort = "low""#, r#"effort = "high""#),
        (
            "route prompt",
            r#"prompt = "Pick a size""#,
            r#"prompt = "Size it""#,
        ),
        ("route max_runs", "max_runs = 7", "max_runs = 2"),
        ("fanout mode", r#"mode = "takes""#, r#"mode = "parts""#),
        (
            "fanout lane harness",
            r#"harness = "acp:gemini""#,
            r#"harness = "codex""#,
        ),
        (
            "fanout lane model",
            r#"model = "sonnet""#,
            r#"model = "opus""#,
        ),
        (
            "fanout lane count",
            r#"{ harness = "acp:goose" }"#,
            r#"{ harness = "acp:goose" }, { harness = "codex" }"#,
        ),
        (
            "fanout lanes_from step",
            r#"step = "plan""#,
            r#"step = "route""#,
        ),
        (
            "fanout lanes_from section",
            r#"section = "Subtasks""#,
            r#"section = "Parts""#,
        ),
        ("fanout count", "count = 2", "count = 3"),
        (
            "fanout on_lane_fail",
            r#"on_lane_fail = "retry_once""#,
            r#"on_lane_fail = "continue""#,
        ),
        ("fanout max_runs", "max_runs = 8", "max_runs = 2"),
        (
            "join pick",
            r#"join = { pick = "judge", judge = { harness = "acp:qwen", model = "haiku" }, criteria = "Smallest diff" }"#,
            r#"join = { pick = "human" }"#,
        ),
        (
            "join judge harness",
            r#"harness = "acp:qwen""#,
            r#"harness = "codex""#,
        ),
        (
            "join judge model",
            r#"model = "haiku""#,
            r#"model = "opus""#,
        ),
        (
            "join criteria",
            r#"criteria = "Smallest diff""#,
            r#"criteria = "Fewest files""#,
        ),
        ("join merge", r#"merge = "handoffs""#, r#"merge = "git""#),
        (
            "join on_conflict",
            r#"on_conflict = "agent""#,
            r#"on_conflict = "ask""#,
        ),
        ("edge from", r#"from = "checks""#, r#"from = "route""#),
        ("edge to", r#"to = "checks""#, r#"to = "route""#),
        ("edge on", r#"on = "changes""#, r#"on = "fail""#),
        ("edge label", r#"label = "go""#, r#"label = "next""#),
    ];
    let base = fingerprint(EVERY_FIELD);

    let unchanged: Vec<&str> = edits
        .iter()
        .filter(|(_, from, to)| fingerprint(&replace_once(EVERY_FIELD, from, to)) == base)
        .map(|(field, _, _)| *field)
        .collect();

    assert!(unchanged.is_empty(), "fingerprint ignores {unchanged:?}");
}

// qa: fingerprints computed with origin/main's hand-built canonical JSON, for
// shapes where serde might write something different from it. #139 re-pinned
// "empty lanes" and "big numbers", whose text had to change (a fan-out needs
// a `join`, edges lost `loop_cap`); the others keep their fingerprints.
const SHAPES: [(&str, &str); 8] = [
    (
        "minimal",
        "name = \"M\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\n",
    ),
    (
        "empty handoff",
        "name = \"M\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\nhandoff = {}\n",
    ),
    (
        "empty required",
        "name = \"M\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\nhandoff.required = []\n",
    ),
    (
        "empty devices",
        "name = \"M\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\ndevices = {}\n",
    ),
    (
        "empty permissions",
        "name = \"M\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\ndevices.permissions = {}\n",
    ),
    (
        "empty lanes",
        "name = \"M\"\nstart = \"f\"\n\n[[step]]\nid = \"f\"\nkind = \"fanout\"\nmode = \"takes\"\nlanes = []\njoin = { pick = \"human\" }\n",
    ),
    (
        "escaped text",
        "name = \"Ünï \\\"q\\\" \\\\ </> \\u0001\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\nprompt = \"line\\nnext\\ttab é 😀 \\u007f\"\n",
    ),
    (
        "big numbers",
        "name = \"M\"\nstart = \"f\"\nmax_runs = 4294967295\n\n[[step]]\nid = \"f\"\nkind = \"fanout\"\nmode = \"takes\"\ncount = 4294967295\njoin = { pick = \"human\" }\n\n[[step]]\nid = \"r\"\nkind = \"shell\"\ncommand = \"true\"\nreview = { by = \"human\", rounds = 4294967295 }\n\n[[edge]]\nfrom = \"r\"\nto = \"f\"\non = \"changes\"\n",
    ),
];

const SHAPE_FINGERPRINTS_ON_MAIN: [&str; 8] = [
    "51280ab84ff0b72222e67332fc1168a432f815c254ef606c1884b44b721d434d",
    "de89d6c5d71e0490b8b258a10a2af97ad28ecbcfe6325b4b38eec7d8151fbb7c",
    "de89d6c5d71e0490b8b258a10a2af97ad28ecbcfe6325b4b38eec7d8151fbb7c",
    "e18028c975752f8b5db7fc2ce208226fb0a0f3a0054d4c512be7f9851f2f1f69",
    "68bde64bf55c0c5d45765b1748de1db5d42aea1bbf37ddbb47b18fe55eeaaece",
    "a984ab8720789964a633800db4f279747fe9287d28d4fd7ba289b393e1fdf841",
    "341cead818e4b0807e6148d2708de552ca6b97a0f578c9dd0c1753a006a23225",
    "f03675464c438e566ec21d45c2695c0bd025d0077d09cf44ceb0a72f422665b7",
];

#[test]
fn edge_shape_fingerprints_match_main() {
    let changed: Vec<&str> = SHAPES
        .iter()
        .zip(SHAPE_FINGERPRINTS_ON_MAIN)
        .filter(|((_, text), pinned)| fingerprint(text).as_str() != *pinned)
        .map(|((name, _), _)| *name)
        .collect();

    assert!(changed.is_empty(), "fingerprint changed for {changed:?}");
}

#[test]
fn every_field_fingerprint_matches_main() {
    assert_eq!(
        fingerprint(EVERY_FIELD).as_str(),
        "036b4d87b316f45fd3b378a5a4dc366e5e9cc24df75d935e4e974620eca73600"
    );
}

#[test]
fn empty_lanes_keep_fingerprint() {
    let absent = fingerprint(&SHAPES[5].1.replace("lanes = []\n", ""));

    assert_eq!(fingerprint(SHAPES[5].1), absent);
}

#[test]
fn empty_handoff_changes_fingerprint() {
    assert_ne!(fingerprint(SHAPES[0].1), fingerprint(SHAPES[1].1));
    assert_eq!(fingerprint(SHAPES[1].1), fingerprint(SHAPES[2].1));
}

#[test]
fn written_workflow_keeps_fingerprint() {
    let texts = SHAPES
        .iter()
        .map(|(_, text)| *text)
        .chain([EVERY_FIELD, FEATURE, FANOUT]);

    for text in texts {
        let workflow = parse(text);

        assert_eq!(
            roundtrip(&workflow).fingerprint(),
            workflow.fingerprint(),
            "{text}"
        );
    }
}

#[test]
fn key_order_keeps_fingerprint() {
    let reordered = replace_once(
        EVERY_FIELD,
        "id = \"plan\"\nkind = \"agent\"\nlabel = \"Plan\"\nharness = \"claude-code\"\nmodel = \"opus\"",
        "model = \"opus\"\nharness = \"claude-code\"\nlabel = \"Plan\"\nkind = \"agent\"\nid = \"plan\"",
    );
    let reordered = replace_once(
        &reordered,
        "from = \"checks\"\nto = \"plan\"\non = \"changes\"\nlabel = \"again\"",
        "label = \"again\"\non = \"changes\"\nto = \"plan\"\nfrom = \"checks\"",
    );
    let reordered = replace_once(
        &reordered,
        "review = { by = \"human\", rounds = 2, scope = \"sweep\" }",
        "review = { scope = \"sweep\", rounds = 2, by = \"human\" }",
    );

    assert_eq!(fingerprint(&reordered), fingerprint(EVERY_FIELD));
}

#[test]
fn step_order_changes_fingerprint() {
    let swapped = replace_once(
        FANOUT,
        "[[step]]\nid = \"plan\"\nkind = \"agent\"\nharness = \"claude-code\"\n\n",
        "",
    ) + "\n[[step]]\nid = \"plan\"\nkind = \"agent\"\nharness = \"claude-code\"\n";

    assert_ne!(fingerprint(&swapped), fingerprint(FANOUT));
}

#[test]
fn fingerprint_is_lowercase_hex() {
    for text in SHAPES.iter().map(|(_, text)| *text).chain([EVERY_FIELD]) {
        let fingerprint = fingerprint(text);

        assert_eq!(fingerprint.as_str().len(), 64);
        assert!(
            fingerprint
                .as_str()
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        );
    }
}

// #139: run caps, reviews and joins.

/// A workflow with one agent step, `a`, whose extra settings are `step`;
/// `top` goes before the steps.
fn agent_with(top: &str, step: &str) -> String {
    format!(
        "name = \"M\"\nstart = \"a\"\n{top}\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\n{step}\n"
    )
}

fn shape_message(error: &WorkflowError) -> &str {
    match error {
        WorkflowError::Shape { message, .. } => message,
        other => panic!("expected a shape error, got {other:?}"),
    }
}

fn caps_of(text: &str) -> Vec<u32> {
    let valid = match parse(text).validate() {
        Ok(valid) => valid,
        Err(diagnostics) => panic!("expected Ok, got {diagnostics:#?}"),
    };
    ["a", "b"]
        .iter()
        .map(|id| valid.max_runs(&step_id(id)))
        .collect()
}

#[test]
fn max_runs_defaults_to_three_and_overrides_per_step() {
    let steps = |top: &str| {
        format!(
            "name = \"M\"\nstart = \"a\"\n{top}\n[[step]]\nid = \"a\"\nkind = \"shell\"\ncommand = \"true\"\n\n[[step]]\nid = \"b\"\nkind = \"shell\"\ncommand = \"true\"\nmax_runs = 4\n\n[[edge]]\nfrom = \"a\"\nto = \"b\"\n"
        )
    };

    let by_default = caps_of(&steps(""));
    let by_workflow = caps_of(&steps("max_runs = 5"));

    assert_eq!(by_default, vec![3, 4]);
    assert_eq!(by_workflow, vec![5, 4]);
}

#[test]
fn loop_cap_field_is_rejected_with_hint() {
    let text = replace_once(FEATURE, "on = \"fail\"\n", "on = \"fail\"\nloop_cap = 2\n");

    let error = parse_error(&text);

    assert_eq!(shape_path(&error), "edge[3].loop_cap");
    assert!(shape_message(&error).contains("max_runs"), "{error}");
}

#[test]
fn review_setting_parses_with_defaults() {
    let human = parse(&agent_with("", "review = { by = \"human\" }"));
    let judge = parse(&agent_with(
        "",
        "review = { by = \"judge\", judge = { harness = \"claude-code\", model = \"opus\" }, rounds = 5, scope = \"sweep\" }",
    ));

    let review = |workflow: &Workflow| workflow.steps[0].review().cloned();

    assert_eq!(
        review(&human),
        Some(Review {
            by: Reviewer::Human,
            rounds: NonZeroU32::new(3).unwrap_or(NonZeroU32::MIN),
            scope: ReviewScope::Run,
        })
    );
    assert_eq!(
        review(&judge),
        Some(Review {
            by: Reviewer::Judge(LaneSpec {
                harness: HarnessId::ClaudeCode,
                model: Some("opus".to_string()),
            }),
            rounds: NonZeroU32::new(5).unwrap_or(NonZeroU32::MIN),
            scope: ReviewScope::Sweep,
        })
    );
    assert_eq!(roundtrip(&judge), judge);
}

#[test]
fn fingerprint_changes_with_review_and_max_runs() {
    let base = agent_with("", "review = { by = \"human\" }");
    let fanout = |join: &str| {
        format!(
            "name = \"M\"\nstart = \"f\"\n\n[[step]]\nid = \"f\"\nkind = \"fanout\"\nmode = \"takes\"\njoin = {join}\n"
        )
    };
    let changed = [
        agent_with("max_runs = 4", "review = { by = \"human\" }"),
        agent_with("", "max_runs = 4\nreview = { by = \"human\" }"),
        agent_with("", ""),
        agent_with(
            "",
            "review = { by = \"judge\", judge = { harness = \"codex\" } }",
        ),
        agent_with("", "review = { by = \"human\", rounds = 2 }"),
        agent_with("", "review = { by = \"human\", scope = \"sweep\" }"),
    ];
    let moved = format!("{base}\n[layout]\na = [1, 2]\n");

    for text in &changed {
        assert_ne!(fingerprint(text), fingerprint(&base), "{text}");
    }
    assert_ne!(
        fingerprint(&fanout("{ pick = \"human\" }")),
        fingerprint(&fanout(
            "{ pick = \"judge\", judge = { harness = \"codex\" } }"
        ))
    );
    assert_eq!(fingerprint(&moved), fingerprint(&base));
}

#[test]
fn written_review_defaults_keep_fingerprint() {
    let bare = agent_with("", "review = { by = \"human\" }");
    let explicit = agent_with(
        "",
        "review = { by = \"human\", rounds = 3, scope = \"run\" }",
    );

    assert_eq!(fingerprint(&explicit), fingerprint(&bare));
}

#[test]
fn zero_max_runs_is_a_parse_error() {
    let cases = [
        (agent_with("max_runs = 0", ""), "max_runs"),
        (agent_with("", "max_runs = 0"), "step[0].max_runs"),
        (
            agent_with("", "review = { by = \"human\", rounds = 0 }"),
            "step[0].review.rounds",
        ),
    ];

    for (text, path) in cases {
        assert_eq!(shape_path(&parse_error(&text)), path, "{text}");
    }
}

#[test]
fn judge_review_without_judge_is_a_parse_error() {
    let no_judge = agent_with("", "review = { by = \"judge\" }");
    let human_judge = agent_with(
        "",
        "review = { by = \"human\", judge = { harness = \"codex\" } }",
    );

    for text in [no_judge, human_judge] {
        let error = parse_error(&text);

        assert_eq!(shape_path(&error), "step[0].review", "{text}");
        assert!(shape_message(&error).contains("judge"), "{error}");
    }
}

#[test]
fn join_mixing_pick_and_merge_is_a_parse_error() {
    let joins = [
        "{}",
        "{ pick = \"human\", merge = \"git\" }",
        "{ pick = \"judge\" }",
        "{ pick = \"human\", criteria = \"Smallest\" }",
        "{ pick = \"human\", on_conflict = \"ask\" }",
        "{ merge = \"git\", judge = { harness = \"codex\" } }",
    ];

    for join in joins {
        let text = format!(
            "name = \"M\"\nstart = \"f\"\n\n[[step]]\nid = \"f\"\nkind = \"fanout\"\nmode = \"takes\"\njoin = {join}\n"
        );

        assert_eq!(shape_path(&parse_error(&text)), "step[0].join", "{join}");
    }
}

#[test]
fn fanout_without_join_is_a_parse_error() {
    let text = "name = \"M\"\nstart = \"f\"\n\n[[step]]\nid = \"f\"\nkind = \"fanout\"\nmode = \"takes\"\n";

    let error = parse_error(text);

    assert_eq!(shape_path(&error), "step[0]");
    assert!(error.to_string().contains("join"), "{error}");
}

#[test]
fn old_step_kinds_are_rejected() {
    for kind in ["review", "pick", "merge"] {
        let text =
            format!("name = \"M\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"{kind}\"\n");

        assert_eq!(shape_path(&parse_error(&text)), "step[0].kind", "{kind}");
    }
}
