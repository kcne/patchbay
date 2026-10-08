//! Acceptance tests for starting a patch (#47), routing it on outcomes (#48)
//! and capping each step's runs (#139).

use std::path::PathBuf;

use jiff::Timestamp;
use uuid::Uuid;

use super::*;
use crate::decider::testing::given;
use crate::{Workflow, WorkflowId};

const AGENT: &str = r#"
name = "agent"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
"#;

const SHELL: &str = r#"
name = "shell"
start = "test"

[[step]]
id = "test"
kind = "shell"
command = "cargo test"
"#;

/// One reviewed agent step. The decider doesn't act on reviews yet (#142),
/// so tests reach its review ask through hand-written history.
const REVIEWED: &str = r#"
name = "reviewed"
start = "look"

[[step]]
id = "look"
kind = "agent"
harness = "claude-code"
review = { by = "human" }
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

fn workflow(text: &str) -> ValidWorkflow {
    let id = WorkflowId::new("test").unwrap();
    Workflow::from_toml(id, text).unwrap().validate().unwrap()
}

fn step(id: &str) -> StepId {
    StepId::new(id).unwrap()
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

fn at(second: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + second).unwrap()
}

fn branch() -> Branch {
    Branch::new("pb/rate-limit")
}

fn path() -> PathBuf {
    PathBuf::from("/worktrees/rate-limit")
}

fn start_patch(text: &str) -> PatchCommand {
    PatchCommand::StartPatch {
        patch: patch_id(),
        workflow: workflow(text),
        brief: Brief::new("Rate-limit the API"),
        branch: branch(),
        autonomy: Autonomy::Manual,
        now: at(0),
    }
}

fn patch_created(text: &str) -> PatchEvent {
    let workflow = workflow(text);
    PatchEvent::PatchCreated {
        patch: patch_id(),
        workflow_fingerprint: workflow.workflow().fingerprint(),
        workflow: Box::new(workflow),
        brief: Brief::new("Rate-limit the API"),
        branch: branch(),
        autonomy: Autonomy::Manual,
        at: at(0),
    }
}

fn worktree_requested() -> PatchEvent {
    PatchEvent::WorktreeRequested {
        branch: branch(),
        at: at(0),
    }
}

fn worktree_created() -> PatchCommand {
    PatchCommand::WorktreeCreated {
        path: path(),
        branch: branch(),
        ask: ask_id(),
        now: at(1),
    }
}

fn worktree_ready() -> PatchEvent {
    PatchEvent::WorktreeReady {
        path: path(),
        branch: branch(),
        at: at(1),
    }
}

fn step_entered(id: &str) -> PatchEvent {
    PatchEvent::StepEntered {
        step: step(id),
        run: RunNumber::FIRST,
        at: at(1),
    }
}

fn terminal_requested(id: &str, kind: TerminalKind) -> PatchEvent {
    PatchEvent::TerminalRequested {
        step: step(id),
        run: RunNumber::FIRST,
        kind,
        at: at(1),
    }
}

#[test]
fn start_patch_requests_worktree() {
    let when = given::<Patch>([]).when(start_patch(AGENT));

    when.then([patch_created(AGENT), worktree_requested()]);
}

#[test]
fn worktree_ready_enters_start_step_run_1() {
    let when =
        given::<Patch>([patch_created(AGENT), worktree_requested()]).when(worktree_created());

    when.then([
        worktree_ready(),
        step_entered("impl"),
        terminal_requested("impl", TerminalKind::Agent),
    ]);
}

#[test]
fn agent_step_requests_terminal() {
    let when =
        given::<Patch>([patch_created(AGENT), worktree_requested()]).when(worktree_created());

    when.then([
        worktree_ready(),
        step_entered("impl"),
        terminal_requested("impl", TerminalKind::Agent),
    ]);
}

#[test]
fn shell_step_requests_shell_terminal() {
    let when =
        given::<Patch>([patch_created(SHELL), worktree_requested()]).when(worktree_created());

    when.then([
        worktree_ready(),
        step_entered("test"),
        terminal_requested("test", TerminalKind::Shell),
    ]);
}

#[test]
fn reviewed_step_requests_its_terminal() {
    let when =
        given::<Patch>([patch_created(REVIEWED), worktree_requested()]).when(worktree_created());

    when.then([
        worktree_ready(),
        step_entered("look"),
        terminal_requested("look", TerminalKind::Agent),
    ]);
}

#[test]
fn route_step_requests_agent_terminal() {
    let when =
        given::<Patch>([patch_created(ROUTE), worktree_requested()]).when(worktree_created());

    when.then([
        worktree_ready(),
        step_entered("triage"),
        terminal_requested("triage", TerminalKind::Agent),
    ]);
}

#[test]
fn start_twice_is_error() {
    let when = given::<Patch>([patch_created(AGENT)]).when(start_patch(AGENT));

    when.then_err(PatchError::AlreadyStarted);
}

#[test]
fn worktree_created_before_start_is_error() {
    let when = given::<Patch>([]).when(worktree_created());

    when.then_err(PatchError::NotStarted);
}

#[test]
fn terminal_started_starts_run() {
    let history = [
        patch_created(AGENT),
        worktree_requested(),
        worktree_ready(),
        step_entered("impl"),
        terminal_requested("impl", TerminalKind::Agent),
    ];

    let when = given::<Patch>(history).when(PatchCommand::TerminalStarted {
        terminal: terminal_id(),
        now: at(2),
    });

    when.then([PatchEvent::RunStarted {
        terminal: terminal_id(),
        step: step("impl"),
        run: RunNumber::FIRST,
        at: at(2),
    }]);
}

#[test]
fn terminal_started_without_request_is_error() {
    let history = [
        patch_created(AGENT),
        worktree_requested(),
        worktree_ready(),
        step_entered("impl"),
    ];

    let when = given::<Patch>(history).when(PatchCommand::TerminalStarted {
        terminal: terminal_id(),
        now: at(2),
    });

    when.then_err(PatchError::NoTerminalRequested);
}

#[test]
fn every_event_is_version_1() {
    let events = [
        (patch_created(AGENT), "PatchCreated"),
        (worktree_requested(), "WorktreeRequested"),
        (worktree_ready(), "WorktreeReady"),
        (step_entered("impl"), "StepEntered"),
        (
            terminal_requested("impl", TerminalKind::Shell),
            "TerminalRequested",
        ),
        (
            PatchEvent::AskRaised {
                ask: ask_id(),
                kind: AskKind::Review,
                step: step("look"),
                run: RunNumber::FIRST,
                text: "Review look".to_string(),
                at: at(1),
            },
            "AskRaised",
        ),
        (
            PatchEvent::RunStarted {
                terminal: terminal_id(),
                step: step("impl"),
                run: RunNumber::FIRST,
                at: at(2),
            },
            "RunStarted",
        ),
        (finished("impl", 1, Outcome::Success), "RunFinished"),
        (taken(0, Outcome::Success), "EdgeTaken"),
        (
            PatchEvent::RunCapReached {
                step: step("impl"),
                at: at(3),
            },
            "RunCapReached",
        ),
        (PatchEvent::PatchHalted { at: at(3) }, "PatchHalted"),
        (PatchEvent::PatchCompleted { at: at(3) }, "PatchCompleted"),
    ];

    for (event, name) in events {
        assert_eq!(event.version(), 1, "{name}");
        assert_eq!(event.type_name(), name);
    }
}

