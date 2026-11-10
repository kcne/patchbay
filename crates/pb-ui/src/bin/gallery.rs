//! The component gallery: one component at a time, its states as tabs, in dark,
//! light or both themes. `gallery rail/next` opens on that entry and state.

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{AppContext as _, Bounds, Focusable as _};
    use pb_ui::gallery::{EntryName, Gallery, last_entry_path};
    use pb_ui::{skin, window};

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

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("the gallery runs on macOS only");
    std::process::exit(1);
}
