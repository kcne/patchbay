//! `Client` against a fake daemon on a temp socket: it reads each request
//! line, answers by id, and pushes what the test scripts.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use pb_client::{Client, ConnectError};
use pb_proto::{Event, EventBody, Method, PROTOCOL_VERSION, Topic};
use serde_json::{Value, json};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(5);

/// A request line, as the fake saw it.
type Seen = Value;

fn or_panic<T, E: std::fmt::Display>(result: Result<T, E>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error}"),
    }
}

/// Serves one connection: answers every request with `{}` (or the
/// initialize result), sends each request to `seen`, and writes `push` after
/// the answer to the first request whose method is `after`. Only the first:
/// a client that resubscribes must not get the push again, or the write
/// races the test dropping it.
fn serve(
    stream: UnixStream,
    seen: mpsc::Sender<Seen>,
    after: &'static str,
    push: Vec<Value>,
    hang_up_after_push: bool,
) {
    let mut writer = or_panic(stream.try_clone(), "clone");
    let mut pushed = false;
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        let request: Value = or_panic(serde_json::from_str(&line), "request json");
        let method = request["method"].as_str().unwrap_or_default().to_string();
        let result = if method == "initialize" {
            json!({"daemon_version": "9.9.9", "protocol_version": PROTOCOL_VERSION})
        } else {
            json!({})
        };
        let _ = seen.send(request.clone());
        let answer = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
        or_panic(writeln!(writer, "{answer}"), "answer");
        if method == after && !pushed {
            pushed = true;
            for line in &push {
                or_panic(writeln!(writer, "{line}"), "push");
            }
            if hang_up_after_push {
                return;
            }
        }
    }
}

fn frame_event(terminal: &str, seq: u64) -> Value {
    json!({"jsonrpc": "2.0", "method": "event", "params": {
        "topic": format!("terminal:{terminal}"),
        "body": {"kind": "terminal", "data": {"seq": seq, "t": 0, "bytes_b64": ""}}}})
}

fn listener(tmp: &TempDir) -> (UnixListener, std::path::PathBuf) {
    let socket = tmp.path().join("d.sock");
    (or_panic(UnixListener::bind(&socket), "bind"), socket)
}

fn topic(text: &str) -> Topic {
    or_panic(serde_json::from_value(json!(text)), "topic")
}

fn method_of(seen: &Seen) -> &str {
    seen["method"].as_str().unwrap_or_default()
}

fn subscribes(rx: &Receiver<Seen>, count: usize) -> Vec<Seen> {
    let mut found = Vec::new();
    while found.len() < count {
        let request = or_panic(rx.recv_timeout(WAIT), "request");
        if method_of(&request) == "subscribe" {
            found.push(request);
        }
    }
    found
}

#[test]
fn reconnect_resubscribes_from_the_cursor() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let (listener, socket) = listener(&tmp);
    let (seen_tx, seen_rx) = mpsc::channel();
    let terminal = "11111111-1111-1111-1111-111111111111";
    let server = thread::spawn({
        let seen_tx = seen_tx.clone();
        move || {
            let (first, _) = or_panic(listener.accept(), "accept 1");
            serve(
                first,
                seen_tx.clone(),
                "subscribe",
                vec![frame_event(terminal, 5)],
                true,
            );
            let (second, _) = or_panic(listener.accept(), "accept 2");
            serve(second, seen_tx, "never", vec![], false);
        }
    });
    let mut client = or_panic(Client::connect_to(&socket, "test"), "connect");
    or_panic(
        client.subscribe(vec![topic("asks"), topic(&format!("terminal:{terminal}"))]),
        "subscribe",
    );
    let event = or_panic(client.next_event(WAIT), "frame");
    assert!(matches!(
        event,
        Some(Event {
            body: EventBody::Terminal(_),
            ..
        })
    ));
    assert!(client.next_event(WAIT).is_err(), "the break is reported");
    while seen_rx.try_recv().is_ok() {}

    or_panic(client.reconnect(), "reconnect");

    let first = or_panic(seen_rx.recv_timeout(WAIT), "initialize again");
    assert_eq!(method_of(&first), "initialize");
    let again = subscribes(&seen_rx, 2);
    assert_eq!(again[0]["params"], json!({"topics": ["asks"]}));
    assert_eq!(
        again[1]["params"],
        json!({"topics": [format!("terminal:{terminal}")], "since": 5})
    );
    drop(client);
    or_panic(server.join().map_err(|_| "server panicked"), "server");
}

