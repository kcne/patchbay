//! Acceptance tests for starting a patch (#47).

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
    ];

    for (event, name) in events {
        assert_eq!(event.version(), 1, "{name}");
        assert_eq!(event.type_name(), name);
    }
}
