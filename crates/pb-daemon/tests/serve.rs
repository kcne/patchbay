//! `patchbayd serve`: the real binary on a temp `PATCHBAY_HOME`, spoken to
//! over its socket with `pb_proto` lines (#224).

mod common;

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pb_core::{PatchId, PatchStatus};
use pb_proto::{
    Cleanup, InitializeParams, InitializeResult, Line, Method, PROTOCOL_VERSION, PatchClose,
    PatchList, PatchStart, PatchStarted, PatchSummary, Request, RequestId, Resolution,
    WorkflowSource, code,
};
use tempfile::TempDir;
use uuid::Uuid;

/// A temp dir holding `repo/` (a git repo with one commit), `home/` (the
/// `PATCHBAY_HOME`) and `login/` (the `HOME` the daemon sees). Short paths: a
/// socket's path is at most 104 bytes on macOS.
struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
    login: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
        let root = or_panic(tmp.path().canonicalize(), "canonical temp dir");
        let (repo, home, login) = (root.join("repo"), root.join("home"), root.join("login"));
        or_panic(fs::create_dir(&repo), "repo dir");
        or_panic(fs::create_dir(&login), "login dir");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        Self {
            _tmp: tmp,
            root,
            repo,
            home,
            login,
        }
    }

    /// `patchbayd <args>` in the repo, with the fixture's home and a plain login shell.
    fn command(&self, args: &[&str]) -> Command {
        self.command_in(&self.home, args)
    }

    /// `command` with `home` as its `PATCHBAY_HOME`.
    fn command_in(&self, home: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_patchbayd"));
        command
            .args(args)
            .current_dir(&self.repo)
            .env("PATCHBAY_HOME", home)
            // A test never shows a real notification.
            .env("PATCHBAY_NOTIFY", "0")
            .env("PATCHBAY_EXIT_WITH", std::process::id().to_string())
            .env("HOME", &self.login)
            .env("SHELL", "/bin/sh")
            .env("PATCHBAY_CLAUDE", common::stand_in_claude(&self.root))
            .env("PATCHBAY_TERM_AFTER_MS", "300")
            .env("PATCHBAY_KILL_AFTER_MS", "300");
        command
    }

    /// A workflow file's one shell step `test`.
    fn workflow(command: &str) -> String {
        format!(
            "name = \"Check\"\nstart = \"test\"\n\n[[step]]\nid = \"test\"\nkind = \"shell\"\ncommand = '''{command}\nexit 1'''\n"
        )
    }

    /// Starts patch `name` over the socket on a step that runs `command`, and
    /// kills the daemon once the step runs: an open patch, cut off mid-step.
    fn patch_cut_off(&self, name: &str, command: &str) -> String {
        let step = self.root.join(format!("{name}.step"));
        let staging = self.staging(name);
        let mut daemon = self.serve_in(&staging);
        let mut client = self.connect_in(&staging);
        client.initialize();
        let patch = client.start(
            &self.repo,
            name,
            &Self::workflow(&format!("echo $$ > {}; {command}", step.display())),
        );
        let pid = eventually("the step runs", || {
            fs::read_to_string(&step)
                .ok()
                .filter(|pid| pid.ends_with('\n'))
        });
        daemon.signal("KILL");
        assert_eq!(daemon.exit_code(), None, "{}", daemon.stderr());
        // The killed daemon's step has no one left to end it, and a step that
        // ignores TERM would outlive the test run: kill its process group.
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", pid.trim())])
            .status();
        self.move_in(&staging, &patch);
        patch
    }

    /// A `PATCHBAY_HOME` of its own for making patch `name`: a daemon serving
    /// the fixture's home would carry the patches made before it on.
    fn staging(&self, name: &str) -> PathBuf {
        let staging = self.root.join(format!("staging-{name}"));
        or_panic(fs::create_dir_all(&staging), "staging home");
        staging
    }

    /// Moves `patch`, made in `staging`, to the fixture's home; its workdir stays.
    fn move_in(&self, staging: &Path, patch: &str) {
        let patches = self.home.join("patches");
        or_panic(fs::create_dir_all(&patches), "patches dir");
        or_panic(
            fs::rename(staging.join("patches").join(patch), patches.join(patch)),
            "move the patch",
        );
    }

    /// Like `patch_cut_off`, with the patch's log held: as another patchbayd
    /// carrying it would hold it, until the file is dropped.
    fn patch_held(&self, name: &str, command: &str) -> (File, String) {
        let patch = self.patch_cut_off(name, command);
        let log = or_panic(File::open(self.log_path(&patch)), "open log");
        or_panic(log.lock(), "lock log");
        (log, patch)
    }

    /// The id of the patch whose log says it is named `name`.
    fn patch_named(&self, name: &str) -> String {
        let dirs = or_panic(fs::read_dir(self.home.join("patches")), "patches dir");
        for dir in dirs {
            let dir = or_panic(dir, "patch dir").path();
            let text = fs::read_to_string(dir.join("log.jsonl")).unwrap_or_default();
            let first = text.lines().next().unwrap_or_default();
            if first.contains(&format!("\"name\":\"{name}\"")) {
                return or_panic(dir.file_name().ok_or("no name"), "dir name")
                    .to_string_lossy()
                    .into_owned();
            }
        }
        panic!("no patch named {name}");
    }

    fn log_path(&self, patch: &str) -> PathBuf {
        self.home.join("patches").join(patch).join("log.jsonl")
    }

    fn log_text(&self, patch: &str) -> String {
        or_panic(fs::read_to_string(self.log_path(patch)), "log.jsonl")
    }

    /// The log without the Conductor's terminal, which a daemon that finds it
    /// lost records closed, and opens again unless the patch is paused (D53).
    fn log_beside_conductor(&self, patch: &str) -> String {
        self.log_text(patch)
            .lines()
            .filter(|line| {
                !line.contains("\"TerminalOpened\"") && !line.contains("\"TerminalClosed\"")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn log_types(&self, patch: &str) -> Vec<String> {
        self.log_text(patch)
            .lines()
            .map(|line| {
                let value: serde_json::Value = or_panic(serde_json::from_str(line), "a line");
                value["type"].as_str().unwrap_or_default().to_string()
            })
            .collect()
    }

    /// Cuts the log back to its first `lines` lines: a daemon killed there.
    fn cut_log(&self, patch: &str, lines: usize) {
        let text = self.log_text(patch);
        let kept: String = text.lines().take(lines).map(|l| format!("{l}\n")).collect();
        or_panic(fs::write(self.log_path(patch), kept), "cut log");
    }

    /// A patch cut off just after `RunSpawned`, before its terminal started.
    fn patch_before_its_step(&self, name: &str, command: &str) -> String {
        let patch = self.patch_cut_off(name, command);
        self.cut_log(&patch, 4);
        patch
    }

    fn pause(&self, patch: &str) {
        let line = "{\"at\":\"2026-10-18T00:00:00Z\",\"by\":{\"kind\":\"person\"},\"type\":\"PatchPaused\",\"v\":1}\n";
        let mut file = or_panic(
            fs::OpenOptions::new()
                .append(true)
                .open(self.log_path(patch)),
            "open log",
        );
        or_panic(file.write_all(line.as_bytes()), "append");
    }

    /// `patchbayd serve`, once its socket answers.
    fn serve(&self) -> Daemon {
        self.serve_in(&self.home)
    }

    /// `serve` with `home` as its `PATCHBAY_HOME`.
    fn serve_in(&self, home: &Path) -> Daemon {
        let daemon = self.spawn_serve_in(home);
        let socket = home.join("patchbayd.sock");
        eventually("the socket answers", || {
            UnixStream::connect(&socket).ok().map(drop)
        });
        daemon
    }

    fn spawn_serve(&self) -> Daemon {
        self.spawn_serve_in(&self.home)
    }

    fn spawn_serve_in(&self, home: &Path) -> Daemon {
        let errors = self.root.join(format!("serve-{}.err", unique()));
        let child = or_panic(
            self.command_in(home, &["serve"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(or_panic(File::create(&errors), "stderr file"))
                .spawn(),
            "serve did not run",
        );
        Daemon { child, errors }
    }

    fn connect(&self) -> Client {
        self.connect_in(&self.home)
    }

    fn connect_in(&self, home: &Path) -> Client {
        let stream = or_panic(UnixStream::connect(home.join("patchbayd.sock")), "connect");
        or_panic(
            stream.set_read_timeout(Some(Duration::from_secs(30))),
            "read timeout",
        );
        let reader = BufReader::new(or_panic(stream.try_clone(), "clone"));
        Client {
            stream,
            reader,
            next: 1,
        }
    }

    /// A step that records its pid in `<name>.pid` and sleeps.
    fn sleeps(&self, name: &str) -> String {
        format!("echo $$ > {}/{name}.pid; sleep 30", self.root.display())
    }

    fn marker(&self, name: &str) -> PathBuf {
        self.root.join(format!("{name}.pid"))
    }
}

/// Ends the daemon holding the fixture's lock, however the test ends: one a
/// panic left before its guard, or a detached one, which no test reaps.
impl Drop for Fixture {
    fn drop(&mut self) {
        let lock = fs::read_to_string(self.home.join("patchbayd.lock")).unwrap_or_default();
        let pid = lock.trim();
        // The pid may be stale and reused: kill only a patchbayd.
        let command = Command::new("ps")
            .args(["-o", "command=", "-p", pid])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        if !pid.is_empty() && command.contains("patchbayd") {
            let _ = Command::new("kill").args(["-KILL", pid]).status();
        }
    }
}

fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

/// A spawned `patchbayd serve`; killed if the test ends without stopping it.
struct Daemon {
    child: Child,
    errors: PathBuf,
}

impl Daemon {
    fn pid(&self) -> u32 {
        self.child.id()
    }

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
                "serve didn't end; stderr:\n{}",
                self.stderr()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.errors).unwrap_or_default()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One connection, speaking `pb_proto` lines.
struct Client {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    next: i64,
}

impl Client {
    fn call(&mut self, method: Method) -> Line {
        let id = RequestId::Number(self.next);
        self.next += 1;
        let line = or_panic(
            pb_proto::to_line(&Line::Request(Request { id, method })),
            "request line",
        );
        or_panic(writeln!(self.stream, "{line}"), "write request");
        let mut text = String::new();
        or_panic(self.reader.read_line(&mut text), "read response");
        or_panic(pb_proto::from_line(text.trim_end()), "response line")
    }

    fn initialize(&mut self) -> InitializeResult {
        let params = InitializeParams {
            client: "serve-test".to_string(),
            protocol_version: PROTOCOL_VERSION,
            token: None,
        };
        match self.call(Method::Initialize(params)) {
            Line::Response(response) => or_panic(response.result_as(), "InitializeResult"),
            other => panic!("initialize: {other:?}"),
        }
    }

    /// `patch.start` of `workflow` as patch `name` on `repo`: its id.
    fn start(&mut self, repo: &Path, name: &str, workflow: &str) -> String {
        let params = PatchStart {
            repo: repo.display().to_string(),
            workflow: Some(WorkflowSource {
                text: workflow.to_string(),
                path: format!("{name}.toml"),
            }),
            brief: name.to_string(),
            name: Some(name.to_string()),
            branch: None,
            reuse_branch: false,
            autonomy: None,
        };
        match self.call(Method::PatchStart(params)) {
            Line::Response(response) => {
                or_panic(response.result_as::<PatchStarted>(), "PatchStarted")
                    .patch
                    .to_string()
            }
            other => panic!("patch.start: {other:?}"),
        }
    }

    fn list(&mut self) -> Vec<PatchSummary> {
        match self.call(Method::PatchList) {
            Line::Response(response) => {
                or_panic(response.result_as::<PatchList>(), "PatchList").patches
            }
            other => panic!("patch.list: {other:?}"),
        }
    }
}

/// Polls `check` until it gives a value; a hang fails the test.
fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "never: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn or_panic<T, E: std::fmt::Display>(result: Result<T, E>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error}"),
    }
}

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

/// Whether process `pid` still exists.
fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn listed(client: &mut Client, patch: &str) -> PatchSummary {
    client
        .list()
        .into_iter()
        .find(|summary| summary.id.to_string() == patch)
        .unwrap_or_else(|| panic!("patch {patch} not listed"))
}

#[test]
fn second_daemon_exits_while_one_runs() {
    let fixture = Fixture::new();
    let first = fixture.serve();

    let second = or_panic(
        fixture.command(&["serve"]).stdin(Stdio::null()).output(),
        "second serve",
    );

    assert!(!second.status.success());
    let message = String::from_utf8_lossy(&second.stderr).into_owned();
    assert!(message.contains(&first.pid().to_string()), "{message}");
    assert_eq!(
        fixture.connect().initialize().protocol_version,
        PROTOCOL_VERSION
    );
}

#[test]
fn client_initializes_and_lists_patches() {
    let fixture = Fixture::new();
    for name in ["one", "two"] {
        fixture.patch_at_an_ask(name);
    }
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let result = client.initialize();
    let patches = client.list();

    assert_eq!(result.protocol_version, PROTOCOL_VERSION);
    let mut names: Vec<String> = patches.iter().map(|p| p.name.clone()).collect();
    names.sort();
    assert_eq!(names, ["one", "two"]);
    assert!(patches.iter().all(|p| p.stuck.is_none()));
}

#[test]
fn startup_carries_every_open_unpaused_patch() {
    let fixture = Fixture::new();
    let a = fixture.patch_before_its_step("a", &fixture.sleeps("a"));
    let b = fixture.patch_before_its_step("b", &fixture.sleeps("b"));
    let c = fixture.patch_cut_off("c", &fixture.sleeps("c"));
    fixture.pause(&c);
    for name in ["a", "b", "c"] {
        let _ = fs::remove_file(fixture.marker(name));
    }
    let paused = fixture.log_beside_conductor(&c);

    let _daemon = fixture.serve();

    for (name, patch) in [("a", &a), ("b", &b)] {
        eventually(&format!("step {name} runs"), || {
            fixture.marker(name).exists().then_some(())
        });
        eventually(&format!("log {name} advances"), || {
            (fixture.log_types(patch).len() > 4).then_some(())
        });
    }
    assert!(!fixture.marker("c").exists());
    assert_eq!(fixture.log_beside_conductor(&c), paused);
}

#[test]
fn sigterm_leaves_live_runs_resumable() {
    let fixture = Fixture::new();
    let patch = fixture.patch_before_its_step("a", &fixture.sleeps("a"));
    let _ = fs::remove_file(fixture.marker("a"));
    let mut daemon = fixture.serve();
    let pid = eventually("the step runs", || {
        fs::read_to_string(fixture.marker("a"))
            .ok()
            .filter(|p| !p.is_empty())
    });
    let pid = pid.trim().to_string();

    daemon.signal("TERM");

    assert_eq!(daemon.exit_code(), Some(0), "{}", daemon.stderr());
    assert!(!alive(&pid), "the step's process is still there");
    let types = fixture.log_types(&patch);
    assert!(!types.contains(&"PatchClosed".to_string()), "{types:?}");
    let _again = fixture.serve();
    eventually("the next daemon exits the live run", || {
        fixture
            .log_types(&patch)
            .contains(&"RunExited".to_string())
            .then_some(())
    });
}

#[test]
fn a_patch_whose_carry_fails_is_listed_stuck() {
    let fixture = Fixture::new();
    let broken = fixture.patch_before_its_step("broken", "true");
    let fine = fixture.patch_before_its_step("fine", "true");
    // The carry can read the log but not append to it.
    or_panic(
        fs::set_permissions(fixture.log_path(&broken), fs::Permissions::from_mode(0o444)),
        "chmod",
    );
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let stuck = eventually("the broken patch is stuck", || {
        let summary = listed(&mut client, &broken);
        summary.stuck.map(|stuck| stuck.error)
    });

    assert!(stuck.contains("log.jsonl"), "{stuck}");
    eventually("the other patch carries on to its end", || {
        fixture
            .log_types(&fine)
            .contains(&"RunDone".to_string())
            .then_some(())
    });
    assert!(listed(&mut client, &fine).stuck.is_none());
}

#[test]
fn socket_follows_patchbay_home() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();

    let socket = fixture.home.join("patchbayd.sock");
    let mode = or_panic(fs::metadata(&socket), "socket")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let outside = or_panic(fs::read_dir(&fixture.login), "login dir").count();
    assert_eq!(outside, 0, "the daemon wrote outside the home");
}

