//! Delivering milestone notes (D53): they never cut in. They wait while the
//! Conductor is mid-turn or the person is typing into it, then arrive together
//! as one message. Kept in memory only: a restart drops them.

use std::mem;
use std::time::{Duration, Instant};

use super::turn::{ENTER_AGAIN, type_in};
use super::{Conductor, Open};
use crate::carry::Ledger;
use crate::stop::delay;

/// How long after the person's last keystroke a note may be typed.
const TYPING_QUIET: Duration = Duration::from_secs(5);

/// Notes typed, whose turn hasn't begun.
#[derive(Debug)]
pub(super) struct Typed {
    /// Their lines, to queue again if the Conductor exits first.
    pub(super) lines: Vec<String>,
    at: Instant,
    /// When the last Enter was sent.
    entered: Instant,
}

impl Conductor<'_> {
    /// Takes the notes made since the last time, and types those that wait if
    /// the Conductor is free for them.
    pub(super) fn deliver(&mut self, ledger: &mut Ledger<'_>) {
        self.notes.extend(ledger.carried.take_notes());
        // A session phase's runs are its turns: what came before is stale.
        if ledger.carried.in_session() {
            self.notes.clear();
        }
        let host = self.tools.host;
        let Some(open) = &mut self.open else {
            return;
        };
        if open.exit.is_some() {
            return;
        }
        if open.noting.is_some() {
            open.enter_again(host);
            return;
        }
        if self.notes.is_empty() || !open.free_for_notes() {
            return;
        }
        let message = self.notes.join("\n");
        match type_in(host, open.terminal, &message) {
            Ok(()) => {
                let now = Instant::now();
                open.noting = Some(Typed {
                    lines: mem::take(&mut self.notes),
                    at: now,
                    entered: now,
                });
            }
            Err(error) => ledger
                .events
                .warning(&format!("couldn't type the notes: {error}")),
        }
    }

    /// Whether notes still wait, so the actor has to look again.
    pub(crate) fn notes_pending(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| !self.notes.is_empty() || open.noting.is_some())
    }
}

impl Open {
    /// Whether notes may be typed now: it is in no turn, shows no screen that
    /// an Enter might answer, and nobody typed into it lately.
    fn free_for_notes(&mut self) -> bool {
        let quiet = delay("PATCHBAY_TYPING_QUIET_MS", TYPING_QUIET);
        let typing = self
            .escapes
            .last_typed(self.terminal)
            .is_some_and(|at| at.elapsed() < quiet);
        !typing && self.under_way.is_none() && !self.busy() && !self.talk.launching()
    }

    /// Whether typed notes may still begin their turn.
    pub(super) fn noting_in_time(&self) -> bool {
        self.noting
            .as_ref()
            .is_some_and(|typed| typed.at.elapsed() < self.taken_within)
    }

    /// An Enter that sent nothing is sent again, unless the person typed since:
    /// it would send their draft too. One that never does is given up, and the
    /// notes with it.
    pub(super) fn enter_again(&mut self, host: &dyn pb_pty::TerminalHost) {
        if !self.noting_in_time() {
            tracing::warn!("the Conductor didn't take the milestone notes");
            self.noting = None;
            return;
        }
        let person = self.escapes.last_typed(self.terminal);
        if let Some(typed) = &mut self.noting
            && person.is_none_or(|at| at < typed.at)
            && !self.talk.under_way()
            && typed.entered.elapsed() >= ENTER_AGAIN
        {
            // One that ended is heard of next.
            let _ = host.write(&self.terminal, b"\r");
            typed.entered = Instant::now();
        }
    }
}
