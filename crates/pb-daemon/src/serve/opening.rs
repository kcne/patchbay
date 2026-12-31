//! A client's `patch.start`: the checks in `start_checks`, then
//! `PatchOpened` on disk, so the id the client gets is real.

use std::path::{Path, PathBuf};

use anyhow::Context;
use pb_core::{
    Autonomy, Branch, Brief, By, Decider, Driver, HarnessId, Patch, PatchCommand, PatchId,
    PatchName, PatchState, WorkdirSpec,
};
use pb_git::{common_dir, default_worktree_path};
use pb_proto::{PatchStart, PatchSummary, RpcError, WorkflowList, code};
use tracing::warn;

use super::registry::internal;
use super::rows::{self, Shape};
use crate::carry::{Clock, Ids};
use crate::log::PatchLog;
use crate::login_env::StepEnvironment;
use crate::name;
use crate::start_checks::{
    self, StartError, Taken, branch, existing_branch, free_branch, free_name,
};
use crate::stop::Ending;
use crate::workflow_file::{self, WorkflowFileError, parse, warnings};
use crate::world::{RandomIds, SystemClock};

/// The patch whose Conductor asked for a start.
pub(super) struct Parent {
    pub(super) patch: PatchId,
    /// The repo its row names.
    pub(super) repo: PathBuf,
}

/// A `patch.start` that was checked and waits for its name.
pub(super) struct Checked {
    params: PatchStart,
    /// Who asked for the patch.
    by: By,
    /// The patch whose Conductor asked, when one did.
    parent: Option<PatchId>,
    wanted: PatchName,
    driver: Driver,
    /// The repo's top level.
    repo: PathBuf,
}

impl Checked {
    /// The repo's top level, as patch rows give it.
    pub(super) fn repo(&self) -> String {
        self.repo.display().to_string()
    }
}

/// The slow part of a start, run off the registry's task so `patch.list`
/// never waits on a login shell: the workflow, the name's spelling, the repo,
/// the skills and `claude`. A refusal writes nothing.
/// `stopping` is the daemon's: its end kills the login shell being read.
pub(super) fn check(
    params: PatchStart,
    (by, parent): (By, Option<Parent>),
    stopping: &Ending,
) -> Result<Checked, RpcError> {
    let driver = match &params.workflow {
        Some(source) => {
            let workflow = parse(&source.text, &source.path).map_err(|error| match error {
                WorkflowFileError::Invalid(message) => invalid(message),
                other => internal(other.to_string()),
            })?;
            for line in warnings(&workflow) {
                warn!("{}: {line}", source.path);
            }
            Driver::Workflow(Box::new(workflow))
        }
        None => session(),
    };
    let wanted = match &params.name {
        Some(name) => {
            PatchName::new(name.as_str()).map_err(|error| invalid(format!("name: {error}")))?
        }
        None => name::slug(&params.brief),
    };
    if params.reuse_branch && params.branch.is_none() {
        return Err(invalid("reuse_branch needs a branch".to_string()));
    }
    let repo = absolute(&params.repo)?;
    let repo = match &parent {
        Some(parent) if same_repo(repo, &parent.repo) => &parent.repo,
        _ => repo,
    };
    // Not tied to the patch's own run: it only reads the login shell.
    let environment = StepEnvironment::new(stopping);
    let repo =
        start_checks::check(&driver.graph(), repo, (&environment, stopping)).map_err(refusal)?;
    Ok(Checked {
        params,
        by,
        parent: parent.map(|parent| parent.patch),
        wanted,
        driver,
        repo,
    })
}

/// Whether `given` is in a checkout of `repo`, a linked worktree included. A
/// Conductor works in one, and a patch opened on it would start from the
/// parent's branch and lose its repo with the parent's workdir. One git can't
/// read is not the same: the check that follows says what is wrong with it.
fn same_repo(given: &Path, repo: &Path) -> bool {
    let git_dir = |at: &Path| common_dir(at).ok()?.canonicalize().ok();
    git_dir(given).is_some_and(|dir| git_dir(repo) == Some(dir))
}

/// `workflow.list`: the workflows of the repo `repo` is in, resolved as
/// `patch.start` resolves it. Runs git and reads files: call it off the
/// runtime.
pub(super) fn workflows(repo: &str) -> Result<WorkflowList, RpcError> {
    let repo = start_checks::repo_top_level(absolute(repo)?).map_err(refusal)?;
    let workflows = workflow_file::list(&repo).map_err(|error| {
        internal(format!(
            "repo {}: couldn't list its workflows: {error}",
            repo.display()
        ))
    })?;
    Ok(WorkflowList::new(workflows))
}

/// A client's `repo`. The daemon's own cwd means nothing to a client (D48).
fn absolute(repo: &str) -> Result<&Path, RpcError> {
    let path = Path::new(repo);
    if !path.is_absolute() {
        return Err(invalid(format!(
            "repo {repo}: must be an absolute path on the daemon's machine"
        )));
    }
    Ok(path)
}

