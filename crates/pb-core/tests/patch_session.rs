//! A patch driven by a session (#311): one agent conversation, each message
//! after a run is done a new run on the same harness session.

use std::fmt::Debug;
use std::path::PathBuf;

use jiff::Timestamp;
use pb_core::{
    Action, ActionTaken, AskId, Autonomy, Branch, Brief, By, Continuation, Decider, Driver,
    DriverKind, HarnessId, Outcome, Patch, PatchCommand, PatchError, PatchEvent, PatchId,
    PatchState, PatchWant, PhaseNumber, RunKey, RunNumber, SessionId, SessionOf, StepId,
    TerminalId, TerminalKind, ValidWorkflow, Via, WantKind, WorkdirSpec, Workflow, WorkflowId,
};
use uuid::Uuid;

fn ok<T, E: Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("unexpected error: {error:?}"),
    }
}

fn at(second: i64) -> Timestamp {
    ok(Timestamp::from_second(1_800_000_000 + second))
}

fn terminal(n: u128) -> TerminalId {
    TerminalId::from_uuid(Uuid::from_u128(1000 + n))
}

fn ask(n: u128) -> AskId {
    AskId::from_uuid(Uuid::from_u128(2000 + n))
}

fn session() -> SessionId {
    ok(SessionId::new("session-1"))
}

fn key_in(phase: PhaseNumber, step: &str, n: u32) -> RunKey {
    RunKey::graph(phase, ok(StepId::new(step)), ok(RunNumber::new(n)))
}

fn key(step: &str, n: u32) -> RunKey {
    key_in(PhaseNumber::FIRST, step, n)
}

fn claude() -> Driver {
    Driver::Session {
        harness: HarnessId::ClaudeCode,
        model: None,
        effort: None,
    }
}

fn open(driver: Driver) -> PatchCommand {
    PatchCommand::Open {
        name: ok(pb_core::PatchName::new("rate-limit")),
        patch: PatchId::from_uuid(Uuid::from_u128(1)),
        driver,
        brief: Brief::new("Rate-limit the API"),
        workdir: WorkdirSpec::Worktree {
            repo: PathBuf::from("/repo"),
            path: PathBuf::from("/worktrees/rate-limit"),
        },
        branch: Branch::new("pb/rate-limit"),
        autonomy: Autonomy::Manual,
        by: pb_core::By::Person,
        parent: None,
        now: at(0),
    }
}

