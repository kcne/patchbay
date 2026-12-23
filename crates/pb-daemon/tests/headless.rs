//! Agent and route steps through headless `claude -p` (#202), driven over the
//! socket of the built `patchbayd serve` against fake `claude` scripts
//! (`PATCHBAY_CLAUDE`) that print `stream-json` lines and record their argv and
//! stdin.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64::Engine as _;
use common::{AS_CONDUCTOR, Started, eventually, git, or_panic};
use pb_core::PatchStatus;
use pb_proto::RecordingLine;
use serde_json::Value;

const SESSION: &str = "44444444-4444-4444-8444-444444444444";

/// The shared fixture, with the fake `claude` and what it recorded in `calls/`.
struct Fixture {
    daemon: common::Fixture,
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
    claude: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::of(common::Fixture::new())
    }

    fn of(daemon: common::Fixture) -> Self {
        let (root, repo, home) = (
            daemon.root.clone(),
            daemon.repo.clone(),
            daemon.home.clone(),
        );
        or_panic(fs::create_dir(root.join("calls")), "calls dir");
        let claude = root.join("claude");
        let daemon = daemon.with_env("PATCHBAY_CLAUDE", &claude.display().to_string());
        let fixture = Self {
            daemon,
            root,
            repo,
            home,
            claude,
        };
        // A `claude` that is only the Conductor, until a test writes its own.
        fixture.fake("exit 127");
        fixture
    }

    /// The fixture, with `key=value` in the daemon's environment.
    fn with_env(mut self, key: &str, value: &str) -> Self {
        self.daemon = self.daemon.with_env(key, value);
        self
    }

    /// The fixture, with `key` left out of the daemon's environment.
    fn without_env(mut self, key: &str) -> Self {
        self.daemon = self.daemon.without_env(key);
        self
    }

    /// Writes the fake `claude`. Before `body` runs it records call `$n`'s argv
    /// (NUL-separated) in `calls/argv-$n` and its stdin in `calls/stdin-$n`.
    fn fake(&self, body: &str) {
        let calls = self.root.join("calls");
        let calls = calls.display();
        script(
            &self.claude,
            &format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = --version ]; then echo '2.1.296 (Claude Code)'; exit 0; fi\n\
                 {AS_CONDUCTOR}\
                 n=1\n\
                 while [ -e {calls}/argv-$n ]; do n=$((n+1)); done\n\
                 for a in \"$@\"; do printf '%s\\0' \"$a\"; done > {calls}/argv-$n\n\
                 cat > {calls}/stdin-$n\n\
                 {body}\n"
            ),
        );
    }

    /// Starts `workflow` and answers its asks with the lines of `input`, until
    /// the patch waits with no line left, finishes or closes.
    fn start(&self, workflow: &str, input: &str) -> Started {
        self.daemon.answer(workflow, "x", input)
    }

    /// `start`, with the patch's repo named as `folder`.
    fn start_in(&self, folder: &Path, workflow: &str, input: &str) -> Started {
        let folder = folder.display().to_string();
        self.daemon
            .answer_with_args(workflow, "x", input, &["--repo", &folder])
    }

    /// Answers the open ask with one line, which the daemon must take.
    fn reply(&self, line: &str) {
        let reply = self.daemon.reply(line);
        or_panic(reply.map_err(|refusal| refusal.message), line);
    }

    /// Ends the daemon with SIGINT, as Ctrl-C does; it exits 0 with the patch open.
    fn stop(&mut self) {
        assert_eq!(self.daemon.end_daemon("INT"), Some(0));
    }

    /// Every run's shown output, from the recordings.
    fn recorded(&self) -> String {
        let Ok(recordings) = fs::read_dir(self.home.join("recordings")) else {
            return String::new();
        };
        let mut shown = Vec::new();
        for recording in recordings.filter_map(Result::ok) {
            let text = or_panic(fs::read_to_string(recording.path()), "recording");
            // The last line may still be on its way.
            for line in text.split_inclusive('\n').filter(|l| l.ends_with('\n')) {
                let line: RecordingLine = or_panic(serde_json::from_str(line), "a recording line");
                let bytes = base64::engine::general_purpose::STANDARD.decode(&line.frame.bytes_b64);
                shown.extend(or_panic(bytes, "base64"));
            }
        }
        String::from_utf8_lossy(&shown).into_owned()
    }

    /// Waits until the runs have shown `text` `times` times.
    fn wait_shown(&self, text: &str, times: usize) {
        eventually(&format!("{times} `{text}`"), || {
            (self.recorded().matches(text).count() >= times).then_some(())
        });
    }

    /// Waits until the log holds an event of `event_type`: an ask can be open
    /// before the run that raised it has ended.
    fn wait_event(&self, event_type: &str) {
        let log = self
            .home
            .join("patches")
            .join(self.patch_id())
            .join("log.jsonl");
        let wanted = format!("\"type\":\"{event_type}\"");
        eventually(event_type, || {
            fs::read_to_string(&log)
                .is_ok_and(|text| text.contains(&wanted) && text.ends_with('\n'))
                .then_some(())
        });
    }

    fn wait_status(&self, status: PatchStatus) {
        eventually(&format!("the patch is {status:?}"), || {
            (self.daemon.summary().status == status).then_some(())
        });
    }

    /// A skill folder with a `SKILL.md` at `<base>/<name>`, made on disk only.
    fn skill_at(&self, base: &Path, name: &str) -> PathBuf {
        let folder = base.join(name);
        or_panic(fs::create_dir_all(&folder), "skill folder");
        or_panic(fs::write(folder.join("SKILL.md"), "# skill\n"), "SKILL.md");
        folder
    }

    /// The checkout's `project:` skill `name`, committed so worktrees have it.
    fn committed_skill(&self, name: &str) -> PathBuf {
        let folder = self.skill_at(&self.repo.join(".claude/skills"), name);
        git(&self.repo, &["add", "."]);
        git(&self.repo, &["commit", "-q", "-m", "skill"]);
        folder
    }

    /// The person's `library:` skill `name`, under the daemon's `HOME`.
    fn library_skill(&self, name: &str) -> PathBuf {
        self.skill_at(&self.root.join("login/.patchbay/skills"), name)
    }

    fn patch_id(&self) -> String {
        let dirs = or_panic(fs::read_dir(self.home.join("patches")), "patches dir");
        let names: Vec<String> = dirs
            .map(|dir| or_panic(dir, "patch dir").file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 1, "one patch: {names:?}");
        names[0].clone()
    }

    fn log(&self) -> Vec<Value> {
        let path = self.home.join("patches").join(self.patch_id());
        let text = or_panic(fs::read_to_string(path.join("log.jsonl")), "log.jsonl");
        text.lines()
            .map(|line| or_panic(serde_json::from_str(line), "a JSON line"))
            .collect()
    }

    /// The log, or `None` while its last line is still being written.
    fn whole_log(&self) -> Option<Vec<Value>> {
        let path = self.home.join("patches").join(self.patch_id());
        let text = fs::read_to_string(path.join("log.jsonl")).ok()?;
        if !text.ends_with('\n') {
            return None;
        }
        text.lines()
            .map(|line| serde_json::from_str(line).ok())
            .collect()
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

    fn stdin(&self, n: u32) -> String {
        let path = self.root.join("calls").join(format!("stdin-{n}"));
        or_panic(fs::read_to_string(path), "stdin")
    }

    fn calls(&self) -> usize {
        let dir = or_panic(fs::read_dir(self.root.join("calls")), "calls dir");
        dir.filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("argv-"))
            .count()
    }
}

/// One agent step `work`, no edges.
const AGENT: &str = "name = \"Work\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\n";

/// A route step `triage` that goes to the shell step `small` or `big`.
const ROUTE: &str = r#"
name = "Triage"
start = "triage"

[[step]]
id = "triage"
kind = "route"
harness = "claude-code"
mode = "headless"

[[step]]
id = "small"
kind = "shell"
command = "true"

[[step]]
id = "big"
kind = "shell"
command = "true"

[[edge]]
from = "triage"
to = "small"
on = "small"

[[edge]]
from = "triage"
to = "big"
on = "big"
"#;

/// The `stream-json` init line a fake prints.
fn init_line(session: &str) -> String {
    format!(
        "printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"{session}\",\"claude_code_version\":\"2.1.296\",\"cwd\":\"/work\"}}'"
    )
}

/// Shell that writes a handoff with a filled section to `$PATCHBAY_HANDOFF`.
const WRITE_HANDOFF: &str = "mkdir -p \"$(dirname \"$PATCHBAY_HANDOFF\")\"\nprintf '## Summary\\nDone.\\n' > \"$PATCHBAY_HANDOFF\"";

/// Shell that writes a report of `outcome` for the run `run` (a shell word,
/// e.g. `"$PATCHBAY_RUN"`) next to the handoff.
fn report_shell(run: &str, outcome: &str) -> String {
    format!(
        "printf '{{\"run\":\"%s\",\"outcome\":\"%s\"}}' {run} {outcome} > \"$PATCHBAY_HANDOFF.outcome.json\""
    )
}

fn script(path: &Path, text: &str) {
    or_panic(fs::write(path, text), "script");
    or_panic(
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)),
        "chmod",
    );
}

