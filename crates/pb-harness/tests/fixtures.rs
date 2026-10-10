//! Recorded Claude Code payloads, one folder per pinned version (spike #129).
//!
//! The adapter's tests read these fixtures, so each must be valid JSON, named for its
//! content, and free of the machine it was recorded on.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The prefixes a fixture name may start with; every version folder holds at least one of each.
const PREFIXES: [&str; 5] = ["hook-", "reply-", "stream-", "statusline-", "transcript-"];

/// Strings that only appear in a payload when it still carries a local path or the owner's name.
const LEAKS: [&str; 4] = ["/Users/", "/private/", "kcne", ".claude/projects/-private"];

/// The home folder sanitized paths use instead of the owner's.
const PLACEHOLDER_HOME: &str = "/home/user/";

/// Claude Code's hook events. A fixture name names the longest one its words start with,
/// so `hook-stop-failure-*` is a `StopFailure`, never a `Stop`.
const HOOK_EVENTS: [&str; 16] = [
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Notification",
    "UserPromptSubmit",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "SessionStart",
    "SessionEnd",
    "Elicitation",
    "ElicitationResult",
];

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code")
}

/// One version folder: its name and its fixtures as (file name, text).
type VersionFixtures = (String, Vec<(String, String)>);

/// Every version folder with its fixtures, sorted by file name. The tests check it isn't empty.
fn fixtures() -> io::Result<Vec<VersionFixtures>> {
    let mut versions = Vec::new();
    for entry in fs::read_dir(fixture_root())? {
        let dir = entry?.path();
        if !dir.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        for file in fs::read_dir(&dir)? {
            let path = file?.path();
            // A stray `.DS_Store` isn't a fixture, and isn't UTF-8 either.
            if file_name(&path).starts_with('.') {
                continue;
            }
            files.push((file_name(&path), fs::read_to_string(&path)?));
        }
        files.sort();
        versions.push((file_name(&dir), files));
    }
    Ok(versions)
}

/// Fails the test when the fixture folder is missing or holds no version.
fn all_fixtures() -> Vec<VersionFixtures> {
    let root = fixture_root();
    let versions = fixtures().unwrap_or_else(|e| panic!("no fixtures found in {root:?}: {e}"));
    assert!(!versions.is_empty(), "no fixtures found in {root:?}");
    versions
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `pre-tool-use` → `PreToolUse`.
fn pascal(kebab: &str) -> String {
    kebab
        .split('-')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect()
}

/// The hook event a `hook-`/`reply-` name starts with: the longest run of leading words
/// that, in PascalCase, is a known event. The words after it name the variant.
fn named_event(stem: &str) -> Option<String> {
    let words: Vec<&str> = stem.split('-').collect();
    (1..=words.len())
        .rev()
        .map(|n| pascal(&words[..n].join("-")))
        .find(|event| HOOK_EVENTS.contains(&event.as_str()))
}

/// Whether a `hook-`/`reply-` name names the event `actual`.
fn names_event(stem: &str, actual: &str) -> bool {
    named_event(stem).is_some_and(|event| event == actual)
}

fn str_at<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

/// Checks that one fixture's name matches its content; returns the problem when it doesn't.
fn check_name(version: &str, name: &str, value: &Value) -> Result<(), String> {
    let Some(stem) = name.strip_suffix(".json") else {
        return Err(format!("{name}: not a .json file"));
    };
    if let Some(rest) = stem.strip_prefix("hook-") {
        let event = str_at(value, "/hook_event_name");
        if names_event(rest, event) {
            return Ok(());
        }
        return Err(format!("{name}: hook_event_name is {event:?}"));
    }
    if let Some(rest) = stem.strip_prefix("reply-") {
        if named_event(rest).as_deref() == Some("Stop") {
            if value.get("decision").is_some() {
                return Ok(());
            }
            return Err(format!("{name}: a Stop reply without decision"));
        }
        let event = str_at(value, "/hookSpecificOutput/hookEventName");
        if names_event(rest, event) {
            return Ok(());
        }
        return Err(format!(
            "{name}: hookSpecificOutput.hookEventName is {event:?}"
        ));
    }
    if let Some(rest) = stem.strip_prefix("stream-") {
        let kind = str_at(value, "/type");
        let words: Vec<&str> = rest.split('-').collect();
        if (1..=words.len()).any(|n| words[..n].join("_") == kind) {
            return Ok(());
        }
        return Err(format!("{name}: type is {kind:?}"));
    }
    if stem == "statusline-input" {
        let recorded = str_at(value, "/version");
        if recorded == version {
            return Ok(());
        }
        return Err(format!("{name}: version {recorded:?} in folder {version}"));
    }
    if stem.starts_with("transcript-") {
        if value.get("type").is_some() && value.get("message").is_some() {
            return Ok(());
        }
        return Err(format!(
            "{name}: a transcript line without type and message"
        ));
    }
    Err(format!("{name}: not a known fixture name"))
}

/// Finds an email address: `local@domain.tld` with a letter on both sides of the `@`.
fn has_email(text: &str) -> bool {
    let bytes = text.as_bytes();
    let local = |b: u8| b.is_ascii_alphanumeric() || b"._%+-".contains(&b);
    let domain = |b: u8| b.is_ascii_alphanumeric() || b".-".contains(&b);
    bytes.iter().enumerate().any(|(at, &b)| {
        if b != b'@' || at == 0 || !local(bytes[at - 1]) {
            return false;
        }
        let host: Vec<u8> = bytes[at + 1..]
            .iter()
            .copied()
            .take_while(|&c| domain(c))
            .collect();
        let host = String::from_utf8_lossy(&host);
        let host = host.trim_end_matches('.');
        match host.rsplit_once('.') {
            Some((name, tld)) => {
                !name.is_empty() && tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic())
            }
            None => false,
        }
    })
}

