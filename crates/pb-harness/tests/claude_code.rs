//! The headless Claude Code launch (#128): specs, plugin, first message and stream.

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use pb_core::{AgentStep, Autonomy, Outcome, RouteStep, RunKey, SessionId, SkillRef};
use pb_harness::claude_code::{
    self, FirstMessage, HeadlessRun, LaunchSpec, PluginFile, ReportRule, Signal, StepRef,
    StreamError,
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
    outcomes: Vec<Outcome>,
}

impl Fixture {
    fn new() -> Self {
        Fixture {
            session: ok(SessionId::new("11111111-1111-4111-8111-111111111111")),
            run: ok("s1/impl#1".parse()),
            workdir: PathBuf::from("/work/rate-limit"),
            handoff: PathBuf::from("/work/rate-limit/.patchbay/handoffs/01-impl-r1.md"),
            claude: PathBuf::from("claude"),
            outcomes: vec![Outcome::Success, Outcome::Fail],
        }
    }

    fn spec(&self, step: StepRef<'_>, autonomy: Autonomy, plugin_dir: Option<&Path>) -> LaunchSpec {
        claude_code::headless(&HeadlessRun {
            step,
            message: "do the thing",
            workdir: &self.workdir,
            session: &self.session,
            autonomy,
            run: &self.run,
            handoff: &self.handoff,
            outcomes: &self.outcomes,
            plugin_dir,
            claude: &self.claude,
        })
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
        "do the thing",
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
    assert_eq!(spec.cwd, fx.workdir);
    assert_eq!(spec.program, PathBuf::from("claude"));
}

#[test]
fn continue_spec_resumes_the_session_from_the_runs_workdir() {
    let fx = Fixture::new();

    let plain = claude_code::continue_session(&fx.session, None, &fx.workdir, false, &fx.claude);
    let forked =
        claude_code::continue_session(&fx.session, Some("go on"), &fx.workdir, true, &fx.claude);

    assert!(has_pair(&plain.args, "--resume", fx.session.as_str()));
    assert!(!plain.args.contains(&"--fork-session".to_string()));
    assert!(forked.args.contains(&"--fork-session".to_string()));
    assert_eq!(forked.args.last().map(String::as_str), Some("go on"));
    assert_eq!(forked.cwd, fx.workdir);
    assert_eq!(plain.cwd, fx.workdir);
}

#[test]
fn step_permissions_become_allowed_and_disallowed_tools() {
    let fx = Fixture::new();
    let step = agent(json!({"permissions": {"allow": ["Bash(cargo *)"], "deny": ["Read(.env)"]}}));

    let spec = fx.spec(StepRef::Agent(&step), Autonomy::Manual, None);

    assert!(has_pair(&spec.args, "--allowedTools", "Bash(cargo *)"));
    assert!(has_pair(&spec.args, "--disallowedTools", "Read(.env)"));
}

#[test]
fn ask_rules_are_disallowed_headless() {
    let fx = Fixture::new();
    let step = route(json!({"permissions": {"ask": ["Bash(git push *)"]}}));

    let spec = fx.spec(StepRef::Route(&step), Autonomy::Manual, None);

    assert!(has_pair(
        &spec.args,
        "--disallowedTools",
        "Bash(git push *)"
    ));
    assert!(!has_pair(&spec.args, "--allowedTools", "Bash(git push *)"));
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
        "/patchbay:review",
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
        text.starts_with("/patchbay:review the auth module"),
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
                && serde_json::from_str::<Value>(text).map(|v| v["name"] == "patchbay").unwrap_or(false))));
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

    assert_eq!(env_of(&agent_spec, "PATCHBAY_RUN"), Some("s1/impl#1"));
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
            session: ok(SessionId::new("44444444-4444-4444-8444-444444444444"))
        })
    );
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
