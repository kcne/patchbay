//! Delivering milestone notes (D53). A `patchbay hook wake`, which Claude Code
//! runs in the background beside the Conductor, waits here. Handed the notes,
//! it exits 2, and Claude Code takes them as a turn of its own once it is free:
//! nothing is typed, so a draft or a picker stays as it was.
//!
//! A note stays in its file until a hook of the Conductor's tells it was taken,
//! so a restarted daemon neither loses nor repeats one.

use std::mem;
use std::time::{Duration, Instant};

use pb_harness::claude_code::is_notification;
use pb_proto::{RpcError, RunHookParams, RunHookResult};
use serde_json::Value;
use tokio::sync::oneshot;

use super::{Conductor, Open};
use crate::carry::{Kept, Ledger, Queue, of_a_child};
use crate::hooks::HookCall;

/// How many characters one wake hands over: Claude Code shows only a preview of
/// a longer hook output. One note alone goes whatever its length.
const HANDED: usize = 9000;

/// How long a hook waits before it is handed anything. Claude Code stops waking
/// after 8 in a row from hooks that exit 2 as soon as they start.
pub(super) const WAKE_AGE: Duration = Duration::from_secs(3);

/// A wake hook's process, waiting for its answer.
#[derive(Debug)]
pub(super) struct Waiter {
    reply: oneshot::Sender<Result<RunHookResult, RpcError>>,
    since: Instant,
}

/// Notes handed to a wake hook together.
#[derive(Debug)]
pub(super) struct Wake {
    /// The first line, which the prompt of its turn holds.
    first: String,
    /// A child patch's note is among them.
    pub(super) of_child: bool,
}

/// The patch's notes on their way to the Conductor.
#[derive(Debug)]
pub(super) struct Notes {
    queue: Queue,
    /// When some were handed to a wake hook, until a hook tells of them.
    released_at: Option<Instant>,
    /// What the file says of a child's hold.
    held_by_child: bool,
}

impl Notes {
    /// Those a daemon before this one never saw taken wait again.
    pub(super) fn new(queue: Queue) -> Self {
        let kept = queue.read();
        if !kept.released.is_empty() {
            queue.update(wait_again);
        }
        Self {
            queue,
            released_at: None,
            held_by_child: kept.held_by_child,
        }
    }

    /// Whether a child's note was handed over and the person hasn't typed
    /// since, to this Conductor or one before it.
    pub(super) fn held_by_child(&self) -> bool {
        self.held_by_child
    }

    /// Keeps whether a child's note holds the Conductor, for the next one.
    pub(super) fn keep_hold(&mut self, held: bool) {
        if held != self.held_by_child {
            self.held_by_child = held;
            self.queue.update(|kept| kept.held_by_child = held);
        }
    }

    /// Forgets its own patch's that no hook was handed: a child's still goes.
    fn drop_pending(&mut self) {
        if !self
            .queue
            .read()
            .pending
            .iter()
            .all(|note| of_a_child(note))
        {
            self.queue
                .update(|kept| kept.pending.retain(|note| of_a_child(note)));
        }
    }

    /// Whether a child's is among those handed over.
    fn handed_a_child(&self) -> bool {
        self.queue
            .read()
            .released
            .iter()
            .any(|note| of_a_child(note))
    }

    /// Whether some may be handed over now.
    fn waiting(&self) -> bool {
        self.released_at.is_none() && !self.queue.read().pending.is_empty()
    }

    /// Whether notes handed over less than `within` ago may still begin a turn.
    pub(super) fn waking(&self, within: Duration) -> bool {
        self.released_at.is_some_and(|at| at.elapsed() < within)
    }

    /// The text for one wake, of as many notes as fit.
    fn hand(&mut self) -> String {
        self.released_at = Some(Instant::now());
        let held = &mut self.held_by_child;
        self.queue.update(|kept| {
            let mut length = 0;
            let fits = kept.pending.iter().take_while(|note| {
                length += note.chars().count() + 1;
                length <= HANDED
            });
            let count = fits.count().max(1).min(kept.pending.len());
            kept.released = kept.pending.drain(..count).collect();
            kept.held_by_child |= kept.released.iter().any(|note| of_a_child(note));
            *held = kept.held_by_child;
            kept.released.join("\n")
        })
    }

