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
fn assert_stopped(output: &Output) {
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

    assert_stopped(&output);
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

    assert_stopped(&output);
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
    assert_stopped(&output);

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

    assert_stopped(&output);
    let printed = stdout(&output);
    assert!(printed.contains("next"), "{printed}");
    assert!(printed.contains("ended(success)"), "{printed}");
    let state = fold(&fixture.events());
    assert_eq!(state.status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn shell_handoff_has_command_exit_and_last_200_lines() {
    let fixture = Fixture::new();
    // Every 50th line in red, so the handoff must strip the colour codes.
    let command = r#"i=1; while [ $i -le 300 ]; do if [ $((i % 50)) -eq 0 ]; then printf '\033[31mline %d\033[0m\n' $i; else echo "line $i"; fi; i=$((i + 1)); done; exit 3"#;

    let output = fixture.start(&one_step("test", command), "add rate limiting", &[]);

    assert_stopped(&output);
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

    assert_stopped(&output);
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

    assert_stopped(&output);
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

    assert_stopped(&output);
    let log = fixture.log();
    let last = &log[log.len() - 1];
    assert_eq!(last["type"], "RunExited", "{log:?}");
    let asks = of_type(&log, "AskOpened");
    assert_eq!(asks.len(), 1, "{log:?}");
    assert_eq!(asks[0]["kind"], "review");
    assert!(stdout(&output).contains("· review"), "{}", stdout(&output));
}
