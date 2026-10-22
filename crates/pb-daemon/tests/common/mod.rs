//! A temp git repo and one `patchbayd serve`, driven over its socket: what the
//! integration tests that used to run the foreground `patchbayd start` share
//! (#248). Each test file has `mod common;` and allows what it doesn't use.

#![allow(dead_code)]

use std::cell::OnceCell;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pb_core::{AskId, PatchEvent, PatchId, PatchStatus};
use pb_proto::{
    AskAnswer, AskList, AskView, Line, LineAction, Method, PatchList, PatchStart, PatchStarted,
    PatchSummary, Request, RequestId, RpcError, WorkflowSource, code,
};
use serde_json::Value;
use tempfile::TempDir;

/// A temp dir holding `repo/` (a git repo with one commit), `home/` (the
/// `PATCHBAY_HOME`), `login/` (the `HOME` the daemon sees) and the workflow
/// file. Short, canonical paths: a socket's path is at most 104 bytes on macOS.
/// The daemon starts with the first `start` and ends when the fixture drops,
/// whether the test passed or panicked.
pub struct Fixture {
    // Before `_tmp`: the daemon ends while its directory still exists.
    daemon: OnceCell<Daemon>,
    /// The patch `begin` started, for `reply`.
    patch: OnceCell<PatchId>,
    _tmp: TempDir,
    pub root: PathBuf,
    pub repo: PathBuf,
    pub home: PathBuf,
}

/// What a test asserts on instead of stdout: the refusal of `patch.start`,
/// the refusals of answer lines in order, and the asks left open (`ask.list`).
#[derive(Debug)]
pub struct Started {
    pub refused: Option<RpcError>,
    pub refusals: Vec<RpcError>,
    pub open: Vec<AskView>,
}

impl Fixture {
    pub fn new() -> Self {
        let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
        let root = or_panic(tmp.path().canonicalize(), "canonical temp dir");
        let (repo, home) = (root.join("repo"), root.join("home"));
        or_panic(fs::create_dir(&repo), "repo dir");
        or_panic(fs::create_dir(root.join("login")), "login dir");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        Self {
            daemon: OnceCell::new(),
            patch: OnceCell::new(),
            _tmp: tmp,
            root,
            repo,
            home,
        }
    }

    /// Sends `patch.start` for `workflow` (written to `check.toml`) and `brief`;
    /// `args` map to `PatchStart` fields: `--name`, `--branch`, `--repo`, as
    /// `--flag value` or `--flag=value`. Returns once the patch waits on an
    /// ask or closed.
    pub fn start(&self, workflow: &str, brief: &str, args: &[&str]) -> Started {
        self.begin(workflow, brief, args).0
    }

    /// `start`, then answers each open ask with the next line of `input`, as
    /// `patchbay answer` would: a line `read_answer` or the daemon refuses
    /// leaves the same ask open for the next line. A line left once the patch
    /// has closed, or after a refused start, fails the test.
    pub fn answer(&self, workflow: &str, brief: &str, input: &str) -> Started {
        let (mut started, patch) = self.begin(workflow, brief, &[]);
        let Some(patch) = patch else {
            // The test expected an ask, and the start was refused.
            let unsent: Vec<&str> = input.lines().collect();
            assert!(
                unsent.is_empty(),
                "unsent lines after a refused start: {unsent:?}, {started:?}"
            );
            return started;
        };
        let mut client = self.connect();
        let mut lines = input.lines();
        while let Some(line) = lines.next() {
            let asks = client.asks_of(patch);
            let Some(ask) = asks.first() else {
                let mut unsent = vec![line];
                unsent.extend(lines);
                panic!("unsent lines after the patch closed: {unsent:?}");
            };
            let answer = match line_answer(ask, line) {
                Ok(answer) => answer,
                Err(refusal) => {
                    started.refusals.push(refusal);
                    continue;
                }
            };
            match client.answer_with(answer) {
                Ok(()) => client.settle(patch, Some(ask.id)),
                Err(refusal) => started.refusals.push(refusal),
            }
        }
        started.open = client.asks_of(patch);
        started
    }

    /// Answers the patch's open ask with one line, as `patchbay answer` would; waits until
    /// the patch settles. Refusals go to the returned `Err`, the ask stays open.
    pub fn reply(&self, line: &str) -> Result<(), RpcError> {
        todo!("reply {line}")
    }

