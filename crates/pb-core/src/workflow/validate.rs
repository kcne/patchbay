//! Validating a workflow's graph into the diagnostics the editor shows (D22).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroU32;

use super::{
    AgentStep, Edge, EdgeSession, Effort, FanoutMode, Join, Layout, Step, StepMode, Workflow,
};
use crate::{EdgeId, HarnessId, Outcome, StepId, WorkflowId};

/// A step's run cap when neither it nor its workflow sets one (D22).
const DEFAULT_MAX_RUNS: u32 = 3;

/// A workflow's phases in one patch when it sets no `max_phases` (D43).
const DEFAULT_MAX_PHASES: u32 = 1;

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

/// Which rule a diagnostic comes from.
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
    /// An edge with `session = "continue"` enters a step with no session
    /// (shell, fan-out).
    ContinueNeedsSession,
    /// A route step has fewer than two outgoing edges.
    RouteNeedsTwoOuts,
    /// An edge leaving a route step names no custom outcome.
    RouteEdgeWithoutOutcome,
    /// A fan-out's join doesn't fit its mode: takes are picked, parts merged.
    JoinNotForMode,
    /// Every reachable step has an outgoing edge.
    NoEnd,
    /// A step ships work on a path with no reviewed step.
    ShipWithoutReview,
    /// A `continue` edge can be taken before the step it enters has run.
    ContinueBeforeRun,
    /// A step can end with an outcome that has no edge, so the phase ends
    /// there on it (D36).
    UnroutedOutcome,
}

/// A workflow whose graph passed validation: every edge joins known steps and
/// routes on an outcome its source can end with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidWorkflow {
    workflow: Workflow,
    diagnostics: Vec<Diagnostic>,
}

impl Workflow {
    /// Validates the workflow; Err holds every diagnostic when any is an error.
    ///
    /// When start is missing or an edge doesn't fit its steps, only those
    /// errors are reported: the graph rules would only add noise.
    pub fn validate(self) -> Result<ValidWorkflow, Vec<Diagnostic>> {
        let mut diagnostics = shape_errors(&self);
        if diagnostics.is_empty()
            && let Some(graph) = Graph::new(&self)
        {
            diagnostics.extend(graph.diagnostics());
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
            diagnostics,
        })
    }
}

impl ValidWorkflow {
    /// A session phase's graph: its one agent step, `session`, with no
    /// edges, so a success ends the phase and a message starts the next run.
    pub(crate) fn session(
        harness: HarnessId,
        model: Option<String>,
        effort: Option<Effort>,
    ) -> Self {
        let id = StepId::session();
        let step = Step::Agent(AgentStep {
            id: id.clone(),
            label: None,
            harness,
            model,
            effort,
            skill: None,
            prompt: None,
            handoff: None,
            devices: None,
            permissions: None,
            max_runs: None,
            mode: StepMode::default(),
            review: None,
        });
        Self {
            workflow: Workflow {
                id: WorkflowId::session(),
                name: "session".to_string(),
                start: id,
                max_runs: None,
                max_phases: None,
                conductor: None,
                steps: vec![step],
                edges: Vec::new(),
                layout: Layout::default(),
            },
            diagnostics: Vec::new(),
        }
    }

    /// The workflow that was validated.
    pub fn workflow(&self) -> &Workflow {
        &self.workflow
    }

    /// The warnings and infos the editor shows.
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// The step's run cap: its own, else the workflow's, else 3.
    pub fn max_runs(&self, step: &StepId) -> u32 {
        self.workflow
            .step(step)
            .and_then(Step::max_runs)
            .or(self.workflow.max_runs)
            .map_or(DEFAULT_MAX_RUNS, NonZeroU32::get)
    }

    /// How many phases of this workflow a patch may have before only a
    /// person follows up into it: its `max_phases`, else 1.
    pub fn max_phases(&self) -> u32 {
        self.workflow
            .max_phases
            .map_or(DEFAULT_MAX_PHASES, NonZeroU32::get)
    }

    /// The edge leaving `step` on `outcome`, if any.
    pub fn outgoing(&self, step: &StepId, outcome: &Outcome) -> Option<&Edge> {
        self.outgoing_edge(step, outcome).map(|(_, edge)| edge)
    }

    /// The outcomes a run of `step` can end with, in the order a reason
    /// lists them: a route step's are the `on` values of the edges leaving
    /// it, in file order; every other kind's are `success` and `fail`. A
    /// reviewed step adds `changes` (D46). None for a step it doesn't have.
    pub(crate) fn legal_outcomes(&self, step: &StepId) -> Vec<Outcome> {
        let Some(found) = self.workflow.step(step) else {
            return Vec::new();
        };
        let mut legal = match found {
            Step::Route(_) => {
                let mut on: Vec<Outcome> = Vec::new();
                for edge in self.workflow.edges.iter().filter(|edge| &edge.from == step) {
                    if let Some(outcome) = self.workflow.edge_outcome(edge)
                        && !on.contains(&outcome)
                    {
                        on.push(outcome);
                    }
                }
                on
            }
            _ => vec![Outcome::Success, Outcome::Fail],
        };
        if found.review().is_some() && !legal.contains(&Outcome::Changes) {
            legal.push(Outcome::Changes);
        }
        legal
    }

