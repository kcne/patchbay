//! What the screen shows and what a key or an event changes. Plain data; no I/O.

use std::collections::HashSet;

use pb_proto::{AskId, AskView, Event, EventBody, PatchId, PatchStatus, PatchSummary};

/// A key the TUI understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Key {
    Up,
    Down,
    Tab,
    Enter,
    Esc,
    Char(char),
}

/// What the shell must do after an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Effect {
    Nothing,
    Bell,
}

/// What the shell must do after a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    Go,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pane {
    Patches,
    Asks,
}

/// A pane's pick: the row, and the id on it, so a new list keeps the pick on
/// the same id, or clamps to the nearest row when that id is gone.
struct Pick<Id> {
    at: usize,
    id: Option<Id>,
}

impl<Id: Copy + PartialEq> Pick<Id> {
    fn new() -> Self {
        Self { at: 0, id: None }
    }

    fn refresh(&mut self, ids: &[Id]) {
        let same = self
            .id
            .and_then(|id| ids.iter().position(|other| *other == id));
        self.at = same.unwrap_or_else(|| self.at.min(ids.len().saturating_sub(1)));
        self.id = ids.get(self.at).copied();
    }

    fn step(&mut self, ids: &[Id], down: bool) {
        self.at = if down {
            (self.at + 1).min(ids.len().saturating_sub(1))
        } else {
            self.at.saturating_sub(1)
        };
        self.id = ids.get(self.at).copied();
    }
}

pub(crate) struct View {
    pub(crate) patches: Vec<PatchSummary>,
    pub(crate) asks: Vec<AskView>,
    pub(crate) pane: Pane,
    patch_pick: Pick<PatchId>,
    ask_pick: Pick<AskId>,
    pub(crate) show_closed: bool,
    pub(crate) bell_on: bool,
    pub(crate) help: bool,
    /// The picked ask's detail replaces the queue.
    pub(crate) detail: bool,
    /// False while the connection is broken and being retried.
    pub(crate) connected: bool,
    /// Set when the daemon is another build: the line to show.
    pub(crate) version_warning: Option<String>,
    /// Every ask this run has heard of, so none rings twice.
    seen: HashSet<AskId>,
    /// The first asks snapshot only fills `seen`.
    seeded: bool,
}

impl View {
    pub(crate) fn new() -> Self {
        Self {
            patches: Vec::new(),
            asks: Vec::new(),
            pane: Pane::Patches,
            patch_pick: Pick::new(),
            ask_pick: Pick::new(),
            show_closed: false,
            bell_on: true,
            help: false,
            detail: false,
            connected: true,
            version_warning: None,
            seen: HashSet::new(),
            seeded: false,
        }
    }

    /// Takes a pushed snapshot; rings for an ask never seen before.
    pub(crate) fn apply(&mut self, event: &Event) -> Effect {
        match &event.body {
            EventBody::Patches(patches) => {
                self.patches = patches.clone();
                self.patch_pick.refresh(&self.visible_patch_ids());
                Effect::Nothing
            }
            EventBody::Asks(asks) => {
                // The detail shows the ask the person opened; once that ask
                // goes, close it before the pick clamps onto a neighbour.
                let opened = self.ask_pick.id;
                if self.detail && !asks.iter().any(|ask| Some(ask.id) == opened) {
                    self.detail = false;
                }
                self.asks = asks.clone();
                self.ask_pick.refresh(&self.ask_ids());
                self.hear_of(asks)
            }
            _ => Effect::Nothing,
        }
    }

    /// Marks `asks` seen; rings when one is new and this isn't the first snapshot.
    fn hear_of(&mut self, asks: &[AskView]) -> Effect {
        let mut fresh = false;
        for ask in asks {
            fresh |= self.seen.insert(ask.id);
        }
        let first = !self.seeded;
        self.seeded = true;
        if fresh && !first && self.bell_on {
            Effect::Bell
        } else {
            Effect::Nothing
        }
    }

    /// The patches the top pane lists: closed ones only when asked for.
    pub(crate) fn visible_patches(&self) -> Vec<&PatchSummary> {
        self.patches
            .iter()
            .filter(|patch| self.show_closed || patch.status != PatchStatus::Closed)
            .collect()
    }

    fn visible_patch_ids(&self) -> Vec<PatchId> {
        self.visible_patches()
            .iter()
            .map(|patch| patch.id)
            .collect()
    }

    fn ask_ids(&self) -> Vec<AskId> {
        self.asks.iter().map(|ask| ask.id).collect()
    }

    pub(crate) fn picked_patch(&self) -> Option<PatchId> {
        self.patch_pick.id
    }