// qa: edge cases beyond the acceptance tests.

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

fn terminal_started() -> PatchCommand {
    PatchCommand::TerminalStarted {
        terminal: terminal_id(),
        now: at(2),
    }
}

fn run_started(id: &str) -> PatchEvent {
    PatchEvent::RunStarted {
        terminal: terminal_id(),
        step: step(id),
        run: RunNumber::FIRST,
        at: at(2),
    }
}

#[test]
fn qa_worktree_created_twice_is_error() {
    let history = [
        patch_created(AGENT),
        worktree_requested(),
        worktree_ready(),
        step_entered("impl"),
        terminal_requested("impl", TerminalKind::Agent),
    ];

    given::<Patch>(history)
        .when(worktree_created())
        .then_err(PatchError::WorktreeAlreadyReady);
}

#[test]
fn qa_terminal_started_twice_is_error() {
    let history = [
        patch_created(AGENT),
        worktree_requested(),
        worktree_ready(),
        step_entered("impl"),
        terminal_requested("impl", TerminalKind::Agent),
        run_started("impl"),
    ];

    given::<Patch>(history)
        .when(terminal_started())
        .then_err(PatchError::NoTerminalRequested);
}

#[test]
fn qa_terminal_started_before_start_is_error() {
    given::<Patch>([])
        .when(terminal_started())
        .then_err(PatchError::NotStarted);
}

#[test]
fn qa_terminal_started_before_worktree_ready_is_error() {
    given::<Patch>([patch_created(AGENT), worktree_requested()])
        .when(terminal_started())
        .then_err(PatchError::NoTerminalRequested);
}

#[test]
fn qa_shell_terminal_started_starts_shell_run() {
    let history = [
        patch_created(SHELL),
        worktree_requested(),
        worktree_ready(),
        step_entered("test"),
        terminal_requested("test", TerminalKind::Shell),
    ];

    given::<Patch>(history)
        .when(terminal_started())
        .then([run_started("test")]);
}

#[test]
fn qa_start_twice_after_worktree_ready_is_error() {
    let history = [
        patch_created(AGENT),
        worktree_requested(),
        worktree_ready(),
        step_entered("impl"),
        terminal_requested("impl", TerminalKind::Agent),
        run_started("impl"),
    ];

    given::<Patch>(history)
        .when(start_patch(SHELL))
        .then_err(PatchError::AlreadyStarted);
}

#[test]
fn qa_fanout_start_step_is_unsupported() {
    given::<Patch>([patch_created(FANOUT), worktree_requested()])
        .when(worktree_created())
        .then_err(PatchError::UnsupportedStep(StepKind::Fanout));
}

#[test]
fn qa_unsupported_step_error_names_the_kind() {
    assert_eq!(
        PatchError::UnsupportedStep(StepKind::Fanout).to_string(),
        "a fanout step isn't supported yet"
    );
}

#[test]
fn qa_patch_created_pins_the_command_workflow_and_fingerprint() {
    let workflow = workflow(ROUTE);
    let cmd = PatchCommand::StartPatch {
        patch: patch_id(),
        workflow: workflow.clone(),
        brief: Brief::new("Rate-limit the API"),
        branch: branch(),
        autonomy: Autonomy::Manual,
        now: at(0),
    };

    let events = Patch::decide(&Patch::initial(), &cmd).unwrap();

    let PatchEvent::PatchCreated {
        workflow: pinned,
        workflow_fingerprint,
        ..
    } = &events[0]
    else {
        panic!("expected PatchCreated first, got {events:?}");
    };
    assert_eq!(**pinned, workflow);
    assert_eq!(*workflow_fingerprint, workflow.workflow().fingerprint());
    assert_ne!(
        *workflow_fingerprint,
        self::workflow(AGENT).workflow().fingerprint()
    );
}

#[test]
fn qa_every_event_at_is_its_timestamp() {
    let events = [
        (patch_created(AGENT), at(0)),
        (worktree_requested(), at(0)),
        (worktree_ready(), at(1)),
        (step_entered("impl"), at(1)),
        (terminal_requested("impl", TerminalKind::Agent), at(1)),
        (
            PatchEvent::AskRaised {
                ask: ask_id(),
                kind: AskKind::Review,
                step: step("look"),
                run: RunNumber::FIRST,
                text: "Review look".to_string(),
                at: at(1),
            },
            at(1),
        ),
        (run_started("impl"), at(2)),
        (finished("impl", 1, Outcome::Success), at(3)),
        (taken(0, Outcome::Success), at(3)),
        (
            PatchEvent::RunCapReached {
                step: step("impl"),
                at: at(4),
            },
            at(4),
        ),
        (PatchEvent::PatchHalted { at: at(5) }, at(5)),
        (PatchEvent::PatchCompleted { at: at(6) }, at(6)),
    ];

    for (event, expected) in events {
        assert_eq!(event.at(), expected, "{}", event.type_name());
    }
}

#[test]
fn qa_decided_events_replay_to_the_next_command() {
    // Fold what decide returned, rather than hand-written history.
    let mut state = Patch::initial();
    for cmd in [start_patch(SHELL), worktree_created(), terminal_started()] {
        let events = Patch::decide(&state, &cmd).unwrap();
        state = events.iter().fold(state, Patch::evolve);
    }

    assert_eq!(
        Patch::decide(&state, &terminal_started()),
        Err(PatchError::NoTerminalRequested)
    );
    assert_eq!(
        Patch::decide(&state, &worktree_created()),
        Err(PatchError::WorktreeAlreadyReady)
    );
}

#[test]
fn qa_brief_and_branch_keep_their_text() {
    assert_eq!(
        Brief::new("Rate-limit the API").as_str(),
        "Rate-limit the API"
    );
    assert_eq!(Branch::new(String::from("pb/x")).as_str(), "pb/x");
}

// inspect:

#[test]
fn start_patch_with_unsupported_start_step_is_error() {
    // Rejected before any worktree is requested.
    let when = given::<Patch>([]).when(start_patch(FANOUT));

    when.then_err(PatchError::UnsupportedStep(StepKind::Fanout));
}

#[test]
fn entered_step_is_the_current_step() {
    let history = [
        patch_created(REVIEWED),
        worktree_requested(),
        worktree_ready(),
        step_entered("look"),
        PatchEvent::AskRaised {
            ask: ask_id(),
            kind: AskKind::Review,
            step: step("look"),
            run: RunNumber::FIRST,
            text: "Review look".to_string(),
            at: at(1),
        },
    ];

    let state = history.iter().fold(Patch::initial(), Patch::evolve);

    let current = state.started.and_then(|started| started.current());
    assert_eq!(current, Some((step("look"), RunNumber::FIRST)));
}

