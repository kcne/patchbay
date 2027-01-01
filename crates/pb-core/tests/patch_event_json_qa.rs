//! Edge cases for patch events as stored JSON (#153, qa).

use std::fmt::Debug;
use std::path::PathBuf;

use jiff::Timestamp;
use pb_core::{
    ActionTaken, AskId, AskKind, Autonomy, Branch, Brief, By, CustomOutcome, Decider, Driver,
    EdgeId, EventReadError, LaneId, Origin, Outcome, Patch, PatchCommand, PatchEvent, PatchId,
    PatchState, PatchWant, PhaseNumber, RunKey, RunNumber, RunSegment, SessionId, SpawnedBy, Step,
    StepId, StepKind, StepMode, TerminalId, ValidWorkflow, Via, Why, WorkdirSpec, Workflow,
    WorkflowId,
};
use proptest::prelude::*;
use serde_json::{Map, Value, json};
use uuid::Uuid;

const FEATURE: &str = include_str!("fixtures/feature.toml");
const FANOUT: &str = include_str!("fixtures/fanout.toml");
const EVERY_FIELD: &str = include_str!("fixtures/every_field.toml");
/// Taken from the build before interactive became the default.
const OLD_FINGERPRINT: &str = "027fb0f25d0a2b3f9a7ca931c1c3e1681ae6aa2c194e007999382da14cc6fc82";

fn ok<T, E: Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("unexpected error: {error:?}"),
    }
}

fn workflow(text: &str) -> ValidWorkflow {
    let id = ok(WorkflowId::new("qa"));
    ok(ok(Workflow::from_toml(id, text)).validate())
}

fn at(second: i64) -> Timestamp {
    ok(Timestamp::from_second(1_800_000_000 + second))
}

fn key(id: &str, n: u32) -> RunKey {
    RunKey::graph(
        PhaseNumber::FIRST,
        ok(StepId::new(id)),
        ok(RunNumber::new(n)),
    )
}

fn custom(name: &str) -> Outcome {
    Outcome::Custom(ok(CustomOutcome::new(name)))
}

fn terminal(n: u128) -> TerminalId {
    TerminalId::from_uuid(Uuid::from_u128(1000 + n))
}

fn ask(n: u128) -> AskId {
    AskId::from_uuid(Uuid::from_u128(2000 + n))
}

fn read_error(value: Value) -> EventReadError {
    match PatchEvent::from_json(value) {
        Ok(event) => panic!("expected a read error, read {event:?}"),
        Err(error) => error,
    }
}

fn malformed_message(error: EventReadError) -> String {
    match error {
        EventReadError::Malformed { message, .. } => message,
        other => panic!("expected Malformed, got {other:?}"),
    }
}

fn object(value: &mut Value) -> &mut Map<String, Value> {
    match value.as_object_mut() {
        Some(object) => object,
        None => panic!("expected a JSON object"),
    }
}

/// Writes the event as a log line and reads the line back.
fn through_a_line(event: &PatchEvent) -> PatchEvent {
    let line = event.to_json().to_string();
    let value: Value = ok(serde_json::from_str(&line));
    match PatchEvent::from_json(value) {
        Ok(event) => event,
        Err(error) => panic!("couldn't read {line}: {error}"),
    }
}

fn phase_started(text: &str) -> PatchEvent {
    let workflow = workflow(text);
    PatchEvent::PhaseStarted {
        phase: PhaseNumber::FIRST,
        driver: Driver::Workflow(Box::new(workflow)),
        origin: Origin::Brief,
        input: None,
        at: at(0),
    }
}

fn ask_opened(why: Option<Why>) -> PatchEvent {
    PatchEvent::AskOpened {
        ask: ask(1),
        kind: AskKind::Next,
        run: Some(key("impl", 1)),
        why,
        text: "next?".to_string(),
        choices: vec![],
        at: at(1),
    }
}

