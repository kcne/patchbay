//! The patch tree's model: Repo → Patch, what each row says, and what the
//! person pinned, ordered and collapsed (saved with the layout).

use pb_proto::{AskView, PatchId, PatchStatus, PatchSummary, PatchView, RunKey, RunState};
use serde::{Deserialize, Serialize};

/// What the person did to the tree.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct TreeState {
    /// Repos by path, on top of the rest.
    pinned_repos: Vec<String>,
    pinned_patches: Vec<PatchId>,
    /// The order the person dragged the repos into; a repo not in it follows, A→Z.
    repo_order: Vec<String>,
    collapsed: Vec<String>,
    /// Patches in the order the app first saw them, newest first. A patch row
    /// carries no time it was made, and its status time moves, so this keeps
    /// the order still.
    order: Vec<PatchId>,
}

/// Puts `item` in `list`, or takes it out.
fn toggle<T: PartialEq>(list: &mut Vec<T>, item: T) {
    match list.iter().position(|held| *held == item) {
        Some(at) => {
            list.remove(at);
        }
        None => list.push(item),
    }
}

impl TreeState {
    /// Puts the patches not seen before on top. True when there was one.
    pub(crate) fn note(&mut self, patches: &[PatchSummary]) -> bool {
        let mut new: Vec<&PatchSummary> = patches
            .iter()
            .filter(|patch| !self.order.contains(&patch.id))
            .collect();
        new.sort_by_key(|patch| std::cmp::Reverse(patch.status_since));
        let found = !new.is_empty();
        self.order.splice(0..0, new.iter().map(|patch| patch.id));
        found
    }

    /// The repos of `patches`, each once, the one with the newest patch first.
    pub(crate) fn repos_newest_first(&self, patches: &[PatchSummary]) -> Vec<String> {
        let mut repos: Vec<String> = Vec::new();
        for id in &self.order {
            if let Some(patch) = patches.iter().find(|patch| patch.id == *id)
                && !repos.contains(&patch.repo)
            {
                repos.push(patch.repo.clone());
            }
        }
        repos
    }

    pub(crate) fn pin_repo(&mut self, repo: &str) {
        toggle(&mut self.pinned_repos, repo.to_string());
    }

    pub(crate) fn pin_patch(&mut self, patch: PatchId) {
        toggle(&mut self.pinned_patches, patch);
    }

    pub(crate) fn collapse(&mut self, repo: &str) {
        toggle(&mut self.collapsed, repo.to_string());
    }

    /// Puts `repo` where `onto` is: above it when it came from below, below it
    /// otherwise. `patches` are all of them: the repos a filter or a scope
    /// hides keep their places. Pinned repos stay on top: dropped on one, an
    /// unpinned repo goes right under them, and a pinned repo dropped among the
    /// unpinned stays where it is.
    pub(crate) fn move_repo(&mut self, repo: &str, onto: &str, patches: &[PatchSummary]) {
        let mut order = self.full_order(patches);
        let pinned = |name: &str| self.pinned_repos.iter().any(|held| held == name);
        let at = |name: &str| order.iter().position(|held| held == name);
        let to = match (pinned(repo), pinned(onto)) {
            (true, false) => return,
            (false, true) => order.iter().position(|held| !pinned(held)),
            _ => at(onto),
        };
        let (Some(from), Some(to)) = (at(repo), to) else {
            return;
        };
        let moved = order.remove(from);
        order.insert(to, moved);
        self.repo_order = order;
    }

    /// Every repo, pins aside: the dragged ones, with those that have no patch
    /// now, then the rest A→Z.
    fn full_order(&self, patches: &[PatchSummary]) -> Vec<String> {
        let mut rest: Vec<&str> = patches
            .iter()
            .map(|patch| patch.repo.as_str())
            .filter(|repo| !self.repo_order.iter().any(|held| held == repo))
            .collect();
        rest.sort_by_key(|path| (repo_name(path).to_lowercase(), *path));
        rest.dedup();
        let dragged = self.repo_order.iter().cloned();
        dragged
            .chain(rest.into_iter().map(str::to_string))
            .collect()
    }
}

/// Which patches the tree lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Filter {
    #[default]
    All,
    NeedsYou,
    Running,
    Failed,
    /// Closed patches.
    History,
}

/// What a patch row's icon says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowState {
    NeedsYou,
    Running,
    Failed,
    Finished,
    Waiting,
    Paused,
    Closed,
}

