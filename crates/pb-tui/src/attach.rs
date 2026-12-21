//! `patchbay attach` (#416): one run's terminal, raw, in the person's own.

use std::io::{self, IsTerminal, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use pb_client::{CallError, Client};
use pb_proto::{
    ErrorData, Event, EventBody, FrameKind, Method, TerminalId, TerminalInput, TerminalResize,
    Topic,
};
use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode, size};
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH};

use crate::TuiError;
use crate::escapes::{Modes, detach_at};

/// How long the loop waits for output before it looks for keys again.
const TICK: Duration = Duration::from_millis(10);
/// How long a terminal that refused a key as ended has to send its last frame.
const LAST_FRAME: Duration = Duration::from_secs(1);

/// How an attachment ended.
#[non_exhaustive]
#[derive(Debug)]
pub enum Left {
    /// The person pressed `Ctrl-\`; the run goes on.
    Detached,
    /// The run's terminal ended, with what its last frame said.
    Ended(String),
}

/// Shows `terminal` from its first frame, then live, and types into it until
/// the person detaches or it ends. The person's terminal is restored however
/// this returns, a panic included.
pub fn attach(client: &mut Client, terminal: TerminalId) -> Result<Left, TuiError> {
    if !io::stdin().is_terminal() {
        return Err(io::Error::other("stdin is not a terminal").into());
    }
    let resized = Arc::new(AtomicBool::new(true));
    signal_hook::flag::register(SIGWINCH, resized.clone())?;
    // A kill from outside detaches, so the mode is restored.
    let killed = Arc::new(AtomicBool::new(false));
    for signal in [SIGHUP, SIGINT, SIGQUIT, SIGTERM] {
        signal_hook::flag::register(signal, killed.clone())?;
    }
    let modes = Arc::new(Mutex::new(Modes::default()));
    hook_restore(modes.clone(), io::stdout);
    enable_raw_mode()?;
    let _raw = Raw(modes.clone());
    let keys = read_keys();
    // The size first, so what the program redraws for it is in what follows.
    let mut ended = resize(client, terminal)?;
    resized.store(false, Ordering::Relaxed);
    client.subscribe(vec![Topic::Terminal(terminal)])?;
    let mut out = io::stdout().lock();
    loop {
        if killed.load(Ordering::Relaxed) {
            return Ok(Left::Detached);
        }
        if resized.swap(false, Ordering::Relaxed) && ended.is_none() {
            ended = resize(client, terminal)?;
        }
        while let Ok(input) = keys.try_recv() {
            // The terminal is gone: nobody is there to type.
            let Some(input) = input else {
                return Ok(Left::Detached);
            };
            let detach = detach_at(&input);
            let typed = &input[..detach.unwrap_or(input.len())];
            if !typed.is_empty() && ended.is_none() {
                let params = TerminalInput::new(terminal, BASE64.encode(typed));
                ended = send(client, Method::TerminalInput(params))?;
            }
            if detach.is_some() {
                return Ok(Left::Detached);
            }
        }
        let event = client.next_event(TICK)?;
        if let Some(how) = show(event, &modes, &mut out)? {
            return Ok(Left::Ended(how));
        }
        if ended.is_some_and(|since| since.elapsed() > LAST_FRAME) {
            return Ok(Left::Ended("ended".to_string()));
        }
    }
}

