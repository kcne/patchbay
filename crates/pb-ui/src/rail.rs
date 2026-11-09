//! The right rail: the ask card over the queue, answering through `ask.answer`.

use gpui::{App, Context, Entity, EventEmitter};
use pb_proto::{AskAnswer, AskId};

use crate::store::Store;

/// What the rail asks the shell to do.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum RailEvent {
    /// Send this `ask.answer` to the daemon.
    Answer(AskAnswer),
}

/// The modes of the right side. Only the ask card now; no tab bar until a second mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum RailMode {
    #[default]
    Ask,
}

/// View state of the ask card: the ask it is on, drafts, the open sub-form, the notice.
pub struct AskRail {
    #[allow(dead_code)]
    store: Entity<Store>,
}

impl EventEmitter<RailEvent> for AskRail {}

impl AskRail {
    pub fn new(store: Entity<Store>, _cx: &mut Context<'_, Self>) -> Self {
        Self { store }
    }

    /// The ask the card shows.
    pub(crate) fn shown(&self, _cx: &App) -> Option<AskId> {
        todo!()
    }

    /// `(n, m)`: the shown ask's place in the queue the card is filtered to.
    pub(crate) fn position(&self, _cx: &App) -> Option<(usize, usize)> {
        todo!()
    }

    /// The notice over the card, if any.
    pub(crate) fn notice(&self) -> Option<String> {
        todo!()
    }

    /// The draft text of the shown ask.
    pub(crate) fn draft(&self) -> String {
        todo!()
    }

    /// What the card says when the filtered queue is empty.
    pub(crate) fn empty_hint(&self, _cx: &App) -> Option<String> {
        todo!()
    }

    /// Moves the keyboard focus into the draft box.
    pub(crate) fn focus_draft(&self, _window: &mut gpui::Window, _cx: &mut Context<'_, Self>) {
        todo!()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver, Sender};

    use gpui::{AppContext as _, TestAppContext, VisualTestContext};
    use pb_proto::{AnswerAction, AskView, Cleanup, PatchSummary, Resolution, ReviewAnswer};
    use serde_json::json;

    use super::*;
    use crate::layout::instrument;
    use crate::shell::{Shell, bind_keys};
    use crate::store::Heard;
    use crate::store::tests::{ask, ask_with, patch};

    struct Rig {
        shell: Entity<Shell>,
        answers: Receiver<AskAnswer>,
        tell: Sender<Heard>,
    }

