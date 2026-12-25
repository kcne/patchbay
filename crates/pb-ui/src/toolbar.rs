//! The window's toolbar (D55): the open patch and Asks, in the row of the
//! traffic lights.

/// The strip in the row of the traffic lights.
pub struct Toolbar;

impl Toolbar {
    pub fn draw() {
        todo!()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext};
    use pb_proto::PatchSummary;

    use crate::shell::Shell;
    use crate::store::Heard;
    use crate::store::tests::{ask, patch};

    type Cx<'a> = &'a mut VisualTestContext;

    fn open<'a>(
        cx: &'a mut TestAppContext,
        patches: Vec<PatchSummary>,
    ) -> (Entity<Shell>, mpsc::Sender<Heard>, Cx<'a>) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            crate::shell::bind_keys(cx);
        });
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(patches));
        let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, None));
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

    fn pick(shell: &Entity<Shell>, cx: Cx<'_>, n: u8) {
        let id = patch(n, "running").id;
        cx.update(|_, cx| shell.update(cx, |shell, cx| shell.pick(id, cx)));
        cx.run_until_parked();
    }

    fn bounds(cx: Cx<'_>, id: &'static str) -> Option<Bounds<Pixels>> {
        cx.run_until_parked();
        cx.debug_bounds(id)
    }

    fn click(cx: Cx<'_>, id: &'static str) {
        let at = bounds(cx, id).unwrap_or_else(|| panic!("{id} is drawn"));
        cx.simulate_click(at.center(), Modifiers::none());
        cx.run_until_parked();
    }

    fn patches() -> Vec<PatchSummary> {
        vec![patch(1, "running"), patch(2, "running")]
    }

    #[gpui::test]
    fn the_toolbar_shows_the_open_patchs_repo_title_and_branch(cx: &mut TestAppContext) {
        let mut dir = patch(3, "running");
        dir.branch = String::new();
        let mut all = patches();
        all.push(dir);
        let (shell, _tell, cx) = open(cx, all);

        pick(&shell, cx, 1);

        assert!(bounds(cx, "toolbar-repo-patchbay").is_some());
        assert!(bounds(cx, "toolbar-title-patch-1").is_some());
        assert!(bounds(cx, "toolbar-branch-pb/1").is_some());
        assert_eq!(bounds(cx, "toolbar-app-name"), None);

        pick(&shell, cx, 2);

        assert!(bounds(cx, "toolbar-title-patch-2").is_some());
        assert!(bounds(cx, "toolbar-branch-pb/2").is_some());
        assert_eq!(bounds(cx, "toolbar-title-patch-1"), None);

        pick(&shell, cx, 3);

        assert!(bounds(cx, "toolbar-title-patch-3").is_some());
        assert_eq!(bounds(cx, "toolbar-branch"), None, "no branch, none shown");
    }

    #[gpui::test]
    fn with_no_patch_open_the_toolbar_shows_the_app_name(cx: &mut TestAppContext) {
        let (_shell, _tell, cx) = open(cx, patches());

        assert!(bounds(cx, "toolbar-app-name").is_some());
        assert_eq!(bounds(cx, "toolbar-title-patch-1"), None);
        assert_eq!(bounds(cx, "toolbar-branch"), None);
    }

    #[gpui::test]
    fn clicking_the_branch_copies_it(cx: &mut TestAppContext) {
        let (shell, _tell, cx) = open(cx, patches());
        pick(&shell, cx, 1);

        click(cx, "toolbar-branch");

        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("pb/1"));
        assert!(bounds(cx, "toolbar-copied").is_some());

        cx.executor().advance_clock(Duration::from_secs(3));

        assert_eq!(bounds(cx, "toolbar-copied"), None, "the note is short");
    }

    #[gpui::test]
    fn the_toolbar_asks_button_counts_open_asks_and_opens_the_queue(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open(cx, patches());
        cx.dispatch_action(crate::menus::ToggleRail);
        assert!(bounds(cx, "toolbar-asks").is_some());
        assert_eq!(bounds(cx, "toolbar-asks-count-0"), None, "no count of none");

        say(
            &tell,
            Heard::Asks(vec![ask(1, 1, "permission"), ask(2, 2, "permission")]),
            cx,
        );

        assert!(bounds(cx, "toolbar-asks-count-2").is_some());

        click(cx, "toolbar-asks");

        assert!(cx.update(|_, cx| shell.read(cx).layer.is_some()));
    }

    #[gpui::test]
    fn the_toolbar_asks_button_is_hidden_while_the_asks_widget_shows(cx: &mut TestAppContext) {
        let (_shell, _tell, cx) = open(cx, patches());
        assert!(bounds(cx, "widget-rail").is_some());
        assert_eq!(bounds(cx, "toolbar-asks"), None);

        cx.dispatch_action(crate::menus::ToggleRail);

        assert!(bounds(cx, "toolbar-asks").is_some());

        cx.dispatch_action(crate::menus::ToggleRail);

        assert_eq!(bounds(cx, "toolbar-asks"), None);
    }
}