fn workdir_ready() -> PatchCommand {
    PatchCommand::WorkdirReady {
        path: PathBuf::from("/worktrees/rate-limit"),
        branch: Branch::new("pb/rate-limit"),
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

fn session_started(key: RunKey) -> PatchCommand {
    PatchCommand::SessionStarted {
        key,
        session: session(),
        harness: HarnessId::ClaudeCode,
        version: "2.1.0".to_string(),
        cwd: PathBuf::from("/worktrees/rate-limit"),
        now: at(2),
    }
}

/// The agent's turn ends with no handoff file, in a terminal that can block it.
fn turn_ended(key: RunKey, t: u128) -> PatchCommand {
    PatchCommand::TurnEnded {
        key,
        terminal: terminal(t),
        handoff: None,
        can_block: true,
        restore_point: None,
        ask: ask(t),
        now: at(3),
    }
}

fn exited(key: RunKey, t: u128, outcome: Outcome) -> PatchCommand {
    PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key,
        terminal: terminal(t),
        outcome: Some(outcome),
        handoff: None,
        restore_point: None,
        ask: ask(t),
        now: at(3),
    }
}

fn proceed(text: Option<&str>, action: Action, by: By) -> PatchCommand {
    PatchCommand::Proceed {
        text: text.map(str::to_string),
        action,
        by,
        via: Via::App,
        now: at(6),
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

/// A session patch whose first run answered once and is done.
fn first_run_done() -> Vec<PatchCommand> {
    vec![
        open(claude()),
        workdir_ready(),
        started(key("session", 1), 1),
        session_started(key("session", 1)),
        turn_ended(key("session", 1), 1),
    ]
}

/// Run `n` of a session patch, answered and done.
fn run_answered(n: u32) -> [PatchCommand; 3] {
    let key = key("session", n);
    [
        started(key.clone(), u128::from(n)),
        session_started(key.clone()),
        turn_ended(key, u128::from(n)),
    ]
}

fn spawned_keys(events: &[PatchEvent]) -> Vec<RunKey> {
    events
        .iter()
        .filter_map(|event| match event {
            PatchEvent::RunSpawned { key, .. } => Some(key.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_patch_opened_on_a_session_runs_its_brief() {
    let (state, log) = drive(&[open(claude()), workdir_ready()]);

    assert!(matches!(
        log.as_slice(),
        [
            PatchEvent::PatchOpened { .. },
            PatchEvent::PhaseStarted {
                driver: Driver::Session { .. },
                ..
            },
            PatchEvent::WorkdirReady { .. },
            PatchEvent::RunSpawned { .. },
        ]
    ));
    assert_eq!(spawned_keys(&log), [key("session", 1)]);
    assert!(Patch::wants(&state).contains(&PatchWant::Run {
        key: key("session", 1),
        continuation: None,
        message: None,
    }));
}

#[test]
fn a_message_on_a_finished_session_resumes_the_same_session() {
    let (state, _) = drive(&first_run_done());

    let events = ok(Patch::decide(
        &state,
        &proceed(Some("Now the docs"), Action::Continue, By::Person),
    ));

    assert_eq!(spawned_keys(&events), [key("session", 2)]);
    let state = events.iter().fold(state, Patch::evolve);
    assert!(Patch::wants(&state).contains(&PatchWant::Run {
        key: key("session", 2),
        continuation: Some(Continuation::Resume(session())),
        message: Some("Now the docs".to_string()),
    }));
}

#[test]
fn a_session_run_needs_no_handoff_file() {
    let mut commands = first_run_done();
    let last = ok(commands.pop().ok_or("no turn"));
    let (state, _) = drive(&commands);

    let events = ok(Patch::decide(&state, &last));

    assert!(
        events.iter().any(|event| matches!(
            event,
            PatchEvent::RunDone {
                outcome: Some(Outcome::Success),
                ..
            }
        )),
        "{events:?}"
    );
    assert!(!events.iter().any(|event| matches!(
        event,
        PatchEvent::StopBlocked { .. } | PatchEvent::AskOpened { .. }
    )));
}

#[test]
fn only_automatic_continues_spend_a_session_cap() {
    // The cap is 3 automatic Continues; the first run and the person's
    // message in between don't spend it, so a fourth automatic one is refused
    // and the person's still goes.
    let mut commands = first_run_done();
    commands.push(proceed(Some("Mine"), Action::Continue, By::Person));
    commands.extend(run_answered(2));
    for n in 3..=5 {
        commands.push(proceed(None, Action::Continue, By::Patchbay));
        commands.extend(run_answered(n));
    }
    let (state, _) = drive(&commands);

    let automatic = Patch::decide(&state, &proceed(None, Action::Continue, By::Patchbay));
    let person = Patch::decide(&state, &proceed(Some("Mine"), Action::Continue, By::Person));

    assert!(
        matches!(automatic, Err(PatchError::CapNeedsPerson(_))),
        "{automatic:?}"
    );
    assert_eq!(spawned_keys(&ok(person)), [key("session", 6)]);
}

#[test]
fn a_session_phase_started_before_its_workdir_spends_no_cap_on_its_first_run() {
    // The workdir fails, the person follows up into a session, and only then
    // is the workdir made: its first run is the graph's, not a Continue.
    let (state, _) = drive(&[
        open(claude()),
        PatchCommand::EffectFailed {
            want: WantKind::Workdir,
            error: "disk full".to_string(),
            ask: ask(9),
            now: at(1),
        },
    ]);
    let follow_up = Action::FollowUp { driver: claude() };
    let answer = PatchCommand::Answer {
        ask: ask(9),
        choice: None,
        text: None,
        action: Some(follow_up),
        review: None,
        next: ask(10),
        by: By::Person,
        via: Via::App,
        now: at(1),
    };
    let events = ok(Patch::decide(&state, &answer));
    let mut state = events.iter().fold(state, Patch::evolve);
    let Some(second) = events.iter().find_map(|event| match event {
        PatchEvent::PhaseStarted { phase, .. } => Some(*phase),
        _ => None,
    }) else {
        panic!("no phase started: {events:?}");
    };
    let run = |n| {
        let key = key_in(second, "session", n);
        [
            started(key.clone(), u128::from(n)),
            session_started(key.clone()),
            turn_ended(key, u128::from(n)),
        ]
    };
    let mut commands = vec![workdir_ready()];
    commands.extend(run(1));
    for n in 2..=4 {
        commands.push(proceed(None, Action::Continue, By::Patchbay));
        commands.extend(run(n));
    }
    for command in &commands {
        let events = ok(Patch::decide(&state, command));
        state = events.iter().fold(state, Patch::evolve);
    }

    let automatic = Patch::decide(&state, &proceed(None, Action::Continue, By::Patchbay));

    assert!(
        matches!(automatic, Err(PatchError::CapNeedsPerson(_))),
        "{automatic:?}"
    );
}

#[test]
fn a_continue_edge_resumes_the_session_instead_of_forking() {
    let id = ok(WorkflowId::new("loop"));
    let workflow: ValidWorkflow = ok(ok(Workflow::from_toml(
        id,
        r#"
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

[[step]]
id = "done"
kind = "shell"
command = "true"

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
session = "continue"
"#,
    ))
    .validate());
    let (state, _) = drive(&[
        open(Driver::Workflow(Box::new(workflow))),
        workdir_ready(),
        started(key("impl", 1), 1),
        session_started(key("impl", 1)),
        exited(key("impl", 1), 1, Outcome::Success),
        started(key("tc", 1), 2),
    ]);

    let events = ok(Patch::decide(
        &state,
        &exited(key("tc", 1), 2, Outcome::Fail),
    ));

    let state = events.iter().fold(state, Patch::evolve);
    assert_eq!(spawned_keys(&events), [key("impl", 2)]);
    assert!(Patch::wants(&state).contains(&PatchWant::Run {
        key: key("impl", 2),
        continuation: Some(Continuation::Resume(session())),
        message: None,
    }));
}

#[test]
fn follow_up_with_a_prompt_starts_a_fresh_session_phase() {
    let (state, _) = drive(&first_run_done());
    let follow_up = Action::FollowUp { driver: claude() };

    let events = ok(Patch::decide(
        &state,
        &proceed(Some("Fix the docs"), follow_up, By::Person),
    ));

    let started: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            PatchEvent::PhaseStarted {
                phase,
                driver: Driver::Session { .. },
                input,
                ..
            } => Some((*phase, input.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 1, "{events:?}");
    let (second, input) = started[0].clone();
    assert_eq!(second.get(), 2);
    assert_eq!(input.as_deref(), Some("Fix the docs"));
    assert_eq!(spawned_keys(&events), [key_in(second, "session", 1)]);
    let state = events.iter().fold(state, Patch::evolve);
    assert!(Patch::wants(&state).contains(&PatchWant::Run {
        key: key_in(second, "session", 1),
        continuation: None,
        message: Some("Fix the docs".to_string()),
    }));
}

/// A workflow of one agent step whose file stem is `session`.
fn workflow_named_session() -> ValidWorkflow {
    let id = ok(WorkflowId::new("session"));
    ok(ok(Workflow::from_toml(
        id,
        "name = \"session\"\nstart = \"agent\"\n\n[[step]]\nid = \"agent\"\nkind = \"agent\"\nharness = \"claude-code\"\n",
    ))
    .validate())
}

fn answered_action(events: &[PatchEvent]) -> Option<ActionTaken> {
    events.iter().find_map(|event| match event {
        PatchEvent::Answered { action, .. } => action.clone(),
        _ => None,
    })
}

#[test]
fn a_session_follow_up_is_recorded_by_its_driver_kind() {
    let (state, _) = drive(&first_run_done());

    let events = ok(Patch::decide(
        &state,
        &proceed(None, Action::FollowUp { driver: claude() }, By::Person),
    ));

    assert_eq!(
        answered_action(&events),
        Some(ActionTaken::FollowUp {
            driver: DriverKind::Session
        })
    );
}

#[test]
fn a_workflow_named_session_does_not_share_a_session_phases_cap() {
    let workflow = workflow_named_session();
    let (state, _) = drive(&[
        open(Driver::Workflow(Box::new(workflow))),
        workdir_ready(),
        started(key("agent", 1), 1),
        session_started(key("agent", 1)),
        exited(key("agent", 1), 1, Outcome::Success),
    ]);

    let automatic = Patch::decide(
        &state,
        &proceed(None, Action::FollowUp { driver: claude() }, By::Patchbay),
    );

    assert!(automatic.is_ok(), "{automatic:?}");
}

#[test]
fn an_automatic_follow_up_into_a_second_session_phase_needs_a_person() {
    let (state, _) = drive(&first_run_done());
    let events = ok(Patch::decide(
        &state,
        &proceed(None, Action::FollowUp { driver: claude() }, By::Person),
    ));
    let second = spawned_keys(&events)[0].clone();
    let mut state = events.iter().fold(state, Patch::evolve);
    for command in [
        started(second.clone(), 2),
        session_started(second.clone()),
        turn_ended(second, 2),
    ] {
        let events = ok(Patch::decide(&state, &command));
        state = events.iter().fold(state, Patch::evolve);
    }

    let automatic = Patch::decide(
        &state,
        &proceed(None, Action::FollowUp { driver: claude() }, By::Patchbay),
    );

    assert_eq!(
        automatic,
        Err(PatchError::PhaseCapNeedsPerson(DriverKind::Session))
    );
}

#[test]
fn a_sessions_graph_is_its_one_session_step() {
    let graph = claude().graph();

    let steps: Vec<_> = graph
        .workflow()
        .steps
        .iter()
        .map(|step| step.id().clone())
        .collect();

    assert_eq!(steps, [ok(StepId::new("session"))]);
}

// The Conductor (#441, D53): one harness session that owns the patch.

fn conductor_session() -> SessionId {
    ok(SessionId::new("conductor-1"))
}

fn conductor_terminal() -> TerminalId {
    terminal(90)
}

fn open_conductor() -> PatchCommand {
    PatchCommand::OpenTerminal {
        terminal: conductor_terminal(),
        kind: TerminalKind::Conductor,
        session: Some(conductor_session()),
        now: at(1),
    }
}

fn conductor_want(terminal: Option<TerminalId>, session: Option<SessionId>) -> PatchWant {
    PatchWant::Conductor { terminal, session }
}

fn wants_a_conductor(state: &PatchState) -> bool {
    Patch::wants(state)
        .iter()
        .any(|want| matches!(want, PatchWant::Conductor { .. }))
}

#[test]
fn an_open_patch_wants_its_conductor_once_the_workdir_is_ready() {
    let (before, _) = drive(&[open(claude())]);
    let (ready, _) = drive(&[open(claude()), workdir_ready()]);
    let (opened, _) = drive(&[open(claude()), workdir_ready(), open_conductor()]);

    assert!(!wants_a_conductor(&before));
    assert!(Patch::wants(&ready).contains(&conductor_want(None, None)));
    assert!(Patch::wants(&opened).contains(&conductor_want(
        Some(conductor_terminal()),
        Some(conductor_session())
    )));
    let once = Patch::wants(&opened)
        .iter()
        .filter(|want| matches!(want, PatchWant::Conductor { .. }))
        .count();
    assert_eq!(once, 1);
}

#[test]
fn a_paused_or_closed_patch_wants_no_conductor() {
    let base = [open(claude()), workdir_ready(), open_conductor()];
    let pause = PatchCommand::Pause {
        by: By::Person,
        now: at(4),
    };
    let resume = PatchCommand::Resume {
        by: By::Person,
        now: at(5),
    };
    let close = PatchCommand::Close {
        resolution: pb_core::Resolution::Dropped,
        cleanup: pb_core::Cleanup::Keep,
        by: By::Person,
        reason: pb_core::CloseReason::Asked,
        now: at(6),
    };

    let (paused, _) = drive(&[&base[..], std::slice::from_ref(&pause)].concat());
    let (resumed, _) = drive(&[&base[..], &[pause.clone(), resume]].concat());
    let (closed, _) = drive(&[&base[..], &[close]].concat());

    assert!(!wants_a_conductor(&paused));
    assert!(wants_a_conductor(&resumed));
    assert!(!wants_a_conductor(&closed));
}

#[test]
fn a_second_open_conductor_is_refused() {
    let (state, _) = drive(&[open(claude()), workdir_ready(), open_conductor()]);
    let second = PatchCommand::OpenTerminal {
        terminal: terminal(91),
        kind: TerminalKind::Conductor,
        session: Some(ok(SessionId::new("conductor-2"))),
        now: at(2),
    };

    let refused = Patch::decide(&state, &second);

    assert_eq!(refused, Err(PatchError::ConductorOpen));
}

#[test]
fn a_session_bound_to_the_conductor_moves_its_session() {
    let (state, _) = drive(&[open(claude()), workdir_ready(), open_conductor()]);
    let moved = ok(SessionId::new("conductor-cleared"));
    let bind = |session: &SessionId| PatchCommand::ConductorSessionStarted {
        terminal: conductor_terminal(),
        session: session.clone(),
        harness: HarnessId::ClaudeCode,
        version: "2.1.0".to_string(),
        cwd: PathBuf::from("/worktrees/rate-limit"),
        now: at(3),
    };

    let events = ok(Patch::decide(&state, &bind(&moved)));
    let again = ok(Patch::decide(&state, &bind(&conductor_session())));

    assert!(matches!(
        events.as_slice(),
        [PatchEvent::SessionBound {
            of: SessionOf::Conductor(terminal),
            session,
            ..
        }] if *terminal == conductor_terminal() && *session == moved
    ));
    assert!(again.is_empty(), "the same session changes nothing");
    let state = events.iter().fold(state, Patch::evolve);
    assert!(Patch::wants(&state).contains(&conductor_want(
        Some(conductor_terminal()),
        Some(moved.clone())
    )));
    let other = PatchCommand::ConductorSessionStarted {
        terminal: terminal(77),
        session: moved,
        harness: HarnessId::ClaudeCode,
        version: "2.1.0".to_string(),
        cwd: PathBuf::from("/worktrees/rate-limit"),
        now: at(3),
    };
    assert!(Patch::decide(&state, &other).is_err());
}

#[test]
fn a_session_runs_terminal_is_the_conductors() {
    let (state, _) = drive(&[
        open(claude()),
        workdir_ready(),
        open_conductor(),
        started(key("session", 1), 90),
        turn_ended(key("session", 1), 90),
    ]);
    let events = ok(Patch::decide(
        &state,
        &proceed(Some("Now the docs"), Action::Continue, By::Person),
    ));
    let state = events.iter().fold(state, Patch::evolve);

    let next = ok(Patch::decide(&state, &started(key("session", 2), 90)));
    let elsewhere = Patch::decide(&state, &started(key("session", 2), 77));

    assert_eq!(
        elsewhere,
        Err(PatchError::NotConductorTerminal(terminal(77)))
    );
    assert!(matches!(
        next.as_slice(),
        [PatchEvent::TerminalStarted { terminal, .. }] if *terminal == conductor_terminal()
    ));
    // The run is done; the Conductor's terminal stays wanted.
    assert!(Patch::wants(&state).contains(&conductor_want(
        Some(conductor_terminal()),
        Some(conductor_session())
    )));
}

/// A run can exit while the Conductor goes on, as after an API error (#450).
#[test]
fn a_session_run_that_exited_starts_again_in_the_same_conductor() {
    let run = key("session", 1);
    let (state, _) = drive(&[
        open(claude()),
        workdir_ready(),
        open_conductor(),
        started(run.clone(), 90),
        PatchCommand::TerminalExited {
            reason: None,
            exit: None,
            key: run.clone(),
            terminal: conductor_terminal(),
            outcome: None,
            handoff: None,
            restore_point: None,
            ask: ask(9),
            now: at(3),
        },
    ]);
    let goes_on = PatchCommand::Answer {
        ask: ask(9),
        choice: None,
        text: None,
        action: Some(Action::Continue),
        review: None,
        next: ask(10),
        by: By::Person,
        via: Via::App,
        now: at(4),
    };
    let state = ok(Patch::decide(&state, &goes_on))
        .iter()
        .fold(state, Patch::evolve);

    let again = ok(Patch::decide(&state, &started(run.clone(), 90)));
    let state = again.iter().fold(state, Patch::evolve);
    let ended = ok(Patch::decide(&state, &turn_ended(run, 90)));

    assert!(
        matches!(again.as_slice(), [PatchEvent::TerminalStarted { terminal, .. }] if *terminal == conductor_terminal()),
        "{again:?}"
    );
    assert!(
        ended
            .iter()
            .any(|event| matches!(event, PatchEvent::RunDone { .. })),
        "{ended:?}"
    );
}

#[test]
fn qa_an_exit_told_twice_doesnt_end_the_session_runs_next_turn() {
    let run = key("session", 1);
    let exited = |n, second| PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key: run.clone(),
        terminal: conductor_terminal(),
        outcome: None,
        handoff: None,
        restore_point: None,
        ask: ask(n),
        now: at(second),
    };
    let (state, _) = drive(&[
        open(claude()),
        workdir_ready(),
        open_conductor(),
        started(run.clone(), 90),
        exited(9, 3),
        PatchCommand::Answer {
            ask: ask(9),
            choice: None,
            text: None,
            action: Some(Action::Continue),
            review: None,
            next: ask(10),
            by: By::Person,
            via: Via::App,
            now: at(4),
        },
    ]);

    // Late, of the turn before: the run waits for its next one.
    let late = Patch::decide(&state, &exited(11, 5)).unwrap_or_default();
    let state = late.iter().fold(state, Patch::evolve);
    let begun = ok(Patch::decide(&state, &started(run.clone(), 90)));
    let state = begun.iter().fold(state, Patch::evolve);
    // The daemon says it started twice.
    let twice = ok(Patch::decide(&state, &started(run.clone(), 90)));

    assert_eq!(late, []);
    assert!(
        matches!(begun.as_slice(), [PatchEvent::TerminalStarted { .. }]),
        "{begun:?}"
    );
    assert_eq!(twice, []);
}

#[test]
fn a_follow_up_into_a_session_runs_on_the_conductors_session() {
    let (state, _) = drive(&[
        open(claude()),
        workdir_ready(),
        open_conductor(),
        started(key("session", 1), 90),
        turn_ended(key("session", 1), 90),
    ]);
    let follow_up = Action::FollowUp { driver: claude() };

    let events = ok(Patch::decide(
        &state,
        &proceed(Some("Fix the docs"), follow_up, By::Person),
    ));

    let phase = events.iter().find_map(|event| match event {
        PatchEvent::PhaseStarted { phase, .. } => Some(*phase),
        _ => None,
    });
    let second = key_in(ok(phase.ok_or("no phase")), "session", 1);
    let state = events.iter().fold(state, Patch::evolve);
    assert!(Patch::wants(&state).contains(&PatchWant::Run {
        key: second,
        continuation: Some(Continuation::Resume(conductor_session())),
        message: Some("Fix the docs".to_string()),
    }));
}

// Patch titles and the Conductor's own actions (#442, D53).

fn rename(title: &str, by: By, second: i64) -> PatchCommand {
    PatchCommand::Rename {
        title: title.to_string(),
        by,
        now: at(second),
    }
}

fn title_of(state: &PatchState) -> Option<String> {
    state.summary().and_then(|summary| summary.title)
}

#[test]
fn a_rename_records_patch_titled() {
    let (state, _) = drive(&[open(claude()), workdir_ready()]);

    let events = ok(Patch::decide(
        &state,
        &rename("  Rate limit the API  ", By::Conductor, 7),
    ));

    assert!(
        matches!(
            events.as_slice(),
            [PatchEvent::PatchTitled { title, by: By::Conductor, at: when }]
                if title.as_str() == "Rate limit the API" && *when == at(7)
        ),
        "{events:?}"
    );
    let renamed = events.iter().fold(state.clone(), Patch::evolve);
    assert_eq!(title_of(&state), None);
    assert_eq!(title_of(&renamed).as_deref(), Some("Rate limit the API"));
}

#[test]
fn a_conductor_title_never_overwrites_a_persons() {
    let (state, _) = drive(&[
        open(claude()),
        workdir_ready(),
        rename("The person's words", By::Person, 7),
    ]);

    for by in [By::Conductor, By::Patchbay] {
        let refused = Patch::decide(&state, &rename("The Conductor's words", by, 8));

        assert_eq!(refused, Err(PatchError::TitledByPerson));
    }
}

#[test]
fn a_person_may_rename_over_the_conductors_title() {
    let (state, _) = drive(&[
        open(claude()),
        workdir_ready(),
        rename("First words", By::Conductor, 7),
        rename("Second words", By::Conductor, 8),
        rename("The person's words", By::Person, 9),
        rename("The person's newer words", By::Person, 10),
    ]);

    assert_eq!(
        title_of(&state).as_deref(),
        Some("The person's newer words")
    );
}

#[test]
fn a_title_must_be_one_line_of_at_most_80_characters() {
    let (state, _) = drive(&[open(claude()), workdir_ready()]);
    let long = "č".repeat(81);

    for title in ["", "   ", "two\nlines", "a\ttab", "a\u{2028}break", &long] {
        let refused = Patch::decide(&state, &rename(title, By::Person, 7));

        assert_eq!(refused, Err(PatchError::InvalidTitle), "{title:?}");
    }
    for title in [
        "x".to_string(),
        "č".repeat(80),
        "trailing line\n".to_string(),
    ] {
        let events = ok(Patch::decide(&state, &rename(&title, By::Person, 7)));

        assert_eq!(events.len(), 1, "{title:?}");
    }
}

#[test]
fn a_closed_patch_takes_no_rename() {
    let (state, _) = drive(&[
        open(claude()),
        workdir_ready(),
        PatchCommand::Close {
            resolution: pb_core::Resolution::Done,
            cleanup: pb_core::Cleanup::Keep,
            by: By::Person,
            reason: pb_core::CloseReason::Asked,
            now: at(5),
        },
    ]);

    let refused = Patch::decide(&state, &rename("Too late", By::Person, 7));

    assert_eq!(refused, Err(PatchError::PatchClosed));
}

#[test]
fn the_conductor_never_answers_its_own_session_runs_ask() {
    let run = key("session", 1);
    let (live, _) = drive(&[
        open(claude()),
        workdir_ready(),
        open_conductor(),
        started(run.clone(), 90),
    ]);
    let permission = PatchCommand::PermissionRequested {
        key: run.clone(),
        terminal: conductor_terminal(),
        text: "Bash: cargo publish".to_string(),
        ask: ask(7),
        now: at(3),
    };
    let exited = PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key: run.clone(),
        terminal: conductor_terminal(),
        outcome: None,
        handoff: None,
        restore_point: None,
        ask: ask(9),
        now: at(3),
    };
    let answer = |asked, choice: Option<&str>, action| PatchCommand::Answer {
        ask: asked,
        choice: choice.map(str::to_string),
        text: None,
        action,
        review: None,
        next: ask(10),
        by: By::Conductor,
        via: Via::Mcp,
        now: at(4),
    };

    let cases = [
        (permission, answer(ask(7), Some("allow"), None)),
        (exited, answer(ask(9), None, Some(Action::Continue))),
    ];

    for (asked, answered) in cases {
        let events = ok(Patch::decide(&live, &asked));
        let state = events.iter().fold(live.clone(), Patch::evolve);

        let refused = Patch::decide(&state, &answered);

        assert_eq!(refused, Err(PatchError::OwnRunsAsk(run.clone())));
    }
}