#[test]
fn every_fixture_is_valid_json_and_named_for_its_event() {
    let versions = all_fixtures();

    let mut problems = Vec::new();
    for (version, files) in &versions {
        for prefix in PREFIXES {
            if !files.iter().any(|(name, _)| name.starts_with(prefix)) {
                problems.push(format!("{version}: no {prefix}* fixture"));
            }
        }
        for (name, text) in files {
            match serde_json::from_str::<Value>(text) {
                Ok(value) => {
                    if let Err(problem) = check_name(version, name, &value) {
                        problems.push(format!("{version}/{problem}"));
                    }
                }
                Err(e) => problems.push(format!("{version}/{name}: not one JSON value: {e}")),
            }
        }
    }

    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn no_fixture_leaks_a_local_path() {
    let versions = all_fixtures();

    let mut problems = Vec::new();
    for (version, files) in &versions {
        for (name, text) in files {
            let without_placeholder = text.replace(PLACEHOLDER_HOME, "");
            for leak in LEAKS {
                if without_placeholder.contains(leak) {
                    problems.push(format!("{version}/{name}: contains {leak:?}"));
                }
            }
            if without_placeholder.contains("/home/") {
                problems.push(format!(
                    "{version}/{name}: a /home/ path other than {PLACEHOLDER_HOME}"
                ));
            }
            if has_email(text) {
                problems.push(format!("{version}/{name}: contains an email address"));
            }
        }
    }

    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn pascal_joins_kebab_words() {
    assert_eq!(pascal("pre-tool-use"), "PreToolUse");
}

#[test]
fn a_variant_after_the_event_is_allowed() {
    assert!(names_event("pre-tool-use-bash", "PreToolUse"));
    assert!(!names_event("pre-tool-use-bash", "PostToolUse"));
}

#[test]
fn email_is_found_but_a_scoped_package_is_not() {
    assert!(has_email("written by a.b@example.com today"));
    assert!(!has_email("@modelcontextprotocol/sdk"));
    assert!(!has_email("claude-opus@4"));
}

// qa: cross-file contracts the adapter will rely on, and name-rule edge cases.

fn qa_fixture(name: &str) -> Value {
    let path = fixture_root().join("2.1.296").join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path:?}: {e}"))
}

#[test]
fn a_permission_request_matches_its_tool_calls_by_prompt_tool_and_input() {
    let pre = qa_fixture("hook-pre-tool-use-bash.json");
    let ask = qa_fixture("hook-permission-request-bash.json");
    let post = qa_fixture("hook-post-tool-use-bash.json");

    for key in ["session_id", "prompt_id", "tool_name", "tool_input"] {
        assert_eq!(ask[key], pre[key], "{key} differs from PreToolUse");
        assert_eq!(ask[key], post[key], "{key} differs from PostToolUse");
    }
    assert!(ask.get("tool_use_id").is_none());
    assert_eq!(pre["tool_use_id"], post["tool_use_id"]);
}

#[test]
fn the_question_hooks_share_one_tool_use() {
    let pre = qa_fixture("hook-pre-tool-use-ask-user-question.json");
    let post = qa_fixture("hook-post-tool-use-ask-user-question.json");

    assert_eq!(pre["tool_use_id"], post["tool_use_id"]);
    assert_eq!(
        pre["tool_input"]["questions"],
        post["tool_input"]["questions"]
    );
    assert!(post["tool_input"]["answers"].is_object());
}

#[test]
fn every_transcript_path_names_its_own_session() {
    for (version, files) in all_fixtures() {
        for (name, text) in files {
            let value: Value = serde_json::from_str(&text).unwrap();
            let session = str_at(&value, "/session_id");
            let transcript = str_at(&value, "/transcript_path");
            if !session.is_empty() && !transcript.is_empty() {
                assert!(
                    transcript.ends_with(&format!("/{session}.jsonl")),
                    "{version}/{name}: {transcript} is not {session}'s transcript"
                );
            }
        }
    }
}

#[test]
fn a_fork_has_its_own_session_and_says_so() {
    let first = qa_fixture("hook-session-start-startup.json");
    let fork = qa_fixture("hook-session-start-fork.json");

    assert_eq!(first["source"], "startup");
    assert_eq!(fork["source"], "fork");
    assert_ne!(first["session_id"], fork["session_id"]);
}

#[test]
fn the_second_stop_after_a_block_is_marked_active() {
    assert_eq!(qa_fixture("hook-stop.json")["stop_hook_active"], false);
    assert_eq!(
        qa_fixture("hook-stop-after-block.json")["stop_hook_active"],
        true
    );
    let block = qa_fixture("reply-stop-block.json");
    assert_eq!(block["decision"], "block");
    assert!(block["reason"].is_string());
}

#[test]
fn session_end_reasons_are_the_documented_ones() {
    assert_eq!(
        qa_fixture("hook-session-end-prompt-input-exit.json")["reason"],
        "prompt_input_exit"
    );
    assert_eq!(qa_fixture("hook-session-end-other.json")["reason"], "other");
}

#[test]
fn the_session_rule_reply_is_an_add_rules_update_for_the_session() {
    let reply = qa_fixture("reply-permission-request-allow-session-rule.json");
    let decision = &reply["hookSpecificOutput"]["decision"];

    assert_eq!(decision["behavior"], "allow");
    let update = &decision["updatedPermissions"][0];
    assert_eq!(update["type"], "addRules");
    assert_eq!(update["destination"], "session");
    assert_eq!(update["rules"][0]["toolName"], "Bash");
}

#[test]
fn the_interrupt_lines_are_the_two_documented_texts() {
    let text = |name| {
        qa_fixture(name)["message"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        text("transcript-interrupted.json"),
        "[Request interrupted by user]"
    );
    assert_eq!(
        text("transcript-interrupted-for-tool-use.json"),
        "[Request interrupted by user for tool use]"
    );
}

#[test]
fn the_stream_init_names_the_report_tool_and_the_pinned_version() {
    let init = qa_fixture("stream-system-init.json");

    assert_eq!(init["claude_code_version"], "2.1.296");
    assert!(
        init["tools"]
            .as_array()
            .unwrap()
            .contains(&Value::from("mcp__plugin_patchbay_patchbay__report"))
    );
    assert_eq!(
        qa_fixture("hook-permission-request-mcp-report.json")["tool_name"],
        "mcp__plugin_patchbay_patchbay__report"
    );
}

#[test]
fn the_rate_limit_event_carries_both_windows_in_epoch_seconds() {
    let info = &qa_fixture("stream-rate-limit-event.json")["rate_limit_info"];
    for window in ["five_hour", "seven_day"] {
        let w = &info["unifiedWindows"][window];
        assert!(w["resetsAt"].as_u64().unwrap() > 1_700_000_000, "{window}");
        assert!(w["utilization"].is_number(), "{window}");
    }
}

#[test]
fn a_notification_fixture_is_named_for_its_type() {
    for kind in ["idle_prompt", "permission_prompt"] {
        let name = format!("hook-notification-{}.json", kind.replace('_', "-"));
        assert_eq!(qa_fixture(&name)["notification_type"], kind, "{name}");
    }
}

#[test]
fn a_stop_reply_without_a_variant_is_accepted() {
    let value = serde_json::json!({ "decision": "block", "reason": "write the handoff" });
    assert_eq!(check_name("2.1.296", "reply-stop.json", &value), Ok(()));
}

#[test]
fn a_hook_named_for_a_longer_event_rejects_a_shorter_one() {
    let stop = serde_json::json!({ "hook_event_name": "Stop" });
    assert!(check_name("2.1.296", "hook-stop-failure-rate-limit.json", &stop).is_err());
    let post = serde_json::json!({ "hook_event_name": "PostToolUse" });
    assert!(check_name("2.1.296", "hook-post-tool-use-failure.json", &post).is_err());
}

#[test]
fn a_fixture_with_an_unknown_prefix_is_rejected() {
    let value = serde_json::json!({ "type": "x" });
    assert!(check_name("2.1.296", "event-stop.json", &value).is_err());
    assert!(check_name("2.1.296", "statusline-other.json", &value).is_err());
    assert!(check_name("2.1.296", "hook-stop.txt", &value).is_err());
}

#[test]
fn a_statusline_from_another_version_is_rejected() {
    let value = serde_json::json!({ "version": "2.1.295" });
    assert!(check_name("2.1.296", "statusline-input.json", &value).is_err());
}
