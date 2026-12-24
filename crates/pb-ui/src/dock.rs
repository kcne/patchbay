//! The dock: each widget instance is a panel, moved, hidden and saved (D55).

use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use gpui::{Context, Window};
use pb_proto::PatchId;

use crate::layout::{Kind, Place, Scope, Widget};
use crate::shell::Shell;
use crate::store::Heard;

impl Shell {
    /// A shell whose layout lives at `path`, or in memory with no path.
    pub(crate) fn open_in(
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        heard: Receiver<Heard>,
        path: Option<PathBuf>,
    ) -> Self {
        todo!("{path:?}")
    }

    pub(crate) fn widgets(&self) -> &[Widget] {
        todo!()
    }

    /// The patch the instance `id` shows.
    pub(crate) fn widget_patch(&self, id: &str, cx: &gpui::App) -> Option<PatchId> {
        todo!("{id}")
    }

    pub(crate) fn move_widget(
        &mut self,
        id: &str,
        place: Place,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        todo!("{id} {place:?}")
    }

    /// The View menu's show/hide of a kind.
    pub(crate) fn toggle_kind(
        &mut self,
        kind: Kind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        todo!("{kind:?}")
    }

    /// Another instance of `kind`; its id.
    pub(crate) fn add_widget(
        &mut self,
        kind: Kind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> String {
        todo!("{kind:?}")
    }

    pub(crate) fn set_scope(&mut self, id: &str, scope: Scope, cx: &mut Context<'_, Self>) {
        todo!("{id} {scope:?}")
    }

    pub(crate) fn reset_layout(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        todo!()
    }

    /// Writes the layout out at once.
    pub(crate) fn save_now(&mut self, cx: &mut Context<'_, Self>) {
        todo!()
    }

    pub(crate) fn notice(&self) -> Option<&str> {
        todo!()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::mpsc;

    use gpui::{Bounds, Entity, Pixels, TestAppContext, VisualTestContext};
    use pb_proto::{Method, PatchSummary};

    use super::*;
    use crate::menus::{ContinuePatch, MenuState, menu_state, menus};
    use crate::store::tests::patch;

    type Cx<'a> = &'a mut VisualTestContext;

    fn open<'a>(
        cx: &'a mut TestAppContext,
        path: Option<&Path>,
        patches: Vec<PatchSummary>,
    ) -> (Entity<Shell>, Cx<'a>) {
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
        (shell, cx)
    }

    fn bounds(cx: Cx<'_>, id: &'static str) -> Option<Bounds<Pixels>> {
        cx.run_until_parked();
        cx.debug_bounds(id)
    }

    fn drawn(cx: Cx<'_>, id: &'static str) -> Bounds<Pixels> {
        bounds(cx, id).unwrap_or_else(|| panic!("{id} is drawn"))
    }

    fn assert_default(cx: Cx<'_>) {
        let list = drawn(cx, "widget-patches");
        let page = drawn(cx, "widget-patch-page");
        let rail = drawn(cx, "widget-rail");
        assert!(list.right() <= page.left(), "{list:?} {page:?}");
        assert!(page.right() <= rail.left(), "{page:?} {rail:?}");
    }

    fn do_in(
        shell: &Entity<Shell>,
        cx: Cx<'_>,
        act: impl FnOnce(&mut Shell, &mut Window, &mut Context<'_, Shell>),
    ) {
        cx.update(|window, cx| shell.update(cx, |shell, cx| act(shell, window, cx)));
        cx.run_until_parked();
    }

    fn saved(path: &Path) -> serde_json::Value {
        let text = std::fs::read_to_string(path).expect("a saved layout");
        serde_json::from_str(&text).expect("json")
    }

    fn saved_widget(path: &Path, id: &str) -> serde_json::Value {
        saved(path)["widgets"]
            .as_array()
            .and_then(|all| all.iter().find(|w| w["id"] == id))
            .cloned()
            .unwrap_or_else(|| panic!("no widget {id} in the file"))
    }

    fn folder() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("layout.json");
        (dir, path)
    }

    fn patches() -> Vec<PatchSummary> {
        vec![patch(1, "running"), patch(2, "running")]
    }

    fn pick(shell: &Entity<Shell>, cx: Cx<'_>, n: u8) {
        let id = patch(n, "running").id;
        do_in(shell, cx, |shell, _, cx| shell.pick(id, cx));
    }

    fn shown(shell: &Entity<Shell>, cx: Cx<'_>, id: &str) -> Option<PatchId> {
        cx.update(|_, cx| shell.read(cx).widget_patch(id, cx))
    }

    #[gpui::test]
    fn the_default_layout_puts_patches_left_the_patch_page_centre_and_the_rail_right(
        cx: &mut TestAppContext,
    ) {
        let (_shell, cx) = open(cx, None, patches());

        assert_default(cx);
    }

    #[gpui::test]
    fn a_moved_widget_comes_back_after_a_restart(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let (shell, first) = open(cx, Some(&path), patches());
        do_in(&shell, first, |shell, window, cx| {
            shell.move_widget("patches", Place::Bottom, window, cx);
            shell.save_now(cx);
        });

        let (_shell, cx) = open(cx, Some(&path), patches());

        let list = drawn(cx, "widget-patches");
        let page = drawn(cx, "widget-patch-page");
        assert!(page.bottom() <= list.top(), "{page:?} {list:?}");
        assert_eq!(saved_widget(&path, "patches")["place"], "bottom");
    }

    #[gpui::test]
    fn the_patch_page_can_be_docked_like_any_widget(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());

        do_in(&shell, cx, |shell, window, cx| {
            shell.move_widget("patch-page", Place::Right, window, cx);
        });

        let page = drawn(cx, "widget-patch-page");
        let rail = drawn(cx, "widget-rail");
        let list = drawn(cx, "widget-patches");
        assert!(rail.right() <= page.left(), "{rail:?} {page:?}");
        assert!(list.right() <= rail.left(), "{list:?} {rail:?}");
    }