// qa (recheck): the current step and the StartPatch kind check.

fn current(history: &[PatchEvent]) -> Option<(StepId, RunNumber)> {
    let state = history.iter().fold(Patch::initial(), Patch::evolve);
    state.started.and_then(|started| started.current())
}

#[test]
fn qa_start_patch_kind_check_comes_after_already_started() {
    // A started patch reports AlreadyStarted, whatever the new workflow is.
    given::<Patch>([patch_created(AGENT), worktree_requested()])
        .when(start_patch(FANOUT))
        .then_err(PatchError::AlreadyStarted);
}

#[test]
fn qa_no_current_step_before_the_worktree_is_ready() {
    assert_eq!(current(&[patch_created(AGENT), worktree_requested()]), None);
    assert_eq!(
        current(&[patch_created(AGENT), worktree_requested(), worktree_ready()]),
        None
    );
}

#[test]
fn qa_current_step_survives_run_started() {
    let history = [
        patch_created(AGENT),
        worktree_requested(),
        worktree_ready(),
        step_entered("impl"),
        terminal_requested("impl", TerminalKind::Agent),
        run_started("impl"),
    ];

    assert_eq!(current(&history), Some((step("impl"), RunNumber::FIRST)));
}

#[test]
fn qa_decided_events_set_the_current_step() {
    let mut state = Patch::initial();
    for cmd in [start_patch(ROUTE), worktree_created(), terminal_started()] {
        let events = Patch::decide(&state, &cmd).unwrap();
        state = events.iter().fold(state, Patch::evolve);
    }

    let current = state.started.and_then(|started| started.current());
    assert_eq!(current, Some((step("triage"), RunNumber::FIRST)));
}

// #48: routing a patch on its runs' outcomes.

/// plan → impl → tc → done, with two ways back to impl. impl may run twice;
/// tc is reviewed. Edges by `EdgeId`: 0 plan→impl, 1 impl→tc, 2 tc→done,
/// 3 tc→impl on fail, 4 tc→impl on changes.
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
review = { by = "human" }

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

[[edge]]
from = "tc"
to = "impl"
on = "changes"
"#;

fn run(n: u32) -> RunNumber {
    RunNumber::new(n).unwrap()
}

fn other_terminal_id() -> TerminalId {
    TerminalId::from_uuid(Uuid::from_u128(5))
}

fn next_ask_id() -> AskId {
    AskId::from_uuid(Uuid::from_u128(4))
}

/// A patch on `text` whose worktree is ready, followed by `events`.
fn ready(text: &str, events: impl IntoIterator<Item = Vec<PatchEvent>>) -> Vec<PatchEvent> {
    let mut history = vec![patch_created(text), worktree_requested(), worktree_ready()];
    history.extend(events.into_iter().flatten());
    history
}

/// Run `n` of a terminal step: entered, terminal requested and started.
fn ran(id: &str, n: u32, kind: TerminalKind) -> Vec<PatchEvent> {
    vec![
        PatchEvent::StepEntered {
            step: step(id),
            run: run(n),
            at: at(1),
        },
        PatchEvent::TerminalRequested {
            step: step(id),
            run: run(n),
            kind,
            at: at(1),
        },
        PatchEvent::RunStarted {
            terminal: terminal_id(),
            step: step(id),
            run: run(n),
            at: at(2),
        },
    ]
}

/// Run `n` of reviewed step `id` ran and waits for its review ask, as #142
/// will raise it.
fn in_review(id: &str, n: u32, kind: TerminalKind) -> Vec<PatchEvent> {
    let mut events = ran(id, n, kind);
    events.push(PatchEvent::AskRaised {
        ask: ask_id(),
        kind: AskKind::Review,
        step: step(id),
        run: run(n),
        text: format!("Review {id}"),
        at: at(2),
    });
    events
}

/// The REVIEWED patch's `look` run 1, waiting for its review.
fn look_in_review() -> Vec<PatchEvent> {
    ready(REVIEWED, [in_review("look", 1, TerminalKind::Agent)])
}

/// The event: run `n` of `id` ended with `outcome`.
fn finished(id: &str, n: u32, outcome: Outcome) -> PatchEvent {
    PatchEvent::RunFinished {
        step: step(id),
        run: run(n),
        outcome,
        at: at(3),
    }
}

fn taken(edge: u32, outcome: Outcome) -> PatchEvent {
    PatchEvent::EdgeTaken {
        edge: EdgeId::new(edge),
        outcome,
        at: at(3),
    }
}

/// Run `n` of `id` ended with `outcome` and the patch took `edge`.
fn routed(id: &str, n: u32, outcome: Outcome, edge: u32) -> Vec<PatchEvent> {
    vec![finished(id, n, outcome.clone()), taken(edge, outcome)]
}

/// The command: the run's terminal finished with `outcome`.
fn run_finished(outcome: Outcome) -> PatchCommand {
    PatchCommand::RunFinished {
        terminal: terminal_id(),
        outcome,
        ask: ask_id(),
        now: at(3),
    }
}

fn human_answered(outcome: Outcome) -> PatchCommand {
    PatchCommand::HumanAnswered {
        ask: ask_id(),
        outcome,
        next_ask: next_ask_id(),
        now: at(3),
    }
}

fn entered_at_3(id: &str, n: u32) -> PatchEvent {
    PatchEvent::StepEntered {
        step: step(id),
        run: run(n),
        at: at(3),
    }
}

fn agent_requested_at_3(id: &str, n: u32) -> PatchEvent {
    PatchEvent::TerminalRequested {
        step: step(id),
        run: run(n),
        kind: TerminalKind::Agent,
        at: at(3),
    }
}

fn halted_ask(ask: AskId, id: &str, n: u32, text: &str) -> PatchEvent {
    PatchEvent::AskRaised {
        ask,
        kind: AskKind::Halted,
        step: step(id),
        run: run(n),
        text: text.to_string(),
        at: at(3),
    }
}

/// impl ran once, tc failed and the patch looped back: impl run 2, then tc
/// run 2. impl has had both its runs.
fn tc_second_run() -> Vec<PatchEvent> {
    ready(
        FEATURE,
        [
            ran("impl", 1, TerminalKind::Agent),
            routed("impl", 1, Outcome::Success, 1),
            ran("tc", 1, TerminalKind::Shell),
            routed("tc", 1, Outcome::Fail, 3),
            ran("impl", 2, TerminalKind::Agent),
            routed("impl", 2, Outcome::Success, 1),
            ran("tc", 2, TerminalKind::Shell),
        ],
    )
}

#[test]
fn success_follows_default_edge() {
    let history = ready(FEATURE, [ran("plan", 1, TerminalKind::Agent)]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Success));

    when.then([
        finished("plan", 1, Outcome::Success),
        taken(0, Outcome::Success),
        entered_at_3("impl", 1),
        agent_requested_at_3("impl", 1),
    ]);
}