#[test]
fn a_patch_another_patchbayd_carries_is_listed_stuck() {
    let fixture = Fixture::new();
    let (_held, patch) = fixture.patch_held("held", &fixture.sleeps("held"));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let stuck = eventually("the held patch is stuck", || {
        listed(&mut client, &patch).stuck.map(|stuck| stuck.error)
    });

    assert!(stuck.contains("already being carried"), "{stuck}");
}

#[test]
fn sigterm_with_a_stuck_patch_exits_zero() {
    let fixture = Fixture::new();
    let (_held, patch) = fixture.patch_held("held", &fixture.sleeps("held"));
    let mut daemon = fixture.serve();
    let mut client = fixture.connect();
    eventually("the held patch is stuck", || {
        listed(&mut client, &patch).stuck
    });

    daemon.signal("TERM");

    assert_eq!(daemon.exit_code(), Some(0), "{}", daemon.stderr());
}

#[test]
fn closed_and_paused_patches_are_listed_not_carried() {
    let fixture = Fixture::new();
    let closed = fixture.patch_closed("done");
    let paused = fixture.patch_cut_off("sleepy", &fixture.sleeps("sleepy"));
    fixture.pause(&paused);
    let (closed_log, paused_log) = (
        fixture.log_beside_conductor(&closed),
        fixture.log_beside_conductor(&paused),
    );
    let _ = fs::remove_file(fixture.marker("sleepy"));

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    assert_eq!(listed(&mut client, &closed).status, PatchStatus::Closed);
    assert_eq!(listed(&mut client, &paused).status, PatchStatus::Paused);
    assert_eq!(fixture.log_beside_conductor(&closed), closed_log);
    assert_eq!(fixture.log_beside_conductor(&paused), paused_log);
    assert!(!fixture.marker("sleepy").exists());
}

