use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use gpui::{
    Bounds, Context, Entity, IntoElement, Modifiers, Pixels, Render, TestAppContext,
    VisualTestContext, Window,
};
use pb_proto::{PatchSummary, PatchView};

use crate::layout::Kind;
use crate::menus::menu_state;
use crate::patches::{DRAWN, ListRow, PatchRow};
use crate::shell::Shell;
use crate::store::tests::{ask_with, patch};
use crate::store::{Heard, Store};
use crate::tree::{Now, RowState};

type Cx<'a> = &'a mut VisualTestContext;

fn open<'a>(
    cx: &'a mut TestAppContext,
    path: Option<&Path>,
    patches: Vec<PatchSummary>,
) -> (Entity<Shell>, mpsc::Sender<Heard>, Cx<'a>) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::skin::set(cx, pb_theme::Appearance::Dark);
        crate::shell::bind_keys(cx);
    });
    let (tell, heard) = mpsc::channel();
    let _ = tell.send(Heard::Patches(patches));
    let path = path.map(Path::to_path_buf);
    let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, path));
    cx.update(|window, cx| {
        let focus = shell.read(cx).focus.clone();
        window.focus(&focus, cx);
    });
    cx.run_until_parked();
    (shell, tell, cx)
}

fn say(tell: &mpsc::Sender<Heard>, item: Heard, cx: Cx<'_>) {
    let _ = tell.send(item);
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
}

fn bounds(cx: Cx<'_>, id: &'static str) -> Option<Bounds<Pixels>> {
    cx.run_until_parked();
    cx.debug_bounds(id)
}

fn top(cx: Cx<'_>, id: &'static str) -> Pixels {
    bounds(cx, id)
        .unwrap_or_else(|| panic!("{id} is drawn"))
        .top()
}

/// The ids are drawn one under another, in this order.
fn assert_column(cx: Cx<'_>, ids: &[&'static str]) {
    let tops: Vec<Pixels> = ids.iter().map(|id| top(cx, id)).collect();
    assert!(tops.is_sorted_by(|a, b| a < b), "{ids:?} {tops:?}");
}

fn click(cx: Cx<'_>, id: &'static str) {
    let at = bounds(cx, id).unwrap_or_else(|| panic!("{id} is drawn"));
    cx.simulate_click(at.center(), Modifiers::none());
    cx.run_until_parked();
}

