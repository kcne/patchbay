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

#[cfg(test)]
mod tests {
    use pb_core::HarnessId;
    use serde_json::json;

    use super::*;

    const WITHIN: Duration = Duration::from_secs(5);

    fn hook(event: &str) -> RunHookParams {
        RunHookParams::new(HarnessId::ClaudeCode, event, json!({}))
    }

    #[test]
    fn qa_enters_and_the_giving_up_come_at_their_times_and_not_before() {
        let start = Instant::now();
        let mut comments = SentComments::typed(start);
        let mut due = |ms| comments.due(start + Duration::from_millis(ms), WITHIN);

        assert_eq!(due(1_999), Due::Nothing);
        assert_eq!(due(2_000), Due::Enter);
        assert_eq!(due(2_001), Due::Nothing, "one Enter, not one a look");
        assert_eq!(due(3_999), Due::Nothing);
        assert_eq!(due(4_000), Due::Enter);
        assert_eq!(due(4_999), Due::Nothing);
        assert_eq!(due(5_000), Due::GiveUp);
    }

    #[test]
    fn qa_the_time_to_be_taken_starts_over_once_a_question_is_answered() {
        for (asks, answered) in [
            ("permission-request", "post-tool-use"),
            ("question", "post-tool-use-failure"),
            ("permission-request", "stop"),
        ] {
            let start = Instant::now();
            let at = |seconds| start + Duration::from_secs(seconds);
            let mut comments = SentComments::typed(start);

            assert!(!comments.hear(&hook(asks)));
            assert_eq!(comments.due(at(100), WITHIN), Due::Nothing);
            assert!(!comments.hear(&hook(answered)));

            assert_eq!(comments.due(at(104), WITHIN), Due::Enter, "{asks}");
            assert_eq!(comments.due(at(105), WITHIN), Due::GiveUp, "{asks}");
        }
    }

    #[test]
    fn qa_comments_left_to_a_person_are_never_due_and_still_taken() {
        let start = Instant::now();
        let mut comments = SentComments::typed(start);
        comments.leave();

        assert_eq!(
            comments.due(start + Duration::from_secs(900), WITHIN),
            Due::Nothing
        );
        assert!(comments.hear(&hook("user-prompt-submit")));
    }
}