fn answered(action: Option<ActionTaken>) -> PatchEvent {
    PatchEvent::Answered {
        ask: Some(ask(1)),
        choice: Some("yes".to_string()),
        text: Some("Go on".to_string()),
        action,
        review: None,
        by: By::Person,
        via: Via::App,
        at: at(2),
    }
}

/// One of each event, each with every optional field set.
fn one_of_each() -> Vec<PatchEvent> {
    vec![
        PatchEvent::PatchOpened {
            name: ok(pb_core::PatchName::new("rate-limit")),
            patch: PatchId::from_uuid(Uuid::from_u128(1)),
            brief: Brief::new("brief"),
            workdir: worktree_spec(),
            branch: Branch::new("pb/qa"),
            autonomy: Autonomy::Manual,
            by: pb_core::By::Person,
            parent: None,
            at: at(0),
        },
        phase_started(FEATURE),
        PatchEvent::WorkdirReady {
            path: PathBuf::from("/w"),
            branch: Branch::new("pb/qa"),
            base: None,
            at: at(1),
        },
        PatchEvent::RunSpawned {
            key: key("impl", 2),
            parent: None,
            by: SpawnedBy::Answer { ask: Some(ask(1)) },
            seq: 1,
            note: Some("Smaller steps".to_string()),
            session: Some(ok(SessionId::new("session-1"))),
            at: at(1),
        },
        PatchEvent::TerminalStarted {
            key: key("impl", 1),
            terminal: terminal(1),
            restore_point: None,
            at: at(1),
        },
        PatchEvent::RunDone {
            key: key("impl", 1),
            outcome: Some(Outcome::Success),
            handoff: None,
            restore_point: None,
            at: at(1),
        },
        PatchEvent::EdgeTaken {
            from: key("impl", 1),
            edge: EdgeId::new(0),
            outcome: Outcome::Success,
            at: at(1),
        },
        ask_opened(Some(Why::Cap)),
        answered(Some(ActionTaken::Rerun { from_start: true })),
    ]
}

// Unknown fields: every event type, not only RunSpawned.

#[test]
fn every_event_type_rejects_an_unknown_field() {
    for event in one_of_each() {
        let mut json = event.to_json();
        object(&mut json).insert("extra".to_string(), json!(1));

        let message = malformed_message(read_error(json));

        assert!(message.contains("extra"), "{message}");
    }
}

#[test]
fn kind_tagged_field_rejects_an_unknown_field_and_kind() {
    let mut extra = ask_opened(Some(Why::Cap)).to_json();
    object(&mut extra).insert("why".to_string(), json!({"kind": "cap", "x": 1}));
    let mut unknown_kind = ask_opened(Some(Why::Cap)).to_json();
    object(&mut unknown_kind).insert("why".to_string(), json!({"kind": "stuck"}));
    let mut bare = ask_opened(Some(Why::Cap)).to_json();
    object(&mut bare).insert("why".to_string(), json!("cap"));

    let extra_message = malformed_message(read_error(extra));
    let kind_message = malformed_message(read_error(unknown_kind));
    let bare_message = malformed_message(read_error(bare));

    assert!(extra_message.starts_with("`why`"), "{extra_message}");
    assert!(kind_message.starts_with("`why"), "{kind_message}");
    assert!(bare_message.starts_with("`why`"), "{bare_message}");
}

// Required fields and shapes.

#[test]
fn null_or_missing_required_field_is_malformed() {
    for event in one_of_each() {
        let mut nulled = event.to_json();
        object(&mut nulled).insert("at".to_string(), Value::Null);
        let mut missing = event.to_json();
        object(&mut missing).remove("at");

        let nulled_message = malformed_message(read_error(nulled));
        let missing_message = malformed_message(read_error(missing));

        assert!(nulled_message.contains("at"), "{nulled_message}");
        assert!(missing_message.contains("at"), "{missing_message}");
    }
}

