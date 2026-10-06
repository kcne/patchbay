//! Validating a workflow's graph into the diagnostics the editor shows (D22).

use super::{Edge, Workflow};
use crate::{EdgeId, Outcome, StepId};

/// One result of validating a workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Stable code the editor keys on.
    pub id: DiagnosticId,
    /// Error, warning or info.
    pub severity: Severity,
    /// What is wrong, in words for the editor.
    pub message: String,
    /// The step it is about, if any.
    pub step: Option<StepId>,
}

/// How much a diagnostic matters; only errors stop a workflow from running.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// The workflow can't run.
    Error,
    /// The workflow runs, but probably not as meant.
    Warning,
    /// Worth knowing.
    Info,
}

/// Which check a diagnostic comes from.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagnosticId {
    /// `start` names no step.
    MissingStart,
    /// Two steps share an id.
    DuplicateStep,
    /// An edge names a step that doesn't exist.
    UnknownStep,
    /// An edge routes on an outcome its source step can't end with.
    OutcomeNotForKind,
    /// No path from start reaches the step.
    Unreachable,
    /// A loop edge has no `loop_cap`.
    LoopWithoutCap,
    /// A route step has fewer than two outgoing edges.
    RouteNeedsTwoOuts,
    /// An edge leaving a route step names no custom outcome.
    RouteEdgeWithoutOutcome,
    /// A fan-out has no pick or merge step that closes it.
    FanoutNotClosed,
    /// Every reachable step has an outgoing edge.
    NoEnd,
    /// A step ships work on a path with no review step.
    ShipWithoutReview,
    /// A step can fail and has no `fail` edge.
    UnroutedFail,
}

/// A workflow whose graph passed validation: every edge joins known steps,
/// routes on an outcome its source can end with, and every loop edge has a cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidWorkflow {
    workflow: Workflow,
    loop_edges: Vec<EdgeId>,
    diagnostics: Vec<Diagnostic>,
}

impl Workflow {
    /// Checks the workflow; Err holds every diagnostic when any is an error.
    pub fn validate(self) -> Result<ValidWorkflow, Vec<Diagnostic>> {
        todo!()
    }
}

impl ValidWorkflow {
    /// The workflow that was validated.
    pub fn workflow(&self) -> &Workflow {
        &self.workflow
    }

    /// The warnings and infos the editor shows.
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// The loop edges, in DFS order.
    pub fn loop_edges(&self) -> &[EdgeId] {
        &self.loop_edges
    }

    /// The edge leaving `step` on `outcome`, if any.
    pub fn outgoing(&self, _step: &StepId, _outcome: &Outcome) -> Option<&Edge> {
        todo!()
    }
}
