//! Named errors: JSON-RPC's standard codes plus Patchbay's, each with data
//! tagged by name.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use pb_core::{AskId, PatchId, RunKey, TerminalId};

use crate::subscribe::Topic;
use crate::version::ProtocolVersion;

/// The error codes. Fixed integers: clients match on them.
pub mod code {
    /// The line isn't JSON.
    pub const PARSE_ERROR: i64 = -32700;
    /// The JSON isn't a JSON-RPC 2.0 message.
    pub const INVALID_REQUEST: i64 = -32600;
    /// No such method.
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// The method's params are wrong.
    pub const INVALID_PARAMS: i64 = -32602;
    /// The daemon failed.
    pub const INTERNAL_ERROR: i64 = -32603;
    /// The ask was answered already.
    pub const ASK_CLOSED: i64 = -32001;
    /// Closing with delete would lose work; resend with `confirm: true`.
    pub const UNFINISHED_WORK: i64 = -32002;
    /// A subscription was dropped; subscribe again.
    pub const RESUBSCRIBE: i64 = -32003;
    /// The client speaks another protocol major.
    pub const VERSION_MISMATCH: i64 = -32004;
    /// A run token this daemon never issued, or a worker call with none.
    pub const UNKNOWN_RUN: i64 = -32005;
    /// The terminal has ended: nothing can be typed into it.
    pub const TERMINAL_ENDED: i64 = -32006;
    /// No terminal has this id.
    pub const UNKNOWN_TERMINAL: i64 = -32007;
    /// The terminal is a headless run's: it takes no input.
    pub const HEADLESS_TERMINAL: i64 = -32008;
    /// No live run to interrupt: the one named, or the patch has none.
    pub const RUN_NOT_LIVE: i64 = -32009;
    /// A Conductor named a patch that isn't its own.
    pub const OTHER_PATCH: i64 = -32010;
}

/// Every code with its name, for the generated protocol doc.
pub fn error_codes() -> Vec<(&'static str, i64)> {
    vec![
        ("parse_error", code::PARSE_ERROR),
        ("invalid_request", code::INVALID_REQUEST),
        ("method_not_found", code::METHOD_NOT_FOUND),
        ("invalid_params", code::INVALID_PARAMS),
        ("internal_error", code::INTERNAL_ERROR),
        ("ask_closed", code::ASK_CLOSED),
        ("unfinished_work", code::UNFINISHED_WORK),
        ("resubscribe", code::RESUBSCRIBE),
        ("version_mismatch", code::VERSION_MISMATCH),
        ("unknown_run", code::UNKNOWN_RUN),
        ("terminal_ended", code::TERMINAL_ENDED),
        ("unknown_terminal", code::UNKNOWN_TERMINAL),
        ("headless_terminal", code::HEADLESS_TERMINAL),
        ("run_not_live", code::RUN_NOT_LIVE),
        ("other_patch", code::OTHER_PATCH),
    ]
}

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RpcError {
    /// See [`code`].
    pub code: i64,
    /// For people reading a log.
    pub message: String,
    /// What a client can act on, tagged by `name`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "any_data"
    )]
    pub data: Option<ErrorData>,
}

/// JSON-RPC lets `data` be any value; data that isn't one of ours reads as
/// [`ErrorData::Unknown`], so the error's code and message still arrive.
fn any_data<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ErrorData>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(
        serde_json::from_value(value).unwrap_or(ErrorData::Unknown),
    ))
}

/// What an error carries, tagged by the error's name.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "name", rename_all = "snake_case")]
pub enum ErrorData {
    /// The ask was answered already.
    AskClosed { ask: AskId },
    /// What closing with delete would lose; mirrors `pb_git::UnfinishedWork`.
    UnfinishedWork {
        /// Files with uncommitted changes.
        changed: Vec<String>,
        /// Commits on the branch that no other branch has.
        commits: u32,
        /// The branch's tip, so the work can be found again.
        tip: Option<String>,
        /// Why the workdir is locked, if it is.
        locked: Option<String>,
    },
    /// The subscription to `topic` was dropped.
    Resubscribe { topic: Topic },
    /// The two sides speak another major.
    VersionMismatch {
        daemon: ProtocolVersion,
        client: ProtocolVersion,
    },
    /// The run token is not one this daemon issued.
    UnknownRun,
    /// The terminal has ended.
    TerminalEnded { terminal: TerminalId },
    /// No terminal has this id.
    UnknownTerminal { terminal: TerminalId },
    /// The terminal is a headless run's: it takes no input.
    HeadlessTerminal { terminal: TerminalId },
    /// No live run to interrupt: `run` as asked, or none of the patch's.
    RunNotLive {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<RunKey>,
    },
    /// A Conductor acted on `patch`, which isn't its own.
    OtherPatch { patch: PatchId },
    /// A name this build doesn't know, sent by a newer compatible peer; the
    /// code and message still tell the client what failed.
    #[serde(other)]
    Unknown,
}

/// Why a line couldn't be read as a message.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    /// Not JSON.
    #[error("not JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// JSON, but not a JSON-RPC 2.0 message.
    #[error("not a JSON-RPC 2.0 message: {0}")]
    InvalidRequest(String),
    /// A request for a method this protocol doesn't have.
    #[error("unknown method `{0}`")]
    UnknownMethod(String),
    /// A known method with params that don't fit.
    #[error("invalid params for `{method}`: {reason}")]
    InvalidParams { method: String, reason: String },
}

impl ProtoError {
    /// The error to answer with.
    pub fn rpc_error(&self) -> RpcError {
        let code = match self {
            // Text that stops short or isn't JSON can't be read at all; JSON of
            // the wrong shape is a bad request.
            Self::Json(error) if error.is_syntax() || error.is_eof() => code::PARSE_ERROR,
            Self::Json(_) | Self::InvalidRequest(_) => code::INVALID_REQUEST,
            Self::UnknownMethod(_) => code::METHOD_NOT_FOUND,
            Self::InvalidParams { .. } => code::INVALID_PARAMS,
        };
        RpcError {
            code,
            message: self.to_string(),
            data: None,
        }
    }
}
