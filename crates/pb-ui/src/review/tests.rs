use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use pb_proto::{AskAnswer, AskView, DiffView, PatchView, ReviewAnswer, RunKey};
use serde_json::{Value, json};

use super::*;
use crate::rail::tests::{Rig, base, open};
use crate::store::Heard;
use crate::store::tests::{ask_with, patch};

fn key(text: &str) -> RunKey {
    text.parse().expect("a run key")
}

fn review_ask(scope: &str) -> AskView {
    ask_with(
        1,
        1,
        "review",
        json!({"run": "p1/build#1", "text": format!("review `p1/build#1`: {scope}")}),
    )
}

fn run(key: &str, state: &str, second: u32) -> Value {
    json!({
        "key": key, "state": state, "outcome": (state == "done").then_some("success"),
        "runs_used": 1, "terminal": null, "handoff": false,
        "started": format!("2026-12-07T10:00:{second:02}Z"), "ended": null,
    })
}

/// Patch 1: `plan` done, `build` under review, then a `check` shell run.
fn view() -> PatchView {
    let step = |id: &str, kind: &str, run: Value| json!({"id": id, "kind": kind, "max_runs": 3, "runs": [run]});
    serde_json::from_value(json!({
        "summary": patch(1, "needs-you"),
        "steps": [
            step("build", "agent", run("p1/build#1", "live", 2)),
            step("check", "shell", run("p1/check#1", "done", 3)),
            step("plan", "agent", run("p1/plan#1", "done", 1)),
        ],
        "edges_taken": [],
        "asks": [],
    }))
    .expect("a patch view")
}

/// Two files; the unified text has only the first when `cut`.
fn diff(cut: bool) -> DiffView {
    let mut unified = "diff --git a/a.rs b/a.rs\n@@ -1 +1 @@\n-one\n+two\n".to_string();
    if !cut {
        unified.push_str("diff --git a/b.rs b/b.rs\nnew file mode 100644\n@@ -0,0 +1 @@\n+b\n");
    }
    serde_json::from_value(json!({
        "recorded": true,
        "files": [
            {"path": "a.rs", "added": 1, "removed": 1},
            {"path": "b.rs", "added": 1, "removed": 0},
        ],
        "unified": unified,
        "cut": cut,
    }))
    .expect("a diff")
}

fn tell(rig: &Rig, heard: Heard, cx: &mut VisualTestContext) {
    let _ = rig.tell.send(heard);
    // The shell polls its channel every 50 ms.
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
}

fn page(rig: &Rig, cx: &mut VisualTestContext) -> Option<Entity<ReviewPage>> {
    cx.read_entity(&rig.shell, |shell, _| shell.review.clone())
}

fn read<T>(
    rig: &Rig,
    cx: &mut VisualTestContext,
    of: impl FnOnce(&ReviewPage, &gpui::App) -> T,
) -> T {
    let page = page(rig, cx).expect("the review page is open");
    cx.update(|_, cx| of(page.read(cx), cx))
}

fn calls(rig: &Rig) -> Vec<ReviewCall> {
    rig.reviews.try_iter().collect()
}

fn diff_call(run: Option<&str>) -> ReviewCall {
    ReviewCall::Diff {
        patch: patch(1, "running").id,
        run: run.map(key),
    }
}

fn heard_diff(run: Option<&str>, view: DiffView) -> Heard {
    Heard::Diff {
        patch: patch(1, "running").id,
        run: run.map(key),
        result: Ok(view),
    }
}

/// A window with the review ask, its card's "Open review" pressed.
fn reviewing<'a>(cx: &'a mut TestAppContext, scope: &str) -> (Rig, &'a mut VisualTestContext) {
    let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![review_ask(scope)]);
    cx.simulate_keystrokes("o");
    cx.run_until_parked();
    tell(&rig, Heard::Patch(Box::new(view())), cx);
    (rig, cx)
}

fn answers(rig: &Rig) -> Vec<AskAnswer> {
    rig.answers.try_iter().collect()
}

