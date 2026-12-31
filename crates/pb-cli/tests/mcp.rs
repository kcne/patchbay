//! `patchbay mcp` (#302): the real `patchbay` serving MCP on stdio over a real
//! `patchbayd` it spawns on a temp `PATCHBAY_HOME`. The test is the MCP host.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

/// An executable script at `path`.
fn executable(path: &std::path::Path, text: &str) {
    or_panic(fs::write(path, text), "fake claude");
    or_panic(
        fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)),
        "fake claude mode",
    );
}

/// A temp dir holding `repo/` (a git repo with one commit), `home/` (the
/// `PATCHBAY_HOME`) and `login/` (the `HOME` the daemon sees). Short paths: a
/// socket's path is at most 104 bytes on macOS.
struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
    /// The `claude` a session runs.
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
        or_panic(
            fs::create_dir_all(repo.join(".patchbay/workflows")),
            "workflows dir",
        );
        // An agent step's `claude` that fails at once, so no real session runs.
        // As the patch's Conductor, told apart by its system prompt, it fails
        // the first time, which ends a session run, and stays after that.
        let claude = root.join("failing-claude");
        // The Conductor notes its token under its patch's id.
        executable(
            &claude,
            &format!(
                "#!/bin/sh\n\
                 for a in \"$@\"; do\n\
                 [ \"$a\" = --append-system-prompt ] && printf '%s' \"$PATCHBAY_TOKEN\" > '{root}/noting-'$$ && mv '{root}/noting-'$$ '{root}/token-'\"$PATCHBAY_CONDUCTOR\"\n\
                 done\n\
                 for a in \"$@\"; do\n\
                 [ \"$a\" = --append-system-prompt ] && mkdir '{}' 2>/dev/null && {{ echo '{{\"prompt\":\"x\"}}' | '{}' hook user-prompt-submit; exit 1; }}\n\
                 [ \"$a\" = --append-system-prompt ] && exec cat > /dev/null\n\
                 done\n\
                 exit 1\n",
                root.join("conductor-failed").display(),
                env!("CARGO_BIN_EXE_patchbay"),
                root = root.display(),
            ),
        );
        Self {
            _tmp: tmp,
            root,
            repo,
            home,
            claude,
        }
    }

    /// [`Self::new`], with a `claude` that answers at once: a session finishes with no ask.
    fn finishing() -> Self {
        let mut fixture = Self::new();
        let claude = fixture.root.join("claude");
        // Its hooks say the reply, and its transcript that the turn is over; a
        // run's `claude` then ends, the Conductor stays.
        let fake = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = --version ]; then echo '2.1.296 (Claude Code)'; exit 0; fi\n\
             for a in \"$@\"; do [ \"$a\" = --append-system-prompt ] && printf '%s' \"$PATCHBAY_TOKEN\" > '{root}/noting-'$$ && mv '{root}/noting-'$$ '{root}/token-'\"$PATCHBAY_CONDUCTOR\"; done\n\
             echo '{{\"last_assistant_message\":\"Added the flag.\",\"transcript_path\":\"{transcript}\"}}' | '{patchbay}' hook stop\n\
             perl -MPOSIX -MTime::HiRes=time -e '$t = time; printf \"{{\\\"type\\\":\\\"system\\\",\\\"subtype\\\":\\\"stop_hook_summary\\\",\\\"timestamp\\\":\\\"%s.%03dZ\\\"}}\\n\", strftime(\"%Y-%m-%dT%H:%M:%S\", gmtime $t), ($t - int $t) * 1000' >> '{transcript}'\n\
             for a in \"$@\"; do [ \"$a\" = --append-system-prompt ] && exec cat > /dev/null; done\n\
             echo '{{}}' | '{patchbay}' hook session-end\n",
            patchbay = env!("CARGO_BIN_EXE_patchbay"),
            transcript = fixture.root.join("transcript.jsonl").display(),
            root = fixture.root.display()
        );
        executable(&claude, &fake);
        fixture.claude = claude;
        fixture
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
            .env("PATCHBAY_CLAUDE", &self.claude)
            .env_remove("PATCHBAY_SOCKET")
            .env_remove("PATCHBAY_TOKEN")
            // These tests run inside Patchbay patches too.
            .env_remove("PATCHBAY_RUN")
            .env_remove("PATCHBAY_CONDUCTOR")
            .env_remove("PATCHBAY_MAIN_CONDUCTOR");
        command
    }

    /// `patchbay args`, which must exit 0; its stdout.
    fn ok(&self, args: &[&str]) -> String {
        let output = or_panic(
            self.command(args).stdin(Stdio::null()).output(),
            "patchbay did not run",
        );
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Starts one shell step `work` named `name`: its run ends with `fail` (a
    /// success end only finishes the phase) and a `next` ask opens.
    fn start(&self, name: &str) -> String {
        self.start_running(name, "true")
    }

    /// [`Self::start`], with the shell step running `command`.
    fn start_running(&self, name: &str, command: &str) -> String {
        let path = self.repo.join(format!(".patchbay/workflows/{name}.toml"));
        let flow = format!(
            "name = \"Check\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = '''{command}\nexit 1'''\n"
        );
        or_panic(fs::write(&path, flow), "workflow file");
        let path = path.to_str().unwrap_or_default();
        self.ok(&["start", path, name, "--name", name])
            .trim()
            .to_string()
    }

    /// `patchbay mcp`, initialized.
    fn host(&self) -> Host {
        self.host_with(&[])
    }

    /// `patchbay mcp` run by an agent in a patch: `PATCHBAY_TOKEN` is set.
    fn host_in_run(&self) -> Host {
        self.host_with(&[("PATCHBAY_TOKEN", "a-run-token")])
    }

    fn host_with(&self, env: &[(&str, &str)]) -> Host {
        let mut command = self.command(&["mcp"]);
        command.envs(env.iter().copied());
        Self::host_of(command)
    }

    /// The `patchbay mcp` that `command` runs, initialized.
    fn host_of(mut command: Command) -> Host {
        let mut child = or_panic(
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn(),
            "patchbay mcp did not start",
        );
        let stdin = or_panic(child.stdin.take().ok_or("no stdin"), "stdin");
        let stdout = or_panic(child.stdout.take().ok_or("no stdout"), "stdout");
        let (lines, received) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if lines.send(line).is_err() {
                    break;
                }
            }
        });
        let mut host = Host {
            child,
            stdin,
            received,
            next: 0,
        };
        host.call(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "test-host", "version": "0"},
            }),
        );
        host.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        host
    }
}

/// Ends the daemon the fixture's `patchbay` spawned; detached, so no test reaps it.
impl Drop for Fixture {
    fn drop(&mut self) {
        let Ok(lock) = fs::read_to_string(self.home.join("patchbayd.lock")) else {
            return;
        };
        let pid = lock.trim();
        // The pid may be stale and reused: kill only a patchbayd.
        let command = Command::new("ps")
            .args(["-o", "command=", "-p", pid])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        if command.contains("patchbayd") {
            let _ = Command::new("kill").args(["-KILL", pid]).status();
        }
    }
}

/// The MCP host side of a `patchbay mcp` on pipes.
struct Host {
    child: Child,
    stdin: ChildStdin,
    received: Receiver<String>,
    next: u64,
}

impl Host {
    fn send(&mut self, message: &Value) {
        or_panic(writeln!(self.stdin, "{message}"), "write to patchbay mcp");
    }

