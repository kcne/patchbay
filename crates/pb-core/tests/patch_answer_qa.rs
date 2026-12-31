//! Edge cases for answering the `next` ask (#167, qa): Continue, Rerun and
//! Go to step across caps, restore points, stale asks and the stored log.

use std::fmt::Debug;
use std::path::PathBuf;

use jiff::Timestamp;
use pb_core::{
    Action, AskId, AskKind, Autonomy, Branch, Brief, By, CommitSha, Continuation, Decider, Driver,
    HarnessId, Outcome, Patch, PatchCommand, PatchError, PatchEvent, PatchId, PatchState,
    PatchStatus, PatchWant, PhaseNumber, RunKey, RunNumber, SessionId, SpawnedBy, StepId, StepKind,
    TerminalId, ValidWorkflow, Via, Why, WorkdirSpec, Workflow, WorkflowId,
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

/// impl ⇄ review: review sends impl back on `fail`, else goes on to `done`.
const LOOP: &str = r#"
name = "loop"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
max_runs = 2

[[step]]
id = "review"
kind = "shell"
command = "cargo test"
max_runs = 2

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "impl"
to = "review"

[[edge]]
from = "review"
to = "impl"
on = "fail"

[[edge]]
from = "review"
to = "done"
"#;

fn workflow(text: &str) -> ValidWorkflow {
    let id = ok(WorkflowId::new("qa"));
    ok(ok(Workflow::from_toml(id, text)).validate())
}

fn step(id: &str) -> StepId {
    ok(StepId::new(id))
}

fn key(id: &str, n: u32) -> RunKey {
    RunKey::graph(PhaseNumber::FIRST, step(id), ok(RunNumber::new(n)))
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

fn sha(n: u32) -> CommitSha {
    CommitSha::new(format!("c{n}"))
}

fn at(second: i64) -> Timestamp {
    ok(Timestamp::from_second(1_800_000_000 + second))
}

fn open() -> PatchCommand {
    PatchCommand::Open {
        name: ok(pb_core::PatchName::new("rate-limit")),
        patch: PatchId::from_uuid(Uuid::from_u128(1)),
        driver: Driver::Workflow(Box::new(workflow(LOOP))),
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

fn started(key: RunKey, t: u128, restore_point: Option<CommitSha>) -> PatchCommand {
    PatchCommand::TerminalStarted {
        key,
        terminal: terminal(t),
        restore_point,
        now: at(2),
    }
}

fn bound(key: RunKey, s: u32) -> PatchCommand {
    PatchCommand::SessionStarted {
        key,
        session: session(s),
        harness: HarnessId::ClaudeCode,
        version: "2.1.0".to_string(),
        cwd: PathBuf::from("/worktrees/qa"),
        now: at(2),
    }
}

fn exited(key: RunKey, t: u128, outcome: Option<Outcome>, a: u128) -> PatchCommand {
    PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key,
        terminal: terminal(t),
        outcome,
        handoff: None,
        restore_point: None,
        ask: ask(a),
        now: at(3),
    }
}

fn answer(a: u128, text: Option<&str>, action: Option<Action>, by: By) -> PatchCommand {
    PatchCommand::Answer {
        ask: ask(a),
        choice: None,
        text: text.map(str::to_string),
        action,
        review: None,
        next: ask(a),
        by,
        via: Via::Cli,
        now: at(4),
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

/// impl#1 (started at c1, session 1) → review#1 fails → impl#2 (started at
/// c2, session 2) → review#2 fails: the cap ask 9 about impl#2.
fn impl_capped() -> Vec<PatchCommand> {
    vec![
        open(),
        workdir_ready(),
        started(key("impl", 1), 1, Some(sha(1))),
        bound(key("impl", 1), 1),
        exited(key("impl", 1), 1, Some(Outcome::Success), 1),
        started(key("review", 1), 2, Some(sha(11))),
        exited(key("review", 1), 2, Some(Outcome::Fail), 2),
        started(key("impl", 2), 3, Some(sha(2))),
        bound(key("impl", 2), 2),
        exited(key("impl", 2), 3, Some(Outcome::Success), 3),
        started(key("review", 2), 4, Some(sha(12))),
        exited(key("review", 2), 4, Some(Outcome::Fail), 9),
    ]
}

#[test]
fn qa_rerun_from_start_on_a_cap_ask_restores_where_the_capped_steps_latest_run_started() {
    let mut commands = impl_capped();
    commands.push(answer(
        9,
        Some("Smaller"),
        Some(Action::Rerun { from_start: true }),
        By::Person,
    ));

    let (state, log) = drive(&commands);

    assert_eq!(
        wants_but_conductor(&state),
        vec![
            PatchWant::Restore {
                key: key("impl", 3),
                to: sha(2),
            },
            PatchWant::Run {
                key: key("impl", 3),
                continuation: None,
                message: Some("Smaller".to_string()),
            },
        ]
    );
    let back = replayed(&log);
    assert_eq!(back, state);
    assert_eq!(wants_but_conductor(&back), wants_but_conductor(&state));
}

#[test]
fn qa_a_rerun_from_start_run_that_exits_and_continues_wants_no_second_restore() {
    let mut commands = impl_capped();
    commands.extend([
        answer(
            9,
            None,
            Some(Action::Rerun { from_start: true }),
            By::Person,
        ),
        started(key("impl", 3), 5, Some(sha(2))),
        bound(key("impl", 3), 3),
        exited(key("impl", 3), 5, None, 10),
        answer(10, Some("Go on"), None, By::Person),
    ]);

    let (state, log) = drive(&commands);

    assert_eq!(
        wants_but_conductor(&state),
        vec![PatchWant::Run {
            key: key("impl", 3),
            continuation: Some(Continuation::Session(session(3))),
            message: Some("Go on".to_string()),
        }]
    );
    assert_eq!(replayed(&log), state);
}

#[test]
fn qa_after_a_person_goes_past_a_cap_the_graph_asks_again_and_patchbay_still_cant() {
    let mut commands = impl_capped();
    commands.extend([
        answer(9, Some("Once more"), Some(Action::Continue), By::Person),
        started(key("impl", 3), 5, Some(sha(3))),
        bound(key("impl", 3), 3),
        exited(key("impl", 3), 5, Some(Outcome::Success), 10),
    ]);
    // review is at its cap too, so impl#3's edge into review asks.
    let (state, log) = drive(&commands);
    let last = log.last().cloned();
    assert!(
        matches!(
            &last,
            Some(PatchEvent::AskOpened { run: Some(run), why: Some(Why::Cap), .. })
                if *run == key("review", 2)
        ),
        "{last:?}"
    );

    for action in [
        Action::Continue,
        Action::Rerun { from_start: false },
        Action::GoToStep {
            step: step("review"),
        },
        Action::GoToStep { step: step("impl") },
    ] {
        assert!(
            matches!(
                Patch::decide(
                    &state,
                    &answer(10, None, Some(action.clone()), By::Patchbay)
                ),
                Err(PatchError::CapNeedsPerson(_))
            ),
            "{action:?}"
        );
    }
    // A step that still has runs left takes an automatic answer.
    let events = ok(Patch::decide(
        &state,
        &answer(
            10,
            None,
            Some(Action::GoToStep { step: step("done") }),
            By::Patchbay,
        ),
    ));
    assert!(events.iter().any(|event| matches!(
        event,
        PatchEvent::RunSpawned { key: spawned, by: SpawnedBy::Answer { .. }, .. }
            if *spawned == key("done", 1)
    )));
}

#[test]
fn qa_patchbay_continues_an_exited_run_at_its_cap() {
    let mut commands = impl_capped();
    commands.extend([
        answer(
            9,
            None,
            Some(Action::Rerun { from_start: false }),
            By::Person,
        ),
        started(key("impl", 3), 5, None),
        bound(key("impl", 3), 3),
        exited(key("impl", 3), 5, None, 10),
    ]);
    let (state, _) = drive(&commands);

    let events = ok(Patch::decide(
        &state,
        &answer(10, Some("Go on"), None, By::Patchbay),
    ));

    assert!(matches!(
        events.as_slice(),
        [PatchEvent::Answered { .. }, PatchEvent::RunContinued { .. }]
    ));
}

#[test]
fn qa_a_stale_or_repeated_answer_is_rejected_without_events() {
    let mut commands = impl_capped();
    commands.push(answer(9, None, Some(Action::Continue), By::Person));
    let (state, _) = drive(&commands);
    assert_eq!(state.status(), Some(PatchStatus::Running));

    for stale in [9, 3, 1] {
        assert_eq!(
            Patch::decide(&state, &answer(stale, Some("again"), None, By::Person)),
            Err(PatchError::AskNotOpen(ask(stale)))
        );
    }
}

#[test]
fn qa_go_to_an_unknown_step_is_rejected_and_leaves_the_exited_run_alone() {
    let (state, _) = drive(&[
        open(),
        workdir_ready(),
        started(key("impl", 1), 1, None),
        exited(key("impl", 1), 1, None, 1),
    ]);

    assert_eq!(
        Patch::decide(
            &state,
            &answer(
                1,
                None,
                Some(Action::GoToStep {
                    step: step("nowhere"),
                }),
                By::Person,
            ),
        ),
        Err(PatchError::UnknownStep(step("nowhere")))
    );
}

#[test]
fn qa_continue_on_a_done_agent_run_resumes_and_its_next_exit_continues_the_session() {
    let mut commands = impl_capped();
    commands.extend([answer(
        9,
        Some("Fix the test"),
        Some(Action::Continue),
        By::Person,
    )]);
    let (state, log) = drive(&commands);
    assert_eq!(
        wants_but_conductor(&state),
        vec![PatchWant::Run {
            key: key("impl", 3),
            continuation: Some(Continuation::Resume(session(2))),
            message: Some("Fix the test".to_string()),
        }]
    );
    assert_eq!(replayed(&log), state);

    commands.extend([
        started(key("impl", 3), 5, None),
        bound(key("impl", 3), 7),
        exited(key("impl", 3), 5, None, 10),
        answer(10, None, Some(Action::Continue), By::Person),
    ]);
    let (state, log) = drive(&commands);
    assert_eq!(
        wants_but_conductor(&state),
        vec![PatchWant::Run {
            key: key("impl", 3),
            continuation: Some(Continuation::Session(session(7))),
            message: None,
        }]
    );
    assert_eq!(replayed(&log), state);
}

#[test]
fn qa_one_spawn_per_answer_keeps_seq_and_run_numbers_in_order() {
    let mut commands = vec![
        open(),
        workdir_ready(),
        started(key("impl", 1), 1, Some(sha(1))),
        bound(key("impl", 1), 1),
        exited(key("impl", 1), 1, None, 1),
        answer(
            1,
            None,
            Some(Action::GoToStep {
                step: step("review"),
            }),
            By::Person,
        ),
    ];
    commands.extend([
        started(key("review", 1), 2, Some(sha(2))),
        exited(key("review", 1), 2, Some(Outcome::Fail), 2),
    ]);
    let (_, log) = drive(&commands);

    let spawned: Vec<(RunKey, u32)> = log
        .iter()
        .filter_map(|event| match event {
            PatchEvent::RunSpawned { key, seq, .. } => Some((key.clone(), *seq)),
            _ => None,
        })
        .collect();
    assert_eq!(
        spawned,
        vec![
            (key("impl", 1), 1),
            (key("review", 1), 2),
            (key("impl", 2), 3),
        ]
    );
    assert!(log.contains(&PatchEvent::RunDone {
        key: key("impl", 1),
        outcome: None,
        handoff: None,
        restore_point: None,
        at: at(4),
    }));
}

/// The `max_runs` of each step in [`LOOP`].
fn cap_of(step: &StepId) -> u32 {
    match step.as_str() {
        "done" => 3,
        _ => 2,
    }
}

fn picked_action(pick: u8) -> Option<Action> {
    match pick % 7 {
        0 => None,
        1 => Some(Action::Continue),
        2 => Some(Action::Rerun { from_start: false }),
        3 => Some(Action::Rerun { from_start: true }),
        4 => Some(Action::GoToStep { step: step("impl") }),
        5 => Some(Action::GoToStep {
            step: step("review"),
        }),
        _ => Some(Action::GoToStep { step: step("done") }),
    }
}

proptest! {
    #[test]
    fn qa_answers_with_restore_points_replay_from_json_and_stay_bounded(
        picks in prop::collection::vec(any::<(u8, u8, bool, bool)>(), 1..120),
    ) {
        let valid = workflow(LOOP);
        let kind_of = |key: &RunKey| match valid.workflow().step(&key.path[0].step) {
            Some(step) => step.kind(),
            None => panic!("no step for {key}"),
        };
        let (mut state, mut log) = drive(&[open()]);
        let mut live: std::collections::BTreeMap<RunKey, TerminalId> = Default::default();
        let mut open_asks: Vec<AskId> = Vec::new();
        let mut counter: u128 = 100;
        for (pick, second, by_person, with_restore) in picks {
            counter += 1;
            let wants = wants_but_conductor(&state);
            let run = wants.iter().find_map(|want| match want {
                PatchWant::Run { key, .. } => Some(key.clone()),
                _ => None,
            });
            let command = match (wants.first(), run) {
                (Some(PatchWant::Workdir), _) => workdir_ready(),
                (_, Some(key)) => match live.get(&key).copied() {
                    None => {
                        let t = TerminalId::from_uuid(Uuid::from_u128(counter));
                        live.insert(key.clone(), t);
                        PatchCommand::TerminalStarted {
                            key,
                            terminal: t,
                            restore_point: with_restore
                                .then(|| CommitSha::new(format!("c{counter}"))),
                            now: at(2),
                        }
                    }
                    Some(_) if pick % 4 == 0 && kind_of(&key) != StepKind::Shell => {
                        bound(key, u32::try_from(counter).unwrap_or(0))
                    }
                    Some(t) => PatchCommand::TerminalExited {
                        reason: None,
                        exit: None,
                        handoff: None,
                        outcome: match pick % 4 {
                            1 => None,
                            2 => Some(Outcome::Fail),
                            _ => Some(Outcome::Success),
                        },
                        key,
                        terminal: t,
                        restore_point: None,
                        ask: AskId::from_uuid(Uuid::from_u128(counter)),
                        now: at(3),
                    },
                },
                _ => {
                    let Some(open) = open_asks.first().copied() else { break };
                    PatchCommand::Answer {
                        ask: open,
                        choice: None,
                        text: (second % 2 == 0).then(|| "words".to_string()),
                        action: picked_action(second),
                        review: None,
                        next: open,
                        by: if by_person { By::Person } else { By::Patchbay },
                        via: Via::App,
                        now: at(4),
                    }
                }
            };
            let (command, events) = match Patch::decide(&state, &command) {
                Ok(events) => (command, events),
                // A rejected answer: the plainest one a person can give.
                Err(_) => {
                    let Some(open) = open_asks.first().copied() else { break };
                    let fallback = PatchCommand::Answer {
                        ask: open,
                        choice: None,
                        text: None,
                        action: Some(Action::Rerun { from_start: false }),
                        review: None,
                        next: open,
                        by: By::Person,
                        via: Via::App,
                        now: at(4),
                    };
                    let events = ok(Patch::decide(&state, &fallback));
                    (fallback, events)
                }
            };
            // Only a person goes past a cap (D22, D43).
            let by_a_person = matches!(
                &command,
                PatchCommand::Answer { by: By::Person, .. }
            );
            for event in &events {
                if let PatchEvent::RunSpawned { key, .. } = event {
                    let segment = &key.path[0];
                    if segment.n.get() > cap_of(&segment.step) {
                        prop_assert!(by_a_person, "{:?} spawned {}", command, key);
                    }
                }
                match event {
                    PatchEvent::AskOpened { ask, kind: AskKind::Next, .. } => {
                        open_asks.push(*ask);
                    }
                    PatchEvent::Answered { ask, .. } => {
                        open_asks.retain(|open| Some(*open) != *ask);
                    }
                    PatchEvent::RunExited { key, .. } | PatchEvent::RunDone { key, .. } => {
                        live.remove(key);
                    }
                    _ => {}
                }
                state = Patch::evolve(state, event);
            }
            log.extend(events);

            prop_assert!(open_asks.len() <= 1, "two next asks: {:?}", open_asks);
            let back = replayed(&log);
            prop_assert_eq!(&back, &state);
            prop_assert_eq!(wants_but_conductor(&back), wants_but_conductor(&state));
            // A finished phase waits for the next message, not for work.
            prop_assert!(
                state.status() == Some(PatchStatus::Finished) || !wants_but_conductor(&state).is_empty()
            );
        }
    }
}

/// Where the test patch's worktree goes.
fn worktree_spec() -> WorkdirSpec {
    WorkdirSpec::Worktree {
        repo: PathBuf::from("/repo"),
        path: PathBuf::from("/worktrees/rate-limit"),
    }
}