#[gpui::test]
fn a_review_ask_opens_the_review_page_on_its_run(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "its diff");

    let sent = calls(&rig);
    let (reviewed, picked, tab) = read(&rig, cx, |page, _| {
        (page.reviewed().clone(), page.picked().cloned(), page.tab())
    });

    assert_eq!(reviewed, key("p1/build#1"));
    assert_eq!(picked, Some(key("p1/build#1")));
    assert_eq!(tab, ReviewTab::Files);
    assert!(sent.contains(&diff_call(Some("p1/build#1"))), "{sent:?}");
    assert!(cx.debug_bounds("review-page").is_some());
    assert!(cx.debug_bounds("review-bar").is_some());
}

#[gpui::test]
fn the_ask_queue_layer_opens_the_review_page_too(cx: &mut TestAppContext) {
    let (rig, cx) = open(
        cx,
        vec![patch(1, "needs-you")],
        vec![review_ask("its diff")],
    );

    cx.simulate_keystrokes("cmd-k o");
    cx.run_until_parked();

    assert!(page(&rig, cx).is_some());
    assert!(cx.read_entity(&rig.shell, |shell, _| shell.layer.is_none()));
}

#[gpui::test]
fn a_phase_scoped_review_shows_the_phase_diff_and_its_runs(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "the phase's diff");
    let opened = calls(&rig);

    let choices = read(&rig, cx, |page, cx| page.run_choices(cx));
    let picked = read(&rig, cx, |page, _| page.picked().cloned());
    let shown = page(&rig, cx).expect("a page");
    shown.update(cx, |page, cx| page.pick_run(Some(key("p1/plan#1")), cx));
    cx.run_until_parked();

    assert_eq!(picked, None);
    assert!(opened.contains(&diff_call(None)), "{opened:?}");
    assert_eq!(
        choices,
        [
            None,
            Some(key("p1/plan#1")),
            Some(key("p1/build#1")),
            Some(key("p1/check#1"))
        ]
    );
    assert_eq!(calls(&rig), [diff_call(Some("p1/plan#1"))]);
}

#[gpui::test]
fn the_file_list_stays_whole_when_the_diff_is_cut(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "its diff");

    tell(&rig, heard_diff(Some("p1/build#1"), diff(true)), cx);
    let paths: Vec<String> = read(&rig, cx, |page, _| {
        page.file_rows().into_iter().map(|row| row.path).collect()
    });
    let banner = cx.debug_bounds("review-cut");
    let shown = page(&rig, cx).expect("a page");
    shown.update(cx, |page, cx| page.pick_file("b.rs".into(), cx));
    let past = read(&rig, cx, |page, _| page.diff_note());

    assert_eq!(paths, ["a.rs", "b.rs"]);
    assert!(banner.is_some());
    assert_eq!(
        past.as_deref(),
        Some("The diff of this file isn't shown: it is past the cut.")
    );
}

#[gpui::test]
fn an_unrecorded_run_says_there_is_nothing_to_compare(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "its diff");

    tell(
        &rig,
        heard_diff(Some("p1/build#1"), DiffView::unrecorded()),
        cx,
    );

    let (rows, note) = read(&rig, cx, |page, _| (page.file_rows(), page.diff_note()));
    assert!(rows.is_empty());
    assert_eq!(
        note.as_deref(),
        Some("Nothing to compare: this run has no restore point.")
    );
    assert!(cx.debug_bounds("review-files").is_none());
}

#[gpui::test]
fn approve_answers_the_review_ask(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "its diff");

    cx.simulate_keystrokes("enter");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    let one = review_ask("its diff");
    assert_eq!(
        answers(&rig),
        [AskAnswer {
            review: Some(ReviewAnswer::Approve),
            ..base(one.id)
        }]
    );
    assert!(cx.debug_bounds("review-bar").is_none());
}

#[gpui::test]
fn changes_sends_the_text_and_changes_fresh_sends_fresh(cx: &mut TestAppContext) {
    let changes = |fresh| AskAnswer {
        review: Some(ReviewAnswer::Changes { fresh }),
        text: Some("rename it".into()),
        ..base(review_ask("its diff").id)
    };

    let (rig, window) = reviewing(cx, "its diff");
    window.simulate_keystrokes("tab");
    window.simulate_input("rename it");
    window.simulate_keystrokes("enter");
    let plain = answers(&rig);

    let (rig, window) = reviewing(cx, "its diff");
    window.simulate_keystrokes("tab");
    window.simulate_input("rename it");
    window.simulate_keystrokes("alt-enter");
    let fresh = answers(&rig);

    assert_eq!(plain, [changes(false)]);
    assert_eq!(fresh, [changes(true)]);
}

