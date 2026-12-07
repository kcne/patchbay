//! Scripted Anthropic Messages API for end-to-end tests.
//!
//! The mock gives a [`Script`]'s turns in order, one for each `POST
//! /v1/messages` that is an agent's (the script's model, with tools), after
//! checking the tool results the request carries. Anything it doesn't expect is
//! refused loudly.
//!
//! What Claude Code 2.1.296 sends, headless and in a terminal, with
//! `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` and `DISABLE_TELEMETRY=1`: only
//! `POST /v1/messages?beta=true`, with a `Content-Length`, one per assistant
//! turn. Messages of role `system` may follow the tool results. A terminal also
//! asks the same model, with no tools, for a session title. That, token counts
//! and requests for another model get a fixed reply and use up no turn.

use std::future::Future;
use std::io;

use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;

mod http;
mod messages;
mod script;

pub use script::{Block, Script, Turn};

use crate::http::{Request, Response};

/// What a served script came to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// How many of the script's turns were given.
    pub served: usize,
    /// The requests answered without using up a turn.
    pub side_calls: Vec<String>,
    /// Why each refused request was refused.
    pub refused: Vec<String>,
}

/// What a connection read, a request or why it couldn't, and where the
/// response goes.
type Call = (io::Result<Request>, oneshot::Sender<Response>);

/// Serves `script` on `listener` until `stop` resolves. Each side call and
/// refusal is also written to stderr as it happens.
pub async fn serve(
    listener: TcpListener,
    script: Script,
    stop: impl Future<Output = ()>,
) -> Report {
    serve_telling(listener, script, stop, watch::channel(Vec::new()).0).await
}

/// [`serve`], also telling `refusals` the refusals so far each time one
/// happens, so a caller waiting on something else can stop at the first
/// instead of at its deadline.
pub async fn serve_telling(
    listener: TcpListener,
    script: Script,
    stop: impl Future<Output = ()>,
    refusals: watch::Sender<Vec<String>>,
) -> Report {
    let mut report = Report::default();
    // Connections only read and write: this loop alone owns the script's place.
    let (calls, mut received) = mpsc::channel::<Call>(16);
    let mut connections = JoinSet::new();
    let mut stop = std::pin::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    connections.spawn(connection(stream, calls.clone()));
                }
                Err(error) => refuse(&mut report, format!("accept: {error}")),
            },
            Some((request, reply)) = received.recv() => {
                let response = match request {
                    Ok(request) => answer(&script, &mut report, &request),
                    Err(error) => refused(&mut report, 400, format!("unreadable request: {error}")),
                };
                let _ = reply.send(response);
            }
        }
        if report.refused.len() > refusals.borrow().len() {
            refusals.send_replace(report.refused.clone());
        }
    }
    report
}

/// Answers one connection's requests until the client closes it, or sends one
/// that can't be read: where the next would start is then unknown.
async fn connection(stream: TcpStream, calls: mpsc::Sender<Call>) {
    let mut stream = BufReader::new(stream);
    loop {
        let Some(request) = http::read_request(&mut stream).await.transpose() else {
            return;
        };
        let readable = request.is_ok();
        let (reply, response) = oneshot::channel();
        if calls.send((request, reply)).await.is_err() {
            return;
        }
        let Ok(response) = response.await else {
            return;
        };
        if http::write_response(&mut stream, &response).await.is_err() || !readable {
            return;
        }
    }
}

fn answer(script: &Script, report: &mut Report, request: &Request) -> Response {
    let what = format!("{} {}", request.method, request.path);
    let path = (request.method.as_str(), request.path.as_str());
    match path {
        ("POST", "/v1/messages/count_tokens") => {
            side_call(report, what);
            json_response(200, &json!({"input_tokens": 1}))
        }
        ("POST", "/v1/messages") => match serde_json::from_slice(&request.body) {
            Ok(body) => message(script, report, &body),
            Err(error) => refused(report, 400, format!("{what}: not JSON: {error}")),
        },
        _ => refused(report, 404, format!("unscripted request: {what}")),
    }
}

/// `POST /v1/messages`: the script's next turn, or a fixed reply to a request
/// that isn't an agent's.
fn message(script: &Script, report: &mut Report, request: &Value) -> Response {
    let model = request["model"].as_str().unwrap_or_default();
    let tools = request["tools"].as_array().map_or(0, Vec::len);
    if !model.contains(&script.model) || tools == 0 {
        side_call(
            report,
            format!("POST /v1/messages for {model:?}, {tools} tools"),
        );
        let ok = [Block::Text {
            text: "ok".to_string(),
        }];
        return assistant("msg_side", model, &ok, request);
    }
    let at = report.served;
    let Some(turn) = script.turns.get(at) else {
        let why = format!("a request after the script's {at} turns");
        return refused(report, 400, why);
    };
    let previous = at.checked_sub(1).and_then(|last| script.turns.get(last));
    if let Err(why) = messages::check_results(previous, request) {
        return refused(report, 400, format!("turn {}: {why}", at + 1));
    }
    report.served += 1;
    assistant(&format!("msg_{}", at + 1), model, &turn.content, request)
}

fn assistant(id: &str, model: &str, content: &[Block], request: &Value) -> Response {
    if request["stream"] == true {
        Response {
            status: 200,
            content_type: "text/event-stream",
            body: messages::event_stream(id, model, content),
        }
    } else {
        json_response(200, &messages::message(id, model, content))
    }
}

fn side_call(report: &mut Report, what: String) {
    eprintln!("mock-anthropic: side call: {what}");
    report.side_calls.push(what);
}

fn refuse(report: &mut Report, why: String) {
    eprintln!("mock-anthropic: REFUSED: {why}");
    report.refused.push(why);
}

/// The API's error shape, which Claude Code shows and doesn't retry.
fn refused(report: &mut Report, status: u16, why: String) -> Response {
    let body = json!({
        "type": "error",
        "error": {"type": "invalid_request_error", "message": format!("mock-anthropic: {why}")},
    });
    refuse(report, why);
    json_response(status, &body)
}

fn json_response(status: u16, body: &Value) -> Response {
    Response {
        status,
        content_type: "application/json",
        body: body.to_string(),
    }
}
