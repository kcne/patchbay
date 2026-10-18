//! `patchbayd serve`'s patch methods over its socket: `patch.start`,
//! `patch.pause` and `patch.resume` (#225). The real binary on a temp
//! `PATCHBAY_HOME` with a fake `claude` (`PATCHBAY_CLAUDE`).

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pb_core::{PatchId, PatchStatus};
use pb_proto::{
    Line, Method, PatchList, PatchStart, PatchStarted, PatchSummary, Request, RequestId, RpcError,
    WorkflowSource, code,
};
use serde_json::Value;
use tempfile::TempDir;
use uuid::Uuid;

const SESSION: &str = "44444444-4444-4444-8444-444444444444";

/// One agent step `work`, no edges.
const AGENT: &str = "name = \"Work\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"agent\"\nharness = \"claude-code\"\n";

/// Shell that writes a handoff with a filled section to `$PATCHBAY_HANDOFF`.
const WRITE_HANDOFF: &str = "mkdir -p \"$(dirname \"$PATCHBAY_HANDOFF\")\"\nprintf '## Summary\\nDone.\\n' > \"$PATCHBAY_HANDOFF\"";

/// A temp dir holding `repo/` (a git repo with one commit), `home/` (the
/// `PATCHBAY_HOME`), `login/` (the `HOME` the daemon sees), the fake `claude`
/// and what it recorded in `calls/`. Short paths: a socket's path is at most
/// 104 bytes on macOS.
struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
    claude: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
        let root = or_panic(tmp.path().canonicalize(), "canonical temp dir");
        let (repo, home) = (root.join("repo"), root.join("home"));
        or_panic(fs::create_dir(&repo), "repo dir");
        or_panic(fs::create_dir(root.join("login")), "login dir");
        or_panic(fs::create_dir(root.join("calls")), "calls dir");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let claude = root.join("claude");
        Self {
            _tmp: tmp,
            root,
            repo,
            home,
            claude,
        }
    }

    /// Writes the fake `claude`. Before `body` runs it records call `$n`'s argv
    /// (NUL-separated) in `calls/argv-$n`.
    fn fake(&self, body: &str) {
        let calls = self.root.join("calls");
        let text = format!(
            "#!/bin/sh\n\
             n=1\n\
             while [ -e {calls}/argv-$n ]; do n=$((n+1)); done\n\
             for a in \"$@\"; do printf '%s\\0' \"$a\"; done > {calls}/argv-$n\n\
             cat > /dev/null\n\
             {body}\n",
            calls = calls.display()
        );
        or_panic(fs::write(&self.claude, text), "fake claude");
        or_panic(
            fs::set_permissions(&self.claude, fs::Permissions::from_mode(0o755)),
            "chmod",
        );
    }

    /// The init line a fake `claude` prints, binding `SESSION`.
    fn init_line() -> String {
        format!(
            "printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"{SESSION}\",\"claude_code_version\":\"2.1.296\",\"cwd\":\"/work\"}}'"
        )
    }

    /// Call `n`'s argv (1-based).
    fn argv(&self, n: u32) -> Vec<String> {
        let bytes = or_panic(
            fs::read(self.root.join("calls").join(format!("argv-{n}"))),
            "argv",
        );
        bytes
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_patchbayd"));
        command
            .args(args)
            .current_dir(&self.repo)
            .env("PATCHBAY_HOME", &self.home)
            .env("HOME", self.root.join("login"))
            .env("PATCHBAY_CLAUDE", &self.claude)
            .env("SHELL", "/bin/sh")
            .env("PATCHBAY_TERM_AFTER_MS", "300")
            .env("PATCHBAY_KILL_AFTER_MS", "300");
        command
    }

    /// `patchbayd serve`, once its socket answers.
    fn serve(&self) -> Daemon {
        let child = or_panic(
            self.command(&["serve"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(or_panic(
                    File::create(self.root.join("serve.err")),
                    "stderr",
                ))
                .spawn(),
            "serve did not run",
        );
        let socket = self.home.join("patchbayd.sock");
        eventually("the socket answers", || {
            UnixStream::connect(&socket).ok().map(drop)
        });
        Daemon { child }
    }

    fn connect(&self) -> Client {
        let stream = or_panic(
            UnixStream::connect(self.home.join("patchbayd.sock")),
            "connect",
        );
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

    /// A `patch.start` of `workflow` with `brief` on the fixture's repo.
    fn start_params(&self, workflow: &str, brief: &str) -> PatchStart {
        PatchStart {
            repo: self.repo.display().to_string(),
            workflow: WorkflowSource {
                text: workflow.to_string(),
                path: "flow.toml".to_string(),
            },
            brief: brief.to_string(),
            name: None,
            branch: None,
            autonomy: None,
        }
    }

    fn log_path(&self, patch: &str) -> PathBuf {
        self.home.join("patches").join(patch).join("log.jsonl")
    }

    fn log(&self, patch: &str) -> Vec<Value> {
        let text = or_panic(fs::read_to_string(self.log_path(patch)), "log.jsonl");
        text.lines()
            .map(|line| or_panic(serde_json::from_str(line), "a JSON line"))
            .collect()
    }

    fn log_types(&self, patch: &str) -> Vec<String> {
        self.log(patch)
            .iter()
            .map(|event| event["type"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// The kinds of the asks the patch opened, in order.
    fn ask_kinds(&self, patch: &str) -> Vec<String> {
        self.log(patch)
            .iter()
            .filter(|event| event["type"] == "AskOpened")
            .map(|ask| ask["why"]["kind"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// Patch dirs under `<data>/patches/`.
    fn patch_dirs(&self) -> usize {
        fs::read_dir(self.home.join("patches")).map_or(0, Iterator::count)
    }

    /// A patch cut off just after `RunSpawned`, as a daemon killed in its
    /// first step leaves it: the foreground `start` carried it, then died.
    fn patch_cut_off(&self, name: &str) -> String {
        let file = self.root.join(format!("{name}.toml"));
        let flow = format!(
            "name = \"Check\"\nstart = \"test\"\n\n[[step]]\nid = \"test\"\nkind = \"shell\"\ncommand = '''echo ready; sleep 30'''\n"
        );
        or_panic(fs::write(&file, flow), "workflow file");
        let mut child = or_panic(
            self.command(&["start", file.to_str().unwrap_or_default(), name])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn(),
            "start did not run",
        );
        let out = or_panic(child.stdout.take().ok_or("no stdout"), "stdout");
        for line in BufReader::new(out).lines() {
            if or_panic(line, "read line").contains("ready") {
                break;
            }
        }
        or_panic(child.kill(), "kill start");
        or_panic(child.wait(), "wait start");
        let dirs = or_panic(fs::read_dir(self.home.join("patches")), "patches dir");
        let dir = or_panic(dirs.into_iter().next().ok_or("no patch"), "patch dir");
        let patch = or_panic(dir, "patch dir")
            .file_name()
            .to_string_lossy()
            .into_owned();
        // Cut just after RunSpawned: the step's terminal never started.
        let text = or_panic(fs::read_to_string(self.log_path(&patch)), "log");
        let kept: String = text.lines().take(4).map(|l| format!("{l}\n")).collect();
        or_panic(fs::write(self.log_path(&patch), kept), "cut log");
        patch
    }

    /// Makes the patch's carry fail once: its log can be read, not appended to.
    fn lock_log(&self, patch: &str) {
        let log = fs::Permissions::from_mode(0o444);
        or_panic(fs::set_permissions(self.log_path(patch), log), "chmod");
    }

    /// The fault clears.
    fn unlock_log(&self, patch: &str) {
        let log = fs::Permissions::from_mode(0o644);
        or_panic(fs::set_permissions(self.log_path(patch), log), "chmod");
    }
}

/// A spawned `patchbayd serve`; killed when the test ends.
struct Daemon {
    child: Child,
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

    fn start(&mut self, params: PatchStart) -> Result<String, RpcError> {
        match self.call(Method::PatchStart(params)) {
            Line::Response(response) => Ok(or_panic(
                response.result_as::<PatchStarted>(),
                "PatchStarted",
            )
            .patch
            .to_string()),
            Line::Error(error) => Err(error.error),
            other => panic!("patch.start: {other:?}"),
        }
    }

    fn pause(&mut self, patch: &str) -> Result<PatchSummary, RpcError> {
        self.summary(Method::PatchPause {
            patch: patch_id(patch),
        })
    }

    fn resume(&mut self, patch: &str) -> Result<PatchSummary, RpcError> {
        self.summary(Method::PatchResume {
            patch: patch_id(patch),
        })
    }

    fn summary(&mut self, method: Method) -> Result<PatchSummary, RpcError> {
        match self.call(method) {
            Line::Response(response) => Ok(or_panic(response.result_as(), "PatchSummary")),
            Line::Error(error) => Err(error.error),
            other => panic!("unexpected: {other:?}"),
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

    fn listed(&mut self, patch: &str) -> PatchSummary {
        self.list()
            .into_iter()
            .find(|summary| summary.id.to_string() == patch)
            .unwrap_or_else(|| panic!("patch {patch} not listed"))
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

fn patch_id(patch: &str) -> PatchId {
    PatchId::from_uuid(or_panic(Uuid::parse_str(patch), "patch id"))
}

fn or_panic<T, E: std::fmt::Debug>(result: Result<T, E>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error:?}"),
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

/// A fake `claude` that binds `SESSION`, waits for `release` to exist, then hands off.
fn fake_waiting_for(fixture: &Fixture, release: &Path) {
    fixture.fake(&format!(
        "{}\nwhile [ ! -e {} ]; do sleep 0.05; done\n{WRITE_HANDOFF}",
        Fixture::init_line(),
        release.display()
    ));
}

/// A fake `claude` whose first call binds `SESSION`, records its pid and sleeps;
/// later calls hand off.
fn fake_sleeping_once(fixture: &Fixture, pid: &Path) {
    fixture.fake(&format!(
        "{}\nif [ $n = 1 ]; then echo $$ > {}; exec sleep 30; fi\n{WRITE_HANDOFF}",
        Fixture::init_line(),
        pid.display()
    ));
}

#[test]
fn patch_start_returns_at_once_and_carries() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_waiting_for(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "fix it")),
        "patch.start",
    );

    // The reply came while the run is still live.
    let summary = client.listed(&patch);
    assert_eq!(summary.name, "fix-it");
    assert_eq!(summary.brief, "fix it");
    assert!(!fixture.log_types(&patch).contains(&"RunDone".to_string()));
    or_panic(fs::write(&release, ""), "release");
    let summary = eventually("the patch waits on its next ask", || {
        let summary = client.listed(&patch);
        (summary.status == PatchStatus::NeedsYou).then_some(summary)
    });
    assert_eq!(summary.open_asks, 1);
    assert_eq!(fixture.ask_kinds(&patch), ["next"]);
    assert!(summary.stuck.is_none(), "{summary:?}");
}

#[test]
fn patch_start_refuses_a_bad_workflow_and_writes_nothing() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let missing_skill = format!("{AGENT}skill = \"project:nope\"\n");

    // Bad TOML.
    let bad = client
        .start(fixture.start_params("this is not [toml", "x"))
        .expect_err("a bad workflow is refused");
    assert_eq!(bad.code, code::INVALID_PARAMS, "{bad:?}");
    assert!(bad.message.contains("flow.toml"), "{}", bad.message);
    // A skill nobody has.
    let skill = client
        .start(fixture.start_params(&missing_skill, "x"))
        .expect_err("a missing skill is refused");
    assert_eq!(skill.code, code::INVALID_PARAMS, "{skill:?}");
    assert!(
        skill.message.contains("skill `project:nope`"),
        "{}",
        skill.message
    );
    // An agent step and no `claude` (the fake was never written).
    let claude = client
        .start(fixture.start_params(AGENT, "x"))
        .expect_err("no claude is refused");
    assert_eq!(claude.code, code::INVALID_PARAMS, "{claude:?}");
    assert!(claude.message.contains("claude"), "{}", claude.message);

    assert_eq!(fixture.patch_dirs(), 0);
    let branches = or_panic(
        Command::new("git")
            .args(["-C"])
            .arg(&fixture.repo)
            .args(["branch", "--list", "pb/*"])
            .output(),
        "git branch",
    );
    assert!(branches.stdout.is_empty(), "a branch was made");
}

#[test]
fn two_starts_with_one_brief_get_two_names() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_waiting_for(&fixture, &release);
    let _daemon = fixture.serve();
    let (mut one, mut other) = (fixture.connect(), fixture.connect());

    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(|| one.start(fixture.start_params(AGENT, "same brief")));
        let second = scope.spawn(|| other.start(fixture.start_params(AGENT, "same brief")));
        (
            or_panic(first.join().map_err(|_| "panic"), "first thread"),
            or_panic(second.join().map_err(|_| "panic"), "second thread"),
        )
    });

    let (first, second) = (
        or_panic(first, "first patch.start"),
        or_panic(second, "second patch.start"),
    );
    let mut client = fixture.connect();
    let mut names = vec![client.listed(&first).name, client.listed(&second).name];
    names.sort();
    assert_eq!(names, ["same-brief", "same-brief-2"]);
    or_panic(fs::write(&release, ""), "release");
    for patch in [&first, &second] {
        eventually("both carry to their ask", || {
            fixture
                .log_types(patch)
                .contains(&"RunDone".to_string())
                .then_some(())
        });
    }
}

#[test]
fn pause_then_resume_continues_the_session() {
    let fixture = Fixture::new();
    let pid = fixture.root.join("pid");
    fake_sleeping_once(&fixture, &pid);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "work")),
        "patch.start",
    );
    eventually("the session is bound", || {
        fixture
            .log_types(&patch)
            .contains(&"SessionBound".to_string())
            .then_some(())
    });
    let pid = or_panic(fs::read_to_string(&pid), "pid").trim().to_string();

    let paused = or_panic(client.pause(&patch), "patch.pause");

    assert_eq!(paused.status, PatchStatus::Paused);
    assert!(!alive(&pid), "the agent's process still runs");
    let types = fixture.log_types(&patch);
    assert_eq!(types.last().map(String::as_str), Some("PatchPaused"));
    assert!(!types.contains(&"RunExited".to_string()), "{types:?}");
    assert_eq!(client.listed(&patch).status, PatchStatus::Paused);

    let resumed = or_panic(client.resume(&patch), "patch.resume");

    assert_ne!(resumed.status, PatchStatus::Paused);
    eventually("the run continues to its end", || {
        fixture
            .log_types(&patch)
            .contains(&"RunDone".to_string())
            .then_some(())
    });
    assert!(
        fixture
            .log_types(&patch)
            .contains(&"PatchResumed".to_string())
    );
    let argv = fixture.argv(2);
    assert_eq!(argv[..3], ["-p", "--resume", SESSION], "{argv:?}");
}

#[test]
fn pausing_a_paused_patch_changes_nothing() {
    let fixture = Fixture::new();
    let pid = fixture.root.join("pid");
    fake_sleeping_once(&fixture, &pid);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "work")),
        "patch.start",
    );
    eventually("the session is bound", || {
        fixture
            .log_types(&patch)
            .contains(&"SessionBound".to_string())
            .then_some(())
    });
    or_panic(client.pause(&patch), "first patch.pause");
    let before = or_panic(fs::read_to_string(fixture.log_path(&patch)), "log");

    let again = or_panic(client.pause(&patch), "second patch.pause");

    assert_eq!(again.status, PatchStatus::Paused);
    let after = or_panic(fs::read_to_string(fixture.log_path(&patch)), "log");
    assert_eq!(before, after);
}

