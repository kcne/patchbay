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

/// Whether some leading words of a `hook-`/`reply-` name, in PascalCase, are `actual`;
/// the words after them name the case.
fn names_event(stem: &str, actual: &str) -> bool {
    let words: Vec<&str> = stem.split('-').collect();
    (1..=words.len()).any(|n| pascal(&words[..n].join("-")) == actual)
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
        if rest.starts_with("stop-") {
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
fn a_case_after_the_event_is_allowed() {
    assert!(names_event("pre-tool-use-bash", "PreToolUse"));
    assert!(!names_event("pre-tool-use-bash", "PostToolUse"));
}

#[test]
fn email_is_found_but_a_scoped_package_is_not() {
    assert!(has_email("written by a.b@example.com today"));
    assert!(!has_email("@modelcontextprotocol/sdk"));
    assert!(!has_email("claude-opus@4"));
}