#[gpui::test]
fn the_handoffs_tab_shows_every_handoff_of_the_phase(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "its diff");
    let sent = calls(&rig);
    for run in ["p1/build#1", "p1/plan#1", "p1/check#1"] {
        let handoff = Heard::Handoff {
            patch: patch(1, "running").id,
            run: key(run),
            result: Ok(format!("handoff of {run}")),
        };
        tell(&rig, handoff, cx);
    }

    cx.simulate_keystrokes("right");
    cx.run_until_parked();

    let (tab, rows) = read(&rig, cx, |page, cx| (page.tab(), page.handoff_rows(cx)));
    assert_eq!(tab, ReviewTab::Handoffs);
    let keys: Vec<RunKey> = rows.iter().map(|row| row.key.clone()).collect();
    assert_eq!(
        keys,
        [key("p1/build#1"), key("p1/plan#1"), key("p1/check#1")]
    );
    assert_eq!(
        rows.iter().map(|row| row.open).collect::<Vec<_>>(),
        [true, false, false]
    );
    assert_eq!(rows[0].text.as_deref(), Some("handoff of p1/build#1"));
    assert_eq!(rows[1].text.as_deref(), Some("handoff of p1/plan#1"));
    for run in keys {
        let wanted = ReviewCall::Handoff {
            patch: patch(1, "running").id,
            run,
        };
        assert!(sent.contains(&wanted), "{sent:?}");
    }
    assert!(cx.debug_bounds("review-bar").is_some());
}

#[gpui::test]
fn a_run_without_a_valid_handoff_is_listed_and_says_so(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "its diff");

    let refused = Heard::Handoff {
        patch: patch(1, "running").id,
        run: key("p1/plan#1"),
        result: Err("run p1/plan#1 has no handoff".into()),
    };
    tell(&rig, refused, cx);

    let rows = read(&rig, cx, |page, cx| page.handoff_rows(cx));
    let plan = rows
        .iter()
        .find(|row| row.key == key("p1/plan#1"))
        .expect("listed");
    assert_eq!(plan.text, None);
    assert_eq!(
        plan.note.as_deref(),
        Some("No valid handoff: run p1/plan#1 has no handoff")
    );
}

#[gpui::test]
fn a_done_run_without_a_review_ask_opens_read_only(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, vec![patch(1, "finished")], vec![]);
    crate::rail::tests::pick(&rig, 1, cx);
    tell(&rig, Heard::Patch(Box::new(view())), cx);

    let review = cx
        .debug_bounds("rail-run-review-p1/plan#1")
        .expect("a done run can be reviewed");
    cx.simulate_click(review.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");

    let reviewed = read(&rig, cx, |page, _| page.reviewed().clone());
    assert_eq!(reviewed, key("p1/plan#1"));
    assert!(cx.debug_bounds("review-page").is_some());
    assert!(cx.debug_bounds("review-bar").is_none());
    assert!(cx.debug_bounds("rail-run-review-p1/build#1").is_none());
    assert_eq!(answers(&rig), []);
}

#[gpui::test]
fn esc_never_sends_an_answer_from_the_review_page(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "its diff");

    cx.simulate_keystrokes("tab");
    cx.simulate_input("rename it");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let after_one = page(&rig, cx).is_some();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert!(after_one, "the first Esc only leaves the text field");
    assert!(page(&rig, cx).is_none());
    assert_eq!(answers(&rig), []);
}

#[gpui::test]
fn enter_with_a_note_typed_does_not_approve(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "its diff");

    cx.simulate_keystrokes("tab");
    cx.simulate_input("rename it");
    cx.simulate_keystrokes("escape enter");
    cx.run_until_parked();

    assert_eq!(answers(&rig), []);
}

#[gpui::test]
fn an_ask_closed_elsewhere_takes_the_answer_bar_away_and_a_new_one_refetches(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = reviewing(cx, "its diff");
    calls(&rig);

    tell(&rig, Heard::Asks(vec![]), cx);
    let gone = cx.debug_bounds("review-bar");
    cx.simulate_keystrokes("enter");
    tell(&rig, Heard::Asks(vec![review_ask("its diff")]), cx);

    assert!(gone.is_none());
    assert_eq!(answers(&rig), []);
    assert!(cx.debug_bounds("review-bar").is_some());
    assert!(calls(&rig).contains(&diff_call(Some("p1/build#1"))));
}

