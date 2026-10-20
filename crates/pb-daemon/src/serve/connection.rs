//! One client's connection: JSON-RPC lines in, a line out for each.

use std::collections::HashMap;
use std::future::pending;

use pb_core::PatchId;
use pb_proto::{
    AskList, AskView, Empty, ErrorResponse, Event, EventBody, InitializeResult, Line, Method,
    Notification, PROTOCOL_VERSION, PatchList, PatchStarted, PatchSummary, PatchView, Request,
    RequestId, Response, RpcError, Subscribe, Topic, check_version, code,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot, watch};

use super::asks::{Answer, via};
use super::registry::{ConnectionId, Inbox, Subscriber};

/// What one connection keeps between lines.
struct Session {
    id: ConnectionId,
    /// Who `initialize` said is calling; it decides the `via` of the answers.
    client: Option<String>,
    subscriptions: Subscriptions,
}

/// The snapshots the registry pushes to this connection. Each holds only
/// the latest: a reader that falls behind skips the ones in between.
#[derive(Default)]
struct Subscriptions {
    patches: Option<watch::Receiver<Option<Vec<PatchSummary>>>>,
    asks: Option<watch::Receiver<Option<Vec<AskView>>>>,
    /// The views of every `patch:<id>` topic, with the ones already sent.
    patch: Option<watch::Receiver<HashMap<PatchId, PatchView>>>,
    sent: HashMap<PatchId, PatchView>,
}

impl Subscriptions {
    /// The next topic to change; never ready while there is none.
    async fn next(&mut self) -> Event {
        loop {
            if let Some(event) = self.unsent_view() {
                return event;
            }
            tokio::select! {
                patches = changed(&mut self.patches) => return Event {
                    topic: Topic::Patches,
                    body: EventBody::Patches(patches),
                },
                asks = changed(&mut self.asks) => return Event {
                    topic: Topic::Asks,
                    body: EventBody::Asks(asks),
                },
                () = views_changed(&mut self.patch) => {}
            }
        }
    }

    /// A `patch:<id>` view the registry pushed that this connection has not been sent.
    fn unsent_view(&mut self) -> Option<Event> {
        let views = self.patch.as_mut()?.borrow_and_update().clone();
        self.sent.retain(|patch, _| views.contains_key(patch));
        let (patch, view) = views
            .into_iter()
            .find(|(patch, view)| self.sent.get(patch) != Some(view))?;
        self.sent.insert(patch, view.clone());
        Some(Event {
            topic: Topic::Patch(patch),
            body: EventBody::Patch(Box::new(view)),
        })
    }
}

/// Returns when the registry pushed a view; never ready while there is no
/// subscription. A subscription whose registry is gone is dropped.
async fn views_changed(subscription: &mut Option<watch::Receiver<HashMap<PatchId, PatchView>>>) {
    if let Some(receiver) = subscription
        && receiver.changed().await.is_ok()
    {
        return;
    }
    *subscription = None;
    pending().await
}

/// The next snapshot `subscription` gets. A subscription whose registry is gone is dropped.
async fn changed<T: Clone>(subscription: &mut Option<watch::Receiver<Option<T>>>) -> T {
    loop {
        let Some(receiver) = subscription else {
            return pending().await;
        };
        if receiver.changed().await.is_err() {
            *subscription = None;
            continue;
        }
        // Empty only before the registry's first push, which `changed` waits for.
        if let Some(snapshot) = receiver.borrow_and_update().clone() {
            return snapshot;
        }
    }
}

