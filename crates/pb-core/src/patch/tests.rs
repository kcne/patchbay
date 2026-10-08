//! Acceptance tests for the Patch decider as decide / evolve / wants (#140):
//! opening a patch, spawning and routing runs, and `next` asks.

use std::path::PathBuf;

use jiff::Timestamp;
use proptest::prelude::*;
use uuid::Uuid;

use super::*;
use crate::decider::testing::given;
use crate::{CustomOutcome, Workflow, WorkflowId};

const AGENT: &str = r#"
name = "agent"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
"#;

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

/// plan → impl → tc → done, with a way back to impl on fail. impl may run
/// twice. Edges by `EdgeId`: 0 plan→impl, 1 impl→tc, 2 tc→done, 3 tc→impl on fail.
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

const FANOUT: &str = r#"
name = "fanout"
start = "takes"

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

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "takes"
to = "done"
"#;

fn workflow(text: &str) -> ValidWorkflow {
    let id = WorkflowId::new("test").unwrap();
    Workflow::from_toml(id, text).unwrap().validate().unwrap()
}

fn step(id: &str) -> StepId {
    StepId::new(id).unwrap()
}

fn run(n: u32) -> RunNumber {
    RunNumber::new(n).unwrap()
}

fn key(id: &str, n: u32) -> RunKey {
    RunKey::graph(SweepNumber::FIRST, step(id), run(n))
}

fn patch_id() -> PatchId {
    PatchId::from_uuid(Uuid::from_u128(1))
}

fn ask_id() -> AskId {
    AskId::from_uuid(Uuid::from_u128(2))
}

fn terminal_id() -> TerminalId {
    TerminalId::from_uuid(Uuid::from_u128(3))
}

fn other_terminal_id() -> TerminalId {
    TerminalId::from_uuid(Uuid::from_u128(4))
}

fn at(second: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + second).unwrap()
}

fn branch() -> Branch {
    Branch::new("pb/rate-limit")
}

fn path() -> PathBuf {
    PathBuf::from("/worktrees/rate-limit")
}

fn base() -> CommitSha {
    CommitSha::new("0123456789abcdef0123456789abcdef01234567")
}

fn restore_point() -> CommitSha {
    CommitSha::new("89abcdef0123456789abcdef0123456789abcdef")
}

fn small() -> Outcome {
    Outcome::Custom(CustomOutcome::new("small").unwrap())
}

// Commands, each at its own second.

fn open(text: &str) -> PatchCommand {
    PatchCommand::Open {
        patch: patch_id(),
        workflow: workflow(text),
        brief: Brief::new("Rate-limit the API"),
        workdir: WorkdirSpec::Worktree,
        branch: branch(),
        autonomy: Autonomy::Manual,
        now: at(0),
    }
}

fn workdir_ready() -> PatchCommand {
    PatchCommand::WorkdirReady {
        path: path(),
        branch: branch(),
        base: Some(base()),
        now: at(1),
    }
}

fn terminal_started(id: &str, n: u32, terminal: TerminalId) -> PatchCommand {
    PatchCommand::TerminalStarted {
        key: key(id, n),
        terminal,
        restore_point: Some(restore_point()),
        now: at(2),
    }
}

fn terminal_exited(id: &str, n: u32, outcome: Outcome) -> PatchCommand {
    PatchCommand::TerminalExited {
        key: key(id, n),
        terminal: terminal_id(),
        outcome,
        restore_point: Some(restore_point()),
        ask: ask_id(),
        now: at(3),
    }
}

// Events, at the second of the command that decides them.

fn opened(text: &str) -> Vec<PatchEvent> {
    let workflow = workflow(text);
    vec![
        PatchEvent::PatchOpened {
            patch: patch_id(),
            brief: Brief::new("Rate-limit the API"),
            workdir: WorkdirSpec::Worktree,
            branch: branch(),
            autonomy: Autonomy::Manual,
            at: at(0),
        },
        PatchEvent::SweepStarted {
            sweep: SweepNumber::FIRST,
            driver: Driver::Graph,
            workflow_fingerprint: workflow.workflow().fingerprint(),
            workflow: Box::new(workflow),
            origin: Origin::Brief,
            at: at(0),
        },
    ]
}

