//! Edge cases for the handoff gate (#49, qa): stops across terminals,
//! reports, Patchbay-written handoffs, the stored log and section parsing.

use std::fmt::Debug;
use std::path::PathBuf;

use jiff::Timestamp;
use pb_core::{
    Action, AskId, AskKind, Autonomy, Branch, Brief, By, CustomOutcome, Decider, Driver,
    HandoffCheck, HandoffRef, HandoffSha, HarnessId, Outcome, Patch, PatchCommand, PatchError,
    PatchEvent, PatchId, PatchState, PatchWant, PhaseNumber, RunKey, RunNumber, SessionId, StepId,
    TerminalId, ValidWorkflow, Via, Why, WorkdirSpec, Workflow, WorkflowId,
};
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

/// impl must write two sections, then tc runs.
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

[[edge]]
from = "impl"
to = "tc"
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

/// tc, a shell step, then impl on success and fix on fail.
const SHELL: &str = r#"
name = "shell"
start = "tc"

[[step]]
id = "tc"
kind = "shell"
command = "cargo test"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"

[[step]]
id = "fix"
kind = "agent"
harness = "claude-code"

[[edge]]
from = "tc"
to = "impl"

[[edge]]
from = "tc"
to = "fix"
on = "fail"
"#;

const FILLED: &str = "## What I did\nAdded the limiter.\n\n## Known gaps\nNone.\n";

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

fn custom(name: &str) -> Outcome {
    Outcome::Custom(ok(CustomOutcome::new(name)))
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
        session: ok(SessionId::new(format!("session-{s}"))),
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
        now: at(5),
    }
}

fn continue_run(a: u128) -> PatchCommand {
    PatchCommand::Answer {
        ask: ask(a),
        choice: None,
        text: Some("Go on".to_string()),
        action: Some(Action::Continue),
        review: None,
        next: ask(a),
        by: By::Person,
        via: Via::App,
        now: at(6),
    }
}

fn report(key: RunKey, outcome: Outcome) -> PatchCommand {
    PatchCommand::Report {
        key,
        outcome,
        now: at(3),
    }
}

fn file(key: &RunKey, text: &str) -> Option<HandoffCheck> {
    Some(HandoffCheck {
        path: PathBuf::from(format!("/worktrees/qa/.patchbay/handoffs/{key}.md")),
        sha: HandoffSha::new("abc123"),
        text: text.to_string(),
    })
}

fn turn_ended(
    key: RunKey,
    t: u128,
    handoff: Option<HandoffCheck>,
    can_block: bool,
    a: u128,
) -> PatchCommand {
    PatchCommand::TurnEnded {
        key,
        terminal: terminal(t),
        handoff,
        can_block,
        restore_point: None,
        ask: ask(a),
        now: at(4),
    }
}

/// Decides and folds each command, like the daemon's loop.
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

fn decide_then_fold(state: PatchState, command: &PatchCommand) -> (PatchState, Vec<PatchEvent>) {
    let events = ok(Patch::decide(&state, command));
    let state = events.iter().fold(state, Patch::evolve);
    (state, events)
}

fn run_done(events: &[PatchEvent]) -> Vec<(RunKey, Option<Outcome>, Option<HandoffRef>)> {
    events
        .iter()
        .filter_map(|event| match event {
            PatchEvent::RunDone {
                key,
                outcome,
                handoff,
                ..
            } => Some((key.clone(), outcome.clone(), handoff.clone())),
            _ => None,
        })
        .collect()
}

fn blocks(events: &[PatchEvent]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, PatchEvent::StopBlocked { .. }))
        .count()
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

fn impl_live() -> Vec<PatchCommand> {
    vec![
        open(GATED),
        workdir_ready(),
        started(key("impl", 1), 1),
        bound(key("impl", 1), 1),
    ]
}

#[test]
fn qa_closing_the_terminal_of_a_run_the_gate_finished_changes_nothing() {
    // The run is done at its stop; the person then closes its terminal.
    let mut commands = impl_live();
    commands.push(turn_ended(
        key("impl", 1),
        1,
        file(&key("impl", 1), FILLED),
        true,
        1,
    ));
    let (state, _) = drive(&commands);

    for outcome in [None, Some(Outcome::Success)] {
        let decided = Patch::decide(&state, &exited(key("impl", 1), 1, outcome, 2));
        assert_eq!(decided, Ok(vec![]));
    }
}

