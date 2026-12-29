//! The Asks and Handoffs widgets, through the window.

use std::path::Path;
use std::sync::mpsc;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use pb_proto::{AskId, AskView, PatchSummary, PatchView};
use serde_json::{Value, json};

use crate::layout::{Kind, Scope};
use crate::rail::AskRail;
use crate::rail::tests::{Rig, base, open, pick, rail};
use crate::review::ReviewCall;
use crate::shell::{Shell, bind_keys};
use crate::store::Heard;
use crate::store::tests::{ask, ask_with, patch};

type Cx<'a> = &'a mut VisualTestContext;

fn two_patches() -> Vec<PatchSummary> {
    vec![patch(1, "needs-you"), patch(2, "needs-you")]
}

fn three_asks() -> Vec<AskView> {
    vec![
        ask(1, 1, "permission"),
        ask(2, 2, "question"),
        ask_with(3, 2, "next", json!({"why": "failed(run)"})),
    ]
}

fn listed(rig: &Rig, cx: Cx<'_>) -> Vec<AskId> {
    let rail = rail(rig, cx);
    cx.update(|_, cx| rail.read(cx).listed(cx))
        .into_iter()
        .map(|ask| ask.id)
        .collect()
}

fn set_settings(shell: &Entity<Shell>, cx: Cx<'_>, id: &str, settings: Value) {
    shell.update(cx, |shell, cx| shell.set_settings(id, settings, cx));
    cx.run_until_parked();
}

fn set_scope(shell: &Entity<Shell>, cx: Cx<'_>, id: &str, scope: Scope) {
    shell.update(cx, |shell, cx| shell.set_scope(id, scope, cx));
    cx.run_until_parked();
}

fn drawn(cx: Cx<'_>, id: &'static str) -> bool {
    cx.run_until_parked();
    cx.debug_bounds(id).is_some()
}

fn click(cx: Cx<'_>, id: &'static str) {
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
}

/// A view of patch `n` whose `build` step ran once and wrote a handoff.
fn view_with_handoff(n: u8) -> PatchView {
    serde_json::from_value(json!({
        "summary": patch(n, "running"),
        "steps": [{
            "id": "build",
            "kind": "agent",
            "max_runs": 3,
            "runs": [{
                "key": format!("p1/build#{n}"),
                "state": "done",
                "outcome": "success",
                "runs_used": 1,
                "terminal": null,
                "handoff": true
            }]
        }],
        "edges_taken": [],
        "graph": {"edges": []},
        "asks": []
    }))
    .expect("a patch view")
}

fn hear(rig: &Rig, item: Heard, cx: Cx<'_>) {
    let _ = rig.tell.send(item);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(200));
    cx.run_until_parked();
}

fn handoff_asked(rig: &Rig) -> Option<ReviewCall> {
    rig.reviews.try_iter().last()
}

#[gpui::test]
fn asks_lists_every_patchs_asks_with_a_count(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), three_asks());

    pick(&rig, 1, cx);

    let all: Vec<AskId> = three_asks().iter().map(|ask| ask.id).collect();
    assert_eq!(listed(&rig, cx), all);
    let count = cx.update(|_, cx| rig.shell.read(cx).asks_count("rail", cx));
    assert_eq!(count, Some(3));
    assert!(drawn(cx, "asks-count-3"));
    assert!(drawn(cx, "asks-row-1"));
    assert!(drawn(cx, "asks-row-2"));
}

#[gpui::test]
fn the_kinds_and_scope_settings_filter_asks(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), three_asks());
    let [permission, question, failed] = [0, 1, 2].map(|at| three_asks()[at].id);
    pick(&rig, 1, cx);

    set_settings(&rig.shell, cx, "rail", json!({"hidden": ["failed"]}));
    assert_eq!(listed(&rig, cx), [permission, question]);

    set_settings(&rig.shell, cx, "rail", json!({"hidden": ["permission"]}));
    assert_eq!(listed(&rig, cx), [question, failed]);

    set_settings(&rig.shell, cx, "rail", Value::Null);
    set_scope(&rig.shell, cx, "rail", Scope::Selected);
    assert_eq!(listed(&rig, cx), [permission]);
}