#[test]
fn fail_follows_fail_edge() {
    let history = ready(FEATURE, [ran("tc", 1, TerminalKind::Shell)]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Fail));

    when.then([
        finished("tc", 1, Outcome::Fail),
        taken(3, Outcome::Fail),
        entered_at_3("impl", 1),
        agent_requested_at_3("impl", 1),
    ]);
}

#[test]
fn changes_follows_changes_edge() {
    let when = given::<Patch>(tc_in_review()).when(human_answered(Outcome::Changes));

    when.then([
        finished("tc", 1, Outcome::Changes),
        taken(4, Outcome::Changes),
        entered_at_3("impl", 2),
        agent_requested_at_3("impl", 2),
    ]);
}

/// impl ran once and tc run 1 waits for its review.
fn tc_in_review() -> Vec<PatchEvent> {
    ready(
        FEATURE,
        [
            ran("impl", 1, TerminalKind::Agent),
            routed("impl", 1, Outcome::Success, 1),
            in_review("tc", 1, TerminalKind::Shell),
        ],
    )
}

#[test]
fn loop_increments_run_number() {
    let history = ready(
        FEATURE,
        [
            ran("impl", 1, TerminalKind::Agent),
            routed("impl", 1, Outcome::Success, 1),
            ran("tc", 1, TerminalKind::Shell),
        ],
    );

    let when = given::<Patch>(history).when(run_finished(Outcome::Fail));

    when.then([
        finished("tc", 1, Outcome::Fail),
        taken(3, Outcome::Fail),
        entered_at_3("impl", 2),
        agent_requested_at_3("impl", 2),
    ]);
}

/// The halted ask's text when `step` has had all `cap` of its runs.
fn run_cap_text(step: &str, cap: u32) -> String {
    format!("`{step}` has had all {cap} of its runs")
}

#[test]
fn entering_step_past_max_runs_halts_patch() {
    let when = given::<Patch>(tc_second_run()).when(run_finished(Outcome::Fail));

    when.then([
        finished("tc", 2, Outcome::Fail),
        PatchEvent::RunCapReached {
            step: step("impl"),
            at: at(3),
        },
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(ask_id(), "tc", 2, &run_cap_text("impl", 2)),
    ]);
}

/// `a` loops on itself on fail and may run 3 times; `b` and the workflow
/// allow one run. Edges by `EdgeId`: 0 a→a on fail, 1 a→b.
const CAPS: &str = r#"
name = "caps"
start = "a"
max_runs = 1

[[step]]
id = "a"
kind = "shell"
command = "cargo test"
max_runs = 3

[[step]]
id = "b"
kind = "shell"
command = "true"

[[edge]]
from = "a"
to = "a"
on = "fail"

[[edge]]
from = "a"
to = "b"
"#;

#[test]
fn max_runs_counts_each_step_on_its_own() {
    let a_twice = ready(
        CAPS,
        [
            ran("a", 1, TerminalKind::Shell),
            routed("a", 1, Outcome::Fail, 0),
            ran("a", 2, TerminalKind::Shell),
        ],
    );
    let mut a_thrice = a_twice.clone();
    a_thrice.extend(routed("a", 2, Outcome::Fail, 0));
    a_thrice.extend(ran("a", 3, TerminalKind::Shell));

    // a's own cap of 3 wins over the workflow's 1.
    let third = given::<Patch>(a_twice).when(run_finished(Outcome::Fail));
    // a's three runs don't count toward b's one.
    let into_b = given::<Patch>(a_thrice).when(run_finished(Outcome::Success));

    third.then([
        finished("a", 2, Outcome::Fail),
        taken(0, Outcome::Fail),
        entered_at_3("a", 3),
        PatchEvent::TerminalRequested {
            step: step("a"),
            run: run(3),
            kind: TerminalKind::Shell,
            at: at(3),
        },
    ]);
    into_b.then([
        finished("a", 3, Outcome::Success),
        taken(1, Outcome::Success),
        entered_at_3("b", 1),
        PatchEvent::TerminalRequested {
            step: step("b"),
            run: run(1),
            kind: TerminalKind::Shell,
            at: at(3),
        },
    ]);
}

#[test]
fn no_matching_edge_raises_halted() {
    let history = ready(FEATURE, [ran("plan", 1, TerminalKind::Agent)]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Fail));

    when.then([
        finished("plan", 1, Outcome::Fail),
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(ask_id(), "plan", 1, "no route for outcome fail"),
    ]);
}

#[test]
fn final_step_completes_patch() {
    let history = ready(FEATURE, [ran("done", 1, TerminalKind::Shell)]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Success));

    when.then([
        finished("done", 1, Outcome::Success),
        PatchEvent::PatchCompleted { at: at(3) },
    ]);
}

#[test]
fn approved_review_with_no_edges_completes_patch() {
    // Approving keeps the step's own outcome.
    let when = given::<Patch>(look_in_review()).when(human_answered(Outcome::Success));

    when.then([
        finished("look", 1, Outcome::Success),
        PatchEvent::PatchCompleted { at: at(3) },
    ]);
}

#[test]
fn final_step_fail_halts_patch() {
    let history = ready(FEATURE, [ran("done", 1, TerminalKind::Shell)]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Fail));

    when.then([
        finished("done", 1, Outcome::Fail),
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(ask_id(), "done", 1, "no route for outcome fail"),
    ]);
}

#[test]
fn run_finished_for_wrong_terminal_is_error() {
    let history = ready(FEATURE, [ran("plan", 1, TerminalKind::Agent)]);

    let when = given::<Patch>(history).when(PatchCommand::RunFinished {
        terminal: other_terminal_id(),
        outcome: Outcome::Success,
        ask: ask_id(),
        now: at(3),
    });

    when.then_err(PatchError::WrongTerminal(other_terminal_id()));
}

#[test]
fn run_finished_before_run_started_is_error() {
    let history = ready(
        FEATURE,
        [vec![
            step_entered("plan"),
            terminal_requested("plan", TerminalKind::Agent),
        ]],
    );

    let when = given::<Patch>(history).when(run_finished(Outcome::Success));

    when.then_err(PatchError::NoRunInProgress);
}

#[test]
fn run_finished_while_awaiting_review_is_error() {
    let when = given::<Patch>(look_in_review()).when(run_finished(Outcome::Success));

    when.then_err(PatchError::AwaitingReview);
}

#[test]
fn human_answered_wrong_ask_is_error() {
    let when = given::<Patch>(look_in_review()).when(PatchCommand::HumanAnswered {
        ask: next_ask_id(),
        outcome: Outcome::Success,
        next_ask: next_ask_id(),
        now: at(3),
    });

    when.then_err(PatchError::UnknownAsk(next_ask_id()));
}

#[test]
fn human_answered_on_agent_step_is_error() {
    let history = ready(FEATURE, [ran("plan", 1, TerminalKind::Agent)]);

    let when = given::<Patch>(history).when(human_answered(Outcome::Success));

    when.then_err(PatchError::NotAReview);
}

