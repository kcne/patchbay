//! Workflow files as `start` and a `go to workflow` answer read them:
//! parsed and validated.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use pb_core::{Diagnostic, Severity, StepKind, ValidWorkflow, Workflow, WorkflowId};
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
    parse(&text, &path.display().to_string())
}

/// Checks a workflow sent as text, as `load` checks a file; `path` only
/// names it in errors, and its stem is the workflow's id.
pub(crate) fn parse(text: &str, path: &str) -> Result<ValidWorkflow, WorkflowFileError> {
    let stem = Path::new(path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let invalid = |message: String| WorkflowFileError::Invalid(format!("{path}: {message}"));
    let id = WorkflowId::new(stem).map_err(|error| invalid(error.to_string()))?;
    let workflow = Workflow::from_toml(id, text).map_err(|error| invalid(error.to_string()))?;
    workflow.validate().map_err(|diagnostics| {
        let lines: Vec<String> = diagnostics.iter().map(diagnostic_line).collect();
        invalid(format!(
            "the workflow doesn't validate:\n{}",
            lines.join("\n")
        ))
    })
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
    for line in warnings(workflow) {
        eprintln!("{line}");
    }
}

/// The workflow's warnings, one line each.
pub(crate) fn warnings(workflow: &ValidWorkflow) -> Vec<String> {
    workflow
        .diagnostics()
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Warning)
        .map(diagnostic_line)
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tuis_one_prompt_workflow_validates_without_warnings() {
        let text = include_str!("../../pb-tui/src/prompt.toml");

        let workflow = parse(text, "built-in/prompt.toml").expect("it validates");

        assert!(runs_claude(&workflow));
        assert_eq!(warnings(&workflow), Vec::<String>::new());
    }
}