#[gpui::test]
fn a_quick_answer_answers_without_opening_the_patch(cx: &mut TestAppContext) {
    let asks = vec![ask(1, 1, "question"), ask(2, 2, "permission")];
    let (rig, cx) = open(cx, two_patches(), asks);
    let before = cx.update(|_, cx| rig.shell.read(cx).store.read(cx).pick);

    click(cx, "asks-row-1-Allow");

    let sent = rig.answers.try_recv().expect("an answer");
    assert_eq!(
        sent,
        pb_proto::AskAnswer {
            choice: Some("allow".into()),
            ..base(ask(2, 2, "permission").id)
        }
    );
    let after = cx.update(|_, cx| rig.shell.read(cx).store.read(cx).pick);
    assert_eq!(after, before);
    assert_eq!(listed(&rig, cx), [ask(1, 1, "question").id]);
}

#[gpui::test]
fn handoffs_follows_the_selected_patch(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), Vec::new());
    for n in [1, 2] {
        hear(&rig, Heard::Patch(Box::new(view_with_handoff(n))), cx);
    }
    let runs = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| rig.shell.read(cx).handoff_runs("handoffs", cx))
            .into_iter()
            .map(|run| run.to_string())
            .collect::<Vec<_>>()
    };

    pick(&rig, 1, cx);
    assert_eq!(runs(cx), ["p1/build#1"]);
    pick(&rig, 2, cx);

    assert_eq!(runs(cx), ["p1/build#2"]);
    assert!(drawn(cx, "handoff-row-0"));
}

#[gpui::test]
fn a_handoff_opens_as_markdown_where_the_setting_says(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), Vec::new());
    hear(&rig, Heard::Patch(Box::new(view_with_handoff(1))), cx);
    pick(&rig, 1, cx);
    let patch = patch(1, "running").id;
    let run: pb_proto::RunKey = view_with_handoff(1).steps[0].runs[0].key.clone();

    for (setting, place) in [
        ("modal", "handoff-modal"),
        ("tab", "handoff-tab"),
        ("panel", "handoff-panel"),
    ] {
        set_settings(&rig.shell, cx, "handoffs", json!({"open_as": setting}));
        click(cx, "handoff-row-0");
        assert_eq!(
            handoff_asked(&rig),
            Some(ReviewCall::Handoff {
                patch,
                run: run.clone()
            })
        );
        hear(
            &rig,
            Heard::Handoff {
                patch,
                run: run.clone(),
                result: Ok("## What I did\n\n- built it".into()),
            },
            cx,
        );
        assert!(drawn(cx, place), "{setting}");
        assert!(drawn(cx, "handoff-markdown"), "{setting}");
        click(cx, "handoff-close");
        assert!(!drawn(cx, place), "{setting} closed");
    }
}

#[gpui::test]
fn a_handoff_opened_on_the_patch_page_leaves_the_composer(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), Vec::new());
    hear(&rig, Heard::Patch(Box::new(view_with_handoff(1))), cx);
    pick(&rig, 1, cx);

    for (setting, place) in [("tab", "handoff-tab"), ("panel", "handoff-panel")] {
        set_settings(&rig.shell, cx, "handoffs", json!({"open_as": setting}));
        cx.simulate_keystrokes("cmd-n");
        assert!(drawn(cx, "composer"), "{setting}");

        click(cx, "handoff-row-0");

        assert!(drawn(cx, place), "{setting}");
        assert!(!drawn(cx, "composer"), "{setting}");
        click(cx, "handoff-close");
    }
}

fn open_at<'a>(cx: &'a mut TestAppContext, path: &Path) -> (Entity<Shell>, Cx<'a>) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::skin::set(cx, pb_theme::Appearance::Dark);
        bind_keys(cx);
    });
    let (tell, heard) = mpsc::channel();
    let _ = tell.send(Heard::Patches(two_patches()));
    let path = Some(path.to_path_buf());
    let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, path));
    cx.run_until_parked();
    (shell, cx)
}

