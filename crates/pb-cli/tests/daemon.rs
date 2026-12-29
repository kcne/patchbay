//! `patchbay daemon restart` (#232): the real `patchbay` replacing a real
//! `patchbayd` on a temp `PATCHBAY_HOME`, with patches open across it.

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

/// A temp dir holding `repo/` (a git repo with one commit), `home/` (the
/// `PATCHBAY_HOME`) and `login/` (the `HOME` the daemon sees). Short paths: a
/// socket's path is at most 104 bytes on macOS.
struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
    claude: PathBuf,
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
        let claude = common::stand_in_claude(&root);
        Self {
            _tmp: tmp,
            root,
            repo,
            home,
            claude,
        }
    }

    fn socket(&self) -> PathBuf {
        self.home.join("patchbayd.sock")
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, &[])
    }

    /// `run` with `env` on top: it reaches a daemon `patchbay` spawns too.
    fn run_with(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = self.command(args, env);
        or_panic(command.output(), "patchbay did not run")
    }

    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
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
            .env("PATCHBAY_CLAUDE", &self.claude)
            .envs(env.iter().copied())
            .stdin(Stdio::null());
        command
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {}", stderr(&output));
        stdout(&output)
    }

    /// Starts a shell flow running `command` as patch `name`; its id.
    fn start(&self, name: &str, command: &str) -> String {
        self.start_with(name, command, &[])
    }

    fn start_with(&self, name: &str, command: &str, env: &[(&str, &str)]) -> String {
        let flow = format!(
            "name = \"Check\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = '''{command}\nexit 1'''\n"
        );
        let path = self.root.join(format!("{name}.toml"));
        or_panic(fs::write(&path, flow), "workflow file");
        let path = path.to_str().unwrap_or_default().to_string();
        let output = self.run_with(&["start", &path, name, "--name", name], env);
        assert!(output.status.success(), "start: {}", stderr(&output));
        stdout(&output).trim().to_string()
    }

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

    fn listed(&self, id: &str) -> Value {
        let patches = self.rpc("patch.list")["patches"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        patches
            .into_iter()
            .find(|patch| patch["id"] == id)
            .unwrap_or_else(|| panic!("patch {id} not listed"))
    }

    /// The pid in the daemon's lock, if one is held.
    fn daemon_pid(&self) -> Option<String> {
        let lock = fs::read_to_string(self.home.join("patchbayd.lock")).ok()?;
        let pid = lock.trim();
        (!pid.is_empty()).then(|| pid.to_string())
    }

    fn log_types(&self, patch: &str) -> Vec<String> {
        let path = self.home.join("patches").join(patch).join("log.jsonl");
        let text = or_panic(fs::read_to_string(path), "log.jsonl");
        text.lines()
            .map(|line| {
                let event: Value = or_panic(serde_json::from_str(line), "a JSON line");
                event["type"].as_str().unwrap_or_default().to_string()
            })
            .collect()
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
/// itself; `just test` builds it, and `just test-touched` builds it first.
fn the_daemon_is_built() {
    let beside = Path::new(env!("CARGO_BIN_EXE_patchbay")).with_file_name("patchbayd");
    assert!(
        beside.is_file(),
        "no {}: build it first with `cargo build -p pb-daemon --bin patchbayd` (`just test-touched` does)",
        beside.display()
    );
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

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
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

#[test]
fn restart_replaces_the_daemon_and_keeps_patches() {
    let fixture = Fixture::new();
    let patch = fixture.start("keep", "true");
    let old = fixture.daemon_pid().unwrap_or_default();
    assert!(alive(&old), "no daemon with pid {old:?}");

    let output = fixture.ok(&["daemon", "restart"]);

    let new = fixture.daemon_pid().unwrap_or_default();
    assert_ne!(new, old);
    assert!(!alive(&old), "the old daemon is still there");
    assert!(alive(&new), "no daemon with pid {new:?}");
    assert!(
        output.contains(env!("CARGO_PKG_VERSION")),
        "no version in {output:?}"
    );
    assert_eq!(fixture.listed(&patch)["name"], "keep");
}

#[test]
fn restart_leaves_a_live_run_resumable() {
    let fixture = Fixture::new();
    let patch = fixture.start("live", "sleep 60");
    eventually("the run is live", || {
        (fixture.listed(&patch)["run_state"] == "live").then_some(())
    });

    fixture.ok(&["daemon", "restart"]);

    // As after Ctrl-C: the run the stop ended is recorded as exited, the
    // patch stays open and waits on an ask.
    eventually("the patch waits on an ask", || {
        (fixture.listed(&patch)["open_asks"].as_u64() >= Some(1)).then_some(())
    });
    let types = fixture.log_types(&patch);
    assert!(types.contains(&"RunExited".to_string()), "{types:?}");
    assert!(!types.contains(&"PatchClosed".to_string()), "{types:?}");
}

#[test]
fn restart_with_no_daemon_starts_one() {
    let fixture = Fixture::new();
    assert!(!fixture.socket().exists());

    let output = fixture.ok(&["daemon", "restart"]);

    let pid = fixture.daemon_pid().unwrap_or_default();
    assert!(alive(&pid), "no daemon with pid {pid:?}");
    assert!(fixture.socket().exists());
    assert!(
        output.contains(env!("CARGO_PKG_VERSION")),
        "no version in {output:?}"
    );
}

#[test]
fn restart_names_the_open_patches() {
    let fixture = Fixture::new();
    let patch = fixture.start("open", "sleep 60");
    eventually("the run is live", || {
        (fixture.listed(&patch)["run_state"] == "live").then_some(())
    });

    let output = fixture.run(&["daemon", "restart"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let warning = stderr(&output);
    assert!(warning.contains("1 open patch carries on"), "{warning:?}");
    assert!(warning.contains("stored-format"), "{warning:?}");
}

#[test]
fn restart_counts_only_open_patches() {
    let fixture = Fixture::new();
    // A log nobody can read lists as stuck; it is no patch that carries on.
    let broken = fixture
        .home
        .join("patches/00000000-0000-4000-8000-000000000003");
    or_panic(fs::create_dir_all(&broken), "patch dir");
    or_panic(
        fs::write(broken.join("log.jsonl"), "not json\n"),
        "garbage log",
    );
    let done = fixture.start("done", "true");
    // The queue, which `answer` reads: a patch's row can count the ask first.
    eventually("its ask is open", || {
        fixture.ok(&["asks"]).contains("· done ·").then_some(())
    });
    fixture.ok(&["answer", "done", "close", "done", "keep", "--", "x"]);
    let patch = fixture.start("open", "sleep 60");
    eventually("the run is live", || {
        (fixture.listed(&patch)["run_state"] == "live").then_some(())
    });

    let output = fixture.run(&["daemon", "restart"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let warning = stderr(&output);
    assert!(warning.contains("1 open patch carries on"), "{warning:?}");
}

#[test]
fn restart_leaves_out_a_patch_stuck_on_its_conductor() {
    let fixture = Fixture::new();
    // The stand-in runs no hook, as `claude` on its login screen. The daemon
    // `patchbay start` spawns is the one that takes the short limit.
    let patch = fixture.start_with("screen", "sleep 60", &[("PATCHBAY_TAKEN_WITHIN_MS", "300")]);
    let error = eventually("the patch is stuck", || {
        fixture.listed(&patch)["stuck"]["error"]
            .as_str()
            .map(str::to_string)
    });
    assert!(error.contains("hasn't reached its session"), "{error}");
    // It carries on all the same: its step is live.
    eventually("the run is live", || {
        (fixture.listed(&patch)["run_state"] == "live").then_some(())
    });

    let output = fixture.run(&["daemon", "restart"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let warning = stderr(&output);
    assert!(!warning.contains("open patch"), "{warning:?}");
}

#[test]
fn restart_gives_up_on_a_daemon_that_outlasts_its_patience() {
    let fixture = Fixture::new();
    // The step ignores SIGINT, and the daemon waits 30 s before SIGTERM.
    let trapped = fixture.root.join("trapped");
    fixture.start_with(
        "stubborn",
        &format!(
            "trap '' INT; echo $$ > {}; exec sleep 30",
            trapped.display()
        ),
        &[("PATCHBAY_TERM_AFTER_MS", "30000")],
    );
    let step = eventually("the step ignores SIGINT", || {
        let pid = fs::read_to_string(&trapped).ok()?;
        let pid = pid.trim().to_string();
        (!pid.is_empty()).then_some(pid)
    });
    let old = fixture.daemon_pid().unwrap_or_default();

    let output = fixture.run_with(
        &["daemon", "restart"],
        &[("PATCHBAY_RESTART_PATIENCE_MS", "500")],
    );

    assert!(!output.status.success(), "{}", stdout(&output));
    assert!(
        stderr(&output).contains("still there"),
        "{}",
        stderr(&output)
    );
    assert!(
        stderr(&output).contains("the next `patchbay` call"),
        "{}",
        stderr(&output)
    );
    let early = !alive(&old);
    // Nothing else ends the step for 30 s.
    let _ = Command::new("kill").args(["-KILL", &step]).status();
    assert!(!early, "the old daemon went too early");
}

#[test]
fn restart_leaves_a_process_that_does_not_hold_the_lock_alone() {
    let fixture = Fixture::new();
    or_panic(fs::create_dir(&fixture.home), "home dir");
    // A live process whose command line names patchbayd, with its pid in a
    // lock nobody holds: a stale lock whose pid was reused.
    let mut stranger = or_panic(
        Command::new("/bin/sh")
            .args(["-c", "sleep 30; :", "patchbayd"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn(),
        "a stranger",
    );
    let pid = stranger.id().to_string();
    or_panic(
        fs::write(fixture.home.join("patchbayd.lock"), &pid),
        "stale lock",
    );

    fixture.ok(&["daemon", "restart"]);

    let survived = alive(&pid);
    let _ = stranger.kill();
    let _ = stranger.wait();
    assert!(survived, "restart signalled a process that holds no lock");
    assert!(fixture.socket().exists());
}

/// A stopping daemon can leave a connection nobody will ever answer (#417):
/// a fake one stands in, taking `status`'s `initialize` and then its socket
/// away, as the old daemon does before the next one binds.
#[test]
fn status_during_a_restart_reaches_the_new_daemon() {
    let fixture = Fixture::new();
    or_panic(fs::create_dir(&fixture.home), "home dir");
    let stopping = or_panic(UnixListener::bind(fixture.socket()), "bind");
    let mut status = or_panic(
        fixture
            .command(&["status"], &[("PATCHBAY_HANDSHAKE_MS", "300")])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn(),
        "patchbay status",
    );
    let (stranded, _) = or_panic(stopping.accept(), "accept");
    let mut hello = String::new();
    or_panic(
        BufReader::new(&stranded).read_line(&mut hello),
        "initialize",
    );
    or_panic(fs::remove_file(fixture.socket()), "remove the socket");
    drop(stopping);

    // Well under the default 10 s limit: the test sets a short one.
    let deadline = Instant::now() + Duration::from_secs(8);
    while or_panic(status.try_wait(), "wait").is_none() {
        if Instant::now() >= deadline {
            let _ = status.kill();
            let _ = status.wait();
            panic!("status hangs on the stopping daemon");
        }
        thread::sleep(Duration::from_millis(50));
    }

    let output = or_panic(status.wait_with_output(), "output");
    assert!(output.status.success(), "{}", stderr(&output));
    let pid = fixture.daemon_pid().unwrap_or_default();
    assert!(alive(&pid), "no daemon with pid {pid:?}");
}

#[test]
fn restart_succeeds_when_another_client_starts_the_daemon_first() {
    let fixture = Fixture::new();
    fixture.start("busy", "true");
    // Clients that spawn a daemon as soon as none answers, as the TUI's
    // reconnect and the hooks do, all through the restart.
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let others: Vec<_> = (0..4)
        .map(|_| {
            let done = done.clone();
            let (home, root, repo) = (
                fixture.home.clone(),
                fixture.root.clone(),
                fixture.repo.clone(),
            );
            thread::spawn(move || {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = Command::new(env!("CARGO_BIN_EXE_patchbay"))
                        .arg("status")
                        .current_dir(&repo)
                        .env("PATCHBAY_HOME", &home)
                        // A test never shows a real notification.
                        .env("PATCHBAY_NOTIFY", "0")
                        .env("PATCHBAY_EXIT_WITH", std::process::id().to_string())
                        .env("HOME", root.join("login"))
                        .env_remove("PATCHBAY_SOCKET")
                        .env_remove("PATCHBAY_CONDUCTOR")
                        .env_remove("PATCHBAY_MAIN_CONDUCTOR")
                        .stdin(Stdio::null())
                        .output();
                }
            })
        })
        .collect();

    let outputs: Vec<Output> = (0..3)
        .map(|_| fixture.run(&["daemon", "restart"]))
        .collect();

    done.store(true, std::sync::atomic::Ordering::Relaxed);
    for other in others {
        let _ = other.join();
    }
    for output in outputs {
        assert!(output.status.success(), "{}", stderr(&output));
        assert!(
            stdout(&output).contains(env!("CARGO_PKG_VERSION")),
            "{}",
            stdout(&output)
        );
    }
}