#[test]
fn outcome_not_for_kind_is_error() {
    let history = ready(FEATURE, [ran("plan", 1, TerminalKind::Agent)]);

    // plan has no review, so it never ends with changes.
    let when = given::<Patch>(history).when(run_finished(Outcome::Changes));

    when.then_err(PatchError::OutcomeNotForKind {
        kind: StepKind::Agent,
        outcome: Outcome::Changes,
    });
}

#[test]
fn command_after_halt_is_error() {
    let when = given::<Patch>(halted_by_run_cap()).when(run_finished(Outcome::Success));

    when.then_err(PatchError::Halted);
}

#[test]
fn command_after_completed_is_error() {
    let when = given::<Patch>(completed_review()).when(human_answered(Outcome::Success));

    when.then_err(PatchError::Completed);
}

// qa (#48): routing edge cases beyond the acceptance tests.

fn custom(name: &str) -> Outcome {
    Outcome::Custom(crate::CustomOutcome::new(name).unwrap())
}

/// A shell step that loops on itself on fail, and ends in `done` on success.
/// tc may run 3 times, the default. Edges by `EdgeId`: 0 tc→tc on fail, 1 tc→done.
const SELF_LOOP: &str = r#"
name = "self-loop"
start = "tc"

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "tc"
to = "tc"
on = "fail"

[[edge]]
from = "tc"
to = "done"
"#;

fn ask(n: u128) -> AskId {
    AskId::from_uuid(Uuid::from_u128(100 + n))
}

fn term(n: u128) -> TerminalId {
    TerminalId::from_uuid(Uuid::from_u128(200 + n))
}

/// Decides each command against the folded state, as the daemon would, and
/// returns the final state and the last command's events.
fn drive(cmds: &[PatchCommand]) -> (PatchState, Vec<PatchEvent>) {
    let mut state = Patch::initial();
    let mut last = Vec::new();
    for cmd in cmds {
        last = Patch::decide(&state, cmd).unwrap_or_else(|err| panic!("{cmd:?}: {err}"));
        state = last.iter().fold(state, Patch::evolve);
    }
    (state, last)
}

fn started_cmd(n: u128) -> PatchCommand {
    PatchCommand::TerminalStarted {
        terminal: term(n),
        now: at(2),
    }
}

fn finished_cmd(n: u128, outcome: Outcome, raise: u128) -> PatchCommand {
    PatchCommand::RunFinished {
        terminal: term(n),
        outcome,
        ask: ask(raise),
        now: at(3),
    }
}

fn start_feature() -> Vec<PatchCommand> {
    vec![
        PatchCommand::StartPatch {
            patch: patch_id(),
            workflow: workflow(FEATURE),
            brief: Brief::new("Rate-limit the API"),
            branch: branch(),
            autonomy: Autonomy::Manual,
            now: at(0),
        },
        PatchCommand::WorktreeCreated {
            path: path(),
            branch: branch(),
            ask: ask(0),
            now: at(1),
        },
    ]
}

#[test]
fn qa_route_step_custom_outcome_follows_its_edge() {
    let history = ready(ROUTE, [ran("triage", 1, TerminalKind::Agent)]);

    let when = given::<Patch>(history).when(run_finished(custom("big")));

    when.then([
        finished("triage", 1, custom("big")),
        taken(1, custom("big")),
        entered_at_3("big", 1),
        PatchEvent::TerminalRequested {
            step: step("big"),
            run: run(1),
            kind: TerminalKind::Shell,
            at: at(3),
        },
    ]);
}

#[test]
fn qa_route_step_unknown_custom_outcome_halts() {
    let history = ready(ROUTE, [ran("triage", 1, TerminalKind::Agent)]);

    let when = given::<Patch>(history).when(run_finished(custom("medium")));

    when.then([
        finished("triage", 1, custom("medium")),
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(ask_id(), "triage", 1, "no route for outcome medium"),
    ]);
}

#[test]
fn qa_route_step_built_in_outcome_is_error() {
    let history = ready(ROUTE, [ran("triage", 1, TerminalKind::Agent)]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Success));

    when.then_err(PatchError::OutcomeNotForKind {
        kind: StepKind::Route,
        outcome: Outcome::Success,
    });
}

#[test]
fn qa_shell_step_custom_outcome_is_error() {
    let history = ready(FEATURE, [ran("tc", 1, TerminalKind::Shell)]);

    let when = given::<Patch>(history).when(run_finished(custom("small")));

    when.then_err(PatchError::OutcomeNotForKind {
        kind: StepKind::Shell,
        outcome: custom("small"),
    });
}

#[test]
fn qa_human_answered_custom_outcome_is_error() {
    let when = given::<Patch>(look_in_review()).when(human_answered(custom("small")));

    when.then_err(PatchError::OutcomeNotForKind {
        kind: StepKind::Agent,
        outcome: custom("small"),
    });
}

#[test]
fn qa_changes_edge_past_the_cap_halts() {
    // impl 1 → tc 1 asks for changes → impl 2 → tc 2 asks for changes again.
    let mut history = tc_in_review();
    history.extend(routed("tc", 1, Outcome::Changes, 4));
    history.extend(ran("impl", 2, TerminalKind::Agent));
    history.extend(routed("impl", 2, Outcome::Success, 1));
    history.extend(in_review("tc", 2, TerminalKind::Shell));

    let when = given::<Patch>(history).when(human_answered(Outcome::Changes));

    when.then([
        finished("tc", 2, Outcome::Changes),
        PatchEvent::RunCapReached {
            step: step("impl"),
            at: at(3),
        },
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(next_ask_id(), "tc", 2, &run_cap_text("impl", 2)),
    ]);
}

#[test]
fn qa_run_caps_count_runs_whichever_edge_entered_the_step() {
    // impl's second run came through the fail edge; the changes edge was
    // never taken, yet entering impl once more passes its cap.
    let mut history = tc_second_run();
    history.push(PatchEvent::AskRaised {
        ask: ask_id(),
        kind: AskKind::Review,
        step: step("tc"),
        run: run(2),
        text: "Review tc".to_string(),
        at: at(2),
    });

    let when = given::<Patch>(history).when(human_answered(Outcome::Changes));

    when.then([
        finished("tc", 2, Outcome::Changes),
        PatchEvent::RunCapReached {
            step: step("impl"),
            at: at(3),
        },
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(next_ask_id(), "tc", 2, &run_cap_text("impl", 2)),
    ]);
}

#[test]
fn qa_self_loop_enters_the_same_step_as_its_next_run() {
    let history = ready(SELF_LOOP, [ran("tc", 1, TerminalKind::Shell)]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Fail));

    when.then([
        finished("tc", 1, Outcome::Fail),
        taken(0, Outcome::Fail),
        entered_at_3("tc", 2),
        PatchEvent::TerminalRequested {
            step: step("tc"),
            run: run(2),
            kind: TerminalKind::Shell,
            at: at(3),
        },
    ]);
}

