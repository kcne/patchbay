//! The Claude Code plugin (#304): `plugin/` in the repo, `just install` putting
//! it in place, and `patchbay statusline` showing open asks.

mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::TempDir;

/// The repo root, two folders above this crate.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn json(path: &Path) -> Value {
    let text = or_panic(fs::read_to_string(path), "plugin file");
    or_panic(serde_json::from_str(&text), "plugin json")
}

#[test]
fn the_plugin_manifest_names_the_mcp_server_and_command() {
    let plugin = repo_root().join("plugin");

    let manifest = json(&plugin.join(".claude-plugin/plugin.json"));
    let mcp = json(&plugin.join(".mcp.json"));
    let start = fs::read_to_string(plugin.join("commands/start.md")).unwrap_or_default();

    assert_eq!(manifest["name"], "patchbay");
    let server = &mcp["mcpServers"]["patchbay"];
    assert_eq!(server["command"], "patchbay");
    assert_eq!(server["args"], serde_json::json!(["mcp"]));
    // The command starts a patch through the server and needs no prompt for
    // the read tools or the answer.
    assert!(start.starts_with("---\n"), "front matter: {start}");
    for tool in ["patches", "patch", "asks", "handoff", "start", "answer"] {
        let allowed = format!("mcp__plugin_patchbay_patchbay__{tool}");
        assert!(start.contains(&allowed), "{allowed} not pre-allowed");
    }
    assert!(start.contains("$ARGUMENTS"));
}

#[test]
fn just_install_puts_the_plugin_in_place() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");

    let output = Command::new("just")
        .args(["--justfile"])
        .arg(repo_root().join("justfile"))
        .arg("install-plugin")
        .env("PATCHBAY_HOME", tmp.path())
        // A test never shows a real notification.
        .env("PATCHBAY_NOTIFY", "0")
        .output();

    let output = or_panic(output, "just did not run");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The owner gets what a plugin can't ship: the statusline, kept beside
    // their own, and the tools allowed outside `/patchbay:start`.
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("patchbay statusline --then-user"), "{said}");
    assert!(said.contains(".claude/settings.local.json"), "{said}");
    for tool in ["patches", "patch", "asks", "handoff", "answer"] {
        let allowed = format!("\"mcp__plugin_patchbay_patchbay__{tool}\"");
        assert!(said.contains(&allowed), "{allowed} not offered: {said}");
    }
    let put = tmp.path().join("plugin");
    assert_eq!(
        json(&put.join(".claude-plugin/plugin.json")),
        json(&repo_root().join("plugin/.claude-plugin/plugin.json"))
    );
    assert!(put.join(".mcp.json").is_file());
    assert!(put.join("commands/start.md").is_file());
    // `just install` runs it.
    let justfile = fs::read_to_string(repo_root().join("justfile")).unwrap_or_default();
    let install = justfile.split("\ninstall:").nth(1).unwrap_or_default();
    let install = install.split("\n\n").next().unwrap_or_default();
    assert!(install.contains("install-plugin"), "{install}");
}