/// The start and every answer line were taken.
/// `path` as the run settings write it in a hook command: plain where every
/// character is safe for `sh`, single-quoted otherwise. Tests run both under a
/// folder with a space (a Patchbay worktree) and under a plain one (CI).
fn as_sh_word(path: &Path) -> String {
    let path = path.to_string_lossy();
    let plain = path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c));
    if plain {
        path.into_owned()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

fn assert_ran(started: &Started) {
    assert!(
        started.refused.is_none() && started.refusals.is_empty(),
        "{started:?}"
    );
}

/// `patch.start`'s refusal, which wrote no patch.
fn refusal(fixture: &Fixture, started: &Started) -> String {
    let Some(refused) = &started.refused else {
        panic!("patch.start was taken: {started:?}");
    };
    let written = fs::read_dir(fixture.home.join("patches")).map_or(0, |dir| dir.count());
    assert_eq!(written, 0, "{}", refused.message);
    refused.message.clone()
}

fn of_type<'a>(log: &'a [Value], event_type: &str) -> Vec<&'a Value> {
    log.iter()
        .filter(|event| event["type"] == event_type)
        .collect()
}

fn types(log: &[Value]) -> Vec<String> {
    log.iter()
        .map(|event| event["type"].as_str().unwrap_or_default().to_string())
        .collect()
}

fn position(log: &[Value], event_type: &str) -> usize {
    log.iter()
        .position(|event| event["type"] == event_type)
        .unwrap_or_else(|| panic!("no {event_type}: {:?}", types(log)))
}

#[test]
fn session_id_from_init_becomes_session_started() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let log = fixture.log();
    let bound = of_type(&log, "SessionBound");
    assert_eq!(bound.len(), 1, "{:?}", types(&log));
    assert_eq!(bound[0]["session"], SESSION);
    assert_eq!(bound[0]["harness"], "claude-code");
    assert_eq!(bound[0]["version"], "2.1.296");
    assert!(position(&log, "SessionBound") < position(&log, "RunDone"));
}

#[test]
fn exit_zero_goes_to_the_gate_with_any_report() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{WRITE_HANDOFF}\n{}",
        report_shell("\"$PATCHBAY_RUN\"", "big")
    ));

    let output = fixture.start(ROUTE, "");

    assert_ran(&output);
    let log = fixture.log();
    assert_eq!(
        of_type(&log, "OutcomeReported").len(),
        1,
        "{:?}",
        types(&log)
    );
    assert!(position(&log, "OutcomeReported") < position(&log, "RunDone"));
    assert_eq!(of_type(&log, "RunDone")[0]["key"], "p1/triage#1");
    assert_eq!(of_type(&log, "RunDone")[0]["outcome"], "big");
    assert_eq!(of_type(&log, "EdgeTaken").len(), 1, "{:?}", types(&log));
    assert_eq!(of_type(&log, "RunDone").len(), 2, "big ran too");
}

#[test]
fn report_for_another_run_is_no_report() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{WRITE_HANDOFF}\n{}",
        report_shell("p9/other#1", "fail")
    ));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let log = fixture.log();
    assert!(
        of_type(&log, "OutcomeReported").is_empty(),
        "{:?}",
        types(&log)
    );
    assert_eq!(of_type(&log, "RunDone")[0]["outcome"], "success");
}

#[test]
fn nonzero_exit_makes_the_run_exited() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{WRITE_HANDOFF}\n{}\nexit 1",
        report_shell("\"$PATCHBAY_RUN\"", "success")
    ));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunExited").len(), 1, "{:?}", types(&log));
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    assert_eq!(of_type(&log, "AskOpened")[0]["why"]["kind"], "exited");
}

#[test]
fn an_agent_exit_code_reaches_its_exited_ask() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{WRITE_HANDOFF}\n{}\nexit 3",
        report_shell("\"$PATCHBAY_RUN\"", "success")
    ));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunExited")[0]["exit"], 3, "{log:?}");
    let text = of_type(&log, "AskOpened")[0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(text.contains("exited (3) before it was done"), "{text}");
}

#[test]
fn missing_claude_fails_the_run_want() {
    let fixture = Fixture::new();
    fixture.fake("true");
    let flow = format!(
        "name = \"Prep\"\nstart = \"prep\"\n\n[[step]]\nid = \"prep\"\nkind = \"shell\"\ncommand = \"rm {}\"\n\n[[step]]\nid = \"work\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\n\n[[edge]]\nfrom = \"prep\"\nto = \"work\"\n",
        fixture.claude.display()
    );

    let output = fixture.start(&flow, "");

    assert_ran(&output);
    let log = fixture.log();
    let failed = of_type(&log, "EffectFailed");
    assert_eq!(failed.len(), 1, "{:?}", types(&log));
    assert_eq!(failed[0]["want"], "run");
    let asks = of_type(&log, "AskOpened");
    assert_eq!(
        asks.last().map(|ask| &ask["why"]["kind"]),
        Some(&Value::from("failed"))
    );
    assert_eq!(of_type(&log, "TerminalStarted").len(), 1, "only prep's");
    assert_eq!(output.open[0].why.as_deref(), Some("failed(run)"));
}

#[test]
fn start_refuses_agent_steps_without_claude() {
    let fixture = Fixture::new();
    let missing = fixture.root.join("no-such-claude");
    let fixture = fixture.with_env("PATCHBAY_CLAUDE", &missing.display().to_string());

    let output = fixture.start(AGENT, "");

    let message = refusal(&fixture, &output);
    assert!(message.contains("claude"), "{message}");
}

#[test]
fn a_headless_run_gets_the_cores_for_its_builds_and_tests() {
    let fixture = Fixture::new();
    let seen = fixture.root.join("jobs");
    fixture.fake(&format!(
        "{}\nprintf '%s %s' \"$CARGO_BUILD_JOBS\" \"$NEXTEST_TEST_THREADS\" > {}\n{WRITE_HANDOFF}",
        init_line(SESSION),
        seen.display()
    ));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    // One patch running has the whole machine, but never under 2.
    let cores = std::thread::available_parallelism().map_or(2, |cores| cores.get().max(2));
    let jobs = or_panic(fs::read_to_string(&seen), "jobs");
    assert_eq!(jobs, format!("{cores} {cores}"));
}

#[test]
fn continue_on_an_exited_run_resumes_its_session() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\nif [ $n = 1 ]; then exit 1; fi\n{WRITE_HANDOFF}",
        init_line(SESSION)
    ));

    let output = fixture.start(AGENT, "continue\n");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 2);
    let argv = fixture.argv(2);
    assert_eq!(argv[..3], ["-p", "--resume", SESSION], "{argv:?}");
    assert_eq!(
        argv[argv.len() - 2..],
        ["--", "Carry on where you left off."]
    );
    let log = fixture.log();
    let started = of_type(&log, "TerminalStarted");
    assert_eq!(started[0]["key"], started[1]["key"]);
}

#[test]
fn continue_on_a_done_run_resumes_its_session() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\n{WRITE_HANDOFF}\n{}",
        init_line(SESSION),
        report_shell("\"$PATCHBAY_RUN\"", "fail")
    ));

    let output = fixture.start(AGENT, "continue\n");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 2);
    let argv = fixture.argv(2);
    assert_eq!(argv[..2], ["-p", "--resume"], "{argv:?}");
    assert_eq!(argv[2], SESSION);
    assert!(!argv.contains(&"--fork-session".to_string()), "{argv:?}");
    let log = fixture.log();
    let keys: Vec<&Value> = of_type(&log, "TerminalStarted")
        .into_iter()
        .map(|started| &started["key"])
        .collect();
    assert_ne!(keys[0], keys[1], "a new run: {keys:?}");
}

/// `impl` goes to the shell step `tc`, which fails back into `impl` on the
/// same session.
const CONTINUE_EDGE: &str = r#"
name = "Loop"
start = "impl"

[[step]]
id = "impl"
kind = "agent"
harness = "claude-code"
mode = "headless"
max_runs = 2

[[step]]
id = "tc"
kind = "shell"
command = "echo typecheck broke; false"

[[step]]
id = "done"
kind = "shell"
command = "true"

[[edge]]
from = "impl"
to = "tc"

[[edge]]
from = "tc"
to = "done"

[[edge]]
from = "tc"
to = "impl"
on = "fail"
session = "continue"
"#;

#[test]
fn a_continue_edge_resumes_the_session_with_the_handoff_that_sent_it_back() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\n{WRITE_HANDOFF}\n{}",
        init_line(SESSION),
        report_shell("\"$PATCHBAY_RUN\"", "success")
    ));

    let output = fixture.start(CONTINUE_EDGE, "");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 2);
    let argv = fixture.argv(2);
    assert_eq!(argv[..3], ["-p", "--resume", SESSION], "{argv:?}");
    let message = &argv[argv.len() - 1];
    assert!(message.contains("typecheck broke"), "{message}");
    assert!(message.contains("run: p1/tc#1"), "{message}");
}

#[test]
fn a_continue_past_a_cap_on_a_continue_edge_quotes_the_handoff_that_sent_it_back() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\n{WRITE_HANDOFF}\n{}",
        init_line(SESSION),
        report_shell("\"$PATCHBAY_RUN\"", "success")
    ));
    let flow = CONTINUE_EDGE.replace("max_runs = 2", "max_runs = 1");

    let output = fixture.start(&flow, "continue\n");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 2);
    let argv = fixture.argv(2);
    assert_eq!(argv[..3], ["-p", "--resume", SESSION], "{argv:?}");
    let message = &argv[argv.len() - 1];
    assert!(message.contains("typecheck broke"), "{message}");
    assert!(message.contains("run: p1/tc#1"), "{message}");
}