impl RowState {
    /// The states a repo row counts, in the order it shows them.
    pub(crate) const COUNTED: [RowState; 4] = [
        RowState::NeedsYou,
        RowState::Running,
        RowState::Failed,
        RowState::Finished,
    ];

    /// The state's name in ids.
    pub(crate) fn slug(self) -> &'static str {
        match self {
            RowState::NeedsYou => "needs-you",
            RowState::Running => "running",
            RowState::Failed => "failed",
            RowState::Finished => "finished",
            RowState::Waiting => "waiting",
            RowState::Paused => "paused",
            RowState::Closed => "closed",
        }
    }

    pub(crate) fn of(patch: &PatchSummary, asks: &[AskView]) -> Self {
        // A closed patch is closed whatever else it was.
        if patch.status == PatchStatus::Closed {
            return RowState::Closed;
        }
        // The daemon's own work failed (`failed(workdir)`), or a run said it did.
        let failed = asks
            .iter()
            .filter(|ask| ask.patch == patch.id)
            .filter_map(|ask| ask.why.as_deref())
            .any(|why| why.starts_with("failed") || why == "ended(fail)");
        if patch.stuck.is_some() || failed {
            return RowState::Failed;
        }
        match patch.status {
            PatchStatus::NeedsYou => RowState::NeedsYou,
            PatchStatus::Running => RowState::Running,
            PatchStatus::Finished => RowState::Finished,
            PatchStatus::Paused => RowState::Paused,
            _ => RowState::Waiting,
        }
    }
}

impl Filter {
    pub(crate) fn lists(self, patch: &PatchSummary, asks: &[AskView]) -> bool {
        let state = RowState::of(patch, asks);
        if state == RowState::Closed {
            return self == Filter::History;
        }
        match self {
            Filter::All => true,
            Filter::NeedsYou => {
                patch.status == PatchStatus::NeedsYou || asks.iter().any(|a| a.patch == patch.id)
            }
            Filter::Running => state == RowState::Running,
            Filter::Failed => state == RowState::Failed,
            Filter::History => false,
        }
    }
}

/// One patch in the tree.
#[derive(Debug, Clone)]
pub(crate) struct PatchNode<'a> {
    pub(crate) patch: &'a PatchSummary,
    pub(crate) state: RowState,
    pub(crate) pinned: bool,
}

/// One repo and the patches listed under it.
#[derive(Debug, Clone)]
pub(crate) struct RepoNode<'a> {
    /// The repo's path, which tells repos apart.
    pub(crate) path: &'a str,
    pub(crate) pinned: bool,
    pub(crate) collapsed: bool,
    /// The states of its open patches, whatever the filter shows.
    pub(crate) counts: Vec<(RowState, usize)>,
    pub(crate) patches: Vec<PatchNode<'a>>,
}

/// The last part of a repo's path. A patch the daemon can't read has none.
pub(crate) fn repo_name(path: &str) -> &str {
    if path.is_empty() {
        return "Unreadable";
    }
    path.rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or(path)
}

/// The tree under `filter`: repos with nothing to list are left out.
pub(crate) fn tree<'a>(
    patches: &'a [PatchSummary],
    asks: &[AskView],
    state: &TreeState,
    filter: Filter,
) -> Vec<RepoNode<'a>> {
    let order = state.full_order(patches);
    let mut paths: Vec<&str> = patches.iter().map(|patch| patch.repo.as_str()).collect();
    paths.sort_by_key(|path| {
        let pinned = state.pinned_repos.iter().any(|held| held == path);
        (!pinned, order.iter().position(|held| held == path))
    });
    paths.dedup();
    paths
        .into_iter()
        .filter_map(|path| {
            let of_repo = || patches.iter().filter(move |patch| patch.repo == path);
            let mut listed: Vec<PatchNode<'a>> = of_repo()
                .filter(|patch| filter.lists(patch, asks))
                .map(|patch| PatchNode {
                    patch,
                    state: RowState::of(patch, asks),
                    pinned: state.pinned_patches.contains(&patch.id),
                })
                .collect();
            if listed.is_empty() {
                return None;
            }
            listed.sort_by_key(|node| {
                // History is newest closed first; its patches move no more.
                let closed = (filter == Filter::History)
                    .then_some(std::cmp::Reverse(node.patch.status_since));
                let seen = state.order.iter().position(|id| *id == node.patch.id);
                (!node.pinned, closed, seen)
            });
            let counts = RowState::COUNTED
                .into_iter()
                .map(|counted| {
                    let n = of_repo()
                        .filter(|patch| RowState::of(patch, asks) == counted)
                        .count();
                    (counted, n)
                })
                .filter(|(_, n)| *n > 0)
                .collect();
            Some(RepoNode {
                path,
                pinned: state.pinned_repos.iter().any(|held| held == path),
                collapsed: state.collapsed.iter().any(|held| held == path),
                counts,
                patches: listed,
            })
        })
        .collect()
}