#[test]
fn pausing_a_stuck_patch_records_it() {
    let fixture = Fixture::new();
    let patch = fixture.patch_cut_off("stuck");
    fixture.lock_log(&patch);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    eventually("the patch is stuck", || {
        client.listed(&patch).stuck.map(drop)
    });
    fixture.unlock_log(&patch);

    let paused = or_panic(client.pause(&patch), "patch.pause");

    assert_eq!(paused.status, PatchStatus::Paused);
    assert!(paused.stuck.is_none(), "{paused:?}");
    let listed = client.listed(&patch);
    assert_eq!(listed.status, PatchStatus::Paused);
    assert!(listed.stuck.is_none(), "{listed:?}");
    let types = fixture.log_types(&patch);
    assert_eq!(types.last().map(String::as_str), Some("PatchPaused"));
}

#[test]
fn pausing_a_patch_with_an_unreadable_log_is_an_error_and_writes_nothing() {
    let fixture = Fixture::new();
    let patch = "11111111-1111-4111-8111-111111111111";
    let dir = fixture.home.join("patches").join(patch);
    or_panic(fs::create_dir_all(&dir), "patch dir");
    or_panic(fs::write(dir.join("log.jsonl"), "not json\n"), "log");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    assert!(client.listed(patch).stuck.is_some());

    let error = client.pause(patch).expect_err("an unreadable log");

    assert_eq!(error.code, code::INTERNAL_ERROR, "{error:?}");
    assert!(error.message.contains("log.jsonl"), "{}", error.message);
    let text = or_panic(fs::read_to_string(dir.join("log.jsonl")), "log");
    assert_eq!(text, "not json\n");
}

#[test]
fn resume_carries_a_stuck_patch_again() {
    let fixture = Fixture::new();
    let patch = fixture.patch_cut_off("stuck");
    fixture.lock_log(&patch);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    eventually("the patch is stuck", || {
        client.listed(&patch).stuck.map(drop)
    });
    fixture.unlock_log(&patch);

    let resumed = or_panic(client.resume(&patch), "patch.resume");

    assert!(resumed.stuck.is_none(), "{resumed:?}");
    eventually("the patch carries on to its end", || {
        fixture
            .log_types(&patch)
            .contains(&"RunDone".to_string())
            .then_some(())
    });
    assert!(client.listed(&patch).stuck.is_none());
}
