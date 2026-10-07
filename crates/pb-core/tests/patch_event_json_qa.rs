//! Edge cases for writing patch events as JSON and reading them back (#125, qa).

use std::path::PathBuf;

use jiff::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;

use pb_core::{
    AskId, AskKind, Autonomy, Branch, Brief, CustomOutcome, EdgeId, EventReadError, Outcome,
    PatchEvent, PatchId, RunNumber, StepId, TerminalId, TerminalKind, ValidWorkflow, Workflow,
    WorkflowId,
};

const FEATURE: &str = include_str!("fixtures/feature.toml");
const FANOUT: &str = include_str!("fixtures/fanout.toml");

fn valid(text: &str) -> ValidWorkflow {
    let id = match WorkflowId::new("qa") {
        Ok(id) => id,
        Err(error) => panic!("bad workflow id: {error}"),
    };
    let workflow = match Workflow::from_toml(id, text) {
        Ok(workflow) => workflow,
        Err(error) => panic!("parse failed: {error}"),
    };
    match workflow.validate() {
        Ok(workflow) => workflow,
        Err(diagnostics) => panic!("fixture doesn't validate: {diagnostics:?}"),
    }
}

fn step(id: &str) -> StepId {
    match StepId::new(id) {
        Ok(id) => id,
        Err(error) => panic!("bad step id `{id}`: {error}"),
    }
}

fn run(number: u32) -> RunNumber {
    match RunNumber::try_from(number) {
        Ok(run) => run,
        Err(error) => panic!("bad run number {number}: {error}"),
    }
}

fn at(second: i64) -> Timestamp {
    match Timestamp::from_second(1_800_000_000 + second) {
        Ok(at) => at,
        Err(error) => panic!("bad timestamp: {error}"),
    }
}

fn branch() -> Branch {
    Branch::new("pb/rate-limit")
}

fn patch_created_with(workflow: ValidWorkflow) -> PatchEvent {
    PatchEvent::PatchCreated {
        patch: PatchId::from_uuid(Uuid::from_u128(1)),
        workflow_fingerprint: workflow.workflow().fingerprint(),
        workflow: Box::new(workflow),
        brief: Brief::new("Rate-limit the API"),
        branch: branch(),
        autonomy: Autonomy::Bypass,
        at: at(0),
    }
}

fn patch_created() -> PatchEvent {
    patch_created_with(valid(FEATURE))
}

/// One event of each of the 12 kinds, with values the acceptance tests don't use.
fn every_event() -> Vec<PatchEvent> {
    vec![
        patch_created(),
        PatchEvent::WorktreeRequested {
            branch: branch(),
            at: at(0),
        },
        PatchEvent::WorktreeReady {
            path: PathBuf::from("/worktrees/ünïcode dir/rate-limit"),
            branch: branch(),
            at: at(1),
        },
        PatchEvent::StepEntered {
            step: step("plan"),
            run: run(u32::MAX),
            at: at(1),
        },
        PatchEvent::TerminalRequested {
            step: step("tc"),
            run: run(1),
            kind: TerminalKind::Shell,
            at: at(1),
        },
        PatchEvent::AskRaised {
            ask: AskId::from_uuid(Uuid::from_u128(u128::MAX)),
            kind: AskKind::Overlap,
            step: step("review"),
            run: run(2),
            text: String::new(),
            at: at(2),
        },
        PatchEvent::RunStarted {
            terminal: TerminalId::from_uuid(Uuid::from_u128(7)),
            step: step("plan"),
            run: run(1),
            at: at(3),
        },
        PatchEvent::RunFinished {
            step: step("route"),
            run: run(3),
            outcome: Outcome::Custom(match CustomOutcome::new("small") {
                Ok(outcome) => outcome,
                Err(error) => panic!("bad custom outcome: {error}"),
            }),
            at: at(4),
        },
        PatchEvent::EdgeTaken {
            edge: EdgeId::new(u32::MAX),
            outcome: Outcome::Discard,
            at: at(4),
        },
        PatchEvent::LoopCapReached {
            edge: EdgeId::new(0),
            at: at(5),
        },
        PatchEvent::PatchHalted { at: at(5) },
        PatchEvent::PatchCompleted { at: at(6) },
    ]
}

fn read(value: Value) -> PatchEvent {
    match PatchEvent::from_json(value.clone()) {
        Ok(event) => event,
        Err(error) => panic!("couldn't read {value}: {error}"),
    }
}

