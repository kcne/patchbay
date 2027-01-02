//! The headless Claude Code launch (#128): specs, plugin, first message and stream.

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use pb_core::{AgentStep, Autonomy, Outcome, RouteStep, RunKey, SessionId, SkillRef};
use pb_harness::claude_code::{
    self, ConductorRun, FirstMessage, HeadlessRun, LaunchSpec, PermissionReply,
    PermissionRequestInput, PluginFile, ReportRule, Resume, RunSettings, Signal, StepRef,
    StopBlock, StopInput, StreamError,
};
use serde_json::{Value, json};

const INIT: &str = include_str!("fixtures/claude-code/2.1.296/stream-system-init.json");
const RATE_LIMIT: &str = include_str!("fixtures/claude-code/2.1.296/stream-rate-limit-event.json");

fn ok<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("unexpected error: {error}"),
    }
}

fn agent(extra: Value) -> AgentStep {
    let mut step = json!({"id": "impl", "harness": "claude-code"});
    merge(&mut step, extra);
    ok(serde_json::from_value(step))
}

fn route(extra: Value) -> RouteStep {
    let mut step = json!({"id": "triage", "harness": "claude-code"});
    merge(&mut step, extra);
    ok(serde_json::from_value(step))
}

fn merge(base: &mut Value, extra: Value) {
    if let (Some(base), Value::Object(extra)) = (base.as_object_mut(), extra) {
        base.extend(extra);
    }
}

fn outcome(name: &str) -> Outcome {
    ok(name.parse())
}

fn skill(text: &str) -> SkillRef {
    ok(SkillRef::new(text))
}

struct Fixture {
    session: SessionId,
    run: RunKey,
    workdir: PathBuf,
    handoff: PathBuf,
    claude: PathBuf,
    settings: PathBuf,
    outcomes: Vec<Outcome>,
}

impl Fixture {
    fn new() -> Self {
        Fixture {
            session: ok(SessionId::new("11111111-1111-4111-8111-111111111111")),
            run: ok("p1/impl#1".parse()),
            workdir: PathBuf::from("/work/rate-limit"),
            handoff: PathBuf::from("/work/rate-limit/.patchbay/handoffs/01-impl-r1.md"),
            claude: PathBuf::from("claude"),
            settings: PathBuf::from("/runs/r1/settings.json"),
            outcomes: vec![Outcome::Success, Outcome::Fail],
        }
    }

    fn spec(&self, step: StepRef<'_>, autonomy: Autonomy, plugin_dir: Option<&Path>) -> LaunchSpec {
        claude_code::headless(&HeadlessRun {
            plugin_dir,
            ..self.run(step, autonomy, "do the thing")
        })
    }

    fn run<'a>(
        &'a self,
        step: StepRef<'a>,
        autonomy: Autonomy,
        message: &'a str,
    ) -> HeadlessRun<'a> {
        HeadlessRun {
            step,
            message,
            workdir: &self.workdir,
            session: &self.session,
            autonomy,
            run: &self.run,
            handoff: &self.handoff,
            outcomes: &self.outcomes,
            jobs: 4,
            plugin_dir: None,
            claude: &self.claude,
            settings: &self.settings,
            socket: None,
        }
    }

    /// Continues the fixture's run of a plain agent step, in its own session.
    fn continued(&self, message: &str) -> LaunchSpec {
        let step = agent(json!({}));
        claude_code::continue_session(
            &self.run(StepRef::Agent(&step), Autonomy::Manual, message),
            Resume::Same,
        )
    }
}

fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == flag && pair[1] == value)
}

fn env_of<'a>(spec: &'a LaunchSpec, name: &str) -> Option<&'a str> {
    spec.env
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn message(input: FirstMessage<'_>) -> String {
    claude_code::first_message(&input)
}

fn base_message() -> FirstMessage<'static> {
    FirstMessage {
        skill: None,
        prompt: None,
        brief: "Add a rate limit",
        previous_handoff: None,
        note: None,
        earlier_runs: false,
        report: ReportRule::Agent,
    }
}

fn position(text: &str, part: &str) -> usize {
    match text.find(part) {
        Some(at) => at,
        None => panic!("{part:?} missing from {text:?}"),
    }
}

#[test]
fn headless_spec_passes_message_session_and_model() {
    let fx = Fixture::new();
    let step = agent(json!({"model": "m", "effort": "high"}));

    let spec = fx.spec(StepRef::Agent(&step), Autonomy::Manual, None);

    let wanted = [
        "-p",
        "--session-id",
        "11111111-1111-4111-8111-111111111111",
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        "m",
        "--effort",
        "high",
    ];
    let args: Vec<&str> = spec.args.iter().map(String::as_str).collect();
    assert!(
        args.windows(wanted.len()).any(|window| window == wanted),
        "{args:?}"
    );
    assert!(args.ends_with(&["--", "do the thing"]), "{args:?}");
    assert_eq!(spec.cwd, fx.workdir);
    assert_eq!(spec.program, PathBuf::from("claude"));
}

#[test]
fn continue_spec_resumes_the_session_from_the_runs_workdir() {
    let fx = Fixture::new();

    let old = ok(SessionId::new("22222222-2222-4222-8222-222222222222"));
    let step = agent(json!({}));

    let plain = fx.continued("");
    let forked = claude_code::continue_session(
        &fx.run(StepRef::Agent(&step), Autonomy::Manual, "go on"),
        Resume::Fork { from: &old },
    );

    assert!(has_pair(&plain.args, "--resume", fx.session.as_str()));
    assert!(!plain.args.contains(&"--fork-session".to_string()));
    assert!(!plain.args.contains(&"--session-id".to_string()));
    // Without a message it is still headless, never an interactive `claude`.
    assert!(plain.args.contains(&"-p".to_string()), "{:?}", plain.args);
    assert!(!plain.args.contains(&String::new()), "{:?}", plain.args);
    assert!(has_pair(&forked.args, "--resume", old.as_str()));
    assert!(forked.args.contains(&"--fork-session".to_string()));
    // Patchbay picks the fork's id, as it does a fresh session's.
    assert!(has_pair(&forked.args, "--session-id", fx.session.as_str()));
    assert!(forked.args.contains(&"-p".to_string()));
    assert_eq!(forked.args.last().map(String::as_str), Some("go on"));
    assert_eq!(forked.cwd, fx.workdir);
    assert_eq!(plain.cwd, fx.workdir);
}

#[test]
fn autonomy_maps_to_permission_mode() {
    let fx = Fixture::new();
    let step = agent(json!({}));

    for (autonomy, mode) in [
        (Autonomy::Manual, "manual"),
        (Autonomy::Auto, "auto"),
        (Autonomy::Bypass, "bypassPermissions"),
    ] {
        let spec = fx.spec(StepRef::Agent(&step), autonomy, None);

        assert!(has_pair(&spec.args, "--permission-mode", mode), "{mode}");
        assert!(
            has_pair(&spec.args, "--permission-prompts", "none"),
            "{mode}"
        );
    }
}

#[test]
fn first_message_has_skill_or_prompt_brief_handoff_and_note() {
    let review = skill("project:review");

    let text = message(FirstMessage {
        skill: Some(&review),
        previous_handoff: Some("PREVIOUS HANDOFF"),
        note: Some("MIND THE TESTS"),
        earlier_runs: true,
        ..base_message()
    });

    let order = [
        "/patchbay-worker:review",
        "Add a rate limit",
        "PREVIOUS HANDOFF",
        "MIND THE TESTS",
        ".patchbay/handoffs",
        "$PATCHBAY_HANDOFF",
        "patchbay report",
    ];
    let at: Vec<usize> = order.iter().map(|part| position(&text, part)).collect();
    assert!(
        at.windows(2).all(|pair| pair[0] < pair[1]),
        "{at:?} in {text}"
    );

    let plain = message(FirstMessage {
        prompt: Some("Fix the bug"),
        ..base_message()
    });
    assert!(position(&plain, "Fix the bug") < position(&plain, "Add a rate limit"));
}

