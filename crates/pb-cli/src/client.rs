//! The connection to `patchbayd`: its socket, spawning it when nothing
//! listens, `initialize` and the version warning.

use std::env;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pb_proto::{
    InitializeParams, InitializeResult, Line, Method, PROTOCOL_VERSION, Request, RequestId,
    RpcError,
};
use serde::de::DeserializeOwned;

/// How long a missing daemon gets to answer after it is spawned.
const PATIENCE: Duration = Duration::from_secs(2);

/// Why a call didn't give its result.
pub(crate) enum CallError {
    /// The daemon refused or failed it.
    Rpc(RpcError),
    /// The connection or a line on it broke.
    Broken(String),
}

impl CallError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Rpc(error) => error.message.clone(),
            Self::Broken(message) => message.clone(),
        }
    }
}

pub(crate) struct Client {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    next: i64,
}

impl Client {
    /// Connects, spawning `patchbayd serve --detach` when nothing listens,
    /// and says hello. Warns on stderr when the daemon is another build.
    pub(crate) fn connect() -> Result<Self, String> {
        let stream = reach()?;
        let reader = stream
            .try_clone()
            .map(BufReader::new)
            .map_err(|error| format!("couldn't use the socket: {error}"))?;
        let mut client = Self {
            stream,
            reader,
            next: 1,
        };
        let hello: InitializeResult = client
            .call(Method::Initialize(InitializeParams {
                client: "patchbay-cli".to_string(),
                protocol_version: PROTOCOL_VERSION,
                token: None,
            }))
            .map_err(|error| error.message())?;
        let mine = env!("CARGO_PKG_VERSION");
        if hello.daemon_version != mine {
            eprintln!(
                "patchbay: the daemon is {}, this is {mine}; run `patchbay daemon restart`",
                hello.daemon_version
            );
        }
        Ok(client)
    }

    /// Sends `method` and reads its result.
    pub(crate) fn call<T: DeserializeOwned>(&mut self, method: Method) -> Result<T, CallError> {
        let broken = |what: &str, error: &dyn std::fmt::Display| {
            CallError::Broken(format!("{what}: {error}"))
        };
        let id = RequestId::Number(self.next);
        self.next += 1;
        let line = pb_proto::to_line(&Line::Request(Request { id, method }))
            .map_err(|error| broken("couldn't write the request", &error))?;
        writeln!(self.stream, "{line}").map_err(|error| broken("couldn't send", &error))?;
        let mut text = String::new();
        let read = self
            .reader
            .read_line(&mut text)
            .map_err(|error| broken("couldn't read the daemon's answer", &error))?;
        if read == 0 {
            return Err(CallError::Broken("the daemon hung up".to_string()));
        }
        match pb_proto::from_line(text.trim_end()) {
            Ok(Line::Response(response)) => response
                .result_as()
                .map_err(|error| broken("the daemon's answer didn't fit", &error)),
            Ok(Line::Error(error)) => Err(CallError::Rpc(error.error)),
            Ok(_) => Err(CallError::Broken("the daemon sent no answer".to_string())),
            Err(error) => Err(broken("couldn't read the daemon's answer", &error)),
        }
    }
}

/// `PATCHBAY_HOME`, else `~/Library/Application Support/Patchbay`: the same
/// folder as `pb-daemon/src/log.rs::data_dir`, which the daemon uses.
fn data_dir() -> Result<PathBuf, String> {
    if let Some(home) = env::var_os("PATCHBAY_HOME") {
        return Ok(PathBuf::from(home));
    }
    let home = env::var_os("HOME").ok_or("neither PATCHBAY_HOME nor HOME is set")?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("Patchbay"))
}

/// Where the daemon logs, for the message when it won't start
/// (`pb-daemon/src/logging.rs::log_file`).
fn log_file() -> Result<PathBuf, String> {
    if let Some(home) = env::var_os("PATCHBAY_HOME") {
        return Ok(PathBuf::from(home).join("patchbayd.log"));
    }
    let home = env::var_os("HOME").ok_or("neither PATCHBAY_HOME nor HOME is set")?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Logs")
        .join("Patchbay")
        .join("patchbayd.log"))
}

/// The daemon's socket; spawns the daemon and retries when nobody listens.
fn reach() -> Result<UnixStream, String> {
    let socket = data_dir()?.join("patchbayd.sock");
    if let Ok(stream) = UnixStream::connect(&socket) {
        return Ok(stream);
    }
    spawn()?;
    let deadline = Instant::now() + PATIENCE;
    let mut wait = Duration::from_millis(10);
    loop {
        // A second CLI that spawned at once loses the daemon's lock and
        // exits; the winner's socket is what this connects to.
        if let Ok(stream) = UnixStream::connect(&socket) {
            return Ok(stream);
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "the daemon didn't answer within {} s; see {}",
                PATIENCE.as_secs(),
                log_file()?.display()
            ));
        }
        thread::sleep(wait);
        wait = (wait * 2).min(Duration::from_millis(200));
    }
}

/// Starts `patchbayd serve --detach`, the one beside this program, else on `PATH`.
fn spawn() -> Result<(), String> {
    let beside = env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("patchbayd")))
        .filter(|path| path.is_file());
    let daemon = beside.unwrap_or_else(|| PathBuf::from("patchbayd"));
    Command::new(&daemon)
        .args(["serve", "--detach"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|error| format!("couldn't start {}: {error}", daemon.display()))
}
