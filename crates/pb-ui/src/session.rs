//! The session pane: the picked run's terminal on the patch page, live, with typing.

use std::sync::mpsc::Sender;

use gpui::{App, Context, Entity, FocusHandle, Focusable, IntoElement, Render, Window};
use pb_proto::{Frame, PatchView, RunKey, RunState, StepId, TerminalId};

/// What the pane asks of the daemon link.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TerminalCall {
    /// Subscribe to the terminal's frames, from the start of its recording.
    Watch(TerminalId),
    /// Type these bytes into it (`terminal.input`).
    Input {
        terminal: TerminalId,
        bytes: Vec<u8>,
    },
    /// Its size in cells (`terminal.resize`).
    Resize {
        terminal: TerminalId,
        rows: u16,
        columns: u16,
    },
}

/// The run whose terminal the pane shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Picked {
    pub run: RunKey,
    pub terminal: TerminalId,
    pub state: RunState,
    /// When the run ended, if it has.
    pub ended: Option<jiff::Timestamp>,
}

/// Which run's terminal to show: the picked run's, else the picked step's latest
/// run, else the patch's live run, else its latest.
pub(crate) fn picked_run(
    _view: &PatchView,
    _step: Option<&StepId>,
    _run: Option<&RunKey>,
) -> Option<Picked> {
    todo!()
}

/// One terminal on the page.
pub(crate) struct SessionPane {}

impl SessionPane {
    pub(crate) fn new(
        _picked: Picked,
        _calls: Option<Sender<TerminalCall>>,
        _cx: &mut Context<'_, Self>,
    ) -> Self {
        todo!()
    }

    /// The terminal this pane shows.
    pub(crate) fn terminal(&self) -> TerminalId {
        todo!()
    }

    /// The run changed state: ended runs turn read-only.
    pub(crate) fn set_picked(&mut self, _picked: Picked, _cx: &mut Context<'_, Self>) {
        todo!()
    }

    /// A frame of the terminal's output, in `seq` order.
    pub(crate) fn feed(&mut self, _frame: &Frame, _cx: &mut Context<'_, Self>) {
        todo!()
    }

    /// The daemon refused the terminal's input.
    pub(crate) fn refused(&mut self, _code: i64, _why: String, _cx: &mut Context<'_, Self>) {
        todo!()
    }

    /// The screen as text, one line per row.
    pub(crate) fn screen_text(&mut self, _cx: &mut Context<'_, Self>) -> String {
        todo!()
    }

    /// The line under the terminal, when there is one.
    pub(crate) fn note(&self) -> Option<String> {
        todo!()
    }

    /// Whether typing is not sent.
    pub(crate) fn read_only(&self) -> bool {
        todo!()
    }
}

impl Focusable for SessionPane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        todo!()
    }
}

impl Render for SessionPane {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        gpui::div()
    }
}

