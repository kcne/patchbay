//! `patchbayd resume <patch-id>`, Ctrl-C and killed daemons, run as the built
//! binary on a temp git repo with its own `PATCHBAY_HOME` (#189).

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::TempDir;

/// A temp dir holding `repo/` (a git repo with one commit) and `home/` (the
/// `PATCHBAY_HOME`). Paths are canonical (macOS temp dirs sit behind a symlink).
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

    /// `patchbayd <args>` in the repo, with the fixture's home and a plain login shell.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_patchbayd"));
        command
            .args(args)
            .current_dir(&self.repo)
            .env("PATCHBAY_HOME", &self.home)
            // A test never shows a real notification.
            .env("PATCHBAY_NOTIFY", "0")
            .env("SHELL", "/bin/sh")
            // Short, so a step that ignores signals ends the test quickly.
            .env("PATCHBAY_TERM_AFTER_MS", "300")
            .env("PATCHBAY_KILL_AFTER_MS", "300");
        command
    }

    /// Writes `check.toml` and spawns `start` on it, stdin and stdout piped.
    fn spawn_start(&self, workflow: &str, shell: Option<&Path>) -> Running {
        let file = self.root.join("check.toml");
        or_panic(fs::write(&file, workflow), "workflow file");
        let mut command = self.command(&["start", file.to_str().unwrap_or_default(), "x"]);
        if let Some(shell) = shell {
            command.env("SHELL", shell);
        }
        Running::spawn(command)
    }

    /// Runs `start` to its end with `input` as stdin.
    fn start(&self, workflow: &str, input: &str) -> Output {
        let mut running = self.spawn_start(workflow, None);
        running.write(input);
        running.finish()
    }

    /// Runs `resume <patch>` to its end with `input` as stdin.
    fn resume(&self, patch: &str, input: &str) -> Output {
        let mut running = Running::spawn(self.command(&["resume", patch]));
        running.write(input);
        running.finish()
    }

    /// The one patch's id: its folder's name.
    fn patch_id(&self) -> String {
        let dirs = or_panic(fs::read_dir(self.home.join("patches")), "patches dir");
        let names: Vec<String> = dirs
            .map(|dir| or_panic(dir, "patch dir").file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 1, "one patch: {names:?}");
        names[0].clone()
    }

    /// The one patch's `log.jsonl`, one JSON value per line.
    fn log(&self) -> Vec<Value> {
        let path = self.home.join("patches").join(self.patch_id());
        let text = or_panic(fs::read_to_string(path.join("log.jsonl")), "log.jsonl");
        text.lines()
            .map(|line| or_panic(serde_json::from_str(line), "a JSON line"))
            .collect()
    }

    /// A workflow file's one shell step `test`.
    fn workflow(command: &str) -> String {
        format!(
            "name = \"Check\"\nstart = \"test\"\n\n[[step]]\nid = \"test\"\nkind = \"shell\"\ncommand = '''{command}\nexit 1'''\n"
        )
    }

    /// A step that prints `ready` and sleeps on its first run, and prints
    /// `again` on every later one.
    fn sleeps_once(&self) -> String {
        let marker = self.root.join("ran-once");
        let marker = marker.display();
        Self::workflow(&format!(
            "if [ -e {marker} ]; then echo again; else touch {marker}; echo ready; sleep 30; fi"
        ))
    }
}

/// A spawned `patchbayd` with its output lines arriving on a channel.
struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    seen: Vec<String>,
}

