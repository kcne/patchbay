//! `patchbayd start <workflow.toml> "<brief>"`: validates the workflow, opens
//! a patch and carries it in the foreground, answering its asks with lines
//! typed on stdin, until it closes or stdin ends (D34).

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::Args;
use pb_core::{Autonomy, Branch, Brief, PatchCommand, PatchName, ValidWorkflow, WorkdirSpec};
use pb_git::{Git, GitCli, GitError, default_worktree_path, top_level};
use pb_harness::claude_code::claude_program;

use crate::answering::carry_answering;
use crate::carry::{CarriedPatch, Clock, Ids, World};
use crate::foreground::{RandomIds, RepoRestorePoints, StdinAnswers, SystemClock, TerminalLines};
use crate::headless::ForegroundClaude;
use crate::log::{PatchLog, data_dir};
use crate::login_env::StepEnvironment;
use crate::name;
use crate::shell::ForegroundShell;
use crate::skills::{skills_present, user_home};
use crate::stop::Ending;
use crate::workflow_file::{WorkflowFileError, load, runs_claude, warn};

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
    /// How much the patch's agents may do without asking: `manual`, `auto`
    /// (the harness decides what is safe) or `bypass`.
    #[arg(long, default_value = "auto", value_parser = autonomy)]
    autonomy: Autonomy,
}

/// An autonomy by its name.
fn autonomy(name: &str) -> Result<Autonomy, String> {
    match name {
        "manual" => Ok(Autonomy::Manual),
        "auto" => Ok(Autonomy::Auto),
        "bypass" => Ok(Autonomy::Bypass),
        other => Err(format!("`{other}` is not one of manual, auto, bypass")),
    }
}

/// Why `start` ended before the patch closed or stdin ended.
pub(crate) enum StartError {
    /// The workflow or the arguments are wrong; nothing was written. Exit 2.
    Invalid(String),
    /// Anything else. Exit 1.
    Other(anyhow::Error),
}

impl From<WorkflowFileError> for StartError {
    fn from(error: WorkflowFileError) -> Self {
        match error {
            WorkflowFileError::Invalid(message) => Self::Invalid(message),
            unreadable @ WorkflowFileError::Unreadable { .. } => Self::Other(unreadable.into()),
        }
    }
}

impl From<anyhow::Error> for StartError {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

/// Runs `start`: exit 0 once the patch is closed or stdin ends at an ask, 2 for an invalid
/// workflow or bad arguments, 1 for any other error.
pub(crate) fn run(args: StartArgs, ending: &Ending) -> ExitCode {
    match start(args, ending) {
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

fn start(args: StartArgs, ending: &Ending) -> Result<(), StartError> {
    let workflow = load(&args.workflow)?;
    let environment = StepEnvironment::new(ending);
    warn(&workflow);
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
    // Started from a subfolder, the patch is still of the whole repo, `.claude/skills` and all.
    let repo = top_level(&repo).map_err(|error| match error {
        GitError::NotARepo { .. } => {
            StartError::Invalid(format!("--repo {}: {error}", repo.display()))
        }
        _ => StartError::Other(error.into()),
    })?;
    let home = user_home();
    skills_present(&workflow, None, &repo, home.as_deref())?;
    // Found now, so a workflow that can't run is refused before it opens; after
    // the skills, so a missing skill is named even where `claude` isn't there.
    let program = if runs_claude(&workflow) {
        ForegroundClaude::new(&environment, ending)
            .find()
            .map_err(StartError::Invalid)?
    } else {
        claude_program(env::var_os("PATCHBAY_CLAUDE").as_deref())
    };
    let data = data_dir()?;
    let name = free_name(&data, &repo, &wanted)?;
    open_and_carry(
        workflow,
        (Brief::new(args.brief), args.autonomy),
        &data,
        &repo,
        &name,
        (&environment, &program, ending),
        home.as_deref(),
    )?;
    Ok(())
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

/// Opens the patch as `name` and carries it, printing each ask it waits on
/// and answering it with a line from stdin, until it closes or stdin ends.
fn open_and_carry(
    workflow: ValidWorkflow,
    (brief, autonomy): (Brief, Autonomy),
    data: &Path,
    repo: &Path,
    name: &PatchName,
    (environment, program, ending): (&StepEnvironment, &Path, &Ending),
    home: Option<&Path>,
) -> anyhow::Result<()> {
    let git = GitCli;
    let clock = SystemClock;
    let mut ids = RandomIds;
    let patch = ids.patch();
    let mut log = PatchLog::create(data, patch)?;
    let restore_points = RepoRestorePoints::of_patch(data, patch);
    let open = PatchCommand::Open {
        patch,
        workflow,
        brief,
        workdir: WorkdirSpec::Worktree {
            repo: repo.to_path_buf(),
            path: default_worktree_path(data, repo, name),
        },
        branch: branch(name),
        autonomy,
        now: clock.now(),
    };
    let mut world = World {
        clock: &clock,
        ids: &mut ids,
        git: &git,
        restore_points: &restore_points,
        ending,
        shells: &mut ForegroundShell::new(environment, ending),
        agents: &mut ForegroundClaude::new(environment, ending),
        claude: program,
        events: &mut TerminalLines,
        data,
        home,
    };
    let mut carried = CarriedPatch::fold(&log)?;
    carried.record(&mut log, &mut world, open)?;
    let mut answers = StdinAnswers;
    carry_answering(&mut carried, &mut log, &mut world, &mut answers)
}

/// `pb/<name>`.
fn branch(name: &PatchName) -> Branch {
    Branch::new(format!("pb/{name}"))
}