#[test]
fn first_message_passes_the_prompt_as_the_skills_arguments() {
    let review = skill("library:review");

    let text = message(FirstMessage {
        skill: Some(&review),
        prompt: Some("the auth module"),
        ..base_message()
    });

    assert!(
        text.starts_with("/patchbay-worker:review the auth module"),
        "{text}"
    );
}

#[test]
fn first_message_without_skill_or_prompt_starts_at_the_brief() {
    let text = message(base_message());

    assert!(text.starts_with("Add a rate limit"), "{text}");
}

#[test]
fn first_message_points_at_earlier_runs_after_the_first() {
    let first = message(base_message());
    let later = message(FirstMessage {
        earlier_runs: true,
        ..base_message()
    });

    assert!(!first.contains(".patchbay/handoffs"), "{first}");
    assert!(later.contains(".patchbay/handoffs"), "{later}");
    assert!(later.contains("message.md"), "{later}");
}

#[test]
fn first_message_ends_with_the_report_rule() {
    let small = outcome("small");
    let large = outcome("large");
    let outcomes = [small, large];

    let agent_text = message(base_message());
    let route_text = message(FirstMessage {
        report: ReportRule::Route(&outcomes),
        ..base_message()
    });

    assert!(
        agent_text
            .trim_end()
            .ends_with("report `fail` if you cannot finish."),
        "{agent_text}"
    );
    assert!(
        route_text
            .trim_end()
            .ends_with("patchbay report --outcome <small|large>"),
        "{route_text}"
    );
}

#[test]
fn skill_runs_through_the_run_plugin() {
    let fx = Fixture::new();
    let review = skill("project:review");
    let folder = Path::new("/work/rate-limit/.claude/skills/review");

    let plugin = claude_code::run_plugin(&review, folder);

    assert!(plugin.files.iter().any(|file| matches!(file,
        PluginFile::Text { path, text }
            if path == Path::new(".claude-plugin/plugin.json")
                && serde_json::from_str::<Value>(text).map(|v| v["name"] == "patchbay-worker").unwrap_or(false))));
    assert!(plugin.files.contains(&PluginFile::Link {
        path: PathBuf::from("skills/review"),
        target: folder.to_path_buf(),
    }));

    let with = agent(json!({"skill": "project:review"}));
    let without = agent(json!({}));
    let dir = Path::new("/run/plugin");
    let spec = fx.spec(StepRef::Agent(&with), Autonomy::Manual, Some(dir));
    assert!(has_pair(&spec.args, "--plugin-dir", "/run/plugin"));
    let spec = fx.spec(StepRef::Agent(&without), Autonomy::Manual, Some(dir));
    assert!(!spec.args.contains(&"--plugin-dir".to_string()));
}

#[test]
fn env_holds_the_run_handoff_and_outcomes() {
    let mut fx = Fixture::new();
    let step = agent(json!({}));
    let routed = route(json!({}));

    let agent_spec = fx.spec(StepRef::Agent(&step), Autonomy::Manual, None);
    fx.outcomes = vec![outcome("small"), outcome("large")];
    let route_spec = fx.spec(StepRef::Route(&routed), Autonomy::Manual, None);

    assert_eq!(env_of(&agent_spec, "PATCHBAY_RUN"), Some("p1/impl#1"));
    assert_eq!(
        env_of(&agent_spec, "PATCHBAY_HANDOFF"),
        Some("/work/rate-limit/.patchbay/handoffs/01-impl-r1.md")
    );
    assert_eq!(
        env_of(&agent_spec, "PATCHBAY_OUTCOMES"),
        Some("success,fail")
    );
    assert_eq!(
        env_of(&route_spec, "PATCHBAY_OUTCOMES"),
        Some("small,large")
    );
}

#[test]
fn patchbay_claude_overrides_the_program() {
    let custom = std::ffi::OsString::from("/opt/fake-agent");

    assert_eq!(claude_code::claude_program(None), PathBuf::from("claude"));
    assert_eq!(
        claude_code::claude_program(Some(&custom)),
        PathBuf::from("/opt/fake-agent")
    );
}

#[test]
fn stream_init_gives_the_session() {
    let signal = ok(claude_code::signal(&compact(INIT)));

    assert_eq!(
        signal,
        Some(Signal::SessionStarted {
            session: ok(SessionId::new("44444444-4444-4444-8444-444444444444")),
            version: "2.1.296".to_string(),
        })
    );
}

#[test]
fn stream_init_without_a_version_is_an_error() {
    let mut init: Value = ok(serde_json::from_str(INIT));
    init.as_object_mut()
        .map(|init| init.remove("claude_code_version"));

    let result = claude_code::signal(&init.to_string());

    assert!(matches!(
        result,
        Err(StreamError::Missing("claude_code_version"))
    ));
}

#[test]
fn stream_rejected_rate_limit_gives_its_reset() {
    let mut rejected: Value = ok(serde_json::from_str(RATE_LIMIT));
    rejected["rate_limit_info"]["status"] = json!("rejected");

    let limit = ok(claude_code::signal(&rejected.to_string()));
    let allowed = ok(claude_code::signal(&compact(RATE_LIMIT)));

    assert_eq!(
        limit,
        Some(Signal::LimitReached {
            resets_at: Timestamp::from_second(1_791_864_000).unwrap_or_default()
        })
    );
    assert_eq!(allowed, None);
}

