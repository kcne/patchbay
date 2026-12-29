//! `patchbay attach` (#416): the real `patchbay` on a real pseudo-terminal
//! (through `script`), talking to a scripted daemon, so a test says what the
//! runs and recordings are and reads every call `attach` makes.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

const PATCH: &str = "00000000-0000-4000-8000-000000000001";
const IO_ERROR: &str = "Input/output error (os error 5)";
const BOUND: Duration = Duration::from_secs(30);

fn terminal(n: u32) -> String {
    format!("00000000-0000-4000-8000-0000000001{n:02}")
}

/// How the daemon treats a run's terminal.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Interactive,
    Headless,
    Ended,
    /// Live, but its program stopped reading: typing is never answered.
    Unread,
    /// The same with a write already waiting: nothing is ever answered.
    Wedged,
    /// Its program just died: a key gets the write's I/O error, not that the
    /// terminal ended.
    Dying,
    /// Its terminal hasn't opened.
    Opening,
    /// A turn of the Conductor: every one is in the first run's terminal,
    /// which is the patch's own.
    Turn,
}

#[derive(Clone, Copy)]
struct Run {
    step: &'static str,
    kind: Kind,
}

fn run(step: &'static str, kind: Kind) -> Run {
    Run { step, kind }
}

/// The one-run patch most tests attach to.
fn one_live_run() -> Vec<Run> {
    vec![run("work", Kind::Interactive)]
}

enum Push {
    Frame(Value),
    HangUp,
}

/// Answers the calls `attach` makes and records every request.
struct Daemon {
    home: TempDir,
    requests: Arc<Mutex<Vec<Value>>>,
    push: mpsc::Sender<Push>,
}

impl Daemon {
    fn new(runs: Vec<Run>, recording: &[&str]) -> Self {
        let home = or_panic(TempDir::new_in("/tmp"), "temp dir");
        let listener = or_panic(
            UnixListener::bind(home.path().join("patchbayd.sock")),
            "bind",
        );
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (push, pushed) = mpsc::channel();
        let recording: Vec<String> = recording.iter().map(ToString::to_string).collect();
        let seen = requests.clone();
        let pushed = Arc::new(Mutex::new(Some(pushed)));
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let (runs, recording) = (runs.clone(), recording.clone());
                let (seen, pushed) = (seen.clone(), pushed.clone());
                thread::spawn(move || serve(&stream, &runs, &recording, &seen, &pushed));
            }
        });
        Self {
            home,
            requests,
            push,
        }
    }

    /// Sends a live output frame of the first run's terminal.
    fn output(&self, seq: u64, text: &str) {
        let frame = json!({"seq": seq, "t": 0, "bytes_b64": base64(text.as_bytes()), "live": true});
        or_panic(self.push.send(Push::Frame(frame)), "push");
    }

    /// Ends the first run's recording, as a run that finished does.
    fn done(&self, seq: u64) {
        let frame = json!({"seq": seq, "t": 0, "bytes_b64": base64("── done\n".as_bytes()),
                           "kind": {"done": {"duration_ms": 1}}, "live": true});
        or_panic(self.push.send(Push::Frame(frame)), "push");
    }

    /// Ends a patch terminal's recording, as its program's exit does.
    fn exited(&self, seq: u64) {
        let frame = json!({"seq": seq, "t": 0, "bytes_b64": base64("── exit 0\n".as_bytes()),
                           "kind": {"exit": {"code": 0}}, "live": true});
        or_panic(self.push.send(Push::Frame(frame)), "push");
    }

    fn hang_up(&self) {
        or_panic(self.push.send(Push::HangUp), "push");
    }

    /// The params of every call of `method` so far.
    fn calls(&self, method: &str) -> Vec<Value> {
        or_panic(self.requests.lock(), "lock")
            .iter()
            .filter(|request| request["method"] == method)
            .map(|request| request["params"].clone())
            .collect()
    }

    /// The bytes typed so far, leaving out the empty writes that only ask.
    fn typed(&self) -> Vec<u8> {
        self.calls("terminal.input")
            .iter()
            .flat_map(|params| unbase64(params["bytes"].as_str().unwrap_or_default()))
            .collect()
    }

    /// The sizes asked for so far.
    fn sizes(&self) -> Vec<(u64, u64)> {
        self.calls("terminal.resize")
            .iter()
            .filter_map(|params| Some((params["rows"].as_u64()?, params["columns"].as_u64()?)))
            .collect()
    }
}

