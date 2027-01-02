//! `cargo xtask ledger`, over fixture patch logs and transcripts.

// expect is fine in tests, helpers included.
#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use pb_core::PatchEvent;
use serde_json::{Value, json};
use tempfile::TempDir;
use xtask::ledger::{self, Row, Sources, Usage};

const PATCH: &str = "1db072c2-c2bf-49cf-90dd-b433b59ffdbb";
const OTHER_PATCH: &str = "2db072c2-c2bf-49cf-90dd-b433b59ffdbb";
const SESSION: &str = "4affbb8f-33e4-4da2-9924-205b351c7fca";
const OTHER_SESSION: &str = "5affbb8f-33e4-4da2-9924-205b351c7fca";

/// A main checkout with a meta-harness and one crate, and empty source folders.
struct Fixture {
    dir: TempDir,
    base: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        write(&repo.join(".claude/skills/build/SKILL.md"), "build\n");
        write(&repo.join("CLAUDE.md"), "rules\n");
        write(&repo.join("crates/a/src/lib.rs"), "// a\n");
        let base = commit(&repo);
        Self { dir, base }
    }

    fn sources(&self) -> Sources {
        Sources {
            patches: self.dir.path().join("patches"),
            transcripts: self.dir.path().join("projects"),
            repo: self.dir.path().join("repo"),
        }
    }

    fn repo(&self) -> PathBuf {
        self.sources().repo
    }

    /// Writes `patch`'s log: opened in `repo` from commit `base`, then `events`.
    fn log_in(&self, patch: &str, repo: &Path, base: &str, events: &[Value]) {
        self.log_on("pb/477-ledger", patch, repo, base, events);
    }

    fn log_on(&self, branch: &str, patch: &str, repo: &Path, base: &str, events: &[Value]) {
        let mut all = vec![
            json!({"type": "PatchOpened", "v": 1, "patch": patch, "name": "477-ledger",
                "brief": "477 ledger", "branch": branch, "autonomy": "auto",
                "workdir": {"kind": "worktree", "repo": repo, "path": "/wt"},
                "at": "2026-12-28T11:00:00Z"}),
            json!({"type": "WorkdirReady", "v": 1, "path": "/wt", "branch": branch,
                "base": base, "at": "2026-12-28T11:00:01Z"}),
        ];
        all.extend_from_slice(events);
        let lines: String = all
            .iter()
            .map(|event| {
                // A fixture that the daemon couldn't have written proves nothing.
                PatchEvent::from_json(event.clone())
                    .unwrap_or_else(|error| panic!("{event}: {error}"));
                format!("{event}\n")
            })
            .collect();
        write(
            &self.sources().patches.join(patch).join("log.jsonl"),
            &lines,
        );
    }

    fn log(&self, events: &[Value]) {
        self.log_in(PATCH, &self.repo(), &self.base, events);
    }

    fn transcript(&self) -> PathBuf {
        self.transcript_of(SESSION)
    }

    fn transcript_of(&self, session: &str) -> PathBuf {
        self.sources()
            .transcripts
            .join("-wt")
            .join(format!("{session}.jsonl"))
    }

    fn subagent(&self) -> PathBuf {
        self.transcript()
            .with_extension("")
            .join("subagents/agent-1.jsonl")
    }

    fn update(&self) -> Vec<Row> {
        ledger::update(&self.sources()).expect("ledger")
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git");
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout)
        .expect("utf8")
        .trim()
        .into()
}

fn commit(repo: &Path) -> String {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "change"]);
    git(repo, &["rev-parse", "HEAD"])
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    fs::write(path, text).expect("write");
}

fn spawned(key: &str, seq: u32, at: &str) -> Value {
    json!({"type": "RunSpawned", "v": 1, "key": key, "parent": null, "by": {"kind": "graph"},
        "seq": seq, "note": null, "session": null, "at": at})
}

fn bound(key: &str, at: &str) -> Value {
    bound_to(SESSION, key, at)
}

fn bound_to(session: &str, key: &str, at: &str) -> Value {
    json!({"type": "SessionBound", "v": 1, "key": key, "session": session,
        "harness": "claude-code", "version": "2.1.0", "cwd": "/wt", "at": at})
}

fn done(key: &str, outcome: &str, at: &str) -> Value {
    json!({"type": "RunDone", "v": 1, "key": key, "outcome": outcome, "handoff": null,
        "restore_point": null, "at": at})
}

/// An agent run `p1/build#1` from 11:00:10 to 11:05:10.
fn build_run() -> Vec<Value> {
    vec![
        spawned("p1/build#1", 1, "2026-12-28T11:00:10Z"),
        bound("p1/build#1", "2026-12-28T11:00:11Z"),
        done("p1/build#1", "success", "2026-12-28T11:05:10Z"),
    ]
}

