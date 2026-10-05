//! Repo checks for the Patchbay workspace, run by CI, `just` and the agent hooks.
//!
//! Each check is a pure function over [`workspace::Member`]s so it can be tested
//! against fixtures; `main.rs` loads the real workspace and prints the result.

pub mod licence;
pub mod ship;
pub mod touched;
pub mod workspace;
