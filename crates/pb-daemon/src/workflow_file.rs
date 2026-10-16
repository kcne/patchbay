//! Workflow files as `start` and a `go to workflow` answer read them:
//! parsed, validated, and limited to the steps that can run yet.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use pb_core::{Diagnostic, Severity, Step, StepKind, ValidWorkflow, Workflow, WorkflowId};
use thiserror::Error;

/// Why a workflow file can't be used.
#[derive(Debug, Error)]
pub(crate) enum WorkflowFileError {
    /// The workflow is wrong; the message says where.
    #[error("{0}")]
    Invalid(String),
    /// The file couldn't be read.
    #[error("couldn't read {}: {source}", .path.display())]
    Unreadable { path: PathBuf, source: io::Error },
}

/// Reads and validates the workflow file; its id is the file stem.
pub(crate) fn load(path: &Path) -> Result<ValidWorkflow, WorkflowFileError> {
    let text = fs::read_to_string(path).map_err(|source| WorkflowFileError::Unreadable {
        path: path.to_path_buf(),
        source,
    })?;
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let invalid =
        |message: String| WorkflowFileError::Invalid(format!("{}: {message}", path.display()));
    let id = WorkflowId::new(stem).map_err(|error| invalid(error.to_string()))?;
    let workflow = Workflow::from_toml(id, &text).map_err(|error| invalid(error.to_string()))?;
    workflow.validate().map_err(|diagnostics| {
        let lines: Vec<String> = diagnostics.iter().map(diagnostic_line).collect();
        invalid(format!(
            "the workflow doesn't validate:\n{}",
            lines.join("\n")
        ))
    })
}

/// Steps with a skill don't run yet (#209): a patch that would reach one is
/// refused before it opens, not stranded at that step (#128).
pub(crate) fn no_skill_steps(workflow: &ValidWorkflow) -> Result<(), WorkflowFileError> {
    let skilled: Vec<String> = workflow
        .workflow()
        .steps
        .iter()
        .filter(|step| match step {
            Step::Agent(agent) => agent.skill.is_some(),
            Step::Route(route) => route.skill.is_some(),
            _ => false,
        })
        .map(|step| format!("`{}`", step.id()))
        .collect();
    if skilled.is_empty() {
        return Ok(());
    }
    Err(WorkflowFileError::Invalid(format!(
        "patchbayd start doesn't run skills yet; step {} has one",
        skilled.join(", ")
    )))
}

/// Whether the workflow has a step that runs `claude`.
pub(crate) fn runs_claude(workflow: &ValidWorkflow) -> bool {
    workflow
        .workflow()
        .steps
        .iter()
        .any(|step| matches!(step.kind(), StepKind::Agent | StepKind::Route))
}

/// Prints the workflow's warnings.
pub(crate) fn warn(workflow: &ValidWorkflow) {
    for diagnostic in workflow.diagnostics() {
        if diagnostic.severity == Severity::Warning {
            eprintln!("{}", diagnostic_line(diagnostic));
        }
    }
}

/// `error MissingStart (step): message`.
fn diagnostic_line(diagnostic: &Diagnostic) -> String {
    let severity = match diagnostic.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        _ => "info",
    };
    let step = diagnostic
        .step
        .as_ref()
        .map(|step| format!(" ({step})"))
        .unwrap_or_default();
    format!(
        "{severity} {:?}{step}: {}",
        diagnostic.id, diagnostic.message
    )
}