#[test]
fn missing_optional_field_is_malformed_not_none() {
    let optional = [
        "base",
        "parent",
        "restore_point",
        "outcome",
        "key",
        "run",
        "why",
        "note",
        "session",
        "choice",
        "text",
        "action",
    ];
    let mut removed = 0;
    for event in one_of_each() {
        for field in optional {
            let mut missing = event.to_json();
            if object(&mut missing).remove(field).is_none() {
                continue;
            }
            removed += 1;

            let message = malformed_message(read_error(missing));

            assert!(message.contains(field), "{field}: {message}");
        }
    }
    assert!(removed >= optional.len(), "removed only {removed} fields");
}

#[test]
fn not_an_object_or_untyped_is_malformed_without_a_type() {
    for value in [
        json!([]),
        json!("RunSpawned"),
        json!(null),
        json!({"v": 1}),
        json!({"type": 7, "v": 1}),
    ] {
        let error = read_error(value.clone());

        assert!(
            matches!(
                error,
                EventReadError::Malformed {
                    event_type: None,
                    ..
                }
            ),
            "{value}: {error:?}"
        );
    }
}

#[test]
fn version_that_is_not_one_is_never_read_as_one() {
    for v in [json!(1.0), json!(1.5), json!(-1), json!(null), json!([1])] {
        let mut json = ask_opened(None).to_json();
        object(&mut json).insert("v".to_string(), v.clone());

        let error = read_error(json);

        assert!(
            matches!(error, EventReadError::Malformed { .. }),
            "v = {v}: {error:?}"
        );
    }
    let mut zero = ask_opened(None).to_json();
    object(&mut zero).insert("v".to_string(), json!(0));
    assert_eq!(
        read_error(zero),
        EventReadError::UnsupportedVersion {
            event_type: "AskOpened".to_string(),
            v: 0
        }
    );
}

#[test]
fn unknown_type_wins_over_a_bad_version() {
    let error = read_error(json!({"type": "PatchCreated"}));

    assert_eq!(
        error,
        EventReadError::UnknownType("PatchCreated".to_string())
    );
}

#[test]
fn phase_zero_is_malformed() {
    let mut json = phase_started(FEATURE).to_json();
    object(&mut json).insert("phase".to_string(), json!(0));

    let message = malformed_message(read_error(json));

    assert!(message.starts_with("`phase`"), "{message}");
}

#[test]
fn unknown_action_or_via_is_malformed() {
    // Actions and clients have a shape since #167; one no build knows is rejected.
    let mut action = answered(None).to_json();
    object(&mut action).insert("action".to_string(), json!({"kind": "retry"}));
    let mut via = answered(None).to_json();
    object(&mut via).insert("via".to_string(), json!("a2a"));

    let action_message = malformed_message(read_error(action));
    let via_message = malformed_message(read_error(via));

    assert!(action_message.starts_with("`action"), "{action_message}");
    assert!(via_message.starts_with("`via"), "{via_message}");
}

#[test]
fn non_slug_step_in_a_stored_key_is_malformed() {
    for bad in [
        "p1/Impl#1",
        "p1/a.b.c#1",
        "p1/impl#01",
        "p1/impl#1#2",
        " p1/impl#1",
    ] {
        let mut json = ask_opened(None).to_json();
        object(&mut json).insert("run".to_string(), json!(bad));

        let message = malformed_message(read_error(json));

        assert!(message.starts_with("`run`"), "`{bad}`: {message}");
    }
}

// PhaseStarted pins the workflow in full.

#[test]
fn phase_started_round_trips_every_fixture_workflow() {
    let mut read = 0;
    for text in [FEATURE, FANOUT, EVERY_FIELD] {
        let id = ok(WorkflowId::new("qa"));
        let Ok(valid) = ok(Workflow::from_toml(id, text)).validate() else {
            continue;
        };
        read += 1;
        let event = PatchEvent::PhaseStarted {
            phase: PhaseNumber::FIRST,
            driver: Driver::Workflow(Box::new(valid)),
            origin: Origin::Brief,
            input: None,
            at: at(0),
        };

        assert_eq!(through_a_line(&event), event);
    }
    assert!(read >= 2, "only {read} fixtures validate");
}

