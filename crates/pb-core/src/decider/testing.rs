//! Given/when/then for deciders: `given(events).when(cmd).then(expected)`,
//! and `.then_wants(expected)` after `given` or `then`.

use std::fmt::Debug;

use super::Decider;

/// Wants a decider holds for a state's whole life, such as the patch's
/// Conductor (D53): `then_wants` leaves them out unless the expected list
/// names one, so a test lists only the wants it is about.
pub(crate) trait StandingWants: Decider {
    /// Whether `want` is a standing want; none by default.
    fn standing(_want: &Self::Want) -> bool {
        false
    }
}

/// The state built from prior events, waiting for a command.
pub(crate) struct Given<D: Decider> {
    state: D::State,
}

/// What `decide` returned for the command, and the state it was decided on.
pub(crate) struct When<D: Decider> {
    state: D::State,
    result: Result<Vec<D::Event>, D::Error>,
}

/// The state after the decided events, for checking its wants.
pub(crate) struct Then<D: Decider> {
    state: D::State,
}

/// Folds `events` through `D::evolve`, starting from `D::initial()`.
pub(crate) fn given<D: Decider>(events: impl IntoIterator<Item = D::Event>) -> Given<D> {
    let state = events
        .into_iter()
        .fold(D::initial(), |state, event| D::evolve(state, &event));
    Given { state }
}

impl<D: StandingWants> Given<D> {
    /// Runs `D::decide` for `cmd` against the given state.
    pub(crate) fn when(self, cmd: D::Command) -> When<D> {
        let result = D::decide(&self.state, &cmd);
        When {
            state: self.state,
            result,
        }
    }

    /// Panics with a per-index diff unless the given state wants exactly these.
    #[track_caller]
    pub(crate) fn then_wants(self, expected: impl IntoIterator<Item = D::Want>)
    where
        D::Want: PartialEq + Debug,
    {
        assert_wants::<D>(&self.state, expected);
    }
}

