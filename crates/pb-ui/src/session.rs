//! The session pane: the picked run's terminal on the patch page, live, with typing.

use std::sync::mpsc::Sender;
use std::time::Instant;

use base64::Engine as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    ParentElement, Render, Styled, Window, canvas, div, px,
};
use gpui_component::input::{Copy, Paste};
use pb_proto::{Frame, FrameKind, PatchView, RunKey, RunState, RunView, StepId, TerminalId, code};
use pb_term::{GridSize, OutputReceiver, Terminal, TerminalPane};
use pb_theme::Appearance;

use crate::page::duration_text;
use crate::skin::{self, tokens, typeset};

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

/// The terminal the pane shows, and how its run or tab stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Picked {
    /// The run it is of; none for a patch terminal.
    pub run: Option<RunKey>,
    pub terminal: TerminalId,
    pub state: RunState,
    /// When the run ended, if it has.
    pub ended: Option<jiff::Timestamp>,
}

/// Which run's terminal to show: the picked run's, else the picked step's latest
/// run, else the patch's live run, else its latest.
pub(crate) fn picked_run(
    view: &PatchView,
    step: Option<&StepId>,
    run: Option<&RunKey>,
) -> Option<Picked> {
    fn runs<'a>(
        view: &'a PatchView,
        only: Option<&'a StepId>,
    ) -> impl Iterator<Item = &'a RunView> {
        view.steps
            .iter()
            .filter(move |each| only.is_none_or(|step| &each.id == step))
            .flat_map(|each| each.runs.iter())
            .filter(|run| run.terminal.is_some())
    }
    let found = if let Some(key) = run {
        runs(view, None).find(|each| &each.key == key)
    } else if step.is_some() {
        runs(view, step).last()
    } else {
        // The latest by start; a later one in the list wins a tie.
        let latest = |live: bool| {
            runs(view, None)
                .filter(|run| !live || run.state == RunState::Live)
                .max_by_key(|run| run.started)
        };
        latest(true).or_else(|| latest(false))
    }?;
    Some(Picked {
        run: Some(found.key.clone()),
        terminal: found.terminal?,
        state: found.state,
        ended: found.ended,
    })
}

/// The line under the terminal: why it is read-only.
pub(crate) fn note_line(theme: &pb_theme::Theme, note: String) -> gpui::Div {
    typeset(div(), pb_theme::MONO_XS)
        .debug_selector(|| "session-note".to_string())
        .px(px(pb_theme::SPACE_3))
        .py(px(pb_theme::SPACE_1))
        .border_t_1()
        .border_color(theme.line)
        .text_color(theme.text_3)
        .child(note)
}

/// What a session pane tells the page it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionEvent {
    /// Typing that ends a line went to the program: a question sent, not a
    /// keystroke, an erase or an interrupt.
    Sent,
}

/// How long a new grid must hold before the daemon is told.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(50);

/// One terminal on the page.
pub(crate) struct SessionPane {
    picked: Picked,
    pane: Entity<TerminalPane>,
    /// What the terminal wants sent to the program: typing, never the replies to a replay.
    output: OutputReceiver,
    calls: Option<Sender<TerminalCall>>,
    /// The grid the emulator has been fitted to.
    fitted: Option<GridSize>,
    /// The size last sent to the daemon, in rows and columns.
    sent: Option<(u16, u16)>,
    /// A new size waiting for the layout to settle.
    resizing: Option<gpui::Task<()>>,
    /// The daemon said this run has no input: it is headless.
    headless: bool,
    /// The daemon said typing can never reach this terminal: it ended, or it is unknown.
    closed: Option<String>,
    /// The daemon refused the last call for a passing reason; typing stays on.
    refused: Option<String>,
    appearance: Option<Appearance>,
    /// Whether focus was in the terminal when the pane last drew. `feed` has no window to ask.
    /// A hidden pane never draws, so the shell clears it on hiding (`hidden`).
    focused: bool,
}

impl SessionPane {
    pub(crate) fn new(
        picked: Picked,
        calls: Option<Sender<TerminalCall>>,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let (output, receiver) = pb_term::output();
        let size = GridSize {
            columns: 80,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
        };
        let terminal = Terminal::new(size, &pb_theme::Terminal::dark(), output);
        let pane = cx.new(|cx| TerminalPane::new(terminal, cx));
        // Typing reaches the program through the pane's output.
        cx.observe(&pane, |this, _, cx| this.send_typing(cx))
            .detach();
        if let Some(calls) = &calls {
            let _ = calls.send(TerminalCall::Watch(picked.terminal));
        }
        let mut this = Self {
            picked,
            pane,
            output: receiver,
            calls,
            fitted: None,
            sent: None,
            resizing: None,
            headless: false,
            closed: None,
            refused: None,
            appearance: None,
            focused: false,
        };
        this.hide_cursor_if_read_only(cx);
        this
    }

    /// The run changed state: ended runs turn read-only.
    pub(crate) fn set_picked(&mut self, picked: Picked, cx: &mut Context<'_, Self>) {
        if self.picked != picked {
            self.picked = picked;
            self.hide_cursor_if_read_only(cx);
            cx.notify();
        }
    }

    /// The page stopped showing this pane: it no longer draws, so it can't learn
    /// that focus left it, and must not answer its program's queries.
    pub(crate) fn hidden(&mut self) {
        self.focused = false;
    }

    /// Whether typing went to this terminal when the pane last drew.
    pub(crate) fn has_keys(&self) -> bool {
        self.focused
    }

