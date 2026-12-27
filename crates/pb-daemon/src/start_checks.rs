//! What a `patch.start` checks before it writes anything: the repo, the
//! workflow's skills and `claude`; and the free name and branch it opens on.

use std::path::{Path, PathBuf};

use pb_core::{Branch, HarnessId, PatchName, Step, ValidWorkflow};
use pb_git::{Git, GitCli, GitError, branch_name_is_valid, default_worktree_path, top_level};

use crate::headless::ForegroundClaude;
use crate::login_env::StepEnvironment;
use crate::name;
use crate::skills::{skills_present, user_home};
use crate::stop::Ending;
use crate::workflow_file::{WorkflowFileError, runs_claude};

/// Why a `patch.start` is refused.
pub(crate) enum StartError {
    /// The workflow or the arguments are wrong; nothing was written.
    Invalid(String),
    /// Anything else.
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

/// Checks what a start needs before it writes anything: the repo, the
/// workflow's skills and `claude`; the repo's top level. The name comes
/// after, from [`free_name`].
pub(crate) fn check(
    workflow: &ValidWorkflow,
    repo: &Path,
    (environment, ending): (&StepEnvironment, &Ending),
) -> Result<PathBuf, StartError> {
    let repo = repo_top_level(repo)?;
    claude_only(workflow).map_err(StartError::Invalid)?;
    let home = user_home();
    skills_present(workflow, None, &repo, home.as_deref())?;
    // Found now, so a workflow that can't run is refused before it opens; after
    // the skills, so a missing skill is named even where `claude` isn't there.
    if runs_claude(workflow) {
        ForegroundClaude::new(environment, ending)
            .find()
            .map_err(StartError::Invalid)?;
    }
    Ok(repo)
}

/// Refuses a step of another harness: the daemon only drives Claude Code yet.
pub(crate) fn claude_only(workflow: &ValidWorkflow) -> Result<(), String> {
    let conductor = workflow.workflow().conductor.as_ref();
    if let Some(harness) = conductor.and_then(|table| table.harness.as_ref())
        && *harness != HarnessId::ClaudeCode
    {
        return Err(format!(
            "`[conductor]`: harness `{}` isn't supported yet, only claude-code",
            String::from(harness.clone())
        ));
    }
    for step in &workflow.workflow().steps {
        let harness = match step {
            Step::Agent(step) => &step.harness,
            Step::Route(step) => &step.harness,
            _ => continue,
        };
        if *harness != HarnessId::ClaudeCode {
            return Err(format!(
                "step `{}`: harness `{}` isn't supported yet, only claude-code",
                step.id(),
                String::from(harness.clone())
            ));
        }
    }
    Ok(())
}

/// The top level of the repo `repo` is in; a folder that isn't there or isn't
/// in git is a bad argument.
pub(crate) fn repo_top_level(repo: &Path) -> Result<PathBuf, StartError> {
    // A repo that isn't there is a bad argument, like one outside git.
    let repo = repo.canonicalize().map_err(|error| {
        StartError::Invalid(format!(
            "repo {}: couldn't find the repo: {error}",
            repo.display()
        ))
    })?;
    // Started from a subfolder, the patch is still of the whole repo, `.claude/skills` and all.
    top_level(&repo).map_err(|error| match error {
        GitError::NotARepo { .. } => {
            StartError::Invalid(format!("repo {}: {error}", repo.display()))
        }
        _ => StartError::Other(error.into()),
    })
}

/// What patches already listed have taken, besides what is on disk.
#[derive(Default, Clone, Copy)]
pub(crate) struct Taken<'a> {
    /// Every listed patch's name.
    pub(crate) names: &'a [String],
    /// The branches listed patches of this repo have.
    pub(crate) branches: &'a [String],
    /// The open patches of this repo.
    pub(crate) open: &'a [OpenPatch],
}

/// What an open patch holds, to tell a person whose a branch is.
pub(crate) struct OpenPatch {
    pub(crate) name: String,
    /// The branch it opened with; its workdir may be on another by now.
    pub(crate) branch: String,
    pub(crate) workdir: PathBuf,
}