    /// A hook of the Conductor's: what was handed over is taken once its prompt
    /// is submitted, or a turn ends.
    pub(super) fn heard(&mut self, hook: &RunHookParams) {
        if self.released_at.is_none() {
            return;
        }
        let taken = match hook.event.as_str() {
            "user-prompt-submit" => {
                let released = self.queue.read().released;
                let first = released.first().and_then(|note| note.lines().next());
                first.is_some_and(|first| {
                    hook.payload["prompt"]
                        .as_str()
                        .is_some_and(|prompt| is_notification(prompt) && prompt.contains(first))
                })
            }
            "stop" | "stop-failure" => true,
            _ => false,
        };
        if taken {
            self.released_at = None;
            self.queue.update(|kept| kept.released.clear());
        }
    }

    /// Those never taken wait again, first.
    pub(super) fn requeue(&mut self) {
        if self.released_at.take().is_some() {
            self.queue.update(wait_again);
        }
    }
}

fn wait_again(kept: &mut Kept) {
    let mut back = mem::take(&mut kept.released);
    back.append(&mut kept.pending);
    kept.pending = back;
}

impl Conductor<'_> {
    /// Hands the notes that wait to the wake hook, once the Conductor is free.
    pub(super) fn deliver(&mut self, ledger: &mut Ledger<'_>) {
        // A session phase's runs are its turns: what came before is stale.
        if ledger.carried.in_session() {
            self.notes.drop_pending();
        }
        let Some(open) = &mut self.open else {
            return;
        };
        if open.waiter.is_none() || !self.notes.waiting() || !open.free_for_notes() {
            return;
        }
        let age = open.wake_age;
        let Some(hook) = open
            .waiter
            .take_if(|hook| hook.reply.is_closed() || hook.since.elapsed() >= age)
        else {
            return;
        };
        // One Claude Code ended, at its timeout or with itself, takes nothing.
        if hook.reply.is_closed() {
            return;
        }
        let text = self.notes.hand();
        let first = text.lines().next().unwrap_or_default().to_string();
        // Before the reply, so its turn can't act first; and it holds even if
        // no `UserPromptSubmit` tells of that turn.
        open.woken.set(true);
        let of_child = self.notes.handed_a_child();
        if of_child {
            open.woken.set_by_child();
        }
        let result = RunHookResult::new(Some(Value::String(text)));
        if hook.reply.send(Ok(result)).is_ok() {
            open.wakes.push(Wake { first, of_child });
        } else {
            self.notes.requeue();
        }
    }

    /// Whether notes wait on a wake hook, so the actor has to look again: it
    /// may have waited long enough, or the Conductor be free, with no hook to
    /// tell of it.
    pub(crate) fn notes_pending(&self) -> bool {
        self.open.as_ref().is_some_and(|open| open.waiter.is_some()) && self.notes.waiting()
    }
}

impl Open {
    /// Keeps the newest wake hook and lets the one before it go: Claude Code
    /// arms one at each prompt and `Stop`, beside one that still waits.
    pub(super) fn waits(&mut self, call: HookCall) {
        let newer = Waiter {
            reply: call.reply,
            since: Instant::now(),
        };
        if let Some(older) = self.waiter.replace(newer) {
            let _ = older.reply.send(Ok(RunHookResult::new(None)));
        }
    }

    /// Whether `prompt`, a task's notification, is that of a wake handed to it,
    /// which is then taken. One handed over before it has no prompt to come.
    pub(super) fn wakes_on(&mut self, prompt: &str) -> Option<Wake> {
        let taken = |wake: &Wake| prompt.contains(&wake.first);
        let at = self.wakes.iter().position(taken)?;
        self.wakes.drain(..=at).next_back()
    }

    /// Whether it is in no turn and waits for no run's.
    fn free_for_notes(&mut self) -> bool {
        self.exit.is_none() && self.under_way.is_none() && !self.busy() && !self.talk.launching()
    }
}

#[cfg(test)]
mod tests {
    use pb_core::HarnessId;
    use serde_json::json;

    use super::*;

    fn kept() -> (tempfile::TempDir, Queue, Notes) {
        let folder = tempfile::tempdir().expect("a folder");
        let queue = Queue::in_folder(&folder.path().join("conductor"));
        (folder, queue.clone(), Notes::new(queue))
    }