fn workdir_was_ready() -> PatchEvent {
    PatchEvent::WorkdirReady {
        path: path(),
        branch: branch(),
        base: Some(base()),
        at: at(1),
    }
}

fn spawned(id: &str, n: u32, seq: u32, second: i64) -> PatchEvent {
    PatchEvent::RunSpawned {
        key: key(id, n),
        parent: None,
        by: SpawnedBy::Graph,
        seq,
        at: at(second),
    }
}

fn live(id: &str, n: u32) -> PatchEvent {
    PatchEvent::TerminalStarted {
        key: key(id, n),
        terminal: terminal_id(),
        restore_point: Some(restore_point()),
        at: at(2),
    }
}

fn done(id: &str, n: u32, outcome: Outcome) -> PatchEvent {
    PatchEvent::RunDone {
        key: key(id, n),
        outcome: Some(outcome),
        restore_point: Some(restore_point()),
        at: at(3),
    }
}

fn taken(id: &str, n: u32, edge: u32, outcome: Outcome) -> PatchEvent {
    PatchEvent::EdgeTaken {
        from: key(id, n),
        edge: EdgeId::new(edge),
        outcome,
        at: at(3),
    }
}

fn next_ask(id: &str, n: u32, why: Why, text: &str) -> PatchEvent {
    PatchEvent::AskOpened {
        ask: ask_id(),
        kind: AskKind::Next,
        key: Some(key(id, n)),
        why: Some(why),
        options: vec![],
        suggested: None,
        text: text.to_string(),
        at: at(3),
    }
}

fn run_want(id: &str, n: u32) -> PatchWant {
    PatchWant::Run {
        key: key(id, n),
        resume: None,
        prompt: None,
    }
}

/// Opened, with its workdir ready, before the start step's run is spawned.
fn with_workdir(text: &str) -> Vec<PatchEvent> {
    let mut history = opened(text);
    history.push(workdir_was_ready());
    history
}

/// The start step's run 1 is live.
fn start_live(text: &str, start: &str) -> Vec<PatchEvent> {
    let mut history = with_workdir(text);
    history.extend([spawned(start, 1, 1, 1), live(start, 1)]);
    history
}

/// FEATURE with run 2 of tc live: impl has had both of its runs.
fn tc_2_live() -> Vec<PatchEvent> {
    let mut history = start_live(FEATURE, "plan");
    history.extend([
        done("plan", 1, Outcome::Success),
        taken("plan", 1, 0, Outcome::Success),
        spawned("impl", 1, 2, 3),
        live("impl", 1),
        done("impl", 1, Outcome::Success),
        taken("impl", 1, 1, Outcome::Success),
        spawned("tc", 1, 3, 3),
        live("tc", 1),
        done("tc", 1, Outcome::Fail),
        taken("tc", 1, 3, Outcome::Fail),
        spawned("impl", 2, 4, 3),
        live("impl", 2),
        done("impl", 2, Outcome::Success),
        taken("impl", 2, 1, Outcome::Success),
        spawned("tc", 2, 5, 3),
        live("tc", 2),
    ]);
    history
}

fn fold(events: &[PatchEvent]) -> PatchState {
    events.iter().fold(Patch::initial(), Patch::evolve)
}

#[test]
fn open_wants_a_workdir() {
    let when = given::<Patch>([]).when(open(AGENT));

    when.then(opened(AGENT)).then_wants([PatchWant::Workdir]);
}

#[test]
fn workdir_ready_spawns_start_step() {
    let when = given::<Patch>(opened(FEATURE)).when(workdir_ready());

    when.then([workdir_was_ready(), spawned("plan", 1, 1, 1)]);
}

#[test]
fn pending_run_wants_a_terminal() {
    let mut pending = with_workdir(AGENT);
    pending.push(spawned("impl", 1, 1, 1));

    given::<Patch>(pending).then_wants([run_want("impl", 1)]);
    given::<Patch>(start_live(AGENT, "impl")).then_wants([run_want("impl", 1)]);
}

#[test]
fn terminal_started_makes_the_run_live() {
    let mut pending = with_workdir(AGENT);
    pending.push(spawned("impl", 1, 1, 1));

    let when = given::<Patch>(pending).when(terminal_started("impl", 1, terminal_id()));

    when.then([live("impl", 1)]);
}