/// The same run, moved to a second session on the way.
fn two_session_run() -> Vec<Value> {
    let mut events = build_run();
    let second = bound_to(OTHER_SESSION, "p1/build#1", "2026-12-28T11:02:00Z");
    events.insert(2, second);
    events
}

/// One content block of API message `id`; Claude Code repeats the usage on each.
fn message(id: &str, at: &str) -> String {
    let line = json!({"type": "assistant", "timestamp": at, "message": {"id": id, "usage": {
        "input_tokens": 1, "output_tokens": 10,
        "cache_read_input_tokens": 100, "cache_creation_input_tokens": 1000}}});
    format!("{line}\n")
}

fn usage(turns: u64, messages: u64) -> Usage {
    Usage {
        turns,
        input_tokens: messages,
        output_tokens: 10 * messages,
        cache_read_tokens: 100 * messages,
        cache_write_tokens: 1000 * messages,
    }
}

#[test]
fn a_run_becomes_one_row_with_its_times_and_outcome() {
    let fixture = Fixture::new();
    fixture.log(&build_run());

    let rows = fixture.update();

    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.patch, PATCH);
    assert_eq!(row.issue, Some(477));
    assert_eq!(row.run, "p1/build#1");
    assert_eq!(row.step, "build");
    assert_eq!(row.started, "2026-12-28T11:00:10Z");
    assert_eq!(row.finished.as_deref(), Some("2026-12-28T11:05:10Z"));
    assert_eq!(row.outcome.as_deref(), Some("success"));
    let written = fs::read_to_string(fixture.repo().join(".ledger/runs.jsonl")).expect("ledger");
    assert_eq!(written.lines().count(), 1);
}

#[test]
fn tokens_come_from_the_runs_session_transcript() {
    let fixture = Fixture::new();
    fixture.log(&build_run());
    let at = "2026-12-28T11:01:00.000Z";
    let main = [message("m1", at), message("m1", at), message("m2", at)].concat();
    write(&fixture.transcript(), &main);
    write(&fixture.subagent(), &message("m3", at));

    let rows = fixture.update();

    assert_eq!(rows[0].usage, Some(usage(3, 3)));
}

/// `inspect` and `qa` have `context: fork`: Claude Code writes the whole run
/// to a subagent's transcript.
#[test]
fn a_run_all_in_a_subagent_has_its_turns() {
    let fixture = Fixture::new();
    fixture.log(&build_run());
    write(&fixture.transcript(), "{\"type\": \"user\"}\n");
    let at = "2026-12-28T11:01:00Z";
    let lines = [message("m1", at), message("m2", at)]
        .concat()
        .replace("\"timestamp\"", "\"isSidechain\":true,\"timestamp\"");
    assert!(lines.contains("isSidechain"));
    write(&fixture.subagent(), &lines);

    let rows = fixture.update();

    assert_eq!(rows[0].usage, Some(usage(2, 2)));
}

#[test]
fn a_shell_run_has_no_tokens() {
    let fixture = Fixture::new();
    fixture.log(&[
        spawned("p1/prep#1", 1, "2026-12-28T11:00:10Z"),
        done("p1/prep#1", "success", "2026-12-28T11:00:20Z"),
    ]);

    let rows = fixture.update();

    assert_eq!(rows[0].usage, None);
    let json = serde_json::to_value(&rows[0]).expect("json");
    assert!(json.get("input_tokens").is_none(), "{json}");
    assert!(json.get("turns").is_none(), "{json}");
    assert!(json.get("sessions").is_none(), "{json}");
}

#[test]
fn a_row_tells_a_lost_transcript_from_a_shell_run() {
    let fixture = Fixture::new();
    fixture.log(&build_run());

    let rows = fixture.update();

    assert_eq!(rows[0].usage, None);
    assert_eq!(rows[0].sessions, [SESSION]);
}

#[test]
fn a_run_with_no_outcome_is_only_finished() {
    let fixture = Fixture::new();
    let mut events = build_run();
    events[2]["outcome"] = Value::Null;
    fixture.log(&events);

    let rows = fixture.update();

    assert_eq!(rows[0].outcome, None);
    assert_eq!(rows[0].finished.as_deref(), Some("2026-12-28T11:05:10Z"));
}

#[test]
fn only_a_whole_number_in_the_branch_is_the_issue() {
    let fixture = Fixture::new();
    let issue = |branch: &str| {
        fixture.log_on(branch, PATCH, &fixture.repo(), &fixture.base, &build_run());
        fixture.update()[0].issue
    };

    assert_eq!(issue("pb/477-ledger"), Some(477));
    assert_eq!(issue("pb/477"), Some(477));
    assert_eq!(issue("pb/2fa-login"), None);
    assert_eq!(issue("pb/login"), None);
}

