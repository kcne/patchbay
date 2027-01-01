//! Runs `$SHELL` in a PTY and draws its output with `pb-term`. Type into it: keys (Shift+Enter
//! under kitty keyboard), mouse reports, ⌘V paste and IME all reach the shell; select, ⌘C,
//! scroll back and ⌘-click links work too. The grid follows the window's size. Try
//! `ls --color`, `htop`, `claude`.
//!
//! `cargo run -p pb-term --example shell`

#[cfg(target_os = "macos")]
fn main() {
    use std::io::{Read, Write};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use gpui::{
        AppContext as _, Bounds, Context, Entity, Focusable as _, IntoElement, ParentElement,
        Render, Styled, Window, WindowOptions, div, px, size,
    };
    use pb_term::{GridSize, OutputReceiver, Terminal, TerminalPane};
    use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

    fn pty_size(grid: GridSize) -> PtySize {
        PtySize {
            rows: grid.rows,
            cols: grid.columns,
            pixel_width: grid.columns.saturating_mul(grid.cell_width),
            pixel_height: grid.rows.saturating_mul(grid.cell_height),
        }
    }

    struct Screen {
        pane: Entity<TerminalPane>,
        replies: OutputReceiver,
        from_shell: mpsc::Receiver<Vec<u8>>,
        to_shell: Box<dyn Write + Send>,
        pty: Box<dyn MasterPty + Send>,
    }

    impl Screen {
        /// One frame: take what the shell wrote, parse it, answer its queries.
        fn pump(&mut self, cx: &mut Context<'_, Self>) {
            let (from_shell, replies, to_shell) =
                (&self.from_shell, &self.replies, &mut self.to_shell);
            self.pane.update(cx, |pane, cx| {
                let terminal = pane.terminal_mut();
                for bytes in from_shell.try_iter() {
                    terminal.feed(&bytes);
                }
                terminal.tick(Instant::now());
                for reply in replies.try_iter() {
                    // Replies and keys alike. The shell may have exited; then nobody reads them.
                    let _ = to_shell.write_all(&reply);
                }
                cx.notify();
            });
        }

        /// Keeps the grid, and the PTY's idea of it, the size of the window.
        fn fit(&mut self, window: &Window, cx: &mut Context<'_, Self>) {
            let grid = pb_term::fit_grid(window, window.viewport_size());
            let pty = &mut self.pty;
            self.pane.update(cx, |pane, _| {
                let terminal = pane.terminal_mut();
                if grid != terminal.size() {
                    terminal.resize(grid);
                    // The shell may have exited; then its size no longer matters.
                    let _ = pty.resize(pty_size(terminal.size()));
                }
            });
        }
    }

    impl Render for Screen {
        fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
            self.fit(window, cx);
            div().size_full().child(self.pane.clone())
        }
    }

    gpui_platform::application().run(|cx| {
        cx.text_system().add_fonts(pb_theme::fonts()).ok();
        // The window resizes it to fit on its first frame.
        let pair = native_pty_system().openpty(PtySize::default());
        let Ok(pair) = pair else {
            eprintln!("no PTY");
            cx.quit();
            return;
        };
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let mut command = CommandBuilder::new(shell);
        command.env("TERM", "xterm-256color");
        let (Ok(_child), Ok(mut reader), Ok(writer)) = (
            pair.slave.spawn_command(command),
            pair.master.try_clone_reader(),
            pair.master.take_writer(),
        ) else {
            eprintln!("the shell did not start");
            cx.quit();
            return;
        };
        let (send, from_shell) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 16 * 1024];
            while let Ok(n) = reader.read(&mut buffer) {
                if n == 0 || send.send(buffer[..n].to_vec()).is_err() {
                    break;
                }
            }
        });

        let bounds = Bounds::centered(None, size(px(900.0), px(560.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        let opened = cx.open_window(options, move |window, cx| {
            let grid = pb_term::fit_grid(window, window.viewport_size());
            // Ignored like a later resize: the shell may already have exited.
            let _ = pair.master.resize(pty_size(grid));
            let (output, replies) = pb_term::output();
            let terminal = Terminal::new(grid, &pb_theme::Terminal::dark(), output);
            let pane = cx.new(|cx| TerminalPane::new(terminal, cx));
            pane.focus_handle(cx).focus(window, cx);
            let screen = cx.new(|_| Screen {
                pane,
                replies,
                from_shell,
                to_shell: writer,
                pty: pair.master,
            });
            let handle = screen.downgrade();
            // A frame is about 16 ms: parse what arrived, then redraw.
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                    let alive = handle.update(cx, |screen, cx| {
                        screen.pump(cx);
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
            .detach();
            screen
        });
        cx.spawn(async move |cx| {
            let opened = opened.await;
            cx.update(|cx| match opened {
                Ok(_) => cx.activate(true),
                Err(_) => cx.quit(),
            });
        })
        .detach();
    });
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("this example runs on macOS only");
}
