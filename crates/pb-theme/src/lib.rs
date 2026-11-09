//! Design tokens as Rust consts and a gpui-component theme, generated from tokens.json.
//!
//! Views style only through this crate: `Theme` for colours, the `SPACE_*`,
//! `RADIUS_*`, `SIZE_*` and `OPACITY_*` consts for lengths, `TextStyle`s for type.
//! Edit `design/tokens.json` and run `just gen`; never edit `generated/`.

use gpui::{App, Global, Hsla, px};
use gpui_component::{Theme as ComponentTheme, ThemeMode};
use std::borrow::Cow;

mod colors;
mod generated;

pub use generated::*;

/// Which of the two themes is showing. The shell calls [`apply`] again when macOS
/// switches; this crate does not watch the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Appearance {
    Dark,
    Light,
}

impl Theme {
    pub fn for_appearance(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Dark => Self::dark(),
            Appearance::Light => Self::light(),
        }
    }
}

/// One layer of a CSS-style box shadow.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Hsla,
}

/// The terminal's palette: what the person's Ghostty would show.
#[derive(Debug, Clone, PartialEq)]
pub struct Terminal {
    pub ansi: [Hsla; 16],
    pub background: Hsla,
    pub foreground: Hsla,
    pub cursor: Hsla,
    pub cursor_text: Hsla,
    pub selection: Hsla,
    pub selection_fg: Hsla,
    /// The underline of a hovered link.
    pub link: Hsla,
}

/// The two font families of the design: system UI text and bundled mono.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Family {
    Sans,
    Mono,
}

/// A named text style from `tokens.json`. Sizes and heights are in px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    pub family: Family,
    pub size: f32,
    pub line_height: f32,
    pub weight: u16,
    pub letter_spacing_em: f32,
}

/// The bundled JetBrains Mono files (OFL-1.1): regular, medium and bold.
pub fn fonts() -> Vec<Cow<'static, [u8]>> {
    vec![
        Cow::Borrowed(include_bytes!("../fonts/JetBrainsMono-Regular.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../fonts/JetBrainsMono-Medium.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../fonts/JetBrainsMono-Bold.ttf").as_slice()),
    ]
}

/// Marks the bundled fonts as registered with this app's text system.
struct BundledFonts;

impl Global for BundledFonts {}

/// Registers [`fonts`] unless this app already has them; true when it did.
///
/// Each registration clears the text system's font cache and appends the faces
/// again, so an appearance switch must not repeat it.
fn register_fonts(cx: &mut App) -> bool {
    if cx.has_global::<BundledFonts>() {
        return false;
    }
    if let Err(error) = cx.text_system().add_fonts(fonts()) {
        tracing::warn!(%error, "could not register the bundled fonts");
    }
    cx.set_global(BundledFonts);
    true
}

