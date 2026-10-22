//! The loop around a [`View`]: keys in, daemon events in, the screen out,
//! and a reconnect when the daemon goes away.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use pb_client::Client;
use pb_proto::Topic;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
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

pub(crate) fn run() -> Result<(), TuiError> {
    let mut client = Client::connect("patchbay-tui")?;
    client.subscribe(vec![Topic::Patches, Topic::Asks])?;
    let mut view = View::new();
    view.found(&client.hello().daemon_version, env!("CARGO_PKG_VERSION"));
    // `init` also installs the panic hook that restores the terminal.
    let mut terminal = ratatui::init();
    // A paste comes as one event, so its newlines don't send a half-typed note.
    let result = execute!(io::stdout(), EnableBracketedPaste)
        .map_err(TuiError::from)
        .and_then(|()| event_loop(&mut terminal, &mut client, &mut view));
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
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
                    }
                }
                event::Event::Paste(text) => view.paste(&text),
                _ => {}
            }
        }
        if view.connected {
            match client.next_event(TICK) {
                Ok(Some(event)) => {
                    if view.apply(&event) == Effect::Bell {
                        ring()?;
                    }
                }
                Ok(None) => {}
                Err(_) => {
                    view.lost();
                    wait = SHORTEST;
                    next_try = Instant::now();
                }
            }
        } else if Instant::now() >= next_try {
            if client.reconnect().is_ok() {
                view.found(&client.hello().daemon_version, env!("CARGO_PKG_VERSION"));
            } else {
                next_try = Instant::now() + wait;
                wait = longer(wait);
            }
        } else {
            std::thread::sleep(TICK);
        }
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
        other => other,
    }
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
        // Other Ctrl-chords (Ctrl-W, Ctrl-U…) would otherwise type their letter into a note.
        KeyCode::Char(_) if key.modifiers.contains(KeyModifiers::CONTROL) => None,
        KeyCode::Char(c) => Some(Key::Char(c)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn qa_other_control_keys_are_not_typed_as_text() {
        for c in ['w', 'u', 'a'] {
            let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
            assert_eq!(key_from(key), None, "Ctrl-{c}");
        }
        let shifted = KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT);
        assert_eq!(key_from(shifted), Some(Key::Char('R')));
    }
}
