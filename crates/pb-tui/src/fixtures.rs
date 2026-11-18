//! Summaries, asks and events built from the daemon's JSON, so the tests
//! need no id constructors.

use pb_proto::{AskView, Event};
use serde_json::{Value, json};

/// A uuid whose last digits are `n`.
pub(crate) fn uuid(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

pub(crate) fn patch(n: u32, name: &str, status: &str) -> Value {
    json!({
        "id": uuid(n), "name": name, "brief": "b", "repo": "/r", "workdir": "/w",
        "branch": format!("pb/{name}"), "step": "work", "run_state": "live",
        "open_asks": 0, "status": status,
        "status_since": "2026-11-02T10:00:00Z"
    })
}

pub(crate) fn ask(n: u32, patch_n: u32, kind: &str) -> AskView {
    from(json!({
        "id": uuid(100 + n), "patch": uuid(patch_n), "kind": kind,
        "why": null, "run": null, "text": null, "steps": [],
        "opened": "2026-11-02T10:00:00Z"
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
        "why": null, "run": null, "text": null, "steps": steps,
        "opened": "2026-11-02T10:00:00Z"
    }))
}

/// A `question` or `permission` ask offering `choices`.
pub(crate) fn choice_ask(n: u32, patch_n: u32, kind: &str, choices: &[&str]) -> AskView {
    from(json!({
        "id": uuid(100 + n), "patch": uuid(patch_n), "kind": kind,
        "why": null, "run": null, "text": "Which one?", "steps": [],
        "opened": "2026-11-02T10:00:00Z",
        "choices": choices
    }))
}

/// The topic of patch `n`'s page.
pub(crate) fn patch_topic(n: u32) -> String {
    format!("patch:{}", uuid(n))
}

/// A run of a step: `key` like `p1/build#2`, its state and outcome.
pub(crate) fn run(key: &str, state: &str, outcome: Option<&str>, used: u32) -> Value {
    json!({
        "key": key, "state": state, "outcome": outcome, "runs_used": used,
        "terminal": null, "handoff": false
    })
}

/// A step of `kind` with `runs`.
pub(crate) fn step(id: &str, kind: &str, runs: &[Value]) -> Value {
    json!({"id": id, "kind": kind, "max_runs": 3, "runs": runs})
}

/// A `patch:<id>` snapshot of patch `n`: three steps (a route that reported
/// `small`, a build with two runs, a pending ship) and the edge taken.
pub(crate) fn patch_view(n: u32, name: &str, status: &str, asks: &[AskView]) -> Value {
    json!({
        "summary": patch(n, name, status),
        "steps": [
            step("plan", "route", &[run("p1/plan#1", "done", Some("small"), 1)]),
            step("build", "agent", &[
                run("p1/build#1", "done", Some("fail"), 1),
                run("p1/build#2", "live", None, 2),
            ]),
            step("ship", "shell", &[]),
        ],
        "edges_taken": [{"id": 0, "from": "plan", "to": "build"}],
        "asks": asks
    })
}

/// The `patch:<id>` event for `view`, a [`patch_view`].
pub(crate) fn patch_event(n: u32, view: Value) -> Event {
    event(&patch_topic(n), "patch", view)
}

/// Terminal `n`'s id.
pub(crate) fn terminal_id(n: u32) -> pb_proto::TerminalId {
    from(json!(uuid(200 + n)))
}

/// Terminal `n`'s topic.
pub(crate) fn terminal_topic(n: u32) -> String {
    format!("terminal:{}", uuid(200 + n))
}

/// A plain output frame saying `text`.
pub(crate) fn frame(seq: u64, text: &str) -> pb_proto::Frame {
    use base64::Engine;
    from(json!({
        "seq": seq, "t": seq * 10,
        "bytes_b64": base64::engine::general_purpose::STANDARD.encode(text)
    }))
}

/// A warning frame saying `text`.
pub(crate) fn warning_frame(seq: u64, text: &str) -> pb_proto::Frame {
    let mut warning = frame(seq, text);
    warning.kind = Some(pb_proto::FrameKind::Warning);
    warning
}

/// A `done` frame with these summary fields.
pub(crate) fn done_frame(seq: u64, summary: Value) -> pb_proto::Frame {
    let mut done = frame(seq, "");
    done.kind = Some(pb_proto::FrameKind::Done(from(summary)));
    done
}

/// The pushed event carrying `frame` for terminal `n`.
pub(crate) fn frame_event(n: u32, frame: &pb_proto::Frame) -> Event {
    event(
        &terminal_topic(n),
        "terminal",
        serde_json::to_value(frame).expect("a frame is json"),
    )
}

/// A run of a step with terminal `n` and a handoff or not.
pub(crate) fn run_with_terminal(
    key: &str,
    state: &str,
    outcome: Option<&str>,
    n: u32,
    handoff: bool,
) -> Value {
    let mut run = run(key, state, outcome, 1);
    run["terminal"] = json!(uuid(200 + n));
    run["handoff"] = json!(handoff);
    run
}

/// Patch 1's page on its Patch tab: a done run `p1/build#1` (terminal 1,
/// with a handoff) and a live one `p1/build#2` (terminal 2), the first picked.
pub(crate) fn output_page() -> crate::view::View {
    output_page_with(
        &[
            run_with_terminal("p1/build#1", "done", Some("pass"), 1, true),
            run_with_terminal("p1/build#2", "live", None, 2, false),
        ],
        &[],
    )
}

pub(crate) fn output_page_with(runs: &[serde_json::Value], asks: &[AskView]) -> crate::view::View {
    let mut view = crate::view::View::new();
    view.apply(&event(
        "patches",
        "patches",
        serde_json::json!([patch(1, "alpha", "running")]),
    ));
    // The page's own subscribe; tests look at what comes after it.
    view.wants();
    view.key(crate::view::Key::Enter);
    let mut seen = patch_view(1, "alpha", "running", asks);
    seen["steps"] = serde_json::json!([step("build", "agent", runs)]);
    view.apply(&patch_event(1, seen));
    on_the_first_row(&mut view);
    view
}

/// The open page on its Patch tab with its first row picked by hand, where
/// tests of the page's rows start.
pub(crate) fn on_the_first_row(view: &mut crate::view::View) {
    view.key(crate::view::Key::Char('['));
    let rows = view.page.as_ref().map_or(0, |page| page.rows().len());
    for _ in 0..rows {
        view.key(crate::view::Key::Up);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fixture_ask_carries_when_it_opened() {
        let opened = ask(1, 1, "permission").opened;

        assert_eq!(opened.to_string(), "2026-11-02T10:00:00Z");
    }
}