#[test]
fn calls_skip_notifications_that_arrive_first() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let (listener, socket) = listener(&tmp);
    let (seen_tx, _seen_rx) = mpsc::channel();
    let terminal = "22222222-2222-2222-2222-222222222222";
    let server = thread::spawn(move || {
        let (stream, _) = or_panic(listener.accept(), "accept");
        let mut writer = or_panic(stream.try_clone(), "clone");
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            let request: Value = or_panic(serde_json::from_str(&line), "request json");
            let _ = seen_tx.send(request.clone());
            if request["method"] == "patch.list" {
                or_panic(writeln!(writer, "{}", frame_event(terminal, 1)), "push");
            }
            let result = if request["method"] == "initialize" {
                json!({"daemon_version": "9.9.9", "protocol_version": PROTOCOL_VERSION})
            } else {
                json!({"patches": []})
            };
            let answer = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
            or_panic(writeln!(writer, "{answer}"), "answer");
        }
    });
    let mut client = or_panic(Client::connect_to(&socket, "test"), "connect");

    let list: Value = or_panic(client.call(Method::PatchList), "call");

    assert_eq!(list, json!({"patches": []}));
    let event = or_panic(client.next_event(WAIT), "queued event");
    assert!(event.is_some(), "the notification was queued, not lost");
    assert!(or_panic(client.next_event(Duration::from_millis(20)), "quiet").is_none());
    drop(client);
    or_panic(server.join().map_err(|_| "server panicked"), "server");
}

#[test]
fn reconnect_fails_while_nothing_listens_then_succeeds() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let (listener, socket) = listener(&tmp);
    let (seen_tx, seen_rx) = mpsc::channel();
    let first_server = thread::spawn({
        let seen_tx = seen_tx.clone();
        move || {
            let (first, _) = or_panic(listener.accept(), "accept 1");
            serve(first, seen_tx, "subscribe", vec![], true);
        }
    });
    let mut client = or_panic(Client::connect_to(&socket, "test"), "connect");
    or_panic(
        client.subscribe(vec![topic("patches"), topic("asks")]),
        "subscribe",
    );
    or_panic(first_server.join().map_err(|_| "server panicked"), "server");
    assert!(client.next_event(WAIT).is_err(), "the break is reported");

    assert!(client.reconnect().is_err(), "nobody listens");
    assert!(client.reconnect().is_err(), "still nobody");

    or_panic(std::fs::remove_file(&socket), "remove the stale socket");
    let listener = or_panic(UnixListener::bind(&socket), "bind again");
    while seen_rx.try_recv().is_ok() {}
    let second_server = thread::spawn(move || {
        let (second, _) = or_panic(listener.accept(), "accept 2");
        serve(second, seen_tx, "never", vec![], false);
    });
    or_panic(client.reconnect(), "reconnect once the daemon is back");

    let again = subscribes(&seen_rx, 1);
    assert_eq!(again[0]["params"], json!({"topics": ["patches", "asks"]}));
    drop(client);
    or_panic(
        second_server.join().map_err(|_| "server panicked"),
        "server",
    );
}

