//! Runs `$SHELL` in a PTY and draws its output with `pb-term`. Output only: no
//! keys yet (#358), and the grid keeps its size. Try `ls --color`, `htop`, `cat`.
//!
//! `cargo run -p pb-term --example shell`

#[cfg(target_os = "macos")]
fn main() {
    use std::io::{Read, Write};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use gpui::{
        AppContext as _, Bounds, Context, IntoElement, ParentElement, Render, Styled, Window,
        WindowOptions, div, px, size,
    };
    use pb_term::{GridSize, OutputReceiver, Terminal, TerminalView};
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};

    const COLUMNS: u16 = 100;
    const ROWS: u16 = 30;

    struct Screen {
        terminal: Terminal,
        replies: OutputReceiver,
        from_shell: mpsc::Receiver<Vec<u8>>,
        to_shell: Box<dyn Write + Send>,
    }

    impl Screen {
        /// One frame: take what the shell wrote, parse it, answer its queries.
        fn pump(&mut self) {
            for bytes in self.from_shell.try_iter() {
                self.terminal.feed(&bytes);
            }
            self.terminal.tick(Instant::now());
            for reply in self.replies.try_iter() {
                // The shell may have exited; then nobody reads the reply.
                let _ = self.to_shell.write_all(&reply);
            }
        }
    }

    impl Render for Screen {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut Context<'_, Self>,
        ) -> impl IntoElement {
            let frame = self.terminal.frame().clone();
            div()
                .size_full()
                .bg(frame.background.to_hsla())
                .child(TerminalView::new(&frame))
        }
    }

    gpui_platform::application().run(|cx| {
        cx.text_system().add_fonts(pb_theme::fonts()).ok();
        let pair = native_pty_system().openpty(PtySize {
            rows: ROWS,
            cols: COLUMNS,
            pixel_width: 0,
            pixel_height: 0,
        });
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
            let (cell_width, cell_height) = pb_term::cell_size(window);
            let grid = GridSize {
                columns: COLUMNS,
                rows: ROWS,
                cell_width,
                cell_height,
            };
            let (output, replies) = pb_term::output();
            let terminal = Terminal::new(grid, &pb_theme::Terminal::dark(), output);
            let screen = cx.new(|_| Screen {
                terminal,
                replies,
                from_shell,
                to_shell: writer,
            });
            let handle = screen.downgrade();
            // A frame is about 16 ms: parse what arrived, then redraw.
            cx.spawn(async move |cx| {
                // Keep the PTY open for as long as the window lives.
                let _pty = pair.master;
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                    let alive = handle.update(cx, |screen, cx| {
                        screen.pump();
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
        if opened.is_err() {
            cx.quit();
            return;
        }
        cx.activate(true);
    });
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("this example runs on macOS only");
}
