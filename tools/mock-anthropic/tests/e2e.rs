//! The pinned real `claude` against the mock, through a `patchbayd` on a temp
//! data dir and a temp `HOME` (#399). `just e2e` installs the pinned CLI,
//! builds `patchbayd` and `patchbay`, and runs these.
//!
//! The scripts write each handoff by its path in the workdir,
//! `.patchbay/handoffs/<seq>-<step>-r<run>.md`, so a script and the workflow
//! here name the same steps in the same order.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use mock_anthropic::{Report, Script, serve_telling};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::runtime::Runtime;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

/// Never a real key: the mock takes any, and Claude Code shows nothing for it
/// once its last 20 characters are approved in `.claude.json`.
const CANARY_KEY: &str = "sk-ant-e2e-canary-00000000000000000000";

/// How long a whole patch gets. A first-run screen would stall the
/// interactive step until then.
const PATIENCE: Duration = Duration::from_secs(180);

const HEADLESS_STEP: &str = r#"
[[step]]
id = "write"
kind = "agent"
harness = "claude-code"
mode = "headless"
model = "sonnet"
prompt = "Write your handoff with `## What I did` and `## For the next step` sections."
"#;

const INTERACTIVE_STEP: &str = r#"
[[step]]
id = "review"
kind = "agent"
harness = "claude-code"
mode = "interactive"
model = "sonnet"
prompt = "Write your handoff with `## What I did` and `## For the next step` sections."
"#;

#[test]
#[ignore = "e2e: needs the pinned claude; run just e2e"]
fn e2e_headless_step_passes_the_handoff_gate() {
    let workflow = format!(
        r#"name = "E2e"
start = "write"
max_runs = 1
{HEADLESS_STEP}
[[step]]
id = "check"
kind = "shell"
command = "grep -q 'headless step' .patchbay/handoffs/01-write-r1.md"

[[edge]]
from = "write"
to = "check"
"#
    );
    let e2e = E2e::start("headless.json");

    e2e.finish_patch(&workflow);

    let report = e2e.report();
    assert_eq!((report.served, report.refused), (2, Vec::new()));
}

#[test]
#[ignore = "e2e: needs the pinned claude; run just e2e"]
fn e2e_interactive_step_ends_on_a_valid_stop() {
    let workflow = format!(
        r#"name = "E2e"
start = "write"
max_runs = 1
{HEADLESS_STEP}{INTERACTIVE_STEP}
[[step]]
id = "check"
kind = "shell"
command = "grep -q 'headless step' .patchbay/handoffs/01-write-r1.md && grep -q 'interactive step' .patchbay/handoffs/02-review-r1.md"

[[edge]]
from = "write"
to = "review"

[[edge]]
from = "review"
to = "check"
"#
    );
    let e2e = E2e::start("three-steps.json");

    // An interactive `claude` never exits on its own: the patch finishes only
    // if its Stop ended the run.
    e2e.finish_patch(&workflow);

    e2e.assert_only_the_conductor_is_left();
    let report = e2e.report();
    assert_eq!((report.served, report.refused), (4, Vec::new()));
}

/// What a reviewed run made of its Changes.
struct Changed {
    /// By its log. One, where the real `claude` took them as they were typed.
    terminals: usize,
    /// The messages Claude Code took, by its transcript, oldest first.
    messages: Vec<String>,
    /// Its transcripts and the patch's log, for a failure to print.
    left: String,
}