#[allow(dead_code)]
fn _unused(_: Entity<SessionPane>) {}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver};

    use base64::Engine as _;
    use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext, size};
    use serde_json::json;

    use super::*;
    use crate::layout::instrument;
    use crate::shell::{Shell, bind_keys};
    use crate::store::Heard;
    use crate::store::tests::patch;

    fn term(n: u8) -> TerminalId {
        serde_json::from_value(json!(format!("00000000-0000-0000-0001-0000000000{n:02x}")))
            .expect("a terminal id")
    }

    /// A run of `step` with terminal `terminal`.
    fn run(key: &str, state: &str, terminal: Option<u8>, started: Option<&str>) -> serde_json::Value {
        let ended = (state == "done" || state == "exited").then_some("2026-11-16T10:30:00Z");
        json!({
            "key": key, "state": state, "outcome": null, "runs_used": 1,
            "terminal": terminal.map(|n| term(n).to_string()), "handoff": false,
            "started": started, "ended": ended,
        })
    }

    fn view(impl_runs: Vec<serde_json::Value>, qa_runs: Vec<serde_json::Value>) -> PatchView {
        let summary = serde_json::to_value(patch(1, "running")).expect("json");
        serde_json::from_value(json!({
            "summary": summary,
            "steps": [
                {"id": "impl", "kind": "agent", "max_runs": 3, "runs": impl_runs},
                {"id": "qa", "kind": "agent", "max_runs": 3, "runs": qa_runs},
            ],
            "edges_taken": [],
            "graph": {"edges": [{"id": 0, "from": "impl", "to": "qa", "on": null}]},
            "asks": [],
        }))
        .expect("a patch view")
    }

    fn frame(seq: u64, text: &str) -> Frame {
        serde_json::from_value(json!({
            "seq": seq, "t": seq * 10,
            "bytes_b64": base64::engine::general_purpose::STANDARD.encode(text),
        }))
        .expect("a frame")
    }

    struct Rig {
        shell: Entity<Shell>,
        tell: Sender<Heard>,
        calls: Receiver<TerminalCall>,
    }

    fn open(cx: &mut TestAppContext, view: PatchView) -> (Rig, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (tell, heard) = mpsc::channel();
        let (call, calls) = mpsc::channel();
        let _ = tell.send(Heard::Patches(vec![patch(1, "running")]));
        let _ = tell.send(Heard::Patch(Box::new(view)));
        let (shell, cx) = cx.add_window_view(|_, cx| {
            let mut shell = Shell::with_tree(cx, heard, None, instrument());
            shell.terminals = Some(call);
            shell
        });
        let id = patch(1, "running").id;
        shell.update_in(cx, |shell, _, cx| shell.pick(id, cx));
        settle(cx);
        (Rig { shell, tell, calls }, cx)
    }

    /// The shell polls its channel every 50 ms.
    fn settle(cx: &mut VisualTestContext) {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
    }

    fn pane(rig: &Rig, cx: &mut VisualTestContext) -> Entity<SessionPane> {
        cx.read_entity(&rig.shell, |shell, _| shell.session_pane())
            .expect("a session pane")
    }

    fn shown(rig: &Rig, cx: &mut VisualTestContext) -> Option<TerminalId> {
        cx.update(|_, cx| rig.shell.read(cx).session_terminal(cx))
    }

    fn focus_pane(rig: &Rig, cx: &mut VisualTestContext) {
        let pane = pane(rig, cx);
        cx.update(|window, cx| {
            let focus = pane.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
    }

    fn typed(rig: &Rig) -> Vec<u8> {
        rig.calls
            .try_iter()
            .filter_map(|call| match call {
                TerminalCall::Input { bytes, .. } => Some(bytes),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[gpui::test]
    fn the_pane_shows_the_picked_runs_terminal(cx: &mut TestAppContext) {
        let view = view(
            vec![run("p1/impl#1", "live", Some(1), Some("2026-11-16T10:00:00Z"))],
            vec![],
        );

        let (rig, cx) = open(cx, view);

        assert_eq!(shown(&rig, cx), Some(term(1)));
        assert!(cx.debug_bounds("session-pane").is_some(), "the pane is drawn");
        assert_eq!(rig.calls.try_recv(), Ok(TerminalCall::Watch(term(1))));
    }

    #[gpui::test]
    fn picking_another_run_switches_the_pane(cx: &mut TestAppContext) {
        let view = view(
            vec![
                run("p1/impl#1", "done", Some(1), Some("2026-11-16T09:00:00Z")),
                run("p1/impl#2", "live", Some(2), Some("2026-11-16T10:00:00Z")),
            ],
            vec![run("p1/qa#1", "done", Some(3), Some("2026-11-16T09:30:00Z"))],
        );
        let (rig, cx) = open(cx, view);
        assert_eq!(shown(&rig, cx), Some(term(2)), "the live run, with nothing picked");

        rig.shell
            .update_in(cx, |shell, _, cx| shell.pick_step(StepId::new("qa").expect("a step id"), cx));
        assert_eq!(shown(&rig, cx), Some(term(3)), "the picked step's latest run");

        rig.shell.update_in(cx, |shell, _, cx| {
            shell.pick_run("p1/impl#1".parse().expect("a run key"), cx);
        });
        assert_eq!(shown(&rig, cx), Some(term(1)), "the picked run");
    }

    #[test]
    fn nothing_live_shows_the_latest_run() {
        let view = view(
            vec![run("p1/impl#1", "done", Some(1), Some("2026-11-16T09:00:00Z"))],
            vec![run("p1/qa#1", "done", Some(2), Some("2026-11-16T09:30:00Z"))],
        );

        let picked = picked_run(&view, None, None).expect("a run");

        assert_eq!(picked.terminal, term(2));
    }

    #[test]
    fn a_run_without_a_terminal_shows_nothing() {
        let view = view(vec![run("p1/impl#1", "pending", None, None)], vec![]);

        assert_eq!(picked_run(&view, None, None), None);
    }

    #[gpui::test]
    fn a_live_terminal_replays_then_follows(cx: &mut TestAppContext) {
        let view = view(
            vec![run("p1/impl#1", "live", Some(1), Some("2026-11-16T10:00:00Z"))],
            vec![],
        );
        let (rig, cx) = open(cx, view);

        let _ = rig.tell.send(Heard::Terminal { terminal: term(1), frame: frame(1, "hello") });
        let _ = rig.tell.send(Heard::Terminal { terminal: term(1), frame: frame(2, " world") });
        settle(cx);

        let pane = pane(&rig, cx);
        let text = pane.update(cx, |pane, cx| pane.screen_text(cx));
        assert!(text.starts_with("hello world"), "got {text:?}");
        let watches = rig
            .calls
            .try_iter()
            .filter(|call| matches!(call, TerminalCall::Watch(_)))
            .count();
        assert_eq!(watches, 1, "watched once, from the start");
    }

    #[gpui::test]
    fn typing_into_a_focused_pane_sends_terminal_input(cx: &mut TestAppContext) {
        let view = view(
            vec![run("p1/impl#1", "live", Some(1), Some("2026-11-16T10:00:00Z"))],
            vec![],
        );
        let (rig, cx) = open(cx, view);
        focus_pane(&rig, cx);

        cx.simulate_input("ls");
        cx.simulate_keystrokes("enter escape");

        assert_eq!(typed(&rig), b"ls\r\x1b");
    }

    #[gpui::test]
    fn command_shortcuts_stay_with_the_app(cx: &mut TestAppContext) {
        let view = view(
            vec![run("p1/impl#1", "live", Some(1), Some("2026-11-16T10:00:00Z"))],
            vec![],
        );
        let (rig, cx) = open(cx, view);
        focus_pane(&rig, cx);

        cx.simulate_keystrokes("cmd-k");

        assert!(typed(&rig).is_empty(), "⌘K is not typed");
        let layer = cx.read_entity(&rig.shell, |shell, _| shell.layer.is_some());
        assert!(layer, "the queue opened over the terminal");
    }

    #[gpui::test]
    fn leaving_the_terminal_gives_focus_back(cx: &mut TestAppContext) {
        let view = view(
            vec![run("p1/impl#1", "live", Some(1), Some("2026-11-16T10:00:00Z"))],
            vec![],
        );
        let (rig, cx) = open(cx, view);
        focus_pane(&rig, cx);

        cx.simulate_keystrokes("cmd-shift-e");

        let inside = cx.update(|window, cx| rig.shell.read(cx).terminal_focus.contains_focused(window, cx));
        assert!(!inside, "focus left the terminal");
        cx.simulate_keystrokes("enter");
        let inside = cx.update(|window, cx| rig.shell.read(cx).terminal_focus.contains_focused(window, cx));
        assert!(inside, "⏎ goes back in");
    }

    #[gpui::test]
    fn resizing_the_pane_sends_terminal_resize(cx: &mut TestAppContext) {
        let view = view(
            vec![run("p1/impl#1", "live", Some(1), Some("2026-11-16T10:00:00Z"))],
            vec![],
        );
        let (rig, cx) = open(cx, view);
        let sizes = |rig: &Rig| -> Vec<(u16, u16)> {
            rig.calls
                .try_iter()
                .filter_map(|call| match call {
                    TerminalCall::Resize { rows, columns, .. } => Some((rows, columns)),
                    _ => None,
                })
                .collect()
        };
        let first = sizes(&rig);
        assert_eq!(first.len(), 1, "the size it opens at: {first:?}");

        cx.simulate_resize(size(gpui::px(900.0), gpui::px(500.0)));
        settle(cx);

        let after = sizes(&rig);
        assert_eq!(after.len(), 1, "one resize: {after:?}");
        assert_ne!(after[0], first[0]);
    }

    #[gpui::test]
    fn an_ended_runs_pane_is_read_only(cx: &mut TestAppContext) {
        let view = view(
            vec![run("p1/impl#1", "done", Some(1), Some("2026-11-16T10:00:00Z"))],
            vec![],
        );
        let (rig, cx) = open(cx, view);
        let _ = rig.tell.send(Heard::Terminal { terminal: term(1), frame: frame(1, "bye") });
        settle(cx);
        focus_pane(&rig, cx);

        cx.simulate_input("ls");
        cx.simulate_keystrokes("enter");

        assert!(typed(&rig).is_empty(), "nothing is typed into an ended run");
        let pane = pane(&rig, cx);
        assert!(pane.read_with(cx, |pane, _| pane.read_only()));
        let note = pane.read_with(cx, |pane, _| pane.note()).expect("a line");
        assert!(note.starts_with("ended"), "got {note:?}");
        assert!(pane.update(cx, |pane, cx| pane.screen_text(cx)).starts_with("bye"));
    }

    #[gpui::test]
    fn a_refused_input_shows_a_line_not_a_dialog(cx: &mut TestAppContext) {
        let view = view(
            vec![run("p1/impl#1", "live", Some(1), Some("2026-11-16T10:00:00Z"))],
            vec![],
        );
        let (rig, cx) = open(cx, view);

        let _ = rig.tell.send(Heard::Refused {
            terminal: term(1),
            code: pb_proto::code::HEADLESS_TERMINAL,
            why: "headless".into(),
        });
        settle(cx);

        let pane = pane(&rig, cx);
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.note()).as_deref(),
            Some("headless run: output only")
        );
        assert!(pane.read_with(cx, |pane, _| pane.read_only()));
    }

    #[allow(dead_code)]
    fn _modifiers() -> Modifiers {
        Modifiers::default()
    }
}
