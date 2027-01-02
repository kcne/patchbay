//! A terminal run's turn that an API error ended (#423): the session is told
//! to `continue`, after a wait that grows, until a turn finishes, a person
//! takes over, or it has failed too often.

use std::time::{Duration, Instant};

use pb_harness::claude_code::{Recovery, api_error};
use pb_proto::RunHookParams;

use super::sent::{Due, SentComments};
use crate::carry::Dialog;

/// What the daemon types into a session an API error cut off.
pub(super) const CONTINUE: &str = "continue";

/// The waits before each `continue`; one more failure than these is the
/// person's.
pub(super) const WAITS: [Duration; 3] = [
    Duration::from_secs(10),
    Duration::from_secs(60),
    Duration::from_secs(300),
];

/// [`WAITS`], or the comma-separated milliseconds of `PATCHBAY_RETRY_WAITS_MS`
/// (tests make delays short).
pub(super) fn waits() -> Vec<Duration> {
    let told = std::env::var("PATCHBAY_RETRY_WAITS_MS").ok();
    told.and_then(|text| {
        text.split(',')
            .map(|ms| ms.parse().map(Duration::from_millis).ok())
            .collect()
    })
    .unwrap_or_else(|| WAITS.to_vec())
}

/// Why a run's terminal ends on an API error.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum GiveUp {
    /// A usage limit.
    Limit,
    /// Retrying can't help, or didn't; in words for the person.
    Ask(String),
}

/// What a waiting retry is due for.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    Nothing,
    /// Type [`CONTINUE`].
    Type,
    /// Another Enter: the terminal can lose one.
    Enter,
    GiveUp(GiveUp),
}

/// The retries of one run's terminal.
#[derive(Debug)]
pub(super) struct Retry {
    waits: Vec<Duration>,
    /// API errors since the last turn that finished.
    failed: usize,
    state: State,
}

#[derive(Debug, Default)]
enum State {
    /// Nothing to send.
    #[default]
    Idle,
    /// `continue` goes at `until`, for the error `said`.
    Waiting { until: Instant, said: String },
    /// `continue` is typed and waits for its `UserPromptSubmit`.
    Sent { sent: SentComments, said: String },
}

impl Retry {
    pub(super) fn new(waits: Vec<Duration>) -> Self {
        Self {
            waits,
            failed: 0,
            state: State::Idle,
        }
    }

    /// Takes what a hook tells at `now`.
    pub(super) fn hear(&mut self, hook: &RunHookParams, now: Instant) -> Option<GiveUp> {
        match hook.event.as_str() {
            "stop" => {
                self.failed = 0;
                self.state = State::Idle;
            }
            // A turn began, ours or not: the session goes on.
            "user-prompt-submit" => self.state = State::Idle,
            "stop-failure" => return self.fail(hook, now),
            _ => {}
        }
        None
    }

    fn fail(&mut self, hook: &RunHookParams, now: Instant) -> Option<GiveUp> {
        let error = api_error(&hook.payload);
        self.state = State::Idle;
        let on = format!("its turn ended on an API error ({})", error.said);
        match error.recovery {
            Recovery::Limit => return Some(GiveUp::Limit),
            Recovery::Retry => {}
            _ => return Some(GiveUp::Ask(on)),
        }
        let Some(wait) = self.waits.get(self.failed) else {
            // Errors, not `continue`s sent: a person can have taken over.
            let errors = self.failed + 1;
            return Some(GiveUp::Ask(format!(
                "{on}, error {errors} in a row with no turn finished"
            )));
        };
        self.failed += 1;
        self.state = State::Waiting {
            until: now + *wait,
            said: error.said,
        };
        None
    }

    /// Nothing more is sent for the last failure: a person typed or interrupted.
    pub(super) fn cancel(&mut self) {
        self.state = State::Idle;
    }