#[test]
fn a_terminal_without_frames_resubscribes_from_the_start() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let (listener, socket) = listener(&tmp);
    let (seen_tx, seen_rx) = mpsc::channel();
    let terminal = "33333333-3333-3333-3333-333333333333";
    let server = thread::spawn({
        let seen_tx = seen_tx.clone();
        move || {
            let (first, _) = or_panic(listener.accept(), "accept 1");
            serve(first, seen_tx.clone(), "subscribe", vec![], true);
            let (second, _) = or_panic(listener.accept(), "accept 2");
            serve(second, seen_tx, "never", vec![], false);
        }
    });
    let mut client = or_panic(Client::connect_to(&socket, "test"), "connect");
    or_panic(
        client.subscribe(vec![topic(&format!("terminal:{terminal}"))]),
        "subscribe",
    );
    assert!(client.next_event(WAIT).is_err(), "the break is reported");
    while seen_rx.try_recv().is_ok() {}

    or_panic(client.reconnect(), "reconnect");

    let again = subscribes(&seen_rx, 1);
    assert_eq!(
        again[0]["params"],
        json!({"topics": [format!("terminal:{terminal}")]})
    );
    drop(client);
    or_panic(server.join().map_err(|_| "server panicked"), "server");
}

#[test]
fn an_error_answer_fails_only_its_call() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let (listener, socket) = listener(&tmp);
    let server = thread::spawn(move || {
        let (stream, _) = or_panic(listener.accept(), "accept");
        let mut writer = or_panic(stream.try_clone(), "clone");
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            let request: Value = or_panic(serde_json::from_str(&line), "request json");
            let answer = match request["method"].as_str() {
                Some("initialize") => json!({"jsonrpc": "2.0", "id": request["id"],
                    "result": {"daemon_version": "9.9.9", "protocol_version": PROTOCOL_VERSION}}),
                Some("patch.list") => json!({"jsonrpc": "2.0", "id": request["id"],
                    "error": {"code": -32000, "message": "no such thing"}}),
                _ => json!({"jsonrpc": "2.0", "id": request["id"], "result": {}}),
            };
            or_panic(writeln!(writer, "{answer}"), "answer");
        }
    });
    let mut client = or_panic(Client::connect_to(&socket, "test"), "connect");

    let failed = client.call::<Value>(Method::PatchList);
    let next = client.subscribe(vec![topic("asks")]);

    assert!(
        matches!(&failed, Err(pb_client::CallError::Rpc(error)) if error.message == "no such thing"),
        "{failed:?}"
    );
    assert!(next.is_ok(), "the connection still works: {next:?}");
    drop(client);
    or_panic(server.join().map_err(|_| "server panicked"), "server");
}

/// The daemon's id-less notice that `topic` fell behind and was dropped.
fn dropped(topic: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": null, "error": {
        "code": pb_proto::code::RESUBSCRIBE,
        "message": format!("`{topic}` fell behind; subscribe again"),
        "data": {"name": "resubscribe", "topic": topic}}})
}

#[test]
fn a_dropped_terminal_is_subscribed_again_from_its_cursor() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let (listener, socket) = listener(&tmp);
    let (seen_tx, seen_rx) = mpsc::channel();
    let terminal = "11111111-1111-1111-1111-111111111111";
    let text = format!("terminal:{terminal}");
    let server = thread::spawn({
        let text = text.clone();
        move || {
            let (stream, _) = or_panic(listener.accept(), "accept");
            serve(
                stream,
                seen_tx,
                "subscribe",
                vec![frame_event(terminal, 7), dropped(&text)],
                false,
            );
        }
    });
    let mut client = or_panic(Client::connect_to(&socket, "test"), "connect");
    or_panic(client.subscribe(vec![topic(&text)]), "subscribe");
    let event = or_panic(client.next_event(WAIT), "frame");
    assert!(event.is_some(), "the frame comes first");

    let after = client.next_event(Duration::from_millis(500));

    assert!(after.is_ok(), "a dropped topic is not a broken connection");
    let again = subscribes(&seen_rx, 2);
    assert_eq!(
        again[1]["params"],
        json!({"topics": [text], "since": 7}),
        "subscribed again from the last frame"
    );
    drop(client);
    or_panic(server.join().map_err(|_| "server panicked"), "server");
}

