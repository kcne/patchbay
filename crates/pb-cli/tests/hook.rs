//! `patchbay hook stop|permission-request` (#217): Claude Code's hook payload
//! goes to the daemon as `run.hook`, identified by the run token, and the
//! daemon's reply is printed as-is. Each test runs the real `patchbay` against
//! a small fake daemon on a socket. No failure ever exits 2 (Stop would block).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::thread::{self, JoinHandle};

use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN: &str = "run-token-1";

/// What the fake daemon does with `run.hook`.
enum OnHook {
    /// Answers with this result.
    Reply(Value),
    /// Answers with a JSON-RPC error of this code.
    Refuse(i64),
    /// Reads the request, then closes the connection.
    Hang,
}

/// How the fake daemon answers `initialize`.
enum OnHello {
    Accept,
    Refuse(i64),
    /// An older daemon's own `version_mismatch`.
    Older,
}

/// A temp dir holding the fake daemon's socket (short path: a socket's path is
/// at most 104 bytes on macOS).
struct Daemon {
    _tmp: TempDir,
    socket: PathBuf,
    seen: JoinHandle<Vec<Value>>,
}

fn or_panic<T, E: std::fmt::Display>(result: Result<T, E>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error}"),
    }
}

fn error_line(id: &Value, code: i64) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": format!("refused with {code}")}})
        .to_string()
}

/// Serves one connection; the thread returns the requests it read.
fn daemon(on_hello: OnHello, on_hook: OnHook) -> Daemon {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let socket = tmp.path().join("d.sock");
    let listener = or_panic(UnixListener::bind(&socket), "bind");
    let seen = thread::spawn(move || {
        let mut requests = Vec::new();
        let Ok((stream, _)) = listener.accept() else {
            return requests;
        };
        let mut writer = or_panic(stream.try_clone(), "clone");
        for text in BufReader::new(stream).lines() {
            let Ok(text) = text else { break };
            let request: Value = or_panic(serde_json::from_str(&text), "request json");
            let id = request["id"].clone();
            let answer = match request["method"].as_str() {
                Some("initialize") => match on_hello {
                    OnHello::Accept => json!({"jsonrpc": "2.0", "id": id, "result":
                        {"daemon_version": "0.0.1", "protocol_version": request["params"]["protocol_version"]}})
                    .to_string(),
                    OnHello::Refuse(code) => error_line(&id, code),
                    OnHello::Older => json!({"jsonrpc": "2.0", "id": id, "error": {
                        "code": -32004, "message": "refused",
                        "data": {"name": "version_mismatch", "daemon": "0.1.0",
                            "client": request["params"]["protocol_version"]}}})
                    .to_string(),
                },
                Some("run.hook") => match &on_hook {
                    OnHook::Reply(result) => {
                        json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
                    }
                    OnHook::Refuse(code) => error_line(&id, *code),
                    OnHook::Hang => {
                        requests.push(request);
                        break;
                    }
                },
                _ => error_line(&id, -32601),
            };
            requests.push(request);
            let _ = writeln!(writer, "{answer}");
        }
        requests
    });
    Daemon {
        _tmp: tmp,
        socket,
        seen,
    }
}

/// Runs `patchbay hook <event>` with `stdin`; the env as a run has it unless left out.
fn hook(event: &str, stdin: &str, socket: Option<&PathBuf>, token: Option<&str>) -> Output {
    let home = or_panic(TempDir::new_in("/tmp"), "home");
    let mut command = Command::new(env!("CARGO_BIN_EXE_patchbay"));
    // A hook never spawns a daemon: point the default place at nothing.
    command
        .args(["hook", event])
        .env("PATCHBAY_HOME", home.path())
        // A test never shows a real notification.
        .env("PATCHBAY_NOTIFY", "0")
        .env_remove("PATCHBAY_SOCKET")
        .env_remove("PATCHBAY_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(socket) = socket {
        command.env("PATCHBAY_SOCKET", socket);
    }
    if let Some(token) = token {
        command.env("PATCHBAY_TOKEN", token);
    }
    let mut child = or_panic(command.spawn(), "spawn patchbay");
    if let Some(mut pipe) = child.stdin.take() {
        let _ = pipe.write_all(stdin.as_bytes());
    }
    or_panic(child.wait_with_output(), "wait")
}

