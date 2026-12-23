//! qa (#189): attacks on Ctrl-C, restarted and killed daemons and `patch.resume`,
//! run as `patchbayd serve` on a temp git repo with its own `PATCHBAY_HOME` (#249).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pb_core::{PatchId, PatchStatus};
use pb_proto::{AskKind, code};
use serde_json::Value;

mod common;

use common::{
    Fixture, eventually, of_type, or_panic, script, shell_workflow, types, wait_for_file,
};

/// The file a running step makes.
fn ready(fixture: &Fixture) -> PathBuf {
    fixture.root.join("ready")
}

/// A step that sleeps on its first run, and prints `again` on every later one.
fn sleeps_once(fixture: &Fixture) -> String {
    let marker = fixture.root.join("ran-once");
    let (marker, ready) = (marker.display(), ready(fixture));
    shell_workflow(&format!(
        "if [ -e {marker} ]; then echo again; else touch {marker} {}; sleep 30; fi",
        ready.display()
    ))
}

/// A step that always sleeps.
fn always_sleeps(fixture: &Fixture) -> String {
    shell_workflow(&format!("touch {}; sleep 30", ready(fixture).display()))
}

/// Starts `workflow` and returns once its step has made `ready`.
fn start_sleeping(fixture: &Fixture, workflow: &str) -> PatchId {
    let patch = fixture.open(workflow, "x");
    wait_for_file(&ready(fixture));
    patch
}

