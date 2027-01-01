//! The loop around a [`View`]: keys in, daemon events in, the screen out,
//! and a reconnect when the daemon goes away.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use pb_client::{CallError, Client, ConnectError};
use pb_proto::{ErrorData, Event, RpcError, Topic};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;

use crate::TuiError;
use crate::render::render;
use crate::view::{Effect, Flow, Key, View};
use crate::workflows;

/// How long the loop waits for a key or an event before it looks again.
const TICK: Duration = Duration::from_millis(25);
/// Reconnect tries start this far apart and double up to [`LONGEST`].
const SHORTEST: Duration = Duration::from_millis(100);
const LONGEST: Duration = Duration::from_secs(1);
/// Most events heard between two draws. A recording replays as one frame
/// per line, thousands of them; drawing after each makes the pane crawl,
/// and the cap still lets keys in between batches.
const EVENTS_PER_DRAW: usize = 1000;

pub(crate) fn run() -> Result<(), TuiError> {
    let mut client = Client::connect("patchbay-tui")?;
    client.subscribe(vec![Topic::Patches, Topic::Asks])?;
    let mut view = View::new();
    // https://no-color.org: set and not empty.
    view.plain = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
    view.found(&client.hello().daemon_version, pb_proto::build());
    // A patch started here works on the repo the TUI runs in, as `patchbay start`'s.
    view.repo = std::env::current_dir()
        .and_then(|dir| dir.canonicalize())
        .ok()
        .map(|dir| dir.display().to_string());
    // `init` also installs the panic hook that restores the terminal.
    let mut terminal = ratatui::init();
    hook_paste_off(io::stdout);
    // A paste comes as one event, so its newlines don't send a half-typed note.
    let result = execute!(io::stdout(), EnableBracketedPaste, EnableMouseCapture)
        .map_err(TuiError::from)
        .and_then(|()| event_loop(&mut terminal, &mut client, &mut view));
    let _ = execute!(io::stdout(), DisableBracketedPaste, DisableMouseCapture);
    ratatui::restore();
    result
}

/// Wraps the panic hook so a crash turns bracketed paste and the mouse off
/// before the hook `ratatui::init` installed restores the rest of the terminal.
fn hook_paste_off<W: Write>(out: impl Fn() -> W + Send + Sync + 'static) {
    let restore = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(out(), DisableBracketedPaste, DisableMouseCapture);
        restore(info);
    }));
}

fn event_loop(
    terminal: &mut DefaultTerminal,
    client: &mut Client,
    view: &mut View,
) -> Result<(), TuiError> {
    let mut wait = SHORTEST;
    let mut next_try = Instant::now();
    loop {
        terminal.draw(|frame| render(view, frame))?;
        // Keys never wait here: the wait below is what paces an idle loop.
        while event::poll(Duration::ZERO)? {
            match event::read()? {
                event::Event::Key(key) => {
                    if let Some(key) = key_from(key) {
                        let flow = view.key(key);
                        if act(view, client, flow) == Flow::Quit {
                            return Ok(());
                        }
                        act_on_wants(view, client);
                    }
                }
                event::Event::Paste(text) => view.paste(&text),
                event::Event::Mouse(mouse) => {
                    if let Some(flow) = mouse_flow(view, mouse) {
                        if act(view, client, flow) == Flow::Quit {
                            return Ok(());
                        }
                        act_on_wants(view, client);
                    }
                }
                _ => {}
            }
        }
        if view.connected {
            let (effect, result) = hear(view, |wait| client.next_event(wait));
            if effect == Effect::Bell {
                ring()?;
            }
            if result.is_ok() {
                act_on_wants(view, client);
            } else {
                view.lost();
                wait = SHORTEST;
                next_try = Instant::now();
            }
        } else if Instant::now() >= next_try {
            match client.reconnect() {
                Ok(()) => view.found(&client.hello().daemon_version, pb_proto::build()),
                Err(error) => {
                    view.refused = version_refusal(&error);
                    next_try = Instant::now() + wait;
                    wait = longer(wait);
                }
            }
        } else {
            std::thread::sleep(TICK);
        }
    }
}

/// Why the daemon and this client can't talk, when their versions are the
/// reason: only a person can fix that, so it is shown.
fn version_refusal(error: &ConnectError) -> Option<String> {
    match error {
        ConnectError::OtherProtocol { .. }
        | ConnectError::Hello(CallError::Rpc(RpcError {
            data: Some(ErrorData::VersionMismatch { .. }),
            ..
        })) => Some(error.to_string()),
        _ => None,
    }
}