#[test]
fn run_done_takes_edge_and_spawns_next_run() {
    let when = given::<Patch>(start_live(FEATURE, "plan")).when(terminal_exited(
        "plan",
        1,
        Outcome::Success,
    ));

    when.then([
        done("plan", 1, Outcome::Success),
        taken("plan", 1, 0, Outcome::Success),
        spawned("impl", 1, 2, 3),
    ])
    .then_wants([run_want("impl", 1)]);
}

#[test]
fn route_outcome_takes_its_edge() {
    let when =
        given::<Patch>(start_live(ROUTE, "triage")).when(terminal_exited("triage", 1, small()));

    when.then([
        done("triage", 1, small()),
        taken("triage", 1, 0, small()),
        spawned("small", 1, 2, 3),
    ]);
}

#[test]
fn loop_spawns_the_next_run_of_the_step() {
    let mut history = start_live(FEATURE, "plan");
    history.extend([
        done("plan", 1, Outcome::Success),
        taken("plan", 1, 0, Outcome::Success),
        spawned("impl", 1, 2, 3),
        live("impl", 1),
        done("impl", 1, Outcome::Success),
        taken("impl", 1, 1, Outcome::Success),
        spawned("tc", 1, 3, 3),
        live("tc", 1),
    ]);

    let when = given::<Patch>(history).when(terminal_exited("tc", 1, Outcome::Fail));

    when.then([
        done("tc", 1, Outcome::Fail),
        taken("tc", 1, 3, Outcome::Fail),
        spawned("impl", 2, 4, 3),
    ]);
}