#[test]
fn the_statusline_shows_open_asks() {
    the_daemon_is_built();
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let root = or_panic(tmp.path().canonicalize(), "canonical temp dir");
    let (repo, home) = (root.join("repo"), root.join("home"));
    or_panic(fs::create_dir_all(repo.join(".patchbay/workflows")), "repo");
    or_panic(fs::create_dir(root.join("login")), "login dir");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let flow = repo.join(".patchbay/workflows/check.toml");
    or_panic(
        fs::write(
            &flow,
            "name = \"Check\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"shell\"\ncommand = '''exit 1'''\n",
        ),
        "workflow",
    );
    let login = root.join("login");
    common::stand_in_claude(&login);
    let patchbay = |args: &[&str], stdin: &str| run_patchbay(&repo, &home, &login, args, stdin);
    // No daemon yet: nothing to show, and the statusline starts none.
    assert_eq!(patchbay(&["statusline"], "{}").trim(), "");
    assert!(!home.join("patchbayd.lock").exists());

    patchbay(&["start", flow.to_str().unwrap_or_default(), "check"], "");
    eventually("the patch has an ask", || {
        (!patchbay(&["asks"], "").contains("no open asks")).then_some(())
    });
    let line = patchbay(&["statusline"], "{}");

    assert_eq!(line.trim(), "◆ 1 ask");
    // The user's own statusline follows ours, and gets the same input.
    or_panic(fs::create_dir(repo.join(".claude")), "project settings dir");
    let settings = r#"{"statusLine": {"type": "command", "command": "cat"}}"#;
    or_panic(
        fs::write(repo.join(".claude/settings.json"), settings),
        "settings",
    );
    let line = patchbay(&["statusline", "--then-user"], r#"{"model":"m"}"#);
    assert_eq!(line.trim(), r#"◆ 1 ask · {"model":"m"}"#);
    kill_daemon(&home);
}

#[test]
fn the_statusline_then_runs_the_users_own() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let root = or_panic(tmp.path().canonicalize(), "canonical temp dir");
    let (repo, home, login) = (root.join("repo"), root.join("home"), root.join("login"));
    or_panic(
        fs::create_dir_all(repo.join(".claude")),
        "project settings dir",
    );
    or_panic(
        fs::create_dir_all(login.join(".claude")),
        "user settings dir",
    );
    let statusline = |command: &str| {
        format!(r#"{{"statusLine": {{"type": "command", "command": "{command}"}}}}"#)
    };
    let write =
        |path: PathBuf, command: &str| or_panic(fs::write(path, statusline(command)), "settings");
    let run =
        |stdin: &str| run_patchbay(&repo, &home, &login, &["statusline", "--then-user"], stdin);
    write(login.join(".claude/settings.json"), "echo user");

    // Only the user's own: no daemon, so theirs alone, without a separator.
    assert_eq!(run("{}").trim(), "user");

    // The project's wins over the user's, and gets Claude Code's input.
    write(repo.join(".claude/settings.json"), "cat");
    assert_eq!(run(r#"{"model":"m"}"#).trim(), r#"{"model":"m"}"#);

    // Our own entry, in the project's local settings, is skipped, not run.
    write(
        repo.join(".claude/settings.local.json"),
        "patchbay statusline --then-user",
    );
    assert_eq!(run(r#"{"model":"m"}"#).trim(), r#"{"model":"m"}"#);
    assert!(!home.join("patchbayd.lock").exists());
}

/// `patchbay` in `repo`, with its own data dir and login home, `stdin` piped in.
/// Its `claude` is the one a test puts in `login`.
fn run_patchbay(repo: &Path, home: &Path, login: &Path, args: &[&str], stdin: &str) -> String {
    let claude = login.join("stand-in-claude");
    let mut child = or_panic(
        Command::new(env!("CARGO_BIN_EXE_patchbay"))
            .args(args)
            .current_dir(repo)
            .env("PATCHBAY_HOME", home)
            // A test never shows a real notification.
            .env("PATCHBAY_NOTIFY", "0")
            .env("PATCHBAY_EXIT_WITH", std::process::id().to_string())
            .env("HOME", login)
            .env("SHELL", "/bin/sh")
            .env("PATCHBAY_CLAUDE", claude)
            .env_remove("PATCHBAY_SOCKET")
            .env_remove("PATCHBAY_CONDUCTOR")
            .env_remove("PATCHBAY_MAIN_CONDUCTOR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn(),
        "patchbay did not run",
    );
    let _ = child
        .stdin
        .take()
        .map(|mut pipe| pipe.write_all(stdin.as_bytes()));
    let output = or_panic(child.wait_with_output(), "patchbay output");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn kill_daemon(home: &Path) {
    let lock = fs::read_to_string(home.join("patchbayd.lock")).unwrap_or_default();
    let pid = lock.trim();
    if !pid.is_empty() {
        let _ = Command::new("kill").args(["-KILL", pid]).status();
    }
}

/// `patchbayd` is another package's binary, which `patchbay` looks for beside itself.
fn the_daemon_is_built() {
    let beside = Path::new(env!("CARGO_BIN_EXE_patchbay")).with_file_name("patchbayd");
    assert!(
        beside.is_file(),
        "no {}: build it first with `cargo build -p pb-daemon --bin patchbayd` (`just test-touched` does)",
        beside.display()
    );
}

fn eventually(what: &str, mut check: impl FnMut() -> Option<()>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while check().is_none() {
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
                "user.email=t@t.invisible",
            ])
            .args(args)
            .output(),
        "git did not run",
    );
    assert!(output.status.success(), "git {args:?}");
}
