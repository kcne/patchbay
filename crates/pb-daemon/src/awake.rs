//! Keeps the Mac from idle-sleeping while a run is working (#540), by holding
//! a `caffeinate -i -w <patchbayd's pid>` child: the display may still turn
//! off, closing the lid still sleeps the Mac, and `-w` ends it if the daemon
//! dies without ending it.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use tracing::warn;

/// Holds the Mac awake while told to.
pub(crate) struct Awake {
    /// What holds it; None where there is nothing to hold it with.
    program: Option<PathBuf>,
    /// Some while a run is working, unless the program couldn't run.
    child: Option<Child>,
    wanted: bool,
}

impl Awake {
    pub(crate) fn new(program: Option<PathBuf>) -> Self {
        Self {
            program,
            child: None,
            wanted: false,
        }
    }

    /// Starts or ends the hold when `wanted` changes, and replaces one that
    /// something else ended. A program that can't run is a log line, tried
    /// again the next time work starts.
    pub(crate) fn keep(&mut self, wanted: bool) {
        let was_wanted = std::mem::replace(&mut self.wanted, wanted);
        if !wanted {
            self.release();
        } else if !was_wanted || self.ended() {
            self.hold();
        }
    }

    /// Whether the hold's process is gone, though nothing here ended it.
    fn ended(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))))
    }

    fn hold(&mut self) {
        self.child = None;
        let Some(program) = &self.program else {
            return;
        };
        let spawned = Command::new(program)
            .args(["-i", "-w", &std::process::id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match spawned {
            Ok(child) => self.child = Some(child),
            Err(error) => warn!(
                "couldn't keep the Mac awake with {}: {error}",
                program.display()
            ),
        }
    }

    fn release(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if let Err(error) = child.kill().and_then(|()| child.wait().map(drop)) {
            warn!("couldn't let the Mac sleep again: {error}");
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.release();
    }
}

/// The program that keeps the Mac awake: `PATCHBAY_CAFFEINATE` if it is set
/// (empty for none), else macOS's own, else none.
fn program(setting: Option<OsString>) -> Option<PathBuf> {
    match setting {
        Some(setting) if setting.is_empty() => None,
        Some(setting) => Some(setting.into()),
        None => cfg!(target_os = "macos").then(|| "/usr/bin/caffeinate".into()),
    }
}

/// What `patchbayd` holds the Mac awake with.
pub(crate) fn from_environment() -> Awake {
    Awake::new(program(std::env::var_os("PATCHBAY_CAFFEINATE")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_mac_has_something_to_keep_it_awake_with() {
        let chosen = program(None);

        assert_eq!(chosen.is_some(), cfg!(target_os = "macos"));
        assert_eq!(program(Some(OsString::new())), None);
    }
}