#[test]
fn outcome_without_edge_opens_next_ask() {
    let when =
        given::<Patch>(start_live(FEATURE, "plan")).when(terminal_exited("plan", 1, Outcome::Fail));

    let then = when.then([
        done("plan", 1, Outcome::Fail),
        next_ask(
            "plan",
            1,
            Why::Ended(Outcome::Fail),
            "run `s1/plan#1` ended with `fail`, and no edge leaves `plan` on it",
        ),
    ]);

    then.then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn success_at_a_step_without_edges_opens_next_ask() {
    let when = given::<Patch>(start_live(AGENT, "impl")).when(terminal_exited(
        "impl",
        1,
        Outcome::Success,
    ));

    when.then([
        done("impl", 1, Outcome::Success),
        next_ask(
            "impl",
            1,
            Why::Ended(Outcome::Success),
            "run `s1/impl#1` ended with `success`, and no edge leaves `impl` on it",
        ),
    ])
    .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn open_next_ask_makes_the_patch_need_you() {
    let mut history = start_live(AGENT, "impl");
    history.extend([
        done("impl", 1, Outcome::Success),
        next_ask("impl", 1, Why::Ended(Outcome::Success), "ended"),
    ]);

    let status = fold(&history).status();

    assert_eq!(status, Some(PatchStatus::NeedsYou));
}

#[test]
fn entering_step_at_max_runs_opens_next_ask_cap() {
    let when = given::<Patch>(tc_2_live()).when(terminal_exited("tc", 2, Outcome::Fail));

    // No run of `impl` is spawned: the cap stops it and the patch asks.
    when.then([
        done("tc", 2, Outcome::Fail),
        taken("tc", 2, 3, Outcome::Fail),
        next_ask("tc", 2, Why::Cap, "`impl` has had all 2 of its runs"),
    ])
    .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn cap_records_edge_then_opens_next_ask() {
    let when = given::<Patch>(tc_2_live()).when(terminal_exited("tc", 2, Outcome::Fail));

    when.then([
        done("tc", 2, Outcome::Fail),
        taken("tc", 2, 3, Outcome::Fail),
        next_ask("tc", 2, Why::Cap, "`impl` has had all 2 of its runs"),
    ]);
}

#[test]
fn same_terminal_started_twice_is_harmless() {
    let when =
        given::<Patch>(start_live(AGENT, "impl")).when(terminal_started("impl", 1, terminal_id()));

    when.then([]);
}

#[test]
fn other_terminal_for_live_run_is_rejected() {
    let when = given::<Patch>(start_live(AGENT, "impl")).when(terminal_started(
        "impl",
        1,
        other_terminal_id(),
    ));

    when.then_err(PatchError::RunAlreadyLive(key("impl", 1)));
}

#[test]
fn open_twice_is_rejected() {
    let when = given::<Patch>(opened(AGENT)).when(open(AGENT));

    when.then_err(PatchError::AlreadyOpened);
}

#[test]
fn open_with_fanout_start_step_is_unsupported() {
    // Rejected at Open, so no workdir is made for a patch that can't run.
    let when = given::<Patch>([]).when(open(FANOUT));

    when.then_err(PatchError::UnsupportedStep(StepKind::Fanout));
}

#[test]
fn commands_before_open_are_rejected() {
    given::<Patch>([])
        .when(workdir_ready())
        .then_err(PatchError::NotOpened);
    given::<Patch>([])
        .when(terminal_started("impl", 1, terminal_id()))
        .then_err(PatchError::NotOpened);
    given::<Patch>([])
        .when(terminal_exited("impl", 1, Outcome::Success))
        .then_err(PatchError::NotOpened);
}

#[test]
fn workdir_ready_twice_is_rejected() {
    let when = given::<Patch>(with_workdir(AGENT)).when(workdir_ready());

    when.then_err(PatchError::WorkdirAlreadyReady);
}

#[cfg(unix)]
#[test]
fn workdir_path_that_isnt_utf8_is_rejected() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let path = PathBuf::from(OsStr::from_bytes(b"/worktrees/\xff"));
    let when = given::<Patch>(opened(AGENT)).when(PatchCommand::WorkdirReady {
        path: path.clone(),
        branch: branch(),
        base: Some(base()),
        now: at(1),
    });

    when.then_err(PatchError::WorkdirPathNotUtf8(path));
}

#[test]
fn terminal_started_for_unknown_run_is_rejected() {
    let when =
        given::<Patch>(start_live(AGENT, "impl")).when(terminal_started("impl", 2, terminal_id()));

    when.then_err(PatchError::UnknownRun(key("impl", 2)));
}

#[test]
fn terminal_exited_for_unknown_run_is_rejected() {
    let when = given::<Patch>(start_live(AGENT, "impl")).when(terminal_exited(
        "impl",
        2,
        Outcome::Success,
    ));

    when.then_err(PatchError::UnknownRun(key("impl", 2)));
}

#[test]
fn terminal_exited_for_pending_run_is_rejected() {
    let mut pending = with_workdir(AGENT);
    pending.push(spawned("impl", 1, 1, 1));

    let when = given::<Patch>(pending).when(terminal_exited("impl", 1, Outcome::Success));

    when.then_err(PatchError::RunNotLive(key("impl", 1)));
}

#[test]
fn commands_for_a_done_run_are_rejected() {
    let mut history = start_live(FEATURE, "plan");
    history.extend([
        done("plan", 1, Outcome::Success),
        taken("plan", 1, 0, Outcome::Success),
        spawned("impl", 1, 2, 3),
    ]);

    given::<Patch>(history.clone())
        .when(terminal_exited("plan", 1, Outcome::Success))
        .then_err(PatchError::RunAlreadyDone(key("plan", 1)));
    given::<Patch>(history)
        .when(terminal_started("plan", 1, terminal_id()))
        .then_err(PatchError::RunAlreadyDone(key("plan", 1)));
}

#[test]
fn terminal_exited_from_another_terminal_is_rejected() {
    let when = given::<Patch>(start_live(AGENT, "impl")).when(PatchCommand::TerminalExited {
        key: key("impl", 1),
        terminal: other_terminal_id(),
        outcome: Outcome::Success,
        restore_point: None,
        ask: ask_id(),
        now: at(3),
    });

    when.then_err(PatchError::WrongTerminal(other_terminal_id()));
}

#[test]
fn outcome_the_step_kind_cant_end_with_is_rejected() {
    let when = given::<Patch>(start_live(AGENT, "impl")).when(terminal_exited("impl", 1, small()));

    when.then_err(PatchError::OutcomeNotForKind {
        kind: StepKind::Agent,
        outcome: small(),
    });
}

#[test]
fn status_is_none_before_open_and_running_while_a_run_is_under_way() {
    assert_eq!(fold(&[]).status(), None);
    assert_eq!(fold(&opened(AGENT)).status(), Some(PatchStatus::Running));
    assert_eq!(
        fold(&start_live(AGENT, "impl")).status(),
        Some(PatchStatus::Running)
    );
}

#[test]
fn replay_equals_live_state() {
    let commands = [
        open(FEATURE),
        workdir_ready(),
        terminal_started("plan", 1, terminal_id()),
        terminal_exited("plan", 1, Outcome::Success),
        terminal_started("impl", 1, terminal_id()),
        terminal_exited("impl", 1, Outcome::Success),
        terminal_started("tc", 1, terminal_id()),
        terminal_exited("tc", 1, Outcome::Fail),
        terminal_started("impl", 2, terminal_id()),
        terminal_exited("impl", 2, Outcome::Success),
        terminal_started("tc", 2, terminal_id()),
        terminal_exited("tc", 2, Outcome::Fail),
    ];
    let mut live = Patch::initial();
    let mut log = Vec::new();
    for command in &commands {
        let events = Patch::decide(&live, command).unwrap();
        for event in &events {
            live = Patch::evolve(live, event);
        }
        log.extend(events);
    }

    let replayed = fold(&log);

    assert_eq!(replayed, live);
    assert_eq!(Patch::wants(&replayed), Patch::wants(&live));
    assert_eq!(Patch::wants(&live), [PatchWant::Ask { ask: ask_id() }]);
}

// Property: an open patch always wants something (D43).

/// One generated step: kind (0 agent, 1 shell, 2 route), run cap, and its
/// edges' targets. Agent and shell steps use up to two targets, the second
/// on `fail`; route steps use both, on `small` and `large`.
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

fn generated_workflow() -> impl Strategy<Value = ValidWorkflow> {
    let step = (
        0u8..3,
        1u32..=3,
        any::<Option<usize>>(),
        any::<Option<usize>>(),
    );
    prop::collection::vec(step, 1..=5).prop_filter_map("an invalid workflow", |steps| {
        let id = WorkflowId::new("random").ok()?;
        Workflow::from_toml(id, &generated_toml(&steps))
            .ok()?
            .validate()
            .ok()
    })
}

/// An outcome the step's kind can end with, picked by `pick`; route steps
/// can also end on an outcome no edge routes on.
fn outcome_for(kind: StepKind, pick: u8) -> Outcome {
    let custom = |name: &str| Outcome::Custom(CustomOutcome::new(name).unwrap());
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
    fn wants_never_empty_while_open(
        workflow in generated_workflow(),
        picks in prop::collection::vec(any::<u8>(), 1..40),
    ) {
        let kind_of = |key: &RunKey| {
            let step = &key.path[0].step;
            workflow.workflow().step(step).unwrap().kind()
        };
        let mut state = Patch::initial();
        let mut command = PatchCommand::Open {
            patch: patch_id(),
            workflow: workflow.clone(),
            brief: Brief::new("brief"),
            workdir: WorkdirSpec::Worktree,
            branch: branch(),
            autonomy: Autonomy::Auto,
            now: at(0),
        };
        let mut live = std::collections::BTreeSet::new();
        for (i, pick) in picks.iter().enumerate() {
            let events = Patch::decide(&state, &command).unwrap();
            for event in &events {
                state = Patch::evolve(state, event);
            }
            let wants = Patch::wants(&state);
            prop_assert!(!wants.is_empty(), "no wants after {:?}", events);

            let id = u128::try_from(i).unwrap() + 100;
            let run = wants.iter().find_map(|want| match want {
                PatchWant::Run { key, .. } => Some(key.clone()),
                _ => None,
            });
            command = match (wants.first(), run) {
                (Some(PatchWant::Workdir), _) => workdir_ready(),
                (_, Some(key)) if live.contains(&key) => PatchCommand::TerminalExited {
                    outcome: outcome_for(kind_of(&key), *pick),
                    key,
                    terminal: terminal_id(),
                    restore_point: None,
                    ask: AskId::from_uuid(Uuid::from_u128(id)),
                    now: at(3),
                },
                (_, Some(key)) => {
                    live.insert(key.clone());
                    PatchCommand::TerminalStarted {
                        key,
                        terminal: terminal_id(),
                        restore_point: None,
                        now: at(2),
                    }
                }
                // Only asks are left: nothing answers them yet (#141).
                _ => break,
            };
        }
    }
}
