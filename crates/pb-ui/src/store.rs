//! The view model: the patches the daemon lists and the state of the link.

use pb_proto::{PatchId, PatchSummary};

/// What the daemon link tells the store.
#[derive(Debug, Clone)]
pub(crate) enum Heard {
    Patches(Vec<PatchSummary>),
    Lost(String),
    Back,
}

/// The connection as the title bar shows it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum Link {
    #[default]
    Connecting,
    Connected,
    Reconnecting {
        why: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GroupKind {
    NeedsYou,
    Stuck,
    Running,
    Waiting,
    Paused,
    Finished,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Group {
    pub(crate) kind: GroupKind,
    pub(crate) patches: Vec<PatchSummary>,
}

/// The two numbers of the title bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) needs_you: usize,
    pub(crate) running: usize,
}

/// Which way an arrow key moves the pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Up,
    Down,
}

#[derive(Debug, Default)]
pub(crate) struct Store {
    pub(crate) patches: Vec<PatchSummary>,
    pub(crate) link: Link,
    pub(crate) pick: Option<PatchId>,
}

impl Store {
    pub(crate) fn hear(&mut self, _heard: Heard) {
        todo!()
    }

    pub(crate) fn groups(&self) -> Vec<Group> {
        todo!()
    }

    pub(crate) fn counts(&self) -> Counts {
        todo!()
    }

    /// The repo's name when every open patch shares one, `N repos` otherwise.
    pub(crate) fn repo_label(&self) -> Option<String> {
        todo!()
    }

    pub(crate) fn move_pick(&mut self, _step: Step) {
        todo!()
    }
}

/// 1..=7: the last byte of the id, modulo 7, plus one.
pub(crate) fn identity_mark(_id: &PatchId) -> u8 {
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;

    fn patch(n: u8, status: &str) -> PatchSummary {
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
        }))
        .expect("a patch summary")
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
    fn title_bar_names_the_repo_or_counts_repos() {
        let none = stored(vec![]);
        let one = stored(vec![patch(1, "running"), patch(2, "finished")]);
        let two = stored(vec![
            patch_in(1, "running", "/work/a"),
            patch_in(2, "running", "/work/b"),
        ]);
        let closed_elsewhere = stored(vec![
            patch(1, "running"),
            patch_in(2, "closed", "/work/b"),
        ]);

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

    #[gpui::test]
    fn arrow_keys_move_the_pick(cx: &mut gpui::TestAppContext) {
        // Display order: Needs you (6), Running (1, 2), Finished (3).
        let store = cx.new(|_| Store::default());
        store.update(cx, |store, _| {
            store.hear(Heard::Patches(vec![
                patch(1, "running"),
                patch(2, "running"),
                patch(3, "finished"),
                patch(6, "needs-you"),
            ]));
        });
        let pick = |cx: &gpui::TestAppContext| {
            store.read_with(cx, |store, _| {
                store
                    .pick
                    .and_then(|id| store.patches.iter().find(|p| p.id == id))
                    .map(|p| p.name.clone())
            })
        };
        assert_eq!(pick(cx), None);

        let mut walked = Vec::new();
        for _ in 0..5 {
            store.update(cx, |store, _| store.move_pick(Step::Down));
            walked.push(pick(cx));
        }
        for _ in 0..4 {
            store.update(cx, |store, _| store.move_pick(Step::Up));
            walked.push(pick(cx));
        }

        let walked: Vec<_> = walked.into_iter().flatten().collect();
        assert_eq!(
            walked,
            [
                "patch-6", "patch-1", "patch-2", "patch-3", "patch-3", "patch-2", "patch-1",
                "patch-6", "patch-6"
            ]
        );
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

        store.hear(Heard::Patches(vec![patch(1, "running"), patch(3, "running")]));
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
}
