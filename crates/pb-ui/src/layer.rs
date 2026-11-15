//! The ask queue over any view (⌘K): every open ask, and the selected one's card.

use gpui::{App, Context, Entity};
use pb_proto::{AskAnswer, AskId, AskView, PatchId};

use crate::store::Store;

/// What the layer asks the shell to do.
#[derive(Debug, Clone)]
pub(crate) enum LayerEvent {
    /// Send this `ask.answer` to the daemon.
    Answer(AskAnswer),
    /// Take the layer down.
    Close,
}

/// The ask queue layer: the list and the selected ask's card.
pub(crate) struct AskLayer {}

impl gpui::EventEmitter<LayerEvent> for AskLayer {}

/// The open asks grouped by patch: the group with the newest ask first, each
/// group's asks newest first. `asks` is in arrival order, oldest first.
pub(crate) fn newest_first_by_patch(_asks: &[AskView]) -> Vec<(PatchId, Vec<AskView>)> {
    todo!("group the queue newest first")
}

impl AskLayer {
    /// The rows as the list shows them: patch, then its asks.
    pub(crate) fn groups(&self, _cx: &App) -> Vec<(PatchId, Vec<AskId>)> {
        todo!("the layer's rows")
    }

    /// The ask the card shows.
    pub(crate) fn selected(&self) -> Option<AskId> {
        todo!("the selected ask")
    }

    /// The count in the header.
    pub(crate) fn count(&self, _cx: &App) -> usize {
        todo!("the open count")
    }

    /// The draft of the selected ask.
    pub(crate) fn draft(&self, _cx: &App) -> String {
        todo!("the shared draft")
    }

    /// Selects `ask`, as a click on its row does.
    pub(crate) fn select(&mut self, _ask: AskId, _cx: &mut Context<'_, Self>) {
        todo!("select a row")
    }

