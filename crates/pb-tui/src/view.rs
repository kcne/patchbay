//! What the screen shows and what a key or an event changes. Plain data; no I/O.

use pb_proto::{AskView, Event, PatchSummary};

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

pub(crate) struct View {
    pub(crate) patches: Vec<PatchSummary>,
    pub(crate) asks: Vec<AskView>,
}

impl View {
    pub(crate) fn new() -> Self {
        todo!()
    }

    /// Takes a pushed snapshot; rings for an ask never seen before.
    pub(crate) fn apply(&mut self, event: &Event) -> Effect {
        todo!("{event:?}")
    }

    /// The patches the top pane lists: closed ones only when asked for.
    pub(crate) fn visible_patches(&self) -> Vec<&PatchSummary> {
        todo!()
    }

    pub(crate) fn picked_ask(&self) -> Option<&AskView> {
        todo!()
    }

    pub(crate) fn pane(&self) -> Pane {
        todo!()
    }

    pub(crate) fn key(&mut self, key: Key) -> Flow {
        todo!("{key:?}")
    }

    /// The connection broke.
    pub(crate) fn lost(&mut self) {
        todo!()
    }

    /// The daemon answered `initialize` (again), as `daemon_version`.
    pub(crate) fn found(&mut self, daemon_version: &str, mine: &str) {
        todo!("{daemon_version} {mine}")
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

        let first = view.apply(&asks_event(&[a.clone()]));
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
        view.apply(&asks_event(&[a.clone()]));
        view.apply(&asks_event(&[a.clone(), b.clone()]));

        let back = view.apply(&asks_event(&[b.clone()]));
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
            serde_json::json!([
                patch(1, "alpha", "running"),
                patch(2, "done-one", "closed")
            ]),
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

        view.apply(&asks_event(&[c.clone(), a.clone()]));
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(c.id));

        view.apply(&asks_event(&[a.clone(), b]));
        assert_eq!(view.picked_ask().map(|ask| ask.id), Some(b_id(&view)));
    }

    fn b_id(view: &View) -> pb_proto::AskId {
        view.asks[1].id
    }

    #[test]
    fn q_quits_and_keys_move_between_panes() {
        let mut view = View::new();

        assert_eq!(view.key(Key::Tab), Flow::Go);
        assert_eq!(view.pane(), Pane::Asks);
        assert_eq!(view.key(Key::Char('q')), Flow::Quit);
    }
}