#[gpui::test]
fn the_widgets_settings_survive_a_restart(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("layout.json");
    let asks = json!({"hidden": ["review"], "one_line": true, "quick": false});
    let handoffs = json!({"open_as": "panel"});
    let (shell, cx) = open_at(cx, &path);
    set_settings(&shell, cx, "rail", asks.clone());
    set_settings(&shell, cx, "handoffs", handoffs.clone());
    set_scope(&shell, cx, "rail", Scope::Selected);
    shell.update(cx, |shell, cx| shell.save_now(cx));

    let (again, cx) = open_at(cx, &path);

    let kept = cx.update(|_, cx| {
        again
            .read(cx)
            .widgets()
            .iter()
            .filter(|widget| matches!(widget.kind, Kind::Rail | Kind::Handoffs))
            .map(|widget| (widget.settings.clone(), widget.scope.clone()))
            .collect::<Vec<_>>()
    });
    assert_eq!(kept, [(asks, Scope::Selected), (handoffs, Scope::Selected)]);
    let rail: Entity<AskRail> = cx.update(|_, cx| again.read(cx).rail.clone());
    let settings = cx.update(|_, cx| rail.read(cx).settings().clone());
    assert!(settings.one_line && !settings.quick);
}

/// Opens the handoff of patch 1's run where `setting` says.
fn open_handoff<'a>(
    cx: &'a mut TestAppContext,
    setting: &str,
    asks: Vec<AskView>,
) -> (Rig, Cx<'a>) {
    let (rig, cx) = open(cx, two_patches(), asks);
    hear(&rig, Heard::Patch(Box::new(view_with_handoff(1))), cx);
    pick(&rig, 1, cx);
    set_settings(&rig.shell, cx, "handoffs", json!({"open_as": setting}));
    click(cx, "handoff-row-0");
    (rig, cx)
}

#[gpui::test]
fn escape_closes_a_handoff_modal_and_no_key_answers_behind_it(cx: &mut TestAppContext) {
    let (rig, cx) = open_handoff(cx, "modal", vec![ask(1, 1, "permission")]);

    cx.simulate_keystrokes("enter d cmd-k");
    assert!(drawn(cx, "handoff-modal"));
    cx.simulate_keystrokes("escape");

    assert!(!drawn(cx, "handoff-modal"));
    assert!(rig.answers.try_recv().is_err());
}

#[gpui::test]
fn closing_a_handoff_tab_takes_it_off_the_bar(cx: &mut TestAppContext) {
    let (rig, cx) = open_handoff(cx, "tab", Vec::new());
    let tabs = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| rig.shell.read(cx).tab_list(cx))
            .0
            .into_iter()
            .map(|tab| tab.label)
            .collect::<Vec<_>>()
    };
    assert_eq!(tabs(cx), ["handoff build#1"]);

    click(cx, "tab-close");

    assert!(tabs(cx).is_empty());
    assert!(!drawn(cx, "handoff-tab"));
}

#[gpui::test]
fn a_handoff_panel_stays_with_its_patch(cx: &mut TestAppContext) {
    let (rig, cx) = open_handoff(cx, "panel", Vec::new());

    pick(&rig, 2, cx);
    assert!(!drawn(cx, "handoff-panel"));
    pick(&rig, 1, cx);

    assert!(drawn(cx, "handoff-panel"));
}

#[gpui::test]
fn rows_have_no_answers_with_quick_answers_off(cx: &mut TestAppContext) {
    let asks = vec![ask(1, 1, "question"), ask(2, 2, "permission")];
    let (rig, cx) = open(cx, two_patches(), asks);

    set_settings(&rig.shell, cx, "rail", json!({"quick": false}));

    assert!(drawn(cx, "asks-row-1"));
    assert!(!drawn(cx, "asks-row-1-Allow"));
}

#[gpui::test]
fn a_click_on_a_row_puts_the_card_on_its_ask(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), three_asks());

    click(cx, "asks-row-2");

    assert_eq!(
        crate::rail::tests::shown(&rig, cx),
        Some(three_asks()[2].id)
    );
    assert!(rig.answers.try_recv().is_err());
}

/// `patch(n)` in the repo at `repo`.
fn patch_of(n: u8, repo: &str) -> PatchSummary {
    PatchSummary {
        repo: repo.into(),
        ..patch(n, "needs-you")
    }
}

fn only(repo: &str) -> Scope {
    Scope::All {
        repo: Some(repo.into()),
    }
}

fn draft(rig: &Rig, cx: Cx<'_>) -> String {
    let rail = rail(rig, cx);
    cx.update(|_, cx| rail.read(cx).draft(cx))
}

fn focus_draft(rig: &Rig, cx: Cx<'_>) {
    let rail = rail(rig, cx);
    rail.update_in(cx, |rail, window, cx| rail.focus_draft(window, cx));
    cx.run_until_parked();
}