#[test]
fn stop_during_a_headless_turn_records_no_end() {
    let mut fixture = Fixture::new();
    let pid = fixture.root.join("pid");
    fixture.fake(&format!(
        "echo $$ > {}\n{}\nprintf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"working\"}}]}}}}'\nsleep 30",
        pid.display(),
        init_line(SESSION)
    ));
    fixture.daemon.open(AGENT, "x");
    fixture.wait_shown("working", 1);

    fixture.stop();

    let log = fixture.log();
    assert!(of_type(&log, "RunExited").is_empty(), "{:?}", types(&log));
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    let pid = or_panic(fs::read_to_string(&pid), "pid file")
        .trim()
        .to_string();
    let alive = or_panic(
        Command::new("kill")
            .args(["-0", "--", &format!("-{pid}")])
            .stderr(Stdio::null())
            .status(),
        "kill",
    );
    assert!(!alive.success(), "the process group {pid} is gone");
}

#[test]
fn start_refuses_a_missing_skill_on_an_agent_step() {
    let fixture = Fixture::new();
    fixture.fake("true");
    let flow = "name = \"Skill\"\nstart = \"plan\"\n\n[[step]]\nid = \"plan\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\nskill = \"project:x\"\n";

    let output = fixture.start(flow, "");

    let message = refusal(&fixture, &output);
    assert!(message.contains("plan"), "{message}");
}

#[test]
fn headless_turn_shows_assistant_text_and_tool_lines() {
    let fixture = Fixture::new();
    let assistant = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Fixing the bug"},{"type":"tool_use","id":"t1","name":"Edit","input":{"file_path":"src/a.rs","old_string":"a","new_string":"b"}}]}}"#;
    fixture.fake(&format!(
        "{}\nprintf '%s\\n' '{assistant}'\n{WRITE_HANDOFF}",
        init_line(SESSION)
    ));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let said = fixture.recorded();
    assert!(said.contains("Fixing the bug"), "{said}");
    assert!(said.contains("▸ Edit src/a.rs"), "{said}");
    assert!(!said.contains("\"type\""), "no raw JSON: {said}");
}

#[test]
fn claude_gets_stdin_from_dev_null() {
    let fixture = Fixture::of(common::Fixture::new().with_stdin("this is for the asks\n"));
    fixture.fake(WRITE_HANDOFF);

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    assert_eq!(fixture.stdin(1), "");
}

// qa: edge cases beyond the acceptance tests.

/// An agent step `first` whose done run leads to agent step `second`.
const TWO_AGENTS: &str = "name = \"Two\"\nstart = \"first\"\n\n[[step]]\nid = \"first\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\n\n[[step]]\nid = \"second\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\n\n[[edge]]\nfrom = \"first\"\nto = \"second\"\n";

fn ask_kinds(log: &[Value]) -> Vec<String> {
    of_type(log, "AskOpened")
        .iter()
        .map(|ask| ask["why"]["kind"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[test]
fn qa_retry_after_a_failed_run_starts_claude() {
    let fixture = Fixture::new();
    fixture.fake(WRITE_HANDOFF);
    let kept = fixture.root.join("claude.kept");
    let flow = format!(
        "name = \"Prep\"\nstart = \"prep\"\n\n[[step]]\nid = \"prep\"\nkind = \"shell\"\ncommand = \"mv {} {}\"\n\n[[step]]\nid = \"work\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\n\n[[edge]]\nfrom = \"prep\"\nto = \"work\"\n",
        fixture.claude.display(),
        kept.display()
    );
    let started = fixture.start(&flow, "");
    assert_eq!(started.open[0].why.as_deref(), Some("failed(run)"));
    or_panic(fs::rename(&kept, &fixture.claude), "put claude back");

    fixture.reply("continue");

    assert_eq!(fixture.calls(), 1);
    let log = fixture.log();
    let done: Vec<&Value> = of_type(&log, "RunDone")
        .into_iter()
        .map(|done| &done["key"])
        .collect();
    assert_eq!(done.len(), 2, "prep and work: {:?}", types(&log));
}

#[test]
fn qa_route_step_with_no_report_asks_for_one() {
    let fixture = Fixture::new();
    fixture.fake(WRITE_HANDOFF);

    let output = fixture.start(ROUTE, "");

    assert_ran(&output);
    let log = fixture.log();
    assert!(of_type(&log, "RunExited").is_empty(), "{:?}", types(&log));
    assert_eq!(of_type(&log, "RunDone")[0]["outcome"], Value::Null);
    assert!(of_type(&log, "EdgeTaken").is_empty(), "{:?}", types(&log));
    assert_eq!(ask_kinds(&log), ["no-report"], "{:?}", types(&log));
}

#[test]
fn qa_route_outcome_no_edge_names_is_no_report() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{WRITE_HANDOFF}\n{}",
        report_shell("\"$PATCHBAY_RUN\"", "medium")
    ));

    let output = fixture.start(ROUTE, "");

    assert_ran(&output);
    let log = fixture.log();
    assert!(
        of_type(&log, "OutcomeReported").is_empty(),
        "{:?}",
        types(&log)
    );
    assert_eq!(of_type(&log, "RunDone")[0]["outcome"], Value::Null);
    assert!(of_type(&log, "EdgeTaken").is_empty(), "{:?}", types(&log));
    assert_eq!(ask_kinds(&log), ["no-report"], "{:?}", types(&log));
}

#[test]
fn qa_agent_reporting_fail_is_done_with_fail() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{WRITE_HANDOFF}\n{}",
        report_shell("\"$PATCHBAY_RUN\"", "fail")
    ));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let log = fixture.log();
    assert_eq!(
        of_type(&log, "OutcomeReported").len(),
        1,
        "{:?}",
        types(&log)
    );
    assert_eq!(of_type(&log, "RunDone")[0]["outcome"], "fail");
}

#[test]
fn qa_clean_exit_without_a_handoff_asks_no_report() {
    let fixture = Fixture::new();
    fixture.fake(&init_line(SESSION));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunDone")[0]["outcome"], Value::Null);
    assert_eq!(ask_kinds(&log), ["no-report"], "{:?}", types(&log));
}

#[test]
fn qa_claude_killed_by_a_signal_makes_the_run_exited() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\n{WRITE_HANDOFF}\n{}\nkill -KILL $$",
        init_line(SESSION),
        report_shell("\"$PATCHBAY_RUN\"", "success")
    ));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunExited").len(), 1, "{:?}", types(&log));
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
    assert_eq!(ask_kinds(&log), ["exited"]);
}

#[test]
fn qa_continue_twice_on_exited_runs_keeps_resuming_the_session() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\nif [ $n -lt 3 ]; then exit 1; fi\n{WRITE_HANDOFF}",
        init_line(SESSION)
    ));

    let output = fixture.start(AGENT, "continue\ncontinue\n");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 3);
    for n in [2, 3] {
        let argv = fixture.argv(n);
        assert_eq!(argv[..3], ["-p", "--resume", SESSION], "call {n}: {argv:?}");
    }
    let log = fixture.log();
    assert_eq!(of_type(&log, "SessionBound").len(), 1, "{:?}", types(&log));
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn qa_continue_with_a_note_sends_the_note() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\nif [ $n = 1 ]; then exit 1; fi\n{WRITE_HANDOFF}",
        init_line(SESSION)
    ));

    let output = fixture.start(AGENT, "continue look at the tests\n");

    assert_ran(&output);
    let argv = fixture.argv(2);
    assert_eq!(
        argv[argv.len() - 2..],
        ["--", "look at the tests"],
        "{argv:?}"
    );
}

#[test]
fn qa_fresh_run_gets_its_own_session_id_and_message() {
    let fixture = Fixture::new();
    fixture.fake(WRITE_HANDOFF);

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let argv = fixture.argv(1);
    assert_eq!(argv[..2], ["-p", "--session-id"], "{argv:?}");
    assert!(argv[2].len() == 36, "a uuid: {argv:?}");
    assert_eq!(argv[argv.len() - 2], "--", "{argv:?}");
    assert!(
        argv[argv.len() - 1].contains("$PATCHBAY_HANDOFF"),
        "{argv:?}"
    );
}

#[test]
fn qa_next_fresh_run_gets_the_previous_handoff() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{WRITE_HANDOFF}\nprintf 'Found the bug in parser %s.\\n' $n >> \"$PATCHBAY_HANDOFF\""
    ));

    let output = fixture.start(TWO_AGENTS, "");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 2);
    let first = fixture.argv(1);
    let second = fixture.argv(2);
    let message = &second[second.len() - 1];
    assert!(message.contains("Found the bug in parser 1."), "{message}");
    assert!(
        !first[first.len() - 1].contains("Previous handoff"),
        "{first:?}"
    );
}

#[test]
fn qa_route_run_gets_its_outcomes_and_run_env() {
    let fixture = Fixture::new();
    let env_file = fixture.root.join("env");
    fixture.fake(&format!(
        "printf '%s|%s\\n' \"$PATCHBAY_OUTCOMES\" \"$PATCHBAY_RUN\" > {}\n{WRITE_HANDOFF}\n{}",
        env_file.display(),
        report_shell("\"$PATCHBAY_RUN\"", "small")
    ));

    let output = fixture.start(ROUTE, "");

    assert_ran(&output);
    let env = or_panic(fs::read_to_string(&env_file), "env file");
    assert_eq!(env.trim(), "small,big|p1/triage#1");
}

