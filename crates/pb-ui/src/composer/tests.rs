use std::sync::mpsc::{self, Receiver, Sender};

use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext};
use pb_proto::{
    Autonomy, Method, PatchId, PatchStart, PatchSummary, WorkflowEntry, WorkflowSource,
};
use serde_json::json;

use crate::menus;
use crate::rail::Form;
use crate::shell::{Shell, bind_keys};
use crate::store::tests::{ask_with, patch};
use crate::store::{Heard, Refusal};

struct Rig {
    shell: Entity<Shell>,
    tell: Sender<Heard>,
    commands: Receiver<Method>,
    answers: Receiver<pb_proto::AskAnswer>,
}

fn in_repo(n: u8, repo: &str, hour: u8) -> PatchSummary {
    let mut summary = patch(n, "running");
    summary.repo = repo.to_string();
    summary.status_since = format!("2026-12-01T{hour:02}:00:00Z")
        .parse()
        .expect("a time");
    summary
}

/// Patches of `/work/alpha` (the newest) and `/work/beta`.
fn patches() -> Vec<PatchSummary> {
    vec![
        in_repo(1, "/work/beta", 8),
        in_repo(2, "/work/alpha", 10),
        in_repo(3, "/work/alpha", 9),
    ]
}

fn open(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::skin::set(cx, pb_theme::Appearance::Dark);
        bind_keys(cx);
    });
    let (tell, heard) = mpsc::channel();
    let (command, commands) = mpsc::channel();
    let (answer, answers) = mpsc::channel();
    let _ = tell.send(Heard::Back);
    let _ = tell.send(Heard::Patches(patches()));
    let (shell, cx) = cx.add_window_view(|window, cx| {
        let mut shell = Shell::open_in(window, cx, heard, None);
        shell.commands = Some(command);
        shell.answers = Some(answer);
        shell
    });
    cx.update(|window, cx| {
        let focus = shell.read(cx).focus.clone();
        window.focus(&focus, cx);
    });
    let rig = Rig {
        shell,
        tell,
        commands,
        answers,
    };
    settle(cx);
    (rig, cx)
}

/// The shell polls its channel every 50 ms.
fn settle(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(200));
    cx.run_until_parked();
}

fn tell(rig: &Rig, heard: Heard, cx: &mut VisualTestContext) {
    let _ = rig.tell.send(heard);
    settle(cx);
}

fn keys(cx: &mut VisualTestContext, stroke: &str) {
    cx.simulate_keystrokes(stroke);
    settle(cx);
}

fn type_in(cx: &mut VisualTestContext, text: &str) {
    cx.simulate_input(text);
    settle(cx);
}

fn leaked(selector: &str) -> &'static str {
    Box::leak(selector.to_string().into_boxed_str())
}

fn shows(cx: &mut VisualTestContext, selector: &str) -> bool {
    cx.debug_bounds(leaked(selector)).is_some()
}

fn click(cx: &mut VisualTestContext, selector: &str) {
    let Some(bounds) = cx.debug_bounds(leaked(selector)) else {
        panic!("{selector} is not drawn");
    };
    cx.simulate_click(bounds.center(), Modifiers::default());
    settle(cx);
}

fn sent(rig: &Rig) -> Vec<Method> {
    rig.commands.try_iter().collect()
}

fn starts(rig: &Rig) -> Vec<PatchStart> {
    sent(rig)
        .into_iter()
        .filter_map(|call| match call {
            Method::PatchStart(start) => Some(start),
            _ => None,
        })
        .collect()
}

fn listed(rig: &Rig) -> Vec<String> {
    sent(rig)
        .into_iter()
        .filter_map(|call| match call {
            Method::WorkflowList { repo } => Some(repo),
            _ => None,
        })
        .collect()
}

fn source(id: &str) -> WorkflowSource {
    WorkflowSource {
        text: format!("name = \"{id}\""),
        path: format!("/work/alpha/.patchbay/workflows/{id}.toml"),
    }
}

fn workflows() -> Vec<WorkflowEntry> {
    let mut ship = WorkflowEntry::new("ship", source("ship"));
    ship.name = Some("Ship it".to_string());
    ship.warnings = vec!["step \"qa\" has no handoff".to_string()];
    let mut broken = WorkflowEntry::new("broken", source("broken"));
    broken.error = Some("step \"qa\" names no harness".to_string());
    vec![broken, ship]
}

