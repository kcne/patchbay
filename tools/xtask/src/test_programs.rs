//! The daemon's tests make programs only through `tests/common/program.rs`:
//! macOS scans each new executable before its first run, one at a time, and
//! hundreds of them made the suite a third slower.

use std::path::Path;

use anyhow::{Context, Result};

const TESTS: &str = "crates/pb-daemon/tests";

/// The one file that may set an execute bit: it makes the shared launcher.
const MAKER: &str = "crates/pb-daemon/tests/common/program.rs";

const SETTER: &str = "from_mode(0o";

/// The `file:line` of each place in `text`, the file at `path`, that sets an
/// execute bit itself.
pub fn violations(path: &Path, text: &str) -> Vec<String> {
    if path == Path::new(MAKER) {
        return Vec::new();
    }
    text.lines()
        .enumerate()
        .filter(|(_, line)| sets_execute(line))
        .map(|(index, _)| format!("{}:{}", path.display(), index + 1))
        .collect()
}

/// An execute bit is the low bit of one of a mode's octal digits.
fn sets_execute(line: &str) -> bool {
    line.split(SETTER).skip(1).any(|rest| {
        rest.chars()
            .map_while(|digit| digit.to_digit(8))
            .any(|digit| digit % 2 == 1)
    })
}

/// [`violations`] across the daemon's tests in the workspace at `root`.
pub fn check(root: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let mut folders = vec![Path::new(TESTS).to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = std::fs::read_dir(root.join(&folder))
            .with_context(|| format!("read {}", folder.display()))?;
        for entry in entries {
            let entry = entry?;
            let path = folder.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(root.join(&path))
                    .with_context(|| format!("read {}", path.display()))?;
                found.extend(violations(&path, &text));
            }
        }
    }
    found.sort();
    Ok(found)
}
