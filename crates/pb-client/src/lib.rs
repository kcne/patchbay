//! The connection to `patchbayd`: its socket, spawning it when nothing
//! listens, `initialize`, calls, pushed events, and resubscribing after a break.

mod socket;

pub use socket::data_dir;

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use pb_proto::{
    ErrorData, ErrorResponse, Event, EventBody, InitializeParams, InitializeResult, Line, Method,
    Notification, PROTOCOL_VERSION, ProtocolVersion, Request, RequestId, RpcError, Subscribe,
    Topic, Unsubscribe,
};
use serde::de::DeserializeOwned;

/// How long a daemon gets to answer `initialize`. Only the handshake is
/// limited: a later call takes as long as it takes.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// `HANDSHAKE`, or `PATCHBAY_HANDSHAKE_MS` (tests).
fn handshake() -> Duration {
    std::env::var("PATCHBAY_HANDSHAKE_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(HANDSHAKE)
}

/// Why a call didn't give its result.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The daemon refused or failed it.
    #[error("{}", .0.message)]
    Rpc(RpcError),
    /// The connection or a line on it broke.
    #[error("{0}")]
    Broken(String),
}

/// Why the daemon couldn't be reached.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("neither PATCHBAY_HOME nor HOME is set")]
    NoHome,
    #[error("couldn't reach {socket}: {source}")]
    Unreachable {
        socket: String,
        source: std::io::Error,
    },
    #[error("couldn't start {daemon}: {source}")]
    Spawn {
        daemon: String,
        source: std::io::Error,
    },
    #[error("the daemon didn't answer within {secs} s; see {log}")]
    Silent { secs: u64, log: String },
    #[error("the daemon at {socket} didn't answer `initialize` within {secs} s")]
    NoAnswer { socket: String, secs: u64 },
    #[error("couldn't use the socket: {0}")]
    Socket(std::io::Error),
    #[error("{0}")]
    Hello(#[from] CallError),
    /// The daemon still running is from before an upgrade, or of another major.
    #[error(
        "the daemon speaks protocol {daemon}, this client {client}; \
         restart it with `patchbay daemon restart`"
    )]
    OtherProtocol {
        daemon: ProtocolVersion,
        client: ProtocolVersion,
    },
}

/// Where a client reaches its daemon, again after a break.
enum Place {
    /// The default socket, spawning the daemon when nothing listens.
    Default,
    /// This socket, never spawning.
    Socket(PathBuf),
}

/// What the reader thread heard.
enum Heard {
    Line(Line),
    Broke(String),
}

/// One socket: a writer, and the lines a reader thread reads off it.
struct Connection {
    writer: UnixStream,
    heard: Receiver<Heard>,
    next: i64,
    /// Events that arrived while a call waited for its answer.
    queued: VecDeque<Event>,
    /// Topics the daemon dropped for falling behind while a call waited.
    dropped: VecDeque<Topic>,
}

impl Connection {
    fn open(stream: UnixStream) -> Result<Self, ConnectError> {
        let reader = stream.try_clone().map_err(ConnectError::Socket)?;
        let (tx, heard) = mpsc::channel();
        thread::spawn(move || listen(reader, &tx));
        Ok(Self {
            writer: stream,
            heard,
            next: 1,
            queued: VecDeque::new(),
            dropped: VecDeque::new(),
        })
    }

    fn call<T: DeserializeOwned>(&mut self, method: Method) -> Result<T, CallError> {
        let id = self.send(method)?;
        loop {
            if let Some(result) = self.answer(&id, None)? {
                return Ok(result);
            }
        }
    }

    /// `call` that gives up after `limit`: Ok(None) when no answer came.
    fn call_within<T: DeserializeOwned>(
        &mut self,
        method: Method,
        limit: Duration,
    ) -> Result<Option<T>, CallError> {
        let id = self.send(method)?;
        self.answer(&id, Some(Instant::now() + limit))
    }

    /// Writes the request; its id.
    fn send(&mut self, method: Method) -> Result<RequestId, CallError> {
        let id = RequestId::Number(self.next);
        self.next += 1;
        let line = pb_proto::to_line(&Line::Request(Request {
            id: id.clone(),
            method,
        }))
        .map_err(|error| broken("couldn't write the request", &error))?;
        writeln!(self.writer, "{line}").map_err(|error| broken("couldn't send", &error))?;
        Ok(id)
    }

