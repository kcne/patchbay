//! `patchbay attach` (#416): one run's terminal, raw, in the person's own.

use std::io::{self, IsTerminal, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use pb_client::{CallError, Client, ConnectError};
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
/// How long a terminal that refused a key has to send its last frame.
const LAST_FRAME: Duration = Duration::from_secs(1);
/// How long a call on the terminal may hold up the person: the first resize
/// before the recording is drawn, the last keys before detaching. A program
/// that stopped reading leaves it unanswered.
const UNANSWERED: Duration = Duration::from_millis(500);

/// How an attachment ended.
#[non_exhaustive]
#[derive(Debug)]
pub enum Left {
    /// The person pressed `Ctrl-\`; the run goes on.
    Detached,
    /// The terminal ended, with what its last frame said.
    Ended(String),
}

/// What ends a terminal's recording.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    /// Its run: a step's terminal ends with it.
    RunDone,
    /// Its program: a patch terminal goes on past the runs done in it.
    Exit,
}

/// Shows `terminal` from its first frame, then live, and types into it until
/// the person detaches or it ends. The person's terminal is restored however
/// this returns, a panic included.
///
/// Only this loop touches the person's terminal, and it never waits for the
/// daemon: typing and following have a thread and a connection each, so
/// `Ctrl-\` and signals work whatever the daemon or the program does. The
/// threads end with the process.
pub fn attach(terminal: TerminalId, until: Until) -> Result<Left, TuiError> {
    if !io::stdin().is_terminal() {
        return Err(io::Error::other("stdin is not a terminal").into());
    }
    let (typing, following) = (connect()?, connect()?);
    let resized = Arc::new(AtomicBool::new(false));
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
    let (tell, news) = mpsc::channel();
    let (typist, sized) = Typist::start(typing, terminal, tell.clone());
    follow(following, terminal, sized, tell);
    let mut refused: Option<(Instant, CallError)> = None;
    let mut out = io::stdout().lock();
    loop {
        if killed.load(Ordering::Relaxed) {
            typist.finish();
            return Ok(Left::Detached);
        }
        if resized.swap(false, Ordering::Relaxed) {
            typist.give(Typing::Size);
        }
        while let Ok(input) = keys.try_recv() {
            // The terminal is gone: nobody is there to type.
            let Some(mut input) = input else {
                typist.finish();
                return Ok(Left::Detached);
            };
            let detach = detach_at(&input);
            input.truncate(detach.unwrap_or(input.len()));
            if !input.is_empty() {
                typist.give(Typing::Keys(input));
            }
            if detach.is_some() {
                typist.finish();
                return Ok(Left::Detached);
            }
        }
        match news.recv_timeout(TICK) {
            Ok(News::Event(event)) => {
                let replayed = matches!(&event.body, EventBody::Terminal(frame) if !frame.live);
                if let Some(how) = show(event, until, &modes, &mut out)? {
                    return Ok(Left::Ended(how));
                }
                // The last frame may still be behind this one. A live frame
                // says so only of a terminal known to have ended: another may
                // draw for good and never take a key again.
                if let Some((since, error)) = &mut refused
                    && (replayed || is_ended(error))
                {
                    *since = Instant::now();
                }
            }
            Ok(News::Refused(error)) => refused = Some((Instant::now(), error)),
            Ok(News::Broke(error)) => return Err(error.into()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(CallError::Broken("the daemon hung up".to_string()).into());
            }
        }
        if let Some((_, error)) = refused.take_if(|(since, _)| since.elapsed() > LAST_FRAME) {
            return if is_ended(&error) {
                Ok(Left::Ended("ended".to_string()))
            } else {
                Err(error.into())
            };
        }
    }
}

fn connect() -> Result<Client, ConnectError> {
    Client::connect("patchbay-attach")
}

/// What the threads that talk to the daemon tell the loop.
enum News {
    Event(Event),
    /// A key or a size was refused, and no more are given. The program most
    /// likely died: a write to it then fails before the daemon calls the
    /// terminal ended, and its last frame is on its way.
    Refused(CallError),
    /// The connection broke.
    Broke(CallError),
}

/// What goes to the terminal, in order.
enum Typing {
    Keys(Vec<u8>),
    /// The person's size, as it is when its turn comes.
    Size,
}

/// The thread that types and resizes, one call at a time.
struct Typist {
    typing: Sender<Typing>,
    /// Closes when the thread is done.
    done: Receiver<()>,
}

impl Typist {
    /// Starts with the person's size; the receiver closes once that is
    /// answered.
    fn start(mut client: Client, terminal: TerminalId, tell: Sender<News>) -> (Self, Receiver<()>) {
        let (typing, given) = mpsc::channel();
        let (working, done) = mpsc::channel::<()>();
        let (sizing, sized) = mpsc::channel::<()>();
        thread::spawn(move || {
            let _working = working;
            let mut news = send(&mut client, terminal, Typing::Size);
            drop(sizing);
            while news.is_none() {
                let Ok(next) = given.recv() else {
                    return;
                };
                news = send(&mut client, terminal, next);
            }
            // Nobody listens once the loop has returned.
            if let Some(news) = news {
                let _ = tell.send(news);
            }
        });
        (Self { typing, done }, sized)
    }

    /// Nothing once the terminal ended: there is nobody to type to.
    fn give(&self, typing: Typing) {
        let _ = self.typing.send(typing);
    }

    /// Waits for what was typed to arrive, but not for a program that doesn't
    /// read.
    fn finish(self) {
        drop(self.typing);
        let _ = self.done.recv_timeout(UNANSWERED);
    }
}

