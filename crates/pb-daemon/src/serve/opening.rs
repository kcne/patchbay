//! A client's `patch.start`: the checks `patchbayd start` makes, then
//! `PatchOpened` on disk, so the id the client gets is real.

use std::path::Path;

use anyhow::Context;
use pb_core::{Autonomy, Brief, Decider, Patch, PatchCommand, PatchName, PatchState, WorkdirSpec};
use pb_git::default_worktree_path;
use pb_proto::{PatchStart, PatchSummary, RpcError, code};
use tracing::warn;

use super::registry::internal;
use super::rows;
use crate::carry::{Clock, Ids};
use crate::foreground::{RandomIds, SystemClock};
use crate::log::PatchLog;
use crate::login_env::StepEnvironment;
use crate::name;
use crate::start::{StartError, branch, check};
use crate::stop::Ending;
use crate::workflow_file::{WorkflowFileError, parse, warnings};

/// Checks `params` and opens the patch it asks for; the row of the opened
/// patch. A refusal writes nothing. `listed` are the names patches already have.
pub(super) fn open(
    data: &Path,
    params: PatchStart,
    listed: &[String],
) -> Result<PatchSummary, RpcError> {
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
    // Not tied to the patch's own run: it only reads the login shell.
    let ending = Ending::new();
    let environment = StepEnvironment::new(&ending);
    let checked = check(
        workflow,
        Path::new(&params.repo),
        wanted,
        listed,
        data,
        (&environment, &ending),
    )
    .map_err(|error| match error {
        StartError::Invalid(message) => invalid(message),
        StartError::Other(error) => internal(format!("{error:#}")),
    })?;
    write(data, params, checked).map_err(|error| internal(format!("{error:#}")))
}

fn write(
    data: &Path,
    params: PatchStart,
    checked: crate::start::Checked,
) -> anyhow::Result<PatchSummary> {
    let mut ids = RandomIds;
    let patch = ids.patch();
    let open = PatchCommand::Open {
        patch,
        workdir: WorkdirSpec::Worktree {
            repo: checked.repo.clone(),
            path: default_worktree_path(data, &checked.repo, &checked.name),
        },
        branch: params
            .branch
            .map_or_else(|| branch(&checked.name), pb_core::Branch::new),
        name: checked.name,
        workflow: checked.workflow,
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
    Ok(rows::summary(patch, &folded))
}

fn invalid(message: String) -> RpcError {
    RpcError {
        code: code::INVALID_PARAMS,
        message,
        data: None,
    }
}