fn stop_payload() -> Value {
    json!({"hook_event_name": "Stop", "session_id": "s1", "stop_hook_active": false,
           "transcript_path": "/tmp/t.jsonl", "extra": {"kept": [1, 2, null]}})
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn nothing_listens() -> (TempDir, PathBuf) {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let socket = tmp.path().join("none.sock");
    (tmp, socket)
}

#[test]
fn hook_stop_prints_the_daemons_block() {
    let reply = json!({"decision": "block", "reason": "write the handoff first"});
    let daemon = daemon(OnHello::Accept, OnHook::Reply(json!({"reply": reply})));

    let out = hook(
        "stop",
        &stop_payload().to_string(),
        Some(&daemon.socket),
        Some(TOKEN),
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let printed: Value = or_panic(serde_json::from_slice(&out.stdout), "stdout json");
    assert_eq!(printed, reply);
}

#[test]
fn hook_stop_allows_when_the_daemon_is_unreachable() {
    let (_keep, socket) = nothing_listens();

    let out = hook(
        "stop",
        &stop_payload().to_string(),
        Some(&socket),
        Some(TOKEN),
    );

    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    let stderr = text(&out.stderr);
    assert_eq!(stderr.lines().count(), 1, "one warning: {stderr}");
}

#[test]
fn hook_permission_request_prints_the_daemons_decision() {
    let reply = json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest",
        "decision": {"behavior": "allow"}}});
    let daemon = daemon(OnHello::Accept, OnHook::Reply(json!({"reply": reply})));
    let payload = json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash",
        "tool_input": {"command": "ls"}});

    let out = hook(
        "permission-request",
        &payload.to_string(),
        Some(&daemon.socket),
        Some(TOKEN),
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let printed: Value = or_panic(serde_json::from_slice(&out.stdout), "stdout json");
    assert_eq!(printed, reply);
}

#[test]
fn hook_permission_request_prints_nothing_when_the_daemon_is_unreachable() {
    let (_keep, socket) = nothing_listens();

    let out = hook("permission-request", "{}", Some(&socket), Some(TOKEN));

    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    let stderr = text(&out.stderr);
    assert_eq!(stderr.lines().count(), 1, "one warning: {stderr}");
}

#[test]
fn the_question_hook_without_a_daemon_lets_claude_ask() {
    let (_keep, socket) = nothing_listens();
    let payload = json!({"hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion",
        "tool_input": {"questions": []}});

    let out = hook("question", &payload.to_string(), Some(&socket), Some(TOKEN));

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
}

#[test]
fn the_tool_hooks_reach_the_daemon_by_name() {
    for name in ["question", "post-tool-use", "post-tool-use-failure"] {
        let daemon = daemon(OnHello::Accept, OnHook::Reply(json!({})));

        let out = hook(name, "{}", Some(&daemon.socket), Some(TOKEN));

        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
        let requests = or_panic(daemon.seen.join().map_err(|_| "panicked"), "daemon");
        assert_eq!(requests[1]["params"]["event"], name);
    }
}

#[test]
fn hook_without_patchbay_socket_is_a_usage_error() {
    let out = hook("stop", "{}", None, Some(TOKEN));

    assert_eq!(out.status.code(), Some(1), "never 2");
    assert!(out.stdout.is_empty());
    assert!(text(&out.stderr).contains("PATCHBAY_SOCKET"));
}

#[test]
fn hook_without_patchbay_token_is_a_usage_error() {
    let (_keep, socket) = nothing_listens();

    let out = hook("stop", "{}", Some(&socket), None);

    assert_eq!(out.status.code(), Some(1), "never 2");
    assert!(out.stdout.is_empty());
    assert!(text(&out.stderr).contains("PATCHBAY_TOKEN"));
}

#[test]
fn hook_sends_the_run_token_in_initialize() {
    let daemon = daemon(OnHello::Accept, OnHook::Reply(json!({})));
    let payload = stop_payload();

    let out = hook(
        "stop",
        &payload.to_string(),
        Some(&daemon.socket),
        Some(TOKEN),
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "no reply, nothing printed");
    let seen = or_panic(daemon.seen.join().map_err(|_| "daemon thread"), "join");
    assert_eq!(seen[0]["method"], "initialize");
    assert_eq!(seen[0]["params"]["token"], TOKEN);
    assert_eq!(seen[1]["method"], "run.hook");
    assert_eq!(seen[1]["params"]["harness"], "claude-code");
    assert_eq!(seen[1]["params"]["event"], "stop");
    assert_eq!(seen[1]["params"]["payload"], payload);
}