#[test]
fn qa_closing_the_terminal_after_a_no_report_stop_changes_nothing() {
    let mut commands = impl_live();
    commands.push(turn_ended(key("impl", 1), 1, None, false, 1));
    let (state, log) = drive(&commands);
    assert_eq!(
        next_asks(&log),
        [(Some(key("impl", 1)), Some(Why::NoReport))]
    );

    let decided = Patch::decide(&state, &exited(key("impl", 1), 1, None, 2));

    assert_eq!(decided, Ok(vec![]));
}

#[test]
fn qa_two_blocks_then_a_valid_stop_finishes_the_run() {
    let mut commands = impl_live();
    commands.extend([
        turn_ended(key("impl", 1), 1, None, true, 1),
        turn_ended(
            key("impl", 1),
            1,
            file(&key("impl", 1), "## What I did\nx\n"),
            true,
            1,
        ),
        turn_ended(key("impl", 1), 1, file(&key("impl", 1), FILLED), true, 1),
    ]);

    let (state, log) = drive(&commands);

    assert_eq!(blocks(&log), 2);
    assert_eq!(
        run_done(&log),
        [(
            key("impl", 1),
            Some(Outcome::Success),
            Some(HandoffRef {
                path: PathBuf::from("/worktrees/qa/.patchbay/handoffs/p1/impl#1.md"),
                sha: HandoffSha::new("abc123"),
            })
        )]
    );
    assert!(next_asks(&log).is_empty());
    assert_eq!(
        wants_but_conductor(&state),
        [PatchWant::Run {
            key: key("tc", 1),
            continuation: None,
            message: None,
        }]
    );
}

#[test]
fn qa_blocks_survive_an_exit_and_continue_and_the_third_stop_is_the_last() {
    // Two blocks in terminal 1; the terminal dies; Continue; terminal 2.
    let mut commands = impl_live();
    commands.extend([
        turn_ended(key("impl", 1), 1, None, true, 1),
        turn_ended(key("impl", 1), 1, None, true, 1),
        exited(key("impl", 1), 1, None, 1),
        continue_run(1),
        started(key("impl", 1), 2),
        turn_ended(key("impl", 1), 2, None, true, 2),
    ]);

    let (_, log) = drive(&commands);

    assert_eq!(blocks(&log), 2);
    assert_eq!(run_done(&log), [(key("impl", 1), None, None)]);
    assert_eq!(
        next_asks(&log),
        [
            (Some(key("impl", 1)), Some(Why::Exited)),
            (Some(key("impl", 1)), Some(Why::NoReport)),
        ]
    );
}

#[test]
fn qa_a_run_forked_after_no_report_gets_its_own_two_blocks() {
    let mut commands = impl_live();
    commands.extend([
        turn_ended(key("impl", 1), 1, None, true, 1),
        turn_ended(key("impl", 1), 1, None, true, 1),
        turn_ended(key("impl", 1), 1, None, true, 1),
        continue_run(1),
        started(key("impl", 2), 2),
        turn_ended(key("impl", 2), 2, None, true, 2),
        turn_ended(key("impl", 2), 2, None, true, 2),
    ]);

    let (state, log) = drive(&commands);

    assert_eq!(blocks(&log), 4);
    assert_eq!(run_done(&log), [(key("impl", 1), None, None)]);
    let (_, last) = decide_then_fold(state, &turn_ended(key("impl", 2), 2, None, true, 3));
    assert_eq!(run_done(&last), [(key("impl", 2), None, None)]);
    assert_eq!(
        next_asks(&last),
        [(Some(key("impl", 2)), Some(Why::NoReport))]
    );
}

#[test]
fn qa_an_outcome_reported_before_an_exit_counts_after_continue() {
    let (_, log) = drive(&[
        open(ROUTE),
        workdir_ready(),
        started(key("triage", 1), 1),
        bound(key("triage", 1), 1),
        report(key("triage", 1), custom("big")),
        exited(key("triage", 1), 1, None, 1),
        continue_run(1),
        started(key("triage", 1), 2),
        turn_ended(
            key("triage", 1),
            2,
            file(&key("triage", 1), "## Notes\nBig.\n"),
            true,
            2,
        ),
    ]);

    assert_eq!(blocks(&log), 0);
    assert_eq!(
        run_done(&log).first().map(|done| done.1.clone()),
        Some(Some(custom("big")))
    );
}

