//! `just test` against a workspace without tests (issue #42).

use std::path::PathBuf;
use std::process::Command;

use xtask::workspace;

/// A one-crate workspace with no tests, in a fresh temp directory.
fn empty_workspace() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("xtask-just-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("empty/src"))?;
    std::fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"empty\"]\n",
    )?;
    std::fs::write(
        dir.join("empty/Cargo.toml"),
        "[package]\nname = \"empty\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n",
    )?;
    std::fs::write(dir.join("empty/src/lib.rs"), "")?;
    Ok(dir)
}

#[test]
fn just_test_runs_on_empty_workspace() {
    let dir = empty_workspace().unwrap();

    // The repo's own recipe, run inside the fixture: nextest must not fail
    // just because no test exists yet.
    let output = Command::new("just")
        .arg("--justfile")
        .arg(workspace::root().join("justfile"))
        .arg("--working-directory")
        .arg(&dir)
        .arg("test")
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "just test failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