fn drag(cx: Cx<'_>, from: &'static str, onto: &'static str) {
    let from = bounds(cx, from).expect("the dragged row").center();
    let onto = bounds(cx, onto).expect("the row under it").center();
    cx.simulate_mouse_down(from, gpui::MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(onto, gpui::MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(onto, gpui::MouseButton::Left, Modifiers::none());
}

fn picked(shell: &Entity<Shell>, cx: Cx<'_>) -> Option<String> {
    cx.update(|_, cx| {
        let store = shell.read(cx).store.read(cx);
        store
            .pick
            .and_then(|id| store.patches.iter().find(|p| p.id == id))
            .map(|p| p.name.clone())
    })
}

/// Patch `n` of `repo`, whose status changed at `minute` past ten.
fn row(n: u8, status: &str, repo: &str, minute: u8) -> PatchSummary {
    let mut patch = patch(n, status);
    patch.repo = format!("/work/{repo}");
    patch.status_since = format!("2026-11-02T10:{minute:02}:00Z")
        .parse()
        .expect("a time");
    patch
}

/// A view of `patch` whose step `build` has its second run live.
fn building(patch: &PatchSummary) -> PatchView {
    serde_json::from_value(serde_json::json!({
        "summary": patch,
        "steps": [{
            "id": "build", "kind": "agent", "max_runs": 3,
            "runs": [{
                "key": "p1/build#2", "state": "live", "outcome": null,
                "runs_used": 2, "terminal": null, "handoff": false
            }]
        }],
        "edges_taken": [],
        "graph": {"edges": []},
        "asks": []
    }))
    .expect("a patch view")
}

#[gpui::test]
fn patches_group_under_their_repo_a_to_z_newest_first(cx: &mut TestAppContext) {
    let patches = vec![
        row(1, "running", "zeta", 1),
        row(2, "running", "alpha", 2),
        row(3, "finished", "alpha", 3),
    ];

    let (_shell, tell, cx) = open(cx, None, patches.clone());

    assert_column(
        cx,
        &[
            "repo-alpha",
            "patch-row-patch-3",
            "patch-row-patch-2",
            "repo-zeta",
            "patch-row-patch-1",
        ],
    );

    let mut later = patches;
    later.push(row(4, "running", "alpha", 0));
    say(&tell, Heard::Patches(later), cx);

    assert_column(
        cx,
        &["repo-alpha", "patch-row-patch-4", "patch-row-patch-3"],
    );
}

#[gpui::test]
fn a_row_shows_the_running_run_or_the_open_ask(cx: &mut TestAppContext) {
    let running = row(1, "running", "alpha", 1);
    let asking = row(2, "needs-you", "alpha", 2);
    let idle = row(3, "finished", "alpha", 3);
    let (_shell, tell, cx) = open(cx, None, vec![running.clone(), asking, idle]);

    say(&tell, Heard::Patch(Box::new(building(&running))), cx);
    let ask = ask_with(
        1,
        2,
        "permission",
        serde_json::json!({"run": "p1/qa#1", "text": "allow Bash?"}),
    );
    say(&tell, Heard::Asks(vec![ask]), cx);

    assert!(bounds(cx, "now-patch-1-build#2").is_some());
    assert!(bounds(cx, "now-patch-2-qa#1 · allow Bash?").is_some());
    assert_eq!(bounds(cx, "now-patch-3"), None);
    assert!(bounds(cx, "place-patch-1-1").is_some());
}

#[gpui::test]
fn a_collapsed_repo_keeps_its_state_counts(cx: &mut TestAppContext) {
    let (_shell, _tell, cx) = open(
        cx,
        None,
        vec![
            row(1, "running", "alpha", 1),
            row(2, "running", "alpha", 2),
            row(3, "needs-you", "alpha", 3),
        ],
    );
    assert!(bounds(cx, "count-alpha-running-2").is_some());

    click(cx, "repo-alpha");

    assert_eq!(bounds(cx, "patch-row-patch-1"), None);
    assert!(bounds(cx, "count-alpha-running-2").is_some());
    assert!(bounds(cx, "count-alpha-needs-you-1").is_some());
}

#[gpui::test]
fn nothing_expands_or_re_sorts_on_its_own(cx: &mut TestAppContext) {
    let patches = vec![
        row(1, "running", "alpha", 1),
        row(2, "running", "alpha", 2),
        row(3, "running", "beta", 3),
    ];
    let (_shell, tell, cx) = open(cx, None, patches.clone());
    click(cx, "repo-beta");

    let mut changed = patches;
    changed[0] = row(1, "needs-you", "alpha", 30);
    changed[2] = row(3, "needs-you", "beta", 31);
    say(&tell, Heard::Patches(changed), cx);

    assert_column(cx, &["patch-row-patch-2", "patch-row-patch-1", "repo-beta"]);
    assert_eq!(
        bounds(cx, "patch-row-patch-3"),
        None,
        "beta stays collapsed"
    );
}

#[gpui::test]
fn a_filter_hides_patches_and_repos_left_empty(cx: &mut TestAppContext) {
    let mut failed = row(3, "running", "gamma", 3);
    failed.stuck = Some(serde_json::from_value(serde_json::json!({"error": "x"})).expect("stuck"));
    let (_shell, _tell, cx) = open(
        cx,
        None,
        vec![
            row(1, "running", "alpha", 1),
            row(2, "needs-you", "beta", 2),
            failed,
        ],
    );

    click(cx, "filter-needs-you");

    assert!(bounds(cx, "patch-row-patch-2").is_some());
    assert_eq!(bounds(cx, "repo-alpha"), None);
    assert_eq!(bounds(cx, "repo-gamma"), None);

    click(cx, "filter-running");

    assert!(bounds(cx, "patch-row-patch-1").is_some());
    assert_eq!(bounds(cx, "repo-beta"), None);
    assert_eq!(
        bounds(cx, "repo-gamma"),
        None,
        "stuck is failed, not running"
    );

    click(cx, "filter-failed");

    assert!(bounds(cx, "patch-row-patch-3").is_some());
    assert_eq!(bounds(cx, "repo-alpha"), None);
}

#[gpui::test]
fn history_lists_closed_patches_read_only(cx: &mut TestAppContext) {
    let (shell, _tell, cx) = open(
        cx,
        None,
        vec![
            row(1, "running", "alpha", 1),
            row(2, "closed", "alpha", 2),
            row(3, "closed", "alpha", 3),
        ],
    );
    assert_eq!(bounds(cx, "patch-row-patch-2"), None);

    click(cx, "filter-history");

    assert_column(
        cx,
        &["repo-alpha", "patch-row-patch-3", "patch-row-patch-2"],
    );
    assert_eq!(bounds(cx, "patch-row-patch-1"), None);

    click(cx, "patch-row-patch-2");

    assert_eq!(picked(&shell, cx).as_deref(), Some("patch-2"));
    let state = cx.update(|_, cx| menu_state(shell.read(cx).store.read(cx)));
    assert!(state.open);
    assert!(!state.proceed && !state.pause && !state.close && !state.ghostty);
}

#[gpui::test]
fn cmd_p_finds_a_patch_by_title_branch_or_issue_number(cx: &mut TestAppContext) {
    let mut titled = row(1, "running", "alpha", 1);
    titled.title = Some("Fix the flaky test".to_string());
    let mut branched = row(2, "running", "alpha", 2);
    branched.branch = "pb/serve-rpc".to_string();
    let mut issued = row(3, "closed", "alpha", 3);
    issued.branch = "pb/434-patch-tree".to_string();
    let (shell, _tell, cx) = open(cx, None, vec![titled, branched, issued]);

    for (typed, found) in [
        ("flaky", "patch-1"),
        ("serve-rpc", "patch-2"),
        ("#434", "patch-3"),
    ] {
        cx.simulate_keystrokes("cmd-p");
        assert!(bounds(cx, "patch-search").is_some());

        cx.simulate_input(typed);
        cx.simulate_keystrokes("enter");

        assert_eq!(picked(&shell, cx).as_deref(), Some(found), "{typed}");
        assert_eq!(bounds(cx, "patch-search"), None);
    }
}

fn folder() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("layout.json");
    (dir, path)
}

#[gpui::test]
fn a_pinned_repo_stays_on_top_after_a_restart(cx: &mut TestAppContext) {
    let (_dir, path) = folder();
    let patches = vec![row(1, "running", "alpha", 1), row(2, "running", "zeta", 2)];
    {
        let (_shell, _tell, cx) = open(cx, Some(&path), patches.clone());
        click(cx, "pin-repo-zeta");
        assert_column(cx, &["repo-zeta", "repo-alpha"]);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|window, _| window.remove_window());
    }

    let (tell, heard) = mpsc::channel();
    let _ = tell.send(Heard::Patches(patches));
    let (_shell, cx) =
        cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, Some(path.clone())));

    assert_column(cx, &["repo-zeta", "repo-alpha"]);
}

