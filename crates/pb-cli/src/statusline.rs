//! `patchbay statusline`: the number of open asks for Claude Code's status
//! line, so a session shows when a patch needs the owner (D47).

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use pb_client::{Client, data_dir};
use pb_proto::{AskList, HarnessId, Method, RunHookParams, RunHookResult};
use serde_json::Value;

/// The line to print: ours, then the user's own statusline's when asked.
/// `stdin` is what Claude Code piped in; the user's command gets it too.
pub fn line(then_user: bool, stdin: &str) -> String {
    let forwarded = forward_to_run(stdin);
    let line = line_of(then_user, stdin);
    // The forward runs beside the line and never holds it for long.
    let _ = forwarded.recv_timeout(FORWARD_PATIENCE);
    line
}

fn line_of(then_user: bool, stdin: &str) -> String {
    let ours = open_asks().map(asks_text).unwrap_or_default();
    if !then_user {
        return ours;
    }
    let theirs = user_command()
        .and_then(|command| run_user_command(&command, stdin))
        .unwrap_or_default();
    match (ours.is_empty(), theirs.is_empty()) {
        (_, true) => ours,
        (true, false) => theirs,
        (false, false) => format!("{ours} · {theirs}"),
    }
}

/// How long a forward may delay the line.
const FORWARD_PATIENCE: Duration = Duration::from_millis(500);

/// A session of a Patchbay run (it has `PATCHBAY_TOKEN`) tells the daemon what
/// the statusline was given, which says what the session cost so far
/// (`run.hook` with event `statusline`). A person's own session has no token
/// and sends nothing. The receiver hears when it is done.
fn forward_to_run(stdin: &str) -> mpsc::Receiver<()> {
    let (done, forwarded) = mpsc::channel();
    let (Ok(socket), Ok(token)) = (env::var("PATCHBAY_SOCKET"), env::var("PATCHBAY_TOKEN")) else {
        return forwarded;
    };
    let Ok(payload) = serde_json::from_str::<Value>(stdin) else {
        return forwarded;
    };
    thread::spawn(move || {
        if let Ok(mut client) =
            Client::connect_to_as_worker(&PathBuf::from(socket), "patchbay-statusline", &token)
        {
            let params = RunHookParams::new(HarnessId::ClaudeCode, "statusline", payload);
            let _ = client.call::<RunHookResult>(Method::RunHook(params));
        }
        let _ = done.send(());
    });
    forwarded
}

/// `◆ 2 asks`; nothing when none is open.
fn asks_text(count: usize) -> String {
    match count {
        0 => String::new(),
        1 => "◆ 1 ask".to_string(),
        n => format!("◆ {n} asks"),
    }
}

/// The open asks, or `None` when no daemon listens: a statusline redraws all
/// the time and never starts one.
fn open_asks() -> Option<usize> {
    let socket = data_dir().ok()?.join("patchbayd.sock");
    let mut client = Client::connect_to(&socket, "patchbay-statusline").ok()?;
    let asks: AskList = client.call(Method::AskList).ok()?;
    Some(asks.asks.len())
}

/// The `statusLine.command` of the user's settings: the project's local, the
/// project's, then the user's own, as Claude Code picks.
fn user_command() -> Option<String> {
    let mut files = Vec::new();
    if let Ok(dir) = env::current_dir() {
        files.push(dir.join(".claude/settings.local.json"));
        files.push(dir.join(".claude/settings.json"));
    }
    if let Some(home) = env::var_os("HOME") {
        files.push(PathBuf::from(home).join(".claude/settings.json"));
    }
    files.iter().find_map(|file| {
        let settings: Value = serde_json::from_str(&fs::read_to_string(file).ok()?).ok()?;
        let command = settings.pointer("/statusLine/command")?.as_str()?;
        // Our own entry, were it in the user's settings, must not call itself.
        (!command.contains("patchbay statusline")).then(|| command.to_string())
    })
}

fn run_user_command(command: &str, stdin: &str) -> Option<String> {
    let mut child = Command::new("sh")
        .args(["-c", command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // A command that ignores its input closes the pipe early: not an error.
    let _ = child.stdin.take()?.write_all(stdin.as_bytes());
    let output = child.wait_with_output().ok()?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// All of standard input; empty when there is none.
pub fn read_stdin() -> String {
    let mut text = String::new();
    let _ = std::io::stdin().read_to_string(&mut text);
    text
}
