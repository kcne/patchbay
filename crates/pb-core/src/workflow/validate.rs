//! Validating a workflow's graph into the diagnostics the editor shows (D22).

use std::collections::BTreeSet;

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
    ///
    /// When start is missing or an edge doesn't fit its steps, only those
    /// errors are reported: the graph checks would only add noise.
    pub fn validate(self) -> Result<ValidWorkflow, Vec<Diagnostic>> {
        let mut diagnostics = shape_errors(&self);
        let loop_edges = Vec::new();
        diagnostics.sort_by(|a, b| (a.severity, &a.step).cmp(&(b.severity, &b.step)));
        if diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error)
        {
            return Err(diagnostics);
        }
        Ok(ValidWorkflow {
            workflow: self,
            loop_edges,
            diagnostics,
        })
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

impl Diagnostic {
    fn new(id: DiagnosticId, severity: Severity, step: Option<&StepId>, message: String) -> Self {
        Self {
            id,
            severity,
            message,
            step: step.cloned(),
        }
    }

    fn error(id: DiagnosticId, step: Option<&StepId>, message: String) -> Self {
        Self::new(id, Severity::Error, step, message)
    }
}

/// The errors that make the graph meaningless: no start, two steps with one
/// id, edges into nothing, outcomes a step can't end with.
fn shape_errors(workflow: &Workflow) -> Vec<Diagnostic> {
    let mut errors = Vec::new();
    if workflow.step(&workflow.start).is_none() {
        errors.push(Diagnostic::error(
            DiagnosticId::MissingStart,
            None,
            format!("start names `{}`, which is not a step", workflow.start),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut reported = BTreeSet::new();
    for step in &workflow.steps {
        if !seen.insert(step.id()) && reported.insert(step.id()) {
            errors.push(Diagnostic::error(
                DiagnosticId::DuplicateStep,
                Some(step.id()),
                format!("more than one step has the id `{}`", step.id()),
            ));
        }
    }
    for edge in &workflow.edges {
        errors.extend(edge_errors(workflow, edge));
    }
    errors
}

/// An edge's unknown steps, and an `on` its source can't end with.
fn edge_errors(workflow: &Workflow, edge: &Edge) -> Vec<Diagnostic> {
    let mut errors = Vec::new();
    for end in [&edge.from, &edge.to] {
        if workflow.step(end).is_none() {
            errors.push(Diagnostic::error(
                DiagnosticId::UnknownStep,
                Some(&edge.from),
                format!(
                    "the edge {} → {} names `{end}`, which is not a step",
                    edge.from, edge.to
                ),
            ));
        }
    }
    if let (Some(from), Some(on)) = (workflow.step(&edge.from), &edge.on)
        && !from.kind().ends_with(on)
    {
        errors.push(Diagnostic::error(
            DiagnosticId::OutcomeNotForKind,
            Some(&edge.from),
            format!("a {} step never ends with `{on}`", from.kind()),
        ));
    }
    errors
}
