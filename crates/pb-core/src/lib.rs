//! Domain types, workflow model and validation, Patch decider, autonomy rules. No I/O.

// A pure core returns errors; it never panics.
#![cfg_attr(not(test), deny(clippy::unreachable, clippy::panic))]

mod config;
mod decider;
mod domain;
mod error;
mod ids;
mod patch;
mod workflow;

pub use config::{RepoConfig, RepoConfigError, ScriptTimeout, WorkdirEnv};
pub use decider::Decider;
pub use domain::{
    AcpName, AskKind, Autonomy, CustomOutcome, HarnessId, Outcome, PatchStatus, Port, StepKind,
};
pub use error::ParseError;
pub use ids::{
    AskId, CommitSha, EdgeId, HandoffSha, LaneId, PatchId, RepoId, RunKey, RunNumber, RunSegment,
    SessionId, SkillName, StepId, SweepNumber, TerminalId, WorkflowId,
};
pub use patch::{
    Action, ActionTaken, Branch, Brief, By, Cleanup, Driver, EventReadError, HandoffCheck,
    HandoffRef, Origin, Patch, PatchCommand, PatchError, PatchEvent, PatchName, PatchState,
    PatchWant, Resolution, Resume, ReviewAnswer, SpawnedBy, Via, WantKind, Why, WorkdirSpec,
    handoff_path,
};
pub use workflow::{
    AgentStep, Devices, Diagnostic, DiagnosticId, Edge, EdgeSession, Effort, FanoutMode,
    FanoutStep, HandoffSpec, Join, LaneSpec, LanesFrom, Layout, MergeBy, OnConflict, OnLaneFail,
    PermissionRule, Permissions, Picker, Review, ReviewScope, Reviewer, RouteStep, Severity,
    ShellStep, Step, ValidWorkflow, Verdict, Workflow, WorkflowError, WorkflowFingerprint,
    workflow_schema,
};
