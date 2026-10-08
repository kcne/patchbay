//! Domain types, workflow model and validation, Patch decider, autonomy rules. No I/O.

// A pure core returns errors; it never panics.
#![cfg_attr(not(test), deny(clippy::unreachable, clippy::panic))]

mod decider;
mod domain;
mod error;
mod ids;
mod patch;
mod workflow;

pub use decider::Decider;
pub use domain::{
    AcpName, AskKind, Autonomy, CustomOutcome, HarnessId, Outcome, PatchStatus, StepKind,
};
pub use error::ParseError;
pub use ids::{AskId, EdgeId, LaneId, PatchId, RepoId, RunNumber, StepId, TerminalId, WorkflowId};
pub use patch::{
    Branch, Brief, EventReadError, Patch, PatchCommand, PatchError, PatchEvent, PatchName,
    PatchState, TerminalKind,
};
pub use workflow::{
    AgentStep, Devices, Diagnostic, DiagnosticId, Edge, Effort, FanoutMode, FanoutStep,
    HandoffSpec, Join, LaneSpec, LanesFrom, Layout, MergeBy, OnConflict, OnLaneFail, Permissions,
    Picker, Review, ReviewScope, Reviewer, RouteStep, Severity, ShellStep, Step, ValidWorkflow,
    Verdict, Workflow, WorkflowError, WorkflowFingerprint, workflow_schema,
};
