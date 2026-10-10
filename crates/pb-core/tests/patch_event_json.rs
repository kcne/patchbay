//! Acceptance tests for patch events as stored JSON (#153): every event
//! written as `{"type", "v", ...fields}` and read back to the same event.

use std::path::PathBuf;

use jiff::Timestamp;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use pb_core::{
    AnswerOption, AskId, AskKind, Autonomy, Branch, Brief, By, Cleanup, CommitSha, Decider,
    Driver, EdgeId, EventReadError, HarnessId, LaneId, NoteSource, Origin, Outcome, Patch,
    PatchCommand, PatchEvent, PatchId, Prefill, Resolution, RunKey, RunNumber, RunSegment,
    SessionId, SpawnedBy, StepId, StopCause, SweepNumber, TerminalId, ValidWorkflow, WantKind,
    Why, WorkdirSpec, Workflow, WorkflowId,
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

/// `s1/<step>#<n>`.
fn graph_key(id: &str, n: u32) -> RunKey {
    RunKey::graph(SweepNumber::FIRST, step(id), run(n))
}

/// `s1/research#1/reader.2#1`: a lane's run under another run.
fn lane_key() -> RunKey {
    RunKey {
        sweep: SweepNumber::FIRST,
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

fn sweep_started() -> PatchEvent {
    let workflow = feature();
    PatchEvent::SweepStarted {
        sweep: SweepNumber::FIRST,
        driver: Driver::Graph,
        workflow_fingerprint: workflow.workflow().fingerprint(),
        workflow: Box::new(workflow),
        origin: Origin::Brief,
        at: at(0),
    }
}

fn run_spawned() -> PatchEvent {
    PatchEvent::RunSpawned {
        key: graph_key("impl", 2),
        parent: None,
        by: SpawnedBy::Graph,
        seq: 1,
        at: at(1),
    }
}

fn session() -> SessionId {
    match SessionId::new("5f1c2a9e-session") {
        Ok(session) => session,
        Err(error) => panic!("bad session id: {error}"),
    }
}

/// Every stop cause, the ones #50 doesn't produce too: their stored shape is
/// set now (D25).
fn every_stop_cause() -> Vec<StopCause> {
    vec![
        StopCause::Person,
        StopCause::Limit {
            resets_at: at(3600),
        },
        StopCause::Lost,
        StopCause::HandoffInvalid,
        StopCause::Stuck,
        StopCause::Refusal,
        StopCause::Deadlock,
    ]
}

/// The stop and resume events (#50), with and without their optional fields.
fn stop_and_resume_events() -> Vec<PatchEvent> {
    let mut events = vec![
        PatchEvent::SessionBound {
            key: graph_key("impl", 2),
            session: session(),
            harness: HarnessId::ClaudeCode,
            version: "2.1.0".to_string(),
            cwd: PathBuf::from("/worktrees/rate-limit"),
            at: at(9),
        },
        PatchEvent::StopRequested {
            key: graph_key("impl", 2),
            by: By::Person,
            at: at(10),
        },
        PatchEvent::StopRequested {
            key: graph_key("impl", 2),
            by: By::Patchbay,
            at: at(10),
        },
        PatchEvent::RunStopped {
            key: graph_key("impl", 2),
            cause: StopCause::Person,
            restore_point: None,
            at: at(11),
        },
        PatchEvent::RunResumed {
            key: graph_key("impl", 2),
            prompt: Some("Use the cache".to_string()),
            by: By::Person,
            at: at(12),
        },
        PatchEvent::RunResumed {
            key: graph_key("impl", 2),
            prompt: None,
            by: By::Patchbay,
            at: at(12),
        },
    ];
    for cause in every_stop_cause() {
        events.push(PatchEvent::RunStopped {
            key: graph_key("impl", 2),
            cause,
            restore_point: Some(sha('d')),
            at: at(11),
        });
        events.push(PatchEvent::AskOpened {
            ask: ask_id(4),
            kind: AskKind::Next,
            key: Some(graph_key("impl", 2)),
            why: Some(Why::Stopped(cause)),
            options: vec![],
            suggested: None,
            prefill: None,
            text: format!("run `s1/impl#2` stopped ({cause})"),
            at: at(11),
        });
    }
    events
}

/// `next` asks with options, a suggestion and each prefill, and the whys
/// later issues emit (#141): their stored shape is set now (D25).
fn next_ask_events() -> Vec<PatchEvent> {
    let every_answer = vec![
        AnswerOption::Resume,
        AnswerOption::Retry,
        AnswerOption::SetOutcome,
        AnswerOption::FollowUp,
        AnswerOption::Close,
    ];
    let asked = |why: Why, suggested: AnswerOption, prefill: Option<Prefill>| {
        PatchEvent::AskOpened {
            ask: ask_id(5),
            kind: AskKind::Next,
            key: Some(graph_key("impl", 2)),
            why: Some(why),
            options: every_answer.clone(),
            suggested: Some(suggested),
            prefill,
            text: "what next?".to_string(),
            at: at(13),
        }
    };
    vec![
        asked(
            Why::Stopped(StopCause::HandoffInvalid),
            AnswerOption::Resume,
            Some(Prefill::Prompt("Report your outcome".to_string())),
        ),
        asked(
            Why::Changes,
            AnswerOption::Retry,
            Some(Prefill::Note {
                from: NoteSource::ReviewComments,
                key: graph_key("impl", 2),
            }),
        ),
        asked(
            Why::Cap,
            AnswerOption::Retry,
            Some(Prefill::Note {
                from: NoteSource::KnownGaps,
                key: graph_key("impl", 1),
            }),
        ),
        asked(
            Why::HandedOff,
            AnswerOption::FollowUp,
            Some(Prefill::Instruct { input: None }),
        ),
        asked(
            Why::Ended(Outcome::Fail),
            AnswerOption::FollowUp,
            Some(Prefill::Instruct {
                input: Some("Make `cargo test` pass".to_string()),
            }),
        ),
        asked(
            Why::Ended(Outcome::Success),
            AnswerOption::Close,
            Some(Prefill::Close {
                resolution: Resolution::Done,
                cleanup: Cleanup::Keep,
            }),
        ),
        asked(
            Why::Failed(WantKind::Workdir),
            AnswerOption::SetOutcome,
            Some(Prefill::Close {
                resolution: Resolution::Dropped,
                cleanup: Cleanup::Delete,
            }),
        ),
        asked(Why::Failed(WantKind::Run), AnswerOption::Retry, None),
        asked(Why::Failed(WantKind::Stop), AnswerOption::Retry, None),
        asked(Why::Failed(WantKind::Ask), AnswerOption::Retry, None),
    ]
}

/// One of each event, with and without its optional fields.
fn every_event() -> Vec<PatchEvent> {
    let mut events = first_events();
    events.extend(stop_and_resume_events());
    events.extend(next_ask_events());
    events
}

/// The events of #140 and #153.
fn first_events() -> Vec<PatchEvent> {
    vec![
        PatchEvent::PatchOpened {
            patch: patch_id(),
            brief: Brief::new("Rate-limit the API"),
            workdir: WorkdirSpec::Worktree,
            branch: branch(),
            autonomy: Autonomy::Manual,
            at: at(0),
        },
        sweep_started(),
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
            restore_point: Some(sha('c')),
            at: at(4),
        },
        PatchEvent::RunDone {
            key: graph_key("impl", 2),
            outcome: None,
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
            key: Some(graph_key("impl", 2)),
            why: Some(Why::Ended(Outcome::Fail)),
            options: vec![],
            suggested: None,
            prefill: None,
            text: "run `s1/impl#2` ended with `fail`".to_string(),
            at: at(6),
        },
        PatchEvent::AskOpened {
            ask: ask_id(2),
            kind: AskKind::Next,
            key: Some(graph_key("tc", 3)),
            why: Some(Why::Cap),
            options: vec![],
            suggested: None,
            prefill: None,
            text: "`impl` has had all 4 of its runs".to_string(),
            at: at(7),
        },
        PatchEvent::AskOpened {
            ask: ask_id(3),
            kind: AskKind::Review,
            key: None,
            why: None,
            options: vec![],
            suggested: None,
            prefill: None,
            text: "Review the diff".to_string(),
            at: at(8),
        },
    ]
}

/// The variant's name, as `type` must store it.
fn type_name(event: &PatchEvent) -> &'static str {
    match event {
        PatchEvent::PatchOpened { .. } => "PatchOpened",
        PatchEvent::SweepStarted { .. } => "SweepStarted",
        PatchEvent::WorkdirReady { .. } => "WorkdirReady",
        PatchEvent::RunSpawned { .. } => "RunSpawned",
        PatchEvent::TerminalStarted { .. } => "TerminalStarted",
        PatchEvent::RunDone { .. } => "RunDone",
        PatchEvent::EdgeTaken { .. } => "EdgeTaken",
        PatchEvent::AskOpened { .. } => "AskOpened",
        PatchEvent::SessionBound { .. } => "SessionBound",
        PatchEvent::StopRequested { .. } => "StopRequested",
        PatchEvent::RunStopped { .. } => "RunStopped",
        PatchEvent::RunResumed { .. } => "RunResumed",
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
fn stop_and_resume_events_snapshot() {
    let log: Vec<Value> = stop_and_resume_events()
        .iter()
        .map(PatchEvent::to_json)
        .collect();

    insta::assert_json_snapshot!(log);
}

#[test]
fn next_ask_events_snapshot() {
    let log: Vec<Value> = next_ask_events().iter().map(PatchEvent::to_json).collect();

    insta::assert_json_snapshot!(log);
}

#[test]
fn run_key_round_trips_as_path_string() {
    let event = PatchEvent::RunSpawned {
        key: lane_key(),
        parent: Some(graph_key("impl", 2)),
        by: SpawnedBy::Graph,
        seq: 3,
        at: at(0),
    };

    let json = event.to_json();
    let parsed = "s1/impl#2".parse::<RunKey>();

    assert_eq!(json["key"], "s1/research#1/reader.2#1");
    assert_eq!(json["parent"], "s1/impl#2");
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
fn sweep_started_rechecks_workflow_and_fingerprint() {
    // `start` names a step the workflow doesn't have, and the stored
    // fingerprint is that broken workflow's, so only validation catches it.
    let mut broken = feature().workflow().clone();
    broken.start = step("nowhere");
    let mut invalid = sweep_started().to_json();
    let fields = object(&mut invalid);
    let Some(workflow) = fields.get_mut("workflow") else {
        panic!("SweepStarted has no `workflow`");
    };
    object(workflow).insert("start".to_string(), json!("nowhere"));
    fields.insert(
        "workflow_fingerprint".to_string(),
        json!(broken.fingerprint().as_str()),
    );
    let stored = "0".repeat(64);
    let mut changed = sweep_started().to_json();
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
fn unknown_field_is_rejected() {
    let mut json = run_spawned().to_json();
    object(&mut json).insert("note".to_string(), json!("from a newer build"));

    let message = malformed_message(read_error(json));

    assert!(message.contains("note"), "{message}");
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
            patch: patch_id(),
            workflow: feature(),
            brief: Brief::new("Rate-limit the API"),
            workdir: WorkdirSpec::Worktree,
            branch: branch(),
            autonomy: Autonomy::Manual,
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
            key: plan,
            terminal: terminal_id(1),
            outcome: Some(Outcome::Success),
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
            key: implement,
            terminal: terminal_id(2),
            outcome: Some(Outcome::Fail),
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