    /// One request; its `result`, or the whole `error`.
    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let line = or_panic(
                self.received.recv_timeout(Duration::from_secs(30)),
                "patchbay mcp answered nothing",
            );
            let message: Value = or_panic(serde_json::from_str(&line), "a JSON-RPC line");
            if message["id"] == id {
                return match message.get("result") {
                    Some(result) => result.clone(),
                    None => message["error"].clone(),
                };
            }
        }
    }

    /// A tool call's whole result.
    fn tool_result(&mut self, name: &str, arguments: Value) -> Value {
        self.call("tools/call", json!({"name": name, "arguments": arguments}))
    }

    /// A tool call's result: `structuredContent`, and the text beside it.
    fn tool(&mut self, name: &str, arguments: Value) -> (Value, String) {
        let result = self.tool_result(name, arguments);
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        (result["structuredContent"].clone(), text)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn the_daemon_is_built() {
    let beside = Path::new(env!("CARGO_BIN_EXE_patchbay")).with_file_name("patchbayd");
    assert!(
        beside.is_file(),
        "no {}: build it first with `cargo build -p pb-daemon --bin patchbayd` (`just test-touched` does)",
        beside.display()
    );
}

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

fn git(dir: &Path, args: &[&str]) {
    let output = or_panic(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Patchbay Test",
                "-c",
                "user.email=test@patchbay.invisible",
            ])
            .args(args)
            .output(),
        "git did not run",
    );
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn mcp_lists_its_tools_with_schemas() {
    let fixture = Fixture::new();
    let mut host = fixture.host();

    let listed = host.call("tools/list", json!({}));

    let tools = listed["tools"].as_array().cloned().unwrap_or_default();
    let mut names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "answer",
            "asks",
            "close",
            "continue",
            "diff",
            "follow_up",
            "handoff",
            "interrupt",
            "patch",
            "patches",
            "pause",
            "recording",
            "reopen",
            "resume",
            "start"
        ]
    );
    for tool in &tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert!(tool["description"].is_string(), "{tool}");
    }
    let patch = tools.iter().find(|t| t["name"] == "patch");
    let required = patch.map(|t| t["inputSchema"]["required"].clone());
    assert_eq!(required, Some(json!(["patch"])));
}

#[test]
fn patches_tool_lists_the_daemons_patches() {
    let fixture = Fixture::new();
    let id = fixture.start("check");
    let mut host = fixture.host();

    let (listed, text) = host.tool("patches", json!({}));

    let patches = listed["patches"].as_array().cloned().unwrap_or_default();
    assert_eq!(patches.len(), 1, "{listed}");
    assert_eq!(patches[0]["id"], id);
    assert_eq!(patches[0]["name"], "check");
    assert!(text.contains("check"), "{text}");
}

#[test]
fn asks_tool_lists_the_open_asks() {
    let fixture = Fixture::new();
    let id = fixture.start("check");
    eventually("the patch has an open ask", || {
        (!fixture.ok(&["asks"]).contains("no open asks")).then_some(())
    });
    let mut host = fixture.host();

    let (listed, text) = host.tool("asks", json!({}));

    let asks = listed["asks"].as_array().cloned().unwrap_or_default();
    assert_eq!(asks.len(), 1, "{listed}");
    assert_eq!(asks[0]["patch"], id);
    assert!(text.contains("check"), "{text}");
}

#[test]
fn a_patch_named_by_prefix_is_found() {
    let fixture = Fixture::new();
    let id = fixture.start("check");
    let mut host = fixture.host();

    let (view, _) = host.tool("patch", json!({"patch": &id[..8]}));

    assert_eq!(view["summary"]["id"], id, "{view}");
}

/// Waits until an ask is open: the shell run ended.
fn an_ask_opens(fixture: &Fixture) {
    eventually("the patch has an open ask", || {
        (!fixture.ok(&["asks"]).contains("no open asks")).then_some(())
    });
}

#[test]
fn patch_tool_text_lists_its_runs_and_asks() {
    let fixture = Fixture::new();
    fixture.start("check");
    an_ask_opens(&fixture);
    let mut host = fixture.host();

    let (view, text) = host.tool("patch", json!({"patch": "check"}));

    let run = view["steps"][0]["runs"][0]["key"]
        .as_str()
        .unwrap_or_default();
    assert!(!run.is_empty(), "{view}");
    assert!(text.contains(run), "{text}");
    let ask = view["asks"][0]["id"].as_str().unwrap_or_default();
    assert!(!ask.is_empty(), "{view}");
    assert!(text.contains(ask), "{text}");
}

#[test]
fn a_tool_result_carries_its_json_as_text_too() {
    let fixture = Fixture::new();
    fixture.start("check");
    let mut host = fixture.host();

    let result = host.tool_result("patch", json!({"patch": "check"}));

    let json = result["content"][1]["text"].as_str().unwrap_or_default();
    let json: Value = or_panic(serde_json::from_str(json), "the JSON as text");
    assert_eq!(json, result["structuredContent"], "{result}");
}

#[test]
fn patches_tool_hides_closed_patches_unless_all() {
    let fixture = Fixture::new();
    let id = fixture.start("done");
    an_ask_opens(&fixture);
    fixture.ok(&["answer", "done", "close", "done", "keep", "--", "x"]);
    let mut host = fixture.host();

    let (open, _) = host.tool("patches", json!({}));
    let (all, text) = host.tool("patches", json!({"all": true}));

    assert_eq!(open["patches"], json!([]), "{open}");
    assert_eq!(all["patches"][0]["id"], id, "{all}");
    assert!(text.contains("done"), "{text}");
}

#[test]
fn handoff_tool_reads_a_runs_handoff() {
    let fixture = Fixture::new();
    fixture.start_running("check", "echo said-by-the-shell");
    an_ask_opens(&fixture);
    let mut host = fixture.host();
    let (view, _) = host.tool("patch", json!({"patch": "check"}));
    let run = view["steps"][0]["runs"][0]["key"].clone();

    let (handoff, text) = host.tool("handoff", json!({"patch": "check", "run": run}));

    assert!(text.contains("said-by-the-shell"), "{text}");
    assert_eq!(handoff["text"], text, "{handoff}");
}

#[test]
fn an_unknown_patch_is_a_tool_error() {
    let fixture = Fixture::new();
    let mut host = fixture.host();

    let result = host.tool_result("patch", json!({"patch": "nowhere"}));

    assert_eq!(result["isError"], true, "{result}");
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    assert!(text.contains("nowhere"), "{text}");
}

#[test]
fn a_bad_run_key_is_named_once() {
    let fixture = Fixture::new();
    fixture.start("check");
    let mut host = fixture.host();

    let result = host.tool_result("handoff", json!({"patch": "check", "run": "x"}));

    assert_eq!(result["isError"], true, "{result}");
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    assert_eq!(text.matches("`x`").count(), 1, "{text}");
}

/// The ask ids open now.
fn open_asks(host: &mut Host) -> Vec<String> {
    let (asks, _) = host.tool("asks", json!({}));
    asks["asks"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|ask| ask["id"].as_str().map(str::to_string))
        .collect()
}

