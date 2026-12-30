//! The main Conductor (D56): a row pinned above every patch, and its terminal
//! in the middle pane.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    StatefulInteractiveElement, Styled, Window, div, px, svg,
};
use pb_proto::{Method, TerminalId};
use pb_theme::{SPACE_1, SPACE_2, SPACE_3, Theme};

use crate::session::{Picked, note_line};
use crate::shell::Shell;
use crate::skin::{tokens, typeset};
use crate::store::Link;

type Click = Box<dyn Fn(&mut Window, &mut App)>;

/// The main Conductor as the window holds it: view state only.
#[derive(Default)]
pub(crate) struct MainConductor {
    /// It is in the middle pane, in the patch page's place.
    pub(crate) shown: bool,
    terminal: Option<TerminalId>,
    /// A call is on its way: a second click sends nothing.
    asking: bool,
    refused: Option<Refused>,
}

/// The last call, which the daemon refused.
struct Refused {
    why: String,
    /// It was the open, which picking the row again sends again.
    retries: bool,
}

/// The row pinned above every patch.
#[derive(IntoElement)]
pub(crate) struct ConductorRow {
    picked: bool,
    on_click: Option<Click>,
    on_new_session: Option<Click>,
    theme: Option<Theme>,
}

impl ConductorRow {
    pub(crate) fn new() -> Self {
        Self {
            picked: false,
            on_click: None,
            on_new_session: None,
            theme: None,
        }
    }

    pub(crate) fn picked(mut self, picked: bool) -> Self {
        self.picked = picked;
        self
    }

    pub(crate) fn on_click(mut self, click: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(click));
        self
    }

    pub(crate) fn on_new_session(
        mut self,
        click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_new_session = Some(Box::new(click));
        self
    }

    pub(crate) fn theme(mut self, theme: Theme) -> Self {
        self.theme = Some(theme);
        self
    }
}

impl RenderOnce for ConductorRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = self.theme.unwrap_or_else(|| tokens(cx));
        let (hover, picked) = (theme.bg_hover, self.picked);
        let new_session = typeset(div(), pb_theme::SMALL)
            .id("conductor-new-session")
            .debug_selector(|| "conductor-new-session".to_string())
            .flex_none()
            .px(px(SPACE_1))
            .rounded(px(pb_theme::RADIUS_1))
            .border_1()
            .border_color(theme.line_strong)
            .text_color(theme.text_2)
            .hover(|key| key.bg(theme.bg_raised))
            // Out of the way until the row is picked or pointed at.
            .when(!picked, |key| {
                key.opacity(0.0)
                    .group_hover("conductor-row", |key| key.opacity(1.0))
            })
            .when_some(self.on_new_session, |key, click| {
                key.on_click(move |_, window, cx| {
                    // The row under the key is not clicked.
                    cx.stop_propagation();
                    click(window, cx);
                })
            })
            .child("New session");
        typeset(div(), pb_theme::BODY)
            .id("conductor-row")
            .group("conductor-row")
            .debug_selector(|| "conductor-row".to_string())
            .h(px(pb_theme::SIZE_ROW))
            .flex_none()
            .px(px(SPACE_3))
            .flex()
            .items_center()
            .gap(px(SPACE_2))
            .rounded(px(pb_theme::RADIUS_1))
            .when(picked, |row| row.bg(theme.bg_selected))
            .hover(|row| row.bg(hover))
            .text_color(if picked { theme.text_1 } else { theme.text_2 })
            .when_some(self.on_click, |row, click| {
                row.on_click(move |_, window, cx| click(window, cx))
            })
            .child(
                svg()
                    .path("icons/chat.svg")
                    .size(px(pb_theme::BODY.size))
                    .flex_none()
                    .text_color(theme.text_2),
            )
            .child(div().flex_1().child("Conductor"))
            .child(new_session)
    }
}