/// Applies the next event within [`TICK`], then those already waiting, up to
/// [`EVENTS_PER_DRAW`]. The bell of an event heard before the connection
/// broke still rings.
fn hear(
    view: &mut View,
    mut next: impl FnMut(Duration) -> Result<Option<Event>, CallError>,
) -> (Effect, Result<(), CallError>) {
    let mut effect = Effect::Nothing;
    let mut wait = TICK;
    for _ in 0..EVENTS_PER_DRAW {
        match next(wait) {
            Ok(Some(event)) => {
                if view.apply(&event) == Effect::Bell {
                    effect = Effect::Bell;
                }
                wait = Duration::ZERO;
            }
            Ok(None) => break,
            Err(error) => return (effect, Err(error)),
        }
    }
    (effect, Ok(()))
}

/// Subscribes to the picked run's terminal and fetches its handoff, once each.
fn act_on_wants(view: &mut View, client: &mut Client) {
    for flow in view.wants() {
        act(view, client, flow);
    }
}

/// Does what a key asked of the shell: a call, or reading workflows. Their
/// results go back to the view.
fn act(view: &mut View, client: &mut Client, flow: Flow) -> Flow {
    match flow {
        Flow::Call(method) => {
            let result = client.call::<serde_json::Value>(method).map(|_| ());
            view.called(result);
            Flow::Go
        }
        Flow::ReadWorkflows(repo) => {
            view.workflows(workflows::read(&repo));
            Flow::Go
        }
        Flow::Subscribe(topics) => {
            // A refused subscribe leaves the page without live updates.
            if let Err(error) = client.subscribe(topics.clone()) {
                view.subscribe_failed(&topics, &error);
            }
            Flow::Go
        }
        Flow::Copy(text) => {
            copy(view, &mut io::stdout(), &text, |name| {
                std::env::var(name).ok()
            });
            Flow::Go
        }
        Flow::Start(start) => {
            let result = client.call::<pb_proto::PatchStarted>(pb_proto::Method::PatchStart(start));
            view.started(result.map(|started| started.patch));
            Flow::Go
        }
        Flow::Handoff { patch, run } => {
            let result = client.call::<pb_proto::Handoff>(pb_proto::Method::PatchHandoff {
                patch,
                run: run.clone(),
            });
            view.handoff(patch, run, result);
            Flow::Go
        }
        other => other,
    }
}

/// Puts `text` on the terminal's clipboard; a failed write takes back the
/// view's "copied". `env` reads the environment, to name the terminals that
/// drop OSC 52.
fn copy(view: &mut View, out: &mut impl Write, text: &str, env: impl Fn(&str) -> Option<String>) {
    let written = out.write_all(&osc52(text)).and_then(|()| out.flush());
    if let Err(error) = written {
        view.fail(&format!("couldn't copy the workdir path: {error}"));
    } else if env("TERM_PROGRAM").as_deref() == Some("Apple_Terminal") {
        view.fail("Terminal.app can't take OSC 52 copies; select the path in the header");
    } else if env("TMUX").is_some() {
        view.tell(
            "sent the workdir path; tmux passes it on with set-clipboard on, or select the path in the header",
        );
    }
}

/// The bytes that put `text` on the terminal's clipboard.
fn osc52(text: &str) -> Vec<u8> {
    let encoded = BASE64.encode(text);
    format!("\x1b]52;c;{encoded}\x07").into_bytes()
}

/// The terminal's bell.
fn ring() -> io::Result<()> {
    let mut out = io::stdout();
    out.write_all(b"\x07")?;
    out.flush()
}

fn longer(wait: Duration) -> Duration {
    (wait * 2).min(LONGEST)
}

/// A click or the wheel, as the view takes it; moves and releases do nothing.
fn mouse_flow(view: &mut View, mouse: MouseEvent) -> Option<Flow> {
    let (column, row) = (mouse.column, mouse.row);
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => Some(view.click(column, row)),
        MouseEventKind::ScrollDown => Some(view.wheel(column, row, true)),
        MouseEventKind::ScrollUp => Some(view.wheel(column, row, false)),
        _ => None,
    }
}

