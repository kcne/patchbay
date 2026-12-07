//! The mock served in-process, spoken to with plain HTTP/1.1 over TCP.

use mock_anthropic::{Report, Script, serve, serve_telling};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

/// Two turns: a tool use whose result must say `written`, then an end.
fn script() -> Script {
    parse(json!({
        "model": "sonnet",
        "turns": [
            {
                "content": [
                    {"type": "text", "text": "Writing."},
                    {"type": "tool_use", "id": "toolu_1", "name": "Write",
                     "input": {"file_path": "a.txt", "content": "a"}}
                ],
                "expect_result": "written"
            },
            {"content": [{"type": "text", "text": "Done."}]}
        ]
    }))
}

fn parse(script: Value) -> Script {
    match serde_json::from_value(script) {
        Ok(script) => script,
        Err(error) => panic!("script: {error}"),
    }
}

struct Mock {
    address: String,
    stop: oneshot::Sender<()>,
    served: JoinHandle<Report>,
}

impl Mock {
    async fn start(script: Script) -> Self {
        let listener = ok(TcpListener::bind("127.0.0.1:0").await);
        let address = ok(listener.local_addr()).to_string();
        let (stop, stopped) = oneshot::channel::<()>();
        let served = tokio::spawn(serve(listener, script, async {
            let _ = stopped.await;
        }));
        Self {
            address,
            stop,
            served,
        }
    }

    async fn connect(&self) -> Client {
        Client {
            stream: BufReader::new(ok(TcpStream::connect(&self.address).await)),
        }
    }

    async fn report(self) -> Report {
        let _ = self.stop.send(());
        ok(self.served.await)
    }
}

struct Client {
    stream: BufReader<TcpStream>,
}

impl Client {
    /// Sends `bytes` as they are and reads one response: its status and body.
    async fn send(&mut self, bytes: &[u8]) -> (u16, String) {
        ok(self.stream.write_all(bytes).await);
        let mut line = String::new();
        ok(self.stream.read_line(&mut line).await);
        let status = ok(line.split_whitespace().nth(1).unwrap_or_default().parse());
        let mut length = 0;
        loop {
            line.clear();
            ok(self.stream.read_line(&mut line).await);
            let header = line.trim_end().to_ascii_lowercase();
            if header.is_empty() {
                break;
            }
            if let Some(value) = header.strip_prefix("content-length:") {
                length = ok(value.trim().parse());
            }
        }
        let mut body = vec![0; length];
        ok(self.stream.read_exact(&mut body).await);
        (status, ok(String::from_utf8(body)))
    }

    async fn post(&mut self, path: &str, body: &Value) -> (u16, String) {
        let body = body.to_string();
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: mock\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        self.send(request.as_bytes()).await
    }
}

fn ok<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{error}"),
    }
}

fn opening() -> Value {
    json!({
        "model": "claude-sonnet-5-5",
        "stream": true,
        "tools": [{"name": "Write"}],
        "messages": [{"role": "user", "content": "write a.txt"}]
    })
}

/// The request after the script's first turn, its tool having said `result`.
fn after_the_tool(result: &str) -> Value {
    json!({
        "model": "claude-sonnet-5-5",
        "stream": true,
        "tools": [{"name": "Write"}],
        "messages": [
            {"role": "user", "content": "write a.txt"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1",
                "name": "Write", "input": {}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1",
                "content": [{"type": "text", "text": result}]}]},
            // Claude Code 2.1.296 may follow the results with its own message.
            {"role": "system", "content": "a reminder"}
        ]
    })
}

/// The `data:` of each server-sent event, with the event's name checked.
fn events(body: &str) -> Vec<Value> {
    body.split("\n\n")
        .filter(|event| !event.is_empty())
        .map(|event| {
            let (name, data) = event.split_once('\n').unwrap_or_default();
            let data: Value = ok(serde_json::from_str(data.trim_start_matches("data: ")));
            assert_eq!(name.trim_start_matches("event: "), data["type"], "{event}");
            data
        })
        .collect()
}