#[test]
fn moved_layout_keeps_the_fingerprint() {
    // D10: layout isn't part of the fingerprint, so a stored workflow whose
    // layout differs still reads.
    let mut json = phase_started(FEATURE).to_json();
    let Some(workflow) = object(&mut json).get_mut("workflow") else {
        panic!("no workflow");
    };
    object(workflow).insert("layout".to_string(), json!({"plan": [0, 0]}));

    assert!(PatchEvent::from_json(json).is_ok());
}

#[test]
fn a_stored_workflow_without_mode_reads_back_interactive() {
    // A log line from before interactive became the default: the pinned
    // workflow has no `mode`, and its fingerprint was taken without one.
    let text = "name = \"W\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"claude-code\"\n";
    let mut json = phase_started(text).to_json();
    assert!(!json.to_string().contains("\"mode\""), "{json}");
    object(&mut json).insert("workflow_fingerprint".to_string(), json!(OLD_FINGERPRINT));

    let event = ok(PatchEvent::from_json(json));

    let PatchEvent::PhaseStarted {
        driver: Driver::Workflow(workflow),
        ..
    } = event
    else {
        panic!("expected a workflow phase");
    };
    match &workflow.workflow().steps[..] {
        [Step::Agent(step)] => assert_eq!(step.mode, StepMode::Interactive),
        other => panic!("expected one agent step, got {other:?}"),
    }
}

#[test]
fn bad_stored_workflow_names_its_path_under_workflow() {
    let mut json = phase_started(FEATURE).to_json();
    let Some(workflow) = object(&mut json).get_mut("workflow") else {
        panic!("no workflow");
    };
    object(workflow).insert("start".to_string(), json!("Not A Slug"));

    let message = malformed_message(read_error(json));

    assert!(message.starts_with("`workflow"), "{message}");
}

#[test]
fn custom_outcomes_round_trip_in_every_event_that_holds_one() {
    let events = [
        PatchEvent::RunDone {
            key: key("route", 1),
            outcome: Some(custom("small")),
            handoff: None,
            restore_point: None,
            at: at(1),
        },
        PatchEvent::EdgeTaken {
            from: key("route", 1),
            edge: EdgeId::new(2),
            outcome: custom("large"),
            at: at(1),
        },
        ask_opened(Some(Why::Ended(custom("other")))),
        ask_opened(Some(Why::Ended(Outcome::Changes))),
    ];

    for event in events {
        assert_eq!(through_a_line(&event), event);
    }
}

#[test]
fn text_with_line_breaks_stays_on_one_log_line() {
    let event = PatchEvent::AskOpened {
        ask: ask(1),
        kind: AskKind::Review,
        run: None,
        why: None,
        text: "line one\nline two \"quoted\" \u{2028}".to_string(),
        choices: vec!["one\ntwo".to_string()],
        at: at(1),
    };

    let line = event.to_json().to_string();

    assert!(!line.contains('\n'), "{line}");
    assert_eq!(through_a_line(&event), event);
}

// Run keys: Display and FromStr are inverses.

fn slug() -> impl Strategy<Value = String> {
    "[a-z0-9_-]{1,8}"
}

fn any_key() -> impl Strategy<Value = RunKey> {
    let segment = (slug(), any::<Option<u32>>(), 1u32..).prop_map(|(step, lane, n)| RunSegment {
        lane: lane.map(LaneId::new),
        step: ok(StepId::new(step)),
        n: ok(RunNumber::new(n)),
    });
    (1u32.., prop::collection::vec(segment, 1..4)).prop_map(|(phase, path)| {
        let mut key = RunKey::graph(
            PhaseNumber::FIRST,
            ok(StepId::new("x")),
            ok(RunNumber::new(1)),
        );
        key.path = path;
        // Only phase 1 can be built from outside; the number is checked by
        // the string round trip below.
        let _ = phase;
        key
    })
}

