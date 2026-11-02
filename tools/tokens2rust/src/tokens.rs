//! Parsing `tokens.json` into plain values. Every error names the token.

use anyhow::Result;

/// A colour as written in `tokens.json`: 8-bit channels and an alpha in 0..=1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: f32,
}

/// One shadow layer of a CSS `box-shadow`.
#[derive(Debug, Clone, PartialEq)]
pub struct Shadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Sans,
    Mono,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    pub name: String,
    pub family: Family,
    pub size: f32,
    /// In px; a unitless `lineHeight` is multiplied by the size.
    pub line_height: f32,
    pub weight: u16,
    pub letter_spacing_em: f32,
}

/// A colour token with both themes resolved (no aliases left).
#[derive(Debug, Clone, PartialEq)]
pub struct ColorToken {
    pub name: String,
    pub dark: Color,
    pub light: Color,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tokens {
    pub colors: Vec<ColorToken>,
    pub spacing: Vec<(String, f32)>,
    pub radius: Vec<(String, f32)>,
    pub size: Vec<(String, f32)>,
    pub opacity: Vec<(String, f32)>,
    /// `(token name, dark layers, light layers)`.
    pub shadows: Vec<(String, Vec<Shadow>, Vec<Shadow>)>,
    pub text_styles: Vec<TextStyle>,
    pub sans: Vec<String>,
    pub mono: Vec<String>,
}

pub fn parse_color(_token: &str, _text: &str) -> Result<Color> {
    todo!()
}

pub fn parse_shadows(_token: &str, _text: &str) -> Result<Vec<Shadow>> {
    todo!()
}

pub fn parse_font_stack(_text: &str) -> Vec<String> {
    todo!()
}

pub fn parse_tokens(_json: &str) -> Result<Tokens> {
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color(r: u8, g: u8, b: u8, a: f32) -> Color {
        Color { r, g, b, a }
    }

    #[test]
    fn hex_and_rgba_colours_parse() {
        assert_eq!(
            parse_color("t", "#1e1e2e").unwrap(),
            color(0x1e, 0x1e, 0x2e, 1.0)
        );
        assert_eq!(parse_color("t", "#fff").unwrap(), color(255, 255, 255, 1.0));
        assert_eq!(
            parse_color("t", "#11111b80").unwrap(),
            color(0x11, 0x11, 0x1b, 128.0 / 255.0)
        );
        assert_eq!(
            parse_color("t", "rgba(17,17,27,0.6)").unwrap(),
            color(17, 17, 27, 0.6)
        );
    }

    fn fixture(color_tokens: &str) -> String {
        format!(
            r#"{{"color":{{"tokens":[{color_tokens}]}},"spacing":{{"tokens":[]}},"radius":{{"tokens":[]}},
"size":{{"tokens":[]}},"opacity":{{"tokens":[]}},"shadow":{{"tokens":[]}},
"type":{{"families":{{"sans":"system-ui","mono":"\"JetBrains Mono\", monospace"}},"groups":[]}}}}"#
        )
    }

    const GROUND: &str = r##"{"name":"bg-ground","value":{"dark":"#1e1e2e","light":"#eff1f5"}}"##;

    #[test]
    fn an_alias_resolves_to_its_target() {
        let json = fixture(&format!(
            r##"{GROUND},{{"name":"x","value":{{"dark":"{{bg-ground}}","light":"{{bg-ground}}"}}}},
{{"name":"y","value":{{"alias":"x"}}}}"##
        ));

        let tokens = parse_tokens(&json).unwrap();

        let by_name = |n: &str| tokens.colors.iter().find(|c| c.name == n).unwrap().clone();
        assert_eq!(by_name("x").dark, color(0x1e, 0x1e, 0x2e, 1.0));
        assert_eq!(by_name("x").light, color(0xef, 0xf1, 0xf5, 1.0));
        assert_eq!(
            by_name("y"),
            ColorToken {
                name: "y".into(),
                ..by_name("x")
            }
        );
    }

    #[test]
    fn an_unknown_alias_names_the_token() {
        let json = fixture(r#"{"name":"x","value":{"dark":"{nope}","light":"{nope}"}}"#);

        let error = format!("{:#}", parse_tokens(&json).unwrap_err());

        assert!(error.contains('x') && error.contains("nope"), "{error}");
    }

    #[test]
    fn a_malformed_colour_names_the_token() {
        for bad in ["#12", "rgba(1,2)"] {
            let json = fixture(&format!(
                r##"{{"name":"bad-one","value":{{"dark":"{bad}","light":"#fff"}}}}"##
            ));

            let error = format!("{:#}", parse_tokens(&json).unwrap_err());

            assert!(error.contains("bad-one"), "{bad}: {error}");
        }
    }

    #[test]
    fn a_token_missing_in_one_theme_fails_with_its_name() {
        let json = fixture(r##"{"name":"lonely","value":{"dark":"#fff"}}"##);

        let error = format!("{:#}", parse_tokens(&json).unwrap_err());

        assert!(
            error.contains("lonely") && error.contains("light"),
            "{error}"
        );
    }

    #[test]
    fn a_multi_shadow_with_a_ring_parses() {
        let shadows =
            parse_shadows("s", "0 12px 32px rgba(17,17,27,0.6), 0 0 0 1px #45475a").unwrap();

        assert_eq!(shadows.len(), 2);
        assert_eq!(
            (shadows[0].x, shadows[0].y, shadows[0].blur),
            (0.0, 12.0, 32.0)
        );
        assert_eq!(shadows[0].color, color(17, 17, 27, 0.6));
        let ring = &shadows[1];
        assert_eq!(
            (ring.x, ring.y, ring.blur, ring.spread),
            (0.0, 0.0, 0.0, 1.0)
        );
        assert_eq!(ring.color, color(0x45, 0x47, 0x5a, 1.0));
    }

    #[test]
    fn a_font_family_stack_keeps_its_order() {
        let stack =
            parse_font_stack(r#""JetBrains Mono", ui-monospace, "SF Mono", Menlo, monospace"#);

        assert_eq!(
            stack,
            [
                "JetBrains Mono",
                "ui-monospace",
                "SF Mono",
                "Menlo",
                "monospace"
            ]
        );
    }

    #[test]
    fn every_text_style_uses_sans_or_mono() {
        let json = std::fs::read_to_string(crate::repo_file("design/tokens.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();

        for group in value["type"]["groups"].as_array().unwrap() {
            let family = group["family"].as_str().unwrap();
            assert!(family == "sans" || family == "mono", "{group}");
        }
        assert!(!parse_tokens(&json).unwrap().text_styles.is_empty());
    }
}
