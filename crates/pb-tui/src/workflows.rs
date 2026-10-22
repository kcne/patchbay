//! The repo's workflow files for the Follow up picker. Read here, as
//! `pb-cli` does, so the answer carries the text and path (D48 exception).

use std::fs;
use std::path::{Path, PathBuf};

use pb_proto::WorkflowSource;

/// `<repo>/.patchbay/workflows/*.toml`, sorted by name.
pub(crate) fn read(repo: &Path) -> Result<Vec<WorkflowSource>, String> {
    let dir = repo.join(".patchbay").join("workflows");
    let entries = fs::read_dir(&dir)
        .map_err(|error| format!("couldn't read the workflows in {}: {error}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let text = fs::read_to_string(&path)
                .map_err(|error| format!("couldn't read {}: {error}", path.display()))?;
            let path = fs::canonicalize(&path).unwrap_or(path);
            Ok(WorkflowSource {
                text,
                path: path.display().to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_toml_files_sorted_by_name() {
        let repo = std::env::temp_dir().join(format!("pb-tui-workflows-{}", std::process::id()));
        let dir = repo.join(".patchbay").join("workflows");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("ship.toml"), "b").expect("ship");
        fs::write(dir.join("instruct.toml"), "a").expect("instruct");
        fs::write(dir.join("notes.md"), "no").expect("notes");

        let found = read(&repo).expect("read");

        let texts: Vec<&str> = found.iter().map(|source| source.text.as_str()).collect();
        assert_eq!(texts, ["a", "b"]);
        assert!(found[0].path.ends_with("instruct.toml"));
        assert!(read(&repo.join("nowhere")).is_err());
        fs::remove_dir_all(&repo).expect("clean");
    }
}