#[test]
fn qa_a_route_step_reporting_after_a_block_finishes_on_the_next_stop() {
    let (state, log) = drive(&[
        open(ROUTE),
        workdir_ready(),
        started(key("triage", 1), 1),
        turn_ended(
            key("triage", 1),
            1,
            file(&key("triage", 1), "## Notes\n"),
            true,
            1,
        ),
        report(key("triage", 1), custom("small")),
        report(key("triage", 1), custom("big")),
        turn_ended(
            key("triage", 1),
            1,
            file(&key("triage", 1), "## Notes\n"),
            true,
            1,
        ),
    ]);

    assert_eq!(blocks(&log), 1);
    assert_eq!(
        run_done(&log).first().map(|done| done.1.clone()),
        Some(Some(custom("big")))
    );
    assert_eq!(
        wants_but_conductor(&state),
        [PatchWant::Run {
            key: key("big", 1),
            continuation: None,
            message: None,
        }]
    );
}

#[test]
fn qa_success_and_changes_are_not_a_route_steps_to_report() {
    let (state, _) = drive(&[open(ROUTE), workdir_ready(), started(key("triage", 1), 1)]);

    for outcome in [Outcome::Success, Outcome::Fail, Outcome::Changes] {
        let decided = Patch::decide(&state, &report(key("triage", 1), outcome.clone()));
        assert!(
            matches!(decided, Err(PatchError::OutcomeNotLegal { .. })),
            "{outcome:?}: {decided:?}"
        );
    }
}

