//! The engine's shape (D11): an aggregate decides events from a command and
//! folds events into state. Nothing here performs I/O.

#[cfg(test)]
pub(crate) mod testing;

/// A pure aggregate: decides events from a command, folds events into state.
/// No I/O; time and IDs arrive in commands.
pub trait Decider {
    type State;
    type Command;
    type Event;
    type Error;

    /// The events a command produces against the current state, or why it is rejected.
    fn decide(state: &Self::State, cmd: &Self::Command) -> Result<Vec<Self::Event>, Self::Error>;

    /// The state after one event.
    fn evolve(state: Self::State, event: &Self::Event) -> Self::State;

    /// The state before any event.
    fn initial() -> Self::State;
}