/// A reviewed run that gets `comments` as its Changes, with `draft` typed into
/// its terminal before them and not sent.
fn changes(draft: &str, comments: &str) -> Changed {
    let workflow = r#"name = "E2e"
start = "write"
max_runs = 1

[[step]]
id = "write"
kind = "agent"
harness = "claude-code"
mode = "interactive"
model = "sonnet"
review = { by = "human" }
prompt = "Write your handoff with `## What I did` and `## For the next step` sections."
"#;
    let e2e = E2e::start("reviewed.json");
    e2e.start_patch(workflow);
    let log = || {
        let patches = ok(fs::read_dir(e2e.root.join("data/patches")));
        patches
            .filter_map(|patch| fs::read_to_string(patch.ok()?.path().join("log.jsonl")).ok())
            .collect::<String>()
    };
    let logged = |kind: &str| log().matches(&format!("\"type\":\"{kind}\"")).count();
    // The log has the review before the queue has its ask, which is answered.
    let reviews = |times| {
        logged("ReviewRequested") == times && text(&e2e.patchbay(&["asks"])).contains("review")
    };
    e2e.wait_until("the review", || reviews(1));

    if !draft.is_empty() {
        let started = log()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["type"] == "TerminalStarted");
        e2e.type_into(&some(started, "a terminal")["terminal"], draft);
    }
    let answered = e2e.patchbay(&["answer", "e2e", "changes", comments]);
    assert!(answered.status.success(), "{answered:?}");
    e2e.wait_until("the second review", || reviews(2));

    let terminals: std::collections::BTreeSet<String> = log()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| event["type"] == "TerminalStarted")
        .map(|event| event["terminal"].to_string())
        .collect();
    let approved = e2e.patchbay(&["answer", "e2e", "approve"]);
    assert!(approved.status.success(), "{approved:?}");
    e2e.wait_until("the patch finishes", || logged("RunDone") == 1);
    // `RunDone` is logged as the approval arrives, before the terminal is
    // ended: until its `claude` is gone, the transcript can lack the last turn.
    e2e.wait_until("the step's claude ends", || !e2e.claude_runs("runs/"));
    Changed {
        terminals: terminals.len(),
        messages: e2e.messages(),
        left: format!("{}--- log.jsonl\n{}", e2e.transcripts(), log()),
    }
}

/// The repo's own `Stop` hook: it blocks the step's first stop, slower than
/// Patchbay's, and lets every later one go. The Conductor, which has no
/// handoff to write, is let go at once.
const BLOCKS_ONCE: &str = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"[ -n \"$PATCHBAY_HANDOFF\" ] || exit 0; sleep 1; [ -e \"$CLAUDE_PROJECT_DIR/sent-on\" ] || { touch \"$CLAUDE_PROJECT_DIR/sent-on\"; echo run the tests too >&2; exit 2; }"}]}]}}"#;

/// One that lets every stop go, and gives the step's first more to go on with.
const GIVES_MORE_ONCE: &str = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"[ -n \"$PATCHBAY_HANDOFF\" ] || exit 0; sleep 1; [ -e \"$CLAUDE_PROJECT_DIR/sent-on\" ] || { touch \"$CLAUDE_PROJECT_DIR/sent-on\"; echo '{\"hookSpecificOutput\":{\"hookEventName\":\"Stop\",\"additionalContext\":\"run the tests too\"}}'; }"}]}]}}"#;

/// A skill that runs in a forked context, as `qa` and `inspect` do.
const FORKED_SKILL: &str = "---\nname: e2e-fork\ndescription: Reviews in a context of its own.\ncontext: fork\n---\nWrite your handoff with `## What I did` and `## For the next step` sections.\n";

/// A fork runs in the foreground for some accounts: its turn then ends with no
/// reply of the main session's, so no line says that its `Stop` hooks ran.
const FORKS_WAIT: &str = r#"{"env":{"CLAUDE_CODE_DISABLE_BACKGROUND_TASKS":"1"}}"#;

fn one_forked_step() -> String {
    let step = INTERACTIVE_STEP.replace("prompt =", "skill = \"project:e2e-fork\"\nprompt =");
    format!("name = \"E2e\"\nstart = \"review\"\nmax_runs = 1\n{step}")
}

#[test]
#[ignore = "e2e: needs the pinned claude; run just e2e"]
fn a_step_run_as_a_forked_skill_ends() {
    let e2e = E2e::start("forked.json");
    e2e.commit_settings(FORKS_WAIT);
    e2e.commit_skill("e2e-fork", FORKED_SKILL);

    e2e.finish_patch(&one_forked_step());

    e2e.assert_only_the_conductor_is_left();
    let report = e2e.report();
    assert_eq!((report.served, report.refused), (2, Vec::new()));
}

