//! Ctrl-C, restarted and killed daemons and `patch.resume`, run as `patchbayd
//! serve` on a temp git repo with its own `PATCHBAY_HOME` (#189, #249).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use pb_core::{PatchId, PatchStatus};
use pb_proto::{AskKind, code};
use serde_json::Value;
use uuid::Uuid;

mod common;

use common::{
    Fixture, Started, accepted, eventually, of_type, or_panic, script, set_mode, shell_workflow,
    types, wait_for_file,
};

/// A step that makes `ready` and sleeps on its first run, and prints `again`
/// on every later one.
fn sleeps_once(fixture: &Fixture) -> String {
    let marker = ready(fixture);
    let marker = marker.display();
    shell_workflow(&format!(
        "if [ -e {marker} ]; then echo again; else touch {marker}; sleep 30; fi"
    ))
}

/// The file `sleeps_once`'s first run makes once it is running.
fn ready(fixture: &Fixture) -> PathBuf {
    fixture.root.join("ready")
}

/// Starts `sleeps_once` and returns once its step is running.
fn start_sleeping(fixture: &Fixture) -> PatchId {
    let patch = fixture.open(&sleeps_once(fixture), "x");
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

/// Why the one open ask is there.
fn why(fixture: &Fixture) -> String {
    let asks = fixture.open_asks();
    assert_eq!(asks.len(), 1, "{asks:?}");
    asks[0].why.clone().unwrap_or_default()
}

fn assert_accepted(started: &Started) {
    assert!(started.refused.is_none(), "{started:?}");
    assert!(started.refusals.is_empty(), "{started:?}");
}

/// One Close with delete over unfinished work, refused until its `y`.
fn assert_confirmed(started: &Started) {
    assert!(started.refused.is_none(), "{started:?}");
    let codes: Vec<i64> = started.refusals.iter().map(|error| error.code).collect();
    assert_eq!(codes, [code::UNFINISHED_WORK], "{started:?}");
}

/// Calls `patch.resume` until the workdir's removal is recorded: a call that
/// lands while the failed actor is still ending does nothing.
fn resume_until_removed(fixture: &Fixture) {
    eventually("the workdir's removal is recorded", || {
        accepted(fixture.resume(fixture.patch()), "patch.resume");
        (types(&fixture.log()).last().map(String::as_str) == Some("WorkdirRemoved")).then_some(())
    });
}

fn log_path(fixture: &Fixture) -> PathBuf {
    fixture
        .home
        .join("patches")
        .join(fixture.patch().to_string())
        .join("log.jsonl")
}

#[test]
fn ctrl_c_exits_and_resume_continues_same_run() {
    let mut fixture = Fixture::new();
    start_sleeping(&fixture);

    fixture.signal("INT");

    assert_eq!(fixture.exit_code(), Some(0));
    let log = fixture.log();
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    assert!(of_type(&log, "RunExited").is_empty(), "{:?}", types(&log));
    fixture.recover();
    assert_accepted(&fixture.answer_open("continue\n"));
    let log = fixture.log();
    let started = of_type(&log, "TerminalStarted");
    assert_eq!(started.len(), 2, "{:?}", types(&log));
    assert_eq!(started[0]["key"], started[1]["key"]);
    let exited = of_type(&log, "RunExited");
    assert_eq!(exited.len(), 1, "{:?}", types(&log));
    let asks = of_type(&log, "AskOpened");
    assert_eq!(asks[0]["why"]["kind"], "exited", "{:?}", asks[0]);
    assert_eq!(of_type(&log, "RunDone")[0]["key"], started[0]["key"]);
    assert!(handoffs(&log).contains("again"), "{}", handoffs(&log));
}

#[test]
fn killed_daemon_recovers_by_folding_the_log() {
    let mut fixture = Fixture::new();
    start_sleeping(&fixture);
    fixture.signal("KILL");
    assert_eq!(fixture.exit_code(), None);

    fixture.recover();

    let log = fixture.log();
    let exited = of_type(&log, "RunExited");
    assert_eq!(exited.len(), 1, "{:?}", types(&log));
    assert_eq!(of_type(&log, "AskOpened")[0]["why"]["kind"], "exited");
    assert!(why(&fixture).contains("exited"), "{}", why(&fixture));
}

#[test]
fn resume_reads_a_log_written_before_patches_stored_their_name() {
    let mut fixture = Fixture::new();
    start_sleeping(&fixture);
    fixture.signal("KILL");
    assert_eq!(fixture.exit_code(), None);
    // As a log from before #240: its `PatchOpened` has no `name`.
    let mut log = fixture.log();
    let opened = or_panic(
        log.iter_mut()
            .find(|event| event["type"] == "PatchOpened")
            .and_then(Value::as_object_mut)
            .ok_or("no PatchOpened"),
        "PatchOpened",
    );
    assert!(opened.remove("name").is_some(), "{opened:?}");
    let lines: Vec<String> = log.iter().map(Value::to_string).collect();
    or_panic(
        fs::write(log_path(&fixture), lines.join("\n") + "\n"),
        "log.jsonl",
    );

    fixture.recover();

    let log = fixture.log();
    assert_eq!(of_type(&log, "RunExited").len(), 1, "{:?}", types(&log));
    assert!(of_type(&log, "PatchOpened")[0].get("name").is_none());
}

#[test]
fn resume_retries_failed_workdir_from_the_log() {
    let mut fixture = Fixture::new();
    // A file where the worktrees folder goes: the worktree can't be made.
    or_panic(fs::create_dir_all(&fixture.home), "home");
    let blocker = fixture.home.join("worktrees");
    or_panic(fs::write(&blocker, "in the way"), "blocker");
    fixture.start(&shell_workflow("echo ran"), "x", &[]);
    assert!(
        why(&fixture).contains("failed(workdir)"),
        "{}",
        why(&fixture)
    );
    or_panic(fs::remove_file(&blocker), "remove blocker");

    fixture.recover();
    assert_accepted(&fixture.answer_open("continue\n"));

    let log = fixture.log();
    let planned = &of_type(&log, "PatchOpened")[0]["workdir"]["path"];
    let ready = &of_type(&log, "WorkdirReady")[0]["path"];
    assert_eq!(ready, planned);
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

/// A fixture whose login shell is the script `text`, written under its root.
fn with_login_shell(name: &str, text: &str) -> Fixture {
    let fixture = Fixture::new();
    let shell = fixture.root.join(name);
    script(&shell, text);
    let shell = shell.display().to_string();
    fixture.with_env("SHELL", &shell)
}

#[test]
fn shell_steps_get_the_login_environment() {
    // Runs the command it is given as `sh -c` does, after the login setup.
    let fixture = with_login_shell(
        "fake-shell",
        "#!/bin/sh\nfor last; do :; done\nexport PB_LOGIN_MARKER=from-the-login-shell\nexec /bin/sh -c \"$last\"\n",
    );

    fixture.start(&shell_workflow("echo marker=$PB_LOGIN_MARKER"), "x", &[]);

    let text = handoffs(&fixture.log());
    assert!(text.contains("marker=from-the-login-shell"), "{text}");
}

#[test]
fn login_env_falls_back_when_the_shell_fails() {
    let fixture = with_login_shell("broken-shell", "#!/bin/sh\nexit 1\n");

    fixture.start(&shell_workflow("echo ran"), "x", &[]);

    let err = fixture.daemon_stderr();
    assert!(err.contains("warning"), "{err}");
    assert_eq!(of_type(&fixture.log(), "RunDone").len(), 1);
}

#[test]
fn step_ignoring_sigint_is_killed_after_escalation() {
    let mut fixture = Fixture::new();
    let marker = ready(&fixture);
    // Ignored signals stay ignored in `sleep`, so only SIGKILL ends it.
    let workflow = shell_workflow(&format!(
        "trap '' INT TERM; touch {}; sleep 30",
        marker.display()
    ));
    fixture.open(&workflow, "x");
    wait_for_file(&marker);

    fixture.signal("INT");

    assert_eq!(fixture.exit_code(), Some(0));
    let log = fixture.log();
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    assert!(of_type(&log, "RunExited").is_empty(), "{:?}", types(&log));
}

#[test]
fn second_resume_of_a_carried_patch_is_refused() {
    let mut fixture = Fixture::new();
    let patch = start_sleeping(&fixture);

    // `patch.resume` starts no second carry, and a second daemon on the home,
    // which would carry the patch again, is refused.
    accepted(fixture.resume(patch), "patch.resume");
    let second = Command::new(env!("CARGO_BIN_EXE_patchbayd"))
        .arg("serve")
        .env("PATCHBAY_HOME", &fixture.home)
        .env("PATCHBAY_NOTIFY", "0")
        .stdin(Stdio::null())
        .output();
    let second = or_panic(second, "serve did not run");

    assert_eq!(second.status.code(), Some(1));
    let err = String::from_utf8_lossy(&second.stderr);
    assert!(err.contains("already running"), "{err}");
    let log = fixture.log();
    assert_eq!(
        of_type(&log, "TerminalStarted").len(),
        1,
        "{:?}",
        types(&log)
    );
    fixture.signal("INT");
    assert_eq!(fixture.exit_code(), Some(0));
}

#[test]
fn resume_of_closed_patch_does_nothing() {
    let fixture = Fixture::new();
    assert_accepted(&fixture.answer(&shell_workflow("true"), "x", "close\n"));
    let before = fixture.log().len();

    let summary = accepted(fixture.resume(fixture.patch()), "patch.resume");

    assert_eq!(summary.status, PatchStatus::Closed);
    assert_eq!(fixture.log().len(), before);
}

#[test]
fn cleanup_of_a_worktree_already_gone_still_records_removal() {
    let mut fixture = Fixture::new();
    assert_accepted(&fixture.answer(&shell_workflow("true"), "x", "close delete\n"));
    fixture.stop();
    // The daemon died after removing the workdir, before recording it.
    let path = log_path(&fixture);
    let text = or_panic(fs::read_to_string(&path), "log.jsonl");
    let kept: Vec<&str> = text.lines().collect();
    let (last, before) = or_panic(kept.split_last().ok_or("empty log"), "log lines");
    assert!(last.contains("WorkdirRemoved"), "{last}");
    or_panic(
        fs::write(&path, format!("{}\n", before.join("\n"))),
        "cut log",
    );

    fixture.restart();

    eventually("the removal is recorded", || {
        (types(&fixture.log()).last().map(String::as_str) == Some("WorkdirRemoved")).then_some(())
    });
}

#[test]
fn failed_cleanup_exits_1_and_resume_finishes_it() {
    let fixture = Fixture::new();
    // The step makes the folder holding the worktree read-only: it can't be removed.
    qa_failed_cleanup(&fixture);
    // Under `serve` the failure is the patch's, listed stuck, not an exit code.
    let error = eventually("the patch is stuck", || fixture.summary().stuck).error;
    assert!(
        error.contains(&format!("patchbayd resume {}", fixture.patch())),
        "{error}"
    );

    resume_until_removed(&fixture);

    assert!(fixture.open_asks().is_empty());
}

#[test]
fn resume_of_unknown_patch_exits_2() {
    let fixture = Fixture::new();
    let unknown = "00000000-0000-0000-0000-000000000001";

    let patch = PatchId::from_uuid(or_panic(Uuid::parse_str(unknown), "a uuid"));
    fixture.open(&shell_workflow("true"), "x");
    let error = fixture.resume(patch).expect_err("no such patch");

    assert_eq!(error.code, code::INVALID_PARAMS, "{}", error.message);
    assert!(error.message.contains(unknown), "{}", error.message);
}

/// A step whose first run leaves `out/made` in a folder it makes read-only,
/// so a restore can't remove it until `out` is writable again.
const LOCKS_OUT: &str = "test -d out && exit 0; mkdir out; touch out/made; chmod 555 out; exit 1";

#[test]
fn qa_resume_waits_on_a_failed_restore_then_continue_runs_on_the_restored_tree() {
    let mut fixture = Fixture::new();
    assert_accepted(&fixture.answer(&shell_workflow(LOCKS_OUT), "x", "rerun from-start\n"));
    let out = workdir(&fixture.log()).join("out");

    // Nobody answers: the restarted daemon waits on the ask, it doesn't retry the restore.
    fixture.recover();
    assert_eq!(fixture.open_asks().len(), 1);
    let log = fixture.log();
    assert_eq!(of_type(&log, "EffectFailed").len(), 1, "{:?}", types(&log));

    set_mode(&out, 0o755);
    fixture.recover();
    let answered = fixture.answer_open("continue\n");
    if out.exists() {
        set_mode(&out, 0o755);
    }

    assert_accepted(&answered);
    let log = fixture.log();
    assert_eq!(of_type(&log, "EffectFailed").len(), 1, "{:?}", types(&log));
    let started: Vec<&Value> = of_type(&log, "TerminalStarted")
        .into_iter()
        .map(|event| &event["key"])
        .collect();
    assert_eq!(
        started,
        [&Value::from("p1/test#1"), &Value::from("p1/test#2")]
    );
    let patch = fixture.patch();
    let replaced = git_out(
        &fixture.repo,
        &[
            "rev-parse",
            &format!("refs/patchbay/{patch}/p1/test#2/replaced"),
        ],
    );
    let files = git_out(&fixture.repo, &["ls-tree", "-r", "--name-only", &replaced]);
    assert!(files.lines().any(|f| f == "out/made"), "{files}");
}

#[test]
fn qa_a_restore_that_fails_again_opens_another_ask_and_keeps_the_first_save() {
    let fixture = Fixture::new();
    let started = fixture.answer(
        &shell_workflow(LOCKS_OUT),
        "x",
        "rerun from-start\ncontinue\nclose\n",
    );
    let log = fixture.log();
    let out = workdir(&log).join("out");
    set_mode(&out, 0o755);

    assert_accepted(&started);
    let failed = of_type(&log, "EffectFailed");
    assert_eq!(failed.len(), 2, "{:?}", types(&log));
    assert!(
        failed.iter().all(|event| event["want"] == "restore"),
        "{failed:?}"
    );
    assert_eq!(of_type(&log, "AskOpened").len(), 3, "{:?}", types(&log));
    assert_eq!(
        of_type(&log, "TerminalStarted").len(),
        1,
        "{:?}",
        types(&log)
    );
    assert_eq!(of_type(&log, "PatchClosed").len(), 1, "{:?}", types(&log));
    let done: Vec<(&Value, &Value)> = of_type(&log, "RunDone")
        .into_iter()
        .map(|event| (&event["key"], &event["outcome"]))
        .collect();
    assert_eq!(
        done[1],
        (&Value::from("p1/test#2"), &Value::Null),
        "{done:?}"
    );
    let patch = fixture.patch();
    let replaced = git_out(
        &fixture.repo,
        &[
            "rev-parse",
            &format!("refs/patchbay/{patch}/p1/test#2/replaced"),
        ],
    );
    let files = git_out(&fixture.repo, &["ls-tree", "-r", "--name-only", &replaced]);
    assert!(files.lines().any(|f| f == "out/made"), "{files}");
}

fn git_out(dir: &Path, args: &[&str]) -> String {
    let output = or_panic(
        Command::new("git").arg("-C").arg(dir).args(args).output(),
        "git did not run",
    );
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn workdir(log: &[Value]) -> PathBuf {
    let ready = of_type(log, "WorkdirReady");
    PathBuf::from(or_panic(
        ready[0]["path"].as_str().ok_or("none"),
        "WorkdirReady path",
    ))
}

/// Makes every folder in `<home>/worktrees` read-only (`0o555`) or writable again.
fn qa_set_worktrees_mode(fixture: &Fixture, mode: u32) {
    let folders = or_panic(
        fs::read_dir(fixture.home.join("worktrees")),
        "worktrees dir",
    );
    for folder in folders {
        set_mode(&or_panic(folder, "folder").path(), mode);
    }
}

/// A Close with delete whose cleanup failed (read-only parent), then made writable again.
fn qa_failed_cleanup(fixture: &Fixture) {
    let started = fixture.answer(
        &shell_workflow("chmod 555 \"$(dirname \"$PWD\")\""),
        "x",
        "close delete\n",
    );
    qa_set_worktrees_mode(fixture, 0o755);
    assert_accepted(&started);
    assert!(!types(&fixture.log()).contains(&"WorkdirRemoved".to_owned()));
}

/// The folders left under `<home>/worktrees/*/`.
fn qa_worktrees_left(fixture: &Fixture) -> Vec<PathBuf> {
    let mut left = Vec::new();
    for folder in or_panic(
        fs::read_dir(fixture.home.join("worktrees")),
        "worktrees dir",
    ) {
        let folder = or_panic(folder, "folder").path();
        for entry in or_panic(fs::read_dir(&folder), "repo folder") {
            left.push(or_panic(entry, "entry").path());
        }
    }
    left
}

#[test]
fn qa_cleanup_with_a_folder_among_the_handoffs_still_removes() {
    let fixture = Fixture::new();

    let started = fixture.answer(
        &shell_workflow(
            "mkdir -p .patchbay/handoffs/notes && echo n > .patchbay/handoffs/notes/a.md",
        ),
        "x",
        "close delete\n",
    );

    assert_accepted(&started);
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
    assert!(qa_worktrees_left(&fixture).is_empty());
}

#[test]
fn qa_cleanup_after_the_repo_was_deleted_finishes() {
    let fixture = Fixture::new();
    qa_failed_cleanup(&fixture);
    or_panic(fs::remove_dir_all(&fixture.repo), "remove repo");

    resume_until_removed(&fixture);

    assert!(qa_worktrees_left(&fixture).is_empty());
}

#[test]
fn qa_cleanup_after_the_repo_lost_its_git_dir_finishes() {
    let mut fixture = Fixture::new();
    qa_failed_cleanup(&fixture);
    or_panic(fs::remove_dir_all(fixture.repo.join(".git")), "remove .git");

    fixture.restart();

    eventually("the removal is recorded", || {
        (types(&fixture.log()).last().map(String::as_str) == Some("WorkdirRemoved")).then_some(())
    });
    assert!(qa_worktrees_left(&fixture).is_empty());
}

#[test]
fn qa_uppercase_y_confirms_the_delete() {
    let fixture = Fixture::new();

    let started = fixture.answer(&shell_workflow("touch new.txt"), "x", "close delete\nY\n");

    assert_eq!(started.refusals.len(), 1, "{started:?}");
    assert_eq!(started.refusals[0].code, code::UNFINISHED_WORK);
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
}

#[test]
fn qa_resume_answering_close_delete_asks_to_confirm() {
    let mut fixture = Fixture::new();
    fixture.start(&shell_workflow("touch new.txt"), "x", &[]);
    fixture.recover();

    let refusal = fixture.reply("close delete").expect_err("unfinished work");

    assert_eq!(refusal.code, code::UNFINISHED_WORK, "{}", refusal.message);
    let lost = format!("{:?}", refusal.data);
    assert!(lost.contains("new.txt"), "{lost}");
    assert!(!types(&fixture.log()).contains(&"PatchClosed".to_owned()));
    assert_eq!(qa_worktrees_left(&fixture).len(), 1);
}

/// A fixture whose daemon, in a process group of its own, runs a `git` that
/// touches the returned marker and waits a second in `git worktree <verb>`.
fn with_slow_git(verb: &str) -> (Fixture, PathBuf) {
    let fixture = Fixture::new();
    let bin = fixture.root.join("bin");
    or_panic(fs::create_dir(&bin), "bin dir");
    let real_git = or_panic(
        Command::new("sh").args(["-c", "command -v git"]).output(),
        "command -v git",
    );
    let real_git = String::from_utf8_lossy(&real_git.stdout).trim().to_owned();
    let marker = fixture.root.join("git-began");
    script(
        &bin.join("git"),
        &format!(
            "#!/bin/sh\ncase \" $* \" in *\" worktree {verb} \"*) touch {}; sleep 1;; esac\nexec {real_git} \"$@\"\n",
            marker.display()
        ),
    );
    let path = std::env::var("PATH").unwrap_or_default();
    let path = format!("{}:{path}", bin.display());
    (fixture.with_env("PATH", &path).with_own_group(), marker)
}

#[test]
fn ctrl_c_while_the_worktree_is_removed_finishes_the_removal() {
    // The terminal's Ctrl-C reaches the daemon's whole process group; a git
    // that got it too would leave the worktree half removed.
    let (mut fixture, marker) = with_slow_git("remove");
    fixture.open(&shell_workflow("echo ran"), "x");
    eventually("the step asks", || {
        (fixture.open_asks().first()?.kind == AskKind::Next).then_some(())
    });
    fixture.send(&fixture.open_asks()[0], "close delete");
    wait_for_file(&marker);

    fixture.signal_group("INT");

    assert_eq!(fixture.exit_code(), Some(0));
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
    assert!(qa_worktrees_left(&fixture).is_empty());
    let branches = git_out(&fixture.repo, &["branch", "--list", "pb/*"]);
    assert_eq!(branches, "");
}

#[test]
fn cleanup_keeps_handoffs_in_folders_and_skips_symlinks() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside.txt");
    or_panic(fs::write(&outside, "not a handoff"), "outside file");

    let started = fixture.answer(
        &shell_workflow(&format!(
            "mkdir -p .patchbay/handoffs/notes && echo n > .patchbay/handoffs/notes/a.md && ln -s {} .patchbay/handoffs/link",
            outside.display()
        )),
        "x",
        "close delete\n",
    );

    assert_accepted(&started);
    let kept = fixture
        .home
        .join("patches")
        .join(fixture.patch().to_string())
        .join("handoffs");
    assert_eq!(
        or_panic(
            fs::read_to_string(kept.join("notes").join("a.md")),
            "kept a.md"
        ),
        "n\n"
    );
    assert!(fs::symlink_metadata(kept.join("link")).is_err());
}

#[test]
fn qa_close_delete_after_the_repo_was_deleted_asks_then_removes() {
    let mut fixture = Fixture::new();
    fixture.start(&shell_workflow("touch new.txt"), "x", &[]);
    fixture.stop();
    or_panic(fs::remove_dir_all(&fixture.repo), "remove repo");
    fixture.recover();

    let started = fixture.answer_open("close delete\ny\n");

    assert_eq!(started.refusals.len(), 1, "{started:?}");
    assert_eq!(started.refusals[0].code, code::UNFINISHED_WORK);
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
    assert!(qa_worktrees_left(&fixture).is_empty());
}

#[test]
fn cleanup_skips_a_handoffs_folder_that_is_a_symlink() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside");
    or_panic(fs::create_dir(&outside), "outside folder");
    or_panic(fs::write(outside.join("secret.md"), "x"), "outside file");

    let started = fixture.answer(
        &shell_workflow(&format!(
            "mkdir -p .patchbay && rm -rf .patchbay/handoffs && ln -s {} .patchbay/handoffs",
            outside.display()
        )),
        "x",
        "close delete\ny\n",
    );

    assert_confirmed(&started);
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
    let patch_dir = fixture
        .home
        .join("patches")
        .join(fixture.patch().to_string());
    assert!(!patch_dir.join("handoffs").join("secret.md").exists());
}

#[test]
fn cleanup_skips_a_patchbay_folder_that_is_a_symlink() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside");
    or_panic(
        fs::create_dir_all(outside.join("handoffs")),
        "outside folder",
    );
    or_panic(
        fs::write(outside.join("handoffs").join("secret.md"), "x"),
        "outside file",
    );

    let started = fixture.answer(
        &shell_workflow(&format!(
            "rm -rf .patchbay && ln -s {} .patchbay",
            outside.display()
        )),
        "x",
        "close delete\ny\n",
    );

    assert_confirmed(&started);
    assert_eq!(
        types(&fixture.log()).last().map(String::as_str),
        Some("WorkdirRemoved")
    );
    let patch_dir = fixture
        .home
        .join("patches")
        .join(fixture.patch().to_string());
    assert!(!patch_dir.join("handoffs").join("secret.md").exists());
}