#[test]
fn qa_a_route_step_without_a_file_is_blocked_even_with_an_outcome() {
    let (_, log) = drive(&[
        open(ROUTE),
        workdir_ready(),
        started(key("triage", 1), 1),
        report(key("triage", 1), custom("small")),
        turn_ended(key("triage", 1), 1, None, true, 1),
    ]);

    let reasons: Vec<&str> = log
        .iter()
        .filter_map(|event| match event {
            PatchEvent::StopBlocked { reason, .. } => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reasons, ["Write your handoff to $PATCHBAY_HANDOFF"]);
}

#[test]
fn qa_a_shell_run_that_fails_carries_its_handoff_and_routes_on_fail() {
    let handoff = HandoffRef {
        path: PathBuf::from("/worktrees/qa/.patchbay/handoffs/01-tc-r1.md"),
        sha: HandoffSha::new("abc123"),
    };
    let (_, log) = drive(&[
        open(SHELL),
        workdir_ready(),
        started(key("tc", 1), 1),
        PatchCommand::TerminalExited {
            reason: None,
            exit: None,
            key: key("tc", 1),
            terminal: terminal(1),
            outcome: Some(Outcome::Fail),
            handoff: Some(handoff.clone()),
            restore_point: None,
            ask: ask(1),
            now: at(5),
        },
    ]);

    let written = log
        .iter()
        .position(|event| matches!(event, PatchEvent::HandoffWritten { .. }));
    let done = log
        .iter()
        .position(|event| matches!(event, PatchEvent::RunDone { .. }));
    assert!(written.is_some() && written < done, "{log:?}");
    assert_eq!(
        run_done(&log),
        [(key("tc", 1), Some(Outcome::Fail), Some(handoff))]
    );
}

#[test]
fn qa_the_gate_log_replays_through_stored_json() {
    let (live, log) = drive(&[
        open(ROUTE),
        workdir_ready(),
        started(key("triage", 1), 1),
        bound(key("triage", 1), 1),
        turn_ended(key("triage", 1), 1, None, true, 1),
        report(key("triage", 1), custom("small")),
        exited(key("triage", 1), 1, None, 1),
        continue_run(1),
        started(key("triage", 1), 2),
        turn_ended(key("triage", 1), 2, file(&key("triage", 1), "x"), true, 2),
    ]);

    let read: Vec<PatchEvent> = log
        .iter()
        .map(|event| ok(PatchEvent::from_json(event.to_json())))
        .collect();

    assert_eq!(read, log);
    let replayed = read.iter().fold(Patch::initial(), Patch::evolve);
    assert_eq!(replayed, live);
}

#[test]
fn qa_a_replayed_block_count_still_caps_the_run() {
    let mut commands = impl_live();
    commands.extend([
        turn_ended(key("impl", 1), 1, None, true, 1),
        turn_ended(key("impl", 1), 1, None, true, 1),
    ]);
    let (_, log) = drive(&commands);
    let replayed = log
        .iter()
        .map(|event| ok(PatchEvent::from_json(event.to_json())))
        .fold(Patch::initial(), |state, event| {
            Patch::evolve(state, &event)
        });

    let (_, last) = decide_then_fold(replayed, &turn_ended(key("impl", 1), 1, None, true, 1));

    assert_eq!(blocks(&last), 0);
    assert_eq!(run_done(&last), [(key("impl", 1), None, None)]);
}

#[test]
fn qa_a_handoff_with_crlf_line_endings_and_frontmatter_is_valid() {
    let text = "---\r\npatch: qa\r\noutcome: success\r\n---\r\n## What I did\r\nAdded it.\r\n\r\n## Known gaps\r\nNone.\r\n";
    let mut commands = impl_live();
    commands.push(turn_ended(
        key("impl", 1),
        1,
        file(&key("impl", 1), text),
        true,
        1,
    ));

    let (_, log) = drive(&commands);

    assert_eq!(blocks(&log), 0);
    assert_eq!(run_done(&log).len(), 1);
}

#[test]
fn qa_a_required_heading_only_in_the_frontmatter_or_a_fence_is_missing() {
    let text = "---\n## Known gaps\nx\n---\n## What I did\n```\n## Known gaps\nnone\n```\n";
    let mut commands = impl_live();
    commands.push(turn_ended(
        key("impl", 1),
        1,
        file(&key("impl", 1), text),
        true,
        1,
    ));

    let (_, log) = drive(&commands);

    let reasons: Vec<&str> = log
        .iter()
        .filter_map(|event| match event {
            PatchEvent::StopBlocked { reason, .. } => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        reasons,
        ["Write your handoff to $PATCHBAY_HANDOFF with sections: Known gaps"]
    );
}

#[test]
fn qa_a_subheading_alone_fills_its_section() {
    let text = "## What I did\n### The limiter\n## Known gaps\n### None\n";
    let mut commands = impl_live();
    commands.push(turn_ended(
        key("impl", 1),
        1,
        file(&key("impl", 1), text),
        true,
        1,
    ));

    let (_, log) = drive(&commands);

    assert_eq!(blocks(&log), 0);
    assert_eq!(run_done(&log).len(), 1);
}

#[test]
fn qa_report_on_a_shell_run_is_judged_by_its_kind() {
    let (state, _) = drive(&[open(SHELL), workdir_ready(), started(key("tc", 1), 1)]);

    let decided = Patch::decide(&state, &report(key("tc", 1), custom("big")));

    assert!(
        matches!(decided, Err(PatchError::OutcomeNotLegal { .. })),
        "{decided:?}"
    );
}

#[test]
fn qa_a_done_runs_terminal_closing_after_continue_leaves_the_forked_run_alone() {
    // triage#1 stops without a report and is done; the person continues it,
    // then closes triage#1's old terminal while triage#2 works.
    let (state, log) = drive(&[
        open(ROUTE),
        workdir_ready(),
        started(key("triage", 1), 1),
        bound(key("triage", 1), 1),
        turn_ended(key("triage", 1), 1, None, false, 1),
        continue_run(1),
        started(key("triage", 2), 2),
    ]);
    assert_eq!(run_done(&log), [(key("triage", 1), None, None)]);

    for command in [
        exited(key("triage", 1), 1, None, 2),
        turn_ended(
            key("triage", 1),
            1,
            file(&key("triage", 1), FILLED),
            true,
            2,
        ),
        started(key("triage", 1), 1),
    ] {
        assert_eq!(Patch::decide(&state, &command), Ok(vec![]), "{command:?}");
    }

    let (state, _) = decide_then_fold(state, &report(key("triage", 2), custom("small")));
    let (_, last) = decide_then_fold(
        state,
        &turn_ended(
            key("triage", 2),
            2,
            file(&key("triage", 2), FILLED),
            true,
            2,
        ),
    );
    assert_eq!(
        run_done(&last)
            .into_iter()
            .map(|(key, outcome, _)| (key, outcome))
            .collect::<Vec<_>>(),
        [(key("triage", 2), Some(custom("small")))]
    );
    assert!(next_asks(&last).is_empty());
}

#[test]
fn qa_a_gate_finished_runs_terminal_closing_after_a_replay_changes_nothing() {
    // The daemon restarts between the stop and the close: the state it
    // rebuilds from the stored log still knows the terminal is left.
    let mut commands = impl_live();
    commands.push(turn_ended(
        key("impl", 1),
        1,
        file(&key("impl", 1), FILLED),
        true,
        1,
    ));
    let (_, log) = drive(&commands);
    let replayed = log
        .iter()
        .map(|event| ok(PatchEvent::from_json(event.to_json())))
        .fold(Patch::initial(), |state, event| {
            Patch::evolve(state, &event)
        });

    for command in [
        exited(key("impl", 1), 1, None, 2),
        started(key("impl", 1), 1),
    ] {
        assert_eq!(
            Patch::decide(&replayed, &command),
            Ok(vec![]),
            "{command:?}"
        );
    }
    // The next step's run still starts.
    let (_, last) = decide_then_fold(replayed, &started(key("tc", 1), 3));
    assert!(matches!(
        last.as_slice(),
        [PatchEvent::TerminalStarted { .. }]
    ));
}

#[test]
fn qa_closing_a_gate_finished_runs_terminal_opens_no_exited_ask_while_tc_runs() {
    let mut commands = impl_live();
    commands.extend([
        turn_ended(key("impl", 1), 1, file(&key("impl", 1), FILLED), true, 1),
        started(key("tc", 1), 2),
        exited(key("impl", 1), 1, None, 2),
        exited(key("tc", 1), 2, Some(Outcome::Fail), 3),
    ]);

    let (_, log) = drive(&commands);

    let done: Vec<_> = run_done(&log)
        .into_iter()
        .map(|(key, outcome, _)| (key, outcome))
        .collect();
    assert_eq!(
        done,
        [
            (key("impl", 1), Some(Outcome::Success)),
            (key("tc", 1), Some(Outcome::Fail)),
        ]
    );
    assert_eq!(
        next_asks(&log),
        [(Some(key("tc", 1)), Some(Why::Ended(Outcome::Fail)))]
    );
}

/// Where the test patch's worktree goes.
fn worktree_spec() -> WorkdirSpec {
    WorkdirSpec::Worktree {
        repo: PathBuf::from("/repo"),
        path: PathBuf::from("/worktrees/rate-limit"),
    }
}

fn handoffs_written(events: &[PatchEvent]) -> Vec<HandoffSha> {
    events
        .iter()
        .filter_map(|event| match event {
            PatchEvent::HandoffWritten { sha, .. } => Some(sha.clone()),
            _ => None,
        })
        .collect()
}

fn file_with_sha(key: &RunKey, text: &str, sha: &str) -> Option<HandoffCheck> {
    file(key, text).map(|check| HandoffCheck {
        sha: HandoffSha::new(sha),
        ..check
    })
}

#[test]
fn an_unchanged_handoff_is_logged_once_across_blocked_stops() {
    let mut commands = impl_live();
    let lacking = "## What I did\nx\n";
    commands.extend([
        turn_ended(key("impl", 1), 1, file(&key("impl", 1), lacking), true, 1),
        turn_ended(key("impl", 1), 1, file(&key("impl", 1), lacking), true, 1),
        turn_ended(key("impl", 1), 1, file(&key("impl", 1), lacking), true, 1),
    ]);

    let (_, log) = drive(&commands);

    assert_eq!(blocks(&log), 2);
    assert_eq!(handoffs_written(&log), [HandoffSha::new("abc123")]);
}

#[test]
fn an_unchanged_handoff_is_not_logged_again_when_a_report_lets_the_stop_through() {
    let (_, log) = drive(&[
        open(ROUTE),
        workdir_ready(),
        started(key("triage", 1), 1),
        turn_ended(
            key("triage", 1),
            1,
            file(&key("triage", 1), "## Notes\n"),
            true,
            1,
        ),
        report(key("triage", 1), custom("small")),
        turn_ended(
            key("triage", 1),
            1,
            file(&key("triage", 1), "## Notes\n"),
            true,
            1,
        ),
    ]);

    assert_eq!(blocks(&log), 1);
    assert_eq!(run_done(&log).len(), 1);
    assert_eq!(handoffs_written(&log), [HandoffSha::new("abc123")]);
}

#[test]
fn a_changed_handoff_is_logged_again_after_a_block() {
    let mut commands = impl_live();
    commands.extend([
        turn_ended(
            key("impl", 1),
            1,
            file_with_sha(&key("impl", 1), "## What I did\nx\n", "aaa"),
            true,
            1,
        ),
        turn_ended(
            key("impl", 1),
            1,
            file_with_sha(&key("impl", 1), FILLED, "bbb"),
            true,
            1,
        ),
    ]);

    let (_, log) = drive(&commands);

    assert_eq!(
        handoffs_written(&log),
        [HandoffSha::new("aaa"), HandoffSha::new("bbb")]
    );
}

// qa round 2: the per-turn handoff dedupe across replay, exits and reviews.

#[test]
fn qa_a_replayed_log_still_knows_which_handoff_its_blocks_logged() {
    // The daemon restarts between two blocked stops on the same file.
    let lacking = "## What I did\nx\n";
    let mut commands = impl_live();
    commands.push(turn_ended(
        key("impl", 1),
        1,
        file(&key("impl", 1), lacking),
        true,
        1,
    ));
    let (live, log) = drive(&commands);
    let replayed = log
        .iter()
        .map(|event| ok(PatchEvent::from_json(event.to_json())))
        .fold(Patch::initial(), |state, event| {
            Patch::evolve(state, &event)
        });
    assert_eq!(replayed, live);

    let (_, next) = decide_then_fold(
        replayed,
        &turn_ended(key("impl", 1), 1, file(&key("impl", 1), lacking), true, 1),
    );

    assert_eq!(blocks(&next), 1);
    assert_eq!(handoffs_written(&next), []);
}

#[test]
fn qa_a_handoff_changed_and_changed_back_is_logged_each_time() {
    let mut commands = impl_live();
    commands.extend([
        turn_ended(
            key("impl", 1),
            1,
            file_with_sha(&key("impl", 1), "## What I did\nx\n", "aaa"),
            true,
            1,
        ),
        turn_ended(
            key("impl", 1),
            1,
            file_with_sha(&key("impl", 1), "## Known gaps\nx\n", "bbb"),
            true,
            1,
        ),
        turn_ended(
            key("impl", 1),
            1,
            file_with_sha(&key("impl", 1), "## What I did\nx\n", "aaa"),
            true,
            1,
        ),
    ]);

    let (_, log) = drive(&commands);

    assert_eq!(
        handoffs_written(&log),
        [
            HandoffSha::new("aaa"),
            HandoffSha::new("bbb"),
            HandoffSha::new("aaa")
        ]
    );
    assert_eq!(run_done(&log).len(), 1);
}

#[test]
fn qa_a_valid_stop_after_a_blocked_one_on_the_same_file_carries_it_in_run_done() {
    // Blocked on a lacking file, then the same path is filled: a new sha.
    let mut commands = impl_live();
    commands.extend([
        turn_ended(
            key("impl", 1),
            1,
            file_with_sha(&key("impl", 1), "## What I did\nx\n", "aaa"),
            true,
            1,
        ),
        turn_ended(
            key("impl", 1),
            1,
            file_with_sha(&key("impl", 1), FILLED, "bbb"),
            true,
            1,
        ),
    ]);

    let (_, log) = drive(&commands);

    let done = run_done(&log);
    assert_eq!(done.len(), 1);
    assert_eq!(
        done[0].2.as_ref().map(|handoff| handoff.sha.clone()),
        Some(HandoffSha::new("bbb"))
    );
}

#[test]
fn qa_the_exit_after_blocks_on_an_unchanged_file_still_finishes_with_it() {
    // Two blocks on a lacking file, then the third stop can't block: the
    // run is done with no outcome, and nothing is logged twice.
    let lacking = "## What I did\nx\n";
    let mut commands = impl_live();
    commands.extend([
        turn_ended(key("impl", 1), 1, file(&key("impl", 1), lacking), true, 1),
        turn_ended(key("impl", 1), 1, file(&key("impl", 1), lacking), true, 1),
        turn_ended(key("impl", 1), 1, file(&key("impl", 1), lacking), false, 1),
    ]);

    let (_, log) = drive(&commands);

    assert_eq!(handoffs_written(&log), [HandoffSha::new("abc123")]);
    assert_eq!(run_done(&log), [(key("impl", 1), None, None)]);
    assert_eq!(
        next_asks(&log),
        [(Some(key("impl", 1)), Some(Why::NoReport))]
    );
}

#[test]
fn qa_a_forked_run_logs_its_own_handoff() {
    let lacking = "## What I did\nx\n";
    let mut commands = impl_live();
    commands.extend([
        turn_ended(key("impl", 1), 1, file(&key("impl", 1), lacking), true, 1),
        turn_ended(key("impl", 1), 1, file(&key("impl", 1), lacking), true, 1),
        turn_ended(key("impl", 1), 1, file(&key("impl", 1), lacking), true, 1),
        continue_run(1),
        started(key("impl", 2), 2),
        turn_ended(key("impl", 2), 2, file(&key("impl", 1), lacking), true, 2),
    ]);

    let (_, log) = drive(&commands);

    // Same path and sha as impl 1's, but impl 2 never logged it.
    assert_eq!(handoffs_written(&log).len(), 2);
}
