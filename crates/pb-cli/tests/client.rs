//! `patchbay start / status / asks / answer / pause / resume` (#227): the
//! real `patchbay` driving a real `patchbayd` it spawns on a temp
//! `PATCHBAY_HOME`. Each fixture ends the daemon it started.

use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

/// One shell step `work` with no edges: its run ends with `fail` (a success
/// end only finishes the phase) and a `next` ask opens.
fn shell_flow(command: &str) -> String {
    format!(
        "name = \"Check\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = '''{command}\nexit 1'''\n"
    )
}

/// A temp dir holding `repo/` (a git repo with one commit and its workflows),
/// `home/` (the `PATCHBAY_HOME`) and `login/` (the `HOME` the daemon sees).
/// Short paths: a socket's path is at most 104 bytes on macOS.
struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        the_daemon_is_built();
        let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
        let root = or_panic(tmp.path().canonicalize(), "canonical temp dir");
        let (repo, home) = (root.join("repo"), root.join("home"));
        or_panic(fs::create_dir(&repo), "repo dir");
        or_panic(fs::create_dir(root.join("login")), "login dir");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        or_panic(
            fs::create_dir_all(repo.join(".patchbay/workflows")),
            "workflows dir",
        );
        // A session answers at once, so a started session finishes with no ask.
        let claude = root.join("claude");
        // Its hooks say the reply, and its transcript that the turn is over; a
        // run's `claude` then ends, the Conductor stays.
        let fake = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = --version ]; then echo '2.1.296 (Claude Code)'; exit 0; fi\n\
             echo '{{\"last_assistant_message\":\"Added the flag.\",\"transcript_path\":\"{transcript}\"}}' | '{patchbay}' hook stop\n\
             perl -MPOSIX -MTime::HiRes=time -e '$t = time; printf \"{{\\\"type\\\":\\\"system\\\",\\\"subtype\\\":\\\"stop_hook_summary\\\",\\\"timestamp\\\":\\\"%s.%03dZ\\\"}}\\n\", strftime(\"%Y-%m-%dT%H:%M:%S\", gmtime $t), ($t - int $t) * 1000' >> '{transcript}'\n\
             for a in \"$@\"; do [ \"$a\" = --append-system-prompt ] && exec cat > /dev/null; done\n\
             echo '{{}}' | '{patchbay}' hook session-end\n",
            patchbay = env!("CARGO_BIN_EXE_patchbay"),
            transcript = root.join("transcript.jsonl").display()
        );
        or_panic(fs::write(&claude, fake), "fake claude");
        or_panic(
            fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)),
            "fake claude mode",
        );
        Self {
            _tmp: tmp,
            root,
            repo,
            home,
        }
    }

    fn socket(&self) -> PathBuf {
        self.home.join("patchbayd.sock")
    }

    /// Writes `<repo>/.patchbay/workflows/<name>.toml` and returns its path.
    fn workflow(&self, name: &str, command: &str) -> PathBuf {
        let path = self
            .repo
            .join(".patchbay/workflows")
            .join(format!("{name}.toml"));
        or_panic(fs::write(&path, shell_flow(command)), "workflow file");
        path
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_patchbay"));
        command
            .args(args)
            .current_dir(&self.repo)
            .env("PATCHBAY_HOME", &self.home)
            // A test never shows a real notification.
            .env("PATCHBAY_NOTIFY", "0")
            .env("PATCHBAY_EXIT_WITH", std::process::id().to_string())
            .env("HOME", self.root.join("login"))
            .env("SHELL", "/bin/sh")
            .env_remove("PATCHBAY_SOCKET")
            .env_remove("PATCHBAY_CONDUCTOR")
            .env_remove("PATCHBAY_MAIN_CONDUCTOR")
            .env("PATCHBAY_TERM_AFTER_MS", "300")
            .env("PATCHBAY_KILL_AFTER_MS", "300")
            .env("PATCHBAY_CLAUDE", self.root.join("claude"));
        command
    }

    /// `patchbay args` with no stdin.
    fn run(&self, args: &[&str]) -> Output {
        or_panic(
            self.command(args).stdin(Stdio::null()).output(),
            "patchbay did not run",
        )
    }

    /// `patchbay args`, which must exit 0; its stdout.
    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {}", stderr(&output));
        stdout(&output)
    }

    /// Starts `command` as a shell flow named `name`; the patch's id.
    fn start(&self, name: &str, command: &str) -> String {
        let flow = self.workflow(name, command);
        let flow = flow.to_str().unwrap_or_default();
        self.ok(&["start", flow, name, "--name", name])
            .trim()
            .to_string()
    }

    /// One JSON-RPC call straight to the daemon; its `result`.
    fn rpc(&self, method: &str) -> Value {
        let mut stream = or_panic(UnixStream::connect(self.socket()), "connect");
        or_panic(
            stream.set_read_timeout(Some(Duration::from_secs(30))),
            "read timeout",
        );
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method});
        or_panic(writeln!(stream, "{request}"), "write request");
        let mut text = String::new();
        or_panic(BufReader::new(stream).read_line(&mut text), "read response");
        let response: Value = or_panic(serde_json::from_str(&text), "a JSON response");
        response["result"].clone()
    }

    /// The patches `patch.list` gives.
    fn patches(&self) -> Vec<Value> {
        self.rpc("patch.list")["patches"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// The patch's summary in `patch.list`.
    fn listed(&self, id: &str) -> Value {
        self.patches()
            .into_iter()
            .find(|patch| patch["id"] == id)
            .unwrap_or_else(|| panic!("patch {id} not listed"))
    }

    /// The patch's open ask, once it has one.
    fn ask_of(&self, patch: &str) -> String {
        eventually("the patch has an open ask", || {
            self.open_asks()
                .into_iter()
                .find(|ask| ask["patch"] == patch)
                .map(|ask| ask["id"].as_str().unwrap_or_default().to_string())
        })
    }

    fn open_asks(&self) -> Vec<Value> {
        self.rpc("ask.list")["asks"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn log(&self, patch: &str) -> Vec<Value> {
        let path = self.home.join("patches").join(patch).join("log.jsonl");
        let text = or_panic(fs::read_to_string(path), "log.jsonl");
        text.lines()
            .map(|line| or_panic(serde_json::from_str(line), "a JSON line"))
            .collect()
    }

    fn events(&self, patch: &str, kind: &str) -> Vec<Value> {
        self.log(patch)
            .into_iter()
            .filter(|event| event["type"] == kind)
            .collect()
    }

    /// The pid in the daemon's lock, if one is held.
    fn daemon_pid(&self) -> Option<String> {
        let lock = fs::read_to_string(self.home.join("patchbayd.lock")).ok()?;
        let pid = lock.trim();
        (!pid.is_empty()).then(|| pid.to_string())
    }
}

/// Ends the daemon the fixture's `patchbay` spawned; detached, so no test reaps it.
impl Drop for Fixture {
    fn drop(&mut self) {
        let Some(pid) = self.daemon_pid() else { return };
        // The pid may be stale and reused: kill only a patchbayd.
        let command = Command::new("ps")
            .args(["-o", "command=", "-p", &pid])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        if command.contains("patchbayd") {
            let _ = Command::new("kill").args(["-KILL", &pid]).status();
        }
    }
}

/// `patchbayd` is another package's binary, which `patchbay` looks for beside
/// itself. A test never builds it: a build here would replace the binary other
/// crates' tests are running. `just test` builds it, and `just test-touched` builds it first.
fn the_daemon_is_built() {
    let beside = Path::new(env!("CARGO_BIN_EXE_patchbay")).with_file_name("patchbayd");
    assert!(
        beside.is_file(),
        "no {}: build it first with `cargo build -p pb-daemon --bin patchbayd` (`just test-touched` does)",
        beside.display()
    );
}

/// A `patchbay` on a pseudo-terminal (through `script`), for what only asks a
/// person; its output arrives as it is written.
struct Pty {
    child: Child,
    output: Receiver<Vec<u8>>,
    seen: String,
}

impl Pty {
    fn spawn(fixture: &Fixture, args: &[&str]) -> Self {
        let mut script = Command::new("script");
        if cfg!(target_os = "linux") {
            // util-linux `script` takes the command as one shell string.
            let line = std::iter::once(env!("CARGO_BIN_EXE_patchbay"))
                .chain(args.iter().copied())
                .map(|arg| format!("'{}'", arg.replace('\'', r"'\''")))
                .collect::<Vec<_>>()
                .join(" ");
            script.args(["-q", "-e", "-c", &line, "/dev/null"]);
        } else {
            script.args(["-q", "/dev/null", env!("CARGO_BIN_EXE_patchbay")]);
            script.args(args);
        }
        let command = fixture.command(args);
        script.current_dir(&fixture.repo);
        for (name, value) in command.get_envs() {
            match value {
                Some(value) => script.env(name, value),
                None => script.env_remove(name),
            };
        }
        let mut child = or_panic(
            script
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn(),
            "script did not run",
        );
        let mut out = or_panic(child.stdout.take().ok_or("no stdout"), "stdout");
        let (send, output) = mpsc::channel();
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(read) = out.read(&mut buffer) {
                if read == 0 || send.send(buffer[..read].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            output,
            seen: String::new(),
        }
    }

    /// Reads until `text` has been printed; everything printed so far.
    fn wait_for(&mut self, text: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.seen.contains(text) {
            let left = deadline.saturating_duration_since(Instant::now());
            let chunk = self
                .output
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("never printed {text:?}; got {:?}", self.seen));
            self.seen.push_str(&String::from_utf8_lossy(&chunk));
        }
        self.seen.clone()
    }

    fn type_line(&mut self, line: &str) {
        let stdin = or_panic(self.child.stdin.as_mut().ok_or("no stdin"), "stdin");
        or_panic(writeln!(stdin, "{line}"), "type a line");
    }

    /// Everything printed until the command ends.
    fn finish(mut self) -> String {
        drop(self.child.stdin.take());
        while let Ok(chunk) = self.output.recv_timeout(Duration::from_secs(30)) {
            self.seen.push_str(&String::from_utf8_lossy(&chunk));
        }
        let _ = self.child.wait();
        self.seen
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

fn or_panic<T, E: std::fmt::Debug>(result: Result<T, E>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error:?}"),
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Patchbay Test",
            "-c",
            "user.email=test@patchbay.invisible",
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

#[test]
fn start_spawns_the_daemon_when_missing() {
    let fixture = Fixture::new();
    assert!(!fixture.socket().exists());
    let flow = fixture.workflow("check", "true");

    let output = fixture.run(&["start", flow.to_str().unwrap_or_default(), "check"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(fixture.socket().exists());
    let pid = fixture.daemon_pid().unwrap_or_default();
    assert!(alive(&pid), "no daemon with pid {pid:?}");
    let command = or_panic(
        Command::new("ps")
            .args(["-o", "command=", "-p", &pid])
            .output(),
        "ps",
    );
    assert!(
        stdout(&command).contains("patchbayd"),
        "{}",
        stdout(&command)
    );
}

#[test]
fn start_prints_the_patch_id() {
    let fixture = Fixture::new();
    let flow = fixture.workflow("check", "true");

    let printed = fixture.ok(&["start", flow.to_str().unwrap_or_default(), "check"]);

    let id = printed.trim();
    assert_eq!(id.len(), 36, "{printed:?}");
    assert!(fixture.patches().iter().any(|patch| patch["id"] == id));
}

#[test]
fn start_with_only_a_prompt_starts_a_session() {
    let fixture = Fixture::new();

    let printed = fixture.ok(&["start", "add a --json flag"]);

    let id = printed.trim();
    assert_eq!(id.len(), 36, "{printed:?}");
    let patches = fixture.patches();
    let patch = patches.iter().find(|patch| patch["id"] == id);
    assert_eq!(
        patch.map(|patch| patch["brief"].clone()),
        Some("add a --json flag".into()),
        "{patches:?}"
    );
}

#[test]
fn answer_line_reaches_the_daemon() {
    let fixture = Fixture::new();
    let patch = fixture.start("check", "true");
    fixture.ask_of(&patch);

    let output = fixture.run(&["answer", "check", "continue"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let answered = fixture.events(&patch, "Answered");
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert_eq!(answered[0]["by"]["kind"], "person");
    assert_eq!(answered[0]["via"], "cli");
}

#[test]
fn answer_to_a_closed_ask_says_so() {
    let fixture = Fixture::new();
    let patch = fixture.start("check", "true");
    let ask = fixture.ask_of(&patch);
    fixture.ok(&["answer", &ask, "continue"]);

    let output = fixture.run(&["answer", &ask, "continue"]);

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stderr(&output).contains("closed"), "{}", stderr(&output));
    assert_eq!(fixture.events(&patch, "Answered").len(), 1);
}

#[test]
fn close_with_unfinished_work_asks_before_deleting() {
    let fixture = Fixture::new();
    let patch = fixture.start("dirty", "echo hi > dirty.txt");
    let ask = fixture.ask_of(&patch);
    let workdir = PathBuf::from(
        fixture.listed(&patch)["workdir"]
            .as_str()
            .unwrap_or_default(),
    );

    let mut pty = Pty::spawn(
        &fixture,
        &["answer", "dirty", "close", "dropped", "delete", "--", "x"],
    );
    let shown = pty.wait_for("delete anyway? [y/N]");
    assert!(shown.contains("dirty.txt"), "{shown:?}");
    pty.type_line("n");
    // Its stdin stays open until it answers, or `script` ends it early.
    pty.wait_for("not closed");
    pty.finish();

    assert!(workdir.exists());
    assert!(fixture.events(&patch, "Answered").is_empty());
    assert!(fixture.open_asks().iter().any(|open| open["id"] == ask));

    let mut pty = Pty::spawn(
        &fixture,
        &["answer", "dirty", "close", "dropped", "delete", "--", "x"],
    );
    pty.wait_for("delete anyway? [y/N]");
    pty.type_line("y");
    pty.wait_for("answered");
    pty.finish();

    eventually("the patch closes", || {
        (fixture.listed(&patch)["status"] == "closed").then_some(())
    });
    eventually("the workdir is gone", || (!workdir.exists()).then_some(()));
}

#[test]
fn close_with_delete_off_a_terminal_needs_yes() {
    let fixture = Fixture::new();
    let patch = fixture.start("dirty", "echo hi > dirty.txt");
    fixture.ask_of(&patch);
    let workdir = PathBuf::from(
        fixture.listed(&patch)["workdir"]
            .as_str()
            .unwrap_or_default(),
    );

    let output = fixture.run(&["answer", "dirty", "close", "dropped", "delete", "--", "x"]);

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stderr(&output).contains("--yes"), "{}", stderr(&output));
    assert!(workdir.exists());

    let output = fixture.run(&[
        "answer", "--yes", "dirty", "close", "dropped", "delete", "--", "x",
    ]);

    assert!(output.status.success(), "{}", stderr(&output));
    eventually("the workdir is gone", || (!workdir.exists()).then_some(()));
}

/// Answers `initialize` with another daemon version and every other call with
/// an empty list.
fn fake_daemon(socket: &Path) -> thread::JoinHandle<()> {
    fake_daemon_of(socket, "0.0.0-other")
}

/// `fake_daemon` reporting `version`.
fn fake_daemon_of(socket: &Path, version: &'static str) -> thread::JoinHandle<()> {
    let listener = or_panic(UnixListener::bind(socket), "bind the fake daemon");
    thread::spawn(move || {
        while let Ok((stream, _)) = listener.accept() {
            let mut writer = or_panic(stream.try_clone(), "clone");
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let request: Value = or_panic(serde_json::from_str(&line), "a request");
                let result = if request["method"] == "initialize" {
                    json!({"daemon_version": version,
                           "protocol_version": request["params"]["protocol_version"]})
                } else {
                    json!({"patches": [], "asks": []})
                };
                let response = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
                if writeln!(writer, "{response}").is_err() {
                    break;
                }
            }
        }
    })
}

#[test]
fn cli_warns_when_the_daemon_is_another_version() {
    let fixture = Fixture::new();
    or_panic(fs::create_dir_all(&fixture.home), "home dir");
    let _fake = fake_daemon(&fixture.socket());

    let output = fixture.run(&["status"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let warning = stderr(&output);
    assert!(warning.contains("0.0.0-other"), "{warning}");
    assert!(warning.contains("patchbay daemon restart"), "{warning}");
}

#[test]
fn status_warns_when_the_daemon_is_another_build() {
    let fixture = Fixture::new();
    or_panic(fs::create_dir_all(&fixture.home), "home dir");
    let _fake = fake_daemon_of(&fixture.socket(), "0.0.0 (abc1234)");
    let mine = format!(
        "{} ({})",
        env!("CARGO_PKG_VERSION"),
        option_env!("PATCHBAY_BUILD").unwrap_or("dev")
    );

    let output = fixture.run(&["status"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let warning = stderr(&output);
    assert_eq!(warning.lines().count(), 1, "{warning}");
    assert!(
        warning.contains(&format!("the daemon is 0.0.0 (abc1234), this is {mine};")),
        "{warning}"
    );
    assert!(warning.contains("patchbay daemon restart"), "{warning}");
}

#[test]
fn tests_never_reach_the_socket_in_their_environment() {
    let fixture = Fixture::new();
    let decoy_path = fixture.root.join("decoy.sock");
    let decoy = or_panic(UnixListener::bind(&decoy_path), "bind the decoy");
    or_panic(decoy.set_nonblocking(true), "nonblocking");

    let output = or_panic(
        fixture
            .command(&["status"])
            .env("PATCHBAY_SOCKET", &decoy_path)
            .stdin(Stdio::null())
            .output(),
        "patchbay did not run",
    );

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(decoy.accept().is_err(), "the decoy got a connection");
    assert!(fixture.socket().exists());
}

#[test]
fn answer_names_an_ask_by_its_patch() {
    let fixture = Fixture::new();
    let patch = fixture.start("lint-fix", "true");
    fixture.ask_of(&patch);
    fixture.start("other", "true");

    let output = fixture.run(&["answer", "lint-fix", "continue"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(fixture.events(&patch, "Answered").len(), 1);
}

#[test]
fn ambiguous_ask_prefix_lists_the_matches() {
    let fixture = Fixture::new();
    // Ask ids start with one of 16 digits: 17 patches share one for sure.
    // One at a time: starts racing each other can strand a patch (#259).
    let (patches, asks): (Vec<String>, Vec<String>) = (0..17)
        .map(|n| {
            let patch = fixture.start(&format!("p{n}"), "true");
            let ask = fixture.ask_of(&patch);
            (patch, ask)
        })
        .unzip();
    let first = asks
        .iter()
        .map(|ask| &ask[..1])
        .find(|first| asks.iter().filter(|ask| ask.starts_with(*first)).count() > 1)
        .unwrap_or_default()
        .to_string();
    let matching: Vec<&String> = asks.iter().filter(|ask| ask.starts_with(&first)).collect();

    let output = fixture.run(&["answer", &first, "continue"]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    for ask in matching {
        assert!(
            stderr(&output).contains(ask.as_str()),
            "{}",
            stderr(&output)
        );
    }
    assert!(
        patches
            .iter()
            .all(|p| fixture.events(p, "Answered").is_empty())
    );
}

#[test]
fn follow_up_sends_the_named_workflows_text() {
    let fixture = Fixture::new();
    let patch = fixture.start("check", "true");
    let ask = fixture.ask_of(&patch);
    fixture.workflow("lint", "echo from-lint");

    let output = fixture.run(&["answer", &ask, "followup", "lint"]);

    assert!(output.status.success(), "{}", stderr(&output));
    eventually("a second phase starts", || {
        (fixture.events(&patch, "PhaseStarted").len() == 2).then_some(())
    });
    let phases = fixture.events(&patch, "PhaseStarted");
    assert!(phases[1].to_string().contains("from-lint"), "{}", phases[1]);
}

/// Starts a session on the fake `claude`; the patch finishes with no ask.
fn finished(fixture: &Fixture, name: &str) -> String {
    let patch = fixture
        .ok(&["start", "add a --json flag", "--name", name])
        .trim()
        .to_string();
    eventually("the patch finishes", || {
        (fixture.listed(&patch)["status"] == "finished").then_some(())
    });
    patch
}

#[test]
fn answer_on_a_finished_patch_continues_it() {
    let fixture = Fixture::new();
    let patch = finished(&fixture, "green");

    let output = fixture.run(&["answer", "green", "and", "the", "docs"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let answered = fixture.events(&patch, "Answered");
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert_eq!(answered[0]["action"]["kind"], "continue", "{}", answered[0]);
    assert_eq!(answered[0]["text"], "and the docs", "{}", answered[0]);
    assert_eq!(answered[0]["via"], "cli");
}

#[test]
fn answer_followup_on_a_finished_patch_starts_a_session() {
    let fixture = Fixture::new();
    let patch = finished(&fixture, "green");

    let output = fixture.run(&["answer", "green", "followup", "--", "now", "the", "docs"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let answered = fixture.events(&patch, "Answered");
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert_eq!(
        answered[0]["action"]["driver"]["kind"], "session",
        "{}",
        answered[0]
    );
    assert_eq!(answered[0]["text"], "now the docs", "{}", answered[0]);
}

#[test]
fn answer_followup_on_a_finished_patch_runs_the_named_workflow() {
    let fixture = Fixture::new();
    let patch = finished(&fixture, "green");
    fixture.workflow("lint", "echo from-lint");

    let output = fixture.run(&["answer", "green", "followup", "lint"]);

    assert!(output.status.success(), "{}", stderr(&output));
    eventually("a second phase starts", || {
        (fixture.events(&patch, "PhaseStarted").len() == 2).then_some(())
    });
    let phases = fixture.events(&patch, "PhaseStarted");
    assert!(phases[1].to_string().contains("from-lint"), "{}", phases[1]);
}

#[test]
fn answer_on_a_finished_patch_needs_a_message() {
    let fixture = Fixture::new();
    finished(&fixture, "green");

    let output = fixture.run(&["answer", "green", "followup", "--"]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
}

#[test]
fn pause_and_resume_reach_the_daemon() {
    let fixture = Fixture::new();
    let patch = fixture.start("check", "true");
    fixture.ask_of(&patch);

    fixture.ok(&["pause", "check"]);

    assert_eq!(fixture.listed(&patch)["status"], "paused");
    assert!(fixture.ok(&["status"]).contains("paused"));
    fixture.ok(&["resume", "check"]);
    assert_ne!(fixture.listed(&patch)["status"], "paused");
}

#[test]
fn close_delete_removes_a_kept_workdir_and_forget_removes_the_patch() {
    let fixture = Fixture::new();
    let patch = fixture.start("keep", "true");
    fixture.ask_of(&patch);
    let workdir = fixture.events(&patch, "WorkdirReady")[0]["path"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    fixture.ok(&["answer", "keep", "close", "done", "keep"]);
    let early = fixture.run(&["forget", "keep"]);

    fixture.ok(&["close", "keep", "done", "delete"]);

    assert!(!early.status.success(), "its workdir was still there");
    eventually("the workdir is removed", || {
        (!std::path::Path::new(&workdir).exists()).then_some(())
    });
    fixture.ok(&["forget", "keep"]);
    assert!(!fixture.ok(&["status", "--all"]).contains("keep"));
}

#[test]
fn close_closes_a_finished_patch_as_it_is_told() {
    let fixture = Fixture::new();
    let patch = finished(&fixture, "green");
    let workdir = fixture.events(&patch, "WorkdirReady")[0]["path"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    let output = fixture.run(&["close", "green", "dropped", "keep"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let closed = fixture.events(&patch, "PatchClosed");
    assert_eq!(closed.len(), 1, "{closed:?}");
    assert_eq!(closed[0]["resolution"], "dropped", "{}", closed[0]);
    assert_eq!(closed[0]["cleanup"], "keep", "{}", closed[0]);
    assert!(std::path::Path::new(&workdir).exists());
}

#[test]
fn close_refuses_a_resolution_that_is_not_one() {
    let fixture = Fixture::new();
    let patch = finished(&fixture, "green");

    let output = fixture.run(&["close", "green", "keep", "done"]);

    assert!(!output.status.success());
    assert!(fixture.events(&patch, "PatchClosed").is_empty());
}

#[test]
fn status_hides_closed_patches_unless_all() {
    let fixture = Fixture::new();
    let patch = fixture.start("gone", "true");
    fixture.ask_of(&patch);
    fixture.start("kept", "true");
    fixture.ok(&["answer", "gone", "close", "done"]);
    eventually("the patch closes", || {
        (fixture.listed(&patch)["status"] == "closed").then_some(())
    });

    let open = fixture.ok(&["status"]);
    let all = fixture.ok(&["status", "--all"]);

    assert!(open.contains("kept") && !open.contains("gone"), "{open}");
    assert!(all.contains("kept") && all.contains("gone"), "{all}");
}

#[test]
fn stuck_patch_shows_its_error_in_status() {
    let fixture = Fixture::new();
    let patch = fixture.start("wedged", "sleep 3");
    // A daemon that dies mid-run leaves a log the next one can read, not append to.
    let pid = fixture.daemon_pid().unwrap_or_default();
    or_panic(Command::new("kill").args(["-KILL", &pid]).status(), "kill");
    let log = fixture.home.join("patches").join(&patch).join("log.jsonl");
    let set = |mode| {
        or_panic(
            fs::set_permissions(&log, Permissions::from_mode(mode)),
            "chmod",
        )
    };
    set(0o444);

    let shown = eventually("status shows the patch stuck", || {
        let shown = stdout(&fixture.run(&["status"]));
        shown.contains("stuck").then_some(shown)
    });

    let error = fixture.listed(&patch)["stuck"]["error"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(!error.is_empty());
    assert!(shown.contains(&error), "{shown}");
    set(0o644);
}

// qa: attacks on #227's invariants.

#[test]
fn answer_help_never_answers_the_ask() {
    let fixture = Fixture::new();
    let patch = fixture.start("check", "true");
    let ask = fixture.ask_of(&patch);

    let output = fixture.run(&["answer", "check", "--help"]);

    assert!(stdout(&output).contains("Usage"), "{}", stdout(&output));
    assert!(fixture.events(&patch, "Answered").is_empty());
    assert!(fixture.open_asks().iter().any(|open| open["id"] == ask));
}

#[test]
fn yes_before_the_reason_confirms_the_delete() {
    let fixture = Fixture::new();
    let patch = fixture.start("dirty", "echo hi > dirty.txt");
    fixture.ask_of(&patch);
    let workdir = PathBuf::from(
        fixture.listed(&patch)["workdir"]
            .as_str()
            .unwrap_or_default(),
    );

    let output = fixture.run(&[
        "answer", "dirty", "close", "dropped", "delete", "--yes", "--", "x",
    ]);

    assert!(output.status.success(), "{}", stderr(&output));
    eventually("the workdir is gone", || (!workdir.exists()).then_some(()));
}

#[test]
fn follow_up_to_a_closed_ask_says_so_from_anywhere() {
    let fixture = Fixture::new();
    let patch = fixture.start("check", "true");
    let ask = fixture.ask_of(&patch);
    fixture.workflow("lint", "true");
    fixture.ok(&["answer", &ask, "continue"]);

    let output = or_panic(
        fixture
            .command(&["answer", &ask, "followup", "lint"])
            .current_dir(&fixture.root)
            .stdin(Stdio::null())
            .output(),
        "patchbay did not run",
    );

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stderr(&output).contains("closed"), "{}", stderr(&output));
}

#[test]
fn clis_spawning_at_once_all_reach_one_daemon() {
    let fixture = Fixture::new();
    let children: Vec<Child> = (0..4)
        .map(|_| {
            or_panic(
                fixture
                    .command(&["status"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn(),
                "spawn patchbay",
            )
        })
        .collect();

    for child in children {
        let output = or_panic(child.wait_with_output(), "wait");
        assert!(output.status.success(), "{}", stderr(&output));
    }
    let pid = fixture.daemon_pid().unwrap_or_default();
    assert!(alive(&pid), "no daemon with pid {pid:?}");
}

#[test]
fn unknown_patch_names_the_patches_and_exits_2() {
    let fixture = Fixture::new();
    fixture.start("check", "true");

    let output = fixture.run(&["pause", "nope"]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stderr(&output).contains("check"), "{}", stderr(&output));
}

#[test]
fn pause_takes_an_id_prefix() {
    let fixture = Fixture::new();
    let patch = fixture.start("check", "true");
    fixture.ask_of(&patch);

    fixture.ok(&["pause", &patch[..8]]);

    assert_eq!(fixture.listed(&patch)["status"], "paused");
}

#[test]
fn start_names_the_workflows_it_has_when_one_is_missing() {
    let fixture = Fixture::new();
    fixture.workflow("lint", "true");

    let output = fixture.run(&["start", "nope", "brief"]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stderr(&output).contains("lint"), "{}", stderr(&output));
}

#[test]
fn start_by_workflow_name_and_autonomy() {
    let fixture = Fixture::new();
    fixture.workflow("lint", "true");

    let id = fixture.ok(&["start", "lint", "brief", "--autonomy", "auto"]);

    let listed = fixture.listed(id.trim());
    assert!(listed.is_object());
    let bad = fixture.run(&["start", "lint", "brief", "--autonomy", "yolo"]);
    assert_eq!(bad.status.code(), Some(2), "{}", stderr(&bad));
}

#[test]
fn asks_prints_each_open_ask_with_its_patch() {
    let fixture = Fixture::new();
    let patch = fixture.start("check", "true");
    let ask = fixture.ask_of(&patch);

    let shown = fixture.ok(&["asks"]);

    assert!(shown.contains(&ask) && shown.contains("check"), "{shown}");
    fixture.ok(&["answer", "check", "continue"]);
    eventually("no open asks", || {
        fixture.ok(&["asks"]).contains("no open asks").then_some(())
    });
}

#[test]
fn an_empty_answer_is_a_usage_error() {
    let fixture = Fixture::new();
    let patch = fixture.start("check", "true");
    fixture.ask_of(&patch);

    let output = fixture.run(&["answer", "check", " "]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(fixture.events(&patch, "Answered").is_empty());
}

#[test]
fn a_bad_close_word_writes_nothing() {
    let fixture = Fixture::new();
    let patch = fixture.start("check", "true");
    fixture.ask_of(&patch);

    let output = fixture.run(&["answer", "check", "close", "dropd", "--", "x"]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(fixture.events(&patch, "Answered").is_empty());
}

#[test]
fn a_second_start_with_the_same_name_gets_its_own_name() {
    let fixture = Fixture::new();
    let first = fixture.start("check", "true");
    fixture.ask_of(&first);
    let second = fixture.start("check", "true");
    fixture.ask_of(&second);

    let output = fixture.run(&["answer", "check", "continue"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let answered =
        fixture.events(&first, "Answered").len() + fixture.events(&second, "Answered").len();
    assert_eq!(answered, 1);
}

// resolve: findings from qa and inspect.

#[test]
fn off_a_terminal_the_hint_shows_where_yes_goes() {
    let fixture = Fixture::new();
    let patch = fixture.start("dirty", "echo hi > dirty.txt");
    fixture.ask_of(&patch);

    let output = fixture.run(&["answer", "dirty", "close", "dropped", "delete", "--", "x"]);

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("patchbay answer --yes dirty close dropped delete -- x"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn yes_inside_the_reason_stays_text() {
    let fixture = Fixture::new();
    let patch = fixture.start("dirty", "echo hi > dirty.txt");
    fixture.ask_of(&patch);
    let workdir = PathBuf::from(
        fixture.listed(&patch)["workdir"]
            .as_str()
            .unwrap_or_default(),
    );

    let output = fixture.run(&[
        "answer", "dirty", "close", "dropped", "delete", "--", "--yes",
    ]);

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(workdir.exists());
}

#[test]
fn a_patch_without_an_open_ask_says_so() {
    let fixture = Fixture::new();
    let patch = fixture.start("check", "true");
    let ask = fixture.ask_of(&patch);
    fixture.ok(&["answer", &ask, "continue"]);
    eventually("the ask is answered", || {
        fixture.open_asks().is_empty().then_some(())
    });

    let output = fixture.run(&["answer", "check", "continue"]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("patch `check` has no open ask"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_bad_start_spawns_no_daemon() {
    let fixture = Fixture::new();
    fixture.workflow("lint", "true");

    let missing = fixture.run(&["start", "nope", "brief"]);
    let bad = fixture.run(&["start", "lint", "brief", "--autonomy", "yolo"]);

    assert_eq!(missing.status.code(), Some(2), "{}", stderr(&missing));
    assert_eq!(bad.status.code(), Some(2), "{}", stderr(&bad));
    assert!(fixture.daemon_pid().is_none());
    assert!(!fixture.socket().exists());
}

#[test]
fn without_patchbayd_the_cli_says_it_couldnt_start_it() {
    let fixture = Fixture::new();
    let alone = fixture.root.join("alone");
    or_panic(fs::create_dir(&alone), "a folder without patchbayd");
    let patchbay = alone.join("patchbay");
    or_panic(
        fs::copy(env!("CARGO_BIN_EXE_patchbay"), &patchbay),
        "copy patchbay",
    );

    let output = or_panic(
        Command::new(&patchbay)
            .arg("status")
            .env("PATCHBAY_HOME", &fixture.home)
            // A test never shows a real notification.
            .env("PATCHBAY_NOTIFY", "0")
            .env("PATCHBAY_EXIT_WITH", std::process::id().to_string())
            .env("PATH", &alone)
            .stdin(Stdio::null())
            .output(),
        "patchbay did not run",
    );

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("couldn't start patchbayd"),
        "{}",
        stderr(&output)
    );
}

// qa (recheck): the resolve fixes.

#[test]
fn the_hint_run_as_printed_deletes() {
    let fixture = Fixture::new();
    let patch = fixture.start("dirty", "echo hi > dirty.txt");
    fixture.ask_of(&patch);
    let workdir = PathBuf::from(
        fixture.listed(&patch)["workdir"]
            .as_str()
            .unwrap_or_default(),
    );
    let refused = fixture.run(&["answer", "dirty", "close", "dropped", "delete", "--", "x"]);
    let hint = stderr(&refused);
    let line = hint
        .lines()
        .find_map(|line| line.split("to delete anyway: patchbay ").nth(1))
        .unwrap_or_else(|| panic!("no hint in {hint}"));

    let words: Vec<&str> = line.split_whitespace().collect();
    let output = fixture.run(&words);

    assert!(output.status.success(), "{}", stderr(&output));
    eventually("the workdir is gone", || (!workdir.exists()).then_some(()));
}

#[test]
fn yes_right_after_the_ask_confirms_the_delete() {
    let fixture = Fixture::new();
    let patch = fixture.start("dirty", "echo hi > dirty.txt");
    fixture.ask_of(&patch);
    let workdir = PathBuf::from(
        fixture.listed(&patch)["workdir"]
            .as_str()
            .unwrap_or_default(),
    );

    let output = fixture.run(&[
        "answer", "dirty", "--yes", "close", "dropped", "delete", "--", "x",
    ]);

    assert!(output.status.success(), "{}", stderr(&output));
    eventually("the workdir is gone", || (!workdir.exists()).then_some(()));
}

#[test]
fn a_start_in_a_missing_repo_spawns_no_daemon() {
    let fixture = Fixture::new();
    fixture.workflow("lint", "true");
    let missing = fixture.root.join("no-such-repo");
    let missing = missing.display().to_string();

    let output = fixture.run(&["start", "lint", "brief", "--repo", &missing]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(fixture.daemon_pid().is_none());
    assert!(!fixture.socket().exists());
}

#[test]
fn a_closed_ask_by_id_answered_again_changes_nothing() {
    let fixture = Fixture::new();
    let patch = fixture.start("check", "true");
    let ask = fixture.ask_of(&patch);
    fixture.ok(&["answer", &ask, "continue"]);
    eventually("the ask is answered", || {
        fixture.open_asks().is_empty().then_some(())
    });
    let answered = fixture.events(&patch, "Answered").len();

    let output = fixture.run(&[
        "answer", &ask, "close", "dropped", "delete", "--yes", "--", "x",
    ]);

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stderr(&output).contains("closed"), "{}", stderr(&output));
    assert_eq!(fixture.events(&patch, "Answered").len(), answered);
}

#[test]
fn the_hint_pastes_into_a_shell_when_the_reason_has_shell_characters() {
    let fixture = Fixture::new();
    let patch = fixture.start("dirty", "echo hi > dirty.txt");
    fixture.ask_of(&patch);
    let workdir = PathBuf::from(
        fixture.listed(&patch)["workdir"]
            .as_str()
            .unwrap_or_default(),
    );
    let reason = "don't need it; $HOME #1";
    let refused = fixture.run(&[
        "answer", "dirty", "close", "dropped", "delete", "--", reason,
    ]);
    let hint = stderr(&refused);
    let line = hint
        .lines()
        .find_map(|line| line.split("to delete anyway: ").nth(1))
        .unwrap_or_else(|| panic!("no hint in {hint}"));

    let bin = PathBuf::from(env!("CARGO_BIN_EXE_patchbay"));
    let bin = bin.parent().unwrap_or(&fixture.root);
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let env = fixture.command(&[]);
    let output = or_panic(
        Command::new("/bin/sh")
            .args(["-c", line])
            .current_dir(&fixture.repo)
            .envs(
                env.get_envs()
                    .filter_map(|(name, value)| Some((name, value?))),
            )
            .env("PATH", path)
            .env_remove("PATCHBAY_CONDUCTOR")
            .env_remove("PATCHBAY_MAIN_CONDUCTOR")
            .stdin(Stdio::null())
            .output(),
        "sh did not run",
    );

    assert!(output.status.success(), "{line}: {}", stderr(&output));
    eventually("the workdir is gone", || (!workdir.exists()).then_some(()));
    let answered = fixture.events(&patch, "Answered");
    assert!(
        answered
            .iter()
            .any(|event| event.to_string().contains(reason)),
        "{answered:?}"
    );
}

#[test]
fn help_lists_tui() {
    let output = or_panic(
        Command::new(env!("CARGO_BIN_EXE_patchbay"))
            .arg("--help")
            .output(),
        "patchbay did not run",
    );

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output)
            .lines()
            .any(|line| line.trim_start().starts_with("tui ")),
        "{}",
        stdout(&output)
    );
}

#[test]
fn a_daemon_the_cli_spawns_exits_with_the_watched_process() {
    let fixture = Fixture::new();
    let mut watched = or_panic(Command::new("sleep").arg("300").spawn(), "sleep");
    assert!(!fixture.socket().exists());
    let output = or_panic(
        fixture
            .command(&["status"])
            .env("PATCHBAY_EXIT_WITH", watched.id().to_string())
            .stdin(Stdio::null())
            .output(),
        "status",
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let pid = fixture.daemon_pid().unwrap_or_default();
    assert!(alive(&pid), "no daemon with pid {pid:?}");

    or_panic(watched.kill(), "kill sleep");
    or_panic(watched.wait(), "wait sleep");

    eventually("the spawned daemon exits", || (!alive(&pid)).then_some(()));
}

#[test]
fn attach_types_into_a_real_runs_terminal_and_detaches() {
    let fixture = Fixture::new();
    // A session that stays, and says back what it is typed.
    let claude = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = --version ]; then echo '2.1.296 (Claude Code)'; exit 0; fi\n\
         echo '{{\"prompt\":\"stay\"}}' | '{}' hook user-prompt-submit\n\
         echo waiting\n\
         while read -r line; do echo \"heard $line\"; done\n",
        env!("CARGO_BIN_EXE_patchbay")
    );
    or_panic(
        fs::write(fixture.root.join("claude"), claude),
        "fake claude",
    );
    let patch = fixture
        .ok(&["start", "stay", "--name", "stay"])
        .trim()
        .to_string();
    eventually("the run is live", || {
        (fixture.listed(&patch)["run_state"] == "live").then_some(())
    });

    let mut pty = Pty::spawn(&fixture, &["attach", "stay"]);
    pty.wait_for("waiting");
    pty.type_line("hello");
    pty.wait_for("heard hello");
    pty.type_line("\u{1c}");
    let seen = pty.finish();

    assert!(seen.contains("detached"), "{seen}");
    assert_eq!(fixture.listed(&patch)["run_state"], "live");
}

#[test]
fn start_with_reuse_branch_works_on_the_named_branch() {
    let fixture = Fixture::new();
    fixture.workflow("lint", "true");
    git(&fixture.repo, &["branch", "topic"]);

    let alone = fixture.run(&["start", "lint", "brief", "--reuse-branch"]);
    let id = fixture.ok(&[
        "start",
        "lint",
        "brief",
        "--branch",
        "topic",
        "--reuse-branch",
    ]);

    assert_eq!(alone.status.code(), Some(2), "{}", stderr(&alone));
    assert_eq!(fixture.listed(id.trim())["branch"], "topic");
}
