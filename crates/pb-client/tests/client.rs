//! `Client` against a fake daemon on a temp socket: it reads each request
//! line, answers by id, and pushes what the test scripts.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use pb_client::Client;
use pb_proto::{Event, EventBody, Method, Topic};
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
/// the answer to the request whose method is `after`.
fn serve(
    stream: UnixStream,
    seen: mpsc::Sender<Seen>,
    after: &'static str,
    push: Vec<Value>,
    hang_up_after_push: bool,
) {
    let mut writer = or_panic(stream.try_clone(), "clone");
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        let request: Value = or_panic(serde_json::from_str(&line), "request json");
        let method = request["method"].as_str().unwrap_or_default().to_string();
        let result = if method == "initialize" {
            json!({"daemon_version": "9.9.9", "protocol_version": "0.2.0"})
        } else {
            json!({})
        };
        let _ = seen.send(request.clone());
        let answer = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
        or_panic(writeln!(writer, "{answer}"), "answer");
        if method == after {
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
                json!({"daemon_version": "9.9.9", "protocol_version": "0.2.0"})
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
