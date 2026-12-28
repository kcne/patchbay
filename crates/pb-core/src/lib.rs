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
    TerminalKind,
};
pub use error::ParseError;
pub use ids::{
    AskId, CommitSha, EdgeId, HandoffSha, LaneId, PatchId, PhaseNumber, RepoId, RunKey, RunNumber,
    RunSegment, SessionId, SkillName, SkillRef, SkillSource, StepId, TerminalId, WorkflowId,
};
pub use patch::{
    Action, ActionTaken, Branch, Brief, By, Cleanup, CloseReason, Continuation, CurrentRun, Driver,
    DriverKind, EventReadError, HandoffCheck, HandoffRef, MAX_TITLE_CHARS, Origin, Patch,
    PatchCommand, PatchError, PatchEvent, PatchName, PatchState, PatchSummary, PatchTerminal,
    PatchTitle, PatchWant, Resolution, ReviewAnswer, RunPhase, RunSummary, SessionOf, SpawnedBy,
    Via, WantKind, Why, WorkdirSpec, handoff_path,
};
pub use workflow::{
    AgentStep, ConductorSpec, Devices, Diagnostic, DiagnosticId, Edge, EdgeSession, Effort,
    FanoutMode, FanoutStep, HandoffSpec, Join, LaneSpec, LanesFrom, Layout, MergeBy, Milestone,
    OnConflict, OnLaneFail, PermissionRule, Permissions, Picker, Review, ReviewScope, Reviewer,
    RouteStep, Severity, ShellStep, Step, StepMode, ValidWorkflow, Verdict, Workflow,
    WorkflowError, WorkflowFingerprint, workflow_schema,
};
