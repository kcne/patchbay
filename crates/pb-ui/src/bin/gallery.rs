//! The component gallery: one component at a time, its states as tabs, in dark,
//! light or both themes. `gallery rail/next` opens on that entry and state.
//! `gallery --shots [entry[/state]...] [--out dir] [--height px]` draws entries to PNG instead.
//! `gallery --bench [rows...]` times a spinner tick instead.

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{AppContext as _, Bounds, Focusable as _};
    use pb_ui::gallery::{EntryName, Gallery, last_entry_path};
    use pb_ui::{skin, window};

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--shots" | "--bench") if cfg!(not(feature = "offscreen")) => {
            eprintln!("build the gallery with --features offscreen, as `just shots` does");
            std::process::exit(1);
        }
        #[cfg(feature = "offscreen")]
        Some("--shots") => return shots(&args[1..]),
        #[cfg(feature = "offscreen")]
        Some("--bench") => return bench(&args[1..]),
        _ => {}
    }
    // An unknown name stops here, so a screenshot script never captures the wrong thing.
    let named = match std::env::args()
        .nth(1)
        .map(|name| name.parse::<EntryName>())
    {
        None => None,
        Some(Ok(name)) => Some(name),
        Some(Err(error)) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };
    gpui_platform::application()
        .with_assets(pb_ui::icons::Icons)
        .run(move |cx| {
            gpui_component::init(cx);
            skin::set(cx, skin::appearance_of(cx.window_appearance()));
            let bounds = Bounds::centered(None, window::OPEN_SIZE, cx);
            let remembered = last_entry_path().unwrap_or_default();
            let opened =
                cx.open_window(window::options(bounds, "Patchbay gallery"), |window, cx| {
                    let gallery = cx.new(|cx| Gallery::new(named, remembered, cx));
                    window.focus(&gallery.focus_handle(cx), cx);
                    gallery
                });
            cx.spawn(async move |cx| {
                let opened = opened.await;
                cx.update(|cx| match opened {
                    Ok(_) => cx.activate(true),
                    Err(error) => {
                        eprintln!("the gallery window did not open: {error}");
                        cx.quit();
                    }
                });
            })
            .detach();
        });
}

/// `--bench [rows...]`: print how long a spinner tick takes to draw, then exit.
#[cfg(all(target_os = "macos", feature = "offscreen"))]
fn bench(args: &[String]) {
    let mut rows: Vec<u32> = match args.iter().map(|rows| rows.parse()).collect() {
        Ok(rows) => rows,
        Err(_) => {
            eprintln!("--bench takes numbers of patch rows");
            std::process::exit(1);
        }
    };
    if rows.is_empty() {
        rows = vec![12, 100];
    }
    let build = if cfg!(debug_assertions) {
        "dev"
    } else {
        "release"
    };
    println!("| Patch rows | Spinner tick ({build}) |");
    println!("|---|---|");
    for rows in rows {
        match pb_ui::bench::spinner_tick(rows) {
            Ok(time) => println!("| {rows} | {:.1} ms |", time.as_secs_f64() * 1000.0),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
    }
}

/// `--shots`: draw the named entries (all if none) in both themes, then exit.
#[cfg(all(target_os = "macos", feature = "offscreen"))]
fn shots(args: &[String]) {
    let mut names = Vec::new();
    let mut out = std::path::PathBuf::from("target/shots");
    use pb_ui::shots::{MAX_SHOT_HEIGHT, SHOT_HEIGHT};
    let mut height = SHOT_HEIGHT;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--out" {
            match args.next() {
                Some(dir) => out = dir.into(),
                None => {
                    eprintln!("--out needs a folder");
                    std::process::exit(1);
                }
            }
        } else if arg == "--height" {
            match args.next().and_then(|px| px.parse::<f32>().ok()) {
                Some(px) if (1.0..=MAX_SHOT_HEIGHT).contains(&px) => height = px,
                _ => {
                    eprintln!("--height needs a height from 1 to {MAX_SHOT_HEIGHT} logical pixels");
                    std::process::exit(1);
                }
            }
        } else {
            names.push(arg.clone());
        }
    }
    match pb_ui::shots::draw(&names, &out, height) {
        Ok(shots) => {
            for shot in shots {
                println!("{}", shot.path.display());
                if let Some(entry) = shot.cropped {
                    eprintln!("{}", cut_off_warning(&shot.path, entry, height));
                }
            }
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

/// What to say about a shot whose entry is `entry` pixels tall, cut off at `height`.
/// It suggests a taller `--height` only when one can be drawn.
#[cfg(all(target_os = "macos", feature = "offscreen"))]
fn cut_off_warning(shot: &std::path::Path, entry: f32, height: f32) -> String {
    use pb_ui::shots::MAX_SHOT_HEIGHT;
    let fix = if entry.ceil() <= MAX_SHOT_HEIGHT {
        format!("draw it whole with --height {}", entry.ceil())
    } else {
        format!("it is too tall to draw whole: the tallest shot is --height {MAX_SHOT_HEIGHT}")
    };
    format!(
        "warning: {} is cut off: the entry is {entry}px tall, the shot {height}px; {fix}",
        shot.display()
    )
}

#[cfg(all(test, target_os = "macos", feature = "offscreen"))]
mod tests {
    use super::cut_off_warning;
    use std::path::Path;

    #[test]
    fn a_cut_off_entry_that_fits_suggests_its_height() {
        let warning = cut_off_warning(Path::new("led.dark.png"), 812.4, 700.0);

        assert!(warning.contains("--height 813"), "{warning}");
    }

    #[test]
    fn an_entry_taller_than_the_tallest_shot_is_not_given_a_height_that_crashes() {
        let warning = cut_off_warning(Path::new("led.dark.png"), 9000.0, 8192.0);

        assert!(warning.contains("too tall to draw whole"), "{warning}");
        assert!(!warning.contains("--height 9000"), "{warning}");
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("the gallery runs on macOS only");
    std::process::exit(1);
}
