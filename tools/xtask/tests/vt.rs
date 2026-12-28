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

#[test]
fn qa_vt_leaves_nothing_when_the_download_breaks_off() {
    let fixture = Fixture::new();

    let error = vt::fetch(&fixture.pins(), TARGET, &fixture.dest(), |_, to| {
        fs::write(to, "half an arch")?;
        bail!("connection reset")
    })
    .expect_err("a broken download");

    assert!(error.to_string().contains("connection reset"), "{error}");
    assert_eq!(entries(&fixture.dir.path().join("target")), 0);
    let retried = fixture.fetch(&fixture.pins()).expect("a retry");
    assert_eq!(retried, Outcome::Fetched);
}

#[test]
fn qa_vt_leaves_nothing_when_the_pinned_archive_cannot_be_unpacked() {
    let fixture = Fixture::new();
    fs::write(fixture.archive(), "not a tarball").expect("archive");

    let error = fixture.fetch(&fixture.pins()).expect_err("not a tarball");

    assert!(error.to_string().contains("tar"), "{error}");
    assert_eq!(entries(&fixture.dir.path().join("target")), 0);
}

#[test]
fn qa_vt_recovers_from_a_run_that_was_killed() {
    let fixture = Fixture::new();
    let part = fixture.dir.path().join("target/vt.part");
    fs::create_dir_all(part.join("out/lib")).expect("part");
    fs::write(part.join("out/lib/stale.a"), "stale").expect("stale file");

    fixture.fetch(&fixture.pins()).expect("fetch");

    assert!(!part.exists());
    assert!(!fixture.dest().join("lib/stale.a").exists());
}

#[test]
fn qa_vt_fetches_again_when_a_file_of_the_library_is_gone() {
    for gone in ["lib/libghostty-vt.a", "include/ghostty/vt.h", ".sha256"] {
        let fixture = Fixture::new();
        let pins = fixture.pins();
        fixture.fetch(&pins).expect("first fetch");
        fs::remove_file(fixture.dest().join(gone)).expect("remove");

        let outcome = fixture.fetch(&pins).expect("second fetch");

        assert_eq!(outcome, Outcome::Fetched, "without {gone}");
        assert!(fixture.dest().join(gone).is_file(), "without {gone}");
    }
}

#[test]
fn qa_vt_replaces_the_library_when_the_new_pin_is_right() {
    let fixture = Fixture::new();
    fixture.fetch(&fixture.pins()).expect("first fetch");
    let next = Fixture::new();
    let build = next.dir.path().join("build");
    fs::write(build.join("lib/libghostty-vt.a"), "rebuilt").expect("library");
    let status = Command::new("tar")
        .arg("-czf")
        .arg(next.archive())
        .arg("-C")
        .arg(&build)
        .args(["lib", "include"])
        .status()
        .expect("tar");
    assert!(status.success());

    let outcome = vt::fetch(&next.pins(), TARGET, &fixture.dest(), |_, to| {
        fs::copy(next.archive(), to)?;
        Ok(())
    });

    assert_eq!(outcome.expect("the moved pin"), Outcome::Fetched);
    let library = fs::read_to_string(fixture.dest().join("lib/libghostty-vt.a"));
    assert_eq!(library.expect("library"), "rebuilt");
}

#[test]
fn qa_vt_picks_this_machines_checksum_from_the_releases_sums() {
    let fixture = Fixture::new();
    let mine = fixture.pins();
    let linux = "libghostty-vt-1.1.0-x86_64-unknown-linux-gnu.tar.gz";
    let zeros = "0".repeat(64);

    for pins in [
        format!("{zeros}  {linux}\n{mine}"),
        format!("{mine}{zeros}  {linux}\n"),
        // An older version's line, and `sha256sum --binary`'s format.
        format!("{zeros}  libghostty-vt-1.0.0-{TARGET}.tar.gz\n{mine}"),
        mine.replace("  ", " *"),
    ] {
        let outcome = fixture.fetch(&pins);
        assert_eq!(outcome.expect("fetch"), Outcome::Fetched, "{pins}");
        fs::remove_dir_all(fixture.dest()).expect("remove");
    }
}

/// `just vt` can only find what the workflow published under the same names.
#[test]
fn qa_vt_downloads_what_the_workflow_publishes() {
    let root = xtask::workspace::root();
    let workflow =
        fs::read_to_string(root.join(".github/workflows/libghostty-vt.yml")).expect("the workflow");
    let version = workflow
        .lines()
        .find_map(|line| line.trim().strip_prefix("VERSION: "))
        .expect("VERSION")
        .trim_matches('"');
    let targets: Vec<&str> = workflow
        .lines()
        .filter_map(|line| line.trim().strip_prefix("target: "))
        .collect();

    assert!(targets.contains(&vt::host_target().expect("this machine")));
    assert!(targets.contains(&"x86_64-unknown-linux-gnu"));
    for target in targets {
        let fixture = Fixture::new();
        let name = format!("libghostty-vt-{version}-{target}.tar.gz");
        let pins = fixture.pins().replace(ARCHIVE, &name);
        let outcome = vt::fetch(&pins, target, &fixture.dest(), |url, to| {
            let release = format!("/releases/download/libghostty-vt-{version}/{name}");
            assert!(url.ends_with(&release), "{url}");
            fs::copy(fixture.archive(), to)?;
            Ok(())
        });
        assert_eq!(outcome.expect("fetch"), Outcome::Fetched);
    }
}

/// The bindings (#504) read these two; cargo sets them from `.cargo/config.toml`.
#[test]
fn qa_vt_cargo_points_the_bindings_at_the_unpacked_library() {
    let root = xtask::workspace::root().canonicalize().expect("root");
    for (name, dir) in [
        ("GHOSTTY_LIB_DIR", "target/vt/lib"),
        ("GHOSTTY_INCLUDE_DIR", "target/vt/include"),
    ] {
        let value = std::env::var_os(name).expect(name);
        assert_eq!(PathBuf::from(value), root.join(dir), "{name}");
    }
}

#[test]
fn vt_run_twice_at_once_fetches_once() {
    let fixture = Fixture::new();
    let pins = fixture.pins();
    let archive = fixture.archive();
    let dest = fixture.dest();

    std::thread::scope(|scope| {
        let mut second = None;
        let first = vt::fetch(&pins, TARGET, &dest, |_, to| {
            let target = fs::File::open(dest.parent().expect("target"))?;
            assert!(target.try_lock().is_err(), "a second run would not wait");
            second = Some(
                scope.spawn(|| vt::fetch(&pins, TARGET, &dest, |_, _| bail!("downloaded again"))),
            );
            fs::copy(&archive, to)?;
            Ok(())
        });

        assert_eq!(first.expect("the first run"), Outcome::Fetched);
        let second = second.expect("started").join().expect("no panic");
        assert_eq!(second.expect("the second run"), Outcome::AlreadyThere);
    });
}
