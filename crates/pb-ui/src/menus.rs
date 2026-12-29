//! The macOS menu bar: every action the app has, disabled when it doesn't apply.

use gpui::{Menu, MenuItem, OsAction, actions};
use gpui_component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use pb_proto::{AskKind, PatchStatus, RunState};
use pb_theme::Appearance;

use crate::layout::Kind;
use crate::store::Store;

actions!(
    patchbay,
    [
        About,
        Quit,
        NewPatch,
        ContinuePatch,
        FollowUpPatch,
        PausePatch,
        ResumePatch,
        InterruptPatch,
        RerunPatch,
        GoToStepPatch,
        ClosePatch,
        CopyBranch,
        CopyPath,
        TogglePatches,
        TogglePatchPage,
        ToggleRail,
        ToggleHandoffs,
        AddPatches,
        AddPatchPage,
        AddRail,
        AddHandoffs,
        ResetLayout,
        ThemeDark,
        ThemeLight,
        ThemeSystem,
        MinimizeWindow,
        ZoomWindow,
        ReportIssue,
        NewShell,
        OpenInGhostty,
        SearchPatches,
        CloseTab,
        PreviousTab,
        NextTab,
        Tab1,
        Tab2,
        Tab3,
        Tab4,
        Tab5,
        Tab6,
        Tab7,
        Tab8,
        Tab9
    ]
);

/// What the menu bar shows: which items apply, and what is ticked.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct MenuState {
    /// A patch is open.
    pub(crate) open: bool,
    /// Continue and Follow up: the phase ended, with or without an ask.
    pub(crate) proceed: bool,
    pub(crate) pause: bool,
    pub(crate) resume: bool,
    pub(crate) interrupt: bool,
    pub(crate) rerun: bool,
    pub(crate) go_to_step: bool,
    pub(crate) close: bool,
    /// The open patch still has a workdir for Ghostty.
    pub(crate) ghostty: bool,
    /// A shell tab can be opened on the open patch.
    pub(crate) new_shell: bool,
    /// The selected tab is one that closes.
    pub(crate) close_tab: bool,
    /// How many tabs the patch page has.
    pub(crate) tabs: usize,
    /// The kinds with an instance showing.
    pub(crate) shown: Vec<Kind>,
    /// The theme picked; `None` follows macOS.
    pub(crate) theme: Option<Appearance>,
}

/// What applies to the store's picked patch.
pub(crate) fn menu_state(store: &Store) -> MenuState {
    let Some(patch) = store
        .pick
        .and_then(|pick| store.patches.iter().find(|patch| patch.id == pick))
    else {
        return MenuState::default();
    };
    let next = store
        .queue(Some(patch.id))
        .into_iter()
        .find(|ask| ask.kind == AskKind::Next);
    let status = patch.status;
    let closed = status == PatchStatus::Closed;
    let paused = status == PatchStatus::Paused;
    MenuState {
        open: true,
        ghostty: !closed,
        proceed: !paused && !closed && (status == PatchStatus::Finished || next.is_some()),
        pause: !paused && !closed,
        resume: paused || patch.stuck.is_some(),
        interrupt: patch.run_state == Some(RunState::Live),
        rerun: next.is_some(),
        go_to_step: next.is_some_and(|ask| !ask.steps.is_empty()),
        close: !closed,
        ..MenuState::default()
    }
}

