//! Patchbay.app: the window over the daemon.

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{AppContext as _, Bounds};
    use pb_ui::{link, shell, skin, window};

    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    gpui_platform::application().run(|cx| {
        gpui_component::init(cx);
        skin::set(cx, skin::appearance_of(cx.window_appearance()));
        shell::bind_keys(cx);

        let (tell, heard) = std::sync::mpsc::channel();
        let (watch, watched) = std::sync::mpsc::channel();
        let (answer, answers) = std::sync::mpsc::channel();
        let (terminal, terminals) = std::sync::mpsc::channel();
        let (review, reviews) = std::sync::mpsc::channel();
        link::spawn(
            tell,
            link::Calls {
                watch: watched,
                answers,
                terminals,
                reviews,
            },
        );

        let bounds = Bounds::centered(None, window::OPEN_SIZE, cx);
        let opened = cx.open_window(window::options(bounds, "Patchbay"), |window, cx| {
            // Follow macOS when it switches between dark and light.
            window
                .observe_window_appearance(|window, cx| {
                    skin::set(cx, skin::appearance_of(window.appearance()));
                })
                .detach();
            let shell = cx.new(|cx| shell::Shell::new(cx, heard, watch, answer, terminal, review));
            let focus = gpui::Focusable::focus_handle(shell.read(cx), cx);
            window.focus(&focus, cx);
            shell
        });
        if let Err(error) = opened {
            tracing::error!(%error, "the window did not open");
            cx.quit();
            return;
        }
        cx.activate(true);
    });
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Patchbay.app runs on macOS only");
    std::process::exit(1);
}