    /// A fixture whose daemon runs with `SHELL` set to `shell` (login-shell warning test).
    pub fn with_shell(shell: &Path) -> Self {
        todo!("with_shell {shell:?}")
    }

    /// The one patch's `log.jsonl`, one JSON value per line.
    pub fn log(&self) -> Vec<Value> {
        let patches = self.home.join("patches");
        let dirs: Vec<PathBuf> = or_panic(fs::read_dir(&patches), "patches dir")
            .map(|entry| or_panic(entry, "patch dir").path())
            .collect();
        assert_eq!(dirs.len(), 1, "one patch: {dirs:?}");
        read_log(&dirs[0])
    }

    /// Every patch's log, one per `patches/<id>/log.jsonl`.
    pub fn logs(&self) -> Vec<Vec<Value>> {
        let patches = self.home.join("patches");
        or_panic(fs::read_dir(&patches), "patches dir")
            .map(|entry| read_log(&or_panic(entry, "patch dir").path()))
            .collect()
    }

    pub fn events(&self) -> Vec<PatchEvent> {
        self.log()
            .into_iter()
            .map(|json| or_panic(PatchEvent::from_json(json), "a patch event"))
            .collect()
    }

    /// What the daemon wrote to `patchbayd.log`: its warnings and errors.
    pub fn daemon_log(&self) -> String {
        fs::read_to_string(self.home.join("patchbayd.log")).unwrap_or_default()
    }

    /// Sends the start, waits for the patch to settle; the patch if it opened.
    fn begin(&self, workflow: &str, brief: &str, args: &[&str]) -> (Started, Option<PatchId>) {
        self.serve();
        let params = self.start_params(workflow, brief, args);
        let mut client = self.connect();
        match client.start(params) {
            Err(refused) => {
                let started = Started {
                    refused: Some(refused),
                    refusals: Vec::new(),
                    open: Vec::new(),
                };
                (started, None)
            }
            Ok(patch) => {
                client.settle(patch, None);
                let started = Started {
                    refused: None,
                    refusals: Vec::new(),
                    open: client.asks_of(patch),
                };
                (started, Some(patch))
            }
        }
    }