fn serve(
    stream: &UnixStream,
    runs: &[Run],
    recording: &[String],
    requests: &Mutex<Vec<Value>>,
    pushed: &Mutex<Option<Receiver<Push>>>,
) {
    let writer = Arc::new(Mutex::new(or_panic(stream.try_clone(), "clone")));
    for line in BufReader::new(stream).lines().map_while(Result::ok) {
        let request: Value = or_panic(serde_json::from_str(&line), "a request");
        or_panic(requests.lock(), "lock").push(request.clone());
        let method = request["method"].as_str().unwrap_or_default();
        let params = &request["params"];
        if method.starts_with("terminal.") && unanswered(runs, params) {
            // The daemon answers a connection's calls in order, so none of
            // this one's later calls is answered either.
            hold(stream);
            return;
        }
        let reply = match method {
            "initialize" => Ok(json!({"daemon_version": "test",
                                      "protocol_version": params["protocol_version"]})),
            "patch.list" => Ok(json!({"patches": [summary()]})),
            "patch.get" => Ok(view(runs)),
            "conductor.open" => Ok(json!({"terminal": terminal(1)})),
            "terminal.input" | "terminal.resize" => refusal(runs, params),
            _ => Ok(json!({})),
        };
        let response = match reply {
            Ok(result) => json!({"jsonrpc": "2.0", "id": request["id"], "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": request["id"], "error": error}),
        };
        send(&writer, &response);
        if method == "subscribe"
            && let Some(pushed) = or_panic(pushed.lock(), "lock").take()
        {
            let topic = params["topics"][0].as_str().unwrap_or_default().to_string();
            for (at, text) in recording.iter().enumerate() {
                let frame = json!({"seq": at + 1, "t": 0, "bytes_b64": base64(text.as_bytes())});
                send(&writer, &event(&topic, &frame));
            }
            let writer = writer.clone();
            thread::spawn(move || {
                for push in pushed {
                    match push {
                        Push::Frame(frame) => send(&writer, &event(&topic, &frame)),
                        Push::HangUp => {
                            let stream = or_panic(writer.lock(), "lock");
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                        }
                    }
                }
            });
        }
    }
}

fn send(writer: &Mutex<UnixStream>, line: &Value) {
    let _ = writeln!(or_panic(writer.lock(), "lock"), "{line}");
}

fn event(topic: &str, frame: &Value) -> Value {
    json!({"jsonrpc": "2.0", "method": "event",
           "params": {"topic": topic, "body": {"kind": "terminal", "data": frame}}})
}

/// Holds the connection open without reading another call off it.
fn hold(stream: &UnixStream) {
    let mut left = stream;
    let _ = std::io::copy(&mut left, &mut std::io::sink());
}

fn kind_of(runs: &[Run], params: &Value) -> Option<Kind> {
    let id = params["terminal"].as_str().unwrap_or_default();
    runs.iter()
        .zip(1..)
        .find(|(_, n)| terminal(*n) == id)
        .map(|(run, _)| run.kind)
}

/// Whether the run's program leaves this call waiting for good.
fn unanswered(runs: &[Run], params: &Value) -> bool {
    match kind_of(runs, params) {
        Some(Kind::Unread) => params["bytes"]
            .as_str()
            .is_some_and(|typed| !typed.is_empty()),
        Some(Kind::Wedged) => true,
        _ => false,
    }
}

