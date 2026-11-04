//! A worker says hello with its run token and never spawns a daemon.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::thread;

use pb_client::Client;
use serde_json::{Value, json};
use tempfile::TempDir;

#[test]
fn connect_to_as_worker_sends_the_token_in_initialize() {
    let tmp = TempDir::new_in("/tmp").expect("temp dir");
    let socket = tmp.path().join("d.sock");
    let listener = UnixListener::bind(&socket).expect("bind");
    let daemon = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut writer = stream.try_clone().expect("clone");
        let mut text = String::new();
        BufReader::new(stream).read_line(&mut text).expect("read");
        let request: Value = serde_json::from_str(&text).expect("json");
        let answer = json!({"jsonrpc": "2.0", "id": request["id"], "result":
            {"daemon_version": "0.0.1", "protocol_version": request["params"]["protocol_version"]}});
        writeln!(writer, "{answer}").expect("answer");
        request
    });

    let client = Client::connect_to_as_worker(&socket, "patchbay-hook", "run-token-1");

    assert!(client.is_ok());
    let request = daemon.join().expect("daemon thread");
    assert_eq!(request["params"]["token"], "run-token-1");
    assert_eq!(request["params"]["client"], "patchbay-hook");
}