    /// A frame of the terminal's output, in `seq` order.
    pub(crate) fn feed(&mut self, frame: &Frame, cx: &mut Context<'_, Self>) {
        if matches!(frame.kind, Some(FrameKind::Done(_))) {
            return;
        }
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&frame.bytes_b64) else {
            return;
        };
        self.pane.update(cx, |pane, cx| {
            let terminal = pane.terminal_mut();
            terminal.feed(&bytes);
            terminal.tick(Instant::now());
            cx.notify();
        });
        if matches!(frame.kind, Some(FrameKind::Exit { .. })) {
            self.closed = Some("exited".to_string());
            self.hide_cursor_if_read_only(cx);
        }
        // What the screen answered was asked of a terminal. A replay's questions were
        // answered (or timed out) long ago, so only a live frame's reply goes back, and
        // only from the pane the person is looking at: another view's reply would be late,
        // and two viewers would answer twice.
        if frame.live && self.focused {
            self.send_typing(cx);
        } else {
            self.output.try_iter().for_each(drop);
        }
        cx.notify();
    }

    /// A read-only pane draws no cursor, even one the program shows again.
    fn hide_cursor_if_read_only(&mut self, cx: &mut Context<'_, Self>) {
        let hidden = self.read_only();
        self.pane.update(cx, |pane, cx| {
            pane.terminal_mut().hide_cursor(hidden);
            cx.notify();
        });
    }

    /// The daemon refused the terminal's input.
    pub(crate) fn refused(&mut self, error: i64, why: String, cx: &mut Context<'_, Self>) {
        match error {
            code::HEADLESS_TERMINAL => self.headless = true,
            code::TERMINAL_ENDED => self.closed = Some("ended".to_string()),
            code::UNKNOWN_TERMINAL => self.closed = Some("no such terminal".to_string()),
            // Anything else, a resize the daemon would not take say, passes: say why, keep typing on.
            _ => self.refused = Some(why),
        }
        self.hide_cursor_if_read_only(cx);
        cx.notify();
    }

    /// The screen as text, one line per row.
    #[cfg(test)]
    pub(crate) fn screen_text(&mut self, cx: &mut Context<'_, Self>) -> String {
        self.pane.update(cx, |pane, _| {
            let rows: Vec<String> = pane
                .terminal_mut()
                .frame()
                .rows
                .iter()
                .map(|row| row.text().trim_end().to_string())
                .collect();
            rows.join("\n")
        })
    }

    /// Whether the screen draws a cursor.
    #[cfg(test)]
    pub(crate) fn cursor_shown(&mut self, cx: &mut Context<'_, Self>) -> bool {
        self.pane
            .update(cx, |pane, _| pane.terminal_mut().frame().cursor.is_some())
    }

    /// The title the program set for its terminal.
    pub(crate) fn title(&self, cx: &App) -> Option<String> {
        self.pane.read(cx).terminal().title().map(str::to_string)
    }

    /// The line under the terminal, when there is one.
    pub(crate) fn note(&self) -> Option<String> {
        if self.headless {
            return Some("headless run: output only".to_string());
        }
        if self.picked.state != RunState::Live {
            let ago = self.picked.ended.map(|ended| {
                let now = jiff::Timestamp::now().as_second();
                format!(" {} ago", duration_text(now - ended.as_second()))
            });
            return Some(format!("ended{}", ago.unwrap_or_default()));
        }
        self.closed.clone().or_else(|| self.refused.clone())
    }

    /// The daemon said this run takes no typing: it is headless.
    pub(crate) fn headless(&self) -> bool {
        self.headless
    }

    /// Whether typing is not sent.
    pub(crate) fn read_only(&self) -> bool {
        self.headless || self.picked.state != RunState::Live || self.closed.is_some()
    }

    /// Sends what was typed since the last time; a read-only pane drops it.
    fn send_typing(&mut self, cx: &mut Context<'_, Self>) {
        let typed: Vec<u8> = self.output.try_iter().flatten().collect();
        if typed.is_empty() || self.read_only() {
            return;
        }
        // A passing refusal's line stays until the next try.
        if self.refused.take().is_some() {
            cx.notify();
        }
        let sent = typed.contains(&b'\r');
        if let Some(calls) = &self.calls {
            let _ = calls.send(TerminalCall::Input {
                terminal: self.picked.terminal,
                bytes: typed,
            });
        }
        if sent {
            cx.emit(SessionEvent::Sent);
        }
    }

    /// The pane's area now holds `grid`: the emulator follows, and a live run's
    /// terminal is told once per change.
    fn fit(&mut self, grid: GridSize, cx: &mut Context<'_, Self>) {
        if self.fitted == Some(grid) {
            return;
        }
        self.fitted = Some(grid);
        let size = self.pane.update(cx, |pane, cx| {
            pane.terminal_mut().resize(grid);
            cx.notify();
            pane.terminal_mut().size()
        });
        let now = (size.rows, size.columns);
        self.resizing = None;
        // The size it opens at goes at once. Later ones wait for the layout to
        // settle: the dock lays a resized window out in two frames.
        if self.sent.is_none() {
            self.tell_size(now);
        } else {
            self.resizing = Some(cx.spawn(async move |pane, cx| {
                cx.background_executor().timer(SETTLE).await;
                let _ = pane.update(cx, |pane, _| pane.tell_size(now));
            }));
        }
        cx.notify();
    }

    fn tell_size(&mut self, now: (u16, u16)) {
        if self.sent == Some(now) || self.read_only() {
            return;
        }
        self.sent = Some(now);
        if let Some(calls) = &self.calls {
            let _ = calls.send(TerminalCall::Resize {
                terminal: self.picked.terminal,
                rows: now.0,
                columns: now.1,
            });
        }
    }
}

