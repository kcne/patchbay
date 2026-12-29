//! The main Conductor (D56): a row pinned above every patch, and its terminal
//! in the middle pane.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    StatefulInteractiveElement, Styled, Window, div, px, svg,
};
use pb_proto::{Method, TerminalId};
use pb_theme::{SPACE_1, SPACE_2, SPACE_3, Theme};

use crate::session::Picked;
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
    /// Why the daemon refused the last call.
    refused: Option<String>,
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

    /// Closes the session; the fresh one is opened once the daemon says so.
    fn new_conductor_session(&mut self, cx: &mut Context<'_, Self>) {
        if !self.can_ask_for_conductor(cx) {
            return;
        }
        self.conductor.refused = None;
        self.conductor.asking = true;
        self.conductor.terminal = None;
        self.command(Method::ConductorClose);
        self.sync_pane(cx);
    }

    pub(crate) fn conductor_opened(&mut self, terminal: TerminalId, cx: &mut Context<'_, Self>) {
        self.conductor.asking = false;
        self.conductor.refused = None;
        self.conductor.terminal = Some(terminal);
        self.sync_pane(cx);
    }

    pub(crate) fn conductor_closed(&mut self, cx: &mut Context<'_, Self>) {
        self.conductor.asking = false;
        self.open_conductor(cx);
    }

    pub(crate) fn conductor_refused(&mut self, why: String, cx: &mut Context<'_, Self>) {
        self.conductor.asking = false;
        self.conductor.refused = Some(why);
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

    /// The middle pane while the Conductor is picked: its terminal and nothing
    /// else, or why there is none.
    pub(crate) fn conductor_page(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let conductor = &self.conductor;
        let away = match &self.store.read(cx).link {
            Link::Connected => None,
            Link::Connecting { why } => Some(why.clone().unwrap_or_default()),
            Link::Reconnecting { why } => Some(why.clone()),
        };
        let note = if let Some(why) = away {
            Some((format!("The daemon is away: {why}"), ""))
        } else if let Some(why) = &conductor.refused {
            Some((why.clone(), "Pick Conductor again to retry."))
        } else if conductor.asking {
            Some(("Opening the Conductor…".to_string(), ""))
        } else if conductor.terminal.is_none() {
            Some(("Pick Conductor to open it.".to_string(), ""))
        } else {
            None
        };
        let body = match note {
            Some((why, then)) => {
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
                    .when(!then.is_empty(), |note| note.child(then))
                    .into_any_element()
            }
            None => self.terminal_body(theme, cx),
        };
        div().size_full().child(body).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver, Sender};

    use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext};
    use pb_proto::{Frame, Method, TerminalId};
    use serde_json::json;

    use crate::shell::{Shell, bind_keys};
    use crate::store::tests::patch;
    use crate::store::{Heard, Refusal};

    struct Rig {
        shell: Entity<Shell>,
        tell: Sender<Heard>,
        calls: Receiver<Method>,
    }

    fn term(n: u8) -> TerminalId {
        serde_json::from_value(json!(format!("00000000-0000-0000-0001-0000000000{n:02x}")))
            .expect("a terminal id")
    }

    fn open(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (tell, heard) = mpsc::channel();
        let (call, calls) = mpsc::channel();
        let _ = tell.send(Heard::Back);
        let _ = tell.send(Heard::Patches(vec![
            patch(1, "running"),
            patch(2, "needs-you"),
        ]));
        let (shell, cx) = cx.add_window_view(|window, cx| {
            let mut shell = Shell::open_in(window, cx, heard, None);
            shell.commands = Some(call);
            shell
        });
        let rig = Rig { shell, tell, calls };
        settle(cx);
        (rig, cx)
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

        let why = Refusal {
            why: "no claude".to_string(),
            unfinished: false,
        };
        let call = Box::new(Method::ConductorOpen);
        hear(&rig, Heard::CommandRefused { call, why }, cx);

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

        let frame: Frame = serde_json::from_value(json!({
            "seq": 1, "t": 1, "bytes_b64": "", "kind": {"exit": {"code": 0}},
        }))
        .expect("a frame");
        let terminal = term(1);
        hear(&rig, Heard::Terminal { terminal, frame }, cx);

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
}
