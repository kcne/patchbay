use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use gpui::{AppContext as _, Entity, Focusable as _, Modifiers, TestAppContext, VisualTestContext};
use pb_proto::{Method, PatchId, PatchView, TerminalId};
use serde_json::{Value, json};

use super::*;
use crate::session::{SessionPane, TerminalCall};
use crate::shell::{Shell, bind_keys};
use crate::store::Heard;
use crate::store::tests::{ask_with, patch};

fn term(n: u8) -> TerminalId {
    serde_json::from_value(json!(format!("00000000-0000-0000-0001-0000000000{n:02x}")))
        .expect("a terminal id")
}

fn id() -> PatchId {
    patch(1, "running").id
}

fn run(key: &str, state: &str, terminal: u8, started: u8) -> Value {
    let ended = (state == "done").then_some("2026-11-16T10:30:00Z");
    json!({
        "key": key, "state": state, "outcome": null, "runs_used": 1,
        "terminal": term(terminal).to_string(), "handoff": false,
        "started": format!("2026-11-16T{started:02}:00:00Z"), "ended": ended,
    })
}

fn conductor(n: u8) -> Value {
    json!({"terminal": term(n).to_string(), "kind": "conductor", "opened": "2026-11-16T08:00:00Z"})
}

fn shell_tab(n: u8, opened: u8) -> Value {
    json!({"terminal": term(n).to_string(), "kind": "shell",
           "opened": format!("2026-11-16T{opened:02}:00:00Z")})
}

fn view(status: &str, runs: &[Value], terminals: &[Value]) -> PatchView {
    let summary = serde_json::to_value(patch(1, status)).expect("json");
    let steps: Vec<Value> = ["impl", "qa"]
        .iter()
        .map(|step| {
            let runs: Vec<&Value> = runs
                .iter()
                .filter(|run| run["key"].as_str().is_some_and(|key| key.contains(step)))
                .collect();
            json!({"id": step, "kind": "agent", "max_runs": 3, "runs": runs})
        })
        .collect();
    serde_json::from_value(json!({
        "summary": summary,
        "steps": steps,
        "edges_taken": [],
        "graph": {"edges": [{"id": 0, "from": "impl", "to": "qa", "on": null}]},
        "asks": [],
        "terminals": terminals,
    }))
    .expect("a patch view")
}

struct Rig {
    shell: Entity<Shell>,
    tell: Sender<Heard>,
    calls: Receiver<TerminalCall>,
    commands: Receiver<Method>,
    ghostty: Arc<Mutex<Vec<String>>>,
}

fn open(cx: &mut TestAppContext, view: PatchView) -> (Rig, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::skin::set(cx, pb_theme::Appearance::Dark);
        bind_keys(cx);
    });
    let (tell, heard) = mpsc::channel();
    let (call, calls) = mpsc::channel();
    let (command, commands) = mpsc::channel();
    let _ = tell.send(Heard::Back);
    let _ = tell.send(Heard::Patches(vec![view.summary.clone()]));
    let _ = tell.send(Heard::Patch(Box::new(view)));
    let ghostty = Arc::new(Mutex::new(Vec::new()));
    let opened = ghostty.clone();
    let (shell, cx) = cx.add_window_view(|window, cx| {
        let mut shell = Shell::open_in(window, cx, heard, None);
        shell.terminals = Some(call);
        shell.commands = Some(command);
        shell.ghostty = Arc::new(move |workdir: &str| {
            opened.lock().expect("the list").push(workdir.to_string());
            true
        });
        shell
    });
    shell.update_in(cx, |shell, window, cx| {
        window.focus(&shell.focus, cx);
        shell.pick(id(), cx);
    });
    settle(cx);
    let rig = Rig {
        shell,
        tell,
        calls,
        commands,
        ghostty,
    };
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

fn now(rig: &Rig, view: PatchView, cx: &mut VisualTestContext) {
    tell(rig, Heard::Patch(Box::new(view)), cx);
}

fn tabs(rig: &Rig, cx: &mut VisualTestContext) -> Vec<Tab> {
    cx.read_entity(&rig.shell, |shell, cx| shell.tab_list(cx).0)
}

fn labels(rig: &Rig, cx: &mut VisualTestContext) -> Vec<String> {
    tabs(rig, cx).into_iter().map(|tab| tab.label).collect()
}