impl Focusable for SessionPane {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.pane.focus_handle(cx)
    }
}

impl gpui::EventEmitter<SessionEvent> for SessionPane {}

impl Render for SessionPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = tokens(cx);
        // Focus moves redraw the window; no event reaches `feed`, which has no window to ask.
        self.focused = self.focus_handle(cx).contains_focused(window, cx);
        let appearance = skin::appearance(cx);
        if self.appearance != Some(appearance) {
            self.appearance = Some(appearance);
            let palette = match appearance {
                Appearance::Dark => pb_theme::Terminal::dark(),
                _ => pb_theme::Terminal::light(),
            };
            self.pane
                .update(cx, |pane, _| pane.terminal_mut().set_palette(&palette));
            // A program may have asked to hear of this; `feed` would send the notice late,
            // or drop it in an unfocused pane.
            self.send_typing(cx);
        }
        let entity = cx.entity();
        // Measures the area the pane has and fits the grid to it, after this frame.
        let fitting = canvas(
            move |bounds, window, cx| {
                let grid = pb_term::fit_grid(window, bounds.size);
                if entity.read(cx).fitted != Some(grid) {
                    let entity = entity.clone();
                    window.defer(cx, move |_, cx| {
                        entity.update(cx, |this, cx| this.fit(grid, cx));
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();
        let note = self.note();
        div()
            .debug_selector(|| "session-pane".to_string())
            // Edit → Copy and Paste; ⌘C and ⌘V are the terminal's own keys.
            .on_action(cx.listener(|this, _: &Copy, _, cx| {
                this.pane.update(cx, |pane, cx| pane.copy(cx));
            }))
            .on_action(cx.listener(|this, _: &Paste, _, cx| {
                this.pane.update(cx, |pane, cx| pane.paste(cx));
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .relative()
                    .overflow_hidden()
                    .child(fitting)
                    .child(self.pane.clone()),
            )
            .when_some(note, |pane, note| pane.child(note_line(&theme, note)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver};

    use gpui::{Modifiers, TestAppContext, VisualTestContext, point, size};
    use serde_json::json;

    use super::*;
    use crate::shell::{Shell, bind_keys};
    use crate::store::Heard;
    use crate::store::tests::patch;

    fn term(n: u8) -> TerminalId {
        serde_json::from_value(json!(format!("00000000-0000-0000-0001-0000000000{n:02x}")))
            .expect("a terminal id")
    }

    /// A run of `step` with terminal `terminal`.
    fn run(
        key: &str,
        state: &str,
        terminal: Option<u8>,
        started: Option<&str>,
    ) -> serde_json::Value {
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

    /// A frame the daemon sent as it happened, not replayed.
    fn live_frame(seq: u64, text: &str) -> Frame {
        serde_json::from_value(json!({
            "seq": seq, "t": seq * 10, "live": true,
            "bytes_b64": base64::engine::general_purpose::STANDARD.encode(text),
        }))
        .expect("a frame")
    }

    fn live_run() -> PatchView {
        view(
            vec![run(
                "p1/impl#1",
                "live",
                Some(1),
                Some("2026-11-16T10:00:00Z"),
            )],
            vec![],
        )
    }

    fn tell_frame(rig: &Rig, frame: Frame, cx: &mut VisualTestContext) {
        let _ = rig.tell.send(Heard::Terminal {
            terminal: term(1),
            frame,
        });
        settle(cx);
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
        let (shell, cx) = cx.add_window_view(|window, cx| {
            let mut shell = Shell::open_in(window, cx, heard, None);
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
        cx.read_entity(&rig.shell, |shell, _| shell.shown_terminal())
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
            vec![run(
                "p1/impl#1",
                "live",
                Some(1),
                Some("2026-11-16T10:00:00Z"),
            )],
            vec![],
        );

        let (rig, cx) = open(cx, view);

        assert_eq!(shown(&rig, cx), Some(term(1)));
        assert!(
            cx.debug_bounds("session-pane").is_some(),
            "the pane is drawn"
        );
        assert_eq!(rig.calls.try_recv(), Ok(TerminalCall::Watch(term(1))));
    }

    #[gpui::test]
    fn picking_another_run_switches_the_pane(cx: &mut TestAppContext) {
        let view = view(
            vec![
                run("p1/impl#1", "done", Some(1), Some("2026-11-16T09:00:00Z")),
                run("p1/impl#2", "live", Some(2), Some("2026-11-16T10:00:00Z")),
            ],
            vec![run(
                "p1/qa#1",
                "done",
                Some(3),
                Some("2026-11-16T09:30:00Z"),
            )],
        );
        let (rig, cx) = open(cx, view);
        assert_eq!(
            shown(&rig, cx),
            Some(term(2)),
            "the live run, with nothing picked"
        );

        rig.shell.update_in(cx, |shell, _, cx| {
            shell.pick_step(StepId::new("qa").expect("a step id"), cx)
        });
        assert_eq!(
            shown(&rig, cx),
            Some(term(3)),
            "the picked step's latest run"
        );

        rig.shell.update_in(cx, |shell, _, cx| {
            shell.pick_run("p1/impl#1".parse().expect("a run key"), cx);
        });
        assert_eq!(shown(&rig, cx), Some(term(1)), "the picked run");
    }

    #[test]
    fn a_patch_terminal_is_never_the_run_shown() {
        let mut json = serde_json::to_value(live_run()).expect("json");
        json["terminals"] = json!([
            {"terminal": term(9), "kind": "shell", "opened": "2026-11-16T11:00:00Z"},
        ]);
        let with_shell: PatchView = serde_json::from_value(json).expect("a patch view");

        assert_eq!(
            picked_run(&with_shell, None, None),
            picked_run(&live_run(), None, None)
        );
    }

    #[test]
    fn nothing_live_shows_the_latest_run() {
        let view = view(
            vec![run(
                "p1/impl#1",
                "done",
                Some(1),
                Some("2026-11-16T09:00:00Z"),
            )],
            vec![run(
                "p1/qa#1",
                "done",
                Some(2),
                Some("2026-11-16T09:30:00Z"),
            )],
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
            vec![run(
                "p1/impl#1",
                "live",
                Some(1),
                Some("2026-11-16T10:00:00Z"),
            )],
            vec![],
        );
        let (rig, cx) = open(cx, view);
        let _ = rig.tell.send(Heard::Terminal {
            terminal: term(1),
            frame: frame(1, "hello"),
        });
        settle(cx);
        let pane = pane(&rig, cx);
        let replayed = pane.update(cx, |pane, cx| pane.screen_text(cx));
        assert!(replayed.starts_with("hello"), "the recording: {replayed:?}");

        let _ = rig.tell.send(Heard::Terminal {
            terminal: term(1),
            frame: frame(2, " world"),
        });
        settle(cx);

        let text = pane.update(cx, |pane, cx| pane.screen_text(cx));
        assert!(
            text.starts_with("hello world"),
            "a later frame is appended: {text:?}"
        );
        let watches = rig
            .calls
            .try_iter()
            .filter(|call| matches!(call, TerminalCall::Watch(_)))
            .count();
        assert_eq!(watches, 1, "watched once, from the start");
    }

    #[gpui::test]
    fn a_live_cursor_query_is_answered_once(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        focus_pane(&rig, cx);

        tell_frame(&rig, live_frame(1, "ab\x1b[6n"), cx);

        assert_eq!(typed(&rig), b"\x1b[1;3R");
    }

    #[gpui::test]
    fn a_replayed_query_is_not_answered(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        focus_pane(&rig, cx);

        tell_frame(&rig, frame(1, "ab\x1b[6n"), cx);

        assert!(typed(&rig).is_empty(), "a replay is never answered");
    }

    #[gpui::test]
    fn an_unfocused_pane_does_not_answer(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());

        tell_frame(&rig, live_frame(1, "\x1b[6n"), cx);
        focus_pane(&rig, cx);

        assert!(typed(&rig).is_empty(), "dropped, not queued for later");
    }

    #[gpui::test]
    fn a_pane_hidden_while_focused_does_not_answer(cx: &mut TestAppContext) {
        let view = view(
            vec![run(
                "p1/impl#1",
                "live",
                Some(1),
                Some("2026-11-16T10:00:00Z"),
            )],
            vec![run(
                "p1/qa#1",
                "done",
                Some(2),
                Some("2026-11-16T09:30:00Z"),
            )],
        );
        let (rig, cx) = open(cx, view);
        focus_pane(&rig, cx);

        rig.shell.update_in(cx, |shell, _, cx| {
            shell.pick_step(StepId::new("qa").expect("a step id"), cx)
        });
        settle(cx);
        assert_eq!(shown(&rig, cx), Some(term(2)), "another run is shown");
        tell_frame(&rig, live_frame(1, "\x1b[6n"), cx);

        assert!(typed(&rig).is_empty(), "nobody looks at the hidden pane");
    }

    #[gpui::test]
    fn a_read_only_pane_does_not_answer(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        let _ = rig.tell.send(Heard::Refused {
            terminal: term(1),
            code: pb_proto::code::HEADLESS_TERMINAL,
            why: "headless".into(),
        });
        settle(cx);
        focus_pane(&rig, cx);

        tell_frame(&rig, live_frame(1, "\x1b[6n"), cx);

        assert!(typed(&rig).is_empty(), "a headless run takes no input");
    }

    #[gpui::test]
    fn typing_into_a_focused_pane_sends_terminal_input(cx: &mut TestAppContext) {
        let view = view(
            vec![run(
                "p1/impl#1",
                "live",
                Some(1),
                Some("2026-11-16T10:00:00Z"),
            )],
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
            vec![run(
                "p1/impl#1",
                "live",
                Some(1),
                Some("2026-11-16T10:00:00Z"),
            )],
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
            vec![run(
                "p1/impl#1",
                "live",
                Some(1),
                Some("2026-11-16T10:00:00Z"),
            )],
            vec![],
        );
        let (rig, cx) = open(cx, view);
        focus_pane(&rig, cx);

        cx.simulate_keystrokes("cmd-shift-e");

        let inside = cx.update(|window, cx| {
            rig.shell
                .read(cx)
                .terminal_focus
                .contains_focused(window, cx)
        });
        assert!(!inside, "focus left the terminal");
        cx.simulate_keystrokes("enter");
        let inside = cx.update(|window, cx| {
            rig.shell
                .read(cx)
                .terminal_focus
                .contains_focused(window, cx)
        });
        assert!(inside, "⏎ goes back in");
    }

    #[gpui::test]
    fn resizing_the_pane_sends_terminal_resize(cx: &mut TestAppContext) {
        let view = view(
            vec![run(
                "p1/impl#1",
                "live",
                Some(1),
                Some("2026-11-16T10:00:00Z"),
            )],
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
            vec![run(
                "p1/impl#1",
                "done",
                Some(1),
                Some("2026-11-16T10:00:00Z"),
            )],
            vec![],
        );
        let (rig, cx) = open(cx, view);
        let _ = rig.tell.send(Heard::Terminal {
            terminal: term(1),
            frame: frame(1, "bye"),
        });
        settle(cx);
        focus_pane(&rig, cx);

        cx.simulate_input("ls");
        cx.simulate_keystrokes("enter");

        assert!(typed(&rig).is_empty(), "nothing is typed into an ended run");
        let pane = pane(&rig, cx);
        assert!(pane.read_with(cx, |pane, _| pane.read_only()));
        let note = pane.read_with(cx, |pane, _| pane.note()).expect("a line");
        assert!(note.starts_with("ended"), "got {note:?}");
        assert!(
            pane.update(cx, |pane, cx| pane.screen_text(cx))
                .starts_with("bye")
        );
        assert!(
            !pane.update(cx, |pane, cx| pane.cursor_shown(cx)),
            "a read-only pane draws no cursor"
        );
    }

    #[gpui::test]
    fn a_refused_input_shows_a_line_not_a_dialog(cx: &mut TestAppContext) {
        let view = view(
            vec![run(
                "p1/impl#1",
                "live",
                Some(1),
                Some("2026-11-16T10:00:00Z"),
            )],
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

    fn a_live_rig(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
        let view = view(
            vec![run(
                "p1/impl#1",
                "live",
                Some(1),
                Some("2026-11-16T10:00:00Z"),
            )],
            vec![],
        );
        open(cx, view)
    }

    fn inside(rig: &Rig, cx: &mut VisualTestContext) -> bool {
        cx.update(|window, cx| {
            rig.shell
                .read(cx)
                .terminal_focus
                .contains_focused(window, cx)
        })
    }

    #[gpui::test]
    fn arrow_keys_in_a_focused_terminal_reach_the_program(cx: &mut TestAppContext) {
        let (rig, cx) = a_live_rig(cx);
        let _ = rig.tell.send(Heard::Patches(vec![
            patch(0, "running"),
            patch(1, "running"),
            patch(2, "running"),
        ]));
        settle(cx);
        let before = cx.read_entity(&rig.shell, |shell, cx| shell.store.read(cx).pick);
        focus_pane(&rig, cx);

        cx.simulate_keystrokes("up down");

        assert_eq!(typed(&rig), b"\x1b[A\x1b[B");
        let after = cx.read_entity(&rig.shell, |shell, cx| shell.store.read(cx).pick);
        assert_eq!(after, before, "the patch pick stays");
        assert!(inside(&rig, cx), "the terminal keeps focus");
    }

    #[gpui::test]
    fn clicking_outside_the_terminal_gives_focus_back(cx: &mut TestAppContext) {
        let (rig, cx) = a_live_rig(cx);
        focus_pane(&rig, cx);
        let bounds = cx.debug_bounds("session-pane").expect("the pane is drawn");

        let above = point(
            bounds.origin.x + gpui::px(4.0),
            bounds.origin.y - gpui::px(4.0),
        );
        cx.simulate_click(above, Modifiers::default());

        assert!(!inside(&rig, cx), "focus left the terminal");
    }

    #[gpui::test]
    fn clicking_inside_the_terminal_keeps_focus(cx: &mut TestAppContext) {
        let (rig, cx) = a_live_rig(cx);
        focus_pane(&rig, cx);
        let bounds = cx.debug_bounds("session-pane").expect("the pane is drawn");

        cx.simulate_click(bounds.center(), Modifiers::default());

        assert!(inside(&rig, cx), "the terminal keeps focus");
    }

    #[gpui::test]
    fn a_refused_resize_keeps_typing_on(cx: &mut TestAppContext) {
        let (rig, cx) = a_live_rig(cx);
        let _ = rig.tell.send(Heard::Refused {
            terminal: term(1),
            code: pb_proto::code::INVALID_PARAMS,
            why: "rows must be at least 1".into(),
        });
        settle(cx);
        let pane = pane(&rig, cx);
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.note()).as_deref(),
            Some("rows must be at least 1"),
            "the line says why"
        );
        assert!(!pane.read_with(cx, |pane, _| pane.read_only()));
        focus_pane(&rig, cx);

        cx.simulate_input("ls");

        assert_eq!(typed(&rig), b"ls", "typing still reaches the run");
    }

    #[gpui::test]
    fn an_unknown_terminal_is_read_only(cx: &mut TestAppContext) {
        let (rig, cx) = a_live_rig(cx);

        let _ = rig.tell.send(Heard::Refused {
            terminal: term(1),
            code: pb_proto::code::UNKNOWN_TERMINAL,
            why: "no terminal 1".into(),
        });
        settle(cx);

        let pane = pane(&rig, cx);
        assert!(pane.read_with(cx, |pane, _| pane.read_only()));
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.note()).as_deref(),
            Some("no such terminal")
        );
    }

    #[gpui::test]
    fn an_escape_split_across_an_ended_runs_frames_leaves_no_stray_text(cx: &mut TestAppContext) {
        let view = view(
            vec![run(
                "p1/impl#1",
                "done",
                Some(1),
                Some("2026-11-16T10:00:00Z"),
            )],
            vec![],
        );
        let (rig, cx) = open(cx, view);
        let _ = rig.tell.send(Heard::Terminal {
            terminal: term(1),
            frame: frame(1, "\x1b[3"),
        });
        let _ = rig.tell.send(Heard::Terminal {
            terminal: term(1),
            frame: frame(2, "1mred"),
        });
        settle(cx);

        let pane = pane(&rig, cx);
        let screen = pane.update(cx, |pane, cx| pane.screen_text(cx));
        assert!(screen.starts_with("red"), "got {screen:?}");
        assert!(
            !pane.update(cx, |pane, cx| pane.cursor_shown(cx)),
            "a read-only pane draws no cursor"
        );
    }

    #[gpui::test]
    fn a_headless_pane_draws_no_cursor(cx: &mut TestAppContext) {
        let (rig, cx) = a_live_rig(cx);
        let _ = rig.tell.send(Heard::Terminal {
            terminal: term(1),
            frame: frame(1, "out"),
        });
        let _ = rig.tell.send(Heard::Refused {
            terminal: term(1),
            code: pb_proto::code::HEADLESS_TERMINAL,
            why: "headless".into(),
        });
        let _ = rig.tell.send(Heard::Terminal {
            terminal: term(1),
            frame: frame(2, "\x1b[?25hmore"),
        });
        settle(cx);

        let pane = pane(&rig, cx);
        assert!(
            !pane.update(cx, |pane, cx| pane.cursor_shown(cx)),
            "no cursor, even when the program shows it again"
        );
    }

    #[gpui::test]
    fn enter_with_the_patch_page_hidden_leaves_the_keys_with_the_app(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        cx.update(|window, cx| {
            let focus = rig.shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.dispatch_action(crate::menus::TogglePatchPage);
        settle(cx);
        assert!(cx.debug_bounds("widget-patch-page").is_none());

        cx.simulate_keystrokes("enter");
        settle(cx);
        cx.dispatch_action(crate::menus::TogglePatchPage);
        settle(cx);

        assert!(cx.debug_bounds("widget-patch-page").is_some());
    }

    #[gpui::test]
    fn the_menu_works_after_a_tab_covers_the_focused_terminal(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        focus_pane(&rig, cx);
        cx.dispatch_action(crate::menus::AddPatchPage);
        settle(cx);
        assert!(cx.debug_bounds("widget-patch-page").is_none(), "covered");

        cx.dispatch_action(crate::menus::ToggleRail);
        settle(cx);

        assert!(cx.debug_bounds("widget-rail").is_none());
    }

    fn focus_shell(rig: &Rig, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            let focus = rig.shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        settle(cx);
    }

    fn in_terminal(rig: &Rig, cx: &mut VisualTestContext) -> bool {
        let pane = cx.read_entity(&rig.shell, |shell, _| shell.pane_of(term(1)));
        let Some(pane) = pane else { return false };
        cx.update(|window, cx| pane.read(cx).focus_handle(cx).contains_focused(window, cx))
    }

    #[gpui::test]
    fn enter_goes_into_the_terminal_of_the_only_page_even_pinned(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        let one = patch(1, "running").id;
        rig.shell.update_in(cx, |shell, _, cx| {
            shell.set_scope(
                "patch-page",
                crate::layout::Scope::Pinned { patch: one },
                cx,
            );
            shell.go_home(cx);
        });
        focus_shell(&rig, cx);

        cx.simulate_keystrokes("enter");
        settle(cx);

        assert!(in_terminal(&rig, cx));
    }

    #[gpui::test]
    fn a_page_in_front_draws_the_terminal_the_page_behind_it_has(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        focus_shell(&rig, cx);

        cx.dispatch_action(crate::menus::AddPatchPage);
        settle(cx);

        assert!(cx.debug_bounds("widget-patch-page").is_none(), "behind");
        assert!(cx.debug_bounds("session-pane").is_some());
        focus_shell(&rig, cx);
        cx.simulate_keystrokes("enter");
        settle(cx);
        assert!(in_terminal(&rig, cx));
    }

    #[gpui::test]
    fn a_dialog_gives_the_terminal_its_keys_back(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        focus_pane(&rig, cx);

        cx.dispatch_action(crate::menus::About);
        settle(cx);
        assert!(!in_terminal(&rig, cx));
        cx.simulate_keystrokes("escape");
        settle(cx);

        assert!(in_terminal(&rig, cx));
        assert!(typed(&rig).is_empty(), "Esc was the dialog's");
    }

    #[gpui::test]
    fn a_dialog_whose_terminal_left_gives_the_shell_the_keys(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        focus_pane(&rig, cx);
        cx.dispatch_action(crate::menus::About);
        settle(cx);
        cx.dispatch_action(crate::menus::TogglePatchPage);
        settle(cx);

        cx.simulate_keystrokes("escape");
        settle(cx);
        cx.dispatch_action(crate::menus::TogglePatchPage);
        settle(cx);

        assert!(cx.debug_bounds("sheet").is_none());
        assert!(cx.debug_bounds("widget-patch-page").is_some());
    }

    #[gpui::test]
    fn the_terminal_wears_the_theme_the_app_is_painted_in(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        focus_shell(&rig, cx);
        let pane = pane(&rig, cx);
        for (pick, theme) in [
            (
                &crate::menus::ThemeLight as &dyn gpui::Action,
                Appearance::Light,
            ),
            (&crate::menus::ThemeDark, Appearance::Dark),
        ] {
            cx.update(|window, cx| window.dispatch_action(pick.boxed_clone(), cx));
            settle(cx);

            let worn = pane.read_with(cx, |pane, _| pane.appearance);
            assert_eq!(worn, Some(theme));
        }
    }

    /// Turns the app light, then dark; returns what the program got for each.
    fn turned_light_then_dark(rig: &Rig, cx: &mut VisualTestContext) -> [Vec<u8>; 2] {
        typed(rig);
        [Appearance::Light, Appearance::Dark].map(|theme| {
            cx.update(|window, cx| {
                crate::skin::set(cx, theme);
                window.refresh();
            });
            settle(cx);
            typed(rig)
        })
    }

    #[gpui::test]
    fn a_program_that_asked_hears_of_a_theme_change_at_once(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        focus_pane(&rig, cx);
        tell_frame(&rig, live_frame(1, "\x1b[?2031h"), cx);

        let heard = turned_light_then_dark(&rig, cx);

        assert_eq!(heard, [b"\x1b[?997;2n", b"\x1b[?997;1n"]);
    }

    #[gpui::test]
    fn an_unfocused_panes_program_hears_of_a_theme_change_too(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        tell_frame(&rig, live_frame(1, "\x1b[?2031h"), cx);

        let heard = turned_light_then_dark(&rig, cx);

        assert_eq!(heard, [b"\x1b[?997;2n", b"\x1b[?997;1n"]);
    }

    #[gpui::test]
    fn a_program_that_did_not_ask_hears_nothing_of_a_theme_change(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        focus_pane(&rig, cx);
        tell_frame(&rig, live_frame(1, "ab"), cx);

        let heard = turned_light_then_dark(&rig, cx);

        assert_eq!(heard, [b"", b""]);
    }

    #[gpui::test]
    fn the_edit_menu_copies_from_and_pastes_into_the_terminal(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        tell_frame(&rig, live_frame(1, "hello"), cx);
        let area = cx.debug_bounds("session-pane").expect("the pane");
        let start = area.origin + point(gpui::px(7.0), gpui::px(5.0));
        let end = start + point(gpui::px(300.0), gpui::px(0.0));
        let left = gpui::MouseButton::Left;
        cx.simulate_mouse_down(start, left, Modifiers::none());
        cx.simulate_mouse_move(end, left, Modifiers::none());
        cx.simulate_mouse_up(end, left, Modifiers::none());
        focus_pane(&rig, cx);

        cx.dispatch_action(gpui_component::input::Copy);
        settle(cx);
        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref().map(str::trim_end), Some("hello"));
        cx.dispatch_action(gpui_component::input::Paste);
        settle(cx);

        assert_eq!(String::from_utf8_lossy(&typed(&rig)).trim_end(), "hello");
    }

    /// A live terminal on the page and an open permission; what the shell answers.
    fn with_permission(rig: &Rig, cx: &mut VisualTestContext) -> Receiver<pb_proto::AskAnswer> {
        let (answer, answers) = mpsc::channel();
        rig.shell
            .update_in(cx, |shell, _, _| shell.answers = Some(answer));
        let ask = crate::store::tests::ask(1, 1, "permission");
        let _ = rig.tell.send(Heard::Asks(vec![ask]));
        settle(cx);
        answers
    }

    #[gpui::test]
    fn enter_on_a_focused_card_answers_it_and_leaves_the_terminal(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        let answers = with_permission(&rig, cx);
        rig.shell.update_in(cx, |shell, window, cx| {
            let rail = shell.rail.clone();
            rail.update(cx, |rail, cx| rail.focus_card(window, cx));
        });
        settle(cx);

        cx.simulate_keystrokes("enter");
        settle(cx);

        assert_eq!(answers.try_iter().count(), 1);
        assert!(!in_terminal(&rig, cx));
    }

    #[gpui::test]
    fn enter_in_the_ask_queue_answers_there_and_leaves_the_terminal(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        let answers = with_permission(&rig, cx);
        focus_shell(&rig, cx);
        cx.simulate_keystrokes("cmd-k");
        settle(cx);

        cx.simulate_keystrokes("enter");
        settle(cx);

        assert_eq!(answers.try_iter().count(), 1);
        assert!(!in_terminal(&rig, cx));
    }

    /// [`live_run`] with a shell tab, open or `closed`.
    fn with_shell(closed: bool) -> PatchView {
        let mut json = serde_json::to_value(live_run()).expect("json");
        let mut shell = json!({
            "terminal": term(9).to_string(), "kind": "shell",
            "opened": "2026-11-16T11:00:00Z",
        });
        if closed {
            shell["closed"] = json!("2026-11-16T11:30:00Z");
        }
        json["terminals"] = json!([shell]);
        serde_json::from_value(json).expect("a patch view")
    }

    /// The person is typing in a shell tab beside the run.
    fn in_a_shell(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
        let (rig, cx) = open(cx, with_shell(false));
        focus_shell(&rig, cx);
        cx.simulate_keystrokes("cmd-2");
        settle(cx);
        assert_eq!(shown(&rig, cx), Some(term(9)));
        focus_pane(&rig, cx);
        (rig, cx)
    }

    /// The shell exits under the person, and the page shows the run again.
    fn shell_exits(rig: &Rig, cx: &mut VisualTestContext) {
        let _ = rig.tell.send(Heard::Patch(Box::new(with_shell(true))));
        settle(cx);
    }

    #[gpui::test]
    fn keys_typed_as_the_terminal_gives_way_to_another_answer_no_ask(cx: &mut TestAppContext) {
        let (rig, cx) = in_a_shell(cx);
        let answers = with_permission(&rig, cx);
        cx.simulate_keystrokes("a");
        settle(cx);
        assert_eq!(answers.try_iter().count(), 0, "the terminal's key");

        shell_exits(&rig, cx);
        assert_eq!(shown(&rig, cx), Some(term(1)));
        cx.simulate_keystrokes("d");
        settle(cx);

        assert_eq!(answers.try_iter().count(), 0, "typed at the agent");
    }

    #[gpui::test]
    fn a_widget_added_beside_the_terminal_leaves_it_the_keys(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        focus_pane(&rig, cx);

        cx.dispatch_action(crate::menus::AddRail);
        settle(cx);

        assert!(in_terminal(&rig, cx));
    }

    /// The person types at patch 1's agent, patch 2 has a permission open, and
    /// patch 1 leaves the list.
    fn terminals_patch_leaves(
        cx: &mut TestAppContext,
    ) -> (Rig, Receiver<pb_proto::AskAnswer>, &mut VisualTestContext) {
        let (rig, cx) = open(cx, live_run());
        let (answer, answers) = mpsc::channel();
        rig.shell
            .update_in(cx, |shell, _, _| shell.answers = Some(answer));
        let two = patch(2, "running");
        let _ = rig
            .tell
            .send(Heard::Patches(vec![patch(1, "running"), two.clone()]));
        let ask = crate::store::tests::ask(2, 2, "permission");
        let _ = rig.tell.send(Heard::Asks(vec![ask]));
        settle(cx);
        focus_pane(&rig, cx);
        let _ = rig.tell.send(Heard::Patches(vec![two]));
        settle(cx);
        assert_eq!(answers.try_iter().count(), 0);
        (rig, answers, cx)
    }

    #[gpui::test]
    fn keys_typed_as_the_terminals_patch_leaves_answer_no_other_patchs_ask(
        cx: &mut TestAppContext,
    ) {
        let (_rig, answers, cx) = terminals_patch_leaves(cx);

        cx.simulate_keystrokes("d a 1 tab enter d");
        settle(cx);

        assert_eq!(answers.try_iter().count(), 0, "typed at the agent");
    }

    #[gpui::test]
    fn the_ask_keys_come_back_once_the_person_moves_the_focus(cx: &mut TestAppContext) {
        let (_rig, answers, cx) = terminals_patch_leaves(cx);

        cx.simulate_keystrokes("cmd-shift-e d");
        settle(cx);

        let answered: Vec<_> = answers.try_iter().map(|answer| answer.ask).collect();
        assert_eq!(answered, [crate::store::tests::ask(2, 2, "permission").id]);
    }

    #[gpui::test]
    fn a_click_gives_the_ask_keys_back(cx: &mut TestAppContext) {
        let (_rig, answers, cx) = terminals_patch_leaves(cx);
        let bar = cx.debug_bounds("toolbar").expect("the toolbar");

        cx.simulate_click(bar.center(), Modifiers::none());
        cx.simulate_keystrokes("d");
        settle(cx);

        assert_eq!(answers.try_iter().count(), 1);
    }

    #[gpui::test]
    fn enter_typed_as_the_terminal_gives_way_goes_into_no_other(cx: &mut TestAppContext) {
        let (rig, cx) = in_a_shell(cx);
        shell_exits(&rig, cx);
        let _ = typed(&rig);

        cx.simulate_keystrokes("enter y");
        settle(cx);

        assert!(typed(&rig).is_empty(), "meant for the first agent");
        cx.simulate_keystrokes("cmd-shift-e enter y");
        settle(cx);
        assert_eq!(typed(&rig), b"y");
    }

    #[gpui::test]
    fn enter_goes_into_the_terminal_after_a_note_empties_the_rail(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, live_run());
        let (answer, answers) = mpsc::channel();
        rig.shell
            .update_in(cx, |shell, _, _| shell.answers = Some(answer));
        let ask = crate::store::tests::ask(1, 1, "permission");
        let _ = rig.tell.send(Heard::Asks(vec![ask]));
        settle(cx);
        rig.shell.update_in(cx, |shell, window, cx| {
            window.focus(&shell.focus.clone(), cx);
        });
        cx.simulate_keystrokes("tab n o enter");
        settle(cx);
        assert_eq!(answers.try_iter().count(), 1, "the note went out");
        let _ = rig.tell.send(Heard::Asks(Vec::new()));
        settle(cx);

        cx.simulate_keystrokes("enter");
        settle(cx);

        assert!(in_terminal(&rig, cx));
    }

    #[gpui::test]
    fn a_dialog_or_the_queue_closed_over_a_replaced_terminal_answers_no_ask(
        cx: &mut TestAppContext,
    ) {
        for over in ["dialog", "queue"] {
            let (rig, cx) = in_a_shell(cx);
            let (answer, answers) = mpsc::channel();
            rig.shell
                .update_in(cx, |shell, _, _| shell.answers = Some(answer));
            let ask = crate::store::tests::ask(1, 1, "permission");
            let _ = rig.tell.send(Heard::Asks(vec![ask]));
            settle(cx);
            match over {
                "dialog" => cx.dispatch_action(crate::menus::About),
                _ => cx.simulate_keystrokes("cmd-k"),
            }
            settle(cx);
            shell_exits(&rig, cx);

            cx.simulate_keystrokes("escape");
            settle(cx);
            cx.simulate_keystrokes("d enter");
            settle(cx);

            assert_eq!(answers.try_iter().count(), 0, "{over}");
        }
    }

    #[gpui::test]
    fn enter_held_on_the_last_ask_types_nothing_into_the_terminal(cx: &mut TestAppContext) {
        for keys in ["cmd-left enter", "cmd-left tab n o enter"] {
            let (rig, cx) = open(cx, live_run());
            let answers = with_permission(&rig, cx);
            focus_shell(&rig, cx);
            cx.simulate_keystrokes(keys);
            crate::rail::tests::hold_enter(cx);
            crate::rail::tests::hold_enter(cx);
            settle(cx);

            assert_eq!(answers.try_iter().count(), 1, "{keys}");
            assert_eq!(typed(&rig), b"", "{keys}");
        }
    }
}
