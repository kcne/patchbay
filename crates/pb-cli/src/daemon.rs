//! `patchbay daemon restart`: replaces the running daemon with the installed one.

/// Stops the daemon named by its lock file, starts the installed `patchbayd`,
/// and says which version answers.
pub fn restart() -> Result<String, String> {
    todo!("restart the daemon")
}
