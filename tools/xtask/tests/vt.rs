//! `cargo xtask vt`, over a fixture archive and no network.

// expect is fine in tests, helpers included.
#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::bail;
use tempfile::TempDir;
use xtask::vt::{self, Outcome};

const TARGET: &str = "aarch64-apple-darwin";
const ARCHIVE: &str = "libghostty-vt-1.1.0-aarch64-apple-darwin.tar.gz";

/// A published archive, and a checkout's `target/` to unpack it into.
struct Fixture {
    dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let build = dir.path().join("build");
        fs::create_dir_all(build.join("lib")).expect("lib");
        fs::create_dir_all(build.join("include/ghostty")).expect("include");
        fs::write(build.join("lib/libghostty-vt.a"), "archive").expect("library");
        fs::write(build.join("include/ghostty/vt.h"), "header").expect("header");
        let status = Command::new("tar")
            .arg("-czf")
            .arg(dir.path().join(ARCHIVE))
            .arg("-C")
            .arg(&build)
            .args(["lib", "include"])
            .status()
            .expect("tar");
        assert!(status.success());
        Self { dir }
    }

    fn archive(&self) -> PathBuf {
        self.dir.path().join(ARCHIVE)
    }

    fn dest(&self) -> PathBuf {
        self.dir.path().join("target/vt")
    }

    fn pins(&self) -> String {
        let output = Command::new("shasum")
            .args(["-a", "256"])
            .arg(self.archive())
            .output()
            .expect("shasum");
        let text = String::from_utf8(output.stdout).expect("utf-8");
        let sum = text.split_whitespace().next().expect("a checksum");
        format!("# pinned\n{sum}  {ARCHIVE}\n")
    }

    fn fetch(&self, pins: &str) -> anyhow::Result<Outcome> {
        let archive = self.archive();
        vt::fetch(pins, TARGET, &self.dest(), |url, to| {
            assert!(url.ends_with(ARCHIVE), "{url}");
            fs::copy(&archive, to)?;
            Ok(())
        })
    }
}

fn entries(dir: &Path) -> usize {
    fs::read_dir(dir).map_or(0, Iterator::count)
}

#[test]
fn vt_refuses_a_library_with_the_wrong_checksum() {
    let fixture = Fixture::new();
    let pins = format!("{}  {ARCHIVE}\n", "0".repeat(64));

    let error = fixture.fetch(&pins).expect_err("a wrong checksum");

    assert!(error.to_string().contains("SHA-256"), "{error}");
    assert_eq!(entries(&fixture.dir.path().join("target")), 0);
}

#[test]
fn vt_does_nothing_when_the_pinned_library_is_there() {
    let fixture = Fixture::new();
    let pins = fixture.pins();
    fixture.fetch(&pins).expect("first fetch");

    let outcome = vt::fetch(&pins, TARGET, &fixture.dest(), |_, _| {
        bail!("downloaded again")
    });

    assert_eq!(outcome.expect("second fetch"), Outcome::AlreadyThere);
}

#[test]
fn vt_unpacks_the_pinned_library() {
    let fixture = Fixture::new();

    let outcome = fixture.fetch(&fixture.pins()).expect("fetch");

    assert_eq!(outcome, Outcome::Fetched);
    assert!(fixture.dest().join("lib/libghostty-vt.a").is_file());
    assert!(fixture.dest().join("include/ghostty/vt.h").is_file());
    assert_eq!(entries(&fixture.dir.path().join("target")), 1);
}

#[test]
fn vt_replaces_a_library_pinned_before() {
    let fixture = Fixture::new();
    fixture.fetch(&fixture.pins()).expect("first fetch");
    let moved_on = format!("{}  {ARCHIVE}\n", "0".repeat(64));

    fixture.fetch(&moved_on).expect_err("the new pin is wrong");

    assert!(
        !fixture.dest().exists(),
        "the old library is not the pinned one"
    );
}

#[test]
fn vt_says_to_run_the_workflow_when_no_checksum_is_committed() {
    let fixture = Fixture::new();

    let error = vt::fetch("# none yet\n", TARGET, &fixture.dest(), |_, _| {
        bail!("downloaded without a checksum")
    })
    .expect_err("no checksum");

    assert!(error.to_string().contains("workflow"), "{error}");
}
