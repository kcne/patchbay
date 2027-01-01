//! macOS's Reduce Motion: GPUI's animations stand still when it is on.

use gpui::{Context, Window};

/// Applies what `reads` says now, and again each time `window` is activated:
/// the person changes the setting in another app.
#[expect(dead_code, reason = "the shell follows it next")]
pub(crate) fn follow<T: 'static>(
    _window: &mut Window,
    _cx: &mut Context<'_, T>,
    _reads: impl Fn() -> bool + 'static,
) {
    todo!()
}
