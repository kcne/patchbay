//! The component gallery: every ported component, side by side in both themes,
//! for comparison with the design previews (D30).

use gpui::{Context, IntoElement, Render, Window};

/// The components the gallery shows, by name; one entry each, in each theme.
pub const ENTRIES: [&str; 5] = ["Led", "Key", "GroupHead", "PatchRow", "TitleBar"];

/// The gallery view: one column per theme.
#[derive(Debug, Default)]
pub struct Gallery;

impl Render for Gallery {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        todo!();
        #[allow(unreachable_code)]
        gpui::div()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    /// gpui looks debug selectors up by `&'static str`.
    fn selector(name: String) -> &'static str {
        Box::leak(name.into_boxed_str())
    }

    fn open(cx: &mut TestAppContext) -> &mut VisualTestContext {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
        });
        let (_gallery, cx) = cx.add_window_view(|_, _| Gallery);
        cx.run_until_parked();
        cx
    }

    #[gpui::test]
    fn the_gallery_shows_every_component_in_both_themes(cx: &mut TestAppContext) {
        let cx = open(cx);
        for theme in ["Dark", "Light"] {
            assert!(
                cx.debug_bounds(selector(format!("gallery-{theme}"))).is_some(),
                "no {theme} column"
            );
            for entry in ENTRIES {
                assert!(
                    cx.debug_bounds(selector(format!("gallery-{theme}-{entry}"))).is_some(),
                    "no {entry} in the {theme} column"
                );
            }
        }
    }

    #[gpui::test]
    fn the_dark_column_sits_left_of_the_light_one(cx: &mut TestAppContext) {
        let cx = open(cx);
        let dark = cx.debug_bounds("gallery-Dark");
        let light = cx.debug_bounds("gallery-Light");
        let (Some(dark), Some(light)) = (dark, light) else {
            panic!("a theme column is missing");
        };
        assert!(dark.right() <= light.left());
        assert_eq!(dark.top(), light.top());
    }
}
