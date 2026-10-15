//! `patchbayd start <workflow.toml> "<brief>"`: validates the workflow, opens
//! a patch and carries it in the foreground until it waits on an ask (D34).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::Args;
use pb_core::{
    Autonomy, Branch, Brief, Diagnostic, PatchCommand, PatchName, Severity, StepKind,
    ValidWorkflow, WorkdirSpec, Workflow, WorkflowId,
};
use pb_git::{Git, GitCli, GitError, default_worktree_path};

use crate::carry::{CarriedPatch, Clock, Ids, WorkdirPlan, World};
use crate::foreground::{RandomIds, RepoRestorePoints, SystemClock, TerminalLines, ask_text, say};
use crate::log::PatchLog;
use crate::name;
use crate::shell::ForegroundShell;

/// What `patchbayd start` takes.
#[derive(Args)]
pub(crate) struct StartArgs {
    /// The workflow file, e.g. `.patchbay/workflows/check.toml`.
    workflow: PathBuf,
    /// The issue or note the patch carries out.
    brief: String,
    /// The repo the patch works on; the current directory by default.
    #[arg(long)]
    repo: Option<PathBuf>,
    /// The patch's name; a slug of the brief by default.
    #[arg(long)]
    name: Option<String>,
}

/// Why `start` ended before the patch waited on an ask.
enum StartError {
    /// The workflow or the arguments are wrong; nothing was written. Exit 2.
    Invalid(String),
    /// Anything else. Exit 1.
    Other(anyhow::Error),
}

impl From<anyhow::Error> for StartError {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

/// Runs `start`: exit 0 once the patch waits on an ask, 2 for an invalid
/// workflow or bad arguments, 1 for any other error.
pub(crate) fn run(args: StartArgs) -> ExitCode {
    match start(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(StartError::Invalid(message)) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
        Err(StartError::Other(error)) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn start(args: StartArgs) -> Result<(), StartError> {
    let workflow = load(&args.workflow)?;
    shell_steps_only(&workflow)?;
    for diagnostic in workflow.diagnostics() {
        if diagnostic.severity == Severity::Warning {
            eprintln!("{}", diagnostic_line(diagnostic));
        }
    }
    let wanted = match &args.name {
        Some(name) => PatchName::new(name.as_str())
            .map_err(|error| StartError::Invalid(format!("--name: {error}")))?,
        None => name::slug(&args.brief),
    };
    let repo = match &args.repo {
        Some(repo) => repo.clone(),
        None => env::current_dir().context("couldn't read the current directory")?,
    };
    let repo = repo
        .canonicalize()
        .with_context(|| format!("couldn't find the repo at {}", repo.display()))?;
    let data = data_dir()?;
    let name = free_name(&data, &repo, &wanted)?;
    open_and_carry(workflow, Brief::new(args.brief), &data, &repo, &name)?;
    Ok(())
}

/// Only shell steps run yet: a patch that would reach another kind of step
/// is refused before it opens, not stranded at that step (#128).
fn shell_steps_only(workflow: &ValidWorkflow) -> Result<(), StartError> {
    let others: Vec<String> = workflow
        .workflow()
        .steps
        .iter()
        .filter(|step| step.kind() != StepKind::Shell)
        .map(|step| format!("`{}` ({})", step.id(), step.kind()))
        .collect();
    if others.is_empty() {
        return Ok(());
    }
    Err(StartError::Invalid(format!(
        "patchbayd start runs only shell steps for now; this workflow also has {}",
        others.join(", ")
    )))
}

/// The first free name from `wanted` on: chosen before the patch opens, since
/// a taken name in the log would fail the same way on every retry. A repo
/// outside git is a bad argument, refused before anything is written.
fn free_name(data: &Path, repo: &Path, wanted: &PatchName) -> Result<PatchName, StartError> {
    let git = GitCli;
    name::first_free(wanted, |candidate| {
        let path = default_worktree_path(data, repo, candidate);
        Ok(git.branch_exists(repo, &branch(candidate))? || path.exists())
    })
    .map_err(|error| match error.downcast_ref::<GitError>() {
        Some(not_a_repo @ GitError::NotARepo { .. }) => {
            StartError::Invalid(format!("--repo {}: {not_a_repo}", repo.display()))
        }
        _ => StartError::Other(error),
    })
}

/// Opens the patch as `name` and carries it until it waits on an ask, which
/// it prints.
fn open_and_carry(
    workflow: ValidWorkflow,
    brief: Brief,
    data: &Path,
    repo: &Path,
    name: &PatchName,
) -> anyhow::Result<()> {
    let git = GitCli;
    let clock = SystemClock;
    let mut ids = RandomIds;
    let patch = ids.patch();
    let mut log = PatchLog::create(data, patch)?;
    let restore_points = RepoRestorePoints {
        private_git_dir: data
            .join("patches")
            .join(patch.to_string())
            .join("restore.git"),
    };
    let open = PatchCommand::Open {
        patch,
        workflow,
        brief,
        workdir: WorkdirSpec::Worktree,
        branch: branch(name),
        autonomy: Autonomy::Manual,
        now: clock.now(),
    };
    let mut world = World {
        clock: &clock,
        ids: &mut ids,
        git: &git,
        workdir: WorkdirPlan {
            repo: repo.to_path_buf(),
            path: default_worktree_path(data, repo, name),
        },
        restore_points: &restore_points,
        shells: &mut ForegroundShell,
        events: &mut TerminalLines,
    };
    let mut carried = CarriedPatch::fold(&log)?;
    carried.record(&mut log, &mut world, open)?;
    for ask in &carried.carry(&mut log, &mut world)? {
        say(&ask_text(ask));
    }
    say(&format!(
        "patch {patch} needs you; answering asks comes with `patchbayd resume`."
    ));
    Ok(())
}

/// `pb/<name>`.
fn branch(name: &PatchName) -> Branch {
    Branch::new(format!("pb/{name}"))
}

/// `PATCHBAY_HOME`, else `~/Library/Application Support/Patchbay`.
fn data_dir() -> anyhow::Result<PathBuf> {
    if let Some(home) = env::var_os("PATCHBAY_HOME") {
        return Ok(PathBuf::from(home));
    }
    let home = env::var_os("HOME").context("neither PATCHBAY_HOME nor HOME is set")?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("Patchbay"))
}

/// Reads and validates the workflow file; its id is the file stem.
fn load(path: &Path) -> Result<ValidWorkflow, StartError> {
    let text =
        fs::read_to_string(path).with_context(|| format!("couldn't read {}", path.display()))?;
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let invalid = |message: String| StartError::Invalid(format!("{}: {message}", path.display()));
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
