//! The daemon's tests make programs only through `tests/common/program.rs`.

use std::path::Path;

use anyhow::Result;

/// The `file:line` of each place in `text`, the file at `path`, that sets an
/// execute bit itself.
pub fn violations(_path: &Path, _text: &str) -> Vec<String> {
    todo!()
}

/// [`violations`] across the daemon's tests in the workspace at `root`.
pub fn check(_root: &Path) -> Result<Vec<String>> {
    todo!()
}