fn error_text(result: &Value) -> String {
    assert_eq!(result["isError"], true, "{result}");
    result["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[test]
fn start_with_only_a_brief_runs_a_session() {
    let fixture = Fixture::new();
    let mut host = fixture.host();

    let started = host.tool_result("start", json!({"brief": "add a --json flag"}));
    assert_ne!(started["isError"], true, "{started}");
    let started = started["structuredContent"].clone();

    let id = started["patch"].as_str().unwrap_or_default();
    assert!(!id.is_empty(), "{started}");
    let (view, _) = host.tool("patch", json!({"patch": id}));
    assert_eq!(view["steps"][0]["id"], "session", "{view}");
    assert_eq!(view["summary"]["brief"], "add a --json flag", "{view}");
    // The session's cwd is the repo.
    let repo = view["summary"]["repo"].as_str().unwrap_or_default();
    assert_eq!(Path::new(repo), fixture.repo, "{view}");
}

#[test]
fn start_with_a_workflow_name_uses_that_workflow() {
    let fixture = Fixture::new();
    fixture.start("check");
    let mut host = fixture.host();

    let (started, _) = host.tool("start", json!({"brief": "go", "workflow": "check"}));
    let refused = host.tool_result("start", json!({"brief": "go", "workflow": "nowhere"}));

    let id = started["patch"].as_str().unwrap_or_default();
    let (view, _) = host.tool("patch", json!({"patch": id}));
    assert_eq!(view["steps"][0]["id"], "work", "{view}");
    let text = error_text(&refused);
    assert!(text.contains("nowhere") && text.contains("check"), "{text}");
}

#[test]
fn actions_are_refused_inside_a_run() {
    let fixture = Fixture::new();
    fixture.start("check");
    an_ask_opens(&fixture);

    actions_are_refused(fixture.host_in_run());
}

#[test]
fn actions_are_refused_in_a_run_without_a_token() {
    let fixture = Fixture::new();
    fixture.start("check");
    an_ask_opens(&fixture);

    // Every harness sets the run key; none sets a token before scopes (#301).
    actions_are_refused(fixture.host_with(&[("PATCHBAY_RUN", "01-check")]));
}

/// Each action tool fails on `host` and the open ask stays open.
fn actions_are_refused(mut host: Host) {
    let ask = open_asks(&mut host).remove(0);
    let calls = [
        ("start", json!({"brief": "x"})),
        ("answer", json!({"ask": ask, "line": "continue"})),
        ("pause", json!({"patch": "check"})),
        ("resume", json!({"patch": "check"})),
        (
            "close",
            json!({"patch": "check", "resolution": "done", "cleanup": "keep"}),
        ),
        ("reopen", json!({"patch": "check"})),
        ("continue", json!({"patch": "check", "text": "more"})),
    ];

    for (name, arguments) in calls {
        let result = host.tool_result(name, arguments);

        let text = error_text(&result);
        assert!(text.contains("agent in a patch"), "{name}: {text}");
    }
    assert_eq!(open_asks(&mut host), vec![ask]);
}

#[test]
fn answer_continues_a_next_ask_with_text() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    // A shell step takes no text; the one-prompt workflow's agent step does.
    // Its `claude` fails at once, so a `next` ask opens.
    host.tool("start", json!({"brief": "add a --json flag"}));
    let ask = eventually("the failed run opens an ask", || {
        open_asks(&mut host).into_iter().next()
    });

    let result = host.tool_result("answer", json!({"ask": ask, "line": "continue try again"}));

    assert_ne!(result["isError"], true, "{result}");
    eventually("the answered ask is closed", || {
        (!open_asks(&mut host).contains(&ask)).then_some(())
    });
}

#[test]
fn pause_resume_close_and_reopen_a_patch() {
    let fixture = Fixture::new();
    fixture.start("check");
    an_ask_opens(&fixture);
    let mut host = fixture.host();
    let status = |host: &mut Host| {
        let (view, _) = host.tool("patch", json!({"patch": "check"}));
        view["summary"]["status"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };

    host.tool("pause", json!({"patch": "check"}));
    assert_eq!(status(&mut host), "paused");
    host.tool("resume", json!({"patch": "check"}));
    assert_ne!(status(&mut host), "paused");
    host.tool(
        "close",
        json!({"patch": "check", "resolution": "done", "cleanup": "keep"}),
    );
    assert_eq!(status(&mut host), "closed");
    host.tool("reopen", json!({"patch": "check"}));
    assert_ne!(status(&mut host), "closed");
}

#[test]
fn close_refused_for_unfinished_work_explains_why() {
    let fixture = Fixture::new();
    fixture.start_running("check", "echo x > unfinished.txt");
    an_ask_opens(&fixture);
    let mut host = fixture.host();
    let close = |confirm: bool| json!({"patch": "check", "resolution": "dropped", "cleanup": "delete", "confirm": confirm});

    let refused = host.tool_result("close", close(false));

    let text = error_text(&refused);
    assert!(text.contains("unfinished.txt"), "{text}");
    assert!(text.contains("confirm"), "{text}");
    let confirmed = host.tool_result("close", close(true));
    assert_ne!(confirmed["isError"], true, "{confirmed}");
}

/// Starts a session on the fake `claude` through `host` and waits until the
/// patch is finished; its id.
fn finished(host: &mut Host) -> String {
    let (started, _) = host.tool(
        "start",
        json!({"brief": "add a --json flag", "name": "alpha"}),
    );
    let id = started["patch"].as_str().unwrap_or_default().to_string();
    eventually("the patch finishes", || {
        let (list, _) = host.tool("patches", json!({}));
        list["patches"]
            .as_array()?
            .iter()
            .any(|patch| patch["id"] == id.as_str() && patch["status"] == "finished")
            .then_some(())
    });
    id
}

#[test]
fn continue_sends_the_next_message_to_a_finished_patch() {
    let fixture = Fixture::finishing();
    let mut host = fixture.host();
    let id = finished(&mut host);

    let result = host.tool_result(
        "continue",
        json!({"patch": "alpha", "text": "and the docs"}),
    );

    assert_ne!(result["isError"], true, "{result}");
    let log = or_panic(
        fs::read_to_string(fixture.home.join("patches").join(&id).join("log.jsonl")),
        "log.jsonl",
    );
    let answered: Vec<Value> = log
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .filter(|event: &Value| event["type"] == "Answered")
        .collect();
    assert_eq!(answered.len(), 1, "{log}");
    assert_eq!(answered[0]["action"]["kind"], "continue", "{}", answered[0]);
    assert_eq!(answered[0]["text"], "and the docs", "{}", answered[0]);
}

#[test]
fn continue_on_a_running_patch_explains_why_not() {
    let fixture = Fixture::new();
    fixture.start_running("slow", "sleep 30");
    let mut host = fixture.host();

    let result = host.tool_result("continue", json!({"patch": "slow", "text": "more"}));

    let text = error_text(&result);
    assert!(text.contains("finished"), "{text}");
}

// Inside a patch's Conductor (#442, D53).

impl Fixture {
    /// Patch `name`, waiting on its `next` ask.
    fn waiting(&self, name: &str) -> String {
        let patch = self.start(name);
        eventually("its ask opens", || {
            let mut host = self.host();
            open_asks_of(&mut host, &patch).into_iter().next().map(drop)
        });
        patch
    }

    /// `patchbay mcp` as `patch`'s Conductor runs it.
    fn conductor(&self, patch: &str) -> Host {
        let path = self.root.join(format!("token-{patch}"));
        let token = eventually("the Conductor noted its token", || {
            fs::read_to_string(&path).ok()
        });
        let socket = self.home.join("patchbayd.sock");
        self.host_with(&[
            ("PATCHBAY_CONDUCTOR", patch),
            ("PATCHBAY_TOKEN", &token),
            ("PATCHBAY_SOCKET", socket.to_str().unwrap_or_default()),
        ])
    }
}

/// The ids of `patch`'s open asks.
fn open_asks_of(host: &mut Host, patch: &str) -> Vec<String> {
    let (list, _) = host.tool("asks", json!({}));
    list["asks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|ask| ask["patch"] == patch)
        .filter_map(|ask| ask["id"].as_str().map(str::to_string))
        .collect()
}

/// The listed row of `patch`.
fn row_of(host: &mut Host, patch: &str) -> Value {
    let (list, _) = host.tool("patches", json!({}));
    list["patches"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["id"] == patch)
        .cloned()
        .unwrap_or_default()
}

fn done(result: &Value) {
    assert_ne!(result["isError"], true, "{result}");
}

#[test]
fn mcp_in_a_conductor_serves_the_actions() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut host = fixture.conductor(&patch);
    let ask = open_asks_of(&mut host, &patch).remove(0);

    let result = host.tool_result("answer", json!({"ask": ask, "line": "rerun"}));

    done(&result);
    let log = or_panic(
        fs::read_to_string(fixture.home.join("patches").join(&patch).join("log.jsonl")),
        "log.jsonl",
    );
    let answered = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["type"] == "Answered")
        .unwrap_or_default();
    assert_eq!(answered["by"]["kind"], "conductor", "{answered}");
    assert_eq!(answered["via"], "mcp", "{answered}");
}

#[test]
fn mcp_in_a_run_still_refuses_the_actions() {
    let fixture = Fixture::new();
    fixture.waiting("check");
    let calls = [
        ("title", json!({"title": "Mine now"})),
        ("interrupt", json!({"patch": "check"})),
        ("follow_up", json!({"patch": "check", "text": "more"})),
    ];
    // A run inside a Conductor's environment is still a run.
    let in_a_run: [&[(&str, &str)]; 2] = [
        &[("PATCHBAY_TOKEN", "a-run-token")],
        &[
            ("PATCHBAY_RUN", "01-check"),
            ("PATCHBAY_CONDUCTOR", "a-patch"),
            ("PATCHBAY_TOKEN", "a-run-token"),
        ],
    ];

    for env in in_a_run {
        let mut host = fixture.host_with(env);
        for (name, arguments) in calls.clone() {
            let result = host.tool_result(name, arguments);

            let text = error_text(&result);
            assert!(text.contains("agent in a patch"), "{name}: {text}");
        }
    }
}

#[test]
fn a_conductors_patch_input_defaults_to_its_own_patch() {
    let fixture = Fixture::new();
    fixture.waiting("other");
    let patch = fixture.waiting("check");
    let mut host = fixture.conductor(&patch);

    let (view, _) = host.tool("patch", json!({}));
    let without = fixture.host().tool_result("patch", json!({}));

    assert_eq!(view["summary"]["id"], patch.as_str(), "{view}");
    let text = error_text(&without);
    assert!(text.contains("`patch`"), "{text}");
}

#[test]
fn the_title_tool_renames_its_own_patch() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut host = fixture.conductor(&patch);
    let listed = host.call("tools/list", json!({}));

    let result = host.tool_result("title", json!({"title": "Check the work step"}));
    let outside = fixture
        .host()
        .tool_result("title", json!({"title": "No patch"}));

    done(&result);
    let tools = listed["tools"].as_array().cloned().unwrap_or_default();
    assert!(tools.iter().any(|tool| tool["name"] == "title"), "{listed}");
    assert_eq!(row_of(&mut host, &patch)["title"], "Check the work step");
    let text = error_text(&outside);
    assert!(text.contains("Conductor"), "{text}");
}