fn read_error(value: Value) -> EventReadError {
    match PatchEvent::from_json(value.clone()) {
        Ok(event) => panic!("expected a read error for {value}, read {event:?}"),
        Err(error) => error,
    }
}

fn object(value: &mut Value) -> &mut serde_json::Map<String, Value> {
    let shown = value.to_string();
    match value.as_object_mut() {
        Some(object) => object,
        None => panic!("expected a JSON object, got {shown}"),
    }
}

fn workflow_of(json: &mut Value) -> &mut serde_json::Map<String, Value> {
    match object(json).get_mut("workflow") {
        Some(workflow) => object(workflow),
        None => panic!("PatchCreated has no `workflow`"),
    }
}

fn assert_malformed(error: &EventReadError, event_type: Option<&str>, needle: &str) {
    match error {
        EventReadError::Malformed {
            event_type: got,
            message,
        } => {
            assert_eq!(got.as_deref(), event_type, "{error}");
            assert!(message.contains(needle), "`{needle}` not in {message}");
        }
        other => panic!("expected Malformed, got {other:?}"),
    }
}

#[test]
fn unusual_values_roundtrip() {
    for event in every_event() {
        assert_eq!(read(event.to_json()), event);
    }
}

#[test]
fn fanout_pick_and_merge_steps_roundtrip_inside_patch_created() {
    for text in [FEATURE, FANOUT] {
        let event = patch_created_with(valid(text));

        assert_eq!(read(event.to_json()), event);
    }
}

#[test]
fn encoding_is_stable_after_a_roundtrip() {
    for event in every_event() {
        let json = event.to_json();

        assert_eq!(read(json.clone()).to_json(), json);
    }
}

#[test]
fn sub_second_timestamp_roundtrips() {
    let at = match Timestamp::new(1_800_000_000, 123_456_789) {
        Ok(at) => at,
        Err(error) => panic!("bad timestamp: {error}"),
    };
    let event = PatchEvent::PatchHalted { at };

    assert_eq!(read(event.to_json()), event);
}

#[test]
fn timestamp_with_offset_reads_as_the_same_instant() {
    let json = json!({"type": "PatchHalted", "v": 1, "at": "2027-01-15T10:00:00+02:00"});

    assert_eq!(read(json), PatchEvent::PatchHalted { at: at(0) });
}

#[test]
fn non_rfc3339_at_is_malformed() {
    for bad in [json!("yesterday"), json!(1_800_000_000), json!(null)] {
        let error = read_error(json!({"type": "PatchCompleted", "v": 1, "at": bad}));

        assert_malformed(&error, Some("PatchCompleted"), "");
    }
}

#[test]
fn non_object_is_malformed_without_type() {
    for value in [
        json!(null),
        json!([]),
        json!("PatchHalted"),
        json!(1),
        json!([{"type": "PatchHalted", "v": 1}]),
    ] {
        let error = read_error(value);

        assert_malformed(&error, None, "");
    }
}

#[test]
fn missing_or_non_string_type_is_malformed() {
    for fields in [
        json!({"v": 1, "at": "2027-01-15T08:00:00Z"}),
        json!({"type": 3, "v": 1, "at": "2027-01-15T08:00:00Z"}),
        json!({"type": null, "v": 1, "at": "2027-01-15T08:00:00Z"}),
        json!({"type": ["PatchHalted"], "v": 1, "at": "2027-01-15T08:00:00Z"}),
    ] {
        let error = read_error(fields);

        assert_malformed(&error, None, "type");
    }
}

#[test]
fn type_is_case_sensitive() {
    let error = read_error(json!({"type": "patchHalted", "v": 1, "at": "2027-01-15T08:00:00Z"}));

    assert_eq!(
        error,
        EventReadError::UnknownType("patchHalted".to_string())
    );
}

#[test]
fn unknown_type_is_told_before_a_bad_version() {
    for v in [json!(2), json!("1"), json!(null), json!(-1)] {
        let error = read_error(json!({"type": "Nope", "v": v}));

        assert_eq!(error, EventReadError::UnknownType("Nope".to_string()));
    }
    let error = read_error(json!({"type": "Nope"}));
    assert_eq!(error, EventReadError::UnknownType("Nope".to_string()));
}

#[test]
fn version_zero_and_huge_are_unsupported() {
    for v in [0, u64::MAX] {
        let mut json = PatchEvent::PatchCompleted { at: at(0) }.to_json();
        object(&mut json).insert("v".to_string(), json!(v));

        let error = read_error(json);

        assert_eq!(
            error,
            EventReadError::UnsupportedVersion {
                event_type: "PatchCompleted".to_string(),
                v,
            }
        );
    }
}

