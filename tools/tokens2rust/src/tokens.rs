//! Parsing `tokens.json` into plain values. Every error names the token.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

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
    /// When to use it; emitted as the const's rustdoc.
    pub usage: String,
}

/// A colour token with both themes resolved (no aliases left).
#[derive(Debug, Clone, PartialEq)]
pub struct ColorToken {
    pub name: String,
    pub dark: Color,
    pub light: Color,
    pub usage: String,
}

/// A length or number token: spacing, radius, size or opacity.
#[derive(Debug, Clone, PartialEq)]
pub struct Length {
    pub name: String,
    pub value: f32,
    pub usage: String,
}

/// A shadow token: its layers in each theme.
#[derive(Debug, Clone, PartialEq)]
pub struct ShadowToken {
    pub name: String,
    pub dark: Vec<Shadow>,
    pub light: Vec<Shadow>,
    pub usage: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tokens {
    pub colors: Vec<ColorToken>,
    pub spacing: Vec<Length>,
    pub radius: Vec<Length>,
    pub size: Vec<Length>,
    pub opacity: Vec<Length>,
    pub shadows: Vec<ShadowToken>,
    pub text_styles: Vec<TextStyle>,
    pub sans: Vec<String>,
    pub mono: Vec<String>,
}

/// `#rgb`, `#rrggbb`, `#rrggbbaa` or `rgba(r,g,b,a)`.
pub(crate) fn parse_color(token: &str, text: &str) -> Result<Color> {
    let text = text.trim();
    let bad = || {
        anyhow!(
            "token `{token}`: `{text}` is not a colour (#rgb, #rrggbb, #rrggbbaa or rgba(r,g,b,a))"
        )
    };
    if let Some(hex) = text.strip_prefix('#') {
        let digits: Vec<u8> = hex
            .chars()
            .map(|c| c.to_digit(16).map(|d| d as u8))
            .collect::<Option<_>>()
            .ok_or_else(bad)?;
        let pair = |i: usize| digits[i] * 16 + digits[i + 1];
        return match digits.len() {
            3 => Ok(Color {
                r: digits[0] * 17,
                g: digits[1] * 17,
                b: digits[2] * 17,
                a: 1.0,
            }),
            6 => Ok(Color {
                r: pair(0),
                g: pair(2),
                b: pair(4),
                a: 1.0,
            }),
            8 => Ok(Color {
                r: pair(0),
                g: pair(2),
                b: pair(4),
                a: f32::from(pair(6)) / 255.0,
            }),
            _ => Err(bad()),
        };
    }
    let inner = text
        .strip_prefix("rgba(")
        .and_then(|rest| rest.strip_suffix(')'))
        .ok_or_else(bad)?;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    let [r, g, b, a] = parts[..] else {
        return Err(bad());
    };
    let a: f32 = a.parse().map_err(|_| bad())?;
    // `parse` takes `nan` and `inf` too; the range check rules them out.
    if !(0.0..=1.0).contains(&a) {
        return Err(bad());
    }
    Ok(Color {
        r: r.parse().map_err(|_| bad())?,
        g: g.parse().map_err(|_| bad())?,
        b: b.parse().map_err(|_| bad())?,
        a,
    })
}

/// Splits on `sep` outside parentheses and double quotes.
fn split_outside(text: &str, sep: char) -> Vec<String> {
    let (mut parts, mut current) = (Vec::new(), String::new());
    let (mut depth, mut quoted) = (0, false);
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            _ => {}
        }
        if c == sep && depth == 0 && !quoted {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    parts.push(current);
    parts
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

fn parse_px(token: &str, text: &str) -> Result<f32> {
    let number = text.trim().strip_suffix("px").unwrap_or(text.trim());
    number
        .parse()
        .map_err(|_| anyhow!("token `{token}`: `{text}` is not a length in px"))
}

/// A CSS `box-shadow`: layers `x y blur [spread] colour`, separated by commas.
pub(crate) fn parse_shadows(token: &str, text: &str) -> Result<Vec<Shadow>> {
    split_outside(text, ',')
        .iter()
        .map(|layer| {
            let words = split_outside(layer, ' ');
            let (lengths, color) = match words.split_last() {
                Some((color, lengths)) if (3..=4).contains(&lengths.len()) => (lengths, color),
                _ => bail!("token `{token}`: `{layer}` is not `x y blur [spread] colour`"),
            };
            let n = lengths
                .iter()
                .map(|l| parse_px(token, l))
                .collect::<Result<Vec<_>>>()?;
            Ok(Shadow {
                x: n[0],
                y: n[1],
                blur: n[2],
                spread: n.get(3).copied().unwrap_or(0.0),
                color: parse_color(token, color)?,
            })
        })
        .collect()
}

/// A CSS `font-family` list; quotes are stripped, the order kept.
pub(crate) fn parse_font_stack(text: &str) -> Vec<String> {
    split_outside(text, ',')
        .into_iter()
        .map(|name| name.trim_matches('"').to_string())
        .collect()
}

fn tokens_of<'a>(json: &'a Value, section: &str) -> Result<&'a Vec<Value>> {
    json[section]["tokens"]
        .as_array()
        .ok_or_else(|| anyhow!("`{section}.tokens` is missing or not a list"))
}

