//! Domain types, workflow model and validation, Patch decider, autonomy rules. No I/O.

mod domain;
mod error;
mod ids;

pub use domain::{
    AcpName, AskKind, Autonomy, CustomOutcome, HarnessId, Outcome, PatchStatus, StepKind,
};
pub use error::ParseError;
pub use ids::{AskId, EdgeId, LaneId, PatchId, RepoId, RunNumber, StepId, TerminalId, WorkflowId};
