//! The tokens in force: which theme is showing, read by every component.

use gpui::{App, Div, Global, Styled, WindowAppearance, px};
use pb_theme::{Appearance, FONT_STACK_MONO, FONT_STACK_SANS, Family, TextStyle, Theme};

/// The current theme's tokens, kept next to gpui-component's theme.
struct Skin {
    appearance: Appearance,
    theme: Theme,
}

impl Global for Skin {}

/// Maps macOS's appearance onto the two themes.
pub fn appearance_of(window: WindowAppearance) -> Appearance {
    match window {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => Appearance::Dark,
        _ => Appearance::Light,
    }
}

/// Applies `appearance` to gpui-component and to our own tokens.
pub fn set(cx: &mut App, appearance: Appearance) {
    pb_theme::apply(cx, appearance);
    cx.set_global(Skin {
        appearance,
        theme: Theme::for_appearance(appearance),
    });
}

/// The tokens of the theme showing now (dark until `set` runs).
pub fn tokens(cx: &App) -> Theme {
    cx.try_global::<Skin>()
        .map_or_else(Theme::dark, |skin| skin.theme.clone())
}

/// The appearance the app is painted in, which View → Theme can part from macOS's.
pub(crate) fn appearance(cx: &App) -> Appearance {
    cx.try_global::<Skin>()
        .map_or(Appearance::Dark, |skin| skin.appearance)
}

/// The family gpui knows for a font stack token: its first entry, with the
/// CSS system-font keywords as gpui's name for the system font.
fn family_of(stack: &[&'static str]) -> &'static str {
    match stack.first().copied() {
        Some("system-ui" | "-apple-system") => ".SystemUIFont",
        Some(family) => family,
        None => ".SystemUIFont",
    }
}

/// A named text style as styling on an element.
pub fn typeset(element: Div, style: TextStyle) -> Div {
    let family = match style.family {
        Family::Mono => family_of(FONT_STACK_MONO),
        _ => family_of(FONT_STACK_SANS),
    };
    element
        .font_family(family)
        .text_size(px(style.size))
        .line_height(px(style.line_height))
        .font_weight(gpui::FontWeight(f32::from(style.weight)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_takes_its_family_from_the_font_stack_tokens() {
        assert_eq!(family_of(FONT_STACK_SANS), ".SystemUIFont");
        assert_eq!(family_of(FONT_STACK_MONO), FONT_STACK_MONO[0]);
    }
}
