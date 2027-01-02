//! `patchbay hook <event>`: Claude Code's hook payload goes to the daemon as
//! `run.hook`, identified by the run token, and the daemon's reply is printed
//! as-is. No failure ever exits 2: on a Stop hook that would block Claude. Only
//! `wake`, which Claude Code runs in the background, exits 2, to wake the
//! Conductor with what the daemon hands it (D53).

use std::env;
use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::ValueEnum;
use pb_client::{CallError, Client, ConnectError};
use pb_proto::{HarnessId, Method, RunHookParams, RunHookResult};

/// The hooks Claude Code can run for a run.
#[derive(Clone, Copy, ValueEnum)]
pub enum HookEvent {
    /// Claude is about to stop; the daemon may block it until the handoff is valid.
    Stop,
    /// Claude asks permission for a tool; the person answers in the queue.
    PermissionRequest,
    /// Claude asks the person a question; the answer comes from the queue.
    Question,
    /// A tool ran: a permission answered Yes in the terminal is closed.
    PostToolUse,
    /// A tool failed: the same, for one that was allowed and then failed.
    PostToolUseFailure,
    /// The session ended; an interactive run's terminal that ends without it crashed.
    SessionEnd,
    /// Claude took a message: a turn of the Conductor's (D53) or of an
    /// interactive run's starts (D46).
    UserPromptSubmit,
    /// An API error ended a turn of the Conductor's or of a run's, with no
    /// `Stop` (D53).
    StopFailure,
    /// The Conductor's background hook: waits for its next milestone notes (D53).
    Wake,
}

impl HookEvent {
    /// The name on the wire and on the command line.
    fn name(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::PermissionRequest => "permission-request",
            Self::SessionEnd => "session-end",
            Self::Question => "question",
            Self::PostToolUse => "post-tool-use",
            Self::PostToolUseFailure => "post-tool-use-failure",
            Self::UserPromptSubmit => "user-prompt-submit",
            Self::StopFailure => "stop-failure",
            Self::Wake => "wake",
        }
    }
}

/// How a hook ended; the one place that maps a failure to an exit code.
enum End {
    /// The daemon had nothing to say.
    Silent,
    /// The daemon's reply, printed as-is.
    Reply(String),
    /// The text to wake Claude with: on stderr, then exit 2.
    Wake(String),
    /// The daemon couldn't be reached or hung up: Claude goes on, no error shown.
    Unreachable(String),
    /// The daemon refused, or the run's environment is wrong: Claude shows a hook error.
    Refused(String),
}

impl End {
    fn into_exit(self, event: HookEvent) -> ExitCode {
        match self {
            Self::Silent => ExitCode::SUCCESS,
            Self::Reply(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Self::Wake(text) => {
                eprintln!("{text}");
                ExitCode::from(2)
            }
            Self::Unreachable(why) => {
                eprintln!("patchbay hook {}: {why}; carrying on", event.name());
                ExitCode::SUCCESS
            }
            Self::Refused(why) => {
                eprintln!("patchbay hook {}: {why}", event.name());
                ExitCode::from(1)
            }
        }
    }
}

/// Runs the hook and exits with the code its failure maps to.
pub fn run(event: HookEvent) -> ExitCode {
    forward(event).into_exit(event)
}

fn forward(event: HookEvent) -> End {
    let (socket, token) = match run_env() {
        Ok(env) => env,
        Err(why) => return End::Refused(why),
    };
    let payload = match read_payload() {
        Ok(payload) => payload,
        Err(why) => return End::Refused(why),
    };
    let mut client = match Client::connect_to_as_worker(&socket, "patchbay-hook", &token) {
        Ok(client) => client,
        Err(ConnectError::Hello(CallError::Rpc(error))) => return End::Refused(error.message),
        Err(error @ ConnectError::OtherProtocol { .. }) => {
            return End::Refused(error.to_string());
        }
        Err(error) => return End::Unreachable(error.to_string()),
    };
    // One call, no reconnect and no resend: a Stop or a permission answer must not repeat.
    let params = RunHookParams::new(HarnessId::ClaudeCode, event.name(), payload);
    match client.call::<RunHookResult>(Method::RunHook(params)) {
        Ok(RunHookResult {
            reply: Some(reply), ..
        }) => match (event, reply) {
            (HookEvent::Wake, serde_json::Value::String(text)) => End::Wake(text),
            (HookEvent::Wake, _) => End::Silent,
            (_, reply) => End::Reply(reply.to_string()),
        },
        Ok(_) => End::Silent,
        Err(CallError::Rpc(error)) => End::Refused(error.message),
        Err(error) => End::Unreachable(error.to_string()),
    }
}

fn run_env() -> Result<(PathBuf, String), String> {
    let var = |name: &str| {
        env::var(name).map_err(|_| format!("{name} is not set: this is not a Patchbay run"))
    };
    Ok((
        PathBuf::from(var("PATCHBAY_SOCKET")?),
        var("PATCHBAY_TOKEN")?,
    ))
}

fn read_payload() -> Result<serde_json::Value, String> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|error| format!("couldn't read stdin: {error}"))?;
    serde_json::from_str(&text).map_err(|error| format!("stdin isn't JSON: {error}"))
}