fn empty_hint(rig: &Rig, cx: Cx<'_>) -> Option<String> {
    let rail = rail(rig, cx);
    cx.update(|_, cx| rail.read(cx).empty_hint(cx))
}

fn two_permissions() -> Vec<AskView> {
    vec![ask(1, 1, "permission"), ask(2, 2, "permission")]
}

#[gpui::test]
fn the_repo_scope_lists_only_that_repos_asks(cx: &mut TestAppContext) {
    let patches = vec![patch_of(1, "/work/one"), patch_of(2, "/work/two")];
    let (rig, cx) = open(cx, patches, three_asks());

    set_scope(&rig.shell, cx, "rail", only("/work/one"));
    assert_eq!(listed(&rig, cx), [three_asks()[0].id]);
    set_scope(&rig.shell, cx, "rail", only("/work/two"));

    assert_eq!(listed(&rig, cx), [three_asks()[1].id, three_asks()[2].id]);
    assert!(drawn(cx, "asks-count-2"));
}

#[gpui::test]
fn a_key_after_a_pick_answers_the_picked_patchs_ask(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), two_permissions());

    pick(&rig, 2, cx);
    cx.simulate_keystrokes("d");

    let sent = rig.answers.try_recv().expect("an answer");
    assert_eq!(sent.ask, two_permissions()[1].id);
}

#[gpui::test]
fn picking_a_patch_keeps_the_card_on_the_ask_of_it_that_it_shows(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), three_asks());
    click(cx, "asks-row-2");

    pick(&rig, 2, cx);

    assert_eq!(
        crate::rail::tests::shown(&rig, cx),
        Some(three_asks()[2].id)
    );
}

#[gpui::test]
fn no_bare_key_answers_another_patchs_ask(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), vec![ask(1, 1, "permission")]);

    pick(&rig, 2, cx);
    cx.simulate_keystrokes("d enter");
    assert!(rig.answers.try_recv().is_err());
    let rail = rail(&rig, cx);
    rail.update_in(cx, |rail, window, cx| rail.focus_card(window, cx));
    cx.simulate_keystrokes("d");

    let sent = rig
        .answers
        .try_recv()
        .expect("the card with the focus answers");
    assert_eq!(sent.ask, ask(1, 1, "permission").id);
}

#[gpui::test]
fn a_pick_leaves_the_card_on_the_note_being_typed(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), two_permissions());
    focus_draft(&rig, cx);
    cx.simulate_input("hi");

    pick(&rig, 2, cx);
    cx.simulate_input("x");

    assert_eq!(
        crate::rail::tests::shown(&rig, cx),
        Some(two_permissions()[0].id)
    );
    assert_eq!(draft(&rig, cx), "hix");
}

#[gpui::test]
fn asks_the_settings_hide_are_not_called_nothing(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), vec![ask(1, 1, "permission")]);

    set_settings(&rig.shell, cx, "rail", json!({"hidden": ["permission"]}));

    assert_eq!(
        empty_hint(&rig, cx).as_deref(),
        Some("1 ask hidden by this widget's settings")
    );
    assert!(drawn(cx, "ask-hidden"));
    assert!(!drawn(cx, "ask-empty"));
}

#[gpui::test]
fn only_other_patches_asks_count_as_elsewhere(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), three_asks());
    let hide = json!({"hidden": ["question", "failed"]});
    set_settings(&rig.shell, cx, "rail", hide);
    set_scope(&rig.shell, cx, "rail", Scope::Selected);

    pick(&rig, 2, cx);

    assert_eq!(
        empty_hint(&rig, cx).as_deref(),
        Some("2 asks hidden by this widget's settings · 1 in another patch →")
    );
}

#[gpui::test]
fn a_note_stays_on_its_ask_when_its_patch_leaves_the_repo_scope(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), two_permissions());
    set_scope(&rig.shell, cx, "rail", only(&patch(1, "running").repo));
    focus_draft(&rig, cx);
    cx.simulate_input("hi");

    hear(&rig, Heard::Patches(vec![patch(2, "needs-you")]), cx);
    cx.simulate_input("x");

    assert_eq!(
        crate::rail::tests::shown(&rig, cx),
        Some(two_permissions()[0].id)
    );
    assert_eq!(draft(&rig, cx), "hix");
}