#[test]
fn qa_claude_runs_in_the_patch_worktree() {
    let fixture = Fixture::new();
    let pwd = fixture.root.join("pwd");
    fixture.fake(&format!("pwd -P > {}\n{WRITE_HANDOFF}", pwd.display()));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let pwd = or_panic(fs::read_to_string(&pwd), "pwd").trim().to_string();
    assert_ne!(
        Path::new(&pwd),
        fixture.repo.as_path(),
        "not the repo itself"
    );
    let log = fixture.log();
    let opened = &of_type(&log, "PatchOpened")[0];
    let workdir = opened["workdir"]["path"].as_str().unwrap_or_default();
    let workdir = or_panic(Path::new(workdir).canonicalize(), "workdir");
    assert_eq!(Path::new(&pwd), workdir, "{opened}");
}

#[test]
fn qa_relative_patchbay_claude_is_found_from_the_daemon_folder() {
    // The daemon runs in the fixture root.
    let fixture = Fixture::new().with_env("PATCHBAY_CLAUDE", "./claude");
    fixture.fake(WRITE_HANDOFF);
    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 1);
    assert_eq!(of_type(&fixture.log(), "RunDone").len(), 1);
}

#[test]
fn qa_claude_is_found_on_the_path() {
    let fixture = Fixture::new();
    fixture.fake(WRITE_HANDOFF);
    let path = format!("{}:/usr/bin:/bin", fixture.root.display());
    let fixture = fixture
        .without_env("PATCHBAY_CLAUDE")
        .with_env("PATH", &path);

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 1);
}

#[test]
fn qa_start_refuses_a_claude_that_is_not_executable() {
    let fixture = Fixture::new();
    fixture.fake(WRITE_HANDOFF);
    or_panic(
        fs::set_permissions(&fixture.claude, fs::Permissions::from_mode(0o644)),
        "chmod",
    );

    let output = fixture.start(AGENT, "");

    refusal(&fixture, &output);
}

#[test]
fn qa_a_shell_only_patch_without_claude_is_stuck_on_its_conductor() {
    let fixture = Fixture::new();
    let missing = fixture.root.join("no-such-claude");
    let fixture = fixture.with_env("PATCHBAY_CLAUDE", &missing.display().to_string());

    fixture.daemon.open(
        "name = \"Sh\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"shell\"\ncommand = \"true\"\n",
        "x",
    );

    let stuck = eventually("the patch is stuck", || fixture.daemon.summary().stuck);
    assert!(stuck.error.contains("Conductor"), "{}", stuck.error);
}

#[test]
fn start_refuses_a_missing_skill_on_a_route_step() {
    let fixture = Fixture::new();
    fixture.fake("true");
    let flow = ROUTE.replace(
        "kind = \"route\"\nharness = \"claude-code\"",
        "kind = \"route\"\nharness = \"claude-code\"\nskill = \"project:x\"",
    );

    let output = fixture.start(&flow, "");

    let message = refusal(&fixture, &output);
    assert!(message.contains("triage"), "{message}");
}

#[test]
fn qa_a_huge_stream_line_is_read_and_not_shown() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\nprintf '{{\"type\":\"user\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\"'\nhead -c 3000000 /dev/zero | tr '\\0' a\nprintf '\"}}]}}}}\\n'\n{WRITE_HANDOFF}",
        init_line(SESSION)
    ));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    assert_eq!(of_type(&fixture.log(), "RunDone").len(), 1);
    assert!(
        !fixture.recorded().contains("aaaaaaaa"),
        "the tool result is not shown"
    );
}

#[test]
fn qa_stderr_and_plain_lines_are_passed_through() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "echo 'plain words' \necho 'trouble ahead' >&2\n{WRITE_HANDOFF}"
    ));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let shown = fixture.recorded();
    assert!(shown.contains("plain words"), "{shown}");
    assert!(shown.contains("trouble ahead"), "{shown}");
}

#[test]
fn qa_killed_daemon_then_continue_resumes_the_bound_session() {
    let mut fixture = Fixture::new();
    let pid = fixture.root.join("pid");
    fixture.fake(&format!(
        "{}\nif [ $n = 1 ]; then echo $$ > {}; printf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"working\"}}]}}}}'; exec sleep 30; fi\n{WRITE_HANDOFF}",
        init_line(SESSION),
        pid.display()
    ));
    fixture.daemon.open(AGENT, "x");
    fixture.wait_shown("working", 1);
    assert_eq!(fixture.daemon.end_daemon("KILL"), None);
    let pid = or_panic(fs::read_to_string(&pid), "pid file")
        .trim()
        .to_string();
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .status();

    fixture.daemon.restart();
    fixture.wait_status(PatchStatus::Finished);

    let argv = fixture.argv(2);
    assert_eq!(argv[..3], ["-p", "--resume", SESSION], "{argv:?}");
    let log = fixture.log();
    assert_eq!(ask_kinds(&log)[0], "exited", "{:?}", types(&log));
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn qa_stop_before_init_then_continue_runs_the_step_again() {
    let mut fixture = Fixture::new();
    fixture.fake(&format!(
        "if [ $n = 1 ]; then echo ready; exec sleep 30; fi\n{}\n{WRITE_HANDOFF}",
        init_line(SESSION)
    ));
    fixture.daemon.open(AGENT, "x");
    fixture.wait_shown("ready", 1);
    fixture.stop();

    fixture.daemon.restart();
    fixture.wait_status(PatchStatus::Finished);

    assert_eq!(fixture.calls(), 2, "{:?}", types(&fixture.log()));
    let log = fixture.log();
    let started = of_type(&log, "TerminalStarted");
    assert_eq!(started.len(), 2, "{:?}", types(&log));
    assert_eq!(started[0]["key"], started[1]["key"]);
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

/// A login shell that counts its runs in `logins` before it reads the
/// environment as `/bin/sh` would.
fn counting_shell(fixture: &Fixture) -> (PathBuf, PathBuf) {
    let shell = fixture.root.join("login-sh");
    let logins = fixture.root.join("logins");
    script(
        &shell,
        &format!(
            "#!/bin/sh\necho x >> {}\nexec /bin/sh \"$@\"\n",
            logins.display()
        ),
    );
    (shell, logins)
}

fn logins(path: &Path) -> usize {
    fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

#[test]
fn shell_and_agent_steps_read_the_login_shell_once() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    let (shell, counted) = counting_shell(&fixture);
    let fixture = fixture.with_env("SHELL", &shell.display().to_string());

    let output = fixture.start(
        "name = \"Both\"\nstart = \"prep\"\n\n[[step]]\nid = \"prep\"\nkind = \"shell\"\ncommand = \"true\"\n\n[[step]]\nid = \"work\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\n\n[[edge]]\nfrom = \"prep\"\nto = \"work\"\n",
        "",
    );

    assert_ran(&output);
    assert_eq!(of_type(&fixture.log(), "RunDone").len(), 2);
    assert_eq!(logins(&counted), 1);
}

#[test]
fn resume_of_a_shell_only_patch_reads_the_login_shell_once_for_its_conductor() {
    let fixture = Fixture::new();
    let (shell, counted) = counting_shell(&fixture);
    fixture.fake("true");
    let path = format!("{}:/usr/bin:/bin", fixture.root.display());
    let mut fixture = fixture
        .without_env("PATCHBAY_CLAUDE")
        .with_env("PATH", &path);
    let output = fixture.start(
        "name = \"Sh\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"shell\"\ncommand = \"exit 1\"\n",
        "",
    );
    assert_eq!(ask_kinds(&fixture.log()).len(), 1, "{output:?}");
    let _ = fs::remove_file(&counted);
    fixture = fixture.with_env("SHELL", &shell.display().to_string());

    fixture.daemon.restart();

    // Refused by the patch's actor, which has carried it as far as it goes by then.
    assert!(fixture.daemon.reply("goto nowhere").is_err());
    assert_eq!(fixture.daemon.open_asks().len(), 1);
    assert_eq!(logins(&counted), 1, "the Conductor's, and no step's");
}

#[test]
fn qa_resume_of_an_agent_patch_finds_claude_on_the_path_with_one_login_read() {
    let mut fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\nif [ $n = 1 ]; then exit 1; fi\n{WRITE_HANDOFF}",
        init_line(SESSION)
    ));
    let output = fixture.start(AGENT, "");
    assert_eq!(ask_kinds(&fixture.log()), ["exited"], "{output:?}");
    let (shell, counted) = counting_shell(&fixture);

    let path = format!("{}:/usr/bin:/bin", fixture.root.display());
    fixture = fixture
        .without_env("PATCHBAY_CLAUDE")
        .with_env("PATH", &path)
        .with_env("SHELL", &shell.display().to_string());

    fixture.daemon.restart();
    fixture.reply("continue");

    assert_eq!(fixture.calls(), 2);
    assert_eq!(of_type(&fixture.log(), "RunDone").len(), 1);
    assert_eq!(logins(&counted), 1);
}

/// One agent step `work` with `skill`, no edges.
fn skill_flow(skill: &str) -> String {
    format!("{AGENT}skill = \"{skill}\"\n")
}

#[test]
fn start_refuses_a_missing_skill() {
    let fixture = Fixture::new();
    fixture.fake("true");

    let output = fixture.start(&skill_flow("project:review"), "");

    let message = refusal(&fixture, &output);
    assert!(message.contains("work"), "{message}");
    assert!(message.contains(".claude/skills/review"), "{message}");
    assert!(!fixture.home.join("patches").exists());
    assert!(!fixture.home.join("worktrees").exists());
    assert_eq!(git_out(&fixture.repo, &["branch", "--list", "pb/*"]), "");
    assert_eq!(fixture.calls(), 0);
}

