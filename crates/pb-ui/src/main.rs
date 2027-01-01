//! Patchbay.app: the window over the daemon.

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{AppContext as _, Bounds};
    use pb_ui::{link, shell, skin, window};

    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    gpui_platform::application()
        .with_assets(pb_ui::icons::Icons)
        .run(|cx| {
            gpui_component::init(cx);
            skin::set(cx, skin::appearance_of(cx.window_appearance()));
            shell::bind_keys(cx);

            let (tell, heard) = std::sync::mpsc::channel();
            let (watch, watched) = std::sync::mpsc::channel();
            let (answer, answers) = std::sync::mpsc::channel();
            let (terminal, terminals) = std::sync::mpsc::channel();
            let (review, reviews) = std::sync::mpsc::channel();
            let (command, commands) = std::sync::mpsc::channel();
            link::spawn(
                tell,
                link::Calls {
                    watch: watched,
                    answers,
                    terminals,
                    reviews,
                    commands,
                },
            );

            let bounds = Bounds::centered(None, window::OPEN_SIZE, cx);
            let opened = cx.open_window(window::options(bounds, "Patchbay"), |window, cx| {
                // No data folder: the layout lasts as long as the window.
                let layout = pb_client::data_dir()
                    .ok()
                    .map(|folder| folder.join("layout.json"));
                let shell = cx.new(|cx| {
                    shell::Shell::new(
                        window, cx, heard, watch, answer, terminal, review, command, layout,
                    )
                });
                let focus = gpui::Focusable::focus_handle(shell.read(cx), cx);
                window.focus(&focus, cx);
                shell
            });
            cx.spawn(async move |cx| {
                let opened = opened.await;
                cx.update(|cx| match opened {
                    Ok(_) => cx.activate(true),
                    Err(error) => {
                        tracing::error!(%error, "the window did not open");
                        cx.quit();
                    }
                });
            })
            .detach();
        });
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Patchbay.app runs on macOS only");
    std::process::exit(1);
}