#[gpui::test]
fn a_refused_answer_brings_the_bar_back_with_why(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "its diff");

    cx.simulate_keystrokes("enter");
    let refused = Heard::Answered {
        ask: review_ask("its diff").id,
        result: Err(crate::store::Refusal {
            why: "the terminal is gone".into(),
            unfinished: false,
        }),
    };
    tell(&rig, refused, cx);

    assert!(cx.debug_bounds("review-bar").is_some());
    assert!(cx.debug_bounds("review-said").is_some());
}

#[gpui::test]
fn the_gallery_renders_every_state_of_the_review_page(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::skin::set(cx, pb_theme::Appearance::Dark);
    });
    let dir = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
    for (state, shows) in [
        ("files", "review-files"),
        ("handoffs", "review-handoff-p1/build#1"),
        ("cut", "review-cut"),
        ("unrecorded", "review-bar"),
        ("comments", "review-comment-old-14"),
        ("unsent", "review-unsent"),
        ("phase-end", "review-key-Continue"),
    ] {
        let named = format!("review-page/{state}").parse().expect("an entry");
        let file = dir.path().join(state);

        let (_gallery, window) =
            cx.add_window_view(|_, cx| crate::gallery::Gallery::new(Some(named), file, cx));
        window.run_until_parked();

        assert!(window.debug_bounds(shows).is_some(), "{state}");
    }
}

#[gpui::test]
fn an_ask_closing_under_the_text_field_leaves_the_page_its_keys(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "its diff");

    cx.simulate_keystrokes("tab");
    tell(&rig, Heard::Asks(vec![]), cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert!(page(&rig, cx).is_none());
}

/// `two` is line 2 of the old side; `zero` pushes the new side's numbers on.
fn commentable() -> DiffView {
    let unified = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n\
                   @@ -1,3 +1,3 @@\n+zero\n one\n-two\n three\n\
                   diff --git a/b.rs b/b.rs\nnew file mode 100644\n@@ -0,0 +1,2 @@\n+b\n+c\n";
    serde_json::from_value(json!({
        "recorded": true,
        "files": [
            {"path": "a.rs", "added": 1, "removed": 1},
            {"path": "b.rs", "added": 2, "removed": 0},
        ],
        "unified": unified,
        "cut": false,
    }))
    .expect("a diff")
}

/// The review page on `p1/build#1`'s diff, with lines to comment on.
fn commenting(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let (rig, cx) = reviewing(cx, "its diff");
    tell(&rig, heard_diff(Some("p1/build#1"), commentable()), cx);
    (rig, cx)
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
}

