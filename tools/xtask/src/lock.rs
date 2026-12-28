//! Locked tests: acceptance tests that must stay as written.

use std::path::Path;

use anyhow::Result;

/// Records each named test as it is written now in `.work/locks.json`.
pub fn lock(dir: &Path, names: &[String]) -> Result<()> {
    let _ = (dir, names);
    todo!()
}

/// The locked tests that are not as written, one line each.
pub fn broken(dir: &Path) -> Result<Vec<String>> {
    let _ = dir;
    todo!()
}