/// Sets gpui-component's theme from the tokens of `appearance`; the first call
/// also registers [`fonts`].
///
/// Call it after `gpui_component::init`, which resets the theme to stock Light,
/// and again after any change to gpui-component's `ThemeRegistry`, whose observer
/// reloads the stock theme. Call it again when the appearance changes; every
/// window refreshes. Without `gpui_component::init` (tests, the gallery's
/// previews) it sets up the bare theme global itself.
pub fn apply(cx: &mut App, appearance: Appearance) {
    if !cx.has_global::<ComponentTheme>() {
        gpui_component::theme::init(cx);
    }
    register_fonts(cx);

    let (mode, terminal) = match appearance {
        Appearance::Dark => (ThemeMode::Dark, Terminal::dark()),
        Appearance::Light => (ThemeMode::Light, Terminal::light()),
    };
    let tokens = Theme::for_appearance(appearance);
    // `change` loads the stock theme of the mode; the update then replaces it.
    ComponentTheme::change(mode, None, cx);
    ComponentTheme::update(cx, |theme| {
        theme.colors = colors::theme_color(&tokens, &terminal);
        // GPUI's name for the system UI font: the `system-ui` of the sans stack.
        theme.font_family = ".SystemUIFont".into();
        theme.mono_font_family = FONT_STACK_MONO.first().copied().unwrap_or_default().into();
        theme.radius = px(RADIUS_1);
        theme.radius_lg = px(RADIUS_2);
        theme.shadow = false;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_bar_leaves_room_for_the_window_buttons() {
        // macOS draws three 12px buttons, 8px apart, from 20px in: about 72px.
        const { assert!(SIZE_TRAFFIC_LIGHTS >= 72.0) };
        const { assert!(SIZE_TRAFFIC_LIGHTS < SIZE_PATCH_LIST) };
    }

    #[test]
    fn both_themes_define_the_needs_you_tokens() {
        let (dark, light) = (Theme::dark(), Theme::light());

        assert_ne!(dark.needs_you, light.needs_you);
        assert_ne!(dark.needs_you_wash, light.needs_you_wash);
        assert!(dark.needs_you_wash.a > 0.0 && light.needs_you_wash.a > 0.0);
        assert!(dark.needs_you.a > 0.0 && light.needs_you.a > 0.0);
    }

    #[test]
    fn the_terminal_palette_has_sixteen_colours_per_theme() {
        for terminal in [Terminal::dark(), Terminal::light()] {
            assert_eq!(terminal.ansi.len(), 16);
            assert!(terminal.background != terminal.foreground);
            assert!(terminal.cursor.a > 0.0 && terminal.selection.a > 0.0);
        }
        assert_ne!(Terminal::dark().background, Terminal::light().background);
    }

    #[test]
    fn the_terminal_link_is_the_accent() {
        assert_eq!(Terminal::dark().link, Theme::dark().accent);
        assert_eq!(Terminal::light().link, Theme::light().accent);
    }

    #[test]
    fn the_terminal_line_height_is_in_pixels() {
        // tokens.json gives 1.35 × 13px; the generated value is the product.
        assert!((TERMINAL.line_height - 17.55).abs() < 0.001);
        assert!((TERMINAL.size - 13.0).abs() < f32::EPSILON);
    }

    #[test]
    fn the_terminal_strokes_and_fades_are_tokens() {
        const { assert!(SIZE_TERM_LINE > 0.0 && SIZE_TERM_LINE < SIZE_TERM_BAR) };
        const { assert!(SIZE_TERM_DASH > 0.0 && SIZE_TERM_DASH_GAP > 0.0) };
        const { assert!(SIZE_TERM_ADVANCE > 0.0 && SIZE_TERM_ADVANCE < TERMINAL.size) };
        const { assert!(OPACITY_TERM_FAINT > 0.0 && OPACITY_TERM_FAINT < 1.0) };
    }

    #[test]
    fn the_ask_card_code_box_is_shorter_than_the_card() {
        const { assert!(SIZE_CODE_BOX > 0.0 && SIZE_CODE_BOX < SIZE_ASK_CARD) };
    }

    #[test]
    fn jetbrains_mono_is_bundled() {
        let mut weights = Vec::new();

        for data in fonts() {
            let face = ttf_parser::Face::parse(&data, 0).unwrap();
            // Name id 16 is the family without the style ("JetBrains Mono"); id 1 may add it.
            let name = |id| {
                face.names()
                    .into_iter()
                    .find(|n| n.name_id == id)
                    .and_then(|n| n.to_string())
            };
            let family = name(ttf_parser::name_id::TYPOGRAPHIC_FAMILY)
                .or_else(|| name(ttf_parser::name_id::FAMILY));
            assert_eq!(family.as_deref(), Some("JetBrains Mono"));
            weights.push(face.weight().to_number());
        }

        weights.sort();
        assert_eq!(weights, [400, 500, 700]);
    }

    #[gpui::test]
    fn apply_after_gpui_component_init_survives_an_effect_flush(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(|cx| apply(cx, Appearance::Dark));

        cx.update(|cx| {
            let theme = cx.global::<ComponentTheme>();
            assert_eq!(theme.colors.background, Theme::dark().bg_ground);
            assert_eq!(theme.mono_font_family.as_ref(), FONT_STACK_MONO[0]);
        });
    }

    #[gpui::test]
    fn the_bundled_fonts_are_registered_once(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            apply(cx, Appearance::Dark);
            apply(cx, Appearance::Light);

            assert!(!register_fonts(cx));
        });
    }

    #[gpui::test]
    fn apply_sets_the_tokens_and_switches_with_the_appearance(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            apply(cx, Appearance::Dark);
            let dark = cx.global::<ComponentTheme>().clone();
            apply(cx, Appearance::Light);
            let light = cx.global::<ComponentTheme>().clone();

            assert_eq!(dark.colors.background, Theme::dark().bg_ground);
            assert_eq!(light.colors.background, Theme::light().bg_ground);
            assert_eq!(light.colors.warning, Theme::light().needs_you);
            assert_eq!(dark.mono_font_family.as_ref(), "JetBrains Mono");
            assert!(dark.is_dark() && !light.is_dark());
        });
    }
}
