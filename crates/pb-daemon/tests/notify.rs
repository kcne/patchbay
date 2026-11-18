//! The notification a daemon shows when an ask opens (#234): the real
//! `patchbayd serve`, with a recording `osascript` first on its `PATH`.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

#[cfg(target_os = "macos")]
use common::eventually;
use common::{Fixture, or_panic};

/// One shell step that fails with no edges: the patch waits on its `next` ask.
const FAILS: &str = r#"name = "Check"
start = "test"

[[step]]
id = "test"
kind = "shell"
command = "exit 1"
"#;

/// Puts an `osascript` that records `title|text` per call in `root/osascript.calls`
/// first on the daemon's `PATH`; returns the fixture and the record's path.
fn with_recording_osascript(fixture: Fixture) -> (Fixture, PathBuf) {
    let bin = fixture.root.join("bin");
    let calls = fixture.root.join("osascript.calls");
    or_panic(fs::create_dir(&bin), "bin dir");
    let script = bin.join("osascript");
    // `osascript -e … -e … -e … <text> <title>`: the last two arguments.
    let body = format!(
        "#!/bin/sh\nshift 6\nprintf '%s|%s\\n' \"$2\" \"$1\" >> '{}'\n",
        calls.display()
    );
    or_panic(fs::write(&script, body), "osascript script");
    or_panic(
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)),
        "chmod osascript",
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    (fixture.with_env("PATH", &path), calls)
}

fn recorded(calls: &PathBuf) -> Vec<String> {
    fs::read_to_string(calls)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_daemon_started_by_a_test_never_uses_the_real_notifier() {
    // No `PATCHBAY_NOTIFY` at all: only the test's own `PATCHBAY_HOME` keeps it quiet.
    let (mut fixture, calls) =
        with_recording_osascript(Fixture::new().without_env("PATCHBAY_NOTIFY"));

    let started = fixture.start(FAILS, "quiet", &["--name", "quiet"]);
    assert_eq!(started.open.len(), 1, "{started:?}");
    // The daemon picks its notifier before its socket answers, and says which.
    let log = fixture.daemon_log();
    assert!(log.contains("notifications off"), "{log}");
    assert!(!log.contains("notifications on"), "{log}");
    fixture.restart();

    assert_eq!(recorded(&calls), Vec::<String>::new());
}

#[cfg(target_os = "macos")]
#[test]
fn asks_replayed_at_startup_dont_notify() {
    let (mut fixture, calls) =
        with_recording_osascript(Fixture::new().with_env("PATCHBAY_NOTIFY", "1"));

    let started = fixture.start(FAILS, "first", &["--name", "first"]);
    assert_eq!(started.open.len(), 1, "{started:?}");
    let log = fixture.daemon_log();
    assert!(log.contains("notifications on"), "{log}");
    eventually("the first ask notifies", || {
        (recorded(&calls).len() == 1).then_some(())
    });

    fixture.restart();
    assert_eq!(fixture.open_asks().len(), 1, "the ask is carried again");
    // A second patch's ask, after the startup scan: its notification follows any replayed one.
    let second = fixture.start(FAILS, "second", &["--name", "second"]);
    assert_eq!(second.open.len(), 1, "{second:?}");
    let shown = eventually("the second ask notifies", || {
        let shown = recorded(&calls);
        shown
            .iter()
            .any(|line| line.starts_with("second|"))
            .then_some(shown)
    });

    assert_eq!(shown.len(), 2, "{shown:?}");
    assert!(shown[0].starts_with("first|"), "{shown:?}");
    assert!(shown[1].starts_with("second|"), "{shown:?}");
}
