//! Edge cases for the v4 run lifecycle (#166, qa): interrupt, exit without
//! an outcome, and Continue, across runs, steps and the stored log.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::PathBuf;

use jiff::Timestamp;
use pb_core::{
    Action, AskId, AskKind, Autonomy, Branch, Brief, By, Continuation, CustomOutcome, Decider,
    Driver, HarnessId, Outcome, Patch, PatchCommand, PatchError, PatchEvent, PatchId, PatchState,
    PatchStatus, PatchWant, PhaseNumber, RunKey, RunNumber, SessionId, StepId, StepKind,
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

/// plan → impl, both agent steps.
const TWO: &str = r#"
name = "two"
start = "plan"

[[step]]
id = "plan"
kind = "agent"
harness = "claude-code"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"

[[edge]]
from = "plan"
to = "impl"
"#;

/// A route step that goes to `small` or `big`.
const ROUTE: &str = r#"
name = "route"
start = "triage"

[[step]]
id = "triage"
kind = "route"
harness = "claude-code"

[[step]]
id = "small"
kind = "shell"
command = "true"

[[step]]
id = "big"
kind = "shell"
command = "true"

[[edge]]
from = "triage"
to = "small"
on = "small"

[[edge]]
from = "triage"
to = "big"
on = "big"
"#;

const SHELL: &str = r#"
name = "shell"
start = "tc"

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"
"#;

fn workflow(text: &str) -> ValidWorkflow {
    let id = ok(WorkflowId::new("qa"));
    ok(ok(Workflow::from_toml(id, text)).validate())
}

fn key(id: &str, n: u32) -> RunKey {
    RunKey::graph(
        PhaseNumber::FIRST,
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

fn open(text: &str) -> PatchCommand {
    PatchCommand::Open {
        name: ok(pb_core::PatchName::new("rate-limit")),
        patch: PatchId::from_uuid(Uuid::from_u128(1)),
        driver: Driver::Workflow(Box::new(workflow(text))),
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

/// A person answers ask `a` with Continue.
fn continue_run(a: u128, text: Option<&str>) -> PatchCommand {
    PatchCommand::Answer {
        ask: ask(a),
        choice: None,
        text: text.map(str::to_string),
        action: Some(Action::Continue),
        review: None,
        next: ask(a),
        by: By::Person,
        via: Via::App,
        now: at(4),
    }
}

/// Decides and folds each command, like the daemon's loop; returns the state
/// and the whole log.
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

fn next_asks(events: &[PatchEvent]) -> Vec<(Option<RunKey>, Option<Why>)> {
    events
        .iter()
        .filter_map(|event| match event {
            PatchEvent::AskOpened {
                kind: AskKind::Next,
                run,
                why,
                ..
            } => Some((run.clone(), why.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn qa_a_later_run_that_exits_after_an_earlier_runs_ask_was_answered_gets_its_own() {
    // plan exits and is continued, which closes its ask, and finishes; then
    // impl exits.
    let (state, log) = drive(&[
        open(TWO),
        workdir_ready(),
        started(key("plan", 1), 1),
        bound(key("plan", 1), 1),
        exited(key("plan", 1), 1, None, 1),
        continue_run(1, Some("Go on")),
        started(key("plan", 1), 2),
        exited(key("plan", 1), 2, Some(Outcome::Success), 2),
        started(key("impl", 1), 3),
        bound(key("impl", 1), 2),
        exited(key("impl", 1), 3, None, 3),
    ]);

    assert_eq!(
        next_asks(&log),
        [
            (Some(key("plan", 1)), Some(Why::Exited)),
            (Some(key("impl", 1)), Some(Why::Exited)),
        ]
    );
    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
    assert_eq!(
        wants_but_conductor(&state),
        [PatchWant::Ask { ask: ask(3) }]
    );

    // impl#1 goes on as itself on its own session.
    let events = ok(Patch::decide(&state, &continue_run(3, None)));
    let state = events.iter().fold(state, Patch::evolve);
    assert_eq!(
        wants_but_conductor(&state),
        [PatchWant::Run {
            key: key("impl", 1),
            continuation: Some(Continuation::Session(session(2))),
            message: None,
        }]
    );
}

#[test]
fn qa_an_exited_route_step_continues_on_its_session_with_text() {
    let (state, log) = drive(&[
        open(ROUTE),
        workdir_ready(),
        started(key("triage", 1), 1),
        bound(key("triage", 1), 1),
        exited(key("triage", 1), 1, None, 1),
        continue_run(1, Some("Pick one")),
    ]);

    assert_eq!(
        next_asks(&log),
        [(Some(key("triage", 1)), Some(Why::Exited))]
    );
    assert_eq!(
        wants_but_conductor(&state),
        [PatchWant::Run {
            key: key("triage", 1),
            continuation: Some(Continuation::Session(session(1))),
            message: Some("Pick one".to_string()),
        }]
    );
}

#[test]
fn qa_an_exited_route_step_without_a_session_continues_afresh() {
    let (state, _) = drive(&[
        open(ROUTE),
        workdir_ready(),
        started(key("triage", 1), 1),
        exited(key("triage", 1), 1, None, 1),
    ]);

    // D37: with no session to resume, Continue starts the run afresh (#210).
    let events = ok(Patch::decide(&state, &continue_run(1, Some("Go on"))));
    assert!(
        matches!(events.last(), Some(PatchEvent::RunContinued { key: k, .. }) if *k == key("triage", 1)),
        "{events:?}"
    );
}

#[test]
fn qa_a_shell_step_exits_and_continues_again_and_again_as_one_run() {
    let mut commands = vec![open(SHELL), workdir_ready()];
    for t in 1..=4 {
        commands.extend([
            started(key("tc", 1), t),
            exited(key("tc", 1), t, None, t),
            continue_run(t, None),
        ]);
    }
    commands.extend([
        started(key("tc", 1), 5),
        exited(key("tc", 1), 5, Some(Outcome::Success), 5),
    ]);

    let (_, log) = drive(&commands);

    let spawns = log
        .iter()
        .filter(|event| matches!(event, PatchEvent::RunSpawned { .. }))
        .count();
    let exits = log
        .iter()
        .filter(|event| matches!(event, PatchEvent::RunExited { .. }))
        .count();
    assert_eq!((spawns, exits), (1, 4));
    // Each exit opened an ask, as Continue closed the one before.
    let exited_asks: Vec<_> = next_asks(&log)
        .into_iter()
        .filter(|(_, why)| *why == Some(Why::Exited))
        .collect();
    assert_eq!(
        exited_asks,
        vec![(Some(key("tc", 1)), Some(Why::Exited)); 4]
    );
}

#[test]
fn qa_interrupts_are_each_recorded_and_change_no_wants() {
    let (before, _) = drive(&[open(TWO), workdir_ready(), started(key("plan", 1), 1)]);
    let mut state = before.clone();
    for by in [By::Person, By::Person, By::Patchbay] {
        let command = PatchCommand::Interrupted {
            key: key("plan", 1),
            by,
            now: at(5),
        };
        let events = ok(Patch::decide(&state, &command));
        assert_eq!(
            events,
            [PatchEvent::Interrupted {
                key: key("plan", 1),
                by,
                at: at(5),
            }]
        );
        state = events.iter().fold(state, Patch::evolve);
    }

    assert_eq!(state, before);
    assert_eq!(state.status(), Some(PatchStatus::Running));
}

#[test]
fn qa_interrupt_on_a_continued_run_waiting_for_its_terminal_is_rejected() {
    let (state, _) = drive(&[
        open(TWO),
        workdir_ready(),
        started(key("plan", 1), 1),
        bound(key("plan", 1), 1),
        exited(key("plan", 1), 1, None, 1),
        continue_run(1, None),
    ]);

    let command = PatchCommand::Interrupted {
        key: key("plan", 1),
        by: By::Person,
        now: at(5),
    };
    assert_eq!(
        Patch::decide(&state, &command),
        Err(PatchError::RunNotLive(key("plan", 1)))
    );
}

#[test]
fn qa_continue_twice_is_rejected_the_second_time() {
    let (state, _) = drive(&[
        open(TWO),
        workdir_ready(),
        started(key("plan", 1), 1),
        bound(key("plan", 1), 1),
        exited(key("plan", 1), 1, None, 1),
        continue_run(1, Some("Go on")),
    ]);

    assert_eq!(
        Patch::decide(&state, &continue_run(1, Some("Again"))),
        Err(PatchError::AskNotOpen(ask(1)))
    );
}

// Over generated workflows with interrupts, exits without an outcome and
// Continues: the log read back from stored JSON folds to the live state,
// every exited ask is about the run that just exited, and every exit while
// a `next` ask is open opens none.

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
    let custom = |name: &str| Outcome::Custom(ok(CustomOutcome::new(name)));
    match (kind, pick % 3) {
        (StepKind::Route, 0) => custom("small"),
        (StepKind::Route, 1) => custom("large"),
        (StepKind::Route, _) => custom("other"),
        (_, 0) => Outcome::Fail,
        _ => Outcome::Success,
    }
}

proptest! {
    #[test]
    fn qa_stored_log_with_exits_and_continues_replays_to_the_live_state(
        text in generated_workflow(),
        picks in prop::collection::vec(any::<u8>(), 1..80),
    ) {
        let valid = workflow(&text);
        let kind_of = |key: &RunKey| match valid.workflow().step(&key.path[0].step) {
            Some(step) => step.kind(),
            None => panic!("no step for {key}"),
        };
        let mut state = Patch::initial();
        let mut log: Vec<PatchEvent> = Vec::new();
        let mut command = open(&text);
        let mut live: BTreeMap<RunKey, TerminalId> = BTreeMap::new();
        for (i, pick) in picks.iter().enumerate() {
            let next_open_before = state.status() == Some(PatchStatus::NeedsYou);
            let events = ok(Patch::decide(&state, &command));
            for event in &events {
                state = Patch::evolve(state, event);
            }

            if let PatchCommand::TerminalExited { key, outcome: None, .. } = &command {
                prop_assert_eq!(&events[0], &PatchEvent::RunExited {
                    exit: None,
                    key: key.clone(),
                    restore_point: None,
                    at: at(3),
                });
                let asks = next_asks(&events[1..]);
                if next_open_before {
                    prop_assert!(asks.is_empty(), "a second next ask: {:?}", events);
                } else {
                    prop_assert_eq!(asks, vec![(Some(key.clone()), Some(Why::Exited))]);
                }
            }
            for event in &events {
                if let PatchEvent::RunExited { key, .. } | PatchEvent::RunDone { key, .. } = event {
                    live.remove(key);
                }
            }
            log.extend(events);

            let stored: Vec<PatchEvent> = log
                .iter()
                .map(|event| ok(PatchEvent::from_json(event.to_json())))
                .collect();
            prop_assert_eq!(&stored, &log);
            let replayed = stored.iter().fold(Patch::initial(), Patch::evolve);
            prop_assert_eq!(&replayed, &state);
            prop_assert_eq!(wants_but_conductor(&replayed), wants_but_conductor(&state));
            // A finished phase waits for the next message, not for work.
            prop_assert!(
                state.status() == Some(PatchStatus::Finished) || !wants_but_conductor(&state).is_empty()
            );

            let id = u128::try_from(i).unwrap_or(0);
            let wants = wants_but_conductor(&state);
            let run = wants.iter().find_map(|want| match want {
                PatchWant::Run { key, .. } => Some(key.clone()),
                _ => None,
            });
            command = match (wants.first(), run) {
                (Some(PatchWant::Workdir), _) => workdir_ready(),
                (_, Some(key)) => match live.get(&key).copied() {
                    Some(_) if pick % 6 == 0 => PatchCommand::Interrupted {
                        key,
                        by: By::Person,
                        now: at(5),
                    },
                    Some(t) if pick % 6 == 1 => PatchCommand::TerminalExited {
                        reason: None,
                        exit: None,
                        key,
                        terminal: t,
                        outcome: None,
                        handoff: None,
                        restore_point: None,
                        ask: ask(id),
                        now: at(3),
                    },
                    Some(_) if pick % 6 == 2 && kind_of(&key) != StepKind::Shell => {
                        bound(key, u32::try_from(i).unwrap_or(0))
                    }
                    Some(t) => PatchCommand::TerminalExited {
                        reason: None,
                        exit: None,
                        outcome: Some(outcome_for(kind_of(&key), *pick)),
                        handoff: None,
                        key,
                        terminal: t,
                        restore_point: None,
                        ask: ask(id),
                        now: at(3),
                    },
                    None => {
                        let t = TerminalId::from_uuid(Uuid::from_u128(10_000 + id));
                        live.insert(key.clone(), t);
                        PatchCommand::TerminalStarted {
                            key,
                            terminal: t,
                            restore_point: None,
                            now: at(2),
                        }
                    }
                },
                // Only the `next` ask is left: Continue its run when it can;
                // a run that can't must say why, and is rerun.
                _ => {
                    // A finished phase has no ask to answer.
                    if state.status() == Some(PatchStatus::Finished) {
                        break;
                    }
                    let Some((Some(key), _)) = next_asks(&log).last().cloned() else { break };
                    let Some(PatchEvent::AskOpened { ask: open, .. }) = log
                        .iter()
                        .rev()
                        .find(|event| matches!(event, PatchEvent::AskOpened { .. }))
                    else {
                        break;
                    };
                    let shell = kind_of(&key) == StepKind::Shell;
                    let command = PatchCommand::Answer {
                        ask: *open,
                        choice: None,
                        text: (!shell).then(|| "Go on".to_string()),
                        action: Some(Action::Continue),
                        review: None,
                        next: *open,
                        by: By::Person,
                        via: Via::App,
                        now: at(4),
                    };
                    match Patch::decide(&state, &command) {
                        Ok(_) => command,
                        Err(error) => {
                            prop_assert_eq!(error, PatchError::NoSessionToContinue(key));
                            PatchCommand::Answer {
                                ask: *open,
                                choice: None,
                                text: None,
                                action: Some(Action::Rerun { from_start: false }),
                                review: None,
                                next: *open,
                                by: By::Person,
                                via: Via::App,
                                now: at(4),
                            }
                        }
                    }
                }
            };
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
