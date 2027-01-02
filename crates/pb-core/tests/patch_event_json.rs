//! Acceptance tests for patch events as stored JSON (#153): every event
//! written as `{"type", "v", ...fields}` and read back to the same event.

use std::path::PathBuf;

use jiff::Timestamp;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use pb_core::{
    ActionTaken, AskId, AskKind, Autonomy, Branch, Brief, By, Cleanup, CloseReason, CommitSha,
    Decider, Driver, DriverKind, EdgeId, Effort, EventReadError, HandoffRef, HandoffSha, HarnessId,
    LaneId, Origin, Outcome, Patch, PatchCommand, PatchEvent, PatchId, PatchName, PhaseNumber,
    Resolution, RunKey, RunNumber, RunSegment, SessionId, SessionOf, SpawnedBy, StepId, TerminalId,
    ValidWorkflow, Via, WantKind, Why, WorkdirSpec, Workflow, WorkflowId,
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

fn workflow_id(id: &str) -> WorkflowId {
    match WorkflowId::new(id) {
        Ok(id) => id,
        Err(error) => panic!("bad workflow id `{id}`: {error}"),
    }
}

fn patch_name() -> PatchName {
    match PatchName::new("rate-limit") {
        Ok(name) => name,
        Err(error) => panic!("bad patch name: {error}"),
    }
}

fn step(id: &str) -> StepId {
    match StepId::new(id) {
        Ok(id) => id,
        Err(error) => panic!("bad step id `{id}`: {error}"),
    }
}

fn run(number: u32) -> RunNumber {
    match RunNumber::new(number) {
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

fn sha(digit: char) -> CommitSha {
    CommitSha::new(digit.to_string().repeat(40))
}

/// `p1/<step>#<n>`.
fn graph_key(id: &str, n: u32) -> RunKey {
    RunKey::graph(PhaseNumber::FIRST, step(id), run(n))
}

/// `p1/research#1/reader.2#1`: a lane's run under another run.
fn lane_key() -> RunKey {
    RunKey {
        phase: PhaseNumber::FIRST,
        path: vec![
            RunSegment {
                lane: None,
                step: step("research"),
                n: run(1),
            },
            RunSegment {
                lane: Some(LaneId::new(2)),
                step: step("reader"),
                n: run(1),
            },
        ],
    }
}

fn phase_started() -> PatchEvent {
    let workflow = feature();
    PatchEvent::PhaseStarted {
        phase: PhaseNumber::FIRST,
        driver: Driver::Workflow(Box::new(workflow)),
        origin: Origin::Brief,
        input: None,
        at: at(0),
    }
}

/// Phases on a session: with a model and effort, and with neither.
fn session_events() -> Vec<PatchEvent> {
    vec![
        PatchEvent::PhaseStarted {
            phase: PhaseNumber::FIRST,
            driver: Driver::Session {
                harness: HarnessId::ClaudeCode,
                model: Some("opus".to_string()),
                effort: Some(Effort::High),
            },
            origin: Origin::Brief,
            input: None,
            at: at(0),
        },
        PatchEvent::PhaseStarted {
            phase: PhaseNumber::FIRST,
            driver: Driver::Session {
                harness: HarnessId::ClaudeCode,
                model: None,
                effort: None,
            },
            origin: Origin::Handoff {
                run: graph_key("session", 1),
            },
            input: Some("Fix the docs".to_string()),
            at: at(1),
        },
    ]
}

fn run_spawned() -> PatchEvent {
    PatchEvent::RunSpawned {
        key: graph_key("impl", 2),
        parent: None,
        by: SpawnedBy::Graph,
        seq: 1,
        note: None,
        session: None,
        at: at(1),
    }
}

fn session() -> SessionId {
    match SessionId::new("5f1c2a9e-session") {
        Ok(session) => session,
        Err(error) => panic!("bad session id: {error}"),
    }
}

/// The run events of the v4 lifecycle (#166), with and without their
/// optional fields.
fn run_events() -> Vec<PatchEvent> {
    vec![
        PatchEvent::SessionBound {
            of: SessionOf::Run(graph_key("impl", 2)),
            session: session(),
            harness: HarnessId::ClaudeCode,
            version: "2.1.0".to_string(),
            cwd: PathBuf::from("/worktrees/rate-limit"),
            at: at(9),
        },
        PatchEvent::Interrupted {
            key: graph_key("impl", 2),
            by: By::Person,
            at: at(10),
        },
        PatchEvent::Interrupted {
            key: graph_key("impl", 2),
            by: By::Patchbay,
            at: at(10),
        },
        PatchEvent::RunExited {
            exit: None,
            key: graph_key("impl", 2),
            restore_point: Some(sha('d')),
            at: at(11),
        },
        PatchEvent::RunExited {
            exit: None,
            key: graph_key("impl", 2),
            restore_point: None,
            at: at(11),
        },
        PatchEvent::AskOpened {
            ask: ask_id(4),
            kind: AskKind::Next,
            run: Some(graph_key("impl", 2)),
            why: Some(Why::Exited),
            text: "run `p1/impl#2` exited before it was done".to_string(),
            choices: vec![],
            at: at(11),
        },
        PatchEvent::RunContinued {
            key: graph_key("impl", 2),
            text: Some("Use the cache".to_string()),
            by: By::Person,
            at: at(12),
        },
        PatchEvent::RunContinued {
            key: graph_key("impl", 2),
            text: None,
            by: By::Patchbay,
            at: at(12),
        },
    ]
}

/// A `next` ask with each why, a question with choices, answers with
/// every action and through every client, and the runs answers spawn
/// (#167): their stored shape is set now (D25).
fn next_ask_events() -> Vec<PatchEvent> {
    let asked = |why: Why| PatchEvent::AskOpened {
        ask: ask_id(5),
        kind: AskKind::Next,
        run: Some(graph_key("impl", 2)),
        why: Some(why),
        text: "what next?".to_string(),
        choices: vec![],
        at: at(13),
    };
    let answered = |action: Option<ActionTaken>, via: Via| PatchEvent::Answered {
        ask: Some(ask_id(5)),
        choice: None,
        text: Some("Use the cache".to_string()),
        action,
        review: None,
        by: By::Person,
        via,
        at: at(14),
    };
    vec![
        asked(Why::Exited),
        asked(Why::Cap),
        asked(Why::Ended(Outcome::Fail)),
        asked(Why::Limit {
            resets_at: Some(at(3600)),
        }),
        asked(Why::NoReport),
        asked(Why::Failed(WantKind::Workdir)),
        asked(Why::Failed(WantKind::Run)),
        asked(Why::Failed(WantKind::Ask)),
        PatchEvent::AskOpened {
            ask: ask_id(6),
            kind: AskKind::Question,
            run: Some(graph_key("impl", 2)),
            why: None,
            text: "Which database?".to_string(),
            choices: vec!["Postgres".to_string(), "SQLite".to_string()],
            at: at(13),
        },
        answered(None, Via::App),
        answered(Some(ActionTaken::Continue), Via::Cli),
        answered(Some(ActionTaken::Rerun { from_start: false }), Via::Mcp),
        answered(Some(ActionTaken::Rerun { from_start: true }), Via::Terminal),
        answered(Some(ActionTaken::GoToStep { step: step("plan") }), Via::App),
        answered(
            Some(ActionTaken::FollowUp {
                driver: DriverKind::Workflow(workflow_id("ship")),
            }),
            Via::App,
        ),
        answered(
            Some(ActionTaken::FollowUp {
                driver: DriverKind::Session,
            }),
            Via::Cli,
        ),
        answered(
            Some(ActionTaken::Close {
                resolution: Resolution::Done,
                cleanup: Cleanup::Delete,
            }),
            Via::App,
        ),
        answered(
            Some(ActionTaken::Close {
                resolution: Resolution::Dropped,
                cleanup: Cleanup::Keep,
            }),
            Via::App,
        ),
        PatchEvent::Answered {
            ask: Some(ask_id(6)),
            choice: Some("SQLite".to_string()),
            text: None,
            action: None,
            review: None,
            by: By::Patchbay,
            via: Via::Mcp,
            at: at(14),
        },
        PatchEvent::RunSpawned {
            key: graph_key("impl", 3),
            parent: None,
            by: SpawnedBy::Answer {
                ask: Some(ask_id(5)),
            },
            seq: 4,
            note: Some("Smaller steps".to_string()),
            session: None,
            at: at(14),
        },
        PatchEvent::RunSpawned {
            key: graph_key("impl", 3),
            parent: None,
            by: SpawnedBy::Answer {
                ask: Some(ask_id(5)),
            },
            seq: 4,
            note: None,
            session: Some(session()),
            at: at(14),
        },
    ]
}

/// The handoff gate's events (#49): a report, a refused stop, a logged
/// handoff and a run done with it.
fn handoff_events() -> Vec<PatchEvent> {
    let path = PathBuf::from("/worktrees/rate-limit/.patchbay/handoffs/02-impl-r2.md");
    let handoff_sha = HandoffSha::new("5d41402abc4b2a76b9719d911017c592");
    vec![
        PatchEvent::OutcomeReported {
            key: graph_key("impl", 2),
            outcome: Outcome::Fail,
            at: at(13),
        },
        PatchEvent::StopBlocked {
            key: graph_key("impl", 2),
            reason: "Write your handoff to $PATCHBAY_HANDOFF with sections: Known gaps".to_string(),
            at: at(14),
        },
        PatchEvent::HandoffWritten {
            key: graph_key("impl", 2),
            path: path.clone(),
            sha: handoff_sha.clone(),
            at: at(15),
        },
        PatchEvent::RunDone {
            key: graph_key("impl", 2),
            outcome: Some(Outcome::Fail),
            handoff: Some(HandoffRef {
                path,
                sha: handoff_sha,
            }),
            restore_point: Some(sha('e')),
            at: at(15),
        },
    ]
}

/// The events of Follow up, Close and Reopen (#163): a phase that ends and
/// one that starts from a handoff with the answer's text, a close, a reopen
/// and the reopened ask, and a removed workdir.
fn close_events() -> Vec<PatchEvent> {
    let workflow = feature();
    vec![
        PatchEvent::PhaseEnded {
            phase: PhaseNumber::FIRST,
            answer: Some(ask_id(5)),
            at: at(16),
        },
        PatchEvent::PhaseStarted {
            phase: graph_key_in_phase_2().phase,
            driver: Driver::Workflow(Box::new(workflow)),
            origin: Origin::Handoff {
                run: graph_key("impl", 2),
            },
            input: Some("Open the PR".to_string()),
            at: at(16),
        },
        PatchEvent::PatchClosed {
            resolution: Resolution::Done,
            cleanup: Cleanup::Delete,
            by: By::Person,
            reason: CloseReason::Asked,
            at: at(17),
        },
        PatchEvent::PatchClosed {
            resolution: Resolution::Done,
            cleanup: Cleanup::Delete,
            by: By::Patchbay,
            reason: CloseReason::Landed,
            at: at(17),
        },
        PatchEvent::PatchReopened {
            phase: PhaseNumber::FIRST,
            by: By::Person,
            at: at(18),
        },
        PatchEvent::AskOpened {
            ask: ask_id(7),
            kind: AskKind::Next,
            run: Some(graph_key("impl", 2)),
            why: Some(Why::Reopened),
            text: "the patch was reopened".to_string(),
            choices: vec![],
            at: at(18),
        },
        PatchEvent::WorkdirRemoved { at: at(19) },
    ]
}

/// A pause and the resumes that end it, by a person and by Patchbay (#223).
fn pause_events() -> Vec<PatchEvent> {
    vec![
        PatchEvent::PatchPaused {
            by: By::Person,
            at: at(20),
        },
        PatchEvent::PatchResumed {
            by: By::Person,
            at: at(21),
        },
        PatchEvent::PatchResumed {
            by: By::Patchbay,
            at: at(22),
        },
    ]
}

/// `p2/impl#1`: the first run of a Follow up's phase.
fn graph_key_in_phase_2() -> RunKey {
    match "p2/impl#1".parse() {
        Ok(key) => key,
        Err(error) => panic!("bad run key: {error}"),
    }
}

/// One of each event, with and without its optional fields.
fn every_event() -> Vec<PatchEvent> {
    let mut events = first_events();
    events.extend(run_events());
    events.extend(next_ask_events());
    events.extend(handoff_events());
    events.extend(close_events());
    events.extend(pause_events());
    events.extend(session_events());
    events
}

/// The events of #140 and #153.
fn first_events() -> Vec<PatchEvent> {
    vec![
        PatchEvent::PatchOpened {
            name: patch_name(),
            patch: patch_id(),
            brief: Brief::new("Rate-limit the API"),
            workdir: worktree_spec(),
            branch: branch(),
            autonomy: Autonomy::Manual,
            by: pb_core::By::Person,
            parent: None,
            at: at(0),
        },
        phase_started(),
        PatchEvent::WorkdirReady {
            path: PathBuf::from("/worktrees/rate-limit"),
            branch: branch(),
            base: Some(sha('a')),
            at: at(1),
        },
        PatchEvent::WorkdirReady {
            path: PathBuf::from("/worktrees/rate-limit"),
            branch: branch(),
            base: None,
            at: at(1),
        },
        run_spawned(),
        PatchEvent::RunSpawned {
            key: lane_key(),
            parent: Some(graph_key("research", 1)),
            by: SpawnedBy::Graph,
            seq: 2,
            note: None,
            session: None,
            at: at(2),
        },
        PatchEvent::TerminalStarted {
            key: graph_key("impl", 2),
            terminal: terminal_id(1),
            restore_point: Some(sha('b')),
            at: at(3),
        },
        PatchEvent::TerminalStarted {
            key: graph_key("impl", 2),
            terminal: terminal_id(1),
            restore_point: None,
            at: at(3),
        },
        PatchEvent::RunDone {
            key: graph_key("impl", 2),
            outcome: Some(Outcome::Fail),
            handoff: None,
            restore_point: Some(sha('c')),
            at: at(4),
        },
        PatchEvent::RunDone {
            key: graph_key("impl", 2),
            outcome: None,
            handoff: None,
            restore_point: None,
            at: at(4),
        },
        PatchEvent::EdgeTaken {
            from: graph_key("tc", 1),
            edge: EdgeId::new(3),
            outcome: Outcome::Fail,
            at: at(5),
        },
        PatchEvent::AskOpened {
            ask: ask_id(1),
            kind: AskKind::Next,
            run: Some(graph_key("impl", 2)),
            why: Some(Why::Ended(Outcome::Fail)),
            text: "run `p1/impl#2` ended with `fail`".to_string(),
            choices: vec![],
            at: at(6),
        },
        PatchEvent::AskOpened {
            ask: ask_id(2),
            kind: AskKind::Next,
            run: Some(graph_key("impl", 4)),
            why: Some(Why::Cap),
            text: "`impl` has had all 4 of its runs".to_string(),
            choices: vec![],
            at: at(7),
        },
        PatchEvent::AskOpened {
            ask: ask_id(3),
            kind: AskKind::Review,
            run: None,
            why: None,
            text: "Review the diff".to_string(),
            choices: vec![],
            at: at(8),
        },
    ]
}

/// The variant's name, as `type` must store it.
fn type_name(event: &PatchEvent) -> &'static str {
    match event {
        PatchEvent::PatchOpened { .. } => "PatchOpened",
        PatchEvent::PhaseStarted { .. } => "PhaseStarted",
        PatchEvent::WorkdirReady { .. } => "WorkdirReady",
        PatchEvent::RunSpawned { .. } => "RunSpawned",
        PatchEvent::TerminalStarted { .. } => "TerminalStarted",
        PatchEvent::RunDone { .. } => "RunDone",
        PatchEvent::EdgeTaken { .. } => "EdgeTaken",
        PatchEvent::AskOpened { .. } => "AskOpened",
        PatchEvent::SessionBound { .. } => "SessionBound",
        PatchEvent::Interrupted { .. } => "Interrupted",
        PatchEvent::RunExited { .. } => "RunExited",
        PatchEvent::RunContinued { .. } => "RunContinued",
        PatchEvent::Answered { .. } => "Answered",
        PatchEvent::OutcomeReported { .. } => "OutcomeReported",
        PatchEvent::StopBlocked { .. } => "StopBlocked",
        PatchEvent::HandoffWritten { .. } => "HandoffWritten",
        PatchEvent::PhaseEnded { .. } => "PhaseEnded",
        PatchEvent::PatchClosed { .. } => "PatchClosed",
        PatchEvent::PatchReopened { .. } => "PatchReopened",
        PatchEvent::PatchTitled { .. } => "PatchTitled",
        PatchEvent::PatchPaused { .. } => "PatchPaused",
        PatchEvent::PatchResumed { .. } => "PatchResumed",
        PatchEvent::WorkdirRemoved { .. } => "WorkdirRemoved",
        other => panic!("no type name for {other:?}"),
    }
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

fn object(value: &mut Value) -> &mut Map<String, Value> {
    let shown = value.to_string();
    match value.as_object_mut() {
        Some(object) => object,
        None => panic!("expected a JSON object, got {shown}"),
    }
}

fn malformed_message(error: EventReadError) -> String {
    match error {
        EventReadError::Malformed { message, .. } => message,
        other => panic!("expected Malformed, got {other:?}"),
    }
}

#[test]
fn events_round_trip_json_with_type_and_v() {
    for event in every_event() {
        let json = event.to_json();

        let read_back = read(json.clone());

        assert_eq!(read_back, event, "in {json}");
        assert_eq!(json["type"], type_name(&event), "in {json}");
        assert_eq!(json["v"], 1, "in {json}");
        // Flat: the fields sit beside `type`, not under it.
        assert!(json.get(type_name(&event)).is_none(), "nested in {json}");
        assert!(json["at"].is_string(), "`at` isn't RFC 3339 in {json}");
    }
}

#[test]
fn patch_event_json_snapshot() {
    let log: Vec<Value> = first_events().iter().map(PatchEvent::to_json).collect();

    insta::assert_json_snapshot!(log);
}

#[test]
fn run_events_snapshot() {
    let log: Vec<Value> = run_events().iter().map(PatchEvent::to_json).collect();

    insta::assert_json_snapshot!(log);
}

#[test]
fn next_ask_events_snapshot() {
    let log: Vec<Value> = next_ask_events().iter().map(PatchEvent::to_json).collect();

    insta::assert_json_snapshot!(log);
}

#[test]
fn close_events_snapshot() {
    let log: Vec<Value> = close_events().iter().map(PatchEvent::to_json).collect();

    insta::assert_json_snapshot!(log);
}

#[test]
fn pause_events_snapshot() {
    let log: Vec<Value> = pause_events().iter().map(PatchEvent::to_json).collect();

    insta::assert_json_snapshot!(log);
}

#[test]
fn handoff_events_snapshot() {
    let log: Vec<Value> = handoff_events().iter().map(PatchEvent::to_json).collect();

    insta::assert_json_snapshot!(log);
}

#[test]
fn answered_and_new_ask_fields_round_trip_as_stored_json() {
    for event in next_ask_events() {
        let json = event.to_json();

        let read_back = read(json.clone());

        assert_eq!(read_back, event, "in {json}");
        assert_eq!(json["type"], type_name(&event), "in {json}");
    }
}

#[test]
fn run_key_round_trips_as_path_string() {
    let event = PatchEvent::RunSpawned {
        key: lane_key(),
        parent: Some(graph_key("impl", 2)),
        by: SpawnedBy::Graph,
        seq: 3,
        note: None,
        session: None,
        at: at(0),
    };

    let json = event.to_json();
    let parsed = "p1/impl#2".parse::<RunKey>();

    assert_eq!(json["key"], "p1/research#1/reader.2#1");
    assert_eq!(json["parent"], "p1/impl#2");
    assert_eq!(read(json), event);
    assert_eq!(parsed, Ok(graph_key("impl", 2)));
}

#[test]
fn unknown_type_is_rejected() {
    let json = json!({"type": "PatchCreated", "v": 1});

    let error = read_error(json);

    assert_eq!(
        error,
        EventReadError::UnknownType("PatchCreated".to_string())
    );
}

#[test]
fn other_version_is_rejected() {
    let mut newer = run_spawned().to_json();
    object(&mut newer).insert("v".to_string(), json!(2));
    let mut missing = run_spawned().to_json();
    object(&mut missing).remove("v");
    let mut text = run_spawned().to_json();
    object(&mut text).insert("v".to_string(), json!("1"));

    let newer_error = read_error(newer);
    let missing_error = read_error(missing);
    let text_error = read_error(text);

    assert_eq!(
        newer_error,
        EventReadError::UnsupportedVersion {
            event_type: "RunSpawned".to_string(),
            v: 2,
        }
    );
    assert!(
        matches!(missing_error, EventReadError::Malformed { .. }),
        "{missing_error:?}"
    );
    assert!(
        matches!(text_error, EventReadError::Malformed { .. }),
        "{text_error:?}"
    );
}

#[test]
fn phase_started_rechecks_workflow_and_fingerprint() {
    // `start` names a step the workflow doesn't have, and the stored
    // fingerprint is that broken workflow's, so only validation catches it.
    let mut broken = feature().workflow().clone();
    broken.start = step("nowhere");
    let mut invalid = phase_started().to_json();
    let fields = object(&mut invalid);
    let Some(workflow) = fields.get_mut("workflow") else {
        panic!("PhaseStarted has no `workflow`");
    };
    object(workflow).insert("start".to_string(), json!("nowhere"));
    fields.insert(
        "workflow_fingerprint".to_string(),
        json!(broken.fingerprint().as_str()),
    );
    let stored = "0".repeat(64);
    let mut changed = phase_started().to_json();
    object(&mut changed).insert("workflow_fingerprint".to_string(), json!(stored));

    let invalid_error = read_error(invalid);
    let changed_error = read_error(changed);

    match invalid_error {
        EventReadError::InvalidWorkflow(diagnostics) => assert!(!diagnostics.is_empty()),
        other => panic!("expected InvalidWorkflow, got {other:?}"),
    }
    match changed_error {
        EventReadError::FingerprintMismatch {
            stored: got_stored,
            computed,
        } => {
            assert_eq!(got_stored.as_str(), stored);
            assert_eq!(computed, feature().workflow().fingerprint());
        }
        other => panic!("expected FingerprintMismatch, got {other:?}"),
    }
}

#[test]
fn session_events_snapshot() {
    let log: Vec<Value> = session_events().iter().map(PatchEvent::to_json).collect();

    insta::assert_json_snapshot!(log);
}

#[test]
fn a_workflow_phase_without_its_workflow_is_malformed() {
    let mut json = phase_started().to_json();
    object(&mut json).insert("workflow".to_string(), Value::Null);

    let message = malformed_message(read_error(json));

    assert!(message.contains("workflow"), "{message}");
}

#[test]
fn a_session_phase_with_a_workflow_is_malformed() {
    let workflow = phase_started().to_json();
    let mut json = session_events()[0].to_json();
    for field in ["workflow", "workflow_fingerprint"] {
        object(&mut json).insert(field.to_string(), workflow[field].clone());
    }

    let message = malformed_message(read_error(json));

    assert!(message.contains("workflow"), "{message}");
}

#[test]
fn unknown_field_is_rejected() {
    let mut json = run_spawned().to_json();
    object(&mut json).insert("label".to_string(), json!("from a newer build"));

    let message = malformed_message(read_error(json));

    assert!(message.contains("label"), "{message}");
}

#[test]
fn malformed_field_names_its_path() {
    let mut bad_seq = run_spawned().to_json();
    object(&mut bad_seq).insert("seq".to_string(), json!("x"));
    let mut bad_key = run_spawned().to_json();
    object(&mut bad_key).insert("key".to_string(), json!("nope"));

    let seq_message = malformed_message(read_error(bad_seq));
    let key_message = malformed_message(read_error(bad_key));

    assert!(seq_message.starts_with("`seq`"), "{seq_message}");
    assert!(key_message.starts_with("`key`"), "{key_message}");
}

/// Drives a patch through feature.toml with the decider: plan ends on an
/// edge into impl, and impl's `fail` has no edge, so it opens a `next` ask.
fn feature_log() -> (Vec<PatchEvent>, pb_core::PatchState) {
    let plan = graph_key("plan", 1);
    let implement = graph_key("impl", 1);
    let commands = vec![
        PatchCommand::Open {
            name: patch_name(),
            patch: patch_id(),
            driver: Driver::Workflow(Box::new(feature())),
            brief: Brief::new("Rate-limit the API"),
            workdir: worktree_spec(),
            branch: branch(),
            autonomy: Autonomy::Manual,
            by: pb_core::By::Person,
            parent: None,
            now: at(0),
        },
        PatchCommand::WorkdirReady {
            path: PathBuf::from("/worktrees/rate-limit"),
            branch: branch(),
            base: Some(sha('a')),
            now: at(1),
        },
        PatchCommand::TerminalStarted {
            key: plan.clone(),
            terminal: terminal_id(1),
            restore_point: Some(sha('a')),
            now: at(2),
        },
        PatchCommand::TerminalExited {
            reason: None,
            exit: None,
            key: plan,
            terminal: terminal_id(1),
            outcome: Some(Outcome::Success),
            handoff: None,
            restore_point: Some(sha('b')),
            ask: ask_id(1),
            now: at(3),
        },
        PatchCommand::TerminalStarted {
            key: implement.clone(),
            terminal: terminal_id(2),
            restore_point: Some(sha('b')),
            now: at(4),
        },
        PatchCommand::TerminalExited {
            reason: None,
            exit: None,
            key: implement,
            terminal: terminal_id(2),
            outcome: Some(Outcome::Fail),
            handoff: None,
            restore_point: None,
            ask: ask_id(2),
            now: at(5),
        },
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
    (log, state)
}

#[test]
fn replayed_json_log_equals_live_state() {
    let (log, live) = feature_log();
    let lines: Vec<String> = log
        .iter()
        .map(|event| event.to_json().to_string())
        .collect();

    let replayed = lines
        .iter()
        .map(|line| match serde_json::from_str::<Value>(line) {
            Ok(value) => read(value),
            Err(error) => panic!("line isn't JSON: {error}: {line}"),
        })
        .fold(Patch::initial(), |state, event| {
            Patch::evolve(state, &event)
        });

    assert!(
        log.iter()
            .any(|event| matches!(event, PatchEvent::EdgeTaken { .. })),
        "no edge in {log:?}"
    );
    assert!(
        matches!(log.last(), Some(PatchEvent::AskOpened { .. })),
        "no ask at the end of {log:?}"
    );
    assert_eq!(replayed, live);
    assert_eq!(Patch::wants(&replayed), Patch::wants(&live));
}

/// Where the test patch's worktree goes.
fn worktree_spec() -> WorkdirSpec {
    WorkdirSpec::Worktree {
        repo: PathBuf::from("/repo"),
        path: PathBuf::from("/worktrees/rate-limit"),
    }
}

#[test]
fn stored_event_with_non_slug_outcome_fails_to_read() {
    let mut json = handoff_events()[0].to_json();
    object(&mut json).insert("outcome".to_string(), json!("Big"));

    let result = PatchEvent::from_json(json);

    assert!(result.is_err(), "{result:?}");
}

#[test]
fn phase_ended_without_an_answer_round_trips() {
    let event = PatchEvent::PhaseEnded {
        phase: PhaseNumber::FIRST,
        answer: None,
        at: at(16),
    };

    let json = event.to_json();

    assert!(object(&mut json.clone()).get("answer").is_none(), "{json}");
    assert_eq!(read(json), event);
}

#[test]
fn an_answer_without_an_ask_leaves_ask_out() {
    let answered = PatchEvent::Answered {
        ask: None,
        choice: None,
        text: Some("Now the docs".to_string()),
        action: Some(ActionTaken::Continue),
        review: None,
        by: By::Person,
        via: Via::Cli,
        at: at(14),
    };
    let spawned = PatchEvent::RunSpawned {
        key: graph_key("impl", 3),
        parent: None,
        by: SpawnedBy::Answer { ask: None },
        seq: 4,
        note: Some("Now the docs".to_string()),
        session: None,
        at: at(14),
    };

    for event in [answered, spawned] {
        let json = event.to_json();
        let mut written = json.clone();
        let fields = object(&mut written);
        let ask = match fields.get_mut("by") {
            Some(by) if by.is_object() => object(by).get("ask"),
            _ => fields.get("ask"),
        };

        assert!(ask.is_none(), "{json}");
        assert_eq!(read(json), event);
    }
}

#[test]
fn old_phase_ended_reads_with_its_answer() {
    let json = json!({
        "type": "PhaseEnded",
        "v": 1,
        "phase": 1,
        "answer": ask_id(5).to_string(),
        "at": at(16).to_string(),
    });

    let event = read(json);

    assert_eq!(
        event,
        PatchEvent::PhaseEnded {
            phase: PhaseNumber::FIRST,
            answer: Some(ask_id(5)),
            at: at(16),
        }
    );
}

#[test]
fn run_exited_without_exit_still_loads() {
    let written = PatchEvent::RunExited {
        exit: None,
        key: graph_key("impl", 2),
        restore_point: Some(sha('d')),
        at: at(11),
    };
    let mut line = written.to_json();
    if let Some(fields) = line.as_object_mut() {
        fields.remove("exit");
    }

    let loaded = read(line);

    assert_eq!(loaded, written);
}

// qa #219: the close of a permission ask whose hook went away.
#[test]
fn qa_a_deny_by_patchbay_via_the_harness_round_trips_as_stored_json() {
    let event = PatchEvent::Answered {
        ask: Some(ask_id(9)),
        choice: Some("deny".to_string()),
        text: None,
        action: None,
        review: None,
        by: By::Patchbay,
        via: Via::Harness,
        at: at(20),
    };
    let json = event.to_json();

    assert_eq!(json["via"], "harness", "in {json}");
    assert_eq!(read(json.clone()), event, "in {json}");
}

fn conductor_session_bound() -> PatchEvent {
    PatchEvent::SessionBound {
        of: SessionOf::Conductor(TerminalId::from_uuid(Uuid::from_u128(9))),
        session: session(),
        harness: HarnessId::ClaudeCode,
        version: "2.1.0".to_string(),
        cwd: PathBuf::from("/worktrees/rate-limit"),
        at: at(9),
    }
}

#[test]
fn a_conductors_session_bound_round_trips_with_its_terminal_and_no_key() {
    let json = conductor_session_bound().to_json();

    assert!(json.get("key").is_none(), "{json}");
    assert!(json.get("terminal").is_some(), "{json}");
    assert_eq!(read(json), conductor_session_bound());
}

#[test]
fn a_session_bound_with_neither_key_nor_terminal_is_malformed() {
    let mut json = conductor_session_bound().to_json();
    object(&mut json).remove("terminal");

    let message = malformed_message(read_error(json));

    assert!(
        message.contains("`key`") && message.contains("`terminal`"),
        "{message}"
    );
}

#[test]
fn a_session_bound_with_both_key_and_terminal_is_malformed() {
    let mut json = conductor_session_bound().to_json();
    let key = run_events()[0].to_json()["key"].clone();
    object(&mut json).insert("key".to_string(), key);

    let message = malformed_message(read_error(json));

    assert!(
        message.contains("`key`") && message.contains("`terminal`"),
        "{message}"
    );
}

#[test]
fn a_reused_branch_is_stored_in_the_patchs_workdir() {
    let opened = PatchEvent::PatchOpened {
        patch: patch_id(),
        name: PatchName::new("topic").unwrap(),
        brief: Brief::new("finish it"),
        workdir: WorkdirSpec::ReusedBranch {
            repo: "/repo".into(),
            path: "/wt".into(),
        },
        branch: Branch::new("topic"),
        autonomy: Autonomy::Auto,
        by: pb_core::By::Person,
        parent: None,
        at: Timestamp::UNIX_EPOCH,
    };

    let json = opened.to_json();
    let read = PatchEvent::from_json(json.clone()).unwrap();

    assert_eq!(json["workdir"]["kind"], "reused-branch", "{json}");
    assert_eq!(read, opened);
    assert!(Patch::evolve(Patch::initial(), &read).reuses_branch());
}

#[test]
fn by_conductor_round_trips_through_the_log() {
    let paused = PatchEvent::PatchPaused {
        by: By::Conductor,
        at: at(9),
    };
    let titled = PatchEvent::PatchTitled {
        title: pb_core::PatchTitle::new("Rate limit the API").unwrap(),
        by: By::Conductor,
        at: at(9),
    };

    for event in [paused, titled] {
        let json = event.to_json();

        assert_eq!(json["by"]["kind"], "conductor", "in {json}");
        assert_eq!(read(json.clone()), event, "in {json}");
    }
}

#[test]
fn by_main_conductor_is_stored_as_main_conductor() {
    let event = PatchEvent::PatchPaused {
        by: By::MainConductor,
        at: at(9),
    };

    let json = event.to_json();

    assert_eq!(json["by"]["kind"], "main-conductor", "in {json}");
    assert_eq!(read(json.clone()), event, "in {json}");
}

#[test]
fn an_opened_event_without_by_reads_as_a_persons() {
    let opened = first_events().remove(0);
    let mut stored = opened.to_json();

    stored.as_object_mut().unwrap().remove("by");

    assert_eq!(read(stored), opened);
}

/// #527: the patch whose Conductor started it.
#[test]
fn an_opened_events_parent_round_trips_and_a_missing_one_reads_as_none() {
    let none = first_events().remove(0).to_json();
    let mut with = none.clone();
    with["by"] = serde_json::json!({"kind": "conductor"});
    with["parent"] = serde_json::json!("00000000-0000-0000-0000-000000000009");

    let mut without = none.clone();
    without.as_object_mut().unwrap().remove("parent");

    assert_eq!(none["parent"], serde_json::Value::Null, "{none}");
    assert_eq!(read(with.clone()).to_json(), with);
    assert_eq!(read(without).to_json(), none);
}

#[test]
fn a_limit_with_no_reset_time_reads_back() {
    let limit = PatchEvent::AskOpened {
        ask: ask_id(5),
        kind: AskKind::Next,
        run: Some(graph_key("impl", 2)),
        why: None,
        text: "next?".to_string(),
        choices: vec![],
        at: at(10),
    };
    let mut json = limit.to_json();
    json["why"] = serde_json::json!({"kind": "limit", "resets_at": null});

    let event = PatchEvent::from_json(json.clone()).expect("read");

    assert_eq!(event.to_json(), json);
}
