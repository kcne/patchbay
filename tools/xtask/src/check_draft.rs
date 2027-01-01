//! `cargo xtask check-draft <path>`: the floor a drafted workflow keeps, so
//! the agent that drafts it (`/pick`) cannot write itself an easy exam.
//!
//! The repo's own workflows, `.patchbay/workflows/`, are the measure: a draft's
//! shell steps and reviewers are copies of theirs, and it runs no step more often.
//! A reviewer is a route step that a repo workflow passes on to the pull request
//! (its `done` edge leads to the step that opens it). What an agent step is told
//! to do is not checked.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use pb_core::{Outcome, RouteStep, Severity, ShellStep, Step, StepId, Workflow, WorkflowId};

/// Repo skills whose agent opens the pull request itself, or leads to one that
/// does: no gate or reviewer of the draft would come first.
const OPENING_SKILLS: [&str; 3] = ["project:resolve", "project:ship", "project:autoship"];

/// What a repo workflow allows a step when neither sets `max_runs`.
const DEFAULT_MAX_RUNS: u32 = 3;

/// Every way the draft at `path` is below the floor; empty when it keeps it.
///
/// # Errors
///
/// The draft or a workflow of the repo at `root` cannot be read or parsed.
pub fn check(root: &Path, path: &Path) -> Result<Vec<String>> {
    let floor = Floor::read(&root.join(".patchbay/workflows"))?;
    let draft = read(path)?;
    if let Err(diagnostics) = draft.clone().validate() {
        return Ok(diagnostics
            .into_iter()
            // A refused draft's warnings are no reason it is refused.
            .filter(|found| found.severity == Severity::Error)
            .map(|found| format!("not a valid workflow: {}", found.message))
            .collect());
    }
    let mut problems = floor.settings(&draft);
    problems.extend(floor.paths(&draft));
    Ok(problems)
}

fn read(path: &Path) -> Result<Workflow> {
    let named = || path.display().to_string();
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .with_context(|| format!("{}: no file name to take the id from", named()))?;
    let id = WorkflowId::new(stem).with_context(named)?;
    let text = fs::read_to_string(path).with_context(named)?;
    Workflow::from_toml(id, &text).map_err(|error| anyhow!("{}: {error}", named()))
}

/// What the repo's workflows allow a draft.
struct Floor {
    shells: Vec<ShellStep>,
    reviewers: Vec<RouteStep>,
    max_runs: u32,
}