#[test]
fn a_refused_hook_exits_1_never_2() {
    // version_mismatch, invalid_params, method_not_found on initialize and on run.hook.
    for code in [-32004, -32602, -32601] {
        let refused_hello = daemon(OnHello::Refuse(code), OnHook::Reply(json!({})));
        let out = hook("stop", "{}", Some(&refused_hello.socket), Some(TOKEN));
        assert_eq!(out.status.code(), Some(1), "initialize {code}");
        assert!(out.stdout.is_empty());
        assert!(
            text(&out.stderr).contains("refused"),
            "{}",
            text(&out.stderr)
        );

        let refused_hook = daemon(OnHello::Accept, OnHook::Refuse(code));
        let out = hook("stop", "{}", Some(&refused_hook.socket), Some(TOKEN));
        assert_eq!(out.status.code(), Some(1), "run.hook {code}");
        assert!(out.stdout.is_empty());
        assert!(
            text(&out.stderr).contains("refused"),
            "{}",
            text(&out.stderr)
        );
    }
}

#[test]
fn an_older_daemon_is_a_hook_error_that_says_to_restart_it() {
    let daemon = daemon(OnHello::Older, OnHook::Reply(json!({})));

    let out = hook("stop", "{}", Some(&daemon.socket), Some(TOKEN));

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty());
    assert!(
        text(&out.stderr).contains("patchbay daemon restart"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_connection_closed_mid_wait_prints_nothing() {
    let daemon = daemon(OnHello::Accept, OnHook::Hang);

    let out = hook("stop", "{}", Some(&daemon.socket), Some(TOKEN));

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty());
    let seen = or_panic(daemon.seen.join().map_err(|_| "daemon thread"), "join");
    let hooks = seen.iter().filter(|r| r["method"] == "run.hook").count();
    assert_eq!(hooks, 1, "no resend");
}

#[test]
fn hook_wake_exits_2_with_the_note_on_stderr() {
    let note = "[patchbay] phase 1 finished";
    let daemon = daemon(OnHello::Accept, OnHook::Reply(json!({"reply": note})));

    let out = hook("wake", "{}", Some(&daemon.socket), Some(TOKEN));

    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr).trim_end(), note);
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    let requests = or_panic(daemon.seen.join().map_err(|_| "panicked"), "the daemon");
    assert_eq!(requests[1]["params"]["event"], "wake", "{requests:?}");
}

#[test]
fn hook_wake_that_is_let_go_says_nothing() {
    let daemon = daemon(OnHello::Accept, OnHook::Reply(json!({})));

    let out = hook("wake", "{}", Some(&daemon.socket), Some(TOKEN));

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
}