/// A folder `outside/` next to the repo, for a link to point at.
fn outside_folder(fixture: &Fixture) -> PathBuf {
    let outside = fixture.root.join("outside");
    or_panic(fs::create_dir(&outside), "outside folder");
    outside
}

/// What a refused handoff write leaves: no handoff event, a run with none, a warning.
fn assert_handoff_refused(fixture: &Fixture, outside: &Path, named: &str) {
    let left: Vec<_> = or_panic(fs::read_dir(outside), "outside folder")
        .filter_map(Result::ok)
        .collect();
    assert!(left.is_empty(), "wrote outside: {left:?}");
    let log = fixture.log();
    assert!(of_type(&log, "HandoffWritten").is_empty());
    assert_eq!(of_type(&log, "RunDone")[0]["handoff"], Value::Null);
    let err = fixture.daemon_stderr();
    assert!(err.contains(named), "no warning naming {named}: {err}");
    assert!(!err.contains("outside"), "names the target: {err}");
}

#[test]
fn handoff_is_not_written_through_a_symlinked_patchbay_folder() {
    let fixture = Fixture::new();
    let outside = outside_folder(&fixture);

    fixture.start(
        &shell_workflow(&format!(
            "rm -rf .patchbay && ln -s {} .patchbay",
            outside.display()
        )),
        "x",
        &[],
    );

    assert_handoff_refused(&fixture, &outside, ".patchbay");
}

