//! The workspace members, read from `cargo metadata`.

use std::path::{Path, PathBuf};

use anyhow::Result;
use cargo_metadata::MetadataCommand;

/// One package in the workspace, as the repo checks see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    /// Directory of the package's `Cargo.toml`, relative to the workspace root.
    pub dir: PathBuf,
    pub license: Option<String>,
    /// Workspace members this package depends on (normal, dev and build).
    pub internal_deps: Vec<String>,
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

    let names: Vec<String> = metadata
        .packages
        .iter()
        .map(|p| p.name.to_string())
        .collect();

    let mut members = Vec::new();
    for package in &metadata.packages {
        let manifest_dir = package
            .manifest_path
            .parent()
            .unwrap_or(&metadata.workspace_root);
        let dir = manifest_dir
            .strip_prefix(&metadata.workspace_root)
            .unwrap_or(manifest_dir);

        let mut internal_deps: Vec<String> = package
            .dependencies
            .iter()
            .map(|d| d.name.clone())
            .filter(|name| names.contains(name))
            .collect();
        internal_deps.sort();
        internal_deps.dedup();

        members.push(Member {
            name: package.name.to_string(),
            dir: dir.into(),
            license: package.license.clone(),
            internal_deps,
        });
    }
    members.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(members)
}