fn selected(rig: &Rig, cx: &mut VisualTestContext) -> Option<String> {
    cx.read_entity(&rig.shell, |shell, cx| {
        let (tabs, at) = shell.tab_list(cx);
        Some(tabs.get(at?)?.label.clone())
    })
}

/// Clicks the tab labelled `label`.
fn click(rig: &Rig, label: &str, cx: &mut VisualTestContext) {
    let at = labels(rig, cx)
        .iter()
        .position(|each| each == label)
        .expect("a tab with that label");
    let selector: &'static str = Box::leak(format!("tab-{at}").into_boxed_str());
    let bounds = cx.debug_bounds(selector).expect("the tab is drawn");
    cx.simulate_click(bounds.center(), Modifiers::default());
    settle(cx);
}

fn pane(rig: &Rig, cx: &mut VisualTestContext) -> Entity<SessionPane> {
    cx.read_entity(&rig.shell, |shell, _| shell.session_pane())
        .expect("a session pane")
}

fn focus_pane(rig: &Rig, cx: &mut VisualTestContext) {
    let pane = pane(rig, cx);
    cx.update(|window, cx| {
        let focus = pane.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    });
    cx.run_until_parked();
}

fn focused(rig: &Rig, cx: &mut VisualTestContext) -> bool {
    let pane = pane(rig, cx);
    cx.update(|window, cx| pane.read(cx).focus_handle(cx).contains_focused(window, cx))
}

fn read_only(rig: &Rig, cx: &mut VisualTestContext) -> bool {
    let pane = pane(rig, cx);
    cx.read_entity(&pane, |pane, _| pane.read_only())
}

fn keys(rig: &Rig, stroke: &str, cx: &mut VisualTestContext) {
    let _ = rig;
    cx.simulate_keystrokes(stroke);
    settle(cx);
}

/// A Conductor, a live `impl#1` and one finished run of each step.
fn busy() -> PatchView {
    view(
        "running",
        &[
            run("p1/impl#1", "live", 1, 10),
            run("p1/qa#1", "done", 3, 9),
        ],
        &[conductor(10)],
    )
}

#[gpui::test]
fn the_tab_bar_orders_the_conductor_live_runs_and_shells(cx: &mut TestAppContext) {
    let view = view(
        "running",
        &[
            run("p1/impl#1", "live", 1, 10),
            run("p1/qa#1", "live", 2, 9),
            run("p1/qa#2", "done", 3, 8),
        ],
        &[shell_tab(21, 11), conductor(10), shell_tab(20, 9)],
    );

    let (rig, cx) = open(cx, view);

    assert_eq!(
        labels(&rig, cx),
        ["Conductor", "qa#1", "impl#1", "shell", "shell"]
    );
    let terminals: Vec<TerminalId> = tabs(&rig, cx)
        .iter()
        .filter_map(|tab| tab.terminal)
        .collect();
    assert_eq!(terminals, [term(10), term(2), term(1), term(20), term(21)]);
    assert_eq!(selected(&rig, cx).as_deref(), Some("Conductor"));
    assert!(cx.debug_bounds("tab-plus").is_some());

    let bytes_b64 = base64::engine::general_purpose::STANDARD.encode("\x1b]0;vim\x07");
    let frame =
        serde_json::from_value(json!({"seq": 1, "t": 1, "bytes_b64": bytes_b64})).expect("a frame");
    tell(
        &rig,
        Heard::Terminal {
            terminal: term(20),
            frame,
        },
        cx,
    );
    assert_eq!(labels(&rig, cx)[3], "vim", "the title the terminal sets");
    assert!(
        rig.calls
            .try_iter()
            .any(|call| call == TerminalCall::Watch(term(21))),
        "every shell tab is watched, for its title"
    );
}

#[gpui::test]
fn a_session_patchs_turns_add_no_run_tab(cx: &mut TestAppContext) {
    let summary = serde_json::to_value(patch(1, "running")).expect("json");
    let session: PatchView = serde_json::from_value(json!({
        "summary": summary,
        "steps": [{"id": "session", "kind": "agent", "max_runs": 3,
                   "runs": [run("p1/session#1", "live", 10, 10)]}],
        "edges_taken": [],
        "asks": [],
        "terminals": [conductor(10)],
    }))
    .expect("a patch view");

    let (rig, cx) = open(cx, session);

    assert_eq!(labels(&rig, cx), ["Conductor"]);
    assert_eq!(selected(&rig, cx).as_deref(), Some("Conductor"));
}

