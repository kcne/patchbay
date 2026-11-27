//! The protocol's JSON Schema, for `schema/protocol.json`.

use schemars::{JsonSchema, schema_for};
use serde_json::Value;

use crate::{
    AskList, Empty, ErrorResponse, InitializeResult, Notification, PatchList, PatchStarted,
    PatchSummary, PatchView, Request, RequestId, RpcError, WorkflowList,
};

/// Every type that crosses the wire, one property each.
#[derive(JsonSchema)]
#[allow(dead_code)]
struct Protocol {
    id: RequestId,
    request: Request,
    notification: Notification,
    error: ErrorResponse,
    rpc_error: RpcError,
    initialize_result: InitializeResult,
    patch_started: PatchStarted,
    patch_list: PatchList,
    patch_view: PatchView,
    patch_summary: PatchSummary,
    ask_list: AskList,
    workflow_list: WorkflowList,
    empty: Empty,
}

/// The JSON Schema of every request, result, notification and error.
pub fn protocol_schema() -> Value {
    // Serializing a schema to a Value can't fail: it is a map of strings.
    serde_json::to_value(schema_for!(Protocol)).unwrap_or(Value::Null)
}