/// What `terminal.input` and `terminal.resize` answer for the run's terminal.
fn refusal(runs: &[Run], params: &Value) -> Result<Value, Value> {
    let id = params["terminal"].as_str().unwrap_or_default();
    let typed = params["bytes"]
        .as_str()
        .is_some_and(|typed| !typed.is_empty());
    if runs.is_empty() {
        return Ok(json!({}));
    }
    let (code, kind) = match kind_of(runs, params) {
        Some(Kind::Dying) if typed => {
            return Err(json!({"code": pb_proto::code::INTERNAL_ERROR, "message": IO_ERROR}));
        }
        Some(Kind::Interactive | Kind::Unread | Kind::Dying | Kind::Turn) => return Ok(json!({})),
        Some(Kind::Headless) => (pb_proto::code::HEADLESS_TERMINAL, "headless_terminal"),
        _ => (pb_proto::code::TERMINAL_ENDED, "terminal_ended"),
    };
    Err(json!({"code": code, "message": kind, "data": {"name": kind, "terminal": id}}))
}

fn summary() -> Value {
    json!({"id": PATCH, "name": "fix", "brief": "fix", "repo": "/r", "workdir": "/w",
           "branch": "pb/fix", "step": null, "run_state": null, "open_asks": 0,
           "status": "running", "status_since": "2026-01-01T00:00:00Z"})
}

fn view(runs: &[Run]) -> Value {
    let steps: Vec<Value> = runs
        .iter()
        .zip(1..)
        .map(|(run, n)| {
            let state = if run.kind == Kind::Ended {
                "done"
            } else {
                "live"
            };
            let (at, number) = if run.kind == Kind::Turn {
                (1, n)
            } else {
                (n, 1)
            };
            let terminal = (run.kind != Kind::Opening).then(|| terminal(at));
            json!({"id": run.step, "kind": "agent", "max_runs": 3, "runs": [{
                "key": format!("p1/{}#{number}", run.step), "state": state, "outcome": null,
                "runs_used": 1, "terminal": terminal, "handoff": false}]})
        })
        .collect();
    let terminals = if runs.iter().any(|run| run.kind == Kind::Turn) {
        json!([{"terminal": terminal(1), "kind": "conductor", "opened": "2026-01-01T00:00:00Z"}])
    } else {
        json!([])
    };
    json!({"summary": summary(), "steps": steps, "edges_taken": [], "asks": [],
           "terminals": terminals})
}

/// `patchbay attach fix …` under `script`: the terminal is first given 30x100
/// and named, and after it ends the exit code and the mode are printed.
struct Pty {
    child: Child,
    output: Receiver<Vec<u8>>,
    seen: Vec<u8>,
}

impl Pty {
    fn attach(daemon: &Daemon, args: &str) -> Self {
        Self::attach_to(daemon, &format!("fix {args}"))
    }

    /// `patchbay attach {args}`, the patch named or not.
    fn attach_to(daemon: &Daemon, args: &str) -> Self {
        let line = format!(
            "stty rows 30 cols 100; echo \"TTY=$(tty)\"; '{}' attach {args}; \
             echo \"EXIT=$?\"; echo \"MODE=$(stty -a | tr '\\n' ' ')\"; echo END",
            env!("CARGO_BIN_EXE_patchbay")
        );
        let mut script = Command::new("script");
        if cfg!(target_os = "linux") {
            // util-linux `script` takes the command as one shell string.
            let quoted = format!("sh -c '{}'", line.replace('\'', r"'\''"));
            script.args(["-q", "-e", "-c", &quoted, "/dev/null"]);
        } else {
            script.args(["-q", "/dev/null", "sh", "-c", &line]);
        }
        let mut child = or_panic(
            script
                .env("PATCHBAY_HOME", daemon.home.path())
                .env_remove("PATCHBAY_CONDUCTOR")
                .env_remove("PATCHBAY_MAIN_CONDUCTOR")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn(),
            "script did not run",
        );
        let mut out = or_panic(child.stdout.take().ok_or("no stdout"), "stdout");
        let (send, output) = mpsc::channel();
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(read) = out.read(&mut buffer) {
                if read == 0 || send.send(buffer[..read].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            output,
            seen: Vec::new(),
        }
    }

    fn seen(&self) -> String {
        String::from_utf8_lossy(&self.seen).into_owned()
    }

    /// Reads until `text` has been printed; everything printed so far.
    fn wait_for(&mut self, text: &str) -> String {
        let deadline = Instant::now() + BOUND;
        while !self.seen().contains(text) {
            let left = deadline.saturating_duration_since(Instant::now());
            let chunk = self
                .output
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("never printed {text:?}; got {:?}", self.seen()));
            self.seen.extend(chunk);
        }
        self.seen()
    }