    #[gpui::test]
    fn hiding_a_widget_from_the_view_menu_hides_it_and_saves(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let (shell, cx) = open(cx, Some(&path), patches());

        cx.dispatch_action(crate::menus::ToggleRail);

        assert_eq!(bounds(cx, "widget-rail"), None);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        assert_eq!(saved_widget(&path, "rail")["hidden"], true);
        cx.dispatch_action(crate::menus::ToggleRail);
        assert!(drawn(cx, "widget-rail").left() >= drawn(cx, "widget-patch-page").right());
        assert!(cx.update(|_, cx| shell.read(cx).widgets().iter().all(|w| !w.hidden)));
    }

    #[gpui::test]
    fn reset_layout_restores_the_default(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let (shell, cx) = open(cx, Some(&path), patches());
        do_in(&shell, cx, |shell, window, cx| {
            shell.move_widget("patches", Place::Right, window, cx);
            shell.toggle_kind(Kind::Rail, window, cx);
            shell.add_widget(Kind::Patches, window, cx);
        });

        cx.dispatch_action(crate::menus::ResetLayout);

        assert_default(cx);
        assert_eq!(bounds(cx, "widget-patches-2"), None);
        do_in(&shell, cx, |shell, _, cx| shell.save_now(cx));
        assert_eq!(saved(&path)["widgets"].as_array().map(Vec::len), Some(3));
    }

    #[gpui::test]
    fn an_unreadable_layout_starts_the_default_keeps_a_backup_and_says_so(cx: &mut TestAppContext) {
        let (dir, path) = folder();
        std::fs::write(&path, "{nope").expect("write");

        let (shell, cx) = open(cx, Some(&path), patches());

        assert_default(cx);
        let kept = std::fs::read_to_string(dir.path().join("layout.json.bak")).expect("a backup");
        assert_eq!(kept, "{nope");
        let notice = cx.update(|_, cx| shell.read(cx).notice().map(str::to_string));
        assert_eq!(
            notice.as_deref(),
            Some("Your layout couldn't be read; reset to default")
        );
        drawn(cx, "notice");
    }

    #[gpui::test]
    fn a_widget_the_saved_layout_doesnt_know_opens_in_its_default_place(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let mut older = crate::layout::default_layout();
        older.widgets.retain(|widget| widget.kind != Kind::Rail);
        crate::layout::write(&path, &older).expect("write");
        let mut file = saved(&path);
        file["kinds"] = serde_json::json!(["patches", "patch-page"]);
        std::fs::write(&path, file.to_string()).expect("write");

        let (shell, cx) = open(cx, Some(&path), patches());

        assert_default(cx);
        assert_eq!(cx.update(|_, cx| shell.read(cx).notice().is_none()), true);
    }