proptest! {
    #[test]
    fn any_run_key_parses_back_from_its_path(key in any_key()) {
        let shown = key.to_string();

        prop_assert_eq!(shown.parse::<RunKey>(), Ok(key));
    }

    #[test]
    fn a_string_that_parses_displays_as_itself(text in "s[0-9]{1,3}(/[a-z0-9._#-]{1,8}){1,3}") {
        if let Ok(key) = text.parse::<RunKey>() {
            prop_assert_eq!(key.to_string(), text);
        }
    }
}

// Replay through JSON over generated workflows, cap and custom outcomes
// included.

type GeneratedStep = (u8, u32, Option<usize>, Option<usize>);

fn generated_toml(steps: &[GeneratedStep]) -> String {
    let mut toml = String::from("name = \"random\"\nstart = \"s0\"\n");
    for (i, (kind, max_runs, _, _)) in steps.iter().enumerate() {
        let body = match kind % 3 {
            0 => "kind = \"agent\"\nharness = \"claude-code\"",
            1 => "kind = \"shell\"\ncommand = \"true\"",
            _ => "kind = \"route\"\nharness = \"claude-code\"",
        };
        toml.push_str(&format!(
            "\n[[step]]\nid = \"s{i}\"\n{body}\nmax_runs = {max_runs}\n"
        ));
    }
    for (i, (kind, _, first, second)) in steps.iter().enumerate() {
        let ons = if kind % 3 == 2 {
            [Some("small"), Some("large")]
        } else {
            [None, Some("fail")]
        };
        for (to, on) in [first, second].into_iter().zip(ons) {
            let Some(to) = to else { continue };
            toml.push_str(&format!(
                "\n[[edge]]\nfrom = \"s{i}\"\nto = \"s{}\"\n",
                to % steps.len()
            ));
            if let Some(on) = on {
                toml.push_str(&format!("on = \"{on}\"\n"));
            }
        }
    }
    toml
}

fn generated_workflow() -> impl Strategy<Value = String> {
    let step = (
        0u8..3,
        1u32..=3,
        any::<Option<usize>>(),
        any::<Option<usize>>(),
    );
    prop::collection::vec(step, 1..=5).prop_filter_map("an invalid workflow", |steps| {
        let text = generated_toml(&steps);
        let id = WorkflowId::new("random").ok()?;
        Workflow::from_toml(id, &text).ok()?.validate().ok()?;
        Some(text)
    })
}

fn outcome_for(kind: StepKind, pick: u8) -> Outcome {
    match (kind, pick % 3) {
        (StepKind::Route, 0) => custom("small"),
        (StepKind::Route, 1) => custom("large"),
        (StepKind::Route, _) => custom("other"),
        (_, 0) => Outcome::Fail,
        _ => Outcome::Success,
    }
}

fn fold_lines(lines: &[String]) -> PatchState {
    lines
        .iter()
        .map(
            |line| match PatchEvent::from_json(ok(serde_json::from_str(line))) {
                Ok(event) => event,
                Err(error) => panic!("couldn't read {line}: {error}"),
            },
        )
        .fold(Patch::initial(), |state, event| {
            Patch::evolve(state, &event)
        })
}

