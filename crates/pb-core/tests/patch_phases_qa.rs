//! Edge cases for Follow up, Close and Reopen (#163, qa): phase caps at
//! their boundaries, origins across phases, closed patches, and long mixed
//! sequences against the stored log.

use std::fmt::Debug;
use std::path::PathBuf;

use jiff::Timestamp;
use pb_core::{
    Action, AskId, AskKind, Autonomy, Branch, Brief, By, Cleanup, Decider, Driver, DriverKind,
    HandoffRef, HandoffSha, HarnessId, Origin, Outcome, Patch, PatchCommand, PatchError,
    PatchEvent, PatchId, PatchState, PatchStatus, PatchWant, PhaseNumber, Resolution, RunKey,
    SessionId, SpawnedBy, TerminalId, ValidWorkflow, Via, WorkdirSpec, Workflow, WorkflowId,
};
use proptest::prelude::*;
use uuid::Uuid;

/// What the patch wants besides its Conductor, which every open patch wants
/// once its workdir is ready (D53) and `patch_session` tests.
fn wants_but_conductor(state: &pb_core::PatchState) -> Vec<pb_core::PatchWant> {
    let mut wants = Patch::wants(state);
    wants.retain(|want| !matches!(want, pb_core::PatchWant::Conductor { .. }));
    wants
}

fn ok<T, E: Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("unexpected error: {error:?}"),
    }
}

/// impl (agent) → tc (shell) → done (shell); tc's `fail` sends impl back.
const LOOP: &str = r#"
name = "loop"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
max_runs = 2

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"
max_runs = 2

[[edge]]
from = "impl"
to = "tc"

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "tc"
to = "impl"
on = "fail"

[[edge]]
from = "tc"
to = "done"
"#;

fn workflow(id: &str) -> ValidWorkflow {
    ok(ok(Workflow::from_toml(ok(WorkflowId::new(id)), LOOP)).validate())
}

fn phase(n: u32) -> PhaseNumber {
    key(n, "impl", 1).phase
}

fn key(s: u32, id: &str, n: u32) -> RunKey {
    ok(format!("p{s}/{id}#{n}").parse())
}

fn terminal(n: u128) -> TerminalId {
    TerminalId::from_uuid(Uuid::from_u128(1000 + n))
}

fn ask(n: u128) -> AskId {
    AskId::from_uuid(Uuid::from_u128(2000 + n))
}

fn at(second: i64) -> Timestamp {
    ok(Timestamp::from_second(1_800_000_000 + second))
}

fn handoff(n: u128) -> HandoffRef {
    HandoffRef {
        path: PathBuf::from(format!("/worktrees/qa/.patchbay/handoffs/{n}.md")),
        sha: HandoffSha::new("5d41402abc4b2a76b9719d911017c592"),
    }
}

