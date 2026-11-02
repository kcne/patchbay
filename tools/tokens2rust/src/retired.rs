//! The retired words of `VOCABULARY.md` must not appear in token names or usages.

/// The words and phrases of § Retired words that a test can check.
pub fn retired_words(_vocabulary: &str) -> Vec<String> {
    todo!()
}

/// Retired words found in the `name` and `usage` strings of `tokens_json`.
pub fn find_retired_words(_tokens_json: &str, _words: &[String]) -> Vec<String> {
    todo!()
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

        let found = find_retired_words(&json, &words);

        assert!(found.is_empty(), "retired words in tokens.json: {found:?}");
    }

    #[test]
    fn a_retired_word_is_found_as_a_whole_word_only() {
        let words = vec!["case".to_string(), "wire".to_string()];
        let json = r#"{"a":[{"name":"x","usage":"In that Case, a wire. Showcase wired."}]}"#;

        let found = find_retired_words(json, &words);

        assert_eq!(found, ["case", "wire"]);
    }
}