/// The token's `usage`, or nothing when it has none.
fn usage_of(token: &Value) -> String {
    token["usage"].as_str().unwrap_or_default().to_string()
}

fn name_of(token: &Value) -> Result<&str> {
    token["name"]
        .as_str()
        .ok_or_else(|| anyhow!("a token has no `name`: {token}"))
}

/// Colour text of one theme: a literal or `{other-token}`.
fn color_text<'a>(token: &'a Value, theme: &str) -> Result<&'a str> {
    let name = name_of(token)?;
    let value = &token["value"];
    if let Some(alias) = value["alias"].as_str() {
        return Ok(alias);
    }
    value[theme]
        .as_str()
        .ok_or_else(|| anyhow!("color token `{name}` has no `{theme}` value"))
}

fn resolve_color(
    tokens: &[Value],
    name: &str,
    theme: &str,
    seen: &mut Vec<String>,
) -> Result<Color> {
    if seen.iter().any(|s| s == name) {
        bail!(
            "color token `{name}`: aliases form a loop ({})",
            seen.join(" -> ")
        );
    }
    seen.push(name.to_string());
    let token = tokens
        .iter()
        .find(|t| t["name"].as_str() == Some(name))
        .ok_or_else(|| {
            anyhow!(
                "alias `{{{name}}}` names no color token (used by `{}`)",
                seen[0]
            )
        })?;
    let text = color_text(token, theme)?;
    let target = if token["value"]["alias"].is_string() {
        Some(text)
    } else {
        text.strip_prefix('{').and_then(|t| t.strip_suffix('}'))
    };
    match target {
        Some(other) => resolve_color(tokens, other, theme, seen),
        None => parse_color(name, text),
    }
}

fn lengths(json: &Value, section: &str) -> Result<Vec<Length>> {
    tokens_of(json, section)?
        .iter()
        .map(|t| {
            let name = name_of(t)?;
            let text = t["value"]
                .as_str()
                .ok_or_else(|| anyhow!("token `{name}` has no value"))?;
            Ok(Length {
                name: name.to_string(),
                value: parse_px(name, text)?,
                usage: usage_of(t),
            })
        })
        .collect()
}