#[test]
fn handoff_is_not_written_through_a_symlinked_handoffs_folder() {
    let fixture = Fixture::new();
    let outside = outside_folder(&fixture);

    fixture.start(
        &shell_workflow(&format!(
            "mkdir -p .patchbay && rm -rf .patchbay/handoffs && ln -s {} .patchbay/handoffs",
            outside.display()
        )),
        "x",
        &[],
    );

    assert_handoff_refused(&fixture, &outside, "handoffs");
}

#[test]
fn handoff_is_not_written_through_a_symlinked_file() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside.md");
    or_panic(fs::write(&outside, "untouched"), "outside file");

    fixture.start(
        &shell_workflow(&format!(
            "mkdir -p .patchbay/handoffs && ln -s {} .patchbay/handoffs/01-test-r1.md",
            outside.display()
        )),
        "x",
        &[],
    );

    assert_eq!(
        or_panic(fs::read_to_string(&outside), "outside file"),
        "untouched"
    );
    let log = fixture.log();
    let written = of_type(&log, "HandoffWritten");
    let path = written[0]["path"].as_str().unwrap_or_default();
    assert!(path.ends_with("01-test-r1.md"), "{path}");
    let meta = or_panic(fs::symlink_metadata(path), "handoff");
    assert!(meta.is_file(), "still a link");
    let text = or_panic(fs::read_to_string(path), "handoff");
    assert!(!text.is_empty(), "empty handoff");
}