    /// Reads until the answer to `id`; Ok(None) once `deadline` passes.
    fn answer<T: DeserializeOwned>(
        &mut self,
        id: &RequestId,
        deadline: Option<Instant>,
    ) -> Result<Option<T>, CallError> {
        loop {
            let heard = match deadline {
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    match self.heard.recv_timeout(left) {
                        Err(RecvTimeoutError::Timeout) => return Ok(None),
                        heard => heard.ok(),
                    }
                }
                None => self.heard.recv().ok(),
            };
            match heard {
                Some(Heard::Line(Line::Error(error))) if dropped_topic(&error).is_some() => {
                    self.dropped.extend(dropped_topic(&error));
                }
                Some(Heard::Line(Line::Response(response))) if response.id == *id => {
                    return response
                        .result_as()
                        .map(Some)
                        .map_err(|error| broken("the daemon's answer didn't fit", &error));
                }
                Some(Heard::Line(Line::Error(error)))
                    if error.id.as_ref().is_none_or(|got| got == id) =>
                {
                    return Err(CallError::Rpc(error.error));
                }
                Some(Heard::Line(Line::Notification(Notification::Event(event)))) => {
                    self.queued.push_back(event);
                }
                Some(Heard::Line(_)) => {}
                Some(Heard::Broke(message)) => return Err(CallError::Broken(message)),
                None => return Err(CallError::Broken("the daemon hung up".to_string())),
            }
        }
    }
}

impl Drop for Connection {
    /// Ends the reader thread, which is blocked reading the socket.
    fn drop(&mut self) {
        let _ = self.writer.shutdown(Shutdown::Both);
    }
}

fn broken(what: &str, error: &dyn std::fmt::Display) -> CallError {
    CallError::Broken(format!("{what}: {error}"))
}

fn listen(stream: UnixStream, tx: &mpsc::Sender<Heard>) {
    for text in BufReader::new(stream).lines() {
        let heard = match text {
            Ok(text) => match pb_proto::from_line(&text) {
                Ok(line) => Heard::Line(line),
                Err(error) => Heard::Broke(format!("couldn't read the daemon's line: {error}")),
            },
            Err(error) => Heard::Broke(format!("couldn't read from the daemon: {error}")),
        };
        let broke = matches!(heard, Heard::Broke(_));
        if tx.send(heard).is_err() || broke {
            return;
        }
    }
    let _ = tx.send(Heard::Broke("the daemon hung up".to_string()));
}

/// A connection to patchbayd: calls, notifications, resubscribe after a break.
pub struct Client {
    connection: Connection,
    place: Place,
    name: String,
    /// The run token a worker says hello with.
    token: Option<String>,
    hello: InitializeResult,
    /// What `subscribe` asked for, in order, to ask again after a break.
    topics: Vec<Topic>,
    /// The last frame each terminal topic delivered, by topic text.
    last_seq: HashMap<String, u64>,
}

impl Client {
    /// Reaches the daemon's socket, spawning `patchbayd serve --detach` when nothing listens; says hello as `name`.
    pub fn connect(name: &str) -> Result<Self, ConnectError> {
        Self::open(Place::Default, name, None)
    }

    /// Same at `socket`, never spawning (tests; later proxies, D48).
    pub fn connect_to(socket: &Path, name: &str) -> Result<Self, ConnectError> {
        Self::open(Place::Socket(socket.to_path_buf()), name, None)
    }

    /// Same at `socket`, never spawning, saying hello with a run token: a worker (D47).
    /// A worker's `call` waits as long as the daemon takes; it never reconnects by itself.
    pub fn connect_to_as_worker(
        socket: &Path,
        name: &str,
        token: &str,
    ) -> Result<Self, ConnectError> {
        Self::open(
            Place::Socket(socket.to_path_buf()),
            name,
            Some(token.to_string()),
        )
    }

    fn open(place: Place, name: &str, token: Option<String>) -> Result<Self, ConnectError> {
        Self::open_within(place, name, token, handshake())
    }

