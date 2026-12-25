//! The few icons gpui-component draws that the app needs: a panel's ⋯, a menu's
//! check and submenu arrow; and the toolbar's branch. Without them the buttons are there but blank.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

/// The line of an SVG, tinted by the element that draws it.
macro_rules! svg {
    ($path:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" "#,
            r#"stroke="currentColor" stroke-width="2" stroke-linecap="round" "#,
            r#"stroke-linejoin="round"><path d=""#,
            $path,
            r#""/></svg>"#
        )
    };
}

const ICONS: [(&str, &str); 4] = [
    (
        "icons/branch.svg",
        svg!(
            "M8.5 6a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0zM8.5 18a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 \
             5 0zM20.5 7a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0zM6 8.5v7M18 9.5c0 5-6 3.5-11 6"
        ),
    ),
    ("icons/ellipsis.svg", svg!("M5 12h.01M12 12h.01M19 12h.01")),
    ("icons/check.svg", svg!("M20 6 9 17l-5-5")),
    ("icons/chevron-right.svg", svg!("m9 18 6-6-6-6")),
];

/// The app's assets.
pub struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, svg)| Cow::Borrowed(svg.as_bytes())))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}
