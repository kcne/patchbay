//! Test programs that macOS does not check anew.
//!
//! macOS scans a new executable before its first run, hundreds of milliseconds
//! each and one at a time, and these tests make hundreds. So every test program
//! is a hard link to one launcher, scanned once, and the test's script is a
//! plain file beside it. `cargo xtask test-programs` keeps tests from making
//! their own.

use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::thread;

/// Runs the script beside the name it was started by.
const LAUNCHER: &str = "#!/bin/sh\nexec /bin/sh \"$0.body\" \"$@\"\n";

/// Makes `path` a program that runs the `sh` script `text`, replacing what was
/// there. Don't change its mode: every test program is the same file.
pub fn write(path: &Path, text: impl AsRef<[u8]>) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut body = path.as_os_str().to_owned();
    body.push(".body");
    fs::write(body, text)?;
    link(&launcher()?, path)
}

/// The program at `from`, at `to` as well. A hard link, not a soft one: the
/// daemon follows soft links to find `claude`. Another file system takes a copy.
pub fn link(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to).or_else(|_| fs::copy(from, to).map(drop))
}

/// The one launcher, kept under `target/` so a later run finds it scanned: in
/// Cargo's folder for integration tests, or beside a unit test's program.
fn launcher() -> io::Result<PathBuf> {
    let name = "test-launcher-v1";
    let launcher = match option_env!("CARGO_TARGET_TMPDIR") {
        Some(folder) => Path::new(folder).join(name),
        None => std::env::current_exe()?.with_file_name(name),
    };
    if launcher.exists() {
        return Ok(launcher);
    }
    // Written aside and linked into place, so no test sees it half written.
    let new = launcher.with_extension(format!(
        "{}-{:?}",
        std::process::id(),
        thread::current().id()
    ));
    fs::write(&new, LAUNCHER)?;
    fs::set_permissions(&new, fs::Permissions::from_mode(0o555))?;
    let linked = fs::hard_link(&new, &launcher);
    fs::remove_file(&new)?;
    match linked {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(error),
        _ => Ok(launcher),
    }
}
