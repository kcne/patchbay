//! The Messages API as far as the script goes: what a request's tool results
//! must be, and an assistant turn written as server-sent events or one JSON
//! message.

use serde_json::{Value, json};

use crate::script::{Block, Turn};

/// Whether `request` is the one that may follow `previous`: it carries a
/// `tool_result` for each of that turn's tool uses and no other, none of them
/// an error, and holding what the turn expects. The error says what differs.
pub(crate) fn check_results(previous: Option<&Turn>, request: &Value) -> Result<(), String> {
    let results = new_results(request);
    let asked: Vec<&str> = previous
        .iter()
        .flat_map(|turn| &turn.content)
        .filter_map(|block| match block {
            Block::ToolUse { id, .. } => Some(id.as_str()),
            Block::Text { .. } => None,
        })
        .collect();
    let given: Vec<&str> = results
        .iter()
        .map(|result| result["tool_use_id"].as_str().unwrap_or_default())
        .collect();
    if asked.len() != given.len() || !asked.iter().all(|id| given.contains(id)) {
        return Err(format!(
            "expected a tool_result for each of {asked:?}, got {given:?}"
        ));
    }
    let said: Vec<String> = results.iter().map(|result| result_text(result)).collect();
    if results.iter().any(|result| result["is_error"] == true) {
        return Err(format!("a tool failed: {said:?}"));
    }
    match previous.and_then(|turn| turn.expect_result.as_deref()) {
        Some(expected) if !said.iter().any(|text| text.contains(expected)) => Err(format!(
            "expected a tool_result holding {expected:?}, got {said:?}"
        )),
        _ => Ok(()),
    }
}

/// The `tool_result` blocks after the last assistant message: the ones this
/// request is about. Claude Code may add messages of its own after them.
fn new_results(request: &Value) -> Vec<&Value> {
    let messages = request["messages"].as_array().map(Vec::as_slice);
    let messages = messages.unwrap_or_default();
    let new = messages
        .iter()
        .rposition(|message| message["role"] == "assistant")
        .map_or(0, |last| last + 1);
    messages[new..]
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|block| block["type"] == "tool_result")
        .collect()
}

/// A result's text, whether its content is a string or a list of blocks.
fn result_text(result: &Value) -> String {
    match &result["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect(),
        _ => String::new(),
    }
}

/// The whole message of `content`, for a request that doesn't stream.
pub(crate) fn message(id: &str, model: &str, content: &[Block]) -> Value {
    let blocks: Vec<Value> = content
        .iter()
        .map(|block| match block {
            Block::Text { text } => json!({"type": "text", "text": text}),
            Block::ToolUse { id, name, input } => {
                json!({"type": "tool_use", "id": id, "name": name, "input": input})
            }
        })
        .collect();
    json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": blocks,
        "stop_reason": stop_reason(content),
        "stop_sequence": null,
        "usage": {"input_tokens": 1, "output_tokens": 1},
    })
}

/// The same message as a `text/event-stream` body, one delta per block.
pub(crate) fn event_stream(id: &str, model: &str, content: &[Block]) -> String {
    let mut opening = message(id, model, &[]);
    opening["stop_reason"] = Value::Null;
    let mut events = vec![json!({"type": "message_start", "message": opening})];
    for (index, block) in content.iter().enumerate() {
        let (empty, delta) = match block {
            Block::Text { text } => (
                json!({"type": "text", "text": ""}),
                json!({"type": "text_delta", "text": text}),
            ),
            Block::ToolUse { id, name, input } => (
                json!({"type": "tool_use", "id": id, "name": name, "input": {}}),
                json!({"type": "input_json_delta", "partial_json": input.to_string()}),
            ),
        };
        events.push(json!({"type": "content_block_start", "index": index, "content_block": empty}));
        events.push(json!({"type": "content_block_delta", "index": index, "delta": delta}));
        events.push(json!({"type": "content_block_stop", "index": index}));
    }
    events.push(json!({
        "type": "message_delta",
        "delta": {"stop_reason": stop_reason(content), "stop_sequence": null},
        "usage": {"output_tokens": 1},
    }));
    events.push(json!({"type": "message_stop"}));
    events
        .iter()
        .map(|event| {
            let name = event["type"].as_str().unwrap_or_default();
            format!("event: {name}\ndata: {event}\n\n")
        })
        .collect()
}

fn stop_reason(content: &[Block]) -> &'static str {
    let uses_a_tool = content
        .iter()
        .any(|block| matches!(block, Block::ToolUse { .. }));
    if uses_a_tool { "tool_use" } else { "end_turn" }
}
