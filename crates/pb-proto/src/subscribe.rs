//! Subscriptions: topics, the events pushed on them and terminal frames.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use pb_core::{PatchId, TerminalId};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::view::{AskView, PatchSummary, PatchView};

/// What a client subscribes to, written `patches`, `asks`, `patch:<id>` or `terminal:<id>`.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Topic {
    /// Every patch's summary.
    Patches,
    /// Every open ask, as `ask.list` answers.
    Asks,
    /// One patch's view.
    Patch(PatchId),
    /// One terminal's frames.
    Terminal(TerminalId),
}

/// Text that isn't a topic.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{text}` is not a topic: patches, asks, patch:<id> or terminal:<id>")]
pub struct TopicError {
    text: String,
}

impl fmt::Display for Topic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Patches => f.write_str("patches"),
            Self::Asks => f.write_str("asks"),
            Self::Patch(id) => write!(f, "patch:{id}"),
            Self::Terminal(id) => write!(f, "terminal:{id}"),
        }
    }
}

impl FromStr for Topic {
    type Err = TopicError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || TopicError {
            text: text.to_string(),
        };
        match text {
            "patches" => return Ok(Self::Patches),
            "asks" => return Ok(Self::Asks),
            _ => {}
        }
        let (kind, id) = text.split_once(':').ok_or_else(invalid)?;
        let id = Uuid::parse_str(id).map_err(|_| invalid())?;
        // Only the form `Display` writes, so a topic reads back as itself.
        if id.hyphenated().to_string() != text[kind.len() + 1..] {
            return Err(invalid());
        }
        match kind {
            "patch" => Ok(Self::Patch(PatchId::from_uuid(id))),
            "terminal" => Ok(Self::Terminal(TerminalId::from_uuid(id))),
            _ => Err(invalid()),
        }
    }
}

impl TryFrom<String> for Topic {
    type Error = TopicError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Topic> for String {
    fn from(topic: Topic) -> Self {
        topic.to_string()
    }
}

impl JsonSchema for Topic {
    fn schema_name() -> Cow<'static, str> {
        "Topic".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "What a client subscribes to: `patches`, `asks`, `patch:<id>` or `terminal:<id>`.",
            "type": "string",
            "pattern": "^(patches|asks|patch:[0-9a-f-]{36}|terminal:[0-9a-f-]{36})$"
        })
    }
}

/// `subscribe` params. The daemon sends each topic's snapshot first, then changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Subscribe {
    pub topics: Vec<Topic>,
    /// For terminal topics: replay frames after this `seq` from the recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
}

/// `unsubscribe` params: the daemon stops sending these topics to this connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Unsubscribe {
    pub topics: Vec<Topic>,
}

/// The params of an `event` notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Event {
    pub topic: Topic,
    pub body: EventBody,
}

/// What changed. Snapshots, not deltas: a missed one loses nothing.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum EventBody {
    Patches(Vec<PatchSummary>),
    Asks(Vec<AskView>),
    Patch(Box<PatchView>),
    Terminal(Frame),
}

/// One chunk of a terminal's output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Frame {
    /// Counts per terminal, from 1.
    pub seq: u64,
    /// Milliseconds since the recording began.
    pub t: u64,
    /// The text shown, so a client that knows nothing of `kind` can print it.
    pub bytes_b64: String,
    /// What the frame is beyond output: none for plain output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<FrameKind>,
    /// Sent as it happened, not replayed from the recording: a viewer may answer
    /// what it asks. Never stored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub live: bool,
}

/// A frame that isn't plain output.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FrameKind {
    /// A warning about the run, also in the daemon's log.
    Warning,
    /// A run ended: the last frame of a step's recording. A patch terminal's
    /// (D54) goes on past it, until its `exit`: a session's runs are all turns
    /// of the Conductor's.
    Done(RunDoneSummary),
    /// A patch terminal's program ended; its recording's last frame.
    Exit {
        /// The exit code, when the process exited.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<i32>,
        /// The signal that ended it, if one did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
    },
}

/// How a run ended, as its recording's last frame tells it. Fields are
/// absent when unknown.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunDoneSummary {
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// The exit code, when the process exited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    /// The signal that ended the process, if one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// Why the run didn't finish; absent when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<RunEnded>,
}

/// How a run that didn't finish ended.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunEnded {
    /// Its patch was paused, or the daemon stopped, while it ran.
    Paused,
    /// Its patch was closed while it ran.
    Closed,
    /// Its process never ran.
    NotStarted,
    /// The daemon lost track of it: its end couldn't be read, or carrying
    /// it failed.
    Error,
}

/// One line of a `<terminal>.pbrec` file: a [`Frame`] and the line's version (D25).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RecordingLine {
    pub v: u32,
    #[serde(flatten)]
    pub frame: Frame,
}

/// The JSON Schema of a recording's lines, for `schema/recording.json`.
pub fn recording_schema() -> serde_json::Value {
    // Serializing a schema to a Value can't fail: it is a map of strings.
    serde_json::to_value(schemars::schema_for!(RecordingLine)).unwrap_or(serde_json::Value::Null)
}
