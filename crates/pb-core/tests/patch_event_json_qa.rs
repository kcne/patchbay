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
            outcome: Outcome::Changes,
            at: at(4),
        },
        PatchEvent::RunCapReached {
            step: step("tc"),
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
fn fanout_steps_and_reviews_roundtrip_inside_patch_created() {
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
fn invalid_workflow_message_names_a_diagnostic() {
    let mut json = patch_created().to_json();
    workflow_of(&mut json).insert("start".to_string(), json!("nowhere"));

    let error = read_error(json);

    // A person reading the log needs to know what's wrong, not only how much.
    assert!(error.to_string().contains("nowhere"), "{error}");
}

// Second qa round: the externally tagged reader and the joined diagnostics.

#[test]
fn every_field_of_every_event_with_a_wrong_shape_is_named() {
    let mut unnamed = Vec::new();
    for event in every_event() {
        let event_type = event.type_name();
        let json = event.to_json();
        let keys: Vec<String> = match json.as_object() {
            Some(fields) => fields
                .keys()
                // `workflow` has its own reader and tests.
                .filter(|key| *key != "type" && *key != "v" && *key != "workflow")
                .cloned()
                .collect(),
            None => panic!("{event_type} isn't an object"),
        };
        for key in keys {
            for bad in [json!(null), json!({}), json!([1])] {
                let mut broken = json.clone();
                object(&mut broken).insert(key.clone(), bad.clone());
                match read_error(broken) {
                    EventReadError::Malformed {
                        event_type: Some(got),
                        message,
                    } if got == event_type => {
                        if !message.contains(&format!("`{key}`")) {
                            unnamed.push(format!("{event_type}.{key} = {bad}: {message}"));
                        }
                    }
                    other => {
                        panic!("{event_type}.{key} = {bad}: expected Malformed, got {other:?}")
                    }
                }
            }
        }
    }
    assert!(
        unnamed.is_empty(),
        "messages without the field:\n{}",
        unnamed.join("\n")
    );
}

#[test]
fn field_path_does_not_carry_the_type_prefix() {
    let mut json = every_event()
        .into_iter()
        .find(|event| event.type_name() == "StepEntered")
        .map(|event| event.to_json())
        .unwrap_or(Value::Null);
    object(&mut json).insert("run".to_string(), json!(0));

    let error = read_error(json);

    let EventReadError::Malformed { message, .. } = &error else {
        panic!("expected Malformed, got {error:?}");
    };
    assert!(message.starts_with("`run`: "), "{message}");
    assert!(!message.contains("StepEntered."), "{message}");
}

#[test]
fn built_in_outcome_name_reads_back_as_built_in() {
    let mut json = every_event()
        .into_iter()
        .find(|event| event.type_name() == "RunFinished")
        .map(|event| event.to_json())
        .unwrap_or(Value::Null);
    object(&mut json).insert("outcome".to_string(), json!("changes"));

    let event = read(json);

    let PatchEvent::RunFinished { outcome, .. } = event else {
        panic!("expected RunFinished, got {event:?}");
    };
    assert_eq!(outcome, Outcome::Changes);
}

#[test]
fn invalid_workflow_message_gives_every_diagnostic() {
    let mut json = patch_created().to_json();
    let workflow = workflow_of(&mut json);
    workflow.insert("start".to_string(), json!("nowhere"));
    let Some(Value::Array(edges)) = workflow.get_mut("edges") else {
        panic!("workflow has no edges array");
    };
    let Some(Value::Object(edge)) = edges.first_mut() else {
        panic!("workflow has no edge");
    };
    edge.insert("to".to_string(), json!("elsewhere"));

    let error = read_error(json);

    let EventReadError::InvalidWorkflow(diagnostics) = &error else {
        panic!("expected InvalidWorkflow, got {error:?}");
    };
    assert!(diagnostics.len() >= 2, "{diagnostics:?}");
    let shown = error.to_string();
    for diagnostic in diagnostics {
        assert!(shown.contains(&diagnostic.message), "{shown}");
    }
    assert!(
        shown.contains("nowhere") && shown.contains("elsewhere"),
        "{shown}"
    );
}

#[test]
fn malformed_workflow_message_keeps_its_path() {
    let mut json = patch_created().to_json();
    workflow_of(&mut json).insert("name".to_string(), json!(7));

    let error = read_error(json);

    assert_malformed(&error, Some("PatchCreated"), "workflow");
    assert!(error.to_string().contains("name"), "{error}");
}

#[test]
fn reading_ignores_where_type_and_v_sit() {
    for event in every_event() {
        let Value::Object(fields) = event.to_json() else {
            panic!("not an object");
        };
        // Rebuild with `type` and `v` last, as a hand-written log line might.
        let mut reordered = serde_json::Map::new();
        for (key, value) in &fields {
            if key != "type" && key != "v" {
                reordered.insert(key.clone(), value.clone());
            }
        }
        reordered.insert("v".to_string(), json!(1));
        reordered.insert("type".to_string(), json!(event.type_name()));

        assert_eq!(read(Value::Object(reordered)), event);
    }
}

#[test]
fn type_named_field_inside_fields_is_not_a_second_tag() {
    let mut json = json!({"type": "PatchHalted", "v": 1, "at": "2027-01-15T08:00:00Z"});
    object(&mut json).insert(
        "PatchCompleted".to_string(),
        json!({"at": "2027-01-15T08:00:00Z"}),
    );

    let error = read_error(json);

    assert_malformed(&error, Some("PatchHalted"), "PatchCompleted");
}

#[test]
fn workflow_of_the_wrong_shape_says_so_in_domain_words() {
    for bad in [json!(null), json!(7), json!(["qa"])] {
        let mut json = patch_created().to_json();
        object(&mut json).insert("workflow".to_string(), bad.clone());

        let error = read_error(json);

        let shown = error.to_string();
        assert!(!shown.contains("RawWorkflowJson"), "{bad}: {shown}");
        assert!(!shown.contains("`[0]`"), "{bad}: {shown}");
    }
}

#[test]
fn workflow_not_an_object_message_has_no_empty_path() {
    for bad in [json!(null), json!(7), json!(["qa"])] {
        let mut json = patch_created().to_json();
        object(&mut json).insert("workflow".to_string(), bad.clone());

        let error = read_error(json);

        assert_malformed(&error, Some("PatchCreated"), "object");
        let shown = error.to_string();
        assert!(!shown.contains("``"), "{bad}: {shown}");
        assert!(!shown.contains(": :"), "{bad}: {shown}");
    }
}

#[test]
fn workflow_step_that_is_not_an_object_names_its_index() {
    for bad in [json!(1), json!(null), json!(["agent"])] {
        let mut json = patch_created().to_json();
        let Some(Value::Array(steps)) = workflow_of(&mut json).get_mut("steps") else {
            panic!("workflow has no steps array");
        };
        steps[1] = bad;

        let error = read_error(json);

        assert_malformed(&error, Some("PatchCreated"), "steps[1]");
    }
}

#[test]
fn workflow_bad_layout_key_or_position_names_layout() {
    for bad in [
        json!({"": [0, 0]}),
        json!({"plan": [1]}),
        json!({"plan": [1, 2, 3]}),
        json!({"plan": "top-left"}),
        json!({"plan": [0, 4_294_967_296_i64]}),
        json!([]),
    ] {
        let mut json = patch_created().to_json();
        workflow_of(&mut json).insert("layout".to_string(), bad.clone());

        let error = read_error(json);

        assert_malformed(&error, Some("PatchCreated"), "layout");
    }
}

#[test]
fn workflow_empty_ids_are_malformed_and_named() {
    for key in ["id", "start"] {
        let mut json = patch_created().to_json();
        workflow_of(&mut json).insert(key.to_string(), json!(""));

        let error = read_error(json);

        assert_malformed(&error, Some("PatchCreated"), key);
    }
}

#[test]
fn workflow_with_no_steps_is_an_invalid_workflow() {
    let mut json = patch_created().to_json();
    let workflow = workflow_of(&mut json);
    workflow.insert("steps".to_string(), json!([]));
    workflow.insert("edges".to_string(), json!([]));
    workflow.insert("layout".to_string(), json!({}));

    let error = read_error(json);

    assert!(
        matches!(error, EventReadError::InvalidWorkflow(ref diagnostics) if !diagnostics.is_empty()),
        "{error:?}"
    );
}

#[test]
fn run_caps_reviews_and_joins_roundtrip_inside_patch_created() {
    let text = r#"
name = "Caps"
start = "plan"
max_runs = 5

[[step]]
id = "plan"
kind = "agent"
harness = "claude-code"
max_runs = 2
review = { by = "judge", judge = { harness = "codex", model = "gpt-5.3" }, rounds = 4, scope = "sweep" }

[[step]]
id = "takes"
kind = "fanout"
mode = "takes"
lanes = [{ harness = "codex" }, { harness = "claude-code" }]
join = { pick = "judge", judge = { harness = "codex" }, criteria = "Smallest diff" }
review = { by = "human" }

[[step]]
id = "parts"
kind = "fanout"
mode = "parts"
count = 2
join = { merge = "git", on_conflict = "agent" }

[[edge]]
from = "plan"
to = "takes"

[[edge]]
from = "plan"
to = "plan"
on = "changes"

[[edge]]
from = "takes"
to = "parts"
"#;
    let event = patch_created_with(valid(text));

    let json = event.to_json();

    assert_eq!(read(json.clone()), event);
    assert_eq!(read(json.clone()).to_json(), json);
}

#[test]
fn pinned_workflow_edge_with_loop_cap_is_malformed() {
    let mut json = patch_created_with(valid(FEATURE)).to_json();
    let edges = workflow_of(&mut json)
        .get_mut("edges")
        .and_then(Value::as_array_mut)
        .unwrap_or_else(|| panic!("the pinned workflow has no edges"));
    let Some(Value::Object(edge)) = edges.first_mut() else {
        panic!("first edge is not an object");
    };
    edge.insert("loop_cap".to_string(), json!(2));

    let error = read_error(json);

    assert_malformed(&error, Some("PatchCreated"), "loop_cap");
}
