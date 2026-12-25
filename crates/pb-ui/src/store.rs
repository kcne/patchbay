//! The view model: the patches the daemon lists and the state of the link.

use std::collections::HashMap;

use pb_proto::{AskId, AskView, DiffView, PatchId, PatchStatus, PatchSummary, PatchView, RunKey};

/// Why the daemon refused an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// What the card says.
    pub why: String,
    /// Closing with delete would lose work, which `why` lists; resending
    /// with `confirm: true` deletes it anyway.
    pub unfinished: bool,
}

/// What the daemon link tells the store.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Heard {
    Patches(Vec<PatchSummary>),
    /// One patch's view: the page's snapshot, then each change.
    Patch(Box<PatchView>),
    /// The whole ask queue, oldest first: the topic's snapshot, then each change.
    Asks(Vec<AskView>),
    /// The daemon's answer to an `ask.answer` this app sent.
    Answered {
        ask: AskId,
        result: Result<(), Refusal>,
    },
    /// A frame of a terminal the page follows, in order from the start of its recording.
    Terminal {
        terminal: pb_proto::TerminalId,
        frame: pb_proto::Frame,
    },
    /// The daemon refused typing into a terminal: its error code and message.
    Refused {
        terminal: pb_proto::TerminalId,
        code: i64,
        why: String,
    },
    /// The daemon's reply to a `patch.diff` the review page asked for.
    Diff {
        patch: PatchId,
        run: Option<RunKey>,
        result: Result<DiffView, String>,
    },
    /// The daemon's reply to a `patch.handoff`: the text, or why there is none.
    Handoff {
        patch: PatchId,
        run: RunKey,
        result: Result<String, String>,
    },
    Lost(String),
    Back,
    /// The daemon refused a Patch menu call.
    CommandRefused {
        call: Box<pb_proto::Method>,
        why: Refusal,
    },
}

/// The connection as the title bar shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Link {
    /// Not connected yet; `why` is the last failed try's error.
    Connecting {
        why: Option<String>,
    },
    Connected,
    Reconnecting {
        why: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum GroupKind {
    NeedsYou,
    Stuck,
    Running,
    Waiting,
    Paused,
    Finished,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub kind: GroupKind,
    pub patches: Vec<PatchSummary>,
}

/// The two numbers of the title bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub needs_you: usize,
    pub running: usize,
}

/// Which way an arrow key moves the pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Step {
    Up,
    Down,
}

impl Default for Link {
    fn default() -> Self {
        Link::Connecting { why: None }
    }
}

#[derive(Debug, Default)]
pub struct Store {
    pub patches: Vec<PatchSummary>,
    pub link: Link,
    pub pick: Option<PatchId>,
    /// The latest view of every patch the page asked for.
    views: HashMap<PatchId, PatchView>,
    /// The open asks of every patch, oldest first.
    asks: Vec<AskView>,
    /// Refused answers the ask rail has not shown yet.
    refusals: Vec<(AskId, Refusal)>,
    /// Answers the daemon took that the ask rail has not heard yet.
    confirmed: Vec<AskId>,
}

impl Store {
    pub fn hear(&mut self, heard: Heard) {
        match heard {
            Heard::Patches(patches) => {
                let before = self.display_order();
                self.patches = patches;
                self.keep_pick(&before);
            }
            Heard::Patch(view) => {
                self.views.insert(view.summary.id, *view);
            }
            Heard::Asks(asks) => self.asks = asks,
            Heard::Answered { ask, result } => match result {
                Ok(()) => self.confirmed.push(ask),
                Err(why) => self.refusals.push((ask, why)),
            },
            Heard::Lost(why) => {
                // Until the first connect works there is nothing to reconnect to.
                self.link = match self.link {
                    Link::Connecting { .. } => Link::Connecting { why: Some(why) },
                    _ => Link::Reconnecting { why },
                }
            }
            // The shell feeds these to the session pane and the review page
            // before the store hears.
            Heard::Terminal { .. }
            | Heard::Refused { .. }
            | Heard::Diff { .. }
            | Heard::Handoff { .. }
            | Heard::CommandRefused { .. } => {}
            Heard::Back => self.link = Link::Connected,
        }
    }