fn hear_workflows(rig: &Rig, repo: &str, cx: &mut VisualTestContext) {
    let heard = Heard::Workflows {
        repo: repo.to_string(),
        result: Ok(workflows()),
    };
    tell(rig, heard, cx);
}

/// Picks `option` from the list behind `chip`.
fn pick(cx: &mut VisualTestContext, chip: &str, option: &str) {
    click(cx, chip);
    click(cx, option);
}

fn pick_driver(cx: &mut VisualTestContext, id: &str) {
    pick(cx, "composer-driver-chip", &format!("composer-driver-{id}"));
}

fn pick_autonomy(cx: &mut VisualTestContext, autonomy: &str) {
    let option = format!("composer-autonomy-{autonomy}");
    pick(cx, "composer-autonomy-chip", &option);
}

/// Fills in every field, with the brief's keys to begin with.
fn fill(cx: &mut VisualTestContext) {
    type_in(cx, "  build the composer  ");
    pick_driver(cx, "ship");
    pick_autonomy(cx, "bypass");
    click(cx, "composer-more");
    click(cx, "composer-name");
    type_in(cx, "composer");
    click(cx, "composer-branch");
    type_in(cx, "pb/composer");
}

/// What a draft that `fill` filled in starts.
fn filled() -> PatchStart {
    PatchStart {
        repo: "/work/alpha".to_string(),
        workflow: Some(source("ship")),
        brief: "build the composer".to_string(),
        name: Some("composer".to_string()),
        branch: Some("pb/composer".to_string()),
        reuse_branch: false,
        autonomy: Some(Autonomy::Bypass),
    }
}

fn picked(rig: &Rig, cx: &mut VisualTestContext) -> Option<PatchId> {
    cx.read_entity(&rig.shell, |shell, cx| shell.store.read(cx).pick)
}

fn refused(start: PatchStart, why: &str) -> Heard {
    Heard::CommandRefused {
        call: Box::new(Method::PatchStart(start)),
        why: Refusal {
            why: why.to_string(),
            unfinished: false,
        },
    }
}

#[gpui::test]
fn new_patch_opens_the_composer_in_the_middle_pane(cx: &mut TestAppContext) {
    let (_rig, cx) = open(cx);
    let in_menu = menus::menus(&menus::MenuState::default())
        .iter()
        .any(|menu| {
            menu.items.iter().any(
                |item| matches!(item, gpui::MenuItem::Action { name, .. } if name == "New patch"),
            )
        });
    assert!(in_menu, "the menu bar offers New patch");

    click(cx, "new-patch-key");

    let composer = cx.debug_bounds("composer").expect("the composer");
    let toolbar = cx.debug_bounds("toolbar").expect("the toolbar");
    assert!(composer.top() >= toolbar.bottom());
    assert!(composer.left() > gpui::px(0.0), "right of the patch list");
}

#[gpui::test]
fn cmd_n_opens_the_composer(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);

    keys(cx, "cmd-n");

    assert!(shows(cx, "composer"));
    type_in(cx, "fix it");
    keys(cx, "cmd-enter");
    let starts = starts(&rig);
    assert_eq!(starts.len(), 1, "the brief had the keys");
    assert_eq!(starts[0].brief, "fix it");
}

#[gpui::test]
fn the_repos_are_the_known_patches_repos_newest_first(cx: &mut TestAppContext) {
    let (_rig, cx) = open(cx);
    keys(cx, "cmd-n");
    assert!(shows(cx, "composer-repo-picked-/work/alpha"));

    click(cx, "composer-repo");

    let alpha = cx.debug_bounds("composer-repo-option-0-/work/alpha");
    let beta = cx.debug_bounds("composer-repo-option-1-/work/beta");
    assert!(alpha.expect("alpha").top() < beta.expect("beta").top());
    assert!(
        !shows(cx, "composer-repo-option-2-/work/alpha"),
        "each once"
    );
    assert!(shows(cx, "composer-choose-folder"));
}

