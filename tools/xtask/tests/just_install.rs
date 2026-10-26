//! `just install` and `just rollback` (issue #232) on a temp
//! `CARGO_INSTALL_ROOT`, with stand-in binaries and a stand-in `cargo`.

// unwrap is fine in tests, helpers included.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;
use xtask::workspace;

/// A temp dir with `bin/` (the install root's) and `tools/` (put first on `PATH`).
struct Fixture {
    tmp: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("bin")).unwrap();
        fs::create_dir(tmp.path().join("tools")).unwrap();
        Self { tmp }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    fn bin(&self, name: &str) -> PathBuf {
        self.path("bin").join(name)
    }

    /// An executable shell script at `path`.
    fn script(&self, path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A stand-in `patchbay` that notes its arguments as `<tag> <args>`.
    fn patchbay(&self, name: &str, tag: &str) {
        let noted = self.path("noted");
        self.script(
            &self.bin(name),
            &format!("echo \"{tag} $*\" >> '{}'", noted.display()),
        );
    }

    fn just(&self, recipe: &str) -> Output {
        let path = format!(
            "{}:{}",
            self.path("tools").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new("just")
            .arg("--justfile")
            .arg(workspace::root().join("justfile"))
            .arg("--working-directory")
            .arg(workspace::root())
            .arg(recipe)
            .env("CARGO_INSTALL_ROOT", self.tmp.path())
            .env("PATH", path)
            .output()
            .unwrap()
    }

    fn read(&self, path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_default()
    }
}

#[test]
fn rollback_leaves_the_running_binary_untouched() {
    let fixture = Fixture::new();
    fixture.patchbay("patchbay", "new");
    fixture.patchbay("patchbay.prev", "old");
    fs::write(fixture.bin("patchbayd"), "new daemon").unwrap();
    fs::write(fixture.bin("patchbayd.prev"), "old daemon").unwrap();
    // The file the running daemon was started from: on macOS, writing into
    // it in place gets its next exec SIGKILLed.
    let running = fixture.path("running");
    fs::hard_link(fixture.bin("patchbayd"), &running).unwrap();

    let output = fixture.just("rollback");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fixture.read(&running), "new daemon");
    assert_eq!(fixture.read(&fixture.bin("patchbayd")), "old daemon");
    assert_eq!(fixture.read(&fixture.path("noted")), "old daemon restart\n");
    assert!(fixture.bin("patchbayd.prev").is_file());
    assert!(fixture.bin("patchbay.prev").is_file());
}

#[test]
fn install_whose_build_fails_changes_no_binary() {
    let fixture = Fixture::new();
    fixture.patchbay("patchbay", "installed");
    fs::write(fixture.bin("patchbayd"), "installed daemon").unwrap();
    fs::write(fixture.bin("patchbayd.prev"), "older daemon").unwrap();
    // A `cargo` whose pb-daemon build fails, and that notes every call.
    let calls = fixture.path("calls");
    fixture.script(
        &fixture.path("tools").join("cargo"),
        &format!(
            "echo \"$*\" >> '{}'\ncase \"$*\" in *pb-daemon*) exit 1;; esac",
            calls.display()
        ),
    );

    let output = fixture.just("install");

    assert!(!output.status.success());
    let calls = fixture.read(&calls);
    assert!(
        !calls.lines().any(|call| call.starts_with("install")),
        "{calls}"
    );
    assert_eq!(fixture.read(&fixture.bin("patchbayd")), "installed daemon");
    assert_eq!(fixture.read(&fixture.bin("patchbayd.prev")), "older daemon");
    assert!(!fixture.bin("patchbay.prev").exists());
    assert_eq!(fixture.read(&fixture.path("noted")), "");
}

#[test]
fn rollback_warns_about_stored_events_before_swapping() {
    let fixture = Fixture::new();
    fixture.patchbay("patchbay", "new");
    fixture.patchbay("patchbay.prev", "old");
    fs::write(fixture.bin("patchbayd"), "new daemon").unwrap();
    fs::write(fixture.bin("patchbayd.prev"), "old daemon").unwrap();
    // A `cp` that says so on stderr, so the warning's place among the swap shows.
    fixture.script(
        &fixture.path("tools").join("cp"),
        "echo 'swap: cp' >&2\nexec /bin/cp \"$@\"",
    );

    let output = fixture.just("rollback");

    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("stored-format"), "{stderr}");
    assert!(stderr.contains("patches/"), "{stderr}");
    let warning = stderr.find("stored-format").unwrap();
    let swap = stderr.find("swap: cp").expect("the stand-in cp ran");
    assert!(warning < swap, "warning comes after the swap: {stderr}");
    // It is a warning, not a stop: the swap still happened.
    assert_eq!(fixture.read(&fixture.bin("patchbayd")), "old daemon");
}
