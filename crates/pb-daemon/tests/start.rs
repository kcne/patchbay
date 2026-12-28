//! A shell patch's whole journey on a temp git repo with its own
//! `PATCHBAY_HOME` (#127). Every test drives `patchbayd serve` over its socket
//! (`common::Fixture`, #248, #261).

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use pb_core::{
    ActionTaken, AskKind, By, Cleanup, Decider, Outcome, Patch, PatchEvent, PatchState,
    PatchStatus, PatchWant, Resolution, ReviewAnswer, Via,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use common::{Fixture, Started, git, or_panic, set_mode};
use pb_proto::{ErrorData, Line, Method, Request, RequestId, code};

/// The start went through and the patch waits on one ask, or a panic showing why not.
fn assert_waits_on_ask(started: &Started) {
    assert!(started.refused.is_none(), "{started:?}");
    assert_eq!(started.open.len(), 1, "{started:?}");
}

/// `patch.start` refused with invalid params, naming `what`; the refusal's message.
fn assert_refused(started: &Started, what: &str) {
    let Some(refused) = &started.refused else {
        panic!("not refused: {started:?}");
    };
    assert_eq!(refused.code, code::INVALID_PARAMS, "{refused:?}");
    assert!(refused.message.contains(what), "{refused:?}");
}

fn of_type<'a>(log: &'a [Value], event_type: &str) -> Vec<&'a Value> {
    log.iter()
        .filter(|event| event["type"] == event_type)
        .collect()
}

fn fold(events: &[PatchEvent]) -> PatchState {
    events.iter().fold(Patch::initial(), Patch::evolve)
}

/// The handoff file `HandoffWritten` names, and its event.
fn handoff(log: &[Value]) -> (String, Value) {
    let written = of_type(log, "HandoffWritten");
    assert_eq!(written.len(), 1, "{log:?}");
    let path = or_panic(
        written[0]["path"].as_str().ok_or("path isn't a string"),
        "HandoffWritten",
    );
    let text = or_panic(fs::read_to_string(path), "handoff file");
    (text, written[0].clone())
}

/// One shell step `id` running `command` and then failing, with no edges: a
/// success end only finishes the phase, and these tests need the `next` ask.
fn one_step(id: &str, command: &str) -> String {
    format!(
        r#"name = "Check"
start = "{id}"

[[step]]
id = "{id}"
kind = "shell"
command = '''{command}
exit 1'''
"#
    )
}

#[test]
fn invalid_workflow_prints_diagnostics_and_exits_2() {
    let fixture = Fixture::new();
    let workflow = r#"name = "Check"
start = "nowhere"

[[step]]
id = "test"
kind = "shell"
command = "true"
"#;

    let started = fixture.start(workflow, "add rate limiting", &[]);

    assert_refused(&started, "MissingStart");
    assert!(nothing_written(&fixture));
}