#[test]
fn qa_handoff_is_not_written_through_a_dangling_patchbay_link() {
    let fixture = Fixture::new();
    let nowhere = fixture.root.join("nowhere");

    fixture.start(
        &shell_workflow(&format!(
            "rm -rf .patchbay && ln -s {} .patchbay",
            nowhere.display()
        )),
        "x",
        &[],
    );

    assert!(!nowhere.exists(), "made the link's target");
    let log = fixture.log();
    assert!(of_type(&log, "HandoffWritten").is_empty());
    assert_eq!(of_type(&log, "RunDone")[0]["handoff"], Value::Null);
    let err = fixture.daemon_stderr();
    assert!(err.contains(".patchbay is a symlink"), "{err}");
    assert!(!err.contains("nowhere"), "names the target: {err}");
}

#[test]
fn qa_handoff_when_patchbay_is_a_file_ends_the_run_with_none() {
    let fixture = Fixture::new();

    fixture.start(
        &shell_workflow("rm -rf .patchbay && printf keep > .patchbay"),
        "x",
        &[],
    );

    let log = fixture.log();
    assert!(of_type(&log, "HandoffWritten").is_empty());
    assert_eq!(of_type(&log, "RunDone")[0]["handoff"], Value::Null);
    assert!(
        fixture.daemon_stderr().contains("handoff:"),
        "{}",
        fixture.daemon_stderr()
    );
}