    fn open(
        cx: &mut TestAppContext,
        patches: Vec<PatchSummary>,
        asks: Vec<AskView>,
    ) -> (Rig, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            bind_keys(cx);
        });
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(patches));
        let _ = tell.send(Heard::Asks(asks));
        let (answer, answers) = mpsc::channel();
        let (shell, cx) = cx.add_window_view(|_, cx| {
            let mut shell = Shell::with_tree(cx, heard, None, instrument());
            shell.answers = Some(answer);
            shell
        });
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        (
            Rig {
                shell,
                answers,
                tell,
            },
            cx,
        )
    }

    fn rail(rig: &Rig, cx: &VisualTestContext) -> Entity<AskRail> {
        cx.read_entity(&rig.shell, |shell, _| shell.rail.clone())
    }

    fn position(rig: &Rig, cx: &mut VisualTestContext) -> Option<(usize, usize)> {
        let rail = rail(rig, cx);
        cx.update(|_, cx| rail.read(cx).position(cx))
    }

    fn shown(rig: &Rig, cx: &mut VisualTestContext) -> Option<AskId> {
        let rail = rail(rig, cx);
        cx.update(|_, cx| rail.read(cx).shown(cx))
    }

    fn pick(rig: &Rig, n: u8, cx: &mut VisualTestContext) {
        let id = patch(n, "running").id;
        rig.shell.update_in(cx, |shell, _, cx| shell.pick(id, cx));
        cx.run_until_parked();
    }

    /// Opens a fresh window with one ask, plays `keys`, and returns what was sent.
    fn sent_after(cx: &mut TestAppContext, one: AskView, keys: &[&str]) -> Option<AskAnswer> {
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one]);
        for keys in keys {
            if let Some(text) = keys.strip_prefix('"') {
                let rail = rail(&rig, cx);
                rail.update_in(cx, |rail, window, cx| rail.focus_draft(window, cx));
                cx.simulate_input(text.trim_end_matches('"'));
            } else {
                cx.simulate_keystrokes(keys);
            }
        }
        rig.answers.try_recv().ok()
    }

    fn base(id: AskId) -> AskAnswer {
        AskAnswer {
            ask: id,
            choice: None,
            text: None,
            action: None,
            review: None,
            confirm: false,
        }
    }

    #[gpui::test]
    fn home_shows_the_queue_across_patches_oldest_first(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 2, "permission"),
            ask(2, 1, "question"),
            ask(3, 3, "next"),
        ];
        let patches = vec![
            patch(1, "needs-you"),
            patch(2, "needs-you"),
            patch(3, "needs-you"),
        ];
        let (rig, cx) = open(cx, patches, asks);

        assert_eq!(position(&rig, cx), Some((1, 3)));
        assert_eq!(shown(&rig, cx), Some(ask(1, 2, "permission").id));

        cx.simulate_keystrokes("cmd-left");
        cx.simulate_keystrokes("down");

        assert_eq!(position(&rig, cx), Some((2, 3)));
        assert_eq!(shown(&rig, cx), Some(ask(2, 1, "question").id));
    }

    #[gpui::test]
    fn a_selected_patch_shows_only_its_asks(cx: &mut TestAppContext) {
        let asks = vec![
            ask(1, 1, "permission"),
            ask(2, 1, "question"),
            ask(3, 2, "next"),
        ];
        let (rig, cx) = open(cx, vec![patch(1, "needs-you"), patch(2, "needs-you")], asks);

        pick(&rig, 2, cx);

        assert_eq!(position(&rig, cx), Some((1, 1)));
        assert_eq!(shown(&rig, cx), Some(ask(3, 2, "next").id));
    }

    #[gpui::test]
    fn an_empty_patch_points_home_with_the_other_count(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 1, "question")];
        let (rig, cx) = open(cx, vec![patch(1, "needs-you"), patch(2, "running")], asks);

        pick(&rig, 2, cx);

        let rail = rail(&rig, cx);
        let hint = cx.update(|_, cx| rail.read(cx).empty_hint(cx));
        assert_eq!(
            hint.as_deref(),
            Some("Nothing asking here · 2 in other patches →")
        );
        assert_eq!(position(&rig, cx), None);
    }

    #[gpui::test]
    fn permission_allow_and_deny_send_the_choice(cx: &mut TestAppContext) {
        let one = ask(1, 1, "permission");
        let allowed = sent_after(cx, one.clone(), &["enter"]);
        assert_eq!(
            allowed,
            Some(AskAnswer {
                choice: Some("allow".into()),
                ..base(one.id)
            })
        );

        let denied = sent_after(cx, one.clone(), &["\"too risky\"", "enter"]);
        assert_eq!(
            denied,
            Some(AskAnswer {
                choice: Some("deny".into()),
                text: Some("too risky".into()),
                ..base(one.id)
            })
        );

        let bare = sent_after(cx, one.clone(), &["escape"]);
        assert_eq!(
            bare,
            Some(AskAnswer {
                choice: Some("deny".into()),
                ..base(one.id)
            })
        );
    }

    #[gpui::test]
    fn question_choices_answer_by_number(cx: &mut TestAppContext) {
        let one = ask_with(
            1,
            1,
            "question",
            json!({"choices": ["red", "green", "blue"]}),
        );

        let sent = sent_after(cx, one.clone(), &["2"]);

        assert_eq!(
            sent,
            Some(AskAnswer {
                choice: Some("green".into()),
                ..base(one.id)
            })
        );
    }

    #[gpui::test]
    fn next_continue_and_its_other_answers_send_their_action(cx: &mut TestAppContext) {
        let one = ask_with(
            1,
            1,
            "next",
            json!({"steps": ["build", "qa"], "why": "failed(workdir)"}),
        );
        let with = |action| AskAnswer {
            action: Some(action),
            ..base(one.id)
        };

        assert_eq!(
            sent_after(cx, one.clone(), &["enter"]),
            Some(with(AnswerAction::Continue))
        );
        assert_eq!(
            sent_after(cx, one.clone(), &["\"keep going\"", "enter"]),
            Some(AskAnswer {
                text: Some("keep going".into()),
                ..with(AnswerAction::Continue)
            })
        );
        assert_eq!(
            sent_after(cx, one.clone(), &["r"]),
            Some(with(AnswerAction::Rerun { from_start: false }))
        );
        assert_eq!(
            sent_after(cx, one.clone(), &["g", "2"]),
            Some(with(AnswerAction::GoToStep {
                step: serde_json::from_value(json!("qa")).expect("a step id")
            }))
        );
        assert_eq!(
            sent_after(cx, one.clone(), &["f", "\"also docs\"", "enter"]),
            Some(AskAnswer {
                text: Some("also docs".into()),
                ..with(AnswerAction::FollowUp { workflow: None })
            })
        );
    }

    #[gpui::test]
    fn close_with_delete_confirms_first(cx: &mut TestAppContext) {
        let one = ask(1, 1, "next");
        let (rig, cx) = open(cx, vec![patch(1, "needs-you")], vec![one.clone()]);

        cx.simulate_keystrokes("c 3");
        assert!(
            rig.answers.try_recv().is_err(),
            "nothing is sent before the confirm"
        );
        cx.simulate_keystrokes("enter");

        assert_eq!(
            rig.answers.try_recv().ok(),
            Some(AskAnswer {
                action: Some(AnswerAction::Close {
                    resolution: Resolution::Dropped,
                    cleanup: Cleanup::Delete,
                }),
                confirm: true,
                ..base(one.id)
            })
        );
    }

    #[gpui::test]
    fn review_approve_and_changes(cx: &mut TestAppContext) {
        let one = ask(1, 1, "review");

        let approved = sent_after(cx, one.clone(), &["enter"]);
        let changes = sent_after(cx, one.clone(), &["\"rename it\"", "enter"]);

        assert_eq!(
            approved,
            Some(AskAnswer {
                review: Some(ReviewAnswer::Approve),
                ..base(one.id)
            })
        );
        assert_eq!(
            changes,
            Some(AskAnswer {
                review: Some(ReviewAnswer::Changes { fresh: false }),
                text: Some("rename it".into()),
                ..base(one.id)
            })
        );
    }

    #[gpui::test]
    fn answered_elsewhere_keeps_the_draft_with_a_notice(cx: &mut TestAppContext) {
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![ask(1, 1, "permission"), ask(2, 1, "question")],
        );
        let rail = rail(&rig, cx);
        rail.update_in(cx, |rail, window, cx| rail.focus_draft(window, cx));
        cx.simulate_input("not that one");

        let _ = rig.tell.send(Heard::Asks(vec![ask(2, 1, "question")]));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();

        assert_eq!(
            cx.update(|_, cx| rail.read(cx).notice()).as_deref(),
            Some("Answered elsewhere")
        );
        assert_eq!(cx.update(|_, cx| rail.read(cx).draft()), "not that one");
        cx.simulate_keystrokes("escape enter");
        assert_eq!(cx.update(|_, cx| rail.read(cx).notice()), None);
        assert_eq!(shown(&rig, cx), Some(ask(2, 1, "question").id));
        assert!(rig.answers.try_recv().is_err());
    }

    #[gpui::test]
    fn keys_do_nothing_while_a_terminal_has_focus(cx: &mut TestAppContext) {
        let (rig, cx) = open(
            cx,
            vec![patch(1, "needs-you")],
            vec![ask(1, 1, "permission")],
        );
        cx.update(|window, cx| {
            let terminal = rig.shell.read(cx).terminal_focus.clone();
            window.focus(&terminal, cx);
        });

        cx.simulate_keystrokes("enter");

        assert!(rig.answers.try_recv().is_err());
    }

    #[gpui::test]
    fn cmd_left_goes_home(cx: &mut TestAppContext) {
        let asks = vec![ask(1, 1, "permission"), ask(2, 2, "question")];
        let (rig, cx) = open(cx, vec![patch(1, "needs-you"), patch(2, "needs-you")], asks);
        pick(&rig, 1, cx);
        assert_eq!(position(&rig, cx), Some((1, 1)));

        cx.simulate_keystrokes("cmd-left");

        assert_eq!(position(&rig, cx), Some((1, 2)));
        let total = cx.update(|_, cx| rig.shell.read(cx).store.read(cx).open_total());
        assert_eq!(total, 2, "the Home row counts every open ask");
    }
}