impl Running {
    fn spawn(mut command: Command) -> Self {
        let mut child = or_panic(
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn(),
            "patchbayd did not run",
        );
        let stdin = child.stdin.take();
        let out = or_panic(child.stdout.take().ok_or("no stdout"), "stdout");
        let (send, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    return;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
            seen: Vec::new(),
        }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn write(&mut self, input: &str) {
        if let Some(stdin) = self.stdin.as_mut() {
            or_panic(stdin.write_all(input.as_bytes()), "write stdin");
            or_panic(stdin.flush(), "flush stdin");
        }
    }

    /// Reads lines until one contains `text`; a hang fails the test.
    fn wait_for(&mut self, text: &str) {
        loop {
            match self.lines.recv_timeout(Duration::from_secs(30)) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if line.contains(text) {
                        return;
                    }
                }
                Err(error) => panic!("no `{text}` ({error}); saw:\n{}", self.seen.join("\n")),
            }
        }
    }

    /// Sends `signal` (`INT`, `KILL`…) to the daemon alone.
    fn signal(&self, signal: &str) {
        let status = Command::new("kill")
            .arg(format!("-{signal}"))
            .arg(self.pid().to_string())
            .status();
        assert!(or_panic(status, "kill did not run").success());
    }

    /// The exit code once the daemon ends; a hang fails the test.
    fn exit_code(&mut self) -> Option<i32> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = or_panic(self.child.try_wait(), "wait") {
                return status.code();
            }
            assert!(
                Instant::now() < deadline,
                "patchbayd didn't end; saw:\n{}",
                self.seen.join("\n")
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Ends stdin and collects the output: the lines already read, then the rest.
    fn finish(mut self) -> Output {
        drop(self.stdin.take());
        let mut output = or_panic(self.child.wait_with_output(), "patchbayd exit");
        while let Ok(line) = self.lines.recv_timeout(Duration::from_secs(5)) {
            self.seen.push(line);
        }
        output.stdout = self.seen.join("\n").into_bytes();
        output
    }
}

fn or_panic<T, E: std::fmt::Display>(result: Result<T, E>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error}"),
    }
}

/// Runs git in `dir` with a local identity.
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

fn of_type<'a>(log: &'a [Value], event_type: &str) -> Vec<&'a Value> {
    log.iter()
        .filter(|event| event["type"] == event_type)
        .collect()
}