#[gpui::test]
fn a_chosen_folder_is_picked_and_goes_as_it_is(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    type_in(cx, "fix it");
    click(cx, "composer-repo");

    click(cx, "composer-choose-folder");
    cx.simulate_path_prompt_response(|_| Some(vec!["/elsewhere/gamma".into()]));
    settle(cx);

    assert!(shows(cx, "composer-repo-picked-/elsewhere/gamma"));
    keys(cx, "cmd-enter");
    assert_eq!(starts(&rig)[0].repo, "/elsewhere/gamma");
}

#[gpui::test]
fn a_session_is_the_default_driver(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    hear_workflows(&rig, "/work/alpha", cx);
    assert!(shows(cx, "composer-driver-picked-session"));
    type_in(cx, "fix it");

    keys(cx, "cmd-enter");

    let start = starts(&rig).remove(0);
    assert_eq!(start.workflow, None);
    assert_eq!(start.autonomy, None, "absent unless picked");
    assert_eq!((start.name, start.branch), (None, None));
}

#[gpui::test]
fn the_drivers_are_the_repos_workflows(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    assert_eq!(listed(&rig), ["/work/alpha"]);
    hear_workflows(&rig, "/work/alpha", cx);
    assert!(!shows(cx, "composer-warnings"));

    pick_driver(cx, "ship");

    assert!(shows(cx, "composer-driver-picked-ship"));
    assert!(shows(cx, "composer-warnings"));
    click(cx, "composer-repo");
    click(cx, "composer-repo-option-1-/work/beta");
    assert_eq!(listed(&rig), ["/work/beta"]);
    assert!(!shows(cx, "composer-driver-ship"), "alpha's are gone");
    assert!(shows(cx, "composer-driver-picked-session"));
    hear_workflows(&rig, "/work/alpha", cx);
    assert!(
        !shows(cx, "composer-driver-ship"),
        "a late reply is dropped"
    );
}

#[gpui::test]
fn a_broken_workflow_cannot_be_picked(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    hear_workflows(&rig, "/work/alpha", cx);
    click(cx, "composer-driver-chip");
    assert!(shows(cx, "composer-error-broken"));

    click(cx, "composer-driver-broken");

    assert!(shows(cx, "composer-driver-picked-session"));
    assert!(!shows(cx, "composer-driver-picked-broken"));
}

#[gpui::test]
fn start_sends_patch_start_with_the_picked_fields(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    hear_workflows(&rig, "/work/alpha", cx);
    fill(cx);

    click(cx, "composer-start");

    assert_eq!(starts(&rig), [filled()]);
}

#[gpui::test]
fn a_picked_autonomy_can_be_taken_back(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    type_in(cx, "fix it");
    pick_autonomy(cx, "manual");

    pick_autonomy(cx, "manual");

    click(cx, "composer-start");
    assert_eq!(starts(&rig)[0].autonomy, None);
}

#[gpui::test]
fn an_empty_brief_cannot_start(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");

    keys(cx, "cmd-enter");
    type_in(cx, "   ");
    keys(cx, "cmd-enter");
    click(cx, "composer-start");

    assert!(starts(&rig).is_empty());
    assert!(shows(cx, "composer"));
}

