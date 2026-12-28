//! The pinned, prebuilt libghostty-vt, fetched without Zig.
//!
//! `.github/workflows/libghostty-vt.yml` builds the archives; `vt.sha256` beside
//! this crate holds the only checksums `just vt` accepts.

use std::path::Path;

use anyhow::Result;

/// What [`fetch`] found.
#[non_exhaustive]
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Downloaded, checked and unpacked.
    Fetched,
    /// The pinned library was already there.
    AlreadyThere,
}

/// Puts the library for `target` that `pins` names into `dest`, as `lib/` and
/// `include/`. `download` writes what is at a URL to a file.
pub fn fetch(
    pins: &str,
    target: &str,
    dest: &Path,
    download: impl FnOnce(&str, &Path) -> Result<()>,
) -> Result<Outcome> {
    todo!("{pins} {target} {} {}", dest.display(), {
        let _ = download;
        ""
    })
}