    /// The open asks, oldest first: all of them for `None` (Home), one patch's otherwise.
    pub fn queue(&self, filter: Option<PatchId>) -> Vec<&AskView> {
        self.asks
            .iter()
            .filter(|ask| filter.is_none_or(|patch| ask.patch == patch))
            .collect()
    }

    /// Every open ask: the number on the Home row.
    pub fn open_total(&self) -> usize {
        self.asks.len()
    }

    /// The answers the daemon refused since the last call.
    pub fn take_refusals(&mut self) -> Vec<(AskId, Refusal)> {
        std::mem::take(&mut self.refusals)
    }

    /// The answers the daemon took since the last call.
    pub fn take_confirmed(&mut self) -> Vec<AskId> {
        std::mem::take(&mut self.confirmed)
    }

    /// The latest view of `patch`, if the page ever asked for it.
    pub fn view(&self, patch: PatchId) -> Option<&PatchView> {
        self.views.get(&patch)
    }

    /// The picked patch's view, once the daemon has sent it.
    pub fn page(&self) -> Option<&PatchView> {
        self.views.get(&self.pick?)
    }

    /// Open patches grouped as the list shows them; empty groups are left out.
    pub fn groups(&self) -> Vec<Group> {
        const ORDER: [GroupKind; 6] = [
            GroupKind::NeedsYou,
            GroupKind::Stuck,
            GroupKind::Running,
            GroupKind::Waiting,
            GroupKind::Paused,
            GroupKind::Finished,
        ];
        ORDER
            .into_iter()
            .map(|kind| Group {
                kind,
                patches: self
                    .patches
                    .iter()
                    .filter(|patch| group_of(patch) == Some(kind))
                    .cloned()
                    .collect(),
            })
            .filter(|group| !group.patches.is_empty())
            .collect()
    }

    /// Counts follow the groups: a stuck patch counts in neither.
    pub fn counts(&self) -> Counts {
        let in_group = |kind| {
            self.patches
                .iter()
                .filter(|patch| group_of(patch) == Some(kind))
                .count()
        };
        Counts {
            needs_you: in_group(GroupKind::NeedsYou),
            running: in_group(GroupKind::Running),
        }
    }

    /// The repo's name when every open patch shares one, `N repos` otherwise.
    pub fn repo_label(&self) -> Option<String> {
        let mut repos: Vec<&str> = self
            .patches
            .iter()
            .filter(|patch| patch.status != PatchStatus::Closed)
            .map(|patch| patch.repo.as_str())
            .collect();
        repos.sort_unstable();
        repos.dedup();
        match repos.as_slice() {
            [] => None,
            [only] => Some(
                only.rsplit('/')
                    .find(|part| !part.is_empty())
                    .unwrap_or(only)
                    .to_string(),
            ),
            many => Some(format!("{} repos", many.len())),
        }
    }

    /// Moves the pick one row in display order; it stops at the ends.
    pub fn move_pick(&mut self, step: Step) {
        let order = self.display_order();
        if order.is_empty() {
            self.pick = None;
            return;
        }
        let at = self
            .pick
            .and_then(|pick| order.iter().position(|id| *id == pick));
        let to = match (at, step) {
            (None, Step::Down) => 0,
            (None, Step::Up) => order.len() - 1,
            (Some(at), Step::Down) => (at + 1).min(order.len() - 1),
            (Some(at), Step::Up) => at.saturating_sub(1),
        };
        self.pick = Some(order[to]);
    }

    /// Patch ids in the order the list shows them.
    fn display_order(&self) -> Vec<PatchId> {
        self.groups()
            .iter()
            .flat_map(|group| group.patches.iter().map(|patch| patch.id))
            .collect()
    }

    /// The pick follows its patch across groups; when the patch is gone it
    /// moves to the row now at its place, or the last row.
    fn keep_pick(&mut self, before: &[PatchId]) {
        let Some(pick) = self.pick else { return };
        let now = self.display_order();
        if now.contains(&pick) {
            return;
        }
        let place = before.iter().position(|id| *id == pick).unwrap_or(0);
        self.pick = now.get(place).or(now.last()).copied();
    }
}

