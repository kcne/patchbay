//! Summaries, asks and events built from the daemon's JSON, so the tests
//! need no id constructors.

use pb_proto::{AskView, Event};
use serde_json::{Value, json};

/// A uuid whose last digits are `n`.
fn uuid(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

pub(crate) fn patch(n: u32, name: &str, status: &str) -> Value {
    json!({
        "id": uuid(n), "name": name, "brief": "b", "repo": "/r", "workdir": "/w",
        "branch": format!("pb/{name}"), "step": "work", "run_state": "live",
        "open_asks": 0, "status": status
    })
}

pub(crate) fn ask(n: u32, patch_n: u32, kind: &str) -> AskView {
    from(json!({
        "id": uuid(100 + n), "patch": uuid(patch_n), "kind": kind,
        "why": null, "run": null, "text": null, "steps": []
    }))
}

pub(crate) fn from<T: serde::de::DeserializeOwned>(value: Value) -> T {
    match serde_json::from_value(value) {
        Ok(parsed) => parsed,
        Err(error) => panic!("fixture: {error}"),
    }
}

/// A snapshot event on `topic` whose body is `kind` with `data`.
pub(crate) fn event(topic: &str, kind: &str, data: Value) -> Event {
    from(json!({"topic": topic, "body": {"kind": kind, "data": data}}))
}

/// A `next` ask that can go to `steps`.
pub(crate) fn next_ask(n: u32, patch_n: u32, steps: &[&str]) -> AskView {
    from(json!({
        "id": uuid(100 + n), "patch": uuid(patch_n), "kind": "next",
        "why": null, "run": null, "text": null, "steps": steps
    }))
}

/// A `question` or `permission` ask offering `choices`.
pub(crate) fn choice_ask(n: u32, patch_n: u32, kind: &str, choices: &[&str]) -> AskView {
    from(json!({
        "id": uuid(100 + n), "patch": uuid(patch_n), "kind": kind,
        "why": null, "run": null, "text": "Which one?", "steps": [],
        "choices": choices
    }))
}
