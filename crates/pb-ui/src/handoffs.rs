//! The Handoffs widget: a patch's handoffs, newest first, and the one opened as
//! markdown where the widget's settings say.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, ClickEvent, Context, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, relative,
};
use gpui_component::text::TextView;
use pb_proto::{PatchId, PatchView, RunKey};
use pb_theme::Theme;

use crate::components::Key;
use crate::layout::Kind;
use crate::rail::runs::runs_newest_first;
use crate::review::ReviewCall;
use crate::settings::{self, HandoffsSettings, OpenAs};
use crate::shell::Shell;
use crate::skin::typeset;
use crate::tree::run_label;

/// The handoff on screen.
#[derive(Debug, Clone)]
pub(crate) struct Opened {
    pub(crate) patch: PatchId,
    pub(crate) run: RunKey,
    pub(crate) at: OpenAs,
    /// What the daemon said; none until it did.
    text: Option<Result<String, String>>,
}

/// The runs of `view` that wrote a handoff, newest first.
fn with_handoff(view: &PatchView) -> Vec<RunKey> {
    runs_newest_first(view)
        .into_iter()
        .filter(|row| row.run.handoff)
        .map(|row| row.run.key)
        .collect()
}

impl Shell {
    /// The runs the Handoffs instance `id` lists.
    pub(crate) fn handoff_runs(&self, id: &str, cx: &gpui::App) -> Vec<RunKey> {
        let patch = self.widget_patch(id, cx);
        let store = self.store.read(cx);
        patch
            .and_then(|patch| store.view(patch))
            .map(with_handoff)
            .unwrap_or_default()
    }

    /// What the Handoffs instance `id` draws.
    pub(crate) fn handoff_list(
        &self,
        id: &str,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let note = |text: &'static str| {
            typeset(div(), pb_theme::SMALL)
                .p(px(pb_theme::SPACE_3))
                .text_color(theme.text_3)
                .child(text)
                .into_any_element()
        };
        let Some(patch) = self.widget_patch(id, cx) else {
            return note("Pick a patch to see its handoffs.");
        };
        let runs = self.handoff_runs(id, cx);
        if runs.is_empty() {
            return note("No handoffs yet.");
        }
        let hover = theme.bg_hover;
        let rows = runs.into_iter().enumerate().map(|(at, run)| {
            let open = self
                .handoff
                .as_ref()
                .is_some_and(|open| open.patch == patch && open.run == run);
            let widget = id.to_string();
            let clicked = run.clone();
            typeset(div(), pb_theme::MONO_XS)
                .id(("handoff-row", at))
                .debug_selector(|| format!("handoff-row-{at}"))
                .flex_none()
                .px(px(pb_theme::SPACE_3))
                .py(px(pb_theme::SPACE_2))
                .border_b_1()
                .border_color(theme.line)
                .text_color(theme.text_1)
                .cursor_pointer()
                .when(open, |row| row.bg(theme.bg_selected))
                .hover(move |row| row.bg(hover))
                .on_click(cx.listener(move |shell, _: &ClickEvent, window, cx| {
                    shell.open_handoff(&widget, clicked.clone(), window, cx);
                }))
                .child(run.to_string())
        });
        div()
            .id("handoffs")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    /// Opens `run`'s handoff from the instance `id`, and reads it anew: a
    /// later stop may have rewritten it.
    pub(crate) fn open_handoff(
        &mut self,
        id: &str,
        run: RunKey,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(patch) = self.widget_patch(id, cx) else {
            return;
        };
        let at = self
            .widgets_of(Kind::Handoffs)
            .find(|widget| widget.id == id)
            .map(|widget| settings::read::<HandoffsSettings>(&widget.settings).open_as)
            .unwrap_or_default();
        self.drop_handoff(cx);
        self.handoff = Some(Opened {
            patch,
            run: run.clone(),
            at,
            text: None,
        });
        if let Some(reviews) = &self.reviews {
            let _ = reviews.send(ReviewCall::Handoff {
                patch,
                run: run.clone(),
            });
        }
        match at {
            OpenAs::Modal => window.focus(&self.handoff_focus, cx),
            // The patch page shows it, so that has to be this patch's.
            OpenAs::Tab | OpenAs::Panel => {
                self.leave_composer(cx);
                if self.store.read(cx).pick != Some(patch) {
                    self.pick(patch, cx);
                }
                self.close_review(cx);
                let page = match self.main_page_id() {
                    Some(page) => page,
                    None => self.add_widget(Kind::PatchPage, window, cx),
                };
                self.bring_forward(&page, window, cx);
                if at == OpenAs::Tab {
                    self.open_handoff_tab(patch, run);
                }
                self.sync_pane(cx);
            }
        }
        cx.notify();
    }

