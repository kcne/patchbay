//! Reads `design/tokens.json` and writes the Rust that `pb-theme` re-exports.
//!
//! No gpui here: colours are converted to HSL numbers and written as literals,
//! so the generator runs on Linux CI.

mod generate;
#[cfg(test)]
mod retired;
mod tokens;

pub use generate::{format_rust, generate};
pub use tokens::{Tokens, parse_tokens};

/// A path inside the repository, for the tests and `main`.
#[cfg(test)]
pub(crate) fn repo_file(relative: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative)
}
