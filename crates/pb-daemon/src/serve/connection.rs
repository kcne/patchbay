//! One client's connection: JSON-RPC lines in, a line out for each.

use std::collections::{HashMap, VecDeque};
use std::future::{pending, poll_fn};
use std::task::Poll;

use pb_core::{By, PatchId, RunKey, TerminalId, Via};
use pb_proto::{
    AnswerAction, AskList, AskView, Empty, ErrorData, ErrorResponse, Event, EventBody, Frame,
    Handoff, InitializeResult, Line, Method, Notification, PROTOCOL_VERSION, PatchList,
    PatchStarted, PatchSummary, PatchView, Request, RequestId, Response, RpcError, RunHookResult,
    Subscribe, Topic, Unsubscribe, check_version, code,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot, watch};

use super::asks::{Answer, Proceeding, refused, via};
use super::conductor;
use super::main_conductor::MainCommand;
use super::opening;
use super::registry::{ConnectionId, Inbox, Subscriber};
use super::tokens::{Caller, unknown_run};
use crate::hooks::RunToken;
use crate::recording::{Followed, Following, RecordingError, Recordings};

/// What one connection keeps between lines.
struct Session {
    id: ConnectionId,
    /// Who `initialize` said is calling; it decides the `via` of the answers.
    client: Option<String>,
    /// The terminal's token, when `initialize` said this is a run's worker.
    token: Option<RunToken>,
    /// The patch whose Conductor this connection is, when the token was one's.
    conductor: Option<PatchId>,
    /// The token was the main Conductor's.
    main_conductor: bool,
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
    /// The `terminal:<id>` topics: unlike the snapshots, every frame is sent.
    terminals: HashMap<TerminalId, Terminal>,
    /// The terminal whose live frame was sent last: the others go first next.
    last_live: Option<TerminalId>,
}

/// One followed terminal: the frames it missed, then its live ones while its run goes on.
struct Terminal {
    missed: VecDeque<Frame>,
    live: Option<Following>,
}

/// What a connection is sent on its own: an event, or the end of a subscription.
enum Pushed {
    Event(Event),
    /// A terminal subscriber that fell behind and was dropped.
    Dropped(Topic),
}

impl Subscriptions {
    /// The next topic to change; never ready while there is none.
    async fn next(&mut self) -> Pushed {
        loop {
            if let Some(event) = self.unsent_view().or_else(|| self.missed_frame()) {
                return Pushed::Event(event);
            }
            tokio::select! {
                patches = changed(&mut self.patches) => return Pushed::Event(Event {
                    topic: Topic::Patches,
                    body: EventBody::Patches(patches),
                }),
                asks = changed(&mut self.asks) => return Pushed::Event(Event {
                    topic: Topic::Asks,
                    body: EventBody::Asks(asks),
                }),
                () = views_changed(&mut self.patch) => {}
                pushed = live_frame(&mut self.terminals, &mut self.last_live) => return pushed,
            }
        }
    }

