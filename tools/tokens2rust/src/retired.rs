//! The retired words of `VOCABULARY.md` must not appear in token names or usages.

/// The words and phrases of § Retired words that a test can check.
///
/// Entries qualified "(for …)" or "(as …)" are skipped: a test cannot tell the
/// sense. `human / command / … steps` expands to "<x> step" and "<x> steps".
pub(crate) fn retired_words(vocabulary: &str) -> Vec<String> {
    let section = vocabulary
        .split("## Retired words")
        .nth(1)
        .unwrap_or_default();
    // The list is the first paragraph after the heading.
    let list = section
        .split("\n\n")
        .find(|p| p.contains(','))
        .unwrap_or_default();
    let mut words = Vec::new();
    for entry in list
        .replace('`', "")
        .trim()
        .trim_end_matches('.')
        .split(',')
    {
        let entry = entry.trim();
        if entry.is_empty() || entry.contains("(for") || entry.contains("(as") {
            continue;
        }
        if let Some(kinds) = entry.strip_suffix(" steps") {
            for kind in kinds.split('/') {
                words.push(format!("{} step", kind.trim()));
                words.push(format!("{} steps", kind.trim()));
            }
        } else {
            words.push(entry.to_string());
        }
    }
    words
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn contains_whole_word(text: &str, word: &str) -> bool {
    let (text, word) = (text.to_lowercase(), word.to_lowercase());
    text.match_indices(&word).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char)
    })
}

fn collect_strings(value: &serde_json::Value, key: Option<&str>, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) if matches!(key, Some("name" | "usage")) => {
            out.push(text.clone());
        }
        serde_json::Value::Array(items) => items.iter().for_each(|v| collect_strings(v, key, out)),
        serde_json::Value::Object(map) => {
            map.iter()
                .for_each(|(k, v)| collect_strings(v, Some(k), out));
        }
        _ => {}
    }
}

/// Retired words found in the `name` and `usage` strings of `tokens_json`.
pub(crate) fn find_retired_words(
    tokens_json: &str,
    words: &[String],
) -> serde_json::Result<Vec<String>> {
    let json = serde_json::from_str(tokens_json)?;
    let mut texts = Vec::new();
    collect_strings(&json, None, &mut texts);
    Ok(words
        .iter()
        .filter(|word| texts.iter().any(|text| contains_whole_word(text, word)))
        .cloned()
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_have_no_retired_words() {
        let vocabulary = std::fs::read_to_string(crate::repo_file("VOCABULARY.md")).unwrap();
        let json = std::fs::read_to_string(crate::repo_file("design/tokens.json")).unwrap();
        let words = retired_words(&vocabulary);
        assert!(words.len() > 20, "{words:?}");

        let found = find_retired_words(&json, &words).unwrap();

        assert!(found.is_empty(), "retired words in tokens.json: {found:?}");
    }

    #[test]
    fn a_retired_word_is_found_as_a_whole_word_only() {
        let words = vec!["case".to_string(), "wire".to_string()];
        let json = r#"{"a":[{"name":"x","usage":"In that Case, a wire. Showcase wired."}]}"#;

        let found = find_retired_words(json, &words).unwrap();

        assert_eq!(found, ["case", "wire"]);
    }

    #[test]
    fn unparseable_tokens_json_is_an_error() {
        let words = vec!["case".to_string()];

        assert!(find_retired_words("{ not json", &words).is_err());
    }
}
