//! The main Conductor (D56): a row pinned above every patch, and its terminal
//! in the middle pane.

/// The row pinned above every patch.
#[allow(dead_code)]
fn conductor_row() {
    todo!()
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