#[gpui::test]
fn a_started_patch_opens_on_its_conductor_tab(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    type_in(cx, "fix it");
    keys(cx, "cmd-enter");
    let new = in_repo(9, "/work/alpha", 11);

    tell(&rig, Heard::PatchStarted { patch: new.id }, cx);
    // A list from before the patch was made can still be on its way.
    tell(&rig, Heard::Patches(patches()), cx);

    assert_eq!(picked(&rig, cx), Some(new.id));
    assert!(!shows(cx, "composer"));
    let mut all = patches();
    all.push(new.clone());
    tell(&rig, Heard::Patches(all), cx);
    // The workflow's first run opens its terminal before the Conductor's.
    let view = |terminals: serde_json::Value| {
        serde_json::from_value::<pb_proto::PatchView>(json!({
            "summary": serde_json::to_value(&new).expect("json"),
            "steps": [{"id": "impl", "kind": "agent", "max_runs": 3, "runs": [{
                "key": "p1/impl#1", "state": "live", "outcome": null, "runs_used": 1,
                "terminal": "00000000-0000-0000-0001-000000000002", "handoff": false,
                "started": "2026-12-01T11:00:00Z", "ended": null,
            }]}],
            "graph": {"edges": []},
            "edges_taken": [], "asks": [], "terminals": terminals,
        }))
        .expect("a patch view")
    };
    tell(&rig, Heard::Patch(Box::new(view(json!([])))), cx);
    let conductor = json!([{
        "terminal": "00000000-0000-0000-0001-000000000001",
        "kind": "conductor", "opened": "2026-12-01T11:00:00Z",
    }]);
    tell(&rig, Heard::Patch(Box::new(view(conductor))), cx);
    let tab = cx.read_entity(&rig.shell, |shell, cx| {
        let (tabs, at) = shell.tab_list(cx);
        at.map(|at| tabs[at].label.clone())
    });
    assert_eq!(tab.as_deref(), Some("Conductor"));
    keys(cx, "cmd-n");
    keys(cx, "cmd-enter");
    assert!(starts(&rig).len() == 1, "the next draft starts empty");
}

#[gpui::test]
fn a_patch_started_after_the_person_left_does_not_take_the_pick(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    let before = in_repo(2, "/work/alpha", 10).id;
    cx.update(|_, cx| rig.shell.update(cx, |shell, cx| shell.pick(before, cx)));
    keys(cx, "cmd-n");
    type_in(cx, "fix it");
    keys(cx, "cmd-enter");
    keys(cx, "escape");

    let new = in_repo(9, "/work/alpha", 11).id;
    tell(&rig, Heard::PatchStarted { patch: new }, cx);

    assert_eq!(picked(&rig, cx), Some(before));
}

#[gpui::test]
fn a_refused_start_keeps_the_draft_and_says_why(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    hear_workflows(&rig, "/work/alpha", cx);
    fill(cx);
    keys(cx, "cmd-enter");
    let start = starts(&rig).remove(0);
    assert_eq!(start, filled());

    tell(&rig, refused(start.clone(), "not a git repository"), cx);

    assert!(shows(cx, "composer"));
    assert!(shows(cx, "composer-why-not a git repository"));
    keys(cx, "cmd-enter");
    assert_eq!(starts(&rig), [start], "every field stayed");
}

#[gpui::test]
fn a_second_start_while_one_is_on_its_way_sends_nothing(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    type_in(cx, "fix it");

    keys(cx, "cmd-enter");
    keys(cx, "cmd-enter");
    click(cx, "composer-start");

    assert_eq!(starts(&rig).len(), 1);
}

#[gpui::test]
fn esc_leaves_and_keeps_the_draft(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    type_in(cx, "fix it");

    keys(cx, "escape");

    assert!(!shows(cx, "composer"));
    keys(cx, "cmd-n");
    keys(cx, "cmd-enter");
    assert_eq!(starts(&rig)[0].brief, "fix it");
}

#[gpui::test]
fn picking_a_patch_leaves_the_composer(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");

    let one = in_repo(1, "/work/beta", 8).id;
    cx.update(|_, cx| rig.shell.update(cx, |shell, cx| shell.pick(one, cx)));
    settle(cx);

    assert!(!shows(cx, "composer"));
}

#[gpui::test]
fn typing_a_brief_never_answers_an_ask(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    let asks = vec![ask_with(1, 2, "permission", json!({"text": "Bash: ls"}))];
    tell(&rig, Heard::Asks(asks), cx);
    keys(cx, "cmd-n");

    keys(cx, "d 1 enter");

    assert!(rig.answers.try_iter().next().is_none());
    assert!(shows(cx, "composer"));
}

fn unlisted(repo: &str) -> Heard {
    Heard::CommandRefused {
        call: Box::new(Method::WorkflowList {
            repo: repo.to_string(),
        }),
        why: Refusal {
            why: "the daemon hung up".to_string(),
            unfinished: false,
        },
    }
}