    fn press(&mut self, bytes: &[u8]) {
        let stdin = or_panic(self.child.stdin.as_mut().ok_or("no stdin"), "stdin");
        or_panic(stdin.write_all(bytes), "type");
        or_panic(stdin.flush(), "type");
    }

    fn tty(&mut self) -> PathBuf {
        let seen = self.wait_for("TTY=");
        let seen = if seen.ends_with('\n') {
            seen
        } else {
            self.wait_for("\n")
        };
        let after = seen.split("TTY=").nth(1).unwrap_or_default();
        PathBuf::from(after.lines().next().unwrap_or_default().trim())
    }

    /// Sends `patchbay attach` itself a SIGTERM.
    fn terminate(&mut self) {
        let tty = self.tty();
        let tty = or_panic(tty.strip_prefix("/dev"), "a device");
        let listed = Command::new("ps")
            .args(["-o", "pid=,comm=", "-t"])
            .arg(tty)
            .output();
        let listed = String::from_utf8_lossy(&or_panic(listed, "ps").stdout).into_owned();
        let pid = listed
            .lines()
            .find(|line| line.ends_with("patchbay"))
            .and_then(|line| line.split_whitespace().next())
            .unwrap_or_else(|| panic!("no patchbay on {tty:?}: {listed:?}"))
            .to_string();
        assert!(or_panic(Command::new("kill").arg(pid).status(), "kill").success());
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + BOUND;
    while !check() {
        assert!(Instant::now() < deadline, "never: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// The exit code and the terminal's mode after `attach` ended.
fn ending(pty: &mut Pty) -> (String, String) {
    let seen = pty.wait_for("END\r\n");
    let exit = seen.split("EXIT=").nth(1).unwrap_or_default();
    let mode = seen.split("MODE=").nth(1).unwrap_or_default();
    (
        exit.lines().next().unwrap_or_default().to_string(),
        mode.lines().next().unwrap_or_default().to_string(),
    )
}

/// Line editing, echo and signals are all on again.
fn assert_cooked(mode: &str) {
    let words: Vec<&str> = mode.split([' ', ';']).collect();
    for flag in ["icanon", "echo", "isig", "opost"] {
        assert!(words.contains(&flag), "{flag} is off: {mode}");
    }
}

#[test]
fn attach_replays_the_recording_then_follows_live() {
    let daemon = Daemon::new(one_live_run(), &["first\r\n", "second\r\n"]);
    let mut pty = Pty::attach(&daemon, "");
    pty.wait_for("second");

    daemon.output(3, "third\r\n");
    let seen = pty.wait_for("third");

    let at = |text: &str| {
        seen.find(text)
            .unwrap_or_else(|| panic!("no {text}: {seen:?}"))
    };
    assert!(at("first") < at("second") && at("second") < at("third"));
    let subscribed = daemon.calls("subscribe");
    assert_eq!(subscribed.len(), 1, "{subscribed:?}");
    assert_eq!(
        subscribed[0]["topics"][0],
        format!("terminal:{}", terminal(1))
    );
    assert!(subscribed[0]["since"].as_u64().unwrap_or(0) == 0);
}

#[test]
fn replayed_queries_are_not_asked_of_the_persons_terminal() {
    let daemon = Daemon::new(one_live_run(), &["\x1b[c\x1b]11;?\x07\x1b[6", "nready"]);
    let mut pty = Pty::attach(&daemon, "");

    let seen = pty.wait_for("ready");

    for query in ["\x1b[c", "\x1b]11;?", "\x1b[6n"] {
        assert!(!seen.contains(query), "{query:?} in {seen:?}");
    }
}

#[test]
fn keys_go_to_the_terminal_as_typed_esc_and_ctrl_c_included() {
    let daemon = Daemon::new(one_live_run(), &["ready"]);
    let mut pty = Pty::attach(&daemon, "");
    pty.wait_for("ready");

    pty.press(b"a\x1b\x03\r\x04\x1b[A");

    eventually("the keys arrive", || {
        daemon.typed() == b"a\x1b\x03\r\x04\x1b[A"
    });
    daemon.output(2, "still here");
    pty.wait_for("still here");
}

#[test]
fn ctrl_backslash_detaches_and_the_run_stays_live() {
    let daemon = Daemon::new(one_live_run(), &["ready"]);
    let mut pty = Pty::attach(&daemon, "");
    pty.wait_for("ready");

    pty.press(b"ab\x1c");

    let (exit, _) = ending(&mut pty);
    assert_eq!(exit, "0", "{}", pty.seen());
    assert!(pty.seen().contains("detached"), "{}", pty.seen());
    assert_eq!(daemon.typed(), b"ab");
    assert!(daemon.calls("terminal.close").is_empty());
}

#[test]
fn ctrl_backslash_detaches_under_the_kitty_keyboard_protocol() {
    let daemon = Daemon::new(one_live_run(), &["\x1b[>1uready"]);
    let mut pty = Pty::attach(&daemon, "");
    pty.wait_for("ready");

    pty.press(b"\x1b[92;5u");

    let (exit, _) = ending(&mut pty);
    assert_eq!(exit, "0", "{}", pty.seen());
    assert_eq!(daemon.typed(), b"");
    assert!(pty.seen().contains("\x1b[<1u"), "{:?}", pty.seen());
}

#[test]
fn a_resize_is_sent_on_start_and_on_sigwinch() {
    let daemon = Daemon::new(one_live_run(), &["ready"]);
    let mut pty = Pty::attach(&daemon, "");
    let tty = pty.tty();
    pty.wait_for("ready");
    assert_eq!(daemon.sizes().last(), Some(&(30, 100)));

    let device = if cfg!(target_os = "linux") {
        "-F"
    } else {
        "-f"
    };
    let resized = Command::new("stty")
        .arg(device)
        .arg(&tty)
        .args(["rows", "40", "cols", "120"])
        .status();
    assert!(or_panic(resized, "stty").success());

    eventually("the new size arrives", || {
        daemon.sizes().last() == Some(&(40, 120))
    });
}

#[test]
fn several_live_runs_and_none_named_lists_them() {
    let daemon = Daemon::new(
        vec![
            run("build", Kind::Interactive),
            run("docs", Kind::Interactive),
            run("lint", Kind::Headless),
        ],
        &[],
    );
    let mut pty = Pty::attach(&daemon, "");

    let (exit, _) = ending(&mut pty);

    let seen = pty.seen();
    assert_eq!(exit, "2", "{seen}");
    assert!(
        seen.contains("p1/build#1") && seen.contains("p1/docs#1"),
        "{seen}"
    );
    assert!(!seen.contains("p1/lint#1"), "{seen}");
    assert!(daemon.calls("subscribe").is_empty());
    assert!(
        daemon.sizes().is_empty(),
        "a run not attached to is resized"
    );
}

#[test]
fn the_named_run_is_the_one_attached_to() {
    let daemon = Daemon::new(
        vec![
            run("build", Kind::Interactive),
            run("docs", Kind::Interactive),
        ],
        &["ready"],
    );
    let mut pty = Pty::attach(&daemon, "p1/docs#1");

    pty.wait_for("ready");

    let subscribed = daemon.calls("subscribe");
    assert_eq!(
        subscribed[0]["topics"][0],
        format!("terminal:{}", terminal(2))
    );
}

#[test]
fn a_headless_runs_terminal_is_refused() {
    let daemon = Daemon::new(vec![run("lint", Kind::Headless)], &["ready"]);
    let mut pty = Pty::attach(&daemon, "p1/lint#1");

    let (exit, mode) = ending(&mut pty);

    assert_eq!(exit, "1", "{}", pty.seen());
    assert!(pty.seen().contains("headless"), "{}", pty.seen());
    assert_cooked(&mode);
    assert!(daemon.calls("subscribe").is_empty());
}

#[test]
fn an_ended_runs_terminal_is_refused() {
    let daemon = Daemon::new(vec![run("work", Kind::Ended)], &["ready"]);
    let mut pty = Pty::attach(&daemon, "p1/work#1");

    let (exit, _) = ending(&mut pty);

    assert_eq!(exit, "1", "{}", pty.seen());
    assert!(pty.seen().contains("has ended"), "{}", pty.seen());
    assert!(daemon.calls("subscribe").is_empty());
}

#[test]
fn a_run_that_ends_while_attached_says_how() {
    let daemon = Daemon::new(one_live_run(), &["ready"]);
    let mut pty = Pty::attach(&daemon, "");
    pty.wait_for("ready");

    daemon.done(2);

    let (exit, _) = ending(&mut pty);
    assert_eq!(exit, "0", "{}", pty.seen());
    assert!(
        pty.seen().contains("run p1/work#1 ended: done"),
        "{}",
        pty.seen()
    );
}

#[test]
fn a_run_that_dies_under_a_key_says_how_it_ended() {
    let daemon = Daemon::new(vec![run("work", Kind::Dying)], &["ready"]);
    let mut pty = Pty::attach(&daemon, "");
    pty.wait_for("ready");

    pty.press(b"a");
    eventually("the key arrives", || daemon.typed() == b"a");
    // The rest of a long recording, for longer than the last frame's wait.
    for seq in 2..7 {
        thread::sleep(Duration::from_millis(300));
        let frame = json!({"seq": seq, "t": 0, "bytes_b64": base64(b".")});
        or_panic(daemon.push.send(Push::Frame(frame)), "push");
    }
    daemon.done(7);

    let (exit, mode) = ending(&mut pty);
    let seen = pty.seen();
    assert_eq!(exit, "0", "{seen}");
    assert!(seen.contains("run p1/work#1 ended: done"), "{seen}");
    assert_cooked(&mode);
}

#[test]
fn a_refused_key_on_a_run_that_goes_on_is_an_error() {
    let daemon = Daemon::new(vec![run("work", Kind::Dying)], &["ready"]);
    let mut pty = Pty::attach(&daemon, "");
    pty.wait_for("ready");

    pty.press(b"a");
    eventually("the key arrives", || daemon.typed() == b"a");
    // It keeps drawing; that must not hide that typing no longer works.
    let push = daemon.push.clone();
    thread::spawn(move || {
        let frame = json!({"seq": 2, "t": 0, "bytes_b64": base64(b"."), "live": true});
        while push.send(Push::Frame(frame.clone())).is_ok() {
            thread::sleep(Duration::from_millis(20));
        }
    });

    let (exit, mode) = ending(&mut pty);
    assert_eq!(exit, "1", "{}", pty.seen());
    assert!(pty.seen().contains(IO_ERROR), "{}", pty.seen());
    assert_cooked(&mode);
}

#[test]
fn the_help_names_the_detach_key_as_it_is_typed() {
    for args in [&["--help"][..], &["attach", "--help"]] {
        let help = Command::new(env!("CARGO_BIN_EXE_patchbay"))
            .args(args)
            .output();
        let help = String::from_utf8_lossy(&or_panic(help, "help").stdout).into_owned();
        assert!(help.contains(r"`Ctrl-\` detaches"), "{args:?}: {help}");
    }
}

#[test]
fn the_terminal_mode_is_restored_on_every_exit() {
    let modes = "\x1b[?1049h\x1b[?2004h\x1b[?25l";
    for exit_by in ["detach", "end", "daemon"] {
        let daemon = Daemon::new(one_live_run(), &[modes, "ready"]);
        let mut pty = Pty::attach(&daemon, "");
        pty.wait_for("ready");

        match exit_by {
            "detach" => pty.press(b"\x1c"),
            "end" => daemon.done(3),
            _ => daemon.hang_up(),
        }

        let (exit, mode) = ending(&mut pty);
        let expected = if exit_by == "daemon" { "1" } else { "0" };
        assert_eq!(exit, expected, "{exit_by}: {}", pty.seen());
        assert_cooked(&mode);
        let seen = pty.seen();
        let after = seen.split("ready").nth(1).unwrap_or_default();
        for restore in ["\x1b[?1049l", "\x1b[?2004l", "\x1b[?25h"] {
            assert!(
                after.contains(restore),
                "{exit_by}: no {restore:?}: {after:?}"
            );
        }
    }
}

#[test]
fn a_program_that_stops_reading_never_holds_the_person() {
    for leave_by in ["detach", "kill"] {
        let daemon = Daemon::new(vec![run("work", Kind::Unread)], &["ready"]);
        let mut pty = Pty::attach(&daemon, "");
        pty.wait_for("ready");
        pty.press(b"a");
        eventually("the key arrives", || daemon.typed() == b"a");

        daemon.output(2, "still drawn");
        pty.wait_for("still drawn");
        match leave_by {
            "detach" => pty.press(b"b\x1c"),
            _ => pty.terminate(),
        }

        let (exit, mode) = ending(&mut pty);
        assert_eq!(exit, "0", "{leave_by}: {}", pty.seen());
        assert_cooked(&mode);
    }
}

#[test]
fn a_run_with_a_write_already_waiting_is_attached_to() {
    let daemon = Daemon::new(vec![run("work", Kind::Wedged)], &["ready"]);
    let mut pty = Pty::attach(&daemon, "");
    pty.wait_for("ready");

    pty.press(b"\x1c");

    let (exit, mode) = ending(&mut pty);
    assert_eq!(exit, "0", "{}", pty.seen());
    assert_cooked(&mode);
}

#[test]
fn a_run_whose_terminal_hasnt_opened_says_so() {
    let daemon = Daemon::new(vec![run("work", Kind::Opening)], &[]);
    let mut pty = Pty::attach(&daemon, "p1/work#1");

    let (exit, _) = ending(&mut pty);

    let seen = pty.seen();
    assert_eq!(exit, "1", "{seen}");
    assert!(seen.contains("has no terminal yet"), "{seen}");
    assert!(!seen.contains("terminal_ended"), "{seen}");
}

fn base64(bytes: &[u8]) -> String {
    const SET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (at, byte)| n | u32::from(*byte) << (16 - 8 * at));
        for at in 0..4 {
            if at <= chunk.len() {
                out.push(char::from(SET[(n >> (18 - 6 * at)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn unbase64(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut n, mut bits) = (0u32, 0);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => break,
        };
        n = n << 6 | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    out
}

fn or_panic<T, E: std::fmt::Debug>(result: Result<T, E>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error:?}"),
    }
}

/// A session's runs are the turns of one terminal, the Conductor's (D53).
#[test]
fn the_conductors_terminal_is_one_however_many_turns_it_had() {
    let daemon = Daemon::new(
        vec![run("session", Kind::Turn), run("session", Kind::Turn)],
        &["ready"],
    );
    let mut pty = Pty::attach(&daemon, "");

    pty.wait_for("ready");

    let subscribed = daemon.calls("subscribe");
    assert_eq!(
        subscribed[0]["topics"][0],
        format!("terminal:{}", terminal(1))
    );
}

#[test]
fn attached_to_the_conductor_a_turns_end_is_a_line_and_its_exit_the_end() {
    let daemon = Daemon::new(vec![run("session", Kind::Turn)], &["ready"]);
    let mut pty = Pty::attach(&daemon, "");
    pty.wait_for("ready");

    daemon.done(2);
    pty.wait_for("── done");
    daemon.output(3, "the next turn");
    pty.wait_for("the next turn");
    daemon.exited(4);

    let (exit, _) = ending(&mut pty);
    assert_eq!(exit, "0", "{}", pty.seen());
    assert!(pty.seen().contains("ended: exit 0"), "{}", pty.seen());
}

#[test]
fn attach_conductor_attaches_to_the_main_conductor() {
    let daemon = Daemon::new(Vec::new(), &["main conductor\r\n"]);
    let mut pty = Pty::attach_to(&daemon, "--conductor");
    pty.wait_for("main conductor");

    pty.press(b"hi\x1c");

    let (exit, _) = ending(&mut pty);
    assert_eq!(exit, "0", "{}", pty.seen());
    assert!(pty.seen().contains("main Conductor"), "{}", pty.seen());
    assert_eq!(daemon.calls("conductor.open").len(), 1);
    assert_eq!(daemon.typed(), b"hi");
    assert!(daemon.calls("patch.list").is_empty());
    let subscribed = daemon.calls("subscribe");
    assert_eq!(
        subscribed[0]["topics"][0],
        format!("terminal:{}", terminal(1))
    );
}