#[gpui::test]
fn a_run_tab_turns_amber_on_an_open_ask(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());
    assert_eq!(
        tabs(&rig, cx)[1].kind,
        TabKind::Run {
            ended: false,
            asking: false
        }
    );

    let ask = ask_with(1, 1, "permission", json!({"run": "p1/impl#1"}));
    tell(&rig, Heard::Asks(vec![ask]), cx);

    assert_eq!(
        tabs(&rig, cx)[1].kind,
        TabKind::Run {
            ended: false,
            asking: true
        }
    );
}

/// [`busy`] after `impl#1` ended.
fn ended() -> PatchView {
    view(
        "running",
        &[
            run("p1/impl#1", "done", 1, 10),
            run("p1/qa#1", "done", 3, 9),
        ],
        &[conductor(10)],
    )
}

#[gpui::test]
fn a_run_tab_leaves_when_its_run_ends_unselected(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());
    assert_eq!(labels(&rig, cx), ["Conductor", "impl#1"]);

    now(&rig, ended(), cx);

    assert_eq!(labels(&rig, cx), ["Conductor"]);
    assert_eq!(selected(&rig, cx).as_deref(), Some("Conductor"));
}

#[gpui::test]
fn the_selected_run_tab_stays_until_another_is_picked(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());
    click(&rig, "impl#1", cx);

    now(&rig, ended(), cx);

    assert_eq!(labels(&rig, cx), ["Conductor", "impl#1"]);
    assert_eq!(selected(&rig, cx).as_deref(), Some("impl#1"));
    assert_eq!(
        tabs(&rig, cx)[1].kind,
        TabKind::Run {
            ended: true,
            asking: false
        }
    );
    assert!(read_only(&rig, cx));

    click(&rig, "Conductor", cx);
    assert_eq!(labels(&rig, cx), ["Conductor"]);
}

#[gpui::test]
fn a_new_run_never_takes_the_selection_or_the_keys(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());
    click(&rig, "impl#1", cx);
    focus_pane(&rig, cx);
    let before = pane(&rig, cx);

    let more = view(
        "running",
        &[
            run("p1/impl#1", "live", 1, 10),
            run("p1/qa#2", "live", 4, 11),
        ],
        &[conductor(10)],
    );
    now(&rig, more, cx);

    assert_eq!(labels(&rig, cx), ["Conductor", "impl#1", "qa#2"]);
    assert_eq!(selected(&rig, cx).as_deref(), Some("impl#1"));
    assert_eq!(pane(&rig, cx), before);
    assert!(focused(&rig, cx), "the keys stay where they were");
}

#[gpui::test]
fn an_ended_run_opens_in_the_one_preview_tab(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, ended());

    rig.shell.update_in(cx, |shell, _, cx| {
        shell.pick_run("p1/impl#1".parse().expect("a run key"), cx);
    });
    settle(cx);
    assert_eq!(labels(&rig, cx), ["Conductor", "impl#1"]);
    assert_eq!(tabs(&rig, cx)[1].kind, TabKind::Preview);
    assert_eq!(selected(&rig, cx).as_deref(), Some("impl#1"));
    assert!(read_only(&rig, cx));

    rig.shell.update_in(cx, |shell, _, cx| {
        shell.pick_step(pb_proto::StepId::new("qa").expect("a step id"), cx);
    });
    settle(cx);
    assert_eq!(
        labels(&rig, cx),
        ["Conductor", "qa#1"],
        "it replaces the last"
    );

    click(&rig, "Conductor", cx);
    assert_eq!(
        labels(&rig, cx),
        ["Conductor", "qa#1"],
        "it stays at the end"
    );

    let close = cx.debug_bounds("tab-close").expect("a close button");
    cx.simulate_click(close.center(), Modifiers::default());
    settle(cx);
    assert_eq!(labels(&rig, cx), ["Conductor"]);
}

/// The `terminal.open` and `terminal.close` calls sent so far.
fn sent(rig: &Rig) -> Vec<Method> {
    rig.commands.try_iter().collect()
}

