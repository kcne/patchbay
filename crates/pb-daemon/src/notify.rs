//! The macOS notification that tells a person an ask opened (#234).
//!
//! The port is [`Notify`]. Only `patchbayd`'s own startup picks the real
//! [`Osascript`] one, through [`from_environment`]; the daemon takes its
//! notifier from how it is started, and every test gets [`Silent`] or [`Fake`].

use std::ffi::OsStr;
use std::sync::Arc;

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
    fn show(&self, _title: &str, _text: &str) -> Result<(), NotifyError> {
        todo!()
    }
}

/// Which notifier a daemon starts with.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Chosen {
    Real,
    Silent,
}

/// `setting` is `PATCHBAY_NOTIFY`; `home_set` is whether `PATCHBAY_HOME` is.
pub(crate) fn choose(_setting: Option<&OsStr>, _home_set: bool) -> Chosen {
    todo!()
}

/// The notifier `patchbayd`'s startup picks from its environment.
pub(crate) fn from_environment() -> Arc<dyn Notify> {
    todo!()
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
    fn a_daemon_started_by_a_test_never_uses_the_real_notifier() {
        // Tests start the daemon in a home of their own.
        assert_eq!(choose(None, true), Chosen::Silent);
        // A person's daemon, with no setting, notifies where it can.
        if cfg!(target_os = "macos") {
            assert_eq!(choose(None, false), Chosen::Real);
        }
    }
}