#[test]
fn failing_shell_step_follows_fail_edge() {
    let fixture = Fixture::new();
    let workflow = r#"name = "Check"
start = "test"

[[step]]
id = "test"
kind = "shell"
command = "exit 1"

[[step]]
id = "fix"
kind = "shell"
command = "exit 1"

[[edge]]
from = "test"
to = "fix"
on = "fail"
"#;

    let started = fixture.start(workflow, "add rate limiting", &[]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    let taken = of_type(&log, "EdgeTaken");
    assert_eq!(taken.len(), 1, "{log:?}");
    assert_eq!(taken[0]["from"], "p1/test#1");
    assert_eq!(taken[0]["outcome"], "fail");
    let fixed = of_type(&log, "RunDone")
        .into_iter()
        .filter(|done| done["key"] == "p1/fix#1")
        .count();
    assert_eq!(fixed, 1, "{log:?}");
}

#[test]
fn run_cap_opens_next_ask() {
    let fixture = Fixture::new();
    let workflow = r#"name = "Check"
start = "test"

[[step]]
id = "test"
kind = "shell"
command = "exit 1"
max_runs = 2

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "test"
to = "test"
on = "fail"

# Validation wants a way out (`NoEnd`); the run never takes it.
[[edge]]
from = "test"
to = "done"
"#;

    let started = fixture.start(workflow, "add rate limiting", &[]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    let done: Vec<&Value> = of_type(&log, "RunDone");
    let keys: Vec<&Value> = done.iter().map(|event| &event["key"]).collect();
    assert_eq!(keys, ["p1/test#1", "p1/test#2"], "{log:?}");
    let last = &log[log.len() - 1];
    assert_eq!(last["type"], "AskOpened", "{log:?}");
    assert_eq!(last["kind"], "next");
    assert_eq!(last["why"]["kind"], "cap");
}

#[test]
fn event_log_replays_to_same_state() {
    let fixture = Fixture::new();
    let started = fixture.start(&one_step("test", "true"), "add rate limiting", &[]);
    assert_waits_on_ask(&started);

    let log = fixture.log();
    let events = fixture.events();

    for (json, event) in log.iter().zip(&events) {
        assert_eq!(&event.to_json(), json);
    }
    let once = fold(&events);
    let twice = fold(&events);
    assert_eq!(once, twice);
    // The Conductor (D53) is wanted beside the ask.
    let mut wants = Patch::wants(&once);
    wants.retain(|want| !matches!(want, PatchWant::Conductor { .. }));
    let [PatchWant::Ask { ask }] = wants.as_slice() else {
        panic!("one ask: {wants:?}");
    };
    assert_eq!(started.open[0].id, *ask, "{started:?}");
}

#[test]
fn shell_workflow_stops_at_its_first_ask() {
    let fixture = Fixture::new();

    let started = fixture.start(&one_step("test", "true"), "add rate limiting", &[]);

    assert_waits_on_ask(&started);
    assert_eq!(started.open[0].kind, AskKind::Next, "{started:?}");
    assert_eq!(
        started.open[0].why.as_deref(),
        Some("ended(fail)"),
        "{started:?}"
    );
    let state = fold(&fixture.events());
    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn shell_handoff_has_command_exit_and_last_200_lines() {
    let fixture = Fixture::new();
    // Every 50th line in red, so the handoff must remove the colour codes.
    let command = r#"i=1; while [ $i -le 300 ]; do if [ $((i % 50)) -eq 0 ]; then printf '\033[31mline %d\033[0m\n' $i; else echo "line $i"; fi; i=$((i + 1)); done; exit 3"#;

    let started = fixture.start(&one_step("test", command), "add rate limiting", &[]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    let (text, written) = handoff(&log);
    let sha: String = Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(written["sha"], sha.as_str());
    let frontmatter: Vec<&str> = text.lines().take_while(|l| *l != "## Command").collect();
    assert!(frontmatter.contains(&"outcome: fail"), "{text}");
    assert!(frontmatter.contains(&"exit: 3"), "{text}");
    let (_, after_command) = or_panic(text.split_once("## Command").ok_or("none"), "## Command");
    let (command_section, output_section) = or_panic(
        after_command.split_once("## Output").ok_or("none"),
        "## Output",
    );
    assert!(command_section.contains(command), "{text}");
    let kept: Vec<&str> = output_section
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with("```"))
        .collect();
    let expected: Vec<String> = (101..=300).map(|i| format!("line {i}")).collect();
    assert_eq!(kept, expected);
    assert!(!text.contains('\u{1b}'), "{text}");
}

#[test]
fn shell_step_killed_by_signal_fails() {
    let fixture = Fixture::new();

    let started = fixture.start(&one_step("test", "kill -9 $$"), "add rate limiting", &[]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    let done = of_type(&log, "RunDone");
    assert_eq!(done.len(), 1, "{log:?}");
    assert_eq!(done[0]["outcome"], "fail");
    let (text, _) = handoff(&log);
    assert!(text.lines().any(|line| line == "signal: 9"), "{text}");
}

#[test]
fn taken_name_gets_a_suffix() {
    let fixture = Fixture::new();
    git(&fixture.repo, &["branch", "pb/add-rate-limiting"]);

    let started = fixture.start(
        &one_step("test", "true"),
        "add rate limiting",
        &["--name", "add-rate-limiting"],
    );

    assert_waits_on_ask(&started);
    let log = fixture.log();
    let opened = of_type(&log, "PatchOpened");
    assert_eq!(opened[0]["branch"], "pb/add-rate-limiting-2", "{log:?}");
    let ready = of_type(&log, "WorkdirReady");
    let path = or_panic(ready[0]["path"].as_str().ok_or("none"), "WorkdirReady path");
    assert!(path.ends_with("/add-rate-limiting-2"), "{path}");
    assert!(Path::new(path).is_dir(), "{path}");
}

#[test]
fn the_stored_name_is_the_one_start_chose() {
    let fixture = Fixture::new();
    git(&fixture.repo, &["branch", "pb/add-rate-limiting"]);

    let started = fixture.start(
        &one_step("test", "true"),
        "add rate limiting",
        &["--name", "add-rate-limiting"],
    );

    assert_waits_on_ask(&started);
    let log = fixture.log();
    let opened = of_type(&log, "PatchOpened");
    assert_eq!(opened[0]["name"], "add-rate-limiting-2", "{log:?}");
}

#[test]
fn reviewed_shell_step_stops_at_its_review_ask() {
    let fixture = Fixture::new();
    let workflow = format!(
        "{}review = {{ by = \"human\" }}\n",
        one_step("test", "true")
    );

    let started = fixture.start(&workflow, "add rate limiting", &[]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    let last = &log[log.len() - 1];
    assert_eq!(last["type"], "RunExited", "{log:?}");
    let asks = of_type(&log, "AskOpened");
    assert_eq!(asks.len(), 1, "{log:?}");
    assert_eq!(asks[0]["kind"], "review");
    assert_eq!(started.open[0].kind, AskKind::Review, "{started:?}");
}

// qa (#127): attacks on the invariants beyond the acceptance tests.

fn git_out(dir: &Path, args: &[&str]) -> String {
    let output = or_panic(
        Command::new("git").arg("-C").arg(dir).args(args).output(),
        "git did not run",
    );
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn workdir(log: &[Value]) -> PathBuf {
    let ready = of_type(log, "WorkdirReady");
    PathBuf::from(or_panic(
        ready[0]["path"].as_str().ok_or("none"),
        "WorkdirReady path",
    ))
}

/// The `## Output` section's lines, fences and blank lines left out.
fn output_lines(text: &str) -> Vec<String> {
    let (_, output) = or_panic(text.split_once("## Output").ok_or("none"), "## Output");
    output
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with("```"))
        .map(str::to_owned)
        .collect()
}

fn nothing_written(fixture: &Fixture) -> bool {
    fs::read_dir(fixture.home.join("patches")).map_or(0, |dir| dir.count()) == 0
}

#[test]
fn shell_step_runs_in_the_worktree_not_the_repo() {
    let fixture = Fixture::new();

    let started = fixture.start(&one_step("test", "touch made-here"), "x", &[]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    assert!(workdir(&log).join("made-here").is_file(), "{log:?}");
    assert!(!fixture.repo.join("made-here").exists());
}

#[test]
fn restore_points_bracket_each_run() {
    let fixture = Fixture::new();

    let started = fixture.start(&one_step("test", "echo hi > made-here"), "x", &[]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    let patch = or_panic(
        of_type(&log, "PatchOpened")[0]["patch"]
            .as_str()
            .ok_or("none"),
        "patch id",
    )
    .to_owned();
    let start = git_out(
        &fixture.repo,
        &[
            "rev-parse",
            &format!("refs/patchbay/{patch}/p1/test#1/start"),
        ],
    );
    let end = git_out(
        &fixture.repo,
        &["rev-parse", &format!("refs/patchbay/{patch}/p1/test#1/end")],
    );
    assert_ne!(start, end, "the run changed a file");
    assert_eq!(
        of_type(&log, "TerminalStarted")[0]["restore_point"],
        start.as_str()
    );
    assert_eq!(of_type(&log, "RunDone")[0]["restore_point"], end.as_str());
    let files = git_out(&fixture.repo, &["ls-tree", "--name-only", &end]);
    assert!(files.lines().any(|f| f == "made-here"), "{files}");
    assert!(!files.contains(".patchbay"), "handoffs left out: {files}");
    // The user's branch never moves.
    assert_eq!(
        git_out(&fixture.repo, &["rev-list", "--count", "main"]),
        "1"
    );
}

#[test]
fn handoffs_stay_out_of_git_status() {
    let fixture = Fixture::new();

    let started = fixture.start(&one_step("test", "true"), "x", &[]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    let status = git_out(
        &workdir(&log),
        &["status", "--porcelain", "--untracked-files=all"],
    );
    assert_eq!(status, "", "the worktree stays clean");
    assert_eq!(git_out(&fixture.repo, &["status", "--porcelain"]), "");
}

#[test]
fn each_run_writes_its_own_handoff() {
    let fixture = Fixture::new();
    let workflow = r#"name = "Check"
start = "test"

[[step]]
id = "test"
kind = "shell"
command = "echo first"

[[step]]
id = "fix"
kind = "shell"
command = "echo second; exit 1"

[[edge]]
from = "test"
to = "fix"
"#;

    let started = fixture.start(workflow, "x", &[]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    let written = of_type(&log, "HandoffWritten");
    let names: Vec<String> = written
        .iter()
        .map(|w| {
            let path = Path::new(w["path"].as_str().unwrap_or_default()).to_path_buf();
            let text = or_panic(fs::read_to_string(&path), "handoff file");
            let sha: String = Sha256::digest(text.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(w["sha"], sha.as_str());
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(names, ["01-test-r1.md", "02-fix-r1.md"], "{log:?}");
    let done = of_type(&log, "RunDone");
    for (done, written) in done.iter().zip(&written) {
        assert_eq!(done["handoff"]["path"], written["path"]);
        assert_eq!(done["handoff"]["sha"], written["sha"]);
    }
}

#[test]
fn handoff_keeps_stderr_and_an_unterminated_last_line() {
    let fixture = Fixture::new();

    let started = fixture.start(
        &one_step("test", "echo out; echo err >&2; printf 'last'"),
        "x",
        &[],
    );

    assert_waits_on_ask(&started);
    let (text, _) = handoff(&fixture.log());
    let mut lines = output_lines(&text);
    lines.sort();
    assert_eq!(lines, ["err", "last", "out"], "{text}");
}

#[test]
fn handoff_keeps_the_last_200_of_201_lines() {
    let fixture = Fixture::new();

    let started = fixture.start(
        &one_step(
            "test",
            "i=1; while [ $i -le 201 ]; do echo \"line $i\"; i=$((i + 1)); done",
        ),
        "x",
        &[],
    );

    assert_waits_on_ask(&started);
    let (text, _) = handoff(&fixture.log());
    let expected: Vec<String> = (2..=201).map(|i| format!("line {i}")).collect();
    assert_eq!(output_lines(&text), expected);
}

#[test]
fn handoff_of_a_silent_run_has_an_empty_output() {
    let fixture = Fixture::new();

    let started = fixture.start(&one_step("test", "true"), "x", &[]);

    assert_waits_on_ask(&started);
    let (text, _) = handoff(&fixture.log());
    assert!(text.contains("## Output"), "{text}");
    assert!(output_lines(&text).is_empty(), "{text}");
    assert!(text.lines().any(|line| line == "exit: 1"), "{text}");
    assert!(text.lines().any(|line| line == "outcome: fail"), "{text}");
}

#[test]
fn starting_the_same_brief_twice_suffixes_the_second() {
    let fixture = Fixture::new();
    let workflow = one_step("test", "true");

    let first = fixture.start(&workflow, "add rate limiting", &[]);
    let second = fixture.start(&workflow, "add rate limiting", &[]);

    assert_waits_on_ask(&first);
    assert_waits_on_ask(&second);
    let mut branches: Vec<String> = fixture
        .logs()
        .iter()
        .map(|log| {
            of_type(log, "PatchOpened")[0]["branch"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    branches.sort();
    assert_eq!(branches, ["pb/add-rate-limiting", "pb/add-rate-limiting-2"]);
    for log in fixture.logs() {
        assert!(workdir(&log).is_dir(), "{log:?}");
    }
}

#[test]
fn taken_folder_without_its_branch_gets_a_suffix() {
    let fixture = Fixture::new();
    let workflow = one_step("test", "true");
    let first = fixture.start(&workflow, "x", &["--name", "x"]);
    assert_waits_on_ask(&first);
    // The branch goes, the folder stays.
    let folder = workdir(&fixture.log());
    git(
        &fixture.repo,
        &[
            "worktree",
            "remove",
            "--force",
            folder.to_str().unwrap_or_default(),
        ],
    );
    git(&fixture.repo, &["branch", "-D", "pb/x"]);
    or_panic(fs::create_dir_all(&folder), "leftover folder");

    let second = fixture.start(&workflow, "x", &["--name", "x"]);

    assert_waits_on_ask(&second);
    let branches: Vec<String> = fixture
        .logs()
        .iter()
        .map(|log| {
            of_type(log, "PatchOpened")[0]["branch"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert!(branches.contains(&"pb/x-2".to_owned()), "{branches:?}");
}

#[test]
fn fail_loop_without_max_runs_stops_at_the_default_cap() {
    let fixture = Fixture::new();
    let workflow = r#"name = "Check"
start = "test"

[[step]]
id = "test"
kind = "shell"
command = "exit 1"

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "test"
to = "test"
on = "fail"

[[edge]]
from = "test"
to = "done"
"#;

    let started = fixture.start(workflow, "x", &[]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunDone").len(), 3, "{log:?}");
    let last = &log[log.len() - 1];
    assert_eq!(last["why"]["kind"], "cap", "{log:?}");
    assert_eq!(last["run"], "p1/test#3");
}

#[test]
fn max_runs_of_one_caps_after_the_first_run() {
    let fixture = Fixture::new();
    let workflow = r#"name = "Check"
start = "test"

[[step]]
id = "test"
kind = "shell"
command = "exit 1"
max_runs = 1

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "test"
to = "test"
on = "fail"

[[edge]]
from = "test"
to = "done"
"#;

    let started = fixture.start(workflow, "x", &[]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{log:?}");
    assert_eq!(log[log.len() - 1]["why"]["kind"], "cap", "{log:?}");
    assert_eq!(started.open[0].why.as_deref(), Some("cap"), "{started:?}");
}

#[test]
fn unparseable_workflow_exits_2_and_writes_nothing() {
    let fixture = Fixture::new();

    let started = fixture.start("name = \"Check\"\nstart = ", "x", &[]);

    assert_refused(&started, "not valid TOML");
    assert!(nothing_written(&fixture));
}

#[test]
fn bad_name_exits_2_and_writes_nothing() {
    let fixture = Fixture::new();

    for name in ["Add Rate", "", "-x", "a/b"] {
        let arg = format!("--name={name}");
        let started = fixture.start(&one_step("test", "true"), "x", &[&arg]);

        assert_refused(&started, "name: ");
        assert!(nothing_written(&fixture), "{name}");
    }
}

#[test]
fn brief_slug_names_the_branch() {
    let fixture = Fixture::new();

    let started = fixture.start(
        &one_step("test", "true"),
        "Add rate limiting to the API, please!",
        &[],
    );

    assert_waits_on_ask(&started);
    let log = fixture.log();
    assert_eq!(
        of_type(&log, "PatchOpened")[0]["branch"],
        "pb/add-rate-limiting-to-the"
    );
    assert_eq!(
        of_type(&log, "PatchOpened")[0]["brief"],
        "Add rate limiting to the API, please!"
    );
}

#[test]
fn repo_flag_works_from_another_directory() {
    let fixture = Fixture::new();
    let repo = fixture.repo.to_string_lossy().into_owned();

    let started = fixture.start(&one_step("test", "true"), "x", &["--repo", &repo]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    assert!(workdir(&log).is_dir());
    assert_eq!(
        git_out(&fixture.repo, &["branch", "--list", "pb/x"])
            .trim_start_matches("+ ")
            .trim(),
        "pb/x"
    );
}

#[test]
fn stdin_of_a_shell_step_is_empty() {
    let fixture = Fixture::new();

    // `cat` would hang if stdin were the terminal's.
    let started = fixture.start(&one_step("test", "cat; echo done"), "x", &[]);

    assert_waits_on_ask(&started);
    let (text, _) = handoff(&fixture.log());
    assert_eq!(output_lines(&text), ["done"]);
}

#[test]
fn repo_that_isnt_git_exits_2_and_writes_nothing() {
    let fixture = Fixture::new();
    let plain = fixture.root.join("plain");
    or_panic(fs::create_dir(&plain), "plain dir");
    let plain = plain.to_string_lossy().into_owned();

    let started = fixture.start(&one_step("test", "true"), "x", &["--repo", &plain]);

    assert_refused(&started, "not a git repository");
    assert!(nothing_written(&fixture));
}

#[test]
fn workflow_with_a_skill_step_exits_2_and_writes_nothing() {
    let fixture = Fixture::new();
    let workflow = r#"name = "Check"
start = "test"

[[step]]
id = "test"
kind = "shell"
command = "true"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
mode = "headless"
skill = "project:fix"

[[edge]]
from = "test"
to = "impl"
on = "success"
"#;

    let started = fixture.start(workflow, "x", &[]);

    assert_refused(&started, "impl");
    assert!(nothing_written(&fixture));
    assert_eq!(git_out(&fixture.repo, &["branch", "--list", "pb/*"]), "");
}

#[test]
fn missing_skill_is_named_even_without_claude() {
    let fixture = Fixture::new();
    let workflow = r#"name = "Check"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
mode = "headless"
skill = "project:fix"
"#;

    // The fixture's daemon has no `claude`: the skill, not the program, is what's wrong.
    let started = fixture.start(workflow, "x", &[]);

    assert_refused(&started, "skill `project:fix`");
    assert!(nothing_written(&fixture));
}

#[test]
fn shell_step_that_cant_start_fails() {
    let fixture = Fixture::new();
    let workflow = r#"name = "Check"
start = "wipe"

[[step]]
id = "wipe"
kind = "shell"
command = 'rm -rf "$PWD"'

[[step]]
id = "test"
kind = "shell"
command = "true"

[[edge]]
from = "wipe"
to = "test"
on = "success"
"#;

    let started = fixture.start(workflow, "x", &[]);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    let done = of_type(&log, "RunDone");
    assert_eq!(done.len(), 2, "{log:?}");
    assert_eq!(done[1]["key"], "p1/test#1");
    assert_eq!(done[1]["outcome"], "fail");
    // The workdir isn't brought back to hold a handoff.
    assert!(!workdir(&log).exists());
    assert!(
        fixture.daemon_log().contains("couldn't start"),
        "{}",
        fixture.daemon_log()
    );
}

// The socket harness's own behaviour (#248).

#[test]
#[should_panic(expected = r#"unsent lines after the patch ended: ["continue"]"#)]
fn leftover_lines_after_close_fail_the_test() {
    let fixture = Fixture::new();

    fixture.answer(&one_step("test", "true"), "x", "close\ncontinue\n");
}

#[test]
fn a_refused_line_leaves_the_same_ask_open() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", "true"), "x", "goto\nclose\n");

    assert_eq!(started.refusals.len(), 1, "{started:?}");
    assert!(started.open.is_empty(), "{started:?}");
    let log = fixture.log();
    let asks = of_type(&log, "AskOpened");
    let answers = of_type(&log, "Answered");
    assert_eq!(asks.len(), 1, "{log:?}");
    assert_eq!(answers.len(), 1, "{log:?}");
    assert_eq!(answers[0]["ask"], asks[0]["ask"], "{log:?}");
    assert_eq!(fold(&fixture.events()).status(), Some(PatchStatus::Closed));
}

#[test]
fn a_y_after_an_unfinished_work_refusal_confirms() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", LEAVES_WORK), "x", "close delete\ny\n");

    let codes: Vec<i64> = started.refusals.iter().map(|r| r.code).collect();
    assert_eq!(codes, [code::UNFINISHED_WORK], "{started:?}");
    assert!(started.open.is_empty(), "{started:?}");
    let log = fixture.log();
    assert_eq!(of_type(&log, "PatchClosed")[0]["cleanup"], "delete");
}

#[test]
fn another_line_after_an_unfinished_work_refusal_declines_and_is_used_up() {
    let fixture = Fixture::new();

    let started = fixture.answer(
        &one_step("test", LEAVES_WORK),
        "x",
        "close delete\nclose keep\n",
    );

    let codes: Vec<i64> = started.refusals.iter().map(|r| r.code).collect();
    assert_eq!(codes, [code::UNFINISHED_WORK], "{started:?}");
    assert_eq!(started.open.len(), 1, "{started:?}");
    let log = fixture.log();
    assert!(of_type(&log, "Answered").is_empty(), "{log:?}");
}

#[test]
fn followup_by_name_reads_the_repos_workflows_folder() {
    let fixture = Fixture::new();
    let workflows = fixture.repo.join(".patchbay").join("workflows");
    or_panic(fs::create_dir_all(&workflows), "workflows dir");
    or_panic(
        fs::write(workflows.join("lint.toml"), one_step("lint", "true")),
        "lint.toml",
    );

    let started = fixture.answer(&one_step("test", "true"), "x", "followup lint\nclose\n");

    assert!(started.refusals.is_empty(), "{started:?}");
    let log = fixture.log();
    assert_eq!(of_type(&log, "PhaseStarted").len(), 2, "{log:?}");
}

#[test]
fn followup_to_a_missing_name_is_a_refusal_listing_the_names() {
    let fixture = Fixture::new();
    let workflows = fixture.repo.join(".patchbay").join("workflows");
    or_panic(fs::create_dir_all(&workflows), "workflows dir");
    or_panic(
        fs::write(workflows.join("lint.toml"), one_step("lint", "true")),
        "lint.toml",
    );

    let started = fixture.answer(&one_step("test", "true"), "x", "followup nope\nclose\n");

    let [refusal] = started.refusals.as_slice() else {
        panic!("one refusal: {started:?}");
    };
    assert!(
        refusal.message.contains("no workflow `nope`"),
        "{refusal:?}"
    );
    assert!(refusal.message.contains("it has: lint"), "{refusal:?}");
}

#[test]
fn reply_answers_the_open_ask_and_settles() {
    let fixture = Fixture::new();
    let started = fixture.start(&one_step("test", "true"), "x", &[]);
    assert_waits_on_ask(&started);

    let result = fixture.reply("close");

    assert!(result.is_ok(), "{result:?}");
    let log = fixture.log();
    assert_eq!(of_type(&log, "PatchClosed").len(), 1, "{log:?}");
}

#[test]
fn reply_with_a_line_that_isnt_an_answer_is_an_error_and_the_ask_stays_open() {
    let fixture = Fixture::new();
    let started = fixture.start(&one_step("test", "true"), "x", &[]);
    assert_waits_on_ask(&started);

    let result = fixture.reply("goto");

    let Err(refusal) = result else {
        panic!("not refused");
    };
    assert_eq!(refusal.code, code::INVALID_PARAMS, "{refusal:?}");
    let log = fixture.log();
    assert!(of_type(&log, "Answered").is_empty(), "{log:?}");
}

#[test]
fn an_uppercase_y_after_an_unfinished_work_refusal_confirms() {
    for reply in ["Y", "YES", "Yes"] {
        let fixture = Fixture::new();

        let started = fixture.answer(
            &one_step("test", LEAVES_WORK),
            "x",
            &format!("close delete\n{reply}\n"),
        );

        assert!(started.open.is_empty(), "{reply}: {started:?}");
        let log = fixture.log();
        assert_eq!(
            of_type(&log, "PatchClosed")[0]["cleanup"],
            "delete",
            "{reply}"
        );
    }
}

#[test]
fn no_line_after_an_unfinished_work_refusal_records_nothing() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", LEAVES_WORK), "x", "close delete\n");

    let codes: Vec<i64> = started.refusals.iter().map(|r| r.code).collect();
    assert_eq!(codes, [code::UNFINISHED_WORK], "{started:?}");
    assert_eq!(started.open.len(), 1, "{started:?}");
    let log = fixture.log();
    assert!(of_type(&log, "PatchClosed").is_empty(), "{log:?}");
    assert!(workdir(&log).join("untracked.txt").is_file());
}

#[test]
fn a_declined_delete_lets_the_next_line_answer_the_same_ask() {
    let fixture = Fixture::new();

    let started = fixture.answer(
        &one_step("test", LEAVES_WORK),
        "x",
        "close delete\nn\nclose delete\ny\n",
    );

    let codes: Vec<i64> = started.refusals.iter().map(|r| r.code).collect();
    assert_eq!(
        codes,
        [code::UNFINISHED_WORK, code::UNFINISHED_WORK],
        "{started:?}"
    );
    assert!(started.open.is_empty(), "{started:?}");
    let log = fixture.log();
    assert_eq!(of_type(&log, "Answered").len(), 1, "{log:?}");
    assert_eq!(of_type(&log, "WorkdirRemoved").len(), 1, "{log:?}");
}

#[test]
fn a_y_after_a_line_refused_for_another_reason_is_a_line_of_its_own() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", "true"), "x", "goto\ny\nclose\n");

    assert_eq!(started.refusals.len(), 2, "{started:?}");
    assert!(started.open.is_empty(), "{started:?}");
    let log = fixture.log();
    assert_eq!(of_type(&log, "Answered").len(), 1, "{log:?}");
    assert_eq!(of_type(&log, "PatchClosed")[0]["cleanup"], "keep");
}

#[test]
fn reply_to_a_delete_over_unfinished_work_is_refused_and_the_ask_stays_open() {
    let fixture = Fixture::new();
    let started = fixture.start(&one_step("test", LEAVES_WORK), "x", &[]);
    assert_waits_on_ask(&started);

    let result = fixture.reply("close delete");

    let Err(refusal) = result else {
        panic!("not refused");
    };
    assert_eq!(refusal.code, code::UNFINISHED_WORK, "{refusal:?}");
    assert_eq!(fixture.open_asks().len(), 1);
    let log = fixture.log();
    assert!(of_type(&log, "Answered").is_empty(), "{log:?}");
}

#[test]
fn followup_to_a_missing_name_lists_only_toml_workflows_sorted() {
    let fixture = Fixture::new();
    let workflows = fixture.repo.join(".patchbay").join("workflows");
    or_panic(fs::create_dir_all(&workflows), "workflows dir");
    for file in ["lint.toml", "a.toml", "notes.md"] {
        or_panic(fs::write(workflows.join(file), one_step("s", "true")), file);
    }

    let started = fixture.answer(&one_step("test", "true"), "x", "followup nope\nclose\n");

    assert_line_refused(&started, "it has: a, lint");
    assert_closed(&fixture, &started);
}

#[test]
fn an_invalid_followup_by_name_is_refused_naming_its_file() {
    let fixture = Fixture::new();
    let workflows = fixture.repo.join(".patchbay").join("workflows");
    or_panic(fs::create_dir_all(&workflows), "workflows dir");
    or_panic(
        fs::write(workflows.join("bad.toml"), "not toml ["),
        "bad.toml",
    );

    let started = fixture.answer(&one_step("test", "true"), "x", "followup bad\nclose\n");

    let path = workflows.join("bad.toml").display().to_string();
    assert_line_refused(&started, &path);
    assert_closed(&fixture, &started);
}

#[test]
fn a_followup_phase_closed_with_delete_settles_after_the_cleanup() {
    let fixture = Fixture::new();
    let workflows = fixture.repo.join(".patchbay").join("workflows");
    or_panic(fs::create_dir_all(&workflows), "workflows dir");
    or_panic(
        fs::write(workflows.join("lint.toml"), one_step("lint", "true")),
        "lint.toml",
    );

    let started = fixture.answer(
        &one_step("test", "true"),
        "x",
        "followup lint\nclose delete\n",
    );

    assert_closed(&fixture, &started);
    let log = fixture.log();
    assert_eq!(of_type(&log, "WorkdirRemoved").len(), 1, "{log:?}");
    assert!(!workdir(&log).exists());
}

#[test]
fn a_close_with_delete_whose_cleanup_fails_settles_on_the_logged_failure() {
    let fixture = Fixture::new();
    let started = fixture.start(&one_step("test", "echo hi"), "x", &[]);
    assert_eq!(started.open.len(), 1, "{started:?}");
    let log = fixture.log();
    let patch = or_panic(
        log[0]["patch"].as_str().ok_or("patch id"),
        "PatchOpened patch",
    );
    // A file where the kept handoffs' folder goes: the cleanup can't copy them out.
    let kept = fixture.home.join("patches").join(patch).join("handoffs");
    or_panic(fs::write(&kept, "in the way"), "handoffs file");

    let replied = fixture.reply("close delete");

    assert_eq!(replied, Ok(()));
    let daemon = fixture.daemon_log();
    assert!(daemon.contains("couldn't delete the workdir"), "{daemon}");
    let log = fixture.log();
    assert!(of_type(&log, "WorkdirRemoved").is_empty(), "{log:?}");
    assert!(workdir(&log).exists());
}

// #186: answering asks on stdin.

/// The answers in the log, in order.
fn answers(events: &[PatchEvent]) -> Vec<PatchEvent> {
    events
        .iter()
        .filter(|event| matches!(event, PatchEvent::Answered { .. }))
        .cloned()
        .collect()
}

/// The start went through, every line was taken and the patch closed, or a
/// panic showing what the daemon refused.
fn assert_closed(fixture: &Fixture, started: &Started) {
    assert_started(started);
    assert!(started.open.is_empty(), "{started:?}");
    assert_eq!(
        fold(&fixture.events()).status(),
        Some(PatchStatus::Closed),
        "{started:?}"
    );
}

/// The refusal messages of the answer lines, in order.
fn refusal_messages(started: &Started) -> String {
    started
        .refusals
        .iter()
        .map(|refusal| refusal.message.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Exactly one answer line was refused with invalid params, naming `what`.
fn assert_line_refused(started: &Started, what: &str) {
    let [refusal] = started.refusals.as_slice() else {
        panic!("one refusal: {started:?}");
    };
    assert_eq!(refusal.code, code::INVALID_PARAMS, "{refusal:?}");
    assert!(refusal.message.contains(what), "{refusal:?}");
}

/// The start went through, or a panic showing why not.
fn assert_started(started: &Started) {
    assert!(started.refused.is_none(), "{started:?}");
}

/// One shell step `test` running `command`, with no edges, reviewed by a person.
fn reviewed_step(command: &str) -> String {
    format!(
        "{}review = {{ by = \"human\" }}\n",
        one_step("test", command)
    )
}

#[test]
fn shell_workflow_reaches_next_ask_and_closes() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", "true"), "x", "close\n");

    assert_closed(&fixture, &started);
    let events = fixture.events();
    let answered = answers(&events);
    let [
        PatchEvent::Answered {
            action,
            text,
            by,
            via,
            ..
        },
    ] = answered.as_slice()
    else {
        panic!("one answer: {answered:?}");
    };
    assert_eq!(
        action,
        &Some(ActionTaken::Close {
            resolution: Resolution::Done,
            cleanup: Cleanup::Keep,
        })
    );
    assert_eq!(text, &None);
    assert_eq!(by, &By::Person);
    assert_eq!(via, &Via::Cli);
    let log = fixture.log();
    assert_eq!(of_type(&log, "PhaseEnded").len(), 1, "{log:?}");
    let closed = of_type(&log, "PatchClosed");
    assert_eq!(closed.len(), 1, "{log:?}");
    assert_eq!(closed[0]["resolution"], "done");
    assert_eq!(closed[0]["cleanup"], "keep");
}

#[test]
fn answer_with_action_and_text_from_stdin() {
    let fixture = Fixture::new();

    let started = fixture.answer(
        &one_step("test", "true"),
        "x",
        "close dropped -- flaky, not worth it\n",
    );

    assert_closed(&fixture, &started);
    let answered = answers(&fixture.events());
    let [PatchEvent::Answered { action, text, .. }] = answered.as_slice() else {
        panic!("one answer: {answered:?}");
    };
    assert_eq!(
        action,
        &Some(ActionTaken::Close {
            resolution: Resolution::Dropped,
            cleanup: Cleanup::Keep,
        })
    );
    assert_eq!(text.as_deref(), Some("flaky, not worth it"));
    let log = fixture.log();
    assert_eq!(of_type(&log, "PatchClosed")[0]["resolution"], "dropped");
}

#[test]
fn failed_workdir_opens_next_ask_and_continue_retries() {
    let fixture = Fixture::new();
    // A file where the worktrees folder goes: the worktree can't be made.
    or_panic(fs::create_dir_all(&fixture.home), "home");
    let blocker = fixture.home.join("worktrees");
    or_panic(fs::write(&blocker, "in the way"), "blocker");

    let started = fixture.start(&one_step("test", "true"), "x", &[]);

    assert_waits_on_ask(&started);
    assert_eq!(started.open[0].why.as_deref(), Some("failed(workdir)"));
    or_panic(fs::remove_file(&blocker), "remove blocker");
    let result = fixture.reply("continue");
    assert!(result.is_ok(), "{result:?}");
    let asks = fixture.open_asks();
    assert_eq!(asks[0].why.as_deref(), Some("ended(fail)"), "{asks:?}");
    let log = fixture.log();
    let types: Vec<&str> = log
        .iter()
        .map(|event| event["type"].as_str().unwrap_or_default())
        .collect();
    let at = |event_type: &str| {
        types
            .iter()
            .position(|t| *t == event_type)
            .unwrap_or_else(|| panic!("no {event_type}: {types:?}"))
    };
    assert!(at("EffectFailed") < at("Answered"), "{types:?}");
    assert!(at("Answered") < at("WorkdirReady"), "{types:?}");
    assert!(at("WorkdirReady") < at("RunDone"), "{types:?}");
    assert_eq!(of_type(&log, "Answered")[0]["action"]["kind"], "continue");
    assert_eq!(of_type(&log, "RunDone")[0]["key"], "p1/test#1");
    assert!(workdir(&log).is_dir());
    let state = fold(&fixture.events());
    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn rerun_from_start_restores_the_workdir() {
    let fixture = Fixture::new();
    // Succeeds only if the first run's file is still there.
    let command = "test -f made && exit 0; touch made; exit 1";

    let started = fixture.answer(&one_step("test", command), "x", "rerun from-start\n");

    assert_started(&started);
    let log = fixture.log();
    let done = of_type(&log, "RunDone");
    let ends: Vec<(&Value, &Value)> = done.iter().map(|d| (&d["key"], &d["outcome"])).collect();
    assert_eq!(
        ends,
        [
            (&Value::from("p1/test#1"), &Value::from("fail")),
            (&Value::from("p1/test#2"), &Value::from("fail")),
        ],
        "the second run started without the file: {log:?}"
    );
    let patch = or_panic(
        of_type(&log, "PatchOpened")[0]["patch"]
            .as_str()
            .ok_or("none"),
        "patch id",
    )
    .to_owned();
    let replaced = git_out(
        &fixture.repo,
        &[
            "rev-parse",
            &format!("refs/patchbay/{patch}/p1/test#2/replaced"),
        ],
    );
    let files = git_out(&fixture.repo, &["ls-tree", "--name-only", &replaced]);
    assert!(files.lines().any(|f| f == "made"), "{files}");
}

#[test]
fn rejected_answer_asks_again() {
    let fixture = Fixture::new();

    let started = fixture.answer(
        &one_step("test", "true"),
        "x",
        "continue some text\nclose dleete\ngoto\n\nclose\n",
    );

    assert_closed(&fixture, &started);
    let printed = refusal_messages(&started);
    assert_eq!(started.refusals.len(), 4, "{started:?}");
    assert!(printed.contains("takes no text"), "{printed}");
    assert!(printed.contains("dleete"), "{printed}");
    assert!(printed.contains("goto needs a step"), "{printed}");
    let answered = answers(&fixture.events());
    assert_eq!(answered.len(), 1, "{answered:?}");
}

#[test]
fn review_ask_takes_approve_and_changes() {
    let cases = [
        ("approve\n", Outcome::Fail, ReviewAnswer::Approve, None),
        (
            "changes rename the flag\n",
            Outcome::Changes,
            ReviewAnswer::Changes { fresh: false },
            Some("rename the flag"),
        ),
        (
            "rename the flag\n",
            Outcome::Changes,
            ReviewAnswer::Changes { fresh: false },
            Some("rename the flag"),
        ),
    ];
    for (input, outcome, review_answer, comments) in cases {
        let fixture = Fixture::new();

        let started = fixture.answer(&reviewed_step("true"), "x", input);

        assert_started(&started);
        let events = fixture.events();
        let answered = answers(&events);
        let [PatchEvent::Answered { review, text, .. }] = answered.as_slice() else {
            panic!("{input}: one answer: {answered:?}");
        };
        assert_eq!(review, &Some(review_answer), "{input}");
        assert_eq!(text.as_deref(), comments, "{input}");
        let done: Vec<&PatchEvent> = events
            .iter()
            .filter(|event| matches!(event, PatchEvent::RunDone { .. }))
            .collect();
        let [PatchEvent::RunDone { outcome: ended, .. }] = done.as_slice() else {
            panic!("{input}: one RunDone: {events:?}");
        };
        assert_eq!(ended, &Some(outcome), "{input}");
    }
}

#[test]
fn followup_by_name_starts_a_new_phase() {
    let fixture = Fixture::new();
    let workflows = fixture.repo.join(".patchbay").join("workflows");
    or_panic(fs::create_dir_all(&workflows), "workflows dir");
    or_panic(
        fs::write(workflows.join("lint.toml"), one_step("lint", "true")),
        "lint.toml",
    );

    let started = fixture.answer(
        &one_step("test", "true"),
        "x",
        "followup nope\nfollowup lint\nclose\n",
    );

    assert_closed(&fixture, &started);
    let printed = refusal_messages(&started);
    assert!(printed.contains("nope"), "{printed}");
    assert_eq!(started.refusals.len(), 1, "{started:?}");
    let log = fixture.log();
    let answered = of_type(&log, "Answered");
    assert_eq!(answered.len(), 2, "{log:?}");
    assert_eq!(answered[0]["action"]["kind"], "follow-up");
    assert_eq!(answered[0]["action"]["driver"]["kind"], "workflow");
    assert_eq!(answered[0]["action"]["driver"]["workflow"], "lint");
    let types: Vec<&str> = log
        .iter()
        .map(|event| event["type"].as_str().unwrap_or_default())
        .collect();
    let first_end = types.iter().position(|t| *t == "PhaseEnded");
    let second_start = types
        .iter()
        .enumerate()
        .filter(|(_, t)| **t == "PhaseStarted")
        .map(|(i, _)| i)
        .nth(1);
    assert!(
        matches!((first_end, second_start), (Some(end), Some(start)) if end < start),
        "{types:?}"
    );
    let keys: Vec<&Value> = of_type(&log, "RunDone")
        .iter()
        .map(|done| &done["key"])
        .collect();
    assert_eq!(keys, ["p1/test#1", "p2/lint#1"], "{log:?}");
}

/// Runs git in `dir` and returns its trimmed stdout.
fn git_stdout(dir: &Path, args: &[&str]) -> String {
    let output = or_panic(
        Command::new("git").arg("-C").arg(dir).args(args).output(),
        "git did not run",
    );
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// The event types in the log, in order.
fn types(log: &[Value]) -> Vec<String> {
    log.iter()
        .map(|event| event["type"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// A step that leaves an untracked file and a commit on the branch.
const LEAVES_WORK: &str = "echo a > untracked.txt && echo b > committed.txt && git add committed.txt \\
    && git -c user.name=t -c user.email=t@t.invalid commit -q -m work";

#[test]
fn close_with_delete_removes_worktree_branch_and_restore_points() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", "true"), "x", "close delete\n");

    assert_closed(&fixture, &started);
    let log = fixture.log();
    assert_eq!(of_type(&log, "PatchClosed")[0]["cleanup"], "delete");
    let types = types(&log);
    assert_eq!(
        types[types.len() - 2..],
        ["PatchClosed", "WorkdirRemoved"],
        "{types:?}"
    );
    assert!(!workdir(&log).exists());
    assert_eq!(git_stdout(&fixture.repo, &["branch", "--list", "pb/*"]), "");
    assert_eq!(
        git_stdout(&fixture.repo, &["for-each-ref", "refs/patchbay/"]),
        ""
    );
    let list = git_stdout(&fixture.repo, &["worktree", "list", "--porcelain"]);
    assert_eq!(list.matches("worktree ").count(), 1, "{list}");
}

#[test]
fn close_with_delete_without_a_workdir_removes_nothing() {
    let fixture = Fixture::new();
    // A file where the worktrees folder goes: the worktree can't be made.
    or_panic(fs::create_dir_all(&fixture.home), "home");
    or_panic(
        fs::write(fixture.home.join("worktrees"), "in the way"),
        "blocker",
    );

    let started = fixture.answer(&one_step("test", "true"), "x", "close dropped delete\n");

    assert_closed(&fixture, &started);
    let log = fixture.log();
    let types = types(&log);
    assert_eq!(
        types[types.len() - 2..],
        ["PatchClosed", "WorkdirRemoved"],
        "{types:?}"
    );
    assert_eq!(git_stdout(&fixture.repo, &["branch", "--list"]), "* main");
    let list = git_stdout(&fixture.repo, &["worktree", "list", "--porcelain"]);
    assert_eq!(list.matches("worktree ").count(), 1, "{list}");
}

#[test]
fn cleanup_keeps_a_branch_checked_out_elsewhere() {
    let fixture = Fixture::new();
    let other = fixture.root.join("other");
    let step = format!("git worktree add -q --force {} pb/x", other.display());

    let started = fixture.answer(&one_step("test", &step), "x", "close delete\n");

    assert_closed(&fixture, &started);
    let log = fixture.log();
    assert!(!workdir(&log).exists());
    assert!(other.is_dir());
    assert_eq!(
        git_stdout(&fixture.repo, &["branch", "--list", "pb/x"]),
        "+ pb/x"
    );
    let warnings = fixture.daemon_log();
    assert!(warnings.contains("pb/x"), "{warnings}");
    assert!(!of_type(&log, "WorkdirRemoved").is_empty(), "{log:?}");
}

#[test]
fn close_with_delete_keeps_the_handoffs() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", "echo hi"), "x", "close delete\n");

    assert_closed(&fixture, &started);
    let log = fixture.log();
    let written = of_type(&log, "HandoffWritten")[0];
    let original = PathBuf::from(or_panic(written["path"].as_str().ok_or("path"), "path"));
    assert!(!original.exists());
    let patch = or_panic(
        log[0]["patch"].as_str().ok_or("patch id"),
        "PatchOpened patch",
    );
    let kept = fixture
        .home
        .join("patches")
        .join(patch)
        .join("handoffs")
        .join(or_panic(
            original.file_name().ok_or("file name"),
            "handoff name",
        ));
    let text = or_panic(fs::read(&kept), "the kept handoff");
    let sha: String = Sha256::digest(&text)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(written["sha"], sha.as_str());
}

#[test]
fn delete_with_unfinished_work_asks_to_confirm() {
    let fixture = Fixture::new();

    // The step records its tip: the branch is gone once the delete is confirmed.
    let tip_file = fixture.root.join("tip");
    let step = format!(
        "{LEAVES_WORK} && git rev-parse --short=7 HEAD > {}",
        tip_file.display()
    );
    let started = fixture.answer(&one_step("test", &step), "x", "close delete\ny\n");

    assert_closed(&fixture, &started);
    let tip = or_panic(std::fs::read_to_string(&tip_file), "tip file");
    let tip = tip.trim();
    assert_eq!(tip.len(), 7, "{tip}");
    let [refusal] = started.refusals.as_slice() else {
        panic!("one refusal: {started:?}");
    };
    assert_eq!(refusal.code, code::UNFINISHED_WORK, "{refusal:?}");
    let Some(ErrorData::UnfinishedWork {
        changed,
        commits,
        tip: lost_tip,
        ..
    }) = &refusal.data
    else {
        panic!("what would be lost: {refusal:?}");
    };
    assert!(changed.iter().any(|f| f == "untracked.txt"), "{changed:?}");
    assert_eq!(*commits, 1, "{refusal:?}");
    assert!(
        lost_tip.as_deref().is_some_and(|t| t.starts_with(tip)),
        "{refusal:?}"
    );
    let log = fixture.log();
    assert_eq!(of_type(&log, "WorkdirRemoved").len(), 1, "{log:?}");
}

#[test]
fn declined_delete_leaves_the_ask_open() {
    let fixture = Fixture::new();

    let started = fixture.answer(
        &one_step("test", LEAVES_WORK),
        "x",
        "close delete\nn\nclose keep\n",
    );

    assert_closed(&fixture, &started);
    let log = fixture.log();
    assert_eq!(of_type(&log, "PatchClosed")[0]["cleanup"], "keep");
    assert!(of_type(&log, "WorkdirRemoved").is_empty(), "{log:?}");
    assert!(workdir(&log).join("untracked.txt").is_file());
}

#[test]
fn declining_the_delete_says_the_ask_is_still_open() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", LEAVES_WORK), "x", "close delete\nn\n");

    let codes: Vec<i64> = started.refusals.iter().map(|r| r.code).collect();
    assert_eq!(codes, [code::UNFINISHED_WORK], "{started:?}");
    assert_eq!(started.open.len(), 1, "{started:?}");
    let events = fixture.events();
    assert_ne!(fold(&events).status(), Some(PatchStatus::Closed));
    assert!(answers(&events).is_empty(), "{events:?}");
}

#[test]
fn delete_of_a_clean_workdir_doesnt_ask() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", "true"), "x", "close delete\n");

    assert_closed(&fixture, &started);
    assert!(started.refusals.is_empty(), "{started:?}");
}

// qa (#186): attacks on answering asks on stdin.

/// The `RunDone` keys in the log, in order.
fn done_keys(log: &[Value]) -> Vec<String> {
    of_type(log, "RunDone")
        .iter()
        .map(|done| done["key"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Two shell steps, `test` then `other`, joined by a success edge.
const TWO_STEPS: &str = r#"name = "Check"
start = "test"

[[step]]
id = "test"
kind = "shell"
command = "true"

[[step]]
id = "other"
kind = "shell"
command = "exit 1"

[[edge]]
from = "test"
to = "other"
on = "success"
"#;

#[test]
fn continue_on_an_ended_run_runs_its_step_again() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", "true"), "x", "continue\nclose\n");

    assert_closed(&fixture, &started);
    assert_eq!(done_keys(&fixture.log()), ["p1/test#1", "p1/test#2"]);
}

#[test]
fn rerun_without_from_start_runs_its_step_again() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", "true"), "x", "rerun\nclose\n");

    assert_closed(&fixture, &started);
    let log = fixture.log();
    assert_eq!(done_keys(&log), ["p1/test#1", "p1/test#2"]);
    assert!(
        of_type(&log, "RestorePointSaved")
            .iter()
            .all(|p| p["at"] != "replaced")
    );
}

#[test]
fn goto_runs_the_named_step() {
    let fixture = Fixture::new();

    // The phase ends at `other`; go back to `test`, which runs `other` again.
    let started = fixture.answer(TWO_STEPS, "x", "goto test\nclose\n");

    assert_closed(&fixture, &started);
    assert_eq!(
        done_keys(&fixture.log()),
        ["p1/test#1", "p1/other#1", "p1/test#2", "p1/other#2"]
    );
}

#[test]
fn goto_an_unknown_step_says_why_and_asks_again() {
    let fixture = Fixture::new();

    let started = fixture.answer(TWO_STEPS, "x", "goto nope\nclose\n");

    assert_closed(&fixture, &started);
    assert_line_refused(&started, "nope");
    assert_eq!(answers(&fixture.events()).len(), 1);
}

#[test]
fn continue_on_a_cap_ask_gives_the_step_one_more_run() {
    let fixture = Fixture::new();
    let workflow = r#"name = "Check"
start = "test"

[[step]]
id = "test"
kind = "shell"
command = "exit 1"
max_runs = 2

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "test"
to = "test"
on = "fail"

[[edge]]
from = "test"
to = "done"
"#;

    let started = fixture.answer(workflow, "x", "continue\nclose\n");

    assert_closed(&fixture, &started);
    assert_eq!(
        done_keys(&fixture.log()),
        ["p1/test#1", "p1/test#2", "p1/test#3"]
    );
}

#[test]
fn rerun_from_start_on_a_cap_ask_restores_and_runs() {
    let fixture = Fixture::new();
    let workflow = r#"name = "Check"
start = "test"

[[step]]
id = "test"
kind = "shell"
command = "test -f made && exit 0; touch made; exit 1"
max_runs = 1

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "test"
to = "test"
on = "fail"

[[edge]]
from = "test"
to = "done"
"#;

    let started = fixture.answer(workflow, "x", "rerun from-start\nclose\n");

    assert_closed(&fixture, &started);
    let log = fixture.log();
    let outcomes: Vec<&Value> = of_type(&log, "RunDone")
        .iter()
        .map(|d| &d["outcome"])
        .collect();
    assert_eq!(outcomes, ["fail", "fail"], "{log:?}");
}

#[test]
fn rerun_from_start_twice_restores_each_time() {
    let fixture = Fixture::new();
    let command = "test -f made && exit 0; touch made; exit 1";

    let started = fixture.answer(
        &one_step("test", command),
        "x",
        "rerun from-start\nrerun from-start\nclose\n",
    );

    assert_closed(&fixture, &started);
    let log = fixture.log();
    let outcomes: Vec<&Value> = of_type(&log, "RunDone")
        .iter()
        .map(|d| &d["outcome"])
        .collect();
    assert_eq!(outcomes, ["fail", "fail", "fail"], "{log:?}");
}

#[test]
fn rerun_from_start_puts_back_a_changed_tracked_file() {
    let fixture = Fixture::new();
    or_panic(fs::write(fixture.repo.join("f"), "one\n"), "f");
    git(&fixture.repo, &["add", "f"]);
    git(&fixture.repo, &["commit", "-q", "-m", "f"]);
    // Passes only if the first run's edit is still there.
    let command = "grep -q two f && exit 0; echo two > f; exit 1";

    let started = fixture.answer(&one_step("test", command), "x", "rerun from-start\nclose\n");

    assert_closed(&fixture, &started);
    let log = fixture.log();
    let outcomes: Vec<&Value> = of_type(&log, "RunDone")
        .iter()
        .map(|d| &d["outcome"])
        .collect();
    assert_eq!(outcomes, ["fail", "fail"], "{log:?}");
    assert_eq!(
        or_panic(fs::read_to_string(workdir(&log).join("f")), "f"),
        "two\n"
    );
}

#[test]
fn rerun_from_start_on_a_failed_workdir_ask_doesnt_crash() {
    let fixture = Fixture::new();
    or_panic(fs::create_dir_all(&fixture.home), "home");
    // The worktree can never be made: every retry fails again.
    or_panic(
        fs::write(fixture.home.join("worktrees"), "in the way"),
        "blocker",
    );

    let started = fixture.answer(&one_step("test", "true"), "x", "rerun from-start\nclose\n");

    assert_closed(&fixture, &started);
}

#[test]
fn goto_on_a_failed_workdir_ask_starts_that_step_once_ready() {
    let fixture = Fixture::new();
    or_panic(fs::create_dir_all(&fixture.home), "home");
    let blocker = fixture.home.join("worktrees");
    or_panic(fs::write(&blocker, "in the way"), "blocker");

    let started = fixture.start(TWO_STEPS, "x", &[]);

    assert_waits_on_ask(&started);
    assert_eq!(started.open[0].why.as_deref(), Some("failed(workdir)"));
    or_panic(fs::remove_file(&blocker), "remove blocker");
    let result = fixture.reply("goto other");
    assert!(result.is_ok(), "{result:?}");
    let asks = fixture.open_asks();
    assert_eq!(asks[0].why.as_deref(), Some("ended(fail)"), "{asks:?}");
    let result = fixture.reply("close");
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(done_keys(&fixture.log()), ["p1/other#1"]);
    assert_eq!(fold(&fixture.events()).status(), Some(PatchStatus::Closed));
}

#[test]
fn approve_after_review_then_close_closes() {
    let fixture = Fixture::new();

    let started = fixture.answer(&reviewed_step("true"), "x", "approve\nclose\n");

    assert_closed(&fixture, &started);
    let log = fixture.log();
    let kinds: Vec<&Value> = of_type(&log, "AskOpened")
        .iter()
        .map(|a| &a["kind"])
        .collect();
    assert_eq!(kinds, ["review", "next"], "{log:?}");
}

#[test]
fn approve_with_text_never_strands_the_patch() {
    let fixture = Fixture::new();

    let started = fixture.answer(
        &reviewed_step("true"),
        "x",
        "approve looks good\napprove\nclose\n",
    );

    assert_closed(&fixture, &started);
}

#[test]
fn changes_fresh_on_a_shell_review_is_recorded_and_carries_on() {
    let fixture = Fixture::new();

    // A shell step ends with `changes` either way (D46); the answer says fresh.
    let started = fixture.answer(
        &reviewed_step("true"),
        "x",
        "changes fresh do it again\nclose\n",
    );

    assert_closed(&fixture, &started);
    let answered = answers(&fixture.events());
    let [PatchEvent::Answered { review, text, .. }, _] = answered.as_slice() else {
        panic!("two answers: {answered:?}");
    };
    assert_eq!(review, &Some(ReviewAnswer::Changes { fresh: true }));
    assert_eq!(text.as_deref(), Some("do it again"));
}

#[test]
fn followup_by_path_relative_to_the_cwd() {
    let fixture = Fixture::new();
    or_panic(
        fs::write(fixture.root.join("lint.toml"), one_step("lint", "true")),
        "lint.toml",
    );

    let started = fixture.answer(
        &one_step("test", "true"),
        "x",
        "followup ../lint.toml\nclose\n",
    );

    assert_closed(&fixture, &started);
    assert_eq!(done_keys(&fixture.log()), ["p1/test#1", "p2/lint#1"]);
}

#[test]
fn followup_by_absolute_path() {
    let fixture = Fixture::new();
    let lint = fixture.root.join("elsewhere").join("lint.toml");
    or_panic(
        fs::create_dir_all(lint.parent().unwrap_or(&fixture.root)),
        "dir",
    );
    or_panic(fs::write(&lint, one_step("lint", "true")), "lint.toml");

    let started = fixture.answer(
        &one_step("test", "true"),
        "x",
        &format!("followup {}\nclose\n", lint.display()),
    );

    assert_closed(&fixture, &started);
    assert_eq!(done_keys(&fixture.log()), ["p1/test#1", "p2/lint#1"]);
}

#[test]
fn followup_to_a_missing_path_says_why_and_asks_again() {
    let fixture = Fixture::new();

    let started = fixture.answer(
        &one_step("test", "true"),
        "x",
        "followup ./nope.toml\nclose\n",
    );

    assert_closed(&fixture, &started);
    assert_line_refused(&started, "nope.toml");
    assert_eq!(answers(&fixture.events()).len(), 1);
}

#[test]
fn followup_to_an_invalid_workflow_says_why_and_asks_again() {
    let fixture = Fixture::new();
    let workflows = fixture.repo.join(".patchbay").join("workflows");
    or_panic(fs::create_dir_all(&workflows), "workflows dir");
    or_panic(
        fs::write(workflows.join("bad.toml"), "name = \"Bad\"\n"),
        "bad.toml",
    );

    let started = fixture.answer(&one_step("test", "true"), "x", "followup bad\nclose\n");

    assert_closed(&fixture, &started);
    assert_line_refused(&started, "bad");
    assert_eq!(answers(&fixture.events()).len(), 1);
}

#[test]
fn followup_with_a_skill_step_says_why_and_asks_again() {
    let fixture = Fixture::new();
    let workflows = fixture.repo.join(".patchbay").join("workflows");
    or_panic(fs::create_dir_all(&workflows), "workflows dir");
    let agent = r#"name = "Impl"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
mode = "headless"
skill = "project:fix"
"#;
    or_panic(fs::write(workflows.join("impl.toml"), agent), "impl.toml");

    let started = fixture.answer(&one_step("test", "true"), "x", "followup impl\nclose\n");

    assert_closed(&fixture, &started);
    assert_line_refused(&started, "impl");
    assert_eq!(answers(&fixture.events()).len(), 1);
    assert_eq!(done_keys(&fixture.log()), ["p1/test#1"]);
}

#[test]
fn followup_with_input_to_a_shell_start_says_why_and_asks_again() {
    let fixture = Fixture::new();
    let workflows = fixture.repo.join(".patchbay").join("workflows");
    or_panic(fs::create_dir_all(&workflows), "workflows dir");
    or_panic(
        fs::write(workflows.join("lint.toml"), one_step("lint", "true")),
        "lint.toml",
    );

    let started = fixture.answer(
        &one_step("test", "true"),
        "x",
        "followup lint check the docs\nclose\n",
    );

    assert_closed(&fixture, &started);
    assert_line_refused(&started, "takes no text");
    assert_eq!(answers(&fixture.events()).len(), 1);
}

#[test]
fn followup_lists_names_when_there_is_no_workflows_folder() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", "true"), "x", "followup lint\nclose\n");

    assert_closed(&fixture, &started);
    assert_line_refused(&started, "it has: none");
}

#[test]
fn followup_then_close_in_the_second_phase_ends_both_phases() {
    let fixture = Fixture::new();
    let workflows = fixture.repo.join(".patchbay").join("workflows");
    or_panic(fs::create_dir_all(&workflows), "workflows dir");
    or_panic(
        fs::write(workflows.join("lint.toml"), one_step("lint", "true")),
        "lint.toml",
    );

    let started = fixture.answer(
        &one_step("test", "true"),
        "x",
        "followup lint\ncontinue\nrerun from-start\nclose\n",
    );

    assert_closed(&fixture, &started);
    let log = fixture.log();
    assert_eq!(of_type(&log, "PhaseEnded").len(), 2, "{log:?}");
    assert_eq!(
        done_keys(&log),
        ["p1/test#1", "p2/lint#1", "p2/lint#2", "p2/lint#3"]
    );
}

#[test]
fn log_after_answers_replays_to_the_live_state() {
    let fixture = Fixture::new();
    let command = "touch made";

    let started = fixture.answer(
        &one_step("test", command),
        "x",
        "continue some text\nrerun from-start\nrerun\nclose dropped -- done here\n",
    );

    assert_closed(&fixture, &started);
    let log = fixture.log();
    let events = fixture.events();
    for (json, event) in log.iter().zip(&events) {
        assert_eq!(&event.to_json(), json);
    }
    let state = fold(&events);
    assert_eq!(state, fold(&events));
    assert!(
        Patch::wants(&state).is_empty(),
        "{:?}",
        Patch::wants(&state)
    );
    assert_eq!(answers(&events).len(), 3);
}

#[test]
fn a_refused_followup_prints_no_warnings_for_its_workflow() {
    let fixture = Fixture::new();
    let workflows = fixture.repo.join(".patchbay").join("workflows");
    or_panic(fs::create_dir_all(&workflows), "workflows dir");
    // Ships with no reviewed step: a warning.
    or_panic(
        fs::write(
            workflows.join("ship.toml"),
            one_step("ship", "true # git push"),
        ),
        "ship.toml",
    );

    let started = fixture.answer(
        &one_step("test", "true"),
        "x",
        "followup ship with some input\nfollowup ship\nclose\n",
    );

    assert_closed(&fixture, &started);
    let warnings = fixture.daemon_log();
    assert_eq!(
        warnings.matches("no reviewed step").count(),
        1,
        "{warnings}"
    );
}

#[test]
fn a_failed_restore_opens_an_ask() {
    let fixture = Fixture::new();
    // The first run leaves a file in a folder it makes read-only, so the
    // restore can't remove it.
    let command = "test -d out && exit 0; mkdir out; touch out/made; chmod 555 out; exit 1";

    let started = fixture.answer(&one_step("test", command), "x", "rerun from-start\n");

    let log = fixture.log();
    let out = workdir(&log).join("out");
    set_mode(&out, 0o755);
    // Nobody answers the new ask: the input ended, and the ask stays open.
    assert_started(&started);
    assert_eq!(started.open.len(), 1, "{started:?}");
    assert_eq!(started.open[0].why.as_deref(), Some("failed(restore)"));
    let failed = of_type(&log, "EffectFailed");
    assert_eq!(failed.len(), 1, "{log:?}");
    assert_eq!(failed[0]["want"], "restore", "{log:?}");
    let error = failed[0]["error"].as_str().unwrap_or_default();
    assert!(error.contains("out/made"), "names what was left: {error}");
    assert!(
        error.contains("/p1/test#2/replaced"),
        "says where the workdir's state is: {error}"
    );
    assert_eq!(of_type(&log, "AskOpened").len(), 2, "{log:?}");
    assert_eq!(
        of_type(&log, "TerminalStarted").len(),
        1,
        "the rerun never started on the wrong tree: {log:?}"
    );
    // Open, waiting on the ask; the restore and run are held back.
    let state = fold(&fixture.events());
    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
    let asks = Patch::wants(&state)
        .into_iter()
        .filter(|want| matches!(want, PatchWant::Ask { .. }))
        .count();
    // The Conductor is wanted beside it, for the patch's whole life (D53).
    let others = Patch::wants(&state)
        .into_iter()
        .filter(|want| !matches!(want, PatchWant::Conductor { .. }))
        .count();
    assert_eq!(others, asks, "only the ask is wanted");
}

#[test]
fn a_failed_restore_ask_says_once_what_happened_and_where_the_state_is_kept() {
    let fixture = Fixture::new();
    let command = "test -d out && exit 0; mkdir out; touch out/made; chmod 555 out; exit 1";

    fixture.answer(&one_step("test", command), "x", "rerun from-start\n");

    let log = fixture.log();
    set_mode(&workdir(&log).join("out"), 0o755);
    let asks = of_type(&log, "AskOpened");
    let text = asks[1]["text"].as_str().unwrap_or_default();
    assert_eq!(text.matches("didn't start").count(), 1, "{text}");
    assert_eq!(text.matches("couldn't restore").count(), 0, "{text}");
    assert!(
        text.contains("held before p1/test#2's first restore is kept in")
            && text.contains("/p1/test#2/replaced"),
        "says where the state before the first attempt is: {text}"
    );
}

#[test]
fn follow_up_refuses_a_missing_skill() {
    let fixture = Fixture::new();
    let workflows = fixture.repo.join(".patchbay").join("workflows");
    or_panic(fs::create_dir_all(&workflows), "workflows dir");
    let agent = "name = \"Impl\"\nstart = \"impl\"\n\n[[step]]\nid = \"impl\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\nskill = \"project:fix\"\n";
    or_panic(fs::write(workflows.join("impl.toml"), agent), "impl.toml");

    let started = fixture.answer(&one_step("test", "true"), "x", "followup impl\nclose\n");

    assert_closed(&fixture, &started);
    assert_line_refused(&started, "impl");
    let printed = refusal_messages(&started);
    assert!(printed.contains(".claude/skills/fix"), "{printed}");
    assert_eq!(answers(&fixture.events()).len(), 1);
}

// build (#243): warnings go through `tracing`, and a person still reads them as before.

#[test]
fn a_warning_keeps_its_stderr_text() {
    let fixture = Fixture::with_shell(Path::new("/no/such/shell"));

    fixture.start(&one_step("test", "true"), "x", &[]);

    let errors = fixture.daemon_log();
    let warning = errors
        .lines()
        .find(|line| line.contains("couldn't run the login shell: "))
        .unwrap_or_default();
    assert!(
        warning.contains("; steps get patchbayd's own environment"),
        "{errors}"
    );
}

// qa (#248): attacks on the socket harness.

#[test]
fn each_line_answers_the_ask_that_opened_after_the_last_one() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", "true"), "x", "continue\nclose\n");

    assert!(started.refusals.is_empty(), "{started:?}");
    assert!(started.open.is_empty(), "{started:?}");
    let log = fixture.log();
    assert_eq!(done_keys(&log), ["p1/test#1", "p1/test#2"]);
    let asks = of_type(&log, "AskOpened");
    let answered = of_type(&log, "Answered");
    assert_eq!(asks.len(), 2, "{log:?}");
    assert_eq!(answered.len(), 2, "{log:?}");
    assert_eq!(answered[0]["ask"], asks[0]["ask"], "{log:?}");
    assert_eq!(answered[1]["ask"], asks[1]["ask"], "{log:?}");
    assert_eq!(fold(&fixture.events()).status(), Some(PatchStatus::Closed));
}

#[test]
fn a_line_the_daemon_refuses_leaves_the_same_ask_open() {
    let fixture = Fixture::new();

    let started = fixture.answer(&one_step("test", "true"), "x", "goto nowhere\nclose\n");

    assert_eq!(started.refusals.len(), 1, "{started:?}");
    assert!(
        started.refusals[0].message.contains("nowhere"),
        "{started:?}"
    );
    let log = fixture.log();
    assert_eq!(of_type(&log, "AskOpened").len(), 1, "{log:?}");
    assert_eq!(of_type(&log, "Answered").len(), 1, "{log:?}");
    assert_eq!(fold(&fixture.events()).status(), Some(PatchStatus::Closed));
}

#[test]
#[should_panic(expected = "unsent lines")]
fn lines_after_a_refused_start_fail_the_test() {
    let fixture = Fixture::new();

    // A typo'd workflow: the test expected an ask that never opened.
    fixture.answer("name = \"Check\"\nstart = ", "x", "close\n");
}

#[test]
fn the_daemon_ends_when_a_test_panics() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::Mutex;
    use std::time::Duration;

    let connected: Mutex<Option<UnixStream>> = Mutex::new(None);
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let fixture = Fixture::new();
        assert_waits_on_ask(&fixture.start(&one_step("test", "true"), "x", &[]));
        let stream = or_panic(
            UnixStream::connect(fixture.home.join("patchbayd.sock")),
            "connect",
        );
        or_panic(
            stream.set_read_timeout(Some(Duration::from_secs(5))),
            "read timeout",
        );
        // One reply first, so the daemon has accepted this connection: Linux
        // resets one still waiting to be accepted, where a served one gets EOF.
        let request = Line::Request(Request {
            id: RequestId::Number(1),
            method: Method::AskList,
        });
        let request = or_panic(pb_proto::to_line(&request), "request line");
        or_panic(writeln!(&stream, "{request}"), "write request");
        let mut reply = String::new();
        or_panic(BufReader::new(&stream).read_line(&mut reply), "read reply");
        assert!(reply.ends_with('\n'), "no reply: {reply:?}");
        if let Ok(mut slot) = connected.lock() {
            *slot = Some(stream);
        }
        panic!("the test fails");
    }));

    assert!(panicked.is_err());
    let Some(mut stream) = connected.lock().ok().and_then(|mut slot| slot.take()) else {
        panic!("never connected");
    };
    let mut rest = Vec::new();
    // EOF, not a timeout: nobody serves the socket any more.
    or_panic(
        stream.read_to_end(&mut rest),
        "the daemon still holds the socket",
    );
}

#[test]
fn a_daemon_that_exits_at_once_fails_the_test_with_its_stderr() {
    let fixture = Fixture::new();
    // A file where `PATCHBAY_HOME` goes: `serve` can't make its socket.
    or_panic(std::fs::write(&fixture.home, ""), "home as a file");

    let begun = std::time::Instant::now();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fixture.start(&one_step("test", "true"), "x", &[]);
    }));

    let Err(payload) = panicked else {
        panic!("started with a file for PATCHBAY_HOME");
    };
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default();
    assert!(message.contains("serve exited"), "{message}");
    assert!(
        begun.elapsed() < std::time::Duration::from_secs(10),
        "{:?}",
        begun.elapsed()
    );
}

#[test]
fn a_running_step_ends_with_the_daemon_when_a_test_panics() {
    // Outside the fixture, which is gone once it drops.
    let out = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let pid_file = out.path().join("step.pid");
    let command = format!("echo $$ > {}; exec sleep 300", pid_file.display());

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let fixture = Fixture::new();
        // The step never ends, so the patch never settles and the test panics.
        fixture.start(&one_step("test", &command), "x", &[]);
    }));

    assert!(panicked.is_err(), "the patch settled");
    let pid = or_panic(fs::read_to_string(&pid_file), "step.pid");
    let alive = || {
        Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    if alive() {
        let _ = Command::new("kill").args(["-KILL", pid.trim()]).status();
        panic!("the step {} outlived its daemon", pid.trim());
    }
}

/// A branch `name` one commit ahead of `main`, the main checkout left on `main`.
fn hand_made_branch(repo: &Path, name: &str) -> String {
    git(repo, &["checkout", "-q", "-b", name]);
    or_panic(fs::write(repo.join("hand.txt"), "by hand\n"), "file");
    git(repo, &["add", "hand.txt"]);
    git(repo, &["commit", "-q", "-m", "by hand"]);
    git(repo, &["checkout", "-q", "main"]);
    git_stdout(repo, &["rev-parse", name])
}

const REUSE_TOPIC: &[&str] = &["--branch", "topic", "--reuse-branch"];

#[test]
fn a_start_reusing_a_branch_checks_it_out_in_a_fresh_worktree() {
    let fixture = Fixture::new();
    let tip = hand_made_branch(&fixture.repo, "topic");

    let started = fixture.start(&one_step("test", "true"), "x", REUSE_TOPIC);

    assert_waits_on_ask(&started);
    let log = fixture.log();
    let at = workdir(&log);
    assert!(at.starts_with(fixture.home.join("worktrees")), "{at:?}");
    assert_eq!(git_stdout(&at, &["branch", "--show-current"]), "topic");
    assert_eq!(git_stdout(&at, &["rev-parse", "HEAD"]), tip);
    assert_eq!(of_type(&log, "WorkdirReady")[0]["base"], tip.as_str());
    assert_eq!(git_stdout(&fixture.repo, &["branch", "--list", "pb/*"]), "");
}

#[test]
fn a_start_reusing_a_remote_only_branch_tracks_it() {
    let fixture = Fixture::new();
    let origin = fixture.repo.with_file_name("origin.git");
    let origin = or_panic(origin.to_str().ok_or("not utf-8"), "origin");
    git(&fixture.repo, &["init", "-q", "--bare", origin]);
    git(&fixture.repo, &["remote", "add", "origin", origin]);
    let tip = hand_made_branch(&fixture.repo, "topic");
    git(&fixture.repo, &["push", "-q", "origin", "topic"]);
    git(&fixture.repo, &["branch", "-q", "-D", "topic"]);

    let started = fixture.start(&one_step("test", "true"), "x", REUSE_TOPIC);

    assert_waits_on_ask(&started);
    let at = workdir(&fixture.log());
    assert_eq!(git_stdout(&at, &["branch", "--show-current"]), "topic");
    assert_eq!(git_stdout(&at, &["rev-parse", "HEAD"]), tip);
    let upstream = git_stdout(&at, &["rev-parse", "--abbrev-ref", "topic@{upstream}"]);
    assert_eq!(upstream, "origin/topic");
}

#[test]
fn a_start_reusing_a_branch_an_open_patch_holds_is_refused_naming_it() {
    let fixture = Fixture::new();
    hand_made_branch(&fixture.repo, "topic");
    let first = fixture.start(&one_step("test", "true"), "first one", REUSE_TOPIC);
    assert_waits_on_ask(&first);

    let second = fixture.start(&one_step("test", "true"), "second", REUSE_TOPIC);

    assert_refused(&second, "open patch `first-one`");
    assert_eq!(fixture.logs().len(), 1);
}

#[test]
fn a_start_reusing_a_branch_another_worktree_holds_is_refused_naming_its_path() {
    let fixture = Fixture::new();
    hand_made_branch(&fixture.repo, "topic");
    let elsewhere = fixture.repo.with_file_name("elsewhere");
    let elsewhere = or_panic(elsewhere.to_str().ok_or("not utf-8"), "path");
    git(
        &fixture.repo,
        &["worktree", "add", "-q", elsewhere, "topic"],
    );

    let started = fixture.start(&one_step("test", "true"), "x", REUSE_TOPIC);

    assert_refused(&started, elsewhere);
    assert!(nothing_written(&fixture));
}

#[test]
fn a_start_reusing_a_missing_branch_is_refused() {
    let fixture = Fixture::new();

    let started = fixture.start(&one_step("test", "true"), "x", REUSE_TOPIC);

    assert_refused(&started, "no local branch `topic`");
    // Nothing is fetched, so one pushed a minute ago is missing too.
    assert_refused(&started, "git fetch");
    assert!(nothing_written(&fixture));
}

#[test]
fn a_start_reusing_a_branch_in_another_spelling_is_refused() {
    let fixture = Fixture::new();
    hand_made_branch(&fixture.repo, "topic");

    let started = fixture.start(
        &one_step("test", "true"),
        "x",
        &["--branch", "Topic", "--reuse-branch"],
    );

    assert_refused(&started, "`Topic`");
    assert!(nothing_written(&fixture));
}

#[test]
fn a_start_reusing_a_branch_an_open_patch_switched_to_is_refused_naming_it() {
    let fixture = Fixture::new();
    hand_made_branch(&fixture.repo, "topic");
    let switches = one_step("test", "git checkout -q topic");
    assert_waits_on_ask(&fixture.start(&switches, "first one", &[]));

    let second = fixture.start(&one_step("test", "true"), "second", REUSE_TOPIC);

    assert_refused(&second, "`topic` is checked out by open patch `first-one`");
    assert_eq!(fixture.logs().len(), 1);
}

#[test]
fn a_start_reusing_a_branch_an_open_patch_switched_away_from_says_whose_it_is() {
    let fixture = Fixture::new();
    hand_made_branch(&fixture.repo, "topic");
    let switches = one_step("test", "git checkout -q -b other");
    assert_waits_on_ask(&fixture.start(&switches, "first one", REUSE_TOPIC));

    let second = fixture.start(&one_step("test", "true"), "second", REUSE_TOPIC);

    assert_refused(&second, "`topic` belongs to open patch `first-one`");
    assert_eq!(fixture.logs().len(), 1);
}

#[test]
fn a_start_reusing_a_branch_without_naming_one_is_refused() {
    let fixture = Fixture::new();

    let started = fixture.start(&one_step("test", "true"), "x", &["--reuse-branch"]);

    assert_refused(&started, "needs a branch");
    assert!(nothing_written(&fixture));
}

#[test]
fn a_named_existing_branch_without_reuse_still_gets_a_free_name() {
    let fixture = Fixture::new();
    let tip = hand_made_branch(&fixture.repo, "pb/topic");

    let started = fixture.start(&one_step("test", "true"), "x", &["--name", "topic"]);

    assert_waits_on_ask(&started);
    let at = workdir(&fixture.log());
    assert_eq!(git_stdout(&at, &["branch", "--show-current"]), "pb/topic-2");
    assert_eq!(git_stdout(&fixture.repo, &["rev-parse", "pb/topic"]), tip);
}

#[test]
fn close_with_delete_keeps_a_reused_branch() {
    let fixture = Fixture::new();
    let tip = hand_made_branch(&fixture.repo, "topic");

    let started = fixture.answer_with_args(
        &one_step("test", "true"),
        "x",
        "close delete\n",
        REUSE_TOPIC,
    );

    // Its commit is on no other ref, and nothing is lost by keeping the branch.
    assert!(started.refusals.is_empty(), "{started:?}");
    assert_closed(&fixture, &started);
    assert!(!workdir(&fixture.log()).exists());
    assert_eq!(git_stdout(&fixture.repo, &["rev-parse", "topic"]), tip);
}