fn types(log: &[Value]) -> Vec<String> {
    log.iter()
        .map(|event| event["type"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// An executable script at `path`.
fn script(path: &Path, text: &str) {
    or_panic(fs::write(path, text), "script");
    or_panic(
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)),
        "chmod",
    );
}

#[test]
fn ctrl_c_exits_and_resume_continues_same_run() {
    let fixture = Fixture::new();
    let mut running = fixture.spawn_start(&fixture.sleeps_once(), None);
    running.wait_for("ready");

    running.signal("INT");

    assert_eq!(running.exit_code(), Some(0), "{:?}", running.seen);
    let log = fixture.log();
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    assert!(of_type(&log, "RunExited").is_empty(), "{:?}", types(&log));
    let output = fixture.resume(&fixture.patch_id(), "continue\n");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    let started = of_type(&log, "TerminalStarted");
    assert_eq!(started.len(), 2, "{:?}", types(&log));
    assert_eq!(started[0]["key"], started[1]["key"]);
    let exited = of_type(&log, "RunExited");
    assert_eq!(exited.len(), 1, "{:?}", types(&log));
    let asks = of_type(&log, "AskOpened");
    assert_eq!(asks[0]["why"]["kind"], "exited", "{:?}", asks[0]);
    assert_eq!(of_type(&log, "RunDone")[0]["key"], started[0]["key"]);
    assert!(stdout(&output).contains("again"), "{}", stdout(&output));
}

#[test]
fn killed_daemon_recovers_by_folding_the_log() {
    let fixture = Fixture::new();
    let mut running = fixture.spawn_start(&fixture.sleeps_once(), None);
    running.wait_for("ready");
    running.signal("KILL");
    assert_eq!(running.exit_code(), None);

    let output = fixture.resume(&fixture.patch_id(), "");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    let exited = of_type(&log, "RunExited");
    assert_eq!(exited.len(), 1, "{:?}", types(&log));
    assert_eq!(of_type(&log, "AskOpened")[0]["why"]["kind"], "exited");
    assert!(stdout(&output).contains("exited"), "{}", stdout(&output));
}

#[test]
fn resume_reads_a_log_written_before_patches_stored_their_name() {
    let fixture = Fixture::new();
    let mut running = fixture.spawn_start(&fixture.sleeps_once(), None);
    running.wait_for("ready");
    running.signal("KILL");
    assert_eq!(running.exit_code(), None);
    // As a log from before #240: its `PatchOpened` has no `name`.
    let path = fixture
        .home
        .join("patches")
        .join(fixture.patch_id())
        .join("log.jsonl");
    let mut log = fixture.log();
    let opened = or_panic(
        log.iter_mut()
            .find(|event| event["type"] == "PatchOpened")
            .and_then(Value::as_object_mut)
            .ok_or("no PatchOpened"),
        "PatchOpened",
    );
    assert!(opened.remove("name").is_some(), "{opened:?}");
    let lines: Vec<String> = log.iter().map(Value::to_string).collect();
    or_panic(fs::write(&path, lines.join("\n") + "\n"), "log.jsonl");

    let output = fixture.resume(&fixture.patch_id(), "");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunExited").len(), 1, "{:?}", types(&log));
    assert!(of_type(&log, "PatchOpened")[0].get("name").is_none());
}

#[test]
fn resume_retries_failed_workdir_from_the_log() {
    let fixture = Fixture::new();
    // A file where the worktrees folder goes: the worktree can't be made.
    or_panic(fs::create_dir_all(&fixture.home), "home");
    let blocker = fixture.home.join("worktrees");
    or_panic(fs::write(&blocker, "in the way"), "blocker");
    let output = fixture.start(&Fixture::workflow("echo ran"), "");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("failed(workdir)"),
        "{}",
        stdout(&output)
    );
    or_panic(fs::remove_file(&blocker), "remove blocker");

    let output = fixture.resume(&fixture.patch_id(), "continue\n");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    let planned = &of_type(&log, "PatchOpened")[0]["workdir"]["path"];
    let ready = &of_type(&log, "WorkdirReady")[0]["path"];
    assert_eq!(ready, planned);
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn shell_steps_get_the_login_environment() {
    let fixture = Fixture::new();
    let shell = fixture.root.join("fake-shell");
    // Runs the command it is given as `sh -c` does, after the login setup.
    script(
        &shell,
        "#!/bin/sh\nfor last; do :; done\nexport PB_LOGIN_MARKER=from-the-login-shell\nexec /bin/sh -c \"$last\"\n",
    );
    let workflow = Fixture::workflow("echo marker=$PB_LOGIN_MARKER");

    let mut running = fixture.spawn_start(&workflow, Some(&shell));
    running.wait_for("marker=from-the-login-shell");
    let output = running.finish();

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    let handoff = of_type(&log, "HandoffWritten")[0]["path"].clone();
    let text = or_panic(
        fs::read_to_string(handoff.as_str().unwrap_or_default()),
        "handoff",
    );
    assert!(text.contains("marker=from-the-login-shell"), "{text}");
}

#[test]
fn login_env_falls_back_when_the_shell_fails() {
    let fixture = Fixture::new();
    let shell = fixture.root.join("broken-shell");
    script(&shell, "#!/bin/sh\nexit 1\n");

    let mut running = fixture.spawn_start(&Fixture::workflow("echo ran"), Some(&shell));
    running.wait_for("ran");
    let output = running.finish();

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stderr(&output).contains("warning"), "{}", stderr(&output));
    assert_eq!(of_type(&fixture.log(), "RunDone").len(), 1);
}

#[test]
fn step_ignoring_sigint_is_killed_after_escalation() {
    let fixture = Fixture::new();
    // Ignored signals stay ignored in `sleep`, so only SIGKILL ends it.
    let workflow = Fixture::workflow("trap '' INT TERM; echo ready; sleep 30");
    let mut running = fixture.spawn_start(&workflow, None);
    running.wait_for("ready");

    running.signal("INT");

    assert_eq!(running.exit_code(), Some(0), "{:?}", running.seen);
    let log = fixture.log();
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    assert!(of_type(&log, "RunExited").is_empty(), "{:?}", types(&log));
}

#[test]
fn second_resume_of_a_carried_patch_is_refused() {
    let fixture = Fixture::new();
    let mut running = fixture.spawn_start(&fixture.sleeps_once(), None);
    running.wait_for("ready");

    let output = fixture.resume(&fixture.patch_id(), "");

    assert_eq!(output.status.code(), Some(1), "{}", stdout(&output));
    assert!(
        stderr(&output).contains(&fixture.patch_id()),
        "{}",
        stderr(&output)
    );
    running.signal("INT");
    assert_eq!(running.exit_code(), Some(0));
}

