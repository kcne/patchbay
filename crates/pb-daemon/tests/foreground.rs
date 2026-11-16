//! The foreground `patchbayd start`'s own stdin and stdout, on a temp git repo
//! with its own `PATCHBAY_HOME`. Moved here unchanged from `start.rs` (#261);
//! #250 deletes the foreground and this file with it.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use pb_core::{Decider, Patch, PatchEvent, PatchState, PatchStatus};
use serde_json::Value;
use tempfile::TempDir;

mod common;
use common::{git, or_panic};

/// The foreground `patchbayd start` on a temp dir holding `repo/` (a git repo
/// with one commit), `home/` (the `PATCHBAY_HOME`) and the workflow file.
/// Paths are canonical (macOS temp dirs
/// sit behind the `/var` → `/private/var` symlink).
struct ForegroundFixture {
    _tmp: TempDir,
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
}

impl ForegroundFixture {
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
        let mut command = patchbayd();
        command
            .arg("start")
            .arg(&file)
            .arg(brief)
            .args(args)
            .current_dir(&self.repo)
            .env("PATCHBAY_HOME", &self.home)
            // A test never shows a real notification.
            .env("PATCHBAY_NOTIFY", "0");
        or_panic(command.output(), "patchbayd did not run")
    }

    /// Like `start`, with `input` as stdin: one answer per line, then its end.
    fn answer(&self, workflow: &str, brief: &str, input: &str) -> Output {
        let file = self.root.join("check.toml");
        or_panic(fs::write(&file, workflow), "workflow file");
        let mut child = or_panic(
            patchbayd()
                .arg("start")
                .arg(&file)
                .arg(brief)
                .current_dir(&self.repo)
                .env("PATCHBAY_HOME", &self.home)
                // A test never shows a real notification.
                .env("PATCHBAY_NOTIFY", "0")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn(),
            "patchbayd did not run",
        );
        let mut stdin = or_panic(child.stdin.take().ok_or("no stdin"), "stdin");
        or_panic(stdin.write_all(input.as_bytes()), "write stdin");
        drop(stdin);
        or_panic(child.wait_with_output(), "patchbayd exit")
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

/// `patchbayd` with `/bin/sh` as the login shell, so steps don't run the
/// developer's own shell startup files.
fn patchbayd() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_patchbayd"));
    command.env("SHELL", "/bin/sh");
    command
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Exit 0, or a panic showing what the daemon printed.
fn foreground_waits_on_ask(output: &Output) {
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

/// The answers in the log, in order.
fn answers(events: &[PatchEvent]) -> Vec<PatchEvent> {
    events
        .iter()
        .filter(|event| matches!(event, PatchEvent::Answered { .. }))
        .cloned()
        .collect()
}

/// Exit 0 and a closed patch, or a panic showing what the daemon printed.
fn assert_closed(fixture: &ForegroundFixture, output: &Output) {
    foreground_waits_on_ask(output);
    let state = fold(&fixture.events());
    assert_eq!(
        state.status(),
        Some(PatchStatus::Closed),
        "stdout:\n{}",
        stdout(output)
    );
}

/// One shell step `test` running `command`, with no edges, reviewed by a person.
fn reviewed_step(command: &str) -> String {
    format!(
        "{}review = {{ by = \"human\" }}\n",
        one_step("test", command)
    )
}

fn workdir(log: &[Value]) -> PathBuf {
    let ready = of_type(log, "WorkdirReady");
    PathBuf::from(or_panic(
        ready[0]["path"].as_str().ok_or("none"),
        "WorkdirReady path",
    ))
}

/// The prompt that asks before a delete loses work.
const CONFIRM: &str = "delete anyway? [y/N]";

/// A step that leaves an untracked file and a commit on the branch.
const LEAVES_WORK: &str = "echo a > untracked.txt && echo b > committed.txt && git add committed.txt \\
    && git -c user.name=t -c user.email=t@t.invalid commit -q -m work";

#[test]
fn each_event_prints_one_human_line() {
    let fixture = ForegroundFixture::new();

    let output = fixture.start(&one_step("test", "exit 1"), "add rate limiting", &[]);

    foreground_waits_on_ask(&output);
    let printed = stdout(&output);
    let lines: Vec<&str> = printed.lines().collect();
    assert!(lines.contains(&"p1/test#1 · RunDone fail"), "{printed}");
    assert!(
        lines.contains(&"p1/test#1 · AskOpened next ended(fail)"),
        "{printed}"
    );
    assert!(
        lines.contains(&"patch · PatchOpened pb/add-rate-limiting"),
        "{printed}"
    );
}

#[test]
fn human_line_after_output_without_newline_starts_its_own_line() {
    let fixture = ForegroundFixture::new();

    let output = fixture.start(&one_step("test", "printf 'no newline'"), "x", &[]);

    foreground_waits_on_ask(&output);
    let printed = stdout(&output);
    let lines: Vec<&str> = printed.lines().collect();
    assert!(lines.contains(&"p1/test#1 · HandoffWritten"), "{printed}");
}

#[test]
fn closed_stdout_doesnt_stop_the_patch() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let fixture = ForegroundFixture::new();
    let file = fixture.root.join("check.toml");
    or_panic(
        fs::write(&file, one_step("test", "sleep 1; seq 1 50")),
        "workflow file",
    );
    let mut child = or_panic(
        patchbayd()
            .arg("start")
            .arg(&file)
            .arg("x")
            .current_dir(&fixture.repo)
            .env("PATCHBAY_HOME", &fixture.home)
            // A test never shows a real notification.
            .env("PATCHBAY_NOTIFY", "0")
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
fn stdin_closed_at_an_ask_exits_0() {
    let fixture = ForegroundFixture::new();

    let output = fixture.answer(&one_step("test", "true"), "x", "");

    foreground_waits_on_ask(&output);
    let events = fixture.events();
    assert!(answers(&events).is_empty(), "{events:?}");
    assert_eq!(fold(&events).status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn stdin_ending_at_the_confirmation_records_nothing() {
    let fixture = ForegroundFixture::new();

    let output = fixture.answer(&one_step("test", LEAVES_WORK), "x", "close delete\n");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).contains(CONFIRM), "{}", stdout(&output));
    let log = fixture.log();
    assert!(of_type(&log, "PatchClosed").is_empty(), "{log:?}");
    assert!(workdir(&log).join("untracked.txt").is_file());
}

#[test]
fn stdin_ending_at_a_review_ask_exits_0_with_the_ask_open() {
    let fixture = ForegroundFixture::new();

    let output = fixture.answer(&reviewed_step("true"), "x", "");

    foreground_waits_on_ask(&output);
    let events = fixture.events();
    assert!(answers(&events).is_empty());
    assert_eq!(fold(&events).status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn stdin_ending_after_a_rejected_line_exits_0_with_the_ask_open() {
    let fixture = ForegroundFixture::new();

    let output = fixture.answer(&one_step("test", "true"), "x", "close dleete\n");

    foreground_waits_on_ask(&output);
    let events = fixture.events();
    assert!(answers(&events).is_empty());
    assert_eq!(fold(&events).status(), Some(PatchStatus::NeedsYou));
}

#[test]
fn crlf_line_answers_like_lf() {
    let fixture = ForegroundFixture::new();

    let output = fixture.answer(&one_step("test", "true"), "x", "close dropped\r\n");

    assert_closed(&fixture, &output);
    assert_eq!(
        of_type(&fixture.log(), "PatchClosed")[0]["resolution"],
        "dropped"
    );
}

#[test]
fn non_utf8_line_is_refused_not_the_end() {
    let fixture = ForegroundFixture::new();
    let file = fixture.root.join("check.toml");
    or_panic(fs::write(&file, one_step("test", "true")), "workflow file");
    let mut child = or_panic(
        patchbayd()
            .arg("start")
            .arg(&file)
            .arg("x")
            .current_dir(&fixture.repo)
            .env("PATCHBAY_HOME", &fixture.home)
            // A test never shows a real notification.
            .env("PATCHBAY_NOTIFY", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn(),
        "patchbayd did not run",
    );
    let mut stdin = or_panic(child.stdin.take().ok_or("no stdin"), "stdin");
    or_panic(stdin.write_all(b"\xff\xfe\nclose\n"), "write stdin");
    drop(stdin);
    let output = or_panic(child.wait_with_output(), "patchbayd exit");

    assert_closed(&fixture, &output);
}

#[test]
fn last_line_without_a_newline_still_answers() {
    let fixture = ForegroundFixture::new();

    let output = fixture.answer(&one_step("test", "true"), "x", "close");

    assert_closed(&fixture, &output);
}

#[test]
fn lines_after_close_are_ignored() {
    let fixture = ForegroundFixture::new();

    let output = fixture.answer(&one_step("test", "true"), "x", "close\ncontinue\nclose\n");

    assert_closed(&fixture, &output);
    assert_eq!(answers(&fixture.events()).len(), 1);
    assert!(stdout(&output).contains("is closed"), "{}", stdout(&output));
}

#[test]
fn a_success_end_prints_finished_not_closed() {
    let fixture = ForegroundFixture::new();
    let workflow = r#"name = "Check"
start = "test"

[[step]]
id = "test"
kind = "shell"
command = "true"
"#;

    let output = fixture.answer(workflow, "x", "");

    foreground_waits_on_ask(&output);
    assert_eq!(
        fold(&fixture.events()).status(),
        Some(PatchStatus::Finished)
    );
    assert!(stdout(&output).contains("finished."), "{}", stdout(&output));
    assert!(
        !stdout(&output).contains("is closed"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn stdin_that_fails_to_read_exits_1_with_the_ask_open() {
    let fixture = ForegroundFixture::new();
    let file = fixture.root.join("check.toml");
    or_panic(fs::write(&file, one_step("test", "true")), "workflow file");
    // Reading a directory fails (EISDIR), unlike an input that has ended.
    let stdin = or_panic(fs::File::open(&fixture.root), "a directory as stdin");

    let output = or_panic(
        patchbayd()
            .arg("start")
            .arg(&file)
            .arg("x")
            .current_dir(&fixture.repo)
            .env("PATCHBAY_HOME", &fixture.home)
            // A test never shows a real notification.
            .env("PATCHBAY_NOTIFY", "0")
            .stdin(stdin)
            .output(),
        "patchbayd did not run",
    );

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("couldn't read an answer"),
        "{}",
        stderr(&output)
    );
    let log = fixture.log();
    assert_eq!(of_type(&log, "AskOpened").len(), 1, "{log:?}");
    assert!(of_type(&log, "Answered").is_empty(), "{log:?}");
}
