//! Edge cases for stopping, losing and resuming runs (#50, qa).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Debug;
use std::path::PathBuf;

use jiff::Timestamp;
use pb_core::{
    AskId, Autonomy, Branch, Brief, By, Decider, HarnessId, Outcome, Patch, PatchCommand,
    PatchError, PatchEvent, PatchId, PatchState, PatchStatus, PatchWant, Resume, RunKey, RunNumber,
    SessionId, StepId, StopCause, SweepNumber, TerminalId, ValidWorkflow, Why, WorkdirSpec,
    Workflow, WorkflowId,
};
use proptest::prelude::*;
use serde_json::json;
use uuid::Uuid;

/// plan → impl → tc → done; tc fails back to impl. impl may run twice.
const FEATURE: &str = r#"
name = "feature"
start = "plan"

[[step]]
id = "plan"
kind = "agent"
harness = "claude-code"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
max_runs = 2

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "plan"
to = "impl"

[[edge]]
from = "impl"
to = "tc"

[[edge]]
from = "tc"
to = "done"

[[edge]]
from = "tc"
to = "impl"
on = "fail"
"#;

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

fn key(id: &str, n: u32) -> RunKey {
    RunKey::graph(
        SweepNumber::FIRST,
        ok(StepId::new(id)),
        ok(RunNumber::new(n)),
    )
}

fn terminal(n: u128) -> TerminalId {
    TerminalId::from_uuid(Uuid::from_u128(1000 + n))
}

fn ask(n: u128) -> AskId {
    AskId::from_uuid(Uuid::from_u128(2000 + n))
}

fn session(n: u32) -> SessionId {
    ok(SessionId::new(format!("session-{n}")))
}

fn at(second: i64) -> Timestamp {
    ok(Timestamp::from_second(1_800_000_000 + second))
}

fn open() -> PatchCommand {
    PatchCommand::Open {
        patch: PatchId::from_uuid(Uuid::from_u128(1)),
        workflow: workflow(FEATURE),
        brief: Brief::new("brief"),
        workdir: WorkdirSpec::Worktree,
        branch: Branch::new("pb/qa"),
        autonomy: Autonomy::Manual,
        now: at(0),
    }
}

fn workdir_ready() -> PatchCommand {
    PatchCommand::WorkdirReady {
        path: PathBuf::from("/worktrees/qa"),
        branch: Branch::new("pb/qa"),
        base: None,
        now: at(1),
    }
}

fn started(key: RunKey, t: u128) -> PatchCommand {
    PatchCommand::TerminalStarted {
        key,
        terminal: terminal(t),
        restore_point: None,
        now: at(2),
    }
}

fn exited(key: RunKey, t: u128, outcome: Option<Outcome>, a: u128) -> PatchCommand {
    PatchCommand::TerminalExited {
        key,
        terminal: terminal(t),
        outcome,
        restore_point: None,
        ask: ask(a),
        now: at(3),
    }
}

fn lost(key: RunKey, t: u128, a: u128) -> PatchCommand {
    PatchCommand::TerminalLost {
        key,
        terminal: terminal(t),
        restore_point: None,
        ask: ask(a),
        now: at(3),
    }
}

fn stop(a: u128) -> PatchCommand {
    PatchCommand::Stop {
        by: By::Person,
        ask: ask(a),
        now: at(4),
    }
}

fn resume(key: Option<RunKey>, prompt: Option<&str>) -> PatchCommand {
    PatchCommand::Resume {
        key,
        prompt: prompt.map(str::to_string),
        by: By::Person,
        now: at(5),
    }
}

fn session_started(key: RunKey, n: u32) -> PatchCommand {
    PatchCommand::SessionStarted {
        key,
        session: session(n),
        harness: HarnessId::ClaudeCode,
        version: "2.1.0".to_string(),
        cwd: PathBuf::from("/worktrees/qa"),
        now: at(2),
    }
}

/// Decides and folds each command, like the daemon's loop.
fn drive(commands: &[PatchCommand]) -> (PatchState, Vec<PatchEvent>) {
    let mut state = Patch::initial();
    let mut log = Vec::new();
    for command in commands {
        let events = match Patch::decide(&state, command) {
            Ok(events) => events,
            Err(error) => panic!("{command:?} rejected: {error:?}"),
        };
        for event in &events {
            state = Patch::evolve(state, event);
        }
        log.extend(events);
    }
    (state, log)
}

