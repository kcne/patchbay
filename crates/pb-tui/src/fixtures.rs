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

/// The topic of patch `n`'s page.
pub(crate) fn patch_topic(n: u32) -> String {
    format!("patch:{}", uuid(n))
}

/// A run of a step: `key` like `s1/build#2`, its state and outcome.
pub(crate) fn run(key: &str, state: &str, outcome: Option<&str>, used: u32) -> Value {
    json!({
        "key": key, "state": state, "outcome": outcome, "runs_used": used,
        "terminal": null, "handoff": false
    })
}

/// A step of `kind` with `runs`.
pub(crate) fn step(id: &str, kind: &str, runs: &[Value]) -> Value {
    json!({"id": id, "kind": kind, "runs": runs})
}

/// A `patch:<id>` snapshot of patch `n`: three steps (a route that reported
/// `small`, a build with two runs, a pending ship) and the edge taken.
pub(crate) fn patch_view(n: u32, name: &str, status: &str, asks: &[AskView]) -> Value {
    json!({
        "summary": patch(n, name, status),
        "steps": [
            step("plan", "route", &[run("s1/plan#1", "done", Some("small"), 1)]),
            step("build", "agent", &[
                run("s1/build#1", "done", Some("fail"), 1),
                run("s1/build#2", "live", None, 2),
            ]),
            step("ship", "shell", &[]),
        ],
        "edges_taken": [0],
        "asks": asks
    })
}

/// The `patch:<id>` event for `view`, a [`patch_view`].
pub(crate) fn patch_event(n: u32, view: Value) -> Event {
    event(&patch_topic(n), "patch", view)
}