    /// Puts a handoff with `text` over the window, for the gallery.
    pub(crate) fn show_handoff(&mut self, patch: PatchId, text: &str) {
        if let Ok(run) = "p1/build#1".parse() {
            self.handoff = Some(Opened {
                patch,
                run,
                at: OpenAs::Modal,
                text: Some(Ok(text.to_string())),
            });
        }
    }

    /// Takes what the daemon said about the handoff on screen.
    pub(crate) fn heard_handoff(
        &mut self,
        patch: PatchId,
        run: &RunKey,
        result: &Result<String, String>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(open) = &mut self.handoff
            && open.patch == patch
            && &open.run == run
        {
            open.text = Some(result.clone());
            cx.notify();
        }
    }

    /// Forgets the open handoff, its tab included.
    pub(crate) fn drop_handoff(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(open) = self.handoff.take() {
            self.close_handoff_tab(open.patch);
            cx.notify();
        }
    }

    /// The close key of the handoff on screen.
    fn close_handoff(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let modal = self.modal_handoff();
        self.drop_handoff(cx);
        self.sync_pane(cx);
        if modal {
            window.focus(&self.focus, cx);
        }
    }

    pub(crate) fn modal_handoff(&self) -> bool {
        self.handoff
            .as_ref()
            .is_some_and(|open| open.at == OpenAs::Modal)
    }

    /// The open handoff: its run, a close key and the markdown. `place` names
    /// where it is drawn.
    pub(crate) fn handoff_view(
        &self,
        open: &Opened,
        place: &'static str,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let note = |text: String| {
            typeset(div(), pb_theme::SMALL)
                .p(px(pb_theme::SPACE_3))
                .text_color(theme.text_2)
                .child(text)
                .into_any_element()
        };
        let body = match &open.text {
            None => note("Reading the handoff…".to_string()),
            Some(Err(why)) => note(format!("No valid handoff: {why}")),
            Some(Ok(text)) => div()
                .debug_selector(|| "handoff-markdown".to_string())
                .size_full()
                .p(px(pb_theme::SPACE_3))
                .text_color(theme.text_1)
                .child(
                    TextView::markdown("handoff-text", text.clone())
                        .scrollable(true)
                        .selectable(true),
                )
                .into_any_element(),
        };
        let head = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px(px(pb_theme::SPACE_3))
            .py(px(pb_theme::SPACE_2))
            .border_b_1()
            .border_color(theme.line)
            .child(
                typeset(div(), pb_theme::LABEL)
                    .text_color(theme.text_1)
                    .child(format!("Handoff {}", run_label(&open.run))),
            )
            .child(
                div()
                    .id("handoff-close")
                    .debug_selector(|| "handoff-close".to_string())
                    .cursor_pointer()
                    .on_click(cx.listener(|shell, _: &ClickEvent, window, cx| {
                        shell.close_handoff(window, cx);
                    }))
                    .child(Key::new("Close").theme(theme.clone())),
            );
        div()
            .debug_selector(move || place.to_string())
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_panel)
            .child(head)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// The handoff over the window; ⎋ closes it.
    pub(crate) fn handoff_modal(
        &self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        let open = self.handoff.as_ref().filter(|_| self.modal_handoff())?;
        let view = self.handoff_view(open, "handoff-modal", theme, cx);
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                // Nothing under it takes a click.
                .occlude()
                .track_focus(&self.handoff_focus)
                .on_key_down(cx.listener(|shell, event: &KeyDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.keystroke.key == "escape" {
                        shell.close_handoff(window, cx);
                    }
                }))
                .child(
                    div()
                        .w(relative(0.6))
                        .h(relative(0.8))
                        .rounded(px(pb_theme::RADIUS_2))
                        .border_1()
                        .border_color(theme.line_strong)
                        .overflow_hidden()
                        .child(view),
                )
                .into_any_element(),
        )
    }
}
