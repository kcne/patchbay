//! `patchbayd start <workflow> "<brief>"`, run as the built binary on a temp git
//! repo with its own `PATCHBAY_HOME` (#127).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use pb_core::{Decider, Patch, PatchEvent, PatchState, PatchStatus, PatchWant};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

/// A temp dir holding `repo/` (a git repo with one commit), `home/` (the
/// `PATCHBAY_HOME`) and the workflow file. Paths are canonical (macOS temp dirs
/// sit behind the `/var` → `/private/var` symlink).
struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = or_panic(TempDir::new(), "temp dir");
        let root = or_panic(tmp.path().canonicalize(), "canonical temp dir");
        let repo = root.join("repo");
        let home = root.join("home");
        or_panic(fs::create_dir(&repo), "repo dir");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        Self {
            _tmp: tmp,
            root,
            repo,
            home,
        }
    }

    /// Writes `check.toml` and runs `patchbayd start check.toml <brief> <args>` in the repo.
    fn start(&self, workflow: &str, brief: &str, args: &[&str]) -> Output {
        let file = self.root.join("check.toml");
        or_panic(fs::write(&file, workflow), "workflow file");
        let mut command = Command::new(env!("CARGO_BIN_EXE_patchbayd"));
        command
            .arg("start")
            .arg(&file)
            .arg(brief)
            .args(args)
            .current_dir(&self.repo)
            .env("PATCHBAY_HOME", &self.home);
        or_panic(command.output(), "patchbayd did not run")
    }

    /// The one patch's `log.jsonl`, one JSON value per line.
    fn log(&self) -> Vec<Value> {
        let patches = self.home.join("patches");
        let dirs: Vec<PathBuf> = or_panic(fs::read_dir(&patches), "patches dir")
            .map(|entry| or_panic(entry, "patch dir").path())
            .collect();
        assert_eq!(dirs.len(), 1, "one patch: {dirs:?}");
        let text = or_panic(fs::read_to_string(dirs[0].join("log.jsonl")), "log.jsonl");
        assert!(text.ends_with('\n'), "every line is whole: {text}");
        text.lines()
            .map(|line| or_panic(serde_json::from_str(line), "a JSON line"))
            .collect()
    }

    fn events(&self) -> Vec<PatchEvent> {
        self.log()
            .into_iter()
            .map(|json| or_panic(PatchEvent::from_json(json), "a patch event"))
            .collect()
    }
}

fn or_panic<T, E: std::fmt::Display>(result: Result<T, E>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error}"),
    }
}

/// Runs git in `dir` with a local identity, never the user's global one.
fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Patchbay Test",
            "-c",
            "user.email=test@patchbay.invalid",
        ])
        .args(args)
        .output();
    let output = or_panic(output, "git did not run");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Exit 0, or a panic showing what the daemon printed.
fn assert_waits_on_ask(output: &Output) {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        stdout(output),
        stderr(output)
    );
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