#[test]
fn the_diff_tool_reads_patch_diff() {
    let fixture = Fixture::new();
    let patch = fixture.start_running("check", "echo hello > added.txt");
    let mut host = fixture.host();
    eventually("its ask opens", || {
        open_asks_of(&mut host, &patch).into_iter().next().map(drop)
    });

    let (phase, text) = host.tool("diff", json!({"patch": "check"}));
    let (run, _) = host.tool("diff", json!({"patch": "check", "run": "p1/work#1"}));

    for diff in [&phase, &run] {
        assert_eq!(diff["recorded"], true, "{diff}");
        assert_eq!(diff["files"][0]["path"], "added.txt", "{diff}");
    }
    assert!(text.contains("+hello"), "{text}");
}

#[test]
fn the_recording_tool_returns_the_tail_as_plain_text() {
    let fixture = Fixture::new();
    // More than the tool returns, the last line in colour.
    let patch = fixture.start_running(
        "check",
        "i=0; while [ $i -lt 600 ]; do echo \"line $i of the run's long output\"; i=$((i+1)); done; printf '\\033[31mred words\\033[0m\\n'",
    );
    let mut host = fixture.host();
    eventually("its ask opens", || {
        open_asks_of(&mut host, &patch).into_iter().next().map(drop)
    });

    let (recording, text) = host.tool("recording", json!({"patch": "check", "run": "p1/work#1"}));

    assert_eq!(recording["cut"], true, "{recording}");
    assert!(text.len() <= 16 * 1024, "{}", text.len());
    // The last lines: what it printed, then how the daemon says it ended.
    let last: Vec<&str> = text.trim_end().lines().rev().take(3).collect();
    assert!(last.contains(&"red words"), "{text}");
    assert!(!text.contains('\u{1b}') && !text.contains('\r'), "{text:?}");
    assert!(!text.contains("line 0 of"), "the head is cut");
}

#[test]
fn rename_renames_from_the_cli() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");

    fixture.ok(&["rename", "check", "The person's words"]);
    let in_a_run = or_panic(
        fixture
            .command(&["rename", "check", "Other words"])
            .env("PATCHBAY_TOKEN", "a-run-token")
            .output(),
        "patchbay rename",
    );

    assert!(!in_a_run.status.success());
    assert_eq!(
        row_of(&mut fixture.host(), &patch)["title"],
        "The person's words"
    );
}

/// qa (#442): the Conductor's shell must not close or answer as the person.
#[test]
fn qa_a_conductors_shell_cannot_close_as_the_person() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    fixture.conductor(&patch);
    let token = or_panic(
        fs::read_to_string(fixture.root.join(format!("token-{patch}"))),
        "token",
    );

    let output = or_panic(
        fixture
            .command(&["close", "check", "done", "keep"])
            .env("PATCHBAY_CONDUCTOR", &patch)
            .env("PATCHBAY_TOKEN", token)
            .stdin(Stdio::null())
            .output(),
        "patchbay close",
    );

    assert!(!output.status.success(), "a Conductor closed its patch");
}

#[test]
fn qa_a_conductor_follows_up_into_a_named_workflow_and_reads_a_recording() {
    let fixture = Fixture::new();
    let first = fixture.repo.join(".patchbay/workflows/check.toml");
    or_panic(
        fs::write(
            &first,
            "name = \"Check\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = 'echo ok'\n",
        ),
        "workflow file",
    );
    let first = first.to_str().unwrap_or_default();
    let patch = fixture
        .ok(&["start", first, "check", "--name", "check"])
        .trim()
        .to_string();
    eventually("it finishes", || {
        (row_of(&mut fixture.host(), &patch)["status"] == "finished").then_some(())
    });
    let next = fixture.repo.join(".patchbay/workflows/again.toml");
    or_panic(
        fs::write(
            next,
            "name = \"Again\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = 'echo again; exit 1'\n",
        ),
        "workflow file",
    );
    let mut host = fixture.conductor(&patch);

    let (recording, _) = host.tool("recording", json!({"run": "p1/work#1"}));
    let result = host.tool_result("follow_up", json!({"workflow": "again", "text": ""}));

    assert_eq!(recording["cut"], false, "{recording}");
    done(&result);
}

#[test]
fn a_conductors_shell_takes_no_acting_command() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let verbs: [&[&str]; 8] = [
        &["start", "add a --json flag"],
        &["answer", "check", "rerun"],
        &["pause", "check"],
        &["resume", "check"],
        &["forget", "check"],
        &["rename", "check", "Other words"],
        &["attach", "check"],
        &["daemon", "restart"],
    ];

    for args in verbs {
        let output = or_panic(
            fixture
                .command(args)
                .env("PATCHBAY_CONDUCTOR", &patch)
                .stdin(Stdio::null())
                .output(),
            "patchbay",
        );

        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        assert!(error.contains("MCP tools"), "{args:?}: {error}");
    }
    let listed = or_panic(
        fixture
            .command(&["status"])
            .env("PATCHBAY_CONDUCTOR", &patch)
            .output(),
        "patchbay status",
    );
    assert!(listed.status.success(), "reading stays open");
}