#[test]
fn folder_without_skill_md_is_missing() {
    let fixture = Fixture::new();
    fixture.fake("true");
    or_panic(
        fs::create_dir_all(fixture.repo.join(".claude/skills/review")),
        "empty skill folder",
    );

    let output = fixture.start(&skill_flow("project:review"), "");

    refusal(&fixture, &output);
    assert!(!fixture.home.join("patches").exists());
}

#[test]
fn run_plugin_is_written_to_the_run_folder_and_passed() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    fixture.committed_skill("review");
    let flow = format!("{}prompt = \"the diff\"\n", skill_flow("project:review"));

    let output = fixture.start(&flow, "");

    assert_ran(&output);
    let plugin = fixture
        .home
        .join("patches")
        .join(fixture.patch_id())
        .join("runs/01-work-r1/plugin");
    let manifest = or_panic(
        fs::read_to_string(plugin.join(".claude-plugin/plugin.json")),
        "plugin.json",
    );
    assert!(manifest.contains("patchbay-worker"), "{manifest}");
    let linked = or_panic(fs::read_link(plugin.join("skills/review")), "skill link");
    assert!(linked.ends_with(".claude/skills/review"), "{linked:?}");
    assert!(linked.join("SKILL.md").is_file());
    let argv = fixture.argv(1);
    let at = or_panic(
        argv.iter()
            .position(|arg| arg == "--plugin-dir")
            .ok_or("no --plugin-dir"),
        "argv",
    );
    assert_eq!(argv[at + 1], plugin.display().to_string(), "{argv:?}");
    let message = &argv[argv.len() - 1];
    assert!(
        message.starts_with("/patchbay-worker:review the diff"),
        "{message}"
    );
}

#[test]
fn uncommitted_project_skill_runs_from_the_checkout() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    let skill = fixture.skill_at(&fixture.repo.join(".claude/skills"), "review");

    let output = fixture.start(&skill_flow("project:review"), "");

    assert_ran(&output);
    let plugin = fixture
        .home
        .join("patches")
        .join(fixture.patch_id())
        .join("runs/01-work-r1/plugin");
    let linked = or_panic(fs::read_link(plugin.join("skills/review")), "skill link");
    assert_eq!(linked, skill);
    assert_eq!(of_type(&fixture.log(), "TerminalStarted").len(), 1);
}

#[test]
fn workdir_copy_of_a_skill_wins() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    fixture.committed_skill("review");
    let flow = format!(
        "name = \"Edit\"\nstart = \"edit\"\n\n[[step]]\nid = \"edit\"\nkind = \"shell\"\ncommand = \"echo more >> .claude/skills/review/SKILL.md\"\n\n{}\n[[edge]]\nfrom = \"edit\"\nto = \"work\"\n",
        skill_flow("project:review").replacen("name = \"Work\"\nstart = \"work\"\n\n", "", 1)
    );

    let output = fixture.start(&flow, "");

    assert_ran(&output);
    let plugin = fixture
        .home
        .join("patches")
        .join(fixture.patch_id())
        .join("runs/02-work-r1/plugin");
    let linked = or_panic(fs::read_link(plugin.join("skills/review")), "skill link");
    assert!(
        linked.starts_with(fixture.home.join("worktrees")),
        "{linked:?}"
    );
}

#[test]
fn skill_gone_later_fails_the_run_want() {
    let fixture = Fixture::new();
    fixture.fake("true");
    let skill = fixture.library_skill("tidy");
    let flow = format!(
        "name = \"Prep\"\nstart = \"prep\"\n\n[[step]]\nid = \"prep\"\nkind = \"shell\"\ncommand = \"rm -rf {}\"\n\n[[step]]\nid = \"work\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\nskill = \"library:tidy\"\n\n[[edge]]\nfrom = \"prep\"\nto = \"work\"\n",
        skill.display()
    );

    let output = fixture.start(&flow, "");

    assert_ran(&output);
    let log = fixture.log();
    let failed = of_type(&log, "EffectFailed");
    assert_eq!(failed.len(), 1, "{:?}", types(&log));
    assert_eq!(failed[0]["want"], "run");
    let error = failed[0]["error"].as_str().unwrap_or_default();
    assert!(error.contains(".patchbay/skills/tidy"), "{error}");
    let asks = of_type(&log, "AskOpened");
    assert_eq!(
        asks.last().map(|ask| &ask["why"]["kind"]),
        Some(&Value::from("failed"))
    );
    assert_eq!(of_type(&log, "TerminalStarted").len(), 1, "only prep's");
    assert_eq!(fixture.calls(), 0);
}

#[test]
fn unwritable_plugin_folder_fails_the_run_want() {
    let fixture = Fixture::new();
    fixture.fake("true");
    fixture.library_skill("tidy");
    // A file where the patch's `runs/` folder goes: the plugin can't be written.
    let flow = format!(
        "name = \"Prep\"\nstart = \"prep\"\n\n[[step]]\nid = \"prep\"\nkind = \"shell\"\ncommand = \"for d in {}/patches/*; do : > $d/runs; done\"\n\n[[step]]\nid = \"work\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\nskill = \"library:tidy\"\n\n[[edge]]\nfrom = \"prep\"\nto = \"work\"\n",
        fixture.home.display()
    );

    let output = fixture.start(&flow, "");

    assert_ran(&output);
    let log = fixture.log();
    let failed = of_type(&log, "EffectFailed");
    assert_eq!(failed.len(), 1, "{:?}", types(&log));
    assert_eq!(failed[0]["want"], "run");
    let error = failed[0]["error"].as_str().unwrap_or_default();
    assert!(error.contains("couldn't write the plugin"), "{error}");
    let asks = of_type(&log, "AskOpened");
    assert_eq!(
        asks.last().map(|ask| &ask["why"]["kind"]),
        Some(&Value::from("failed"))
    );
    assert_eq!(fixture.calls(), 0);
}

fn git_out(dir: &Path, args: &[&str]) -> String {
    let output = or_panic(
        Command::new("git").arg("-C").arg(dir).args(args).output(),
        "git did not run",
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

// qa (#209): attacks on the skill invariants beyond the acceptance tests.

/// The folder after `--plugin-dir` in `argv`, if any.
fn plugin_arg(argv: &[String]) -> Option<PathBuf> {
    let at = argv.iter().position(|arg| arg == "--plugin-dir")?;
    argv.get(at + 1).map(PathBuf::from)
}

#[test]
fn qa_retry_after_the_skill_is_put_back_runs_it() {
    let fixture = Fixture::new();
    fixture.fake(WRITE_HANDOFF);
    let skill = fixture.library_skill("tidy");
    let kept = fixture.root.join("tidy.kept");
    let flow = format!(
        "name = \"Prep\"\nstart = \"prep\"\n\n[[step]]\nid = \"prep\"\nkind = \"shell\"\ncommand = \"mv {} {}\"\n\n[[step]]\nid = \"work\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\nskill = \"library:tidy\"\n\n[[edge]]\nfrom = \"prep\"\nto = \"work\"\n",
        skill.display(),
        kept.display()
    );
    let started = fixture.start(&flow, "");
    assert_eq!(started.open[0].why.as_deref(), Some("failed(run)"));
    or_panic(fs::rename(&kept, &skill), "put the skill back");

    fixture.reply("continue");

    assert_eq!(fixture.calls(), 1);
    let argv = fixture.argv(1);
    let plugin = or_panic(plugin_arg(&argv).ok_or("no --plugin-dir"), "argv");
    let linked = or_panic(fs::read_link(plugin.join("skills/tidy")), "skill link");
    assert_eq!(linked, skill);
    let message = &argv[argv.len() - 1];
    assert!(message.starts_with("/patchbay-worker:tidy"), "{message}");
}

#[test]
fn qa_continue_on_an_exited_skill_run_passes_its_plugin_again() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\nif [ $n = 1 ]; then exit 1; fi\n{WRITE_HANDOFF}",
        init_line(SESSION)
    ));
    fixture.committed_skill("review");

    let output = fixture.start(&skill_flow("project:review"), "continue\n");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 2);
    let first = or_panic(plugin_arg(&fixture.argv(1)).ok_or("no plugin 1"), "argv 1");
    let second = or_panic(plugin_arg(&fixture.argv(2)).ok_or("no plugin 2"), "argv 2");
    assert_eq!(first, second, "a Continue is the same run");
    assert!(fs::read_link(second.join("skills/review")).is_ok());
}

#[test]
fn qa_fork_of_a_done_skill_run_gets_a_plugin_of_its_own() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\n{WRITE_HANDOFF}\n{}",
        init_line(SESSION),
        report_shell("\"$PATCHBAY_RUN\"", "fail")
    ));
    fixture.committed_skill("review");

    let output = fixture.start(&skill_flow("project:review"), "continue\n");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 2);
    let first = or_panic(plugin_arg(&fixture.argv(1)).ok_or("no plugin 1"), "argv 1");
    let second = or_panic(plugin_arg(&fixture.argv(2)).ok_or("no plugin 2"), "argv 2");
    assert_ne!(first, second, "a fork is a new run");
    assert!(fs::read_link(first.join("skills/review")).is_ok());
    assert!(fs::read_link(second.join("skills/review")).is_ok());
}