#[test]
fn unknown_method_is_method_not_found() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    client.initialize();

    let answer = client.raw(r#"{"jsonrpc":"2.0","id":9,"method":"patch.nonsense","params":{}}"#);

    assert_eq!(answer["error"]["code"], code::METHOD_NOT_FOUND, "{answer}");
    assert!(client.list().is_empty());
}

// qa (#224): edge cases beyond the acceptance tests.

impl Client {
    /// Writes `text` as one raw line and reads the line that answers it.
    fn raw(&mut self, text: &str) -> serde_json::Value {
        or_panic(writeln!(self.stream, "{text}"), "write raw line");
        let mut answer = String::new();
        or_panic(self.reader.read_line(&mut answer), "read answer");
        or_panic(serde_json::from_str(answer.trim_end()), "answer is JSON")
    }
}

impl Fixture {
    /// A patch whose one step is done and that waits on its ask, with no
    /// daemon serving it: one stopped there.
    fn patch_at_an_ask(&self, name: &str) -> String {
        self.with_patch_at_an_ask(name, |_, _| {})
    }

    /// A patch closed at its first ask, with no daemon serving it.
    fn patch_closed(&self, name: &str) -> String {
        self.with_patch_at_an_ask(name, |client, patch| {
            let close = PatchClose {
                patch: PatchId::from_uuid(or_panic(Uuid::parse_str(patch), "patch id")),
                resolution: Resolution::Done,
                cleanup: Cleanup::Keep,
                confirm: true,
            };
            match client.call(Method::PatchClose(close)) {
                Line::Response(_) => {}
                other => panic!("patch.close: {other:?}"),
            }
        })
    }

    /// Starts patch `name` on a step that passes, waits on its ask, does
    /// `then` with it and stops the daemon.
    fn with_patch_at_an_ask(&self, name: &str, then: impl FnOnce(&mut Client, &str)) -> String {
        let staging = self.staging(name);
        let mut daemon = self.serve_in(&staging);
        let mut client = self.connect_in(&staging);
        client.initialize();
        let patch = client.start(&self.repo, name, &Self::workflow("true"));
        eventually("the patch waits on an ask", || {
            (listed(&mut client, &patch).open_asks >= 1).then_some(())
        });
        then(&mut client, &patch);
        daemon.signal("TERM");
        assert_eq!(daemon.exit_code(), Some(0), "{}", daemon.stderr());
        self.move_in(&staging, &patch);
        patch
    }