impl Floor {
    fn read(dir: &Path) -> Result<Self> {
        let mut floor = Floor {
            shells: Vec::new(),
            reviewers: Vec::new(),
            max_runs: DEFAULT_MAX_RUNS,
        };
        let entries = fs::read_dir(dir).with_context(|| dir.display().to_string())?;
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "toml") {
                continue;
            }
            let workflow = read(&path)?;
            let caps = workflow.steps.iter().filter_map(Step::max_runs);
            for cap in caps.chain(workflow.max_runs) {
                floor.max_runs = floor.max_runs.max(cap.get());
            }
            for step in &workflow.steps {
                match step {
                    Step::Shell(shell) => floor.shells.push(shell.clone()),
                    Step::Route(route) if passes_to_the_pull_request(&workflow, &route.id) => {
                        floor.reviewers.push(route.clone());
                    }
                    _ => {}
                }
            }
        }
        Ok(floor)
    }

    /// Whether `step` is a repo reviewer; its id, label and cap are the draft's
    /// own to choose.
    fn is_reviewer(&self, step: &Step) -> bool {
        let Step::Route(route) = step else {
            return false;
        };
        self.reviewers.iter().any(|reviewer| {
            let mut renamed = reviewer.clone();
            renamed.id = route.id.clone();
            renamed.label.clone_from(&route.label);
            renamed.max_runs = route.max_runs;
            renamed == *route
        })
    }

    /// What is wrong with the draft's steps and caps, whatever its edges.
    fn settings(&self, draft: &Workflow) -> Vec<String> {
        let mut problems = Vec::new();
        let cap = self.max_runs;
        if draft.max_runs.is_some_and(|runs| runs.get() > cap) {
            problems.push(format!("the workflow's max_runs is over {cap}"));
        }
        if draft.max_phases.is_some_and(|phases| phases.get() > 1) {
            problems.push("max_phases is over 1".into());
        }
        if draft.conductor.is_some() {
            problems.push("a draft has no [conductor] table".into());
        }
        for step in &draft.steps {
            let id = step.id();
            if step.max_runs().is_some_and(|runs| runs.get() > cap) {
                problems.push(format!("step `{id}`: max_runs is over {cap}"));
            }
            let skill = match step {
                Step::Agent(step) => step.skill.as_ref(),
                Step::Route(step) => step.skill.as_ref(),
                _ => None,
            };
            if let Some(skill) = skill.map(|skill| String::from(skill.clone()))
                && OPENING_SKILLS.contains(&skill.as_str())
            {
                problems.push(format!(
                    "step `{id}`: `{skill}` opens the pull request itself; \
                     a copied shell step opens it"
                ));
            }
            let permissions = match step {
                Step::Agent(step) => step.permissions.as_ref(),
                Step::Route(step) => step.permissions.as_ref(),
                _ => None,
            };
            if permissions.is_some_and(|permissions| !permissions.allow.is_empty()) {
                problems.push(format!("step `{id}`: a draft allows no tool of its own"));
            }
            if let Step::Shell(shell) = step
                && !self.shells.contains(shell)
            {
                problems.push(format!(
                    "step `{id}`: a shell step is copied unchanged from a repo workflow"
                ));
            }
        }
        problems
    }

    /// Walks every path from the start, and reports a step that opens the pull
    /// request without a passed gate and then a passed review.
    fn paths(&self, draft: &Workflow) -> Vec<String> {
        let mut problems = BTreeSet::new();
        if !draft.steps.iter().any(ships) {
            problems.insert("no shell step opens the pull request".to_string());
        }
        let mut seen = BTreeSet::new();
        let mut next = vec![(draft.start.clone(), false, false)];
        while let Some((id, gated, reviewed)) = next.pop() {
            let Some(step) = draft.step(&id) else {
                continue;
            };
            if !seen.insert((id.clone(), gated, reviewed)) {
                continue;
            }
            if ships(step) && !gated {
                problems.insert(format!(
                    "a path reaches `{id}` without passing `just gate` after the last agent step"
                ));
            } else if ships(step) && !reviewed {
                problems.insert(format!(
                    "a path reaches `{id}` without a passed review after `just gate`: \
                     a reviewer copied from a repo workflow, ending `done`"
                ));
            }
            let reviewer = self.is_reviewer(step);
            for edge in draft.edges.iter().filter(|edge| edge.from == id) {
                let outcome = draft.edge_outcome(edge);
                let done = outcome.as_ref().is_some_and(is_done);
                let (gated, reviewed) = match step {
                    Step::Shell(shell) if !shell.command.contains("just gate") => (gated, reviewed),
                    Step::Shell(_) if outcome == Some(Outcome::Success) => (true, reviewed),
                    _ if reviewer => (gated, gated && done),
                    // It may have changed the code.
                    _ => (false, false),
                };
                if reviewer && !done && !takes_findings(draft, &edge.to) {
                    problems.insert(format!(
                        "the reviewer `{id}` leads to `{}` without passing: \
                         it sends findings to an agent step, or to an end",
                        edge.to
                    ));
                }
                next.push((edge.to.clone(), gated, reviewed));
            }
        }
        let mut problems: Vec<String> = problems.into_iter().collect();
        // Says why a route step did not count as one.
        if !problems.is_empty() {
            let others = draft
                .steps
                .iter()
                .filter(|step| matches!(step, Step::Route(_)) && !self.is_reviewer(step));
            problems.extend(others.map(|step| {
                format!(
                    "route step `{}` is not a repo reviewer (one copied unchanged), \
                     so it counts as an agent step",
                    step.id()
                )
            }));
        }
        problems
    }
}

/// Whether the step opens, merges or pushes for a pull request.
fn ships(step: &Step) -> bool {
    let Step::Shell(shell) = step else {
        return false;
    };
    ["gh pr create", "gh pr merge", "git push"]
        .iter()
        .any(|command| shell.command.contains(command))
}

fn is_done(outcome: &Outcome) -> bool {
    outcome.to_string() == "done"
}

fn passes_to_the_pull_request(workflow: &Workflow, from: &StepId) -> bool {
    workflow.edges.iter().any(|edge| {
        edge.from == *from
            && workflow.edge_outcome(edge).as_ref().is_some_and(is_done)
            && workflow.step(&edge.to).is_some_and(ships)
    })
}

/// Whether a reviewer may send `to` something other than a pass.
fn takes_findings(draft: &Workflow, to: &StepId) -> bool {
    matches!(draft.step(to), Some(Step::Agent(_)))
        || !draft.edges.iter().any(|edge| edge.from == *to)
}