#[test]
fn stream_unknown_lines_are_none_and_non_json_is_an_error() {
    assert_eq!(ok(claude_code::signal(r#"{"type":"assistant"}"#)), None);
    assert!(matches!(
        claude_code::signal("not json"),
        Err(StreamError::NotJson(_))
    ));
}

fn compact(json: &str) -> String {
    let value: Value = ok(serde_json::from_str(json));
    value.to_string()
}

// qa (#128): edge cases.

/// Claude Code reads an argument that starts with `-` as an option
/// (`Error: unknown option '- fix the login'`, 2.1.301), unless it follows `--`.
fn reads_as_the_prompt(args: &[String], message: &str) -> bool {
    let separator = args.iter().position(|arg| arg == "--");
    let at = args.iter().position(|arg| arg == message);
    matches!((separator, at), (Some(separator), Some(at)) if separator < at)
}

#[test]
fn headless_message_starting_with_a_dash_stays_the_prompt() {
    let fx = Fixture::new();
    let step = agent(json!({}));
    let text = message(FirstMessage {
        brief: "- fix the login\n- keep the session",
        ..base_message()
    });

    let spec = claude_code::headless(&HeadlessRun {
        step: StepRef::Agent(&step),
        message: &text,
        workdir: &fx.workdir,
        session: &fx.session,
        autonomy: Autonomy::Manual,
        run: &fx.run,
        handoff: &fx.handoff,
        outcomes: &fx.outcomes,
        jobs: 4,
        plugin_dir: None,
        claude: &fx.claude,
        settings: &fx.settings,
        socket: None,
    });

    assert!(reads_as_the_prompt(&spec.args, &text), "{:?}", spec.args);
}

#[test]
fn continue_message_starting_with_a_dash_stays_the_prompt() {
    let fx = Fixture::new();
    let note = "- also check the logout";

    let spec = fx.continued(note);

    assert!(reads_as_the_prompt(&spec.args, note), "{:?}", spec.args);
}

#[test]
fn continue_spec_always_passes_the_permission_mode() {
    let fx = Fixture::new();

    for fork in [false, true] {
        let old = ok(SessionId::new("22222222-2222-4222-8222-222222222222"));
        let step = agent(json!({}));
        let resume = if fork {
            Resume::Fork { from: &old }
        } else {
            Resume::Same
        };
        let spec = claude_code::continue_session(
            &fx.run(StepRef::Agent(&step), Autonomy::Manual, "go on"),
            resume,
        );

        assert!(
            spec.args.contains(&"--permission-mode".to_string()),
            "fork {fork}: {:?}",
            spec.args
        );
        assert!(
            has_pair(&spec.args, "--permission-prompts", "none"),
            "fork {fork}: {:?}",
            spec.args
        );
    }
}

#[test]
fn continue_spec_env_holds_the_run_and_handoff() {
    let fx = Fixture::new();

    let spec = fx.continued("go on");

    assert!(env_of(&spec, "PATCHBAY_RUN").is_some(), "{:?}", spec.env);
    assert!(
        env_of(&spec, "PATCHBAY_HANDOFF").is_some(),
        "{:?}",
        spec.env
    );
}

#[test]
fn headless_spec_without_model_or_effort_passes_neither() {
    let fx = Fixture::new();
    let step = agent(json!({}));

    let spec = fx.spec(StepRef::Agent(&step), Autonomy::Manual, None);

    assert!(
        !spec.args.contains(&"--model".to_string()),
        "{:?}",
        spec.args
    );
    assert!(
        !spec.args.contains(&"--effort".to_string()),
        "{:?}",
        spec.args
    );
    assert_eq!(
        spec.args
            .iter()
            .filter(|arg| *arg == "--permission-mode")
            .count(),
        1
    );
}

#[test]
fn every_effort_reaches_claude_by_its_name() {
    let fx = Fixture::new();

    for effort in ["low", "medium", "high"] {
        let step = route(json!({"effort": effort}));
        let spec = fx.spec(StepRef::Route(&step), Autonomy::Manual, None);

        assert!(has_pair(&spec.args, "--effort", effort), "{:?}", spec.args);
    }
}

#[test]
fn route_skill_goes_through_the_plugin_dir_and_no_plugin_dir_passes_none() {
    let fx = Fixture::new();
    let step = route(json!({"skill": "library:triage"}));

    let with = fx.spec(
        StepRef::Route(&step),
        Autonomy::Auto,
        Some(Path::new("/run/p")),
    );
    let without = fx.spec(StepRef::Route(&step), Autonomy::Auto, None);

    assert!(has_pair(&with.args, "--plugin-dir", "/run/p"));
    assert!(!without.args.contains(&"--plugin-dir".to_string()));
}

#[test]
fn run_plugin_links_the_skill_by_its_name_for_either_source() {
    let folder = Path::new("/lib/skills/triage");

    for text in ["project:triage", "library:triage"] {
        let plugin = claude_code::run_plugin(&skill(text), folder);

        assert!(
            plugin.files.contains(&PluginFile::Link {
                path: PathBuf::from("skills/triage"),
                target: folder.to_path_buf(),
            }),
            "{text}"
        );
        assert_eq!(plugin.files.len(), 2, "{text}");
    }
}

#[test]
fn first_message_with_skill_and_prompt_keeps_the_prompt_out_of_its_own_part() {
    let review = skill("project:review");

    let text = message(FirstMessage {
        skill: Some(&review),
        prompt: Some("the auth module"),
        ..base_message()
    });

    assert_eq!(text.matches("the auth module").count(), 1, "{text}");
}

#[test]
fn first_message_without_handoff_or_note_has_neither_heading() {
    let text = message(base_message());

    assert!(!text.contains("Previous handoff"), "{text}");
    assert!(!text.contains("Note from the person"), "{text}");
    assert!(text.contains("$PATCHBAY_HANDOFF"), "{text}");
}

#[test]
fn stream_lines_that_are_json_but_not_objects_are_none() {
    for line in [
        "[]",
        "42",
        "\"system\"",
        "null",
        r#"{"type":"system","subtype":"status"}"#,
    ] {
        assert_eq!(ok(claude_code::signal(line)), None, "{line}");
    }
}

#[test]
fn stream_init_without_a_session_is_an_error() {
    for line in [
        r#"{"type":"system","subtype":"init"}"#,
        r#"{"type":"system","subtype":"init","session_id":""}"#,
        r#"{"type":"system","subtype":"init","session_id":7}"#,
    ] {
        assert!(
            matches!(
                claude_code::signal(line),
                Err(StreamError::Missing("session_id"))
            ),
            "{line}"
        );
    }
}

#[test]
fn stream_rejected_limit_without_a_reset_is_an_error() {
    let mut rejected: Value = ok(serde_json::from_str(RATE_LIMIT));
    rejected["rate_limit_info"]["status"] = json!("rejected");
    rejected["rate_limit_info"]
        .as_object_mut()
        .map(|info| info.remove("resetsAt"));

    assert!(matches!(
        claude_code::signal(&rejected.to_string()),
        Err(StreamError::Missing("resetsAt"))
    ));
}

#[test]
fn stream_overage_rejected_while_allowed_is_not_a_limit() {
    // The fixture has `overageStatus: rejected` with `status: allowed_warning`.
    let value: Value = ok(serde_json::from_str(RATE_LIMIT));
    assert_eq!(value["rate_limit_info"]["overageStatus"], "rejected");

    assert_eq!(ok(claude_code::signal(&compact(RATE_LIMIT))), None);
}

#[test]
fn stream_lines_with_a_trailing_newline_still_parse() {
    let line = format!("{}\n", compact(INIT));

    assert!(matches!(
        ok(claude_code::signal(&line)),
        Some(Signal::SessionStarted { .. })
    ));
}

// resolve (#128): findings.

#[test]
fn an_empty_patchbay_claude_is_unset() {
    let empty = std::ffi::OsString::new();

    assert_eq!(
        claude_code::claude_program(Some(&empty)),
        PathBuf::from("claude")
    );
}

#[test]
fn continue_spec_keeps_the_steps_rules_model_and_plugin() {
    let fx = Fixture::new();
    let step = route(json!({
        "model": "m",
        "effort": "low",
        "skill": "project:triage",
        "permissions": {"allow": ["Read"], "deny": ["Bash(git push *)"]},
    }));
    let plugin = PathBuf::from("/runs/r1/plugin");

    let spec = claude_code::continue_session(
        &HeadlessRun {
            plugin_dir: Some(&plugin),
            ..fx.run(StepRef::Route(&step), Autonomy::Bypass, "go on")
        },
        Resume::Same,
    );

    assert!(has_pair(
        &spec.args,
        "--permission-mode",
        "bypassPermissions"
    ));
    assert!(has_pair(&spec.args, "--model", "m"));
    assert!(has_pair(&spec.args, "--effort", "low"));
    assert!(has_pair(&spec.args, "--settings", "/runs/r1/settings.json"));
    assert!(has_pair(&spec.args, "--plugin-dir", "/runs/r1/plugin"));
    assert_eq!(env_of(&spec, "PATCHBAY_OUTCOMES"), Some("success,fail"));
}

#[test]
fn continue_without_a_message_still_gives_claude_a_prompt() {
    let fx = Fixture::new();

    let spec = fx.continued("");

    // `claude -p --resume <id>` with no prompt and no stdin exits 1:
    // "No deferred tool marker found in the resumed session. … Provide a
    // prompt to continue". The daemon gives no stdin, so the spec must carry one.
    let separator = spec.args.iter().position(|arg| arg == "--");
    let prompt = separator.and_then(|at| spec.args.get(at + 1));
    assert!(
        prompt.is_some_and(|prompt| !prompt.trim().is_empty()),
        "{:?}",
        spec.args
    );
}

#[test]
fn a_headless_run_gets_its_share_of_the_machine() {
    let fx = Fixture::new();
    let step = agent(json!({}));

    let spec = fx.spec(StepRef::Agent(&step), Autonomy::Manual, None);

    assert_eq!(env_of(&spec, "CARGO_BUILD_JOBS"), Some("4"));
    assert_eq!(env_of(&spec, "NEXTEST_TEST_THREADS"), Some("4"));
}

#[test]
fn a_continued_run_keeps_its_share_of_the_machine() {
    let fx = Fixture::new();

    let spec = fx.continued("go on");

    assert_eq!(env_of(&spec, "CARGO_BUILD_JOBS"), Some("4"));
    assert_eq!(env_of(&spec, "NEXTEST_TEST_THREADS"), Some("4"));
}

#[test]
fn jobs_are_the_cores_divided_by_the_running_runs() {
    assert_eq!(claude_code::jobs_for(10, 1), 10);
    assert_eq!(claude_code::jobs_for(10, 3), 3);
    assert_eq!(claude_code::jobs_for(10, 4), 2);
}

#[test]
fn jobs_are_never_under_two() {
    assert_eq!(claude_code::jobs_for(10, 8), 2);
    assert_eq!(claude_code::jobs_for(2, 5), 2);
    assert_eq!(claude_code::jobs_for(1, 1), 2);
}

#[test]
fn jobs_with_no_running_run_are_all_the_cores() {
    assert_eq!(claude_code::jobs_for(8, 0), 8);
}

#[test]
fn the_first_message_says_to_run_everything_in_the_foreground() {
    let text = message(base_message());

    assert!(text.contains("in the foreground"), "{text}");
    assert!(text.contains("Monitor"), "{text}");
}

#[test]
fn the_run_plugin_and_the_operator_plugin_have_different_names() {
    let operator =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin/.claude-plugin/plugin.json");
    let operator: Value = ok(serde_json::from_str(&ok(std::fs::read_to_string(operator))));

    let run = claude_code::run_plugin(&skill("project:review"), Path::new("/work/review"));

    let name = run.files.iter().find_map(|file| match file {
        PluginFile::Text { path, text } if path == Path::new(".claude-plugin/plugin.json") => {
            serde_json::from_str::<Value>(text)
                .ok()
                .map(|v| v["name"].clone())
        }
        _ => None,
    });
    assert_eq!(name, Some(Value::from("patchbay-worker")));
    assert_ne!(name, Some(operator["name"].clone()));
}

const STOP: &str = include_str!("fixtures/claude-code/2.1.296/hook-stop.json");
const STOP_AFTER_BLOCK: &str =
    include_str!("fixtures/claude-code/2.1.296/hook-stop-after-block.json");
const ASK_BASH: &str =
    include_str!("fixtures/claude-code/2.1.296/hook-permission-request-bash.json");
const ASK_WRITE: &str =
    include_str!("fixtures/claude-code/2.1.296/hook-permission-request-write.json");
const ASK_REPORT: &str =
    include_str!("fixtures/claude-code/2.1.296/hook-permission-request-mcp-report.json");
const REPLY_STOP: &str = include_str!("fixtures/claude-code/2.1.296/reply-stop-block.json");
const REPLY_ALLOW: &str =
    include_str!("fixtures/claude-code/2.1.296/reply-permission-request-allow.json");
const REPLY_DENY: &str =
    include_str!("fixtures/claude-code/2.1.296/reply-permission-request-deny.json");

const REPORT_TOOL: &str = "mcp__plugin_patchbay-worker_patchbay__report";

fn ask(text: &str) -> PermissionRequestInput {
    ok(serde_json::from_str(text))
}

fn ask_with(tool: &str, input: Value) -> PermissionRequestInput {
    let mut request = ask(ASK_BASH);
    request.tool_name = tool.to_string();
    request.tool_input = input;
    request
}

fn permissions(value: Value) -> pb_core::Permissions {
    ok(serde_json::from_value(value))
}

#[test]
fn headless_run_passes_its_settings_file() {
    let fx = Fixture::new();
    let step = agent(json!({"permissions": {"allow": ["Read"], "deny": ["Bash(git push *)"]}}));
    let socket = PathBuf::from("/data/patchbayd.sock");
    let run = HeadlessRun {
        socket: Some(&socket),
        ..fx.run(StepRef::Agent(&step), Autonomy::Manual, "go on")
    };

    let fresh = claude_code::headless(&run);
    let continued = claude_code::continue_session(&run, Resume::Same);

    for spec in [&fresh, &continued] {
        assert!(
            has_pair(&spec.args, "--settings", "/runs/r1/settings.json"),
            "{:?}",
            spec.args
        );
        assert!(
            !spec
                .args
                .iter()
                .any(|arg| arg == "--allowedTools" || arg == "--disallowedTools")
        );
        assert_eq!(
            env_of(spec, "PATCHBAY_SOCKET"),
            Some("/data/patchbayd.sock")
        );
    }
    let without = fx.spec(StepRef::Agent(&step), Autonomy::Manual, None);
    assert_eq!(env_of(&without, "PATCHBAY_SOCKET"), None);
}

#[test]
fn settings_hold_the_stop_and_permission_hooks() {
    let pb = PathBuf::from("/opt/patchbay/patchbay");

    let value = claude_code::settings(&RunSettings {
        mode: pb_core::StepMode::Headless,
        patchbay: Some(&pb),
        permissions: None,
    });

    assert_eq!(
        value["hooks"],
        json!({
            "PreToolUse": [{"matcher": "AskUserQuestion", "hooks": [{
                "type": "command",
                "command": "/opt/patchbay/patchbay hook question",
                "timeout": 86400,
            }]}],
            "PermissionRequest": [{"hooks": [{
                "type": "command",
                "command": "/opt/patchbay/patchbay hook permission-request",
                "timeout": 86400,
            }]}],
            "Stop": [{"hooks": [{
                "type": "command",
                "command": "/opt/patchbay/patchbay hook stop",
            }]}],
            "StopFailure": [{"hooks": [{
                "type": "command",
                "command": "/opt/patchbay/patchbay hook stop-failure",
            }]}],
        })
    );
}

#[test]
fn hook_commands_quote_a_patchbay_path_with_a_space_or_quote() {
    let pb = PathBuf::from("/Users/me/Library/Application Support/it's/patchbay");

    let value = claude_code::settings(&RunSettings {
        mode: pb_core::StepMode::Headless,
        patchbay: Some(&pb),
        permissions: None,
    });

    let quoted = r#"'/Users/me/Library/Application Support/it'\''s/patchbay'"#;
    assert_eq!(
        value["hooks"]["Stop"][0]["hooks"][0]["command"],
        json!(format!("{quoted} hook stop"))
    );
    assert_eq!(
        value["hooks"]["PermissionRequest"][0]["hooks"][0]["command"],
        json!(format!("{quoted} hook permission-request"))
    );
}

#[test]
fn step_permissions_compile_into_settings() {
    let rules = permissions(json!({
        "allow": ["Bash(cargo *)"], "ask": ["Bash(git push *)"], "deny": ["Read(.env)"],
    }));

    let value = claude_code::settings(&RunSettings {
        mode: pb_core::StepMode::Headless,
        patchbay: None,
        permissions: Some(&rules),
    });

    assert_eq!(
        value["permissions"],
        json!({
            "allow": ["Bash(cargo *)", REPORT_TOOL],
            "ask": ["Bash(git push *)"],
            "deny": ["Read(.env)"],
        })
    );
}

#[test]
fn empty_rule_lists_are_left_out_but_allow_keeps_report() {
    let rules = permissions(json!({"deny": ["Read(.env)"]}));

    let value = claude_code::settings(&RunSettings {
        mode: pb_core::StepMode::Headless,
        patchbay: None,
        permissions: Some(&rules),
    });

    assert_eq!(
        value["permissions"],
        json!({"allow": [REPORT_TOOL], "deny": ["Read(.env)"]})
    );
}

#[test]
fn settings_without_patchbay_have_no_hooks() {
    let rules = permissions(json!({"allow": ["Read"]}));

    let value = claude_code::settings(&RunSettings {
        mode: pb_core::StepMode::Headless,
        patchbay: None,
        permissions: Some(&rules),
    });

    assert!(value.get("hooks").is_none(), "{value}");
    assert_eq!(value["permissions"]["allow"], json!(["Read", REPORT_TOOL]));
}

#[test]
fn stop_payload_parses_from_a_recorded_fixture() {
    let first: StopInput = ok(serde_json::from_str(STOP));
    let after_block: StopInput = ok(serde_json::from_str(STOP_AFTER_BLOCK));

    assert_eq!(first.session_id, "11111111-1111-4111-8111-111111111111");
    assert!(!first.stop_hook_active);
    assert_eq!(first.cwd, PathBuf::from("/work/repo"));
    assert!(
        first
            .transcript_path
            .ends_with("11111111-1111-4111-8111-111111111111.jsonl")
    );
    assert!(after_block.stop_hook_active);
}

#[test]
fn permission_request_payload_parses_from_a_recorded_fixture() {
    let bash = ask(ASK_BASH);
    let write = ask(ASK_WRITE);
    let report = ask(ASK_REPORT);

    assert_eq!(bash.tool_name, "Bash");
    assert_eq!(bash.tool_input["command"], "touch one.txt");
    assert_eq!(bash.permission_suggestions.len(), 2);
    assert_eq!(bash.permission_mode, "default");
    assert_eq!(bash.cwd, PathBuf::from("/work/repo"));
    assert_eq!(write.tool_name, "Write");
    assert_eq!(report.tool_name, "mcp__plugin_patchbay_patchbay__report");
    assert_eq!(report.session_id, "44444444-4444-4444-8444-444444444444");
}

fn value_of(text: &str) -> Value {
    ok(serde_json::from_str(text))
}

#[test]
fn replies_render_as_claude_code_reads_them() {
    let block = StopBlock {
        reason: "Patchbay: before you stop, write HANDOFF.md with the section ## What I did."
            .to_string(),
    };
    let deny = PermissionReply::Deny {
        message: Some("spike: not needed".to_string()),
    };

    assert_eq!(block.to_json(), value_of(REPLY_STOP));
    assert_eq!(PermissionReply::Allow.to_json(), value_of(REPLY_ALLOW));
    assert_eq!(deny.to_json(), value_of(REPLY_DENY));
}

#[test]
fn a_deny_without_a_message_carries_none() {
    let value = PermissionReply::Deny { message: None }.to_json();

    assert_eq!(
        value["hookSpecificOutput"]["decision"],
        json!({"behavior": "deny"})
    );
}

#[test]
fn ask_text_is_short_for_known_tools() {
    assert_eq!(
        claude_code::ask_text(&ask(ASK_BASH)),
        "Bash: touch one.txt  ·  always: Bash(touch:*)"
    );
    assert_eq!(
        claude_code::ask_text(&ask(ASK_WRITE)),
        "Write: color.txt  ·  always: Write(./color.txt)"
    );
    let web = ask_with("WebFetch", json!({"url": "https://example.com"}));
    assert_eq!(
        claude_code::ask_text(&web),
        "WebFetch: https://example.com  ·  always: WebFetch(domain:example.com)"
    );
    let grep = ask_with("Grep", json!({"pattern": "todo"}));
    assert_eq!(claude_code::ask_text(&grep), "Grep: todo  ·  always: Grep");
}

#[test]
fn ask_text_keeps_a_path_outside_the_cwd_whole() {
    let write = ask_with("Edit", json!({"file_path": "/etc/hosts"}));

    assert_eq!(
        claude_code::ask_text(&write),
        "Edit: /etc/hosts  ·  always: Edit(//etc/hosts)"
    );
}

#[test]
fn ask_text_falls_back_to_compact_json() {
    let text = claude_code::ask_text(&ask(ASK_REPORT));

    assert!(
        text.starts_with("mcp__plugin_patchbay_patchbay__report: {\"outcome\":\"success\""),
        "{text}"
    );
    assert!(!text.contains('\n'));
    let missing = ask_with("Bash", json!({"description": "x"}));
    assert_eq!(
        claude_code::ask_text(&missing),
        "Bash: {\"description\":\"x\"}"
    );
}

#[test]
fn ask_text_keeps_a_multiline_command_whole() {
    let command = "cargo fmt\ncargo test\n";
    let bash = ask_with("Bash", json!({"command": command}));

    assert_eq!(
        claude_code::ask_text(&bash),
        format!("Bash: {command}  ·  always: Bash({command})")
    );
}

#[test]
fn ask_text_keeps_the_path_when_it_is_the_workdir() {
    let request = ask(ASK_BASH);
    let cwd = request.cwd.to_string_lossy().into_owned();
    let write = ask_with("Write", json!({"file_path": cwd}));

    assert_eq!(
        claude_code::ask_text(&write),
        format!("Write: {cwd}  ·  always: Write(/{cwd})")
    );
}

#[test]
fn a_step_allowing_the_report_tool_gets_it_once() {
    let rules = permissions(json!({"allow": [REPORT_TOOL, "Read"]}));

    let value = claude_code::settings(&RunSettings {
        mode: pb_core::StepMode::Headless,
        patchbay: None,
        permissions: Some(&rules),
    });

    assert_eq!(value["permissions"]["allow"], json!([REPORT_TOOL, "Read"]));
}

fn rule_of(tool: &str, input: Value) -> claude_code::SessionRule {
    match claude_code::session_rule(&ask_with(tool, input)) {
        Some(rule) => rule,
        None => panic!("no rule for {tool}"),
    }
}

fn bash_rule(command: &str) -> Option<String> {
    rule_of("Bash", json!({"command": command})).content
}

#[test]
fn always_allows_the_tool_and_adds_a_session_rule() {
    let reply = PermissionReply::AllowForSession {
        rule: claude_code::SessionRule {
            tool: "Bash".to_string(),
            content: Some("cargo test:*".to_string()),
        },
    };

    assert_eq!(
        reply.to_json()["hookSpecificOutput"]["decision"],
        json!({"behavior": "allow", "updatedPermissions": [{
            "type": "addRules",
            "rules": [{"toolName": "Bash", "ruleContent": "cargo test:*"}],
            "behavior": "allow",
            "destination": "session",
        }]})
    );
}

#[test]
fn a_bash_rule_is_the_commands_prefix() {
    assert_eq!(
        bash_rule("cargo test -p pb-core").as_deref(),
        Some("cargo test:*")
    );
    assert_eq!(bash_rule("ls -la").as_deref(), Some("ls:*"));
    assert_eq!(bash_rule("./x.sh a").as_deref(), Some("./x.sh:*"));
    assert_eq!(rule_of("Bash", json!({"command": "ls"})).tool, "Bash");
}

#[test]
fn claude_codes_own_suggestions_are_never_echoed() {
    let request = ask(ASK_BASH);
    assert_eq!(request.permission_suggestions.len(), 2);

    let reply = PermissionReply::AllowForSession {
        rule: claude_code::session_rule(&request).expect("a rule"),
    }
    .to_json();

    let updates = &reply["hookSpecificOutput"]["decision"]["updatedPermissions"];
    assert_eq!(updates.as_array().map(Vec::len), Some(1));
    assert_eq!(updates[0]["type"], "addRules");
}

#[test]
fn a_compound_bash_command_gets_an_exact_rule() {
    for command in ["a && b", "a | b", "a; b", "echo $(date)", "echo `date`"] {
        assert_eq!(bash_rule(command).as_deref(), Some(command), "{command}");
    }
}

#[test]
fn a_file_rule_is_the_files_directory() {
    let edit = |path: &str| rule_of("Edit", json!({"file_path": path}));

    assert_eq!(
        edit("/work/repo/crates/pb-core/src/x.rs")
            .content
            .as_deref(),
        Some("crates/pb-core/src/**")
    );
    assert_eq!(edit("/work/repo/x.rs").content.as_deref(), Some("./x.rs"));
    assert_eq!(edit("/etc/hosts").content.as_deref(), Some("//etc/hosts"));
    assert_eq!(edit("/work/repo").content.as_deref(), Some("//work/repo"));
    assert_eq!(edit("/work/repo/a/b.rs").tool, "Edit");
}

#[test]
fn a_known_tool_missing_its_field_gets_no_rule() {
    let request =
        |tool: &str| claude_code::session_rule(&ask_with(tool, json!({"description": "x"})));

    for tool in [
        "Bash",
        "Edit",
        "Write",
        "MultiEdit",
        "Read",
        "NotebookEdit",
        "WebFetch",
    ] {
        assert_eq!(request(tool), None, "{tool}");
    }
    assert_eq!(
        claude_code::session_rule(&ask_with("WebFetch", json!({"url": "https://"}))),
        None
    );
}

#[test]
fn a_web_fetch_rule_is_its_domain() {
    let rule = rule_of("WebFetch", json!({"url": "https://example.com/a/b?q=1"}));

    assert_eq!(rule.tool, "WebFetch");
    assert_eq!(rule.content.as_deref(), Some("domain:example.com"));
}

#[test]
fn another_tool_gets_its_name_alone() {
    let rule = rule_of("Grep", json!({"pattern": "todo"}));

    assert_eq!(rule.tool, "Grep");
    assert_eq!(rule.content, None);
    let json = PermissionReply::AllowForSession { rule }.to_json();
    let added = &json["hookSpecificOutput"]["decision"]["updatedPermissions"][0]["rules"][0];
    assert!(added.get("ruleContent").is_none(), "{added}");
}

#[test]
fn the_ask_text_names_the_rule() {
    let bash = ask_with("Bash", json!({"command": "cargo test -p pb-core"}));

    assert_eq!(
        claude_code::ask_text(&bash),
        "Bash: cargo test -p pb-core  ·  always: Bash(cargo test:*)"
    );
}

#[test]
fn an_interactive_launch_has_no_print_flag_and_keeps_the_session_settings_and_plugin() {
    let fx = Fixture::new();
    let step = agent(json!({"model": "opus", "effort": "high", "skill": "project:build"}));
    let plugin = PathBuf::from("/runs/r1/plugin");
    let run = HeadlessRun {
        plugin_dir: Some(&plugin),
        ..fx.run(StepRef::Agent(&step), Autonomy::Manual, "do the thing")
    };

    let spec = claude_code::interactive(&run);
    let headless = claude_code::headless(&run);

    let args = &spec.args;
    for flag in ["-p", "--output-format", "--verbose"] {
        assert!(!args.iter().any(|arg| arg == flag), "{flag} in {args:?}");
    }
    let after = |flag: &str| {
        let at = args.iter().position(|arg| arg == flag);
        at.and_then(|at| args.get(at + 1)).cloned()
    };
    assert_eq!(after("--session-id"), Some(fx.session.as_str().to_string()));
    assert_eq!(
        after("--settings"),
        Some("/runs/r1/settings.json".to_string())
    );
    assert_eq!(after("--plugin-dir"), Some("/runs/r1/plugin".to_string()));
    assert_eq!(after("--permission-mode"), Some("manual".to_string()));
    assert_eq!(after("--model"), Some("opus".to_string()));
    assert_eq!(after("--effort"), Some("high".to_string()));
    assert_eq!(args.last().map(String::as_str), Some("do the thing"));
    assert_eq!(spec.env, headless.env);
    assert_eq!(spec.cwd, headless.cwd);
    assert_eq!(spec.program, headless.program);
}

#[test]
fn an_interactive_launch_without_a_first_message_passes_no_prompt() {
    let fx = Fixture::new();
    let step = agent(json!({}));

    let spec = claude_code::interactive(&fx.run(StepRef::Agent(&step), Autonomy::Manual, "  "));

    assert!(
        !spec.args.iter().any(|arg| arg.trim().is_empty()),
        "{:?}",
        spec.args
    );
    assert!(!spec.args.iter().any(|arg| arg == "--"), "{:?}", spec.args);
}

#[test]
fn continuing_an_interactive_run_resumes_its_session() {
    let fx = Fixture::new();
    let step = agent(json!({}));

    let with_message = claude_code::continue_interactive(
        &fx.run(StepRef::Agent(&step), Autonomy::Manual, "and the docs"),
        Resume::Same,
    );
    let carry_on = claude_code::continue_interactive(
        &fx.run(StepRef::Agent(&step), Autonomy::Manual, ""),
        Resume::Same,
    );

    for spec in [&with_message, &carry_on] {
        assert!(!spec.args.iter().any(|arg| arg == "-p"), "{:?}", spec.args);
        let at = spec.args.iter().position(|arg| arg == "--resume");
        let session = at.and_then(|at| spec.args.get(at + 1));
        assert_eq!(session.map(String::as_str), Some(fx.session.as_str()));
    }
    assert_eq!(
        with_message.args.last().map(String::as_str),
        Some("and the docs")
    );
    assert_eq!(
        carry_on.args.last().map(String::as_str),
        Some(claude_code::CARRY_ON)
    );
}

#[test]
fn interactive_settings_add_session_end_and_the_statusline() {
    let pb = PathBuf::from("/opt/patchbay/patchbay");

    let interactive = claude_code::settings(&RunSettings {
        patchbay: Some(&pb),
        permissions: None,
        mode: pb_core::StepMode::Interactive,
    });
    let headless = claude_code::settings(&RunSettings {
        patchbay: Some(&pb),
        permissions: None,
        mode: pb_core::StepMode::Headless,
    });

    let hooks = &interactive["hooks"];
    assert_eq!(
        hooks["PermissionRequest"],
        headless["hooks"]["PermissionRequest"]
    );
    assert_eq!(hooks["Stop"], headless["hooks"]["Stop"]);
    assert_eq!(
        hooks["SessionEnd"],
        json!([{"hooks": [{
            "type": "command",
            "command": "/opt/patchbay/patchbay hook session-end",
        }]}])
    );
    assert_eq!(
        interactive["statusLine"],
        json!({"type": "command", "command": "/opt/patchbay/patchbay statusline --then-user"})
    );
    assert!(headless["hooks"].get("SessionEnd").is_none());
    assert!(headless.get("statusLine").is_none());
}

#[test]
fn an_interactive_runs_settings_hook_user_prompt_submit() {
    let pb = PathBuf::from("/opt/patchbay/patchbay");
    let file = |mode| {
        claude_code::settings(&RunSettings {
            patchbay: Some(&pb),
            permissions: None,
            mode,
        })
    };

    let interactive = file(pb_core::StepMode::Interactive);
    let headless = file(pb_core::StepMode::Headless);

    assert_eq!(
        interactive["hooks"]["UserPromptSubmit"],
        json!([{"hooks": [{
            "type": "command",
            "command": "/opt/patchbay/patchbay hook user-prompt-submit",
        }]}])
    );
    assert!(headless["hooks"].get("UserPromptSubmit").is_none());
}

// Question asks and terminal answers (#409).

const QUESTION: &str =
    include_str!("fixtures/claude-code/2.1.296/hook-pre-tool-use-ask-user-question.json");
const QUESTION_REPLY: &str =
    include_str!("fixtures/claude-code/2.1.296/reply-pre-tool-use-ask-user-question-answers.json");
const RAN_BASH: &str = include_str!("fixtures/claude-code/2.1.296/hook-post-tool-use-bash.json");
const FAILED_BASH: &str =
    include_str!("fixtures/claude-code/2.1.296/hook-post-tool-use-failure-bash.json");

#[test]
fn the_question_reply_holds_the_questions_and_their_answers() {
    let input = ok(claude_code::question_input(&ok(serde_json::from_str(
        QUESTION,
    ))));

    let reply = claude_code::question_reply(&input, &["Blue".to_string()]);

    assert_eq!(reply, ok(serde_json::from_str::<Value>(QUESTION_REPLY)));
}

#[test]
fn the_question_reply_keeps_what_patchbay_does_not_read() {
    let questions = json!({"questions": [{
        "question": "Which?", "multiSelect": true, "new": 1,
        "options": [{"label": "A", "preview": "a()"}],
    }], "metadata": {"source": "x"}});
    let input = ok(claude_code::question_input(
        &json!({"tool_input": questions.clone()}),
    ));

    let reply = claude_code::question_reply(&input, &["A".to_string()]);

    let mut expected = questions;
    expected["answers"] = json!({"Which?": "A"});
    assert_eq!(reply["hookSpecificOutput"]["updatedInput"], expected);
}

#[test]
fn a_question_text_has_its_header_and_option_descriptions() {
    let input = ok(claude_code::question_input(&ok(serde_json::from_str(
        QUESTION,
    ))));

    let text = claude_code::question_text(&input.questions[0]);

    assert_eq!(
        text,
        "Color: Which color do you prefer?\n\
         Red: Save Red as your answer in color.txt\n\
         Blue: Save Blue as your answer in color.txt"
    );
}

#[test]
fn a_tool_that_ran_or_failed_names_its_tool_and_input() {
    for payload in [RAN_BASH, FAILED_BASH] {
        let ran: claude_code::ToolRanInput = ok(serde_json::from_str(payload));

        assert_eq!(ran.tool_name, "Bash");
        assert!(ran.tool_input["command"].is_string(), "{ran:?}");
    }
}

#[test]
fn every_run_asks_questions_and_only_interactive_runs_report_tools() {
    let pb = PathBuf::from("/opt/patchbay/patchbay");
    let hooks = |mode| {
        claude_code::settings(&RunSettings {
            patchbay: Some(&pb),
            permissions: None,
            mode,
        })["hooks"]
            .clone()
    };

    let interactive = hooks(pb_core::StepMode::Interactive);
    let headless = hooks(pb_core::StepMode::Headless);

    assert_eq!(interactive["PreToolUse"], headless["PreToolUse"]);
    assert_eq!(headless["PreToolUse"][0]["matcher"], "AskUserQuestion");
    for (event, name) in [
        ("PostToolUse", "post-tool-use"),
        ("PostToolUseFailure", "post-tool-use-failure"),
    ] {
        assert_eq!(
            interactive[event],
            json!([{"hooks": [{
                "type": "command",
                "command": format!("/opt/patchbay/patchbay hook {name}"),
                "async": true,
            }]}])
        );
        assert!(headless.get(event).is_none(), "{headless}");
    }
}

// The Conductor (#441).

fn conductor_run<'a>(fixture: &'a Fixture, resume: bool, message: &'a str) -> ConductorRun<'a> {
    ConductorRun {
        session: &fixture.session,
        resume,
        message,
        workdir: &fixture.workdir,
        autonomy: Autonomy::Manual,
        model: None,
        effort: None,
        plugin_dir: None,
        jobs: 4,
        claude: &fixture.claude,
        settings: &fixture.settings,
        socket: None,
        patchbay: None,
    }
}

fn value_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let at = args.iter().position(|arg| arg == flag)?;
    args.get(at + 1).map(String::as_str)
}

#[test]
fn the_conductor_launches_on_a_new_session_id() {
    let fixture = Fixture::new();

    let spec = claude_code::conductor(&conductor_run(&fixture, false, "Rate-limit the API"));

    assert_eq!(
        value_after(&spec.args, "--session-id"),
        Some(fixture.session.as_str())
    );
    assert!(!spec.args.contains(&"--resume".to_string()));
    assert!(!spec.args.contains(&"-p".to_string()));
    assert_eq!(
        value_after(&spec.args, "--settings"),
        Some("/runs/r1/settings.json")
    );
    assert_eq!(
        &spec.args[spec.args.len() - 2..],
        ["--", "Rate-limit the API"]
    );
    assert_eq!(spec.cwd, fixture.workdir);
}

#[test]
fn the_conductor_resumes_its_session() {
    let fixture = Fixture::new();

    let spec = claude_code::conductor(&conductor_run(&fixture, true, ""));

    assert_eq!(
        value_after(&spec.args, "--resume"),
        Some(fixture.session.as_str())
    );
    assert!(!spec.args.contains(&"--session-id".to_string()));
    assert!(!spec.args.contains(&"--".to_string()), "no first message");
}

#[test]
fn the_conductor_hooks_a_turns_start_and_its_failure() {
    let pb = PathBuf::from("/opt/patchbay/patchbay");
    let input = RunSettings {
        patchbay: Some(&pb),
        permissions: None,
        mode: pb_core::StepMode::Interactive,
    };

    let settings = claude_code::conductor_settings(&input);

    assert_eq!(
        settings["hooks"]["UserPromptSubmit"][0]["hooks"][0],
        json!({
            "type": "command",
            "command": "/opt/patchbay/patchbay hook user-prompt-submit",
        })
    );
    // An API error ends a turn with this and no `Stop`.
    assert_eq!(
        settings["hooks"]["StopFailure"],
        json!([{"hooks": [{
            "type": "command",
            "command": "/opt/patchbay/patchbay hook stop-failure",
        }]}])
    );
    let run = claude_code::settings(&input);
    assert_eq!(
        settings["hooks"]["Stop"][0]["hooks"][0],
        run["hooks"]["Stop"][0]["hooks"][0]
    );
    assert_eq!(
        settings["hooks"]["PermissionRequest"],
        run["hooks"]["PermissionRequest"]
    );
}

/// One launch outlives the phases: the prompt holds in every one (#450).
#[test]
fn the_conductor_is_told_who_edits_in_each_kind_of_phase() {
    let fixture = Fixture::new();

    let spec = claude_code::conductor(&conductor_run(&fixture, false, "x"));

    let prompt = value_after(&spec.args, "--append-system-prompt").unwrap_or_default();
    assert!(prompt.contains("Conductor"), "{prompt}");
    assert!(prompt.contains("While a workflow runs"), "{prompt}");
    assert!(prompt.contains("leave the files to its steps"), "{prompt}");
    assert!(
        prompt.contains("With no workflow, you do the work"),
        "{prompt}"
    );
}

/// A note is typed as a user message, so the Conductor has to be told it
/// isn't the person asking (D53).
#[test]
fn the_conductor_is_told_a_note_is_not_the_person() {
    let fixture = Fixture::new();

    let spec = claude_code::conductor(&conductor_run(&fixture, false, "x"));

    let prompt = value_after(&spec.args, "--append-system-prompt").unwrap_or_default();
    assert!(prompt.contains("`[patchbay]`"), "{prompt}");
    assert!(prompt.contains("not the person"), "{prompt}");
    assert!(prompt.contains("answer an ask"), "{prompt}");
    // It arrives as a hook's feedback, which reads like a failure.
    assert!(prompt.contains("hook feedback"), "{prompt}");
    assert!(prompt.contains("nothing failed"), "{prompt}");
}

/// A workflow's `[conductor]` prompt or skill is in the first message, so it
/// can say what to do on a milestone (D53).
#[test]
fn the_conductor_acts_on_a_note_when_its_first_message_asked() {
    let fixture = Fixture::new();

    let spec = claude_code::conductor(&conductor_run(&fixture, false, "x"));

    let prompt = value_after(&spec.args, "--append-system-prompt").unwrap_or_default();
    let asked = "only when the person or your first message asked you to";
    assert!(prompt.contains(asked), "{prompt}");
    assert!(
        prompt.contains("when the person or your first message asks."),
        "{prompt}"
    );
}

#[test]
fn the_conductor_is_told_patchbay_holds_a_note_woken_turn() {
    let fixture = Fixture::new();

    let spec = claude_code::conductor(&conductor_run(&fixture, false, "x"));

    let prompt = value_after(&spec.args, "--append-system-prompt").unwrap_or_default();
    let held = "Patchbay refuses your actions until the person types";
    assert!(prompt.contains(held), "{prompt}");
}

#[test]
fn the_conductor_is_told_to_pass_on_what_a_patch_it_started_says() {
    let fixture = Fixture::new();

    let spec = claude_code::conductor(&conductor_run(&fixture, false, "x"));

    let prompt = value_after(&spec.args, "--append-system-prompt").unwrap_or_default();
    for said in [
        "starts with `[patchbay] patch` is about a patch you started",
        "tell the person what it asks, or that it finished",
        "whatever prompt or skill you have",
    ] {
        assert!(prompt.contains(said), "{said}: {prompt}");
    }
}

// The Conductor's operator tools (#442).

#[test]
fn the_conductor_launches_with_patchbays_mcp_server() {
    let fixture = Fixture::new();
    let pb = PathBuf::from("/opt/patch bay/patchbay");

    let spec = claude_code::conductor(&ConductorRun {
        patchbay: Some(&pb),
        ..conductor_run(&fixture, false, "x")
    });

    let config: serde_json::Value =
        serde_json::from_str(value_after(&spec.args, "--mcp-config").unwrap_or_default())
            .unwrap_or_default();
    assert_eq!(
        config,
        json!({"mcpServers": {"patchbay": {
            "command": "/opt/patch bay/patchbay",
            "args": ["mcp"],
        }}})
    );
}

/// Milestone notes wake the Conductor through a hook that runs in the
/// background: armed at its start, at each prompt and at each `Stop`, since an
/// interrupt or an API error runs no `Stop` (D53).
#[test]
fn the_conductor_waits_for_notes_in_a_hook_that_wakes_it() {
    let pb = PathBuf::from("/opt/patchbay/patchbay");
    let input = RunSettings {
        patchbay: Some(&pb),
        permissions: None,
        mode: pb_core::StepMode::Interactive,
    };

    let settings = claude_code::conductor_settings(&input);

    let wake = json!({
        "type": "command",
        "command": "/opt/patchbay/patchbay hook wake",
        "asyncRewake": true,
        // Seconds, and under what a timer of 32-bit milliseconds holds.
        "timeout": 2_000_000,
        "rewakeMessage": "Patchbay milestone note",
        "rewakeSummary": "Patchbay milestone",
    });
    for event in ["SessionStart", "UserPromptSubmit", "Stop"] {
        let hooks = settings["hooks"][event][0]["hooks"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(hooks.contains(&wake), "{event}: {settings}");
    }
    // A run's own settings never wait for notes.
    let run = claude_code::settings(&input).to_string();
    assert!(!run.contains("hook wake"), "{run}");
}

/// The person asked, so a tool call of Patchbay's needs no second answer (D47).
#[test]
fn the_conductor_uses_patchbays_tools_without_asking() {
    let input = RunSettings {
        patchbay: None,
        permissions: None,
        mode: pb_core::StepMode::Interactive,
    };

    let settings = claude_code::conductor_settings(&input);

    let allow = settings["permissions"]["allow"].as_array().cloned();
    assert!(
        allow.unwrap_or_default().contains(&json!("mcp__patchbay")),
        "{settings}"
    );
}

#[test]
fn the_conductor_is_told_to_title_the_patch_first() {
    let fixture = Fixture::new();

    let spec = claude_code::conductor(&conductor_run(&fixture, false, "x"));

    let prompt = value_after(&spec.args, "--append-system-prompt").unwrap_or_default();
    assert!(prompt.contains("`title` tool"), "{prompt}");
    assert!(prompt.contains("3 to 6 words"), "{prompt}");
}

// The `[conductor]` table (#443).

#[test]
fn the_conductor_launches_with_the_plugin_of_its_skill() {
    let fixture = Fixture::new();
    let plugin = PathBuf::from("/data/patches/p/conductor/plugin");

    let spec = claude_code::conductor(&ConductorRun {
        plugin_dir: Some(&plugin),
        ..conductor_run(&fixture, false, "x")
    });

    assert_eq!(
        value_after(&spec.args, "--plugin-dir"),
        Some("/data/patches/p/conductor/plugin")
    );
}

#[test]
fn an_opening_message_is_the_skill_then_the_prompt_then_the_brief() {
    let skill: pb_core::SkillRef = "project:conduct".parse().expect("a skill");

    let both = claude_code::opening_message(Some(&skill), Some("closely"), "fix it");
    let prompt = claude_code::opening_message(None, Some("closely"), "fix it");
    let neither = claude_code::opening_message(None, None, "fix it");

    assert_eq!(both, "/patchbay-worker:conduct closely\n\nfix it");
    assert_eq!(prompt, "closely\n\nfix it");
    assert_eq!(neither, "fix it");
}

#[test]
fn the_main_conductor_starts_or_resumes_with_the_persons_own_model() {
    let session = SessionId::new("s-1").expect("a session id");
    let run = claude_code::MainConductorRun {
        session: &session,
        resume: false,
        cwd: Path::new("/data/conductor"),
        claude: Path::new("claude"),
        settings: Path::new("/data/conductor/settings.json"),
        socket: Path::new("/data/patchbayd.sock"),
        patchbay: None,
    };

    let fresh = claude_code::main_conductor(&run);
    let resumed = claude_code::main_conductor(&claude_code::MainConductorRun {
        resume: true,
        ..run
    });

    assert_eq!(fresh.args[..2], ["--session-id", "s-1"]);
    assert_eq!(resumed.args[..2], ["--resume", "s-1"]);
    assert_eq!(fresh.cwd, Path::new("/data/conductor"));
    for absent in ["--model", "--permission-mode", "--mcp-config", "--"] {
        assert!(!fresh.args.iter().any(|arg| arg == absent), "{absent}");
    }
    let served = claude_code::main_conductor(&claude_code::MainConductorRun {
        patchbay: Some(Path::new("/bin/patchbay")),
        ..run
    });
    let config = served
        .args
        .windows(2)
        .find(|pair| pair[0] == "--mcp-config")
        .map(|pair| pair[1].clone())
        .unwrap_or_default();
    let config: serde_json::Value = serde_json::from_str(&config).unwrap();
    assert_eq!(config["mcpServers"]["patchbay"]["command"], "/bin/patchbay");
    assert_eq!(config["mcpServers"]["patchbay"]["args"][0], "mcp");
}

#[test]
fn the_main_conductors_hooks_tell_its_session_and_never_wake_it() {
    let settings = claude_code::main_conductor_settings(Some(Path::new("/bin/patchbay")));

    assert_eq!(
        settings["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
        "/bin/patchbay hook user-prompt-submit"
    );
    let text = settings.to_string();
    assert!(!text.contains("hook wake"), "{text}");
}

/// Only the person typing wakes it, so its Patchbay tools ask no second time (D56).
#[test]
fn the_main_conductor_uses_patchbays_tools_without_asking() {
    let settings = claude_code::main_conductor_settings(Some(Path::new("/bin/patchbay")));

    let allow = settings["permissions"]["allow"].as_array().cloned();
    assert!(
        allow.unwrap_or_default().contains(&json!("mcp__patchbay")),
        "{settings}"
    );
}

#[test]
fn a_terminal_run_registers_stop_failure() {
    let pb = PathBuf::from("/opt/patchbay/patchbay");
    for mode in [pb_core::StepMode::Interactive, pb_core::StepMode::Headless] {
        let input = RunSettings {
            patchbay: Some(&pb),
            permissions: None,
            mode,
        };

        let settings = claude_code::settings(&input);

        // No matcher: every error is told, not only `rate_limit`.
        assert_eq!(
            settings["hooks"]["StopFailure"],
            json!([{"hooks": [{
                "type": "command",
                "command": "/opt/patchbay/patchbay hook stop-failure",
            }]}]),
            "{mode:?}"
        );
    }
}