    fn patch_dir(&self, dir: &str) -> PathBuf {
        let path = self.home.join("patches").join(dir);
        or_panic(fs::create_dir_all(&path), "patch dir");
        path
    }
}

#[test]
fn sigterm_with_a_patch_at_an_ask_exits_zero() {
    let fixture = Fixture::new();
    let patch = fixture.patch_at_an_ask("asking");
    let before = fixture.log_beside_conductor(&patch);
    let mut daemon = fixture.serve();
    let mut client = fixture.connect();
    let summary = listed(&mut client, &patch);
    assert!(summary.open_asks >= 1, "{summary:?}");
    assert!(summary.stuck.is_none(), "{summary:?}");

    daemon.signal("TERM");

    assert_eq!(daemon.exit_code(), Some(0), "{}", daemon.stderr());
    assert_eq!(fixture.log_beside_conductor(&patch), before);
}

#[test]
fn sigint_and_sighup_stop_it_too() {
    for signal in ["INT", "HUP"] {
        let fixture = Fixture::new();
        let patch = fixture.patch_before_its_step("a", &fixture.sleeps("a"));
        let _ = fs::remove_file(fixture.marker("a"));
        let mut daemon = fixture.serve();
        let pid = eventually("the step runs", || {
            fs::read_to_string(fixture.marker("a"))
                .ok()
                .filter(|p| !p.is_empty())
        });

        daemon.signal(signal);

        assert_eq!(daemon.exit_code(), Some(0), "{signal}: {}", daemon.stderr());
        assert!(!alive(pid.trim()), "{signal}: the step is still there");
        assert!(
            !fixture
                .log_types(&patch)
                .contains(&"PatchClosed".to_string())
        );
    }
}

#[test]
fn sigterm_kills_a_step_that_ignores_term() {
    let fixture = Fixture::new();
    let command = format!(
        "trap '' TERM; echo $$ > {}/stubborn.pid; while :; do sleep 0.1; done",
        fixture.root.display()
    );
    fixture.patch_before_its_step("stubborn", &command);
    let _ = fs::remove_file(fixture.marker("stubborn"));
    let mut daemon = fixture.serve();
    let pid = eventually("the step runs", || {
        fs::read_to_string(fixture.marker("stubborn"))
            .ok()
            .filter(|p| !p.is_empty())
    });

    daemon.signal("TERM");

    assert_eq!(daemon.exit_code(), Some(0), "{}", daemon.stderr());
    assert!(!alive(pid.trim()), "the step outlived the daemon");
}

#[test]
fn a_restarted_daemon_carries_the_patch_on() {
    let fixture = Fixture::new();
    let patch = fixture.patch_before_its_step("a", &fixture.sleeps("a"));
    let _ = fs::remove_file(fixture.marker("a"));
    let mut first = fixture.serve();
    eventually("the step runs", || {
        fixture.marker("a").exists().then_some(())
    });
    first.signal("TERM");
    assert_eq!(first.exit_code(), Some(0), "{}", first.stderr());

    let _second = fixture.serve();
    let mut client = fixture.connect();

    // As `patch.resume` after Ctrl-C: the cut-off run is recorded as exited
    // and the patch waits on its ask.
    let summary = eventually("the patch waits on an ask", || {
        let summary = listed(&mut client, &patch);
        (summary.open_asks >= 1).then_some(summary)
    });
    assert!(summary.stuck.is_none(), "{summary:?}");
    assert!(fixture.log_types(&patch).contains(&"RunExited".to_string()));
}

#[test]
fn a_dead_daemons_socket_is_replaced() {
    let fixture = Fixture::new();
    let mut first = fixture.serve();
    or_panic(first.child.kill(), "kill -9 the daemon");
    let _ = first.child.wait();
    assert!(fixture.home.join("patchbayd.sock").exists());

    let _second = fixture.serve();

    assert_eq!(
        fixture.connect().initialize().protocol_version,
        PROTOCOL_VERSION
    );
}

#[test]
fn a_stopped_daemon_leaves_no_socket() {
    let fixture = Fixture::new();
    let mut daemon = fixture.serve();

    daemon.signal("TERM");

    assert_eq!(daemon.exit_code(), Some(0), "{}", daemon.stderr());
    assert!(!fixture.home.join("patchbayd.sock").exists());
}

#[test]
fn a_carried_patch_is_listed_in_its_live_step() {
    let fixture = Fixture::new();
    let patch = fixture.patch_before_its_step("a", &fixture.sleeps("a"));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let summary = eventually("the run is live", || {
        let summary = listed(&mut client, &patch);
        (summary.run_state == Some(pb_proto::RunState::Live)).then_some(summary)
    });

    assert_eq!(
        summary.step.map(|step| step.to_string()).as_deref(),
        Some("test")
    );
    assert_eq!(summary.name, "a");
    assert!(summary.stuck.is_none());
}

#[test]
fn the_daemon_prints_no_step_output() {
    let fixture = Fixture::new();
    fixture.patch_before_its_step("loud", "echo shouting-into-the-void; echo to-err >&2");
    let out = fixture.root.join("serve.out");
    let errors = fixture.root.join("serve.err");
    let child = or_panic(
        fixture
            .command(&["serve"])
            .stdin(Stdio::null())
            .stdout(or_panic(File::create(&out), "stdout file"))
            .stderr(or_panic(File::create(&errors), "stderr file"))
            .spawn(),
        "serve did not run",
    );
    let daemon = Daemon { child, errors };
    let patch = fixture.patch_named("loud");
    eventually("the step is done", || {
        fixture
            .log_types(&patch)
            .contains(&"RunDone".to_string())
            .then_some(())
    });
    drop(daemon);

    let printed = fs::read_to_string(&out).unwrap_or_default();
    let errors = fs::read_to_string(fixture.root.join("serve.err")).unwrap_or_default();
    assert!(!printed.contains("shouting"), "{printed}");
    assert!(!errors.contains("to-err"), "{errors}");
}

#[test]
fn unreadable_patch_dirs_are_listed_stuck_and_others_are_ignored() {
    let fixture = Fixture::new();
    let fine = fixture.patch_at_an_ask("fine");
    let empty = "00000000-0000-4000-8000-000000000001";
    or_panic(
        fs::write(fixture.patch_dir(empty).join("log.jsonl"), ""),
        "empty log",
    );
    let no_log = "00000000-0000-4000-8000-000000000002";
    fixture.patch_dir(no_log);
    let garbage = "00000000-0000-4000-8000-000000000003";
    or_panic(
        fs::write(fixture.patch_dir(garbage).join("log.jsonl"), "not json\n"),
        "garbage log",
    );
    fixture.patch_dir("notes");
    or_panic(
        fs::write(fixture.home.join("patches").join("README"), "hi"),
        "a stray file",
    );
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patches = client.list();

    let mut ids: Vec<String> = patches.iter().map(|p| p.id.to_string()).collect();
    ids.sort();
    let mut expected = vec![
        fine.clone(),
        empty.to_string(),
        no_log.to_string(),
        garbage.to_string(),
    ];
    expected.sort();
    assert_eq!(ids, expected);
    for broken in [empty, no_log, garbage] {
        let summary = listed(&mut client, broken);
        assert!(summary.stuck.is_some(), "{summary:?}");
        assert!(summary.name.is_empty(), "{summary:?}");
    }
    assert!(listed(&mut client, &fine).stuck.is_none());
}