    /// What is due at `now`, for a `continue` that gets `within` to be taken.
    /// Nothing while an ask of the run's waits, and no Enter beside a dialog
    /// no ask tells of: it would answer it.
    pub(super) fn due(&mut self, now: Instant, within: Duration, dialog: Dialog) -> Step {
        if dialog == Dialog::Asked {
            if let State::Sent { sent, .. } = &mut self.state {
                *sent = SentComments::typed(CONTINUE, now);
            }
            return Step::Nothing;
        }
        match &mut self.state {
            State::Waiting { until, said } if now >= *until => {
                let said = std::mem::take(said);
                let sent = SentComments::typed(CONTINUE, now);
                self.state = State::Sent { sent, said };
                Step::Type
            }
            State::Sent { sent, said } => match sent.due(now, within) {
                Due::Enter if dialog == Dialog::None => Step::Enter,
                Due::GiveUp => {
                    let why =
                        format!("claude didn't take `{CONTINUE}` after an API error ({said})");
                    self.state = State::Idle;
                    Step::GiveUp(GiveUp::Ask(why))
                }
                Due::Enter | Due::Nothing => Step::Nothing,
            },
            _ => Step::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use pb_proto::HarnessId;
    use serde_json::json;

    use super::*;

    const WAIT: Duration = Duration::from_secs(10);
    const WITHIN: Duration = Duration::from_secs(30);

    fn retry() -> Retry {
        Retry::new(vec![WAIT])
    }

    fn hook(event: &str, error: &str) -> RunHookParams {
        RunHookParams::new(HarnessId::ClaudeCode, event, json!({"error": error}))
    }

    fn failed() -> RunHookParams {
        hook("stop-failure", "server_error")
    }

    #[test]
    fn continue_is_typed_only_after_its_wait() {
        let (mut retry, now) = (retry(), Instant::now());

        retry.hear(&failed(), now);

        assert_eq!(retry.due(now, WITHIN, Dialog::None), Step::Nothing);
        assert_eq!(retry.due(now + WAIT, WITHIN, Dialog::None), Step::Type);
        assert_eq!(retry.due(now + WAIT, WITHIN, Dialog::None), Step::Nothing);
    }

    #[test]
    fn a_cancelled_retry_types_nothing() {
        let (mut retry, now) = (retry(), Instant::now());
        retry.hear(&failed(), now);

        retry.cancel();

        assert_eq!(retry.due(now + WAIT, WITHIN, Dialog::None), Step::Nothing);
    }

    #[test]
    fn a_turn_that_began_by_itself_is_not_typed_into() {
        let (mut retry, now) = (retry(), Instant::now());
        retry.hear(&failed(), now);

        retry.hear(&hook("user-prompt-submit", ""), now);

        assert_eq!(retry.due(now + WAIT, WITHIN, Dialog::None), Step::Nothing);
    }

    #[test]
    fn one_failure_more_than_the_waits_is_the_persons() {
        let (mut retry, now) = (retry(), Instant::now());
        assert_eq!(retry.hear(&failed(), now), None);

        let gave_up = retry.hear(&failed(), now);

        assert!(matches!(gave_up, Some(GiveUp::Ask(said)) if said.contains("server_error")));
    }

    #[test]
    fn a_continue_that_is_not_taken_gets_enter_again_then_an_ask() {
        let (mut retry, now) = (retry(), Instant::now());
        retry.hear(&failed(), now);
        assert_eq!(retry.due(now + WAIT, WITHIN, Dialog::None), Step::Type);

        let entered = retry.due(now + WAIT + WITHIN / 2, WITHIN, Dialog::None);
        let gave_up = retry.due(now + WAIT + WITHIN, WITHIN, Dialog::None);

        assert_eq!(entered, Step::Enter);
        assert!(
            matches!(gave_up, Step::GiveUp(GiveUp::Ask(_))),
            "{gave_up:?}"
        );
    }

    #[test]
    fn nothing_is_sent_while_an_ask_waits() {
        let (mut retry, now) = (retry(), Instant::now());
        retry.hear(&failed(), now);

        let waiting = retry.due(now + WAIT, WITHIN, Dialog::Asked);
        let settled = retry.due(now + WAIT, WITHIN, Dialog::None);

        assert_eq!((waiting, settled), (Step::Nothing, Step::Type));
    }

    #[test]
    fn a_typed_continue_gets_no_enter_while_an_ask_waits() {
        let (mut retry, now) = (retry(), Instant::now());
        retry.hear(&failed(), now);
        assert_eq!(retry.due(now + WAIT, WITHIN, Dialog::None), Step::Type);

        let waiting = retry.due(now + WAIT + WITHIN, WITHIN, Dialog::Asked);
        let settled = retry.due(now + WAIT + WITHIN, WITHIN, Dialog::None);

        // Its time to be taken starts over once the ask is settled.
        assert_eq!((waiting, settled), (Step::Nothing, Step::Nothing));
    }

    #[test]
    fn beside_a_dialog_with_no_ask_continue_is_typed_but_gets_no_enter() {
        let (mut retry, now) = (retry(), Instant::now());
        retry.hear(&failed(), now);

        let typed = retry.due(now + WAIT, WITHIN, Dialog::Unanswered);
        let later = retry.due(now + WAIT + WITHIN / 2, WITHIN, Dialog::Unanswered);
        let gave_up = retry.due(now + WAIT + WITHIN, WITHIN, Dialog::Unanswered);

        assert_eq!((typed, later), (Step::Type, Step::Nothing));
        assert!(
            matches!(gave_up, Step::GiveUp(GiveUp::Ask(_))),
            "{gave_up:?}"
        );
    }
}