    /// `open` with `limit` on each `initialize`.
    fn open_within(
        place: Place,
        name: &str,
        token: Option<String>,
        limit: Duration,
    ) -> Result<Self, ConnectError> {
        let (connection, hello) = reach(&place, name, token.as_deref(), limit)?;
        Ok(Self {
            connection,
            place,
            name: name.to_string(),
            token,
            hello,
            topics: Vec::new(),
            last_seq: HashMap::new(),
        })
    }

    /// What `initialize` answered (daemon_version…).
    pub fn hello(&self) -> &InitializeResult {
        &self.hello
    }

    /// Sends `method` and reads its result; events that arrive first are kept for `next_event`.
    pub fn call<T: DeserializeOwned>(&mut self, method: Method) -> Result<T, CallError> {
        self.connection.call(method)
    }

    /// Subscribes and remembers the topics for `reconnect`.
    pub fn subscribe(&mut self, topics: Vec<Topic>) -> Result<(), CallError> {
        self.connection
            .call::<serde_json::Value>(Method::Subscribe(Subscribe {
                topics: topics.clone(),
                since: None,
            }))?;
        for topic in topics {
            if !self.topics.contains(&topic) {
                self.topics.push(topic);
            }
        }
        Ok(())
    }

    /// Unsubscribes and forgets the topics, so `reconnect` leaves them out.
    pub fn unsubscribe(&mut self, topics: Vec<Topic>) -> Result<(), CallError> {
        self.connection
            .call::<serde_json::Value>(Method::Unsubscribe(Unsubscribe {
                topics: topics.clone(),
            }))?;
        for topic in &topics {
            self.topics.retain(|held| held != topic);
            // Subscribing it again starts from the first frame.
            self.last_seq.remove(&topic.to_string());
        }
        // What came for them before the answer is no longer wanted, and a
        // stale drop notice must not subscribe one again.
        let connection = &mut self.connection;
        connection
            .queued
            .retain(|event| !topics.contains(&event.topic));
        connection.dropped.retain(|topic| !topics.contains(topic));
        Ok(())
    }

    /// The next `event` notification within `wait`; Ok(None) when none came.
    /// A topic the daemon dropped for falling behind is subscribed again, a
    /// terminal from its last frame.
    pub fn next_event(&mut self, wait: Duration) -> Result<Option<Event>, CallError> {
        while let Some(topic) = self.connection.dropped.pop_front() {
            self.subscribe_again(topic)?;
        }
        let event = match self.connection.queued.pop_front() {
            Some(event) => event,
            None => match self.connection.heard.recv_timeout(wait) {
                Ok(Heard::Line(Line::Notification(Notification::Event(event)))) => event,
                Ok(Heard::Line(Line::Error(error))) if dropped_topic(&error).is_some() => {
                    if let Some(topic) = dropped_topic(&error) {
                        self.subscribe_again(topic)?;
                    }
                    return Ok(None);
                }
                Ok(Heard::Line(_)) | Err(RecvTimeoutError::Timeout) => return Ok(None),
                Ok(Heard::Broke(message)) => return Err(CallError::Broken(message)),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(CallError::Broken("the daemon hung up".to_string()));
                }
            },
        };
        if let EventBody::Terminal(frame) = &event.body {
            self.last_seq.insert(event.topic.to_string(), frame.seq);
        }
        Ok(Some(event))
    }

    /// Subscribes `topic` again after the daemon dropped it; a terminal from its last frame.
    /// A topic the client has unsubscribed is not subscribed again.
    fn subscribe_again(&mut self, topic: Topic) -> Result<(), CallError> {
        if !self.topics.contains(&topic) {
            return Ok(());
        }
        let since = self.last_seq.get(&topic.to_string()).copied();
        self.connection
            .call::<serde_json::Value>(Method::Subscribe(Subscribe {
                topics: vec![topic],
                since,
            }))
            .map(drop)
    }

    /// Reaches the daemon again the same way, re-initializes, resubscribes:
    /// terminal topics one call each from their last seq.
    pub fn reconnect(&mut self) -> Result<(), ConnectError> {
        let (mut connection, hello) =
            reach(&self.place, &self.name, self.token.as_deref(), handshake())?;
        let (terminals, others): (Vec<&Topic>, Vec<&Topic>) = self
            .topics
            .iter()
            .partition(|topic| matches!(topic, Topic::Terminal(_)));
        if !others.is_empty() {
            connection.call::<serde_json::Value>(Method::Subscribe(Subscribe {
                topics: others.into_iter().cloned().collect(),
                since: None,
            }))?;
        }
        for topic in terminals {
            connection.call::<serde_json::Value>(Method::Subscribe(Subscribe {
                topics: vec![topic.clone()],
                since: self.last_seq.get(&topic.to_string()).copied(),
            }))?;
        }
        self.connection = connection;
        self.hello = hello;
        Ok(())
    }
}

