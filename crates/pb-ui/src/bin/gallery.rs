//! The component gallery: every ported component, in both themes.

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{AppContext as _, Bounds};
    use pb_ui::{gallery::Gallery, skin, window};

    gpui_platform::application().run(|cx| {
        gpui_component::init(cx);
        skin::set(cx, skin::appearance_of(cx.window_appearance()));
        let bounds = Bounds::centered(None, window::OPEN_SIZE, cx);
        let opened = cx.open_window(window::options(bounds, "Patchbay gallery"), |_, cx| {
            cx.new(|cx| Gallery::new(None, std::path::PathBuf::new(), cx))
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
