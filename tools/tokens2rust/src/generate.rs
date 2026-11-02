//! Writing the Rust source for `pb-theme/src/generated/mod.rs`.

use crate::Tokens;

/// The generated module as text. Deterministic and already rustfmt-stable.
pub fn generate(_tokens: &Tokens) -> String {
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_tokens;

    #[test]
    fn generated_theme_is_up_to_date() {
        let json = std::fs::read_to_string(crate::repo_file("design/tokens.json")).unwrap();
        let committed =
            std::fs::read_to_string(crate::repo_file("crates/pb-theme/src/generated/mod.rs"))
                .unwrap_or_default();

        let fresh = generate(&parse_tokens(&json).unwrap());

        assert!(
            fresh == committed,
            "crates/pb-theme/src/generated/mod.rs is stale: run `just gen`"
        );
    }
}
