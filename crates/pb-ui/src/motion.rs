//! macOS's Reduce Motion: GPUI's animations stand still when it is on.

/// Whether System Settings → Accessibility → Display asks for less motion.
#[cfg(target_os = "macos")]
pub(crate) fn system() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn system() -> bool {
    false
}