#[test]
fn a_drop_heard_during_a_call_does_not_fail_the_call() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let (listener, socket) = listener(&tmp);
    let (seen_tx, seen_rx) = mpsc::channel();
    let terminal = "11111111-1111-1111-1111-111111111111";
    let text = format!("terminal:{terminal}");
    let server = thread::spawn({
        let text = text.clone();
        move || {
            let (stream, _) = or_panic(listener.accept(), "accept");
            serve(stream, seen_tx, "subscribe", vec![dropped(&text)], false);
        }
    });
    let mut client = or_panic(Client::connect_to(&socket, "test"), "connect");
    or_panic(client.subscribe(vec![topic(&text)]), "subscribe");

    let called = client.call::<Value>(Method::PatchList);

    assert!(
        called.is_ok(),
        "the drop is not the call's answer: {called:?}"
    );
    let _ = or_panic(client.next_event(Duration::from_millis(500)), "next");
    let again = subscribes(&seen_rx, 2);
    assert_eq!(
        again[1]["params"],
        json!({"topics": [text]}),
        "from the start: no frame came"
    );
    drop(client);
    or_panic(server.join().map_err(|_| "server panicked"), "server");
}

// #402: unsubscribe.

fn requests(rx: &Receiver<Seen>, method: &str) -> Vec<Seen> {
    rx.try_iter()
        .filter(|seen| method_of(seen) == method)
        .collect()
}

#[test]
fn reconnect_skips_unsubscribed_topics() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let (listener, socket) = listener(&tmp);
    let (seen_tx, seen_rx) = mpsc::channel();
    let terminal = "11111111-1111-1111-1111-111111111111";
    let text = format!("terminal:{terminal}");
    let server = thread::spawn({
        let seen_tx = seen_tx.clone();
        move || {
            let (first, _) = or_panic(listener.accept(), "accept 1");
            serve(first, seen_tx.clone(), "unsubscribe", vec![], true);
            let (second, _) = or_panic(listener.accept(), "accept 2");
            serve(second, seen_tx, "never", vec![], false);
        }
    });
    let mut client = or_panic(Client::connect_to(&socket, "test"), "connect");
    or_panic(
        client.subscribe(vec![topic("asks"), topic(&text)]),
        "subscribe",
    );

    or_panic(client.unsubscribe(vec![topic(&text)]), "unsubscribe");

    let sent = requests(&seen_rx, "unsubscribe");
    assert_eq!(sent[0]["params"], json!({"topics": [text]}));
    assert!(client.next_event(WAIT).is_err(), "the break is reported");
    while seen_rx.try_recv().is_ok() {}
    or_panic(client.reconnect(), "reconnect");
    let again = subscribes(&seen_rx, 1);
    assert_eq!(again[0]["params"], json!({"topics": ["asks"]}));
    drop(client);
    or_panic(server.join().map_err(|_| "server panicked"), "server");
}

/// Answers like `serve`, but around the first `method` call pushes `before`
/// ahead of its answer and `after` behind it.
fn serve_around(
    stream: UnixStream,
    seen: mpsc::Sender<Seen>,
    method: &'static str,
    before: Vec<Value>,
    after: Vec<Value>,
) {
    let mut writer = or_panic(stream.try_clone(), "clone");
    let mut pushed = false;
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        let request: Value = or_panic(serde_json::from_str(&line), "request json");
        let called = request["method"].as_str().unwrap_or_default().to_string();
        let result = if called == "initialize" {
            json!({"daemon_version": "9.9.9", "protocol_version": PROTOCOL_VERSION})
        } else {
            json!({})
        };
        let _ = seen.send(request.clone());
        let first = called == method && !pushed;
        if first {
            for line in &before {
                or_panic(writeln!(writer, "{line}"), "push before");
            }
        }
        let answer = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
        or_panic(writeln!(writer, "{answer}"), "answer");
        if first {
            pushed = true;
            for line in &after {
                or_panic(writeln!(writer, "{line}"), "push after");
            }
        }
    }
}