#[test]
fn qa_continue_after_the_skill_went_fails_the_run_want() {
    let fixture = Fixture::new();
    let skill = fixture.library_skill("tidy");
    fixture.fake(&format!(
        "{}\nrm -rf {}\nexit 1",
        init_line(SESSION),
        skill.display()
    ));

    let output = fixture.start(&skill_flow("library:tidy"), "continue\n");

    assert_ran(&output);
    assert_eq!(
        fixture.calls(),
        1,
        "claude is not resumed without its skill"
    );
    let log = fixture.log();
    let failed = of_type(&log, "EffectFailed");
    assert_eq!(failed.len(), 1, "{:?}", types(&log));
    assert_eq!(failed[0]["want"], "run");
    assert_eq!(ask_kinds(&log).last().map(String::as_str), Some("failed"));
}

#[test]
fn qa_route_step_skill_runs_through_the_plugin() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\n{WRITE_HANDOFF}\n{}",
        init_line(SESSION),
        report_shell("\"$PATCHBAY_RUN\"", "small")
    ));
    fixture.committed_skill("triage");
    let flow = ROUTE.replace(
        "kind = \"route\"\nharness = \"claude-code\"",
        "kind = \"route\"\nharness = \"claude-code\"\nskill = \"project:triage\"",
    );

    let output = fixture.start(&flow, "");

    assert_ran(&output);
    let argv = fixture.argv(1);
    let plugin = or_panic(plugin_arg(&argv).ok_or("no --plugin-dir"), "argv");
    assert!(fs::read_link(plugin.join("skills/triage")).is_ok());
    let message = &argv[argv.len() - 1];
    assert!(message.starts_with("/patchbay-worker:triage"), "{message}");
}

#[test]
fn qa_start_refuses_a_missing_library_skill_naming_the_library() {
    let fixture = Fixture::new();
    fixture.fake("true");

    let output = fixture.start(&skill_flow("library:tidy"), "");

    let message = refusal(&fixture, &output);
    assert!(message.contains("work"), "{message}");
    assert!(message.contains(".patchbay/skills/tidy"), "{message}");
    assert!(!fixture.home.join("patches").exists());
}

#[test]
fn library_skill_without_home_is_missing_not_looked_up_in_the_cwd() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    // Where a cwd-relative `.patchbay/skills/tidy` would wrongly be found.
    fixture.skill_at(&fixture.repo.join(".patchbay/skills"), "tidy");
    let fixture = fixture.without_env("HOME");

    let output = fixture.start(&skill_flow("library:tidy"), "");

    let message = refusal(&fixture, &output);
    assert!(message.contains("HOME isn't set"), "{message}");
    assert_eq!(fixture.calls(), 0, "claude never started");
}

#[test]
fn qa_library_skill_is_linked_from_the_library() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    let skill = fixture.library_skill("tidy");

    let output = fixture.start(&skill_flow("library:tidy"), "");

    assert_ran(&output);
    let plugin = or_panic(plugin_arg(&fixture.argv(1)).ok_or("no plugin"), "argv");
    let linked = or_panic(fs::read_link(plugin.join("skills/tidy")), "skill link");
    assert_eq!(linked, skill);
}

#[test]
fn qa_run_plugin_is_never_written_into_the_workdir() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    fixture.committed_skill("review");

    let output = fixture.start(&skill_flow("project:review"), "");

    assert_ran(&output);
    let plugin = or_panic(plugin_arg(&fixture.argv(1)).ok_or("no plugin"), "argv");
    assert!(plugin.starts_with(&fixture.home), "{plugin:?}");
    assert!(
        !plugin.starts_with(fixture.home.join("worktrees")),
        "{plugin:?}"
    );
    assert!(!plugin.starts_with(&fixture.repo), "{plugin:?}");
}

#[test]
fn qa_follow_up_takes_a_skill_the_patch_made_in_its_workdir() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    let impl_flow = fixture.root.join("impl.toml");
    or_panic(
        fs::write(&impl_flow, skill_flow("project:fix")),
        "impl.toml",
    );
    let flow = "name = \"Make\"\nstart = \"make\"\n\n[[step]]\nid = \"make\"\nkind = \"shell\"\ncommand = \"mkdir -p .claude/skills/fix && echo '# fix' > .claude/skills/fix/SKILL.md; exit 1\"\n";

    let output = fixture.start(flow, &format!("followup {}\n", impl_flow.display()));

    assert_ran(&output);
    assert_eq!(fixture.calls(), 1, "{output:?}");
    let plugin = or_panic(plugin_arg(&fixture.argv(1)).ok_or("no plugin"), "argv");
    let linked = or_panic(fs::read_link(plugin.join("skills/fix")), "skill link");
    assert!(
        linked.starts_with(fixture.home.join("worktrees")),
        "{linked:?}"
    );
}

// The cwd → repo lookup is the client's (pb-cli, #227); the daemon half checked
// here is the `--repo` subfolder normalisation and the skill lookup.
#[test]
fn qa_start_from_a_repo_subfolder_finds_a_committed_project_skill() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    fixture.committed_skill("review");
    let sub = fixture.repo.join("crates");
    or_panic(fs::create_dir(&sub), "subfolder");
    let output = fixture.start_in(&sub, &skill_flow("project:review"), "");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 1);
}

// The cwd → repo lookup is the client's (pb-cli, #227); the daemon half checked
// here is the `--repo` subfolder normalisation and the skill lookup.
#[test]
fn qa_start_from_a_repo_subfolder_runs_shell_steps() {
    let fixture = Fixture::new();
    let sub = fixture.repo.join("crates");
    or_panic(fs::create_dir(&sub), "subfolder");
    let flow = "name = \"S\"\nstart = \"s\"\n\n[[step]]\nid = \"s\"\nkind = \"shell\"\ncommand = \"true\"\n";
    let output = fixture.start_in(&sub, flow, "");

    assert_ran(&output);
}

#[test]
fn qa_start_with_repo_at_a_subfolder_finds_a_committed_project_skill() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    fixture.committed_skill("review");
    let sub = fixture.repo.join("crates");
    or_panic(fs::create_dir(&sub), "subfolder");
    let output = fixture.start_in(&sub, &skill_flow("project:review"), "");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 1);
}

#[test]
fn qa_start_from_a_subfolder_opens_the_patch_on_the_repo_top() {
    let fixture = Fixture::new();
    let sub = fixture.repo.join("crates");
    or_panic(fs::create_dir(&sub), "subfolder");
    let flow = "name = \"S\"\nstart = \"s\"\n\n[[step]]\nid = \"s\"\nkind = \"shell\"\ncommand = \"true\"\n";
    let output = fixture.start_in(&sub, flow, "");

    assert_ran(&output);
    let log = fixture.log();
    let opened = &of_type(&log, "PatchOpened")[0];
    let repo = opened["workdir"]["repo"].as_str().unwrap_or_default();
    let top = or_panic(fixture.repo.canonicalize(), "repo");
    assert_eq!(Path::new(repo), top, "{opened}");
}

// The cwd → repo lookup is the client's (pb-cli, #227); the daemon half checked
// here is the `--repo` subfolder normalisation and the skill lookup.
#[test]
fn qa_follow_up_from_a_subfolder_start_finds_the_repo_workflow_and_skill() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    fixture.committed_skill("review");
    let flows = fixture.repo.join(".patchbay/workflows");
    or_panic(fs::create_dir_all(&flows), "workflows folder");
    or_panic(
        fs::write(flows.join("impl.toml"), skill_flow("project:review")),
        "impl.toml",
    );
    let sub = fixture.repo.join("crates");
    or_panic(fs::create_dir(&sub), "subfolder");
    let flow = "name = \"S\"\nstart = \"s\"\n\n[[step]]\nid = \"s\"\nkind = \"shell\"\ncommand = \"exit 1\"\n";
    let output = fixture.start_in(&sub, flow, "followup impl");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 1, "{output:?}");
}

#[test]
fn qa_start_from_the_git_folder_is_refused() {
    let fixture = Fixture::new();
    let flow = "name = \"S\"\nstart = \"s\"\n\n[[step]]\nid = \"s\"\nkind = \"shell\"\ncommand = \"true\"\n";
    let output = fixture.start_in(&fixture.repo.join(".git"), flow, "");

    refusal(&fixture, &output);
}

#[test]
fn qa_project_skill_runs_with_home_unset() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    fixture.committed_skill("review");
    let fixture = fixture.without_env("HOME");

    let output = fixture.start(&skill_flow("project:review"), "");

    assert_ran(&output);
    assert_eq!(fixture.calls(), 1);
}

#[test]
fn qa_library_skill_with_an_empty_home_is_missing() {
    let fixture = Fixture::new();
    fixture.fake("true");
    fixture.skill_at(&fixture.repo.join(".patchbay/skills"), "tidy");
    let fixture = fixture.with_env("HOME", "");

    let output = fixture.start(&skill_flow("library:tidy"), "");

    let message = refusal(&fixture, &output);
    assert!(message.contains("HOME isn't set"), "{message}");
    assert_eq!(fixture.calls(), 0);
}