#[test]
fn a_dir_named_by_a_non_canonical_uuid_is_ignored() {
    let fixture = Fixture::new();
    // A uuid, but not as patchbayd names a patch's dir.
    fixture.patch_dir("0123456789abcdef0123456789abcdef");
    fixture.patch_dir("urn:uuid:01234567-89ab-cdef-0123-456789abcdef");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patches = client.list();

    assert!(patches.is_empty(), "{patches:?}");
}

#[test]
fn a_bad_line_gets_an_error_and_the_connection_goes_on() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let garbage = client.raw("this is not json");
    let unknown = client.raw(r#"{"jsonrpc":"2.0","id":41,"method":"patch.explode"}"#);
    let bad_params =
        client.raw(r#"{"jsonrpc":"2.0","id":42,"method":"initialize","params":{"nope":1}}"#);

    assert_eq!(garbage["error"]["code"], code::PARSE_ERROR, "{garbage}");
    assert!(garbage["id"].is_null(), "{garbage}");
    assert_eq!(unknown["id"], 41, "{unknown}");
    assert!(unknown["error"]["code"].is_i64(), "{unknown}");
    assert_eq!(bad_params["id"], 42, "{bad_params}");
    assert!(bad_params["error"]["code"].is_i64(), "{bad_params}");
    assert_eq!(client.initialize().protocol_version, PROTOCOL_VERSION);
    assert!(client.list().is_empty());
}

#[test]
fn an_incompatible_client_is_refused_and_can_retry() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let refused = client.raw(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"client":"old","protocol_version":"9.0.0"}}"#,
    );

    assert_eq!(refused["id"], 1, "{refused}");
    assert_eq!(
        refused["error"]["code"],
        code::VERSION_MISMATCH,
        "{refused}"
    );
    assert_eq!(client.initialize().protocol_version, PROTOCOL_VERSION);
}

