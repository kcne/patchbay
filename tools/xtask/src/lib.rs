//! Repo checks for the Patchbay workspace, run by CI, `just` and the agent hooks.
//!
//! Each check is a pure function over [`workspace::Member`]s so it can be tested
//! against fixtures; `main.rs` loads the real workspace and prints the result.

pub mod check_draft;
pub mod deps;
pub mod gate;
pub mod green;
pub mod ledger;
pub mod licence;
pub mod lock;
pub mod packet;
pub mod ready;
pub mod schema;
pub mod ship;
pub mod test_programs;
pub mod tests_first;
pub mod touched;
pub mod vt;
pub mod workspace;
