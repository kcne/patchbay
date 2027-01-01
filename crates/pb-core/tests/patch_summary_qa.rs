//! Edge cases for a patch's summary (#240, qa): the row from the decider's
//! own events, after a replay of the stored log, and around a failed
//! workdir, a close, a reopen and an old log without a name.

use std::fmt::Debug;
use std::path::PathBuf;

use jiff::Timestamp;
use pb_core::{
    Action, AskId, Autonomy, Branch, Brief, By, Cleanup, CurrentRun, Decider, Driver, Outcome,
    Patch, PatchCommand, PatchEvent, PatchId, PatchName, PatchState, PatchStatus, PhaseNumber,
    Resolution, RunKey, RunNumber, RunPhase, StepId, TerminalId, ValidWorkflow, Via, WantKind,
    WorkdirSpec, Workflow, WorkflowId,
};
use serde_json::Value;
use uuid::Uuid;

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

fn workflow(text: &str) -> ValidWorkflow {
    let id = ok(WorkflowId::new("qa"));
    ok(ok(Workflow::from_toml(id, text)).validate())
}

fn step(id: &str) -> StepId {
    ok(StepId::new(id))
}

fn key(id: &str, n: u32) -> RunKey {
    RunKey::graph(PhaseNumber::FIRST, step(id), ok(RunNumber::new(n)))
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

fn name() -> PatchName {
    ok(PatchName::new("limit-api"))
}

fn open() -> PatchCommand {
    PatchCommand::Open {
        patch: PatchId::from_uuid(Uuid::from_u128(1)),
        name: name(),
        driver: Driver::Workflow(Box::new(workflow(TWO))),
        brief: Brief::new("brief"),
        workdir: WorkdirSpec::Worktree {
            repo: PathBuf::from("/repo"),
            path: PathBuf::from("/worktrees/qa"),
        },
        branch: Branch::new("pb/limit-api"),
        autonomy: Autonomy::Manual,
        by: pb_core::By::Person,
        parent: None,
        now: at(0),
    }
}

fn workdir_ready() -> PatchCommand {
    PatchCommand::WorkdirReady {
        path: PathBuf::from("/worktrees/qa"),
        branch: Branch::new("pb/limit-api"),
        base: None,
        now: at(1),
    }
}

fn workdir_failed(a: u128) -> PatchCommand {
    PatchCommand::EffectFailed {
        want: WantKind::Workdir,
        error: "branch already checked out".to_string(),
        ask: ask(a),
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

fn answer(a: u128, text: Option<&str>, action: Option<Action>) -> PatchCommand {
    PatchCommand::Answer {
        ask: ask(a),
        choice: None,
        text: text.map(str::to_string),
        action,
        review: None,
        next: ask(a + 100),
        by: By::Person,
        via: Via::App,
        now: at(4),
    }
}

fn close(a: u128, cleanup: Cleanup) -> PatchCommand {
    answer(
        a,
        None,
        Some(Action::Close {
            resolution: Resolution::Done,
            cleanup,
        }),
    )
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

/// The log written to JSON and read back, folded from nothing.
fn replayed(log: &[PatchEvent]) -> PatchState {
    log.iter()
        .map(|event| ok(PatchEvent::from_json(event.to_json())))
        .fold(Patch::initial(), |state, event| {
            Patch::evolve(state, &event)
        })
}

fn current(id: &str, phase: RunPhase) -> Option<CurrentRun> {
    Some(CurrentRun {
        step: step(id),
        phase,
    })
}

/// plan exited without an outcome: its `next` ask (1) is open.
fn plan_exited() -> Vec<PatchCommand> {
    vec![
        open(),
        workdir_ready(),
        started(key("plan", 1), 1),
        exited(key("plan", 1), 1, None, 1),
    ]
}

#[test]
fn qa_the_open_commands_name_reaches_the_summary() {
    let (state, _) = drive(&[open()]);

    let summary = ok(state.summary().ok_or("no summary"));

    assert_eq!(summary.name, name());
    assert_eq!(summary.repo, PathBuf::from("/repo"));
    assert_eq!(summary.workdir, PathBuf::from("/worktrees/qa"));
    assert_eq!(summary.current, None);
}

#[test]
fn qa_a_replayed_log_gives_the_same_summary_at_every_event() {
    let mut commands = plan_exited();
    commands.extend([
        answer(1, None, Some(Action::GoToStep { step: step("impl") })),
        started(key("impl", 1), 2),
        exited(key("impl", 1), 2, None, 2),
        close(2, Cleanup::Keep),
        PatchCommand::Reopen {
            by: By::Person,
            ask: ask(3),
            now: at(5),
        },
    ]);
    let (_, log) = drive(&commands);

    for end in 0..=log.len() {
        let live = log[..end].iter().fold(Patch::initial(), Patch::evolve);
        assert_eq!(
            replayed(&log[..end]).summary(),
            live.summary(),
            "after {end} events"
        );
    }
}

#[test]
fn qa_an_exited_run_waiting_on_its_ask_shows_exited_and_needs_you() {
    let (state, _) = drive(&plan_exited());

    let summary = ok(state.summary().ok_or("no summary"));

    assert_eq!(summary.current, current("plan", RunPhase::Exited));
    assert_eq!(
        (summary.open_asks, summary.status),
        (1, PatchStatus::NeedsYou)
    );
}

#[test]
fn qa_a_failed_workdir_shows_no_run_until_the_answers_run_spawns() {
    let (failed, _) = drive(&[open(), workdir_failed(1)]);
    let failed = ok(failed.summary().ok_or("no summary"));
    assert_eq!(failed.current, None);
    assert_eq!(
        (failed.open_asks, failed.status),
        (1, PatchStatus::NeedsYou)
    );
    assert_eq!(failed.workdir, PathBuf::from("/worktrees/qa"));

    let answered = [
        open(),
        workdir_failed(1),
        answer(1, None, Some(Action::GoToStep { step: step("impl") })),
    ];
    let (waiting, _) = drive(&answered);
    let waiting = ok(waiting.summary().ok_or("no summary"));
    assert_eq!(waiting.current, None);
    assert_eq!(
        (waiting.open_asks, waiting.status),
        (0, PatchStatus::Running)
    );

    let mut ready = answered.to_vec();
    ready.push(workdir_ready());
    let (spawned, _) = drive(&ready);

    assert_eq!(
        ok(spawned.summary().ok_or("no summary")).current,
        current("impl", RunPhase::Pending)
    );
}

#[test]
fn qa_closing_with_delete_keeps_the_workdir_path_and_the_step() {
    let mut commands = plan_exited();
    commands.extend([
        close(1, Cleanup::Delete),
        PatchCommand::WorkdirRemoved { now: at(6) },
    ]);
    let (state, _) = drive(&commands);

    let summary = ok(state.summary().ok_or("no summary"));

    assert_eq!(summary.workdir, PathBuf::from("/worktrees/qa"));
    assert_eq!(summary.status, PatchStatus::Closed);
    assert_eq!(summary.open_asks, 0);
    assert_eq!(summary.current.map(|run| run.step), Some(step("plan")));
}

#[test]
fn qa_a_reopened_patch_keeps_its_step_and_counts_the_reopen_ask() {
    let mut commands = plan_exited();
    commands.extend([
        close(1, Cleanup::Keep),
        PatchCommand::Reopen {
            by: By::Person,
            ask: ask(3),
            now: at(5),
        },
    ]);
    let (state, _) = drive(&commands);

    let summary = ok(state.summary().ok_or("no summary"));

    assert_eq!(
        (summary.open_asks, summary.status),
        (1, PatchStatus::NeedsYou)
    );
    assert_eq!(summary.current.map(|run| run.step), Some(step("plan")));
}

/// `log`'s `PatchOpened` as a log written before #240: no `name`.
fn without_name(log: &[PatchEvent]) -> Vec<Value> {
    log.iter()
        .map(|event| {
            let mut json = event.to_json();
            if let Value::Object(fields) = &mut json
                && fields.get("type") == Some(&Value::from("PatchOpened"))
            {
                fields.remove("name");
            }
            json
        })
        .collect()
}

#[test]
fn qa_an_old_log_without_a_name_folds_to_the_branchs_name() {
    let (live, log) = drive(&plan_exited());

    let old = without_name(&log)
        .into_iter()
        .map(|json| ok(PatchEvent::from_json(json)))
        .fold(Patch::initial(), |state, event| {
            Patch::evolve(state, &event)
        });

    assert_eq!(old.summary(), live.summary());
}

/// An old `PatchOpened` on `branch`, without a name, read back.
fn old_name_on(branch: &str) -> String {
    let (_, log) = drive(&[open()]);
    let mut json = log[0].to_json();
    if let Value::Object(fields) = &mut json {
        fields.remove("name");
    }
    json["branch"] = Value::from(branch);
    match ok(PatchEvent::from_json(json)) {
        PatchEvent::PatchOpened { name, .. } => name.to_string(),
        other => panic!("not PatchOpened: {other:?}"),
    }
}

#[test]
fn qa_an_old_branch_that_strips_to_no_name_reads_the_patch_id() {
    let id = PatchId::from_uuid(Uuid::from_u128(1)).to_string();

    for branch in ["pb/", "pb/-x", "pb/a/b", "pb/Upper", "main"] {
        assert_eq!(old_name_on(branch), id, "branch {branch}");
    }
    assert_eq!(old_name_on("pb/fix-2"), "fix-2");
}