fn fold(log: &[PatchEvent]) -> PatchState {
    log.iter().fold(Patch::initial(), Patch::evolve)
}

fn decide(state: &PatchState, command: &PatchCommand) -> Result<Vec<PatchEvent>, PatchError> {
    Patch::decide(state, command)
}

/// FEATURE up to plan#1 live in terminal 1, with session 1 bound.
fn plan_live() -> Vec<PatchCommand> {
    vec![
        open(),
        workdir_ready(),
        started(key("plan", 1), 1),
        session_started(key("plan", 1), 1),
    ]
}

fn ask_wants(wants: &[PatchWant]) -> Vec<AskId> {
    wants
        .iter()
        .filter_map(|want| match want {
            PatchWant::Ask { ask } => Some(*ask),
            _ => None,
        })
        .collect()
}

fn spawns(events: &[PatchEvent], expected: &RunKey) -> bool {
    events
        .iter()
        .any(|event| matches!(event, PatchEvent::RunSpawned { key, .. } if key == expected))
}

// Invariant: a resumed run continues the same run; when it finishes it
// routes as usual, and its cap isn't charged again.

#[test]
fn resumed_run_that_finishes_routes_as_usual() {
    let mut commands = plan_live();
    commands.extend([
        stop(1),
        exited(key("plan", 1), 1, None, 2),
        resume(Some(key("plan", 1)), Some("go on")),
        started(key("plan", 1), 2),
    ]);
    let (state, _) = drive(&commands);

    let events = ok(decide(
        &state,
        &exited(key("plan", 1), 2, Some(Outcome::Success), 3),
    ));

    assert!(
        matches!(events[0], PatchEvent::RunDone { .. }),
        "{events:?}"
    );
    assert!(spawns(&events, &key("impl", 1)), "{events:?}");
}

#[test]
fn resuming_a_run_twice_doesnt_charge_its_cap() {
    // impl may run twice: stop and resume impl#1, lose and resume it, then
    // tc fails back to impl, which still has its second run.
    let mut commands = plan_live();
    commands.extend([
        exited(key("plan", 1), 1, Some(Outcome::Success), 1),
        started(key("impl", 1), 2),
        stop(2),
        exited(key("impl", 1), 2, None, 3),
        resume(Some(key("impl", 1)), None),
        started(key("impl", 1), 3),
        lost(key("impl", 1), 3, 4),
        resume(None, None),
        started(key("impl", 1), 4),
        exited(key("impl", 1), 4, Some(Outcome::Success), 5),
        started(key("tc", 1), 5),
    ]);
    let (state, _) = drive(&commands);

    let events = ok(decide(
        &state,
        &exited(key("tc", 1), 5, Some(Outcome::Fail), 6),
    ));

    assert!(spawns(&events, &key("impl", 2)), "{events:?}");
}

#[test]
fn lost_shell_step_reruns_without_a_session_and_routes() {
    let mut commands = plan_live();
    commands.extend([
        exited(key("plan", 1), 1, Some(Outcome::Success), 1),
        started(key("impl", 1), 2),
        exited(key("impl", 1), 2, Some(Outcome::Success), 2),
        started(key("tc", 1), 3),
        lost(key("tc", 1), 3, 3),
        resume(Some(key("tc", 1)), None),
    ]);
    let (state, _) = drive(&commands);
    assert_eq!(
        Patch::wants(&state),
        [PatchWant::Run {
            key: key("tc", 1),
            resume: None,
            prompt: None,
        }]
    );

    commands.push(started(key("tc", 1), 4));
    let (state, _) = drive(&commands);
    let events = ok(decide(
        &state,
        &exited(key("tc", 1), 4, Some(Outcome::Fail), 4),
    ));

    assert!(spawns(&events, &key("impl", 2)), "{events:?}");
}

// Invariant: exits and losses are idempotent (D11): a terminal's exit
// reported again, or reported both as exited and lost, changes nothing.

#[test]
fn exit_reported_again_after_a_lost_run_changes_nothing() {
    let mut commands = plan_live();
    commands.push(lost(key("plan", 1), 1, 1));
    let (state, _) = drive(&commands);

    for again in [
        lost(key("plan", 1), 1, 2),
        exited(key("plan", 1), 1, None, 2),
        exited(key("plan", 1), 1, Some(Outcome::Success), 2),
    ] {
        assert_eq!(ok(decide(&state, &again)), [], "{again:?}");
    }
}