#[test]
fn resume_of_closed_patch_does_nothing() {
    let fixture = Fixture::new();
    let output = fixture.start(&Fixture::workflow("true"), "close\n");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let before = fixture.log().len();

    let output = fixture.resume(&fixture.patch_id(), "");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).contains("closed"), "{}", stdout(&output));
    assert_eq!(fixture.log().len(), before);
}

#[test]
fn cleanup_of_a_worktree_already_gone_still_records_removal() {
    let fixture = Fixture::new();
    let output = fixture.start(&Fixture::workflow("true"), "close delete\n");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    // The daemon died after removing the workdir, before recording it.
    let path = fixture
        .home
        .join("patches")
        .join(fixture.patch_id())
        .join("log.jsonl");
    let text = or_panic(fs::read_to_string(&path), "log.jsonl");
    let kept: Vec<&str> = text.lines().collect();
    let (last, before) = or_panic(kept.split_last().ok_or("empty log"), "log lines");
    assert!(last.contains("WorkdirRemoved"), "{last}");
    or_panic(
        fs::write(&path, format!("{}\n", before.join("\n"))),
        "cut log",
    );

    let output = fixture.resume(&fixture.patch_id(), "");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
}

#[test]
fn failed_cleanup_exits_1_and_resume_finishes_it() {
    let fixture = Fixture::new();
    // The step makes the folder holding the worktree read-only: it can't be removed.
    let output = fixture.start(
        &Fixture::workflow("chmod 555 \"$(dirname \"$PWD\")\""),
        "close delete\n",
    );

    let patch = fixture.patch_id();
    let log = fixture.log();
    let parent = fixture.home.join("worktrees");
    let locked = types(&log);
    let set_mode = |mode| {
        let folders = or_panic(fs::read_dir(&parent), "worktrees dir");
        for folder in folders {
            let path = or_panic(folder, "folder").path();
            or_panic(
                fs::set_permissions(&path, fs::Permissions::from_mode(mode)),
                "chmod",
            );
        }
    };
    set_mode(0o755);
    let failed = (output.status.code(), stderr(&output), locked);
    assert_eq!(failed.0, Some(1), "{}", failed.1);
    assert!(
        failed.1.contains(&format!("patchbayd resume {patch}")),
        "{}",
        failed.1
    );
    assert!(
        !failed.2.contains(&"WorkdirRemoved".to_owned()),
        "{:?}",
        failed.2
    );

    let output = fixture.resume(&patch, "");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        !stdout(&output).contains("delete anyway"),
        "{}",
        stdout(&output)
    );
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
}

#[test]
fn resume_of_unknown_patch_exits_2() {
    let fixture = Fixture::new();

    let output = fixture.resume("00000000-0000-0000-0000-000000000001", "");

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("00000000-0000-0000-0000-000000000001"),
        "{}",
        stderr(&output)
    );
}

/// A step whose first run leaves `out/made` in a folder it makes read-only,
/// so a restore can't remove it until `out` is writable again.
const LOCKS_OUT: &str = "test -d out && exit 0; mkdir out; touch out/made; chmod 555 out; exit 1";

fn set_mode(path: &Path, mode: u32) {
    or_panic(
        fs::set_permissions(path, fs::Permissions::from_mode(mode)),
        "set mode",
    );
}

#[test]
fn qa_resume_waits_on_a_failed_restore_then_continue_runs_on_the_restored_tree() {
    let fixture = Fixture::new();
    let output = fixture.start(&Fixture::workflow(LOCKS_OUT), "rerun from-start\n");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let out = workdir(&fixture.log()).join("out");

    // Nobody answers: resume waits on the ask, it doesn't retry the restore.
    let output = fixture.resume(&fixture.patch_id(), "");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    assert_eq!(of_type(&log, "EffectFailed").len(), 1, "{:?}", types(&log));

    set_mode(&out, 0o755);
    let output = fixture.resume(&fixture.patch_id(), "continue\n");
    if out.exists() {
        set_mode(&out, 0o755);
    }

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    assert_eq!(of_type(&log, "EffectFailed").len(), 1, "{:?}", types(&log));
    let started: Vec<&Value> = of_type(&log, "TerminalStarted")
        .into_iter()
        .map(|event| &event["key"])
        .collect();
    assert_eq!(
        started,
        [&Value::from("p1/test#1"), &Value::from("p1/test#2")]
    );
    let patch = fixture.patch_id();
    let replaced = git_out(
        &fixture.repo,
        &[
            "rev-parse",
            &format!("refs/patchbay/{patch}/p1/test#2/replaced"),
        ],
    );
    let files = git_out(&fixture.repo, &["ls-tree", "-r", "--name-only", &replaced]);
    assert!(files.lines().any(|f| f == "out/made"), "{files}");
}

