//! The component gallery: one component at a time, its states as tabs, in dark,
//! light or both themes. `gallery rail/next` opens on that entry and state.
//! `gallery --shots [entry[/state]...] [--out dir] [--height px]` draws entries to PNG instead.

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{AppContext as _, Bounds, Focusable as _};
    use pb_ui::gallery::{EntryName, Gallery, last_entry_path};
    use pb_ui::{skin, window};

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--shots") {
        return shots(&args[1..]);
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
    gpui_platform::application().run(move |cx| {
        gpui_component::init(cx);
        skin::set(cx, skin::appearance_of(cx.window_appearance()));
        let bounds = Bounds::centered(None, window::OPEN_SIZE, cx);
        let remembered = last_entry_path().unwrap_or_default();
        let opened = cx.open_window(window::options(bounds, "Patchbay gallery"), |window, cx| {
            let gallery = cx.new(|cx| Gallery::new(named, remembered, cx));
            window.focus(&gallery.focus_handle(cx), cx);
            gallery
        });
        if let Err(error) = opened {
            eprintln!("the gallery window did not open: {error}");
            cx.quit();
            return;
        }
        cx.activate(true);
    });
}

/// `--shots`: draw the named entries (all if none) in both themes, then exit.
#[cfg(target_os = "macos")]
fn shots(args: &[String]) {
    let mut names = Vec::new();
    let mut out = std::path::PathBuf::from("target/shots");
    let mut height = pb_ui::shots::SHOT_HEIGHT;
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
                Some(px) if px >= 1.0 => height = px,
                _ => {
                    eprintln!("--height needs a height in logical pixels");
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
                    eprintln!(
                        "warning: {} is cut off: the entry is {entry}px tall, the shot {height}px; \
                         draw it whole with --height {}",
                        shot.path.display(),
                        entry.ceil()
                    );
                }
            }
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("the gallery runs on macOS only");
    std::process::exit(1);
}
