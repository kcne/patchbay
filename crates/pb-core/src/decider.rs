//! The engine's shape (D11): an aggregate decides events from a command,
//! folds events into state, and says what must be true now. Nothing here
//! performs I/O.

#[cfg(test)]
pub(crate) mod testing;

/// A pure aggregate: decides events from a command, folds events into state,
/// and says what must be true now. No I/O; time and IDs arrive in commands.
pub trait Decider {
    type State;
    type Command;
    type Event;
    type Want;
    type Error;

    /// The events a command produces against the current state, or why it is rejected.
    fn decide(state: &Self::State, cmd: &Self::Command) -> Result<Vec<Self::Event>, Self::Error>;

    /// The state after one event.
    fn evolve(state: Self::State, event: &Self::Event) -> Self::State;

    /// What must be true now; the daemon makes each one true, harmlessly if
    /// it already is, and reports back through commands (D11).
    fn wants(state: &Self::State) -> Vec<Self::Want>;

    /// The state before any event.
    fn initial() -> Self::State;
}