#[gpui::test]
fn the_rows_that_say_what_runs_are_followed_once(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::skin::set(cx, pb_theme::Appearance::Dark);
    });
    let (tell, heard) = mpsc::channel();
    let (watch, watched) = mpsc::channel();
    let patches = vec![
        patch(1, "running"),
        patch(2, "needs-you"),
        patch(3, "finished"),
    ];
    let _ = tell.send(Heard::Patches(patches.clone()));
    let (_shell, cx) =
        cx.add_window_view(|window, cx| Shell::build(window, cx, heard, Some(watch), None));
    cx.run_until_parked();

    say(&tell, Heard::Patches(patches), cx);

    let followed: Vec<_> = watched.try_iter().collect();
    assert_eq!(followed, [patch(1, "running").id, patch(2, "needs-you").id]);
}

#[gpui::test]
fn a_repo_dragged_onto_another_takes_its_place(cx: &mut TestAppContext) {
    let (_shell, _tell, cx) = open(
        cx,
        None,
        vec![row(1, "running", "alpha", 1), row(2, "running", "zeta", 2)],
    );
    drag(cx, "repo-zeta", "repo-alpha");

    assert_column(cx, &["repo-zeta", "repo-alpha"]);
}

#[gpui::test]
fn the_search_key_opens_the_search_without_going_home(cx: &mut TestAppContext) {
    let (shell, _tell, cx) = open(cx, None, vec![row(1, "running", "alpha", 1)]);
    click(cx, "patch-row-patch-1");

    click(cx, "search-key");

    assert!(bounds(cx, "patch-search").is_some());
    assert_eq!(picked(&shell, cx).as_deref(), Some("patch-1"));
    cx.simulate_keystrokes("escape");
    assert_eq!(bounds(cx, "patch-search"), None);
}

