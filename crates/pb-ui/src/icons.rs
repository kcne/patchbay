//! The app's icons: the few gpui-component draws (a panel's ⋯, a menu's check
//! and submenu arrow), the toolbar's, the composer's and the patch tree's. Without them
//! the buttons are there but blank.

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

const ICONS: [(&str, &str); 19] = [
    ("icons/chevron-down.svg", svg!("m6 9 6 6 6-6")),
    (
        "icons/folder.svg",
        svg!(
            "M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.7-.9l-.8-1.2A2 2 0 0 0 7.9 \
             3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"
        ),
    ),
    (
        "icons/chat.svg",
        svg!("M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"),
    ),
    (
        "icons/workflow.svg",
        svg!("M3 3h7v7H3zM14 14h7v7h-7zM6.5 10v4a3 3 0 0 0 3 3H14"),
    ),
    (
        "icons/search.svg",
        svg!("M18 11a7 7 0 1 1-14 0 7 7 0 0 1 14 0zM20 20l-3.5-3.5"),
    ),
    ("icons/pin.svg", svg!("M12 17v5M8 3h8l-1 7 3 3v2H6v-2l3-3z")),
    (
        "icons/needs-you.svg",
        svg!("M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0zM12 8v4M12 16h.01"),
    ),
    ("icons/running.svg", svg!("M21 12a9 9 0 1 1-6.2-8.56")),
    (
        "icons/failed.svg",
        svg!("M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0zM15 9l-6 6M9 9l6 6"),
    ),
    (
        "icons/finished.svg",
        svg!("M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0zM8.5 12l2.5 2.5 4.5-5"),
    ),
    (
        "icons/waiting.svg",
        svg!("M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0zM12 7v5l3 2"),
    ),
    (
        "icons/paused.svg",
        svg!("M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0zM10 9v6M14 9v6"),
    ),
    (
        "icons/history.svg",
        svg!("M3 12a9 9 0 1 0 2.6-6.4L3 8M3 3v5h5M12 7v5l3 2"),
    ),
    (
        "icons/branch.svg",
        svg!(
            "M8.5 6a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0zM8.5 18a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 \
             5 0zM20.5 7a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0zM6 8.5v7M18 9.5c0 5-6 3.5-11 6"
        ),
    ),
    ("icons/ellipsis.svg", svg!("M5 12h.01M12 12h.01M19 12h.01")),
    ("icons/plus.svg", svg!("M12 5v14M5 12h14")),
    (
        "icons/shield.svg",
        svg!("M12 3l8 3v6c0 4.5-3.4 7.9-8 9.5-4.6-1.6-8-5-8-9.5V6z"),
    ),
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