#[gpui::test]
fn the_arrows_do_not_move_the_pick_behind_a_handoff_modal(cx: &mut TestAppContext) {
    let (rig, cx) = open_handoff(cx, "modal", Vec::new());

    cx.simulate_keystrokes("down");

    let picked = cx.update(|_, cx| rig.shell.read(cx).store.read(cx).pick);
    assert_eq!(picked, Some(patch(1, "running").id));
}

#[gpui::test]
fn a_pick_from_the_search_leaves_the_note_being_typed(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), two_permissions());
    focus_draft(&rig, cx);
    cx.simulate_input("hi");

    cx.simulate_keystrokes("cmd-p");
    cx.simulate_input("patch-2");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("x");

    let picked = cx.update(|_, cx| rig.shell.read(cx).store.read(cx).pick);
    assert_eq!(picked, Some(patch(2, "running").id));
    assert_eq!(draft(&rig, cx), "hix");
    assert_eq!(
        crate::rail::tests::shown(&rig, cx),
        Some(two_permissions()[0].id)
    );
}

#[gpui::test]
fn a_pick_turns_every_asks_widget_that_lists_all_patches(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), two_permissions());
    let second = rig.shell.update_in(cx, |shell, window, cx| {
        let id = shell.add_widget(Kind::Rail, window, cx);
        shell.rail_of(&id, cx)
    });
    set_scope(&rig.shell, cx, "rail", Scope::All { repo: None });

    pick(&rig, 2, cx);

    let theirs = Some(two_permissions()[1].id);
    assert_eq!(cx.update(|_, cx| second.read(cx).shown(cx)), theirs);
    assert_eq!(crate::rail::tests::shown(&rig, cx), theirs);
}

/// Picks patch `n` through the patch search.
fn search_for(n: u8, cx: Cx<'_>) {
    cx.simulate_keystrokes("cmd-p");
    cx.simulate_input(&format!("patch-{n}"));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

#[gpui::test]
fn a_card_with_the_focus_gives_it_up_when_the_picked_patch_has_no_ask(cx: &mut TestAppContext) {
    let asks = vec![ask(1, 1, "permission"), ask(2, 1, "permission")];
    let (rig, cx) = open(cx, two_patches(), asks.clone());
    click(cx, "asks-row-1");

    search_for(2, cx);
    cx.simulate_keystrokes("d");
    assert!(rig.answers.try_recv().is_err());
    click(cx, "asks-row-0");
    cx.simulate_keystrokes("d");

    let sent = rig.answers.try_recv().expect("a click gives the keys back");
    assert_eq!(sent.ask, asks[0].id);
}

#[gpui::test]
fn a_card_with_the_focus_keeps_it_when_a_pick_turns_it(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), three_asks());
    click(cx, "asks-row-1");
    click(cx, "asks-row-0");

    search_for(2, cx);

    let rail = rail(&rig, cx);
    assert!(cx.update(|window, cx| rail.read(cx).has_focus(window, cx)));
    assert_eq!(
        crate::rail::tests::shown(&rig, cx),
        Some(three_asks()[1].id)
    );
}

#[gpui::test]
fn a_refused_key_turns_the_card_to_the_picked_patchs_new_ask(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), vec![ask(1, 1, "permission")]);
    pick(&rig, 2, cx);
    hear(&rig, Heard::Asks(two_permissions()), cx);
    let shown = |cx: Cx<'_>| crate::rail::tests::shown(&rig, cx);
    assert_eq!(shown(cx), Some(two_permissions()[0].id));

    cx.simulate_keystrokes("d");
    assert!(rig.answers.try_recv().is_err());
    assert_eq!(shown(cx), Some(two_permissions()[1].id));
    cx.simulate_keystrokes("d");

    let sent = rig.answers.try_recv().expect("the second press answers");
    assert_eq!(sent.ask, two_permissions()[1].id);
}

#[gpui::test]
fn after_an_answer_the_card_goes_to_the_picked_patchs_next_ask(cx: &mut TestAppContext) {
    let asks: Vec<_> = [(1, 1), (2, 2), (3, 1), (4, 2)]
        .map(|(n, of)| ask(n, of, "permission"))
        .into();
    let (rig, cx) = open(cx, two_patches(), asks.clone());

    pick(&rig, 2, cx);
    cx.simulate_keystrokes("d d");

    let sent: Vec<AskId> = rig.answers.try_iter().map(|sent| sent.ask).collect();
    assert_eq!(sent, [asks[1].id, asks[3].id]);
}

