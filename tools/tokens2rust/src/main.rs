//! Generates pb-theme from design/tokens.json.
//!
//! Run from anywhere in the repo with `just gen`.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

fn main() -> Result<()> {
    let root: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let json = std::fs::read_to_string(root.join("design/tokens.json"))
        .context("could not read design/tokens.json")?;
    let tokens = tokens2rust::parse_tokens(&json)?;
    let code = tokens2rust::format_rust(&tokens2rust::generate(&tokens)?)?;

    let dir = root.join("crates/pb-theme/src/generated");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("mod.rs"), code).context("could not write the generated module")?;
    Ok(())
}