#[gpui::test]
fn cmd_t_opens_a_shell_tab_and_focuses_it(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());

    keys(&rig, "cmd-t", cx);
    assert!(
        matches!(&sent(&rig)[..], [Method::TerminalOpen(call)] if call.patch == id()),
        "it asks the daemon for a shell"
    );
    tell(
        &rig,
        Heard::ShellOpened {
            patch: id(),
            terminal: term(20),
        },
        cx,
    );

    assert_eq!(selected(&rig, cx).as_deref(), Some("shell"));
    assert!(focused(&rig, cx));

    let with_shell = view(
        "running",
        &[run("p1/impl#1", "live", 1, 10)],
        &[conductor(10), shell_tab(20, 11)],
    );
    now(&rig, with_shell, cx);
    assert_eq!(labels(&rig, cx), ["Conductor", "impl#1", "shell"]);
    assert_eq!(selected(&rig, cx).as_deref(), Some("shell"));
    assert!(focused(&rig, cx));
}

#[gpui::test]
fn cmd_w_closes_a_shell_or_preview_tab_only(cx: &mut TestAppContext) {
    let with_shell = view(
        "running",
        &[
            run("p1/impl#1", "live", 1, 10),
            run("p1/qa#1", "done", 3, 9),
        ],
        &[conductor(10), shell_tab(20, 11)],
    );
    let (rig, cx) = open(cx, with_shell);

    keys(&rig, "cmd-w", cx);
    click(&rig, "impl#1", cx);
    keys(&rig, "cmd-w", cx);
    assert_eq!(sent(&rig), [], "the Conductor and a run stay");
    assert_eq!(labels(&rig, cx), ["Conductor", "impl#1", "shell"]);

    click(&rig, "shell", cx);
    keys(&rig, "cmd-w", cx);
    assert!(matches!(&sent(&rig)[..], [Method::TerminalClose(call)] if call.terminal == term(20)));
    assert_eq!(selected(&rig, cx).as_deref(), Some("impl#1"));

    rig.shell.update_in(cx, |shell, _, cx| {
        shell.pick_run("p1/qa#1".parse().expect("a run key"), cx);
    });
    settle(cx);
    keys(&rig, "cmd-w", cx);
    assert_eq!(labels(&rig, cx), ["Conductor", "impl#1", "shell"]);
    assert_eq!(sent(&rig), []);
}

#[gpui::test]
fn the_tab_keys_work_while_a_terminal_has_focus(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());
    focus_pane(&rig, cx);

    keys(&rig, "cmd-}", cx);
    assert_eq!(selected(&rig, cx).as_deref(), Some("impl#1"));
    assert!(focused(&rig, cx), "the keys follow the tab");
    keys(&rig, "cmd-}", cx);
    assert_eq!(selected(&rig, cx).as_deref(), Some("Conductor"), "round");
    keys(&rig, "cmd-{", cx);
    assert_eq!(selected(&rig, cx).as_deref(), Some("impl#1"));
    keys(&rig, "cmd-1", cx);
    assert_eq!(selected(&rig, cx).as_deref(), Some("Conductor"));
    keys(&rig, "cmd-2", cx);
    assert_eq!(selected(&rig, cx).as_deref(), Some("impl#1"));
    keys(&rig, "cmd-9", cx);
    assert_eq!(
        selected(&rig, cx).as_deref(),
        Some("impl#1"),
        "no tab there"
    );
    keys(&rig, "cmd-t", cx);
    assert!(matches!(&sent(&rig)[..], [Method::TerminalOpen(_)]));
}

#[gpui::test]
fn plus_offers_new_shell_and_open_in_ghostty(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());
    let choose = |downs: usize, cx: &mut VisualTestContext| {
        let plus = cx.debug_bounds("tab-plus").expect("the + key");
        cx.simulate_click(plus.center(), Modifiers::default());
        settle(cx);
        for _ in 0..downs {
            cx.simulate_keystrokes("down");
        }
        cx.simulate_keystrokes("enter");
        settle(cx);
    };

    choose(1, cx);
    assert!(matches!(&sent(&rig)[..], [Method::TerminalOpen(_)]));

    choose(2, cx);
    let workdir = patch(1, "running").workdir;
    assert_eq!(*rig.ghostty.lock().expect("the list"), [workdir]);
    assert_eq!(sent(&rig), []);
}

