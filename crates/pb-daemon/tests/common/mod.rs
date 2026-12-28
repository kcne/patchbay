//! A temp git repo and one `patchbayd serve`, driven over its socket: what the
//! integration tests share (#248). Each test file has `mod common;` and allows
//! what it doesn't use.

#![allow(dead_code)]

pub mod program;

use std::cell::OnceCell;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pb_core::{AskId, PatchEvent, PatchId, PatchStatus};
use pb_proto::{
    AnswerAction, AskAnswer, AskList, AskView, Line, LineAction, Method, PatchList, PatchStart,
    PatchStarted, PatchSummary, Request, RequestId, RpcError, WorkflowSource, code,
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
    shell: PathBuf,
    /// Set on the daemon after the fixture's own variables, so they win.
    /// `None` removes the variable.
    env: Vec<(String, Option<String>)>,
    /// What the daemon's stdin holds; `/dev/null` without it.
    stdin: Option<String>,
    /// Whether the daemon leads a process group of its own.
    own_group: bool,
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
        Self::with_shell(Path::new("/bin/sh"))
    }

    /// A fixture whose daemon runs with `SHELL` set to `shell` (login-shell warning test).
    pub fn with_shell(shell: &Path) -> Self {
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
            shell: shell.to_path_buf(),
            env: Vec::new(),
            stdin: None,
            own_group: false,
            _tmp: tmp,
            root,
            repo,
            home,
        }
    }

    /// The fixture, with `key=value` in the daemon's environment.
    pub fn with_env(mut self, key: &str, value: &str) -> Self {
        self.env.push((key.to_owned(), Some(value.to_owned())));
        self
    }

    /// The fixture, with `key` left out of the daemon's environment.
    pub fn without_env(mut self, key: &str) -> Self {
        self.env.push((key.to_owned(), None));
        self
    }

    /// The fixture, with `text` on the daemon's stdin.
    pub fn with_stdin(mut self, text: &str) -> Self {
        self.stdin = Some(text.to_owned());
        self
    }

    /// The fixture, with the daemon leading a process group, as one started in a
    /// terminal does: `signal_group` reaches what the terminal's Ctrl-C would.
    pub fn with_own_group(mut self) -> Self {
        self.own_group = true;
        self
    }

    /// Ends the daemon; the next `restart` or `start` serves again.
    pub fn stop(&mut self) {
        drop(self.daemon.take());
    }

    /// `restart`, then waits until the started patch asks or has closed: what
    /// recovery records is there to assert on.
    pub fn recover(&mut self) {
        self.restart();
        let patch = self.patch();
        self.connect().settle(patch, None);
    }

    /// Sends `signal` (`INT`, `KILL`…) to the daemon alone.
    pub fn signal(&self, signal: &str) {
        let pid = self.daemon_pid().to_string();
        let status = Command::new("kill")
            .args([format!("-{signal}"), pid])
            .status();
        assert!(or_panic(status, "kill did not run").success());
    }

    /// Sends `signal` to the daemon's process group (`with_own_group`).
    pub fn signal_group(&self, signal: &str) {
        assert!(self.own_group, "signal_group needs with_own_group");
        // `--`: procps' kill (Linux) reads `-<pid>` after `-INT` as an option.
        let status = Command::new("kill")
            .args([format!("-{signal}"), "--".to_owned()])
            .arg(format!("-{}", self.daemon_pid()))
            .status();
        assert!(or_panic(status, "kill did not run").success());
    }

    /// The exit code once the daemon ends (none if a signal killed it); one
    /// still running after `within` fails the test.
    pub fn exit_code_within(&mut self, within: Duration) -> Option<i32> {
        let Some(daemon) = self.daemon.get_mut() else {
            panic!("no daemon to wait for");
        };
        let deadline = Instant::now() + within;
        loop {
            if let Some(status) = or_panic(daemon.child.try_wait(), "wait") {
                return status.code();
            }
            assert!(
                Instant::now() < deadline,
                "patchbayd didn't end within {within:?}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn exit_code(&mut self) -> Option<i32> {
        self.exit_code_within(Duration::from_secs(30))
    }

    fn daemon_pid(&self) -> u32 {
        match self.daemon.get() {
            Some(daemon) => daemon.child.id(),
            None => panic!("no daemon to signal"),
        }
    }

    /// Sends `patch.start` as `start` does and returns at once, the patch still running.
    pub fn open(&self, workflow: &str, brief: &str) -> PatchId {
        self.serve();
        let params = self.start_params(workflow, brief, &[]);
        let patch = accepted(self.connect().start(params), "patch.start");
        let _ = self.patch.set(patch);
        patch
    }

    /// Sends `signal` (`INT`, `KILL`) to the daemon and waits for it to end: its
    /// exit code, none when the signal killed it. The next `restart` starts another.
    pub fn end_daemon(&mut self, signal: &str) -> Option<i32> {
        self.signal(signal);
        let code = self.exit_code();
        self.stop();
        code
    }

    /// The started patch.
    pub fn patch(&self) -> PatchId {
        match self.patch.get() {
            Some(patch) => *patch,
            None => panic!("no patch was started"),
        }
    }

    /// The started patch as `patch.list` shows it.
    pub fn summary(&self) -> PatchSummary {
        let patch = self.patch();
        self.connect().summary(patch)
    }

    /// `patch.resume` of `patch`.
    pub fn resume(&self, patch: PatchId) -> Result<PatchSummary, RpcError> {
        match self.connect().call(Method::PatchResume { patch }) {
            Line::Response(response) => Ok(or_panic(response.result_as(), "PatchSummary")),
            Line::Error(error) => Err(error.error),
            other => panic!("patch.resume: {other:?}"),
        }
    }

    /// Sends one line as it is and reads the daemon's answer to it.
    pub fn raw(&self, line: &str) -> Value {
        self.serve();
        let mut client = self.connect();
        or_panic(writeln!(client.stream, "{line}"), "write request");
        let mut text = String::new();
        or_panic(client.reader.read_line(&mut text), "read response");
        or_panic(serde_json::from_str(&text), "a JSON response")
    }

    /// What the daemon wrote to stderr: its `warning:` and `error:` lines.
    pub fn daemon_stderr(&self) -> String {
        fs::read_to_string(self.root.join("serve.err")).unwrap_or_default()
    }

    /// Ends the daemon and starts another on the same home: a restart.
    pub fn restart(&mut self) {
        drop(self.daemon.take());
        self.serve();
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
    /// has closed or finished, or after a refused start, fails the test.
    pub fn answer(&self, workflow: &str, brief: &str, input: &str) -> Started {
        self.answer_with_args(workflow, brief, input, &[])
    }

    /// `answer`, with `start`'s `args`.
    pub fn answer_with_args(
        &self,
        workflow: &str,
        brief: &str,
        input: &str,
        args: &[&str],
    ) -> Started {
        let (mut started, patch) = self.begin(workflow, brief, args);
        let Some(patch) = patch else {
            // The test expected an ask, and the start was refused.
            let unsent: Vec<&str> = input.lines().collect();
            assert!(
                unsent.is_empty(),
                "unsent lines after a refused start: {unsent:?}, {started:?}"
            );
            return started;
        };
        self.answer_lines(patch, input, &mut started);
        started
    }

    /// `answer` for the patch already started, say after a restart.
    pub fn answer_open(&self, input: &str) -> Started {
        let mut started = Started {
            refused: None,
            refusals: Vec::new(),
            open: Vec::new(),
        };
        self.answer_lines(self.patch(), input, &mut started);
        started
    }

    fn answer_lines(&self, patch: PatchId, input: &str, started: &mut Started) {
        let mut client = self.connect();
        let mut lines = input.lines();
        while let Some(line) = lines.next() {
            let asks = client.asks_of(patch);
            let Some(ask) = asks.first() else {
                let mut unsent = vec![line];
                unsent.extend(lines);
                panic!("unsent lines after the patch ended: {unsent:?}");
            };
            match client.send_line(ask, line, &self.repo, false) {
                Ok(()) => self.settle(&mut client, patch, ask.id),
                Err(refusal) if refusal.code == code::UNFINISHED_WORK => {
                    started.refusals.push(refusal);
                    // As the prompt does: `y` or `yes`, in any case, confirms; any other
                    // line declines and is used up; no line leaves the ask open.
                    let reply = lines.next().map(|reply| reply.trim().to_lowercase());
                    if let Some("y" | "yes") = reply.as_deref() {
                        match client.send_line(ask, line, &self.repo, true) {
                            Ok(()) => self.settle(&mut client, patch, ask.id),
                            Err(refusal) => started.refusals.push(refusal),
                        }
                    }
                }
                Err(refusal) => started.refusals.push(refusal),
            }
        }
        started.open = client.asks_of(patch);
    }

    /// Answers the patch's open ask with one line, as `patchbay answer` would; waits until
    /// the patch settles. Refusals go to the returned `Err`, the ask stays open.
    pub fn reply(&self, line: &str) -> Result<(), RpcError> {
        let Some(&patch) = self.patch.get() else {
            panic!("reply needs a started patch");
        };
        let mut client = self.connect();
        let asks = client.asks_of(patch);
        let Some(ask) = asks.first() else {
            panic!("reply needs an open ask");
        };
        client.send_line(ask, line, &self.repo, false)?;
        self.settle(&mut client, patch, ask.id);
        Ok(())
    }

    /// Sends `line` as the answer to `ask` and returns at once, the patch moving on.
    pub fn send(&self, ask: &AskView, line: &str) {
        let sent = self.connect().send_line(ask, line, &self.repo, false);
        or_panic(sent.map_err(|refusal| refusal.message), line);
    }

    /// The started patch's open asks (`ask.list`).
    pub fn open_asks(&self) -> Vec<AskView> {
        let Some(&patch) = self.patch.get() else {
            panic!("open_asks needs a started patch");
        };
        self.connect().asks_of(patch)
    }

    /// Waits for the state a person would come back to after answering `ask`
    /// and, when the answer closed the patch with delete, for the cleanup:
    /// the workdir removed, or the daemon's log saying it couldn't be, which
    /// records nothing.
    fn settle(&self, client: &mut Client, patch: PatchId, ask: AskId) {
        client.settle(patch, Some(ask));
        let log = self.home.join("patches").join(patch.to_string());
        eventually("the cleanup is done", || {
            let events = read_log(&log);
            let deleting = events
                .iter()
                .any(|e| e["type"] == "PatchClosed" && e["cleanup"] == "delete");
            let removed = events.iter().any(|e| e["type"] == "WorkdirRemoved");
            let failed = || self.daemon_log().contains("couldn't delete the workdir");
            (!deleting || removed || failed()).then_some(())
        });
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
                let _ = self.patch.set(patch);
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
        let mut command = Command::new(env!("CARGO_BIN_EXE_patchbayd"));
        command
            .arg("serve")
            .current_dir(&self.root)
            .env("PATCHBAY_HOME", &self.home)
            .env("PATCHBAY_EXIT_WITH", std::process::id().to_string())
            .env("HOME", self.root.join("login"))
            // Only the patch's Conductor: no step's `claude` runs.
            .env("PATCHBAY_CLAUDE", stand_in_claude(&self.root))
            // `/bin/sh` as the login shell by default, so steps don't run
            // the developer's own shell startup files.
            .env("SHELL", &self.shell)
            .env("PATCHBAY_TERM_AFTER_MS", "300")
            .env("PATCHBAY_KILL_AFTER_MS", "300")
            // A test never shows a real notification, whatever the shell exported.
            .env("PATCHBAY_NOTIFY", "0")
            .stdin(match self.stdin {
                Some(_) => Stdio::piped(),
                None => Stdio::null(),
            })
            .stdout(Stdio::null())
            .stderr(or_panic(
                File::create(self.root.join("serve.err")),
                "serve.err",
            ));
        if self.own_group {
            command.process_group(0);
        }
        for (key, value) in &self.env {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        let mut child = or_panic(command.spawn(), "serve did not run");
        if let (Some(text), Some(mut stdin)) = (&self.stdin, child.stdin.take()) {
            or_panic(stdin.write_all(text.as_bytes()), "daemon stdin");
        }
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
            workflow: Some(WorkflowSource {
                text: workflow.to_string(),
                path: file.display().to_string(),
            }),
            brief: brief.to_string(),
            name: None,
            branch: None,
            reuse_branch: false,
            autonomy: None,
        };
        let mut args = args.iter().map(|arg| arg.to_string());
        while let Some(arg) = args.next() {
            if arg == "--reuse-branch" {
                params.reuse_branch = true;
                continue;
            }
            let (flag, value) = match arg.split_once('=') {
                Some((flag, value)) => (flag.to_string(), value.to_string()),
                None => (arg, args.next().unwrap_or_default()),
            };
            match flag.as_str() {
                "--name" => params.name = Some(value),
                "--branch" => params.branch = Some(value),
                "--repo" => params.repo = value,
                "--autonomy" => {
                    let autonomy = serde_json::from_value(Value::String(value));
                    params.autonomy = Some(or_panic(autonomy, "--autonomy"));
                }
                other => panic!("no PatchStart field for {other}"),
            }
        }
        params
    }
}

/// Reads `line` as `patchbay answer` does and makes the `ask.answer` for `ask`;
/// a line that isn't an answer is a refusal, as the daemon's would be. A
/// follow-up's workflow is looked up as `patchbay answer` does, from `repo`.
fn line_answer(ask: &AskView, line: &str, repo: &Path) -> Result<AskAnswer, RpcError> {
    let read = pb_proto::read_answer(ask.kind, line).map_err(|error| refusal(error.to_string()))?;
    let action = match read.action {
        None => None,
        Some(LineAction::Action(action)) => Some(action),
        Some(LineAction::FollowUp { workflow }) => Some(AnswerAction::FollowUp {
            workflow: Some(workflow_source(&workflow, repo).map_err(refusal)?),
        }),
        Some(_) => panic!("answer lines of this kind aren't supported: {line:?}"),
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

fn refusal(message: String) -> RpcError {
    RpcError {
        code: code::INVALID_PARAMS,
        message,
        data: None,
    }
}

/// The workflow file `named` points to: a path when it has a `/` or ends in
/// `.toml` (relative to `repo`, where `patchbay` runs), else
/// `<repo>/.patchbay/workflows/<name>.toml`. As `pb-cli`'s lookup does.
fn workflow_source(named: &str, repo: &Path) -> Result<WorkflowSource, String> {
    let path = if named.contains('/') || named.ends_with(".toml") {
        repo.join(named)
    } else {
        let dir = repo.join(".patchbay").join("workflows");
        let path = dir.join(format!("{named}.toml"));
        if !path.is_file() {
            return Err(format!(
                "no workflow `{named}` in {}; it has: {}",
                dir.display(),
                workflow_names(&dir)
            ));
        }
        path
    };
    let text = fs::read_to_string(&path)
        .map_err(|error| format!("couldn't read {}: {error}", path.display()))?;
    let path = fs::canonicalize(&path).unwrap_or(path);
    Ok(WorkflowSource {
        text,
        path: path.display().to_string(),
    })
}

/// The workflows in `dir` by name, or `none`.
fn workflow_names(dir: &Path) -> String {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
                .filter_map(|path| Some(path.file_stem()?.to_string_lossy().into_owned()))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    if names.is_empty() {
        return "none".to_string();
    }
    names.join(", ")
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
        // One that has ended has no pid to signal.
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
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

    /// Sends `line` as the answer to `ask`; `confirm` is the person's yes to a
    /// delete over unfinished work.
    fn send_line(
        &mut self,
        ask: &AskView,
        line: &str,
        repo: &Path,
        confirm: bool,
    ) -> Result<(), RpcError> {
        let mut answer = line_answer(ask, line, repo)?;
        answer.confirm = confirm;
        self.answer_with(answer)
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

    fn summary(&mut self, patch: PatchId) -> PatchSummary {
        match self.call(Method::PatchList) {
            Line::Response(response) => {
                let patches = or_panic(response.result_as::<PatchList>(), "PatchList").patches;
                let listed = patches.into_iter().find(|p| p.id == patch);
                listed.unwrap_or_else(|| panic!("patch {patch} not listed"))
            }
            other => panic!("patch.list: {other:?}"),
        }
    }

    /// Waits until the patch has an open ask other than `answered`, has
    /// finished (D43), or is closed: the state a person would come back to.
    fn settle(&mut self, patch: PatchId, answered: Option<AskId>) {
        eventually("the patch asks or closes", || {
            let waiting = self
                .asks_of(patch)
                .iter()
                .any(|ask| Some(ask.id) != answered);
            let ended = matches!(
                self.summary(patch).status,
                PatchStatus::Closed | PatchStatus::Finished
            );
            (waiting || ended).then_some(())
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

/// A workflow file's one shell step `test`, which always fails.
pub fn shell_workflow(command: &str) -> String {
    format!(
        "name = \"Check\"\nstart = \"test\"\n\n[[step]]\nid = \"test\"\nkind = \"shell\"\ncommand = '''{command}\nexit 1'''\n"
    )
}

pub fn of_type<'a>(log: &'a [Value], event_type: &str) -> Vec<&'a Value> {
    log.iter()
        .filter(|event| event["type"] == event_type)
        .collect()
}

pub fn types(log: &[Value]) -> Vec<String> {
    log.iter()
        .map(|event| event["type"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// The line a fake `claude` starts with so the patch's Conductor (D53), told
/// apart by its system prompt, is none of its calls: it says nothing and
/// stays until it is ended.
pub const AS_CONDUCTOR: &str =
    "for a in \"$@\"; do [ \"$a\" = --append-system-prompt ] && exec cat > /dev/null; done\n";

/// A `claude` in `root` that is only the Conductor; any other use of it fails.
pub fn stand_in_claude(root: &Path) -> PathBuf {
    let path = root.join("stand-in-claude");
    script(
        &path,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = --version ]; then echo '2.1.296 (Claude Code)'; exit 0; fi\n\
             {AS_CONDUCTOR}exit 127\n"
        ),
    );
    path
}

/// An executable script at `path`.
pub fn script(path: &Path, text: &str) {
    or_panic(program::write(path, text), "script");
}

pub fn set_mode(path: &Path, mode: u32) {
    // A file is made runnable by `script`, never here.
    assert!(
        path.is_dir() || mode & 0o111 == 0,
        "use script() for {}",
        path.display()
    );
    or_panic(
        fs::set_permissions(path, fs::Permissions::from_mode(mode)),
        "set mode",
    );
}

/// Waits for a step or a script to make `path`.
pub fn wait_for_file(path: &Path) {
    eventually(&format!("{} is there", path.display()), || {
        path.exists().then_some(())
    });
}

/// What a call the test expects to be taken gives.
pub fn accepted<T>(result: Result<T, RpcError>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error:?}"),
    }
}