/// Writes an event's frame to `out`; how the terminal ended, for its last one.
fn show(
    event: Option<Event>,
    modes: &Mutex<Modes>,
    out: &mut impl Write,
) -> Result<Option<String>, TuiError> {
    let Some(EventBody::Terminal(frame)) = event.map(|event| event.body) else {
        return Ok(None);
    };
    let bytes = BASE64
        .decode(&frame.bytes_b64)
        .map_err(|error| CallError::Broken(format!("a frame is not base64: {error}")))?;
    // A frame of the daemon's own, not the program's: plain lines.
    let line = || String::from_utf8_lossy(&bytes).trim_end().to_string();
    match frame.kind {
        None => {
            let shown = lock(modes).pass(&bytes, frame.live);
            out.write_all(&shown)?;
        }
        Some(FrameKind::Done(_) | FrameKind::Exit { .. }) => {
            let how = line();
            return Ok(Some(how.strip_prefix("── ").unwrap_or(&how).to_string()));
        }
        // A warning, or a kind added later: raw mode needs the returns.
        Some(_) => write!(out, "\r\n{}\r\n", line().replace('\n', "\r\n"))?,
    }
    out.flush()?;
    Ok(None)
}

/// Gives the terminal the person's size; nothing when it has none to give.
fn resize(client: &mut Client, terminal: TerminalId) -> Result<Option<Instant>, CallError> {
    match size() {
        Ok((columns, rows)) if columns > 0 && rows > 0 => {
            let params = TerminalResize::new(terminal, rows, columns);
            send(client, Method::TerminalResize(params))
        }
        _ => Ok(None),
    }
}

/// Calls `method` on the terminal; when it was refused as ended, the time, so
/// the loop still reads the last frame on its way.
fn send(client: &mut Client, method: Method) -> Result<Option<Instant>, CallError> {
    match client.call::<serde_json::Value>(method) {
        Ok(_) => Ok(None),
        Err(CallError::Rpc(error))
            if matches!(error.data, Some(ErrorData::TerminalEnded { .. })) =>
        {
            Ok(Some(Instant::now()))
        }
        Err(error) => Err(error),
    }
}

/// What the person types, as it comes; `None` once there is no more. The
/// thread blocks in `read` and ends with the process.
fn read_keys() -> Receiver<Option<Vec<u8>>> {
    let (send, keys) = mpsc::channel();
    thread::spawn(move || {
        let mut buffer = [0; 8192];
        let mut stdin = io::stdin().lock();
        loop {
            let input = match stdin.read(&mut buffer) {
                Ok(0) => None,
                Ok(read) => Some(buffer[..read].to_vec()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => None,
            };
            let over = input.is_none();
            if send.send(input).is_err() || over {
                return;
            }
        }
    });
    keys
}

/// Raw mode while it lives.
struct Raw(Arc<Mutex<Modes>>);

impl Drop for Raw {
    fn drop(&mut self) {
        restore(&self.0, &mut io::stdout());
    }
}

/// Undoes what the output turned on, ends its line and leaves raw mode. A
/// second call only repeats it.
fn restore(modes: &Mutex<Modes>, out: &mut impl Write) {
    let mut undo = lock(modes).undo();
    undo.extend_from_slice(b"\r\n");
    // Nothing to do about a terminal that can't be written to.
    let _ = out.write_all(&undo).and_then(|()| out.flush());
    let _ = disable_raw_mode();
}

fn lock(modes: &Mutex<Modes>) -> std::sync::MutexGuard<'_, Modes> {
    modes.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wraps the panic hook so a crash undoes `modes` before the message prints.
fn hook_restore<W: Write>(modes: Arc<Mutex<Modes>>, out: impl Fn() -> W + Send + Sync + 'static) {
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore(&modes, &mut out());
        print(info);
    }));
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::PoisonError;

    use super::*;

    /// A writer the test reads back after the panic hook wrote to it.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            held.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_panic_restores_the_terminal() {
        let modes = Arc::new(Mutex::new(Modes::default()));
        let out = Shared::default();
        let written = out.clone();
        hook_restore(modes, move || out.clone());

        let _ = std::panic::catch_unwind(|| panic!("boom"));
        let _ = std::panic::take_hook();

        let written = written.0.lock().unwrap_or_else(PoisonError::into_inner);
        let written = String::from_utf8_lossy(&written);
        assert!(written.contains("\x1b[?25h"), "{written:?}");
    }
}