/// Names a checked start and opens it; the row and shape of the opened patch,
/// and its log with the lock held, so the lock is never let go between the
/// opening and the patch's actor (#259). Run in the registry's order, so two
/// starts see each other's names and branches.
pub(super) fn open(
    data: &Path,
    checked: Checked,
    taken: Taken<'_>,
) -> Result<(PatchSummary, Shape, PatchLog), RpcError> {
    let Checked {
        params,
        by,
        parent,
        wanted,
        driver,
        repo,
    } = checked;
    let name = free_name(data, &repo, &wanted, taken).map_err(refusal)?;
    let branch = match &params.branch {
        Some(wanted) if params.reuse_branch => {
            existing_branch(&repo, Branch::new(wanted), taken).map_err(refusal)?
        }
        Some(wanted) => free_branch(&repo, Branch::new(wanted), taken).map_err(refusal)?,
        None => branch(&name),
    };
    write(data, (params, by, parent), (driver, &repo), (name, branch))
        .map_err(|error| internal(format!("{error:#}")))
}

/// What `patch.start` runs with no workflow: Claude Code with the user's
/// default model.
pub(super) fn session() -> Driver {
    Driver::Session {
        harness: HarnessId::ClaudeCode,
        model: None,
        effort: None,
    }
}

fn refusal(error: StartError) -> RpcError {
    match error {
        StartError::Invalid(message) => invalid(message),
        StartError::Other(error) => internal(format!("{error:#}")),
    }
}

fn write(
    data: &Path,
    (params, by, parent): (PatchStart, By, Option<PatchId>),
    (driver, repo): (Driver, &Path),
    (name, branch): (PatchName, Branch),
) -> anyhow::Result<(PatchSummary, Shape, PatchLog)> {
    let mut ids = RandomIds;
    let patch = ids.patch();
    let open = PatchCommand::Open {
        patch,
        workdir: {
            let (repo, path) = (repo.to_path_buf(), default_worktree_path(data, repo, &name));
            if params.reuse_branch {
                WorkdirSpec::ReusedBranch { repo, path }
            } else {
                WorkdirSpec::Worktree { repo, path }
            }
        },
        branch,
        name,
        driver: driver.clone(),
        brief: Brief::new(params.brief),
        autonomy: params.autonomy.unwrap_or(Autonomy::Auto),
        by,
        parent,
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
    let shape = rows::shape(&driver, &state, &Default::default());
    Ok((rows::summary(patch, &folded), shape, log))
}

fn invalid(message: String) -> RpcError {
    RpcError {
        code: code::INVALID_PARAMS,
        message,
        data: None,
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use pb_proto::WorkflowSource;

    use super::*;
    use crate::workflow_file::load;

    #[test]
    fn an_opened_patchs_log_stays_locked_until_its_actor_has_it() {
        let dir = tempfile::tempdir().expect("dir");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["commit", "-q", "--allow-empty", "-m", "first"],
        ] {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(["-c", "user.name=QA", "-c", "user.email=qa@patchbay.invalid"])
                .args(args)
                .output()
                .expect("git runs");
            assert!(output.status.success(), "git {args:?}");
        }
        let file = dir.path().join("check.toml");
        let text = "name = \"Check\"\nstart = \"check\"\n\n[[step]]\nid = \"check\"\nkind = \"shell\"\ncommand = \"true\"\n";
        std::fs::write(&file, text).expect("workflow");
        let checked = Checked {
            by: pb_core::By::Person,
            parent: None,
            params: PatchStart {
                repo: dir.path().display().to_string(),
                workflow: Some(WorkflowSource {
                    text: text.to_string(),
                    path: file.display().to_string(),
                }),
                brief: "check".to_string(),
                name: None,
                branch: None,
                reuse_branch: false,
                autonomy: None,
            },
            wanted: PatchName::new("check").expect("name"),
            driver: Driver::Workflow(Box::new(load(&file).expect("valid workflow"))),
            repo: dir.path().to_path_buf(),
        };
        let taken = Taken {
            names: &[],
            branches: &[],
            open: &[],
        };

        let (_, _, log) = open(dir.path(), checked, taken).expect("opens");

        // Another handle on the log file, as a forked child's would be.
        let other = File::open(log.path()).expect("log file");
        assert!(matches!(
            other.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
    }

    /// qa: `patch.start` with no workflow opens a session phase; the view the
    /// registry holds until the actor's first report must not show a graph.
    #[test]
    fn a_session_start_shows_no_graph_before_its_actor_reports() {
        let dir = tempfile::tempdir().expect("dir");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["commit", "-q", "--allow-empty", "-m", "first"],
        ] {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(["-c", "user.name=QA", "-c", "user.email=qa@patchbay.invalid"])
                .args(args)
                .output()
                .expect("git runs");
            assert!(output.status.success(), "git {args:?}");
        }
        let driver = session();
        let checked = Checked {
            by: pb_core::By::Person,
            parent: None,
            params: PatchStart {
                repo: dir.path().display().to_string(),
                workflow: None,
                brief: "chat".to_string(),
                name: None,
                branch: None,
                reuse_branch: false,
                autonomy: None,
            },
            wanted: PatchName::new("chat").expect("name"),
            repo: dir.path().to_path_buf(),
            driver,
        };
        let taken = Taken {
            names: &[],
            branches: &[],
            open: &[],
        };

        let (summary, shape, _log) = open(dir.path(), checked, taken).expect("opens");

        let view = super::super::rows::view(summary, &shape, vec![]);
        assert_eq!(view.graph, None, "a session phase has no graph");
    }
}