/// Reads events until one comes; the drop notices on the way yield none.
fn first_event(client: &mut Client) -> Event {
    for _ in 0..10 {
        if let Some(event) = or_panic(client.next_event(WAIT), "next event") {
            return event;
        }
    }
    panic!("no event came")
}

#[test]
fn a_terminal_subscribed_again_replays_from_the_start() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let (listener, socket) = listener(&tmp);
    let (seen_tx, seen_rx) = mpsc::channel();
    let terminal = "11111111-1111-1111-1111-111111111111";
    let text = format!("terminal:{terminal}");
    let server = thread::spawn({
        let seen_tx = seen_tx.clone();
        move || {
            let (first, _) = or_panic(listener.accept(), "accept 1");
            let first_seen = seen_tx.clone();
            let old = thread::spawn(move || {
                serve(
                    first,
                    first_seen,
                    "subscribe",
                    vec![frame_event(terminal, 5)],
                    false,
                );
            });
            let (second, _) = or_panic(listener.accept(), "accept 2");
            serve(second, seen_tx, "never", vec![], false);
            or_panic(old.join().map_err(|_| "old server panicked"), "old");
        }
    });
    let mut client = or_panic(Client::connect_to(&socket, "test"), "connect");
    or_panic(client.subscribe(vec![topic(&text)]), "subscribe");
    let frame = or_panic(client.next_event(WAIT), "frame");
    assert!(frame.is_some(), "frame 5 came");
    or_panic(client.unsubscribe(vec![topic(&text)]), "unsubscribe");
    or_panic(client.subscribe(vec![topic(&text)]), "subscribe again");
    while seen_rx.try_recv().is_ok() {}

    or_panic(client.reconnect(), "reconnect");

    let again = subscribes(&seen_rx, 1);
    assert_eq!(
        again[0]["params"],
        json!({"topics": [text]}),
        "no cursor from before the unsubscribe"
    );
    drop(client);
    or_panic(server.join().map_err(|_| "server panicked"), "server");
}

#[test]
fn a_drop_notice_for_an_unsubscribed_topic_is_ignored() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let (listener, socket) = listener(&tmp);
    let (seen_tx, seen_rx) = mpsc::channel();
    let terminal = "11111111-1111-1111-1111-111111111111";
    let other = "22222222-2222-2222-2222-222222222222";
    let text = format!("terminal:{terminal}");
    let server = thread::spawn({
        let text = text.clone();
        move || {
            let (stream, _) = or_panic(listener.accept(), "accept");
            serve(
                stream,
                seen_tx,
                "unsubscribe",
                vec![dropped(&text), frame_event(other, 1)],
                false,
            );
        }
    });
    let mut client = or_panic(Client::connect_to(&socket, "test"), "connect");
    or_panic(
        client.subscribe(vec![topic(&text), topic(&format!("terminal:{other}"))]),
        "subscribe",
    );
    or_panic(client.unsubscribe(vec![topic(&text)]), "unsubscribe");

    let marker = first_event(&mut client);

    assert_eq!(marker.topic.to_string(), format!("terminal:{other}"));
    let sent = requests(&seen_rx, "subscribe");
    assert_eq!(sent.len(), 1, "no second subscribe: {sent:?}");
    drop(client);
    or_panic(server.join().map_err(|_| "server panicked"), "server");
}

