//! Delivering milestone notes (D53): they never cut in. They wait while the
//! Conductor is mid-turn, or the person may have a draft or a picker open in
//! it, then arrive together as one message. Kept in memory only: a restart
//! drops them.

use std::mem;
use std::time::Instant;

use super::turn::{ENTER_AGAIN, type_in};
use super::{Conductor, Open};
use crate::carry::Ledger;

/// Notes typed, whose turn hasn't begun.
#[derive(Debug)]
pub(super) struct Typed {
    /// Their lines, to queue again if the Conductor exits first.
    pub(super) lines: Vec<String>,
    pub(super) at: Instant,
    /// When the last Enter was sent.
    entered: Instant,
}

impl Conductor<'_> {
    /// Takes the notes made since the last time, and types those that wait if
    /// the Conductor is free for them.
    pub(super) fn deliver(&mut self, ledger: &mut Ledger<'_>) {
        if let Some(open) = &mut self.open {
            self.notes.splice(0..0, mem::take(&mut open.unsent));
        }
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
        let at = Instant::now();
        // A key that came between the paste and the Enter holds the Enter back.
        let enter = || !open.escapes.typed_since(open.terminal, at);
        match type_in(host, open.terminal, &message, enter) {
            Ok(()) => {
                open.noting = Some(Typed {
                    lines: mem::take(&mut self.notes),
                    at,
                    entered: Instant::now(),
                });
            }
            Err(error) => ledger
                .events
                .warning(&format!("couldn't type the notes: {error}")),
        }
    }

    /// Whether notes still wait, so the actor has to look again.
    pub(crate) fn notes_pending(&self) -> bool {
        self.open.as_ref().is_some_and(|open| {
            !self.notes.is_empty() || !open.unsent.is_empty() || open.noting.is_some()
        })
    }
}

impl Open {
    /// Whether notes may be typed now: nothing the person typed is left there,
    /// it is in no turn, and it shows no screen that an Enter might answer.
    fn free_for_notes(&mut self) -> bool {
        !self.escapes.drafting(self.terminal)
            && self.under_way.is_none()
            && !self.busy()
            && !self.talk.launching()
    }

    /// Whether typed notes may still begin their turn.
    pub(super) fn noting_in_time(&self) -> bool {
        self.noting
            .as_ref()
            .is_some_and(|typed| typed.at.elapsed() < self.taken_within)
    }

    /// An Enter that sent nothing is sent again. One that never does is given
    /// up, and the notes with it, unless the person typed since: an Enter would
    /// send their draft too, and their next prompt settles the notes.
    pub(super) fn enter_again(&mut self, host: &dyn pb_pty::TerminalHost) {
        let in_time = self.noting_in_time();
        let Some(typed) = &mut self.noting else {
            return;
        };
        if self.escapes.typed_since(self.terminal, typed.at) {
            return;
        }
        if !in_time {
            tracing::warn!("the Conductor didn't take the milestone notes");
            self.noting = None;
            return;
        }
        if !self.talk.under_way() && typed.entered.elapsed() >= ENTER_AGAIN {
            // One that ended is heard of next.
            let _ = host.write(&self.terminal, b"\r");
            typed.entered = Instant::now();
        }
    }
}