#[test]
fn a_refused_follow_up_says_the_person_can_start_it() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut host = fixture.conductor(&patch);

    let result = host.tool_result("follow_up", json!({"text": "more"}));

    let text = error_text(&result);
    let theirs = format!("patchbay answer {patch} followup");
    assert!(text.contains(&theirs), "{text}");
}

#[test]
fn a_conductor_asked_to_run_a_workflow_is_pointed_at_follow_up() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut host = fixture.conductor(&patch);

    let listed = host.call("tools/list", json!({}));

    let description = |name: &str| {
        listed["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|tool| tool["name"] == name)
            .and_then(|tool| tool["description"].as_str())
            .unwrap_or_default()
            .to_string()
    };
    assert!(description("follow_up").contains("workflow"), "{listed}");
    let start = description("start");
    assert!(start.contains("`follow_up`"), "{start}");
    assert!(start.contains("uncommitted"), "{start}");
}

/// Run in the patch's worktree, as `claude` runs it: in the repo itself, no
/// `repo` would come out right without the patch.
#[test]
fn a_conductors_start_with_no_repo_uses_its_patchs_repo() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    drop(fixture.conductor(&patch));
    let mut host = fixture.conductor_in_its_workdir(&patch);

    let child = started(&host.tool_result("start", json!({"brief": "add a --json flag"})));

    assert_eq!(
        row_of(&mut host, &child)["repo"],
        row_of(&mut host, &patch)["repo"],
    );
}

/// qa (#442): the command a refused follow-up spells out must be one the
/// person can type, on a patch with an open ask too.
#[test]
fn qa_the_follow_up_a_refusal_spells_out_can_be_typed() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut host = fixture.conductor(&patch);
    let text = error_text(&host.tool_result("follow_up", json!({"text": "more"})));
    // Saying nothing to type is right too.
    let Some(spelled) = text.split('`').find(|part| part.starts_with("patchbay ")) else {
        return;
    };
    let typed = spelled.replace("[workflow] ", "").replace("<text>", "more");
    let args: Vec<&str> = typed.split_whitespace().skip(1).collect();

    let output = or_panic(
        fixture.command(&args).stdin(Stdio::null()).output(),
        "patchbay answer",
    );

    assert!(
        output.status.success(),
        "told to type `{typed}`, but: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_refusal_the_person_would_get_too_spells_out_no_command() {
    let fixture = Fixture::new();
    let path = fixture.repo.join(".patchbay/workflows/check.toml");
    or_panic(
        fs::write(
            &path,
            "name = \"Check\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = 'echo ok'\n",
        ),
        "workflow file",
    );
    let path = path.to_str().unwrap_or_default();
    let patch = fixture
        .ok(&["start", path, "check", "--name", "check"])
        .trim()
        .to_string();
    eventually("it finishes", || {
        (row_of(&mut fixture.host(), &patch)["status"] == "finished").then_some(())
    });
    // Another workflow, so the phase cap isn't what refuses it.
    let again = fixture.repo.join(".patchbay/workflows/again.toml");
    let flow = fs::read_to_string(path).unwrap_or_default();
    or_panic(
        fs::write(again, flow.replace("Check", "Again")),
        "workflow file",
    );
    let mut host = fixture.conductor(&patch);

    let result = host.tool_result("follow_up", json!({"workflow": "again", "text": "more"}));

    let text = error_text(&result);
    assert!(text.contains("takes no text"), "{text}");
    assert!(!text.contains("patchbay answer"), "{text}");
}

#[test]
fn a_conductors_unknown_tool_answer_lists_title() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");

    let asked = fixture.conductor(&patch).tool_result("rename", json!({}));
    let outside = fixture.host().tool_result("rename", json!({}));

    let listed = error_text(&asked);
    assert!(listed.ends_with(", title"), "{listed}");
    let text = error_text(&outside);
    assert!(!text.contains("title"), "{text}");
}

#[test]
fn qa_the_main_conductor_reads_over_the_cli_and_acts_on_nothing() {
    let fixture = Fixture::new();
    fixture.waiting("check");
    let run = |args: &[&str]| {
        or_panic(
            fixture
                .command(args)
                .env("PATCHBAY_MAIN_CONDUCTOR", "1")
                .env("PATCHBAY_TOKEN", "a-token")
                .stdin(Stdio::null())
                .output(),
            "patchbay",
        )
    };

    let acts: [&[&str]; 7] = [
        &["start", "do it"],
        &["pause", "check"],
        &["close", "check", "done", "keep"],
        &["forget", "check"],
        &["attach", "check"],
        // Into itself: its output would feed its own terminal.
        &["attach", "--conductor"],
        &["daemon", "restart"],
    ];
    for args in acts {
        let output = run(args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        assert!(error.contains("a Conductor acts"), "{args:?}: {error}");
    }
    for args in [&["status"], &["asks"]] {
        let output = run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
}

#[test]
fn qa_attach_takes_a_patch_or_the_main_conductor_not_both_or_neither() {
    let fixture = Fixture::new();
    for args in [
        &["attach"][..],
        &["attach", "check", "--conductor"],
        &["attach", "--conductor", "check", "p1/work#1"],
    ] {
        let output = or_panic(
            fixture.command(args).stdin(Stdio::null()).output(),
            "patchbay attach",
        );
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
    }
}

// The main Conductor's tools (#485, D56).

impl Fixture {
    /// `patchbay mcp` as the main Conductor runs it.
    fn main_conductor(&self) -> Host {
        // Any call starts the daemon.
        self.ok(&["status"]);
        let socket = self.home.join("patchbayd.sock");
        let mut client = or_panic(pb_client::Client::connect_to(&socket, "test"), "the daemon");
        or_panic(
            client.call::<pb_proto::TerminalOpenedResult>(pb_proto::Method::ConductorOpen),
            "conductor.open",
        );
        // It has no patch, so it notes its token under no id.
        let path = self.root.join("token-");
        let token = eventually("the main Conductor noted its token", || {
            fs::read_to_string(&path).ok()
        });
        self.host_with(&[
            ("PATCHBAY_MAIN_CONDUCTOR", "1"),
            ("PATCHBAY_TOKEN", &token),
            ("PATCHBAY_SOCKET", socket.to_str().unwrap_or_default()),
        ])
    }
}

#[test]
fn mcp_in_the_main_conductor_starts_a_patch_only_in_a_named_repo() {
    let fixture = Fixture::new();
    let mut host = fixture.main_conductor();

    let unnamed = host.tool_result("start", json!({"brief": "add a --json flag"}));
    let started = host.tool_result(
        "start",
        json!({"brief": "add a --json flag", "repo": fixture.repo}),
    );

    assert!(error_text(&unnamed).contains("repo"), "{unnamed}");
    assert_ne!(started["isError"], true, "{started}");
    let id = started["structuredContent"]["patch"]
        .as_str()
        .unwrap_or_default();
    assert!(!id.is_empty(), "{started}");
}

#[test]
fn mcp_in_the_main_conductor_answers_an_ask_on_a_patch() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut host = fixture.main_conductor();
    let ask = open_asks_of(&mut host, &patch).remove(0);

    let result = host.tool_result("answer", json!({"ask": ask, "line": "rerun"}));

    done(&result);
}

#[test]
fn mcp_in_the_main_conductor_lists_no_title_and_asks_which_patch() {
    let fixture = Fixture::new();
    let mut host = fixture.main_conductor();

    let listed = host.call("tools/list", json!({}));

    let tools = listed["tools"].as_array().cloned().unwrap_or_default();
    assert!(
        !tools.iter().any(|tool| tool["name"] == "title"),
        "{listed}"
    );
    let close = tools
        .iter()
        .find(|tool| tool["name"] == "close")
        .cloned()
        .unwrap_or_default();
    let required = &close["inputSchema"]["required"];
    assert!(
        required
            .as_array()
            .is_some_and(|all| all.contains(&json!("patch"))),
        "{close}"
    );
}

#[test]
fn the_cli_refuses_to_act_inside_the_main_conductor() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let log = fixture.home.join("patches").join(&patch).join("log.jsonl");

    for args in [
        &["answer", "check", "rerun"][..],
        &["rename", "check", "Other words"],
        &["resume", "check"],
    ] {
        let output = or_panic(
            fixture
                .command(args)
                .env("PATCHBAY_MAIN_CONDUCTOR", "1")
                .stdin(Stdio::null())
                .output(),
            "patchbay",
        );
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        assert!(error.contains("MCP tools"), "{args:?}: {error}");
    }

    // The log goes on by itself: its Conductor opens and closes.
    let log = or_panic(fs::read_to_string(&log), "log.jsonl");
    for acted in ["Answered", "PatchTitled", "PatchResumed"] {
        assert!(!log.contains(acted), "{acted}: {log}");
    }
}