/// The topic an id-less `RESUBSCRIBE` error says the daemon dropped.
fn dropped_topic(error: &ErrorResponse) -> Option<Topic> {
    match &error.error.data {
        Some(ErrorData::Resubscribe { topic }) if error.id.is_none() => Some(topic.clone()),
        _ => None,
    }
}

/// A connection at `place` that has said hello. A daemon silent for `limit`, or
/// one that drops the connection unanswered, is left and reached once more: a
/// stopping daemon can strand a connection that the next one never sees, or
/// close it as it exits.
fn reach(
    place: &Place,
    name: &str,
    token: Option<&str>,
    limit: Duration,
) -> Result<(Connection, InitializeResult), ConnectError> {
    let mut broke = None;
    for _ in 0..2 {
        let stream = match place {
            Place::Default => socket::reach()?,
            Place::Socket(path) => {
                UnixStream::connect(path).map_err(|source| ConnectError::Unreachable {
                    socket: path.display().to_string(),
                    source,
                })?
            }
        };
        let mut connection = Connection::open(stream)?;
        let hello = Method::Initialize(InitializeParams {
            client: name.to_string(),
            protocol_version: PROTOCOL_VERSION,
            token: token.map(str::to_string),
        });
        match connection.call_within::<InitializeResult>(hello, limit) {
            Ok(Some(hello)) => {
                serving(hello.protocol_version)?;
                return Ok((connection, hello));
            }
            Ok(None) => broke = None,
            Err(CallError::Broken(message)) => broke = Some(CallError::Broken(message)),
            Err(refused) => {
                // An older daemon refuses by itself, without saying what to do.
                if let CallError::Rpc(RpcError {
                    data: Some(ErrorData::VersionMismatch { daemon, .. }),
                    ..
                }) = &refused
                {
                    serving(*daemon)?;
                }
                return Err(refused.into());
            }
        }
    }
    if let Some(broke) = broke {
        return Err(broke.into());
    }
    let socket = match place {
        Place::Default => socket::path()?,
        Place::Socket(path) => path.clone(),
    };
    Err(ConnectError::NoAnswer {
        socket: socket.display().to_string(),
        secs: limit.as_secs(),
    })
}

