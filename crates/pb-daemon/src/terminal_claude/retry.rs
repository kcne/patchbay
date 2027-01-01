//! A terminal run's turn that an API error ended (#423): the session is told
//! to `continue`, after a wait that grows, until a turn finishes, a person
//! takes over, or it has failed too often.

use std::time::{Duration, Instant};

use pb_proto::RunHookParams;

/// What the daemon types into a session an API error cut off.
pub(super) const CONTINUE: &str = "continue";

/// The waits before each `continue`; one more failure than these is the
/// person's.
pub(super) const WAITS: [Duration; 3] = [
    Duration::from_secs(10),
    Duration::from_secs(60),
    Duration::from_secs(300),
];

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
}

impl Retry {
    pub(super) fn new(waits: Vec<Duration>) -> Self {
        Self { waits }
    }

    /// Takes what a hook tells at `now`.
    pub(super) fn hear(&mut self, _hook: &RunHookParams, _now: Instant) -> Option<GiveUp> {
        todo!()
    }

    /// Nothing more is sent for the last failure: a person typed or interrupted.
    pub(super) fn cancel(&mut self) {
        todo!()
    }

    /// What is due at `now`, for a `continue` that gets `within` to be taken.
    pub(super) fn due(&mut self, _now: Instant, _within: Duration) -> Step {
        todo!()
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

        assert_eq!(retry.due(now, WITHIN), Step::Nothing);
        assert_eq!(retry.due(now + WAIT, WITHIN), Step::Type);
        assert_eq!(retry.due(now + WAIT, WITHIN), Step::Nothing);
    }

    #[test]
    fn a_cancelled_retry_types_nothing() {
        let (mut retry, now) = (retry(), Instant::now());
        retry.hear(&failed(), now);

        retry.cancel();

        assert_eq!(retry.due(now + WAIT, WITHIN), Step::Nothing);
    }

    #[test]
    fn a_turn_that_began_by_itself_is_not_typed_into() {
        let (mut retry, now) = (retry(), Instant::now());
        retry.hear(&failed(), now);

        retry.hear(&hook("user-prompt-submit", ""), now);

        assert_eq!(retry.due(now + WAIT, WITHIN), Step::Nothing);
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
        assert_eq!(retry.due(now + WAIT, WITHIN), Step::Type);

        let entered = retry.due(now + WAIT + WITHIN / 2, WITHIN);
        let gave_up = retry.due(now + WAIT + WITHIN, WITHIN);

        assert_eq!(entered, Step::Enter);
        assert!(
            matches!(gave_up, Step::GiveUp(GiveUp::Ask(_))),
            "{gave_up:?}"
        );
    }
}