#[test]
fn qa_a_restore_that_fails_again_opens_another_ask_and_keeps_the_first_save() {
    let fixture = Fixture::new();
    let output = fixture.start(
        &Fixture::workflow(LOCKS_OUT),
        "rerun from-start\ncontinue\nclose\n",
    );
    let log = fixture.log();
    let out = workdir(&log).join("out");
    set_mode(&out, 0o755);

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let failed = of_type(&log, "EffectFailed");
    assert_eq!(failed.len(), 2, "{:?}", types(&log));
    assert!(
        failed.iter().all(|event| event["want"] == "restore"),
        "{failed:?}"
    );
    assert_eq!(of_type(&log, "AskOpened").len(), 3, "{:?}", types(&log));
    assert_eq!(
        of_type(&log, "TerminalStarted").len(),
        1,
        "{:?}",
        types(&log)
    );
    assert_eq!(of_type(&log, "PatchClosed").len(), 1, "{:?}", types(&log));
    let done: Vec<(&Value, &Value)> = of_type(&log, "RunDone")
        .into_iter()
        .map(|event| (&event["key"], &event["outcome"]))
        .collect();
    assert_eq!(
        done[1],
        (&Value::from("p1/test#2"), &Value::Null),
        "{done:?}"
    );
    let patch = fixture.patch_id();
    let replaced = git_out(
        &fixture.repo,
        &[
            "rev-parse",
            &format!("refs/patchbay/{patch}/p1/test#2/replaced"),
        ],
    );
    let files = git_out(&fixture.repo, &["ls-tree", "-r", "--name-only", &replaced]);
    assert!(files.lines().any(|f| f == "out/made"), "{files}");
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

/// Makes every folder in `<home>/worktrees` read-only (`0o555`) or writable again.
fn qa_set_worktrees_mode(fixture: &Fixture, mode: u32) {
    let folders = or_panic(
        fs::read_dir(fixture.home.join("worktrees")),
        "worktrees dir",
    );
    for folder in folders {
        let path = or_panic(folder, "folder").path();
        or_panic(
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)),
            "chmod",
        );
    }
}

/// A Close with delete whose cleanup failed (read-only parent), then made writable again.
fn qa_failed_cleanup(fixture: &Fixture) {
    let output = fixture.start(
        &Fixture::workflow("chmod 555 \"$(dirname \"$PWD\")\""),
        "close delete\n",
    );
    qa_set_worktrees_mode(fixture, 0o755);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(!types(&fixture.log()).contains(&"WorkdirRemoved".to_owned()));
}

/// The folders left under `<home>/worktrees/*/`.
fn qa_worktrees_left(fixture: &Fixture) -> Vec<PathBuf> {
    let mut left = Vec::new();
    for folder in or_panic(
        fs::read_dir(fixture.home.join("worktrees")),
        "worktrees dir",
    ) {
        let folder = or_panic(folder, "folder").path();
        for entry in or_panic(fs::read_dir(&folder), "repo folder") {
            left.push(or_panic(entry, "entry").path());
        }
    }
    left
}

#[test]
fn qa_cleanup_with_a_folder_among_the_handoffs_still_removes() {
    let fixture = Fixture::new();

    let output = fixture.start(
        &Fixture::workflow(
            "mkdir -p .patchbay/handoffs/notes && echo n > .patchbay/handoffs/notes/a.md",
        ),
        "close delete\n",
    );

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
    assert!(qa_worktrees_left(&fixture).is_empty());
}

#[test]
fn qa_cleanup_after_the_repo_was_deleted_finishes() {
    let fixture = Fixture::new();
    qa_failed_cleanup(&fixture);
    or_panic(fs::remove_dir_all(&fixture.repo), "remove repo");
    let mut command = fixture.command(&["resume", &fixture.patch_id()]);
    command.current_dir(&fixture.root);

    let output = Running::spawn(command).finish();

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
    assert!(qa_worktrees_left(&fixture).is_empty());
}

