//! Review comments typed into a run's terminal, until Claude Code takes them
//! (#510). The terminal taking the bytes says nothing: the Enter can be lost.

use std::time::{Duration, Instant};

use pb_harness::claude_code::{is_notification, is_slash_command};
use pb_proto::RunHookParams;

use super::conductor::ENTER_AGAIN;

/// What typed comments are due for.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Due {
    Nothing,
    /// Another Enter.
    Enter,
    /// Claude Code didn't take them, or waits on a dialog in front of them.
    GiveUp,
}

/// Comments that wait for their `UserPromptSubmit`.
#[derive(Debug)]
pub(super) struct SentComments {
    at: Instant,
    entered: Instant,
    /// Claude Code asked a permission or a question: an Enter would answer it,
    /// and no ask in the queue tells of it, since the run isn't live.
    asked: bool,
    /// A person typed since: they see the terminal, and what is in the input
    /// box is theirs to send.
    left: bool,
    /// They are a slash command: `/model` fires no hook and opens a picker,
    /// where an Enter would pick for the person.
    command: bool,
}

impl SentComments {
    pub(super) fn typed(comments: &str, now: Instant) -> Self {
        Self {
            at: now,
            entered: now,
            asked: false,
            left: false,
            command: is_slash_command(comments),
        }
    }

    /// Takes what a hook tells. Whether it says Claude Code took the comments.
    pub(super) fn hear(&mut self, hook: &RunHookParams) -> bool {
        match hook.event.as_str() {
            // Claude Code's own, as a background task ends, is nobody's.
            "user-prompt-submit" => {
                return !hook.payload["prompt"].as_str().is_some_and(is_notification);
            }
            "permission-request" | "question" => self.asked = true,
            _ => {}
        }
        false
    }

    /// A client's interrupt was sent as Esc at `now`. The next Enter keeps its
    /// distance: right behind an Esc it reads as Alt+Enter, a new line.
    pub(super) fn interrupted(&mut self, now: Instant) {
        self.entered = now;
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
        if self.asked || now.duration_since(self.at) >= within {
            return Due::GiveUp;
        }
        if !self.command && now.duration_since(self.entered) >= ENTER_AGAIN {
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
        let mut comments = SentComments::typed("rename X", start);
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
    fn a_command_gets_no_enter_and_gives_up_on_time() {
        let start = Instant::now();
        let mut comments = SentComments::typed("/model", start);
        let mut due = |ms| comments.due(start + Duration::from_millis(ms), WITHIN);

        assert_eq!(due(2_000), Due::Nothing, "an Enter would pick a model");
        assert_eq!(due(4_999), Due::Nothing);
        assert_eq!(due(5_000), Due::GiveUp);
    }

    #[test]
    fn comments_that_start_with_a_path_get_their_enter() {
        let start = Instant::now();
        let mut comments = SentComments::typed("/usr/local is wrong", start);

        assert_eq!(comments.due(start + ENTER_AGAIN, WITHIN), Due::Enter);
    }

    #[test]
    fn a_permission_or_a_question_gives_up_at_once() {
        for asks in ["permission-request", "question"] {
            // A tool that ran beside it doesn't say that it was answered.
            for beside in ["post-tool-use", "post-tool-use-failure", "stop"] {
                let start = Instant::now();
                let mut comments = SentComments::typed("rename X", start);

                assert!(!comments.hear(&hook(asks)));
                assert!(!comments.hear(&hook(beside)));

                assert_eq!(comments.due(start, WITHIN), Due::GiveUp, "{asks}");
            }
        }
    }

    #[test]
    fn a_permission_asked_of_a_person_who_typed_is_left_to_them() {
        let start = Instant::now();
        let mut comments = SentComments::typed("rename X", start);

        assert!(!comments.hear(&hook("permission-request")));
        comments.leave();

        let later = start + Duration::from_secs(900);
        assert_eq!(comments.due(later, WITHIN), Due::Nothing);
    }

    // Esc and an Enter right behind it read as Alt+Enter: a new line.
    #[test]
    fn an_interrupt_puts_off_the_next_enter_and_not_the_giving_up() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut comments = SentComments::typed("rename X", start);

        comments.interrupted(at(1_999));

        assert_eq!(comments.due(at(2_000), WITHIN), Due::Nothing);
        assert_eq!(comments.due(at(3_999), WITHIN), Due::Enter);
        assert_eq!(comments.due(at(5_000), WITHIN), Due::GiveUp);
    }

    #[test]
    fn qa_comments_left_to_a_person_are_never_due_and_still_taken() {
        let start = Instant::now();
        let mut comments = SentComments::typed("rename X", start);
        comments.leave();

        assert_eq!(
            comments.due(start + Duration::from_secs(900), WITHIN),
            Due::Nothing
        );
        assert!(comments.hear(&hook("user-prompt-submit")));
    }

    // Every order of an interrupt, a tool that ran and a look, at every 500 ms:
    // no Enter within 2 s of an Esc or an Enter, and the giving up on time.
    #[test]
    fn qa_no_order_of_interrupts_hurries_an_enter_or_puts_off_the_giving_up() {
        for order in 0..3_u32.pow(9) {
            let start = Instant::now();
            let mut comments = SentComments::typed("rename X", start);
            let mut pressed = start;
            for (step, half_seconds) in (1..=9_u32).enumerate() {
                let now = start + Duration::from_millis(500) * half_seconds;
                match order / 3_u32.pow(u32::try_from(step).expect("small")) % 3 {
                    0 => {
                        comments.interrupted(now);
                        pressed = now;
                    }
                    1 => assert!(!comments.hear(&hook("post-tool-use"))),
                    _ => {}
                }
                match comments.due(now, WITHIN) {
                    Due::Enter => {
                        assert!(now - pressed >= ENTER_AGAIN, "order {order}");
                        pressed = now;
                    }
                    Due::Nothing => assert!(now - pressed < ENTER_AGAIN, "order {order}"),
                    Due::GiveUp => panic!("too early, order {order}"),
                }
            }
            assert_eq!(comments.due(start + WITHIN, WITHIN), Due::GiveUp);
        }
    }
}