#[test]
fn qa_the_main_conductors_shell_takes_no_acting_command() {
    let fixture = Fixture::new();
    fixture.waiting("check");
    let verbs: [&[&str]; 10] = [
        &["start", "add a --json flag"],
        &["answer", "check", "rerun"],
        &["pause", "check"],
        &["resume", "check"],
        &["close", "check", "done", "delete"],
        &["forget", "check"],
        &["rename", "check", "Other words"],
        &["attach", "--conductor"],
        &["tui"],
        &["daemon", "restart"],
    ];

    for args in verbs {
        let output = or_panic(
            fixture
                .command(args)
                .env("PATCHBAY_MAIN_CONDUCTOR", "1")
                .stdin(Stdio::null())
                .output(),
            "patchbay",
        );

        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        assert!(error.contains("MCP tools"), "{args:?}: {error}");
    }
    let listed = or_panic(
        fixture
            .command(&["status"])
            .env("PATCHBAY_MAIN_CONDUCTOR", "1")
            .output(),
        "patchbay status",
    );
    assert!(listed.status.success(), "reading stays open");
}

#[test]
fn qa_mcp_in_the_main_conductor_never_deletes_unfinished_work() {
    let fixture = Fixture::new();
    fixture.start_running("check", "echo x > unfinished.txt");
    an_ask_opens(&fixture);
    let mut host = fixture.main_conductor();
    let ask = open_asks(&mut host).remove(0);

    let closed = host.tool_result(
        "close",
        json!({"patch": "check", "resolution": "dropped", "cleanup": "delete", "confirm": true}),
    );
    let answered = host.tool_result(
        "answer",
        json!({"ask": ask, "line": "close dropped delete", "confirm": true}),
    );

    for refused in [&closed, &answered] {
        let text = error_text(refused);
        assert!(text.contains("unfinished.txt"), "{text}");
        assert!(text.contains("main Conductor can't"), "{text}");
    }
    assert_eq!(open_asks(&mut host).len(), 1);
}

#[test]
fn qa_mcp_in_the_main_conductor_refuses_a_bad_repo_and_a_missing_patch() {
    let fixture = Fixture::new();
    let mut host = fixture.main_conductor();
    let plain = fixture.root.join("plain");
    or_panic(fs::create_dir(&plain), "a folder that is no repo");

    for repo in [json!(""), json!("/no/such/repo"), json!(plain), json!(null)] {
        let result = host.tool_result("start", json!({"brief": "x", "repo": repo}));
        assert_eq!(result["isError"], true, "{repo}: {result}");
    }
    for tool in ["pause", "resume", "reopen", "interrupt"] {
        let text = error_text(&host.tool_result(tool, json!({})));
        assert!(text.contains("patch"), "{tool}: {text}");
    }
    let (list, _) = host.tool("patches", json!({"all": true}));
    assert_eq!(list["patches"], json!([]), "nothing was started");
}

#[test]
fn the_main_conductors_follow_up_on_a_waiting_patch_is_pointed_at_answer() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut host = fixture.main_conductor();
    let ask = open_asks_of(&mut host, &patch).remove(0);

    let refused = host.tool_result("follow_up", json!({"patch": patch, "text": "more"}));

    let text = error_text(&refused);
    assert!(text.contains("`answer`"), "{text}");
    assert!(text.contains(&ask), "{text}");
    assert!(!text.contains("patchbay answer"), "{text}");
    // The line it spells out works.
    let spelled = text
        .split('`')
        .find(|part| part.starts_with("followup"))
        .unwrap_or_default();
    let line = spelled.replace("[workflow] ", "").replace("<text>", "more");
    done(&host.tool_result("answer", json!({"ask": ask, "line": line})));
}

#[test]
fn the_main_conductors_follow_up_past_the_phase_cap_is_the_persons() {
    let fixture = Fixture::new();
    let path = fixture.repo.join(".patchbay/workflows/check.toml");
    or_panic(
        fs::write(
            &path,
            "name = \"Check\"\nstart = \"work\"\nmax_phases = 1\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = 'echo ok'\n",
        ),
        "workflow file",
    );
    let path = path.to_str().unwrap_or_default();
    let patch = fixture
        .ok(&["start", path, "check", "--name", "check"])
        .trim()
        .to_string();
    eventually("it finishes", || {
        (row_of(&mut fixture.host(), &patch)["status"] == "finished").then_some(())
    });
    let mut host = fixture.main_conductor();

    let refused = host.tool_result(
        "follow_up",
        json!({"patch": patch, "workflow": "check", "text": ""}),
    );

    let text = error_text(&refused);
    assert!(text.contains("only a person"), "{text}");
    let theirs = format!("patchbay answer {patch} followup");
    assert!(text.contains(&theirs), "{text}");
}

#[test]
fn only_a_host_that_may_confirm_is_told_to() {
    let fixture = Fixture::new();
    fixture.start_running("check", "echo x > unfinished.txt");
    an_ask_opens(&fixture);
    let close = json!({"patch": "check", "resolution": "dropped", "cleanup": "delete"});

    let main = error_text(&fixture.main_conductor().tool_result("close", close.clone()));
    let host = error_text(&fixture.host().tool_result("close", close));

    assert!(!main.contains("confirm"), "{main}");
    assert!(main.contains("the person"), "{main}");
    assert!(main.contains("`keep`"), "{main}");
    assert!(host.contains("`confirm`: true"), "{host}");
    assert!(!host.contains("Conductor"), "{host}");
}

#[test]
fn the_main_conductor_is_told_renaming_is_the_persons() {
    let fixture = Fixture::new();
    let mut host = fixture.main_conductor();

    let text = error_text(&host.tool_result("title", json!({"title": "Other words"})));

    assert!(text.contains("the person"), "{text}");
    assert!(!text.contains("patchbay rename"), "{text}");
}

#[test]
fn qa_mcp_in_the_main_conductor_closes_a_patch_paused_at_its_ask() {
    let fixture = Fixture::new();
    let mut host = fixture.main_conductor();

    let by_tool = fixture.waiting("one");
    done(&host.tool_result("pause", json!({"patch": by_tool})));
    done(&host.tool_result(
        "close",
        json!({"patch": by_tool, "resolution": "done", "cleanup": "keep"}),
    ));

    let by_answer = fixture.waiting("two");
    let ask = open_asks_of(&mut host, &by_answer).remove(0);
    done(&host.tool_result("pause", json!({"patch": by_answer})));
    done(&host.tool_result("answer", json!({"ask": ask, "line": "close done keep"})));

    let (list, _) = host.tool("patches", json!({"all": true}));
    for patch in [by_tool, by_answer] {
        let row = list["patches"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["id"] == patch.as_str());
        assert_eq!(row.map(|row| &row["status"]), Some(&json!("closed")));
    }
}

