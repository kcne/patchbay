//! The macOS menu bar: every action the app has, disabled when it doesn't apply.

use gpui::{Menu, actions};

use crate::store::Store;

actions!(
    patchbay,
    [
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
        ResetLayout,
        ToggleRail
    ]
);

/// Which of the Patch menu's items apply to the open patch.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct MenuState {
    pub(crate) open: bool,
}

/// What applies to the store's picked patch.
pub(crate) fn menu_state(store: &Store) -> MenuState {
    todo!("{:?}", store.pick)
}

/// The whole menu bar for `state`.
pub(crate) fn menus(state: &MenuState) -> Vec<Menu> {
    todo!("{state:?}")
}
