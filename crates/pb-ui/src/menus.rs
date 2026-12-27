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
        AddPatches,
        AddPatchPage,
        AddRail,
        ResetLayout,
        ThemeDark,
        ThemeLight,
        ThemeSystem,
        MinimizeWindow,
        ZoomWindow,
        ReportIssue,
        OpenInGhostty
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
        Menu::new("File").items([when(
            state.close,
            MenuItem::action("Close patch…", ClosePatch),
        )]),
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
            MenuItem::submenu(Menu::new("Add widget…").items([
                MenuItem::action(Kind::Patches.title(), AddPatches),
                MenuItem::action(Kind::PatchPage.title(), AddPatchPage),
                MenuItem::action(Kind::Rail.title(), AddRail),
            ])),
            MenuItem::separator(),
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
        Menu::new("Window").items([
            MenuItem::action("Minimize", MinimizeWindow),
            MenuItem::action("Zoom", ZoomWindow),
        ]),
        Menu::new("Help").items([MenuItem::action("Report an issue", ReportIssue)]),
    ]
}