#[test]
fn version_checked_before_fields() {
    // A v2 event may have any shape; it must still say "no reader for v2",
    // not "malformed", so pb-store knows to upcast it.
    let error = read_error(json!({"type": "RunFinished", "v": 2, "brand_new": true}));

    assert_eq!(
        error,
        EventReadError::UnsupportedVersion {
            event_type: "RunFinished".to_string(),
            v: 2,
        }
    );
}

#[test]
fn missing_or_non_integer_version_is_malformed() {
    for v in [
        None,
        Some(json!("1")),
        Some(json!(1.0)),
        Some(json!(1.5)),
        Some(json!(-1)),
        Some(json!(null)),
        Some(json!(true)),
    ] {
        let mut json = PatchEvent::PatchHalted { at: at(0) }.to_json();
        let fields = object(&mut json);
        fields.remove("v");
        if let Some(v) = v {
            fields.insert("v".to_string(), v);
        }

        let error = read_error(json);

        assert_malformed(&error, Some("PatchHalted"), "v");
    }
}

#[test]
fn extra_field_on_any_event_is_malformed() {
    for event in every_event() {
        let mut json = event.to_json();
        object(&mut json).insert("surprise".to_string(), json!(1));

        let error = read_error(json);

        assert_malformed(&error, Some(event.type_name()), "surprise");
    }
}

#[test]
fn missing_field_on_any_event_is_malformed_and_named() {
    for event in every_event() {
        let original = event.to_json();
        let Some(fields) = original.as_object() else {
            panic!("not an object: {original}");
        };
        for key in fields.keys().filter(|key| *key != "type" && *key != "v") {
            let mut json = original.clone();
            object(&mut json).remove(key);

            let error = read_error(json);

            assert_malformed(&error, Some(event.type_name()), key);
        }
    }
}

#[test]
fn another_events_field_is_not_accepted() {
    // `kind` is a field of TerminalRequested and AskRaised, never of StepEntered.
    let mut json = PatchEvent::StepEntered {
        step: step("plan"),
        run: run(1),
        at: at(0),
    }
    .to_json();
    object(&mut json).insert("kind".to_string(), json!("agent"));

    let error = read_error(json);

    assert_malformed(&error, Some("StepEntered"), "kind");
}

#[test]
#[ignore = "qa: Malformed message doesn't name a top-level field whose value is bad"]
fn bad_field_values_are_malformed_and_named() {
    let cases = [
        ("TerminalRequested", "kind", json!("robot")),
        ("AskRaised", "kind", json!("Review")),
        ("AskRaised", "ask", json!("not-a-uuid")),
        ("StepEntered", "step", json!("")),
        ("StepEntered", "run", json!(0)),
        ("PatchCreated", "autonomy", json!("yolo")),
        ("PatchCreated", "workflow_fingerprint", json!(7)),
        ("RunFinished", "outcome", json!(3)),
        ("EdgeTaken", "edge", json!(-1)),
        ("PatchCompleted", "at", json!("yesterday")),
        ("PatchCompleted", "at", json!(1_800_000_000)),
    ];
    let mut unnamed = Vec::new();
    for (event_type, key, bad) in cases {
        let Some(event) = every_event()
            .into_iter()
            .find(|event| event.type_name() == event_type)
        else {
            panic!("no {event_type} in every_event");
        };
        let mut json = event.to_json();
        object(&mut json).insert(key.to_string(), bad.clone());

        match read_error(json) {
            EventReadError::Malformed {
                event_type: Some(got),
                message,
            } if got == event_type => {
                if !message.contains(&format!("`{key}`")) {
                    unnamed.push(format!("{event_type}.{key} = {bad}: {message}"));
                }
            }
            other => panic!("{event_type}.{key} = {bad}: expected Malformed, got {other:?}"),
        }
    }

    assert!(
        unnamed.is_empty(),
        "messages without the field:\n{}",
        unnamed.join("\n")
    );
}