    /// `patchbayd serve`, once its socket answers. The guard exists before the
    /// wait: a socket that never answers fails the test and still ends the
    /// daemon. A daemon that exits first fails the test with its stderr.
    fn serve(&self) {
        if self.daemon.get().is_some() {
            return;
        }
        let child = or_panic(
            Command::new(env!("CARGO_BIN_EXE_patchbayd"))
                .arg("serve")
                .current_dir(&self.root)
                .env("PATCHBAY_HOME", &self.home)
                .env("HOME", self.root.join("login"))
                // As on a machine without `claude`.
                .env("PATCHBAY_CLAUDE", self.root.join("no-such-claude"))
                // `/bin/sh` as the login shell, so steps don't run the
                // developer's own shell startup files.
                .env("SHELL", "/bin/sh")
                .env("PATCHBAY_TERM_AFTER_MS", "300")
                .env("PATCHBAY_KILL_AFTER_MS", "300")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(or_panic(
                    File::create(self.root.join("serve.err")),
                    "serve.err",
                ))
                .spawn(),
            "serve did not run",
        );
        let mut daemon = Daemon { child };
        let socket = self.home.join("patchbayd.sock");
        eventually("the socket answers", || {
            if let Ok(Some(status)) = daemon.child.try_wait() {
                let err = fs::read_to_string(self.root.join("serve.err")).unwrap_or_default();
                panic!("serve exited ({status}) before its socket answered: {err}");
            }
            UnixStream::connect(&socket).ok().map(drop)
        });
        let _ = self.daemon.set(daemon);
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

    fn start_params(&self, workflow: &str, brief: &str, args: &[&str]) -> PatchStart {
        let file = self.root.join("check.toml");
        or_panic(fs::write(&file, workflow), "workflow file");
        let mut params = PatchStart {
            repo: self.repo.display().to_string(),
            workflow: WorkflowSource {
                text: workflow.to_string(),
                path: file.display().to_string(),
            },
            brief: brief.to_string(),
            name: None,
            branch: None,
            autonomy: None,
        };
        let mut args = args.iter().map(|arg| arg.to_string());
        while let Some(arg) = args.next() {
            let (flag, value) = match arg.split_once('=') {
                Some((flag, value)) => (flag.to_string(), value.to_string()),
                None => (arg, args.next().unwrap_or_default()),
            };
            match flag.as_str() {
                "--name" => params.name = Some(value),
                "--branch" => params.branch = Some(value),
                "--repo" => params.repo = value,
                other => panic!("no PatchStart field for {other}"),
            }
        }
        params
    }
}

/// Reads `line` as `patchbay answer` does and makes the `ask.answer` for `ask`;
/// a line that isn't an answer is a refusal, as the daemon's would be.
fn line_answer(ask: &AskView, line: &str) -> Result<AskAnswer, RpcError> {
    let read = pb_proto::read_answer(ask.kind, line).map_err(|error| RpcError {
        code: code::INVALID_PARAMS,
        message: error.to_string(),
        data: None,
    })?;
    let action = match read.action {
        None => None,
        Some(LineAction::Action(action)) => Some(action),
        // A Follow up needs the workflow's text: the tests that use one are #261's.
        Some(_) => panic!("answer lines that follow up aren't supported yet: {line:?}"),
    };
    Ok(AskAnswer {
        ask: ask.id,
        choice: None,
        text: read.text,
        action,
        review: read.review,
        confirm: false,
    })
}

fn read_log(patch_dir: &Path) -> Vec<Value> {
    let text = or_panic(fs::read_to_string(patch_dir.join("log.jsonl")), "log.jsonl");
    assert!(text.ends_with('\n'), "every line is whole: {text}");
    text.lines()
        .map(|line| or_panic(serde_json::from_str(line), "a JSON line"))
        .collect()
}

/// A spawned `patchbayd serve`; killed when the fixture drops.
struct Daemon {
    child: Child,
}

/// SIGTERM first, so the daemon ends its running steps; SIGKILL if it hangs.
impl Drop for Daemon {
    fn drop(&mut self) {
        let pid = self.child.id().to_string();
        let _ = Command::new("kill").args(["-TERM", &pid]).status();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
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

    fn start(&mut self, params: PatchStart) -> Result<PatchId, RpcError> {
        match self.call(Method::PatchStart(params)) {
            Line::Response(response) => {
                Ok(or_panic(response.result_as::<PatchStarted>(), "PatchStarted").patch)
            }
            Line::Error(error) => Err(error.error),
            other => panic!("patch.start: {other:?}"),
        }
    }

    /// `ask.list`: every open ask of `patch`.
    fn asks_of(&mut self, patch: PatchId) -> Vec<AskView> {
        match self.call(Method::AskList) {
            Line::Response(response) => or_panic(response.result_as::<AskList>(), "AskList")
                .asks
                .into_iter()
                .filter(|ask| ask.patch == patch)
                .collect(),
            other => panic!("ask.list: {other:?}"),
        }
    }

    fn answer_with(&mut self, params: AskAnswer) -> Result<(), RpcError> {
        match self.call(Method::AskAnswer(params)) {
            Line::Response(response) => {
                assert_eq!(response.result, serde_json::json!({}), "{response:?}");
                Ok(())
            }
            Line::Error(error) => Err(error.error),
            other => panic!("ask.answer: {other:?}"),
        }
    }

    fn status(&mut self, patch: PatchId) -> PatchStatus {
        match self.call(Method::PatchList) {
            Line::Response(response) => {
                let patches = or_panic(response.result_as::<PatchList>(), "PatchList").patches;
                let listed: Option<&PatchSummary> = patches.iter().find(|p| p.id == patch);
                listed.map_or_else(|| panic!("patch {patch} not listed"), |p| p.status)
            }
            other => panic!("patch.list: {other:?}"),
        }
    }

    /// Waits until the patch has an open ask other than `answered`, or is
    /// closed: the state a person would come back to.
    fn settle(&mut self, patch: PatchId, answered: Option<AskId>) {
        eventually("the patch asks or closes", || {
            let waiting = self
                .asks_of(patch)
                .iter()
                .any(|ask| Some(ask.id) != answered);
            (waiting || self.status(patch) == PatchStatus::Closed).then_some(())
        });
    }
}

/// Polls `check` until it gives a value; a hang fails the test.
pub fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "never: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

pub fn or_panic<T, E: std::fmt::Display>(result: Result<T, E>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error}"),
    }
}

/// Runs git in `dir` with a local identity, never the user's global one.
pub fn git(dir: &Path, args: &[&str]) {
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
