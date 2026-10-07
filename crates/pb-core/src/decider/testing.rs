//! Given/when/then for deciders: `given(events).when(cmd).then(expected)`.

use std::fmt::Debug;

use super::Decider;

/// The state built from prior events, waiting for a command.
pub(crate) struct Given<D: Decider> {
    state: D::State,
}

/// What `decide` returned for the command.
pub(crate) struct When<D: Decider> {
    result: Result<Vec<D::Event>, D::Error>,
}

/// Folds `events` through `D::evolve`, starting from `D::initial()`.
pub(crate) fn given<D: Decider>(events: impl IntoIterator<Item = D::Event>) -> Given<D> {
    let state = events
        .into_iter()
        .fold(D::initial(), |state, event| D::evolve(state, &event));
    Given { state }
}

impl<D: Decider> Given<D> {
    /// Runs `D::decide` for `cmd` against the given state.
    pub(crate) fn when(self, cmd: D::Command) -> When<D> {
        When {
            result: D::decide(&self.state, &cmd),
        }
    }
}

impl<D: Decider> When<D>
where
    D::Event: PartialEq + Debug,
    D::Error: PartialEq + Debug,
{
    /// Panics with a per-index event diff unless `decide` returned exactly these events.
    #[track_caller]
    pub(crate) fn then(self, expected: impl IntoIterator<Item = D::Event>) {
        let actual = match self.result {
            Ok(events) => events,
            Err(error) => panic!("expected events, but decide rejected the command: {error:?}"),
        };
        let expected: Vec<D::Event> = expected.into_iter().collect();
        let diff = event_diff(&expected, &actual);
        if !diff.is_empty() {
            panic!("decide returned other events:\n{}", diff.join("\n"));
        }
    }

    /// Panics unless `decide` rejected the command with exactly this error.
    #[track_caller]
    pub(crate) fn then_err(self, expected: D::Error) {
        match self.result {
            Err(error) if error == expected => {}
            Err(error) => panic!("expected error {expected:?}, got {error:?}"),
            Ok(events) => panic!("expected error {expected:?}, but decide returned {events:?}"),
        }
    }
}

/// One line per index where the events differ; indexes count from 0.
fn event_diff<E: PartialEq + Debug>(expected: &[E], actual: &[E]) -> Vec<String> {
    let len = expected.len().max(actual.len());
    (0..len)
        .filter_map(|i| match (expected.get(i), actual.get(i)) {
            (Some(e), Some(a)) if e == a => None,
            (Some(e), Some(a)) => Some(format!("  event {i}: expected {e:?}, got {a:?}")),
            (Some(e), None) => Some(format!("  event {i}: missing {e:?}")),
            (None, Some(a)) => Some(format!("  event {i}: unexpected {a:?}")),
            (None, None) => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;

    /// A counter capped at 10: the smallest decider the helper can be tried on.
    struct Counter;

    #[derive(Debug, Clone, PartialEq)]
    enum Command {
        Add(Vec<u32>),
        Reset,
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Event {
        Added(u32),
        WasReset,
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Error {
        TooBig,
        AlreadyZero,
    }

    const CAP: u32 = 10;

    impl Decider for Counter {
        type State = u32;
        type Command = Command;
        type Event = Event;
        type Error = Error;

        fn decide(state: &u32, cmd: &Command) -> Result<Vec<Event>, Error> {
            match cmd {
                Command::Add(amounts) => {
                    if state + amounts.iter().sum::<u32>() > CAP {
                        return Err(Error::TooBig);
                    }
                    Ok(amounts.iter().map(|n| Event::Added(*n)).collect())
                }
                Command::Reset if *state == 0 => Err(Error::AlreadyZero),
                Command::Reset => Ok(vec![Event::WasReset]),
            }
        }

        fn evolve(state: u32, event: &Event) -> u32 {
            match event {
                Event::Added(n) => state + n,
                Event::WasReset => 0,
            }
        }

        fn initial() -> u32 {
            0
        }
    }

    fn panic_message(f: impl FnOnce()) -> String {
        let payload = catch_unwind(AssertUnwindSafe(f)).expect_err("expected a panic");
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default()
    }

    #[test]
    fn helper_reports_event_diff_on_mismatch() {
        let differs = || {
            given::<Counter>([])
                .when(Command::Add(vec![1, 2]))
                .then([Event::Added(1), Event::Added(3)])
        };
        let too_few = || {
            given::<Counter>([])
                .when(Command::Add(vec![1]))
                .then([Event::Added(1), Event::Added(4)])
        };
        let too_many = || {
            given::<Counter>([])
                .when(Command::Add(vec![1, 2, 5]))
                .then([Event::Added(1)])
        };

        let differs = panic_message(differs);
        let too_few = panic_message(too_few);
        let too_many = panic_message(too_many);

        assert!(
            differs.contains("event 1: expected Added(3), got Added(2)"),
            "{differs}"
        );
        assert!(!differs.contains("event 0"), "{differs}");
        assert!(too_few.contains("event 1: missing Added(4)"), "{too_few}");
        assert!(
            too_many.contains("event 1: unexpected Added(2)"),
            "{too_many}"
        );
        assert!(
            too_many.contains("event 2: unexpected Added(5)"),
            "{too_many}"
        );
    }

    #[test]
    fn helper_supports_error_expectation() {
        let wrong_error = || {
            given::<Counter>([])
                .when(Command::Reset)
                .then_err(Error::TooBig)
        };
        let accepted = || {
            given::<Counter>([])
                .when(Command::Add(vec![4]))
                .then_err(Error::TooBig)
        };

        given::<Counter>([])
            .when(Command::Reset)
            .then_err(Error::AlreadyZero);
        let wrong_error = panic_message(wrong_error);
        let accepted = panic_message(accepted);

        assert!(wrong_error.contains("TooBig"), "{wrong_error}");
        assert!(wrong_error.contains("AlreadyZero"), "{wrong_error}");
        assert!(accepted.contains("TooBig"), "{accepted}");
        assert!(accepted.contains("Added(4)"), "{accepted}");
    }

    #[test]
    fn then_passes_on_matching_events() {
        let when = given::<Counter>([Event::Added(2)]).when(Command::Add(vec![3, 4]));

        when.then([Event::Added(3), Event::Added(4)]);
    }

    #[test]
    #[should_panic(expected = "TooBig")]
    fn then_panics_with_error_when_decide_rejects() {
        let when = given::<Counter>([]).when(Command::Add(vec![11]));

        when.then([Event::Added(11)]);
    }

    #[test]
    fn given_folds_events_through_evolve_from_initial() {
        let near_cap = [
            Event::Added(5),
            Event::WasReset,
            Event::Added(4),
            Event::Added(5),
        ];

        let when = given::<Counter>(near_cap).when(Command::Add(vec![2]));

        when.then_err(Error::TooBig);
    }
}
