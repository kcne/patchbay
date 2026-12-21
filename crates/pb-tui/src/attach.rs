//! `patchbay attach` (#416): one run's terminal, raw, in the person's own.

use std::io::Write;
use std::sync::{Arc, Mutex};

use pb_client::Client;
use pb_proto::TerminalId;

use crate::TuiError;
use crate::escapes::Modes;

/// How an attachment ended.
#[non_exhaustive]
#[derive(Debug)]
pub enum Left {
    /// The person pressed `Ctrl-\`; the run goes on.
    Detached,
    /// The run's terminal ended, with what its last frame said.
    Ended(String),
}

/// Shows `terminal` from its first frame, then live, and types into it until
/// the person detaches or it ends. The person's terminal is restored however
/// this returns, a panic included.
pub fn attach(_client: &mut Client, _terminal: TerminalId) -> Result<Left, TuiError> {
    todo!()
}

/// Wraps the panic hook so a crash undoes `modes` before the message prints.
fn hook_restore<W: Write>(_modes: Arc<Mutex<Modes>>, _out: impl Fn() -> W + Send + Sync + 'static) {
    todo!()
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::PoisonError;

    use super::*;

    /// A writer the test reads back after the panic hook wrote to it.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            held.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_panic_restores_the_terminal() {
        let modes = Arc::new(Mutex::new(Modes));
        let out = Shared::default();
        let written = out.clone();
        hook_restore(modes, move || out.clone());

        let _ = std::panic::catch_unwind(|| panic!("boom"));
        let _ = std::panic::take_hook();

        let written = written.0.lock().unwrap_or_else(PoisonError::into_inner);
        let written = String::from_utf8_lossy(&written);
        assert!(written.contains("\x1b[?25h"), "{written:?}");
    }
}