#[gpui::test]
fn the_patch_page_has_no_header(cx: &mut TestAppContext) {
    let (_rig, cx) = open(cx, busy());

    assert!(cx.debug_bounds("patch-header").is_none());
    assert!(cx.debug_bounds("tab-bar").is_some());
}

#[gpui::test]
fn a_closed_patch_shows_only_the_conductor_read_only(cx: &mut TestAppContext) {
    let mut recorded = conductor(10);
    recorded["closed"] = json!("2026-11-16T12:00:00Z");
    let mut shell = shell_tab(20, 11);
    shell["closed"] = json!("2026-11-16T12:00:00Z");
    let closed = view(
        "closed",
        &[run("p1/impl#1", "done", 1, 10)],
        &[recorded, shell],
    );

    let (rig, cx) = open(cx, closed);

    assert_eq!(labels(&rig, cx), ["Conductor"]);
    assert!(read_only(&rig, cx));
    assert!(cx.debug_bounds("tab-plus").is_none());
    keys(&rig, "cmd-t", cx);
    assert_eq!(sent(&rig), []);
}

#[gpui::test]
fn a_refused_shell_says_why_and_adds_no_tab(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());
    keys(&rig, "cmd-t", cx);
    let call = Box::new(sent(&rig).remove(0));
    let why = crate::store::Refusal {
        why: "the workdir is gone".to_string(),
        unfinished: false,
    };

    tell(&rig, Heard::CommandRefused { call, why }, cx);

    assert_eq!(labels(&rig, cx), ["Conductor", "impl#1"]);
    assert!(cx.debug_bounds("shell-refused").is_some());
}

#[gpui::test]
fn a_lost_daemon_keeps_the_tabs_and_takes_no_new_shell(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());

    tell(&rig, Heard::Lost("gone".to_string()), cx);
    keys(&rig, "cmd-t", cx);

    assert_eq!(labels(&rig, cx), ["Conductor", "impl#1"]);
    assert_eq!(sent(&rig), []);
}

#[gpui::test]
fn the_tab_picked_for_a_patch_is_shown_again(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());
    click(&rig, "impl#1", cx);

    rig.shell.update_in(cx, |shell, _, cx| shell.go_home(cx));
    settle(cx);
    rig.shell.update_in(cx, |shell, _, cx| shell.pick(id(), cx));
    settle(cx);

    assert_eq!(selected(&rig, cx).as_deref(), Some("impl#1"));
}

#[gpui::test]
fn a_missing_ghostty_is_said(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());
    rig.shell
        .update(cx, |shell, _| shell.ghostty = Arc::new(|_| false));

    cx.dispatch_action(crate::menus::OpenInGhostty);
    settle(cx);

    let notice = cx.read_entity(&rig.shell, |shell, _| shell.dock.notice.clone());
    assert_eq!(notice.as_deref(), Some("Ghostty isn't installed."));
    assert_eq!(labels(&rig, cx), ["Conductor", "impl#1"]);
}

/// A shell tab beside the Conductor and the runs.
fn with_shell() -> PatchView {
    view(
        "running",
        &[run("p1/impl#1", "live", 1, 10)],
        &[conductor(10), shell_tab(20, 11)],
    )
}

#[gpui::test]
fn a_hidden_patch_page_takes_no_tab_keys(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, with_shell());
    click(&rig, "shell", cx);

    cx.dispatch_action(crate::menus::TogglePatchPage);
    settle(cx);
    keys(&rig, "cmd-w", cx);
    keys(&rig, "cmd-t", cx);

    assert_eq!(sent(&rig), []);
}

#[gpui::test]
fn a_previewed_run_that_goes_live_moves_to_its_run_tab(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, ended());
    rig.shell.update_in(cx, |shell, _, cx| {
        shell.pick_run("p1/impl#1".parse().expect("a run key"), cx);
    });
    settle(cx);

    now(&rig, busy(), cx);

    assert_eq!(labels(&rig, cx), ["Conductor", "impl#1"]);
    assert_eq!(
        tabs(&rig, cx)[1].kind,
        TabKind::Run {
            ended: false,
            asking: false
        }
    );
    assert_eq!(selected(&rig, cx).as_deref(), Some("impl#1"));
    assert!(!read_only(&rig, cx));
}