#[test]
fn nothing_heard_of_a_topic_during_its_unsubscribe_comes_after() {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let (listener, socket) = listener(&tmp);
    let (seen_tx, seen_rx) = mpsc::channel();
    let terminal = "11111111-1111-1111-1111-111111111111";
    let other = "22222222-2222-2222-2222-222222222222";
    let text = format!("terminal:{terminal}");
    let server = thread::spawn({
        let text = text.clone();
        move || {
            let (stream, _) = or_panic(listener.accept(), "accept");
            serve_around(
                stream,
                seen_tx,
                "unsubscribe",
                vec![frame_event(terminal, 3), dropped(&text)],
                vec![frame_event(other, 1)],
            );
        }
    });
    let mut client = or_panic(Client::connect_to(&socket, "test"), "connect");
    or_panic(
        client.subscribe(vec![topic(&text), topic(&format!("terminal:{other}"))]),
        "subscribe",
    );
    or_panic(client.unsubscribe(vec![topic(&text)]), "unsubscribe");
    or_panic(client.subscribe(vec![topic(&text)]), "subscribe again");

    let next = first_event(&mut client);

    assert_eq!(
        next.topic.to_string(),
        format!("terminal:{other}"),
        "the frame queued during the unsubscribe is gone"
    );
    let sent = requests(&seen_rx, "subscribe");
    assert_eq!(
        sent.len(),
        2,
        "the stale drop notice subscribes nothing: {sent:?}"
    );
    drop(client);
    or_panic(server.join().map_err(|_| "server panicked"), "server");
}

/// Answers the first request on one connection with `answer`, then holds it open.
fn answering(listener: UnixListener, mut answer: Value) {
    thread::spawn(move || {
        let (stream, _) = or_panic(listener.accept(), "accept");
        let mut reader = BufReader::new(or_panic(stream.try_clone(), "clone"));
        let mut line = String::new();
        or_panic(reader.read_line(&mut line), "read");
        let request: Value = or_panic(serde_json::from_str(&line), "request json");
        answer["jsonrpc"] = json!("2.0");
        answer["id"] = request["id"].clone();
        let mut writer = stream;
        or_panic(writeln!(writer, "{answer}"), "answer");
        let _ = reader.read_line(&mut line);
    });
}

/// Why a client is refused by a daemon that answers `initialize` with `answer`.
fn refusal(answer: Value) -> ConnectError {
    let tmp = or_panic(TempDir::new_in("/tmp"), "temp dir");
    let (listener, socket) = listener(&tmp);
    answering(listener, answer);
    match Client::connect_to(&socket, "test") {
        Ok(_) => panic!("the daemon is accepted"),
        Err(error) => error,
    }
}

#[test]
fn a_daemon_on_an_older_protocol_is_refused() {
    let error =
        refusal(json!({"result": {"daemon_version": "9.9.9", "protocol_version": "0.4.0"}}));

    let message = error.to_string();
    assert!(message.contains("0.4.0"), "{message:?}");
    assert!(
        message.contains(&PROTOCOL_VERSION.to_string()),
        "{message:?}"
    );
    assert!(message.contains("patchbay daemon restart"), "{message:?}");
}

/// What a real older daemon does: it refuses the client's version itself.
#[test]
fn an_older_daemons_own_refusal_says_to_restart_it() {
    let error = refusal(json!({"error": {
        "code": -32004, "message": "daemon speaks protocol 0.4.0",
        "data": {"name": "version_mismatch", "daemon": "0.4.0", "client": PROTOCOL_VERSION}}}));

    let message = error.to_string();
    assert!(message.contains("0.4.0"), "{message:?}");
    assert!(message.contains("patchbay daemon restart"), "{message:?}");
}

/// Restarting a newer daemon would not help: this client is the old one.
#[test]
fn a_newer_daemons_refusal_keeps_its_own_message() {
    let version = PROTOCOL_VERSION.to_string();
    let major = or_panic(version.split('.').next().ok_or("empty"), "major");
    let newer = format!("{major}.9999.0");
    let error = refusal(json!({"error": {
        "code": -32004, "message": "the newer daemon's own words",
        "data": {"name": "version_mismatch", "daemon": newer, "client": PROTOCOL_VERSION}}}));

    let message = error.to_string();
    assert!(
        message.contains("the newer daemon's own words"),
        "{message:?}"
    );
    assert!(!message.contains("daemon restart"), "{message:?}");
}
