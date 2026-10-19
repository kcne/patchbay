//! Reading a workflow file the way the daemon wants it: as text with the
//! path it came from, since a remote daemon never reads this disk.

use std::fs;
use std::path::{Path, PathBuf};

use pb_proto::WorkflowSource;

/// The file `named` points to: a path when it has a `/` or ends in `.toml`
/// (relative to the current directory), else `<repo>/.patchbay/workflows/<name>.toml`.
pub(crate) fn source(named: &str, repo: &Path) -> Result<WorkflowSource, String> {
    let path = if named.contains('/') || named.ends_with(".toml") {
        PathBuf::from(named)
    } else {
        let dir = repo.join(".patchbay").join("workflows");
        let path = dir.join(format!("{named}.toml"));
        if !path.is_file() {
            return Err(format!(
                "no workflow `{named}` in {}; it has: {}",
                dir.display(),
                names(&dir)
            ));
        }
        path
    };
    let text = fs::read_to_string(&path)
        .map_err(|error| format!("couldn't read {}: {error}", path.display()))?;
    let path = fs::canonicalize(&path).unwrap_or(path);
    Ok(WorkflowSource {
        text,
        path: path.display().to_string(),
    })
}

/// The workflows in `dir` by name, or `none`.
fn names(dir: &Path) -> String {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
                .filter_map(|path| Some(path.file_stem()?.to_string_lossy().into_owned()))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    if names.is_empty() {
        return "none".to_string();
    }
    names.join(", ")
}