/// The text of every handoff written, which holds its step's output.
fn handoffs(log: &[Value]) -> String {
    of_type(log, "HandoffWritten")
        .iter()
        .map(|event| {
            let path = event["path"].as_str().unwrap_or_default();
            or_panic(fs::read_to_string(path), "handoff")
        })
        .collect()
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// A fixture whose login shell is the script `text`, written under its root.
fn with_login_shell(name: &str, text: impl FnOnce(&Path) -> String) -> Fixture {
    let fixture = Fixture::new();
    let shell = fixture.root.join(name);
    script(&shell, &text(&fixture.root));
    let shell = shell.display().to_string();
    fixture.with_env("SHELL", &shell)
}

#[test]
fn qa_ctrl_c_at_an_ask_exits_0_and_records_nothing() {
    let mut fixture = Fixture::new();
    fixture.start(&shell_workflow("echo ran"), "x", &[]);
    assert_eq!(fixture.open_asks()[0].kind, AskKind::Next);
    let before = fixture.log().len();

    fixture.signal("INT");

    assert_eq!(fixture.exit_code(), Some(0));
    assert_eq!(fixture.log().len(), before);
}

#[test]
fn qa_ctrl_c_mid_step_says_how_to_resume() {
    let mut fixture = Fixture::new();
    start_sleeping(&fixture, &always_sleeps(&fixture));

    fixture.signal("INT");

    assert_eq!(fixture.exit_code(), Some(0));
    // The daemon has no terminal to say it on: the next one says it in the
    // patch's ask, which is how the run is carried on.
    fixture.recover();
    assert_eq!(fixture.summary().status, PatchStatus::NeedsYou);
    let asks = fixture.open_asks();
    let why = asks[0].why.clone().unwrap_or_default();
    assert!(why.contains("exited"), "{why}");
}

#[test]
fn qa_sigterm_stops_like_ctrl_c() {
    let mut fixture = Fixture::new();
    start_sleeping(&fixture, &sleeps_once(&fixture));

    fixture.signal("TERM");

    assert_eq!(fixture.exit_code(), Some(0));
    let log = fixture.log();
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    fixture.recover();
    fixture.answer_open("continue\n");
    let text = handoffs(&fixture.log());
    assert!(text.contains("again"), "{text}");
}

#[test]
fn qa_sighup_stops_like_ctrl_c() {
    let mut fixture = Fixture::new();
    start_sleeping(&fixture, &always_sleeps(&fixture));

    fixture.signal("HUP");

    assert_eq!(fixture.exit_code(), Some(0));
    let log = fixture.log();
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    assert!(of_type(&log, "RunExited").is_empty(), "{:?}", types(&log));
}

#[test]
fn qa_second_signal_kills_the_step_now() {
    // Escalation far off: only the second signal can end the step in time.
    let mut fixture = Fixture::new()
        .with_env("PATCHBAY_TERM_AFTER_MS", "60000")
        .with_env("PATCHBAY_KILL_AFTER_MS", "60000");
    let workflow = shell_workflow(&format!(
        "trap '' INT TERM; touch {}; sleep 30",
        ready(&fixture).display()
    ));
    start_sleeping(&fixture, &workflow);

    fixture.signal("INT");
    thread::sleep(Duration::from_millis(300));
    fixture.signal("INT");

    assert_eq!(fixture.exit_code_within(Duration::from_secs(5)), Some(0));
    assert!(of_type(&fixture.log(), "RunDone").is_empty());
}

#[test]
fn qa_ctrl_c_stops_the_steps_own_children() {
    let mut fixture = Fixture::new();
    let pid_file = fixture.root.join("child.pid");
    let workflow = shell_workflow(&format!(
        "sleep 30 & echo $! > {}; touch {}; wait",
        pid_file.display(),
        ready(&fixture).display()
    ));
    start_sleeping(&fixture, &workflow);
    let pid = or_panic(fs::read_to_string(&pid_file), "pid file")
        .trim()
        .to_string();
    assert!(alive(&pid));

    fixture.signal("INT");

    assert_eq!(fixture.exit_code(), Some(0));
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(&pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(!alive(&pid), "the step's child {pid} outlived Ctrl-C");
}

#[test]
fn qa_stopping_twice_exits_the_run_twice() {
    let mut fixture = Fixture::new();
    start_sleeping(&fixture, &always_sleeps(&fixture));
    fixture.signal("INT");
    assert_eq!(fixture.exit_code(), Some(0));

    fixture.recover();
    or_panic(fs::remove_file(ready(&fixture)), "remove ready");
    fixture.send(&fixture.open_asks()[0], "continue");
    wait_for_file(&ready(&fixture));
    fixture.signal("INT");
    assert_eq!(fixture.exit_code(), Some(0));

    fixture.recover();
    let log = fixture.log();
    assert_eq!(
        of_type(&log, "TerminalStarted").len(),
        2,
        "{:?}",
        types(&log)
    );
    assert_eq!(of_type(&log, "RunExited").len(), 2, "{:?}", types(&log));
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    let asks = of_type(&log, "AskOpened");
    assert_eq!(asks.len(), 2, "{:?}", types(&log));
    assert!(asks.iter().all(|ask| ask["why"]["kind"] == "exited"));
}

#[test]
fn qa_resume_from_outside_the_repo_runs_in_the_worktree() {
    let mut fixture = Fixture::new();
    start_sleeping(&fixture, &sleeps_once(&fixture));
    fixture.signal("INT");
    assert_eq!(fixture.exit_code(), Some(0));

    // The daemon serves from the fixture's root, not the repo.
    fixture.recover();
    fixture.answer_open("continue\n");

    let log = fixture.log();
    let text = handoffs(&log);
    assert!(text.contains("again"), "{text}");
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn qa_resume_of_an_invalid_id_exits_2() {
    let fixture = Fixture::new();

    let response = fixture.raw(
        r#"{"jsonrpc":"2.0","id":1,"method":"patch.resume","params":{"patch":"not-a-patch"}}"#,
    );

    assert_eq!(
        response["error"]["code"],
        code::INVALID_PARAMS,
        "{response}"
    );
    let message = response["error"]["message"].as_str().unwrap_or_default();
    // The daemon names what is wrong with the id, not the id itself.
    assert!(message.contains("UUID"), "{response}");
}

#[test]
fn qa_killed_between_worktree_and_workdir_ready_recovers() {
    let mut fixture = Fixture::new();
    fixture.start(&shell_workflow("echo ran"), "x", &[]);
    fixture.stop();
    // The log as a daemon killed right after `git worktree add` left it.
    let path = fixture
        .home
        .join("patches")
        .join(fixture.patch().to_string())
        .join("log.jsonl");
    let text = or_panic(fs::read_to_string(&path), "log");
    let kept: String = text
        .split_inclusive('\n')
        .take_while(|line| !line.contains("\"WorkdirReady\""))
        .collect();
    or_panic(fs::write(&path, kept), "truncate log");

    fixture.recover();

    let log = fixture.log();
    assert!(
        of_type(&log, "EffectFailed").is_empty(),
        "{:?}",
        types(&log)
    );
    assert_eq!(of_type(&log, "WorkdirReady").len(), 1, "{:?}", types(&log));
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn qa_daemon_patchbay_variables_win_over_the_login_shells() {
    let fixture = with_login_shell("fake-shell", |_| {
        "#!/bin/sh\nfor last; do :; done\nexport PATCHBAY_HOME=/from/login\nexec /bin/sh -c \"$last\"\n"
            .to_owned()
    });

    fixture.start(&shell_workflow("echo home=$PATCHBAY_HOME"), "x", &[]);

    let text = handoffs(&fixture.log());
    assert!(
        text.contains(&format!("home={}", fixture.home.display())),
        "{text}"
    );
}

#[test]
fn qa_login_shell_with_a_background_job_still_gives_its_environment() {
    // Like a `.zshrc` that starts an agent in the background without redirecting it.
    let fixture = with_login_shell("fake-shell", |_| {
        "#!/bin/sh\nfor last; do :; done\nsleep 30 &\nexport PB_LOGIN_MARKER=from-the-login-shell\nexec /bin/sh -c \"$last\"\n"
            .to_owned()
    });
    let began = Instant::now();

    fixture.start(&shell_workflow("echo marker=$PB_LOGIN_MARKER"), "x", &[]);

    let text = handoffs(&fixture.log());
    assert!(text.contains("marker=from-the-login-shell"), "{text}");
    // Under the login shell's 10 s timeout and the job's 30 s, with room for
    // macOS checking the new script on its first run, which queues under load (#278).
    assert!(
        began.elapsed() < Duration::from_secs(9),
        "{:?}",
        began.elapsed()
    );
}

#[test]
fn qa_ctrl_c_while_reading_the_login_environment_exits_0() {
    let mut fixture = with_login_shell("slow-shell", |root| {
        format!(
            "#!/bin/sh\nfor last; do :; done\ntouch {}\nsleep 5\nexec /bin/sh -c \"$last\"\n",
            root.join("login-began").display()
        )
    });
    fixture.open(&shell_workflow("echo again"), "x");
    wait_for_file(&fixture.root.join("login-began"));

    fixture.signal("INT");

    assert_eq!(fixture.exit_code_within(Duration::from_secs(3)), Some(0));
    // The Conductor read it, so the step never started: the next daemon runs it.
    fixture.recover();
    let log = fixture.log();
    assert_eq!(
        of_type(&log, "TerminalStarted").len(),
        1,
        "{:?}",
        types(&log)
    );
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn ctrl_c_while_reading_the_login_environment_ends_the_login_shell() {
    let mut fixture = with_login_shell("slow-shell", |root| {
        format!(
            "#!/bin/sh\nfor last; do :; done\necho $$ > {}.tmp; mv {0}.tmp {0}\nsleep 5\nexec /bin/sh -c \"$last\"\n",
            root.join("login-shell-pid").display()
        )
    });
    let pid_file = fixture.root.join("login-shell-pid");
    fixture.open(&shell_workflow("echo again"), "x");
    wait_for_file(&pid_file);
    let pid = or_panic(fs::read_to_string(&pid_file), "pid file")
        .trim()
        .to_owned();

    fixture.signal("INT");

    assert_eq!(fixture.exit_code_within(Duration::from_secs(3)), Some(0));
    let deadline = Instant::now() + Duration::from_secs(2);
    while alive(&pid) {
        assert!(
            Instant::now() < deadline,
            "the login shell {pid} outlived the daemon"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn ctrl_c_mid_step_says_how_to_resume_on_a_line_of_its_own() {
    // The daemon has no prompt to break away from: what it writes while
    // stopping is whole lines, in its log and on stderr.
    let mut fixture = Fixture::new();
    start_sleeping(&fixture, &always_sleeps(&fixture));

    fixture.signal("INT");

    assert_eq!(fixture.exit_code(), Some(0));
    let log = fixture.daemon_log();
    assert!(log.ends_with('\n'), "{log}");
    for line in log.lines() {
        or_panic(serde_json::from_str::<Value>(line), "a whole JSON line");
    }
    let err = fixture.daemon_stderr();
    assert!(err.is_empty() || err.ends_with('\n'), "{err}");
}

#[test]
fn ctrl_c_while_the_worktree_is_made_finishes_it_and_resume_carries_on() {
    // The terminal's Ctrl-C reaches the daemon's whole process group; a git
    // that got it too would leave its branch without its folder.
    let fixture = Fixture::new();
    let bin = fixture.root.join("bin");
    or_panic(fs::create_dir(&bin), "bin dir");
    let real_git = or_panic(
        Command::new("sh").args(["-c", "command -v git"]).output(),
        "command -v git",
    );
    let real_git = String::from_utf8_lossy(&real_git.stdout).trim().to_owned();
    let marker = fixture.root.join("add-began");
    script(
        &bin.join("git"),
        &format!(
            "#!/bin/sh\ncase \" $* \" in *\" worktree add \"*) touch {}; sleep 1;; esac\nexec {real_git} \"$@\"\n",
            marker.display()
        ),
    );
    let path = std::env::var("PATH").unwrap_or_default();
    let path = format!("{}:{path}", bin.display());
    let mut fixture = fixture.with_env("PATH", &path).with_own_group();
    fixture.open(&shell_workflow("echo ran"), "x");
    wait_for_file(&marker);

    fixture.signal_group("INT");

    assert_eq!(fixture.exit_code(), Some(0));
    let log = fixture.log();
    assert_eq!(of_type(&log, "WorkdirReady").len(), 1, "{:?}", types(&log));
    fixture.recover();
    eventually("the step ran", || {
        (!of_type(&fixture.log(), "RunDone").is_empty()).then_some(())
    });
    let log = fixture.log();
    assert!(
        of_type(&log, "EffectFailed").is_empty(),
        "{:?}",
        types(&log)
    );
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}