fn text_styles(json: &Value) -> Result<Vec<TextStyle>> {
    let mut styles = Vec::new();
    for group in json["type"]["groups"].as_array().into_iter().flatten() {
        let family = match group["family"].as_str() {
            Some("sans") => Family::Sans,
            Some("mono") => Family::Mono,
            other => bail!(
                "type group `{}`: family {other:?} is not sans or mono",
                group["name"]
            ),
        };
        for style in group["styles"].as_array().into_iter().flatten() {
            let name = name_of(style)?;
            let field = |key: &str| {
                style[key]
                    .as_str()
                    .ok_or_else(|| anyhow!("text style `{name}` has no `{key}`"))
            };
            let size = parse_px(name, field("fontSize")?)?;
            let line = field("lineHeight")?;
            let line_height = match line.strip_suffix("px") {
                Some(px) => parse_px(name, px)?,
                None => {
                    size * line
                        .parse::<f32>()
                        .map_err(|_| anyhow!("text style `{name}`: bad lineHeight `{line}`"))?
                }
            };
            let letter_spacing_em = match style["letterSpacing"].as_str() {
                Some(text) => text
                    .strip_suffix("em")
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(|| {
                        anyhow!("text style `{name}`: letterSpacing `{text}` is not in em")
                    })?,
                None => 0.0,
            };
            let weight = style["fontWeight"]
                .as_u64()
                .and_then(|w| u16::try_from(w).ok())
                .ok_or_else(|| anyhow!("text style `{name}` has no fontWeight"))?;
            styles.push(TextStyle {
                name: name.to_string(),
                family,
                size,
                line_height,
                weight,
                letter_spacing_em,
                usage: usage_of(style),
            });
        }
    }
    Ok(styles)
}

pub fn parse_tokens(json: &str) -> Result<Tokens> {
    let json: Value = serde_json::from_str(json).context("tokens.json is not JSON")?;

    let color_tokens = tokens_of(&json, "color")?;
    let colors = color_tokens
        .iter()
        .map(|t| {
            let name = name_of(t)?;
            let resolve = |theme| resolve_color(color_tokens, name, theme, &mut Vec::new());
            Ok(ColorToken {
                name: name.to_string(),
                dark: resolve("dark")?,
                light: resolve("light")?,
                usage: usage_of(t),
            })
        })
        .collect::<Result<Vec<_>>>()?;

    let shadows = tokens_of(&json, "shadow")?
        .iter()
        .map(|t| {
            let name = name_of(t)?;
            let layers = |theme: &str| {
                let text = t["value"][theme]
                    .as_str()
                    .ok_or_else(|| anyhow!("shadow token `{name}` has no `{theme}` value"))?;
                parse_shadows(name, text)
            };
            Ok(ShadowToken {
                name: name.to_string(),
                dark: layers("dark")?,
                light: layers("light")?,
                usage: usage_of(t),
            })
        })
        .collect::<Result<Vec<_>>>()?;

    let opacity = tokens_of(&json, "opacity")?
        .iter()
        .map(|t| {
            let name = name_of(t)?;
            let value = t["value"].as_str().and_then(|v| v.parse().ok());
            Ok(Length {
                name: name.to_string(),
                value: value.ok_or_else(|| anyhow!("token `{name}` has no number value"))?,
                usage: usage_of(t),
            })
        })
        .collect::<Result<Vec<_>>>()?;

    let family = |key: &str| {
        json["type"]["families"][key]
            .as_str()
            .map(parse_font_stack)
            .ok_or_else(|| anyhow!("`type.families.{key}` is missing"))
    };

    Ok(Tokens {
        colors,
        spacing: lengths(&json, "spacing")?,
        radius: lengths(&json, "radius")?,
        size: lengths(&json, "size")?,
        opacity,
        shadows,
        text_styles: text_styles(&json)?,
        sans: family("sans")?,
        mono: family("mono")?,
    })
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

        assert!(error.contains("`x`") && error.contains("nope"), "{error}");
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
    fn an_alpha_outside_zero_to_one_names_the_token() {
        for bad in ["nan", "inf", "-inf", "1.5", "-0.1"] {
            let json = fixture(&format!(
                r##"{{"name":"bad-alpha","value":{{"dark":"rgba(1,2,3,{bad})","light":"#fff"}}}}"##
            ));

            let error = format!("{:#}", parse_tokens(&json).unwrap_err());

            assert!(error.contains("`bad-alpha`"), "{bad}: {error}");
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