    /// The next frame a terminal missed, read from its recording.
    fn missed_frame(&mut self) -> Option<Event> {
        self.terminals.iter_mut().find_map(|(terminal, followed)| {
            let frame = followed.missed.pop_front()?;
            Some(frame_event(*terminal, frame))
        })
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

fn frame_event(terminal: TerminalId, frame: Frame) -> Event {
    Event {
        topic: Topic::Terminal(terminal),
        body: EventBody::Terminal(frame),
    }
}

/// The next live frame of any followed terminal, starting after `last`, so
/// a busy one can't keep the others waiting; never ready while none has one
/// coming. A terminal whose run ended is left quiet; one whose buffer filled
/// is dropped and told to subscribe again.
async fn live_frame(
    terminals: &mut HashMap<TerminalId, Terminal>,
    last: &mut Option<TerminalId>,
) -> Pushed {
    poll_fn(|cx| {
        let mut order: Vec<TerminalId> = terminals.keys().copied().collect();
        let after = last
            .and_then(|last| order.iter().position(|terminal| *terminal == last))
            .map_or(0, |at| at + 1);
        order.rotate_left(after);
        let mut dropped = None;
        for terminal in order {
            let Some(followed) = terminals.get_mut(&terminal) else {
                continue;
            };
            let Some(live) = &mut followed.live else {
                continue;
            };
            match live.frames.poll_recv(cx) {
                Poll::Ready(Some(mut frame)) => {
                    *last = Some(terminal);
                    // It came after the subscribe, not from the file: a viewer may answer it.
                    frame.live = true;
                    return Poll::Ready(Pushed::Event(frame_event(terminal, frame)));
                }
                Poll::Ready(None) => {
                    if live.overflowed() {
                        dropped = Some(terminal);
                        break;
                    }
                    followed.live = None;
                }
                Poll::Pending => {}
            }
        }
        match dropped {
            Some(terminal) => {
                terminals.remove(&terminal);
                Poll::Ready(Pushed::Dropped(Topic::Terminal(terminal)))
            }
            None => Poll::Pending,
        }
    })
    .await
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
    recordings: Recordings,
) {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let mut session = Session {
        id: ConnectionId::next(),
        client: None,
        token: None,
        conductor: None,
        main_conductor: false,
        subscriptions: Subscriptions::default(),
    };
    // Lines that came in while a call was waiting.
    let mut backlog = std::collections::VecDeque::new();
    loop {
        // Held until the answer is written, not just made.
        let mut _busy = None;
        // One writer for answers and events, so a line is never cut in two.
        let mut text = tokio::select! {
            line = async {
                match backlog.pop_front() {
                    Some(text) => Ok(Some(text)),
                    None => lines.next_line().await,
                }
            } => {
                let Ok(Some(text)) = line else { return };
                _busy = busy.upgrade();
                // A call can wait a day (a permission hook); a client that
                // hangs up meanwhile drops the call, so its waiting end sees it.
                let pending = answer(&text, &inbox, &recordings, &mut session);
                tokio::pin!(pending);
                let answered = loop {
                    tokio::select! {
                        answered = &mut pending => break answered,
                        line = lines.next_line() => match line {
                            Ok(Some(text)) => backlog.push_back(text),
                            _ => return,
                        },
                    }
                };
                let Some(answer) = answered else {
                    continue;
                };
                answer
            }
            pushed = session.subscriptions.next() => {
                let line = match pushed {
                    Pushed::Event(event) => Line::Notification(Notification::Event(event)),
                    Pushed::Dropped(topic) => resubscribe(topic),
                };
                match pb_proto::to_line(&line) {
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

/// Tells a client its subscription to `topic` was dropped: it fell behind.
fn resubscribe(topic: Topic) -> Line {
    Line::Error(ErrorResponse {
        id: None,
        error: RpcError {
            code: code::RESUBSCRIBE,
            message: format!("`{topic}` fell behind; subscribe again"),
            data: Some(ErrorData::Resubscribe { topic }),
        },
    })
}

/// The line to send back for one line received; none for a line that
/// wants no answer.
async fn answer(
    text: &str,
    inbox: &mpsc::UnboundedSender<Inbox>,
    recordings: &Recordings,
    session: &mut Session,
) -> Option<String> {
    let line = match pb_proto::from_line(text) {
        Ok(Line::Request(request)) => {
            match call(request.clone(), (inbox, recordings), session).await {
                Ok(result) => Line::Response(result),
                Err(error) => Line::Error(ErrorResponse {
                    id: Some(request.id),
                    error,
                }),
            }
        }
        Ok(_) => return None,
        Err(error) => Line::Error(ErrorResponse {
            id: request_id(text),
            error: error.rpc_error(),
        }),
    };
    pb_proto::to_line(&line).ok()
}

impl Session {
    /// Who acts through this connection.
    fn by(&self) -> By {
        match self.conductor {
            Some(_) => By::Conductor,
            None => By::Person,
        }
    }

    /// The surface it acts through; a Conductor's is always MCP.
    fn via(&self) -> Via {
        match self.conductor {
            Some(_) => Via::Mcp,
            None => via(self.client.as_deref()),
        }
    }
}

/// Sends `patch` its next message and answers with the patch's row.
async fn proceed(
    inbox: &mpsc::UnboundedSender<Inbox>,
    id: RequestId,
    patch: PatchId,
    proceeding: Proceeding,
) -> Result<Response, RpcError> {
    let (send, receive) = oneshot::channel();
    inbox
        .send(Inbox::Proceed(patch, proceeding, send))
        .map_err(|_| internal())?;
    let summary = receive.await.map_err(|_| internal())??;
    summary_response(inbox, id, summary).await
}

/// The response carrying an actor's row, with what the registry knows of the
/// patch's remote.
async fn summary_response(
    inbox: &mpsc::UnboundedSender<Inbox>,
    id: RequestId,
    summary: PatchSummary,
) -> Result<Response, RpcError> {
    let (send, receive) = oneshot::channel();
    inbox
        .send(Inbox::Complete(Box::new(summary), send))
        .map_err(|_| internal())?;
    let summary = receive.await.map_err(|_| internal())?;
    Response::new(id, &summary).map_err(|_| internal())
}

async fn call(
    request: Request,
    (inbox, recordings): (&mpsc::UnboundedSender<Inbox>, &Recordings),
    session: &mut Session,
) -> Result<Response, RpcError> {
    let Request { id, method } = request;
    if let Some(own) = session.conductor {
        conductor::permit(&method, own)?;
    }
    if session.main_conductor {
        conductor::permit_main(&method)?;
    }
    match method {
        Method::Initialize(params) => {
            check_version(&params.protocol_version)?;
            if let Some(token) = params.token {
                let token = RunToken::new(token);
                let (send, receive) = oneshot::channel();
                inbox
                    .send(Inbox::Caller(token.clone(), send))
                    .map_err(|_| internal())?;
                match receive.await.map_err(|_| internal())? {
                    Some(Caller::Run) => {}
                    Some(Caller::Conductor(patch)) => session.conductor = Some(patch),
                    Some(Caller::MainConductor) => session.main_conductor = true,
                    None => return Err(unknown_run()),
                }
                session.token = Some(token);
            }
            session.client = Some(params.client);
            Response::new(
                id,
                &InitializeResult {
                    daemon_version: pb_proto::build().to_string(),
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
        Method::PatchHandoff { patch, run } => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::Handoff(patch, run.clone(), send))
                .map_err(|_| internal())?;
            let paths = receive.await.map_err(|_| internal())??;
            let text = read_handoff(&run, paths).await?;
            Response::new(id, &Handoff { text }).map_err(|_| internal())
        }
        Method::PatchDiff(params) => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::Diff(params, send))
                .map_err(|_| internal())?;
            let diff = receive.await.map_err(|_| internal())??;
            Response::new(id, &diff).map_err(|_| internal())
        }
        Method::WorkflowList { repo } => {
            let list = tokio::task::spawn_blocking(move || opening::workflows(&repo))
                .await
                .map_err(|_| internal())??;
            Response::new(id, &list).map_err(|_| internal())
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
                via: session.via(),
                by: session.by(),
                conductor: session.conductor,
            };
            inbox
                .send(Inbox::Answer(answer, send))
                .map_err(|_| internal())?;
            receive.await.map_err(|_| internal())??;
            Response::new(id, &Empty {}).map_err(|_| internal())
        }
        Method::PatchRename(params) => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::Rename(params, session.by(), send))
                .map_err(|_| internal())?;
            let summary = receive.await.map_err(|_| internal())??;
            summary_response(inbox, id, summary).await
        }
        Method::PatchInterrupt(params) => {
            let (send, receive) = oneshot::channel();
            let actor = (session.by(), session.via());
            inbox
                .send(Inbox::Interrupt(params, actor, send))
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
            summary_response(inbox, id, summary).await
        }
        Method::PatchClose(params) => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::Close(params, session.via(), send))
                .map_err(|_| internal())?;
            let summary = receive.await.map_err(|_| internal())??;
            summary_response(inbox, id, summary).await
        }
        Method::PatchContinue(params) => {
            let proceeding = Proceeding {
                action: AnswerAction::Continue,
                text: params.text,
                via: session.via(),
                by: session.by(),
            };
            proceed(inbox, id, params.patch, proceeding).await
        }
        Method::PatchFollowUp(params) => {
            let proceeding = Proceeding {
                action: AnswerAction::FollowUp {
                    workflow: params.workflow,
                },
                text: params.text,
                via: session.via(),
                by: session.by(),
            };
            proceed(inbox, id, params.patch, proceeding).await
        }
        Method::PatchReopen { patch } => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::Reopen(patch, send))
                .map_err(|_| internal())?;
            let summary = receive.await.map_err(|_| internal())??;
            summary_response(inbox, id, summary).await
        }
        Method::PatchForget { patch } => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::Forget(patch, send))
                .map_err(|_| internal())?;
            receive.await.map_err(|_| internal())??;
            Response::new(id, &Empty {}).map_err(|_| internal())
        }
        Method::PatchResume { patch } => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::Resume(patch, send))
                .map_err(|_| internal())?;
            let summary = receive.await.map_err(|_| internal())??;
            summary_response(inbox, id, summary).await
        }
        Method::RunHook(params) => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::Hook(session.token.clone(), params, send))
                .map_err(|_| internal())?;
            // A reply that never comes means the run's thread ended first:
            // nobody is left to refuse the stop.
            let result = receive.await.unwrap_or(Ok(RunHookResult::new(None)))?;
            Response::new(id, &result).map_err(|_| internal())
        }
        Method::TerminalInput(params) => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::TerminalInput(params, send))
                .map_err(|_| internal())?;
            let done = receive.await.map_err(|_| internal())??;
            Response::new(id, &done).map_err(|_| internal())
        }
        Method::TerminalResize(params) => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::TerminalResize(params, send))
                .map_err(|_| internal())?;
            let done = receive.await.map_err(|_| internal())??;
            Response::new(id, &done).map_err(|_| internal())
        }
        Method::TerminalOpen(params) => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::TerminalOpen(params, send))
                .map_err(|_| internal())?;
            let opened = receive.await.map_err(|_| internal())??;
            Response::new(id, &opened).map_err(|_| internal())
        }
        Method::TerminalClose(params) => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::TerminalClose(params, send))
                .map_err(|_| internal())?;
            let done = receive.await.map_err(|_| internal())??;
            Response::new(id, &done).map_err(|_| internal())
        }
        Method::ConductorOpen => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::MainConductor(MainCommand::Open(send)))
                .map_err(|_| internal())?;
            let opened = receive.await.map_err(|_| internal())??;
            Response::new(id, &opened).map_err(|_| internal())
        }
        Method::ConductorClose => {
            let (send, receive) = oneshot::channel();
            inbox
                .send(Inbox::MainConductor(MainCommand::Close(send)))
                .map_err(|_| internal())?;
            let done = receive.await.map_err(|_| internal())??;
            Response::new(id, &done).map_err(|_| internal())
        }
        Method::Subscribe(params) => {
            subscribe(params, (inbox, recordings), session).await?;
            Response::new(id, &Empty {}).map_err(|_| internal())
        }
        Method::Unsubscribe(params) => {
            unsubscribe(params, inbox, session).await?;
            Response::new(id, &Empty {}).map_err(|_| internal())
        }
        other => Err(RpcError {
            code: code::METHOD_NOT_FOUND,
            message: format!("`{}` isn't served yet", method_name(&other)),
            data: None,
        }),
    }
}

