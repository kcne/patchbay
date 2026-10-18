//! One client's connection: JSON-RPC lines in, a line out for each.

use pb_proto::{
    AskList, Empty, ErrorResponse, InitializeResult, Line, Method, PROTOCOL_VERSION, PatchList,
    PatchStarted, Request, RequestId, Response, RpcError, check_version, code,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};

use super::asks::{Answer, via};
use super::registry::Inbox;

/// Answers the client's lines until it hangs up. While it makes and sends
/// an answer it holds `busy`, so a stopping daemon sends it before it exits.
pub(super) async fn serve(
    stream: UnixStream,
    inbox: mpsc::UnboundedSender<Inbox>,
    busy: mpsc::WeakSender<()>,
) {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    // Who `initialize` said is calling; it decides the `via` of the answers.
    let mut client = None;
    while let Ok(Some(text)) = lines.next_line().await {
        let _busy = busy.upgrade();
        let Some(mut answer) = answer(&text, &inbox, &mut client).await else {
            continue;
        };
        answer.push('\n');
        if write.write_all(answer.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// The line to send back for one line received; none for a line that
/// wants no answer.
async fn answer(
    text: &str,
    inbox: &mpsc::UnboundedSender<Inbox>,
    client: &mut Option<String>,
) -> Option<String> {
    let line = match pb_proto::from_line(text) {
        Ok(Line::Request(request)) => match call(request.clone(), inbox, client).await {
            Ok(result) => Line::Response(result),
            Err(error) => Line::Error(ErrorResponse {
                id: Some(request.id),
                error,
            }),
        },
        Ok(_) => return None,
        Err(error) => Line::Error(ErrorResponse {
            id: request_id(text),
            error: error.rpc_error(),
        }),
    };
    pb_proto::to_line(&line).ok()
}

async fn call(
    request: Request,
    inbox: &mpsc::UnboundedSender<Inbox>,
    client: &mut Option<String>,
) -> Result<Response, RpcError> {
    let Request { id, method } = request;
    match method {
        Method::Initialize(params) => {
            check_version(&params.protocol_version)?;
            *client = Some(params.client);
            Response::new(
                id,
                &InitializeResult {
                    daemon_version: env!("CARGO_PKG_VERSION").to_string(),
                    protocol_version: PROTOCOL_VERSION,
                },
            )
            .map_err(|_| internal())
        }
        Method::PatchList => {
            let (send, receive) = oneshot::channel();
            inbox.send(Inbox::List(send)).map_err(|_| internal())?;
            let patches = receive.await.map_err(|_| internal())?;
            Response::new(id, &PatchList { patches }).map_err(|_| internal())
        }
        Method::PatchStart(params) => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::Start(params, send))
                .map_err(|_| internal())?;
            let patch = receive.await.map_err(|_| internal())??;
            Response::new(id, &PatchStarted { patch }).map_err(|_| internal())
        }
        Method::AskList => {
            let (send, receive) = oneshot::channel();
            inbox.send(Inbox::AskList(send)).map_err(|_| internal())?;
            let asks = receive.await.map_err(|_| internal())?;
            Response::new(id, &AskList { asks }).map_err(|_| internal())
        }
        Method::AskAnswer(params) => {
            let (send, receive) = oneshot::channel();
            let answer = Answer {
                params,
                via: via(client.as_deref()),
            };
            inbox
                .send(Inbox::Answer(answer, send))
                .map_err(|_| internal())?;
            receive.await.map_err(|_| internal())??;
            Response::new(id, &Empty {}).map_err(|_| internal())
        }
        Method::PatchPause { patch } => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::Pause(patch, send))
                .map_err(|_| internal())?;
            let summary = receive.await.map_err(|_| internal())??;
            Response::new(id, &summary).map_err(|_| internal())
        }
        Method::PatchResume { patch } => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::Resume(patch, send))
                .map_err(|_| internal())?;
            let summary = receive.await.map_err(|_| internal())??;
            Response::new(id, &summary).map_err(|_| internal())
        }
        other => Err(RpcError {
            code: code::METHOD_NOT_FOUND,
            message: format!("`{}` isn't served yet", method_name(&other)),
            data: None,
        }),
    }
}

fn internal() -> RpcError {
    RpcError {
        code: code::INTERNAL_ERROR,
        message: "the daemon is shutting down".to_string(),
        data: None,
    }
}

fn method_name(method: &Method) -> String {
    serde_json::to_value(method)
        .ok()
        .and_then(|value| value["method"].as_str().map(str::to_string))
        .unwrap_or_default()
}

/// The `id` of a line that couldn't be read as a request, so the error can answer it.
fn request_id(text: &str) -> Option<RequestId> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    serde_json::from_value(value.get("id")?.clone()).ok()
}