#[test]
#[ignore = "e2e: needs the pinned claude; run just e2e"]
fn a_forked_step_the_repos_stop_hook_sends_on_takes_its_next_turn_then_ends() {
    let e2e = E2e::start("forked-sent-on.json");
    let forks: serde_json::Value = ok(serde_json::from_str(FORKS_WAIT));
    let mut settings: serde_json::Value = ok(serde_json::from_str(BLOCKS_ONCE));
    settings["env"] = forks["env"].clone();
    e2e.commit_settings(&settings.to_string());
    e2e.commit_skill("e2e-fork", FORKED_SKILL);

    e2e.finish_patch(&one_forked_step());

    let report = e2e.report();
    assert_eq!((report.served, report.refused), (3, Vec::new()));
}

/// A `Stop` hook that takes longer than a session gets to sit still, and then
/// sends the step's first stop on.
const BLOCKS_LATE: &str = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"[ -n \"$PATCHBAY_HANDOFF\" ] || exit 0; [ -e \"$CLAUDE_PROJECT_DIR/sent-on\" ] || { sleep 15; touch \"$CLAUDE_PROJECT_DIR/sent-on\"; echo run the tests too >&2; exit 2; }"}]}]}}"#;

#[test]
#[ignore = "e2e: needs the pinned claude; run just e2e"]
fn a_step_keeps_its_terminal_while_a_slow_stop_hook_runs() {
    let e2e = E2e::start_with("sent-on.json", &[("PATCHBAY_TAKEN_WITHIN_MS", "6000")]);
    e2e.commit_settings(BLOCKS_LATE);

    e2e.finish_patch(&one_interactive_step());

    let report = e2e.report();
    assert_eq!((report.served, report.refused), (3, Vec::new()));
}

fn one_interactive_step() -> String {
    format!(
        r#"name = "E2e"
start = "review"
max_runs = 1
{INTERACTIVE_STEP}"#
    )
}

#[test]
#[ignore = "e2e: needs the pinned claude; run just e2e"]
fn e2e_changes_typed_into_a_reviewed_run_are_taken_in_its_terminal() {
    assert_eq!(changes("", "rename X").terminals, 1);
}

#[test]
#[ignore = "e2e: needs the pinned claude; run just e2e"]
fn qa_e2e_a_step_the_repos_stop_hook_sends_on_takes_its_next_turn_then_ends() {
    let e2e = E2e::start("sent-on.json");
    e2e.commit_settings(BLOCKS_ONCE);

    e2e.finish_patch(&one_interactive_step());

    e2e.assert_only_the_conductor_is_left();
    let report = e2e.report();
    assert_eq!((report.served, report.refused), (3, Vec::new()));
}

#[test]
#[ignore = "e2e: needs the pinned claude; run just e2e"]
fn e2e_changes_that_start_with_a_slash_are_taken_in_its_terminal() {
    assert_eq!(changes("", "/usr/local is the wrong folder").terminals, 1);
}

#[test]
#[ignore = "e2e: needs the pinned claude; run just e2e"]
fn e2e_a_step_the_repos_stop_hook_gives_more_takes_its_next_turn_then_ends() {
    let e2e = E2e::start("sent-on.json");
    e2e.commit_settings(GIVES_MORE_ONCE);

    e2e.finish_patch(&one_interactive_step());

    e2e.assert_only_the_conductor_is_left();
    let report = e2e.report();
    assert_eq!((report.served, report.refused), (3, Vec::new()));
}

#[test]
#[ignore = "e2e: needs the pinned claude; run just e2e"]
fn e2e_changes_go_with_the_draft_in_the_input_box() {
    let changed = changes("mind the tests. ", "rename X");

    assert_eq!(changed.terminals, 1);
    let sent = "mind the tests. rename X".to_string();
    assert!(
        changed.messages.contains(&sent),
        "{:?}\n{}",
        changed.messages,
        changed.left
    );
}

#[test]
#[ignore = "e2e: needs the pinned claude; run just e2e"]
fn qa_e2e_a_step_whose_first_stop_patchbay_refused_ends_on_its_valid_one() {
    let e2e = E2e::start("refused-first.json");

    e2e.finish_patch(&one_interactive_step());

    e2e.assert_only_the_conductor_is_left();
    let report = e2e.report();
    assert_eq!((report.served, report.refused), (3, Vec::new()));
}