#[tokio::test]
async fn mock_serves_a_scripted_conversation_in_order() {
    let mock = Mock::start(script()).await;
    let mut client = mock.connect().await;

    let (first_status, first) = client.post("/v1/messages?beta=true", &opening()).await;
    let (second_status, second) = client
        .post("/v1/messages?beta=true", &after_the_tool("File written"))
        .await;

    assert_eq!((first_status, second_status), (200, 200), "{first}{second}");
    let first = events(&first);
    let kinds: Vec<&str> = first.iter().filter_map(|e| e["type"].as_str()).collect();
    assert_eq!(
        kinds,
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop",
        ]
    );
    assert_eq!(first[2]["delta"]["text"], "Writing.");
    assert_eq!(first[4]["content_block"]["name"], "Write");
    assert_eq!(
        first[5]["delta"]["partial_json"],
        r#"{"file_path":"a.txt","content":"a"}"#
    );
    assert_eq!(first[7]["delta"]["stop_reason"], "tool_use");
    let second = events(&second);
    assert_eq!(second[2]["delta"]["text"], "Done.");
    assert_eq!(second[4]["delta"]["stop_reason"], "end_turn");
    let report = mock.report().await;
    assert_eq!((report.served, report.refused), (2, Vec::new()));
}

#[tokio::test]
async fn mock_refuses_an_unexpected_tool_result() {
    let mock = Mock::start(script()).await;
    let mut client = mock.connect().await;
    client.post("/v1/messages", &opening()).await;

    let (status, body) = client
        .post("/v1/messages", &after_the_tool("permission denied"))
        .await;

    assert_eq!(status, 400, "{body}");
    let body: Value = ok(serde_json::from_str(&body));
    assert_eq!(body["type"], "error");
    let report = mock.report().await;
    assert_eq!(report.served, 1);
    assert_eq!(report.refused.len(), 1, "{report:?}");
    assert!(
        report.refused[0].contains("permission denied") && report.refused[0].contains("written"),
        "{report:?}"
    );
}

#[tokio::test]
async fn mock_refuses_a_missing_or_failed_tool_result() {
    let mock = Mock::start(script()).await;
    let mut client = mock.connect().await;
    client.post("/v1/messages", &opening()).await;
    let mut failed = after_the_tool("written");
    failed["messages"][2]["content"][0]["is_error"] = json!(true);

    let (missing, _) = client.post("/v1/messages", &opening()).await;
    let (errored, _) = client.post("/v1/messages", &failed).await;

    assert_eq!((missing, errored), (400, 400));
    assert_eq!(mock.report().await.refused.len(), 2);
}

#[tokio::test]
async fn mock_fails_loudly_on_an_unexpected_request() {
    let mock = Mock::start(parse(json!({
        "model": "sonnet",
        "turns": [{"content": [{"type": "text", "text": "Done."}]}]
    })))
    .await;
    let mut client = mock.connect().await;
    client.post("/v1/messages", &opening()).await;

    let (unscripted, _) = client.post("/v1/complete", &json!({})).await;
    let (past_the_end, _) = client.post("/v1/messages", &opening()).await;

    assert_eq!((unscripted, past_the_end), (404, 400));
    let report = mock.report().await;
    assert_eq!(report.refused.len(), 2, "{report:?}");
    assert!(report.refused[0].contains("/v1/complete"), "{report:?}");
}

#[tokio::test]
async fn mock_records_an_unreadable_request_as_refused() {
    let mock = Mock::start(script()).await;
    let mut client = mock.connect().await;

    let (status, _) = client
        .send(b"POST /v1/messages HTTP/1.1\r\nContent-Length: many\r\n\r\n")
        .await;

    assert_eq!(status, 400);
    let report = mock.report().await;
    assert_eq!(report.refused.len(), 1, "{report:?}");
}

#[tokio::test]
async fn mock_tells_a_refusal_while_it_still_serves() {
    let listener = ok(TcpListener::bind("127.0.0.1:0").await);
    let address = ok(listener.local_addr());
    let (stop, stopped) = oneshot::channel::<()>();
    let (told, mut refusals) = watch::channel(Vec::new());
    let served = tokio::spawn(serve_telling(
        listener,
        script(),
        async {
            let _ = stopped.await;
        },
        told,
    ));
    let mut client = Client {
        stream: BufReader::new(ok(TcpStream::connect(address).await)),
    };

    client.post("/v1/complete", &json!({})).await;

    ok(refusals.wait_for(|refused| !refused.is_empty()).await);
    let refused = refusals.borrow().clone();
    assert!(refused[0].contains("/v1/complete"), "{refused:?}");
    let _ = stop.send(());
    assert_eq!(ok(served.await).refused, refused);
}