#[test]
fn a_long_workdir_keeps_its_own_name() {
    assert_eq!(
        super::short_path("/work/patchbay/.worktrees/5"),
        "…/.worktrees/5"
    );
    assert_eq!(super::short_path("/home/dotfiles"), "/home/dotfiles");
}

#[gpui::test]
fn the_order_of_the_rows_survives_a_restart(cx: &mut TestAppContext) {
    let (_dir, path) = folder();
    let patches = vec![row(1, "running", "alpha", 1), row(2, "running", "alpha", 2)];
    {
        // They arrive once the start's own save is done.
        let (_shell, tell, cx) = open(cx, Some(&path), Vec::new());
        cx.executor().advance_clock(Duration::from_secs(1));
        say(&tell, Heard::Patches(patches.clone()), cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|window, _| window.remove_window());
    }
    let mut moved = patches;
    moved[0] = row(1, "finished", "alpha", 30);

    let (tell, heard) = mpsc::channel();
    let _ = tell.send(Heard::Patches(moved));
    let (_shell, cx) =
        cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, Some(path.clone())));

    assert_column(cx, &["patch-row-patch-2", "patch-row-patch-1"]);
}

#[gpui::test]
fn a_drag_under_a_filter_keeps_the_place_of_the_repos_it_hides(cx: &mut TestAppContext) {
    let (_shell, _tell, cx) = open(
        cx,
        None,
        vec![
            row(1, "finished", "alpha", 1),
            row(2, "running", "beta", 2),
            row(3, "running", "gamma", 3),
            row(4, "finished", "zeta", 4),
        ],
    );
    drag(cx, "repo-zeta", "repo-alpha");
    assert_column(cx, &["repo-zeta", "repo-alpha", "repo-beta", "repo-gamma"]);

    click(cx, "filter-running");
    drag(cx, "repo-gamma", "repo-beta");
    click(cx, "filter-all");

    assert_column(cx, &["repo-zeta", "repo-alpha", "repo-gamma", "repo-beta"]);
}

/// A patch the daemon can't read: only its id and why.
fn unreadable() -> PatchSummary {
    let mut unreadable = patch(1, "waiting");
    for field in [
        &mut unreadable.name,
        &mut unreadable.repo,
        &mut unreadable.workdir,
        &mut unreadable.branch,
    ] {
        field.clear();
    }
    unreadable.stuck =
        Some(serde_json::from_value(serde_json::json!({"error": "x"})).expect("stuck"));
    unreadable
}

#[gpui::test]
fn a_patch_the_daemon_cannot_read_has_a_name(cx: &mut TestAppContext) {
    let unreadable = unreadable();
    let (_shell, _tell, cx) = open(cx, None, vec![unreadable.clone()]);

    assert!(bounds(cx, "repo-Unreadable").is_some());
    assert_eq!(crate::tree::title(&unreadable), "00000000");
    assert_eq!(bounds(cx, "place--"), None, "no place, no `dir` tag");
}