    pub(crate) fn picked_ask(&self) -> Option<&AskView> {
        let id = self.ask_pick.id?;
        self.asks.iter().find(|ask| ask.id == id)
    }

    pub(crate) fn key(&mut self, key: Key) -> Flow {
        if key == Key::Char('q') {
            return Flow::Quit;
        }
        if self.help {
            self.help = false;
            return Flow::Go;
        }
        match key {
            Key::Up | Key::Char('k') => self.step(false),
            Key::Down | Key::Char('j') => self.step(true),
            Key::Tab => {
                self.detail = false;
                self.pane = match self.pane {
                    Pane::Patches => Pane::Asks,
                    Pane::Asks => Pane::Patches,
                };
            }
            Key::Enter => self.detail = self.pane == Pane::Asks && self.picked_ask().is_some(),
            Key::Esc => self.detail = false,
            Key::Char('a') => {
                self.show_closed = !self.show_closed;
                self.patch_pick.refresh(&self.visible_patch_ids());
            }
            Key::Char('b') => self.bell_on = !self.bell_on,
            Key::Char('?') => self.help = true,
            Key::Char(_) => {}
        }
        Flow::Go
    }

    fn step(&mut self, down: bool) {
        if self.detail {
            return;
        }
        match self.pane {
            Pane::Patches => {
                let ids = self.visible_patch_ids();
                self.patch_pick.step(&ids, down);
            }
            Pane::Asks => {
                let ids = self.ask_ids();
                self.ask_pick.step(&ids, down);
            }
        }
    }

    /// The connection broke.
    pub(crate) fn lost(&mut self) {
        self.connected = false;
    }

    /// The daemon answered `initialize` (again), as `daemon_version`.
    pub(crate) fn found(&mut self, daemon_version: &str, mine: &str) {
        self.connected = true;
        self.version_warning = (daemon_version != mine).then(|| {
            format!("the daemon is {daemon_version}, this is {mine}; run `patchbay daemon restart`")
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::*;

    fn asks_event(asks: &[AskView]) -> Event {
        event("asks", "asks", serde_json::json!(asks))
    }

    #[test]
    fn new_ask_rings_once() {
        let (a, b, c) = (ask(1, 1, "next"), ask(2, 1, "review"), ask(3, 2, "next"));
        let mut view = View::new();
        view.found("1.0.0", "1.0.0");

        let first = view.apply(&asks_event(std::slice::from_ref(&a)));
        let second = view.apply(&asks_event(&[a.clone(), b.clone()]));
        let same = view.apply(&asks_event(&[a.clone(), b.clone()]));
        view.lost();
        view.found("1.0.0", "1.0.0");
        let after_reconnect = view.apply(&asks_event(&[a, b, c]));

        assert_eq!(first, Effect::Nothing);
        assert_eq!(second, Effect::Bell);
        assert_eq!(same, Effect::Nothing);
        assert_eq!(after_reconnect, Effect::Bell);
    }

    #[test]
    fn an_ask_seen_before_never_rings_again() {
        let (a, b) = (ask(1, 1, "next"), ask(2, 1, "next"));
        let mut view = View::new();
        view.apply(&asks_event(std::slice::from_ref(&a)));
        view.apply(&asks_event(&[a.clone(), b.clone()]));

        let back = view.apply(&asks_event(std::slice::from_ref(&b)));
        let again = view.apply(&asks_event(&[a, b]));

        assert_eq!(back, Effect::Nothing);
        assert_eq!(again, Effect::Nothing);
    }

    #[test]
    fn the_bell_key_silences_the_bell() {
        let mut view = View::new();
        view.apply(&asks_event(&[]));
        view.key(Key::Char('b'));

        let rang = view.apply(&asks_event(&[ask(1, 1, "next")]));

        assert_eq!(rang, Effect::Nothing);
    }

    #[test]
    fn hidden_closed_patches_show_on_key() {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running"), patch(2, "done-one", "closed")]),
        ));
        let before = view.visible_patches().len();

        view.key(Key::Char('a'));
        let after = view.visible_patches().len();

        assert_eq!((before, after), (1, 2));
    }

    #[test]
    fn selection_stays_on_its_ask_or_clamps() {
        let (a, b, c) = (ask(1, 1, "next"), ask(2, 1, "next"), ask(3, 1, "next"));
        let mut view = View::new();
        view.apply(&asks_event(&[a.clone(), b.clone(), c.clone()]));
        view.key(Key::Tab);
        view.key(Key::Down);
        view.key(Key::Down);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(c.id));

        view.apply(&asks_event(&[a.clone(), c.clone()]));
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(c.id));