    #[gpui::test]
    fn a_second_instance_of_a_widget_keeps_its_own_settings(cx: &mut TestAppContext) {
        let (_dir, path) = folder();
        let (shell, cx) = open(cx, Some(&path), patches());
        let scope = Scope::All {
            repo: Some("/repos/one".into()),
        };

        do_in(&shell, cx, |shell, window, cx| {
            let id = shell.add_widget(Kind::Patches, window, cx);
            shell.set_scope(&id, scope.clone(), cx);
            shell.save_now(cx);
        });

        let (again, cx) = open(cx, Some(&path), patches());
        let scopes = cx.update(|_, cx| {
            let widgets = again.read(cx).widgets();
            widgets
                .iter()
                .filter(|w| w.kind == Kind::Patches)
                .map(|w| (w.id.clone(), w.scope.clone()))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            scopes,
            [
                ("patches".to_string(), Scope::All { repo: None }),
                ("patches-2".to_string(), scope),
            ]
        );
        drawn(cx, "widget-patches-2");
    }

    #[gpui::test]
    fn a_widget_scoped_to_the_selected_patch_follows_the_selection(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());

        pick(&shell, cx, 1);
        assert_eq!(shown(&shell, cx, "rail"), Some(patch(1, "running").id));
        pick(&shell, cx, 2);

        assert_eq!(shown(&shell, cx, "rail"), Some(patch(2, "running").id));
        assert_eq!(
            shown(&shell, cx, "patch-page"),
            Some(patch(2, "running").id)
        );
    }

    #[gpui::test]
    fn a_widget_pinned_to_a_patch_keeps_it_when_the_selection_moves(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        let one = patch(1, "running").id;
        pick(&shell, cx, 1);
        do_in(&shell, cx, |shell, _, cx| {
            shell.set_scope("rail", Scope::Pinned { patch: one }, cx);
        });

        pick(&shell, cx, 2);

        assert_eq!(shown(&shell, cx, "rail"), Some(one));
        let facts = cx.update(|_, cx| {
            let rail = shell.read(cx).rail.clone();
            rail.read(cx).patch_facts(cx)
        });
        assert_eq!(facts.map(|facts| facts.branch), Some("pb/1".to_string()));
        assert_eq!(
            shown(&shell, cx, "patch-page"),
            Some(patch(2, "running").id)
        );
    }

    #[gpui::test]
    fn a_patch_menu_item_is_disabled_without_an_open_patch(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, patches());
        let names = [
            "Continue",
            "Follow up…",
            "Pause",
            "Resume",
            "Interrupt",
            "Rerun…",
            "Go to step…",
            "Close…",
            "Copy branch",
            "Copy path",
        ];
        let disabled = |state: &MenuState| {
            let menus = menus(state);
            let menu = menus
                .into_iter()
                .find(|m| m.name == "Patch")
                .expect("Patch");
            menu.items
                .into_iter()
                .filter_map(|item| match item {
                    gpui::MenuItem::Action { name, disabled, .. } => {
                        Some((name.to_string(), disabled))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let state = cx.update(|_, cx| menu_state(shell.read(cx).store.read(cx)));

        let expected: Vec<_> = names.iter().map(|n| (n.to_string(), true)).collect();
        assert_eq!(disabled(&state), expected);
        pick(&shell, cx, 1);
        let state = cx.update(|_, cx| menu_state(shell.read(cx).store.read(cx)));
        let enabled: Vec<_> = disabled(&state)
            .into_iter()
            .filter(|(_, off)| !off)
            .map(|(name, _)| name)
            .collect();
        assert_eq!(enabled, ["Pause", "Close…", "Copy branch", "Copy path"]);
    }

    #[gpui::test]
    fn the_patch_menu_continue_sends_patch_continue(cx: &mut TestAppContext) {
        let (shell, cx) = open(cx, None, vec![patch(1, "finished")]);
        let (commands, sent) = mpsc::channel();
        do_in(&shell, cx, |shell, _, _| shell.commands = Some(commands));
        pick(&shell, cx, 1);

        cx.dispatch_action(ContinuePatch);
        cx.run_until_parked();

        let sent: Vec<Method> = sent.try_iter().collect();
        let [Method::PatchContinue(params)] = sent.as_slice() else {
            panic!("one patch.continue: {sent:?}");
        };
        assert_eq!(params.patch, patch(1, "finished").id);
        assert!(!params.text.is_empty());
    }
}
