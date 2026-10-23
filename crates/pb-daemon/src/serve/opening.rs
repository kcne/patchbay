//! A client's `patch.start`: the checks `patchbayd start` makes, then
//! `PatchOpened` on disk, so the id the client gets is real.

use std::path::Path;

use anyhow::Context;
use pb_core::{
    Autonomy, Branch, Brief, Decider, Patch, PatchCommand, PatchName, PatchState, WorkdirSpec,
};
use pb_git::default_worktree_path;
use pb_proto::{PatchStart, PatchSummary, RpcError, code};
use tracing::warn;

use super::registry::internal;
use super::rows::{self, Shape};
use crate::carry::{Clock, Ids};
use crate::foreground::{RandomIds, SystemClock};
use crate::log::PatchLog;
use crate::login_env::StepEnvironment;
use crate::name;
use crate::start::{self, StartError, Taken, branch, free_branch, free_name};
use crate::stop::Ending;
use crate::workflow_file::{WorkflowFileError, parse, warnings};

/// A `patch.start` that was checked and waits for its name.
pub(super) struct Checked {
    params: PatchStart,
    wanted: PatchName,
    checked: start::Checked,
}

impl Checked {
    /// The repo's top level, as patch rows give it.
    pub(super) fn repo(&self) -> String {
        self.checked.repo.display().to_string()
    }
}

/// The slow part of a start, run off the registry's task so `patch.list`
/// never waits on a login shell: the workflow, the name's spelling, the repo,
/// the skills and `claude`. A refusal writes nothing.
/// `stopping` is the daemon's: its end kills the login shell being read.
pub(super) fn check(params: PatchStart, stopping: &Ending) -> Result<Checked, RpcError> {
    let workflow =
        parse(&params.workflow.text, &params.workflow.path).map_err(|error| match error {
            WorkflowFileError::Invalid(message) => invalid(message),
            other => internal(other.to_string()),
        })?;
    for line in warnings(&workflow) {
        warn!("{}: {line}", params.workflow.path);
    }
    let wanted = match &params.name {
        Some(name) => {
            PatchName::new(name.as_str()).map_err(|error| invalid(format!("name: {error}")))?
        }
        None => name::slug(&params.brief),
    };
    // The daemon's own cwd means nothing to a client (D48).
    let repo = Path::new(&params.repo);
    if !repo.is_absolute() {
        return Err(invalid(format!(
            "repo {}: must be an absolute path on the daemon's machine",
            params.repo
        )));
    }
    // Not tied to the patch's own run: it only reads the login shell.
    let environment = StepEnvironment::new(stopping);
    let checked = start::check(workflow, repo, (&environment, stopping)).map_err(refusal)?;
    Ok(Checked {
        params,
        wanted,
        checked,
    })
}

/// Names a checked start and opens it; the row and shape of the opened patch. Run in
/// the registry's order, so two starts see each other's names and branches.
pub(super) fn open(
    data: &Path,
    checked: Checked,
    taken: Taken<'_>,
) -> Result<(PatchSummary, Shape), RpcError> {
    let Checked {
        params,
        wanted,
        checked,
    } = checked;
    let name = free_name(data, &checked.repo, &wanted, taken).map_err(refusal)?;
    let branch = match &params.branch {
        Some(wanted) => free_branch(&checked.repo, Branch::new(wanted), taken).map_err(refusal)?,
        None => branch(&name),
    };
    write(data, params, checked, (name, branch)).map_err(|error| internal(format!("{error:#}")))
}

fn refusal(error: StartError) -> RpcError {
    match error {
        StartError::Invalid(message) => invalid(message),
        StartError::Other(error) => internal(format!("{error:#}")),
    }
}

fn write(
    data: &Path,
    params: PatchStart,
    checked: start::Checked,
    (name, branch): (PatchName, Branch),
) -> anyhow::Result<(PatchSummary, Shape)> {
    let mut ids = RandomIds;
    let patch = ids.patch();
    let open = PatchCommand::Open {
        patch,
        workdir: WorkdirSpec::Worktree {
            repo: checked.repo.clone(),
            path: default_worktree_path(data, &checked.repo, &name),
        },
        branch,
        name,
        workflow: checked.workflow.clone(),
        brief: Brief::new(params.brief),
        autonomy: params.autonomy.unwrap_or(Autonomy::Auto),
        now: SystemClock.now(),
    };
    let events = Patch::decide(&PatchState::default(), &open).context("PatchOpened was refused")?;
    let mut log = PatchLog::create(data, patch)?;
    log.append(&events)?;
    let state = events.iter().fold(PatchState::default(), |state, event| {
        Patch::evolve(state, event)
    });
    let folded = state.summary().context("the log has no PatchOpened")?;
    // The steps are known now, before the actor's first report.
    let shape = rows::shape(&checked.workflow, &state, &Default::default());
    Ok((rows::summary(patch, &folded), shape))
}

fn invalid(message: String) -> RpcError {
    RpcError {
        code: code::INVALID_PARAMS,
        message,
        data: None,
    }
}
