//! Review comments typed into a run's terminal, until Claude Code takes them
//! (#510). The terminal taking the bytes says nothing: the Enter can be lost.

use std::time::{Duration, Instant};

use pb_harness::claude_code::is_notification;
use pb_proto::RunHookParams;

use super::conductor::ENTER_AGAIN;

/// What typed comments are due for.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Due {
    Nothing,
    /// Another Enter.
    Enter,
    /// Claude Code never took them.
    GiveUp,
}

/// Comments that wait for their `UserPromptSubmit`.
#[derive(Debug)]
pub(super) struct SentComments {
    at: Instant,
    entered: Instant,
    /// Claude waits on a permission or a question: an Enter would answer it.
    asking: bool,
    /// A person typed or interrupted since: what is in the input box is theirs
    /// to send.
    left: bool,
}

impl SentComments {
    pub(super) fn typed(now: Instant) -> Self {
        Self {
            at: now,
            entered: now,
            asking: false,
            left: false,
        }
    }

    /// Takes what a hook tells. Whether it says Claude Code took the comments.
    pub(super) fn hear(&mut self, hook: &RunHookParams) -> bool {
        match hook.event.as_str() {
            // Claude Code's own, as a background task ends, is nobody's.
            "user-prompt-submit" => {
                return !hook.payload["prompt"].as_str().is_some_and(is_notification);
            }
            "permission-request" | "question" => self.asking = true,
            "post-tool-use" | "post-tool-use-failure" | "stop" => self.asking = false,
            _ => {}
        }
        false
    }

    /// Leaves them to the person in the terminal.
    pub(super) fn leave(&mut self) {
        self.left = true;
    }

    /// What is due at `now`, for comments that get `within` to be taken.
    pub(super) fn due(&mut self, now: Instant, within: Duration) -> Due {
        if self.left {
            return Due::Nothing;
        }
        if self.asking {
            self.at = now;
            return Due::Nothing;
        }
        if now.duration_since(self.at) >= within {
            return Due::GiveUp;
        }
        if now.duration_since(self.entered) >= ENTER_AGAIN {
            self.entered = now;
            return Due::Enter;
        }
        Due::Nothing
    }
}