#[gpui::test]
fn a_failed_listing_keeps_the_picked_workflow(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    hear_workflows(&rig, "/work/alpha", cx);
    type_in(cx, "fix it");
    pick_driver(cx, "ship");

    tell(&rig, unlisted("/work/alpha"), cx);

    assert!(shows(cx, "composer-unlisted"));
    assert!(shows(cx, "composer-driver-picked-ship"));
    keys(cx, "cmd-enter");
    assert_eq!(starts(&rig)[0].workflow, Some(source("ship")));
}

#[gpui::test]
fn a_picked_workflow_that_went_away_starts_nothing(cx: &mut TestAppContext) {
    let mut now_broken = WorkflowEntry::new("ship", source("ship"));
    now_broken.error = Some("step \"qa\" names no harness".to_string());
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    type_in(cx, "fix it");

    for later in [vec![], vec![now_broken]] {
        hear_workflows(&rig, "/work/alpha", cx);
        pick_driver(cx, "ship");
        assert!(!shows(cx, "composer-driver-lost"));
        let heard = Heard::Workflows {
            repo: "/work/alpha".to_string(),
            result: Ok(later),
        };
        tell(&rig, heard, cx);

        assert!(shows(cx, "composer-driver-lost"), "it says so");
        assert!(!shows(cx, "composer-driver-picked-session"));
        keys(cx, "cmd-enter");
        click(cx, "composer-start");
        assert!(starts(&rig).is_empty(), "no session in its place");
    }

    pick_driver(cx, "session");
    assert!(!shows(cx, "composer-driver-lost"));
    keys(cx, "cmd-enter");
    assert_eq!(starts(&rig)[0].workflow, None, "the person picked again");
}

#[gpui::test]
fn nothing_can_be_changed_while_a_start_is_on_its_way(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    hear_workflows(&rig, "/work/alpha", cx);
    fill(cx);
    click(cx, "composer-repo");
    keys(cx, "cmd-enter");
    let start = starts(&rig).remove(0);

    // The keys are still in the branch.
    type_in(cx, "-late");
    click(cx, "composer-name");
    type_in(cx, "-late");
    click(cx, "composer-brief");
    type_in(cx, " and more");
    click(cx, "composer-driver-chip");
    assert!(!shows(cx, "composer-driver-session"), "no list opens");
    click(cx, "composer-autonomy-chip");
    assert!(!shows(cx, "composer-autonomy-manual"));
    click(cx, "composer-repo");
    assert!(!shows(cx, "composer-repo-option-1-/work/beta"));
    keys(cx, "escape");
    keys(cx, "cmd-n");
    type_in(cx, " and more");

    tell(&rig, refused(start.clone(), "no"), cx);
    keys(cx, "cmd-enter");
    assert_eq!(starts(&rig), [start], "the draft is what was started");
    type_in(cx, "!");
    tell(&rig, refused(filled(), "no"), cx);
    type_in(cx, "!");
    keys(cx, "cmd-enter");
    assert_eq!(
        starts(&rig)[0].brief.matches('!').count(),
        1,
        "a refusal makes it editable again"
    );
}

#[gpui::test]
fn the_next_draft_is_in_the_repo_that_was_started(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    click(cx, "composer-repo");
    click(cx, "composer-repo-option-1-/work/beta");
    type_in(cx, "fix it");
    keys(cx, "cmd-enter");
    click(cx, "composer-repo");

    let new = in_repo(9, "/work/beta", 7).id;
    tell(&rig, Heard::PatchStarted { patch: new }, cx);

    keys(cx, "cmd-n");
    assert!(shows(cx, "composer-repo-picked-/work/beta"));
}

#[gpui::test]
fn nothing_starts_while_the_daemon_is_away(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    type_in(cx, "fix it");
    assert!(!shows(cx, "composer-away"));

    tell(&rig, Heard::Lost("the daemon hung up".into()), cx);

    assert!(shows(cx, "composer-away"), "it says why Start is off");
    keys(cx, "cmd-enter");
    click(cx, "composer-start");
    assert!(starts(&rig).is_empty());
    tell(&rig, Heard::Back, cx);
    assert!(!shows(cx, "composer-away"));
    assert!(starts(&rig).is_empty(), "nothing waited for the daemon");
    keys(cx, "cmd-enter");
    assert_eq!(starts(&rig).len(), 1);
}