#[test]
fn a_row_survives_its_deleted_transcript() {
    let fixture = Fixture::new();
    fixture.log(&build_run());
    write(
        &fixture.transcript(),
        &message("m1", "2026-12-28T11:01:00Z"),
    );
    fixture.update();
    fs::remove_file(fixture.transcript()).expect("remove");

    let rows = fixture.update();

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].usage, Some(usage(1, 1)));
}

#[test]
fn a_run_keeps_its_tokens_when_one_of_its_transcripts_is_gone() {
    let fixture = Fixture::new();
    fixture.log(&two_session_run());
    let other = fixture.transcript_of(OTHER_SESSION);
    write(
        &fixture.transcript(),
        &message("m1", "2026-12-28T11:01:00Z"),
    );
    write(&other, &message("m2", "2026-12-28T11:03:00Z"));
    fixture.update();
    fs::remove_file(other).expect("remove");

    let rows = fixture.update();

    assert_eq!(rows[0].usage, Some(usage(2, 2)));
}

#[test]
fn part_of_a_runs_tokens_is_not_taken_for_all_of_them() {
    let fixture = Fixture::new();
    fixture.log(&two_session_run());
    write(
        &fixture.transcript(),
        &message("m1", "2026-12-28T11:01:00Z"),
    );

    let rows = fixture.update();

    assert_eq!(rows[0].usage, None);
    assert_eq!(rows[0].sessions, [SESSION, OTHER_SESSION]);
}

#[test]
fn a_row_keeps_its_version_when_its_commit_is_gone() {
    let fixture = Fixture::new();
    fixture.log(&build_run());
    let before = fixture.update();
    fs::remove_dir_all(fixture.repo().join(".git")).expect("remove");

    let rows = fixture.update();

    assert!(before[0].version.is_some());
    assert_eq!(rows, before);
}

#[test]
fn a_row_survives_its_deleted_log() {
    let fixture = Fixture::new();
    fixture.log(&build_run());
    let before = fixture.update();
    fs::remove_dir_all(fixture.sources().patches).expect("remove");

    let rows = fixture.update();

    assert_eq!(rows, before);
}

#[test]
fn the_same_run_is_not_counted_twice() {
    let fixture = Fixture::new();
    fixture.log(&build_run()[..2]);
    fixture.update();
    fixture.log(&build_run());

    let rows = fixture.update();

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome.as_deref(), Some("success"));
}

#[test]
fn runs_sharing_a_session_split_its_tokens_by_time() {
    let fixture = Fixture::new();
    let mut events = build_run();
    events.extend([
        spawned("p1/build#2", 2, "2026-12-28T11:10:00Z"),
        bound("p1/build#2", "2026-12-28T11:10:01Z"),
    ]);
    fixture.log(&events);
    let lines = [
        message("m1", "2026-12-28T11:01:00Z"),
        message("m2", "2026-12-28T11:11:00Z"),
        message("m3", "2026-12-28T11:12:00Z"),
    ]
    .concat();
    write(&fixture.transcript(), &lines);

    let rows = fixture.update();

    assert_eq!(rows[0].usage, Some(usage(1, 1)));
    assert_eq!(rows[1].usage, Some(usage(2, 2)));
}

#[test]
fn an_exited_run_is_running_again_once_continued() {
    let fixture = Fixture::new();
    let mut events = vec![
        spawned("p1/build#1", 1, "2026-12-28T11:00:10Z"),
        json!({"type": "RunExited", "v": 1, "key": "p1/build#1", "exit": 1,
            "restore_point": null, "at": "2026-12-28T11:02:00Z"}),
    ];
    fixture.log(&events);
    let exited = fixture.update();
    events.push(
        json!({"type": "RunContinued", "v": 1, "key": "p1/build#1", "text": null,
        "by": {"kind": "person"}, "at": "2026-12-28T11:03:00Z"}),
    );
    fixture.log(&events);

    let rows = fixture.update();

    assert_eq!(exited[0].outcome.as_deref(), Some("exited"));
    assert_eq!(exited[0].finished.as_deref(), Some("2026-12-28T11:02:00Z"));
    assert_eq!(rows[0].outcome, None);
    assert_eq!(rows[0].finished, None);
}