        view.apply(&asks_event(&[a, b.clone()]));
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(b.id));
    }

    #[test]
    fn q_quits_and_keys_move_between_panes() {
        let mut view = View::new();

        assert_eq!(view.key(Key::Tab), Flow::Go);
        assert_eq!(view.pane, Pane::Asks);
        assert_eq!(view.key(Key::Char('q')), Flow::Quit);
    }

    #[test]
    fn the_detail_closes_when_its_ask_goes() {
        let (a, b) = (ask(1, 1, "next"), ask(2, 2, "review"));
        let mut view = View::new();
        view.apply(&asks_event(&[a.clone(), b.clone()]));
        view.key(Key::Tab);
        view.key(Key::Enter);
        assert!(view.detail);

        view.apply(&asks_event(std::slice::from_ref(&b)));

        assert!(
            !view.detail,
            "the detail now shows {:?}, not the ask the person opened",
            view.picked_ask().map(|ask| ask.id)
        );
    }

    #[test]
    fn the_detail_stays_on_its_ask_while_others_come_and_go() {
        let (a, b, c) = (ask(1, 1, "next"), ask(2, 2, "review"), ask(3, 3, "next"));
        let mut view = View::new();
        view.apply(&asks_event(&[a.clone(), b.clone()]));
        view.key(Key::Tab);
        view.key(Key::Down);
        view.key(Key::Enter);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(b.id));

        view.apply(&asks_event(&[c.clone(), b.clone()]));
        assert!(view.detail);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(b.id));

        view.apply(&asks_event(&[b.clone(), a, c]));
        assert!(view.detail);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(b.id));
    }

    #[test]
    fn a_closed_detail_reopens_on_the_neighbour_not_the_gone_ask() {
        let (a, b) = (ask(1, 1, "next"), ask(2, 2, "review"));
        let mut view = View::new();
        view.apply(&asks_event(&[a.clone(), b.clone()]));
        view.key(Key::Tab);
        view.key(Key::Enter);

        view.apply(&asks_event(std::slice::from_ref(&b)));
        view.key(Key::Enter);

        assert!(view.detail);
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(b.id));
    }

    #[test]
    fn the_last_ask_going_closes_the_detail() {
        let a = ask(1, 1, "next");
        let mut view = View::new();
        view.apply(&asks_event(std::slice::from_ref(&a)));
        view.key(Key::Tab);
        view.key(Key::Enter);

        view.apply(&asks_event(&[]));
        view.key(Key::Enter);

        assert!(!view.detail);
        assert!(view.picked_ask().is_none());
    }

    #[test]
    fn a_patch_closing_moves_the_pick_off_it() {
        let mut view = View::new();
        let patches = |second: &str| {
            event(
                "patches",
                "patches",
                serde_json::json!([patch(1, "alpha", "running"), patch(2, "beta", second)]),
            )
        };
        view.apply(&patches("running"));
        view.key(Key::Down);
        assert_eq!(view.picked_patch(), view.patches.get(1).map(|p| p.id));

        view.apply(&patches("closed"));

        assert_eq!(view.picked_patch(), view.patches.first().map(|p| p.id));
        view.key(Key::Char('a'));
        assert_eq!(view.picked_patch(), view.patches.first().map(|p| p.id));
    }

    #[test]
    fn an_empty_first_snapshot_still_seeds() {
        let mut view = View::new();
        let first = view.apply(&asks_event(&[]));
        let second = view.apply(&asks_event(&[ask(1, 1, "next")]));

        assert_eq!((first, second), (Effect::Nothing, Effect::Bell));
    }

    #[test]
    fn a_patches_snapshot_does_not_seed_the_bell() {
        let mut view = View::new();
        view.apply(&event(
            "patches",
            "patches",
            serde_json::json!([patch(1, "alpha", "running")]),
        ));

        let first_asks = view.apply(&asks_event(&[ask(1, 1, "next")]));

        assert_eq!(first_asks, Effect::Nothing);
    }

    #[test]
    fn help_swallows_one_key_but_not_quit() {
        let mut view = View::new();
        view.key(Key::Char('?'));
        assert_eq!(view.key(Key::Tab), Flow::Go);
        assert_eq!(view.pane, Pane::Patches, "the key only closed the help");
        assert!(!view.help);
        view.key(Key::Char('?'));
        assert_eq!(view.key(Key::Char('q')), Flow::Quit);
    }

    #[test]
    fn moving_in_an_empty_pane_picks_nothing() {
        let mut view = View::new();
        view.key(Key::Down);
        view.key(Key::Up);
        view.key(Key::Tab);
        view.key(Key::Down);
        view.key(Key::Enter);

        assert!(view.picked_patch().is_none());
        assert!(view.picked_ask().is_none());
        assert!(!view.detail);
    }
}