#[gpui::test]
fn the_last_of_two_new_shells_is_selected(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());

    keys(&rig, "cmd-t", cx);
    keys(&rig, "cmd-t", cx);
    for terminal in [term(20), term(21)] {
        tell(
            &rig,
            Heard::ShellOpened {
                patch: id(),
                terminal,
            },
            cx,
        );
    }

    let at = cx.read_entity(&rig.shell, |shell, cx| {
        let (tabs, at) = shell.tab_list(cx);
        at.map(|at| tabs[at].terminal)
    });
    assert_eq!(at.flatten(), Some(term(21)));
}

#[gpui::test]
fn a_lost_daemon_forgets_the_shell_it_owed(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());
    keys(&rig, "cmd-t", cx);

    tell(&rig, Heard::Lost("gone".to_string()), cx);

    let owed = cx.read_entity(&rig.shell, |shell, _| shell.shells_asked());
    assert_eq!(owed, 0);
}

#[gpui::test]
fn a_closed_patch_opens_no_ghostty(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, view("closed", &[], &[conductor(10)]));

    cx.dispatch_action(crate::menus::OpenInGhostty);
    settle(cx);

    assert_eq!(*rig.ghostty.lock().expect("the list"), Vec::<String>::new());
    let offered = cx.read_entity(&rig.shell, |shell, cx| {
        crate::menus::menu_state(shell.store.read(cx)).ghostty
    });
    assert!(!offered);
}

#[gpui::test]
fn a_long_shell_title_is_cut_off(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, with_shell());
    let title = format!("\x1b]0;{}\x07", "person@host:/a/long/path ".repeat(12));
    let bytes_b64 = base64::engine::general_purpose::STANDARD.encode(title);
    let frame =
        serde_json::from_value(json!({"seq": 1, "t": 1, "bytes_b64": bytes_b64})).expect("a frame");

    tell(
        &rig,
        Heard::Terminal {
            terminal: term(20),
            frame,
        },
        cx,
    );

    let tab = cx.debug_bounds("tab-2").expect("the shell tab");
    assert!(
        tab.size.width <= px(pb_theme::SIZE_STEP_W + 2.0 * pb_theme::SPACE_3 + 1.0),
        "{:?}",
        tab.size.width
    );
}

#[gpui::test]
fn the_only_tab_offers_no_close(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, view("running", &[run("p1/impl#1", "done", 1, 10)], &[]));

    assert_eq!(labels(&rig, cx), ["impl#1"]);
    assert!(cx.debug_bounds("tab-close").is_none());
}

#[gpui::test]
fn a_hidden_patch_page_still_opens_ghostty(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, with_shell());

    cx.dispatch_action(crate::menus::TogglePatchPage);
    settle(cx);
    cx.dispatch_action(crate::menus::OpenInGhostty);
    settle(cx);

    assert_eq!(rig.ghostty.lock().expect("the list").len(), 1);
}

#[gpui::test]
fn a_hidden_patch_page_offers_no_tab_items(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, with_shell());
    click(&rig, "shell", cx);
    rig.shell.update(cx, |shell, cx| {
        shell.menu_bar = true;
        cx.notify();
    });
    settle(cx);
    let offered = |rig: &Rig, cx: &mut VisualTestContext| {
        cx.read_entity(&rig.shell, |shell, _| {
            let state = shell.menu_shown.as_ref().expect("a menu bar");
            (state.new_shell, state.close_tab)
        })
    };
    assert_eq!(offered(&rig, cx), (true, true));

    cx.dispatch_action(crate::menus::TogglePatchPage);
    settle(cx);

    assert_eq!(offered(&rig, cx), (false, false));
}

#[gpui::test]
fn opening_ghostty_does_not_block_the_ui(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, busy());

    let opened_at_once = rig.shell.update_in(cx, |shell, window, cx| {
        shell.ghostty_here(window, cx);
        rig.ghostty.lock().expect("the list").len()
    });

    assert_eq!(opened_at_once, 0, "the key press waited on Ghostty");
    cx.run_until_parked();
    assert_eq!(rig.ghostty.lock().expect("the list").len(), 1);
}