#[gpui::test]
fn the_close_dialogs_name_a_patch_the_daemon_cannot_read(cx: &mut TestAppContext) {
    let unreadable = unreadable();
    let (shell, tell, cx) = open(cx, None, vec![unreadable.clone()]);
    let title = |cx: Cx<'_>| {
        cx.update(|_, cx| {
            let sheet = shell.read(cx).sheet.clone().expect("a dialog");
            sheet.read(cx).title.clone()
        })
    };

    cx.simulate_keystrokes("down");
    cx.dispatch_action(crate::menus::ClosePatch);
    cx.run_until_parked();
    assert_eq!(title(cx), "Close 00000000");

    cx.simulate_keystrokes("escape");
    let refused = Heard::CommandRefused {
        call: Box::new(pb_proto::Method::PatchClose(pb_proto::PatchClose {
            patch: unreadable.id,
            resolution: pb_proto::Resolution::Dropped,
            cleanup: pb_proto::Cleanup::Delete,
            confirm: false,
        })),
        why: crate::store::Refusal {
            why: "2 files changed".into(),
            unfinished: true,
        },
    };
    say(&tell, refused, cx);
    assert_eq!(title(cx), "00000000 has unfinished work");
}

#[gpui::test]
fn the_filters_count_only_the_patches_in_the_widgets_scope(cx: &mut TestAppContext) {
    let (shell, _tell, cx) = open(
        cx,
        None,
        vec![
            row(1, "running", "alpha", 1),
            row(2, "running", "beta", 2),
            row(3, "running", "beta", 3),
        ],
    );
    assert!(bounds(cx, "filter-all-3").is_some());

    let repo = Some("/work/alpha".to_string());
    shell.update(cx, |shell, cx| {
        shell.set_scope("patches", crate::layout::Scope::All { repo }, cx);
    });

    assert!(bounds(cx, "filter-all-1").is_some());
    assert!(bounds(cx, "filter-running-1").is_some());
}

#[gpui::test]
fn the_arrows_in_the_search_choose_the_row_enter_opens(cx: &mut TestAppContext) {
    let patches = vec![row(1, "running", "alpha", 1), row(2, "running", "alpha", 2)];
    let (shell, _tell, cx) = open(cx, None, patches);

    // Newest first: patch-2, then patch-1.
    cx.simulate_keystrokes("cmd-p down enter");
    assert_eq!(picked(&shell, cx).as_deref(), Some("patch-1"));

    cx.simulate_keystrokes("cmd-p down up enter");
    assert_eq!(picked(&shell, cx).as_deref(), Some("patch-2"));
}

#[test]
fn a_found_patch_without_a_branch_says_its_folder() {
    let mut patch = row(1, "running", "alpha", 1);
    assert_eq!(super::whereabouts(&patch), "alpha · pb/1");

    patch.branch.clear();
    patch.workdir = "/home/dotfiles".to_string();
    assert_eq!(super::whereabouts(&patch), "alpha · /home/dotfiles");

    patch.workdir.clear();
    assert_eq!(super::whereabouts(&patch), "alpha");
}

/// One patch row on its own, counting how often it is drawn.
struct Lone {
    state: RowState,
    drawn: Rc<Cell<usize>>,
}

impl Render for Lone {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        self.drawn.set(self.drawn.get() + 1);
        PatchRow::new(&patch(1, "running"), self.state, Now::Nothing, 0)
    }
}

/// Whether a row in `state` goes on being redrawn as frames and time pass.
fn animates(cx: &mut TestAppContext, state: RowState) -> bool {
    let drawn = Rc::new(Cell::new(0));
    let counted = drawn.clone();
    let (_row, cx) = cx.add_window_view(|_, _| Lone {
        state,
        drawn: counted,
    });
    cx.run_until_parked();
    let first = drawn.get();
    for _ in 0..3 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
        });
        cx.run_until_parked();
    }
    drawn.get() > first
}

#[gpui::test]
fn a_running_patch_row_is_animated_and_others_are_not(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::skin::set(cx, pb_theme::Appearance::Dark);
    });
    let states = [
        RowState::Running,
        RowState::NeedsYou,
        RowState::Waiting,
        RowState::Paused,
        RowState::Failed,
        RowState::Finished,
        RowState::Closed,
    ];

    let animated: Vec<RowState> = states
        .into_iter()
        .filter(|state| animates(cx, *state))
        .collect();

    assert_eq!(animated, [RowState::Running]);
}