#[gpui::test]
fn after_an_answer_a_card_with_the_focus_goes_to_the_next_ask_in_order(cx: &mut TestAppContext) {
    let asks: Vec<_> = [(1, 2), (2, 1), (3, 2)]
        .map(|(n, of)| ask(n, of, "permission"))
        .into();
    let (rig, cx) = open(cx, two_patches(), asks.clone());
    pick(&rig, 2, cx);
    let rail = rail(&rig, cx);
    rail.update_in(cx, |rail, window, cx| rail.focus_card(window, cx));

    cx.simulate_keystrokes("d");

    assert_eq!(crate::rail::tests::shown(&rig, cx), Some(asks[1].id));
}

#[gpui::test]
fn a_card_pinned_to_a_patch_gives_up_the_focus_when_another_is_picked(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, two_patches(), two_permissions());
    let first = Scope::Pinned {
        patch: patch(1, "running").id,
    };
    set_scope(&rig.shell, cx, "rail", first);
    let rail = rail(&rig, cx);
    rail.update_in(cx, |rail, window, cx| rail.focus_card(window, cx));

    search_for(2, cx);
    cx.simulate_keystrokes("d");

    assert!(rig.answers.try_recv().is_err());
}

#[gpui::test]
fn a_notice_dismissed_after_a_pick_brings_up_the_picked_patchs_ask(cx: &mut TestAppContext) {
    let asks: Vec<_> = [(1, 1), (2, 1), (3, 2)]
        .map(|(n, of)| ask(n, of, "permission"))
        .into();
    let (rig, cx) = open(cx, two_patches(), asks.clone());
    click(cx, "asks-row-1");
    click(cx, "asks-row-0");
    hear(&rig, Heard::Asks(asks[1..].to_vec()), cx);
    let rail = rail(&rig, cx);
    assert!(cx.update(|_, cx| rail.read(cx).notice()).is_some());

    search_for(2, cx);
    cx.simulate_keystrokes("enter");

    assert_eq!(cx.update(|_, cx| rail.read(cx).notice()), None);
    assert_eq!(crate::rail::tests::shown(&rig, cx), Some(asks[2].id));
}

#[gpui::test]
fn a_card_with_the_focus_stays_put_when_the_picked_patch_closes(cx: &mut TestAppContext) {
    let patches: Vec<_> = [1, 2, 3].map(|n| patch(n, "needs-you")).into();
    let asks: Vec<_> = [(1, 1), (2, 1), (3, 3)]
        .map(|(n, of)| ask(n, of, "permission"))
        .into();
    let (rig, cx) = open(cx, patches.clone(), asks.clone());
    pick(&rig, 2, cx);
    click(cx, "asks-row-1");
    click(cx, "asks-row-0");

    hear(
        &rig,
        Heard::Patches(vec![patches[0].clone(), patches[2].clone()]),
        cx,
    );
    let picked = cx.update(|_, cx| rig.shell.read(cx).store.read(cx).pick);
    assert_eq!(picked, Some(patches[2].id), "the list moved the pick");
    cx.simulate_keystrokes("d");

    let sent = rig.answers.try_recv().expect("the card keeps the keys");
    assert_eq!(sent.ask, asks[0].id);
}

#[gpui::test]
fn a_notice_keeps_the_focus_when_its_own_patch_is_picked(cx: &mut TestAppContext) {
    let asks: Vec<_> = [(1, 1), (2, 1), (3, 2)]
        .map(|(n, of)| ask(n, of, "permission"))
        .into();
    let (rig, cx) = open(cx, two_patches(), asks.clone());
    pick(&rig, 2, cx);
    click(cx, "asks-row-1");
    click(cx, "asks-row-0");
    hear(&rig, Heard::Asks(asks[1..].to_vec()), cx);
    let rail = rail(&rig, cx);
    assert!(cx.update(|_, cx| rail.read(cx).notice()).is_some());

    search_for(1, cx);

    assert!(cx.update(|window, cx| rail.read(cx).has_focus(window, cx)));
}