#[test]
fn old_terminal_exit_after_resteer_on_stopping_run_routes_nothing() {
    let mut commands = plan_live();
    commands.extend([stop(1), resume(Some(key("plan", 1)), Some("turn left"))]);
    let (state, _) = drive(&commands);

    assert_eq!(
        ok(decide(
            &state,
            &exited(key("plan", 1), 1, Some(Outcome::Success), 2)
        )),
        []
    );
    assert_eq!(
        Patch::wants(&state),
        [PatchWant::Run {
            key: key("plan", 1),
            resume: Some(Resume::Session(session(1))),
            prompt: Some("turn left".to_string()),
        }]
    );
    assert_eq!(state.status(), Some(PatchStatus::Running));
}

#[test]
fn second_resteer_before_the_next_terminal_is_rejected() {
    let mut commands = plan_live();
    commands.push(resume(Some(key("plan", 1)), Some("first")));
    let (state, _) = drive(&commands);

    assert_eq!(
        decide(&state, &resume(Some(key("plan", 1)), Some("second"))),
        Err(PatchError::RunNotStopped(key("plan", 1)))
    );
}

#[test]
fn stop_after_resteer_stops_the_pending_run_at_once() {
    let mut commands = plan_live();
    commands.push(resume(Some(key("plan", 1)), Some("first")));
    let (state, _) = drive(&commands);

    let events = ok(decide(&state, &stop(2)));

    assert!(
        matches!(
            &events[0],
            PatchEvent::RunStopped {
                cause: StopCause::Person,
                restore_point: None,
                ..
            }
        ),
        "{events:?}"
    );
    assert_eq!(events.len(), 2, "{events:?}");
}

// Invariant: Stop is only for runs under way; asking again is harmless.

#[test]
fn stop_after_the_sweep_ended_on_a_next_ask_is_rejected() {
    let mut commands = plan_live();
    commands.extend([
        exited(key("plan", 1), 1, Some(Outcome::Success), 1),
        started(key("impl", 1), 2),
        exited(key("impl", 1), 2, Some(Outcome::Success), 2),
        started(key("tc", 1), 3),
        exited(key("tc", 1), 3, Some(Outcome::Success), 3),
        started(key("done", 1), 4),
        exited(key("done", 1), 4, Some(Outcome::Success), 4),
    ]);
    let (state, _) = drive(&commands);

    assert_eq!(decide(&state, &stop(5)), Err(PatchError::NothingToStop));
    assert_eq!(
        decide(&state, &resume(None, None)),
        Err(PatchError::NothingToResume)
    );
}

#[test]
fn stop_with_only_a_stopped_run_is_rejected() {
    let mut commands = plan_live();
    commands.extend([stop(1), exited(key("plan", 1), 1, None, 2)]);
    let (state, _) = drive(&commands);

    assert_eq!(decide(&state, &stop(3)), Err(PatchError::NothingToStop));
}

// Invariant: one `next` ask while any run is stopped; it closes when none
// is, and a later stop opens a fresh one with its own id.

