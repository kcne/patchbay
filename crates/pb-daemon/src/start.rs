//! `patchbayd start <workflow.toml> "<brief>"`: validates the workflow, opens
//! a patch and carries it in the foreground, answering its asks with lines
//! typed on stdin, until it closes or stdin ends (D34).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::Args;
use pb_core::{
    Action, Autonomy, Branch, Brief, By, Diagnostic, PatchCommand, PatchName, Severity, StepKind,
    ValidWorkflow, Via, WorkdirSpec, Workflow, WorkflowId,
};
use pb_git::{Git, GitCli, GitError, default_worktree_path};

use crate::answer::{Answers, LineAction, read_answer};
use crate::carry::{AskView, CarriedPatch, Clock, Ids, WorkdirPlan, World};
use crate::foreground::{
    RandomIds, RepoRestorePoints, StdinAnswers, SystemClock, TerminalLines, ask_text, say,
};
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

/// Why `start` ended before the patch closed or stdin ended.
enum StartError {
    /// The workflow or the arguments are wrong; nothing was written. Exit 2.
    Invalid(String),
    /// Anything else. Exit 1.
    Other(anyhow::Error),
}

impl StartError {
    /// What went wrong, as `run` prints it.
    fn message(self) -> String {
        match self {
            Self::Invalid(message) => message,
            Self::Other(error) => format!("{error:#}"),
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
    let data = data_dir()?;
    let name = free_name(&data, &repo, &wanted)?;
    open_and_carry(workflow, Brief::new(args.brief), &data, &repo, &name)?;
    Ok(())
}

/// Prints the workflow's warnings.
fn warn(workflow: &ValidWorkflow) {
    for diagnostic in workflow.diagnostics() {
        if diagnostic.severity == Severity::Warning {
            eprintln!("{}", diagnostic_line(diagnostic));
        }
    }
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

/// Opens the patch as `name` and carries it, printing each ask it waits on
/// and answering it with a line from stdin, until it closes or stdin ends.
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
        workdir: WorkdirSpec::Worktree {
            repo: repo.to_path_buf(),
            path: default_worktree_path(data, repo, name),
        },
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
    let mut answers = StdinAnswers;
    loop {
        let asks = carried.carry(&mut log, &mut world)?;
        // Only a closed patch waits on nothing (D43).
        let Some(ask) = asks.into_iter().next() else {
            say(&format!("patch {patch} is closed."));
            return Ok(());
        };
        say(&ask_text(&ask));
        if !answer(&mut carried, &mut log, &mut world, &mut answers, &ask, repo)? {
            say(&format!(
                "patch {patch} still needs you; its ask stays open."
            ));
            return Ok(());
        }
    }
}

/// Reads lines from `answers` until one answers `ask`, saying why each
/// other line doesn't; false once the answers end.
fn answer(
    carried: &mut CarriedPatch,
    log: &mut PatchLog,
    world: &mut World<'_>,
    answers: &mut dyn Answers,
    ask: &AskView,
    repo: &Path,
) -> anyhow::Result<bool> {
    while let Some(line) = answers
        .line()
        .context("couldn't read an answer from stdin")?
    {
        let cmd = match answer_command(world, ask, &line, repo) {
            Ok(cmd) => cmd,
            Err(reason) => {
                say(&format!("not an answer: {reason}"));
                continue;
            }
        };
        match carried.decide(&cmd) {
            Ok(events) => {
                if let PatchCommand::Answer {
                    action: Some(Action::FollowUp { workflow }),
                    ..
                } = &cmd
                {
                    warn(workflow);
                }
                carried.append(log, world, &events)?;
                return Ok(true);
            }
            Err(reason) => say(&format!("can't answer that: {reason}")),
        }
    }
    Ok(false)
}

/// The command a person's `line` makes of an answer to `ask`.
fn answer_command(
    world: &mut World<'_>,
    ask: &AskView,
    line: &str,
    repo: &Path,
) -> Result<PatchCommand, String> {
    let read = read_answer(ask.kind, line).map_err(|error| error.to_string())?;
    let action = match read.action {
        Some(LineAction::Action(action)) => Some(action),
        Some(LineAction::FollowUp { workflow }) => Some(Action::FollowUp {
            workflow: Box::new(follow_up_workflow(repo, &workflow)?),
        }),
        None => None,
    };
    Ok(PatchCommand::Answer {
        ask: ask.ask,
        choice: None,
        text: read.text,
        action,
        review: read.review,
        next: world.ids.ask(),
        by: By::Person,
        via: Via::Cli,
        now: world.clock.now(),
    })
}

/// The workflow a Follow up names: a path when it has a `/` or ends in
/// `.toml`, else `<repo>/.patchbay/workflows/<name>.toml`. Checked as
/// `start` checks its own; its warnings wait until the answer is taken.
fn follow_up_workflow(repo: &Path, named: &str) -> Result<ValidWorkflow, String> {
    let path = if named.contains('/') || named.ends_with(".toml") {
        PathBuf::from(named)
    } else {
        let dir = repo.join(".patchbay").join("workflows");
        let path = dir.join(format!("{named}.toml"));
        if !path.is_file() {
            return Err(format!(
                "no workflow `{named}` in {}; it has: {}",
                dir.display(),
                workflow_names(&dir)
            ));
        }
        path
    };
    let workflow = load(&path).map_err(StartError::message)?;
    shell_steps_only(&workflow).map_err(StartError::message)?;
    Ok(workflow)
}

/// The workflows in `dir` by name, or `none`.
fn workflow_names(dir: &Path) -> String {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
                .filter_map(|path| Some(path.file_stem()?.to_string_lossy().into_owned()))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    if names.is_empty() {
        return "none".to_string();
    }
    names.join(", ")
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