    fn add(queue: &Queue, notes: impl IntoIterator<Item = String>) {
        queue.update(|kept| kept.pending.extend(notes));
    }

    fn hook(event: &str, payload: Value) -> RunHookParams {
        RunHookParams::new(HarnessId::ClaudeCode, event, payload)
    }

    fn note(name: &str) -> String {
        format!("[patchbay] {name}\n{}", "x".repeat(2000))
    }

    #[test]
    fn a_wake_holds_what_claude_code_shows_whole_and_the_rest_waits() {
        let (_folder, queue, mut notes) = kept();
        add(&queue, (1..=10).map(|n| note(&n.to_string())));

        let mut told = Vec::new();
        while notes.waiting() {
            let text = notes.hand();
            assert!(text.chars().count() <= HANDED, "{}", text.len());
            told.extend(
                text.lines()
                    .filter(|line| line.starts_with('['))
                    .map(str::to_string),
            );
            notes.heard(&hook("stop", json!({})));
        }

        let every: Vec<String> = (1..=10).map(|n| format!("[patchbay] {n}")).collect();
        assert_eq!(told, every);
    }

    #[test]
    fn a_note_longer_than_a_wake_still_goes() {
        let (_folder, queue, mut notes) = kept();
        let long = format!("[patchbay] {}", "x".repeat(HANDED));
        add(&queue, [long.clone()]);

        assert_eq!(notes.hand(), long);
    }

    #[test]
    fn only_their_own_prompt_or_a_turns_end_takes_notes_handed_over() {
        let (_folder, queue, mut notes) = kept();
        add(&queue, ["[patchbay] one".to_string()]);
        notes.hand();

        // The person quoting it, and another task's notification.
        for prompt in [
            "what is [patchbay] one?",
            "<task-notification>\ntests passed",
        ] {
            notes.heard(&hook("user-prompt-submit", json!({"prompt": prompt})));
            assert!(notes.waking(Duration::from_secs(60)), "{prompt}");
        }
        let woken = "<task-notification>\n<system-reminder>\nnote: [patchbay] one";
        notes.heard(&hook("user-prompt-submit", json!({"prompt": woken})));

        assert!(!notes.waking(Duration::from_secs(60)));
        notes.requeue();
        assert!(!notes.waiting());
    }

    #[test]
    fn the_file_gives_back_what_was_never_taken_oldest_first() {
        let (_folder, queue, mut notes) = kept();
        add(&queue, ["[patchbay] one".to_string()]);
        notes.hand();
        add(&queue, ["[patchbay] two".to_string()]);

        let mut read = Notes::new(queue);

        assert_eq!(read.hand(), "[patchbay] one\n[patchbay] two");
    }

    #[test]
    fn a_wake_that_begins_with_a_note_of_the_patchs_own_still_tells_of_a_childs() {
        let (_folder, queue, mut notes) = kept();
        let own = "[patchbay] phase 1 ended".to_string();
        add(&queue, [own, "[patchbay] patch 1 finished".to_string()]);

        notes.hand();

        assert!(notes.handed_a_child());
    }

    #[test]
    fn a_childs_note_handed_over_holds_in_the_file_until_the_person_types() {
        let (_folder, queue, mut notes) = kept();
        add(&queue, ["[patchbay] phase 1 ended".to_string()]);
        notes.hand();
        assert!(!Notes::new(queue.clone()).held_by_child());
        let mut notes = Notes::new(queue.clone());
        add(&queue, ["[patchbay] patch 1 finished".to_string()]);

        notes.hand();
        notes.heard(&hook("stop", json!({})));

        assert!(Notes::new(queue.clone()).held_by_child());
        notes.keep_hold(false);
        assert!(!Notes::new(queue).held_by_child());
    }

    #[test]
    fn a_session_phase_keeps_the_notes_of_a_child_patch() {
        let (_folder, queue, mut notes) = kept();
        add(
            &queue,
            [
                "[patchbay] phase 1 ended".to_string(),
                "[patchbay] patch 1 finished".to_string(),
            ],
        );

        notes.drop_pending();

        assert_eq!(notes.hand(), "[patchbay] patch 1 finished");
    }
}
