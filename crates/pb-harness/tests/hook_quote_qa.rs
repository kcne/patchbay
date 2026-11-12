//! Edge cases for the hook commands' quoting (#218, qa round 2): Claude Code
//! runs a hook command through `sh`, so the `patchbay` path must come out of
//! the shell as the very path, whatever it holds.

use std::path::{Path, PathBuf};
use std::process::Command;

use pb_harness::claude_code::{self, RunSettings};
use proptest::prelude::*;

fn stop_command(patchbay: &Path) -> String {
    let value = claude_code::settings(&RunSettings {
        mode: pb_core::StepMode::Headless,
        patchbay: Some(patchbay),
        permissions: None,
    });
    match value["hooks"]["Stop"][0]["hooks"][0]["command"].as_str() {
        Some(command) => command.to_string(),
        None => panic!("no Stop command in {value}"),
    }
}

/// The words `sh` splits `command` into, one per line.
fn words(command: &str) -> Vec<String> {
    let script = format!("for word in {command}; do printf '%s\\0' \"$word\"; done");
    let output = match Command::new("sh").arg("-c").arg(&script).output() {
        Ok(output) => output,
        Err(error) => panic!("sh didn't run: {error}"),
    };
    assert!(output.status.success(), "{script}: {output:?}");
    String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

#[test]
fn qa_odd_characters_in_the_patchbay_path_reach_the_shell_unchanged() {
    for path in [
        "/Users/me/dev builds/patchbay",
        "/Users/me/it's/patchbay",
        "/Users/me/\"quoted\"/patchbay",
        "/Users/me/$HOME/patchbay",
        "/Users/me/`whoami`/patchbay",
        "/Users/me/a\\b/patchbay",
        "/Users/me/a;b&c|d/patchbay",
        "/Users/me/*/?/patchbay",
        "/Users/me/!bang/patchbay",
        "/Users/me/~/patchbay",
        "/Users/me/Développement/パッチ/patchbay",
        "/Users/me/new\nline/patchbay",
        "/Users/me/tab\there/patchbay",
        "/Users/me/'''/patchbay",
    ] {
        let command = stop_command(&PathBuf::from(path));
        assert_eq!(
            words(&command),
            [path, "hook", "stop"],
            "{path:?} became {command:?}"
        );
    }
}

#[test]
fn qa_a_plain_patchbay_path_is_left_unquoted() {
    assert_eq!(
        stop_command(Path::new("/Users/me/.cargo/bin/patchbay")),
        "/Users/me/.cargo/bin/patchbay hook stop"
    );
}

#[test]
fn qa_a_quoted_patchbay_path_runs_from_a_real_folder() {
    let dir = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(error) => panic!("no temp dir: {error}"),
    };
    let folder = dir.path().join("a b'c \"d\" $e");
    if let Err(error) = std::fs::create_dir(&folder) {
        panic!("{error}");
    }
    let patchbay = folder.join("patchbay");
    let seen = dir.path().join("seen");
    let script = format!("#!/bin/sh\nprintf '%s' \"$*\" > '{}'\n", seen.display());
    if let Err(error) = std::fs::write(&patchbay, script) {
        panic!("{error}");
    }
    let chmod = Command::new("chmod").arg("+x").arg(&patchbay).status();
    assert!(matches!(chmod, Ok(status) if status.success()));

    let status = Command::new("sh")
        .arg("-c")
        .arg(stop_command(&patchbay))
        .status();

    assert!(
        matches!(status, Ok(status) if status.success()),
        "{status:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&seen).ok().as_deref(),
        Some("hook stop")
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn qa_any_patchbay_path_is_one_shell_word(tail in "[^\\x00]{0,24}") {
        let path = format!("/p/{tail}/patchbay");
        let command = stop_command(&PathBuf::from(&path));
        prop_assert_eq!(words(&command), vec![path, "hook".to_string(), "stop".to_string()]);
    }
}