proptest! {
    #[test]
    fn json_replay_equals_live_state_at_every_point(
        text in generated_workflow(),
        picks in prop::collection::vec(any::<u8>(), 1..40),
    ) {
        let valid = workflow(&text);
        let mut state = Patch::initial();
        let mut lines = Vec::new();
        let mut command = PatchCommand::Open {
            name: ok(pb_core::PatchName::new("rate-limit")),
            patch: PatchId::from_uuid(Uuid::from_u128(1)),
            driver: Driver::Workflow(Box::new(valid.clone())),
            brief: Brief::new("brief"),
            workdir: worktree_spec(),
                branch: Branch::new("pb/qa"),
            autonomy: Autonomy::Manual,
            by: pb_core::By::Person,
            parent: None,
            now: at(0),
        };
        let mut live = std::collections::BTreeSet::new();
        for (i, pick) in picks.iter().enumerate() {
            for event in ok(Patch::decide(&state, &command)) {
                lines.push(event.to_json().to_string());
                state = Patch::evolve(state, &event);
            }

            let replayed = fold_lines(&lines);
            prop_assert_eq!(&replayed, &state);
            prop_assert_eq!(Patch::wants(&replayed), Patch::wants(&state));

            let wants = Patch::wants(&state);
            let n = u128::try_from(i).unwrap_or(0);
            let run = wants.iter().find_map(|want| match want {
                PatchWant::Run { key, .. } => Some(key.clone()),
                _ => None,
            });
            command = match (wants.first(), run) {
                (Some(PatchWant::Workdir), _) => PatchCommand::WorkdirReady {
                    path: PathBuf::from("/worktrees/qa"),
                    branch: Branch::new("pb/qa"),
                    base: None,
                    now: at(1),
                },
                (_, Some(key)) if live.contains(&key) => {
                    let kind = match valid.workflow().step(&key.path[0].step) {
                        Some(step) => step.kind(),
                        None => panic!("no step for {key}"),
                    };
                    PatchCommand::TerminalExited {
                        reason: None,
                        exit: None,
                        key,
                        terminal: terminal(1),
                        outcome: Some(outcome_for(kind, *pick)),
                        handoff: None,
                        restore_point: None,
                        ask: ask(n),
                        now: at(3),
                    }
                }
                (_, Some(key)) => {
                    live.insert(key.clone());
                    PatchCommand::TerminalStarted {
                        key,
                        terminal: terminal(1),
                        restore_point: None,
                        now: at(2),
                    }
                }
                _ => break,
            };
        }
    }
}

// qa (#141, #167): actions and whys as stored JSON.

#[test]
fn qa_action_with_extra_fields_is_malformed() {
    for action in [
        json!({"kind": "continue", "text": "go"}),
        json!({"kind": "rerun"}),
        json!({"kind": "rerun", "from_start": "yes"}),
        json!({"kind": "go-to-step"}),
        json!({"kind": "go-to-step", "step": "Plan"}),
        json!("close"),
    ] {
        let mut json = answered(None).to_json();
        object(&mut json).insert("action".to_string(), action.clone());

        let message = malformed_message(read_error(json));

        assert!(message.starts_with("`action"), "{action}: {message}");
    }
}

#[test]
fn qa_new_whys_read_back_and_reject_unknown_parts() {
    for why in [
        json!({"kind": "limit", "resets_at": "2027-01-15T08:00:00Z"}),
        json!({"kind": "no-report"}),
        json!({"kind": "failed", "want": "workdir"}),
        json!({"kind": "failed", "want": "run"}),
        json!({"kind": "failed", "want": "ask"}),
        json!({"kind": "exited"}),
    ] {
        let mut json = ask_opened(None).to_json();
        object(&mut json).insert("why".to_string(), why.clone());

        let event = ok(PatchEvent::from_json(json.clone()));

        assert_eq!(event.to_json(), json, "{why}");
    }
    for why in [
        json!({"kind": "failed", "want": "deliver"}),
        json!({"kind": "failed", "want": "stop"}),
        json!({"kind": "stopped", "cause": {"kind": "person"}}),
        json!({"kind": "exited", "cause": {"kind": "lost"}}),
        json!({"kind": "failed"}),
        json!({"kind": "failed", "want": "run", "error": "boom"}),
        json!({"kind": "changes"}),
        json!({"kind": "handed-off"}),
        json!({"kind": "limit"}),
        json!({"kind": "no_report"}),
    ] {
        let mut json = ask_opened(None).to_json();
        object(&mut json).insert("why".to_string(), why.clone());

        let message = malformed_message(read_error(json));

        assert!(message.starts_with("`why"), "{why}: {message}");
    }
}

// #168: skills, permissions and edge sessions in the stored workflow.

