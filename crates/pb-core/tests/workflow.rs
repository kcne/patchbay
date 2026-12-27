//! Acceptance tests for reading and writing workflow files (#44), for run
//! caps, reviews and joins in them (#139), and for skills, permissions and
//! edge sessions (#168).

use serde_json::Value;
use sha2::{Digest, Sha256};

use std::num::NonZeroU32;

use jiff::Timestamp;
use pb_core::{
    ConductorSpec, DiagnosticId, Driver, Edge, EdgeSession, Effort, FanoutMode, HarnessId, Join,
    LaneSpec, MergeBy, Milestone, OnConflict, OnLaneFail, Origin, Outcome, PatchEvent,
    PermissionRule, PhaseNumber, Picker, Review, ReviewScope, Reviewer, Severity, SkillName,
    SkillRef, SkillSource, Step, StepId, StepKind, Workflow, WorkflowError, WorkflowFingerprint,
    WorkflowId, workflow_schema,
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
        "model = \"sonnet\"\neffort = \"high\"\npermissions",
        "model = \"opus\"\neffort = \"high\"\npermissions",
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
        "max_runs = 4",
        "devices.bundle_size = { max_kb = 200 }\nmax_runs = 4",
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

// `feature` re-pinned by #168, which changed the fixture's text.
// Re-pinned by #309: `max_sweeps` became `max_phases`, a key the fingerprint hashes.
#[test]
fn fingerprint_values_are_pinned() {
    let feature = fingerprint(FEATURE);
    let fanout = fingerprint(FANOUT);

    assert_eq!(
        feature.as_str(),
        "718490abc10fb1732e4419aea1007cee5cdd416add2f0c9d61c528de12780806"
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
        "max_phases": workflow.max_phases,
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
        ("workflow max_phases", "max_phases = 4", "max_phases = 2"),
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
        (
            "agent skill",
            r#"skill = "project:plan""#,
            r#"skill = "project:draft""#,
        ),
        (
            "agent permissions allow",
            r#"allow = ["Edit"]"#,
            r#"allow = ["Edit", "Write"]"#,
        ),
        (
            "agent permissions ask",
            r#"ask = ["Bash(rm *)"]"#,
            r#"ask = ["Bash(rm -rf *)"]"#,
        ),
        (
            "agent permissions deny",
            r#"deny = ["Bash(git push *)"]"#,
            r#"deny = ["Bash(git *)"]"#,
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
            r#"scope = "phase""#,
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
        (
            "route skill",
            r#"skill = "library:triage""#,
            r#"skill = "library:size""#,
        ),
        (
            "route permissions",
            r#"deny = ["Write"]"#,
            r#"allow = ["Write"]"#,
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
        (
            "edge session",
            r#"session = "continue""#,
            r#"session = "fresh""#,
        ),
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
// a `join`, edges lost `loop_cap`); #168 re-pinned "empty permissions", whose
// `devices.permissions` became a step's `permissions`, which hashes like no
// permissions at all ("minimal"). The others keep their fingerprints.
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
        "name = \"M\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\npermissions = {}\n",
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
    "51280ab84ff0b72222e67332fc1168a432f815c254ef606c1884b44b721d434d",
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

// Re-pinned by #168: the fixture swapped `devices.permissions` for the new
// fields. Re-pinned by #163: the fixture sets `max_phases`. Re-pinned by
// #205: the fixture's skills name their source.
#[test]
fn every_field_fingerprint_matches_main() {
    assert_eq!(
        fingerprint(EVERY_FIELD).as_str(),
        "2dc64bb41c7ee6b3470753ff3b00ba5a4ba61c88dcd13afaacef755acd1698d3"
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
        "review = { by = \"human\", rounds = 2, scope = \"phase\" }",
        "review = { scope = \"phase\", rounds = 2, by = \"human\" }",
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
        "review = { by = \"judge\", judge = { harness = \"claude-code\", model = \"opus\" }, rounds = 5, scope = \"phase\" }",
    ));

    let review = |workflow: &Workflow| workflow.steps[0].review().cloned();

    assert_eq!(
        review(&human),
        Some(Review {
            by: Reviewer::Human,
            rounds: None,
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
            rounds: NonZeroU32::new(5),
            scope: ReviewScope::Phase,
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
        agent_with("", "review = { by = \"human\", scope = \"phase\" }"),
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
    let explicit = agent_with("", "review = { by = \"human\", scope = \"run\" }");

    assert_eq!(fingerprint(&explicit), fingerprint(&bare));
}

#[test]
fn review_rounds_omitted_parses_to_none() {
    let workflow = parse(&agent_with("", "review = { by = \"human\" }"));

    let rounds = workflow.steps[0].review().map(|review| review.rounds);

    assert_eq!(rounds, Some(None));
}

#[test]
fn review_rounds_set_parses_and_round_trips() {
    let workflow = parse(&agent_with("", "review = { by = \"human\", rounds = 3 }"));

    let rounds = workflow.steps[0].review().map(|review| review.rounds);

    assert_eq!(rounds, Some(NonZeroU32::new(3)));
    assert_eq!(roundtrip(&workflow), workflow);
}

#[test]
fn review_rounds_unset_and_three_differ_in_fingerprint() {
    let unset = agent_with("", "review = { by = \"human\" }");
    let three = agent_with("", "review = { by = \"human\", rounds = 3 }");

    assert_ne!(fingerprint(&unset), fingerprint(&three));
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

// #168: skills, permissions and edge sessions.

/// `workflow` written into a `PhaseStarted` event as stored JSON and read back.
fn json_roundtrip(workflow: &Workflow) -> Workflow {
    let valid = match workflow.clone().validate() {
        Ok(valid) => valid,
        Err(diagnostics) => panic!("expected Ok, got {diagnostics:#?}"),
    };
    let at = match Timestamp::from_second(1_800_000_000) {
        Ok(at) => at,
        Err(error) => panic!("bad timestamp: {error}"),
    };
    let event = PatchEvent::PhaseStarted {
        phase: PhaseNumber::FIRST,
        driver: Driver::Workflow(Box::new(valid)),
        origin: Origin::Brief,
        input: None,
        at,
    };
    match PatchEvent::from_json(event.to_json()) {
        Ok(PatchEvent::PhaseStarted {
            driver: Driver::Workflow(workflow),
            ..
        }) => workflow.workflow().clone(),
        other => panic!("expected PhaseStarted back, got {other:?}"),
    }
}

fn to_toml(workflow: &Workflow) -> String {
    match workflow.to_toml() {
        Ok(text) => text,
        Err(error) => panic!("to_toml failed: {error}"),
    }
}

fn agent_step(workflow: &Workflow, id: &str) -> pb_core::AgentStep {
    match workflow.step(&step_id(id)) {
        Some(Step::Agent(step)) => step.clone(),
        other => panic!("`{id}` is not an agent step: {other:?}"),
    }
}

fn rules(rules: &[PermissionRule]) -> Vec<&str> {
    rules.iter().map(PermissionRule::as_str).collect()
}

/// Two agent steps, `a → b`, with `edge` added to the edge's keys.
fn two_agents(edge: &str) -> String {
    format!(
        "name = \"M\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\n\n[[step]]\nid = \"b\"\nkind = \"agent\"\nharness = \"codex\"\n\n[[edge]]\nfrom = \"a\"\nto = \"b\"\n{edge}\n"
    )
}

#[test]
fn agent_step_with_a_skill_round_trips() {
    let workflow = parse(&agent_with("", "skill = \"project:plan\""));

    let text = to_toml(&workflow);

    assert!(text.contains("skill = \"project:plan\""), "{text}");
    assert_eq!(
        agent_step(&workflow, "a")
            .skill
            .as_ref()
            .map(SkillRef::to_string),
        Some("project:plan".to_string())
    );
    assert_eq!(roundtrip(&workflow), workflow);
    assert_eq!(json_roundtrip(&workflow), workflow);
}

#[test]
fn skill_with_a_prompt_round_trips() {
    let workflow = parse(&agent_with(
        "",
        "skill = \"project:review\"\nprompt = \"focus on the migration\"",
    ));

    let back = roundtrip(&workflow);

    assert_eq!(back, workflow);
    assert_eq!(json_roundtrip(&workflow), workflow);
    let step = agent_step(&back, "a");
    assert_eq!(
        step.skill.as_ref().map(SkillRef::to_string),
        Some("project:review".to_string())
    );
    assert_eq!(step.prompt.as_deref(), Some("focus on the migration"));
    assert!(workflow.validate().is_ok());
}

#[test]
fn step_without_skill_or_prompt_is_valid() {
    let workflow = parse(&agent_with("", ""));

    let valid = match workflow.validate() {
        Ok(valid) => valid,
        Err(diagnostics) => panic!("expected Ok, got {diagnostics:#?}"),
    };

    let about_skill_or_prompt: Vec<_> = valid
        .diagnostics()
        .iter()
        .filter(|diagnostic| {
            diagnostic.message.contains("skill") || diagnostic.message.contains("prompt")
        })
        .collect();
    assert!(
        about_skill_or_prompt.is_empty(),
        "{about_skill_or_prompt:#?}"
    );
}

#[test]
fn skill_name_must_be_an_agent_skills_slug() {
    let too_long = "a".repeat(65);
    let longest = "a".repeat(64);
    let bad = ["Plan", "a:b", "-a", "a-", "a--b", "", too_long.as_str()];
    let good = ["code-review", "plan", "a1-b2", longest.as_str()];

    for name in bad {
        let error = parse_error(&agent_with("", &format!("skill = \"project:{name}\"")));

        assert_eq!(shape_path(&error), "step[0].skill", "{name}");
        assert!(SkillName::new(name).is_err(), "{name}");
    }
    for name in good {
        let step = agent_step(
            &parse(&agent_with("", &format!("skill = \"project:{name}\""))),
            "a",
        );

        assert_eq!(
            step.skill.as_ref().map(|skill| skill.name().as_str()),
            Some(name)
        );
    }
}

#[test]
fn step_permissions_round_trip_as_written() {
    let full = parse(&agent_with(
        "",
        "permissions = { allow = [\"Edit\", \"Bash(pnpm *)\"], ask = [\"Bash(rm *)\"], deny = [\"Bash(git push *)\"] }",
    ));
    let deny_only = parse(&agent_with("", "permissions = { deny = [\"Edit\"] }"));

    let back = roundtrip(&full);

    assert_eq!(back, full);
    assert_eq!(json_roundtrip(&full), full);
    let Some(permissions) = agent_step(&back, "a").permissions else {
        panic!("permissions went missing");
    };
    assert_eq!(rules(&permissions.allow), ["Edit", "Bash(pnpm *)"]);
    assert_eq!(rules(&permissions.ask), ["Bash(rm *)"]);
    assert_eq!(rules(&permissions.deny), ["Bash(git push *)"]);
    let text = to_toml(&full);
    assert!(text.contains(r#""Bash(pnpm *)""#), "{text}");
    assert_eq!(roundtrip(&deny_only), deny_only);
    assert_eq!(json_roundtrip(&deny_only), deny_only);
    let Some(permissions) = agent_step(&deny_only, "a").permissions else {
        panic!("permissions went missing");
    };
    assert!(permissions.allow.is_empty() && permissions.ask.is_empty());
    assert_eq!(rules(&permissions.deny), ["Edit"]);
}

#[test]
fn route_step_takes_skill_prompt_and_permissions() {
    let text = r#"
name = "Route"
start = "size"

[[step]]
id = "size"
kind = "route"
harness = "claude-code"
skill = "library:triage"
prompt = "size the change"
permissions = { allow = ["Read"], deny = ["Edit", "Write"] }

[[step]]
id = "small"
kind = "shell"
command = "true"

[[step]]
id = "big"
kind = "shell"
command = "false"

[[edge]]
from = "size"
to = "small"
on = "small"

[[edge]]
from = "size"
to = "big"
on = "big"
"#;

    let workflow = parse(text);

    let Some(Step::Route(route)) = workflow.step(&step_id("size")) else {
        panic!("size is not a route step");
    };
    assert_eq!(
        route.skill.as_ref().map(SkillRef::to_string),
        Some("library:triage".to_string())
    );
    assert_eq!(route.prompt.as_deref(), Some("size the change"));
    let Some(permissions) = &route.permissions else {
        panic!("permissions went missing");
    };
    assert_eq!(rules(&permissions.allow), ["Read"]);
    assert_eq!(rules(&permissions.deny), ["Edit", "Write"]);
    assert_eq!(roundtrip(&workflow), workflow);
    assert_eq!(json_roundtrip(&workflow), workflow);
}

#[test]
fn edge_session_defaults_to_fresh() {
    let bare = parse(&two_agents(""));
    let fresh = parse(&two_agents("session = \"fresh\""));
    let continued = parse(&two_agents("session = \"continue\""));

    let written = to_toml(&fresh);

    assert_eq!(bare.edges[0].session, EdgeSession::Fresh);
    assert_eq!(fresh.edges[0].session, EdgeSession::Fresh);
    assert_eq!(continued.edges[0].session, EdgeSession::Continue);
    assert!(!written.contains("session"), "{written}");
    assert_eq!(fresh.fingerprint(), bare.fingerprint());
    assert_eq!(roundtrip(&continued), continued);
    assert!(to_toml(&continued).contains("session = \"continue\""));
}

#[test]
fn continue_into_a_shell_step_is_an_error() {
    let text = "name = \"M\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\n\n[[step]]\nid = \"b\"\nkind = \"shell\"\ncommand = \"true\"\n\n[[edge]]\nfrom = \"a\"\nto = \"b\"\nsession = \"continue\"\n";

    let diagnostics = match parse(text).validate() {
        Ok(valid) => panic!("expected Err, got {:#?}", valid.diagnostics()),
        Err(diagnostics) => diagnostics,
    };

    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic.id == DiagnosticId::ContinueNeedsSession
                && diagnostic.severity == Severity::Error
                && diagnostic.step.as_ref().map(StepId::as_str) == Some("b")
        }),
        "{diagnostics:#?}"
    );
}

const NEW_FIELDS: &str = r#"
name = "M"
start = "a"

[[step]]
id = "a"
kind = "agent"
harness = "codex"
skill = "project:plan"
permissions = { allow = ["Edit"], ask = ["Bash(rm *)"], deny = ["WebFetch"] }

[[step]]
id = "b"
kind = "agent"
harness = "codex"

[[edge]]
from = "a"
to = "b"
session = "continue"
"#;

#[test]
fn fingerprint_changes_with_skill_session_and_permissions() {
    let edits = [
        (
            "skill",
            r#"skill = "project:plan""#,
            r#"skill = "project:draft""#,
        ),
        ("no skill", "skill = \"project:plan\"\n", ""),
        ("session", r#"session = "continue""#, r#"session = "fresh""#),
        ("allow", r#"allow = ["Edit"]"#, r#"allow = ["Write"]"#),
        ("ask", r#"ask = ["Bash(rm *)"]"#, r#"ask = ["Bash"]"#),
        ("deny", r#"deny = ["WebFetch"]"#, r#"deny = ["WebSearch"]"#),
    ];
    let base = fingerprint(NEW_FIELDS);

    let unchanged: Vec<&str> = edits
        .iter()
        .filter(|(_, from, to)| fingerprint(&replace_once(NEW_FIELDS, from, to)) == base)
        .map(|(field, _, _)| *field)
        .collect();

    assert!(unchanged.is_empty(), "fingerprint ignores {unchanged:?}");
}

/// A workflow with none of #168's fields: an agent, a route and two shell steps.
const WITHOUT_NEW_FIELDS: &str = r#"name = "Plain"
start = "plan"

[[step]]
id = "plan"
kind = "agent"
harness = "claude-code"
prompt = "Write the plan"

[[step]]
id = "size"
kind = "route"
harness = "codex"
prompt = "Pick a size"

[[step]]
id = "small"
kind = "shell"
command = "just test"

[[step]]
id = "big"
kind = "shell"
command = "just e2e"

[[edge]]
from = "plan"
to = "size"

[[edge]]
from = "size"
to = "small"
on = "small"

[[edge]]
from = "size"
to = "big"
on = "big"
"#;

#[test]
fn workflow_without_new_fields_keeps_its_fingerprint() {
    // Computed on origin/main (ccc6c73) before #168.
    let on_main = "02382142ab6d7151617c3c2afab819266ec092956abfc2f47866396660dc5fd8";

    assert_eq!(fingerprint(WITHOUT_NEW_FIELDS).as_str(), on_main);
}

#[test]
fn old_permissions_device_is_an_error() {
    let text = agent_with("", "devices.permissions = { write = \"allow\" }");

    let error = parse_error(&text);

    assert_eq!(shape_path(&error), "step[0].devices.permissions");
}

// `max_phases` (#163): how many phases of a workflow a patch may have before
// only a person follows up into it.

fn valid(text: &str) -> pb_core::ValidWorkflow {
    match parse(text).validate() {
        Ok(valid) => valid,
        Err(diagnostics) => panic!("expected Ok, got {diagnostics:#?}"),
    }
}

#[test]
fn a_workflow_with_max_phases_loads() {
    let set = valid(&agent_with("max_phases = 3", ""));

    assert_eq!(set.max_phases(), 3);
}

#[test]
fn max_phases_defaults_to_one() {
    let absent = valid(&agent_with("", ""));
    let set = valid(&agent_with("max_phases = 3", ""));

    assert_eq!(absent.workflow().max_phases, None);
    assert_eq!(absent.max_phases(), 1);
    assert_eq!(set.workflow().max_phases, NonZeroU32::new(3));
    assert_eq!(set.max_phases(), 3);
}

#[test]
fn zero_max_phases_is_a_parse_error() {
    let error = parse_error(&agent_with("max_phases = 0", ""));

    assert_eq!(shape_path(&error), "max_phases");
}

#[test]
fn max_phases_round_trips_through_toml() {
    let workflow = parse(&agent_with("max_phases = 3", ""));

    let back = roundtrip(&workflow);

    assert_eq!(back.max_phases, NonZeroU32::new(3));
    assert_eq!(back, workflow);
}

#[test]
fn max_phases_enters_the_fingerprint_only_when_set() {
    let absent = fingerprint(&agent_with("", ""));
    let one = fingerprint(&agent_with("max_phases = 1", ""));
    let two = fingerprint(&agent_with("max_phases = 2", ""));

    assert_ne!(absent, one);
    assert_ne!(one, two);
}

#[test]
fn workflow_with_non_slug_outcome_fails_to_load() {
    let text = replace_once(
        MISSING_ON,
        "from = \"size\"\nto = \"work\"",
        "from = \"size\"\nto = \"work\"\non = \"Needs Work\"",
    );

    let error = parse_error(&text);

    assert_eq!(shape_path(&error), "edge[2].on");
    assert!(error.to_string().contains("lowercase"), "{error}");
}

// #205: a step's skill names its source.

#[test]
fn skill_ref_names_its_source() {
    let project = SkillRef::new("project:review");
    let library = SkillRef::new("library:review");

    let (project, library) = match (project, library) {
        (Ok(project), Ok(library)) => (project, library),
        other => panic!("expected two refs, got {other:?}"),
    };
    assert_eq!(project.source(), SkillSource::Project);
    assert_eq!(library.source(), SkillSource::Library);
    assert_eq!(project.name().as_str(), "review");
    assert_eq!(library.name().as_str(), "review");
}

#[test]
fn skill_ref_without_source_is_rejected() {
    let bad = [
        "review",
        ":review",
        "Project:review",
        "superpowers:brainstorm",
        "project:",
        "project:Review",
    ];

    for text in bad {
        assert!(SkillRef::new(text).is_err(), "{text}");
    }
}

#[test]
fn workflow_with_bare_skill_fails_to_load() {
    let error = parse_error(&agent_with("", "skill = \"review\""));

    assert_eq!(shape_path(&error), "step[0].skill");
    let message = shape_message(&error);
    assert!(message.contains("project:"), "{message}");
    assert!(message.contains("library:"), "{message}");
}

#[test]
fn skill_ref_round_trips() {
    let workflow = parse(&agent_with("", "skill = \"library:code-review\""));

    let text = to_toml(&workflow);

    assert!(text.contains("skill = \"library:code-review\""), "{text}");
    assert_eq!(roundtrip(&workflow), workflow);
    assert_eq!(json_roundtrip(&workflow), workflow);
}

#[test]
fn unknown_skill_source_names_the_known_ones() {
    let error = parse_error(&agent_with("", "skill = \"superpowers:brainstorm\""));

    assert_eq!(shape_path(&error), "step[0].skill");
    let message = shape_message(&error);
    assert!(message.contains("project"), "{message}");
    assert!(message.contains("library"), "{message}");
}

#[test]
fn skill_source_changes_the_fingerprint() {
    let project = fingerprint(&agent_with("", "skill = \"project:review\""));
    let library = fingerprint(&agent_with("", "skill = \"library:review\""));

    assert_ne!(project, library);
}

// #443: the `[conductor]` table.

const EVERY_KEY: &str = "harness = \"claude-code\"\nmodel = \"opus\"\neffort = \"high\"\nmilestones = [\"step-finished\", \"ask-opened\", \"phase-ended\"]\nskill = \"project:conduct\"\nprompt = \"watch tc\"\n";

/// One agent step, with `conductor`'s lines as its `[conductor]` table.
fn conducted(conductor: &str) -> String {
    format!(
        "name = \"C\"\nstart = \"a\"\n\n[conductor]\n{conductor}\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"claude-code\"\n"
    )
}

fn conductor_of(workflow: &Workflow) -> ConductorSpec {
    match &workflow.conductor {
        Some(conductor) => conductor.clone(),
        None => panic!("no conductor table"),
    }
}

#[test]
fn a_workflow_without_conductor_has_none() {
    let workflow = parse(FEATURE);

    assert_eq!(workflow.conductor, None);
}

#[test]
fn the_conductor_table_reads_every_key() {
    let workflow = parse(&conducted(EVERY_KEY));

    let conductor = conductor_of(&workflow);
    assert_eq!(conductor.harness, Some(HarnessId::ClaudeCode));
    assert_eq!(conductor.model.as_deref(), Some("opus"));
    assert_eq!(conductor.effort, Some(Effort::High));
    assert_eq!(
        conductor.milestones,
        [
            Milestone::StepFinished,
            Milestone::AskOpened,
            Milestone::PhaseEnded
        ]
    );
    assert_eq!(
        conductor.skill.map(|skill| skill.to_string()).as_deref(),
        Some("project:conduct")
    );
    assert_eq!(conductor.prompt.as_deref(), Some("watch tc"));
    assert_eq!(parse(&to_toml(&workflow)), workflow);
}

#[test]
fn an_unknown_conductor_key_is_refused_at_load() {
    let error = parse_error(&conducted("modle = \"opus\"\n"));

    assert_eq!(shape_path(&error), "conductor.modle");
}

#[test]
fn an_unknown_milestone_is_refused_at_load() {
    let error = parse_error(&conducted("milestones = [\"step-paused\"]\n"));

    assert!(
        shape_path(&error).starts_with("conductor.milestones"),
        "{error}"
    );
    assert!(shape_message(&error).contains("step-paused"), "{error}");
}

#[test]
fn a_duplicate_milestone_is_refused_at_load() {
    let error = parse_error(&conducted(
        "milestones = [\"ask-opened\", \"ask-opened\"]\n",
    ));

    assert!(
        shape_path(&error).starts_with("conductor.milestones"),
        "{error}"
    );
    assert!(shape_message(&error).contains("ask-opened"), "{error}");
}

#[test]
fn a_conductor_skill_needs_a_source() {
    let error = parse_error(&conducted("skill = \"conduct\"\n"));

    assert_eq!(shape_path(&error), "conductor.skill");
}

#[test]
fn milestones_default_to_all_four() {
    let unmarked = conductor_of(&parse(&conducted("model = \"opus\"\n")));
    let none = conductor_of(&parse(&conducted("milestones = []\n")));

    assert_eq!(
        unmarked.milestones,
        [
            Milestone::StepStarted,
            Milestone::StepFinished,
            Milestone::AskOpened,
            Milestone::PhaseEnded
        ]
    );
    assert!(none.milestones.is_empty());
}

#[test]
fn the_conductor_table_enters_the_fingerprint() {
    let bare_conducted = fingerprint(&conducted(""));
    let model = fingerprint(&conducted("model = \"opus\"\n"));
    let none = fingerprint(&conducted("model = \"opus\"\nmilestones = []\n"));

    assert_ne!(model, bare_conducted);
    assert_ne!(none, model);
    // An empty table changes nothing the workflow does.
    assert_eq!(
        fingerprint(&conducted("")),
        fingerprint(&conducted(
            "milestones = [\"step-started\", \"step-finished\", \"ask-opened\", \"phase-ended\"]\n"
        ))
    );
}

#[test]
fn the_conductor_table_round_trips_through_phase_started() {
    let workflow = parse(&conducted(EVERY_KEY));

    assert_eq!(json_roundtrip(&workflow), workflow);
}

#[test]
fn qa_an_empty_milestone_list_survives_toml() {
    let workflow = parse(&conducted("milestones = []\n"));

    let read = parse(&to_toml(&workflow));
    assert_eq!(read, workflow);
    assert_eq!(conductor_of(&read).milestones, []);
}