/// The patches of the rows a person can see, top to bottom.
pub(crate) fn visible(tree: &[RepoNode<'_>]) -> Vec<PatchId> {
    tree.iter()
        .filter(|repo| !repo.collapsed)
        .flat_map(|repo| repo.patches.iter().map(|node| node.patch.id))
        .collect()
}

/// A patch's name. One the daemon can't read has none: the start of its id.
pub(crate) fn name(patch: &PatchSummary) -> String {
    if patch.name.is_empty() {
        patch.id.to_string().chars().take(8).collect()
    } else {
        patch.name.clone()
    }
}

/// What a patch is called in a row: its title, else the brief's first line,
/// else its name.
pub(crate) fn title(patch: &PatchSummary) -> String {
    patch
        .title
        .as_deref()
        .or_else(|| patch.brief.lines().map(str::trim).find(|l| !l.is_empty()))
        .map_or_else(|| name(patch), str::to_string)
}

/// What the right of a row's second line says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Now {
    Ask { run: Option<String>, text: String },
    Run { label: String, session: bool },
    Nothing,
}

/// A run as its step and number, without the phase.
pub(crate) fn run_label(key: &RunKey) -> String {
    key.path.last().map_or_else(
        || key.to_string(),
        |last| format!("{}#{}", last.step, last.n),
    )
}

/// The patch's oldest open ask, else what runs. `view` is the patch's, once
/// the daemon has sent it.
pub(crate) fn now(patch: &PatchSummary, asks: &[AskView], view: Option<&PatchView>) -> Now {
    if patch.status == PatchStatus::Closed {
        return Now::Nothing;
    }
    if let Some(ask) = asks.iter().find(|ask| ask.patch == patch.id) {
        let kind = || format!("{:?}", ask.kind).to_lowercase();
        let text = ask.text.as_deref().and_then(|text| text.lines().next());
        return Now::Ask {
            run: ask.run.as_ref().map(run_label),
            text: text.map_or_else(kind, str::to_string),
        };
    }
    if patch.run_state != Some(RunState::Live) && patch.status != PatchStatus::Running {
        return Now::Nothing;
    }
    let live = view.and_then(|view| {
        let run = view
            .steps
            .iter()
            .flat_map(|step| &step.runs)
            .find(|run| run.state == RunState::Live)?;
        Some(Now::Run {
            label: run_label(&run.key),
            session: view.graph.is_none(),
        })
    });
    live.unwrap_or_else(|| match &patch.step {
        // The view is on its way: the step is what the row knows.
        Some(step) if view.is_none() => Now::Run {
            label: step.to_string(),
            session: step.to_string() == "session",
        },
        _ => Now::Nothing,
    })
}

/// The issue a patch is for: the number its branch or brief starts with.
fn issue(patch: &PatchSummary) -> Option<&str> {
    let digits = |text: &'_ str| -> usize {
        text.find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len())
    };
    let branch = patch.branch.rsplit('/').next().unwrap_or_default();
    let brief = patch.brief.trim_start().trim_start_matches('#');
    [branch, brief]
        .into_iter()
        .map(|text| &text[..digits(text)])
        .find(|number| !number.is_empty())
}

