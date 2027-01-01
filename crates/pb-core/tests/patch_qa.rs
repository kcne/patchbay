//! Edge cases for the Patch decider as decide / evolve / wants (#140, qa).

use std::fmt::Debug;
use std::path::PathBuf;

use jiff::Timestamp;
use pb_core::{
    AskId, AskKind, Autonomy, Branch, Brief, CustomOutcome, Decider, Driver, Outcome, Patch,
    PatchCommand, PatchError, PatchEvent, PatchId, PatchState, PatchStatus, PatchWant, PhaseNumber,
    RunKey, RunNumber, StepId, StepKind, TerminalId, ValidWorkflow, Why, WorkdirSpec, Workflow,
    WorkflowId,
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

fn at(second: i64) -> Timestamp {
    ok(Timestamp::from_second(1_800_000_000 + second))
}

fn custom(name: &str) -> Outcome {
    Outcome::Custom(ok(CustomOutcome::new(name)))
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

fn exited(key: RunKey, t: u128, outcome: Outcome, a: u128) -> PatchCommand {
    PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key,
        terminal: terminal(t),
        outcome: Some(outcome),
        handoff: None,
        restore_point: None,
        ask: ask(a),
        now: at(3),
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

fn fold(log: &[PatchEvent]) -> PatchState {
    log.iter().fold(Patch::initial(), Patch::evolve)
}

/// Runs `key` once in terminal `t`, ending with `outcome`.
fn run_once(key: RunKey, t: u128, outcome: Outcome, a: u128) -> [PatchCommand; 2] {
    [started(key.clone(), t), exited(key, t, outcome, a)]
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

fn asks(events: &[PatchEvent]) -> Vec<(AskKind, Option<Why>)> {
    events
        .iter()
        .filter_map(|event| match event {
            PatchEvent::AskOpened { kind, why, .. } => Some((*kind, why.clone())),
            _ => None,
        })
        .collect()
}

/// An agent step looping on itself on fail, with no cap of its own; on
/// success it goes to `done`, which has no edges out.
const SELF_LOOP: &str = r#"
name = "self-loop"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "impl"
to = "done"

[[edge]]
from = "impl"
to = "impl"
on = "fail"
"#;

#[test]
fn default_cap_allows_three_runs_then_opens_next_ask() {
    let mut commands = vec![open(SELF_LOOP), workdir_ready()];
    for n in 1..=3 {
        commands.extend(run_once(key("impl", n), 1, Outcome::Fail, u128::from(n)));
    }

    let (state, log) = drive(&commands);

    assert_eq!(
        spawned_keys(&log),
        [key("impl", 1), key("impl", 2), key("impl", 3)]
    );
    assert_eq!(asks(&log), [(AskKind::Next, Some(Why::Cap))]);
    assert_eq!(
        wants_but_conductor(&state),
        [PatchWant::Ask { ask: ask(3) }]
    );
    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn workflow_max_runs_caps_a_step_without_its_own() {
    let text = format!("max_runs = 2\n{SELF_LOOP}");
    let mut commands = vec![open(&text), workdir_ready()];
    for n in 1..=2 {
        commands.extend(run_once(key("impl", n), 1, Outcome::Fail, u128::from(n)));
    }

    let (_, log) = drive(&commands);

    assert_eq!(spawned_keys(&log), [key("impl", 1), key("impl", 2)]);
    assert_eq!(asks(&log), [(AskKind::Next, Some(Why::Cap))]);
}

#[test]
fn cap_of_one_on_a_self_loop_opens_next_ask_after_the_first_run() {
    let text = SELF_LOOP.replace(
        "harness = \"claude-code\"\n",
        "harness = \"claude-code\"\nmax_runs = 1\n",
    );
    let mut commands = vec![open(&text), workdir_ready()];
    commands.extend(run_once(key("impl", 1), 1, Outcome::Fail, 1));

    let (_, log) = drive(&commands);

    assert_eq!(spawned_keys(&log), [key("impl", 1)]);
    assert_eq!(asks(&log), [(AskKind::Next, Some(Why::Cap))]);
}

#[test]
fn fail_at_the_last_step_opens_next_ask_ended() {
    let mut commands = vec![open(SELF_LOOP), workdir_ready()];
    commands.extend(run_once(key("impl", 1), 1, Outcome::Success, 1));
    commands.extend(run_once(key("done", 1), 2, Outcome::Fail, 2));

    let (state, log) = drive(&commands);

    assert_eq!(spawned_keys(&log), [key("impl", 1), key("done", 1)]);
    assert_eq!(
        asks(&log),
        [(AskKind::Next, Some(Why::Ended(Outcome::Fail)))]
    );
    assert_eq!(
        wants_but_conductor(&state),
        [PatchWant::Ask { ask: ask(2) }]
    );
}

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

#[test]
fn route_outcome_without_edge_opens_next_ask_ended() {
    let mut commands = vec![open(ROUTE), workdir_ready()];
    commands.extend(run_once(key("triage", 1), 1, custom("large"), 1));

    let (state, log) = drive(&commands);

    assert_eq!(
        asks(&log),
        [(AskKind::Next, Some(Why::Ended(custom("large"))))]
    );
    assert_eq!(
        wants_but_conductor(&state),
        [PatchWant::Ask { ask: ask(1) }]
    );
}

#[test]
fn route_step_cant_end_with_success() {
    let (state, _) = drive(&[open(ROUTE), workdir_ready(), started(key("triage", 1), 1)]);

    let result = Patch::decide(&state, &exited(key("triage", 1), 1, Outcome::Success, 1));

    assert_eq!(
        result,
        Err(PatchError::OutcomeNotForKind {
            kind: StepKind::Route,
            outcome: Outcome::Success,
        })
    );
}

#[test]
fn next_run_may_reuse_the_terminal_of_a_done_run() {
    let text = r#"
name = "two"
start = "a"

[[step]]
id = "a"
kind = "shell"
command = "true"

[[step]]
id = "b"
kind = "shell"
command = "true"

[[edge]]
from = "a"
to = "b"
"#;
    let mut commands = vec![open(text), workdir_ready()];
    commands.extend(run_once(key("a", 1), 7, Outcome::Success, 1));
    commands.push(started(key("b", 1), 7));

    let (state, _) = drive(&commands);

    assert_eq!(
        wants_but_conductor(&state),
        [PatchWant::Run {
            key: key("b", 1),
            continuation: None,
            message: None,
        }]
    );
}

#[test]
fn run_key_with_an_empty_path_is_unknown() {
    let (state, _) = drive(&[open(SELF_LOOP), workdir_ready()]);
    let empty = RunKey {
        phase: PhaseNumber::FIRST,
        path: vec![],
    };

    assert_eq!(
        Patch::decide(&state, &started(empty.clone(), 1)),
        Err(PatchError::UnknownRun(empty.clone()))
    );
    assert_eq!(
        Patch::decide(&state, &exited(empty.clone(), 1, Outcome::Success, 1)),
        Err(PatchError::UnknownRun(empty))
    );
}

#[test]
fn exit_reported_again_after_the_next_ask_is_rejected() {
    let mut commands = vec![open(SELF_LOOP), workdir_ready()];
    commands.extend(run_once(key("impl", 1), 1, Outcome::Success, 1));
    commands.extend(run_once(key("done", 1), 1, Outcome::Fail, 2));
    let (state, _) = drive(&commands);

    // Its own terminal again is a repeat and changes nothing; any other is an error.
    let again = Patch::decide(&state, &exited(key("done", 1), 1, Outcome::Success, 3));
    let other = Patch::decide(&state, &exited(key("done", 1), 9, Outcome::Success, 3));

    assert_eq!(again, Ok(vec![]));
    assert_eq!(other, Err(PatchError::RunAlreadyDone(key("done", 1))));
    assert_eq!(
        wants_but_conductor(&state),
        [PatchWant::Ask { ask: ask(2) }]
    );
}

#[test]
fn seq_counts_every_spawn_across_loops() {
    let mut commands = vec![open(SELF_LOOP), workdir_ready()];
    for n in 1..=3 {
        commands.extend(run_once(key("impl", n), 1, Outcome::Fail, u128::from(n)));
    }

    let (_, log) = drive(&commands);

    let seqs: Vec<u32> = log
        .iter()
        .filter_map(|event| match event {
            PatchEvent::RunSpawned { seq, .. } => Some(*seq),
            _ => None,
        })
        .collect();
    assert_eq!(seqs, [1, 2, 3]);
}

/// plan → takes (fan-out). The fan-out isn't the start step, but a patch
/// can't enter it yet, so the workflow can't be carried to its end.
const PLAN_THEN_FANOUT: &str = r#"
name = "plan-then-fanout"
start = "plan"

[[step]]
id = "plan"
kind = "agent"
harness = "claude-code"

[[step]]
id = "takes"
kind = "fanout"
mode = "takes"
lanes = [
  { harness = "claude-code", model = "opus" },
  { harness = "codex", model = "gpt-5.3" },
]
on_lane_fail = "continue"
join = { pick = "judge", judge = { harness = "claude-code", model = "opus" }, criteria = "Smallest diff" }

[[edge]]
from = "plan"
to = "takes"
"#;

#[test]
fn open_rejects_workflow_with_a_later_fanout_step() {
    // Rejected at Open, before a workdir is made or a run spends anything,
    // rather than when plan's run ends into a step it can't enter.
    let result = Patch::decide(&Patch::initial(), &open(PLAN_THEN_FANOUT));

    assert_eq!(result, Err(PatchError::UnsupportedStep(StepKind::Fanout)));
}

// Replay over generated workflows: the log folded from scratch equals the
// state built command by command, at every point, and so do their wants.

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

proptest! {
    #[test]
    fn replay_equals_live_state_at_every_point(
        text in generated_workflow(),
        picks in prop::collection::vec(any::<u8>(), 1..40),
    ) {
        let valid = workflow(&text);
        let mut state = Patch::initial();
        let mut log = Vec::new();
        let mut command = open(&text);
        let mut live = std::collections::BTreeSet::new();
        let mut spawned = 0usize;
        for (i, pick) in picks.iter().enumerate() {
            let events = ok(Patch::decide(&state, &command));
            for event in &events {
                state = Patch::evolve(state, event);
            }
            log.extend(events.clone());
            spawned += spawned_keys(&events).len();

            let replayed = fold(&log);
            prop_assert_eq!(&replayed, &state);
            prop_assert_eq!(wants_but_conductor(&replayed), wants_but_conductor(&state));

            // Reporting the same thing again never adds events or breaks state.
            if let PatchCommand::TerminalStarted { .. } = &command {
                prop_assert_eq!(ok(Patch::decide(&state, &command)), vec![]);
            }

            // At most one ask, and only once nothing runs (one run at a time in a graph).
            let wants = wants_but_conductor(&state);
            let runs = wants.iter().filter(|w| matches!(w, PatchWant::Run { .. })).count();
            let open_asks = wants.iter().filter(|w| matches!(w, PatchWant::Ask { .. })).count();
            prop_assert!(runs + open_asks <= 1, "{:?}", wants);
            // Bounded: no step runs more than its cap (D22, D43).
            for key in spawned_keys(&log) {
                let segment = &key.path[0];
                prop_assert!(segment.n.get() <= valid.max_runs(&segment.step), "{}", key);
            }
            prop_assert_eq!(spawned, spawned_keys(&log).len());

            let id = u128::try_from(i).unwrap_or(0);
            let run = wants.iter().find_map(|want| match want {
                PatchWant::Run { key, .. } => Some(key.clone()),
                _ => None,
            });
            command = match (wants.first(), run) {
                (Some(PatchWant::Workdir), _) => workdir_ready(),
                (_, Some(key)) if live.contains(&key) => {
                    let kind = match valid.workflow().step(&key.path[0].step) {
                        Some(step) => step.kind(),
                        None => panic!("no step for {key}"),
                    };
                    exited(key, 1, outcome_for(kind, *pick), id)
                }
                (_, Some(key)) => {
                    live.insert(key.clone());
                    started(key, 1)
                }
                _ => break,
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
