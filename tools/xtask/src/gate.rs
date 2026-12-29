//! The gate: lint and the touched tests, run once per tree.
//!
//! A pass records the tree of the working directory with the merge base lint
//! compared against, per worktree. The same pair needs no checks again.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::{green, lock};

/// How a gate run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome {
    /// This tree passed against this merge base before; only the commits were
    /// checked again.
    AlreadyPassed,
    /// The checks ran and passed.
    Passed,
    /// The checks ran and failed, or the commits of a passed tree did.
    Failed,
    /// Locked tests are not as written, one line each; nothing ran.
    LocksBroken(Vec<String>),
}

/// Runs `checks` unless the tree of `dir` already passed them. Then only
/// `commits` runs, the part of `checks` that reads the branch's commits:
/// committing the work changes those, but not the tree.
///
/// Locks are checked first and every time: they live in `.work/`, which the
/// tree leaves out.
pub fn run(
    dir: &Path,
    commits: impl FnOnce() -> Result<bool>,
    checks: impl FnOnce() -> Result<bool>,
) -> Result<Outcome> {
    let broken = lock::broken(dir)?;
    if !broken.is_empty() {
        return Ok(Outcome::LocksBroken(broken));
    }
    let record = record_path(dir)?;
    let before = state(dir)?;
    // A record that can't be read means the checks run again.
    if std::fs::read_to_string(&record).is_ok_and(|passed| passed == before) {
        return Ok(if commits()? {
            Outcome::AlreadyPassed
        } else {
            Outcome::Failed
        });
    }
    if !checks()? {
        return Ok(Outcome::Failed);
    }
    // A file edited while the checks ran may not be what they checked.
    if state(dir)? == before {
        let temp = record.with_extension("tmp");
        std::fs::write(&temp, before).context("writing the gate record")?;
        std::fs::rename(&temp, &record).context("replacing the gate record")?;
    }
    Ok(Outcome::Passed)
}

/// Whether the tree of `dir`, as it is now, is the one the gate last passed;
/// none without a record.
pub fn passed(dir: &Path) -> Result<Option<bool>> {
    let record = record_path(dir)?;
    match std::fs::read_to_string(&record) {
        Ok(passed) => Ok(Some(passed == state(dir)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("reading the gate record"),
    }
}

/// What a pass is good for: the tree, and the merge base.
fn state(dir: &Path) -> Result<String> {
    Ok(format!(
        "{} {}\n",
        green::tree_id(dir)?,
        green::merge_base(dir)?
    ))
}

fn record_path(dir: &Path) -> Result<PathBuf> {
    Ok(green::git_dir(dir)?.join("patchbay-gate"))
}