#[gpui::test]
fn esc_in_an_ask_card_goes_back_in_the_card_first(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    let asks = vec![ask_with(1, 2, "next", json!({}))];
    tell(&rig, Heard::Asks(asks), cx);
    let asked = in_repo(2, "/work/alpha", 10).id;
    cx.update(|_, cx| rig.shell.update(cx, |shell, cx| shell.pick(asked, cx)));
    settle(cx);
    keys(cx, "cmd-n");
    cx.update(|window, cx| {
        rig.shell
            .update(cx, |shell, cx| shell.focus_rail(window, cx));
    });
    let form = |cx: &mut VisualTestContext| {
        cx.read_entity(&rig.shell, |shell, cx| {
            shell.rails_in_front(cx)[0].read(cx).form.clone()
        })
    };
    keys(cx, "c");
    assert_eq!(form(cx), Form::Close);

    keys(cx, "escape");

    assert_eq!(form(cx), Form::Main);
    assert!(shows(cx, "composer"), "the card took the key");
    keys(cx, "escape");
    assert!(!shows(cx, "composer"), "the card had nothing to go back to");
}

#[gpui::test]
fn a_new_composer_shows_session_and_auto_selected(cx: &mut TestAppContext) {
    let (_rig, cx) = open(cx);

    keys(cx, "cmd-n");

    assert!(shows(cx, "composer-driver-picked-session"));
    assert!(shows(cx, "composer-autonomy-picked-auto"));
    assert!(!shows(cx, "composer-autonomy-picked-manual"));
    assert!(!shows(cx, "composer-autonomy-picked-bypass"));
}

#[gpui::test]
fn the_repo_dropdown_moves_nothing_below_it(cx: &mut TestAppContext) {
    let (_rig, cx) = open(cx);
    keys(cx, "cmd-n");
    let held = [
        "composer-repo",
        "composer-brief",
        "composer-more",
        "composer-start",
    ];
    let before = held.map(|id| cx.debug_bounds(id));
    assert!(before.iter().all(Option::is_some), "{before:?}");

    click(cx, "composer-repo");

    assert!(shows(cx, "composer-choose-folder"), "the list is open");
    assert_eq!(held.map(|id| cx.debug_bounds(id)), before);
    // What floats over the page takes its own clicks.
    click(cx, "composer-repo-option-1-/work/beta");
    assert!(shows(cx, "composer-repo-picked-/work/beta"));
}

#[gpui::test]
fn esc_or_a_click_outside_closes_an_open_list_first(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    type_in(cx, "fix it");

    click(cx, "composer-repo");
    keys(cx, "escape");
    assert!(!shows(cx, "composer-choose-folder"));
    assert!(shows(cx, "composer"), "the list took the key");

    click(cx, "composer-repo");
    click(cx, "composer-start");
    assert!(!shows(cx, "composer-choose-folder"));
    assert!(starts(&rig).is_empty(), "the click only closed the list");

    click(cx, "composer-driver-chip");
    click(cx, "composer-driver-chip");
    assert!(!shows(cx, "composer-driver-session"), "the chip closes it");

    type_in(cx, " now");
    keys(cx, "cmd-enter");
    assert_eq!(
        starts(&rig)[0].brief,
        "fix it now",
        "the brief kept the keys"
    );
}

#[gpui::test]
fn qa_a_left_composer_comes_back_with_its_lists_closed(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    keys(cx, "cmd-n");
    click(cx, "composer-repo");
    assert!(shows(cx, "composer-choose-folder"), "the list is open");

    cx.update(|_, cx| rig.shell.update(cx, |shell, cx| shell.go_home(cx)));
    settle(cx);
    assert!(!shows(cx, "composer"), "the composer was left");
    keys(cx, "cmd-n");

    assert!(!shows(cx, "composer-choose-folder"));
}

#[gpui::test]
fn a_dialog_that_opens_closes_the_composers_list(cx: &mut TestAppContext) {
    let (_rig, cx) = open(cx);
    keys(cx, "cmd-n");
    click(cx, "composer-repo");

    cx.dispatch_action(menus::About);
    settle(cx);

    assert!(shows(cx, "sheet"), "the dialog is open");
    assert!(!shows(cx, "composer-choose-folder"));
}
