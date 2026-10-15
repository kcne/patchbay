//! `patchbayd resume <patch-id>`, Ctrl-C and killed daemons, run as the built
//! binary on a temp git repo with its own `PATCHBAY_HOME` (#189).

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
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
            "name = \"Check\"\nstart = \"test\"\n\n[[step]]\nid = \"test\"\nkind = \"shell\"\ncommand = '''{command}'''\n"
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
    assert!(
        of_type(&log, "TerminalExited").is_empty(),
        "{:?}",
        types(&log)
    );
    let output = fixture.resume(&fixture.patch_id(), "continue\n");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    let started = of_type(&log, "TerminalStarted");
    assert_eq!(started.len(), 2, "{:?}", types(&log));
    assert_eq!(started[0]["key"], started[1]["key"]);
    let exited = of_type(&log, "TerminalExited");
    assert_eq!(exited[0]["outcome"], Value::Null, "{:?}", exited[0]);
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
    let exited = of_type(&log, "TerminalExited");
    assert_eq!(exited.len(), 1, "{:?}", types(&log));
    assert_eq!(exited[0]["outcome"], Value::Null);
    assert_eq!(of_type(&log, "AskOpened")[0]["why"]["kind"], "exited");
    assert!(stdout(&output).contains("exited"), "{}", stdout(&output));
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
    assert!(
        of_type(&log, "TerminalExited").is_empty(),
        "{:?}",
        types(&log)
    );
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
