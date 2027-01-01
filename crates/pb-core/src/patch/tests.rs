//! Acceptance tests for the Patch decider as decide / evolve / wants (#140):
//! opening a patch, spawning and routing runs, and `next` asks; the v4 run
//! lifecycle (#166); answering the `next` ask (#167); the handoff gate (#49).

use std::path::PathBuf;

use jiff::Timestamp;
use proptest::prelude::*;
use uuid::Uuid;

use super::*;
use crate::decider::testing::{StandingWants, given};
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

const SHELL: &str = r#"
name = "shell"
start = "tc"

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"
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

/// The Conductor is wanted for an open patch's whole life (D53).
impl StandingWants for Patch {
    fn standing(want: &PatchWant) -> bool {
        matches!(want, PatchWant::Conductor { .. })
    }
}

/// What the patch wants besides its Conductor, which every open patch wants
/// once its workdir is ready (D53) and `patch_session` tests.
fn wants_but_conductor(state: &crate::PatchState) -> Vec<crate::PatchWant> {
    let mut wants = Patch::wants(state);
    wants.retain(|want| !matches!(want, crate::PatchWant::Conductor { .. }));
    wants
}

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
    RunKey::graph(PhaseNumber::FIRST, step(id), run(n))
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

fn third_terminal_id() -> TerminalId {
    TerminalId::from_uuid(Uuid::from_u128(5))
}

fn session(n: u32) -> SessionId {
    SessionId::new(format!("session-{n}")).unwrap()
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
        name: crate::PatchName::new("rate-limit").unwrap(),
        patch: patch_id(),
        driver: Driver::Workflow(Box::new(workflow(text))),
        brief: Brief::new("Rate-limit the API"),
        workdir: WorkdirSpec::Worktree {
            repo: PathBuf::from("/repo"),
            path: PathBuf::from("/worktrees/rate-limit"),
        },
        branch: branch(),
        autonomy: Autonomy::Manual,
        by: crate::By::Person,
        parent: None,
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
        reason: None,
        exit: None,
        key: key(id, n),
        terminal: terminal_id(),
        outcome: Some(outcome),
        handoff: None,
        restore_point: Some(restore_point()),
        ask: ask_id(),
        now: at(3),
    }
}

fn exited_without_outcome(id: &str, n: u32, terminal: TerminalId) -> PatchCommand {
    PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key: key(id, n),
        terminal,
        outcome: None,
        handoff: None,
        restore_point: Some(restore_point()),
        ask: ask_id(),
        now: at(5),
    }
}

fn session_started(id: &str, n: u32, session: SessionId) -> PatchCommand {
    PatchCommand::SessionStarted {
        key: key(id, n),
        session,
        harness: HarnessId::ClaudeCode,
        version: "2.1.0".to_string(),
        cwd: path(),
        now: at(2),
    }
}

// Events, at the second of the command that decides them.