/// The text of the first of `paths` that exists. Read here, off the
/// registry's task and on a blocking thread.
async fn read_handoff(run: &RunKey, paths: Vec<std::path::PathBuf>) -> Result<String, RpcError> {
    let run = run.clone();
    tokio::task::spawn_blocking(move || read_first(&run, &paths))
        .await
        .map_err(|_| internal())?
}

/// The text of the first of `paths` that exists, if it is a plain file in
/// plain folders. A step can swap its handoff, a folder above it or its whole
/// workdir for a symlink once it is done; following one could serve a file
/// from outside the workdir, which `keep_handoffs` refuses to copy for the
/// same reason.
fn read_first(run: &RunKey, paths: &[std::path::PathBuf]) -> Result<String, RpcError> {
    let unreadable = |error: std::io::Error| RpcError {
        code: code::INTERNAL_ERROR,
        message: format!("run {run}'s handoff can't be read: {error}"),
        data: None,
    };
    for path in paths {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(unreadable(error)),
        };
        // The three folders up to the workdir: `<workdir>/.patchbay/handoffs`,
        // or `patches/<patch>/handoffs` in the kept copy. Higher ones
        // are the user's and may be symlinks (macOS `/tmp`).
        let in_plain_folders = path
            .ancestors()
            .skip(1)
            .take(3)
            .all(|folder| std::fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir()));
        if !meta.is_file() || !in_plain_folders {
            return Err(refused(format!("run {run}'s handoff isn't a plain file")));
        }
        return std::fs::read_to_string(path).map_err(unreadable);
    }
    Err(refused(format!("run {run}'s handoff file is gone")))
}

