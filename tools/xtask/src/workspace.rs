//! The workspace members, read from `cargo metadata`.

use std::path::{Path, PathBuf};

use anyhow::Result;
use cargo_metadata::MetadataCommand;

/// One package in the workspace, as the repo checks see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub license: Option<String>,
}

/// The workspace root: two levels above `tools/xtask`.
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Reads every workspace member from `cargo metadata`.
pub fn load(root: &Path) -> Result<Vec<Member>> {
    let metadata = MetadataCommand::new()
        .manifest_path(root.join("Cargo.toml"))
        .no_deps()
        .exec()?;

    let mut members: Vec<Member> = metadata
        .packages
        .iter()
        .map(|package| Member {
            name: package.name.to_string(),
            license: package.license.clone(),
        })
        .collect();
    members.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(members)
}