/// Exit 2 wakes the Conductor: a daemon that goes away is no reason to.
#[test]
fn hook_wake_whose_daemon_goes_away_never_wakes() {
    let daemon = daemon(OnHello::Accept, OnHook::Hang);

    let out = hook("wake", "{}", Some(&daemon.socket), Some(TOKEN));

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

/// Runs `patchbay statusline --then-user` in a project whose own statusline
/// prints `mine`, with `stdin`; the run's env as given.
fn statusline(stdin: &str, socket: Option<&PathBuf>, token: Option<&str>) -> Output {
    let home = or_panic(TempDir::new_in("/tmp"), "home");
    let project = or_panic(TempDir::new_in("/tmp"), "project");
    or_panic(std::fs::create_dir(project.path().join(".claude")), "dir");
    or_panic(
        std::fs::write(
            project.path().join(".claude/settings.json"),
            r#"{"statusLine": {"type": "command", "command": "echo mine"}}"#,
        ),
        "settings",
    );
    let mut command = Command::new(env!("CARGO_BIN_EXE_patchbay"));
    // The asks come from the home's daemon, which isn't there; the forward
    // goes to the run's socket.
    command
        .args(["statusline", "--then-user"])
        .current_dir(project.path())
        .env("PATCHBAY_HOME", home.path())
        // A test never shows a real notification.
        .env("PATCHBAY_NOTIFY", "0")
        .env_remove("PATCHBAY_SOCKET")
        .env_remove("PATCHBAY_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(socket) = socket {
        command.env("PATCHBAY_SOCKET", socket);
    }
    if let Some(token) = token {
        command.env("PATCHBAY_TOKEN", token);
    }
    let mut child = or_panic(command.spawn(), "spawn patchbay");
    if let Some(mut pipe) = child.stdin.take() {
        let _ = pipe.write_all(stdin.as_bytes());
    }
    or_panic(child.wait_with_output(), "wait")
}

/// What the fake daemon saw once the run is over: a connection of our own
/// ends its wait for one that never came.
fn seen_after(daemon: Daemon) -> Vec<Value> {
    drop(std::os::unix::net::UnixStream::connect(&daemon.socket));
    or_panic(daemon.seen.join().map_err(|_| "daemon thread"), "join")
}

#[test]
fn statusline_forwards_the_sessions_cost() {
    let payload = json!({"session_id": "s1", "transcript_path": "/tmp/t.jsonl",
                         "cost": {"total_cost_usd": 0.42}});
    let daemon = daemon(OnHello::Accept, OnHook::Reply(json!({})));

    let out = statusline(&payload.to_string(), Some(&daemon.socket), Some(TOKEN));

    // Its line is printed as ever.
    assert_eq!(text(&out.stdout).trim(), "mine");
    let seen = seen_after(daemon);
    assert_eq!(seen[0]["params"]["token"], TOKEN);
    assert_eq!(seen[1]["method"], "run.hook");
    assert_eq!(seen[1]["params"]["event"], "statusline");
    assert_eq!(seen[1]["params"]["payload"], payload);
}

#[test]
fn statusline_without_a_run_token_sends_nothing() {
    let daemon = daemon(OnHello::Accept, OnHook::Reply(json!({})));

    let out = statusline("{}", Some(&daemon.socket), None);

    assert_eq!(text(&out.stdout).trim(), "mine");
    assert!(seen_after(daemon).is_empty());
}

#[test]
fn a_session_end_hook_goes_to_the_daemon_as_run_hook() {
    let daemon = daemon(OnHello::Accept, OnHook::Reply(json!({})));
    let payload = json!({"hook_event_name": "SessionEnd", "reason": "other"});

    let out = hook(
        "session-end",
        &payload.to_string(),
        Some(&daemon.socket),
        Some(TOKEN),
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let seen = seen_after(daemon);
    assert_eq!(seen[1]["params"]["event"], "session-end");
    assert_eq!(seen[1]["params"]["payload"], payload);
}

/// A turn typed into the Conductor starts with this hook (D53).
#[test]
fn a_user_prompt_submit_hook_goes_to_the_daemon_as_run_hook() {
    let daemon = daemon(OnHello::Accept, OnHook::Reply(json!({"reply": null})));
    let payload = json!({"hook_event_name": "UserPromptSubmit", "session_id": "s1",
                         "prompt": "now the docs"});

    let output = hook(
        "user-prompt-submit",
        &payload.to_string(),
        Some(&daemon.socket),
        Some(TOKEN),
    );

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "", "it must add nothing to the turn");
    let seen = seen_after(daemon);
    assert_eq!(seen[1]["method"], "run.hook");
    assert_eq!(seen[1]["params"]["event"], "user-prompt-submit");
    assert_eq!(seen[1]["params"]["payload"], payload);
}

/// A run's typed comments count once this hook tells of them (#510): they
/// arrive whole, and a daemon that is away never holds them back.
#[test]
fn a_runs_message_is_passed_on_whole_and_never_held_back() {
    let comments = "/usr/local is the wrong folder\n\n- rename \"X\"\n- čuvaj ćirilicu: Ж";
    let payload = json!({"hook_event_name": "UserPromptSubmit", "session_id": "s1",
                         "prompt": comments});
    let submit = |socket: &PathBuf| {
        let stdin = payload.to_string();
        hook("user-prompt-submit", &stdin, Some(socket), Some(TOKEN))
    };

    let daemon = daemon(OnHello::Accept, OnHook::Reply(json!({"reply": null})));
    let heard = submit(&daemon.socket);
    assert_eq!(heard.status.code(), Some(0), "{}", text(&heard.stderr));
    let seen = seen_after(daemon);
    assert_eq!(seen[1]["params"]["payload"]["prompt"], comments);

    let (_tmp, away) = nothing_listens();
    let unheard = submit(&away);
    assert_eq!(
        unheard.status.code(),
        Some(0),
        "claude takes it all the same"
    );
    assert_eq!(text(&unheard.stdout), "");
}

/// An API error ended the Conductor's turn (#450).
#[test]
fn a_stop_failure_hook_goes_to_the_daemon_as_run_hook() {
    let daemon = daemon(OnHello::Accept, OnHook::Reply(json!({"reply": null})));
    let payload = json!({"hook_event_name": "StopFailure", "session_id": "s1",
                         "error": "unknown", "last_assistant_message": "API Error: 400"});

    let output = hook(
        "stop-failure",
        &payload.to_string(),
        Some(&daemon.socket),
        Some(TOKEN),
    );

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let seen = seen_after(daemon);
    assert_eq!(seen[1]["params"]["event"], "stop-failure");
    assert_eq!(seen[1]["params"]["payload"], payload);
}

#[test]
fn the_help_says_a_runs_turn_ends_with_stop_failure_too() {
    let output = or_panic(
        Command::new(env!("CARGO_BIN_EXE_patchbay"))
            .args(["hook", "--help"])
            .output(),
        "patchbay hook --help",
    );

    let help = text(&output.stdout);
    assert!(
        help.contains("a turn of the Conductor's or of a run's"),
        "{help}"
    );
}