#[test]
fn qa_self_loop_rejects_the_old_terminal_until_the_new_run_starts() {
    let (state, _) = drive(&[
        start_patch(SELF_LOOP),
        worktree_created(),
        started_cmd(1),
        finished_cmd(1, Outcome::Fail, 1),
    ]);

    assert_eq!(
        Patch::decide(&state, &finished_cmd(1, Outcome::Fail, 2)),
        Err(PatchError::NoRunInProgress)
    );
}

#[test]
fn qa_run_finished_twice_is_error() {
    let mut history = ready(FEATURE, [ran("plan", 1, TerminalKind::Agent)]);
    history.extend([
        finished("plan", 1, Outcome::Success),
        taken(0, Outcome::Success),
        entered_at_3("impl", 1),
        agent_requested_at_3("impl", 1),
    ]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Success));

    when.then_err(PatchError::NoRunInProgress);
}

#[test]
fn qa_human_answered_twice_is_error() {
    let state = replay(&look_in_review());
    let events = Patch::decide(&state, &human_answered(Outcome::Fail)).unwrap();
    let state = events.iter().fold(state, Patch::evolve);

    // The patch halted; neither the old nor the halted ask can be answered.
    for answer in [ask_id(), next_ask_id()] {
        assert_eq!(
            Patch::decide(
                &state,
                &PatchCommand::HumanAnswered {
                    ask: answer,
                    outcome: Outcome::Success,
                    next_ask: ask(9),
                    now: at(4),
                }
            ),
            Err(PatchError::Halted)
        );
    }
}

#[test]
fn qa_decided_events_replay_a_full_loop_to_the_run_cap() {
    let mut cmds = start_feature();
    cmds.extend([
        started_cmd(1),
        finished_cmd(1, Outcome::Success, 1), // plan → impl
        started_cmd(2),
        finished_cmd(2, Outcome::Success, 2), // impl → tc
        started_cmd(3),
        finished_cmd(3, Outcome::Fail, 3), // tc → impl run 2
        started_cmd(4),
        finished_cmd(4, Outcome::Success, 4), // impl run 2 → tc
        started_cmd(5),
    ]);
    let (state, last) = drive(&cmds);
    assert_eq!(
        last,
        vec![PatchEvent::RunStarted {
            terminal: term(5),
            step: step("tc"),
            run: run(2),
            at: at(2),
        }]
    );

    let halted = Patch::decide(&state, &finished_cmd(5, Outcome::Fail, 5)).unwrap();
    assert_eq!(
        halted,
        vec![
            finished("tc", 2, Outcome::Fail),
            PatchEvent::RunCapReached {
                step: step("impl"),
                at: at(3),
            },
            PatchEvent::PatchHalted { at: at(3) },
            halted_ask(ask(5), "tc", 2, &run_cap_text("impl", 2)),
        ]
    );

    let state = halted.iter().fold(state, Patch::evolve);
    assert_eq!(
        Patch::decide(&state, &started_cmd(6)),
        Err(PatchError::Halted)
    );
    assert_eq!(
        Patch::decide(&state, &finished_cmd(5, Outcome::Success, 6)),
        Err(PatchError::Halted)
    );
}

#[test]
fn qa_run_finished_before_start_is_error() {
    given::<Patch>([])
        .when(run_finished(Outcome::Success))
        .then_err(PatchError::NotStarted);
}

#[test]
fn qa_human_answered_before_start_is_error() {
    given::<Patch>([])
        .when(human_answered(Outcome::Success))
        .then_err(PatchError::NotStarted);
}

#[test]
fn qa_run_finished_before_worktree_ready_is_error() {
    given::<Patch>([patch_created(AGENT), worktree_requested()])
        .when(run_finished(Outcome::Success))
        .then_err(PatchError::NoRunInProgress);
}

#[test]
fn qa_human_answered_before_worktree_ready_is_error() {
    given::<Patch>([patch_created(REVIEWED), worktree_requested()])
        .when(human_answered(Outcome::Success))
        .then_err(PatchError::NotAReview);
}

#[test]
fn qa_completed_patch_rejects_run_finished() {
    let history = ready(
        FEATURE,
        [
            ran("done", 1, TerminalKind::Shell),
            vec![
                finished("done", 1, Outcome::Success),
                PatchEvent::PatchCompleted { at: at(3) },
            ],
        ],
    );

    given::<Patch>(history)
        .when(run_finished(Outcome::Success))
        .then_err(PatchError::Completed);
}

#[test]
fn qa_halted_patch_rejects_human_answered() {
    given::<Patch>(halted_at_review())
        .when(human_answered(Outcome::Success))
        .then_err(PatchError::Halted);
}

#[test]
fn qa_new_errors_read_as_sentences() {
    let cases = [
        (PatchError::NoRunInProgress, "no run is in progress"),
        (PatchError::AwaitingReview, "the run waits for its review"),
        (
            PatchError::NotAReview,
            "the patch isn't waiting for a review",
        ),
        (
            PatchError::OutcomeNotForKind {
                kind: StepKind::Shell,
                outcome: custom("approve"),
            },
            "a shell step can't end with `approve`",
        ),
        (
            PatchError::OutcomeNotForKind {
                kind: StepKind::Agent,
                outcome: custom("approve"),
            },
            "an agent step can't end with `approve`",
        ),
        (PatchError::Halted, "the patch has halted"),
        (PatchError::Completed, "the patch has completed"),
    ];

    for (error, text) in cases {
        assert_eq!(error.to_string(), text);
    }
}

// #123: the patch's phase and status.

fn status(history: &[PatchEvent]) -> Option<PatchStatus> {
    history
        .iter()
        .fold(Patch::initial(), Patch::evolve)
        .status()
}

/// A FEATURE patch halted by impl's run cap.
fn halted_by_run_cap() -> Vec<PatchEvent> {
    let mut history = tc_second_run();
    history.extend([
        finished("tc", 2, Outcome::Fail),
        PatchEvent::RunCapReached {
            step: step("impl"),
            at: at(3),
        },
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(ask_id(), "tc", 2, &run_cap_text("impl", 2)),
    ]);
    history
}

/// A REVIEWED patch completed by approving its only run.
fn completed_review() -> Vec<PatchEvent> {
    let mut history = look_in_review();
    history.extend([
        finished("look", 1, Outcome::Success),
        PatchEvent::PatchCompleted { at: at(3) },
    ]);
    history
}

#[test]
fn status_is_none_before_start() {
    let state = Patch::initial();

    let status = state.status();

    assert_eq!(status, None);
}

#[test]
fn status_is_running_from_start_until_review_or_halt() {
    let batches = [
        vec![patch_created(AGENT), worktree_requested()],
        vec![
            worktree_ready(),
            step_entered("impl"),
            terminal_requested("impl", TerminalKind::Agent),
        ],
        vec![run_started("impl")],
    ];

    let mut state = Patch::initial();
    for batch in batches {
        state = batch.iter().fold(state, Patch::evolve);

        assert_eq!(
            state.status(),
            Some(PatchStatus::Running),
            "after {batch:?}"
        );
    }
}

#[test]
fn status_is_needs_you_at_review_ask() {
    assert_eq!(status(&tc_in_review()), Some(PatchStatus::NeedsYou));
}