#[test]
fn workflow_layout_and_id_edits_keep_the_fingerprint_and_read_back() {
    // Layout and id are outside the fingerprint (D10): an edit to them reads
    // fine and is kept, so the canvas shows what was stored.
    let mut json = patch_created().to_json();
    let workflow = workflow_of(&mut json);
    workflow.insert("id".to_string(), json!("renamed"));
    workflow.insert("layout".to_string(), json!({"plan": [-5, 7]}));

    let PatchEvent::PatchCreated { workflow, .. } = read(json) else {
        panic!("not a PatchCreated");
    };

    assert_eq!(workflow.workflow().id.as_str(), "renamed");
    assert_eq!(workflow.workflow().layout.0.len(), 1);
    assert_eq!(
        workflow.workflow().layout.0.get(&step("plan")),
        Some(&[-5, 7])
    );
}

#[test]
fn workflow_edit_that_changes_behaviour_is_a_fingerprint_mismatch() {
    let mut json = patch_created().to_json();
    let workflow = workflow_of(&mut json);
    workflow.insert("name".to_string(), json!("Renamed feature"));

    let error = read_error(json);

    assert!(
        matches!(error, EventReadError::FingerprintMismatch { .. }),
        "{error:?}"
    );
}

#[test]
fn invalid_workflow_wins_over_a_fingerprint_mismatch() {
    let mut json = patch_created().to_json();
    workflow_of(&mut json).insert("start".to_string(), json!("nowhere"));

    let error = read_error(json);

    assert!(
        matches!(error, EventReadError::InvalidWorkflow(ref diagnostics) if !diagnostics.is_empty()),
        "{error:?}"
    );
}

#[test]
fn workflow_missing_a_key_is_malformed() {
    for key in ["id", "name", "start", "steps", "edges", "layout"] {
        let mut json = patch_created().to_json();
        workflow_of(&mut json).remove(key);

        let error = read_error(json);

        assert_malformed(&error, Some("PatchCreated"), key);
    }
}

#[test]
fn workflow_unknown_key_is_malformed() {
    let mut json = patch_created().to_json();
    workflow_of(&mut json).insert("version".to_string(), json!(2));

    let error = read_error(json);

    assert_malformed(&error, Some("PatchCreated"), "version");
}

#[test]
fn workflow_not_an_object_is_malformed() {
    for bad in [json!(null), json!("feature"), json!([])] {
        let mut json = patch_created().to_json();
        object(&mut json).insert("workflow".to_string(), bad);

        let error = read_error(json);

        assert_malformed(&error, Some("PatchCreated"), "workflow");
    }
}

#[test]
fn workflow_step_with_unknown_or_missing_kind_names_its_path() {
    let cases = [
        (Some(json!("robot")), "steps[0].kind"),
        (Some(json!(1)), "steps[0].kind"),
        (None, "steps[0]"),
    ];
    for (kind, path) in cases {
        let mut json = patch_created().to_json();
        let Some(Value::Array(steps)) = workflow_of(&mut json).get_mut("steps") else {
            panic!("workflow has no steps array");
        };
        let first = object(&mut steps[0]);
        first.remove("kind");
        if let Some(kind) = kind {
            first.insert("kind".to_string(), kind);
        }

        let error = read_error(json);

        assert_malformed(&error, Some("PatchCreated"), path);
    }
}

#[test]
fn workflow_step_key_of_another_kind_is_malformed() {
    // `command` belongs to shell steps; feature's first step is an agent.
    let mut json = patch_created().to_json();
    let Some(Value::Array(steps)) = workflow_of(&mut json).get_mut("steps") else {
        panic!("workflow has no steps array");
    };
    object(&mut steps[0]).insert("command".to_string(), json!("just test"));

    let error = read_error(json);

    assert_malformed(&error, Some("PatchCreated"), "steps[0].command");
}

#[test]
fn workflow_edge_unknown_key_names_its_path() {
    let mut json = patch_created().to_json();
    let Some(Value::Array(edges)) = workflow_of(&mut json).get_mut("edges") else {
        panic!("workflow has no edges array");
    };
    object(&mut edges[0]).insert("weight".to_string(), json!(1));

    let error = read_error(json);

    assert_malformed(&error, Some("PatchCreated"), "edges[0]");
}

#[test]
fn malformed_message_names_the_event_type() {
    let error = read_error(json!({"type": "RunStarted", "v": 1}));

    assert!(error.to_string().contains("RunStarted"), "{error}");
}

#[test]
#[ignore = "qa: InvalidWorkflow's message gives only the diagnostic count"]
fn invalid_workflow_message_names_a_diagnostic() {
    let mut json = patch_created().to_json();
    workflow_of(&mut json).insert("start".to_string(), json!("nowhere"));

    let error = read_error(json);

    // A person reading the log needs to know what's wrong, not only how much.
    assert!(error.to_string().contains("nowhere"), "{error}");
}