    /// The edge leaving `step` on `outcome` and its id, if any.
    pub(crate) fn outgoing_edge(
        &self,
        step: &StepId,
        outcome: &Outcome,
    ) -> Option<(EdgeId, &Edge)> {
        self.workflow
            .edges
            .iter()
            .enumerate()
            .find(|(_, edge)| {
                &edge.from == step && self.workflow.edge_outcome(edge).as_ref() == Some(outcome)
            })
            .map(|(at, edge)| (edge_id(at), edge))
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
/// id, edges into nothing, outcomes a step can't end with, sessions a step
/// doesn't have.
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

/// An edge's unknown steps, an `on` its source can't end with, and a
/// `continue` into a step with no session to fork.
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
        && !from.can_end_with(on)
    {
        let message = if *on == Outcome::Changes {
            format!(
                "`changes` comes from a review, and `{}` has none",
                edge.from
            )
        } else {
            format!("{} step never ends with `{on}`", from.kind().with_article())
        };
        errors.push(Diagnostic::error(
            DiagnosticId::OutcomeNotForKind,
            Some(&edge.from),
            message,
        ));
    }
    if edge.session == EdgeSession::Continue
        && let Some(to) = workflow.step(&edge.to)
        && !has_session(to)
    {
        errors.push(Diagnostic::error(
            DiagnosticId::ContinueNeedsSession,
            Some(&edge.to),
            format!(
                "the edge {} → {} continues a session, and {} step has none",
                edge.from,
                edge.to,
                to.kind().with_article()
            ),
        ));
    }
    errors
}

/// True for a step whose run is one harness session, which a `continue`
/// edge can fork (D37).
fn has_session(step: &Step) -> bool {
    match step {
        Step::Agent(_) | Step::Route(_) => true,
        Step::Shell(_) | Step::Fanout(_) => false,
    }
}

/// A workflow's steps as indexes into `workflow.steps`, with each step's
/// outgoing edges; built only once the shape is sound.
struct Graph<'a> {
    workflow: &'a Workflow,
    start: usize,
    /// Per edge, the index of the step it leaves.
    from: Vec<usize>,
    /// Per edge, the index of the step it enters.
    to: Vec<usize>,
    /// Per step, the indexes of its edges, in file order.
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
        let mut from = Vec::with_capacity(workflow.edges.len());
        let mut to = Vec::with_capacity(workflow.edges.len());
        let mut outgoing = vec![Vec::new(); workflow.steps.len()];
        for (at, edge) in workflow.edges.iter().enumerate() {
            from.push(*index.get(&edge.from)?);
            outgoing[from[at]].push(at);
            to.push(*index.get(&edge.to)?);
        }
        Some(Self {
            workflow,
            start,
            from,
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

    /// Every diagnostic that needs the graph.
    fn diagnostics(&self) -> Vec<Diagnostic> {
        let reached = self.reachable(self.start, |_| false);
        let mut diagnostics = self.unreachable(&reached);
        diagnostics.extend(self.no_end(&reached));
        for step in 0..self.workflow.steps.len() {
            diagnostics.extend(self.route_errors(step));
            diagnostics.extend(self.join_error(step));
        }
        diagnostics.extend(self.ships_unreviewed());
        diagnostics.extend(self.continues_before_run(&reached));
        diagnostics.extend(self.unrouted_outcomes(&reached));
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

    /// A route step needs two edges out, each naming a custom outcome. A
    /// `changes` edge from a reviewed route step is no route: it is neither
    /// counted nor checked.
    fn route_errors(&self, step: usize) -> Vec<Diagnostic> {
        let mut errors = Vec::new();
        if !matches!(self.workflow.steps[step], Step::Route(_)) {
            return errors;
        }
        let id = self.id(step);
        let routes: Vec<&Edge> = self.outgoing[step]
            .iter()
            .map(|edge| &self.workflow.edges[*edge])
            .filter(|edge| edge.on != Some(Outcome::Changes))
            .collect();
        if routes.len() < 2 {
            errors.push(Diagnostic::error(
                DiagnosticId::RouteNeedsTwoOuts,
                Some(id),
                format!("the route step `{id}` needs at least two edges out"),
            ));
        }
        for edge in routes {
            if !matches!(edge.on, Some(Outcome::Custom(_))) {
                errors.push(Diagnostic::error(
                    DiagnosticId::RouteEdgeWithoutOutcome,
                    Some(id),
                    format!(
                        "the edge {} → {} needs an `on` naming its route",
                        edge.from, edge.to
                    ),
                ));
            }
        }
        errors
    }

    /// A takes fan-out joins with a pick, a parts fan-out with a merge.
    fn join_error(&self, step: usize) -> Option<Diagnostic> {
        let Step::Fanout(fanout) = &self.workflow.steps[step] else {
            return None;
        };
        let (fits, wanted) = match (fanout.mode, &fanout.join) {
            (FanoutMode::Takes, join) => (matches!(join, Join::Pick { .. }), "takes need a pick"),
            (FanoutMode::Parts, join) => (matches!(join, Join::Merge { .. }), "parts need a merge"),
        };
        let id = self.id(step);
        (!fits).then(|| {
            Diagnostic::error(
                DiagnosticId::JoinNotForMode,
                Some(id),
                format!("the fan-out `{id}` joins the wrong way: {wanted}"),
            )
        })
    }

    /// A warning per shipping step that start reaches without passing a
    /// reviewed step. The shipping step's own review doesn't count: it is
    /// approved only after it shipped.
    fn ships_unreviewed(&self) -> Vec<Diagnostic> {
        let steps = &self.workflow.steps;
        (0..steps.len())
            .filter(|step| ships(&steps[*step]))
            .filter(|ship| {
                self.reachable(self.start, |step| {
                    step != *ship && steps[step].review().is_some()
                })[*ship]
            })
            .map(|step| {
                let id = self.id(step);
                Diagnostic::warning(
                    DiagnosticId::ShipWithoutReview,
                    Some(id),
                    format!("`{id}` ships on a path with no reviewed step"),
                )
            })
            .collect()
    }

    /// A warning per reachable `continue` edge `from → to` that a phase can
    /// take before `to` has run: start reaches `from` without passing `to`.
    /// The run then starts fresh. A self-loop always follows a run.
    fn continues_before_run(&self, reached: &[bool]) -> Vec<Diagnostic> {
        let mut warnings = Vec::new();
        for (at, edge) in self.workflow.edges.iter().enumerate() {
            let (from, to) = (self.from[at], self.to[at]);
            if edge.session != EdgeSession::Continue || from == to || !reached[from] {
                continue;
            }
            if self.reachable(self.start, |step| step == to)[from] {
                warnings.push(Diagnostic::warning(
                    DiagnosticId::ContinueBeforeRun,
                    Some(self.id(to)),
                    format!(
                        "the edge {} → {} can be taken before `{}` has run; \
                         that run starts fresh",
                        edge.from, edge.to, edge.to
                    ),
                ));
            }
        }
        warnings
    }

    /// An info per reachable step with edges out and per outcome it can end
    /// with that has no edge: `success`, `fail`, and `changes` when reviewed.
    /// A route step's custom outcomes are exactly its edges, so they never
    /// count.
    fn unrouted_outcomes(&self, reached: &[bool]) -> Vec<Diagnostic> {
        let mut infos = Vec::new();
        for step in (0..reached.len()).filter(|step| reached[*step]) {
            if self.outgoing[step].is_empty() {
                continue;
            }
            let id = self.id(step);
            for outcome in [Outcome::Success, Outcome::Fail, Outcome::Changes] {
                let routed = self.outgoing[step].iter().any(|edge| {
                    self.workflow
                        .edge_outcome(&self.workflow.edges[*edge])
                        .as_ref()
                        == Some(&outcome)
                });
                if self.workflow.steps[step].can_end_with(&outcome) && !routed {
                    infos.push(Diagnostic::info(
                        DiagnosticId::UnroutedOutcome,
                        Some(id),
                        format!("`{id}` has no {outcome} edge: on {outcome}, the phase ends here"),
                    ));
                }
            }
        }
        infos
    }
}

/// True for a shell step that opens or merges a pull request, or pushes.
fn ships(step: &Step) -> bool {
    let Step::Shell(shell) = step else {
        return false;
    };
    ["gh pr create", "gh pr merge", "git push"]
        .iter()
        .any(|command| shell.command.contains(command))
}

fn edge_id(at: usize) -> EdgeId {
    // A workflow file never holds 2^32 edges.
    EdgeId::new(u32::try_from(at).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_session_runs_interactive() {
        let harness = HarnessId::ClaudeCode;

        let session = ValidWorkflow::session(harness, None, None);

        match &session.workflow().steps[..] {
            [Step::Agent(step)] => assert_eq!(step.mode, StepMode::Interactive),
            other => panic!("expected one agent step, got {other:?}"),
        }
    }
}