#[test]
fn a_client_that_hangs_up_mid_request_harms_no_one() {
    let fixture = Fixture::new();
    let patch = fixture.patch_at_an_ask("kept");
    let _daemon = fixture.serve();
    for _ in 0..20 {
        let mut stream = or_panic(
            UnixStream::connect(fixture.home.join("patchbayd.sock")),
            "connect",
        );
        let _ = write!(stream, r#"{{"jsonrpc":"2.0","id":1,"method":"patch.li"#);
        drop(stream);
        let mut stream = or_panic(
            UnixStream::connect(fixture.home.join("patchbayd.sock")),
            "connect",
        );
        let _ = writeln!(
            stream,
            r#"{{"jsonrpc":"2.0","id":1,"method":"patch.list"}}"#
        );
        drop(stream);
    }

    let mut client = fixture.connect();

    assert!(listed(&mut client, &patch).stuck.is_none());
}

#[test]
fn many_clients_list_at_once() {
    let fixture = Fixture::new();
    let patch = fixture.patch_at_an_ask("shared");
    let _daemon = fixture.serve();
    let mut clients: Vec<Client> = (0..8).map(|_| fixture.connect()).collect();

    let found = thread::scope(|scope| {
        let handles: Vec<_> = clients
            .iter_mut()
            .map(|client| {
                scope.spawn(|| {
                    client.initialize();
                    client.list().len()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap_or_default())
            .collect::<Vec<_>>()
    });

    assert_eq!(found, vec![1; 8]);
    assert!(listed(&mut clients[0], &patch).stuck.is_none());
}

#[test]
fn a_second_spelling_of_a_patch_id_never_makes_it_stuck() {
    let fixture = Fixture::new();
    // At an ask: its actor records nothing that would hide a stuck row.
    let patch = fixture.patch_at_an_ask("a");
    // The same id without hyphens: a stray dir, not a second patch.
    fixture.patch_dir(&patch.replace('-', ""));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    // Both actors have had time to take, or fail to take, the log's lock.
    thread::sleep(Duration::from_millis(500));

    let patches = client.list();

    assert_eq!(patches.len(), 1, "{patches:?}");
    assert!(listed(&mut client, &patch).stuck.is_none(), "{patches:?}");
}

#[test]
fn a_log_with_a_torn_last_line_is_carried_like_resume_does() {
    let fixture = Fixture::new();
    let patch = fixture.patch_before_its_step("torn", &fixture.sleeps("torn"));
    let _ = fs::remove_file(fixture.marker("torn"));
    let mut file = or_panic(
        fs::OpenOptions::new()
            .append(true)
            .open(fixture.log_path(&patch)),
        "open log",
    );
    or_panic(file.write_all(b"{\"type\":\"RunSta"), "torn line");
    drop(file);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    eventually("the step runs", || {
        fixture.marker("torn").exists().then_some(())
    });
    assert!(listed(&mut client, &patch).stuck.is_none());
}

// resolve (#224): findings from qa and inspect.

#[test]
fn a_stuck_patch_is_logged_on_stderr() {
    let fixture = Fixture::new();
    let (_held, patch) = fixture.patch_held("held", &fixture.sleeps("held"));
    let daemon = fixture.serve();

    let logged = eventually("the stuck patch is logged", || {
        let errors = daemon.stderr();
        errors.contains(&patch).then_some(errors)
    });

    assert!(logged.contains("already being carried"), "{logged}");
}

#[test]
fn an_unreadable_patch_is_logged_on_stderr() {
    let fixture = Fixture::new();
    let garbage = "00000000-0000-4000-8000-000000000003";
    or_panic(
        fs::write(fixture.patch_dir(garbage).join("log.jsonl"), "not json\n"),
        "garbage log",
    );
    let daemon = fixture.serve();

    let logged = eventually("the unreadable patch is logged", || {
        let errors = daemon.stderr();
        errors.contains(garbage).then_some(errors)
    });

    assert!(logged.contains("line 1"), "{logged}");
}

#[test]
fn a_log_being_written_by_another_patchbayd_is_listed_as_carried_there() {
    let fixture = Fixture::new();
    // Another process made the log and holds it, before its first line.
    let patch = "00000000-0000-4000-8000-000000000004";
    let log = or_panic(
        File::create(fixture.patch_dir(patch).join("log.jsonl")),
        "empty log",
    );
    or_panic(log.lock(), "lock the log");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let stuck = listed(&mut client, patch).stuck.map(|stuck| stuck.error);

    let stuck = stuck.unwrap_or_default();
    assert!(stuck.contains("already being carried"), "{stuck}");
}

#[test]
fn a_socket_path_too_long_is_a_clear_error() {
    let fixture = Fixture::new();
    let home = fixture.root.join("h".repeat(120));

    let output = or_panic(
        fixture
            .command(&["serve"])
            .env("PATCHBAY_HOME", &home)
            // A test never shows a real notification.
            .env("PATCHBAY_NOTIFY", "0")
            .env("PATCHBAY_EXIT_WITH", std::process::id().to_string())
            .stdin(Stdio::null())
            .output(),
        "serve did not run",
    );

    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{errors}");
    assert!(errors.contains("at most about 100 bytes"), "{errors}");
}

#[test]
fn a_signal_during_the_startup_scan_leaves_every_patch_resumable() {
    let fixture = Fixture::new();
    let names = ["s0", "s1", "s2", "s3", "s4", "s5"];
    let patches: Vec<String> = names
        .iter()
        .map(|name| {
            let patch = fixture.patch_before_its_step(name, &fixture.sleeps(name));
            let _ = fs::remove_file(fixture.marker(name));
            patch
        })
        .collect();
    let mut daemon = fixture.spawn_serve();
    let socket = fixture.home.join("patchbayd.sock");
    // The socket is bound before the scan: signal as soon as it appears.
    eventually("the socket appears", || socket.exists().then_some(()));

    daemon.signal("TERM");

    assert_eq!(daemon.exit_code(), Some(0), "{}", daemon.stderr());
    for name in names {
        if let Ok(pid) = fs::read_to_string(fixture.marker(name)) {
            assert!(!alive(pid.trim()), "{name}'s step outlived the daemon");
        }
    }
    for patch in &patches {
        let types = fixture.log_types(patch);
        assert!(!types.contains(&"PatchClosed".to_string()), "{types:?}");
    }
}

#[test]
fn an_uppercase_patch_dir_is_ignored() {
    let fixture = Fixture::new();
    let fine = fixture.patch_at_an_ask("fine");
    // The same patch's id in capitals: a second spelling, not a second patch.
    fixture.patch_dir(&fine.to_uppercase());
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patches = client.list();

    assert_eq!(patches.len(), 1, "{patches:?}");
    assert!(listed(&mut client, &fine).stuck.is_none());
}

#[test]
fn the_startup_scan_leaves_unreadable_logs_as_they_were_and_unlocked() {
    let fixture = Fixture::new();
    let no_log = "00000000-0000-4000-8000-000000000002";
    fixture.patch_dir(no_log);
    let garbage = "00000000-0000-4000-8000-000000000003";
    let garbage_log = fixture.patch_dir(garbage).join("log.jsonl");
    or_panic(fs::write(&garbage_log, "not json\n"), "garbage log");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patches = client.list();

    assert_eq!(patches.len(), 2, "{patches:?}");
    assert!(!fixture.patch_dir(no_log).join("log.jsonl").exists());
    assert_eq!(
        or_panic(fs::read_to_string(&garbage_log), "read"),
        "not json\n"
    );
    // The lock probe let go: another patchbayd could take this log.
    let file = or_panic(File::open(&garbage_log), "open");
    or_panic(file.try_lock(), "the scan still holds the log's lock");
}

// build (#243): `serve --detach` and the log file.

impl Fixture {
    fn log_file(&self) -> PathBuf {
        self.home.join("patchbayd.log")
    }

    /// The log file's lines, each parsed; one that isn't JSON fails the test.
    fn log_lines(&self) -> Vec<serde_json::Value> {
        fs::read_to_string(self.log_file())
            .unwrap_or_default()
            .lines()
            .map(|line| or_panic(serde_json::from_str(line), "a log line is JSON"))
            .collect()
    }

    fn detach(&self) -> Output {
        or_panic(
            self.command(&["serve", "--detach"])
                .stdin(Stdio::null())
                .output(),
            "serve --detach did not run",
        )
    }

    /// The pid in `patchbayd.lock`.
    fn locked_pid(&self) -> String {
        or_panic(
            fs::read_to_string(self.home.join("patchbayd.lock")),
            "patchbayd.lock",
        )
        .trim()
        .to_string()
    }
}

/// Kills the detached daemon whose pid is in the lock, however the test ends.
struct Detached(String);

impl Drop for Detached {
    fn drop(&mut self) {
        let _ = Command::new("kill").args(["-KILL", &self.0]).status();
    }
}

#[test]
fn detach_returns_once_the_socket_answers() {
    let fixture = Fixture::new();

    let output = fixture.detach();
    let _daemon = Detached(fixture.locked_pid());

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fixture.connect().initialize().protocol_version,
        PROTOCOL_VERSION
    );
    assert!(alive(&fixture.locked_pid()));
}

#[test]
fn detach_reports_a_second_daemon() {
    let fixture = Fixture::new();
    let first = fixture.serve();

    let second = fixture.detach();

    assert_eq!(second.status.code(), Some(1), "{second:?}");
    let message = String::from_utf8_lossy(&second.stderr).into_owned();
    assert!(message.contains("already running"), "{message}");
    assert!(message.contains(&first.pid().to_string()), "{message}");
}

#[test]
fn stuck_error_is_in_the_log_file() {
    let fixture = Fixture::new();
    let (_held, patch) = fixture.patch_held("held", &fixture.sleeps("held"));
    let _daemon = fixture.serve();

    let line = eventually("the stuck patch is in the log file", || {
        fixture
            .log_lines()
            .into_iter()
            .find(|line| line.to_string().contains("already being carried"))
    });

    assert_eq!(line["level"], "ERROR", "{line}");
    let spans = line["spans"].as_array().cloned().unwrap_or_default();
    assert!(
        spans
            .iter()
            .any(|span| span["name"] == "patch" && span["id"] == patch.as_str()),
        "{line}"
    );
}

#[test]
fn log_follows_patchbay_home() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();

    eventually("the log file exists", || {
        fixture.log_file().exists().then_some(())
    });

    fixture.log_lines();
    assert!(!fixture.login.join("Library/Logs").exists());
}

// qa (#243): edge cases of `serve --detach` and the log file.

/// The process group of `pid`, as `ps` sees it.
fn process_group(pid: &str) -> String {
    let output = or_panic(
        Command::new("ps").args(["-o", "pgid=", "-p", pid]).output(),
        "ps",
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn a_detached_daemon_leads_its_own_session() {
    let fixture = Fixture::new();

    let output = fixture.detach();
    let pid = fixture.locked_pid();
    let _daemon = Detached(pid.clone());

    assert!(output.status.success(), "{output:?}");
    // setsid makes it the leader of a new group, away from the terminal's.
    assert_eq!(process_group(&pid), pid);
}

#[test]
fn sigterm_stops_a_detached_daemon_and_removes_its_socket() {
    let fixture = Fixture::new();
    let output = fixture.detach();
    let pid = fixture.locked_pid();
    let _daemon = Detached(pid.clone());
    assert!(output.status.success(), "{output:?}");

    let _ = Command::new("kill").args(["-TERM", &pid]).status();

    eventually("the daemon ends", || (!alive(&pid)).then_some(()));
    assert!(!fixture.home.join("patchbayd.sock").exists());
}

#[test]
fn detach_replaces_a_killed_detached_daemon() {
    let fixture = Fixture::new();
    let first = fixture.detach();
    assert!(first.status.success(), "{first:?}");
    let first_pid = fixture.locked_pid();
    drop(Detached(first_pid.clone()));
    eventually("the first daemon is gone", || {
        (!alive(&first_pid)).then_some(())
    });

    let second = fixture.detach();
    let _daemon = Detached(fixture.locked_pid());

    assert!(second.status.success(), "{second:?}");
    assert_ne!(fixture.locked_pid(), first_pid);
    assert_eq!(
        fixture.connect().initialize().protocol_version,
        PROTOCOL_VERSION
    );
}

#[test]
fn of_two_detaches_at_once_exactly_one_serves() {
    let fixture = Fixture::new();
    let spawn = || {
        or_panic(
            fixture
                .command(&["serve", "--detach"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn(),
            "serve --detach did not run",
        )
    };
    let (a, b) = (spawn(), spawn());

    let outputs = [
        or_panic(a.wait_with_output(), "wait a"),
        or_panic(b.wait_with_output(), "wait b"),
    ];
    let _daemon = Detached(fixture.locked_pid());

    let served = outputs.iter().filter(|o| o.status.success()).count();
    assert_eq!(served, 1, "{outputs:?}");
    let loser = outputs.iter().find(|o| !o.status.success());
    let loser = or_panic(loser.ok_or("no loser"), "loser");
    assert_eq!(loser.status.code(), Some(1), "{loser:?}");
    let message = String::from_utf8_lossy(&loser.stderr).into_owned();
    assert!(message.contains("already running"), "{message}");
    assert!(message.contains(&fixture.locked_pid()), "{message}");
}

#[test]
fn detach_reports_a_daemon_that_cannot_start() {
    let fixture = Fixture::new();
    // PATCHBAY_HOME names a file: neither the log nor the socket can live there.
    or_panic(fs::write(&fixture.home, "not a dir"), "home file");

    let started = Instant::now();
    let output = fixture.detach();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let message = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(message.starts_with("error: "), "{message}");
    assert!(message.contains("couldn't"), "{message}");
    // It said why, it didn't time out.
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_detached_daemon_logs_a_stuck_patch_to_the_file_only() {
    let fixture = Fixture::new();
    let (_held, patch) = fixture.patch_held("held", &fixture.sleeps("held"));

    let output = fixture.detach();
    let _daemon = Detached(fixture.locked_pid());

    assert!(output.status.success(), "{output:?}");
    let line = eventually("the stuck patch is in the log file", || {
        fixture
            .log_lines()
            .into_iter()
            .find(|line| line.to_string().contains("already being carried"))
    });
    assert_eq!(line["level"], "ERROR", "{line}");
    assert!(line.to_string().contains(&patch), "{line}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn the_log_file_is_the_owners_alone() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();

    eventually("the log file exists", || {
        fixture.log_file().exists().then_some(())
    });

    let mode = or_panic(fs::metadata(fixture.log_file()), "log metadata")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_restarted_daemon_appends_to_its_log() {
    let fixture = Fixture::new();
    let (_held, _patch) = fixture.patch_held("held", &fixture.sleeps("held"));
    let stuck = |fixture: &Fixture| {
        fixture
            .log_lines()
            .iter()
            .filter(|line| line.to_string().contains("already being carried"))
            .count()
    };
    let first = fixture.serve();
    eventually("the first daemon logs", || {
        (stuck(&fixture) == 1).then_some(())
    });
    first.signal("TERM");
    drop(first);

    let _second = fixture.serve();

    eventually("the second daemon logs too", || {
        (stuck(&fixture) == 2).then_some(())
    });
}

#[test]
fn a_login_shell_warning_is_logged_in_its_patch() {
    let fixture = Fixture::new();
    let patch = fixture.patch_before_its_step("a", &fixture.sleeps("a"));

    let _daemon = {
        let errors = fixture.root.join("serve.err");
        let child = or_panic(
            fixture
                .command(&["serve"])
                .env("SHELL", fixture.root.join("no-such-shell"))
                .env("PATCHBAY_CLAUDE", common::stand_in_claude(&fixture.root))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(or_panic(File::create(&errors), "stderr file"))
                .spawn(),
            "serve did not run",
        );
        Daemon { child, errors }
    };

    let line = eventually("the warning is in the log file", || {
        fixture
            .log_lines()
            .into_iter()
            .find(|line| line.to_string().contains("login shell"))
    });
    assert_eq!(line["level"], "WARN", "{line}");
    let spans = line["spans"].as_array().cloned().unwrap_or_default();
    assert!(
        spans
            .iter()
            .any(|span| span["name"] == "patch" && span["id"] == patch.as_str()),
        "{line}"
    );
}

#[test]
fn a_daemon_that_cannot_start_says_why_in_its_log() {
    let fixture = Fixture::new();
    let _first = fixture.serve();

    let second = fixture.detach();

    assert_eq!(second.status.code(), Some(1), "{second:?}");
    // The plan: run's error goes through `tracing` too, so a person who only
    // has the log (a daemon #227 spawned) can read why it didn't start.
    let line = eventually("the start-up error is in the log file", || {
        fixture
            .log_lines()
            .into_iter()
            .find(|line| line.to_string().contains("already running"))
    });
    assert_eq!(line["level"], "ERROR", "{line}");
}

#[test]
fn a_warning_in_a_run_is_logged_in_its_patch_then_its_run() {
    let fixture = Fixture::new();
    // A link where the handoffs' folder goes: the run warns it can't write one.
    let patch = fixture.patch_before_its_step("a", "ln -s /tmp .patchbay");

    let _daemon = {
        let errors = fixture.root.join("serve.err");
        let child = or_panic(
            fixture
                .command(&["serve"])
                .env("SHELL", "/bin/sh")
                .env("PATCHBAY_CLAUDE", common::stand_in_claude(&fixture.root))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(or_panic(File::create(&errors), "stderr file"))
                .spawn(),
            "serve did not run",
        );
        Daemon { child, errors }
    };

    let line = eventually("the run's warning is in the log file", || {
        fixture
            .log_lines()
            .into_iter()
            .find(|line| line.to_string().contains("is a symlink"))
    });
    let spans = line["spans"].as_array().cloned().unwrap_or_default();
    let names: Vec<_> = spans.iter().map(|span| span["name"].clone()).collect();
    assert_eq!(names, ["patch", "run"], "{line}");
    assert_eq!(spans[0]["id"], patch.as_str(), "{line}");
    assert!(
        spans[1]["key"].as_str().is_some_and(|key| !key.is_empty()),
        "{line}"
    );
}

// qa (#243, recheck)

#[test]
fn a_second_foreground_daemon_says_why_once() {
    let fixture = Fixture::new();
    let first = fixture.serve();

    let second = or_panic(
        fixture.command(&["serve"]).stdin(Stdio::null()).output(),
        "second serve",
    );

    assert_eq!(second.status.code(), Some(1), "{second:?}");
    let message = String::from_utf8_lossy(&second.stderr).into_owned();
    let lines: Vec<_> = message.lines().collect();
    assert_eq!(lines.len(), 1, "{message}");
    assert!(
        lines[0].starts_with(&format!(
            "error: patchbayd is already running (pid {}); lock ",
            first.pid()
        )),
        "{message}"
    );
}

#[test]
fn a_second_detached_daemon_says_why_once() {
    let fixture = Fixture::new();
    let first = fixture.serve();

    let second = fixture.detach();

    assert_eq!(second.status.code(), Some(1), "{second:?}");
    let message = String::from_utf8_lossy(&second.stderr).into_owned();
    let lines: Vec<_> = message.lines().collect();
    assert_eq!(lines.len(), 1, "{message}");
    assert!(
        lines[0].starts_with(&format!(
            "error: patchbayd is already running (pid {}); lock ",
            first.pid()
        )),
        "{message}"
    );
}

#[test]
fn a_foreground_daemon_without_a_log_says_why_once() {
    let fixture = Fixture::new();
    or_panic(fs::write(&fixture.home, "not a dir"), "home file");

    let output = or_panic(
        fixture.command(&["serve"]).stdin(Stdio::null()).output(),
        "serve did not run",
    );

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let message = String::from_utf8_lossy(&output.stderr).into_owned();
    let lines: Vec<_> = message.lines().collect();
    assert_eq!(lines.len(), 1, "{message}");
    assert!(lines[0].starts_with("error: couldn't "), "{message}");
}

#[test]
fn a_lock_left_by_a_dead_daemon_is_taken_and_rewritten() {
    let fixture = Fixture::new();
    or_panic(fs::create_dir_all(&fixture.home), "home dir");
    // A crashed daemon leaves its pid behind; the lock itself is free.
    or_panic(
        fs::write(fixture.home.join("patchbayd.lock"), "999999"),
        "stale lock",
    );

    let output = fixture.detach();
    let _daemon = Detached(fixture.locked_pid());

    assert!(output.status.success(), "{output:?}");
    assert_ne!(fixture.locked_pid(), "999999");
    assert!(alive(&fixture.locked_pid()));
}

// resolve (#246): no test leaves a daemon behind, however it ends.

/// Whether `pid` still runs: a zombie, killed but not yet reaped, doesn't.
fn running(pid: &str) -> bool {
    let output = or_panic(
        Command::new("ps").args(["-o", "stat=", "-p", pid]).output(),
        "ps",
    );
    let stat = String::from_utf8_lossy(&output.stdout).trim().to_string();
    !stat.is_empty() && !stat.starts_with('Z')
}

#[test]
fn a_detached_daemon_ends_with_a_test_that_never_guards_it() {
    let pid = {
        let fixture = Fixture::new();
        let output = fixture.detach();
        assert!(output.status.success(), "{output:?}");
        fixture.locked_pid()
    };

    eventually("the detached daemon ends", || {
        (!running(&pid)).then_some(())
    });
}

#[test]
fn a_detached_daemon_ends_with_a_test_that_panics_before_its_guard() {
    let mut pid = String::new();
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let fixture = Fixture::new();
        let output = fixture.detach();
        assert!(output.status.success(), "{output:?}");
        pid = fixture.locked_pid();
        panic!("the test fails before it guards its daemon");
    }));

    assert!(ended.is_err());
    eventually("the detached daemon ends", || {
        (!running(&pid)).then_some(())
    });
}

/// A `sleep` child standing in for the test process the daemon watches.
fn watched() -> Child {
    or_panic(
        Command::new("sleep").arg("300").spawn(),
        "sleep did not run",
    )
}

#[test]
fn a_daemon_exits_when_the_process_it_watches_ends() {
    let fixture = Fixture::new();
    let mut watched = watched();
    let errors = fixture.root.join("watch.err");
    let child = or_panic(
        fixture
            .command(&["serve"])
            .env("PATCHBAY_EXIT_WITH", watched.id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(or_panic(File::create(&errors), "stderr file"))
            .spawn(),
        "serve did not run",
    );
    let mut daemon = Daemon { child, errors };
    let socket = fixture.home.join("patchbayd.sock");
    eventually("the socket answers", || {
        UnixStream::connect(&socket).ok().map(drop)
    });

    or_panic(watched.kill(), "kill sleep");
    or_panic(watched.wait(), "wait sleep");

    eventually("the daemon exits after the process it watches", || {
        or_panic(daemon.child.try_wait(), "wait")
    });
    assert!(UnixStream::connect(&socket).is_err());
}

#[test]
fn a_daemon_without_the_knob_keeps_running() {
    let fixture = Fixture::new();
    let mut command = fixture.command(&["serve"]);
    command.env_remove("PATCHBAY_EXIT_WITH");
    let errors = fixture.root.join("keep.err");
    let child = or_panic(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(or_panic(File::create(&errors), "stderr file"))
            .spawn(),
        "serve did not run",
    );
    let daemon = Daemon { child, errors };
    let socket = fixture.home.join("patchbayd.sock");
    eventually("the socket answers", || {
        UnixStream::connect(&socket).ok().map(drop)
    });

    thread::sleep(Duration::from_secs(2));

    assert!(UnixStream::connect(&socket).is_ok(), "{}", daemon.stderr());
}

#[test]
fn a_knob_that_names_no_process_stops_startup() {
    for value in ["abc", "0", "-1"] {
        let fixture = Fixture::new();
        let output = or_panic(
            fixture
                .command(&["serve"])
                .env("PATCHBAY_EXIT_WITH", value)
                .stdin(Stdio::null())
                .output(),
            "serve did not run",
        );

        assert!(!output.status.success(), "{value:?} started a daemon");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("PATCHBAY_EXIT_WITH"), "{value:?}: {stderr}");
        assert!(!fixture.home.join("patchbayd.sock").exists(), "{value:?}");
    }
}

// #250: `patchbay` starts and answers patches; `serve` is the daemon's only command.

#[test]
fn patchbayd_has_no_start_or_resume() {
    let fixture = Fixture::new();

    for command in ["start", "resume"] {
        let output = or_panic(
            fixture
                .command(&[command, "anything"])
                .stdin(Stdio::null())
                .output(),
            "patchbayd did not run",
        );
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{command}: {errors}");
        assert!(errors.contains("unrecognized subcommand"), "{errors}");
    }
    let help = or_panic(fixture.command(&["--help"]).output(), "patchbayd --help");
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("serve"), "{help}");
    assert!(
        !help.contains("start") && !help.contains("resume"),
        "{help}"
    );
    assert!(!fixture.home.join("patches").exists());
}
