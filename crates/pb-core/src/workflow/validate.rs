//! Validating a workflow's graph into the diagnostics the editor shows (D22).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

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
        let mut loop_edges = Vec::new();
        if diagnostics.is_empty()
            && let Some(graph) = Graph::new(&self)
        {
            loop_edges = graph.loop_edges();
            diagnostics.extend(graph.diagnostics(&loop_edges));
        }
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

    fn warning(id: DiagnosticId, step: Option<&StepId>, message: String) -> Self {
        Self::new(id, Severity::Warning, step, message)
    }

    fn info(id: DiagnosticId, step: Option<&StepId>, message: String) -> Self {
        Self::new(id, Severity::Info, step, message)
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

/// A workflow's steps as indexes into `workflow.steps`, with each step's
/// outgoing edges; built only once the shape checks pass.
struct Graph<'a> {
    workflow: &'a Workflow,
    start: usize,
    /// Per edge, the index of the step it enters.
    to: Vec<usize>,
    /// Per step, the indexes of its edges in the order the DFS visits them.
    outgoing: Vec<Vec<usize>>,
}

impl<'a> Graph<'a> {
    /// None when start or an edge's step is missing.
    fn new(workflow: &'a Workflow) -> Option<Self> {
        let index: BTreeMap<&StepId, usize> = workflow
            .steps
            .iter()
            .enumerate()
            .map(|(at, step)| (step.id(), at))
            .collect();
        let start = *index.get(&workflow.start)?;
        let mut to = Vec::with_capacity(workflow.edges.len());
        let mut outgoing = vec![Vec::new(); workflow.steps.len()];
        for (at, edge) in workflow.edges.iter().enumerate() {
            outgoing[*index.get(&edge.from)?].push(at);
            to.push(*index.get(&edge.to)?);
        }
        for edges in &mut outgoing {
            // Stable: equal ranks keep file order.
            edges.sort_by_key(|at| visit_rank(workflow, &workflow.edges[*at]));
        }
        Some(Self {
            workflow,
            start,
            to,
            outgoing,
        })
    }

    fn id(&self, step: usize) -> &'a StepId {
        self.workflow.steps[step].id()
    }

    /// Per step, whether a path from `from` reaches it without entering a
    /// step `blocked` refuses.
    fn reachable(&self, from: usize, blocked: impl Fn(usize) -> bool) -> Vec<bool> {
        let mut reached = vec![false; self.workflow.steps.len()];
        if blocked(from) {
            return reached;
        }
        reached[from] = true;
        let mut queue = VecDeque::from([from]);
        while let Some(step) = queue.pop_front() {
            for edge in &self.outgoing[step] {
                let next = self.to[*edge];
                if !reached[next] && !blocked(next) {
                    reached[next] = true;
                    queue.push_back(next);
                }
            }
        }
        reached
    }

    /// The edges a DFS from start finds entering a step still on its stack.
    ///
    /// Each step's edges are followed in `visit_rank` order: its default
    /// outcome, then other outcomes in file order, then `fail`.
    fn loop_edges(&self) -> Vec<EdgeId> {
        let mut on_stack = vec![false; self.workflow.steps.len()];
        let mut visited = vec![false; self.workflow.steps.len()];
        let mut loops = Vec::new();
        // Each entry is a step and how many of its edges are done.
        let mut stack = vec![(self.start, 0)];
        visited[self.start] = true;
        on_stack[self.start] = true;
        while let Some(&(step, done)) = stack.last() {
            let Some(&edge) = self.outgoing[step].get(done) else {
                on_stack[step] = false;
                stack.pop();
                continue;
            };
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            let next = self.to[edge];
            if on_stack[next] {
                loops.push(edge_id(edge));
            } else if !visited[next] {
                visited[next] = true;
                on_stack[next] = true;
                stack.push((next, 0));
            }
        }
        loops
    }

    /// Every check that needs the graph, given its loop edges.
    fn diagnostics(&self, loop_edges: &[EdgeId]) -> Vec<Diagnostic> {
        let reached = self.reachable(self.start, |_| false);
        let mut diagnostics = self.unreachable(&reached);
        diagnostics.extend(self.uncapped(loop_edges));
        diagnostics.extend(self.no_end(&reached));
        diagnostics
    }

    fn unreachable(&self, reached: &[bool]) -> Vec<Diagnostic> {
        (0..reached.len())
            .filter(|step| !reached[*step])
            .map(|step| {
                Diagnostic::error(
                    DiagnosticId::Unreachable,
                    Some(self.id(step)),
                    format!("no path from start reaches `{}`", self.id(step)),
                )
            })
            .collect()
    }

    fn uncapped(&self, loop_edges: &[EdgeId]) -> Vec<Diagnostic> {
        loop_edges
            .iter()
            .map(|id| &self.workflow.edges[id.get() as usize])
            .filter(|edge| edge.loop_cap.is_none())
            .map(|edge| {
                Diagnostic::error(
                    DiagnosticId::LoopWithoutCap,
                    Some(&edge.from),
                    format!("the loop edge {} → {} needs a loop_cap", edge.from, edge.to),
                )
            })
            .collect()
    }

    fn no_end(&self, reached: &[bool]) -> Option<Diagnostic> {
        let ends = (0..reached.len()).any(|step| reached[step] && self.outgoing[step].is_empty());
        (!ends).then(|| {
            Diagnostic::error(
                DiagnosticId::NoEnd,
                None,
                "every step leads on, so no patch can finish".to_string(),
            )
        })
    }
}

/// When the loop-finding DFS follows an edge among its step's edges: the
/// default outcome first (0), `fail` last (2), anything else between.
fn visit_rank(workflow: &Workflow, edge: &Edge) -> u8 {
    let outcome = workflow.edge_outcome(edge);
    let default = workflow
        .step(&edge.from)
        .and_then(|step| step.kind().default_outcome());
    if outcome.is_some() && outcome == default {
        0
    } else if outcome == Some(Outcome::Fail) {
        2
    } else {
        1
    }
}

fn edge_id(at: usize) -> EdgeId {
    // A workflow file never holds 2^32 edges.
    EdgeId::new(u32::try_from(at).unwrap_or(u32::MAX))
}