/// One shell step `id` running `command`, with no edges.
fn one_step(id: &str, command: &str) -> String {
    format!(
        r#"name = "Check"
start = "{id}"

[[step]]
id = "{id}"
kind = "shell"
command = '''{command}'''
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

    let output = fixture.start(workflow, "add rate limiting", &[]);

    assert!(
        stderr(&output).contains("MissingStart"),
        "{}",
        stderr(&output)
    );
    assert_eq!(output.status.code(), Some(2));
    let patches = fixture.home.join("patches");
    let written = fs::read_dir(&patches).map_or(0, |dir| dir.count());
    assert_eq!(written, 0, "nothing under {}", patches.display());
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
command = "true"

[[edge]]
from = "test"
to = "fix"
on = "fail"
"#;

    let output = fixture.start(workflow, "add rate limiting", &[]);

    assert_waits_on_ask(&output);
    let log = fixture.log();
    let taken = of_type(&log, "EdgeTaken");
    assert_eq!(taken.len(), 1, "{log:?}");
    assert_eq!(taken[0]["from"], "s1/test#1");
    assert_eq!(taken[0]["outcome"], "fail");
    let fixed = of_type(&log, "RunDone")
        .into_iter()
        .filter(|done| done["key"] == "s1/fix#1")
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

    let output = fixture.start(workflow, "add rate limiting", &[]);

    assert_waits_on_ask(&output);
    let log = fixture.log();
    let done: Vec<&Value> = of_type(&log, "RunDone");
    let keys: Vec<&Value> = done.iter().map(|event| &event["key"]).collect();
    assert_eq!(keys, ["s1/test#1", "s1/test#2"], "{log:?}");
    let last = &log[log.len() - 1];
    assert_eq!(last["type"], "AskOpened", "{log:?}");
    assert_eq!(last["kind"], "next");
    assert_eq!(last["why"]["kind"], "cap");
}

#[test]
fn event_log_replays_to_same_state() {
    let fixture = Fixture::new();
    let output = fixture.start(&one_step("test", "true"), "add rate limiting", &[]);
    assert_waits_on_ask(&output);

    let log = fixture.log();
    let events = fixture.events();

    for (json, event) in log.iter().zip(&events) {
        assert_eq!(&event.to_json(), json);
    }
    let once = fold(&events);
    let twice = fold(&events);
    assert_eq!(once, twice);
    let wants = Patch::wants(&once);
    let [PatchWant::Ask { ask }] = wants.as_slice() else {
        panic!("one ask: {wants:?}");
    };
    assert!(
        stdout(&output).contains(&ask.to_string()),
        "{}",
        stdout(&output)
    );
}

#[test]
fn shell_workflow_stops_at_its_first_ask() {
    let fixture = Fixture::new();

    let output = fixture.start(&one_step("test", "true"), "add rate limiting", &[]);

    assert_waits_on_ask(&output);
    let printed = stdout(&output);
    assert!(printed.contains("next"), "{printed}");
    assert!(printed.contains("ended(success)"), "{printed}");
    let state = fold(&fixture.events());
    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn shell_handoff_has_command_exit_and_last_200_lines() {
    let fixture = Fixture::new();
    // Every 50th line in red, so the handoff must remove the colour codes.
    let command = r#"i=1; while [ $i -le 300 ]; do if [ $((i % 50)) -eq 0 ]; then printf '\033[31mline %d\033[0m\n' $i; else echo "line $i"; fi; i=$((i + 1)); done; exit 3"#;

    let output = fixture.start(&one_step("test", command), "add rate limiting", &[]);

    assert_waits_on_ask(&output);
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

    let output = fixture.start(&one_step("test", "kill -9 $$"), "add rate limiting", &[]);

    assert_waits_on_ask(&output);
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

    let output = fixture.start(
        &one_step("test", "true"),
        "add rate limiting",
        &["--name", "add-rate-limiting"],
    );

    assert_waits_on_ask(&output);
    let log = fixture.log();
    let opened = of_type(&log, "PatchOpened");
    assert_eq!(opened[0]["branch"], "pb/add-rate-limiting-2", "{log:?}");
    let ready = of_type(&log, "WorkdirReady");
    let path = or_panic(ready[0]["path"].as_str().ok_or("none"), "WorkdirReady path");
    assert!(path.ends_with("/add-rate-limiting-2"), "{path}");
    assert!(Path::new(path).is_dir(), "{path}");
}

#[test]
fn reviewed_shell_step_stops_at_its_review_ask() {
    let fixture = Fixture::new();
    let workflow = format!(
        "{}review = {{ by = \"human\" }}\n",
        one_step("test", "true")
    );

    let output = fixture.start(&workflow, "add rate limiting", &[]);

    assert_waits_on_ask(&output);
    let log = fixture.log();
    let last = &log[log.len() - 1];
    assert_eq!(last["type"], "RunExited", "{log:?}");
    let asks = of_type(&log, "AskOpened");
    assert_eq!(asks.len(), 1, "{log:?}");
    assert_eq!(asks[0]["kind"], "review");
    assert!(stdout(&output).contains("· review"), "{}", stdout(&output));
}

// qa (#127): attacks on the invariants beyond the acceptance tests.

/// Runs `patchbayd start` from `cwd` with `args` after the brief.
fn start_from(fixture: &Fixture, cwd: &Path, workflow: &str, brief: &str, args: &[&str]) -> Output {
    let file = fixture.root.join("check.toml");
    or_panic(fs::write(&file, workflow), "workflow file");
    let mut command = Command::new(env!("CARGO_BIN_EXE_patchbayd"));
    command
        .arg("start")
        .arg(&file)
        .arg(brief)
        .args(args)
        .current_dir(cwd)
        .env("PATCHBAY_HOME", &fixture.home);
    or_panic(command.output(), "patchbayd did not run")
}

/// Every patch's log, one per `patches/<id>/log.jsonl`.
fn logs(fixture: &Fixture) -> Vec<Vec<Value>> {
    let patches = fixture.home.join("patches");
    or_panic(fs::read_dir(&patches), "patches dir")
        .map(|entry| {
            let path = or_panic(entry, "patch dir").path().join("log.jsonl");
            or_panic(fs::read_to_string(path), "log.jsonl")
                .lines()
                .map(|line| or_panic(serde_json::from_str(line), "a JSON line"))
                .collect()
        })
        .collect()
}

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
fn each_event_prints_one_human_line() {
    let fixture = Fixture::new();

    let output = fixture.start(&one_step("test", "exit 1"), "add rate limiting", &[]);

    assert_waits_on_ask(&output);
    let printed = stdout(&output);
    let lines: Vec<&str> = printed.lines().collect();
    assert!(lines.contains(&"s1/test#1 · RunDone fail"), "{printed}");
    assert!(
        lines.contains(&"s1/test#1 · AskOpened next ended(fail)"),
        "{printed}"
    );
    assert!(
        lines.contains(&"patch · PatchOpened pb/add-rate-limiting"),
        "{printed}"
    );
}

#[test]
fn human_line_after_output_without_newline_starts_its_own_line() {
    let fixture = Fixture::new();

    let output = fixture.start(&one_step("test", "printf 'no newline'"), "x", &[]);

    assert_waits_on_ask(&output);
    let printed = stdout(&output);
    let lines: Vec<&str> = printed.lines().collect();
    assert!(lines.contains(&"s1/test#1 · HandoffWritten"), "{printed}");
}

#[test]
fn shell_step_runs_in_the_worktree_not_the_repo() {
    let fixture = Fixture::new();

    let output = fixture.start(&one_step("test", "touch made-here"), "x", &[]);

    assert_waits_on_ask(&output);
    let log = fixture.log();
    assert!(workdir(&log).join("made-here").is_file(), "{log:?}");
    assert!(!fixture.repo.join("made-here").exists());
}

#[test]
fn restore_points_bracket_each_run() {
    let fixture = Fixture::new();

    let output = fixture.start(&one_step("test", "echo hi > made-here"), "x", &[]);

    assert_waits_on_ask(&output);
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
            &format!("refs/patchbay/{patch}/s1/test#1/start"),
        ],
    );
    let end = git_out(
        &fixture.repo,
        &["rev-parse", &format!("refs/patchbay/{patch}/s1/test#1/end")],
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

    let output = fixture.start(&one_step("test", "true"), "x", &[]);

    assert_waits_on_ask(&output);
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
command = "echo second"

[[edge]]
from = "test"
to = "fix"
"#;

    let output = fixture.start(workflow, "x", &[]);

    assert_waits_on_ask(&output);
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

    let output = fixture.start(
        &one_step("test", "echo out; echo err >&2; printf 'last'"),
        "x",
        &[],
    );

    assert_waits_on_ask(&output);
    let (text, _) = handoff(&fixture.log());
    let mut lines = output_lines(&text);
    lines.sort();
    assert_eq!(lines, ["err", "last", "out"], "{text}");
}

#[test]
fn handoff_keeps_the_last_200_of_201_lines() {
    let fixture = Fixture::new();

    let output = fixture.start(
        &one_step(
            "test",
            "i=1; while [ $i -le 201 ]; do echo \"line $i\"; i=$((i + 1)); done",
        ),
        "x",
        &[],
    );

    assert_waits_on_ask(&output);
    let (text, _) = handoff(&fixture.log());
    let expected: Vec<String> = (2..=201).map(|i| format!("line {i}")).collect();
    assert_eq!(output_lines(&text), expected);
}

#[test]
fn handoff_of_a_silent_run_has_an_empty_output() {
    let fixture = Fixture::new();

    let output = fixture.start(&one_step("test", "true"), "x", &[]);

    assert_waits_on_ask(&output);
    let (text, _) = handoff(&fixture.log());
    assert!(text.contains("## Output"), "{text}");
    assert!(output_lines(&text).is_empty(), "{text}");
    assert!(text.lines().any(|line| line == "exit: 0"), "{text}");
    assert!(
        text.lines().any(|line| line == "outcome: success"),
        "{text}"
    );
}

#[test]
fn starting_the_same_brief_twice_suffixes_the_second() {
    let fixture = Fixture::new();
    let workflow = one_step("test", "true");

    let first = fixture.start(&workflow, "add rate limiting", &[]);
    let second = fixture.start(&workflow, "add rate limiting", &[]);

    assert_waits_on_ask(&first);
    assert_waits_on_ask(&second);
    let mut branches: Vec<String> = logs(&fixture)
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
    for log in logs(&fixture) {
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
    let branches: Vec<String> = logs(&fixture)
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

    let output = fixture.start(workflow, "x", &[]);

    assert_waits_on_ask(&output);
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunDone").len(), 3, "{log:?}");
    let last = &log[log.len() - 1];
    assert_eq!(last["why"]["kind"], "cap", "{log:?}");
    assert_eq!(last["run"], "s1/test#3");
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

    let output = fixture.start(workflow, "x", &[]);

    assert_waits_on_ask(&output);
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{log:?}");
    assert_eq!(log[log.len() - 1]["why"]["kind"], "cap", "{log:?}");
    assert!(stdout(&output).contains("· cap"), "{}", stdout(&output));
}

#[test]
fn unparseable_workflow_exits_2_and_writes_nothing() {
    let fixture = Fixture::new();

    let output = fixture.start("name = \"Check\"\nstart = ", "x", &[]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(nothing_written(&fixture));
}

#[test]
fn bad_name_exits_2_and_writes_nothing() {
    let fixture = Fixture::new();

    for name in ["Add Rate", "", "-x", "a/b"] {
        let arg = format!("--name={name}");
        let output = fixture.start(&one_step("test", "true"), "x", &[&arg]);

        assert_eq!(output.status.code(), Some(2), "{name}: {}", stderr(&output));
        assert!(stderr(&output).contains("--name"), "{}", stderr(&output));
        assert!(nothing_written(&fixture), "{name}");
    }
}

#[test]
fn brief_slug_names_the_branch() {
    let fixture = Fixture::new();

    let output = fixture.start(
        &one_step("test", "true"),
        "Add rate limiting to the API, please!",
        &[],
    );

    assert_waits_on_ask(&output);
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
    let elsewhere = fixture.root.join("elsewhere");
    or_panic(fs::create_dir(&elsewhere), "elsewhere");
    let repo = fixture.repo.to_string_lossy().into_owned();

    let output = start_from(
        &fixture,
        &elsewhere,
        &one_step("test", "true"),
        "x",
        &["--repo", &repo],
    );

    assert_waits_on_ask(&output);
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
    let output = fixture.start(&one_step("test", "cat; echo done"), "x", &[]);

    assert_waits_on_ask(&output);
    let (text, _) = handoff(&fixture.log());
    assert_eq!(output_lines(&text), ["done"]);
}

#[test]
fn repo_that_isnt_git_exits_2_and_writes_nothing() {
    let fixture = Fixture::new();
    let plain = fixture.root.join("plain");
    or_panic(fs::create_dir(&plain), "plain dir");
    let plain = plain.to_string_lossy().into_owned();

    let output = fixture.start(&one_step("test", "true"), "x", &["--repo", &plain]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("not a git repository"),
        "{}",
        stderr(&output)
    );
    assert!(nothing_written(&fixture));
}

#[test]
fn workflow_with_an_agent_step_exits_2_and_writes_nothing() {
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
prompt = "fix it"

[[edge]]
from = "test"
to = "impl"
on = "success"
"#;

    let output = fixture.start(workflow, "x", &[]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stderr(&output).contains("impl"), "{}", stderr(&output));
    assert!(nothing_written(&fixture));
    assert_eq!(git_out(&fixture.repo, &["branch", "--list", "pb/*"]), "");
}

#[test]
fn closed_stdout_doesnt_stop_the_patch() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let fixture = Fixture::new();
    let file = fixture.root.join("check.toml");
    or_panic(
        fs::write(&file, one_step("test", "sleep 1; seq 1 50")),
        "workflow file",
    );
    let mut child = or_panic(
        Command::new(env!("CARGO_BIN_EXE_patchbayd"))
            .arg("start")
            .arg(&file)
            .arg("x")
            .current_dir(&fixture.repo)
            .env("PATCHBAY_HOME", &fixture.home)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn(),
        "patchbayd did not run",
    );
    // `| head -1`: read one line, then close the pipe.
    let out = or_panic(child.stdout.take().ok_or("no stdout"), "stdout");
    let mut first = String::new();
    or_panic(BufReader::new(out).read_line(&mut first), "first line");
    let status = or_panic(child.wait(), "patchbayd exit");

    assert_eq!(status.code(), Some(0), "first line: {first}");
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{log:?}");
    assert_eq!(
        log.last().map(|event| &event["type"]),
        Some(&Value::from("AskOpened"))
    );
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

    let output = fixture.start(workflow, "x", &[]);

    assert_waits_on_ask(&output);
    let log = fixture.log();
    let done = of_type(&log, "RunDone");
    assert_eq!(done.len(), 2, "{log:?}");
    assert_eq!(done[1]["key"], "s1/test#1");
    assert_eq!(done[1]["outcome"], "fail");
    // The workdir isn't brought back to hold a handoff.
    assert!(!workdir(&log).exists());
    assert!(
        stderr(&output).contains("couldn't start"),
        "{}",
        stderr(&output)
    );
}
