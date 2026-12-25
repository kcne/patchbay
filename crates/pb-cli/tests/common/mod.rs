//! What the tests that start a real `patchbayd` share.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// A `claude` in `root` that is only the patch's Conductor (D53), told apart by
/// its system prompt: it says nothing and stays until it is ended. Any other
/// use of it fails. Without it a test needs `claude` installed, as CI has not.
pub fn stand_in_claude(root: &Path) -> PathBuf {
    let path = root.join("stand-in-claude");
    let written = fs::write(
        &path,
        "#!/bin/sh\n\
         if [ \"$1\" = --version ]; then echo '2.1.296 (Claude Code)'; exit 0; fi\n\
         for a in \"$@\"; do [ \"$a\" = --append-system-prompt ] && exec cat > /dev/null; done\n\
         exit 127\n",
    )
    .and_then(|()| fs::set_permissions(&path, fs::Permissions::from_mode(0o755)));
    assert!(written.is_ok(), "stand-in claude: {written:?}");
    path
}