const NEW_FIELDS: &str = r#"
name = "qa"
start = "a"

[[step]]
id = "a"
kind = "agent"
harness = "codex"
skill = "project:plan"
prompt = "the auth module"
permissions = { allow = ["Edit"], ask = ["Bash(rm *)"], deny = ["Bash(git push *)"] }

[[step]]
id = "b"
kind = "agent"
harness = "codex"

[[edge]]
from = "a"
to = "b"
session = "continue"
"#;

fn stored_workflow(json: &mut Value) -> &mut Map<String, Value> {
    match object(json).get_mut("workflow") {
        Some(workflow) => object(workflow),
        None => panic!("no workflow"),
    }
}

#[test]
fn phase_started_round_trips_skill_permissions_and_session() {
    let event = phase_started(NEW_FIELDS);

    assert_eq!(through_a_line(&event), event);
}

#[test]
fn stored_workflow_without_new_fields_writes_none_of_them() {
    // A workflow stored before #168 has the same JSON as one written now.
    let text = phase_started(FANOUT).to_json().to_string();

    for key in ["\"session\"", "\"workdir\"", "\"skill\"", "\"permissions\""] {
        assert!(!text.contains(key), "{key} in {text}");
    }
}

#[test]
fn stored_edge_with_explicit_fresh_session_still_reads() {
    let mut json = phase_started(FANOUT).to_json();
    let Some(Value::Array(edges)) = stored_workflow(&mut json).get_mut("edges") else {
        panic!("no edges");
    };
    object(&mut edges[0]).insert("session".to_string(), json!("fresh"));

    assert!(PatchEvent::from_json(json).is_ok());
}

#[test]
fn bad_stored_skill_names_its_path_under_workflow() {
    let mut json = phase_started(NEW_FIELDS).to_json();
    let Some(Value::Array(steps)) = stored_workflow(&mut json).get_mut("steps") else {
        panic!("no steps");
    };
    object(&mut steps[0]).insert("skill".to_string(), json!("project:Plan"));

    let message = malformed_message(read_error(json));

    assert!(message.contains("steps[0].skill"), "{message}");
}

#[test]
fn stored_old_permissions_device_is_rejected_with_its_path() {
    let mut json = phase_started(NEW_FIELDS).to_json();
    let Some(Value::Array(steps)) = stored_workflow(&mut json).get_mut("steps") else {
        panic!("no steps");
    };
    object(&mut steps[0]).insert(
        "devices".to_string(),
        json!({"permissions": {"write": "allow"}}),
    );

    let message = malformed_message(read_error(json));

    assert!(message.contains("devices.permissions"), "{message}");
}

// A failed workdir (#170, #182, qa).

fn workdir_failed() -> PatchEvent {
    PatchEvent::EffectFailed {
        want: pb_core::WantKind::Workdir,
        error: "exit 1\nlast line".to_string(),
        at: at(2),
    }
}

#[test]
fn qa_effect_failed_round_trips_and_rejects_an_unknown_field_and_a_missing_at() {
    let event = workdir_failed();
    let mut extra = event.to_json();
    object(&mut extra).insert("extra".to_string(), json!(1));
    let mut missing = event.to_json();
    object(&mut missing).remove("at");

    assert_eq!(through_a_line(&event), event);
    assert!(malformed_message(read_error(extra)).contains("extra"));
    assert!(malformed_message(read_error(missing)).contains("at"));
}