#[test]
fn qa_follow_up_into_a_library_skill_with_home_unset_is_refused() {
    let fixture = Fixture::new().without_env("HOME");
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    fixture.skill_at(&fixture.repo.join(".patchbay/skills"), "tidy");
    let impl_flow = fixture.root.join("impl.toml");
    or_panic(
        fs::write(&impl_flow, skill_flow("library:tidy")),
        "impl.toml",
    );
    let flow = "name = \"S\"\nstart = \"s\"\n\n[[step]]\nid = \"s\"\nkind = \"shell\"\ncommand = \"exit 1\"\n";
    let output = fixture.start(flow, &format!("followup {}\nclose\n", impl_flow.display()));

    assert!(output.refused.is_none(), "{output:?}");
    assert_eq!(output.refusals.len(), 1, "{output:?}");
    let message = &output.refusals[0].message;
    assert!(message.contains("HOME isn't set"), "{message}");
    assert_eq!(fixture.calls(), 0);
}

// #210: Ctrl-C carries on, and a usage limit is its own ask.

const STOPPED_MESSAGE: &str = "Patchbay was stopped during your turn; carry on where you left off.";

/// 1_800_000_000 seconds after the epoch.
const RESETS_AT: &str = "2027-01-15T08:00:00Z";

/// Shell that prints a `rate_limit_event` the plan refuses, resetting at `RESETS_AT`.
const REJECTED_LIMIT: &str = "printf '%s\\n' '{\"type\":\"rate_limit_event\",\"rate_limit_info\":{\"status\":\"rejected\",\"resetsAt\":1800000000}}'";

/// The shell of a fake `claude` that works on call 1 until it is stopped
/// (after `before` has run), and finishes on any later call.
fn stoppable(before: &str) -> String {
    format!("{before}\nif [ $n = 1 ]; then echo working; exec sleep 30; fi\n{WRITE_HANDOFF}")
}

fn stopped_with_ctrl_c(fixture: &mut Fixture) {
    fixture.daemon.open(AGENT, "x");
    fixture.wait_shown("working", 1);
    fixture.stop();
}

#[test]
fn rejected_rate_limit_event_becomes_limit_reached() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{REJECTED_LIMIT}\nexit 1", init_line(SESSION)));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    fixture.wait_event("RunExited");
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunExited").len(), 1, "{:?}", types(&log));
    let asks = of_type(&log, "AskOpened");
    assert_eq!(asks.len(), 1, "no second ask: {:?}", types(&log));
    assert_eq!(asks[0]["why"]["kind"], "limit");
    assert_eq!(asks[0]["why"]["resets_at"], RESETS_AT);
    let why = output.open[0].why.as_deref().unwrap_or_default();
    assert!(why.contains("limit"), "{why}");
    assert!(why.contains(RESETS_AT), "{why}");
}

#[test]
fn exit_after_limit_reached_records_nothing() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\n{REJECTED_LIMIT}\n{WRITE_HANDOFF}\n{}\nexit 0",
        init_line(SESSION),
        report_shell("\"$PATCHBAY_RUN\"", "success")
    ));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    fixture.wait_event("RunExited");
    let log = fixture.log();
    assert_eq!(ask_kinds(&log), ["limit"], "{:?}", types(&log));
    assert_eq!(of_type(&log, "RunExited").len(), 1, "{:?}", types(&log));
    assert!(of_type(&log, "RunDone").is_empty(), "{:?}", types(&log));
}

#[test]
fn resume_after_stop_continues_the_session() {
    let mut fixture = Fixture::new();
    fixture.fake(&stoppable(&init_line(SESSION)));
    stopped_with_ctrl_c(&mut fixture);

    fixture.daemon.restart();
    fixture.wait_status(PatchStatus::Finished);

    let argv = fixture.argv(2);
    assert_eq!(argv[..3], ["-p", "--resume", SESSION], "{argv:?}");
    assert_eq!(argv[argv.len() - 2..], ["--", STOPPED_MESSAGE]);
    let log = fixture.log();
    assert_eq!(ask_kinds(&log)[0], "exited", "{:?}", types(&log));
    let answered = of_type(&log, "Answered");
    assert_eq!(answered.len(), 1, "{:?}", types(&log));
    assert_eq!(answered[0]["by"]["kind"], "patchbay");
    assert_eq!(answered[0]["action"]["kind"], "continue");
    assert_eq!(answered[0]["text"], STOPPED_MESSAGE);
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn resume_after_stop_without_a_session_starts_afresh() {
    let mut fixture = Fixture::new();
    fixture.fake(&stoppable(""));
    stopped_with_ctrl_c(&mut fixture);

    fixture.daemon.restart();
    fixture.wait_status(PatchStatus::Finished);

    let (first, again) = (fixture.argv(1), fixture.argv(2));
    assert!(!again.contains(&"--resume".to_string()), "{again:?}");
    let id = again.iter().position(|arg| arg == "--session-id");
    let id = id.unwrap_or_else(|| panic!("no --session-id: {again:?}"));
    assert_ne!(
        again[id + 1],
        first[first
            .iter()
            .position(|arg| arg == "--session-id")
            .unwrap_or(0)
            + 1]
    );
    assert_eq!(
        again.last(),
        first.last(),
        "the plain first message, with no note"
    );
    let log = fixture.log();
    assert_eq!(of_type(&log, "Answered")[0]["text"], Value::Null);
}

// qa #210

#[test]
fn qa_ctrl_c_after_a_limit_line_exits_with_the_limit_ask_open() {
    let mut fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\n{REJECTED_LIMIT}\necho working\nexec sleep 30",
        init_line(SESSION)
    ));
    fixture.daemon.open(AGENT, "x");
    fixture.wait_shown("working", 1);

    fixture.stop();

    let log = fixture.log();
    assert_eq!(ask_kinds(&log), ["limit"], "{:?}", types(&log));
    assert_eq!(of_type(&log, "RunExited").len(), 1, "{:?}", types(&log));
}

#[test]
fn qa_resume_after_a_limit_ask_waits_for_the_person() {
    let mut fixture = Fixture::new();
    fixture.fake(&format!("{}\n{REJECTED_LIMIT}\nexit 1", init_line(SESSION)));
    let output = fixture.start(AGENT, "");
    assert_ran(&output);

    fixture.wait_event("RunExited");

    fixture.daemon.restart();

    // Refused by the patch's actor, which has carried it as far as it goes by then.
    assert!(fixture.daemon.reply("goto nowhere").is_err());
    let asks = fixture.daemon.open_asks();
    assert_eq!(fixture.calls(), 1, "no automatic Continue on a limit ask");
    let log = fixture.log();
    assert!(of_type(&log, "Answered").is_empty(), "{:?}", types(&log));
    let why = asks[0].why.as_deref().unwrap_or_default();
    assert!(why.contains(RESETS_AT), "{why}");
}

#[test]
fn qa_continue_on_a_limit_ask_resumes_the_session() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\nif [ $n = 1 ]; then {REJECTED_LIMIT}; exit 1; fi\n{WRITE_HANDOFF}",
        init_line(SESSION)
    ));

    let output = fixture.start(AGENT, "");
    assert_ran(&output);
    fixture.wait_event("RunExited");
    fixture.reply("continue");

    let argv = fixture.argv(2);
    assert_eq!(argv[..3], ["-p", "--resume", SESSION], "{argv:?}");
    let log = fixture.log();
    assert_eq!(ask_kinds(&log)[0], "limit", "{:?}", types(&log));
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn qa_a_limit_before_the_init_line_continues_afresh() {
    let fixture = Fixture::new();
    fixture.fake(&format!(
        "if [ $n = 1 ]; then {REJECTED_LIMIT}; exit 1; fi\n{}\n{WRITE_HANDOFF}",
        init_line(SESSION)
    ));

    let output = fixture.start(AGENT, "");
    assert_ran(&output);
    fixture.wait_event("RunExited");
    fixture.reply("continue");

    let log = fixture.log();
    assert_eq!(ask_kinds(&log)[0], "limit", "{:?}", types(&log));
    let again = fixture.argv(2);
    assert!(!again.contains(&"--resume".to_string()), "{again:?}");
    assert!(again.contains(&"--session-id".to_string()), "{again:?}");
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn qa_stopped_twice_resume_carries_on_both_times() {
    let mut fixture = Fixture::new();
    fixture.fake(&format!(
        "{}\nif [ $n -le 2 ]; then echo working; exec sleep 30; fi\n{WRITE_HANDOFF}",
        init_line(SESSION)
    ));
    stopped_with_ctrl_c(&mut fixture);
    fixture.daemon.restart();
    fixture.wait_shown("working", 2);
    fixture.stop();

    fixture.daemon.restart();
    fixture.wait_status(PatchStatus::Finished);

    assert_eq!(fixture.calls(), 3);
    for n in [2, 3] {
        let argv = fixture.argv(n);
        assert_eq!(argv[..3], ["-p", "--resume", SESSION], "{argv:?}");
        assert_eq!(argv[argv.len() - 2..], ["--", STOPPED_MESSAGE]);
    }
    let log = fixture.log();
    let answered = of_type(&log, "Answered");
    assert_eq!(answered.len(), 2, "{:?}", types(&log));
    assert!(answered.iter().all(|a| a["by"]["kind"] == "patchbay"));
    assert_eq!(of_type(&log, "RunDone").len(), 1, "{:?}", types(&log));
}

#[test]
fn qa_stopped_resume_before_its_init_carries_on_its_session() {
    let mut fixture = Fixture::new();
    // Call 1 ends done; call 2 resumes it, stopped before its init line.
    fixture.fake(&format!(
        "if [ $n = 2 ]; then echo working; exec sleep 30; fi\n{}\n{WRITE_HANDOFF}\n{}",
        init_line(SESSION),
        report_shell("\"$PATCHBAY_RUN\"", "fail")
    ));
    fixture.start(AGENT, "");
    // The reply would wait for the patch to settle; this run never does.
    let asks = fixture.daemon.open_asks();
    fixture.daemon.send(&asks[0], "continue");
    fixture.wait_shown("working", 1);
    fixture.stop();

    fixture.daemon.restart();
    // The run it resumes reports fail again, so the patch asks once more.
    eventually("the second run is done", || {
        let log = fixture.whole_log()?;
        (of_type(&log, "RunDone").len() == 2).then_some(())
    });

    let (resumed, again) = (fixture.argv(2), fixture.argv(3));
    assert_eq!(resumed[..3], ["-p", "--resume", SESSION], "{resumed:?}");
    assert_eq!(again[..3], ["-p", "--resume", SESSION], "{again:?}");
    assert!(!again.contains(&"--fork-session".to_string()), "{again:?}");
    assert_eq!(again[again.len() - 2..], ["--", STOPPED_MESSAGE]);
}

/// The value after `--permission-mode` in call `n`'s argv.
fn permission_mode(fixture: &Fixture, n: u32) -> String {
    let argv = fixture.argv(n);
    let at = argv
        .iter()
        .position(|arg| arg == "--permission-mode")
        .unwrap_or_else(|| panic!("no --permission-mode: {argv:?}"));
    argv[at + 1].clone()
}

#[test]
fn start_runs_claude_in_auto_by_default() {
    let fixture = Fixture::new();
    fixture.fake(WRITE_HANDOFF);

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    assert_eq!(permission_mode(&fixture, 1), "auto");
}

#[test]
fn start_takes_autonomy() {
    for (autonomy, mode) in [("manual", "manual"), ("bypass", "bypassPermissions")] {
        let fixture = Fixture::new();
        fixture.fake(WRITE_HANDOFF);

        let output = fixture.daemon.start(AGENT, "x", &["--autonomy", autonomy]);

        assert_ran(&output);
        assert_eq!(permission_mode(&fixture, 1), mode, "{autonomy}");
    }
}

#[test]
fn start_refuses_an_unknown_autonomy() {
    let fixture = Fixture::new();
    fixture.fake(WRITE_HANDOFF);
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "patch.start",
        "params": {
            "repo": fixture.repo,
            "workflow": { "text": AGENT, "path": fixture.root.join("flow.toml") },
            "brief": "x",
            "autonomy": "yolo",
        },
    });

    let answer = fixture.daemon.raw(&request.to_string()).to_string();

    assert!(answer.contains("\"error\""), "{answer}");
    assert!(answer.contains("yolo"), "{answer}");
    assert!(!fixture.home.join("patches").exists());
    assert_eq!(fixture.calls(), 0);
}