#[test]
fn qa_cleanup_after_the_repo_lost_its_git_dir_finishes() {
    let fixture = Fixture::new();
    qa_failed_cleanup(&fixture);
    or_panic(fs::remove_dir_all(fixture.repo.join(".git")), "remove .git");

    let output = fixture.resume(&fixture.patch_id(), "");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
    assert!(qa_worktrees_left(&fixture).is_empty());
}

#[test]
fn qa_uppercase_y_confirms_the_delete() {
    let fixture = Fixture::new();

    let output = fixture.start(&Fixture::workflow("touch new.txt"), "close delete\nY\n");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("delete anyway? [y/N]"),
        "{}",
        stdout(&output)
    );
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
}

#[test]
fn qa_resume_answering_close_delete_asks_to_confirm() {
    let fixture = Fixture::new();
    let output = fixture.start(&Fixture::workflow("touch new.txt"), "");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));

    let output = fixture.resume(&fixture.patch_id(), "close delete\n");

    assert!(stdout(&output).contains("new.txt"), "{}", stdout(&output));
    assert!(
        stdout(&output).contains("delete anyway? [y/N]"),
        "{}",
        stdout(&output)
    );
    assert!(!types(&fixture.log()).contains(&"PatchClosed".to_owned()));
    assert_eq!(qa_worktrees_left(&fixture).len(), 1);
}

#[test]
fn ctrl_c_while_the_worktree_is_removed_finishes_the_removal() {
    // The terminal's Ctrl-C reaches the daemon's whole process group; a git
    // that got it too would leave the worktree half removed.
    let fixture = Fixture::new();
    let bin = fixture.root.join("bin");
    or_panic(fs::create_dir(&bin), "bin dir");
    let real_git = or_panic(
        Command::new("sh").args(["-c", "command -v git"]).output(),
        "command -v git",
    );
    let real_git = stdout(&real_git).trim().to_owned();
    let marker = fixture.root.join("remove-began");
    let wrapper = bin.join("git");
    or_panic(
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\ncase \" $* \" in *\" worktree remove \"*) touch {}; sleep 1;; esac\nexec {real_git} \"$@\"\n",
                marker.display()
            ),
        ),
        "git wrapper",
    );
    or_panic(
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)),
        "chmod git wrapper",
    );
    let file = fixture.root.join("check.toml");
    or_panic(fs::write(&file, Fixture::workflow("echo ran")), "workflow");
    let mut command = fixture.command(&["start", file.to_str().unwrap_or_default(), "x"]);
    let path = std::env::var("PATH").unwrap_or_default();
    command
        .env("PATH", format!("{}:{path}", bin.display()))
        .process_group(0);
    let mut running = Running::spawn(command);
    running.write("close delete\n");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "git worktree remove never ran");
        thread::sleep(Duration::from_millis(20));
    }

    // `--`: procps' kill (Linux) reads `-<pid>` after `-INT` as an option.
    let status = Command::new("kill")
        .args(["-INT", "--"])
        .arg(format!("-{}", running.pid()))
        .status();
    assert!(or_panic(status, "kill did not run").success());

    let output = running.finish();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
    assert!(qa_worktrees_left(&fixture).is_empty());
    let branches = or_panic(
        Command::new("git")
            .args(["branch", "--list", "pb/*"])
            .current_dir(&fixture.repo)
            .output(),
        "git branch",
    );
    assert_eq!(stdout(&branches).trim(), "");
}

#[test]
fn cleanup_keeps_handoffs_in_folders_and_skips_symlinks() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside.txt");
    or_panic(fs::write(&outside, "not a handoff"), "outside file");

    let output = fixture.start(
        &Fixture::workflow(&format!(
            "mkdir -p .patchbay/handoffs/notes && echo n > .patchbay/handoffs/notes/a.md && ln -s {} .patchbay/handoffs/link",
            outside.display()
        )),
        "close delete\n",
    );

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let kept = fixture
        .home
        .join("patches")
        .join(fixture.patch_id())
        .join("handoffs");
    assert_eq!(
        or_panic(
            fs::read_to_string(kept.join("notes").join("a.md")),
            "kept a.md"
        ),
        "n\n"
    );
    assert!(fs::symlink_metadata(kept.join("link")).is_err());
}