fn opened(text: &str) -> Vec<PatchEvent> {
    let workflow = workflow(text);
    vec![
        PatchEvent::PatchOpened {
            name: crate::PatchName::new("rate-limit").unwrap(),
            patch: patch_id(),
            brief: Brief::new("Rate-limit the API"),
            workdir: WorkdirSpec::Worktree {
                repo: PathBuf::from("/repo"),
                path: PathBuf::from("/worktrees/rate-limit"),
            },
            branch: branch(),
            autonomy: Autonomy::Manual,
            by: crate::By::Person,
            parent: None,
            at: at(0),
        },
        PatchEvent::PhaseStarted {
            phase: PhaseNumber::FIRST,
            driver: Driver::Workflow(Box::new(workflow)),
            origin: Origin::Brief,
            input: None,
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
        note: None,
        session: None,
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
        handoff: None,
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

/// A `next` ask about run `id#n`.
fn ask_about(id: &str, n: u32, why: Why, text: &str, second: i64) -> PatchEvent {
    PatchEvent::AskOpened {
        ask: ask_id(),
        kind: AskKind::Next,
        run: Some(key(id, n)),
        why: Some(why),
        text: text.to_string(),
        choices: vec![],
        at: at(second),
    }
}

/// The `next` ask a command at second 3 opens about run `id#n`.
fn next_ask(id: &str, n: u32, why: Why, text: &str) -> PatchEvent {
    ask_about(id, n, why, text, 3)
}

fn live_in(id: &str, n: u32, terminal: TerminalId) -> PatchEvent {
    PatchEvent::TerminalStarted {
        key: key(id, n),
        terminal,
        restore_point: Some(restore_point()),
        at: at(2),
    }
}

fn session_bound(id: &str, n: u32, session: SessionId) -> PatchEvent {
    PatchEvent::SessionBound {
        of: SessionOf::Run(key(id, n)),
        session,
        harness: HarnessId::ClaudeCode,
        version: "2.1.0".to_string(),
        cwd: path(),
        at: at(2),
    }
}

fn resume_want(id: &str, n: u32, session: Option<SessionId>, message: Option<&str>) -> PatchWant {
    PatchWant::Run {
        key: key(id, n),
        continuation: session.map(Continuation::Session),
        message: message.map(str::to_string),
    }
}

fn run_want(id: &str, n: u32) -> PatchWant {
    PatchWant::Run {
        key: key(id, n),
        continuation: None,
        message: None,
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
            "run `p1/plan#1` ended with `fail`",
        ),
    ]);

    then.then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn success_at_a_step_without_edges_finishes_the_phase() {
    let when = given::<Patch>(start_live(AGENT, "impl")).when(terminal_exited(
        "impl",
        1,
        Outcome::Success,
    ));

    when.then([done("impl", 1, Outcome::Success)])
        .then_wants([]);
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
        next_ask("impl", 2, Why::Cap, "`impl` has had all 2 of its runs"),
    ])
    .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn cap_records_edge_then_opens_next_ask() {
    let when = given::<Patch>(tc_2_live()).when(terminal_exited("tc", 2, Outcome::Fail));

    when.then([
        done("tc", 2, Outcome::Fail),
        taken("tc", 2, 3, Outcome::Fail),
        next_ask("impl", 2, Why::Cap, "`impl` has had all 2 of its runs"),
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

/// plan is done in terminal 1 and impl runs in terminal 2.
fn plan_done_and_impl_spawned() -> Vec<PatchEvent> {
    let mut history = start_live(FEATURE, "plan");
    history.extend([
        done("plan", 1, Outcome::Success),
        taken("plan", 1, 0, Outcome::Success),
        spawned("impl", 1, 2, 3),
    ]);
    history
}

#[test]
fn commands_for_a_done_run_are_rejected() {
    let history = plan_done_and_impl_spawned();

    given::<Patch>(history.clone())
        .when(PatchCommand::TerminalExited {
            reason: None,
            exit: None,
            key: key("plan", 1),
            terminal: other_terminal_id(),
            outcome: Some(Outcome::Success),
            handoff: None,
            restore_point: None,
            ask: ask_id(),
            now: at(3),
        })
        .then_err(PatchError::RunAlreadyDone(key("plan", 1)));
    given::<Patch>(history)
        .when(terminal_started("plan", 1, other_terminal_id()))
        .then_err(PatchError::RunAlreadyDone(key("plan", 1)));
}

#[test]
fn a_repeat_from_a_done_runs_own_terminal_changes_nothing() {
    let history = plan_done_and_impl_spawned();

    // The terminal it was done in is one it left; the daemon may resend after a crash (D11).
    given::<Patch>(history.clone())
        .when(terminal_exited("plan", 1, Outcome::Success))
        .then([]);
    given::<Patch>(history)
        .when(terminal_started("plan", 1, terminal_id()))
        .then([]);
}

#[test]
fn terminal_exited_from_another_terminal_is_rejected() {
    let when = given::<Patch>(start_live(AGENT, "impl")).when(PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key: key("impl", 1),
        terminal: other_terminal_id(),
        outcome: Some(Outcome::Success),
        handoff: None,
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
    assert_eq!(wants_but_conductor(&replayed), wants_but_conductor(&live));
    assert_eq!(
        wants_but_conductor(&live),
        [PatchWant::Ask { ask: ask_id() }]
    );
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

/// A turn that ended in `terminal`, with a filled handoff file or none, and
/// a harness that can refuse the stop or not, picked by `pick`.
fn gated_stop(key: RunKey, terminal: TerminalId, pick: u8, ask: AskId) -> PatchCommand {
    let handoff = pick.is_multiple_of(2).then(|| HandoffCheck {
        path: path().join(format!("{key}.md")),
        sha: handoff_sha(),
        text: "## What I did\nThe work.\n".to_string(),
    });
    PatchCommand::TurnEnded {
        key,
        terminal,
        handoff,
        can_block: !pick.is_multiple_of(3),
        restore_point: None,
        ask,
        now: at(4),
    }
}

proptest! {
    #[test]
    fn wants_never_empty_for_an_open_patch(
        workflow in generated_workflow(),
        picks in prop::collection::vec(any::<u8>(), 1..60),
    ) {
        let kind_of = |key: &RunKey| {
            let step = &key.path[0].step;
            workflow.workflow().step(step).unwrap().kind()
        };
        let mut state = Patch::initial();
        let mut command = PatchCommand::Open {
            name: crate::PatchName::new("rate-limit").unwrap(),
            patch: patch_id(),
            driver: Driver::Workflow(Box::new(workflow.clone())),
            brief: Brief::new("brief"),
            workdir: WorkdirSpec::Worktree {
                repo: PathBuf::from("/repo"),
                path: PathBuf::from("/worktrees/rate-limit"),
            },
            branch: branch(),
            autonomy: Autonomy::Auto,
            by: crate::By::Person,
            parent: None,
            now: at(0),
        };
        // Each run's live terminal.
        let mut live: BTreeMap<RunKey, TerminalId> = BTreeMap::new();
        for (i, pick) in picks.iter().enumerate() {
            let events = Patch::decide(&state, &command).unwrap();
            for event in &events {
                state = Patch::evolve(state, event);
                if let PatchEvent::RunExited { key, .. } | PatchEvent::RunDone { key, .. } = event {
                    live.remove(key);
                }
            }
            let wants = wants_but_conductor(&state);
            let closed = state.status() == Some(PatchStatus::Closed);
            let paused = state.status() == Some(PatchStatus::Paused);
            let finished = state.status() == Some(PatchStatus::Finished);
            prop_assert!(
                closed || paused || finished || !wants.is_empty(),
                "no wants after {:?}",
                events
            );
            prop_assert!(!finished || wants.is_empty(), "a finished patch wants {:?}", wants);
            // Checked on every want: a paused patch wants no Conductor either.
            let all_wants = Patch::wants(&state);
            prop_assert!(
                !paused || all_wants.iter().all(|want| matches!(want, PatchWant::Ask { .. })),
                "a paused patch wants {:?}",
                all_wants
            );

            let id = u128::try_from(i).unwrap() + 100;
            let ask = AskId::from_uuid(Uuid::from_u128(id));
            // A closed patch waits for Reopen, or for its workdir's removal.
            if closed {
                command = match wants.first() {
                    Some(PatchWant::Cleanup) => PatchCommand::WorkdirRemoved { now: at(8) },
                    _ if state.workdir_removed => break,
                    _ => PatchCommand::Reopen { by: By::Person, ask, now: at(7) },
                };
                continue;
            }
            // A paused patch: the harness of a run it was starting may fail,
            // else a person resumes it.
            if paused {
                let starting = state.unpaused_wants().into_iter().any(|want| {
                    matches!(want, PatchWant::Run { key, .. } if !live.contains_key(&key))
                });
                command = if starting && pick % 3 == 0 {
                    PatchCommand::EffectFailed {
                        want: WantKind::Run,
                        error: "spawn failed".to_string(),
                        ask,
                        now: at(9),
                    }
                } else {
                    PatchCommand::Resume { by: By::Person, now: at(9) }
                };
                continue;
            }
            if pick % 11 == 10 {
                command = PatchCommand::Pause { by: By::Person, now: at(9) };
                continue;
            }
            let run = wants.iter().find_map(|want| match want {
                PatchWant::Run { key, .. } => Some(key.clone()),
                _ => None,
            });
            command = match (wants.first(), run) {
                (Some(PatchWant::Workdir), _) => workdir_ready(),
                (_, Some(key)) => match live.get(&key) {
                    Some(_) if pick % 7 == 0 => PatchCommand::Interrupted {
                        key,
                        by: By::Person,
                        now: at(4),
                    },
                    // Exits without an outcome come often, so Continue does too.
                    Some(terminal) if pick % 7 == 1 => PatchCommand::TerminalExited {
                        reason: None,
                        exit: None,
                        outcome: None,
                        handoff: None,
                        key,
                        terminal: *terminal,
                        restore_point: None,
                        ask,
                        now: at(5),
                    },
                    Some(_) if pick % 5 == 2 && kind_of(&key) == StepKind::Agent => {
                        PatchCommand::SessionStarted {
                            key,
                            session: session(u32::try_from(i).unwrap()),
                            harness: HarnessId::ClaudeCode,
                            version: "2.1.0".to_string(),
                            cwd: path(),
                            now: at(2),
                        }
                    }
                    // The gate: a stop with or without a file, blocked or not.
                    Some(terminal)
                        if pick % 7 == 3
                            && matches!(kind_of(&key), StepKind::Agent | StepKind::Route) =>
                    {
                        gated_stop(key, *terminal, *pick, ask)
                    }
                    Some(_) if pick % 7 == 4 && kind_of(&key) == StepKind::Agent => {
                        PatchCommand::Report {
                            key,
                            outcome: if pick % 2 == 0 { Outcome::Success } else { Outcome::Fail },
                            now: at(3),
                        }
                    }
                    Some(terminal) => PatchCommand::TerminalExited {
                        reason: None,
                        exit: None,
                        outcome: Some(outcome_for(kind_of(&key), *pick)),
                        handoff: None,
                        key,
                        terminal: *terminal,
                        restore_point: None,
                        ask,
                        now: at(3),
                    },
                    None => {
                        let terminal = TerminalId::from_uuid(Uuid::from_u128(id + 10_000));
                        live.insert(key.clone(), terminal);
                        PatchCommand::TerminalStarted {
                            key,
                            terminal,
                            restore_point: None,
                            now: at(2),
                        }
                    }
                },
                // Only asks are left: a person continues the `next` ask's
                // run, or reruns it when it can't be continued.
                _ if finished => {
                    // A finished phase takes the next message with no ask.
                    let start = &workflow.workflow().start;
                    let start_is_shell = workflow.workflow().step(start).unwrap().kind() == StepKind::Shell;
                    let (text, action) = match pick % 3 {
                        0 => (Some("Next".to_string()), Action::FollowUp { driver: Driver::Workflow(Box::new(workflow.clone())) }),
                        1 => (None, Action::Close { resolution: Resolution::Done, cleanup: Cleanup::Keep }),
                        _ => (Some("Go on".to_string()), Action::Continue),
                    };
                    let shell_run = state.last_run.as_ref().is_some_and(|key| kind_of(key) == StepKind::Shell);
                    let text = match action {
                        Action::FollowUp { .. } if start_is_shell => None,
                        Action::Continue if shell_run => None,
                        _ => text,
                    };
                    let proceed = PatchCommand::Proceed { text, action, by: By::Person, via: Via::App, now: at(6) };
                    // A run that never bound a session can't be continued: close instead.
                    if Patch::decide(&state, &proceed).is_ok() {
                        proceed
                    } else {
                        PatchCommand::Proceed {
                            text: None,
                            action: Action::Close { resolution: Resolution::Done, cleanup: Cleanup::Keep },
                            by: By::Person,
                            via: Via::App,
                            now: at(6),
                        }
                    }
                }
                _ => {
                    let Some(open) = state.asks.first() else { break };
                    let shell = open.run.as_ref().is_some_and(|key| kind_of(key) == StepKind::Shell);
                    let answer = |action| PatchCommand::Answer {
                        ask: open.ask,
                        choice: None,
                        text: (!shell).then(|| "Go on".to_string()),
                        action: Some(action),
                        review: None,
                        next: open.ask,
                        by: By::Person,
                        via: Via::App,
                        now: at(6),
                    };
                    let start = &workflow.workflow().start;
                    let start_is_shell = workflow.workflow().step(start).unwrap().kind() == StepKind::Shell;
                    let continued = answer(Action::Continue);
                    match pick % 6 {
                        // Another phase of the same workflow; a shell start step takes no text.
                        4 => PatchCommand::Answer {
                            ask: open.ask,
                            choice: None,
                            text: (!start_is_shell).then(|| "Next".to_string()),
                            action: Some(Action::FollowUp { driver: Driver::Workflow(Box::new(workflow.clone())) }),
                            review: None,
                            next: open.ask,
                            by: By::Person,
                            via: Via::App,
                            now: at(6),
                        },
                        5 => answer(Action::Close {
                            resolution: Resolution::Done,
                            cleanup: if pick % 4 == 1 { Cleanup::Delete } else { Cleanup::Keep },
                        }),
                        _ if Patch::decide(&state, &continued).is_ok() => continued,
                        _ => answer(Action::Rerun { from_start: false }),
                    }
                }
            };
        }
    }
}

// The v4 run lifecycle (#166): pending → live ⇄ exited → done.

fn interrupt(id: &str, n: u32, by: By) -> PatchCommand {
    PatchCommand::Interrupted {
        key: key(id, n),
        by,
        now: at(4),
    }
}

fn interrupted(id: &str, n: u32, by: By) -> PatchEvent {
    PatchEvent::Interrupted {
        key: key(id, n),
        by,
        at: at(4),
    }
}

fn run_exited(id: &str, n: u32) -> PatchEvent {
    PatchEvent::RunExited {
        exit: None,
        key: key(id, n),
        restore_point: Some(restore_point()),
        at: at(5),
    }
}

fn continued(id: &str, n: u32, text: Option<&str>) -> PatchEvent {
    PatchEvent::RunContinued {
        key: key(id, n),
        text: text.map(str::to_string),
        by: By::Person,
        at: at(6),
    }
}

/// The `next` ask after run `id#n` exited.
fn exited_ask(id: &str, n: u32) -> PatchEvent {
    let text = format!("run `{}` exited before it was done", key(id, n));
    ask_about(id, n, Why::Exited, &text, 5)
}

/// AGENT's impl run 1 was live in `terminal_id()`, with `bound` as its
/// session, and its terminal exited without an outcome.
fn impl_exited(bound: Option<SessionId>) -> Vec<PatchEvent> {
    let mut history = start_live(AGENT, "impl");
    history.extend(bound.map(|bound| session_bound("impl", 1, bound)));
    history.extend([run_exited("impl", 1), exited_ask("impl", 1)]);
    history
}

/// SHELL's tc run 1 exited without an outcome.
fn tc_exited() -> Vec<PatchEvent> {
    let mut history = start_live(SHELL, "tc");
    history.extend([run_exited("tc", 1), exited_ask("tc", 1)]);
    history
}

/// FEATURE with plan 1 done and impl 1 pending.
fn plan_done() -> Vec<PatchEvent> {
    let mut history = start_live(FEATURE, "plan");
    history.extend([
        done("plan", 1, Outcome::Success),
        taken("plan", 1, 0, Outcome::Success),
        spawned("impl", 1, 2, 3),
    ]);
    history
}

fn impl_pending() -> Vec<PatchEvent> {
    let mut history = with_workdir(AGENT);
    history.push(spawned("impl", 1, 1, 1));
    history
}

#[test]
fn terminal_exit_without_outcome_makes_run_exited_and_opens_next_ask() {
    let mut live = start_live(AGENT, "impl");
    live.push(session_bound("impl", 1, session(1)));

    let when = given::<Patch>(live).when(exited_without_outcome("impl", 1, terminal_id()));

    when.then([run_exited("impl", 1), exited_ask("impl", 1)])
        .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn an_exited_ask_says_the_reason_the_daemon_gave() {
    let text = format!(
        "run `{}` exited before it was done: it took no turn",
        key("impl", 1)
    );

    given::<Patch>(start_live(AGENT, "impl"))
        .when(PatchCommand::TerminalExited {
            exit: None,
            reason: Some("it took no turn".to_string()),
            key: key("impl", 1),
            terminal: terminal_id(),
            outcome: None,
            handoff: None,
            restore_point: Some(restore_point()),
            ask: ask_id(),
            now: at(5),
        })
        .then([
            run_exited("impl", 1),
            ask_about("impl", 1, Why::Exited, &text, 5),
        ]);
}

#[test]
fn an_exited_ask_names_the_exit_and_its_signal() {
    let exit = |code| PatchCommand::TerminalExited {
        reason: None,
        exit: Some(code),
        key: key("impl", 1),
        terminal: terminal_id(),
        outcome: None,
        handoff: None,
        restore_point: Some(restore_point()),
        ask: ask_id(),
        now: at(5),
    };
    let exited = |code| PatchEvent::RunExited {
        exit: Some(code),
        key: key("impl", 1),
        restore_point: Some(restore_point()),
        at: at(5),
    };
    let asked = |what: &str| {
        let text = format!(
            "run `{}` exited ({what}) before it was done",
            key("impl", 1)
        );
        ask_about("impl", 1, Why::Exited, &text, 5)
    };

    given::<Patch>(start_live(AGENT, "impl"))
        .when(exit(143))
        .then([exited(143), asked("143, SIGTERM")]);
    given::<Patch>(start_live(AGENT, "impl"))
        .when(exit(1))
        .then([exited(1), asked("1")]);
    // No signal is above 64, so 255 is a plain exit code.
    given::<Patch>(start_live(AGENT, "impl"))
        .when(exit(255))
        .then([exited(255), asked("255")]);
}

#[test]
fn interrupt_keeps_run_live_and_records_who() {
    for by in [By::Person, By::Patchbay] {
        let when = given::<Patch>(start_live(AGENT, "impl")).when(interrupt("impl", 1, by));

        when.then([interrupted("impl", 1, by)])
            .then_wants([run_want("impl", 1)]);
    }
}

#[test]
fn interrupt_on_a_run_that_isnt_live_is_rejected() {
    given::<Patch>(impl_pending())
        .when(interrupt("impl", 1, By::Person))
        .then_err(PatchError::RunNotLive(key("impl", 1)));
    given::<Patch>(impl_exited(Some(session(1))))
        .when(interrupt("impl", 1, By::Person))
        .then_err(PatchError::RunNotLive(key("impl", 1)));
    given::<Patch>(plan_done())
        .when(interrupt("plan", 1, By::Person))
        .then_err(PatchError::RunAlreadyDone(key("plan", 1)));
    given::<Patch>(start_live(AGENT, "impl"))
        .when(interrupt("impl", 2, By::Person))
        .then_err(PatchError::UnknownRun(key("impl", 2)));
}

#[test]
fn exited_run_wants_no_terminal_until_continued() {
    let mut continued_run = impl_exited(Some(session(1)));
    continued_run.extend([
        answered(None, Some(Action::Continue)),
        continued("impl", 1, None),
    ]);

    given::<Patch>(impl_exited(Some(session(1)))).then_wants([PatchWant::Ask { ask: ask_id() }]);
    given::<Patch>(continued_run).then_wants([resume_want("impl", 1, Some(session(1)), None)]);
}

#[test]
fn continue_without_a_session_starts_afresh() {
    let when =
        given::<Patch>(impl_exited(None)).when(answer(Some("Go on"), Some(Action::Continue)));

    when.then([
        answered(Some("Go on"), Some(Action::Continue)),
        continued("impl", 1, Some("Go on")),
    ])
    .then_wants([resume_want("impl", 1, None, Some("Go on"))]);
}

fn limit_reached(terminal: TerminalId) -> PatchCommand {
    PatchCommand::LimitReached {
        key: key("impl", 1),
        terminal,
        resets_at: Some(at(1000)),
        restore_point: Some(restore_point()),
        ask: ask_id(),
        now: at(5),
    }
}

fn limit_ask() -> PatchEvent {
    let why = Why::Limit {
        resets_at: Some(at(1000)),
    };
    let text = format!("run `{}` hit a usage limit", key("impl", 1));
    ask_about("impl", 1, why, &text, 5)
}

#[test]
fn limit_reached_exits_the_run_with_a_limit_ask() {
    let when = given::<Patch>(start_live(AGENT, "impl")).when(limit_reached(terminal_id()));

    when.then([run_exited("impl", 1), limit_ask()])
        .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn limit_reached_in_a_stale_terminal_changes_nothing() {
    let mut moved = impl_exited(Some(session(1)));
    moved.extend([
        answered(None, Some(Action::Continue)),
        continued("impl", 1, None),
        live_in("impl", 1, other_terminal_id()),
    ]);

    given::<Patch>(moved)
        .when(limit_reached(terminal_id()))
        .then([]);
    given::<Patch>(impl_exited(Some(session(1))))
        .when(limit_reached(terminal_id()))
        .then([]);
}

#[test]
fn limit_reached_with_a_next_ask_open_opens_no_second() {
    let mut live_again = impl_exited(Some(session(1)));
    live_again.extend([
        continued("impl", 1, Some("Go on")),
        live_in("impl", 1, other_terminal_id()),
    ]);

    let when = given::<Patch>(live_again).when(limit_reached(other_terminal_id()));

    when.then([run_exited("impl", 1)]);
}

#[test]
fn answer_closes_the_next_ask() {
    let mut continued_run = impl_exited(Some(session(1)));
    continued_run.extend([
        answered(Some("Go on"), Some(Action::Continue)),
        continued("impl", 1, Some("Go on")),
    ]);

    let state = fold(&continued_run);

    assert_eq!(state.status(), Some(PatchStatus::Running));
    assert!(
        !wants_but_conductor(&state).contains(&PatchWant::Ask { ask: ask_id() }),
        "{:?}",
        wants_but_conductor(&state)
    );
}

#[test]
fn an_exit_while_a_next_ask_is_open_opens_no_second_one() {
    // A run that went on without its ask answered: not reachable through
    // Answer, which closes the ask, but the rule holds for lanes later.
    let mut live_again = impl_exited(Some(session(1)));
    live_again.extend([
        continued("impl", 1, Some("Go on")),
        live_in("impl", 1, other_terminal_id()),
    ]);

    let when =
        given::<Patch>(live_again).when(exited_without_outcome("impl", 1, other_terminal_id()));

    when.then([run_exited("impl", 1)])
        .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn continue_with_text_on_a_shell_step_is_rejected() {
    given::<Patch>(tc_exited())
        .when(answer(Some("Faster"), Some(Action::Continue)))
        .then_err(PatchError::TextOnShellStep(key("tc", 1)));
    given::<Patch>(tc_exited())
        .when(answer(None, Some(Action::Continue)))
        .then([
            answered(None, Some(Action::Continue)),
            continued("tc", 1, None),
        ])
        .then_wants([run_want("tc", 1)]);
}

#[test]
fn continued_run_that_finishes_routes_as_usual() {
    let mut exited = start_live(FEATURE, "plan");
    exited.extend([
        session_bound("plan", 1, session(1)),
        run_exited("plan", 1),
        exited_ask("plan", 1),
        answered(Some("Go on"), Some(Action::Continue)),
        continued("plan", 1, Some("Go on")),
        live_in("plan", 1, other_terminal_id()),
    ]);

    let when = given::<Patch>(exited).when(PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key: key("plan", 1),
        terminal: other_terminal_id(),
        outcome: Some(Outcome::Success),
        handoff: None,
        restore_point: Some(restore_point()),
        ask: ask_id(),
        now: at(3),
    });

    // The same run: plan#1 is done and impl gets its first run.
    when.then([
        done("plan", 1, Outcome::Success),
        taken("plan", 1, 0, Outcome::Success),
        spawned("impl", 1, 2, 3),
    ]);
}

#[test]
fn continuing_an_exited_shell_step_runs_it_again_in_the_same_run() {
    let mut continued_run = start_live(FEATURE, "plan");
    continued_run.extend([
        done("plan", 1, Outcome::Success),
        taken("plan", 1, 0, Outcome::Success),
        spawned("impl", 1, 2, 3),
        live("impl", 1),
        done("impl", 1, Outcome::Success),
        taken("impl", 1, 1, Outcome::Success),
        spawned("tc", 1, 3, 3),
        live("tc", 1),
        run_exited("tc", 1),
        exited_ask("tc", 1),
        answered(None, Some(Action::Continue)),
        continued("tc", 1, None),
        live_in("tc", 1, other_terminal_id()),
    ]);

    let when = given::<Patch>(continued_run).when(PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key: key("tc", 1),
        terminal: other_terminal_id(),
        outcome: Some(Outcome::Fail),
        handoff: None,
        restore_point: Some(restore_point()),
        ask: AskId::from_uuid(Uuid::from_u128(9)),
        now: at(3),
    });

    // tc#1 routes as itself, and impl still has its second run: Continue
    // charged no cap.
    when.then([
        done("tc", 1, Outcome::Fail),
        taken("tc", 1, 3, Outcome::Fail),
        spawned("impl", 2, 4, 3),
    ]);
}

#[test]
fn exit_reported_again_after_the_run_exited_changes_nothing() {
    for again in [
        exited_without_outcome("impl", 1, terminal_id()),
        PatchCommand::TerminalExited {
            reason: None,
            exit: None,
            key: key("impl", 1),
            terminal: terminal_id(),
            outcome: Some(Outcome::Success),
            handoff: None,
            restore_point: None,
            ask: ask_id(),
            now: at(7),
        },
        terminal_started("impl", 1, terminal_id()),
    ] {
        given::<Patch>(impl_exited(Some(session(1))))
            .when(again)
            .then([]);
    }
}

/// AGENT's impl#1 exited, was continued with "Use the cache" and is live
/// again in `other_terminal_id()`.
fn impl_live_again() -> Vec<PatchEvent> {
    let mut history = impl_exited(Some(session(1)));
    history.extend([
        answered(Some("Use the cache"), Some(Action::Continue)),
        continued("impl", 1, Some("Use the cache")),
        live_in("impl", 1, other_terminal_id()),
    ]);
    history
}

#[test]
fn exit_from_left_terminal_changes_nothing() {
    let left_exit = |outcome: Option<Outcome>| PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key: key("impl", 1),
        terminal: terminal_id(),
        outcome,
        handoff: None,
        restore_point: None,
        ask: ask_id(),
        now: at(7),
    };

    given::<Patch>(impl_live_again())
        .when(left_exit(Some(Outcome::Success)))
        .then([]);
    given::<Patch>(impl_live_again())
        .when(left_exit(None))
        .then([]);
    given::<Patch>(impl_live_again())
        .when(exited_without_outcome("impl", 1, third_terminal_id()))
        .then_err(PatchError::WrongTerminal(third_terminal_id()));
}

#[test]
fn start_from_left_terminal_changes_nothing() {
    let mut continued_run = impl_exited(Some(session(1)));
    continued_run.extend([
        answered(Some("Use the cache"), Some(Action::Continue)),
        continued("impl", 1, Some("Use the cache")),
    ]);

    let when = given::<Patch>(continued_run).when(terminal_started("impl", 1, terminal_id()));

    when.then([]).then_wants([resume_want(
        "impl",
        1,
        Some(session(1)),
        Some("Use the cache"),
    )]);
}

#[test]
fn continued_run_goes_live_in_its_next_terminal() {
    let mut continued_run = impl_exited(Some(session(1)));
    continued_run.extend([
        answered(None, Some(Action::Continue)),
        continued("impl", 1, None),
    ]);

    let when = given::<Patch>(continued_run).when(terminal_started("impl", 1, other_terminal_id()));

    when.then([live_in("impl", 1, other_terminal_id())])
        .then_wants([run_want("impl", 1)]);
}

#[test]
fn terminal_started_for_exited_run_is_rejected() {
    let when = given::<Patch>(impl_exited(Some(session(1)))).when(terminal_started(
        "impl",
        1,
        other_terminal_id(),
    ));

    when.then_err(PatchError::RunIsExited(key("impl", 1)));
}

#[test]
fn session_started_binds_the_session_once() {
    let mut bound = start_live(AGENT, "impl");
    bound.push(session_bound("impl", 1, session(1)));

    given::<Patch>(start_live(AGENT, "impl"))
        .when(session_started("impl", 1, session(1)))
        .then([session_bound("impl", 1, session(1))]);
    given::<Patch>(bound)
        .when(session_started("impl", 1, session(1)))
        .then([]);
}

#[test]
fn session_started_for_a_run_that_isnt_live_is_rejected() {
    given::<Patch>(impl_pending())
        .when(session_started("impl", 1, session(1)))
        .then_err(PatchError::RunNotLive(key("impl", 1)));
    given::<Patch>(impl_exited(None))
        .when(session_started("impl", 1, session(1)))
        .then_err(PatchError::RunNotLive(key("impl", 1)));
}

#[test]
fn latest_session_binding_wins() {
    let mut bound = start_live(AGENT, "impl");
    bound.push(session_bound("impl", 1, session(1)));
    let mut exited = bound.clone();
    exited.extend([
        session_bound("impl", 1, session(2)),
        run_exited("impl", 1),
        exited_ask("impl", 1),
    ]);

    given::<Patch>(bound)
        .when(session_started("impl", 1, session(2)))
        .then([session_bound("impl", 1, session(2))]);
    given::<Patch>(exited)
        .when(answer(None, Some(Action::Continue)))
        .then([
            answered(None, Some(Action::Continue)),
            continued("impl", 1, None),
        ])
        .then_wants([resume_want("impl", 1, Some(session(2)), None)]);
}

#[cfg(unix)]
#[test]
fn session_cwd_not_utf8_rejected() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let cwd = PathBuf::from(OsStr::from_bytes(b"/worktrees/\xff"));
    let when = given::<Patch>(start_live(AGENT, "impl")).when(PatchCommand::SessionStarted {
        key: key("impl", 1),
        session: session(1),
        harness: HarnessId::ClaudeCode,
        version: "2.1.0".to_string(),
        cwd: cwd.clone(),
        now: at(2),
    });

    when.then_err(PatchError::SessionCwdNotUtf8(cwd));
}

#[test]
fn interrupt_and_answer_before_open_are_rejected() {
    given::<Patch>([])
        .when(interrupt("impl", 1, By::Person))
        .then_err(PatchError::NotOpened);
    given::<Patch>([])
        .when(answer(Some("Go on"), Some(Action::Continue)))
        .then_err(PatchError::NotOpened);
}

#[test]
fn replay_of_interrupt_exit_and_continue_equals_live_state() {
    let commands = [
        open(AGENT),
        workdir_ready(),
        terminal_started("impl", 1, terminal_id()),
        session_started("impl", 1, session(1)),
        interrupt("impl", 1, By::Person),
        exited_without_outcome("impl", 1, terminal_id()),
        answer(Some("Go on"), Some(Action::Continue)),
        terminal_started("impl", 1, other_terminal_id()),
        exited_without_outcome("impl", 1, other_terminal_id()),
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
    assert_eq!(wants_but_conductor(&replayed), wants_but_conductor(&live));
    assert_eq!(
        wants_but_conductor(&live),
        [PatchWant::Ask { ask: ask_id() }]
    );
}

// Answering the `next` ask (#167).

/// A person answers the open ask through the app, at second 6.
fn answer(text: Option<&str>, action: Option<Action>) -> PatchCommand {
    answer_by(text, action, By::Person)
}

fn answer_by(text: Option<&str>, action: Option<Action>, by: By) -> PatchCommand {
    PatchCommand::Answer {
        ask: ask_id(),
        choice: None,
        text: text.map(str::to_string),
        action,
        review: None,
        next: ask_id(),
        by,
        via: Via::App,
        now: at(6),
    }
}

fn answered(text: Option<&str>, action: Option<Action>) -> PatchEvent {
    answered_by(text, action, By::Person)
}

fn answered_by(text: Option<&str>, action: Option<Action>, by: By) -> PatchEvent {
    PatchEvent::Answered {
        ask: Some(ask_id()),
        choice: None,
        text: text.map(str::to_string),
        action: action.as_ref().map(ActionTaken::from),
        review: None,
        by,
        via: Via::App,
        at: at(6),
    }
}

/// Run `id#n`, spawned by the answer to `ask_id()`.
fn answer_spawned(
    id: &str,
    n: u32,
    seq: u32,
    note: Option<&str>,
    session: Option<SessionId>,
) -> PatchEvent {
    PatchEvent::RunSpawned {
        key: key(id, n),
        parent: None,
        by: SpawnedBy::Answer {
            ask: Some(ask_id()),
        },
        seq,
        note: note.map(str::to_string),
        session,
        at: at(6),
    }
}

/// An exited run an answer leaves behind: done, with no outcome.
fn left_done(id: &str, n: u32) -> PatchEvent {
    PatchEvent::RunDone {
        key: key(id, n),
        outcome: None,
        handoff: None,
        restore_point: None,
        at: at(6),
    }
}

fn rerun() -> Option<Action> {
    Some(Action::Rerun { from_start: false })
}

fn go_to(id: &str) -> Option<Action> {
    Some(Action::GoToStep { step: step(id) })
}

/// AGENT's impl#1, whose first terminal started at `started_at`, with
/// session 1, ended with `fail`: no edge leaves impl, so a `next` ask.
fn impl_ended_from(started_at: Option<CommitSha>) -> Vec<PatchEvent> {
    let mut history = impl_ran_from(started_at);
    history.extend([
        done("impl", 1, Outcome::Fail),
        next_ask("impl", 1, Why::Ended(Outcome::Fail), "ended"),
    ]);
    history
}

/// AGENT's impl#1, live from `started_at` on session 1.
fn impl_ran_from(started_at: Option<CommitSha>) -> Vec<PatchEvent> {
    let mut history = with_workdir(AGENT);
    history.extend([
        spawned("impl", 1, 1, 1),
        PatchEvent::TerminalStarted {
            key: key("impl", 1),
            terminal: terminal_id(),
            restore_point: started_at,
            at: at(2),
        },
        session_bound("impl", 1, session(1)),
    ]);
    history
}

fn impl_ended() -> Vec<PatchEvent> {
    impl_ended_from(Some(base()))
}

/// FEATURE's plan#1 ended with `fail`, which no edge routes on.
fn plan_failed() -> Vec<PatchEvent> {
    let mut history = start_live(FEATURE, "plan");
    history.extend([
        done("plan", 1, Outcome::Fail),
        next_ask("plan", 1, Why::Ended(Outcome::Fail), "ended"),
    ]);
    history
}

/// FEATURE's tc#2 failed into impl, which has had both its runs: a `cap`
/// ask about impl#2, which bound session 2.
fn impl_capped() -> Vec<PatchEvent> {
    let mut history = tc_2_live();
    history.extend([
        done("tc", 2, Outcome::Fail),
        taken("tc", 2, 3, Outcome::Fail),
        next_ask("impl", 2, Why::Cap, "`impl` has had all 2 of its runs"),
    ]);
    // impl#2 had bound a session before it was done.
    let at_done = history
        .iter()
        .position(|event| *event == done("impl", 2, Outcome::Success))
        .unwrap();
    history.insert(at_done, session_bound("impl", 2, session(2)));
    history
}

#[test]
fn answer_to_an_ask_that_isnt_open_is_rejected_without_events() {
    let mut answered_already = impl_exited(Some(session(1)));
    answered_already.extend([
        answered(Some("Go on"), Some(Action::Continue)),
        continued("impl", 1, Some("Go on")),
    ]);

    given::<Patch>(answered_already)
        .when(answer(Some("Again"), Some(Action::Continue)))
        .then_err(PatchError::AskNotOpen(ask_id()));
    given::<Patch>(start_live(AGENT, "impl"))
        .when(answer(Some("Go on"), Some(Action::Continue)))
        .then_err(PatchError::AskNotOpen(ask_id()));
}

#[test]
fn text_alone_on_a_next_ask_continues() {
    let when =
        given::<Patch>(impl_exited(Some(session(1)))).when(answer(Some("Use the cache"), None));

    when.then([
        answered(Some("Use the cache"), None),
        continued("impl", 1, Some("Use the cache")),
    ]);
}

#[test]
fn continue_on_an_exited_run_continues_it() {
    let when = given::<Patch>(impl_exited(Some(session(1))))
        .when(answer(Some("Use the cache"), Some(Action::Continue)));

    when.then([
        answered(Some("Use the cache"), Some(Action::Continue)),
        continued("impl", 1, Some("Use the cache")),
    ])
    .then_wants([resume_want(
        "impl",
        1,
        Some(session(1)),
        Some("Use the cache"),
    )]);
}

#[test]
fn continue_on_a_done_run_spawns_a_new_run_on_its_session() {
    let when = given::<Patch>(impl_ended()).when(answer(Some("Add tests"), Some(Action::Continue)));

    when.then([
        answered(Some("Add tests"), Some(Action::Continue)),
        answer_spawned("impl", 2, 2, None, Some(session(1))),
    ])
    .then_wants([PatchWant::Run {
        key: key("impl", 2),
        continuation: Some(Continuation::Resume(session(1))),
        message: Some("Add tests".to_string()),
    }]);
}

#[test]
fn rerun_spawns_the_next_run_fresh_with_the_note() {
    let when = given::<Patch>(impl_ended()).when(answer(Some("Smaller steps"), rerun()));

    when.then([
        answered(Some("Smaller steps"), rerun()),
        answer_spawned("impl", 2, 2, Some("Smaller steps"), None),
    ])
    .then_wants([resume_want("impl", 2, None, Some("Smaller steps"))]);
}

#[test]
fn rerun_from_start_wants_restore_first() {
    let from_start = Some(Action::Rerun { from_start: true });
    let mut rerun_pending = impl_ended();
    rerun_pending.extend([
        answered(None, from_start.clone()),
        answer_spawned("impl", 2, 2, None, None),
    ]);

    given::<Patch>(impl_ended())
        .when(answer(None, from_start.clone()))
        .then([
            answered(None, from_start),
            answer_spawned("impl", 2, 2, None, None),
        ])
        .then_wants([
            PatchWant::Restore {
                key: key("impl", 2),
                to: base(),
            },
            run_want("impl", 2),
        ]);
    given::<Patch>(rerun_pending)
        .when(terminal_started("impl", 2, other_terminal_id()))
        .then([live_in("impl", 2, other_terminal_id())])
        .then_wants([run_want("impl", 2)]);
}

#[test]
fn going_past_a_cap_needs_a_person() {
    for action in [rerun(), Some(Action::Continue)] {
        given::<Patch>(impl_capped())
            .when(answer_by(None, action.clone(), By::Patchbay))
            .then_err(PatchError::CapNeedsPerson(step("impl")));
    }

    given::<Patch>(impl_capped())
        .when(answer(None, rerun()))
        .then([
            answered(None, rerun()),
            answer_spawned("impl", 3, 6, None, None),
        ]);
    given::<Patch>(impl_capped())
        .when(answer(None, Some(Action::Continue)))
        .then([
            answered(None, Some(Action::Continue)),
            answer_spawned("impl", 3, 6, None, Some(session(2))),
        ]);
}

#[test]
fn go_to_step_routes_by_hand_and_records_who() {
    let when = given::<Patch>(plan_failed()).when(answer(None, go_to("plan")));

    // No edge leads back to plan; no EdgeTaken is made up for it.
    when.then([
        answered(None, go_to("plan")),
        answer_spawned("plan", 2, 2, None, None),
    ])
    .then_wants([run_want("plan", 2)]);
}

proptest! {
    /// Any walk of exits with and without an outcome, stops at the handoff
    /// gate, reports and answers of every action, by a person or by
    /// Patchbay, over a looping workflow: after
    /// every accepted command at most one `next` ask is open (D38).
    #[test]
    fn at_most_one_next_ask_open(picks in prop::collection::vec(any::<(u8, u8)>(), 1..80)) {
        let workflow = workflow(IMPL_REVIEW);
        let kind_of = |key: &RunKey| workflow.workflow().step(&key.path[0].step).unwrap().kind();
        let mut state = Patch::initial();
        let mut command = open(IMPL_REVIEW);
        for (i, (pick, how)) in picks.iter().enumerate() {
            if let Ok(events) = Patch::decide(&state, &command) {
                state = events.iter().fold(state, Patch::evolve);
                let next_asks = state.asks.iter().filter(|open| open.kind == AskKind::Next).count();
                prop_assert!(next_asks <= 1, "{} next asks after {:?}", next_asks, events);
            }

            let id = u128::try_from(i).unwrap() + 100;
            let wants = wants_but_conductor(&state);
            let run = wants.iter().find_map(|want| match want {
                PatchWant::Run { key, .. } => Some(key.clone()),
                _ => None,
            });
            command = match (wants.first(), run) {
                (Some(PatchWant::Workdir), _) => workdir_ready(),
                (_, Some(key)) => match state.runs[&key].state {
                    RunState::Live { terminal } => match pick % 6 {
                        0 => PatchCommand::TerminalExited {
                            reason: None,
                            exit: None,
                            key,
                            terminal,
                            outcome: None,
                            handoff: None,
                            restore_point: None,
                            ask: AskId::from_uuid(Uuid::from_u128(id)),
                            now: at(5),
                        },
                        1 if kind_of(&key) == StepKind::Agent => PatchCommand::SessionStarted {
                            key,
                            session: session(u32::try_from(i).unwrap()),
                            harness: HarnessId::ClaudeCode,
                            version: "2.1.0".to_string(),
                            cwd: path(),
                            now: at(2),
                        },
                        2 if kind_of(&key) == StepKind::Agent => {
                            gated_stop(key, terminal, *how, AskId::from_uuid(Uuid::from_u128(id)))
                        }
                        3 if kind_of(&key) == StepKind::Agent => PatchCommand::Report {
                            key,
                            outcome: if how % 2 == 0 { Outcome::Success } else { Outcome::Fail },
                            now: at(3),
                        },
                        _ => PatchCommand::TerminalExited {
                            reason: None,
                            exit: None,
                            key,
                            terminal,
                            outcome: Some(if how % 2 == 0 { Outcome::Success } else { Outcome::Fail }),
                            handoff: None,
                            restore_point: None,
                            ask: AskId::from_uuid(Uuid::from_u128(id)),
                            now: at(3),
                        },
                    },
                    _ => PatchCommand::TerminalStarted {
                        key,
                        terminal: TerminalId::from_uuid(Uuid::from_u128(id + 10_000)),
                        restore_point: (pick % 2 == 0).then(restore_point),
                        now: at(2),
                    },
                },
                _ => {
                    let Some(open) = state.asks.first() else { break };
                    let action = match pick % 8 {
                        0 => None,
                        1 => Some(Action::Continue),
                        2 => Some(Action::Rerun { from_start: false }),
                        3 => Some(Action::Rerun { from_start: true }),
                        4 => Some(Action::GoToStep { step: step("impl") }),
                        5 => Some(Action::GoToStep { step: step("review") }),
                        6 => Some(Action::FollowUp { driver: Driver::Workflow(Box::new(workflow.clone())) }),
                        _ => Some(Action::Close { resolution: Resolution::Done, cleanup: Cleanup::Keep }),
                    };
                    PatchCommand::Answer {
                        ask: open.ask,
                        choice: None,
                        text: (how % 3 != 0).then(|| "Go on".to_string()),
                        action,
                        review: None,
                        next: open.ask,
                        by: if how % 2 == 0 { By::Person } else { By::Patchbay },
                        via: Via::App,
                        now: at(6),
                    }
                }
            };
        }
    }
}

/// impl ⇄ review: review sends impl back on `fail`; both may run twice.
/// On success review goes on to `done`.
const IMPL_REVIEW: &str = r#"
name = "impl-review"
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

[[edge]]
from = "impl"
to = "review"

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "review"
to = "impl"
on = "fail"

[[edge]]
from = "review"
to = "done"
"#;

#[test]
fn continue_on_a_done_shell_run_spawns_its_next_run() {
    let mut tc_failed = start_live(SHELL, "tc");
    tc_failed.extend([
        done("tc", 1, Outcome::Fail),
        next_ask("tc", 1, Why::Ended(Outcome::Fail), "ended"),
    ]);

    given::<Patch>(tc_failed.clone())
        .when(answer(None, Some(Action::Continue)))
        .then([
            answered(None, Some(Action::Continue)),
            answer_spawned("tc", 2, 2, None, None),
        ])
        .then_wants([run_want("tc", 2)]);
    given::<Patch>(tc_failed)
        .when(answer(Some("Faster"), Some(Action::Continue)))
        .then_err(PatchError::TextOnShellStep(key("tc", 1)));
}

#[test]
fn rerun_from_start_without_a_restore_point_is_rejected() {
    let when = given::<Patch>(impl_ended_from(None))
        .when(answer(None, Some(Action::Rerun { from_start: true })));

    when.then_err(PatchError::NoRestorePoint(key("impl", 1)));
}

#[test]
fn rerun_leaves_an_exited_run_done_without_outcome() {
    for action in [rerun(), go_to("impl")] {
        let when = given::<Patch>(impl_exited(Some(session(1)))).when(answer(None, action.clone()));

        when.then([
            answered(None, action),
            left_done("impl", 1),
            answer_spawned("impl", 2, 2, None, None),
        ])
        .then_wants([run_want("impl", 2)]);
    }
}

#[test]
fn cap_ask_is_about_the_capped_steps_latest_run() {
    // tc#2 routed, and the ask is about impl#2: what Continue and Rerun act on.
    let when = given::<Patch>(tc_2_live()).when(terminal_exited("tc", 2, Outcome::Fail));

    when.then([
        done("tc", 2, Outcome::Fail),
        taken("tc", 2, 3, Outcome::Fail),
        next_ask("impl", 2, Why::Cap, "`impl` has had all 2 of its runs"),
    ]);
}

#[test]
fn go_to_step_past_a_cap_needs_a_person() {
    given::<Patch>(impl_capped())
        .when(answer_by(None, go_to("impl"), By::Patchbay))
        .then_err(PatchError::CapNeedsPerson(step("impl")));
    given::<Patch>(impl_capped())
        .when(answer_by(None, go_to("plan"), By::Patchbay))
        .then([
            answered_by(None, go_to("plan"), By::Patchbay),
            answer_spawned("plan", 2, 6, None, None),
        ]);
}

#[test]
fn go_to_step_text_is_the_new_runs_note() {
    let when = given::<Patch>(plan_failed()).when(answer(Some("The API changed"), go_to("impl")));

    when.then([
        answered(Some("The API changed"), go_to("impl")),
        answer_spawned("impl", 1, 2, Some("The API changed"), None),
    ])
    .then_wants([resume_want("impl", 1, None, Some("The API changed"))]);
}

#[test]
fn continue_on_a_resumed_run_that_exited_before_its_session_bound_resumes_again() {
    // impl#2 forked session 1 and its terminal ended before SessionStart.
    let mut fork_exited = impl_ended();
    fork_exited.extend([
        answered(Some("Add tests"), Some(Action::Continue)),
        answer_spawned("impl", 2, 2, None, Some(session(1))),
        live("impl", 2),
        run_exited("impl", 2),
        exited_ask("impl", 2),
    ]);

    let when = given::<Patch>(fork_exited).when(answer(Some("Go on"), Some(Action::Continue)));

    when.then([
        answered(Some("Go on"), Some(Action::Continue)),
        continued("impl", 2, Some("Go on")),
    ])
    .then_wants([PatchWant::Run {
        key: key("impl", 2),
        continuation: Some(Continuation::Resume(session(1))),
        message: Some("Go on".to_string()),
    }]);
}

#[test]
fn rerun_or_go_to_with_text_into_a_shell_step_is_rejected() {
    for action in [rerun(), go_to("tc")] {
        given::<Patch>(tc_exited())
            .when(answer(Some("Faster"), action.clone()))
            .then_err(PatchError::TextOnShellStep(key("tc", 2)));
        given::<Patch>(tc_exited())
            .when(answer(None, action.clone()))
            .then([
                answered(None, action),
                left_done("tc", 1),
                answer_spawned("tc", 2, 2, None, None),
            ]);
    }
}

#[test]
fn an_answer_with_nothing_in_it_is_rejected() {
    let when = given::<Patch>(plan_failed()).when(answer(None, None));

    when.then_err(PatchError::AnswerDoesntFit(ask_id()));
}

// The handoff gate (#49).

/// impl must write two sections; it goes to tc on success, to fix on fail.
/// Edges by `EdgeId`: 0 impl→tc, 1 impl→fix on fail.
const GATED: &str = r#"
name = "gated"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
handoff.required = ["What I did", "Known gaps"]

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"

[[step]]
id = "fix"
kind = "agent"
harness = "claude-code"

[[edge]]
from = "impl"
to = "tc"

[[edge]]
from = "impl"
to = "fix"
on = "fail"
"#;

const FILLED: &str = "## What I did\nAdded the limiter.\n\n## Known gaps\nNone.\n";

fn custom(name: &str) -> Outcome {
    Outcome::Custom(CustomOutcome::new(name).unwrap())
}

fn big() -> Outcome {
    custom("big")
}

/// Where run `id#n`, spawned first in the patch, writes its handoff.
fn handoff_file(id: &str, n: u32) -> PathBuf {
    PathBuf::from(format!(
        "/worktrees/rate-limit/.patchbay/handoffs/01-{id}-r{n}.md"
    ))
}

fn handoff_sha() -> HandoffSha {
    HandoffSha::new("5d41402abc4b2a76b9719d911017c592")
}

/// Run `id#n`'s handoff file, read with `text`.
fn check(id: &str, n: u32, text: &str) -> Option<HandoffCheck> {
    Some(HandoffCheck {
        path: handoff_file(id, n),
        sha: handoff_sha(),
        text: text.to_string(),
    })
}

fn handoff_ref(id: &str, n: u32) -> HandoffRef {
    HandoffRef {
        path: handoff_file(id, n),
        sha: handoff_sha(),
    }
}

fn report(id: &str, n: u32, outcome: Outcome) -> PatchCommand {
    PatchCommand::Report {
        key: key(id, n),
        outcome,
        now: at(3),
    }
}

/// Run `id#n`'s turn ended in `terminal_id()`, at second 4.
fn turn_ended(id: &str, n: u32, handoff: Option<HandoffCheck>, can_block: bool) -> PatchCommand {
    turn_ended_in(id, n, terminal_id(), handoff, can_block)
}

fn turn_ended_in(
    id: &str,
    n: u32,
    terminal: TerminalId,
    handoff: Option<HandoffCheck>,
    can_block: bool,
) -> PatchCommand {
    PatchCommand::TurnEnded {
        key: key(id, n),
        terminal,
        handoff,
        can_block,
        restore_point: Some(restore_point()),
        ask: ask_id(),
        now: at(4),
    }
}

fn reported(id: &str, n: u32, outcome: Outcome) -> PatchEvent {
    PatchEvent::OutcomeReported {
        key: key(id, n),
        outcome,
        at: at(3),
    }
}

fn blocked(id: &str, n: u32, reason: &str) -> PatchEvent {
    PatchEvent::StopBlocked {
        key: key(id, n),
        reason: reason.to_string(),
        at: at(4),
    }
}

fn written(id: &str, n: u32) -> PatchEvent {
    PatchEvent::HandoffWritten {
        key: key(id, n),
        path: handoff_file(id, n),
        sha: handoff_sha(),
        at: at(4),
    }
}

/// Run `id#n` done at second 4, with its handoff when it left a valid one.
fn done_at_stop(
    id: &str,
    n: u32,
    outcome: Option<Outcome>,
    handoff: Option<HandoffRef>,
) -> PatchEvent {
    PatchEvent::RunDone {
        key: key(id, n),
        outcome,
        handoff,
        restore_point: Some(restore_point()),
        at: at(4),
    }
}

fn taken_at_stop(id: &str, n: u32, edge: u32, outcome: Outcome) -> PatchEvent {
    PatchEvent::EdgeTaken {
        from: key(id, n),
        edge: EdgeId::new(edge),
        outcome,
        at: at(4),
    }
}

fn no_report_ask(id: &str, n: u32, text: &str) -> PatchEvent {
    ask_about(id, n, Why::NoReport, text, 4)
}

const SECTIONS_REASON: &str =
    "Write your handoff to $PATCHBAY_HANDOFF with sections: What I did, Known gaps";

#[test]
fn valid_handoff_finishes_agent_run_with_success() {
    let when = given::<Patch>(start_live(GATED, "impl")).when(turn_ended(
        "impl",
        1,
        check("impl", 1, FILLED),
        true,
    ));

    when.then([
        written("impl", 1),
        done_at_stop(
            "impl",
            1,
            Some(Outcome::Success),
            Some(handoff_ref("impl", 1)),
        ),
        taken_at_stop("impl", 1, 0, Outcome::Success),
        spawned("tc", 1, 2, 4),
    ])
    .then_wants([run_want("tc", 1)]);
}

#[test]
fn reported_fail_finishes_agent_run_with_fail() {
    let mut history = start_live(GATED, "impl");
    history.push(reported("impl", 1, Outcome::Fail));

    let when = given::<Patch>(history).when(turn_ended("impl", 1, check("impl", 1, FILLED), true));

    when.then([
        written("impl", 1),
        done_at_stop("impl", 1, Some(Outcome::Fail), Some(handoff_ref("impl", 1))),
        taken_at_stop("impl", 1, 1, Outcome::Fail),
        spawned("fix", 1, 2, 4),
    ]);
}

#[test]
fn route_step_without_outcome_blocks_stop() {
    let when = given::<Patch>(start_live(ROUTE, "triage")).when(turn_ended(
        "triage",
        1,
        check("triage", 1, "## Notes\nSmall.\n"),
        true,
    ));

    when.then([
        written("triage", 1),
        blocked("triage", 1, "report one of: small, big"),
    ])
    .then_wants([run_want("triage", 1)]);
}

#[test]
fn outcome_outside_route_step_blocks_stop() {
    given::<Patch>(start_live(ROUTE, "triage"))
        .when(report("triage", 1, custom("huge")))
        .then_err(PatchError::OutcomeNotLegal {
            step: step("triage"),
            outcome: custom("huge"),
            legal: vec![small(), big()],
        });
    given::<Patch>(start_live(GATED, "impl"))
        .when(report("impl", 1, small()))
        .then_err(PatchError::OutcomeNotLegal {
            step: step("impl"),
            outcome: small(),
            legal: vec![Outcome::Success, Outcome::Fail],
        });

    // Nothing was stored, so at the stop there is no outcome.
    let when = given::<Patch>(start_live(ROUTE, "triage")).when(turn_ended(
        "triage",
        1,
        check("triage", 1, "## Notes\nHuge.\n"),
        true,
    ));

    when.then([
        written("triage", 1),
        blocked("triage", 1, "report one of: small, big"),
    ]);
}

#[test]
fn missing_section_blocks_stop_with_reason() {
    // "What I did" is there but empty; "Known gaps" isn't there at all.
    let text = "## What I did\n   \n\n## Notes\nSee the diff.\n";

    let when = given::<Patch>(start_live(GATED, "impl")).when(turn_ended(
        "impl",
        1,
        check("impl", 1, text),
        true,
    ));

    when.then([written("impl", 1), blocked("impl", 1, SECTIONS_REASON)]);
}

#[test]
fn third_stop_opens_next_ask_no_report() {
    let mut history = start_live(GATED, "impl");
    history.extend([
        blocked("impl", 1, SECTIONS_REASON),
        blocked("impl", 1, SECTIONS_REASON),
    ]);
    let partial = "## What I did\nAdded the limiter.\n";

    let when = given::<Patch>(history).when(turn_ended("impl", 1, check("impl", 1, partial), true));

    when.then([
        written("impl", 1),
        done_at_stop("impl", 1, None, None),
        no_report_ask(
            "impl",
            1,
            "run `p1/impl#1` stopped without a valid handoff: sections missing or empty: \
             Known gaps; the incomplete handoff is at \
             `/worktrees/rate-limit/.patchbay/handoffs/01-impl-r1.md`",
        ),
    ])
    .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn block_count_spans_terminals_of_a_run() {
    // One block in the first terminal; the run exited, was continued and is
    // live in another.
    let mut live_again = start_live(GATED, "impl");
    live_again.extend([
        session_bound("impl", 1, session(1)),
        blocked("impl", 1, SECTIONS_REASON),
        run_exited("impl", 1),
        exited_ask("impl", 1),
        answered(Some("Go on"), Some(Action::Continue)),
        continued("impl", 1, Some("Go on")),
        live_in("impl", 1, other_terminal_id()),
    ]);
    let mut blocked_twice = live_again.clone();
    blocked_twice.push(blocked("impl", 1, SECTIONS_REASON));

    given::<Patch>(live_again)
        .when(turn_ended_in("impl", 1, other_terminal_id(), None, true))
        .then([blocked("impl", 1, SECTIONS_REASON)]);
    given::<Patch>(blocked_twice)
        .when(turn_ended_in("impl", 1, other_terminal_id(), None, true))
        .then([
            done_at_stop("impl", 1, None, None),
            no_report_ask(
                "impl",
                1,
                "run `p1/impl#1` stopped without a valid handoff: no handoff",
            ),
        ]);
}

#[test]
fn shell_run_done_carries_patchbay_handoff() {
    let when = given::<Patch>(start_live(SHELL, "tc")).when(PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key: key("tc", 1),
        terminal: terminal_id(),
        outcome: Some(Outcome::Success),
        handoff: Some(handoff_ref("tc", 1)),
        restore_point: Some(restore_point()),
        ask: ask_id(),
        now: at(3),
    });

    when.then([
        PatchEvent::HandoffWritten {
            key: key("tc", 1),
            path: handoff_file("tc", 1),
            sha: handoff_sha(),
            at: at(3),
        },
        PatchEvent::RunDone {
            key: key("tc", 1),
            outcome: Some(Outcome::Success),
            handoff: Some(handoff_ref("tc", 1)),
            restore_point: Some(restore_point()),
            at: at(3),
        },
    ]);
}

#[test]
fn terminal_exited_with_a_handoff_but_no_outcome_is_rejected() {
    // Only a run that ends with an outcome leaves a handoff.
    given::<Patch>(start_live(SHELL, "tc"))
        .when(PatchCommand::TerminalExited {
            reason: None,
            exit: None,
            key: key("tc", 1),
            terminal: terminal_id(),
            outcome: None,
            handoff: Some(handoff_ref("tc", 1)),
            restore_point: Some(restore_point()),
            ask: ask_id(),
            now: at(3),
        })
        .then_err(PatchError::HandoffWithoutOutcome(key("tc", 1)));
}

#[test]
fn below_l3_checks_once_after_the_turn() {
    given::<Patch>(start_live(GATED, "impl"))
        .when(turn_ended("impl", 1, None, false))
        .then([
            done_at_stop("impl", 1, None, None),
            no_report_ask(
                "impl",
                1,
                "run `p1/impl#1` stopped without a valid handoff: no handoff",
            ),
        ]);
    given::<Patch>(start_live(GATED, "impl"))
        .when(turn_ended("impl", 1, check("impl", 1, FILLED), false))
        .then([
            written("impl", 1),
            done_at_stop(
                "impl",
                1,
                Some(Outcome::Success),
                Some(handoff_ref("impl", 1)),
            ),
            taken_at_stop("impl", 1, 0, Outcome::Success),
            spawned("tc", 1, 2, 4),
        ]);
}

#[test]
fn illegal_report_is_rejected_with_legal_outcomes() {
    let error = PatchError::OutcomeNotLegal {
        step: step("triage"),
        outcome: custom("huge"),
        legal: vec![small(), big()],
    };

    let when =
        given::<Patch>(start_live(ROUTE, "triage")).when(report("triage", 1, custom("huge")));

    assert_eq!(
        error.to_string(),
        "`triage` can't end with `huge`; report one of: small, big"
    );
    when.then_err(error);
}

#[test]
fn latest_report_wins() {
    let mut history = start_live(ROUTE, "triage");
    history.push(reported("triage", 1, small()));

    given::<Patch>(history.clone())
        .when(report("triage", 1, big()))
        .then([reported("triage", 1, big())]);
    history.push(reported("triage", 1, big()));
    given::<Patch>(history)
        .when(turn_ended(
            "triage",
            1,
            check("triage", 1, "## Notes\nBig.\n"),
            true,
        ))
        .then([
            written("triage", 1),
            done_at_stop("triage", 1, Some(big()), Some(handoff_ref("triage", 1))),
            taken_at_stop("triage", 1, 1, big()),
            spawned("big", 1, 2, 4),
        ]);
}

#[test]
fn same_report_again_changes_nothing() {
    let mut history = start_live(ROUTE, "triage");
    history.push(reported("triage", 1, small()));

    let when = given::<Patch>(history).when(report("triage", 1, small()));

    when.then([]);
}

#[test]
fn no_report_ask_names_what_is_missing() {
    let when = given::<Patch>(start_live(ROUTE, "triage")).when(turn_ended(
        "triage",
        1,
        check("triage", 1, ""),
        false,
    ));

    when.then([
        written("triage", 1),
        done_at_stop("triage", 1, None, None),
        no_report_ask(
            "triage",
            1,
            "run `p1/triage#1` stopped without a valid handoff: no outcome reported \
             (one of: small, big); the incomplete handoff is at \
             `/worktrees/rate-limit/.patchbay/handoffs/01-triage-r1.md`",
        ),
    ]);
}

#[test]
fn agent_step_without_required_sections_needs_only_the_file() {
    given::<Patch>(start_live(AGENT, "impl"))
        .when(turn_ended("impl", 1, None, true))
        .then([blocked(
            "impl",
            1,
            "Write your handoff to $PATCHBAY_HANDOFF",
        )]);
    given::<Patch>(start_live(AGENT, "impl"))
        .when(turn_ended("impl", 1, check("impl", 1, "Done."), true))
        .then([
            written("impl", 1),
            done_at_stop(
                "impl",
                1,
                Some(Outcome::Success),
                Some(handoff_ref("impl", 1)),
            ),
        ]);
}

#[test]
fn route_reason_lists_both_sections_and_outcomes() {
    let when =
        given::<Patch>(start_live(ROUTE, "triage")).when(turn_ended("triage", 1, None, true));

    when.then([blocked(
        "triage",
        1,
        "Write your handoff to $PATCHBAY_HANDOFF; report one of: small, big",
    )]);
}

#[test]
fn invalid_handoff_is_still_written_to_the_log() {
    let when = given::<Patch>(start_live(GATED, "impl")).when(turn_ended(
        "impl",
        1,
        check("impl", 1, "# Title\nNo sections.\n"),
        false,
    ));

    // Logged so the person can read it, but no next step takes it.
    when.then([
        written("impl", 1),
        done_at_stop("impl", 1, None, None),
        no_report_ask(
            "impl",
            1,
            "run `p1/impl#1` stopped without a valid handoff: sections missing or empty: \
             What I did, Known gaps; the incomplete handoff is at \
             `/worktrees/rate-limit/.patchbay/handoffs/01-impl-r1.md`",
        ),
    ]);
}

#[test]
fn continue_after_no_report_resumes_the_session() {
    let mut no_report = start_live(GATED, "impl");
    no_report.extend([
        session_bound("impl", 1, session(1)),
        done_at_stop("impl", 1, None, None),
        no_report_ask("impl", 1, "no report"),
    ]);

    let when =
        given::<Patch>(no_report).when(answer(Some("Write the handoff"), Some(Action::Continue)));

    when.then([
        answered(Some("Write the handoff"), Some(Action::Continue)),
        answer_spawned("impl", 2, 2, None, Some(session(1))),
    ])
    .then_wants([PatchWant::Run {
        key: key("impl", 2),
        continuation: Some(Continuation::Resume(session(1))),
        message: Some("Write the handoff".to_string()),
    }]);
}

#[test]
fn continue_after_no_report_without_text_says_what_is_missing() {
    let mut no_report = start_live(GATED, "impl");
    no_report.extend([
        session_bound("impl", 1, session(1)),
        done_at_stop("impl", 1, None, None),
        no_report_ask("impl", 1, "no report"),
    ]);

    let when = given::<Patch>(no_report).when(answer(None, Some(Action::Continue)));

    when.then([
        answered(None, Some(Action::Continue)),
        answer_spawned("impl", 2, 2, None, Some(session(1))),
    ])
    .then_wants([PatchWant::Run {
        key: key("impl", 2),
        continuation: Some(Continuation::Resume(session(1))),
        message: Some(
            "Your handoff is missing: write it to $PATCHBAY_HANDOFF, then report.".to_string(),
        ),
    }]);
}

#[test]
fn report_on_a_run_that_isnt_live_is_rejected() {
    given::<Patch>(impl_pending())
        .when(report("impl", 1, Outcome::Fail))
        .then_err(PatchError::RunNotLive(key("impl", 1)));
    given::<Patch>(impl_exited(Some(session(1))))
        .when(report("impl", 1, Outcome::Fail))
        .then_err(PatchError::RunNotLive(key("impl", 1)));
    given::<Patch>(plan_done())
        .when(report("plan", 1, Outcome::Fail))
        .then_err(PatchError::RunAlreadyDone(key("plan", 1)));
    given::<Patch>(start_live(AGENT, "impl"))
        .when(report("impl", 2, Outcome::Fail))
        .then_err(PatchError::UnknownRun(key("impl", 2)));
    given::<Patch>([])
        .when(report("impl", 1, Outcome::Fail))
        .then_err(PatchError::NotOpened);
}

#[test]
fn turn_ended_on_a_left_terminal_changes_nothing() {
    given::<Patch>(impl_live_again())
        .when(turn_ended_in("impl", 1, terminal_id(), None, true))
        .then([]);
    given::<Patch>(impl_live_again())
        .when(turn_ended_in("impl", 1, third_terminal_id(), None, true))
        .then_err(PatchError::WrongTerminal(third_terminal_id()));
}

#[test]
fn turn_ended_on_a_run_that_isnt_live_is_rejected() {
    given::<Patch>(impl_pending())
        .when(turn_ended("impl", 1, None, true))
        .then_err(PatchError::RunNotLive(key("impl", 1)));
    given::<Patch>(impl_exited(Some(session(1))))
        .when(turn_ended_in("impl", 1, other_terminal_id(), None, true))
        .then_err(PatchError::RunNotLive(key("impl", 1)));
    given::<Patch>(plan_done())
        .when(turn_ended_in("plan", 1, other_terminal_id(), None, true))
        .then_err(PatchError::RunAlreadyDone(key("plan", 1)));
    given::<Patch>(plan_done())
        .when(report("plan", 1, Outcome::Fail))
        .then_err(PatchError::RunAlreadyDone(key("plan", 1)));
}

#[test]
fn an_interactive_terminal_stays_open_after_its_run_is_done() {
    // The run is done; its terminal is still open, and its exit changes nothing.
    let mut done_in_terminal = start_live(GATED, "impl");
    done_in_terminal.extend([
        written("impl", 1),
        done_at_stop(
            "impl",
            1,
            Some(Outcome::Success),
            Some(handoff_ref("impl", 1)),
        ),
    ]);

    given::<Patch>(done_in_terminal.clone())
        .when(turn_ended("impl", 1, check("impl", 1, FILLED), true))
        .then([]);
    given::<Patch>(done_in_terminal.clone())
        .when(exited_without_outcome("impl", 1, terminal_id()))
        .then([]);
    given::<Patch>(done_in_terminal)
        .when(turn_ended_in(
            "impl",
            1,
            other_terminal_id(),
            check("impl", 1, FILLED),
            true,
        ))
        .then_err(PatchError::RunAlreadyDone(key("impl", 1)));
}

#[cfg(unix)]
#[test]
fn handoff_path_that_isnt_utf8_is_rejected() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let path = PathBuf::from(OsStr::from_bytes(b"/worktrees/\xff.md"));
    let check = HandoffCheck {
        path: path.clone(),
        sha: handoff_sha(),
        text: FILLED.to_string(),
    };

    given::<Patch>(start_live(GATED, "impl"))
        .when(turn_ended("impl", 1, Some(check), true))
        .then_err(PatchError::HandoffPathNotUtf8(path.clone()));
    given::<Patch>(start_live(SHELL, "tc"))
        .when(PatchCommand::TerminalExited {
            reason: None,
            exit: None,
            key: key("tc", 1),
            terminal: terminal_id(),
            outcome: Some(Outcome::Success),
            handoff: Some(HandoffRef {
                path: path.clone(),
                sha: handoff_sha(),
            }),
            restore_point: None,
            ask: ask_id(),
            now: at(3),
        })
        .then_err(PatchError::HandoffPathNotUtf8(path));
}

#[test]
fn replay_of_the_handoff_gate_equals_live_state() {
    let commands = [
        open(ROUTE),
        workdir_ready(),
        terminal_started("triage", 1, terminal_id()),
        turn_ended("triage", 1, None, true),
        report("triage", 1, small()),
        turn_ended("triage", 1, None, true),
        turn_ended("triage", 1, check("triage", 1, "## Notes\nSmall.\n"), true),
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
    assert_eq!(wants_but_conductor(&replayed), wants_but_conductor(&live));
    assert_eq!(wants_but_conductor(&live), [run_want("small", 1)]);
}

// Follow up, Close and Reopen (#163).

fn workflow_named(id: &str, text: &str) -> ValidWorkflow {
    let id = WorkflowId::new(id).unwrap();
    Workflow::from_toml(id, text).unwrap().validate().unwrap()
}

fn phase(n: u32) -> PhaseNumber {
    PhaseNumber::new(std::num::NonZeroU32::new(n).unwrap())
}

/// Run `id#n` in phase `s`.
fn key_in(s: u32, id: &str, n: u32) -> RunKey {
    RunKey::graph(phase(s), step(id), run(n))
}

/// Follow up into `text` read as workflow `id`.
fn follow_up(id: &str, text: &str) -> Option<Action> {
    Some(Action::FollowUp {
        driver: Driver::Workflow(Box::new(workflow_named(id, text))),
    })
}

fn close(resolution: Resolution, cleanup: Cleanup) -> Option<Action> {
    Some(Action::Close {
        resolution,
        cleanup,
    })
}

fn phase_ended(n: u32) -> PatchEvent {
    PatchEvent::PhaseEnded {
        phase: phase(n),
        answer: Some(ask_id()),
        at: at(6),
    }
}

/// Phase `n` of `text` read as workflow `id`, started by the answer at second 6.
fn phase_started(n: u32, id: &str, text: &str, origin: Origin, input: Option<&str>) -> PatchEvent {
    let workflow = workflow_named(id, text);
    PatchEvent::PhaseStarted {
        phase: phase(n),
        driver: Driver::Workflow(Box::new(workflow)),
        origin,
        input: input.map(str::to_string),
        at: at(6),
    }
}

/// The first run of phase `s`'s start step `id`, spawned by the answer.
fn phase_spawned(s: u32, id: &str, seq: u32) -> PatchEvent {
    PatchEvent::RunSpawned {
        key: key_in(s, id, 1),
        parent: None,
        by: SpawnedBy::Answer {
            ask: Some(ask_id()),
        },
        seq,
        note: None,
        session: None,
        at: at(6),
    }
}

fn closed(resolution: Resolution, cleanup: Cleanup) -> PatchEvent {
    PatchEvent::PatchClosed {
        resolution,
        cleanup,
        by: By::Person,
        reason: CloseReason::Asked,
        at: at(6),
    }
}

fn reopen() -> PatchCommand {
    PatchCommand::Reopen {
        by: By::Person,
        ask: ask_id(),
        now: at(7),
    }
}

/// Reopened, carrying on in phase 1.
fn reopened() -> PatchEvent {
    PatchEvent::PatchReopened {
        phase: phase(1),
        by: By::Person,
        at: at(7),
    }
}

/// The `next` ask Reopen opens about `run`.
fn reopen_ask(run: Option<RunKey>) -> PatchEvent {
    PatchEvent::AskOpened {
        ask: ask_id(),
        kind: AskKind::Next,
        run,
        why: Some(Why::Reopened),
        text: "the patch was reopened".to_string(),
        choices: vec![],
        at: at(7),
    }
}

fn workdir_removed() -> PatchCommand {
    PatchCommand::WorkdirRemoved { now: at(8) }
}

fn removed() -> PatchEvent {
    PatchEvent::WorkdirRemoved { at: at(8) }
}

/// `history`, then a person's Close of the open `next` ask with `cleanup`.
fn closed_with(mut history: Vec<PatchEvent>, cleanup: Cleanup) -> Vec<PatchEvent> {
    history.extend([
        answered(None, close(Resolution::Done, cleanup)),
        phase_ended(1),
        closed(Resolution::Done, cleanup),
    ]);
    history
}

/// Run `id#n` done with `success` and a valid handoff, at second 3.
fn done_with_handoff(id: &str, n: u32) -> PatchEvent {
    PatchEvent::RunDone {
        key: key(id, n),
        outcome: Some(Outcome::Success),
        handoff: Some(handoff_ref(id, n)),
        restore_point: Some(restore_point()),
        at: at(3),
    }
}

/// `impl_capped`, with plan#1 and impl#2 done with valid handoffs.
fn capped_with_handoffs() -> Vec<PatchEvent> {
    impl_capped()
        .into_iter()
        .map(|event| {
            if event == done("plan", 1, Outcome::Success) {
                done_with_handoff("plan", 1)
            } else if event == done("impl", 2, Outcome::Success) {
                done_with_handoff("impl", 2)
            } else {
                event
            }
        })
        .collect()
}

/// `history` after `count` more phases of AGENT, each a Follow up by a
/// person into workflow `ids[i]`, whose impl#1 ended with `success`.
fn followed_up_into(mut history: Vec<PatchEvent>, ids: &[&str]) -> Vec<PatchEvent> {
    for id in ids {
        let state = fold(&history);
        let answer = answer(None, follow_up(id, AGENT));
        let events = Patch::decide(&state, &answer).unwrap();
        history.extend(events);
        let state = fold(&history);
        let PatchEvent::RunSpawned { key, .. } = history.last().unwrap().clone() else {
            panic!("the Follow up spawned no run");
        };
        let s = state.phase.as_ref().unwrap().number;
        history.extend([
            PatchEvent::TerminalStarted {
                key: key.clone(),
                terminal: terminal_id(),
                restore_point: None,
                at: at(2),
            },
            PatchEvent::RunDone {
                key: key.clone(),
                outcome: Some(Outcome::Success),
                handoff: None,
                restore_point: None,
                at: at(3),
            },
            PatchEvent::AskOpened {
                ask: ask_id(),
                kind: AskKind::Next,
                run: Some(RunKey::graph(s, step("impl"), run(1))),
                why: Some(Why::Ended(Outcome::Success)),
                text: "ended".to_string(),
                choices: vec![],
                at: at(3),
            },
        ]);
    }
    history
}

#[test]
fn follow_up_ends_phase_and_starts_another_with_fresh_caps() {
    let when =
        given::<Patch>(capped_with_handoffs()).when(answer(Some("t"), follow_up("agent", AGENT)));

    // impl had both its runs in p1; in p2 it gets #1 again.
    when.then([
        answered(Some("t"), follow_up("agent", AGENT)),
        phase_ended(1),
        phase_started(
            2,
            "agent",
            AGENT,
            Origin::Handoff {
                run: key("impl", 2),
            },
            Some("t"),
        ),
        phase_spawned(2, "impl", 6),
    ])
    .then_wants([PatchWant::Run {
        key: key_in(2, "impl", 1),
        continuation: None,
        message: Some("t".to_string()),
    }]);
}

#[test]
fn follow_up_records_the_workflows_id_in_its_answer() {
    let events = Patch::decide(
        &fold(&plan_failed()),
        &answer(None, follow_up("ship", AGENT)),
    )
    .unwrap();

    let PatchEvent::Answered { action, .. } = &events[0] else {
        panic!("expected Answered first, got {events:?}");
    };
    assert_eq!(
        *action,
        Some(ActionTaken::FollowUp {
            driver: DriverKind::Workflow(WorkflowId::new("ship").unwrap())
        })
    );
}

#[test]
fn cleanup_is_wanted_at_close() {
    let when =
        given::<Patch>(plan_failed()).when(answer(None, close(Resolution::Done, Cleanup::Delete)));

    when.then([
        answered(None, close(Resolution::Done, Cleanup::Delete)),
        phase_ended(1),
        closed(Resolution::Done, Cleanup::Delete),
    ])
    .then_wants([PatchWant::Cleanup]);
    let state = fold(&closed_with(plan_failed(), Cleanup::Delete));
    assert_eq!(state.status(), Some(PatchStatus::Closed));
    given::<Patch>(plan_failed())
        .when(answer(None, close(Resolution::Done, Cleanup::Keep)))
        .then([
            answered(None, close(Resolution::Done, Cleanup::Keep)),
            phase_ended(1),
            closed(Resolution::Done, Cleanup::Keep),
        ])
        .then_wants([]);
}

#[test]
fn reopen_then_close_ends_the_resumed_phase_again() {
    let mut history = closed_with(impl_ended(), Cleanup::Keep);
    history.extend([reopened(), reopen_ask(Some(key("impl", 1)))]);

    given::<Patch>(history)
        .when(answer(None, close(Resolution::Done, Cleanup::Keep)))
        .then([
            answered(None, close(Resolution::Done, Cleanup::Keep)),
            phase_ended(1),
            closed(Resolution::Done, Cleanup::Keep),
        ]);
}

#[test]
fn reopen_after_close_keep() {
    let closed = closed_with(impl_ended(), Cleanup::Keep);
    let mut reopened_history = closed.clone();
    reopened_history.extend([reopened(), reopen_ask(Some(key("impl", 1)))]);

    given::<Patch>(closed)
        .when(reopen())
        .then([reopened(), reopen_ask(Some(key("impl", 1)))])
        .then_wants([PatchWant::Ask { ask: ask_id() }]);
    assert_eq!(
        fold(&reopened_history).status(),
        Some(PatchStatus::NeedsYou)
    );
    given::<Patch>(reopened_history)
        .when(answer(Some("More"), Some(Action::Continue)))
        .then([
            answered(Some("More"), Some(Action::Continue)),
            answer_spawned("impl", 2, 2, None, Some(session(1))),
        ])
        .then_wants([PatchWant::Run {
            key: key("impl", 2),
            continuation: Some(Continuation::Resume(session(1))),
            message: Some("More".to_string()),
        }]);
}

#[test]
fn follow_up_starts_from_the_brief_when_no_handoff_exists() {
    let when = given::<Patch>(plan_failed()).when(answer(None, follow_up("ship", AGENT)));

    when.then([
        answered(None, follow_up("ship", AGENT)),
        phase_ended(1),
        phase_started(2, "ship", AGENT, Origin::Brief, None),
        phase_spawned(2, "impl", 2),
    ])
    .then_wants([PatchWant::Run {
        key: key_in(2, "impl", 1),
        continuation: None,
        message: None,
    }]);
}

#[test]
fn follow_up_leaves_an_exited_run_done() {
    given::<Patch>(impl_exited(Some(session(1))))
        .when(answer(None, follow_up("ship", AGENT)))
        .then([
            answered(None, follow_up("ship", AGENT)),
            left_done("impl", 1),
            phase_ended(1),
            phase_started(2, "ship", AGENT, Origin::Brief, None),
            phase_spawned(2, "impl", 2),
        ]);
    given::<Patch>(impl_exited(Some(session(1))))
        .when(answer(None, close(Resolution::Dropped, Cleanup::Keep)))
        .then([
            answered(None, close(Resolution::Dropped, Cleanup::Keep)),
            left_done("impl", 1),
            phase_ended(1),
            closed(Resolution::Dropped, Cleanup::Keep),
        ])
        .then_wants([]);
}

#[test]
fn follow_up_into_a_shell_start_step_with_text_is_rejected() {
    let when =
        given::<Patch>(plan_failed()).when(answer(Some("Faster"), follow_up("checks", SHELL)));

    when.then_err(PatchError::TextOnShellStep(key_in(2, "tc", 1)));
}

#[test]
fn follow_up_into_a_workflow_with_a_fanout_step_is_unsupported() {
    let when = given::<Patch>(plan_failed()).when(answer(None, follow_up("fanout", FANOUT)));

    when.then_err(PatchError::UnsupportedStep(StepKind::Fanout));
}

#[test]
fn automatic_follow_up_refused_past_max_phases() {
    // Phase 1 ran `test`, whose max_phases is 1 by default.
    let by_patchbay = |history: Vec<PatchEvent>, text: &str| {
        given::<Patch>(history).when(answer_by(None, follow_up("test", text), By::Patchbay))
    };
    let twice = format!("max_phases = 2\n{AGENT}");

    by_patchbay(plan_failed(), AGENT).then_err(PatchError::PhaseCapNeedsPerson(
        DriverKind::Workflow(WorkflowId::new("test").unwrap()),
    ));
    given::<Patch>(plan_failed())
        .when(answer(None, follow_up("test", AGENT)))
        .then([
            answered(None, follow_up("test", AGENT)),
            phase_ended(1),
            phase_started(2, "test", AGENT, Origin::Brief, None),
            phase_spawned(2, "impl", 2),
        ]);
    let accepted = Patch::decide(
        &fold(&plan_failed()),
        &answer_by(None, follow_up("test", &twice), By::Patchbay),
    )
    .unwrap();
    let PatchEvent::PhaseStarted { phase: started, .. } = &accepted[2] else {
        panic!("expected PhaseStarted third, got {accepted:?}");
    };
    assert_eq!(*started, phase(2));
    let second = followed_up_into(plan_failed(), &["test"]);
    by_patchbay(second, &twice).then_err(PatchError::PhaseCapNeedsPerson(DriverKind::Workflow(
        WorkflowId::new("test").unwrap(),
    )));
}

#[test]
fn automatic_follow_up_refused_past_ten_phases() {
    let ids = ["w2", "w3", "w4", "w5", "w6", "w7", "w8", "w9", "w10"];
    let ten = followed_up_into(plan_failed(), &ids);
    assert_eq!(fold(&ten).phase.as_ref().unwrap().number, phase(10));

    given::<Patch>(ten.clone())
        .when(answer_by(None, follow_up("w11", AGENT), By::Patchbay))
        .then_err(PatchError::PatchPhaseCapNeedsPerson);
    let events = Patch::decide(&fold(&ten), &answer(None, follow_up("w11", AGENT))).unwrap();
    assert!(
        events.contains(&PatchEvent::PhaseEnded {
            phase: phase(10),
            answer: Some(ask_id()),
            at: at(6),
        }),
        "{events:?}"
    );
}

#[test]
fn phase_counts_survive_reopen() {
    // `test` ran in p1; Close, Reopen, then Patchbay follows up into it.
    let mut history = closed_with(plan_failed(), Cleanup::Keep);
    history.extend([reopened(), reopen_ask(Some(key("plan", 1)))]);

    given::<Patch>(history)
        .when(answer_by(None, follow_up("test", AGENT), By::Patchbay))
        .then_err(PatchError::PhaseCapNeedsPerson(DriverKind::Workflow(
            WorkflowId::new("test").unwrap(),
        )));
}

#[test]
fn reopen_after_close_with_delete_is_refused() {
    let history = closed_with(plan_failed(), Cleanup::Delete);

    given::<Patch>(history)
        .when(reopen())
        .then_err(PatchError::Deleted);
}

#[test]
fn reopen_after_workdir_removed_is_rejected() {
    let mut history = closed_with(plan_failed(), Cleanup::Delete);

    given::<Patch>(history.clone())
        .when(workdir_removed())
        .then([removed()])
        .then_wants([]);
    history.push(removed());
    given::<Patch>(history.clone())
        .when(reopen())
        .then_err(PatchError::WorkdirRemoved);
    given::<Patch>(history)
        .when(workdir_removed())
        .then_err(PatchError::WorkdirRemoved);
}

#[test]
fn a_kept_workdir_can_be_removed_later_and_then_the_patch_cannot_reopen() {
    let mut history = closed_with(plan_failed(), Cleanup::Keep);

    given::<Patch>(history.clone())
        .when(workdir_removed())
        .then([removed()])
        .then_wants([]);
    history.push(removed());
    given::<Patch>(history)
        .when(reopen())
        .then_err(PatchError::WorkdirRemoved);
}

#[test]
fn workdir_removed_on_an_open_patch_is_rejected() {
    given::<Patch>(plan_failed())
        .when(workdir_removed())
        .then_err(PatchError::PatchNotClosed);
    given::<Patch>([])
        .when(workdir_removed())
        .then_err(PatchError::NotOpened);
}

#[test]
fn reopen_on_an_open_patch_is_rejected() {
    given::<Patch>(plan_failed())
        .when(reopen())
        .then_err(PatchError::PatchNotClosed);
    given::<Patch>([])
        .when(reopen())
        .then_err(PatchError::NotOpened);
}

#[test]
fn reopen_at_an_ask_about_no_run_opens_one_about_no_run() {
    // The workdir couldn't be made, so no run was ever spawned.
    let mut history = opened(AGENT);
    history.push(PatchEvent::AskOpened {
        ask: ask_id(),
        kind: AskKind::Next,
        run: None,
        why: Some(Why::Failed(WantKind::Workdir)),
        text: "the workdir couldn't be made".to_string(),
        choices: vec![],
        at: at(1),
    });
    let history = closed_with(history, Cleanup::Keep);

    given::<Patch>(history)
        .when(reopen())
        .then([reopened(), reopen_ask(None)]);
}

#[test]
fn follow_up_before_workdir_ready_keeps_its_text() {
    // The workdir couldn't be made, so no run was ever spawned.
    let mut history = opened(AGENT);
    history.push(PatchEvent::AskOpened {
        ask: ask_id(),
        kind: AskKind::Next,
        run: None,
        why: Some(Why::Failed(WantKind::Workdir)),
        text: "the workdir couldn't be made".to_string(),
        choices: vec![],
        at: at(1),
    });
    let followed_up = [
        answered(Some("t"), follow_up("agent", AGENT)),
        phase_ended(1),
        phase_started(2, "agent", AGENT, Origin::Brief, Some("t")),
    ];

    given::<Patch>(history.clone())
        .when(answer(Some("t"), follow_up("agent", AGENT)))
        .then(followed_up.clone());
    history.extend(followed_up);
    given::<Patch>(history)
        .when(workdir_ready())
        .then([
            workdir_was_ready(),
            PatchEvent::RunSpawned {
                key: key_in(2, "impl", 1),
                parent: None,
                by: SpawnedBy::Graph,
                seq: 1,
                note: Some("t".to_string()),
                session: None,
                at: at(1),
            },
        ])
        .then_wants([PatchWant::Run {
            key: key_in(2, "impl", 1),
            continuation: None,
            message: Some("t".to_string()),
        }]);
}

fn reopen_by(by: By) -> PatchCommand {
    PatchCommand::Reopen {
        by,
        ask: ask_id(),
        now: at(7),
    }
}

/// `history`, closed, then reopened by `by` and closed again.
fn reopened_and_closed(mut history: Vec<PatchEvent>, by: By) -> Vec<PatchEvent> {
    history.extend(Patch::decide(&fold(&history), &reopen_by(by)).unwrap());
    closed_with(history, Cleanup::Keep)
}

#[test]
fn automatic_reopen_refused_after_three() {
    let mut history = closed_with(impl_ended(), Cleanup::Keep);
    for _ in 0..3 {
        history = reopened_and_closed(history, By::Patchbay);
    }

    given::<Patch>(history.clone())
        .when(reopen_by(By::Patchbay))
        .then_err(PatchError::ReopenCapNeedsPerson);
    given::<Patch>(history)
        .when(reopen())
        .then([reopened(), reopen_ask(Some(key("impl", 1)))]);
}

#[test]
fn person_reopens_dont_count_toward_the_automatic_cap() {
    let mut history = closed_with(impl_ended(), Cleanup::Keep);
    for _ in 0..5 {
        history = reopened_and_closed(history, By::Person);
    }
    for _ in 0..2 {
        history = reopened_and_closed(history, By::Patchbay);
    }

    let reopened_by_patchbay = PatchEvent::PatchReopened {
        phase: phase(1),
        by: By::Patchbay,
        at: at(7),
    };
    given::<Patch>(history)
        .when(reopen_by(By::Patchbay))
        .then([reopened_by_patchbay, reopen_ask(Some(key("impl", 1)))]);
}

#[test]
fn closed_patch_rejects_commands() {
    // impl#1 exited in terminal 3 and was left done by the Close.
    let history = closed_with(impl_exited(Some(session(1))), Cleanup::Keep);
    let rejected = [
        answer(Some("Go on"), Some(Action::Continue)),
        report("impl", 1, Outcome::Success),
        turn_ended_in(
            "impl",
            1,
            other_terminal_id(),
            check("impl", 1, FILLED),
            true,
        ),
        terminal_started("impl", 1, other_terminal_id()),
        session_started("impl", 1, session(2)),
        interrupt("impl", 1, By::Person),
        exited_without_outcome("impl", 1, other_terminal_id()),
        workdir_ready(),
    ];

    for command in rejected {
        given::<Patch>(history.clone())
            .when(command)
            .then_err(PatchError::PatchClosed);
    }
    given::<Patch>(history.clone())
        .when(open(AGENT))
        .then_err(PatchError::AlreadyOpened);
    // A late turn end or exit from the terminal impl#1 had before changes
    // nothing.
    given::<Patch>(history.clone())
        .when(turn_ended("impl", 1, check("impl", 1, FILLED), true))
        .then([]);
    given::<Patch>(history)
        .when(exited_without_outcome("impl", 1, terminal_id()))
        .then([]);
}

#[test]
fn close_by_patchbay_is_allowed() {
    let when = given::<Patch>(plan_failed()).when(answer_by(
        None,
        close(Resolution::Dropped, Cleanup::Delete),
        By::Patchbay,
    ));

    when.then([
        answered_by(
            None,
            close(Resolution::Dropped, Cleanup::Delete),
            By::Patchbay,
        ),
        phase_ended(1),
        PatchEvent::PatchClosed {
            resolution: Resolution::Dropped,
            cleanup: Cleanup::Delete,
            by: By::Patchbay,
            reason: CloseReason::Asked,
            at: at(6),
        },
    ])
    .then_wants([PatchWant::Cleanup]);
}

#[test]
fn close_and_follow_up_fit_only_a_next_ask() {
    let mut question = start_live(AGENT, "impl");
    question.push(PatchEvent::AskOpened {
        ask: ask_id(),
        kind: AskKind::Question,
        run: Some(key("impl", 1)),
        why: None,
        text: "Which database?".to_string(),
        choices: vec![],
        at: at(2),
    });

    for action in [
        follow_up("ship", AGENT),
        close(Resolution::Done, Cleanup::Keep),
    ] {
        given::<Patch>(question.clone())
            .when(answer(Some("SQLite"), action))
            .then_err(PatchError::AnswerDoesntFit(ask_id()));
    }
}

#[test]
fn replay_of_follow_up_close_and_reopen_equals_live_state() {
    let mut log = capped_with_handoffs();
    let mut live = fold(&log);
    let commands = [
        answer(Some("t"), follow_up("agent", AGENT)),
        terminal_started_in(2, "impl"),
        PatchCommand::TerminalExited {
            reason: None,
            exit: None,
            key: key_in(2, "impl", 1),
            terminal: terminal_id(),
            outcome: Some(Outcome::Fail),
            handoff: None,
            restore_point: None,
            ask: ask_id(),
            now: at(3),
        },
        answer(None, close(Resolution::Done, Cleanup::Keep)),
        reopen(),
        answer(None, close(Resolution::Dropped, Cleanup::Delete)),
        workdir_removed(),
    ];
    for command in commands {
        let events = Patch::decide(&live, &command).unwrap();
        live = events.iter().fold(live, Patch::evolve);
        log.extend(events);
    }

    let replayed = fold(&log);

    assert_eq!(replayed, live);
    assert_eq!(replayed.status(), Some(PatchStatus::Closed));
    assert_eq!(wants_but_conductor(&replayed), []);
}

fn terminal_started_in(s: u32, id: &str) -> PatchCommand {
    PatchCommand::TerminalStarted {
        key: key_in(s, id, 1),
        terminal: terminal_id(),
        restore_point: None,
        now: at(2),
    }
}

// Reviewing a run (#142).

/// impl is reviewed by a person, then goes on to tc. Edge 0: impl→tc.
const REVIEWED: &str = r#"
name = "reviewed"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
review = { by = "human" }

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"

[[edge]]
from = "impl"
to = "tc"
"#;

/// REVIEWED, but Changes continues impl's run only once.
const ONE_ROUND: &str = r#"
name = "one-round"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
review = { by = "human", rounds = 1 }

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"

[[edge]]
from = "impl"
to = "tc"
"#;

/// REVIEWED, but impl has a single run per phase.
const REVIEWED_ONCE: &str = r#"
name = "reviewed-once"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
max_runs = 1
review = { by = "human" }

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"

[[edge]]
from = "impl"
to = "tc"
"#;

/// impl, reviewed over the whole phase, goes back to plan on `changes`.
/// Edges: 0 impl→tc, 1 impl→plan on changes.
const CHANGES_EDGE: &str = r#"
name = "changes-edge"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
review = { by = "human", scope = "phase" }

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"

[[step]]
id = "plan"
kind = "agent"
harness = "claude-code"

[[edge]]
from = "impl"
to = "tc"

[[edge]]
from = "impl"
to = "plan"
on = "changes"
"#;

/// A reviewed shell step that sends its work to fix on `changes`. Edge 0:
/// tc→fix on changes.
const REVIEWED_SHELL: &str = r#"
name = "reviewed-shell"
start = "tc"

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"
review = { by = "human" }

[[step]]
id = "fix"
kind = "agent"
harness = "claude-code"

[[edge]]
from = "tc"
to = "fix"
on = "changes"
"#;

/// The `next` ask an answer to a review opens, when its run routes into one.
fn later_ask_id() -> AskId {
    AskId::from_uuid(Uuid::from_u128(6))
}

fn changes(fresh: bool) -> ReviewAnswer {
    ReviewAnswer::Changes { fresh }
}

/// `by` answers the review ask `ask_id()` through `via`, at second 6.
fn review_answer(review: ReviewAnswer, text: Option<&str>, by: By, via: Via) -> PatchCommand {
    PatchCommand::Answer {
        ask: ask_id(),
        choice: None,
        text: text.map(str::to_string),
        action: None,
        review: Some(review),
        next: later_ask_id(),
        by,
        via,
        now: at(6),
    }
}

fn review_answered(review: ReviewAnswer, text: Option<&str>, by: By, via: Via) -> PatchEvent {
    PatchEvent::Answered {
        ask: Some(ask_id()),
        choice: None,
        text: text.map(str::to_string),
        action: None,
        review: Some(review),
        by,
        via,
        at: at(6),
    }
}

/// A person approves through the app.
fn approve() -> PatchCommand {
    review_answer(ReviewAnswer::Approve, None, By::Person, Via::App)
}

fn approved() -> PatchEvent {
    review_answered(ReviewAnswer::Approve, None, By::Person, Via::App)
}

/// A person asks for changes through the app, with `text` as the comments.
fn ask_changes(fresh: bool, text: &str) -> PatchCommand {
    review_answer(changes(fresh), Some(text), By::Person, Via::App)
}

fn changes_asked(fresh: bool, text: &str) -> PatchEvent {
    review_answered(changes(fresh), Some(text), By::Person, Via::App)
}

/// Run `id#n`'s turn ended with a valid handoff, at second 4.
fn valid_stop(id: &str, n: u32) -> PatchCommand {
    turn_ended(id, n, check(id, n, FILLED), true)
}

/// Run `id#n` waits for review, on `outcome` and its handoff, from second 4.
fn review_requested(id: &str, n: u32, outcome: Outcome, scope: ReviewScope) -> PatchEvent {
    PatchEvent::ReviewRequested {
        key: key(id, n),
        outcome,
        handoff: Some(handoff_ref(id, n)),
        restore_point: Some(restore_point()),
        scope,
        at: at(4),
    }
}

/// The review ask about run `id#n`, opened at `second`.
fn review_ask(id: &str, n: u32, text: &str, second: i64) -> PatchEvent {
    PatchEvent::AskOpened {
        ask: ask_id(),
        kind: AskKind::Review,
        run: Some(key(id, n)),
        why: None,
        text: text.to_string(),
        choices: vec![],
        at: at(second),
    }
}

/// The review ask about impl#1's own diff, at second 4.
fn impl_review_ask() -> PatchEvent {
    review_ask("impl", 1, "review `p1/impl#1`: its diff", 4)
}

/// Run `id#n` is done at second 6 with what its review held.
fn reviewed_done(id: &str, n: u32, outcome: Option<Outcome>) -> PatchEvent {
    PatchEvent::RunDone {
        key: key(id, n),
        outcome,
        handoff: Some(handoff_ref(id, n)),
        restore_point: Some(restore_point()),
        at: at(6),
    }
}

fn taken_at_answer(id: &str, n: u32, edge: u32, outcome: Outcome) -> PatchEvent {
    PatchEvent::EdgeTaken {
        from: key(id, n),
        edge: EdgeId::new(edge),
        outcome,
        at: at(6),
    }
}

fn spawned_at_answer(id: &str, n: u32, seq: u32) -> PatchEvent {
    spawned(id, n, seq, 6)
}

/// `text`'s impl#1, live in `terminal_id()` on session 1, passed its stop
/// with `outcome` and waits for review.
fn impl_reviewing_on(text: &str, outcome: Outcome) -> Vec<PatchEvent> {
    let mut history = start_live(text, "impl");
    history.push(session_bound("impl", 1, session(1)));
    if outcome != Outcome::Success {
        history.push(reported("impl", 1, outcome.clone()));
    }
    history.extend([
        written("impl", 1),
        review_requested("impl", 1, outcome, ReviewScope::Run),
        impl_review_ask(),
    ]);
    history
}

fn impl_reviewing(text: &str) -> Vec<PatchEvent> {
    impl_reviewing_on(text, Outcome::Success)
}

/// Decides `cmd` on `history`, appends the events and returns them.
fn act(history: &mut Vec<PatchEvent>, cmd: PatchCommand) -> Vec<PatchEvent> {
    let events = match Patch::decide(&fold(history), &cmd) {
        Ok(events) => events,
        Err(error) => panic!("{cmd:?} was rejected: {error:?}"),
    };
    history.extend(events.clone());
    events
}

/// impl#1 continued with the comments: the daemon types them into its
/// open terminal, and its next turn ends with a valid handoff.
fn back_to_review(history: &mut Vec<PatchEvent>) -> Vec<PatchEvent> {
    act(history, terminal_started("impl", 1, terminal_id()));
    act(history, valid_stop("impl", 1))
}

#[test]
fn reviewed_run_waits_for_approval() {
    let mut history = start_live(REVIEWED, "impl");
    history.push(session_bound("impl", 1, session(1)));

    let when = given::<Patch>(history.clone()).when(valid_stop("impl", 1));

    when.then([
        written("impl", 1),
        review_requested("impl", 1, Outcome::Success, ReviewScope::Run),
        impl_review_ask(),
    ])
    .then_wants([run_want("impl", 1), PatchWant::Ask { ask: ask_id() }]);
    history.extend([
        written("impl", 1),
        review_requested("impl", 1, Outcome::Success, ReviewScope::Run),
        impl_review_ask(),
    ]);
    assert_eq!(fold(&history).status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn approve_finishes_with_the_runs_outcome() {
    let failed = given::<Patch>(impl_reviewing_on(REVIEWED, Outcome::Fail)).when(approve());
    let succeeded = given::<Patch>(impl_reviewing(REVIEWED)).when(approve());

    failed
        .then([
            approved(),
            reviewed_done("impl", 1, Some(Outcome::Fail)),
            PatchEvent::AskOpened {
                ask: later_ask_id(),
                kind: AskKind::Next,
                run: Some(key("impl", 1)),
                why: Some(Why::Ended(Outcome::Fail)),
                text: "run `p1/impl#1` ended with `fail`".to_string(),
                choices: vec![],
                at: at(6),
            },
        ])
        .then_wants([PatchWant::Ask {
            ask: later_ask_id(),
        }]);
    succeeded
        .then([
            approved(),
            reviewed_done("impl", 1, Some(Outcome::Success)),
            taken_at_answer("impl", 1, 0, Outcome::Success),
            spawned_at_answer("tc", 1, 2),
        ])
        .then_wants([run_want("tc", 1)]);
}

#[test]
fn changes_continues_same_run_with_comments() {
    let mut history = impl_reviewing(REVIEWED);

    let events = act(&mut history, ask_changes(false, "rename X"));

    assert_eq!(
        events,
        [
            changes_asked(false, "rename X"),
            continued("impl", 1, Some("rename X")),
        ]
    );
    given::<Patch>(history.clone()).then_wants([resume_want(
        "impl",
        1,
        Some(session(1)),
        Some("rename X"),
    )]);
    assert_eq!(
        back_to_review(&mut history),
        [
            written("impl", 1),
            review_requested("impl", 1, Outcome::Success, ReviewScope::Run),
            impl_review_ask(),
        ]
    );
}

#[test]
fn rounds_used_up_end_the_run_with_changes() {
    let mut history = impl_reviewing(ONE_ROUND);
    act(&mut history, ask_changes(false, "rename X"));
    back_to_review(&mut history);

    let when = given::<Patch>(history).when(ask_changes(false, "and Y"));

    when.then([
        changes_asked(false, "and Y"),
        reviewed_done("impl", 1, Some(Outcome::Changes)),
        PatchEvent::AskOpened {
            ask: later_ask_id(),
            kind: AskKind::Next,
            run: Some(key("impl", 1)),
            why: Some(Why::Ended(Outcome::Changes)),
            text: "run `p1/impl#1` ended with `changes`".to_string(),
            choices: vec![],
            at: at(6),
        },
    ]);
}

#[test]
fn changes_edge_routes_instead_of_continuing() {
    let mut history = start_live(CHANGES_EDGE, "impl");
    history.push(session_bound("impl", 1, session(1)));
    let review = act(&mut history, valid_stop("impl", 1));

    for fresh in [false, true] {
        let when = given::<Patch>(history.clone()).when(ask_changes(fresh, "too big"));

        when.then([
            changes_asked(fresh, "too big"),
            reviewed_done("impl", 1, Some(Outcome::Changes)),
            taken_at_answer("impl", 1, 1, Outcome::Changes),
            spawned_at_answer("plan", 1, 2),
        ])
        .then_wants([run_want("plan", 1)]);
    }
    assert_eq!(
        review,
        [
            written("impl", 1),
            review_requested("impl", 1, Outcome::Success, ReviewScope::Phase),
            review_ask("impl", 1, "review `p1/impl#1`: the phase's diff", 4),
        ]
    );
}

#[test]
fn reviewed_shell_step_changes_ends_with_changes() {
    let mut history = start_live(REVIEWED_SHELL, "tc");

    let exit = act(&mut history, terminal_exited("tc", 1, Outcome::Success));

    assert_eq!(
        exit,
        [
            PatchEvent::ReviewRequested {
                key: key("tc", 1),
                outcome: Outcome::Success,
                handoff: None,
                restore_point: Some(restore_point()),
                scope: ReviewScope::Run,
                at: at(3),
            },
            review_ask("tc", 1, "review `p1/tc#1`: its diff", 3),
            PatchEvent::RunExited {
                exit: None,
                key: key("tc", 1),
                restore_point: Some(restore_point()),
                at: at(3),
            },
        ]
    );
    for fresh in [false, true] {
        let when = given::<Patch>(history.clone()).when(ask_changes(fresh, "flaky"));

        when.then([
            changes_asked(fresh, "flaky"),
            PatchEvent::RunDone {
                key: key("tc", 1),
                outcome: Some(Outcome::Changes),
                handoff: None,
                restore_point: Some(restore_point()),
                at: at(6),
            },
            taken_at_answer("tc", 1, 0, Outcome::Changes),
            spawned_at_answer("fix", 1, 2),
        ])
        .then_wants([run_want("fix", 1)]);
    }
}

#[test]
fn review_without_rounds_continues_until_approved() {
    let mut history = impl_reviewing(REVIEWED);

    for round in 0..5 {
        let text = format!("round {round}");
        let events = act(&mut history, ask_changes(false, &text));
        let review = back_to_review(&mut history);

        assert_eq!(
            events,
            [
                changes_asked(false, &text),
                continued("impl", 1, Some(&text)),
            ]
        );
        assert!(
            matches!(review[1], PatchEvent::ReviewRequested { .. }),
            "{review:?}"
        );
    }
    given::<Patch>(history).when(approve()).then([
        approved(),
        reviewed_done("impl", 1, Some(Outcome::Success)),
        taken_at_answer("impl", 1, 0, Outcome::Success),
        spawned_at_answer("tc", 1, 2),
    ]);
}

#[test]
fn changes_fresh_starts_a_new_run_with_the_comments() {
    let at_cap = impl_reviewing(REVIEWED_ONCE);

    let when = given::<Patch>(impl_reviewing(REVIEWED)).when(ask_changes(true, "start over"));

    when.then([
        changes_asked(true, "start over"),
        PatchEvent::RunDone {
            key: key("impl", 1),
            outcome: None,
            handoff: None,
            restore_point: Some(restore_point()),
            at: at(6),
        },
        answer_spawned("impl", 2, 2, Some("start over"), None),
    ])
    .then_wants([resume_want("impl", 2, None, Some("start over"))]);
    given::<Patch>(at_cap.clone())
        .when(review_answer(
            changes(true),
            Some("start over"),
            By::Patchbay,
            Via::Mcp,
        ))
        .then_err(PatchError::CapNeedsPerson(step("impl")));
    let by_person = Patch::decide(&fold(&at_cap), &ask_changes(true, "start over"));
    assert!(by_person.is_ok(), "{by_person:?}");
}

#[test]
fn typed_changes_keep_the_run_live() {
    let mut history = impl_reviewing(REVIEWED);

    let typed = act(
        &mut history,
        review_answer(changes(false), Some("rename X"), By::Person, Via::Terminal),
    );

    assert_eq!(
        typed,
        [
            review_answered(changes(false), Some("rename X"), By::Person, Via::Terminal),
            continued("impl", 1, None),
        ]
    );
    given::<Patch>(history.clone()).then_wants([run_want("impl", 1)]);
    assert_eq!(
        act(&mut history, valid_stop("impl", 1)),
        [
            written("impl", 1),
            review_requested("impl", 1, Outcome::Success, ReviewScope::Run),
            impl_review_ask(),
        ]
    );
}

#[test]
fn exit_while_reviewing_keeps_the_review() {
    let mut history = impl_reviewing(REVIEWED);

    let exit = act(
        &mut history,
        exited_without_outcome("impl", 1, terminal_id()),
    );

    assert_eq!(exit, [run_exited("impl", 1)]);
    given::<Patch>(history.clone()).then_wants([PatchWant::Ask { ask: ask_id() }]);
    given::<Patch>(history.clone()).when(approve()).then([
        approved(),
        reviewed_done("impl", 1, Some(Outcome::Success)),
        taken_at_answer("impl", 1, 0, Outcome::Success),
        spawned_at_answer("tc", 1, 2),
    ]);
    given::<Patch>(history)
        .when(ask_changes(false, "rename X"))
        .then([
            changes_asked(false, "rename X"),
            continued("impl", 1, Some("rename X")),
        ])
        .then_wants([resume_want("impl", 1, Some(session(1)), Some("rename X"))]);
}

#[test]
fn late_stop_refreshes_the_review() {
    let newer = HandoffSha::new("7d793037a0760186574b0282f2f435e7");
    let mut history = impl_reviewing(REVIEWED);
    let blocked_late = given::<Patch>(history.clone()).when(turn_ended("impl", 1, None, true));
    let mut late = check("impl", 1, FILLED);
    if let Some(check) = late.as_mut() {
        check.sha = newer.clone();
    }
    let newer_ref = HandoffRef {
        path: handoff_file("impl", 1),
        sha: newer,
    };

    let refreshed = act(&mut history, turn_ended("impl", 1, late, true));

    assert_eq!(
        refreshed,
        [
            PatchEvent::HandoffWritten {
                key: key("impl", 1),
                path: handoff_file("impl", 1),
                sha: newer_ref.sha.clone(),
                at: at(4),
            },
            PatchEvent::ReviewRequested {
                key: key("impl", 1),
                outcome: Outcome::Success,
                handoff: Some(newer_ref.clone()),
                restore_point: Some(restore_point()),
                scope: ReviewScope::Run,
                at: at(4),
            },
        ]
    );
    given::<Patch>(history).when(approve()).then([
        approved(),
        PatchEvent::RunDone {
            key: key("impl", 1),
            outcome: Some(Outcome::Success),
            handoff: Some(newer_ref),
            restore_point: Some(restore_point()),
            at: at(6),
        },
        taken_at_answer("impl", 1, 0, Outcome::Success),
        spawned_at_answer("tc", 1, 2),
    ]);
    blocked_late
        .then([blocked(
            "impl",
            1,
            "Write your handoff to $PATCHBAY_HANDOFF",
        )])
        .then_wants([run_want("impl", 1), PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn automatic_changes_past_three_need_a_person() {
    let by_patchbay =
        |text: &str| review_answer(changes(false), Some(text), By::Patchbay, Via::Mcp);
    let mut history = impl_reviewing(REVIEWED);
    for round in 0..3 {
        act(&mut history, by_patchbay(&format!("round {round}")));
        back_to_review(&mut history);
    }

    let fourth = given::<Patch>(history.clone()).when(by_patchbay("round 3"));

    fourth.then_err(PatchError::ReviewNeedsPerson(key("impl", 1)));
    given::<Patch>(history.clone())
        .then_wants([run_want("impl", 1), PatchWant::Ask { ask: ask_id() }]);
    given::<Patch>(history)
        .when(ask_changes(false, "round 3"))
        .then([
            changes_asked(false, "round 3"),
            continued("impl", 1, Some("round 3")),
        ]);
}

#[test]
fn late_stop_that_cant_block_keeps_the_review() {
    let when = given::<Patch>(impl_reviewing(REVIEWED)).when(turn_ended("impl", 1, None, false));

    when.then([])
        .then_wants([run_want("impl", 1), PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn review_answer_must_fit_its_ask() {
    let reviewing = impl_reviewing(REVIEWED);
    let with_action = PatchCommand::Answer {
        ask: ask_id(),
        choice: None,
        text: Some("Go on".to_string()),
        action: Some(Action::Continue),
        review: None,
        next: later_ask_id(),
        by: By::Person,
        via: Via::App,
        now: at(6),
    };
    let text_alone = answer(Some("Looks good"), None);
    let changes_without_text = review_answer(changes(false), None, By::Person, Via::App);
    let review_on_next = review_answer(ReviewAnswer::Approve, Some("ok"), By::Person, Via::App);

    for cmd in [with_action, text_alone, changes_without_text] {
        given::<Patch>(reviewing.clone())
            .when(cmd)
            .then_err(PatchError::AnswerDoesntFit(ask_id()));
    }
    given::<Patch>(impl_exited(Some(session(1))))
        .when(review_on_next)
        .then_err(PatchError::AnswerDoesntFit(ask_id()));
}

#[test]
fn replay_of_a_review_equals_live_state() {
    let mut history = impl_reviewing(REVIEWED);
    act(&mut history, ask_changes(false, "rename X"));
    back_to_review(&mut history);
    act(
        &mut history,
        exited_without_outcome("impl", 1, terminal_id()),
    );
    let mut live = fold(&history);
    for event in act(&mut history, approve()) {
        live = Patch::evolve(live, &event);
    }

    let replayed = fold(&history);

    assert_eq!(replayed, live);
    assert_eq!(wants_but_conductor(&replayed), [run_want("tc", 1)]);
}

proptest! {
    /// With no person answering, Changes on a review are bounded (D43): at
    /// most 3 continue a run, and fresh runs stop at the step's cap.
    #[test]
    fn automatic_changes_are_bounded(fresh in proptest::collection::vec(any::<bool>(), 20)) {
        let mut history = impl_reviewing(REVIEWED);
        let mut reviewing = key("impl", 1);
        let mut accepted = 0;
        let mut refused = None;

        for fresh in fresh {
            let cmd = review_answer(changes(fresh), Some("again"), By::Patchbay, Via::Mcp);
            let events = match Patch::decide(&fold(&history), &cmd) {
                Ok(events) => events,
                Err(error) => {
                    refused = Some(error);
                    break;
                }
            };
            accepted += 1;
            history.extend(events);
            let segment = reviewing.path.last().unwrap().clone();
            let run_now = if fresh { segment.n.next() } else { segment.n };
            reviewing = RunKey::graph(PhaseNumber::FIRST, segment.step.clone(), run_now);
            let state = fold(&history);
            let started = PatchCommand::TerminalStarted {
                key: reviewing.clone(),
                terminal: terminal_id(),
                restore_point: Some(restore_point()),
                now: at(2),
            };
            history.extend(Patch::decide(&state, &started).unwrap());
            let bound = PatchCommand::SessionStarted {
                key: reviewing.clone(),
                session: session(1),
                harness: HarnessId::ClaudeCode,
                version: "2.1.0".to_string(),
                cwd: path(),
                now: at(2),
            };
            history.extend(Patch::decide(&fold(&history), &bound).unwrap());
            let stop = PatchCommand::TurnEnded {
                key: reviewing.clone(),
                terminal: terminal_id(),
                handoff: check("impl", 1, FILLED),
                can_block: true,
                restore_point: Some(restore_point()),
                ask: ask_id(),
                now: at(4),
            };
            history.extend(Patch::decide(&fold(&history), &stop).unwrap());
        }

        prop_assert!(accepted <= 3 * 3 + 2, "{accepted} automatic Changes");
        prop_assert!(
            matches!(
                refused,
                Some(PatchError::ReviewNeedsPerson(_) | PatchError::CapNeedsPerson(_))
            ),
            "{refused:?}"
        );
    }
}

// qa (#142): reviewing a run, attacked.

/// REVIEWED, but Changes continues impl's run twice.
const TWO_ROUNDS: &str = r#"
name = "two-rounds"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
review = { by = "human", rounds = 2 }

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"

[[edge]]
from = "impl"
to = "tc"
"#;

fn ended_after_review(id: &str, n: u32, outcome: Outcome) -> PatchEvent {
    let text = format!("run `{}` ended with `{outcome}`", key(id, n));
    PatchEvent::AskOpened {
        ask: later_ask_id(),
        kind: AskKind::Next,
        run: Some(key(id, n)),
        why: Some(Why::Ended(outcome)),
        text,
        choices: vec![],
        at: at(6),
    }
}

#[test]
fn qa_changes_resumed_in_a_new_terminal_leaves_the_open_one() {
    let mut history = impl_reviewing(REVIEWED);
    act(&mut history, ask_changes(false, "rename X"));

    let resumed = act(
        &mut history,
        terminal_started("impl", 1, other_terminal_id()),
    );

    assert_eq!(resumed, [live_in("impl", 1, other_terminal_id())]);
    given::<Patch>(history.clone())
        .when(exited_without_outcome("impl", 1, terminal_id()))
        .then([]);
    given::<Patch>(history.clone())
        .when(turn_ended_in(
            "impl",
            1,
            terminal_id(),
            check("impl", 1, FILLED),
            true,
        ))
        .then([]);
    given::<Patch>(history.clone())
        .when(terminal_started("impl", 1, terminal_id()))
        .then([]);
    assert_eq!(
        act(
            &mut history,
            turn_ended_in(
                "impl",
                1,
                other_terminal_id(),
                check("impl", 1, FILLED),
                true
            )
        ),
        [
            written("impl", 1),
            review_requested("impl", 1, Outcome::Success, ReviewScope::Run),
            impl_review_ask(),
        ]
    );
}

#[test]
fn qa_open_terminal_exiting_before_the_resume_keeps_the_comments() {
    let mut history = impl_reviewing(REVIEWED);
    act(&mut history, ask_changes(false, "rename X"));

    let exit = act(
        &mut history,
        exited_without_outcome("impl", 1, terminal_id()),
    );

    assert_eq!(exit, []);
    given::<Patch>(history.clone()).then_wants([resume_want(
        "impl",
        1,
        Some(session(1)),
        Some("rename X"),
    )]);
    assert_eq!(fold(&history).status(), Some(PatchStatus::Running));
    act(
        &mut history,
        terminal_started("impl", 1, other_terminal_id()),
    );
    given::<Patch>(history).then_wants([run_want("impl", 1)]);
}

#[test]
fn qa_two_rounds_end_the_run_on_the_third_changes() {
    let mut history = impl_reviewing(TWO_ROUNDS);
    for round in 0..2 {
        let text = format!("round {round}");
        assert_eq!(
            act(&mut history, ask_changes(false, &text)),
            [
                changes_asked(false, &text),
                continued("impl", 1, Some(&text))
            ]
        );
        back_to_review(&mut history);
    }

    let third = given::<Patch>(history).when(ask_changes(false, "round 2"));

    third.then([
        changes_asked(false, "round 2"),
        reviewed_done("impl", 1, Some(Outcome::Changes)),
        ended_after_review("impl", 1, Outcome::Changes),
    ]);
}

#[test]
fn qa_a_fresh_run_starts_its_rounds_over() {
    let mut history = impl_reviewing(ONE_ROUND);
    act(&mut history, ask_changes(false, "rename X"));
    back_to_review(&mut history);
    act(&mut history, ask_changes(true, "start over"));
    act(&mut history, terminal_started("impl", 2, terminal_id()));
    act(&mut history, session_started("impl", 2, session(2)));
    act(&mut history, valid_stop("impl", 2));

    let first_of_impl_2 = given::<Patch>(history).when(ask_changes(false, "again"));

    first_of_impl_2.then([
        changes_asked(false, "again"),
        continued("impl", 2, Some("again")),
    ]);
}

#[test]
fn qa_typed_changes_count_as_rounds() {
    let typed = || review_answer(changes(false), Some("typed"), By::Person, Via::Terminal);
    let mut history = impl_reviewing(ONE_ROUND);
    act(&mut history, typed());
    act(&mut history, valid_stop("impl", 1));

    let second = act(&mut history, typed());

    assert_eq!(
        second,
        [
            review_answered(changes(false), Some("typed"), By::Person, Via::Terminal),
            reviewed_done("impl", 1, Some(Outcome::Changes)),
            ended_after_review("impl", 1, Outcome::Changes),
        ]
    );
    given::<Patch>(history)
        .when(turn_ended("impl", 1, check("impl", 1, FILLED), true))
        .then([]);
}

#[test]
fn qa_headless_exit_after_the_stop_refreshes_the_review_and_exits() {
    let mut history = impl_reviewing(REVIEWED);
    let exit = PatchCommand::TerminalExited {
        reason: None,
        exit: None,
        key: key("impl", 1),
        terminal: terminal_id(),
        outcome: Some(Outcome::Success),
        handoff: Some(handoff_ref("impl", 1)),
        restore_point: Some(restore_point()),
        ask: later_ask_id(),
        now: at(4),
    };

    let exited = act(&mut history, exit);

    assert_eq!(
        exited,
        [
            written("impl", 1),
            review_requested("impl", 1, Outcome::Success, ReviewScope::Run),
            PatchEvent::RunExited {
                exit: None,
                key: key("impl", 1),
                restore_point: Some(restore_point()),
                at: at(4),
            },
        ]
    );
    given::<Patch>(history.clone()).then_wants([PatchWant::Ask { ask: ask_id() }]);
    assert_eq!(fold(&history).status(), Some(PatchStatus::NeedsYou));
    given::<Patch>(history)
        .when(ask_changes(false, "rename X"))
        .then([
            changes_asked(false, "rename X"),
            continued("impl", 1, Some("rename X")),
        ])
        .then_wants([resume_want("impl", 1, Some(session(1)), Some("rename X"))]);
}

#[test]
fn qa_a_report_after_the_stop_changes_what_approve_finishes_with() {
    let mut history = impl_reviewing(REVIEWED);
    act(&mut history, report("impl", 1, Outcome::Fail));
    let refreshed = act(&mut history, valid_stop("impl", 1));
    assert_eq!(
        refreshed,
        [
            written("impl", 1),
            review_requested("impl", 1, Outcome::Fail, ReviewScope::Run),
        ]
    );

    let approved_fail = given::<Patch>(history).when(approve());

    approved_fail.then([
        approved(),
        reviewed_done("impl", 1, Some(Outcome::Fail)),
        ended_after_review("impl", 1, Outcome::Fail),
    ]);
}

#[test]
fn qa_reviewed_shell_step_that_fails_waits_and_approve_routes_fail() {
    let mut history = start_live(REVIEWED_SHELL, "tc");
    let exited = act(&mut history, terminal_exited("tc", 1, Outcome::Fail));
    assert_eq!(
        exited,
        [
            PatchEvent::ReviewRequested {
                key: key("tc", 1),
                outcome: Outcome::Fail,
                handoff: None,
                restore_point: Some(restore_point()),
                scope: ReviewScope::Run,
                at: at(3),
            },
            review_ask("tc", 1, "review `p1/tc#1`: its diff", 3),
            PatchEvent::RunExited {
                exit: None,
                key: key("tc", 1),
                restore_point: Some(restore_point()),
                at: at(3),
            },
        ]
    );
    given::<Patch>(history.clone()).then_wants([PatchWant::Ask { ask: ask_id() }]);

    let approved_fail = given::<Patch>(history).when(approve());

    approved_fail.then([
        approved(),
        PatchEvent::RunDone {
            key: key("tc", 1),
            outcome: Some(Outcome::Fail),
            handoff: None,
            restore_point: Some(restore_point()),
            at: at(6),
        },
        ended_after_review("tc", 1, Outcome::Fail),
    ]);
}

#[test]
fn qa_changes_fresh_after_an_exit_spawns_the_next_run() {
    let mut history = impl_reviewing(REVIEWED);
    act(
        &mut history,
        exited_without_outcome("impl", 1, terminal_id()),
    );

    let fresh = act(&mut history, ask_changes(true, "start over"));

    assert_eq!(fresh.len(), 3, "{fresh:?}");
    assert_eq!(fresh[0], changes_asked(true, "start over"));
    assert!(
        matches!(&fresh[1], PatchEvent::RunDone { key: done, outcome: None, .. } if *done == key("impl", 1)),
        "{fresh:?}"
    );
    assert!(
        matches!(&fresh[2], PatchEvent::RunSpawned { key: spawned, note: Some(note), session: None, .. }
            if *spawned == key("impl", 2) && note == "start over"),
        "{fresh:?}"
    );
    given::<Patch>(history.clone()).then_wants([PatchWant::Run {
        key: key("impl", 2),
        continuation: None,
        message: Some("start over".to_string()),
    }]);
    assert_eq!(fold(&history).status(), Some(PatchStatus::Running));
}

#[test]
fn qa_a_review_answered_twice_is_rejected() {
    let mut history = impl_reviewing(REVIEWED);
    act(&mut history, approve());

    given::<Patch>(history.clone())
        .when(approve())
        .then_err(PatchError::AskNotOpen(ask_id()));
    given::<Patch>(history)
        .when(ask_changes(false, "late"))
        .then_err(PatchError::AskNotOpen(ask_id()));
}

#[test]
fn qa_a_review_ask_stays_open_across_blocked_late_stops() {
    let mut history = impl_reviewing(REVIEWED);
    for _ in 0..5 {
        act(&mut history, turn_ended("impl", 1, None, true));
    }

    let state = fold(&history);

    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
    given::<Patch>(history.clone())
        .then_wants([run_want("impl", 1), PatchWant::Ask { ask: ask_id() }]);
    given::<Patch>(history).when(approve()).then([
        approved(),
        reviewed_done("impl", 1, Some(Outcome::Success)),
        taken_at_answer("impl", 1, 0, Outcome::Success),
        spawned_at_answer("tc", 1, 2),
    ]);
}

#[test]
fn qa_changes_then_an_invalid_stop_past_its_blocks_opens_no_report() {
    let mut history = impl_reviewing(REVIEWED);
    act(&mut history, ask_changes(false, "rename X"));
    act(&mut history, terminal_started("impl", 1, terminal_id()));

    let gave_up = act(&mut history, turn_ended("impl", 1, None, false));

    assert!(
        gave_up
            .iter()
            .any(|event| matches!(event, PatchEvent::RunDone { outcome: None, .. })),
        "{gave_up:?}"
    );
    assert!(
        gave_up.iter().any(|event| matches!(
            event,
            PatchEvent::AskOpened {
                kind: AskKind::Next,
                why: Some(Why::NoReport),
                ..
            }
        )),
        "{gave_up:?}"
    );
}

#[test]
fn qa_review_scope_phase_names_the_phases_diff() {
    let mut history = start_live(CHANGES_EDGE, "impl");
    history.push(session_bound("impl", 1, session(1)));

    let stop = act(&mut history, valid_stop("impl", 1));

    assert_eq!(
        stop[2],
        review_ask("impl", 1, "review `p1/impl#1`: the phase's diff", 4)
    );
}

#[test]
fn qa_replay_of_changes_resumed_elsewhere_equals_live_state() {
    let mut history = impl_reviewing(ONE_ROUND);
    act(&mut history, ask_changes(false, "rename X"));
    act(
        &mut history,
        terminal_started("impl", 1, other_terminal_id()),
    );
    act(
        &mut history,
        exited_without_outcome("impl", 1, terminal_id()),
    );
    let mut live = fold(&history);
    for event in act(
        &mut history,
        turn_ended_in(
            "impl",
            1,
            other_terminal_id(),
            check("impl", 1, FILLED),
            true,
        ),
    ) {
        live = Patch::evolve(live, &event);
    }
    for event in act(&mut history, ask_changes(false, "again")) {
        live = Patch::evolve(live, &event);
    }

    let replayed = fold(&history);

    assert_eq!(replayed, live);
    assert_eq!(
        wants_but_conductor(&replayed),
        [PatchWant::Ask {
            ask: later_ask_id()
        }]
    );
}

// No workdir environment (#182): the first run starts on WorkdirReady; a
// workdir that can't be made opens a `next` ask, and every action but Close
// on it retries the workdir, 3 times automatically.

const WORKDIR_ERROR: &str = "branch already checked out";

fn effect_failed(want: WantKind) -> PatchCommand {
    PatchCommand::EffectFailed {
        want,
        error: WORKDIR_ERROR.to_string(),
        ask: ask_id(),
        now: at(2),
    }
}

/// `EffectFailed` for the workdir, and the `next` ask it opens.
fn workdir_failed_events() -> [PatchEvent; 2] {
    [
        PatchEvent::EffectFailed {
            want: WantKind::Workdir,
            error: WORKDIR_ERROR.to_string(),
            at: at(2),
        },
        PatchEvent::AskOpened {
            ask: ask_id(),
            kind: AskKind::Next,
            run: None,
            why: Some(Why::Failed(WantKind::Workdir)),
            text: format!("the workdir couldn't be made: {WORKDIR_ERROR}"),
            choices: vec![],
            at: at(2),
        },
    ]
}

/// Opened on `text`; its workdir failed once and the `failed(workdir)` ask is open.
fn workdir_failed(text: &str) -> Vec<PatchEvent> {
    let mut history = opened(text);
    history.extend(workdir_failed_events());
    history
}

/// `history` after 3 automatic Continues on its `failed(workdir)` ask, each
/// failing again.
fn retried_three_times(mut history: Vec<PatchEvent>) -> Vec<PatchEvent> {
    for _ in 0..3 {
        history.push(answered_by(None, continue_(), By::Patchbay));
        history.extend(workdir_failed_events());
    }
    history
}

fn continue_() -> Option<Action> {
    Some(Action::Continue)
}

/// Decides `command` on `history`, folds the events and returns the history.
fn decided(mut history: Vec<PatchEvent>, command: &PatchCommand) -> Vec<PatchEvent> {
    let events = Patch::decide(&fold(&history), command).unwrap();
    history.extend(events);
    history
}

#[test]
fn workdir_ready_spawns_the_start_step() {
    given::<Patch>([])
        .when(open(AGENT))
        .then(opened(AGENT))
        .then_wants([PatchWant::Workdir]);

    let when = given::<Patch>(opened(AGENT)).when(workdir_ready());

    when.then([workdir_was_ready(), spawned("impl", 1, 1, 1)])
        .then_wants([run_want("impl", 1)]);
}

#[test]
fn failed_workdir_opens_a_next_ask_and_retries() {
    let when = given::<Patch>(opened(AGENT)).when(effect_failed(WantKind::Workdir));

    when.then(workdir_failed_events())
        .then_wants([PatchWant::Ask { ask: ask_id() }]);
    // The daemon has nothing to report while the want is held back.
    given::<Patch>(workdir_failed(AGENT))
        .when(effect_failed(WantKind::Workdir))
        .then_err(PatchError::NotWanted(WantKind::Workdir));
    given::<Patch>(workdir_failed(AGENT))
        .when(workdir_ready())
        .then_err(PatchError::NotWanted(WantKind::Workdir));
    for action in [continue_(), rerun()] {
        given::<Patch>(workdir_failed(AGENT))
            .when(answer(None, action.clone()))
            .then([answered(None, action.clone())])
            .then_wants([PatchWant::Workdir]);

        let mut history = workdir_failed(AGENT);
        history.push(answered(None, action));
        given::<Patch>(history)
            .when(workdir_ready())
            .then([workdir_was_ready(), spawned("impl", 1, 1, 1)]);
    }
}

#[test]
fn go_to_step_on_a_failed_workdir_retries_and_starts_that_step() {
    let when = given::<Patch>(workdir_failed(FEATURE)).when(answer(Some("t"), go_to("impl")));

    when.then([answered(Some("t"), go_to("impl"))])
        .then_wants([PatchWant::Workdir]);

    let mut history = workdir_failed(FEATURE);
    history.push(answered(Some("t"), go_to("impl")));
    given::<Patch>(history)
        .when(workdir_ready())
        .then([
            workdir_was_ready(),
            PatchEvent::RunSpawned {
                key: key("impl", 1),
                parent: None,
                by: SpawnedBy::Answer {
                    ask: Some(ask_id()),
                },
                seq: 1,
                note: Some("t".to_string()),
                session: None,
                at: at(1),
            },
        ])
        .then_wants([PatchWant::Run {
            key: key("impl", 1),
            continuation: None,
            message: Some("t".to_string()),
        }]);

    // An agent's Go to step is an automatic retry.
    let by_agent = decided(
        workdir_failed(FEATURE),
        &answer_by(Some("t"), go_to("impl"), By::Patchbay),
    );
    assert_eq!(fold(&by_agent).automatic_retries, 1);
    let spent = retried_three_times(workdir_failed(FEATURE));
    given::<Patch>(spent.clone())
        .when(answer_by(Some("t"), go_to("impl"), By::Patchbay))
        .then_err(PatchError::RetryCapNeedsPerson);
    given::<Patch>(spent)
        .when(answer_by(Some("t"), go_to("impl"), By::Person))
        .then([answered_by(Some("t"), go_to("impl"), By::Person)])
        .then_wants([PatchWant::Workdir]);
}

/// `action` with text "t" on a `failed(workdir)` ask: the run `WorkdirReady`
/// spawns is the start step, "t" as its note.
fn held_text_is_the_first_runs_note(action: Option<Action>) {
    let mut history = workdir_failed(AGENT);
    history.push(answered(Some("t"), action.clone()));
    given::<Patch>(history)
        .when(workdir_ready())
        .then([
            workdir_was_ready(),
            PatchEvent::RunSpawned {
                key: key("impl", 1),
                parent: None,
                by: SpawnedBy::Answer {
                    ask: Some(ask_id()),
                },
                seq: 1,
                note: Some("t".to_string()),
                session: None,
                at: at(1),
            },
        ])
        .then_wants([PatchWant::Run {
            key: key("impl", 1),
            continuation: None,
            message: Some("t".to_string()),
        }]);

    // A shell start step has no use for a note.
    given::<Patch>(workdir_failed(SHELL))
        .when(answer(Some("t"), action))
        .then_err(PatchError::TextOnShellStep(key("tc", 1)));
}

#[test]
fn continue_with_text_on_a_failed_workdir_is_the_first_runs_note() {
    held_text_is_the_first_runs_note(continue_());
    // Text alone continues.
    held_text_is_the_first_runs_note(None);
}

#[test]
fn rerun_with_text_on_a_failed_workdir_is_the_first_runs_note() {
    held_text_is_the_first_runs_note(rerun());
}

#[test]
fn follow_up_on_a_failed_workdir_counts_as_a_retry() {
    let spent = retried_three_times(workdir_failed(AGENT));

    given::<Patch>(spent.clone())
        .when(answer_by(
            Some("t"),
            follow_up("agent", AGENT),
            By::Patchbay,
        ))
        .then_err(PatchError::RetryCapNeedsPerson);
    given::<Patch>(spent)
        .when(answer_by(Some("t"), follow_up("agent", AGENT), By::Person))
        .then([
            answered_by(Some("t"), follow_up("agent", AGENT), By::Person),
            phase_ended(1),
            phase_started(2, "agent", AGENT, Origin::Brief, Some("t")),
        ])
        .then_wants([PatchWant::Workdir]);

    let by_agent = decided(
        workdir_failed(AGENT),
        &answer_by(Some("t"), follow_up("agent", AGENT), By::Patchbay),
    );
    assert_eq!(fold(&by_agent).automatic_retries, 1);
}

#[test]
fn cleanup_wants_only_the_removal() {
    let when = given::<Patch>(workdir_failed(AGENT))
        .when(answer(None, close(Resolution::Dropped, Cleanup::Delete)));

    when.then([
        answered(None, close(Resolution::Dropped, Cleanup::Delete)),
        phase_ended(1),
        closed(Resolution::Dropped, Cleanup::Delete),
    ])
    .then_wants([PatchWant::Cleanup]);
}

#[test]
fn go_to_step_on_a_reopened_patch_without_a_workdir_retries_it() {
    // Closed before its workdir was ever made: the `reopened` ask holds the
    // workdir back and behaves like the `failed(workdir)` one.
    let mut history = closed_with(workdir_failed(FEATURE), Cleanup::Keep);
    history.extend([reopened(), reopen_ask(None)]);

    given::<Patch>(history.clone())
        .when(answer(Some("t"), go_to("impl")))
        .then([answered(Some("t"), go_to("impl"))])
        .then_wants([PatchWant::Workdir]);

    history.push(answered(Some("t"), go_to("impl")));
    let state = fold(&decided(history, &workdir_ready()));
    assert_eq!(state.runs.len(), 1);
    assert_eq!(state.runs[&key("impl", 1)].step, step("impl"));
}

#[test]
fn close_on_a_failed_workdir_is_no_retry() {
    let spent = retried_three_times(workdir_failed(AGENT));

    given::<Patch>(spent)
        .when(answer_by(
            None,
            close(Resolution::Dropped, Cleanup::Keep),
            By::Patchbay,
        ))
        .then([
            answered_by(
                None,
                close(Resolution::Dropped, Cleanup::Keep),
                By::Patchbay,
            ),
            phase_ended(1),
            PatchEvent::PatchClosed {
                resolution: Resolution::Dropped,
                cleanup: Cleanup::Keep,
                by: By::Patchbay,
                reason: CloseReason::Asked,
                at: at(6),
            },
        ]);
}

#[test]
fn a_later_answer_on_a_failed_workdir_replaces_an_earlier_go_to_step() {
    // Go to step, the workdir fails again, then Continue: the start step runs.
    let mut history = workdir_failed(FEATURE);
    history.push(answered(Some("t"), go_to("impl")));
    history.extend(workdir_failed_events());
    history.push(answered(None, continue_()));

    given::<Patch>(history)
        .when(workdir_ready())
        .then([workdir_was_ready(), spawned("plan", 1, 1, 1)]);
}

#[test]
fn go_to_step_on_a_failed_workdir_checks_its_step_now() {
    given::<Patch>(workdir_failed(FEATURE))
        .when(answer(Some("t"), go_to("tc")))
        .then_err(PatchError::TextOnShellStep(key("tc", 1)));
    given::<Patch>(workdir_failed(FEATURE))
        .when(answer(None, go_to("nope")))
        .then_err(PatchError::UnknownStep(step("nope")));
}

#[test]
fn automatic_retries_stop_after_three() {
    let mut history = workdir_failed(AGENT);
    // A person's retry, between automatic ones, doesn't count.
    for by in [By::Patchbay, By::Person, By::Patchbay, By::Patchbay] {
        given::<Patch>(history.clone())
            .when(answer_by(None, continue_(), by))
            .then([answered_by(None, continue_(), by)]);
        history.push(answered_by(None, continue_(), by));
        history.extend(workdir_failed_events());
    }

    given::<Patch>(history.clone())
        .when(answer_by(None, continue_(), By::Patchbay))
        .then_err(PatchError::RetryCapNeedsPerson);
    given::<Patch>(history)
        .when(answer_by(None, continue_(), By::Person))
        .then([answered_by(None, continue_(), By::Person)])
        .then_wants([PatchWant::Workdir]);
}

#[test]
fn a_failed_ask_is_rejected_for_now() {
    given::<Patch>(start_live(AGENT, "impl"))
        .when(effect_failed(WantKind::Ask))
        .then_err(PatchError::CantFail(WantKind::Ask));
}

#[test]
fn replay_from_json_keeps_the_retry_count() {
    let history = retried_three_times(workdir_failed(AGENT));
    let read: Vec<PatchEvent> = history
        .iter()
        .map(|event| PatchEvent::from_json(event.to_json()).unwrap())
        .collect();

    assert_eq!(read, history);
    given::<Patch>(read)
        .when(answer_by(None, continue_(), By::Patchbay))
        .then_err(PatchError::RetryCapNeedsPerson);
}

proptest! {
    /// Any walk of workdir reports, failures, answers of every action by a
    /// person or Patchbay, and reopens: at most one `next` ask is open
    /// (D38), an open patch always wants something (D43), no run starts
    /// before the workdir is ready, and at most 3 automatic retries are
    /// accepted.
    #[test]
    fn workdir_walk_keeps_its_invariants(picks in prop::collection::vec(any::<(u8, u8)>(), 1..60)) {
        let mut state = fold(&opened(FEATURE));
        for (i, (pick, how)) in picks.iter().enumerate() {
            let id = u128::try_from(i).unwrap() + 100;
            let fresh = AskId::from_uuid(Uuid::from_u128(id));
            let now = at(i64::try_from(i).unwrap() + 10);
            let by = if how / 8 % 2 == 0 { By::Person } else { By::Patchbay };
            let open_next = state.asks.iter().find(|open| open.kind == AskKind::Next).map(|open| open.ask);
            let command = match pick % 4 {
                0 => PatchCommand::WorkdirReady { path: path(), branch: branch(), base: Some(base()), now },
                1 => PatchCommand::EffectFailed {
                    want: WantKind::Workdir,
                    error: WORKDIR_ERROR.to_string(),
                    ask: fresh,
                    now,
                },
                2 => match open_next {
                    Some(ask) => PatchCommand::Answer {
                        ask,
                        choice: None,
                        text: None,
                        action: match how % 6 {
                            0 => continue_(),
                            1 => rerun(),
                            2 => Some(Action::Rerun { from_start: true }),
                            3 => follow_up("agent", AGENT),
                            4 => close(Resolution::Dropped, Cleanup::Keep),
                            _ => go_to("impl"),
                        },
                        review: None,
                        next: fresh,
                        by,
                        via: Via::App,
                        now,
                    },
                    None => continue,
                },
                _ => PatchCommand::Reopen { by, ask: fresh, now },
            };
            let retries_before = state.automatic_retries;
            if let Ok(events) = Patch::decide(&state, &command) {
                state = events.iter().fold(state, Patch::evolve);
                let next_asks = state.asks.iter().filter(|open| open.kind == AskKind::Next).count();
                prop_assert!(next_asks <= 1, "{} next asks after {:?}", next_asks, events);
                if state.closed.is_none() {
                    prop_assert!(!wants_but_conductor(&state).is_empty(), "an open patch wants nothing after {:?}", events);
                }
                prop_assert!(state.runs.is_empty() || state.workdir_ready, "a run before the workdir: {:?}", events);
                prop_assert!(state.automatic_retries <= 3);
                prop_assert!(state.automatic_retries <= retries_before + 1);
            }
        }
    }
}

// qa (#182): a Go to step held for the workdir, across later answers,
// Follow ups, closes and replay.

/// The run `WorkdirReady` spawns on `history`.
fn spawned_on_ready(history: Vec<PatchEvent>) -> PatchEvent {
    let events = Patch::decide(&fold(&history), &workdir_ready()).unwrap();
    assert_eq!(events[0], workdir_was_ready());
    events[1].clone()
}

#[test]
fn qa_follow_up_on_a_refailed_workdir_drops_an_earlier_go_to_step() {
    let mut history = workdir_failed(FEATURE);
    history.push(answered(Some("t"), go_to("impl")));
    history.extend(workdir_failed_events());
    history = decided(history, &answer(Some("x"), follow_up("agent", AGENT)));

    assert_eq!(
        spawned_on_ready(history),
        PatchEvent::RunSpawned {
            key: key_in(2, "impl", 1),
            parent: None,
            by: SpawnedBy::Graph,
            seq: 1,
            note: Some("x".to_string()),
            session: None,
            at: at(1),
        }
    );
}

#[test]
fn qa_go_to_step_after_a_follow_up_on_a_failed_workdir_starts_in_the_new_phase() {
    let mut history = decided(
        workdir_failed(FEATURE),
        &answer(None, follow_up("agent", AGENT)),
    );
    history.extend(workdir_failed_events());
    history = decided(history, &answer(Some("t"), go_to("impl")));

    assert_eq!(
        spawned_on_ready(history),
        PatchEvent::RunSpawned {
            key: key_in(2, "impl", 1),
            parent: None,
            by: SpawnedBy::Answer {
                ask: Some(ask_id()),
            },
            seq: 1,
            note: Some("t".to_string()),
            session: None,
            at: at(1),
        }
    );
}

#[test]
fn qa_go_to_step_after_a_follow_up_checks_the_new_phases_steps() {
    let mut history = decided(
        workdir_failed(FEATURE),
        &answer(None, follow_up("agent", AGENT)),
    );
    history.extend(workdir_failed_events());

    given::<Patch>(history)
        .when(answer(None, go_to("plan")))
        .then_err(PatchError::UnknownStep(step("plan")));
}

#[test]
fn qa_close_and_reopen_drop_a_pending_go_to_step() {
    let mut history = workdir_failed(FEATURE);
    history.push(answered(Some("t"), go_to("impl")));
    history.extend(workdir_failed_events());
    let mut history = closed_with(history, Cleanup::Keep);
    history.extend([reopened(), reopen_ask(None)]);
    history.push(answered(None, continue_()));

    assert_eq!(spawned_on_ready(history), spawned("plan", 1, 1, 1));
}

#[test]
fn qa_go_to_step_without_text_takes_no_earlier_retrys_text() {
    let mut history = workdir_failed(FEATURE);
    history.push(answered(Some("hello"), continue_()));
    history.extend(workdir_failed_events());
    history.push(answered(None, go_to("impl")));
    let history = decided(history, &workdir_ready());

    assert_eq!(
        wants_but_conductor(&fold(&history)),
        [PatchWant::Run {
            key: key("impl", 1),
            continuation: None,
            message: None,
        }]
    );
}

#[test]
fn qa_an_agents_go_to_step_on_a_reopened_patch_without_a_workdir_counts() {
    let mut history = closed_with(workdir_failed(FEATURE), Cleanup::Keep);
    history.extend([reopened(), reopen_ask(None)]);
    let history = decided(history, &answer_by(None, go_to("impl"), By::Patchbay));

    assert_eq!(fold(&history).automatic_retries, 1);
}

proptest! {
    /// Any walk of workdir reports, failures, answers of every action and
    /// reopens: the log, folded again or read back from JSON, gives the live
    /// state, and the run `WorkdirReady` spawns is the step the latest
    /// answer on the held ask went to (a Continue or Rerun with text goes to
    /// the start step, its text after the phase's input), with that
    /// answer's text as its note; else the
    /// phase's start step, with the phase's input.
    #[test]
    fn qa_held_go_to_step_walk_replays_and_spawns_the_latest_choice(
        picks in prop::collection::vec(any::<(u8, u8)>(), 1..60),
    ) {
        let mut history = opened(FEATURE);
        let mut live = fold(&history);
        let mut chosen: Option<(StepId, Option<String>)> = None;
        for (i, (pick, how)) in picks.iter().enumerate() {
            let id = u128::try_from(i).unwrap() + 100;
            let fresh = AskId::from_uuid(Uuid::from_u128(id));
            let now = at(i64::try_from(i).unwrap() + 10);
            let by = if how / 8 % 2 == 0 { By::Person } else { By::Patchbay };
            let held = live
                .asks
                .iter()
                .find(|open| open.holds.is_some())
                .map(|open| open.ask);
            let text = (how % 3 == 0).then(|| format!("note {i}"));
            let action = match how % 7 {
                0 => continue_(),
                1 => rerun(),
                2 => follow_up("feature", FEATURE),
                3 => close(Resolution::Dropped, Cleanup::Keep),
                4 => go_to("plan"),
                5 => go_to("tc"),
                _ => go_to("impl"),
            };
            let command = match pick % 4 {
                0 => PatchCommand::WorkdirReady { path: path(), branch: branch(), base: None, now },
                1 => PatchCommand::EffectFailed {
                    want: WantKind::Workdir,
                    error: WORKDIR_ERROR.to_string(),
                    ask: fresh,
                    now,
                },
                2 => match held {
                    Some(ask) => PatchCommand::Answer {
                        ask,
                        choice: None,
                        text: text.clone(),
                        action: action.clone(),
                        review: None,
                        next: fresh,
                        by,
                        via: Via::App,
                        now,
                    },
                    None => continue,
                },
                _ => PatchCommand::Reopen { by, ask: fresh, now },
            };
            let ready_before = live.workdir_ready;
            let Ok(events) = Patch::decide(&live, &command) else { continue };
            let start = live.phase.as_ref().unwrap().workflow.workflow().start.clone();
            if matches!(command, PatchCommand::Answer { .. }) {
                chosen = match &action {
                    Some(Action::GoToStep { step }) => Some((step.clone(), text.clone())),
                    Some(Action::Continue | Action::Rerun { .. }) if text.is_some() => {
                        let input = live.phase.as_ref().unwrap().input.clone();
                        let note = [input, text.clone()].into_iter().flatten();
                        Some((start.clone(), Some(note.collect::<Vec<_>>().join("\n\n"))))
                    }
                    _ => None,
                };
            }
            if !ready_before
                && let Some(PatchEvent::RunSpawned { key, note, .. }) = events
                    .iter()
                    .find(|event| matches!(event, PatchEvent::RunSpawned { .. }))
            {
                let input = live.phase.as_ref().unwrap().input.clone();
                let (step, expected_note) = chosen.clone().unwrap_or((start, input));
                prop_assert_eq!(&key.path.last().unwrap().step, &step);
                prop_assert_eq!(note, &expected_note);
            }
            history.extend(events.clone());
            live = events.iter().fold(live, Patch::evolve);
            prop_assert_eq!(&fold(&history), &live);
            let read: Vec<PatchEvent> = history
                .iter()
                .map(|event| PatchEvent::from_json(event.to_json()).unwrap())
                .collect();
            prop_assert_eq!(&fold(&read), &live);
        }
    }
}

// qa (#182, round 2): Continue or Rerun text on a held ask.

#[test]
fn qa_rerun_from_start_with_text_on_a_failed_workdir_wants_no_restore() {
    let from_start = Some(Action::Rerun { from_start: true });
    let history = decided(
        workdir_failed(AGENT),
        &answer(Some("t"), from_start.clone()),
    );
    assert_eq!(history.last(), Some(&answered(Some("t"), from_start)));
    let history = decided(history, &workdir_ready());

    assert_eq!(
        wants_but_conductor(&fold(&history)),
        [PatchWant::Run {
            key: key("impl", 1),
            continuation: None,
            message: Some("t".to_string()),
        }]
    );
}

#[test]
fn qa_continue_with_text_after_a_follow_up_is_the_new_phases_first_note() {
    let mut history = decided(
        workdir_failed(FEATURE),
        &answer(Some("x"), follow_up("agent", AGENT)),
    );
    history.extend(workdir_failed_events());
    history = decided(history, &answer(Some("t"), continue_()));

    assert_eq!(
        spawned_on_ready(history),
        PatchEvent::RunSpawned {
            key: key_in(2, "impl", 1),
            parent: None,
            by: SpawnedBy::Answer {
                ask: Some(ask_id()),
            },
            seq: 1,
            note: Some("x\n\nt".to_string()),
            session: None,
            at: at(1),
        }
    );
}

#[test]
fn qa_continue_without_text_after_a_held_text_drops_it() {
    let mut history = decided(workdir_failed(AGENT), &answer(Some("t"), continue_()));
    history.extend(workdir_failed_events());
    history = decided(history, &answer(None, continue_()));

    assert_eq!(spawned_on_ready(history), spawned("impl", 1, 1, 1));
}

#[test]
fn qa_agents_text_alone_past_the_retry_cap_needs_a_person() {
    let spent = retried_three_times(workdir_failed(AGENT));
    given::<Patch>(spent.clone())
        .when(answer_by(Some("t"), None, By::Patchbay))
        .then_err(PatchError::RetryCapNeedsPerson);
    given::<Patch>(spent)
        .when(answer(Some("t"), None))
        .then([answered(Some("t"), None)])
        .then_wants([PatchWant::Workdir]);
}

#[test]
fn qa_continue_with_text_on_a_reopened_patch_without_a_workdir_is_the_first_runs_note() {
    let history = closed_with(workdir_failed(AGENT), Cleanup::Keep);
    let mut history = history;
    history.extend([reopened(), reopen_ask(None)]);
    let history = decided(history, &answer(Some("t"), continue_()));

    let PatchEvent::RunSpawned {
        key: spawned_key,
        by,
        note,
        ..
    } = spawned_on_ready(history)
    else {
        panic!("WorkdirReady spawns a run");
    };
    assert_eq!(
        spawned_key.path.last().map(|s| s.step.clone()),
        Some(step("impl"))
    );
    assert_eq!(
        by,
        SpawnedBy::Answer {
            ask: Some(ask_id())
        }
    );
    assert_eq!(note, Some("t".to_string()));
}

// A Rerun from start whose restore fails (#192): a `next` ask, why
// `failed(restore)`, about the pending run, which holds its Restore and Run
// back.

const RESTORE_ERROR: &str = "checkout failed";

fn from_start() -> Option<Action> {
    Some(Action::Rerun { from_start: true })
}

fn restore_failed_command() -> PatchCommand {
    PatchCommand::EffectFailed {
        want: WantKind::Restore,
        error: RESTORE_ERROR.to_string(),
        ask: ask_id(),
        now: at(2),
    }
}

/// `EffectFailed` for impl#2's restore, and the `next` ask it opens.
fn restore_failed_events() -> [PatchEvent; 2] {
    [
        PatchEvent::EffectFailed {
            want: WantKind::Restore,
            error: RESTORE_ERROR.to_string(),
            at: at(2),
        },
        PatchEvent::AskOpened {
            ask: ask_id(),
            kind: AskKind::Next,
            run: Some(key("impl", 2)),
            why: Some(Why::Failed(WantKind::Restore)),
            text: format!(
                "{} didn't start: the workdir couldn't be restored to {}: {RESTORE_ERROR}",
                key("impl", 2),
                base().as_str()
            ),
            choices: vec![],
            at: at(2),
        },
    ]
}

/// impl#1 ended; a Rerun from start with `note` spawned impl#2, which wants
/// its Restore.
fn restore_pending(note: Option<&str>) -> Vec<PatchEvent> {
    let mut history = impl_ended();
    history.extend([
        answered(note, from_start()),
        answer_spawned("impl", 2, 2, note, None),
    ]);
    history
}

fn restore_failed(note: Option<&str>) -> Vec<PatchEvent> {
    let mut history = restore_pending(note);
    history.extend(restore_failed_events());
    history
}

fn restore_want(n: u32) -> PatchWant {
    PatchWant::Restore {
        key: key("impl", n),
        to: base(),
    }
}

#[test]
fn failed_restore_opens_next_ask() {
    let when = given::<Patch>(restore_pending(None)).when(restore_failed_command());

    when.then(restore_failed_events())
        .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn failed_restore_holds_the_run_back() {
    given::<Patch>(restore_failed(Some("again"))).then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn failed_restore_without_a_standing_restore_is_not_wanted() {
    for history in [impl_ended(), restore_failed(None)] {
        given::<Patch>(history)
            .when(restore_failed_command())
            .then_err(PatchError::NotWanted(WantKind::Restore));
    }
}

#[test]
fn failed_workdir_still_holds_only_the_workdir() {
    given::<Patch>(workdir_failed(AGENT)).then_wants([PatchWant::Ask { ask: ask_id() }]);
    given::<Patch>(workdir_failed(AGENT))
        .when(restore_failed_command())
        .then_err(PatchError::NotWanted(WantKind::Restore));
    given::<Patch>(restore_failed(None))
        .when(workdir_ready())
        .then_err(PatchError::WorkdirAlreadyReady);
}

#[test]
fn continue_on_failed_restore_retries_then_runs() {
    let mut retried = restore_failed(None);
    retried.push(answered(None, continue_()));

    given::<Patch>(restore_failed(None))
        .when(answer(None, continue_()))
        .then([answered(None, continue_())])
        .then_wants([restore_want(2), run_want("impl", 2)]);
    given::<Patch>(retried)
        .when(terminal_started("impl", 2, other_terminal_id()))
        .then([live_in("impl", 2, other_terminal_id())])
        .then_wants([run_want("impl", 2)]);
}

#[test]
fn continue_text_on_failed_restore_follows_the_note() {
    given::<Patch>(restore_failed(Some("smaller")))
        .when(answer(Some("go on"), continue_()))
        .then([answered(Some("go on"), continue_())])
        .then_wants([
            restore_want(2),
            resume_want("impl", 2, None, Some("smaller\n\ngo on")),
        ]);
    // Text alone continues; without a note it is the first message.
    given::<Patch>(restore_failed(None))
        .when(answer(Some("go on"), None))
        .then([answered(Some("go on"), None)])
        .then_wants([restore_want(2), resume_want("impl", 2, None, Some("go on"))]);
}

#[test]
fn rerun_without_from_start_skips_the_restore() {
    given::<Patch>(restore_failed(None))
        .when(answer(None, rerun()))
        .then([
            answered(None, rerun()),
            left_done("impl", 2),
            answer_spawned("impl", 3, 3, None, None),
        ])
        .then_wants([run_want("impl", 3)]);
}

#[test]
fn rerun_from_start_on_failed_restore_spawns_a_new_run_with_the_same_target() {
    given::<Patch>(restore_failed(None))
        .when(answer(Some("again"), from_start()))
        .then([
            answered(Some("again"), from_start()),
            left_done("impl", 2),
            answer_spawned("impl", 3, 3, Some("again"), None),
        ])
        .then_wants([restore_want(3), resume_want("impl", 3, None, Some("again"))]);
}

#[test]
fn close_on_failed_restore_leaves_no_pending_run() {
    let close = close(Resolution::Dropped, Cleanup::Keep);

    given::<Patch>(restore_failed(None))
        .when(answer(None, close.clone()))
        .then([
            answered(None, close),
            left_done("impl", 2),
            phase_ended(1),
            PatchEvent::PatchClosed {
                resolution: Resolution::Dropped,
                cleanup: Cleanup::Keep,
                by: By::Person,
                reason: CloseReason::Asked,
                at: at(6),
            },
        ]);
}

#[test]
fn go_to_step_on_failed_restore_leaves_the_pending_run_done() {
    given::<Patch>(restore_failed(None))
        .when(answer(Some("t"), go_to("impl")))
        .then([
            answered(Some("t"), go_to("impl")),
            left_done("impl", 2),
            answer_spawned("impl", 3, 3, Some("t"), None),
        ])
        .then_wants([resume_want("impl", 3, None, Some("t"))]);
}

#[test]
fn follow_up_on_failed_restore_leaves_the_pending_run_done() {
    let mut history = restore_failed(None);

    let events = act(&mut history, answer(None, follow_up("agent", AGENT)));

    assert_eq!(events[1..3], [left_done("impl", 2), phase_ended(1)]);
}

#[test]
fn failed_restore_retries_share_the_automatic_cap_with_workdir() {
    let mut history = opened(AGENT);
    for _ in 0..2 {
        history.extend(workdir_failed_events());
        history.push(answered_by(None, continue_(), By::Patchbay));
    }
    history.extend(impl_ended().into_iter().skip(opened(AGENT).len()));
    history.extend([
        answered(None, from_start()),
        answer_spawned("impl", 2, 2, None, None),
    ]);
    history.extend(restore_failed_events());
    history.push(answered_by(None, continue_(), By::Patchbay));
    history.extend(restore_failed_events());

    given::<Patch>(history.clone())
        .when(answer_by(None, continue_(), By::Patchbay))
        .then_err(PatchError::RetryCapNeedsPerson);
    given::<Patch>(history)
        .when(answer(None, continue_()))
        .then([answered(None, continue_())])
        .then_wants([restore_want(2), run_want("impl", 2)]);
}

// qa (#192): attacks on a failed restore's ask.

#[test]
fn qa_a_second_failed_restore_opens_another_ask_and_the_texts_add_up() {
    let mut history = restore_failed(Some("smaller"));
    act(&mut history, answer(Some("go on"), continue_()));

    let again = act(&mut history, restore_failed_command());

    assert_eq!(again, restore_failed_events());
    given::<Patch>(history.clone()).then_wants([PatchWant::Ask { ask: ask_id() }]);
    given::<Patch>(history)
        .when(answer(Some("once more"), continue_()))
        .then([answered(Some("once more"), continue_())])
        .then_wants([
            restore_want(2),
            resume_want("impl", 2, None, Some("smaller\n\ngo on\n\nonce more")),
        ]);
}

#[test]
fn qa_rerun_from_start_after_a_second_failure_keeps_the_target() {
    let mut history = restore_failed(None);
    act(&mut history, answer(None, continue_()));
    history.extend(restore_failed_events());

    given::<Patch>(history)
        .when(answer(None, from_start()))
        .then([
            answered(None, from_start()),
            left_done("impl", 2),
            answer_spawned("impl", 3, 3, None, None),
        ])
        .then_wants([restore_want(3), run_want("impl", 3)]);
}

#[test]
fn qa_a_failed_restore_log_reads_back_to_the_same_state() {
    let mut history = restore_failed(Some("smaller"));
    act(&mut history, answer(Some("go on"), continue_()));
    history.extend(restore_failed_events());
    act(&mut history, answer(Some("again"), from_start()));

    let read: Vec<PatchEvent> = history
        .iter()
        .map(|event| PatchEvent::from_json(event.to_json()).unwrap())
        .collect();

    assert_eq!(read, history);
    let fold = |events: &[PatchEvent]| events.iter().fold(Patch::initial(), Patch::evolve);
    assert_eq!(fold(&read), fold(&history));
}

#[test]
fn qa_continue_text_on_a_failed_restore_of_a_shell_step_is_rejected() {
    let mut history = tc_exited();
    act(&mut history, answer(None, from_start()));
    let failed = act(&mut history, restore_failed_command());
    assert_eq!(failed.len(), 2, "{failed:?}");

    given::<Patch>(history.clone())
        .when(answer(Some("t"), continue_()))
        .then_err(PatchError::TextOnShellStep(key("tc", 2)));
    given::<Patch>(history)
        .when(answer(None, continue_()))
        .then([answered(None, continue_())]);
}

#[test]
fn qa_an_answer_by_patchbay_on_a_failed_restore_past_the_cap_changes_nothing() {
    let mut history = restore_failed(None);
    for _ in 0..3 {
        act(&mut history, answer_by(None, continue_(), By::Patchbay));
        history.extend(restore_failed_events());
    }

    for action in [continue_(), rerun(), from_start(), go_to("impl")] {
        given::<Patch>(history.clone())
            .when(answer_by(None, action, By::Patchbay))
            .then_err(PatchError::RetryCapNeedsPerson);
    }
    given::<Patch>(history)
        .when(answer_by(
            None,
            close(Resolution::Dropped, Cleanup::Keep),
            By::Patchbay,
        ))
        .then([
            answered_by(
                None,
                close(Resolution::Dropped, Cleanup::Keep),
                By::Patchbay,
            ),
            left_done("impl", 2),
            phase_ended(1),
            PatchEvent::PatchClosed {
                resolution: Resolution::Dropped,
                cleanup: Cleanup::Keep,
                by: By::Patchbay,
                reason: CloseReason::Asked,
                at: at(6),
            },
        ]);
}

#[test]
fn qa_an_exited_ask_still_cant_finish_a_pending_run() {
    // Only a failed(restore) ask may leave a never-started run done: a Rerun
    // from start on an ordinary ask leaves its exited run, not the new one.
    let mut history = impl_exited(Some(session(1)));
    let events = act(&mut history, answer(None, from_start()));
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, PatchEvent::RunDone { key: done, .. } if *done == key("impl", 2))),
        "{events:?}"
    );
}

proptest! {
    /// From a failed restore, any sequence of answers, failures and starts
    /// keeps: wants for an open patch, no Restore or Run for a run its
    /// failed(restore) ask holds, at most one `next` ask, an ended phase with
    /// only done runs, and a log that reads back the same.
    #[test]
    fn qa_failed_restore_sequences_keep_the_patch_whole(picks in prop::collection::vec(any::<u8>(), 1..40)) {
        let mut history = restore_failed(Some("note"));
        let mut state = history
            .iter()
            .fold(Patch::initial(), Patch::evolve);
        let mut terminals = 0u128;
        for (i, pick) in picks.iter().enumerate() {
            if state.status() == Some(PatchStatus::Closed) {
                break;
            }
            let wants = wants_but_conductor(&state);
            let id = u128::try_from(i).unwrap() + 100;
            let ask = AskId::from_uuid(Uuid::from_u128(id));
            let restore = wants.iter().find_map(|want| match want {
                PatchWant::Restore { key, .. } => Some(key.clone()),
                _ => None,
            });
            let live = state.runs.iter().find_map(|(key, run)| match run.state {
                RunState::Live { terminal, .. } => Some((key.clone(), terminal)),
                _ => None,
            });
            let command = if let Some(key) = restore {
                if pick % 2 == 0 {
                    PatchCommand::EffectFailed { want: WantKind::Restore, error: "e".to_string(), ask, now: at(2) }
                } else {
                    terminals += 1;
                    PatchCommand::TerminalStarted {
                        key,
                        terminal: TerminalId::from_uuid(Uuid::from_u128(terminals + 10_000)),
                        restore_point: None,
                        now: at(2),
                    }
                }
            } else if let Some((key, terminal)) = live {
                PatchCommand::TerminalExited {
                    reason: None,
                    exit: None,
                    outcome: Some(Outcome::Success),
                    handoff: None,
                    key,
                    terminal,
                    restore_point: Some(restore_point()),
                    ask,
                    now: at(3),
                }
            } else if let Some(PatchWant::Run { key, .. }) = wants.iter().find(|w| matches!(w, PatchWant::Run { .. })) {
                terminals += 1;
                PatchCommand::TerminalStarted {
                    key: key.clone(),
                    terminal: TerminalId::from_uuid(Uuid::from_u128(terminals + 10_000)),
                    restore_point: Some(base()),
                    now: at(2),
                }
            } else {
                let Some(open) = state.asks.first() else { break };
                let action = match pick % 7 {
                    0 => Action::Continue,
                    1 => Action::Rerun { from_start: false },
                    2 | 3 => Action::Rerun { from_start: true },
                    4 => Action::GoToStep { step: step("impl") },
                    5 => Action::FollowUp { driver: Driver::Workflow(Box::new(workflow(AGENT))) },
                    _ => Action::Close { resolution: Resolution::Done, cleanup: Cleanup::Keep },
                };
                PatchCommand::Answer {
                    ask: open.ask,
                    choice: None,
                    text: (pick % 3 == 0).then(|| "t".to_string()),
                    action: Some(action),
                    review: None,
                    next: ask,
                    by: if pick % 5 == 0 { By::Person } else { By::Patchbay },
                    via: Via::App,
                    now: at(6),
                }
            };
            let events = match Patch::decide(&state, &command) {
                Ok(events) => events,
                Err(error) => {
                    prop_assert!(matches!(command, PatchCommand::Answer { .. }), "{command:?}: {error:?}");
                    continue;
                }
            };
            for event in &events {
                prop_assert_eq!(&PatchEvent::from_json(event.to_json()).unwrap(), event);
                state = Patch::evolve(state, event);
                history.push(event.clone());
                if let PatchEvent::PhaseEnded { phase, .. } = event {
                    for (key, run) in &state.runs {
                        if key.phase == *phase {
                            prop_assert!(matches!(run.state, RunState::Done), "{key} not done after {events:?}");
                        }
                    }
                }
            }
            let wants = wants_but_conductor(&state);
            let closed = state.status() == Some(PatchStatus::Closed);
            let finished = state.status() == Some(PatchStatus::Finished);
            prop_assert!(closed || finished || !wants.is_empty(), "no wants after {:?}", events);
            let nexts = state.asks.iter().filter(|open| open.kind == AskKind::Next).count();
            prop_assert!(nexts <= 1, "{nexts} next asks after {events:?}");
            for open in state.asks.iter().filter(|open| open.holds_run()) {
                let held = open.run.clone().unwrap();
                prop_assert!(
                    wants.iter().all(|want| !matches!(want,
                        PatchWant::Restore { key, .. } | PatchWant::Run { key, .. } if *key == held)),
                    "{held} wanted while held: {wants:?}"
                );
            }
        }
        let replayed = history
            .iter()
            .fold(Patch::initial(), Patch::evolve);
        prop_assert_eq!(replayed, state);
    }
}

// A harness that won't start (#208): a `next` ask, why `failed(run)`, about
// the pending run, which holds it back like a failed restore does.

const RUN_ERROR: &str = "claude not found";

fn run_failed_command() -> PatchCommand {
    PatchCommand::EffectFailed {
        want: WantKind::Run,
        error: RUN_ERROR.to_string(),
        ask: ask_id(),
        now: at(2),
    }
}

/// `EffectFailed` for impl#2's run, and the `next` ask it opens.
fn run_failed_events() -> [PatchEvent; 2] {
    [
        PatchEvent::EffectFailed {
            want: WantKind::Run,
            error: RUN_ERROR.to_string(),
            at: at(2),
        },
        PatchEvent::AskOpened {
            ask: ask_id(),
            kind: AskKind::Next,
            run: Some(key("impl", 2)),
            why: Some(Why::Failed(WantKind::Run)),
            text: format!("{} didn't start: {RUN_ERROR}", key("impl", 2)),
            choices: vec![],
            at: at(2),
        },
    ]
}

/// impl#1 ended; a Rerun with `note` spawned impl#2, which wants its Run.
fn run_pending(note: Option<&str>) -> Vec<PatchEvent> {
    let mut history = impl_ended();
    history.extend([
        answered(note, rerun()),
        answer_spawned("impl", 2, 2, note, None),
    ]);
    history
}

fn run_failed(note: Option<&str>) -> Vec<PatchEvent> {
    let mut history = run_pending(note);
    history.extend(run_failed_events());
    history
}

#[test]
fn run_effect_failed_opens_a_failed_run_ask() {
    given::<Patch>(run_pending(None))
        .when(run_failed_command())
        .then(run_failed_events())
        .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn run_effect_failed_without_a_wanted_run_is_rejected() {
    for history in [impl_ended(), run_failed(None)] {
        given::<Patch>(history)
            .when(run_failed_command())
            .then_err(PatchError::NotWanted(WantKind::Run));
    }
}

#[test]
fn failed_run_ask_holds_the_run_back() {
    let mut retried = run_failed(None);
    retried.push(answered(None, continue_()));

    given::<Patch>(run_failed(None)).then_wants([PatchWant::Ask { ask: ask_id() }]);
    given::<Patch>(retried).then_wants([run_want("impl", 2)]);
}

#[test]
fn continue_on_failed_run_retries_with_the_text() {
    given::<Patch>(run_failed(Some("smaller")))
        .when(answer(Some("go on"), continue_()))
        .then([answered(Some("go on"), continue_())])
        .then_wants([resume_want("impl", 2, None, Some("smaller\n\ngo on"))]);
    given::<Patch>(run_failed(None))
        .when(answer(Some("go on"), None))
        .then([answered(Some("go on"), None)])
        .then_wants([resume_want("impl", 2, None, Some("go on"))]);
}

#[test]
fn rerun_on_failed_run_leaves_the_pending_run_done() {
    given::<Patch>(run_failed(None))
        .when(answer(Some("again"), rerun()))
        .then([
            answered(Some("again"), rerun()),
            left_done("impl", 2),
            answer_spawned("impl", 3, 3, Some("again"), None),
        ])
        .then_wants([resume_want("impl", 3, None, Some("again"))]);
}

#[test]
fn failed_run_retries_by_patchbay_stop_after_three() {
    let mut history = run_pending(None);
    for _ in 0..3 {
        history.extend(run_failed_events());
        history.push(answered_by(None, continue_(), By::Patchbay));
    }
    history.extend(run_failed_events());

    given::<Patch>(history.clone())
        .when(answer_by(None, continue_(), By::Patchbay))
        .then_err(PatchError::RetryCapNeedsPerson);
    given::<Patch>(history)
        .when(answer(None, continue_()))
        .then([answered(None, continue_())])
        .then_wants([run_want("impl", 2)]);
}

#[test]
fn rerun_from_start_on_failed_run_uses_its_own_target() {
    let mut history = restore_pending(None);
    history.extend(run_failed_events());

    given::<Patch>(history)
        .when(answer(None, from_start()))
        .then([
            answered(None, from_start()),
            left_done("impl", 2),
            answer_spawned("impl", 3, 3, None, None),
        ])
        .then_wants([restore_want(3), run_want("impl", 3)]);
}

#[test]
fn rerun_from_start_on_failed_run_uses_the_last_start() {
    let mut started = impl_ended_from(Some(restore_point()));
    started.extend([
        answered(None, rerun()),
        answer_spawned("impl", 2, 2, None, None),
    ]);
    started.extend(run_failed_events());
    let mut never_started = impl_ended_from(None);
    never_started.extend([
        answered(None, rerun()),
        answer_spawned("impl", 2, 2, None, None),
    ]);
    never_started.extend(run_failed_events());

    given::<Patch>(started)
        .when(answer(None, from_start()))
        .then([
            answered(None, from_start()),
            left_done("impl", 2),
            answer_spawned("impl", 3, 3, None, None),
        ])
        .then_wants([
            PatchWant::Restore {
                key: key("impl", 3),
                to: restore_point(),
            },
            run_want("impl", 3),
        ]);
    given::<Patch>(never_started)
        .when(answer(None, from_start()))
        .then_err(PatchError::NoRestorePoint(key("impl", 2)));
}

#[test]
fn go_to_step_on_failed_run_leaves_the_pending_run_done() {
    given::<Patch>(run_failed(None))
        .when(answer(Some("t"), go_to("impl")))
        .then([
            answered(Some("t"), go_to("impl")),
            left_done("impl", 2),
            answer_spawned("impl", 3, 3, Some("t"), None),
        ])
        .then_wants([resume_want("impl", 3, None, Some("t"))]);
}

// qa (#208): attacks on the failed(run) ask.

#[test]
fn qa_run_effect_failed_on_a_live_run_is_rejected() {
    given::<Patch>(start_live(AGENT, "impl"))
        .when(run_failed_command())
        .then_err(PatchError::NotWanted(WantKind::Run));
}

#[test]
fn terminal_started_for_a_run_held_by_a_failed_run_ask_is_rejected() {
    given::<Patch>(run_failed(None))
        .when(terminal_started("impl", 2, terminal_id()))
        .then_err(PatchError::NotWanted(WantKind::Run));
}

#[test]
fn qa_rerun_from_start_on_failed_run_ignores_earlier_phases() {
    let mut history = impl_ended();
    act(&mut history, answer(None, follow_up("ship", AGENT)));
    act(&mut history, run_failed_command());

    given::<Patch>(history)
        .when(answer(None, from_start()))
        .then_err(PatchError::NoRestorePoint(key_in(2, "impl", 1)));
}

#[test]
fn qa_continue_with_text_on_a_failed_shell_run_is_rejected() {
    let mut history = with_workdir(SHELL);
    history.push(spawned("tc", 1, 1, 1));
    act(&mut history, run_failed_command());

    given::<Patch>(history.clone())
        .when(answer(Some("faster"), continue_()))
        .then_err(PatchError::TextOnShellStep(key("tc", 1)));
    given::<Patch>(history)
        .when(answer(None, continue_()))
        .then([answered(None, continue_())])
        .then_wants([run_want("tc", 1)]);
}

#[test]
fn qa_first_run_that_wont_start_has_no_restore_point() {
    let mut history = with_workdir(AGENT);
    history.push(spawned("impl", 1, 1, 1));
    let events = act(&mut history, run_failed_command());
    assert_eq!(
        events[1],
        PatchEvent::AskOpened {
            ask: ask_id(),
            kind: AskKind::Next,
            run: Some(key("impl", 1)),
            why: Some(Why::Failed(WantKind::Run)),
            text: format!("{} didn't start: {RUN_ERROR}", key("impl", 1)),
            choices: vec![],
            at: at(2),
        }
    );

    given::<Patch>(history)
        .when(answer(None, from_start()))
        .then_err(PatchError::NoRestorePoint(key("impl", 1)));
}

#[test]
fn qa_close_and_follow_up_on_failed_run_leave_the_pending_run_done() {
    let close = close(Resolution::Dropped, Cleanup::Keep);
    given::<Patch>(run_failed(None))
        .when(answer(None, close.clone()))
        .then([
            answered(None, close),
            left_done("impl", 2),
            phase_ended(1),
            closed(Resolution::Dropped, Cleanup::Keep),
        ])
        .then_wants([]);

    let mut history = run_failed(None);
    let events = act(&mut history, answer(None, follow_up("agent", AGENT)));
    assert_eq!(events[1..3], [left_done("impl", 2), phase_ended(1)]);
}

#[test]
fn qa_close_on_failed_run_by_patchbay_is_no_retry() {
    let mut history = run_pending(None);
    for _ in 0..3 {
        history.extend(run_failed_events());
        history.push(answered_by(None, continue_(), By::Patchbay));
    }
    history.extend(run_failed_events());
    let close = close(Resolution::Dropped, Cleanup::Keep);

    act(&mut history, answer_by(None, close, By::Patchbay));
}

#[test]
fn qa_continue_on_an_exited_run_that_wont_start_again() {
    // impl#1 had a terminal, exited, was continued with text; its harness
    // then won't start.
    let mut history = impl_exited(Some(session(1)));
    act(&mut history, answer(Some("first"), continue_()));
    let events = act(&mut history, run_failed_command());
    assert_eq!(
        events[1],
        PatchEvent::AskOpened {
            ask: ask_id(),
            kind: AskKind::Next,
            run: Some(key("impl", 1)),
            why: Some(Why::Failed(WantKind::Run)),
            text: format!("{} didn't start: {RUN_ERROR}", key("impl", 1)),
            choices: vec![],
            at: at(2),
        }
    );
    given::<Patch>(history.clone()).then_wants([PatchWant::Ask { ask: ask_id() }]);

    given::<Patch>(history.clone())
        .when(answer(Some("second"), continue_()))
        .then([answered(Some("second"), continue_())])
        .then_wants([resume_want(
            "impl",
            1,
            Some(session(1)),
            Some("first\n\nsecond"),
        )]);
    given::<Patch>(history.clone())
        .when(answer(None, rerun()))
        .then([
            answered(None, rerun()),
            left_done("impl", 1),
            answer_spawned("impl", 2, 2, None, None),
        ]);
    // impl#1 started at restore_point(): a Rerun from start goes back there.
    let mut rerun_from_start = history;
    act(&mut rerun_from_start, answer(None, from_start()));
    assert!(
        wants_but_conductor(&fold(&rerun_from_start)).contains(&PatchWant::Restore {
            key: key("impl", 2),
            to: restore_point(),
        })
    );
}

proptest! {
    /// From a failed run, any sequence of answers, harness failures and
    /// starts keeps: wants for an open patch, no Restore or Run for a run
    /// a failed(run) ask holds, at most one `next` ask, an ended phase with
    /// only done runs, at most 3 automatic retries, and a log that reads
    /// back the same.
    #[test]
    fn qa_failed_run_sequences_keep_the_patch_whole(picks in prop::collection::vec(any::<u8>(), 1..40)) {
        let mut history = run_failed(Some("note"));
        let mut state = history.iter().fold(Patch::initial(), Patch::evolve);
        let mut terminals = 0u128;
        for (i, pick) in picks.iter().enumerate() {
            if state.status() == Some(PatchStatus::Closed) {
                break;
            }
            let wants = wants_but_conductor(&state);
            let id = u128::try_from(i).unwrap() + 100;
            let ask = AskId::from_uuid(Uuid::from_u128(id));
            let live = state.runs.iter().find_map(|(key, run)| match run.state {
                RunState::Live { terminal, .. } => Some((key.clone(), terminal)),
                _ => None,
            });
            let restore = wants.iter().any(|w| matches!(w, PatchWant::Restore { .. }));
            let pending = wants.iter().find_map(|want| match want {
                PatchWant::Run { key, .. } => Some(key.clone()),
                _ => None,
            });
            let command = if let Some((key, terminal)) = live {
                PatchCommand::TerminalExited {
                    reason: None,
                    exit: None,
                    outcome: Some(Outcome::Success),
                    handoff: None,
                    key,
                    terminal,
                    restore_point: Some(restore_point()),
                    ask,
                    now: at(3),
                }
            } else if let Some(key) = pending {
                if pick % 2 == 0 {
                    let want = if restore && pick % 4 == 0 { WantKind::Restore } else { WantKind::Run };
                    PatchCommand::EffectFailed { want, error: "e".to_string(), ask, now: at(2) }
                } else {
                    terminals += 1;
                    PatchCommand::TerminalStarted {
                        key,
                        terminal: TerminalId::from_uuid(Uuid::from_u128(terminals + 10_000)),
                        restore_point: Some(base()),
                        now: at(2),
                    }
                }
            } else {
                let Some(open) = state.asks.first() else { break };
                let action = match pick % 7 {
                    0 => Action::Continue,
                    1 => Action::Rerun { from_start: false },
                    2 | 3 => Action::Rerun { from_start: true },
                    4 => Action::GoToStep { step: step("impl") },
                    5 => Action::FollowUp { driver: Driver::Workflow(Box::new(workflow(AGENT))) },
                    _ => Action::Close { resolution: Resolution::Done, cleanup: Cleanup::Keep },
                };
                PatchCommand::Answer {
                    ask: open.ask,
                    choice: None,
                    text: (pick % 3 == 0).then(|| "t".to_string()),
                    action: Some(action),
                    review: None,
                    next: ask,
                    by: if pick % 5 == 0 { By::Person } else { By::Patchbay },
                    via: Via::App,
                    now: at(6),
                }
            };
            let events = match Patch::decide(&state, &command) {
                Ok(events) => events,
                Err(error) => {
                    prop_assert!(matches!(command, PatchCommand::Answer { .. }), "{command:?}: {error:?}");
                    continue;
                }
            };
            for event in &events {
                prop_assert_eq!(&PatchEvent::from_json(event.to_json()).unwrap(), event);
                state = Patch::evolve(state, event);
                history.push(event.clone());
                if let PatchEvent::PhaseEnded { phase, .. } = event {
                    for (key, run) in &state.runs {
                        if key.phase == *phase {
                            prop_assert!(matches!(run.state, RunState::Done), "{key} not done after {events:?}");
                        }
                    }
                }
            }
            prop_assert!(state.automatic_retries <= 3);
            let wants = wants_but_conductor(&state);
            let closed = state.status() == Some(PatchStatus::Closed);
            let finished = state.status() == Some(PatchStatus::Finished);
            prop_assert!(closed || finished || !wants.is_empty(), "no wants after {:?}", events);
            let nexts = state.asks.iter().filter(|open| open.kind == AskKind::Next).count();
            prop_assert!(nexts <= 1, "{nexts} next asks after {events:?}");
            for open in state.asks.iter().filter(|open| open.holds_run()) {
                let held = open.run.clone().unwrap();
                prop_assert!(
                    wants.iter().all(|want| !matches!(want,
                        PatchWant::Restore { key, .. } | PatchWant::Run { key, .. } if *key == held)),
                    "{held} wanted while held: {wants:?}"
                );
            }
        }
        let replayed = history.iter().fold(Patch::initial(), Patch::evolve);
        prop_assert_eq!(replayed, state);
    }
}

#[test]
fn qa_terminal_started_for_a_run_held_by_a_failed_restore_ask_is_rejected() {
    given::<Patch>(restore_failed(None))
        .when(terminal_started("impl", 2, terminal_id()))
        .then_err(PatchError::NotWanted(WantKind::Run));
}

#[test]
fn qa_a_retried_failed_run_starts_its_terminal() {
    let mut history = run_failed(None);
    act(&mut history, answer(None, continue_()));

    given::<Patch>(history)
        .when(terminal_started("impl", 2, terminal_id()))
        .then([PatchEvent::TerminalStarted {
            key: key("impl", 2),
            terminal: terminal_id(),
            restore_point: Some(restore_point()),
            at: at(2),
        }]);
}

#[test]
fn qa_rerun_from_start_on_failed_run_restores_to_this_phases_start() {
    // p1/impl#1 started at base(); in p2, impl#1 started at restore_point().
    let mut history = impl_ended();
    act(&mut history, answer(None, follow_up("ship", AGENT)));
    act(
        &mut history,
        PatchCommand::TerminalStarted {
            key: key_in(2, "impl", 1),
            terminal: other_terminal_id(),
            restore_point: Some(restore_point()),
            now: at(3),
        },
    );
    act(
        &mut history,
        PatchCommand::TerminalExited {
            reason: None,
            exit: None,
            key: key_in(2, "impl", 1),
            terminal: other_terminal_id(),
            outcome: Some(Outcome::Fail),
            handoff: None,
            restore_point: Some(restore_point()),
            ask: ask_id(),
            now: at(4),
        },
    );
    act(&mut history, answer(None, rerun()));
    act(&mut history, run_failed_command());
    act(&mut history, answer(None, from_start()));

    // The stuck impl#2 is left done; impl#3 restores to p2's start.
    given::<Patch>(history).then_wants([
        PatchWant::Restore {
            key: key_in(2, "impl", 3),
            to: restore_point(),
        },
        PatchWant::Run {
            key: key_in(2, "impl", 3),
            continuation: None,
            message: None,
        },
    ]);
}

// qa #210

/// AGENT's impl run 1 bound `session(1)` and hit a usage limit.
fn impl_limited() -> Vec<PatchEvent> {
    let mut history = start_live(AGENT, "impl");
    history.extend([
        session_bound("impl", 1, session(1)),
        run_exited("impl", 1),
        limit_ask(),
    ]);
    history
}

#[test]
fn qa_continue_on_a_limit_ask_resumes_the_session() {
    given::<Patch>(impl_limited())
        .when(answer(Some("Go on"), Some(Action::Continue)))
        .then([
            answered(Some("Go on"), Some(Action::Continue)),
            continued("impl", 1, Some("Go on")),
        ])
        .then_wants([resume_want("impl", 1, Some(session(1)), Some("Go on"))]);
}

#[test]
fn qa_limit_reached_in_another_terminal_is_rejected() {
    given::<Patch>(start_live(AGENT, "impl"))
        .when(limit_reached(other_terminal_id()))
        .then_err(PatchError::WrongTerminal(other_terminal_id()));
}

#[test]
fn qa_limit_reached_after_close_from_the_left_terminal_changes_nothing() {
    given::<Patch>(closed_with(impl_limited(), Cleanup::Keep))
        .when(limit_reached(terminal_id()))
        .then([]);
}

#[test]
fn qa_limit_reached_twice_from_the_same_terminal_changes_nothing() {
    given::<Patch>(impl_limited())
        .when(limit_reached(terminal_id()))
        .then([]);
}

// Pause and Resume (#223).

fn pause_by(by: By) -> PatchCommand {
    PatchCommand::Pause { by, now: at(5) }
}

fn pause() -> PatchCommand {
    pause_by(By::Person)
}

fn resume_by(by: By) -> PatchCommand {
    PatchCommand::Resume { by, now: at(6) }
}

fn resume() -> PatchCommand {
    resume_by(By::Person)
}

fn paused() -> PatchEvent {
    PatchEvent::PatchPaused {
        by: By::Person,
        at: at(5),
    }
}

fn resumed_by(by: By) -> PatchEvent {
    PatchEvent::PatchResumed { by, at: at(6) }
}

/// `history`, then a person's pause.
fn paused_after(mut history: Vec<PatchEvent>) -> Vec<PatchEvent> {
    history.push(paused());
    history
}

fn only_asks(wants: &[PatchWant]) -> bool {
    wants
        .iter()
        .all(|want| matches!(want, PatchWant::Ask { .. }))
}

#[test]
fn paused_patch_wants_no_run() {
    given::<Patch>(start_live(AGENT, "impl"))
        .when(pause())
        .then([paused()])
        .then_wants([]);
}

#[test]
fn paused_patch_before_its_workdir_is_ready_wants_no_workdir() {
    given::<Patch>(opened(AGENT))
        .when(pause())
        .then([paused()])
        .then_wants([]);
}

#[test]
fn paused_patch_keeps_wanting_its_open_asks() {
    given::<Patch>(impl_ended())
        .when(pause())
        .then([paused()])
        .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn answer_on_a_paused_patch_waits_for_resume() {
    let mut history = paused_after(impl_ended());

    let events = act(
        &mut history,
        answer(Some("Add tests"), Some(Action::Continue)),
    );

    assert_eq!(
        events,
        [
            answered(Some("Add tests"), Some(Action::Continue)),
            answer_spawned("impl", 2, 2, None, Some(session(1))),
        ]
    );
    assert_eq!(wants_but_conductor(&fold(&history)), []);
    given::<Patch>(history)
        .when(resume())
        .then([resumed_by(By::Person)])
        .then_wants([PatchWant::Run {
            key: key("impl", 2),
            continuation: Some(Continuation::Resume(session(1))),
            message: Some("Add tests".to_string()),
        }]);
}

#[test]
fn resume_wants_what_the_patch_wanted() {
    for history in [
        opened(AGENT),
        with_workdir(AGENT),
        start_live(AGENT, "impl"),
        impl_ended(),
        impl_limited(),
    ] {
        let before = wants_but_conductor(&fold(&history));
        let mut paused_history = history;

        act(&mut paused_history, pause());
        act(&mut paused_history, resume());

        assert_eq!(wants_but_conductor(&fold(&paused_history)), before);
    }
}

#[test]
fn pausing_twice_changes_nothing() {
    given::<Patch>(paused_after(start_live(AGENT, "impl")))
        .when(pause())
        .then([]);
}

#[test]
fn automatic_answer_on_a_paused_patch_is_refused() {
    given::<Patch>(paused_after(impl_ended()))
        .when(answer_by(None, Some(Action::Continue), By::Patchbay))
        .then_err(PatchError::Paused);
}

#[test]
fn a_persons_answer_on_a_paused_patch_is_accepted() {
    given::<Patch>(paused_after(impl_ended()))
        .when(answer(None, Some(Action::Continue)))
        .then([
            answered(None, Some(Action::Continue)),
            answer_spawned("impl", 2, 2, None, Some(session(1))),
        ]);
}

#[test]
fn resume_by_patchbay_carries_on() {
    given::<Patch>(paused_after(start_live(AGENT, "impl")))
        .when(resume_by(By::Patchbay))
        .then([resumed_by(By::Patchbay)])
        .then_wants([run_want("impl", 1)]);
}

#[test]
fn resume_on_an_unpaused_patch_changes_nothing() {
    given::<Patch>(start_live(AGENT, "impl"))
        .when(resume())
        .then([]);
}

#[test]
fn pausing_a_closed_patch_changes_nothing() {
    given::<Patch>(closed_with(impl_ended(), Cleanup::Keep))
        .when(pause())
        .then([]);
}

#[test]
fn resuming_a_closed_patch_changes_nothing() {
    given::<Patch>(closed_with(impl_ended(), Cleanup::Keep))
        .when(resume())
        .then([]);
}

#[test]
fn pausing_an_unopened_patch_is_rejected() {
    given::<Patch>([])
        .when(pause())
        .then_err(PatchError::NotOpened);
}

#[test]
fn close_ends_the_pause() {
    let mut history = paused_after(impl_ended());
    act(
        &mut history,
        answer(None, close(Resolution::Done, Cleanup::Keep)),
    );
    act(&mut history, reopen());

    let state = fold(&history);

    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
    assert_eq!(
        wants_but_conductor(&state),
        [PatchWant::Ask { ask: ask_id() }]
    );
}

#[test]
fn paused_patch_status_is_paused() {
    let state = fold(&paused_after(impl_ended()));

    assert_eq!(state.status(), Some(PatchStatus::Paused));
}

#[test]
fn resumed_patch_status_is_back() {
    let mut history = paused_after(impl_ended());
    act(&mut history, resume());

    assert_eq!(fold(&history).status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn events_after_a_pause_are_still_recorded() {
    given::<Patch>(paused_after(start_live(AGENT, "impl")))
        .when(PatchCommand::Report {
            key: key("impl", 1),
            outcome: Outcome::Success,
            now: at(3),
        })
        .then([PatchEvent::OutcomeReported {
            key: key("impl", 1),
            outcome: Outcome::Success,
            at: at(3),
        }]);
}

#[test]
fn paused_patch_stays_paused_after_replay() {
    let mut live = start_live(AGENT, "impl");
    act(&mut live, pause());

    let replayed = fold(&live);

    assert_eq!(replayed.status(), Some(PatchStatus::Paused));
    assert_eq!(wants_but_conductor(&replayed), []);
    assert_eq!(replayed, fold(&live));
}

proptest! {
    /// Pausing and resuming at random keeps D43's progress: an open patch
    /// that isn't paused wants something; a paused one only its asks.
    #[test]
    fn progress_holds_for_every_open_unpaused_patch(
        start in 0usize..4,
        picks in prop::collection::vec(any::<bool>(), 1..20),
    ) {
        let mut history = match start {
            0 => opened(AGENT),
            1 => start_live(AGENT, "impl"),
            2 => impl_ended(),
            _ => impl_limited(),
        };
        for pausing in picks {
            let command = if pausing { pause() } else { resume() };
            act(&mut history, command);
            let state = fold(&history);
            let wants = wants_but_conductor(&state);
            if state.status() == Some(PatchStatus::Paused) {
                prop_assert!(only_asks(&wants), "{wants:?}");
            } else {
                prop_assert!(!wants.is_empty());
            }
        }
    }
}

// qa (#223): what the daemon reports about a want it was making true when
// the pause came in is still a fact, decided as on an unpaused patch.

#[test]
fn qa_failed_run_on_a_paused_patch_is_recorded() {
    given::<Patch>(paused_after(run_pending(None)))
        .when(run_failed_command())
        .then(run_failed_events())
        .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn qa_failed_restore_on_a_paused_patch_is_recorded() {
    given::<Patch>(paused_after(restore_pending(None)))
        .when(restore_failed_command())
        .then(restore_failed_events())
        .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn qa_failed_workdir_on_a_paused_patch_is_recorded() {
    let mut history = paused_after(opened(AGENT));
    let events = act(
        &mut history,
        PatchCommand::EffectFailed {
            want: WantKind::Workdir,
            error: "disk full".to_string(),
            ask: ask_id(),
            now: at(2),
        },
    );

    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(
        wants_but_conductor(&fold(&history)),
        [PatchWant::Ask { ask: ask_id() }]
    );
}

#[test]
fn qa_terminal_started_on_a_paused_patch_is_recorded() {
    let mut history = paused_after(run_pending(None));
    let events = act(
        &mut history,
        PatchCommand::TerminalStarted {
            key: key("impl", 2),
            terminal: terminal_id(),
            restore_point: Some(restore_point()),
            now: at(2),
        },
    );

    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(wants_but_conductor(&fold(&history)), []);
    act(&mut history, resume());
    assert_eq!(wants_but_conductor(&fold(&history)), [run_want("impl", 2)]);
}

#[test]
fn qa_workdir_ready_on_a_paused_patch_spawns_but_wants_nothing() {
    let mut history = paused_after(opened(AGENT));
    act(
        &mut history,
        PatchCommand::WorkdirReady {
            path: path(),
            branch: branch(),
            base: Some(base()),
            now: at(1),
        },
    );

    assert_eq!(wants_but_conductor(&fold(&history)), []);
    act(&mut history, resume());
    assert_eq!(wants_but_conductor(&fold(&history)), [run_want("impl", 1)]);
}

#[test]
fn qa_patchbay_cant_close_or_retry_a_paused_patch() {
    for (history, action) in [
        (impl_ended(), close(Resolution::Done, Cleanup::Delete)),
        (impl_ended(), rerun()),
        (run_failed(None), rerun()),
        (restore_failed(None), from_start()),
    ] {
        given::<Patch>(paused_after(history))
            .when(answer_by(None, action, By::Patchbay))
            .then_err(PatchError::Paused);
    }
}

#[test]
fn the_main_conductor_closes_a_paused_patch_and_answers_nothing_else_on_it() {
    let shut = close(Resolution::Done, Cleanup::Keep);
    let mut history = paused_after(impl_ended());

    act(&mut history, answer_by(None, shut, By::MainConductor));

    assert_eq!(fold(&history).status(), Some(PatchStatus::Closed));
    for (text, action) in [
        (None, Some(Action::Continue)),
        (Some("go on"), None),
        (None, rerun()),
    ] {
        given::<Patch>(paused_after(impl_ended()))
            .when(answer_by(text, action, By::MainConductor))
            .then_err(PatchError::Paused);
    }
}

#[test]
fn a_patchs_conductor_cant_close_its_paused_patch() {
    given::<Patch>(paused_after(impl_ended()))
        .when(answer_by(
            None,
            close(Resolution::Done, Cleanup::Keep),
            By::Conductor,
        ))
        .then_err(PatchError::Paused);
}

#[test]
fn qa_person_retry_on_a_paused_patch_waits_for_resume() {
    let mut history = paused_after(run_failed(None));
    act(&mut history, answer(None, rerun()));

    let paused_wants = wants_but_conductor(&fold(&history));
    assert!(only_asks(&paused_wants), "{paused_wants:?}");
    act(&mut history, resume());
    let wants = wants_but_conductor(&fold(&history));
    assert!(
        wants
            .iter()
            .any(|want| matches!(want, PatchWant::Run { .. })),
        "{wants:?}"
    );
}

#[test]
fn qa_close_with_delete_on_a_paused_patch_wants_its_cleanup() {
    let mut paused = paused_after(impl_ended());
    act(
        &mut paused,
        answer(None, close(Resolution::Done, Cleanup::Delete)),
    );
    let unpaused = closed_with(impl_ended(), Cleanup::Delete);

    assert_eq!(fold(&paused).status(), Some(PatchStatus::Closed));
    assert_eq!(
        wants_but_conductor(&fold(&paused)),
        wants_but_conductor(&fold(&unpaused))
    );
    assert!(!wants_but_conductor(&fold(&paused)).is_empty());
}

#[test]
fn qa_reopen_of_a_patch_closed_while_paused_wants_what_a_reopened_one_does() {
    let mut paused = paused_after(impl_ended());
    act(
        &mut paused,
        answer(None, close(Resolution::Done, Cleanup::Keep)),
    );
    act(&mut paused, reopen());
    let mut unpaused = closed_with(impl_ended(), Cleanup::Keep);
    act(&mut unpaused, reopen());

    assert_eq!(
        wants_but_conductor(&fold(&paused)),
        wants_but_conductor(&fold(&unpaused))
    );
    assert_eq!(fold(&paused).status(), fold(&unpaused).status());
    // A pause after the reopen still takes.
    act(&mut paused, pause());
    assert_eq!(fold(&paused).status(), Some(PatchStatus::Paused));
}

#[test]
fn qa_paused_log_through_json_replays_to_the_live_state() {
    let mut history = paused_after(impl_ended());
    act(&mut history, answer(Some("t"), Some(Action::Continue)));
    act(&mut history, resume());
    act(&mut history, pause_by(By::Patchbay));

    let read: Vec<PatchEvent> = history
        .iter()
        .map(|event| PatchEvent::from_json(event.to_json()))
        .collect::<Result<_, _>>()
        .unwrap();

    assert_eq!(read, history);
    assert_eq!(fold(&read), fold(&history));
    assert_eq!(fold(&read).status(), Some(PatchStatus::Paused));
}

proptest! {
    /// Pause and Resume interleaved with a person's answers: wants while
    /// paused are only asks, and resuming gives what an unpaused copy of
    /// the same answers wants.
    #[test]
    fn qa_resume_matches_the_never_paused_patch(
        start in 0usize..4,
        steps in prop::collection::vec(0u8..4, 1..16),
    ) {
        let base = match start {
            0 => opened(AGENT),
            1 => start_live(AGENT, "impl"),
            2 => impl_ended(),
            _ => impl_limited(),
        };
        let mut paused = base.clone();
        let mut plain = base;
        for step in steps {
            match step {
                0 => { act(&mut paused, pause()); }
                1 => { act(&mut paused, resume()); }
                _ => {
                    let cmd = answer(None, Some(Action::Continue));
                    let a = Patch::decide(&fold(&paused), &cmd);
                    let b = Patch::decide(&fold(&plain), &cmd);
                    prop_assert_eq!(a.is_ok(), b.is_ok());
                    if let (Ok(a), Ok(b)) = (a, b) {
                        prop_assert_eq!(&a, &b);
                        paused.extend(a);
                        plain.extend(b);
                    }
                }
            }
            let state = fold(&paused);
            if state.status() == Some(PatchStatus::Paused) {
                prop_assert!(only_asks(&wants_but_conductor(&state)));
            } else {
                prop_assert_eq!(wants_but_conductor(&state), wants_but_conductor(&fold(&plain)));
            }
        }
    }
}

// The Patches-list row (#240).

fn current(id: &str, phase: RunPhase) -> Option<CurrentRun> {
    Some(CurrentRun {
        step: step(id),
        phase,
    })
}

fn second_ask() -> PatchEvent {
    PatchEvent::AskOpened {
        ask: AskId::from_uuid(Uuid::from_u128(20)),
        kind: AskKind::Next,
        run: None,
        why: None,
        text: "another".to_string(),
        choices: vec![],
        at: at(4),
    }
}

#[test]
fn new_patch_summary_has_no_current_step() {
    let summary = fold(&opened(AGENT)).summary().unwrap();

    assert_eq!(
        summary,
        PatchSummary {
            name: PatchName::new("rate-limit").unwrap(),
            brief: Brief::new("Rate-limit the API"),
            repo: PathBuf::from("/repo"),
            workdir: path(),
            branch: branch(),
            title: None,
            current: None,
            open_asks: 0,
            status: PatchStatus::Running,
            status_since: at(0),
        }
    );
}

#[test]
fn status_since_moves_only_when_the_status_changes() {
    let mut history = with_workdir(AGENT);
    assert_eq!(fold(&history).summary().unwrap().status_since, at(0));

    history.push(spawned("impl", 1, 1, 5));
    assert_eq!(fold(&history).summary().unwrap().status_since, at(0));

    history.push(ask_about(
        "impl",
        1,
        Why::Failed(WantKind::Workdir),
        "stuck",
        9,
    ));
    let summary = fold(&history).summary().unwrap();
    assert_eq!(summary.status, PatchStatus::NeedsYou);
    assert_eq!(summary.status_since, at(9));

    history.push(spawned("impl", 2, 2, 12));
    assert_eq!(fold(&history).summary().unwrap().status_since, at(9));
}

#[test]
fn summary_follows_the_live_run() {
    let mut history = with_workdir(AGENT);
    history.push(spawned("impl", 1, 1, 1));
    assert_eq!(
        fold(&history).summary().unwrap().current,
        current("impl", RunPhase::Pending)
    );

    history.push(live("impl", 1));

    assert_eq!(
        fold(&history).summary().unwrap().current,
        current("impl", RunPhase::Live)
    );
}

#[test]
fn summary_counts_open_asks() {
    let mut history = start_live(AGENT, "impl");
    history.extend([next_ask("impl", 1, Why::Exited, "exited"), second_ask()]);
    let two = fold(&history).summary().unwrap();
    history.push(answered(Some("go on"), None));

    let one = fold(&history).summary().unwrap();

    assert_eq!((two.open_asks, two.status), (2, PatchStatus::NeedsYou));
    assert_eq!(one.open_asks, 1);
}

#[test]
fn closed_patch_keeps_its_last_step() {
    let mut history = start_live(AGENT, "impl");
    history.extend([
        done("impl", 1, Outcome::Success),
        closed(Resolution::Done, Cleanup::Keep),
    ]);

    let summary = fold(&history).summary().unwrap();

    assert_eq!(summary.current, current("impl", RunPhase::Done));
    assert_eq!(summary.status, PatchStatus::Closed);
}

#[test]
fn a_rerun_becomes_the_current_step() {
    let mut history = impl_ended();
    history.extend([
        answered(None, rerun()),
        left_done("impl", 1),
        answer_spawned("impl", 2, 2, None, None),
    ]);

    let summary = fold(&history).summary().unwrap();

    assert_eq!(summary.current, current("impl", RunPhase::Pending));
}

#[test]
fn a_go_to_step_moves_the_row_to_the_new_steps_run() {
    let mut history = plan_failed();
    history.extend([
        answered(None, go_to("impl")),
        left_done("plan", 1),
        answer_spawned("impl", 1, 2, None, None),
    ]);

    let summary = fold(&history).summary().unwrap();

    assert_eq!(summary.current, current("impl", RunPhase::Pending));
}

#[test]
fn an_exited_run_shows_as_exited() {
    let mut history = start_live(AGENT, "impl");
    history.push(run_exited("impl", 1));

    let summary = fold(&history).summary().unwrap();

    assert_eq!(summary.current, current("impl", RunPhase::Exited));
}

#[test]
fn paused_patch_keeps_its_step() {
    let mut history = start_live(AGENT, "impl");
    history.push(PatchEvent::PatchPaused {
        by: By::Person,
        at: at(4),
    });

    let summary = fold(&history).summary().unwrap();

    assert_eq!(summary.current, current("impl", RunPhase::Live));
    assert_eq!(summary.status, PatchStatus::Paused);
}

#[test]
fn summary_is_none_before_open() {
    assert_eq!(PatchState::default().summary(), None);
}

#[test]
fn summary_takes_the_ready_workdirs_branch() {
    let mut history = opened(AGENT);
    history.push(PatchEvent::WorkdirReady {
        path: path(),
        branch: Branch::new("pb/rate-limit-2"),
        base: Some(base()),
        at: at(1),
    });

    let summary = fold(&history).summary().unwrap();

    assert_eq!(summary.branch, Branch::new("pb/rate-limit-2"));
    assert_eq!(summary.workdir, path());
}

// The readers a patch view is built from (#263).

#[test]
fn the_view_lists_the_phases_runs_by_step() {
    let state = fold(&tc_2_live());

    let runs = state.runs();

    let keys: Vec<RunKey> = runs.iter().map(|r| r.key.clone()).collect();
    assert_eq!(
        keys,
        vec![
            key("plan", 1),
            key("impl", 1),
            key("tc", 1),
            key("impl", 2),
            key("tc", 2)
        ]
    );
    assert_eq!(runs[3].step, step("impl"));
    assert_eq!(runs[0].phase, RunPhase::Done);
    assert_eq!(runs[0].outcome, Some(Outcome::Success));
    assert_eq!(runs[2].outcome, Some(Outcome::Fail));
    assert_eq!(runs[4].phase, RunPhase::Live);
    assert_eq!(runs[4].outcome, None);
    assert_eq!(runs[4].terminal, Some(terminal_id()));
    assert!(!runs[0].handed_off);
}

#[test]
fn a_done_run_keeps_the_terminal_it_ended_in() {
    let state = fold(&plan_done_and_impl_spawned());

    let runs = state.runs();

    assert_eq!(runs[0].phase, RunPhase::Done);
    assert_eq!(runs[0].terminal, Some(terminal_id()));
    assert_eq!(runs[1].phase, RunPhase::Pending);
    assert_eq!(runs[1].terminal, None);
}

#[test]
fn edges_taken_are_the_current_phases_in_order() {
    let state = fold(&tc_2_live());

    assert_eq!(
        state.edges_taken(),
        [0, 1, 3, 1].map(EdgeId::new).as_slice()
    );
}

#[test]
fn a_follow_up_starts_the_view_over() {
    let history = followed_up_into(capped_with_handoffs(), &["second"]);

    let state = fold(&history);

    assert_eq!(state.edges_taken(), &[] as &[EdgeId]);
    let keys: Vec<RunKey> = state.runs().into_iter().map(|r| r.key).collect();
    assert_eq!(keys, vec![key_in(2, "impl", 1)]);
}

#[test]
fn qa_a_run_continued_in_its_open_terminal_keeps_naming_it() {
    let mut history = impl_reviewing(REVIEWED);
    act(&mut history, ask_changes(false, "rename X"));

    let state = fold(&history);

    let runs = state.runs();
    assert_eq!(runs[0].phase, RunPhase::Pending);
    assert_eq!(runs[0].terminal, Some(terminal_id()));
}

#[test]
fn qa_an_exited_run_keeps_the_terminal_it_ended_in() {
    let state = fold(&tc_exited());

    let runs = state.runs();

    assert_eq!(runs[0].phase, RunPhase::Exited);
    assert_eq!(runs[0].terminal, Some(terminal_id()));
    assert_eq!(runs[0].outcome, None);
}

#[test]
fn qa_a_patch_before_its_phase_has_no_runs_or_edges() {
    let state = fold(&with_workdir(AGENT)[..1]);

    assert_eq!(state.runs(), Vec::new());
    assert_eq!(state.edges_taken(), &[] as &[EdgeId]);
}

// When a run started and ended (#371).

fn live_at(second: i64) -> PatchEvent {
    let PatchEvent::TerminalStarted {
        key,
        terminal,
        restore_point,
        ..
    } = live("impl", 1)
    else {
        unreachable!()
    };
    PatchEvent::TerminalStarted {
        key,
        terminal,
        restore_point,
        at: at(second),
    }
}

fn exited_at(second: i64) -> PatchEvent {
    let PatchEvent::RunExited {
        key,
        exit,
        restore_point,
        ..
    } = run_exited("impl", 1)
    else {
        unreachable!()
    };
    PatchEvent::RunExited {
        key,
        exit,
        restore_point,
        at: at(second),
    }
}

fn done_at(second: i64) -> PatchEvent {
    let PatchEvent::RunDone {
        key,
        outcome,
        handoff,
        restore_point,
        ..
    } = done("impl", 1, Outcome::Success)
    else {
        unreachable!()
    };
    PatchEvent::RunDone {
        key,
        outcome,
        handoff,
        restore_point,
        at: at(second),
    }
}

fn impl_run(events: Vec<PatchEvent>) -> RunSummary {
    let mut history = impl_pending();
    history.extend(events);
    fold(&history).runs().remove(0)
}

#[test]
fn a_run_view_carries_its_start_and_end() {
    let run = impl_run(vec![live_at(10), done_at(20)]);

    assert_eq!(run.started, Some(at(10)));
    assert_eq!(run.ended, Some(at(20)));
}

/// The restore point a Review page diffs from.
#[test]
fn a_run_view_carries_where_the_workdir_was_when_it_started() {
    let started = impl_run(vec![live_at(10), done_at(20)]);
    let waiting = impl_run(vec![]);

    assert_eq!(started.restore_point, Some(restore_point()));
    assert_eq!(waiting.restore_point, None);
}

/// Where a run's own diff ends: a later Rerun from start starts the next
/// run at this run's start again.
#[test]
fn a_run_view_carries_where_the_workdir_was_when_it_ended() {
    let ended_at = |event: PatchEvent| match event {
        PatchEvent::RunDone {
            key,
            outcome,
            handoff,
            at,
            ..
        } => PatchEvent::RunDone {
            key,
            outcome,
            handoff,
            restore_point: Some(base()),
            at,
        },
        PatchEvent::RunExited { key, exit, at, .. } => PatchEvent::RunExited {
            key,
            exit,
            restore_point: Some(base()),
            at,
        },
        event => event,
    };
    let done = impl_run(vec![live_at(10), ended_at(done_at(20))]);
    let exited = impl_run(vec![live_at(10), ended_at(exited_at(15))]);
    let live = impl_run(vec![live_at(10)]);
    let continued_run = impl_run(vec![
        live_at(10),
        ended_at(exited_at(15)),
        continued("impl", 1, Some("go on")),
    ]);

    assert_eq!(done.end_restore_point, Some(base()));
    assert_eq!(exited.end_restore_point, Some(base()));
    assert_eq!(live.end_restore_point, None);
    assert_eq!(continued_run.end_restore_point, None);
}

#[test]
fn a_live_run_has_no_end() {
    let run = impl_run(vec![live_at(10)]);

    assert_eq!(run.started, Some(at(10)));
    assert_eq!(run.ended, None);
}

#[test]
fn an_exited_run_ends_when_its_terminal_did() {
    let run = impl_run(vec![live_at(10), exited_at(15)]);

    assert_eq!(run.started, Some(at(10)));
    assert_eq!(run.ended, Some(at(15)));
}

#[test]
fn a_continued_run_keeps_its_start() {
    let run = impl_run(vec![
        live_at(10),
        exited_at(15),
        continued("impl", 1, Some("go on")),
    ]);
    assert_eq!(run.started, Some(at(10)));
    assert_eq!(run.ended, None);

    let run = impl_run(vec![
        live_at(10),
        exited_at(15),
        continued("impl", 1, Some("go on")),
        live_at(30),
    ]);
    assert_eq!(run.started, Some(at(10)));
    assert_eq!(run.ended, None);

    let run = impl_run(vec![
        live_at(10),
        exited_at(15),
        continued("impl", 1, Some("go on")),
        live_at(30),
        done_at(40),
    ]);
    assert_eq!(run.started, Some(at(10)));
    assert_eq!(run.ended, Some(at(40)));
}

/// Closing a phase ends its unfinished runs with no outcome, even one
/// whose terminal never started.
#[test]
fn a_run_closed_before_it_started_has_an_end_and_no_start() {
    let run = impl_run(vec![PatchEvent::RunDone {
        key: key("impl", 1),
        outcome: None,
        handoff: None,
        restore_point: None,
        at: at(20),
    }]);

    assert_eq!(run.started, None);
    assert_eq!(run.ended, Some(at(20)));
}

#[test]
fn a_pending_run_has_neither() {
    let run = impl_run(vec![]);

    assert_eq!(run.started, None);
    assert_eq!(run.ended, None);
}

// Close without an ask (#235).

/// A person closes the open patch with no ask, at second 6.
fn close_now(resolution: Resolution, cleanup: Cleanup) -> PatchCommand {
    PatchCommand::Close {
        resolution,
        cleanup,
        by: By::Person,
        reason: CloseReason::Asked,
        now: at(6),
    }
}

/// The phase ended by a Close with no ask.
fn phase_ended_bare(n: u32) -> PatchEvent {
    PatchEvent::PhaseEnded {
        phase: phase(n),
        answer: None,
        at: at(6),
    }
}

/// impl#1 exited with no ask open: the daemon's ask is not in the log yet.
fn impl_exited_no_ask() -> Vec<PatchEvent> {
    let mut history = start_live(AGENT, "impl");
    history.push(run_exited("impl", 1));
    history
}

/// A question about impl#1 and a review about it, both open.
fn open_asks_on_live_run() -> Vec<PatchEvent> {
    let mut history = start_live(AGENT, "impl");
    for (n, kind) in [(10, AskKind::Question), (11, AskKind::Review)] {
        history.push(PatchEvent::AskOpened {
            ask: AskId::from_uuid(Uuid::from_u128(n)),
            kind,
            run: Some(key("impl", 1)),
            why: None,
            text: "open".to_string(),
            choices: vec![],
            at: at(2),
        });
    }
    history
}

#[test]
fn close_without_an_ask_ends_the_phase_and_the_patch() {
    let history = impl_exited_no_ask();

    let when = given::<Patch>(history.clone()).when(close_now(Resolution::Dropped, Cleanup::Keep));

    when.then([
        left_done("impl", 1),
        phase_ended_bare(1),
        closed(Resolution::Dropped, Cleanup::Keep),
    ]);
    let mut closed_log = history;
    closed_log.extend([
        left_done("impl", 1),
        phase_ended_bare(1),
        closed(Resolution::Dropped, Cleanup::Keep),
    ]);
    assert_eq!(fold(&closed_log).status(), Some(PatchStatus::Closed));
}

/// Close ends an exited run with no restore point of its own; the run's
/// diff still ends where its terminal exited.
#[test]
fn an_exited_run_keeps_its_end_point_after_the_patch_closes() {
    let mut history = impl_exited_no_ask();
    history.extend([
        left_done("impl", 1),
        phase_ended_bare(1),
        closed(Resolution::Dropped, Cleanup::Keep),
    ]);

    let run = fold(&history).runs().remove(0);

    assert_eq!(run.end_restore_point, Some(restore_point()));
}

#[test]
fn a_close_on_a_landed_branch_records_that_it_landed() {
    let when = given::<Patch>(impl_exited_no_ask()).when(PatchCommand::Close {
        resolution: Resolution::Done,
        cleanup: Cleanup::Delete,
        by: By::Patchbay,
        reason: CloseReason::Landed,
        now: at(6),
    });

    when.then([
        left_done("impl", 1),
        phase_ended_bare(1),
        PatchEvent::PatchClosed {
            resolution: Resolution::Done,
            cleanup: Cleanup::Delete,
            by: By::Patchbay,
            reason: CloseReason::Landed,
            at: at(6),
        },
    ])
    .then_wants([PatchWant::Cleanup]);
}

#[test]
fn close_with_a_next_ask_open_is_refused() {
    given::<Patch>(impl_ended())
        .when(close_now(Resolution::Done, Cleanup::Keep))
        .then_err(PatchError::NextAskOpen(ask_id()));
}

#[test]
fn close_ends_live_runs_with_no_outcome() {
    let mut history = start_live(AGENT, "impl");

    let events = act(&mut history, close_now(Resolution::Dropped, Cleanup::Keep));

    assert_eq!(
        events,
        [
            left_done("impl", 1),
            phase_ended_bare(1),
            closed(Resolution::Dropped, Cleanup::Keep),
        ]
    );
    // The terminal's exit arrives after the close: stale, it decides nothing.
    given::<Patch>(history)
        .when(exited_without_outcome("impl", 1, terminal_id()))
        .then([]);
}

#[test]
fn close_ends_a_run_that_never_started() {
    given::<Patch>(impl_pending())
        .when(close_now(Resolution::Dropped, Cleanup::Keep))
        .then([
            left_done("impl", 1),
            phase_ended_bare(1),
            closed(Resolution::Dropped, Cleanup::Keep),
        ]);
}

#[test]
fn close_clears_every_open_ask() {
    let mut history = open_asks_on_live_run();
    assert_eq!(fold(&history).status(), Some(PatchStatus::NeedsYou));

    act(&mut history, close_now(Resolution::Dropped, Cleanup::Keep));

    let state = fold(&history);
    assert_eq!(state.status(), Some(PatchStatus::Closed));
    assert!(state.asks.is_empty(), "{:?}", state.asks);
    assert_eq!(wants_but_conductor(&state), []);
}

#[test]
fn close_on_a_closed_patch_is_refused() {
    given::<Patch>(closed_with(impl_ended(), Cleanup::Keep))
        .when(close_now(Resolution::Done, Cleanup::Keep))
        .then_err(PatchError::PatchClosed);
}

#[test]
fn close_without_an_ask_on_an_unopened_patch_is_refused() {
    given::<Patch>([])
        .when(close_now(Resolution::Done, Cleanup::Keep))
        .then_err(PatchError::NotOpened);
}

#[test]
fn close_without_an_ask_ends_the_pause() {
    let mut history = paused_after(impl_exited_no_ask());
    act(&mut history, close_now(Resolution::Dropped, Cleanup::Keep));

    assert_eq!(fold(&history).status(), Some(PatchStatus::Closed));
    act(&mut history, reopen());

    assert_eq!(fold(&history).status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn a_patch_closed_without_an_ask_reopens_into_the_same_phase() {
    let mut history = impl_exited_no_ask();
    act(&mut history, close_now(Resolution::Dropped, Cleanup::Keep));

    let events = act(&mut history, reopen());

    assert_eq!(events, [reopened(), reopen_ask(Some(key("impl", 1)))]);
    given::<Patch>(history)
        .when(answer(None, close(Resolution::Done, Cleanup::Keep)))
        .then([
            answered(None, close(Resolution::Done, Cleanup::Keep)),
            phase_ended(1),
            closed(Resolution::Done, Cleanup::Keep),
        ]);
}

#[test]
fn a_patch_closed_without_an_ask_and_deleted_does_not_reopen() {
    given::<Patch>({
        let mut history = impl_exited_no_ask();
        act(
            &mut history,
            close_now(Resolution::Dropped, Cleanup::Delete),
        );
        history
    })
    .when(reopen())
    .then_err(PatchError::Deleted);
}

// qa (#235): close without an ask.

#[test]
fn qa_close_under_review_ends_the_run_and_its_review() {
    let mut history = impl_reviewing(AGENT);

    let events = act(&mut history, close_now(Resolution::Dropped, Cleanup::Keep));

    assert_eq!(
        events,
        [
            left_done("impl", 1),
            phase_ended_bare(1),
            closed(Resolution::Dropped, Cleanup::Keep),
        ]
    );
    let state = fold(&history);
    assert!(state.asks.is_empty(), "{:?}", state.asks);
    assert_eq!(wants_but_conductor(&state), []);
    // The review's terminal exits once the daemon ends it: stale.
    given::<Patch>(history)
        .when(exited_without_outcome("impl", 1, terminal_id()))
        .then([]);
}

#[test]
fn qa_limit_reached_after_close_changes_nothing() {
    let mut history = start_live(AGENT, "impl");
    act(&mut history, close_now(Resolution::Dropped, Cleanup::Keep));

    given::<Patch>(history)
        .when(limit_reached(terminal_id()))
        .then([]);
}

#[test]
fn qa_turn_ended_in_the_closed_runs_terminal_changes_nothing() {
    // The person closes while the agent is mid-turn: its Stop hook reports
    // from the terminal the close left before the daemon ends it.
    let mut history = start_live(AGENT, "impl");
    act(&mut history, close_now(Resolution::Dropped, Cleanup::Keep));

    given::<Patch>(history)
        .when(turn_ended("impl", 1, None, true))
        .then([]);
}

#[test]
fn qa_close_without_an_ask_with_delete_wants_only_cleanup() {
    let mut history = start_live(AGENT, "impl");
    act(
        &mut history,
        close_now(Resolution::Dropped, Cleanup::Delete),
    );

    assert_eq!(wants_but_conductor(&fold(&history)), [PatchWant::Cleanup]);
    given::<Patch>(history)
        .when(PatchCommand::WorkdirRemoved { now: at(7) })
        .then([PatchEvent::WorkdirRemoved { at: at(7) }]);
}

#[test]
fn qa_close_with_a_failed_workdir_ask_open_is_refused() {
    let history = workdir_failed(AGENT);
    let ask = fold(&history).asks[0].ask;

    given::<Patch>(history)
        .when(close_now(Resolution::Dropped, Cleanup::Keep))
        .then_err(PatchError::NextAskOpen(ask));
}

#[test]
fn qa_close_before_the_workdir_is_ready_closes_with_no_runs() {
    given::<Patch>(opened(AGENT))
        .when(close_now(Resolution::Dropped, Cleanup::Keep))
        .then([
            phase_ended_bare(1),
            closed(Resolution::Dropped, Cleanup::Keep),
        ])
        .then_wants([]);
}

#[test]
fn qa_close_ends_every_unfinished_run_in_spawn_order_and_leaves_done_ones() {
    // tc#2 is live; plan#1, impl#1, tc#1, impl#2 are done.
    let mut history = tc_2_live();

    let events = act(&mut history, close_now(Resolution::Dropped, Cleanup::Keep));

    assert_eq!(
        events,
        [
            left_done("tc", 2),
            phase_ended_bare(1),
            closed(Resolution::Dropped, Cleanup::Keep),
        ]
    );
}

#[test]
fn qa_a_closed_running_patch_reopens_and_continues_its_run() {
    let mut history = start_live(AGENT, "impl");
    history.push(session_bound("impl", 1, session(1)));
    act(&mut history, close_now(Resolution::Dropped, Cleanup::Keep));
    act(&mut history, reopen());

    act(&mut history, answer(None, continue_()));

    let wants = wants_but_conductor(&fold(&history));
    assert!(
        wants
            .iter()
            .any(|want| matches!(want, PatchWant::Run { .. })),
        "{wants:?}"
    );
}

#[test]
fn qa_patchbay_reopens_a_bare_closed_patch_at_most_three_times() {
    let mut history = impl_exited_no_ask();
    act(&mut history, close_now(Resolution::Dropped, Cleanup::Keep));
    for round in 0..3 {
        act(
            &mut history,
            PatchCommand::Reopen {
                by: By::Patchbay,
                ask: ask_id(),
                now: at(7),
            },
        );
        act(
            &mut history,
            answer(None, close(Resolution::Done, Cleanup::Keep)),
        );
        assert_eq!(fold(&history).automatic_reopens, round + 1);
    }
    given::<Patch>(history)
        .when(PatchCommand::Reopen {
            by: By::Patchbay,
            ask: ask_id(),
            now: at(7),
        })
        .then_err(PatchError::ReopenCapNeedsPerson);
}

proptest! {
    /// Any walk of terminal starts and exits, reports, answers, pauses,
    /// closes with no ask and reopens over FEATURE: the log folded again or
    /// read back from JSON gives the live state; at most one `next` ask is
    /// open; and right after a close with no ask the patch is closed, has
    /// no open ask, every run of its phase is done, and it wants at most
    /// its Cleanup.
    #[test]
    fn qa_close_without_an_ask_walk_keeps_the_patch_whole(
        picks in prop::collection::vec(any::<(u8, u8)>(), 1..80),
    ) {
        let mut history = opened(FEATURE);
        history.push(workdir_was_ready());
        let mut live = fold(&history);
        for (i, (pick, how)) in picks.iter().enumerate() {
            let n = u128::try_from(i).unwrap() + 100;
            let fresh = AskId::from_uuid(Uuid::from_u128(n));
            let terminal = TerminalId::from_uuid(Uuid::from_u128(n));
            let now = at(i64::try_from(i).unwrap() + 10);
            let by = if how % 2 == 0 { By::Person } else { By::Patchbay };
            let pending = live
                .runs
                .iter()
                .find(|(_, run)| matches!(run.state, RunState::Pending { .. }))
                .map(|(key, _)| key.clone());
            let running = live.runs.iter().find_map(|(key, run)| match run.state {
                RunState::Live { terminal } => Some((key.clone(), terminal)),
                _ => None,
            });
            let left = live
                .runs
                .iter()
                .find_map(|(key, run)| run.left.last().map(|t| (key.clone(), *t)));
            let next = live
                .asks
                .iter()
                .find(|open| open.kind == AskKind::Next)
                .map(|open| open.ask);
            let outcome = match how % 3 {
                0 => Some(Outcome::Success),
                1 => Some(Outcome::Fail),
                _ => None,
            };
            let action = match how / 2 % 4 {
                0 => continue_(),
                1 => rerun(),
                2 => follow_up("feature", FEATURE),
                _ => close(Resolution::Dropped, Cleanup::Keep),
            };
            let cleanup = if how / 8 % 4 == 0 { Cleanup::Delete } else { Cleanup::Keep };
            let command = match pick % 8 {
                0 => match pending {
                    Some(key) => PatchCommand::TerminalStarted {
                        key,
                        terminal,
                        restore_point: Some(restore_point()),
                        now,
                    },
                    None => continue,
                },
                1 | 2 => match running {
                    Some((key, terminal)) => PatchCommand::TerminalExited {
                        reason: None,
                        exit: None,
                        key,
                        terminal,
                        outcome,
                        handoff: None,
                        restore_point: Some(restore_point()),
                        ask: fresh,
                        now,
                    },
                    None => continue,
                },
                3 => match next {
                    Some(ask) => PatchCommand::Answer {
                        ask,
                        choice: None,
                        text: None,
                        action,
                        review: None,
                        next: fresh,
                        by,
                        via: Via::App,
                        now,
                    },
                    None => continue,
                },
                4 => PatchCommand::Close {
                    resolution: Resolution::Dropped,
                    cleanup,
                    by,
                    reason: CloseReason::Asked,
                    now,
                },
                5 => PatchCommand::Reopen { by, ask: fresh, now },
                6 => if how % 2 == 0 {
                    PatchCommand::Pause { by, now }
                } else {
                    PatchCommand::Resume { by, now }
                },
                _ => match left {
                    Some((key, terminal)) => PatchCommand::TerminalExited {
                        reason: None,
                        exit: None,
                        key,
                        terminal,
                        outcome,
                        handoff: None,
                        restore_point: Some(restore_point()),
                        ask: fresh,
                        now,
                    },
                    None => continue,
                },
            };
            let was_closed = live.closed.is_some();
            let Ok(events) = Patch::decide(&live, &command) else { continue };
            if was_closed && matches!(command, PatchCommand::TerminalExited { .. }) {
                prop_assert_eq!(&events, &Vec::<PatchEvent>::new());
            }
            history.extend(events.clone());
            live = events.iter().fold(live, Patch::evolve);
            prop_assert_eq!(&fold(&history), &live);
            let read: Vec<PatchEvent> = history
                .iter()
                .map(|event| PatchEvent::from_json(event.to_json()).unwrap())
                .collect();
            prop_assert_eq!(&fold(&read), &live);
            let next_asks = live.asks.iter().filter(|open| open.kind == AskKind::Next).count();
            prop_assert!(next_asks <= 1, "{:?}", live.asks);
            if matches!(command, PatchCommand::Close { .. }) {
                prop_assert_eq!(live.status(), Some(PatchStatus::Closed));
                prop_assert!(live.asks.is_empty(), "{:?}", live.asks);
                let phase = live.phase.as_ref().unwrap().number;
                for (key, run) in &live.runs {
                    if key.phase == phase {
                        prop_assert_eq!(&run.state, &RunState::Done, "{}", key);
                    }
                }
                let wants = wants_but_conductor(&live);
                let expected = if cleanup == Cleanup::Delete { vec![PatchWant::Cleanup] } else { vec![] };
                prop_assert_eq!(wants, expected);
            }
        }
    }
}

// A success end finishes the phase (#310): no `next` ask, and the next
// message needs none.

/// AGENT's impl#1 ended with `success`, which no edge routes on: the phase
/// finished.
fn impl_finished() -> Vec<PatchEvent> {
    let mut history = impl_ran_from(Some(base()));
    history.push(done("impl", 1, Outcome::Success));
    history
}

/// A person sends the next message through the app, at second 6.
fn proceed(text: Option<&str>, action: Action) -> PatchCommand {
    PatchCommand::Proceed {
        text: text.map(str::to_string),
        action,
        by: By::Person,
        via: Via::App,
        now: at(6),
    }
}

/// What `proceed` records: an answer with no ask.
fn proceeded(text: Option<&str>, action: &Action) -> PatchEvent {
    PatchEvent::Answered {
        ask: None,
        choice: None,
        text: text.map(str::to_string),
        action: Some(ActionTaken::from(action)),
        review: None,
        by: By::Person,
        via: Via::App,
        at: at(6),
    }
}

fn phase_ended_unasked(n: u32) -> PatchEvent {
    PatchEvent::PhaseEnded {
        phase: phase(n),
        answer: None,
        at: at(6),
    }
}

/// REVIEWED, but no edge leaves impl.
const REVIEWED_END: &str = r#"
name = "reviewed-end"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
review = { by = "human" }
"#;

#[test]
fn a_success_end_finishes_the_phase_without_an_ask() {
    let mut history = start_live(AGENT, "impl");

    let events = act(&mut history, terminal_exited("impl", 1, Outcome::Success));

    assert_eq!(events, [done("impl", 1, Outcome::Success)]);
    let state = fold(&history);
    assert_eq!(state.status(), Some(PatchStatus::Finished));
    assert_eq!(wants_but_conductor(&state), []);
}

#[test]
fn a_fail_end_still_opens_a_next_ask() {
    let mut history = start_live(AGENT, "impl");

    let events = act(&mut history, terminal_exited("impl", 1, Outcome::Fail));

    assert_eq!(
        events,
        [
            done("impl", 1, Outcome::Fail),
            next_ask(
                "impl",
                1,
                Why::Ended(Outcome::Fail),
                "run `p1/impl#1` ended with `fail`",
            ),
        ]
    );
    assert_eq!(fold(&history).status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn continue_on_a_finished_phase_needs_no_ask() {
    let when = given::<Patch>(impl_finished()).when(proceed(Some("Go on"), Action::Continue));

    when.then([
        proceeded(Some("Go on"), &Action::Continue),
        PatchEvent::RunSpawned {
            key: key("impl", 2),
            parent: None,
            by: SpawnedBy::Answer { ask: None },
            seq: 2,
            note: None,
            session: Some(session(1)),
            at: at(6),
        },
    ]);
}

#[test]
fn follow_up_and_close_on_a_finished_phase_need_no_ask() {
    let follow = follow_up("agent", AGENT).unwrap();
    let close = close(Resolution::Done, Cleanup::Keep).unwrap();

    given::<Patch>(impl_finished())
        .when(proceed(Some("t"), follow.clone()))
        .then([
            proceeded(Some("t"), &follow),
            phase_ended_unasked(1),
            phase_started(2, "agent", AGENT, Origin::Brief, Some("t")),
            PatchEvent::RunSpawned {
                key: key_in(2, "impl", 1),
                parent: None,
                by: SpawnedBy::Answer { ask: None },
                seq: 2,
                note: None,
                session: None,
                at: at(6),
            },
        ]);
    given::<Patch>(impl_finished())
        .when(proceed(None, close.clone()))
        .then([
            proceeded(None, &close),
            phase_ended_unasked(1),
            closed(Resolution::Done, Cleanup::Keep),
        ]);
}

#[test]
fn proceed_before_the_phase_finished_is_refused() {
    given::<Patch>(start_live(AGENT, "impl"))
        .when(proceed(Some("Go on"), Action::Continue))
        .then_err(PatchError::NotFinished);
    given::<Patch>(impl_ended())
        .when(proceed(Some("Go on"), Action::Continue))
        .then_err(PatchError::NotFinished);
}

#[test]
fn a_reviewed_step_waits_on_review_before_it_finishes() {
    let mut history = start_live(REVIEWED_END, "impl");
    history.push(session_bound("impl", 1, session(1)));

    act(&mut history, valid_stop("impl", 1));

    assert_eq!(fold(&history).status(), Some(PatchStatus::NeedsYou));
    let events = act(&mut history, approve());
    assert_eq!(
        events,
        [approved(), reviewed_done("impl", 1, Some(Outcome::Success))]
    );
    assert_eq!(fold(&history).status(), Some(PatchStatus::Finished));
}

#[test]
fn reopening_a_finished_patch_shows_it_finished_again() {
    let close = close(Resolution::Done, Cleanup::Keep).unwrap();
    let mut history = impl_finished();
    act(&mut history, proceed(None, close));
    assert_eq!(fold(&history).status(), Some(PatchStatus::Closed));

    let events = act(&mut history, reopen());

    assert_eq!(events, [reopened()]);
    assert_eq!(fold(&history).status(), Some(PatchStatus::Finished));
}

proptest! {
    /// A finished patch wants nothing that acts, paused or not (D43).
    #[test]
    fn a_finished_patch_wants_nothing_that_acts(
        picks in prop::collection::vec(any::<bool>(), 0..20),
    ) {
        let mut history = impl_finished();
        for pausing in picks {
            act(&mut history, if pausing { pause() } else { resume() });
            let state = fold(&history);
            prop_assert!(wants_but_conductor(&state).is_empty(), "{:?}", wants_but_conductor(&state));
        }
    }
}

// Permission asks (#215).

fn permission_request_in(terminal: TerminalId) -> PatchCommand {
    PatchCommand::PermissionRequested {
        key: key("impl", 1),
        terminal,
        text: "Bash: cargo publish".to_string(),
        ask: ask_id(),
        now: at(3),
    }
}

fn permission_asked() -> PatchEvent {
    PatchEvent::AskOpened {
        ask: ask_id(),
        kind: AskKind::Permission,
        run: Some(key("impl", 1)),
        why: None,
        text: "Bash: cargo publish".to_string(),
        choices: vec![
            "allow".to_string(),
            "always".to_string(),
            "deny".to_string(),
        ],
        at: at(3),
    }
}

fn permission_answer(choice: Option<&str>, text: Option<&str>) -> PatchCommand {
    PatchCommand::Answer {
        ask: ask_id(),
        choice: choice.map(str::to_string),
        text: text.map(str::to_string),
        action: None,
        review: None,
        next: other_ask_id(),
        by: By::Person,
        via: Via::App,
        now: at(6),
    }
}

fn permission_answered(choice: &str, text: Option<&str>) -> PatchEvent {
    PatchEvent::Answered {
        ask: Some(ask_id()),
        choice: Some(choice.to_string()),
        text: text.map(str::to_string),
        action: None,
        review: None,
        by: By::Person,
        via: Via::App,
        at: at(6),
    }
}

fn other_ask_id() -> AskId {
    AskId::from_uuid(Uuid::from_u128(20))
}

/// impl#1 live with its permission ask open.
fn permission_open() -> Vec<PatchEvent> {
    let mut history = start_live(AGENT, "impl");
    history.push(permission_asked());
    history
}

#[test]
fn permission_request_opens_a_permission_ask() {
    let when = given::<Patch>(start_live(AGENT, "impl")).when(permission_request_in(terminal_id()));

    let then = when.then([permission_asked()]);

    then.then_wants([run_want("impl", 1), PatchWant::Ask { ask: ask_id() }]);
    let mut log = start_live(AGENT, "impl");
    log.push(permission_asked());
    assert_eq!(fold(&log).status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn a_permission_ask_offers_allow_always_deny() {
    let when = given::<Patch>(start_live(AGENT, "impl")).when(permission_request_in(terminal_id()));

    when.then([permission_asked()]);

    let PatchEvent::AskOpened { choices, .. } = permission_asked() else {
        panic!("an ask");
    };
    assert_eq!(choices, ["allow", "always", "deny"]);
}

#[test]
fn always_takes_no_text() {
    given::<Patch>(permission_open())
        .when(permission_answer(Some("always"), Some("sure")))
        .then_err(PatchError::AnswerDoesntFit(ask_id()));
    given::<Patch>(permission_open())
        .when(permission_answer(Some("always"), None))
        .then([permission_answered("always", None)]);
}

#[test]
fn permission_request_in_a_stale_terminal_changes_nothing() {
    given::<Patch>(impl_exited_no_ask())
        .when(permission_request_in(terminal_id()))
        .then([]);
}

#[test]
fn second_permission_request_while_one_is_open_is_rejected() {
    given::<Patch>(permission_open())
        .when(permission_request_in(terminal_id()))
        .then_err(PatchError::HarnessAskOpen(ask_id()));
}

#[test]
fn answering_a_permission_ask_keeps_the_run_live() {
    let when = given::<Patch>(permission_open()).when(permission_answer(Some("allow"), None));

    when.then([permission_answered("allow", None)])
        .then_wants([run_want("impl", 1)]);
}

#[test]
fn terminal_end_closes_an_open_permission_ask() {
    let mut log = permission_open();
    log.push(run_exited("impl", 1));

    given::<Patch>(log).then_wants([]);
}

#[test]
fn a_pause_closes_an_open_permission_ask() {
    let mut log = permission_open();
    log.push(PatchEvent::PatchPaused {
        by: By::Person,
        at: at(4),
    });

    given::<Patch>(log)
        .when(permission_answer(Some("allow"), None))
        .then_err(PatchError::AskNotOpen(ask_id()));
}

#[test]
fn deny_text_is_the_agents_reason() {
    given::<Patch>(permission_open())
        .when(permission_answer(Some("deny"), Some("not on main")))
        .then([permission_answered("deny", Some("not on main"))]);
}

#[test]
fn allow_with_text_is_rejected() {
    given::<Patch>(permission_open())
        .when(permission_answer(Some("allow"), Some("sure")))
        .then_err(PatchError::AnswerDoesntFit(ask_id()));
}

#[test]
fn answer_after_the_run_ended_is_rejected() {
    let mut log = permission_open();
    log.push(run_exited("impl", 1));

    given::<Patch>(log)
        .when(permission_answer(Some("allow"), None))
        .then_err(PatchError::AskNotOpen(ask_id()));
}

#[test]
fn permission_ask_uses_no_cap_and_opens_no_next_ask() {
    // tc#2 asks for permission, is allowed, then fails: it routes to the
    // `impl` cap exactly as it does without the permission ask.
    let permission = other_ask_id();
    let mut log = tc_2_live();
    let request = PatchCommand::PermissionRequested {
        key: key("tc", 2),
        terminal: terminal_id(),
        text: "Bash: cargo publish".to_string(),
        ask: permission,
        now: at(3),
    };
    let asked = PatchEvent::AskOpened {
        ask: permission,
        kind: AskKind::Permission,
        run: Some(key("tc", 2)),
        why: None,
        text: "Bash: cargo publish".to_string(),
        choices: vec![
            "allow".to_string(),
            "always".to_string(),
            "deny".to_string(),
        ],
        at: at(3),
    };
    given::<Patch>(log.clone())
        .when(request)
        .then([asked.clone()]);
    log.push(asked);
    let answer = PatchCommand::Answer {
        ask: permission,
        choice: Some("allow".to_string()),
        text: None,
        action: None,
        review: None,
        next: ask_id(),
        by: By::Person,
        via: Via::App,
        now: at(3),
    };
    let allowed = PatchEvent::Answered {
        ask: Some(permission),
        choice: Some("allow".to_string()),
        text: None,
        action: None,
        review: None,
        by: By::Person,
        via: Via::App,
        at: at(3),
    };
    given::<Patch>(log.clone())
        .when(answer)
        .then([allowed.clone()])
        .then_wants([run_want("tc", 2)]);
    log.push(allowed);

    let when = given::<Patch>(log).when(terminal_exited("tc", 2, Outcome::Fail));

    when.then([
        done("tc", 2, Outcome::Fail),
        taken("tc", 2, 3, Outcome::Fail),
        next_ask("impl", 2, Why::Cap, "`impl` has had all 2 of its runs"),
    ])
    .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn permission_answer_other_than_allow_or_deny_is_rejected() {
    let mut with_action = permission_answer(Some("allow"), None);
    if let PatchCommand::Answer { action, .. } = &mut with_action {
        *action = Some(Action::Continue);
    }
    let mut with_review = permission_answer(Some("allow"), None);
    if let PatchCommand::Answer { review, .. } = &mut with_review {
        *review = Some(ReviewAnswer::Approve);
    }
    let bad = [
        permission_answer(Some("maybe"), None),
        permission_answer(None, None),
        permission_answer(None, Some("go")),
        with_action,
        with_review,
    ];

    for cmd in bad {
        given::<Patch>(permission_open())
            .when(cmd)
            .then_err(PatchError::AnswerDoesntFit(ask_id()));
    }
}

#[test]
fn a_run_that_is_done_closes_its_open_permission_ask() {
    let mut log = permission_open();
    log.push(left_done("impl", 1));
    let wants = fold(&log).wants();

    assert!(
        !wants.contains(&PatchWant::Ask { ask: ask_id() }),
        "{wants:?}"
    );
}

#[test]
fn a_permission_ask_stays_open_and_answerable_across_a_stop_block_and_a_review() {
    // Neither ends the run: its harness still holds the ask's hook.
    let stops = [
        blocked("impl", 1, "fill the handoff"),
        review_requested("impl", 1, Outcome::Success, ReviewScope::Run),
    ];

    for stop in stops {
        let mut log = permission_open();
        log.push(stop);
        let state = fold(&log);

        assert!(
            state.wants().contains(&PatchWant::Ask { ask: ask_id() }),
            "closed by a stop"
        );
        given::<Patch>(log)
            .when(permission_answer(Some("allow"), None))
            .then([permission_answered("allow", None)]);
    }
}

#[test]
fn a_reviewed_run_whose_process_is_gone_closes_its_open_permission_ask() {
    // `claude -p` exited with a background subagent's request open: no hook
    // is left to answer.
    let mut log = start_live(REVIEWED, "impl");
    log.push(permission_asked());
    let review = AskId::from_uuid(Uuid::from_u128(77));
    let mut exit = turn_ended("impl", 1, check("impl", 1, FILLED), false);
    if let PatchCommand::TurnEnded { ask, .. } = &mut exit {
        *ask = review;
    }

    act(&mut log, exit);

    let mut asks = fold(&log).wants();
    asks.retain(|want| matches!(want, PatchWant::Ask { .. }));
    assert_eq!(asks, [PatchWant::Ask { ask: review }]);
}

proptest! {
    /// Whatever a harness and a person do to a reviewed run, it asks one
    /// thing at a time, only while it is live and unpaused, and the log
    /// replays to the same state.
    #[test]
    fn qa_a_harness_ask_is_open_only_while_its_run_is_live(
        picks in prop::collection::vec(0..11_u8, 0..30),
    ) {
        let mut log = start_live(REVIEWED, "impl");
        log.push(session_bound("impl", 1, session(1)));
        let mut live = fold(&log);
        for (n, pick) in picks.into_iter().enumerate() {
            let id = AskId::from_uuid(Uuid::from_u128(1000 + n as u128));
            let open = |kind| log.iter().rev().find_map(|event| match event {
                PatchEvent::AskOpened { ask, kind: asked, .. }
                    if *asked == kind && live.has_open_ask(*ask) => Some(*ask),
                _ => None,
            });
            let review = |answer, text: Option<&str>| {
                let mut cmd = permission_answer(None, text);
                if let PatchCommand::Answer { ask, review, next, .. } = &mut cmd {
                    *ask = open(AskKind::Review).unwrap_or(id);
                    *review = Some(answer);
                    *next = id;
                }
                cmd
            };
            let mut cmd = match pick {
                0 | 1 => permission_request_in(terminal_id()),
                2 => valid_stop("impl", 1),
                3 => turn_ended("impl", 1, check("impl", 1, FILLED), false),
                4 => turn_ended("impl", 1, None, true),
                5 => exited_without_outcome("impl", 1, terminal_id()),
                6 => {
                    let mut cmd = permission_answer(Some("allow"), None);
                    if let PatchCommand::Answer { ask, .. } = &mut cmd {
                        *ask = open(AskKind::Permission).unwrap_or(id);
                    }
                    cmd
                }
                7 => review(ReviewAnswer::Approve, None),
                8 => pause(),
                9 => resume(),
                _ => limit_reached(terminal_id()),
            };
            match &mut cmd {
                PatchCommand::PermissionRequested { ask, .. }
                | PatchCommand::TurnEnded { ask, .. }
                | PatchCommand::TerminalExited { ask, .. }
                | PatchCommand::LimitReached { ask, .. } => *ask = id,
                _ => {}
            }
            let Ok(events) = Patch::decide(&live, &cmd) else { continue };
            for event in events {
                live = Patch::evolve(live, &event);
                log.push(event);
            }
            let asked = log.iter().filter(|event| matches!(event,
                PatchEvent::AskOpened { ask, kind: AskKind::Permission, .. }
                    if live.has_open_ask(*ask))).count();
            let is_live = matches!(
                live.run(&key("impl", 1)).map(|run| &run.state),
                Ok(RunState::Live { .. })
            );
            prop_assert!(asked <= usize::from(is_live), "{asked} asked: {log:#?}");
            prop_assert_eq!(&fold(&log), &live);
        }
    }
}

#[test]
fn qa_changes_on_a_run_whose_permission_is_open_leave_no_ask_behind() {
    // The daemon refuses this while a hook waits; after a crash none does,
    // and the answer can come before the dead terminal is noticed.
    let mut log = impl_reviewing(REVIEWED);
    let permission = other_ask_id();
    let mut request = permission_request_in(terminal_id());
    if let PatchCommand::PermissionRequested { ask, .. } = &mut request {
        *ask = permission;
    }
    act(&mut log, request);
    let mut changes = permission_answer(None, Some("rename X"));
    if let PatchCommand::Answer { review, next, .. } = &mut changes {
        *review = Some(ReviewAnswer::Changes { fresh: false });
        *next = AskId::from_uuid(Uuid::from_u128(77));
    }

    act(&mut log, changes);

    assert!(
        !fold(&log).has_open_ask(permission),
        "the run waits for a new terminal: no hook is left to answer"
    );
}

#[test]
fn qa_changes_typed_in_the_terminal_leave_the_permission_open_and_answerable() {
    let mut log = impl_reviewing(REVIEWED);
    let permission = other_ask_id();
    let mut request = permission_request_in(terminal_id());
    if let PatchCommand::PermissionRequested { ask, .. } = &mut request {
        *ask = permission;
    }
    act(&mut log, request);
    let mut changes = permission_answer(None, Some("rename X"));
    if let PatchCommand::Answer {
        review, next, via, ..
    } = &mut changes
    {
        *review = Some(ReviewAnswer::Changes { fresh: false });
        *next = AskId::from_uuid(Uuid::from_u128(77));
        *via = Via::Terminal;
    }

    act(&mut log, changes);

    assert!(
        fold(&log).has_open_ask(permission),
        "the run is still live, and so is the hook"
    );
    let mut allow = permission_answer(Some("allow"), None);
    if let PatchCommand::Answer { ask, .. } = &mut allow {
        *ask = permission;
    }
    act(&mut log, allow);
    assert!(!fold(&log).has_open_ask(permission));
}

#[test]
fn closed_patch_ignores_a_late_permission_request() {
    let mut log = impl_exited_no_ask();
    log.extend([
        left_done("impl", 1),
        phase_ended_bare(1),
        closed(Resolution::Dropped, Cleanup::Keep),
    ]);

    given::<Patch>(log)
        .when(permission_request_in(terminal_id()))
        .then([]);
}

#[test]
fn replay_of_a_permission_ask_equals_live_state() {
    // Live: each command decided against the state the previous ones built.
    let commands = [
        permission_request_in(terminal_id()),
        permission_answer(Some("deny"), Some("no")),
        terminal_exited("impl", 1, Outcome::Success),
    ];
    let mut live = fold(&start_live(AGENT, "impl"));
    let mut log = start_live(AGENT, "impl");
    let mut seen_open = false;
    for cmd in commands {
        let events = Patch::decide(&live, &cmd).expect("command fits");
        for event in events {
            live = Patch::evolve(live, &event);
            log.push(event);
        }
        seen_open |= live.wants().contains(&PatchWant::Ask { ask: ask_id() });
    }

    let replayed = fold(&log);

    assert!(seen_open, "the permission ask was open while live");
    assert!(log.contains(&permission_answered("deny", Some("no"))));
    assert_eq!(replayed, live);
}

// The hook went away (#219).

fn permission_released_in(terminal: TerminalId) -> PatchCommand {
    PatchCommand::HarnessAskReleased {
        key: key("impl", 1),
        terminal,
        now: at(6),
    }
}

#[test]
fn a_hook_that_goes_away_closes_the_ask_as_a_deny_by_patchbay() {
    given::<Patch>(permission_open())
        .when(permission_released_in(terminal_id()))
        .then([PatchEvent::Answered {
            ask: Some(ask_id()),
            choice: Some("deny".to_string()),
            text: None,
            action: None,
            review: None,
            by: By::Patchbay,
            via: Via::Harness,
            at: at(6),
        }]);
}

#[test]
fn a_release_with_no_open_ask_changes_nothing() {
    given::<Patch>(start_live(AGENT, "impl"))
        .when(permission_released_in(terminal_id()))
        .then([]);
}

#[test]
fn a_release_from_a_stale_terminal_changes_nothing() {
    given::<Patch>(impl_exited_no_ask())
        .when(permission_released_in(terminal_id()))
        .then([]);
}

#[test]
fn a_late_answer_after_a_release_is_refused_as_closed() {
    let mut log = permission_open();
    log.push(PatchEvent::Answered {
        ask: Some(ask_id()),
        choice: Some("deny".to_string()),
        text: None,
        action: None,
        review: None,
        by: By::Patchbay,
        via: Via::Harness,
        at: at(6),
    });

    given::<Patch>(log)
        .when(permission_answer(Some("allow"), None))
        .then_err(PatchError::AskNotOpen(ask_id()));
}

#[test]
fn the_next_request_after_a_closed_ask_opens_a_new_one() {
    let mut log = permission_open();
    log.push(permission_answered("deny", None));
    let request = PatchCommand::PermissionRequested {
        key: key("impl", 1),
        terminal: terminal_id(),
        text: "Bash: cargo publish".to_string(),
        ask: other_ask_id(),
        now: at(7),
    };

    given::<Patch>(log)
        .when(request)
        .then([PatchEvent::AskOpened {
            ask: other_ask_id(),
            kind: AskKind::Permission,
            run: Some(key("impl", 1)),
            why: None,
            text: "Bash: cargo publish".to_string(),
            choices: vec![
                "allow".to_string(),
                "always".to_string(),
                "deny".to_string(),
            ],
            at: at(7),
        }]);
}

// Question asks (#409).

fn question_asked_in(terminal: TerminalId, ask: AskId) -> PatchCommand {
    PatchCommand::QuestionAsked {
        key: key("impl", 1),
        terminal,
        text: "Which color do you prefer?".to_string(),
        choices: vec!["Red".to_string(), "Blue".to_string()],
        ask,
        now: at(3),
    }
}

fn color_question() -> PatchEvent {
    PatchEvent::AskOpened {
        ask: ask_id(),
        kind: AskKind::Question,
        run: Some(key("impl", 1)),
        why: None,
        text: "Which color do you prefer?".to_string(),
        choices: vec!["Red".to_string(), "Blue".to_string()],
        at: at(3),
    }
}

/// impl#1 live with its question ask open.
fn question_open() -> Vec<PatchEvent> {
    let mut history = start_live(AGENT, "impl");
    history.push(color_question());
    history
}

#[test]
fn question_asked_opens_a_question_ask() {
    let when =
        given::<Patch>(start_live(AGENT, "impl")).when(question_asked_in(terminal_id(), ask_id()));

    let then = when.then([color_question()]);

    then.then_wants([run_want("impl", 1), PatchWant::Ask { ask: ask_id() }]);
    assert_eq!(fold(&question_open()).status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn a_second_harness_ask_on_a_run_is_refused() {
    given::<Patch>(question_open())
        .when(question_asked_in(terminal_id(), other_ask_id()))
        .then_err(PatchError::HarnessAskOpen(ask_id()));
    given::<Patch>(question_open())
        .when(permission_request_in(terminal_id()))
        .then_err(PatchError::HarnessAskOpen(ask_id()));
    given::<Patch>(permission_open())
        .when(question_asked_in(terminal_id(), other_ask_id()))
        .then_err(PatchError::HarnessAskOpen(ask_id()));
}

#[test]
fn a_gone_question_hook_closes_its_ask_with_no_answer() {
    given::<Patch>(question_open())
        .when(permission_released_in(terminal_id()))
        .then([PatchEvent::Answered {
            ask: Some(ask_id()),
            choice: None,
            text: None,
            action: None,
            review: None,
            by: By::Patchbay,
            via: Via::Harness,
            at: at(6),
        }]);
}

#[test]
fn a_run_that_exits_takes_its_question_ask_with_it() {
    let mut history = question_open();
    history.push(run_exited("impl", 1));

    given::<Patch>(history)
        .when(permission_answer(Some("Blue"), None))
        .then_err(PatchError::AskNotOpen(ask_id()));
}

#[test]
fn a_late_question_from_a_stale_terminal_changes_nothing() {
    given::<Patch>(impl_exited_no_ask())
        .when(question_asked_in(terminal_id(), ask_id()))
        .then([]);
}

// Patch terminals (#440, D54).

fn open_shell(terminal: TerminalId) -> PatchCommand {
    PatchCommand::OpenTerminal {
        terminal,
        kind: TerminalKind::Shell,
        session: None,
        now: at(8),
    }
}

fn close_terminal(terminal: TerminalId) -> PatchCommand {
    PatchCommand::CloseTerminal {
        terminal,
        now: at(9),
    }
}

fn shell_opened(terminal: TerminalId) -> PatchEvent {
    PatchEvent::TerminalOpened {
        terminal,
        kind: TerminalKind::Shell,
        session: None,
        at: at(8),
    }
}

fn shell_closed(terminal: TerminalId, second: i64) -> PatchEvent {
    PatchEvent::TerminalClosed {
        terminal,
        at: at(second),
    }
}

/// The start step's run is live and the shell tab of `terminal_id` is open.
fn with_shell() -> Vec<PatchEvent> {
    let mut history = start_live(AGENT, "impl");
    history.push(shell_opened(other_terminal_id()));
    history
}

#[test]
fn opening_a_shell_tab_records_terminal_opened() {
    let when = given::<Patch>(start_live(AGENT, "impl")).when(open_shell(other_terminal_id()));

    when.then([shell_opened(other_terminal_id())]);
}

#[test]
fn a_closed_patch_opens_no_terminal() {
    let mut history = start_live(AGENT, "impl");
    history.push(closed(Resolution::Done, Cleanup::Keep));

    let when = given::<Patch>(history).when(open_shell(other_terminal_id()));

    when.then_err(PatchError::PatchClosed);
}

#[test]
fn a_patch_opens_no_terminal_before_its_workdir_is_ready() {
    let when = given::<Patch>(opened(AGENT)).when(open_shell(other_terminal_id()));

    when.then_err(PatchError::WorkdirNotReady);
}

#[test]
fn an_agent_kind_is_no_patch_terminal() {
    let when = given::<Patch>(with_workdir(AGENT)).when(PatchCommand::OpenTerminal {
        terminal: other_terminal_id(),
        kind: TerminalKind::Agent,
        session: None,
        now: at(8),
    });

    when.then_err(PatchError::NotAPatchTerminal);
}

#[test]
fn only_the_conductors_terminal_has_a_session() {
    let when = given::<Patch>(with_workdir(AGENT)).when(PatchCommand::OpenTerminal {
        terminal: other_terminal_id(),
        kind: TerminalKind::Shell,
        session: Some(session(1)),
        now: at(8),
    });

    when.then_err(PatchError::SessionWithoutConductor);
}

#[test]
fn a_terminal_id_the_patch_used_is_taken() {
    let run = given::<Patch>(start_live(AGENT, "impl")).when(open_shell(terminal_id()));
    let tab = given::<Patch>(with_shell()).when(open_shell(other_terminal_id()));

    run.then_err(PatchError::TerminalTaken(terminal_id()));
    tab.then_err(PatchError::TerminalTaken(other_terminal_id()));
}

#[test]
fn closing_a_shell_tab_records_terminal_closed() {
    let when = given::<Patch>(with_shell()).when(close_terminal(other_terminal_id()));

    when.then([shell_closed(other_terminal_id(), 9)]);
}

#[test]
fn closing_a_terminal_twice_is_refused() {
    let mut history = with_shell();
    history.push(shell_closed(other_terminal_id(), 9));

    let twice = given::<Patch>(history).when(close_terminal(other_terminal_id()));
    let never = given::<Patch>(with_shell()).when(close_terminal(third_terminal_id()));

    twice.then_err(PatchError::TerminalAlreadyClosed(other_terminal_id()));
    never.then_err(PatchError::UnknownTerminal(third_terminal_id()));
}

#[test]
fn closing_the_patch_closes_its_open_patch_terminals_first() {
    let mut history = start_live(AGENT, "impl");
    history.extend([
        done("impl", 1, Outcome::Success),
        shell_opened(other_terminal_id()),
        shell_opened(third_terminal_id()),
        shell_closed(third_terminal_id(), 9),
    ]);
    let delete = PatchCommand::Close {
        resolution: Resolution::Done,
        cleanup: Cleanup::Keep,
        by: By::Person,
        reason: CloseReason::Asked,
        now: at(6),
    };

    let when = given::<Patch>(history).when(delete);

    when.then([
        PatchEvent::PhaseEnded {
            phase: PhaseNumber::FIRST,
            answer: None,
            at: at(6),
        },
        shell_closed(other_terminal_id(), 6),
        closed(Resolution::Done, Cleanup::Keep),
    ]);
}

/// Every way a patch closes writes `TerminalClosed` before `PatchClosed`.
#[test]
fn a_close_answer_and_a_close_message_close_the_patch_terminals_too() {
    let action = Action::Close {
        resolution: Resolution::Done,
        cleanup: Cleanup::Keep,
    };
    let mut asking = with_shell();
    asking.extend([
        done("impl", 1, Outcome::Fail),
        next_ask("impl", 1, Why::Ended(Outcome::Fail), "ended"),
    ]);
    let mut finished = with_shell();
    finished.push(done("impl", 1, Outcome::Success));

    for events in [
        accepted(
            &asking,
            PatchCommand::Answer {
                ask: ask_id(),
                choice: None,
                text: None,
                action: Some(action.clone()),
                review: None,
                next: ask_id(),
                by: By::Person,
                via: Via::Cli,
                now: at(6),
            },
        ),
        accepted(
            &finished,
            PatchCommand::Proceed {
                text: None,
                action,
                by: By::Person,
                via: Via::Cli,
                now: at(6),
            },
        ),
    ] {
        let shell = events
            .iter()
            .position(|event| *event == shell_closed(other_terminal_id(), 6));
        let patch = events
            .iter()
            .position(|event| matches!(event, PatchEvent::PatchClosed { .. }));
        assert!(shell.is_some() && shell < patch, "{events:?}");
    }
}

#[test]
fn a_patch_terminal_is_no_run_and_spends_no_cap() {
    let before = fold(&start_live(AGENT, "impl"));

    let after = fold(&with_shell());

    assert_eq!(after.runs(), before.runs());
    assert_eq!(after.status(), before.status());
    assert_eq!(after.summary(), before.summary());
    assert_eq!(wants_but_conductor(&after), wants_but_conductor(&before));
    let tabs = after.patch_terminals();
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].kind, TerminalKind::Shell);
    assert_eq!((tabs[0].opened, tabs[0].closed), (at(8), None));
}

#[test]
fn pausing_leaves_patch_terminals_open() {
    let pause = PatchCommand::Pause {
        by: By::Person,
        now: at(9),
    };

    let mut history = with_shell();
    history.extend(accepted(&history, pause));

    assert_eq!(fold(&history).patch_terminals()[0].closed, None);
}

fn accepted(history: &[PatchEvent], command: PatchCommand) -> Vec<PatchEvent> {
    Patch::decide(&fold(history), &command).expect("accepted")
}

#[test]
fn terminal_opened_and_closed_round_trip_through_the_log() {
    let conductor = PatchEvent::TerminalOpened {
        terminal: terminal_id(),
        kind: TerminalKind::Conductor,
        session: Some(session(1)),
        at: at(8),
    };

    for (event_type, event) in [
        ("TerminalOpened", shell_opened(terminal_id())),
        ("TerminalOpened", conductor),
        ("TerminalClosed", shell_closed(terminal_id(), 9)),
    ] {
        let json = event.to_json();

        assert_eq!(json["type"], event_type);
        assert_eq!(json["v"], 1);
        assert_eq!(PatchEvent::from_json(json), Ok(event));
    }
}

#[test]
fn the_conductor_cannot_go_past_a_run_cap() {
    for action in [rerun(), Some(Action::Continue)] {
        given::<Patch>(impl_capped())
            .when(answer_by(None, action, By::Conductor))
            .then_err(PatchError::CapNeedsPerson(step("impl")));
    }
}
