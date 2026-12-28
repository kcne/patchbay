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
use thiserror::Error;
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
/// How long `gh` gets to answer (`PATCHBAY_GH_LIMIT_MS` in tests).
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
    /// The `origin` the rest was found on.
    url: Option<String>,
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
        let pushed: HashMap<PatchId, Option<String>> = self
            .seen
            .iter()
            .filter(|(_, seen)| seen.pushed)
            .map(|(patch, seen)| (*patch, seen.url.clone()))
            .collect();
        let mut found = tokio::task::spawn_blocking(move || read_git(targets, &pushed))
            .await
            .ok()?;
        // The URLs first: a slow `gh` mustn't hold them up.
        for (target, url, pushed) in &found {
            let seen = self.seen.entry(target.patch).or_default();
            if seen.url != *url {
                // Another repo, or none: the old one's pull request isn't its.
                seen.url = url.clone();
                seen.pr = None;
                seen.asked = None;
            }
            seen.pushed = *pushed;
            self.tell(target.patch)?;
        }
        // The one that waited longest first, as a hanging `gh` ends the look.
        found.sort_by_key(|(target, ..)| self.seen.get(&target.patch).and_then(|seen| seen.asked));
        let every = stop::delay("PATCHBAY_PR_CHECK_MS", PR_CHECK);
        for (target, url, pushed) in found {
            let seen = self.seen.entry(target.patch).or_default();
            let due = seen.asked.is_none_or(|asked| asked.elapsed() >= every);
            if !(target.open && pushed && url.is_some() && due) {
                continue;
            }
            let answer = self.gh.pull_request(&target, every, &self.ending).await;
            let seen = self.seen.entry(target.patch).or_default();
            seen.asked = Some(Instant::now());
            match answer {
                Ok(pr) => {
                    seen.pr = pr;
                    self.tell(target.patch)?;
                }
                // The next look tells new patches' URLs before it asks for more.
                Err(Failure::TimedOut) => break,
                // A failure keeps what was last found.
                Err(Failure::Other(_)) => {}
            }
        }
        Some(())
    }

    /// Tells the registry what is known of `patch`, if that changed.
    fn tell(&mut self, patch: PatchId) -> Option<()> {
        let seen = self.seen.entry(patch).or_default();
        let remote = Remote {
            url: seen.url.clone(),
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
/// `pushed` holds the patches already seen there, each with the URL it was
/// seen at. A closed patch isn't looked up, so its branch isn't looked for.
fn read_git(
    targets: Vec<Target>,
    pushed: &HashMap<PatchId, Option<String>>,
) -> Vec<(Target, Option<String>, bool)> {
    let mut urls: HashMap<PathBuf, Option<String>> = HashMap::new();
    targets
        .into_iter()
        .map(|target| {
            let url = urls
                .entry(target.repo.clone())
                .or_insert_with(|| pb_git::remote_url(&target.repo))
                .clone();
            let pushed = pushed.get(&target.patch) == Some(&url)
                || target.open && url.is_some() && pb_git::on_origin(&target.repo, &target.branch);
            (target, url, pushed)
        })
        .collect()
}

/// The `gh` CLI, run with the login shell's environment.
#[derive(Default)]
struct Gh {
    env: Option<LoginEnv>,
    /// Whether the last lookup failed.
    failing: bool,
    /// The repos a failure was already logged for.
    failed: HashSet<PathBuf>,
}

/// The login shell's environment, as read at `read`.
struct LoginEnv {
    vars: Vec<(OsString, OsString)>,
    read: Instant,
}

/// Why `gh` couldn't say what a branch's pull request is.
#[derive(Debug, PartialEq, Eq, Error)]
enum Failure {
    #[error("gh didn't answer in time")]
    TimedOut,
    #[error("{0}")]
    Other(String),
}

/// What `gh pr view --json number,url,state,isDraft,headRefName` prints.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Viewed {
    number: u64,
    url: String,
    state: String,
    is_draft: bool,
    head_ref_name: String,
}

impl Gh {
    /// The pull request of the target's branch, if it has one. A failure is
    /// logged once per repo.
    async fn pull_request(
        &mut self,
        target: &Target,
        every: Duration,
        ending: &Ending,
    ) -> Result<Option<PullRequest>, Failure> {
        let answer = match self.login_env(every, ending).await {
            Ok(vars) => view(&target.repo, &target.branch, vars).await,
            Err(failure) => Err(failure),
        };
        self.failing = answer.is_err();
        if let Err(failure) = &answer
            && self.failed.insert(target.repo.clone())
        {
            warn!(
                "couldn't look up the pull request of {}: {failure}",
                target.repo.display()
            );
        }
        answer
    }

    /// The login shell's environment. While `gh` fails it is read again, at
    /// most once in `every`: `gh` may have been installed since, or the shell
    /// was too slow the last time.
    async fn login_env(
        &mut self,
        every: Duration,
        ending: &Ending,
    ) -> Result<&[(OsString, OsString)], Failure> {
        let fresh = self
            .env
            .take()
            .filter(|env| !self.failing || env.read.elapsed() < every);
        let env = match fresh {
            Some(env) => env,
            None => {
                let ending = ending.clone();
                let read = tokio::task::spawn_blocking(move || {
                    StepEnvironment::new(&ending).get().to_vec()
                });
                LoginEnv {
                    vars: read
                        .await
                        .map_err(|error| Failure::Other(error.to_string()))?,
                    read: Instant::now(),
                }
            }
        };
        Ok(&self.env.insert(env).vars)
    }
}

async fn view(
    repo: &Path,
    branch: &str,
    env: &[(OsString, OsString)],
) -> Result<Option<PullRequest>, Failure> {
    let program = std::env::var_os("PATCHBAY_GH").unwrap_or_else(|| "gh".into());
    let mut command = Command::new(program);
    command
        .args(["pr", "view", branch, "--json"])
        .arg("number,url,state,isDraft,headRefName")
        .current_dir(repo)
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        // Else `gh` answers for another repo than this one.
        .env_remove("GH_REPO")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let limit = stop::delay("PATCHBAY_GH_LIMIT_MS", GH_LIMIT);
    let output = tokio::time::timeout(limit, command.output())
        .await
        .map_err(|_| Failure::TimedOut)?
        .map_err(|error| Failure::Other(format!("couldn't run gh: {error}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("no pull requests found") {
            return Ok(None);
        }
        return Err(Failure::Other(stderr.trim().to_string()));
    }
    parse(&output.stdout, branch)
}

/// The pull request `gh` printed, unless it is another branch's: `gh` reads a
/// branch named `432` as the number of a pull request.
fn parse(printed: &[u8], branch: &str) -> Result<Option<PullRequest>, Failure> {
    let viewed: Viewed = serde_json::from_slice(printed)
        .map_err(|error| Failure::Other(format!("gh printed no PR: {error}")))?;
    if viewed.head_ref_name != branch {
        return Ok(None);
    }
    let state = match viewed.state.as_str() {
        "OPEN" if viewed.is_draft => PrState::Draft,
        "OPEN" => PrState::Open,
        "MERGED" => PrState::Merged,
        "CLOSED" => PrState::Closed,
        other => {
            let unknown = format!("gh named an unknown state `{other}`");
            return Err(Failure::Other(unknown));
        }
    };
    Ok(Some(PullRequest {
        number: viewed.number,
        url: viewed.url,
        state,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_counts_only_while_the_pr_is_open() {
        let states: Vec<_> = [("OPEN", false), ("OPEN", true), ("CLOSED", true)]
            .into_iter()
            .map(|(state, is_draft)| {
                let printed = format!(
                    r#"{{"number":1,"url":"u","state":"{state}","isDraft":{is_draft},"headRefName":"b"}}"#
                );
                parse(printed.as_bytes(), "b").map(|pr| pr.map(|pr| pr.state))
            })
            .collect();

        assert_eq!(
            states,
            [PrState::Open, PrState::Draft, PrState::Closed].map(|state| Ok(Some(state)))
        );
    }
}