/// Subscribes to every topic or none: a topic that isn't served refuses the request.
async fn subscribe(
    params: Subscribe,
    (inbox, recordings): (&mpsc::UnboundedSender<Inbox>, &Recordings),
    session: &mut Session,
) -> Result<(), RpcError> {
    // What each terminal missed is read before anything is subscribed, so an
    // unknown one refuses the request whole.
    let mut terminals = Vec::new();
    for topic in &params.topics {
        if let Topic::Terminal(terminal) = topic {
            // A long recording is read off the connection's worker.
            let (recordings, terminal, since) =
                (recordings.clone(), *terminal, params.since.unwrap_or(0));
            let followed = tokio::task::spawn_blocking(move || recordings.follow(terminal, since))
                .await
                .map_err(|_| internal())?
                .map_err(recording_error)?;
            terminals.push((terminal, followed));
        }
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
    // A terminal subscribed again replaces its stream.
    for (terminal, Followed { missed, live }) in terminals {
        let missed = missed.into();
        session
            .subscriptions
            .terminals
            .insert(terminal, Terminal { missed, live });
    }
    // A topic subscribed again sends a fresh snapshot.
    for topic in &params.topics {
        if let Topic::Patch(patch) = topic {
            session.subscriptions.sent.remove(patch);
        }
    }
    Ok(())
}

/// Stops sending the topics: what is queued for them goes with them, so
/// nothing of theirs is written after the reply. A topic never subscribed is
/// left alone.
async fn unsubscribe(
    params: Unsubscribe,
    inbox: &mpsc::UnboundedSender<Inbox>,
    session: &mut Session,
) -> Result<(), RpcError> {
    let subscriptions = &mut session.subscriptions;
    for topic in &params.topics {
        match topic {
            Topic::Patches => subscriptions.patches = None,
            Topic::Asks => subscriptions.asks = None,
            Topic::Patch(patch) => {
                subscriptions.sent.remove(patch);
            }
            Topic::Terminal(terminal) => {
                subscriptions.terminals.remove(terminal);
            }
            _ => {}
        }
    }
    // The registry stops pushing, and its reply says the views of the topics
    // left are the ones in the connection's map.
    let (send, receive) = oneshot::channel();
    inbox
        .send(Inbox::Unsubscribe(session.id, params.topics, send))
        .map_err(|_| internal())?;
    receive.await.map_err(|_| internal())
}

/// A recording that can't be followed: no such terminal is the client's
/// mistake, a file that can't be read is not.
fn recording_error(error: RecordingError) -> RpcError {
    let code = match error {
        RecordingError::Unknown(_) => code::INVALID_PARAMS,
        _ => code::INTERNAL_ERROR,
    };
    RpcError {
        code,
        message: error.to_string(),
        data: None,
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

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;

    #[test]
    fn busy_terminals_on_one_connection_take_turns() {
        let data = tempfile::tempdir().unwrap();
        let recordings = Recordings::new(data.path());
        let mut subscriptions = Subscriptions::default();
        let mut writers = Vec::new();
        for _ in 0..3 {
            let terminal = TerminalId::from_uuid(uuid::Uuid::new_v4());
            let recording = recordings.begin(terminal, Timestamp::UNIX_EPOCH);
            let Followed { missed, live } = recordings.follow(terminal, 0).unwrap();
            let missed = missed.into();
            subscriptions
                .terminals
                .insert(terminal, Terminal { missed, live });
            for _ in 0..4 {
                recording.output(Timestamp::UNIX_EPOCH, b"x\n");
            }
            writers.push(recording);
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();

        let served: Vec<TerminalId> = runtime.block_on(async {
            let mut served = Vec::new();
            for _ in 0..12 {
                match subscriptions.next().await {
                    Pushed::Event(Event {
                        topic: Topic::Terminal(terminal),
                        ..
                    }) => served.push(terminal),
                    _ => panic!("not a terminal's frame"),
                }
            }
            served
        });

        assert!(
            served
                .windows(3)
                .all(|three| three[0] != three[1] && three[1] != three[2] && three[0] != three[2]),
            "{served:?}"
        );
    }
}
