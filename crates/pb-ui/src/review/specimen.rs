//! The review page as the gallery shows it, fed from fixtures.

use gpui::{
    AnyElement, App, AppContext as _, Entity, IntoElement, ParentElement, Styled, Window, div, px,
};
use pb_proto::{AskView, DiffView, PatchSummary, PatchView, RunState};
use pb_theme::Theme;
use serde_json::{Value, json};

use super::comments::{Anchor, Comments};
use super::diff::Side;
use super::{ReviewPage, ReviewTab};
use crate::card::Answering;
use crate::session::{Picked, SessionPane};
use crate::store::{Heard, Store};

const UNIFIED: &str = "diff --git a/src/login.rs b/src/login.rs
index 3f1c2aa..9b04e1d 100644
--- a/src/login.rs
+++ b/src/login.rs
@@ -12,7 +12,8 @@ pub fn redirect(request: &Request) -> Response {
     let session = request.session();
     if session.is_none() {
-        return Response::redirect(\"/login\");
+        let back = request.path_and_query();
+        return Response::redirect(&format!(\"/login?back={back}\"));
     }
     request.next()
 }
diff --git a/tests/login.rs b/tests/login.rs
new file mode 100644
--- /dev/null
+++ b/tests/login.rs
@@ -0,0 +1,2 @@
+#[test]
+fn the_query_string_survives_the_redirect() {}
";

fn diff(state: &str) -> Result<DiffView, serde_json::Error> {
    if state == "unrecorded" {
        return Ok(DiffView::unrecorded());
    }
    let cut = state == "cut";
    let unified = match UNIFIED.split_once("diff --git a/tests") {
        Some((first, _)) if cut => first,
        _ => UNIFIED,
    };
    serde_json::from_value(json!({
        "recorded": true,
        "files": [
            {"path": "src/login.rs", "added": 2, "removed": 1},
            {"path": "tests/login.rs", "added": 2, "removed": 0},
        ],
        "unified": unified,
        "cut": cut,
    }))
}

fn view(summary: &PatchSummary) -> Result<PatchView, serde_json::Error> {
    let step = |id: &str, kind: &str, state: &str, second: u8| -> Value {
        json!({"id": id, "kind": kind, "max_runs": 3, "runs": [{
            "key": format!("p1/{id}#1"), "state": state,
            "outcome": (state == "done").then_some("success"),
            "runs_used": 1, "terminal": null, "handoff": true,
            "started": format!("2026-11-18T10:00:{second:02}Z"), "ended": null,
        }]})
    };
    serde_json::from_value(json!({
        "summary": summary,
        "steps": [
            step("plan", "agent", "done", 1),
            step("check", "shell", "done", 2),
            step("build", "agent", "live", 3),
        ],
        "edges_taken": [],
        "asks": [],
    }))
}

/// The review ask, or in `phase-end` the decision the phase's end asks for.
fn ask(summary: &PatchSummary, state: &str) -> Result<AskView, serde_json::Error> {
    let (kind, why) = match state {
        "phase-end" => ("next", Some("ended(fail)")),
        _ => ("review", None),
    };
    serde_json::from_value(json!({
        "id": "00000000-0000-0000-0000-000000000201",
        "patch": summary.id,
        "kind": kind, "why": why, "run": "p1/build#1",
        "text": "review `p1/build#1`: the phase's diff", "scope": "phase",
        "steps": ["plan", "check", "build"], "opened": "2026-11-18T10:00:00Z",
    }))
}

fn build_run() -> Option<pb_proto::RunKey> {
    "p1/build#1".parse().ok()
}

/// The reviewed run's terminal, with what the agent last said in it.
fn session(run: &Option<pb_proto::RunKey>, cx: &mut App) -> Option<Entity<SessionPane>> {
    use base64::Engine as _;
    let picked = Picked {
        run: run.clone()?,
        terminal: serde_json::from_value(json!("00000000-0000-0000-0001-000000000001")).ok()?,
        state: RunState::Live,
        ended: None,
    };
    let said = "\x1b[1m> Why encode `back` yourself?\x1b[0m\r\n\r\n\
                The router doesn't, and an unescaped `&` would cut the query short.\r\n";
    let frame: pb_proto::Frame = serde_json::from_value(json!({
        "seq": 1, "t": 10,
        "bytes_b64": base64::engine::general_purpose::STANDARD.encode(said),
    }))
    .ok()?;
    let pane = cx.new(|cx| SessionPane::new(picked, None, cx));
    pane.update(cx, |pane, cx| pane.feed(&frame, cx));
    Some(pane)
}

/// A comment on an added line and one on the line it replaced.
fn comments() -> Comments {
    [
        (Side::Old, "Keep the plain redirect for API calls."),
        (Side::New, "Encode `back` before it goes in the URL."),
    ]
    .into_iter()
    .map(|(side, text)| {
        let anchor = Anchor {
            file: "src/login.rs".into(),
            line: 14,
            side,
            diff: None,
        };
        (anchor, text.to_string())
    })
    .collect()
}

/// The page in `state`, kept under `key` across frames.
pub(crate) fn page(
    key: String,
    state: &'static str,
    summary: PatchSummary,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let fixtures = (view(&summary), ask(&summary, state), "p1/build#1".parse());
    let (Ok(view), Ok(ask), Ok(run)) = fixtures else {
        return div()
            .child("the review fixtures don't parse")
            .into_any_element();
    };
    let theme_of_page = theme.clone();
    let page = window.use_keyed_state(key, cx, move |window, cx| {
        let patch = summary.id;
        let store = cx.new(|_| Store::default());
        store.update(cx, |store, _| {
            store.hear(Heard::Patches(vec![summary]));
            store.hear(Heard::Patch(Box::new(view)));
            store.hear(Heard::Asks(vec![ask]));
        });
        let answering = cx.new(|_| Answering::default());
        if let ("comments" | "unsent", Ok(build)) = (state, "p1/build#1".parse()) {
            answering.update(cx, |answering, _| {
                *answering.comments_mut((patch, build)) = comments();
            });
        }
        // Gone before the page opens: its comments can't be sent.
        if state == "unsent" {
            store.update(cx, |store, _| store.hear(Heard::Asks(Vec::new())));
        }
        let mut page = ReviewPage::new(store, answering, None, patch, run, window, cx);
        page.theme = Some(theme_of_page);
        // With no ask to say its scope, `unsent` opens on the run's diff.
        if let Ok(diff) = diff(state) {
            let run = page.picked.clone();
            page.heard_diff(patch, run, Ok(diff), cx);
        }
        let handoff = "## What I did\nThe redirect keeps the query string.\n\n\
                       ## For the next step\nTry a path with `&` in it.";
        if let Ok(build) = "p1/build#1".parse() {
            page.heard_handoff(patch, build, Ok(handoff.into()), cx);
        }
        match state {
            "handoffs" => page.set_tab(ReviewTab::Handoffs, window, cx),
            "session" => {
                page.set_session(session(&build_run(), cx), cx);
                page.set_tab(ReviewTab::Session, window, cx);
            }
            // The daemon refused typing into the run's terminal: the tab says so.
            "session-headless" => {
                let pane = session(&build_run(), cx);
                if let Some(pane) = &pane {
                    pane.update(cx, |pane, cx| {
                        pane.refused(pb_proto::code::HEADLESS_TERMINAL, "headless".into(), cx);
                    });
                }
                page.set_session(pane, cx);
                page.set_tab(ReviewTab::Session, window, cx);
            }
            _ => {}
        }
        page
    });
    div()
        .w_full()
        .h(px(pb_theme::SIZE_GRAPH * 2.0))
        .bg(theme.bg_ground)
        .child(page)
        .into_any_element()
}