#[test]
fn the_version_changes_with_a_skill_and_not_with_a_crate() {
    let fixture = Fixture::new();
    let repo = fixture.repo();
    let version = |base: &str| {
        fixture.log_in(PATCH, &repo, base, &build_run());
        fs::remove_dir_all(repo.join(".ledger")).ok();
        fixture.update()[0].version.clone().expect("version")
    };
    let first = version(&fixture.base);
    write(&repo.join("crates/a/src/lib.rs"), "// b\n");
    let crate_changed = commit(&repo);
    write(&repo.join(".claude/skills/build/SKILL.md"), "build well\n");
    let skill_changed = commit(&repo);

    assert_eq!(version(&crate_changed), first);
    assert_ne!(version(&skill_changed), first);
}

#[test]
fn another_repos_patches_are_left_out() {
    let fixture = Fixture::new();
    fixture.log(&build_run());
    let elsewhere = fixture.dir.path().join("elsewhere");
    fixture.log_in(OTHER_PATCH, &elsewhere, &fixture.base, &build_run());

    let rows = fixture.update();

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].patch, PATCH);
}

/// A five-minute run with one message.
fn row(issue: Option<u32>, run: &str, step: &str) -> Row {
    Row {
        patch: PATCH.into(),
        issue,
        run: run.into(),
        step: step.into(),
        workflow: None,
        started: "2026-12-28T11:00:00Z".into(),
        finished: Some("2026-12-28T11:05:00Z".into()),
        outcome: None,
        sessions: vec![SESSION.into()],
        usage: Some(usage(1, 1)),
        version: None,
    }
}

#[test]
fn the_summary_is_one_line_per_issue() {
    let rows = [
        row(Some(477), "p1/build#1", "build"),
        row(Some(477), "p1/build#2", "build"),
        row(None, "p1/session#1", "session"),
    ];

    let text = ledger::summary(&rows);

    assert_eq!(
        text,
        "#477: 2 runs, 1 extra round, 10 min, 2222 tokens\n\
         no issue: 1 run, 0 extra rounds, 5 min, 1111 tokens\n"
    );
}

#[test]
fn an_issue_with_no_token_data_does_not_read_as_zero() {
    let fixture = Fixture::new();
    fixture.log(&build_run());

    let text = ledger::summary(&fixture.update());

    assert_eq!(text, "#477: 1 run, 0 extra rounds, 5 min, no token data\n");
}

#[test]
fn a_token_total_says_how_many_runs_it_leaves_out() {
    let unknown = |run: &str| Row {
        usage: None,
        ..row(Some(477), run, "build")
    };
    let shell = Row {
        sessions: Vec::new(),
        ..unknown("p1/prep#1")
    };
    let counted = row(Some(477), "p1/build#1", "build");
    let mut rows = vec![shell, counted, unknown("p1/qa#1")];

    assert_eq!(
        ledger::summary(&rows),
        "#477: 3 runs, 0 extra rounds, 15 min, 1111 tokens, 1 run unknown\n"
    );

    rows.push(unknown("p1/inspect#1"));
    assert_eq!(
        ledger::summary(&rows),
        "#477: 4 runs, 0 extra rounds, 20 min, 1111 tokens, 2 runs unknown\n"
    );
}

/// `phase` started on the repo workflow or draft `workflow`.
fn phase(phase: u32, workflow: &str, at: &str) -> Value {
    json!({"type": "PhaseStarted", "v": 1, "phase": phase, "driver": {"kind": "workflow"},
        "workflow": {"id": workflow, "name": "A workflow", "start": "build",
            "steps": [{"kind": "shell", "id": "build", "command": "true"}], "edges": [], "layout": {}},
        "workflow_fingerprint":
            "eef488d62d85e0b971497fc51633a9d7ce8bf0272a58252a2188d710c7ab540d",
        "origin": {"kind": "brief"}, "input": null, "at": at})
}

#[test]
fn a_ledger_row_names_its_workflow() {
    let fixture = Fixture::new();
    let mut events = vec![phase(1, "bouncer", "2026-12-28T11:00:02Z")];
    events.extend(build_run());
    events.extend([
        phase(2, "issue-477", "2026-12-28T11:10:00Z"),
        spawned("p2/build#1", 2, "2026-12-28T11:10:01Z"),
    ]);
    fixture.log(&events);
    let workflows = |rows: &[Row]| -> Vec<Value> {
        rows.iter()
            .map(|row| serde_json::to_value(row).expect("json")["workflow"].clone())
            .collect()
    };

    let first = workflows(&fixture.update());
    // The row keeps it once the log is gone, through the ledger file.
    fs::remove_dir_all(fixture.sources().patches).expect("remove");
    let later = workflows(&fixture.update());

    assert_eq!(first, ["bouncer", "issue-477"]);
    assert_eq!(later, first);
}