/// One mock, one daemon, and the temp dir they and the repo live in.
struct E2e {
    mock: Mock,
    daemon: Child,
    root: PathBuf,
    repo: PathBuf,
    env: Vec<(&'static str, String)>,
    // Last, so the daemon ends while its directory still exists.
    _tmp: TempDir,
}

struct Mock {
    runtime: Runtime,
    stop: Option<oneshot::Sender<()>>,
    served: Option<JoinHandle<Report>>,
    /// What the mock refused so far, so a wait stops at the first.
    refusals: watch::Receiver<Vec<String>>,
}

impl E2e {
    fn start(script: &str) -> Self {
        Self::start_with(script, &[])
    }

    /// [`E2e::start`] with `more` in the daemon's environment.
    fn start_with(script: &str, more: &[(&'static str, &str)]) -> Self {
        let claude = PathBuf::from(some(
            std::env::var_os("PATCHBAY_E2E_CLAUDE"),
            "PATCHBAY_E2E_CLAUDE is not set: run `just e2e`",
        ));
        // Short: a socket's path is at most 104 bytes on macOS.
        let tmp = ok(TempDir::new_in("/tmp"));
        let root = ok(tmp.path().canonicalize());
        let (repo, data, home) = (root.join("repo"), root.join("data"), root.join("home"));
        for dir in [&repo, &data, &home] {
            ok(fs::create_dir(dir));
        }
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        write_claude_config(&home, &repo);

        let script = ok(Script::load(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("scripts")
                .join(script),
        ));
        let runtime = ok(Runtime::new());
        let listener = ok(runtime.block_on(TcpListener::bind("127.0.0.1:0")));
        let base_url = format!("http://{}", ok(listener.local_addr()));
        let (stop, stopped) = oneshot::channel::<()>();
        let (told, refusals) = watch::channel(Vec::new());
        let served = runtime.spawn(serve_telling(
            listener,
            script,
            async {
                let _ = stopped.await;
            },
            told,
        ));
        let mock = Mock {
            runtime,
            stop: Some(stop),
            served: Some(served),
            refusals,
        };

        let claude_dir = some(claude.parent(), "claude's folder")
            .display()
            .to_string();
        let mut env = vec![
            ("PATH", format!("{claude_dir}:/usr/bin:/bin")),
            ("HOME", home.display().to_string()),
            ("SHELL", "/bin/sh".to_string()),
            ("TERM", "xterm-256color".to_string()),
            ("ANTHROPIC_BASE_URL", base_url),
            ("ANTHROPIC_API_KEY", CANARY_KEY.to_string()),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_string()),
            ("DISABLE_TELEMETRY", "1".to_string()),
            ("DISABLE_AUTOUPDATER", "1".to_string()),
            ("NO_PROXY", "127.0.0.1".to_string()),
            ("PATCHBAY_HOME", data.display().to_string()),
            ("PATCHBAY_CLAUDE", claude.display().to_string()),
            ("PATCHBAY_NOTIFY", "0".to_string()),
            ("PATCHBAY_EXIT_WITH", std::process::id().to_string()),
        ];
        env.extend(more.iter().map(|(name, value)| (*name, value.to_string())));
        let log = ok(File::create(root.join("patchbayd.log")));
        let daemon = ok(command(&binary("patchbayd"), &env)
            .arg("serve")
            .stdout(ok(log.try_clone()))
            .stderr(log)
            .spawn());
        let e2e = Self {
            mock,
            daemon,
            root,
            repo,
            env,
            _tmp: tmp,
        };
        e2e.wait_until("the daemon listens", || {
            data.join("patchbayd.sock").exists()
        });
        e2e
    }

    /// Gives the repo its own Claude Code `settings`, committed.
    fn commit_settings(&self, settings: &str) {
        let folder = self.repo.join(".claude");
        ok(fs::create_dir_all(&folder));
        ok(fs::write(folder.join("settings.json"), settings));
        git(&self.repo, &["add", ".claude"]);
        git(&self.repo, &["commit", "-q", "-m", "a Stop hook"]);
    }

    /// Gives the repo a skill of its own, committed.
    fn commit_skill(&self, name: &str, skill: &str) {
        let folder = self.repo.join(".claude/skills").join(name);
        ok(fs::create_dir_all(&folder));
        ok(fs::write(folder.join("SKILL.md"), skill));
        git(&self.repo, &["add", ".claude"]);
        git(&self.repo, &["commit", "-q", "-m", "a skill"]);
    }

    /// Starts a patch on `workflow`.
    fn start_patch(&self, workflow: &str) {
        let workflows = self.repo.join(".patchbay/workflows");
        ok(fs::create_dir_all(&workflows));
        ok(fs::write(workflows.join("e2e.toml"), workflow));
        let repo = self.repo.display().to_string();
        let started = self.patchbay(&[
            "start",
            "e2e",
            "the e2e run",
            "--repo",
            &repo,
            "--name",
            "e2e",
            "--autonomy",
            "auto",
        ]);
        assert!(
            started.status.success(),
            "start: {}",
            String::from_utf8_lossy(&started.stderr)
        );
    }

    /// Starts a patch on `workflow` and waits for it to finish green.
    fn finish_patch(&self, workflow: &str) {
        self.start_patch(workflow);
        self.wait_until("the patch finishes", || {
            let status = text(&self.patchbay(&["status", "--all"]));
            if status.contains(" needs-you") || status.contains(" closed") {
                self.fail(&format!("the patch did not finish: {status}"));
            }
            status.contains(" finished")
        });
    }

    /// A step's `claude` ends with its step; the patch's Conductor stays (D53).
    /// Each has its own settings file, in the temp dir, on its command line.
    fn assert_only_the_conductor_is_left(&self) {
        self.wait_until("the step's claude ends", || !self.claude_runs("runs/"));
        assert!(
            self.claude_runs("conductor/settings.json"),
            "the Conductor is gone"
        );
    }

    /// Whether a `claude` of this test runs with a file under `folder` of its
    /// patch's.
    fn claude_runs(&self, folder: &str) -> bool {
        let mine = format!(
            "claude.*{}/data/patches/[^/]*/{folder}",
            self.root.display()
        );
        let found = ok(Command::new("pgrep").args(["-f", &mine]).output());
        // 1 is "none found"; 2 or 3 mean pgrep couldn't look.
        match found.status.code() {
            Some(0) => true,
            Some(1) => false,
            _ => self.fail(&format!("pgrep failed: {found:?}")),
        }
    }

    /// Stops the mock and says what it served.
    fn report(mut self) -> Report {
        let (stop, served) = (self.mock.stop.take(), self.mock.served.take());
        let _ = some(stop, "the mock's stop").send(());
        ok(self.mock.runtime.block_on(some(served, "the mock")))
    }

    /// Types `text` into `terminal`, as an attached client.
    fn type_into(&self, terminal: &serde_json::Value, text: &str) {
        let mut stream = ok(UnixStream::connect(self.root.join("data/patchbayd.sock")));
        let mut replies = BufReader::new(ok(stream.try_clone()));
        let bytes = base64::engine::general_purpose::STANDARD.encode(text);
        for (id, method, params) in [
            (
                1,
                "initialize",
                serde_json::json!({"client": "e2e", "protocol_version": protocol_version()}),
            ),
            (
                2,
                "terminal.input",
                serde_json::json!({"terminal": terminal, "bytes": bytes}),
            ),
        ] {
            let call = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method,
                "params": params});
            ok(writeln!(stream, "{call}"));
            let mut reply = String::new();
            ok(replies.read_line(&mut reply));
            assert!(reply.contains("\"result\""), "{method}: {reply}");
        }
    }