/// The rows of a list of every patch.
fn all_rows(store: &Store) -> Vec<ListRow> {
    let asks: Vec<_> = store.queue(None).into_iter().cloned().collect();
    super::rows(store, &store.patches, &asks)
}

/// `n` running patches of one repo, patch-1 first.
fn running(n: u8) -> Vec<PatchSummary> {
    (1..=n).map(|n| patch(n, "running")).collect()
}

/// How many patches one 50 ms tick of the spinner draws a row of; the clock is moved
/// a little further, past the rounding of the frame interval.
fn drawn_by_a_tick(cx: Cx<'_>) -> usize {
    cx.run_until_parked();
    DRAWN.with_borrow_mut(|drawn| drawn.clear());
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.update(|window, cx| {
        window.simulate_next_frame(cx);
    });
    cx.run_until_parked();
    DRAWN.with_borrow(|drawn| drawn.len())
}

#[gpui::test]
fn a_spinner_tick_draws_only_the_rows_on_screen(cx: &mut TestAppContext) {
    let (_shell, _tell, cx) = open(cx, None, running(100));

    let drawn = drawn_by_a_tick(cx);

    assert!((1..50).contains(&drawn), "{drawn} rows drawn");
}

#[gpui::test]
fn the_patch_list_scrolls_to_the_picked_patch(cx: &mut TestAppContext) {
    // The newest is on top, so patch-1 is the last of 60.
    let patches = (1..=60)
        .map(|n| row(n, "running", "alpha", n - 1))
        .collect();
    let (shell, _tell, cx) = open(cx, None, patches);
    let id = cx.update(|_, cx| shell.read(cx).store.read(cx).patches[0].id);

    shell.update(cx, |shell, cx| shell.pick(id, cx));

    let picked = bounds(cx, "patch-row-patch-1").expect("the picked row is drawn");
    let window = cx.update(|window, _| window.viewport_size());
    assert!(picked.bottom() <= window.height, "{picked:?} {window:?}");
    assert!(picked.top() > top(cx, "home-row"), "{picked:?}");
}

#[gpui::test]
fn reduce_motion_stills_the_running_icon(cx: &mut TestAppContext) {
    let (shell, _tell, cx) = open(cx, None, running(1));
    assert!(drawn_by_a_tick(cx) > 0, "the icon turns");
    let reduce = Rc::new(Cell::new(true));
    let setting = reduce.clone();

    shell.update_in(cx, |shell, window, cx| {
        shell.follow_motion(window, cx, move || setting.get());
    });

    // The frame already asked for is drawn, and no more after it.
    drawn_by_a_tick(cx);
    assert_eq!(drawn_by_a_tick(cx), 0);

    reduce.set(false);
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    drawn_by_a_tick(cx);
    assert!(drawn_by_a_tick(cx) > 0, "the icon turns again");
}

#[gpui::test]
fn the_patch_list_view_model_matches_its_snapshot(cx: &mut TestAppContext) {
    let patches = vec![
        row(1, "running", "zeta", 1),
        row(2, "needs-you", "alpha", 2),
        row(3, "finished", "alpha", 3),
    ];
    let view = building(&patches[0]);
    let (shell, tell, cx) = open(cx, None, patches);
    say(&tell, Heard::Patch(Box::new(view)), cx);
    let asks = vec![ask_with(1, 2, "permission", serde_json::json!({}))];
    say(&tell, Heard::Asks(asks), cx);

    let rows = cx.update(|_, cx| {
        let store = shell.read(cx).store.read(cx);
        all_rows(store)
    });

    insta::assert_debug_snapshot!(rows);
}