#[test]
fn qa_the_main_conductors_follow_up_on_a_paused_patch_leads_to_resume() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut host = fixture.main_conductor();
    let ask = open_asks_of(&mut host, &patch).remove(0);
    done(&host.tool_result("pause", json!({"patch": patch})));

    let hint = error_text(&host.tool_result("follow_up", json!({"patch": patch, "text": "more"})));
    let answer = host.tool_result("answer", json!({"ask": ask, "line": "followup -- more"}));

    // Whatever it tries, one of the two says what to do first.
    let refused = error_text(&answer);
    assert!(
        hint.contains("resume") || refused.contains("resume"),
        "follow_up: {hint}\nanswer: {refused}"
    );
}

#[test]
fn qa_the_main_conductors_follow_up_with_nothing_to_answer_names_no_command() {
    let fixture = Fixture::new();
    let mut host = fixture.main_conductor();
    let patch = fixture.start_running("busy", "sleep 30");
    done(&host.tool_result("pause", json!({"patch": patch})));

    let text = error_text(&host.tool_result("follow_up", json!({"patch": patch, "text": "more"})));

    assert!(!text.contains("patchbay answer"), "{text}");
    assert!(!text.contains("`answer`"), "{text}");
}

/// The row of `patch` once it has `status`.
fn until_status(host: &mut Host, patch: &str, status: &str) {
    eventually(status, || {
        (row_of(host, patch)["status"] == status).then_some(())
    });
}

#[test]
fn the_main_conductor_is_told_to_resume_a_patch_paused_at_its_ask() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut host = fixture.main_conductor();
    let ask = open_asks_of(&mut host, &patch).remove(0);
    done(&host.tool_result("pause", json!({"patch": patch})));

    for (tool, arguments) in [
        ("answer", json!({"ask": ask, "line": "continue"})),
        ("continue", json!({"patch": patch, "text": "more"})),
        ("follow_up", json!({"patch": patch, "text": "more"})),
    ] {
        let text = error_text(&host.tool_result(tool, arguments));
        assert!(text.contains("paused"), "{tool}: {text}");
        assert!(text.contains("`resume`"), "{tool}: {text}");
        assert!(!text.contains("`answer`"), "{tool}: {text}");
    }

    done(&host.tool_result("resume", json!({"patch": patch})));
    done(&host.tool_result("answer", json!({"ask": ask, "line": "continue"})));
}

#[test]
fn the_main_conductor_is_told_to_resume_a_finished_patch_that_is_paused() {
    let fixture = Fixture::finishing();
    let patch = finished(&mut fixture.host());
    let mut host = fixture.main_conductor();
    done(&host.tool_result("pause", json!({"patch": patch})));
    until_status(&mut host, &patch, "paused");

    for tool in ["continue", "follow_up"] {
        let text = error_text(&host.tool_result(tool, json!({"patch": patch, "text": "more"})));
        assert!(text.contains("paused"), "{tool}: {text}");
        assert!(text.contains("`resume`"), "{tool}: {text}");
        assert!(!text.contains("hasn't finished"), "{tool}: {text}");
    }

    done(&host.tool_result("resume", json!({"patch": patch})));
    until_status(&mut host, &patch, "finished");
    done(&host.tool_result("continue", json!({"patch": patch, "text": "more"})));
}

#[test]
fn the_main_conductor_is_told_a_patch_paused_mid_run_takes_a_message_once_finished() {
    let fixture = Fixture::new();
    let mut host = fixture.main_conductor();
    let patch = fixture.start_running("busy", "sleep 30");
    done(&host.tool_result("pause", json!({"patch": patch})));
    until_status(&mut host, &patch, "paused");

    for tool in ["continue", "follow_up"] {
        let text = error_text(&host.tool_result(tool, json!({"patch": patch, "text": "more"})));
        assert!(text.contains("paused"), "{tool}: {text}");
        assert!(text.contains("`resume`"), "{tool}: {text}");
        assert!(
            text.contains("once its phase has finished"),
            "{tool}: {text}"
        );
    }
}

#[test]
fn a_refused_close_of_a_paused_patch_is_not_told_to_resume() {
    let fixture = Fixture::new();
    fixture.start_running("check", "echo x > unfinished.txt");
    an_ask_opens(&fixture);
    let mut host = fixture.main_conductor();
    let ask = open_asks(&mut host).remove(0);
    done(&host.tool_result("pause", json!({"patch": "check"})));

    let refused = host.tool_result(
        "answer",
        json!({"ask": ask, "line": "close dropped delete"}),
    );

    let text = error_text(&refused);
    assert!(text.contains("unfinished.txt"), "{text}");
    assert!(!text.contains("resume"), "{text}");
}

#[test]
fn the_main_conductors_continue_on_a_waiting_patch_is_pointed_at_answer() {
    let fixture = Fixture::new();
    // A session, which takes text. The first `claude` to start fails, so the
    // patch goes before the main Conductor.
    let mut person = fixture.host();
    let (started, _) = person.tool("start", json!({"brief": "add a --json flag"}));
    let patch = started["patch"].as_str().unwrap_or_default().to_string();
    let ask = eventually("its ask opens", || {
        open_asks_of(&mut person, &patch).into_iter().next()
    });
    let mut host = fixture.main_conductor();

    let text = error_text(&host.tool_result("continue", json!({"patch": patch, "text": "more"})));

    assert!(text.contains("`answer`"), "{text}");
    assert!(text.contains(&ask), "{text}");
    // The line it spells out works, and the agent reads only the text.
    let spelled = text
        .split('`')
        .find(|part| part.starts_with("continue"))
        .unwrap_or_default();
    let line = spelled.replace("<text>", "more");
    done(&host.tool_result("answer", json!({"ask": ask, "line": line})));
    let log = or_panic(
        fs::read_to_string(fixture.home.join("patches").join(&patch).join("log.jsonl")),
        "log.jsonl",
    );
    let answered = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["type"] == "Answered")
        .unwrap_or_default();
    assert_eq!(answered["action"]["kind"], "continue", "{answered}");
    assert_eq!(answered["text"], "more", "{answered}");
}

#[test]
fn qa_the_main_conductors_continue_line_keeps_any_text_whole() {
    for sent in ["first line\n\n- second", "-- more", "continue the work"] {
        let fixture = Fixture::new();
        let mut person = fixture.host();
        let (started, _) = person.tool("start", json!({"brief": "add a --json flag"}));
        let patch = started["patch"].as_str().unwrap_or_default().to_string();
        let ask = eventually("its ask opens", || {
            open_asks_of(&mut person, &patch).into_iter().next()
        });
        let mut host = fixture.main_conductor();

        let line = format!("continue {sent}");
        done(&host.tool_result("answer", json!({"ask": ask, "line": line})));

        let log = or_panic(
            fs::read_to_string(fixture.home.join("patches").join(&patch).join("log.jsonl")),
            "log.jsonl",
        );
        let answered = log
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|event| event["type"] == "Answered")
            .unwrap_or_default();
        assert_eq!(answered["text"], sent, "{answered}");
    }
}