impl<D: Decider> When<D>
where
    D::Event: PartialEq + Debug,
    D::Error: PartialEq + Debug,
{
    /// Panics with a per-index event diff unless `decide` returned exactly
    /// these events; else folds them, so `then_wants` can follow.
    #[track_caller]
    pub(crate) fn then(self, expected: impl IntoIterator<Item = D::Event>) -> Then<D> {
        let actual = match self.result {
            Ok(events) => events,
            Err(error) => panic!("expected events, but decide rejected the command: {error:?}"),
        };
        let expected: Vec<D::Event> = expected.into_iter().collect();
        let diff = diff_lines("event", &expected, &actual);
        if !diff.is_empty() {
            panic!("decide returned other events:\n{}", diff.join("\n"));
        }
        let state = actual
            .iter()
            .fold(self.state, |state, event| D::evolve(state, event));
        Then { state }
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

impl<D: StandingWants> Then<D>
where
    D::Want: PartialEq + Debug,
{
    /// Panics with a per-index diff unless the state after the events wants exactly these.
    #[track_caller]
    pub(crate) fn then_wants(self, expected: impl IntoIterator<Item = D::Want>) {
        assert_wants::<D>(&self.state, expected);
    }
}

#[track_caller]
fn assert_wants<D: StandingWants>(state: &D::State, expected: impl IntoIterator<Item = D::Want>)
where
    D::Want: PartialEq + Debug,
{
    let expected: Vec<D::Want> = expected.into_iter().collect();
    let mut actual = D::wants(state);
    if !expected.iter().any(D::standing) {
        actual.retain(|want| !D::standing(want));
    }
    let diff = diff_lines("want", &expected, &actual);
    if !diff.is_empty() {
        panic!("wants returned other wants:\n{}", diff.join("\n"));
    }
}

/// One line per index where the items differ; indexes count from 0.
fn diff_lines<E: PartialEq + Debug>(item: &str, expected: &[E], actual: &[E]) -> Vec<String> {
    let len = expected.len().max(actual.len());
    (0..len)
        .filter_map(|i| match (expected.get(i), actual.get(i)) {
            (Some(e), Some(a)) if e == a => None,
            (Some(e), Some(a)) => Some(format!("  {item} {i}: expected {e:?}, got {a:?}")),
            (Some(e), None) => Some(format!("  {item} {i}: missing {e:?}")),
            (None, Some(a)) => Some(format!("  {item} {i}: unexpected {a:?}")),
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

    /// At its cap, the counter wants a reset.
    #[derive(Debug, Clone, PartialEq)]
    enum Want {
        Reset,
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Error {
        TooBig,
        AlreadyZero,
    }

    const CAP: u32 = 10;

    impl StandingWants for Counter {}

    impl Decider for Counter {
        type State = u32;
        type Command = Command;
        type Event = Event;
        type Want = Want;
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

        fn wants(state: &u32) -> Vec<Want> {
            if *state == CAP {
                vec![Want::Reset]
            } else {
                vec![]
            }
        }

        fn initial() -> u32 {
            0
        }
    }

    fn panic_message<R>(f: impl FnOnce() -> R) -> String {
        let Err(payload) = catch_unwind(AssertUnwindSafe(f)) else {
            panic!("expected a panic");
        };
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

    #[test]
    fn then_passes_when_both_expected_and_actual_are_empty() {
        given::<Counter>([]).when(Command::Add(vec![])).then([]);
    }

    #[test]
    fn then_lists_every_actual_event_as_unexpected_when_none_expected() {
        let message =
            panic_message(|| given::<Counter>([]).when(Command::Add(vec![1, 2])).then([]));

        assert!(
            message.contains("event 0: unexpected Added(1)"),
            "{message}"
        );
        assert!(
            message.contains("event 1: unexpected Added(2)"),
            "{message}"
        );
    }

    #[test]
    fn then_lists_every_expected_event_as_missing_when_none_returned() {
        let message = panic_message(|| {
            given::<Counter>([])
                .when(Command::Add(vec![]))
                .then([Event::Added(1), Event::WasReset])
        });

        assert!(message.contains("event 0: missing Added(1)"), "{message}");
        assert!(message.contains("event 1: missing WasReset"), "{message}");
    }

    #[test]
    fn then_lists_each_differing_index_and_skips_equal_ones() {
        let message = panic_message(|| {
            given::<Counter>([])
                .when(Command::Add(vec![1, 2, 3, 4]))
                .then([Event::Added(9), Event::Added(2), Event::Added(8)])
        });

        assert!(
            message.contains("event 0: expected Added(9), got Added(1)"),
            "{message}"
        );
        assert!(!message.contains("event 1"), "{message}");
        assert!(
            message.contains("event 2: expected Added(8), got Added(3)"),
            "{message}"
        );
        assert!(
            message.contains("event 3: unexpected Added(4)"),
            "{message}"
        );
    }

    #[test]
    fn then_diff_shows_one_line_per_differing_index() {
        let message = panic_message(|| {
            given::<Counter>([]).when(Command::Add(vec![1, 2])).then([
                Event::Added(3),
                Event::Added(4),
                Event::WasReset,
            ])
        });

        let diff_lines = message.lines().filter(|l| l.contains("event ")).count();
        assert_eq!(diff_lines, 3, "{message}");
    }

    #[test]
    fn then_is_order_sensitive() {
        let message = panic_message(|| {
            given::<Counter>([])
                .when(Command::Add(vec![1, 2]))
                .then([Event::Added(2), Event::Added(1)])
        });

        assert!(
            message.contains("event 0: expected Added(2), got Added(1)"),
            "{message}"
        );
        assert!(
            message.contains("event 1: expected Added(1), got Added(2)"),
            "{message}"
        );
    }

    #[test]
    fn then_accepts_a_vec_of_expected_events() {
        given::<Counter>([])
            .when(Command::Add(vec![1]))
            .then(vec![Event::Added(1)]);
    }

    #[test]
    #[should_panic(expected = "rejected")]
    fn then_with_no_expected_events_still_panics_when_decide_rejects() {
        given::<Counter>([]).when(Command::Reset).then([]);
    }

    #[test]
    fn then_err_panics_when_decide_returns_no_events() {
        let message = panic_message(|| {
            given::<Counter>([])
                .when(Command::Add(vec![]))
                .then_err(Error::TooBig)
        });

        assert!(message.contains("TooBig"), "{message}");
        assert!(message.contains("[]"), "{message}");
    }

    #[test]
    fn given_with_no_events_starts_from_initial() {
        given::<Counter>([])
            .when(Command::Reset)
            .then_err(Error::AlreadyZero);
    }

    #[test]
    fn given_folds_events_in_order() {
        given::<Counter>([Event::Added(9), Event::WasReset])
            .when(Command::Reset)
            .then_err(Error::AlreadyZero);
        given::<Counter>([Event::WasReset, Event::Added(9)])
            .when(Command::Add(vec![2]))
            .then_err(Error::TooBig);
    }

    #[test]
    fn given_accepts_any_iterator_of_events() {
        let prior = vec![Event::Added(3), Event::Added(4)];

        given::<Counter>(prior.into_iter().filter(|e| *e != Event::Added(4)))
            .when(Command::Add(vec![7]))
            .then([Event::Added(7)]);
    }

    #[test]
    fn then_and_then_err_panics_point_at_the_calling_test() {
        use std::sync::{Arc, Mutex};

        // The panic hook is process-wide and other tests panic on purpose in
        // parallel threads: record only this thread, pass the rest through.
        let lines = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&lines);
        let this_thread = std::thread::current().id();
        let previous: Arc<dyn Fn(&std::panic::PanicHookInfo<'_>) + Send + Sync> =
            Arc::from(std::panic::take_hook());
        let forward = Arc::clone(&previous);
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().id() != this_thread {
                return forward(info);
            }
            if let Some(location) = info.location() {
                seen.lock()
                    .unwrap()
                    .push((location.file().to_string(), location.line()));
            }
        }));

        let when = given::<Counter>([]).when(Command::Add(vec![1]));
        let then_line = line!() + 1;
        let _ = catch_unwind(AssertUnwindSafe(|| when.then([Event::Added(2)])));
        let when = given::<Counter>([]).when(Command::Add(vec![1]));
        let then_err_line = line!() + 1;
        let _ = catch_unwind(AssertUnwindSafe(|| when.then_err(Error::TooBig)));

        std::panic::set_hook(Box::new(move |info| previous(info)));
        let lines = lines.lock().unwrap().clone();
        assert_eq!(
            lines,
            vec![
                (file!().to_string(), then_line),
                (file!().to_string(), then_err_line)
            ]
        );
    }

    #[test]
    fn then_wants_checks_the_state_after_the_decided_events() {
        given::<Counter>([Event::Added(4)])
            .when(Command::Add(vec![6]))
            .then([Event::Added(6)])
            .then_wants([Want::Reset]);
    }

    #[test]
    fn then_wants_works_without_a_command() {
        given::<Counter>([Event::Added(10)]).then_wants([Want::Reset]);
        given::<Counter>([Event::Added(9)]).then_wants([]);
    }

    #[test]
    fn then_wants_reports_a_want_diff_on_mismatch() {
        let message = panic_message(|| given::<Counter>([]).then_wants([Want::Reset]));

        assert!(message.contains("want 0: missing Reset"), "{message}");
    }
}
