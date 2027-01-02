//! `patchbayd serve`'s patch methods over its socket: `patch.start`,
//! `patch.pause` and `patch.resume` (#225). The real binary on a temp
//! `PATCHBAY_HOME` with a fake `claude` (`PATCHBAY_CLAUDE`).

#[path = "common/program.rs"]
mod program;

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use pb_core::{AskId, HarnessId, PatchId, PatchStatus, RunKey, TerminalId, TerminalKind};
use pb_proto::{
    AnswerAction, AskAnswer, AskList, AskView, Cleanup, DiffView, ErrorData, Event, EventBody,
    Handoff, InitializeParams, Line, Method, PROTOCOL_VERSION, PatchDiff, PatchInterrupt,
    PatchList, PatchStart, PatchStarted, PatchSummary, PatchView, RecordingLine, Request,
    RequestId, Resolution, RpcError, RunHookParams, RunHookResult, RunState, Subscribe,
    TerminalClose, TerminalInput, TerminalOpen, TerminalOpenedResult, TerminalResize, Topic,
    Unsubscribe, WorkflowEntry, WorkflowList, WorkflowSource, code,
};
use serde_json::Value;
use tempfile::TempDir;
use uuid::Uuid;

const SESSION: &str = "44444444-4444-4444-8444-444444444444";

/// One agent step `work`, no edges.
const AGENT: &str = "name = \"Work\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\n";

/// Shell that writes a handoff with a filled section to `$PATCHBAY_HANDOFF`
/// and reports `fail`: a success end only finishes the phase, and these tests
/// need the `next` ask.
const WRITE_HANDOFF: &str = "mkdir -p \"$(dirname \"$PATCHBAY_HANDOFF\")\"\nprintf '## Summary\\nDone.\\n' > \"$PATCHBAY_HANDOFF\"\nprintf '{\"run\":\"%s\",\"outcome\":\"fail\"}' \"$PATCHBAY_RUN\" > \"$PATCHBAY_HANDOFF.outcome.json\"";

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
    /// The `patchbayd` the fixture runs.
    program: PathBuf,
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
        let fixture = Self {
            _tmp: tmp,
            root,
            repo,
            home,
            claude,
            program: PathBuf::from(env!("CARGO_BIN_EXE_patchbayd")),
        };
        // A `claude` that is only the Conductor, until a test writes its own.
        fixture.fake("exit 127");
        fixture
    }

    /// Runs a copy of `patchbayd` with a `patchbay` beside it, as installed:
    /// the cargo test build does not always have built the CLI.
    fn installed(mut self) -> Self {
        let bin = self.root.join("bin");
        or_panic(fs::create_dir(&bin), "bin dir");
        let program = bin.join("patchbayd");
        or_panic(program::link(&self.program, &program), "copy patchbayd");
        or_panic(fs::write(bin.join("patchbay"), ""), "patchbay stand-in");
        self.program = program;
        self
    }

    /// Writes the fake `claude`. Before `body` runs it records call `$n`'s argv
    /// (NUL-separated) in `calls/argv-$n`. In a run's terminal `session_ends
    /// <reply>` plays the hooks a session ends with, and `--version` is
    /// answered without counting as a call.
    ///
    /// The patch's Conductor is told apart by its system prompt and is no
    /// call of `body`'s: its argv goes to `calls/conductor-$m` and it runs
    /// [`Fixture::conductor`]'s script, which by default says nothing and
    /// stays until it is ended. A script that begins its session, as `claude`
    /// does at the first message, says so with `begins`; `submits` and
    /// `stops` do it themselves. `mkdir` claims `$m`, so two Conductors launched
    /// at once, as after a restart, never share a number.
    fn fake(&self, body: &str) {
        let calls = self.root.join("calls");
        let ending = self.write_session_ending();
        let hooks = self.write_conductor_hooks();
        let conductor = self.root.join("conductor.sh");
        if !conductor.exists() {
            self.conductor("begins\nexec cat > /dev/null");
        }
        let text = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = --version ]; then echo '2.1.296 (Claude Code)'; exit 0; fi\n\
             {ending}\n\
             {hooks}\n\
             for a in \"$@\"; do\n\
             if [ \"$a\" = --append-system-prompt ]; then\n\
             m=1\n\
             until mkdir {calls}/launch-$m 2>/dev/null; do m=$((m+1)); done\n\
             sid=; prev=\n\
             for a in \"$@\"; do case \"$prev\" in --session-id|--resume) sid=$a;; esac; prev=$a; done\n\
             for a in \"$@\"; do printf '%s\\0' \"$a\"; done > {calls}/starting-$m\n\
             mv {calls}/starting-$m {calls}/conductor-$m\n\
             . {conductor}\n\
             exit\n\
             fi\n\
             done\n\
             n=1\n\
             while [ -e {calls}/argv-$n ]; do n=$((n+1)); done\n\
             for a in \"$@\"; do printf '%s\\0' \"$a\"; done > {calls}/argv-$n\n\
             [ -t 0 ] || cat > /dev/null\n\
             {body}\n",
            calls = calls.display(),
            conductor = conductor.display()
        );
        or_panic(program::write(&self.claude, text), "fake claude");
    }

    /// What the Conductor's launch of the fake `claude` runs, sourced with its
    /// arguments and `$m`, its launch's number.
    fn conductor(&self, script: &str) {
        or_panic(
            fs::write(self.root.join("conductor.sh"), script),
            "the Conductor's script",
        );
    }

    /// A Conductor that answers `reply` to each message, its first included,
    /// and notes what was typed into it in `calls/typed`.
    fn converse(&self, reply: &str) {
        let typed = self.root.join("calls").join("typed");
        self.conductor(&format!(
            "message=; seen=\n\
             for a in \"$@\"; do [ \"$seen\" ] && message=$a; [ \"$a\" = -- ] && seen=1; done\n\
             if [ \"$message\" ]; then submits \"$message\"; stops '{reply}'; fi\n\
             while IFS= read -r line; do\n\
             line=$(printf '%s' \"$line\" | tr -d '\\033' | sed 's/\\[20[01]~//g')\n\
             [ \"$line\" ] || continue\n\
             printf '%s\\n' \"$line\" >> {}\n\
             submits \"$line\"; stops '{reply}'\n\
             done",
            typed.display()
        ));
    }

    /// The shell functions `submits <prompt>` and `stops <reply>`, which send
    /// a session's `UserPromptSubmit` and `Stop` hooks. As in `claude`, a turn
    /// that `stops` is over with the line that all `Stop` hooks ran, which
    /// `stopping <reply>` leaves out and `hooks_ran` writes.
    fn write_conductor_hooks(&self) -> String {
        let submits = self.write_hook_lines(
            "submit-hook",
            &[(
                "user-prompt-submit",
                serde_json::json!({"prompt": "@TEXT@", "transcript_path": self.transcript()}),
            )],
        );
        let stopping = self.write_hook_lines(
            "stop-hook",
            &[(
                "stop",
                serde_json::json!({
                    "last_assistant_message": "@TEXT@", "transcript_path": self.transcript(),
                }),
            )],
        );
        let ran = r#"writes '"type":"system","subtype":"stop_hook_summary","hookCount":1,"hookErrors":[],"hookAdditionalContext":[],"preventedContinuation":false'"#;
        let arms = self.write_wakes();
        // `claude` writes a session's transcript once it got a message, and
        // only then can `--resume` find it.
        let begins = "[ \"$sid\" ] || return 0; mkdir -p \"$HOME/.claude/projects/fake\"; : >> \"$HOME/.claude/projects/fake/$sid.jsonl\"";
        format!(
            "begins() {{ {begins}; }}\nsubmits() {{ begins; {submits}; }}\n\
             {}\nstopping() {{ begins; {stopping}; }}\n\
             hooks_ran() {{ [ \"$sid\" ] || return 0; {ran}; }}\n\
             stops() {{ stopping \"$1\"; hooks_ran; }}\n\
             {arms}",
            writes_lines()
        )
    }

    /// Writes [`WAKES`] and its request lines, and returns the shell function
    /// `arms`, which starts a wake hook beside the script.
    fn write_wakes(&self) -> String {
        let wakes = self.root.join("wakes.pl");
        or_panic(fs::write(&wakes, WAKES), "the wake hook");
        let initialize = Method::Initialize(InitializeParams {
            client: "patchbay-hook".to_string(),
            protocol_version: PROTOCOL_VERSION,
            token: Some("@TOKEN@".to_string()),
        });
        let hook = Method::RunHook(RunHookParams::new(
            HarnessId::ClaudeCode,
            "@EVENT@",
            serde_json::json!("@PAYLOAD@"),
        ));
        let lines: String = [initialize, hook]
            .into_iter()
            .zip(1..)
            .map(|(method, id)| {
                let id = RequestId::Number(id);
                let request = Line::Request(Request { id, method });
                or_panic(pb_proto::to_line(&request), "request line") + "\n"
            })
            .collect();
        let requests = self.root.join("wake-requests");
        or_panic(fs::write(&requests, lines), "the wake requests");
        let calls = self.root.join("calls");
        format!(
            "arms() {{ perl {} {} {calls} \"$HOME/.claude/projects/fake/$sid.jsonl\" \"$sid\" </dev/null >>{calls}/wake.log 2>&1 & }}",
            wakes.display(),
            requests.display(),
            calls = calls.display(),
        )
    }

    /// Where a fake Conductor's transcript is, its session as `@SID@`.
    fn transcript(&self) -> PathBuf {
        self.root.join("login/.claude/projects/fake/@SID@.jsonl")
    }

    /// Writes the request lines of `hooks`, and returns the command that sends
    /// them with `$1` in place of `@TEXT@` and `$sid` of `@SID@`. Each line waits for its answer.
    fn write_hook_lines(&self, file: &str, hooks: &[(&str, Value)]) -> String {
        let initialize = Method::Initialize(InitializeParams {
            client: "patchbay-hook".to_string(),
            protocol_version: PROTOCOL_VERSION,
            token: Some("@TOKEN@".to_string()),
        });
        let methods = std::iter::once(initialize).chain(hooks.iter().map(|(event, payload)| {
            Method::RunHook(RunHookParams::new(
                HarnessId::ClaudeCode,
                *event,
                payload.clone(),
            ))
        }));
        let lines: String = (1..)
            .zip(methods)
            .map(|(id, method)| {
                let id = RequestId::Number(id);
                let request = Line::Request(Request { id, method });
                or_panic(pb_proto::to_line(&request), "request line") + "\n"
            })
            .collect();
        let path = self.root.join(file);
        or_panic(fs::write(&path, lines), "the hook lines");
        let send = "use IO::Socket::UNIX; $s = IO::Socket::UNIX->new(Peer => $ENV{PATCHBAY_SOCKET}) or die; while (<STDIN>) { print $s $_; defined(<$s>) or die }";
        format!(
            "sed \"s/@TOKEN@/$PATCHBAY_TOKEN/; s/@TEXT@/$1/; s/@SID@/$sid/g\" {} | perl -e '{send}'",
            path.display()
        )
    }

    /// Writes the lines a session's last `Stop` and its `SessionEnd` send, and
    /// returns the shell function `session_ends <reply>` that sends them.
    fn write_session_ending(&self) -> String {
        let send = self.write_hook_lines(
            "session-ending",
            &[
                (
                    "stop",
                    serde_json::json!({"last_assistant_message": "@TEXT@"}),
                ),
                ("session-end", serde_json::json!({})),
            ],
        );
        format!("session_ends() {{ {send}; }}")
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
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .current_dir(&self.repo)
            .env("PATCHBAY_HOME", &self.home)
            // A test never shows a real notification.
            .env("PATCHBAY_NOTIFY", "0")
            .env("PATCHBAY_EXIT_WITH", std::process::id().to_string())
            .env("HOME", self.root.join("login"))
            .env("PATCHBAY_CLAUDE", &self.claude)
            .env("SHELL", "/bin/sh")
            .env("PATCHBAY_TERM_AFTER_MS", "300")
            .env("PATCHBAY_KILL_AFTER_MS", "300")
            .env("PATCHBAY_WAKE_AGE_MS", "300");
        command
    }

    /// `patchbayd serve`, once its socket answers.
    fn serve(&self) -> Daemon {
        self.serve_with(&[])
    }

    /// `patchbayd serve` with `env` set on top of the fixture's own.
    fn serve_with(&self, env: &[(&str, &Path)]) -> Daemon {
        let mut command = self.command(&["serve"]);
        command.envs(env.iter().copied());
        // A killed daemon's child can still hold the old listener, which would
        // answer in the new daemon's place: only a new file means it is up.
        let socket = self.home.join("patchbayd.sock");
        let _ = fs::remove_file(&socket);
        let child = or_panic(
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(or_panic(
                    File::create(self.root.join("serve.err")),
                    "stderr",
                ))
                .spawn(),
            "serve did not run",
        );
        // Guarded before the wait: a socket that never answers fails the test.
        let mut daemon = Daemon { child };
        eventually("the socket answers", || {
            if let Some(status) = or_panic(daemon.child.try_wait(), "serve's status") {
                let said = fs::read_to_string(self.root.join("serve.err")).unwrap_or_default();
                panic!("serve ended with {status}: {said}");
            }
            UnixStream::connect(&socket).ok().map(drop)
        });
        daemon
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
            workflow: Some(WorkflowSource {
                text: workflow.to_string(),
                path: "flow.toml".to_string(),
            }),
            brief: brief.to_string(),
            name: None,
            branch: None,
            reuse_branch: false,
            autonomy: None,
        }
    }

    /// A `patch.start` of `brief` with no workflow: a session.
    fn start_session(&self, brief: &str) -> PatchStart {
        PatchStart {
            workflow: None,
            ..self.start_params("", brief)
        }
    }

    /// A fake `claude` whose session answers `reply` to each message.
    fn fake_session(&self, reply: &str) {
        self.converse(reply);
        self.fake(&format!("session_ends '{reply}'"));
    }

    /// Conductor launch `m`'s argv (1-based), once there is one.
    fn conductor_argv(&self, m: u32) -> Vec<String> {
        let path = self.root.join("calls").join(format!("conductor-{m}"));
        eventually("the Conductor was launched", || fs::read(&path).ok())
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect()
    }

    fn conductor_launches(&self) -> u32 {
        (1..)
            .take_while(|m| {
                self.root
                    .join("calls")
                    .join(format!("conductor-{m}"))
                    .exists()
            })
            .count()
            .try_into()
            .unwrap_or(u32::MAX)
    }

    /// The lines typed into a [`Fixture::converse`] Conductor.
    fn typed(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("calls").join("typed"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// What the daemon wrote to `patchbayd.log`: its warnings and errors.
    fn daemon_log(&self) -> String {
        fs::read_to_string(self.home.join("patchbayd.log")).unwrap_or_default()
    }

    fn log_path(&self, patch: &str) -> PathBuf {
        self.home.join("patches").join(patch).join("log.jsonl")
    }

    fn log(&self, patch: &str) -> Vec<Value> {
        let text = or_panic(fs::read_to_string(self.log_path(patch)), "log.jsonl");
        // The daemon may be mid-write: a line counts once its newline is there.
        text.split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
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
    /// first step leaves it. Made before any other patch: the daemon that
    /// starts it would carry those on too.
    fn patch_cut_off(&self, name: &str) -> String {
        let step = self.root.join(format!("{name}.step"));
        let flow = format!(
            "name = \"Check\"\nstart = \"test\"\n\n[[step]]\nid = \"test\"\nkind = \"shell\"\ncommand = '''echo $$ > {}; sleep 1\nexit 1'''\n",
            step.display()
        );
        let mut daemon = self.serve();
        let mut params = self.start_params(&flow, name);
        params.name = Some(name.to_string());
        let patch = or_panic(self.connect().start(params), "patch.start");
        let pid = eventually("the step runs", || {
            fs::read_to_string(&step)
                .ok()
                .filter(|pid| pid.ends_with('\n'))
        });
        or_panic(daemon.child.kill(), "kill serve");
        or_panic(daemon.child.wait(), "wait serve");
        // The killed daemon's step has no one left to end it: end its group.
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", pid.trim())])
            .status();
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

    fn close(
        &mut self,
        patch: &str,
        resolution: Resolution,
        cleanup: Cleanup,
        confirm: bool,
    ) -> Result<PatchSummary, RpcError> {
        self.summary(Method::PatchClose(pb_proto::PatchClose {
            patch: patch_id(patch),
            resolution,
            cleanup,
            confirm,
        }))
    }

    fn continue_with(&mut self, patch: &str, text: &str) -> Result<PatchSummary, RpcError> {
        self.summary(Method::PatchContinue(pb_proto::PatchContinue {
            patch: patch_id(patch),
            text: text.to_string(),
        }))
    }

    fn follow_up(
        &mut self,
        patch: &str,
        workflow: Option<WorkflowSource>,
        text: &str,
    ) -> Result<PatchSummary, RpcError> {
        self.summary(Method::PatchFollowUp(pb_proto::PatchFollowUp {
            patch: patch_id(patch),
            workflow,
            text: text.to_string(),
        }))
    }

    fn reopen(&mut self, patch: &str) -> Result<PatchSummary, RpcError> {
        self.summary(Method::PatchReopen {
            patch: patch_id(patch),
        })
    }

    fn forget(&mut self, patch: &str) -> Result<(), RpcError> {
        match self.call(Method::PatchForget {
            patch: patch_id(patch),
        }) {
            Line::Response(_) => Ok(()),
            Line::Error(error) => Err(error.error),
            other => panic!("unexpected: {other:?}"),
        }
    }

    fn interrupt(&mut self, patch: &str, run: Option<&str>) -> Result<(), RpcError> {
        let run = run.map(|run| or_panic(run.parse::<RunKey>(), "a run key"));
        let params = PatchInterrupt::new(patch_id(patch), run);
        match self.call(Method::PatchInterrupt(params)) {
            Line::Response(_) => Ok(()),
            Line::Error(error) => Err(error.error),
            other => panic!("patch.interrupt: {other:?}"),
        }
    }

    fn summary(&mut self, method: Method) -> Result<PatchSummary, RpcError> {
        match self.call(method) {
            Line::Response(response) => Ok(or_panic(response.result_as(), "PatchSummary")),
            Line::Error(error) => Err(error.error),
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// `initialize` as `client`.
    fn initialize(&mut self, client: &str) {
        let line = self.call(Method::Initialize(InitializeParams {
            client: client.to_string(),
            protocol_version: PROTOCOL_VERSION,
            token: None,
        }));
        assert!(matches!(line, Line::Response(_)), "initialize: {line:?}");
    }

    /// `initialize` as a run's worker, with the token its terminal was given.
    fn initialize_with(&mut self, token: &str) -> Line {
        self.call(Method::Initialize(InitializeParams {
            client: "patchbay-hook".to_string(),
            protocol_version: PROTOCOL_VERSION,
            token: Some(token.to_string()),
        }))
    }

    /// `run.hook` for Claude Code's `event`: the reply to print, if any.
    fn hook(&mut self, event: &str) -> Result<Option<Value>, RpcError> {
        let params = RunHookParams::new(HarnessId::ClaudeCode, event, serde_json::json!({}));
        match self.call(Method::RunHook(params)) {
            Line::Response(response) => {
                Ok(or_panic(response.result_as::<RunHookResult>(), "RunHookResult").reply)
            }
            Line::Error(error) => Err(error.error),
            other => panic!("run.hook: {other:?}"),
        }
    }

    /// `run.hook` for `event` with `payload`: the reply to print, if any.
    fn hook_with(&mut self, event: &str, payload: Value) -> Result<Option<Value>, RpcError> {
        let params = RunHookParams::new(HarnessId::ClaudeCode, event, payload);
        match self.call(Method::RunHook(params)) {
            Line::Response(response) => {
                Ok(or_panic(response.result_as::<RunHookResult>(), "RunHookResult").reply)
            }
            Line::Error(error) => Err(error.error),
            other => panic!("run.hook: {other:?}"),
        }
    }

    /// `ask.list`.
    fn asks(&mut self) -> Vec<AskView> {
        match self.call(Method::AskList) {
            Line::Response(response) => or_panic(response.result_as::<AskList>(), "AskList").asks,
            other => panic!("ask.list: {other:?}"),
        }
    }

    /// `ask.answer` with `action`.
    fn answer(&mut self, ask: AskId, action: AnswerAction) -> Result<(), RpcError> {
        self.answer_with(AskAnswer {
            ask,
            choice: None,
            text: None,
            action: Some(action),
            review: None,
            confirm: false,
        })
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

    /// The patch's open ask, once it has one.
    fn ask_of(&mut self, patch: &str) -> AskView {
        eventually("the patch has an open ask", || {
            self.asks()
                .into_iter()
                .find(|ask| ask.patch.to_string() == patch)
        })
    }

    fn list(&mut self) -> Vec<PatchSummary> {
        match self.call(Method::PatchList) {
            Line::Response(response) => {
                or_panic(response.result_as::<PatchList>(), "PatchList").patches
            }
            other => panic!("patch.list: {other:?}"),
        }
    }

    /// `subscribe` to `topics`; the snapshots arrive as events.
    fn subscribe(&mut self, topics: Vec<Topic>) -> Result<(), RpcError> {
        self.subscribe_since(topics, None)
    }

    fn subscribe_since(&mut self, topics: Vec<Topic>, since: Option<u64>) -> Result<(), RpcError> {
        match self.call(Method::Subscribe(Subscribe { topics, since })) {
            Line::Response(response) => {
                assert_eq!(response.result, serde_json::json!({}), "{response:?}");
                Ok(())
            }
            Line::Error(error) => Err(error.error),
            other => panic!("subscribe: {other:?}"),
        }
    }

    /// `unsubscribe` from `topics`, with the events that arrived before the reply.
    fn unsubscribe(&mut self, topics: Vec<Topic>) -> (Result<(), RpcError>, Vec<Event>) {
        let (line, events) = self.call_with_events(Method::Unsubscribe(Unsubscribe { topics }));
        match line {
            Line::Response(response) => {
                assert_eq!(response.result, serde_json::json!({}), "{response:?}");
                (Ok(()), events)
            }
            Line::Error(error) => (Err(error.error), events),
            other => panic!("unsubscribe: {other:?}"),
        }
    }

    /// The next line, which must be an event.
    fn event(&mut self) -> Event {
        match self.line() {
            Line::Notification(pb_proto::Notification::Event(event)) => event,
            other => panic!("expected an event: {other:?}"),
        }
    }

    fn line(&mut self) -> Line {
        or_panic(
            self.stream.set_read_timeout(Some(Duration::from_secs(30))),
            "read timeout",
        );
        let mut text = String::new();
        or_panic(self.reader.read_line(&mut text), "read line");
        or_panic(pb_proto::from_line(text.trim_end()), "line")
    }

    /// Reads events until a `patches` snapshot `wanted` accepts.
    fn patches_until(&mut self, wanted: impl Fn(&[PatchSummary]) -> bool) -> Vec<PatchSummary> {
        loop {
            if let EventBody::Patches(patches) = self.event().body
                && wanted(&patches)
            {
                return patches;
            }
        }
    }

    /// Reads events until an `asks` snapshot `wanted` accepts.
    fn asks_until(&mut self, wanted: impl Fn(&[AskView]) -> bool) -> Vec<AskView> {
        loop {
            if let EventBody::Asks(asks) = self.event().body
                && wanted(&asks)
            {
                return asks;
            }
        }
    }

    /// `method`, and the events that arrived before its response.
    fn call_with_events(&mut self, method: Method) -> (Line, Vec<Event>) {
        let id = RequestId::Number(self.next);
        self.next += 1;
        let line = or_panic(
            pb_proto::to_line(&Line::Request(Request { id, method })),
            "request line",
        );
        or_panic(writeln!(self.stream, "{line}"), "write request");
        let mut events = Vec::new();
        loop {
            match self.line() {
                Line::Notification(pb_proto::Notification::Event(event)) => events.push(event),
                other => return (other, events),
            }
        }
    }

    fn handoff(&mut self, patch: &str, run: &str) -> Result<Handoff, RpcError> {
        let run: RunKey = or_panic(run.parse(), "a run key");
        match self.call(Method::PatchHandoff {
            patch: patch_id(patch),
            run,
        }) {
            Line::Response(response) => Ok(or_panic(response.result_as::<Handoff>(), "Handoff")),
            Line::Error(error) => Err(error.error),
            other => panic!("patch.handoff: {other:?}"),
        }
    }

    /// `patch.diff` of `run`, else of the whole phase.
    fn diff(&mut self, patch: &str, run: Option<&str>) -> Result<DiffView, RpcError> {
        let run = run.map(|run| or_panic(run.parse::<RunKey>(), "a run key"));
        match self.call(Method::PatchDiff(PatchDiff::new(patch_id(patch), run))) {
            Line::Response(response) => Ok(or_panic(response.result_as::<DiffView>(), "DiffView")),
            Line::Error(error) => Err(error.error),
            other => panic!("patch.diff: {other:?}"),
        }
    }

    /// `patch.diff` with `base`, and `run` when a test wants it refused.
    fn final_diff(&mut self, patch: &str, run: Option<&str>) -> Result<DiffView, RpcError> {
        let mut params = PatchDiff::final_diff(patch_id(patch));
        params.run = run.map(|run| or_panic(run.parse::<RunKey>(), "a run key"));
        match self.call(Method::PatchDiff(params)) {
            Line::Response(response) => Ok(or_panic(response.result_as::<DiffView>(), "DiffView")),
            Line::Error(error) => Err(error.error),
            other => panic!("patch.diff: {other:?}"),
        }
    }

    /// `workflow.list` of the repo at `repo`.
    fn workflows(&mut self, repo: &Path) -> Result<Vec<WorkflowEntry>, RpcError> {
        let repo = repo.display().to_string();
        match self.call(Method::WorkflowList { repo }) {
            Line::Response(response) => {
                Ok(or_panic(response.result_as::<WorkflowList>(), "WorkflowList").workflows)
            }
            Line::Error(error) => Err(error.error),
            other => panic!("workflow.list: {other:?}"),
        }
    }

    fn get(&mut self, patch: &str) -> Result<PatchView, RpcError> {
        match self.call(Method::PatchGet {
            patch: patch_id(patch),
        }) {
            Line::Response(response) => {
                Ok(or_panic(response.result_as::<PatchView>(), "PatchView"))
            }
            Line::Error(error) => Err(error.error),
            other => panic!("patch.get: {other:?}"),
        }
    }

    /// Reads events until a `patch:<id>` snapshot `wanted` accepts.
    fn view_until(&mut self, wanted: impl Fn(&PatchView) -> bool) -> PatchView {
        loop {
            if let EventBody::Patch(view) = self.event().body
                && wanted(&view)
            {
                return *view;
            }
        }
    }

    fn listed(&mut self, patch: &str) -> PatchSummary {
        self.list()
            .into_iter()
            .find(|summary| summary.id.to_string() == patch)
            .unwrap_or_else(|| panic!("patch {patch} not listed"))
    }
}

/// Writes `text` as `file` in the repo's workflow folder; the file's path.
fn workflow_in(repo: &Path, file: &str, text: &str) -> PathBuf {
    let folder = repo.join(".patchbay/workflows");
    or_panic(fs::create_dir_all(&folder), "workflow folder");
    let path = folder.join(file);
    or_panic(fs::write(&path, text), "workflow file");
    path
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

/// A shell loop that waits for `file` to exist, or for its folder to go.
fn until_exists(file: &Path) -> String {
    // A killed test never removes `file`, but its temp dir goes with it.
    let folder = file.parent().unwrap_or(Path::new("/"));
    format!(
        "while [ ! -e {} ] && [ -d {} ]; do sleep 0.05; done",
        file.display(),
        folder.display()
    )
}

#[test]
fn a_wait_for_a_file_ends_once_its_folder_is_gone() {
    let root = or_panic(tempfile::tempdir(), "tempdir");
    let release = root.path().join("release");
    let mut wait = or_panic(
        Command::new("/bin/sh")
            .arg("-c")
            .arg(until_exists(&release))
            .spawn(),
        "sh",
    );
    or_panic(root.close(), "remove the folder");
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if or_panic(wait.try_wait(), "wait").is_some() {
            return;
        }
        if Instant::now() > until {
            let _ = wait.kill();
            panic!("the wait outlived its folder: a killed test would leave it running");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// A fake `claude` that binds `SESSION`, waits for `release` to exist, then hands off.
fn fake_waiting_for(fixture: &Fixture, release: &Path) {
    fixture.fake(&format!(
        "{}\n{}\n{WRITE_HANDOFF}",
        Fixture::init_line(),
        until_exists(release)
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
    assert_eq!(fixture.ask_kinds(&patch), ["ended"]);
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
    // An agent step and no `claude`.
    or_panic(fs::remove_file(&fixture.claude), "no claude");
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
    let beside = types
        .iter()
        .rev()
        .find(|kind| !kind.starts_with("Terminal"));
    assert_eq!(types.last().map(String::as_str), Some("TerminalClosed"));
    assert_eq!(beside.map(String::as_str), Some("PatchPaused"));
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

// qa: attacks on pause, resume and start.

/// Runs `patchbayd serve` on `fixture` and gives the child back, for tests
/// that signal it.
fn serve_child(fixture: &Fixture) -> Child {
    let mut daemon = fixture.serve();
    let child = std::mem::replace(
        &mut daemon.child,
        or_panic(Command::new("true").spawn(), "placeholder"),
    );
    drop(daemon);
    child
}

#[test]
fn pausing_right_after_start_pauses_and_resume_carries_on() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "quick")),
        "patch.start",
    );

    let paused = or_panic(client.pause(&patch), "patch.pause");

    assert_eq!(paused.status, PatchStatus::Paused, "{paused:?}");
    let listed = client.listed(&patch);
    assert_eq!(listed.status, PatchStatus::Paused);
    assert!(listed.stuck.is_none(), "{listed:?}");
    let resumed = or_panic(client.resume(&patch), "patch.resume");
    assert!(resumed.stuck.is_none(), "{resumed:?}");
    eventually("the patch carries to its ask", || {
        let summary = client.listed(&patch);
        (summary.status == PatchStatus::NeedsYou).then_some(())
    });
    assert!(client.listed(&patch).stuck.is_none());
}

#[test]
fn pausing_a_waiting_patch_keeps_its_ask_and_resume_waits_again() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "wait")),
        "patch.start",
    );
    eventually("the patch waits on its ask", || {
        (client.listed(&patch).status == PatchStatus::NeedsYou).then_some(())
    });

    let paused = or_panic(client.pause(&patch), "patch.pause");

    assert_eq!(paused.status, PatchStatus::Paused);
    assert_eq!(paused.open_asks, 1);
    let resumed = or_panic(client.resume(&patch), "patch.resume");
    assert_eq!(resumed.status, PatchStatus::NeedsYou, "{resumed:?}");
    assert_eq!(resumed.open_asks, 1);
    // No second run: the ask is still what the patch waits on.
    let types = fixture.log_types(&patch);
    assert_eq!(
        types.iter().filter(|t| *t == "RunSpawned").count(),
        1,
        "{types:?}"
    );
    assert_eq!(fixture.ask_kinds(&patch), ["ended"]);
    // The waiting actor is still there: a second pause records it.
    let again = or_panic(client.pause(&patch), "second patch.pause");
    assert_eq!(again.status, PatchStatus::Paused);
    assert_eq!(
        fixture.log_types(&patch).last().map(String::as_str),
        Some("PatchPaused")
    );
}

#[test]
fn a_paused_patch_stays_paused_across_a_restart_and_resumes_its_session() {
    let fixture = Fixture::new();
    let resume_sent = fixture.root.join("resume-sent");
    fixture.fake(&format!(
        "{}\nif [ $n = 1 ]; then exec sleep 30; fi\n\
         [ -e {} ] || touch {}\n{WRITE_HANDOFF}",
        Fixture::init_line(),
        resume_sent.display(),
        fixture.root.join("carried-early").display()
    ));
    let daemon = fixture.serve();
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
    or_panic(client.pause(&patch), "patch.pause");
    drop(client);
    drop(daemon);

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let listed = client.listed(&patch);
    assert_eq!(listed.status, PatchStatus::Paused);
    assert!(listed.stuck.is_none(), "{listed:?}");
    // A call of claude before this file is there was a carry at startup.
    or_panic(fs::write(&resume_sent, ""), "resume sent");
    or_panic(client.resume(&patch), "patch.resume");
    eventually("the run continues to its end", || {
        fixture
            .log_types(&patch)
            .contains(&"RunDone".to_string())
            .then_some(())
    });
    let argv = fixture.argv(2);
    assert_eq!(argv[..3], ["-p", "--resume", SESSION], "{argv:?}");
    assert!(
        !fixture.root.join("carried-early").exists(),
        "a paused patch was carried at startup"
    );
}

#[test]
fn pause_and_resume_of_an_unknown_patch_are_invalid_params() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let nobody = "22222222-2222-4222-8222-222222222222";

    let pause = client.pause(nobody).expect_err("no such patch");
    let resume = client.resume(nobody).expect_err("no such patch");

    assert_eq!(pause.code, code::INVALID_PARAMS, "{pause:?}");
    assert_eq!(resume.code, code::INVALID_PARAMS, "{resume:?}");
    assert!(pause.message.contains(nobody), "{}", pause.message);
    assert_eq!(fixture.patch_dirs(), 0);
}

#[test]
fn resuming_a_live_unpaused_patch_records_nothing() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_waiting_for(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "live")),
        "patch.start",
    );
    eventually("the session is bound", || {
        fixture
            .log_types(&patch)
            .contains(&"SessionBound".to_string())
            .then_some(())
    });

    let resumed = or_panic(client.resume(&patch), "patch.resume");

    assert_ne!(resumed.status, PatchStatus::Paused);
    or_panic(fs::write(&release, ""), "release");
    eventually("the patch waits on its ask", || {
        (client.listed(&patch).status == PatchStatus::NeedsYou).then_some(())
    });
    let types = fixture.log_types(&patch);
    assert!(!types.contains(&"PatchResumed".to_string()), "{types:?}");
    // One actor: one run, one call of claude.
    assert!(!fixture.root.join("calls").join("argv-2").exists());
}

#[test]
fn two_pauses_at_once_record_one_pause() {
    let fixture = Fixture::new();
    let pid = fixture.root.join("pid");
    fake_sleeping_once(&fixture, &pid);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "twice")),
        "patch.start",
    );
    eventually("the session is bound", || {
        fixture
            .log_types(&patch)
            .contains(&"SessionBound".to_string())
            .then_some(())
    });
    let (mut one, mut other) = (fixture.connect(), fixture.connect());

    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(|| one.pause(&patch));
        let second = scope.spawn(|| other.pause(&patch));
        (
            or_panic(first.join().map_err(|_| "panic"), "first thread"),
            or_panic(second.join().map_err(|_| "panic"), "second thread"),
        )
    });

    assert_eq!(or_panic(first, "first").status, PatchStatus::Paused);
    assert_eq!(or_panic(second, "second").status, PatchStatus::Paused);
    let types = fixture.log_types(&patch);
    assert_eq!(
        types.iter().filter(|t| *t == "PatchPaused").count(),
        1,
        "{types:?}"
    );
}

#[test]
fn a_resume_sent_with_a_pause_waits_for_it_and_carries_on() {
    let fixture = Fixture::new();
    let interrupted = fixture.root.join("interrupted");
    // The first call marks the pause's interrupt, then takes a while to end.
    // It traps before its init line: the pause may follow that line at once.
    fixture.fake(&format!(
        "if [ $n = 1 ]; then trap 'touch {}; sleep 1; exit 130' INT; fi\n\
         {}\nif [ $n = 1 ]; then\n{}\nfi\n{WRITE_HANDOFF}",
        interrupted.display(),
        Fixture::init_line(),
        until_exists(&fixture.root.join("never"))
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "race")),
        "patch.start",
    );
    eventually("the session is bound", || {
        fixture
            .log_types(&patch)
            .contains(&"SessionBound".to_string())
            .then_some(())
    });
    let (mut one, mut other) = (fixture.connect(), fixture.connect());

    let (paused, resumed) = thread::scope(|scope| {
        let paused = scope.spawn(|| one.pause(&patch));
        // The pause reached the actor and is on its way out.
        eventually("the pause interrupts the run", || {
            interrupted.exists().then_some(())
        });
        let resumed = scope.spawn(|| other.resume(&patch));
        (
            or_panic(paused.join().map_err(|_| "panic"), "pause thread"),
            or_panic(resumed.join().map_err(|_| "panic"), "resume thread"),
        )
    });

    assert_eq!(or_panic(paused, "pause").status, PatchStatus::Paused);
    assert_ne!(or_panic(resumed, "resume").status, PatchStatus::Paused);
    eventually("the run continues to its end", || {
        fixture
            .log_types(&patch)
            .contains(&"RunDone".to_string())
            .then_some(())
    });
    let types = fixture.log_types(&patch);
    let paused_at = types.iter().position(|t| t == "PatchPaused");
    let resumed_at = types.iter().position(|t| t == "PatchResumed");
    assert!(paused_at < resumed_at && paused_at.is_some(), "{types:?}");
}

#[test]
fn patch_start_refuses_a_missing_repo_or_a_folder_outside_git() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let plain = fixture.root.join("plain");
    or_panic(fs::create_dir(&plain), "plain dir");

    let mut missing = fixture.start_params(AGENT, "x");
    missing.repo = fixture.root.join("nowhere").display().to_string();
    let mut outside = fixture.start_params(AGENT, "x");
    outside.repo = plain.display().to_string();
    let missing = client.start(missing).expect_err("a missing repo");
    let outside = client.start(outside).expect_err("not a repo");

    assert_eq!(outside.code, code::INVALID_PARAMS, "{outside:?}");
    assert_eq!(missing.code, code::INVALID_PARAMS, "{missing:?}");
    assert!(missing.message.contains("nowhere"), "{}", missing.message);
    assert_eq!(fixture.patch_dirs(), 0);
}

#[test]
fn patch_start_refuses_a_repo_by_its_field_not_a_cli_flag() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let plain = fixture.root.join("plain");
    or_panic(fs::create_dir(&plain), "plain dir");

    let mut missing = fixture.start_params(AGENT, "x");
    missing.repo = fixture.root.join("nowhere").display().to_string();
    let mut outside = fixture.start_params(AGENT, "x");
    outside.repo = plain.display().to_string();
    let missing = client.start(missing).expect_err("a missing repo");
    let outside = client.start(outside).expect_err("not a repo");

    // An RPC client sent a `repo` field, never `--repo`.
    for error in [missing, outside] {
        assert!(error.message.starts_with("repo "), "{}", error.message);
    }
}

#[test]
fn patch_start_refuses_a_bad_name_and_writes_nothing() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut params = fixture.start_params(AGENT, "x");
    params.name = Some("Not A Name".to_string());

    let error = client.start(params).expect_err("a bad name");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(error.message.contains("name"), "{}", error.message);
    assert_eq!(fixture.patch_dirs(), 0);
}

#[test]
fn patch_start_refuses_a_taken_or_bad_branch_and_writes_nothing() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    git(&fixture.repo, &["branch", "taken"]);

    for branch in ["taken", "bad..branch"] {
        let mut params = fixture.start_params(AGENT, "x");
        params.branch = Some(branch.to_string());

        let error = client
            .start(params)
            .expect_err("a branch that can't be made");

        assert_eq!(error.code, code::INVALID_PARAMS, "{branch}: {error:?}");
        assert!(error.message.contains(branch), "{}", error.message);
        assert_eq!(fixture.patch_dirs(), 0, "{branch}");
    }
}

#[test]
fn patch_start_with_a_branch_uses_it() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut params = fixture.start_params(AGENT, "x");
    params.branch = Some("feature/mine".to_string());

    let patch = or_panic(client.start(params), "patch.start");

    let summary = eventually("the patch waits on its ask", || {
        let summary = client.listed(&patch);
        (summary.status == PatchStatus::NeedsYou).then_some(summary)
    });
    assert!(summary.stuck.is_none(), "{summary:?}");
    let opened = &fixture.log(&patch)[0];
    assert_eq!(opened["branch"], "feature/mine", "{opened}");
}

#[test]
fn a_name_a_listed_patch_has_is_taken_even_when_its_branch_is_gone() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let first = or_panic(
        client.start(fixture.start_params(AGENT, "again")),
        "first patch.start",
    );
    eventually("the first waits on its ask", || {
        (client.listed(&first).status == PatchStatus::NeedsYou).then_some(())
    });
    let worktree = PathBuf::from(
        fixture.log(&first)[0]["workdir"]["path"]
            .as_str()
            .unwrap_or_default(),
    );
    git(
        &fixture.repo,
        &[
            "worktree",
            "remove",
            "--force",
            &worktree.display().to_string(),
        ],
    );
    git(&fixture.repo, &["branch", "-D", "pb/again"]);

    let second = or_panic(
        client.start(fixture.start_params(AGENT, "again")),
        "second patch.start",
    );

    assert_eq!(client.listed(&second).name, "again-2");
}

#[test]
fn the_daemon_stops_with_waiting_and_paused_patches() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let mut daemon = serve_child(&fixture);
    let mut client = fixture.connect();
    let waiting = or_panic(
        client.start(fixture.start_params(AGENT, "waits")),
        "patch.start",
    );
    let paused = or_panic(
        client.start(fixture.start_params(AGENT, "pauses")),
        "patch.start",
    );
    eventually("both wait on their asks", || {
        (client.listed(&waiting).status == PatchStatus::NeedsYou
            && client.listed(&paused).status == PatchStatus::NeedsYou)
            .then_some(())
    });
    or_panic(client.pause(&paused), "patch.pause");
    let before = fixture.log_types(&waiting);

    let pid = daemon.id().to_string();
    or_panic(
        Command::new("kill").args(["-TERM", &pid]).status(),
        "kill -TERM",
    );

    let status = eventually("the daemon exits", || daemon.try_wait().ok().flatten());
    assert!(status.success(), "{status:?}");
    assert_eq!(fixture.log_types(&waiting), before);
    // The waiting patch's log is free: a new daemon carries it.
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    assert_eq!(client.listed(&waiting).status, PatchStatus::NeedsYou);
    assert!(client.listed(&waiting).stuck.is_none());
}

/// Each start's actor forks (the login shell, the agent) while the other
/// starts are between their opening and their actor: none of them may lose
/// its own log's lock to those children and show stuck.
#[test]
fn starts_while_another_actor_spawns_leave_no_patch_stuck() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut started = Vec::new();
    for round in 0..6 {
        let patches: Vec<String> = thread::scope(|scope| {
            let starts: Vec<_> = (0..4)
                .map(|n| {
                    let fixture = &fixture;
                    scope.spawn(move || {
                        let mut client = fixture.connect();
                        client.start(fixture.start_params(AGENT, &format!("race {round} {n}")))
                    })
                })
                .collect();
            starts
                .into_iter()
                .map(|start| {
                    let start = or_panic(start.join().map_err(|_| "panic"), "start thread");
                    or_panic(start, "patch.start")
                })
                .collect()
        });
        started.extend(patches);
    }
    let mut client = fixture.connect();
    for patch in &started {
        let listed = eventually("every patch waits on its ask", || {
            let listed = client.listed(patch);
            (listed.status == PatchStatus::NeedsYou || listed.stuck.is_some()).then_some(listed)
        });
        assert!(
            listed.stuck.is_none(),
            "{patch} is stuck: {:?}",
            listed.stuck
        );
    }
}

#[test]
fn a_bad_workflow_path_is_refused_and_writes_nothing() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut params = fixture.start_params(AGENT, "x");
    if let Some(workflow) = &mut params.workflow {
        workflow.path = String::new();
    }

    let error = client.start(params).expect_err("no workflow id");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert_eq!(fixture.patch_dirs(), 0);
}

#[test]
fn resuming_a_patch_still_stuck_is_an_error_and_lists_it_stuck() {
    let fixture = Fixture::new();
    let patch = fixture.patch_cut_off("stuck");
    fixture.lock_log(&patch);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    eventually("the patch is stuck", || {
        client.listed(&patch).stuck.map(drop)
    });
    let before = or_panic(fs::read_to_string(fixture.log_path(&patch)), "log");

    let resumed = client.resume(&patch);
    let paused = client.pause(&patch);

    let resumed = resumed.expect_err("the fault is still there");
    assert_eq!(resumed.code, code::INTERNAL_ERROR, "{resumed:?}");
    let paused = paused.expect_err("the fault is still there");
    assert_eq!(paused.code, code::INTERNAL_ERROR, "{paused:?}");
    let listed = eventually("the patch is stuck again", || {
        let listed = client.listed(&patch);
        listed.stuck.is_some().then_some(listed)
    });
    assert_ne!(listed.status, PatchStatus::Paused);
    let after = or_panic(fs::read_to_string(fixture.log_path(&patch)), "log");
    assert_eq!(before, after);
    fixture.unlock_log(&patch);
}

#[test]
fn patch_start_refuses_a_relative_repo() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut params = fixture.start_params(AGENT, "x");
    // The daemon runs in the repo, so `.` would be found there: it must not be.
    params.repo = ".".to_string();

    let error = client.start(params).expect_err("a relative repo");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(error.message.contains("absolute"), "{}", error.message);
    assert_eq!(fixture.patch_dirs(), 0);
}

#[test]
fn a_branch_a_listed_patch_has_is_taken_even_when_it_is_gone() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut params = fixture.start_params(AGENT, "first");
    params.branch = Some("shared".to_string());
    let first = or_panic(client.start(params), "first patch.start");
    eventually("the first waits on its ask", || {
        (client.listed(&first).status == PatchStatus::NeedsYou).then_some(())
    });
    let worktree = PathBuf::from(
        fixture.log(&first)[0]["workdir"]["path"]
            .as_str()
            .unwrap_or_default(),
    );
    git(
        &fixture.repo,
        &[
            "worktree",
            "remove",
            "--force",
            &worktree.display().to_string(),
        ],
    );
    git(&fixture.repo, &["branch", "-D", "shared"]);
    let mut params = fixture.start_params(AGENT, "second");
    params.branch = Some("shared".to_string());

    let error = client.start(params).expect_err("a listed patch's branch");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(error.message.contains("shared"), "{}", error.message);
    assert_eq!(fixture.patch_dirs(), 1);
}

#[test]
fn patch_list_answers_while_a_start_is_checked() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let (started, release) = (fixture.root.join("started"), fixture.root.join("release"));
    // A login shell that waits for the test: finding a bare `claude` reads it.
    let shell = fixture.root.join("slow-shell");
    or_panic(
        program::write(
            &shell,
            format!(
                "#!/bin/sh\ntouch {}\n{}\nexec /bin/sh \"$@\"\n",
                started.display(),
                until_exists(&release)
            ),
        ),
        "slow shell",
    );
    let _daemon = fixture.serve_with(&[
        ("SHELL", shell.as_path()),
        ("PATCHBAY_CLAUDE", Path::new("claude")),
    ]);
    let mut starter = fixture.connect();
    let mut client = fixture.connect();

    thread::scope(|scope| {
        let start = scope.spawn(|| starter.start(fixture.start_params(AGENT, "slow")));
        eventually("the start reads the login shell", || {
            started.exists().then_some(())
        });

        let listed = client.list();

        assert!(listed.is_empty(), "{listed:?}");
        or_panic(fs::write(&release, ""), "release");
        // Found or not, the start answers once its shell is done.
        let _ = or_panic(start.join().map_err(|_| "panic"), "start thread");
    });
}

#[test]
fn a_pause_that_meets_a_log_it_cant_write_is_an_error_naming_it() {
    let fixture = Fixture::new();
    let pid = fixture.root.join("pid");
    fake_sleeping_once(&fixture, &pid);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "readonly")),
        "patch.start",
    );
    eventually("the session is bound", || {
        fixture
            .log_types(&patch)
            .contains(&"SessionBound".to_string())
            .then_some(())
    });
    let log = fixture.log_path(&patch);
    or_panic(
        fs::set_permissions(&log, fs::Permissions::from_mode(0o444)),
        "read-only log",
    );

    let error = client.pause(&patch).expect_err("the log can't be written");

    assert_eq!(error.code, code::INTERNAL_ERROR, "{error:?}");
    assert!(error.message.contains("log.jsonl"), "{}", error.message);
    eventually("the patch is listed stuck", || {
        client.listed(&patch).stuck.map(drop)
    });
}

#[test]
fn pausing_a_patch_another_patchbayd_carries_is_an_error() {
    let fixture = Fixture::new();
    let patch = fixture.patch_cut_off("held");
    // Held as another patchbayd carrying it holds it.
    let held = or_panic(File::open(fixture.log_path(&patch)), "open log");
    or_panic(held.lock(), "lock log");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let before = or_panic(fs::read_to_string(fixture.log_path(&patch)), "log");

    let error = client
        .pause(&patch)
        .expect_err("another patchbayd carries it");

    assert_eq!(error.code, code::INTERNAL_ERROR, "{error:?}");
    assert!(
        error.message.contains("another patchbayd"),
        "{}",
        error.message
    );
    let after = or_panic(fs::read_to_string(fixture.log_path(&patch)), "log");
    assert_eq!(after, before, "the pause wrote to the log");
}

#[test]
fn two_starts_with_one_branch_open_one_patch() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let (mut one, mut other) = (fixture.connect(), fixture.connect());
    let with_branch = |brief: &str| {
        let mut params = fixture.start_params(AGENT, brief);
        params.branch = Some("shared".to_string());
        params
    };

    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(|| one.start(with_branch("first")));
        let second = scope.spawn(|| other.start(with_branch("second")));
        (
            or_panic(first.join().map_err(|_| "panic"), "first thread"),
            or_panic(second.join().map_err(|_| "panic"), "second thread"),
        )
    });

    let (opened, refused): (Vec<_>, Vec<_>) = [first, second].into_iter().partition(Result::is_ok);
    assert_eq!(opened.len(), 1, "{opened:?} {refused:?}");
    let error = refused
        .into_iter()
        .find_map(Result::err)
        .unwrap_or_else(|| panic!("one start is refused"));
    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(error.message.contains("shared"), "{}", error.message);
    assert_eq!(fixture.patch_dirs(), 1);
}

#[test]
fn patch_start_refuses_a_branch_git_would_expand() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    // `@{-1}` names the branch checked out before: git expands it, never makes it.
    git(&fixture.repo, &["checkout", "-q", "-b", "before"]);
    git(&fixture.repo, &["checkout", "-q", "-"]);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut params = fixture.start_params(AGENT, "x");
    params.branch = Some("@{-1}".to_string());

    let error = client.start(params).expect_err("a branch git would expand");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(error.message.contains("@{-1}"), "{}", error.message);
    assert_eq!(fixture.patch_dirs(), 0);
}

#[test]
fn a_start_checked_while_the_daemon_stops_writes_nothing() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let (started, release) = (fixture.root.join("started"), fixture.root.join("release"));
    // A login shell that waits for the test, then finds the fake `claude`.
    let shell = fixture.root.join("slow-shell");
    or_panic(
        program::write(
            &shell,
            format!(
                "#!/bin/sh\ntouch {}\n{}\nPATH={}:$PATH exec /bin/sh \"$@\"\n",
                started.display(),
                until_exists(&release),
                fixture.root.display()
            ),
        ),
        "slow shell",
    );
    let mut daemon = fixture.serve_with(&[
        ("SHELL", shell.as_path()),
        ("PATCHBAY_CLAUDE", Path::new("claude")),
    ]);
    let mut daemon = std::mem::replace(
        &mut daemon.child,
        or_panic(Command::new("true").spawn(), "placeholder"),
    );
    let mut starter = fixture.connect();

    let started_patch = thread::scope(|scope| {
        let start = scope.spawn(|| starter.start(fixture.start_params(AGENT, "late")));
        eventually("the start reads the login shell", || {
            started.exists().then_some(())
        });
        let pid = daemon.id().to_string();
        or_panic(
            Command::new("kill").args(["-TERM", &pid]).status(),
            "kill -TERM",
        );
        or_panic(fs::write(&release, ""), "release");
        // A client that hears nothing back panics in its reader.
        start
            .join()
            .map_err(|_| "the connection closed with no reply")
    });

    let status = eventually("the daemon exits", || daemon.try_wait().ok().flatten());
    assert!(status.success(), "{status:?}");
    assert_eq!(fixture.patch_dirs(), 0);
    let error = or_panic(started_patch, "patch.start").expect_err("a start the stop cut off");
    assert!(error.message.contains("shutting down"), "{error:?}");
}

#[test]
fn a_stopping_daemon_ends_a_login_shell_a_start_still_reads() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let started = fixture.root.join("started");
    // A login shell that never prints: only the daemon's stop ends it.
    let shell = fixture.root.join("hung-shell");
    or_panic(
        program::write(
            &shell,
            format!("#!/bin/sh\ntouch {}\nexec sleep 60\n", started.display()),
        ),
        "hung shell",
    );
    // A bare `claude` makes the start's check read the login shell to find it.
    let mut daemon = fixture.serve_with(&[
        ("SHELL", shell.as_path()),
        ("PATCHBAY_CLAUDE", Path::new("claude")),
    ]);
    let mut daemon = std::mem::replace(
        &mut daemon.child,
        or_panic(Command::new("true").spawn(), "placeholder"),
    );
    let mut starter = fixture.connect();

    let (started_patch, stopped_in) = thread::scope(|scope| {
        let start = scope.spawn(|| starter.start(fixture.start_params(AGENT, "late")));
        eventually("the start reads the login shell", || {
            started.exists().then_some(())
        });
        let asked = Instant::now();
        let pid = daemon.id().to_string();
        or_panic(
            Command::new("kill").args(["-TERM", &pid]).status(),
            "kill -TERM",
        );
        let status = eventually("the daemon exits", || daemon.try_wait().ok().flatten());
        assert!(status.success(), "{status:?}");
        let started_patch = start
            .join()
            .map_err(|_| "the connection closed with no reply");
        (started_patch, asked.elapsed())
    });

    // Well under the login shell's own 10 s timeout.
    assert!(stopped_in < Duration::from_secs(5), "{stopped_in:?}");
    assert_eq!(fixture.patch_dirs(), 0);
    let error = or_panic(started_patch, "patch.start").expect_err("a start the stop cut off");
    assert!(error.message.contains("shutting down"), "{error:?}");
}

#[test]
fn qa_two_starts_checked_while_the_daemon_stops_both_hear_it() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let shells = fixture.root.join("shells");
    or_panic(fs::create_dir(&shells), "shells dir");
    // A login shell that never prints; each one marks that it started.
    let shell = fixture.root.join("hung-shell");
    or_panic(
        program::write(
            &shell,
            format!("#!/bin/sh\ntouch {}/$$\nexec sleep 60\n", shells.display()),
        ),
        "hung shell",
    );
    let mut daemon = fixture.serve_with(&[
        ("SHELL", shell.as_path()),
        ("PATCHBAY_CLAUDE", Path::new("claude")),
    ]);
    let mut daemon = std::mem::replace(
        &mut daemon.child,
        or_panic(Command::new("true").spawn(), "placeholder"),
    );
    let (mut first, mut second) = (fixture.connect(), fixture.connect());

    let (one, two, stopped_in) = thread::scope(|scope| {
        let one = scope.spawn(|| first.start(fixture.start_params(AGENT, "one")));
        let two = scope.spawn(|| second.start(fixture.start_params(AGENT, "two")));
        eventually("both starts read a login shell", || {
            (or_panic(fs::read_dir(&shells), "read shells").count() >= 2).then_some(())
        });
        let asked = Instant::now();
        let pid = daemon.id().to_string();
        or_panic(
            Command::new("kill").args(["-TERM", &pid]).status(),
            "kill -TERM",
        );
        let status = eventually("the daemon exits", || daemon.try_wait().ok().flatten());
        assert!(status.success(), "{status:?}");
        let one = one.join().map_err(|_| "no reply to one");
        let two = two.join().map_err(|_| "no reply to two");
        (one, two, asked.elapsed())
    });

    assert!(stopped_in < Duration::from_secs(5), "{stopped_in:?}");
    assert_eq!(fixture.patch_dirs(), 0);
    for started in [one, two] {
        let error = or_panic(started, "patch.start").expect_err("a start the stop cut off");
        assert!(error.message.contains("shutting down"), "{error:?}");
    }
}

#[test]
fn a_client_that_never_reads_its_replies_doesnt_hold_a_stopping_daemon_up() {
    let fixture = Fixture::new();
    let mut daemon = fixture.serve();
    let mut stream = or_panic(
        UnixStream::connect(fixture.home.join("patchbayd.sock")),
        "connect",
    );
    or_panic(stream.set_nonblocking(true), "nonblocking");
    let line = or_panic(
        pb_proto::to_line(&Line::Request(Request {
            id: RequestId::Number(1),
            method: Method::PatchList,
        })),
        "request line",
    );
    let line = format!("{line}\n");
    // Sends lists, reading no reply, until the daemon stops reading: it is
    // stuck writing a reply into a full socket.
    let mut full_since: Option<Instant> = None;
    let mut written = 0;
    while full_since.is_none_or(|since| since.elapsed() < Duration::from_secs(1)) {
        match stream.write(&line.as_bytes()[written..]) {
            Ok(n) => {
                written = (written + n) % line.len();
                full_since = None;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                full_since.get_or_insert_with(Instant::now);
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("write: {error}"),
        }
    }

    let asked = Instant::now();
    let pid = daemon.child.id().to_string();
    or_panic(
        Command::new("kill").args(["-TERM", &pid]).status(),
        "kill -TERM",
    );
    let status = eventually("the daemon exits", || {
        daemon.child.try_wait().ok().flatten()
    });

    assert!(status.success(), "{status:?}");
    assert!(
        asked.elapsed() < Duration::from_secs(10),
        "{:?}",
        asked.elapsed()
    );
}

// #246: `ask.list` and `ask.answer`.

/// One shell step `work` with no edges: its run ends and a `next` ask opens.
fn shell_flow(command: &str) -> String {
    format!(
        "name = \"Check\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = '''{command}\nexit 1'''\n"
    )
}

fn continue_on() -> AnswerAction {
    AnswerAction::Continue
}

fn answered_events(fixture: &Fixture, patch: &str) -> Vec<Value> {
    fixture
        .log(patch)
        .into_iter()
        .filter(|event| event["type"] == "Answered")
        .collect()
}

#[test]
fn answer_over_rpc_carries_the_patch_on() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch);
    assert_eq!(ask.patch.to_string(), patch);

    let answered = client.answer(ask.id, continue_on());

    assert_eq!(answered, Ok(()));
    eventually("the patch carries on to a new ask", || {
        (fixture.ask_kinds(&patch).len() == 2).then_some(())
    });
    let types = fixture.log_types(&patch);
    assert_eq!(types.iter().filter(|t| *t == "RunSpawned").count(), 2);
    let asks = client.asks();
    assert!(asks.iter().all(|listed| listed.id != ask.id), "{asks:?}");
}

#[test]
fn second_answer_to_the_same_ask_is_refused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.answer(ask, continue_on()), "first answer");

    let error = client.answer(ask, continue_on()).expect_err("answered");

    assert_eq!(error.code, code::ASK_CLOSED, "{error:?}");
    assert_eq!(error.data, Some(ErrorData::AskClosed { ask }));
    let nobody = AskId::from_uuid(Uuid::new_v4());
    let error = client.answer(nobody, continue_on()).expect_err("unknown");
    assert_eq!(error.code, code::ASK_CLOSED, "{error:?}");
    assert_eq!(error.data, Some(ErrorData::AskClosed { ask: nobody }));
    assert_eq!(answered_events(&fixture, &patch).len(), 1);
}

#[test]
fn follow_up_takes_the_workflow_text() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let follow_up = AnswerAction::FollowUp {
        workflow: Some(WorkflowSource {
            text: shell_flow("echo second"),
            path: "/nowhere/on/this/disk/second.toml".to_string(),
        }),
    };

    let answered = client.answer(ask, follow_up);

    assert_eq!(answered, Ok(()));
    eventually("a second phase starts", || {
        fixture
            .log_types(&patch)
            .iter()
            .any(|t| t == "PhaseStarted")
            .then_some(())
    });
    let phases = fixture
        .log(&patch)
        .into_iter()
        .filter(|event| event["type"] == "PhaseStarted")
        .count();
    assert_eq!(phases, 2);
}

#[test]
fn close_with_unfinished_work_needs_confirm() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo hi > dirty.txt"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let close = AnswerAction::Close {
        resolution: Resolution::Dropped,
        cleanup: Cleanup::Delete,
    };

    let error = client.answer(ask, close.clone()).expect_err("unfinished");

    assert_eq!(error.code, code::UNFINISHED_WORK, "{error:?}");
    match error.data {
        Some(ErrorData::UnfinishedWork { changed, .. }) => {
            assert_eq!(changed, ["dirty.txt"]);
        }
        other => panic!("{other:?}"),
    }
    assert!(answered_events(&fixture, &patch).is_empty());
    assert!(client.asks().iter().any(|listed| listed.id == ask));
    let resent = client.answer_with(AskAnswer {
        ask,
        choice: None,
        text: None,
        action: Some(close),
        review: None,
        confirm: true,
    });
    assert_eq!(resent, Ok(()));
    eventually("the patch closes", || {
        (client.listed(&patch).status == PatchStatus::Closed).then_some(())
    });
}

#[test]
fn answer_to_a_paused_patch_resumes_it() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");

    or_panic(client.answer(ask, continue_on()), "ask.answer");

    eventually("the patch carries on to a new ask", || {
        (fixture.ask_kinds(&patch).len() == 2).then_some(())
    });
    let types = fixture.log_types(&patch);
    let answered = types.iter().position(|t| t == "Answered");
    let resumed = types.iter().position(|t| t == "PatchResumed");
    assert!(answered < resumed, "{types:?}");
    assert!(resumed.is_some(), "{types:?}");
    let resumed = &fixture.log(&patch)[resumed.unwrap_or_default()];
    assert_eq!(resumed["by"]["kind"], "person");
}

#[test]
fn closing_answer_to_a_paused_patch_only_closes_it() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");
    let close = AnswerAction::Close {
        resolution: Resolution::Done,
        cleanup: Cleanup::Keep,
    };

    or_panic(client.answer(ask, close), "ask.answer");

    assert_eq!(client.listed(&patch).status, PatchStatus::Closed);
    let types = fixture.log_types(&patch);
    assert!(!types.iter().any(|t| t == "PatchResumed"), "{types:?}");
}

/// A killed daemon's child can hold its listener between fork and exec.
#[test]
fn a_restart_is_not_answered_by_the_listener_left_behind() {
    let fixture = Fixture::new();
    or_panic(fs::create_dir_all(&fixture.home), "home");
    let left = or_panic(
        UnixListener::bind(fixture.home.join("patchbayd.sock")),
        "bind",
    );

    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    drop(left);

    client.initialize("test");
}

#[test]
fn answer_to_a_stuck_patch_carries_it_again() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");
    drop(_daemon);
    // A restart finds the paused patch; its log can be read, not appended to.
    fixture.lock_log(&patch);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let resumed = client.resume(&patch);
    assert!(resumed.is_err(), "{resumed:?}");
    eventually("the patch is stuck", || {
        client.listed(&patch).stuck.map(drop)
    });
    fixture.unlock_log(&patch);

    let answered = client.answer(ask, continue_on());

    assert_eq!(answered, Ok(()));
    assert!(client.listed(&patch).stuck.is_none());
    eventually("the patch carries on to a new ask", || {
        (fixture.ask_kinds(&patch).len() == 2).then_some(())
    });
    assert_eq!(answered_events(&fixture, &patch).len(), 1);
}

#[test]
fn answer_that_doesnt_fit_is_refused_and_the_ask_stays_open() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;

    // Nothing at all doesn't answer a `next` ask.
    let error = client
        .answer_with(AskAnswer {
            ask,
            choice: None,
            text: None,
            action: None,
            review: None,
            confirm: false,
        })
        .expect_err("doesn't fit");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(error.message.contains("doesn't fit"), "{}", error.message);
    assert!(client.listed(&patch).stuck.is_none());
    assert!(client.asks().iter().any(|listed| listed.id == ask));
    assert_eq!(client.answer(ask, continue_on()), Ok(()));
}

#[test]
fn racing_second_answer_doesnt_wait_for_the_run() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    // The first run ends at once; the one the answer starts waits for `release`.
    let command = format!(
        "if [ -e first ]; then {}; fi; touch first",
        until_exists(&release)
    );
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow(&command), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let (results, replies) = std::sync::mpsc::channel();
    let together = std::sync::Arc::new(std::sync::Barrier::new(2));
    for mut caller in [client, fixture.connect()] {
        let (results, together) = (results.clone(), together.clone());
        thread::spawn(move || {
            together.wait();
            let _ = results.send(caller.answer(ask, continue_on()));
        });
    }

    // Both replies come while the run the winner started waits for `release`.
    let mut answered: Vec<_> = (0..2)
        .map(|_| {
            replies
                .recv_timeout(Duration::from_secs(30))
                .expect("an answer waited for the run")
        })
        .collect();
    or_panic(fs::write(&release, ""), "release");

    answered.sort_by_key(Result::is_err);
    assert_eq!(answered[0], Ok(()));
    let error = answered[1].clone().expect_err("one answer wins");
    assert_eq!(error.code, code::ASK_CLOSED, "{error:?}");
    assert_eq!(answered_events(&fixture, &patch).len(), 1);
}

#[test]
fn answers_racing_when_the_first_is_refused_let_the_second_through() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let mut other = fixture.connect();
    let bad = thread::spawn(move || {
        other.answer_with(AskAnswer {
            ask,
            choice: None,
            text: None,
            action: None,
            review: None,
            confirm: false,
        })
    });

    let good = client.answer(ask, continue_on());

    assert_eq!(good, Ok(()));
    let bad = bad.join().expect("the other client ran");
    assert!(bad.is_err(), "{bad:?}");
    assert_eq!(answered_events(&fixture, &patch).len(), 1);
}

#[test]
fn answer_records_via_from_the_initialize_client() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let first = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "one")),
        "patch.start",
    );
    let second = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "two")),
        "patch.start",
    );
    let third = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "three")),
        "patch.start",
    );
    let cases = [
        (first, Some("patchbay-app"), "app"),
        (second, Some("patchbay-mcp"), "mcp"),
        (third, None, "cli"),
    ];

    for (patch, name, via) in cases {
        let mut caller = fixture.connect();
        if let Some(name) = name {
            caller.initialize(name);
        }
        let ask = caller.ask_of(&patch).id;
        or_panic(caller.answer(ask, continue_on()), "ask.answer");
        let events = answered_events(&fixture, &patch);
        assert_eq!(events[0]["via"], via, "{name:?}");
    }
}

#[test]
fn ask_list_shows_asks_of_patches_not_carried() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");
    drop(client);
    drop(daemon);

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let asks = client.asks();
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert_eq!(asks[0].id, ask);
    assert_eq!(asks[0].patch.to_string(), patch);
}

// qa #246: attacks on `ask.list` and `ask.answer`.

fn bare(ask: AskId) -> AskAnswer {
    AskAnswer {
        ask,
        choice: None,
        text: None,
        action: None,
        review: None,
        confirm: false,
    }
}

#[test]
fn qa_ask_list_shows_a_next_asks_steps_and_why() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );

    let ask = client.ask_of(&patch);

    assert_eq!(ask.kind, pb_core::AskKind::Next);
    assert_eq!(
        ask.steps
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["work"]
    );
    assert!(ask.why.is_some(), "{ask:?}");
    assert!(ask.run.is_some(), "{ask:?}");
}

#[test]
fn qa_many_answers_at_once_record_exactly_one() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let callers: Vec<Client> = (0..6).map(|_| fixture.connect()).collect();

    let threads: Vec<_> = callers
        .into_iter()
        .map(|mut caller| thread::spawn(move || caller.answer(ask, AnswerAction::Continue)))
        .collect();
    let results: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().expect("the caller ran"))
        .collect();

    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    for error in results.iter().filter_map(|r| r.as_ref().err()) {
        assert_eq!(error.code, code::ASK_CLOSED, "{error:?}");
    }
    assert_eq!(answered_events(&fixture, &patch).len(), 1);
}

#[test]
fn qa_go_to_an_unknown_step_is_refused_and_the_patch_waits_on() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let step = or_panic(pb_core::StepId::new("nowhere"), "step id");

    let error = client
        .answer(ask, AnswerAction::GoToStep { step })
        .expect_err("unknown step");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(answered_events(&fixture, &patch).is_empty());
    assert!(client.listed(&patch).stuck.is_none());
    assert!(client.asks().iter().any(|listed| listed.id == ask));
}

#[test]
fn qa_follow_up_with_a_bad_workflow_is_refused_and_records_nothing() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let follow_up = AnswerAction::FollowUp {
        workflow: Some(WorkflowSource {
            text: "this is not = a workflow [".to_string(),
            path: "second.toml".to_string(),
        }),
    };

    let error = client.answer(ask, follow_up).expect_err("bad workflow");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(answered_events(&fixture, &patch).is_empty());
    assert!(client.listed(&patch).stuck.is_none());
    assert!(client.asks().iter().any(|listed| listed.id == ask));
    assert_eq!(client.answer(ask, AnswerAction::Continue), Ok(()));
}

#[test]
fn qa_close_with_delete_and_nothing_to_lose_needs_no_confirm() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let workdir = fixture.log(&patch)[0]["workdir"]["path"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    let answered = client.answer(
        ask,
        AnswerAction::Close {
            resolution: Resolution::Done,
            cleanup: Cleanup::Delete,
        },
    );

    assert_eq!(answered, Ok(()));
    eventually("the workdir is removed", || {
        (!Path::new(&workdir).exists()).then_some(())
    });
    assert_eq!(client.listed(&patch).status, PatchStatus::Closed);
    assert!(client.asks().is_empty());
    let again = client
        .answer(ask, AnswerAction::Continue)
        .expect_err("closed");
    assert_eq!(again.code, code::ASK_CLOSED, "{again:?}");
}

#[test]
fn qa_unfinished_work_names_the_commits_and_tip() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let commit = "git -c user.name=t -c user.email=t@t commit -q --allow-empty -m mine";
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow(commit), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;

    let error = client
        .answer(
            ask,
            AnswerAction::Close {
                resolution: Resolution::Dropped,
                cleanup: Cleanup::Delete,
            },
        )
        .expect_err("unfinished");

    assert_eq!(error.code, code::UNFINISHED_WORK, "{error:?}");
    match error.data {
        Some(ErrorData::UnfinishedWork {
            changed,
            commits,
            tip,
            ..
        }) => {
            assert!(changed.is_empty(), "{changed:?}");
            assert_eq!(commits, 1);
            assert!(tip.is_some_and(|tip| tip.len() >= 7));
        }
        other => panic!("{other:?}"),
    }
    assert!(answered_events(&fixture, &patch).is_empty());
}

#[test]
fn qa_close_with_unfinished_work_on_a_paused_patch_keeps_it_paused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo hi > dirty.txt"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");
    let close = AnswerAction::Close {
        resolution: Resolution::Dropped,
        cleanup: Cleanup::Delete,
    };

    let error = client.answer(ask, close.clone()).expect_err("unfinished");

    assert_eq!(error.code, code::UNFINISHED_WORK, "{error:?}");
    let listed = client.listed(&patch);
    assert_eq!(listed.status, PatchStatus::Paused);
    assert!(listed.stuck.is_none());
    assert!(
        !fixture
            .log_types(&patch)
            .iter()
            .any(|t| t == "PatchResumed")
    );
    let resent = client.answer_with(AskAnswer {
        action: Some(close),
        confirm: true,
        ..bare(ask)
    });
    assert_eq!(resent, Ok(()));
    eventually("the patch closes", || {
        (client.listed(&patch).status == PatchStatus::Closed).then_some(())
    });
    assert!(
        !fixture
            .log_types(&patch)
            .iter()
            .any(|t| t == "PatchResumed")
    );
}

#[test]
fn qa_a_refused_answer_to_a_paused_patch_leaves_it_paused_and_resume_carries_on() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");

    let error = client.answer_with(bare(ask)).expect_err("doesn't fit");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert_eq!(client.listed(&patch).status, PatchStatus::Paused);
    // A second pause is still a no-op, a resume carries it on to its ask.
    or_panic(client.pause(&patch), "second pause");
    let resumed = or_panic(client.resume(&patch), "patch.resume");
    assert_ne!(resumed.status, PatchStatus::Paused);
    assert_eq!(client.answer(ask, AnswerAction::Continue), Ok(()));
    eventually("the patch carries on to a new ask", || {
        (fixture.ask_kinds(&patch).len() == 2).then_some(())
    });
    let types = fixture.log_types(&patch);
    assert_eq!(
        types.iter().filter(|t| *t == "PatchPaused").count(),
        1,
        "{types:?}"
    );
}

#[test]
fn qa_an_answer_to_a_stuck_patch_whose_log_still_fails_records_nothing() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");
    drop(client);
    drop(daemon);
    fixture.lock_log(&patch);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let before = fixture.log(&patch).len();

    let error = client
        .answer(ask, AnswerAction::Continue)
        .expect_err("stuck");

    assert_eq!(fixture.log(&patch).len(), before);
    assert_ne!(error.code, code::ASK_CLOSED, "{error:?}");
    eventually("the patch is stuck", || {
        client.listed(&patch).stuck.map(drop)
    });
    assert!(client.asks().iter().any(|listed| listed.id == ask));
    // Once the fault clears, the same ask can be answered.
    fixture.unlock_log(&patch);
    assert_eq!(client.answer(ask, AnswerAction::Continue), Ok(()));
    assert_eq!(answered_events(&fixture, &patch).len(), 1);
}

#[test]
fn qa_a_restart_after_an_answer_lists_only_the_new_ask() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let first = client.ask_of(&patch).id;
    or_panic(client.answer(first, AnswerAction::Continue), "ask.answer");
    eventually("the patch carries on to a new ask", || {
        (fixture.ask_kinds(&patch).len() == 2).then_some(())
    });
    let live: Vec<AskId> = eventually("the new ask is listed", || {
        let asks: Vec<AskId> = client.asks().into_iter().map(|a| a.id).collect();
        (asks.len() == 1 && asks[0] != first).then_some(asks)
    });
    drop(client);
    drop(daemon);

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let asks: Vec<AskId> = eventually("the ask is listed", || {
        let asks: Vec<AskId> = client.asks().into_iter().map(|a| a.id).collect();
        (!asks.is_empty()).then_some(asks)
    });
    assert_eq!(asks, live);
    let again = client
        .answer(first, AnswerAction::Continue)
        .expect_err("old");
    assert_eq!(again.code, code::ASK_CLOSED, "{again:?}");
}

#[test]
fn qa_closing_one_patch_drops_only_its_ask() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let one = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "one")),
        "patch.start",
    );
    let two = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "two")),
        "patch.start",
    );
    let first = client.ask_of(&one).id;
    client.ask_of(&two);

    or_panic(
        client.answer(
            first,
            AnswerAction::Close {
                resolution: Resolution::Done,
                cleanup: Cleanup::Keep,
            },
        ),
        "close one",
    );

    let asks = client.asks();
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert_eq!(asks[0].patch.to_string(), two);
}

#[test]
fn qa_resume_after_a_refused_answer_to_a_paused_patch_resumes_it() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");
    let error = client.answer_with(bare(ask)).expect_err("doesn't fit");
    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");

    let resumed = or_panic(client.resume(&patch), "patch.resume");

    assert_ne!(resumed.status, PatchStatus::Paused, "{resumed:?}");
    assert!(
        fixture
            .log_types(&patch)
            .iter()
            .any(|t| t == "PatchResumed"),
        "{:?}",
        fixture.log_types(&patch)
    );
}

#[test]
fn qa_a_valid_answer_after_a_refused_one_resumes_a_paused_patch() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");
    let error = client.answer_with(bare(ask)).expect_err("doesn't fit");
    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");

    assert_eq!(client.answer(ask, AnswerAction::Continue), Ok(()));

    eventually("the patch carries on to a new ask", || {
        (fixture.ask_kinds(&patch).len() == 2).then_some(())
    });
    assert_ne!(client.listed(&patch).status, PatchStatus::Paused);
    let types = fixture.log_types(&patch);
    assert_eq!(
        types.iter().filter(|t| *t == "PatchResumed").count(),
        1,
        "{types:?}"
    );
    assert_eq!(answered_events(&fixture, &patch).len(), 1);
}

#[test]
fn qa_a_refused_and_a_valid_answer_at_once_to_a_paused_patch_record_one() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");
    let (mut bad, mut good) = (fixture.connect(), fixture.connect());

    let refused = thread::spawn(move || bad.answer_with(bare(ask)));
    let recorded = thread::spawn(move || good.answer(ask, AnswerAction::Continue));
    let refused = refused.join().expect("the caller ran");
    let recorded = recorded.join().expect("the caller ran");

    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(recorded, Ok(()));
    eventually("the patch carries on to a new ask", || {
        (fixture.ask_kinds(&patch).len() == 2).then_some(())
    });
    assert_ne!(client.listed(&patch).status, PatchStatus::Paused);
    let types = fixture.log_types(&patch);
    assert_eq!(
        types.iter().filter(|t| *t == "PatchResumed").count(),
        1,
        "{types:?}"
    );
    assert_eq!(answered_events(&fixture, &patch).len(), 1);
}

#[test]
fn qa_a_pause_after_a_refused_answer_to_a_paused_patch_records_nothing() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");
    client.answer_with(bare(ask)).expect_err("doesn't fit");
    let before = fixture.log(&patch).len();

    let paused = or_panic(client.pause(&patch), "second pause");

    assert_eq!(paused.status, PatchStatus::Paused);
    assert_eq!(fixture.log(&patch).len(), before);
    assert!(client.asks().iter().any(|listed| listed.id == ask));
}

#[test]
fn qa_a_refused_answer_to_a_paused_patch_survives_a_restart_paused() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");
    client.answer_with(bare(ask)).expect_err("doesn't fit");
    drop(client);
    drop(daemon);

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    assert_eq!(client.listed(&patch).status, PatchStatus::Paused);
    assert!(client.asks().iter().any(|listed| listed.id == ask));
    assert_eq!(client.answer(ask, AnswerAction::Continue), Ok(()));
    eventually("the patch carries on to a new ask", || {
        (fixture.ask_kinds(&patch).len() == 2).then_some(())
    });
}

/// A refused answer and a resume race on a paused patch: whichever lands
/// first, the patch is left carried, and a valid answer moves it on.
#[test]
fn a_refused_answer_and_a_resume_at_once_leave_the_patch_carried() {
    // The race lands differently from one try to the next.
    for _ in 0..20 {
        let fixture = Fixture::new();
        let _daemon = fixture.serve();
        let mut client = fixture.connect();
        let patch = or_panic(
            client.start(fixture.start_params(&shell_flow("true"), "check")),
            "patch.start",
        );
        let ask = client.ask_of(&patch).id;
        or_panic(client.pause(&patch), "patch.pause");
        let (mut bad, mut other) = (fixture.connect(), fixture.connect());
        let resuming = patch.clone();
        let refused = thread::spawn(move || bad.answer_with(bare(ask)));
        let resumed = thread::spawn(move || other.resume(&resuming));
        assert!(refused.join().expect("ran").is_err());
        let resumed = resumed.join().expect("ran");
        assert!(resumed.is_ok(), "{resumed:?}");
        assert_eq!(client.answer(ask, AnswerAction::Continue), Ok(()));
        eventually("the patch carries on to a new ask", || {
            (fixture.ask_kinds(&patch).len() == 2).then_some(())
        });
        assert_ne!(client.listed(&patch).status, PatchStatus::Paused);
    }
}

/// A pause right after a refused answer replies paused, and a valid answer
/// then moves the patch on to its next ask.
#[test]
fn a_pause_right_after_a_refused_answer_lets_a_valid_answer_move_the_patch_on() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(client.pause(&patch), "patch.pause");

    client.answer_with(bare(ask)).expect_err("doesn't fit");
    let paused = or_panic(client.pause(&patch), "patch.pause");

    assert_eq!(paused.status, PatchStatus::Paused);
    assert_eq!(client.answer(ask, AnswerAction::Continue), Ok(()));
    eventually("the patch carries on to a new ask", || {
        (fixture.ask_kinds(&patch).len() == 2).then_some(())
    });
    assert_ne!(client.listed(&patch).status, PatchStatus::Paused);
}

/// The daemon stopped while a refused answer and a resume race exits
/// cleanly, and the next one finds the patch paused or carried on to an
/// ask, never running with nothing carrying it.
#[test]
fn a_stop_during_a_refused_answer_and_a_resume_leaves_the_patch_paused_or_carried() {
    // The race lands differently from one try to the next.
    for _ in 0..5 {
        let fixture = Fixture::new();
        let mut daemon = serve_child(&fixture);
        let mut client = fixture.connect();
        let patch = or_panic(
            client.start(fixture.start_params(&shell_flow("true"), "check")),
            "patch.start",
        );
        let ask = client.ask_of(&patch).id;
        or_panic(client.pause(&patch), "patch.pause");
        let (mut bad, mut other) = (fixture.connect(), fixture.connect());
        let resuming = patch.clone();
        let refused = thread::spawn(move || bad.answer_with(bare(ask)));
        let resumed = thread::spawn(move || other.resume(&resuming));
        let pid = daemon.id().to_string();
        or_panic(
            Command::new("kill").args(["-TERM", &pid]).status(),
            "kill -TERM",
        );

        let status = eventually("the daemon exits", || daemon.try_wait().ok().flatten());
        assert!(status.success(), "{status:?}");
        let _ = (refused.join(), resumed.join());
        let _daemon = fixture.serve();
        let mut client = fixture.connect();
        eventually("the patch is paused or waits on an ask", || {
            matches!(
                client.listed(&patch).status,
                PatchStatus::Paused | PatchStatus::NeedsYou
            )
            .then_some(())
        });
    }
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
fn a_daemon_ends_with_a_test_that_panics_before_its_guard() {
    let mut spawned: Option<Child> = None;
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let fixture = Fixture::new();
        let child = spawned.insert(or_panic(
            fixture
                .command(&["serve"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn(),
            "serve did not run",
        ));
        let socket = fixture.home.join("patchbayd.sock");
        eventually("the socket answers", || {
            UnixStream::connect(&socket).ok().map(drop)
        });
        panic!("the test fails before it guards daemon {}", child.id());
    }));

    assert!(ended.is_err());
    let mut child = or_panic(spawned.ok_or("no daemon"), "spawned");
    let pid = child.id().to_string();
    eventually("the daemon ends", || (!running(&pid)).then_some(()));
    let _ = child.wait();
}

// #226: `subscribe` to `patches` and `asks`.

/// A brief long enough that a few dozen snapshots overflow a socket's buffers.
fn long_brief(n: usize) -> String {
    format!("{n} {}", "x".repeat(20_000))
}

/// Starts `count` patches with long briefs, one after the other: each waits
/// on its ask before the next starts, so no start forks while another
/// takes its log (#259).
fn start_waiting(fixture: &Fixture, client: &mut Client, count: usize) -> Vec<String> {
    (0..count)
        .map(|n| {
            let patch = or_panic(
                client.start(fixture.start_params(&shell_flow("true"), &long_brief(n))),
                "patch.start",
            );
            client.ask_of(&patch);
            patch
        })
        .collect()
}

/// Pauses and resumes `patches` in turn, `rounds` times, once each waits on
/// its ask: no run is forking beside the actors that take a patch's log
/// again (#259).
fn pause_and_resume(client: &mut Client, patches: &[String], rounds: usize) {
    for _ in 0..rounds {
        for patch in patches {
            or_panic(client.pause(patch), "patch.pause");
            or_panic(client.resume(patch), "patch.resume");
        }
    }
}

#[test]
fn subscriber_gets_a_snapshot_then_changes() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let first = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "one")),
        "patch.start",
    );
    // Waiting on its ask, so no start forks beside the next one (#259).
    client.ask_of(&first);
    let mut watcher = fixture.connect();

    or_panic(watcher.subscribe(vec![Topic::Patches]), "subscribe");

    let snapshot = watcher.patches_until(|_| true);
    assert_eq!(
        snapshot
            .iter()
            .map(|p| p.id.to_string())
            .collect::<Vec<_>>(),
        std::slice::from_ref(&first)
    );
    let second = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "two")),
        "patch.start",
    );
    client.ask_of(&second);
    let two = watcher.patches_until(|patches| patches.len() == 2);
    assert!(two.iter().any(|p| p.id.to_string() == second));
    or_panic(client.pause(&second), "patch.pause");
    let paused = watcher.patches_until(|patches| {
        patches
            .iter()
            .any(|p| p.id.to_string() == second && p.status == PatchStatus::Paused)
    });
    assert_eq!(paused.len(), 2);
}

#[test]
fn asks_subscriber_sees_an_ask_replaced_in_one_change() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let first = client.ask_of(&patch);
    let mut watcher = fixture.connect();
    or_panic(watcher.subscribe(vec![Topic::Asks]), "subscribe");
    let snapshot = watcher.asks_until(|_| true);
    assert_eq!(snapshot, vec![first.clone()]);

    or_panic(client.answer(first.id, continue_on()), "ask.answer");

    let replaced = watcher.asks_until(|asks| asks.iter().any(|ask| ask.id != first.id));
    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(replaced[0].patch.to_string(), patch);
}

#[test]
fn slow_subscriber_never_blocks_a_patch() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut slow = fixture.connect();
    or_panic(
        slow.subscribe(vec![Topic::Patches, Topic::Asks]),
        "subscribe",
    );
    // `slow` reads nothing from here on.
    let mut client = fixture.connect();
    let started = Instant::now();

    let patches = start_waiting(&fixture, &mut client, 2);
    pause_and_resume(&mut client, &patches, 4);

    for patch in &patches {
        assert_ne!(client.listed(patch).status, PatchStatus::Paused);
    }
    assert!(
        started.elapsed() < Duration::from_secs(25),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn slow_subscriber_reads_only_the_latest_snapshot() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut slow = fixture.connect();
    or_panic(
        slow.subscribe(vec![Topic::Patches, Topic::Asks]),
        "subscribe",
    );
    let mut client = fixture.connect();
    let patches = start_waiting(&fixture, &mut client, 2);
    let changes = 2 + 2 * 2 * 4;
    pause_and_resume(&mut client, &patches, 4);
    let (listed, asks) = (client.list(), client.asks());

    // Reads now: the socket holds what fitted before the daemon's writer
    // blocked, then the one latest snapshot that replaced the rest.
    let (mut seen, mut latest_patches, mut latest_asks) = (0, None, None);
    while latest_patches.as_ref() != Some(&listed) || latest_asks.as_ref() != Some(&asks) {
        match slow.event().body {
            EventBody::Patches(patches) => {
                seen += 1;
                latest_patches = Some(patches);
            }
            EventBody::Asks(asks) => latest_asks = Some(asks),
            _ => {}
        }
    }

    assert!(
        seen < changes,
        "{seen} patches snapshots for {changes} changes"
    );
}

#[test]
fn subscribing_again_gives_a_fresh_snapshot_on_one_stream() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let one = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "one")),
        "patch.start",
    );
    // Settled on its ask, so no change arrives before the second answer.
    client.ask_of(&one);
    let mut watcher = fixture.connect();
    or_panic(watcher.subscribe(vec![Topic::Patches]), "subscribe");
    watcher.patches_until(|_| true);

    or_panic(watcher.subscribe(vec![Topic::Patches]), "subscribe again");

    let fresh = watcher.patches_until(|_| true);
    assert_eq!(fresh.len(), 1);
    or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "two")),
        "patch.start",
    );
    let mut previous = fresh;
    let mut stream = Vec::new();
    // Everything the daemon pushed before it answers the barrier.
    let mut changed = false;
    while !changed {
        let next = watcher.patches_until(|_| true);
        changed = next.len() == 2;
        stream.push(next);
    }
    let (_, rest) = watcher.call_with_events(Method::AskList);
    stream.extend(rest.into_iter().filter_map(|event| match event.body {
        EventBody::Patches(patches) => Some(patches),
        _ => None,
    }));
    for next in stream {
        assert_ne!(next, previous, "the same snapshot twice in a row");
        previous = next;
    }
}

// qa #226.

#[test]
fn qa_a_stopping_daemon_finishes_a_reply_it_is_writing() {
    let fixture = Fixture::new();
    let mut daemon = fixture.serve();
    let mut client = fixture.connect();
    start_waiting(&fixture, &mut client, 3);
    let mut lister = fixture.connect();
    let line = or_panic(
        pb_proto::to_line(&Line::Request(Request {
            id: RequestId::Number(1),
            method: Method::PatchList,
        })),
        "request line",
    );
    // A list of 60 KB: the daemon's writer waits for this client to read.
    or_panic(writeln!(lister.stream, "{line}"), "write request");
    thread::sleep(Duration::from_millis(500));

    let pid = daemon.child.id().to_string();
    or_panic(
        Command::new("kill").args(["-TERM", &pid]).status(),
        "kill -TERM",
    );
    // Reads well within the daemon's 2 s for unsent replies.
    thread::sleep(Duration::from_millis(300));
    let mut text = String::new();
    or_panic(lister.reader.read_line(&mut text), "read reply");

    let reply = pb_proto::from_line(text.trim_end());
    assert!(
        matches!(reply, Ok(Line::Response(_))),
        "a cut reply of {} bytes",
        text.len()
    );
    eventually("the daemon exits", || {
        daemon.child.try_wait().ok().flatten()
    });
}

#[test]
fn qa_subscribing_to_asks_after_patches_keeps_both() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    or_panic(watcher.subscribe(vec![Topic::Patches]), "subscribe patches");
    watcher.patches_until(|_| true);
    or_panic(watcher.subscribe(vec![Topic::Asks]), "subscribe asks");
    watcher.asks_until(|_| true);

    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "one")),
        "patch.start",
    );
    client.ask_of(&patch);

    let (mut in_patches, mut in_asks) = (false, false);
    while !(in_patches && in_asks) {
        match watcher.event().body {
            EventBody::Patches(patches) => {
                in_patches |= patches.iter().any(|p| p.id.to_string() == patch);
            }
            EventBody::Asks(asks) => in_asks |= asks.iter().any(|a| a.patch.to_string() == patch),
            _ => {}
        }
    }
}

#[test]
fn qa_subscribing_to_nothing_answers_and_pushes_nothing() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();

    or_panic(watcher.subscribe(Vec::new()), "subscribe to nothing");

    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "one")),
        "patch.start",
    );
    client.ask_of(&patch);
    let (_, events) = watcher.call_with_events(Method::AskList);
    assert_eq!(events, Vec::new());
}

#[test]
fn qa_a_topic_named_twice_gives_one_snapshot() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut watcher = fixture.connect();

    or_panic(
        watcher.subscribe(vec![Topic::Patches, Topic::Patches]),
        "subscribe",
    );

    assert_eq!(watcher.event().body, EventBody::Patches(Vec::new()));
    let (_, events) = watcher.call_with_events(Method::AskList);
    assert_eq!(events, Vec::new());
}

#[test]
fn qa_after_a_restart_a_subscriber_gets_the_patches_the_daemon_found() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patches = start_waiting(&fixture, &mut client, 2);
    or_panic(client.pause(&patches[0]), "patch.pause");
    drop(client);
    drop(daemon);

    let _daemon = fixture.serve();
    let mut watcher = fixture.connect();
    or_panic(
        watcher.subscribe(vec![Topic::Patches, Topic::Asks]),
        "subscribe",
    );
    let mut client = fixture.connect();
    client.ask_of(&patches[1]);
    let (listed, asks) = (client.list(), client.asks());

    let (mut latest_patches, mut latest_asks) = (None, None);
    while latest_patches.as_ref() != Some(&listed) || latest_asks.as_ref() != Some(&asks) {
        match watcher.event().body {
            EventBody::Patches(patches) => latest_patches = Some(patches),
            EventBody::Asks(seen) => latest_asks = Some(seen),
            _ => {}
        }
    }
    assert_eq!(listed.len(), 2);
}

#[test]
fn qa_a_subscriber_that_hangs_up_leaves_the_others_served() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut gone = fixture.connect();
    or_panic(gone.subscribe(vec![Topic::Patches]), "subscribe");
    drop(gone);
    let mut watcher = fixture.connect();
    or_panic(watcher.subscribe(vec![Topic::Patches]), "subscribe");
    watcher.patches_until(|_| true);

    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "one")),
        "patch.start",
    );

    watcher.patches_until(|patches| patches.iter().any(|p| p.id.to_string() == patch));
}

/// Two shell steps joined by an edge: `first` ends, `second` runs, then an ask.
fn two_steps() -> String {
    "name = \"Two\"\nstart = \"first\"\n\n[[step]]\nid = \"first\"\nkind = \"shell\"\ncommand = \"true\"\n\n[[step]]\nid = \"second\"\nkind = \"shell\"\ncommand = \"exit 1\"\n\n[[edge]]\nfrom = \"first\"\nto = \"second\"\n".to_string()
}

#[test]
fn patch_get_shows_steps_runs_and_asks() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&two_steps(), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch);

    let view = or_panic(client.get(&patch), "patch.get");

    let steps: Vec<&str> = view.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(steps, ["first", "second"]);
    let run = &view.steps[0].runs[0];
    assert_eq!(run.key.to_string(), "p1/first#1");
    assert_eq!(run.state, RunState::Done);
    assert!(run.outcome.is_some(), "{run:?}");
    assert_eq!(run.runs_used, 1);
    assert!(run.terminal.is_some(), "{run:?}");
    assert!(run.handoff, "{run:?}");
    assert_eq!(view.edges_taken.len(), 1);
    assert_eq!(view.asks, vec![ask]);
    assert_eq!(view.summary.id.to_string(), patch);
}

#[test]
fn patch_view_carries_the_step_run_cap() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let flow = two_steps().replacen(
        "command = \"true\"\n",
        "command = \"true\"\nmax_runs = 2\n",
        1,
    );
    let patch = or_panic(
        client.start(fixture.start_params(&flow, "cap")),
        "patch.start",
    );

    let view = or_panic(client.get(&patch), "patch.get");

    let caps: Vec<u32> = view.steps.iter().map(|s| s.max_runs).collect();
    assert_eq!(caps, [2, 3]);
}

#[test]
fn patch_view_names_the_ends_of_taken_edges() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let flow = two_steps().replace("to = \"second\"\n", "to = \"second\"\nlabel = \"go on\"\n");
    let patch = or_panic(
        client.start(fixture.start_params(&flow, "ends")),
        "patch.start",
    );
    client.ask_of(&patch);

    let view = or_panic(client.get(&patch), "patch.get");

    let taken: Vec<(String, String, Option<String>)> = view
        .edges_taken
        .iter()
        .map(|e| (e.from.to_string(), e.to.to_string(), e.label.clone()))
        .collect();
    assert_eq!(
        taken,
        [(
            "first".to_string(),
            "second".to_string(),
            Some("go on".to_string())
        )]
    );
}

#[test]
fn a_just_started_patch_has_its_workflows_steps() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&two_steps(), "check")),
        "patch.start",
    );

    let view = or_panic(client.get(&patch), "patch.get");

    let steps: Vec<&str> = view.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(steps, ["first", "second"]);
}

#[test]
fn patch_get_of_an_unknown_patch_is_invalid_params() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let error = client
        .get(&Uuid::new_v4().to_string())
        .expect_err("no such patch");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
}

#[test]
fn patch_subscriber_gets_the_view_then_changes() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch);
    let mut watcher = fixture.connect();
    or_panic(
        watcher.subscribe(vec![Topic::Patch(patch_id(&patch))]),
        "subscribe",
    );
    let first = watcher.view_until(|_| true);
    assert_eq!(first.asks, vec![ask.clone()]);
    assert_eq!(first.steps[0].runs.len(), 1);

    or_panic(client.answer(ask.id, continue_on()), "ask.answer");

    let later = watcher.view_until(|view| view.steps[0].runs.len() == 2);
    assert_eq!(later.summary.id.to_string(), patch);
}

#[test]
fn subscribing_to_an_unknown_patch_is_invalid_params() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let error = client
        .subscribe(vec![
            Topic::Patches,
            Topic::Patch(patch_id(&Uuid::new_v4().to_string())),
        ])
        .expect_err("no such patch");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
}

#[test]
fn a_closed_patch_still_has_a_view() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let close = AnswerAction::Close {
        resolution: Resolution::Dropped,
        cleanup: Cleanup::Keep,
    };
    or_panic(client.answer(ask, close), "ask.answer");
    eventually("the patch closes", || {
        (client.listed(&patch).status == PatchStatus::Closed).then_some(())
    });
    drop(client);
    drop(daemon);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let view = or_panic(client.get(&patch), "patch.get");

    assert_eq!(view.summary.status, PatchStatus::Closed);
    assert_eq!(view.steps.len(), 1);
    assert_eq!(view.steps[0].runs.len(), 1);
    assert_eq!(view.steps[0].runs[0].state, RunState::Done);
    assert!(view.asks.is_empty());
}

#[test]
fn qa_a_refused_subscribe_keeps_the_topics_the_connection_had() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    or_panic(watcher.subscribe(vec![Topic::Patches]), "subscribe");
    watcher.patches_until(|_| true);

    watcher
        .subscribe(vec![
            Topic::Patches,
            Topic::Patch(patch_id(&Uuid::new_v4().to_string())),
        ])
        .expect_err("no such patch");
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "one")),
        "patch.start",
    );

    watcher.patches_until(|patches| patches.iter().any(|p| p.id.to_string() == patch));
}

#[test]
fn qa_a_closed_patch_has_the_same_view_after_a_restart() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&two_steps(), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let close = AnswerAction::Close {
        resolution: Resolution::Dropped,
        cleanup: Cleanup::Keep,
    };
    or_panic(client.answer(ask, close), "ask.answer");
    let live = eventually("the patch closes", || {
        let view = or_panic(client.get(&patch), "patch.get");
        (view.summary.status == PatchStatus::Closed && view.asks.is_empty()).then_some(view)
    });
    drop(client);
    drop(daemon);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let folded = or_panic(client.get(&patch), "patch.get");

    assert_eq!(folded, live);
}

#[test]
fn qa_a_patch_view_has_the_row_patch_list_shows() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&two_steps(), "check")),
        "patch.start",
    );
    client.ask_of(&patch);

    let view = or_panic(client.get(&patch), "patch.get");

    assert_eq!(view.summary, client.listed(&patch));
    assert_eq!(view.steps[1].runs.len(), 1, "{view:?}");
    assert_eq!(view.steps[1].runs[0].state, RunState::Done);
}

#[test]
fn qa_a_paused_patch_has_a_view_across_a_restart() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&two_steps(), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch);
    or_panic(client.pause(&patch), "patch.pause");
    let live = or_panic(client.get(&patch), "patch.get");
    drop(client);
    drop(daemon);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let folded = or_panic(client.get(&patch), "patch.get");

    assert_eq!(folded.summary.status, PatchStatus::Paused);
    assert_eq!(folded.asks, vec![ask]);
    assert_eq!(folded, live);
}

#[test]
fn qa_a_stuck_patch_has_its_stuck_row_for_a_view() {
    let fixture = Fixture::new();
    let patch = fixture.patch_cut_off("stuck");
    fixture.lock_log(&patch);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    eventually("the patch is stuck", || {
        client.listed(&patch).stuck.map(drop)
    });

    let view = or_panic(client.get(&patch), "patch.get");
    let listed = client.listed(&patch);
    or_panic(
        client.subscribe(vec![Topic::Patch(patch_id(&patch))]),
        "subscribe",
    );

    assert!(view.summary.stuck.is_some(), "{view:?}");
    assert_eq!(view.summary, listed);
    fixture.unlock_log(&patch);
}

#[test]
fn qa_subscribing_to_a_patch_again_sends_a_fresh_view() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    let mut watcher = fixture.connect();
    let topic = Topic::Patch(patch_id(&patch));
    or_panic(watcher.subscribe(vec![topic.clone()]), "subscribe");
    let first = watcher.view_until(|view| !view.asks.is_empty());

    or_panic(watcher.subscribe(vec![topic]), "subscribe again");

    assert_eq!(watcher.view_until(|_| true), first);
}

#[test]
fn qa_two_patch_topics_on_one_connection_each_get_their_views() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patches = start_waiting(&fixture, &mut client, 2);
    let mut watcher = fixture.connect();
    or_panic(
        watcher.subscribe(vec![Topic::Patch(patch_id(&patches[0]))]),
        "subscribe",
    );
    watcher.view_until(|view| view.summary.id.to_string() == patches[0]);
    or_panic(
        watcher.subscribe(vec![Topic::Patch(patch_id(&patches[1]))]),
        "subscribe",
    );
    watcher.view_until(|view| view.summary.id.to_string() == patches[1]);

    let ask = client.ask_of(&patches[0]);
    or_panic(client.answer(ask.id, continue_on()), "ask.answer");

    let later = watcher.view_until(|view| {
        view.summary.id.to_string() == patches[0] && view.steps[0].runs.len() == 2
    });
    assert_eq!(later.summary.id.to_string(), patches[0]);
}

#[test]
fn qa_a_patch_topic_gets_no_views_of_other_patches() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patches = start_waiting(&fixture, &mut client, 2);
    let mut watcher = fixture.connect();
    or_panic(
        watcher.subscribe(vec![Topic::Patch(patch_id(&patches[0]))]),
        "subscribe",
    );
    watcher.view_until(|_| true);

    let ask = client.ask_of(&patches[1]);
    or_panic(client.answer(ask.id, continue_on()), "ask.answer");
    client.ask_of(&patches[1]);
    let (_, events) = watcher.call_with_events(Method::AskList);

    assert!(
        events
            .iter()
            .all(|event| event.topic == Topic::Patch(patch_id(&patches[0]))),
        "{events:?}"
    );
}

#[test]
fn qa_a_refused_subscribe_keeps_the_asks_topic() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    or_panic(watcher.subscribe(vec![Topic::Asks]), "subscribe");
    watcher.asks_until(|_| true);

    watcher
        .subscribe(vec![
            Topic::Asks,
            Topic::Patch(patch_id(&Uuid::new_v4().to_string())),
        ])
        .expect_err("no such patch");
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "one")),
        "patch.start",
    );

    watcher.asks_until(|asks| asks.iter().any(|ask| ask.patch.to_string() == patch));
}

#[test]
fn qa_a_refused_subscribe_keeps_the_patch_topic() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch);
    let mut watcher = fixture.connect();
    or_panic(
        watcher.subscribe(vec![Topic::Patch(patch_id(&patch))]),
        "subscribe",
    );
    watcher.view_until(|view| view.asks == vec![ask.clone()]);

    watcher
        .subscribe(vec![
            Topic::Patch(patch_id(&patch)),
            Topic::Patch(patch_id(&Uuid::new_v4().to_string())),
        ])
        .expect_err("no such patch");
    or_panic(client.answer(ask.id, continue_on()), "ask.answer");

    watcher.view_until(|view| view.steps[0].runs.len() == 2);
}

#[test]
fn qa_a_patch_subscribed_as_it_starts_gets_its_steps_first() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&two_steps(), "check")),
        "patch.start",
    );
    let mut watcher = fixture.connect();
    or_panic(
        watcher.subscribe(vec![Topic::Patch(patch_id(&patch))]),
        "subscribe",
    );

    let first = watcher.view_until(|_| true);

    let steps: Vec<&str> = first.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(steps, ["first", "second"]);
}

// #251: run output as recordings.

/// The assistant message `claude -p` streams for one line of text.
fn assistant_line(text: &str) -> String {
    format!(
        "printf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}'"
    )
}

/// The assistant message of one `Edit` tool call.
fn tool_line() -> &'static str {
    "printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"name\":\"Edit\",\"input\":{\"file_path\":\"src/a.rs\"}}]}}'"
}

/// The final `result` line, as `claude -p` prints it.
const RESULT_LINE: &str = "printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"total_cost_usd\":0.84,\"duration_ms\":372000,\"num_turns\":41,\"usage\":{\"input_tokens\":1000,\"output_tokens\":200}}'";

/// The terminal of the patch's first run, once it has one.
fn terminal_of(client: &mut Client, patch: &str) -> TerminalId {
    eventually("the first run has a terminal", || {
        let view = or_panic(client.get(patch), "patch.get");
        view.steps.first()?.runs.first()?.terminal
    })
}

/// The frames of terminal `terminal`'s recording and the text each shows.
fn recording(fixture: &Fixture, terminal: TerminalId) -> Vec<(pb_proto::Frame, String)> {
    let path = fixture
        .home
        .join("recordings")
        .join(format!("{terminal}.pbrec"));
    let text = fs::read_to_string(&path).unwrap_or_default();
    text.lines()
        .map(|line| {
            let line: RecordingLine = or_panic(serde_json::from_str(line), "a recording line");
            assert_eq!(line.v, 1);
            let shown = shown(&line.frame);
            (line.frame, shown)
        })
        .collect()
}

fn shown(frame: &pb_proto::Frame) -> String {
    let bytes = or_panic(
        base64::engine::general_purpose::STANDARD.decode(&frame.bytes_b64),
        "base64",
    );
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Waits until the patch waits on an ask, then returns its recording.
fn finished_recording(
    fixture: &Fixture,
    client: &mut Client,
    patch: &str,
) -> Vec<(pb_proto::Frame, String)> {
    let terminal = terminal_of(client, patch);
    client.ask_of(patch);
    recording(fixture, terminal)
}

#[test]
fn run_output_is_recorded_as_frames() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\n{}\n{}\n{WRITE_HANDOFF}",
        Fixture::init_line(),
        assistant_line("On it"),
        tool_line()
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let shell = or_panic(
        client.start(fixture.start_params(&shell_flow("echo one; echo two"), "one")),
        "patch.start",
    );
    let agent = or_panic(
        client.start(fixture.start_params(AGENT, "two")),
        "patch.start",
    );

    let shell_frames = finished_recording(&fixture, &mut client, &shell);
    let agent_frames = finished_recording(&fixture, &mut client, &agent);

    let texts = |frames: &[(pb_proto::Frame, String)]| -> Vec<String> {
        frames.iter().map(|(_, text)| text.clone()).collect()
    };
    let seqs = |frames: &[(pb_proto::Frame, String)]| -> Vec<u64> {
        frames.iter().map(|(frame, _)| frame.seq).collect()
    };
    assert_eq!(texts(&shell_frames)[..2], ["one\n", "two\n"]);
    assert_eq!(texts(&agent_frames)[..2], ["On it\n", "▸ Edit src/a.rs\n"]);
    assert_eq!(seqs(&shell_frames), [1, 2, 3]);
    assert_eq!(seqs(&agent_frames), [1, 2, 3]);
}

#[test]
fn headless_result_becomes_a_summary_frame() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\n{}\n{RESULT_LINE}\n{WRITE_HANDOFF}",
        Fixture::init_line(),
        assistant_line("Done")
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "fix it")),
        "patch.start",
    );

    let frames = finished_recording(&fixture, &mut client, &patch);

    let (last, text) = frames.last().expect("a frame");
    assert_eq!(text, "── done · $0.84 · 6m12s · 41 turns\n");
    let Some(pb_proto::FrameKind::Done(summary)) = &last.kind else {
        panic!("not a done frame: {last:?}");
    };
    assert_eq!(summary.cost_usd, Some(0.84));
    assert_eq!(summary.duration_ms, 372_000);
    assert_eq!(summary.turns, Some(41));
    assert_eq!(summary.input_tokens, Some(1000));
    assert_eq!(summary.output_tokens, Some(200));
    // The log is the decider's: the cost isn't an event.
    let log = fixture.log(&patch);
    assert!(
        !log.iter().any(|event| event.to_string().contains("0.84")),
        "{log:?}"
    );
}

#[test]
fn run_warnings_are_recorded() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    // A link where the daemon writes the handoff: it won't write through it.
    let command = "mkdir -p .patchbay && ln -s /tmp .patchbay/handoffs";
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow(command), "link")),
        "patch.start",
    );

    let frames = finished_recording(&fixture, &mut client, &patch);

    let warning = frames
        .iter()
        .find(|(frame, _)| frame.kind == Some(pb_proto::FrameKind::Warning))
        .unwrap_or_else(|| panic!("no warning frame: {frames:?}"));
    assert!(warning.1.contains("symlink"), "{}", warning.1);
    assert!(
        fixture.daemon_log().contains("symlink"),
        "{}",
        fixture.daemon_log()
    );
}

/// A fake `claude` that prints `a` and `b`, waits for `release`, then prints `c`.
fn fake_printing_around(fixture: &Fixture, release: &Path) {
    fixture.fake(&format!(
        "{}\n{}\n{}\n{}\n{}\n{WRITE_HANDOFF}",
        Fixture::init_line(),
        assistant_line("a"),
        assistant_line("b"),
        until_exists(release),
        assistant_line("c"),
    ));
}

#[test]
fn terminal_subscription_replays_then_follows() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_printing_around(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "go")),
        "patch.start",
    );
    let terminal = terminal_of(&mut client, &patch);
    eventually("frames 1 and 2 are recorded", || {
        (recording(&fixture, terminal).len() == 2).then_some(())
    });

    or_panic(
        watcher.subscribe_since(vec![Topic::Terminal(terminal)], Some(1)),
        "subscribe",
    );
    or_panic(fs::write(&release, ""), "release");

    let mut seen = Vec::new();
    while seen.len() < 3 {
        let EventBody::Terminal(frame) = watcher.event().body else {
            panic!("not a terminal frame");
        };
        seen.push((frame.seq, shown(&frame)));
    }
    // b was replayed, c followed live, then the run's end; nothing twice or missing.
    assert_eq!(seen[0], (2, "b\n".to_string()));
    assert_eq!(seen[1], (3, "c\n".to_string()));
    assert_eq!(seen[2].0, 4);
}

#[test]
fn live_frames_are_marked_and_replayed_ones_are_not() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_printing_around(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "go")),
        "patch.start",
    );
    let terminal = terminal_of(&mut client, &patch);
    eventually("frames 1 and 2 are recorded", || {
        (recording(&fixture, terminal).len() == 2).then_some(())
    });

    or_panic(
        watcher.subscribe_since(vec![Topic::Terminal(terminal)], Some(0)),
        "subscribe",
    );
    or_panic(fs::write(&release, ""), "release");

    let mut seen = Vec::new();
    while seen.len() < 3 {
        let EventBody::Terminal(frame) = watcher.event().body else {
            panic!("not a terminal frame");
        };
        // On the wire the field is there when live and absent otherwise.
        let wire = or_panic(serde_json::to_value(&frame), "a frame as json");
        seen.push((
            frame.seq,
            wire.get("live") == Some(&serde_json::json!(true)),
        ));
    }
    assert_eq!(seen, [(1, false), (2, false), (3, true)]);
}

#[test]
fn a_run_without_a_result_line_ends_with_a_done_frame() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let failing = or_panic(
        client.start(fixture.start_params(&shell_flow("echo bad; exit 3"), "fail")),
        "patch.start",
    );
    fixture.fake(&format!("{}\nkill -9 $$", Fixture::init_line()));
    let killed = or_panic(
        client.start(fixture.start_params(AGENT, "kill")),
        "patch.start",
    );

    let shell_frames = finished_recording(&fixture, &mut client, &failing);
    let agent_frames = finished_recording(&fixture, &mut client, &killed);

    let done = |frames: &[(pb_proto::Frame, String)]| match &frames.last().expect("a frame").0.kind
    {
        Some(pb_proto::FrameKind::Done(summary)) => summary.clone(),
        other => panic!("not a done frame: {other:?}"),
    };
    let shell = done(&shell_frames);
    assert_eq!((shell.exit, shell.signal), (Some(3), None));
    assert!(
        shell_frames
            .last()
            .expect("a frame")
            .1
            .starts_with("── exit 3 · ")
    );
    let agent = done(&agent_frames);
    assert_eq!((agent.exit, agent.signal), (None, Some(9)));
    assert_eq!((agent.cost_usd, agent.turns), (None, None));
    assert!(
        agent_frames
            .last()
            .expect("a frame")
            .1
            .starts_with("── signal 9 · ")
    );
}

#[test]
fn typing_into_a_headless_runs_terminal_is_refused_over_the_socket() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_waiting_for(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "go")),
        "patch.start",
    );
    let terminal = terminal_of(&mut client, &patch);

    let typed = client.call(Method::TerminalInput(pb_proto::TerminalInput::new(
        terminal, "bHMNCg==",
    )));
    let resized = client.call(Method::TerminalResize(pb_proto::TerminalResize::new(
        terminal, 30, 100,
    )));

    for line in [typed, resized] {
        let Line::Error(error) = line else {
            panic!("a headless run's terminal took a call: {line:?}");
        };
        assert_eq!(error.error.code, code::HEADLESS_TERMINAL, "{error:?}");
    }
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn an_unknown_terminal_is_refused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    let terminal = TerminalId::from_uuid(Uuid::new_v4());

    let by_terminal = watcher.subscribe(vec![Topic::Terminal(terminal), Topic::Asks]);

    let error = by_terminal.expect_err("no such terminal");
    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert_eq!(error.message, format!("unknown terminal {terminal}"));
    // All or nothing: the topic beside it was not subscribed.
    or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "one")),
        "patch.start",
    );
    let listed = client.list()[0].id.to_string();
    client.ask_of(&listed);
    let (_, events) = watcher.call_with_events(Method::AskList);
    assert_eq!(events, Vec::new());
}

#[test]
fn an_ended_terminal_replays_then_stays_quiet() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo one"), "one")),
        "patch.start",
    );
    let frames = finished_recording(&fixture, &mut client, &patch);
    let terminal = terminal_of(&mut client, &patch);

    or_panic(
        watcher.subscribe_since(vec![Topic::Terminal(terminal)], Some(0)),
        "subscribe",
    );

    let mut seqs = Vec::new();
    for _ in 0..frames.len() {
        let EventBody::Terminal(frame) = watcher.event().body else {
            panic!("not a terminal frame");
        };
        seqs.push(frame.seq);
    }
    assert_eq!(seqs, [1, 2]);
    let (_, events) = watcher.call_with_events(Method::AskList);
    assert_eq!(events, Vec::new());
}

#[test]
fn a_terminal_subscriber_that_falls_behind_gets_resubscribe() {
    let fixture = Fixture::new();
    let go = fixture.root.join("go");
    // 1000 lines of 3 KB: far more than the kernel's socket buffers and the daemon's.
    let flood = r#"line=$(printf '%3000s' '' | tr ' ' x)
i=0
while [ $i -lt 1000 ]; do
printf '{"type":"assistant","message":{"content":[{"type":"text","text":"%s"}]}}\n' "$line"
i=$((i+1))
done"#;
    fixture.fake(&format!(
        "{}\n{}\n{flood}\n{WRITE_HANDOFF}",
        Fixture::init_line(),
        until_exists(&go),
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "flood")),
        "patch.start",
    );
    let terminal = terminal_of(&mut client, &patch);
    or_panic(
        watcher.subscribe(vec![Topic::Terminal(terminal)]),
        "subscribe",
    );
    or_panic(fs::write(&go, ""), "go");
    // The watcher reads nothing until the run is over.
    client.ask_of(&patch);

    let mut seqs = Vec::new();
    let error = loop {
        match watcher.line() {
            Line::Notification(pb_proto::Notification::Event(event)) => {
                let EventBody::Terminal(frame) = event.body else {
                    panic!("not a terminal frame");
                };
                seqs.push(frame.seq);
            }
            Line::Error(error) => break error.error,
            other => panic!("unexpected: {other:?}"),
        }
    };

    assert_eq!(error.code, code::RESUBSCRIBE, "{error:?}");
    assert_eq!(
        error.data,
        Some(ErrorData::Resubscribe {
            topic: Topic::Terminal(terminal)
        })
    );
    // What came before is whole and in order, and not all of it.
    assert!(!seqs.is_empty() && seqs.len() < 1000, "{}", seqs.len());
    assert!(
        seqs.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "{seqs:?}"
    );
}

// qa #251: recordings.

/// The terminal frames `client` is pushed, `count` of them.
fn frames_pushed(client: &mut Client, count: usize) -> Vec<(u64, String)> {
    (0..count)
        .map(|_| match client.event().body {
            EventBody::Terminal(frame) => (frame.seq, shown(&frame)),
            other => panic!("not a terminal frame: {other:?}"),
        })
        .collect()
}

fn is_done(frame: &pb_proto::Frame) -> bool {
    matches!(frame.kind, Some(pb_proto::FrameKind::Done(_)))
}

#[test]
fn qa_each_run_of_a_patch_has_its_own_recording_from_seq_1() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo hi"), "two runs")),
        "patch.start",
    );
    let ask = client.ask_of(&patch);
    or_panic(client.answer(ask.id, continue_on()), "answer");
    eventually("the patch carries on to a new ask", || {
        (fixture.ask_kinds(&patch).len() == 2).then_some(())
    });

    let view = or_panic(client.get(&patch), "patch.get");
    let terminals: Vec<TerminalId> = view.steps[0]
        .runs
        .iter()
        .filter_map(|run| run.terminal)
        .collect();

    assert_eq!(terminals.len(), 2, "{view:?}");
    assert_ne!(terminals[0], terminals[1]);
    for terminal in terminals {
        let frames = recording(&fixture, terminal);
        let seqs: Vec<u64> = frames.iter().map(|(frame, _)| frame.seq).collect();
        assert_eq!(seqs, [1, 2], "{frames:?}");
        assert_eq!(frames[0].1, "hi\n");
        assert!(is_done(&frames[1].0), "{frames:?}");
    }
}

#[test]
fn qa_subscribing_to_a_terminal_again_replays_from_the_new_since() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo one; echo two"), "again")),
        "patch.start",
    );
    finished_recording(&fixture, &mut client, &patch);
    let terminal = terminal_of(&mut client, &patch);
    or_panic(
        watcher.subscribe_since(vec![Topic::Terminal(terminal)], Some(0)),
        "subscribe",
    );
    let first = frames_pushed(&mut watcher, 3);

    or_panic(
        watcher.subscribe_since(vec![Topic::Terminal(terminal)], Some(1)),
        "subscribe again",
    );
    let again = frames_pushed(&mut watcher, 2);

    assert_eq!(first[..2], [(1, "one\n".into()), (2, "two\n".into())]);
    assert_eq!(again, first[1..]);
    let (_, events) = watcher.call_with_events(Method::AskList);
    assert_eq!(events, Vec::new());
}

#[test]
fn qa_a_since_past_the_last_frame_replays_nothing() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo one"), "past")),
        "patch.start",
    );
    finished_recording(&fixture, &mut client, &patch);
    let terminal = terminal_of(&mut client, &patch);

    let subscribed = watcher.subscribe_since(vec![Topic::Terminal(terminal)], Some(99));

    assert_eq!(subscribed, Ok(()));
    let (_, events) = watcher.call_with_events(Method::AskList);
    assert_eq!(events, Vec::new());
}

#[test]
fn qa_a_refused_subscribe_doesnt_follow_its_known_terminal() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo one"), "known")),
        "patch.start",
    );
    finished_recording(&fixture, &mut client, &patch);
    let terminal = terminal_of(&mut client, &patch);
    let unknown = PatchId::from_uuid(Uuid::new_v4());

    let subscribed = watcher.subscribe_since(
        vec![Topic::Terminal(terminal), Topic::Patch(unknown)],
        Some(0),
    );

    let error = subscribed.expect_err("unknown patch");
    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    let (_, events) = watcher.call_with_events(Method::AskList);
    assert_eq!(events, Vec::new());
}

#[test]
fn qa_a_terminal_and_a_patch_topic_on_one_connection_both_are_served() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo one"), "both")),
        "patch.start",
    );
    finished_recording(&fixture, &mut client, &patch);
    let terminal = terminal_of(&mut client, &patch);

    or_panic(
        watcher.subscribe_since(
            vec![Topic::Terminal(terminal), Topic::Patch(patch_id(&patch))],
            Some(0),
        ),
        "subscribe",
    );

    let mut frames = Vec::new();
    let mut views = 0;
    while frames.len() < 2 || views < 1 {
        match watcher.event().body {
            EventBody::Terminal(frame) => frames.push(frame.seq),
            EventBody::Patch(_) => views += 1,
            other => panic!("unexpected: {other:?}"),
        }
    }
    assert_eq!(frames, [1, 2]);
}

#[test]
fn qa_a_paused_run_ends_its_recording_and_the_resumed_one_has_a_new_one() {
    let fixture = Fixture::new();
    let pid = fixture.root.join("pid");
    fixture.fake(&format!(
        "{}\n{}\nif [ $n = 1 ]; then echo $$ > {}; exec sleep 30; fi\n{WRITE_HANDOFF}",
        Fixture::init_line(),
        assistant_line("working"),
        pid.display()
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "work")),
        "patch.start",
    );
    let first = terminal_of(&mut client, &patch);
    eventually("the agent sleeps", || pid.exists().then_some(()));

    or_panic(client.pause(&patch), "patch.pause");

    let paused = recording(&fixture, first);
    assert_eq!(paused[0].1, "working\n", "{paused:?}");
    let (last, text) = paused.last().expect("a frame");
    let Some(pb_proto::FrameKind::Done(summary)) = &last.kind else {
        panic!("not a done frame: {paused:?}");
    };
    assert_eq!(summary.ended, Some(pb_proto::RunEnded::Paused));
    assert!(text.starts_with("── paused · "), "{text}");

    or_panic(client.resume(&patch), "patch.resume");
    client.ask_of(&patch);

    let view = or_panic(client.get(&patch), "patch.get");
    let terminals: Vec<TerminalId> = view
        .steps
        .iter()
        .flat_map(|step| step.runs.iter().filter_map(|run| run.terminal))
        .collect();
    let latest = *terminals.last().expect("a terminal");
    assert_ne!(latest, first, "{view:?}");
    assert_eq!(recording(&fixture, first), paused);
    let resumed = recording(&fixture, latest);
    assert_eq!(resumed.first().map(|(frame, _)| frame.seq), Some(1));
    assert!(is_done(&resumed.last().expect("a frame").0), "{resumed:?}");
}

#[test]
fn qa_a_recording_is_served_after_a_restart() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo one"), "kept")),
        "patch.start",
    );
    finished_recording(&fixture, &mut client, &patch);
    let terminal = terminal_of(&mut client, &patch);
    drop(client);
    drop(daemon);

    let _daemon = fixture.serve();
    let mut watcher = fixture.connect();
    or_panic(
        watcher.subscribe_since(vec![Topic::Terminal(terminal)], Some(0)),
        "subscribe",
    );

    let frames = frames_pushed(&mut watcher, 2);
    assert_eq!(frames[0], (1, "one\n".to_string()));
    let (_, events) = watcher.call_with_events(Method::AskList);
    assert_eq!(events, Vec::new());
}

#[test]
fn qa_a_subscriber_told_to_resubscribe_gets_a_fresh_replay() {
    let fixture = Fixture::new();
    let go = fixture.root.join("go");
    let flood = r#"line=$(printf '%3000s' '' | tr ' ' x)
i=0
while [ $i -lt 1000 ]; do
printf '{"type":"assistant","message":{"content":[{"type":"text","text":"%s"}]}}\n' "$line"
i=$((i+1))
done"#;
    fixture.fake(&format!(
        "{}\n{}\n{flood}\n{WRITE_HANDOFF}",
        Fixture::init_line(),
        until_exists(&go),
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "flood")),
        "patch.start",
    );
    let terminal = terminal_of(&mut client, &patch);
    or_panic(
        watcher.subscribe(vec![Topic::Terminal(terminal)]),
        "subscribe",
    );
    or_panic(fs::write(&go, ""), "go");
    client.ask_of(&patch);
    let mut last = 0;
    loop {
        match watcher.line() {
            Line::Notification(pb_proto::Notification::Event(event)) => {
                if let EventBody::Terminal(frame) = event.body {
                    last = frame.seq;
                }
            }
            Line::Error(error) => {
                assert_eq!(error.error.code, code::RESUBSCRIBE);
                break;
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    or_panic(
        watcher.subscribe_since(vec![Topic::Terminal(terminal)], Some(last)),
        "subscribe again",
    );

    let total = recording(&fixture, terminal).len();
    let rest = frames_pushed(&mut watcher, total - usize::try_from(last).unwrap_or(0));
    let seqs: Vec<u64> = rest.iter().map(|(seq, _)| *seq).collect();
    let wanted: Vec<u64> = (last + 1..=total as u64).collect();
    assert_eq!(seqs, wanted);
}

// #276: close and reopen over RPC.

/// The workdir path `PatchOpened` planned.
fn workdir_of(fixture: &Fixture, patch: &str) -> String {
    fixture.log(patch)[0]["workdir"]["path"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[test]
fn patch_close_with_a_next_ask_answers_it() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);

    let closed = client.close(&patch, Resolution::Done, Cleanup::Keep, false);

    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    assert!(client.asks().is_empty());
    assert_eq!(client.listed(&patch).status, PatchStatus::Closed);
    let answered = answered_events(&fixture, &patch);
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert_eq!(answered[0]["action"]["kind"], "close", "{answered:?}");
}

#[test]
fn patch_close_delete_on_unfinished_work_needs_confirm() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo hi > dirty.txt"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    let workdir = workdir_of(&fixture, &patch);

    let error = client
        .close(&patch, Resolution::Dropped, Cleanup::Delete, false)
        .expect_err("unfinished");

    assert_eq!(error.code, code::UNFINISHED_WORK, "{error:?}");
    match error.data {
        Some(ErrorData::UnfinishedWork { changed, .. }) => assert_eq!(changed, ["dirty.txt"]),
        other => panic!("{other:?}"),
    }
    assert_ne!(client.listed(&patch).status, PatchStatus::Closed);
    let resent = client.close(&patch, Resolution::Dropped, Cleanup::Delete, true);
    assert_eq!(or_panic(resent, "patch.close").status, PatchStatus::Closed);
    eventually("the workdir is removed", || {
        (!Path::new(&workdir).exists()).then_some(())
    });
}

#[test]
fn reopening_a_deleted_patch_is_refused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let deleted = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "deleted")),
        "patch.start",
    );
    client.ask_of(&deleted);
    or_panic(
        client.close(&deleted, Resolution::Done, Cleanup::Delete, false),
        "patch.close",
    );
    let kept = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "kept")),
        "patch.start",
    );
    client.ask_of(&kept);
    or_panic(
        client.close(&kept, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );

    let refused = client.reopen(&deleted).expect_err("closed with delete");
    let reopened = client.reopen(&kept);

    assert_eq!(refused.code, code::INVALID_PARAMS, "{refused:?}");
    assert!(
        refused.message.contains("delete") || refused.message.contains("removed"),
        "{refused:?}"
    );
    assert_eq!(client.listed(&deleted).status, PatchStatus::Closed);
    assert_ne!(
        or_panic(reopened, "patch.reopen").status,
        PatchStatus::Closed
    );
    let ask = client.ask_of(&kept);
    assert_eq!(ask.why.as_deref(), Some("reopened"));
}

/// A patch closed and kept, whose log then stops loading (its second line is
/// garbage) while it still ends in `PatchClosed`.
fn closed_patch_with_an_unreadable_log(fixture: &Fixture) -> String {
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "old")),
        "patch.start",
    );
    client.ask_of(&patch);
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );
    drop(daemon);
    let text = or_panic(fs::read_to_string(fixture.log_path(&patch)), "log.jsonl");
    let mut lines: Vec<&str> = text.lines().collect();
    lines[1] = "not json";
    or_panic(
        fs::write(fixture.log_path(&patch), lines.join("\n") + "\n"),
        "garbled log",
    );
    patch
}

#[test]
fn an_unreadable_closed_log_is_not_stuck() {
    let fixture = Fixture::new();
    let old = closed_patch_with_an_unreadable_log(&fixture);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patches = client.list();

    assert!(
        patches.iter().all(|summary| summary.id.to_string() != old),
        "{patches:?}"
    );
    let errors = fs::read_to_string(fixture.root.join("serve.err")).unwrap_or_default();
    assert!(errors.contains(&old), "{errors}");
}

#[test]
fn reopening_an_unreadable_closed_patch_is_refused() {
    let fixture = Fixture::new();
    let old = closed_patch_with_an_unreadable_log(&fixture);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let refused = client.reopen(&old).expect_err("unreadable");

    assert_eq!(refused.code, code::INVALID_PARAMS, "{refused:?}");
    assert!(
        refused.message.contains("its log no longer loads"),
        "{refused:?}"
    );
    assert!(refused.message.contains("line 2"), "{refused:?}");
}

#[test]
fn reopening_an_open_patch_is_refused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "open")),
        "patch.start",
    );
    client.ask_of(&patch);

    let refused = client.reopen(&patch).expect_err("not closed");

    assert_eq!(refused.code, code::INVALID_PARAMS, "{refused:?}");
}

#[test]
fn patch_close_without_an_ask_stops_a_live_run() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("sleep 30"), "long")),
        "patch.start",
    );
    let terminal = terminal_of(&mut client, &patch);

    let closed = client.close(&patch, Resolution::Dropped, Cleanup::Keep, false);

    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    let frames = eventually("the recording is done", || {
        let frames = recording(&fixture, terminal);
        matches!(
            frames.last().map(|(frame, _)| &frame.kind),
            Some(Some(pb_proto::FrameKind::Done(_)))
        )
        .then_some(frames)
    });
    match &frames.last().expect("a frame").0.kind {
        Some(pb_proto::FrameKind::Done(summary)) => {
            assert_eq!(summary.ended, Some(pb_proto::RunEnded::Closed));
        }
        other => panic!("not a done frame: {other:?}"),
    }
    let view = or_panic(client.get(&patch), "patch.get");
    assert_eq!(view.steps[0].runs[0].state, RunState::Done);
    assert_eq!(view.steps[0].runs[0].outcome, None);
}

/// The daemon records no exit of a run a close stopped, so no late
/// `TerminalExited` is delivered here: this checks none is logged after the
/// close and the patch isn't stuck. Core's `decide_closed` covers a late one.
#[test]
fn a_terminal_exit_after_the_close_changes_nothing() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("sleep 30"), "long")),
        "patch.start",
    );
    terminal_of(&mut client, &patch);
    or_panic(
        client.close(&patch, Resolution::Dropped, Cleanup::Keep, false),
        "patch.close",
    );

    let types = fixture.log_types(&patch);
    let closed = types.iter().position(|t| t == "PatchClosed");

    assert!(closed.is_some(), "{types:?}");
    assert!(
        !types[closed.unwrap_or_default()..]
            .iter()
            .any(|t| t == "TerminalExited"),
        "{types:?}"
    );
    let listed = client.listed(&patch);
    assert_eq!(listed.status, PatchStatus::Closed);
    assert!(listed.stuck.is_none(), "{listed:?}");
}

#[test]
fn patch_close_on_a_paused_patch_closes_it() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    or_panic(client.pause(&patch), "patch.pause");

    let closed = client.close(&patch, Resolution::Done, Cleanup::Keep, false);

    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    assert!(client.asks().is_empty());
}

#[test]
fn a_close_that_races_an_answer_still_closes() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;

    thread::scope(|scope| {
        scope.spawn(|| {
            let _ = fixture.connect().answer(ask, AnswerAction::Continue);
        });
        let _ = client.close(&patch, Resolution::Done, Cleanup::Keep, false);
    });

    eventually("the patch is closed", || {
        (client.listed(&patch).status == PatchStatus::Closed).then_some(())
    });
    assert!(client.asks().is_empty());
}

// qa (#276): close and reopen.

/// The answer to `call` on a fresh connection, or None when it takes longer
/// than `limit`.
fn within<T: Send + 'static>(
    fixture: &Fixture,
    limit: Duration,
    call: impl FnOnce(&mut Client) -> T + Send + 'static,
) -> Option<T> {
    let mut client = fixture.connect();
    let (send, receive) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = send.send(call(&mut client));
    });
    receive.recv_timeout(limit).ok()
}

#[test]
fn qa_reopening_an_open_patch_with_a_live_run_answers_at_once() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("sleep 30"), "long")),
        "patch.start",
    );
    terminal_of(&mut client, &patch);

    let id = patch.clone();
    let reopened = within(&fixture, Duration::from_secs(5), move |client| {
        client.reopen(&id)
    });

    let refused = reopened
        .expect("patch.reopen answered while the run goes on")
        .expect_err("not closed");
    assert_eq!(refused.code, code::INVALID_PARAMS, "{refused:?}");
    let view = or_panic(client.get(&patch), "patch.get");
    assert_eq!(view.steps[0].runs[0].state, RunState::Live);
}

#[test]
fn qa_a_refused_close_leaves_the_live_run_going() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo hi > dirty.txt; sleep 30"), "dirty")),
        "patch.start",
    );
    let terminal = terminal_of(&mut client, &patch);
    let workdir = workdir_of(&fixture, &patch);
    eventually("the run dirtied its workdir", || {
        Path::new(&workdir).join("dirty.txt").exists().then_some(())
    });

    let error = client
        .close(&patch, Resolution::Dropped, Cleanup::Delete, false)
        .expect_err("unfinished");

    assert_eq!(error.code, code::UNFINISHED_WORK, "{error:?}");
    thread::sleep(Duration::from_millis(500));
    let view = or_panic(client.get(&patch), "patch.get");
    assert_eq!(view.steps[0].runs.len(), 1, "{view:?}");
    assert_eq!(view.steps[0].runs[0].state, RunState::Live, "{view:?}");
    assert!(
        !recording(&fixture, terminal)
            .iter()
            .any(|(frame, _)| matches!(frame.kind, Some(pb_proto::FrameKind::Done(_)))),
        "the refused close stopped the run"
    );
    assert!(client.asks().is_empty(), "the run is still going");
}

#[test]
fn qa_closing_a_stuck_patch_closes_it() {
    let fixture = Fixture::new();
    let patch = fixture.patch_cut_off("stuck");
    fixture.lock_log(&patch);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    eventually("the patch is stuck", || {
        client.listed(&patch).stuck.map(drop)
    });
    fixture.unlock_log(&patch);

    let closed = or_panic(
        client.close(&patch, Resolution::Dropped, Cleanup::Keep, false),
        "patch.close",
    );

    assert_eq!(closed.status, PatchStatus::Closed);
    assert!(closed.stuck.is_none(), "{closed:?}");
    let listed = client.listed(&patch);
    assert_eq!(listed.status, PatchStatus::Closed);
    assert!(listed.stuck.is_none(), "{listed:?}");
    assert!(client.asks().is_empty());
}

#[test]
fn a_refused_close_of_a_stuck_patch_leaves_it_stuck() {
    let fixture = Fixture::new();
    let patch = fixture.patch_cut_off("stuck");
    fixture.lock_log(&patch);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    eventually("the patch is stuck", || {
        client.listed(&patch).stuck.map(drop)
    });
    fixture.unlock_log(&patch);
    let workdir = workdir_of(&fixture, &patch);
    or_panic(
        fs::write(Path::new(&workdir).join("dirty.txt"), "hi"),
        "dirty file",
    );
    let before = fixture.log_types(&patch);

    let error = client
        .close(&patch, Resolution::Dropped, Cleanup::Delete, false)
        .expect_err("unfinished");

    assert_eq!(error.code, code::UNFINISHED_WORK, "{error:?}");
    thread::sleep(Duration::from_millis(500));
    assert!(client.listed(&patch).stuck.is_some(), "carried again");
    assert_eq!(fixture.log_types(&patch), before);
}

#[test]
fn a_close_of_a_patch_still_stuck_says_why_and_leaves_it_stuck() {
    let fixture = Fixture::new();
    let patch = fixture.patch_cut_off("stuck");
    fixture.lock_log(&patch);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    eventually("the patch is stuck", || {
        client.listed(&patch).stuck.map(drop)
    });

    let error = client
        .close(&patch, Resolution::Dropped, Cleanup::Keep, false)
        .expect_err("the log is still read-only");

    assert_eq!(error.code, code::INTERNAL_ERROR, "{error:?}");
    eventually("the patch is stuck again", || {
        client.listed(&patch).stuck.map(drop)
    });
    assert_ne!(client.listed(&patch).status, PatchStatus::Closed);
}

#[test]
fn a_continue_after_the_close_is_refused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );
    let before = fixture.log_types(&patch);

    let error = client
        .answer(ask, AnswerAction::Continue)
        .expect_err("the ask closed with the patch");

    assert_eq!(error.code, code::ASK_CLOSED, "{error:?}");
    assert_eq!(fixture.log_types(&patch), before);
    assert_eq!(client.listed(&patch).status, PatchStatus::Closed);
}

#[test]
fn two_deletes_at_once_close_the_patch_once() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    let workdir = workdir_of(&fixture, &patch);

    let closes = thread::scope(|scope| {
        let closes = [(), ()].map(|()| {
            scope.spawn(|| {
                fixture
                    .connect()
                    .close(&patch, Resolution::Dropped, Cleanup::Delete, true)
            })
        });
        closes.map(|close| or_panic(close.join().map_err(|_| "panicked"), "close"))
    });

    let refused: Vec<_> = closes
        .iter()
        .filter_map(|close| close.as_ref().err())
        .collect();
    assert_eq!(refused.len(), 1, "{closes:?}");
    assert_eq!(refused[0].code, code::INVALID_PARAMS, "{closes:?}");
    let types = fixture.log_types(&patch);
    assert_eq!(
        types.iter().filter(|kind| *kind == "PatchClosed").count(),
        1
    );
    eventually("the workdir is removed", || {
        (!Path::new(&workdir).exists()).then_some(())
    });
}

#[test]
fn qa_closing_a_closed_patch_is_refused_and_records_nothing() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );
    let before = fixture.log_types(&patch);

    let again = client
        .close(&patch, Resolution::Dropped, Cleanup::Keep, false)
        .expect_err("closed");

    assert_eq!(again.code, code::INVALID_PARAMS, "{again:?}");
    assert_eq!(fixture.log_types(&patch), before);
    assert!(Path::new(&workdir_of(&fixture, &patch)).exists());
}

#[test]
fn qa_close_and_reopen_of_an_unknown_patch_are_invalid_params() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let unknown = Uuid::new_v4().to_string();

    let closed = client
        .close(&unknown, Resolution::Done, Cleanup::Keep, false)
        .expect_err("unknown");
    let reopened = client.reopen(&unknown).expect_err("unknown");

    assert_eq!(closed.code, code::INVALID_PARAMS, "{closed:?}");
    assert_eq!(reopened.code, code::INVALID_PARAMS, "{reopened:?}");
    assert_eq!(fixture.patch_dirs(), 0);
}

#[test]
fn qa_close_delete_of_a_live_run_stops_it_and_removes_the_workdir() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("sleep 30"), "long")),
        "patch.start",
    );
    let terminal = terminal_of(&mut client, &patch);
    let workdir = workdir_of(&fixture, &patch);

    let closed = client.close(&patch, Resolution::Dropped, Cleanup::Delete, false);

    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    eventually("the workdir is removed", || {
        (!Path::new(&workdir).exists()).then_some(())
    });
    eventually("the log says it", || {
        fixture
            .log_types(&patch)
            .contains(&"WorkdirRemoved".to_string())
            .then_some(())
    });
    let frames = recording(&fixture, terminal);
    match &frames.last().expect("a frame").0.kind {
        Some(pb_proto::FrameKind::Done(summary)) => {
            assert_eq!(summary.ended, Some(pb_proto::RunEnded::Closed));
        }
        other => panic!("not a done frame: {other:?}"),
    }
    assert!(client.asks().is_empty());
    assert!(client.listed(&patch).stuck.is_none());
}

#[test]
fn qa_close_reopen_close_again() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "again")),
        "patch.start",
    );
    client.ask_of(&patch);
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );
    or_panic(client.reopen(&patch), "patch.reopen");
    let reopened = client.ask_of(&patch);
    assert_eq!(reopened.why.as_deref(), Some("reopened"));

    let closed = client.close(&patch, Resolution::Dropped, Cleanup::Keep, false);

    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    assert!(client.asks().is_empty());
    let types = fixture.log_types(&patch);
    let closes = types.iter().filter(|t| *t == "PatchClosed").count();
    assert_eq!(closes, 2, "{types:?}");
    assert_eq!(types.iter().filter(|t| *t == "PatchReopened").count(), 1);
}

#[test]
fn qa_a_closed_patch_stays_closed_across_a_restart_and_reopens() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "kept")),
        "patch.start",
    );
    client.ask_of(&patch);
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );
    drop(client);
    drop(daemon);

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let listed = client.listed(&patch);
    assert_eq!(listed.status, PatchStatus::Closed);
    assert!(listed.stuck.is_none(), "{listed:?}");
    assert!(client.asks().is_empty());
    or_panic(client.reopen(&patch), "patch.reopen");
    assert_eq!(client.ask_of(&patch).why.as_deref(), Some("reopened"));
}

#[test]
fn qa_a_close_sent_with_a_pause_of_a_live_run_closes_it() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("sleep 30"), "long")),
        "patch.start",
    );
    terminal_of(&mut client, &patch);

    let (paused, closed) = thread::scope(|scope| {
        let paused = scope.spawn(|| fixture.connect().pause(&patch));
        let closed = scope.spawn(|| {
            fixture
                .connect()
                .close(&patch, Resolution::Dropped, Cleanup::Keep, false)
        });
        (paused.join(), closed.join())
    });

    assert!(paused.is_ok() && closed.is_ok(), "a call panicked");
    let closed = closed.unwrap_or_else(|_| unreachable!());
    // Whichever came second: a close after a pause still closes.
    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    assert_eq!(client.listed(&patch).status, PatchStatus::Closed);
    assert!(client.asks().is_empty());
}

#[test]
fn qa_close_without_an_ask_on_a_waiting_exited_ask_closes_it() {
    // A failing shell run opens no `next` ask but an `exited` one.
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("exit 3"), "fails")),
        "patch.start",
    );
    client.ask_of(&patch);

    let closed = client.close(&patch, Resolution::Dropped, Cleanup::Keep, false);

    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    assert!(client.asks().is_empty());
    assert_eq!(client.listed(&patch).status, PatchStatus::Closed);
}

#[test]
fn qa_reopening_right_after_closing_a_live_run_reopens_it() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("sleep 30"), "long")),
        "patch.start",
    );
    terminal_of(&mut client, &patch);
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );

    let reopened = client.reopen(&patch);

    assert_ne!(
        or_panic(reopened, "patch.reopen").status,
        PatchStatus::Closed
    );
    assert_eq!(client.ask_of(&patch).why.as_deref(), Some("reopened"));
}

#[test]
fn qa_a_confirmed_delete_after_a_refusal_stops_the_live_run_and_removes_the_workdir() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo hi > dirty.txt; sleep 30"), "dirty")),
        "patch.start",
    );
    let terminal = terminal_of(&mut client, &patch);
    let workdir = workdir_of(&fixture, &patch);
    eventually("the run dirtied its workdir", || {
        Path::new(&workdir).join("dirty.txt").exists().then_some(())
    });
    let refused = client.close(&patch, Resolution::Dropped, Cleanup::Delete, false);
    assert_eq!(refused.expect_err("unfinished").code, code::UNFINISHED_WORK);

    let closed = client.close(&patch, Resolution::Dropped, Cleanup::Delete, true);

    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    eventually("the workdir is removed", || {
        (!Path::new(&workdir).exists()).then_some(())
    });
    let frames = recording(&fixture, terminal);
    match &frames.last().expect("a frame").0.kind {
        Some(pb_proto::FrameKind::Done(summary)) => {
            assert_eq!(summary.ended, Some(pb_proto::RunEnded::Closed));
        }
        other => panic!("not a done frame: {other:?}"),
    }
    assert!(client.asks().is_empty());
    let types = fixture.log_types(&patch);
    assert_eq!(
        types.iter().filter(|t| *t == "PatchClosed").count(),
        1,
        "{types:?}"
    );
}

#[test]
fn qa_a_delete_of_a_dirty_paused_patch_needs_confirm_and_leaves_it_paused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo hi > dirty.txt; sleep 30"), "dirty")),
        "patch.start",
    );
    terminal_of(&mut client, &patch);
    let workdir = workdir_of(&fixture, &patch);
    eventually("the run dirtied its workdir", || {
        Path::new(&workdir).join("dirty.txt").exists().then_some(())
    });
    let paused = or_panic(client.pause(&patch), "patch.pause").status;

    let refused = client.close(&patch, Resolution::Dropped, Cleanup::Delete, false);

    assert_eq!(refused.expect_err("unfinished").code, code::UNFINISHED_WORK);
    assert_eq!(client.listed(&patch).status, paused);
    assert!(Path::new(&workdir).join("dirty.txt").exists());
    let closed = client.close(&patch, Resolution::Dropped, Cleanup::Delete, true);
    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    eventually("the workdir is removed", || {
        (!Path::new(&workdir).exists()).then_some(())
    });
}

/// A patch whose log never recorded its workdir has none to lose, as its
/// actor says, whatever a folder at the planned path holds.
#[test]
fn a_delete_of_a_patch_whose_workdir_was_never_recorded_needs_no_confirm() {
    let fixture = Fixture::new();
    let patch = fixture.patch_cut_off("unrecorded");
    // Cut before `WorkdirReady`: the folder `start` made is no workdir of the log's.
    let types = fixture.log_types(&patch);
    let made = types.iter().position(|kind| kind == "WorkdirReady");
    let text = or_panic(fs::read_to_string(fixture.log_path(&patch)), "log");
    let opened: String = text
        .lines()
        .take(or_panic(made.ok_or("no WorkdirReady"), "WorkdirReady"))
        .map(|l| format!("{l}\n"))
        .collect();
    or_panic(fs::write(fixture.log_path(&patch), opened), "cut log");
    fixture.lock_log(&patch);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    eventually("the patch is stuck", || {
        client.listed(&patch).stuck.map(drop)
    });
    fixture.unlock_log(&patch);
    let workdir = workdir_of(&fixture, &patch);
    or_panic(
        fs::write(Path::new(&workdir).join("dirty.txt"), "hi"),
        "dirty file",
    );

    let closed = client.close(&patch, Resolution::Dropped, Cleanup::Delete, false);

    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    assert!(Path::new(&workdir).join("dirty.txt").exists());
}

#[test]
fn qa_a_delete_of_a_dirty_paused_patch_after_a_restart_needs_confirm() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo hi > dirty.txt"), "dirty")),
        "patch.start",
    );
    client.ask_of(&patch);
    let workdir = workdir_of(&fixture, &patch);
    or_panic(client.pause(&patch), "patch.pause");
    drop(daemon);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let refused = client.close(&patch, Resolution::Dropped, Cleanup::Delete, false);

    assert_eq!(refused.expect_err("unfinished").code, code::UNFINISHED_WORK);
    assert_eq!(client.listed(&patch).status, PatchStatus::Paused);
    assert!(Path::new(&workdir).join("dirty.txt").exists());
}

#[test]
fn qa_a_delete_of_a_dirty_waiting_patch_after_a_restart_needs_confirm() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo hi > dirty.txt"), "dirty")),
        "patch.start",
    );
    client.ask_of(&patch);
    let workdir = workdir_of(&fixture, &patch);
    drop(daemon);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let refused = client.close(&patch, Resolution::Dropped, Cleanup::Delete, false);

    assert_eq!(refused.expect_err("unfinished").code, code::UNFINISHED_WORK);
    assert_ne!(client.listed(&patch).status, PatchStatus::Closed);
    assert!(Path::new(&workdir).join("dirty.txt").exists());
    let closed = client.close(&patch, Resolution::Dropped, Cleanup::Delete, true);
    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    eventually("the workdir is removed", || {
        (!Path::new(&workdir).exists()).then_some(())
    });
}

#[test]
fn qa_a_delete_of_a_dirty_reopened_patch_needs_confirm() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo hi > dirty.txt"), "dirty")),
        "patch.start",
    );
    client.ask_of(&patch);
    let workdir = workdir_of(&fixture, &patch);
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );
    or_panic(client.reopen(&patch), "patch.reopen");

    let refused = client.close(&patch, Resolution::Dropped, Cleanup::Delete, false);

    assert_eq!(refused.expect_err("unfinished").code, code::UNFINISHED_WORK);
    assert_ne!(client.listed(&patch).status, PatchStatus::Closed);
    assert!(Path::new(&workdir).join("dirty.txt").exists());
}

/// The one handoff file in `dir`.
fn only_file(dir: &Path) -> PathBuf {
    let mut files: Vec<PathBuf> = or_panic(fs::read_dir(dir), "handoffs dir")
        .map(|entry| or_panic(entry, "a dir entry").path())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    files.remove(0)
}

/// Starts a one-step shell patch and waits for its closing ask; returns the
/// patch and its workdir.
fn done_shell_patch(fixture: &Fixture, client: &mut Client) -> (String, PathBuf) {
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    let workdir = fixture.log(&patch)[0]["workdir"]["path"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    (patch, PathBuf::from(workdir))
}

#[test]
fn patch_handoff_returns_the_runs_handoff_text() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, workdir) = done_shell_patch(&fixture, &mut client);
    let file = only_file(&workdir.join(".patchbay/handoffs"));

    let handoff = or_panic(client.handoff(&patch, "p1/work#1"), "patch.handoff");

    assert_eq!(handoff.text, or_panic(fs::read_to_string(file), "handoff"));
    assert!(!handoff.text.is_empty());
}

#[test]
fn patch_handoff_reads_the_copy_after_the_workdir_is_deleted() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, workdir) = done_shell_patch(&fixture, &mut client);
    let before = or_panic(client.handoff(&patch, "p1/work#1"), "patch.handoff");
    let ask = client.ask_of(&patch).id;
    let close = AnswerAction::Close {
        resolution: Resolution::Done,
        cleanup: Cleanup::Delete,
    };
    or_panic(client.answer(ask, close), "ask.answer");
    eventually("the workdir is removed", || {
        (!workdir.exists()).then_some(())
    });
    let kept = fixture.home.join("patches").join(&patch).join("handoffs");

    let handoff = or_panic(client.handoff(&patch, "p1/work#1"), "patch.handoff");

    assert_eq!(handoff, before);
    assert_eq!(
        handoff.text,
        or_panic(fs::read_to_string(only_file(&kept)), "kept copy")
    );
}

#[test]
fn patch_handoff_serves_a_run_under_review() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let workflow = format!("{}review = {{ by = \"human\" }}\n", shell_flow("true"));
    let patch = or_panic(
        client.start(fixture.start_params(&workflow, "reviewed")),
        "patch.start",
    );
    let ask = client.ask_of(&patch);
    assert_eq!(ask.kind, pb_core::AskKind::Review, "{ask:?}");
    let workdir = workdir_of(&fixture, &patch);
    let file = only_file(&Path::new(&workdir).join(".patchbay/handoffs"));

    let handoff = or_panic(client.handoff(&patch, "p1/work#1"), "patch.handoff");

    assert_eq!(handoff.text, or_panic(fs::read_to_string(file), "handoff"));
}

#[test]
fn patch_handoff_refuses_a_run_without_one() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let release = fixture.root.join("release");
    let command = until_exists(&release);
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow(&command), "wait")),
        "patch.start",
    );
    eventually("the run is live", || {
        let view = or_panic(client.get(&patch), "patch.get");
        (view.steps[0].runs.first()?.state == RunState::Live).then_some(())
    });

    let error = client
        .handoff(&patch, "p1/work#1")
        .expect_err("a live run has none");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(error.message.contains("no handoff"), "{error:?}");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn patch_handoff_refuses_a_done_run_with_no_report() {
    let fixture = Fixture::new();
    fixture.fake(&Fixture::init_line());
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "no report")),
        "patch.start",
    );
    client.ask_of(&patch);

    let error = client
        .handoff(&patch, "p1/work#1")
        .expect_err("no valid handoff");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(error.message.contains("no handoff"), "{error:?}");
}

#[test]
fn patch_handoff_refuses_an_unknown_patch_or_run() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, _) = done_shell_patch(&fixture, &mut client);

    let no_patch = client
        .handoff(&Uuid::new_v4().to_string(), "p1/work#1")
        .expect_err("no such patch");
    let no_run = client
        .handoff(&patch, "p1/other#1")
        .expect_err("no such run");

    assert_eq!(no_patch.code, code::INVALID_PARAMS, "{no_patch:?}");
    assert!(no_patch.message.contains("patch"), "{no_patch:?}");
    assert_eq!(no_run.code, code::INVALID_PARAMS, "{no_run:?}");
    assert!(no_run.message.contains("p1/other#1"), "{no_run:?}");
}

#[test]
fn patch_handoff_says_when_the_file_is_gone() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, workdir) = done_shell_patch(&fixture, &mut client);
    or_panic(
        fs::remove_file(only_file(&workdir.join(".patchbay/handoffs"))),
        "remove the handoff",
    );

    let error = client
        .handoff(&patch, "p1/work#1")
        .expect_err("the file is gone");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(error.message.contains("gone"), "{error:?}");
}

#[test]
fn patch_handoff_reads_after_a_daemon_restart() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, _) = done_shell_patch(&fixture, &mut client);
    let before = or_panic(client.handoff(&patch, "p1/work#1"), "patch.handoff");
    drop(client);
    drop(daemon);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let after = or_panic(client.handoff(&patch, "p1/work#1"), "patch.handoff");

    assert_eq!(after, before);
}

// qa (#284): patch.handoff.

#[test]
fn patch_handoff_refuses_a_handoff_swapped_for_a_symlink() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, workdir) = done_shell_patch(&fixture, &mut client);
    let secret = fixture.root.join("secret.txt");
    or_panic(
        fs::write(&secret, "outside the workdir"),
        "write the secret",
    );
    let handoff = only_file(&workdir.join(".patchbay/handoffs"));
    or_panic(fs::remove_file(&handoff), "remove the handoff");
    or_panic(std::os::unix::fs::symlink(&secret, &handoff), "link");

    let error = client
        .handoff(&patch, "p1/work#1")
        .expect_err("a symlink isn't served");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(!error.message.contains("outside"), "{error:?}");
}

#[test]
fn patch_handoff_refuses_a_handoff_swapped_for_a_folder() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, workdir) = done_shell_patch(&fixture, &mut client);
    let handoff = only_file(&workdir.join(".patchbay/handoffs"));
    or_panic(fs::remove_file(&handoff), "remove the handoff");
    or_panic(fs::create_dir(&handoff), "make a folder in its place");

    let error = client
        .handoff(&patch, "p1/work#1")
        .expect_err("a folder isn't served");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
}

#[test]
fn patch_handoff_refuses_a_handoffs_folder_swapped_for_a_symlink() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, workdir) = done_shell_patch(&fixture, &mut client);
    let handoffs = workdir.join(".patchbay/handoffs");
    let name = or_panic(
        only_file(&handoffs)
            .file_name()
            .map(PathBuf::from)
            .ok_or("no name"),
        "the handoff's name",
    );
    let outside = fixture.root.join("outside");
    or_panic(fs::create_dir_all(&outside), "make the outside folder");
    or_panic(
        fs::write(outside.join(&name), "outside the workdir"),
        "write the outside file",
    );
    or_panic(fs::remove_dir_all(&handoffs), "remove the handoffs");
    or_panic(std::os::unix::fs::symlink(&outside, &handoffs), "link");

    let error = client
        .handoff(&patch, "p1/work#1")
        .expect_err("a symlinked folder isn't served");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
}

#[test]
fn patch_handoff_refuses_a_workdir_swapped_for_a_symlink() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, workdir) = done_shell_patch(&fixture, &mut client);
    let outside = fixture.root.join("outside");
    or_panic(fs::rename(&workdir, &outside), "move the workdir out");
    let handoff = only_file(&outside.join(".patchbay/handoffs"));
    or_panic(fs::write(&handoff, "outside the workdir"), "rewrite");
    or_panic(std::os::unix::fs::symlink(&outside, &workdir), "link");

    let error = client
        .handoff(&patch, "p1/work#1")
        .expect_err("a symlinked workdir isn't served");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
}

/// The handoff file named `name` in `workdir`.
fn handoff_file(workdir: &Path, name: &str) -> String {
    or_panic(
        fs::read_to_string(workdir.join(".patchbay/handoffs").join(name)),
        name,
    )
}

#[test]
fn qa_patch_handoff_serves_each_run_of_a_step_its_own() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, workdir) = done_shell_patch(&fixture, &mut client);
    let ask = client.ask_of(&patch).id;
    let step = or_panic(pb_core::StepId::new("work"), "step id");
    or_panic(
        client.answer(ask, AnswerAction::GoToStep { step }),
        "ask.answer",
    );
    eventually("both runs handed off", || {
        let view = or_panic(client.get(&patch), "patch.get");
        (view.steps[0].runs.iter().filter(|run| run.handoff).count() == 2).then_some(())
    });

    let first = or_panic(client.handoff(&patch, "p1/work#1"), "first run");
    let second = or_panic(client.handoff(&patch, "p1/work#2"), "second run");

    assert_eq!(first.text, handoff_file(&workdir, "01-work-r1.md"));
    assert_eq!(second.text, handoff_file(&workdir, "02-work-r2.md"));
}

#[test]
fn qa_patch_handoff_serves_a_run_of_an_earlier_phase() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo first"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let workdir = PathBuf::from(
        fixture.log(&patch)[0]["workdir"]["path"]
            .as_str()
            .unwrap_or_default(),
    );
    let follow_up = AnswerAction::FollowUp {
        workflow: Some(WorkflowSource {
            text: shell_flow("echo second"),
            path: "/nowhere/second.toml".to_string(),
        }),
    };
    or_panic(client.answer(ask, follow_up), "ask.answer");
    eventually("the second phase's run handed off", || {
        let view = or_panic(client.get(&patch), "patch.get");
        let run = view.steps[0].runs.first()?;
        (run.key.to_string() == "p2/work#1" && run.handoff).then_some(())
    });

    let second = or_panic(client.handoff(&patch, "p2/work#1"), "this phase's run");
    let first = client.handoff(&patch, "p1/work#1");

    assert_eq!(second.text, handoff_file(&workdir, "02-work-r1.md"));
    assert_eq!(
        first.map(|handoff| handoff.text),
        Ok(handoff_file(&workdir, "01-work-r1.md")),
        "the first phase's run handed off; its file is still in the workdir"
    );
}

#[test]
fn qa_patch_handoff_serves_a_run_of_an_earlier_phase_after_a_restart() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo first"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let workdir = PathBuf::from(
        fixture.log(&patch)[0]["workdir"]["path"]
            .as_str()
            .unwrap_or_default(),
    );
    let follow_up = AnswerAction::FollowUp {
        workflow: Some(WorkflowSource {
            text: shell_flow("echo second"),
            path: "/nowhere/second.toml".to_string(),
        }),
    };
    or_panic(client.answer(ask, follow_up), "ask.answer");
    eventually("the second phase's run handed off", || {
        let view = or_panic(client.get(&patch), "patch.get");
        let run = view.steps[0].runs.first()?;
        (run.key.to_string() == "p2/work#1" && run.handoff).then_some(())
    });
    drop(client);
    drop(daemon);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let first = client.handoff(&patch, "p1/work#1");
    let unknown = client
        .handoff(&patch, "p1/work#2")
        .map(|handoff| handoff.text);

    assert_eq!(
        first.map(|handoff| handoff.text),
        Ok(handoff_file(&workdir, "01-work-r1.md")),
        "the log rebuilds the first phase's runs too"
    );
    assert_eq!(
        unknown.map_err(|error| error.code),
        Err(code::INVALID_PARAMS),
        "a run no phase spawned is still unknown"
    );
}

#[test]
fn qa_patch_handoff_reads_the_kept_copy_after_a_restart() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, workdir) = done_shell_patch(&fixture, &mut client);
    let before = or_panic(client.handoff(&patch, "p1/work#1"), "patch.handoff");
    let ask = client.ask_of(&patch).id;
    let close = AnswerAction::Close {
        resolution: Resolution::Done,
        cleanup: Cleanup::Delete,
    };
    or_panic(client.answer(ask, close), "ask.answer");
    eventually("the workdir is removed", || {
        (!workdir.exists()).then_some(())
    });
    drop(client);
    drop(daemon);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let after = or_panic(client.handoff(&patch, "p1/work#1"), "patch.handoff");

    assert_eq!(after, before);
}

#[test]
fn qa_patch_handoff_serves_the_file_as_it_is_now() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, workdir) = done_shell_patch(&fixture, &mut client);
    let file = only_file(&workdir.join(".patchbay/handoffs"));
    or_panic(
        fs::write(&file, "## Summary\nEdited.\n"),
        "edit the handoff",
    );

    let handoff = or_panic(client.handoff(&patch, "p1/work#1"), "patch.handoff");

    assert_eq!(handoff.text, "## Summary\nEdited.\n");
}

#[test]
fn qa_patch_handoff_of_a_closed_kept_patch_reads_the_workdir() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, workdir) = done_shell_patch(&fixture, &mut client);
    let ask = client.ask_of(&patch).id;
    let close = AnswerAction::Close {
        resolution: Resolution::Done,
        cleanup: Cleanup::Keep,
    };
    or_panic(client.answer(ask, close), "ask.answer");
    eventually("the patch is closed", || {
        (client.listed(&patch).status == PatchStatus::Closed).then_some(())
    });

    let handoff = or_panic(client.handoff(&patch, "p1/work#1"), "patch.handoff");

    assert_eq!(
        handoff.text,
        or_panic(
            fs::read_to_string(only_file(&workdir.join(".patchbay/handoffs"))),
            "handoff"
        )
    );
}

#[test]
fn qa_patch_handoff_with_a_bad_run_key_is_invalid_params() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, _) = done_shell_patch(&fixture, &mut client);

    for run in ["", "work#1", "p1/work", "p0/work#1", "p1/work#0"] {
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":99,"method":"patch.handoff","params":{{"patch":"{patch}","run":"{run}"}}}}"#
        );
        or_panic(writeln!(client.stream, "{line}"), "write request");
        let mut text = String::new();
        or_panic(client.reader.read_line(&mut text), "read response");
        let reply: Value = or_panic(serde_json::from_str(text.trim_end()), "reply");
        assert_eq!(
            reply["error"]["code"],
            code::INVALID_PARAMS,
            "{run:?}: {reply}"
        );
    }
    let still = or_panic(client.handoff(&patch, "p1/work#1"), "patch.handoff");
    assert!(!still.text.is_empty());
}

/// How many runs of the patch are done.
fn runs_done(fixture: &Fixture, patch: &str) -> usize {
    fixture
        .log_types(patch)
        .iter()
        .filter(|t| *t == "RunDone")
        .count()
}

/// Waits until `runs` runs are done and the patch is listed finished.
fn wait_for_runs_done(fixture: &Fixture, client: &mut Client, patch: &str, runs: usize) {
    eventually("the runs are done", || {
        (runs_done(fixture, patch) >= runs && client.listed(patch).status == PatchStatus::Finished)
            .then_some(())
    });
}

#[test]
fn start_without_a_workflow_runs_a_session() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    let started = &fixture.log(&patch)[1];
    assert_eq!(started["type"], "PhaseStarted");
    assert_eq!(started["driver"]["kind"], "session");
    assert_eq!(started["driver"]["harness"], "claude-code");
    assert_eq!(started["driver"]["model"], Value::Null);
    let view = or_panic(client.get(&patch), "patch.get");
    assert_eq!(view.steps[0].id.to_string(), "session");
    assert_eq!(view.summary.brief, "add a --json flag");
    let argv = fixture.conductor_argv(1);
    assert!(!argv.contains(&"--model".to_string()), "{argv:?}");
}

#[test]
fn continue_on_a_finished_patch_resumes_its_session() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    let summary = or_panic(
        client.continue_with(&patch, "and the docs"),
        "patch.continue",
    );

    assert_ne!(summary.status, PatchStatus::Closed);
    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    // The same conversation: typed into the Conductor, not launched again.
    assert_eq!(fixture.typed(), ["and the docs"]);
    assert_eq!(fixture.conductor_launches(), 1);
    // One phase, a second run of the one `session` step.
    let phases = fixture
        .log_types(&patch)
        .iter()
        .filter(|t| *t == "PhaseStarted")
        .count();
    assert_eq!(phases, 1);
    assert!(fixture.ask_kinds(&patch).is_empty());
}

#[test]
fn follow_up_without_a_workflow_goes_to_the_conductor() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    or_panic(
        client.follow_up(&patch, None, "now the docs"),
        "patch.follow_up",
    );

    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    let log = fixture.log(&patch);
    let phases: Vec<&Value> = log.iter().filter(|e| e["type"] == "PhaseStarted").collect();
    assert_eq!(phases.len(), 2);
    assert_eq!(phases[1]["driver"]["kind"], "session");
    assert_eq!(phases[1]["input"], "now the docs");
    // A session phase's runs are the Conductor's turns (D38).
    assert_eq!(fixture.typed(), ["now the docs"]);
    assert_eq!(fixture.conductor_launches(), 1);
    let answered = log
        .iter()
        .find(|e| e["type"] == "Answered")
        .expect("answered");
    assert_eq!(answered["action"]["driver"]["kind"], "session");
}

#[test]
fn follow_up_with_a_workflow_runs_that_workflow() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    let workflow = WorkflowSource {
        text: AGENT.to_string(),
        path: "/nowhere/second.toml".to_string(),
    };

    or_panic(
        client.follow_up(&patch, Some(workflow), "check it"),
        "patch.follow_up",
    );

    let log = fixture.log(&patch);
    let second = log.iter().filter(|e| e["type"] == "PhaseStarted").nth(1);
    assert_eq!(
        second.map(|e| e["driver"]["kind"].clone()),
        Some("workflow".into())
    );
    let answered = log
        .iter()
        .find(|e| e["type"] == "Answered")
        .expect("answered");
    assert_eq!(answered["action"]["driver"]["workflow"], "second");
}

#[test]
fn follow_up_from_a_session_starts_from_its_last_reply() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    or_panic(
        client.follow_up(&patch, None, "now the docs"),
        "patch.follow_up",
    );

    let log = fixture.log(&patch);
    let second = log
        .iter()
        .filter(|e| e["type"] == "PhaseStarted")
        .nth(1)
        .expect("phase 2");
    assert_eq!(second["origin"]["kind"], "handoff", "{second}");
    assert_eq!(second["origin"]["run"], "p1/session#1");
    let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
    assert!(handoff.text.contains("Added the flag."), "{handoff:?}");
}

#[test]
fn a_session_reply_never_goes_through_a_linked_handoff() {
    let fixture = Fixture::new();
    let secret = fixture.root.join("secret");
    or_panic(fs::write(&secret, "keep me\n"), "secret");
    fixture.conductor(&format!(
        "mkdir -p .patchbay/handoffs\nln -s {} .patchbay/handoffs/01-session-r1.md\nstops 'Added the flag.'\nexec cat > /dev/null",
        secret.display()
    ));
    fixture.fake("exit 127");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );

    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    assert_eq!(or_panic(fs::read_to_string(&secret), "secret"), "keep me\n");
}

#[test]
fn a_session_reply_never_goes_through_a_linked_handoffs_folder() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside");
    or_panic(fs::create_dir(&outside), "outside dir");
    fixture.conductor(&format!(
        "mkdir -p .patchbay\nrm -rf .patchbay/handoffs\nln -s {} .patchbay/handoffs\nstops 'Added the flag.'\nexec cat > /dev/null",
        outside.display()
    ));
    fixture.fake("exit 127");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );

    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    let written: Vec<_> = or_panic(fs::read_dir(&outside), "outside dir").collect();
    assert!(written.is_empty(), "{written:?}");
}

#[test]
fn continue_on_a_patch_with_a_run_going_is_refused() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fixture.conductor("submits work\nexec cat > /dev/null");
    fake_waiting_for(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    eventually("the session is bound", || {
        fixture
            .log_types(&patch)
            .contains(&"SessionBound".to_string())
            .then_some(())
    });

    let error = client
        .continue_with(&patch, "more")
        .expect_err("a run is going");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    or_panic(fs::write(&release, ""), "release");
}

impl Fixture {
    /// A fake `claude` whose session commits a file in its workdir, and lands
    /// the commit on `main` when `land` is true.
    fn fake_session_that_commits(&self, land: bool) {
        let landing = if land {
            format!(
                "git -C {} merge -q --ff-only \"$(git rev-parse HEAD)\"",
                self.repo.display()
            )
        } else {
            String::new()
        };
        self.fake_session_that_commits_then(&landing);
    }

    /// A fake `claude` whose session commits a file in its workdir and then runs `landing`.
    fn fake_session_that_commits_then(&self, landing: &str) {
        self.conductor(&format!(
            "echo x > landed.txt\n\
             git add landed.txt\n\
             git -c user.name=t -c user.email=t@t.invalid commit -q -m landed\n\
             {landing}\n\
             stops done\n\
             exec cat > /dev/null"
        ));
        self.fake("exit 127");
    }

    /// Whether the patch is still listed, its folder still there.
    fn remembers(&self, client: &mut Client, patch: &str) -> bool {
        client.list().iter().any(|s| s.id.to_string() == patch)
            || self.home.join("patches").join(patch).exists()
    }

    /// The entries under `dir`, none when it doesn't exist.
    fn entries(&self, dir: &str) -> usize {
        fs::read_dir(self.home.join(dir)).map_or(0, Iterator::count)
    }

    /// The worktrees the repo has besides its own.
    fn worktrees(&self) -> usize {
        let out = or_panic(
            Command::new("git")
                .arg("-C")
                .arg(&self.repo)
                .args(["worktree", "list", "--porcelain"])
                .output(),
            "git worktree list",
        );
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count()
            - 1
    }

    /// The restore-point refs of any patch in the repo.
    fn restore_refs(&self) -> String {
        let out = or_panic(
            Command::new("git")
                .arg("-C")
                .arg(&self.repo)
                .args(["for-each-ref", "refs/patchbay"])
                .output(),
            "git for-each-ref",
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
}

#[test]
fn a_finished_patch_whose_branch_landed_closes_and_forgets_itself() {
    let fixture = Fixture::new();
    fixture.fake_session_that_commits(true);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = or_panic(
        client.start(fixture.start_session("land it")),
        "patch.start",
    );

    eventually("the patch is forgotten", || {
        (!fixture.remembers(&mut client, &patch)).then_some(())
    });
    assert_eq!(fixture.worktrees(), 0);
    assert_eq!(fixture.entries("recordings"), 0);
    assert_eq!(fixture.restore_refs(), "");
}

/// A branch `topic` with a commit no other ref has, and a start that reuses it.
fn start_on_topic(fixture: &Fixture, params: PatchStart) -> PatchStart {
    git(&fixture.repo, &["checkout", "-q", "-b", "topic"]);
    or_panic(fs::write(fixture.repo.join("topic.txt"), "topic"), "file");
    git(&fixture.repo, &["add", "topic.txt"]);
    git(&fixture.repo, &["commit", "-q", "-m", "topic"]);
    git(&fixture.repo, &["checkout", "-q", "main"]);
    PatchStart {
        branch: Some("topic".to_string()),
        reuse_branch: true,
        ..params
    }
}

/// Fails the test when the repo has no local branch `topic`.
fn assert_topic_kept(fixture: &Fixture) {
    git(
        &fixture.repo,
        &["show-ref", "--verify", "--quiet", "refs/heads/topic"],
    );
}

#[test]
fn patch_close_delete_of_a_reused_branch_loses_nothing_and_keeps_it() {
    let fixture = Fixture::new();
    let params = start_on_topic(&fixture, fixture.start_params(&shell_flow("true"), "check"));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(params), "patch.start");
    client.ask_of(&patch);
    let workdir = workdir_of(&fixture, &patch);

    // Its commit is on `topic` alone, which stays: nothing to confirm.
    let closed = client.close(&patch, Resolution::Done, Cleanup::Delete, false);

    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    eventually("the workdir is removed", || {
        (!Path::new(&workdir).exists()).then_some(())
    });
    eventually("the removal is logged", || {
        fixture
            .log_types(&patch)
            .contains(&"WorkdirRemoved".to_string())
            .then_some(())
    });
    assert_topic_kept(&fixture);
}

#[test]
fn a_landed_patch_on_a_reused_branch_forgets_itself_and_keeps_the_branch() {
    let fixture = Fixture::new();
    let params = start_on_topic(&fixture, fixture.start_session("land it"));
    fixture.fake_session_that_commits(true);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = or_panic(client.start(params), "patch.start");

    eventually("the patch is forgotten", || {
        (!fixture.remembers(&mut client, &patch)).then_some(())
    });
    assert_eq!(fixture.worktrees(), 0);
    assert_topic_kept(&fixture);
}

#[test]
fn a_finished_patch_on_a_branch_merged_before_it_started_stays() {
    let fixture = Fixture::new();
    let params = start_on_topic(&fixture, fixture.start_session("look again"));
    git(&fixture.repo, &["merge", "-q", "--squash", "topic"]);
    git(&fixture.repo, &["commit", "-q", "-m", "squashed"]);
    fixture.fake_session("nothing to do");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = or_panic(client.start(params), "patch.start");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    assert_eq!(client.listed(&patch).status, PatchStatus::Finished);
    assert!(
        !fixture
            .log_types(&patch)
            .contains(&"PatchClosed".to_string())
    );
}

#[test]
fn a_finished_patch_squash_merged_closes_though_its_commits_are_on_no_other_ref() {
    let fixture = Fixture::new();
    let repo = fixture.repo.display();
    fixture.fake_session_that_commits_then(&format!(
        "git -C {repo} merge -q --squash \"$(git rev-parse HEAD)\"\n\
         git -C {repo} -c user.name=t -c user.email=t@t.invalid commit -q -m squashed"
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = or_panic(
        client.start(fixture.start_session("squash it")),
        "patch.start",
    );

    eventually("the patch is forgotten", || {
        (!fixture.remembers(&mut client, &patch)).then_some(())
    });
    assert_eq!(fixture.worktrees(), 0);
}

#[test]
fn a_finished_patch_whose_repo_cannot_say_if_it_landed_stays_finished() {
    let fixture = Fixture::new();
    let repo = fixture.repo.display();
    // Landed, but the repo is left with no default branch to tell it by.
    fixture.fake_session_that_commits_then(&format!(
        "git -C {repo} merge -q --ff-only \"$(git rev-parse HEAD)\"\n\
         git -C {repo} checkout -q --detach\n\
         git -C {repo} branch -q -m main trunk"
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = or_panic(
        client.start(fixture.start_session("no default")),
        "patch.start",
    );

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    eventually("the daemon warns", || {
        fixture
            .daemon_log()
            .contains("couldn't tell if the patch landed")
            .then_some(())
    });
    assert_eq!(client.listed(&patch).status, PatchStatus::Finished);
    assert!(
        !fixture
            .log_types(&patch)
            .contains(&"PatchClosed".to_string())
    );
}

#[test]
fn a_finished_patch_nobody_merged_stays() {
    let fixture = Fixture::new();
    fixture.fake_session_that_commits(false);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = or_panic(
        client.start(fixture.start_session("not yet")),
        "patch.start",
    );

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    assert_eq!(client.listed(&patch).status, PatchStatus::Finished);
    assert!(
        !fixture
            .log_types(&patch)
            .contains(&"PatchClosed".to_string())
    );
}

#[test]
fn a_patch_merged_while_the_daemon_was_down_closes_when_it_starts() {
    let fixture = Fixture::new();
    fixture.fake_session_that_commits(false);
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("later")), "patch.start");
    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    drop(client);
    drop(daemon);
    let branch = fixture
        .log(&patch)
        .iter()
        .find(|event| event["type"] == "WorkdirReady")
        .and_then(|event| event["branch"].as_str())
        .unwrap_or_default()
        .to_string();
    git(&fixture.repo, &["merge", "-q", "--ff-only", &branch]);

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    eventually("the patch is forgotten", || {
        (!fixture.remembers(&mut client, &patch)).then_some(())
    });
    assert_eq!(fixture.worktrees(), 0);
}

/// How often a finished patch is checked in the tests that wait for it.
const LAND_CHECK: (&str, &str) = ("PATCHBAY_LAND_CHECK_MS", "100");

impl Fixture {
    /// Gives the repo an `origin` at `url`, fetched from when it is there.
    fn with_origin(&self, url: &Path) {
        let url = url.display().to_string();
        git(&self.repo, &["remote", "add", "origin", &url]);
        if url.ends_with("origin.git") {
            git(
                &self.root,
                &[
                    "clone",
                    "-q",
                    "--bare",
                    &self.repo.display().to_string(),
                    &url,
                ],
            );
            git(&self.repo, &["fetch", "-q", "origin"]);
        }
    }

    /// The branch the patch's workdir is on.
    fn branch_of(&self, patch: &str) -> String {
        self.log(patch)
            .iter()
            .find(|event| event["type"] == "WorkdirReady")
            .and_then(|event| event["branch"].as_str())
            .unwrap_or_default()
            .to_string()
    }
}

#[test]
fn a_branch_merged_on_the_remote_closes_its_patch_on_the_next_check() {
    let fixture = Fixture::new();
    let origin = fixture.root.join("origin.git");
    fixture.with_origin(&origin);
    fixture.fake_session_that_commits(false);
    let _daemon = fixture.serve_with(&[(LAND_CHECK.0, Path::new(LAND_CHECK.1))]);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_session("on github")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    assert_eq!(client.listed(&patch).status, PatchStatus::Finished);

    // Merged on the remote only: the repo's own `main` never moves.
    let branch = fixture.branch_of(&patch);
    git(
        &fixture.repo,
        &[
            "push",
            "-q",
            &origin.display().to_string(),
            &format!("{branch}:main"),
        ],
    );

    eventually("the patch is forgotten", || {
        (!fixture.remembers(&mut client, &patch)).then_some(())
    });
    assert_eq!(fixture.worktrees(), 0);
}

#[test]
fn a_failed_fetch_leaves_the_patch_finished() {
    let fixture = Fixture::new();
    fixture.with_origin(&fixture.root.join("offline.git"));
    fixture.fake_session_that_commits(false);
    let _daemon = fixture.serve_with(&[(LAND_CHECK.0, Path::new(LAND_CHECK.1))]);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_session("offline")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    eventually("the daemon logs the failed fetch", || {
        fixture
            .daemon_log()
            .contains("couldn't fetch")
            .then_some(())
    });
    let listed = client.listed(&patch);
    assert_eq!(listed.status, PatchStatus::Finished);
    assert_eq!(listed.open_asks, 0);
    assert!(
        !fixture
            .log_types(&patch)
            .contains(&"PatchClosed".to_string())
    );
}

#[test]
fn a_repo_without_a_remote_is_checked_without_a_warning() {
    let fixture = Fixture::new();
    fixture.fake_session_that_commits(false);
    let _daemon = fixture.serve_with(&[(LAND_CHECK.0, Path::new(LAND_CHECK.1))]);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_session("no remote")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    eventually("the patch is finished", || {
        (client.listed(&patch).status == PatchStatus::Finished).then_some(())
    });
    // A few checks pass with nothing merged, each finding no remote.
    thread::sleep(Duration::from_millis(500));

    // Merged by hand into the repo's own `main`: the check sees it with no fetch.
    let branch = fixture.branch_of(&patch);
    git(&fixture.repo, &["merge", "-q", "--ff-only", &branch]);

    eventually("the patch is forgotten", || {
        (!fixture.remembers(&mut client, &patch)).then_some(())
    });
    assert!(
        !fixture.daemon_log().contains("couldn't fetch"),
        "{}",
        fixture.daemon_log()
    );
}

#[test]
fn shutdown_does_not_wait_for_a_running_fetch() {
    let fixture = Fixture::new();
    fixture.with_origin(&fixture.root.join("origin.git"));
    // An origin that answers after two minutes: the fetch hangs until it is killed.
    let fetching = fixture.root.join("fetching");
    let hang = format!("touch '{}'; sleep 117; git-upload-pack", fetching.display());
    git(
        &fixture.repo,
        &["config", "remote.origin.uploadpack", &hang],
    );
    fixture.fake_session_that_commits(false);
    let mut daemon = fixture.serve_with(&[(LAND_CHECK.0, Path::new(LAND_CHECK.1))]);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_session("hung fetch")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    eventually("a fetch is running", || fetching.exists().then_some(()));

    let pid = daemon.child.id().to_string();
    or_panic(
        Command::new("kill").args(["-TERM", &pid]).status(),
        "kill -TERM",
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = or_panic(daemon.child.try_wait(), "try_wait") {
            break status;
        }
        assert!(Instant::now() < deadline, "the daemon waited on the fetch");
        thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{status:?}");
}

#[test]
fn a_landed_close_is_forgotten_after_restart_but_an_asked_one_stays() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let [landed, asked] = ["landed", "asked"].map(|name| {
        let patch = or_panic(
            client.start(fixture.start_params(&shell_flow("true"), name)),
            "patch.start",
        );
        client.ask_of(&patch);
        or_panic(
            client.close(&patch, Resolution::Done, Cleanup::Delete, true),
            "patch.close",
        );
        eventually("the workdir is removed", || {
            fixture
                .log_types(&patch)
                .contains(&"WorkdirRemoved".to_string())
                .then_some(())
        });
        patch
    });
    drop(client);
    drop(daemon);
    // As the close on a landed branch records it, the stop came before the forget;
    // the other close is Patchbay's too, but asked for, as a rule's would be.
    fixture.rewrite_close(&landed, "\"reason\":\"asked\"", "\"reason\":\"landed\"");
    fixture.rewrite_close(&asked, "{\"kind\":\"person\"}", "{\"kind\":\"patchbay\"}");

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    eventually("the landed patch is forgotten", || {
        (!fixture.remembers(&mut client, &landed)).then_some(())
    });
    assert!(client.list().iter().any(|s| s.id.to_string() == asked));
}

#[test]
fn a_landed_close_whose_cleanup_was_cut_short_is_forgotten_after_one_restart() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "landed")),
        "patch.start",
    );
    client.ask_of(&patch);
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Delete, true),
        "patch.close",
    );
    eventually("the workdir is removed", || {
        fixture
            .log_types(&patch)
            .contains(&"WorkdirRemoved".to_string())
            .then_some(())
    });
    drop(client);
    drop(daemon);
    // Closed on a landed branch, and stopped before its cleanup was recorded.
    fixture.rewrite_close(&patch, "\"reason\":\"asked\"", "\"reason\":\"landed\"");
    fixture.cut_workdir_removed(&patch);

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    eventually("the landed patch is forgotten", || {
        (!fixture.remembers(&mut client, &patch)).then_some(())
    });
}

impl Fixture {
    /// Drops the patch's `WorkdirRemoved` line, as a stop before it was written would.
    fn cut_workdir_removed(&self, patch: &str) {
        let path = self.log_path(patch);
        let log = or_panic(fs::read_to_string(&path), "log.jsonl");
        let cut = log
            .lines()
            .filter(|line| !line.contains("\"WorkdirRemoved\""))
            .collect::<Vec<_>>()
            .join("\n");
        or_panic(fs::write(&path, cut + "\n"), "log.jsonl");
    }

    /// Replaces `from` with `to` in the patch's `PatchClosed` line.
    fn rewrite_close(&self, patch: &str, from: &str, to: &str) {
        let path = self.log_path(patch);
        let log = or_panic(fs::read_to_string(&path), "log.jsonl");
        let closed = log
            .lines()
            .map(|line| {
                if line.contains("\"PatchClosed\"") {
                    assert!(line.contains(from), "{line}");
                    line.replace(from, to)
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        or_panic(fs::write(&path, closed + "\n"), "log.jsonl");
    }
}

#[test]
fn a_patch_a_person_closed_with_delete_is_still_listed_after_a_restart() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "closed")),
        "patch.start",
    );
    client.ask_of(&patch);
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Delete, true),
        "patch.close",
    );
    eventually("the workdir is removed", || {
        fixture
            .log_types(&patch)
            .contains(&"WorkdirRemoved".to_string())
            .then_some(())
    });
    drop(client);
    drop(daemon);

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    assert!(client.list().iter().any(|s| s.id.to_string() == patch));
}

#[test]
fn a_closed_patch_that_kept_its_workdir_can_delete_it_later() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "keep")),
        "patch.start",
    );
    client.ask_of(&patch);
    let workdir = workdir_of(&fixture, &patch);
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close keep",
    );
    assert!(Path::new(&workdir).exists());

    let deleted = client.close(&patch, Resolution::Done, Cleanup::Delete, false);

    assert_eq!(
        or_panic(deleted, "patch.close delete").status,
        PatchStatus::Closed
    );
    eventually("the workdir is removed", || {
        (!Path::new(&workdir).exists()).then_some(())
    });
    assert!(client.reopen(&patch).is_err());
}

#[test]
fn a_closed_patch_is_forgotten_on_command_once_its_workdir_is_gone() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let open = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "open")),
        "patch.start",
    );
    client.ask_of(&open);
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "forget")),
        "patch.start",
    );
    client.ask_of(&patch);
    let workdir = workdir_of(&fixture, &patch);
    or_panic(
        client.close(&patch, Resolution::Dropped, Cleanup::Keep, false),
        "patch.close keep",
    );

    let open_refused = client.forget(&open).expect_err("still open");
    let kept_refused = client.forget(&patch).expect_err("workdir kept");
    or_panic(
        client.close(&patch, Resolution::Dropped, Cleanup::Delete, false),
        "patch.close delete",
    );
    eventually("the workdir is removed", || {
        (!Path::new(&workdir).exists()).then_some(())
    });
    or_panic(client.forget(&patch), "patch.forget");

    assert_eq!(open_refused.code, code::INVALID_PARAMS, "{open_refused:?}");
    assert_eq!(kept_refused.code, code::INVALID_PARAMS, "{kept_refused:?}");
    assert!(!fixture.remembers(&mut client, &patch));
    assert!(fixture.remembers(&mut client, &open));
    assert_eq!(fixture.restore_refs().matches(&patch).count(), 0);
}

// The handoff gate over `run.hook` (#218). The fake `claude` writes what it
// was given to `calls/` and waits for `release`; the test plays its hooks.

/// A fake `claude` that binds `SESSION`, records its token, socket and
/// handoff path, and exits clean once `release` exists, writing no handoff.
fn fake_gated(fixture: &Fixture, release: &Path) {
    let calls = fixture.root.join("calls");
    fixture.fake(&format!(
        "{}\necho \"$PATCHBAY_TOKEN\" > {calls}/token-$n\necho \"$PATCHBAY_SOCKET\" > {calls}/socket-$n\necho \"$PATCHBAY_HANDOFF\" > {calls}/handoff-$n\n{}",
        Fixture::init_line(),
        until_exists(release),
        calls = calls.display()
    ));
}

/// What call `n` of the fake wrote to `calls/<what>-<n>`, once it did.
fn noted(fixture: &Fixture, what: &str, n: u32) -> String {
    let file = fixture.root.join("calls").join(format!("{what}-{n}"));
    eventually("the fake claude noted it", || {
        fs::read_to_string(&file)
            .ok()
            .filter(|text| text.ends_with('\n'))
    })
    .trim_end()
    .to_string()
}

/// A worker connection for run call `n`'s terminal.
fn worker(fixture: &Fixture, n: u32) -> Client {
    let mut client = fixture.connect();
    let token = noted(fixture, "token", n);
    let line = client.initialize_with(&token);
    assert!(matches!(line, Line::Response(_)), "initialize: {line:?}");
    client
}

const SUMMARY: &str = "## Summary\nDone.\n";

#[test]
fn stop_without_a_handoff_is_blocked_with_the_reason() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_gated(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let mut hook = worker(&fixture, 1);

    let reply = or_panic(hook.hook("stop"), "run.hook stop");

    let reply = reply.expect("a block");
    assert_eq!(reply["decision"], "block");
    let reason = reply["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("$PATCHBAY_HANDOFF"), "{reason}");
    assert!(
        fixture
            .log_types(&patch)
            .contains(&"StopBlocked".to_string())
    );
}

#[test]
fn stop_after_two_blocks_ends_the_run_with_no_report() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_gated(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let mut hook = worker(&fixture, 1);
    for _ in 0..2 {
        let reply = or_panic(hook.hook("stop"), "run.hook stop");
        assert!(reply.is_some(), "blocked");
    }

    let third = or_panic(hook.hook("stop"), "run.hook stop");
    or_panic(fs::write(&release, ""), "release");

    assert_eq!(third, None);
    eventually("the no report ask opens", || {
        (fixture.ask_kinds(&patch) == ["no-report"]).then_some(())
    });
    let types = fixture.log_types(&patch);
    assert_eq!(types.iter().filter(|t| *t == "StopBlocked").count(), 2);
    assert_eq!(types.iter().filter(|t| *t == "RunDone").count(), 1);
}

#[test]
fn stop_with_a_valid_handoff_is_allowed_and_the_run_is_done() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_gated(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let mut hook = worker(&fixture, 1);
    let handoff = PathBuf::from(noted(&fixture, "handoff", 1));
    or_panic(
        fs::create_dir_all(handoff.parent().expect("a folder")),
        "handoff dir",
    );
    or_panic(fs::write(&handoff, SUMMARY), "handoff");

    let reply = or_panic(hook.hook("stop"), "run.hook stop");
    or_panic(fs::write(&release, ""), "release");

    assert_eq!(reply, None);
    eventually("the run is done", || {
        fixture
            .log_types(&patch)
            .contains(&"RunDone".to_string())
            .then_some(())
    });
    let done: Vec<Value> = fixture
        .log(&patch)
        .into_iter()
        .filter(|event| event["type"] == "RunDone")
        .collect();
    assert_eq!(done[0]["outcome"], "success");
    assert!(
        !fixture
            .log_types(&patch)
            .contains(&"StopBlocked".to_string())
    );
}

#[test]
fn stop_from_a_stale_terminal_is_allowed_and_records_nothing() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_gated(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let mut hook = worker(&fixture, 1);
    or_panic(fs::write(&release, ""), "release");
    eventually("the terminal ended", || {
        (fixture.ask_kinds(&patch) == ["no-report"]).then_some(())
    });
    let before = fixture.log(&patch);

    let reply = or_panic(hook.hook("stop"), "run.hook stop");

    assert_eq!(reply, None);
    assert_eq!(fixture.log(&patch), before);
}

#[test]
fn hooks_are_wired_with_the_socket_and_a_terminal_token() {
    let fixture = Fixture::new().installed();
    let release = fixture.root.join("release");
    fake_gated(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let first = noted(&fixture, "token", 1);
    or_panic(fs::write(&release, ""), "release");
    let ask = client.ask_of(&patch);
    or_panic(client.answer(ask.id, AnswerAction::Continue), "continue");
    let second = noted(&fixture, "token", 2);

    let socket = noted(&fixture, "socket", 1);
    let settings = fixture.argv(1);
    let at = settings
        .iter()
        .position(|arg| arg == "--settings")
        .expect("--settings");
    let settings = or_panic(fs::read_to_string(&settings[at + 1]), "settings.json");

    assert_eq!(
        socket,
        fixture.home.join("patchbayd.sock").display().to_string()
    );
    assert!(!first.is_empty() && first != second, "{first} {second}");
    assert!(settings.contains("hook stop"), "{settings}");
    assert!(settings.contains("hook permission-request"), "{settings}");
}

#[test]
fn a_hook_with_an_unknown_token_is_refused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut with_token = fixture.connect();
    let mut without = fixture.connect();

    let initialize = with_token.initialize_with("never-issued");
    let hook = without.hook("stop");

    let Line::Error(error) = initialize else {
        panic!("initialize: {initialize:?}");
    };
    assert_eq!(error.error.code, -32005);
    assert_eq!(hook.expect_err("refused").code, -32005);
}

// A permission request waits on the queue (#219).

/// The payload of Claude Code's `PermissionRequest` hook for `cargo publish`.
fn publish_request() -> Value {
    serde_json::json!({
        "session_id": SESSION,
        "tool_name": "Bash",
        "tool_input": {"command": "cargo publish"},
        "cwd": "/tmp",
        "permission_mode": "default",
    })
}

type HookReply = Result<Option<Value>, RpcError>;

/// `permission-request` on `hook`'s connection, waiting on a thread.
fn request_permission(hook: Client) -> thread::JoinHandle<HookReply> {
    request_permission_with(hook, publish_request())
}

fn request_permission_with(mut hook: Client, request: Value) -> thread::JoinHandle<HookReply> {
    thread::spawn(move || hook.hook_with("permission-request", request))
}

/// The reply of a hook that was answered.
fn hook_reply(handle: thread::JoinHandle<HookReply>) -> Option<Value> {
    let reply = or_panic(handle.join().map_err(|_| "panicked"), "the hook thread");
    or_panic(reply, "run.hook permission-request")
}

fn answer_permission(
    client: &mut Client,
    ask: AskId,
    choice: &str,
    text: Option<&str>,
) -> Result<(), RpcError> {
    client.answer_with(AskAnswer {
        ask,
        choice: Some(choice.to_string()),
        text: text.map(str::to_string),
        action: None,
        review: None,
        confirm: false,
    })
}

/// A live gated run with a permission request waiting.
fn waiting_for_permission(
    fixture: &Fixture,
    release: &Path,
) -> (Client, String, thread::JoinHandle<HookReply>, AskView) {
    fake_gated(fixture, release);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let hook = request_permission(worker(fixture, 1));
    let ask = client.ask_of(&patch);
    (client, patch, hook, ask)
}

#[test]
fn manual_run_tool_call_opens_a_permission_ask() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();

    let (_client, _patch, hook, ask) = waiting_for_permission(&fixture, &release);

    assert_eq!(ask.kind, pb_core::AskKind::Permission);
    assert_eq!(
        ask.text.as_deref(),
        Some("Bash: cargo publish  ·  always: Bash(cargo publish:*)")
    );
    assert_eq!(ask.choices, ["allow", "always", "deny"]);
    assert!(!hook.is_finished(), "the hook replied before an answer");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn allow_answer_lets_the_tool_run() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, patch, hook, ask) = waiting_for_permission(&fixture, &release);

    or_panic(
        answer_permission(&mut client, ask.id, "allow", None),
        "ask.answer",
    );

    let reply = hook_reply(hook).expect("a decision");
    assert_eq!(reply["hookSpecificOutput"]["decision"]["behavior"], "allow");
    assert!(fixture.log_types(&patch).contains(&"Answered".to_string()));
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn an_always_answer_replies_with_the_session_rule() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, _patch, hook, ask) = waiting_for_permission(&fixture, &release);

    or_panic(
        answer_permission(&mut client, ask.id, "always", None),
        "ask.answer",
    );

    let reply = hook_reply(hook).expect("a decision");
    let decision = &reply["hookSpecificOutput"]["decision"];
    assert_eq!(decision["behavior"], "allow");
    assert_eq!(
        decision["updatedPermissions"][0]["rules"][0],
        serde_json::json!({"toolName": "Bash", "ruleContent": "cargo publish:*"})
    );
    assert_eq!(decision["updatedPermissions"][0]["destination"], "session");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn an_always_answer_without_a_rule_replies_a_plain_allow() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    fake_gated(&fixture, &release);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let mut request = publish_request();
    request["tool_input"] = serde_json::json!({"description": "no command"});
    let hook = request_permission_with(worker(&fixture, 1), request);
    let ask = client.ask_of(&patch);
    assert_eq!(
        ask.text.as_deref(),
        Some("Bash: {\"description\":\"no command\"}")
    );

    or_panic(
        answer_permission(&mut client, ask.id, "always", None),
        "ask.answer",
    );

    let reply = hook_reply(hook).expect("a decision");
    let decision = &reply["hookSpecificOutput"]["decision"];
    assert_eq!(decision["behavior"], "allow");
    assert!(decision.get("updatedPermissions").is_none(), "{decision}");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn deny_answer_reaches_the_agent_as_a_denial() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, _patch, hook, ask) = waiting_for_permission(&fixture, &release);

    or_panic(
        answer_permission(&mut client, ask.id, "deny", Some("open a PR instead")),
        "ask.answer",
    );

    let reply = hook_reply(hook).expect("a decision");
    let decision = &reply["hookSpecificOutput"]["decision"];
    assert_eq!(decision["behavior"], "deny");
    assert_eq!(decision["message"], "open a PR instead");
    assert!(decision.get("interrupt").is_none(), "{decision}");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn run_ending_with_a_permission_ask_open_closes_it() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, patch, hook, _ask) = waiting_for_permission(&fixture, &release);

    or_panic(fs::write(&release, ""), "release");

    assert_eq!(hook_reply(hook), None);
    eventually("the permission ask leaves the queue", || {
        client
            .asks()
            .iter()
            .all(|ask| ask.kind != pb_core::AskKind::Permission)
            .then_some(())
    });
    assert!(!fixture.log_types(&patch).contains(&"Answered".to_string()));
}

#[test]
fn a_permission_ask_is_listed_while_the_run_is_live() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    fake_gated(&fixture, &release);
    let mut watcher = fixture.connect();
    watcher.initialize("test");
    or_panic(watcher.subscribe(vec![Topic::Asks]), "subscribe");
    let mut client = fixture.connect();
    or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let _hook = request_permission(worker(&fixture, 1));

    let seen =
        watcher.asks_until(|asks| asks.iter().any(|a| a.kind == pb_core::AskKind::Permission));

    assert_eq!(seen.len(), 1, "{seen:?}");
    let listed = client.ask_of(&seen[0].patch.to_string());
    assert_eq!(listed.kind, pb_core::AskKind::Permission);
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn another_ask_answered_while_the_run_is_live_is_refused() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, _patch, _hook, _ask) = waiting_for_permission(&fixture, &release);

    let refused = answer_permission(
        &mut client,
        AskId::from_uuid(Uuid::from_u128(77)),
        "allow",
        None,
    );

    let error = refused.expect_err("an answer to another ask is refused");
    assert_eq!(error.code, code::ASK_CLOSED);
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_hook_that_goes_away_closes_the_ask_as_a_deny_by_patchbay() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    fake_gated(&fixture, &release);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let hook = worker(&fixture, 1);
    let stream = or_panic(hook.stream.try_clone(), "clone");
    let _waiting = request_permission(hook);
    client.ask_of(&patch);

    or_panic(
        stream.shutdown(std::net::Shutdown::Both),
        "the hook goes away",
    );

    eventually("the ask leaves the queue", || {
        client.asks().is_empty().then_some(())
    });
    let log = fixture.log(&patch);
    let answered = log
        .iter()
        .find(|event| event["type"] == "Answered")
        .expect("Answered");
    assert_eq!(answered["choice"], "deny");
    assert_eq!(answered["by"]["kind"], "patchbay");
    assert_eq!(answered["via"], "harness");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn the_next_request_after_a_closed_ask_opens_a_new_one() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, patch, hook, ask) = waiting_for_permission(&fixture, &release);
    or_panic(
        answer_permission(&mut client, ask.id, "allow", None),
        "ask.answer",
    );
    hook_reply(hook);

    let _second = request_permission(worker(&fixture, 1));

    let next = eventually("a new permission ask", || {
        client
            .asks()
            .into_iter()
            .find(|open| open.kind == pb_core::AskKind::Permission && open.id != ask.id)
    });
    assert_eq!(next.patch.to_string(), patch);
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_late_answer_is_refused_as_closed() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, _patch, hook, ask) = waiting_for_permission(&fixture, &release);
    or_panic(
        answer_permission(&mut client, ask.id, "allow", None),
        "ask.answer",
    );
    hook_reply(hook);

    let late = answer_permission(&mut client, ask.id, "deny", None);

    assert_eq!(late.expect_err("closed").code, code::ASK_CLOSED);
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn the_exit_after_an_allowed_stop_records_the_gate_once() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_gated(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let mut hook = worker(&fixture, 1);
    for _ in 0..3 {
        or_panic(hook.hook("stop"), "run.hook stop");
    }

    or_panic(fs::write(&release, ""), "release");

    eventually("the no report ask opens", || {
        (fixture.ask_kinds(&patch) == ["no-report"]).then_some(())
    });
    let types = fixture.log_types(&patch);
    assert_eq!(
        types.iter().filter(|t| *t == "StopBlocked").count(),
        2,
        "{types:?}"
    );
    assert_eq!(
        types.iter().filter(|t| *t == "RunDone").count(),
        1,
        "{types:?}"
    );
    assert_eq!(
        types.iter().filter(|t| *t == "AskOpened").count(),
        1,
        "{types:?}"
    );
}

// qa (#218): the handoff gate over `run.hook`, attacked.

/// A route step `triage` that goes to the shell step `small` or `big`.
const QA_ROUTE: &str = "name = \"Triage\"\nstart = \"triage\"\n\n[[step]]\nid = \"triage\"\nkind = \"route\"\nharness = \"claude-code\"\nmode = \"headless\"\n\n[[step]]\nid = \"small\"\nkind = \"shell\"\ncommand = \"true\"\n\n[[step]]\nid = \"big\"\nkind = \"shell\"\ncommand = \"true\"\n\n[[edge]]\nfrom = \"triage\"\nto = \"small\"\non = \"small\"\n\n[[edge]]\nfrom = \"triage\"\nto = \"big\"\non = \"big\"\n";

/// A fake `claude` that records its token, runs `before` (with
/// `$PATCHBAY_HANDOFF` and `$PATCHBAY_RUN` set), notes `calls/ready-$n`, and
/// exits clean once `release` exists.
fn qa_fake_gated_after(fixture: &Fixture, before: &str, release: &Path) {
    let calls = fixture.root.join("calls");
    fixture.fake(&format!(
        "{}\necho \"$PATCHBAY_TOKEN\" > {calls}/token-$n\nmkdir -p \"$(dirname \"$PATCHBAY_HANDOFF\")\"\n{before}\necho ready > {calls}/ready-$n\n{}",
        Fixture::init_line(),
        until_exists(release),
        calls = calls.display()
    ));
}

#[test]
fn qa_hooks_run_when_patchbay_sits_in_a_folder_with_a_space() {
    // The daemon's own folder, as a dev build in a worktree under
    // `~/Library/Application Support/Patchbay/worktrees` has it.
    let mut fixture = Fixture::new();
    let bin = fixture.root.join("my bin");
    or_panic(fs::create_dir(&bin), "bin dir");
    let program = bin.join("patchbayd");
    or_panic(program::link(&fixture.program, &program), "copy patchbayd");
    let ran = fixture.root.join("calls").join("ran");
    or_panic(
        program::write(
            &bin.join("patchbay"),
            format!("#!/bin/sh\necho \"$@\" > '{}'\n", ran.display()),
        ),
        "patchbay stand-in",
    );
    fixture.program = program;
    // The fake runs the Stop hook's command as Claude Code does: through a shell.
    fixture.fake(&format!(
        "{}\nprev=; s=; for a in \"$@\"; do [ \"$prev\" = --settings ] && s=$a; prev=$a; done\n\
         cmd=$(tr ',' '\\n' < \"$s\" | grep 'hook stop\"' | sed 's/.*\"command\": *\"//; s/\".*//')\n\
         sh -c \"$cmd\" < /dev/null\n{WRITE_HANDOFF}",
        Fixture::init_line()
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    eventually("the run is done", || {
        fixture
            .log_types(&patch)
            .contains(&"RunDone".to_string())
            .then_some(())
    });

    let ran = fs::read_to_string(&ran).unwrap_or_default();
    assert_eq!(ran.trim_end(), "hook stop", "the Stop hook's command ran");
}

#[test]
fn qa_route_step_stop_without_a_report_is_blocked_naming_the_outcomes() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    qa_fake_gated_after(
        &fixture,
        "printf '## Summary\\nDone.\\n' > \"$PATCHBAY_HANDOFF\"",
        &release,
    );
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(QA_ROUTE, "gate")),
        "patch.start",
    );
    let mut hook = worker(&fixture, 1);
    noted(&fixture, "ready", 1);

    let reply = or_panic(hook.hook("stop"), "run.hook stop");

    let reply = reply.expect("a block");
    let reason = reply["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("report one of: big, small") || reason.contains("small, big"),
        "{reason}"
    );
    assert!(!reason.contains("$PATCHBAY_HANDOFF"), "{reason}");
    assert!(
        fixture
            .log_types(&patch)
            .contains(&"StopBlocked".to_string())
    );
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_route_step_stop_with_a_report_is_allowed_and_ends_on_it_once() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    qa_fake_gated_after(
        &fixture,
        "printf '## Summary\\nDone.\\n' > \"$PATCHBAY_HANDOFF\"\nprintf '{\"run\":\"%s\",\"outcome\":\"small\"}' \"$PATCHBAY_RUN\" > \"$PATCHBAY_HANDOFF.outcome.json\"",
        &release,
    );
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(QA_ROUTE, "gate")),
        "patch.start",
    );
    let mut hook = worker(&fixture, 1);
    noted(&fixture, "ready", 1);

    let reply = or_panic(hook.hook("stop"), "run.hook stop");
    or_panic(fs::write(&release, ""), "release");

    assert_eq!(reply, None);
    let done = eventually("the route run is done", || {
        fixture
            .log(&patch)
            .into_iter()
            .find(|event| event["type"] == "RunDone")
    });
    assert_eq!(done["outcome"], "small");
    let types = fixture.log_types(&patch);
    assert_eq!(
        types.iter().filter(|t| *t == "OutcomeReported").count(),
        1,
        "{types:?}"
    );
    assert!(!types.contains(&"StopBlocked".to_string()), "{types:?}");
}

#[test]
fn qa_a_worker_of_an_ended_terminal_may_still_initialize_and_is_allowed() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_gated(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let token = noted(&fixture, "token", 1);
    or_panic(fs::write(&release, ""), "release");
    eventually("the terminal ended", || {
        (fixture.ask_kinds(&patch) == ["no-report"]).then_some(())
    });
    let before = fixture.log(&patch);
    let mut late = fixture.connect();

    let line = late.initialize_with(&token);
    let reply = late.hook("stop");

    assert!(matches!(line, Line::Response(_)), "initialize: {line:?}");
    assert_eq!(or_panic(reply, "run.hook stop"), None);
    assert_eq!(fixture.log(&patch), before);
}

#[test]
fn qa_a_session_run_is_never_refused_at_stop() {
    let fixture = Fixture::new();
    let token = fixture.root.join("calls").join("token-1");
    let stopped = fixture.root.join("stopped");
    fixture.conductor(&format!(
        "echo \"$PATCHBAY_TOKEN\" > {}\nsubmits chat\n{}\nhooks_ran\nexec cat > /dev/null",
        token.display(),
        until_exists(&stopped)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("chat")), "patch.start");
    let mut hook = worker(&fixture, 1);
    eventually("the turn is live", || {
        (events_of(&fixture, &patch, "TerminalStarted") == 1).then_some(())
    });

    let reply = or_panic(hook.hook("stop"), "run.hook stop");
    or_panic(fs::write(&stopped, ""), "stopped");

    assert_eq!(reply, None);
    eventually("the turn is the run", || {
        (runs_done(&fixture, &patch) == 1).then_some(())
    });
}

#[test]
fn qa_two_blocks_on_an_unchanged_handoff_log_its_file_once() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    qa_fake_gated_after(
        &fixture,
        "printf '## Notes\\nNone.\\n' > \"$PATCHBAY_HANDOFF\"",
        &release,
    );
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(
            &format!("{AGENT}handoff.required = [\"Summary\"]\n"),
            "gate",
        )),
        "patch.start",
    );
    let mut hook = worker(&fixture, 1);
    noted(&fixture, "ready", 1);
    let replies: Vec<_> = (0..3)
        .map(|_| or_panic(hook.hook("stop"), "run.hook stop"))
        .collect();
    assert!(replies[0].is_some() && replies[1].is_some(), "{replies:?}");

    or_panic(fs::write(&release, ""), "release");

    eventually("the no report ask opens", || {
        (fixture.ask_kinds(&patch) == ["no-report"]).then_some(())
    });
    let types = fixture.log_types(&patch);
    assert_eq!(
        types.iter().filter(|t| *t == "HandoffWritten").count(),
        1,
        "one unchanged file, logged once: {types:?}"
    );
}

/// A Stop hook `claude` runs after it closed its stdout and stderr is still
/// answered while the daemon waits for the process to exit.
#[test]
fn a_stop_hook_after_the_streams_close_is_still_answered() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let calls = fixture.root.join("calls");
    fixture.fake(&format!(
        "{}\necho \"$PATCHBAY_TOKEN\" > {calls}/token-$n\nexec >/dev/null 2>&1\nsleep 0.3\necho closed > {calls}/closed-$n\n{}",
        Fixture::init_line(),
        until_exists(&release),
        calls = calls.display()
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let mut hook = worker(&fixture, 1);
    noted(&fixture, "closed", 1);

    let reply = or_panic(hook.hook("stop"), "run.hook stop");
    or_panic(fs::write(&release, ""), "release");

    assert_eq!(reply.expect("a block")["decision"], "block");
    assert!(
        fixture
            .log_types(&patch)
            .contains(&"StopBlocked".to_string())
    );
}

/// qa round 2: `claude` closed its streams and waits; a close must still
/// stop it, not leave the patch waiting on a process nobody reads.
#[test]
fn qa_a_close_stops_a_run_whose_streams_already_closed() {
    let fixture = Fixture::new();
    let calls = fixture.root.join("calls");
    fixture.fake(&format!(
        "{}\nexec >/dev/null 2>&1\necho closed > {calls}/closed-$n\nsleep 30",
        Fixture::init_line(),
        calls = calls.display()
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    noted(&fixture, "closed", 1);

    let started = std::time::Instant::now();
    let closed = client.close(&patch, Resolution::Dropped, Cleanup::Keep, false);

    assert_eq!(or_panic(closed, "patch.close").status, PatchStatus::Closed);
    let view = eventually("the run is done", || {
        let view = or_panic(client.get(&patch), "patch.get");
        (view.steps[0].runs[0].state == RunState::Done).then_some(view)
    });
    assert_eq!(view.steps[0].runs[0].outcome, None);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
}

/// qa round 2: after its streams close, `claude` is blocked twice on one
/// unchanged file and then exits: the file is logged once, and the exit
/// still does the gate.
#[test]
fn qa_blocks_after_the_streams_close_log_an_unchanged_file_once() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let calls = fixture.root.join("calls");
    fixture.fake(&format!(
        "{}\necho \"$PATCHBAY_TOKEN\" > {calls}/token-$n\nmkdir -p \"$(dirname \"$PATCHBAY_HANDOFF\")\"\nprintf '## Notes\\nNone.\\n' > \"$PATCHBAY_HANDOFF\"\nexec >/dev/null 2>&1\necho closed > {calls}/closed-$n\n{}",
        Fixture::init_line(),
        until_exists(&release),
        calls = calls.display()
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(
            &format!("{AGENT}handoff.required = [\"Summary\"]\n"),
            "gate",
        )),
        "patch.start",
    );
    let mut hook = worker(&fixture, 1);
    noted(&fixture, "closed", 1);

    let first = or_panic(hook.hook("stop"), "run.hook stop");
    let second = or_panic(hook.hook("stop"), "run.hook stop");
    or_panic(fs::write(&release, ""), "release");

    assert!(first.is_some() && second.is_some(), "{first:?} {second:?}");
    eventually("the no report ask opens", || {
        (fixture.ask_kinds(&patch) == ["no-report"]).then_some(())
    });
    let types = fixture.log_types(&patch);
    assert_eq!(
        types.iter().filter(|t| *t == "HandoffWritten").count(),
        1,
        "{types:?}"
    );
    assert_eq!(
        types.iter().filter(|t| *t == "StopBlocked").count(),
        2,
        "{types:?}"
    );
}

// qa #219: a permission ask that waits on the queue.

#[test]
fn qa_an_answer_after_the_run_ended_is_refused_as_closed() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, patch, hook, ask) = waiting_for_permission(&fixture, &release);
    or_panic(fs::write(&release, ""), "release");
    assert_eq!(hook_reply(hook), None);
    eventually("the permission ask leaves the queue", || {
        client
            .asks()
            .iter()
            .all(|open| open.id != ask.id)
            .then_some(())
    });

    let late = answer_permission(&mut client, ask.id, "allow", None);

    assert_eq!(late.expect_err("closed").code, code::ASK_CLOSED);
    assert!(!fixture.log_types(&patch).contains(&"Answered".to_string()));
}

#[test]
fn qa_an_answer_after_the_hook_went_away_is_refused_as_closed() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    fake_gated(&fixture, &release);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let hook = worker(&fixture, 1);
    let stream = or_panic(hook.stream.try_clone(), "clone");
    let _waiting = request_permission(hook);
    let ask = client.ask_of(&patch);
    or_panic(
        stream.shutdown(std::net::Shutdown::Both),
        "the hook goes away",
    );
    eventually("the ask leaves the queue", || {
        client.asks().is_empty().then_some(())
    });

    let late = answer_permission(&mut client, ask.id, "allow", None);

    assert_eq!(late.expect_err("closed").code, code::ASK_CLOSED);
    assert_eq!(answered_events(&fixture, &patch).len(), 1);
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_two_answers_racing_on_the_permission_ask_the_first_wins() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (client, patch, hook, ask) = waiting_for_permission(&fixture, &release);
    let (results, replies) = std::sync::mpsc::channel();
    let together = std::sync::Arc::new(std::sync::Barrier::new(2));
    for (mut caller, choice) in [(client, "allow"), (fixture.connect(), "deny")] {
        let (results, together) = (results.clone(), together.clone());
        thread::spawn(move || {
            together.wait();
            let _ = results.send((choice, answer_permission(&mut caller, ask.id, choice, None)));
        });
    }

    let mut answered: Vec<_> = (0..2)
        .map(|_| {
            replies
                .recv_timeout(Duration::from_secs(30))
                .expect("both answers are heard while the run is live")
        })
        .collect();

    answered.sort_by_key(|(_, result)| result.is_err());
    let (winner, won) = answered[0].clone();
    assert_eq!(won, Ok(()));
    let error = answered[1].1.clone().expect_err("one answer wins");
    assert_eq!(error.code, code::ASK_CLOSED, "{error:?}");
    let reply = hook_reply(hook).expect("a decision");
    assert_eq!(reply["hookSpecificOutput"]["decision"]["behavior"], winner);
    assert_eq!(answered_events(&fixture, &patch).len(), 1);
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_an_answer_with_an_action_is_refused_and_the_permission_ask_stays_open() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, patch, hook, ask) = waiting_for_permission(&fixture, &release);

    let refused = client.answer(ask.id, continue_on());

    assert!(refused.is_err(), "an action is not a permission answer");
    assert!(!hook.is_finished(), "the hook replied to a refused answer");
    assert_eq!(client.ask_of(&patch).id, ask.id);
    or_panic(
        answer_permission(&mut client, ask.id, "allow", None),
        "ask.answer",
    );
    let reply = hook_reply(hook).expect("a decision");
    assert_eq!(reply["hookSpecificOutput"]["decision"]["behavior"], "allow");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_a_choice_outside_allow_and_deny_is_refused_and_the_ask_stays_open() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, patch, hook, ask) = waiting_for_permission(&fixture, &release);

    let refused = answer_permission(&mut client, ask.id, "maybe", None);
    let free_text = client.answer_with(AskAnswer {
        ask: ask.id,
        choice: None,
        text: Some("sure, go on".to_string()),
        action: None,
        review: None,
        confirm: false,
    });

    let error = refused.expect_err("maybe is no choice");
    assert_ne!(error.code, code::ASK_CLOSED, "{error:?}");
    let error = free_text.expect_err("text alone is no choice");
    assert_ne!(error.code, code::ASK_CLOSED, "{error:?}");
    assert!(!hook.is_finished(), "the hook replied to a refused answer");
    assert_eq!(client.ask_of(&patch).id, ask.id);
    assert!(answered_events(&fixture, &patch).is_empty());
    or_panic(
        answer_permission(&mut client, ask.id, "deny", Some("no")),
        "ask.answer",
    );
    let reply = hook_reply(hook).expect("a decision");
    assert_eq!(reply["hookSpecificOutput"]["decision"]["behavior"], "deny");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_a_second_request_while_one_waits_gets_no_decision_and_the_first_still_waits() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, patch, first, ask) = waiting_for_permission(&fixture, &release);

    let second = request_permission(worker(&fixture, 1));

    assert_eq!(hook_reply(second), None);
    assert!(!first.is_finished(), "the first hook was let go");
    let open: Vec<_> = client
        .asks()
        .into_iter()
        .filter(|open| open.patch.to_string() == patch)
        .collect();
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].id, ask.id);
    or_panic(
        answer_permission(&mut client, ask.id, "allow", None),
        "ask.answer",
    );
    let reply = hook_reply(first).expect("a decision");
    assert_eq!(reply["hookSpecificOutput"]["decision"]["behavior"], "allow");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_pausing_with_a_permission_ask_open_closes_it_and_lets_the_hook_go() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, patch, hook, ask) = waiting_for_permission(&fixture, &release);

    let paused = or_panic(client.pause(&patch), "patch.pause");

    assert_eq!(paused.status, PatchStatus::Paused);
    assert_eq!(hook_reply(hook), None);
    eventually("the permission ask leaves the queue", || {
        client
            .asks()
            .iter()
            .all(|open| open.id != ask.id)
            .then_some(())
    });
    assert!(answered_events(&fixture, &patch).is_empty());
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_after_a_daemon_crash_the_old_permission_ask_is_closed() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let daemon = fixture.serve();
    let (client, patch, hook, ask) = waiting_for_permission(&fixture, &release);
    drop(client);
    drop(daemon);
    let _ = hook.join();

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    eventually("the old permission ask leaves the queue", || {
        client
            .asks()
            .iter()
            .all(|open| open.id != ask.id)
            .then_some(())
    });
    let late = answer_permission(&mut client, ask.id, "allow", None);
    assert_eq!(late.expect_err("closed").code, code::ASK_CLOSED);
    // The crash's own `next` ask is answered `continue` by Patchbay; the
    // dead permission ask is never answered.
    let permission = serde_json::json!(ask.id);
    assert!(
        answered_events(&fixture, &patch)
            .iter()
            .all(|event| event["ask"] != permission),
        "{:#?}",
        answered_events(&fixture, &patch)
    );
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_the_permission_ask_leaves_a_subscriber_s_queue_once_answered() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, _patch, hook, ask) = waiting_for_permission(&fixture, &release);
    let mut watcher = fixture.connect();
    watcher.initialize("test");
    or_panic(watcher.subscribe(vec![Topic::Asks]), "subscribe");

    or_panic(
        answer_permission(&mut client, ask.id, "allow", None),
        "ask.answer",
    );
    hook_reply(hook);

    let seen = watcher.asks_until(|asks| asks.iter().all(|open| open.id != ask.id));
    assert!(seen.iter().all(|open| open.id != ask.id), "{seen:?}");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_an_answer_to_the_permission_ask_of_a_paused_patch_is_refused_as_closed() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, patch, hook, ask) = waiting_for_permission(&fixture, &release);
    or_panic(client.pause(&patch), "patch.pause");
    assert_eq!(hook_reply(hook), None);

    let late = answer_permission(&mut client, ask.id, "allow", None);

    assert_eq!(late.expect_err("closed").code, code::ASK_CLOSED);
    assert!(answered_events(&fixture, &patch).is_empty());
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_a_pause_that_kills_the_hook_with_claude_records_no_answer() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let calls = fixture.root.join("calls");
    // As real Claude Code: SIGINT doesn't end it at once, and its
    // `patchbay hook` child is in its process group, so it dies first.
    fixture.fake(&format!(
        "trap 'touch {calls}/interrupted; sleep 1; exit 130' INT TERM\n{}\necho \"$PATCHBAY_TOKEN\" > {calls}/token-$n\n{}",
        Fixture::init_line(),
        until_exists(&release),
        calls = calls.display()
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let mut hook = worker(&fixture, 1);
    let params = RunHookParams::new(
        HarnessId::ClaudeCode,
        "permission-request",
        publish_request(),
    );
    let line = or_panic(
        pb_proto::to_line(&Line::Request(Request {
            id: RequestId::Number(99),
            method: Method::RunHook(params),
        })),
        "request line",
    );
    or_panic(writeln!(hook.stream, "{line}"), "write the hook");
    let ask = client.ask_of(&patch);
    assert_eq!(ask.kind, pb_core::AskKind::Permission);

    let pausing = {
        let mut pauser = fixture.connect();
        let patch = patch.clone();
        thread::spawn(move || pauser.pause(&patch))
    };
    eventually("claude got the pause's signal", || {
        calls.join("interrupted").exists().then_some(())
    });
    // The hook process dies with the group while claude is still exiting.
    drop(hook);
    let paused = or_panic(
        or_panic(pausing.join().map_err(|_| "panicked"), "the pause thread"),
        "patch.pause",
    );

    assert_eq!(paused.status, PatchStatus::Paused);
    assert!(
        answered_events(&fixture, &patch).is_empty(),
        "a pause is no deny: {:#?}",
        answered_events(&fixture, &patch)
    );
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_a_new_request_while_a_pause_ends_the_run_gets_no_decision_and_records_no_answer() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let calls = fixture.root.join("calls");
    let answered = fixture.root.join("answered");
    // As real Claude Code: SIGINT doesn't end it at once. It exits only once
    // the second request was answered, however slow the machine.
    fixture.fake(&format!(
        "trap 'touch {calls}/interrupted; {answered}; exit 130' INT TERM\n{}\necho \"$PATCHBAY_TOKEN\" > {calls}/token-$n\n{}",
        Fixture::init_line(),
        until_exists(&release),
        calls = calls.display(),
        answered = until_exists(&answered)
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let mut hook = worker(&fixture, 1);
    let params = RunHookParams::new(
        HarnessId::ClaudeCode,
        "permission-request",
        publish_request(),
    );
    let line = or_panic(
        pb_proto::to_line(&Line::Request(Request {
            id: RequestId::Number(99),
            method: Method::RunHook(params),
        })),
        "request line",
    );
    or_panic(writeln!(hook.stream, "{line}"), "write the hook");
    let ask = client.ask_of(&patch);
    assert_eq!(ask.kind, pb_core::AskKind::Permission);

    let pausing = {
        let mut pauser = fixture.connect();
        let patch = patch.clone();
        thread::spawn(move || pauser.pause(&patch))
    };
    eventually("claude got the pause's signal", || {
        calls.join("interrupted").exists().then_some(())
    });
    // The first hook dies with the group; a request comes in before claude exits.
    drop(hook);
    let again = request_permission(worker(&fixture, 1));
    assert_eq!(
        hook_reply(again),
        None,
        "a run being paused takes no new ask"
    );
    assert!(
        !pausing.is_finished(),
        "claude exited before the second request"
    );
    or_panic(fs::write(&answered, ""), "answered");
    let paused = or_panic(
        or_panic(pausing.join().map_err(|_| "panicked"), "the pause thread"),
        "patch.pause",
    );

    assert_eq!(paused.status, PatchStatus::Paused);
    assert!(
        answered_events(&fixture, &patch).is_empty(),
        "a pause is no deny: {:#?}",
        answered_events(&fixture, &patch)
    );
    eventually("no permission ask is left in the queue", || {
        client
            .asks()
            .iter()
            .all(|open| open.patch.to_string() != patch)
            .then_some(())
    });
    or_panic(fs::write(&release, ""), "release");
}

// #306: `patch.diff`.

/// `first` writes a.txt, `second` writes b.txt and fails, so a `next` ask opens.
fn writing_steps() -> String {
    "name = \"Two\"\nstart = \"first\"\n\n[[step]]\nid = \"first\"\nkind = \"shell\"\ncommand = \"echo one > a.txt\"\n\n[[step]]\nid = \"second\"\nkind = \"shell\"\ncommand = \"echo two > b.txt; exit 1\"\n\n[[edge]]\nfrom = \"first\"\nto = \"second\"\n".to_string()
}

fn changed(diff: &DiffView) -> Vec<&str> {
    diff.files.iter().map(|file| file.path.as_str()).collect()
}

#[test]
fn a_runs_diff_is_its_restore_point_to_the_next() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&writing_steps(), "check")),
        "patch.start",
    );
    client.ask_of(&patch);

    let diff = or_panic(client.diff(&patch, Some("p1/first#1")), "patch.diff");

    assert!(diff.recorded);
    assert_eq!(changed(&diff), ["a.txt"]);
    assert_eq!(diff.files[0].added, Some(1));
    assert!(diff.unified.contains("+one"), "{}", diff.unified);
    assert!(!diff.cut);
}

#[test]
fn the_newest_runs_diff_is_against_the_workdir() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&writing_steps(), "check")),
        "patch.start",
    );
    client.ask_of(&patch);

    let diff = or_panic(client.diff(&patch, Some("p1/second#1")), "patch.diff");

    assert_eq!(changed(&diff), ["b.txt"]);
    assert!(diff.unified.contains("+two"), "{}", diff.unified);
}

#[test]
fn the_phases_diff_spans_all_its_runs() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&writing_steps(), "check")),
        "patch.start",
    );
    client.ask_of(&patch);

    let diff = or_panic(client.diff(&patch, None), "patch.diff");

    assert_eq!(changed(&diff), ["a.txt", "b.txt"]);
}

#[test]
fn a_diff_past_the_cap_says_it_was_cut() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(
            &shell_flow("yes 'a line of text' | head -c 3000000 > big.txt"),
            "check",
        )),
        "patch.start",
    );
    client.ask_of(&patch);

    let diff = or_panic(client.diff(&patch, None), "patch.diff");

    assert!(diff.cut);
    assert_eq!(changed(&diff), ["big.txt"]);
    assert!(diff.unified.len() < 3_000_000, "{}", diff.unified.len());
}

/// The next open ask of `patch` other than `seen`.
fn next_ask(client: &mut Client, patch: &str, seen: AskId) -> AskView {
    eventually("the patch has a new ask", || {
        client
            .asks()
            .into_iter()
            .find(|ask| ask.patch.to_string() == patch && ask.id != seen)
    })
}

#[test]
fn a_run_rerun_from_start_keeps_its_own_diff() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo one > a.txt"), "check")),
        "patch.start",
    );
    let first = client.ask_of(&patch);
    or_panic(
        client.answer(first.id, AnswerAction::Rerun { from_start: true }),
        "ask.answer",
    );
    next_ask(&mut client, &patch, first.id);

    let diff = or_panic(client.diff(&patch, Some("p1/work#1")), "patch.diff");

    assert_eq!(changed(&diff), ["a.txt"]);
}

#[test]
fn a_run_with_no_restore_point_says_so() {
    let fixture = Fixture::new();
    // A file where the restore points' folder of refs goes: no point is taken.
    or_panic(
        fs::write(fixture.repo.join(".git/refs/patchbay"), ""),
        "refs stand-in",
    );
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo one > a.txt"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);

    let run = or_panic(client.diff(&patch, Some("p1/work#1")), "patch.diff");
    let phase = or_panic(client.diff(&patch, None), "patch.diff");

    for diff in [run, phase] {
        assert!(!diff.recorded);
        assert!(diff.files.is_empty(), "{:?}", diff.files);
        assert!(diff.unified.is_empty());
    }
}

#[test]
fn a_diff_of_an_unknown_patch_or_run_is_refused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);

    let run = client
        .diff(&patch, Some("p1/elsewhere#1"))
        .expect_err("an unknown run");
    let other = client
        .diff("00000000-0000-4000-8000-000000000000", None)
        .expect_err("an unknown patch");

    assert_eq!(run.code, code::INVALID_PARAMS, "{run:?}");
    assert_eq!(other.code, code::INVALID_PARAMS, "{other:?}");
}

#[test]
fn a_diff_of_a_patch_whose_workdir_is_gone_is_refused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo one > a.txt"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    let workdir = workdir_of(&fixture, &patch);
    or_panic(
        client.close(&patch, Resolution::Dropped, Cleanup::Delete, true),
        "patch.close",
    );
    eventually("the workdir is removed", || {
        (!Path::new(&workdir).exists()).then_some(())
    });

    let error = client.diff(&patch, None).expect_err("no workdir");

    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
    assert!(error.message.contains("workdir is gone"), "{error:?}");
}

// #402: unsubscribe.

#[test]
fn an_unsubscribed_topic_gets_no_more_events() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_printing_around(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "go")),
        "patch.start",
    );
    let terminal = terminal_of(&mut client, &patch);
    or_panic(
        watcher.subscribe_since(vec![Topic::Terminal(terminal), Topic::Asks], Some(0)),
        "subscribe",
    );
    let (reply, _) = watcher.unsubscribe(vec![Topic::Terminal(terminal)]);
    or_panic(reply, "unsubscribe");

    or_panic(fs::write(&release, ""), "release");
    client.ask_of(&patch);

    // The run wrote c and ended; the asks topic still flows, the terminal's is quiet.
    let mut topics = Vec::new();
    loop {
        let event = watcher.event();
        topics.push(event.topic.clone());
        if let EventBody::Asks(asks) = event.body
            && !asks.is_empty()
        {
            break;
        }
    }
    assert!(!topics.contains(&Topic::Terminal(terminal)), "{topics:?}");
}

#[test]
fn an_unsubscribed_patches_topic_gets_no_more_snapshots() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    or_panic(
        watcher.subscribe(vec![Topic::Patches, Topic::Asks]),
        "subscribe",
    );
    let (reply, _) = watcher.unsubscribe(vec![Topic::Patches]);
    or_panic(reply, "unsubscribe");

    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "later")),
        "patch.start",
    );

    // The patch was listed before it asked; only the asks topic tells.
    let mut topics = Vec::new();
    loop {
        let event = watcher.event();
        topics.push(event.topic.clone());
        if let EventBody::Asks(asks) = event.body
            && asks.iter().any(|ask| ask.patch.to_string() == patch)
        {
            break;
        }
    }
    assert!(!topics.contains(&Topic::Patches), "{topics:?}");
}

#[test]
fn unsubscribing_an_unknown_topic_is_a_no_op() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut watcher = fixture.connect();
    or_panic(watcher.subscribe(vec![Topic::Asks]), "subscribe");
    watcher.asks_until(|_| true);

    let (reply, _) = watcher.unsubscribe(vec![
        Topic::Terminal(TerminalId::from_uuid(Uuid::new_v4())),
        Topic::Patch(PatchId::from_uuid(Uuid::new_v4())),
        Topic::Patches,
    ]);

    or_panic(reply, "unsubscribe");
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "later")),
        "patch.start",
    );
    let asks = watcher.asks_until(|asks| !asks.is_empty());
    assert_eq!(asks[0].patch.to_string(), patch);
}

#[test]
fn an_unsubscribed_patch_topic_gets_no_more_views() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patches = start_waiting(&fixture, &mut client, 2);
    let mut watcher = fixture.connect();
    let (a, b) = (patch_id(&patches[0]), patch_id(&patches[1]));
    or_panic(
        watcher.subscribe(vec![Topic::Patch(a), Topic::Patch(b)]),
        "subscribe",
    );
    // The two snapshots come in either order.
    let mut snapshots = HashSet::new();
    while snapshots.len() < 2 {
        snapshots.insert(watcher.view_until(|_| true).summary.id);
    }
    let (reply, _) = watcher.unsubscribe(vec![Topic::Patch(a)]);
    or_panic(reply, "unsubscribe");

    for patch in &patches {
        let ask = client.ask_of(patch);
        or_panic(client.answer(ask.id, continue_on()), "ask.answer");
    }

    let mut seen = Vec::new();
    loop {
        let Event { topic, body } = watcher.event();
        seen.push(topic);
        if let EventBody::Patch(view) = body
            && view.summary.id == b
            && view.steps[0].runs.len() == 2
        {
            break;
        }
    }
    assert!(!seen.contains(&Topic::Patch(a)), "{seen:?}");
}

/// A shell step that pushes with no review: valid, with one warning.
const PUSHES: &str = "name = \"Push\"\nstart = \"push\"\n\n[[step]]\nid = \"push\"\nkind = \"shell\"\ncommand = \"git push\"\n";

#[test]
fn workflow_list_returns_the_repos_workflows() {
    let fixture = Fixture::new();
    // Written out of order: the list is by id.
    let b = workflow_in(&fixture.repo, "b.toml", PUSHES);
    let a = workflow_in(&fixture.repo, "a.toml", AGENT);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let workflows = or_panic(client.workflows(&fixture.repo), "workflow.list");

    let ids: Vec<&str> = workflows.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
    for (entry, (path, text, name)) in workflows
        .iter()
        .zip([(a, AGENT, "Work"), (b, PUSHES, "Push")])
    {
        assert_eq!(entry.source.path, path.display().to_string());
        assert_eq!(entry.source.text, text);
        assert_eq!(entry.name.as_deref(), Some(name));
        assert_eq!(entry.error, None);
    }
    assert_eq!(workflows[0].warnings, Vec::<String>::new());
    let [warning] = workflows[1].warnings.as_slice() else {
        panic!("one warning: {:?}", workflows[1].warnings);
    };
    assert!(
        warning.starts_with("warning ShipWithoutReview (push): "),
        "{warning}"
    );
}

#[test]
fn a_workflow_that_does_not_parse_is_listed_with_its_error() {
    let fixture = Fixture::new();
    let garbled = "name = ";
    let startless = "name = \"Startless\"\nstart = \"gone\"\n";
    workflow_in(&fixture.repo, "bad.toml", garbled);
    workflow_in(&fixture.repo, "invalid.toml", startless);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let workflows = or_panic(client.workflows(&fixture.repo), "workflow.list");

    let ids: Vec<&str> = workflows.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(ids, ["bad", "invalid"]);
    for (entry, text) in workflows.iter().zip([garbled, startless]) {
        assert_eq!(entry.name, None);
        assert_eq!(entry.source.text, text);
        let error = entry.error.as_deref().unwrap_or_default();
        assert!(error.contains(&format!("{}.toml: ", entry.id)), "{error}");
    }
    let invalid = workflows[1].error.as_deref().unwrap_or_default();
    assert!(invalid.contains("error MissingStart"), "{invalid}");
}

#[test]
fn an_unknown_repo_is_refused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let file = fixture.repo.join("file");
    let plain = fixture.root.join("plain");
    or_panic(fs::write(&file, ""), "a file");
    or_panic(fs::create_dir(&plain), "plain dir");

    // The daemon runs in the repo, so `.` would be found there: it must not be.
    let paths = [
        fixture.root.join("nowhere"),
        file,
        plain,
        PathBuf::from("."),
    ];

    for path in paths {
        let error = client.workflows(&path).expect_err("not a repo");

        assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
        assert!(error.message.starts_with("repo "), "{}", error.message);
    }
}

#[test]
fn a_repo_without_workflows_lists_none() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let workflows = or_panic(client.workflows(&fixture.repo), "workflow.list");

    assert_eq!(workflows, []);
}

#[test]
fn a_subfolder_lists_the_repos_workflows() {
    let fixture = Fixture::new();
    let path = workflow_in(&fixture.repo, "a.toml", AGENT);
    let subfolder = fixture.repo.join("src/deep");
    or_panic(fs::create_dir_all(&subfolder), "subfolder");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let workflows = or_panic(client.workflows(&subfolder), "workflow.list");

    let paths: Vec<&str> = workflows.iter().map(|e| e.source.path.as_str()).collect();
    assert_eq!(paths, [path.display().to_string()]);
}

#[test]
fn only_toml_files_are_listed() {
    let fixture = Fixture::new();
    workflow_in(&fixture.repo, "a.toml", AGENT);
    workflow_in(&fixture.repo, "README.md", "# Workflows\n");
    let folder = fixture.repo.join(".patchbay/workflows");
    for subfolder in ["old", "folder.toml"] {
        or_panic(fs::create_dir(folder.join(subfolder)), "subfolder");
    }
    or_panic(fs::write(folder.join("old/b.toml"), AGENT), "nested file");
    // A FIFO would block the read, and the connection with it.
    let fifo = or_panic(
        Command::new("mkfifo")
            .arg(folder.join("pipe.toml"))
            .status(),
        "mkfifo",
    );
    assert!(fifo.success(), "mkfifo: {fifo}");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let workflows = or_panic(client.workflows(&fixture.repo), "workflow.list");

    let ids: Vec<&str> = workflows.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(ids, ["a"]);
}

#[test]
fn a_listed_workflow_starts_through_patch_start() {
    let fixture = Fixture::new();
    workflow_in(&fixture.repo, "two.toml", &two_steps());
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let workflows = or_panic(client.workflows(&fixture.repo), "workflow.list");
    let [entry] = workflows.as_slice() else {
        panic!("one entry: {workflows:?}");
    };

    let start = PatchStart {
        workflow: Some(entry.source.clone()),
        ..fixture.start_params("", "check")
    };
    let patch = or_panic(client.start(start), "patch.start");

    let view = or_panic(client.get(&patch), "patch.get");
    let steps: Vec<&str> = view.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(steps, ["first", "second"]);
}

#[test]
fn a_workflow_file_that_cannot_be_read_is_listed_with_its_error() {
    let fixture = Fixture::new();
    let path = workflow_in(&fixture.repo, "locked.toml", AGENT);
    or_panic(
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)),
        "chmod",
    );
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let workflows = or_panic(client.workflows(&fixture.repo), "workflow.list");

    let [entry] = workflows.as_slice() else {
        panic!("one entry: {workflows:?}");
    };
    assert_eq!(
        (entry.id.as_str(), entry.source.text.as_str()),
        ("locked", "")
    );
    let error = entry.error.as_deref().unwrap_or_default();
    assert!(error.starts_with("couldn't read "), "{error}");
}

// Question asks, and a permission answered in the terminal (#409).

const QUESTION: &str = include_str!(
    "../../pb-harness/tests/fixtures/claude-code/2.1.296/hook-pre-tool-use-ask-user-question.json"
);
const QUESTION_REPLY: &str = include_str!(
    "../../pb-harness/tests/fixtures/claude-code/2.1.296/reply-pre-tool-use-ask-user-question-answers.json"
);
const COLOR: &str = "Which color do you prefer?";

fn question_request() -> Value {
    or_panic(serde_json::from_str(QUESTION), "the question fixture")
}

/// Two questions in one call, the second a multi-select.
fn two_questions() -> Value {
    let mut request = question_request();
    let mut second = request["tool_input"]["questions"][0].clone();
    second["question"] = Value::from("Which sizes?");
    second["header"] = Value::from("Size");
    second["multiSelect"] = Value::from(true);
    second["options"] = serde_json::json!([{"label": "S"}, {"label": "M"}]);
    or_panic(
        request["tool_input"]["questions"]
            .as_array_mut()
            .ok_or("no questions"),
        "the fixture",
    )
    .push(second);
    request
}

/// `event` on `hook`'s connection, waiting on a thread.
fn waiting_hook(
    mut hook: Client,
    event: &'static str,
    payload: Value,
) -> thread::JoinHandle<HookReply> {
    thread::spawn(move || hook.hook_with(event, payload))
}

/// A live gated run with `payload`'s first question waiting.
fn waiting_for_answer(
    fixture: &Fixture,
    release: &Path,
    payload: Value,
) -> (Client, String, thread::JoinHandle<HookReply>, AskView) {
    fake_gated(fixture, release);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let hook = waiting_hook(worker(fixture, 1), "question", payload);
    let ask = client.ask_of(&patch);
    (client, patch, hook, ask)
}

fn answer_question(
    client: &mut Client,
    ask: AskId,
    choice: Option<&str>,
    text: Option<&str>,
) -> Result<(), RpcError> {
    client.answer_with(AskAnswer {
        ask,
        choice: choice.map(str::to_string),
        text: text.map(str::to_string),
        action: None,
        review: None,
        confirm: false,
    })
}

fn answers_of(reply: Option<Value>) -> Value {
    let Some(reply) = reply else {
        panic!("a reply");
    };
    reply["hookSpecificOutput"]["updatedInput"]["answers"].clone()
}

/// The next ask in the queue that isn't `before`.
fn ask_after(client: &mut Client, before: AskId) -> AskView {
    eventually("the next ask", || {
        client.asks().into_iter().find(|open| open.id != before)
    })
}

#[test]
fn a_question_opens_a_question_ask_with_its_choices() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();

    let (_client, _patch, hook, ask) = waiting_for_answer(&fixture, &release, question_request());

    assert_eq!(ask.kind, pb_core::AskKind::Question);
    assert_eq!(
        ask.text.as_deref(),
        Some(
            "Color: Which color do you prefer?\n\
             Red: Save Red as your answer in color.txt\n\
             Blue: Save Blue as your answer in color.txt"
        )
    );
    assert_eq!(ask.choices, ["Red", "Blue"]);
    assert!(!hook.is_finished(), "the hook replied before an answer");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn answering_a_question_ask_replies_with_the_answers() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, _patch, hook, ask) =
        waiting_for_answer(&fixture, &release, question_request());

    or_panic(
        answer_question(&mut client, ask.id, Some("Blue"), None),
        "ask.answer",
    );

    let expected: Value = or_panic(serde_json::from_str(QUESTION_REPLY), "the reply fixture");
    assert_eq!(hook_reply(hook), Some(expected));
    assert!(client.asks().is_empty());
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_text_answer_to_a_question_goes_in_as_its_text() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, _patch, hook, ask) =
        waiting_for_answer(&fixture, &release, question_request());

    or_panic(
        answer_question(&mut client, ask.id, None, Some("Green, please")),
        "ask.answer",
    );

    assert_eq!(
        answers_of(hook_reply(hook)),
        serde_json::json!({COLOR: "Green, please"})
    );
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_choice_with_a_note_reaches_claude_whole() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, _patch, hook, ask) =
        waiting_for_answer(&fixture, &release, question_request());

    or_panic(
        answer_question(&mut client, ask.id, Some("Blue"), Some("a dark one")),
        "ask.answer",
    );

    assert_eq!(
        answers_of(hook_reply(hook)),
        serde_json::json!({COLOR: "Blue\na dark one"})
    );
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn several_questions_open_one_ask_after_another() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, _patch, hook, first) = waiting_for_answer(&fixture, &release, two_questions());
    assert_eq!(client.asks().len(), 1);

    or_panic(
        answer_question(&mut client, first.id, Some("Red"), None),
        "ask.answer",
    );
    let second = ask_after(&mut client, first.id);
    assert_eq!(second.choices, ["S", "M"]);
    assert!(!hook.is_finished(), "one question is still open");
    or_panic(
        answer_question(&mut client, second.id, Some("M"), None),
        "ask.answer",
    );

    assert_eq!(
        answers_of(hook_reply(hook)),
        serde_json::json!({COLOR: "Red", "Which sizes?": "M"})
    );
    assert!(client.asks().is_empty());
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_multi_select_question_takes_its_text() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let mut request = two_questions();
    or_panic(
        request["tool_input"]["questions"]
            .as_array_mut()
            .ok_or("no questions"),
        "the fixture",
    )
    .remove(0);
    let (mut client, _patch, hook, ask) = waiting_for_answer(&fixture, &release, request);
    assert_eq!(ask.choices, ["S", "M"]);

    or_panic(
        answer_question(&mut client, ask.id, None, Some("S, M")),
        "ask.answer",
    );

    assert_eq!(
        answers_of(hook_reply(hook)),
        serde_json::json!({"Which sizes?": "S, M"})
    );
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_question_hook_that_goes_away_closes_its_ask() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    fake_gated(&fixture, &release);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let hook = worker(&fixture, 1);
    let stream = or_panic(hook.stream.try_clone(), "clone");
    let _waiting = waiting_hook(hook, "question", question_request());
    client.ask_of(&patch);

    or_panic(
        stream.shutdown(std::net::Shutdown::Both),
        "the hook goes away",
    );

    eventually("the ask leaves the queue", || {
        client.asks().is_empty().then_some(())
    });
    let answered = answered_events(&fixture, &patch);
    assert_eq!(answered.len(), 1, "{answered:#?}");
    assert!(answered[0]["choice"].is_null(), "{answered:#?}");
    assert!(answered[0]["text"].is_null(), "{answered:#?}");
    assert_eq!(answered[0]["by"]["kind"], "patchbay");
    assert_eq!(answered[0]["via"], "harness");
    or_panic(fs::write(&release, ""), "release");
}

/// `PostToolUse` of the `cargo publish` that `publish_request` asks about.
fn publish_ran() -> Value {
    serde_json::json!({
        "session_id": SESSION,
        "tool_name": "Bash",
        "tool_input": {"command": "cargo publish"},
        "tool_response": {"stdout": ""},
    })
}

/// A permission ask held, then `event` saying its tool ran.
fn yes_in_the_terminal(event: &str) {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, patch, hook, _ask) = waiting_for_permission(&fixture, &release);

    let ran = worker(&fixture, 1).hook_with(event, publish_ran());

    assert_eq!(or_panic(ran, "the tool hook"), None);
    assert_eq!(hook_reply(hook), None, "the held hook prints nothing");
    assert!(client.asks().is_empty());
    let answered = answered_events(&fixture, &patch);
    assert_eq!(answered.len(), 1, "{answered:#?}");
    assert_eq!(answered[0]["choice"], "allow");
    assert_eq!(answered[0]["by"]["kind"], "person");
    assert_eq!(answered[0]["via"], "terminal");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_yes_in_the_terminal_closes_the_permission_ask() {
    yes_in_the_terminal("post-tool-use");
}

#[test]
fn a_failed_tool_after_a_terminal_yes_closes_the_permission_ask_too() {
    yes_in_the_terminal("post-tool-use-failure");
}

#[test]
fn a_queue_answer_after_a_terminal_yes_is_rejected() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, _patch, _hook, ask) = waiting_for_permission(&fixture, &release);
    or_panic(
        worker(&fixture, 1).hook_with("post-tool-use", publish_ran()),
        "post-tool-use",
    );

    let late = answer_permission(&mut client, ask.id, "deny", None);

    assert_eq!(late.expect_err("closed").code, code::ASK_CLOSED);
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_terminal_yes_after_a_blocked_stop_answers_the_ask_and_leaves_the_run_whole() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (_client, patch, hook, _ask) = waiting_for_permission(&fixture, &release);
    let blocked = or_panic(worker(&fixture, 1).hook("stop"), "run.hook stop");
    assert_eq!(blocked.expect("a block")["decision"], "block");

    let ran = worker(&fixture, 1).hook_with("post-tool-use", publish_ran());

    assert_eq!(or_panic(ran, "the tool hook"), None);
    assert_eq!(hook_reply(hook), None, "the held hook goes");
    // A blocked stop ends no run, so the ask was still open (#454).
    let answered = answered_events(&fixture, &patch);
    assert_eq!(answered.len(), 1, "{answered:#?}");
    assert_eq!(answered[0]["choice"], "allow");
    assert_eq!(answered[0]["via"], "terminal");
    or_panic(fs::write(&release, ""), "release");
    let ended = eventually("the run ends", || {
        let log = fixture.log(&patch);
        log.iter()
            .any(|event| event["type"] == "RunDone")
            .then_some(log)
    });
    assert!(
        ended
            .iter()
            .filter(|event| event["type"] == "AskOpened")
            .all(|ask| ask["why"]["kind"] != "failed"),
        "the run failed: {ended:#?}"
    );
}

#[test]
fn a_post_tool_use_for_another_tool_leaves_the_permission_ask_open() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, patch, hook, ask) = waiting_for_permission(&fixture, &release);
    let mut other_input = publish_ran();
    other_input["tool_input"] = serde_json::json!({"command": "ls"});
    let mut other_tool = publish_ran();
    other_tool["tool_name"] = Value::from("Read");

    for payload in [other_input, other_tool] {
        or_panic(
            worker(&fixture, 1).hook_with("post-tool-use", payload),
            "post-tool-use",
        );
    }

    assert_eq!(client.ask_of(&patch).id, ask.id);
    assert!(!hook.is_finished());
    assert!(answered_events(&fixture, &patch).is_empty());
    or_panic(fs::write(&release, ""), "release");
}

// `patch.interrupt` (#410).

#[test]
fn an_interrupt_on_a_run_that_is_not_live_is_refused() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "done")),
        "patch.start",
    );
    client.ask_of(&patch);
    let log = fixture.log_types(&patch);

    let named = client.interrupt(&patch, Some("p1/work#1"));
    let any = client.interrupt(&patch, None);

    for refused in [named, any] {
        let error = refused.expect_err("no live run");
        assert_eq!(error.code, pb_proto::code::RUN_NOT_LIVE, "{error:?}");
        assert!(
            matches!(error.data, Some(pb_proto::ErrorData::RunNotLive { .. })),
            "{error:?}"
        );
    }
    assert_eq!(fixture.log_types(&patch), log, "nothing is recorded");
}

/// A fake `claude` that runs `first`, then waits for a signal and notes it.
/// As `claude -p` 2.1.335 does, it exits 0 on SIGINT.
fn fake_until_interrupted(fixture: &Fixture, first: &str) {
    let calls = fixture.root.join("calls");
    let never = fixture.root.join("never");
    fixture.fake(&format!(
        "{}\n{first}\ntrap 'echo INT > {calls}/signal-$n; exit 0' INT\ntrap 'echo TERM > {calls}/signal-$n; exit 1' TERM\ntouch {calls}/ready\n{}",
        Fixture::init_line(),
        until_exists(&never),
        calls = calls.display()
    ));
}

/// Interrupts the patch `start` opens once its `claude` waits. Its run must be
/// exited, with the `exited` ask, and no other run spawned.
fn interrupted_run_is_exited(fixture: &Fixture, start: PatchStart) {
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(start), "patch.start");
    let ready = fixture.root.join("calls/ready");
    eventually("claude waits", || ready.exists().then_some(()));

    or_panic(client.interrupt(&patch, None), "patch.interrupt");

    assert_eq!(noted(fixture, "signal", 1), "INT");
    eventually("the run ends", || {
        let types = fixture.log_types(&patch);
        types
            .iter()
            .any(|t| t == "RunExited" || t == "RunDone")
            .then_some(())
    });
    client.ask_of(&patch);
    let types = fixture.log_types(&patch);
    let interrupted = types.iter().position(|t| t == "Interrupted");
    let exited = types.iter().position(|t| t == "RunExited");
    assert!(interrupted.is_some() && interrupted < exited, "{types:?}");
    assert!(!types.contains(&"RunDone".to_string()), "{types:?}");
    assert_eq!(types.iter().filter(|t| *t == "RunSpawned").count(), 1);
    assert_eq!(fixture.ask_kinds(&patch), ["exited"]);
}

#[test]
fn a_headless_run_is_interrupted_with_sigint() {
    let fixture = Fixture::new();
    fake_until_interrupted(&fixture, "");

    interrupted_run_is_exited(&fixture, fixture.start_params(AGENT, "gate"));
}

#[test]
fn an_interrupted_headless_run_with_a_handoff_never_routes() {
    let fixture = Fixture::new();
    fake_until_interrupted(
        &fixture,
        "mkdir -p \"$(dirname \"$PATCHBAY_HANDOFF\")\"\nprintf '## Summary\\nDone.\\n' > \"$PATCHBAY_HANDOFF\"",
    );
    let two = format!(
        "{AGENT}\n[[step]]\nid = \"next\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\n\n[[edge]]\nfrom = \"work\"\nto = \"next\"\non = \"success\"\n"
    );

    interrupted_run_is_exited(&fixture, fixture.start_params(&two, "two"));
}

#[test]
fn an_interrupted_session_gets_esc_and_is_not_done() {
    let fixture = Fixture::new();
    let calls = fixture.root.join("calls");
    let release = fixture.root.join("release");
    fixture.conductor(&format!(
        "submits talk\nstty raw -echo\ntouch {calls}/ready\necho \"$(dd bs=1 count=1 2>/dev/null | od -An -tx1)\" > {calls}/key-1\n{}",
        until_exists(&release),
        calls = calls.display()
    ));
    fixture.fake("exit 127");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("talk")), "patch.start");
    eventually("claude waits", || {
        calls.join("ready").exists().then_some(())
    });
    // The launch carries the brief, so `claude` can be up before the run is live.
    turn_is_live(&mut client, &patch);

    or_panic(client.interrupt(&patch, None), "patch.interrupt");

    assert_eq!(noted(&fixture, "key", 1).trim(), "1b");
    let types = fixture.log_types(&patch);
    assert!(!types.contains(&"RunDone".to_string()), "{types:?}");
    assert!(!types.contains(&"RunExited".to_string()), "{types:?}");
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn an_interrupt_closes_a_headless_runs_permission_ask_via_the_client() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let (mut client, patch, hook, _ask) = waiting_for_permission(&fixture, &release);

    or_panic(client.interrupt(&patch, None), "patch.interrupt");

    assert_eq!(hook_reply(hook), None, "the hook prints nothing");
    let log = fixture.log(&patch);
    let answered: Vec<&Value> = log.iter().filter(|e| e["type"] == "Answered").collect();
    assert_eq!(answered.len(), 1, "{log:?}");
    assert_eq!(answered[0]["choice"], "deny");
    assert_eq!(answered[0]["by"]["kind"], "person");
    assert_eq!(answered[0]["via"], "cli");
}

#[test]
fn a_shell_run_has_no_turn_to_interrupt() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let shell = format!(
        "name = \"Shell\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = '''{}'''\n",
        until_exists(&release)
    );
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell, "shell")),
        "patch.start",
    );
    eventually("the shell step runs", || {
        let view = or_panic(client.get(&patch), "patch.get");
        let mut runs = view.steps.iter().flat_map(|step| &step.runs);
        runs.any(|run| run.state == pb_proto::RunState::Live)
            .then_some(())
    });

    let error = client.interrupt(&patch, None).expect_err("no turn");

    assert_eq!(error.code, pb_proto::code::INVALID_PARAMS, "{error:?}");
    assert!(error.message.contains("pause"), "{}", error.message);
    assert!(
        !fixture
            .log_types(&patch)
            .contains(&"Interrupted".to_string())
    );
    or_panic(fs::write(&release, ""), "release");
}

// Patch terminals (#440, D54): shell tabs over `terminal.open`.

impl Client {
    fn open_terminal(
        &mut self,
        patch: PatchId,
        kind: TerminalKind,
    ) -> Result<TerminalId, RpcError> {
        match self.call(Method::TerminalOpen(TerminalOpen::new(patch, kind))) {
            Line::Response(response) => Ok(or_panic(
                response.result_as::<TerminalOpenedResult>(),
                "TerminalOpenedResult",
            )
            .terminal),
            Line::Error(error) => Err(error.error),
            other => panic!("terminal.open: {other:?}"),
        }
    }

    fn shell_tab(&mut self, patch: &str) -> TerminalId {
        or_panic(
            self.open_terminal(patch_id(patch), TerminalKind::Shell),
            "terminal.open",
        )
    }

    fn empty(&mut self, method: Method) -> Result<(), RpcError> {
        match self.call(method) {
            Line::Response(_) => Ok(()),
            Line::Error(error) => Err(error.error),
            other => panic!("unexpected: {other:?}"),
        }
    }

    fn close_terminal(&mut self, terminal: TerminalId) -> Result<(), RpcError> {
        self.empty(Method::TerminalClose(TerminalClose::new(terminal)))
    }

    fn input(&mut self, terminal: TerminalId, text: &str) -> Result<(), RpcError> {
        let bytes = base64::engine::general_purpose::STANDARD.encode(text);
        self.empty(Method::TerminalInput(TerminalInput::new(terminal, bytes)))
    }
}

/// Every frame of `terminal` from the first, on a connection of its own,
/// until `wanted` accepts the text shown so far.
fn frames_until(
    fixture: &Fixture,
    terminal: TerminalId,
    wanted: impl Fn(&str, &pb_proto::Frame) -> bool,
) -> Vec<pb_proto::Frame> {
    let mut client = fixture.connect();
    or_panic(
        client.subscribe_since(vec![Topic::Terminal(terminal)], Some(0)),
        "subscribe",
    );
    let mut text = String::new();
    let mut frames = Vec::new();
    loop {
        let EventBody::Terminal(frame) = client.event().body else {
            continue;
        };
        text.push_str(&shown(&frame));
        let done = wanted(&text, &frame);
        frames.push(frame);
        if done {
            return frames;
        }
    }
}

fn screen_with(fixture: &Fixture, terminal: TerminalId, marker: &str) -> String {
    frames_until(fixture, terminal, |text, _| text.contains(marker))
        .iter()
        .map(shown)
        .collect()
}

/// The pid of the shell in `terminal`.
fn shell_pid(fixture: &Fixture, client: &mut Client, terminal: TerminalId) -> String {
    or_panic(client.input(terminal, "echo pid=$$=\n"), "terminal.input");
    let number = |text: &str| {
        text.split("pid=")
            .filter_map(|rest| rest.split_once('=').map(|(pid, _)| pid))
            .find(|pid| !pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit()))
            .map(str::to_string)
    };
    let frames = frames_until(fixture, terminal, |text, _| number(text).is_some());
    let text: String = frames.iter().map(shown).collect();
    number(&text).unwrap_or_default()
}

/// A patch whose one run ended with `fail`, so it waits on its `next` ask.
fn waiting_patch(fixture: &Fixture, client: &mut Client) -> String {
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "fix it")),
        "patch.start",
    );
    client.ask_of(&patch);
    patch
}

fn recording_of(fixture: &Fixture, terminal: TerminalId) -> Vec<RecordingLine> {
    let path = fixture
        .home
        .join("recordings")
        .join(format!("{terminal}.pbrec"));
    or_panic(fs::read_to_string(path), "the recording")
        .lines()
        .map(|line| or_panic(serde_json::from_str(line), "a recording line"))
        .collect()
}

fn events_of(fixture: &Fixture, patch: &str, kind: &str) -> usize {
    fixture
        .log_types(patch)
        .iter()
        .filter(|found| *found == kind)
        .count()
}

fn recorded_closed(fixture: &Fixture, patch: &str) {
    eventually("the shell tab is recorded closed", || {
        let closed = events_named(fixture, patch, "TerminalClosed");
        let tabs = shell_tabs_opened(fixture, patch);
        (!tabs.is_empty()
            && tabs
                .iter()
                .all(|tab| closed.iter().any(|event| event["terminal"] == *tab)))
        .then_some(())
    });
}

/// The terminals the patch's shell tabs were opened in.
fn shell_tabs_opened(fixture: &Fixture, patch: &str) -> Vec<Value> {
    events_named(fixture, patch, "TerminalOpened")
        .into_iter()
        .filter(|event| event["kind"] == "shell")
        .map(|event| event["terminal"].clone())
        .collect()
}

#[test]
fn terminal_open_spawns_the_login_shell_in_the_workdir() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_waiting_for(&fixture, &release);
    // The host's shell is not the test's: this one is `/bin/sh` that says
    // which arguments it got, so the tab shows whether `-l` made it a login
    // shell. Each start sets it anew, so the login environment's read
    // (`-l -i -c ...`) doesn't leak into the tab's.
    let shell = fixture.root.join("login-shell");
    or_panic(
        program::write(
            &shell,
            "#!/bin/sh\nPB_SHELL_ARGS=\"$*\"\nexport PB_SHELL_ARGS\nexec /bin/sh \"$@\"\n",
        ),
        "login shell",
    );
    let _daemon = fixture.serve_with(&[("SHELL", shell.as_path())]);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "fix it")),
        "patch.start",
    );
    // A run is live: the shell tab opens beside it, not after it.
    eventually("the run is live", || {
        fixture
            .log_types(&patch)
            .contains(&"SessionBound".to_string())
            .then_some(())
    });
    let workdir = client.listed(&patch).workdir;

    let terminal = client.shell_tab(&patch);

    or_panic(
        client.input(
            terminal,
            "echo \"in=$(pwd -P)\" ar''gs=\"[$PB_SHELL_ARGS]\"\n",
        ),
        "terminal.input",
    );
    let screen = screen_with(&fixture, terminal, &format!("in={workdir} args="));
    assert!(
        screen.contains(&format!("in={workdir} args=[-l]")),
        "{screen}"
    );
    assert_eq!(shell_tabs_opened(&fixture, &patch).len(), 1);
    assert!(!fixture.log_types(&patch).contains(&"RunDone".to_string()));
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_shell_tab_opened_right_after_the_start_still_lets_the_patch_run() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_waiting_for(&fixture, &release);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "fix it")),
        "patch.start",
    );

    // Before the new actor's first loop: it may open the tab or refuse it
    // (no workdir yet), but it must still carry the patch.
    let _ = client.open_terminal(patch_id(&patch), TerminalKind::Shell);

    eventually("the run is live", || {
        fixture
            .log_types(&patch)
            .contains(&"SessionBound".to_string())
            .then_some(())
    });
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_shell_tab_opens_while_a_shell_step_runs() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow(&until_exists(&release)), "wait")),
        "patch.start",
    );
    eventually("the step is running", || {
        fixture
            .log_types(&patch)
            .contains(&"TerminalStarted".to_string())
            .then_some(())
    });

    let terminal = client.shell_tab(&patch);

    or_panic(client.input(terminal, "echo mar''ker\n"), "terminal.input");
    screen_with(&fixture, terminal, "marker");
    assert!(!fixture.log_types(&patch).contains(&"RunDone".to_string()));
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_shell_tab_has_no_run_token() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve_with(&[
        ("PATCHBAY_TOKEN", Path::new("a-token")),
        ("PATCHBAY_RUN", Path::new("p1/work#1")),
    ]);
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    let terminal = client.shell_tab(&patch);

    or_panic(
        client.input(terminal, "env; echo en''d\n"),
        "terminal.input",
    );

    let screen = screen_with(&fixture, terminal, "\nend");
    assert!(screen.contains("PATCHBAY_HOME="), "{screen}");
    assert!(!screen.contains("PATCHBAY_TOKEN="), "{screen}");
    assert!(!screen.contains("PATCHBAY_RUN="), "{screen}");
}

#[test]
fn a_shell_tab_takes_input_and_resize() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    let terminal = client.shell_tab(&patch);
    or_panic(client.input(terminal, "stty size\n"), "terminal.input");
    screen_with(&fixture, terminal, "24 80");

    or_panic(
        client.empty(Method::TerminalResize(TerminalResize::new(
            terminal, 30, 100,
        ))),
        "terminal.resize",
    );
    or_panic(client.input(terminal, "stty size\n"), "terminal.input");

    screen_with(&fixture, terminal, "30 100");
}

#[test]
fn a_shell_tab_is_recorded_and_replays_from_since_zero() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    let terminal = client.shell_tab(&patch);
    or_panic(client.input(terminal, "echo mar''ker\n"), "terminal.input");
    screen_with(&fixture, terminal, "marker");

    let replayed = frames_until(&fixture, terminal, |text, _| text.contains("marker"));

    assert_eq!(replayed[0].seq, 1);
    assert!(!recording_of(&fixture, terminal).is_empty());
}

#[test]
fn terminal_close_kills_the_shell_and_records_it() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    let terminal = client.shell_tab(&patch);
    let pid = shell_pid(&fixture, &mut client, terminal);

    or_panic(client.close_terminal(terminal), "terminal.close");

    assert_eq!(events_of(&fixture, &patch, "TerminalClosed"), 1);
    eventually("the shell is gone", || (!alive(&pid)).then_some(()));
    let frames = frames_until(&fixture, terminal, |_, frame| {
        matches!(frame.kind, Some(pb_proto::FrameKind::Exit { .. }))
    });
    assert!(!frames.iter().any(is_done), "{frames:?}");
    let again = client.close_terminal(terminal).expect_err("closed");
    assert_eq!(again.code, code::TERMINAL_ENDED);
}

#[test]
fn a_shell_that_exits_on_its_own_is_recorded_closed() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    let terminal = client.shell_tab(&patch);

    or_panic(client.input(terminal, "exit 3\n"), "terminal.input");

    recorded_closed(&fixture, &patch);
    let lines = recording_of(&fixture, terminal);
    assert_eq!(
        lines.last().and_then(|line| line.frame.kind.clone()),
        Some(pb_proto::FrameKind::Exit {
            code: Some(3),
            signal: None
        })
    );
}

#[test]
fn closing_the_patch_kills_its_shell_tabs() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    let terminal = client.shell_tab(&patch);
    let pid = shell_pid(&fixture, &mut client, terminal);

    or_panic(
        client.close(&patch, Resolution::Dropped, Cleanup::Keep, false),
        "patch.close",
    );

    let types = fixture.log_types(&patch);
    let at = |kind: &str| types.iter().position(|found| found == kind);
    assert!(at("TerminalClosed") < at("PatchClosed"), "{types:?}");
    assert!(at("TerminalClosed").is_some(), "{types:?}");
    eventually("the shell is gone", || (!alive(&pid)).then_some(()));
}

#[test]
fn a_shell_tab_outlives_its_client() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    let terminal = client.shell_tab(&patch);
    drop(client);

    let mut next = fixture.connect();
    or_panic(next.input(terminal, "echo mar''ker\n"), "terminal.input");

    screen_with(&fixture, terminal, "marker");
    assert_eq!(events_of(&fixture, &patch, "TerminalClosed"), 0);
}

#[test]
fn a_daemon_restart_records_open_shell_tabs_closed() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    client.shell_tab(&patch);
    drop(daemon);

    let _daemon = fixture.serve();

    recorded_closed(&fixture, &patch);
}

#[test]
fn a_paused_patch_takes_a_shell_tab_stays_paused_and_loses_it_on_restart() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    or_panic(client.pause(&patch), "patch.pause");

    let terminal = client.shell_tab(&patch);

    or_panic(client.input(terminal, "echo mar''ker\n"), "terminal.input");
    screen_with(&fixture, terminal, "marker");
    assert_eq!(client.listed(&patch).status, PatchStatus::Paused);
    assert_eq!(events_of(&fixture, &patch, "PatchResumed"), 0);
    drop(daemon);
    let _daemon = fixture.serve();
    recorded_closed(&fixture, &patch);
    assert_eq!(fixture.connect().listed(&patch).status, PatchStatus::Paused);
}

#[test]
fn terminal_open_is_refused_for_an_unknown_or_closed_patch() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    or_panic(
        client.close(&patch, Resolution::Dropped, Cleanup::Keep, false),
        "patch.close",
    );

    let opened = events_of(&fixture, &patch, "TerminalOpened");
    let unknown = client
        .open_terminal(PatchId::from_uuid(Uuid::from_u128(1)), TerminalKind::Shell)
        .expect_err("unknown");
    let closed = client
        .open_terminal(patch_id(&patch), TerminalKind::Shell)
        .expect_err("closed");

    assert_eq!(unknown.code, code::INVALID_PARAMS, "{unknown:?}");
    assert_eq!(closed.code, code::INVALID_PARAMS, "{closed:?}");
    assert!(closed.message.contains("closed"), "{closed:?}");
    assert_eq!(events_of(&fixture, &patch, "TerminalOpened"), opened);
}

#[test]
fn terminal_open_is_refused_before_the_workdir_exists() {
    let fixture = Fixture::new();
    // A file where the worktrees go: no workdir can be made.
    or_panic(fs::create_dir_all(&fixture.home), "home");
    or_panic(fs::write(fixture.home.join("worktrees"), ""), "blocker");
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "fix it")),
        "patch.start",
    );
    client.ask_of(&patch);

    let refused = client
        .open_terminal(patch_id(&patch), TerminalKind::Shell)
        .expect_err("no workdir");

    assert_eq!(refused.code, code::INVALID_PARAMS, "{refused:?}");
    assert!(refused.message.contains("workdir"), "{refused:?}");
    assert_eq!(events_of(&fixture, &patch, "TerminalOpened"), 0);
}

#[test]
fn terminal_open_refuses_the_conductor_kind() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    let opened = events_of(&fixture, &patch, "TerminalOpened");

    for kind in [TerminalKind::Conductor, TerminalKind::Agent] {
        let refused = client
            .open_terminal(patch_id(&patch), kind)
            .expect_err("only shells");
        assert_eq!(refused.code, code::INVALID_PARAMS, "{refused:?}");
    }

    assert_eq!(events_of(&fixture, &patch, "TerminalOpened"), opened);
}

#[test]
fn terminal_close_refuses_a_runs_terminal() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    let view = or_panic(client.get(&patch), "patch.get");
    let run = view.steps[0].runs[0].terminal.expect("the run's terminal");

    let refused = client.close_terminal(run).expect_err("a run's");
    let unknown = client
        .close_terminal(TerminalId::from_uuid(Uuid::from_u128(1)))
        .expect_err("unknown");

    assert_eq!(refused.code, code::INVALID_PARAMS, "{refused:?}");
    assert_eq!(unknown.code, code::UNKNOWN_TERMINAL, "{unknown:?}");
}

#[test]
fn input_to_a_closed_shell_tab_is_terminal_ended() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    let terminal = client.shell_tab(&patch);
    or_panic(client.close_terminal(terminal), "terminal.close");

    let refused = client.input(terminal, "ls\n").expect_err("ended");

    assert_eq!(refused.code, code::TERMINAL_ENDED, "{refused:?}");
}

#[test]
fn the_patch_view_lists_its_patch_terminals() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = waiting_patch(&fixture, &mut client);
    let first = client.shell_tab(&patch);
    let second = client.shell_tab(&patch);
    or_panic(client.close_terminal(first), "terminal.close");

    let view = or_panic(client.get(&patch), "patch.get");

    let listed: Vec<_> = view
        .terminals
        .iter()
        .filter(|tab| tab.kind != TerminalKind::Conductor)
        .map(|tab| (tab.terminal, tab.kind, tab.closed.is_some()))
        .collect();
    assert_eq!(
        listed,
        [
            (first, TerminalKind::Shell, true),
            (second, TerminalKind::Shell, false)
        ]
    );
}

// The patch's Conductor (#450, D53).

/// The patch's events of `kind`.
fn events_named(fixture: &Fixture, patch: &str, kind: &str) -> Vec<Value> {
    fixture
        .log(patch)
        .into_iter()
        .filter(|event| event["type"] == kind)
        .collect()
}

/// The terminals the Conductor was opened in, in order.
fn conductor_terminals(fixture: &Fixture, patch: &str) -> Vec<String> {
    events_named(fixture, patch, "TerminalOpened")
        .iter()
        .filter(|event| event["kind"] == "conductor")
        .filter_map(|event| event["terminal"].as_str().map(str::to_string))
        .collect()
}

fn terminal(id: &str) -> TerminalId {
    TerminalId::from_uuid(or_panic(Uuid::parse_str(id), "a terminal id"))
}

/// The value after `flag` in `argv`.
fn after<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    let at = argv.iter().position(|arg| arg == flag)?;
    argv.get(at + 1).map(String::as_str)
}

/// Starts a session patch and waits for its first run to be done.
fn finished_session(fixture: &Fixture, client: &mut Client) -> String {
    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );
    wait_for_runs_done(fixture, client, &patch, 1);
    patch
}

/// Types `line` into the patch's Conductor, as a person does.
fn type_into_conductor(fixture: &Fixture, client: &mut Client, patch: &str, line: &str) {
    let id = conductor_terminals(fixture, patch)
        .pop()
        .unwrap_or_else(|| panic!("no Conductor"));
    or_panic(
        client.input(terminal(&id), &format!("{line}\r")),
        "terminal.input",
    );
}

#[test]
fn a_patch_opens_its_conductor_with_the_brief() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );

    let argv = fixture.conductor_argv(1);
    assert_eq!(argv.last().map(String::as_str), Some("add a --json flag"));
    assert!(after(&argv, "--permission-mode").is_some(), "{argv:?}");
    let opened = events_named(&fixture, &patch, "TerminalOpened");
    assert_eq!(opened[0]["kind"], "conductor");
    assert_eq!(opened[0]["session"].as_str(), after(&argv, "--session-id"));
}

#[test]
fn the_first_session_run_is_the_conductors_first_turn() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = finished_session(&fixture, &mut client);

    let started = events_named(&fixture, &patch, "TerminalStarted");
    assert_eq!(started.len(), 1);
    assert_eq!(
        started[0]["terminal"].as_str(),
        Some(conductor_terminals(&fixture, &patch)[0].as_str())
    );
    // The brief went in as the launch's argument: nothing was typed, and no
    // other `claude` ran.
    assert_eq!(fixture.typed(), Vec::<String>::new());
    assert!(!fixture.root.join("calls").join("argv-1").exists());
    let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
    assert_eq!(handoff.text, "Added the flag.\n");
}

#[test]
fn a_turn_typed_into_the_conductor_is_the_next_session_run() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    type_into_conductor(&fixture, &mut client, &patch, "and the docs");

    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    let answered = answered_events(&fixture, &patch);
    assert_eq!(answered.len(), 1);
    assert_eq!(answered[0]["action"]["kind"], "continue", "{answered:?}");
    assert_eq!(answered[0]["text"], "and the docs");
    assert_eq!(answered[0]["by"]["kind"], "person");
    assert_eq!(answered[0]["via"], "terminal");
    let started = events_named(&fixture, &patch, "TerminalStarted");
    assert_eq!(started.len(), 2);
    assert_eq!(started[0]["terminal"], started[1]["terminal"]);
    // The daemon typed nothing of its own.
    assert_eq!(fixture.typed(), ["and the docs"]);
}

#[test]
fn a_turn_typed_while_a_next_ask_is_open_answers_it() {
    let fixture = Fixture::new();
    fixture.converse("Carried on.");
    // The first Conductor dies during its first turn.
    let script = or_panic(
        fs::read_to_string(fixture.root.join("conductor.sh")),
        "script",
    );
    fixture.conductor(&format!(
        "if [ $m = 1 ]; then submits work; exit 1; fi\n{script}"
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    let ask = client.ask_of(&patch);
    fixture.conductor_argv(2);

    type_into_conductor(&fixture, &mut client, &patch, "go on");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    let answered = answered_events(&fixture, &patch);
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert_eq!(answered[0]["ask"], ask.id.to_string());
    assert_eq!(answered[0]["via"], "terminal");
    assert_eq!(fixture.typed(), ["go on"]);
}

#[test]
fn patch_continue_types_into_the_conductor() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    or_panic(
        client.continue_with(&patch, "and the docs"),
        "patch.continue",
    );

    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    assert_eq!(fixture.typed(), ["and the docs"]);
    assert_eq!(fixture.conductor_launches(), 1);
    assert_eq!(answered_events(&fixture, &patch).len(), 1);
}

#[test]
fn a_session_run_is_done_at_the_end_of_its_turn_and_the_conductor_stays() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = finished_session(&fixture, &mut client);

    assert_eq!(events_of(&fixture, &patch, "TerminalClosed"), 0);
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 0);
    let id = terminal(&conductor_terminals(&fixture, &patch)[0]);
    let frames = frames_until(&fixture, id, |_, frame| is_done(frame));
    assert!(
        !frames
            .iter()
            .any(|frame| matches!(frame.kind, Some(pb_proto::FrameKind::Exit { .. }))),
        "{frames:?}"
    );
    // The recording goes on: the next turn's frames follow the done frame.
    or_panic(client.continue_with(&patch, "more"), "patch.continue");
    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    let done = recording_of(&fixture, id)
        .iter()
        .filter(|line| is_done(&line.frame))
        .count();
    assert_eq!(done, 2);
}

#[test]
fn each_session_run_has_start_and_end_restore_points() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    type_into_conductor(&fixture, &mut client, &patch, "and the docs");
    wait_for_runs_done(&fixture, &mut client, &patch, 2);

    for kind in ["TerminalStarted", "RunDone"] {
        let events = events_named(&fixture, &patch, kind);
        assert_eq!(events.len(), 2, "{kind}");
        assert!(
            events
                .iter()
                .all(|event| event["restore_point"].is_string()),
            "{events:?}"
        );
    }
}

#[test]
fn the_conductor_resumes_its_session_after_a_daemon_restart() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);
    let session = after(&fixture.conductor_argv(1), "--session-id").map(str::to_string);
    drop((client, daemon));

    let _daemon = fixture.serve();

    let argv = fixture.conductor_argv(2);
    assert_eq!(after(&argv, "--resume"), session.as_deref(), "{argv:?}");
    assert!(!argv.contains(&"--".to_string()), "{argv:?}");
    eventually("the old terminal is closed and a new one open", || {
        (events_of(&fixture, &patch, "TerminalClosed") == 1
            && conductor_terminals(&fixture, &patch).len() == 2)
            .then_some(())
    });
}

#[test]
fn a_session_run_live_at_a_restart_exits() {
    let fixture = Fixture::new();
    fixture.conductor("[ $m = 1 ] && submits work\nexec cat > /dev/null");
    fixture.fake("true");
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    eventually("the turn is live", || {
        (events_of(&fixture, &patch, "TerminalStarted") == 1).then_some(())
    });
    drop((client, daemon));

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let ask = client.ask_of(&patch);
    assert_eq!(ask.kind, pb_core::AskKind::Next);
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 1);
    assert_eq!(events_of(&fixture, &patch, "TerminalStarted"), 1);
    fixture.conductor_argv(2);
}

#[test]
fn a_conductor_that_exits_opens_again_on_its_session() {
    let fixture = Fixture::new();
    fixture.conductor("begins\n[ $m = 1 ] && exit 0\nexec cat > /dev/null");
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );

    let session = after(&fixture.conductor_argv(1), "--session-id").map(str::to_string);
    let again = fixture.conductor_argv(2);
    assert_eq!(after(&again, "--resume"), session.as_deref(), "{again:?}");
    eventually("the second is open", || {
        (conductor_terminals(&fixture, &patch).len() == 2).then_some(())
    });
    assert_eq!(events_of(&fixture, &patch, "TerminalClosed"), 1);
    assert_eq!(client.listed(&patch).stuck, None);
}

#[test]
fn a_conductor_that_keeps_ending_leaves_the_patch_stuck() {
    let fixture = Fixture::new();
    fixture.conductor("exit 1");
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );

    let stuck = eventually("the patch is stuck", || client.listed(&patch).stuck);
    assert!(stuck.error.contains("Conductor"), "{}", stuck.error);
    assert_eq!(fixture.conductor_launches(), 2);
    assert_eq!(events_of(&fixture, &patch, "TerminalClosed"), 2);
    // Resume retries.
    or_panic(client.resume(&patch), "patch.resume");
    eventually("it is tried again", || {
        (fixture.conductor_launches() == 4).then_some(())
    });
}

#[test]
fn pausing_ends_the_conductor_and_resume_reopens_it() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    or_panic(client.pause(&patch), "patch.pause");

    eventually("the Conductor is closed", || {
        (events_of(&fixture, &patch, "TerminalClosed") == 1).then_some(())
    });
    assert_eq!(fixture.conductor_launches(), 1);
    or_panic(client.resume(&patch), "patch.resume");
    let argv = fixture.conductor_argv(2);
    assert!(after(&argv, "--resume").is_some(), "{argv:?}");
}

#[test]
fn a_workflow_patchs_conductor_turns_are_no_runs() {
    let fixture = Fixture::new();
    fixture.converse("Sure.");
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);

    type_into_conductor(&fixture, &mut client, &patch, "how is it going?");

    eventually("it is typed", || {
        fixture
            .typed()
            .contains(&"how is it going?".to_string())
            .then_some(())
    });
    // The Conductor's hooks are answered before its next line is read.
    type_into_conductor(&fixture, &mut client, &patch, "thanks");
    eventually("the first turn is over", || {
        (fixture.typed().len() == 2).then_some(())
    });
    assert_eq!(events_of(&fixture, &patch, "RunSpawned"), 1);
    assert_eq!(events_of(&fixture, &patch, "Answered"), 0);
    assert_eq!(client.asks().len(), 1);
}

#[test]
fn a_workflow_step_still_runs_in_its_own_terminal() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", Fixture::init_line()));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "fix it")),
        "patch.start",
    );

    client.ask_of(&patch);
    let started = events_named(&fixture, &patch, "TerminalStarted");
    let conductors = conductor_terminals(&fixture, &patch);
    assert_eq!((started.len(), conductors.len()), (1, 1));
    assert_ne!(
        started[0]["terminal"].as_str(),
        Some(conductors[0].as_str())
    );
    assert!(fixture.argv(1).contains(&"-p".to_string()));
}

#[test]
fn closing_the_patch_kills_the_conductor() {
    let fixture = Fixture::new();
    let pid = fixture.root.join("conductor.pid");
    fixture.conductor(&format!(
        "echo $$ > {}\nexec cat > /dev/null",
        pid.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    let pid = until_exists_then_read(&pid);

    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );

    let types = fixture.log_types(&patch);
    let closed = types.iter().position(|kind| kind == "TerminalClosed");
    let ended = types.iter().position(|kind| kind == "PatchClosed");
    assert!(closed.is_some() && closed < ended, "{types:?}");
    eventually("the Conductor is gone", || (!alive(&pid)).then_some(()));
    assert_eq!(fixture.conductor_launches(), 1);
}

/// Waits until a client sees a run of the patch live: a moment after the log
/// says it started.
fn turn_is_live(client: &mut Client, patch: &str) {
    eventually("the turn is live", || {
        client.get(patch).ok().and_then(|view| {
            view.steps
                .iter()
                .flat_map(|step| &step.runs)
                .any(|run| run.state == RunState::Live)
                .then_some(())
        })
    });
}

/// Waits until a client sees a run of the patch that waits for its turn: the
/// Conductor is still in an earlier one.
fn message_waits(client: &mut Client, patch: &str) {
    eventually("the message waits", || {
        client.get(patch).ok().and_then(|view| {
            view.steps
                .iter()
                .flat_map(|step| &step.runs)
                .any(|run| run.state == RunState::Pending)
                .then_some(())
        })
    });
}

fn until_exists_then_read(file: &Path) -> String {
    eventually("the file is written", || {
        fs::read_to_string(file)
            .ok()
            .filter(|text| text.ends_with('\n'))
            .map(|text| text.trim().to_string())
    })
}

#[test]
fn interrupt_sends_esc_to_the_conductor() {
    let fixture = Fixture::new();
    let key = fixture.root.join("key");
    let ready = fixture.root.join("ready");
    fixture.conductor(&format!(
        "submits work\nstty raw -echo\necho > {}\ndd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' ' > {}\nexec cat > /dev/null",
        ready.display(),
        key.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    until_exists_then_read(&ready);
    turn_is_live(&mut client, &patch);

    or_panic(client.interrupt(&patch, None), "patch.interrupt");

    assert_eq!(until_exists_then_read(&key), "1b");
    assert_eq!(events_of(&fixture, &patch, "Interrupted"), 1);
    assert_eq!(events_of(&fixture, &patch, "RunDone"), 0);
}

#[test]
fn a_patch_start_with_another_harness_is_refused() {
    let fixture = Fixture::new();
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let workflow = AGENT.replace("claude-code", "codex");

    let refused = client
        .start(fixture.start_params(&workflow, "fix it"))
        .expect_err("refused");

    assert_eq!(refused.code, code::INVALID_PARAMS);
    assert!(refused.message.contains("codex"), "{}", refused.message);
    assert_eq!(fixture.patch_dirs(), 0);
}

// Attacks on the Conductor (#450 qa).

/// What `claude` does with a session id: `--resume` of one that never got a
/// message exits 1 with "No conversation found". Sourced before a script.
fn sessions_as_claude_keeps_them(fixture: &Fixture) -> String {
    format!(
        "prev=; sid=; resumed=; begun=\n\
         for a in \"$@\"; do\n\
         case \"$prev\" in --resume) sid=$a; resumed=1;; --session-id) sid=$a;; esac\n\
         [ \"$a\" = -- ] && begun=1\n\
         prev=$a\n\
         done\n\
         kept={}/session-$sid\n\
         if [ \"$resumed\" ] && [ ! -e \"$kept\" ]; then echo 'No conversation found'; exit 1; fi\n",
        fixture.root.display()
    )
}

#[test]
fn qa_a_conductor_whose_first_launch_never_began_its_session_opens_after_resume() {
    let fixture = Fixture::new();
    let sessions = sessions_as_claude_keeps_them(&fixture);
    let broken = fixture.root.join("broken");
    or_panic(fs::write(&broken, ""), "broken");
    // A `claude` that fails before its session begins, until it is repaired.
    fixture.conductor(&format!(
        "{sessions}[ -e {} ] && exit 1\n[ \"$begun\" ] && : > \"$kept\"\nexec cat > /dev/null",
        broken.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    eventually("the patch is stuck", || client.listed(&patch).stuck);
    let before = fixture.conductor_launches();

    or_panic(fs::remove_file(&broken), "repair");
    or_panic(client.resume(&patch), "patch.resume");

    fixture.conductor_argv(before + 1);
    client.ask_of(&patch);
    let sessions = fixture.root.clone();
    eventually("its session begins", || {
        fs::read_dir(&sessions)
            .ok()?
            .flatten()
            .find(|entry| entry.file_name().to_string_lossy().starts_with("session-"))
    });
    let launches = fixture.conductor_launches();
    assert_eq!(launches, before + 1);
    assert_eq!(client.listed(&patch).stuck, None);
    let argv = fixture.conductor_argv(launches);
    assert_eq!(argv.last().map(String::as_str), Some("check"), "{argv:?}");
}

#[test]
fn qa_each_turns_cost_is_its_own() {
    let fixture = Fixture::new();
    let cost = |file: &str, usd: f64| {
        fixture.write_hook_lines(
            file,
            &[(
                "statusline",
                serde_json::json!({"cost": {"total_cost_usd": usd}}),
            )],
        )
    };
    // The status line's cost is the session's so far, not the turn's.
    fixture.conductor(&format!(
        "{}\nstops one\nread -r line\nsubmits two\n{}\nstops two\nexec cat > /dev/null",
        cost("cost-1", 0.25),
        cost("cost-2", 0.75)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    type_into_conductor(&fixture, &mut client, &patch, "two");
    wait_for_runs_done(&fixture, &mut client, &patch, 2);

    let id = terminal(&conductor_terminals(&fixture, &patch)[0]);
    let costs: Vec<Option<f64>> = recording_of(&fixture, id)
        .iter()
        .filter_map(|line| match &line.frame.kind {
            Some(pb_proto::FrameKind::Done(summary)) => Some(summary.cost_usd),
            _ => None,
        })
        .collect();
    assert_eq!(costs, [Some(0.25), Some(0.5)]);
}

#[test]
fn qa_a_session_cleared_in_the_conductor_is_the_one_a_restart_resumes() {
    let fixture = Fixture::new();
    let submit = fixture.write_hook_lines(
        "cleared-submit",
        &[
            ("session-end", serde_json::json!({"reason": "clear"})),
            (
                "user-prompt-submit",
                serde_json::json!({"prompt": "afresh", "session_id": SESSION}),
            ),
        ],
    );
    fixture.conductor(&format!(
        "if [ $m = 1 ]; then stops one; read -r line; {submit}; sid={SESSION}; stops two; fi\nexec cat > /dev/null"
    ));
    fixture.fake("true");
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    type_into_conductor(&fixture, &mut client, &patch, "afresh");
    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    drop((client, daemon));
    let _daemon = fixture.serve();

    let argv = fixture.conductor_argv(2);
    assert_eq!(after(&argv, "--resume"), Some(SESSION), "{argv:?}");
}

/// Answers the patch's open ask with a Follow up into a session.
fn follow_up_in_a_session(client: &mut Client, patch: &str, text: &str) {
    let ask = client.ask_of(patch);
    or_panic(
        client.answer_with(AskAnswer {
            text: Some(text.to_string()),
            action: Some(AnswerAction::FollowUp { workflow: None }),
            ..bare(ask.id)
        }),
        "a Follow up",
    );
}

/// A workflow patch whose Conductor is answering the person's own message,
/// until the returned file exists. It gives each message its own reply.
fn conductor_mid_turn(fixture: &Fixture, client: &mut Client) -> (String, PathBuf) {
    let release = fixture.root.join("release");
    fixture.conductor(&format!(
        "while IFS= read -r line; do\n\
         line=$(printf '%s' \"$line\" | tr -d '\\033' | sed 's/\\[20[01]~//g')\n\
         [ \"$line\" ] || continue\n\
         submits \"$line\"\n\
         case \"$line\" in question) : > {}; {};; esac\n\
         stops \"reply to $line\"\n\
         done",
        fixture.root.join("asked").display(),
        until_exists(&release)
    ));
    fixture.fake("true");
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    type_into_conductor(fixture, client, &patch, "question");
    eventually("the Conductor is mid-turn", || {
        fixture.root.join("asked").exists().then_some(())
    });
    (patch, release)
}

#[test]
fn qa_a_follow_up_sent_while_the_conductor_is_mid_turn_ends_with_its_own_reply() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, release) = conductor_mid_turn(&fixture, &mut client);

    follow_up_in_a_session(&mut client, &patch, "the docs");
    message_waits(&mut client, &patch);
    or_panic(fs::write(&release, ""), "release");

    let handoff = eventually("the follow-up's run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    assert_eq!(handoff.text, "reply to the docs\n");
    // The next turn's hooks come after every hook of the daemon's message.
    type_into_conductor(&fixture, &mut client, &patch, "thanks");
    eventually("the next turn is a run", || {
        client.handoff(&patch, "p2/session#2").ok()
    });
    let second = events_named(&fixture, &patch, "RunSpawned")
        .iter()
        .filter(|event| {
            event["key"]
                .as_str()
                .is_some_and(|key| key.starts_with("p2/"))
        })
        .count();
    assert_eq!(
        second, 2,
        "the daemon's own message became a run of its own"
    );
}

#[test]
fn qa_a_session_after_a_workflow_isnt_told_not_to_edit() {
    let fixture = Fixture::new();
    fixture.converse("Done.");
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );

    follow_up_in_a_session(&mut client, &patch, "fix the docs");
    eventually("the session run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });

    let argv = fixture.conductor_argv(fixture.conductor_launches());
    let told = after(&argv, "--append-system-prompt").unwrap_or_default();
    assert!(!told.contains("do not edit files"), "{told}");
}

#[test]
fn qa_a_follow_up_with_another_harness_is_refused() {
    let fixture = Fixture::new();
    fixture.fake_session("Done.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);
    let source = WorkflowSource {
        text: AGENT.replace("claude-code", "codex"),
        path: "flow.toml".to_string(),
    };

    let refused = client.follow_up(&patch, Some(source), "go on");

    let refused = refused.expect_err("refused");
    assert!(refused.message.contains("codex"), "{}", refused.message);
    assert_eq!(events_of(&fixture, &patch, "PhaseStarted"), 1);
}

#[test]
fn qa_two_messages_typed_at_once_are_two_runs() {
    let fixture = Fixture::new();
    fixture.fake_session("Done.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    type_into_conductor(&fixture, &mut client, &patch, "one\rtwo");

    wait_for_runs_done(&fixture, &mut client, &patch, 3);
    let texts: Vec<Value> = answered_events(&fixture, &patch)
        .iter()
        .map(|event| event["text"].clone())
        .collect();
    assert_eq!(texts, ["one", "two"]);
    assert_eq!(fixture.typed(), ["one", "two"]);
}

#[test]
fn qa_a_reopened_patch_opens_its_conductor_on_its_session() {
    let fixture = Fixture::new();
    fixture.fake_session("Done.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);
    let session = after(&fixture.conductor_argv(1), "--session-id").map(str::to_string);
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, true),
        "patch.close",
    );

    or_panic(client.reopen(&patch), "patch.reopen");

    eventually("it resumes its session", || {
        let argv = fixture.conductor_argv(2);
        (after(&argv, "--resume")? == session.as_deref()?).then_some(())
    });
    eventually("the new terminal is recorded", || {
        (conductor_terminals(&fixture, &patch).len() == 2).then_some(())
    });
    type_into_conductor(&fixture, &mut client, &patch, "once more");
    wait_for_runs_done(&fixture, &mut client, &patch, 2);
}

#[test]
fn qa_a_turn_paused_midway_goes_on_in_the_reopened_conductor() {
    let fixture = Fixture::new();
    fixture.converse("Carried on.");
    let script = or_panic(
        fs::read_to_string(fixture.root.join("conductor.sh")),
        "script",
    );
    fixture.conductor(&format!(
        "if [ $m = 1 ]; then submits work; exec cat > /dev/null; fi\n{script}"
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    eventually("the turn is live", || {
        (events_of(&fixture, &patch, "TerminalStarted") == 1).then_some(())
    });

    or_panic(client.pause(&patch), "patch.pause");
    assert_eq!(events_of(&fixture, &patch, "TerminalClosed"), 1);
    or_panic(client.resume(&patch), "patch.resume");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    let types = fixture.log_types(&patch);
    assert_eq!(fixture.conductor_launches(), 2, "{types:?}");
    assert_eq!(client.listed(&patch).stuck, None);
    // A new daemon folds the same log to the same state.
    let listed = client.listed(&patch).status;
    drop((client, _daemon));
    let _daemon = fixture.serve();
    assert_eq!(fixture.connect().listed(&patch).status, listed);
}

#[test]
fn qa_a_conductor_that_keeps_ending_mid_step_loses_no_step_result() {
    let fixture = Fixture::new();
    let (live, over) = (fixture.root.join("live"), fixture.root.join("over"));
    fixture.conductor(&format!("{}\nexit 1", until_exists(&live)));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    // The step goes on well after the Conductor ended twice.
    let flow = shell_flow(&format!(": > {}\n{}", live.display(), until_exists(&over)));

    let patch = or_panic(
        client.start(fixture.start_params(&flow, "check")),
        "patch.start",
    );
    eventually("the Conductor ended twice", || {
        (events_of(&fixture, &patch, "TerminalClosed") == 2).then_some(())
    });
    or_panic(fs::write(&over, ""), "over");

    let stuck = eventually("the patch is stuck", || client.listed(&patch).stuck);
    assert!(stuck.error.contains("Conductor"), "{}", stuck.error);
    assert_eq!(fixture.conductor_launches(), 2);
    let types = fixture.log_types(&patch);
    assert!(types.contains(&"RunDone".to_string()), "{types:?}");
}

#[test]
fn qa_a_message_of_many_lines_is_typed_as_one_paste() {
    let fixture = Fixture::new();
    let typed = fixture.root.join("raw");
    fixture.conductor(&format!(
        "stty raw -echo\nstops one\nexec cat > {}",
        typed.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    // An end-of-paste in the text must not end the paste early.
    or_panic(
        client.continue_with(&patch, "first\nsecond\u{1b}[201~\nthird é"),
        "patch.continue",
    );

    let raw = eventually("it is sent", || {
        fs::read_to_string(&typed)
            .ok()
            .filter(|text| text.ends_with('\r'))
    });
    assert_eq!(raw, "\u{1b}[200~first\nsecond[201~\nthird é\u{1b}[201~\r");
}

/// A Conductor that sends a permission request once `go` exists, notes that
/// it was answered in `calls/answered`, then stops.
fn conductor_asking(fixture: &Fixture, go: &Path) {
    let request =
        fixture.write_hook_lines("permission", &[("permission-request", publish_request())]);
    fixture.conductor(&format!(
        "{}\n{request}\n: > {}\nstops 'Asked.'\nexec cat > /dev/null",
        until_exists(go),
        fixture.root.join("calls").join("answered").display()
    ));
    fixture.fake("true");
}

#[test]
fn qa_the_conductors_permission_is_the_session_runs_ask() {
    let fixture = Fixture::new();
    let go = fixture.root.join("go");
    conductor_asking(&fixture, &go);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    or_panic(fs::write(&go, ""), "go");

    let ask = client.ask_of(&patch);

    assert_eq!(ask.kind, pb_core::AskKind::Permission);
    assert_eq!(
        ask.run.map(|run| run.to_string()),
        Some("p1/session#1".to_string())
    );
    assert!(!fixture.root.join("calls").join("answered").exists());
}

#[test]
fn qa_beside_a_live_step_the_conductors_permission_passes_to_its_own_dialog() {
    let fixture = Fixture::new();
    let go = fixture.root.join("go");
    conductor_asking(&fixture, &go);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let release = fixture.root.join("release");
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow(&until_exists(&release)), "check")),
        "patch.start",
    );
    eventually("the step is live", || {
        (events_of(&fixture, &patch, "TerminalStarted") == 1).then_some(())
    });
    or_panic(fs::write(&go, ""), "go");

    eventually("the hook is answered", || {
        fixture
            .root
            .join("calls")
            .join("answered")
            .exists()
            .then_some(())
    });
    assert!(client.asks().is_empty());
    assert_eq!(events_of(&fixture, &patch, "RunDone"), 0);
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_an_interrupted_turn_ends_with_the_next_typed_turns_reply() {
    let fixture = Fixture::new();
    fixture.conductor(&format!(
        "submits work\nstty raw -echo\ndd bs=1 count=1 >/dev/null 2>&1\nstty sane -echo\n: > {}\nread -r line\nsubmits \"$line\"\nstops 'the second reply'\nexec cat > /dev/null",
        fixture.root.join("reads").display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    eventually("it is interrupted", || client.interrupt(&patch, None).ok());
    eventually("the interrupt is recorded", || {
        (events_of(&fixture, &patch, "Interrupted") == 1).then_some(())
    });
    eventually("it reads its next line", || {
        fixture.root.join("reads").exists().then_some(())
    });

    type_into_conductor(&fixture, &mut client, &patch, "rather this");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    assert_eq!(events_of(&fixture, &patch, "RunSpawned"), 1);
    let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
    assert_eq!(handoff.text, "the second reply\n");
}

// What the real `claude` 2.1.357 does with a message typed into it (#450): one
// typed as it starts stays in its box until another Enter; one sent during a
// turn fires `UserPromptSubmit` at once and is answered after that turn, or
// within it; Esc and an API error end a turn with no `Stop`; and an Enter grants
// a permission dialog.

/// A shell line that puts the terminal's next message, a paste sent with
/// Enter, in `$took` without its marks, and adds it to `calls/pasted`.
fn takes_a_paste(fixture: &Fixture) -> String {
    format!(
        "stty raw -echo; took=$(perl -e '$| = 1; while (sysread(STDIN, $c, 1)) {{ $t .= $c; last if $t =~ /\\e\\[201~\\r$/ }} $t =~ s/\\e\\[20[01]~|\\r//g; print $t'); stty sane -echo; printf '%s\\n--\\n' \"$took\" >> {}",
        fixture.root.join("calls").join("pasted").display()
    )
}

/// The messages [`takes_a_paste`] took.
fn pasted(fixture: &Fixture) -> Vec<String> {
    fs::read_to_string(fixture.root.join("calls").join("pasted"))
        .unwrap_or_default()
        .split_terminator("\n--\n")
        .map(str::to_string)
        .collect()
}

/// How long a continued run gets to take a turn in the tests below.
const RUN_TAKEN_WITHIN: Duration = Duration::from_millis(3000);

/// A patch whose interactive run crashed and was continued, and now sits at its
/// prompt with no turn; and that run's terminal.
fn continued_at_its_prompt(fixture: &Fixture, client: &mut Client) -> (String, TerminalId) {
    fixture.fake(
        "if [ $n = 1 ]; then\n\
         sid=; prev=\n\
         for a in \"$@\"; do [ \"$prev\" = --session-id ] && sid=$a; prev=$a; done\n\
         at=$HOME/.claude/projects/$(pwd | sed 's/[^a-zA-Z0-9]/-/g')\n\
         mkdir -p \"$at\"; : > \"$at/$sid.jsonl\"\n\
         exit 1\n\
         fi\n\
         printf '\\033]0;✳ Claude Code\\007at the prompt'\n\
         exec cat > /dev/null",
    );
    let flow = AGENT.replace("headless", "interactive");
    let patch = or_panic(
        client.start(fixture.start_params(&flow, "work")),
        "patch.start",
    );
    let ask = client.ask_of(&patch);
    let crashed = terminal_of(client, &patch);
    or_panic(client.answer(ask.id, AnswerAction::Continue), "continue");
    let terminal = eventually("the continued run has a terminal", || {
        let view = or_panic(client.get(&patch), "patch.get");
        let terminal = view.steps.first()?.runs.last()?.terminal?;
        (terminal != crashed).then_some(terminal)
    });
    screen_with(fixture, terminal, "at the prompt");
    (patch, terminal)
}

#[test]
fn a_continued_run_that_sits_at_its_prompt_is_ended() {
    let fixture = Fixture::new();
    let within = RUN_TAKEN_WITHIN.as_millis().to_string();
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new(&within))]);
    let mut client = fixture.connect();

    let (patch, _) = continued_at_its_prompt(&fixture, &mut client);

    let ask = client.ask_of(&patch);
    let text = ask.text.unwrap_or_default();
    assert!(text.contains("took no turn"), "{text}");
}

#[test]
fn a_continued_run_a_client_typed_into_is_not_ended() {
    let fixture = Fixture::new();
    let within = RUN_TAKEN_WITHIN.as_millis().to_string();
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new(&within))]);
    let mut client = fixture.connect();
    let (patch, terminal) = continued_at_its_prompt(&fixture, &mut client);

    or_panic(client.input(terminal, "half a mess"), "terminal.input");

    thread::sleep(2 * RUN_TAKEN_WITHIN);
    or_panic(client.input(terminal, "age"), "the terminal was ended");
    assert_eq!(fixture.ask_kinds(&patch).len(), 1, "only the crash's ask");
}

#[test]
fn a_message_left_in_the_box_is_sent_with_another_enter() {
    let fixture = Fixture::new();
    // The Enter that came with the message did nothing.
    fixture.conductor(
        "submits work; stops one\nread -r line\nread -r _\nsubmits \"docs\"; stops two\nexec cat > /dev/null",
    );
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    or_panic(client.continue_with(&patch, "docs"), "patch.continue");

    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    let handoff = or_panic(client.handoff(&patch, "p1/session#2"), "patch.handoff");
    assert_eq!(handoff.text, "two\n");
}

#[test]
fn a_message_the_conductor_never_takes_opens_an_ask() {
    let fixture = Fixture::new();
    fixture.conductor("submits work; stops one\nexec cat > /dev/null");
    fixture.fake("true");
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("300"))]);
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    or_panic(client.continue_with(&patch, "docs"), "patch.continue");

    let ask = client.ask_of(&patch);
    assert_eq!(
        ask.run.map(|run| run.to_string()),
        Some("p1/session#2".to_string())
    );
    let text = ask.text.unwrap_or_default();
    assert!(text.contains("didn't take the message"), "{text}");
    assert_eq!(events_of(&fixture, &patch, "TerminalStarted"), 1);
}

#[test]
fn nothing_is_typed_into_a_conductor_mid_turn() {
    let fixture = Fixture::new();
    let (go, early) = (fixture.root.join("go"), fixture.root.join("early"));
    // Mid-turn it draws, as `claude` does, and keeps what it is sent.
    fixture.conductor(&format!(
        "read -r line\nsubmits question\nstty raw -echo\n: > {asked}\n\
         perl -e 'use IO::Select; $s = IO::Select->new(*STDIN); $| = 1; while (!-e $ARGV[0]) {{ print \".\"; if ($s->can_read(0.05)) {{ sysread(STDIN, $c, 99); $t .= $c }} }} print STDERR $t' {go} 2> {early}\n\
         stty sane -echo\nstops answered\nread -r line\nsubmits docs\nstops two\nexec cat > /dev/null",
        asked = fixture.root.join("asked").display(),
        go = go.display(),
        early = early.display(),
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    type_into_conductor(&fixture, &mut client, &patch, "question");
    eventually("the Conductor is mid-turn", || {
        fixture.root.join("asked").exists().then_some(())
    });

    follow_up_in_a_session(&mut client, &patch, "docs");
    message_waits(&mut client, &patch);
    // Past the time a turn that only fell silent is waited for.
    let id = terminal(&conductor_terminals(&fixture, &patch)[0]);
    eventually("it drew for four seconds more", || {
        let frames = recording_of(&fixture, id);
        let live = frames
            .last()?
            .frame
            .t
            .checked_sub(frames.first()?.frame.t)?;
        (live > 4_000).then_some(())
    });
    or_panic(fs::write(&go, ""), "go");

    let handoff = eventually("the run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    assert_eq!(handoff.text, "two\n");
    assert_eq!(or_panic(fs::read_to_string(&early), "early"), "");
}

#[test]
fn a_turn_that_ended_with_no_stop_holds_no_message_back() {
    let fixture = Fixture::new();
    fixture.conductor(&format!(
        "read -r line\nsubmits question\n: > {}\n{}\nsubmits \"docs\"\nstops two\nexec cat > /dev/null",
        fixture.root.join("asked").display(),
        takes_a_paste(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    type_into_conductor(&fixture, &mut client, &patch, "question");
    eventually("the person's turn began", || {
        fixture.root.join("asked").exists().then_some(())
    });

    // An Esc before any output: `claude` tells of it nowhere.
    let id = terminal(&conductor_terminals(&fixture, &patch)[0]);
    or_panic(client.input(id, "\u{1b}"), "terminal.input");
    follow_up_in_a_session(&mut client, &patch, "docs");

    let handoff = eventually("the run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    assert_eq!(handoff.text, "two\n");
}

#[test]
fn a_message_the_person_queues_in_a_run_is_part_of_it() {
    let fixture = Fixture::new();
    let queued = fixture.root.join("queued");
    fixture.conductor(&format!(
        "submits work\nsubmits 'and the docs'\nstops one\n{}\nstops both\nexec cat > /dev/null",
        until_exists(&queued)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    turn_is_live(&mut client, &patch);
    or_panic(fs::write(&queued, ""), "queued");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
    assert_eq!(handoff.text, "both\n");
}

#[test]
fn a_turns_cost_counts_the_status_line_after_its_stop() {
    let fixture = Fixture::new();
    let cost = |file: &str, usd: f64| {
        fixture.write_hook_lines(
            file,
            &[(
                "statusline",
                serde_json::json!({"cost": {"total_cost_usd": usd}}),
            )],
        )
    };
    // As `claude` does: 0 as it starts, and the turn's cost just after its Stop.
    fixture.conductor(&format!(
        "{}\nsubmits one; stops one; {}\nread -r line\nsubmits two; stops two; {}\nexec cat > /dev/null",
        cost("cost-0", 0.0),
        cost("cost-1", 0.25),
        cost("cost-2", 0.75)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    type_into_conductor(&fixture, &mut client, &patch, "two");
    wait_for_runs_done(&fixture, &mut client, &patch, 2);

    assert_eq!(turn_costs(&fixture, &patch), [Some(0.25), Some(0.5)]);
}

#[test]
fn a_cost_counts_from_0_in_a_cleared_session() {
    let fixture = Fixture::new();
    let line = |file: &str, session: &str, usd: f64| {
        fixture.write_hook_lines(
            file,
            &[(
                "statusline",
                serde_json::json!({"session_id": session, "cost": {"total_cost_usd": usd}}),
            )],
        )
    };
    let other = "99999999-9999-4999-8999-999999999999";
    fixture.conductor(&format!(
        "submits one; {}; stops one\nread -r line\n{}; submits two; {}; stops two\nexec cat > /dev/null",
        line("cost-1", SESSION, 0.5),
        line("cost-2", other, 0.0),
        line("cost-3", other, 0.25)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    type_into_conductor(&fixture, &mut client, &patch, "two");
    wait_for_runs_done(&fixture, &mut client, &patch, 2);

    assert_eq!(turn_costs(&fixture, &patch), [Some(0.5), Some(0.25)]);
}

/// The cost each `done` frame of the first Conductor's recording tells.
fn turn_costs(fixture: &Fixture, patch: &str) -> Vec<Option<f64>> {
    let id = terminal(&conductor_terminals(fixture, patch)[0]);
    recording_of(fixture, id)
        .iter()
        .filter_map(|line| match &line.frame.kind {
            Some(pb_proto::FrameKind::Done(summary)) => Some(summary.cost_usd),
            _ => None,
        })
        .collect()
}

#[test]
fn a_rerun_with_no_note_is_told_the_brief() {
    let fixture = Fixture::new();
    fixture.conductor(&format!(
        "[ $m = 1 ] && {{ submits work; exit 1; }}\n{}\nsubmits again; stops done\nexec cat > /dev/null",
        takes_a_paste(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );
    let ask = client.ask_of(&patch);
    fixture.conductor_argv(2);

    or_panic(
        client.answer(ask.id, AnswerAction::Rerun { from_start: false }),
        "Rerun",
    );

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    let told = pasted(&fixture);
    assert!(told[0].contains("add a --json flag"), "{told:?}");
    assert!(!told[0].contains("where you left off"), "{told:?}");
}

#[test]
fn a_blank_continue_on_a_cut_off_run_carries_on() {
    let fixture = Fixture::new();
    fixture.conductor(&format!(
        "[ $m = 1 ] && {{ submits work; exit 1; }}\n{}\nsubmits again; stops done\nexec cat > /dev/null",
        takes_a_paste(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    let ask = client.ask_of(&patch);
    fixture.conductor_argv(2);

    or_panic(client.answer(ask.id, continue_on()), "Continue");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    assert_eq!(pasted(&fixture), [pb_harness::claude_code::CARRY_ON]);
}

#[test]
fn a_blank_follow_up_from_a_workflow_is_told_its_handoff() {
    let fixture = Fixture::new();
    fixture.conductor(&format!(
        "submits check; stops 'On it.'\n{}\nsubmits next; stops done\nexec cat > /dev/null",
        takes_a_paste(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo it is broken"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch);

    or_panic(
        client.answer(ask.id, AnswerAction::FollowUp { workflow: None }),
        "a blank Follow up",
    );

    eventually("the session run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    let told = pasted(&fixture);
    assert!(told[0].contains("it is broken"), "{told:?}");
}

#[test]
fn a_rerun_from_start_reaches_the_conductor_after_the_workdir_is_put_back() {
    let fixture = Fixture::new();
    let live = fixture.root.join("live");
    let left = fixture.root.join("left");
    // The first turn leaves a file behind, once its start restore point is taken.
    fixture.conductor(&format!(
        "[ $m = 1 ] && {{ submits work; {}; echo x > junk.txt; exit 1; }}\n\
         [ $m = 2 ] && exec cat > /dev/null\n\
         {}\nls junk.txt > {} 2>/dev/null\nsubmits again; stops done\nexec cat > /dev/null",
        until_exists(&live),
        takes_a_paste(&fixture),
        left.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );
    turn_is_live(&mut client, &patch);
    or_panic(fs::write(&live, ""), "live");
    let ask = client.ask_of(&patch);
    fixture.conductor_argv(2);
    or_panic(client.pause(&patch), "patch.pause");

    or_panic(
        client.answer(ask.id, AnswerAction::Rerun { from_start: true }),
        "Rerun from start",
    );

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    let argv = fixture.conductor_argv(3);
    assert!(!argv.contains(&"--".to_string()), "{argv:?}");
    let told = pasted(&fixture);
    assert!(told[0].contains("add a --json flag"), "{told:?}");
    assert!(told[0].contains("put back"), "{told:?}");
    assert_eq!(or_panic(fs::read_to_string(&left), "left"), "");
}

/// Waits until the patch's actor has done all it had to: it answers a terminal
/// command only between its carries, so two of them have a whole one between.
fn actor_went_round(client: &mut Client, patch: &str) {
    for _ in 0..2 {
        or_panic(
            client.open_terminal(patch_id(patch), TerminalKind::Shell),
            "a shell tab",
        );
    }
}

#[test]
fn a_finished_patch_isnt_checked_for_landing_at_every_hook() {
    let fixture = Fixture::new();
    let (go, sent) = (fixture.root.join("go"), fixture.root.join("sent"));
    let status = fixture.write_hook_lines("status", &[("statusline", serde_json::json!({}))]);
    fixture.conductor(&format!(
        "submits work\necho x > work.txt; git add work.txt; git -c user.name=t -c user.email=t@t.invalid commit -q -m work\nstops done\n{}\n{status}\n{status}\n{status}\n: > {}\nexec cat > /dev/null",
        until_exists(&go),
        sent.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);
    actor_went_round(&mut client, &patch);
    // With no default branch the repo can't say whether the branch landed: a
    // warning at each check.
    git(&fixture.repo, &["checkout", "-q", "--detach"]);
    git(&fixture.repo, &["branch", "-q", "-m", "main", "trunk"]);
    let warned = || {
        fixture
            .daemon_log()
            .matches("couldn't tell if the patch landed")
            .count()
    };
    let before = warned();

    or_panic(fs::write(&go, ""), "go");
    eventually("the hooks are answered", || sent.exists().then_some(()));
    actor_went_round(&mut client, &patch);

    assert_eq!(warned(), before);
    assert_eq!(client.listed(&patch).status, PatchStatus::Finished);
}

#[test]
fn a_landed_patch_isnt_closed_under_the_conductors_turn() {
    let fixture = Fixture::new();
    let (asked, release) = (fixture.root.join("asked"), fixture.root.join("release"));
    let kept = fixture.root.join("kept");
    fixture.conductor(&format!(
        "submits check\n: > {}\n{}\n[ -e landed.txt ] && : > {}\nstops done\nexec cat > /dev/null",
        asked.display(),
        until_exists(&release),
        kept.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    // The step lands its work on `main` while the Conductor still answers.
    let flow = format!(
        "name = \"Land\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = '''{}\necho x > landed.txt\ngit add landed.txt\ngit -c user.name=t -c user.email=t@t.invalid commit -q -m landed\ngit -C {} merge -q --ff-only \"$(git rev-parse HEAD)\"'''\n",
        until_exists(&asked),
        fixture.repo.display()
    );
    let patch = or_panic(
        client.start(fixture.start_params(&flow, "land it")),
        "patch.start",
    );
    eventually("the step is done", || {
        (runs_done(&fixture, &patch) == 1).then_some(())
    });
    actor_went_round(&mut client, &patch);

    or_panic(fs::write(&release, ""), "release");

    eventually("it closes once the turn is over", || {
        (!fixture.remembers(&mut client, &patch)).then_some(())
    });
    assert!(kept.exists(), "the workdir went under the Conductor");
}

#[test]
fn an_exit_after_clear_isnt_called_the_sessions_end() {
    let fixture = Fixture::new();
    let cleared = fixture.write_hook_lines(
        "cleared",
        &[
            ("session-end", serde_json::json!({"reason": "clear"})),
            (
                "user-prompt-submit",
                serde_json::json!({"prompt": "afresh", "session_id": SESSION}),
            ),
        ],
    );
    fixture.conductor(&format!(
        "[ $m = 1 ] && {{ stops one; read -r line; {cleared}; exit 0; }}\nexec cat > /dev/null"
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    type_into_conductor(&fixture, &mut client, &patch, "afresh");

    client.ask_of(&patch);
    let log = fixture.daemon_log();
    assert!(log.contains("exited during the turn"), "{log}");
}

/// A finished workflow patch whose Conductor never took the brief, as a
/// `claude` waiting on its login or trust screen, or one whose hooks don't run.
fn conductor_that_never_begins(fixture: &Fixture, client: &mut Client, flow: &str) -> String {
    fixture.conductor(&format!(
        "echo 'Select login method:'\nread -r line\n: > {}\nexec cat > /dev/null",
        fixture.root.join("got").display()
    ));
    fixture.fake("true");
    let patch = or_panic(
        client.start(fixture.start_params(flow, "check")),
        "patch.start",
    );
    eventually("the step is done", || {
        (runs_done(fixture, &patch) == 1).then_some(())
    });
    patch
}

#[test]
fn a_conductor_that_never_reaches_its_session_is_reported() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("300"))]);
    let mut client = fixture.connect();

    let patch = conductor_that_never_begins(&fixture, &mut client, &shell_flow("true"));

    let error = eventually("the patch is stuck", || {
        client.listed(&patch).stuck.map(|stuck| stuck.error)
    });
    assert!(error.contains("hasn't reached its session"), "{error}");
    assert!(error.contains("log in or to trust"), "{error}");
    // Its terminal stays for the person to answer, and nothing was typed.
    let view = or_panic(client.get(&patch), "patch.get");
    assert!(
        view.terminals
            .iter()
            .any(|tab| tab.kind == TerminalKind::Conductor && tab.closed.is_none()),
        "{:?}",
        view.terminals
    );
    assert_eq!(view.summary.stuck.map(|stuck| stuck.error), Some(error));
    assert!(!fixture.root.join("got").exists());
}

#[test]
fn a_reported_conductor_is_no_longer_stuck_once_it_reaches_its_session() {
    let fixture = Fixture::new();
    let go = fixture.root.join("go");
    fixture.conductor(&format!(
        "while [ ! -e {} ]; do sleep 0.05; done\nsubmits hello\nexec cat > /dev/null",
        go.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("300"))]);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    eventually("the patch is stuck", || client.listed(&patch).stuck);

    or_panic(fs::write(&go, ""), "the login");

    eventually("the patch is no longer stuck", || {
        client.listed(&patch).stuck.is_none().then_some(())
    });
}

/// Waits until the patch is listed stuck on its Conductor.
fn unreached(client: &mut Client, patch: &str) {
    let error = eventually("the patch is stuck", || client.listed(patch).stuck).error;
    assert!(error.contains("hasn't reached its session"), "{error}");
}

/// Waits until the patch isn't listed stuck.
fn unstuck(client: &mut Client, patch: &str) {
    eventually("the patch is no longer stuck", || {
        client.listed(patch).stuck.is_none().then_some(())
    });
}

#[test]
fn qa_a_conductor_is_reported_and_cleared_while_a_step_is_live() {
    let fixture = Fixture::new();
    let (login, release) = (
        fixture.root.join("login-done"),
        fixture.root.join("release"),
    );
    fixture.conductor(&format!(
        "while [ ! -e {} ]; do sleep 0.05; done\nsubmits hello\nexec cat > /dev/null",
        login.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("300"))]);
    let mut client = fixture.connect();
    let flow = shell_flow(&format!(
        "while [ ! -e {} ]; do sleep 0.05; done",
        release.display()
    ));
    let patch = or_panic(
        client.start(fixture.start_params(&flow, "check")),
        "patch.start",
    );

    unreached(&mut client, &patch);
    assert_eq!(runs_done(&fixture, &patch), 0);

    or_panic(fs::write(&login, ""), "the login");
    unstuck(&mut client, &patch);
    assert_eq!(runs_done(&fixture, &patch), 0);

    // The step it never held up goes on to its end.
    or_panic(fs::write(&release, ""), "release");
    client.ask_of(&patch);
}

#[test]
fn qa_a_reported_conductor_that_takes_a_message_isnt_stuck_during_its_turn() {
    let fixture = Fixture::new();
    // After a restart it waits on its trust screen, which the person answers.
    fixture.conductor(
        "[ $m = 1 ] && { submits work; stops one; exec cat > /dev/null; }\n\
         read -r line\nsubmits docs\nexec cat > /dev/null",
    );
    fixture.fake("true");
    let (_daemon, mut client, patch) = reopened_on_a_screen(&fixture);

    type_into_conductor(&fixture, &mut client, &patch, "docs");

    eventually("the turn is live", || {
        (events_of(&fixture, &patch, "TerminalStarted") == 2).then_some(())
    });
    unstuck(&mut client, &patch);
}

/// A finished session patch after a daemon restart, listed stuck on the
/// Conductor that reopened, the second launch of the fixture's.
fn reopened_on_a_screen(fixture: &Fixture) -> (Daemon, Client, String) {
    let taken = [("PATCHBAY_TAKEN_WITHIN_MS", Path::new("2000"))];
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(fixture, &mut client);
    drop((client, daemon));
    let daemon = fixture.serve_with(&taken);
    let mut client = fixture.connect();
    unreached(&mut client, &patch);
    (daemon, client, patch)
}

#[test]
fn nothing_is_typed_into_a_reopened_conductor_that_waits_on_a_screen() {
    let fixture = Fixture::new();
    let got = fixture.root.join("got");
    fixture.conductor(&format!(
        "[ $m = 1 ] && {{ submits work; stops one; exec cat > /dev/null; }}\n\
         read -r line\n: > {}\nbegins\narms\n{}\nsubmits docs; stops two\nexec cat > /dev/null",
        got.display(),
        takes_a_paste(&fixture)
    ));
    fixture.fake("true");
    let (_daemon, mut client, patch) = reopened_on_a_screen(&fixture);

    or_panic(client.continue_with(&patch, "docs"), "patch.continue");

    let ask = client.ask_of(&patch);
    let text = ask.text.clone().unwrap_or_default();
    assert!(text.contains("look at its terminal"), "{text}");
    // It has had turns before: what it lacks is its session.
    assert!(text.contains("hasn't reached its session"), "{text}");
    // An Enter would have answered the screen for the person.
    assert!(!got.exists());
    unreached(&mut client, &patch);

    // The person answers it, and the message goes once they say so.
    type_into_conductor(&fixture, &mut client, &patch, "");
    unstuck(&mut client, &patch);
    or_panic(client.answer(ask.id, continue_on()), "Continue");
    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    assert_eq!(pasted(&fixture), ["docs"]);
}

#[test]
fn qa_pausing_clears_a_reported_conductor_and_the_next_one_is_reported_again() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("300"))]);
    let mut client = fixture.connect();
    let patch = conductor_that_never_begins(&fixture, &mut client, &shell_flow("true"));
    unreached(&mut client, &patch);

    or_panic(client.pause(&patch), "patch.pause");
    unstuck(&mut client, &patch);
    assert_eq!(client.listed(&patch).status, PatchStatus::Paused);

    or_panic(client.resume(&patch), "patch.resume");
    fixture.conductor_argv(2);
    unreached(&mut client, &patch);

    or_panic(
        client.close(&patch, Resolution::Dropped, Cleanup::Keep, true),
        "patch.close",
    );
    eventually("the closed patch isn't stuck", || {
        client
            .list()
            .into_iter()
            .find(|row| row.id.to_string() == patch)
            .is_none_or(|row| row.stuck.is_none())
            .then_some(())
    });
}

#[test]
fn qa_subscribers_are_pushed_a_reported_conductor_and_its_clearing() {
    let fixture = Fixture::new();
    let go = fixture.root.join("go");
    fixture.conductor(&format!(
        "while [ ! -e {} ]; do sleep 0.05; done\nsubmits hello\nexec cat > /dev/null",
        go.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("1500"))]);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    let (mut rows, mut views) = (fixture.connect(), fixture.connect());
    or_panic(rows.subscribe(vec![Topic::Patches]), "subscribe");
    or_panic(
        views.subscribe(vec![Topic::Patch(patch_id(&patch))]),
        "subscribe",
    );

    rows.patches_until(|rows| rows.iter().any(|row| row.stuck.is_some()));
    views.view_until(|view| view.summary.stuck.is_some());
    // One that subscribes now has it in its first snapshot.
    let mut late = fixture.connect();
    or_panic(late.subscribe(vec![Topic::Patches]), "subscribe");
    let first = late.patches_until(|_| true);
    assert!(first[0].stuck.is_some(), "{first:?}");

    or_panic(fs::write(&go, ""), "the login");

    rows.patches_until(|rows| rows.iter().all(|row| row.stuck.is_none()));
    views.view_until(|view| view.summary.stuck.is_none());
}

#[test]
fn qa_a_quiet_conductor_whose_wake_hook_ran_is_never_reported() {
    let fixture = Fixture::new();
    // Its hook runs late, so that hearing it is what clears the patch, however
    // slow the machine is.
    let go = fixture.root.join("go");
    fixture.conductor(&format!(
        "{}\nbegins\narms\nexec cat > /dev/null",
        until_exists(&go)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("300"))]);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    unreached(&mut client, &patch);
    or_panic(fs::write(&go, ""), "the login");
    unstuck(&mut client, &patch);

    // No turn ever begins, and the limit passes many times over.
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        assert_eq!(client.listed(&patch).stuck, None);
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn qa_a_session_that_logs_in_late_is_no_longer_stuck_and_goes_on() {
    let fixture = Fixture::new();
    let go = fixture.root.join("go");
    fixture.conductor(&format!(
        "while [ ! -e {} ]; do sleep 0.05; done\nsubmits work\nstops done\nread -r line\nsubmits again\nstops done\nexec cat > /dev/null",
        go.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("300"))]);
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    // Its run fails with an ask, and the patch is stuck beside it.
    let ask = client.ask_of(&patch);
    unreached(&mut client, &patch);

    or_panic(fs::write(&go, ""), "the login");

    unstuck(&mut client, &patch);
    or_panic(client.answer(ask.id, continue_on()), "ask.answer");
    wait_for_runs_done(&fixture, &mut client, &patch, 1);
}

#[test]
fn qa_a_reported_conductor_that_exits_leaves_the_next_one_unreported() {
    let fixture = Fixture::new();
    let go = fixture.root.join("go");
    fixture.conductor(&format!(
        "[ $m = 1 ] && {{ while [ ! -e {} ]; do sleep 0.05; done; exit 1; }}\n\
         submits hello\nexec cat > /dev/null",
        go.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("1500"))]);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    unreached(&mut client, &patch);

    or_panic(fs::write(&go, ""), "the exit");

    fixture.conductor_argv(2);
    unstuck(&mut client, &patch);
    thread::sleep(Duration::from_secs(2));
    assert_eq!(client.listed(&patch).stuck, None);
}

#[test]
fn qa_resume_of_a_patch_with_a_reported_conductor_replies_that_it_is_stuck() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("300"))]);
    let mut client = fixture.connect();
    let patch = conductor_that_never_begins(&fixture, &mut client, &shell_flow("true"));
    unreached(&mut client, &patch);

    let reply = or_panic(client.resume(&patch), "patch.resume");

    // It resumed nothing: the same Conductor waits on the same screen.
    assert_eq!(fixture.conductor_launches(), 1);
    assert_eq!(reply.stuck, client.listed(&patch).stuck);
}

#[test]
fn qa_rename_of_a_patch_with_a_reported_conductor_replies_that_it_is_stuck() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("300"))]);
    let mut client = fixture.connect();
    let patch = conductor_that_never_begins(&fixture, &mut client, &shell_flow("true"));
    unreached(&mut client, &patch);

    let reply = or_panic(client.rename(&patch, "a new title"), "patch.rename");

    assert_eq!(reply.stuck, client.listed(&patch).stuck);
}

#[test]
fn qa_a_session_run_cut_off_by_a_restart_goes_on_once_the_screen_is_answered() {
    let fixture = Fixture::new();
    let got = fixture.root.join("got");
    fixture.conductor(&format!(
        "[ $m = 1 ] && {{ submits work; exec cat > /dev/null; }}\n\
         read -r line\n: > {}\nbegins\narms\n{}\nsubmits on; stops two\nexec cat > /dev/null",
        got.display(),
        takes_a_paste(&fixture)
    ));
    fixture.fake("true");
    let taken = [("PATCHBAY_TAKEN_WITHIN_MS", Path::new("2000"))];
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    eventually("the turn is live", || {
        (events_of(&fixture, &patch, "TerminalStarted") == 1).then_some(())
    });
    drop((client, daemon));
    let _daemon = fixture.serve_with(&taken);
    let mut client = fixture.connect();
    unreached(&mut client, &patch);

    // However often the person says Continue, nothing answers the screen.
    let mut ask = client.ask_of(&patch);
    for _ in 0..2 {
        or_panic(client.answer(ask.id, AnswerAction::Continue), "Continue");
        let old = ask.id;
        ask = eventually("the next ask", || {
            client.asks().into_iter().find(|open| open.id != old)
        });
        let text = ask.text.clone().unwrap_or_default();
        assert!(text.contains("look at its terminal"), "{text}");
        assert!(!got.exists());
        unreached(&mut client, &patch);
    }
    assert_eq!(fixture.conductor_launches(), 2);

    type_into_conductor(&fixture, &mut client, &patch, "");
    unstuck(&mut client, &patch);
    or_panic(client.answer(ask.id, AnswerAction::Continue), "Continue");
    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    assert_eq!(pasted(&fixture).len(), 1, "{:?}", pasted(&fixture));
}

#[test]
fn qa_a_continued_step_that_takes_no_turn_asks_beside_a_reported_conductor() {
    let fixture = Fixture::new();
    fixture.conductor(&format!(
        "{}\nbegins\narms\nexec cat > /dev/null",
        until_exists(&fixture.root.join("go"))
    ));
    let within = RUN_TAKEN_WITHIN.as_millis().to_string();
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new(&within))]);
    let mut client = fixture.connect();

    let (patch, _) = continued_at_its_prompt(&fixture, &mut client);

    let ask = client.ask_of(&patch);
    let text = ask.text.unwrap_or_default();
    assert!(text.contains("took no turn"), "{text}");
    unreached(&mut client, &patch);

    // The Conductor's login leaves the step's ask open.
    or_panic(fs::write(fixture.root.join("go"), ""), "the login");
    unstuck(&mut client, &patch);
    assert_eq!(client.ask_of(&patch).id, ask.id);
}

#[test]
fn qa_a_message_that_waits_on_a_reported_conductor_survives_a_pause() {
    let fixture = Fixture::new();
    fixture.conductor(
        "[ $m = 1 ] && { submits work; stops one; exec cat > /dev/null; }\n\
         [ $m = 2 ] && exec cat > /dev/null\n\
         submits docs; stops two\nexec cat > /dev/null",
    );
    fixture.fake("true");
    let taken = [("PATCHBAY_TAKEN_WITHIN_MS", Path::new("10000"))];
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);
    drop((client, daemon));
    let _daemon = fixture.serve_with(&taken);
    let mut client = fixture.connect();
    fixture.conductor_argv(2);
    // Sent halfway: typed before the limit, so its own time is up after it.
    thread::sleep(Duration::from_secs(5));
    or_panic(client.continue_with(&patch, "docs"), "patch.continue");
    unreached(&mut client, &patch);
    assert!(fixture.ask_kinds(&patch).is_empty());

    let paused = or_panic(client.pause(&patch), "patch.pause");

    assert_eq!((paused.status, paused.stuck), (PatchStatus::Paused, None));
    or_panic(client.resume(&patch), "patch.resume");
    let argv = fixture.conductor_argv(3);
    assert!(
        argv.last().is_some_and(|last| last.contains("docs")),
        "{argv:?}"
    );
    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    assert_eq!(client.listed(&patch).stuck, None);
}

#[test]
fn qa_continue_on_a_patch_with_a_reported_conductor_replies_that_it_is_stuck() {
    let fixture = Fixture::new();
    fixture.conductor(
        "[ $m = 1 ] && { submits work; stops one; }\n\
         exec cat > /dev/null",
    );
    fixture.fake("true");
    let (_daemon, mut client, patch) = reopened_on_a_screen(&fixture);

    let reply = or_panic(client.continue_with(&patch, "docs"), "patch.continue");

    assert!(reply.stuck.is_some(), "{reply:?}");
    assert_eq!(reply.stuck, client.listed(&patch).stuck);
}

#[test]
fn qa_a_follow_up_into_a_conductor_that_never_began_fails_in_time() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("300"))]);
    let mut client = fixture.connect();
    let patch = conductor_that_never_begins(&fixture, &mut client, &shell_flow("true"));

    follow_up_in_a_session(&mut client, &patch, "docs");

    let ask = client.ask_of(&patch);
    assert_eq!(
        ask.run.map(|run| run.to_string()),
        Some("p2/session#1".to_string())
    );
    let text = ask.text.unwrap_or_default();
    assert!(text.contains("look at its terminal"), "{text}");
    // An Enter could answer the screen it waits on.
    assert!(!fixture.root.join("got").exists());
}

#[test]
fn qa_a_landed_patch_closes_though_its_conductor_never_began() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("300"))]);
    let mut client = fixture.connect();
    // It succeeds, so the patch finishes: `shell_flow` ends on an ask.
    let flow = format!(
        "name = \"Land\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = '''echo x > landed.txt\ngit add landed.txt\ngit -c user.name=t -c user.email=t@t.invalid commit -q -m landed\ngit -C {} merge -q --ff-only \"$(git rev-parse HEAD)\"'''\n",
        fixture.repo.display()
    );
    let patch = conductor_that_never_begins(&fixture, &mut client, &flow);

    eventually("the patch is forgotten", || {
        (!fixture.remembers(&mut client, &patch)).then_some(())
    });
}

#[test]
fn qa_a_session_whose_transcript_is_gone_opens_after_a_restart() {
    let fixture = Fixture::new();
    // Real `claude` deletes a transcript 30 days old, then refuses to resume it.
    fixture.conductor(&format!(
        "case \" $* \" in *' --resume '*) [ -e \"$HOME/.claude/projects/fake/$sid.jsonl\" ] || {{ echo 'No conversation found'; exit 1; }};; esac\n\
         : > {}/up-$m\n[ $m = 1 ] && {{ submits work; stops one; }}\nexec cat > /dev/null",
        fixture.root.display()
    ));
    fixture.fake("true");
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);
    drop(client);
    drop(daemon);
    or_panic(
        fs::remove_dir_all(fixture.root.join("login/.claude/projects/fake")),
        "the transcripts",
    );
    let before = fixture.conductor_launches();

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    fixture.conductor_argv(before + 1);
    // A `claude` that refuses to resume exits before it can say this.
    let up = fixture.root.join(format!("up-{}", before + 1));
    eventually("the Conductor is up", || up.exists().then_some(()));
    assert_eq!(client.listed(&patch).stuck, None);
    assert_eq!(fixture.conductor_launches(), before + 1);
}

#[test]
fn qa_a_message_that_waited_when_the_patch_was_paused_is_still_told() {
    let fixture = Fixture::new();
    let asked = fixture.root.join("asked");
    // The first Conductor is in the person's turn, drawing, until it is ended.
    fixture.conductor(&format!(
        "[ $m = 1 ] && {{ read -r line; submits question; : > {}; while :; do printf .; sleep 0.1; done; }}\n\
         submits again; stops done\nexec cat > /dev/null",
        asked.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    type_into_conductor(&fixture, &mut client, &patch, "question");
    eventually("the Conductor is mid-turn", || asked.exists().then_some(()));
    follow_up_in_a_session(&mut client, &patch, "fix the docs");
    message_waits(&mut client, &patch);

    or_panic(client.pause(&patch), "patch.pause");
    or_panic(client.resume(&patch), "patch.resume");

    let argv = fixture.conductor_argv(2);
    let told = argv.last().cloned().unwrap_or_default();
    assert!(told.contains("fix the docs"), "{argv:?}");
}

#[test]
fn qa_a_conductor_that_exits_while_a_message_waits_is_told_it_as_it_opens_again() {
    let fixture = Fixture::new();
    let (asked, gone) = (fixture.root.join("asked"), fixture.root.join("gone"));
    fixture.conductor(&format!(
        "[ $m = 1 ] && {{ read -r line; submits question; : > {}; {}; exit 1; }}\n\
         submits again; stops done\nexec cat > /dev/null",
        asked.display(),
        until_exists(&gone),
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    type_into_conductor(&fixture, &mut client, &patch, "question");
    eventually("the Conductor is mid-turn", || asked.exists().then_some(()));
    follow_up_in_a_session(&mut client, &patch, "fix the docs");
    message_waits(&mut client, &patch);

    or_panic(fs::write(&gone, ""), "gone");

    eventually("the run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    let argv = fixture.conductor_argv(2);
    let told = argv.last().cloned().unwrap_or_default();
    assert!(told.contains("fix the docs"), "{argv:?}");
    // It was never a live run, so nobody had to be asked.
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 0);
}

#[test]
fn qa_a_background_task_that_ends_isnt_the_persons_continue() {
    let fixture = Fixture::new();
    // Real `claude` 2.1.357 starts a turn by itself when a background command
    // of an earlier one ends, and fires `UserPromptSubmit` for it.
    let notified = fixture.write_hook_lines(
        "notified",
        &[
            (
                "user-prompt-submit",
                serde_json::json!({"prompt": "<task-notification>\n<task-id>bz0r1h209</task-id>\n<status>completed</status>\n</task-notification>"}),
            ),
            (
                "stop",
                serde_json::json!({"last_assistant_message": "The build is done."}),
            ),
        ],
    );
    let (ended, told) = (fixture.root.join("ended"), fixture.root.join("told"));
    fixture.conductor(&format!(
        "submits work; stops 'Started the build.'\n{}\n{notified}\n: > {}\nexec cat > /dev/null",
        until_exists(&ended),
        told.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);

    or_panic(fs::write(&ended, ""), "ended");
    eventually("the turn is over", || told.exists().then_some(()));
    actor_went_round(&mut client, &patch);

    let persons: Vec<Value> = events_named(&fixture, &patch, "Answered")
        .into_iter()
        .filter(|event| event["by"]["kind"] == "person")
        .collect();
    assert!(persons.is_empty(), "{persons:?}");
}

#[test]
fn qa_a_resumed_turns_cost_leaves_out_the_session_before_it() {
    let fixture = Fixture::new();
    let cost = |file: &str, usd: f64| {
        fixture.write_hook_lines(
            file,
            &[(
                "statusline",
                serde_json::json!({"cost": {"total_cost_usd": usd}}),
            )],
        )
    };
    let asked = fixture.root.join("asked");
    // As real `claude` does: a resumed session's first status line has the cost
    // it had before.
    fixture.conductor(&format!(
        "[ $m = 1 ] && {{ submits one; stops one; {before}; read -r line; submits two; : > {asked}; exec cat > /dev/null; }}\n\
         {before}\nsubmits again; stops two; {after}\nexec cat > /dev/null",
        before = cost("cost-before", 0.5),
        after = cost("cost-after", 0.75),
        asked = asked.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);
    type_into_conductor(&fixture, &mut client, &patch, "two");
    eventually("the second turn began", || asked.exists().then_some(()));
    turn_is_live(&mut client, &patch);

    or_panic(client.pause(&patch), "patch.pause");
    or_panic(client.resume(&patch), "patch.resume");

    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    let id = terminal(&conductor_terminals(&fixture, &patch)[1]);
    let costs: Vec<Option<f64>> = recording_of(&fixture, id)
        .iter()
        .filter_map(|line| match &line.frame.kind {
            Some(pb_proto::FrameKind::Done(summary)) => Some(summary.cost_usd),
            _ => None,
        })
        .collect();
    assert_eq!(costs, [Some(0.25)]);
}

#[test]
fn qa_a_message_the_person_queues_while_the_daemons_waits_is_answered_first() {
    let fixture = Fixture::new();
    let (asked, release) = (fixture.root.join("asked"), fixture.root.join("release"));
    // The person's second message is submitted during the first's turn and gets
    // a turn of its own, which no hook announces.
    fixture.conductor(&format!(
        "read -r line\nsubmits question\n: > {}\nread -r line\nsubmits 'and this'\n{}\nstops answered\n\
         for i in 1 2 3 4 5 6 7 8; do printf .; sleep 0.5; done\nstops 'answered this'\n\
         {}\nsubmits docs; stops two\nexec cat > /dev/null",
        asked.display(),
        until_exists(&release),
        takes_a_paste(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    type_into_conductor(&fixture, &mut client, &patch, "question");
    eventually("the Conductor is mid-turn", || asked.exists().then_some(()));
    follow_up_in_a_session(&mut client, &patch, "the docs");
    message_waits(&mut client, &patch);
    type_into_conductor(&fixture, &mut client, &patch, "and this");

    or_panic(fs::write(&release, ""), "release");

    let handoff = eventually("the follow-up's run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    assert_eq!(handoff.text, "two\n");
    assert_eq!(pasted(&fixture), ["the docs"]);
}

#[test]
fn qa_an_interrupt_while_a_message_waits_ends_the_earlier_turn_and_sends_it() {
    let fixture = Fixture::new();
    let asked = fixture.root.join("asked");
    // The person's turn draws until an Esc, which ends it with no Stop.
    fixture.conductor(&format!(
        "read -r line\nsubmits question\nstty raw -echo\n: > {}\n\
         perl -e 'use IO::Select; $s = IO::Select->new(*STDIN); $| = 1; while (1) {{ print \".\"; if ($s->can_read(0.05)) {{ sysread(STDIN, $c, 1); last if $c eq \"\\e\" }} }}'\n\
         {}\nsubmits docs; stops two\nexec cat > /dev/null",
        asked.display(),
        takes_a_paste(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    type_into_conductor(&fixture, &mut client, &patch, "question");
    eventually("the Conductor is mid-turn", || asked.exists().then_some(()));
    follow_up_in_a_session(&mut client, &patch, "docs");
    message_waits(&mut client, &patch);

    or_panic(client.interrupt(&patch, None), "patch.interrupt");

    let handoff = eventually("the run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    assert_eq!(handoff.text, "two\n");
    assert_eq!(pasted(&fixture), ["docs"]);
}

// When a turn begins and ends, and whose it is (#450, inspect-2).

/// A pause between what must not happen and the look for it: each of the
/// patch's Conductors has fallen still, as one that waits on a dialog has.
fn conductor_fell_still(fixture: &Fixture, patch: &str) {
    let id = conductor_terminals(fixture, patch)
        .pop()
        .unwrap_or_else(|| panic!("no Conductor"));
    let path = fixture.home.join("recordings").join(format!("{id}.pbrec"));
    eventually("the Conductor is still for four seconds", || {
        let drew = fs::metadata(&path).ok()?.modified().ok()?;
        (drew.elapsed().ok()? > Duration::from_secs(4)).then_some(())
    });
}

/// The persons' answers in the patch's log.
fn persons_answers(fixture: &Fixture, patch: &str) -> Vec<Value> {
    events_named(fixture, patch, "Answered")
        .into_iter()
        .filter(|event| event["by"]["kind"] == "person")
        .collect()
}

/// A workflow patch whose Conductor runs `script` once the person typed
/// `question` into it, and touches `asked` when it is past it.
fn conductor_asked(fixture: &Fixture, client: &mut Client, script: &str) -> String {
    let asked = fixture.root.join("asked");
    fixture.conductor(&format!(
        "read -r line\nsubmits question\n: > {}\n{script}\nexec cat > /dev/null",
        asked.display()
    ));
    fixture.fake("true");
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), "check")),
        "patch.start",
    );
    client.ask_of(&patch);
    type_into_conductor(fixture, client, &patch, "question");
    eventually("the Conductor is mid-turn", || asked.exists().then_some(()));
    patch
}

#[test]
fn a_finished_session_from_before_the_conductor_isnt_done_again() {
    let fixture = Fixture::new();
    fixture.converse("Added the flag.");
    fixture.fake("true");
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);
    drop((client, daemon));
    // Its log as a daemon with no Conductor wrote it.
    let log = fixture.log_path(&patch);
    let kept: String = or_panic(fs::read_to_string(&log), "the log")
        .lines()
        .filter(|line| {
            !line.contains("\"TerminalOpened\"")
                && !line.contains("\"TerminalClosed\"")
                && !(line.contains("\"SessionBound\"") && line.contains("conductor"))
        })
        .map(|line| format!("{line}\n"))
        .collect();
    or_panic(fs::write(&log, kept), "the log");
    let before = fixture.conductor_launches();

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let argv = fixture.conductor_argv(before + 1);
    assert!(!argv.contains(&"--".to_string()), "{argv:?}");
    actor_went_round(&mut client, &patch);
    assert_eq!(events_of(&fixture, &patch, "RunSpawned"), 1);
    // What the person says next comes after the brief it was never told.
    or_panic(
        client.continue_with(&patch, "now the docs"),
        "patch.continue",
    );
    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    let typed = fixture.typed().join("\n");
    assert!(typed.contains("add a --json flag"), "{typed}");
    assert!(typed.contains("now the docs"), "{typed}");
}

#[test]
fn a_session_whose_claude_exits_before_it_begins_gets_the_brief_once_as_its_run() {
    let fixture = Fixture::new();
    fixture.conductor("[ $m = 1 ] && exit 1\nsubmits work; stops done\nexec cat > /dev/null");
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let patch = finished_session(&fixture, &mut client);

    actor_went_round(&mut client, &patch);
    assert_eq!(persons_answers(&fixture, &patch), Vec::<Value>::new());
    assert_eq!(events_of(&fixture, &patch, "RunSpawned"), 1);
    assert_eq!(fixture.conductor_launches(), 2);
}

#[test]
fn a_dialog_that_draws_nothing_gets_no_message() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let request =
        fixture.write_hook_lines("permission", &[("permission-request", publish_request())]);
    let got = fixture.root.join("got");
    // With less motion asked for, `claude` draws a dialog once and is still.
    let patch = conductor_asked(
        &fixture,
        &mut client,
        &format!(
            "{request}\necho 'Allow it?'\nread -r line\n: > {}",
            got.display()
        ),
    );

    follow_up_in_a_session(&mut client, &patch, "docs");
    message_waits(&mut client, &patch);
    conductor_fell_still(&fixture, &patch);
    actor_went_round(&mut client, &patch);

    assert!(!got.exists(), "the dialog was answered");
}

#[test]
fn a_turn_that_draws_nothing_gets_no_message_until_its_stop() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let release = fixture.root.join("release");
    let patch = conductor_asked(
        &fixture,
        &mut client,
        &format!(
            "{}\nstops answered\n{}\nsubmits docs; stops two",
            until_exists(&release),
            takes_a_paste(&fixture)
        ),
    );
    follow_up_in_a_session(&mut client, &patch, "docs");
    message_waits(&mut client, &patch);
    conductor_fell_still(&fixture, &patch);
    assert_eq!(pasted(&fixture), Vec::<String>::new());

    or_panic(fs::write(&release, ""), "release");

    let handoff = eventually("the run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    assert_eq!(handoff.text, "two\n");
}

#[test]
fn a_landed_patch_isnt_closed_under_a_turn_that_draws_nothing() {
    let fixture = Fixture::new();
    let asked = fixture.root.join("asked");
    fixture.conductor(&format!(
        "submits check\n: > {}\nexec cat > /dev/null",
        asked.display()
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let flow = format!(
        "name = \"Land\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = '''{}\necho x > landed.txt\ngit add landed.txt\ngit -c user.name=t -c user.email=t@t.invalid commit -q -m landed\ngit -C {} merge -q --ff-only \"$(git rev-parse HEAD)\"'''\n",
        until_exists(&asked),
        fixture.repo.display()
    );
    let patch = or_panic(
        client.start(fixture.start_params(&flow, "land it")),
        "patch.start",
    );
    eventually("the step is done", || {
        (runs_done(&fixture, &patch) == 1).then_some(())
    });

    conductor_fell_still(&fixture, &patch);
    actor_went_round(&mut client, &patch);

    assert!(fixture.remembers(&mut client, &patch));
}

#[test]
fn an_api_error_ends_the_conductors_turn_and_a_run_with_an_ask() {
    let fixture = Fixture::new();
    let failed = fixture.write_hook_lines(
        "failed",
        &[(
            "stop-failure",
            serde_json::json!({"error": "unknown", "last_assistant_message": "API Error: 400 nope"}),
        )],
    );
    fixture.conductor(&format!(
        "submits work; {failed}\n{}\nsubmits again; stops done\nexec cat > /dev/null",
        takes_a_paste(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    let ask = client.ask_of(&patch);

    assert_eq!(events_of(&fixture, &patch, "RunExited"), 1);
    let log = fixture.daemon_log();
    assert!(log.contains("API Error: 400 nope"), "{log}");
    or_panic(client.answer(ask.id, continue_on()), "Continue");
    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    assert_eq!(fixture.conductor_launches(), 1);
}

#[test]
fn a_queued_message_that_gets_its_own_turn_keeps_the_run_going_though_nothing_draws() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let queued = "printf '%s\\n' \"{\\\"type\\\":\\\"queue-operation\\\",\\\"operation\\\":\\\"$op\\\",\\\"timestamp\\\":\\\"$(perl -MPOSIX -MTime::HiRes=time -e '$t = time; printf \"%s.%03dZ\", strftime(\"%Y-%m-%dT%H:%M:%S\", gmtime $t), ($t - int $t) * 1000')\\\",\\\"content\\\":\\\"and the docs\\\"}\" >> \"$HOME/.claude/projects/fake/$sid.jsonl\"";
    let named = fixture.write_hook_lines(
        "named",
        &[(
            "statusline",
            serde_json::json!({"transcript_path": fixture
                .root
                .join("login/.claude/projects/fake/@TEXT@.jsonl")}),
        )],
    );
    fixture.conductor(&format!(
        "named() {{ {named}; }}\nsubmits work; named \"$sid\"\nop=enqueue; {queued}\nsubmits 'and the docs'\nstops one\nop=dequeue; {queued}\n{}\nstops both\nexec cat > /dev/null",
        until_exists(&release)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    turn_is_live(&mut client, &patch);

    conductor_fell_still(&fixture, &patch);
    assert_eq!(runs_done(&fixture, &patch), 0);
    or_panic(fs::write(&release, ""), "release");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
    assert_eq!(handoff.text, "both\n");
}

#[test]
fn a_sessions_first_run_on_a_login_screen_fails_with_an_ask_and_begins_late_as_nobodys() {
    let fixture = Fixture::new();
    let (login, told) = (fixture.root.join("login-done"), fixture.root.join("told"));
    fixture.conductor(&format!(
        "echo 'Select login method:'\n{}\nsubmits work; stops 'Did it.'\n: > {}\n{}\nsubmits again; stops 'Already done.'\nexec cat > /dev/null",
        until_exists(&login),
        told.display(),
        takes_a_paste(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("300"))]);
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    let ask = client.ask_of(&patch);

    let text = ask.text.clone().unwrap_or_default();
    assert!(text.contains("look at its terminal"), "{text}");
    assert_eq!(events_of(&fixture, &patch, "TerminalStarted"), 0);
    // The person logs in: the launch's own message is still the daemon's.
    or_panic(fs::write(&login, ""), "login");
    eventually("the turn is over", || told.exists().then_some(()));
    actor_went_round(&mut client, &patch);
    assert_eq!(persons_answers(&fixture, &patch), Vec::<Value>::new());
    or_panic(client.answer(ask.id, continue_on()), "Continue");
    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    assert_eq!(pasted(&fixture), ["work"]);
}

#[test]
fn a_run_that_waits_takes_its_restore_point_after_the_earlier_turn() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let release = fixture.root.join("release");
    let patch = conductor_asked(
        &fixture,
        &mut client,
        &format!(
            "{}\necho x > theirs.txt\nstops answered\n{}\nsubmits docs; stops two",
            until_exists(&release),
            takes_a_paste(&fixture)
        ),
    );
    follow_up_in_a_session(&mut client, &patch, "docs");
    message_waits(&mut client, &patch);

    or_panic(fs::write(&release, ""), "release");

    eventually("the run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    let started = events_named(&fixture, &patch, "TerminalStarted");
    let point = started
        .last()
        .and_then(|event| event["restore_point"].as_str())
        .unwrap_or_else(|| panic!("no restore point: {started:?}"));
    git(
        &fixture.repo,
        &["cat-file", "-e", &format!("{point}:theirs.txt")],
    );
}

#[test]
fn a_message_never_taken_is_sent_again_on_a_blank_continue() {
    let fixture = Fixture::new();
    fixture.conductor(&format!(
        "submits work; stops one\n{paste}\nread -r _\n{paste}\nsubmits docs; stops two\nexec cat > /dev/null",
        paste = takes_a_paste(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve_with(&[("PATCHBAY_TAKEN_WITHIN_MS", Path::new("2500"))]);
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);
    or_panic(client.continue_with(&patch, "docs"), "patch.continue");
    let ask = client.ask_of(&patch);

    or_panic(client.answer(ask.id, continue_on()), "Continue");

    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    assert_eq!(pasted(&fixture), ["docs", "docs"]);
}

// Queued messages and an Esc as the real `claude` 2.1.357 has them (#450, qa).

/// Shell functions for a Conductor's script: `named` tells the daemon where
/// the session's transcript is, and `queue <operation> [text]` appends a
/// `queue-operation` line to it, `interrupted` the line of a person's Esc.
fn queues(fixture: &Fixture) -> String {
    let named = fixture.write_hook_lines(
        "named",
        &[(
            "statusline",
            serde_json::json!({"transcript_path": fixture
                .root
                .join("login/.claude/projects/fake/@TEXT@.jsonl")}),
        )],
    );
    let line = r#"perl -MPOSIX -MTime::HiRes=time -e '$t = time; printf "{\"type\":\"queue-operation\",\"operation\":\"%s\",\"timestamp\":\"%s.%03dZ\",\"content\":\"%s\"}\n", $ARGV[0], strftime("%Y-%m-%dT%H:%M:%S", gmtime $t), ($t - int $t) * 1000, $ARGV[1]' "$1" "$2" >> "$HOME/.claude/projects/fake/$sid.jsonl""#;
    let cut = r#"perl -MPOSIX -MTime::HiRes=time -e '$t = time; printf "{\"type\":\"user\",\"timestamp\":\"%s.%03dZ\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"[Request interrupted by user]\"}]}}\n", strftime("%Y-%m-%dT%H:%M:%S", gmtime $t), ($t - int $t) * 1000' >> "$HOME/.claude/projects/fake/$sid.jsonl""#;
    format!(
        "tells() {{ {named}; }}\nnamed() {{ tells \"$sid\"; }}\nqueue() {{ {line}; }}\ninterrupted() {{ {cut}; }}"
    )
}

#[test]
fn qa_two_messages_queued_in_a_run_that_share_a_turn_end_it() {
    let fixture = Fixture::new();
    // `claude` answers all that waits in one turn: two `dequeue`s, one `Stop`.
    fixture.conductor(&format!(
        "{}\nsubmits work; named\n\
         queue enqueue second; submits second\nqueue enqueue third; submits third\n\
         stops one\nqueue dequeue; queue dequeue\nstops both\nexec cat > /dev/null",
        queues(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
    assert_eq!(handoff.text, "both\n");
}

#[test]
fn qa_a_follow_up_goes_after_two_queued_messages_that_shared_a_turn() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = conductor_asked(
        &fixture,
        &mut client,
        &format!(
            "{}\nnamed\nqueue enqueue second; submits second\nqueue enqueue third; submits third\n\
             stops one\nqueue dequeue; queue dequeue\nstops both\n{}\nsubmits docs; stops two",
            queues(&fixture),
            takes_a_paste(&fixture)
        ),
    );

    follow_up_in_a_session(&mut client, &patch, "docs");

    let handoff = eventually("the run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    assert_eq!(handoff.text, "two\n");
}

#[test]
fn qa_a_message_queued_after_an_esc_that_only_closed_a_dialog_is_part_of_the_run() {
    let fixture = Fixture::new();
    let (ready, escaped, release) = (
        fixture.root.join("ready"),
        fixture.root.join("escaped"),
        fixture.root.join("release"),
    );
    // `/status` opens over a turn, and Esc closes it: the turn goes on.
    fixture.conductor(&format!(
        "{}\nsubmits work; named\n: > {}\n{}\nqueue enqueue other; submits other\n\
         stops one\nqueue dequeue\n{}\nstops both\nexec cat > /dev/null",
        queues(&fixture),
        ready.display(),
        until_exists(&escaped),
        until_exists(&release)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    turn_is_live(&mut client, &patch);
    eventually("the dialog is open", || ready.exists().then_some(()));
    let id = terminal(&conductor_terminals(&fixture, &patch)[0]);
    or_panic(client.input(id, "\u{1b}"), "terminal.input");
    or_panic(fs::write(&escaped, ""), "escaped");

    conductor_fell_still(&fixture, &patch);
    assert_eq!(
        runs_done(&fixture, &patch),
        0,
        "done while its message is being answered"
    );
    or_panic(fs::write(&release, ""), "release");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
    assert_eq!(handoff.text, "both\n");
}

#[test]
fn qa_a_message_paused_between_its_typing_and_its_turn_is_told_again() {
    let fixture = Fixture::new();
    fixture.conductor(&format!(
        "[ $m = 1 ] && {{ submits work; stops one; {}; exec cat > /dev/null; }}\n\
         submits docs; stops two\nexec cat > /dev/null",
        takes_a_paste(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);
    or_panic(client.continue_with(&patch, "docs"), "patch.continue");
    eventually("it is typed", || {
        (pasted(&fixture) == ["docs"]).then_some(())
    });

    or_panic(client.pause(&patch), "patch.pause");
    or_panic(client.resume(&patch), "patch.resume");

    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    let argv = fixture.conductor_argv(2);
    assert_eq!(argv.last().map(String::as_str), Some("docs"), "{argv:?}");
    assert_eq!(events_of(&fixture, &patch, "RunSpawned"), 2);
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 0);
}

#[test]
fn qa_an_interrupt_before_a_typed_message_begins_is_refused_and_it_still_runs() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fixture.conductor(&format!(
        "submits work; stops one\n{}\n{}\nsubmits docs; stops two\nexec cat > /dev/null",
        takes_a_paste(&fixture),
        until_exists(&release)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);
    or_panic(client.continue_with(&patch, "docs"), "patch.continue");
    eventually("it is typed", || {
        (pasted(&fixture) == ["docs"]).then_some(())
    });

    let Err(refused) = client.interrupt(&patch, None) else {
        panic!("interrupted a run that hasn't begun")
    };

    assert_eq!(refused.code, code::RUN_NOT_LIVE, "{refused:?}");
    or_panic(fs::write(&release, ""), "release");
    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    assert_eq!(events_of(&fixture, &patch, "Interrupted"), 0);
}

#[test]
fn qa_an_interrupt_of_a_waiting_run_of_a_paused_patch_is_refused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = conductor_asked(&fixture, &mut client, "");
    follow_up_in_a_session(&mut client, &patch, "docs");
    message_waits(&mut client, &patch);
    or_panic(client.pause(&patch), "patch.pause");

    let Err(refused) = client.interrupt(&patch, None) else {
        panic!("interrupted a run that hasn't begun")
    };

    assert_eq!(refused.code, code::RUN_NOT_LIVE, "{refused:?}");
}

#[test]
fn qa_a_turn_typed_after_an_api_error_answers_the_runs_ask() {
    let fixture = Fixture::new();
    let failed = fixture.write_hook_lines(
        "failed",
        &[(
            "stop-failure",
            serde_json::json!({"last_assistant_message": "API Error: 529"}),
        )],
    );
    fixture.conductor(&format!(
        "submits work; {failed}\nread -r line\nsubmits \"$line\"; stops done\nexec cat > /dev/null"
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    client.ask_of(&patch);

    type_into_conductor(&fixture, &mut client, &patch, "try again");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    let answers = persons_answers(&fixture, &patch);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0]["via"], "terminal");
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 1);
    assert_eq!(fixture.conductor_launches(), 1);
}

#[test]
fn qa_a_slash_command_queued_before_a_waiting_message_isnt_taken_for_it() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let release = fixture.root.join("release");
    // Unlike plain text, a queued slash command submits only as its own turn
    // begins, a tenth of a second after the `Stop` before it. No slash here:
    // the fake's `submits` can't send one.
    let patch = conductor_asked(
        &fixture,
        &mut client,
        &format!(
            "{}\nnamed\nstty raw -echo\nqueue enqueue 'tidy up'\n{}\n\
             stops one\nqueue dequeue\nsleep 0.1\nsubmits 'tidy up'; stops tidied\n\
             {}\nsubmits docs; stops two",
            queues(&fixture),
            until_exists(&release),
            takes_a_paste(&fixture)
        ),
    );
    follow_up_in_a_session(&mut client, &patch, "docs");
    message_waits(&mut client, &patch);
    conductor_fell_still(&fixture, &patch);
    or_panic(fs::write(&release, ""), "release");

    let handoff = eventually("the run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    assert_eq!(handoff.text, "two\n");
}

/// A session run whose queued message got a turn of its own, which `then`
/// goes on with; a message typed later is answered with `last`.
fn queued_message_in_its_own_turn(fixture: &Fixture, then: &str) {
    fixture.conductor(&format!(
        "{}\nsubmits work; named\nqueue enqueue second; submits second\nstops one\n\
         queue dequeue\n{then}\nread -r line\nsubmits \"$line\"; stops last\nexec cat > /dev/null",
        queues(fixture)
    ));
    fixture.fake("true");
}

/// The run waits after an interrupt, and the next message ends it.
fn next_message_ends_the_run(fixture: &Fixture, client: &mut Client, patch: &str) {
    conductor_fell_still(fixture, patch);
    actor_went_round(client, patch);
    assert_eq!(runs_done(fixture, patch), 0, "done though interrupted");

    type_into_conductor(fixture, client, patch, "rather this");

    wait_for_runs_done(fixture, client, patch, 1);
    let handoff = or_panic(client.handoff(patch, "p1/session#1"), "patch.handoff");
    assert_eq!(handoff.text, "last\n");
}

#[test]
fn an_esc_in_a_queued_messages_turn_keeps_the_run_live() {
    let fixture = Fixture::new();
    queued_message_in_its_own_turn(&fixture, "interrupted");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    eventually("the interrupt is recorded", || {
        (events_of(&fixture, &patch, "Interrupted") == 1).then_some(())
    });

    next_message_ends_the_run(&fixture, &mut client, &patch);
}

#[test]
fn patch_interrupt_in_a_queued_messages_turn_keeps_the_run_live() {
    let fixture = Fixture::new();
    let ready = fixture.root.join("ready");
    queued_message_in_its_own_turn(
        &fixture,
        &format!(
            "stty raw -echo; : > {}\ndd bs=1 count=1 > /dev/null 2>&1; stty sane -echo; interrupted",
            ready.display()
        ),
    );
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    eventually("the second turn is on", || ready.exists().then_some(()));
    turn_is_live(&mut client, &patch);

    or_panic(client.interrupt(&patch, None), "patch.interrupt");

    next_message_ends_the_run(&fixture, &mut client, &patch);
    assert_eq!(events_of(&fixture, &patch, "Interrupted"), 1);
}

#[test]
fn a_background_tasks_turn_before_the_launchs_message_isnt_the_runs() {
    let fixture = Fixture::new();
    let (told, release) = (fixture.root.join("told"), fixture.root.join("release"));
    fixture.conductor(&format!(
        "submits '<task-notification>'; stops noted\n: > {}\n{}\n\
         submits work; stops one\nexec cat > /dev/null",
        told.display(),
        until_exists(&release)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    eventually("the task's turn is over", || told.exists().then_some(()));
    actor_went_round(&mut client, &patch);
    assert_eq!(events_of(&fixture, &patch, "TerminalStarted"), 0);
    or_panic(fs::write(&release, ""), "release");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
    assert_eq!(handoff.text, "one\n");
    assert_eq!(persons_answers(&fixture, &patch), Vec::<Value>::new());
}

#[test]
fn a_queued_message_is_answered_after_an_api_error_told_late() {
    let fixture = Fixture::new();
    let failed = fixture.write_hook_lines(
        "failed",
        &[(
            "stop-failure",
            serde_json::json!({"last_assistant_message": "API Error: 529"}),
        )],
    );
    // `claude` doesn't wait for the `StopFailure` hook before it goes on.
    fixture.conductor(&format!(
        "{}\nsubmits work; named\nqueue enqueue second; submits second\n\
         queue dequeue; {failed}\nsleep 0.5\nstops both\nexec cat > /dev/null",
        queues(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
    assert_eq!(handoff.text, "both\n");
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 0);
}

#[test]
fn a_queued_command_claude_runs_itself_ends_the_run_with_the_last_reply() {
    let fixture = Fixture::new();
    // `/compact` leaves the queue, and no hook ever tells of it.
    fixture.conductor(&format!(
        "{}\nsubmits work; named\nqueue enqueue /compact\nstops one\nqueue dequeue\n\
         exec cat > /dev/null",
        queues(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
    assert_eq!(handoff.text, "one\n");
}

// Orders of the real `claude` 2.1.358 (#450, qa).

/// A shell function for a Conductor's script: `writes <json>` appends a line
/// with those fields and the time to the session's transcript.
fn writes_lines() -> &'static str {
    r#"writes() { perl -MPOSIX -MTime::HiRes=time -e '$t = time; printf "{\"timestamp\":\"%s.%03dZ\",%s}\n", strftime("%Y-%m-%dT%H:%M:%S", gmtime $t), ($t - int $t) * 1000, $ARGV[0]' "$1" >> "$HOME/.claude/projects/fake/$sid.jsonl"; }"#
}

#[test]
fn qa_a_stop_that_the_repos_own_hook_blocks_doesnt_end_the_run() {
    let fixture = Fixture::new();
    // `claude` runs every `Stop` hook beside Patchbay's. One that blocks sends
    // it on with no `UserPromptSubmit`, and the turn stops a second time.
    fixture.conductor(&format!(
        "{}\nsubmits work; named\nstopping one\nsleep 0.3\n\
         writes '\"type\":\"user\",\"isMeta\":true,\"message\":{{\"role\":\"user\",\"content\":\"Stop hook feedback:\\\\n[test.sh]: tests fail\"}},\"hookFeedback\":{{\"event\":\"Stop\",\"text_at\":20}}'\n\
         writes '\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\"hookCount\":2,\"hookErrors\":[\"[test.sh]: tests fail\"],\"preventedContinuation\":false'\n\
         echo fixed > fixed.txt\nstopping two\n\
         writes '\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\"hookCount\":2,\"hookErrors\":[],\"preventedContinuation\":false'\n\
         writes '\"type\":\"system\",\"subtype\":\"turn_duration\",\"durationMs\":900'\n\
         exec cat > /dev/null",
        queues(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
    assert_eq!(handoff.text, "two\n");
}

/// The command that sends a `StopFailure`.
fn fails_with_an_api_error(fixture: &Fixture) -> String {
    fixture.write_hook_lines(
        "failed",
        &[(
            "stop-failure",
            serde_json::json!({"last_assistant_message": "API Error: 529"}),
        )],
    )
}

#[test]
fn qa_an_api_error_told_after_a_background_tasks_turn_began_ends_the_run() {
    let fixture = Fixture::new();
    // The task ended during the turn that fails: its own turn is next, and
    // `claude` doesn't wait for the `StopFailure` hook.
    fixture.conductor(&format!(
        "{}\nsubmits work; named\nqueue enqueue '<task-notification>'\n\
         queue dequeue; {}\nsubmits '<task-notification>'; stops noted\nexec cat > /dev/null",
        queues(&fixture),
        fails_with_an_api_error(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    client.ask_of(&patch);

    assert_eq!(events_of(&fixture, &patch, "RunExited"), 1);
}

#[test]
fn qa_an_api_error_in_a_queued_commands_turn_leaves_the_message_behind_it_to_the_run() {
    let fixture = Fixture::new();
    // The command and the message were both queued in the first turn, and each
    // gets a turn of its own.
    fixture.conductor(&format!(
        "{}\nsubmits work; named\nqueue enqueue /tidy\nsubmits second; queue enqueue second\n\
         stops one\nqueue dequeue; submits /tidy\nqueue dequeue; {}\nsleep 0.5\nstops both\n\
         exec cat > /dev/null",
        queues(&fixture),
        fails_with_an_api_error(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    assert_eq!(events_of(&fixture, &patch, "RunExited"), 0);
    let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
    assert_eq!(handoff.text, "both\n");
}

// The turn's end is the end of its `Stop` hooks (#450).

#[test]
fn a_message_waits_while_the_repos_own_stop_hooks_run() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let release = fixture.root.join("release");
    let patch = conductor_asked(
        &fixture,
        &mut client,
        &format!(
            "stopping answered\n{}\nhooks_ran\n{}\nsubmits docs; stops two",
            until_exists(&release),
            takes_a_paste(&fixture)
        ),
    );
    follow_up_in_a_session(&mut client, &patch, "docs");
    message_waits(&mut client, &patch);
    conductor_fell_still(&fixture, &patch);
    assert_eq!(pasted(&fixture), Vec::<String>::new());

    or_panic(fs::write(&release, ""), "release");

    let handoff = eventually("the run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    assert_eq!(handoff.text, "two\n");
}

#[test]
fn an_esc_while_the_stop_hooks_run_keeps_the_run_live() {
    let fixture = Fixture::new();
    fixture.conductor(&format!(
        "{}\nsubmits work; stopping one; interrupted\nread -r line\nsubmits \"$line\"; stops last\n\
         exec cat > /dev/null",
        queues(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    eventually("the interrupt is recorded", || {
        (events_of(&fixture, &patch, "Interrupted") == 1).then_some(())
    });

    next_message_ends_the_run(&fixture, &mut client, &patch);
}

#[test]
fn a_message_sent_right_after_a_turns_end_is_a_run_of_its_own() {
    let fixture = Fixture::new();
    fixture.conductor("submits work; stops one; submits more; stops two\nexec cat > /dev/null");
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    wait_for_runs_done(&fixture, &mut client, &patch, 2);

    for (run, reply) in [("p1/session#1", "one\n"), ("p1/session#2", "two\n")] {
        let handoff = or_panic(client.handoff(&patch, run), "patch.handoff");
        assert_eq!(handoff.text, reply);
    }
}

#[test]
fn a_conductor_that_exits_right_after_a_turns_end_leaves_its_run_done() {
    let fixture = Fixture::new();
    fixture.conductor("[ $m = 1 ] && { submits work; stops one; exit 1; }\nexec cat > /dev/null");
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    assert_eq!(events_of(&fixture, &patch, "RunExited"), 0);
}

#[test]
fn a_conductor_that_exits_after_a_stop_hook_sent_it_on_leaves_its_run_exited() {
    let fixture = Fixture::new();
    fixture.conductor(
        "[ $m = 1 ] || exec cat > /dev/null\nsubmits work; stopping one\n\
         writes '\"type\":\"user\",\"isMeta\":true,\"message\":{\"content\":\"tests fail\"},\"hookFeedback\":{\"event\":\"Stop\"}'\n\
         hooks_ran\nexit 1",
    );
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    client.ask_of(&patch);

    assert_eq!(events_of(&fixture, &patch, "RunExited"), 1);
    assert_eq!(runs_done(&fixture, &patch), 0);
}

/// A Follow up sent while the Conductor's `script` goes on gets its turn once
/// `claude` is idle.
fn follow_up_goes_after(fixture: &Fixture, script: &str) {
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = conductor_asked(
        fixture,
        &mut client,
        &format!(
            "{}\n{script}\n{}\nsubmits docs; stops two",
            queues(fixture),
            takes_a_paste(fixture)
        ),
    );

    follow_up_in_a_session(&mut client, &patch, "docs");

    let handoff = eventually("the run is done", || {
        client.handoff(&patch, "p2/session#1").ok()
    });
    assert_eq!(handoff.text, "two\n");
}

#[test]
fn qa_a_follow_up_goes_after_a_prompt_that_the_repos_own_hook_blocked() {
    let fixture = Fixture::new();
    // `claude` puts the prompt back into the input box: no turn, no `Stop`.
    follow_up_goes_after(
        &fixture,
        r#"writes '"type":"system","subtype":"informational","content":"UserPromptSubmit operation blocked by hook:\\n[ups.sh]: no secrets\\n\\n\\nOriginal prompt: check","preventContinuation":true,"promptSubmitEnding":{"ending":{"kind":"blocked_by_hook","reason":"no secrets"},"promptKept":false}'"#,
    );
}

#[test]
fn qa_a_follow_up_goes_after_a_resume_into_a_session_that_left_something_queued() {
    let fixture = Fixture::new();
    // That session's `claude` was killed with a message in its queue, which
    // `/resume` doesn't bring back.
    follow_up_goes_after(
        &fixture,
        r#"stops one; sid=99999999-9999-4999-8999-999999999999; begins
printf '%s\n' '{"type":"queue-operation","operation":"enqueue","timestamp":"2026-01-01T00:00:00.000Z","content":"left over"}' >> "$HOME/.claude/projects/fake/$sid.jsonl"
named"#,
    );
}

#[test]
fn qa_a_follow_up_goes_after_a_resume_into_a_session_with_an_empty_queue() {
    let fixture = Fixture::new();
    follow_up_goes_after(
        &fixture,
        r#"stops one; sid=99999999-9999-4999-8999-999999999999; begins
printf '%s\n' '{"type":"queue-operation","operation":"enqueue","timestamp":"2026-01-01T00:00:00.000Z","content":"old"}' '{"type":"queue-operation","operation":"dequeue","timestamp":"2026-01-01T00:00:01.000Z"}' '{"type":"user","message":{"content":"old"},"timestamp":"2026-01-01T00:00:01.100Z"}' '{"type":"system","subtype":"stop_hook_summary","timestamp":"2026-01-01T00:00:02.000Z"}' >> "$HOME/.claude/projects/fake/$sid.jsonl"
named"#,
    );
}

// A Conductor that changes its session, and a message a hook refuses (#450).

/// Shell functions for a Conductor's script: `session_ended` sends its
/// `SessionEnd`, `costs <usd>` a status line of the session `$sid`, and
/// `used <tokens> <time>` writes an API answer to its transcript.
fn sessions(fixture: &Fixture) -> String {
    let transcript = fixture.transcript();
    let ended = fixture.write_hook_lines(
        "ended",
        &[(
            "session-end",
            serde_json::json!({"session_id": "@SID@", "transcript_path": transcript}),
        )],
    );
    let costs = fixture.write_hook_lines(
        "costs",
        &[(
            "statusline",
            serde_json::json!({"session_id": "@SID@", "transcript_path": transcript,
                "cost": {"total_cost_usd": 12345.0}}),
        )],
    );
    let costs = costs.replace("sed \"", "sed \"s/12345.0/$1/; ");
    format!(
        "session_ended() {{ {ended}; }}\ncosts() {{ {costs}; }}\n\
         used() {{ printf '{{\"type\":\"assistant\",\"timestamp\":\"%s\",\"message\":{{\"id\":\"m%s\",\"usage\":{{\"input_tokens\":1,\"output_tokens\":%s}}}}}}\\n' \"$2\" \"$1\" \"$1\" >> \"$HOME/.claude/projects/fake/$sid.jsonl\"; }}"
    )
}

/// What the `done` frame of the patch's only Conductor's first run counts.
fn used_by_the_run(fixture: &Fixture, patch: &str) -> (Option<f64>, Option<u32>, Option<u64>) {
    let id = terminal(&conductor_terminals(fixture, patch)[0]);
    recording_of(fixture, id)
        .iter()
        .find_map(|line| match &line.frame.kind {
            Some(pb_proto::FrameKind::Done(done)) => {
                Some((done.cost_usd, done.turns, done.output_tokens))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no done frame"))
}

#[test]
fn a_clear_queued_while_the_stop_hooks_run_ends_the_run_with_its_use() {
    // 2.1.358 mostly writes the summary first; `SessionEnd` can come before it.
    for end in [
        "hooks_ran; queue dequeue; sleep 0.6; session_ended",
        "hooks_ran; queue dequeue; session_ended",
        "queue dequeue; session_ended; hooks_ran",
    ] {
        let fixture = Fixture::new();
        fixture.conductor(&format!(
            "{}\n{}\nsubmits work; costs 0.25; used 30 2030-01-01T00:00:00Z\nstopping one\n\
             queue enqueue /clear\n{end}\n\
             sid=99999999-9999-4999-8999-999999999999; begins; costs 0\nexec cat > /dev/null",
            queues(&fixture),
            sessions(&fixture)
        ));
        fixture.fake("true");
        let _daemon = fixture.serve();
        let mut client = fixture.connect();
        let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

        wait_for_runs_done(&fixture, &mut client, &patch, 1);

        let handoff = or_panic(client.handoff(&patch, "p1/session#1"), "patch.handoff");
        assert_eq!(handoff.text, "one\n", "{end}");
        assert_eq!(
            used_by_the_run(&fixture, &patch),
            (Some(0.25), Some(1), Some(30)),
            "{end}"
        );
    }
}

#[test]
fn a_run_that_resumes_an_old_session_counts_only_its_own_use() {
    let fixture = Fixture::new();
    // An Esc, then `/resume`, whose first status line has the old cost.
    fixture.conductor(&format!(
        "{}\n{}\nsubmits work; costs 0.25; used 30 2030-01-01T00:00:00Z; interrupted; sleep 0.5\n\
         session_ended\nsid=99999999-9999-4999-8999-999999999999; begins\n\
         used 7777 2026-01-01T00:00:00Z; costs 5\n\
         submits more; used 40 2030-01-01T00:00:00Z; costs 5.5; stops two\nexec cat > /dev/null",
        queues(&fixture),
        sessions(&fixture)
    ));
    fixture.fake("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    assert_eq!(
        used_by_the_run(&fixture, &patch),
        (Some(0.75), Some(2), Some(70))
    );
}

/// The line of a prompt that a `UserPromptSubmit` hook blocks.
const REFUSES: &str = r#"writes '"type":"system","subtype":"informational","content":"UserPromptSubmit operation blocked by hook:\\nno secrets","promptSubmitEnding":{"ending":{"kind":"blocked_by_hook","reason":"no secrets"},"promptKept":false}'"#;

/// The run ends with an ask, and the log says why the message got no turn.
fn ends_refused(fixture: &Fixture, client: &mut Client, patch: &str) {
    client.ask_of(patch);

    assert_eq!(events_of(fixture, patch, "RunExited"), 1);
    let log = fixture.daemon_log();
    assert!(log.contains("refused the message: no secrets"), "{log}");
}

#[test]
fn a_typed_message_that_a_hook_refuses_ends_its_run_with_an_ask() {
    // `claude` may write the line before Patchbay's hook is heard.
    for submits in [
        format!("submits secret; {REFUSES}"),
        format!("{REFUSES}; submits secret"),
    ] {
        let fixture = Fixture::new();
        fixture.conductor(&format!(
            "submits work; stops one\nread -r line\n{submits}\nexec cat > /dev/null"
        ));
        fixture.fake("true");
        let _daemon = fixture.serve();
        let mut client = fixture.connect();
        let patch = finished_session(&fixture, &mut client);

        type_into_conductor(&fixture, &mut client, &patch, "secret");

        ends_refused(&fixture, &mut client, &patch);
    }
}

#[test]
fn a_message_of_the_daemons_that_a_hook_refuses_ends_its_run_with_an_ask() {
    for submits in [
        format!("submits secret; {REFUSES}"),
        format!("{REFUSES}; submits secret"),
    ] {
        let fixture = Fixture::new();
        fixture.conductor(&format!(
            "submits work; stops one\n{}\n{submits}\nexec cat > /dev/null",
            takes_a_paste(&fixture)
        ));
        fixture.fake("true");
        let _daemon = fixture.serve();
        let mut client = fixture.connect();
        let patch = finished_session(&fixture, &mut client);

        or_panic(client.continue_with(&patch, "secret"), "patch.continue");

        ends_refused(&fixture, &mut client, &patch);
    }
}

// The Conductor's actions and the patch title (#442, D53).

impl Fixture {
    /// Has every Conductor note its token under its patch's id; call after
    /// the fake `claude` is written.
    fn noting_tokens(&self) {
        let script = or_panic(
            fs::read_to_string(self.root.join("conductor.sh")),
            "the Conductor's script",
        );
        let calls = self.root.join("calls");
        self.conductor(&format!(
            "printf '%s' \"$PATCHBAY_TOKEN\" > {calls}/noting-$m\n\
             mv {calls}/noting-$m {calls}/token-$PATCHBAY_CONDUCTOR\n\
             {script}",
            calls = calls.display()
        ));
    }

    /// A connection that is `patch`'s Conductor, as its `patchbay mcp` is.
    fn as_conductor(&self, patch: &str) -> Client {
        let path = self.root.join("calls").join(format!("token-{patch}"));
        let token = eventually("the Conductor noted its token", || {
            fs::read_to_string(&path).ok()
        });
        let mut client = self.connect();
        let line = client.call(Method::Initialize(InitializeParams {
            client: "patchbay-mcp".to_string(),
            protocol_version: PROTOCOL_VERSION,
            token: Some(token),
        }));
        assert!(matches!(line, Line::Response(_)), "initialize: {line:?}");
        client
    }
}

impl Client {
    fn rename(&mut self, patch: &str, title: &str) -> Result<PatchSummary, RpcError> {
        self.summary(Method::PatchRename(pb_proto::PatchRename {
            patch: patch_id(patch),
            title: title.to_string(),
        }))
    }

    fn refusal_of(&mut self, method: Method) -> RpcError {
        match self.call(method) {
            Line::Error(error) => error.error,
            other => panic!("not refused: {other:?}"),
        }
    }
}

/// A patch waiting on its `next` ask, whose Conductor noted its token.
fn patch_at_its_ask(fixture: &Fixture, client: &mut Client, brief: &str) -> String {
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("true"), brief)),
        "patch.start",
    );
    client.ask_of(&patch);
    patch
}

/// Who and through what the log's events of `kind` were recorded.
fn actors(fixture: &Fixture, patch: &str, kind: &str) -> Vec<(String, String)> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    events_named(fixture, patch, kind)
        .iter()
        .map(|event| (text(&event["by"]["kind"]), text(&event["via"])))
        .collect()
}

fn by_conductor_via_mcp() -> (String, String) {
    ("conductor".to_string(), "mcp".to_string())
}

fn waiting_fixture() -> Fixture {
    let fixture = Fixture::new();
    fixture.fake("true");
    fixture.noting_tokens();
    fixture
}

#[test]
fn a_conductor_token_makes_the_connection_its_patchs_conductor() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = patch_at_its_ask(&fixture, &mut client, "one");

    let mut conductor = fixture.as_conductor(&patch);
    let summary = or_panic(conductor.rename(&patch, "Rate limit the API"), "rename");

    assert_eq!(summary.title.as_deref(), Some("Rate limit the API"));
    let titled = events_named(&fixture, &patch, "PatchTitled");
    assert_eq!(titled.len(), 1);
    assert_eq!(titled[0]["by"]["kind"], "conductor", "{titled:?}");
}

#[test]
fn the_conductor_answers_an_ask_on_its_own_patch_by_conductor() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = patch_at_its_ask(&fixture, &mut client, "one");
    let ask = client.ask_of(&patch).id;

    let mut conductor = fixture.as_conductor(&patch);
    or_panic(
        conductor.answer(ask, AnswerAction::Rerun { from_start: false }),
        "ask.answer",
    );

    assert_eq!(
        actors(&fixture, &patch, "Answered"),
        [by_conductor_via_mcp()]
    );
}

#[test]
fn the_conductor_continues_and_follows_up_its_own_patch() {
    let fixture = Fixture::new();
    fixture.fake_session("Added the flag.");
    fixture.noting_tokens();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = finished_session(&fixture, &mut client);
    let mut conductor = fixture.as_conductor(&patch);

    or_panic(
        conductor.continue_with(&patch, "and the docs"),
        "patch.continue",
    );
    wait_for_runs_done(&fixture, &mut client, &patch, 2);
    // A session phases a patch once, and only a person goes past that (D22).
    let flow = WorkflowSource {
        text: AGENT.to_string(),
        path: "flow.toml".to_string(),
    };
    or_panic(
        conductor.follow_up(&patch, Some(flow), "and a test"),
        "patch.follow_up",
    );

    assert_eq!(events_of(&fixture, &patch, "PhaseStarted"), 2);
    assert_eq!(
        actors(&fixture, &patch, "Answered"),
        [by_conductor_via_mcp(), by_conductor_via_mcp()]
    );
}

#[test]
fn the_conductor_interrupts_a_run_of_its_own_patch() {
    let fixture = Fixture::new();
    fake_until_interrupted(&fixture, "");
    fixture.noting_tokens();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let ready = fixture.root.join("calls/ready");
    eventually("claude waits", || ready.exists().then_some(()));

    let mut conductor = fixture.as_conductor(&patch);
    or_panic(conductor.interrupt(&patch, None), "patch.interrupt");

    client.ask_of(&patch);
    let interrupted = events_named(&fixture, &patch, "Interrupted");
    assert_eq!(interrupted.len(), 1);
    assert_eq!(interrupted[0]["by"]["kind"], "conductor", "{interrupted:?}");
}

#[test]
fn the_conductor_acting_on_another_patch_is_other_patch() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let own = patch_at_its_ask(&fixture, &mut client, "one");
    let other = patch_at_its_ask(&fixture, &mut client, "two");
    let ask = client.ask_of(&other).id;
    let mut conductor = fixture.as_conductor(&own);
    let patch = patch_id(&other);
    let events = fixture.log_types(&other);

    let calls = [
        Method::PatchRename(pb_proto::PatchRename {
            patch,
            title: "Not mine".to_string(),
        }),
        Method::PatchContinue(pb_proto::PatchContinue {
            patch,
            text: "go".to_string(),
        }),
        Method::PatchFollowUp(pb_proto::PatchFollowUp {
            patch,
            workflow: None,
            text: "go".to_string(),
        }),
        Method::PatchInterrupt(PatchInterrupt::new(patch, None)),
        Method::AskAnswer(AskAnswer {
            ask,
            choice: None,
            text: None,
            action: Some(continue_on()),
            review: None,
            confirm: false,
        }),
    ];
    for call in calls {
        let error = conductor.refusal_of(call.clone());

        assert_eq!(error.code, code::OTHER_PATCH, "{call:?}: {error:?}");
        assert_eq!(
            error.data,
            Some(pb_proto::ErrorData::OtherPatch { patch }),
            "{call:?}"
        );
    }
    assert_eq!(fixture.log_types(&other), events);
}

#[test]
fn the_conductor_cannot_close_or_pause() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let own = patch_at_its_ask(&fixture, &mut client, "one");
    let ask = client.ask_of(&own).id;
    let mut conductor = fixture.as_conductor(&own);
    let patch = patch_id(&own);
    let events = fixture.log_types(&own);
    let close = AnswerAction::Close {
        resolution: Resolution::Done,
        cleanup: Cleanup::Keep,
    };

    let calls = [
        Method::PatchPause { patch },
        Method::PatchResume { patch },
        Method::PatchReopen { patch },
        Method::PatchForget { patch },
        Method::PatchClose(pb_proto::PatchClose {
            patch,
            resolution: Resolution::Done,
            cleanup: Cleanup::Keep,
            confirm: false,
        }),
        Method::AskAnswer(AskAnswer {
            ask,
            choice: None,
            text: None,
            action: Some(close),
            review: None,
            confirm: false,
        }),
    ];
    for call in calls {
        let error = conductor.refusal_of(call.clone());

        assert_eq!(error.code, code::INVALID_PARAMS, "{call:?}: {error:?}");
    }
    assert_eq!(fixture.log_types(&own), events);
    assert_eq!(fixture.patch_dirs(), 1);
}

#[test]
fn the_conductor_reads_any_patch() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let own = patch_at_its_ask(&fixture, &mut client, "one");
    let other = patch_at_its_ask(&fixture, &mut client, "two");
    let mut conductor = fixture.as_conductor(&own);
    let patch = patch_id(&other);

    assert_eq!(conductor.list().len(), 2);
    assert_eq!(conductor.asks().len(), 2);
    for call in [
        Method::PatchGet { patch },
        Method::PatchDiff(pb_proto::PatchDiff::new(patch, None)),
    ] {
        let line = conductor.call(call);

        assert!(matches!(line, Line::Response(_)), "{line:?}");
    }
}

#[test]
fn patch_rename_from_the_app_is_by_person() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = patch_at_its_ask(&fixture, &mut client, "one");
    let mut app = fixture.connect();
    app.initialize("patchbay-app");

    or_panic(app.rename(&patch, "The person's words"), "rename");
    let refused = fixture.as_conductor(&patch).rename(&patch, "Other words");

    assert_eq!(
        refused.map_err(|error| error.code),
        Err(code::INVALID_PARAMS)
    );
    let titled = events_named(&fixture, &patch, "PatchTitled");
    assert_eq!(titled.len(), 1);
    assert_eq!(titled[0]["by"]["kind"], "person", "{titled:?}");
}

#[test]
fn the_summary_carries_the_title() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = patch_at_its_ask(&fixture, &mut client, "one");
    assert_eq!(client.listed(&patch).title, None);

    or_panic(client.rename(&patch, "  Rate limit the API "), "rename");

    let title = Some("Rate limit the API".to_string());
    assert_eq!(client.listed(&patch).title, title);
    assert_eq!(
        or_panic(client.get(&patch), "patch.get").summary.title,
        title
    );
}

/// The Conductor titles its patch during its first turn, which is a run.
#[test]
fn a_rename_is_recorded_while_a_run_is_live() {
    let fixture = Fixture::new();
    fake_until_interrupted(&fixture, "");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let ready = fixture.root.join("calls/ready");
    eventually("claude waits", || ready.exists().then_some(()));

    let summary = or_panic(client.rename(&patch, "While it runs"), "rename");

    assert_eq!(summary.title.as_deref(), Some("While it runs"));
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 0);
    assert_eq!(
        client.listed(&patch).title.as_deref(),
        Some("While it runs")
    );
}

// qa (#442)

/// A session whose Conductor's first turn never ends: where its MCP calls
/// come from.
fn session_in_its_first_turn(fixture: &Fixture, client: &mut Client) -> String {
    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );
    eventually("the first turn is live", || {
        (events_of(fixture, &patch, "TerminalStarted") == 1).then_some(())
    });
    patch
}

fn fixture_in_a_turn() -> Fixture {
    let fixture = Fixture::new();
    fixture.conductor(
        "message=; seen=\n\
         for a in \"$@\"; do [ \"$seen\" ] && message=$a; [ \"$a\" = -- ] && seen=1; done\n\
         submits \"$message\"\n\
         exec cat > /dev/null",
    );
    fixture.fake("true");
    fixture.noting_tokens();
    fixture
}

#[test]
fn qa_the_conductor_titles_the_patch_during_its_first_session_turn() {
    let fixture = fixture_in_a_turn();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = session_in_its_first_turn(&fixture, &mut client);
    let mut conductor = fixture.as_conductor(&patch);

    let summary = or_panic(conductor.rename(&patch, "Add a JSON flag"), "rename");

    assert_eq!(summary.title.as_deref(), Some("Add a JSON flag"));
}

#[test]
#[ignore = "#431: the owner decides how a follow-up asked during a session turn starts"]
fn qa_the_conductor_starts_a_workflow_from_a_turn_of_its_session() {
    let fixture = fixture_in_a_turn();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = session_in_its_first_turn(&fixture, &mut client);
    let mut conductor = fixture.as_conductor(&patch);
    let flow = WorkflowSource {
        text: shell_flow("true"),
        path: "flow.toml".to_string(),
    };

    // The person typed "run that workflow": this call is inside that turn.
    let started = conductor.follow_up(&patch, Some(flow), "run it");

    assert!(started.is_ok(), "{started:?}");
}

#[test]
fn qa_a_rename_does_not_wait_for_a_shell_step() {
    let fixture = waiting_fixture();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let flow = shell_flow(&until_exists(&release));
    let patch = or_panic(
        client.start(fixture.start_params(&flow, "one")),
        "patch.start",
    );
    eventually("the step runs", || {
        (events_of(&fixture, &patch, "TerminalStarted") == 1).then_some(())
    });

    let summary = or_panic(client.rename(&patch, "While it runs"), "rename");

    assert_eq!(summary.title.as_deref(), Some("While it runs"));
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 0);
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_the_conductor_answers_a_live_steps_permission_by_conductor() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fake_gated(&fixture, &release);
    fixture.noting_tokens();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let hook = request_permission(worker(&fixture, 1));
    let ask = client.ask_of(&patch);
    let mut conductor = fixture.as_conductor(&patch);

    or_panic(
        answer_permission(&mut conductor, ask.id, "allow", None),
        "ask.answer",
    );

    let reply = hook_reply(hook).expect("a decision");
    assert_eq!(reply["hookSpecificOutput"]["decision"]["behavior"], "allow");
    assert_eq!(
        actors(&fixture, &patch, "Answered"),
        [by_conductor_via_mcp()]
    );
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn qa_a_rename_leaves_a_paused_patch_paused_and_a_resume_still_works() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = patch_at_its_ask(&fixture, &mut client, "one");
    let id = patch_id(&patch);
    or_panic(
        client.summary(Method::PatchPause { patch: id }),
        "patch.pause",
    );

    let renamed = or_panic(client.rename(&patch, "While paused"), "rename");
    let resumed = or_panic(
        client.summary(Method::PatchResume { patch: id }),
        "patch.resume",
    );

    assert_eq!(renamed.status, pb_proto::PatchStatus::Paused);
    assert_ne!(resumed.status, pb_proto::PatchStatus::Paused);
    assert_eq!(resumed.title.as_deref(), Some("While paused"));
}

#[test]
fn renaming_a_stuck_patch_carries_it_again_and_lists_it_unstuck() {
    let fixture = Fixture::new();
    let patch = fixture.patch_cut_off("stuck");
    fixture.lock_log(&patch);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    eventually("the patch is stuck", || {
        client.listed(&patch).stuck.map(drop)
    });
    fixture.unlock_log(&patch);

    let renamed = or_panic(client.rename(&patch, "Unstuck"), "patch.rename");

    assert!(renamed.stuck.is_none(), "{renamed:?}");
    assert!(client.listed(&patch).stuck.is_none());
}

// #443: the workflow's `[conductor]` table and milestone notes.

/// A workflow of one shell step `test`, labelled `Check`, that runs `command`,
/// with `conductor`'s lines as its `[conductor]` table.
fn conducted(conductor: &str, command: &str) -> String {
    format!(
        "name = \"Check\"\nstart = \"test\"\n\n[conductor]\n{conductor}\n[[step]]\nid = \"test\"\nlabel = \"Check\"\nkind = \"shell\"\ncommand = '''{command}'''\n"
    )
}

/// Shell that waits for `file` to be there.
fn until(file: &Path) -> String {
    format!("while [ ! -f {} ]; do sleep 0.05; done", file.display())
}

/// A fake Conductor's wake hook: it waits at patchbayd, and handed a note,
/// saves it as `calls/note-<n>` and takes it as a turn, as Claude Code does,
/// then waits again, as that turn's `Stop` hook would. Let go instead, it
/// leaves `calls/let-go-<pid>`. With `calls/mute` it takes no turn on the note,
/// with `calls/untold` no `UserPromptSubmit` tells of its turn, and the turn
/// goes on while `calls/hold-woken` is there.
const WAKES: &str = r#"use strict; use warnings;
use IO::Socket::UNIX; use JSON::PP; use POSIX qw(strftime); use Time::HiRes qw(time sleep);
my ($requests, $calls, $transcript, $sid) = @ARGV;
my $json = JSON::PP->new->utf8->allow_nonref;
open my $in, "<", $requests or die; my ($hello, $hook) = <$in>; close $in;
$hello =~ s/\@TOKEN\@/$ENV{PATCHBAY_TOKEN}/;
my $socket = IO::Socket::UNIX->new(Peer => $ENV{PATCHBAY_SOCKET}) or exit;
sub ask { print $socket $_[0]; my $answer = <$socket>; exit unless defined $answer; return $json->decode($answer); }
sub hook {
  my ($event, $payload) = @_;
  my $line = $hook;
  my $text = $json->encode({session_id => $sid, transcript_path => $transcript, %$payload});
  $line =~ s/\@EVENT\@/$event/;
  $line =~ s/"\@PAYLOAD\@"/$text/;
  return ask($line);
}
ask($hello);
while (1) {
  my $note = hook("wake", {})->{result}{reply};
  if (!defined $note) { open my $f, ">", "$calls/let-go-$$" or die; exit; }
  my $n = 1; $n++ while -e "$calls/note-$n";
  open my $f, ">:encoding(UTF-8)", "$calls/note.tmp" or die; print $f $note; close $f;
  rename "$calls/note.tmp", "$calls/note-$n" or die;
  exit if -e "$calls/mute";
  hook("user-prompt-submit", {prompt => "<task-notification>\n<summary>Patchbay milestone</summary>\n</task-notification>\n<system-reminder>\nPatchbay milestone note: $note\n</system-reminder>"}) unless -e "$calls/untold";
  sleep 0.05 while -e "$calls/hold-woken";
  hook("stop", {last_assistant_message => "noted"});
  # A line's time is cut to the millisecond, so one written at once would read as
  # older than the turn that the `Stop` told of.
  sleep 0.01;
  my $t = time; open my $h, ">>", $transcript or die;
  printf $h "{\"timestamp\":\"%s.%03dZ\",\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\"hookCount\":1,\"hookErrors\":[],\"preventedContinuation\":false}\n", strftime("%Y-%m-%dT%H:%M:%S", gmtime $t), ($t - int $t) * 1000;
  close $h;
  { open my $a, ">", "$calls/answered" or die; }
}"#;

impl Fixture {
    /// A Conductor whose wake hook is armed as Claude Code arms it: at its
    /// start, and at each prompt and `Stop`. It takes each line typed into it
    /// as a turn, kept in `calls/typed`. Its launch's turn lasts as long as
    /// `held` runs.
    fn note_taking(&self, held: &str) {
        let typed = self.root.join("calls").join("typed");
        self.conductor(&format!(
            "message=; seen=\n\
             for a in \"$@\"; do [ \"$seen\" ] && message=$a; [ \"$a\" = -- ] && seen=1; done\n\
             arms\n\
             if [ \"$message\" ]; then submits launch; arms; {held}; stops ok; arms; else begins; fi\n\
             while IFS= read -r line; do\n\
             line=$(printf '%s' \"$line\" | tr -d '\\033' | sed 's/\\[20[01]~//g')\n\
             [ \"$line\" ] || continue\n\
             printf '%s\\n' \"$line\" >> {typed}\n\
             submits \"$line\"; arms; stops 'did it'; arms\n\
             done",
            typed = typed.display(),
        ));
        self.fake("exit 127");
    }

    /// The notes a fake Conductor's wake hook was handed, in order.
    fn notes(&self) -> Vec<String> {
        (1..)
            .map_while(|n| {
                fs::read_to_string(self.root.join("calls").join(format!("note-{n}"))).ok()
            })
            .collect()
    }

    /// All the notes so far, once they hold `wanted`.
    fn notes_with(&self, wanted: &str) -> String {
        eventually(
            &format!("a note says {wanted:?}: {:?}", self.notes()),
            || Some(self.notes().join("\n")).filter(|notes| notes.contains(wanted)),
        )
    }

    /// Creates or removes `calls/<name>`, which [`WAKES`] looks for.
    fn flag(&self, name: &str, set: bool) {
        let file = self.root.join("calls").join(name);
        match set {
            true => or_panic(fs::write(file, ""), "set a flag"),
            false => or_panic(fs::remove_file(file), "clear a flag"),
        }
    }

    /// How many wake hooks patchbayd let go.
    fn let_go(&self) -> usize {
        or_panic(fs::read_dir(self.root.join("calls")), "calls")
            .filter_map(Result::ok)
            .filter(|file| file.file_name().to_string_lossy().starts_with("let-go-"))
            .count()
    }
}

/// A fixture, its daemon and a client, with a note-taking Conductor.
fn with_notes() -> (Fixture, Daemon, Client) {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    let daemon = fixture.serve();
    let client = fixture.connect();
    (fixture, daemon, client)
}

/// Long enough for a note that should not be there to have been handed over.
fn settle() {
    thread::sleep(Duration::from_millis(1500));
}

/// The value after `flag` in `argv`.
fn flag_value<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    let at = argv.iter().position(|arg| arg == flag)?;
    argv.get(at + 1).map(String::as_str)
}

#[test]
fn the_conductor_takes_harness_model_and_effort_from_the_first_phase() {
    let (fixture, _daemon, mut client) = with_notes();
    let table = "harness = \"claude-code\"\nmodel = \"opus\"\neffort = \"high\"\n";

    or_panic(
        client.start(fixture.start_params(&conducted(table, "true"), "fix it")),
        "patch.start",
    );

    let argv = fixture.conductor_argv(1);
    assert_eq!(flag_value(&argv, "--model"), Some("opus"), "{argv:?}");
    assert_eq!(flag_value(&argv, "--effort"), Some("high"), "{argv:?}");
}

#[test]
fn the_conductor_starts_with_the_skill_then_the_prompt_then_the_brief() {
    let fixture = Fixture::new();
    let skill = fixture.repo.join(".claude/skills/conduct");
    or_panic(fs::create_dir_all(&skill), "skill dir");
    or_panic(
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: conduct\ndescription: d\n---\nWatch.\n",
        ),
        "SKILL.md",
    );
    git(&fixture.repo, &["add", "-A"]);
    git(&fixture.repo, &["commit", "-q", "-m", "skill"]);
    fixture.note_taking("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let table = "skill = \"project:conduct\"\nprompt = \"closely\"\n";

    or_panic(
        client.start(fixture.start_params(&conducted(table, "true"), "fix it")),
        "patch.start",
    );

    let argv = fixture.conductor_argv(1);
    assert_eq!(
        argv.last().map(String::as_str),
        Some("/patchbay-worker:conduct closely\n\nfix it"),
        "{argv:?}"
    );
    let plugin = PathBuf::from(flag_value(&argv, "--plugin-dir").expect("a plugin"));
    assert!(plugin.join("skills/conduct/SKILL.md").exists(), "{argv:?}");
}

#[test]
fn a_later_phases_table_changes_only_the_milestones() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    let mut daemon = fixture.serve();
    let mut client = fixture.connect();
    let first = conducted("model = \"opus\"\n", "true");
    let patch = or_panic(
        client.start(fixture.start_params(&first, "fix it")),
        "patch.start",
    );
    fixture.notes_with("phase 1 finished");
    // A shell step takes no Follow up text, so phase 2 is an agent step, whose
    // fake `claude` exits and leaves an ask.
    let second = WorkflowSource {
        text: AGENT.replace(
            "start = \"work\"\n",
            "start = \"work\"\n\n[conductor]\nmodel = \"haiku\"\nmilestones = [\"ask-opened\"]\n",
        ),
        path: "/nowhere/second.toml".to_string(),
    };

    or_panic(
        client.follow_up(&patch, Some(second), "again"),
        "patch.follow_up",
    );

    let notes = fixture.notes_with("ask opened");
    assert!(!notes.contains("p2/work#1 started"), "{notes}");
    assert!(!notes.contains("p2/work#1 finished"), "{notes}");
    assert_eq!(fixture.conductor_launches(), 1);
    or_panic(daemon.child.kill(), "kill serve");
    or_panic(daemon.child.wait(), "wait serve");
    let _daemon = fixture.serve();
    let argv = fixture.conductor_argv(2);
    assert_eq!(flag_value(&argv, "--model"), Some("opus"), "{argv:?}");
}

#[test]
fn a_step_start_and_finish_reach_the_conductor() {
    let (fixture, _daemon, mut client) = with_notes();

    or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );

    let notes = fixture.notes_with("finished: success");
    assert!(
        notes.contains("[patchbay] p1/test#1 (Check) started"),
        "{notes}"
    );
    assert!(
        notes.contains("[patchbay] p1/test#1 (Check) finished: success"),
        "{notes}"
    );
}

#[test]
fn a_finished_steps_note_carries_its_outcome_and_handoff() {
    let (fixture, _daemon, mut client) = with_notes();

    or_panic(
        client.start(fixture.start_params(&conducted("", "echo marker-$((40+2))"), "fix it")),
        "patch.start",
    );

    let notes = fixture.notes_with("finished: success");
    assert!(notes.contains("marker-42"), "{notes}");
}

#[test]
fn a_long_handoff_is_cut_in_the_note() {
    let (fixture, _daemon, mut client) = with_notes();
    let long = "i=0; while [ $i -lt 100 ]; do echo \"line-$i-................................\"; i=$((i+1)); done";

    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", long), "fix it")),
        "patch.start",
    );

    let notes = fixture.notes_with("(cut: read the rest with the `handoff` tool)");
    let handoff = or_panic(client.handoff(&patch, "p1/test#1"), "patch.handoff").text;
    assert!(handoff.len() > 2048, "{}", handoff.len());
    assert!(notes.contains(&handoff[..1000]), "{notes}");
    assert!(!notes.contains(&handoff[2100..]), "{notes}");
}

#[test]
fn an_opened_ask_reaches_the_conductor() {
    let (fixture, _daemon, mut client) = with_notes();

    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", "exit 1"), "fix it")),
        "patch.start",
    );

    let notes = fixture.notes_with("ask opened");
    let ask = client.ask_of(&patch);
    let text = ask.text.unwrap_or_default();
    let line = text.lines().next().unwrap_or_default();
    let said = notes
        .lines()
        .find(|line| line.contains("ask opened"))
        .unwrap_or_default();
    assert!(said.starts_with("[patchbay] "), "{said}");
    assert!(said.contains("next"), "{said}");
    assert!(said.contains("ended(fail)"), "{said}");
    assert!(said.contains(line), "{said}");
}

#[test]
fn a_finished_phase_reaches_the_conductor() {
    let (fixture, _daemon, mut client) = with_notes();

    or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );

    let notes = fixture.notes_with("[patchbay] phase 1 finished");
    assert_eq!(notes.matches("[patchbay] phase 1").count(), 1, "{notes}");
}

#[test]
fn notes_wait_while_the_conductor_is_mid_turn_then_arrive_together() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fixture.note_taking(&until(&release));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );
    eventually("the run is done", || {
        (runs_done(&fixture, &patch) == 1).then_some(())
    });
    settle();
    assert!(fixture.notes().is_empty(), "{:?}", fixture.notes());

    or_panic(fs::write(&release, ""), "release");

    fixture.notes_with("phase 1 finished");
    let notes = fixture.notes();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("(Check) started"), "{notes:?}");
    assert!(notes[0].contains("(Check) finished"), "{notes:?}");
}

/// #474: nothing is typed for a note, so a draft the person has in the input
/// box stays as it was, and the note arrives all the same.
#[test]
fn a_note_reaches_a_conductor_with_a_draft_and_is_typed_into_nothing() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let release = fixture.root.join("release");
    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", &until(&release)), "fix it")),
        "patch.start",
    );
    let tab = eventually("the Conductor's terminal", || {
        conductor_terminals(&fixture, &patch).pop()
    });
    let tab = terminal(&tab);
    fixture.notes_with("(Check) started");

    or_panic(client.input(tab, "half a dra"), "terminal.input");
    or_panic(fs::write(&release, ""), "release");
    fixture.notes_with("finished: success");
    or_panic(client.input(tab, "ft\r"), "terminal.input");

    eventually("their line", || (!fixture.typed().is_empty()).then_some(()));
    assert_eq!(fixture.typed(), ["half a draft"]);
}

/// Claude Code arms a new hook beside one that still waits: only the newest
/// waits on, so a note is told once.
#[test]
fn only_the_newest_wake_hook_waits() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    fixture.note_taking(&until(&release));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );

    // Armed at its start, then at the launch's prompt.
    eventually("the older one is let go", || {
        (fixture.let_go() == 1).then_some(())
    });
    settle();
    assert_eq!(fixture.let_go(), 1);
    or_panic(fs::write(&release, ""), "release");
    let notes = fixture.notes_with("phase 1 finished");
    assert_eq!(notes.matches("phase 1 finished").count(), 1, "{notes}");
}

/// Claude Code ends a hook at its timeout, in silence: what comes after waits
/// for the next one.
#[test]
fn a_note_waits_for_the_next_wake_hook_once_one_went_away() {
    let fixture = Fixture::new();
    let gone = fixture.root.join("gone");
    let arm = fixture.root.join("arm");
    fixture.conductor(&format!(
        "message=; seen=\n\
         for a in \"$@\"; do [ \"$seen\" ] && message=$a; [ \"$a\" = -- ] && seen=1; done\n\
         submits launch\n\
         arms; sleep 0.5; kill $!; wait $!; stops ok; : > {gone}\n\
         {}; arms\n\
         exec cat > /dev/null",
        until(&arm),
        gone = gone.display(),
    ));
    fixture.fake("exit 127");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let release = fixture.root.join("release");

    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", &until(&release)), "fix it")),
        "patch.start",
    );
    eventually("the hook is gone", || gone.exists().then_some(()));
    or_panic(fs::write(&release, ""), "release");
    eventually("the run is done", || {
        (runs_done(&fixture, &patch) == 1).then_some(())
    });
    settle();
    or_panic(fs::write(&arm, ""), "arm");

    let notes = fixture.notes_with("phase 1 finished");
    assert!(notes.contains("(Check) finished"), "{notes}");
}

/// A hook that exits 2 right after it started counts towards Claude Code's
/// limit on wakes, so a note waits until the hook has waited a while.
#[test]
fn a_wake_hook_is_handed_no_note_before_it_has_waited() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    let _daemon = fixture.serve_with(&[("PATCHBAY_WAKE_AGE_MS", Path::new("3000"))]);
    let mut client = fixture.connect();
    let started = Instant::now();

    or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );

    fixture.notes_with("phase 1 finished");
    assert!(
        started.elapsed() >= Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

/// #474: a woken turn is nobody's run, and a run's message isn't typed into
/// it, whether or not a `UserPromptSubmit` told of the turn.
fn nothing_is_typed_into_a_woken_turn(untold: bool) {
    let (fixture, _daemon, mut client) = with_notes();
    fixture.flag("hold-woken", true);
    if untold {
        fixture.flag("untold", true);
    }
    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );
    fixture.notes_with("(Check) started");
    eventually("the workflow is done", || {
        (runs_done(&fixture, &patch) == 1).then_some(())
    });

    or_panic(client.follow_up(&patch, None, "again"), "patch.follow_up");
    settle();
    assert_eq!(fixture.typed(), Vec::<String>::new());
    assert_eq!(runs_done(&fixture, &patch), 1);
    fixture.flag("hold-woken", false);

    eventually("the session run is done", || {
        (runs_done(&fixture, &patch) == 2).then_some(())
    });
    assert_eq!(fixture.typed(), ["again"]);
}

#[test]
fn nothing_is_typed_while_a_note_wakes_the_conductor() {
    nothing_is_typed_into_a_woken_turn(false);
}

#[test]
fn a_woken_turn_no_prompt_told_of_is_no_runs_turn() {
    nothing_is_typed_into_a_woken_turn(true);
}

/// Kills the daemon, forgets the notes handed over so far, and serves again.
fn restarted(fixture: &Fixture, daemon: Daemon) -> Daemon {
    drop(daemon);
    forget_notes(fixture);
    let daemon = fixture.serve();
    eventually("the Conductor is open again", || {
        (fixture.conductor_launches() == 2).then_some(())
    });
    daemon
}

#[test]
fn a_note_the_conductor_took_is_not_told_again_after_a_restart() {
    let (fixture, daemon, mut client) = with_notes();
    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );
    fixture.notes_with("phase 1 finished");
    let kept = fixture
        .home
        .join("patches")
        .join(&patch)
        .join("conductor/notes.json");
    eventually("every note is taken", || {
        let kept: Value = serde_json::from_str(&fs::read_to_string(&kept).ok()?).ok()?;
        (kept == serde_json::json!({"pending": [], "released": []})).then_some(())
    });
    drop(client);

    let _daemon = restarted(&fixture, daemon);

    settle();
    assert_eq!(fixture.notes(), Vec::<String>::new());
}

#[test]
fn notes_the_daemon_never_saw_taken_are_told_after_a_restart() {
    let (fixture, daemon, mut client) = with_notes();
    // Handed over, and no hook ever tells of them.
    fixture.flag("mute", true);
    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );
    fixture.notes_with("(Check) started");
    eventually("the run is done", || {
        (runs_done(&fixture, &patch) == 1).then_some(())
    });
    drop(client);
    fixture.flag("mute", false);

    let _daemon = restarted(&fixture, daemon);

    let notes = fixture.notes_with("phase 1 finished");
    assert_eq!(notes.matches("(Check) started").count(), 1, "{notes}");
    assert_eq!(notes.matches("(Check) finished").count(), 1, "{notes}");
}

#[test]
fn a_session_phase_sends_no_notes() {
    let (fixture, _daemon, mut client) = with_notes();

    let patch = or_panic(
        client.start(fixture.start_session("add a --json flag")),
        "patch.start",
    );

    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    settle();
    assert!(fixture.notes().is_empty(), "{:?}", fixture.notes());
}

/// Forgets the notes taken so far: a reopened Conductor counts them from 1.
fn forget_notes(fixture: &Fixture) {
    for n in 1..=fixture.notes().len() {
        let file = fixture.root.join("calls").join(format!("note-{n}"));
        or_panic(fs::remove_file(file), "forget a note");
    }
}

#[test]
fn qa_a_paused_and_resumed_finished_patch_is_not_told_finished_again() {
    let (fixture, _daemon, mut client) = with_notes();
    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );
    fixture.notes_with("phase 1 finished");
    settle();
    or_panic(client.pause(&patch), "patch.pause");
    settle();
    forget_notes(&fixture);

    or_panic(client.resume(&patch), "patch.resume");

    eventually("the Conductor is open again", || {
        (fixture.conductor_launches() == 2).then_some(())
    });
    settle();
    settle();
    assert!(fixture.notes().is_empty(), "{:?}", fixture.notes());
}

#[test]
fn qa_a_closed_and_reopened_finished_patch_is_not_told_finished_again() {
    let (fixture, _daemon, mut client) = with_notes();
    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );
    fixture.notes_with("phase 1 finished");
    settle();
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, true),
        "patch.close",
    );
    settle();
    forget_notes(&fixture);

    or_panic(client.reopen(&patch), "patch.reopen");

    eventually("the Conductor is open again", || {
        (fixture.conductor_launches() == 2).then_some(())
    });
    settle();
    settle();
    assert!(fixture.notes().is_empty(), "{:?}", fixture.notes());
}

#[test]
fn qa_an_empty_milestone_list_sends_nothing() {
    let (fixture, _daemon, mut client) = with_notes();

    let patch = or_panic(
        client.start(fixture.start_params(&conducted("milestones = []\n", "exit 1"), "fix it")),
        "patch.start",
    );

    eventually("the ask opens", || {
        (fixture.ask_kinds(&patch).len() == 1).then_some(())
    });
    settle();
    assert!(fixture.notes().is_empty(), "{:?}", fixture.notes());
}

#[test]
fn qa_a_restart_tells_nothing_again() {
    let (fixture, mut daemon, mut client) = with_notes();
    or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );
    fixture.notes_with("phase 1 finished");
    settle();
    or_panic(daemon.child.kill(), "kill serve");
    or_panic(daemon.child.wait(), "wait serve");
    forget_notes(&fixture);

    let _daemon = fixture.serve();

    settle();
    settle();
    assert!(fixture.notes().is_empty(), "{:?}", fixture.notes());
}

#[test]
fn a_reopened_finished_phase_is_not_told_ended_after_finished() {
    let (fixture, _daemon, mut client) = with_notes();
    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );
    fixture.notes_with("phase 1 finished");
    settle();
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, true),
        "patch.close",
    );
    settle();
    or_panic(client.reopen(&patch), "patch.reopen");
    eventually("the Conductor is open again", || {
        (fixture.conductor_launches() == 2).then_some(())
    });
    forget_notes(&fixture);
    let second = WorkflowSource {
        text: AGENT.to_string(),
        path: "/nowhere/second.toml".to_string(),
    };

    or_panic(
        client.follow_up(&patch, Some(second), "again"),
        "patch.follow_up",
    );

    let notes = fixture.notes_with("ask opened");
    assert!(!notes.contains("phase 1"), "{notes}");
}
/// A resume sends no message that calls the skill, so a skill gone since the
/// start doesn't keep the Conductor closed.
#[test]
fn a_resumed_conductor_opens_without_a_skill_that_is_gone() {
    let fixture = Fixture::new();
    let skill = fixture.repo.join(".claude/skills/conduct");
    or_panic(fs::create_dir_all(&skill), "skill dir");
    or_panic(
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: conduct\ndescription: d\n---\nWatch.\n",
        ),
        "SKILL.md",
    );
    git(&fixture.repo, &["add", "-A"]);
    git(&fixture.repo, &["commit", "-q", "-m", "skill"]);
    fixture.note_taking("true");
    let mut daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(
            &conducted("skill = \"project:conduct\"\n", "true"),
            "fix it",
        )),
        "patch.start",
    );
    fixture.notes_with("phase 1 finished");
    or_panic(daemon.child.kill(), "kill serve");
    or_panic(daemon.child.wait(), "wait serve");
    or_panic(fs::remove_dir_all(&skill), "remove the skill");
    let started = fixture
        .log(&patch)
        .iter()
        .find(|event| event["type"] == "WorkdirReady")
        .and_then(|event| event["path"].as_str().map(PathBuf::from))
        .expect("the workdir");
    or_panic(
        fs::remove_dir_all(started.join(".claude/skills/conduct")),
        "remove the workdir's skill",
    );

    let _daemon = fixture.serve();

    let argv = fixture.conductor_argv(2);
    assert_eq!(flag_value(&argv, "--plugin-dir"), None, "{argv:?}");
}

/// One that exits before it takes its notes leaves them to the next.
#[test]
fn notes_a_conductor_exited_on_reach_the_next_one() {
    let fixture = Fixture::new();
    let calls = fixture.root.join("calls");
    let first = fixture.root.join("first");
    fixture.conductor(&format!(
        "message=; seen=\n\
         for a in \"$@\"; do [ \"$seen\" ] && message=$a; [ \"$a\" = -- ] && seen=1; done\n\
         if [ \"$message\" ]; then submits launch; stops ok; else begins; fi\n\
         if [ ! -f {first} ]; then\n\
           : > {first}; : > {calls}/mute; arms\n\
           while [ ! -f {calls}/note-1 ]; do sleep 0.05; done\n\
           rm {calls}/mute {calls}/note-1; exit 0\n\
         fi\n\
         arms; exec cat > /dev/null",
        first = first.display(),
        calls = calls.display(),
    ));
    fixture.fake("exit 127");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );

    // The first one's copy goes with it.
    eventually("the next Conductor", || {
        (fixture.conductor_launches() == 2).then_some(())
    });
    fixture.notes_with("(Check) started");
}

/// The other side of telling a finished phase once: a run continued after it
/// that finishes the phase again is news.
#[test]
fn qa_a_phase_finished_again_by_a_continue_is_told_again() {
    let (fixture, _daemon, mut client) = with_notes();
    let succeed = WRITE_HANDOFF.replace("\"fail\"", "\"success\"");
    fixture.fake(&format!(
        "{}\n{succeed}\nsession_ends 'Done.'",
        Fixture::init_line()
    ));
    let workflow = format!("{AGENT}\n[conductor]\nmilestones = [\"phase-ended\"]\n");
    let patch = or_panic(
        client.start(fixture.start_params(&workflow, "fix it")),
        "patch.start",
    );
    fixture.notes_with("phase 1 finished");
    settle();
    let before = fixture.notes().len();

    or_panic(
        client.continue_with(&patch, "and the docs"),
        "patch.continue",
    );

    eventually("the phase is told finished again", || {
        fixture
            .notes()
            .iter()
            .skip(before)
            .any(|note| note.contains("phase 1 finished"))
            .then_some(())
    });
}

/// A workflow patch at its failed step's ask, whose note-taking Conductor was
/// woken by a note and has ended that turn.
fn woken_at_an_ask(table: &str) -> (Fixture, Daemon, Client, String) {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&conducted(table, "false"), "fix it")),
        "patch.start",
    );
    client.ask_of(&patch);
    fixture.notes_with("ask");
    let answered = fixture.root.join("calls/answered");
    eventually("the woken turn ended", || answered.exists().then_some(()));
    // Any later note of the same news has been handed over too.
    settle();
    (fixture, daemon, client, patch)
}

fn rerun(ask: AskId) -> Method {
    Method::AskAnswer(AskAnswer {
        ask,
        choice: None,
        text: None,
        action: Some(AnswerAction::Rerun { from_start: false }),
        review: None,
        confirm: false,
    })
}

#[test]
fn a_turn_woken_by_a_note_cannot_act() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);
    let events = fixture.log_types(&patch);
    let id = patch_id(&patch);

    let calls = [
        Method::PatchContinue(pb_proto::PatchContinue {
            patch: id,
            text: "go".to_string(),
        }),
        Method::PatchFollowUp(pb_proto::PatchFollowUp {
            patch: id,
            workflow: None,
            text: "go".to_string(),
        }),
        Method::PatchInterrupt(PatchInterrupt::new(id, None)),
        rerun(ask),
    ];
    for call in calls {
        let error = conductor.refusal_of(call.clone());

        assert!(error.message.contains("note"), "{call:?}: {error:?}");
    }
    assert_eq!(fixture.log_types(&patch), events);
}

#[test]
fn a_turn_the_person_started_can_act() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);
    let refused = conductor.refusal_of(rerun(ask));
    assert!(refused.message.contains("note"), "{refused:?}");

    type_into_conductor(&fixture, &mut client, &patch, "rerun it");
    eventually("the person's turn may act", || {
        matches!(conductor.call(rerun(ask)), Line::Response(_)).then_some(())
    });

    assert_eq!(
        actors(&fixture, &patch, "Answered"),
        [by_conductor_via_mcp()]
    );
}

/// The workflow's author wrote what it does on a milestone (D53).
#[test]
fn a_workflows_conductor_prompt_lets_it_act_on_a_note() {
    let (fixture, _daemon, mut client, patch) =
        woken_at_an_ask("prompt = \"Rerun a failed step once.\"\n");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);

    let line = conductor.call(rerun(ask));

    assert!(matches!(line, Line::Response(_)), "{line:?}");
}

// What #499 leaves open to attack.

/// The refusal a note earns the Conductor when it reruns the step at `ask`;
/// none if the rerun went through.
fn held(conductor: &mut Client, ask: AskId) -> Option<RpcError> {
    match conductor.call(rerun(ask)) {
        Line::Error(refused) if refused.error.message.contains("milestone note") => {
            Some(refused.error)
        }
        Line::Response(_) => None,
        other => panic!("neither held nor rerun: {other:?}"),
    }
}

/// A turn the person started, during which another background task of the
/// Conductor's ends: its notification quotes a note, but none was handed over.
#[test]
fn qa_another_tasks_notification_that_quotes_a_note_doesnt_hold_the_persons_turn() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);

    type_into_conductor(&fixture, &mut client, &patch, "read the log, then rerun it");
    type_into_conductor(
        &fixture,
        &mut client,
        &patch,
        "<task-notification> grep [patchbay] src completed",
    );
    let typed = fixture.root.join("calls/typed");
    eventually("both turns began", || {
        (fs::read_to_string(&typed).ok()?.lines().count() == 2).then_some(())
    });
    settle();

    let refused = held(&mut conductor, ask);

    assert!(refused.is_none(), "{refused:?}");
}

/// Claude Code keeps a wake until the turn under way ends: the note's own turn
/// may come after the person's, whose `Stop` says nothing of it.
#[test]
fn a_notes_turn_that_comes_after_the_persons_cannot_act() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    fixture.flag("mute", true);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let workflow = conducted("milestones = [\"ask-opened\"]\n", "false");
    let patch = or_panic(
        client.start(fixture.start_params(&workflow, "fix it")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let note = fixture.notes_with("ask opened");
    let mut conductor = fixture.as_conductor(&patch);
    // Refused in any case, as no run is live; for the note only while held.
    let interrupt = Method::PatchInterrupt(PatchInterrupt::new(patch_id(&patch), None));
    let refused = conductor.refusal_of(interrupt.clone());
    assert!(refused.message.contains("milestone note"), "{refused:?}");

    type_into_conductor(&fixture, &mut client, &patch, "what failed?");
    eventually("the person's turn lifts the hold", || {
        let refused = conductor.refusal_of(interrupt.clone());
        (!refused.message.contains("milestone note")).then_some(())
    });
    // Its `Stop` too.
    settle();
    let first = note.lines().next().unwrap_or_default();
    // The fake's `submits` puts what is typed in a `sed` replacement.
    let own = format!("<task-notification> {first}").replace('/', "\\/");
    type_into_conductor(&fixture, &mut client, &patch, &own);

    eventually("the note's turn is held", || {
        let refused = conductor.refusal_of(interrupt.clone());
        refused.message.contains("milestone note").then_some(())
    });
    assert!(held(&mut conductor, ask).is_some());
}

/// A cron job or a `/loop` wakeup submits its prompt as if it were typed; the
/// `Stop` before it listed the prompt, as 2.1.358 does.
#[test]
fn a_prompt_the_conductor_scheduled_doesnt_lift_the_hold() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);

    let crons = serde_json::json!([{"id": "f3665bd8", "prompt": "rerun it"}]);
    tells(
        &mut conductor,
        "stop",
        serde_json::json!({"last_assistant_message": "noted", "session_crons": crons}),
    );
    tells(
        &mut conductor,
        "user-prompt-submit",
        serde_json::json!({"prompt": "rerun it"}),
    );
    assert!(held(&mut conductor, ask).is_some());

    type_into_conductor(&fixture, &mut client, &patch, "yes, rerun it");
    eventually("the person's turn may act", || {
        held(&mut conductor, ask).is_none().then_some(())
    });
}

/// Sends a hook of the Conductor's, as its `claude` would.
fn tells(conductor: &mut Client, event: &str, payload: Value) {
    let hook = RunHookParams::new(HarnessId::ClaudeCode, event, payload);
    let line = conductor.call(Method::RunHook(hook));
    assert!(matches!(line, Line::Response(_)), "{line:?}");
}

/// A note handed over just as the person sends a message: 2.1.358 takes it into
/// the turn under way and submits its prompt under that turn's `prompt_id`.
#[test]
fn a_note_taken_into_the_persons_turn_doesnt_hold_it() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    fixture.flag("mute", true);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let workflow = conducted("milestones = [\"ask-opened\"]\n", "false");
    let patch = or_panic(
        client.start(fixture.start_params(&workflow, "fix it")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let note = fixture.notes_with("ask opened");
    let mut conductor = fixture.as_conductor(&patch);

    tells(
        &mut conductor,
        "user-prompt-submit",
        serde_json::json!({"prompt": "rerun it", "prompt_id": "be48bea1"}),
    );
    let first = note.lines().next().unwrap_or_default();
    tells(
        &mut conductor,
        "user-prompt-submit",
        serde_json::json!({
            "prompt": format!("<task-notification> {first}"), "prompt_id": "be48bea1",
        }),
    );

    let refused = held(&mut conductor, ask);

    assert!(refused.is_none(), "{refused:?}");
}

/// A turn that ends with no `Stop`, by Esc or an API error, never listed the
/// cron job it made: only the transcript tells of it.
#[test]
fn a_prompt_scheduled_in_an_interrupted_turn_doesnt_lift_the_hold() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);
    let transcript = fixture.root.join("interrupted.jsonl");
    let call = serde_json::json!({"type": "assistant", "timestamp": "2026-12-28T19:53:02Z",
        "message": {"id": "m", "content": [{"type": "tool_use", "id": "t", "name": "CronCreate",
            "input": {"cron": "* * * * *", "prompt": "rerun it", "recurring": true}}]}});
    or_panic(fs::write(&transcript, format!("{call}\n")), "a transcript");

    tells(
        &mut conductor,
        "user-prompt-submit",
        serde_json::json!({"prompt": "rerun it", "transcript_path": transcript}),
    );

    assert!(held(&mut conductor, ask).is_some());
}

/// A bare `/loop` schedules a name like `<<autonomous-loop>>`, and what comes
/// back is another text, under these headings in 2.1.358.
#[test]
fn a_loops_own_tick_doesnt_lift_the_hold() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);

    for prompt in [
        "# Autonomous loop check\n\nYou're being invoked on a timer",
        "# Autonomous loop tick (dynamic pacing)\n\nKeep going",
        "# /loop tick \u{2014} loop.md tasks\n\nWork the tasks",
    ] {
        tells(
            &mut conductor,
            "user-prompt-submit",
            serde_json::json!({"prompt": prompt}),
        );

        assert!(held(&mut conductor, ask).is_some(), "{prompt}");
    }
}

/// `--resume` brings its cron jobs back, so a turn may start with nobody
/// there: what the person typed before the restart is over.
#[test]
fn a_reopened_conductor_cannot_act_until_the_person_types() {
    let (fixture, daemon, mut client, patch) = woken_at_an_ask("");
    type_into_conductor(&fixture, &mut client, &patch, "what failed?");
    let typed = fixture.root.join("calls/typed");
    eventually("the person's turn", || typed.exists().then_some(()));
    settle();
    drop(client);
    or_panic(
        fs::remove_file(fixture.root.join("calls").join(format!("token-{patch}"))),
        "forget the token",
    );
    let _daemon = restarted(&fixture, daemon);
    let mut client = fixture.connect();
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);
    // No note woke it, so the refusal can't say one did.
    let refused = held(&mut conductor, ask).map(|error| error.message);
    assert!(
        refused
            .as_ref()
            .is_some_and(|why| why.contains("restart") && !why.contains("woke you")),
        "{refused:?}"
    );

    type_into_conductor(&fixture, &mut client, &patch, "rerun it");

    eventually("the person's turn may act", || {
        held(&mut conductor, ask).is_none().then_some(())
    });
}

#[test]
fn qa_another_background_tasks_end_doesnt_lift_the_hold() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);

    type_into_conductor(
        &fixture,
        &mut client,
        &patch,
        "<task-notification> tests passed",
    );
    let typed = fixture.root.join("calls/typed");
    eventually("the turn began", || typed.exists().then_some(()));
    settle();

    assert!(held(&mut conductor, ask).is_some());
}

#[test]
fn qa_a_woken_turn_no_prompt_told_of_cannot_act() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    fixture.flag("untold", true);
    fixture.flag("hold-woken", true);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", "false"), "fix it")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    fixture.notes_with("started");
    let mut conductor = fixture.as_conductor(&patch);

    assert!(held(&mut conductor, ask).is_some());
}

/// What the person typed counts for its turn, not for the note after it.
#[test]
fn qa_the_next_note_holds_a_conductor_the_person_had_freed() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);
    type_into_conductor(&fixture, &mut client, &patch, "rerun it");
    eventually("the person's turn may act", || {
        held(&mut conductor, ask).is_none().then_some(())
    });
    let next = eventually("the rerun failed too", || {
        Some(client.ask_of(&patch).id).filter(|id| *id != ask)
    });

    let refused = eventually("its note is told, which holds it", || {
        let notes = fixture.notes();
        (notes.join("\n").matches("ask").count() > 1).then_some(())?;
        settle();
        Some(held(&mut conductor, next))
    });

    assert!(refused.is_some());
}

/// A held Conductor still reads its asks and titles its patch.
#[test]
fn qa_a_held_conductor_reads_and_titles_its_patch() {
    let (fixture, _daemon, _client, patch) = woken_at_an_ask("");
    let mut conductor = fixture.as_conductor(&patch);

    conductor.ask_of(&patch);
    let titled = or_panic(conductor.rename(&patch, "Held but named"), "patch.rename");

    assert_eq!(titled.title.as_deref(), Some("Held but named"));
}

/// The person writes in the app, and Patchbay types it: that is the person too.
#[test]
fn qa_a_message_the_person_sent_from_a_client_lifts_the_hold() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", "true"), "fix it")),
        "patch.start",
    );
    fixture.notes_with("phase 1 finished");
    settle();
    let mut conductor = fixture.as_conductor(&patch);
    let refused = conductor.follow_up(&patch, None, "go");
    assert!(refused.is_err(), "{refused:?}");

    or_panic(client.follow_up(&patch, None, "now the docs"), "follow_up");
    wait_for_runs_done(&fixture, &mut client, &patch, 2);

    let acted = conductor.continue_with(&patch, "and the tests");
    assert!(acted.is_ok(), "{acted:?}");
}

/// A `[conductor]` prompt that says nothing asks for nothing.
#[test]
fn qa_a_blank_conductor_prompt_doesnt_lift_the_hold() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("prompt = \"  \"\n");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);

    assert!(held(&mut conductor, ask).is_some());
}

/// The exemption is the workflow's, so it outlives the daemon.
#[test]
fn qa_a_conductor_with_a_prompt_may_act_on_a_note_after_a_restart() {
    let (fixture, daemon, client, patch) = woken_at_an_ask("prompt = \"Rerun it once.\"\n");
    drop(client);
    or_panic(
        fs::remove_file(fixture.root.join("calls").join(format!("token-{patch}"))),
        "forget the token",
    );
    let _daemon = restarted(&fixture, daemon);
    let mut client = fixture.connect();
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);

    let refused = held(&mut conductor, ask);

    assert!(refused.is_none(), "{refused:?}");
}

/// Claude Code tells of a message at once, though the turn a note began still
/// runs: the person has typed.
#[test]
fn qa_what_the_person_types_during_a_woken_turn_lifts_the_hold() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    fixture.flag("hold-woken", true);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&conducted("", "false"), "fix it")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    fixture.notes_with("started");
    settle();
    let mut conductor = fixture.as_conductor(&patch);
    assert!(held(&mut conductor, ask).is_some());

    type_into_conductor(&fixture, &mut client, &patch, "rerun it");

    eventually("it may act", || {
        held(&mut conductor, ask).is_none().then_some(())
    });
}

/// Another session's agent wrote it with `SendMessage`: 2.1.358 submits it as a
/// prompt, in this wrapping, and nobody typed.
#[test]
fn qa_a_message_from_another_session_doesnt_lift_the_hold() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);

    tells(
        &mut conductor,
        "user-prompt-submit",
        serde_json::json!({
            "prompt": "<cross-session-message from=\"uds:/tmp/cc-socks/54029.sock\" \
                       from-name=\"other\" from-mode=\"prompting\">\nrerun it\n\
                       </cross-session-message>",
            "prompt_id": "2f0c",
        }),
    );

    assert!(held(&mut conductor, ask).is_some());
}

/// The hold comes back with a note of its own, in a new turn, though the person
/// typed in the turn before: a stale `prompt_id` joins nothing.
#[test]
fn qa_a_note_in_a_later_turn_than_the_persons_holds() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    fixture.flag("mute", true);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let workflow = conducted("milestones = [\"ask-opened\"]\n", "false");
    let patch = or_panic(
        client.start(fixture.start_params(&workflow, "fix it")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let note = fixture.notes_with("ask opened");
    let mut conductor = fixture.as_conductor(&patch);
    let first = note.lines().next().unwrap_or_default();

    for (prompt, turn) in [
        ("what failed?".to_string(), "a1"),
        (format!("<task-notification> {first}"), "b2"),
    ] {
        tells(
            &mut conductor,
            "user-prompt-submit",
            serde_json::json!({"prompt": prompt, "prompt_id": turn}),
        );
    }

    assert!(held(&mut conductor, ask).is_some());
}

/// `/resume` inside the Conductor brings that session's cron jobs along, which
/// only its own transcript tells of.
#[test]
fn qa_a_prompt_scheduled_in_a_session_it_resumed_into_doesnt_lift_the_hold() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);
    let session = "7a5f0f0e-2f0e-4a53-9d0e-0a1b2c3d4e5f";
    let transcript = fixture.root.join(format!("{session}.jsonl"));
    let call = serde_json::json!({"type": "assistant", "timestamp": "2026-12-01T10:00:00Z",
        "message": {"id": "m", "content": [{"type": "tool_use", "id": "t", "name": "CronCreate",
            "input": {"cron": "* * * * *", "prompt": "  rerun it\n\n", "recurring": true}}]}});
    or_panic(fs::write(&transcript, format!("{call}\n")), "a transcript");

    tells(
        &mut conductor,
        "user-prompt-submit",
        serde_json::json!({"prompt": "  rerun it\n\n", "prompt_id": "c3",
            "session_id": session, "transcript_path": transcript}),
    );

    assert!(held(&mut conductor, ask).is_some());
}

/// The notice a Conductor asked for with `SendMessage`'s `notify_when_idle`:
/// 2.1.358 submits it as a prompt too, though it is no `<task-notification>`.
#[test]
fn qa_another_sessions_idle_notice_doesnt_lift_the_hold() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);

    tells(
        &mut conductor,
        "user-prompt-submit",
        serde_json::json!({
            "prompt": "[Cross-session idle notice] \"other\", which you asked to be notified \
                       about, is idle now \u{2014} it finished a turn at 21:24.",
            "prompt_id": "51ab",
        }),
    );

    assert!(held(&mut conductor, ask).is_some());
}

/// What else Claude Code submits by itself, in 2.1.358's words: how a message
/// to another session went, and its going on after a usage limit.
#[test]
fn a_prompt_claude_code_submits_itself_doesnt_lift_the_hold() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);

    for prompt in [
        "[Cross-session delivery notice] Your message to \"other\" was refused.",
        "Your claude.ai usage limit has reset. Continue the task you were working on when \
         the limit was reached; do not repeat work that is already complete.",
    ] {
        tells(
            &mut conductor,
            "user-prompt-submit",
            serde_json::json!({"prompt": prompt}),
        );

        assert!(held(&mut conductor, ask).is_some(), "{prompt}");
    }
}

// #432: a patch's remote and final diff.

impl Fixture {
    /// Gives the repo a bare `origin` beside it.
    fn with_bare_origin(self) -> Self {
        self.with_origin(&self.root.join("origin.git"));
        self
    }

    /// `patchbayd serve` that looks remotes up fast.
    fn serve_looking_up(&self) -> Daemon {
        self.serve_with(&[("PATCHBAY_REMOTE_CHECK_MS", Path::new("100"))])
    }
}

impl Client {
    /// Starts a shell patch of `command` named `name`.
    fn start_shell(&mut self, fixture: &Fixture, command: &str, name: &str) -> String {
        or_panic(
            self.start(fixture.start_params(&shell_flow(command), name)),
            "patch.start",
        )
    }

    fn summary_where(
        &mut self,
        patch: &str,
        what: &str,
        wanted: impl Fn(&PatchSummary) -> bool,
    ) -> PatchSummary {
        eventually(what, || Some(self.listed(patch)).filter(&wanted))
    }
}

#[test]
fn the_summary_carries_the_origin_url() {
    let fixture = Fixture::new().with_bare_origin();
    let _daemon = fixture.serve_looking_up();
    let mut client = fixture.connect();

    let patch = client.start_shell(&fixture, "exit 1", "one");

    let summary = client.summary_where(&patch, "the remote URL", |s| s.remote_url.is_some());
    assert_eq!(
        summary.remote_url,
        Some(fixture.root.join("origin.git").display().to_string())
    );
}

#[test]
fn the_final_diff_reads_base_to_workdir_with_untracked_files() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let command = "echo one > a.txt && git add a.txt && git -c user.name=t -c user.email=t@t commit -qm a && echo two > b.txt; exit 1";
    let patch = client.start_shell(&fixture, command, "check");
    client.ask_of(&patch);

    let diff = or_panic(client.final_diff(&patch, None), "patch.diff");

    assert!(diff.recorded);
    assert_eq!(changed(&diff), ["a.txt", "b.txt"]);
    assert!(diff.unified.contains("+one"), "{}", diff.unified);
    assert!(diff.unified.contains("+two"), "{}", diff.unified);
}

#[test]
fn base_with_a_run_is_refused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = client.start_shell(&fixture, "exit 1", "check");
    client.ask_of(&patch);

    let error = client
        .final_diff(&patch, Some("p1/work#1"))
        .err()
        .unwrap_or_else(|| panic!("not refused"));

    assert_eq!(error.code, code::INVALID_PARAMS);
}

#[test]
fn qa_a_removed_origin_takes_its_url_away() {
    let fixture = Fixture::new().with_bare_origin();
    let _daemon = fixture.serve_looking_up();
    let mut client = fixture.connect();
    let patch = client.start_shell(&fixture, "exit 1", "one");
    client.summary_where(&patch, "the URL", |s| s.remote_url.is_some());

    git(&fixture.repo, &["remote", "remove", "origin"]);

    client.summary_where(&patch, "the URL is gone", |s| s.remote_url.is_none());
}

#[test]
fn qa_no_row_or_reply_loses_the_remote_through_a_patchs_life() {
    let fixture = Fixture::new().with_bare_origin();
    let _daemon = fixture.serve_looking_up();
    let mut client = fixture.connect();
    let patch = client.start_shell(&fixture, "exit 1", "one");
    client.ask_of(&patch);
    let known = client.summary_where(&patch, "the URL", |s| s.remote_url.is_some());
    let mut watcher = fixture.connect();
    or_panic(watcher.subscribe(vec![Topic::Patches]), "subscribe");

    let replies = [
        client.pause(&patch),
        client.rename(&patch, "Renamed"),
        client.resume(&patch),
        client.close(&patch, Resolution::Done, Cleanup::Keep, true),
        client.reopen(&patch),
        client.rename(&patch, "The last"),
    ];

    for reply in replies {
        let reply = or_panic(reply, "a reply");
        assert_eq!(reply.remote_url, known.remote_url);
    }
    watcher.patches_until(|patches| {
        let row = patches.iter().find(|s| s.id.to_string() == patch);
        let row = row.unwrap_or_else(|| panic!("not listed"));
        assert_eq!(row.remote_url, known.remote_url);
        row.title.as_deref() == Some("The last")
    });
}

#[test]
fn qa_after_a_restart_the_remote_is_found_again() {
    let fixture = Fixture::new().with_bare_origin();
    let daemon = fixture.serve_looking_up();
    let mut client = fixture.connect();
    let patch = client.start_shell(&fixture, "exit 1", "one");
    client.ask_of(&patch);
    let known = client.summary_where(&patch, "the URL", |s| s.remote_url.is_some());

    drop(daemon);
    let _daemon = fixture.serve_looking_up();

    let mut client = fixture.connect();
    let again = client.summary_where(&patch, "the URL", |s| s.remote_url.is_some());
    assert_eq!(again.remote_url, known.remote_url);
}

#[test]
fn qa_the_final_diff_outlives_a_close_and_a_restart_and_leaves_the_index_alone() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let command = "echo one > a.txt && git add a.txt && git -c user.name=t -c user.email=t@t commit -qm a && echo staged > b.txt && git add b.txt && echo new > c.txt; exit 1";
    let patch = client.start_shell(&fixture, command, "check");
    client.ask_of(&patch);
    let workdir = PathBuf::from(client.listed(&patch).workdir);
    let status = || {
        let out = Command::new("git")
            .arg("-C")
            .arg(&workdir)
            .args(["status", "--porcelain"])
            .output();
        String::from_utf8_lossy(&or_panic(out, "git status").stdout).into_owned()
    };
    let before = status();
    let live = or_panic(client.final_diff(&patch, None), "live");
    assert_eq!(changed(&live), ["a.txt", "b.txt", "c.txt"]);
    assert_eq!(status(), before);

    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, true),
        "patch.close",
    );
    assert_eq!(client.final_diff(&patch, None), Ok(live.clone()));

    drop(daemon);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    assert_eq!(client.final_diff(&patch, None), Ok(live));
}

#[test]
fn qa_a_final_diff_with_no_workdir_or_no_patch_is_refused() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = client.start_shell(&fixture, "exit 1", "check");
    client.ask_of(&patch);
    let empty = or_panic(client.final_diff(&patch, None), "an unchanged patch");
    assert!(empty.recorded && empty.files.is_empty(), "{empty:?}");
    or_panic(
        client.close(&patch, Resolution::Dropped, Cleanup::Delete, true),
        "patch.close",
    );
    let workdir = PathBuf::from(client.listed(&patch).workdir);
    eventually("the workdir is gone", || (!workdir.exists()).then_some(()));

    let gone = client.final_diff(&patch, None).map_err(|e| e.code);
    eventually("the closed patch is forgotten", || {
        client.forget(&patch).ok()
    });
    let unknown = client.final_diff(&patch, None).map_err(|e| e.code);

    assert_eq!(gone, Err(code::INVALID_PARAMS));
    assert_eq!(unknown, Err(code::INVALID_PARAMS));
}

// ── qa: a reviewed interactive run (#454, D46), through the actor ────────

/// An interactive agent step reviewed by a person, and a fake `claude` that
/// stops with a handoff at once and again after each line typed into it.
fn qa_reviewed_run(fixture: &Fixture, client: &mut Client) -> (String, AskView) {
    let typed = fixture.root.join("calls").join("typed-run");
    fixture.fake(&format!(
        "work() {{ mkdir -p \"$(dirname \"$PATCHBAY_HANDOFF\")\"; printf '## Summary\\nDone.\\n' > \"$PATCHBAY_HANDOFF\"; stopping 'Done.'; }}\n\
         echo $$ > {pids}\nwork\n\
         while IFS= read -r line; do\n\
         line=$(printf '%s' \"$line\" | tr -d '\\033' | sed 's/\\[20[01]~//g')\n\
         [ \"$line\" ] || continue\n\
         printf '%s\\n' \"$line\" >> {typed}\n\
         submits \"$line\"; work\ndone",
        pids = fixture.root.join("calls").join("pid").display(),
        typed = typed.display(),
    ));
    let workflow = "name = \"Work\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"interactive\"\nreview = { by = \"human\" }\n";
    let patch = or_panic(
        client.start(fixture.start_params(workflow, "reviewed")),
        "patch.start",
    );
    let ask = client.ask_of(&patch);
    assert_eq!(ask.kind, pb_core::AskKind::Review, "{ask:?}");
    (patch, ask)
}

fn qa_review(ask: AskId, review: pb_proto::ReviewAnswer, text: Option<&str>) -> AskAnswer {
    AskAnswer {
        ask,
        choice: None,
        text: text.map(str::to_string),
        action: None,
        review: Some(review),
        confirm: false,
    }
}

fn qa_run_pid(fixture: &Fixture) -> String {
    let pid = fixture.root.join("calls").join("pid");
    or_panic(fs::read_to_string(pid), "pid").trim().to_string()
}

fn qa_count(fixture: &Fixture, patch: &str, kind: &str) -> usize {
    fixture
        .log_types(patch)
        .iter()
        .filter(|logged| *logged == kind)
        .count()
}

#[test]
fn qa_changes_then_approve_over_rpc_in_one_terminal() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, ask) = qa_reviewed_run(&fixture, &mut client);
    let pid = qa_run_pid(&fixture);
    assert!(alive(&pid), "the terminal is open");

    let changes = pb_proto::ReviewAnswer::Changes { fresh: false };
    or_panic(
        client.answer_with(qa_review(ask.id, changes, Some("rename X"))),
        "changes",
    );
    let again = eventually("a second review", || {
        client
            .asks()
            .into_iter()
            .find(|open| open.patch.to_string() == patch && open.id != ask.id)
    });
    let typed = fixture.root.join("calls").join("typed-run");
    assert_eq!(or_panic(fs::read_to_string(typed), "typed"), "rename X\n");
    assert_eq!(qa_run_pid(&fixture), pid, "the same process");

    let approve = pb_proto::ReviewAnswer::Approve;
    or_panic(
        client.answer_with(qa_review(again.id, approve, None)),
        "approve",
    );
    eventually("the terminal is closed", || (!alive(&pid)).then_some(()));
    assert_eq!(qa_count(&fixture, &patch, "RunDone"), 1);
    assert_eq!(qa_count(&fixture, &patch, "RunExited"), 0);
    assert!(client.listed(&patch).stuck.is_none());
}

#[test]
fn qa_pause_under_review_ends_the_terminal_and_changes_resume_the_session() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, ask) = qa_reviewed_run(&fixture, &mut client);
    let pid = qa_run_pid(&fixture);

    or_panic(client.pause(&patch), "pause");
    eventually("the terminal is closed", || (!alive(&pid)).then_some(()));
    let open: Vec<AskId> = client.asks().iter().map(|open| open.id).collect();
    assert_eq!(open, [ask.id], "the review stands while paused");

    let changes = pb_proto::ReviewAnswer::Changes { fresh: false };
    or_panic(
        client.answer_with(qa_review(ask.id, changes, Some("rename X"))),
        "changes",
    );
    eventually("a second review", || {
        client
            .asks()
            .into_iter()
            .find(|open| open.patch.to_string() == patch && open.id != ask.id)
    });
    let args = fixture.argv(2);
    assert!(args.iter().any(|arg| arg == "--resume"), "{args:?}");
    assert!(args.iter().any(|arg| arg.contains("rename X")), "{args:?}");
    assert!(client.listed(&patch).stuck.is_none());
}

#[test]
fn qa_close_under_review_ends_the_terminal_and_the_patch() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, _) = qa_reviewed_run(&fixture, &mut client);
    let pid = qa_run_pid(&fixture);

    let closed = client.close(
        &patch,
        pb_proto::Resolution::Dropped,
        pb_proto::Cleanup::Delete,
        true,
    );

    assert_eq!(or_panic(closed, "close").status, PatchStatus::Closed);
    eventually("the terminal is closed", || (!alive(&pid)).then_some(()));
    eventually("the queue is empty", || {
        client.asks().is_empty().then_some(())
    });
    eventually("the workdir is gone", || {
        (qa_count(&fixture, &patch, "WorkdirRemoved") == 1).then_some(())
    });
}

#[test]
fn qa_close_under_review_with_a_permission_open_empties_the_queue() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    fixture.fake(&format!(
        "echo \"$PATCHBAY_TOKEN\" > {calls}/token-$n\n\
         mkdir -p \"$(dirname \"$PATCHBAY_HANDOFF\")\"; printf '## Summary\\nDone.\\n' > \"$PATCHBAY_HANDOFF\"\n\
         stopping 'Done.'\nwhile IFS= read -r line; do :; done",
        calls = fixture.root.join("calls").display(),
    ));
    let workflow = AGENT.replace("headless", "interactive") + "review = { by = \"human\" }\n";
    let patch = or_panic(
        client.start(fixture.start_params(&workflow, "reviewed")),
        "patch.start",
    );
    let review = client.ask_of(&patch);
    assert_eq!(review.kind, pb_core::AskKind::Review);
    let hook = request_permission(worker(&fixture, 1));
    let permission = ask_after(&mut client, review.id);
    assert_eq!(permission.kind, pb_core::AskKind::Permission);

    let closed = client.close(
        &patch,
        pb_proto::Resolution::Dropped,
        pb_proto::Cleanup::Keep,
        true,
    );

    assert_eq!(or_panic(closed, "close").status, PatchStatus::Closed);
    let _ = hook.join();
    eventually("the queue is empty", || {
        client.asks().is_empty().then_some(())
    });
    assert!(answered_events(&fixture, &patch).is_empty());
}

#[test]
fn qa_a_headless_reviewed_run_that_ends_with_a_permission_open_asks_only_its_review() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    fixture.fake(&format!(
        "{}\necho \"$PATCHBAY_TOKEN\" > {}/token-$n\n\
         mkdir -p \"$(dirname \"$PATCHBAY_HANDOFF\")\"; printf '## Summary\\nDone.\\n' > \"$PATCHBAY_HANDOFF\"\n{}",
        Fixture::init_line(),
        fixture.root.join("calls").display(),
        until_exists(&release),
    ));
    let workflow = format!("{AGENT}review = {{ by = \"human\" }}\n");
    let patch = or_panic(
        client.start(fixture.start_params(&workflow, "reviewed")),
        "patch.start",
    );
    let hook = request_permission(worker(&fixture, 1));
    let permission = client.ask_of(&patch);
    assert_eq!(permission.kind, pb_core::AskKind::Permission);
    or_panic(fs::write(&release, ""), "release");

    let review = ask_after(&mut client, permission.id);
    let _ = hook.join();

    assert_eq!(review.kind, pb_core::AskKind::Review);
    let open: Vec<AskId> = client.asks().iter().map(|open| open.id).collect();
    assert_eq!(open, [review.id]);
    assert_eq!(qa_count(&fixture, &patch, "RunExited"), 1);
    let approve = pb_proto::ReviewAnswer::Approve;
    or_panic(
        client.answer_with(qa_review(review.id, approve, None)),
        "approve",
    );
    assert!(client.asks().is_empty());
    assert_eq!(client.listed(&patch).status, PatchStatus::Finished);
}

#[test]
fn qa_changes_fresh_under_review_closes_the_terminal_and_starts_a_new_session() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (patch, ask) = qa_reviewed_run(&fixture, &mut client);
    let pid = qa_run_pid(&fixture);

    let fresh = pb_proto::ReviewAnswer::Changes { fresh: true };
    or_panic(
        client.answer_with(qa_review(ask.id, fresh, Some("rename X"))),
        "changes fresh",
    );
    let again = eventually("the new run's review", || {
        client
            .asks()
            .into_iter()
            .find(|open| open.patch.to_string() == patch && open.id != ask.id)
    });

    assert_eq!(
        again.run.map(|run| run.to_string()).as_deref(),
        Some("p1/work#2")
    );
    assert!(!alive(&pid), "the first run's terminal is closed");
    assert!(!fixture.root.join("calls").join("typed-run").exists());
    let args = fixture.argv(2);
    assert!(!args.iter().any(|arg| arg == "--resume"), "{args:?}");
    assert!(args.iter().any(|arg| arg.contains("rename X")), "{args:?}");
    // The answered run's recording still ends with its done frame.
    let first = fixture
        .log(&patch)
        .into_iter()
        .find(|event| event["type"] == "TerminalStarted")
        .and_then(|event| event["terminal"].as_str().map(str::to_string));
    let file = format!("{}.pbrec", first.unwrap_or_default());
    let text = fs::read_to_string(fixture.home.join("recordings").join(file));
    let text = or_panic(text, "the recording");
    let last = text.lines().last().unwrap_or_default();
    let line: pb_proto::RecordingLine = or_panic(serde_json::from_str(last), "a line");
    assert!(
        matches!(line.frame.kind, Some(pb_proto::FrameKind::Done(_))),
        "{last}"
    );
}

// The main Conductor (#484, D56).

impl Client {
    fn open_main_conductor(&mut self) -> String {
        match self.call(Method::ConductorOpen) {
            Line::Response(response) => or_panic(
                response.result_as::<pb_proto::TerminalOpenedResult>(),
                "TerminalOpenedResult",
            )
            .terminal
            .to_string(),
            other => panic!("conductor.open: {other:?}"),
        }
    }

    fn close_main_conductor(&mut self) {
        match self.call(Method::ConductorClose) {
            Line::Response(_) => {}
            other => panic!("conductor.close: {other:?}"),
        }
    }
}

/// The daemon's log, the main Conductor's events.
fn daemon_events(fixture: &Fixture) -> Vec<Value> {
    fs::read_to_string(fixture.home.join("daemon.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn daemon_events_named(fixture: &Fixture, kind: &str) -> Vec<Value> {
    daemon_events(fixture)
        .into_iter()
        .filter(|event| event["type"] == kind)
        .collect()
}

/// The session the Conductor's launch `m` was given, once `claude` keeps it.
fn kept_session(fixture: &Fixture, m: u32) -> String {
    let argv = fixture.conductor_argv(m);
    let session = after(&argv, "--session-id")
        .or_else(|| after(&argv, "--resume"))
        .unwrap_or_else(|| panic!("no session: {argv:?}"))
        .to_string();
    let transcript = fixture
        .root
        .join(format!("login/.claude/projects/fake/{session}.jsonl"));
    eventually("claude keeps the session", || {
        transcript.exists().then_some(())
    });
    session
}

#[test]
fn conductor_open_spawns_one_session_and_returns_it_again() {
    let fixture = Fixture::new();
    fixture.conductor("pwd > \"$HOME/pwd\"\nbegins\nexec cat > /dev/null");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    assert_eq!(fixture.conductor_launches(), 0, "not at daemon start");

    let first = client.open_main_conductor();
    let second = fixture.connect().open_main_conductor();

    assert_eq!(first, second);
    let argv = fixture.conductor_argv(1);
    kept_session(&fixture, 1);
    assert_eq!(fixture.conductor_launches(), 1);
    assert!(after(&argv, "--session-id").is_some(), "{argv:?}");
    let prompt = after(&argv, "--append-system-prompt").unwrap_or_default();
    assert!(prompt.contains("main Conductor"), "{prompt}");
    assert!(prompt.contains("don't edit files"), "{prompt}");
    for absent in ["--model", "--permission-mode", "--"] {
        assert!(!argv.contains(&absent.to_string()), "{absent}: {argv:?}");
    }
    let tools = after(&argv, "--mcp-config").unwrap_or_default();
    assert!(tools.contains("\"mcp\""), "{argv:?}");
    let cwd = fs::read_to_string(fixture.root.join("login/pwd")).unwrap_or_default();
    assert_eq!(
        cwd.trim(),
        fixture.home.join("conductor").display().to_string()
    );
}

#[test]
fn conductor_close_then_open_starts_a_fresh_session() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let first = client.open_main_conductor();
    let session = kept_session(&fixture, 1);

    client.close_main_conductor();
    // Closing one that is closed changes nothing.
    client.close_main_conductor();
    let second = client.open_main_conductor();

    assert_ne!(first, second);
    let argv = fixture.conductor_argv(2);
    assert!(!argv.contains(&"--resume".to_string()), "{argv:?}");
    let fresh = after(&argv, "--session-id");
    assert!(fresh.is_some_and(|fresh| fresh != session), "{argv:?}");
    let error = client.input(terminal(&first), "late").expect_err("ended");
    assert_eq!(error.code, code::TERMINAL_ENDED);
}

#[test]
fn the_main_conductor_resumes_after_a_daemon_restart() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let first = fixture.connect().open_main_conductor();
    let session = kept_session(&fixture, 1);
    drop(daemon);

    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    client.call(Method::PatchList);
    assert_eq!(fixture.conductor_launches(), 1, "not at daemon start");
    let second = client.open_main_conductor();

    assert_ne!(first, second);
    let argv = fixture.conductor_argv(2);
    assert_eq!(after(&argv, "--resume"), Some(session.as_str()), "{argv:?}");
    let closed = daemon_events_named(&fixture, "TerminalClosed");
    assert_eq!(closed.len(), 1, "{closed:?}");
    assert_eq!(closed[0]["terminal"], first.as_str());
}

#[test]
fn a_main_conductor_that_exited_resumes_its_session() {
    let fixture = Fixture::new();
    fixture.conductor("begins\n[ $m = 1 ] && exit 0\nexec cat > /dev/null");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    client.open_main_conductor();
    let session = kept_session(&fixture, 1);
    eventually("its end is recorded", || {
        (daemon_events_named(&fixture, "TerminalClosed").len() == 1).then_some(())
    });

    client.open_main_conductor();

    let argv = fixture.conductor_argv(2);
    assert_eq!(after(&argv, "--resume"), Some(session.as_str()), "{argv:?}");
}

#[test]
fn the_main_conductor_resumes_the_session_it_moved_to() {
    let moved = "11111111-1111-4111-8111-111111111111";
    let fixture = Fixture::new();
    // Its `/clear`: a hook that names the session it moved to.
    let cleared = fixture.write_hook_lines(
        "cleared",
        &[(
            "user-prompt-submit",
            serde_json::json!({"prompt": "afresh", "session_id": moved}),
        )],
    );
    fixture.conductor(&format!(
        "if [ $m = 1 ]; then begins; sid={moved}; begins; {cleared}; fi\nexec cat > /dev/null"
    ));
    let daemon = fixture.serve();
    fixture.connect().open_main_conductor();
    eventually("the new session is recorded", || {
        daemon_events_named(&fixture, "SessionBound")
            .iter()
            .any(|event| event["session"] == moved)
            .then_some(())
    });
    drop(daemon);

    let _daemon = fixture.serve();
    fixture.connect().open_main_conductor();

    let argv = fixture.conductor_argv(2);
    assert_eq!(after(&argv, "--resume"), Some(moved), "{argv:?}");
}

#[test]
fn the_main_conductor_belongs_to_no_patch() {
    let fixture = Fixture::new();
    fixture.converse("Here.");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let id = client.open_main_conductor();

    or_panic(client.input(terminal(&id), "what needs me?\r"), "input");
    eventually("it was typed", || {
        (fixture.typed() == ["what needs me?"]).then_some(())
    });
    let resize = Method::TerminalResize(TerminalResize::new(terminal(&id), 30, 100));
    assert!(matches!(client.call(resize), Line::Response(_)));
    let close = Method::TerminalClose(TerminalClose::new(terminal(&id)));
    match client.call(close) {
        Line::Error(error) => assert_eq!(error.error.code, code::INVALID_PARAMS),
        other => panic!("terminal.close: {other:?}"),
    }
    frames_until(&fixture, terminal(&id), |text, _| text.contains("needs me"));
    assert_eq!(fixture.patch_dirs(), 0);
    let opened = daemon_events_named(&fixture, "TerminalOpened");
    assert_eq!(opened.len(), 1, "{opened:?}");
    assert_eq!(opened[0]["kind"], "conductor");
    assert_eq!(opened[0]["v"], 1);
    assert!(opened[0]["session"].is_string(), "{opened:?}");
}

// qa: attacks on the main Conductor's invariants (#484).

/// The error `method` got.
fn refused_with(client: &mut Client, method: Method) -> RpcError {
    let asked = format!("{method:?}");
    match client.call(method) {
        Line::Error(error) => error.error,
        other => panic!("{asked}: {other:?}"),
    }
}

/// The token the main Conductor's launch `m` got, which its script writes
/// with [`NOTES_TOKEN`].
fn main_conductor_token(fixture: &Fixture, m: u32) -> String {
    let path = fixture.root.join(format!("login/token-{m}"));
    eventually("the token is noted", || {
        fs::read_to_string(&path)
            .ok()
            .filter(|token| token.ends_with('\n'))
    })
    .trim()
    .to_string()
}

const NOTES_TOKEN: &str = "echo \"$PATCHBAY_TOKEN\" > \"$HOME/token-$m\"\n";

#[test]
fn qa_many_main_conductor_opens_at_once_launch_one() {
    let fixture = Fixture::new();
    let _daemon = fixture.serve();

    let opened: Vec<String> = thread::scope(|scope| {
        let opens: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| fixture.connect().open_main_conductor()))
            .collect();
        opens
            .into_iter()
            .map(|open| or_panic(open.join(), "an open"))
            .collect()
    });

    assert!(opened.iter().all(|id| *id == opened[0]), "{opened:?}");
    kept_session(&fixture, 1);
    assert_eq!(fixture.conductor_launches(), 1);
    assert_eq!(daemon_events_named(&fixture, "TerminalOpened").len(), 1);
}

#[test]
fn qa_a_main_conductor_nobody_wrote_to_starts_again_after_a_restart() {
    let fixture = Fixture::new();
    // `claude` keeps no transcript before the first message.
    fixture.conductor("exec cat > /dev/null");
    let daemon = fixture.serve();
    fixture.connect().open_main_conductor();
    fixture.conductor_argv(1);
    drop(daemon);

    let _daemon = fixture.serve();
    fixture.connect().open_main_conductor();

    let argv = fixture.conductor_argv(2);
    assert!(after(&argv, "--session-id").is_some(), "{argv:?}");
    assert!(!argv.contains(&"--resume".to_string()), "{argv:?}");
}

#[test]
fn qa_closing_the_main_conductor_after_a_restart_ends_its_session() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let first = fixture.connect().open_main_conductor();
    let session = kept_session(&fixture, 1);
    drop(daemon);

    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    client.close_main_conductor();
    client.close_main_conductor();

    assert_eq!(fixture.conductor_launches(), 1, "closing opens nothing");
    let closed = daemon_events_named(&fixture, "TerminalClosed");
    assert_eq!(closed.len(), 1, "{closed:?}");
    assert_eq!(closed[0]["terminal"], first.as_str());
    assert_eq!(daemon_events_named(&fixture, "ConductorClosed").len(), 1);
    client.open_main_conductor();
    let argv = fixture.conductor_argv(2);
    let fresh = after(&argv, "--session-id");
    assert!(fresh.is_some_and(|fresh| fresh != session), "{argv:?}");
}

#[test]
fn qa_a_torn_last_line_in_the_daemon_log_is_dropped() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    fixture.connect().open_main_conductor();
    let session = kept_session(&fixture, 1);
    drop(daemon);
    let log = fixture.home.join("daemon.jsonl");
    let whole = or_panic(fs::read_to_string(&log), "daemon.jsonl");
    or_panic(
        fs::write(&log, format!("{whole}{{\"v\":1,\"type\":\"Conduc")),
        "torn line",
    );

    let _daemon = fixture.serve();
    fixture.connect().open_main_conductor();

    let argv = fixture.conductor_argv(2);
    assert_eq!(after(&argv, "--resume"), Some(session.as_str()), "{argv:?}");
    let text = or_panic(fs::read_to_string(&log), "daemon.jsonl");
    for line in text.lines() {
        or_panic(serde_json::from_str::<Value>(line), line);
    }
}

#[test]
fn qa_the_main_conductors_token_drives_no_terminal_and_forgets_nothing() {
    let fixture = Fixture::new();
    fixture.conductor(&format!("{NOTES_TOKEN}begins\nexec cat > /dev/null"));
    let _daemon = fixture.serve();
    let mut person = fixture.connect();
    let id = person.open_main_conductor();
    let token = main_conductor_token(&fixture, 1);

    let mut own = fixture.connect();
    assert!(matches!(own.initialize_with(&token), Line::Response(_)));
    own.list();
    // Saying hello again without the token doesn't shed it.
    own.initialize("patchbay-cli");
    let bytes = base64::engine::general_purpose::STANDARD.encode("rm\r");
    for method in [
        Method::ConductorOpen,
        Method::ConductorClose,
        Method::TerminalInput(TerminalInput::new(terminal(&id), bytes)),
        Method::PatchForget {
            patch: patch_id("00000000-0000-0000-0000-000000000001"),
        },
    ] {
        refused_with(&mut own, method);
    }
    assert_eq!(fixture.patch_dirs(), 0);
    assert_eq!(person.open_main_conductor(), id, "it is still open");

    // Nor does the end of its terminal free it.
    person.close_main_conductor();
    let mut late = fixture.connect();
    if matches!(late.initialize_with(&token), Line::Response(_)) {
        refused_with(&mut late, Method::ConductorOpen);
    }
}

#[test]
fn qa_a_hook_after_the_main_conductor_closed_binds_nothing() {
    let fixture = Fixture::new();
    fixture.conductor(&format!("{NOTES_TOKEN}begins\nexec cat > /dev/null"));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    client.open_main_conductor();
    let session = kept_session(&fixture, 1);
    let token = main_conductor_token(&fixture, 1);
    let mut hook = fixture.connect();
    hook.initialize_with(&token);
    client.close_main_conductor();

    let _ = hook.hook_with(
        "session-end",
        serde_json::json!({"session_id": session.as_str()}),
    );

    assert!(daemon_events_named(&fixture, "SessionBound").is_empty());
    client.open_main_conductor();
    let argv = fixture.conductor_argv(2);
    let fresh = after(&argv, "--session-id");
    assert!(fresh.is_some_and(|fresh| fresh != session), "{argv:?}");
}

#[test]
fn qa_the_main_conductors_terminal_before_a_restart_has_ended() {
    let fixture = Fixture::new();
    let daemon = fixture.serve();
    let first = fixture.connect().open_main_conductor();
    kept_session(&fixture, 1);
    drop(daemon);

    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let second = client.open_main_conductor();

    assert_ne!(first, second);
    let error = client.input(terminal(&first), "late").expect_err("ended");
    assert_eq!(error.code, code::TERMINAL_ENDED, "{error:?}");
    let resize = Method::TerminalResize(TerminalResize::new(terminal(&first), 30, 100));
    let error = refused_with(&mut client, resize);
    assert_eq!(error.code, code::TERMINAL_ENDED, "{error:?}");
    let close = Method::TerminalClose(TerminalClose::new(terminal(&first)));
    let error = refused_with(&mut client, close);
    assert_eq!(error.code, code::INVALID_PARAMS, "{error:?}");
}

#[test]
fn qa_the_main_conductor_opens_once_claude_is_on_the_path() {
    let fixture = Fixture::new();
    let profile = fixture.root.join("login/.profile");
    or_panic(fs::write(&profile, "PATH=/usr/bin:/bin\n"), ".profile");
    let _daemon = fixture.serve_with(&[("PATCHBAY_CLAUDE", Path::new("claude"))]);
    let mut client = fixture.connect();
    let error = refused_with(&mut client, Method::ConductorOpen);
    assert!(
        error.message.contains("set PATCHBAY_CLAUDE"),
        "it says what to do: {error:?}"
    );
    assert!(
        !error.message.contains("agent steps"),
        "nobody opening a chat started a step: {error:?}"
    );
    assert!(
        daemon_events(&fixture).is_empty(),
        "nothing was opened: {:?}",
        daemon_events(&fixture)
    );

    // The person installs `claude`, whose installer adds it to their PATH.
    let path = format!("PATH={}:/usr/bin:/bin\n", fixture.root.display());
    or_panic(fs::write(&profile, path), ".profile");
    let opened = client.call(Method::ConductorOpen);

    assert!(matches!(opened, Line::Response(_)), "{opened:?}");
}

#[test]
fn qa_a_stopping_daemon_doesnt_wait_for_the_main_conductors_version() {
    let fixture = Fixture::new();
    let started = fixture.root.join("started");
    or_panic(
        program::write(
            &fixture.claude,
            format!("#!/bin/sh\ntouch {}\nexec sleep 60\n", started.display()),
        ),
        "a claude that hangs",
    );
    let mut daemon = fixture.serve();
    let mut client = fixture.connect();

    let stopped_in = thread::scope(|scope| {
        scope.spawn(|| {
            let request = Line::Request(Request {
                id: RequestId::Number(1),
                method: Method::ConductorOpen,
            });
            let text = or_panic(pb_proto::to_line(&request), "request line") + "\n";
            or_panic(client.stream.write_all(text.as_bytes()), "conductor.open");
        });
        eventually("its version is asked", || started.exists().then_some(()));
        let asked = Instant::now();
        let pid = daemon.child.id().to_string();
        or_panic(
            Command::new("kill").args(["-TERM", &pid]).status(),
            "kill -TERM",
        );
        eventually("the daemon exits", || {
            daemon.child.try_wait().ok().flatten()
        });
        asked.elapsed()
    });

    assert!(stopped_in < Duration::from_secs(5), "{stopped_in:?}");
}

#[test]
fn qa_a_main_conductor_whose_child_outlives_it_is_closed() {
    let fixture = Fixture::new();
    // A dev server it left in the background holds its terminal.
    fixture.conductor(
        "begins\n[ $m = 1 ] || exec cat > /dev/null\n(trap '' HUP; exec sleep 20) &\nexit 0",
    );
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let first = client.open_main_conductor();
    kept_session(&fixture, 1);

    eventually("its end is recorded", || {
        (daemon_events_named(&fixture, "TerminalClosed").len() == 1).then_some(())
    });

    assert_ne!(client.open_main_conductor(), first);
}

/// A daemon on a log whose second line is `line`: what an open answers.
fn open_refused_on(line: &str) -> RpcError {
    let fixture = Fixture::new();
    or_panic(fs::create_dir_all(&fixture.home), "data folder");
    let closed = r#"{"v":1,"type":"ConductorClosed","at":"2026-12-29T10:00:00Z"}"#;
    let log = format!("{closed}\n{line}\n");
    let path = fixture.home.join("daemon.jsonl");
    or_panic(fs::write(&path, &log), "daemon.jsonl");
    // It starts, and serves its patches, whatever that log says.
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    client.list();

    let error = refused_with(&mut client, Method::ConductorOpen);

    assert_eq!(fixture.conductor_launches(), 0);
    assert_eq!(or_panic(fs::read_to_string(&path), "daemon.jsonl"), log);
    error
}

#[test]
fn a_daemon_log_line_of_a_later_version_is_refused_by_its_number() {
    let error = open_refused_on(r#"{"v":2,"type":"ConductorClosed","at":"2026-12-29T10:00:00Z"}"#);
    assert!(error.message.contains("line 2"), "{error:?}");
    assert!(error.message.contains("version 2"), "{error:?}");
}

#[test]
fn a_malformed_daemon_log_line_is_refused_by_its_number() {
    let error = open_refused_on(r#"{"v":1,"type":"ConductorClosed"}"#);
    assert!(error.message.contains("line 2"), "{error:?}");
}

#[test]
fn a_late_hook_of_the_session_before_a_clear_binds_nothing() {
    let moved = "11111111-1111-4111-8111-111111111111";
    let fixture = Fixture::new();
    // `claude` doesn't wait for an async hook: one can arrive after the
    // `/clear` and the next prompt.
    let hooks = fixture.write_hook_lines(
        "late",
        &[
            (
                "user-prompt-submit",
                serde_json::json!({"prompt": "afresh", "session_id": moved}),
            ),
            (
                "post-tool-use",
                serde_json::json!({"tool_name": "Bash", "session_id": "@SID@"}),
            ),
        ],
    );
    let sent = fixture.root.join("sent");
    fixture.conductor(&format!(
        "if [ $m = 1 ]; then begins; {hooks}; touch {}; fi\nexec cat > /dev/null",
        sent.display()
    ));
    let _daemon = fixture.serve();
    fixture.connect().open_main_conductor();

    eventually("both hooks were answered", || sent.exists().then_some(()));

    let bound = daemon_events_named(&fixture, "SessionBound");
    assert_eq!(bound.len(), 1, "{bound:?}");
    assert_eq!(bound[0]["session"], moved);
}

#[test]
fn a_main_conductor_nobody_wrote_to_starts_again_where_nobody_can_look() {
    let fixture = Fixture::new();
    // A file where the folder of transcripts goes: it can't be listed.
    or_panic(
        fs::create_dir(fixture.root.join("login/.claude")),
        ".claude",
    );
    or_panic(
        fs::write(fixture.root.join("login/.claude/projects"), ""),
        "projects",
    );
    let submits = fixture.write_hook_lines(
        "submits",
        &[(
            "user-prompt-submit",
            serde_json::json!({"prompt": "hi", "session_id": "@SID@"}),
        )],
    );
    fixture.conductor(&format!("[ $m = 2 ] && {submits}\nexit 0"));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    for m in 1..=3 {
        client.open_main_conductor();
        eventually("its end is recorded", || {
            (daemon_events_named(&fixture, "TerminalClosed").len() == m).then_some(())
        });
    }

    let second = fixture.conductor_argv(2);
    assert!(after(&second, "--session-id").is_some(), "{second:?}");
    // The second one got a message, so `claude` kept it.
    let third = fixture.conductor_argv(3);
    assert_eq!(
        after(&third, "--resume"),
        after(&second, "--session-id"),
        "{third:?}"
    );
}

#[test]
fn an_open_after_the_main_conductors_exit_was_seen_is_a_new_terminal() {
    let fixture = Fixture::new();
    fixture.conductor("exit 0");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let mut before = client.open_main_conductor();
    for _ in 0..10 {
        frames_until(&fixture, terminal(&before), |_, frame| {
            matches!(frame.kind, Some(pb_proto::FrameKind::Exit { .. }))
        });
        let next = client.open_main_conductor();
        assert_ne!(next, before, "the one whose end the client saw");
        before = next;
    }
}

#[test]
fn a_stopping_daemon_doesnt_wait_for_a_patchs_version() {
    let fixture = Fixture::new();
    let started = fixture.root.join("started");
    or_panic(
        program::write(
            &fixture.claude,
            format!("#!/bin/sh\ntouch {}\nexec sleep 60\n", started.display()),
        ),
        "a claude that hangs",
    );
    let mut daemon = fixture.serve();
    let start = Method::PatchStart(fixture.start_session("hello"));
    assert!(matches!(fixture.connect().call(start), Line::Response(_)));
    eventually("its version is asked", || started.exists().then_some(()));

    let asked = Instant::now();
    let pid = daemon.child.id().to_string();
    or_panic(
        Command::new("kill").args(["-TERM", &pid]).status(),
        "kill -TERM",
    );
    eventually("the daemon exits", || {
        daemon.child.try_wait().ok().flatten()
    });

    let stopped_in = asked.elapsed();
    assert!(stopped_in < Duration::from_secs(5), "{stopped_in:?}");
}

/// Makes the fake `claude --version` hang while the first path is there; it
/// makes the second one when it is asked.
fn hold_version(fixture: &Fixture) -> (PathBuf, PathBuf) {
    let (held, asked) = (
        fixture.root.join("version-held"),
        fixture.root.join("version-asked"),
    );
    or_panic(fs::write(&held, ""), "the hold");
    // Where `program::write` keeps the script.
    let body = fixture.root.join("claude.body");
    let text = or_panic(fs::read_to_string(&body), "fake claude");
    let slow = text.replacen(
        "= --version ]; then ",
        &format!(
            "= --version ]; then : > {}; while [ -e {} ]; do sleep 0.05; done; ",
            asked.display(),
            held.display()
        ),
        1,
    );
    assert_ne!(text, slow, "the fake answers --version");
    or_panic(fs::write(&body, slow), "fake claude");
    (held, asked)
}

fn terminate(daemon: &mut Daemon) {
    let pid = daemon.child.id().to_string();
    or_panic(
        Command::new("kill").args(["-TERM", &pid]).status(),
        "kill -TERM",
    );
    eventually("the daemon exits", || {
        daemon.child.try_wait().ok().flatten()
    });
}

#[test]
fn qa_a_stop_while_the_main_conductor_opens_leaves_nothing_behind() {
    let fixture = Fixture::new();
    let (held, asked) = hold_version(&fixture);
    let mut daemon = fixture.serve();
    let mut client = fixture.connect();
    thread::scope(|scope| {
        scope.spawn(|| {
            let request = Line::Request(Request {
                id: RequestId::Number(1),
                method: Method::ConductorOpen,
            });
            let text = or_panic(pb_proto::to_line(&request), "request line") + "\n";
            or_panic(client.stream.write_all(text.as_bytes()), "conductor.open");
        });
        eventually("its version is asked", || asked.exists().then_some(()));
        terminate(&mut daemon);
    });
    assert!(
        daemon_events(&fixture).is_empty(),
        "{:?}",
        daemon_events(&fixture)
    );
    assert_eq!(fixture.conductor_launches(), 0);
    or_panic(fs::remove_file(&held), "release");

    let _daemon = fixture.serve();
    fixture.connect().open_main_conductor();

    let argv = fixture.conductor_argv(1);
    assert!(after(&argv, "--session-id").is_some(), "{argv:?}");
}

#[test]
fn qa_a_first_message_outlives_a_stop_while_the_conductors_version_is_read() {
    let fixture = Fixture::new();
    fixture.fake_session("Hello.");
    let (held, asked) = hold_version(&fixture);
    let mut daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("hello")), "patch.start");
    eventually("its version is asked", || asked.exists().then_some(()));
    terminate(&mut daemon);
    drop(client);
    assert!(conductor_terminals(&fixture, &patch).is_empty());
    or_panic(fs::remove_file(&held), "release");

    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    let argv = fixture.conductor_argv(1);
    assert_eq!(argv.last().map(String::as_str), Some("hello"), "{argv:?}");
    wait_for_runs_done(&fixture, &mut client, &patch, 1);
}

#[test]
fn qa_a_first_message_outlives_a_pause_while_the_conductors_version_is_read() {
    let fixture = Fixture::new();
    fixture.fake_session("Hello.");
    let (held, asked) = hold_version(&fixture);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("hello")), "patch.start");
    eventually("its version is asked", || asked.exists().then_some(()));

    or_panic(client.pause(&patch), "patch.pause");
    assert!(conductor_terminals(&fixture, &patch).is_empty());
    or_panic(fs::remove_file(&held), "release");
    or_panic(client.resume(&patch), "patch.resume");

    let argv = fixture.conductor_argv(1);
    assert_eq!(argv.last().map(String::as_str), Some("hello"), "{argv:?}");
    wait_for_runs_done(&fixture, &mut client, &patch, 1);
    assert_eq!(fixture.conductor_launches(), 1);
}

#[test]
fn qa_the_main_conductor_reopens_with_what_the_login_shell_says_now() {
    let fixture = Fixture::new();
    let profile = fixture.root.join("login/.profile");
    let set = |key: &str| {
        or_panic(
            fs::write(&profile, format!("export QA_KEY={key}\n")),
            ".profile",
        );
    };
    fixture.conductor("echo \"$QA_KEY\" > \"$HOME/key-$m\"\nbegins\nexec cat > /dev/null");
    set("old");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    client.open_main_conductor();
    kept_session(&fixture, 1);
    client.close_main_conductor();

    set("new");
    client.open_main_conductor();
    kept_session(&fixture, 2);

    let key = |m: u32| {
        fs::read_to_string(fixture.root.join(format!("login/key-{m}"))).unwrap_or_default()
    };
    assert_eq!((key(1).trim(), key(2).trim()), ("old", "new"));
}

#[test]
fn qa_opens_at_once_without_a_claude_are_all_refused_and_record_nothing() {
    let fixture = Fixture::new();
    or_panic(
        fs::write(fixture.root.join("login/.profile"), "PATH=/usr/bin:/bin\n"),
        ".profile",
    );
    let _daemon = fixture.serve_with(&[("PATCHBAY_CLAUDE", Path::new("claude"))]);

    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let error = refused_with(&mut fixture.connect(), Method::ConductorOpen);
                assert!(error.message.contains("set PATCHBAY_CLAUDE"), "{error:?}");
            });
        }
    });

    fixture.connect().close_main_conductor();
    assert!(daemon_events(&fixture).is_empty());
}

#[test]
fn qa_where_nobody_can_look_a_message_counts_for_its_own_session_only() {
    let fixture = Fixture::new();
    or_panic(
        fs::create_dir(fixture.root.join("login/.claude")),
        ".claude",
    );
    or_panic(
        fs::write(fixture.root.join("login/.claude/projects"), ""),
        "projects",
    );
    let submits = fixture.write_hook_lines(
        "submits",
        &[(
            "user-prompt-submit",
            serde_json::json!({"prompt": "hi", "session_id": "@SID@"}),
        )],
    );
    // Only the first launch gets a message.
    fixture.conductor(&format!("[ $m = 1 ] && {submits}\nexit 0"));
    let mut daemon = fixture.serve();
    let ended = |m: usize| {
        eventually("its end is recorded", || {
            (daemon_events_named(&fixture, "TerminalClosed").len() == m).then_some(())
        });
    };
    for m in 1..=3 {
        fixture.connect().open_main_conductor();
        ended(m);
        // The message is remembered over a restart too.
        if m == 2 {
            drop(daemon);
            daemon = fixture.serve();
        }
    }
    fixture.connect().close_main_conductor();
    for m in 4..=5 {
        fixture.connect().open_main_conductor();
        ended(m);
    }

    let first = fixture.conductor_argv(1);
    let session = after(&first, "--session-id");
    for m in 2..=3 {
        let argv = fixture.conductor_argv(m);
        assert_eq!(after(&argv, "--resume"), session, "{m}: {argv:?}");
    }
    for m in 4..=5 {
        let argv = fixture.conductor_argv(m);
        assert_eq!(after(&argv, "--resume"), None, "{m}: {argv:?}");
        assert_ne!(after(&argv, "--session-id"), session, "{m}: {argv:?}");
    }
}

#[test]
fn qa_every_terminal_of_every_earlier_daemon_has_ended() {
    let fixture = Fixture::new();
    let mut earlier = Vec::new();
    for _ in 0..2 {
        let _daemon = fixture.serve();
        let mut client = fixture.connect();
        earlier.push(client.open_main_conductor());
        client.close_main_conductor();
        earlier.push(client.open_main_conductor());
    }

    // Before anything is opened: the log alone tells it.
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    for id in &earlier {
        let error = client.input(terminal(id), "late").expect_err("ended");
        assert_eq!(error.code, code::TERMINAL_ENDED, "{error:?}");
    }
    let unknown = "22222222-2222-4222-8222-222222222222";
    let error = client.input(terminal(unknown), "x").expect_err("unknown");
    assert_eq!(error.code, code::UNKNOWN_TERMINAL, "{error:?}");
}

#[test]
fn qa_the_main_conductor_resumes_a_session_it_went_back_to() {
    let moved = "11111111-1111-4111-8111-111111111111";
    let fixture = Fixture::new();
    let prompt =
        |session: &str| serde_json::json!({"prompt": "go on", "session_id": session.to_string()});
    // A message, `/clear` and a message, then `/resume` of the first session;
    // a duplicate of each hook, and ones that name no session.
    let hooks = fixture.write_hook_lines(
        "back",
        &[
            ("user-prompt-submit", prompt("@SID@")),
            ("stop", prompt("@SID@")),
            ("user-prompt-submit", prompt(moved)),
            ("stop", prompt(moved)),
            ("user-prompt-submit", serde_json::json!({})),
            ("user-prompt-submit", serde_json::json!({"session_id": ""})),
            ("stop", prompt("@SID@")),
        ],
    );
    fixture.conductor(&format!(
        "if [ $m = 1 ]; then begins; {hooks}; exit 0; fi\nexec cat > /dev/null"
    ));
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    client.open_main_conductor();
    let session = kept_session(&fixture, 1);
    eventually("its end is recorded", || {
        (daemon_events_named(&fixture, "TerminalClosed").len() == 1).then_some(())
    });

    client.open_main_conductor();

    let bound: Vec<Value> = daemon_events_named(&fixture, "SessionBound")
        .into_iter()
        .map(|event| event["session"].clone())
        .collect();
    assert_eq!(bound, [session.as_str(), moved, session.as_str()]);
    let argv = fixture.conductor_argv(2);
    assert_eq!(after(&argv, "--resume"), Some(session.as_str()), "{argv:?}");
}

// The main Conductor's actions on any patch (#485, D56).

/// Has the main Conductor, and no patch's, note its token.
fn noting_the_main_token(fixture: &Fixture) {
    fixture.conductor(
        "[ -n \"$PATCHBAY_MAIN_CONDUCTOR\" ] && echo \"$PATCHBAY_TOKEN\" > \"$HOME/main-token\"\n\
         exec cat > /dev/null",
    );
}

/// A connection that is the main Conductor, as its `patchbay mcp` is.
fn as_main_conductor(fixture: &Fixture) -> Client {
    fixture.connect().open_main_conductor();
    let path = fixture.root.join("login/main-token");
    let token = eventually("the main Conductor noted its token", || {
        fs::read_to_string(&path)
            .ok()
            .filter(|token| token.ends_with('\n'))
    });
    let mut client = fixture.connect();
    let line = client.call(Method::Initialize(InitializeParams {
        client: "patchbay-mcp".to_string(),
        protocol_version: PROTOCOL_VERSION,
        token: Some(token.trim().to_string()),
    }));
    assert!(matches!(line, Line::Response(_)), "initialize: {line:?}");
    client
}

/// A shell step that ends the phase with success.
const PASSES: &str = "name = \"Check\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = \"true\"\n";

fn by_main_conductor(fixture: &Fixture, patch: &str, kind: &str) {
    let events = events_named(fixture, patch, kind);
    assert!(!events.is_empty(), "no {kind}");
    for event in events {
        assert_eq!(event["by"]["kind"], "main-conductor", "{event}");
    }
}

#[test]
fn the_main_conductor_starts_a_patch_in_a_repo() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);

    let patch = or_panic(
        main.start(fixture.start_params(&shell_flow("true"), "from the chat")),
        "patch.start",
    );

    main.ask_of(&patch);
    let row = main
        .list()
        .into_iter()
        .find(|row| row.id.to_string() == patch)
        .expect("listed");
    assert_eq!(Path::new(&row.repo), fixture.repo);
}

#[test]
fn the_main_conductor_answers_an_ask_on_any_patch() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let one = patch_at_its_ask(&fixture, &mut client, "one");
    let two = patch_at_its_ask(&fixture, &mut client, "two");
    let mut main = as_main_conductor(&fixture);
    let close = AnswerAction::Close {
        resolution: Resolution::Done,
        cleanup: Cleanup::Keep,
    };

    for patch in [&one, &two] {
        let ask = main.ask_of(patch).id;
        or_panic(main.answer(ask, close.clone()), "ask.answer");
    }

    eventually("both asks are answered", || {
        client.asks().is_empty().then_some(())
    });
    for patch in [&one, &two] {
        assert_eq!(
            actors(&fixture, patch, "Answered"),
            [("main-conductor".to_string(), "mcp".to_string())]
        );
    }
}

#[test]
fn the_main_conductors_actions_are_by_main_conductor() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    let patch = or_panic(
        main.start(fixture.start_params(&shell_flow("true"), "asks")),
        "patch.start",
    );
    main.ask_of(&patch);

    or_panic(main.pause(&patch), "patch.pause");
    or_panic(main.resume(&patch), "patch.resume");
    // A close that answers the open ask, then one of a finished patch.
    or_panic(
        main.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );
    or_panic(main.reopen(&patch), "patch.reopen");
    let finished = or_panic(
        main.start(fixture.start_params(PASSES, "passes")),
        "patch.start",
    );
    eventually("it finishes", || {
        (events_named(&fixture, &finished, "PhaseStarted").len() == 1
            && main
                .list()
                .iter()
                .any(|row| row.id.to_string() == finished && row.status == PatchStatus::Finished))
        .then_some(())
    });
    let again = WorkflowSource {
        path: "again.toml".to_string(),
        text: shell_flow("true"),
    };
    or_panic(
        main.follow_up(&finished, Some(again), ""),
        "patch.follow_up",
    );
    main.ask_of(&finished);
    or_panic(
        main.close(&finished, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );

    for kind in [
        "PatchOpened",
        "PatchPaused",
        "PatchResumed",
        "Answered",
        "PatchClosed",
        "PatchReopened",
    ] {
        by_main_conductor(&fixture, &patch, kind);
    }
    for kind in ["PatchOpened", "Answered", "PatchClosed"] {
        by_main_conductor(&fixture, &finished, kind);
    }
}

#[test]
fn qa_the_main_conductor_interrupts_any_patchs_run_by_main_conductor() {
    let fixture = Fixture::new();
    fake_until_interrupted(&fixture, "");
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    let ready = fixture.root.join("calls/ready");
    eventually("claude waits", || ready.exists().then_some(()));

    let mut main = as_main_conductor(&fixture);
    or_panic(main.interrupt(&patch, None), "patch.interrupt");

    client.ask_of(&patch);
    by_main_conductor(&fixture, &patch, "Interrupted");
}

#[test]
fn the_main_conductor_cannot_delete_unfinished_work() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(&shell_flow("echo hi > dirty.txt"), "check")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let workdir = workdir_of(&fixture, &patch);
    let mut main = as_main_conductor(&fixture);
    let delete = |confirm| {
        Method::PatchClose(pb_proto::PatchClose {
            patch: patch_id(&patch),
            resolution: Resolution::Dropped,
            cleanup: Cleanup::Delete,
            confirm,
        })
    };
    let answer = Method::AskAnswer(AskAnswer {
        ask,
        choice: None,
        text: None,
        action: Some(AnswerAction::Close {
            resolution: Resolution::Dropped,
            cleanup: Cleanup::Delete,
        }),
        review: None,
        confirm: true,
    });

    for method in [delete(false), delete(true), answer] {
        let error = main.refusal_of(method);
        assert_eq!(error.code, code::UNFINISHED_WORK, "{error:?}");
    }
    // Closed with its workdir kept, a later delete is refused too.
    or_panic(
        main.close(&patch, Resolution::Dropped, Cleanup::Keep, false),
        "patch.close",
    );
    let error = main.refusal_of(delete(true));

    assert_eq!(error.code, code::UNFINISHED_WORK, "{error:?}");
    assert!(Path::new(&workdir).join("dirty.txt").exists());
}

#[test]
fn the_main_conductor_cannot_forget_a_patch() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = patch_at_its_ask(&fixture, &mut client, "one");
    let mut main = as_main_conductor(&fixture);
    let workdir = workdir_of(&fixture, &patch);
    or_panic(
        main.close(&patch, Resolution::Done, Cleanup::Delete, false),
        "patch.close",
    );
    eventually("the workdir is gone", || {
        (!Path::new(&workdir).exists()).then_some(())
    });

    let error = main.forget(&patch).expect_err("stays the person's");

    assert!(error.message.contains("main Conductor"), "{error:?}");
    eventually("the person forgets it", || client.forget(&patch).ok());
}

#[test]
fn the_main_conductor_cannot_go_past_a_run_cap() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let flow = format!("{}max_runs = 1\n", shell_flow("true"));
    let patch = or_panic(
        client.start(fixture.start_params(&flow, "capped")),
        "patch.start",
    );
    let ask = client.ask_of(&patch).id;
    let mut main = as_main_conductor(&fixture);
    let rerun = AnswerAction::Rerun { from_start: false };

    let error = main.answer(ask, rerun.clone()).expect_err("past the cap");

    assert!(error.message.contains("person"), "{error:?}");
    or_panic(client.answer(ask, rerun), "a person goes past it");
}

/// Closes `patch` with delete, confirmed: what the main Conductor may never
/// do over unfinished work.
fn delete_anyway(patch: &str) -> Method {
    Method::PatchClose(pb_proto::PatchClose {
        patch: patch_id(patch),
        resolution: Resolution::Dropped,
        cleanup: Cleanup::Delete,
        confirm: true,
    })
}

#[test]
fn qa_the_main_conductor_deletes_no_commits_and_no_locked_workdir() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    let commit = "echo hi > new.txt; git add new.txt; \
                  git -c user.name=qa -c user.email=qa@example.com commit -qm work";
    let lock = "git worktree lock .";

    for (name, command) in [("commits", commit), ("locked", lock)] {
        let patch = or_panic(
            main.start(fixture.start_params(&shell_flow(command), name)),
            "patch.start",
        );
        let ask = main.ask_of(&patch).id;
        let workdir = workdir_of(&fixture, &patch);

        let error = main.refusal_of(delete_anyway(&patch));

        assert_eq!(error.code, code::UNFINISHED_WORK, "{name}: {error:?}");
        assert!(Path::new(&workdir).exists(), "{name}");
        assert_eq!(main.ask_of(&patch).id, ask, "{name}: the ask is open still");
        assert_eq!(events_named(&fixture, &patch, "PatchClosed").len(), 0);
    }
}

#[test]
fn qa_the_main_conductor_deletes_no_work_of_a_running_or_paused_patch() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    let patch = or_panic(
        main.start(fixture.start_params(&shell_flow("echo hi > dirty.txt; sleep 60"), "busy")),
        "patch.start",
    );
    let dirty = eventually("the step wrote", || {
        let ready = events_named(&fixture, &patch, "WorkdirReady");
        let dirty = Path::new(ready.first()?["path"].as_str()?).join("dirty.txt");
        dirty.exists().then_some(dirty)
    });

    let running = main.refusal_of(delete_anyway(&patch));
    assert_eq!(running.code, code::UNFINISHED_WORK, "{running:?}");
    assert_eq!(events_named(&fixture, &patch, "RunExited").len(), 0);

    or_panic(main.pause(&patch), "patch.pause");
    let paused = main.refusal_of(delete_anyway(&patch));

    assert_eq!(paused.code, code::UNFINISHED_WORK, "{paused:?}");
    assert!(dirty.exists());
    assert_eq!(main.listed(&patch).status, PatchStatus::Paused);
}

#[test]
fn qa_after_a_restart_the_main_conductor_still_deletes_no_kept_work() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    let patch = or_panic(
        main.start(fixture.start_params(&shell_flow("echo hi > dirty.txt"), "kept")),
        "patch.start",
    );
    main.ask_of(&patch);
    let workdir = workdir_of(&fixture, &patch);
    or_panic(
        main.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );
    drop(daemon);
    or_panic(
        fs::remove_file(fixture.root.join("login/main-token")),
        "the old token",
    );

    // The log with its `by` reads back.
    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    assert_eq!(main.listed(&patch).status, PatchStatus::Closed);
    let error = main.refusal_of(delete_anyway(&patch));

    assert_eq!(error.code, code::UNFINISHED_WORK, "{error:?}");
    assert!(Path::new(&workdir).join("dirty.txt").exists());
    or_panic(main.reopen(&patch), "patch.reopen");
    by_main_conductor(&fixture, &patch, "PatchReopened");
}

#[test]
fn qa_a_second_initialize_without_the_token_is_still_the_main_conductor() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    let patch = or_panic(
        main.start(fixture.start_params(&shell_flow("echo hi > dirty.txt"), "check")),
        "patch.start",
    );
    main.ask_of(&patch);

    main.initialize("patchbay-cli");

    let error = main.refusal_of(delete_anyway(&patch));
    assert_eq!(error.code, code::UNFINISHED_WORK, "{error:?}");
    or_panic(main.pause(&patch), "patch.pause");
    by_main_conductor(&fixture, &patch, "PatchPaused");
}

#[test]
fn qa_the_main_conductor_reopens_a_patch_three_times_and_no_more() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut person = fixture.connect();
    let mut main = as_main_conductor(&fixture);
    let patch = patch_at_its_ask(&fixture, &mut main, "again");
    let close = |main: &mut Client| {
        or_panic(
            main.close(&patch, Resolution::Done, Cleanup::Keep, false),
            "patch.close",
        );
    };

    for _ in 0..3 {
        close(&mut main);
        or_panic(main.reopen(&patch), "patch.reopen");
        main.ask_of(&patch);
    }
    close(&mut main);
    let error = main.reopen(&patch).expect_err("past the cap");

    assert!(error.message.contains("person"), "{error:?}");
    assert_eq!(person.listed(&patch).status, PatchStatus::Closed);
    or_panic(person.reopen(&patch), "a person goes past it");
}

#[test]
fn qa_the_main_conductor_starts_no_phase_past_the_cap() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut person = fixture.connect();
    let mut main = as_main_conductor(&fixture);
    let patch = or_panic(
        main.start(fixture.start_params(PASSES, "phases")),
        "patch.start",
    );
    eventually("it finishes", || {
        (main.listed(&patch).status == PatchStatus::Finished).then_some(())
    });
    let same = || {
        Some(WorkflowSource {
            path: "flow.toml".to_string(),
            text: PASSES.to_string(),
        })
    };

    let error = main
        .follow_up(&patch, same(), "")
        .expect_err("past max_phases");

    assert!(error.message.contains("person"), "{error:?}");
    assert_eq!(events_named(&fixture, &patch, "PhaseStarted").len(), 1);
    or_panic(
        person.follow_up(&patch, same(), ""),
        "a person goes past it",
    );
}

#[test]
fn qa_the_main_conductor_closes_a_patch_it_paused_at_its_ask() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    let patch = patch_at_its_ask(&fixture, &mut main, "paused");
    or_panic(main.pause(&patch), "patch.pause");

    let closed = main.close(&patch, Resolution::Done, Cleanup::Keep, false);

    assert!(closed.is_ok(), "{closed:?}");
    by_main_conductor(&fixture, &patch, "PatchClosed");
}

#[test]
fn a_message_to_a_closed_patch_is_refused_as_closed() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = patch_at_its_ask(&fixture, &mut client, "one");
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );
    let id = patch_id(&patch);

    let calls = [
        Method::PatchContinue(pb_proto::PatchContinue {
            patch: id,
            text: "go".to_string(),
        }),
        Method::PatchFollowUp(pb_proto::PatchFollowUp {
            patch: id,
            workflow: None,
            text: "go".to_string(),
        }),
    ];
    for call in calls {
        let error = client.refusal_of(call.clone());

        assert!(error.message.contains("closed"), "{call:?}: {error:?}");
    }
}

#[test]
fn qa_the_main_conductor_closes_a_patch_it_paused_mid_run() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    let patch = or_panic(
        main.start(fixture.start_params(&shell_flow("sleep 60"), "paused")),
        "patch.start",
    );
    eventually("it runs", || {
        (!events_named(&fixture, &patch, "TerminalStarted").is_empty()).then_some(())
    });
    or_panic(main.pause(&patch), "patch.pause");

    let closed = main.close(&patch, Resolution::Done, Cleanup::Keep, false);

    assert!(closed.is_ok(), "{closed:?}");
    by_main_conductor(&fixture, &patch, "PatchClosed");
}

/// A Conductor may interrupt its own session's run, but never answers its
/// asks (D53): the No the interrupt gave is recorded, as Patchbay's.
#[test]
fn a_conductors_interrupt_of_its_own_run_closes_its_permission_ask_by_patchbay() {
    let fixture = Fixture::new();
    let transcript = fixture.root.join("own-run.jsonl");
    or_panic(fs::write(&transcript, ""), "a transcript");
    let mut request = publish_request();
    request["transcript_path"] = serde_json::json!(transcript);
    let asks = fixture.write_hook_lines("permission", &[("permission-request", request)]);
    fixture.conductor(&format!("{asks}\nexec cat > /dev/null"));
    fixture.fake("true");
    fixture.noting_tokens();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = or_panic(client.start(fixture.start_session("work")), "patch.start");
    let ask = client.ask_of(&patch);
    assert_eq!(ask.kind, pb_core::AskKind::Permission);
    let mut conductor = fixture.as_conductor(&patch);

    or_panic(conductor.interrupt(&patch, None), "patch.interrupt");
    let line = serde_json::json!({
        "type": "user",
        "timestamp": jiff::Timestamp::now().to_string(),
        "message": {"role": "user", "content": [
            {"type": "text", "text": "[Request interrupted by user for tool use]"},
        ]},
    });
    or_panic(fs::write(&transcript, format!("{line}\n")), "a transcript");

    eventually("the ask closes", || {
        (!answered_events(&fixture, &patch).is_empty()).then_some(())
    });
    assert_eq!(
        actors(&fixture, &patch, "Answered"),
        [("patchbay".to_string(), "mcp".to_string())]
    );
    let interrupted = events_named(&fixture, &patch, "Interrupted");
    assert_eq!(interrupted.len(), 1, "{interrupted:?}");
    assert_eq!(interrupted[0]["by"]["kind"], "conductor");
    let row = client.listed(&patch);
    assert!(row.stuck.is_none(), "{:?}", row.stuck);
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 0);
}

/// The main Conductor's Close as an answer to `ask`, confirmed.
fn close_answer(ask: AskId, cleanup: Cleanup) -> AskAnswer {
    AskAnswer {
        ask,
        choice: None,
        text: None,
        action: Some(AnswerAction::Close {
            resolution: Resolution::Dropped,
            cleanup,
        }),
        review: None,
        confirm: true,
    }
}

#[test]
fn qa_the_main_conductor_deletes_no_work_of_a_patch_paused_at_its_ask() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    let patch = or_panic(
        main.start(fixture.start_params(&shell_flow("echo hi > dirty.txt"), "dirty")),
        "patch.start",
    );
    let ask = main.ask_of(&patch).id;
    let workdir = workdir_of(&fixture, &patch);
    or_panic(main.pause(&patch), "patch.pause");

    let answer = Method::AskAnswer(close_answer(ask, Cleanup::Delete));
    for method in [delete_anyway(&patch), answer] {
        let error = main.refusal_of(method);
        assert_eq!(error.code, code::UNFINISHED_WORK, "{error:?}");
    }

    assert!(Path::new(&workdir).join("dirty.txt").exists());
    assert_eq!(main.listed(&patch).status, PatchStatus::Paused);
    assert_eq!(main.ask_of(&patch).id, ask);
    assert!(answered_events(&fixture, &patch).is_empty());
}

#[test]
fn qa_the_main_conductors_delete_of_a_clean_patch_paused_at_its_ask_removes_the_workdir() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);

    for through_the_ask in [false, true] {
        let patch = patch_at_its_ask(&fixture, &mut main, "clean");
        let ask = main.ask_of(&patch).id;
        let workdir = workdir_of(&fixture, &patch);
        or_panic(main.pause(&patch), "patch.pause");

        if through_the_ask {
            or_panic(
                main.answer_with(close_answer(ask, Cleanup::Delete)),
                "ask.answer",
            );
        } else {
            or_panic(
                main.close(&patch, Resolution::Dropped, Cleanup::Delete, false),
                "patch.close",
            );
        }

        eventually("the workdir is gone", || {
            (!Path::new(&workdir).exists()).then_some(())
        });
        by_main_conductor(&fixture, &patch, "Answered");
        by_main_conductor(&fixture, &patch, "PatchClosed");
        assert_eq!(events_of(&fixture, &patch, "PatchResumed"), 0);
    }
}

#[test]
fn qa_the_main_conductor_carries_a_paused_patch_on_only_once_it_resumed_it() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    let patch = patch_at_its_ask(&fixture, &mut main, "paused");
    let ask = main.ask_of(&patch).id;
    or_panic(main.pause(&patch), "patch.pause");

    let error = main.answer(ask, continue_on()).expect_err("it is paused");

    assert!(error.message.contains("paused"), "{error:?}");
    assert_eq!(main.listed(&patch).status, PatchStatus::Paused);
    assert_eq!(events_of(&fixture, &patch, "RunSpawned"), 1);
    or_panic(main.resume(&patch), "patch.resume");
    or_panic(main.answer(ask, continue_on()), "ask.answer");
    eventually("it carries on", || {
        (events_of(&fixture, &patch, "RunSpawned") == 2).then_some(())
    });
}

#[test]
fn qa_a_patch_closed_while_paused_reads_back_closed_and_reopens_unpaused() {
    let fixture = Fixture::new();
    noting_the_main_token(&fixture);
    let daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    let patch = patch_at_its_ask(&fixture, &mut main, "paused");
    or_panic(main.pause(&patch), "patch.pause");
    or_panic(
        main.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );
    assert!(
        main.close(&patch, Resolution::Done, Cleanup::Keep, false)
            .is_err(),
        "a second close changes nothing"
    );
    assert_eq!(events_of(&fixture, &patch, "PatchClosed"), 1);
    drop(daemon);
    or_panic(
        fs::remove_file(fixture.root.join("login/main-token")),
        "the old token",
    );

    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    assert_eq!(main.listed(&patch).status, PatchStatus::Closed);
    or_panic(main.reopen(&patch), "patch.reopen");

    let ask = main.ask_of(&patch).id;
    assert_eq!(main.listed(&patch).status, PatchStatus::NeedsYou);
    or_panic(main.answer(ask, continue_on()), "ask.answer");
}

// A patch's Conductor starts new patches (#527, D53).

/// A patch waiting at its ask whose Conductor heard the person since it was
/// woken by a note.
fn asked_by_the_person() -> (Fixture, Daemon, Client, String) {
    let (fixture, daemon, mut client, patch) = woken_at_an_ask("");
    let ask = client.ask_of(&patch).id;
    let mut conductor = fixture.as_conductor(&patch);
    let refused = conductor.refusal_of(rerun(ask));
    assert!(refused.message.contains("note"), "{refused:?}");
    type_into_conductor(&fixture, &mut client, &patch, "start another");
    (fixture, daemon, client, patch)
}

/// What `patch`'s Conductor gets for starting a patch on `brief`, once the
/// daemon has heard the person type.
fn started_by(fixture: &Fixture, patch: &str, brief: &str) -> String {
    let mut conductor = fixture.as_conductor(patch);
    let params = fixture.start_params(&shell_flow("true"), brief);
    eventually("the person's turn may start a patch", || {
        conductor.start(params.clone()).ok()
    })
}

/// `patch`'s `PatchOpened`.
fn opened(fixture: &Fixture, patch: &str) -> Value {
    events_named(fixture, patch, "PatchOpened").remove(0)
}

#[test]
fn a_conductor_starts_a_patch_when_the_person_asked() {
    let (fixture, _daemon, mut client, patch) = asked_by_the_person();

    let child = started_by(&fixture, &patch, "add a flag");

    assert_eq!(opened(&fixture, &child)["by"]["kind"], "conductor");
    client.ask_of(&child);
}

#[test]
fn a_patch_a_conductor_started_records_its_parent() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = patch_at_its_ask(&fixture, &mut client, "one");

    let child = started_by(&fixture, &patch, "two");

    assert_eq!(opened(&fixture, &child)["parent"], patch.as_str());
    assert_eq!(opened(&fixture, &patch)["parent"], Value::Null);
}

#[test]
fn a_conductor_woken_by_a_note_cannot_start_a_patch() {
    let (fixture, _daemon, mut client, patch) = woken_at_an_ask("");
    let mut conductor = fixture.as_conductor(&patch);
    let params = fixture.start_params(&shell_flow("true"), "add a flag");

    let error = conductor.refusal_of(Method::PatchStart(params));

    assert!(error.message.contains("note"), "{error:?}");
    assert_eq!(client.list().len(), 1);
}

#[test]
fn a_patch_with_a_parent_cannot_start_patches() {
    let fixture = waiting_fixture();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = patch_at_its_ask(&fixture, &mut client, "one");
    let child = started_by(&fixture, &patch, "two");
    client.ask_of(&child);
    let params = fixture.start_params(&shell_flow("true"), "three");
    let mut conductor = fixture.as_conductor(&child);

    let error = conductor.refusal_of(Method::PatchStart(params.clone()));

    assert!(error.message.contains("started by"), "{error:?}");
    assert_eq!(client.list().len(), 2);
    drop(daemon);
}

// What #527 leaves open to attack.

/// A fixture serving a patch and the child its Conductor started, both waiting
/// at their asks.
fn parent_and_child(fixture: &Fixture, client: &mut Client) -> (String, String) {
    let parent = patch_at_its_ask(fixture, client, "one");
    let child = started_by(fixture, &parent, "two");
    client.ask_of(&child);
    (parent, child)
}

/// Closes `patch` and waits until its workdir is gone.
fn delete(client: &mut Client, patch: &str) {
    let workdir = PathBuf::from(client.listed(patch).workdir);
    or_panic(
        client.close(patch, Resolution::Done, Cleanup::Delete, true),
        "patch.close",
    );
    eventually("the workdir is gone", || (!workdir.exists()).then_some(()));
}

/// Asserts that `child`'s Conductor, let act by the person, starts nothing.
fn starts_nothing(fixture: &Fixture, client: &mut Client, child: &str) {
    let mut conductor = fixture.as_conductor(child);
    let listed = client.list().len();
    let params = fixture.start_params(&shell_flow("true"), "three");
    let error = conductor.refusal_of(Method::PatchStart(params));
    assert!(error.message.contains("started by"), "{error:?}");
    assert_eq!(client.list().len(), listed);
}

/// One level holds when the parent is read back from the log.
#[test]
fn qa_after_a_restart_a_patch_with_a_parent_still_starts_none() {
    let fixture = Fixture::new();
    fixture.fake_session("ok");
    let script = or_panic(
        fs::read_to_string(fixture.root.join("conductor.sh")),
        "the Conductor's script",
    );
    // By patch, not by launch as `noting_tokens` does: a restart launches both
    // Conductors at once.
    fixture.conductor(&format!(
        "token={calls}/token-$PATCHBAY_CONDUCTOR\n\
         printf '%s' \"$PATCHBAY_TOKEN\" > \"$token.new\"; mv \"$token.new\" \"$token\"\n\
         {script}",
        calls = fixture.root.join("calls").display()
    ));
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let (parent, child) = parent_and_child(&fixture, &mut client);
    drop((client, daemon));
    for patch in [&parent, &child] {
        or_panic(
            fs::remove_file(fixture.root.join("calls").join(format!("token-{patch}"))),
            "forget the token",
        );
    }
    let _daemon = fixture.serve();
    let mut client = fixture.connect();

    // Reopened, both are held until the person types.
    for patch in [&parent, &child] {
        let params = fixture.start_params(&shell_flow("true"), "three");
        let error = fixture
            .as_conductor(patch)
            .refusal_of(Method::PatchStart(params));
        assert!(error.message.contains("restart"), "{error:?}");
        type_into_conductor(&fixture, &mut client, patch, "start another");
    }

    // The parent's goes through, so the hold is not what refuses the child's.
    let again = started_by(&fixture, &parent, "three");
    assert_eq!(opened(&fixture, &again)["parent"], parent.as_str());
    let error = eventually("the child's hold lifted", || {
        let params = fixture.start_params(&shell_flow("true"), "four");
        let error = fixture
            .as_conductor(&child)
            .refusal_of(Method::PatchStart(params));
        (!error.message.contains("restart")).then_some(error)
    });
    assert!(error.message.contains("started by"), "{error:?}");
    assert_eq!(client.list().len(), 3);
}

/// The child keeps its parent when that one is closed and forgotten.
#[test]
fn qa_a_child_outlives_its_parent_and_still_starts_none() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (parent, child) = parent_and_child(&fixture, &mut client);

    delete(&mut client, &parent);
    starts_nothing(&fixture, &mut client, &child);
    eventually("the parent is forgotten", || client.forget(&parent).ok());
    starts_nothing(&fixture, &mut client, &child);

    let ask = client.ask_of(&child).id;
    assert!(matches!(client.call(rerun(ask)), Line::Response(_)));
}

#[test]
fn qa_a_reopened_child_still_starts_none() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (_, child) = parent_and_child(&fixture, &mut client);
    let mut before = fixture.as_conductor(&child);

    or_panic(
        client.close(&child, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );
    or_panic(client.reopen(&child), "patch.reopen");
    client.ask_of(&child);

    let params = fixture.start_params(&shell_flow("true"), "three");
    let error = before.refusal_of(Method::PatchStart(params));
    assert!(error.message.contains("started by"), "{error:?}");
    assert_eq!(client.list().len(), 2);
}

/// The parent is asked of the live list, which a forgotten patch has left.
#[test]
fn qa_a_forgotten_childs_conductor_starts_no_patch() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let (_, child) = parent_and_child(&fixture, &mut client);
    let mut conductor = fixture.as_conductor(&child);
    delete(&mut client, &child);
    eventually("the child is forgotten", || client.forget(&child).ok());

    let params = fixture.start_params(&shell_flow("true"), "three");
    let error = conductor.refusal_of(Method::PatchStart(params));

    assert!(error.message.contains("forgotten"), "{error:?}");
    assert_eq!(client.list().len(), 1);
}

/// Closing ends the Conductor's terminal, so what a leftover connection asks
/// is not the person's.
#[test]
fn a_closed_patchs_conductor_starts_no_patch() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = patch_at_its_ask(&fixture, &mut client, "one");
    let mut conductor = fixture.as_conductor(&patch);
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );

    let params = fixture.start_params(&shell_flow("true"), "two");
    let error = conductor.refusal_of(Method::PatchStart(params));

    assert!(error.message.contains("closed"), "{error:?}");
    assert_eq!(client.list().len(), 1);
}

/// "Start these 3": one brief, sent before any has opened.
#[test]
fn qa_three_starts_at_once_on_one_brief_are_three_children() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let parent = patch_at_its_ask(&fixture, &mut client, "one");
    let conductors: Vec<Client> = (0..3).map(|_| fixture.as_conductor(&parent)).collect();
    let params = fixture.start_params(&shell_flow("true"), "the same");

    let children: Vec<String> = thread::scope(|scope| {
        let starts: Vec<_> = conductors
            .into_iter()
            .map(|mut conductor| {
                let params = params.clone();
                scope.spawn(move || or_panic(conductor.start(params), "patch.start"))
            })
            .collect();
        starts
            .into_iter()
            .map(|start| start.join().expect("a start"))
            .collect()
    });

    for child in &children {
        assert_eq!(opened(&fixture, child)["parent"], parent.as_str());
        client.ask_of(child);
    }
    let mut names: Vec<String> = client.list().into_iter().map(|row| row.name).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 4, "{names:?}");
}

/// A refused start writes nothing, on the parent's log or anywhere.
#[test]
fn qa_a_conductors_bad_start_writes_nothing() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let parent = patch_at_its_ask(&fixture, &mut client, "one");
    let events = fixture.log_types(&parent);
    let mut conductor = fixture.as_conductor(&parent);
    let good = fixture.start_params(&shell_flow("true"), "two");

    let bad = [
        PatchStart {
            repo: ".".to_string(),
            ..good.clone()
        },
        PatchStart {
            repo: "/no/such/repo".to_string(),
            ..good.clone()
        },
        PatchStart {
            name: Some("Not A Name/".to_string()),
            ..good.clone()
        },
        fixture.start_params("start = ", "two"),
    ];
    for params in bad {
        let error = conductor.refusal_of(Method::PatchStart(params.clone()));
        assert_eq!(error.code, code::INVALID_PARAMS, "{params:?}: {error:?}");
    }

    assert_eq!(client.list().len(), 1);
    assert_eq!(fixture.log_types(&parent), events);
}

/// The person's word is good for their turn, not for the next note's.
#[test]
fn qa_the_next_note_holds_a_conductors_start_again() {
    let (fixture, _daemon, mut client, patch) = asked_by_the_person();
    started_by(&fixture, &patch, "add a flag");
    let ask = client.ask_of(&patch).id;
    let told = fixture.notes().len();

    assert!(matches!(client.call(rerun(ask)), Line::Response(_)));
    eventually("another note", || {
        (fixture.notes().len() > told).then_some(())
    });
    settle();

    let params = fixture.start_params(&shell_flow("true"), "another flag");
    let error = fixture
        .as_conductor(&patch)
        .refusal_of(Method::PatchStart(params));
    assert!(error.message.contains("note"), "{error:?}");
    assert_eq!(client.list().len(), 2);
}

/// Only a patch's Conductor is a parent: the person's and the main
/// Conductor's patches have none, so theirs can start patches.
#[test]
fn qa_a_patch_the_main_conductor_started_has_no_parent() {
    let fixture = waiting_fixture();
    noting_the_main_token(&fixture);
    fixture.noting_tokens();
    let _daemon = fixture.serve();
    let mut main = as_main_conductor(&fixture);
    let patch = or_panic(
        main.start(fixture.start_params(&shell_flow("true"), "one")),
        "patch.start",
    );
    main.ask_of(&patch);

    assert_eq!(opened(&fixture, &patch)["parent"], Value::Null);
    let child = started_by(&fixture, &patch, "two");
    assert_eq!(opened(&fixture, &child)["parent"], patch.as_str());
}

/// The commit `dir` is on.
fn head_of(dir: &Path) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--verify", "HEAD"])
        .output();
    let output = or_panic(output, "git did not run");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A Conductor works in its patch's worktree, so that is the path it has at
/// hand. A patch opened on it must outlive the parent's workdir.
#[test]
fn qa_a_patch_started_on_the_parents_worktree_outlives_it() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let parent = patch_at_its_ask(&fixture, &mut client, "one");
    let row = client.listed(&parent);
    let own = ["commit", "-q", "--allow-empty", "-m", "the parent's own"];
    git(Path::new(&row.workdir), &own);
    let child = or_panic(
        fixture.as_conductor(&parent).start(PatchStart {
            repo: row.workdir.clone(),
            ..fixture.start_params(&shell_flow("true"), "two")
        }),
        "patch.start",
    );
    client.ask_of(&child);
    let childs = PathBuf::from(client.listed(&child).workdir);
    assert_eq!(head_of(&childs), head_of(&fixture.repo));

    delete(&mut client, &parent);

    let repo = client.listed(&child).repo;
    let line = client.call(Method::WorkflowList { repo: repo.clone() });
    assert!(matches!(line, Line::Response(_)), "{line:?}");
    assert_eq!(repo, row.repo);
}

/// Only the parent's own repo is meant by one of its worktrees.
#[test]
fn a_conductors_start_on_another_repo_is_of_that_repo() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let parent = patch_at_its_ask(&fixture, &mut client, "one");
    let other = fixture.root.join("other");
    or_panic(fs::create_dir(&other), "another repo");
    git(&other, &["init", "-q", "-b", "main"]);
    git(&other, &["commit", "-q", "--allow-empty", "-m", "first"]);

    let child = or_panic(
        fixture.as_conductor(&parent).start(PatchStart {
            repo: other.display().to_string(),
            ..fixture.start_params(&shell_flow("true"), "two")
        }),
        "patch.start",
    );

    let repo = PathBuf::from(client.listed(&child).repo);
    assert_eq!(repo, or_panic(other.canonicalize(), "its path"));
}

/// Every way to name a checkout of the parent's repo comes to that repo, and a
/// submodule, which has a git dir of its own inside the parent's, does not.
#[test]
fn qa_only_the_parents_own_checkouts_mean_its_repo() {
    let fixture = waiting_fixture();
    let module = fixture.root.join("module");
    or_panic(fs::create_dir(&module), "the module's repo");
    git(&module, &["init", "-q", "-b", "main"]);
    git(&module, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let url = module.display().to_string();
    let add = ["-c", "protocol.file.allow=always", "submodule", "add", "-q"];
    git(&fixture.repo, &[&add[..], &[&url, "sub"]].concat());
    git(&fixture.repo, &["commit", "-q", "-m", "a submodule"]);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let parent = patch_at_its_ask(&fixture, &mut client, "one");
    let row = client.listed(&parent);
    let folder = Path::new(&row.workdir).join("deep/er");
    or_panic(fs::create_dir_all(&folder), "a folder in the worktree");
    let link = fixture.root.join("link");
    or_panic(
        std::os::unix::fs::symlink(&row.workdir, &link),
        "a link to the worktree",
    );
    let sub = fixture.repo.join("sub");
    let subs = or_panic(sub.canonicalize(), "its path")
        .display()
        .to_string();

    for (name, at, expected) in [
        ("folder", &folder, &row.repo),
        ("link", &link, &row.repo),
        ("main", &fixture.repo, &row.repo),
        ("sub", &sub, &subs),
    ] {
        let child = or_panic(
            fixture.as_conductor(&parent).start(PatchStart {
                repo: at.display().to_string(),
                ..fixture.start_params(&shell_flow("true"), name)
            }),
            "patch.start",
        );
        assert_eq!(&client.listed(&child).repo, expected, "{name}");
    }
}

/// The parent's repo can itself be a linked worktree; once that is gone, the
/// main checkout is still a repo to start on.
#[test]
fn qa_a_parent_on_a_linked_worktree_starts_there_and_past_its_removal() {
    let fixture = waiting_fixture();
    let linked = fixture.root.join("linked");
    let at = linked.display().to_string();
    git(&fixture.repo, &["worktree", "add", "-q", "-b", "side", &at]);
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let on = |repo: &Path, name: &str| PatchStart {
        repo: repo.display().to_string(),
        ..fixture.start_params(&shell_flow("true"), name)
    };
    let parent = or_panic(client.start(on(&linked, "one")), "patch.start");
    client.ask_of(&parent);
    let row = client.listed(&parent);

    let from_workdir = or_panic(
        fixture
            .as_conductor(&parent)
            .start(on(Path::new(&row.workdir), "two")),
        "patch.start",
    );
    assert_eq!(client.listed(&from_workdir).repo, row.repo);

    git(&fixture.repo, &["worktree", "remove", "--force", &at]);
    let after = or_panic(
        fixture
            .as_conductor(&parent)
            .start(on(&fixture.repo, "three")),
        "patch.start",
    );
    let main = or_panic(fixture.repo.canonicalize(), "its path");
    assert_eq!(PathBuf::from(client.listed(&after).repo), main);
}

/// Closed is refused only while closed.
#[test]
fn qa_a_reopened_patchs_conductor_starts_patches_again() {
    let fixture = waiting_fixture();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let patch = patch_at_its_ask(&fixture, &mut client, "one");
    let mut before = fixture.as_conductor(&patch);
    or_panic(
        client.close(&patch, Resolution::Done, Cleanup::Keep, false),
        "patch.close",
    );
    let params = fixture.start_params(&shell_flow("true"), "two");
    let error = before.refusal_of(Method::PatchStart(params.clone()));
    assert!(error.message.contains("closed"), "{error:?}");

    or_panic(client.reopen(&patch), "patch.reopen");
    client.ask_of(&patch);

    let child = or_panic(before.start(params), "patch.start");
    assert_eq!(opened(&fixture, &child)["parent"], patch.as_str());
}

// The Mac doesn't idle-sleep while a run is working (#540).

/// A stand-in `caffeinate`: it notes its pid and arguments, then stays, as
/// the real one does, until the process `-w` names is gone.
struct Caffeinate {
    program: PathBuf,
    calls: PathBuf,
}

impl Caffeinate {
    fn in_(fixture: &Fixture) -> Self {
        let program = fixture.root.join("caffeinate");
        let calls = fixture.root.join("caffeinated");
        or_panic(
            program::write(
                &program,
                format!(
                    "#!/bin/sh\necho \"$$ $*\" >> {}\nwhile kill -0 \"$3\" 2>/dev/null; do sleep 0.05; done\n",
                    calls.display()
                ),
            ),
            "stand-in caffeinate",
        );
        Self { program, calls }
    }

    fn serve(&self, fixture: &Fixture) -> Daemon {
        fixture.serve_with(&[("PATCHBAY_CAFFEINATE", &self.program)])
    }

    /// Each call's pid and arguments, oldest first.
    fn calls(&self) -> Vec<(i32, String)> {
        fs::read_to_string(&self.calls)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(pid, args)| (or_panic(pid.parse(), "a pid"), args.to_string()))
            .collect()
    }

    /// Whether one of the calls still runs, holding the Mac awake.
    fn awake(&self) -> bool {
        self.calls()
            .iter()
            .any(|(pid, _)| nix::sys::signal::kill(nix::unistd::Pid::from_raw(*pid), None).is_ok())
    }

    fn wait_until_awake(&self) {
        eventually("the Mac is kept awake", || self.awake().then_some(()));
    }

    fn wait_until_it_may_sleep(&self) {
        eventually("the Mac may sleep", || (!self.awake()).then_some(()));
    }
}

#[test]
fn a_working_run_keeps_the_mac_awake() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let caffeinate = Caffeinate::in_(&fixture);
    let daemon = caffeinate.serve(&fixture);
    fake_gated(&fixture, &release);

    or_panic(
        fixture.connect().start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    caffeinate.wait_until_awake();

    let args: Vec<String> = caffeinate.calls().into_iter().map(|call| call.1).collect();
    assert_eq!(args, [format!("-i -w {}", daemon.child.id())]);
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_working_shell_step_keeps_the_mac_awake() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let caffeinate = Caffeinate::in_(&fixture);
    let _daemon = caffeinate.serve(&fixture);
    let mut client = fixture.connect();

    client.start_shell(&fixture, &until_exists(&release), "waits");

    caffeinate.wait_until_awake();
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn the_mac_may_sleep_once_no_run_is_working() {
    let fixture = Fixture::new();
    let (first, second) = (fixture.root.join("first"), fixture.root.join("second"));
    let caffeinate = Caffeinate::in_(&fixture);
    let _daemon = caffeinate.serve(&fixture);
    let mut client = fixture.connect();
    let one = client.start_shell(&fixture, &until_exists(&first), "one");
    let two = client.start_shell(&fixture, &until_exists(&second), "two");
    caffeinate.wait_until_awake();

    or_panic(fs::write(&first, ""), "release the first");
    client.summary_where(&one, "the first is done", |s| {
        s.status != PatchStatus::Running
    });
    let while_one_works = caffeinate.awake();
    or_panic(fs::write(&second, ""), "release the second");
    client.summary_where(&two, "the second is done", |s| {
        s.status != PatchStatus::Running
    });

    assert!(while_one_works, "the second run was still working");
    caffeinate.wait_until_it_may_sleep();
    assert_eq!(caffeinate.calls().len(), 1, "held once, for both runs");
}

#[test]
fn a_run_waiting_for_an_answer_lets_the_mac_sleep() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let caffeinate = Caffeinate::in_(&fixture);
    let _daemon = caffeinate.serve(&fixture);

    fake_gated(&fixture, &release);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    caffeinate.wait_until_awake();

    let hook = request_permission(worker(&fixture, 1));
    let ask = client.ask_of(&patch);
    caffeinate.wait_until_it_may_sleep();
    or_panic(
        answer_permission(&mut client, ask.id, "allow", None),
        "ask.answer",
    );

    caffeinate.wait_until_awake();
    hook_reply(hook);
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_paused_patch_lets_the_mac_sleep() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let caffeinate = Caffeinate::in_(&fixture);
    let _daemon = caffeinate.serve(&fixture);
    fake_gated(&fixture, &release);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    caffeinate.wait_until_awake();

    or_panic(client.pause(&patch), "patch.pause");

    caffeinate.wait_until_it_may_sleep();
}

#[test]
fn a_shell_tab_of_a_paused_patch_lets_the_mac_sleep() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let caffeinate = Caffeinate::in_(&fixture);
    let _daemon = caffeinate.serve(&fixture);
    fake_gated(&fixture, &release);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "gate")),
        "patch.start",
    );
    caffeinate.wait_until_awake();
    or_panic(client.pause(&patch), "patch.pause");
    caffeinate.wait_until_it_may_sleep();

    // The tab brings the patch's actor back, with its run still unfinished.
    let terminal = client.shell_tab(&patch);
    or_panic(client.input(terminal, "echo mar''ker\n"), "terminal.input");
    screen_with(&fixture, terminal, "marker");

    assert_eq!(client.listed(&patch).status, PatchStatus::Paused);
    assert_eq!(caffeinate.calls().len(), 1, "held only before the pause");
}

#[test]
fn a_hold_ended_from_outside_is_replaced_while_a_run_works() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let caffeinate = Caffeinate::in_(&fixture);
    let _daemon = caffeinate.serve(&fixture);
    let mut client = fixture.connect();
    client.start_shell(&fixture, &until_exists(&release), "one");
    caffeinate.wait_until_awake();
    let first = nix::unistd::Pid::from_raw(caffeinate.calls()[0].0);

    or_panic(
        nix::sys::signal::kill(first, nix::sys::signal::Signal::SIGKILL),
        "SIGKILL",
    );
    // Work never stops; the registry only hears of more of it.
    client.start_shell(&fixture, &until_exists(&release), "two");

    eventually("another hold starts", || {
        (caffeinate.calls().len() == 2).then_some(())
    });
    assert!(
        nix::sys::signal::kill(first, None).is_err(),
        "the ended one is reaped"
    );
    or_panic(fs::write(&release, ""), "release");
}

#[test]
fn a_daemon_that_stops_leaves_nothing_keeping_the_mac_awake() {
    let fixture = Fixture::new();
    let release = fixture.root.join("release");
    let caffeinate = Caffeinate::in_(&fixture);
    let mut daemon = caffeinate.serve(&fixture);
    let mut client = fixture.connect();
    client.start_shell(&fixture, &until_exists(&release), "waits");
    caffeinate.wait_until_awake();

    let pid = or_panic(i32::try_from(daemon.child.id()), "the daemon's pid");
    or_panic(
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGTERM,
        ),
        "SIGTERM",
    );
    eventually("the daemon stops", || {
        or_panic(daemon.child.try_wait(), "serve's status")
    });

    // The daemon ends its own, rather than leaving it to notice.
    assert!(!caffeinate.awake());
}

// ── A run in a terminal cut off by an API error (#423) ───────────────────

/// A `StopFailure` payload's `error` and `last_assistant_message`, as Claude
/// Code sends them. None of them carries a reset time.
const DROPPED: (&str, &str) = ("unknown", "API Error: Connection closed mid-response");
const OVERLOADED: (&str, &str) = ("server_error", "API Error: 529 overloaded_error");

/// A fake `claude` for a run in a terminal: its first turn begins and `body`
/// goes on. `fails` ends a turn with `error`, as Claude Code does: the
/// transcript's line, then `StopFailure` and no `Stop`.
fn run_cut_off(fixture: &Fixture, (error, message): (&str, &str), body: &str) {
    let hook = fixture.write_hook_lines(
        "api-error",
        &[(
            "stop-failure",
            serde_json::json!({
                "hook_event_name": "StopFailure",
                "error": error,
                "last_assistant_message": message,
                "transcript_path": fixture.transcript(),
            }),
        )],
    );
    fixture.fake(&format!(
        "sid=; prev=\n\
         for a in \"$@\"; do [ \"$prev\" = --session-id ] && sid=$a; prev=$a; done\n\
         fails() {{ writes '\"type\":\"assistant\",\"isApiErrorMessage\":true,\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"{message}\"}}]}}'; {hook}; }}\n\
         stty raw -echo\nsubmits work\n{body}\nexec cat > /dev/null"
    ));
}

/// A patch of one agent step in a terminal, on a daemon that waits `waits`
/// (milliseconds, in order) before each time it sends `continue`.
fn patch_in_a_terminal(fixture: &Fixture, waits: &str) -> (Daemon, Client, String) {
    let daemon = fixture.serve_with(&[("PATCHBAY_RETRY_WAITS_MS", Path::new(waits))]);
    let mut client = fixture.connect();
    let flow = AGENT.replace("headless", "interactive");
    let patch = or_panic(
        client.start(fixture.start_params(&flow, "work")),
        "patch.start",
    );
    (daemon, client, patch)
}

/// A shell line that notes the time in `calls/<name>`, one line each.
fn notes_the_time(fixture: &Fixture, name: &str) -> String {
    format!(
        "perl -MTime::HiRes=time -e 'printf \"%.3f\\n\", time' >> {}",
        fixture.root.join("calls").join(name).display()
    )
}

fn noted_times(fixture: &Fixture, name: &str) -> Vec<f64> {
    fs::read_to_string(fixture.root.join("calls").join(name))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.parse().ok())
        .collect()
}

#[test]
fn a_rate_limit_stop_failure_opens_a_limit_ask() {
    let fixture = Fixture::new();
    // Whatever is typed into the session from now on is noted.
    run_cut_off(
        &fixture,
        ("rate_limit", "API Error: Rate limit reached"),
        &format!("fails\n{}", takes_a_paste(&fixture)),
    );
    let (_daemon, mut client, patch) = patch_in_a_terminal(&fixture, "50,50,50");

    client.ask_of(&patch);

    assert_eq!(fixture.ask_kinds(&patch), ["limit"]);
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 1);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(pasted(&fixture), Vec::<String>::new(), "no retry");
}

#[test]
fn a_run_cut_off_by_an_api_error_continues_by_itself() {
    let fixture = Fixture::new();
    let succeed = WRITE_HANDOFF.replace("\"fail\"", "\"success\"");
    run_cut_off(
        &fixture,
        DROPPED,
        &format!(
            "fails\n{}\nsubmits \"$took\"\n{succeed}\nstops Done.",
            takes_a_paste(&fixture)
        ),
    );
    let (_daemon, mut client, patch) = patch_in_a_terminal(&fixture, "100,100,100");

    wait_for_runs_done(&fixture, &mut client, &patch, 1);

    assert_eq!(pasted(&fixture), ["continue"]);
    assert_eq!(fixture.ask_kinds(&patch), Vec::<String>::new());
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 0);
    assert_eq!(events_of(&fixture, &patch, "TerminalStarted"), 1);
}

#[test]
fn a_run_that_keeps_failing_opens_an_ask() {
    let fixture = Fixture::new();
    let (failed, sent) = (
        notes_the_time(&fixture, "failed"),
        notes_the_time(&fixture, "sent"),
    );
    // Every turn fails. A fourth `continue` would be noted too.
    run_cut_off(
        &fixture,
        OVERLOADED,
        &format!(
            "for i in 1 2 3 4; do\nstty raw -echo\n{failed}\nfails\n{}\n{sent}\nsubmits \"$took\"\ndone",
            takes_a_paste(&fixture)
        ),
    );
    let waits = [300, 900, 2000];
    let (_daemon, mut client, patch) = patch_in_a_terminal(&fixture, "300,900,2000");

    let ask = client.ask_of(&patch);

    let told = format!("{:?} {:?}", ask.why, ask.text);
    assert!(
        told.contains(OVERLOADED.1) || told.contains(OVERLOADED.0),
        "{told}"
    );
    thread::sleep(Duration::from_millis(2500));
    assert_eq!(pasted(&fixture), ["continue", "continue", "continue"]);
    let (failed, sent) = (
        noted_times(&fixture, "failed"),
        noted_times(&fixture, "sent"),
    );
    for ((failed, sent), wait) in failed.iter().zip(&sent).zip(waits) {
        let waited = (sent - failed) * 1000.0;
        // A millisecond of rounding in the noted times.
        assert!(waited >= f64::from(wait) - 2.0, "{waited} of {wait}");
    }
    assert_eq!(fixture.ask_kinds(&patch).len(), 1);
}

#[test]
fn a_finished_turn_resets_the_count_of_api_errors() {
    let fixture = Fixture::new();
    let succeed = WRITE_HANDOFF.replace("\"fail\"", "\"success\"");
    let paste = takes_a_paste(&fixture);
    let twice =
        format!("for i in 1 2; do\nstty raw -echo\nfails\n{paste}\nsubmits \"$took\"\ndone");
    // Two errors, a turn that finishes for review, the review's changes, and
    // two more errors: four in all, never three in a row.
    run_cut_off(
        &fixture,
        OVERLOADED,
        &format!(
            "{twice}\n{succeed}\nstty raw -echo\nstops one\n{paste}\nsubmits changes\n\
             {twice}\nstops two"
        ),
    );
    let _daemon = fixture.serve_with(&[("PATCHBAY_RETRY_WAITS_MS", Path::new("50,50,50"))]);
    let mut client = fixture.connect();
    let flow = AGENT.replace("headless", "interactive") + "review = { by = \"human\" }\n";
    let patch = or_panic(
        client.start(fixture.start_params(&flow, "work")),
        "patch.start",
    );
    let ask = client.ask_of(&patch);
    assert_eq!(ask.kind, pb_core::AskKind::Review, "{ask:?}");

    let changes = pb_proto::ReviewAnswer::Changes { fresh: false };
    or_panic(
        client.answer_with(qa_review(ask.id, changes, Some("rename X"))),
        "changes",
    );

    eventually("both errors after the review are continued", || {
        let continued = pasted(&fixture)
            .iter()
            .filter(|message| *message == "continue")
            .count();
        (continued == 4).then_some(())
    });
    eventually("the run stops for review again", || {
        client
            .asks()
            .into_iter()
            .find(|ask| ask.patch.to_string() == patch && ask.revision > 0)
    });
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 0);
}

#[test]
fn an_error_a_retry_cannot_fix_opens_an_ask_at_once() {
    for cannot in [
        ("authentication_failed", "API Error: 401 Please run /login"),
        ("billing_error", "API Error: Credit balance is too low"),
        ("invalid_request", "API Error: 400 prompt is too long"),
    ] {
        let fixture = Fixture::new();
        run_cut_off(
            &fixture,
            cannot,
            &format!("fails\n{}", takes_a_paste(&fixture)),
        );
        // A wait far past the test's own limit: the ask can't have waited.
        let (_daemon, mut client, patch) = patch_in_a_terminal(&fixture, "600000,600000,600000");

        let ask = client.ask_of(&patch);

        let told = format!("{:?} {:?}", ask.why, ask.text);
        assert!(told.contains(cannot.1) || told.contains(cannot.0), "{told}");
        assert_eq!(pasted(&fixture), Vec::<String>::new(), "{cannot:?}");
    }
}

#[test]
fn nothing_is_typed_where_a_person_typed_after_the_error() {
    let fixture = Fixture::new();
    run_cut_off(
        &fixture,
        OVERLOADED,
        &format!(
            "fails\n{}\n{}",
            notes_the_time(&fixture, "failed"),
            takes_a_paste(&fixture)
        ),
    );
    let (_daemon, mut client, patch) = patch_in_a_terminal(&fixture, "1500,1500,1500");
    // Noted once the hook was answered: the daemon has heard of the failure.
    eventually("the turn fails", || {
        (!noted_times(&fixture, "failed").is_empty()).then_some(())
    });
    let run = terminal_of(&mut client, &patch);

    or_panic(client.input(run, "x"), "terminal.input");

    thread::sleep(Duration::from_millis(2500));
    assert_eq!(pasted(&fixture), Vec::<String>::new());
    assert_eq!(fixture.ask_kinds(&patch), Vec::<String>::new());
}

#[test]
fn nothing_is_typed_into_a_run_that_was_interrupted() {
    let fixture = Fixture::new();
    run_cut_off(
        &fixture,
        OVERLOADED,
        &format!(
            "fails\n{}\n{}",
            notes_the_time(&fixture, "failed"),
            takes_a_paste(&fixture)
        ),
    );
    let (_daemon, mut client, patch) = patch_in_a_terminal(&fixture, "1500,1500,1500");
    // Noted once the hook was answered: the daemon has heard of the failure.
    eventually("the turn fails", || {
        (!noted_times(&fixture, "failed").is_empty()).then_some(())
    });

    or_panic(client.interrupt(&patch, None), "patch.interrupt");

    thread::sleep(Duration::from_millis(2500));
    assert_eq!(pasted(&fixture), Vec::<String>::new());
}

/// A permission's hook, sent in the background as a subagent's is: it waits
/// for its answer while the session's own turn is over.
fn asks_permission_in_the_background(fixture: &Fixture) -> String {
    let asks = fixture.write_hook_lines("permission", &[("permission-request", publish_request())]);
    format!("({asks}) > /dev/null 2>&1 &")
}

#[test]
fn qa_continue_is_not_typed_into_a_permission_asked_after_the_error() {
    let fixture = Fixture::new();
    let asks = asks_permission_in_the_background(&fixture);
    run_cut_off(
        &fixture,
        DROPPED,
        &format!("fails\n{asks}\n{}", takes_a_paste(&fixture)),
    );
    let (_daemon, mut client, patch) = patch_in_a_terminal(&fixture, "1500,1500,1500");
    let ask = client.ask_of(&patch);
    assert_eq!(ask.kind, pb_core::AskKind::Permission, "{ask:?}");

    thread::sleep(Duration::from_millis(3000));

    // An Enter grants a permission dialog.
    assert_eq!(pasted(&fixture), Vec::<String>::new());
}

#[test]
fn qa_continue_is_not_typed_into_a_permission_asked_before_the_error() {
    let fixture = Fixture::new();
    let asks = asks_permission_in_the_background(&fixture);
    run_cut_off(
        &fixture,
        DROPPED,
        &format!("{asks}\nsleep 1\nfails\n{}", takes_a_paste(&fixture)),
    );
    let (_daemon, mut client, patch) = patch_in_a_terminal(&fixture, "1500,1500,1500");
    let ask = client.ask_of(&patch);
    assert_eq!(ask.kind, pb_core::AskKind::Permission, "{ask:?}");

    thread::sleep(Duration::from_millis(4000));

    assert_eq!(pasted(&fixture), Vec::<String>::new());
}

#[test]
fn qa_an_ask_after_errors_a_person_took_over_claims_no_tries() {
    let fixture = Fixture::new();
    // Each error is followed by a message of the person's own, so the daemon
    // never sends one.
    run_cut_off(
        &fixture,
        OVERLOADED,
        "for i in 1 2 3 4; do\nfails\nsubmits again\ndone",
    );
    let (_daemon, mut client, patch) = patch_in_a_terminal(&fixture, "600000,600000,600000");

    let ask = client.ask_of(&patch);

    let told = format!("{:?} {:?}", ask.why, ask.text);
    assert!(!told.contains("3 tries"), "no `continue` was sent: {told}");
}

#[test]
fn qa_nothing_is_typed_into_a_run_that_was_paused() {
    let fixture = Fixture::new();
    run_cut_off(
        &fixture,
        OVERLOADED,
        &format!(
            "fails\n{}\n{}",
            notes_the_time(&fixture, "failed"),
            takes_a_paste(&fixture)
        ),
    );
    let (_daemon, mut client, patch) = patch_in_a_terminal(&fixture, "1500,1500,1500");
    eventually("the turn fails", || {
        (!noted_times(&fixture, "failed").is_empty()).then_some(())
    });

    or_panic(client.pause(&patch), "patch.pause");

    thread::sleep(Duration::from_millis(2500));
    assert_eq!(pasted(&fixture), Vec::<String>::new());
}

#[test]
fn qa_an_error_under_review_leaves_only_the_review_open() {
    for error in [
        ("rate_limit", "API Error: Rate limit reached"),
        ("billing_error", "API Error: Credit balance is too low"),
    ] {
        let fixture = Fixture::new();
        let succeed = WRITE_HANDOFF.replace("\"fail\"", "\"success\"");
        // The person writes to the run while its review is open.
        run_cut_off(
            &fixture,
            error,
            &format!("{succeed}\nstops one\nsubmits more\nfails"),
        );
        let _daemon = fixture.serve_with(&[("PATCHBAY_RETRY_WAITS_MS", Path::new("50,50,50"))]);
        let mut client = fixture.connect();
        let flow = AGENT.replace("headless", "interactive") + "review = { by = \"human\" }\n";
        let patch = or_panic(
            client.start(fixture.start_params(&flow, "work")),
            "patch.start",
        );

        eventually("the run exits", || {
            (events_of(&fixture, &patch, "RunExited") == 1).then_some(())
        });

        assert_eq!(events_of(&fixture, &patch, "AskOpened"), 1, "{error:?}");
        assert_eq!(client.ask_of(&patch).kind, pb_core::AskKind::Review);
    }
}

#[test]
fn qa_a_headless_run_that_hears_a_stop_failure_exits_with_one_ask() {
    let fixture = Fixture::new();
    run_cut_off(&fixture, OVERLOADED, "fails\nexit 1");
    let _daemon = fixture.serve_with(&[("PATCHBAY_RETRY_WAITS_MS", Path::new("50,50,50"))]);
    let mut client = fixture.connect();
    let patch = or_panic(
        client.start(fixture.start_params(AGENT, "work")),
        "patch.start",
    );

    client.ask_of(&patch);

    thread::sleep(Duration::from_millis(500));
    assert_eq!(fixture.ask_kinds(&patch).len(), 1);
    assert_eq!(events_of(&fixture, &patch, "RunExited"), 1);
}

#[test]
fn qa_no_enter_is_repeated_into_a_second_permission_with_no_ask() {
    let fixture = Fixture::new();
    let asks = asks_permission_in_the_background(&fixture);
    let mut request = publish_request();
    request["tool_input"]["command"] = "git push --force".into();
    let second = fixture.write_hook_lines("second", &[("permission-request", request)]);
    let entered = fixture.root.join("calls").join("entered");
    // Two background subagents ask; the second's hook gets no decision, so its
    // dialog waits in the terminal. The Enter behind `continue` is lost.
    run_cut_off(
        &fixture,
        DROPPED,
        &format!(
            "{asks}\nsleep 0.5\n{second} > /dev/null\nfails\n{}\n{}\nstty raw -echo\n\
             perl -e 'sysread(STDIN, $c, 1); print $c' > {}",
            notes_the_time(&fixture, "failed"),
            takes_a_paste(&fixture),
            entered.display()
        ),
    );
    let (_daemon, mut client, patch) = patch_in_a_terminal(&fixture, "500,500,500");
    let ask = client.ask_of(&patch);
    eventually("the second has asked and the turn has failed", || {
        (!noted_times(&fixture, "failed").is_empty()).then_some(())
    });
    or_panic(
        answer_permission(&mut client, ask.id, "deny", None),
        "ask.answer",
    );

    thread::sleep(Duration::from_millis(5000));

    assert_eq!(pasted(&fixture), ["continue"]);
    // An Enter alone grants the dialog; a pasted `continue` goes to the prompt.
    assert_eq!(fs::read_to_string(&entered).unwrap_or_default(), "");
}

// A parent patch's Conductor hears of its children (#528, D53).

/// A parent with `table` as its `[conductor]` lines, its one step done, and the
/// child its Conductor started, whose shell step runs `child`. Neither gets
/// notes of its own.
fn parent_of(table: &str, child: &str) -> (Fixture, Daemon, Client, String, String) {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    let table = format!("milestones = []\n{table}");
    let parent = or_panic(
        client.start(fixture.start_params(&conducted(&table, "true"), "plan it")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &parent, 1);
    let mut conductor = fixture.as_conductor(&parent);
    let params = fixture.start_params(&conducted("milestones = []\n", child), "one part");
    let child = or_panic(conductor.start(params), "the child");
    (fixture, daemon, client, parent, child)
}

/// The start of every note about `child`.
fn about(child: &str) -> String {
    format!("[patchbay] patch {child}")
}

#[test]
fn a_parents_conductor_is_told_when_a_child_opens_an_ask() {
    let (fixture, _daemon, mut client, _parent, child) = parent_of("", "exit 1");

    let notes = fixture.notes_with("ask opened");

    let ask = client.ask_of(&child).text.unwrap_or_default();
    let said = notes
        .lines()
        .find(|line| line.contains("ask opened"))
        .unwrap_or_default();
    assert!(said.starts_with(&about(&child)), "{said}");
    assert!(said.contains("ended(fail)"), "{said}");
    assert!(
        said.contains(ask.lines().next().unwrap_or_default()),
        "{said}"
    );
}

#[test]
fn a_parents_conductor_is_told_when_a_child_finishes() {
    let (fixture, _daemon, _client, _parent, child) = parent_of("", "echo marker-$((40+2))");

    let notes = fixture.notes_with("marker-42");

    assert!(notes.contains(&about(&child)), "{notes}");
    assert_eq!(notes.matches(" finished").count(), 1, "{notes}");
}

/// Also one whose workflow's `[conductor]` prompt leaves it unheld by its own
/// milestones: acting on a child's note takes the person.
#[test]
fn a_childs_note_holds_the_parents_conductor() {
    for table in ["", "prompt = \"closely\"\n"] {
        let (fixture, _daemon, mut client, parent, child) = parent_of(table, "true");
        fixture.notes_with(&about(&child));
        let mut conductor = fixture.as_conductor(&parent);
        let params = fixture.start_params(&shell_flow("true"), "another");

        let error = conductor.refusal_of(Method::PatchStart(params));

        assert!(error.message.contains("note"), "{table:?} {error:?}");
        type_into_conductor(&fixture, &mut client, &parent, "go on");
        started_by(&fixture, &parent, "another");
    }
}

#[test]
fn a_childs_note_waits_for_a_conductor_to_take_it() {
    let release = tempfile::tempdir().expect("a folder");
    let release = release.path().join("release");
    let (fixture, _daemon, mut client, parent, child) = parent_of("", &until(&release));
    or_panic(client.pause(&parent), "patch.pause");
    or_panic(fs::write(&release, ""), "release");
    wait_for_runs_done(&fixture, &mut client, &child, 1);
    settle();
    assert!(fixture.notes().is_empty(), "{:?}", fixture.notes());

    or_panic(client.resume(&parent), "patch.resume");

    fixture.notes_with(&about(&child));
}

#[test]
fn a_closed_parent_gets_no_child_notes() {
    let release = tempfile::tempdir().expect("a folder");
    let release = release.path().join("release");
    let (fixture, _daemon, mut client, parent, child) = parent_of("", &until(&release));
    or_panic(
        client.close(&parent, Resolution::Done, Cleanup::Keep, true),
        "patch.close",
    );
    or_panic(fs::write(&release, ""), "release");
    wait_for_runs_done(&fixture, &mut client, &child, 1);
    settle();

    or_panic(client.reopen(&parent), "patch.reopen");

    eventually("the Conductor is open again", || {
        (fixture.conductor_launches() == 3).then_some(())
    });
    settle();
    settle();
    assert!(fixture.notes().is_empty(), "{:?}", fixture.notes());
}

/// The planning patch is a session, whose Conductor drops its own notes.
#[test]
fn a_session_parents_conductor_is_told_of_its_child() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let parent = or_panic(
        client.start(fixture.start_session("plan it")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &parent, 1);
    let mut conductor = fixture.as_conductor(&parent);
    let params = fixture.start_params(&conducted("milestones = []\n", "true"), "one part");

    let child = or_panic(conductor.start(params), "the child");

    fixture.notes_with(&about(&child));
}

/// How often the Conductor was told `child` finished.
fn told_finished(fixture: &Fixture, child: &str) -> usize {
    let notes = fixture.notes().join("\n");
    notes
        .lines()
        .filter(|line| line.starts_with(&about(child)) && line.ends_with(" finished"))
        .count()
}

/// The refusal that says a note holds `conductor`, if one does. Refused in any
/// case, as no run is live.
fn held_from_interrupting(conductor: &mut Client, patch: &str) -> bool {
    let interrupt = Method::PatchInterrupt(PatchInterrupt::new(patch_id(patch), None));
    let refused = conductor.refusal_of(interrupt);
    refused.message.contains("milestone note")
}

/// The person types just as a child's note is handed over, so its turn comes
/// after theirs: as `a_notes_turn_that_comes_after_the_persons_cannot_act`, on
/// a Conductor whose workflow gave it a prompt.
#[test]
fn qa_a_childs_note_whose_turn_comes_after_the_persons_holds_a_prompted_conductor() {
    for table in ["", "prompt = \"closely\"\n"] {
        let release = tempfile::tempdir().expect("a folder");
        let release = release.path().join("release");
        let (fixture, _daemon, mut client, parent, child) = parent_of(table, &until(&release));
        fixture.flag("mute", true);
        or_panic(fs::write(&release, ""), "release");
        let note = fixture.notes_with(&about(&child));
        let mut conductor = fixture.as_conductor(&parent);
        assert!(held_from_interrupting(&mut conductor, &parent), "{table:?}");

        type_into_conductor(&fixture, &mut client, &parent, "what is next?");
        eventually("the person's turn lifts the hold", || {
            (!held_from_interrupting(&mut conductor, &parent)).then_some(())
        });
        settle();
        let first = note.lines().next().unwrap_or_default();
        tells(
            &mut conductor,
            "user-prompt-submit",
            serde_json::json!({"prompt": format!("<task-notification> {first}")}),
        );

        assert!(
            held_from_interrupting(&mut conductor, &parent),
            "{table:?}: the child's note began this turn, not the person"
        );
    }
}

/// The hold lasts until the person types: reopening the Conductor is not that.
#[test]
fn qa_a_childs_note_still_holds_a_prompted_conductor_that_was_reopened() {
    for table in ["", "prompt = \"closely\"\n"] {
        let (fixture, _daemon, mut client, parent, child) = parent_of(table, "true");
        fixture.notes_with(&about(&child));
        settle();
        assert!(held_from_interrupting(
            &mut fixture.as_conductor(&parent),
            &parent
        ));
        let token = fixture.root.join("calls").join(format!("token-{parent}"));
        or_panic(client.pause(&parent), "patch.pause");
        or_panic(fs::remove_file(token), "forget the token");

        or_panic(client.resume(&parent), "patch.resume");

        let mut conductor = fixture.as_conductor(&parent);
        assert!(
            held_from_interrupting(&mut conductor, &parent),
            "{table:?}: nobody typed since the child's note"
        );
    }
}

/// A session phase's runs are the person's messages: the turn a child's note
/// wakes is none of them, and a message sent during it waits for its own turn.
#[test]
fn qa_a_childs_notes_turn_is_no_run_of_a_session_parent() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let parent = or_panic(
        client.start(fixture.start_session("plan it")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &parent, 1);
    let mut conductor = fixture.as_conductor(&parent);
    fixture.flag("hold-woken", true);
    let params = fixture.start_params(&conducted("milestones = []\n", "true"), "one part");
    let child = or_panic(conductor.start(params), "the child");
    fixture.notes_with(&about(&child));
    settle();
    assert_eq!(runs_done(&fixture, &parent), 1);
    assert_eq!(client.listed(&parent).status, PatchStatus::Finished);

    or_panic(client.follow_up(&parent, None, "now the docs"), "follow_up");
    settle();
    assert_eq!(runs_done(&fixture, &parent), 1, "its turn hasn't begun");
    fixture.flag("hold-woken", false);

    wait_for_runs_done(&fixture, &mut client, &parent, 2);
    settle();
    assert_eq!(runs_done(&fixture, &parent), 2);
    assert_eq!(told_finished(&fixture, &child), 1);
}

#[test]
fn qa_a_live_step_of_the_parent_doesnt_delay_a_childs_note() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let long = conducted("milestones = []\n", &until(&release));
    let parent = or_panic(
        client.start(fixture.start_params(&long, "plan it")),
        "patch.start",
    );
    let mut conductor = fixture.as_conductor(&parent);
    let params = fixture.start_params(&conducted("milestones = []\n", "exit 1"), "one part");
    let child = or_panic(conductor.start(params), "the child");

    let notes = fixture.notes_with("ask opened");

    assert!(notes.starts_with(&about(&child)), "{notes}");
    assert_eq!(runs_done(&fixture, &parent), 0, "the step is still live");
    or_panic(fs::write(&release, ""), "release");
}

/// A note no Conductor took outlives the daemon, and one that was taken is not
/// made again as the logs are replayed.
#[test]
fn qa_a_childs_note_kept_over_a_restart_is_told_once() {
    let release = tempfile::tempdir().expect("a folder");
    let release = release.path().join("release");
    let (fixture, daemon, mut client, parent, child) = parent_of("", &until(&release));
    or_panic(client.pause(&parent), "patch.pause");
    or_panic(fs::write(&release, ""), "release");
    wait_for_runs_done(&fixture, &mut client, &child, 1);
    settle();
    drop(client);
    drop(daemon);
    let daemon = fixture.serve();
    let mut client = fixture.connect();
    settle();
    assert_eq!(told_finished(&fixture, &child), 0);

    or_panic(client.resume(&parent), "patch.resume");
    fixture.notes_with(&about(&child));
    settle();
    drop(client);
    drop(daemon);
    let _daemon = fixture.serve();
    settle();
    settle();
    settle();

    assert_eq!(told_finished(&fixture, &child), 1);
}

/// Children that finish together, each told of, once; what the person does to
/// a finished one is no news.
#[test]
fn qa_each_of_several_children_is_told_of_once() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    let release = fixture.root.join("release");
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let workflow = conducted("milestones = []\n", "true");
    let parent = or_panic(
        client.start(fixture.start_params(&workflow, "plan it")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &parent, 1);
    let mut conductor = fixture.as_conductor(&parent);
    let gated = conducted("milestones = []\n", &until(&release));
    let children: Vec<String> = (0..4)
        .map(|n| {
            let params = fixture.start_params(&gated, &format!("part {n}"));
            or_panic(conductor.start(params), "a child")
        })
        .collect();

    or_panic(fs::write(&release, ""), "release");

    for child in &children {
        fixture.notes_with(&about(child));
        wait_for_runs_done(&fixture, &mut client, child, 1);
    }
    or_panic(client.pause(&children[0]), "patch.pause");
    or_panic(client.resume(&children[0]), "patch.resume");
    or_panic(
        client.close(&children[1], Resolution::Done, Cleanup::Keep, true),
        "patch.close",
    );
    settle();
    settle();
    settle();
    for child in &children {
        assert_eq!(told_finished(&fixture, child), 1, "{:?}", fixture.notes());
    }
}

/// A permission ask opens while the child's run is live, which goes on.
#[test]
fn qa_a_parents_conductor_is_told_of_a_childs_permission_ask() {
    let (fixture, _daemon, mut client, parent, _) = parent_of("", "true");
    let release = fixture.root.join("release");
    fake_gated(&fixture, &release);
    let mut conductor = fixture.as_conductor(&parent);
    type_into_conductor(&fixture, &mut client, &parent, "start another");
    let child = eventually("the person's turn may start a patch", || {
        conductor.start(fixture.start_params(AGENT, "gate")).ok()
    });
    let hook = request_permission(worker(&fixture, 1));
    let ask = client.ask_of(&child);

    // The child's own Conductor is told of it too, in the same folder.
    let said = eventually("the parent's Conductor is told of the ask", || {
        let notes = fixture.notes().join("\n");
        let mut of_child = notes
            .lines()
            .filter(|line| line.starts_with(&about(&child)));
        of_child
            .find(|line| line.contains("cargo publish"))
            .map(str::to_string)
    });
    assert!(said.contains("ask opened: permission"), "{said}");
    or_panic(
        answer_permission(&mut client, ask.id, "allow", None),
        "allow",
    );
    hook_reply(hook);
    or_panic(fs::write(&release, ""), "release");
}

/// A child's hold on a prompted Conductor outlives the daemon.
#[test]
fn a_childs_note_still_holds_a_prompted_conductor_after_a_restart() {
    let (fixture, daemon, client, parent, child) = parent_of("prompt = \"closely\"\n", "true");
    fixture.notes_with(&about(&child));
    settle();
    let token = fixture.root.join("calls").join(format!("token-{parent}"));
    drop(client);
    drop(daemon);
    or_panic(fs::remove_file(token), "forget the token");

    let _daemon = fixture.serve();

    let mut conductor = fixture.as_conductor(&parent);
    assert!(held_from_interrupting(&mut conductor, &parent));
}

/// Once the person typed, a prompted Conductor is as free as ever, also after
/// a reopening.
#[test]
fn a_prompted_conductor_the_person_typed_to_is_reopened_free() {
    let (fixture, _daemon, mut client, parent, child) = parent_of("prompt = \"closely\"\n", "true");
    fixture.notes_with(&about(&child));
    settle();
    type_into_conductor(&fixture, &mut client, &parent, "go on");
    let mut conductor = fixture.as_conductor(&parent);
    eventually("the person's turn lifts the hold", || {
        (!held_from_interrupting(&mut conductor, &parent)).then_some(())
    });
    settle();
    let token = fixture.root.join("calls").join(format!("token-{parent}"));
    or_panic(client.pause(&parent), "patch.pause");
    or_panic(fs::remove_file(token), "forget the token");

    or_panic(client.resume(&parent), "patch.resume");

    let mut conductor = fixture.as_conductor(&parent);
    assert!(!held_from_interrupting(&mut conductor, &parent));
}

/// The run is what the `handoff` tool needs to read the rest, and tells an old
/// handoff from a new one.
#[test]
fn a_childs_finished_note_names_the_run_whose_handoff_it_quotes() {
    let (fixture, _daemon, _client, _parent, _child) = parent_of("", "echo marker-$((40+2))");

    let notes = fixture.notes_with("marker-42");

    assert!(
        notes.contains(" finished\nIts last handoff, from p1/test#1:\n"),
        "{notes}"
    );
}

/// What a patch keeps of its notes.
fn kept_notes(fixture: &Fixture, patch: &str) -> (PathBuf, Value) {
    let folder = fixture.home.join("patches").join(patch);
    let file = folder.join("conductor").join("notes.json");
    let text = or_panic(fs::read_to_string(&file), "notes.json");
    let kept = or_panic(serde_json::from_str(&text), "its JSON");
    (file, kept)
}

/// A message sent from the app is the person's as much as one typed into the
/// terminal, and nothing of the hold stays behind for a later Conductor.
#[test]
fn qa_a_message_sent_from_the_app_lifts_a_childs_hold() {
    let fixture = Fixture::new();
    fixture.note_taking("true");
    fixture.noting_tokens();
    let _daemon = fixture.serve();
    let mut client = fixture.connect();
    let parent = or_panic(
        client.start(fixture.start_session("plan it")),
        "patch.start",
    );
    wait_for_runs_done(&fixture, &mut client, &parent, 1);
    let mut conductor = fixture.as_conductor(&parent);
    let params = fixture.start_params(&conducted("milestones = []\n", "true"), "one part");
    let child = or_panic(conductor.start(params), "the child");
    fixture.notes_with(&about(&child));
    settle();
    assert!(held_from_interrupting(&mut conductor, &parent));
    assert_eq!(kept_notes(&fixture, &parent).1["held_by_child"], true);

    or_panic(client.follow_up(&parent, None, "now the docs"), "follow_up");

    wait_for_runs_done(&fixture, &mut client, &parent, 2);
    assert!(!held_from_interrupting(&mut conductor, &parent));
    let (_, kept) = kept_notes(&fixture, &parent);
    assert!(kept.get("held_by_child").is_none(), "{kept}");
}

/// What Claude Code submits by itself is not the person, for a child's hold on
/// a prompted Conductor too, and a restart after it changes nothing.
#[test]
fn qa_a_prompt_nobody_typed_leaves_a_childs_hold_over_a_restart() {
    let (fixture, daemon, client, parent, child) = parent_of("prompt = \"closely\"\n", "true");
    fixture.notes_with(&about(&child));
    settle();
    let mut conductor = fixture.as_conductor(&parent);
    for prompt in [
        "Your claude.ai usage limit has reset. Go on.",
        "<task-notification> the tests passed",
    ] {
        tells(
            &mut conductor,
            "user-prompt-submit",
            serde_json::json!({"prompt": prompt}),
        );
        assert!(
            held_from_interrupting(&mut conductor, &parent),
            "{prompt:?}"
        );
    }
    let token = fixture.root.join("calls").join(format!("token-{parent}"));
    drop((client, conductor, daemon));
    or_panic(fs::remove_file(token), "forget the token");

    let _daemon = fixture.serve();

    let mut conductor = fixture.as_conductor(&parent);
    assert!(held_from_interrupting(&mut conductor, &parent));
}

/// One wake tells of a milestone of the parent's own first and of a child
/// second, and its turn comes after the person's: its prompt is known by the
/// first line, and the child's note still holds.
#[test]
fn qa_a_late_wake_that_begins_with_an_own_milestone_holds_for_the_child_in_it() {
    let release = tempfile::tempdir().expect("a folder");
    let release = release.path().join("release");
    let (fixture, _daemon, mut client, parent, child) =
        parent_of("prompt = \"closely\"\n", &until(&release));
    let token = fixture.root.join("calls").join(format!("token-{parent}"));
    or_panic(client.pause(&parent), "patch.pause");
    or_panic(fs::remove_file(token), "forget the token");
    or_panic(fs::write(&release, ""), "release");
    let (file, mut kept) = eventually("the child's note is kept", || {
        let file = fixture
            .home
            .join("patches")
            .join(&parent)
            .join("conductor")
            .join("notes.json");
        let kept: Value = serde_json::from_str(&fs::read_to_string(&file).ok()?).ok()?;
        (!kept["pending"].as_array()?.is_empty()).then_some((file, kept))
    });
    let own = "[patchbay] phase 1 finished";
    or_panic(kept["pending"].as_array_mut().ok_or("no list"), "pending").insert(0, own.into());
    or_panic(fs::write(file, kept.to_string()), "an own note before it");
    fixture.flag("mute", true);
    or_panic(client.resume(&parent), "patch.resume");
    let note = fixture.notes_with(&about(&child));
    assert!(note.starts_with(own), "{note}");
    let mut conductor = fixture.as_conductor(&parent);

    type_into_conductor(&fixture, &mut client, &parent, "what is next?");
    eventually("the person's turn lifts the hold", || {
        (!held_from_interrupting(&mut conductor, &parent)).then_some(())
    });
    settle();
    tells(
        &mut conductor,
        "user-prompt-submit",
        serde_json::json!({"prompt": format!("<task-notification> {own}")}),
    );

    assert!(held_from_interrupting(&mut conductor, &parent));
    assert_eq!(kept_notes(&fixture, &parent).1["held_by_child"], true);
}