impl Shell {
    pub(crate) fn conductor_row(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> ConductorRow {
        let (picking, renewing) = (cx.weak_entity(), cx.weak_entity());
        ConductorRow::new()
            .picked(self.conductor.shown)
            .on_click(move |window, cx| {
                let _ = picking.update(cx, |shell, cx| {
                    window.focus(&shell.focus, cx);
                    shell.show_conductor(cx);
                    shell.open_conductor(cx);
                });
            })
            .on_new_session(move |window, cx| {
                let _ = renewing.update(cx, |shell, cx| {
                    window.focus(&shell.focus, cx);
                    shell.show_conductor(cx);
                    shell.new_conductor_session(cx);
                });
            })
            .theme(theme.clone())
    }

    /// Puts the Conductor in the middle pane, with no patch picked.
    fn show_conductor(&mut self, cx: &mut Context<'_, Self>) {
        self.go_home(cx);
        self.conductor.shown = true;
        self.sync_pane(cx);
    }

    /// Whether a call can be sent now. One made while the daemon is away would
    /// wait in the link and open a Conductor nobody is waiting for.
    fn can_ask_for_conductor(&self, cx: &App) -> bool {
        !self.conductor.asking && self.store.read(cx).link == Link::Connected
    }

    /// Asks for the open Conductor, or a new one: the daemon answers with the
    /// terminal it has, so asking again is safe.
    fn open_conductor(&mut self, cx: &mut Context<'_, Self>) {
        if !self.can_ask_for_conductor(cx) {
            return;
        }
        self.conductor.refused = None;
        self.conductor.asking = true;
        self.command(Method::ConductorOpen);
        cx.notify();
    }

    /// The daemon is back. After a mere drop it answers with the terminal it
    /// still has; after its restart that one's program is gone, and it resumes
    /// the session in another. One that exited stays so until it is picked.
    pub(crate) fn conductor_back(&mut self, cx: &mut Context<'_, Self>) {
        let live = self
            .conductor
            .terminal
            .and_then(|terminal| self.panes.get(&terminal))
            .is_some_and(|pane| !pane.read(cx).read_only());
        if self.conductor.shown && live {
            self.open_conductor(cx);
        }
    }

    /// Closes the session; the fresh one is opened once the daemon says so.
    /// Until then the terminal stays: a refused close leaves it running.
    fn new_conductor_session(&mut self, cx: &mut Context<'_, Self>) {
        if !self.can_ask_for_conductor(cx) {
            return;
        }
        self.conductor.refused = None;
        self.conductor.asking = true;
        self.command(Method::ConductorClose);
        cx.notify();
    }

    pub(crate) fn conductor_opened(&mut self, terminal: TerminalId, cx: &mut Context<'_, Self>) {
        self.conductor.asking = false;
        self.conductor.refused = None;
        let before = self.conductor.terminal.replace(terminal);
        // The person was typing in the one this replaces.
        if self.conductor.shown
            && before != Some(terminal)
            && before
                .and_then(|before| self.panes.get(&before))
                .is_some_and(|pane| pane.read(cx).has_keys())
        {
            self.focus_next = Some((None, terminal));
        }
        self.sync_pane(cx);
    }

    pub(crate) fn conductor_closed(&mut self, cx: &mut Context<'_, Self>) {
        self.conductor.asking = false;
        self.conductor.terminal = None;
        self.open_conductor(cx);
        self.sync_pane(cx);
    }

    pub(crate) fn conductor_refused(
        &mut self,
        call: &Method,
        why: String,
        cx: &mut Context<'_, Self>,
    ) {
        self.conductor.asking = false;
        self.conductor.refused = Some(Refused {
            why,
            retries: matches!(call, Method::ConductorOpen),
        });
        cx.notify();
    }

    /// The Conductor's terminal, with a pane of its own.
    pub(crate) fn sync_conductor_pane(&mut self, cx: &mut Context<'_, Self>) -> Option<TerminalId> {
        let terminal = self.conductor.terminal?;
        let picked = Picked {
            run: None,
            terminal,
            state: pb_proto::RunState::Live,
            ended: None,
        };
        self.pane_for(picked, cx);
        Some(terminal)
    }

    /// What the person is told about the Conductor, and whether picking the
    /// row again would help.
    fn conductor_note(&self, cx: &App) -> Option<(String, bool)> {
        let conductor = &self.conductor;
        match &self.store.read(cx).link {
            Link::Connecting { why: None } => {
                return Some(("Connecting to the daemon…".to_string(), false));
            }
            Link::Connecting { why: Some(why) } | Link::Reconnecting { why } => {
                return Some((format!("The daemon is away: {why}"), false));
            }
            Link::Connected => {}
        }
        if let Some(refused) = &conductor.refused {
            return Some((refused.why.clone(), refused.retries));
        }
        // An open terminal speaks for itself.
        if conductor.terminal.is_some() {
            return None;
        }
        let note = if conductor.asking {
            "Opening the Conductor…"
        } else {
            "Pick Conductor to open it."
        };
        Some((note.to_string(), false))
    }

    /// The middle pane while the Conductor is picked: its terminal, with any
    /// note in a line under it, or the note alone when there is no terminal.
    /// An open terminal is always drawn: one that isn't loses the keys.
    pub(crate) fn conductor_page(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        const RETRY: &str = "Pick Conductor again to retry.";
        let note = self.conductor_note(cx);
        if self.conductor.terminal.is_some() {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.0))
                        .child(self.terminal_body(theme, cx)),
                )
                .children(note.map(|(why, retries)| {
                    let selector = format!("conductor-note-{why}");
                    div()
                        .flex_none()
                        .debug_selector(|| selector)
                        .child(note_line(theme, why).when(retries, |line| {
                            line.child(
                                div()
                                    .debug_selector(|| "conductor-retry".into())
                                    .child(RETRY),
                            )
                        }))
                }))
                .into_any_element();
        }
        let (why, retries) = note.unwrap_or_default();
        let selector = format!("conductor-note-{why}");
        typeset(div(), pb_theme::SMALL)
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(SPACE_1))
            .text_color(theme.text_3)
            .child(div().debug_selector(|| selector).child(why))
            .when(retries, |note| {
                note.child(
                    div()
                        .debug_selector(|| "conductor-retry".into())
                        .child(RETRY),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver, Sender};

    use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext};
    use pb_proto::{Frame, Method, TerminalId};
    use serde_json::json;

    use crate::session::TerminalCall;
    use crate::shell::{Shell, bind_keys};
    use crate::store::tests::patch;
    use crate::store::{Heard, Refusal};

    struct Rig {
        shell: Entity<Shell>,
        tell: Sender<Heard>,
        calls: Receiver<Method>,
        terminals: Receiver<TerminalCall>,
    }

    fn term(n: u8) -> TerminalId {
        serde_json::from_value(json!(format!("00000000-0000-0000-0001-0000000000{n:02x}")))
            .expect("a terminal id")
    }

    fn open(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
        set_up(cx);
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Back);
        let _ = tell.send(Heard::Patches(vec![
            patch(1, "running"),
            patch(2, "needs-you"),
        ]));
        rig(cx, tell, heard)
    }

    /// The window over a link that has told it only what is in `heard`.
    fn rig(
        cx: &mut TestAppContext,
        tell: Sender<Heard>,
        heard: Receiver<Heard>,
    ) -> (Rig, &mut VisualTestContext) {
        let (call, calls) = mpsc::channel();
        let (terminal, terminals) = mpsc::channel();
        let (shell, cx) = cx.add_window_view(|window, cx| {
            let mut shell = Shell::open_in(window, cx, heard, None);
            shell.commands = Some(call);
            shell.terminals = Some(terminal);
            shell
        });
        let rig = Rig {
            shell,
            tell,
            calls,
            terminals,
        };
        settle(cx);
        (rig, cx)
    }

    fn set_up(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
    }

    /// The shell polls its channel every 50 ms.
    fn settle(cx: &mut VisualTestContext) {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
    }

    fn hear(rig: &Rig, heard: Heard, cx: &mut VisualTestContext) {
        let _ = rig.tell.send(heard);
        settle(cx);
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        settle(cx);
    }

    fn sent(rig: &Rig) -> Vec<&'static str> {
        rig.calls
            .try_iter()
            .map(|call| match call {
                Method::ConductorOpen => "conductor.open",
                Method::ConductorClose => "conductor.close",
                _ => "another call",
            })
            .collect()
    }

    fn opened(rig: &Rig, n: u8, cx: &mut VisualTestContext) {
        hear(rig, Heard::ConductorOpened { terminal: term(n) }, cx);
    }

    fn refuse(rig: &Rig, call: Method, why: &str, cx: &mut VisualTestContext) {
        let why = Refusal {
            why: why.to_string(),
            unfinished: false,
        };
        let call = Box::new(call);
        hear(rig, Heard::CommandRefused { call, why }, cx);
    }

    fn exit(rig: &Rig, terminal: TerminalId, cx: &mut VisualTestContext) {
        let frame: Frame = serde_json::from_value(json!({
            "seq": 1, "t": 1, "bytes_b64": "", "kind": {"exit": {"code": 0}},
        }))
        .expect("a frame");
        hear(rig, Heard::Terminal { terminal, frame }, cx);
    }

    /// The Conductor, open on terminal 1.
    fn open_on_1(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
        let (rig, cx) = open(cx);
        click("conductor-row", cx);
        opened(&rig, 1, cx);
        let _ = sent(&rig);
        (rig, cx)
    }

    /// What typing `keys` now sends, and to which terminal.
    fn typing(rig: &Rig, keys: &str, cx: &mut VisualTestContext) -> Vec<(TerminalId, Vec<u8>)> {
        rig.terminals.try_iter().for_each(drop);
        cx.simulate_input(keys);
        settle(cx);
        rig.terminals
            .try_iter()
            .filter_map(|call| match call {
                TerminalCall::Input { terminal, bytes } => Some((terminal, bytes)),
                _ => None,
            })
            .collect()
    }

    fn shown(rig: &Rig, cx: &mut VisualTestContext) -> Option<TerminalId> {
        cx.read_entity(&rig.shell, |shell, _| shell.shown_terminal())
    }

    #[gpui::test]
    fn the_conductor_row_is_above_every_patch(cx: &mut TestAppContext) {
        let (_rig, cx) = open(cx);

        let row = cx.debug_bounds("conductor-row").expect("the Conductor row");

        for patch in ["patch-row-patch-1", "patch-row-patch-2"] {
            let patch = cx.debug_bounds(patch).expect("a patch row");
            assert!(row.bottom() <= patch.top(), "{row:?} {patch:?}");
        }
    }

    #[gpui::test]
    fn picking_it_opens_the_main_conductor_in_the_middle(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx);

        click("conductor-row", cx);
        assert_eq!(sent(&rig), ["conductor.open"]);
        opened(&rig, 1, cx);

        assert_eq!(shown(&rig, cx), Some(term(1)));
        assert!(cx.debug_bounds("session-pane").is_some());
        assert!(cx.debug_bounds("tab-bar").is_none(), "terminal only");
    }

    #[gpui::test]
    fn nothing_is_opened_until_it_is_picked(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx);
        click("patch-row-patch-1", cx);
        assert!(sent(&rig).is_empty());

        click("conductor-row", cx);

        assert_eq!(sent(&rig), ["conductor.open"]);
    }

    #[gpui::test]
    fn picking_a_patch_goes_back_to_the_patch(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx);
        click("conductor-row", cx);
        opened(&rig, 1, cx);

        click("patch-row-patch-1", cx);

        assert!(cx.debug_bounds("tab-bar").is_some());
        assert_ne!(shown(&rig, cx), Some(term(1)));
    }

    #[gpui::test]
    fn new_session_closes_it_and_opens_a_fresh_one(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx);
        click("conductor-row", cx);
        opened(&rig, 1, cx);
        let _ = sent(&rig);

        click("conductor-new-session", cx);
        assert_eq!(sent(&rig), ["conductor.close"]);
        hear(&rig, Heard::ConductorClosed, cx);
        assert_eq!(sent(&rig), ["conductor.open"]);
        opened(&rig, 2, cx);

        assert_eq!(shown(&rig, cx), Some(term(2)));
    }

    #[gpui::test]
    fn a_refused_open_says_why_and_picking_again_retries(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx);
        click("conductor-row", cx);
        let _ = sent(&rig);

        refuse(&rig, Method::ConductorOpen, "no claude", cx);

        assert!(cx.debug_bounds("conductor-note-no claude").is_some());
        assert!(cx.debug_bounds("sheet").is_none());
        click("conductor-row", cx);
        assert_eq!(sent(&rig), ["conductor.open"]);
    }

    #[gpui::test]
    fn with_the_daemon_away_it_says_why_and_sends_nothing(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx);
        hear(&rig, Heard::Lost("no daemon".to_string()), cx);

        click("conductor-row", cx);

        assert!(sent(&rig).is_empty());
        assert!(
            cx.debug_bounds("conductor-note-The daemon is away: no daemon")
                .is_some()
        );
        hear(&rig, Heard::Back, cx);
        click("conductor-row", cx);
        assert_eq!(sent(&rig), ["conductor.open"]);
    }

    #[gpui::test]
    fn an_exited_conductor_says_so(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx);
        click("conductor-row", cx);
        opened(&rig, 1, cx);

        exit(&rig, term(1), cx);

        let note = cx.read_entity(&rig.shell, |shell, cx| {
            shell.session_pane().and_then(|pane| pane.read(cx).note())
        });
        assert_eq!(note.as_deref(), Some("exited"));
    }

    #[gpui::test]
    fn home_and_the_arrows_leave_the_conductor(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx);
        click("conductor-row", cx);
        opened(&rig, 1, cx);

        click("home-row", cx);

        assert_eq!(shown(&rig, cx), None);
        click("conductor-row", cx);
        cx.simulate_keystrokes("down");
        settle(cx);
        assert_ne!(shown(&rig, cx), Some(term(1)));
        assert!(cx.debug_bounds("tab-bar").is_some());
    }

    #[gpui::test]
    fn a_dropped_link_keeps_the_terminal_and_its_keys(cx: &mut TestAppContext) {
        let (rig, cx) = open_on_1(cx);
        cx.simulate_keystrokes("enter");
        assert_eq!(typing(&rig, "a", cx), [(term(1), b"a".to_vec())]);

        hear(&rig, Heard::Lost("hung up".to_string()), cx);

        assert!(cx.debug_bounds("session-pane").is_some());
        assert!(
            cx.debug_bounds("conductor-note-The daemon is away: hung up")
                .is_some()
        );
        hear(&rig, Heard::Back, cx);
        assert_eq!(typing(&rig, "b", cx), [(term(1), b"b".to_vec())]);
    }

    #[gpui::test]
    fn picking_it_again_keeps_the_open_terminal_drawn(cx: &mut TestAppContext) {
        let (rig, cx) = open_on_1(cx);

        click("conductor-row", cx);

        assert_eq!(sent(&rig), ["conductor.open"]);
        assert!(cx.debug_bounds("session-pane").is_some());
        refuse(&rig, Method::ConductorOpen, "no claude", cx);
        assert!(cx.debug_bounds("session-pane").is_some());
        assert!(cx.debug_bounds("conductor-note-no claude").is_some());
        assert!(cx.debug_bounds("conductor-retry").is_some());
        cx.simulate_keystrokes("enter");
        assert_eq!(typing(&rig, "a", cx), [(term(1), b"a".to_vec())]);
    }

    #[gpui::test]
    fn before_the_first_connection_it_says_it_is_connecting(cx: &mut TestAppContext) {
        set_up(cx);
        let (tell, heard) = mpsc::channel();
        let (rig, cx) = rig(cx, tell, heard);

        click("conductor-row", cx);

        assert!(sent(&rig).is_empty());
        assert!(
            cx.debug_bounds("conductor-note-Connecting to the daemon…")
                .is_some()
        );
    }

    #[gpui::test]
    fn a_refused_close_keeps_the_terminal_and_says_why(cx: &mut TestAppContext) {
        let (rig, cx) = open_on_1(cx);

        click("conductor-new-session", cx);
        assert_eq!(shown(&rig, cx), Some(term(1)), "it is not closed yet");
        refuse(&rig, Method::ConductorClose, "disk full", cx);

        assert_eq!(shown(&rig, cx), Some(term(1)));
        assert!(cx.debug_bounds("session-pane").is_some());
        assert!(cx.debug_bounds("conductor-note-disk full").is_some());
        assert!(
            cx.debug_bounds("conductor-retry").is_none(),
            "picking it again would not retry the close"
        );
    }

    #[gpui::test]
    fn a_closed_session_leaves_the_pane_before_the_next_opens(cx: &mut TestAppContext) {
        let (rig, cx) = open_on_1(cx);
        click("conductor-new-session", cx);

        hear(&rig, Heard::ConductorClosed, cx);

        assert_eq!(shown(&rig, cx), None);
        assert!(
            cx.debug_bounds("conductor-note-Opening the Conductor…")
                .is_some()
        );
    }

    #[gpui::test]
    fn after_a_daemon_restart_the_conductor_resumes_with_the_keys(cx: &mut TestAppContext) {
        let (rig, cx) = open_on_1(cx);
        cx.simulate_keystrokes("enter");
        hear(&rig, Heard::Lost("restart".to_string()), cx);

        hear(&rig, Heard::Back, cx);

        assert_eq!(sent(&rig), ["conductor.open"]);
        opened(&rig, 2, cx);
        assert_eq!(shown(&rig, cx), Some(term(2)));
        assert_eq!(typing(&rig, "a", cx), [(term(2), b"a".to_vec())]);
    }

    #[gpui::test]
    fn a_resumed_conductor_takes_no_keys_it_did_not_have(cx: &mut TestAppContext) {
        let (rig, cx) = open_on_1(cx);
        hear(&rig, Heard::Lost("restart".to_string()), cx);
        hear(&rig, Heard::Back, cx);

        opened(&rig, 2, cx);

        assert!(typing(&rig, "a", cx).is_empty());
    }

    #[gpui::test]
    fn an_exited_or_hidden_conductor_is_not_reopened_by_a_reconnect(cx: &mut TestAppContext) {
        let (rig, cx) = open_on_1(cx);
        exit(&rig, term(1), cx);
        hear(&rig, Heard::Lost("restart".to_string()), cx);
        hear(&rig, Heard::Back, cx);
        assert!(sent(&rig).is_empty(), "exited");

        click("conductor-row", cx);
        opened(&rig, 2, cx);
        click("patch-row-patch-1", cx);
        let _ = sent(&rig);
        hear(&rig, Heard::Lost("restart".to_string()), cx);
        hear(&rig, Heard::Back, cx);

        assert!(sent(&rig).is_empty(), "hidden");
    }
}
