//! Design tokens as Rust consts and a gpui-component theme, generated from tokens.json.
//!
//! Views style only through this crate: `Theme` for colours, the `SPACE_*`,
//! `RADIUS_*`, `SIZE_*` and `OPACITY_*` consts for lengths, `TextStyle`s for type.
//! Edit `design/tokens.json` and run `just gen`; never edit `generated/`.

use gpui::{App, Hsla};
use std::borrow::Cow;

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
    todo!()
}

/// Sets gpui-component's theme from the tokens of `appearance` and registers [`fonts`].
pub fn apply(_cx: &mut App, _appearance: Appearance) {
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn jetbrains_mono_is_bundled() {
        let mut weights = Vec::new();

        for data in fonts() {
            let face = ttf_parser::Face::parse(&data, 0).unwrap();
            let family = face
                .names()
                .into_iter()
                .find(|n| {
                    n.name_id == ttf_parser::name_id::TYPOGRAPHIC_FAMILY
                        || n.name_id == ttf_parser::name_id::FAMILY
                })
                .and_then(|n| n.to_string());
            assert_eq!(family.as_deref(), Some("JetBrains Mono"));
            weights.push(face.weight().to_number());
        }

        weights.sort();
        assert_eq!(weights, [400, 500, 700]);
    }
}