impl Taken<'_> {
    fn branch(&self, branch: &Branch) -> bool {
        self.branches.iter().any(|taken| taken == branch.as_str())
    }
}

/// The first free name from `wanted` on: chosen before the patch opens, since
/// a taken name in the log would fail the same way on every retry. A repo
/// outside git is a bad argument, refused before anything is written.
pub(crate) fn free_name(
    data: &Path,
    repo: &Path,
    wanted: &PatchName,
    taken: Taken<'_>,
) -> Result<PatchName, StartError> {
    let git = GitCli;
    name::first_free(wanted, |candidate| {
        let path = default_worktree_path(data, repo, candidate);
        let listed = taken.names.iter().any(|name| name == candidate.as_str());
        let branch = branch(candidate);
        Ok(listed || taken.branch(&branch) || git.branch_exists(repo, &branch)? || path.exists())
    })
    .map_err(|error| match error.downcast_ref::<GitError>() {
        Some(not_a_repo @ GitError::NotARepo { .. }) => {
            StartError::Invalid(format!("repo {}: {not_a_repo}", repo.display()))
        }
        _ => StartError::Other(error),
    })
}

/// `wanted`, when git can make it and no branch or listed patch has it yet:
/// an existing branch is never reused, and a refusal writes nothing.
pub(crate) fn free_branch(
    repo: &Path,
    wanted: Branch,
    taken: Taken<'_>,
) -> Result<Branch, StartError> {
    let refused = |why: &str| StartError::Invalid(format!("branch `{}` {why}", wanted.as_str()));
    if !branch_name_is_valid(repo, &wanted).map_err(anyhow::Error::from)? {
        return Err(refused("is not a name git can give a branch"));
    }
    if taken.branch(&wanted)
        || GitCli
            .branch_exists(repo, &wanted)
            .map_err(anyhow::Error::from)?
    {
        return Err(refused("is taken"));
    }
    Ok(wanted)
}

/// `wanted`, when it is there to check out: a local branch or one on
/// `origin`, held by no worktree and no open patch.
pub(crate) fn existing_branch(
    repo: &Path,
    wanted: Branch,
    taken: Taken<'_>,
) -> Result<Branch, StartError> {
    if !branch_name_is_valid(repo, &wanted).map_err(anyhow::Error::from)? {
        return Err(StartError::Invalid(format!(
            "branch `{}` is not a name git can give a branch",
            wanted.as_str()
        )));
    }
    let checked = GitCli.can_check_out(repo, &wanted);
    if let Err(refused @ GitError::BranchInUse { at, .. }) = &checked {
        // git names only the worktree; the person knows the patch.
        let holder = taken.open.iter().find(|p| same_folder(&p.workdir, at));
        return Err(StartError::Invalid(match holder {
            Some(patch) => format!(
                "branch `{}` is checked out by open patch `{}`",
                wanted.as_str(),
                patch.name
            ),
            None => refused.to_string(),
        }));
    }
    // In no worktree: the patch is still making its workdir, or its agent
    // switched away and may come back.
    if let Some(patch) = taken.open.iter().find(|p| p.branch == wanted.as_str()) {
        return Err(StartError::Invalid(format!(
            "branch `{}` belongs to open patch `{}`",
            wanted.as_str(),
            patch.name
        )));
    }
    match checked {
        Ok(()) => Ok(wanted),
        Err(refused @ (GitError::BranchMissing { .. } | GitError::BranchSpelled { .. })) => {
            Err(StartError::Invalid(refused.to_string()))
        }
        Err(error) => Err(StartError::Other(error.into())),
    }
}

/// Whether both paths are one folder, one of them maybe through a symlink. A
/// folder that is gone is compared by its path alone.
fn same_folder(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// `pb/<name>`.
pub(crate) fn branch(name: &PatchName) -> Branch {
    Branch::new(format!("pb/{name}"))
}
