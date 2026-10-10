//! Acceptance tests for the Patch decider as decide / evolve / wants (#140):
//! opening a patch, spawning and routing runs, and `next` asks; a `next`
//! ask's options and suggestion (#141); the v4 run lifecycle (#166).

use std::path::PathBuf;

use jiff::Timestamp;
use proptest::prelude::*;
use uuid::Uuid;

use super::answer::{Suggestion, options};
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
        outcome: Some(outcome),
        restore_point: Some(restore_point()),
        ask: ask_id(),
        now: at(3),
    }
}

fn exited_without_outcome(id: &str, n: u32, terminal: TerminalId) -> PatchCommand {
    PatchCommand::TerminalExited {
        key: key(id, n),
        terminal,
        outcome: None,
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

/// Every answer, Resume first: a `next` ask on a resumable run.
const EVERY_ANSWER: [AnswerOption; 5] = [
    AnswerOption::Resume,
    AnswerOption::Retry,
    AnswerOption::SetOutcome,
    AnswerOption::FollowUp,
    AnswerOption::Close,
];

/// Every answer but Resume: a `next` ask on a run that can't be resumed.
const NO_RESUME: [AnswerOption; 4] = [
    AnswerOption::Retry,
    AnswerOption::SetOutcome,
    AnswerOption::FollowUp,
    AnswerOption::Close,
];

fn suggested(option: AnswerOption) -> Suggestion {
    Suggestion {
        option,
        prefill: None,
    }
}

/// Retry, its note from run `id#n`'s Known gaps.
fn retry_with_known_gaps(id: &str, n: u32) -> Suggestion {
    Suggestion {
        option: AnswerOption::Retry,
        prefill: Some(Prefill::Note {
            from: NoteSource::KnownGaps,
            key: key(id, n),
        }),
    }
}

fn close_done_keep() -> Suggestion {
    Suggestion {
        option: AnswerOption::Close,
        prefill: Some(Prefill::Close {
            resolution: Resolution::Done,
            cleanup: Cleanup::Keep,
        }),
    }
}

/// A `next` ask about run `id#n`, offering `options` and suggesting `suggestion`.
fn ask_about(
    id: &str,
    n: u32,
    why: Why,
    text: &str,
    options: &[AnswerOption],
    suggestion: Suggestion,
    second: i64,
) -> PatchEvent {
    PatchEvent::AskOpened {
        ask: ask_id(),
        kind: AskKind::Next,
        key: Some(key(id, n)),
        why: Some(why),
        options: options.to_vec(),
        suggested: Some(suggestion.option),
        prefill: suggestion.prefill,
        text: text.to_string(),
        at: at(second),
    }
}

/// The `next` ask after done run `id#n`: a done run never resumes.
fn next_ask(id: &str, n: u32, why: Why, text: &str, suggestion: Suggestion) -> PatchEvent {
    ask_about(id, n, why, text, &NO_RESUME, suggestion, 3)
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
        key: key(id, n),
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
        resume: session.map(Resume::Session),
        message: message.map(str::to_string),
    }
}

fn run_want(id: &str, n: u32) -> PatchWant {
    PatchWant::Run {
        key: key(id, n),
        resume: None,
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
            "run `s1/plan#1` ended with `fail`, and no edge leaves `plan` on it",
            retry_with_known_gaps("plan", 1),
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
            close_done_keep(),
        ),
    ])
    .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn open_next_ask_makes_the_patch_need_you() {
    let mut history = start_live(AGENT, "impl");
    history.extend([
        done("impl", 1, Outcome::Success),
        next_ask(
            "impl",
            1,
            Why::Ended(Outcome::Success),
            "ended",
            close_done_keep(),
        ),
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
        next_ask(
            "tc",
            2,
            Why::Cap,
            "`impl` has had all 2 of its runs",
            retry_with_known_gaps("impl", 2),
        ),
    ])
    .then_wants([PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn cap_records_edge_then_opens_next_ask() {
    let when = given::<Patch>(tc_2_live()).when(terminal_exited("tc", 2, Outcome::Fail));

    when.then([
        done("tc", 2, Outcome::Fail),
        taken("tc", 2, 3, Outcome::Fail),
        next_ask(
            "tc",
            2,
            Why::Cap,
            "`impl` has had all 2 of its runs",
            retry_with_known_gaps("impl", 2),
        ),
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
        outcome: Some(Outcome::Success),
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
            patch: patch_id(),
            workflow: workflow.clone(),
            brief: Brief::new("brief"),
            workdir: WorkdirSpec::Worktree,
            branch: branch(),
            autonomy: Autonomy::Auto,
            now: at(0),
        };
        // Each run's live terminal; the exited runs Continue can bring back.
        let mut live: BTreeMap<RunKey, TerminalId> = BTreeMap::new();
        let mut continuable = std::collections::BTreeSet::new();
        let mut bound = std::collections::BTreeSet::new();
        for (i, pick) in picks.iter().enumerate() {
            let events = Patch::decide(&state, &command).unwrap();
            for event in &events {
                state = Patch::evolve(state, event);
                match event {
                    PatchEvent::SessionBound { key, .. } => {
                        bound.insert(key.clone());
                    }
                    PatchEvent::RunExited { key, .. } => {
                        live.remove(key);
                        if bound.contains(key) || kind_of(key) == StepKind::Shell {
                            continuable.insert(key.clone());
                        }
                    }
                    PatchEvent::RunDone { key, .. } => {
                        live.remove(key);
                    }
                    PatchEvent::RunContinued { key, .. } => {
                        continuable.remove(key);
                    }
                    _ => {}
                }
            }
            let wants = Patch::wants(&state);
            prop_assert!(!wants.is_empty(), "no wants after {:?}", events);

            let id = u128::try_from(i).unwrap() + 100;
            let ask = AskId::from_uuid(Uuid::from_u128(id));
            let run = wants.iter().find_map(|want| match want {
                PatchWant::Run { key, .. } => Some(key.clone()),
                _ => None,
            });
            command = match (wants.first(), run) {
                (Some(PatchWant::Workdir), _) => workdir_ready(),
                (_, Some(key)) => match live.get(&key) {
                    Some(_) if pick % 5 == 0 => PatchCommand::Interrupted {
                        key,
                        by: By::Person,
                        now: at(4),
                    },
                    // Exits without an outcome come often, so Continue does too.
                    Some(terminal) if pick % 5 == 1 => PatchCommand::TerminalExited {
                        outcome: None,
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
                    Some(terminal) => PatchCommand::TerminalExited {
                        outcome: Some(outcome_for(kind_of(&key), *pick)),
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
                // Only asks are left: continue an exited run, if one can be;
                // nothing answers an ask yet (#167).
                _ => match continuable.iter().next() {
                    Some(key) => PatchCommand::Continue {
                        text: (kind_of(key) == StepKind::Agent).then(|| "Go on".to_string()),
                        key: key.clone(),
                        by: By::Person,
                        now: at(6),
                    },
                    None => break,
                },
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

fn continue_run(id: &str, n: u32, text: Option<&str>) -> PatchCommand {
    PatchCommand::Continue {
        key: key(id, n),
        text: text.map(str::to_string),
        by: By::Person,
        now: at(6),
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

/// The `next` ask after run `id#n` exited: Resume when it can go on as the
/// same run, else Retry.
fn exited_ask(id: &str, n: u32, resumable: bool) -> PatchEvent {
    let (options, option) = if resumable {
        (EVERY_ANSWER.to_vec(), AnswerOption::Resume)
    } else {
        (NO_RESUME.to_vec(), AnswerOption::Retry)
    };
    let text = format!("run `{}` exited before it was done", key(id, n));
    ask_about(id, n, Why::Exited, &text, &options, suggested(option), 5)
}

/// AGENT's impl run 1 was live in `terminal_id()`, with `bound` as its
/// session, and its terminal exited without an outcome.
fn impl_exited(bound: Option<SessionId>) -> Vec<PatchEvent> {
    let mut history = start_live(AGENT, "impl");
    let resumable = bound.is_some();
    history.extend(bound.map(|bound| session_bound("impl", 1, bound)));
    history.extend([run_exited("impl", 1), exited_ask("impl", 1, resumable)]);
    history
}

/// SHELL's tc run 1 exited without an outcome.
fn tc_exited() -> Vec<PatchEvent> {
    let mut history = start_live(SHELL, "tc");
    history.extend([run_exited("tc", 1), exited_ask("tc", 1, true)]);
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

    when.then([run_exited("impl", 1), exited_ask("impl", 1, true)])
        .then_wants([PatchWant::Ask { ask: ask_id() }]);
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
fn continue_on_an_exited_run_resumes_its_session_with_the_text() {
    let when = given::<Patch>(impl_exited(Some(session(1)))).when(continue_run(
        "impl",
        1,
        Some("Use the cache"),
    ));

    when.then([continued("impl", 1, Some("Use the cache"))])
        .then_wants([
            resume_want("impl", 1, Some(session(1)), Some("Use the cache")),
            PatchWant::Ask { ask: ask_id() },
        ]);
}

#[test]
fn exited_run_wants_no_terminal_until_continued() {
    let mut continued_run = impl_exited(Some(session(1)));
    continued_run.push(continued("impl", 1, None));

    given::<Patch>(impl_exited(Some(session(1)))).then_wants([PatchWant::Ask { ask: ask_id() }]);
    given::<Patch>(continued_run).then_wants([
        resume_want("impl", 1, Some(session(1)), None),
        PatchWant::Ask { ask: ask_id() },
    ]);
}

#[test]
fn continue_on_an_agent_run_without_a_session_is_rejected() {
    let when = given::<Patch>(impl_exited(None)).when(continue_run("impl", 1, Some("Go on")));

    when.then_err(PatchError::NoSessionToContinue(key("impl", 1)));
}

#[test]
fn continue_leaves_the_next_ask_open() {
    let mut continued_run = impl_exited(Some(session(1)));
    continued_run.push(continued("impl", 1, Some("Go on")));

    let state = fold(&continued_run);

    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
    assert!(
        Patch::wants(&state).contains(&PatchWant::Ask { ask: ask_id() }),
        "{:?}",
        Patch::wants(&state)
    );
}

#[test]
fn an_exit_while_a_next_ask_is_open_opens_no_second_one() {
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
        .when(continue_run("tc", 1, Some("Faster")))
        .then_err(PatchError::TextOnShellStep(key("tc", 1)));
    given::<Patch>(tc_exited())
        .when(continue_run("tc", 1, None))
        .then([continued("tc", 1, None)])
        .then_wants([run_want("tc", 1), PatchWant::Ask { ask: ask_id() }]);
}

#[test]
fn continue_on_a_run_that_isnt_exited_is_rejected() {
    given::<Patch>(impl_pending())
        .when(continue_run("impl", 1, None))
        .then_err(PatchError::RunNotExited(key("impl", 1)));
    given::<Patch>(start_live(AGENT, "impl"))
        .when(continue_run("impl", 1, None))
        .then_err(PatchError::RunNotExited(key("impl", 1)));
    given::<Patch>(plan_done())
        .when(continue_run("plan", 1, None))
        .then_err(PatchError::RunAlreadyDone(key("plan", 1)));
    given::<Patch>(impl_exited(Some(session(1))))
        .when(continue_run("impl", 2, None))
        .then_err(PatchError::UnknownRun(key("impl", 2)));
}

#[test]
fn continued_run_that_finishes_routes_as_usual() {
    let mut exited = start_live(FEATURE, "plan");
    exited.extend([
        session_bound("plan", 1, session(1)),
        run_exited("plan", 1),
        exited_ask("plan", 1, true),
        continued("plan", 1, Some("Go on")),
        live_in("plan", 1, other_terminal_id()),
    ]);

    let when = given::<Patch>(exited).when(PatchCommand::TerminalExited {
        key: key("plan", 1),
        terminal: other_terminal_id(),
        outcome: Some(Outcome::Success),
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
        exited_ask("tc", 1, true),
        continued("tc", 1, None),
        live_in("tc", 1, other_terminal_id()),
    ]);

    let when = given::<Patch>(continued_run).when(PatchCommand::TerminalExited {
        key: key("tc", 1),
        terminal: other_terminal_id(),
        outcome: Some(Outcome::Fail),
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
            key: key("impl", 1),
            terminal: terminal_id(),
            outcome: Some(Outcome::Success),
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

#[test]
fn exit_from_left_terminal_changes_nothing() {
    let mut history = impl_exited(Some(session(1)));
    history.extend([
        continued("impl", 1, Some("Use the cache")),
        live_in("impl", 1, other_terminal_id()),
    ]);
    let left_exit = |outcome: Option<Outcome>| PatchCommand::TerminalExited {
        key: key("impl", 1),
        terminal: terminal_id(),
        outcome,
        restore_point: None,
        ask: ask_id(),
        now: at(7),
    };

    given::<Patch>(history.clone())
        .when(left_exit(Some(Outcome::Success)))
        .then([]);
    given::<Patch>(history.clone())
        .when(left_exit(None))
        .then([]);
    given::<Patch>(history)
        .when(exited_without_outcome("impl", 1, third_terminal_id()))
        .then_err(PatchError::WrongTerminal(third_terminal_id()));
}

#[test]
fn start_from_left_terminal_changes_nothing() {
    let mut continued_run = impl_exited(Some(session(1)));
    continued_run.push(continued("impl", 1, Some("Use the cache")));

    let when = given::<Patch>(continued_run).when(terminal_started("impl", 1, terminal_id()));

    when.then([]).then_wants([
        resume_want("impl", 1, Some(session(1)), Some("Use the cache")),
        PatchWant::Ask { ask: ask_id() },
    ]);
}

#[test]
fn continued_run_goes_live_in_its_next_terminal() {
    let mut continued_run = impl_exited(Some(session(1)));
    continued_run.push(continued("impl", 1, None));

    let when = given::<Patch>(continued_run).when(terminal_started("impl", 1, other_terminal_id()));

    when.then([live_in("impl", 1, other_terminal_id())])
        .then_wants([run_want("impl", 1), PatchWant::Ask { ask: ask_id() }]);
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
        exited_ask("impl", 1, true),
    ]);

    given::<Patch>(bound)
        .when(session_started("impl", 1, session(2)))
        .then([session_bound("impl", 1, session(2))]);
    given::<Patch>(exited)
        .when(continue_run("impl", 1, None))
        .then([continued("impl", 1, None)])
        .then_wants([
            resume_want("impl", 1, Some(session(2)), None),
            PatchWant::Ask { ask: ask_id() },
        ]);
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
fn interrupt_and_continue_before_open_are_rejected() {
    given::<Patch>([])
        .when(interrupt("impl", 1, By::Person))
        .then_err(PatchError::NotOpened);
    given::<Patch>([])
        .when(continue_run("impl", 1, None))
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
        continue_run("impl", 1, Some("Go on")),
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
    assert_eq!(Patch::wants(&replayed), Patch::wants(&live));
    assert_eq!(Patch::wants(&live), [PatchWant::Ask { ask: ask_id() }]);
}

// A `next` ask's options and suggestion (#141).

#[test]
fn options_follow_run_state() {
    let mut continued_run = impl_exited(Some(session(1)));
    continued_run.push(continued("impl", 1, None));
    let mut ended = start_live(AGENT, "impl");
    ended.extend([
        done("impl", 1, Outcome::Success),
        next_ask(
            "impl",
            1,
            Why::Ended(Outcome::Success),
            "ended",
            close_done_keep(),
        ),
    ]);
    let mut capped = tc_2_live();
    capped.extend([
        done("tc", 2, Outcome::Fail),
        taken("tc", 2, 3, Outcome::Fail),
        next_ask(
            "tc",
            2,
            Why::Cap,
            "`impl` has had all 2 of its runs",
            retry_with_known_gaps("impl", 2),
        ),
    ]);

    let bound = fold(&impl_exited(Some(session(1)))).offered(ask_id());
    let unbound = fold(&impl_exited(None)).offered(ask_id());
    let shell = fold(&tc_exited()).offered(ask_id());
    let pending_again = fold(&continued_run).offered(ask_id());
    let done_run = fold(&ended).offered(ask_id());
    let cap = fold(&capped).offered(ask_id());
    let not_open = fold(&ended).offered(AskId::from_uuid(Uuid::from_u128(99)));

    assert_eq!(bound, EVERY_ANSWER, "exited agent with a bound session");
    assert_eq!(unbound, NO_RESUME, "exited agent, no session");
    assert_eq!(shell, EVERY_ANSWER, "exited shell step");
    assert_eq!(pending_again, NO_RESUME, "continued, so not exited");
    assert_eq!(done_run, NO_RESUME, "done after ended(outcome)");
    assert_eq!(cap, NO_RESUME, "done, then cap");
    assert_eq!(not_open, []);
}

#[test]
fn offered_is_options_of_the_run() {
    // `decide` and `offered` agree: one function says what a run offers.
    assert_eq!(options(true), EVERY_ANSWER);
    assert_eq!(options(false), NO_RESUME);
}

#[test]
fn next_ask_records_options_and_suggestion() {
    let shell_fails =
        given::<Patch>(start_live(SHELL, "tc")).when(terminal_exited("tc", 1, Outcome::Fail));
    let capped = given::<Patch>(tc_2_live()).when(terminal_exited("tc", 2, Outcome::Fail));

    let exited = given::<Patch>(start_live(AGENT, "impl")).when(exited_without_outcome(
        "impl",
        1,
        terminal_id(),
    ));

    exited.then([
        run_exited("impl", 1),
        ask_about(
            "impl",
            1,
            Why::Exited,
            "run `s1/impl#1` exited before it was done",
            &NO_RESUME,
            suggested(AnswerOption::Retry),
            5,
        ),
    ]);
    shell_fails.then([
        done("tc", 1, Outcome::Fail),
        next_ask(
            "tc",
            1,
            Why::Ended(Outcome::Fail),
            "run `s1/tc#1` ended with `fail`, and no edge leaves `tc` on it",
            Suggestion {
                option: AnswerOption::FollowUp,
                prefill: Some(Prefill::Instruct {
                    input: Some("Make `cargo test` pass".to_string()),
                }),
            },
        ),
    ]);
    capped.then([
        done("tc", 2, Outcome::Fail),
        taken("tc", 2, 3, Outcome::Fail),
        next_ask(
            "tc",
            2,
            Why::Cap,
            "`impl` has had all 2 of its runs",
            retry_with_known_gaps("impl", 2),
        ),
    ]);
}

// qa (#141): a `next` ask's options and suggestion against real sequences.

/// The `AskOpened` among `events`.
fn opened_ask(events: &[PatchEvent]) -> (Vec<AnswerOption>, Option<AnswerOption>, Option<Prefill>) {
    events
        .iter()
        .find_map(|event| match event {
            PatchEvent::AskOpened {
                options,
                suggested,
                prefill,
                ..
            } => Some((options.clone(), *suggested, prefill.clone())),
            _ => None,
        })
        .unwrap()
}

/// Decides `command` on `history`, checks the decided ask's options match
/// what the folded state then offers, and returns the ask.
fn decide_ask(
    history: &[PatchEvent],
    command: PatchCommand,
) -> (Vec<AnswerOption>, Option<AnswerOption>, Option<Prefill>) {
    let state = fold(history);
    let events = Patch::decide(&state, &command).unwrap();
    let after = events.iter().fold(state, Patch::evolve);
    let ask = opened_ask(&events);
    assert_eq!(
        after.offered(ask_id()),
        ask.0,
        "stored vs offered: {events:?}"
    );
    assert!(ask.0.contains(&ask.1.unwrap()), "suggestion not offered");
    ask
}

#[test]
fn qa_exited_agent_with_a_session_suggests_resume() {
    let mut history = start_live(AGENT, "impl");
    history.push(session_bound("impl", 1, session(1)));

    let ask = decide_ask(&history, exited_without_outcome("impl", 1, terminal_id()));

    assert_eq!(
        ask,
        (EVERY_ANSWER.to_vec(), Some(AnswerOption::Resume), None)
    );
}

#[test]
fn qa_interrupted_then_exited_agent_with_a_session_suggests_resume() {
    let mut history = start_live(AGENT, "impl");
    history.extend([
        session_bound("impl", 1, session(1)),
        interrupted("impl", 1, By::Person),
    ]);

    let ask = decide_ask(&history, exited_without_outcome("impl", 1, terminal_id()));

    assert_eq!(
        ask,
        (EVERY_ANSWER.to_vec(), Some(AnswerOption::Resume), None)
    );
}

#[test]
fn qa_exited_agent_without_a_session_offers_no_resume() {
    let history = start_live(AGENT, "impl");

    let ask = decide_ask(&history, exited_without_outcome("impl", 1, terminal_id()));

    assert_eq!(ask, (NO_RESUME.to_vec(), Some(AnswerOption::Retry), None));
}

#[test]
fn qa_exited_shell_step_suggests_resume() {
    let history = start_live(SHELL, "tc");

    let ask = decide_ask(&history, exited_without_outcome("tc", 1, terminal_id()));

    assert_eq!(
        ask,
        (EVERY_ANSWER.to_vec(), Some(AnswerOption::Resume), None)
    );
}

#[test]
fn qa_unrouted_success_on_a_shell_step_suggests_close_done_keep() {
    let history = start_live(SHELL, "tc");

    let ask = decide_ask(&history, terminal_exited("tc", 1, Outcome::Success));

    assert_eq!(
        ask,
        (
            NO_RESUME.to_vec(),
            Some(AnswerOption::Close),
            close_done_keep().prefill
        )
    );
}

#[test]
fn qa_unrouted_fail_on_an_agent_step_notes_its_own_known_gaps() {
    let history = start_live(AGENT, "impl");

    let ask = decide_ask(&history, terminal_exited("impl", 1, Outcome::Fail));

    let expected = retry_with_known_gaps("impl", 1);
    assert_eq!(
        ask,
        (NO_RESUME.to_vec(), Some(expected.option), expected.prefill)
    );
}

const SELF_LOOP: &str = r#"
name = "self-loop"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
max_runs = 2

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "impl"
to = "impl"
on = "fail"

[[edge]]
from = "impl"
to = "done"
"#;

#[test]
fn qa_self_loop_cap_notes_the_capped_runs_known_gaps() {
    let mut history = start_live(SELF_LOOP, "impl");
    history.extend([
        done("impl", 1, Outcome::Fail),
        taken("impl", 1, 0, Outcome::Fail),
        spawned("impl", 2, 2, 3),
        live("impl", 2),
    ]);

    let ask = decide_ask(&history, terminal_exited("impl", 2, Outcome::Fail));

    let expected = retry_with_known_gaps("impl", 2);
    assert_eq!(
        ask,
        (NO_RESUME.to_vec(), Some(expected.option), expected.prefill)
    );
}

#[test]
fn qa_replay_of_a_decided_ask_offers_what_it_stored() {
    // Fold the full decided log from scratch; the replayed state offers
    // exactly the stored options.
    let mut history = start_live(AGENT, "impl");
    history.push(session_bound("impl", 1, session(1)));
    let events = Patch::decide(
        &fold(&history),
        &exited_without_outcome("impl", 1, terminal_id()),
    )
    .unwrap();
    history.extend(events.clone());

    let replayed = fold(&history);

    assert_eq!(replayed.offered(ask_id()), opened_ask(&events).0);
}

proptest! {
    /// Any walk of starts, exits, interrupts and continues: every `next`
    /// ask decided offers, once folded, exactly what it stored, and
    /// suggests one of them.
    #[test]
    fn qa_every_decided_ask_offers_what_it_stored(
        workflow in generated_workflow(),
        picks in prop::collection::vec(any::<u8>(), 1..60),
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
        let mut live: BTreeMap<RunKey, TerminalId> = BTreeMap::new();
        let mut exited = std::collections::BTreeSet::new();
        for (i, pick) in picks.iter().enumerate() {
            let Ok(events) = Patch::decide(&state, &command) else { break };
            for event in &events {
                state = Patch::evolve(state, event);
            }
            for event in &events {
                match event {
                    PatchEvent::AskOpened { ask, options, suggested, .. } => {
                        prop_assert_eq!(&state.offered(*ask), options, "{:?}", events);
                        prop_assert!(options.contains(&suggested.unwrap()), "{:?}", events);
                    }
                    PatchEvent::RunExited { key, .. } => {
                        live.remove(key);
                        exited.insert(key.clone());
                    }
                    PatchEvent::RunDone { key, .. } => {
                        live.remove(key);
                    }
                    PatchEvent::RunContinued { key, .. } => {
                        exited.remove(key);
                    }
                    _ => {}
                }
            }
            let id = u128::try_from(i).unwrap() + 100;
            let ask = AskId::from_uuid(Uuid::from_u128(id));
            let wants = Patch::wants(&state);
            let run = wants.iter().find_map(|want| match want {
                PatchWant::Run { key, .. } => Some(key.clone()),
                _ => None,
            });
            command = match (wants.first(), run) {
                (Some(PatchWant::Workdir), _) => workdir_ready(),
                (_, Some(key)) => match live.get(&key) {
                    Some(_) if pick % 6 == 5 => PatchCommand::Interrupted {
                        key,
                        by: By::Person,
                        now: at(4),
                    },
                    Some(terminal) if pick % 6 == 4 => PatchCommand::TerminalExited {
                        outcome: None,
                        key,
                        terminal: *terminal,
                        restore_point: None,
                        ask,
                        now: at(5),
                    },
                    Some(_) if pick % 6 == 3 && kind_of(&key) == StepKind::Agent => {
                        PatchCommand::SessionStarted {
                            key,
                            session: session(u32::try_from(i).unwrap()),
                            harness: HarnessId::ClaudeCode,
                            version: "2.1.0".to_string(),
                            cwd: path(),
                            now: at(2),
                        }
                    }
                    Some(terminal) => PatchCommand::TerminalExited {
                        outcome: Some(outcome_for(kind_of(&key), *pick)),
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
                // Only asks are left: continue an exited run, if any; an
                // agent without a session rejects it and the walk ends.
                _ => match exited.iter().next() {
                    Some(key) => PatchCommand::Continue {
                        key: key.clone(),
                        text: None,
                        by: By::Person,
                        now: at(6),
                    },
                    None => break,
                },
            };
        }
    }
}

const LINT_LOOP: &str = r#"
name = "lint-loop"
start = "lint"

[[step]]
id = "lint"
kind = "shell"
command = "cargo clippy"
max_runs = 1

[[step]]
id = "fix"
kind = "agent"
harness = "claude-code"

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "lint"
to = "fix"
on = "fail"

[[edge]]
from = "lint"
to = "done"

[[edge]]
from = "fix"
to = "lint"
"#;

#[test]
fn cap_on_a_shell_step_suggests_retry_without_a_note() {
    let mut history = start_live(LINT_LOOP, "lint");
    history.extend([
        done("lint", 1, Outcome::Fail),
        taken("lint", 1, 0, Outcome::Fail),
        spawned("fix", 1, 2, 3),
        live("fix", 1),
    ]);

    let ask = decide_ask(&history, terminal_exited("fix", 1, Outcome::Success));

    assert_eq!(ask, (NO_RESUME.to_vec(), Some(AnswerOption::Retry), None));
}