#[test]
fn status_is_needs_you_when_halted() {
    let no_route = ready(
        FEATURE,
        [
            ran("plan", 1, TerminalKind::Agent),
            vec![
                finished("plan", 1, Outcome::Fail),
                PatchEvent::PatchHalted { at: at(3) },
                halted_ask(ask_id(), "plan", 1, "no route for outcome fail"),
            ],
        ],
    );

    assert_eq!(status(&halted_by_run_cap()), Some(PatchStatus::NeedsYou));
    assert_eq!(status(&no_route), Some(PatchStatus::NeedsYou));
}

#[test]
fn status_is_done_when_completed() {
    let history = completed_review();

    assert_eq!(status(&history), Some(PatchStatus::Done));
}

#[test]
fn terminal_started_after_halt_is_halted_error() {
    let when = given::<Patch>(halted_by_run_cap()).when(terminal_started());

    when.then_err(PatchError::Halted);
}

#[test]
fn terminal_started_after_completed_is_completed_error() {
    let when = given::<Patch>(completed_review()).when(terminal_started());

    when.then_err(PatchError::Completed);
}

#[test]
fn worktree_created_after_halt_is_halted_error() {
    let when = given::<Patch>(halted_by_run_cap()).when(worktree_created());

    when.then_err(PatchError::Halted);
}

// qa (#123): every command against every phase, and the status after each decided batch.

/// The four commands a started patch takes, with ids no history uses.
fn live_commands() -> [PatchCommand; 4] {
    [
        worktree_created(),
        terminal_started(),
        run_finished(Outcome::Success),
        human_answered(Outcome::Success),
    ]
}

/// A REVIEWED patch halted at its review: answered fail, which has no edge.
fn halted_at_review() -> Vec<PatchEvent> {
    let mut history = look_in_review();
    history.extend([
        finished("look", 1, Outcome::Fail),
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(next_ask_id(), "look", 1, "no route for outcome fail"),
    ]);
    history
}

#[test]
fn qa_every_command_after_halt_is_halted_error() {
    for history in [halted_by_run_cap(), halted_at_review()] {
        for cmd in live_commands() {
            assert_eq!(
                Patch::decide(&replay(&history), &cmd),
                Err(PatchError::Halted),
                "{cmd:?}"
            );
        }
    }
}

#[test]
fn qa_every_command_after_completed_is_completed_error() {
    for cmd in live_commands() {
        assert_eq!(
            Patch::decide(&replay(&completed_review()), &cmd),
            Err(PatchError::Completed),
            "{cmd:?}"
        );
    }
}

#[test]
fn qa_start_patch_on_an_ended_patch_is_already_started() {
    for history in [halted_by_run_cap(), completed_review()] {
        given::<Patch>(history)
            .when(start_patch(AGENT))
            .then_err(PatchError::AlreadyStarted);
    }
}

#[test]
fn qa_halted_is_reported_before_wrong_terminal() {
    let when = given::<Patch>(halted_by_run_cap()).when(PatchCommand::RunFinished {
        terminal: other_terminal_id(),
        outcome: Outcome::Success,
        ask: ask(9),
        now: at(4),
    });

    when.then_err(PatchError::Halted);
}

#[test]
fn qa_completed_is_reported_before_unknown_ask() {
    let when = given::<Patch>(completed_review()).when(PatchCommand::HumanAnswered {
        ask: ask(9),
        outcome: Outcome::Success,
        next_ask: ask(10),
        now: at(4),
    });

    when.then_err(PatchError::Completed);
}

#[test]
fn qa_halted_ask_cannot_be_answered_as_a_review() {
    let when = given::<Patch>(halted_at_review()).when(PatchCommand::HumanAnswered {
        ask: next_ask_id(),
        outcome: Outcome::Success,
        next_ask: ask(9),
        now: at(4),
    });

    when.then_err(PatchError::Halted);
}

fn replay(history: &[PatchEvent]) -> PatchState {
    history.iter().fold(Patch::initial(), Patch::evolve)
}

#[test]
fn qa_worktree_created_in_every_later_live_phase_is_already_ready() {
    let awaiting_terminal = ready(
        AGENT,
        [vec![
            step_entered("impl"),
            terminal_requested("impl", TerminalKind::Agent),
        ]],
    );
    let running = ready(AGENT, [ran("impl", 1, TerminalKind::Agent)]);
    let awaiting_review = look_in_review();

    for history in [awaiting_terminal, running, awaiting_review] {
        assert_eq!(
            Patch::decide(&replay(&history), &worktree_created()),
            Err(PatchError::WorktreeAlreadyReady)
        );
    }
}

#[test]
fn qa_terminal_started_while_running_or_in_review_is_no_terminal_requested() {
    let running = ready(AGENT, [ran("impl", 1, TerminalKind::Agent)]);
    let awaiting_review = look_in_review();

    for history in [running, awaiting_review] {
        assert_eq!(
            Patch::decide(&replay(&history), &terminal_started()),
            Err(PatchError::NoTerminalRequested)
        );
    }
}

#[test]
fn qa_terminal_started_after_a_review_hands_over_to_an_agent_starts_its_run() {
    let state = replay(&tc_in_review());
    let events = Patch::decide(&state, &human_answered(Outcome::Changes)).unwrap();
    let state = events.iter().fold(state, Patch::evolve);

    assert_eq!(
        Patch::decide(&state, &started_cmd(4)),
        Ok(vec![PatchEvent::RunStarted {
            terminal: term(4),
            step: step("impl"),
            run: run(2),
            at: at(2),
        }])
    );
}

#[test]
fn qa_human_answered_while_awaiting_terminal_or_running_is_not_a_review() {
    let awaiting_terminal = ready(
        AGENT,
        [vec![
            step_entered("impl"),
            terminal_requested("impl", TerminalKind::Agent),
        ]],
    );
    let running = ready(AGENT, [ran("impl", 1, TerminalKind::Agent)]);

    for history in [awaiting_terminal, running] {
        assert_eq!(
            Patch::decide(&replay(&history), &human_answered(Outcome::Success)),
            Err(PatchError::NotAReview)
        );
    }
}

#[test]
fn qa_run_finished_while_awaiting_terminal_after_a_loop_is_no_run_in_progress() {
    let (state, _) = drive(&[
        start_patch(SELF_LOOP),
        worktree_created(),
        started_cmd(1),
        finished_cmd(1, Outcome::Fail, 1), // tc → tc run 2, terminal requested
    ]);

    assert_eq!(
        Patch::decide(&state, &finished_cmd(2, Outcome::Success, 2)),
        Err(PatchError::NoRunInProgress)
    );
}

#[test]
fn qa_run_finished_in_review_with_wrong_terminal_is_awaiting_review() {
    let when = given::<Patch>(look_in_review()).when(PatchCommand::RunFinished {
        terminal: other_terminal_id(),
        outcome: Outcome::Success,
        ask: ask(9),
        now: at(3),
    });

    when.then_err(PatchError::AwaitingReview);
}

