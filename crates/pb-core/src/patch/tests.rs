//! Acceptance tests for starting a patch (#47) and routing it on outcomes (#48).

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

const REVIEW: &str = r#"
name = "review"
start = "look"

[[step]]
id = "look"
kind = "review"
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
fn review_step_raises_review_ask() {
    let when =
        given::<Patch>([patch_created(REVIEW), worktree_requested()]).when(worktree_created());

    when.then([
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
        patch_created(REVIEW),
        worktree_requested(),
        worktree_ready(),
        step_entered("look"),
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
            PatchEvent::LoopCapReached {
                edge: EdgeId::new(3),
                at: at(3),
            },
            "LoopCapReached",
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

[[step]]
id = "pick"
kind = "pick"
of = "takes"
picker = "judge"
judge = { harness = "claude-code", model = "opus" }
criteria = "Smallest diff"

[[edge]]
from = "takes"
to = "pick"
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
            PatchEvent::LoopCapReached {
                edge: EdgeId::new(3),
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
        patch_created(REVIEW),
        worktree_requested(),
        worktree_ready(),
        step_entered("look"),
    ];

    let state = history.iter().fold(Patch::initial(), Patch::evolve);

    let current = state.started.and_then(|started| started.current);
    assert_eq!(current, Some((step("look"), RunNumber::FIRST)));
}

// qa (recheck): the current step and the StartPatch kind check.

const PICK_FIRST: &str = r#"
name = "pick-first"
start = "pick"

[[step]]
id = "pick"
kind = "pick"
of = "takes"
picker = "human"

[[step]]
id = "takes"
kind = "fanout"
mode = "takes"
lanes = [
  { harness = "claude-code", model = "opus" },
  { harness = "codex", model = "gpt-5.3" },
]
on_lane_fail = "continue"

[[edge]]
from = "pick"
to = "takes"
"#;

fn current(history: &[PatchEvent]) -> Option<(StepId, RunNumber)> {
    let state = history.iter().fold(Patch::initial(), Patch::evolve);
    state.started.and_then(|started| started.current)
}

#[test]
fn qa_start_patch_with_pick_start_step_is_error() {
    given::<Patch>([])
        .when(start_patch(PICK_FIRST))
        .then_err(PatchError::UnsupportedStep(StepKind::Pick));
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

    let current = state.started.and_then(|started| started.current);
    assert_eq!(current, Some((step("triage"), RunNumber::FIRST)));
}

#[test]
fn qa_review_ask_replayed_rejects_terminal_started() {
    // A review step raises an ask and never requests a terminal.
    let mut state = Patch::initial();
    for cmd in [start_patch(REVIEW), worktree_created()] {
        let events = Patch::decide(&state, &cmd).unwrap();
        state = events.iter().fold(state, Patch::evolve);
    }

    assert_eq!(
        Patch::decide(&state, &terminal_started()),
        Err(PatchError::NoTerminalRequested)
    );
}

// #48: routing a patch on its runs' outcomes.

/// plan → impl → tc → review → done, with two loops back to impl.
/// Edges by `EdgeId`: 0 plan→impl, 1 impl→tc, 2 tc→review, 3 tc→impl on fail
/// (cap 1), 4 review→impl on changes (cap 2), 5 review→done.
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

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"

[[step]]
id = "review"
kind = "review"
prompt = "Check the rate limiter"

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
to = "review"

[[edge]]
from = "tc"
to = "impl"
on = "fail"
loop_cap = 1

[[edge]]
from = "review"
to = "impl"
on = "changes"
loop_cap = 2

[[edge]]
from = "review"
to = "done"
"#;

/// An agent step leading into a review step with no prompt.
const IMPL_THEN_LOOK: &str = r#"
name = "impl-then-look"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"

[[step]]
id = "look"
kind = "review"

[[edge]]
from = "impl"
to = "look"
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

/// Run `n` of a review step: entered, its review ask raised.
fn in_review(id: &str, n: u32, text: &str) -> Vec<PatchEvent> {
    vec![
        PatchEvent::StepEntered {
            step: step(id),
            run: run(n),
            at: at(1),
        },
        PatchEvent::AskRaised {
            ask: ask_id(),
            kind: AskKind::Review,
            step: step(id),
            run: run(n),
            text: text.to_string(),
            at: at(1),
        },
    ]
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

/// impl ran once, tc failed and the patch looped back: impl run 2, then tc run 2.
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
    let history = ready(
        FEATURE,
        [
            ran("impl", 1, TerminalKind::Agent),
            routed("impl", 1, Outcome::Success, 1),
            ran("tc", 1, TerminalKind::Shell),
            routed("tc", 1, Outcome::Success, 2),
            in_review("review", 1, "Check the rate limiter"),
        ],
    );

    let when = given::<Patch>(history).when(human_answered(Outcome::Changes));

    when.then([
        finished("review", 1, Outcome::Changes),
        taken(4, Outcome::Changes),
        entered_at_3("impl", 2),
        agent_requested_at_3("impl", 2),
    ]);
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

#[test]
fn loop_cap_reached_halts_patch() {
    let when = given::<Patch>(tc_second_run()).when(run_finished(Outcome::Fail));

    when.then([
        finished("tc", 2, Outcome::Fail),
        PatchEvent::LoopCapReached {
            edge: EdgeId::new(3),
            at: at(3),
        },
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(ask_id(), "tc", 2, "loop cap reached"),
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
fn review_approve_with_no_edges_completes_patch() {
    let history = ready(REVIEW, [in_review("look", 1, "Review look")]);

    let when = given::<Patch>(history).when(human_answered(Outcome::Approve));

    when.then([
        finished("look", 1, Outcome::Approve),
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
fn discard_without_edge_halts_patch() {
    let history = ready(
        FEATURE,
        [in_review("review", 1, "Check the rate limiter")],
    );

    let when = given::<Patch>(history).when(human_answered(Outcome::Discard));

    when.then([
        finished("review", 1, Outcome::Discard),
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(next_ask_id(), "review", 1, "no route for outcome discard"),
    ]);
}

#[test]
fn entering_review_step_raises_review_ask_with_text() {
    let history = ready(FEATURE, [ran("tc", 1, TerminalKind::Shell)]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Success));

    when.then([
        finished("tc", 1, Outcome::Success),
        taken(2, Outcome::Success),
        entered_at_3("review", 1),
        PatchEvent::AskRaised {
            ask: ask_id(),
            kind: AskKind::Review,
            step: step("review"),
            run: RunNumber::FIRST,
            text: "Check the rate limiter".to_string(),
            at: at(3),
        },
    ]);
}

#[test]
fn entering_review_step_without_prompt_names_the_step() {
    let history = ready(IMPL_THEN_LOOK, [ran("impl", 1, TerminalKind::Agent)]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Success));

    when.then([
        finished("impl", 1, Outcome::Success),
        taken(0, Outcome::Success),
        entered_at_3("look", 1),
        PatchEvent::AskRaised {
            ask: ask_id(),
            kind: AskKind::Review,
            step: step("look"),
            run: RunNumber::FIRST,
            text: "Review look".to_string(),
            at: at(3),
        },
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
fn run_finished_on_review_step_is_error() {
    let history = ready(REVIEW, [in_review("look", 1, "Review look")]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Approve));

    when.then_err(PatchError::AwaitingReview);
}

#[test]
fn human_answered_wrong_ask_is_error() {
    let history = ready(REVIEW, [in_review("look", 1, "Review look")]);

    let when = given::<Patch>(history).when(PatchCommand::HumanAnswered {
        ask: next_ask_id(),
        outcome: Outcome::Approve,
        next_ask: next_ask_id(),
        now: at(3),
    });

    when.then_err(PatchError::UnknownAsk(next_ask_id()));
}

#[test]
fn human_answered_on_agent_step_is_error() {
    let history = ready(FEATURE, [ran("plan", 1, TerminalKind::Agent)]);

    let when = given::<Patch>(history).when(human_answered(Outcome::Approve));

    when.then_err(PatchError::NotAReview);
}

#[test]
fn outcome_not_for_kind_is_error() {
    let history = ready(FEATURE, [ran("plan", 1, TerminalKind::Agent)]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Approve));

    when.then_err(PatchError::OutcomeNotForKind {
        kind: StepKind::Agent,
        outcome: Outcome::Approve,
    });
}

#[test]
fn command_after_halt_is_error() {
    let mut history = tc_second_run();
    history.extend([
        finished("tc", 2, Outcome::Fail),
        PatchEvent::LoopCapReached {
            edge: EdgeId::new(3),
            at: at(3),
        },
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(ask_id(), "tc", 2, "loop cap reached"),
    ]);

    let when = given::<Patch>(history).when(run_finished(Outcome::Success));

    when.then_err(PatchError::Halted);
}

#[test]
fn command_after_completed_is_error() {
    let history = ready(
        REVIEW,
        [
            in_review("look", 1, "Review look"),
            vec![
                finished("look", 1, Outcome::Approve),
                PatchEvent::PatchCompleted { at: at(3) },
            ],
        ],
    );

    let when = given::<Patch>(history).when(human_answered(Outcome::Approve));

    when.then_err(PatchError::Completed);
}
