//! Workflow files as `start`, a `go to workflow` answer and `workflow.list`
//! read them: parsed and validated.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use pb_core::{Diagnostic, Severity, StepKind, ValidWorkflow, Workflow, WorkflowId};
use pb_proto::{WorkflowEntry, WorkflowSource};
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
    parse(&read(path)?, &path.display().to_string())
}

fn read(path: &Path) -> Result<String, WorkflowFileError> {
    fs::read_to_string(path).map_err(|source| WorkflowFileError::Unreadable {
        path: path.to_path_buf(),
        source,
    })
}

/// The repo's workflows by id: each `*.toml` right in `.patchbay/workflows/`,
/// a broken one with why. A repo without the folder has none.
pub(crate) fn list(repo: &Path) -> io::Result<Vec<WorkflowEntry>> {
    let files = match fs::read_dir(repo.join(".patchbay").join("workflows")) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut listed = Vec::new();
    for file in files {
        let path = file?.path();
        if path.extension().is_none_or(|ext| ext != "toml") {
            continue;
        }
        // Only regular files, symlinks followed: a FIFO would block the read,
        // and the connection with it. A dangling link is listed with its error.
        if fs::metadata(&path).is_ok_and(|meta| !meta.is_file()) {
            continue;
        }
        listed.push(entry(&path));
    }
    listed.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(listed)
}

/// One workflow file as listed: its text, and its name and warnings or why
/// it can't be used.
fn entry(path: &Path) -> WorkflowEntry {
    let id = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let source = WorkflowSource {
        text: String::new(),
        path: path.display().to_string(),
    };
    let mut entry = WorkflowEntry::new(id, source);
    let parsed = read(path).and_then(|text| {
        entry.source.text = text;
        parse(&entry.source.text, &entry.source.path)
    });
    match parsed {
        Ok(workflow) => {
            entry.name = Some(workflow.workflow().name.clone());
            entry.warnings = warnings(&workflow);
        }
        Err(error) => entry.error = Some(error.to_string()),
    }
    entry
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

    // The repo's own workflows: `/ship`'s later stages, light to full.
    const SHIP_WORKFLOWS: [&str; 3] = ["ship-light", "ship", "ship-full"];

    fn ship_workflow(stem: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.patchbay/workflows")
            .join(format!("{stem}.toml"))
    }

    fn prep_command(stem: &str) -> String {
        let workflow = load(&ship_workflow(stem)).expect("it validates");
        workflow
            .workflow()
            .steps
            .iter()
            .find_map(|step| match step {
                pb_core::Step::Shell(shell) if shell.id.as_str() == "prep" => {
                    Some(shell.command.clone())
                }
                _ => None,
            })
            .expect("a prep step")
    }

    fn git(at: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=QA", "-c", "user.email=qa@patchbay.invalid"])
            .args(args)
            .current_dir(at)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    /// A repo whose issue #42 was planned in `.worktrees/42-add-a-flag`, and a
    /// patch workdir on `branch`, as Patchbay makes it.
    fn repo_with_a_plan(branch: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        git(dir.path(), &["init", "-q", "-b", "main", "repo"]);
        let repo = dir.path().join("repo");
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let planned = repo.join(".worktrees/42-add-a-flag/.work");
        fs::create_dir_all(&planned).expect("plan folder");
        fs::write(planned.join("plan.md"), "# Plan for #42\n").expect("plan");
        fs::write(planned.join("autoship.md"), "# Choices\n").expect("choices");
        let workdir = dir.path().join("workdir");
        let at = workdir.to_str().expect("utf-8 path");
        git(&repo, &["worktree", "add", "-q", "-b", branch, at]);
        (dir, workdir)
    }

    fn run_prep(stem: &str, workdir: &Path, path: &str) -> std::process::Output {
        std::process::Command::new("sh")
            .arg("-c")
            .arg(prep_command(stem))
            .current_dir(workdir)
            .env("PATH", path)
            .output()
            .expect("sh runs")
    }

    fn system_path() -> String {
        std::env::var("PATH").unwrap_or_default()
    }

    #[test]
    fn the_ship_workflows_validate_without_warnings() {
        for stem in SHIP_WORKFLOWS {
            let workflow = load(&ship_workflow(stem)).expect("it validates");

            assert!(runs_claude(&workflow), "{stem}");
            assert_eq!(warnings(&workflow), Vec::<String>::new(), "{stem}");
        }
    }

    #[test]
    fn the_ship_workflows_run_interactive_by_default() {
        for stem in SHIP_WORKFLOWS {
            let path = ship_workflow(stem);
            let text = fs::read_to_string(&path).expect("it reads");
            let workflow = load(&path).expect("it validates");

            let modes: Vec<_> = workflow
                .workflow()
                .steps
                .iter()
                .filter_map(|step| match step {
                    pb_core::Step::Agent(step) => Some((step.id.as_str(), step.mode)),
                    pb_core::Step::Route(step) => Some((step.id.as_str(), step.mode)),
                    _ => None,
                })
                .collect();

            assert!(
                !text.lines().any(|line| line.starts_with("mode =")),
                "{stem}"
            );
            assert!(!modes.is_empty(), "{stem}");
            for (id, mode) in modes {
                assert_eq!(mode, pb_core::StepMode::Interactive, "{stem}: {id}");
            }
        }
    }

    #[test]
    fn prep_copies_the_plan_named_by_the_branch_and_autoships_choices() {
        for stem in SHIP_WORKFLOWS {
            let (_dir, workdir) = repo_with_a_plan("pb/42-add-a-flag");

            let output = run_prep(stem, &workdir, &system_path());

            assert!(output.status.success(), "{stem}: {output:?}");
            let plan = fs::read_to_string(workdir.join(".work/plan.md")).expect("plan copied");
            assert_eq!(plan, "# Plan for #42\n", "{stem}");
            let choices = fs::read_to_string(workdir.join(".work/autoship.md"));
            assert_eq!(choices.ok().as_deref(), Some("# Choices\n"), "{stem}");
        }
    }

    #[test]
    fn prep_without_a_plan_takes_the_issue_as_the_plan() {
        let (dir, workdir) = repo_with_a_plan("pb/7-fix-a-typo");
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).expect("bin folder");
        let gh = bin.join("gh");
        fs::write(&gh, "#!/bin/sh\necho \"# #$3 from the issue\"\n").expect("fake gh");
        let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        fs::set_permissions(&gh, executable).expect("executable");
        let path = format!("{}:{}", bin.display(), system_path());

        let output = run_prep("ship-light", &workdir, &path);

        assert!(output.status.success(), "{output:?}");
        let plan = fs::read_to_string(workdir.join(".work/plan.md")).expect("plan written");
        assert_eq!(plan, "# #7 from the issue\n");
    }

    #[test]
    fn prep_on_a_branch_without_an_issue_number_says_how_to_start() {
        let (_dir, workdir) = repo_with_a_plan("pb/add-a-flag");

        let output = run_prep("ship", &workdir, &system_path());

        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("issue number"), "{stderr}");
    }
}