#[gpui::test]
fn every_row_is_as_tall_as_its_slot_in_the_list(cx: &mut TestAppContext) {
    let named = |n: u8, name: &str, branch: &str, workdir: &str| {
        let mut patch = row(n, "waiting", "alpha", n);
        patch.name = name.into();
        patch.branch = branch.into();
        patch.workdir = workdir.into();
        patch
    };
    let patches = vec![
        named(1, "branch", "pb/1", "/work/1"),
        named(2, "dir", "", "/work/2"),
        named(3, "unreadable", "", ""),
        named(4, "branch-ask", "pb/4", "/work/4"),
        named(5, "dir-ask", "", "/work/5"),
        named(6, "unreadable-ask", "", ""),
        named(7, "run", "pb/7", "/work/7"),
    ];
    let view = building(&patches[6]);
    let (shell, tell, cx) = open(cx, None, patches);
    say(&tell, Heard::Patch(Box::new(view)), cx);
    let asks = [4, 5, 6].map(|n| ask_with(n, n, "permission", serde_json::json!({})));
    say(&tell, Heard::Asks(asks.to_vec()), cx);

    let slots: Vec<(String, f32)> = cx.update(|_, cx| {
        let store = shell.read(cx).store.read(cx);
        all_rows(store)
            .iter()
            .map(|row| match row {
                ListRow::Repo(_) => ("repo-alpha".to_string(), row.height()),
                ListRow::Patch { patch, .. } => (format!("patch-row-{}", patch.name), row.height()),
            })
            .collect()
    });
    let drawn: Vec<(String, f32)> = slots
        .iter()
        .map(|(id, _)| {
            let bounds = bounds(cx, id.clone().leak()).expect("the row is drawn");
            (id.clone(), f32::from(bounds.size.height))
        })
        .collect();

    assert_eq!(slots.len(), 8);
    assert_eq!(drawn, slots);
}

#[gpui::test]
fn a_patches_widget_added_again_starts_at_the_top(cx: &mut TestAppContext) {
    let patches: Vec<PatchSummary> = (1..=60)
        .map(|n| row(n, "waiting", "alpha", n - 1))
        .collect();
    let oldest = patches[0].id;
    let (shell, _tell, cx) = open(cx, None, patches);
    shell.update(cx, |shell, cx| shell.pick(oldest, cx));
    assert!(bounds(cx, "patch-row-patch-1").is_some(), "scrolled down");

    shell.update_in(cx, |shell, window, cx| {
        shell.remove_widget("patches", window, cx);
        shell.go_home(cx);
    });
    cx.run_until_parked();
    let id = shell.update_in(cx, |shell, window, cx| {
        shell.add_widget(Kind::Patches, window, cx)
    });

    assert_eq!(id, "patches");
    assert!(bounds(cx, "patch-row-patch-60").is_some(), "at the top");
}

#[gpui::test]
fn a_reset_layout_starts_the_patch_list_at_the_top(cx: &mut TestAppContext) {
    let patches: Vec<PatchSummary> = (1..=60)
        .map(|n| row(n, "waiting", "alpha", n - 1))
        .collect();
    let oldest = patches[0].id;
    let (shell, _tell, cx) = open(cx, None, patches);
    shell.update(cx, |shell, cx| shell.pick(oldest, cx));
    assert!(bounds(cx, "patch-row-patch-1").is_some(), "scrolled down");

    shell.update(cx, |shell, cx| shell.go_home(cx));
    cx.run_until_parked();
    cx.dispatch_action(crate::menus::ResetLayout);

    assert!(bounds(cx, "patch-row-patch-60").is_some(), "at the top");
}

#[gpui::test]
fn reduce_motion_turned_on_in_an_active_window_stills_the_icon(cx: &mut TestAppContext) {
    let (shell, _tell, cx) = open(cx, None, running(1));
    let reduce = Rc::new(Cell::new(false));
    let setting = reduce.clone();
    shell.update_in(cx, |shell, window, cx| {
        shell.follow_motion(window, cx, move || setting.get());
    });
    assert!(drawn_by_a_tick(cx) > 0, "the icon turns");

    reduce.set(true);

    // One tick notices the setting, and the frame already asked for is drawn.
    drawn_by_a_tick(cx);
    drawn_by_a_tick(cx);
    assert_eq!(drawn_by_a_tick(cx), 0);
}