    /// The messages in Claude Code's transcripts.
    fn messages(&self) -> Vec<String> {
        self.transcripts()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|line| line["type"] == "user")
            .filter_map(|line| Some(line["message"]["content"].as_str()?.to_string()))
            .collect()
    }

    /// Claude Code's transcripts, each under its path.
    fn transcripts(&self) -> String {
        let projects = ok(fs::read_dir(self.root.join("home/.claude/projects")));
        projects
            .flat_map(|project| ok(fs::read_dir(ok(project).path())))
            .map(|file| ok(file).path())
            .filter_map(|path| Some((fs::read_to_string(&path).ok()?, path)))
            .map(|(text, path)| format!("--- {}\n{text}", path.display()))
            .collect()
    }

    fn patchbay(&self, args: &[&str]) -> Output {
        ok(command(&binary("patchbay"), &self.env).args(args).output())
    }

    fn wait_until(&self, what: &str, mut done: impl FnMut() -> bool) {
        let until = Instant::now() + PATIENCE;
        while !done() {
            let refused = self.mock.refusals.borrow().clone();
            if !refused.is_empty() {
                self.fail(&format!(
                    "the mock refused, waiting until {what}: {refused:?}"
                ));
            }
            if Instant::now() > until {
                self.fail(&format!("gave up waiting until {what}"));
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    /// Panics with everything that says where a run stalled.
    fn fail(&self, why: &str) -> ! {
        let log = fs::read_to_string(self.root.join("patchbayd.log")).unwrap_or_default();
        panic!(
            "{why}\n--- asks\n{}\n--- patchbayd.log\n{}\n--- terminals\n{}",
            text(&self.patchbay(&["asks"])),
            tail(&log, 4000),
            screens(&self.root.join("data/recordings")),
        );
    }
}

impl Drop for E2e {
    fn drop(&mut self) {
        // SIGTERM, so the daemon ends its runs' programs with it.
        let _ = Command::new("kill")
            .arg(self.daemon.id().to_string())
            .status();
        let _ = self.daemon.wait();
    }
}

/// The version the daemon speaks, as its generated reference gives it.
fn protocol_version() -> &'static str {
    let reference = include_str!("../../../docs/protocol.md");
    let after = reference.split("Protocol version ").nth(1);
    let version = after.and_then(|rest| rest.split(". ").next());
    some(version, "a version in docs/protocol.md")
}

/// The `.claude.json` that skips onboarding, the theme picker, the API key
/// question and the folder trust dialog, which would each stall a terminal.
/// Claude Code 2.1.296 keys a worktree's trust on its repo's root.
fn write_claude_config(home: &Path, repo: &Path) {
    let config = serde_json::json!({
        "hasCompletedOnboarding": true,
        "theme": "dark",
        "customApiKeyResponses": {
            "approved": [&CANARY_KEY[CANARY_KEY.len() - 20..]],
            "rejected": [],
        },
        "projects": {repo.display().to_string(): {"hasTrustDialogAccepted": true}},
    });
    ok(fs::write(home.join(".claude.json"), config.to_string()));
}

/// A binary `just e2e` built, beside `mock-anthropic`'s own. Not found from this
/// test's program: where Cargo puts that one changes between versions.
fn binary(name: &str) -> PathBuf {
    let built = Path::new(env!("CARGO_BIN_EXE_mock-anthropic")).with_file_name(name);
    assert!(built.is_file(), "{} isn't built: run `just e2e`", name);
    built
}

/// `program` with `env` and nothing of the person's own.
fn command(program: &Path, env: &[(&str, String)]) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::null());
    command
}

