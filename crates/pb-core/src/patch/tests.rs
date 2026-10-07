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
    state.started.and_then(|started| started.current())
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

    let current = state.started.and_then(|started| started.current());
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
    let history = ready(FEATURE, [in_review("review", 1, "Check the rate limiter")]);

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

// qa (#48): routing edge cases beyond the acceptance tests.

fn custom(name: &str) -> Outcome {
    Outcome::Custom(crate::CustomOutcome::new(name).unwrap())
}

/// Two review steps in a row: first → second.
const TWO_REVIEWS: &str = r#"
name = "two-reviews"
start = "first"

[[step]]
id = "first"
kind = "review"
prompt = "First look"

[[step]]
id = "second"
kind = "review"

[[edge]]
from = "first"
to = "second"
"#;

/// A shell step that loops on itself on fail, and ends in `done` on success.
/// Edges by `EdgeId`: 0 tc→tc on fail (cap 2), 1 tc→done.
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
loop_cap = 2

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

fn answered_cmd(answer: u128, outcome: Outcome, raise: u128) -> PatchCommand {
    PatchCommand::HumanAnswered {
        ask: ask(answer),
        outcome,
        next_ask: ask(raise),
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
fn qa_human_answered_success_is_error() {
    let history = ready(REVIEW, [in_review("look", 1, "Review look")]);

    let when = given::<Patch>(history).when(human_answered(Outcome::Success));

    when.then_err(PatchError::OutcomeNotForKind {
        kind: StepKind::Review,
        outcome: Outcome::Success,
    });
}

/// The patch reached review run `n` after review→impl was taken `n - 1` times.
fn review_run(n: u32) -> Vec<PatchEvent> {
    let mut passes = vec![
        ran("impl", 1, TerminalKind::Agent),
        routed("impl", 1, Outcome::Success, 1),
        ran("tc", 1, TerminalKind::Shell),
        routed("tc", 1, Outcome::Success, 2),
        in_review("review", 1, "Check the rate limiter"),
    ];
    for pass in 2..=n {
        passes.extend([
            routed("review", pass - 1, Outcome::Changes, 4),
            ran("impl", pass, TerminalKind::Agent),
            routed("impl", pass, Outcome::Success, 1),
            ran("tc", pass, TerminalKind::Shell),
            routed("tc", pass, Outcome::Success, 2),
            in_review("review", pass, "Check the rate limiter"),
        ]);
    }
    ready(FEATURE, passes)
}

#[test]
fn qa_changes_loop_cap_2_allows_the_second_take() {
    let when = given::<Patch>(review_run(2)).when(human_answered(Outcome::Changes));

    when.then([
        finished("review", 2, Outcome::Changes),
        taken(4, Outcome::Changes),
        entered_at_3("impl", 3),
        agent_requested_at_3("impl", 3),
    ]);
}

#[test]
fn qa_changes_loop_cap_2_halts_on_the_third_take() {
    let when = given::<Patch>(review_run(3)).when(human_answered(Outcome::Changes));

    when.then([
        finished("review", 3, Outcome::Changes),
        PatchEvent::LoopCapReached {
            edge: EdgeId::new(4),
            at: at(3),
        },
        PatchEvent::PatchHalted { at: at(3) },
        halted_ask(next_ask_id(), "review", 3, "loop cap reached"),
    ]);
}

#[test]
fn qa_loop_caps_count_each_edge_on_its_own() {
    // tc→impl used its one take; review→impl still has both of its own.
    let history = ready(
        FEATURE,
        [
            ran("impl", 1, TerminalKind::Agent),
            routed("impl", 1, Outcome::Success, 1),
            ran("tc", 1, TerminalKind::Shell),
            routed("tc", 1, Outcome::Fail, 3),
            ran("impl", 2, TerminalKind::Agent),
            routed("impl", 2, Outcome::Success, 1),
            ran("tc", 2, TerminalKind::Shell),
            routed("tc", 2, Outcome::Success, 2),
            in_review("review", 1, "Check the rate limiter"),
        ],
    );

    let when = given::<Patch>(history).when(human_answered(Outcome::Changes));

    when.then([
        finished("review", 1, Outcome::Changes),
        taken(4, Outcome::Changes),
        entered_at_3("impl", 3),
        agent_requested_at_3("impl", 3),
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
    let (state, _) = drive(&[
        start_patch(REVIEW),
        worktree_created(),
        PatchCommand::HumanAnswered {
            ask: ask_id(),
            outcome: Outcome::Discard,
            next_ask: next_ask_id(),
            now: at(3),
        },
    ]);

    // The patch halted; neither the old nor the halted ask can be answered.
    for answer in [ask_id(), next_ask_id()] {
        assert_eq!(
            Patch::decide(
                &state,
                &PatchCommand::HumanAnswered {
                    ask: answer,
                    outcome: Outcome::Approve,
                    next_ask: ask(9),
                    now: at(4),
                }
            ),
            Err(PatchError::Halted)
        );
    }
}

#[test]
fn qa_review_into_review_raises_the_next_ask_and_answers_only_it() {
    let (state, events) = drive(&[
        start_patch(TWO_REVIEWS),
        worktree_created(),
        PatchCommand::HumanAnswered {
            ask: ask_id(),
            outcome: Outcome::Approve,
            next_ask: next_ask_id(),
            now: at(3),
        },
    ]);

    assert_eq!(
        events,
        vec![
            finished("first", 1, Outcome::Approve),
            taken(0, Outcome::Approve),
            entered_at_3("second", 1),
            PatchEvent::AskRaised {
                ask: next_ask_id(),
                kind: AskKind::Review,
                step: step("second"),
                run: run(1),
                text: "Review second".to_string(),
                at: at(3),
            },
        ]
    );
    assert_eq!(
        Patch::decide(&state, &human_answered(Outcome::Approve)),
        Err(PatchError::UnknownAsk(ask_id()))
    );
    let completed = Patch::decide(
        &state,
        &PatchCommand::HumanAnswered {
            ask: next_ask_id(),
            outcome: Outcome::Approve,
            next_ask: ask(9),
            now: at(4),
        },
    );
    assert_eq!(
        completed,
        Ok(vec![
            PatchEvent::RunFinished {
                step: step("second"),
                run: run(1),
                outcome: Outcome::Approve,
                at: at(4),
            },
            PatchEvent::PatchCompleted { at: at(4) },
        ])
    );
}

#[test]
fn qa_decided_events_replay_a_full_loop_to_the_loop_cap() {
    let mut cmds = start_feature();
    cmds.extend([
        started_cmd(1),
        finished_cmd(1, Outcome::Success, 1), // plan → impl
        started_cmd(2),
        finished_cmd(2, Outcome::Success, 2), // impl → tc
        started_cmd(3),
        finished_cmd(3, Outcome::Fail, 3), // tc → impl (loop, take 1)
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
            PatchEvent::LoopCapReached {
                edge: EdgeId::new(3),
                at: at(3),
            },
            PatchEvent::PatchHalted { at: at(3) },
            halted_ask(ask(5), "tc", 2, "loop cap reached"),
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
fn qa_decided_events_replay_review_reentry_with_a_new_ask() {
    let mut cmds = start_feature();
    cmds.extend([
        started_cmd(1),
        finished_cmd(1, Outcome::Success, 1), // plan → impl
        started_cmd(2),
        finished_cmd(2, Outcome::Success, 2), // impl → tc
        started_cmd(3),
        finished_cmd(3, Outcome::Success, 3), // tc → review, ask 3
        answered_cmd(3, Outcome::Changes, 4), // review → impl run 2
        started_cmd(4),
        finished_cmd(4, Outcome::Success, 5), // impl → tc run 2
        started_cmd(5),
        finished_cmd(5, Outcome::Success, 6), // tc → review run 2, ask 6
    ]);
    let (state, last) = drive(&cmds);
    assert_eq!(
        last.last(),
        Some(&PatchEvent::AskRaised {
            ask: ask(6),
            kind: AskKind::Review,
            step: step("review"),
            run: run(2),
            text: "Check the rate limiter".to_string(),
            at: at(3),
        })
    );

    assert_eq!(
        Patch::decide(&state, &answered_cmd(3, Outcome::Approve, 7)),
        Err(PatchError::UnknownAsk(ask(3)))
    );
    assert_eq!(
        Patch::decide(&state, &answered_cmd(6, Outcome::Approve, 7)),
        Ok(vec![
            finished("review", 2, Outcome::Approve),
            taken(5, Outcome::Approve),
            entered_at_3("done", 1),
            PatchEvent::TerminalRequested {
                step: step("done"),
                run: run(1),
                kind: TerminalKind::Shell,
                at: at(3),
            },
        ])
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
        .when(human_answered(Outcome::Approve))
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
    given::<Patch>([patch_created(REVIEW), worktree_requested()])
        .when(human_answered(Outcome::Approve))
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
    let history = ready(
        FEATURE,
        [
            in_review("review", 1, "Check the rate limiter"),
            vec![
                finished("review", 1, Outcome::Discard),
                PatchEvent::PatchHalted { at: at(3) },
                halted_ask(next_ask_id(), "review", 1, "no route for outcome discard"),
            ],
        ],
    );

    given::<Patch>(history)
        .when(human_answered(Outcome::Approve))
        .then_err(PatchError::Halted);
}

#[test]
fn qa_new_errors_read_as_sentences() {
    let cases = [
        (PatchError::NoRunInProgress, "no run is in progress"),
        (
            PatchError::AwaitingReview,
            "the review step waits for a person's answer",
        ),
        (PatchError::NotAReview, "the patch isn't in a review step"),
        (
            PatchError::OutcomeNotForKind {
                kind: StepKind::Shell,
                outcome: Outcome::Approve,
            },
            "a shell step can't end with `approve`",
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

/// A FEATURE patch halted by the loop cap on tc→impl.
fn halted_by_loop_cap() -> Vec<PatchEvent> {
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
    history
}

/// A REVIEW patch completed by approving its only review.
fn completed_review() -> Vec<PatchEvent> {
    ready(
        REVIEW,
        [
            in_review("look", 1, "Review look"),
            vec![
                finished("look", 1, Outcome::Approve),
                PatchEvent::PatchCompleted { at: at(3) },
            ],
        ],
    )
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

    assert_eq!(status(&history), Some(PatchStatus::NeedsYou));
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

    assert_eq!(status(&halted_by_loop_cap()), Some(PatchStatus::NeedsYou));
    assert_eq!(status(&no_route), Some(PatchStatus::NeedsYou));
}

#[test]
fn status_is_done_when_completed() {
    let history = completed_review();

    assert_eq!(status(&history), Some(PatchStatus::Done));
}

#[test]
fn terminal_started_after_halt_is_halted_error() {
    let when = given::<Patch>(halted_by_loop_cap()).when(terminal_started());

    when.then_err(PatchError::Halted);
}

#[test]
fn terminal_started_after_completed_is_completed_error() {
    let when = given::<Patch>(completed_review()).when(terminal_started());

    when.then_err(PatchError::Completed);
}

#[test]
fn worktree_created_after_halt_is_halted_error() {
    let when = given::<Patch>(halted_by_loop_cap()).when(worktree_created());

    when.then_err(PatchError::Halted);
}

// qa (#123): every command against every phase, and the status after each decided batch.

/// The four commands a started patch takes, with ids no history uses.
fn live_commands() -> [PatchCommand; 4] {
    [
        worktree_created(),
        terminal_started(),
        run_finished(Outcome::Success),
        human_answered(Outcome::Approve),
    ]
}

/// A FEATURE patch halted at review run 1 by a discard with no edge.
fn halted_at_review() -> Vec<PatchEvent> {
    ready(
        FEATURE,
        [
            in_review("review", 1, "Check the rate limiter"),
            vec![
                finished("review", 1, Outcome::Discard),
                PatchEvent::PatchHalted { at: at(3) },
                halted_ask(next_ask_id(), "review", 1, "no route for outcome discard"),
            ],
        ],
    )
}

#[test]
fn qa_every_command_after_halt_is_halted_error() {
    for history in [halted_by_loop_cap(), halted_at_review()] {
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
    for history in [halted_by_loop_cap(), completed_review()] {
        given::<Patch>(history)
            .when(start_patch(AGENT))
            .then_err(PatchError::AlreadyStarted);
    }
}

#[test]
fn qa_halted_is_reported_before_wrong_terminal() {
    let when = given::<Patch>(halted_by_loop_cap()).when(PatchCommand::RunFinished {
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
        outcome: Outcome::Approve,
        next_ask: ask(10),
        now: at(4),
    });

    when.then_err(PatchError::Completed);
}

#[test]
fn qa_halted_ask_cannot_be_answered_as_a_review() {
    let when = given::<Patch>(halted_at_review()).when(PatchCommand::HumanAnswered {
        ask: next_ask_id(),
        outcome: Outcome::Approve,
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
    let awaiting_review = ready(REVIEW, [in_review("look", 1, "Review look")]);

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
    let awaiting_review = ready(REVIEW, [in_review("look", 1, "Review look")]);

    for history in [running, awaiting_review] {
        assert_eq!(
            Patch::decide(&replay(&history), &terminal_started()),
            Err(PatchError::NoTerminalRequested)
        );
    }
}

#[test]
fn qa_terminal_started_after_a_review_hands_over_to_an_agent_starts_its_run() {
    let (state, _) = drive(&[
        start_patch(FEATURE),
        worktree_created(),
        started_cmd(1),
        finished_cmd(1, Outcome::Success, 1),
        started_cmd(2),
        finished_cmd(2, Outcome::Success, 2),
        started_cmd(3),
        finished_cmd(3, Outcome::Success, 3), // tc → review, ask 3
        answered_cmd(3, Outcome::Changes, 4), // review → impl run 2
    ]);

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
            Patch::decide(&replay(&history), &human_answered(Outcome::Approve)),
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
    let history = ready(REVIEW, [in_review("look", 1, "Review look")]);

    let when = given::<Patch>(history).when(PatchCommand::RunFinished {
        terminal: other_terminal_id(),
        outcome: Outcome::Approve,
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
fn qa_status_after_each_batch_of_a_feature_patch_through_review_to_done() {
    let mut cmds = start_feature();
    cmds.extend([
        started_cmd(1),
        finished_cmd(1, Outcome::Success, 1), // plan → impl
        started_cmd(2),
        finished_cmd(2, Outcome::Success, 2), // impl → tc
        started_cmd(3),
        finished_cmd(3, Outcome::Success, 3), // tc → review, ask 3
        answered_cmd(3, Outcome::Changes, 4), // review → impl run 2
        started_cmd(4),
        finished_cmd(4, Outcome::Success, 5), // impl → tc run 2
        started_cmd(5),
        finished_cmd(5, Outcome::Success, 6), // tc → review run 2, ask 6
        answered_cmd(6, Outcome::Approve, 7), // review → done
        started_cmd(7),
        finished_cmd(7, Outcome::Success, 8), // done completes
    ]);
    let running = Some(PatchStatus::Running);
    let needs_you = Some(PatchStatus::NeedsYou);

    assert_eq!(
        statuses(&cmds),
        vec![
            running,
            running, // start, worktree
            running,
            running,
            running,
            running,
            running,   // plan, impl, tc started
            needs_you, // review run 1
            running,
            running,
            running,
            running,   // impl, tc run 2
            needs_you, // review run 2
            running,
            running, // done
            Some(PatchStatus::Done),
        ]
    );
}

#[test]
fn qa_status_stays_needs_you_from_one_review_to_the_next() {
    let statuses = statuses(&[
        start_patch(TWO_REVIEWS),
        worktree_created(),
        PatchCommand::HumanAnswered {
            ask: ask_id(),
            outcome: Outcome::Approve,
            next_ask: next_ask_id(),
            now: at(3),
        },
        PatchCommand::HumanAnswered {
            ask: next_ask_id(),
            outcome: Outcome::Approve,
            next_ask: ask(9),
            now: at(4),
        },
    ]);

    assert_eq!(
        statuses,
        vec![
            Some(PatchStatus::Running),
            Some(PatchStatus::NeedsYou),
            Some(PatchStatus::NeedsYou),
            Some(PatchStatus::Done),
        ]
    );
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
        finished_cmd(3, Outcome::Fail, 3), // loop cap 2 reached: halted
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
