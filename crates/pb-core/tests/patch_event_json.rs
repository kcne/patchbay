//! Acceptance tests for writing patch events as JSON and reading them back (#125).

use std::path::PathBuf;

use jiff::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;

use pb_core::{
    AskId, AskKind, Autonomy, Branch, Brief, Decider, EdgeId, EventReadError, Outcome, Patch,
    PatchCommand, PatchEvent, PatchId, PatchState, RunNumber, StepId, TerminalId, TerminalKind,
    ValidWorkflow, Workflow, WorkflowId,
};

const FEATURE: &str = include_str!("fixtures/feature.toml");

fn feature() -> ValidWorkflow {
    let id = match WorkflowId::new("feature") {
        Ok(id) => id,
        Err(error) => panic!("bad workflow id: {error}"),
    };
    let workflow = match Workflow::from_toml(id, FEATURE) {
        Ok(workflow) => workflow,
        Err(error) => panic!("parse failed: {error}"),
    };
    match workflow.validate() {
        Ok(workflow) => workflow,
        Err(diagnostics) => panic!("feature.toml doesn't validate: {diagnostics:?}"),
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

fn patch_id() -> PatchId {
    PatchId::from_uuid(Uuid::from_u128(1))
}

fn ask_id(n: u128) -> AskId {
    AskId::from_uuid(Uuid::from_u128(0x100 + n))
}

fn terminal_id(n: u128) -> TerminalId {
    TerminalId::from_uuid(Uuid::from_u128(0x200 + n))
}

fn branch() -> Branch {
    Branch::new("pb/rate-limit")
}

fn patch_created() -> PatchEvent {
    let workflow = feature();
    PatchEvent::PatchCreated {
        patch: patch_id(),
        workflow_fingerprint: workflow.workflow().fingerprint(),
        workflow: Box::new(workflow),
        brief: Brief::new("Rate-limit the API"),
        branch: branch(),
        autonomy: Autonomy::Manual,
        at: at(0),
    }
}

/// One event of each of the 12 kinds.
fn every_event() -> Vec<PatchEvent> {
    vec![
        patch_created(),
        PatchEvent::WorktreeRequested {
            branch: branch(),
            at: at(0),
        },
        PatchEvent::WorktreeReady {
            path: PathBuf::from("/worktrees/rate-limit"),
            branch: branch(),
            at: at(1),
        },
        PatchEvent::StepEntered {
            step: step("plan"),
            run: run(1),
            at: at(1),
        },
        PatchEvent::TerminalRequested {
            step: step("plan"),
            run: run(1),
            kind: TerminalKind::Agent,
            at: at(1),
        },
        PatchEvent::AskRaised {
            ask: ask_id(1),
            kind: AskKind::Review,
            step: step("review"),
            run: run(2),
            text: "Review the diff".to_string(),
            at: at(2),
        },
        PatchEvent::RunStarted {
            terminal: terminal_id(1),
            step: step("plan"),
            run: run(1),
            at: at(3),
        },
        PatchEvent::RunFinished {
            step: step("tc"),
            run: run(3),
            outcome: Outcome::Fail,
            at: at(4),
        },
        PatchEvent::EdgeTaken {
            edge: EdgeId::new(3),
            outcome: Outcome::Fail,
            at: at(4),
        },
        PatchEvent::LoopCapReached {
            edge: EdgeId::new(3),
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
    match PatchEvent::from_json(value) {
        Ok(event) => panic!("expected a read error, read {event:?}"),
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

#[test]
fn every_event_roundtrips_through_json() {
    let events = every_event();

    let read_back: Vec<PatchEvent> = events.iter().map(|event| read(event.to_json())).collect();

    assert_eq!(read_back, events);
}

#[test]
fn event_json_carries_type_and_v() {
    for event in every_event() {
        let json = event.to_json();

        assert_eq!(json["type"], event.type_name(), "in {json}");
        assert_eq!(json["v"], 1, "in {json}");
        let Some(stored_at) = json["at"].as_str() else {
            panic!("`at` isn't a string in {json}");
        };
        let parsed: Timestamp = match stored_at.parse() {
            Ok(parsed) => parsed,
            Err(error) => panic!("`at` = {stored_at} isn't RFC 3339: {error}"),
        };
        assert_eq!(parsed, event.at());
    }
}

#[test]
fn patch_created_revalidates_workflow() {
    // `start` names a step the workflow doesn't have, and the stored
    // fingerprint is that broken workflow's, so only validation can catch it.
    let mut broken = feature().workflow().clone();
    broken.start = step("nowhere");
    let mut json = patch_created().to_json();
    let fields = object(&mut json);
    let Some(workflow) = fields.get_mut("workflow") else {
        panic!("PatchCreated has no `workflow`");
    };
    object(workflow).insert("start".to_string(), json!("nowhere"));
    fields.insert(
        "workflow_fingerprint".to_string(),
        json!(broken.fingerprint().as_str()),
    );

    let error = read_error(json);

    match error {
        EventReadError::InvalidWorkflow(diagnostics) => assert!(!diagnostics.is_empty()),
        other => panic!("expected InvalidWorkflow, got {other:?}"),
    }
}

#[test]
fn fingerprint_mismatch_is_read_error() {
    let computed = feature().workflow().fingerprint();
    let stored = "0".repeat(64);
    let mut json = patch_created().to_json();
    object(&mut json).insert("workflow_fingerprint".to_string(), json!(stored));

    let error = read_error(json);

    match &error {
        EventReadError::FingerprintMismatch {
            stored: got_stored,
            computed: got_computed,
        } => {
            assert_eq!(got_stored.as_str(), stored);
            assert_eq!(got_computed, &computed);
        }
        other => panic!("expected FingerprintMismatch, got {other:?}"),
    }
    let message = error.to_string();
    assert!(message.contains(&stored), "{message}");
    assert!(message.contains(computed.as_str()), "{message}");
}

#[test]
fn unknown_type_or_version_is_error() {
    let unknown = json!({"type": "Nope", "v": 1, "at": "2027-01-15T08:00:00Z"});
    let mut newer = PatchEvent::PatchHalted { at: at(0) }.to_json();
    object(&mut newer).insert("v".to_string(), json!(2));

    let unknown_error = read_error(unknown);
    let newer_error = read_error(newer);

    assert_eq!(
        unknown_error,
        EventReadError::UnknownType("Nope".to_string())
    );
    assert!(
        unknown_error.to_string().contains("Nope"),
        "{unknown_error}"
    );
    assert_eq!(
        newer_error,
        EventReadError::UnsupportedVersion {
            event_type: "PatchHalted".to_string(),
            v: 2,
        }
    );
    let message = newer_error.to_string();
    assert!(message.contains("PatchHalted"), "{message}");
    assert!(message.contains('2'), "{message}");
}

#[test]
fn patch_event_json_snapshot() {
    let log: Vec<Value> = every_event().iter().map(PatchEvent::to_json).collect();

    insta::assert_json_snapshot!(log);
}

/// Drives a patch through feature.toml to completion: plan, impl, tc,
/// review (approved), pr.
fn feature_log() -> Vec<PatchEvent> {
    let commands = vec![
        PatchCommand::StartPatch {
            patch: patch_id(),
            workflow: feature(),
            brief: Brief::new("Rate-limit the API"),
            branch: branch(),
            autonomy: Autonomy::Manual,
            now: at(0),
        },
        PatchCommand::WorktreeCreated {
            path: PathBuf::from("/worktrees/rate-limit"),
            branch: branch(),
            ask: ask_id(1),
            now: at(1),
        },
        started(1, 2),
        finished(1, Outcome::Success, 2, 3),
        started(2, 4),
        finished(2, Outcome::Success, 3, 5),
        started(3, 6),
        finished(3, Outcome::Success, 4, 7),
        PatchCommand::HumanAnswered {
            ask: ask_id(4),
            outcome: Outcome::Approve,
            next_ask: ask_id(5),
            now: at(8),
        },
        started(5, 9),
        finished(5, Outcome::Success, 6, 10),
    ];
    let mut state = Patch::initial();
    let mut log = Vec::new();
    for cmd in commands {
        let events = match Patch::decide(&state, &cmd) {
            Ok(events) => events,
            Err(error) => panic!("decide rejected {cmd:?}: {error}"),
        };
        for event in events {
            state = Patch::evolve(state, &event);
            log.push(event);
        }
    }
    log
}

fn started(terminal: u128, second: i64) -> PatchCommand {
    PatchCommand::TerminalStarted {
        terminal: terminal_id(terminal),
        now: at(second),
    }
}

fn finished(terminal: u128, outcome: Outcome, ask: u128, second: i64) -> PatchCommand {
    PatchCommand::RunFinished {
        terminal: terminal_id(terminal),
        outcome,
        ask: ask_id(ask),
        now: at(second),
    }
}

fn fold(events: &[PatchEvent]) -> PatchState {
    events.iter().fold(Patch::initial(), Patch::evolve)
}

#[test]
fn decoded_log_replays_to_same_state() {
    let log = feature_log();

    let decoded: Vec<PatchEvent> = log.iter().map(|event| read(event.to_json())).collect();

    assert!(matches!(
        log.last(),
        Some(PatchEvent::PatchCompleted { .. })
    ));
    assert_eq!(fold(&decoded), fold(&log));
}