#[test]
fn qa_close_delete_after_the_repo_was_deleted_asks_then_removes() {
    let fixture = Fixture::new();
    let output = fixture.start(&Fixture::workflow("touch new.txt"), "");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    or_panic(fs::remove_dir_all(&fixture.repo), "remove repo");
    let mut command = fixture.command(&["resume", &fixture.patch_id()]);
    command.current_dir(&fixture.root);
    let mut running = Running::spawn(command);
    running.write("close delete\ny\n");

    let output = running.finish();

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("delete anyway? [y/N]"),
        "{}",
        stdout(&output)
    );
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
    assert!(qa_worktrees_left(&fixture).is_empty());
}

#[test]
fn cleanup_skips_a_handoffs_folder_that_is_a_symlink() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside");
    or_panic(fs::create_dir(&outside), "outside folder");
    or_panic(fs::write(outside.join("secret.md"), "x"), "outside file");

    let output = fixture.start(
        &Fixture::workflow(&format!(
            "mkdir -p .patchbay && rm -rf .patchbay/handoffs && ln -s {} .patchbay/handoffs",
            outside.display()
        )),
        "close delete\ny\n",
    );

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
    let patch_dir = fixture.home.join("patches").join(fixture.patch_id());
    assert!(!patch_dir.join("handoffs").join("secret.md").exists());
}

#[test]
fn cleanup_skips_a_patchbay_folder_that_is_a_symlink() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside");
    or_panic(
        fs::create_dir_all(outside.join("handoffs")),
        "outside folder",
    );
    or_panic(
        fs::write(outside.join("handoffs").join("secret.md"), "x"),
        "outside file",
    );

    let output = fixture.start(
        &Fixture::workflow(&format!(
            "rm -rf .patchbay && ln -s {} .patchbay",
            outside.display()
        )),
        "close delete\ny\n",
    );

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
    let patch_dir = fixture.home.join("patches").join(fixture.patch_id());
    assert!(!patch_dir.join("handoffs").join("secret.md").exists());
}

/// A folder `outside/` next to the repo, for a link to point at.
fn outside_folder(fixture: &Fixture) -> PathBuf {
    let outside = fixture.root.join("outside");
    or_panic(fs::create_dir(&outside), "outside folder");
    outside
}

/// What a refused handoff write leaves: no handoff event, a run with none, a warning.
fn assert_handoff_refused(fixture: &Fixture, output: &Output, outside: &Path, named: &str) {
    assert_eq!(output.status.code(), Some(0), "{}", stderr(output));
    let left: Vec<_> = or_panic(fs::read_dir(outside), "outside folder")
        .filter_map(Result::ok)
        .collect();
    assert!(left.is_empty(), "wrote outside: {left:?}");
    let log = fixture.log();
    assert!(of_type(&log, "HandoffWritten").is_empty());
    assert_eq!(of_type(&log, "RunDone")[0]["handoff"], Value::Null);
    let err = stderr(output);
    assert!(err.contains(named), "no warning naming {named}: {err}");
    assert!(!err.contains("outside"), "names the target: {err}");
}

#[test]
fn handoff_is_not_written_through_a_symlinked_patchbay_folder() {
    let fixture = Fixture::new();
    let outside = outside_folder(&fixture);

    let output = fixture.start(
        &Fixture::workflow(&format!(
            "rm -rf .patchbay && ln -s {} .patchbay",
            outside.display()
        )),
        "",
    );

    assert_handoff_refused(&fixture, &output, &outside, ".patchbay");
}

#[test]
fn handoff_is_not_written_through_a_symlinked_handoffs_folder() {
    let fixture = Fixture::new();
    let outside = outside_folder(&fixture);

    let output = fixture.start(
        &Fixture::workflow(&format!(
            "mkdir -p .patchbay && rm -rf .patchbay/handoffs && ln -s {} .patchbay/handoffs",
            outside.display()
        )),
        "",
    );

    assert_handoff_refused(&fixture, &output, &outside, "handoffs");
}