/// Clicks a line, types a comment and leaves the field.
fn comment(line: &'static str, text: &str, cx: &mut VisualTestContext) {
    click(line, cx);
    cx.simulate_input(text);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

fn show_file(rig: &Rig, path: &str, cx: &mut VisualTestContext) {
    let shown = page(rig, cx).expect("a page");
    shown.update(cx, |page, cx| page.pick_file(path.into(), cx));
    cx.run_until_parked();
}

fn changes_with(text: &str, fresh: bool) -> AskAnswer {
    AskAnswer {
        review: Some(ReviewAnswer::Changes { fresh }),
        text: Some(text.into()),
        ..base(review_ask("its diff").id)
    }
}

#[gpui::test]
fn line_comments_are_sent_as_one_changes_message(cx: &mut TestAppContext) {
    let (rig, cx) = commenting(cx);

    comment("review-line-new-1", "drop this", cx);
    comment("review-line-new-3", "name it", cx);
    let unsent = answers(&rig);
    cx.simulate_keystrokes("tab");
    cx.simulate_input("and add a test");
    cx.simulate_keystrokes("enter");

    assert_eq!(unsent, []);
    assert_eq!(
        answers(&rig),
        [changes_with(
            "a.rs:1\ndrop this\n\na.rs:3\nname it\n\nand add a test",
            false
        )]
    );
}

#[gpui::test]
fn comments_are_ordered_by_file_then_line(cx: &mut TestAppContext) {
    let (rig, cx) = commenting(cx);

    show_file(&rig, "b.rs", cx);
    comment("review-line-new-2", "third", cx);
    show_file(&rig, "a.rs", cx);
    comment("review-line-new-3", "second", cx);
    comment("review-line-new-1", "first", cx);
    cx.simulate_keystrokes("c");

    assert_eq!(
        answers(&rig),
        [changes_with(
            "a.rs:1\nfirst\n\na.rs:3\nsecond\n\nb.rs:2\nthird",
            false
        )]
    );
}

#[gpui::test]
fn a_comment_on_a_removed_line_names_the_old_line(cx: &mut TestAppContext) {
    let (rig, cx) = commenting(cx);

    comment("review-line-old-2", "keep it", cx);
    cx.simulate_keystrokes("c");

    assert_eq!(
        answers(&rig),
        [changes_with("a.rs:2 (removed)\nkeep it", false)]
    );
}

#[gpui::test]
fn changes_fresh_sends_the_comments_as_the_note(cx: &mut TestAppContext) {
    let (rig, cx) = commenting(cx);

    comment("review-line-new-1", "start over", cx);
    cx.simulate_keystrokes("f");

    assert_eq!(answers(&rig), [changes_with("a.rs:1\nstart over", true)]);
}

#[gpui::test]
fn comments_survive_an_ask_answered_elsewhere(cx: &mut TestAppContext) {
    let (rig, cx) = commenting(cx);
    comment("review-line-new-1", "drop this", cx);

    tell(&rig, Heard::Asks(vec![]), cx);
    let shown = cx.debug_bounds("review-unsent").is_some();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    tell(&rig, Heard::Asks(vec![review_ask("its diff")]), cx);
    // ⏎ dismisses the rail card's "Answered elsewhere" first.
    cx.simulate_keystrokes("enter o");
    cx.run_until_parked();
    tell(&rig, heard_diff(Some("p1/build#1"), commentable()), cx);
    let pending = cx.debug_bounds("review-comment-new-1").is_some();
    cx.simulate_keystrokes("c");

    assert!(shown, "said not sent");
    assert!(pending);
    assert_eq!(answers(&rig), [changes_with("a.rs:1\ndrop this", false)]);
}

#[gpui::test]
fn discarding_a_comment_takes_it_out_of_the_message(cx: &mut TestAppContext) {
    let (rig, cx) = commenting(cx);
    comment("review-line-new-1", "drop this", cx);
    comment("review-line-new-3", "name it", cx);

    click("review-discard-new-1", cx);
    cx.simulate_keystrokes("c");

    assert_eq!(answers(&rig), [changes_with("a.rs:3\nname it", false)]);
}

#[gpui::test]
fn enter_with_comments_pending_does_not_approve(cx: &mut TestAppContext) {
    let (rig, cx) = commenting(cx);
    comment("review-line-new-1", "drop this", cx);

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(answers(&rig), []);
    assert!(cx.debug_bounds("review-said").is_some());
}

#[gpui::test]
fn comments_stay_until_the_daemon_takes_them(cx: &mut TestAppContext) {
    let (rig, cx) = commenting(cx);
    comment("review-line-new-1", "drop this", cx);
    let ask = review_ask("its diff").id;

    cx.simulate_keystrokes("c");
    let refused = Heard::Answered {
        ask,
        result: Err(crate::store::Refusal {
            why: "the terminal is gone".into(),
            unfinished: false,
        }),
    };
    tell(&rig, refused, cx);
    let kept = cx.debug_bounds("review-comment-new-1").is_some();
    cx.simulate_keystrokes("c");
    tell(
        &rig,
        Heard::Answered {
            ask,
            result: Ok(()),
        },
        cx,
    );
    tell(&rig, Heard::Asks(vec![]), cx);

    assert!(kept);
    assert!(cx.debug_bounds("review-comment-new-1").is_none());
    assert!(cx.debug_bounds("review-unsent").is_none());
}

fn next_ask() -> AskView {
    ask_with(
        1,
        1,
        "next",
        json!({"run": "p1/build#1", "why": "ended(fail)", "steps": ["plan", "build"]}),
    )
}

/// A window with a phase's end, its card's "Open review" pressed.
fn judging(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![next_ask()]);
    cx.simulate_keystrokes("o");
    cx.run_until_parked();
    tell(&rig, Heard::Patch(Box::new(view())), cx);
    (rig, cx)
}

