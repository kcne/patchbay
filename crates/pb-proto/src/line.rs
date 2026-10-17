//! One line on the wire: a request, a response, an error or a notification.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{ProtoError, RpcError};
use crate::method::{METHOD_NAMES, Method, UNIT_METHODS};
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
        Ok(Self {
            id,
            result: serde_json::to_value(result)?,
        })
    }

    /// The result read as the method's result type.
    pub fn result_as<T: serde::de::DeserializeOwned>(&self) -> Result<T, ProtoError> {
        Ok(serde_json::from_value(self.result.clone())?)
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
    let value = match line {
        Line::Request(request) => serde_json::to_value(request)?,
        Line::Response(response) => serde_json::to_value(response)?,
        Line::Error(error) => serde_json::to_value(error)?,
        Line::Notification(notification) => serde_json::to_value(notification)?,
    };
    let Value::Object(mut object) = value else {
        return Err(ProtoError::InvalidRequest("not an object".into()));
    };
    object.insert("jsonrpc".into(), JSONRPC.into());
    // `to_string` writes no newline: a JSON string escapes its own.
    Ok(serde_json::to_string(&object)?)
}

/// Reads one line of JSON. Fails with [`ProtoError`], which knows the code to answer with.
pub fn from_line(text: &str) -> Result<Line, ProtoError> {
    let Value::Object(mut object) = serde_json::from_str(text)? else {
        return Err(invalid("not an object"));
    };
    if object.remove("jsonrpc") != Some(Value::from(JSONRPC)) {
        return Err(invalid("`jsonrpc` must be \"2.0\""));
    }
    let has = |key: &str| object.contains_key(key);
    let (has_method, has_id, has_error, has_result) =
        (has("method"), has("id"), has("error"), has("result"));
    let value = Value::Object(object);

    if has_method && has_id {
        request(value)
    } else if has_method {
        notification(value)
    } else if has_error {
        Ok(Line::Error(serde_json::from_value(value)?))
    } else if has_result {
        Ok(Line::Response(serde_json::from_value(value)?))
    } else {
        Err(invalid("neither `method`, `result` nor `error`"))
    }
}

const JSONRPC: &str = "2.0";

fn invalid(reason: &str) -> ProtoError {
    ProtoError::InvalidRequest(reason.to_string())
}

/// Reads a request, telling a method we don't have from params that don't fit.
fn request(mut value: Value) -> Result<Line, ProtoError> {
    let method = value["method"]
        .as_str()
        .ok_or_else(|| invalid("`method` must be a string"))?
        .to_string();
    if serde_json::from_value::<RequestId>(value["id"].clone()).is_err() {
        return Err(invalid("`id` must be a number or a string"));
    }
    if !METHOD_NAMES.contains(&method.as_str()) {
        return Err(ProtoError::UnknownMethod(method));
    }
    // Generic JSON-RPC clients send `{}` to a method that takes no params.
    if value["params"] == Value::Object(Default::default())
        && UNIT_METHODS.contains(&method.as_str())
    {
        value["params"] = Value::Null;
    }
    serde_json::from_value(value)
        .map(Line::Request)
        .map_err(|error| ProtoError::InvalidParams {
            method,
            reason: error.to_string(),
        })
}

fn notification(value: Value) -> Result<Line, ProtoError> {
    let method = value["method"].as_str().unwrap_or_default().to_string();
    if METHOD_NAMES.contains(&method.as_str()) {
        return Err(invalid(&format!(
            "`{method}` is a request and needs an `id`"
        )));
    }
    if method != "event" {
        return Err(ProtoError::UnknownMethod(method));
    }
    Ok(Line::Notification(serde_json::from_value(value)?))
}
