//! macOS's Reduce Motion: GPUI's animations stand still when it is on.

use gpui::{Context, Window};

/// Applies what `reads` says now, and again each time `window` is activated:
/// the person changes the setting in another app.
pub(crate) fn follow<T: 'static>(
    window: &mut Window,
    cx: &mut Context<'_, T>,
    reads: impl Fn() -> bool + 'static,
) {
    cx.set_reduce_motion(reads());
    cx.observe_window_activation(window, move |_, window, cx| {
        if window.is_window_active() {
            cx.set_reduce_motion(reads());
        }
    })
    .detach();
}

/// Whether System Settings → Accessibility → Display asks for less motion.
#[cfg(target_os = "macos")]
pub(crate) fn system() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn system() -> bool {
    false
}
