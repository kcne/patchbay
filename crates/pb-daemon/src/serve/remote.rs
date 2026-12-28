//! A patch's `origin` URL and pull request, looked up beside the patches: the
//! registry keeps what was found, in memory only, so a restart looks it up
//! again. Nothing here touches a patch's actor, so a slow or failing `gh`
//! never holds a patch up.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use pb_core::PatchId;
use pb_proto::{PrState, PullRequest};
use serde::Deserialize;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior};
use tracing::warn;

use super::registry::Inbox;
use crate::login_env::StepEnvironment;
use crate::stop::{self, Ending};

/// How often the watcher looks for a new patch or a new push; both are local reads.
const CHECK: Duration = Duration::from_secs(5);
/// How often an open patch's pull request is asked for again.
const PR_CHECK: Duration = Duration::from_secs(5 * 60);
/// How long `gh` gets to answer.
const GH_LIMIT: Duration = Duration::from_secs(30);

/// A listed patch, as far as its remote goes.
pub(super) struct Target {
    pub(super) patch: PatchId,
    pub(super) repo: PathBuf,
    pub(super) branch: String,
    /// Only an open patch's pull request is asked for.
    pub(super) open: bool,
}

/// What is known of a patch's remote.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Remote {
    pub(super) url: Option<String>,
    pub(super) pr: Option<PullRequest>,
}

/// What the watcher remembers of a patch between looks.
#[derive(Default)]
struct Seen {
    /// Once on `origin`, a branch stays looked up: a merge may delete it there.
    pushed: bool,
    asked: Option<Instant>,
    pr: Option<PullRequest>,
    /// What the registry was last told.
    told: Option<Remote>,
}

/// Looks up every listed patch's remote until the registry is gone or the
/// task is aborted, which kills a running `gh`. `ending` stops the read of the
/// login shell's environment.
pub(super) async fn watch(inbox: mpsc::UnboundedSender<Inbox>, ending: Ending) {
    let mut tick = tokio::time::interval(stop::delay("PATCHBAY_REMOTE_CHECK_MS", CHECK));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut watcher = Watcher {
        inbox,
        ending,
        gh: Gh::default(),
        seen: HashMap::new(),
    };
    loop {
        tick.tick().await;
        if watcher.look().await.is_none() {
            return;
        }
    }
}

struct Watcher {
    inbox: mpsc::UnboundedSender<Inbox>,
    ending: Ending,
    gh: Gh,
    seen: HashMap<PatchId, Seen>,
}

impl Watcher {
    /// One look at every patch. `None` once the daemon is stopping.
    async fn look(&mut self) -> Option<()> {
        let (send, receive) = oneshot::channel();
        self.inbox.send(Inbox::RemoteTargets(send)).ok()?;
        let targets = receive.await.ok()?;
        self.seen
            .retain(|patch, _| targets.iter().any(|target| target.patch == *patch));
        let pushed: HashSet<PatchId> = self
            .seen
            .iter()
            .filter(|(_, seen)| seen.pushed)
            .map(|(patch, _)| *patch)
            .collect();
        let found = tokio::task::spawn_blocking(move || read_git(targets, &pushed))
            .await
            .ok()?;
        // The URLs first: a slow `gh` mustn't hold them up.
        for (target, url, pushed) in &found {
            let seen = self.seen.entry(target.patch).or_default();
            seen.pushed = *pushed;
            self.tell(target.patch, url.clone())?;
        }
        let every = stop::delay("PATCHBAY_PR_CHECK_MS", PR_CHECK);
        for (target, url, pushed) in found {
            let seen = self.seen.entry(target.patch).or_default();
            let due = seen.asked.is_none_or(|asked| asked.elapsed() >= every);
            if !(target.open && pushed && url.is_some() && due) {
                continue;
            }
            let answer = self.gh.pull_request(&target, &self.ending).await;
            let seen = self.seen.entry(target.patch).or_default();
            seen.asked = Some(Instant::now());
            // A failure keeps what was last found.
            if let Some(pr) = answer {
                seen.pr = pr;
                self.tell(target.patch, url)?;
            }
        }
        Some(())
    }