/// An agent `first`, a shell step `swap` running `command`, then an agent `second`.
fn agent_swap_agent(command: &str) -> String {
    format!(
        "name = \"Swap\"\nstart = \"first\"\n\n[[step]]\nid = \"first\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\n\n[[step]]\nid = \"swap\"\nkind = \"shell\"\ncommand = '''{command}'''\n\n[[step]]\nid = \"second\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\n\n[[edge]]\nfrom = \"first\"\nto = \"swap\"\n\n[[edge]]\nfrom = \"swap\"\nto = \"second\"\n"
    )
}

#[test]
fn handoff_is_not_read_through_a_symlink() {
    let fixture = Fixture::new();
    let moved = fixture.root.join("moved-handoffs");
    fixture.fake(&format!(
        "{WRITE_HANDOFF}\nprintf 'Found the bug in parser %s.\\n' $n >> \"$PATCHBAY_HANDOFF\""
    ));
    let swap = format!(
        "mv .patchbay/handoffs {0} && ln -s {0} .patchbay/handoffs",
        moved.display()
    );

    let output = fixture.start(&agent_swap_agent(&swap), "");

    assert_ran(&output);
    let second = fixture.argv(2);
    let message = &second[second.len() - 1];
    assert!(!message.contains("Previous handoff"), "{message}");
    assert!(!message.contains("Found the bug"), "{message}");
    let log = fixture.daemon.daemon_log();
    assert!(log.contains("not quoted"), "{log}");
}

#[test]
fn turn_end_handoff_is_not_read_through_a_symlinked_folder() {
    let fixture = Fixture::new();
    let moved = fixture.root.join("moved-handoffs");
    fixture.fake(&format!(
        "{WRITE_HANDOFF}\nmv \"$(dirname \"$PATCHBAY_HANDOFF\")\" {0} && ln -s {0} \"$(dirname \"$PATCHBAY_HANDOFF\")\"",
        moved.display()
    ));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunDone")[0]["handoff"], Value::Null);
    assert_eq!(ask_kinds(&log), ["no-report"], "{:?}", types(&log));
}

#[test]
fn qa_refused_previous_handoff_warning_names_the_link_not_its_target() {
    let fixture = Fixture::new();
    let moved = fixture.root.join("moved-handoffs");
    fixture.fake(&format!(
        "{WRITE_HANDOFF}\nprintf 'Found the bug in parser %s.\\n' $n >> \"$PATCHBAY_HANDOFF\""
    ));
    let swap = format!(
        "mv .patchbay/handoffs {0} && ln -s {0} .patchbay/handoffs",
        moved.display()
    );

    let output = fixture.start(&agent_swap_agent(&swap), "");

    assert_ran(&output);
    let err = fixture.daemon.daemon_log();
    assert!(err.contains("not quoted"), "{err}");
    assert!(err.contains(".patchbay/handoffs is a symlink"), "{err}");
    assert!(!err.contains("moved-handoffs"), "names the target: {err}");
}

#[test]
fn qa_report_behind_a_symlinked_folder_is_not_taken() {
    let fixture = Fixture::new();
    let moved = fixture.root.join("moved-handoffs");
    fixture.fake(&format!(
        "{WRITE_HANDOFF}\n{report}\nmv \"$(dirname \"$PATCHBAY_HANDOFF\")\" {moved} && ln -s {moved} \"$(dirname \"$PATCHBAY_HANDOFF\")\"",
        report = report_shell("\"$PATCHBAY_RUN\"", "big"),
        moved = moved.display()
    ));

    let output = fixture.start(ROUTE, "");

    assert_ran(&output);
    let log = fixture.log();
    assert!(
        of_type(&log, "OutcomeReported").is_empty(),
        "{:?}",
        types(&log)
    );
    assert!(of_type(&log, "EdgeTaken").is_empty(), "{:?}", types(&log));
    assert_eq!(ask_kinds(&log), ["no-report"], "{:?}", types(&log));
}

#[test]
fn qa_handoff_file_linked_outside_counts_as_none_at_turn_end() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside.md");
    fixture.fake(&format!(
        "printf '## Summary\\nDone.\\n' > {0}\nmkdir -p \"$(dirname \"$PATCHBAY_HANDOFF\")\"\nln -s {0} \"$PATCHBAY_HANDOFF\"",
        outside.display()
    ));

    let output = fixture.start(AGENT, "");

    assert_ran(&output);
    let log = fixture.log();
    assert_eq!(of_type(&log, "RunDone")[0]["handoff"], Value::Null);
    assert_eq!(ask_kinds(&log), ["no-report"], "{:?}", types(&log));
    let warned = fixture.daemon.daemon_log();
    assert!(!warned.contains("outside.md"), "{warned}");
}

#[test]
fn run_settings_are_written_beside_the_plugin_and_passed() {
    let fixture = Fixture::new();
    fixture.fake(&format!("{}\n{WRITE_HANDOFF}", init_line(SESSION)));
    let flow = format!(
        "{AGENT}permissions = {{ allow = [\"Bash(cargo *)\"], deny = [\"Read(.env)\"] }}\n"
    );

    let output = fixture.start(&flow, "");

    assert_ran(&output);
    let settings = fixture
        .home
        .join("patches")
        .join(fixture.patch_id())
        .join("runs/01-work-r1/settings.json");
    let text = or_panic(fs::read_to_string(&settings), "settings.json");
    let value: Value = or_panic(serde_json::from_str(&text), "settings json");
    // Over the socket a run's hooks call the `patchbay` beside `patchbayd`, and
    // only where a build left one there (a workspace build does, a pb-daemon one doesn't).
    let beside = Path::new(env!("CARGO_BIN_EXE_patchbayd")).with_file_name("patchbay");
    if beside.is_file() {
        let stop = &value["hooks"]["Stop"][0]["hooks"][0]["command"];
        let expected = format!("{} hook stop", as_sh_word(&beside));
        assert_eq!(stop.as_str(), Some(expected.as_str()), "{text}");
    } else {
        assert!(value.get("hooks").is_none(), "{text}");
    }
    // A headless run has no statusline: only a terminal shows one.
    assert!(value.get("statusLine").is_none(), "{text}");
    assert_eq!(
        value["permissions"]["deny"],
        serde_json::json!(["Read(.env)"])
    );
    assert_eq!(value["permissions"]["allow"][0], "Bash(cargo *)");
    let argv = fixture.argv(1);
    let at = or_panic(
        argv.iter()
            .position(|arg| arg == "--settings")
            .ok_or("no --settings"),
        "argv",
    );
    assert_eq!(argv[at + 1], settings.display().to_string(), "{argv:?}");
    assert!(
        !argv
            .iter()
            .any(|arg| arg == "--allowedTools" || arg == "--disallowedTools")
    );
}
