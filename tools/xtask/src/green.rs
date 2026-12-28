//! The green mark: the tree of the working directory at the last passing test
//! run, kept per worktree so the Stop hook tests only what changed since.

use std::path::{Path, PathBuf};

use std::process::Command;

use anyhow::{Context, Result, bail};

/// Git tree id of everything in the working directory except ignored files,
/// computed through a temporary index so the real one is untouched.
pub fn tree_id(dir: &Path) -> Result<String> {
    let git_dir = git_dir(dir)?;
    let index = git_dir.join("index");
    let temp_index = git_dir.join(format!("patchbay-index-{}", std::process::id()));
    if index.exists() {
        std::fs::copy(&index, &temp_index).context("copying the git index")?;
        // A copy made now is newer than every entry in it, so git would trust
        // a same-size file written in the index's own second and `add -A`
        // would skip it. With the original's time git still checks those.
        let modified = std::fs::metadata(&index)
            .and_then(|meta| meta.modified())
            .context("reading the git index's time")?;
        std::fs::File::options()
            .write(true)
            .open(&temp_index)
            .and_then(|file| file.set_modified(modified))
            .context("setting the copied index's time")?;
    }

    let result = git_with_index(dir, &temp_index, &["add", "-A"])
        .and_then(|_| git_with_index(dir, &temp_index, &["write-tree"]));

    let _ = std::fs::remove_file(&temp_index);
    Ok(result?.trim().to_string())
}

/// Where the mark lives: inside this worktree's own git directory.
pub fn mark_path(dir: &Path) -> Result<PathBuf> {
    Ok(git_dir(dir)?.join("patchbay-green"))
}

/// The tree id of the last green run, if there was one.
pub fn read_mark(dir: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(mark_path(dir)?) {
        Ok(text) => Ok(Some(text.trim().to_string()).filter(|tree| !tree.is_empty())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("reading the green mark"),
    }
}

/// Records `tree` as green, atomically.
pub fn write_mark(dir: &Path, tree: &str) -> Result<()> {
    let path = mark_path(dir)?;
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, format!("{tree}\n")).context("writing the green mark")?;
    std::fs::rename(&temp, &path).context("replacing the green mark")
}

/// Files that differ between the `green` tree and the working directory now.
/// `None` when the green tree is gone, whole or in part (pruned), so the
/// caller falls back to the diff against `origin/main`.
pub fn changed_since(dir: &Path, green: &str) -> Result<Option<Vec<PathBuf>>> {
    let green_tree = format!("{green}^{{tree}}");
    if git(dir, &[], &["cat-file", "-e", &green_tree]).is_err() {
        return Ok(None);
    }
    let now = tree_id(dir)?;
    // `git gc` prunes an unreachable tree object by object: a subtree can be
    // gone while the root is still there, and then the diff fails.
    let Ok(status) = git(
        dir,
        &[],
        &[
            "diff-tree",
            "-r",
            "--no-renames",
            "--name-status",
            "-z",
            green,
            &now,
        ],
    ) else {
        return Ok(None);
    };
    Ok(Some(changed_paths(&status)))
}

/// Committed, uncommitted and untracked files that differ from where this
/// branch left `origin/main` (or `main` when there is no remote).
pub fn changed_since_main(dir: &Path) -> Result<Vec<PathBuf>> {
    let merge_base = merge_base(dir)?;
    let status = git(
        dir,
        &[],
        &["diff", "--no-renames", "--name-status", "-z", &merge_base],
    )?;
    let untracked = git(
        dir,
        &[],
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?;
    let untracked = untracked.split('\0').filter(|path| !path.is_empty());
    Ok(changed_paths(&status)
        .into_iter()
        .chain(untracked.map(PathBuf::from))
        .collect())
}

/// Where this branch left `origin/main`, or `main` when there is no remote.
pub fn merge_base(dir: &Path) -> Result<String> {
    let remote = ["rev-parse", "--verify", "--quiet", "origin/main"];
    let base = if git(dir, &[], &remote).is_ok() {
        "origin/main"
    } else {
        "main"
    };
    Ok(git(dir, &[], &["merge-base", "HEAD", base])?
        .trim()
        .to_string())
}

/// The Rust files of the working directory, ignored ones left out.
pub(crate) fn rust_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let args = [
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
        "*.rs",
    ];
    Ok(git(dir, &[], &args)?
        .split_terminator('\0')
        .map(PathBuf::from)
        // A deleted file stays in the index until it is staged.
        .filter(|path| dir.join(path).is_file())
        .collect())
}

/// Paths from `--name-status -z` output (`<status>\0<path>\0`…), unquoted
/// whatever their characters. A deleted `tests/<name>.rs` comes back as its
/// `tests` directory: its binary is gone, so it selects the whole crate
/// instead of a binary nextest can't find.
fn changed_paths(name_status: &str) -> Vec<PathBuf> {
    let mut fields = name_status.split('\0');
    let mut paths = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        let path = PathBuf::from(path);
        let tests_dir = path
            .parent()
            .filter(|parent| parent.file_name() == Some("tests".as_ref()));
        match tests_dir {
            Some(dir) if status == "D" && path.extension() == Some("rs".as_ref()) => {
                paths.push(dir.to_path_buf())
            }
            _ => paths.push(path),
        }
    }
    paths
}

pub(crate) fn git_dir(dir: &Path) -> Result<PathBuf> {
    let out = git(dir, &[], &["rev-parse", "--absolute-git-dir"])?;
    Ok(PathBuf::from(out.trim()))
}

fn git_with_index(dir: &Path, index: &Path, args: &[&str]) -> Result<String> {
    let index = index.to_string_lossy();
    git(dir, &[("GIT_INDEX_FILE", index.as_ref())], args)
}

/// Runs `git` in `dir` and returns its stdout; fails on a non-zero exit.
pub(crate) fn git(dir: &Path, env: &[(&str, &str)], args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .envs(env.iter().copied())
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
