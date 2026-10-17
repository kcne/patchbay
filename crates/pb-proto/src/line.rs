//! One line on the wire: a request, a response, an error or a notification.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{ProtoError, RpcError};
use crate::method::Method;
use crate::subscribe::Event;

/// What a request is called, so its response can say which it answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RequestId {
    /// A number.
    Number(i64),
    /// A string.
    Text(String),
}

/// A call from a client: `{"jsonrpc":"2.0","id":1,"method":"patch.list"}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Request {
    pub id: RequestId,
    #[serde(flatten)]
    pub method: Method,
}

/// The answer to a request; `result` is the method's result type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Response {
    pub id: RequestId,
    pub result: Value,
}

impl Response {
    /// A response to `id` carrying `result`.
    pub fn new(id: RequestId, result: &impl Serialize) -> Result<Self, ProtoError> {
        todo!()
    }

    /// The result read as the method's result type.
    pub fn result_as<T: serde::de::DeserializeOwned>(&self) -> Result<T, ProtoError> {
        todo!()
    }
}

/// The answer to a request that failed. `id` is `None` when the request's
/// own id couldn't be read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorResponse {
    pub id: Option<RequestId>,
    pub error: RpcError,
}

/// A push from the daemon; no answer is expected.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "method", content = "params")]
pub enum Notification {
    /// A change on a subscribed topic.
    #[serde(rename = "event")]
    Event(Event),
}

/// One line on the wire.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    Request(Request),
    Response(Response),
    Error(ErrorResponse),
    Notification(Notification),
}

/// Writes `line` as one line of JSON, without the trailing newline.
pub fn to_line(line: &Line) -> Result<String, ProtoError> {
    todo!()
}

/// Reads one line of JSON. Fails with [`ProtoError`], which knows the code to answer with.
pub fn from_line(text: &str) -> Result<Line, ProtoError> {
    todo!()
}