fn key_from(key: KeyEvent) -> Option<Key> {
    if key.kind != KeyEventKind::Press {
        return None;
    }
    match key.code {
        KeyCode::Up => Some(Key::Up),
        KeyCode::Down => Some(Key::Down),
        KeyCode::Tab => Some(Key::Tab),
        KeyCode::Enter => Some(Key::Enter),
        KeyCode::Esc => Some(Key::Esc),
        KeyCode::Backspace => Some(Key::Backspace),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(Key::Interrupt),
        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(Key::Palette),
        // Other Ctrl-chords (Ctrl-W, Ctrl-U…) would otherwise type their letter into a note.
        KeyCode::Char(_) if key.modifiers.contains(KeyModifiers::CONTROL) => None,
        KeyCode::Char(c) => Some(Key::Char(c)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A writer the test reads back after the panic hook wrote to it.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self.0.lock() {
                Ok(mut out) => out.extend_from_slice(buf),
                Err(error) => panic!("lock: {error}"),
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_panic_turns_bracketed_paste_off() {
        let out = Shared::default();
        let written = out.clone();
        hook_paste_off(move || written.clone());

        let _ = std::panic::catch_unwind(|| panic!("boom"));
        let _ = std::panic::take_hook();

        let bytes = match out.0.lock() {
            Ok(bytes) => bytes.clone(),
            Err(error) => panic!("lock: {error}"),
        };
        let off = b"\x1b[?2004l";
        assert!(
            bytes.windows(off.len()).any(|window| window == off),
            "{bytes:?}"
        );
    }

    #[test]
    fn retries_slow_down_to_a_second() {
        let mut wait = SHORTEST;
        for _ in 0..10 {
            wait = longer(wait);
        }

        assert_eq!(wait, LONGEST);
        assert_eq!(longer(SHORTEST), Duration::from_millis(200));
    }

    #[test]
    fn ctrl_c_quits_and_releases_are_ignored() {
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let mut release = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;

        assert_eq!(key_from(ctrl_c), Some(Key::Interrupt));
        assert_eq!(key_from(release), None);
        assert_eq!(
            key_from(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Some(Key::Down)
        );
    }

    #[test]
    fn ctrl_k_opens_the_palette() {
        let ctrl_k = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL);

        assert_eq!(key_from(ctrl_k), Some(Key::Palette));
    }

    #[test]
    fn a_click_and_the_wheel_reach_the_view_and_moves_do_not() {
        let mut view = View::new();
        let at = |kind| MouseEvent {
            kind,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };

        assert!(mouse_flow(&mut view, at(MouseEventKind::Down(MouseButton::Left))).is_some());
        assert!(mouse_flow(&mut view, at(MouseEventKind::ScrollDown)).is_some());
        assert!(mouse_flow(&mut view, at(MouseEventKind::Moved)).is_none());
        assert!(mouse_flow(&mut view, at(MouseEventKind::Up(MouseButton::Left))).is_none());
    }

    #[test]
    fn qa_other_control_keys_are_not_typed_as_text() {
        for c in ['w', 'u', 'a'] {
            let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
            assert_eq!(key_from(key), None, "Ctrl-{c}");
        }
        let shifted = KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT);
        assert_eq!(key_from(shifted), Some(Key::Char('R')));
    }

    #[test]
    fn y_copies_the_workdir_path() {
        assert_eq!(osc52("/w"), b"\x1b]52;c;L3c=\x07");
    }

    /// A terminal whose writes fail.
    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("the terminal went away"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_copy_says_so() {
        let mut view = View::new();

        copy(&mut view, &mut Broken, "/w", |_| None);

        let notice = view.notice.expect("a notice");
        assert!(notice.error);
        assert!(
            notice.text.contains("the terminal went away"),
            "{}",
            notice.text
        );
    }

    #[test]
    fn a_copy_writes_the_osc52_bytes() {
        let mut view = View::new();
        let mut out = Vec::new();

        copy(&mut view, &mut out, "/w", |_| None);

        assert_eq!(out, osc52("/w"));
        assert!(view.notice.is_none());
    }

    #[test]
    fn terminal_app_is_told_to_select_the_path() {
        let mut view = View::new();

        copy(&mut view, &mut Vec::new(), "/w", |name| {
            (name == "TERM_PROGRAM").then(|| "Apple_Terminal".to_string())
        });

        let notice = view.notice.expect("a notice");
        assert!(notice.error);
        assert!(notice.text.contains("select the path"), "{}", notice.text);
    }

    #[test]
    fn tmux_is_told_it_needs_set_clipboard() {
        let mut view = View::new();

        copy(&mut view, &mut Vec::new(), "/w", |name| {
            (name == "TMUX").then(|| "/tmp/tmux-501/default,1,0".to_string())
        });

        let notice = view.notice.expect("a notice");
        assert!(notice.text.contains("set-clipboard on"), "{}", notice.text);
    }

    #[test]
    fn tmux_is_told_to_select_the_path_when_its_terminal_drops_osc52() {
        let mut view = View::new();

        // Inside tmux, TERM_PROGRAM names tmux, not the terminal around it.
        copy(&mut view, &mut Vec::new(), "/w", |name| match name {
            "TMUX" => Some("/tmp/tmux-501/default,1,0".to_string()),
            "TERM_PROGRAM" => Some("tmux".to_string()),
            _ => None,
        });

        let notice = view.notice.expect("a notice");
        assert!(notice.text.contains("select the path"), "{}", notice.text);
    }

    /// Hands out `queued` one by one, noting each wait it was asked for.
    fn queue(
        queued: Vec<Result<Option<pb_proto::Event>, CallError>>,
        waits: &mut Vec<Duration>,
    ) -> impl FnMut(Duration) -> Result<Option<pb_proto::Event>, CallError> + '_ {
        let mut queued = std::collections::VecDeque::from(queued);
        move |wait| {
            waits.push(wait);
            queued.pop_front().unwrap_or(Ok(None))
        }
    }

    #[test]
    fn events_already_waiting_are_heard_before_the_next_draw() {
        let mut view = crate::fixtures::output_page();
        view.wants();
        let frames = (1..=3).map(|seq| {
            Ok(Some(crate::fixtures::frame_event(
                1,
                &crate::fixtures::frame(seq, &format!("line {seq}\n")),
            )))
        });
        let mut waits = Vec::new();

        let (effect, result) = hear(&mut view, queue(frames.collect(), &mut waits));

        assert_eq!((effect, result.is_ok()), (Effect::Nothing, true));
        let output = view
            .outputs
            .get(crate::fixtures::terminal_id(1))
            .expect("heard");
        assert_eq!(output.len(), 3);
        assert_eq!(
            waits,
            [TICK, Duration::ZERO, Duration::ZERO, Duration::ZERO]
        );
    }

    #[test]
    fn a_batch_stops_at_its_cap_so_keys_are_read() {
        let mut view = crate::fixtures::output_page();
        view.wants();
        let frames = (1..=EVENTS_PER_DRAW as u64 + 5).map(|seq| {
            Ok(Some(crate::fixtures::frame_event(
                1,
                &crate::fixtures::frame(seq, "x\n"),
            )))
        });
        let mut waits = Vec::new();

        let _ = hear(&mut view, queue(frames.collect(), &mut waits));

        assert_eq!(waits.len(), EVENTS_PER_DRAW);
    }

    #[test]
    fn a_bell_heard_before_the_connection_broke_still_rings() {
        let (a, b) = (
            crate::fixtures::ask(1, 1, "next"),
            crate::fixtures::ask(2, 1, "next"),
        );
        let asks = |list: &[pb_proto::AskView]| {
            crate::fixtures::event("asks", "asks", serde_json::json!(list))
        };
        let mut view = View::new();
        view.found("1.0.0", "1.0.0");
        let queued = vec![
            Ok(Some(asks(std::slice::from_ref(&a)))),
            Ok(Some(asks(&[a.clone(), b]))),
            Err(CallError::Broken("connection reset".to_string())),
        ];
        let mut waits = Vec::new();

        let (effect, result) = hear(&mut view, queue(queued, &mut waits));

        assert_eq!(effect, Effect::Bell);
        assert!(result.is_err());
    }

    #[test]
    fn only_a_version_refusal_is_shown_while_reconnecting() {
        let (daemon, client) = (
            serde_json::from_value(serde_json::json!("0.1.0")).expect("a version"),
            pb_proto::PROTOCOL_VERSION,
        );
        let older = ConnectError::OtherProtocol { daemon, client };
        let newer: CallError = CallError::Rpc(pb_proto::RpcError {
            code: pb_proto::code::VERSION_MISMATCH,
            message: "the newer daemon's own words".to_string(),
            data: Some(ErrorData::VersionMismatch { daemon, client }),
        });
        let gone = ConnectError::Hello(CallError::Broken("connection reset".to_string()));

        assert_eq!(version_refusal(&older), Some(older.to_string()));
        assert!(
            version_refusal(&newer.into()).is_some_and(|why| why.contains("own words")),
            "a newer daemon's refusal is shown too"
        );
        assert_eq!(version_refusal(&gone), None);
    }
}