#[tokio::test]
async fn mock_refuses_a_body_too_big_to_read() {
    let mock = Mock::start(script()).await;
    let (mut whole, mut chunked) = (mock.connect().await, mock.connect().await);

    let (whole_status, _) = whole
        .send(b"POST /v1/messages HTTP/1.1\r\nContent-Length: 99999999999999\r\n\r\n")
        .await;
    // Each chunk is small enough alone; together they are not.
    let (chunked_status, _) = chunked
        .send(
            b"POST /v1/messages HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n\
              3\r\nabc\r\n4000000\r\n",
        )
        .await;

    assert_eq!((whole_status, chunked_status), (400, 400));
    let report = mock.report().await;
    assert_eq!(report.refused.len(), 2, "{report:?}");
}

#[test]
fn mock_bin_fails_when_the_script_is_not_finished() {
    use std::io::BufRead;
    use std::process::{Command, Stdio};
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/headless.json");
    let mut mock = ok(Command::new(env!("CARGO_BIN_EXE_mock-anthropic"))
        .arg("--script")
        .arg(&script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn());
    // The address is told once the mock listens for signals.
    let mut address = String::new();
    let stdout = mock.stdout.take();
    ok(std::io::BufReader::new(ok(stdout.ok_or("no stdout"))).read_line(&mut address));

    let killed = ok(Command::new("kill")
        .args(["-TERM", &mock.id().to_string()])
        .status());
    let done = ok(mock.wait_with_output());

    assert!(killed.success());
    assert!(!done.status.success(), "{done:?}");
    let stderr = ok(String::from_utf8(done.stderr));
    assert!(stderr.contains("served 0 of"), "{stderr}");
}

#[tokio::test]
async fn mock_answers_side_calls_without_using_a_turn() {
    let mock = Mock::start(script()).await;
    let mut client = mock.connect().await;
    let mut summary = opening();
    summary["model"] = json!("claude-haiku-5-5");
    summary["stream"] = json!(false);
    // A terminal's session title is asked of the step's own model, with no tools.
    let mut title = opening();
    title["tools"] = json!([]);

    let (count_status, count) = client
        .post("/v1/messages/count_tokens?beta=true", &opening())
        .await;
    let (summary_status, summary) = client.post("/v1/messages", &summary).await;
    let (title_status, _) = client.post("/v1/messages", &title).await;
    let (turn_status, turn) = client.post("/v1/messages", &opening()).await;

    assert_eq!(
        (count_status, summary_status, title_status, turn_status),
        (200, 200, 200, 200)
    );
    assert!(count.contains("input_tokens"), "{count}");
    // Not streamed unless asked: one JSON message.
    let summary: Value = ok(serde_json::from_str(&summary));
    assert_eq!(summary["type"], "message");
    assert!(turn.contains("Writing."), "{turn}");
    let report = mock.report().await;
    assert_eq!(
        (report.served, report.side_calls.len()),
        (1, 3),
        "{report:?}"
    );
}

#[tokio::test]
async fn mock_reads_a_chunked_request_body() {
    let mock = Mock::start(script()).await;
    let mut client = mock.connect().await;
    let body = opening().to_string();
    let (head, tail) = body.split_at(10);
    let request = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: mock\r\nTransfer-Encoding: chunked\r\n\r\n\
         {:x}\r\n{head}\r\n{:x};ext=1\r\n{tail}\r\n0\r\nX-Trailer: 1\r\n\r\n",
        head.len(),
        tail.len()
    );

    let (status, reply) = client.send(request.as_bytes()).await;
    // The whole body was read, so the next request starts where it should.
    let (next, _) = client
        .post("/v1/messages", &after_the_tool("written"))
        .await;

    assert_eq!((status, next), (200, 200), "{reply}");
}

#[tokio::test]
async fn mock_keeps_the_connection_alive_between_requests() {
    let mock = Mock::start(script()).await;
    let mut client = mock.connect().await;
    let mut other = mock.connect().await;

    let (first, _) = client.post("/v1/messages", &opening()).await;
    let (aside, _) = other.post("/v1/messages/count_tokens", &opening()).await;
    let (second, _) = client
        .post("/v1/messages", &after_the_tool("written"))
        .await;

    assert_eq!((first, aside, second), (200, 200, 200));
}

#[test]
fn the_e2e_scripts_parse() {
    let scripts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts");

    for name in ["headless.json", "three-steps.json"] {
        let script = Script::load(&scripts.join(name));

        assert!(script.is_ok(), "{name}: {script:?}");
    }
}
