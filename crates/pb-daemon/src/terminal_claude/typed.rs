//! Whether a person typed into a terminal: they are in it, so nothing ends it
//! under them for looking idle.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use pb_core::TerminalId;

/// The terminals watched for typing, and whether a person typed into each.
/// What a client types reaches a terminal without passing the patch's actor.
#[derive(Debug, Clone, Default)]
pub(crate) struct Typed(Arc<Mutex<HashMap<TerminalId, bool>>>);

impl Typed {
    /// A client sends `bytes` to `terminal`, watched or not.
    pub(crate) fn sent(&self, terminal: TerminalId, bytes: &[u8]) {
        if is_typing(bytes)
            && let Some(typed) = self.map().get_mut(&terminal)
        {
            *typed = true;
        }
    }

    /// Watches `terminal` until what this returns is dropped.
    pub(crate) fn watch(&self, terminal: TerminalId) -> Watched {
        self.map().insert(terminal, false);
        Watched {
            typed: self.clone(),
            terminal,
        }
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<TerminalId, bool>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A terminal that is watched for typing.
#[derive(Debug)]
pub(crate) struct Watched {
    typed: Typed,
    terminal: TerminalId,
}

impl Watched {
    /// Whether a person typed into it since it is watched.
    pub(crate) fn typed(&self) -> bool {
        self.typed.map().get(&self.terminal) == Some(&true)
    }

    /// Forgets what was typed: `typed` says what comes from now on.
    pub(crate) fn forget(&self) {
        self.typed.map().insert(self.terminal, false);
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.typed.map().remove(&self.terminal);
    }
}

/// Whether `bytes` are a person's typing. An attached terminal also sends, on
/// its own, focus reports and answers to the program's queries, all of which
/// start with an ESC; and `patchbay attach` sends nothing at all to see whether
/// the terminal takes input. Arrows start with an ESC too, so they don't count,
/// but the Enter after them does. A paste and the Esc key are typing.
fn is_typing(bytes: &[u8]) -> bool {
    const ESC: u8 = 0x1b;
    const PASTE: &[u8] = b"\x1b[200~";
    // The Esc key, as a terminal sends it, plainly or with the kitty protocol.
    const KEY: [&[u8]; 2] = [b"\x1b", b"\x1b[27u"];
    match bytes.first() {
        None => false,
        Some(&ESC) => bytes.starts_with(PASTE) || KEY.contains(&bytes),
        Some(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> TerminalId {
        TerminalId::from_uuid(uuid::Uuid::from_u128(n))
    }

    fn typed_after(inputs: &[&str]) -> bool {
        let typed = Typed::default();
        let watched = typed.watch(id(1));
        for input in inputs {
            typed.sent(id(1), input.as_bytes());
        }
        watched.typed()
    }

    #[test]
    fn keys_and_a_paste_are_typing() {
        for input in [
            "a",
            "š",
            "\r",
            "\x03",
            "\x1b",
            "\x1b[27u",
            "\x1b[200~docs\x1b[201~",
        ] {
            assert!(typed_after(&[input]), "{input:?}");
        }
    }

    #[test]
    fn what_a_terminal_sends_on_its_own_is_not_typing() {
        for input in [
            "",
            "\x1b[I",
            "\x1b[O",
            "\x1b[?62;22c",
            "\x1b[12;40R",
            "\x1b]11;rgb:0000/0000/0000\x1b\\",
            "\x1bP>|patchbay\x1b\\",
        ] {
            assert!(!typed_after(&[input]), "{input:?}");
        }
    }

    #[test]
    fn typing_stays_known_after_the_terminal_reports_something() {
        assert!(typed_after(&["a", "\x1b[O", ""]));
    }

    #[test]
    fn typing_into_another_terminal_does_not_count() {
        let typed = Typed::default();
        let (one, two) = (typed.watch(id(1)), typed.watch(id(2)));

        typed.sent(id(2), b"a");

        assert_eq!((one.typed(), two.typed()), (false, true));
    }

    #[test]
    fn a_terminal_no_longer_watched_is_forgotten() {
        let typed = Typed::default();
        let watched = typed.watch(id(1));
        typed.sent(id(1), b"a");

        drop(watched);
        typed.sent(id(1), b"a");

        assert!(typed.map().is_empty());
    }
}