fn open() -> PatchCommand {
    PatchCommand::Open {
        name: ok(pb_core::PatchName::new("rate-limit")),
        patch: PatchId::from_uuid(Uuid::from_u128(1)),
        driver: Driver::Workflow(Box::new(workflow("loop"))),
        brief: Brief::new("brief"),
        workdir: worktree_spec(),
        branch: Branch::new("pb/qa"),
        autonomy: Autonomy::Manual,
        by: pb_core::By::Person,
        parent: None,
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

fn bound(key: RunKey, s: u32) -> PatchCommand {
    PatchCommand::SessionStarted {
        key,
        session: ok(SessionId::new(format!("session-{s}"))),
        harness: HarnessId::ClaudeCode,
        version: "2.1.0".to_string(),
        cwd: PathBuf::from("/worktrees/qa"),
        now: at(2),
    }
}

fn exited(
    key: RunKey,
    t: u128,
    outcome: Option<Outcome>,
    handoff: Option<HandoffRef>,
    a: u128,
) -> PatchCommand {
    PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key,
        terminal: terminal(t),
        outcome,
        handoff,
        restore_point: None,
        ask: ask(a),
        now: at(3),
    }
}

fn answer(a: u128, text: Option<&str>, action: Action, by: By) -> PatchCommand {
    PatchCommand::Answer {
        ask: ask(a),
        choice: None,
        text: text.map(str::to_string),
        action: Some(action),
        review: None,
        next: ask(a),
        by,
        via: Via::Cli,
        now: at(4),
    }
}

fn follow_up(id: &str) -> Action {
    Action::FollowUp {
        driver: Driver::Workflow(Box::new(workflow(id))),
    }
}

fn close(cleanup: Cleanup) -> Action {
    Action::Close {
        resolution: Resolution::Done,
        cleanup,
    }
}

fn reopen(a: u128, by: By) -> PatchCommand {
    PatchCommand::Reopen {
        by,
        ask: ask(a),
        now: at(5),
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

/// The log read back from stored JSON, folded from scratch.
fn replayed(log: &[PatchEvent]) -> PatchState {
    log.iter()
        .map(|event| ok(PatchEvent::from_json(event.to_json())))
        .fold(Patch::initial(), |state, event| {
            Patch::evolve(state, &event)
        })
}

/// Phase `s`'s impl#1 runs in terminal `t` and ends `success` with no
/// handoff, then tc#1 runs and ends `success` and done#1 ends `fail`: the
/// `next` ask `a` is `ended(fail)` about done#1.
fn phase_to_ask(s: u32, t: u128, a: u128) -> Vec<PatchCommand> {
    vec![
        started(key(s, "impl", 1), t),
        bound(key(s, "impl", 1), s),
        exited(key(s, "impl", 1), t, Some(Outcome::Success), None, a),
        started(key(s, "tc", 1), t + 1),
        exited(key(s, "tc", 1), t + 1, Some(Outcome::Success), None, a),
        started(key(s, "done", 1), t + 2),
        exited(key(s, "done", 1), t + 2, Some(Outcome::Fail), None, a),
    ]
}

/// Opens the patch, runs phase 1 to its ask 1, then follows up by a
/// person into `ids[i]` as phase i+2, each run to its ask.
fn phases_of(ids: &[&str]) -> Vec<PatchCommand> {
    let mut commands = vec![open(), workdir_ready()];
    commands.extend(phase_to_ask(1, 10, 1));
    for (i, id) in ids.iter().enumerate() {
        let s = u32::try_from(i).unwrap_or(0) + 2;
        let a = u128::from(s) - 1;
        commands.push(answer(a, None, follow_up(id), By::Person));
        commands.extend(phase_to_ask(s, u128::from(s) * 10, a + 1));
    }
    commands
}

#[test]
fn qa_patchbay_may_start_the_tenth_phase_but_not_the_eleventh() {
    // Phase 1 ran `loop`; phases 2..=9 ran w2..w9: nine phases.
    let ids = ["w2", "w3", "w4", "w5", "w6", "w7", "w8", "w9"];
    let mut commands = phases_of(&ids);
    commands.push(answer(9, None, follow_up("w10"), By::Patchbay));
    commands.extend(phase_to_ask(10, 100, 10));

    let (state, _) = drive(&commands);

    let refused = Patch::decide(&state, &answer(10, None, follow_up("w11"), By::Patchbay));
    assert_eq!(refused, Err(PatchError::PatchPhaseCapNeedsPerson));
}

#[test]
fn qa_follow_up_starts_from_an_earlier_phases_handoff_when_the_latest_phase_has_none() {
    let commands = vec![
        open(),
        workdir_ready(),
        started(key(1, "impl", 1), 1),
        bound(key(1, "impl", 1), 1),
        exited(key(1, "impl", 1), 1, Some(Outcome::Success), None, 1),
        started(key(1, "tc", 1), 2),
        exited(
            key(1, "tc", 1),
            2,
            Some(Outcome::Success),
            Some(handoff(1)),
            1,
        ),
        started(key(1, "done", 1), 3),
        exited(key(1, "done", 1), 3, Some(Outcome::Fail), None, 1),
        answer(1, None, follow_up("ship"), By::Person),
    ];
    let (state, mut log) = drive(&commands);
    let mut more = phase_to_ask(2, 20, 2);
    more.push(answer(2, None, follow_up("docs"), By::Person));
    let mut live = state;
    for command in &more {
        let events = ok(Patch::decide(&live, command));
        live = events.iter().fold(live, Patch::evolve);
        log.extend(events);
    }

    let origins: Vec<Origin> = log
        .iter()
        .filter_map(|event| match event {
            PatchEvent::PhaseStarted { origin, .. } => Some(origin.clone()),
            _ => None,
        })
        .collect();
    let s1_tc = Origin::Handoff {
        run: key(1, "tc", 1),
    };
    assert_eq!(origins, [Origin::Brief, s1_tc.clone(), s1_tc]);
    assert_eq!(replayed(&log), live);
}

#[test]
fn qa_reopen_then_follow_up_starts_the_next_phase_and_counts_the_first() {
    let mut commands = vec![open(), workdir_ready()];
    commands.extend(phase_to_ask(1, 10, 1));
    commands.extend([
        answer(1, Some("bye"), close(Cleanup::Keep), By::Person),
        reopen(2, By::Person),
    ]);
    let (state, log) = drive(&commands);

    // Close's text isn't handed to anything after Reopen.
    assert_eq!(
        wants_but_conductor(&state),
        [PatchWant::Ask { ask: ask(2) }]
    );
    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
    assert_eq!(replayed(&log), state);

    // `loop` swept the patch once already: Patchbay can't follow up into it.
    assert_eq!(
        Patch::decide(&state, &answer(2, None, follow_up("loop"), By::Patchbay)),
        Err(PatchError::PhaseCapNeedsPerson(DriverKind::Workflow(ok(
            WorkflowId::new("loop")
        ))))
    );
    let events = ok(Patch::decide(
        &state,
        &answer(2, None, follow_up("ship"), By::Patchbay),
    ));
    let started_phase = events.iter().find_map(|event| match event {
        PatchEvent::PhaseStarted { phase, .. } => Some(*phase),
        _ => None,
    });
    assert_eq!(started_phase, Some(phase(2)));
    let next = events.iter().fold(state, Patch::evolve);
    assert_eq!(
        wants_but_conductor(&next),
        [PatchWant::Run {
            key: key(2, "impl", 1),
            continuation: None,
            message: None,
        }]
    );
}

#[test]
fn qa_a_closed_patch_ignores_a_late_exit_of_its_last_runs_terminal() {
    // done#1 was done in terminal 12; Close, then a late exit from it.
    let mut commands = vec![open(), workdir_ready()];
    commands.extend(phase_to_ask(1, 10, 1));
    commands.push(answer(1, None, close(Cleanup::Keep), By::Person));
    let (state, _) = drive(&commands);

    assert_eq!(wants_but_conductor(&state), []);
    assert_eq!(
        Patch::decide(
            &state,
            &exited(key(1, "done", 1), 12, Some(Outcome::Success), None, 3)
        ),
        Ok(vec![])
    );
}

#[test]
fn qa_reopened_ask_continues_past_a_cap_only_for_a_person() {
    // impl ⇄ tc twice: the cap ask 4 about impl#2; Close; Reopen asks about
    // tc#2, the last run, whose step had both its runs.
    let commands = vec![
        open(),
        workdir_ready(),
        started(key(1, "impl", 1), 1),
        bound(key(1, "impl", 1), 1),
        exited(key(1, "impl", 1), 1, Some(Outcome::Success), None, 1),
        started(key(1, "tc", 1), 2),
        exited(key(1, "tc", 1), 2, Some(Outcome::Fail), None, 2),
        started(key(1, "impl", 2), 3),
        bound(key(1, "impl", 2), 2),
        exited(key(1, "impl", 2), 3, Some(Outcome::Success), None, 3),
        started(key(1, "tc", 2), 4),
        exited(key(1, "tc", 2), 4, Some(Outcome::Fail), None, 4),
        answer(4, None, close(Cleanup::Keep), By::Person),
        reopen(5, By::Patchbay),
    ];
    let (state, _) = drive(&commands);

    let by_patchbay = Patch::decide(&state, &answer(5, None, Action::Continue, By::Patchbay));
    assert!(
        matches!(by_patchbay, Err(PatchError::CapNeedsPerson(_))),
        "{by_patchbay:?}"
    );
    let by_person = ok(Patch::decide(
        &state,
        &answer(5, None, Action::Continue, By::Person),
    ));
    assert!(
        by_person.iter().any(|event| matches!(
            event,
            PatchEvent::RunSpawned { key: spawned, by: SpawnedBy::Answer { .. }, .. }
                if *spawned == key(1, "tc", 3)
        )),
        "{by_person:?}"
    );
}

#[test]
fn qa_closing_with_delete_after_a_reopen_wants_cleanup_and_forbids_reopening() {
    let mut commands = vec![open(), workdir_ready()];
    commands.extend(phase_to_ask(1, 10, 1));
    commands.extend([
        answer(1, None, close(Cleanup::Keep), By::Person),
        reopen(2, By::Person),
        PatchCommand::Answer {
            ask: ask(2),
            choice: None,
            text: None,
            action: Some(close(Cleanup::Delete)),
            review: None,
            next: ask(2),
            by: By::Person,
            via: Via::App,
            now: at(1000),
        },
    ]);
    let (state, log) = drive(&commands);

    assert_eq!(wants_but_conductor(&state), [PatchWant::Cleanup]);
    let back = replayed(&log);
    assert_eq!(wants_but_conductor(&back), wants_but_conductor(&state));
    assert_eq!(
        Patch::decide(&state, &reopen(3, By::Person)),
        Err(PatchError::Deleted)
    );
}

/// What the proptest does next, picked from a byte.
fn pick_by(pick: u8) -> By {
    if pick.is_multiple_of(2) {
        By::Person
    } else {
        By::Patchbay
    }
}

fn pick_cleanup(pick: u8) -> Cleanup {
    if pick.is_multiple_of(2) {
        Cleanup::Keep
    } else {
        Cleanup::Delete
    }
}

/// The newest open `next` ask in the log, if one is open.
fn open_next_ask(log: &[PatchEvent]) -> Option<AskId> {
    let mut open = Vec::new();
    for event in log {
        match event {
            PatchEvent::AskOpened {
                ask,
                kind: AskKind::Next,
                ..
            } => open.push(*ask),
            PatchEvent::Answered { ask, .. } => open.retain(|open| Some(*open) != *ask),
            _ => {}
        }
    }
    assert!(open.len() <= 1, "two next asks open: {open:?}");
    open.last().copied()
}

/// Run keys spawned and not yet done or exited, with their live terminal.
fn runs_under_way(log: &[PatchEvent]) -> Vec<(RunKey, Option<TerminalId>)> {
    let mut runs: Vec<(RunKey, Option<TerminalId>)> = Vec::new();
    for event in log {
        match event {
            PatchEvent::RunSpawned { key, .. } => runs.push((key.clone(), None)),
            PatchEvent::RunContinued { key, .. } => runs.push((key.clone(), None)),
            PatchEvent::TerminalStarted { key, terminal, .. } => {
                for run in runs.iter_mut().filter(|(k, _)| k == key) {
                    run.1 = Some(*terminal);
                }
            }
            PatchEvent::RunDone { key, .. } | PatchEvent::RunExited { key, .. } => {
                runs.retain(|(k, _)| k != key);
            }
            _ => {}
        }
    }
    runs
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Long mixed sequences of runs, Follow up, Close, Reopen and
    /// WorkdirRemoved, by a person or Patchbay: the stored log replays to
    /// the live state; wants are empty only for a closed patch; a closed
    /// patch wants at most its cleanup; runs are spawned only in the
    /// newest phase; phases count up by one and end the newest; Patchbay
    /// never starts a phase past `max_phases` (1) of a workflow or the
    /// patch's 10, nor reopens the patch a fourth time.
    #[test]
    fn qa_phases_stay_consistent_and_bounded(
        picks in prop::collection::vec(any::<(u8, u8, u8)>(), 1..120),
    ) {
        let (mut live, mut log) = drive(&[open(), workdir_ready()]);
        let mut next_id: u128 = 100;
        for (what, by, extra) in picks {
            next_id += 1;
            let command = if live.status() == Some(PatchStatus::Closed) {
                if what.is_multiple_of(3) {
                    PatchCommand::WorkdirRemoved { now: at(6) }
                } else {
                    reopen(next_id, pick_by(by))
                }
            } else if let Some(a) = open_next_ask(&log) {
                let action = match what % 5 {
                    0 => Action::Continue,
                    1 => Action::Rerun { from_start: false },
                    2 | 3 => follow_up(["loop", "ship", "docs"][usize::from(extra % 3)]),
                    _ => close(pick_cleanup(extra)),
                };
                answer(a.as_uuid().as_u128() - 2000, None, action, pick_by(by))
            } else if let Some((run, terminal_now)) = runs_under_way(&log).first().cloned() {
                match terminal_now {
                    None => started(run, next_id),
                    Some(t) => {
                        let outcome = match extra % 3 {
                            0 => Some(Outcome::Success),
                            1 => Some(Outcome::Fail),
                            _ => None,
                        };
                        let handoff = what.is_multiple_of(2).then(|| handoff(next_id));
                        let t = t.as_uuid().as_u128() - 1000;
                        exited(run, t, outcome, handoff, next_id)
                    }
                }
            } else {
                continue;
            };
            let Ok(events) = Patch::decide(&live, &command) else {
                continue;
            };

            // Bounded automatic work, checked against the log before it.
            if let PatchCommand::Answer { by: By::Patchbay, action: Some(Action::FollowUp { driver }), .. } = &command {
                let id = driver.kind();
                let swept: Vec<DriverKind> = log.iter().filter_map(|event| match event {
                    PatchEvent::PhaseStarted { driver, .. } => Some(driver.kind()),
                    _ => None,
                }).collect();
                prop_assert!(!swept.contains(&id), "Patchbay swept {id:?} again");
                prop_assert!(swept.len() < 10, "Patchbay started phase {}", swept.len() + 1);
            }
            if let PatchCommand::Reopen { by: By::Patchbay, .. } = &command {
                let automatic = log.iter().filter(|event| matches!(
                    event,
                    PatchEvent::PatchReopened { by: By::Patchbay, .. },
                )).count();
                prop_assert!(automatic < 3, "Patchbay reopened {} times", automatic + 1);
            }

            for event in &events {
                live = Patch::evolve(live, event);
            }
            log.extend(events.iter().cloned());

            // Reopen comes back at exactly its ask.
            if let PatchCommand::Reopen { ask, .. } = &command {
                prop_assert_eq!(wants_but_conductor(&live), vec![PatchWant::Ask { ask: *ask }]);
            }
            let wants = wants_but_conductor(&live);
            if live.status() == Some(PatchStatus::Closed) {
                prop_assert!(
                    wants.iter().all(|want| matches!(want, PatchWant::Cleanup)),
                    "a closed patch wants {wants:?}"
                );
            } else {
                // A finished phase waits for the next message, not for work.
                prop_assert!(
                    live.status() == Some(PatchStatus::Finished) || !wants.is_empty(),
                    "an open patch wants nothing; log {log:?}"
                );
            }
        }

        // Phases count up by one; PhaseEnded names the newest; every run is
        // spawned in the newest phase.
        let mut newest = 0u32;
        for event in &log {
            match event {
                PatchEvent::PhaseStarted { phase, .. } => {
                    prop_assert_eq!(phase.get(), newest + 1);
                    newest = phase.get();
                }
                PatchEvent::PhaseEnded { phase, .. } => prop_assert_eq!(phase.get(), newest),
                PatchEvent::RunSpawned { key, .. } => prop_assert_eq!(key.phase.get(), newest),
                _ => {}
            }
        }
        let back = replayed(&log);
        prop_assert_eq!(wants_but_conductor(&back), wants_but_conductor(&live));
        prop_assert_eq!(back, live);
    }
}

/// Where the test patch's worktree goes.
fn worktree_spec() -> WorkdirSpec {
    WorkdirSpec::Worktree {
        repo: PathBuf::from("/repo"),
        path: PathBuf::from("/worktrees/rate-limit"),
    }
}
