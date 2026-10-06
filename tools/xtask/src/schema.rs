//! `cargo xtask schema`: the generated JSON Schemas under `schema/`.
//! Protocol schemas join them with pb-proto (#54).

use std::path::Path;

use anyhow::{Context, Result};

/// Each generated file: its path under the workspace root and its text.
pub fn files() -> Result<Vec<(&'static str, String)>> {
    Ok(vec![(
        "schema/workflow.json",
        pretty(&pb_core::workflow_schema())?,
    )])
}

/// Writes every generated schema file under `root`.
pub fn write(root: &Path) -> Result<()> {
    for (path, text) in files()? {
        let path = root.join(path);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// Pretty JSON with a trailing newline, as editors save it.
fn pretty(value: &serde_json::Value) -> Result<String> {
    Ok(serde_json::to_string_pretty(value)? + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_schema_file_is_pretty_json_with_trailing_newline() {
        let files = files().unwrap();

        let (path, text) = &files[0];
        assert_eq!(*path, "schema/workflow.json");
        assert!(text.ends_with("}\n"));
        let parsed: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["title"], "Workflow");
    }
}
