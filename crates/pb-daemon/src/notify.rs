//! The macOS notification that tells a person an ask opened (#234).
//!
//! The port is [`Notify`]. Only `patchbayd`'s own startup picks the real
//! [`Osascript`] one, through [`from_environment`]; the daemon takes its
//! notifier from how it is started, and every test gets [`Silent`] or [`Fake`].

use std::ffi::OsStr;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;

use pb_core::{AskKind, Why};
use tracing::{info, warn};

use crate::foreground::why_text;

/// Shows one notification.
pub(crate) trait Notify: Send + Sync {
    fn show(&self, title: &str, text: &str) -> Result<(), NotifyError>;
}

/// Why a notification wasn't shown. Only ever logged.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct NotifyError(pub(crate) String);

/// Shows nothing: notifications off, a test, or a system without them.
pub(crate) struct Silent;

impl Notify for Silent {
    fn show(&self, _title: &str, _text: &str) -> Result<(), NotifyError> {
        Ok(())
    }
}

/// `osascript -e 'display notification …'`.
pub(crate) struct Osascript;

impl Notify for Osascript {
    fn show(&self, title: &str, text: &str) -> Result<(), NotifyError> {
        // The text goes in as arguments, so no quote in it can end the script.
        let mut command = Command::new("osascript");
        command
            .args(["-e", "on run argv"])
            .args([
                "-e",
                "display notification (item 1 of argv) with title (item 2 of argv)",
            ])
            .args(["-e", "end run"])
            .args([text, title])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| NotifyError(format!("couldn't run osascript: {error}")))?;
        // Waited for off the actor's thread: a stuck osascript holds up nothing.
        thread::spawn(move || {
            let mut said = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                let _ = stderr.read_to_string(&mut said);
            }
            match child.wait() {
                Ok(status) if status.success() => {}
                Ok(status) => warn!("osascript ended with {status}: {}", said.trim()),
                Err(error) => warn!("couldn't wait for osascript: {error}"),
            }
        });
        Ok(())
    }
}

/// Which notifier a daemon starts with.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Chosen {
    Real,
    Silent,
}

/// `setting` is `PATCHBAY_NOTIFY`; `home_set` is whether `PATCHBAY_HOME` is.
///
/// `1` turns it on and any other value off, until Settings exist. With no setting a
/// daemon notifies on macOS unless it was started in a home of its own, as
/// every test does: a test run must never show a real notification.
pub(crate) fn choose(setting: Option<&OsStr>, home_set: bool) -> Chosen {
    let wanted = match setting {
        Some(setting) => setting == "1",
        None => !home_set,
    };
    if wanted && cfg!(target_os = "macos") {
        Chosen::Real
    } else {
        Chosen::Silent
    }
}

/// The notifier `patchbayd`'s startup picks from its environment.
pub(crate) fn from_environment() -> Arc<dyn Notify> {
    let setting = std::env::var_os("PATCHBAY_NOTIFY");
    let home_set = std::env::var_os("PATCHBAY_HOME").is_some();
    match choose(setting.as_deref(), home_set) {
        Chosen::Real => {
            info!(
                "notifications on: an ask that opens shows one (PATCHBAY_NOTIFY=0 turns them off)"
            );
            Arc::new(Osascript)
        }
        Chosen::Silent => {
            info!("notifications off (PATCHBAY_NOTIFY=1 turns them on, on macOS)");
            Arc::new(Silent)
        }
    }
}

/// What an opened ask says: why it opened, then the first line of its text.
pub(crate) fn ask_line(why: Option<&Why>, kind: AskKind, text: &str) -> String {
    let first = text.lines().next().unwrap_or_default().trim();
    let head = match why {
        Some(why) => why_text(why),
        None => kind.to_string(),
    };
    if first.is_empty() {
        head
    } else {
        format!("{head}: {first}")
    }
}

#[cfg(test)]
pub(crate) use fake::Fake;

#[cfg(test)]
mod fake {
    use std::sync::Mutex;

    use super::{Notify, NotifyError};

    /// Records what would be shown; fails every call if told to.
    #[derive(Default)]
    pub(crate) struct Fake {
        pub(crate) shown: Mutex<Vec<(String, String)>>,
        pub(crate) fails: bool,
    }

    impl Notify for Fake {
        fn show(&self, title: &str, text: &str) -> Result<(), NotifyError> {
            if self.fails {
                return Err(NotifyError("osascript is gone".to_owned()));
            }
            if let Ok(mut shown) = self.shown.lock() {
                shown.push((title.to_owned(), text.to_owned()));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notify_off_shows_nothing() {
        assert_eq!(choose(Some(OsStr::new("0")), false), Chosen::Silent);
        assert_eq!(choose(Some(OsStr::new("0")), true), Chosen::Silent);
    }

    #[test]
    fn a_home_of_its_own_keeps_a_daemon_silent_by_default() {
        // Tests start the daemon in a home of their own.
        assert_eq!(choose(None, true), Chosen::Silent);
        // A person's daemon, with no setting, notifies where it can.
        if cfg!(target_os = "macos") {
            assert_eq!(choose(None, false), Chosen::Real);
        }
    }

    #[test]
    fn any_setting_but_1_turns_notifications_off() {
        for setting in ["off", "false", "no", "", "2"] {
            assert_eq!(
                choose(Some(OsStr::new(setting)), false),
                Chosen::Silent,
                "{setting:?}"
            );
        }
        if cfg!(target_os = "macos") {
            assert_eq!(choose(Some(OsStr::new("1")), true), Chosen::Real);
        }
    }
}