#[test]
fn stop_resume_stop_opens_a_fresh_ask_each_time() {
    let mut commands = plan_live();
    commands.extend([
        stop(1),
        exited(key("plan", 1), 1, None, 2),
        resume(None, None),
        started(key("plan", 1), 2),
        stop(3),
        exited(key("plan", 1), 2, None, 4),
    ]);
    let (state, log) = drive(&commands);

    let opened: Vec<(AskId, Option<Why>)> = log
        .iter()
        .filter_map(|event| match event {
            PatchEvent::AskOpened { ask, why, .. } => Some((*ask, why.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        opened,
        [
            (ask(2), Some(Why::Stopped(StopCause::Person))),
            (ask(4), Some(Why::Stopped(StopCause::Person))),
        ]
    );
    assert_eq!(ask_wants(&Patch::wants(&state)), [ask(4)]);
    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
    assert_eq!(fold(&log), state);
}

#[test]
fn lost_run_opens_a_lost_ask_and_resume_closes_it() {
    let mut commands = plan_live();
    commands.push(lost(key("plan", 1), 1, 7));
    let (state, log) = drive(&commands);
    assert!(log.iter().any(|event| matches!(
        event,
        PatchEvent::AskOpened { ask: opened, why: Some(Why::Stopped(StopCause::Lost)), .. }
            if *opened == ask(7)
    )));
    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));

    commands.push(resume(Some(key("plan", 1)), None));
    let (state, log) = drive(&commands);

    assert_eq!(state.status(), Some(PatchStatus::Running));
    assert_eq!(
        Patch::wants(&state),
        [PatchWant::Run {
            key: key("plan", 1),
            resume: Some(Resume::Session(session(1))),
            prompt: None,
        }]
    );
    assert_eq!(fold(&log), state);
}

// Invariant: D43, an open patch always wants something, except while a stop
// waits for its terminal to exit.

#[test]
fn open_patch_wants_something_once_its_stopping_run_exits() {
    let mut commands = plan_live();
    commands.push(stop(1));
    let (stopping, _) = drive(&commands);
    assert_eq!(
        Patch::wants(&stopping),
        [],
        "D43's one exemption: a stop in flight"
    );

    commands.push(exited(key("plan", 1), 1, None, 2));
    let (stopped, _) = drive(&commands);

    assert!(
        !Patch::wants(&stopped).is_empty(),
        "an open patch whose run has stopped wants nothing"
    );
}

// Stored JSON: what a reader must turn down.

#[test]
fn stored_stop_events_reject_missing_and_unknown_fields() {
    let key = json!("s1/impl#1");
    let at = "2027-01-15T08:00:00Z";
    let ask = ask(1).as_uuid().to_string();
    let cases = [
        // A missing optional is malformed, not None.
        json!({ "type": "RunResumed", "v": 1, "key": key, "by": { "kind": "person" }, "at": at }),
        json!({ "type": "RunStopped", "v": 1, "key": key, "cause": { "kind": "lost" }, "at": at }),
        json!({ "type": "RunStopped", "v": 1, "key": key, "cause": { "kind": "limit" },
                "restore_point": null, "at": at }),
        json!({ "type": "RunStopped", "v": 1, "key": key, "cause": { "kind": "tired" },
                "restore_point": null, "at": at }),
        json!({ "type": "RunStopped", "v": 1, "key": key, "cause": { "kind": "lost", "x": 1 },
                "restore_point": null, "at": at }),
        json!({ "type": "StopRequested", "v": 1, "key": key, "by": { "kind": "robot" }, "at": at }),
        json!({ "type": "StopRequested", "v": 1, "key": key, "by": { "kind": "person" },
                "cause": { "kind": "person" }, "at": at }),
        json!({ "type": "SessionBound", "v": 1, "key": key, "session": "",
                "harness": "claude-code", "version": "2.1.0", "cwd": "/w", "at": at }),
        json!({ "type": "AskOpened", "v": 1, "ask": ask, "kind": "next", "key": key,
                "why": { "kind": "stopped" }, "options": [], "suggested": null,
                "text": "t", "at": at }),
        json!({ "type": "RunResumed", "v": 2, "key": key, "prompt": null,
                "by": { "kind": "person" }, "at": at }),
    ];
    for case in cases {
        assert!(
            PatchEvent::from_json(case.clone()).is_err(),
            "read {case} without an error"
        );
    }
}

#[test]
fn stored_stop_events_read_back_as_written() {
    // A control for the rejections above: the same shapes, well formed.
    let key = json!("s1/impl#1");
    let at = "2027-01-15T08:00:00Z";
    let ask = ask(1).as_uuid().to_string();
    let cases = [
        json!({ "type": "RunResumed", "v": 1, "key": key, "prompt": null,
                "by": { "kind": "person" }, "at": at }),
        json!({ "type": "RunStopped", "v": 1, "key": key,
                "cause": { "kind": "limit", "resets_at": at }, "restore_point": null, "at": at }),
        json!({ "type": "StopRequested", "v": 1, "key": key, "by": { "kind": "patchbay" },
                "at": at }),
        json!({ "type": "SessionBound", "v": 1, "key": key, "session": "s",
                "harness": "claude-code", "version": "2.1.0", "cwd": "/w", "at": at }),
        json!({ "type": "AskOpened", "v": 1, "ask": ask, "kind": "next", "key": key,
                "why": { "kind": "stopped", "cause": { "kind": "handoff-invalid" } },
                "options": [], "suggested": null, "text": "t", "at": at }),
    ];
    for case in cases {
        let event = match PatchEvent::from_json(case.clone()) {
            Ok(event) => event,
            Err(error) => panic!("couldn't read {case}: {error}"),
        };
        assert_eq!(event.to_json(), case);
    }
}

// Property: under any order of commands the daemon or a person could send,
// replaying the log gives the live state, every event reads back from its
// stored JSON, no stopped or stopping run is wanted, a stopped run always
// leaves an ask in the queue, and at most one stop ask is open.

/// What the test knows of each run from the log alone.
#[derive(Default)]
struct Seen {
    terminal: BTreeMap<RunKey, u128>,
    stopped: BTreeSet<RunKey>,
    stopping: BTreeSet<RunKey>,
    stop_asks: HashSet<AskId>,
}

impl Seen {
    fn see(&mut self, event: &PatchEvent) {
        match event {
            PatchEvent::TerminalStarted { key, terminal, .. } => {
                let n = terminal.as_uuid().as_u128() - 1000;
                self.terminal.insert(key.clone(), n);
            }
            PatchEvent::StopRequested { key, .. } => {
                self.stopping.insert(key.clone());
            }
            PatchEvent::RunStopped { key, .. } => {
                self.stopping.remove(key);
                self.stopped.insert(key.clone());
            }
            PatchEvent::RunResumed { key, .. } => {
                self.stopping.remove(key);
                self.stopped.remove(key);
            }
            PatchEvent::AskOpened {
                ask,
                why: Some(Why::Stopped(_)),
                ..
            } => {
                self.stop_asks.insert(*ask);
            }
            _ => {}
        }
    }
}

fn command_for(pick: (u8, u8), state: &PatchState, seen: &Seen, i: u128) -> Option<PatchCommand> {
    let wants = Patch::wants(state);
    let wanted = wants.iter().find_map(|want| match want {
        PatchWant::Run { key, .. } => Some(key.clone()),
        _ => None,
    });
    let any_key = wanted
        .clone()
        .or_else(|| seen.stopping.iter().next().cloned())
        .or_else(|| seen.stopped.iter().next().cloned())?;
    let current = seen.terminal.get(&any_key).copied().unwrap_or(0);
    let outcome = match pick.1 % 3 {
        0 => Some(Outcome::Success),
        1 => Some(Outcome::Fail),
        _ => None,
    };
    Some(match pick.0 % 8 {
        0 => started(wanted.unwrap_or(any_key), i),
        1 => exited(any_key, current, outcome, i),
        2 => lost(any_key, current, i),
        3 => stop(i),
        4 => resume(None, None),
        5 => resume(Some(any_key), pick.1.is_multiple_of(2).then_some("steer")),
        6 => session_started(any_key, u32::from(pick.1 % 3)),
        // An exit from a terminal the run had before.
        _ => exited(any_key, current.saturating_sub(1), outcome, i),
    })
}

proptest! {
    #[test]
    fn stop_and_resume_keep_replay_and_asks_consistent(
        picks in prop::collection::vec((any::<u8>(), any::<u8>()), 1..60),
    ) {
        let mut state = Patch::initial();
        let mut log = Vec::new();
        let mut seen = Seen::default();
        for command in [open(), workdir_ready()] {
            for event in ok(Patch::decide(&state, &command)) {
                state = Patch::evolve(state, &event);
                log.push(event);
            }
        }
        for (i, pick) in picks.iter().enumerate() {
            let i = u128::try_from(i).unwrap_or(0) + 10;
            let Some(command) = command_for(*pick, &state, &seen, i) else { break };
            let Ok(events) = Patch::decide(&state, &command) else { continue };
            for event in &events {
                let read = PatchEvent::from_json(event.to_json());
                prop_assert_eq!(read.as_ref().ok(), Some(event), "{:?}", read);
                seen.see(event);
                state = Patch::evolve(state, event);
                log.push(event.clone());
            }

            prop_assert_eq!(&fold(&log), &state);
            let wants = Patch::wants(&state);
            for want in &wants {
                if let PatchWant::Run { key, .. } = want {
                    prop_assert!(!seen.stopped.contains(key), "stopped {} wanted", key);
                    prop_assert!(!seen.stopping.contains(key), "stopping {} wanted", key);
                }
            }
            let open_asks = ask_wants(&wants);
            if !seen.stopped.is_empty() {
                prop_assert!(!open_asks.is_empty(), "stopped runs, no ask: {:?}", log);
                prop_assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
            }
            let open_stop_asks = open_asks
                .iter()
                .filter(|ask| seen.stop_asks.contains(ask))
                .count();
            prop_assert!(open_stop_asks <= 1, "two stop asks open: {:?}", wants);
            if seen.stopped.is_empty() {
                prop_assert_eq!(open_stop_asks, 0, "a stop ask outlived its stops: {:?}", log);
            }
        }
    }
}
