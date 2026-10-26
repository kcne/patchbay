//! `patchbay daemon restart` (#232): the real `patchbay` replacing a real
//! `patchbayd` on a temp `PATCHBAY_HOME`, with patches open across it.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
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

    fn run(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_patchbay"));
        command
            .args(args)
            .current_dir(&self.repo)
            .env("PATCHBAY_HOME", &self.home)
            .env("HOME", self.root.join("login"))
            .env("SHELL", "/bin/sh")
            .env_remove("PATCHBAY_SOCKET")
            .env("PATCHBAY_TERM_AFTER_MS", "300")
            .env("PATCHBAY_KILL_AFTER_MS", "300");
        or_panic(
            command.stdin(Stdio::null()).output(),
            "patchbay did not run",
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {}", stderr(&output));
        stdout(&output)
    }

    /// Starts a shell flow running `command` as patch `name`; its id.
    fn start(&self, name: &str, command: &str) -> String {
        let flow = format!(
            "name = \"Check\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = '''{command}'''\n"
        );
        let path = self.root.join(format!("{name}.toml"));
        or_panic(fs::write(&path, flow), "workflow file");
        let path = path.to_str().unwrap_or_default().to_string();
        self.ok(&["start", &path, name, "--name", name])
            .trim()
            .to_string()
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