/// Decides each command as the daemon would and returns the status after each batch.
fn statuses(cmds: &[PatchCommand]) -> Vec<Option<PatchStatus>> {
    let mut state = Patch::initial();
    let mut seen = Vec::new();
    for cmd in cmds {
        let events = Patch::decide(&state, cmd).unwrap_or_else(|err| panic!("{cmd:?}: {err}"));
        state = events.iter().fold(state, Patch::evolve);
        seen.push(state.status());
    }
    seen
}

#[test]
fn qa_status_after_each_batch_of_a_feature_patch_through_a_loop_to_done() {
    let mut cmds = start_feature();
    cmds.extend([
        started_cmd(1),
        finished_cmd(1, Outcome::Success, 1), // plan → impl
        started_cmd(2),
        finished_cmd(2, Outcome::Success, 2), // impl → tc
        started_cmd(3),
        finished_cmd(3, Outcome::Fail, 3), // tc → impl run 2
        started_cmd(4),
        finished_cmd(4, Outcome::Success, 4), // impl → tc run 2
        started_cmd(5),
        finished_cmd(5, Outcome::Success, 5), // tc → done
        started_cmd(6),
        finished_cmd(6, Outcome::Success, 6), // done completes
    ]);

    let mut expected = vec![Some(PatchStatus::Running); 13];
    expected.push(Some(PatchStatus::Done));
    assert_eq!(statuses(&cmds), expected);
}

#[test]
fn qa_status_through_a_self_loop_to_its_cap() {
    let statuses = statuses(&[
        start_patch(SELF_LOOP),
        worktree_created(),
        started_cmd(1),
        finished_cmd(1, Outcome::Fail, 1), // tc run 2
        started_cmd(2),
        finished_cmd(2, Outcome::Fail, 2), // tc run 3
        started_cmd(3),
        finished_cmd(3, Outcome::Fail, 3), // tc's 3 runs used: halted
    ]);

    let mut expected = vec![Some(PatchStatus::Running); 7];
    expected.push(Some(PatchStatus::NeedsYou));
    assert_eq!(statuses, expected);
}

#[test]
fn qa_status_when_halted_at_review_is_needs_you() {
    assert_eq!(status(&halted_at_review()), Some(PatchStatus::NeedsYou));
}

#[test]
fn qa_status_is_none_for_events_before_patch_created() {
    assert_eq!(status(&[worktree_ready(), run_started("impl")]), None);
}

#[test]
fn patch_name_accepts_lowercase_digits_dashes() {
    let names = ["rate-limit", "a", "0day", "fix-2-bugs", "x-"];

    let parsed: Vec<_> = names.iter().map(|n| PatchName::new(*n)).collect();

    for (name, parsed) in names.iter().zip(parsed) {
        assert_eq!(
            parsed.map(|p| p.as_str().to_owned()),
            Ok((*name).to_owned())
        );
    }
}

#[test]
fn patch_name_rejects_unsafe() {
    let names = [
        "", "/", "a/b", "..", ".", "Rate", "a b", "-x", "a.b", "a\\b", "ä", "a\n",
    ];

    let parsed: Vec<_> = names.iter().map(|n| PatchName::new(*n)).collect();

    for (name, parsed) in names.iter().zip(parsed) {
        assert_eq!(
            parsed,
            Err(ParseError::InvalidPatchName {
                name: (*name).to_owned()
            }),
            "{name:?}"
        );
    }
}

#[test]
fn qa_patch_name_rejects_other_path_and_ref_breakers() {
    for name in ["a\0b", "~x", "a:b", "a*b", "\t", "x\u{200b}"] {
        assert!(PatchName::new(name).is_err(), "{name:?}");
    }
}

#[test]
fn qa_patch_name_displays_as_given() {
    assert_eq!(
        PatchName::new("rate-limit").unwrap().to_string(),
        "rate-limit"
    );
}

// qa (#139): run caps and reviewed steps beyond the acceptance tests.

/// `tc` loops on itself on fail with no cap of its own; the workflow allows
/// one run per step. Edges by `EdgeId`: 0 tc→tc on fail, 1 tc→done.
const ONE_RUN: &str = r#"
name = "one-run"
start = "tc"
max_runs = 1

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "tc"
to = "tc"
on = "fail"

[[edge]]
from = "tc"
to = "done"
"#;

#[test]
fn qa_workflow_max_runs_caps_a_step_without_its_own() {
    let history = ready(ONE_RUN, [ran("tc", 1, TerminalKind::Shell)]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Fail));

    when.then([
        finished("tc", 1, Outcome::Fail),
        PatchEvent::RunCapReached {
            step: step("tc"),
            at: at(3),
        },
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(ask_id(), "tc", 1, &run_cap_text("tc", 1)),
    ]);
}

#[test]
fn qa_run_cap_counts_the_entered_step_not_the_finishing_one() {
    // tc has run three times (the default cap) but impl, which it enters on
    // fail, has had one of its two runs: the edge is taken.
    let history = ready(
        FEATURE,
        [
            ran("impl", 1, TerminalKind::Agent),
            routed("impl", 1, Outcome::Success, 1),
            ran("tc", 3, TerminalKind::Shell),
        ],
    );

    let when = given::<Patch>(history).when(run_finished(Outcome::Fail));

    when.then([
        finished("tc", 3, Outcome::Fail),
        taken(3, Outcome::Fail),
        entered_at_3("impl", 2),
        agent_requested_at_3("impl", 2),
    ]);
}

#[test]
fn qa_reviewed_step_reporting_changes_takes_its_changes_edge() {
    // The decider leaves reviews to #142, but a reviewed step may end with
    // changes, so the edge is routed like any other.
    let history = ready(
        FEATURE,
        [
            ran("impl", 1, TerminalKind::Agent),
            routed("impl", 1, Outcome::Success, 1),
            ran("tc", 1, TerminalKind::Shell),
        ],
    );

    let when = given::<Patch>(history).when(run_finished(Outcome::Changes));

    when.then([
        finished("tc", 1, Outcome::Changes),
        taken(4, Outcome::Changes),
        entered_at_3("impl", 2),
        agent_requested_at_3("impl", 2),
    ]);
}

#[test]
fn qa_reviewed_final_step_ending_with_changes_halts() {
    let history = ready(REVIEWED, [ran("look", 1, TerminalKind::Agent)]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Changes));

    when.then([
        finished("look", 1, Outcome::Changes),
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(ask_id(), "look", 1, "no route for outcome changes"),
    ]);
}

#[test]
fn qa_run_cap_halt_replays_to_the_same_state() {
    let history = ready(ONE_RUN, [ran("tc", 1, TerminalKind::Shell)]);
    let state = replay(&history);

    let events = Patch::decide(&state, &run_finished(Outcome::Fail)).unwrap();
    let live = events.iter().fold(state, Patch::evolve);
    let mut all = history.clone();
    all.extend(events);

    assert_eq!(replay(&all), live);
    assert_eq!(live.status(), Some(PatchStatus::NeedsYou));
}