#[test]
fn qa_a_stored_env_or_port_is_an_unknown_field() {
    let opened = PatchEvent::PatchOpened {
        name: ok(pb_core::PatchName::new("rate-limit")),
        patch: PatchId::from_uuid(Uuid::from_u128(1)),
        brief: Brief::new("brief"),
        workdir: worktree_spec(),
        branch: Branch::new("pb/qa"),
        autonomy: Autonomy::Manual,
        by: pb_core::By::Person,
        parent: None,
        at: at(0),
    };
    let ready = PatchEvent::WorkdirReady {
        path: PathBuf::from("/w"),
        branch: Branch::new("pb/qa"),
        base: None,
        at: at(1),
    };
    let mut env = opened.to_json();
    object(&mut env).insert(
        "env".to_string(),
        json!({"setup": null, "teardown": null, "timeout": "PT5M"}),
    );
    let mut port = ready.to_json();
    object(&mut port).insert("port".to_string(), json!(41007));

    assert!(malformed_message(read_error(env)).contains("env"));
    assert!(malformed_message(read_error(port)).contains("port"));
}

/// Where the test patch's worktree goes.
fn worktree_spec() -> WorkdirSpec {
    WorkdirSpec::Worktree {
        repo: PathBuf::from("/repo"),
        path: PathBuf::from("/worktrees/rate-limit"),
    }
}

// Outcome names (#184, qa): a stored outcome keeps the name rule wherever it sits.

#[test]
fn non_name_outcome_is_malformed_in_every_event_that_holds_one() {
    let long = "a".repeat(64);
    for bad in ["Big", "needs work", " small", "", long.as_str()] {
        let done = PatchEvent::RunDone {
            key: key("route", 1),
            outcome: Some(custom("small")),
            handoff: None,
            restore_point: None,
            at: at(1),
        };
        let taken = PatchEvent::EdgeTaken {
            from: key("route", 1),
            edge: EdgeId::new(2),
            outcome: custom("small"),
            at: at(1),
        };
        for event in [done, taken] {
            let mut json = event.to_json();
            object(&mut json).insert("outcome".to_string(), json!(bad));

            let message = malformed_message(read_error(json));

            assert!(message.contains("outcome"), "{bad:?}: {message}");
        }

        let mut ended = ask_opened(Some(Why::Ended(custom("small")))).to_json();
        object(&mut ended).insert("why".to_string(), json!({"kind": "ended", "outcome": bad}));

        assert!(PatchEvent::from_json(ended).is_err(), "{bad:?}");
    }
}

#[test]
fn stored_workflow_with_non_name_on_is_malformed() {
    let mut json = phase_started(FEATURE).to_json();
    let Some(Value::Array(edges)) = json.pointer_mut("/workflow/edges") else {
        panic!("no edges in {json}");
    };
    object(&mut edges[4]).insert("on".to_string(), json!("Changes"));

    let message = malformed_message(read_error(json));

    assert!(message.starts_with("`workflow"), "{message}");
}

#[test]
fn outcome_of_63_characters_round_trips_in_a_log_line() {
    let event = PatchEvent::EdgeTaken {
        from: key("route", 1),
        edge: EdgeId::new(2),
        outcome: custom(&"z".repeat(63)),
        at: at(1),
    };

    assert_eq!(through_a_line(&event), event);
}

// ---- #205 qa: a stored step's skill names its source ----

#[test]
fn stored_skill_is_written_with_its_source() {
    let text = phase_started(NEW_FIELDS).to_json().to_string();

    assert!(text.contains("\"skill\":\"project:plan\""), "{text}");
}

#[test]
fn stored_bare_skill_is_rejected_with_its_path_and_the_sources() {
    let mut json = phase_started(NEW_FIELDS).to_json();
    let Some(Value::Array(steps)) = stored_workflow(&mut json).get_mut("steps") else {
        panic!("no steps");
    };
    object(&mut steps[0]).insert("skill".to_string(), json!("plan"));

    let message = malformed_message(read_error(json));

    assert!(message.contains("steps[0].skill"), "{message}");
    assert!(message.contains("project:"), "{message}");
}

#[test]
fn stored_library_skill_round_trips_through_a_line() {
    let text = NEW_FIELDS.replace("skill = \"project:plan\"", "skill = \"library:plan\"");
    let event = phase_started(&text);

    assert_eq!(through_a_line(&event), event);
    assert!(
        event
            .to_json()
            .to_string()
            .contains("\"skill\":\"library:plan\"")
    );
}