    /// Tells the registry what is known of `patch`, if that changed.
    fn tell(&mut self, patch: PatchId, url: Option<String>) -> Option<()> {
        let seen = self.seen.entry(patch).or_default();
        let remote = Remote {
            url,
            pr: seen.pr.clone(),
        };
        if seen.told.as_ref() != Some(&remote) {
            seen.told = Some(remote.clone());
            self.inbox.send(Inbox::Remote(patch, remote)).ok()?;
        }
        Some(())
    }
}

/// Each target with its repo's `origin` URL and whether its branch is there.
fn read_git(
    targets: Vec<Target>,
    pushed: &HashSet<PatchId>,
) -> Vec<(Target, Option<String>, bool)> {
    let mut urls: HashMap<PathBuf, Option<String>> = HashMap::new();
    targets
        .into_iter()
        .map(|target| {
            let url = urls
                .entry(target.repo.clone())
                .or_insert_with(|| pb_git::remote_url(&target.repo))
                .clone();
            let pushed = pushed.contains(&target.patch)
                || url.is_some() && pb_git::on_origin(&target.repo, &target.branch);
            (target, url, pushed)
        })
        .collect()
}

/// The `gh` CLI, run with the login shell's environment.
#[derive(Default)]
struct Gh {
    env: Option<Vec<(OsString, OsString)>>,
    /// The repos a failure was already logged for.
    failed: HashSet<PathBuf>,
}

/// What `gh pr view --json number,url,state,isDraft` prints.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Viewed {
    number: u64,
    url: String,
    state: String,
    is_draft: bool,
}

impl Gh {
    /// The pull request of the target's branch, `Some(None)` when it has none,
    /// and `None` when `gh` couldn't say, which is logged once per repo.
    async fn pull_request(
        &mut self,
        target: &Target,
        ending: &Ending,
    ) -> Option<Option<PullRequest>> {
        if self.env.is_none() {
            let ending = ending.clone();
            let read =
                tokio::task::spawn_blocking(move || StepEnvironment::new(&ending).get().to_vec());
            self.env = Some(read.await.ok()?);
        }
        let env = self.env.as_deref().unwrap_or_default();
        match view(&target.repo, &target.branch, env).await {
            Ok(pr) => Some(pr),
            Err(error) => {
                if self.failed.insert(target.repo.clone()) {
                    warn!(
                        "couldn't look up the pull request of {}: {error}",
                        target.repo.display()
                    );
                }
                None
            }
        }
    }
}

async fn view(
    repo: &Path,
    branch: &str,
    env: &[(OsString, OsString)],
) -> Result<Option<PullRequest>, String> {
    let program = std::env::var_os("PATCHBAY_GH").unwrap_or_else(|| "gh".into());
    let mut command = Command::new(program);
    command
        .args(["pr", "view", branch, "--json", "number,url,state,isDraft"])
        .current_dir(repo)
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        // Else `gh` answers for another repo than this one.
        .env_remove("GH_REPO")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(GH_LIMIT, command.output())
        .await
        .map_err(|_| "gh didn't answer in time".to_string())?
        .map_err(|error| format!("couldn't run gh: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("no pull requests found") {
            return Ok(None);
        }
        return Err(stderr.trim().to_string());
    }
    parse(&output.stdout).map(Some)
}

fn parse(printed: &[u8]) -> Result<PullRequest, String> {
    let viewed: Viewed =
        serde_json::from_slice(printed).map_err(|error| format!("gh printed no PR: {error}"))?;
    let state = match viewed.state.as_str() {
        "OPEN" if viewed.is_draft => PrState::Draft,
        "OPEN" => PrState::Open,
        "MERGED" => PrState::Merged,
        "CLOSED" => PrState::Closed,
        other => return Err(format!("gh named an unknown state `{other}`")),
    };
    Ok(PullRequest {
        number: viewed.number,
        url: viewed.url,
        state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_counts_only_while_the_pr_is_open() {
        let states: Vec<_> = [("OPEN", false), ("OPEN", true), ("CLOSED", true)]
            .into_iter()
            .map(|(state, is_draft)| {
                let printed =
                    format!(r#"{{"number":1,"url":"u","state":"{state}","isDraft":{is_draft}}}"#);
                parse(printed.as_bytes()).map(|pr| pr.state)
            })
            .collect();

        assert_eq!(
            states,
            [Ok(PrState::Open), Ok(PrState::Draft), Ok(PrState::Closed)]
        );
    }
}