/// Answers the client's lines and pushes its subscriptions until it hangs
/// up. While it makes and sends an answer it holds `busy`, so a stopping
/// daemon sends it before it exits.
pub(super) async fn serve(
    stream: UnixStream,
    inbox: mpsc::UnboundedSender<Inbox>,
    busy: mpsc::WeakSender<()>,
) {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let mut session = Session {
        id: ConnectionId::next(),
        client: None,
        subscriptions: Subscriptions::default(),
    };
    loop {
        // Held until the answer is written, not just made.
        let mut _busy = None;
        // One writer for answers and events, so a line is never cut in two.
        let mut text = tokio::select! {
            line = lines.next_line() => {
                let Ok(Some(text)) = line else { return };
                _busy = busy.upgrade();
                let Some(answer) = answer(&text, &inbox, &mut session).await else {
                    continue;
                };
                answer
            }
            event = session.subscriptions.next() => {
                match pb_proto::to_line(&Line::Notification(Notification::Event(event))) {
                    Ok(text) => text,
                    Err(_) => continue,
                }
            }
        };
        text.push('\n');
        if write.write_all(text.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// The line to send back for one line received; none for a line that
/// wants no answer.
async fn answer(
    text: &str,
    inbox: &mpsc::UnboundedSender<Inbox>,
    session: &mut Session,
) -> Option<String> {
    let line = match pb_proto::from_line(text) {
        Ok(Line::Request(request)) => match call(request.clone(), inbox, session).await {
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
    session: &mut Session,
) -> Result<Response, RpcError> {
    let Request { id, method } = request;
    match method {
        Method::Initialize(params) => {
            check_version(&params.protocol_version)?;
            session.client = Some(params.client);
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
        Method::PatchGet { patch } => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::Get(patch, send))
                .map_err(|_| internal())?;
            let view = receive.await.map_err(|_| internal())??;
            Response::new(id, &view).map_err(|_| internal())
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
                via: via(session.client.as_deref()),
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
        Method::Subscribe(params) => {
            subscribe(params, inbox, session).await?;
            Response::new(id, &Empty {}).map_err(|_| internal())
        }
        other => Err(RpcError {
            code: code::METHOD_NOT_FOUND,
            message: format!("`{}` isn't served yet", method_name(&other)),
            data: None,
        }),
    }
}

/// Subscribes to every topic or none: a topic that isn't served refuses the request.
async fn subscribe(
    params: Subscribe,
    inbox: &mpsc::UnboundedSender<Inbox>,
    session: &mut Session,
) -> Result<(), RpcError> {
    if let Some(topic) = params
        .topics
        .iter()
        .find(|topic| matches!(topic, Topic::Terminal(_)))
    {
        return Err(RpcError {
            code: code::INVALID_PARAMS,
            message: format!("`{topic}` isn't served yet (#251)"),
            data: None,
        });
    }
    // The receivers join the session only once the registry accepts every
    // topic: a refused subscribe leaves the topics the connection had.
    let mut subscriber = Subscriber::default();
    let mut patches = None;
    let mut asks = None;
    for topic in &params.topics {
        match topic {
            Topic::Patches => {
                let (send, receive) = watch::channel(None);
                subscriber.patches = Some(send);
                patches = Some(receive);
            }
            Topic::Asks => {
                let (send, receive) = watch::channel(None);
                subscriber.asks = Some(send);
                asks = Some(receive);
            }
            Topic::Patch(patch) => {
                subscriber.patch_ids.insert(*patch);
            }
            _ => {}
        }
    }
    let views = if !subscriber.patch_ids.is_empty() && session.subscriptions.patch.is_none() {
        let (send, receive) = watch::channel(HashMap::new());
        subscriber.patch_views = Some(send);
        Some(receive)
    } else {
        None
    };
    let (send, receive) = oneshot::channel();
    inbox
        .send(Inbox::Subscribe(session.id, subscriber, send))
        .map_err(|_| internal())?;
    receive.await.map_err(|_| internal())??;
    if patches.is_some() {
        session.subscriptions.patches = patches;
    }
    if asks.is_some() {
        session.subscriptions.asks = asks;
    }
    if views.is_some() {
        session.subscriptions.patch = views;
    }
    // A topic subscribed again sends a fresh snapshot.
    for topic in &params.topics {
        if let Topic::Patch(patch) = topic {
            session.subscriptions.sent.remove(patch);
        }
    }
    Ok(())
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