#[test]
fn handoff_is_not_written_through_a_symlinked_file() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside.md");
    or_panic(fs::write(&outside, "untouched"), "outside file");

    let output = fixture.start(
        &Fixture::workflow(&format!(
            "mkdir -p .patchbay/handoffs && ln -s {} .patchbay/handoffs/01-test-r1.md",
            outside.display()
        )),
        "",
    );

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        or_panic(fs::read_to_string(&outside), "outside file"),
        "untouched"
    );
    let log = fixture.log();
    let written = of_type(&log, "HandoffWritten");
    let path = written[0]["path"].as_str().unwrap_or_default();
    assert!(path.ends_with("01-test-r1.md"), "{path}");
    let meta = or_panic(fs::symlink_metadata(path), "handoff");
    assert!(meta.is_file(), "still a link");
    let text = or_panic(fs::read_to_string(path), "handoff");
    assert!(!text.is_empty(), "empty handoff");
}

#[test]
fn qa_handoff_is_not_written_through_a_dangling_patchbay_link() {
    let fixture = Fixture::new();
    let nowhere = fixture.root.join("nowhere");

    let output = fixture.start(
        &Fixture::workflow(&format!(
            "rm -rf .patchbay && ln -s {} .patchbay",
            nowhere.display()
        )),
        "",
    );

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(!nowhere.exists(), "made the link's target");
    let log = fixture.log();
    assert!(of_type(&log, "HandoffWritten").is_empty());
    assert_eq!(of_type(&log, "RunDone")[0]["handoff"], Value::Null);
    let err = stderr(&output);
    assert!(err.contains(".patchbay is a symlink"), "{err}");
    assert!(!err.contains("nowhere"), "names the target: {err}");
}

#[test]
fn qa_handoff_when_patchbay_is_a_file_ends_the_run_with_none() {
    let fixture = Fixture::new();

    let output = fixture.start(
        &Fixture::workflow("rm -rf .patchbay && printf keep > .patchbay"),
        "",
    );

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    assert!(of_type(&log, "HandoffWritten").is_empty());
    assert_eq!(of_type(&log, "RunDone")[0]["handoff"], Value::Null);
    assert!(stderr(&output).contains("handoff:"), "{}", stderr(&output));
}

#[test]
fn qa_missing_handoff_folders_are_made_as_real_folders() {
    let fixture = Fixture::new();

    let output = fixture.start(&Fixture::workflow("rm -rf .patchbay"), "");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    let written = of_type(&log, "HandoffWritten");
    let path = PathBuf::from(written[0]["path"].as_str().unwrap_or_default());
    let handoffs = or_panic(path.parent().ok_or("none"), "handoffs");
    let patchbay = or_panic(handoffs.parent().ok_or("none"), ".patchbay");
    for dir in [patchbay, handoffs] {
        let meta = or_panic(fs::symlink_metadata(dir), "folder");
        assert!(meta.is_dir() && !meta.is_symlink(), "{}", dir.display());
    }
    let names: Vec<_> = or_panic(fs::read_dir(handoffs), "handoffs")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["01-test-r1.md"], "debris beside the handoff");
}

#[test]
fn qa_link_at_the_handoff_name_leaves_no_temp_file_and_matches_its_sha() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside.md");
    or_panic(fs::write(&outside, "untouched"), "outside file");

    let output = fixture.start(
        &Fixture::workflow(&format!(
            "mkdir -p .patchbay/handoffs && ln -s {} .patchbay/handoffs/01-test-r1.md",
            outside.display()
        )),
        "",
    );

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    let written = of_type(&log, "HandoffWritten");
    let path = PathBuf::from(written[0]["path"].as_str().unwrap_or_default());
    let names: Vec<_> = or_panic(
        fs::read_dir(or_panic(path.parent().ok_or("none"), "folder")),
        "handoffs",
    )
    .filter_map(Result::ok)
    .map(|entry| entry.file_name().to_string_lossy().into_owned())
    .collect();
    assert_eq!(names, ["01-test-r1.md"]);
    let text = or_panic(fs::read(&path), "handoff");
    let sha: String = <sha2::Sha256 as sha2::Digest>::digest(&text)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(written[0]["sha"], sha.as_str());
    assert_eq!(
        of_type(&log, "RunDone")[0]["handoff"]["path"],
        written[0]["path"]
    );
}