fn git(repo: &Path, args: &[&str]) {
    let status = ok(Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=e2e", "-c", "user.email=e2e@example.com"])
        .args(args)
        .status());
    assert!(status.success(), "git {args:?}");
}

/// The end of each terminal's recording, escape sequences left out.
fn screens(recordings: &Path) -> String {
    let mut screens = String::new();
    for file in fs::read_dir(recordings).into_iter().flatten().flatten() {
        let mut bytes = Vec::new();
        for line in fs::read_to_string(file.path()).unwrap_or_default().lines() {
            let frame: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
            if let Some(data) = frame["bytes_b64"].as_str() {
                let decoded = base64::engine::general_purpose::STANDARD.decode(data);
                bytes.extend(decoded.unwrap_or_default());
            }
        }
        let plain = without_escapes(&String::from_utf8_lossy(&bytes));
        screens.push_str(&format!(
            "{:?}:\n{}\n",
            file.file_name(),
            tail(&plain, 3000)
        ));
    }
    screens
}

fn without_escapes(text: &str) -> String {
    let mut plain = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // Up to the letter that ends a control sequence.
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
            plain.push(' ');
        } else {
            plain.push(c);
        }
    }
    plain
}

fn tail(text: &str, chars: usize) -> &str {
    match text.char_indices().rev().nth(chars) {
        Some((start, _)) => &text[start..],
        None => text,
    }
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn ok<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{error}"),
    }
}

fn some<T>(value: Option<T>, what: &str) -> T {
    match value {
        Some(value) => value,
        None => panic!("{what}"),
    }
}