/// The whole menu bar for `state`.
pub(crate) fn menus(state: &MenuState) -> Vec<Menu> {
    let when = |applies: bool, item: MenuItem| item.disabled(!applies);
    let shown = |kind: Kind| state.shown.contains(&kind);
    let theme = |picked: Option<Appearance>, item: MenuItem| item.checked(state.theme == picked);
    vec![
        Menu::new("Patchbay").items([
            MenuItem::action("About Patchbay", About),
            MenuItem::separator(),
            MenuItem::action("Quit Patchbay", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New patch", NewPatch),
            when(state.close, MenuItem::action("Close patch…", ClosePatch)),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::os_action("Select all", SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("View").items([
            MenuItem::action(Kind::Patches.title(), TogglePatches).checked(shown(Kind::Patches)),
            MenuItem::action(Kind::PatchPage.title(), TogglePatchPage)
                .checked(shown(Kind::PatchPage)),
            MenuItem::action(Kind::Rail.title(), ToggleRail).checked(shown(Kind::Rail)),
            MenuItem::action(Kind::Handoffs.title(), ToggleHandoffs).checked(shown(Kind::Handoffs)),
            MenuItem::submenu(Menu::new("Add widget…").items([
                MenuItem::action(Kind::Patches.title(), AddPatches),
                MenuItem::action(Kind::PatchPage.title(), AddPatchPage),
                MenuItem::action(Kind::Rail.title(), AddRail),
                MenuItem::action(Kind::Handoffs.title(), AddHandoffs),
            ])),
            MenuItem::separator(),
            MenuItem::action("Search patches…", SearchPatches),
            MenuItem::action("Reset layout", ResetLayout),
            MenuItem::submenu(Menu::new("Theme").items([
                theme(Some(Appearance::Dark), MenuItem::action("Dark", ThemeDark)),
                theme(
                    Some(Appearance::Light),
                    MenuItem::action("Light", ThemeLight),
                ),
                theme(None, MenuItem::action("System", ThemeSystem)),
            ])),
        ]),
        Menu::new("Patch").items([
            when(state.proceed, MenuItem::action("Continue", ContinuePatch)),
            when(state.proceed, MenuItem::action("Follow up…", FollowUpPatch)),
            MenuItem::separator(),
            when(state.pause, MenuItem::action("Pause", PausePatch)),
            when(state.resume, MenuItem::action("Resume", ResumePatch)),
            when(
                state.interrupt,
                MenuItem::action("Interrupt", InterruptPatch),
            ),
            MenuItem::separator(),
            when(state.rerun, MenuItem::action("Rerun…", RerunPatch)),
            when(
                state.go_to_step,
                MenuItem::action("Go to step…", GoToStepPatch),
            ),
            when(state.close, MenuItem::action("Close…", ClosePatch)),
            MenuItem::separator(),
            when(state.open, MenuItem::action("Copy branch", CopyBranch)),
            when(state.open, MenuItem::action("Copy path", CopyPath)),
        ]),
        Menu::new("Terminal").items(terminal_items(state)),
        Menu::new("Window").items([
            MenuItem::action("Minimize", MinimizeWindow),
            MenuItem::action("Zoom", ZoomWindow),
        ]),
        Menu::new("Help").items([MenuItem::action("Report an issue", ReportIssue)]),
    ]
}

/// The tab bar's actions.
fn terminal_items(state: &MenuState) -> Vec<MenuItem> {
    let when = |applies: bool, item: MenuItem| item.disabled(!applies);
    let tab = |at: usize, item: MenuItem| item.disabled(state.tabs < at);
    vec![
        when(state.new_shell, MenuItem::action("New shell", NewShell)),
        when(
            state.ghostty,
            MenuItem::action("Open in Ghostty", OpenInGhostty),
        ),
        when(state.close_tab, MenuItem::action("Close tab", CloseTab)),
        MenuItem::separator(),
        when(
            state.tabs > 1,
            MenuItem::action("Previous tab", PreviousTab),
        ),
        when(state.tabs > 1, MenuItem::action("Next tab", NextTab)),
        MenuItem::submenu(Menu::new("Go to tab").items([
            tab(1, MenuItem::action("Tab 1", Tab1)),
            tab(2, MenuItem::action("Tab 2", Tab2)),
            tab(3, MenuItem::action("Tab 3", Tab3)),
            tab(4, MenuItem::action("Tab 4", Tab4)),
            tab(5, MenuItem::action("Tab 5", Tab5)),
            tab(6, MenuItem::action("Tab 6", Tab6)),
            tab(7, MenuItem::action("Tab 7", Tab7)),
            tab(8, MenuItem::action("Tab 8", Tab8)),
            tab(9, MenuItem::action("Tab 9", Tab9)),
        ])),
    ]
}