#[test]
fn qa_missing_handoff_folders_are_made_as_real_folders() {
    let fixture = Fixture::new();

    fixture.start(&shell_workflow("rm -rf .patchbay"), "x", &[]);

    let log = fixture.log();
    let written = of_type(&log, "HandoffWritten");
    let path = PathBuf::from(written[0]["path"].as_str().unwrap_or_default());
    let handoffs = or_panic(path.parent().ok_or("none"), "handoffs");
    let patchbay = or_panic(handoffs.parent().ok_or("none"), ".patchbay");
    for dir in [patchbay, handoffs] {
        let meta = or_panic(fs::symlink_metadata(dir), "folder");
        assert!(meta.is_dir() && !meta.is_symlink(), "{}", dir.display());
    }
    let names: Vec<_> = or_panic(fs::read_dir(handoffs), "handoffs")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["01-test-r1.md"], "debris beside the handoff");
}

#[test]
fn qa_link_at_the_handoff_name_leaves_no_temp_file_and_matches_its_sha() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside.md");
    or_panic(fs::write(&outside, "untouched"), "outside file");

    fixture.start(
        &shell_workflow(&format!(
            "mkdir -p .patchbay/handoffs && ln -s {} .patchbay/handoffs/01-test-r1.md",
            outside.display()
        )),
        "x",
        &[],
    );

    let log = fixture.log();
    let written = of_type(&log, "HandoffWritten");
    let path = PathBuf::from(written[0]["path"].as_str().unwrap_or_default());
    let names: Vec<_> = or_panic(
        fs::read_dir(or_panic(path.parent().ok_or("none"), "folder")),
        "handoffs",
    )
    .filter_map(Result::ok)
    .map(|entry| entry.file_name().to_string_lossy().into_owned())
    .collect();
    assert_eq!(names, ["01-test-r1.md"]);
    let text = or_panic(fs::read(&path), "handoff");
    let sha: String = <sha2::Sha256 as sha2::Digest>::digest(&text)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(written[0]["sha"], sha.as_str());
    assert_eq!(
        of_type(&log, "RunDone")[0]["handoff"]["path"],
        written[0]["path"]
    );
}
