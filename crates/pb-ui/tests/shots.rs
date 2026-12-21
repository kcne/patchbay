//! `gallery --shots` draws entries to PNG off-screen. The window has to be on
//! the process's main thread, so each test runs the gallery binary as a subprocess.
#![cfg(target_os = "macos")]
#![allow(clippy::expect_used)] // helpers outside #[test] fns expect too

use std::path::Path;
use std::process::{Command, Output};

fn gallery(args: &[&str], out: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gallery"))
        .arg("--shots")
        .args(args)
        .arg("--out")
        .arg(out)
        // Keep the gallery's remembered entry out of the real home directory.
        .env("HOME", out)
        .output()
        .expect("the gallery binary runs")
}

fn pixels(path: &Path) -> image::RgbaImage {
    image::open(path)
        .unwrap_or_else(|error| panic!("{} is not a PNG: {error}", path.display()))
        .to_rgba8()
}

#[test]
fn shots_writes_one_png_per_entry_state_and_theme() {
    let out = tempfile::tempdir().expect("temp dir");

    let run = gallery(&["session-pane", "led"], out.path());

    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let mut written = Vec::new();
    for entry in ["led", "session-pane"] {
        for file in std::fs::read_dir(out.path().join(entry)).expect("entry folder") {
            let file = file.expect("dir entry");
            written.push(format!("{entry}/{}", file.file_name().to_string_lossy()));
        }
    }
    written.sort();
    assert_eq!(
        written,
        [
            "led/default.dark.png",
            "led/default.light.png",
            "session-pane/ended.dark.png",
            "session-pane/ended.light.png",
            "session-pane/headless.dark.png",
            "session-pane/headless.light.png",
            "session-pane/live.dark.png",
            "session-pane/live.light.png",
        ]
    );
}

#[test]
fn a_named_state_draws_only_that_state() {
    let out = tempfile::tempdir().expect("temp dir");

    let run = gallery(&["session-pane/ended"], out.path());

    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(out.path().join("session-pane/ended.dark.png").is_file());
    assert!(out.path().join("session-pane/ended.light.png").is_file());
    assert!(!out.path().join("session-pane/live.dark.png").exists());
}

#[test]
fn a_shot_is_not_blank_and_dark_differs_from_light() {
    let out = tempfile::tempdir().expect("temp dir");

    let run = gallery(&["key"], out.path());

    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let dark = pixels(&out.path().join("key/default.dark.png"));
    let light = pixels(&out.path().join("key/default.light.png"));
    let colours = |image: &image::RgbaImage| {
        image
            .pixels()
            .map(|pixel| pixel.0)
            .collect::<std::collections::HashSet<_>>()
            .len()
    };
    assert!(colours(&dark) > 1, "the dark shot is one flat colour");
    assert!(colours(&light) > 1, "the light shot is one flat colour");
    assert_eq!(dark.dimensions(), light.dimensions());
    assert_ne!(dark.as_raw(), light.as_raw());
    // The ground is the corner pixel: dark is darker than light.
    let brightness = |image: &image::RgbaImage| {
        let [r, g, b, _] = image.get_pixel(0, 0).0;
        u32::from(r) + u32::from(g) + u32::from(b)
    };
    assert!(brightness(&dark) < brightness(&light));
}

#[test]
fn the_same_entry_gives_the_same_image_twice() {
    let first = tempfile::tempdir().expect("temp dir");
    let second = tempfile::tempdir().expect("temp dir");

    let one = gallery(&["session-pane/live"], first.path());
    let two = gallery(&["session-pane/live"], second.path());

    assert!(one.status.success() && two.status.success());
    for theme in ["dark", "light"] {
        let file = format!("session-pane/live.{theme}.png");
        assert_eq!(
            pixels(&first.path().join(&file)).as_raw(),
            pixels(&second.path().join(&file)).as_raw(),
            "{file} changed between runs"
        );
    }
}

#[test]
fn an_unknown_entry_names_the_known_ones() {
    let out = tempfile::tempdir().expect("temp dir");

    let run = gallery(&["led", "no-such-entry"], out.path());

    assert!(!run.status.success());
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("no-such-entry"), "{stderr}");
    assert!(
        stderr.contains("title-bar") && stderr.contains("session-pane"),
        "{stderr}"
    );
    // Nothing is drawn when any name is wrong.
    assert!(!out.path().join("led").exists());
}

#[test]
fn a_shot_has_a_fixed_size_and_scale_whatever_the_display() {
    let out = tempfile::tempdir().expect("temp dir");

    let run = gallery(&["terminal/default"], out.path());

    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    // 1000×700 logical pixels at a fixed scale of 2, on a 1× display too.
    let shot = pixels(&out.path().join("terminal/default.dark.png"));
    assert_eq!(shot.dimensions(), (2000, 1400));
}

#[test]
fn an_entry_taller_than_its_shot_is_reported_cut_off() {
    let out = tempfile::tempdir().expect("temp dir");

    let short = gallery(&["terminal/default", "--height", "120"], out.path());
    let stderr = String::from_utf8_lossy(&short.stderr);

    assert!(short.status.success(), "{stderr}");
    assert!(
        stderr.contains("terminal/default.dark.png is cut off"),
        "{stderr}"
    );
    assert!(stderr.contains("--height"), "{stderr}");
    let shot = pixels(&out.path().join("terminal/default.dark.png"));
    assert_eq!(shot.dimensions(), (2000, 240));

    let full = gallery(&["terminal/default"], out.path());
    assert!(
        !String::from_utf8_lossy(&full.stderr).contains("cut off"),
        "{}",
        String::from_utf8_lossy(&full.stderr)
    );
}

#[test]
fn a_height_past_the_metal_limit_is_refused() {
    let out = tempfile::tempdir().expect("temp dir");

    for height in ["8193", "40000", "inf", "NaN", "0.5", "abc"] {
        let run = gallery(&["terminal/default", "--height", height], out.path());

        let stderr = String::from_utf8_lossy(&run.stderr);
        // Refused with a message, not aborted inside Metal (exit 134).
        assert_eq!(run.status.code(), Some(1), "--height {height}: {stderr}");
        assert!(stderr.contains("1 to 8192"), "--height {height}: {stderr}");
    }
    assert!(!out.path().join("terminal").exists());

    let tallest = gallery(&["terminal/default", "--height", "8192"], out.path());
    assert!(
        tallest.status.success(),
        "{}",
        String::from_utf8_lossy(&tallest.stderr)
    );
}