/// Refuses a daemon that lacks something this client asks of it.
fn serving(daemon: ProtocolVersion) -> Result<(), ConnectError> {
    if daemon.serves(&PROTOCOL_VERSION) {
        return Ok(());
    }
    Err(ConnectError::OtherProtocol {
        daemon,
        client: PROTOCOL_VERSION,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;

    const LIMIT: Duration = Duration::from_millis(200);
    /// Bounds every wait of a test, so a hang fails it instead.
    const BOUND: Duration = Duration::from_secs(5);

    fn listener() -> (TempDir, UnixListener, PathBuf) {
        let tmp = TempDir::new_in("/tmp").expect("temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        (tmp, listener, socket)
    }

    /// Reads one request off `stream`; its id and method.
    fn request(stream: &UnixStream) -> (Value, String) {
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).expect("read");
        let request: Value = serde_json::from_str(&line).expect("json");
        let method = request["method"].as_str().expect("method").to_string();
        (request["id"].clone(), method)
    }

    fn answer(mut stream: &UnixStream, id: &Value, result: Value) {
        let answer = json!({"jsonrpc": "2.0", "id": id, "result": result});
        writeln!(stream, "{answer}").expect("answer");
    }

    fn hello() -> Value {
        json!({"daemon_version": "9.9.9", "protocol_version": PROTOCOL_VERSION})
    }

    /// Opens a client at `socket` on a thread, so a hang fails the test.
    fn open(socket: &Path) -> Receiver<Result<Client, ConnectError>> {
        let (tx, opened) = mpsc::channel();
        let place = Place::Socket(socket.to_path_buf());
        thread::spawn(move || drop(tx.send(Client::open_within(place, "test", None, LIMIT))));
        opened
    }

    #[test]
    fn initialize_to_a_daemon_that_never_answers_connects_again() {
        let (_tmp, listener, socket) = listener();
        let daemon = thread::spawn(move || {
            let (mut silent, _) = listener.accept().expect("accept 1");
            // Before the client closes it: macOS refuses the option afterwards.
            silent.set_read_timeout(Some(BOUND)).expect("timeout");
            request(&silent);
            let (second, _) = listener.accept().expect("accept 2");
            let (id, method) = request(&second);
            answer(&second, &id, hello());
            let dropped = silent.read(&mut [0]).expect("the first connection ends");
            (method, dropped, second)
        });

        let client = open(&socket).recv_timeout(BOUND).expect("no hang");

        assert_eq!(client.expect("connects").hello().daemon_version, "9.9.9");
        let (method, dropped, _second) = daemon.join().expect("daemon");
        assert_eq!(method, "initialize");
        assert_eq!(dropped, 0, "the silent connection is dropped");
    }

    #[test]
    fn a_second_silent_daemon_is_an_error_not_a_hang() {
        let (_tmp, listener, socket) = listener();
        let (held_tx, held) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.expect("accept");
                request(&stream);
                if held_tx.send(stream).is_err() {
                    return;
                }
            }
        });

        let opened = open(&socket).recv_timeout(BOUND).expect("no hang");

        let message = opened.err().expect("an error").to_string();
        assert!(
            message.contains(&socket.display().to_string()),
            "{message:?}"
        );
        held.recv_timeout(BOUND).expect("a first connect");
        held.recv_timeout(BOUND).expect("a second connect");
        assert!(held.try_recv().is_err(), "it connects twice, no more");
    }

    #[test]
    fn initialize_that_a_stopping_daemon_drops_connects_again() {
        let (_tmp, listener, socket) = listener();
        let daemon = thread::spawn(move || {
            // The old daemon exits: its connection ends unanswered.
            drop(listener.accept().expect("accept 1"));
            let (second, _) = listener.accept().expect("accept 2");
            let (id, method) = request(&second);
            answer(&second, &id, hello());
            (method, second)
        });

        let client = open(&socket).recv_timeout(BOUND).expect("no hang");

        assert_eq!(client.expect("connects").hello().daemon_version, "9.9.9");
        let (method, _second) = daemon.join().expect("daemon");
        assert_eq!(method, "initialize");
    }

    #[test]
    fn a_second_dropped_initialize_is_an_error() {
        let (_tmp, listener, socket) = listener();
        let (dropped_tx, dropped) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                drop(stream.expect("accept"));
                if dropped_tx.send(()).is_err() {
                    return;
                }
            }
        });

        let opened = open(&socket).recv_timeout(BOUND).expect("no hang");

        let error = opened.err().expect("an error");
        assert!(matches!(error, ConnectError::Hello(_)), "{error:?}");
        dropped.recv_timeout(BOUND).expect("a first connect");
        dropped.recv_timeout(BOUND).expect("a second connect");
        assert!(dropped.try_recv().is_err(), "it connects twice, no more");
    }

    #[test]
    fn a_long_call_after_initialize_still_waits() {
        let (_tmp, listener, socket) = listener();
        thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let (id, _) = request(&stream);
            answer(&stream, &id, hello());
            let (id, _) = request(&stream);
            thread::sleep(LIMIT * 3);
            answer(&stream, &id, json!({"patches": []}));
        });
        let mut client = open(&socket)
            .recv_timeout(BOUND)
            .expect("no hang")
            .expect("connects");

        let list: Result<Value, _> = client.call(Method::PatchList);

        assert_eq!(list.expect("answered"), json!({"patches": []}));
    }
}