#[test]
fn qa_only_the_main_conductor_is_told_to_resume_or_answer() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut person = fixture.host();
    let mut own = fixture.conductor(&patch);
    let ask = open_asks_of(&mut person, &patch).remove(0);

    for paused in [false, true] {
        if paused {
            done(&person.tool_result("pause", json!({"patch": patch})));
        }
        for host in [&mut person, &mut own] {
            for tool in ["continue", "follow_up"] {
                let text =
                    error_text(&host.tool_result(tool, json!({"patch": patch, "text": "more"})));
                assert!(!text.contains("`resume`"), "{tool}, {paused}: {text}");
                assert!(!text.contains("`answer` tool"), "{tool}, {paused}: {text}");
            }
        }
    }
    let text = error_text(&own.tool_result("answer", json!({"ask": ask, "line": "continue"})));
    assert!(text.contains("paused"), "{text}");
    assert!(!text.contains("`resume`"), "{text}");
}

#[test]
fn qa_the_main_conductors_message_to_a_closed_patch_is_not_told_to_resume_or_answer() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut host = fixture.main_conductor();
    // Paused, then closed: closed wins over paused.
    done(&host.tool_result("pause", json!({"patch": patch})));
    done(&host.tool_result(
        "close",
        json!({"patch": patch, "resolution": "done", "cleanup": "keep"}),
    ));

    for tool in ["continue", "follow_up"] {
        let text = error_text(&host.tool_result(tool, json!({"patch": patch, "text": "more"})));
        assert!(!text.contains("`resume`"), "{tool}: {text}");
        assert!(!text.contains("`answer`"), "{tool}: {text}");
        assert!(!text.contains("patchbay answer"), "{tool}: {text}");
    }
}

#[test]
fn qa_the_main_conductor_carries_on_a_waiting_shell_step_by_the_refusals_alone() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut host = fixture.main_conductor();
    let ask = open_asks_of(&mut host, &patch).remove(0);

    let hint = error_text(&host.tool_result("continue", json!({"patch": patch, "text": "more"})));
    assert!(hint.contains(&ask), "{hint}");
    let refused =
        error_text(&host.tool_result("answer", json!({"ask": ask, "line": "continue more"})));
    assert!(refused.contains("takes no text"), "{refused}");
    // The refused answer left the ask open.
    assert_eq!(open_asks_of(&mut host, &patch), std::slice::from_ref(&ask));
    done(&host.tool_result("answer", json!({"ask": ask, "line": "continue"})));
}

// What #527 leaves open to attack.

impl Fixture {
    /// [`Self::conductor`], run in `patch`'s worktree as `claude` runs it.
    fn conductor_in_its_workdir(&self, patch: &str) -> Host {
        let workdir = row_of(&mut self.host(), patch)["workdir"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert_ne!(std::path::Path::new(&workdir), self.repo);
        let token = or_panic(
            fs::read_to_string(self.root.join(format!("token-{patch}"))),
            "the Conductor's token",
        );
        let socket = self.home.join("patchbayd.sock");
        let mut command = self.command(&["mcp"]);
        command
            .current_dir(workdir)
            .env("PATCHBAY_CONDUCTOR", patch)
            .env("PATCHBAY_TOKEN", token)
            .env("PATCHBAY_SOCKET", socket);
        Self::host_of(command)
    }
}

/// The patch a `start` answered with.
fn started(result: &Value) -> String {
    done(result);
    result["structuredContent"]["patch"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// The workflow is looked up in the patch's repo too: `check.toml` is only in
/// the main checkout, uncommitted.
#[test]
fn qa_from_its_worktree_a_conductor_starts_a_workflow_of_the_patchs_repo() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    drop(fixture.conductor(&patch));
    let mut host = fixture.conductor_in_its_workdir(&patch);

    let child = started(&host.tool_result(
        "start",
        json!({"brief": "add a flag", "workflow": "check", "name": "second"}),
    ));

    assert_eq!(
        row_of(&mut host, &child)["repo"],
        row_of(&mut host, &patch)["repo"],
    );
}

#[test]
fn qa_a_conductors_bad_start_says_why_and_starts_nothing() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let mut host = fixture.conductor(&patch);

    let unknown = host.tool_result("start", json!({"brief": "x", "workflow": "nope"}));
    let gone = host.tool_result("start", json!({"brief": "x", "repo": "/no/such/repo"}));
    let no_brief = host.tool_result("start", json!({}));

    let text = error_text(&unknown);
    assert!(text.contains("nope") && text.contains("check"), "{text}");
    assert!(error_text(&gone).contains("/no/such/repo"), "{gone}");
    assert!(error_text(&no_brief).contains("brief"), "{no_brief}");
    let (list, _) = host.tool("patches", json!({"all": true}));
    assert_eq!(list["patches"].as_array().map(Vec::len), Some(1), "{list}");
}

#[test]
fn qa_a_started_patchs_conductor_is_told_why_it_starts_none() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    let child = started(&fixture.conductor(&patch).tool_result(
        "start",
        json!({"brief": "add a flag", "workflow": "check", "name": "second"}),
    ));

    let refused = fixture
        .conductor(&child)
        .tool_result("start", json!({"brief": "another"}));

    let text = error_text(&refused);
    assert!(text.contains("tell the person"), "{text}");
}

/// A Conductor may name its own workdir as the repo: the workflow is then
/// still one of the patch's repo.
#[test]
fn qa_a_conductor_naming_its_worktree_starts_a_workflow_of_the_patchs_repo() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    drop(fixture.conductor(&patch));
    let mut host = fixture.conductor_in_its_workdir(&patch);

    let child = started(&host.tool_result(
        "start",
        json!({"brief": "add a flag", "workflow": "check", "name": "second", "repo": "."}),
    ));

    assert_eq!(
        row_of(&mut host, &child)["repo"],
        row_of(&mut host, &patch)["repo"],
    );
}

/// A workflow the parent's branch changed is not the repo's: the new patch
/// runs the repo's, whichever folder of the worktree names it.
#[test]
fn a_conductors_start_from_a_folder_of_its_worktree_ignores_the_branchs_workflow() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    drop(fixture.conductor(&patch));
    let mut host = fixture.conductor_in_its_workdir(&patch);
    let workdir = workdir_of(&mut host, &patch);
    let workflows = workdir.join(".patchbay/workflows");
    or_panic(fs::create_dir_all(&workflows), "the branch's workflows");
    or_panic(
        fs::write(workflows.join("check.toml"), "not a workflow"),
        "the branch's workflow",
    );

    let child = started(&host.tool_result(
        "start",
        json!({"brief": "add a flag", "workflow": "check", "name": "second", "repo": ".patchbay"}),
    ));

    assert_eq!(
        row_of(&mut host, &child)["repo"],
        row_of(&mut host, &patch)["repo"],
    );
}

/// Another repo inside the worktree is that repo, not the patch's.
#[test]
fn a_conductors_start_on_a_repo_inside_its_worktree_is_of_that_repo() {
    let fixture = Fixture::new();
    let patch = fixture.waiting("check");
    drop(fixture.conductor(&patch));
    let mut host = fixture.conductor_in_its_workdir(&patch);
    let inner = workdir_of(&mut host, &patch).join("inner");
    or_panic(
        fs::create_dir_all(inner.join(".patchbay/workflows")),
        "its workflows",
    );
    git(&inner, &["init", "-q", "-b", "main"]);
    git(&inner, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let check = fixture.repo.join(".patchbay/workflows/check.toml");
    or_panic(
        fs::copy(check, inner.join(".patchbay/workflows/own.toml")),
        "its workflow",
    );

    let child = started(&host.tool_result(
        "start",
        json!({"brief": "add a flag", "workflow": "own", "name": "second", "repo": "inner"}),
    ));

    let inner = or_panic(inner.canonicalize(), "its path");
    assert_eq!(row_of(&mut host, &child)["repo"].as_str(), inner.to_str(),);
}

/// Where `patch` works.
fn workdir_of(host: &mut Host, patch: &str) -> std::path::PathBuf {
    let row = row_of(host, patch);
    std::path::PathBuf::from(row["workdir"].as_str().unwrap_or_default())
}
