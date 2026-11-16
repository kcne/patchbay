//! qa (#189): attacks on `patchbayd resume`, Ctrl-C and killed daemons, run as the built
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

// qa (#189): attacks on Ctrl-C, resume and the login environment.

impl Running {
    /// The exit code, failing the test if the daemon takes longer than `within`.
    fn exit_code_within(&mut self, within: Duration) -> Option<i32> {
        let deadline = Instant::now() + within;
        loop {
            if let Some(status) = or_panic(self.child.try_wait(), "wait") {
                return status.code();
            }
            assert!(
                Instant::now() < deadline,
                "patchbayd didn't end within {within:?}; saw:\n{}",
                self.seen.join("\n")
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Every stdout line so far and to come, once the daemon has ended.
    fn rest(&mut self) -> String {
        while let Ok(line) = self.lines.recv_timeout(Duration::from_secs(2)) {
            self.seen.push(line);
        }
        self.seen.join("\n")
    }
}

/// A step that always prints `ready` and sleeps.
fn always_sleeps() -> String {
    Fixture::workflow("echo ready; sleep 30")
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[test]
fn qa_ctrl_c_at_an_ask_exits_0_and_records_nothing() {
    let fixture = Fixture::new();
    let mut running = fixture.spawn_start(&Fixture::workflow("echo ran"), None);
    running.wait_for("ran");
    running.wait_for("AskOpened");
    let before = fixture.log().len();

    running.signal("INT");

    assert_eq!(running.exit_code(), Some(0), "{:?}", running.seen);
    assert_eq!(fixture.log().len(), before);
}

#[test]
fn qa_ctrl_c_mid_step_says_how_to_resume() {
    let fixture = Fixture::new();
    let mut running = fixture.spawn_start(&always_sleeps(), None);
    running.wait_for("ready");

    running.signal("INT");

    assert_eq!(running.exit_code(), Some(0), "{:?}", running.seen);
    let out = running.rest();
    assert!(
        out.contains(&format!("patchbayd resume {}", fixture.patch_id())),
        "{out}"
    );
}

#[test]
fn qa_sigterm_stops_like_ctrl_c() {
    let fixture = Fixture::new();
    let mut running = fixture.spawn_start(&fixture.sleeps_once(), None);
    running.wait_for("ready");

    running.signal("TERM");

    assert_eq!(running.exit_code(), Some(0), "{:?}", running.seen);
    let log = fixture.log();
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    let output = fixture.resume(&fixture.patch_id(), "continue\n");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).contains("again"), "{}", stdout(&output));
}

#[test]
fn qa_sighup_stops_like_ctrl_c() {
    let fixture = Fixture::new();
    let mut running = fixture.spawn_start(&always_sleeps(), None);
    running.wait_for("ready");

    running.signal("HUP");

    assert_eq!(running.exit_code(), Some(0), "{:?}", running.seen);
    let log = fixture.log();
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    assert!(of_type(&log, "RunExited").is_empty(), "{:?}", types(&log));
}

#[test]
fn qa_second_signal_kills_the_step_now() {
    let fixture = Fixture::new();
    let workflow = Fixture::workflow("trap '' INT TERM; echo ready; sleep 30");
    let mut command = fixture.command(&[]);
    // Escalation far off: only the second signal can end the step in time.
    command
        .env("PATCHBAY_TERM_AFTER_MS", "60000")
        .env("PATCHBAY_KILL_AFTER_MS", "60000");
    let file = fixture.root.join("check.toml");
    or_panic(fs::write(&file, workflow), "workflow file");
    command.args(["start", file.to_str().unwrap_or_default(), "x"]);
    let mut running = Running::spawn(command);
    running.wait_for("ready");

    running.signal("INT");
    thread::sleep(Duration::from_millis(300));
    running.signal("INT");

    assert_eq!(
        running.exit_code_within(Duration::from_secs(5)),
        Some(0),
        "{:?}",
        running.seen
    );
    assert!(of_type(&fixture.log(), "RunDone").is_empty());
}

#[test]
fn qa_ctrl_c_stops_the_steps_own_children() {
    let fixture = Fixture::new();
    let pid_file = fixture.root.join("child.pid");
    let workflow = Fixture::workflow(&format!(
        "sleep 30 & echo $! > {}; echo ready; wait",
        pid_file.display()
    ));
    let mut running = fixture.spawn_start(&workflow, None);
    running.wait_for("ready");
    let pid = or_panic(fs::read_to_string(&pid_file), "pid file")
        .trim()
        .to_string();
    assert!(alive(&pid));

    running.signal("INT");

    assert_eq!(running.exit_code(), Some(0), "{:?}", running.seen);
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(&pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(!alive(&pid), "the step's child {pid} outlived Ctrl-C");
}

#[test]
fn qa_stopping_twice_exits_the_run_twice() {
    let fixture = Fixture::new();
    let mut running = fixture.spawn_start(&always_sleeps(), None);
    running.wait_for("ready");
    running.signal("INT");
    assert_eq!(running.exit_code(), Some(0));

    let mut resumed = Running::spawn(fixture.command(&["resume", &fixture.patch_id()]));
    resumed.wait_for("exited");
    resumed.write("continue\n");
    resumed.wait_for("ready");
    resumed.signal("INT");
    assert_eq!(resumed.exit_code(), Some(0), "{:?}", resumed.seen);

    let output = fixture.resume(&fixture.patch_id(), "");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    assert_eq!(
        of_type(&log, "TerminalStarted").len(),
        2,
        "{:?}",
        types(&log)
    );
    assert_eq!(of_type(&log, "RunExited").len(), 2, "{:?}", types(&log));
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    let asks = of_type(&log, "AskOpened");
    assert_eq!(asks.len(), 2, "{:?}", types(&log));
    assert!(asks.iter().all(|ask| ask["why"]["kind"] == "exited"));
}

#[test]
fn qa_resume_from_outside_the_repo_runs_in_the_worktree() {
    let fixture = Fixture::new();
    let mut running = fixture.spawn_start(&fixture.sleeps_once(), None);
    running.wait_for("ready");
    running.signal("INT");
    assert_eq!(running.exit_code(), Some(0));

    let mut command = fixture.command(&["resume", &fixture.patch_id()]);
    command.current_dir(&fixture.root);
    let mut resumed = Running::spawn(command);
    resumed.write("continue\n");
    let output = resumed.finish();

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).contains("again"), "{}", stdout(&output));
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn qa_resume_of_an_invalid_id_exits_2() {
    let fixture = Fixture::new();

    let output = fixture.resume("not-a-patch", "");

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("not-a-patch"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn qa_killed_between_worktree_and_workdir_ready_recovers() {
    let fixture = Fixture::new();
    let output = fixture.start(&Fixture::workflow("echo ran"), "");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    // The log as a daemon killed right after `git worktree add` left it.
    let path = fixture
        .home
        .join("patches")
        .join(fixture.patch_id())
        .join("log.jsonl");
    let text = or_panic(fs::read_to_string(&path), "log");
    let kept: String = text
        .split_inclusive('\n')
        .take_while(|line| !line.contains("\"WorkdirReady\""))
        .collect();
    or_panic(fs::write(&path, kept), "truncate log");

    let output = fixture.resume(&fixture.patch_id(), "");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    assert!(
        of_type(&log, "EffectFailed").is_empty(),
        "{:?}",
        types(&log)
    );
    assert_eq!(of_type(&log, "WorkdirReady").len(), 1, "{:?}", types(&log));
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn qa_daemon_patchbay_variables_win_over_the_login_shells() {
    let fixture = Fixture::new();
    let shell = fixture.root.join("fake-shell");
    script(
        &shell,
        "#!/bin/sh\nfor last; do :; done\nexport PATCHBAY_HOME=/from/login\nexec /bin/sh -c \"$last\"\n",
    );
    let workflow = Fixture::workflow("echo home=$PATCHBAY_HOME");

    let mut running = fixture.spawn_start(&workflow, Some(&shell));
    running.wait_for("home=");
    let output = running.finish();

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let out = stdout(&output);
    assert!(
        out.contains(&format!("home={}", fixture.home.display())),
        "{out}"
    );
}

#[test]
fn qa_login_shell_with_a_background_job_still_gives_its_environment() {
    let fixture = Fixture::new();
    let shell = fixture.root.join("fake-shell");
    // Like a `.zshrc` that starts an agent in the background without redirecting it.
    script(
        &shell,
        "#!/bin/sh\nfor last; do :; done\nsleep 30 &\nexport PB_LOGIN_MARKER=from-the-login-shell\nexec /bin/sh -c \"$last\"\n",
    );
    let workflow = Fixture::workflow("echo marker=$PB_LOGIN_MARKER");
    let began = Instant::now();

    let mut running = fixture.spawn_start(&workflow, Some(&shell));
    running.wait_for("marker=");
    let output = running.finish();

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("marker=from-the-login-shell"),
        "{}",
        stdout(&output)
    );
    // Under the login shell's 10 s timeout and the job's 30 s, with room for
    // macOS checking the new script on its first run, which queues under load (#278).
    assert!(
        began.elapsed() < Duration::from_secs(9),
        "{:?}",
        began.elapsed()
    );
}

#[test]
fn qa_ctrl_c_while_reading_the_login_environment_exits_0() {
    let fixture = Fixture::new();
    let shell = fixture.root.join("slow-shell");
    let marker = fixture.root.join("login-began");
    script(
        &shell,
        &format!(
            "#!/bin/sh\nfor last; do :; done\ntouch {}\nsleep 5\nexec /bin/sh -c \"$last\"\n",
            marker.display()
        ),
    );
    let mut running = fixture.spawn_start(&Fixture::workflow("echo again"), Some(&shell));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "the login shell never ran");
        thread::sleep(Duration::from_millis(20));
    }

    running.signal("INT");

    assert_eq!(
        running.exit_code_within(Duration::from_secs(3)),
        Some(0),
        "{:?}",
        running.seen
    );
    let output = fixture.resume(&fixture.patch_id(), "continue\n");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn ctrl_c_while_reading_the_login_environment_ends_the_login_shell() {
    let fixture = Fixture::new();
    let shell = fixture.root.join("slow-shell");
    let pid_file = fixture.root.join("login-shell-pid");
    script(
        &shell,
        &format!(
            "#!/bin/sh\nfor last; do :; done\necho $$ > {}.tmp; mv {0}.tmp {0}\nsleep 5\nexec /bin/sh -c \"$last\"\n",
            pid_file.display()
        ),
    );
    let mut running = fixture.spawn_start(&Fixture::workflow("echo again"), Some(&shell));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !pid_file.exists() {
        assert!(Instant::now() < deadline, "the login shell never ran");
        thread::sleep(Duration::from_millis(20));
    }
    let pid = or_panic(fs::read_to_string(&pid_file), "pid file")
        .trim()
        .to_owned();

    running.signal("INT");

    assert_eq!(
        running.exit_code_within(Duration::from_secs(3)),
        Some(0),
        "{:?}",
        running.seen
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while alive(&pid) {
        assert!(
            Instant::now() < deadline,
            "the login shell {pid} outlived the daemon"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn ctrl_c_mid_step_says_how_to_resume_on_a_line_of_its_own() {
    // A terminal echoes `^C` where the cursor is; the line after it starts fresh.
    let fixture = Fixture::new();
    let mut running = fixture.spawn_start(&always_sleeps(), None);
    running.wait_for("ready");

    running.signal("INT");

    assert_eq!(running.exit_code(), Some(0), "{:?}", running.seen);
    let out = running.rest();
    let lines: Vec<&str> = out.lines().collect();
    let at = lines
        .iter()
        .position(|line| line.contains("patchbayd resume"))
        .unwrap_or_default();
    assert!(at > 0 && lines[at - 1].is_empty(), "{out}");
}

#[test]
fn ctrl_c_while_the_worktree_is_made_finishes_it_and_resume_carries_on() {
    // The terminal's Ctrl-C reaches the daemon's whole process group; a git
    // that got it too would leave its branch without its folder.
    let fixture = Fixture::new();
    let bin = fixture.root.join("bin");
    or_panic(fs::create_dir(&bin), "bin dir");
    let real_git = or_panic(
        Command::new("sh").args(["-c", "command -v git"]).output(),
        "command -v git",
    );
    let real_git = stdout(&real_git).trim().to_owned();
    let marker = fixture.root.join("add-began");
    script(
        &bin.join("git"),
        &format!(
            "#!/bin/sh\ncase \" $* \" in *\" worktree add \"*) touch {}; sleep 1;; esac\nexec {real_git} \"$@\"\n",
            marker.display()
        ),
    );
    let file = fixture.root.join("check.toml");
    or_panic(fs::write(&file, Fixture::workflow("echo ran")), "workflow");
    let mut command = fixture.command(&["start", file.to_str().unwrap_or_default(), "x"]);
    let path = std::env::var("PATH").unwrap_or_default();
    command
        .env("PATH", format!("{}:{path}", bin.display()))
        .process_group(0);
    let mut running = Running::spawn(command);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "git worktree add never ran");
        thread::sleep(Duration::from_millis(20));
    }

    // `--`: procps' kill (Linux) reads `-<pid>` after `-INT` as an option.
    let status = Command::new("kill")
        .args(["-INT", "--"])
        .arg(format!("-{}", running.pid()))
        .status();
    assert!(or_panic(status, "kill did not run").success());

    assert_eq!(running.exit_code(), Some(0), "{:?}", running.seen);
    let out = running.rest();
    let patch = fixture.patch_id();
    assert!(out.contains(&format!("patchbayd resume {patch}")), "{out}");
    let log = fixture.log();
    assert_eq!(of_type(&log, "WorkdirReady").len(), 1, "{:?}", types(&log));
    let output = fixture.resume(&patch, "");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = fixture.log();
    assert!(
        of_type(&log, "EffectFailed").is_empty(),
        "{:?}",
        types(&log)
    );
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}