#[gpui::test]
fn a_phase_end_opens_the_review_page_with_its_actions(cx: &mut TestAppContext) {
    let (rig, cx) = judging(cx);
    let sent = calls(&rig);
    let picked = read(&rig, cx, |page, _| page.picked().cloned());

    for key in [
        "review-key-Continue",
        "review-key-Rerun",
        "review-key-Go to step",
        "review-key-Follow up",
        "review-key-Close",
    ] {
        assert!(cx.debug_bounds(key).is_some(), "{key}");
    }
    tell(&rig, heard_diff(None, commentable()), cx);
    comment("review-line-new-1", "drop this", cx);
    cx.simulate_keystrokes("g 2");

    assert_eq!(picked, None);
    assert!(sent.contains(&diff_call(None)), "{sent:?}");
    assert_eq!(
        answers(&rig),
        [AskAnswer {
            action: Some(pb_proto::AnswerAction::GoToStep {
                step: pb_proto::StepId::new("build").expect("a step")
            }),
            text: Some("a.rs:1\ndrop this".into()),
            ..base(next_ask().id)
        }]
    );
}

#[gpui::test]
fn the_count_lists_the_comments_the_diff_does_not_show(cx: &mut TestAppContext) {
    let (rig, cx) = commenting(cx);
    comment("review-line-new-1", "drop this", cx);
    tell(
        &rig,
        heard_diff(Some("p1/build#1"), DiffView::unrecorded()),
        cx,
    );

    click("review-count", cx);
    click("review-discard-listed-new-1", cx);

    assert_eq!(read(&rig, cx, |page, cx| page.pending(cx)), 0);
}

#[gpui::test]
fn a_refused_close_with_delete_asks_again_on_the_page(cx: &mut TestAppContext) {
    let (rig, cx) = judging(cx);

    cx.simulate_keystrokes("c 3 enter");
    let first = answers(&rig);
    let refused = Heard::Answered {
        ask: next_ask().id,
        result: Err(crate::store::Refusal {
            why: "1 unmerged commit".into(),
            unfinished: true,
        }),
    };
    tell(&rig, refused, cx);
    cx.simulate_keystrokes("enter");

    assert_eq!(first.len(), 1);
    assert_eq!(
        answers(&rig).iter().map(|a| a.confirm).collect::<Vec<_>>(),
        [true]
    );
}

#[gpui::test]
fn a_close_does_not_send_the_comments(cx: &mut TestAppContext) {
    let (rig, cx) = judging(cx);
    tell(&rig, heard_diff(None, commentable()), cx);
    comment("review-line-new-1", "drop this", cx);

    cx.simulate_keystrokes("c 1");
    cx.run_until_parked();

    let sent = answers(&rig);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].text, None);
    assert!(matches!(
        sent[0].action,
        Some(pb_proto::AnswerAction::Close { .. })
    ));
}

#[gpui::test]
fn a_line_clicked_and_left_empty_keeps_no_comment_row(cx: &mut TestAppContext) {
    let (rig, cx) = commenting(cx);

    click("review-line-new-1", cx);
    click("review-line-new-3", cx);
    let after_line = cx.debug_bounds("review-comment-new-1").is_some();
    show_file(&rig, "b.rs", cx);
    show_file(&rig, "a.rs", cx);

    assert!(
        !after_line,
        "an empty comment row stayed under the first line"
    );
    assert!(cx.debug_bounds("review-comment-new-3").is_none());
    assert_eq!(read(&rig, cx, |page, cx| page.pending(cx)), 0);
}

#[gpui::test]
fn a_phase_end_opening_under_a_run_review_shows_the_phase_diff(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "its diff");
    let before = read(&rig, cx, |page, _| page.picked().cloned());

    tell(&rig, Heard::Asks(vec![next_ask()]), cx);

    assert_eq!(before, Some(key("p1/build#1")));
    assert_eq!(read(&rig, cx, |page, _| page.picked().cloned()), None);
    assert!(calls(&rig).contains(&diff_call(None)));
    assert!(cx.debug_bounds("review-key-Close").is_some());
}

#[gpui::test]
fn a_phase_end_opening_under_a_run_review_asks_for_the_phase_diff_once(cx: &mut TestAppContext) {
    let (rig, cx) = reviewing(cx, "its diff");

    tell(&rig, Heard::Asks(vec![next_ask()]), cx);

    let asked = calls(&rig)
        .into_iter()
        .filter(|call| *call == diff_call(None))
        .count();
    assert_eq!(asked, 1);
}