/// Follows `terminal` from its first frame on a thread of its own. The size
/// first, so what the program redraws for it is in what follows.
fn follow(mut client: Client, terminal: TerminalId, sized: Receiver<()>, tell: Sender<News>) {
    thread::spawn(move || {
        let _ = sized.recv_timeout(UNANSWERED);
        let mut told = client
            .subscribe(vec![Topic::Terminal(terminal)])
            .map(|()| None);
        loop {
            let news = match told {
                Ok(None) => None,
                Ok(Some(event)) => Some(News::Event(event)),
                Err(error) => {
                    let _ = tell.send(News::Broke(error));
                    return;
                }
            };
            if news.is_some_and(|news| tell.send(news).is_err()) {
                return;
            }
            told = client.next_event(Duration::from_secs(1));
        }
    });
}

/// Writes an event's frame to `out`; how the terminal ended, for its last one.
fn show(
    event: Event,
    until: Until,
    modes: &Mutex<Modes>,
    out: &mut impl Write,
) -> Result<Option<String>, TuiError> {
    let EventBody::Terminal(frame) = event.body else {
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
        Some(ref kind) if ends(kind, until) => {
            let how = line();
            return Ok(Some(how.strip_prefix("── ").unwrap_or(&how).to_string()));
        }
        // A warning, a run done in a terminal that goes on, or a kind added later: raw mode needs the returns.
        Some(_) => write!(out, "\r\n{}\r\n", line().replace('\n', "\r\n"))?,
    }
    out.flush()?;
    Ok(None)
}

/// Whether a frame of `kind` is the recording's last.
fn ends(kind: &FrameKind, until: Until) -> bool {
    match kind {
        FrameKind::Done(_) => until == Until::RunDone,
        FrameKind::Exit { .. } => true,
        _ => false,
    }
}

/// Gives `typing` to the terminal; the news when it couldn't.
fn send(client: &mut Client, terminal: TerminalId, typing: Typing) -> Option<News> {
    let method = match typing {
        Typing::Keys(keys) => {
            Method::TerminalInput(TerminalInput::new(terminal, BASE64.encode(keys)))
        }
        Typing::Size => match size() {
            Ok((columns, rows)) if columns > 0 && rows > 0 => {
                Method::TerminalResize(TerminalResize::new(terminal, rows, columns))
            }
            // The person's terminal has no size to give.
            _ => return None,
        },
    };
    match client.call::<serde_json::Value>(method) {
        Ok(_) => None,
        Err(error @ CallError::Rpc(_)) => Some(News::Refused(error)),
        Err(error) => Some(News::Broke(error)),
    }
}

/// Whether a call was refused because the terminal ended.
fn is_ended(error: &CallError) -> bool {
    matches!(error, CallError::Rpc(error)
        if matches!(error.data, Some(ErrorData::TerminalEnded { .. })))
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
///
/// Never waits for `modes`: a panic hook runs before the panicking thread lets
/// go of it. What only `modes` knows is then undone by [`Raw`], once it has.
fn restore(modes: &Mutex<Modes>, out: &mut impl Write) {
    let mut undo = match modes.try_lock() {
        Ok(modes) => modes.undo(),
        Err(TryLockError::Poisoned(modes)) => modes.into_inner().undo(),
        Err(TryLockError::WouldBlock) => Modes::default().undo(),
    };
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

    fn done_frame() -> Event {
        let frame = serde_json::json!({"topic": "terminal:00000000-0000-4000-8000-000000000001",
            "body": {"kind": "terminal", "data": {"seq": 1, "t": 0,
                "bytes_b64": BASE64.encode("── done\n"), "kind": {"done": {"duration_ms": 1}}}}});
        match serde_json::from_value(frame) {
            Ok(event) => event,
            Err(error) => panic!("a done frame: {error}"),
        }
    }

    #[test]
    fn a_done_frame_ends_a_steps_terminal_and_is_a_line_in_a_patchs() {
        let modes = Mutex::new(Modes::default());
        let mut out = Vec::new();

        let step = show(done_frame(), Until::RunDone, &modes, &mut out);
        assert_eq!(step.ok().flatten().as_deref(), Some("done"));
        assert!(out.is_empty(), "{out:?}");

        let patch = show(done_frame(), Until::Exit, &modes, &mut out);
        assert_eq!(patch.ok(), Some(None));
        assert_eq!(String::from_utf8_lossy(&out), "\r\n── done\r\n");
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
    /// The output is noted under the lock, so that is where a crash in it is.
    #[test]
    fn a_panic_while_output_is_noted_restores_the_terminal() {
        let modes = Arc::new(Mutex::new(Modes::default()));
        let out = Shared::default();
        let written = out.clone();
        let (tell, crashed) = mpsc::channel();
        thread::spawn(move || {
            let _ = std::panic::catch_unwind(|| {
                hook_restore(modes.clone(), move || out.clone());
                let _noting = lock(&modes);
                panic!("boom");
            });
            let _ = std::panic::take_hook();
            let _ = tell.send(());
        });

        if crashed.recv_timeout(Duration::from_secs(10)).is_err() {
            // A failed assertion would hang in the same hook.
            eprintln!("the panic hook never returned");
            std::process::abort();
        }

        let written = written.0.lock().unwrap_or_else(PoisonError::into_inner);
        let written = String::from_utf8_lossy(&written);
        assert!(written.contains("\x1b[?25h"), "{written:?}");
    }
}