    #[allow(dead_code)]
    fn store(&self) -> Option<Entity<Store>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext, VisualTestContext};
    use pb_proto::AskAnswer;

    use super::*;
    use crate::rail::tests::{Rig, base, open, rail, shown};
    use crate::store::Heard;
    use crate::store::tests::{ask, patch};

    fn layer(rig: &Rig, cx: &VisualTestContext) -> Entity<AskLayer> {
        cx.read_entity(&rig.shell, |shell, _| shell.layer.clone())
            .expect("the ask queue layer is open")
    }

    fn is_open(rig: &Rig, cx: &VisualTestContext) -> bool {
        cx.read_entity(&rig.shell, |shell, _| shell.layer.is_some())
    }

    fn groups(rig: &Rig, cx: &mut VisualTestContext) -> Vec<(PatchId, Vec<AskId>)> {
        let layer = layer(rig, cx);
        cx.update(|_, cx| layer.read(cx).groups(cx))
    }

    fn selected(rig: &Rig, cx: &mut VisualTestContext) -> Option<AskId> {
        let layer = layer(rig, cx);
        cx.update(|_, cx| layer.read(cx).selected())
    }

    fn two_patches(
        cx: &mut TestAppContext,
        asks: Vec<pb_proto::AskView>,
    ) -> (Rig, &mut VisualTestContext) {
        open(cx, vec![patch(1, "needs-you"), patch(2, "needs-you")], asks)
    }

    fn deny(id: AskId) -> AskAnswer {
        AskAnswer {
            choice: Some("deny".into()),
            ..base(id)
        }
    }

    #[test]
    fn newest_first_groups_by_the_newest_ask() {
        let asks = [
            ask(1, 1, "permission"),
            ask(2, 2, "permission"),
            ask(3, 1, "permission"),
        ];

        let grouped = newest_first_by_patch(&asks);

        let ids: Vec<(PatchId, Vec<AskId>)> = grouped
            .iter()
            .map(|(patch, asks)| (*patch, asks.iter().map(|ask| ask.id).collect()))
            .collect();
        assert_eq!(
            ids,
            [
                (patch(1, "running").id, vec![asks[2].id, asks[0].id]),
                (patch(2, "running").id, vec![asks[1].id]),
            ]
        );
    }

    #[gpui::test]
    fn cmd_k_opens_the_queue_over_any_view(cx: &mut TestAppContext) {
        let (rig, cx) = two_patches(cx, vec![ask(1, 1, "permission"), ask(2, 2, "permission")]);
        assert!(!is_open(&rig, cx));

        cx.simulate_keystrokes("cmd-k");

        assert!(is_open(&rig, cx), "open at Home");
        assert_eq!(groups(&rig, cx).iter().map(|g| g.1.len()).sum::<usize>(), 2);
        cx.simulate_keystrokes("escape");
        crate::rail::tests::pick(&rig, 1, cx);

        cx.simulate_keystrokes("cmd-k");

        assert!(is_open(&rig, cx), "open over a patch page");
        assert_eq!(
            groups(&rig, cx).iter().map(|g| g.1.len()).sum::<usize>(),
            2,
            "every open ask, not only the picked patch's"
        );
    }

    #[gpui::test]
    fn the_layer_lists_every_open_ask_newest_first_grouped_by_patch(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 1, "permission"),
            ask(2, 2, "permission"),
            ask(3, 1, "permission"),
        ];
        let (rig, cx) = two_patches(cx, asks.clone());

        cx.simulate_keystrokes("cmd-k");

        assert_eq!(
            groups(&rig, cx),
            [
                (patch(1, "running").id, vec![asks[2].id, asks[0].id]),
                (patch(2, "running").id, vec![asks[1].id]),
            ]
        );
        let layer = layer(&rig, cx);
        assert_eq!(cx.update(|_, cx| layer.read(cx).count(cx)), 3);
    }

    #[gpui::test]
    fn arrows_move_the_selection_and_the_card_follows(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 1, "permission"),
            ask(2, 2, "permission"),
            ask(3, 1, "permission"),
        ];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k");
        assert_eq!(selected(&rig, cx), Some(asks[2].id));

        cx.simulate_keystrokes("down");

        assert_eq!(selected(&rig, cx), Some(asks[0].id));
        assert!(cx.debug_bounds("layer-card").is_some(), "the card is shown");
    }

    #[gpui::test]
    fn an_answer_from_the_layer_sends_it_and_selects_the_next_ask(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 1, "permission"),
            ask(2, 2, "permission"),
            ask(3, 1, "permission"),
        ];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k");

        cx.simulate_keystrokes("enter");

        assert_eq!(
            rig.answers.try_recv().ok(),
            Some(AskAnswer {
                choice: Some("allow".into()),
                ..base(asks[2].id)
            })
        );
        assert_eq!(
            groups(&rig, cx),
            [
                (patch(1, "running").id, vec![asks[0].id]),
                (patch(2, "running").id, vec![asks[1].id]),
            ],
            "the answered ask left the list at once"
        );
        assert_eq!(selected(&rig, cx), Some(asks[0].id));
    }

    #[gpui::test]
    fn a_draft_started_on_the_rail_is_there_in_the_layer(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, asks.clone());
        let rail = rail(&rig, cx);
        rail.update_in(cx, |rail, window, cx| rail.focus_draft(window, cx));
        cx.simulate_input("not yet");
        assert_eq!(shown(&rig, cx), Some(asks[0].id));

        cx.simulate_keystrokes("cmd-k");
        let layer = layer(&rig, cx);
        layer.update(cx, |layer, cx| layer.select(asks[0].id, cx));

        assert_eq!(cx.update(|_, cx| layer.read(cx).draft(cx)), "not yet");
        cx.simulate_keystrokes("enter");
        assert_eq!(
            rig.answers.try_recv().ok().map(|answer| answer.ask),
            Some(asks[0].id)
        );
        assert_eq!(shown(&rig, cx), Some(asks[1].id), "the rail dropped it");
        assert_eq!(cx.update(|_, cx| rail.read(cx).notice()), None);
    }

    #[gpui::test]
    fn a_new_ask_does_not_move_the_selection(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k down");
        assert_eq!(selected(&rig, cx), Some(asks[0].id));

        let newer = ask(3, 2, "permission");
        let _ = rig.tell.send(Heard::Asks(vec![
            asks[0].clone(),
            asks[1].clone(),
            newer.clone(),
        ]));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();

        assert_eq!(
            groups(&rig, cx)[0],
            (patch(2, "running").id, vec![newer.id, asks[1].id]),
            "listed first"
        );
        assert_eq!(selected(&rig, cx), Some(asks[0].id));
    }

    #[gpui::test]
    fn esc_goes_back_from_a_sub_form_then_closes(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![ask(1, 1, "next")]);
        cx.simulate_keystrokes("cmd-k");

        cx.simulate_keystrokes("c");
        assert!(cx.debug_bounds("ask-key-Done, keep workdir").is_some());
        cx.simulate_keystrokes("escape");
        assert!(
            cx.debug_bounds("ask-key-Continue").is_some(),
            "the main form"
        );
        assert!(is_open(&rig, cx));
        cx.simulate_keystrokes("escape");

        assert!(!is_open(&rig, cx));
        assert!(rig.answers.try_recv().is_err());
    }

    #[gpui::test]
    fn esc_never_denies_and_d_does(cx: &mut TestAppContext) {
        let one = ask(1, 1, "permission");
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one.clone()]);

        cx.simulate_keystrokes("escape");
        assert!(
            rig.answers.try_recv().is_err(),
            "the rail: Esc sends nothing"
        );
        cx.simulate_keystrokes("cmd-k escape");
        assert!(
            rig.answers.try_recv().is_err(),
            "the layer: Esc sends nothing"
        );
        assert!(!is_open(&rig, cx));
        cx.simulate_keystrokes("cmd-k d");

        assert_eq!(rig.answers.try_recv().ok(), Some(deny(one.id)));
    }

    #[gpui::test]
    fn cmd_k_opens_the_layer_while_a_terminal_has_focus(cx: &mut TestAppContext) {
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![ask(1, 1, "permission")],
        );
        crate::rail::tests::pick(&rig, 1, cx);
        cx.update(|window, cx| {
            let terminal = rig.shell.read(cx).terminal_focus.clone();
            window.focus(&terminal, cx);
        });

        cx.simulate_keystrokes("cmd-k");

        assert!(is_open(&rig, cx));
    }

    #[gpui::test]
    fn closing_gives_focus_back(cx: &mut TestAppContext) {
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![ask(1, 1, "permission")],
        );
        crate::rail::tests::pick(&rig, 1, cx);
        let terminal = cx.update(|window, cx| {
            let terminal = rig.shell.read(cx).terminal_focus.clone();
            window.focus(&terminal, cx);
            terminal
        });

        cx.simulate_keystrokes("cmd-k");
        assert!(is_open(&rig, cx));
        assert!(!cx.update(|window, _| terminal.is_focused(window)));
        cx.simulate_keystrokes("escape");
        assert!(cx.update(|window, _| terminal.is_focused(window)));

        cx.simulate_keystrokes("cmd-k cmd-k");
        assert!(!is_open(&rig, cx), "⌘K toggles");
        assert!(cx.update(|window, _| terminal.is_focused(window)));
    }

    #[gpui::test]
    fn the_selected_ask_closing_elsewhere_selects_the_next(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "permission")];
        let (rig, cx) = two_patches(cx, asks.clone());
        cx.simulate_keystrokes("cmd-k");
        assert_eq!(selected(&rig, cx), Some(asks[1].id));

        let _ = rig.tell.send(Heard::Asks(vec![asks[0].clone()]));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");

        assert_eq!(selected(&rig, cx), Some(asks[0].id));
        assert!(rig.answers.try_recv().is_err(), "the notice took the key");
    }

    #[gpui::test]
    fn an_empty_queue_says_so_and_stays_open(cx: &mut TestAppContext) {
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], Vec::new());

        cx.simulate_keystrokes("cmd-k");

        assert!(is_open(&rig, cx));
        assert!(cx.debug_bounds("layer-empty").is_some(), "No open asks");
    }
}