/// The group a patch is listed in; a closed patch is in none.
pub(crate) fn group_of(patch: &PatchSummary) -> Option<GroupKind> {
    if patch.status == PatchStatus::Closed {
        None
    } else if patch.stuck.is_some() {
        Some(GroupKind::Stuck)
    } else {
        match patch.status {
            PatchStatus::NeedsYou => Some(GroupKind::NeedsYou),
            PatchStatus::Running => Some(GroupKind::Running),
            PatchStatus::Waiting => Some(GroupKind::Waiting),
            PatchStatus::Paused => Some(GroupKind::Paused),
            PatchStatus::Finished => Some(GroupKind::Finished),
            _ => None,
        }
    }
}

/// 1..=7: the last byte of the id, modulo 7, plus one.
pub fn identity_mark(id: &PatchId) -> u8 {
    id.as_uuid().as_bytes()[15] % 7 + 1
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn patch(n: u8, status: &str) -> PatchSummary {
        patch_in(n, status, "/work/patchbay")
    }

    fn patch_in(n: u8, status: &str, repo: &str) -> PatchSummary {
        serde_json::from_value(serde_json::json!({
            "id": format!("00000000-0000-0000-0000-0000000000{n:02x}"),
            "name": format!("patch-{n}"),
            "brief": "",
            "repo": repo,
            "workdir": format!("{repo}/.worktrees/{n}"),
            "branch": format!("pb/{n}"),
            "step": null,
            "run_state": null,
            "open_asks": 0,
            "status": status,
            "status_since": "2026-11-02T10:00:00Z",
        }))
        .expect("a patch summary")
    }

    /// An open ask `n` of patch `patch_n`; `extra` overrides or adds fields.
    pub(crate) fn ask_with(n: u8, patch_n: u8, kind: &str, extra: serde_json::Value) -> AskView {
        let mut ask = serde_json::json!({
            "id": format!("00000000-0000-0000-0000-0000000001{n:02x}"),
            "patch": format!("00000000-0000-0000-0000-0000000000{patch_n:02x}"),
            "kind": kind,
            "why": null,
            "run": null,
            "text": format!("ask {n}"),
            "steps": [],
            "opened": "2026-11-18T10:00:00Z",
        });
        if let (Some(base), Some(extra)) = (ask.as_object_mut(), extra.as_object()) {
            base.extend(extra.clone());
        }
        serde_json::from_value(ask).expect("an ask view")
    }

    pub(crate) fn ask(n: u8, patch_n: u8, kind: &str) -> AskView {
        ask_with(n, patch_n, kind, serde_json::json!({}))
    }

    #[test]
    fn the_queue_is_every_patchs_asks_oldest_first_or_one_patchs() {
        let mut store = Store::default();
        store.hear(Heard::Asks(vec![
            ask(1, 2, "permission"),
            ask(2, 1, "question"),
            ask(3, 2, "next"),
        ]));

        let all: Vec<_> = store.queue(None).iter().map(|a| a.id).collect();
        let two: Vec<_> = store
            .queue(Some(patch(2, "running").id))
            .iter()
            .map(|a| a.id)
            .collect();

        assert_eq!(
            all,
            [
                ask(1, 2, "next").id,
                ask(2, 1, "next").id,
                ask(3, 2, "next").id
            ]
        );
        assert_eq!(two, [ask(1, 2, "next").id, ask(3, 2, "next").id]);
        assert_eq!(store.open_total(), 3);
    }

    #[test]
    fn a_refused_answer_is_kept_until_taken() {
        let mut store = Store::default();
        let id = ask(1, 1, "next").id;
        let refusal = Refusal {
            why: "a live run refuses a next answer".into(),
            unfinished: false,
        };
        store.hear(Heard::Answered {
            ask: id,
            result: Err(refusal.clone()),
        });
        store.hear(Heard::Answered {
            ask: id,
            result: Ok(()),
        });

        let taken = store.take_refusals();

        assert_eq!(taken, [(id, refusal)]);
        assert!(store.take_refusals().is_empty());
    }

    fn stuck(n: u8, status: &str) -> PatchSummary {
        let mut patch = patch(n, status);
        patch.stuck = Some(pb_proto::Stuck {
            error: "carry loop ended".into(),
        });
        patch
    }

    fn names(group: &Group) -> Vec<&str> {
        group.patches.iter().map(|p| p.name.as_str()).collect()
    }

    fn stored(patches: Vec<PatchSummary>) -> Store {
        let mut store = Store::default();
        store.hear(Heard::Patches(patches));
        store
    }

    #[test]
    fn a_patch_row_from_the_daemon_carries_status_since() {
        let row = patch(1, "running");

        assert_eq!(row.status_since.to_string(), "2026-11-02T10:00:00Z");
    }

    #[test]
    fn the_store_lists_patches_from_a_snapshot_then_its_events() {
        let mut store = Store::default();
        store.hear(Heard::Patches(vec![patch(1, "running")]));

        store.hear(Heard::Patches(vec![
            patch(2, "needs-you"),
            patch(3, "finished"),
        ]));

        let ids: Vec<_> = store.patches.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(ids, ["patch-2", "patch-3"]);
    }

    #[test]
    fn the_title_bar_counts_needs_you_and_running() {
        let store = stored(vec![
            patch(1, "needs-you"),
            patch(2, "needs-you"),
            patch(3, "running"),
            patch(4, "finished"),
        ]);

        let counts = store.counts();

        assert_eq!((counts.needs_you, counts.running), (2, 1));
    }

    #[test]
    fn the_patch_list_groups_by_status_in_order() {
        let store = stored(vec![
            patch(1, "finished"),
            patch(2, "paused"),
            patch(3, "waiting"),
            patch(4, "running"),
            stuck(5, "running"),
            patch(6, "needs-you"),
            patch(7, "closed"),
        ]);

        let groups = store.groups();

        let kinds: Vec<_> = groups.iter().map(|g| g.kind).collect();
        assert_eq!(
            kinds,
            [
                GroupKind::NeedsYou,
                GroupKind::Stuck,
                GroupKind::Running,
                GroupKind::Waiting,
                GroupKind::Paused,
                GroupKind::Finished
            ]
        );
        assert!(groups.iter().all(|g| !names(g).contains(&"patch-7")));
    }

    #[test]
    fn empty_groups_are_absent() {
        let store = stored(vec![patch(1, "running")]);

        let kinds: Vec<_> = store.groups().iter().map(|g| g.kind).collect();

        assert_eq!(kinds, [GroupKind::Running]);
    }

    #[test]
    fn a_stuck_patch_shows_only_in_stuck() {
        let store = stored(vec![stuck(1, "running"), patch(2, "running")]);

        let groups = store.groups();

        assert_eq!(names(&groups[0]), ["patch-1"]);
        assert_eq!(groups[0].kind, GroupKind::Stuck);
        assert_eq!(names(&groups[1]), ["patch-2"]);
        let counts = store.counts();
        assert_eq!((counts.needs_you, counts.running), (0, 1));
    }

    #[test]
    fn a_lost_connection_shows_reconnecting_and_clears_on_resubscribe() {
        let mut store = stored(vec![patch(1, "running")]);
        store.hear(Heard::Back);
        assert_eq!(store.link, Link::Connected);

        store.hear(Heard::Lost("the daemon hung up".into()));

        assert_eq!(
            store.link,
            Link::Reconnecting {
                why: "the daemon hung up".into()
            }
        );
        assert_eq!(store.patches.len(), 1);

        store.hear(Heard::Back);
        store.hear(Heard::Patches(vec![patch(2, "needs-you")]));

        assert_eq!(store.link, Link::Connected);
        assert_eq!(store.patches[0].name, "patch-2");
    }

    #[test]
    fn a_failed_first_connect_says_connecting_and_why() {
        let mut store = Store::default();
        assert_eq!(store.link, Link::Connecting { why: None });

        store.hear(Heard::Lost("no daemon socket".into()));

        assert_eq!(
            store.link,
            Link::Connecting {
                why: Some("no daemon socket".into())
            }
        );
        store.hear(Heard::Back);
        store.hear(Heard::Lost("the daemon hung up".into()));
        assert_eq!(
            store.link,
            Link::Reconnecting {
                why: "the daemon hung up".into()
            }
        );
    }

    #[test]
    fn title_bar_names_the_repo_or_counts_repos() {
        let none = stored(vec![]);
        let one = stored(vec![patch(1, "running"), patch(2, "finished")]);
        let two = stored(vec![
            patch_in(1, "running", "/work/a"),
            patch_in(2, "running", "/work/b"),
        ]);
        let closed_elsewhere = stored(vec![patch(1, "running"), patch_in(2, "closed", "/work/b")]);

        assert_eq!(none.repo_label(), None);
        assert_eq!(one.repo_label().as_deref(), Some("patchbay"));
        assert_eq!(two.repo_label().as_deref(), Some("2 repos"));
        assert_eq!(closed_elsewhere.repo_label().as_deref(), Some("patchbay"));
    }

    #[test]
    fn the_identity_mark_comes_from_the_patch_id() {
        let marks: Vec<u8> = (0..=14u8)
            .map(|n| identity_mark(&patch(n, "running").id))
            .collect();

        assert_eq!(marks, [1, 2, 3, 4, 5, 6, 7, 1, 2, 3, 4, 5, 6, 7, 1]);
    }

    #[test]
    fn the_pick_follows_its_patch_when_groups_change() {
        let mut store = stored(vec![patch(1, "running"), patch(2, "running")]);
        store.move_pick(Step::Down);
        store.move_pick(Step::Down);
        assert_eq!(store.pick, Some(patch(2, "running").id));

        store.hear(Heard::Patches(vec![
            patch(1, "running"),
            patch(2, "needs-you"),
        ]));
        assert_eq!(store.pick, Some(patch(2, "running").id));

        store.hear(Heard::Patches(vec![
            patch(1, "running"),
            patch(3, "running"),
        ]));
        // patch-2 was row 0; the row now at its place is patch-1.
        assert_eq!(store.pick, Some(patch(1, "running").id));

        store.hear(Heard::Patches(vec![]));
        assert_eq!(store.pick, None);
    }

    #[test]
    fn the_grouped_list_snapshot() {
        let store = stored(vec![
            patch(1, "running"),
            patch(2, "needs-you"),
            stuck(3, "running"),
            patch(4, "finished"),
        ]);

        let rows: Vec<_> = store
            .groups()
            .iter()
            .map(|g| (format!("{:?}", g.kind), names(g).join(",")))
            .collect();

        insta::assert_debug_snapshot!(rows);
    }

    #[test]
    fn the_title_bar_snapshot() {
        let mut store = stored(vec![patch(1, "needs-you"), patch(2, "running")]);
        store.hear(Heard::Lost("gone".into()));

        let bar = (store.counts(), store.repo_label(), store.link.clone());

        insta::assert_debug_snapshot!(bar);
    }

    #[test]
    fn the_page_updates_from_patch_events() {
        let mut store = stored(vec![patch(1, "running")]);
        store.move_pick(Step::Down);
        let first = crate::graph::tests::ship_view();
        store.hear(Heard::Patch(Box::new(first.clone())));
        assert_eq!(store.page().map(|view| view.edges_taken.len()), Some(0));

        let mut json = serde_json::to_value(&first).expect("json");
        json["steps"][0]["runs"] = serde_json::json!([{
            "key": "p1/prep#1", "state": "done", "outcome": "success",
            "runs_used": 1, "terminal": null, "handoff": false
        }]);
        json["edges_taken"] = serde_json::json!([{"id": 0, "from": "prep", "to": "build"}]);
        store.hear(Heard::Patch(Box::new(
            serde_json::from_value(json).expect("a patch view"),
        )));

        let page = store.page().expect("the page");
        assert_eq!(page.steps[0].runs.len(), 1);
        assert_eq!(page.edges_taken.len(), 1);
    }

    #[test]
    fn the_page_shows_nothing_for_another_patchs_view() {
        let mut store = stored(vec![patch(1, "running"), patch(2, "running")]);
        store.move_pick(Step::Down);
        store.hear(Heard::Patch(Box::new(crate::graph::tests::ship_view())));

        store.move_pick(Step::Down);

        assert!(store.page().is_none());
    }

    /// A row with a title, which the app shows from #434, reads as any other.
    #[test]
    fn a_patch_with_a_title_is_listed() {
        let mut row = serde_json::to_value(patch(1, "running")).expect("a row");
        row["title"] = "Rate limit the API".into();

        let store = stored(vec![serde_json::from_value(row).expect("a titled row")]);

        assert_eq!(store.patches.len(), 1);
    }
}