/// The patches `query` finds by title, name, branch or issue number: open ones
/// first, in the tree's order, then the closed.
pub(crate) fn search<'a>(
    patches: &'a [PatchSummary],
    state: &TreeState,
    query: &str,
) -> Vec<&'a PatchSummary> {
    let query = query.trim().to_lowercase();
    let number = query.strip_prefix('#');
    let finds = |patch: &PatchSummary| match number {
        Some(number) => !number.is_empty() && issue(patch) == Some(number),
        None => {
            [&title(patch), &patch.name, &patch.branch]
                .iter()
                .any(|text| text.to_lowercase().contains(&query))
                || issue(patch) == Some(query.as_str())
        }
    };
    [Filter::All, Filter::History]
        .into_iter()
        .flat_map(|filter| tree(patches, &[], state, filter))
        .flat_map(|repo| repo.patches)
        .map(|node| node.patch)
        .filter(|patch| finds(patch))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{ask_with, patch};

    fn repo(n: u8, repo: &str) -> PatchSummary {
        let mut patch = patch(n, "running");
        patch.repo = repo.to_string();
        patch
    }

    fn paths<'a>(tree: &[RepoNode<'a>]) -> Vec<&'a str> {
        tree.iter().map(|node| node.path).collect()
    }

    fn shown(patches: &[PatchSummary], state: &TreeState) -> Vec<String> {
        tree(patches, &[], state, Filter::All)
            .iter()
            .map(|node| node.path.to_string())
            .collect()
    }

    #[test]
    fn a_dragged_repo_takes_the_place_it_is_dropped_on() {
        let patches = [repo(1, "/a"), repo(2, "/b"), repo(3, "/c")];
        let mut state = TreeState::default();

        state.move_repo("/c", "/a", &patches);
        assert_eq!(shown(&patches, &state), ["/c", "/a", "/b"]);

        state.move_repo("/c", "/b", &patches);
        assert_eq!(shown(&patches, &state), ["/a", "/b", "/c"]);
    }

    #[test]
    fn a_repo_dropped_on_a_pinned_one_goes_on_top_of_the_unpinned() {
        let patches = [repo(1, "/a"), repo(2, "/b"), repo(3, "/c"), repo(4, "/z")];
        let mut state = TreeState::default();
        state.pin_repo("/z");

        state.move_repo("/b", "/z", &patches);
        assert_eq!(shown(&patches, &state), ["/z", "/b", "/a", "/c"]);

        state.move_repo("/b", "/z", &patches);
        assert_eq!(shown(&patches, &state), ["/z", "/b", "/a", "/c"]);
    }

    #[test]
    fn a_pinned_repo_dropped_on_an_unpinned_one_changes_nothing() {
        let patches = [repo(1, "/a"), repo(2, "/b"), repo(3, "/z")];
        let mut state = TreeState::default();
        state.pin_repo("/z");
        let before = state.clone();

        state.move_repo("/z", "/a", &patches);

        assert_eq!(state, before);
    }

    #[test]
    fn a_pinned_patch_is_on_top_of_its_repo() {
        let patches = [repo(1, "/a"), repo(2, "/a")];
        let mut state = TreeState::default();
        state.note(&patches);

        state.pin_patch(patches[1].id);

        let listed = visible(&tree(&patches, &[], &state, Filter::All));
        assert_eq!(listed, [patches[1].id, patches[0].id]);
    }

    #[test]
    fn repos_with_one_name_stay_apart() {
        let patches = [repo(1, "/x/app"), repo(2, "/y/app")];

        let built = tree(&patches, &[], &TreeState::default(), Filter::All);

        assert_eq!(paths(&built), ["/x/app", "/y/app"]);
    }

    #[test]
    fn a_failed_next_ask_makes_a_patch_failed() {
        let patch = patch(1, "needs-you");
        let ask = ask_with(1, 1, "next", serde_json::json!({"why": "failed(workdir)"}));

        assert_eq!(RowState::of(&patch, &[ask]), RowState::Failed);
        assert_eq!(RowState::of(&patch, &[]), RowState::NeedsYou);
    }

    #[test]
    fn a_run_that_reported_fail_makes_a_patch_failed() {
        let patch = patch(1, "needs-you");
        let ended = |outcome: &str| {
            let why = format!("ended({outcome})");
            [ask_with(1, 1, "next", serde_json::json!({"why": why}))]
        };

        assert_eq!(RowState::of(&patch, &ended("fail")), RowState::Failed);
        assert_eq!(RowState::of(&patch, &ended("success")), RowState::NeedsYou);
    }

    #[test]
    fn an_issue_number_is_not_a_part_of_another() {
        let mut patch = patch(1, "running");
        patch.branch = "pb/434-patch-tree".to_string();
        let patches = [patch];
        let found = |query| search(&patches, &TreeState::default(), query).len();

        assert_eq!(found("#434"), 1);
        assert_eq!(found("434"), 1);
        assert_eq!(found("#43"), 0);
    }
}
